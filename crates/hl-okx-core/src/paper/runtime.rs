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
    io::{ErrorKind, Write},
    path::{Path, PathBuf},
    sync::atomic::{AtomicBool, Ordering},
    time::{Duration, Instant},
};

static STOP_REQUESTED: AtomicBool = AtomicBool::new(false);

pub(crate) fn install_stop_handlers() {
    os_support::install_signal_handlers();
}

pub(crate) fn stop_requested() -> bool {
    STOP_REQUESTED.load(Ordering::SeqCst)
}

#[cfg(unix)]
mod os_support {
    use super::STOP_REQUESTED;
    use std::ffi::c_int;
    use std::sync::atomic::Ordering;

    const SIGINT: c_int = 2;
    const SIGTERM: c_int = 15;
    const ESRCH: c_int = 3;

    extern "C" {
        fn signal(sig: c_int, handler: extern "C" fn(c_int)) -> usize;
        fn kill(pid: c_int, sig: c_int) -> c_int;
    }

    extern "C" fn handle_stop_signal(_sig: c_int) {
        STOP_REQUESTED.store(true, Ordering::SeqCst);
    }

    pub fn install_signal_handlers() {
        STOP_REQUESTED.store(false, Ordering::SeqCst);
        // SAFETY: handle_stop_signal only performs an async-signal-safe atomic store.
        unsafe {
            signal(SIGINT, handle_stop_signal);
            signal(SIGTERM, handle_stop_signal);
        }
    }

    pub fn pid_is_alive(pid: u32) -> bool {
        let Ok(pid) = c_int::try_from(pid) else {
            return true;
        };
        if pid <= 0 {
            return false;
        }
        // SAFETY: kill(pid, 0) checks process existence without delivering a signal.
        if unsafe { kill(pid, 0) } == 0 {
            return true;
        }
        std::io::Error::last_os_error().raw_os_error() != Some(ESRCH)
    }
}

#[cfg(not(unix))]
mod os_support {
    use super::STOP_REQUESTED;
    use std::sync::atomic::Ordering;

    pub fn install_signal_handlers() {
        STOP_REQUESTED.store(false, Ordering::SeqCst);
    }

    pub fn pid_is_alive(_pid: u32) -> bool {
        true
    }
}

pub(crate) fn pid_is_alive(pid: u32) -> bool {
    os_support::pid_is_alive(pid)
}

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
    writeln!(f, "{}", csv_row(row))?;
    Ok(())
}

pub(crate) fn csv_row(row: impl IntoIterator<Item = String>) -> String {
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
    cells.join(",")
}

pub(super) fn display(v: &Value) -> String {
    match v {
        Value::String(s) => s.clone(),
        Value::Null => String::new(),
        v => v.to_string(),
    }
}
pub(crate) fn persist(path: &Path, state: &impl serde::Serialize) -> Result<()> {
    atomic_bytes(path, &serde_json::to_vec_pretty(state)?)
}

pub(crate) fn atomic_bytes(path: &Path, bytes: &[u8]) -> Result<()> {
    use std::sync::atomic::AtomicU64;
    static NEXT_TEMP: AtomicU64 = AtomicU64::new(0);
    let (tmp, mut file) = loop {
        let sequence = NEXT_TEMP.fetch_add(1, Ordering::Relaxed);
        let mut name = path.as_os_str().to_os_string();
        name.push(format!(".tmp.{}.{sequence}", std::process::id()));
        let tmp = PathBuf::from(name);
        match OpenOptions::new().write(true).create_new(true).open(&tmp) {
            Ok(file) => break (tmp, file),
            Err(error) if error.kind() == ErrorKind::AlreadyExists => continue,
            Err(error) => return Err(error).with_context(|| format!("create {}", tmp.display())),
        }
    };
    let result = (|| -> Result<()> {
        file.write_all(bytes)?;
        file.sync_all()?;
        drop(file);
        fs::rename(&tmp, path)?;
        #[cfg(unix)]
        File::open(
            path.parent()
                .filter(|p| !p.as_os_str().is_empty())
                .unwrap_or(Path::new(".")),
        )?
        .sync_all()?;
        Ok(())
    })();
    if result.is_err() {
        let _ = fs::remove_file(&tmp);
    }
    result.with_context(|| format!("persist paper state {}", path.display()))
}

fn load_state(path: &Path) -> Result<Option<State>> {
    match File::open(path) {
        Ok(file) => serde_json::from_reader(file).map(Some).with_context(|| {
            format!(
                "invalid paper state {}: inspect the file before restarting",
                path.display()
            )
        }),
        Err(error) if error.kind() == ErrorKind::NotFound => Ok(None),
        Err(error) => Err(error).with_context(|| format!("open paper state {}", path.display())),
    }
}

struct Lock(PathBuf);
impl Drop for Lock {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.0);
    }
}

fn create_lock(path: &Path) -> std::io::Result<Lock> {
    let mut file = OpenOptions::new().write(true).create_new(true).open(path)?;
    let guard = Lock(path.to_owned());
    writeln!(file, "{}", std::process::id())?;
    Ok(guard)
}

fn lock_pid(path: &Path) -> Result<u32> {
    let invalid = || {
        format!("cannot acquire {}: corrupt or unreadable lock; inspect and remove it only after confirming no paper process is active",path.display())
    };
    let raw = fs::read_to_string(path).with_context(invalid)?;
    raw.trim()
        .parse::<i32>()
        .ok()
        .filter(|pid| *pid > 0)
        .map(|pid| pid as u32)
        .with_context(invalid)
}

fn acquire_lock(lock: &Path) -> Result<(Lock, Option<u32>)> {
    match create_lock(lock) {
        Ok(guard) => return Ok((guard, None)),
        Err(error) if error.kind() != ErrorKind::AlreadyExists => {
            return Err(error).with_context(|| format!("cannot acquire {}", lock.display()))
        }
        Err(_) => {}
    }
    let pid = lock_pid(lock)?;
    ensure!(
        !os_support::pid_is_alive(pid),
        "cannot acquire {}: already held by active pid {pid}",
        lock.display()
    );

    // Serialize stale inspection and removal so two recoverers cannot
    // unlink a replacement lock created by the other contender.
    let recovery = lock.with_extension("lock.recovery");
    let _recovery=create_lock(&recovery).with_context(||format!(
        "cannot acquire recovery lock {}; inspect and remove it only after confirming no recovery is active",recovery.display()
    ))?;
    let current = lock_pid(lock)?;
    ensure!(
        current == pid && !os_support::pid_is_alive(current),
        "cannot acquire {}: lock owner changed during recovery",
        lock.display()
    );
    fs::remove_file(lock).with_context(|| format!("remove stale lock {}", lock.display()))?;
    let guard =
        create_lock(lock).with_context(|| format!("cannot reacquire {}", lock.display()))?;
    Ok((guard, Some(pid)))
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
pub fn run(
    cfg: Config,
    duration: u64,
    interval: f64,
    run_dir: Option<&Path>,
    record_books: bool,
) -> Result<()> {
    ensure!(
        duration > 0 && interval.is_finite() && interval > 0.,
        "duration and interval must be positive"
    );
    let interval = Duration::try_from_secs_f64(interval)?;
    ensure!(
        !interval.is_zero(),
        "interval-seconds is below clock resolution"
    );
    let until = Instant::now()
        .checked_add(Duration::from_secs(duration))
        .context("duration too long")?;
    let logs = run_dir
        .map(Path::to_owned)
        .unwrap_or_else(|| cfg.repo_root.join("paper/logs"));
    let state_dir = run_dir
        .map(Path::to_owned)
        .unwrap_or_else(|| cfg.repo_root.join("paper/state"));
    fs::create_dir_all(&logs)?;
    fs::create_dir_all(&state_dir)?;
    os_support::install_signal_handlers();
    let path = state_dir.join("state.json");
    let lock = state_dir.join("paper.lock");
    let (_guard, recovered_pid) = acquire_lock(&lock)?;
    let old = load_state(&path)?;
    let mut e = Engine::new(cfg, old, now())?;
    let http = PublicClient::new()?;
    let mut cache = MarketCache::default();
    let events = logs.join("events.jsonl");
    if let Some(stale_pid) = recovered_pid {
        event(
            &events,
            json!({"type":"stale_lock_recovered","stale_pid":stale_pid}),
            now(),
        )?;
    }
    event(
        &events,
        json!({"type":"paper_start","strategy":e.cfg.strategy,"duration_seconds":duration,"interval_seconds":interval.as_secs_f64(),"wall_clock":true,"record_books":record_books}),
        now(),
    )?;
    let mut polls_completed = 0_u64;
    let mut poll_empty_count = 0_u64;
    let mut total_fetch_errors = 0_u64;
    let mut frames_recorded = 0_u64;
    while Instant::now() < until && !STOP_REQUESTED.load(Ordering::SeqCst) {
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
        total_fetch_errors += errors.len() as u64;
        for err in &errors {
            event(&events, json!({"type":"snapshot_failed","error":err}), ms)?;
        }
        if markets.is_empty() {
            poll_empty_count += 1;
            e.clear_confirmation();
            event(&events, json!({"type":"poll_empty","errors":errors}), ms)?;
        } else {
            if record_books {
                super::record::append_frame(&logs.join("snapshots.jsonl"), ms, &markets)?;
                frames_recorded += 1;
            }
            e.step(&markets, ms)?;
            persist(&path, &e.state)?;
            log_step(&logs, &mut e, &markets, ms)?;
        }
        event(
            &events,
            json!({"type":"poll_end","snapshots":markets.len(),"errors":errors.len(),"fetch_ms":fetch.as_millis(),"elapsed_ms":start.elapsed().as_millis()}),
            now(),
        )?;
        polls_completed += 1;
        ensure!(
            e.state.residuals.is_empty(),
            "paper stopped with unresolved leg, see state.json"
        );
        let sleep_for = interval
            .saturating_sub(start.elapsed())
            .min(until.saturating_duration_since(Instant::now()));
        let wake_at = Instant::now() + sleep_for;
        while Instant::now() < wake_at && !STOP_REQUESTED.load(Ordering::SeqCst) {
            std::thread::sleep(
                Duration::from_millis(200).min(wake_at.saturating_duration_since(Instant::now())),
            );
        }
    }
    let stop_reason = if STOP_REQUESTED.load(Ordering::SeqCst) {
        "signal"
    } else {
        "duration_elapsed"
    };
    event(
        &events,
        json!({
            "type":"paper_stop",
            "reason":stop_reason,
            "polls_completed":polls_completed,
            "poll_empty_count":poll_empty_count,
            "total_fetch_errors":total_fetch_errors,
            "frames_recorded":frames_recorded,
            "soft_circuit":e.state.risk.soft_circuit,
            "hard_circuit":e.state.risk.hard_circuit,
            "unresolved_exposure":!e.state.residuals.is_empty(),
            "open_positions":e.state.portfolio.positions.len(),
            "pending_okx":e.state.pending_okx_len(),
            "pending_hl":e.state.pending_hl_len()
        }),
        now(),
    )?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn atomic_state_replacement_preserves_positions_and_pending_funding() -> Result<()> {
        use crate::{paper::acceptance::fixture, timeutil::HOUR_MS};
        let dir = crate::download::report_directory(&std::env::temp_dir())?;
        let path = dir.join("state.json");
        let cfg = crate::config::load_config(None)?;
        let boundary = 8 * HOUR_MS;
        let mut engine = Engine::new(cfg.clone(), None, boundary - 100000)?;
        assert!(load_state(&path)?.is_none());
        persist(&path, &engine.state)?;
        for ts in [boundary - 100000, boundary - 90000, boundary] {
            let mut markets = fixture(ts, 99.5, 100.);
            markets.get_mut("BTC").unwrap().snap.okx_funding_time_ms = Some(if ts < boundary {
                boundary
            } else {
                boundary + 8 * HOUR_MS
            });
            engine.step(&markets, ts)?;
        }
        engine.state.risk.hard_circuit = true;
        assert_eq!(engine.state.portfolio.positions.len(), 1);
        assert_eq!(
            (
                engine.state.pending_okx_len(),
                engine.state.pending_hl_len()
            ),
            (1, 1)
        );
        persist(&path, &engine.state)?;
        let restored = Engine::new(cfg.clone(), load_state(&path)?, boundary + 5000)?;
        assert_eq!(
            serde_json::to_value(&restored.state)?,
            serde_json::to_value(&engine.state)?
        );
        assert_eq!(fs::read_dir(&dir)?.count(), 1);
        let mut other = cfg.clone();
        other.strategy = "funding_carry".into();
        assert!(Engine::new(other, load_state(&path)?, boundary)
            .err()
            .unwrap()
            .to_string()
            .contains("another strategy"));
        let blocked = dir.join("blocked");
        fs::create_dir(&blocked)?;
        assert!(persist(&blocked, &engine.state).is_err());
        assert_eq!(fs::read_dir(&dir)?.count(), 2);
        fs::write(&path, b"{\"portfolio\":")?;
        let error = run(cfg, 1, 1., Some(&dir), false).unwrap_err();
        assert!(error.to_string().contains("invalid paper state"));
        assert_eq!(fs::read(&path)?, b"{\"portfolio\":");
        assert!(!dir.join("paper.lock").exists());
        assert!(!dir.join("events.jsonl").exists());
        fs::remove_dir_all(dir)?;
        Ok(())
    }

    #[test]
    fn corrupt_locks_fail_closed_and_live_lock_has_one_owner() -> Result<()> {
        let dir = crate::download::report_directory(&std::env::temp_dir())?;
        let lock = dir.join("paper.lock");
        for content in ["", "garbage", "0", "-1", "4294967295"] {
            fs::write(&lock, content)?;
            let error = acquire_lock(&lock).err().unwrap();
            assert!(error.to_string().contains("inspect and remove"));
            assert_eq!(fs::read_to_string(&lock)?, content);
        }
        fs::remove_file(&lock)?;
        let start = std::sync::Barrier::new(2);
        let finish = std::sync::Barrier::new(2);
        let acquired = std::thread::scope(|scope| {
            let workers: Vec<_> = (0..2)
                .map(|_| {
                    scope.spawn(|| {
                        start.wait();
                        let ownership = acquire_lock(&lock);
                        finish.wait();
                        ownership.is_ok()
                    })
                })
                .collect();
            workers
                .into_iter()
                .filter_map(|worker| worker.join().unwrap().then_some(()))
                .count()
        });
        assert_eq!(acquired, 1);
        assert!(!lock.exists());
        fs::remove_dir_all(dir)?;
        Ok(())
    }

    #[cfg(unix)]
    #[test]
    fn lock_rejects_live_pid_and_recovers_stale_pid() {
        let dir = crate::download::report_directory(&std::env::temp_dir()).unwrap();
        let lock = dir.join("paper.lock");
        {
            let (_guard, recovered) = acquire_lock(&lock).unwrap();
            assert_eq!(recovered, None);
            assert!(acquire_lock(&lock).is_err());
        }
        assert!(!lock.exists());
        // Simulate a dead process leaving a stale lockfile behind.
        fs::write(&lock, "999999\n").unwrap();
        let (_guard, recovered) = acquire_lock(&lock).unwrap();
        assert_eq!(recovered, Some(999_999));
        drop(_guard);
        fs::remove_dir_all(dir).unwrap();
    }
}
