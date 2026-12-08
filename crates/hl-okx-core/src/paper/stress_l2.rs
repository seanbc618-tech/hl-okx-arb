//! Deterministic adversarial scenarios at the paper engine's L2 input boundary.

use super::{
    acceptance::fixture,
    engine::Engine,
    market::{Market, Markets},
};
use crate::{
    download::report_directory,
    timeutil::{DAY_MS, HOUR_MS},
    types::Level,
    Config,
};
use anyhow::{ensure, Context, Result};
use serde::Serialize;
use serde_json::{json, Value};
use std::{
    fs,
    path::{Path, PathBuf},
};

const START: i64 = 60_000;
const STEP: i64 = 5_000;

#[derive(Debug, Serialize)]
pub struct ScenarioOutcome {
    pub name: &'static str,
    pub passed: bool,
    pub summary: String,
    pub metrics: Value,
}

#[derive(Debug, Serialize)]
pub struct StressL2Report {
    pub ok: bool,
    pub scenarios_passed: usize,
    pub scenarios_total: usize,
    pub report_dir: Option<PathBuf>,
    pub scenarios: Vec<ScenarioOutcome>,
}

fn market(markets: &mut Markets) -> Result<&mut Market> {
    markets.get_mut("BTC").context("missing BTC fixture")
}

fn open(cfg: &Config, start: i64, settlement: Option<i64>) -> Result<Engine> {
    let mut engine = Engine::new(cfg.clone(), None, start)?;
    for ts in [start, start + STEP] {
        let mut frame = fixture(ts, 99.5, 100.);
        market(&mut frame)?.snap.okx_funding_time_ms = settlement;
        engine.step(&frame, ts)?;
        if ts == start {
            ensure!(
                engine.state.portfolio.positions.is_empty(),
                "entered without confirmation"
            );
        }
    }
    ensure!(
        count(&engine, "open", None) == 1,
        "confirmed BTC entry missing"
    );
    Ok(engine)
}

fn count(engine: &Engine, kind: &str, reason: Option<&str>) -> usize {
    engine
        .events
        .iter()
        .filter(|event| {
            event["type"] == kind && reason.is_none_or(|reason| event["reason"] == reason)
        })
        .count()
}

fn rejected(engine: &Engine, reason: &str) -> Result<()> {
    ensure!(
        engine
            .signals
            .last()
            .is_some_and(|(_, d)| d.action == "reject" && d.reason == reason),
        "expected rejection {reason}, got {:?}",
        engine.signals.last().map(|(_, d)| &d.reason)
    );
    Ok(())
}

fn close_to(actual: f64, expected: f64) -> Result<()> {
    ensure!(
        (actual - expected).abs() < 1e-9,
        "expected {expected}, got {actual}"
    );
    Ok(())
}

fn flash(cfg: &Config) -> Result<Value> {
    let mut engine = open(cfg, START, None)?;
    let p = engine
        .state
        .portfolio
        .positions
        .get("BTC")
        .context("missing open BTC")?;
    ensure!(p.direction == "losh", "unexpected basis direction");
    let slip = cfg.fees.min_slip_bps_per_leg / 10_000.;
    let okx_sell = 97. * (1. - slip.max(0.00002));
    let hl_buy = 100. * (1. + slip.max(0.00002));
    let expected = p.qty * ((okx_sell - p.okx_entry_px) + (p.hl_entry_px - hl_buy));
    let ts = START + 2 * STEP;
    engine.step(&fixture(ts, 97., 100.), ts)?;
    let wallet = &engine.state.portfolio;
    ensure!(
        count(&engine, "close", Some("single_trade_loss")) == 1,
        "single-trade stop did not close"
    );
    ensure!(
        wallet.positions.is_empty() && engine.state.residuals.is_empty(),
        "exposure remains after stop"
    );
    close_to(wallet.spread_pnl, expected)?;
    Ok(
        json!({"realized_spread_pnl":wallet.spread_pnl,"expected_spread_pnl":expected,
        "fees_paid":wallet.fees,"realized_net_pnl":wallet.spread_pnl-wallet.fees,
        "open_positions":0,"residuals":0}),
    )
}

fn evaporation(cfg: &Config) -> Result<Value> {
    let mut engine = open(cfg, START, None)?;
    let qty = engine
        .state
        .portfolio
        .positions
        .get("BTC")
        .context("missing open BTC")?
        .qty;
    let ts = START + 2 * STEP;
    let mut frame = fixture(ts, 97., 100.);
    let s = &mut market(&mut frame)?.snap;
    // HL has the smaller top level but fills via deeper asks. OKX rejects the
    // hedge, and HL has no opposite depth for an emergency flatten.
    s.hl_book.asks = vec![
        Level {
            px: 100.002,
            sz_base: qty * 0.25,
        },
        Level {
            px: 100.01,
            sz_base: qty,
        },
    ];
    s.hl_book.bids.clear();
    s.okx_book.bids = vec![Level {
        px: 96.998,
        sz_base: qty * 0.75,
    }];
    engine.step(&frame, ts)?;
    ensure!(
        !engine.state.residuals.is_empty() && engine.state.risk.hard_circuit,
        "residual or circuit missing"
    );
    ensure!(
        count(&engine, "exec", Some("second_leg_unfilled")) == 1,
        "expected hedge-leg rejection"
    );
    let next = ts + STEP;
    let error = engine
        .step(&fixture(next, 99.5, 100.), next)
        .err()
        .context("engine accepted new frame with unresolved exposure")?;
    ensure!(
        error.to_string().contains("unresolved single-leg exposure")
            && count(&engine, "open", None) == 1,
        "entry not blocked"
    );
    Ok(
        json!({"residual_fills":engine.state.residuals.len(),"hard_circuit":true,"subsequent_entries":0}),
    )
}

fn depeg(cfg: &Config) -> Result<Value> {
    let mut flat = Engine::new(cfg.clone(), None, START)?;
    let mut held = open(cfg, START, None)?;
    let mut equities = Vec::new();
    for (i, fx) in [1.005, 0.995].into_iter().enumerate() {
        let ts = START + (i as i64 + 2) * STEP;
        let mut frame = fixture(ts, 99.5, 100.);
        let m = market(&mut frame)?;
        m.snap.usdc_usdt_mid = Some(fx);
        let (bid, ask) = (m.snap.okx_bid, m.snap.hl_ask);
        flat.step(&frame, ts)?;
        rejected(&flat, "usdc_usdt_halt")?;
        held.step(&frame, ts)?;
        let w = &held.state.portfolio;
        let p = w
            .positions
            .get("BTC")
            .context("position did not remain open for FX mark")?;
        let expected = w.okx_usdt
            + fx * w.hl_usdc
            + p.qty * ((bid - p.okx_entry_px) + fx * (p.hl_entry_px - ask));
        let equity = held.equity(&frame).context("FX equity unavailable")?;
        close_to(equity, expected)?;
        equities.push(equity);
    }
    ensure!(count(&flat, "open", None) == 0, "FX halt allowed entry");
    Ok(
        json!({"entry_rejections":2,"open_positions_marked":1,"equity_at_fx_1_005":equities.first(),
        "equity_at_fx_0_995":equities.last()}),
    )
}

fn stale_and_divergent(cfg: &Config) -> Result<Value> {
    let mut engine = Engine::new(cfg.clone(), None, START)?;
    for (index, reason) in [
        "okx_book_stale",
        "hl_book_stale",
        "okx_mark_mid_diverge",
        "hl_mark_mid_diverge",
    ]
    .into_iter()
    .enumerate()
    {
        let ts = START + index as i64 * 2 * STEP;
        engine.step(&fixture(ts, 99.5, 100.), ts)?;
        ensure!(
            count(&engine, "open", None) == 0,
            "confirmation survived a rejected frame"
        );
        let ts = ts + STEP;
        let mut frame = fixture(ts, 99.5, 100.);
        let s = &mut market(&mut frame)?.snap;
        match reason {
            "okx_book_stale" => {
                s.okx_book.ts_ms = Some(ts - 5001);
                s.okx_book.request_sent_ms = Some(ts - 5001);
            }
            "hl_book_stale" => {
                s.hl_book.ts_ms = Some(ts - 5001);
                s.hl_book.request_sent_ms = Some(ts - 5001);
            }
            "okx_mark_mid_diverge" => s.okx_mark = Some(s.okx_mid * 1.002),
            _ => s.hl_mark = Some(s.hl_mid * 1.002),
        }
        engine.step(&frame, ts)?;
        rejected(&engine, reason)?;
    }
    let ts = START + 8 * STEP;
    engine.step(&fixture(ts, 99.5, 100.), ts)?;
    ensure!(
        count(&engine, "open", None) == 0,
        "last rejection did not reset confirmation"
    );
    engine.step(&fixture(ts + STEP, 99.5, 100.), ts + STEP)?;
    ensure!(
        count(&engine, "open", None) == 1,
        "fresh reconfirmation did not open"
    );
    Ok(json!({"rejections":4,"false_entries":0,"fresh_entries":1}))
}

fn funding(cfg: &Config) -> Result<Value> {
    let mut flat = Engine::new(cfg.clone(), None, START)?;
    for ts in [START, START + STEP] {
        let mut frame = fixture(ts, 99.5, 100.);
        market(&mut frame)?.snap.okx_interval_hours = Some(4.);
        flat.step(&frame, ts)?;
        rejected(&flat, "okx_accelerated_funding_interval")?;
    }
    ensure!(
        count(&flat, "open", None) == 0,
        "accelerated funding allowed entry"
    );

    let boundary = 8 * HOUR_MS;
    let mut engine = open(cfg, boundary - 100_000, Some(boundary))?;
    let qty = engine
        .state
        .portfolio
        .positions
        .get("BTC")
        .context("missing funding position")?
        .qty;
    let ts = boundary + 1_000;
    engine.step(&fixture(ts, 100., 100.), ts)?;
    ensure!(
        engine.state.portfolio.positions.is_empty()
            && count(&engine, "close", None) == 1
            && engine.state.pending_okx_len() == 1
            && engine.state.pending_hl_len() == 1,
        "exit did not preserve both pending settlements"
    );
    close_to(engine.state.portfolio.funding, 0.)?;
    for now in [ts + STEP, ts + 2 * STEP] {
        let mut frame = fixture(now, 100., 100.);
        let m = market(&mut frame)?;
        m.settled_okx.insert(boundary, 0.0001);
        m.settled_hl.insert(boundary, 0.0004);
        engine.step(&frame, now)?;
    }
    close_to(
        engine.state.portfolio.funding,
        qty * 100. * (0.0004 - 0.0001),
    )?;
    ensure!(
        count(&engine, "funding_okx", None) == 1
            && count(&engine, "funding_hl", None) == 1
            && engine.state.pending_okx_len() == 0
            && engine.state.pending_hl_len() == 0,
        "settlement missing or duplicated"
    );

    let mut expired = open(cfg, boundary - 100_000, Some(boundary))?;
    expired.step(&fixture(ts, 100., 100.), ts)?;
    ensure!(
        expired.state.pending_okx_len() == 1,
        "no pending OKX payment to expire"
    );
    let now = boundary + 7 * DAY_MS + STEP;
    expired.step(&fixture(now, 100., 100.), now)?;
    let okx_gaps = expired
        .events
        .iter()
        .filter(|ev| {
            ev["type"] == "funding_gap"
                && ev["venue"] == "okx"
                && ev["reason"] == "settlement_history_expired"
        })
        .count();
    ensure!(
        okx_gaps == 1 && expired.state.pending_okx_len() == 0,
        "overdue OKX funding not cleared"
    );
    close_to(expired.state.portfolio.funding, 0.)?;
    Ok(
        json!({"accelerated_rejections":2,"okx_settlements":1,"hl_settlements":1,
        "funding_settled":engine.state.portfolio.funding,"expired_okx_gaps":okx_gaps,"pending_okx_after_expiry":0}),
    )
}

fn circuits(cfg: &Config) -> Result<Value> {
    let bjt_midnight = 16 * HOUR_MS;
    let start = bjt_midnight - 60_000;
    let mut engine = Engine::new(cfg.clone(), None, start)?;
    engine.step(&fixture(start, 100., 100.), start)?;
    let ts = start + STEP;
    let mut shock = fixture(ts, 100., 100.);
    market(&mut shock)?.snap.usdc_usdt_mid = Some(0.89);
    engine.step(&shock, ts)?;
    ensure!(
        count(&engine, "soft_circuit", None) == 1
            && count(&engine, "hard_circuit_daily_loss", None) == 1,
        "daily loss and drawdown shock did not trigger both circuits"
    );
    let equity = engine.equity(&shock).context("missing shocked equity")?;
    let day_before = engine.state.risk.day_key.clone();
    for boundary in [bjt_midnight, DAY_MS] {
        for now in [boundary + 60_000, boundary + 60_000 + STEP] {
            engine.step(&fixture(now, 99.5, 100.), now)?;
            ensure!(
                engine.state.risk.soft_circuit
                    && engine.state.risk.hard_circuit
                    && !engine.state.risk.can_open().0,
                "circuits reset at midnight"
            );
        }
    }
    ensure!(
        engine.state.risk.day_key != day_before
            && count(&engine, "open", None) == 0
            && engine.state.portfolio.positions.is_empty(),
        "rollover missing or circuits allowed entry"
    );
    Ok(
        json!({"shock_equity":equity,"drawdown_pct":100. * (cfg.capital_usd-equity)/cfg.capital_usd,
        "soft_circuit":true,"hard_circuit":true,"hard_reason":engine.state.risk.hard_reason,
        "day_before":day_before,"day_after":engine.state.risk.day_key,"entries_after_midnight":0}),
    )
}

pub fn run_stress_l2(cfg: &Config, reports_dir: Option<&Path>) -> Result<StressL2Report> {
    let mut cfg = cfg.clone();
    cfg.strategy = "hl_okx_basis".into();
    type Scenario = (&'static str, &'static str, fn(&Config) -> Result<Value>);
    let scenarios: [Scenario; 6] = [
        ("flash_basis_blowout_single_trade_stop", "Flash blowout closed at the single-trade stop with reconciled loss.", flash),
        ("liquidity_evaporation_residual_and_hard_circuit", "Failed hedge and flatten left a residual and blocked further execution.", evaporation),
        ("fx_depeg_storm_blocks_entry_and_marks_open", "Both FX deviations blocked entry while the open hedge remained markable.", depeg),
        ("stale_book_and_mark_mid_divergence_storm", "Both venues rejected stale and divergent snapshots and required fresh reconfirmation.", stale_and_divergent),
        ("funding_storm_accelerated_interval_delayed_and_expiry", "Accelerated funding blocked entry, delayed rates settled once, and overdue funding expired.", funding),
        ("daily_loss_and_drawdown_sticky_circuits_across_midnight", "Both circuits stayed latched across Beijing and UTC midnight.", circuits),
    ];
    let scenarios: Vec<_> = scenarios
        .into_iter()
        .map(|(name, summary, run)| match run(&cfg) {
            Ok(metrics) => ScenarioOutcome {
                name,
                passed: true,
                summary: summary.into(),
                metrics,
            },
            Err(error) => ScenarioOutcome {
                name,
                passed: false,
                summary: format!("{error:#}"),
                metrics: json!({}),
            },
        })
        .collect();
    let scenarios_passed = scenarios.iter().filter(|scenario| scenario.passed).count();
    let report = StressL2Report {
        ok: scenarios_passed == scenarios.len(),
        scenarios_passed,
        scenarios_total: scenarios.len(),
        report_dir: reports_dir.map(report_directory).transpose()?,
        scenarios,
    };
    if let Some(dir) = &report.report_dir {
        crate::download::write_new_json(
            &dir.join("stress_l2.json"),
            &serde_json::to_value(&report)?,
        )?;
        let mut md = String::from(
            "# Offline L2 stress suite\n\n| Scenario | Result | Summary |\n|---|---|---|\n",
        );
        use std::fmt::Write as _;
        for scenario in &report.scenarios {
            writeln!(
                md,
                "| {} | {} | {} |",
                scenario.name,
                if scenario.passed { "PASS" } else { "FAIL" },
                scenario.summary.replace('|', "\\|").replace('\n', " ")
            )?;
        }
        fs::write(dir.join("stress_l2.md"), md)?;
    }
    Ok(report)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn all_scenarios_pass_and_write_reports() -> Result<()> {
        let parent = report_directory(&std::env::temp_dir())?;
        let result = (|| {
            let cfg = crate::config::load_config(None)?;
            let report = run_stress_l2(&cfg, Some(&parent))?;
            assert!(report.ok, "{:?}", report.scenarios);
            assert_eq!((report.scenarios_passed, report.scenarios_total), (6, 6));
            let folder = report.report_dir.context("missing report directory")?;
            let saved: Value = serde_json::from_slice(&fs::read(folder.join("stress_l2.json"))?)?;
            assert_eq!(saved["scenarios_passed"], 6);
            assert_eq!(
                fs::read_to_string(folder.join("stress_l2.md"))?
                    .matches("| PASS |")
                    .count(),
                6
            );
            Ok(())
        })();
        fs::remove_dir_all(parent)?;
        result
    }
}
