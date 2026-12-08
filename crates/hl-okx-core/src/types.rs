//! The only strategy contract in this program.
//!
//! An [`Intent`] is not an order. The host risk wrapper decides whether a
//! simulated fill happens. Strategies cannot submit live orders.

use serde_json::{Map, Value};

#[derive(Clone, Debug)]
pub struct Intent {
    pub venue: String,
    pub symbol: String,
    pub side: String,
    pub size: f64,
    pub kind: String,
    pub reason: String,
}

impl Intent {
    pub fn market(
        venue: impl Into<String>,
        symbol: impl Into<String>,
        side: impl Into<String>,
        size: f64,
        reason: impl Into<String>,
    ) -> Self {
        Self {
            venue: venue.into(),
            symbol: symbol.into(),
            side: side.into(),
            size,
            kind: "market".into(),
            reason: reason.into(),
        }
    }
}

#[derive(Clone, Debug, serde::Serialize, serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Level {
    pub px: f64,
    pub sz_base: f64,
}

#[derive(Clone, Debug, serde::Serialize, serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Book {
    pub bids: Vec<Level>,
    pub asks: Vec<Level>,
    pub ts_ms: Option<i64>,
    pub request_sent_ms: Option<i64>,
}

impl Book {
    pub fn bid(&self) -> Option<f64> {
        self.bids.first().map(|l| l.px)
    }
    pub fn ask(&self) -> Option<f64> {
        self.asks.first().map(|l| l.px)
    }
}

#[derive(Clone, Debug)]
pub struct BookView {
    pub venue: String,
    pub symbol: String,
    pub coin: String,
    pub bid: Option<f64>,
    pub ask: Option<f64>,
    pub bid_size: Option<f64>,
    pub ask_size: Option<f64>,
    pub mark: Option<f64>,
    pub index: Option<f64>,
    pub ts_ms: Option<i64>,
    pub request_sent_ms: Option<i64>,
    /// False when bid/ask are a candle close stand-in, not an executable book.
    pub executable: bool,
    pub bids: Vec<(f64, f64)>,
    pub asks: Vec<(f64, f64)>,
}

impl BookView {
    pub fn candle(venue: &str, symbol: &str, coin: &str, px: f64, ts_ms: i64) -> Self {
        Self {
            venue: venue.into(),
            symbol: symbol.into(),
            coin: coin.into(),
            bid: Some(px),
            ask: Some(px),
            bid_size: None,
            ask_size: None,
            mark: None,
            index: None,
            ts_ms: Some(ts_ms),
            request_sent_ms: None,
            executable: false,
            bids: Vec::new(),
            asks: Vec::new(),
        }
    }
}

/// One venue's next already-printed settlement. Not a stack of future periods.
#[derive(Clone, Debug)]
pub struct VenueSettlement {
    pub venue: String,
    pub rate: Option<f64>,
    pub next_ms: Option<i64>,
    pub interval_hours: Option<f64>,
    pub interval_source: String,
}

#[derive(Clone, Debug, Default)]
pub struct FundingView {
    pub coin: String,
    pub okx_rate: Option<f64>,
    pub okx_interval_hours: Option<f64>,
    pub okx_funding_time_ms: Option<i64>,
    pub okx_interval_source: String,
    pub hl_hourly: Option<f64>,
    pub hl_funding_time_ms: Option<i64>,
    pub settlements: Vec<VenueSettlement>,
}

#[derive(Clone, Debug)]
pub struct PositionView {
    pub venue: String,
    pub symbol: String,
    pub coin: String,
    pub side: String,
    pub size: f64,
    pub entry_px: Option<f64>,
    pub opened_ms: Option<i64>,
    pub tag: String,
}

#[derive(Clone, Debug)]
pub struct StrategyContext {
    pub now_ms: i64,
    pub equity: f64,
    pub positions: Vec<PositionView>,
    pub books: Vec<BookView>,
    pub funding: Vec<FundingView>,
    pub fx: Option<f64>,
}

impl StrategyContext {
    pub fn empty(now_ms: i64, equity: f64) -> Self {
        Self {
            now_ms,
            equity,
            positions: Vec::new(),
            books: Vec::new(),
            funding: Vec::new(),
            fx: None,
        }
    }
}

#[derive(Clone, Debug)]
pub struct Decision {
    pub action: String,
    pub reason: String,
    pub details: Map<String, Value>,
}

impl Decision {
    pub fn new(action: &str, reason: &str, details: Map<String, Value>) -> Self {
        Self {
            action: action.into(),
            reason: reason.into(),
            details,
        }
    }

    pub fn detail_f64(&self, key: &str) -> Option<f64> {
        self.details.get(key).and_then(|v| match v {
            Value::Number(n) => n.as_f64(),
            Value::Null => None,
            _ => None,
        })
    }
}

pub fn book_for<'a>(ctx: &'a StrategyContext, venue: &str, coin: &str) -> Option<&'a BookView> {
    ctx.books
        .iter()
        .find(|b| b.venue == venue && b.coin == coin)
}

pub fn funding_for<'a>(ctx: &'a StrategyContext, coin: &str) -> Option<&'a FundingView> {
    ctx.funding.iter().find(|f| f.coin == coin)
}

pub fn hedge_position(ctx: &StrategyContext, coin: &str) -> Option<(String, f64, Option<i64>)> {
    let okx = ctx
        .positions
        .iter()
        .find(|p| p.coin == coin && p.venue == "okx")?;
    let hl = ctx
        .positions
        .iter()
        .find(|p| p.coin == coin && p.venue == "hl")?;
    let opened = okx.opened_ms.or(hl.opened_ms);
    let size = okx.size.min(hl.size);
    if okx.side == "long" && hl.side == "short" {
        Some(("losh".into(), size, opened))
    } else if okx.side == "short" && hl.side == "long" {
        Some(("lhso".into(), size, opened))
    } else {
        None
    }
}

pub fn single_position<'a>(
    ctx: &'a StrategyContext,
    venue: &str,
    coin: &str,
) -> Option<&'a PositionView> {
    ctx.positions
        .iter()
        .find(|p| p.venue == venue && p.coin == coin && p.size > 0.0)
}

pub fn coins_in(ctx: &StrategyContext) -> Vec<String> {
    let mut seen = Vec::new();
    for coin in ctx
        .funding
        .iter()
        .map(|r| r.coin.as_str())
        .chain(ctx.books.iter().map(|r| r.coin.as_str()))
        .chain(ctx.positions.iter().map(|r| r.coin.as_str()))
    {
        if !seen.iter().any(|c: &String| c == coin) {
            seen.push(coin.to_string());
        }
    }
    seen
}

pub fn pair_position(
    ctx: &StrategyContext,
    left: &str,
    right: &str,
    coin: &str,
) -> Option<(String, f64, Option<i64>)> {
    let mut longs: Vec<&PositionView> = Vec::new();
    let mut shorts: Vec<&PositionView> = Vec::new();
    let mut opened = None;
    let mut size = None;
    for pos in &ctx.positions {
        if pos.coin != coin || pos.size <= 0.0 || (pos.venue != left && pos.venue != right) {
            continue;
        }
        if pos.side == "long" {
            longs.push(pos);
        } else if pos.side == "short" {
            shorts.push(pos);
        }
        if let Some(ms) = pos.opened_ms {
            opened = Some(opened.map_or(ms, |o: i64| o.min(ms)));
        }
        size = Some(size.map_or(pos.size, |s: f64| s.min(pos.size)));
    }
    let long_venues: Vec<&str> = longs.iter().map(|p| p.venue.as_str()).collect();
    let short_venues: Vec<&str> = shorts.iter().map(|p| p.venue.as_str()).collect();
    let size = size.unwrap_or(0.0);
    if long_venues.contains(&left) && short_venues.contains(&right) {
        Some(("long_left".into(), size, opened))
    } else if short_venues.contains(&left) && long_venues.contains(&right) {
        Some(("short_left".into(), size, opened))
    } else {
        None
    }
}
