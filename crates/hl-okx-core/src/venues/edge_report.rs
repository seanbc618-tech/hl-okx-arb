//! Dated search report. Close-to-close rows and book rows stay in separate
//! tables. A close is never described as a book.

use anyhow::Result;
use serde_json::{json, Value};
use std::fs;
use std::path::Path;

use super::books::fetch_and_score;
use super::liquid::{extension_report_name, run_liquid_closes, EXTENSION_COINS};
use super::paths::{assert_safe_report_path, rust_reports_dir};
use crate::config::Config;
use crate::risk::assert_shared_caps;
use crate::sim::json_f64;
use crate::timeutil::{clocks, scan_stamp};

fn cell_num(v: Option<&Value>, nd: usize) -> String {
    match v.and_then(json_f64) {
        Some(x) => format!("{x:.prec$}", prec = nd),
        None => "unknown".into(),
    }
}

fn cell_any(v: Option<&Value>) -> String {
    match v {
        None | Some(Value::Null) => "unknown".into(),
        Some(Value::Bool(b)) => {
            if *b {
                "yes".into()
            } else {
                "no".into()
            }
        }
        Some(other) => match json_f64(other) {
            Some(x) => format!("{x:.4}"),
            None => other.as_str().unwrap_or("").to_string(),
        },
    }
}

fn verdict(closes: &Value, books: &Value) -> String {
    let book_rows = books.get("rows").and_then(|v| v.as_array());
    let locked = books.get("locked_hl_okx_rows").and_then(|v| v.as_array());
    let flag = |rows: Option<&Vec<Value>>, field: &str| -> usize {
        rows.map(|rows| {
            rows.iter()
                .filter(|r| r.get(field).and_then(|v| v.as_bool()) == Some(true))
                .count()
        })
        .unwrap_or(0)
    };
    let book_clears = flag(book_rows, "clears_shared_notional");
    let locked_clears = flag(locked, "clears_shared_notional");
    let price_above = book_rows
        .map(|rows| {
            rows.iter()
                .filter(|r| {
                    let edge = r.get("best_fillable_edge_bps").and_then(json_f64);
                    let hurdle = r.get("hurdle_bps").and_then(json_f64);
                    let volume_ok = r
                        .get("volume_supports_shared_notional")
                        .and_then(|v| v.as_bool())
                        .unwrap_or(true);
                    match (edge, hurdle) {
                        (Some(edge), Some(hurdle)) => edge + 1e-9 >= hurdle && !volume_ok,
                        _ => false,
                    }
                })
                .count()
        })
        .unwrap_or(0);
    let mut positive = Vec::new();
    if let Some(rows) = closes.get("rows").and_then(|v| v.as_array()) {
        for row in rows {
            let pnl = row.get("pnl").and_then(json_f64).unwrap_or(0.0);
            let trades = row.get("trades").and_then(|v| v.as_u64()).unwrap_or(0);
            if pnl > 0.0 && trades > 0 {
                positive.push(format!(
                    "{} {} {}/{} pnl {} USD on {} next-hour close trades (hurdle {} bps, max absolute close {} bps)",
                    row["strategy"].as_str().unwrap_or(""),
                    row["coin"].as_str().unwrap_or(""),
                    row["left"].as_str().unwrap_or(""),
                    row["right"].as_str().unwrap_or(""),
                    cell_num(row.get("pnl"), 4),
                    trades,
                    cell_num(row.get("hurdle_bps"), 2),
                    cell_num(row.get("max_abs_spread_bps"), 4),
                ));
            }
        }
    }
    let mut text = format!(
        "Public-book rows that filled the shared notional at or above that pair's own hurdle: {book_clears}. Locked Hyperliquid+OKX book rows that cleared 32/40 and the existing depth rule: {locked_clears}. "
    );
    if price_above > 0 {
        text.push_str(&format!(
            "{price_above} book rows had a walked bid/ask edge at or above the hurdle, but a published 24h volume below the shared notional, so they are not counted as fills. "
        ));
    }
    if positive.is_empty() {
        text.push_str(
            "No close-to-close sample finished with positive PnL after its own all-in cost. ",
        );
    } else {
        text.push_str(&format!(
            "Close-to-close samples with positive PnL after costs, which are not books: {}. ",
            positive.join("; ")
        ));
    }
    text.push_str("This is not a 30% annualized result. The locked Hyperliquid+OKX 32/40 and 27 bp gates were not lowered.");
    text
}

fn close_table(closes: &Value) -> String {
    let mut lines = vec![
        "| strategy | coin | pair | status | hurdle | bars | max abs close bps | distance | close hours >= hurdle | max next funding bps | trades | clears | pnl |".into(),
        "| --- | --- | --- | --- | --- | --- | --- | --- | --- | --- | --- | --- | --- |".into(),
    ];
    if let Some(rows) = closes.get("rows").and_then(|v| v.as_array()) {
        for row in rows {
            if row["status"] != "ran" {
                lines.push(format!(
                    "| {} | {} | {}/{} | {} |  |  |  |  |  |  |  |  | {} |",
                    row["strategy"].as_str().unwrap_or(""),
                    row["coin"].as_str().unwrap_or(""),
                    row["left"].as_str().unwrap_or(""),
                    row["right"].as_str().unwrap_or(""),
                    row["status"].as_str().unwrap_or(""),
                    row.get("skip_reason")
                        .and_then(|v| v.as_str())
                        .unwrap_or("")
                ));
                continue;
            }
            lines.push(format!(
                "| {} | {} | {}/{} | ran | {} | {} | {} | {} | {} | {} | {} | {} | {} |",
                row["strategy"].as_str().unwrap_or(""),
                row["coin"].as_str().unwrap_or(""),
                row["left"].as_str().unwrap_or(""),
                row["right"].as_str().unwrap_or(""),
                cell_num(row.get("hurdle_bps"), 2),
                cell_any(row.get("bars")),
                cell_num(row.get("max_abs_spread_bps"), 4),
                cell_num(row.get("distance_to_hurdle_bps"), 4),
                cell_any(row.get("hours_ge_hurdle")),
                cell_num(row.get("max_known_edge_bps"), 4),
                cell_any(row.get("trades")),
                cell_any(row.get("fills_clearing_all_in_cost")),
                cell_num(row.get("pnl"), 4),
            ));
        }
    }
    lines.join("\n")
}

fn book_table(rows: Option<&Vec<Value>>) -> String {
    let mut lines = vec![
        "| coin | pair | status | hurdle | best fillable bps | top of book bps | distance | fillable | 24h vol L | 24h vol R | volume ok | clears | freshness | bid/ask levels L | bid/ask levels R |".into(),
        "| --- | --- | --- | --- | --- | --- | --- | --- | --- | --- | --- | --- | --- | --- | --- |".into(),
    ];
    if let Some(rows) = rows {
        for row in rows {
            if row["status"] != "scored" {
                lines.push(format!(
                    "| {} | {} | {} | {} |  |  |  |  |  |  |  | no |  |  | {} |",
                    row["coin"].as_str().unwrap_or(""),
                    row["pair"].as_str().unwrap_or(""),
                    row["status"].as_str().unwrap_or(""),
                    cell_num(row.get("hurdle_bps"), 2),
                    row.get("skip_reason")
                        .and_then(|v| v.as_str())
                        .unwrap_or("")
                ));
                continue;
            }
            let fillable = row["buy_left_fillable"].as_bool().unwrap_or(false)
                || row["buy_right_fillable"].as_bool().unwrap_or(false);
            let ll = &row["left_levels"];
            let rl = &row["right_levels"];
            lines.push(format!(
                "| {} | {} | scored | {} | {} | {} | {} | {} | {} | {} | {} | {} | {} | {}/{} | {}/{} |",
                row["coin"].as_str().unwrap_or(""),
                row["pair"].as_str().unwrap_or(""),
                cell_num(row.get("hurdle_bps"), 2),
                cell_num(row.get("best_fillable_edge_bps"), 4),
                cell_num(row.get("top_of_book_edge_bps"), 4),
                cell_num(row.get("distance_to_hurdle_bps"), 4),
                if fillable { "yes" } else { "no" },
                cell_num(row.get("quote_volume_24h_left"), 2),
                cell_num(row.get("quote_volume_24h_right"), 2),
                cell_any(row.get("volume_supports_shared_notional")),
                cell_any(row.get("clears_shared_notional")),
                row["freshness"].as_str().unwrap_or(""),
                ll.get("bids")
                    .map(|v| v.to_string())
                    .unwrap_or_else(|| "?".into()),
                ll.get("asks")
                    .map(|v| v.to_string())
                    .unwrap_or_else(|| "?".into()),
                rl.get("bids")
                    .map(|v| v.to_string())
                    .unwrap_or_else(|| "?".into()),
                rl.get("asks")
                    .map(|v| v.to_string())
                    .unwrap_or_else(|| "?".into()),
            ));
        }
    }
    lines.join("\n")
}

pub fn render_edge_markdown(doc: &Value) -> String {
    let clock = &doc["clock"];
    let closes = &doc["closes"];
    let books = &doc["books"];
    let mut text = String::new();
    text.push_str(&format!(
        "# Cross-venue edge search {}\n\n",
        clock["utc"].as_str().unwrap_or("")
    ));
    text.push_str(&format!(
        "Beijing {}. Generated by `cargo run -- edge-search`. This file is the measurement. It is not a live order and not a paper restart.\n\n",
        clock["beijing"].as_str().unwrap_or("")
    ));
    text.push_str(&format!(
        "## Verdict\n\n{}\n\n",
        doc["verdict"].as_str().unwrap_or("")
    ));
    text.push_str("## What was measured\n\n");
    text.push_str("- Close-to-close: public hourly USD closes for SOL, XRP, DOGE, LINK, LTC, ADA, DOT, AVAX, SUI, NEAR, BNB, ARB, OP, AAVE, and HYPE, over the same window as the existing xvenue caches (2026-10-29 through 2026-11-28 UTC, candles with `ts <` window end). A simulated fill is the next hour's USD close after the signal. Kraken USDT/USD and USDC/USD hourly closes already on disk were reused. Hours missing that FX print were dropped. They were not forward-filled and were not set to 1.0.\n");
    text.push_str("- Each of those pairs uses its own entry hurdle `2*(taker_a+taker_b)+4*1+2` bps. The cost charged on a fill is that hurdle minus the 2 bp entry buffer. Maker fees were not used. Hyperliquid+OKX was refused by `cross_venue_basis` and `cross_venue_funding`. The 32/40 basis gates and the 27 bp funding gate were not copied onto these pairs and were not lowered.\n");
    text.push_str("- Funding on a close-to-close row scores only the next already-printed settlement inside the hold. A missing rate stays missing. A positive rate means longs pay shorts. The rolling 24h sum is hindsight and is not a fill.\n");
    text.push_str("- Books: one public bid/ask read, in this process, for BTC, ETH, and the extension coins. Venues: OKX, Bitget, Gate, Hyperliquid `l2Book`, Kraken futures order book, dYdX indexer order book. No API key and no auth header. Bybit and Binance were probed and not scored.\n");
    text.push_str("- A book row clears only when the walk of asks (buy) and bids (sell) fills the shared per-venue notional, that edge is at least the pair's own entry hurdle, and, when the venue publishes a 24h quote volume, that volume is at least the shared notional. A missing volume is not a zero and does not by itself block the row. The 4x1 bp slip and the 2 bp buffer stay inside the hurdle. Top-of-book edge is reported and is not a shared-notional fill. Hyperliquid's public book is 20 levels; if those levels cannot fill the notional, the row does not clear. dYdX indexer hourly closes are not the bid or the ask.\n");
    text.push_str("- Locked Hyperliquid+OKX books, when both sides were read, are scored against 32 bps for BTC, ETH, and SOL and 40 bps otherwise, plus the existing depth-within-2-bps rule (2x, and 3x for SOL). That check is not a `cross_venue_*` plugin entry.\n");
    text.push_str(&format!(
        "- Shared risk from the loaded config: capital {} USD, leverage {} , leverage cap {} , isolated, soft {}% , hard {}% , daily {}% , single-trade {}% of capital. A strategy parameter cannot raise these. Orders submitted: false.\n\n",
        doc["shared_risk"]["capital_usd"],
        doc["shared_risk"]["leverage"],
        doc["shared_risk"]["leverage_cap"],
        doc["shared_risk"]["soft_drawdown_pct"],
        doc["shared_risk"]["hard_drawdown_pct"],
        doc["shared_risk"]["daily_loss_pct"],
        doc["shared_risk"]["single_trade_loss_pct_of_capital"],
    ));
    text.push_str("The earlier finding stands: current public Hyperliquid+OKX hourly OHLC plus funding does not support a reliable tradeable edge or 30% annualized under the locked 32/40 and settlement-aligned 27 bp gates. This search did not rerun that pair through the cross-venue plugins and did not rewrite `btc_30d.json`, the other `*_30d` / `*_90d` / `*_180d` caches, `btc_30d_refresh.json`, the existing `backtest/data/xvenue` BTC and ETH files, `fx_usdtusd.json`, `fx_usdcusd.json`, or the landed `paper/reports` files.\n\n");
    text.push_str("## Close-to-close\n\n");
    text.push_str(&format!(
        "Rows ran: {}. Missing or skipped: {}. Max absolute hourly close spread across ran basis rows: {} bps. Max next-settlement funding edge across ran funding rows: {} bps. Both are before comparing with each row's own hurdle; the distance column is hurdle minus the number that strategy scores (close spread for basis, next settlement for funding).\n\n",
        closes["ran"],
        closes["missing_or_skipped"],
        cell_num(closes.get("max_abs_close_spread_bps"), 4),
        cell_num(closes.get("max_next_settlement_edge_bps"), 4),
    ));
    text.push_str(&close_table(closes));
    text.push_str("\n\n## Public books\n\n");
    text.push_str("Same-quote pairs are priced in that quote. Mixed-quote pairs are converted with Kraken's public USDT/USD or USDC/USD bid and ask. A missing FX print skips the bucket. dYdX's order-book payload, as read here, has no exchange timestamp; those rows say `response_arrival_only`.\n\n");
    text.push_str(&book_table(books.get("rows").and_then(|v| v.as_array())));
    text.push_str("\n\n## Locked Hyperliquid+OKX books\n\n");
    text.push_str("These rows use the locked 32/40 gate. They are not cross-venue plugin signals. `clears` also requires the existing 2 bp depth multiple.\n\n");
    text.push_str(&book_table(
        books.get("locked_hl_okx_rows").and_then(|v| v.as_array()),
    ));
    text.push_str("\n\n## Skipped venues this run\n\n");
    if let Some(probes) = books.get("probes") {
        text.push_str(&format!(
            "```json\n{}\n```\n\n",
            serde_json::to_string_pretty(probes).unwrap_or_else(|_| "{}".into())
        ));
    }
    text.push_str("Bybit was not given a book or a funding rate of zero. Binance was not given an invented taker fee. Extension Bybit hourly tapes were not downloaded.\n\n");
    text.push_str("## FX used for the books\n\n");
    if let Some(fx) = books.get("fx") {
        text.push_str(&format!(
            "```json\n{}\n```\n\n",
            serde_json::to_string_pretty(fx).unwrap_or_else(|_| "{}".into())
        ));
    }
    text.push_str("Hourly close FX was the existing `fx_usdtusd.json` and `fx_usdcusd.json`. Those files were not rewritten.\n\n");
    text.push_str("JSON for every row is the sibling `.json` of this file. Full f64 values live there; the tables above are rounded.\n");
    text
}

pub fn run_edge_search(cfg: &Config, write: bool, reports_dir: Option<&Path>) -> Result<Value> {
    assert_shared_caps(cfg)?;
    let now = chrono::Utc::now().timestamp_millis();
    let closes = run_liquid_closes(cfg)?;
    let mut book_coins: Vec<String> = vec!["BTC".into(), "ETH".into()];
    for coin in EXTENSION_COINS {
        book_coins.push((*coin).to_string());
    }
    book_coins.retain(|coin| !crate::universe::is_banned_from_cfg(coin, cfg));
    let books = fetch_and_score(cfg, &book_coins, now)?;
    let mut doc = json!({
        "clock": clocks(now),
        "orders_submitted": false,
        "supports_30pct_annualized": false,
        "not_live_trading": true,
        "paper_restarted": false,
        "shared_risk": {
            "capital_usd": cfg.capital_usd,
            "leverage": cfg.leverage,
            "leverage_cap": cfg.leverage_cap,
            "margin_mode": cfg.margin_mode,
            "soft_drawdown_pct": cfg.risk.soft_drawdown_pct,
            "hard_drawdown_pct": cfg.risk.hard_drawdown_pct,
            "daily_loss_pct": cfg.risk.daily_loss_pct,
            "single_trade_loss_pct_of_capital": cfg.risk.single_trade_loss_pct_of_capital,
            "isolated": cfg.margin_mode == "isolated",
        },
        "closes": closes,
        "books": books,
    });
    let text = verdict(&doc["closes"], &doc["books"]);
    doc.as_object_mut()
        .unwrap()
        .insert("verdict".into(), Value::String(text));
    if write {
        let stamp = scan_stamp(now);
        let out_dir = reports_dir
            .map(Path::to_path_buf)
            .unwrap_or_else(|| rust_reports_dir(&cfg.repo_root));
        fs::create_dir_all(&out_dir)?;
        let md_name = extension_report_name(&stamp);
        let json_name = format!("edge_search_{stamp}.json");
        let md_path = out_dir.join(&md_name);
        let json_path = out_dir.join(&json_name);
        assert_safe_report_path(&md_path)?;
        assert_safe_report_path(&json_path)?;
        fs::write(&json_path, serde_json::to_string_pretty(&doc)? + "\n")?;
        fs::write(&md_path, render_edge_markdown(&doc))?;
        doc.as_object_mut().unwrap().insert(
            "wrote".into(),
            json!({"markdown": md_path.display().to_string(), "json": json_path.display().to_string()}),
        );
    }
    Ok(doc)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn renders_empty_and_zero_clear_documents() -> Result<()> {
        for books in [
            json!({}),
            json!({"rows":[{"coin":"BTC","clears_shared_notional":false}]}),
        ] {
            let closes = json!({"rows":[]});
            let text = verdict(&closes, &books);
            assert!(text.contains("own hurdle: 0"));
            let doc = json!({"closes":closes,"books":books,"verdict":text});
            let decoded: Value = serde_json::from_str(&serde_json::to_string_pretty(&doc)?)?;
            assert_eq!(decoded, doc);
            assert!(render_edge_markdown(&decoded).contains(&text));
        }
        Ok(())
    }

    #[test]
    fn shortlist_skips_configured_blacklist_before_cache_lookup() -> Result<()> {
        let mut cfg = crate::config::load_config(None)?;
        let root = crate::download::report_directory(&std::env::temp_dir())?;
        cfg.repo_root = root.clone();
        cfg.blacklist.exact_tokens.push("SOL".into());
        let doc = run_liquid_closes(&cfg)?;
        fs::remove_dir_all(root)?;
        let rows = doc["rows"].as_array().unwrap();
        assert!(!rows.is_empty());
        assert!(!rows.iter().any(|r| r["coin"] == "SOL"));
        assert!(rows.iter().any(|r| r["status"] == "missing_cache"));
        Ok(())
    }
}
