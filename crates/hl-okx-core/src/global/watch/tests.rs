use super::*;
use crate::config::load_config;
use serde_json::json;

fn observation(asset: &str, net: f64) -> GlobalWatchObservation {
    GlobalWatchObservation {
        canonical_asset: asset.into(),
        asset_class: AssetClass::Equity,
        kind: OpportunityKind::CashAndCarry,
        long_venue: "ondo|spot".into(),
        short_venue: "lighter\nbook".into(),
        l2_verified: true,
        l2_exec_spread_bps: Some(net + 12.),
        round_trip_fee_bps: Some(12.),
        l2_net_spread_bps: Some(net),
        l2_long_depth_usd: Some(1000. + net),
        l2_short_depth_usd: Some(2000. + net),
        funding_edge_per_hour_bps: Some(net * 2.),
        indicative_funding_apr_pct: None,
        market_hours_warning: false,
        comparability_warnings: vec![],
        index_divergence_bps: None,
        fee_breakeven_hours: None,
        l2_fee_breakeven_hours: None,
    }
}

fn write_samples(path: &Path, samples: &[(i64, bool, Option<f64>)]) -> Result<()> {
    let mut out = File::create(path)?;
    for &(ts_ms, ok, net) in samples {
        let mut verified: Vec<_> = net
            .into_iter()
            .map(|net| observation("NVDA", net))
            .collect();
        if ok {
            verified.push(observation("SKHYNIX", 999.));
        }
        let row = GlobalWatchSample {
            ts_ms,
            ok,
            error: (!ok).then(|| "failed".into()),
            venues_ok: if ok { 2 } else { 0 },
            venues_total: 2,
            verified,
        };
        serde_json::to_writer(&mut out, &row)?;
        writeln!(out)?;
    }
    Ok(())
}

#[test]
fn aggregates_sessions_and_breaks_streaks_without_banned_observations() -> Result<()> {
    let cfg = load_config(None)?;
    let root = report_directory(&std::env::temp_dir())?;
    let a = root.join("first|session\n.jsonl");
    let b = root.join("second.jsonl");
    write_samples(
        &a,
        &[
            (1000, true, Some(2.)),
            (2000, true, Some(4.)),
            (3000, false, None),
            (4000, true, Some(6.)),
            (5000, true, Some(-1.)),
            (6000, true, Some(8.)),
            (7000, true, None),
            (8000, true, Some(10.)),
        ],
    )?;
    write_samples(
        &b,
        &[
            (HOUR_MS, true, Some(12.)),
            (HOUR_MS + 3000, true, Some(14.)),
        ],
    )?;
    let report = summarize_global_watch_logs(&cfg, &[a, b], &root.join("reports"))?;
    assert_eq!(
        (
            report.sessions,
            report.samples_total,
            report.samples_ok,
            report.samples_failed
        ),
        (2, 10, 9, 1)
    );
    let [row] = report.opportunities.as_slice() else {
        anyhow::bail!("expected only NVDA");
    };
    assert_eq!(row.key.canonical_asset, "NVDA");
    assert_eq!(
        (
            row.samples_seen,
            row.l2_verified_samples,
            row.positive_net_spread_samples,
            row.positive_funding_samples
        ),
        (8, 8, 7, 7)
    );
    assert_eq!(
        (
            row.episodes,
            row.longest_positive_streak_samples,
            row.longest_positive_streak_seconds
        ),
        (5, 2, 3.)
    );
    assert_eq!(
        (row.min_long_depth_usd, row.min_short_depth_usd),
        (Some(999.), Some(1999.))
    );
    let net = &row.l2_net_spread_bps;
    assert_eq!(
        (net.min, net.p50, net.max, net.mean),
        (Some(-1.), Some(7.), Some(14.), Some(55. / 8.))
    );
    assert!((net.p95.unwrap() - 13.3).abs() < 1e-12);
    let funding = &row.funding_edge_per_hour_bps;
    assert_eq!(
        (funding.min, funding.p50, funding.max, funding.mean),
        (Some(-2.), Some(14.), Some(28.), Some(110. / 8.))
    );
    assert!((funding.p95.unwrap() - 26.6).abs() < 1e-12);
    let serialized = serde_json::to_value(&report)?;
    assert_eq!(serialized["sessions_summary"][0]["max_gap_seconds"], 1.0);
    assert_eq!(serialized["sessions_summary"][1]["duration_seconds"], 3.0);
    assert_eq!(
        serialized["sessions_summary"][1]["start_bjt"],
        "1970-01-01 09:00:00"
    );
    assert_eq!(
        serialized["sessions_summary"][0]["positive_net_observations"],
        5
    );
    assert_eq!(serialized["hourly"][0]["samples_failed"], 1);
    assert_eq!(
        serialized["hourly"][1]["best_opportunity"]["canonical_asset"],
        "NVDA"
    );
    let md = fs::read_to_string(report.report_dir.join("global_watch_report.md"))?;
    assert!(md.contains("first&#124;session .jsonl"));
    assert!(md.contains("ondo&#124;spot → lighter book"));
    fs::remove_dir_all(root)?;
    Ok(())
}

#[test]
fn malformed_late_session_never_creates_output() -> Result<()> {
    let cfg = load_config(None)?;
    let root = report_directory(&std::env::temp_dir())?;
    let valid = root.join("valid.jsonl");
    let invalid = root.join("invalid.jsonl");
    let reports = root.join("never-created");
    write_samples(&valid, &[(1000, true, Some(2.))])?;
    let line = json!({"ts_ms":1,"ok":true,"venues_ok":0,"venues_total":0,"verified":[]});
    for (bad, message) in [
        (String::new(), "empty watch log"),
        (format!("{line}\n{{"), "line 2"),
        (format!("{line}\n{line}\n"), "non-increasing timestamp"),
    ] {
        fs::write(&invalid, bad)?;
        let error = summarize_global_watch_logs(&cfg, &[valid.clone(), invalid.clone()], &reports)
            .err()
            .context("expected refusal")?;
        assert!(format!("{error:#}").contains(message));
        assert!(!reports.exists());
    }
    fs::remove_dir_all(root)?;
    Ok(())
}
