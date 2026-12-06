use super::{
    engine::{Engine, State},
    market::{MarketCache, Markets, Request},
};
use crate::{
    http::PublicClient,
    sim::default_reports,
    timeutil::{clocks, median},
    Config,
};
use anyhow::{ensure, Context, Result};
use chrono::Utc;
use serde_json::{json, Value};
use std::{
    fs::{self, File, OpenOptions},
    io::Write,
    path::{Path, PathBuf},
    time::{Duration, Instant},
};

fn now() -> i64 {
    Utc::now().timestamp_millis()
}
pub fn rtt(cfg: &Config, out: Option<&Path>) -> Result<bool> {
    let http = PublicClient::new()?;
    let mut results = vec![];
    let mut lines = vec![
        "# Public API RTT".to_string(),
        String::new(),
        "| Endpoint | Successes / 5 | Min / median / max (ms) |".into(),
        "|---|---:|---|".into(),
    ];
    let stamp = now();
    for req in [
        Request::okx(
            "okx_ticker_btc",
            "market/ticker?instId=BTC-USDT-SWAP".into(),
        ),
        Request::okx(
            "okx_books_btc",
            "market/books?instId=BTC-USDT-SWAP&sz=25".into(),
        ),
        Request::hl("hl_l2Book_btc", json!({"type":"l2Book","coin":"BTC"})),
        Request::hl("hl_allMids", json!({"type":"allMids"})),
        Request::hl("hl_meta", json!({"type":"meta"})),
        Request::hl("hl_metaAndAssetCtxs", json!({"type":"metaAndAssetCtxs"})),
    ] {
        let mut samples = vec![];
        let mut errors = vec![];
        for _ in 0..5 {
            let t = Instant::now();
            match req.send(&http, Duration::from_secs(10)) {
                Ok(_) => samples.push(t.elapsed().as_secs_f64() * 1000.),
                Err(e) => errors.push(format!("{e:#}")),
            }
        }
        samples.sort_by(f64::total_cmp);
        let row = json!({"name":req.name,"url":req.url,"n":samples.len(),"errors":errors,"min_ms":samples.first(),"median_ms":median(&samples),"max_ms":samples.last(),"samples_ms":samples,"ok":!samples.is_empty()});
        lines.push(format!(
            "| {} | {} / 5 | {} / {} / {} |",
            req.name, row["n"], row["min_ms"], row["median_ms"], row["max_ms"]
        ));
        results.push(row);
    }
    let dir = out
        .map(Path::to_owned)
        .unwrap_or_else(|| default_reports(cfg));
    fs::create_dir_all(&dir)?;
    let ok = results.iter().all(|r| r["ok"] == true);
    fs::write(
        dir.join("api_rtt.json"),
        serde_json::to_vec_pretty(&json!({"measured":clocks(stamp),"results":results}))?,
    )?;
    fs::write(dir.join("api_rtt.md"), lines.join("\n"))?;
    println!("{}", dir.join("api_rtt.json").display());
    Ok(ok)
}
fn append(path: &Path) -> Result<File> {
    Ok(OpenOptions::new().create(true).append(true).open(path)?)
}
fn event(path: &Path, mut v: Value, ms: i64) -> Result<()> {
    let t = clocks(ms);
    v["ts_ms"] = ms.into();
    for (key, src) in [("bjt", "beijing"), ("pt", "pacific"), ("utc", "utc")] {
        v[key] = t[src].clone()
    }
    writeln!(append(path)?, "{v}")?;
    Ok(())
}
fn csv(path: &Path, header: &str, row: Vec<String>) -> Result<()> {
    let mut f = append(path)?;
    if f.metadata()?.len() == 0 {
        writeln!(f, "{header}")?;
    }
    let cells: Vec<_> = row
        .into_iter()
        .map(|s| {
            if s.contains([',', '"', '\n', '\r']) {
                format!("\"{}\"", s.replace('"', "\"\""))
            } else {
                s
            }
        })
        .collect();
    writeln!(f, "{}", cells.join(","))?;
    Ok(())
}
fn display(v: &Value) -> String {
    match v {
        Value::String(s) => s.clone(),
        Value::Null => String::new(),
        v => v.to_string(),
    }
}
fn persist(path: &Path, state: &State) -> Result<()> {
    let tmp = path.with_extension("tmp");
    let mut f = File::create(&tmp)?;
    serde_json::to_writer_pretty(&mut f, state)?;
    f.sync_all()?;
    fs::rename(tmp, path)?;
    Ok(())
}
struct Lock(PathBuf);
impl Drop for Lock {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.0);
    }
}
fn log_step(dir: &Path, eng: &mut Engine, m: &Markets, ms: i64) -> Result<()> {
    let t = clocks(ms);
    let bjt = display(&t["beijing"]);
    let eq = eng.equity(m);
    let unreal = eng.unreal(m);
    let w = &eng.state.portfolio;
    let r = &eng.state.risk;
    csv(&dir.join("equity.csv"),"ts_ms,bjt,pt,utc,equity,fees,funding,spread_pnl,unrealized,okx_usdt,hl_usdc,usdc_usdt,n_positions,soft_circuit,hard_circuit",
 vec![ms.to_string(),bjt.clone(),display(&t["pacific"]),display(&t["utc"]),eq.map(|x|x.to_string()).unwrap_or_default(),w.fees.to_string(),w.funding.to_string(),w.spread_pnl.to_string(),unreal.map(|x|x.to_string()).unwrap_or_default(),w.okx_usdt.to_string(),w.hl_usdc.to_string(),eng.fx.to_string(),w.positions.len().to_string(),r.soft_circuit.to_string(),r.hard_circuit.to_string()])?;
    for (c, d) in eng.signals.drain(..) {
        let mut row = vec![ms.to_string(), bjt.clone(), c, d.action, d.reason];
        for k in [
            "exec_losh_bps",
            "exec_lhso_bps",
            "edge_losh_bps",
            "edge_lhso_bps",
            "threshold_bps",
        ] {
            row.push(d.details.get(k).map(display).unwrap_or_default());
        }
        row.push(serde_json::to_string(&d.details)?);
        csv(&dir.join("signals.csv"),"ts_ms,bjt,coin,action,reason,exec_losh_bps,exec_lhso_bps,edge_losh_bps,edge_lhso_bps,threshold_bps,details_json",row)?;
    }
    eng.events.push(json!({"type":"heartbeat","equity":eq,"unrealized":unreal,"n_pos":w.positions.len(),"soft":r.soft_circuit,"hard":r.hard_circuit}));
    for e in eng.events.drain(..) {
        event(&dir.join("events.jsonl"), e, ms)?;
    }
    Ok(())
}
pub fn run(cfg: Config, duration: u64, interval: f64, run_dir: Option<&Path>) -> Result<()> {
    ensure!(
        duration > 0 && interval.is_finite() && interval > 0.,
        "duration and interval must be positive"
    );
    let interval = Duration::try_from_secs_f64(interval)?;
    let logs = run_dir
        .map(Path::to_owned)
        .unwrap_or_else(|| cfg.repo_root.join("paper/logs"));
    let state_dir = run_dir
        .map(Path::to_owned)
        .unwrap_or_else(|| cfg.repo_root.join("paper/state"));
    fs::create_dir_all(&logs)?;
    fs::create_dir_all(&state_dir)?;
    let path = state_dir.join("state.json");
    let lock = state_dir.join("paper.lock");
    let mut f =
        File::create_new(&lock).with_context(|| format!("cannot acquire {}", lock.display()))?;
    let _guard = Lock(lock);
    writeln!(f, "{}", std::process::id())?;
    let old = match File::open(&path) {
        Ok(f) => Some(serde_json::from_reader(f).context("invalid paper state")?),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => None,
        Err(e) => return Err(e.into()),
    };
    let mut e = Engine::new(cfg, old, now())?;
    let http = PublicClient::new()?;
    let mut cache = MarketCache::default();
    let events = logs.join("events.jsonl");
    let until = Instant::now()
        .checked_add(Duration::from_secs(duration))
        .context("duration too long")?;
    event(
        &events,
        json!({"type":"paper_start","strategy":e.cfg.strategy,"duration_seconds":duration,"interval_seconds":interval.as_secs_f64(),"wall_clock":true}),
        now(),
    )?;
    while Instant::now() < until {
        let start = Instant::now();
        event(&events, json!({"type":"poll_start"}), now())?;
        let (markets, errors) = cache.poll(
            &e.cfg,
            &http,
            until
                .saturating_duration_since(start)
                .min(Duration::from_secs(10)),
            &e.settlement_coins(),
        )?;
        let fetch = start.elapsed();
        let ms = now();
        for err in &errors {
            event(&events, json!({"type":"snapshot_failed","error":err}), ms)?;
        }
        if markets.is_empty() {
            e.clear_confirmation();
            event(&events, json!({"type":"poll_empty","errors":errors}), ms)?;
        } else {
            e.step(&markets, ms)?;
            persist(&path, &e.state)?;
            log_step(&logs, &mut e, &markets, ms)?;
        }
        event(
            &events,
            json!({"type":"poll_end","snapshots":markets.len(),"errors":errors.len(),"fetch_ms":fetch.as_millis(),"elapsed_ms":start.elapsed().as_millis()}),
            now(),
        )?;
        ensure!(
            e.state.residuals.is_empty(),
            "paper stopped with unresolved leg, see state.json"
        );
        std::thread::sleep(
            interval
                .saturating_sub(start.elapsed())
                .min(until.saturating_duration_since(Instant::now())),
        );
    }
    event(&events, json!({"type":"paper_stop"}), now())?;
    Ok(())
}
