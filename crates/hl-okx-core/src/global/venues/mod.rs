//! Independent HTTP adapters for public market data.

pub(super) mod fx;
pub mod util;

use super::{canonical_asset, GlobalVenueId, MarketQuote, VenueSnapshot};
use crate::{http::PublicClient, types::Book, Config};
use anyhow::{ensure, Result};
use chrono::Utc;
use std::time::Duration;

const TIMEOUT: Duration = Duration::from_secs(15);

/// Signed live funding rate and its settlement interval.
#[derive(Debug, Clone, Copy)]
pub struct LiveFundingQuote {
    pub funding_rate_period: f64,
    pub funding_interval_hours: f64,
    pub mark_price: Option<f64>,
    pub index_price: Option<f64>,
}

/// Public discovery and depth for one venue or builder.
pub trait GlobalVenueAdapter: Send + Sync {
    fn id(&self) -> GlobalVenueId;
    fn venue_name(&self) -> String {
        self.id().as_str().into()
    }
    fn instrument_kind(&self) -> super::InstrumentKind {
        self.id().instrument_kind()
    }
    fn supports_live_l2(&self) -> bool {
        self.instrument_kind() != super::InstrumentKind::Oracle
    }
    fn fetch_snapshot(&self, cfg: &Config, client: &PublicClient) -> Result<VenueSnapshot>;
    fn fetch_live_funding(
        &self,
        _client: &PublicClient,
        _venue_symbol: &str,
    ) -> Result<Option<LiveFundingQuote>> {
        Ok(None)
    }
    fn fetch_l2_book(
        &self,
        client: &PublicClient,
        quote: &MarketQuote,
        depth: usize,
    ) -> Result<Book>;
}

macro_rules! adapters {
    ($($module:ident => [$($id:ident($name:literal, $dex:ident, $fee:literal) => $adapter:expr),+ $(,)?]),+ $(,)?) => {
        $(pub mod $module;)+

        /// Stable default venue order.
        pub const VENUES: [GlobalVenueId; <[()]>::len(&[$($(adapters!(@unit $id)),+),+])] =
            [$($(GlobalVenueId::$id),+),+];

        /// Select the public adapter for a registered venue.
        pub fn build_adapter(id: GlobalVenueId, hip3_dex: &str) -> Box<dyn GlobalVenueAdapter> {
            match id {
                $($(GlobalVenueId::$id => {
                    let $dex = hip3_dex;
                    Box::new($adapter)
                }),+),+
            }
        }
    };
    (@unit $id:ident) => { () };
}

// Expand the same registry into pure domain IDs and HTTP adapter constructors.
macro_rules! venue_registry {
    ($expand:ident) => {
        $expand! {
            binance_spot => [BinanceSpot("binance_spot", _dex, 10.0) => binance_spot::BinanceSpotAdapter],
            bybit_spot => [BybitSpot("bybit_spot", _dex, 10.0) => bybit_spot::BybitSpotAdapter],
            bitget_spot => [BitgetSpot("bitget_spot", _dex, 10.0) => bitget_spot::BitgetSpotAdapter],
            kucoin_spot => [KucoinSpot("kucoin_spot", _dex, 10.0) => kucoin_spot::KucoinSpotAdapter],
            bingx_spot => [BingxSpot("bingx_spot", _dex, 10.0) => bingx_spot::BingxSpotAdapter],
            woo_perp => [WooPerp("woo_perp", _dex, 6.0) => woo_perp::WooPerpAdapter],
            poloniex_spot => [PoloniexSpot("poloniex_spot", _dex, 20.0) => poloniex_spot::PoloniexSpotAdapter],
            xt_spot => [XtSpot("xt_spot", _dex, 20.0) => xt_spot::XtSpotAdapter],
            cryptocom_spot => [CryptocomSpot("cryptocom_spot", _dex, 50.0) => cryptocom_spot::CryptocomSpotAdapter],
            cryptocom_perp => [CryptocomPerp("cryptocom_perp", _dex, 5.0) => cryptocom_perp::CryptocomPerpAdapter],
            htx_spot => [HtxSpot("htx_spot", _dex, 20.0) => htx_spot::HtxSpotAdapter],
            htx_perp => [HtxPerp("htx_perp", _dex, 5.0) => htx_perp::HtxPerpAdapter],
            mexc_spot => [MexcSpot("mexc_spot", _dex, 5.0) => mexc_spot::MexcSpotAdapter],
            bitfinex_spot => [BitfinexSpot("bitfinex_spot", _dex, 20.0) => bitfinex_spot::BitfinexSpotAdapter],
            coinbase_spot => [CoinbaseSpot("coinbase_spot", _dex, 20.0) => coinbase_spot::CoinbaseSpotAdapter],
            kraken_spot => [KrakenSpot("kraken_spot", _dex, 25.0) => kraken_spot::KrakenSpotAdapter],
            gate_spot => [GateSpot("gate_spot", _dex, 10.0) => gate_spot::GateSpotAdapter],
            okx_spot => [OkxSpot("okx_spot", _dex, 10.0) => okx_spot::OkxSpotAdapter],
            ondo => [OndoPerp("ondo_perp", _dex, 5.0) => ondo::OndoPerpAdapter, OndoSpot("ondo_spot", _dex, 6.0) => ondo::OndoSpotAdapter],
            hip3 => [HlHip3("hl_hip3", dex, 4.5) => hip3::HlHip3Adapter::new(dex)],
            lighter => [Lighter("lighter", _dex, 0.0) => lighter::LighterAdapter],
            paradex => [Paradex("paradex", _dex, 0.0) => paradex::ParadexAdapter],
            aster => [Aster("aster", _dex, 4.0) => aster::AsterAdapter],
            ostium => [Ostium("ostium", _dex, 4.0) => ostium::OstiumAdapter],
            hl => [HlPerp("hl_perp", _dex, 4.5) => hl::HlPerpAdapter],
            okx => [OkxPerp("okx_perp", _dex, 5.0) => okx::OkxPerpAdapter::default()],
            bybit => [BybitPerp("bybit_perp", _dex, 5.5) => bybit::BybitPerpAdapter],
            bitget => [BitgetPerp("bitget_perp", _dex, 6.0) => bitget::BitgetPerpAdapter],
            gate => [GatePerp("gate_perp", _dex, 7.5) => gate::GatePerpAdapter::default()],
            dydx => [DydxPerp("dydx_perp", _dex, 5.0) => dydx::DydxPerpAdapter],
            backpack => [BackpackPerp("backpack_perp", _dex, 5.0) => backpack::BackpackPerpAdapter],
            kraken => [KrakenPerp("kraken_perp", _dex, 5.0) => kraken::KrakenPerpAdapter],
            binance => [BinancePerp("binance_perp", _dex, 5.0) => binance::BinancePerpAdapter],
            kucoin => [KucoinPerp("kucoin_perp", _dex, 6.0) => kucoin::KucoinPerpAdapter::default()],
            mexc => [MexcPerp("mexc_perp", _dex, 4.0) => mexc::MexcPerpAdapter::default()],
            bingx => [BingxPerp("bingx_perp", _dex, 5.0) => bingx::BingxPerpAdapter],
            extended => [ExtendedPerp("extended_perp", _dex, 2.5) => extended::ExtendedPerpAdapter],
            whitebit => [WhitebitPerp("whitebit_perp", _dex, 5.5) => whitebit::WhitebitPerpAdapter],
            weex => [WeexPerp("weex_perp", _dex, 8.0) => weex::WeexPerpAdapter],
            bitfinex => [BitfinexPerp("bitfinex_perp", _dex, 0.0) => bitfinex::BitfinexPerpAdapter],
            deribit => [DeribitPerp("deribit_perp", _dex, 3.5) => deribit::DeribitPerpAdapter],
        }
    };
}
pub(super) use venue_registry;

venue_registry!(adapters);

fn fetch_depth(
    adapter: &dyn GlobalVenueAdapter,
    quote: &MarketQuote,
    depth: usize,
    symbol_safe: bool,
    fetch: impl FnOnce() -> Result<Book>,
) -> Result<Book> {
    ensure!(depth > 0, "depth must be positive");
    ensure!(quote.has_l2_book, "venue has no public L2 book");
    ensure!(
        quote.venue_id == adapter.id()
            && quote.venue == adapter.venue_name()
            && symbol_safe
            && canonical_asset(&quote.raw_symbol, &quote.venue).as_deref()
                == Some(&quote.canonical_asset),
        "invalid or blacklisted book symbol"
    );
    let requested_at = Utc::now().timestamp_millis();
    let mut book = fetch()?;
    book.request_sent_ms = Some(requested_at);
    book.bids.truncate(depth);
    book.asks.truncate(depth);
    Ok(book)
}
