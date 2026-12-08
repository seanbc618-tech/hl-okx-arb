use super::*;
use crate::config::load_config;
use anyhow::Result;

#[test]
fn canonical_assets_and_classes() -> Result<()> {
    for (raw, venue, expected) in [
        ("NVDA-USD.P", "ondo_perp", "NVDA"),
        ("NVDA-USDC", "ondo_spot", "NVDA"),
        ("NVDAon-USDC", "ondo_spot", "NVDA"),
        ("xyz:NVDA", "hl_hip3_xyz", "NVDA"),
        ("ETH", "lighter", "ETH"),
        ("NVDA-USD-PERP", "paradex", "NVDA"),
        ("NVDAUSD", "aster", "NVDA"),
        ("BTCUSDT", "aster", "BTC"),
        ("BTC-USDT-SWAP", "okx", "BTC"),
        ("EUR/USD", "ostium", "EURUSD"),
    ] {
        assert_eq!(canonical_asset(raw, venue).as_deref(), Some(expected));
    }
    for (asset, class) in [
        ("SPY", AssetClass::Etf),
        ("NVDA", AssetClass::Equity),
        ("XAU", AssetClass::Commodity),
        ("EURUSD", AssetClass::Fx),
        ("ETH", AssetClass::Crypto),
    ] {
        assert_eq!(classify_asset(asset), class);
        assert_eq!(is_rwa_class(class), asset != "ETH");
    }
    let mut cfg = load_config(None)?;
    cfg.blacklist.exact_tokens.push("NVDA".into());
    assert!(canonical_asset_from_cfg("NVDAon-USDC", "ondo_spot", &cfg).is_none());
    cfg.blacklist.exact_tokens.push("XYZ:ETH".into());
    assert!(canonical_asset_from_cfg("xyz:ETH", "hl_hip3_xyz", &cfg).is_none());
    Ok(())
}

#[test]
fn live_ticker_collisions_do_not_share_a_canonical_asset() {
    for (left, left_venue, right, right_venue) in [
        ("BBUSDT", "aster", "xyz:BB", "hl_hip3_xyz"),
        ("BBUSDT", "aster", "BB-USD.P", "ondo_perp"),
        ("QNTUSDT", "aster", "xyz:QNT", "hl_hip3_xyz"),
        ("SPXUSDT", "aster", "SPX/USD", "ostium"),
        ("SPX", "lighter", "SPX/USD", "ostium"),
        ("PRLUSDT", "aster", "PRL", "lighter"),
    ] {
        let left = canonical_asset(left, left_venue);
        let right = canonical_asset(right, right_venue);
        assert!(left.is_some() && right.is_some());
        assert_ne!(left, right);
    }
}
