//! Executable-book entry and exit for the locked HL+OKX basis plugin.
//! Candle backtests do not call this. They use the close stand-in instead.
//!
//! A missing funding print on this path matches the existing Python gate,
//! which treats a missing executable-book rate as no add-on (`or 0`). The
//! scanner and the funding plugins do not do that: a missing rate stays unknown.

use serde_json::{Map, Number, Value};

use crate::config::{
    converge_bps, entry_threshold_bps, planned_notional, quote_freshness_ms, stop_adverse_bps,
    symbol_spec, Config,
};
use crate::timeutil::HOUR_MS;
use crate::types::{Book, Decision, Level};
use crate::universe::{is_banned_from_cfg, same_underlying_ok};

#[derive(serde::Serialize, serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Snapshot {
    pub coin: String,
    pub ts_ms: i64,
    pub okx_bid: f64,
    pub okx_ask: f64,
    pub okx_mid: f64,
    pub okx_index: Option<f64>,
    pub okx_mark: Option<f64>,
    pub hl_bid: f64,
    pub hl_ask: f64,
    pub hl_mid: f64,
    pub hl_oracle: Option<f64>,
    pub hl_mark: Option<f64>,
    pub okx_book: Book,
    pub hl_book: Book,
    pub okx_funding_rate: Option<f64>,
    pub okx_funding_time_ms: Option<i64>,
    pub okx_interval_hours: Option<f64>,
    pub hl_funding_hourly: Option<f64>,
    pub usdc_usdt_mid: Option<f64>,
}

fn num(x: f64) -> Value {
    Number::from_f64(x)
        .map(Value::Number)
        .unwrap_or(Value::Null)
}

fn bps(num_v: f64, den: f64) -> Option<f64> {
    if den == 0.0 {
        None
    } else {
        Some(num_v / den * 10000.0)
    }
}

fn local_premium_okx(s: &Snapshot) -> Option<f64> {
    let idx = s.okx_index.filter(|v| *v != 0.0)?;
    bps(s.okx_mid - idx, idx)
}

fn local_premium_hl(s: &Snapshot) -> Option<f64> {
    let idx = s.hl_oracle.filter(|v| *v != 0.0)?;
    bps(s.hl_mid - idx, idx)
}

fn local_spread_bps(s: &Snapshot) -> Option<f64> {
    Some(local_premium_okx(s)? - local_premium_hl(s)?)
}

fn avg_mid(s: &Snapshot) -> f64 {
    (s.okx_mid + s.hl_mid) / 2.0
}

fn exec_losh_bps(s: &Snapshot) -> Option<f64> {
    bps(s.okx_ask - s.hl_bid, avg_mid(s))
}

fn exec_lhso_bps(s: &Snapshot) -> Option<f64> {
    bps(s.hl_ask - s.okx_bid, avg_mid(s))
}

// A fill at now cannot receive a settlement at now. A settlement at
// the planned close is included, matching the settlement-before-exit order.
fn committed_funding_8h_bps(s: &Snapshot, now_ms: i64, max_hold_hours: f64) -> f64 {
    let close_ms = now_ms.saturating_add((max_hold_hours * HOUR_MS as f64) as i64);
    let next_hl = now_ms
        .div_euclid(HOUR_MS)
        .checked_add(1)
        .and_then(|hour| hour.checked_mul(HOUR_MS));
    let committed = |settlement: Option<i64>, rate: Option<f64>| {
        settlement
            .filter(|&ts| now_ms < ts && ts <= close_ms)
            .and(rate)
            .unwrap_or(0.0)
    };
    (committed(next_hl, s.hl_funding_hourly) - committed(s.okx_funding_time_ms, s.okx_funding_rate))
        * 10_000.0
}

pub fn depth_within_bps(levels: &[Level], mid: f64, band_bps: f64, side: &str) -> f64 {
    if levels.is_empty() || mid <= 0.0 {
        return 0.0;
    }
    let band = band_bps / 10000.0;
    let mut total = 0.0;
    for lv in levels {
        let mut move_ = if side == "bid" {
            (mid - lv.px) / mid
        } else {
            (lv.px - mid) / mid
        };
        if move_ < -1e-12 {
            move_ = 0.0;
        }
        if move_ <= band + 1e-12 {
            total += lv.px * lv.sz_base;
        } else {
            return total;
        }
    }
    total
}

fn book_age_ms(book: &Book, now_ms: i64) -> Option<i64> {
    if let Some(sent) = book.request_sent_ms {
        return Some(now_ms - sent);
    }
    book.ts_ms.map(|ts| now_ms - ts)
}

fn depth_ok(
    s: &Snapshot,
    cfg: &Config,
    direction: &str,
    notional: f64,
) -> (bool, Map<String, Value>) {
    let (d_okx, d_hl) = if direction == "losh" {
        (
            depth_within_bps(&s.okx_book.asks, s.okx_mid, 2.0, "ask"),
            depth_within_bps(&s.hl_book.bids, s.hl_mid, 2.0, "bid"),
        )
    } else {
        (
            depth_within_bps(&s.okx_book.bids, s.okx_mid, 2.0, "bid"),
            depth_within_bps(&s.hl_book.asks, s.hl_mid, 2.0, "ask"),
        )
    };
    let mut info = Map::new();
    info.insert("okx_depth_2bps".into(), num(d_okx));
    info.insert("hl_depth_2bps".into(), num(d_hl));
    info.insert("planned_notional".into(), num(notional));
    let general = cfg.risk.depth_multiple_general;
    if d_okx.min(d_hl) < general * notional {
        info.insert("fail".into(), Value::String("general_depth".into()));
        return (false, info);
    }
    let mut mult = symbol_spec(cfg, &s.coin)
        .ok()
        .and_then(|sp| sp.enforce_2bps_depth_multiple);
    if s.coin == "SOL" && mult.is_none() {
        mult = Some(cfg.risk.sol_depth_2bps_multiple);
    }
    if let Some(mult) = mult {
        if d_okx.min(d_hl) < mult * notional {
            info.insert(
                "fail".into(),
                Value::String("sol_or_special_2bps_depth".into()),
            );
            return (false, info);
        }
    }
    (true, info)
}

pub fn evaluate_entry(s: &Snapshot, cfg: &Config, now_ms: i64) -> Decision {
    let ntl = planned_notional(cfg).unwrap_or(0.0);
    if is_banned_from_cfg(&s.coin, cfg) {
        return Decision::new("reject", "blacklist", Map::new());
    }
    let spec = match symbol_spec(cfg, &s.coin) {
        Ok(spec) => spec,
        Err(_) => return Decision::new("reject", "unknown_symbol", Map::new()),
    };
    if is_banned_from_cfg(&spec.okx_inst_id, cfg) || is_banned_from_cfg(&spec.hl_coin, cfg) {
        return Decision::new("reject", "blacklist", Map::new());
    }
    if !same_underlying_ok(&spec.okx_inst_id, &spec.hl_coin, &s.coin, cfg) {
        return Decision::new("reject", "underlying_mismatch", Map::new());
    }
    let thr = entry_threshold_bps(cfg, &s.coin);
    let losh = exec_losh_bps(s);
    let lhso = exec_lhso_bps(s);
    let loc = local_spread_bps(s);
    let mut details = Map::new();
    details.insert("exec_losh_bps".into(), losh.map(num).unwrap_or(Value::Null));
    details.insert("exec_lhso_bps".into(), lhso.map(num).unwrap_or(Value::Null));
    details.insert(
        "local_spread_bps".into(),
        loc.map(num).unwrap_or(Value::Null),
    );
    details.insert("threshold_bps".into(), num(thr));
    if !s.usdc_usdt_mid.is_some_and(|fx| fx.is_finite() && fx > 0.0) {
        return Decision::new("reject", "missing_fx", details);
    }
    for book in [&s.okx_book, &s.hl_book] {
        if !book
            .bid()
            .zip(book.ask())
            .is_some_and(|(bid, ask)| bid.is_finite() && ask.is_finite() && bid > 0.0 && bid <= ask)
        {
            return Decision::new("reject", "invalid_book", details);
        }
    }
    if let Some(fx_mid) = s.usdc_usdt_mid {
        let fx = (fx_mid - 1.0) * 10000.0;
        details.insert("usdc_usdt_bps".into(), num(fx));
        if fx.abs() > cfg.risk.usdc_usdt_halt_bps {
            return Decision::new("reject", "usdc_usdt_halt", details);
        }
    }
    if let (Some(mark), mid) = (s.okx_mark.filter(|m| *m != 0.0), s.okx_mid) {
        if mid != 0.0
            && bps(mark - mid, mid).unwrap_or(0.0).abs() > cfg.risk.mark_mid_diverge_halt_bps
        {
            return Decision::new("reject", "okx_mark_mid_diverge", details);
        }
    }
    if let (Some(mark), mid) = (s.hl_mark.filter(|m| *m != 0.0), s.hl_mid) {
        if mid != 0.0
            && bps(mark - mid, mid).unwrap_or(0.0).abs() > cfg.risk.mark_mid_diverge_halt_bps
        {
            return Decision::new("reject", "hl_mark_mid_diverge", details);
        }
    }
    if let Some(interval) = s.okx_interval_hours {
        details.insert("okx_interval_hours".into(), num(interval));
        if interval.is_finite() && interval > 0.0 && interval < 8.0 {
            return Decision::new("reject", "okx_accelerated_funding_interval", details);
        }
    }
    if let Some(ft) = s.okx_funding_time_ms {
        let dt = ft - now_ms;
        if dt >= 0 && dt as f64 <= cfg.risk.okx_funding_blackout_seconds * 1000.0 {
            return Decision::new("reject", "okx_funding_blackout", details);
        }
    }
    let next_hour = ((now_ms / 3_600_000) + 1) * 3_600_000;
    if next_hour - now_ms >= 0
        && (next_hour - now_ms) as f64 <= cfg.risk.hl_funding_blackout_seconds * 1000.0
    {
        return Decision::new("reject", "hl_funding_blackout", details);
    }
    let stale = quote_freshness_ms(cfg);
    details.insert("quote_freshness_ms".into(), num(stale as f64));
    for (name, bk) in [("okx", &s.okx_book), ("hl", &s.hl_book)] {
        let age = book_age_ms(bk, now_ms);
        details.insert(
            format!("{name}_book_age_ms"),
            age.map(|a| num(a as f64)).unwrap_or(Value::Null),
        );
        if age.is_some_and(|age| age > stale) {
            return Decision::new("reject", &format!("{name}_book_stale"), details);
        }
    }
    let (Some(losh), Some(lhso)) = (losh, lhso) else {
        return Decision::new("reject", "missing_exec", details);
    };
    let funding_losh = committed_funding_8h_bps(s, now_ms, cfg.risk.max_hold_hours);
    details.insert("committed_funding_losh_bps".into(), num(funding_losh));
    let edge_losh = -losh + funding_losh;
    let edge_lhso = -lhso - funding_losh;
    details.insert("edge_losh_bps".into(), num(edge_losh));
    details.insert("edge_lhso_bps".into(), num(edge_lhso));
    let mut cand = Vec::new();
    if edge_losh >= thr {
        cand.push(("enter_losh", edge_losh));
    }
    if edge_lhso >= thr {
        cand.push(("enter_lhso", edge_lhso));
    }
    if cand.is_empty() {
        return Decision::new("flat", "below_threshold_stay_flat", details);
    }
    cand.sort_by(|a, b| b.1.partial_cmp(&a.1).unwrap_or(std::cmp::Ordering::Equal));
    let (action, edge) = cand[0];
    let direction = if action == "enter_losh" {
        "losh"
    } else {
        "lhso"
    };
    let conflict = cfg.risk.local_exec_conflict_abort_bps;
    if let Some(loc) = loc {
        if loc > 0.0 && direction == "losh" && loc.abs() > conflict {
            return Decision::new("reject", "local_exec_conflict", details);
        }
        if loc < 0.0 && direction == "lhso" && loc.abs() > conflict {
            return Decision::new("reject", "local_exec_conflict", details);
        }
    }
    let (ok, dinfo) = depth_ok(s, cfg, direction, ntl);
    for (k, v) in dinfo {
        details.insert(k, v);
    }
    if !ok {
        let fail = details
            .get("fail")
            .and_then(|v| v.as_str())
            .unwrap_or("insufficient_depth")
            .to_string();
        return Decision::new("reject", &fail, details);
    }
    details.insert("selected_edge_bps".into(), num(edge));
    Decision::new(action, "threshold_met", details)
}

pub fn evaluate_exit(
    s: &Snapshot,
    cfg: &Config,
    direction: &str,
    entry_exec_bps: f64,
    opened_ms: i64,
    now_ms: i64,
) -> Decision {
    let losh = exec_losh_bps(s);
    let lhso = exec_lhso_bps(s);
    let cur = if direction == "losh" { losh } else { lhso };
    let mut details = Map::new();
    details.insert("direction".into(), Value::String(direction.into()));
    details.insert("entry_exec_bps".into(), num(entry_exec_bps));
    details.insert(
        "current_exec_bps".into(),
        cur.map(num).unwrap_or(Value::Null),
    );
    let Some(cur) = cur else {
        return Decision::new("exit", "missing_exec_abnormal", details);
    };
    let adverse = cur - entry_exec_bps;
    let stop = stop_adverse_bps(cfg, &s.coin);
    details.insert("adverse_bps".into(), num(adverse));
    details.insert("stop_bps".into(), num(stop));
    if adverse >= stop {
        return Decision::new("exit", "stop_adverse", details);
    }
    let tp = converge_bps(cfg, &s.coin);
    if cur.abs() <= tp {
        return Decision::new("exit", "converged", details);
    }
    let age_h = (now_ms - opened_ms) as f64 / 3_600_000.0;
    details.insert("hold_hours".into(), num(age_h));
    if age_h >= cfg.risk.hard_hold_hours {
        return Decision::new("exit", "hard_hold_cap", details);
    }
    if age_h >= cfg.risk.max_hold_hours {
        return Decision::new("exit", "max_hold_cap", details);
    }
    // Preserve the existing funding-reversal exit indicator.
    let net = s.hl_funding_hourly.unwrap_or(0.0) - s.okx_funding_rate.unwrap_or(0.0);
    let fund = if direction == "losh" { net } else { -net } * 10_000.0;
    details.insert("committed_funding_bps".into(), num(fund));
    if fund <= -cfg.risk.funding_reversal_8h_bps && -cur < cfg.fees.major_entry_threshold_bps / 2.0
    {
        return Decision::new("exit", "funding_reversal", details);
    }
    Decision::new("hold", "no_exit_trigger", details)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::paper::acceptance::fixture;

    #[test]
    fn entry_guards_reject_invalid_market_boundaries() -> anyhow::Result<()> {
        let cfg = crate::config::load_config(None)?;
        let snapshot = |ts| fixture(ts, 99.5, 100.).remove("BTC").unwrap().snap;
        let now = 60000;
        assert_eq!(
            evaluate_entry(&snapshot(now), &cfg, now).action,
            "enter_losh"
        );
        for (okx, reason) in [(true, "okx_book_stale"), (false, "hl_book_stale")] {
            let mut s = snapshot(now);
            let book = if okx { &mut s.okx_book } else { &mut s.hl_book };
            book.request_sent_ms = Some(now - 5001);
            assert_eq!(evaluate_entry(&s, &cfg, now).reason, reason);
        }
        assert_eq!(
            evaluate_entry(&snapshot(now - 5000), &cfg, now).action,
            "enter_losh"
        );
        let mut s = snapshot(now);
        s.okx_funding_time_ms = Some(now + 30000);
        assert_eq!(evaluate_entry(&s, &cfg, now).reason, "okx_funding_blackout");
        let now = HOUR_MS - 5000;
        assert_eq!(
            evaluate_entry(&snapshot(now), &cfg, now).reason,
            "hl_funding_blackout"
        );
        let now = 60000;
        let mut s = snapshot(now);
        s.okx_mark = Some(101.);
        assert_eq!(evaluate_entry(&s, &cfg, now).reason, "okx_mark_mid_diverge");
        s.okx_mark = Some(s.okx_mid);
        s.hl_mark = Some(101.);
        assert_eq!(evaluate_entry(&s, &cfg, now).reason, "hl_mark_mid_diverge");
        for coin in ["SKHYNIX", "skhx", "SkHy"] {
            let mut s = snapshot(now);
            s.coin = coin.into();
            assert_eq!(evaluate_entry(&s, &cfg, now).reason, "blacklist");
        }
        let mut s = snapshot(now);
        s.usdc_usdt_mid = None;
        assert_eq!(evaluate_entry(&s, &cfg, now).reason, "missing_fx");
        let mut s = snapshot(now);
        s.okx_book.asks[0].sz_base = 0.001;
        assert_eq!(evaluate_entry(&s, &cfg, now).reason, "general_depth");
        s.okx_book.asks[0].px = s.okx_book.bids[0].px - 0.01;
        assert_eq!(evaluate_entry(&s, &cfg, now).reason, "invalid_book");
        s.okx_book.asks.clear();
        assert_eq!(evaluate_entry(&s, &cfg, now).reason, "invalid_book");
        Ok(())
    }
}
