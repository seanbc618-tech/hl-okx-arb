//! Strategy plugins. Each one implements on_start / on_bar / on_stop.
//! Shared risk is checked in the constructor and again by the host.
//! None of these plugins can bypass the wrapper, and none sends an order.

use anyhow::{bail, Result};
use serde_json::{json, Map, Value};
use std::collections::BTreeMap;

use crate::config::venue_symbol;
use crate::config::{
    converge_bps, entry_threshold_bps, param_f64, param_i64, param_str, stop_adverse_bps, Config,
};
use crate::funding::{carry_decision, known_edge_bps, snap_okx_interval_hours};
use crate::risk::{
    per_venue_notional, round_trip_hurdle_bps, LOCKED_HARD_HOLD_H, LOCKED_MAX_HOLD_H,
};
use crate::signals::{evaluate_entry, evaluate_exit, Snapshot};
use crate::strategy::Strategy;
use crate::timeutil::{DAY_MS, HOUR_MS};
use crate::types::{
    book_for, coins_in, funding_for, hedge_position, pair_position, single_position, Book,
    BookView, Intent, Level, StrategyContext,
};
use crate::universe::is_banned_from_cfg;
use crate::venues::clock::edge_from_projected;
use crate::venues::costs::pair_cost;
use crate::venues::registry::{get_venue, is_locked_hl_okx};

fn mid_spread_bps(okx: f64, hl: f64) -> Option<f64> {
    if !okx.is_finite() || !hl.is_finite() || okx <= 0.0 || hl <= 0.0 {
        return None;
    }
    let mid = (okx + hl) / 2.0;
    if !mid.is_finite() || mid == 0.0 {
        None
    } else {
        Some((okx - hl) / mid * 10000.0)
    }
}

fn clamp_hold(cfg: &Config) -> (f64, f64) {
    (
        cfg.risk.max_hold_hours.min(LOCKED_MAX_HOLD_H),
        cfg.risk.hard_hold_hours.min(LOCKED_HARD_HOLD_H),
    )
}

fn book_mid(book: &BookView) -> Option<f64> {
    match (book.bid, book.ask) {
        (Some(b), Some(a)) => Some((b + a) / 2.0),
        (Some(b), None) => Some(b),
        (None, Some(a)) => Some(a),
        _ => None,
    }
}

fn price_two(ctx: &StrategyContext, coin: &str) -> Option<f64> {
    let mut vals = Vec::new();
    for venue in ["okx", "hl"] {
        if let Some(book) = book_for(ctx, venue, coin) {
            if let (Some(b), Some(a)) = (book.bid, book.ask) {
                vals.push((b + a) / 2.0);
            } else if let Some(b) = book.bid {
                vals.push(b);
            }
        }
    }
    if vals.is_empty() {
        None
    } else {
        Some(vals.iter().sum::<f64>() / vals.len() as f64)
    }
}

pub struct HlOkxBasis {
    cfg: Config,
    entry_spread: BTreeMap<String, f64>,
    entry_exec: BTreeMap<String, f64>,
    opened: BTreeMap<String, i64>,
}

impl HlOkxBasis {
    pub const SUMMARY: &'static str = "Same-underlying OKX USDT vs HL USDC perpetual hedge. Coin-equal, taker, 32 bps majors / 40 bps alts, 24h hold / 48h hard cap.";

    pub fn new(cfg: &Config) -> Result<Self> {
        crate::risk::assert_shared_caps(cfg)?;
        Ok(Self {
            cfg: cfg.clone(),
            entry_spread: BTreeMap::new(),
            entry_exec: BTreeMap::new(),
            opened: BTreeMap::new(),
        })
    }

    fn size(&self, px: f64) -> f64 {
        if !px.is_finite() || px <= 0.0 {
            0.0
        } else {
            per_venue_notional(&self.cfg, None).unwrap_or(0.0) / px
        }
    }

    fn legs(
        &self,
        coin: &str,
        direction: &str,
        size: f64,
        reason: &str,
        closing: bool,
    ) -> Vec<Intent> {
        if size <= 0.0 {
            return Vec::new();
        }
        let Ok(okx_s) = venue_symbol(&self.cfg, coin, "okx") else {
            return Vec::new();
        };
        let Ok(hl_s) = venue_symbol(&self.cfg, coin, "hl") else {
            return Vec::new();
        };
        let (okx_side, hl_side) = match (direction, closing) {
            ("losh", false) | ("lhso", true) => ("buy", "sell"),
            _ => ("sell", "buy"),
        };
        vec![
            Intent::market("okx", okx_s, okx_side, size, reason),
            Intent::market("hl", hl_s, hl_side, size, reason),
        ]
    }

    fn snapshot(&self, ctx: &StrategyContext, coin: &str) -> Option<Snapshot> {
        let okx = book_for(ctx, "okx", coin)?;
        let hl = book_for(ctx, "hl", coin)?;
        if !okx.executable
            || !hl.executable
            || okx.bids.is_empty()
            || okx.asks.is_empty()
            || hl.bids.is_empty()
            || hl.asks.is_empty()
        {
            return None;
        }
        let (okx_bid, okx_ask, hl_bid, hl_ask) = (okx.bid?, okx.ask?, hl.bid?, hl.ask?);
        let fund = funding_for(ctx, coin);
        let to_book = |view: &BookView| Book {
            bids: view
                .bids
                .iter()
                .map(|(px, sz)| Level {
                    px: *px,
                    sz_base: *sz,
                })
                .collect(),
            asks: view
                .asks
                .iter()
                .map(|(px, sz)| Level {
                    px: *px,
                    sz_base: *sz,
                })
                .collect(),
            ts_ms: view.ts_ms,
            request_sent_ms: view.request_sent_ms,
        };
        Some(Snapshot {
            coin: coin.into(),
            ts_ms: ctx.now_ms,
            okx_bid,
            okx_ask,
            okx_mid: (okx_bid + okx_ask) / 2.0,
            okx_index: okx.index,
            okx_mark: okx.mark,
            hl_bid,
            hl_ask,
            hl_mid: (hl_bid + hl_ask) / 2.0,
            hl_oracle: hl.index,
            hl_mark: hl.mark,
            okx_book: to_book(okx),
            hl_book: to_book(hl),
            okx_funding_rate: fund.and_then(|f| f.okx_rate),
            okx_funding_time_ms: fund.and_then(|f| f.okx_funding_time_ms),
            okx_interval_hours: fund.and_then(|f| f.okx_interval_hours),
            hl_funding_hourly: fund.and_then(|f| f.hl_hourly),
            usdc_usdt_mid: ctx.fx,
        })
    }

    fn executable(&mut self, ctx: &StrategyContext, coin: &str, snap: &Snapshot) -> Vec<Intent> {
        if let Some((direction, size, opened)) = hedge_position(ctx, coin) {
            let opened_ms =
                opened.unwrap_or_else(|| self.opened.get(coin).copied().unwrap_or(ctx.now_ms));
            let entry_exec = self.entry_exec.get(coin).copied().unwrap_or(0.0);
            let dec = evaluate_exit(
                snap, &self.cfg, &direction, entry_exec, opened_ms, ctx.now_ms,
            );
            let (max_h, hard_h) = clamp_hold(&self.cfg);
            let age_h = (ctx.now_ms.saturating_sub(opened_ms)) as f64 / HOUR_MS as f64;
            if dec.action == "exit" || age_h >= hard_h || age_h >= max_h {
                let reason = if dec.action == "exit" {
                    dec.reason
                } else if age_h >= hard_h {
                    "hard_hold_cap".into()
                } else {
                    "max_hold_cap".into()
                };
                self.entry_exec.remove(coin);
                self.opened.remove(coin);
                return self.legs(
                    coin,
                    &direction,
                    size,
                    &format!("hl_okx_basis:{reason}"),
                    true,
                );
            }
            return Vec::new();
        }
        let dec = evaluate_entry(snap, &self.cfg, ctx.now_ms);
        if dec.action != "enter_losh" && dec.action != "enter_lhso" {
            return Vec::new();
        }
        let direction = if dec.action == "enter_losh" {
            "losh"
        } else {
            "lhso"
        };
        let px = if snap.okx_mid != 0.0 {
            snap.okx_mid
        } else {
            snap.hl_mid
        };
        let size = self.size(px);
        let key = if direction == "losh" {
            "exec_losh_bps"
        } else {
            "exec_lhso_bps"
        };
        self.entry_exec
            .insert(coin.into(), dec.detail_f64(key).unwrap_or(0.0));
        self.opened.insert(coin.into(), ctx.now_ms);
        self.legs(
            coin,
            direction,
            size,
            &format!("hl_okx_basis:{direction}"),
            false,
        )
    }

    pub fn candle_decide(
        &mut self,
        ctx: &StrategyContext,
        coin: &str,
        sp: f64,
        confirmed: bool,
    ) -> Vec<Intent> {
        let name = if confirmed {
            "confirmed_hl_okx_basis"
        } else {
            "hl_okx_basis"
        };
        if let Some((direction, size, opened)) = hedge_position(ctx, coin) {
            let opened_ms = self
                .opened
                .get(coin)
                .copied()
                .unwrap_or_else(|| opened.unwrap_or(ctx.now_ms));
            let entry = self.entry_spread.get(coin).copied().unwrap_or(sp);
            let adverse = if direction == "losh" {
                sp - entry
            } else {
                entry - sp
            };
            let (max_h, hard_h) = clamp_hold(&self.cfg);
            let age_h = (ctx.now_ms.saturating_sub(opened_ms)) as f64 / HOUR_MS as f64;
            let reason = if adverse >= stop_adverse_bps(&self.cfg, coin) {
                Some("stop_adverse")
            } else if sp.abs() <= converge_bps(&self.cfg, coin) {
                Some("converged")
            } else if age_h >= hard_h {
                Some("hard_hold_cap")
            } else if age_h >= max_h {
                Some("max_hold_cap")
            } else {
                None
            };
            if let Some(reason) = reason {
                self.entry_spread.remove(coin);
                self.opened.remove(coin);
                return self.legs(coin, &direction, size, &format!("{name}:{reason}"), true);
            }
            return Vec::new();
        }
        let thr = entry_threshold_bps(&self.cfg, coin);
        if sp.abs() < thr {
            return Vec::new();
        }
        let direction = if sp < 0.0 { "losh" } else { "lhso" };
        let okx = book_for(ctx, "okx", coin)
            .and_then(|b| b.bid)
            .unwrap_or(0.0);
        let hl = book_for(ctx, "hl", coin).and_then(|b| b.bid).unwrap_or(0.0);
        let size = self.size((okx + hl) / 2.0);
        self.entry_spread.insert(coin.into(), sp);
        self.opened.insert(coin.into(), ctx.now_ms);
        self.legs(coin, direction, size, &format!("{name}:{direction}"), false)
    }

    fn candle(&mut self, ctx: &StrategyContext, coin: &str) -> Vec<Intent> {
        let Some(okx) = book_for(ctx, "okx", coin) else {
            return Vec::new();
        };
        let Some(hl) = book_for(ctx, "hl", coin) else {
            return Vec::new();
        };
        let (Some(ob), Some(hb)) = (okx.bid, hl.bid) else {
            return Vec::new();
        };
        let Some(sp) = mid_spread_bps(ob, hb) else {
            return Vec::new();
        };
        self.candle_decide(ctx, coin, sp, false)
    }
}

impl Strategy for HlOkxBasis {
    fn name(&self) -> &'static str {
        "hl_okx_basis"
    }
    fn summary(&self) -> &'static str {
        Self::SUMMARY
    }
    fn on_start(&mut self, _ctx: &StrategyContext) {
        self.entry_spread.clear();
        self.entry_exec.clear();
        self.opened.clear();
    }
    fn on_stop(&mut self, ctx: &StrategyContext) -> Vec<Intent> {
        let mut out = Vec::new();
        for coin in coins_in(ctx) {
            if let Some((direction, size, _)) = hedge_position(ctx, &coin) {
                out.extend(self.legs(&coin, &direction, size, "hl_okx_basis:stop", true));
            }
        }
        out
    }
    fn on_bar(&mut self, ctx: &StrategyContext) -> Vec<Intent> {
        let mut out = Vec::new();
        let coins = coins_in(ctx);
        for coin in coins {
            if let Some(snap) = self.snapshot(ctx, &coin) {
                out.extend(self.executable(ctx, &coin, &snap));
            } else {
                out.extend(self.candle(ctx, &coin));
            }
        }
        out
    }
}

pub struct ConfirmedHlOkxBasis {
    inner: HlOkxBasis,
    prev_spread: BTreeMap<String, f64>,
}

impl ConfirmedHlOkxBasis {
    pub const SUMMARY: &'static str = "Same HL-OKX taker hedge as hl_okx_basis, but a candle entry needs two consecutive hourly closes past 32/40 bps with the same sign. Stop, 24h/48h hold, and taker-plus-slip costs are unchanged.";

    pub fn new(cfg: &Config) -> Result<Self> {
        Ok(Self {
            inner: HlOkxBasis::new(cfg)?,
            prev_spread: BTreeMap::new(),
        })
    }

    fn confirmed(&self, coin: &str, sp: f64, prev: Option<f64>) -> bool {
        let Some(prev) = prev else {
            return false;
        };
        let thr = entry_threshold_bps(&self.inner.cfg, coin);
        if sp.abs() < thr || prev.abs() < thr {
            return false;
        }
        (sp < 0.0 && prev < 0.0) || (sp > 0.0 && prev > 0.0)
    }
}

impl Strategy for ConfirmedHlOkxBasis {
    fn name(&self) -> &'static str {
        "confirmed_hl_okx_basis"
    }
    fn summary(&self) -> &'static str {
        Self::SUMMARY
    }
    fn on_start(&mut self, ctx: &StrategyContext) {
        self.inner.on_start(ctx);
        self.prev_spread.clear();
    }
    fn on_stop(&mut self, ctx: &StrategyContext) -> Vec<Intent> {
        let mut out = Vec::new();
        for coin in coins_in(ctx) {
            if let Some((direction, size, _)) = hedge_position(ctx, &coin) {
                out.extend(self.inner.legs(
                    &coin,
                    &direction,
                    size,
                    "confirmed_hl_okx_basis:stop",
                    true,
                ));
            }
        }
        out
    }
    fn on_bar(&mut self, ctx: &StrategyContext) -> Vec<Intent> {
        let mut out = Vec::new();
        for coin in coins_in(ctx) {
            if let Some(snap) = self.inner.snapshot(ctx, &coin) {
                out.extend(self.inner.executable(ctx, &coin, &snap));
                continue;
            }
            let Some(okx) = book_for(ctx, "okx", &coin) else {
                continue;
            };
            let Some(hl) = book_for(ctx, "hl", &coin) else {
                continue;
            };
            let (Some(ob), Some(hb)) = (okx.bid, hl.bid) else {
                continue;
            };
            let Some(sp) = mid_spread_bps(ob, hb) else {
                continue;
            };
            let prev = self.prev_spread.get(&coin).copied();
            let held = hedge_position(ctx, &coin).is_some();
            if held || self.confirmed(&coin, sp, prev) {
                // When not held, candle_decide still checks the threshold. The
                // confirmation gate is the extra condition above.
                if held || self.confirmed(&coin, sp, prev) {
                    out.extend(self.inner.candle_decide(ctx, &coin, sp, true));
                }
            }
            self.prev_spread.insert(coin, sp);
        }
        out
    }
}

struct CarryState {
    cfg: Config,
    name: &'static str,
    params: Map<String, Value>,
    hurdle_bps: f64,
    opened: BTreeMap<String, i64>,
    dir: BTreeMap<String, String>,
    diagnostics: Value,
    planned_hold_h: f64,
    hard_hold_h: f64,
    review_days: f64,
    patient: bool,
}

impl CarryState {
    fn decision(&self, ctx: &StrategyContext, coin: &str) -> Result<Value> {
        let fund = funding_for(ctx, coin);
        let interval = fund.and_then(|f| {
            snap_okx_interval_hours(f.okx_interval_hours.filter(|hours| hours.is_finite()))
        });
        let edge = known_edge_bps(
            ctx.now_ms,
            self.hold_ms(),
            fund.and_then(|f| f.okx_rate),
            fund.and_then(|f| f.okx_funding_time_ms),
            interval,
            fund.and_then(|f| f.hl_hourly),
            fund.and_then(|f| f.hl_funding_time_ms),
        );
        let decided = carry_decision(edge, &self.cfg, Some(&self.params))?;
        Ok(json!({
            "direction": decided.edge.direction,
            "best_bps": decided.edge.best_bps,
            "enter": decided.enter,
            "hurdle_bps": decided.hurdle_bps,
            "taker_round_trip_bps": decided.taker_round_trip_bps,
            "slip_buffer_bps": decided.slip_buffer_bps,
            "scored_okx": decided.edge.scored_okx,
            "scored_hl": decided.edge.scored_hl,
            "hl_hourly_times_8_used": false,
            "okx_interval_source": fund.map(|f| f.okx_interval_source.clone()).unwrap_or_default(),
        }))
    }

    fn hold_ms(&self) -> i64 {
        if self.patient {
            (self.review_days * DAY_MS as f64) as i64
        } else {
            (self.planned_hold_h * HOUR_MS as f64) as i64
        }
    }

    fn open_legs(&self, coin: &str, direction: &str, size: f64, reason: &str) -> Vec<Intent> {
        let Ok(okx_s) = venue_symbol(&self.cfg, coin, "okx") else {
            return Vec::new();
        };
        let Ok(hl_s) = venue_symbol(&self.cfg, coin, "hl") else {
            return Vec::new();
        };
        let (o, h) = if direction == "losh" {
            ("buy", "sell")
        } else {
            ("sell", "buy")
        };
        vec![
            Intent::market("okx", okx_s, o, size, reason),
            Intent::market("hl", hl_s, h, size, reason),
        ]
    }

    fn close_legs(&mut self, coin: &str, direction: &str, size: f64, reason: &str) -> Vec<Intent> {
        self.opened.remove(coin);
        self.dir.remove(coin);
        let Ok(okx_s) = venue_symbol(&self.cfg, coin, "okx") else {
            return Vec::new();
        };
        let Ok(hl_s) = venue_symbol(&self.cfg, coin, "hl") else {
            return Vec::new();
        };
        let (o, h) = if direction == "losh" {
            ("sell", "buy")
        } else {
            ("buy", "sell")
        };
        vec![
            Intent::market("okx", okx_s, o, size, reason),
            Intent::market("hl", hl_s, h, size, reason),
        ]
    }
}

pub struct FundingCarry {
    state: CarryState,
}
pub struct PatientFundingCarry {
    state: CarryState,
}

fn new_carry(cfg: &Config, name: &'static str, patient: bool) -> Result<CarryState> {
    crate::risk::assert_shared_caps(cfg)?;
    let params = cfg.params(name);
    let hurdle_bps = round_trip_hurdle_bps(cfg, Some(&params))?;
    let mut state = CarryState {
        cfg: cfg.clone(),
        name,
        params,
        hurdle_bps,
        opened: BTreeMap::new(),
        dir: BTreeMap::new(),
        diagnostics: json!({"coins": [], "hl_hourly_times_8_used": false}),
        planned_hold_h: 24.0,
        hard_hold_h: cfg.risk.hard_hold_hours.min(LOCKED_HARD_HOLD_H),
        review_days: 30.0,
        patient,
    };
    if patient {
        let requested = param_f64(&state.params, "review_days").unwrap_or(30.0);
        if requested <= 0.0 {
            bail!("review_days must be positive");
        }
        state.review_days = requested.min(30.0);
    } else {
        let requested =
            param_f64(&state.params, "planned_hold_hours").unwrap_or(cfg.risk.max_hold_hours);
        state.planned_hold_h = requested.min(cfg.risk.max_hold_hours.min(LOCKED_MAX_HOLD_H));
        state.hard_hold_h = cfg.risk.hard_hold_hours.min(LOCKED_HARD_HOLD_H);
    }
    let _ = state.hurdle_bps;
    Ok(state)
}

fn carry_on_bar(state: &mut CarryState, ctx: &StrategyContext) -> Vec<Intent> {
    let mut intents = Vec::new();
    let mut diags = Vec::new();
    for coin in coins_in(ctx) {
        let decision = state
            .decision(ctx, &coin)
            .unwrap_or_else(|e| json!({"enter": false, "error": e.to_string()}));
        let mut row = decision.clone();
        if let Some(obj) = row.as_object_mut() {
            obj.insert("coin".into(), Value::String(coin.clone()));
        }
        diags.push(row);
        if let Some((direction, size, opened)) = hedge_position(ctx, &coin) {
            let opened_ms = state
                .opened
                .get(&coin)
                .copied()
                .unwrap_or_else(|| opened.unwrap_or(ctx.now_ms));
            state.opened.insert(coin.clone(), opened_ms);
            state.dir.insert(coin.clone(), direction.clone());
            let due = if state.patient {
                ctx.now_ms.saturating_sub(opened_ms) >= (state.review_days * DAY_MS as f64) as i64
            } else {
                let age_h = (ctx.now_ms.saturating_sub(opened_ms)) as f64 / HOUR_MS as f64;
                age_h >= state.planned_hold_h || age_h >= state.hard_hold_h
            };
            if !due {
                continue;
            }
            if state.patient {
                let enter = decision
                    .get("enter")
                    .and_then(|v| v.as_bool())
                    .unwrap_or(false);
                let favored = decision
                    .get("direction")
                    .and_then(|v| v.as_str())
                    .unwrap_or("");
                if enter && favored == direction {
                    state.opened.insert(coin.clone(), ctx.now_ms);
                    continue;
                }
                if enter && (favored == "losh" || favored == "lhso") && favored != direction {
                    let mut close = state.close_legs(
                        &coin,
                        &direction,
                        size,
                        &format!("{}:flip_close", state.name),
                    );
                    let px = price_two(ctx, &coin).unwrap_or(0.0);
                    let new_size = if px > 0.0 {
                        per_venue_notional(&state.cfg, Some(&state.params)).unwrap_or(0.0) / px
                    } else {
                        size
                    };
                    state.opened.insert(coin.clone(), ctx.now_ms);
                    state.dir.insert(coin.clone(), favored.into());
                    close.extend(state.open_legs(
                        &coin,
                        favored,
                        new_size,
                        &format!("{}:flip_open", state.name),
                    ));
                    intents.extend(close);
                    continue;
                }
                intents.extend(state.close_legs(
                    &coin,
                    &direction,
                    size,
                    &format!("{}:review_flat", state.name),
                ));
            } else {
                let age_h = (ctx
                    .now_ms
                    .saturating_sub(*state.opened.get(&coin).unwrap_or(&ctx.now_ms)))
                    as f64
                    / HOUR_MS as f64;
                let reason = if age_h >= state.hard_hold_h {
                    "hard_hold_cap"
                } else {
                    "max_hold"
                };
                intents.extend(state.close_legs(
                    &coin,
                    &direction,
                    size,
                    &format!("{}:{reason}", state.name),
                ));
            }
        } else if decision
            .get("enter")
            .and_then(|v| v.as_bool())
            .unwrap_or(false)
        {
            let Some(px) = price_two(ctx, &coin).filter(|p| *p > 0.0) else {
                continue;
            };
            let direction = decision
                .get("direction")
                .and_then(|v| v.as_str())
                .unwrap_or("losh")
                .to_string();
            let size = per_venue_notional(&state.cfg, Some(&state.params)).unwrap_or(0.0) / px;
            state.opened.insert(coin.clone(), ctx.now_ms);
            state.dir.insert(coin.clone(), direction.clone());
            intents.extend(state.open_legs(
                &coin,
                &direction,
                size,
                &format!("{}:{direction}", state.name),
            ));
        }
    }
    state.diagnostics = json!({"coins": diags, "hl_hourly_times_8_used": false});
    intents
}

fn carry_on_stop(state: &mut CarryState, ctx: &StrategyContext) -> Vec<Intent> {
    let mut out = Vec::new();
    for coin in coins_in(ctx) {
        if let Some((direction, size, _)) = hedge_position(ctx, &coin) {
            out.extend(state.close_legs(&coin, &direction, size, &format!("{}:stop", state.name)));
        }
    }
    out
}

impl FundingCarry {
    pub const SUMMARY: &'static str = "Funding-first hedge. Enters only when the next OKX settlement plus the next HL hour, and only those, cover four-leg taker plus the slip buffer. 24h hold, 48h hard cap. Does not treat HL hourly x 8 as income.";
    pub fn new(cfg: &Config) -> Result<Self> {
        Ok(Self {
            state: new_carry(cfg, "funding_carry", false)?,
        })
    }
}
impl PatientFundingCarry {
    pub const SUMMARY: &'static str = "Delta-neutral funding carry with a 30-day review/flip clock. Same settlement scoring as funding_carry (one OKX settlement, one HL hour, no HL x 8). Does not use the 24h/48h hold. Shared 2x/3x, 5%/8%/4%, and 0.8% MTM still apply.";
    pub fn new(cfg: &Config) -> Result<Self> {
        Ok(Self {
            state: new_carry(cfg, "patient_funding_carry", true)?,
        })
    }
}

macro_rules! impl_carry {
    ($ty:ty, $name:expr) => {
        impl Strategy for $ty {
            fn name(&self) -> &'static str { $name }
            fn summary(&self) -> &'static str { Self::SUMMARY }
            fn on_start(&mut self, _ctx: &StrategyContext) {
                self.state.opened.clear();
                self.state.dir.clear();
                self.state.diagnostics = json!({"coins": [], "hl_hourly_times_8_used": false});
            }
            fn on_bar(&mut self, ctx: &StrategyContext) -> Vec<Intent> { carry_on_bar(&mut self.state, ctx) }
            fn on_stop(&mut self, ctx: &StrategyContext) -> Vec<Intent> { carry_on_stop(&mut self.state, ctx) }
            fn hold_ms(&self) -> Option<i64> { Some(self.state.hold_ms()) }
            fn diagnostics(&self) -> Option<Value> { Some(self.state.diagnostics.clone()) }
        }
    };
}
impl_carry!(FundingCarry, "funding_carry");
impl_carry!(PatientFundingCarry, "patient_funding_carry");

pub struct OverlapCarryScreen {
    cfg: Config,
    params: Map<String, Value>,
    diagnostics: Value,
    best_abs_spread: f64,
    bars_spread_40: i64,
    bars_funding_27: i64,
}

impl OverlapCarryScreen {
    pub const SUMMARY: &'static str = "Screen only for funding plugins. No orders. Overlap spread flag stays 40 bps. Funding flag is the 27 bps next-settlement hurdle. Blacklist unchanged.";
    pub fn new(cfg: &Config) -> Self {
        Self {
            params: cfg.params("overlap_carry_screen"),
            cfg: cfg.clone(),
            diagnostics: json!({"coins": [], "orders": false}),
            best_abs_spread: 0.0,
            bars_spread_40: 0,
            bars_funding_27: 0,
        }
    }
}

impl Strategy for OverlapCarryScreen {
    fn name(&self) -> &'static str {
        "overlap_carry_screen"
    }
    fn summary(&self) -> &'static str {
        Self::SUMMARY
    }
    fn on_start(&mut self, _ctx: &StrategyContext) {}
    fn on_stop(&mut self, _ctx: &StrategyContext) -> Vec<Intent> {
        Vec::new()
    }
    fn diagnostics(&self) -> Option<Value> {
        Some(self.diagnostics.clone())
    }
    fn on_bar(&mut self, ctx: &StrategyContext) -> Vec<Intent> {
        let mut rows = Vec::new();
        for coin in coins_in(ctx) {
            let spread = match (book_for(ctx, "okx", &coin), book_for(ctx, "hl", &coin)) {
                (Some(okx), Some(hl)) => match (okx.bid, hl.bid) {
                    (Some(o), Some(h)) => mid_spread_bps(o, h),
                    _ => None,
                },
                _ => None,
            };
            let mut edge_best = None;
            let mut enter = false;
            if let Some(fund) = funding_for(ctx, &coin) {
                let hold = (param_f64(&self.params, "planned_hold_hours").unwrap_or(24.0)
                    * HOUR_MS as f64) as i64;
                let known = known_edge_bps(
                    ctx.now_ms,
                    hold,
                    fund.okx_rate,
                    fund.okx_funding_time_ms,
                    fund.okx_interval_hours,
                    fund.hl_hourly,
                    fund.hl_funding_time_ms,
                );
                if let Ok(decided) = carry_decision(known, &self.cfg, Some(&self.params)) {
                    edge_best = Some(decided.edge.best_bps);
                    enter = decided.enter;
                }
            }
            if let Some(abs_spread) = spread.map(|s| s.abs()) {
                self.best_abs_spread = self.best_abs_spread.max(abs_spread);
                if abs_spread >= 40.0 {
                    self.bars_spread_40 += 1;
                }
            }
            if enter {
                self.bars_funding_27 += 1;
            }
            rows.push(json!({
                "coin": coin,
                "spread_bps": spread,
                "best_bps": edge_best,
                "spread_flag_40": spread.map(|s| s.abs() >= 40.0).unwrap_or(false),
                "funding_flag_27": enter,
            }));
        }
        self.diagnostics = json!({
            "coins": rows,
            "orders": false,
            "overlap_spread_bps": 40.0,
            "bars_abs_spread_ge_40": self.bars_spread_40,
            "bars_known_funding_ge_27": self.bars_funding_27,
            "best_abs_spread_bps": self.best_abs_spread,
        });
        Vec::new()
    }
}

pub struct Grid {
    cfg: Config,
    params: Map<String, Value>,
    venue: String,
    coin: String,
    step_bps: f64,
    max_rungs: i64,
    anchor: Option<f64>,
}

impl Grid {
    pub const SUMMARY: &'static str = "Directional single-venue grid (default OKX BTC) on public candles. Not a hedge. Inventory can lose if price trends. Taker fees, no maker.";
    pub fn new(cfg: &Config) -> Result<Self> {
        crate::risk::assert_shared_caps(cfg)?;
        let params = cfg.params("grid");
        let step_bps = param_f64(&params, "step_bps").unwrap_or(100.0);
        let max_rungs = param_i64(&params, "max_rungs").unwrap_or(3);
        if step_bps <= 0.0 || max_rungs <= 0 {
            bail!("grid step_bps and max_rungs must be positive");
        }
        Ok(Self {
            venue: param_str(&params, "venue").unwrap_or_else(|| "okx".into()),
            coin: param_str(&params, "symbol")
                .or_else(|| param_str(&params, "coin"))
                .unwrap_or_else(|| "BTC".into()),
            step_bps,
            max_rungs,
            anchor: None,
            cfg: cfg.clone(),
            params,
        })
    }
}

impl Strategy for Grid {
    fn name(&self) -> &'static str {
        "grid"
    }
    fn summary(&self) -> &'static str {
        Self::SUMMARY
    }
    fn directional(&self) -> bool {
        true
    }
    fn on_start(&mut self, _ctx: &StrategyContext) {
        self.anchor = None;
    }
    fn on_stop(&mut self, ctx: &StrategyContext) -> Vec<Intent> {
        let Some(pos) = single_position(ctx, &self.venue, &self.coin) else {
            return Vec::new();
        };
        if pos.size <= 0.0 {
            return Vec::new();
        }
        let side = if pos.side == "long" { "sell" } else { "buy" };
        vec![Intent::market(
            &self.venue,
            &pos.symbol,
            side,
            pos.size,
            "grid:stop",
        )]
    }
    fn on_bar(&mut self, ctx: &StrategyContext) -> Vec<Intent> {
        let Some(book) = book_for(ctx, &self.venue, &self.coin) else {
            return Vec::new();
        };
        let Some(bid) = book.bid else {
            return Vec::new();
        };
        let px = book.ask.map(|a| (bid + a) / 2.0).unwrap_or(bid);
        if !px.is_finite() || px <= 0.0 {
            return Vec::new();
        }
        let Some(anchor) = self.anchor else {
            self.anchor = Some(px);
            return Vec::new();
        };
        let step = anchor * self.step_bps / 10000.0;
        if !step.is_finite() || step <= 0.0 {
            return Vec::new();
        }
        let mut desired = 0i64;
        if px < anchor {
            desired = ((anchor - px) / step) as i64;
        }
        desired = desired.clamp(0, self.max_rungs);
        let rung_ntl = per_venue_notional(&self.cfg, Some(&self.params)).unwrap_or(0.0)
            / self.max_rungs as f64;
        let rung_size = rung_ntl / px;
        let pos = single_position(ctx, &self.venue, &self.coin);
        let have = match pos {
            Some(p) if p.side == "long" => p.size,
            _ => 0.0,
        };
        if !have.is_finite() || have < 0.0 || !rung_size.is_finite() {
            return Vec::new();
        }
        let have_rungs = if rung_size > 0.0 {
            crate::timeutil::py_round_i64(have / rung_size)
        } else {
            0
        };
        let symbol =
            venue_symbol(&self.cfg, &self.coin, &self.venue).unwrap_or_else(|_| self.coin.clone());
        if desired > have_rungs {
            let n = desired - have_rungs;
            return vec![Intent::market(
                &self.venue,
                symbol,
                "buy",
                n as f64 * rung_size,
                "grid:buy_dip",
            )];
        }
        if desired < have_rungs && have > 0.0 {
            let n = have_rungs - desired;
            return vec![Intent::market(
                &self.venue,
                symbol,
                "sell",
                have.min(n as f64 * rung_size),
                "grid:sell_rung",
            )];
        }
        Vec::new()
    }
}

pub struct MaTrend {
    cfg: Config,
    params: Map<String, Value>,
    venue: String,
    coin: String,
    channel_bars: usize,
    ma_bars: usize,
    closes: Vec<f64>,
}

impl MaTrend {
    pub const SUMMARY: &'static str = "Directional MA/channel breakout on one venue (default OKX BTC). Not a hedge and not related to any other trend program. Taker fees, no maker.";
    pub fn new(cfg: &Config) -> Result<Self> {
        crate::risk::assert_shared_caps(cfg)?;
        let params = cfg.params("ma_trend");
        let channel_bars = param_i64(&params, "channel_bars").unwrap_or(24).max(0) as usize;
        let ma_bars = param_i64(&params, "ma_bars").unwrap_or(24).max(0) as usize;
        if channel_bars < 2 || ma_bars < 2 {
            bail!("ma_trend lookbacks must be at least 2");
        }
        Ok(Self {
            venue: param_str(&params, "venue").unwrap_or_else(|| "okx".into()),
            coin: param_str(&params, "symbol")
                .or_else(|| param_str(&params, "coin"))
                .unwrap_or_else(|| "BTC".into()),
            channel_bars,
            ma_bars,
            closes: Vec::new(),
            cfg: cfg.clone(),
            params,
        })
    }
}

impl Strategy for MaTrend {
    fn name(&self) -> &'static str {
        "ma_trend"
    }
    fn summary(&self) -> &'static str {
        Self::SUMMARY
    }
    fn directional(&self) -> bool {
        true
    }
    fn on_start(&mut self, _ctx: &StrategyContext) {
        self.closes.clear();
    }
    fn on_stop(&mut self, ctx: &StrategyContext) -> Vec<Intent> {
        let Some(pos) = single_position(ctx, &self.venue, &self.coin) else {
            return Vec::new();
        };
        if pos.size <= 0.0 {
            return Vec::new();
        }
        let side = if pos.side == "long" { "sell" } else { "buy" };
        vec![Intent::market(
            &self.venue,
            &pos.symbol,
            side,
            pos.size,
            "ma_trend:stop",
        )]
    }
    fn on_bar(&mut self, ctx: &StrategyContext) -> Vec<Intent> {
        let Some(book) = book_for(ctx, &self.venue, &self.coin) else {
            return Vec::new();
        };
        let Some(bid) = book.bid else {
            return Vec::new();
        };
        let px = book.ask.map(|a| (bid + a) / 2.0).unwrap_or(bid);
        if !px.is_finite() || px <= 0.0 {
            return Vec::new();
        }
        let prior = self.closes.clone();
        self.closes.push(px);
        let Some(window) = prior
            .len()
            .checked_sub(self.channel_bars)
            .and_then(|start| prior.get(start..))
        else {
            return Vec::new();
        };
        let Some(ma_window) = prior
            .len()
            .checked_sub(self.ma_bars)
            .and_then(|start| prior.get(start..))
        else {
            return Vec::new();
        };
        let hi = window.iter().copied().fold(f64::MIN, f64::max);
        let lo = window.iter().copied().fold(f64::MAX, f64::min);
        let ma = ma_window.iter().sum::<f64>() / self.ma_bars as f64;
        let pos = single_position(ctx, &self.venue, &self.coin);
        let symbol =
            venue_symbol(&self.cfg, &self.coin, &self.venue).unwrap_or_else(|_| self.coin.clone());
        let ntl = per_venue_notional(&self.cfg, Some(&self.params)).unwrap_or(0.0);
        let size = ntl / px;
        match pos {
            None if px > hi => vec![Intent::market(
                &self.venue,
                symbol,
                "buy",
                size,
                "ma_trend:breakout_long",
            )],
            None if px < lo => vec![Intent::market(
                &self.venue,
                symbol,
                "sell",
                size,
                "ma_trend:breakout_short",
            )],
            Some(p) if p.side == "long" && px < ma => vec![Intent::market(
                &self.venue,
                symbol,
                "sell",
                p.size,
                "ma_trend:exit_long",
            )],
            Some(p) if p.side == "short" && px > ma => vec![Intent::market(
                &self.venue,
                symbol,
                "buy",
                p.size,
                "ma_trend:exit_short",
            )],
            _ => Vec::new(),
        }
    }
}

pub struct OkxPerpVsExpiry {
    _cfg: Config,
}
impl OkxPerpVsExpiry {
    pub const SUMMARY: &'static str = "OKX USDT perp vs one OKX USD_UM dated future. Entry 32 bps, hold 24h/48h, four OKX taker legs plus 8 bps slip. Not the HL hedge.";
    pub fn new(cfg: &Config) -> Self {
        Self { _cfg: cfg.clone() }
    }
}
impl Strategy for OkxPerpVsExpiry {
    fn name(&self) -> &'static str {
        "okx_perp_vs_expiry"
    }
    fn summary(&self) -> &'static str {
        Self::SUMMARY
    }
    fn on_start(&mut self, _ctx: &StrategyContext) {}
    fn on_bar(&mut self, _ctx: &StrategyContext) -> Vec<Intent> {
        Vec::new()
    }
    fn on_stop(&mut self, _ctx: &StrategyContext) -> Vec<Intent> {
        Vec::new()
    }
}

struct CrossBase {
    cfg: Config,
    name: &'static str,
    params: Map<String, Value>,
    left: String,
    right: String,
    coin: String,
    hold_ms: i64,
    entry_spread: BTreeMap<String, f64>,
    exit_after: BTreeMap<String, i64>,
    left_symbol: String,
    right_symbol: String,
    diagnostics: Value,
    cost: Option<Value>,
    ready: bool,
    funding: bool,
}

impl CrossBase {
    fn new(cfg: &Config, name: &'static str, funding: bool) -> Result<Self> {
        crate::risk::assert_shared_caps(cfg)?;
        let params = cfg.params(name);
        let left = param_str(&params, "left")
            .unwrap_or_default()
            .to_lowercase();
        let right = param_str(&params, "right")
            .unwrap_or_default()
            .to_lowercase();
        let coin = param_str(&params, "coin")
            .unwrap_or_else(|| "BTC".into())
            .to_uppercase();
        let hold_h = param_f64(&params, "planned_hold_hours")
            .unwrap_or(24.0)
            .min(24.0);
        let mut base = Self {
            cfg: cfg.clone(),
            name,
            params,
            left,
            right,
            coin,
            hold_ms: (hold_h * HOUR_MS as f64) as i64,
            entry_spread: BTreeMap::new(),
            exit_after: BTreeMap::new(),
            left_symbol: String::new(),
            right_symbol: String::new(),
            diagnostics: Value::Null,
            cost: None,
            ready: false,
            funding,
        };
        if !base.left.is_empty()
            && !base.right.is_empty()
            && !is_locked_hl_okx(&base.left, &base.right)
        {
            let cost = pair_cost(
                get_venue(&base.left)?,
                get_venue(&base.right)?,
                param_f64(&base.params, "slip_bps_per_leg"),
                param_f64(&base.params, "extra_buffer_bps"),
            )?;
            base.cost = Some(cost);
            base.ready = true;
        }
        Ok(base)
    }

    fn remember(
        &mut self,
        ctx: &StrategyContext,
        left: Option<&BookView>,
        right: Option<&BookView>,
    ) {
        if let Some(b) = left {
            self.left_symbol = b.symbol.clone();
        }
        if let Some(b) = right {
            self.right_symbol = b.symbol.clone();
        }
        for pos in &ctx.positions {
            if pos.venue == self.left && !pos.symbol.is_empty() {
                self.left_symbol = pos.symbol.clone();
            }
            if pos.venue == self.right && !pos.symbol.is_empty() {
                self.right_symbol = pos.symbol.clone();
            }
        }
    }

    fn legs(&self, direction: &str, size: f64, reason: &str) -> Vec<Intent> {
        if self.left_symbol.is_empty() || self.right_symbol.is_empty() || size <= 0.0 {
            return Vec::new();
        }
        let (a, b) = if direction == "long_left" {
            ("buy", "sell")
        } else {
            ("sell", "buy")
        };
        vec![
            Intent::market(&self.left, &self.left_symbol, a, size, reason),
            Intent::market(&self.right, &self.right_symbol, b, size, reason),
        ]
    }

    fn decision(&self, ctx: &StrategyContext, left: &BookView, right: &BookView) -> Value {
        let cost = self.cost.clone().unwrap_or(Value::Null);
        let hurdle = cost
            .get("entry_hurdle_bps")
            .and_then(|v| v.as_f64())
            .unwrap_or(0.0);
        let left_px = book_mid(left);
        let right_px = book_mid(right);
        let spread = match (left_px, right_px) {
            (Some(l), Some(r)) if l > 0.0 && r > 0.0 => {
                let mid = (l + r) / 2.0;
                if mid == 0.0 {
                    None
                } else {
                    Some((l - r) / mid * 10000.0)
                }
            }
            _ => None,
        };
        if !self.funding {
            let (Some(l), Some(r)) = (left_px, right_px) else {
                return json!({"enter": false, "reason": "missing_price", "hurdle_bps": hurdle});
            };
            if l <= 0.0 || r <= 0.0 {
                return json!({"enter": false, "reason": "missing_price", "hurdle_bps": hurdle});
            }
            let spread = spread.unwrap_or(0.0);
            let direction = if spread >= hurdle {
                "short_left"
            } else if spread <= -hurdle {
                "long_left"
            } else {
                ""
            };
            return json!({
                "enter": !direction.is_empty(),
                "direction": if direction.is_empty() { "flat" } else { direction },
                "spread_bps": spread,
                "hurdle_bps": hurdle,
                "all_in_cost_bps": cost.get("all_in_cost_bps").cloned().unwrap_or(Value::Null),
                "formula": cost.get("formula").cloned().unwrap_or(Value::Null),
                "maker_not_used": true,
                "executable_book": false,
            });
        }
        let left_s = funding_for(ctx, &self.coin)
            .and_then(|f| f.settlements.iter().find(|s| s.venue == self.left));
        let right_s = funding_for(ctx, &self.coin)
            .and_then(|f| f.settlements.iter().find(|s| s.venue == self.right));
        let edge = edge_from_projected(
            ctx.now_ms,
            self.hold_ms,
            left_s.and_then(|s| s.rate),
            left_s.and_then(|s| s.next_ms),
            left_s.and_then(|s| s.interval_hours),
            right_s.and_then(|s| s.rate),
            right_s.and_then(|s| s.next_ms),
            right_s.and_then(|s| s.interval_hours),
        );
        let best = edge.best_bps;
        let known = left_s.is_some_and(|s| s.rate.is_some() && s.interval_hours.is_some())
            && right_s.is_some_and(|s| s.rate.is_some() && s.interval_hours.is_some());
        let enter = known
            && best > 0.0
            && best + 1e-12 >= hurdle
            && (edge.scored_left || edge.scored_right);
        let mut times = Vec::new();
        if enter {
            if edge.scored_left {
                if let Some(ms) = left_s.and_then(|s| s.next_ms) {
                    times.push(ms);
                }
            }
            if edge.scored_right {
                if let Some(ms) = right_s.and_then(|s| s.next_ms) {
                    times.push(ms);
                }
            }
        }
        let exit_after = times.into_iter().max();
        json!({
            "enter": enter,
            "direction": edge.direction,
            "best_bps": best,
            "spread_bps": spread,
            "hurdle_bps": hurdle,
            "all_in_cost_bps": cost.get("all_in_cost_bps").cloned().unwrap_or(Value::Null),
            "formula": cost.get("formula").cloned().unwrap_or(Value::Null),
            "maker_not_used": true,
            "funding_known": known,
            "summed_future_settlements": false,
            "exit_after_ms": exit_after,
            "scored_left": edge.scored_left,
            "scored_right": edge.scored_right,
        })
    }

    fn exit_reason(
        &self,
        ctx: &StrategyContext,
        direction: &str,
        opened: i64,
        decision: &Value,
    ) -> String {
        if ctx.now_ms.saturating_sub(opened) >= self.hold_ms {
            return "max_hold".into();
        }
        if self.funding {
            if let Some(exit_after) = self.exit_after.get(&self.coin) {
                if ctx.now_ms > *exit_after {
                    return "scored_settlement_passed".into();
                }
            }
            return String::new();
        }
        let Some(spread) = decision.get("spread_bps").and_then(|v| v.as_f64()) else {
            return String::new();
        };
        let extra = self
            .cost
            .as_ref()
            .and_then(|c| c.get("extra_buffer_bps"))
            .and_then(|v| v.as_f64())
            .unwrap_or(0.0);
        let all_in = self
            .cost
            .as_ref()
            .and_then(|c| c.get("all_in_cost_bps"))
            .and_then(|v| v.as_f64())
            .unwrap_or(0.0);
        if spread.abs() <= extra {
            return "converged".into();
        }
        let Some(entry) = self.entry_spread.get(&self.coin).copied() else {
            return String::new();
        };
        if direction == "long_left" && spread <= entry - all_in {
            return "adverse_spread".into();
        }
        if direction == "short_left" && spread >= entry + all_in {
            return "adverse_spread".into();
        }
        String::new()
    }

    fn on_bar(&mut self, ctx: &StrategyContext) -> Vec<Intent> {
        if !self.ready || self.cost.is_none() {
            self.diagnostics = json!({
                "enter": false,
                "reason": if is_locked_hl_okx(&self.left, &self.right) { "locked_hl_okx_pair" } else { "venue_not_configured" },
            });
            return Vec::new();
        }
        if is_banned_from_cfg(&self.coin, &self.cfg) {
            self.diagnostics = json!({"enter": false, "reason": "blacklist"});
            return Vec::new();
        }
        let Some(left_book) = book_for(ctx, &self.left, &self.coin).cloned() else {
            self.diagnostics = json!({"enter": false, "reason": "missing_book"});
            return Vec::new();
        };
        let Some(right_book) = book_for(ctx, &self.right, &self.coin).cloned() else {
            self.diagnostics = json!({"enter": false, "reason": "missing_book"});
            return Vec::new();
        };
        if is_banned_from_cfg(&left_book.symbol, &self.cfg)
            || is_banned_from_cfg(&right_book.symbol, &self.cfg)
        {
            self.diagnostics = json!({"enter": false, "reason": "blacklist"});
            return Vec::new();
        }
        let decision = self.decision(ctx, &left_book, &right_book);
        self.diagnostics = decision.clone();
        self.remember(ctx, Some(&left_book), Some(&right_book));
        if let Some((direction, size, opened)) =
            pair_position(ctx, &self.left, &self.right, &self.coin)
        {
            let Some(opened) = opened else {
                return Vec::new();
            };
            if opened >= ctx.now_ms {
                return Vec::new();
            }
            let reason = self.exit_reason(ctx, &direction, opened, &decision);
            if reason.is_empty() {
                return Vec::new();
            }
            self.entry_spread.remove(&self.coin);
            self.exit_after.remove(&self.coin);
            let opposite = if direction == "long_left" {
                "short_left"
            } else {
                "long_left"
            };
            return self.legs(opposite, size, &format!("{}:{reason}", self.name));
        }
        if decision
            .get("enter")
            .and_then(|v| v.as_bool())
            .unwrap_or(false)
        {
            let (Some(lp), Some(rp)) = (book_mid(&left_book), book_mid(&right_book)) else {
                return Vec::new();
            };
            if lp <= 0.0 || rp <= 0.0 {
                return Vec::new();
            }
            let cap = per_venue_notional(&self.cfg, Some(&self.params)).unwrap_or(0.0);
            let size = cap / lp.max(rp);
            if size <= 0.0 {
                return Vec::new();
            }
            let direction = decision
                .get("direction")
                .and_then(|v| v.as_str())
                .unwrap_or("")
                .to_string();
            if direction != "long_left" && direction != "short_left" {
                return Vec::new();
            }
            self.entry_spread.insert(
                self.coin.clone(),
                decision
                    .get("spread_bps")
                    .and_then(|v| v.as_f64())
                    .unwrap_or(0.0),
            );
            if let Some(ms) = decision.get("exit_after_ms").and_then(|v| v.as_i64()) {
                self.exit_after.insert(self.coin.clone(), ms);
            }
            return self.legs(&direction, size, &format!("{}:{direction}", self.name));
        }
        Vec::new()
    }
}

pub struct CrossVenueBasis {
    base: CrossBase,
}
pub struct CrossVenueFunding {
    base: CrossBase,
}

impl CrossVenueBasis {
    pub const SUMMARY: &'static str = "Delta-neutral close-to-close basis on two venues. Entry hurdle is that pair's taker round trip plus 1 bp slip per leg plus 2 bp extra. Hourly closes are not books. HL+OKX stays on hl_okx_basis.";
    pub fn new(cfg: &Config) -> Result<Self> {
        Ok(Self {
            base: CrossBase::new(cfg, "cross_venue_basis", false)?,
        })
    }
}
impl CrossVenueFunding {
    pub const SUMMARY: &'static str = "Delta-neutral funding hedge. Scores only the next already-printed settlement on each venue inside a 24h hold. Does not sum later settlements or a hindsight 24h window. HL+OKX stays on funding_carry at 27 bps.";
    pub fn new(cfg: &Config) -> Result<Self> {
        Ok(Self {
            base: CrossBase::new(cfg, "cross_venue_funding", true)?,
        })
    }
}

impl Strategy for CrossVenueBasis {
    fn name(&self) -> &'static str {
        "cross_venue_basis"
    }
    fn summary(&self) -> &'static str {
        Self::SUMMARY
    }
    fn on_start(&mut self, _ctx: &StrategyContext) {
        self.base.entry_spread.clear();
        self.base.exit_after.clear();
        self.base.diagnostics = Value::Null;
    }
    fn on_bar(&mut self, ctx: &StrategyContext) -> Vec<Intent> {
        self.base.on_bar(ctx)
    }
    fn on_stop(&mut self, ctx: &StrategyContext) -> Vec<Intent> {
        if !self.base.ready {
            return Vec::new();
        }
        let Some((direction, size, _)) =
            pair_position(ctx, &self.base.left, &self.base.right, &self.base.coin)
        else {
            return Vec::new();
        };
        self.base.remember(ctx, None, None);
        let opposite = if direction == "long_left" {
            "short_left"
        } else {
            "long_left"
        };
        self.base.legs(opposite, size, "cross_venue_basis:stop")
    }
    fn diagnostics(&self) -> Option<Value> {
        Some(self.base.diagnostics.clone())
    }
}

impl Strategy for CrossVenueFunding {
    fn name(&self) -> &'static str {
        "cross_venue_funding"
    }
    fn summary(&self) -> &'static str {
        Self::SUMMARY
    }
    fn on_start(&mut self, _ctx: &StrategyContext) {
        self.base.entry_spread.clear();
        self.base.exit_after.clear();
        self.base.diagnostics = Value::Null;
    }
    fn on_bar(&mut self, ctx: &StrategyContext) -> Vec<Intent> {
        self.base.on_bar(ctx)
    }
    fn on_stop(&mut self, ctx: &StrategyContext) -> Vec<Intent> {
        if !self.base.ready {
            return Vec::new();
        }
        let Some((direction, size, _)) =
            pair_position(ctx, &self.base.left, &self.base.right, &self.base.coin)
        else {
            return Vec::new();
        };
        self.base.remember(ctx, None, None);
        let opposite = if direction == "long_left" {
            "short_left"
        } else {
            "long_left"
        };
        self.base.legs(opposite, size, "cross_venue_funding:stop")
    }
    fn diagnostics(&self) -> Option<Value> {
        Some(self.base.diagnostics.clone())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn spread_skips_invalid_plugin_prices() {
        for price in [f64::NAN, f64::INFINITY, 0.0, -1.0] {
            assert_eq!(mid_spread_bps(price, 100.0), None);
        }
        assert_eq!(mid_spread_bps(100.0, 100.0), Some(0.0));
    }
}
