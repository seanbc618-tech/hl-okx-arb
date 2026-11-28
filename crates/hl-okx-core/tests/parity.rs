//! Numeric parity against the locked Python reports and the locked risk numbers.
//! Caches are read. Nothing here rewrites `btc_30d.json` or a landed report.

use hl_okx_core::config::{entry_threshold_bps, load_config};
use hl_okx_core::funding::{infer_okx_interval_hours, known_edge_bps, snap_okx_interval_hours};
use hl_okx_core::http::assert_public_header;
use hl_okx_core::intrabar;
use hl_okx_core::margin::{buffer_ok, hl_maintenance};
use hl_okx_core::risk::{assert_shared_caps, hold_cap_ms, round_trip_hurdle_bps};
use hl_okx_core::sim::run_backtest;
use hl_okx_core::strategy::{list_strategies, resolve_strategy_name, DEFAULT_STRATEGY};
use hl_okx_core::stress;
use hl_okx_core::universe::is_banned;
use hl_okx_core::venues::costs::pair_cost;
use hl_okx_core::venues::cross_sim::run_cross_backtest;
use hl_okx_core::venues::registry::{get_venue, is_locked_hl_okx};
use hl_okx_core::venues::scan::scan_from_keyed;
use serde_json::{json, Value};
use std::path::PathBuf;
use std::process::Command;

fn repo() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../..")
}

fn cfg() -> hl_okx_core::Config {
    let path = repo().join("paper/config.yaml");
    load_config(Some(&path)).expect("config")
}

fn near(a: f64, b: f64, tol: f64) {
    assert!((a - b).abs() <= tol, "{a} != {b} within {tol}");
}

#[test]
fn strategies_and_locked_caps() {
    let cfg = cfg();
    assert_eq!(cfg.strategy, DEFAULT_STRATEGY);
    assert_eq!(cfg.capital_usd, 10_000.0);
    assert_eq!(cfg.leverage, 2.0);
    assert_eq!(cfg.leverage_cap, 3.0);
    assert_eq!(cfg.risk.soft_drawdown_pct, 5.0);
    assert_eq!(cfg.risk.hard_drawdown_pct, 8.0);
    assert_eq!(cfg.risk.daily_loss_pct, 4.0);
    assert_eq!(cfg.risk.single_trade_loss_pct_of_capital, 0.8);
    assert_eq!(cfg.fees.major_entry_threshold_bps, 32.0);
    assert_eq!(cfg.fees.alt_entry_threshold_bps, 40.0);
    assert_eq!(entry_threshold_bps(&cfg, "BTC"), 32.0);
    assert_eq!(entry_threshold_bps(&cfg, "XRP"), 40.0);
    assert_shared_caps(&cfg).unwrap();
    assert!(
        (round_trip_hurdle_bps(&cfg, Some(&serde_json::Map::new())).unwrap() - 27.0).abs() < 1e-12
    );
    assert_eq!(hold_cap_ms("hl_okx_basis", &cfg), Some(48 * 3_600_000));
    assert_eq!(hold_cap_ms("patient_funding_carry", &cfg), None);
    let names: Vec<&str> = list_strategies().into_iter().map(|r| r.name).collect();
    assert_eq!(
        names,
        [
            "confirmed_hl_okx_basis",
            "cross_venue_basis",
            "cross_venue_funding",
            "funding_carry",
            "grid",
            "hl_okx_basis",
            "ma_trend",
            "okx_perp_vs_expiry",
            "overlap_carry_screen",
            "patient_funding_carry",
        ]
    );
    assert!(list_strategies()
        .iter()
        .any(|r| r.name == "hl_okx_basis" && r.default));
    assert!(list_strategies()
        .iter()
        .any(|r| r.name == "grid" && r.directional));
    assert_eq!(resolve_strategy_name(&cfg, None).unwrap(), "hl_okx_basis");
    assert!(resolve_strategy_name(&cfg, Some("cross_exchange_basis")).is_err());
    let mut loose = cfg.clone();
    loose.leverage_cap = 4.0;
    assert!(assert_shared_caps(&loose).is_err());
    assert!(assert_public_header("Authorization").is_err());
    assert!(assert_public_header("OK-ACCESS-KEY").is_err());
}

#[test]
fn blacklist_and_additive_buffer() {
    for s in [
        "SKHY",
        "SKHX",
        "SKHYNIX",
        "SKHYNIX-USDT-SWAP",
        "SKHYNIXUSDT",
        "xyz:SKHX",
        "skhynix-usdt-swap",
    ] {
        assert!(is_banned(s, None, None), "{s}");
    }
    for s in [
        "BTC",
        "ETH",
        "SOL",
        "FOOSKHY",
        "SKHYPER",
        "MASKHYDRA",
        "SKH",
        "HYNIX",
    ] {
        assert!(!is_banned(s, None, None), "{s}");
    }
    let tiers = vec![
        json!({"lowerBound": "0.0", "maxLeverage": 40}),
        json!({"lowerBound": "150000000.0", "maxLeverage": 20}),
    ];
    let m = hl_maintenance(10_000.0, &tiers).unwrap();
    assert!((m.mmr - 1.0 / 80.0).abs() < 1e-12);
    let (ok, actual, req) = buffer_ok(5000.0, 10_000.0, 2.0, m.effective_mmr, 3.0);
    assert!((req - 0.5375).abs() < 1e-12, "{req}");
    assert!(!ok);
    assert!((actual - 0.5).abs() < 1e-12);
    let ntl = 5000.0 / 0.5375;
    let (ok2, act2, req2) = buffer_ok(5000.0, ntl, 2.0, m.effective_mmr, 3.0);
    assert!(ok2);
    assert!((req2 - 0.5375).abs() < 1e-12);
    assert!((act2 - 0.5375).abs() < 1e-9);
}

#[test]
fn one_settlement_not_times_eight() {
    assert_eq!(snap_okx_interval_hours(Some(8.0)), Some(8.0));
    assert_eq!(snap_okx_interval_hours(Some(3.0)), None);
    let start = 1_700_000_000_000i64;
    let times: Vec<i64> = (0..6).map(|i| start + i * 4 * 3_600_000).collect();
    let (hours, source) = infer_okx_interval_hours(&times);
    assert_eq!(hours, Some(4.0));
    assert_eq!(source, "history_gap");
    let edge = known_edge_bps(
        0,
        24 * 3_600_000,
        Some(0.0001),
        Some(3_600_000),
        Some(4.0),
        Some(0.0000125),
        Some(3_600_000),
    );
    assert_eq!(edge.scored_okx_payments, 1);
    assert_eq!(edge.scored_hl_hours, 1);
    assert_eq!(edge.okx_slots_in_hold, 6);
    assert_eq!(edge.okx_unscored_slots, 5);
    assert_eq!(edge.hl_slots_in_hold, 24);
    assert!(edge.best_bps < 2.0);
    let outside = known_edge_bps(
        0,
        30 * 60 * 1000,
        Some(0.01),
        Some(3_600_000),
        Some(8.0),
        Some(0.01),
        Some(3_600_000),
    );
    assert_eq!(outside.best_bps, 0.0);
    assert!(!outside.scored_okx);
}

#[test]
fn cross_venue_hurdle_is_not_the_locked_gate() {
    let okx_bitget = pair_cost(
        get_venue("okx").unwrap(),
        get_venue("bitget").unwrap(),
        None,
        None,
    )
    .unwrap();
    assert!((okx_bitget["entry_hurdle_bps"].as_f64().unwrap() - 28.0).abs() < 1e-9);
    assert!((okx_bitget["all_in_cost_bps"].as_f64().unwrap() - 26.0).abs() < 1e-9);
    assert_eq!(okx_bitget["maker_not_used"], true);
    assert_eq!(okx_bitget["copied_hl_okx_gates"], false);
    assert!(okx_bitget["formula"]
        .as_str()
        .unwrap()
        .starts_with("2*(5+6)+4*1+2"));
    let bybit_gate = pair_cost(
        get_venue("bybit").unwrap(),
        get_venue("gate").unwrap(),
        None,
        None,
    )
    .unwrap();
    assert!((bybit_gate["entry_hurdle_bps"].as_f64().unwrap() - 32.0).abs() < 1e-9);
    assert!(bybit_gate["formula"]
        .as_str()
        .unwrap()
        .starts_with("2*(5.5+7.5)"));
    assert!(is_locked_hl_okx("hl", "okx"));
    assert!(pair_cost(
        get_venue("okx").unwrap(),
        get_venue("bitget").unwrap(),
        Some(0.1),
        None
    )
    .is_err());
}

#[test]
fn locked_btc_cache_basis_and_funding_match_published_json() {
    let cfg = cfg();
    let basis = run_backtest(&cfg, Some("hl_okx_basis"), 30, false, None, false, "BTC").unwrap();
    let stats = &basis["spread_stats_bps"];
    near(stats["mean"].as_f64().unwrap(), -1.137670639247888, 1e-9);
    near(stats["median"].as_f64().unwrap(), -1.0702380327009926, 1e-9);
    near(stats["min"].as_f64().unwrap(), -7.943920217277399, 1e-9);
    near(stats["max"].as_f64().unwrap(), 4.946649802837368, 1e-9);
    assert_eq!(basis["performance"]["trades"], 0);
    assert_eq!(basis["performance"]["pnl"].as_f64().unwrap(), 0.0);
    assert_eq!(
        basis["performance"]["end_equity"].as_f64().unwrap(),
        10_000.0
    );
    let carry = run_backtest(&cfg, Some("funding_carry"), 30, false, None, false, "BTC").unwrap();
    near(
        carry["known_next_settlement"]["max_best_edge_bps"]
            .as_f64()
            .unwrap(),
        1.179021,
        1e-6,
    );
    near(
        carry["ex_post_funding"]["max_rolling_24h_best_static_bps"]
            .as_f64()
            .unwrap(),
        3.315087370272,
        1e-6,
    );
    near(
        carry["ex_post_funding"]["last_7d"]["best_static_bps_per_day"]
            .as_f64()
            .unwrap(),
        0.2311788695718572,
        1e-8,
    );
    assert_eq!(carry["performance"]["trades"], 0);
    assert_eq!(carry["costs"]["entry_hurdle_bps"].as_f64().unwrap(), 27.0);
    let patient = run_backtest(
        &cfg,
        Some("patient_funding_carry"),
        30,
        false,
        None,
        false,
        "BTC",
    )
    .unwrap();
    assert_eq!(patient["performance"]["trades"], 0);
    let near_report =
        run_backtest(&cfg, Some("hl_okx_basis"), 90, false, None, false, "NEAR").unwrap();
    assert_eq!(near_report["performance"]["trades"], 1);
    near(
        near_report["performance"]["pnl"].as_f64().unwrap(),
        23.006932288348253,
        1e-6,
    );
    near(
        near_report["performance"]["end_equity"].as_f64().unwrap(),
        10023.006932288348,
        1e-6,
    );
    near(
        near_report["performance"]["fees"].as_f64().unwrap(),
        -26.927103728282603,
        1e-6,
    );
    near(
        near_report["performance"]["funding"].as_f64().unwrap(),
        0.2648206253580924,
        1e-6,
    );
    near(
        near_report["performance"]["price_pnl"].as_f64().unwrap(),
        49.66921539127345,
        1e-6,
    );
}

#[test]
fn directional_and_expiry_match_published_counts() {
    let cfg = cfg();
    let grid = run_backtest(&cfg, Some("grid"), 30, false, None, false, "BTC").unwrap();
    assert_eq!(grid["performance"]["trades"], 12);
    near(
        grid["performance"]["pnl"].as_f64().unwrap(),
        -375.4604053402836,
        1e-4,
    );
    assert_eq!(grid["performance"]["hard_circuit"], true);
    let ma = run_backtest(&cfg, Some("ma_trend"), 30, false, None, false, "BTC").unwrap();
    assert_eq!(ma["performance"]["trades"], 15);
    near(
        ma["performance"]["pnl"].as_f64().unwrap(),
        -117.87041421960203,
        1e-4,
    );
    let expiry = run_backtest(
        &cfg,
        Some("okx_perp_vs_expiry"),
        30,
        false,
        None,
        false,
        "BTC",
    )
    .unwrap();
    assert_eq!(expiry["performance"]["trades"], 23);
    near(
        expiry["performance"]["pnl"].as_f64().unwrap(),
        -400.92446009323976,
        1e-4,
    );
    assert_eq!(expiry["performance"]["hard_circuit"], true);
    assert_eq!(expiry["costs"]["entry_hurdle_bps"].as_f64().unwrap(), 28.0);
}

#[test]
fn cross_venue_btc_okx_bitget_matches_locked_json() {
    let cfg = cfg();
    let report = run_cross_backtest(
        &cfg,
        "cross_venue_basis",
        Some("BTC"),
        Some("okx"),
        Some("bitget"),
        false,
        None,
    )
    .unwrap();
    assert_eq!(report["performance"]["trades"], 0);
    assert_eq!(report["coverage"]["matched_bars"], 709);
    assert_eq!(report["coverage"]["dropped_missing_fx"], 11);
    near(
        report["spread"]["max_abs_bps"].as_f64().unwrap(),
        3.5523077313428533,
        1e-6,
    );
    near(
        report["funding"]["max_known_edge_bps"].as_f64().unwrap(),
        1.38,
        1e-6,
    );
    near(
        report["funding"]["max_rolling_24h_hindsight_bps"]
            .as_f64()
            .unwrap(),
        3.7838361444330006,
        1e-6,
    );
    assert!(run_cross_backtest(
        &cfg,
        "cross_venue_basis",
        Some("BTC"),
        Some("hl"),
        Some("okx"),
        false,
        None
    )
    .is_err());
}

#[test]
fn scan_discards_intents_and_does_not_zero_missing_funding() {
    let cfg = cfg();
    let now = 1_700_000_000_000i64;
    let q = |venue: &str, coin: &str, price: f64, quote: &str, fresh: bool| {
        json!({
            "venue": venue, "coin": coin, "symbol": format!("{coin}-{venue}"),
            "price": price, "price_kind": "mark", "quote_ccy": quote,
            "fresh": fresh, "freshness": if fresh { "exchange_clock" } else { "stale_exchange_clock" },
            "error": null
        })
    };
    let mut quotes = serde_json::Map::new();
    quotes.insert("okx|BTC".into(), q("okx", "BTC", 100.0, "USDT", true));
    quotes.insert("bitget|BTC".into(), q("bitget", "BTC", 100.0, "USDT", true));
    quotes.insert("bybit|BTC".into(), q("bybit", "BTC", 100.0, "USDT", true));
    let prints = json!([
        [now - 3 * 8 * 3_600_000, 0.01],
        [now - 2 * 8 * 3_600_000, 0.01],
        [now - 8 * 3_600_000, 0.01]
    ]);
    let zero = json!([
        [now - 3 * 8 * 3_600_000, 0.0],
        [now - 2 * 8 * 3_600_000, 0.0],
        [now - 8 * 3_600_000, 0.0]
    ]);
    let mut fundings = serde_json::Map::new();
    fundings.insert(
        "okx|BTC".into(),
        json!({"events": prints, "published_interval_hours": 8.0, "note": "", "error": null}),
    );
    fundings.insert(
        "bitget|BTC".into(),
        json!({"events": zero, "published_interval_hours": 8.0, "note": "", "error": null}),
    );
    fundings.insert("bybit|BTC".into(), json!({"events": null, "published_interval_hours": null, "note": "not scored", "error": "bybit_funding_not_scored"}));
    let symbols = json!({"BTC": {"okx": "BTC-USDT-SWAP", "bitget": "BTCUSDT", "bybit": "BTCUSDT"}});
    let doc = scan_from_keyed(
        &cfg,
        quotes,
        fundings,
        json!({}),
        now,
        &["BTC".into()],
        symbols,
    );
    assert_eq!(doc["orders_submitted"], false);
    assert_eq!(doc["default_strategy_unchanged"], "hl_okx_basis");
    let row = doc["rows"]
        .as_array()
        .unwrap()
        .iter()
        .find(|r| r["pair"] == "okx/bitget")
        .unwrap();
    assert_eq!(row["status"], "scanned");
    assert!((row["basis_hurdle_bps"].as_f64().unwrap() - 28.0).abs() < 1e-9);
    assert_eq!(row["copied_hl_okx_gates"], false);
    assert_eq!(row["funding_clears"], true);
    assert!((row["next_known_funding_bps"].as_f64().unwrap() - 100.0).abs() < 1e-6);
    assert!(row["plugin_intents_discarded"].as_u64().unwrap() > 0);
    let bybit = doc["rows"]
        .as_array()
        .unwrap()
        .iter()
        .find(|r| r["pair"] == "bybit/okx")
        .unwrap();
    assert!(bybit["next_known_funding_bps"].is_null());
    assert!(bybit["funding_clears"].is_null());
    assert!(bybit["left_funding_rate"].is_null());
}

#[test]
fn intrabar_does_not_invent_hl_bars() {
    let cfg = cfg();
    let pack = intrabar::load_pack(&cfg).unwrap();
    let doc = intrabar::build_document(&cfg, &pack).unwrap();
    assert_eq!(doc["spread_measured"], false);
    assert_eq!(doc["funding_hurdle_unchanged_bps"], 27);
    assert!(doc["stop"]
        .as_str()
        .unwrap()
        .contains("no bars were invented"));
    let w = &doc["windows"][0];
    assert_eq!(w["spread"]["1m"]["measured"], false);
    assert_eq!(w["spread"]["1m"]["reason"], "missing_hl_candles");
    assert_eq!(w["hl"]["1m"]["n_open_in_window"], 0);
}

#[test]
fn stress_slip_nets_match_landed_json() {
    let cfg = cfg();
    let doc = stress::build_document(&cfg).unwrap();
    let trades = doc["trades"].as_array().unwrap();
    assert_eq!(trades.len(), 5);
    let net = |coin: &str, entry: &str, slip: &str| -> f64 {
        trades
            .iter()
            .find(|t| t["coin"] == coin && t["entry_bjt"] == entry)
            .unwrap()["slip"][slip]["net"]
            .as_f64()
            .unwrap()
    };
    near(net("NEAR", "2026-08-22 05:00", "8"), 7.0849, 1e-4);
    near(net("NEAR", "2026-08-22 05:00", "16"), -0.8957, 1e-4);
    near(net("NEAR", "2026-10-05 11:00", "8"), 23.0069, 1e-4);
    near(net("OP", "2026-09-23 22:00", "8"), 9.597, 1e-4);
    near(net("AAVE", "2026-08-22 04:00", "8"), 0.0624, 1e-4);
    near(net("DOGE", "2026-08-22 05:00", "8"), 18.4819, 1e-4);
    let conf = doc["confirmation"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|r| r["trades"].as_u64().unwrap_or(0) > 0)
        .collect::<Vec<_>>();
    assert_eq!(conf.len(), 1);
    assert_eq!(conf[0]["coin"], "AAVE");
    assert_eq!(conf[0]["days"], 180);
    near(conf[0]["pnl"].as_f64().unwrap(), 0.6444, 1e-4);
    assert_eq!(conf[0]["signed_trades"][0]["price_clears_fee"], false);
}

#[test]
fn locked_btc_blob_is_unchanged() {
    let output = Command::new("git")
        .args(["hash-object", "backtest/data/btc_30d.json"])
        .current_dir(repo())
        .output()
        .expect("git hash-object");
    let sha = String::from_utf8_lossy(&output.stdout);
    assert_eq!(sha.trim(), "3d5039d2f1756be144566344aa6a266811b3f6fa");
    let _ = Value::Null;
}
