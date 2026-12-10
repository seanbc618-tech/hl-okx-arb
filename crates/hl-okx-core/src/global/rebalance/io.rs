use super::*;

fn load<T: DeserializeOwned>(path: &Path) -> Result<T> {
    serde_json::from_slice(&fs::read(path).with_context(|| format!("read {}", path.display()))?)
        .with_context(|| format!("parse {}", path.display()))
}

pub fn load_positions(path: &Path) -> Result<Vec<PositionSpec>> {
    #[derive(Deserialize)]
    #[serde(untagged)]
    enum Input {
        Positions(Vec<PositionSpec>),
        Portfolio { allocations: Vec<PositionSpec> },
    }
    Ok(match load(path)? {
        Input::Positions(positions)
        | Input::Portfolio {
            allocations: positions,
        } => positions,
    })
}

pub fn load_live_gates(path: &Path) -> Result<BTreeMap<PairKey, LiveGate>> {
    parse_live_gates(load(path)?).with_context(|| format!("parse {}", path.display()))
}

pub(in crate::global) fn parse_live_gates(
    doc: serde_json::Value,
) -> Result<BTreeMap<PairKey, LiveGate>> {
    #[derive(Deserialize)]
    struct Scan {
        #[serde(alias = "verified")]
        l2_verified_opportunities: Vec<Row>,
    }
    #[derive(Deserialize)]
    struct Row {
        canonical_asset: String,
        long_venue: String,
        short_venue: String,
        l2_verified: bool,
        l2_long_depth_usd: Option<f64>,
        l2_short_depth_usd: Option<f64>,
        market_hours_warning: bool,
        comparability_warnings: Vec<String>,
        round_trip_fee_bps: Option<f64>,
        indicative_funding_apr_pct: Option<f64>,
        l2_exec_spread_bps: Option<f64>,
        l2_fee_breakeven_hours: Option<f64>,
    }
    let scan: Scan = serde_json::from_value(doc)?;
    let mut gates: BTreeMap<PairKey, LiveGate> = BTreeMap::new();
    for mut row in scan.l2_verified_opportunities {
        let key = key(&row.canonical_asset, &row.long_venue, &row.short_venue)?;
        // The separate market-hours flag has its own explicit override.
        row.market_hours_warning |= row
            .comparability_warnings
            .iter()
            .any(|w| w == "rwa_market_hours");
        row.comparability_warnings
            .retain(|w| w != "rwa_market_hours");
        let gate = LiveGate {
            l2_verified: row.l2_verified,
            min_depth_usd: row
                .l2_long_depth_usd
                .zip(row.l2_short_depth_usd)
                .map(|(a, b)| a.min(b)),
            has_hard_hazard: has_hard_comparability_hazard(&row.comparability_warnings),
            market_hours_warning: row.market_hours_warning,
            round_trip_fee_bps: row.round_trip_fee_bps,
            indicative_funding_apr_pct: row.indicative_funding_apr_pct,
            l2_exec_spread_bps: row.l2_exec_spread_bps,
            l2_fee_breakeven_hours: row.l2_fee_breakeven_hours,
        };
        gates
            .entry(key)
            .and_modify(|prior| prior.merge(&gate))
            .or_insert(gate);
    }
    Ok(gates)
}

pub fn run_rebalance(
    config: &Config,
    target: &Path,
    current: Option<&Path>,
    scan: Option<&Path>,
    cfg: &RebalanceConfig,
    reports_dir: Option<&Path>,
) -> Result<RebalanceReport> {
    cfg.validate()?;
    ensure!(
        !cfg.export_csv || reports_dir.is_some(),
        "--export-csv requires --reports-dir"
    );
    let destination = reports_dir
        .map(|p| resolve_output_dir(&config.repo_root, p, false))
        .transpose()?;
    let target = load_positions(target)?;
    let current = current.map(load_positions).transpose()?.unwrap_or_default();
    for p in current.iter().chain(&target) {
        ensure!(
            !is_banned_from_cfg(&p.canonical_asset, config),
            "blacklisted canonical asset {}",
            p.canonical_asset
        );
    }
    let gates = scan.map(load_live_gates).transpose()?;
    let mut report = plan_rebalance(&current, &target, gates.as_ref(), cfg)?;
    if let Some(destination) = destination {
        let dir = report_directory(&destination)?;
        report.report_dir = Some(dir.clone());
        let md = report.markdown()?;
        let headers = [
            "canonical_asset",
            "long_venue",
            "short_venue",
            "action",
            "current_usd",
            "target_usd",
            "raw_delta_usd",
            "planned_delta_usd",
            "post_notional_usd",
            "one_way_cost_bps",
            "estimated_cost_usd",
            "reasons",
        ];
        let mut csv = csv_row(headers.map(str::to_owned));
        csv.push_str("\r\n");
        for r in &report.instructions {
            if cfg.export_csv {
                csv.push_str(&csv_row([
                    r.canonical_asset.clone(),
                    r.long_venue.clone(),
                    r.short_venue.clone(),
                    r.action.label().to_owned(),
                    r.current_usd.to_string(),
                    r.target_usd.to_string(),
                    r.raw_delta_usd.to_string(),
                    r.planned_delta_usd.to_string(),
                    r.post_notional_usd.to_string(),
                    r.one_way_cost_bps.to_string(),
                    r.estimated_cost_usd.to_string(),
                    r.reasons.join(", "),
                ]));
                csv.push_str("\r\n");
            }
        }
        if cfg.export_csv {
            let path = dir.join("global_rebalance_plan.csv");
            fs::write(&path, csv)?;
            report.csv_path = Some(path);
        }
        fs::write(dir.join("global_rebalance_plan.md"), md)?;
        fs::write(
            dir.join("global_rebalance_plan.json"),
            serde_json::to_vec_pretty(&report)?,
        )?;
    }
    Ok(report)
}

impl RebalanceReport {
    pub(in crate::global) fn markdown(&self) -> Result<String> {
        let mut md = format!("# Offline rebalance plan\n\nTurnover ${:.2} · Estimated one-way costs ${:.2}\n\n| Asset | Long | Short | Action | Current USD | Target USD | Delta USD | Post USD | Cost USD | Reasons |\n|---|---|---|---|---:|---:|---:|---:|---:|---|\n", self.total_turnover_usd, self.total_estimated_cost_usd);
        for r in &self.instructions {
            writeln!(
                md,
                "| {} | {} | {} | {} | {:.2} | {:.2} | {:.2} | {:.2} | {:.2} | {} |",
                r.canonical_asset,
                r.long_venue,
                r.short_venue,
                r.action.label(),
                r.current_usd,
                r.target_usd,
                r.planned_delta_usd,
                r.post_notional_usd,
                r.estimated_cost_usd,
                r.reasons.join(", ")
            )?;
        }
        Ok(md)
    }
}
