//! Cross-venue backtest host.
//!
//! A fill is the next hour's USD close after the signal, not a book. The
//! all-in cost charged on a fill is the entry hurdle minus the 2 bp extra.
//! Missing FX drops the hour. It is not replaced with 1.0. The locked
//! Hyperliquid+OKX cache path is refused.

use anyhow::{bail, Context, Result};
use serde_json::{json, Value};
use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};

use crate::config::{param_f64, param_str, Config};
use crate::risk::{
    hold_cap_ms, intent_is_banned, per_venue_notional, single_trade_loss_usd, RiskState,
};
use crate::sim::json_f64;
use crate::strategy::{create_strategy, Strategy};
use crate::timeutil::{bjt_minute, day_key, py_sig4, HOUR_MS};
use crate::types::{BookView, FundingView, Intent, PositionView, StrategyContext, VenueSettlement};
use crate::venues::clock::{
    edge_from_projected, project_settlement, resolve_interval, rolling_hindsight_best,
};
use crate::venues::costs::pair_cost;
use crate::venues::paths::rust_reports_dir;
use crate::venues::registry::{get_venue, is_locked_hl_okx, skipped_venues};

pub const PAIRS: &[(&str, &str)] = &[
    ("okx", "bitget"),
    ("okx", "gate"),
    ("bitget", "gate"),
    ("hl", "bitget"),
    ("hl", "gate"),
    ("kraken", "hl"),
    ("kraken", "dydx"),
    ("dydx", "hl"),
    ("bybit", "okx"),
    ("bybit", "bitget"),
    ("bybit", "gate"),
];
pub const COINS: &[&str] = &["BTC", "ETH"];
pub const STRATEGIES: &[&str] = &["cross_venue_basis", "cross_venue_funding"];

#[derive(Clone, Debug)]
struct XLeg {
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
}

struct XBook {
    cash: f64,
    positions: Vec<XLeg>,
    trades: Vec<Value>,
    seq: u64,
}

impl XBook {
    fn new_id(&mut self) -> String {
        self.seq += 1;
        format!("x{}", self.seq)
    }
}

pub struct CrossHost {
    cfg: Config,
    strategy_name: String,
    pack: Value,
    left: String,
    right: String,
    coin: String,
    strategy: Box<dyn Strategy>,
    risk: RiskState,
    book: XBook,
    equity_curve: Vec<(i64, f64)>,
    max_dd: f64,
    peak: f64,
    skipped: Vec<Value>,
    max_abs_spread: f64,
    hours_ge_hurdle: i64,
    max_known_edge: f64,
    signals: i64,
    cost: Value,
}

impl CrossHost {
    fn new(cfg: &Config, strategy_name: &str, pack: &Value) -> Result<Self> {
        let left = pack["left"].as_str().unwrap_or("").to_string();
        let right = pack["right"].as_str().unwrap_or("").to_string();
        let coin = pack["coin"].as_str().unwrap_or("BTC").to_string();
        let params = cfg.params(strategy_name);
        let cost = pair_cost(
            get_venue(&left)?,
            get_venue(&right)?,
            param_f64(&params, "slip_bps_per_leg"),
            param_f64(&params, "extra_buffer_bps"),
        )?;
        Ok(Self {
            cfg: cfg.clone(),
            strategy_name: strategy_name.into(),
            pack: pack.clone(),
            left,
            right,
            coin,
            strategy: create_strategy(strategy_name, cfg)?,
            risk: RiskState::new(cfg),
            book: XBook {
                cash: cfg.capital_usd,
                positions: Vec::new(),
                trades: Vec::new(),
                seq: 0,
            },
            equity_curve: Vec::new(),
            max_dd: 0.0,
            peak: cfg.capital_usd,
            skipped: Vec::new(),
            max_abs_spread: 0.0,
            hours_ge_hurdle: 0,
            max_known_edge: 0.0,
            signals: 0,
            cost,
        })
    }

    fn params(&self) -> serde_json::Map<String, Value> {
        self.cfg.params(&self.strategy_name)
    }

    fn px(prices: &BTreeMap<String, f64>, venue: &str) -> Option<f64> {
        prices.get(venue).copied()
    }

    fn mtm(leg: &XLeg, px: f64) -> f64 {
        if leg.side == "long" {
            (px - leg.entry_px) * leg.size
        } else {
            (leg.entry_px - px) * leg.size
        }
    }

    fn mark(&self, prices: &BTreeMap<String, f64>) -> f64 {
        let mut unreal = 0.0;
        for leg in &self.book.positions {
            if let Some(px) = Self::px(prices, &leg.venue) {
                unreal += Self::mtm(leg, px);
            }
        }
        self.book.cash + unreal
    }

    fn note(&mut self, ts: i64, prices: &BTreeMap<String, f64>) {
        let eq = self.mark(prices);
        if eq > self.peak {
            self.peak = eq;
        }
        if self.peak != 0.0 {
            self.max_dd = self.max_dd.max((self.peak - eq) / self.peak);
        }
        self.risk.roll_day(&day_key(ts), eq);
        let _ = self.risk.observe_equity(eq);
        self.equity_curve.push((ts, eq));
    }

    fn close(&mut self, legs: &[XLeg], prices: &BTreeMap<String, f64>, ts: i64, reason: &str) {
        let Some(first) = legs.first() else {
            return;
        };
        let mut price_pnl = 0.0;
        for leg in legs {
            if let Some(px) = Self::px(prices, &leg.venue) {
                price_pnl += Self::mtm(leg, px);
            }
        }
        self.book.cash += price_pnl;
        let fees = legs.iter().map(|l| l.fees).sum::<f64>();
        let funding = legs.iter().map(|l| l.funding).sum::<f64>();
        let pnl = fees + funding + price_pnl;
        let mut venues: Vec<String> = legs.iter().map(|l| l.venue.clone()).collect();
        venues.sort();
        venues.dedup();
        self.book.trades.push(json!({
            "trade_id": first.trade_id,
            "coin": self.coin,
            "opened_ms": legs.iter().map(|l| l.opened_ms).min().unwrap_or(ts),
            "closed_ms": ts,
            "reason": reason,
            "fees": fees,
            "funding": funding,
            "price_pnl": price_pnl,
            "pnl": pnl,
            "clears_all_in_cost": pnl > 0.0,
            "venues": venues,
        }));
        let ids: Vec<String> = legs
            .iter()
            .map(|l| format!("{}:{}", l.trade_id, l.venue))
            .collect();
        self.book
            .positions
            .retain(|p| !ids.contains(&format!("{}:{}", p.trade_id, p.venue)));
    }

    fn enforce(&mut self, ts: i64, prices: &BTreeMap<String, f64>) {
        let limit = -single_trade_loss_usd(&self.cfg);
        let groups = self.book.positions.clone();
        if !groups.is_empty() {
            let mut mtm = 0.0;
            let mut missing = false;
            for leg in &groups {
                match Self::px(prices, &leg.venue) {
                    Some(px) => mtm += Self::mtm(leg, px),
                    None => {
                        missing = true;
                        break;
                    }
                }
            }
            if !missing {
                let pnl = mtm
                    + groups.iter().map(|l| l.funding).sum::<f64>()
                    + groups.iter().map(|l| l.fees).sum::<f64>();
                if pnl <= limit {
                    self.close(&groups, prices, ts, "single_trade_loss");
                }
            }
        }
        if let Some(cap) = hold_cap_ms(&self.strategy_name, &self.cfg) {
            let groups = self.book.positions.clone();
            if !groups.is_empty() {
                let opened = groups.iter().map(|l| l.opened_ms).min().unwrap_or(ts);
                if ts - opened >= cap {
                    self.close(&groups, prices, ts, "hard_hold_cap");
                }
            }
        }
        let eq = self.mark(prices);
        self.risk.roll_day(&day_key(ts), eq);
        let triggered = self.risk.observe_equity(eq);
        if self.risk.hard_circuit && !self.book.positions.is_empty() && !triggered.is_empty() {
            let groups = self.book.positions.clone();
            self.close(&groups, prices, ts, "hard_circuit");
        }
    }

    fn apply_funding(&mut self, prev: i64, ts: i64, prices: &BTreeMap<String, f64>) {
        let funding = self.pack.get("funding").cloned().unwrap_or(Value::Null);
        let Some(obj) = funding.as_object() else {
            return;
        };
        let mut cash_delta = 0.0;
        for (venue, events) in obj {
            let Some(rows) = events.as_array() else {
                continue;
            };
            for row in rows {
                let Some(arr) = row.as_array() else {
                    continue;
                };
                if arr.len() < 2 {
                    continue;
                }
                let event_ts = arr[0].as_i64().unwrap_or(0);
                let rate = json_f64(&arr[1]).unwrap_or(0.0);
                if !(prev < event_ts && event_ts <= ts) {
                    continue;
                }
                for leg in &mut self.book.positions {
                    if &leg.venue != venue {
                        continue;
                    }
                    let px = Self::px(prices, venue).unwrap_or(leg.entry_px);
                    let mut amt = leg.size * px * rate;
                    if leg.side == "long" {
                        amt = -amt;
                    }
                    leg.funding += amt;
                    cash_delta += amt;
                }
            }
        }
        self.book.cash += cash_delta;
    }

    fn apply(
        &mut self,
        intents: &[Intent],
        prices: &BTreeMap<String, f64>,
        volumes: &BTreeMap<String, Option<f64>>,
        ts: i64,
        allow_open: bool,
    ) {
        if intents.is_empty() {
            return;
        }
        if intents.iter().any(|i| intent_is_banned(&self.cfg, i)) {
            self.skipped.push(json!({"ts": ts, "reason": "blacklist"}));
            return;
        }
        let existing: Vec<XLeg> = self
            .book
            .positions
            .iter()
            .filter(|p| p.coin == self.coin)
            .cloned()
            .collect();
        let closing = !existing.is_empty()
            && intents.len() >= 2
            && existing.iter().all(|leg| {
                intents
                    .iter()
                    .find(|i| i.venue == leg.venue)
                    .is_some_and(|intent| {
                        (leg.side == "long" && intent.side == "sell")
                            || (leg.side == "short" && intent.side == "buy")
                    })
            });
        if let Some(first) = intents.first().filter(|_| closing) {
            self.close(&existing, prices, ts, &first.reason);
            return;
        }
        if !existing.is_empty() {
            self.skipped
                .push(json!({"ts": ts, "reason": "already_in_position"}));
            return;
        }
        if !allow_open {
            self.skipped
                .push(json!({"ts": ts, "reason": "no_next_bar"}));
            return;
        }
        let (ok_open, why) = self.risk.can_open();
        if !ok_open {
            self.skipped.push(json!({"ts": ts, "reason": why}));
            return;
        }
        let left_i = intents.iter().find(|i| i.venue == self.left);
        let right_i = intents.iter().find(|i| i.venue == self.right);
        let (Some(left_i), Some(right_i)) = (left_i, right_i) else {
            self.skipped.push(json!({"ts": ts, "reason": "not_a_pair"}));
            return;
        };
        let (Some(left_px), Some(right_px)) =
            (Self::px(prices, &self.left), Self::px(prices, &self.right))
        else {
            self.skipped
                .push(json!({"ts": ts, "reason": "missing_price"}));
            return;
        };
        let cap = per_venue_notional(&self.cfg, Some(&self.params())).unwrap_or(0.0);
        let size = left_i.size.min(right_i.size);
        if size * left_px > cap * 1.02 || size * right_px > cap * 1.02 {
            self.skipped
                .push(json!({"ts": ts, "reason": "leverage_cap"}));
            return;
        }
        let lv = volumes.get(&self.left).copied().flatten();
        let rv = volumes.get(&self.right).copied().flatten();
        if lv.is_none_or(|v| v + 1e-9 < cap) || rv.is_none_or(|v| v + 1e-9 < cap) {
            self.skipped.push(
                json!({"ts": ts, "reason": "hour_volume_below_notional", "left": lv, "right": rv}),
            );
            return;
        }
        let mid = (left_px + right_px) / 2.0;
        let all_in = self
            .cost
            .get("all_in_cost_bps")
            .and_then(json_f64)
            .unwrap_or(0.0);
        let fee = size * mid * all_in / 10000.0;
        self.book.cash -= fee;
        let tid = self.book.new_id();
        let reason = left_i.reason.clone();
        self.book.positions.push(XLeg {
            venue: self.left.clone(),
            symbol: left_i.symbol.clone(),
            coin: self.coin.clone(),
            side: if left_i.side == "buy" {
                "long"
            } else {
                "short"
            }
            .into(),
            size,
            entry_px: left_px,
            opened_ms: ts,
            trade_id: tid.clone(),
            fees: -fee,
            funding: 0.0,
        });
        self.book.positions.push(XLeg {
            venue: self.right.clone(),
            symbol: right_i.symbol.clone(),
            coin: self.coin.clone(),
            side: if right_i.side == "buy" {
                "long"
            } else {
                "short"
            }
            .into(),
            size,
            entry_px: right_px,
            opened_ms: ts,
            trade_id: tid,
            fees: 0.0,
            funding: 0.0,
        });
        let _ = reason;
    }

    fn settlements(&self, ts: i64) -> Vec<VenueSettlement> {
        let mut out = Vec::new();
        for venue in [&self.left, &self.right] {
            let events = event_list(self.pack.get("funding").and_then(|f| f.get(venue.as_str())));
            let interval = self
                .pack
                .get("intervals")
                .and_then(|v| v.get(venue.as_str()))
                .and_then(json_f64);
            let source = self
                .pack
                .get("interval_sources")
                .and_then(|v| v.get(venue.as_str()))
                .and_then(|v| v.as_str())
                .unwrap_or("")
                .to_string();
            let (rate, nxt) = project_settlement(&events, ts, interval);
            out.push(VenueSettlement {
                venue: venue.clone(),
                rate,
                next_ms: nxt,
                interval_hours: interval,
                interval_source: source,
            });
        }
        out
    }

    fn observe(
        &mut self,
        ts: i64,
        prices: &BTreeMap<String, f64>,
        settlements: &[VenueSettlement],
    ) {
        let left_px = Self::px(prices, &self.left).unwrap_or(0.0);
        let right_px = Self::px(prices, &self.right).unwrap_or(0.0);
        let mid = (left_px + right_px) / 2.0;
        let spread = if mid == 0.0 {
            0.0
        } else {
            (left_px - right_px) / mid * 10000.0
        };
        self.max_abs_spread = self.max_abs_spread.max(spread.abs());
        let hurdle = self
            .cost
            .get("entry_hurdle_bps")
            .and_then(json_f64)
            .unwrap_or(0.0);
        if spread.abs() + 1e-12 >= hurdle {
            self.hours_ge_hurdle += 1;
        }
        let left = settlements.iter().find(|s| s.venue == self.left);
        let right = settlements.iter().find(|s| s.venue == self.right);
        let hold = (param_f64(&self.params(), "planned_hold_hours")
            .unwrap_or(24.0)
            .min(24.0)
            * HOUR_MS as f64) as i64;
        let edge = edge_from_projected(
            ts,
            hold,
            left.and_then(|s| s.rate),
            left.and_then(|s| s.next_ms),
            left.and_then(|s| s.interval_hours),
            right.and_then(|s| s.rate),
            right.and_then(|s| s.next_ms),
            right.and_then(|s| s.interval_hours),
        );
        if left.is_some_and(|s| s.rate.is_some()) && right.is_some_and(|s| s.rate.is_some()) {
            self.max_known_edge = self.max_known_edge.max(edge.best_bps);
        }
    }

    fn context(
        &self,
        ts: i64,
        prices: &BTreeMap<String, f64>,
        settlements: Vec<VenueSettlement>,
    ) -> StrategyContext {
        let books = vec![
            BookView::candle(
                &self.left,
                self.pack["left_symbol"].as_str().unwrap_or(""),
                &self.coin,
                Self::px(prices, &self.left).unwrap_or(0.0),
                ts,
            ),
            BookView::candle(
                &self.right,
                self.pack["right_symbol"].as_str().unwrap_or(""),
                &self.coin,
                Self::px(prices, &self.right).unwrap_or(0.0),
                ts,
            ),
        ];
        let positions = self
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
                tag: "hedge".into(),
            })
            .collect();
        StrategyContext {
            now_ms: ts,
            equity: self.mark(prices),
            positions,
            books,
            funding: vec![FundingView {
                coin: self.coin.clone(),
                settlements,
                ..FundingView::default()
            }],
            fx: None,
        }
    }

    fn run(&mut self) {
        let bars = self
            .pack
            .get("bars")
            .and_then(|v| v.as_array())
            .cloned()
            .unwrap_or_default();
        let start_ts = bars
            .first()
            .and_then(|b| b.get("ts"))
            .and_then(|v| v.as_i64())
            .unwrap_or(0);
        self.strategy
            .on_start(&StrategyContext::empty(start_ts, self.cfg.capital_usd));
        let mut pending: Vec<Intent> = Vec::new();
        let mut prev = if bars.is_empty() { 0 } else { start_ts - 1 };
        let mut last_ctx = None;
        for bar in &bars {
            let ts = bar.get("ts").and_then(|v| v.as_i64()).unwrap_or(0);
            let mut prices = BTreeMap::new();
            prices.insert(self.left.clone(), json_f64(&bar["left"]).unwrap_or(0.0));
            prices.insert(self.right.clone(), json_f64(&bar["right"]).unwrap_or(0.0));
            let mut volumes = BTreeMap::new();
            volumes.insert(
                self.left.clone(),
                json_f64(bar.get("left_volume_usd").unwrap_or(&Value::Null)),
            );
            volumes.insert(
                self.right.clone(),
                json_f64(bar.get("right_volume_usd").unwrap_or(&Value::Null)),
            );
            if !pending.is_empty() && !self.risk.hard_circuit {
                let opening = self.book.positions.is_empty();
                if opening {
                    self.signals += 1;
                }
                let batch = std::mem::take(&mut pending);
                self.apply(&batch, &prices, &volumes, ts, true);
            }
            self.apply_funding(prev, ts, &prices);
            self.enforce(ts, &prices);
            let settlements = self.settlements(ts);
            self.observe(ts, &prices, &settlements);
            if !self.risk.hard_circuit {
                let ctx = self.context(ts, &prices, settlements);
                last_ctx = Some(ctx.clone());
                pending = self.strategy.on_bar(&ctx);
            }
            self.enforce(ts, &prices);
            self.note(ts, &prices);
            prev = ts;
        }
        if !pending.is_empty() && self.book.positions.is_empty() {
            self.signals += 1;
            self.skipped
                .push(json!({"ts": prev, "reason": "no_next_bar"}));
        }
        if let Some(ctx) = last_ctx {
            if !self.book.positions.is_empty() && !self.risk.hard_circuit {
                let stop = self.strategy.on_stop(&ctx);
                if let Some(last) = bars.last() {
                    let mut prices = BTreeMap::new();
                    prices.insert(self.left.clone(), json_f64(&last["left"]).unwrap_or(0.0));
                    prices.insert(self.right.clone(), json_f64(&last["right"]).unwrap_or(0.0));
                    let ts = last.get("ts").and_then(|v| v.as_i64()).unwrap_or(prev);
                    self.apply(&stop, &prices, &BTreeMap::new(), ts, false);
                    self.note(ts, &prices);
                }
            }
        }
    }
}

fn event_list(v: Option<&Value>) -> Vec<(i64, f64)> {
    let mut rows = Vec::new();
    let Some(arr) = v.and_then(|v| v.as_array()) else {
        return rows;
    };
    for item in arr {
        if let Some(pair) = item.as_array() {
            if pair.len() >= 2 {
                if let (Some(ts), Some(rate)) = (pair[0].as_i64(), json_f64(&pair[1])) {
                    rows.push((ts, rate));
                }
            }
        } else if let Some(obj) = item.as_object() {
            if let (Some(ts), Some(rate)) = (
                obj.get("ts").and_then(|v| v.as_i64()),
                obj.get("rate").and_then(json_f64),
            ) {
                rows.push((ts, rate));
            }
        }
    }
    rows.sort_by_key(|r| r.0);
    rows
}

fn fx_map(root: &Path, name: &str, archive: bool) -> BTreeMap<i64, f64> {
    let path = root.join(format!("fx_{}.json", name.to_lowercase()));
    let mut out = BTreeMap::new();
    let Ok(text) = fs::read_to_string(path) else {
        return out;
    };
    let Ok(doc) = serde_json::from_str::<Value>(&text) else {
        return out;
    };
    if archive && (doc["pair"] != name || doc["coverage_status"] != "COMPLETE") {
        return out;
    }
    if let Some(rows) = doc.get("candles").and_then(|v| v.as_array()) {
        for row in rows {
            if let (Some(ts), Some(close)) = (
                row.get("ts").and_then(|v| v.as_i64()),
                row.get("close").and_then(json_f64),
            ) {
                if close.is_finite() && close > 0. {
                    out.insert(ts, close);
                }
            }
        }
    }
    out
}

fn usd(close: f64, quote: &str, fx: &BTreeMap<&str, BTreeMap<i64, f64>>, ts: i64) -> Option<f64> {
    if quote == "USD" {
        return Some(close);
    }
    let key = match quote {
        "USDT" => "USDTUSD",
        "USDC" => "USDCUSD",
        _ => return None,
    };
    let rate = fx.get(key)?.get(&ts)?;
    Some(close * rate)
}

fn volume_usd(
    quote_volume: Option<f64>,
    quote: &str,
    fx: &BTreeMap<&str, BTreeMap<i64, f64>>,
    ts: i64,
) -> Option<f64> {
    let qv = quote_volume?;
    if quote == "USD" {
        return Some(qv);
    }
    Some(qv * usd(1.0, quote, fx, ts)?)
}

pub fn build_pack(cfg: &Config, coin: &str, left: &str, right: &str) -> Result<Value> {
    build_pack_from(
        cfg,
        coin,
        left,
        right,
        &cfg.repo_root.join("backtest/data/xvenue"),
        false,
    )
}

fn build_pack_from(
    cfg: &Config,
    coin: &str,
    left: &str,
    right: &str,
    root: &Path,
    verify_archive: bool,
) -> Result<Value> {
    anyhow::ensure!(
        !coin.is_empty()
            && coin.bytes().all(|byte| byte.is_ascii_alphanumeric())
            && !crate::universe::is_banned_from_cfg(coin, cfg),
        "invalid or blacklisted coin"
    );
    if is_locked_hl_okx(left, right) {
        bail!("HL+OKX stays on the locked plugins; this host will not reprice that pair");
    }
    let left_spec = get_venue(left)?;
    let right_spec = get_venue(right)?;
    let left_path = root.join(format!("{}_{}.json", coin.to_lowercase(), left));
    let right_path = root.join(format!("{}_{}.json", coin.to_lowercase(), right));
    let left_doc: Value = serde_json::from_str(
        &fs::read_to_string(&left_path)
            .with_context(|| format!("missing {}", left_path.display()))?,
    )?;
    let right_doc: Value = serde_json::from_str(
        &fs::read_to_string(&right_path)
            .with_context(|| format!("missing {}", right_path.display()))?,
    )?;
    if verify_archive {
        for (doc, venue) in [(&left_doc, left), (&right_doc, right)] {
            anyhow::ensure!(
                doc["venue"] == venue && doc["coin"] == coin,
                "archive contract does not match replay"
            );
            anyhow::ensure!(
                matches!(
                    doc["coverage_status"].as_str(),
                    Some("COMPLETE" | "INVALID_DECLARED_GAP")
                ),
                "unknown {venue} archive status"
            );
        }
        for key in ["window_start_ms", "window_end_ms"] {
            anyhow::ensure!(
                left_doc[key].as_i64().is_some() && left_doc[key] == right_doc[key],
                "archive windows differ"
            );
        }
    }
    let usdt = fx_map(root, "USDTUSD", verify_archive);
    let usdc = fx_map(root, "USDCUSD", verify_archive);
    let mut fx: BTreeMap<&str, BTreeMap<i64, f64>> = BTreeMap::new();
    fx.insert("USDTUSD", usdt);
    fx.insert("USDCUSD", usdc);
    let mut left_px = BTreeMap::new();
    let mut right_px = BTreeMap::new();
    for row in left_doc
        .get("candles")
        .and_then(|v| v.as_array())
        .into_iter()
        .flatten()
    {
        if let Some(ts) = row.get("ts").and_then(|v| v.as_i64()) {
            left_px.insert(ts, row.clone());
        }
    }
    for row in right_doc
        .get("candles")
        .and_then(|v| v.as_array())
        .into_iter()
        .flatten()
    {
        if let Some(ts) = row.get("ts").and_then(|v| v.as_i64()) {
            right_px.insert(ts, row.clone());
        }
    }
    let mut bars = Vec::new();
    let mut dropped_fx = 0i64;
    for (&ts, left_row) in &left_px {
        let Some(right_row) = right_px.get(&ts) else {
            continue;
        };
        let (Some(l_close), Some(r_close)) =
            (json_f64(&left_row["close"]), json_f64(&right_row["close"]))
        else {
            continue;
        };
        if !l_close.is_finite() || !r_close.is_finite() || l_close <= 0. || r_close <= 0. {
            continue;
        }
        let l_usd = usd(l_close, left_spec.quote, &fx, ts);
        let r_usd = usd(r_close, right_spec.quote, &fx, ts);
        let (Some(l_usd), Some(r_usd)) = (l_usd, r_usd) else {
            dropped_fx += 1;
            continue;
        };
        bars.push(json!({
            "ts": ts,
            "left": l_usd,
            "right": r_usd,
            "left_volume_usd": volume_usd(left_row.get("quote_volume").and_then(json_f64), left_spec.quote, &fx, ts),
            "right_volume_usd": volume_usd(right_row.get("quote_volume").and_then(json_f64), right_spec.quote, &fx, ts),
        }));
    }
    let left_events = event_list(left_doc.get("funding"));
    let right_events = event_list(right_doc.get("funding"));
    let interval_of =
        |doc: &Value, spec: &crate::venues::spec::VenueSpec, events: &[(i64, f64)]| {
            let published = doc
                .get("published_interval_hours")
                .and_then(json_f64)
                .or(spec.published_interval_hours);
            let times: Vec<i64> = events.iter().map(|(t, _)| *t).collect();
            resolve_interval(published, &times)
        };
    let (l_int, l_src) = interval_of(&left_doc, left_spec, &left_events);
    let (r_int, r_src) = interval_of(&right_doc, right_spec, &right_events);
    let mut gap = bars.is_empty() || left_events.is_empty() || right_events.is_empty();
    if verify_archive {
        let start = left_doc["window_start_ms"]
            .as_i64()
            .context("archive start")?;
        let end = left_doc["window_end_ms"].as_i64().context("archive end")?;
        let span = end.checked_sub(start).context("invalid archive window")?;
        anyhow::ensure!(
            start >= 0
                && span > 0
                && span <= 30 * crate::timeutil::DAY_MS
                && span % crate::timeutil::HOUR_MS == 0,
            "invalid archive window"
        );
        gap |= left_doc["coverage_status"] != "COMPLETE"
            || right_doc["coverage_status"] != "COMPLETE"
            || bars.len() as i64 != span / crate::timeutil::HOUR_MS
            || bars
                .iter()
                .enumerate()
                .any(|(i, b)| b["ts"] != start + i as i64 * crate::timeutil::HOUR_MS);
        for (events, interval) in [(&left_events, l_int), (&right_events, r_int)] {
            let times: Vec<_> = events
                .iter()
                .filter(|e| e.1.is_finite())
                .map(|e| e.0)
                .collect();
            gap |= !crate::funding::covers_window(&times, interval, start, end);
        }
    }
    let mut notes = Vec::new();
    for doc in [&left_doc, &right_doc] {
        if let Some(n) = doc.get("funding_note").and_then(|v| v.as_str()) {
            if !n.is_empty() {
                notes.push(n.to_string());
            }
        }
    }
    let start = bars
        .first()
        .and_then(|b| b.get("ts"))
        .and_then(|v| v.as_i64());
    let end = bars
        .last()
        .and_then(|b| b.get("ts"))
        .and_then(|v| v.as_i64());
    Ok(json!({
        "coin": coin.to_uppercase(),
        "left": left,
        "right": right,
        "left_symbol": left_doc.get("symbol").cloned().unwrap_or(Value::String(coin.into())),
        "right_symbol": right_doc.get("symbol").cloned().unwrap_or(Value::String(coin.into())),
        "bars": bars,
        "funding": { left: left_events.iter().map(|(t, r)| json!([t, r])).collect::<Vec<_>>(), right: right_events.iter().map(|(t, r)| json!([t, r])).collect::<Vec<_>>() },
        "intervals": { left: l_int, right: r_int },
        "interval_sources": { left: l_src, right: r_src },
        "funding_notes": notes,
        "coverage": {
            "status": if gap {"INVALID_DECLARED_GAP"}else if dropped_fx>0 {"PARTIAL"}else{"COMPLETE"},
            "left_candles": left_px.len(),
            "right_candles": right_px.len(),
            "matched_bars": bars.len(),
            "dropped_missing_fx": dropped_fx,
            "start_ms": start,
            "end_ms": end,
            "start_bjt": start.map(bjt_minute),
            "end_bjt": end.map(bjt_minute),
            "left_funding_events": left_events.len(),
            "right_funding_events": right_events.len(),
        },
    }))
}

fn conclusion(report: &Value) -> String {
    let perf = &report["performance"];
    let cost = &report["costs"];
    let cov = &report["coverage"];
    let name = report["strategy"].as_str().unwrap_or("");
    let pair = format!(
        "{}/{} {}",
        report["left"].as_str().unwrap_or(""),
        report["right"].as_str().unwrap_or(""),
        report["coin"].as_str().unwrap_or("")
    );
    let hurdle = cost
        .get("entry_hurdle_bps")
        .and_then(json_f64)
        .unwrap_or(0.0);
    let formula = cost.get("formula").and_then(|v| v.as_str()).unwrap_or("");
    let all_in = cost
        .get("all_in_cost_bps")
        .and_then(json_f64)
        .unwrap_or(0.0);
    let notes = report
        .get("funding_notes")
        .and_then(|v| v.as_array())
        .cloned()
        .unwrap_or_default();
    let max_abs = report["spread"]["max_abs_bps"].as_f64().unwrap_or(0.0);
    let mut head = format!(
        "{pair} {name}. Hurdle {} bps = {formula}. All-in cost charged on a fill is {} bps (taker round trip plus 4 x 1 bp slip). Maker was not used. Matched hourly bars {} from {} to {} Beijing. Max absolute USD close spread {} bps. Hours at or beyond the hurdle: {}. ",
        py_sig4(hurdle),
        py_sig4(all_in),
        cov.get("matched_bars").unwrap_or(&Value::Null),
        cov.get("start_bjt").and_then(|v| v.as_str()).unwrap_or(""),
        cov.get("end_bjt").and_then(|v| v.as_str()).unwrap_or(""),
        py_sig4(max_abs),
        report["spread"]["hours_ge_hurdle"],
    );
    if name == "cross_venue_funding" && !notes.is_empty() {
        let text = notes
            .iter()
            .filter_map(|v| v.as_str())
            .collect::<Vec<_>>()
            .join(" ");
        head.push_str(&format!("Funding history is missing for at least one venue ({text}). No funding fill is claimed. "));
    } else if name == "cross_venue_funding" {
        let edge = report["funding"]["max_known_edge_bps"]
            .as_f64()
            .unwrap_or(0.0);
        let hind = report["funding"]["max_rolling_24h_hindsight_bps"].as_f64();
        head.push_str(&format!(
            "Max next-settlement edge {} bps. Best rolling 24h hindsight sum {} bps is not a fill. ",
            py_sig4(edge),
            hind.map(py_sig4).unwrap_or_else(|| "null".into())
        ));
    }
    let trades = perf["trades"].as_u64().unwrap_or(0);
    let clears = perf["fills_clearing_all_in_cost"].as_u64().unwrap_or(0);
    if trades == 0 {
        return head + "No fill. These public hourly closes do not clear this pair's own all-in cost. This sample does not show a tradeable edge.";
    }
    if clears == 0 {
        let noun = if trades == 1 {
            format!("{trades} next-hour close fill was simulated. ")
        } else {
            format!("{trades} next-hour close fills were simulated. ")
        };
        return format!("{head}{noun}None had positive PnL after the all-in cost. End equity {:.4}, max drawdown {:.4}%. The public data does not support a tradeable edge after costs.", perf["end_equity"].as_f64().unwrap_or(0.0), perf["max_drawdown_pct"].as_f64().unwrap_or(0.0));
    }
    format!(
        "{head}{clears} of {trades} simulated next-hour fills had positive PnL after the all-in cost. End equity {:.4}, PnL {:.4}, max drawdown {:.4}%. Those fills are hourly closes, not books, and this is not a 30% annualized claim.",
        perf["end_equity"].as_f64().unwrap_or(0.0),
        perf["pnl"].as_f64().unwrap_or(0.0),
        perf["max_drawdown_pct"].as_f64().unwrap_or(0.0)
    )
}

fn build_report(cfg: &Config, strategy_name: &str, pack: &Value, host: &CrossHost) -> Value {
    let end_eq = host
        .equity_curve
        .last()
        .map(|(_, e)| *e)
        .unwrap_or(cfg.capital_usd);
    let capital = cfg.capital_usd;
    let pnl = end_eq - capital;
    let trades = &host.book.trades;
    let clears = trades
        .iter()
        .filter(|t| {
            t.get("clears_all_in_cost")
                .and_then(|v| v.as_bool())
                .unwrap_or(false)
        })
        .count();
    let left_events = event_list(pack.get("funding").and_then(|f| f.get(&host.left)));
    let right_events = event_list(pack.get("funding").and_then(|f| f.get(&host.right)));
    let hindsight = if !left_events.is_empty() && !right_events.is_empty() {
        Some(rolling_hindsight_best(
            &left_events,
            &right_events,
            86_400_000,
        ))
    } else {
        None
    };
    let mut report = json!({
        "strategy": strategy_name,
        "coin": host.coin,
        "left": host.left,
        "right": host.right,
        "directional": false,
        "not_live_trading": true,
        "supports_30pct_annualized": false,
        "coverage": pack.get("coverage").cloned().unwrap_or(Value::Null),
        "funding_notes": pack.get("funding_notes").cloned().unwrap_or(json!([])),
        "costs": host.cost,
        "spread": {"max_abs_bps": host.max_abs_spread, "hours_ge_hurdle": host.hours_ge_hurdle},
        "funding": {
            "max_known_edge_bps": host.max_known_edge,
            "max_rolling_24h_hindsight_bps": hindsight,
            "hindsight_is_not_a_fill": true,
            "left_interval_hours": pack.get("intervals").and_then(|v| v.get(&host.left)).cloned().unwrap_or(Value::Null),
            "right_interval_hours": pack.get("intervals").and_then(|v| v.get(&host.right)).cloned().unwrap_or(Value::Null),
            "left_interval_source": pack.get("interval_sources").and_then(|v| v.get(&host.left)).cloned().unwrap_or(Value::Null),
            "right_interval_source": pack.get("interval_sources").and_then(|v| v.get(&host.right)).cloned().unwrap_or(Value::Null),
            "scored": "next already-printed settlement on each venue inside the hold; later slots are not summed",
        },
        "performance": {
            "end_equity": end_eq,
            "pnl": pnl,
            "fees": trades.iter().filter_map(|t| t.get("fees").and_then(json_f64)).sum::<f64>(),
            "funding": trades.iter().filter_map(|t| t.get("funding").and_then(json_f64)).sum::<f64>(),
            "price_pnl": trades.iter().filter_map(|t| t.get("price_pnl").and_then(json_f64)).sum::<f64>(),
            "max_drawdown_pct": host.max_dd * 100.0,
            "trades": trades.len(),
            "signals": host.signals,
            "fills_clearing_all_in_cost": clears,
            "any_fill_clears_all_in_cost": clears > 0,
            "soft_circuit": host.risk.soft_circuit,
            "hard_circuit": host.risk.hard_circuit,
            "hard_reason": host.risk.hard_reason,
            "skipped": host.skipped,
        },
        "shared_risk": {
            "capital_usd": capital,
            "leverage": cfg.leverage,
            "leverage_cap": cfg.leverage_cap,
            "soft_drawdown_pct": cfg.risk.soft_drawdown_pct,
            "hard_drawdown_pct": cfg.risk.hard_drawdown_pct,
            "daily_loss_pct": cfg.risk.daily_loss_pct,
            "single_trade_loss_pct_of_capital": cfg.risk.single_trade_loss_pct_of_capital,
            "isolated": true,
        },
        "trades": trades,
    });
    let text = conclusion(&report);
    report["conclusion"] = Value::String(text);
    report
}

pub fn cfg_for(cfg: &Config, strategy_name: &str, coin: &str, left: &str, right: &str) -> Config {
    let mut out = cfg.clone();
    let params = out.params_mut(strategy_name);
    params.insert("left".into(), Value::String(left.into()));
    params.insert("right".into(), Value::String(right.into()));
    params.insert("coin".into(), Value::String(coin.into()));
    if !params.contains_key("planned_hold_hours") {
        params.insert("planned_hold_hours".into(), json!(24));
    }
    if !params.contains_key("slip_bps_per_leg") {
        params.insert("slip_bps_per_leg".into(), json!(1.0));
    }
    if !params.contains_key("extra_buffer_bps") {
        params.insert("extra_buffer_bps".into(), json!(2.0));
    }
    out
}

pub fn run_cross_backtest(
    cfg: &Config,
    strategy_name: &str,
    coin: Option<&str>,
    left: Option<&str>,
    right: Option<&str>,
    write: bool,
    reports_dir: Option<&Path>,
) -> Result<Value> {
    run_cross_backtest_from_archive(
        cfg,
        strategy_name,
        coin,
        left,
        right,
        write,
        reports_dir,
        None,
    )
}

pub fn run_cross_backtest_from_archive(
    cfg: &Config,
    strategy_name: &str,
    coin: Option<&str>,
    left: Option<&str>,
    right: Option<&str>,
    write: bool,
    reports_dir: Option<&Path>,
    archive_dir: Option<&Path>,
) -> Result<Value> {
    let params = cfg.params(strategy_name);
    let left_owned = left
        .map(|s| s.to_string())
        .or_else(|| param_str(&params, "left"))
        .unwrap_or_else(|| "okx".into())
        .to_lowercase();
    let right_owned = right
        .map(|s| s.to_string())
        .or_else(|| param_str(&params, "right"))
        .unwrap_or_else(|| "bitget".into())
        .to_lowercase();
    let coin_owned = coin
        .map(|s| s.to_string())
        .or_else(|| param_str(&params, "coin"))
        .unwrap_or_else(|| "BTC".into())
        .to_uppercase();
    let tuned = cfg_for(cfg, strategy_name, &coin_owned, &left_owned, &right_owned);
    let pack = if let Some(root) = archive_dir {
        build_pack_from(&tuned, &coin_owned, &left_owned, &right_owned, root, true)?
    } else {
        build_pack(&tuned, &coin_owned, &left_owned, &right_owned)?
    };
    let mut report = if pack["coverage"]["status"] == "INVALID_DECLARED_GAP" {
        let mut gap = crate::sim::gap_report(
            strategy_name,
            &coin_owned,
            "insufficient paired prices, FX or settled funding",
            pack["coverage"].clone(),
        );
        gap["left"] = json!(left_owned);
        gap["right"] = json!(right_owned);
        gap
    } else {
        let mut host = CrossHost::new(&tuned, strategy_name, &pack)?;
        host.run();
        build_report(&tuned, strategy_name, &pack, &host)
    };
    if write {
        let out_dir = reports_dir
            .map(Path::to_path_buf)
            .unwrap_or_else(|| rust_reports_dir(&cfg.repo_root).join("cross_venue"));
        fs::create_dir_all(&out_dir)?;
        let stem = format!(
            "{}_{}_{}_{}",
            report["strategy"].as_str().unwrap_or("x"),
            report["coin"].as_str().unwrap_or("X"),
            report["left"].as_str().unwrap_or("l"),
            report["right"].as_str().unwrap_or("r")
        );
        let md = out_dir.join(format!("{stem}.md"));
        fs::write(
            out_dir.join(format!("{stem}.json")),
            serde_json::to_string_pretty(&report)? + "\n",
        )?;
        fs::write(
            &md,
            format!("{}\n", report["conclusion"].as_str().unwrap_or("")),
        )?;
        report
            .as_object_mut()
            .context("cross-venue report must be an object")?
            .insert("_wrote".into(), Value::String(md.display().to_string()));
    }
    Ok(report)
}

pub fn run_venue_shortlist(cfg: &Config, write: bool, reports_dir: Option<&Path>) -> Result<i32> {
    let mut rows = Vec::new();
    for coin in COINS {
        for (left, right) in PAIRS {
            for name in STRATEGIES {
                match run_cross_backtest(
                    cfg,
                    name,
                    Some(coin),
                    Some(left),
                    Some(right),
                    write,
                    reports_dir,
                ) {
                    Ok(report) if report["status"] == "INVALID_DECLARED_GAP" => {
                        rows.push(json!({"coin":coin,"strategy":name,"left":left,"right":right,"status":report["status"],"skip_reason":report["conclusion"],"pnl":null,"max_known_edge_bps":null,"trades":null}));
                    }
                    Ok(report) => {
                        let perf = &report["performance"];
                        let best =
                            report
                                .get("trades")
                                .and_then(|v| v.as_array())
                                .and_then(|trades| {
                                    trades
                                        .iter()
                                        .filter(|t| {
                                            t.get("clears_all_in_cost")
                                                .and_then(|v| v.as_bool())
                                                .unwrap_or(false)
                                        })
                                        .filter_map(|t| t.get("pnl").and_then(json_f64))
                                        .fold(None, |acc: Option<f64>, v| {
                                            Some(acc.map_or(v, |a| a.max(v)))
                                        })
                                });
                        rows.push(json!({
                            "strategy": name,
                            "coin": coin,
                            "left": left,
                            "right": right,
                            "status": "ran",
                            "hurdle_bps": report["costs"]["entry_hurdle_bps"],
                            "formula": report["costs"]["formula"],
                            "all_in_cost_bps": report["costs"]["all_in_cost_bps"],
                            "bars": report["coverage"]["matched_bars"],
                            "window": format!("{} -> {}", report["coverage"]["start_bjt"].as_str().unwrap_or(""), report["coverage"]["end_bjt"].as_str().unwrap_or("")),
                            "max_abs_spread_bps": report["spread"]["max_abs_bps"],
                            "hours_ge_hurdle": report["spread"]["hours_ge_hurdle"],
                            "max_known_edge_bps": report["funding"]["max_known_edge_bps"],
                            "hindsight_24h_bps": report["funding"]["max_rolling_24h_hindsight_bps"],
                            "trades": perf["trades"],
                            "end_equity": perf["end_equity"],
                            "pnl": perf["pnl"],
                            "max_drawdown_pct": perf["max_drawdown_pct"],
                            "clears": perf["fills_clearing_all_in_cost"],
                            "best_clear_pnl": best,
                            "soft": perf["soft_circuit"],
                            "hard": perf["hard_circuit"],
                            "conclusion": report["conclusion"],
                        }));
                        println!(
                            "{name} {coin} {left} {right} trades {} clears {} pnl {}",
                            perf["trades"], perf["fills_clearing_all_in_cost"], perf["pnl"]
                        );
                    }
                    Err(err) => {
                        let status = if err.to_string().contains("missing") {
                            "missing_cache"
                        } else {
                            "error"
                        };
                        rows.push(json!({"strategy": name, "coin": coin, "left": left, "right": right, "status": status, "conclusion": err.to_string()}));
                        println!("{status} {coin} {left} {right} {err}");
                    }
                }
            }
        }
    }
    let summary = json!({
        "not_live_trading": true,
        "supports_30pct_annualized": false,
        "skipped_venues": skipped_venues().into_iter().map(|(v, r)| json!({"venue": v, "reason": r})).collect::<Vec<_>>(),
        "locked_hl_okx_not_rerun": true,
        "rows": rows,
    });
    if write {
        let out_dir = reports_dir
            .map(Path::to_path_buf)
            .unwrap_or_else(|| rust_reports_dir(&cfg.repo_root));
        fs::create_dir_all(&out_dir)?;
        let path = out_dir.join("CROSS_VENUE_PAIRS.md");
        fs::write(
            out_dir.join("CROSS_VENUE_PAIRS.json"),
            serde_json::to_string_pretty(&summary)? + "\n",
        )?;
        fs::write(&path, summary_md(&summary))?;
        println!("wrote {}", path.display());
    }
    Ok(0)
}

fn summary_md(summary: &Value) -> String {
    let mut lines = vec![
        "# Cross-venue public backtests".into(),
        String::new(),
        "Same-underlying hedges only. Each pair uses its own taker round trip, plus 1 bp of slip on each of the four legs, plus a 2 bp extra buffer because the print is not a book. Maker fees are not used. The HL+OKX 32/40 basis gates and the 27 bp funding hurdle are not applied here and were not rewritten.".into(),
        String::new(),
        "A fill is the next hour's USD close after the signal. Funding entry counts only the next already-printed settlement on each venue inside 24 hours. A missing rate is unknown, not zero. Maker rates are recorded and not used as if the fill were maker.".into(),
        String::new(),
        "Shared risk is unchanged: 10,000 USD, 2x leverage, 3x hard cap, isolated wallets, circuits 5% / 8% / 4%, single-trade mark-to-market 0.8%. No API keys and no live orders.".into(),
        String::new(),
        "## Skipped".into(),
        String::new(),
    ];
    if let Some(rows) = summary.get("skipped_venues").and_then(|v| v.as_array()) {
        for row in rows {
            lines.push(format!(
                "- **{}**: {}",
                row["venue"].as_str().unwrap_or(""),
                row["reason"].as_str().unwrap_or("")
            ));
        }
    }
    lines.push(String::new());
    lines.push("Bybit funding is not scored when the archive is missing. A remembered fee is not invented for a venue whose schedule was not read. Binance is not added.".into());
    lines.push(String::new());
    lines.push("## Pairs".into());
    lines.push(String::new());
    lines.push("| strategy | coin | pair | hurdle bps | bars | trades | clears all-in | end equity | pnl | max dd % | max abs spread | max next edge |".into());
    lines.push("| --- | --- | --- | --- | --- | --- | --- | --- | --- | --- | --- | --- |".into());
    if let Some(rows) = summary.get("rows").and_then(|v| v.as_array()) {
        for row in rows {
            if row.get("status").and_then(|v| v.as_str()) != Some("ran") {
                lines.push(format!(
                    "| {} | {} | {}/{} |  |  |  |  |  |  |  |  | {} |",
                    row["strategy"].as_str().unwrap_or(""),
                    row["coin"].as_str().unwrap_or(""),
                    row["left"].as_str().unwrap_or(""),
                    row["right"].as_str().unwrap_or(""),
                    row["status"].as_str().unwrap_or("")
                ));
                continue;
            }
            lines.push(format!(
                "| {} | {} | {}/{} | {:.2} | {} | {} | {} | {:.4} | {:.4} | {:.4} | {:.2} | {:.2} |",
                row["strategy"].as_str().unwrap_or(""),
                row["coin"].as_str().unwrap_or(""),
                row["left"].as_str().unwrap_or(""),
                row["right"].as_str().unwrap_or(""),
                row["hurdle_bps"].as_f64().unwrap_or(0.0),
                row["bars"],
                row["trades"],
                row["clears"],
                row["end_equity"].as_f64().unwrap_or(0.0),
                row["pnl"].as_f64().unwrap_or(0.0),
                row["max_drawdown_pct"].as_f64().unwrap_or(0.0),
                row["max_abs_spread_bps"].as_f64().unwrap_or(0.0),
                row["max_known_edge_bps"].as_f64().unwrap_or(0.0),
            ));
        }
    }
    lines.push(String::new());
    lines.push("Locked caches `btc_30d.json`, `btc_30d_refresh.json`, and the existing `*_30d.json` / `*_90d.json` / `*_180d.json` files were not rewritten. Locked HL+OKX reports were not rewritten.".into());
    lines.push(String::new());
    lines.join("\n")
}

pub fn ordered_pair_or_sorted(left: &str, right: &str) -> (String, String) {
    if is_locked_hl_okx(left, right) {
        return ("okx".into(), "hl".into());
    }
    if let Some((a, b)) = PAIRS.iter().find(|(a, b)| {
        let set = [*a, *b];
        set.contains(&left) && set.contains(&right)
    }) {
        return ((*a).into(), (*b).into());
    }
    let mut pair = [left.to_string(), right.to_string()];
    pair.sort();
    (pair[0].clone(), pair[1].clone())
}

pub fn xvenue_dir(cfg: &Config) -> PathBuf {
    cfg.repo_root.join("backtest/data/xvenue")
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::timeutil::HOUR_MS;

    fn archive(root: &Path, venue: &str, prices: [f64; 4], interval: i64) -> Result<()> {
        let start = 8 * HOUR_MS;
        let candles:Vec<_>=prices.into_iter().enumerate().map(|(i,close)|json!({"ts":start+i as i64*HOUR_MS,"close":close,"quote_volume":100000.})).collect();
        let funding: Vec<_> = (0..4)
            .step_by(interval as usize)
            .map(|i| json!({"ts":start+i*HOUR_MS,"rate":0.}))
            .collect();
        let doc = json!({"venue":venue,"coin":"BTC","symbol":"BTC-USD","coverage_status":"COMPLETE","window_start_ms":start,"window_end_ms":start+4*HOUR_MS,
            "published_interval_hours":interval,"candles":candles,"funding":funding});
        fs::write(
            root.join(format!("btc_{venue}.json")),
            serde_json::to_vec(&doc)?,
        )?;
        Ok(())
    }

    fn run(cfg: &Config, root: &Path, left: &str, right: &str) -> Result<Value> {
        run_cross_backtest_from_archive(
            cfg,
            "cross_venue_basis",
            Some("BTC"),
            Some(left),
            Some(right),
            false,
            None,
            Some(root),
        )
    }

    #[test]
    fn archive_without_fx_is_unscored_and_locked_pair_is_refused() -> Result<()> {
        let cfg = crate::config::load_config(None)?;
        let root = crate::download::report_directory(&std::env::temp_dir())?;
        archive(&root, "okx", [99.5; 4], 8)?;
        archive(&root, "kraken", [100.; 4], 1)?;
        let report = run(&cfg, &root, "okx", "kraken")?;
        assert_eq!(report["status"], "INVALID_DECLARED_GAP");
        assert_eq!(report["coverage"]["dropped_missing_fx"], 4);
        assert!(report["performance"]["pnl"].is_null());
        for (left, right) in [("hl", "okx"), ("okx", "hl")] {
            assert!(run(&cfg, &root, left, right)
                .unwrap_err()
                .to_string()
                .contains("locked plugins"));
        }
        fs::remove_dir_all(root)?;
        Ok(())
    }

    #[test]
    fn archive_round_trip_uses_next_close_and_charges_pair_cost() -> Result<()> {
        let cfg = crate::config::load_config(None)?;
        let root = crate::download::report_directory(&std::env::temp_dir())?;
        archive(&root, "dydx", [100.; 4], 1)?;
        for entry in [99.8, 99.5] {
            archive(&root, "kraken", [entry, entry, 100., 100.], 1)?;
            let out = run(&cfg, &root, "kraken", "dydx")?;
            assert_eq!(out["costs"]["entry_hurdle_bps"], 26.);
            assert_eq!(out["costs"]["all_in_cost_bps"], 24.);
            if entry == 99.8 {
                assert_eq!(out["performance"]["trades"], 0);
                continue;
            }
            assert_eq!(out["performance"]["trades"], 1);
            let t = &out["trades"][0];
            assert_eq!(t["opened_ms"], 9 * HOUR_MS);
            assert_eq!(t["closed_ms"], 11 * HOUR_MS);
            assert_eq!(t["reason"], "cross_venue_basis:converged");
            let qty = cfg.capital_usd / 2. * cfg.leverage / 100.;
            let gross = qty * (100. - entry);
            let fee = qty * ((100. + entry) / 2.) * 24. / 10_000.;
            assert!((t["price_pnl"].as_f64().unwrap() - gross).abs() < 1e-9);
            assert!((t["fees"].as_f64().unwrap() + fee).abs() < 1e-9);
            assert!((out["performance"]["pnl"].as_f64().unwrap() - (gross - fee)).abs() < 1e-9);
        }
        fs::remove_dir_all(root)?;
        Ok(())
    }
}
