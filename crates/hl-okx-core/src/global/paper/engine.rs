//! Deterministic, transactional paper poll processing.
use super::{
    ledger::*, GlobalPaperConfig, GlobalPaperEvent, GlobalPaperPosition, GlobalPaperState,
    PaperActionKind, PaperLegObservation, PaperTarget,
};
use crate::global::risk::has_hard_comparability_hazard;
use anyhow::{ensure, Context, Result};
use std::collections::{BTreeMap, BTreeSet};

pub struct GlobalPaperEngine {
    cfg: GlobalPaperConfig,
    state: GlobalPaperState,
}

impl GlobalPaperEngine {
    pub fn new(cfg: GlobalPaperConfig) -> Result<Self> {
        let capital = cfg.capital_usd;
        Self::from_state(
            cfg,
            GlobalPaperState {
                schema_version: 1,
                orders_submitted: false,
                initial_capital_usd: capital,
                realized_spread_pnl_usd: 0.,
                realized_funding_usd: 0.,
                total_fees_usd: 0.,
                unrealized_spread_pnl_usd: 0.,
                equity_usd: capital,
                high_water_mark_usd: capital,
                drawdown_pct: 0.,
                max_drawdown_pct: 0.,
                soft_circuit: false,
                hard_circuit: false,
                hard_circuit_reason: None,
                last_ts_ms: None,
                poll_count: 0,
                positions: BTreeMap::new(),
            },
        )
    }

    pub fn from_state(cfg: GlobalPaperConfig, state: GlobalPaperState) -> Result<Self> {
        cfg.validate()?;
        validate(&state, &cfg)?;
        Ok(Self { cfg, state })
    }

    pub fn state(&self) -> &GlobalPaperState {
        &self.state
    }

    pub fn step(
        &mut self,
        ts_ms: i64,
        targets: &[PaperTarget],
        observations: &[PaperLegObservation],
    ) -> Result<Vec<GlobalPaperEvent>> {
        ensure!(
            self.state.last_ts_ms.is_none_or(|last| ts_ms >= last),
            "paper timestamp moved backwards"
        );
        let mut desired = BTreeMap::new();
        for t in targets {
            let k = pair(&t.canonical_asset, &t.long_venue, &t.short_venue)?;
            ensure!(
                t.target_notional_usd.is_finite() && t.target_notional_usd >= 0.,
                "invalid target notional"
            );
            ensure!(
                desired
                    .insert(label(&k), (k, t.target_notional_usd))
                    .is_none(),
                "duplicate paper target"
            );
        }
        let mut observed = BTreeMap::new();
        for o in observations {
            let k = pair(&o.canonical_asset, &o.long_venue, &o.short_venue)?;
            ensure!(
                observed.insert(label(&k), o).is_none(),
                "duplicate paper observation"
            );
        }
        let mut s = self.state.clone();
        let mut poll = Poll {
            cfg: &self.cfg,
            ts_ms,
            events: Vec::new(),
        };
        for (key, p) in &mut s.positions {
            let Some(o) = observed.get(key) else { continue };
            let Some(prices) = exit_prices(o) else {
                continue;
            };
            let dt_ms = i128::from(ts_ms) - i128::from(p.last_mark_ts_ms);
            if Some(p.last_mark_ts_ms) == s.last_ts_ms
                && dt_ms > 0
                && dt_ms <= i128::from(self.cfg.max_funding_gap_secs) * 1_000
            {
                if let Some(apr) = finite(o.live_funding_apr_pct) {
                    let funding =
                        p.notional_usd * (apr / 100.) * (dt_ms as f64 / (365. * 86_400_000.));
                    p.accrued_funding_usd += funding;
                    s.realized_funding_usd += funding;
                    let mut e = poll.event(
                        PaperActionKind::FundingAccrual,
                        Some(key),
                        "observed_funding",
                    );
                    e.pnl_usd = funding;
                    poll.events.push(e);
                }
            }
            mark(p, ts_ms, prices);
        }
        refresh(&mut s);
        for e in &mut poll.events {
            e.equity_usd = s.equity_usd;
        }
        poll.circuits(&mut s);
        let mut stopped = BTreeSet::new();
        for key in s.positions.keys().cloned().collect::<Vec<_>>() {
            let p = &s.positions[&key];
            let target = desired.get(&key).map_or(0., |(_, size)| *size);
            let o = observed.get(&key).copied();
            let forced = if s.hard_circuit {
                Some("hard_drawdown")
            } else if o.is_some_and(|o| has_hard_comparability_hazard(&o.warnings)) {
                Some("comparability_hazard")
            } else if p.current_dd_bps >= self.cfg.max_hold_dd_bps {
                Some("position_drawdown")
            } else if o
                .and_then(|o| finite(o.live_funding_apr_pct))
                .is_some_and(|apr| apr < self.cfg.exit_live_apr_pct)
            {
                Some("funding_flip")
            } else {
                None
            };
            if let Some(reason) = forced {
                stopped.insert(key.clone());
                poll.reduce(&mut s, &key, 0., o, reason);
            } else if target < p.notional_usd {
                poll.reduce(&mut s, &key, target, o, "target_reduction");
            }
        }
        for (key, (k, target)) in desired {
            if s.soft_circuit || s.hard_circuit {
                break;
            }
            if stopped.contains(&key) {
                continue;
            }
            let current = s.positions.get(&key).map_or(0., |p| p.notional_usd);
            if target <= current {
                continue;
            }
            let room = headroom(&s, &self.cfg, &k)?;
            let amount = (target - current).min(room);
            if amount <= 0. {
                poll.record(&s, PaperActionKind::Blocked, Some(&key), "exposure_cap");
            } else if let Some(o) = observed.get(&key).filter(|o| poll.entry_allowed(o)) {
                poll.increase(&mut s, &key, k, amount, o)?;
            } else {
                poll.record(&s, PaperActionKind::Blocked, Some(&key), "entry_gate");
            }
        }
        if s.hard_circuit {
            for key in s.positions.keys().cloned().collect::<Vec<_>>() {
                // Positions with missing execution data already reported a blocked exit.
                if !poll.events.iter().any(|e| {
                    e.kind == PaperActionKind::Blocked
                        && e.reason == "exit_execution_unavailable"
                        && e.pair_key.as_deref() == Some(&key)
                }) {
                    poll.reduce(
                        &mut s,
                        &key,
                        0.,
                        observed.get(&key).copied(),
                        "hard_drawdown",
                    );
                }
            }
        }
        s.last_ts_ms = Some(ts_ms);
        s.poll_count = s
            .poll_count
            .checked_add(1)
            .context("paper poll counter overflow")?;
        validate(&s, &self.cfg)?;
        self.state = s;
        Ok(poll.events)
    }
}

fn finite(value: Option<f64>) -> Option<f64> {
    value.filter(|v| v.is_finite())
}

fn prices(long: Option<f64>, short: Option<f64>) -> Option<(f64, f64)> {
    finite(long)
        .filter(|v| *v > 0.)
        .zip(finite(short).filter(|v| *v > 0.))
}

fn exit_prices(o: &PaperLegObservation) -> Option<(f64, f64)> {
    prices(o.long_exit_vwap, o.short_exit_vwap)
}

struct Poll<'a> {
    cfg: &'a GlobalPaperConfig,
    ts_ms: i64,
    events: Vec<GlobalPaperEvent>,
}

impl Poll<'_> {
    fn event(&self, kind: PaperActionKind, key: Option<&str>, reason: &str) -> GlobalPaperEvent {
        GlobalPaperEvent {
            ts_ms: self.ts_ms,
            kind,
            pair_key: key.map(str::to_owned),
            notional_delta_usd: 0.,
            pnl_usd: 0.,
            fee_usd: 0.,
            reason: reason.into(),
            equity_usd: 0.,
            orders_submitted: false,
        }
    }

    fn record(
        &mut self,
        s: &GlobalPaperState,
        kind: PaperActionKind,
        key: Option<&str>,
        reason: &str,
    ) {
        let mut event = self.event(kind, key, reason);
        event.equity_usd = s.equity_usd;
        self.events.push(event);
    }

    fn circuits(&mut self, s: &mut GlobalPaperState) {
        let soft = s.drawdown_pct >= self.cfg.soft_drawdown_pct;
        if soft && !s.soft_circuit {
            self.record(s, PaperActionKind::SoftCircuit, None, "portfolio_drawdown");
        }
        s.soft_circuit = soft;
        if s.drawdown_pct >= self.cfg.hard_drawdown_pct && !s.hard_circuit {
            s.hard_circuit = true;
            s.hard_circuit_reason = Some("portfolio_drawdown".into());
            self.record(s, PaperActionKind::HardCircuit, None, "portfolio_drawdown");
        }
    }

    fn fee_rate(&self, o: &PaperLegObservation) -> Option<f64> {
        let fee = |v| finite(v).filter(|x| *x >= 0.);
        finite(Some(
            (fee(o.long_fee_bps)? + fee(o.short_fee_bps)? + self.cfg.extra_slip_bps) / 10_000.,
        ))
    }

    fn entry_allowed(&self, o: &PaperLegObservation) -> bool {
        o.ready
            && o.l2_verified
            && !has_hard_comparability_hazard(&o.warnings)
            && finite(o.live_funding_apr_pct).is_some_and(|v| v >= self.cfg.min_live_apr_pct)
            && finite(o.live_exec_spread_bps)
                .is_some_and(|v| v >= self.cfg.min_live_exec_spread_bps)
            && prices(o.long_entry_vwap, o.short_entry_vwap).is_some()
            && exit_prices(o).is_some()
            && self.fee_rate(o).is_some()
    }

    fn reduce(
        &mut self,
        s: &mut GlobalPaperState,
        key: &str,
        keep: f64,
        observation: Option<&PaperLegObservation>,
        reason: &str,
    ) {
        let Some(rate) = observation
            .filter(|o| exit_prices(o).is_some())
            .and_then(|o| self.fee_rate(o))
        else {
            self.record(
                s,
                PaperActionKind::Blocked,
                Some(key),
                "exit_execution_unavailable",
            );
            return;
        };
        let Some(mut p) = s.positions.remove(key) else {
            return;
        };
        let amount = p.notional_usd - keep;
        let pnl = p.unrealized_spread_pnl_usd * (amount / p.notional_usd);
        let fee = amount * rate;
        if keep > 0. {
            let ratio = keep / p.notional_usd;
            p.entry_fees_usd *= ratio;
            p.accrued_funding_usd *= ratio;
            p.peak_unrealized_pnl_usd *= ratio;
            p.notional_usd = keep;
            let exits = (p.last_long_exit_price, p.last_short_exit_price);
            mark(&mut p, self.ts_ms, exits);
            s.positions.insert(key.into(), p);
        }
        s.realized_spread_pnl_usd += pnl;
        s.total_fees_usd += fee;
        let mut e = self.event(
            if keep == 0. {
                PaperActionKind::Close
            } else {
                PaperActionKind::Reduce
            },
            Some(key),
            reason,
        );
        e.notional_delta_usd = -amount;
        e.pnl_usd = pnl;
        e.fee_usd = fee;
        self.trade(s, e);
    }

    fn increase(
        &mut self,
        s: &mut GlobalPaperState,
        key: &str,
        (asset, long, short): (String, String, String),
        amount: f64,
        o: &PaperLegObservation,
    ) -> Result<()> {
        let (entry_long, entry_short) =
            prices(o.long_entry_vwap, o.short_entry_vwap).context("missing entry prices")?;
        let exits = exit_prices(o).context("missing exit prices")?;
        let fee = amount * self.fee_rate(o).context("missing execution fees")?;
        let kind = if let Some(p) = s.positions.get_mut(key) {
            let old = p.notional_usd;
            p.notional_usd += amount;
            // Cost basis is weighted by notional divided by price to preserve base quantities.
            let blend = |prior, entry| p.notional_usd / (old / prior + amount / entry);
            p.entry_long_price = blend(p.entry_long_price, entry_long);
            p.entry_short_price = blend(p.entry_short_price, entry_short);
            p.entry_fees_usd += fee;
            mark(p, self.ts_ms, exits);
            PaperActionKind::Increase
        } else {
            let mut p = GlobalPaperPosition {
                canonical_asset: asset,
                long_venue: long,
                short_venue: short,
                notional_usd: amount,
                entry_ts_ms: self.ts_ms,
                entry_long_price: entry_long,
                entry_short_price: entry_short,
                last_mark_ts_ms: self.ts_ms,
                last_long_exit_price: exits.0,
                last_short_exit_price: exits.1,
                unrealized_spread_pnl_usd: 0.,
                accrued_funding_usd: 0.,
                entry_fees_usd: fee,
                peak_unrealized_pnl_usd: 0.,
                current_dd_bps: 0.,
            };
            mark(&mut p, self.ts_ms, exits);
            s.positions.insert(key.into(), p);
            PaperActionKind::Open
        };
        s.total_fees_usd += fee;
        let mut e = self.event(kind, Some(key), "target_increase");
        e.notional_delta_usd = amount;
        e.fee_usd = fee;
        self.trade(s, e);
        Ok(())
    }

    fn trade(&mut self, s: &mut GlobalPaperState, mut event: GlobalPaperEvent) {
        refresh(s);
        event.equity_usd = s.equity_usd;
        self.events.push(event);
        self.circuits(s);
    }
}
