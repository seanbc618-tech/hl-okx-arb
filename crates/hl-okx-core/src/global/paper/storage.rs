//! Run-directory ownership and crash recovery from the snapshot journal.
use super::{
    runtime::{apply, json_line, read_json},
    GlobalPaperConfig, GlobalPaperEngine, GlobalPaperState,
};
use crate::paper::runtime::{atomic_bytes, persist, pid_is_alive};
use anyhow::{ensure, Context, Result};
use std::{
    fs::{self, File, OpenOptions},
    io::{BufRead, BufReader},
    path::{Path, PathBuf},
};

#[cfg(unix)]
fn lock_directory(file: &File) -> Result<()> {
    use std::{ffi::c_int, os::fd::AsRawFd};
    extern "C" {
        fn flock(fd: c_int, operation: c_int) -> c_int;
    }
    const LOCK_EX: c_int = 2;
    const LOCK_NB: c_int = 4;
    // SAFETY: the directory descriptor stays open for the lifetime of the guard.
    if unsafe { flock(file.as_raw_fd(), LOCK_EX | LOCK_NB) } != 0 {
        return Err(std::io::Error::last_os_error()).context("paper run is locked");
    }
    Ok(())
}

#[cfg(not(unix))]
fn lock_directory(_: &File) -> Result<()> {
    anyhow::bail!("global paper runtime requires Unix directory locking")
}

pub(super) struct Lock {
    marker: PathBuf,
    _directory: File,
}

impl Lock {
    pub(super) fn acquire(dir: &Path) -> Result<Self> {
        let directory = File::open(dir)?;
        lock_directory(&directory)?;
        let marker = dir.join(".lock");
        if let Ok(meta) = fs::symlink_metadata(&marker) {
            ensure!(meta.file_type().is_file(), "invalid paper PID lock");
            let pid: u32 = fs::read_to_string(&marker)?
                .trim()
                .parse()
                .context("invalid paper PID lock")?;
            ensure!(
                pid > 0 && !pid_is_alive(pid),
                "paper run has live or invalid PID {pid}"
            );
            fs::remove_file(&marker)?;
        }
        atomic_bytes(&marker, format!("{}\n", std::process::id()).as_bytes())?;
        Ok(Self {
            marker,
            _directory: directory,
        })
    }
}
impl Drop for Lock {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.marker);
    }
}

pub(super) fn regular_files(dir: &Path) -> Result<()> {
    for name in [
        "state.json",
        "config.json",
        "snapshots.jsonl",
        "events.jsonl",
        "stop_summary.json",
    ] {
        match fs::symlink_metadata(dir.join(name)) {
            Ok(m) => {
                ensure!(m.file_type().is_file(), "invalid paper file {name}");
                #[cfg(unix)]
                {
                    use std::os::unix::fs::MetadataExt;
                    ensure!(m.nlink() == 1, "linked paper file {name}");
                }
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            Err(e) => return Err(e.into()),
        }
    }
    Ok(())
}

pub(super) fn recover(dir: &Path, cfg: &GlobalPaperConfig) -> Result<GlobalPaperEngine> {
    let saved: GlobalPaperState = read_json(&dir.join("state.json"))?;
    GlobalPaperEngine::from_state(cfg.clone(), saved.clone())?;
    let path = dir.join("snapshots.jsonl");
    let mut engine = GlobalPaperEngine::new(cfg.clone())?;
    let mut journal = BufReader::new(File::open(&path)?);
    let mut row = Vec::new();
    let mut events = Vec::new();
    let mut offset = 0;
    let mut checkpoint_matches =
        saved.poll_count == 0 && serde_json::to_vec(engine.state())? == serde_json::to_vec(&saved)?;
    loop {
        row.clear();
        if journal.read_until(b'\n', &mut row)? == 0 || !row.ends_with(b"\n") {
            break;
        }
        for event in apply(&mut engine, &serde_json::from_slice(&row)?)? {
            json_line(&event, &mut events)?;
        }
        offset += row.len() as u64;
        if engine.state().poll_count == saved.poll_count {
            checkpoint_matches = serde_json::to_vec(engine.state())? == serde_json::to_vec(&saved)?;
        }
    }
    ensure!(
        checkpoint_matches,
        "paper checkpoint disagrees with snapshot journal"
    );
    let snapshots = OpenOptions::new().write(true).open(path)?;
    snapshots.set_len(offset)?;
    snapshots.sync_all()?;
    atomic_bytes(&dir.join("events.jsonl"), &events)?;
    persist(&dir.join("state.json"), engine.state())?;
    Ok(engine)
}
