use super::*;

pub fn run_global_shadow(
    config: &Config,
    inputs: &[PathBuf],
    cfg: &ShadowConfig,
    reports_dir: Option<&Path>,
) -> Result<GlobalShadowReport> {
    cfg.validate()?;
    ensure!(!inputs.is_empty(), "at least one --input is required");
    ensure!(
        !cfg.export_csv || reports_dir.is_some(),
        "export-csv requires reports-dir"
    );
    let destination = reports_dir
        .map(|p| resolve_output_dir(&config.repo_root, p, false))
        .transpose()?;
    let mut samples = Vec::new();
    for input in inputs {
        let path = if input.is_dir() {
            let events = input.join("global_watch_events.jsonl");
            if events.exists() {
                events
            } else {
                input.join("global_watch_samples.jsonl")
            }
        } else {
            input.clone()
        };
        let mut previous = None;
        let file = File::open(&path).with_context(|| format!("open {}", path.display()))?;
        for (line, text) in BufReader::new(file).lines().enumerate() {
            let sample: GlobalWatchSample = serde_json::from_str(&text?)
                .with_context(|| format!("{} line {}", path.display(), line + 1))?;
            ensure!(
                previous.is_none_or(|ts| ts <= sample.ts_ms),
                "{} line {}: decreasing timestamp",
                path.display(),
                line + 1
            );
            previous = Some(sample.ts_ms);
            for o in &sample.verified {
                ensure!(
                    !is_banned_from_cfg(&o.canonical_asset, config),
                    "blacklisted asset {}",
                    o.canonical_asset
                );
            }
            samples.push(sample);
        }
        ensure!(previous.is_some(), "empty watch session {}", path.display());
    }
    samples.sort_by_key(|sample| sample.ts_ms);
    let mut report = simulate_global_shadow(&samples, cfg)?;
    if let Some(destination) = destination {
        let dir = report_directory(&destination)?;
        report.report_dir = Some(dir.clone());
        fs::write(
            dir.join("global_shadow_summary.json"),
            serde_json::to_vec_pretty(&report)?,
        )?;
        fs::write(dir.join("global_shadow_report.md"), report.markdown()?)?;
        let mut events = BufWriter::new(File::create(dir.join("global_shadow_events.jsonl"))?);
        for event in &report.events {
            serde_json::to_writer(&mut events, event)?;
            writeln!(events)?;
        }
        events.flush()?;
        if cfg.export_csv {
            fs::write(dir.join("global_shadow_equity.csv"), report.csv())?;
        }
    }
    Ok(report)
}

impl GlobalShadowReport {
    fn csv(&self) -> String {
        let mut out=String::from("ts_ms,equity_usd,peak_equity_usd,drawdown_pct,realized_pnl_usd,unrealized_open_pnl_usd,open_positions,open_notional_usd,circuit_tripped\r\n");
        for p in &self.equity_curve {
            out.push_str(&csv_row([
                p.ts_ms.to_string(),
                p.equity_usd.to_string(),
                p.peak_equity_usd.to_string(),
                p.drawdown_pct.to_string(),
                p.realized_pnl_usd.to_string(),
                p.unrealized_open_pnl_usd.to_string(),
                p.open_positions.to_string(),
                p.open_notional_usd.to_string(),
                p.circuit_tripped.to_string(),
            ]));
            out.push_str("\r\n");
        }
        out
    }

    fn markdown(&self) -> Result<String> {
        let mut out = format!(
            "# Global shadow replay\n\n{}\n\n| Metric | Value |\n|---|---:|\n",
            self.return_scope
        );
        writeln!(
            out,
            "| Samples | {} |\n| Open / closed positions | {} / {} |\n| Circuit tripped | {} |",
            self.samples,
            self.open_positions.len(),
            self.closed_positions.len(),
            self.circuit_tripped
        )?;
        for (label, value) in [
            ("Final equity USD", self.final_equity_usd),
            ("Indicative funding USD", self.total_accrued_funding_usd),
            ("Spread PnL USD", self.total_spread_pnl_usd),
            ("Fees and slippage USD", self.total_fees_slip_usd),
            ("Max drawdown %", self.max_drawdown_pct),
            ("Skipped gap hours while exposed", self.skipped_gap_hours),
        ] {
            writeln!(out, "| {label} | {value:.6} |")?;
        }
        Ok(out)
    }
}
