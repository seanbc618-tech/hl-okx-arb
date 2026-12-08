//! Public venue facts used to cost a hedge. Maker rates are recorded and not used.

pub const FEE_AS_OF: &str = "2026-11-28";

#[derive(Clone, Debug)]
pub struct VenueSpec {
    pub name: &'static str,
    pub quote: &'static str,
    pub taker_bps: f64,
    pub maker_bps: Option<f64>,
    pub fee_source: &'static str,
    pub fee_as_of: &'static str,
    pub published_interval_hours: Option<f64>,
    pub interval_note: &'static str,
    pub history_note: &'static str,
    pub orderable_note: &'static str,
}

pub const OKX: VenueSpec = VenueSpec {
    name: "okx",
    quote: "USDT",
    taker_bps: 5.0,
    maker_bps: Some(2.0),
    fee_source: "OKX Regular user perp taker 0.0500% (5.0 bps), maker 0.0200%. research/okx_fee_table_futures_clazz4.json normal[0].takerFee=0.0005, and STRATEGY.md section 2 re-checked 2026-11-28 02:38:46 Asia/Shanghai. Maker is not used.",
    fee_as_of: FEE_AS_OF,
    published_interval_hours: None,
    interval_note: "OKX BTC/ETH swap interval is read from the fundingTime gaps (1/2/4/8h). It is not assumed to be 8h.",
    history_note: "OKX public /api/v5/market/history-candles and /api/v5/public/funding-rate-history.",
    orderable_note: "USDT swap instruments are listed on the public instruments endpoint. No order was sent.",
};

pub const HL: VenueSpec = VenueSpec {
    name: "hl",
    quote: "USDC",
    taker_bps: 4.5,
    maker_bps: Some(1.5),
    fee_source: "Hyperliquid docs Fees, tier 0 taker 0.045% and maker 0.015%, https://hyperliquid.gitbook.io/hyperliquid-docs/trading/fees read 2026-11-28. Same 4.5 bps taker as the locked HL+OKX note. Maker is not used. Growth-mode and staking discounts are not used.",
    fee_as_of: FEE_AS_OF,
    published_interval_hours: Some(1.0),
    interval_note: "HL perps settle every hour. The hourly rate is not multiplied by 8.",
    history_note: "Hyperliquid public info candleSnapshot and fundingHistory.",
    orderable_note: "BTC and ETH perps are on the public meta. No order was sent.",
};

pub const BITGET: VenueSpec = VenueSpec {
    name: "bitget",
    quote: "USDT",
    taker_bps: 6.0,
    maker_bps: Some(2.0),
    fee_source: "Bitget public mix contract takerFeeRate 0.0006 and makerFeeRate 0.0002 on GET /api/v2/mix/market/contracts?productType=USDT-FUTURES, fetched 2026-11-28. Maker is not used.",
    fee_as_of: FEE_AS_OF,
    published_interval_hours: Some(8.0),
    interval_note: "Contract fundInterval is 8 hours. History gaps must agree or funding is not scored.",
    history_note: "Bitget public history-candles and history-fund-rate.",
    orderable_note: "symbolStatus normal on the public contract payload. No order was sent.",
};

pub const GATE: VenueSpec = VenueSpec {
    name: "gate",
    quote: "USDT",
    taker_bps: 7.5,
    maker_bps: Some(-1.0),
    fee_source: "Gate USDT futures contract taker_fee_rate 0.00075 and maker_fee_rate -0.0001 on GET /api/v4/futures/usdt/contracts/{contract}, fetched 2026-11-28. The maker rebate is not used to lower the hurdle.",
    fee_as_of: FEE_AS_OF,
    published_interval_hours: Some(8.0),
    interval_note: "Contract funding_interval is 28800 seconds (8h). History gaps must agree or funding is not scored.",
    history_note: "Gate public futures candlesticks and funding_rate.",
    orderable_note: "Contract in_delisting is false. No order was sent.",
};

pub const KRAKEN: VenueSpec = VenueSpec {
    name: "kraken",
    quote: "USD",
    taker_bps: 5.0,
    maker_bps: Some(2.0),
    fee_source: "Kraken Pro fees page https://www.kraken.com/pro/fees read 2026-11-28: Tier 1 futures ($0+ volume) maker 0.02%, taker 0.05%. This is the published base tier, not a higher-volume discount. The separate Consumer Linear Fees API row at 0.25 was not used because the crypto-perp page states Tier 1 taker 0.05%. Maker is not used.",
    fee_as_of: FEE_AS_OF,
    published_interval_hours: Some(1.0),
    interval_note: "Kraken historical-funding-rates for PF_XBTUSD are one hour apart. The relativeFundingRate fraction is used.",
    history_note: "Kraken futures public charts /api/charts/v1/trade and historical-funding-rates. relativeFundingRate, not the absolute fundingRate.",
    orderable_note: "PF_XBTUSD and PF_ETHUSD are tradeable on the public instruments payload. No order was sent.",
};

pub const DYDX: VenueSpec = VenueSpec {
    name: "dydx",
    quote: "USD",
    taker_bps: 5.0,
    maker_bps: Some(1.0),
    fee_source: "dYdX docs https://docs.dydx.xyz/concepts/trading/rewards read 2026-11-28: Tier 1 (<$1M 30d volume) taker 5.0 bps, maker 1.0 bps. Staking discounts are not applied. The same page mentions a 50% trading-reward rebate; that rebate is not used to lower the hurdle.",
    fee_as_of: FEE_AS_OF,
    published_interval_hours: Some(1.0),
    interval_note: "dYdX historicalFunding effectiveAt timestamps are hourly. One hour is scored, not a 24h sum.",
    history_note: "dYdX indexer v4 candles and historicalFunding. usdVolume is the hour's traded notional, not a book.",
    orderable_note: "Indexer perpetualMarkets status ACTIVE for BTC-USD. No order was sent.",
};

pub const BYBIT: VenueSpec = VenueSpec {
    name: "bybit",
    quote: "USDT",
    taker_bps: 5.5,
    maker_bps: Some(2.0),
    fee_source: "Bybit help center Trading Fee Structure https://www.bybit.com/en/help-center/article/Trading-Fee-Structure read 2026-11-28: VIP 0 Perpetual & Expiry Contracts taker 0.0550%, maker 0.0200%. Spot VIP 0 taker 0.1000% is a different column and is not used. Maker is not used.",
    fee_as_of: FEE_AS_OF,
    published_interval_hours: None,
    interval_note: "Bybit v5 market API returned CloudFront HTTP 403 from this host, and no official funding archive was found. Funding is not scored. Basis uses the trade tape only.",
    history_note: "https://public.bybit.com/trading/{symbol}/{symbol}YYYY-MM-DD.csv.gz . Hourly close is the last trade print. quote_volume is summed foreignNotional. No bid or ask was built from the tape.",
    orderable_note: "The fee schedule lists USDT perpetual contracts and the public tape shows prints. The v5 API was geo-blocked here, so live instrument status was not re-read. No order was sent.",
};

pub const SKIPPED_BINANCE_REASON: &str = "USD-M klines and the 2026-10 funding dump are on data.binance.vision, but fapi.binance.com returned HTTP 451 and https://www.binance.com/en/fee/futureFee was an AWS WAF challenge, so the taker schedule was not read. Binance was not backtested.";

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        config::{load_config, symbol_spec, venue_symbol},
        universe::same_underlying_ok,
        venues::registry::get_venue,
    };

    #[test]
    fn registered_fee_facts_keep_native_quote_and_units() {
        for (name, quote, taker, interval) in [
            ("okx", "USDT", 5., None),
            ("hl", "USDC", 4.5, Some(1.)),
            ("bitget", "USDT", 6., Some(8.)),
            ("gate", "USDT", 7.5, Some(8.)),
            ("kraken", "USD", 5., Some(1.)),
            ("dydx", "USD", 5., Some(1.)),
            ("bybit", "USDT", 5.5, None),
        ] {
            let venue = get_venue(name).unwrap();
            assert_eq!(
                (venue.quote, venue.taker_bps, venue.published_interval_hours),
                (quote, taker, interval)
            );
            assert_eq!(venue.fee_as_of, FEE_AS_OF);
            assert!(!venue.fee_source.is_empty());
        }
        assert_eq!(GATE.maker_bps, Some(-1.));
    }

    #[test]
    fn configured_contract_sizes_match_venue_precision() {
        let cfg = load_config(None).unwrap();
        for (coin, multiplier, precision, base) in [
            ("BTC", 0.01, 5, 0.0001),
            ("ETH", 0.1, 4, 0.001),
            ("SOL", 1., 2, 0.01),
        ] {
            let spec = symbol_spec(&cfg, coin).unwrap();
            assert_eq!(
                (spec.okx_ct_val, spec.hl_sz_decimals, spec.min_base),
                (multiplier, precision, base)
            );
            assert!((spec.okx_min_sz_contracts * multiplier - base).abs() < 1e-12);
            assert!((base * 10_f64.powi(precision as i32)).fract().abs() < 1e-12);
            assert!(same_underlying_ok(
                &venue_symbol(&cfg, coin, "okx").unwrap(),
                &venue_symbol(&cfg, coin, "hl").unwrap(),
                coin,
                &cfg
            ));
        }
        for coin in ["", "BTC-USDT-SWAP", "UNKNOWN", "SKHYNIX"] {
            assert!(symbol_spec(&cfg, coin).is_err());
        }
    }
}
