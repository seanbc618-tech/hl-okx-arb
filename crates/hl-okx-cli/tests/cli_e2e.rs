use serde_json::Value;
use std::{
    fs,
    path::{Path, PathBuf},
    process::{Command, Output},
    sync::atomic::{AtomicUsize, Ordering},
};

fn repo() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../..")
        .canonicalize()
        .unwrap()
}

fn cli() -> Command {
    let mut command = Command::new(env!("CARGO_BIN_EXE_hl-okx-arb"));
    command.current_dir(repo());
    for key in [
        "HTTPS_PROXY",
        "https_proxy",
        "HTTP_PROXY",
        "http_proxy",
        "ALL_PROXY",
        "all_proxy",
    ] {
        command.env(key, "http://127.0.0.1:1");
    }
    command.env_remove("NO_PROXY").env_remove("no_proxy");
    command
}

struct Temp(PathBuf);
impl Temp {
    fn new() -> Self {
        static NEXT: AtomicUsize = AtomicUsize::new(0);
        loop {
            let path = std::env::temp_dir().join(format!(
                "hl-okx-cli-e2e-{}-{}",
                std::process::id(),
                NEXT.fetch_add(1, Ordering::Relaxed)
            ));
            match fs::create_dir(&path) {
                Ok(()) => return Self(path),
                Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => continue,
                Err(e) => panic!("create {}: {e}", path.display()),
            }
        }
    }

    fn write(&self, name: &str, content: &str) -> PathBuf {
        let path = self.0.join(name);
        fs::write(&path, content).unwrap();
        path
    }

    fn recording(&self) -> PathBuf {
        self.write(
            "snapshots.jsonl",
            "{\"schema_version\":1,\"ts_ms\":1000,\"markets\":{}}\n",
        )
    }
}
impl Drop for Temp {
    fn drop(&mut self) {
        fs::remove_dir_all(&self.0).expect("remove isolated CLI test directory");
    }
}

fn run(command: &mut Command) -> Output {
    command.output().expect("run CLI")
}

fn success(output: &Output) {
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
}

fn refusal(output: &Output, expected: &str) {
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(!output.status.success(), "expected refusal: {expected}");
    assert!(stderr.contains(expected), "{stderr}");
}

#[test]
fn list_strategies_and_accept_succeed() {
    let output = run(cli().arg("list-strategies"));
    success(&output);
    assert!(String::from_utf8_lossy(&output.stdout).contains("hl_okx_basis"));
    let output = run(cli().arg("accept"));
    success(&output);
    let doc: Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(doc["ok"], true);
}

#[test]
fn backtest_refresh_is_refused() {
    refusal(&run(cli().args(["backtest", "--refresh"])), "refusing");
}

#[test]
fn protected_dirs_are_refused() {
    let root = repo();
    let traversal = PathBuf::from("..")
        .join(root.file_name().unwrap())
        .join("research");
    for dest in [
        PathBuf::from("paper/reports"),
        PathBuf::from("backtest/data"),
        PathBuf::from("research"),
        traversal,
    ] {
        for (subcommand, flag, required) in [
            ("backtest", "--reports-dir", &[][..]),
            (
                "replay-l2",
                "--reports-dir",
                &["--input", "missing.jsonl"][..],
            ),
            (
                "paper-report",
                "--reports-dir",
                &["--run-dir", "missing-run"][..],
            ),
            ("paper", "--run-dir", &[][..]),
            ("download", "--output-dir", &[][..]),
        ] {
            let output = run(cli().arg(subcommand).args(required).arg(flag).arg(&dest));
            refusal(&output, "contains historical artifacts");
        }
    }
}

#[test]
fn directional_and_cross_venue_strategies_rejected_by_paper_and_replay() {
    let temp = Temp::new();
    let paper = temp.0.join("paper");
    refusal(
        &run(cli()
            .args(["paper", "--strategy", "directional_carry", "--run-dir"])
            .arg(&paper)),
        "directional_carry",
    );
    let reports = temp.0.join("reports");
    let output = run(cli()
        .args(["replay-l2", "--strategy", "cross_venue_basis", "--input"])
        .arg(temp.recording())
        .arg("--reports-dir")
        .arg(&reports));
    refusal(&output, "cross_venue_basis");
    assert!(!paper.join("events.jsonl").exists());
    assert!(!reports.exists());
}

fn report(output: Output, stem: &str, root: &Path) -> Value {
    success(&output);
    let stdout = output.stdout;
    let doc: Value = serde_json::from_slice(&stdout).unwrap();
    let directory = Path::new(doc["report_dir"].as_str().unwrap());
    assert_eq!(directory.parent(), Some(root));
    assert!(directory
        .file_name()
        .unwrap()
        .to_string_lossy()
        .starts_with("run_"));
    let artifact: Value =
        serde_json::from_slice(&fs::read(directory.join(format!("{stem}.json"))).unwrap()).unwrap();
    assert_eq!(artifact, doc);
    assert!(fs::read_to_string(directory.join(format!("{stem}.md")))
        .unwrap()
        .starts_with("# "));
    doc
}

#[test]
fn replay_l2_and_paper_report_cli_end_to_end() {
    let temp = Temp::new();
    let reports = temp.0.join("reports");
    let output = run(cli()
        .args(["replay-l2", "--input"])
        .arg(temp.recording())
        .arg("--reports-dir")
        .arg(&reports));
    assert_eq!(report(output, "replay_l2", &reports)["frames"], 1);
    temp.write(
        "events.jsonl",
        "{\"type\":\"paper_start\",\"ts_ms\":1000}\n{\"type\":\"paper_stop\",\"ts_ms\":2000}\n",
    );
    temp.write("equity.csv","ts_ms,equity,fees,funding,spread_pnl,unrealized,usdc_usdt,n_positions,soft_circuit,hard_circuit,okx_usdt,hl_usdc\n1000,10000,0,0,0,0,1,0,false,false,5000,5000\n");
    temp.write("signals.csv","ts_ms,coin,action,reason,exec_losh_bps,exec_lhso_bps,edge_losh_bps,edge_lhso_bps,threshold_bps,details_json\n1000,BTC,flat,below,1,2,3,4,32,{}\n");
    let output = run(cli()
        .args(["paper-report", "--run-dir"])
        .arg(&temp.0)
        .arg("--reports-dir")
        .arg(&reports));
    let doc = report(output, "paper_report", &reports);
    assert_eq!(doc["clean_stop"], true);
    assert_eq!(doc["signal_rows"], 1);
    assert_eq!(doc["anomalies"]["slowest_polls"], serde_json::json!([]));
    assert!(doc["anomalies"]["max_drawdown_episode"].is_null());
    let dir = Path::new(doc["report_dir"].as_str().unwrap());
    assert!(fs::read_to_string(dir.join("paper_report.md"))
        .unwrap()
        .contains("## Anomalies"));
}

#[cfg(unix)]
#[test]
fn paper_sigterm_graceful_stop_and_lock_cleanup() {
    use std::{
        process::Child,
        thread,
        time::{Duration, Instant},
    };

    struct Running(Child);
    impl Drop for Running {
        fn drop(&mut self) {
            if matches!(self.0.try_wait(), Ok(None)) {
                let _ = self.0.kill();
                let _ = self.0.wait();
            }
        }
    }

    fn wait_until(mut ready: impl FnMut() -> bool) {
        let deadline = Instant::now() + Duration::from_secs(5);
        while !ready() {
            assert!(
                Instant::now() < deadline,
                "paper command did not reach expected state within 5 seconds"
            );
            thread::sleep(Duration::from_millis(50));
        }
    }

    let temp = Temp::new();
    let lock = temp.0.join("paper.lock");
    let events = temp.0.join("events.jsonl");
    let mut child = Running(
        cli()
            .args([
                "paper",
                "--duration-seconds",
                "30",
                "--interval-seconds",
                "2",
                "--run-dir",
            ])
            .arg(&temp.0)
            .spawn()
            .unwrap(),
    );
    wait_until(|| {
        assert!(
            child.0.try_wait().unwrap().is_none(),
            "paper exited before startup"
        );
        lock.is_file()
            && fs::read_to_string(&events).is_ok_and(|log| log.contains("\"type\":\"paper_start\""))
    });
    let signal = Command::new("kill")
        .args(["-TERM", &child.0.id().to_string()])
        .output()
        .unwrap();
    success(&signal);
    let mut exit = None;
    wait_until(|| {
        exit = child.0.try_wait().unwrap();
        exit.is_some()
    });
    assert!(exit.unwrap().success());
    assert!(!lock.exists());
    let stop = paper_stop(&events);
    assert_eq!(stop["reason"], "signal");
    assert_eq!(stop["open_positions"], 0);
    assert_eq!(stop["hard_circuit"], false);
}

fn paper_stop(events: &Path) -> Value {
    fs::read_to_string(events)
        .unwrap()
        .lines()
        .map(|line| serde_json::from_str::<Value>(line).unwrap())
        .find(|event| event["type"] == "paper_stop")
        .expect("paper_stop event")
}

#[test]
fn paper_duration_expiry_emits_structured_stop_summary() {
    let temp = Temp::new();
    let output = run(cli()
        .args([
            "paper",
            "--duration-seconds",
            "1",
            "--interval-seconds",
            "1",
            "--run-dir",
        ])
        .arg(&temp.0));
    success(&output);
    assert!(!temp.0.join("paper.lock").exists());
    let events = temp.0.join("events.jsonl");
    let stop = paper_stop(&events);
    assert_eq!(stop["reason"], "duration_elapsed");
    assert!(stop["polls_completed"].as_u64().unwrap() >= 1);
    assert_eq!(stop["poll_empty_count"], stop["polls_completed"]);
    assert!(stop["total_fetch_errors"].as_u64().unwrap() > 0);
    assert_eq!(stop["frames_recorded"], 0);
    assert_eq!(stop["open_positions"], 0);
    assert_eq!(stop["soft_circuit"], false);
    assert_eq!(stop["hard_circuit"], false);
    assert_eq!(stop["unresolved_exposure"], false);
}

#[test]
fn scan_watch_validates_before_creating_reports() {
    let temp = Temp::new();
    let reports = temp.0.join("reports");
    let output = run(cli()
        .args([
            "scan",
            "--watch",
            "--duration-seconds",
            "0",
            "--reports-dir",
        ])
        .arg(&reports));
    refusal(&output, "duration-seconds must be positive");
    assert!(!reports.exists());
    refusal(
        &run(cli().args(["scan", "--watch", "--reports-dir", "paper/reports"])),
        "contains historical artifacts",
    );
}

#[test]
fn replay_compare_and_grid_validate_offline() {
    let temp = Temp::new();
    let input = temp.recording();
    let reports = temp.0.join("reports");
    let output = run(cli()
        .args(["replay-l2", "--compare-strategies", "--input"])
        .arg(&input)
        .arg("--reports-dir")
        .arg(&reports));
    let doc = report(output, "replay_l2_compare", &reports);
    assert_eq!(doc["runs"].as_array().unwrap().len(), 3);
    let rejected = temp.0.join("rejected");
    let output = run(cli()
        .args(["replay-l2", "--entry-bps-grid", "10", "--input"])
        .arg(&input)
        .arg("--reports-dir")
        .arg(&rejected));
    refusal(&output, "below locked floor");
    assert!(!rejected.exists());
    let output = run(cli()
        .args([
            "replay-l2",
            "--compare-strategies",
            "--strategy",
            "hl_okx_basis",
            "--input",
        ])
        .arg(&input)
        .arg("--reports-dir")
        .arg(&rejected));
    refusal(&output, "cannot be used with");
    assert!(!rejected.exists());
}

#[test]
fn paper_report_compares_run_directories_offline() {
    let first = Temp::new();
    let second = Temp::new();
    for dir in [&first, &second] {
        dir.write("events.jsonl","{\"type\":\"paper_start\",\"ts_ms\":1000}\n{\"type\":\"paper_stop\",\"ts_ms\":3600000}\n");
        dir.write("equity.csv","ts_ms,equity,fees,funding,spread_pnl,unrealized,usdc_usdt,n_positions,soft_circuit,hard_circuit,okx_usdt,hl_usdc\n1000,10000,0,0,0,0,1,0,false,false,5000,5000\n");
        dir.write("signals.csv","ts_ms,coin,action,reason,exec_losh_bps,exec_lhso_bps,edge_losh_bps,edge_lhso_bps,threshold_bps,details_json\n");
    }
    let reports = first.0.join("reports");
    let output = run(cli()
        .args(["paper-report", "--run-dir"])
        .arg(&first.0)
        .arg("--compare-dir")
        .arg(&second.0)
        .arg("--reports-dir")
        .arg(&reports));
    let doc = report(output, "paper_report_compare", &reports);
    assert_eq!(doc["runs"].as_array().unwrap().len(), 2);
    assert_eq!(doc["runs"][0]["hourly"].as_array().unwrap().len(), 2);
}

#[test]
fn watch_report_merges_inputs_and_guards_reports_dir() {
    let temp = Temp::new();
    let a = temp.write(
        "a.jsonl",
        "{\"ts_ms\":1000,\"ok\":true,\"scored_pairs\":[]}\n",
    );
    let b = temp.write(
        "b.jsonl",
        "{\"ts_ms\":1000,\"ok\":false,\"scored_pairs\":[]}\n",
    );
    let reports = temp.0.join("reports");
    let output = run(cli()
        .args(["watch-report", "--input"])
        .arg(&a)
        .arg("--input")
        .arg(&b)
        .arg("--reports-dir")
        .arg(&reports));
    let doc = report(output, "watch_report", &reports);
    assert_eq!(doc["sessions"], 2);
    assert_eq!(doc["samples_total"], 2);
    assert_eq!(doc["samples_failed"], 1);
    let sessions = doc["sessions_summary"].as_array().unwrap();
    assert_eq!(sessions.len(), 2);
    assert_eq!(sessions[0]["path"], serde_json::json!(a));
    assert_eq!(sessions[0]["start_ts_ms"], 1000);
    assert_eq!(sessions[0]["end_ts_ms"], 1000);
    assert_eq!(sessions[0]["start_bjt"], "1970-01-01 08:00:01");
    assert_eq!(sessions[0]["duration_seconds"], 0.0);
    assert!(sessions[0]["max_gap_seconds"].is_null());
    assert_eq!(sessions[0]["pairs_scored_avg"], 0.0);
    assert_eq!(sessions[1]["path"], serde_json::json!(b));
    assert_eq!(sessions[1]["samples_failed"], 1);
    assert_eq!(sessions[1]["clearing_observations"], 0);
    assert!(sessions[1]["best_pair"].is_null());
    let dir = Path::new(doc["report_dir"].as_str().unwrap());
    let markdown = fs::read_to_string(dir.join("watch_report.md")).unwrap();
    assert!(markdown.contains("## Sessions"));
    assert!(
        markdown.contains("b.jsonl | 1970-01-01 08:00:01 – 1970-01-01 08:00:01 | 0.00 | 0/1 | 1 |")
    );
    refusal(
        &run(cli()
            .args(["watch-report", "--input"])
            .arg(&a)
            .args(["--reports-dir", "paper/reports"])),
        "contains historical artifacts",
    );
}

#[test]
fn archive_inspect_checks_frozen_btc_and_guards_output() {
    let output = run(cli().args([
        "archive-inspect",
        "--path",
        "backtest/data/btc_30d.json",
        "--strict",
    ]));
    success(&output);
    let doc: Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(doc["complete"], true);
    assert_eq!(doc["archives"][0]["okx_candles"]["matched_count"], 720);
    assert!(doc.get("report_dir").is_none());
    let temp = Temp::new();
    let broken = temp.write("broken.json", "{");
    let out = temp.0.join("reports");
    let invalid = run(cli()
        .args(["archive-inspect", "--strict", "--path"])
        .arg(&broken)
        .arg("--reports-dir")
        .arg(&out));
    refusal(&invalid, "strict validation");
    assert!(!out.exists());
    assert_eq!(
        serde_json::from_slice::<Value>(&invalid.stdout).unwrap()["archives"][0]["kind"],
        "invalid"
    );
    refusal(
        &run(cli()
            .args(["archive-inspect", "--path"])
            .arg(&broken)
            .args(["--reports-dir", "backtest/data"])),
        "contains historical artifacts",
    );
}

#[test]
fn config_check_reports_valid_and_tampered_configurations() {
    let output = run(cli().arg("config-check"));
    success(&output);
    let report: Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(report["ok"], true);

    let dir = Temp::new();
    let original = fs::read_to_string(repo().join("paper/config.yaml")).unwrap();
    let invalid = dir.write(
        "config.yaml",
        &original.replacen("leverage: 2", "leverage: 4", 1),
    );
    let output = run(cli().args(["config-check", "--config"]).arg(&invalid));
    assert!(!output.status.success());
    let report: Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(report["ok"], false);
    assert!(
        String::from_utf8_lossy(&output.stderr).contains("shared_risk_caps, capital_and_margin")
    );
    assert_eq!(fs::read_dir(&dir.0).unwrap().count(), 1);

    let malformed = dir.write("broken.yaml", "risk: [");
    let output = run(cli().args(["config-check", "--config"]).arg(malformed));
    assert!(!output.status.success());
    assert!(String::from_utf8_lossy(&output.stderr).contains("parse config yaml"));
}

#[test]
fn stress_l2_stdout_reports_and_protected_paths() {
    let dir = Temp::new();
    let output = run(cli()
        .current_dir(&dir.0)
        .env("HL_OKX_ROOT", repo())
        .arg("stress-l2"));
    success(&output);
    let report: Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(report["ok"], true);
    assert!(report["report_dir"].is_null());
    assert_eq!(fs::read_dir(&dir.0).unwrap().count(), 0);

    let output = run(cli().args(["stress-l2", "--reports-dir"]).arg(&dir.0));
    success(&output);
    let report: Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(report["scenarios_passed"], 6);
    let folder = Path::new(report["report_dir"].as_str().unwrap());
    assert!(folder.join("stress_l2.json").is_file());
    assert!(folder.join("stress_l2.md").is_file());

    let refused = run(cli().args(["stress-l2", "--reports-dir", "paper/reports"]));
    assert!(!refused.status.success());
    assert!(refused.stdout.is_empty());
}

#[test]
fn replay_multiple_inputs_and_window_in_all_modes() {
    let tmp = Temp::new();
    let a = tmp.recording();
    let b = tmp.write("b.jsonl", "{\"schema_version\":1,\"ts_ms\":2000,\"markets\":{}}\n{\"schema_version\":1,\"ts_ms\":3000,\"markets\":{}}\n");
    for flags in [
        &[][..],
        &["--compare-strategies"][..],
        &["--entry-bps-grid", "32,36"][..],
    ] {
        let output = run(cli()
            .args(["replay-l2", "--input"])
            .arg(&a)
            .arg("--input")
            .arg(&b)
            .args(["--start-ms", "1000", "--end-ms", "2000", "--reports-dir"])
            .arg(tmp.0.join("reports"))
            .args(flags));
        success(&output);
        let doc: Value = serde_json::from_slice(&output.stdout).unwrap();
        assert_eq!(doc["sessions"], 2);
        assert_eq!(doc["input_path"], serde_json::json!(a));
        assert_eq!(doc["input_paths"], serde_json::json!([a, b]));
        assert_eq!(doc["window_start_ms"], 1000);
        assert_eq!(doc["window_end_ms"], 2000);
        if let Some(runs) = doc["runs"].as_array() {
            assert_eq!(runs.len(), if flags.len() == 1 { 3 } else { 2 });
            for outcome in runs {
                assert_eq!(outcome["frames"], 2);
            }
        } else {
            assert_eq!(doc["frames"], 2);
            assert_eq!(doc["net_pnl"], 0.);
        }
    }
}

#[test]
fn replay_window_validation_does_not_create_reports() {
    let tmp = Temp::new();
    let a = tmp.recording();
    let b = tmp.write(
        "b.jsonl",
        "{\"schema_version\":1,\"ts_ms\":2000,\"markets\":{}}\n",
    );
    let overlap = tmp.write(
        "overlap.jsonl",
        "{\"schema_version\":1,\"ts_ms\":1000,\"markets\":{}}\n",
    );
    let corrupt = tmp.write(
        "corrupt.jsonl",
        "{\"schema_version\":1,\"ts_ms\":2000,\"markets\":{}}\n{broken\n",
    );
    let schema = tmp.write(
        "schema.jsonl",
        "{\"schema_version\":99,\"ts_ms\":2000,\"markets\":{}}\n",
    );
    let reversed=tmp.write("reversed.jsonl","{\"schema_version\":1,\"ts_ms\":3000,\"markets\":{}}\n{\"schema_version\":1,\"ts_ms\":2000,\"markets\":{}}\n");
    let reports = tmp.0.join("never-created");
    for (left, right, start, end, error) in [
        (&a, &b, "2000", "1000", "start-ms cannot exceed end-ms"),
        (&b, &a, "1000", "2000", "out of chronological order"),
        (&a, &overlap, "1000", "1000", "sessions overlap"),
        (
            &a,
            &b,
            "4000",
            "5000",
            "recording contains 0 frames in selected window",
        ),
        (&a, &corrupt, "1000", "1000", "market frame line 2"),
        (
            &a,
            &schema,
            "1000",
            "1000",
            "unsupported market frame schema_version",
        ),
        (&a, &reversed, "1000", "1000", "non-increasing timestamp"),
    ] {
        refusal(
            &run(cli()
                .args(["replay-l2", "--input"])
                .arg(left)
                .arg("--input")
                .arg(right)
                .args(["--start-ms", start, "--end-ms", end, "--reports-dir"])
                .arg(&reports)),
            error,
        );
        assert!(!reports.exists());
    }
}

#[test]
fn doctor_is_offline_and_only_writes_when_requested() {
    let tmp = Temp::new();
    let root = &tmp.0;
    for directory in ["paper/reports", "paper/state", "backtest/data", "research"] {
        fs::create_dir_all(root.join(directory)).unwrap();
    }
    for file in ["paper/config.yaml", "backtest/data/btc_30d.json"] {
        fs::copy(repo().join(file), root.join(file)).unwrap();
    }
    tmp.write("paper/state/paper.lock", "test lock");
    let doctor = || {
        let mut command = cli();
        command
            .current_dir(root)
            .env("HL_OKX_ROOT", root)
            .arg("doctor");
        command
    };
    let output = run(&mut doctor());
    success(&output);
    let doc: Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(doc["ok"], true);
    assert_eq!(doc["checks_passed"], 5);
    assert_eq!(doc["default_lock_present"], true);
    assert!(doc["report_dir"].is_null());
    assert!(root
        .join("paper/reports")
        .read_dir()
        .unwrap()
        .next()
        .is_none());
    assert_eq!(root.join("paper/state").read_dir().unwrap().count(), 1);

    let reports = root.join("explicit");
    let doc = report(
        run(doctor().arg("--reports-dir").arg(&reports)),
        "doctor",
        &reports,
    );
    assert_eq!(doc["ok"], true);
    refusal(
        &run(doctor().args(["--reports-dir", "paper/reports"])),
        "historical artifacts",
    );
    assert!(root
        .join("paper/reports")
        .read_dir()
        .unwrap()
        .next()
        .is_none());

    tmp.write("paper/config.yaml", "broken: [");
    let output = run(&mut doctor());
    assert!(!output.status.success());
    let doc: Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(doc["ok"], false);
    assert_eq!(doc["checks_total"], 5);
    assert_eq!(doc["checks_passed"], 2);
    assert_eq!(doc["checks"][3]["name"], "frozen_btc_archive");
    assert_eq!(doc["checks"][4]["ok"], true);
}

#[test]
fn snapshots_inspect_is_read_only_and_strict_failures_create_no_reports() {
    let tmp = Temp::new();
    let input = tmp.recording();
    let bytes = fs::read(&input).unwrap();
    let output = run(cli()
        .args(["snapshots-inspect", "--input"])
        .arg(&input)
        .arg("--strict"));
    success(&output);
    let doc: Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(doc["ok"], true);
    assert_eq!(doc["sessions"][0]["frames"], 1);
    assert!(doc["report_dir"].is_null());
    assert_eq!(doc["summary"]["sessions_valid"], 1);
    assert_eq!(doc["summary"]["total_frames"], 1);
    assert_eq!(doc["summary"]["total_empty_frames"], 1);
    assert_eq!(doc["summary"]["transitions"], serde_json::json!([]));
    assert_eq!(tmp.0.read_dir().unwrap().count(), 1);
    assert_eq!(fs::read(&input).unwrap(), bytes);
    let corrupt = tmp.write("corrupt.jsonl", "{");
    let reports = tmp.0.join("reports");
    let output = run(cli()
        .args(["snapshots-inspect", "--input"])
        .arg(&input)
        .arg("--input")
        .arg(&corrupt)
        .args(["--strict", "--reports-dir"])
        .arg(&reports));
    refusal(&output, "strict validation");
    let doc: Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(doc["sessions"][0]["valid"], true);
    assert_eq!(doc["sessions"][1]["valid"], false);
    assert!(!reports.exists());
    refusal(
        &run(cli()
            .args(["snapshots-inspect", "--input"])
            .arg(&input)
            .args(["--reports-dir", "paper/reports"])),
        "historical artifacts",
    );
    let doc = report(
        run(cli()
            .args(["snapshots-inspect", "--input"])
            .arg(&corrupt)
            .arg("--reports-dir")
            .arg(&reports)),
        "snapshots_inspect",
        &reports,
    );
    assert_eq!(doc["ok"], false);
    assert_eq!(doc["summary"]["sessions_invalid"], 1);
    let dir = Path::new(doc["report_dir"].as_str().unwrap());
    let markdown = fs::read_to_string(dir.join("snapshots_inspect.md")).unwrap();
    assert!(markdown.contains("## Sessions"));
    assert!(markdown.contains("corrupt.jsonl | false | 0 | 0 |"));
    assert_eq!(fs::read_to_string(corrupt).unwrap(), "{");
}

#[test]
fn root_help_lists_documented_core_commands() {
    let output = run(cli().arg("--help"));
    success(&output);
    let help = String::from_utf8(output.stdout).unwrap();
    let commands = help
        .split("Commands:")
        .nth(1)
        .unwrap()
        .split("Options:")
        .next()
        .unwrap();
    for name in [
        "doctor",
        "config-check",
        "stress-l2",
        "archive-inspect",
        "snapshots-inspect",
        "replay-l2",
        "paper-report",
        "watch-report",
        "global-scan",
        "global-watch",
        "global-watch-report",
        "global-carry",
        "global-carry-matrix",
        "global-portfolio",
        "scan",
        "paper",
        "accept",
        "backtest",
        "backtest-compare",
        "download",
    ] {
        assert!(
            commands
                .lines()
                .any(|line| line.split_whitespace().next() == Some(name)),
            "missing help entry for {name}"
        );
    }
}

#[test]
fn replay_export_csv_is_opt_in_and_batch_paths_are_distinct() {
    let tmp = Temp::new();
    let input = tmp.recording();
    let reports = tmp.0.join("reports");
    let command = || {
        let mut cmd = cli();
        cmd.args(["replay-l2", "--input"])
            .arg(&input)
            .args(["--export-csv", "--reports-dir"])
            .arg(&reports);
        cmd
    };
    let single = report(run(&mut command()), "replay_l2", &reports);
    let batch = report(
        run(command().arg("--compare-strategies")),
        "replay_l2_compare",
        &reports,
    );
    let runs = batch["runs"].as_array().unwrap();
    assert_eq!(runs.len(), 3);
    let mut paths = std::collections::BTreeSet::new();
    for doc in runs.iter().chain(std::iter::once(&single)) {
        for (key,header) in [
            ("equity_csv","ts_ms,bjt,utc,equity,drawdown_pct,fees,funding,spread_pnl,unrealized,okx_usdt,hl_usdc,usdc_usdt,open_positions,soft_circuit,hard_circuit"),
            ("trades_csv","ts_ms,bjt,utc,event_type,coin,direction,qty,okx_px,hl_px,fee,spread_pnl,funding_amount,reason"),
        ] {
            let path=Path::new(doc[key].as_str().unwrap());
            assert_eq!(path.parent().unwrap(),Path::new(doc["report_dir"].as_str().unwrap()));
            assert!(paths.insert(path));
            assert_eq!(fs::read_to_string(path).unwrap(),format!("{header}\n"));
        }
    }
    let invalid = tmp.0.join("invalid");
    refusal(
        &run(cli()
            .args([
                "replay-l2",
                "--export-csv",
                "--entry-bps-grid",
                "1",
                "--input",
            ])
            .arg(&input)
            .arg("--reports-dir")
            .arg(&invalid)),
        "below locked floor",
    );
    assert!(!invalid.exists());
}

#[test]
fn snapshots_pack_merges_filters_and_replays() {
    use serde_json::json;
    let tmp = Temp::new();
    let frame = |ts: i64, coins: &[&str]| {
        let book = json!({"bids":[{"px":99.99,"sz_base":1000.}],"asks":[{"px":100.01,"sz_base":1000.}],"ts_ms":ts,"request_sent_ms":ts});
        let markets=coins.iter().map(|&coin|(coin.into(),json!({
            "snap":{"coin":coin,"ts_ms":ts,"okx_bid":99.99,"okx_ask":100.01,"okx_mid":100.,"hl_bid":99.99,"hl_ask":100.01,"hl_mid":100.,
                "okx_book":book,"hl_book":book,"usdc_usdt_mid":1.},
            "okx_tiers":[],"hl_tiers":[],"settled_okx":{},"settled_hl":{}
        }))).collect::<serde_json::Map<String,Value>>();
        format!(
            "{}\n",
            json!({"schema_version":1,"ts_ms":ts,"markets":markets})
        )
    };
    let a = tmp.write(
        "a.jsonl",
        &(frame(55_000, &["ETH"]) + &frame(60_000, &["BTC", "ETH"])),
    );
    let b = tmp.write(
        "b.jsonl",
        &(frame(65_000, &["ETH"]) + &frame(70_000, &["BTC", "ETH"]) + &frame(75_000, &["BTC"])),
    );
    let dest = tmp.0.join("packed/out.jsonl");
    let output = run(cli()
        .args(["snapshots-pack", "--input"])
        .arg(&a)
        .arg("--input")
        .arg(&b)
        .args([
            "--start-ms",
            "60000",
            "--end-ms",
            "70000",
            "--coins",
            " btc ",
            "--output",
        ])
        .arg(&dest));
    success(&output);
    let doc: Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(doc["frames_read"], 5);
    assert_eq!(doc["frames_written"], 2);
    assert_eq!(doc["frames_filtered_out"], 3);
    assert_eq!(doc["coins_present"], json!(["BTC"]));
    assert_eq!(doc["bytes_written"], fs::metadata(&dest).unwrap().len());
    success(&run(cli()
        .args(["snapshots-inspect", "--strict", "--input"])
        .arg(&dest)));
    let expected = tmp.write(
        "expected.jsonl",
        &(frame(60_000, &["BTC"]) + &frame(70_000, &["BTC"])),
    );
    let replay = |input: &Path| {
        let output = run(cli()
            .args(["replay-l2", "--input"])
            .arg(input)
            .arg("--reports-dir")
            .arg(tmp.0.join("reports")));
        success(&output);
        let mut value: Value = serde_json::from_slice(&output.stdout).unwrap();
        for field in ["input_path", "input_paths", "report_dir"] {
            value.as_object_mut().unwrap().remove(field);
        }
        value
    };
    assert_eq!(replay(&dest), replay(&expected));
    assert_eq!(dest.parent().unwrap().read_dir().unwrap().count(), 1);
}

#[test]
fn snapshots_pack_refuses_invalid_inputs_without_artifacts() {
    let tmp = Temp::new();
    let a = tmp.recording();
    let corrupt = tmp.write("corrupt.jsonl", "{");
    let existing = tmp.write("existing.jsonl", "original");
    let command = || {
        let mut cmd = cli();
        cmd.args(["snapshots-pack", "--input"]).arg(&a);
        cmd
    };
    refusal(
        &run(command().arg("--output").arg(&existing)),
        "output already exists",
    );
    assert_eq!(fs::read_to_string(existing).unwrap(), "original");
    refusal(
        &run(command().args(["--output", "backtest/data/out.jsonl"])),
        "historical artifacts",
    );
    let out_dir = tmp.0.join("never-created");
    for (flags, error) in [
        (&["--coins", "SKHYNIX"][..], "blacklisted"),
        (
            &["--start-ms", "2", "--end-ms", "1"][..],
            "start-ms cannot exceed end-ms",
        ),
        (&["--start-ms", "2000"][..], "0 frames after filtering"),
    ] {
        refusal(
            &run(command()
                .args(flags)
                .arg("--output")
                .arg(out_dir.join("out.jsonl"))),
            error,
        );
        assert!(!out_dir.exists());
    }
    for (second, error) in [
        (&a, "non-increasing timestamp"),
        (&corrupt, "market frame line 1"),
    ] {
        refusal(
            &run(command()
                .arg("--input")
                .arg(second)
                .arg("--output")
                .arg(out_dir.join("out.jsonl"))),
            error,
        );
        assert!(!out_dir.exists());
    }
    assert_eq!(tmp.0.read_dir().unwrap().count(), 3);
}

#[test]
fn backtest_compare_writes_unified_frozen_btc_report() {
    let tmp = Temp::new();
    let archive = repo().join("backtest/data/btc_30d.json");
    let bytes = fs::read(&archive).unwrap();
    let reports = tmp.0.canonicalize().unwrap().join("reports");
    let doc = report(
        run(cli()
            .args(["backtest-compare", "--archive"])
            .arg(&archive)
            .arg("--reports-dir")
            .arg(&reports)),
        "backtest_compare",
        &reports,
    );
    let rows = doc["runs"].as_array().unwrap();
    assert_eq!(rows.len(), 3);
    for (row, name) in rows
        .iter()
        .zip(["hl_okx_basis", "funding_carry", "patient_funding_carry"])
    {
        assert_eq!(row["strategy"], name);
        assert_eq!(row["coin"], "BTC");
        assert_eq!(row["trades"], 0);
        assert_eq!(row["net_pnl"], 0.);
    }
    assert_eq!(fs::read(archive).unwrap(), bytes);
}

#[test]
fn backtest_compare_refuses_invalid_requests_before_writing() {
    let tmp = Temp::new();
    let archive = repo().join("backtest/data/btc_30d.json");
    let corrupt = tmp.write("corrupt.json", "{");
    let missing = tmp.0.join("missing.json");
    let reports = tmp.0.join("never-created");
    for (input, flags, error) in [
        (&archive, &["--strategy", "unknown"][..], "unknown strategy"),
        (
            &archive,
            &["--strategy", "cross_venue_basis"][..],
            "does not support linear",
        ),
        (&archive, &["--days", "0"][..], "days must be positive"),
        (&archive, &["--days", "1"][..], "must match the full"),
        (&missing, &[][..], "read archive"),
        (&corrupt, &[][..], "parse archive"),
    ] {
        refusal(
            &run(cli()
                .args(["backtest-compare", "--archive"])
                .arg(input)
                .args(flags)
                .arg("--reports-dir")
                .arg(&reports)),
            error,
        );
        assert!(!reports.exists());
    }
    refusal(
        &run(cli()
            .args(["backtest-compare", "--archive"])
            .arg(archive)
            .args(["--reports-dir", "paper/reports"])),
        "historical artifacts",
    );
}

#[test]
fn invalid_cli_arguments_fail_closed_without_creating_outputs() {
    let temp = Temp::new();
    let recording = temp.recording();
    type Case = (
        &'static [&'static str],
        &'static [&'static str],
        &'static str,
        &'static str,
    );
    let cases: &[Case] = &[
        (
            &[
                "backtest",
                "backtest-btc",
                "backtest-universe",
                "backtest-compare",
            ],
            &["--days", "0"],
            "--reports-dir",
            "days must be positive",
        ),
        (
            &[
                "backtest",
                "backtest-btc",
                "backtest-universe",
                "backtest-compare",
            ],
            &["--days", "-5"],
            "--reports-dir",
            "days must be positive",
        ),
        (
            &["download"],
            &["--days", "0"],
            "--output-dir",
            "days must be between",
        ),
        (
            &["download"],
            &["--days", "-5"],
            "--output-dir",
            "days must be between",
        ),
        (
            &["backtest", "backtest-btc", "replay-l2", "backtest-compare"],
            &["--strategy", "bogus_strat"],
            "--reports-dir",
            "unknown strategy",
        ),
        (
            &["paper"],
            &["--strategy", "bogus_strat"],
            "--run-dir",
            "unknown strategy",
        ),
        (
            &["download-venue", "download-fx"],
            &["--start-ms", "90000000", "--end-ms", "90000000"],
            "--output-dir",
            "aligned window",
        ),
        (
            &["download-venue", "download-fx"],
            &["--start-ms", "93600000", "--end-ms", "90000000"],
            "--output-dir",
            "aligned window",
        ),
        (
            &["download-venue"],
            &[
                "--start-ms",
                "90000000",
                "--end-ms",
                "93600000",
                "--venue",
                "bogus_venue",
            ],
            "--output-dir",
            "unknown venue",
        ),
        (
            &["download"],
            &["--coin", "SKHYNIX"],
            "--output-dir",
            "blacklisted",
        ),
        (
            &["download-venue"],
            &[
                "--start-ms",
                "90000000",
                "--end-ms",
                "93600000",
                "--coin",
                "SKHYNIX",
            ],
            "--output-dir",
            "blacklisted",
        ),
        (
            &["backtest"],
            &["--coin", "SKHYNIX"],
            "--reports-dir",
            "blacklisted",
        ),
        (
            &["backtest"],
            &["--venue-archive-dir", "."],
            "--reports-dir",
            "requires a cross-venue strategy",
        ),
        (
            &["backtest"],
            &["--strategy", "cross_venue_basis", "--left", "bogus_venue"],
            "--reports-dir",
            "unknown venue",
        ),
        (
            &["paper"],
            &["--duration-seconds", "18446744073709551615"],
            "--run-dir",
            "duration too long",
        ),
        (
            &["paper"],
            &["--interval-seconds", "0.00000000001"],
            "--run-dir",
            "below clock resolution",
        ),
    ];
    let check = |name, args: &[&str], flag, error| {
        let output_dir = temp.0.join("never-created");
        let mut command = cli();
        command.arg(name).args(args).arg(flag).arg(&output_dir);
        match name {
            "backtest-compare" => {
                command.args(["--archive", "backtest/data/btc_30d.json"]);
            }
            "replay-l2" => {
                command.arg("--input").arg(&recording);
            }
            "scan" => {
                command.arg("--watch");
            }
            "download-venue" => {
                if !args.contains(&"--venue") {
                    command.args(["--venue", "okx"]);
                }
                if !args.contains(&"--coin") {
                    command.args(["--coin", "BTC"]);
                }
            }
            _ => {}
        }
        refusal(&run(&mut command), error);
        assert!(
            !output_dir.exists(),
            "{name} {args:?} created an output directory"
        );
    };
    for &(names, args, flag, error) in cases {
        for &name in names {
            check(name, args, flag, error);
        }
    }
    for (name, output, duration_error, interval_error) in [
        (
            "paper",
            "--run-dir",
            "duration and interval",
            "duration and interval",
        ),
        (
            "scan",
            "--reports-dir",
            "duration-seconds",
            "interval-seconds",
        ),
    ] {
        check(name, &["--duration-seconds", "0"], output, duration_error);
        for interval in ["0", "NaN", "-1"] {
            check(
                name,
                &["--interval-seconds", interval],
                output,
                interval_error,
            );
        }
    }
}

#[test]
fn every_subcommand_help_succeeds() {
    let root = run(cli().arg("--help"));
    success(&root);
    let help = String::from_utf8(root.stdout).unwrap();
    let commands = help.split_once("Commands:\n").unwrap().1;
    let mut count = 0;
    for row in commands.lines().take_while(|row| !row.is_empty()) {
        let name = row.split_whitespace().next().unwrap();
        if name == "help" {
            success(&run(cli().arg("help")));
        } else {
            success(&run(cli().args([name, "--help"])));
        }
        count += 1;
    }
    assert!(count >= 26, "incomplete command list");
}

#[test]
fn backtest_compare_discovers_venue_archives_and_rejects_invalid_requests() {
    let temp = Temp::new();
    let archives = temp.0.join("archives");
    let empty = temp.0.join("empty");
    fs::create_dir(&archives).unwrap();
    fs::create_dir(&empty).unwrap();
    use hl_okx_core::timeutil::HOUR_MS;
    use serde_json::json;
    let start = 8 * HOUR_MS;
    let candles: Vec<_> = (0..24)
        .map(|i| json!({"ts": start + i * HOUR_MS, "close": 100.0}))
        .collect();
    for venue in ["okx", "hl", "bitget"] {
        let interval = if venue == "hl" { 1 } else { 8 };
        let funding: Vec<_> = (0..24)
            .step_by(interval)
            .map(|i| json!({"ts": start + i as i64 * HOUR_MS, "rate": 0.0}))
            .collect();
        fs::write(
            archives.join(format!("btc_{venue}.json")),
            serde_json::to_vec(&json!({
                    "venue":venue, "coin":"BTC", "symbol":"BTC", "coverage_status":"COMPLETE",
                    "window_start_ms":start, "window_end_ms":start + 24 * HOUR_MS,
                    "published_interval_hours":interval, "candles":candles, "funding":funding
                } ))
            .unwrap(),
        )
        .unwrap();
    }
    for quote in ["usdcusd", "usdtusd"] {
        let candles: Vec<_> = (0..24)
            .map(|i| json!({"ts": start + i * HOUR_MS, "close": 1.0}))
            .collect();
        fs::write(
            archives.join(format!("fx_{quote}.json")),
            serde_json::to_vec(&json!({
                    "pair":quote.to_uppercase(), "coverage_status":"COMPLETE", "candles":candles
                } ))
            .unwrap(),
        )
        .unwrap();
    }
    let destination = temp.0.join("comparison");
    let command = |dir: &Path, reports: &Path| {
        let mut cmd = cli();
        cmd.args(["backtest-compare", "--venue-archive-dir"])
            .arg(dir)
            .arg("--reports-dir")
            .arg(reports);
        cmd
    };
    for (args, message) in [
        (&["--pair", "hl:okx"][..], "locked plugins"),
        (&["--coin", "SKHYNIX"], "blacklisted"),
        (
            &["--strategy", "hl_okx_basis"],
            "does not support cross-venue",
        ),
        (&["--days", "30"], "cannot be used with"),
        (
            &["--archive", "backtest/data/btc_30d.json"],
            "cannot be used with",
        ),
    ] {
        refusal(&run(command(&archives, &destination).args(args)), message);
        assert!(!destination.exists());
    }
    refusal(&run(&mut command(&empty, &destination)), "no valid coin");
    assert!(!destination.exists());
    refusal(
        &run(&mut command(&archives, Path::new("paper/reports"))),
        "historical artifacts",
    );

    let output = run(&mut command(&archives, &destination));
    success(&output);
    let doc: Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(doc["runs"].as_array().unwrap().len(), 2);
    let dir = Path::new(doc["report_dir"].as_str().unwrap());
    let written: Value =
        serde_json::from_slice(&fs::read(dir.join("backtest_compare_venues.json")).unwrap())
            .unwrap();
    assert_eq!(written, doc);
    assert!(dir.join("backtest_compare_venues.md").is_file());

    let filtered = run(command(&archives, &destination).args([
        "--coin",
        " btc ",
        "--pair",
        "bitget/HL",
        "--strategy",
        "cross_venue_funding",
    ]));
    success(&filtered);
    let doc: Value = serde_json::from_slice(&filtered.stdout).unwrap();
    assert_eq!(doc["runs"].as_array().unwrap().len(), 1);
    assert_eq!(doc["runs"][0]["left"], "hl");
    assert_eq!(doc["runs"][0]["strategy"], "cross_venue_funding");
}

#[test]
fn linear_backtest_csv_exports_are_opt_in() {
    let temp = Temp::new();
    let archive = "backtest/data/btc_30d.json";
    for command in ["backtest", "backtest-compare"] {
        let root = temp.0.canonicalize().unwrap().join(command);
        for enabled in [false, true] {
            let destination = root.join(enabled.to_string());
            let mut cmd = cli();
            cmd.args([
                command,
                "--archive",
                archive,
                "--strategy",
                "hl_okx_basis",
                "--reports-dir",
            ])
            .arg(&destination);
            if enabled {
                cmd.arg("--export-csv");
            }
            let output = run(&mut cmd);
            success(&output);
            let dir = fs::read_dir(&destination)
                .unwrap()
                .next()
                .unwrap()
                .unwrap()
                .path();
            let extension_count = |extension: &str| {
                fs::read_dir(&dir)
                    .unwrap()
                    .filter(|entry| {
                        entry
                            .as_ref()
                            .unwrap()
                            .path()
                            .extension()
                            .is_some_and(|e| e == extension)
                    })
                    .count()
            };
            assert_eq!(extension_count("csv"), if enabled { 2 } else { 0 });
            if command == "backtest-compare" {
                let doc = report(output, "backtest_compare", &destination);
                assert_eq!(doc["runs"][0].get("equity_csv").is_some(), enabled);
                assert_eq!(doc["runs"][0].get("trades_csv").is_some(), enabled);
            } else if enabled {
                let curve = fs::read_to_string(dir.join("backtest_equity.csv")).unwrap();
                assert_eq!(curve.lines().count(), 721);
                let ledger = fs::read_to_string(dir.join("backtest_trades.csv")).unwrap();
                assert_eq!(ledger.lines().count(), 1);
                assert!(ledger.starts_with("trade_id,coin,tag,"));
            }
        }
    }

    let refused = temp.0.join("refused");
    for strategy in [
        "cross_venue_basis",
        "cross_venue_funding",
        "okx_perp_vs_expiry",
    ] {
        refusal(
            &run(cli()
                .args([
                    "backtest",
                    "--strategy",
                    strategy,
                    "--export-csv",
                    "--reports-dir",
                ])
                .arg(&refused)),
            "requires a linear strategy",
        );
        assert!(!refused.exists());
    }
    refusal(
        &run(cli()
            .args([
                "backtest-compare",
                "--venue-archive-dir",
                ".",
                "--export-csv",
                "--reports-dir",
            ])
            .arg(&refused)),
        "cannot be used with",
    );
    assert!(!refused.exists());
}

#[test]
fn global_scan_rejects_invalid_options_before_creating_outputs() {
    success(&run(cli().args(["global-scan", "--help"])));
    let temp = Temp::new();
    let reports = temp.0.join("never-created");
    for (flag, value, error) in [
        (
            "--max-index-diverge-bps",
            "-1",
            "max-index-diverge-bps must be finite and non-negative",
        ),
        (
            "--max-index-diverge-bps",
            "NaN",
            "max-index-diverge-bps must be finite and non-negative",
        ),
        ("--venue", "unknown", "unknown --venue"),
        ("--asset-class", "unknown", "invalid value"),
        ("--notional-usd", "0", "finite and positive"),
        ("--notional-usd", "NaN", "finite and positive"),
        ("--notional-usd", "-1", "finite and positive"),
        ("--asset", "SKHYNIX", "blacklisted"),
        ("--hip3-dex", "x/y", "invalid --hip3-dex"),
        ("--verify-top", "-1", "error"),
    ] {
        refusal(
            &run(cli()
                .args(["global-scan", flag, value, "--reports-dir"])
                .arg(&reports)),
            error,
        );
        assert!(!reports.exists());
    }
    refusal(
        &run(cli().args(["global-scan", "--reports-dir", "paper/reports"])),
        "historical artifacts",
    );
    refusal(
        &run(cli()
            .args([
                "global-scan",
                "--hip3-dex",
                "xyz",
                "--hip3-dex",
                "XYZ",
                "--reports-dir",
            ])
            .arg(&reports)),
        "duplicate --hip3-dex",
    );
    assert!(!reports.exists());
    refusal(
        &run(cli().args([
            "global-scan",
            "--venue",
            "hl_hip3",
            "--venue",
            "kraken_perp",
            "--hip3-dex",
            "xyz",
            "--hip3-dex",
            "flx",
            "--reports-dir",
            "paper/reports",
        ])),
        "historical artifacts",
    );
}

#[test]
fn global_watch_refuses_invalid_options_before_creating_outputs() {
    let temp = Temp::new();
    let reports = temp.0.join("never-created");
    for (flag, value, error) in [
        (
            "--max-index-diverge-bps",
            "-1",
            "max-index-diverge-bps must be finite and non-negative",
        ),
        (
            "--max-index-diverge-bps",
            "NaN",
            "max-index-diverge-bps must be finite and non-negative",
        ),
        (
            "--duration-seconds",
            "0",
            "duration-seconds must be positive",
        ),
        (
            "--interval-seconds",
            "0",
            "interval-seconds must be finite and positive",
        ),
        (
            "--interval-seconds",
            "NaN",
            "interval-seconds must be finite and positive",
        ),
        ("--asset", "SKHYNIX", "blacklisted"),
        ("--notional-usd", "0", "finite and positive"),
        ("--venue", "invalid", "unknown --venue"),
        ("--asset-class", "invalid", "invalid value"),
    ] {
        refusal(
            &run(cli()
                .args(["global-watch", flag, value, "--reports-dir"])
                .arg(&reports)),
            error,
        );
        assert!(!reports.exists());
    }
    refusal(
        &run(cli().args(["global-watch", "--reports-dir", "paper/reports"])),
        "historical artifacts",
    );
    for (dex, expected) in [
        ("XYZ", "duplicate --hip3-dex"),
        ("x/y", "invalid --hip3-dex"),
    ] {
        refusal(
            &run(cli()
                .args([
                    "global-watch",
                    "--hip3-dex",
                    "xyz",
                    "--hip3-dex",
                    dex,
                    "--reports-dir",
                ])
                .arg(&reports)),
            expected,
        );
        assert!(!reports.exists());
    }
}

#[test]
fn global_watch_report_aggregates_two_sessions_offline() {
    let temp = Temp::new();
    let sample = |ts_ms| {
        serde_json::json!({"ts_ms":ts_ms,"ok":true,"venues_ok":2,"venues_total":2,
        "verified":[{"canonical_asset":"NVDA","asset_class":"equity","kind":"cash_and_carry",
        "long_venue":"ondo_spot","short_venue":"lighter","l2_verified":true,
        "l2_net_spread_bps":3.0,"market_hours_warning":false}]})
    };
    let a = temp.write("a.jsonl", &format!("{}\n{}\n", sample(1000), sample(3000)));
    let b = temp.write("b.jsonl", &format!("{}\n", sample(4000)));
    let root = temp.0.canonicalize().unwrap().join("reports");
    refusal(
        &run(cli()
            .args(["global-watch-report", "--reports-dir"])
            .arg(&root)),
        "--input",
    );
    assert!(!root.exists());
    let output = run(cli()
        .args(["global-watch-report", "--input"])
        .arg(&a)
        .arg("--input")
        .arg(b)
        .arg("--reports-dir")
        .arg(&root));
    let doc = report(output, "global_watch_report", &root);
    assert_eq!(doc["sessions"], 2);
    assert_eq!(doc["orders_submitted"], false);
    assert_eq!(doc["samples_ok"], 3);
    assert_eq!(doc["sessions_summary"][0]["duration_seconds"], 2.0);
    assert_eq!(doc["opportunities"][0]["episodes"], 2);
    assert_eq!(
        doc["opportunities"][0]["longest_positive_streak_samples"],
        2
    );
    let dir = Path::new(doc["report_dir"].as_str().unwrap());
    assert!(fs::read_to_string(dir.join("global_watch_report.md"))
        .unwrap()
        .contains("## Hourly breakdown"));
    refusal(
        &run(cli()
            .args(["global-watch-report", "--input"])
            .arg(a)
            .args(["--reports-dir", "paper/reports"])),
        "historical artifacts",
    );
}

#[test]
fn global_carry_replays_archive_offline_and_rejects_invalid_options() {
    let temp = Temp::new();
    let archive = temp.write(
        "carry.json",
        r#"{"canonical_asset":"NVDA","long_venue":"ondo_spot","short_venue":"aster",
        "long_symbol":"NVDA-USDC","short_symbol":"NVDAUSDT","start_ms":0,"end_ms":86400000,
        "days":1,"long_taker_bps":6,"short_taker_bps":4,"long_funding":[],
        "short_funding":[{"ts_ms":3600000,"rate":0.003}]}"#,
    );
    let reports = temp.0.join("reports");
    let out = run(cli()
        .args(["global-carry", "--archive"])
        .arg(&archive)
        .arg("--reports-dir")
        .arg(&reports));
    success(&out);
    let doc: Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(doc["net_carry_usd"], 10.0);
    assert_eq!(doc["first_breakeven_hours"], 1.0);
    assert_eq!(doc["orders_submitted"], false);
    let dir = Path::new(doc["report_dir"].as_str().unwrap());
    assert!(dir.starts_with(reports.canonicalize().unwrap()));
    assert!(dir.join("global_carry_archive.json").is_file());
    assert!(fs::read_to_string(dir.join("global_carry.md"))
        .unwrap()
        .contains("## Daily Breakdown"));
    let saved: Value =
        serde_json::from_slice(&fs::read(dir.join("global_carry.json")).unwrap()).unwrap();
    assert_eq!(saved, doc);

    let rejected = temp.0.join("rejected");
    for (asset, short, message) in [
        ("NVDA", "ondo_spot", "cannot be shorted"),
        ("SKHYNIX", "aster", "blacklisted"),
    ] {
        refusal(
            &run(cli()
                .args([
                    "global-carry",
                    "--asset",
                    asset,
                    "--long-venue",
                    "ondo_perp",
                    "--short-venue",
                    short,
                    "--reports-dir",
                ])
                .arg(&rejected)),
            message,
        );
        assert!(!rejected.exists());
    }
    let protected = run(cli()
        .args(["global-carry", "--archive"])
        .arg(&archive)
        .args(["--reports-dir", "paper/reports"]));
    assert!(!protected.status.success());
}

#[test]
fn global_carry_matrix_replays_offline_with_opt_in_csv() {
    let temp = Temp::new();
    let archive = temp.write("matrix.json", r#"{"archives":[{"canonical_asset":"NVDA",
        "long_venue":"ondo_spot","short_venue":"aster","long_symbol":"NVDA-USDC",
        "short_symbol":"NVDAUSDT","start_ms":0,"end_ms":86400000,"days":1,
        "long_taker_bps":6,"short_taker_bps":4,"long_funding":[],
        "short_funding":[{"ts_ms":3600000,"rate":0.003}]}],
        "skipped":[{"canonical_asset":"BTC","long_venue":"ondo_spot","short_venue":"aster","reason":"not listed on ondo_spot"}]}"#);
    let reports = temp.0.join("reports");
    let mut source = archive.clone();
    for export in [true, false] {
        let mut cmd = cli();
        cmd.args(["global-carry-matrix", "--archive-file"])
            .arg(&source)
            .arg("--reports-dir")
            .arg(&reports);
        if export {
            cmd.arg("--export-csv");
        }
        let out = run(&mut cmd);
        success(&out);
        let report: Value = serde_json::from_slice(&out.stdout).unwrap();
        assert_eq!(report["rows"][0]["net_carry_usd"], 10.0);
        assert_eq!(report["skipped_count"], 1);
        assert_eq!(report["orders_submitted"], false);
        let dir = Path::new(report["report_dir"].as_str().unwrap());
        assert!(dir.join("global_carry_matrix.json").is_file());
        assert!(fs::read_to_string(dir.join("global_carry_matrix.md"))
            .unwrap()
            .contains("## Skipped Pairs"));
        let csv = dir.join("global_carry_matrix.csv");
        assert_eq!(csv.exists(), export);
        if export {
            assert_eq!(fs::read_to_string(csv).unwrap().lines().count(), 2);
        }
        source = dir.join("global_carry_matrix_archives.json");
    }
    let rejected = temp.0.join("rejected");
    for (asset, short, reason) in [
        ("SKHYNIX", "aster", "blacklisted"),
        ("NVDA", "ondo_spot", "cannot be shorted"),
    ] {
        refusal(
            &run(cli()
                .args([
                    "global-carry-matrix",
                    "--asset",
                    asset,
                    "--long-venue",
                    "ondo_perp",
                    "--short-venue",
                    short,
                    "--reports-dir",
                ])
                .arg(&rejected)),
            reason,
        );
        assert!(!rejected.exists());
    }
    assert!(!run(cli()
        .args(["global-carry-matrix", "--archive-file"])
        .arg(&archive)
        .args(["--reports-dir", "paper/reports"]))
    .status
    .success());
}

#[test]
fn global_portfolio_replays_offline_and_validates_before_output() {
    let temp = Temp::new();
    let fixture = r#"{"archives":[{"canonical_asset":"NVDA","long_venue":"ondo_spot",
        "short_venue":"aster","long_symbol":"NVDA-USDC","short_symbol":"NVDAUSDT",
        "start_ms":0,"end_ms":86400000,"days":1,"long_taker_bps":6,"short_taker_bps":4,
        "long_funding":[],"short_funding":[{"ts_ms":3600000,"rate":0.0044}]}]}"#;
    let archive = temp.write("portfolio.json", fixture);
    let dest = temp.0.join("reports");
    for export in [false, true] {
        let mut cmd = cli();
        cmd.args(["global-portfolio", "--archive-file"])
            .arg(&archive)
            .arg("--reports-dir")
            .arg(&dest);
        if export {
            cmd.args([
                "--export-csv",
                "--max-long-venue-pct",
                "100",
                "--max-short-venue-pct",
                "35",
            ]);
        }
        let out = run(&mut cmd);
        success(&out);
        let doc: Value = serde_json::from_slice(&out.stdout).unwrap();
        assert_eq!(doc["allocated_capital_usd"], 25_000.);
        assert!((doc["total_net_carry_usd"].as_f64().unwrap() - 50.).abs() < 1e-9);
        assert_eq!(doc["orders_submitted"], false);
        assert_eq!(
            doc["long_venue_exposure"]["ondo_spot"]["pct_of_capital"],
            25.0
        );
        assert_eq!(doc["short_venue_exposure"]["aster"]["pct_of_capital"], 25.0);
        if export {
            assert_eq!(doc["config"]["max_long_venue_pct"], 100.0);
            assert_eq!(doc["config"]["max_short_venue_pct"], 35.0);
        }
        let dir = Path::new(doc["report_dir"].as_str().unwrap());
        assert!(dir.join("global_portfolio.json").is_file());
        assert!(fs::read_to_string(dir.join("global_portfolio.md"))
            .unwrap()
            .contains("## Daily Carry Curve"));
        assert_eq!(dir.join("global_portfolio_daily.csv").exists(), export);
    }
    let rejected = temp.0.join("rejected");
    for (flag, value, error) in [
        ("--capital-usd", "0", "capital-usd"),
        ("--max-long-venue-pct", "0", "max-long-venue-pct"),
        ("--max-short-venue-pct", "101", "max-short-venue-pct"),
        ("--max-per-asset-pct", "120", "max-per-asset-pct"),
    ] {
        refusal(
            &run(cli()
                .args(["global-portfolio", "--archive-file"])
                .arg(temp.0.join("missing.json"))
                .args([flag, value, "--reports-dir"])
                .arg(&rejected)),
            error,
        );
        assert!(!rejected.exists());
    }
    let banned = temp.write("banned.json", &fixture.replace("NVDAUSDT", "SKHYUSDT"));
    refusal(
        &run(cli()
            .args(["global-portfolio", "--archive-file"])
            .arg(banned)
            .arg("--reports-dir")
            .arg(&rejected)),
        "blacklisted",
    );
    assert!(!rejected.exists());
    assert!(!run(cli()
        .args(["global-portfolio", "--archive-file"])
        .arg(&archive)
        .args(["--reports-dir", "paper/reports"]))
    .status
    .success());
}

#[test]
fn basis_carry_offline_replay_is_deterministic_and_validates_first() {
    let temp = Temp::new();
    let archive=temp.write("basis.json",r#"{"carry":{"canonical_asset":"BTC","long_venue":"hl_perp",
      "short_venue":"aster","long_symbol":"BTC","short_symbol":"BTCUSDT","start_ms":0,
      "end_ms":86400000,"days":1,"long_taker_bps":0,"short_taker_bps":0,"long_funding":[],
      "short_funding":[]},"long_candles":[{"ts_ms":3600000,"close":100},{"ts_ms":7200000,"close":102}],
      "short_candles":[{"ts_ms":3600000,"close":102},{"ts_ms":7200000,"close":102}]}"#);
    let reports = temp.0.join("reports");
    let mut prior = None;
    let mut source = archive;
    for _ in 0..2 {
        let out = run(cli()
            .args(["global-basis-carry", "--archive-file"])
            .arg(&source)
            .args(["--export-csv", "--reports-dir"])
            .arg(&reports));
        success(&out);
        let mut doc: Value = serde_json::from_slice(&out.stdout).unwrap();
        assert_eq!(doc["aligned_bars"], 2);
        assert_eq!(doc["orders_submitted"], false);
        let csv = fs::read(doc["csv_path"].as_str().unwrap()).unwrap();
        let markdown =
            fs::read(Path::new(doc["report_dir"].as_str().unwrap()).join("global_basis_carry.md"))
                .unwrap();
        source = PathBuf::from(doc["archive_path"].as_str().unwrap());
        for key in ["report_dir", "csv_path", "archive_path"] {
            doc.as_object_mut().unwrap().remove(key);
        }
        let current = (doc, csv, markdown);
        if let Some(prior) = prior {
            assert_eq!(prior, current);
        }
        prior = Some(current);
    }
    let gated = run(cli()
        .args(["global-basis-carry", "--archive-file"])
        .arg(&source)
        .args(["--min-entry-basis-bps", "300"]));
    success(&gated);
    let doc: Value = serde_json::from_slice(&gated.stdout).unwrap();
    assert_eq!(doc["entered"], false);
    assert_eq!(doc["entry_basis_bps"], Value::Null);
    assert_eq!(doc["combined_net_usd"], 0.);
    let rejected = temp.0.join("rejected");
    refusal(
        &run(cli()
            .args(["global-basis-carry", "--archive-file"])
            .arg(temp.0.join("missing.json"))
            .args(["--notional-usd", "0", "--reports-dir"])
            .arg(&rejected)),
        "notional-usd",
    );
    refusal(
        &run(cli()
            .args([
                "global-basis-carry",
                "--asset",
                "NVDA",
                "--long-venue",
                "ondo_spot",
                "--short-venue",
                "aster",
                "--reports-dir",
            ])
            .arg(&rejected)),
        "unsupported public hourly candle venue",
    );
    assert!(!rejected.exists());
}

#[test]
fn global_venues_offline_catalog_and_prevalidation() {
    let temp = Temp::new();
    let out = run(cli().arg("global-venues"));
    success(&out);
    let doc: Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(
        doc["summary"]["total_venues"],
        hl_okx_core::global::venues::VENUES.len()
    );
    assert_eq!(
        doc["summary"]["historical_carry_venues"],
        hl_okx_core::global::carry::SUPPORTED_CARRY_VENUES.len()
    );
    assert_eq!(
        doc["summary"]["historical_basis_carry_venues"],
        hl_okx_core::global::basis_carry::SUPPORTED_BASIS_CARRY_VENUES.len()
    );
    for name in [
        "extended_perp",
        "bitfinex_perp",
        "whitebit_perp",
        "weex_perp",
    ] {
        assert!(doc["venues"]
            .as_array()
            .unwrap()
            .iter()
            .any(|row| row["capability"]["venue_id"] == name
                && row["capability"]["supports_live_l2"] == true));
    }
    assert_eq!(doc["probed"], false);
    assert_eq!(doc["orders_submitted"], false);
    assert!(doc["report_dir"].is_null() && doc["summary"]["healthy_venues"].is_null());
    assert!(doc["venues"]
        .as_array()
        .unwrap()
        .iter()
        .all(|row| row["rtt"].is_null()));

    let reports = temp.0.join("reports");
    let out = run(cli()
        .args([
            "global-venues",
            "--venue",
            "hl_hip3",
            "--hip3-dex",
            "xyz",
            "--hip3-dex",
            "flx",
            "--reports-dir",
        ])
        .arg(&reports));
    success(&out);
    let doc: Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(doc["summary"]["total_venues"], 2);
    assert_eq!(doc["venues"][1]["venue"], "hl_hip3_flx");
    let dir = Path::new(doc["report_dir"].as_str().unwrap());
    assert!(dir.join("global_venues.json").is_file());
    assert!(fs::read_to_string(dir.join("global_venues.md"))
        .unwrap()
        .contains("hl_hip3_xyz"));

    let rejected = temp.0.join("rejected");
    for (flag, value, message) in [
        ("--samples", "0", "--samples"),
        ("--venue", "bogus", "unknown --venue"),
    ] {
        refusal(
            &run(cli()
                .args(["global-venues", "--probe-rtt", flag, value, "--reports-dir"])
                .arg(&rejected)),
            message,
        );
        assert!(!rejected.exists());
    }
    assert!(!run(cli().args([
        "global-venues",
        "--probe-rtt",
        "--reports-dir",
        "paper/reports"
    ]))
    .status
    .success());
}

#[test]
fn global_shadow_two_sessions_replay_offline_and_validate_first() {
    let temp = Temp::new();
    let make = |ts, spread, apr| {
        serde_json::json!({"ts_ms":ts,"ok":true,"venues_ok":2,"venues_total":2,
        "verified":[{"canonical_asset":"BTC","asset_class":"crypto","kind":"perp_perp",
        "long_venue":"lighter","short_venue":"aster","l2_verified":true,"l2_exec_spread_bps":spread,
        "round_trip_fee_bps":6,"l2_net_spread_bps":spread-6,"l2_long_depth_usd":10000,
        "l2_short_depth_usd":10000,"funding_edge_per_hour_bps":2,"indicative_funding_apr_pct":apr,
        "market_hours_warning":false,"l2_fee_breakeven_hours":0}]})
        .to_string()
    };
    let a = temp.write("global_watch_events.jsonl", &make(0, 20, 10));
    let b = temp.0.join("second");
    fs::create_dir(&b).unwrap();
    fs::write(b.join("global_watch_samples.jsonl"), make(3_600_000, 0, -1)).unwrap();
    let reports = temp.0.join("reports");
    let mut prior = None;
    for _ in 0..2 {
        let out = run(cli()
            .args(["global-shadow", "--input"])
            .arg(&a)
            .arg("--input")
            .arg(&b)
            .args(["--export-csv", "--reports-dir"])
            .arg(&reports));
        success(&out);
        let doc: Value = serde_json::from_slice(&out.stdout).unwrap();
        assert_eq!(doc["samples"], 2);
        assert_eq!(doc["orders_submitted"], false);
        assert_eq!(doc["final_equity_usd"], 100_012.);
        let dir = Path::new(doc["report_dir"].as_str().unwrap());
        let summary = fs::read_to_string(dir.join("global_shadow_summary.json")).unwrap();
        assert_eq!(serde_json::from_str::<Value>(&summary).unwrap(), doc);
        let current = (
            summary.replace(dir.to_str().unwrap(), "<report_dir>"),
            fs::read(dir.join("global_shadow_equity.csv")).unwrap(),
            fs::read(dir.join("global_shadow_events.jsonl")).unwrap(),
            fs::read(dir.join("global_shadow_report.md")).unwrap(),
        );
        if let Some(prior) = prior {
            assert_eq!(prior, current);
        }
        prior = Some(current);
    }
    let rejected = temp.0.join("rejected");
    refusal(
        &run(cli()
            .args(["global-shadow", "--input"])
            .arg(temp.0.join("missing.jsonl"))
            .args(["--capital-usd", "0", "--reports-dir"])
            .arg(&rejected)),
        "capital-usd",
    );
    assert!(!rejected.exists());
}

#[test]
fn global_basis_matrix_replays_offline_and_exports_csv() {
    let temp = Temp::new();
    let archive=temp.write("matrix.json",r#"{"archives":[{"carry":{"canonical_asset":"BTC","long_venue":"hl_perp",
      "short_venue":"binance_perp","long_symbol":"BTC","short_symbol":"BTCUSDT","start_ms":0,
      "end_ms":86400000,"days":1,"long_taker_bps":0,"short_taker_bps":0,"long_funding":[],
      "short_funding":[]},"long_candles":[{"ts_ms":3600000,"close":100},{"ts_ms":7200000,"close":102}],
      "short_candles":[{"ts_ms":3600000,"close":102},{"ts_ms":7200000,"close":102}]}]}"#);
    let reports = temp.0.join("reports");
    let mut source = archive;
    let mut prior = None;
    for _ in 0..2 {
        let out = run(cli()
            .args(["global-basis-matrix", "--archive-file"])
            .arg(&source)
            .args(["--export-csv", "--reports-dir"])
            .arg(&reports));
        success(&out);
        let mut doc: Value = serde_json::from_slice(&out.stdout).unwrap();
        assert_eq!(doc["valid_pairs"], 1);
        assert_eq!(doc["orders_submitted"], false);
        assert_eq!(doc["rows"][0]["aligned_bars"], 2);
        let csv = fs::read(doc["csv_path"].as_str().unwrap()).unwrap();
        source = PathBuf::from(doc["archive_path"].as_str().unwrap());
        let dir = Path::new(doc["report_dir"].as_str().unwrap());
        assert!(dir.join("global_basis_matrix.md").is_file());
        for key in ["report_dir", "csv_path", "archive_path"] {
            doc.as_object_mut().unwrap().remove(key);
        }
        let current = (doc, csv);
        if let Some(prior) = prior {
            assert_eq!(prior, current);
        }
        prior = Some(current);
    }
    let dest = temp.0.join("invalid");
    refusal(
        &run(cli()
            .args([
                "global-basis-matrix",
                "--asset",
                "BTC",
                "--long-venue",
                "ondo_spot",
                "--short-venue",
                "binance_perp",
                "--reports-dir",
            ])
            .arg(&dest)),
        "unsupported public hourly candle venue",
    );
    assert!(!dest.exists());
}

#[test]
fn global_basis_portfolio_merges_overlapping_archives_offline() {
    let temp = Temp::new();
    let fixture = r#"{"archives":[{"carry":{"canonical_asset":"BTC","long_venue":"hl_perp",
      "short_venue":"binance_perp","long_symbol":"BTC","short_symbol":"BTCUSDT","start_ms":0,
      "end_ms":86400000,"days":1,"long_taker_bps":0,"short_taker_bps":0,"long_funding":[],
      "short_funding":[]},"long_candles":[{"ts_ms":3600000,"close":100},{"ts_ms":7200000,"close":102}],
      "short_candles":[{"ts_ms":3600000,"close":102},{"ts_ms":7200000,"close":102}]}]}"#;
    let a = temp.write("a.json", fixture);
    let b = temp.write(
        "b.json",
        &fixture
            .replace("BTC", "ETH")
            .replace("\"start_ms\":0", "\"start_ms\":1"),
    );
    let reports = temp.0.join("reports");
    let mut prior = None;
    for inputs in [[&a, &b], [&b, &a]] {
        let out = run(cli()
            .args(["global-basis-portfolio", "--archive-file"])
            .arg(inputs[0])
            .arg("--archive-file")
            .arg(inputs[1])
            .args(["--rank-by", "calmar", "--export-csv", "--reports-dir"])
            .arg(&reports));
        success(&out);
        let mut doc: Value = serde_json::from_slice(&out.stdout).unwrap();
        assert_eq!(doc["config"]["rank_by"], "calmar");
        assert_eq!(doc["allocations"].as_array().unwrap().len(), 2);
        assert_eq!(doc["orders_submitted"], false);
        let dir = Path::new(doc["report_dir"].as_str().unwrap());
        assert!(dir.join("global_basis_portfolio.md").is_file());
        let saved: Value =
            serde_json::from_slice(&fs::read(dir.join("global_basis_portfolio.json")).unwrap())
                .unwrap();
        assert_eq!(saved, doc);
        let csv = fs::read(doc["csv_path"].as_str().unwrap()).unwrap();
        for key in ["report_dir", "csv_path"] {
            doc.as_object_mut().unwrap().remove(key);
        }
        let artifacts = (serde_json::to_vec(&doc).unwrap(), csv);
        if let Some(prior) = prior {
            assert_eq!(prior, artifacts);
        }
        prior = Some(artifacts);
    }
    let dest = temp.0.join("invalid");
    refusal(
        &run(cli()
            .args(["global-basis-portfolio", "--archive-file"])
            .arg(temp.0.join("missing"))
            .args(["--capital-usd", "0", "--reports-dir"])
            .arg(&dest)),
        "capital-usd",
    );
    assert!(!dest.exists());
    refusal(
        &run(cli()
            .args(["global-basis-portfolio", "--archive-file"])
            .arg(&a)
            .arg("--archive-file")
            .arg(&a)
            .arg("--reports-dir")
            .arg(&dest)),
        "duplicate basis portfolio pair",
    );
    assert!(!dest.exists());
}

#[test]
fn global_walk_forward_replays_folds_offline_and_prevalidates() {
    let temp = Temp::new();
    let closes: Vec<_> = (0..48)
        .map(|h| serde_json::json!({"ts_ms":h*3_600_000_i64,"close":100}))
        .collect();
    let fixture = serde_json::json!({"archives":[{"carry":{"canonical_asset":"BTC","long_venue":"hl_perp",
        "short_venue":"binance_perp","long_symbol":"BTC","short_symbol":"BTCUSDT","start_ms":0,
        "end_ms":172800000,"days":2,"long_taker_bps":0,"short_taker_bps":0,"long_funding":[],
        "short_funding":[{"ts_ms":3600000,"rate":0.005},{"ts_ms":90000000,"rate":0.004}]},
        "long_candles":closes,"short_candles":closes}]});
    let archive = temp.write("basis.json", &fixture.to_string());
    let reports = temp.0.join("reports");
    let mut prior = None;
    for _ in 0..2 {
        let out = run(cli()
            .args(["global-walk-forward", "--archive-file"])
            .arg(&archive)
            .args([
                "--train-days",
                "1",
                "--test-days",
                "1",
                "--step-days",
                "1",
                "--rank-by",
                "funding-apr",
                "--carry-over",
                "--export-csv",
                "--reports-dir",
            ])
            .arg(&reports));
        success(&out);
        let doc: Value = serde_json::from_slice(&out.stdout).unwrap();
        assert_eq!(doc["folds_evaluated"], 1);
        assert_eq!(doc["config"]["portfolio"]["rank_by"], "funding-apr");
        assert_eq!(doc["config"]["carry_over"], true);
        assert_eq!(doc["total_turnover_notional_usd"], 50_000.);
        assert_eq!(doc["orders_submitted"], false);
        assert_eq!(doc["total_oos_combined_net_usd"], 90.);
        let dir = Path::new(doc["report_dir"].as_str().unwrap());
        let json = fs::read_to_string(dir.join("global_walk_forward.json")).unwrap();
        let current = (
            json.lines()
                .filter(|line| {
                    !line.starts_with("  \"report_dir\":") && !line.starts_with("  \"csv_path\":")
                })
                .collect::<Vec<_>>()
                .join("\n"),
            fs::read(dir.join("global_walk_forward.md")).unwrap(),
            fs::read(dir.join("global_walk_forward_folds.csv")).unwrap(),
        );
        if let Some(prior) = prior {
            assert_eq!(prior, current);
        }
        prior = Some(current);
    }
    let gated = || {
        run(cli()
            .args(["global-walk-forward", "--archive-file"])
            .arg(&archive)
            .args([
                "--train-days",
                "1",
                "--test-days",
                "1",
                "--min-entry-basis-bps",
                "1",
            ]))
    };
    let first = gated();
    success(&first);
    assert_eq!(first.stdout, gated().stdout);
    let doc: Value = serde_json::from_slice(&first.stdout).unwrap();
    assert_eq!(doc["entry_basis_skipped_pairs"], 1);
    assert_eq!(doc["total_turnover_notional_usd"], 0.);
    let dest = temp.0.join("rejected");
    refusal(
        &run(cli()
            .args(["global-walk-forward", "--archive-file"])
            .arg(temp.0.join("missing.json"))
            .args(["--train-days", "0", "--reports-dir"])
            .arg(&dest)),
        "train-days",
    );
    refusal(
        &run(cli()
            .args(["global-walk-forward", "--archive-file"])
            .arg(temp.0.join("missing.json"))
            .args(["--carry-over", "--step-days", "1", "--reports-dir"])
            .arg(&dest)),
        "step-days == test-days",
    );
    refusal(
        &run(cli()
            .args(["global-walk-forward", "--archive-file"])
            .arg(temp.0.join("missing.json"))
            .args(["--min-entry-basis-bps", "NaN", "--reports-dir"])
            .arg(&dest)),
        "min-entry-basis-bps",
    );
    assert!(!dest.exists());
}

#[test]
fn global_scorecard_replays_offline_and_prevalidates() {
    let temp = Temp::new();
    let closes: Vec<_> = (0..24)
        .map(|h| serde_json::json!({"ts_ms":h*3_600_000_i64,"close":100}))
        .collect();
    let fixture = serde_json::json!({"archives":[{"carry":{"canonical_asset":"BTC","long_venue":"hl_perp",
        "short_venue":"lighter","long_symbol":"BTC","short_symbol":"BTC","start_ms":0,
        "end_ms":86400000,"days":1,"long_taker_bps":0,"short_taker_bps":0,"long_funding":[],
        "short_funding":[{"ts_ms":3600000,"rate":0.005}]},
        "long_candles":closes,"short_candles":closes}]});
    let archive = temp.write("basis.json", &fixture.to_string());
    let reports = temp.0.join("scorecard");
    for options in [
        vec!["--window-days", "0"],
        vec!["--max-dd-bps", "0"],
        vec!["--min-persistence-pct", "101"],
    ] {
        let out = run(cli()
            .args(["global-scorecard", "--archive-file"])
            .arg(&archive)
            .args(options)
            .arg("--reports-dir")
            .arg(&reports));
        assert!(!out.status.success());
        assert!(!reports.exists());
    }
    for options in [vec!["--export-csv"], vec!["--reports-dir", "paper/reports"]] {
        let out = run(cli()
            .args(["global-scorecard", "--archive-file"])
            .arg(&archive)
            .args(options));
        assert!(!out.status.success());
    }
    let out = run(cli()
        .args(["global-scorecard", "--archive-file"])
        .arg(&archive)
        .args(["--export-csv", "--reports-dir"])
        .arg(&reports));
    success(&out);
    let doc: Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(doc["orders_submitted"], false);
    assert_eq!(doc["rows"][0]["tier"], "tier_a");
    let dir = Path::new(doc["report_dir"].as_str().unwrap());
    assert!(dir.join("global_scorecard.json").is_file());
    assert!(dir.join("global_scorecard.md").is_file());
    let csv = fs::read_to_string(dir.join("global_scorecard.csv")).unwrap();
    assert_eq!(csv.lines().count(), 2);
    assert!(csv.contains("BTC,hl_perp,lighter,tier_a"));
}

#[test]
fn global_rebalance_reads_portfolio_and_scan_offline() {
    let temp = Temp::new();
    let current = temp.write("current.json",r#"[{"canonical_asset":"BTC","long_venue":"okx_perp","short_venue":"lighter","notional_usd":100}]"#);
    let target = temp.write("target.json",r#"{"allocations":[{"canonical_asset":"ETH","long_venue":"okx_perp","short_venue":"lighter","notional_usd":1000}]}"#);
    let scan = temp.write("scan.json",r#"{"l2_verified_opportunities":[{"canonical_asset":"ETH","long_venue":"okx_perp","short_venue":"lighter",
        "l2_verified":true,"l2_long_depth_usd":10000,"l2_short_depth_usd":12000,"market_hours_warning":true,
        "comparability_warnings":["quote_currency_mismatch","rwa_market_hours"],"round_trip_fee_bps":10}]}"#);
    let reports = temp.0.join("rebalance");
    let command = || {
        let mut cmd = cli();
        cmd.args(["global-rebalance", "--target-file"])
            .arg(&target)
            .arg("--current-file")
            .arg(&current)
            .arg("--scan-file")
            .arg(&scan);
        cmd
    };
    for args in [vec!["--export-csv"], vec!["--reports-dir", "paper/reports"]] {
        assert!(!run(command().args(args)).status.success());
    }
    assert!(!run(command()
        .args(["--max-turnover-usd", "0", "--reports-dir"])
        .arg(&reports))
    .status
    .success());
    assert!(!reports.exists());
    let blocked = run(&mut command());
    success(&blocked);
    let blocked: Value = serde_json::from_slice(&blocked.stdout).unwrap();
    assert_eq!(
        blocked["instructions"][1]["reasons"],
        serde_json::json!(["market_hours_warning"])
    );
    let mut previous = None;
    for _ in 0..2 {
        let out = run(command()
            .args([
                "--allow-market-hours-warning",
                "--export-csv",
                "--reports-dir",
            ])
            .arg(&reports));
        success(&out);
        let mut doc: Value = serde_json::from_slice(&out.stdout).unwrap();
        assert_eq!(doc["orders_submitted"], false);
        assert_eq!(doc["instructions"][0]["action"], "close");
        assert_eq!(doc["instructions"][1]["action"], "open");
        assert_eq!(doc["total_turnover_usd"], 1100.);
        let dir = Path::new(doc["report_dir"].as_str().unwrap());
        assert!(dir.join("global_rebalance_plan.md").is_file());
        let csv = fs::read_to_string(dir.join("global_rebalance_plan.csv")).unwrap();
        assert_eq!(csv.matches("\r\n").count(), 3);
        let exported: Value =
            serde_json::from_slice(&fs::read(dir.join("global_rebalance_plan.json")).unwrap())
                .unwrap();
        assert_eq!(doc, exported);
        let object = doc.as_object_mut().unwrap();
        object.remove("report_dir");
        object.remove("csv_path");
        let outputs = (serde_json::to_vec(&doc).unwrap(), csv);
        if let Some(previous) = &previous {
            assert_eq!(previous, &outputs);
        }
        previous = Some(outputs);
    }
}

#[test]
fn global_preflight_prevalidates_without_output() {
    let temp = Temp::new();
    let reports = temp.0.join("preflight");
    for (asset, venue, options, expected) in [
        ("SKHYNIX", "lighter", vec![], "blacklisted"),
        ("BTC", "bogus", vec![], "unknown venue"),
        (
            "BTC",
            "lighter",
            vec!["--max-index-diverge-bps", "0"],
            "invalid max-index-diverge-bps",
        ),
        (
            "BTC",
            "lighter",
            vec!["--notional-override-usd", "0"],
            "invalid notional-override-usd",
        ),
    ] {
        let target = temp.write(
            "target.json",
            &serde_json::json!([{"canonical_asset":asset,
            "long_venue":"okx_perp","short_venue":venue,"notional_usd":25000}])
            .to_string(),
        );
        let out = run(cli()
            .args(["global-preflight", "--target-file"])
            .arg(target)
            .args(options)
            .arg("--reports-dir")
            .arg(&reports));
        assert!(!out.status.success());
        assert!(String::from_utf8_lossy(&out.stderr).contains(expected));
        assert!(!reports.exists());
    }
    let out = run(cli()
        .args(["global-preflight", "--target-file"])
        .arg(temp.0.join("target.json"))
        .args(["--reports-dir", "paper/reports"]));
    assert!(!out.status.success());
    assert!(String::from_utf8_lossy(&out.stderr).contains("historical artifacts"));
}

#[test]
fn global_doctor_reports_offline_and_guards_output_path() {
    let temp = Temp::new();
    let out = run(cli().arg("global-doctor"));
    success(&out);
    assert_eq!(
        String::from_utf8_lossy(&out.stdout)
            .matches("| PASS |")
            .count(),
        6
    );
    let reports = temp.0.join("doctor");
    let out = run(cli()
        .args(["global-doctor", "--json", "--reports-dir"])
        .arg(&reports));
    success(&out);
    let doc: Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(doc["ok"], true);
    assert_eq!(doc["orders_submitted"], false);
    let dir = fs::read_dir(reports)
        .unwrap()
        .next()
        .unwrap()
        .unwrap()
        .path();
    let saved: Value =
        serde_json::from_slice(&fs::read(dir.join("global_doctor.json")).unwrap()).unwrap();
    assert_eq!(doc, saved);
    assert!(dir.join("global_doctor.md").is_file());
    let out = run(cli().args(["global-doctor", "--reports-dir", "paper/reports"]));
    assert!(!out.status.success());
}

#[test]
fn global_desk_brief_combines_reports_and_refuses_invalid_inputs() {
    let tmp = Temp::new();
    let score = tmp.write("score.json", r#"{"total_pairs":1,"tier_a_count":1,"tier_b_count":0,"tier_c_count":0,
        "rows":[{"canonical_asset":"BTC","long_venue":"okx_spot","short_venue":"lighter","total_score":80,
        "combined_net_apr_pct":8,"combined_max_dd_bps":20,"funding_persistence_pct":100}]}"#);
    let wf = tmp.write("wf.json", r#"{"config":{"min_entry_basis_bps":-2},"folds_evaluated":3,
        "positive_oos_folds":2,"fold_hit_rate_pct":66,"total_oos_combined_net_usd":140,
        "oos_annualized_apr_pct":1.22,"worst_fold_oos_dd_bps":28,"total_turnover_notional_usd":300000,
        "entry_basis_skipped_pairs":3}"#);
    let pre = tmp.write("pre.json", r#"{"targets_requested":1,"targets_ready":1,"targets_blocked":0,
        "venue_health":[{"ok":true}],"target_checks":[{"canonical_asset":"BTC","long_venue":"okx_spot",
        "short_venue":"lighter","requested_notional_usd":1000,"ready":true,"l2_exec_spread_bps":-12,"issues":[]}]}"#);
    let reb = tmp.write("reb.json", r#"{"config":{"min_live_exec_spread_bps":-2},
        "total_turnover_usd":0,"total_estimated_cost_usd":0,"instructions":[{"canonical_asset":"BTC",
        "long_venue":"okx_spot","short_venue":"lighter","action":"blocked","planned_delta_usd":0,
        "estimated_cost_usd":0,"reasons":["live_exec_spread_below_min"]}]}"#);
    let args = || {
        let mut cmd = cli();
        cmd.arg("global-desk-brief")
            .arg("--scorecard")
            .arg(&score)
            .arg("--walk-forward")
            .arg(&wf)
            .arg("--preflight")
            .arg(&pre)
            .arg("--rebalance")
            .arg(&reb);
        cmd
    };
    let out = run(args().arg("--json"));
    success(&out);
    assert_eq!(out.stdout, run(args().arg("--json")).stdout);
    let doc: Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(doc["action_counts"]["blocked"], 1);
    assert_eq!(
        doc["blocked_reason_counts"]["live_exec_spread_below_min"],
        1
    );
    assert_eq!(doc["healthy_preflight_venues"], 1);
    assert_eq!(doc["scorecard"]["rows"][0]["canonical_asset"], "BTC");
    assert_eq!(doc["walk_forward"]["entry_basis_skipped_pairs"], 3);
    let md = run(&mut args());
    success(&md);
    assert_eq!(md.stdout, run(&mut args()).stdout);
    let dest = tmp.0.join("briefs");
    success(&run(args().arg("--reports-dir").arg(&dest)));
    let dir = fs::read_dir(&dest).unwrap().next().unwrap().unwrap().path();
    assert_eq!(
        fs::read_to_string(dir.join("global_desk_brief.md"))
            .unwrap()
            .trim(),
        String::from_utf8(md.stdout).unwrap().trim()
    );
    assert_eq!(
        serde_json::from_slice::<Value>(&fs::read(dir.join("global_desk_brief.json")).unwrap())
            .unwrap(),
        doc
    );

    let partial = run(cli().args(["global-desk-brief", "--scorecard"]).arg(&score));
    success(&partial);
    assert!(!String::from_utf8(partial.stdout)
        .unwrap()
        .contains("## Rebalance plan"));
    let denied = tmp.0.join("denied");
    refusal(
        &run(cli()
            .args(["global-desk-brief", "--reports-dir"])
            .arg(&denied)),
        "at least one",
    );
    let bad = tmp.write("bad.json", "{}");
    refusal(
        &run(cli()
            .args(["global-desk-brief", "--scorecard"])
            .arg(&bad)
            .arg("--reports-dir")
            .arg(&denied)),
        "parse",
    );
    refusal(
        &run(cli()
            .args(["global-desk-brief", "--scorecard"])
            .arg(tmp.0.join("missing.json"))
            .arg("--reports-dir")
            .arg(&denied)),
        "read",
    );
    refusal(
        &run(args().args(["--reports-dir", "paper/reports"])),
        "historical artifacts",
    );
    assert!(!denied.exists());
}

#[test]
fn global_stress_is_offline_and_feeds_the_desk_brief() {
    let tmp = Temp::new();
    let p = tmp.write("portfolio.json", r#"{"capital_usd":100000,"allocated_capital_usd":25000,"actual_span_days":30,
        "total_funding_gross_usd":1000,"total_basis_pnl_usd":-100,"total_round_trip_cost_usd":200,"total_combined_net_usd":700,
        "allocations":[{"long_venue":"binance_spot","short_venue":"lighter","notional_usd":25000}],
        "venue_exposure":{"binance_spot":{"usd":25000},"lighter":{"usd":25000}},"asset_exposure":{"BTC":{"usd":25000}},
        "hourly_curve":[{"ts_ms":0,"cumulative_net_usd":0},{"ts_ms":3600000,"cumulative_net_usd":-75}]}"#);
    let dest = tmp.0.join("stress");
    let out = run(cli()
        .args(["global-stress", "--portfolio"])
        .arg(&p)
        .args(["--json", "--reports-dir"])
        .arg(&dest));
    success(&out);
    let report: Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(report["historical_tails"]["worst_1h"]["pnl_usd"], -75.);
    assert_eq!(report["orders_submitted"], false);
    let dir = fs::read_dir(&dest).unwrap().next().unwrap().unwrap().path();
    let summary = dir.join("global_stress.json");
    assert!(dir.join("global_stress.md").is_file());
    let brief = run(cli().args(["global-desk-brief", "--stress"]).arg(&summary));
    success(&brief);
    assert!(String::from_utf8(brief.stdout)
        .unwrap()
        .contains("## Portfolio Stress & Tail Risk"));
    let brief_json = run(cli()
        .args(["global-desk-brief", "--stress"])
        .arg(&summary)
        .arg("--json"));
    success(&brief_json);
    let doc: Value = serde_json::from_slice(&brief_json.stdout).unwrap();
    assert_eq!(doc["stress"], report);
    let bad = tmp.write("bad.json", "{}");
    let denied = tmp.0.join("denied");
    refusal(
        &run(cli()
            .args(["global-stress", "--portfolio"])
            .arg(&bad)
            .args(["--reports-dir"])
            .arg(&denied)),
        "parse",
    );
    refusal(
        &run(cli()
            .args(["global-stress", "--portfolio"])
            .arg(&p)
            .args(["--leverage", "0", "--reports-dir"])
            .arg(&denied)),
        "leverage",
    );
    refusal(
        &run(cli()
            .args(["global-stress", "--portfolio"])
            .arg(&p)
            .args(["--reports-dir", "paper/reports"])),
        "historical artifacts",
    );
    assert!(!denied.exists());
}

#[test]
fn global_cycle_offline_is_deterministic_and_validates_before_writing() {
    let temp = Temp::new();
    let closes: Vec<_> = (0..48)
        .map(|h| serde_json::json!({"ts_ms":h*3_600_000_i64,"close":100}))
        .collect();
    // A standalone basis-carry archive is also supported.
    let archive = temp.write(
        "pair.json",
        &serde_json::json!({"carry":{"canonical_asset":"BTC","long_venue":"hl_perp",
        "short_venue":"binance_perp","long_symbol":"BTC","short_symbol":"BTCUSDT","start_ms":0,
        "end_ms":172800000,"days":2,"long_taker_bps":0,"short_taker_bps":0,"long_funding":[],
        "short_funding":[{"ts_ms":3600000,"rate":0.005},{"ts_ms":90000000,"rate":0.004}]},
        "long_candles":closes,"short_candles":closes})
        .to_string(),
    );
    let preflight = temp.write("preflight.json",r#"{"orders_submitted":false,"targets_requested":1,"targets_ready":1,"targets_blocked":0,
        "venue_health":[{"ok":true}],"target_checks":[{"canonical_asset":"BTC","long_venue":"hl_perp","short_venue":"binance_perp",
        "requested_notional_usd":25000,"ready":true,"issues":[]}],"l2_verified_opportunities":[{"canonical_asset":"BTC",
        "long_venue":"hl_perp","short_venue":"binance_perp","l2_verified":true,"l2_long_depth_usd":50000,
        "l2_short_depth_usd":50000,"market_hours_warning":false,"comparability_warnings":[]}]}"#);
    let args = || {
        let mut c = cli();
        c.args(["global-cycle", "--archive-file"])
            .arg(&archive)
            .arg("--offline-preflight")
            .arg(&preflight);
        c
    };
    for cmd in ["global-basis-portfolio", "global-walk-forward"] {
        let mut command = cli();
        command
            .args([
                cmd,
                "--weight-mode",
                "inv-vol",
                "--min-regime",
                "spiky",
                "--max-quote-mismatch-pct",
                "25",
                "--archive-file",
            ])
            .arg(&archive);
        if cmd == "global-walk-forward" {
            command.args(["--train-days", "1", "--test-days", "1", "--step-days", "1"]);
        }
        let out = run(&mut command);
        success(&out);
        let report: Value = serde_json::from_slice(&out.stdout).unwrap();
        assert!(report.to_string().contains(r#""min_regime":"spiky""#));
        assert!(report
            .to_string()
            .contains(r#""max_quote_mismatch_pct":25.0"#));
    }
    let invalid = temp.0.join("invalid-weight");
    refusal(
        &run(args()
            .args(["--weight-mode", "bogus", "--reports-dir"])
            .arg(&invalid)),
        "invalid value",
    );
    assert!(!invalid.exists());
    for (flag, value, message) in [
        (
            "--max-quote-mismatch-pct",
            "101",
            "max-quote-mismatch-pct must be",
        ),
        ("--min-regime", "negative", "invalid value"),
    ] {
        refusal(
            &run(args().args([flag, value, "--reports-dir"]).arg(&invalid)),
            message,
        );
        assert!(!invalid.exists());
    }
    let dest = temp.0.join("out");
    let mut prior = None;
    for _ in 0..2 {
        let out = run(args()
            .args([
                "--weight-mode",
                "inv-vol",
                "--min-regime",
                "spiky",
                "--max-quote-mismatch-pct",
                "25",
                "--min-persistence-pct",
                "75",
                "--max-pair-corr",
                "0.70",
                "--train-days",
                "1",
                "--test-days",
                "1",
                "--step-days",
                "1",
                "--json",
                "--reports-dir",
            ])
            .arg(&dest));
        success(&out);
        let manifest: Value = serde_json::from_slice(&out.stdout).unwrap();
        assert_eq!(manifest["orders_submitted"], false);
        assert_eq!(manifest["rebalance_approved_turnover_usd"], 25_000.);
        assert_eq!(manifest["artifacts"].as_object().unwrap().len(), 9);
        assert!(manifest["alerts_status"].is_string());
        assert_eq!(manifest["effective_independent_bets"], 1.);
        assert_eq!(
            manifest["artifacts"]["correlation"],
            serde_json::json!(["global_correlation.json", "global_correlation.md"])
        );
        assert_eq!(
            manifest["artifacts"]["preflight"],
            serde_json::json!(["global_preflight.json", "global_preflight.md"])
        );
        let path = PathBuf::from(String::from_utf8(out.stderr).unwrap().trim());
        let dir = path.parent().unwrap();
        let brief = run(cli()
            .args(["global-desk-brief", "--correlation"])
            .arg(dir.join("global_correlation.json")));
        success(&brief);
        assert!(String::from_utf8_lossy(&brief.stdout).contains("Correlation & Effective Bets"));
        let mut bytes = vec![fs::read(path.clone()).unwrap()];
        for names in manifest["artifacts"].as_object().unwrap().values() {
            for name in names.as_array().unwrap() {
                bytes.push(fs::read(dir.join(name.as_str().unwrap())).unwrap());
            }
        }
        assert_eq!(bytes.len(), 19);
        assert_eq!(fs::read_dir(dir).unwrap().count(), 19);
        if let Some(prior) = prior {
            assert_eq!(bytes, prior);
        }
        prior = Some(bytes);
    }
    let bad = temp.0.join("bad");
    refusal(
        &run(args().args(["--leverage", "0", "--reports-dir"]).arg(&bad)),
        "leverage",
    );
    refusal(
        &run(args().arg("--reports-dir").arg(&bad)),
        "common UTC span",
    );
    refusal(
        &run(args().args(["--reports-dir", "paper/reports"])),
        "historical artifacts",
    );
    assert!(!bad.exists());
    success(&run(args()
        .args(["--skip-walk-forward", "--reports-dir"])
        .arg(&bad)));
}

#[test]
fn global_correlation_offline_modes_and_validation() {
    let temp = Temp::new();
    let marks: Vec<_> = (0..4)
        .map(|h| serde_json::json!({"ts_ms":h*3_600_000_i64,"close":100}))
        .collect();
    let archive = temp.write(
        "correlation_pair.json",
        &serde_json::json!({
            "carry":{"canonical_asset":"BTC","long_venue":"hl_perp","short_venue":"lighter",
            "long_symbol":"BTC","short_symbol":"BTC","start_ms":0,"end_ms":86400000,"days":1,
            "long_taker_bps":0,"short_taker_bps":0,"long_funding":[],"short_funding":[]},
            "long_candles":marks,"short_candles":marks
        })
        .to_string(),
    );
    let portfolio = temp.write("portfolio.json",r#"{"allocations":[{"canonical_asset":"BTC","long_venue":"hl_perp","short_venue":"lighter","notional_usd":7500}]}"#);
    let args = || {
        let mut c = cli();
        c.args(["global-correlation", "--json", "--archive-file"])
            .arg(&archive);
        c
    };
    let top = run(&mut args());
    success(&top);
    let report: Value = serde_json::from_slice(&top.stdout).unwrap();
    assert_eq!(report["portfolio_weighted"], false);
    let dir = temp.0.join("correlation");
    let weighted = || {
        run(args()
            .arg("--portfolio")
            .arg(&portfolio)
            .arg("--reports-dir")
            .arg(&dir))
    };
    let first = weighted();
    success(&first);
    let md = fs::read(dir.join("global_correlation.md")).unwrap();
    assert_eq!(weighted().stdout, first.stdout);
    assert_eq!(fs::read(dir.join("global_correlation.md")).unwrap(), md);
    let report: Value = serde_json::from_slice(&first.stdout).unwrap();
    assert_eq!(report["pairs"][0]["notional_usd"], 7500.);
    assert_eq!(report["orders_submitted"], false);
    let bad = temp.0.join("invalid_correlation");
    refusal(
        &run(args()
            .args(["--redundancy-threshold", "0", "--reports-dir"])
            .arg(&bad)),
        "redundancy-threshold",
    );
    refusal(
        &run(args().args(["--reports-dir", "paper/reports"])),
        "historical artifacts",
    );
    assert!(!bad.exists());
}

#[test]
fn global_alerts_critical_exit_and_prevalidation() {
    let temp = Temp::new();
    let file = temp.write(
        "preflight.json",
        r#"{"orders_submitted":false,"targets_requested":2,"targets_ready":0}"#,
    );
    let args = || {
        let mut c = cli();
        c.args(["global-alerts", "--json", "--preflight"])
            .arg(&file);
        c
    };
    let out = run(args().arg("--fail-on-critical"));
    assert_eq!(out.status.code(), Some(1));
    let report: Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(report["overall_status"], "critical");
    assert_eq!(report["counts"]["critical"], 1);
    assert_eq!(run(&mut args()).stdout, out.stdout);
    let dir = temp.0.join("invalid-alerts");
    refusal(
        &run(args().args(["--min-neff", "0", "--reports-dir"]).arg(&dir)),
        "invalid min-neff",
    );
    assert!(!dir.exists());
    refusal(
        &run(args().args(["--reports-dir", "paper/reports"])),
        "historical artifacts",
    );
}

#[test]
fn global_regime_offline_outputs_and_validation() {
    let tmp = Temp::new();
    let archive=tmp.write("regime.json",r#"{"carry":{"canonical_asset":"BTC","long_venue":"hl_perp","short_venue":"lighter","long_symbol":"BTC","short_symbol":"BTC","start_ms":0,"end_ms":604800000,"days":7,"long_taker_bps":0,"short_taker_bps":0,"long_funding":[],"short_funding":[{"ts_ms":0,"rate":0.001}]},"long_candles":[],"short_candles":[]}"#);
    let args = || {
        let mut c = cli();
        c.args(["global-regime", "--archive-file"]).arg(&archive);
        c
    };
    let dest = tmp.0.join("regime_reports");
    let out = run(args()
        .args(["--json", "--top", "1", "--reports-dir"])
        .arg(&dest));
    success(&out);
    let r: Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(r["total_pairs"], 1);
    assert_eq!(r["rows"][0]["complete_days"], 7);
    let dir = fs::read_dir(&dest).unwrap().next().unwrap().unwrap().path();
    assert_eq!(
        serde_json::from_slice::<Value>(&fs::read(dir.join("global_regime.json")).unwrap())
            .unwrap(),
        r
    );
    assert!(fs::read_to_string(dir.join("global_regime.md"))
        .unwrap()
        .contains("Half-life days"));
    let bad = tmp.0.join("invalid");
    refusal(
        &run(args()
            .args(["--extra-slip-bps", "-1", "--reports-dir"])
            .arg(&bad)),
        "extra-slip-bps",
    );
    assert!(!bad.exists());
    refusal(
        &run(args().args(["--reports-dir", "paper/reports"])),
        "historical artifacts",
    );
}

#[cfg(unix)]
#[test]
fn global_paper_offline_replay_reports_and_rejects_invalid_paths() {
    let temp = Temp::new();
    let input = temp.write("source.jsonl", "{\"schema_version\":1,\"ts_ms\":10,\"poll_index\":1,\"orders_submitted\":false,\"targets\":[],\"observations\":[],\"preflight_errors\":[\"simulated timeout\"]}\n");
    let replay = |out: &Path| {
        run(cli()
            .arg("global-paper")
            .arg("--replay-snapshots")
            .arg(&input)
            .arg("--reports-dir")
            .arg(out))
    };
    let directory = |output: std::process::Output| {
        success(&output);
        PathBuf::from(String::from_utf8(output.stdout).unwrap().trim())
    };
    let a = directory(replay(&temp.0.join("a")));
    let b = directory(replay(&temp.0.join("b")));
    for file in ["state.json", "events.jsonl"] {
        assert_eq!(
            std::fs::read(a.join(file)).unwrap(),
            std::fs::read(b.join(file)).unwrap()
        );
    }
    let out = run(cli()
        .args(["global-paper-report", "--run-dir"])
        .arg(&a)
        .arg("--json"));
    success(&out);
    let r: Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(r["poll_errors"], 1);
    assert_eq!(r["stop"]["stop_reason"], "replay_complete");
    assert!(!a.join(".lock").exists());
    assert!(a.join("global_paper_report.md").exists());
    refusal(&replay(Path::new("paper/reports")), "historical artifacts");
    let dest = temp.0.join("bad");
    let bad = temp.write("bad.json", r#"[{"canonical_asset":"BTC","long_venue":"hl_perp","short_venue":"okx_spot","target_notional_usd":1000}]"#);
    refusal(
        &run(cli()
            .args(["global-paper", "--targets-file"])
            .arg(bad)
            .arg("--reports-dir")
            .arg(&dest)),
        "spot short",
    );
    assert!(!dest.exists());
}

#[cfg(unix)]
#[test]
fn global_paper_empty_book_exits_by_max_polls_or_sigterm() {
    let temp = Temp::new();
    let targets = temp.write("targets.json", "[]");
    let parent = temp.0.join("runs");
    let command = || {
        let mut c = cli();
        c.args(["global-paper", "--targets-file"])
            .arg(&targets)
            .arg("--reports-dir")
            .arg(&parent);
        c
    };
    let out = run(command().args(["--max-polls", "1"]));
    success(&out);
    let run_dir = PathBuf::from(String::from_utf8(out.stdout).unwrap().trim());
    assert!(!run_dir.join(".lock").exists());
    let out = run(cli()
        .args(["global-paper", "--targets-file"])
        .arg(&targets)
        .arg("--resume-dir")
        .arg(&run_dir)
        .args(["--max-polls", "1"]));
    success(&out);
    let resumed: Value =
        serde_json::from_slice(&std::fs::read(run_dir.join("state.json")).unwrap()).unwrap();
    assert_eq!(resumed["poll_count"], 2);
    assert!(!run_dir.join(".lock").exists());
    refusal(
        &run(cli()
            .args(["global-paper", "--targets-file"])
            .arg(&targets)
            .args(["--resume-dir", "paper/reports"])),
        "historical artifacts",
    );
    let mut child = command()
        .stdout(std::process::Stdio::piped())
        .spawn()
        .unwrap();
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
    let ready = loop {
        if std::fs::read_dir(&parent)
            .unwrap()
            .flatten()
            .any(|e| e.path().join(".lock").exists())
        {
            break true;
        }
        if std::time::Instant::now() >= deadline || child.try_wait().unwrap().is_some() {
            break false;
        }
        std::thread::sleep(std::time::Duration::from_millis(10));
    };
    if !ready {
        let _ = child.kill();
        let _ = child.wait();
        panic!("paper process did not acquire lock");
    }
    assert!(Command::new("kill")
        .args(["-TERM", &child.id().to_string()])
        .status()
        .unwrap()
        .success());
    let out = child.wait_with_output().unwrap();
    success(&out);
    let signaled = PathBuf::from(String::from_utf8(out.stdout).unwrap().trim());
    assert!(!signaled.join(".lock").exists());
    let summary: Value =
        serde_json::from_slice(&std::fs::read(signaled.join("stop_summary.json")).unwrap())
            .unwrap();
    assert_eq!(summary["stop_reason"], "signal_sigterm");
}
