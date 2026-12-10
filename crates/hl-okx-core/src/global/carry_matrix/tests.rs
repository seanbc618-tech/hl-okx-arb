use super::*;
use serde_json::json;

#[test]
fn rejects_every_supported_spot_short_before_fetching() -> Result<()> {
    let cfg = crate::config::load_config(None)?;
    for spot in [
        "binance_spot",
        "okx_spot",
        "bybit_spot",
        "gate_spot",
        "bitget_spot",
        "kucoin_spot",
        "coinbase_spot",
        "mexc_spot",
        "bitfinex_spot",
        "kraken_spot",
    ] {
        let request = CarryMatrixConfig {
            assets: vec!["BTC".into()],
            long_venues: vec!["extended_perp".into()],
            short_venues: vec![spot.into()],
            ..CarryMatrixConfig::default()
        };
        assert!(plan(&cfg, &request, 0).is_err());
    }
    Ok(())
}

#[test]
fn matrix_deduplicates_fetches_and_ranks_with_stable_ties() -> Result<()> {
    let cfg = crate::config::load_config(None)?;
    let options = CarryMatrixConfig {
        assets: vec![" nvda ".into(), "NVDA".into(), "BTC".into()],
        long_venues: vec!["ONDO_SPOT".into(), "aster".into()],
        short_venues: vec!["aster".into(), "bitget_perp".into()],
        ..CarryMatrixConfig::default()
    };
    let pairs = plan(&cfg, &options, 0)?;
    assert_eq!(pairs.len(), 6);
    let listed = spot_listings(&json!({"success":true,"result":{"spot":{"tradingPairs":[
        {"market":"NVDA-USDC","tradingState":"TRADING"},
        {"market":"BTC-USDC","tradingState":"TRADING","disabled":true}
    ]}}}))?;
    let mut seen = BTreeSet::new();
    let bundle = collect_series(pairs, |venue, symbol, start, _| {
        assert!(seen.insert((venue.to_owned(), symbol.to_owned())));
        if venue == "ondo_spot" {
            ensure!(listed.contains(symbol), "not listed on ondo_spot");
            Ok(vec![])
        } else {
            let rate = if venue == "aster" { 0.003 } else { 0.0034 };
            Ok(vec![FundingPoint { ts_ms: start, rate }])
        }
    });
    assert_eq!(seen.len(), 6);
    assert_eq!(bundle.skipped.len(), 2);
    assert!(bundle
        .skipped
        .iter()
        .all(|s| s.canonical_asset == "BTC" && s.reason.contains("not listed on ondo_spot")));
    let restored: CarryMatrixBundle = serde_json::from_slice(&serde_json::to_vec(&bundle)?)?;
    let report = evaluate_carry_matrix(&restored.archives, &options.eval)?;
    assert_eq!(report.rows.len(), 4);
    assert_eq!(report.rows[0].short_venue, "aster");
    assert_eq!(report.rows[1].short_venue, "bitget_perp");
    assert_eq!(report.rows[2].canonical_asset, "BTC");
    assert_eq!(report.rows[3].canonical_asset, "NVDA");
    let csv = report.csv()?;
    assert!(csv.starts_with("canonical_asset,long_venue,short_venue,"));
    assert_eq!(csv.lines().count(), 5);
    assert_eq!(report.csv_path, None);
    Ok(())
}
