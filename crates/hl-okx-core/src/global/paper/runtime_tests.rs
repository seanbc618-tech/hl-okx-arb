use super::*;
use serde_json::json;
use std::fs;

#[cfg(unix)]
#[test]
fn lock_recovers_stale_pid_and_rejects_live_owner() -> Result<()> {
    let parent = std::env::temp_dir().join(format!("global-paper-lock-{}", std::process::id()));
    let dir = report_directory(&parent)?;
    fs::write(dir.join(".lock"), format!("{}\n", std::process::id()))?;
    assert!(Lock::acquire(&dir).is_err());
    fs::write(dir.join(".lock"), "2147483647\n")?;
    let guard = Lock::acquire(&dir)?;
    assert!(Lock::acquire(&dir).is_err());
    drop(guard);
    assert!(!dir.join(".lock").exists());
    fs::remove_dir_all(dir)?;
    Ok(())
}

#[cfg(unix)]
#[test]
fn journal_recovers_crash_tail_and_replays_exactly() -> Result<()> {
    let config = crate::config::load_config(None)?;
    let cfg = GlobalPaperConfig::default();
    let parent = std::env::temp_dir().join(format!("global-paper-replay-{}", std::process::id()));
    let dir = report_directory(&parent)?;
    let mut engine = GlobalPaperEngine::new(cfg.clone())?;
    initialize(&dir, &cfg, &engine)?;
    let mut row: Snapshot = serde_json::from_value(json!({
        "schema_version":1,"ts_ms":0,"poll_index":1,"orders_submitted":false,
        "targets":[{"canonical_asset":"BTC","long_venue":"binance_spot","short_venue":"hl_perp","target_notional_usd":20000}],
        "observations":[{"canonical_asset":"BTC","long_venue":"binance_spot","short_venue":"hl_perp",
          "ready":true,"l2_verified":true,"long_entry_vwap":100.1,"short_entry_vwap":100.1,
          "long_exit_vwap":100.1,"short_exit_vwap":100.1,"live_exec_spread_bps":0,
          "live_funding_apr_pct":10.011,"long_fee_bps":10,"short_fee_bps":4.5,"warnings":[],"issues":[]}],
        "preflight_errors":[]
    }))?;
    record(&dir, &mut engine, &row)?;
    row.ts_ms = 1000;
    row.poll_index = 2;
    row.observations[0].long_exit_vwap = Some(40.078);
    let mut bytes = Vec::new();
    json_line(&row, &mut bytes)?;
    bytes.extend_from_slice(b"{partial");
    append(&dir, "snapshots.jsonl", &bytes)?;
    append(&dir, "events.jsonl", b"{partial")?;
    let saved = recover(&dir, &cfg)?;
    assert!(saved.state().hard_circuit && saved.state().positions.is_empty());
    finish(&dir, saved.state(), "hard_circuit_latched")?;
    let other = replay(&config, &dir.join("snapshots.jsonl"), &parent)?;
    for file in ["state.json", "events.jsonl"] {
        assert_eq!(fs::read(dir.join(file))?, fs::read(other.join(file))?);
    }
    let report = serde_json::to_value(super::super::report::read_report(&dir)?)?;
    assert_eq!(report["hard_circuit_triggers"], 1);
    assert_eq!(report["pairs"]["BTC|binance_spot|hl_perp"]["opens"], 1);
    assert_eq!(report["pairs"]["BTC|binance_spot|hl_perp"]["closes"], 1);
    assert_eq!(report["polls_completed"], 2);
    let invalid = dir.join("invalid-output");
    append(&dir, "events.jsonl", b"{invalid}\n")?;
    assert!(super::super::report::write_report(&config, &dir, &invalid).is_err());
    assert!(!invalid.exists());
    fs::remove_dir_all(dir)?;
    fs::remove_dir_all(other)?;
    Ok(())
}
