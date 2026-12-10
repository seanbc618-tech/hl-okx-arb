use super::*;
use crate::{
    global::{
        rebalance::{load_live_gates, plan_rebalance, RebalanceAction, RebalanceConfig},
        venues::hip3::parse_hl_hip3,
    },
    types::Level,
};
use serde_json::json;

#[test]
fn exact_notional_depth_hazards_and_hip3_rebalance_round_trip() -> Result<()> {
    let config = crate::config::load_config(None)?;
    let options = PreflightConfig::default();
    let targets = ["hl_hip3", "hl_hip3_xyz"].map(|venue| PositionSpec {
        canonical_asset: "NVDA".into(),
        long_venue: venue.into(),
        short_venue: "bitget_perp".into(),
        notional_usd: 25_000.,
    });
    let hip3 = parse_hl_hip3(
        &config,
        "xyz",
        &json!([
            {"universe":[{"name":"xyz:NVDA"}]},
            [{"midPx":"100","oraclePx":"100","markPx":"100","funding":"0.0001"}]
        ]),
    );
    let mut short = hip3.quotes.first().context("missing test quote")?.clone();
    short.venue_id = GlobalVenueId::BitgetPerp;
    short.venue = "bitget_perp".into();
    short.raw_symbol = "NVDAUSDT".into();
    short.quote_currency = "USDT".into();
    let book = |size| Book {
        bids: vec![Level {
            px: 100.,
            sz_base: size,
        }],
        asks: vec![Level {
            px: 100.,
            sz_base: size,
        }],
        ts_ms: None,
        request_sent_ms: None,
    };
    let rates = ["USD", "USDT", "USDC"]
        .into_iter()
        .map(|s| (s.into(), 1.))
        .collect();
    let mut books = BTreeMap::from([
        (book_key(&hip3.quotes[0]), Ok(book(250.))),
        (book_key(&short), Ok(book(250.))),
    ]);
    let snapshots = |q: MarketQuote| {
        BTreeMap::from([
            (
                "hl_hip3_xyz".into(),
                Ok(VenueSnapshot {
                    venue: hip3.venue.clone(),
                    quotes: hip3.quotes.clone(),
                }),
            ),
            (
                "bitget_perp".into(),
                Ok(VenueSnapshot {
                    venue: q.venue.clone(),
                    quotes: vec![q],
                }),
            ),
        ])
    };
    let report = evaluate_preflight(
        &config,
        &targets,
        &snapshots(short.clone()),
        &rates,
        &books,
        &options,
        0,
    )?;
    assert_eq!(report.targets_ready, 2);
    let paper_observations = crate::global::paper::observations_from_preflight(&report);
    assert_eq!(paper_observations.len(), 2);
    assert!(paper_observations
        .iter()
        .all(|o| o.long_exit_vwap == Some(100.)
            && o.short_exit_vwap == Some(100.)
            && o.long_entry_vwap == Some(100.)));

    assert_eq!(report.venue_health.len(), 2);
    assert!(report
        .target_checks
        .iter()
        .all(|r| r.requested_notional_usd == 25_000. && r.l2_long_depth_usd == Some(25_000.)));
    let path = std::env::temp_dir().join(format!(
        "hl-okx-preflight-{}-{}.json",
        std::process::id(),
        chrono::Utc::now().timestamp_millis()
    ));
    fs::write(&path, serde_json::to_vec(&report)?)?;
    let gates = load_live_gates(&path);
    fs::remove_file(&path)?;
    let plan = plan_rebalance(&[], &targets, Some(&gates?), &RebalanceConfig::default())?;
    assert!(plan
        .instructions
        .iter()
        .all(|r| r.action == RebalanceAction::Open));
    let prepared = prepare(&config, &targets, &options)?;
    for update in [
        Ok(Some(LiveFundingQuote {
            funding_rate_period: 0.00015,
            funding_interval_hours: 1.,
            mark_price: Some(100.),
            index_price: Some(100.),
        })),
        Ok(None),
        Err("fixture timeout".into()),
    ] {
        let mut missing = short.clone();
        missing.funding_rate_period = None;
        missing.taker_bps = Some(1.);
        let mut snapshots = snapshots(missing);
        let long = snapshots
            .get_mut("hl_hip3_xyz")
            .context("missing fixture")?
            .as_mut()
            .map_err(|e| anyhow::anyhow!("{e}"))?;
        long.quotes[0].taker_bps = Some(1.);
        let enriched = matches!(update, Ok(Some(_)));
        let funding = FundingUpdates::from([(book_key(&short), update)]);
        enrich_funding(&mut snapshots, &funding);
        let selected = candidates(&config, &prepared, &snapshots, &options, 0);
        let report = assemble(&prepared, &snapshots, selected, &rates, &books, &funding, 0);
        for row in &report.target_checks {
            assert!(row.ready);
            if enriched {
                assert!(
                    (row.indicative_funding_apr_pct.context("missing APR")? - 43.8).abs() < 1e-9
                );
                assert!(
                    (row.l2_fee_breakeven_hours.context("missing breakeven")? - 8.).abs() < 1e-9
                );
                assert!(row.funding_warnings.is_empty());
            } else {
                assert_eq!(row.indicative_funding_apr_pct, None);
                assert_eq!(row.l2_fee_breakeven_hours, None);
                assert_eq!(row.funding_warnings.len(), 1);
            }
        }
    }
    books.insert(book_key(&short), Ok(book(249.)));
    let report = evaluate_preflight(
        &config,
        &targets,
        &snapshots(short.clone()),
        &rates,
        &books,
        &options,
        0,
    )?;
    assert_eq!(report.targets_blocked, 2);
    assert!(report.target_checks[0].issues[0].contains("insufficient depth"));
    books.insert(book_key(&short), Ok(book(250.)));
    short.index_price = Some(110.);
    let report = evaluate_preflight(
        &config,
        &targets,
        &snapshots(short),
        &rates,
        &books,
        &options,
        0,
    )?;
    assert_eq!(report.targets_ready, 0);
    assert!(report.target_checks[0].l2_verified);
    assert!(report.target_checks[0]
        .comparability_warnings
        .contains(&"index_oracle_diverged".into()));
    let unavailable = BTreeMap::from([("bitget_perp".into(), Err("timeout".into()))]);
    let report = evaluate_preflight(&config, &targets, &unavailable, &rates, &books, &options, 0)?;
    assert_eq!(report.targets_blocked, 2);
    assert!(report.target_checks[0]
        .issues
        .iter()
        .any(|issue| issue.contains("timeout")));
    assert!(report.target_checks[0]
        .issues
        .iter()
        .any(|issue| issue.contains("discovery missing")));
    Ok(())
}
