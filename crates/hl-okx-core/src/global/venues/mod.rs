//! Independent HTTP adapters for public market data.

pub(super) mod fx;
pub mod util;

use super::{canonical_asset, GlobalVenueId, MarketQuote, VenueSnapshot};
use crate::{http::PublicClient, types::Book, Config};
use anyhow::{ensure, Result};
use chrono::Utc;
use std::time::Duration;

const TIMEOUT: Duration = Duration::from_secs(15);

/// Public discovery and depth for one venue or builder.
pub trait GlobalVenueAdapter: Send + Sync {
    fn id(&self) -> GlobalVenueId;
    fn venue_name(&self) -> String {
        self.id().as_str().into()
    }
    fn fetch_snapshot(&self, cfg: &Config, client: &PublicClient) -> Result<VenueSnapshot>;
    fn fetch_l2_book(
        &self,
        client: &PublicClient,
        quote: &MarketQuote,
        depth: usize,
    ) -> Result<Book>;
}

macro_rules! adapters {
    ($($module:ident => [$($id:ident($name:literal, $dex:ident) => $adapter:expr),+ $(,)?]),+ $(,)?) => {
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
            ondo => [OndoPerp("ondo_perp", _dex) => ondo::OndoPerpAdapter, OndoSpot("ondo_spot", _dex) => ondo::OndoSpotAdapter],
            hip3 => [HlHip3("hl_hip3", dex) => hip3::HlHip3Adapter::new(dex)],
            lighter => [Lighter("lighter", _dex) => lighter::LighterAdapter],
            paradex => [Paradex("paradex", _dex) => paradex::ParadexAdapter],
            aster => [Aster("aster", _dex) => aster::AsterAdapter],
            ostium => [Ostium("ostium", _dex) => ostium::OstiumAdapter],
            hl => [HlPerp("hl_perp", _dex) => hl::HlPerpAdapter],
            okx => [OkxPerp("okx_perp", _dex) => okx::OkxPerpAdapter::default()],
            bybit => [BybitPerp("bybit_perp", _dex) => bybit::BybitPerpAdapter],
            bitget => [BitgetPerp("bitget_perp", _dex) => bitget::BitgetPerpAdapter],
            gate => [GatePerp("gate_perp", _dex) => gate::GatePerpAdapter::default()],
            dydx => [DydxPerp("dydx_perp", _dex) => dydx::DydxPerpAdapter],
            backpack => [BackpackPerp("backpack_perp", _dex) => backpack::BackpackPerpAdapter],
            kraken => [KrakenPerp("kraken_perp", _dex) => kraken::KrakenPerpAdapter],
            deribit => [DeribitPerp("deribit_perp", _dex) => deribit::DeribitPerpAdapter],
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
