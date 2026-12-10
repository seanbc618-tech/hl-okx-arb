use super::*;

fn write_report(report: &GlobalWatchReport, stem: &str) -> Result<()> {
    fs::write(
        report.report_dir.join(format!("{stem}.json")),
        serde_json::to_vec_pretty(report)?,
    )?;
    fs::write(
        report.report_dir.join(format!("{stem}.md")),
        report.markdown()?,
    )?;
    Ok(())
}

impl GlobalWatchReport {
    fn markdown(&self) -> Result<String> {
        let cell = |s: &str| s.replace(['\r', '\n'], " ").replace('|', "&#124;");
        let num = |v: Option<f64>| v.map_or_else(|| "—".into(), |v| format!("{v:.4}"));
        let key = |k: &OpportunityKey| {
            format!(
                "{} {} → {}",
                cell(&k.canonical_asset),
                cell(&k.long_venue),
                cell(&k.short_venue)
            )
        };
        let best = |bucket: &Bucket| {
            bucket
                .best_opportunity
                .as_ref()
                .map_or_else(|| "—".into(), key)
        };
        let mut text = format!("# Global watch persistence\n\nSessions {}. Successful samples {} / {}. Failed {}. Interrupted {}.\n",self.sessions,self.samples_ok,self.samples_total,self.samples_failed,self.interrupted);
        text.push_str("\n## Opportunities\n\n| Opportunity | Kind | Seen | Verified | Positive net | Positive funding | Episodes | Longest samples / s | Net p50 / max bps | Funding p50 bps/h | Min depth long / short USD | Breakeven h (P50) | Warnings |\n|---|---|---:|---:|---:|---:|---:|---:|---:|---:|---:|---:|---|\n");
        for o in &self.opportunities {
            writeln!(
                text,
                "| {} | {:?} | {} | {} | {} | {} | {} | {} / {:.3} | {} / {} | {} | {} / {} | {} | {} |",
                key(&o.key),
                o.key.kind,
                o.samples_seen,
                o.l2_verified_samples,
                o.positive_net_spread_samples,
                o.positive_funding_samples,
                o.episodes,
                o.longest_positive_streak_samples,
                o.longest_positive_streak_seconds,
                num(o.l2_net_spread_bps.p50),
                num(o.l2_net_spread_bps.max),
                num(o.funding_edge_per_hour_bps.p50),
                num(o.min_long_depth_usd),
                num(o.min_short_depth_usd),
                num(o.l2_fee_breakeven_hours.p50),
                if o.comparability_warnings.is_empty() { "—".into() } else {
                    cell(&o.comparability_warnings.iter().cloned().collect::<Vec<_>>().join(", "))
                }
            )?;
        }
        text.push_str("\n## Sessions\n\n| File | BJT window | Duration s | OK/Total | Max gap s | Positive net observations | Best opportunity |\n|---|---|---:|---:|---:|---:|---|\n");
        for s in &self.sessions_summary {
            writeln!(
                text,
                "| {} | {} → {} | {} | {}/{} | {} | {} | {} |",
                cell(&s.path.to_string_lossy()),
                s.start_bjt.as_deref().unwrap_or("—"),
                s.end_bjt.as_deref().unwrap_or("—"),
                num(s.duration_seconds),
                s.bucket.samples_ok,
                s.bucket.samples_total,
                num(s.max_gap_seconds),
                s.bucket.positive_net_observations,
                best(&s.bucket)
            )?;
        }
        text.push_str("\n## Hourly breakdown\n\n| UTC hour | BJT hour | OK/Total | Failed | Positive net observations | Best opportunity |\n|---|---|---:|---:|---:|---|\n");
        for h in &self.hourly {
            writeln!(
                text,
                "| {} | {} | {}/{} | {} | {} | {} |",
                h.utc_hour,
                h.bjt_hour,
                h.bucket.samples_ok,
                h.bucket.samples_total,
                h.bucket.samples_failed,
                h.bucket.positive_net_observations,
                best(&h.bucket)
            )?;
        }
        Ok(text)
    }
}

/// Validate every input before allocating the offline report directory.
pub fn summarize_global_watch_logs(
    cfg: &Config,
    inputs: &[PathBuf],
    reports_dir: &Path,
) -> Result<GlobalWatchReport> {
    ensure!(!inputs.is_empty(), "at least one input is required");
    let destination = resolve_output_dir(&cfg.repo_root, reports_dir, true)?;
    let mut aggregator = GlobalWatchAggregator::default();
    for path in inputs {
        serde_json::to_value(path).context("invalid input path for JSON report")?;
        let file = File::open(path).with_context(|| format!("open {}", path.display()))?;
        aggregator.begin_session(path.clone());
        let mut any = false;
        for (index, line) in BufReader::new(file).lines().enumerate() {
            (|| -> Result<()> {
                let sample = serde_json::from_str(&line?)?;
                aggregator.observe(cfg, &sample)
            })()
            .with_context(|| format!("{} line {}", path.display(), index + 1))?;
            any = true;
        }
        ensure!(any, "empty watch log {}", path.display());
    }
    let report = aggregator.finish(report_directory(&destination)?, false);
    write_report(&report, "global_watch_report")?;
    Ok(report)
}

fn sample_from_poll(
    ts_ms: i64,
    total: usize,
    result: Result<GlobalScanReport>,
) -> GlobalWatchSample {
    match result {
        Ok(report) => GlobalWatchSample {
            ts_ms,
            ok: true,
            error: None,
            venues_ok: report.venue_health.iter().filter(|v| v.ok).count(),
            venues_total: total,
            verified: report
                .l2_verified_opportunities
                .into_iter()
                .map(Into::into)
                .collect(),
        },
        Err(error) => GlobalWatchSample {
            ts_ms,
            ok: false,
            error: Some(format!("{error:#}")),
            venues_ok: 0,
            venues_total: total,
            verified: vec![],
        },
    }
}

/// Poll until the deadline or a stop signal, recording one outcome per interval.
pub fn run_global_watch(
    cfg: &Config,
    scan_cfg: &GlobalScanConfig,
    duration_seconds: u64,
    interval_seconds: f64,
    reports_dir: &Path,
) -> Result<GlobalWatchReport> {
    ensure!(duration_seconds > 0, "duration-seconds must be positive");
    ensure!(
        interval_seconds.is_finite() && interval_seconds > 0.,
        "interval-seconds must be finite and positive"
    );
    let interval = Duration::try_from_secs_f64(interval_seconds)?;
    ensure!(
        !interval.is_zero(),
        "interval-seconds is below clock resolution"
    );
    scan_cfg.validate(cfg)?;
    let destination = resolve_output_dir(&cfg.repo_root, reports_dir, true)?;
    let start = Instant::now();
    let deadline = start
        .checked_add(Duration::from_secs(duration_seconds))
        .context("duration too long")?;
    install_stop_handlers();
    let dir = report_directory(&destination)?;
    let path = dir.join("global_watch_samples.jsonl");
    let mut file = File::create(&path)?;
    let mut agg = GlobalWatchAggregator::default();
    agg.begin_session(path);
    let mut worker: Option<mpsc::Receiver<Result<GlobalScanReport>>> = None;
    let mut previous_ts = i64::MIN;
    while Instant::now() < deadline && !stop_requested() {
        let next = Instant::now()
            .checked_add(interval)
            .unwrap_or(deadline)
            .min(deadline);
        if worker
            .as_ref()
            .is_some_and(|rx| !matches!(rx.try_recv(), Err(mpsc::TryRecvError::Empty)))
        {
            worker = None;
        }
        let result = if worker.is_some() {
            Err(anyhow::anyhow!("previous scan still in progress"))
        } else {
            let (tx, rx) = mpsc::channel();
            let cfg = cfg.clone();
            let scan_cfg = scan_cfg.clone();
            std::thread::spawn(move || {
                let _ = tx.send(run_global_scan(&cfg, &scan_cfg, None));
            });
            let result = wait_for_poll(&rx, next);
            worker = result.is_none().then_some(rx);
            result.unwrap_or_else(|| {
                Err(anyhow::anyhow!(if stop_requested() {
                    "scan interrupted"
                } else {
                    "scan exceeded poll interval"
                }))
            })
        };
        let ts = Utc::now()
            .timestamp_millis()
            .max(previous_ts.saturating_add(1));
        previous_ts = ts;
        let sample = sample_from_poll(ts, scan_cfg.venue_count(), result);
        agg.observe(cfg, &sample)?;
        serde_json::to_writer(&mut file, &sample)?;
        writeln!(file)?;
        file.flush()?;
        while Instant::now() < next && !stop_requested() {
            std::thread::sleep(
                next.saturating_duration_since(Instant::now())
                    .min(Duration::from_millis(50)),
            );
        }
    }
    let report = agg.finish(dir, stop_requested());
    write_report(&report, "global_watch")?;
    Ok(report)
}

fn wait_for_poll(
    rx: &mpsc::Receiver<Result<GlobalScanReport>>,
    next: Instant,
) -> Option<Result<GlobalScanReport>> {
    while Instant::now() < next && !stop_requested() {
        match rx.recv_timeout(
            next.saturating_duration_since(Instant::now())
                .min(Duration::from_millis(50)),
        ) {
            Ok(result) => return Some(result),
            Err(mpsc::RecvTimeoutError::Timeout) => {}
            Err(mpsc::RecvTimeoutError::Disconnected) => {
                return Some(Err(anyhow::anyhow!("scan worker disconnected")))
            }
        }
    }
    None
}
