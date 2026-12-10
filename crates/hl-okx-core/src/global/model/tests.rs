#[test]
fn bingx_tokens_and_hip3_seagate_use_distinct_keys() {
    for (raw, venue, expected) in [
        ("ACN-USDT", "bingx_spot", "ACN.AITECH"),
        ("RIO-USDT", "bingx_spot", "RIO.REALIO"),
        ("XP-USDT", "bingx_spot", "XP.XPHERE"),
        ("BNC-USDT", "bingx_spot", "BNC.BIFROST"),
        ("ADI-USDT", "bingx_spot", "ADI.NETWORK"),
        ("STX-USDT", "bingx_spot", "STX"),
        ("PERP_STX_USDT", "woo_perp", "STX"),
        ("xyz:STX", "hl_hip3_xyz", "STX.SEAGATE"),
        ("ACN_USDT", "gate_perp", "ACN"),
        ("RIO_USDT", "gate_perp", "RIO"),
        ("XPUSDT", "bybit_perp", "XP"),
        ("BNCUSDT", "bybit_perp", "BNC"),
        ("ADI-USDT-SWAP", "okx_perp", "ADI"),
    ] {
        assert_eq!(
            super::canonical_asset(raw, venue).as_deref(),
            Some(expected)
        );
    }
    assert_eq!(
        super::classify_asset("STX.SEAGATE"),
        super::AssetClass::Equity
    );
}

#[test]
fn cryptocom_tokens_do_not_match_unrelated_markets() {
    for (raw, venue, expected) in [
        ("WEN_USD", "cryptocom_spot", "WEN.CRYPTO"),
        ("ADI_USD", "cryptocom_spot", "ADI.NETWORK"),
        ("EDGE_USD", "cryptocom_spot", "EDGE.DEFINITIVE"),
        ("EDGEUSD-PERP", "cryptocom_perp", "EDGE.DEFINITIVE"),
        ("WEN-USDT-SWAP", "okx_perp", "WEN"),
        ("ADI-USDT", "htx_perp", "ADI"),
        ("EDGEUSDT", "binance_perp", "EDGE"),
    ] {
        assert_eq!(
            super::canonical_asset(raw, venue).as_deref(),
            Some(expected)
        );
    }
}

use super::*;

#[test]
fn audited_symbols_keep_distinct_identities_and_units() {
    for (raw, venue, expected) in [
        ("BBUSDT", "bybit_perp", "BB.CRYPTO"),
        ("BBUSDT", "bitget_perp", "BB.CRYPTO"),
        ("BB_USDT", "gate_perp", "BB.CRYPTO"),
        ("BB-USDT-SWAP", "okx_perp", "BB"),
        ("SPX-USDT-SWAP", "okx_perp", "SPX.CRYPTO"),
        ("SPX", "hl_perp", "SPX.CRYPTO"),
        ("SPX/USD", "ostium", "SPX"),
        ("CVX_USDT", "gate_perp", "CVX.CRYPTO"),
        ("xyz:CVX", "hl_hip3_xyz", "CVX"),
        ("PURR", "hl_perp", "PURR.CRYPTO"),
        ("PURR-USD.P", "ondo_perp", "PURR"),
        ("ON_USDT", "gate_perp", "ON.CRYPTO"),
        ("ONUSDT", "bybit_perp", "ON"),
        ("KR200_USDT", "gate_perp", "GATE.KR200"),
        ("KR200USDT", "bitget_perp", "KR200"),
        ("BPUSDT", "bitget_perp", "BITGET.BP"),
        ("ANTAUSDT", "bybit_perp", "BYBIT.ANTA"),
        ("OPENAI-USDT-SWAP", "okx_perp", "OKX.OPENAI"),
        ("QNT-USDT-SWAP", "okx_perp", "OKX.QNT"),
        ("AI-USDT-SWAP", "okx_perp", "OKX.AI"),
        ("PF_SPXUSD", "kraken_perp", "SPX.CRYPTO"),
        ("PF_CVXUSD", "kraken_perp", "CVX.CRYPTO"),
        ("ONUSDT", "binance_perp", "ON.CRYPTO"),
        ("ONUSDTM", "kucoin_perp", "ON.CRYPTO"),
        ("AIUSDT", "binance_spot", "BINANCE.AI"),
        ("AI-USDT", "okx_spot", "OKX.AI.SPOT"),
        ("HK50_USDT", "gate_perp", "GATE.HK50"),
        ("LITUSD", "kraken_spot", "LIT.LITENTRY"),
        ("LUNAUSD", "kraken_spot", "LUNC"),
        ("EWTUSD", "kraken_spot", "EWT.ENERGYWEB"),
        ("EDGEUSD", "kraken_spot", "EDGE.DEFINITIVE"),
        ("ONEUSD", "kraken_spot", "ONE.ONECHAIN"),
        ("PEPUSD", "kraken_spot", "PEP.PEPECOIN"),
        ("TCSUSD", "kraken_spot", "TCS.BLOCKCHAIN"),
        ("ADIUSD", "kraken_spot", "ADI.NETWORK"),
        ("PEPUSDT", "bybit_perp", "PEP"),
        ("LIT_USDC_PERP", "backpack_perp", "LIT"),
        ("LUNA_USDT", "gate_perp", "LUNA"),
        ("XXBTZUSD", "kraken_spot", "BTC"),
        ("XBT/USD", "kraken_spot", "BTC"),
        ("XDG/USD", "kraken_spot", "DOGE"),
        ("XDGUSD", "kraken_spot", "DOGE"),
        ("CVXUSD", "kraken_spot", "CVX.CRYPTO"),
        ("CATUSDT", "bybit_spot", "CAT.CRYPTO"),
        ("CAT_USDT", "gate_spot", "CAT.CRYPTO"),
        ("ACN-USDT", "kucoin_spot", "ACN.AITECH"),
        ("ADI-USDT", "kucoin_spot", "ADI.NETWORK"),
        ("ETN-USDT", "kucoin_spot", "ETN.ELECTRONEUM"),
        ("EWT-USDT", "kucoin_spot", "EWT.ENERGYWEB"),
        ("RIO-USDT", "kucoin_spot", "RIO.REALIO"),
        ("NXT-USDT", "kucoin_spot", "NXT.NEXST"),
        ("rAINUSDT", "bitget_spot", "AIN.REALITY"),
        ("rONUSDT", "bitget_spot", "ON.REALITY"),
        ("rTUSDT", "bitget_spot", "T.REALITY"),
        ("ACNUSDT", "mexc_spot", "ACN.AITECH"),
        ("acnusdt", "htx_spot", "ACN.AITECH"),
        ("etnusdt", "htx_spot", "ETN.ELECTRONEUM"),
        ("OPENAI-USDT", "htx_perp", "HTX.OPENAI"),
        ("OPENAI_USDT", "gate_spot", "OPENAI"),
        ("ADIUSDT", "mexc_spot", "ADI.NETWORK"),
        ("EWTUSDT", "mexc_spot", "EWT.ENERGYWEB"),
        ("ETNUSDT", "mexc_spot", "ETN.ELECTRONEUM"),
        ("RIOUSDT", "mexc_spot", "RIO.REALIO"),
        ("NXTUSDT", "mexc_spot", "NXT.NEXST"),
        ("COPUSDT", "mexc_spot", "COP.MEXC"),
        ("XPUSDT", "mexc_spot", "XP.XPHERE"),
        ("WENUSDT", "mexc_spot", "WEN.CRYPTO"),
        ("PEPUSDT", "mexc_spot", "PEP.PEPECOIN"),
        ("PURRUSDT", "mexc_spot", "PURR.CRYPTO"),
        ("tWBTUSD", "bitfinex_spot", "WBTC"),
        ("tWHBT:USD", "bitfinex_spot", "WBT"),
        ("ACNUSDT", "bitget_spot", "ACN.AITECH"),
        ("ACNUSDT", "bybit_perp", "ACN"),
        ("ETNUSDT", "bybit_perp", "ETN"),
        ("EWT_USDT", "mexc_perp", "EWT"),
        ("RIOUSDT", "bitget_perp", "RIO"),
        ("NXT_USDT", "gate_perp", "NXT"),
        ("ADI-USDT-SWAP", "okx_perp", "ADI"),
        ("BNC_USDT", "gate_spot", "BNC.BIFROST"),
        ("BNCUSDT", "bybit_perp", "BNC"),
        ("EDGE_USDT", "gate_spot", "EDGE.DEFINITIVE"),
        ("EDGEUSDT", "binance_perp", "EDGE"),
        ("FLY_USDT", "gate_spot", "FLY.FLYTRADE"),
        ("FLY-USDT-SWAP", "okx_perp", "FLY"),
        ("MA_USDT", "gate_spot", "MA.MINDAI"),
        ("MAUSDT", "bybit_perp", "MA"),
        ("VT_USDT", "gate_spot", "VT.VTRADING"),
        ("VT_USDT", "mexc_perp", "VT"),
        ("SPX_USDT", "gate_spot", "SPX.CRYPTO"),
        ("BBUSDT", "bybit_spot", "BB.CRYPTO"),
        ("CVX_USDT", "gate_spot", "CVX.CRYPTO"),
        ("AIUSDT", "bybit_spot", "BYBIT.AI.SPOT"),
        ("ON_USDT", "gate_spot", "GATE.ON.SPOT"),
        ("CAT-USDT", "okx_spot", "CAT.CRYPTO"),
        ("CAT_USDT", "mexc_perp", "CAT.CRYPTO"),
        ("CATUSDT", "weex_perp", "CAT.CRYPTO"),
        ("CAT_PERP", "whitebit_perp", "CAT"),
        ("CAT/USD", "ostium", "CAT"),
        ("JPY_USDT", "mexc_perp", "JPYUSD"),
        ("xyz:JPY", "hl_hip3_xyz", "USDJPY"),
        ("1000PEPE_USDT", "gate_perp", "1000PEPE"),
        ("PEPE_USDT", "gate_perp", "PEPE"),
    ] {
        assert_eq!(canonical_asset(raw, venue).as_deref(), Some(expected));
    }
}
