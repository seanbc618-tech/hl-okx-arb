use super::{
    execution::{execute, Fill, Venue},
    market::{Market, Markets},
};
use crate::{
    config::{planned_notional, Config},
    portfolio::Portfolio,
    risk::{single_trade_loss_usd, RiskState},
    signals::{evaluate_entry, evaluate_exit, Snapshot},
    strategy::{create_strategy, Strategy},
    timeutil::{day_key, HOUR_MS},
    types::{BookView, Decision, FundingView, PositionView, StrategyContext},
};
use anyhow::{ensure, Context, Result};
use serde::{Deserialize, Serialize};
use serde_json::{json, Map, Value};
use std::collections::BTreeMap;
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Position {
    pub direction: String,
    pub qty: f64,
    pub opened_ms: i64,
    pub entry_exec_bps: f64,
    pub okx_entry_px: f64,
    pub hl_entry_px: f64,
    pub fees: f64,
    pub funding: f64,
}
impl Position {
    fn sign(&self) -> f64 {
        if self.direction == "losh" {
            1.
        } else {
            -1.
        }
    }
    fn pnl(&self, okx: f64, hl: f64) -> (f64, f64) {
        (
            (okx - self.okx_entry_px) * self.qty * self.sign(),
            (self.hl_entry_px - hl) * self.qty * self.sign(),
        )
    }
    fn unreal(&self, s: &Snapshot, fx: f64) -> f64 {
        let (o, h) = if self.sign() > 0. {
            self.pnl(s.okx_bid, s.hl_ask)
        } else {
            self.pnl(s.okx_ask, s.hl_bid)
        };
        o + h * fx
    }
}
#[derive(Serialize, Deserialize)]
pub struct Wallet {
    pub okx_usdt: f64,
    pub hl_usdc: f64,
    pub fees: f64,
    pub funding: f64,
    pub spread_pnl: f64,
    pub positions: BTreeMap<String, Position>,
}
#[derive(Serialize, Deserialize)]
struct PendingFunding {
    coin: String,
    opened_ms: i64,
    settlement_ms: i64,
    signed_qty: f64,
    mark: f64,
    #[serde(default)]
    mark_ms: Option<i64>,
}

#[derive(Serialize, Deserialize)]
pub struct State {
    pub portfolio: Wallet,
    pub risk: RiskState,
    pub prev_ms: i64,
    #[serde(default)]
    pub strategy: Option<String>,
    #[serde(default)]
    pub residuals: Vec<Fill>,
    #[serde(default)]
    funding_cursor: BTreeMap<String, i64>,
    #[serde(default)]
    next_okx: BTreeMap<String, i64>,
    #[serde(default)]
    pending_okx: Vec<PendingFunding>,
    #[serde(default)]
    pending_hl: Vec<PendingFunding>,
}
impl State {
    pub fn pending_okx_len(&self) -> usize {
        self.pending_okx.len()
    }
    pub fn pending_hl_len(&self) -> usize {
        self.pending_hl.len()
    }
}
pub struct Engine {
    pub cfg: Config,
    pub state: State,
    pub events: Vec<Value>,
    pub signals: Vec<(String, Decision)>,
    confirm: BTreeMap<String, (String, i64, i64)>,
    plugin: Box<dyn Strategy>,
    started: bool,
    pub fx: f64,
}
impl Engine {
    pub fn new(cfg: Config, old: Option<State>, now: i64) -> Result<Self> {
        let plugin = create_strategy(&cfg.strategy, &cfg)?;
        ensure!(
            !plugin.directional()
                && !matches!(
                    cfg.strategy.as_str(),
                    "cross_venue_basis" | "cross_venue_funding" | "okx_perp_vs_expiry"
                ),
            "paper loop supports HL+OKX two-leg strategies only; {} is not supported",
            cfg.strategy
        );
        let risk = RiskState::new(&cfg);
        let mut state = old.unwrap_or_else(|| State {
            portfolio: Wallet {
                okx_usdt: cfg.capital_usd / 2.,
                hl_usdc: cfg.capital_usd / 2.,
                fees: 0.,
                funding: 0.,
                spread_pnl: 0.,
                positions: BTreeMap::new(),
            },
            risk,
            prev_ms: now,
            strategy: None,
            residuals: vec![],
            funding_cursor: BTreeMap::new(),
            next_okx: BTreeMap::new(),
            pending_okx: vec![],
            pending_hl: vec![],
        });
        ensure!(
            state.strategy.as_ref().is_none_or(|s| s == &cfg.strategy),
            "state belongs to another strategy"
        );
        state.strategy = Some(cfg.strategy.clone());
        state.risk.configure(&cfg);
        ensure!(
            state.residuals.is_empty(),
            "unresolved single-leg exposure requires review"
        );
        for (coin, pos) in &state.portfolio.positions {
            ensure!(
                cfg.specs.contains_key(coin)
                    && (pos.direction == "losh" || pos.direction == "lhso")
                    && pos.qty > 0.,
                "invalid saved position for {coin}"
            );
        }
        Ok(Self {
            cfg,
            state,
            plugin,
            started: false,
            confirm: BTreeMap::new(),
            events: vec![],
            signals: vec![],
            fx: 1.,
        })
    }
    pub fn unreal(&self, markets: &Markets) -> Option<f64> {
        self.state
            .portfolio
            .positions
            .iter()
            .map(|(c, p)| Some(p.unreal(&markets.get(c)?.snap, self.fx)))
            .sum()
    }
    pub fn equity(&self, markets: &Markets) -> Option<f64> {
        let w = &self.state.portfolio;
        Some(w.okx_usdt + w.hl_usdc * self.fx + self.unreal(markets)?)
    }
    fn observe(&mut self, markets: &Markets, now: i64) {
        if let Some(eq) = self.equity(markets) {
            self.state.risk.roll_day(&day_key(now), eq);
            for ev in self.state.risk.observe_equity(eq) {
                self.events.push(json!({"type":ev,"equity":eq}));
            }
        }
    }
    pub fn settlement_coins(&self) -> std::collections::BTreeSet<String> {
        self.state
            .portfolio
            .positions
            .keys()
            .cloned()
            .chain(self.state.pending_okx.iter().map(|p| p.coin.clone()))
            .chain(self.state.pending_hl.iter().map(|p| p.coin.clone()))
            .collect()
    }
    fn settle(&mut self, markets: &Markets, now: i64) {
        let prev = self.state.prev_ms;
        let w = &mut self.state.portfolio;
        for (c, p) in &mut w.positions {
            let Some(m) = markets.get(c) else { continue };
            let prev = self
                .state
                .funding_cursor
                .insert(c.clone(), now)
                .unwrap_or(prev)
                .max(p.opened_ms);
            let s = &m.snap;
            let sign = p.sign();
            let scheduled = self.state.next_okx.get(c).copied();
            let due: std::collections::BTreeSet<_> = m
                .settled_okx
                .keys()
                .copied()
                .chain(scheduled)
                .chain(s.okx_funding_time_ms)
                .chain(m.previous_okx_time)
                .filter(|t| prev < *t && *t <= now)
                .collect();
            for t in due {
                // Paper notional uses the first observed mark at the boundary. Allow modest
                // host-vs-exchange clock skew while still requiring the mark near settlement.
                let mark_ms = m
                    .okx_mark_ms
                    .filter(|ms| (*ms).abs_diff(t) <= 60_000 && *ms <= now.saturating_add(5_000));
                if let Some(mark) = s.okx_mark.filter(|px| *px > 0. && mark_ms.is_some()) {
                    if !self.state.pending_okx.iter().any(|existing| {
                        existing.coin == *c
                            && existing.opened_ms == p.opened_ms
                            && existing.settlement_ms == t
                    }) {
                        self.state.pending_okx.push(PendingFunding {
                            coin: c.clone(),
                            opened_ms: p.opened_ms,
                            settlement_ms: t,
                            signed_qty: -sign * p.qty,
                            mark,
                            mark_ms,
                        });
                    }
                } else {
                    self.events.push(json!({"type":"funding_gap","venue":"okx","coin":c,"settlement_ms":t,"status":"INVALID_DECLARED_GAP","amount":null,"reason":"missing_boundary_mark"}));
                }
            }
            if let Some(t) = s.okx_funding_time_ms.filter(|t| *t > now) {
                self.state.next_okx.insert(c.clone(), t);
            }
            if now / HOUR_MS > prev / HOUR_MS {
                // A snapshot can price the latest boundary only. Older hours lack a contemporaneous oracle.
                let latest_hour = (now / HOUR_MS) * HOUR_MS;
                if now / HOUR_MS - prev / HOUR_MS > 1 {
                    self.events.push(json!({"type":"funding_gap","venue":"hl","coin":c,"from_ms":prev,"to_ms":latest_hour,"status":"INVALID_DECLARED_GAP","amount":null,"reason":"missing_boundary_oracle"}));
                }
                let oracle_ms = m.hl_oracle_ms.filter(|ms| {
                    (*ms).abs_diff(latest_hour) <= 60_000 && *ms <= now.saturating_add(5_000)
                });
                if let Some(oracle) = s.hl_oracle.filter(|px| *px > 0. && oracle_ms.is_some()) {
                    if !self.state.pending_hl.iter().any(|existing| {
                        existing.coin == *c
                            && existing.opened_ms == p.opened_ms
                            && existing.settlement_ms == latest_hour
                    }) {
                        self.state.pending_hl.push(PendingFunding {
                            coin: c.clone(),
                            opened_ms: p.opened_ms,
                            settlement_ms: latest_hour,
                            signed_qty: sign * p.qty,
                            mark: oracle,
                            mark_ms: oracle_ms,
                        });
                    }
                } else {
                    self.events.push(json!({"type":"funding_gap","venue":"hl","coin":c,"settlement_ms":latest_hour,"status":"INVALID_DECLARED_GAP","amount":null,"reason":"missing_boundary_oracle"}));
                }
            }
        }
        const PENDING_MAX_AGE_MS: i64 = 7 * 24 * HOUR_MS;
        self.state.pending_okx.retain(|p| {
            let Some(rate) = markets.get(&p.coin).and_then(|m| m.settled_okx.get(&p.settlement_ms))
            else {
                if now.saturating_sub(p.settlement_ms) > PENDING_MAX_AGE_MS {
                    self.events.push(json!({"type":"funding_gap","venue":"okx","coin":p.coin,"settlement_ms":p.settlement_ms,"status":"INVALID_DECLARED_GAP","amount":null,"reason":"settlement_history_expired"}));
                    return false;
                }
                return true;
            };
            let amount = p.signed_qty * p.mark * rate;
            w.okx_usdt += amount;
            w.funding += amount;
            if let Some(pos) = w.positions.get_mut(&p.coin).filter(|pos| pos.opened_ms == p.opened_ms) {
                pos.funding += amount;
            }
            self.events.push(json!({"type":"funding_okx","coin":p.coin,"settlement_ms":p.settlement_ms,"amount":amount,"realized_rate":rate,"paper_mark":p.mark,"mark_ms":p.mark_ms}));
            false
        });
        self.state.pending_hl.retain(|p| {
            let Some(rate) = markets.get(&p.coin).and_then(|m| m.settled_hl.get(&p.settlement_ms))
            else {
                if now.saturating_sub(p.settlement_ms) > PENDING_MAX_AGE_MS {
                    self.events.push(json!({"type":"funding_gap","venue":"hl","coin":p.coin,"settlement_ms":p.settlement_ms,"status":"INVALID_DECLARED_GAP","amount":null,"reason":"settlement_history_expired"}));
                    return false;
                }
                return true;
            };
            let amount = p.signed_qty * p.mark * rate;
            w.hl_usdc += amount;
            w.funding += amount * self.fx;
            if let Some(pos) = w.positions.get_mut(&p.coin).filter(|pos| pos.opened_ms == p.opened_ms) {
                pos.funding += amount * self.fx;
            }
            self.events.push(json!({"type":"funding_hl","coin":p.coin,"settlement_ms":p.settlement_ms,"amount":amount,"realized_rate":rate,"paper_oracle":p.mark,"oracle_ms":p.mark_ms}));
            false
        });
        if w.positions.keys().all(|coin| markets.contains_key(coin)) {
            self.state.prev_ms = now;
        }
    }
    fn available_margin(&self, markets: &Markets) -> Result<Portfolio> {
        let wallet = &self.state.portfolio;
        let mut free = Portfolio::new(&self.cfg);
        free.okx_usdt = wallet.okx_usdt;
        free.hl_usdc = wallet.hl_usdc;
        for (coin, pos) in &wallet.positions {
            let m = markets.get(coin).context("held contract has no snapshot")?;
            let s = &m.snap;
            let okx = s.okx_mark.context("missing OKX mark for held contract")?;
            let hl = s.hl_oracle.context("missing HL oracle for held contract")?;
            let (_, margin) =
                free.check_liq_buffer(coin, pos.qty, okx, hl, &m.okx_tiers, &m.hl_tiers)?;
            let (o, h) = if pos.sign() > 0. {
                pos.pnl(s.okx_bid, s.hl_ask)
            } else {
                pos.pnl(s.okx_ask, s.hl_bid)
            };
            // Reserve each isolated position's current initial margin and MMR buffer.
            // Unrealized losses reduce available cash. Unrealized gains stay isolated.
            free.okx_usdt += o.min(0.) - pos.qty * okx * margin.okx_required;
            free.hl_usdc += h.min(0.) - pos.qty * hl * margin.hl_required;
        }
        Ok(free)
    }

    fn opening_qty(&self, markets: &Markets, m: &Market, losh: bool) -> Result<f64> {
        let s = &m.snap;
        let mut free = self.available_margin(markets)?;
        let okx_mark = s.okx_mark.context("missing OKX mark")?;
        let hl_oracle = s.hl_oracle.context("missing HL oracle")?;
        ensure!(okx_mark > 0. && hl_oracle > 0., "non-positive margin price");
        let planned = planned_notional(&self.cfg)?;
        let (mut qty, _) = free.size_for_hedge(
            &s.coin,
            okx_mark,
            hl_oracle,
            &m.okx_tiers,
            &m.hl_tiers,
            planned,
        )?;
        if qty <= 0. {
            return Ok(0.);
        }
        // Reserve fees and immediate close-side marking loss at the full candidate size.
        // A smaller taker order can only improve its VWAP on an ordered book.
        let preview = execute(s, losh, qty, &self.cfg, 0, 0, false);
        if !preview.hedged {
            return Ok(0.);
        }
        let mut okx = okx_mark;
        let mut hl = hl_oracle;
        for f in preview.fills {
            let close = match (f.venue, f.buy) {
                (Venue::Okx, true) => s.okx_bid,
                (Venue::Okx, false) => s.okx_ask,
                (Venue::Hl, true) => s.hl_bid,
                (Venue::Hl, false) => s.hl_ask,
            };
            let loss = (if f.buy { f.px - close } else { close - f.px }).max(0.) * qty + f.fee;
            match f.venue {
                Venue::Okx => {
                    free.okx_usdt -= loss;
                    okx = okx.max(f.px);
                }
                Venue::Hl => {
                    free.hl_usdc -= loss;
                    hl = hl.max(f.px);
                }
            }
        }
        qty = qty.min(
            free.size_for_hedge(&s.coin, okx, hl, &m.okx_tiers, &m.hl_tiers, planned)?
                .0,
        );
        Ok(qty)
    }
    fn trade(
        &mut self,
        markets: &Markets,
        m: &Market,
        losh: bool,
        closing: bool,
        now: i64,
        reason: &str,
    ) -> Result<()> {
        let s = &m.snap;
        let c = &s.coin;
        let w = &self.state.portfolio;
        let qty = if closing {
            w.positions
                .get(c)
                .with_context(|| format!("missing position for {c}"))?
                .qty
        } else {
            if !self.state.risk.can_open().0
                || w.positions.len() as i64 >= self.cfg.risk.max_concurrent_symbols
            {
                return Ok(());
            }
            match self.opening_qty(markets, m, losh) {
                Ok(q) if q > 0. => q,
                other => {
                    self.events.push(json!({"type":"skip_open","coin":c,"reason":other.err().map(|e|e.to_string()).unwrap_or_else(||"liq_buffer_or_qty".into())}));
                    return Ok(());
                }
            }
        };
        if !self.state.residuals.is_empty() {
            return Ok(());
        }
        if [&s.okx_book, &s.hl_book].iter().any(|b| {
            b.request_sent_ms.or(b.ts_ms).is_none_or(|ts| {
                !(0..=crate::config::quote_freshness_ms(&self.cfg)).contains(&(now - ts))
            })
        }) {
            self.events
                .push(json!({"type":"skip_execution","coin":c,"reason":"stale_book"}));
            return Ok(());
        }
        let ex = execute(s, losh, qty, &self.cfg, 0, 0, false);
        let w = &mut self.state.portfolio;
        for f in &ex.fills {
            match f.venue {
                Venue::Okx => {
                    w.okx_usdt -= f.fee;
                    w.fees += f.fee
                }
                Venue::Hl => {
                    w.hl_usdc -= f.fee;
                    w.fees += f.fee * self.fx
                }
            }
        }
        self.events.push(json!({"type":"exec","coin":c,"fills":ex.fills,"reason":ex.reason,"residual":ex.residual}));
        if !ex.hedged {
            if let [a, b] = &ex.fills[..] {
                let pnl = (b.px - a.px) * qty * if a.buy { 1. } else { -1. };
                match a.venue {
                    Venue::Okx => {
                        w.okx_usdt += pnl;
                        w.spread_pnl += pnl
                    }
                    Venue::Hl => {
                        w.hl_usdc += pnl;
                        w.spread_pnl += pnl * self.fx
                    }
                }
            }
            if ex.residual {
                self.state.residuals.extend(ex.fills);
                self.state.risk.hard_circuit = true;
                self.state.risk.hard_reason = format!("unflattened leg {c}");
            }
            return Ok(());
        }
        let ok = ex
            .fills
            .iter()
            .find(|f| f.venue == Venue::Okx)
            .context("missing OKX fill")?;
        let hl = ex
            .fills
            .iter()
            .find(|f| f.venue == Venue::Hl)
            .context("missing HL fill")?;
        if closing {
            self.state.funding_cursor.remove(c);
            self.state.next_okx.remove(c);
            let p = w.positions.remove(c).context("missing position")?;
            let (o, h) = p.pnl(ok.px, hl.px);
            w.okx_usdt += o;
            w.hl_usdc += h;
            w.spread_pnl += o + h * self.fx;
            self.events
                .push(json!({"type":"close","coin":c,"reason":reason,"spread":o+h*self.fx}));
        } else {
            let direction = if losh { "losh" } else { "lhso" };
            let edge = if losh {
                s.okx_ask - s.hl_bid
            } else {
                s.hl_ask - s.okx_bid
            };
            let entry_exec_bps = edge * 20000. / (s.okx_mid + s.hl_mid);
            if let Some(t) = s.okx_funding_time_ms.filter(|t| *t > now) {
                self.state.next_okx.insert(c.clone(), t);
            }
            w.positions.insert(
                c.clone(),
                Position {
                    direction: direction.into(),
                    qty,
                    opened_ms: now,
                    entry_exec_bps,
                    okx_entry_px: ok.px,
                    hl_entry_px: hl.px,
                    fees: ok.fee + hl.fee * self.fx,
                    funding: 0.,
                },
            );
            self.events.push(json!({"type":"open","coin":c,"direction":direction,"qty":qty,"entry_exec_bps":entry_exec_bps}));
        }
        Ok(())
    }
    fn context(&self, markets: &Markets, now: i64) -> Result<StrategyContext> {
        let mut ctx = StrategyContext::empty(
            now,
            self.equity(markets).context("missing strategy equity")?,
        );
        ctx.fx = Some(self.fx);
        for (c, m) in markets {
            let s = &m.snap;
            let spec = self
                .cfg
                .specs
                .get(c)
                .with_context(|| format!("missing symbol spec for {c}"))?;
            for (venue, symbol, b, mark, index) in [
                (
                    "okx",
                    &spec.okx_inst_id,
                    &s.okx_book,
                    s.okx_mark,
                    s.okx_index,
                ),
                ("hl", &spec.hl_coin, &s.hl_book, s.hl_mark, s.hl_oracle),
            ] {
                ctx.books.push(BookView {
                    venue: venue.into(),
                    symbol: symbol.clone(),
                    coin: c.clone(),
                    bid: b.bid(),
                    ask: b.ask(),
                    bid_size: b.bids.first().map(|l| l.sz_base),
                    ask_size: b.asks.first().map(|l| l.sz_base),
                    mark,
                    index,
                    ts_ms: b.ts_ms,
                    request_sent_ms: b.request_sent_ms,
                    executable: true,
                    bids: b.bids.iter().map(|l| (l.px, l.sz_base)).collect(),
                    asks: b.asks.iter().map(|l| (l.px, l.sz_base)).collect(),
                });
                if let Some(p) = self.state.portfolio.positions.get(c) {
                    let long = (venue == "okx") == (p.direction == "losh");
                    ctx.positions.push(PositionView {
                        venue: venue.into(),
                        symbol: symbol.clone(),
                        coin: c.clone(),
                        side: if long { "long" } else { "short" }.into(),
                        size: p.qty,
                        entry_px: Some(if venue == "okx" {
                            p.okx_entry_px
                        } else {
                            p.hl_entry_px
                        }),
                        opened_ms: Some(p.opened_ms),
                        tag: p.direction.clone(),
                    });
                }
            }
            ctx.funding.push(FundingView {
                coin: c.clone(),
                okx_rate: s.okx_funding_rate,
                okx_interval_hours: s.okx_interval_hours,
                okx_interval_source: "snapshot".into(),
                okx_funding_time_ms: s.okx_funding_time_ms,
                hl_hourly: s.hl_funding_hourly,
                hl_funding_time_ms: Some((now / HOUR_MS + 1) * HOUR_MS),
                settlements: vec![],
            });
        }
        Ok(ctx)
    }
    pub fn clear_confirmation(&mut self) {
        self.confirm.clear();
    }

    pub fn step(&mut self, markets: &Markets, now: i64) -> Result<()> {
        ensure!(
            self.state.residuals.is_empty(),
            "unresolved single-leg exposure"
        );
        self.fx = markets
            .values()
            .find_map(|m| m.snap.usdc_usdt_mid)
            .context("missing FX")?;
        self.settle(markets, now);
        self.observe(markets, now);
        for (c, m) in markets {
            if let Some(p) = self.state.portfolio.positions.get(c) {
                let reason = if self.state.risk.hard_circuit {
                    Some("hard_circuit")
                } else if p.unreal(&m.snap, self.fx) + p.funding - p.fees
                    <= -single_trade_loss_usd(&self.cfg)
                {
                    Some("single_trade_loss")
                } else {
                    None
                };
                if let Some(r) = reason {
                    self.trade(markets, m, p.direction != "losh", true, now, r)?;
                }
            }
        }
        if self.state.risk.hard_circuit {
            let pending_close: Vec<_> = self
                .state
                .portfolio
                .positions
                .keys()
                .filter(|c| !markets.contains_key(*c))
                .cloned()
                .collect();
            if !pending_close.is_empty() {
                self.events.push(json!({
                    "type": "hard_circuit_pending_close",
                    "coins": pending_close,
                    "reason": "missing_snapshot"
                }));
            }
        }
        self.observe(markets, now);
        if self.equity(markets).is_none() {
            self.events.push(json!({"type":"mark_unavailable"}));
            self.confirm.clear();
            return Ok(());
        }
        let mut decisions = BTreeMap::new();
        if self.cfg.strategy == "hl_okx_basis" {
            for (c, m) in markets {
                let dec = if let Some(p) = self.state.portfolio.positions.get(c) {
                    evaluate_exit(
                        &m.snap,
                        &self.cfg,
                        &p.direction,
                        p.entry_exec_bps,
                        p.opened_ms,
                        now,
                    )
                } else {
                    evaluate_entry(&m.snap, &self.cfg, now)
                };
                decisions.insert(c.clone(), dec);
            }
        } else {
            let ctx = self.context(markets, now)?;
            if !self.started {
                self.plugin.on_start(&ctx);
                self.started = true
            }
            let intents = self.plugin.on_bar(&ctx);
            for c in markets.keys() {
                let spec = self
                    .cfg
                    .specs
                    .get(c)
                    .with_context(|| format!("missing symbol spec for {c}"))?;
                let batch: Vec<_> = intents
                    .iter()
                    .filter(|i| i.symbol == spec.okx_inst_id || i.symbol == spec.hl_coin)
                    .collect();
                if batch
                    .iter()
                    .any(|i| crate::risk::intent_is_banned(&self.cfg, i))
                {
                    decisions.insert(
                        c.clone(),
                        Decision::new("reject", "blacklisted", Map::new()),
                    );
                    continue;
                }
                let o = batch.iter().find(|i| i.venue == "okx");
                let h = batch.iter().find(|i| i.venue == "hl");
                let (action, reason) = match (o, h) {
                    (Some(o), Some(h)) if batch.len() == 2 && o.side != h.side => {
                        let losh = o.side == "buy";
                        let action = match self.state.portfolio.positions.get(c) {
                            Some(p) if (p.direction == "losh") != losh => "exit",
                            Some(_) => "hold",
                            None if losh => "enter_losh",
                            None => "enter_lhso",
                        };
                        (action, o.reason.as_str())
                    }
                    _ if batch.is_empty() => ("flat", "no_intent"),
                    _ => ("flat", "plugin_intent_not_filled"),
                };
                decisions.insert(c.clone(), Decision::new(action, reason, Map::new()));
            }
        }
        self.confirm.retain(|c, _| markets.contains_key(c));
        for (c, d) in &decisions {
            if d.action == "exit" {
                let p = self
                    .state
                    .portfolio
                    .positions
                    .get(c)
                    .with_context(|| format!("missing exit position for {c}"))?;
                self.trade(
                    markets,
                    markets
                        .get(c)
                        .with_context(|| format!("missing exit market for {c}"))?,
                    p.direction != "losh",
                    true,
                    now,
                    &d.reason,
                )?;
            }
        }
        self.observe(markets, now);
        for (c, d) in decisions {
            let m = markets
                .get(&c)
                .with_context(|| format!("missing decision market for {c}"))?;
            if d.action.starts_with("enter_") && self.state.residuals.is_empty() {
                let r = &self.cfg.risk;
                let ts = m.snap.ts_ms;
                let count = self
                    .confirm
                    .get(&c)
                    .filter(|(action, last, _)| {
                        action == &d.action
                            && (r.confirm_min_gap_ms..=r.confirm_max_gap_ms).contains(&(ts - last))
                    })
                    .map_or(1, |(_, _, n)| n + 1);
                if count >= r.confirm_snapshots {
                    self.confirm.remove(&c);
                    self.trade(markets, m, d.action == "enter_losh", false, now, &d.reason)?;
                } else {
                    self.confirm
                        .insert(c.clone(), (d.action.clone(), ts, count));
                }
            } else {
                self.confirm.remove(&c);
            }
            self.signals.push((c, d));
        }
        Ok(())
    }
}
