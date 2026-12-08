//! Read-only diagnostics for the effective paper configuration.

use crate::{
    config::{active_coins, load_config},
    risk::{assert_shared_caps, effective_leverage, round_trip_hurdle_bps, taker_leg_bps},
    strategy::known_names,
    universe::{is_banned_from_cfg, same_underlying_ok},
};
use anyhow::Result;
use serde::Serialize;
use std::path::{Path, PathBuf};

#[derive(Debug, Serialize)]
pub struct CheckItem {
    pub name: &'static str,
    pub ok: bool,
    pub detail: String,
}

#[derive(Debug, Serialize)]
pub struct ConfigCheckReport {
    pub ok: bool,
    pub config_path: PathBuf,
    pub strategy: String,
    pub enabled_coins: Vec<String>,
    pub checks: Vec<CheckItem>,
    pub issues: Vec<String>,
}

type Failures = Vec<String>;

fn require(failures: &mut Failures, valid: bool, detail: impl Into<String>) {
    if !valid {
        failures.push(detail.into());
    }
}

fn finish(report: &mut ConfigCheckReport, name: &'static str, failures: &[String]) {
    report
        .issues
        .extend(failures.iter().map(|f| format!("{name}: {f}")));
    report.checks.push(CheckItem {
        name,
        ok: failures.is_empty(),
        detail: if failures.is_empty() {
            "passed".into()
        } else {
            failures.join("; ")
        },
    });
}

pub fn check_config(path: Option<&Path>) -> Result<ConfigCheckReport> {
    let cfg = load_config(path)?;
    let mut report = ConfigCheckReport {
        ok: false,
        config_path: cfg.config_path.clone(),
        strategy: cfg.strategy.clone(),
        enabled_coins: active_coins(&cfg),
        checks: Vec::new(),
        issues: Vec::new(),
    };
    let risk = &cfg.risk;
    let fees = &cfg.fees;
    let mut shared = Failures::new();
    let shared_error = assert_shared_caps(&cfg)
        .err()
        .map(|error| error.to_string());
    if let Some(error) = &shared_error {
        shared.push(error.clone());
    }
    for (field, value) in [
        ("soft_drawdown_pct", risk.soft_drawdown_pct),
        ("hard_drawdown_pct", risk.hard_drawdown_pct),
        ("daily_loss_pct", risk.daily_loss_pct),
        (
            "single_trade_loss_pct_of_capital",
            risk.single_trade_loss_pct_of_capital,
        ),
        ("max_hold_hours", risk.max_hold_hours),
        ("hard_hold_hours", risk.hard_hold_hours),
    ] {
        require(
            &mut shared,
            value.is_finite() && value > 0.0,
            format!("{field} must be finite and positive (got {value})"),
        );
    }
    finish(&mut report, "shared_risk_caps", &shared);

    let mut capital = Failures::new();
    for (valid, detail) in [
        (
            cfg.capital_usd.is_finite() && cfg.capital_usd > 0.0,
            "capital_usd must be finite and positive",
        ),
        (
            cfg.leverage.is_finite()
                && cfg.leverage_cap.is_finite()
                && cfg.leverage > 0.0
                && cfg.leverage <= cfg.leverage_cap,
            "require 0 < leverage <= leverage_cap, both finite",
        ),
        (
            risk.mmr_buffer_multiple.is_finite() && risk.mmr_buffer_multiple >= 3.0,
            "mmr_buffer_multiple must be at least 3",
        ),
        (
            risk.max_concurrent_symbols >= 1,
            "max_concurrent_symbols must be at least 1",
        ),
        (
            cfg.margin_mode == "isolated",
            "margin_mode must be isolated",
        ),
    ] {
        require(&mut capital, valid, detail);
    }
    finish(&mut report, "capital_and_margin", &capital);

    let mut costs = Failures::new();
    let (taker, slip) = taker_leg_bps(&cfg);
    for (field, value, floor) in [
        ("okx_taker_bps", fees.okx_taker_bps, 5.0),
        ("hl_taker_bps", fees.hl_taker_bps, 4.5),
        ("major_slip_buffer_bps", fees.major_slip_buffer_bps, 8.0),
        ("alt_slip_buffer_bps", fees.alt_slip_buffer_bps, 16.0),
        (
            "major_entry_threshold_bps",
            fees.major_entry_threshold_bps,
            32.0,
        ),
        (
            "alt_entry_threshold_bps",
            fees.alt_entry_threshold_bps,
            40.0,
        ),
        ("major funding hurdle", taker + slip, 27.0),
    ] {
        require(
            &mut costs,
            value.is_finite() && value >= floor,
            format!("{field} must be finite and at least {floor} bps (got {value})"),
        );
    }
    finish(&mut report, "fee_and_entry_floors", &costs);

    let mut timing = Failures::new();
    for (field, value, max) in [
        ("quote_freshness_ms", risk.quote_freshness_ms, 5000),
        ("book_stale_ms", risk.book_stale_ms, 5000),
        (
            "second_leg_send_deadline_ms",
            risk.second_leg_send_deadline_ms,
            2000,
        ),
        (
            "second_leg_fill_deadline_ms",
            risk.second_leg_fill_deadline_ms,
            3000,
        ),
        ("confirm_max_gap_ms", risk.confirm_max_gap_ms, 15000),
    ] {
        require(
            &mut timing,
            (1..=max).contains(&value),
            format!("{field} must be within 1..={max} ms (got {value})"),
        );
    }
    for (field, value, max) in [
        (
            "mark_mid_diverge_halt_bps",
            risk.mark_mid_diverge_halt_bps,
            15.0,
        ),
        ("usdc_usdt_halt_bps", risk.usdc_usdt_halt_bps, 30.0),
    ] {
        require(
            &mut timing,
            (0.0..=max).contains(&value),
            format!("{field} must be within 0..={max} bps (got {value})"),
        );
    }
    require(
        &mut timing,
        (1..=risk.confirm_max_gap_ms).contains(&risk.confirm_min_gap_ms),
        "confirm_min_gap_ms must be positive and at most confirm_max_gap_ms",
    );
    require(
        &mut timing,
        risk.confirm_snapshots >= 2,
        "confirm_snapshots must be at least 2",
    );
    require(
        &mut timing,
        risk.hl_meta_refresh_ms > 0,
        "hl_meta_refresh_ms must be positive",
    );
    finish(&mut report, "timing_and_freshness", &timing);

    let mut blacklist = Failures::new();
    require(
        &mut blacklist,
        cfg.blacklist
            .prefixes
            .iter()
            .any(|prefix| !prefix.is_empty() && "SKHYNIX".starts_with(prefix.as_str())),
        "required SKHYNIX prefix family is not blocked",
    );
    for probe in ["SKHYNIX", "SKHYNIXPROBE", "skhx", "skhy"] {
        require(
            &mut blacklist,
            is_banned_from_cfg(probe, &cfg),
            format!("required blacklist probe {probe} is allowed"),
        );
    }
    for symbol in report.enabled_coins.iter().map(String::as_str).chain(
        cfg.specs
            .iter()
            .flat_map(|(coin, spec)| [coin.as_str(), &spec.okx_inst_id, &spec.hl_coin]),
    ) {
        require(
            &mut blacklist,
            !is_banned_from_cfg(symbol, &cfg),
            format!("configured symbol {symbol} is blacklisted"),
        );
    }
    blacklist.sort();
    blacklist.dedup();
    finish(&mut report, "blacklist_integrity", &blacklist);

    let mut specs = Failures::new();
    for coin in &report.enabled_coins {
        require(
            &mut specs,
            cfg.specs.contains_key(coin),
            format!("missing symbol spec for {coin}"),
        );
    }
    for (coin, spec) in &cfg.specs {
        require(
            &mut specs,
            !coin.trim().is_empty()
                && same_underlying_ok(&spec.okx_inst_id, &spec.hl_coin, coin, &cfg),
            format!("{coin}: OKX and HL symbols must match the expected underlying"),
        );
        for (field, value) in [
            ("okx_ct_val", spec.okx_ct_val),
            ("okx_min_sz_contracts", spec.okx_min_sz_contracts),
            ("min_base", spec.min_base),
        ]
        .into_iter()
        .chain(
            spec.enforce_2bps_depth_multiple
                .map(|v| ("enforce_2bps_depth_multiple", v)),
        ) {
            require(
                &mut specs,
                value.is_finite() && value > 0.0,
                format!("{coin}.{field} must be finite and positive (got {value})"),
            );
        }
        require(
            &mut specs,
            spec.hl_sz_decimals >= 0,
            format!("{coin}.hl_sz_decimals must be non-negative"),
        );
    }
    finish(&mut report, "symbol_specs_and_underlying", &specs);

    let mut strategies = Failures::new();
    let names = known_names();
    require(
        &mut strategies,
        names.contains(&cfg.strategy.as_str())
            && matches!(
                cfg.strategy.as_str(),
                "hl_okx_basis" | "funding_carry" | "patient_funding_carry"
            ),
        format!("{} is not a registered paper strategy", cfg.strategy),
    );
    for (name, params) in &cfg.strategy_params {
        require(
            &mut strategies,
            names.contains(&name.as_str()),
            format!("unknown strategy_params entry {name}"),
        );
        for error in [
            round_trip_hurdle_bps(&cfg, Some(params)),
            effective_leverage(&cfg, Some(params)),
        ]
        .into_iter()
        .filter_map(|result| result.err())
        {
            let error = error.to_string();
            // Both helpers re-run the shared validation. Report that failure once.
            if shared_error.as_ref() != Some(&error) {
                strategies.push(format!("{name}: {error}"));
            }
        }
    }
    finish(&mut report, "strategy_registry", &strategies);

    report.ok = report.issues.is_empty();
    Ok(report)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    #[test]
    fn default_configuration_passes_all_checks() -> Result<()> {
        let report = check_config(None)?;
        assert!(report.ok, "{:?}", report.issues);
        assert!(report.issues.is_empty());
        assert_eq!(report.checks.len(), 7);
        Ok(())
    }

    #[test]
    fn tampered_configuration_reports_each_failed_check() -> Result<()> {
        let dir = crate::download::report_directory(&std::env::temp_dir())?;
        struct Cleanup(PathBuf);
        impl Drop for Cleanup {
            fn drop(&mut self) {
                fs::remove_dir_all(&self.0).expect("remove config check test directory");
            }
        }
        let cleanup = Cleanup(dir);
        let path = cleanup.0.join("config.yaml");
        let original = fs::read_to_string(load_config(None)?.config_path)?;
        let cases: &[(&str, &str, &[&str])] = &[
            (
                "leverage: 2",
                "leverage: 4",
                &["shared_risk_caps", "capital_and_margin"],
            ),
            (
                "major_entry_threshold_bps: 32.0",
                "major_entry_threshold_bps: 20.0",
                &["fee_and_entry_floors"],
            ),
            (
                "quote_freshness_ms: 5000",
                "quote_freshness_ms: 10000",
                &["timing_and_freshness"],
            ),
            ("    - SKHX\n", "", &["blacklist_integrity"]),
            (
                "    - SKHYNIX\n
specs:",
                "    - SKHYNIXPROBE\n
specs:",
                &["blacklist_integrity"],
            ),
            (
                "secondaries: []",
                "secondaries: [SKHYNIX]",
                &["blacklist_integrity", "symbol_specs_and_underlying"],
            ),
            (
                "  funding_carry:\n",
                "  funding_carry:\n    use_maker: true\n",
                &["shared_risk_caps"],
            ),
            (
                "hl_coin: BTC",
                "hl_coin: ETH",
                &["symbol_specs_and_underlying"],
            ),
            ("  grid:\n", "  unknown_plugin:\n", &["strategy_registry"]),
        ];
        let mut combined = original.clone();
        for (from, to, expected) in cases {
            assert!(original.contains(from), "missing fixture field {from}");
            fs::write(&path, original.replacen(from, to, 1))?;
            let report = check_config(Some(&path))?;
            let failed: Vec<_> = report
                .checks
                .iter()
                .filter(|c| !c.ok)
                .map(|c| c.name)
                .collect();
            assert!(!report.ok);
            assert_eq!(failed, *expected, "{:?}", report.issues);
            assert_eq!(report.checks.len(), 7);
            combined = combined.replacen(from, to, 1);
        }
        fs::write(&path, combined)?;
        assert_eq!(
            check_config(Some(&path))?
                .checks
                .iter()
                .filter(|c| !c.ok)
                .count(),
            7
        );
        Ok(())
    }
}
