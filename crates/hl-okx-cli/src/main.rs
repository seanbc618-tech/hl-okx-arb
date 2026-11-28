//! Rust CLI for the HL x OKX paper and backtest program.
//!
//! Public market data only. This binary does not attach API keys, does not
//! send orders, and does not start the live paper loop. New reports go under
//! `paper/reports/rust/` so already-landed Python reports stay untouched.

use anyhow::{bail, Result};
use clap::{Parser, Subcommand};
use hl_okx_core::config::load_config;
use hl_okx_core::expiry::run_expiry_backtest;
use hl_okx_core::intrabar::{self, refuse_fetch_overwrite};
use hl_okx_core::sim::run_backtest;
use hl_okx_core::strategy::{list_strategies, resolve_strategy_name};
use hl_okx_core::stress;
use hl_okx_core::universe_run::run_universe;
use hl_okx_core::venues::cross_sim::run_venue_shortlist;
use hl_okx_core::venues::edge_report::run_edge_search;
use hl_okx_core::venues::scan::run_scan;
use std::path::PathBuf;

#[derive(Parser)]
#[command(
    name = "hl-okx-arb",
    about = "HL-OKX paper/backtest CLI (public data only, Rust)"
)]
struct Cli {
    #[command(subcommand)]
    cmd: Cmd,
}

#[derive(Subcommand)]
enum Cmd {
    /// Print registered strategy plugins. Default remains hl_okx_basis.
    ListStrategies,
    /// Analysis-only public scan. No orders and no keys.
    Scan {
        #[arg(long)]
        reports_dir: Option<PathBuf>,
    },
    /// Hourly-close backtest against an existing cache. Does not rewrite the cache.
    Backtest {
        #[arg(long)]
        strategy: Option<String>,
        #[arg(long, default_value_t = 30)]
        days: i64,
        #[arg(long, default_value = "BTC")]
        coin: String,
        /// Refused. Locked caches are read-only.
        #[arg(long)]
        refresh: bool,
        #[arg(long)]
        left: Option<String>,
        #[arg(long)]
        right: Option<String>,
        #[arg(long)]
        reports_dir: Option<PathBuf>,
    },
    /// Every cached linear pair. Writes under paper/reports/rust, not over MULTI_PAIR.
    BacktestUniverse {
        #[arg(long, default_value_t = 30)]
        days: i64,
        #[arg(long)]
        reports_dir: Option<PathBuf>,
    },
    /// Cross-venue shortlist. Reads xvenue caches. Does not rewrite them.
    BacktestVenues {
        #[arg(long)]
        reports_dir: Option<PathBuf>,
    },
    /// SOL and other liquid coins: hourly-close shortlist plus one public book snapshot.
    /// Does not rewrite locked caches or landed reports. Does not place orders.
    EdgeSearch {
        #[arg(long)]
        reports_dir: Option<PathBuf>,
    },
    /// Alt close-fill stress. Does not rewrite the landed stress report.
    StressAltBasis {
        #[arg(long)]
        reports_dir: Option<PathBuf>,
    },
    /// 1m/5m check from the existing cache. --fetch will not overwrite that cache.
    StressAltIntrabar {
        #[arg(long)]
        fetch: bool,
        #[arg(long)]
        reports_dir: Option<PathBuf>,
    },
    /// Not started. The Python paper loop remains the reference and is not relaunched.
    Paper,
}

fn main() -> Result<()> {
    let cli = Cli::parse();
    let code = match cli.cmd {
        Cmd::ListStrategies => cmd_list(),
        Cmd::Scan { reports_dir } => {
            let cfg = load_config(None)?;
            let doc = run_scan(&cfg, true, reports_dir.as_deref(), None)?;
            let counts = &doc["counts"];
            println!(
                "scan {} beijing {} scanned {} skipped {} basis_clears {} funding_clears {} orders_submitted {}",
                doc["clock"]["utc"].as_str().unwrap_or(""),
                doc["clock"]["beijing"].as_str().unwrap_or(""),
                counts["scanned"],
                counts["skipped"],
                counts["basis_clears"],
                counts["funding_clears"],
                doc["orders_submitted"]
            );
            if let Some(wrote) = doc.get("wrote") {
                println!("wrote {}", wrote["markdown"].as_str().unwrap_or(""));
                println!("wrote {}", wrote["json"].as_str().unwrap_or(""));
            }
            0
        }
        Cmd::Backtest {
            strategy,
            days,
            coin,
            refresh,
            left,
            right,
            reports_dir,
        } => {
            if refresh {
                bail!("refusing --refresh: locked caches are read-only in this port");
            }
            let mut cfg = load_config(None)?;
            let name = resolve_strategy_name(&cfg, strategy.as_deref())?;
            cfg.strategy = name.clone();
            if name.starts_with("cross_venue") {
                let params = cfg.params_mut(&name);
                if let Some(left) = &left {
                    params.insert("left".into(), serde_json::Value::String(left.clone()));
                }
                if let Some(right) = &right {
                    params.insert("right".into(), serde_json::Value::String(right.clone()));
                }
                if !coin.is_empty() {
                    params.insert("coin".into(), serde_json::Value::String(coin.clone()));
                }
            }
            let report = if name == "okx_perp_vs_expiry" {
                run_expiry_backtest(&cfg, reports_dir.as_deref(), true)?
            } else {
                run_backtest(
                    &cfg,
                    Some(&name),
                    days,
                    false,
                    reports_dir.as_deref(),
                    true,
                    &coin,
                )?
            };
            let perf = &report["performance"];
            println!(
                "strategy {} trades {} pnl {} max_dd_pct {} entered {}",
                report["strategy"].as_str().unwrap_or(&name),
                perf["trades"],
                perf["pnl"],
                perf["max_drawdown_pct"],
                perf["entered"]
            );
            if let Some(text) = report.get("conclusion").and_then(|v| v.as_str()) {
                println!("{text}");
            }
            if let Some(wrote) = report.get("_wrote").and_then(|v| v.as_str()) {
                println!("wrote {wrote}");
            }
            0
        }
        Cmd::BacktestUniverse { days, reports_dir } => {
            let cfg = load_config(None)?;
            run_universe(&cfg, days, true, reports_dir.as_deref())?
        }
        Cmd::BacktestVenues { reports_dir } => {
            let cfg = load_config(None)?;
            run_venue_shortlist(&cfg, true, reports_dir.as_deref())?
        }
        Cmd::EdgeSearch { reports_dir } => {
            let cfg = load_config(None)?;
            let doc = run_edge_search(&cfg, true, reports_dir.as_deref())?;
            println!("{}", doc["verdict"].as_str().unwrap_or(""));
            if let Some(wrote) = doc.get("wrote") {
                println!("wrote {}", wrote["markdown"].as_str().unwrap_or(""));
                println!("wrote {}", wrote["json"].as_str().unwrap_or(""));
            }
            0
        }
        Cmd::StressAltBasis { reports_dir } => {
            let cfg = load_config(None)?;
            let doc = stress::build_document(&cfg)?;
            let (md, js) = stress::write_reports(&cfg, &doc, reports_dir.as_deref())?;
            println!("{}", doc["verdict"].as_str().unwrap_or(""));
            println!("wrote {}", md.display());
            println!("wrote {}", js.display());
            0
        }
        Cmd::StressAltIntrabar { fetch, reports_dir } => {
            let cfg = load_config(None)?;
            if fetch {
                refuse_fetch_overwrite(&cfg)?;
            }
            let pack = intrabar::load_pack(&cfg)?;
            let doc = intrabar::build_document(&cfg, &pack)?;
            intrabar::write_reports(&cfg, &doc, reports_dir.as_deref())?;
            println!("spread_measured {}", doc["spread_measured"]);
            println!("{}", doc["stop"].as_str().unwrap_or(""));
            0
        }
        Cmd::Paper => {
            eprintln!("refusing to start a paper process. The Python loop is the reference and this port does not relaunch it. No orders were sent.");
            2
        }
    };
    if code != 0 {
        std::process::exit(code);
    }
    Ok(())
}

fn cmd_list() -> i32 {
    for row in list_strategies() {
        let default = if row.default { " default" } else { "" };
        let directional = if row.directional { " directional" } else { "" };
        println!("{}{default}{directional}", row.name);
        if !row.summary.is_empty() {
            println!("  {}", row.summary);
        }
    }
    0
}
