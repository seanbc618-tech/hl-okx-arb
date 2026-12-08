//! Hourly public-data backtest host.
//!
//! Fills are candle closes, not books. Hedge round trips reserve four-leg taker
//! plus the major slip buffer at entry. Directional plugins pay taker plus the
//! per-leg minimum slip on each fill. Shared circuits wrap every plugin.
//! This host reads caches. It does not download and it does not rewrite them.

use anyhow::{bail, Context, Result};
use serde_json::{json, Value};
use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};

use crate::config::{ensure_coin_spec, entry_threshold_bps, Config};
use crate::funding::{
    ex_post_static, infer_okx_interval_hours, known_edge_bps, rolling_best, ExPost,
};
use crate::risk::{
    hold_cap_ms, intent_is_banned, per_venue_notional, round_trip_hurdle_bps,
    single_trade_loss_usd, taker_leg_bps, RiskState,
};
use crate::strategy::{create_strategy, resolve_strategy_name, Strategy};
use crate::timeutil::{day_key, fmt_nd, mean, median, py_sig4, HOUR_MS};
use crate::types::{BookView, FundingView, Intent, PositionView, StrategyContext};
use crate::venues::paths::rust_reports_dir;

#[derive(Clone, Debug)]
struct Leg {
    id: u64,
    venue: String,
    symbol: String,
    coin: String,
    side: String,
    size: f64,
    entry_px: f64,
    opened_ms: i64,
    trade_id: String,
    fees: f64,
    funding: f64,
    tag: String,
}

struct BookAcct {
    cash: f64,
    positions: Vec<Leg>,
    trades: Vec<Value>,
    events: Vec<Value>,
    seq: u64,
    leg_seq: u64,
}

impl BookAcct {
    fn new(cash: f64) -> Self {
        Self {
            cash,
            positions: Vec::new(),
            trades: Vec::new(),
            events: Vec::new(),
            seq: 0,
            leg_seq: 0,
        }
    }
    fn new_id(&mut self) -> String {
        self.seq += 1;
        format!("t{}", self.seq)
    }
    fn new_leg_id(&mut self) -> u64 {
        self.leg_seq += 1;
        self.leg_seq
    }
}

#[derive(Clone, Debug)]
struct Bar {
    ts: i64,
    okx: Option<f64>,
    hl: Option<f64>,
    spread_bps: Option<f64>,
}

pub struct BacktestHost {
    cfg: Config,
    strategy_name: String,
    coin: String,
    strategy: Box<dyn Strategy>,
    risk: RiskState,
    book: BookAcct,
    equity_curve: Vec<(i64, f64)>,
    max_dd: f64,
    peak: f64,
    skipped: Vec<Value>,
    max_known_edge_bps: f64,
    known_edge_samples: i64,
}

impl BacktestHost {
    pub fn new(cfg: &Config, strategy_name: &str, coin: &str) -> Result<Self> {
        let strategy = create_strategy(strategy_name, cfg)?;
        let name = strategy.name().to_string();
        Ok(Self {
            cfg: cfg.clone(),
            strategy_name: name,
            coin: coin.to_uppercase(),
            strategy,
            risk: RiskState::new(cfg),
            book: BookAcct::new(cfg.capital_usd),
            equity_curve: Vec::new(),
            max_dd: 0.0,
            peak: cfg.capital_usd,
            skipped: Vec::new(),
            max_known_edge_bps: 0.0,
            known_edge_samples: 0,
        })
    }

    fn params(&self) -> serde_json::Map<String, Value> {
        self.cfg.params(&self.strategy_name)
    }

    fn mark(&self, prices: &BTreeMap<(String, String), f64>) -> f64 {
        let mut unreal = 0.0;
        for leg in &self.book.positions {
            if let Some(px) = prices.get(&(leg.venue.clone(), leg.coin.clone())) {
                unreal += leg_mtm(leg, *px);
            }
        }
        self.book.cash + unreal
    }

    fn note_equity(&mut self, ts: i64, prices: &BTreeMap<(String, String), f64>) -> f64 {
        let eq = self.mark(prices);
        if eq > self.peak {
            self.peak = eq;
        }
        if self.peak != 0.0 {
            self.max_dd = self.max_dd.max((self.peak - eq) / self.peak);
        }
        self.risk.roll_day(&day_key(ts), eq);
        for ev in self.risk.observe_equity(eq) {
            self.book
                .events
                .push(json!({"ts": ts, "type": ev, "equity": eq}));
        }
        self.equity_curve.push((ts, eq));
        eq
    }

    fn directional_fee(&self, venue: &str, notional: f64) -> f64 {
        let taker = if venue == "okx" {
            self.cfg.fees.okx_taker_bps
        } else {
            self.cfg.fees.hl_taker_bps
        };
        let slip = self.cfg.fees.min_slip_bps_per_leg;
        notional.abs() * (taker + slip) / 10000.0
    }

    fn close_legs(
        &mut self,
        legs: &[Leg],
        prices: &BTreeMap<(String, String), f64>,
        ts: i64,
        reason: &str,
        charge_directional_fee: bool,
    ) {
        let Some(first) = legs.first() else {
            return;
        };
        let mut price_pnl = 0.0;
        let mut close_fee = 0.0;
        for leg in legs {
            if let Some(px) = prices.get(&(leg.venue.clone(), leg.coin.clone())) {
                price_pnl += leg_mtm(leg, *px);
                if charge_directional_fee && leg.tag != "hedge" {
                    close_fee += self.directional_fee(&leg.venue, leg.size * px);
                }
            }
        }
        self.book.cash += price_pnl - close_fee;
        let fees = legs.iter().map(|l| l.fees).sum::<f64>() - close_fee;
        let funding = legs.iter().map(|l| l.funding).sum::<f64>();
        let opened = legs.iter().map(|l| l.opened_ms).min().unwrap_or(ts);
        let mut venues: Vec<String> = legs.iter().map(|l| l.venue.clone()).collect();
        venues.sort();
        venues.dedup();
        self.book.trades.push(json!({
            "trade_id": first.trade_id,
            "coin": first.coin,
            "tag": first.tag,
            "opened_ms": opened,
            "closed_ms": ts,
            "reason": reason,
            "fees": fees,
            "funding": funding,
            "price_pnl": price_pnl,
            "pnl": fees + funding + price_pnl,
            "venues": venues,
        }));
        let drop: Vec<u64> = legs.iter().map(|l| l.id).collect();
        self.book.positions.retain(|p| !drop.contains(&p.id));
        self.book.events.push(
            json!({"ts": ts, "type": "close", "reason": reason, "pnl": fees + funding + price_pnl}),
        );
    }

    fn groups(&self) -> Vec<(String, Vec<Leg>)> {
        let mut order = Vec::new();
        let mut map: BTreeMap<String, Vec<Leg>> = BTreeMap::new();
        for leg in &self.book.positions {
            if !map.contains_key(&leg.trade_id) {
                order.push(leg.trade_id.clone());
            }
            map.entry(leg.trade_id.clone())
                .or_default()
                .push(leg.clone());
        }
        order
            .into_iter()
            .filter_map(|id| map.remove(&id).map(|v| (id, v)))
            .collect()
    }

    fn enforce_stops(&mut self, ts: i64, prices: &BTreeMap<(String, String), f64>) {
        let limit = -single_trade_loss_usd(&self.cfg);
        for (_tid, legs) in self.groups() {
            let mut mtm = 0.0;
            let mut missing = false;
            for leg in &legs {
                match prices.get(&(leg.venue.clone(), leg.coin.clone())) {
                    Some(px) => mtm += leg_mtm(leg, *px),
                    None => {
                        missing = true;
                        break;
                    }
                }
            }
            if missing {
                continue;
            }
            let pnl = mtm
                + legs.iter().map(|l| l.funding).sum::<f64>()
                + legs.iter().map(|l| l.fees).sum::<f64>();
            if pnl <= limit {
                self.book.events.push(
                    json!({"ts": ts, "type": "single_trade_stop", "pnl": pnl, "limit": limit}),
                );
                self.close_legs(&legs, prices, ts, "single_trade_loss", true);
            }
        }
        if let Some(cap) = hold_cap_ms(&self.strategy_name, &self.cfg) {
            for (_tid, legs) in self.groups() {
                let opened = legs.iter().map(|l| l.opened_ms).min().unwrap_or(ts);
                if ts - opened >= cap {
                    self.close_legs(&legs, prices, ts, "hard_hold_cap", true);
                }
            }
        }
        let eq = self.mark(prices);
        self.risk.roll_day(&day_key(ts), eq);
        let triggered = self.risk.observe_equity(eq);
        for ev in triggered {
            self.book
                .events
                .push(json!({"ts": ts, "type": ev, "equity": eq}));
        }
        if self.risk.hard_circuit && !self.book.positions.is_empty() {
            for (_tid, legs) in self.groups() {
                self.close_legs(&legs, prices, ts, "hard_circuit", true);
            }
        }
    }

    fn notional_cap(&self) -> f64 {
        per_venue_notional(&self.cfg, Some(&self.params())).unwrap_or(0.0)
    }

    fn apply_intents(
        &mut self,
        intents: &[Intent],
        prices: &BTreeMap<(String, String), f64>,
        ts: i64,
    ) {
        let mut order = Vec::new();
        let mut grouped: BTreeMap<String, Vec<Intent>> = BTreeMap::new();
        for intent in intents {
            if intent.size <= 0.0 {
                continue;
            }
            if intent_is_banned(&self.cfg, intent) {
                self.skipped
                    .push(json!({"ts": ts, "reason": "blacklist", "symbol": intent.symbol}));
                continue;
            }
            let coin = coin_of(&self.cfg, intent);
            if !grouped.contains_key(&coin) {
                order.push(coin.clone());
            }
            grouped.entry(coin).or_default().push(intent.clone());
        }
        for coin in order {
            if let Some(batch) = grouped.remove(&coin) {
                self.apply_coin(&coin, &batch, prices, ts);
            }
        }
    }

    fn apply_coin(
        &mut self,
        coin: &str,
        batch: &[Intent],
        prices: &BTreeMap<(String, String), f64>,
        ts: i64,
    ) {
        let mut okx = None;
        let mut hl = None;
        let mut singles = Vec::new();
        for intent in batch {
            if intent.venue == "okx" && okx.is_none() {
                okx = Some(intent.clone());
            } else if intent.venue == "hl" && hl.is_none() {
                hl = Some(intent.clone());
            } else {
                singles.push(intent.clone());
            }
        }
        if let (Some(o), Some(h)) = (okx, hl) {
            self.apply_hedge(coin, &o, &h, prices, ts);
            return;
        }
        let all: Vec<Intent> = batch.to_vec();
        for intent in all {
            self.apply_single(coin, &intent, prices, ts);
        }
        let _ = singles;
    }

    fn exposure(&self, venue: &str, coin: &str) -> f64 {
        self.book
            .positions
            .iter()
            .filter(|l| l.venue == venue && l.coin == coin)
            .map(|l| (l.size * l.entry_px).abs())
            .sum()
    }

    fn apply_hedge(
        &mut self,
        coin: &str,
        okx_i: &Intent,
        hl_i: &Intent,
        prices: &BTreeMap<(String, String), f64>,
        ts: i64,
    ) {
        let (Some(okx_px), Some(hl_px)) = (
            prices.get(&("okx".into(), coin.into())).copied(),
            prices.get(&("hl".into(), coin.into())).copied(),
        ) else {
            self.skipped
                .push(json!({"ts": ts, "reason": "missing_price", "coin": coin}));
            return;
        };
        let existing: Vec<Leg> = self
            .book
            .positions
            .iter()
            .filter(|p| p.coin == coin && p.tag == "hedge")
            .cloned()
            .collect();
        if !existing.is_empty() {
            let closing = existing.iter().all(|leg| {
                let want = if leg.venue == "okx" {
                    &okx_i.side
                } else {
                    &hl_i.side
                };
                (leg.side == "long" && want == "sell") || (leg.side == "short" && want == "buy")
            });
            if closing {
                self.close_legs(&existing, prices, ts, &okx_i.reason, false);
                return;
            }
            self.skipped
                .push(json!({"ts": ts, "reason": "already_in_position", "coin": coin}));
            return;
        }
        let (ok_open, why) = self.risk.can_open();
        if !ok_open {
            self.skipped
                .push(json!({"ts": ts, "reason": why, "coin": coin}));
            return;
        }
        let size = okx_i.size.min(hl_i.size);
        let cap = self.notional_cap();
        if size * okx_px > cap * 1.02 || size * hl_px > cap * 1.02 {
            self.skipped
                .push(json!({"ts": ts, "reason": "leverage_cap", "coin": coin}));
            return;
        }
        let hurdle = round_trip_hurdle_bps(&self.cfg, Some(&self.params())).unwrap_or(27.0);
        let fee = size * okx_px * hurdle / 10000.0;
        self.book.cash -= fee;
        let tid = self.book.new_id();
        let okx_side = if okx_i.side == "buy" { "long" } else { "short" };
        let hl_side = if hl_i.side == "buy" { "long" } else { "short" };
        let id1 = self.book.new_leg_id();
        let id2 = self.book.new_leg_id();
        self.book.positions.push(Leg {
            id: id1,
            venue: "okx".into(),
            symbol: okx_i.symbol.clone(),
            coin: coin.into(),
            side: okx_side.into(),
            size,
            entry_px: okx_px,
            opened_ms: ts,
            trade_id: tid.clone(),
            fees: -fee,
            funding: 0.0,
            tag: "hedge".into(),
        });
        self.book.positions.push(Leg {
            id: id2,
            venue: "hl".into(),
            symbol: hl_i.symbol.clone(),
            coin: coin.into(),
            side: hl_side.into(),
            size,
            entry_px: hl_px,
            opened_ms: ts,
            trade_id: tid,
            fees: 0.0,
            funding: 0.0,
            tag: "hedge".into(),
        });
        self.book.events.push(
            json!({"ts": ts, "type": "open", "coin": coin, "reason": okx_i.reason, "fee": fee}),
        );
    }

    fn apply_single(
        &mut self,
        coin: &str,
        intent: &Intent,
        prices: &BTreeMap<(String, String), f64>,
        ts: i64,
    ) {
        let Some(px) = prices.get(&(intent.venue.clone(), coin.into())).copied() else {
            self.skipped
                .push(json!({"ts": ts, "reason": "missing_price", "coin": coin}));
            return;
        };
        let reducing: Vec<Leg> = self
            .book
            .positions
            .iter()
            .filter(|p| {
                p.venue == intent.venue
                    && p.coin == coin
                    && ((p.side == "long" && intent.side == "sell")
                        || (p.side == "short" && intent.side == "buy"))
            })
            .cloned()
            .collect();
        if !reducing.is_empty() {
            self.reduce(&reducing, intent, prices, ts);
            return;
        }
        let (ok_open, why) = self.risk.can_open();
        if !ok_open {
            self.skipped
                .push(json!({"ts": ts, "reason": why, "coin": coin, "venue": intent.venue}));
            return;
        }
        let cap = self.notional_cap();
        if self.exposure(&intent.venue, coin) + intent.size * px > cap * 1.02 {
            self.skipped.push(
                json!({"ts": ts, "reason": "leverage_cap", "coin": coin, "venue": intent.venue}),
            );
            return;
        }
        let fee = self.directional_fee(&intent.venue, intent.size * px);
        self.book.cash -= fee;
        let same_id = self
            .book
            .positions
            .iter()
            .find(|p| p.venue == intent.venue && p.coin == coin)
            .map(|p| p.trade_id.clone());
        let tid = same_id.unwrap_or_else(|| self.book.new_id());
        let side = if intent.side == "buy" {
            "long"
        } else {
            "short"
        };
        let id = self.book.new_leg_id();
        self.book.positions.push(Leg {
            id,
            venue: intent.venue.clone(),
            symbol: intent.symbol.clone(),
            coin: coin.into(),
            side: side.into(),
            size: intent.size,
            entry_px: px,
            opened_ms: ts,
            trade_id: tid,
            fees: -fee,
            funding: 0.0,
            tag: "directional".into(),
        });
        self.book.events.push(
            json!({"ts": ts, "type": "open", "coin": coin, "reason": intent.reason, "fee": fee}),
        );
    }

    fn reduce(
        &mut self,
        legs: &[Leg],
        intent: &Intent,
        prices: &BTreeMap<(String, String), f64>,
        ts: i64,
    ) {
        let mut left = intent.size;
        for leg in legs {
            if left <= 1e-12 {
                break;
            }
            let Some(current) = self.book.positions.iter().find(|p| p.id == leg.id).cloned() else {
                continue;
            };
            let take = current.size.min(left);
            let mut part = current.clone();
            part.id = self.book.new_leg_id();
            part.size = take;
            part.fees = if current.size != 0.0 {
                current.fees * (take / current.size)
            } else {
                0.0
            };
            part.funding = if current.size != 0.0 {
                current.funding * (take / current.size)
            } else {
                0.0
            };
            if let Some(orig) = self.book.positions.iter_mut().find(|p| p.id == leg.id) {
                orig.size -= take;
                orig.fees -= part.fees;
                orig.funding -= part.funding;
                if orig.size <= 1e-12 {
                    let id = orig.id;
                    self.book.positions.retain(|p| p.id != id);
                }
            }
            left -= take;
            self.close_legs(
                std::slice::from_ref(&part),
                prices,
                ts,
                &intent.reason,
                true,
            );
        }
    }

    fn apply_funding(
        &mut self,
        okx_events: &[(i64, f64)],
        hl_events: &[(i64, f64)],
        prev_ms: i64,
        ts: i64,
        prices: &BTreeMap<(String, String), f64>,
    ) {
        let mut cash_delta = 0.0;
        for (t, rate) in okx_events {
            if !(prev_ms < *t && *t <= ts) {
                continue;
            }
            for leg in &mut self.book.positions {
                if leg.venue != "okx" {
                    continue;
                }
                let px = prices
                    .get(&("okx".into(), leg.coin.clone()))
                    .copied()
                    .unwrap_or(leg.entry_px);
                let mut amt = leg.size * px * rate;
                if leg.side == "long" {
                    amt = -amt;
                }
                leg.funding += amt;
                cash_delta += amt;
            }
        }
        for (t, rate) in hl_events {
            if !(prev_ms < *t && *t <= ts) {
                continue;
            }
            for leg in &mut self.book.positions {
                if leg.venue != "hl" {
                    continue;
                }
                let px = prices
                    .get(&("hl".into(), leg.coin.clone()))
                    .copied()
                    .unwrap_or(leg.entry_px);
                let mut amt = leg.size * px * rate;
                if leg.side == "long" {
                    amt = -amt;
                }
                leg.funding += amt;
                cash_delta += amt;
            }
        }
        self.book.cash += cash_delta;
    }

    fn context(
        &self,
        ts: i64,
        prices: &BTreeMap<(String, String), f64>,
        funding_row: Option<FundingView>,
    ) -> StrategyContext {
        let mut books = Vec::new();
        for ((venue, coin), px) in prices {
            let spec = self.cfg.specs.get(coin);
            let symbol = if venue == "okx" {
                spec.map(|s| s.okx_inst_id.clone())
                    .unwrap_or_else(|| coin.clone())
            } else {
                spec.map(|s| s.hl_coin.clone())
                    .unwrap_or_else(|| coin.clone())
            };
            books.push(BookView::candle(venue, &symbol, coin, *px, ts));
        }
        let views = self
            .book
            .positions
            .iter()
            .map(|leg| PositionView {
                venue: leg.venue.clone(),
                symbol: leg.symbol.clone(),
                coin: leg.coin.clone(),
                side: leg.side.clone(),
                size: leg.size,
                entry_px: Some(leg.entry_px),
                opened_ms: Some(leg.opened_ms),
                tag: leg.tag.clone(),
            })
            .collect();
        StrategyContext {
            now_ms: ts,
            equity: self.mark(prices),
            positions: views,
            books,
            funding: funding_row.into_iter().collect(),
            fx: None,
        }
    }

    fn run_bars(
        &mut self,
        bars: &[Bar],
        okx_events: &[(i64, f64)],
        hl_events: &[(i64, f64)],
        interval_h: Option<f64>,
        interval_source: &str,
    ) {
        let ctx0 = self.context(
            bars.first().map(|b| b.ts).unwrap_or(0),
            &BTreeMap::new(),
            None,
        );
        self.strategy.on_start(&ctx0);
        let mut prev = bars.first().map(|b| b.ts - 1).unwrap_or(0);
        let mut last_ctx = ctx0;
        for bar in bars {
            let ts = bar.ts;
            let mut prices = BTreeMap::new();
            if let Some(px) = bar.okx {
                prices.insert(("okx".into(), self.coin.clone()), px);
            }
            if let Some(px) = bar.hl {
                prices.insert(("hl".into(), self.coin.clone()), px);
            }
            self.apply_funding(okx_events, hl_events, prev, ts, &prices);
            self.enforce_stops(ts, &prices);
            if self.risk.hard_circuit {
                self.note_equity(ts, &prices);
                prev = ts;
                continue;
            }
            let fund = funding_view(
                ts,
                okx_events,
                hl_events,
                interval_h,
                interval_source,
                &self.coin,
            );
            self.observe_known_edge(ts, &fund);
            let ctx = self.context(ts, &prices, Some(fund));
            last_ctx = ctx.clone();
            let intents = self.strategy.on_bar(&ctx);
            self.record_diag();
            self.apply_intents(&intents, &prices, ts);
            self.enforce_stops(ts, &prices);
            self.note_equity(ts, &prices);
            prev = ts;
        }
        if let Some(last) = bars.last().filter(|_| !self.risk.hard_circuit) {
            let stop_intents = self.strategy.on_stop(&last_ctx);
            let mut prices = BTreeMap::new();
            if let Some(px) = last.okx {
                prices.insert(("okx".into(), self.coin.clone()), px);
            }
            if let Some(px) = last.hl {
                prices.insert(("hl".into(), self.coin.clone()), px);
            }
            self.apply_intents(&stop_intents, &prices, last.ts);
            self.note_equity(last.ts, &prices);
        }
    }

    fn observe_known_edge(&mut self, ts: i64, fund: &FundingView) {
        if self.strategy_name != "funding_carry" && self.strategy_name != "patient_funding_carry" {
            return;
        }
        let Some(hold) = self.strategy.hold_ms() else {
            return;
        };
        let edge = known_edge_bps(
            ts,
            hold,
            fund.okx_rate,
            fund.okx_funding_time_ms,
            fund.okx_interval_hours,
            fund.hl_hourly,
            fund.hl_funding_time_ms,
        );
        self.max_known_edge_bps = self.max_known_edge_bps.max(edge.best_bps);
        self.known_edge_samples += 1;
    }

    fn record_diag(&mut self) {
        let Some(diag) = self.strategy.diagnostics() else {
            return;
        };
        let Some(rows) = diag.get("coins").and_then(|v| v.as_array()) else {
            return;
        };
        for row in rows {
            if let Some(best) = row.get("best_bps").and_then(|v| v.as_f64()) {
                self.max_known_edge_bps = self.max_known_edge_bps.max(best);
            }
        }
    }
}

fn leg_mtm(leg: &Leg, px: f64) -> f64 {
    if leg.side == "long" {
        (px - leg.entry_px) * leg.size
    } else {
        (leg.entry_px - px) * leg.size
    }
}

fn coin_of(cfg: &Config, intent: &Intent) -> String {
    for (coin, spec) in &cfg.specs {
        if intent.venue == "okx" && spec.okx_inst_id == intent.symbol {
            return coin.clone();
        }
        if intent.venue == "hl" && spec.hl_coin == intent.symbol {
            return coin.clone();
        }
    }
    intent
        .symbol
        .split('-')
        .next()
        .unwrap_or(&intent.symbol)
        .to_string()
}

fn funding_view(
    ts: i64,
    okx_events: &[(i64, f64)],
    hl_events: &[(i64, f64)],
    interval_h: Option<f64>,
    interval_source: &str,
    coin: &str,
) -> FundingView {
    let mut last_okx = None;
    for (t, rate) in okx_events {
        if *t <= ts {
            last_okx = Some((*t, *rate));
        } else {
            break;
        }
    }
    let mut last_hl = None;
    for (t, rate) in hl_events {
        if *t <= ts {
            last_hl = Some((*t, *rate));
        } else {
            break;
        }
    }
    let (okx_rate, okx_next) = if let Some((t0, rate)) = last_okx {
        let next = if let Some(h) = interval_h {
            let step = (h * HOUR_MS as f64).round() as i64;
            let mut n = t0;
            let mut guard = 0;
            while n <= ts && guard < 10_000 {
                n += step;
                guard += 1;
            }
            Some(n)
        } else {
            None
        };
        (Some(rate), next)
    } else {
        (None, None)
    };
    FundingView {
        coin: coin.into(),
        okx_rate,
        okx_interval_hours: interval_h,
        okx_funding_time_ms: okx_next,
        okx_interval_source: interval_source.into(),
        hl_hourly: last_hl.map(|(_, r)| r),
        hl_funding_time_ms: Some(((ts / HOUR_MS) + 1) * HOUR_MS),
        settlements: Vec::new(),
    }
}

fn okx_close_map(rows: &Value) -> BTreeMap<i64, f64> {
    let mut out = BTreeMap::new();
    for r in rows.as_array().into_iter().flatten() {
        if let Some(arr) = r.as_array() {
            if arr.len() >= 5 {
                if let (Some(ts), Some(c)) = (json_i64(&arr[0]), json_f64(&arr[4])) {
                    out.insert(ts, c);
                }
            }
        }
    }
    out
}

fn hl_close_map(rows: &Value) -> BTreeMap<i64, f64> {
    let mut out = BTreeMap::new();
    let Some(list) = rows.as_array() else {
        return out;
    };
    for r in list {
        if let Some(obj) = r.as_object() {
            let ts = obj
                .get("t")
                .and_then(json_i64)
                .or_else(|| obj.get("T").and_then(json_i64))
                .unwrap_or(0);
            let c = obj
                .get("c")
                .and_then(json_f64)
                .or_else(|| obj.get("close").and_then(json_f64));
            if ts != 0 {
                if let Some(c) = c {
                    out.insert(ts, c);
                }
            }
        } else if let Some(arr) = r.as_array() {
            if arr.len() >= 5 {
                if let (Some(ts), Some(c)) = (json_i64(&arr[0]), json_f64(&arr[4])) {
                    out.insert(ts, c);
                }
            }
        }
    }
    out
}

fn nearest(map: &BTreeMap<i64, f64>, ts: i64) -> Option<f64> {
    if let Some(v) = map.get(&ts) {
        return Some(*v);
    }
    let mut d = 1000i64;
    while d <= 120_000 {
        if let Some(v) = map.get(&(ts - d)) {
            return Some(*v);
        }
        if let Some(v) = map.get(&(ts + d)) {
            return Some(*v);
        }
        d += 1000;
    }
    None
}

pub fn json_f64(v: &Value) -> Option<f64> {
    match v {
        Value::Number(n) => n.as_f64(),
        Value::String(s) => s.parse().ok(),
        _ => None,
    }
}

/// Cache files store some timestamps as strings. `as_i64` misses those.
pub fn json_i64(v: &Value) -> Option<i64> {
    match v {
        Value::Number(n) => n.as_i64().or_else(|| n.as_f64().map(|f| f as i64)),
        Value::String(s) => s.parse().ok(),
        _ => None,
    }
}

fn funding_events(pack: &Value, archive: bool) -> (Vec<(i64, f64)>, Vec<(i64, f64)>) {
    let mut okx = Vec::new();
    if let Some(rows) = pack.get("okx_funding").and_then(|v| v.as_array()) {
        for r in rows {
            if let (Some(t), Some(rate)) = (
                r.get("fundingTime").and_then(json_i64),
                r.get(if archive {
                    "realizedRate"
                } else {
                    "fundingRate"
                })
                .and_then(json_f64)
                .filter(|v| v.is_finite()),
            ) {
                okx.push((t, rate));
            }
        }
    }
    okx.sort_by_key(|r| r.0);
    let mut hl = Vec::new();
    if let Some(rows) = pack.get("hl_funding").and_then(|v| v.as_array()) {
        for r in rows {
            if let (Some(t), Some(rate)) = (
                r.get("time").and_then(json_i64),
                r.get("fundingRate").and_then(json_f64),
            ) {
                hl.push((t, rate));
            }
        }
    }
    hl.sort_by_key(|r| r.0);
    (okx, hl)
}

fn build_bars(pack: &Value) -> Vec<Bar> {
    let okx_px = okx_close_map(pack.get("okx_candles").unwrap_or(&Value::Null));
    let hl_px = hl_close_map(pack.get("hl_candles").unwrap_or(&Value::Null));
    let mut bars = Vec::new();
    for (ts, op) in &okx_px {
        let Some(hp) = nearest(&hl_px, *ts) else {
            continue;
        };
        let mid = (op + hp) / 2.0;
        let spread = if mid == 0.0 {
            None
        } else {
            Some((op - hp) / mid * 10000.0)
        };
        bars.push(Bar {
            ts: *ts,
            okx: Some(*op),
            hl: Some(hp),
            spread_bps: spread,
        });
    }
    bars
}

fn spread_stats(bars: &[Bar]) -> Value {
    let spreads: Vec<f64> = bars.iter().filter_map(|b| b.spread_bps).collect();
    let frac = |th: f64| -> Option<f64> {
        if spreads.is_empty() {
            None
        } else {
            Some(spreads.iter().filter(|x| x.abs() >= th).count() as f64 / spreads.len() as f64)
        }
    };
    json!({
        "n": spreads.len(),
        "mean": mean(&spreads),
        "median": median(&spreads),
        "min": spreads.iter().copied().reduce(f64::min),
        "max": spreads.iter().copied().reduce(f64::max),
        "max_abs": spreads.iter().map(|x| x.abs()).reduce(f64::max),
        "frac_abs_ge_10": frac(10.0),
        "frac_abs_ge_19": frac(19.0),
        "frac_abs_ge_32": frac(32.0),
        "frac_abs_ge_40": frac(40.0),
    })
}

fn ex_post_value(
    block: &ExPost,
    okx: &[(i64, f64)],
    hl: &[(i64, f64)],
    start: i64,
    end: i64,
) -> Value {
    let okx_abs = okx
        .iter()
        .filter(|(t, _)| *t >= start && *t <= end)
        .map(|(_, r)| r.abs())
        .sum::<f64>()
        * 10000.0;
    let hl_abs = hl
        .iter()
        .filter(|(t, _)| *t >= start && *t <= end)
        .map(|(_, r)| r.abs())
        .sum::<f64>()
        * 10000.0;
    json!({
        "okx_settlements": block.okx_settlements,
        "hl_hours": block.hl_hours,
        "okx_signed_bps": block.okx_signed_bps,
        "hl_signed_bps": block.hl_signed_bps,
        "okx_abs_bps": okx_abs,
        "hl_abs_bps": hl_abs,
        "static_losh_bps": block.static_losh_bps,
        "static_lhso_bps": block.static_lhso_bps,
        "best_static_bps": block.best_static_bps,
        "best_static_direction": block.best_static_direction,
        "span_days": block.span_days,
        "best_static_bps_per_day": block.best_static_bps_per_day,
        "hl_hourly_times_8_used": false,
        "note": "Ex-post sum of public settlement rates while a hedge is imagined held for the whole window. The favorable direction is known only after the window. This is not a fill and not locked income.",
    })
}

fn conclusion(
    name: &str,
    stats: &Value,
    thr: f64,
    hurdle: f64,
    taker: f64,
    max_known: f64,
    full: &ExPost,
    last7: &ExPost,
    roll24: Option<f64>,
    n_trades: usize,
    pnl: f64,
    directional: bool,
    coin: &str,
) -> String {
    let mean_s = fmt_opt(stats.get("mean"));
    let med_s = fmt_opt(stats.get("median"));
    let min_s = fmt_opt(stats.get("min"));
    let max_s = fmt_opt(stats.get("max"));
    if name == "overlap_carry_screen" {
        return format!("{coin} screen only; no orders were emitted. Hourly mid mean {mean_s}, median {med_s}, min {min_s} (negative extreme only), max {max_s} (positive extreme). Overlap spread gate stays 40 bps. Known next-settlement edge max {} bps versus the 27 bps hurdle. Trades {n_trades}. This is not a 30% annualized claim.", fmt_nd(Some(max_known), 5));
    }
    if name == "hl_okx_basis" {
        let min_v = stats.get("min").and_then(json_f64).unwrap_or(0.0);
        let max_v = stats.get("max").and_then(json_f64).unwrap_or(0.0);
        let reached = min_v.abs() >= thr || max_v >= thr;
        let reach = if reached {
            format!("At least one side of the hourly mid reached the {thr:.0} bps entry.")
        } else {
            format!("Neither side of the hourly mid reached the {thr:.0} bps entry.")
        };
        return format!("{coin} hourly mid spread mean {mean_s}, median {med_s}, min {min_s} (OKX below HL), max {max_s} (OKX above HL). {reach} Trades {n_trades}. This sample does not support a 30% annualized claim.");
    }
    if name == "confirmed_hl_okx_basis" {
        return format!("{coin} confirmed_hl_okx_basis requires two consecutive hourly closes past the {thr:.0} bps gate, same sign, before a candle entry. Stop, 24h/48h hold, and the 27 bps taker-plus-slip reserve are unchanged. Hourly closes are not books. Trades {n_trades}, PnL {}. This is not a 30% annualized claim.", fmt_nd(Some(pnl), 4));
    }
    if name == "funding_carry" || name == "patient_funding_carry" {
        let pace = last7.best_static_bps_per_day.unwrap_or(0.0);
        let static_bps = full.best_static_bps;
        let static_note = if static_bps + 1e-9 < hurdle {
            format!(
                "does not clear the {} bps all-in hurdle",
                fmt_nd(Some(hurdle), 2)
            )
        } else {
            "is above the all-in hurdle only as a hindsight sum, and is still not a fill".into()
        };
        let pace_note = if pace * 30.0 < taker {
            format!("30 days at that pace does not repay {taker:.0} bps of taker.")
        } else {
            format!("30 days at that last-7-day pace is {:.2} bps before costs. That is still hindsight, not a fill, and it does not lower the 27 bps known-settlement hurdle.", pace * 30.0)
        };
        let clock = if name == "patient_funding_carry" {
            if n_trades == 0 {
                " The 30-day review clock does not lower the entry hurdle. It did not open a trade."
            } else {
                " The 30-day review clock does not lower the entry hurdle. Early flatten still applies."
            }
        } else {
            " Planned hold stays 24h with a 48h hard cap."
        };
        return format!(
            "{coin}: no locked HL hourly x 8 income. Max next-settlement edge in sample {} bps versus hurdle {} bps (taker {} plus slip buffer). Best hindsight 24h static funding {} bps. Last 7 days best static net {} bps ({} bps/day); {pace_note} Full-window hindsight static {} bps before costs in direction {} {static_note}. Trades {n_trades}, strategy PnL {}.{clock} Not a 30% annualized result.",
            fmt_nd(Some(max_known), 5),
            fmt_nd(Some(hurdle), 2),
            fmt_nd(Some(taker), 2),
            fmt_nd(roll24, 5),
            fmt_nd(Some(last7.best_static_bps), 5),
            fmt_nd(Some(pace), 5),
            fmt_nd(Some(full.best_static_bps), 5),
            full.best_static_direction,
            fmt_nd(Some(pnl), 4),
        );
    }
    let kind = if directional {
        "Directional, not arbitrage."
    } else {
        ""
    };
    let gap = if directional {
        " Hourly closes can gap through the 0.8% single-trade stop."
    } else {
        ""
    };
    format!("{kind} Trades {n_trades}, PnL {}.{gap} Candle fills, taker costs, shared circuits. This is not a live result and not a 30% annualized claim.", fmt_nd(Some(pnl), 4))
}

fn fmt_opt(v: Option<&Value>) -> String {
    match v.and_then(json_f64) {
        Some(x) => format!("{x:.5}"),
        None => "null".into(),
    }
}

fn build_report(
    cfg: &Config,
    strategy_name: &str,
    pack: &Value,
    host: &BacktestHost,
    bars: &[Bar],
    okx: &[(i64, f64)],
    hl: &[(i64, f64)],
    interval_h: Option<f64>,
    interval_source: &str,
    coin: &str,
) -> Value {
    let stats = spread_stats(bars);
    let end_eq = host
        .equity_curve
        .last()
        .map(|(_, e)| *e)
        .unwrap_or(cfg.capital_usd);
    let capital = cfg.capital_usd;
    let pnl = end_eq - capital;
    let (taker, slip) = taker_leg_bps(cfg);
    let hurdle = round_trip_hurdle_bps(cfg, Some(&host.params())).unwrap_or(taker + slip);
    let (start, end) = if let (Some(oa), Some(ob), Some(ha), Some(hb)) =
        (okx.first(), okx.last(), hl.first(), hl.last())
    {
        (oa.0.min(ha.0), ob.0.max(hb.0))
    } else if let (Some(a), Some(b)) = (bars.first(), bars.last()) {
        (a.ts, b.ts)
    } else {
        (0, 0)
    };
    let full = ex_post_static(okx, hl, start, end);
    let last7 = ex_post_static(okx, hl, end - 7 * 86_400_000, end);
    let roll24 = if matches!(
        strategy_name,
        "funding_carry" | "patient_funding_carry" | "hl_okx_basis" | "confirmed_hl_okx_basis"
    ) {
        Some(rolling_best(okx, hl, 86_400_000))
    } else {
        None
    };
    let directional = host.strategy.directional();
    let entered = !host.book.trades.is_empty()
        || host
            .book
            .events
            .iter()
            .any(|ev| ev.get("type").and_then(|v| v.as_str()) == Some("open"));
    let fees = host
        .book
        .trades
        .iter()
        .filter_map(|t| t.get("fees").and_then(json_f64))
        .sum::<f64>();
    let funding = host
        .book
        .trades
        .iter()
        .filter_map(|t| t.get("funding").and_then(json_f64))
        .sum::<f64>();
    let price = host
        .book
        .trades
        .iter()
        .filter_map(|t| t.get("price_pnl").and_then(json_f64))
        .sum::<f64>();
    let thr = entry_threshold_bps(cfg, coin);
    let text = conclusion(
        strategy_name,
        &stats,
        thr,
        hurdle,
        taker,
        host.max_known_edge_bps,
        &full,
        &last7,
        roll24,
        host.book.trades.len(),
        pnl,
        directional,
        coin,
    );
    json!({
        "strategy": strategy_name,
        "coin": coin,
        "directional": directional,
        "not_live_trading": true,
        "window": {
            "start_ms": pack.get("start_ms").cloned().unwrap_or(json!(start)),
            "end_ms": pack.get("end_ms").cloned().unwrap_or(json!(end)),
            "days": pack.get("days").cloned().unwrap_or(Value::Null),
            "cache": pack.get("_cache").cloned().unwrap_or(Value::Null),
            "refreshed": pack.get("_refreshed").and_then(|v| v.as_bool()).unwrap_or(false),
            "window_bjt": pack.get("window_bjt").cloned().unwrap_or(Value::Null),
        },
        "sample": {
            "matched_hourly_bars": bars.len(),
            "okx_funding_events": okx.len(),
            "hl_funding_events": hl.len(),
            "okx_interval_hours": interval_h,
            "okx_interval_source": interval_source,
        },
        "costs": {
            "taker_four_leg_bps": taker,
            "slip_buffer_bps": slip,
            "entry_hurdle_bps": hurdle,
            "maker_not_used": true,
            "basis_entry_threshold_bps": thr,
            "note": "Hedge plugins reserve taker+slip at entry and do not assume maker. Directional plugins pay taker plus min slip on each candle fill. Hourly closes are not executable books.",
        },
        "spread_stats_bps": stats,
        "known_next_settlement": {
            "max_best_edge_bps": host.max_known_edge_bps,
            "samples": host.known_edge_samples,
            "hl_hourly_times_8_used": false,
            "scored": "next OKX settlement and next HL hour only",
        },
        "ex_post_funding": {
            "full_sample": ex_post_value(&full, okx, hl, start, end),
            "last_7d": ex_post_value(&last7, okx, hl, end - 7 * 86_400_000, end),
            "max_rolling_24h_best_static_bps": roll24,
        },
        "performance": {
            "end_equity": end_eq,
            "pnl": pnl,
            "pnl_pct_on_capital": if capital != 0.0 { pnl / capital * 100.0 } else { 0.0 },
            "fees": fees,
            "funding": funding,
            "price_pnl": price,
            "max_drawdown_pct": host.max_dd * 100.0,
            "trades": host.book.trades.len(),
            "entered": entered,
            "soft_circuit": host.risk.soft_circuit,
            "hard_circuit": host.risk.hard_circuit,
            "hard_reason": host.risk.hard_reason,
        },
        "shared_risk": {
            "capital_usd": capital,
            "leverage": cfg.leverage,
            "leverage_cap": cfg.leverage_cap,
            "soft_drawdown_pct": cfg.risk.soft_drawdown_pct,
            "hard_drawdown_pct": cfg.risk.hard_drawdown_pct,
            "daily_loss_pct": cfg.risk.daily_loss_pct,
            "single_trade_loss_pct_of_capital": cfg.risk.single_trade_loss_pct_of_capital,
            "patient_exempt_from_24h_48h": strategy_name == "patient_funding_carry",
        },
        "conclusion": text,
        "trades": host.book.trades,
        "supports_30pct_annualized": false,
    })
}

pub(crate) fn gap_report(strategy: &str, coin: &str, reason: &str, coverage: &Value) -> Value {
    json!({
        "strategy":strategy,"coin":coin,"status":"INVALID_DECLARED_GAP","coverage":coverage,
        "performance":{"trades":null,"pnl":null,"entered":null,"end_equity":null,"max_drawdown_pct":null},
        "known_next_settlement":{"max_best_edge_bps":null},"funding":{"max_known_edge_bps":null},
        "trades":null,"not_live_trading":true,
        "conclusion":format!("INVALID_DECLARED_GAP — {reason}")
    })
}

fn render_markdown(report: &Value) -> String {
    if report["status"] == "INVALID_DECLARED_GAP" {
        return format!("{}\n", report["conclusion"].as_str().unwrap_or_default());
    }
    let p = &report["performance"];
    let s = &report["spread_stats_bps"];
    let c = &report["costs"];
    let w = &report["window"];
    let mut lines = vec![
        format!("# Backtest `{}`", report["strategy"].as_str().unwrap_or("")),
        String::new(),
        "Paper and backtest only. Public candles and funding. No API keys, no live orders, no profit claim.".into(),
        String::new(),
    ];
    if report
        .get("directional")
        .and_then(|v| v.as_bool())
        .unwrap_or(false)
    {
        lines.push("**Directional strategy.** This is inventory risk on one venue, not a delta-neutral hedge.".into());
        lines.push(String::new());
    }
    lines.push("## Window".into());
    lines.push(String::new());
    lines.push(format!(
        "- coin {}",
        report.get("coin").and_then(|v| v.as_str()).unwrap_or("BTC")
    ));
    lines.push(format!(
        "- cache `{}` refreshed={}",
        w.get("cache")
            .map(|v| v.to_string())
            .unwrap_or_else(|| "null".into()),
        w.get("refreshed").unwrap_or(&Value::Null)
    ));
    lines.push(format!(
        "- bars {}",
        report["sample"]["matched_hourly_bars"]
    ));
    lines.push(String::new());
    lines.push("## Costs and shared risk".into());
    lines.push(String::new());
    lines.push(format!(
        "- Four-leg taker {} bps, slip buffer {} bps, entry hurdle {} bps. Maker not used.",
        c["taker_four_leg_bps"], c["slip_buffer_bps"], c["entry_hurdle_bps"]
    ));
    lines.push(format!(
        "- Basis threshold remains {} bps.",
        c["basis_entry_threshold_bps"]
    ));
    lines.push(format!(
        "- Capital {}, leverage {}x, hard cap {}x.",
        report["shared_risk"]["capital_usd"],
        report["shared_risk"]["leverage"],
        report["shared_risk"]["leverage_cap"]
    ));
    lines.push(String::new());
    lines.push("## Hourly mid spread (OKX close minus HL close)".into());
    lines.push(String::new());
    lines.push(format!(
        "- mean {}, median {}, min {}, max {}",
        fmt_opt(s.get("mean")),
        fmt_opt(s.get("median")),
        fmt_opt(s.get("min")),
        fmt_opt(s.get("max"))
    ));
    lines.push(
        "- min is the negative extreme (OKX cheaper). max is the positive extreme (OKX richer)."
            .into(),
    );
    lines.push(String::new());
    lines.push("## Result".into());
    lines.push(String::new());
    lines.push(format!(
        "- trades {}, entered {}",
        p["trades"], p["entered"]
    ));
    lines.push(format!(
        "- end equity {}, PnL {}",
        fmt_nd(p.get("end_equity").and_then(json_f64), 4),
        fmt_nd(p.get("pnl").and_then(json_f64), 4)
    ));
    lines.push(format!(
        "- max drawdown {}%",
        fmt_nd(p.get("max_drawdown_pct").and_then(json_f64), 4)
    ));
    lines.push(format!(
        "- soft circuit {}, hard circuit {}",
        p["soft_circuit"], p["hard_circuit"]
    ));
    lines.push(String::new());
    lines.push("## What this sample cannot support".into());
    lines.push(String::new());
    lines.push(
        report
            .get("conclusion")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .to_string(),
    );
    lines.push(String::new());
    lines.push(
        "It cannot support 30% annualized returns, live fill quality, or a maker-fee cost.".into(),
    );
    lines.push(String::new());
    if let Some(comp) = report.get("comparison") {
        lines.push("## Later public pull (does not replace the locked cache)".into());
        lines.push(String::new());
        lines.push(
            comp.get("note")
                .and_then(|v| v.as_str())
                .unwrap_or("")
                .to_string(),
        );
        lines.push(String::new());
    }
    lines.join("\n")
}

fn load_pack(cfg: &Config, coin: &str, days: i64, refresh: bool) -> Result<Value> {
    if refresh {
        bail!("refusing to refresh: this command reads existing caches and will not rewrite btc_30d.json, btc_30d_refresh.json, or *_30d/_90d/_180d files");
    }
    let name = format!("{}_{days}d.json", coin.to_lowercase());
    if name == "btc_30d.json" && coin != "BTC" {
        bail!("refusing to load a non-BTC request as the locked BTC cache");
    }
    let path = cfg.repo_root.join("backtest/data").join(&name);
    if !path.exists() {
        bail!(
            "missing cache {}; refusing to download over a locked name",
            path.display()
        );
    }
    let mut pack: Value = serde_json::from_str(
        &fs::read_to_string(&path).with_context(|| path.display().to_string())?,
    )?;
    if let Some(obj) = pack.as_object_mut() {
        obj.insert(
            "_cache".into(),
            Value::String(format!("backtest/data/{name}")),
        );
        obj.insert("_refreshed".into(), Value::Bool(false));
    }
    Ok(pack)
}

fn attach_refresh(cfg: &Config, strategy_name: &str, report: &mut Value) -> Result<()> {
    let path = cfg.repo_root.join("backtest/data/btc_30d_refresh.json");
    if !path.exists() {
        return Ok(());
    }
    let pack: Value = serde_json::from_str(&fs::read_to_string(&path)?)?;
    let (okx, hl) = funding_events(&pack, false);
    let (interval_h, interval_source) =
        infer_okx_interval_hours(&okx.iter().map(|(t, _)| *t).collect::<Vec<_>>());
    let bars = build_bars(&pack);
    let mut host = BacktestHost::new(cfg, strategy_name, "BTC")?;
    host.run_bars(&bars, &okx, &hl, interval_h, interval_source);
    let end_eq = host
        .equity_curve
        .last()
        .map(|(_, e)| *e)
        .unwrap_or(cfg.capital_usd);
    let stats = spread_stats(&bars);
    report.as_object_mut().context("backtest report must be an object")?.insert("comparison".into(), json!({
        "cache": "backtest/data/btc_30d_refresh.json",
        "start_ms": pack.get("start_ms").cloned().unwrap_or(Value::Null),
        "end_ms": pack.get("end_ms").cloned().unwrap_or(Value::Null),
        "bars": bars.len(),
        "spread_stats_bps": stats,
        "trades": host.book.trades.len(),
        "pnl": end_eq - cfg.capital_usd,
        "max_drawdown_pct": host.max_dd * 100.0,
        "fees": host.book.trades.iter().filter_map(|t| t.get("fees").and_then(json_f64)).sum::<f64>(),
        "funding": host.book.trades.iter().filter_map(|t| t.get("funding").and_then(json_f64)).sum::<f64>(),
        "max_known_edge_bps": host.max_known_edge_bps,
        "note": "This is a later public pull of a shifted 30-day window, not the locked cache. Keep the locked mean, median, min, and max above. Do not rewrite them from this pull.",
    }));
    Ok(())
}

pub fn run_backtest(
    cfg: &Config,
    strategy_name: Option<&str>,
    days: i64,
    refresh: bool,
    reports_dir: Option<&Path>,
    write: bool,
    coin: &str,
) -> Result<Value> {
    run_backtest_from_archive(
        cfg,
        strategy_name,
        days,
        refresh,
        reports_dir,
        write,
        coin,
        None,
    )
}

// The frozen BTC pack predates the labeled archive schema and uses the
// original cache's time alignment and funding interpretation.
pub(crate) fn read_linear_archive(cfg: &Config, path: &Path) -> Result<(Value, bool)> {
    let bytes = fs::read(path).with_context(|| format!("read archive {}", path.display()))?;
    let mut data: Value = serde_json::from_slice(&bytes)
        .with_context(|| format!("parse archive {}", path.display()))?;
    let legacy = data.get("coin").is_none()
        && data.get("coverage").is_none()
        && fs::read(cfg.repo_root.join("backtest/data/btc_30d.json"))
            .is_ok_and(|frozen| frozen == bytes);
    if legacy {
        data["coin"] = json!("BTC");
    }
    Ok((data, legacy))
}

pub(crate) struct LinearBacktestArtifacts {
    curve: Vec<(i64, f64)>,
    trades: Vec<Value>,
    capital: f64,
}

fn append_csv_row(out: &mut String, fields: impl IntoIterator<Item = String>) {
    out.push_str(&crate::paper::runtime::csv_row(fields));
    out.push_str("\r\n");
}

fn csv_bjt(ts: i64) -> String {
    use chrono::TimeZone;
    crate::timeutil::bjt()
        .timestamp_millis_opt(ts)
        .single()
        .map_or_else(String::new, |dt| dt.format("%Y-%m-%d %H:%M:%S").to_string())
}

impl LinearBacktestArtifacts {
    pub(crate) fn write_csv(self, dir: &Path, suffix: &str) -> Result<(PathBuf, PathBuf)> {
        let mut equity = String::from("ts_ms,bjt,equity,drawdown_pct\r\n");
        let mut peak = self.capital;
        let mut hour_drawdown: f64 = 0.0;
        let mut marks = self.curve.into_iter().peekable();
        while let Some((ts, value)) = marks.next() {
            peak = peak.max(value);
            if peak > 0.0 {
                hour_drawdown = hour_drawdown.max((peak - value) / peak * 100.0);
            }
            // The final bar can also contain a liquidation mark at the same timestamp.
            // Keep the closing equity and the worst drawdown observed within that hour.
            if marks.peek().is_some_and(|&(next_ts, _)| next_ts == ts) {
                continue;
            }
            append_csv_row(
                &mut equity,
                [
                    ts.to_string(),
                    csv_bjt(ts),
                    value.to_string(),
                    hour_drawdown.to_string(),
                ],
            );
            hour_drawdown = 0.0;
        }
        let mut trades = String::from("trade_id,coin,tag,opened_ms,opened_bjt,closed_ms,closed_bjt,reason,fees,funding,price_pnl,pnl,venues\r\n");
        for trade in &self.trades {
            let field = |key: &str| match &trade[key] {
                Value::String(value) => value.clone(),
                Value::Null => String::new(),
                value => value.to_string(),
            };
            let venues = trade["venues"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(Value::as_str)
                .collect::<Vec<_>>()
                .join("+");
            let stamp = |key: &str| trade[key].as_i64().map_or_else(String::new, csv_bjt);
            append_csv_row(
                &mut trades,
                [
                    field("trade_id"),
                    field("coin"),
                    field("tag"),
                    field("opened_ms"),
                    stamp("opened_ms"),
                    field("closed_ms"),
                    stamp("closed_ms"),
                    field("reason"),
                    field("fees"),
                    field("funding"),
                    field("price_pnl"),
                    field("pnl"),
                    venues,
                ],
            );
        }
        let equity_path = dir.join(format!("backtest_equity{suffix}.csv"));
        let trades_path = dir.join(format!("backtest_trades{suffix}.csv"));
        fs::write(&equity_path, equity)?;
        fs::write(&trades_path, trades)?;
        Ok((equity_path, trades_path))
    }
}

pub fn run_backtest_from_archive(
    cfg: &Config,
    strategy_name: Option<&str>,
    days: i64,
    refresh: bool,
    reports_dir: Option<&Path>,
    write: bool,
    coin: &str,
    archive: Option<&Path>,
) -> Result<Value> {
    run_backtest_capturing(
        cfg,
        strategy_name,
        days,
        refresh,
        reports_dir,
        write,
        coin,
        archive,
        None,
    )
}

/// Run an offline linear backtest and optionally export its equity and closed trades.
#[allow(clippy::too_many_arguments)]
pub fn run_backtest_with_csv(
    cfg: &Config,
    strategy_name: Option<&str>,
    days: i64,
    reports_dir: Option<&Path>,
    write: bool,
    coin: &str,
    archive: Option<&Path>,
    export_csv: bool,
) -> Result<Value> {
    let mut artifacts = None;
    let report = run_backtest_capturing(
        cfg,
        strategy_name,
        days,
        false,
        reports_dir,
        write,
        coin,
        archive,
        export_csv.then_some(&mut artifacts),
    )?;
    if let Some(artifacts) = artifacts.filter(|_| write) {
        let out = reports_dir
            .map(Path::to_path_buf)
            .unwrap_or_else(|| rust_reports_dir(&cfg.repo_root));
        artifacts.write_csv(&out, "")?;
    }
    Ok(report)
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn run_backtest_capturing(
    cfg: &Config,
    strategy_name: Option<&str>,
    days: i64,
    refresh: bool,
    reports_dir: Option<&Path>,
    write: bool,
    coin: &str,
    archive: Option<&Path>,
    artifacts: Option<&mut Option<LinearBacktestArtifacts>>,
) -> Result<Value> {
    let coin = coin.to_uppercase();
    let name = resolve_strategy_name(cfg, strategy_name)?;
    anyhow::ensure!(
        artifacts.is_none()
            || !matches!(
                name.as_str(),
                "cross_venue_basis" | "cross_venue_funding" | "okx_perp_vs_expiry"
            ),
        "--export-csv requires a linear strategy"
    );
    if archive.is_some()
        && matches!(
            name.as_str(),
            "cross_venue_basis" | "cross_venue_funding" | "okx_perp_vs_expiry"
        )
    {
        bail!("this archive format is for Hyperliquid/OKX linear perpetuals");
    }
    if name == "cross_venue_basis" || name == "cross_venue_funding" {
        return crate::venues::cross_sim::run_cross_backtest(
            cfg,
            &name,
            Some(&coin),
            None,
            None,
            write,
            reports_dir,
        );
    }
    if name == "okx_perp_vs_expiry" {
        return crate::expiry::run_expiry_backtest(cfg, reports_dir, write);
    }
    let mut cfg = cfg.clone();
    ensure_coin_spec(&mut cfg, &coin);
    let (pack, strict_archive) = if let Some(path) = archive {
        let (mut data, legacy) = read_linear_archive(&cfg, path)?;
        if data["coin"] != coin || data["days"] != days {
            bail!("archive does not match requested coin and days");
        }

        data["_cache"] = json!(path.display().to_string());
        data["_refreshed"] = json!(false);
        (data, !legacy)
    } else {
        (load_pack(&cfg, &coin, days, refresh)?, false)
    };
    let (okx, hl) = funding_events(&pack, strict_archive);
    let (interval_h, interval_source) =
        infer_okx_interval_hours(&okx.iter().map(|(t, _)| *t).collect::<Vec<_>>());
    let bars = build_bars(&pack);
    let invalid_archive = if strict_archive {
        let start = pack["start_ms"].as_i64().context("missing archive start")?;
        let end = pack["end_ms"].as_i64().context("missing archive end")?;
        let okx_times: Vec<_> = okx.iter().map(|row| row.0).collect();
        let hl_times: Vec<_> = hl.iter().map(|row| row.0).collect();
        let expected = days
            .checked_mul(24)
            .filter(|n| *n > 0 && *n <= 180 * 24)
            .context("invalid archive duration")?;
        let candles_ok = bars.len() as i64 == expected
            && end.checked_sub(start) == Some(expected * HOUR_MS)
            && bars.iter().enumerate().all(|(i, b)| {
                b.ts == start + i as i64 * HOUR_MS
                    && [b.okx, b.hl]
                        .iter()
                        .all(|p| p.is_some_and(|x| x.is_finite() && x > 0.))
            });
        pack["coverage"]["status"] != "COMPLETE"
            || !candles_ok
            || !crate::funding::covers_window(&okx_times, interval_h, start, end)
            || !crate::funding::covers_window(&hl_times, Some(1.), start, end)
    } else {
        false
    };
    let mut report = if invalid_archive || bars.is_empty() || okx.is_empty() || hl.is_empty() {
        let coverage = json!({"matched_hourly_bars":bars.len(),"okx_funding_events":okx.len(),"hl_funding_events":hl.len(),"start_ms":pack["start_ms"],"end_ms":pack["end_ms"]});
        let mut gap = gap_report(
            &name,
            &coin,
            "incomplete candles or settled funding",
            &coverage,
        );
        gap["sample"] = coverage;
        gap
    } else {
        let mut host = BacktestHost::new(&cfg, &name, &coin)?;
        host.run_bars(&bars, &okx, &hl, interval_h, interval_source);
        let report = build_report(
            &cfg,
            &name,
            &pack,
            &host,
            &bars,
            &okx,
            &hl,
            interval_h,
            interval_source,
            &coin,
        );
        if let Some(out) = artifacts {
            *out = Some(LinearBacktestArtifacts {
                curve: host.equity_curve,
                trades: host.book.trades,
                capital: cfg.capital_usd,
            });
        }
        report
    };
    if coin == "BTC"
        && days == 30
        && archive.is_none()
        && report["status"] != "INVALID_DECLARED_GAP"
    {
        attach_refresh(&cfg, &name, &mut report)?;
    }
    if write {
        let out_dir = reports_dir
            .map(Path::to_path_buf)
            .unwrap_or_else(|| rust_reports_dir(&cfg.repo_root));
        fs::create_dir_all(&out_dir)?;
        let stem = if days == 30 && coin == "BTC" {
            format!("backtest_{name}")
        } else if days == 30 {
            format!("backtest_{name}_{coin}")
        } else {
            format!("backtest_{name}_{coin}_{days}d")
        };
        let md = out_dir.join(format!("{stem}.md"));
        let js = out_dir.join(format!("{stem}.json"));
        // Locked originals live in paper/reports. This writer stays in the rust directory
        // unless the caller picked somewhere else, and it never touches the cache.
        if md.starts_with(cfg.repo_root.join("paper/reports"))
            && !md.starts_with(rust_reports_dir(&cfg.repo_root))
            && reports_dir.is_none()
        {
            bail!("refusing to overwrite a landed report at {}", md.display());
        }
        fs::write(&js, serde_json::to_string_pretty(&report)? + "\n")?;
        fs::write(&md, render_markdown(&report))?;
        report
            .as_object_mut()
            .context("backtest report must be an object")?
            .insert("_wrote".into(), Value::String(md.display().to_string()));
    }
    let _ = py_sig4;
    Ok(report)
}

pub fn default_reports(cfg: &Config) -> PathBuf {
    rust_reports_dir(&cfg.repo_root)
}

#[cfg(test)]
mod csv_tests {
    use super::*;

    #[test]
    fn linear_csv_matches_hourly_and_trade_metrics() -> Result<()> {
        let mut escaped = String::new();
        append_csv_row(
            &mut escaped,
            ["one".into(), "comma, quote \" and \r\n".into()],
        );
        assert_eq!(escaped, "one,\"comma, quote \"\" and \r\n\"\r\n");
        let cfg = crate::config::load_config(None)?;
        let archive = cfg.repo_root.join("backtest/data/btc_30d.json");
        let root = crate::download::report_directory(&std::env::temp_dir())?;
        for strategy in ["hl_okx_basis", "grid"] {
            let plain = root.join(format!("{strategy}-plain"));
            let exported = root.join(strategy);
            let run = |dir: &Path, export| {
                run_backtest_with_csv(
                    &cfg,
                    Some(strategy),
                    30,
                    Some(dir),
                    true,
                    "BTC",
                    Some(&archive),
                    export,
                )
            };
            let baseline = run(&plain, false)?;
            let report = run(&exported, true)?;
            assert_eq!(baseline["performance"], report["performance"]);
            assert_eq!(fs::read_dir(&plain)?.count(), 2);
            for extension in ["json", "md"] {
                let filename = format!("backtest_{strategy}.{extension}");
                assert_eq!(
                    fs::read(plain.join(&filename))?,
                    fs::read(exported.join(&filename))?
                );
            }
            let equity = fs::read_to_string(exported.join("backtest_equity.csv"))?;
            let mut rows = equity.lines();
            assert_eq!(rows.next(), Some("ts_ms,bjt,equity,drawdown_pct"));
            let mut timestamps = Vec::new();
            let mut max_drawdown: f64 = 0.0;
            let mut end_equity = 0.0;
            for row in rows {
                let fields: Vec<_> = row.split(',').collect();
                assert_eq!(fields.len(), 4);
                let ts = fields[0].parse()?;
                timestamps.push(ts);
                chrono::NaiveDateTime::parse_from_str(fields[1], "%Y-%m-%d %H:%M:%S")?;
                assert_eq!(fields[1], csv_bjt(ts));
                end_equity = fields[2].parse()?;
                let drawdown = fields[3].parse::<f64>()?;
                assert!(drawdown >= 0.0);
                max_drawdown = max_drawdown.max(drawdown);
            }
            assert_eq!(
                json!(timestamps.len()),
                report["sample"]["matched_hourly_bars"]
            );
            assert!(timestamps.windows(2).all(|w| w[0] < w[1]));
            assert_eq!(json!(end_equity), report["performance"]["end_equity"]);
            assert_eq!(
                json!(max_drawdown),
                report["performance"]["max_drawdown_pct"]
            );
            let trades = fs::read_to_string(exported.join("backtest_trades.csv"))?;
            let mut rows = trades.lines();
            assert_eq!(rows.next(), Some("trade_id,coin,tag,opened_ms,opened_bjt,closed_ms,closed_bjt,reason,fees,funding,price_pnl,pnl,venues"));
            let ledger: Vec<_> = rows.collect();
            assert_eq!(json!(ledger.len()), report["performance"]["trades"]);
            assert_eq!(ledger.is_empty(), strategy == "hl_okx_basis");
            if let Some(row) = ledger.first() {
                let fields: Vec<_> = row.split(',').collect();
                let trade = &report["trades"][0];
                assert_eq!(fields.len(), 13);
                assert_eq!(fields[0], trade["trade_id"].as_str().unwrap());
                assert_eq!(fields[1], "BTC");
                assert_eq!(fields[4], csv_bjt(fields[3].parse()?));
                assert_eq!(fields[6], csv_bjt(fields[5].parse()?));
                assert_eq!(fields[7], trade["reason"].as_str().unwrap());
                assert_eq!(fields[11].parse::<f64>()?, trade["pnl"].as_f64().unwrap());
                assert!(!fields[12].is_empty());
            }
        }
        fs::remove_dir_all(root)?;
        Ok(())
    }
}
