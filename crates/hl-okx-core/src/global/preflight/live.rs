use super::*;

pub fn run_global_preflight(
    config: &Config,
    target_file: &Path,
    cfg: &PreflightConfig,
    reports_dir: Option<&Path>,
) -> Result<PreflightReport> {
    let destination = reports_dir
        .map(|p| resolve_output_dir(&config.repo_root, p, false))
        .transpose()?;
    let mut report = fetch_preflight(config, &load_positions(target_file)?, cfg)?;
    if let Some(destination) = destination {
        let dir = report_directory(&destination)?;
        report.report_dir = Some(dir.clone());
        let md = report.markdown()?;
        fs::write(dir.join("global_preflight.md"), md)?;
        fs::write(
            dir.join("global_preflight.json"),
            serde_json::to_vec_pretty(&report)?,
        )?;
    }
    Ok(report)
}

pub(in crate::global) fn fetch_preflight(
    config: &Config,
    input: &[PositionSpec],
    cfg: &PreflightConfig,
) -> Result<PreflightReport> {
    let targets = prepare(config, input, cfg)?;
    let http = PublicClient::new()?;
    let ts_ms = chrono::Utc::now().timestamp_millis();
    let adapters: BTreeMap<_, _> = targets
        .iter()
        .flat_map(|t| [&t.long, &t.short])
        .map(|v| (live_name(v), v))
        .collect::<BTreeMap<_, _>>()
        .into_iter()
        .map(|(name, v)| (name, build_adapter(v.0, &v.1)))
        .collect();
    let mut snapshots = std::thread::scope(|scope| {
        let workers: Vec<_> = adapters
            .iter()
            .map(|(name, adapter)| {
                let http = &http;
                (
                    name.clone(),
                    scope.spawn(move || adapter.fetch_snapshot(config, http)),
                )
            })
            .collect();
        workers
            .into_iter()
            .map(|(name, job)| {
                (
                    name,
                    job.join()
                        .map_err(|_| "venue worker panicked".into())
                        .and_then(|r| r.map_err(|e| format!("{e:#}"))),
                )
            })
            .collect()
    });
    let initial = candidates(config, &targets, &snapshots, cfg, ts_ms);
    let missing: Vec<_> = initial
        .iter()
        .filter_map(|r| r.as_ref().ok())
        .flat_map(|o| [&o.long_leg, &o.short_leg])
        .filter(|q| needs_funding(q))
        .map(book_key)
        .collect::<BTreeSet<_>>()
        .into_iter()
        .collect();
    let mut funding = FundingUpdates::new();
    for batch in missing.chunks(8) {
        std::thread::scope(|scope| {
            let jobs: Vec<_> = batch
                .iter()
                .map(|key| {
                    let adapter = adapters.get(&key.0);
                    let http = &http;
                    (
                        key,
                        scope.spawn(move || {
                            adapter
                                .context("venue adapter unavailable")?
                                .fetch_live_funding(http, &key.1)
                        }),
                    )
                })
                .collect();
            for (key, job) in jobs {
                funding.insert(
                    key.clone(),
                    job.join()
                        .map_err(|_| "funding worker panicked".to_owned())
                        .and_then(|r| r.map_err(|e| format!("{e:#}"))),
                );
            }
        });
    }
    enrich_funding(&mut snapshots, &funding);
    let candidates = candidates(config, &targets, &snapshots, cfg, ts_ms);
    let legs = candidates
        .iter()
        .filter_map(|r| r.as_ref().ok())
        .flat_map(|o| [&o.long_leg, &o.short_leg]);
    let rates = usd_reference_rates(
        &http,
        legs.clone()
            .any(|q| matches!(q.quote_currency.as_str(), "USDT" | "USDC")),
    );
    let mut books = BTreeMap::new();
    for q in legs {
        books.entry(book_key(q)).or_insert_with(|| {
            if !q.has_l2_book {
                return Err("venue has no public L2 book".into());
            }
            adapters
                .get(&q.venue)
                .context("venue adapter unavailable")
                .and_then(|a| a.fetch_l2_book(&http, q, cfg.book_depth))
                .map_err(|e| format!("{e:#}"))
        });
    }
    let report = assemble(
        &targets, &snapshots, candidates, &rates, &books, &funding, ts_ms,
    );
    Ok(report)
}
