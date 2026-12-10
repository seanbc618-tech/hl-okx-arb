//! Accounting identities and treasury exposure.
use super::{GlobalPaperConfig, GlobalPaperPosition, GlobalPaperState};
use crate::global::{
    model::{is_spot_venue, venue_settlement_quote},
    rebalance::{key, PairKey},
};
use anyhow::{ensure, Context, Result};

pub(super) fn pair(asset: &str, long: &str, short: &str) -> Result<PairKey> {
    let k = key(asset, long, short)?;
    ensure!(
        k.1 != k.2 && !is_spot_venue(&k.2),
        "invalid paper route or spot short"
    );
    mismatch(&k.1, &k.2)?;
    Ok(k)
}

pub(super) fn label(k: &PairKey) -> String {
    format!("{}|{}|{}", k.0, k.1, k.2)
}

fn mismatch(long: &str, short: &str) -> Result<bool> {
    let quote = |venue| {
        venue_settlement_quote(venue)
            .with_context(|| format!("unknown settlement quote for {venue}"))
    };
    Ok(quote(long)? != quote(short)?)
}

pub(super) fn headroom(s: &GlobalPaperState, cfg: &GlobalPaperConfig, k: &PairKey) -> Result<f64> {
    let cross = mismatch(&k.1, &k.2)?;
    let mut remaining = [
        cfg.capital_usd,
        cfg.capital_usd * (cfg.max_long_venue_pct / 100.),
        cfg.capital_usd * (cfg.max_short_venue_pct / 100.),
        cfg.capital_usd * (cfg.max_per_asset_pct / 100.),
        if cross {
            cfg.capital_usd * (cfg.max_quote_mismatch_pct / 100.)
        } else {
            f64::INFINITY
        },
    ];
    for p in s.positions.values() {
        let conditions = [
            true,
            p.long_venue == k.1,
            p.short_venue == k.2,
            p.canonical_asset == k.0,
            cross && mismatch(&p.long_venue, &p.short_venue)?,
        ];
        for (room, used) in remaining.iter_mut().zip(conditions) {
            if used {
                *room -= p.notional_usd;
            }
        }
    }
    Ok(remaining.into_iter().fold(f64::INFINITY, f64::min))
}

pub(super) fn spread(p: &GlobalPaperPosition) -> f64 {
    p.notional_usd
        * ((p.last_long_exit_price / p.entry_long_price - 1.)
            - (p.last_short_exit_price / p.entry_short_price - 1.))
}

pub(super) fn equity(s: &GlobalPaperState) -> f64 {
    s.initial_capital_usd + s.realized_spread_pnl_usd + s.realized_funding_usd - s.total_fees_usd
        + s.unrealized_spread_pnl_usd
}

pub(super) fn drawdown(peak: f64, equity: f64) -> f64 {
    ((peak - equity) / peak * 100.).max(0.)
}

pub(super) fn refresh(s: &mut GlobalPaperState) {
    s.unrealized_spread_pnl_usd = s
        .positions
        .values()
        .map(|p| p.unrealized_spread_pnl_usd)
        .sum();
    s.equity_usd = equity(s);
    s.high_water_mark_usd = s.high_water_mark_usd.max(s.equity_usd);
    s.drawdown_pct = drawdown(s.high_water_mark_usd, s.equity_usd);
    s.max_drawdown_pct = s.max_drawdown_pct.max(s.drawdown_pct);
}

pub(super) fn validate(s: &GlobalPaperState, cfg: &GlobalPaperConfig) -> Result<()> {
    let near = |a: f64, b: f64| (a - b).abs() <= 1e-9_f64.max(a.abs() * 4. * f64::EPSILON);
    ensure!(
        s.schema_version == 1 && !s.orders_submitted && s.initial_capital_usd == cfg.capital_usd,
        "invalid paper state header"
    );
    ensure!(
        [
            s.equity_usd,
            s.realized_spread_pnl_usd,
            s.realized_funding_usd,
            s.total_fees_usd,
            s.unrealized_spread_pnl_usd,
            s.high_water_mark_usd,
            s.drawdown_pct,
            s.max_drawdown_pct
        ]
        .into_iter()
        .all(f64::is_finite),
        "nonfinite paper ledger"
    );
    ensure!(
        s.total_fees_usd >= 0.
            && s.high_water_mark_usd >= s.initial_capital_usd
            && s.high_water_mark_usd >= s.equity_usd
            && s.drawdown_pct >= 0.
            && s.max_drawdown_pct >= s.drawdown_pct
            && near(s.equity_usd, equity(s))
            && near(
                s.unrealized_spread_pnl_usd,
                s.positions
                    .values()
                    .map(|p| p.unrealized_spread_pnl_usd)
                    .sum()
            )
            && near(
                s.drawdown_pct,
                drawdown(s.high_water_mark_usd, s.equity_usd)
            ),
        "paper ledger does not reconcile"
    );
    ensure!(
        s.hard_circuit
            == s.hard_circuit_reason
                .as_ref()
                .is_some_and(|r| !r.is_empty())
            && (s.hard_circuit || s.max_drawdown_pct < cfg.hard_drawdown_pct)
            && s.soft_circuit == (s.drawdown_pct >= cfg.soft_drawdown_pct),
        "invalid circuit state"
    );
    ensure!(
        (s.poll_count == 0) == s.last_ts_ms.is_none(),
        "invalid paper poll sequence"
    );
    for (name, p) in &s.positions {
        let k = pair(&p.canonical_asset, &p.long_venue, &p.short_venue)?;
        ensure!(
            *name == label(&k)
                && (&p.canonical_asset, &p.long_venue, &p.short_venue) == (&k.0, &k.1, &k.2)
                && [
                    p.notional_usd,
                    p.entry_long_price,
                    p.entry_short_price,
                    p.last_long_exit_price,
                    p.last_short_exit_price
                ]
                .into_iter()
                .all(|v| v.is_finite() && v > 0.)
                && p.entry_ts_ms <= p.last_mark_ts_ms
                && s.last_ts_ms.is_some_and(|ts| p.last_mark_ts_ms <= ts),
            "invalid paper position {name}"
        );
        ensure!(
            [
                p.entry_fees_usd,
                p.accrued_funding_usd,
                p.peak_unrealized_pnl_usd,
                p.current_dd_bps,
                p.unrealized_spread_pnl_usd
            ]
            .into_iter()
            .all(f64::is_finite)
                && p.entry_fees_usd >= 0.
                && p.peak_unrealized_pnl_usd >= 0.
                && p.peak_unrealized_pnl_usd >= p.unrealized_spread_pnl_usd
                && near(p.unrealized_spread_pnl_usd, spread(p))
                && near(p.current_dd_bps, position_dd(p))
                && headroom(s, cfg, &k)? >= -1e-9,
            "paper position does not reconcile {name}"
        );
    }
    Ok(())
}

fn position_dd(p: &GlobalPaperPosition) -> f64 {
    (p.peak_unrealized_pnl_usd - p.unrealized_spread_pnl_usd) / p.notional_usd * 10_000.
}

pub(super) fn mark(p: &mut GlobalPaperPosition, ts: i64, (long, short): (f64, f64)) {
    p.last_mark_ts_ms = ts;
    p.last_long_exit_price = long;
    p.last_short_exit_price = short;
    p.unrealized_spread_pnl_usd = spread(p);
    p.peak_unrealized_pnl_usd = p.peak_unrealized_pnl_usd.max(p.unrealized_spread_pnl_usd);
    p.current_dd_bps = position_dd(p);
}

// JSON's default number decoder can round by one ULP. Checkpoints store
// shortest round-trip decimal strings and use Rust's correctly rounded parser.
pub(super) mod decimal {
    use serde::{de::Error, Deserialize, Deserializer, Serializer};

    pub fn serialize<S: Serializer>(value: &f64, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_str(&format!("{value:?}"))
    }

    pub fn deserialize<'de, D: Deserializer<'de>>(deserializer: D) -> Result<f64, D::Error> {
        String::deserialize(deserializer)?
            .parse()
            .map_err(D::Error::custom)
    }
}
