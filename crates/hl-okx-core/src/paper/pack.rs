//! Validate and curate existing paper recordings for offline analysis.

use super::record::{read_frames, SCHEMA_VERSION};
use crate::{universe::is_banned_from_cfg, venues::paths::resolve_output_dir, Config};
use anyhow::{bail, ensure, Context, Result};
use serde::Serialize;
use std::{
    collections::BTreeSet,
    fs::{self, File, OpenOptions},
    io::{BufReader, BufWriter, ErrorKind, Write},
    path::{Path, PathBuf},
    sync::atomic::{AtomicUsize, Ordering},
};

#[derive(Serialize)]
pub struct PackSummary {
    pub output_path: PathBuf,
    pub input_paths: Vec<PathBuf>,
    pub schema_version: u32,
    pub frames_read: usize,
    pub frames_written: usize,
    pub frames_filtered_out: usize,
    pub start_ts_ms: i64,
    pub end_ts_ms: i64,
    pub coins_present: Vec<String>,
    pub bytes_written: u64,
}

fn ensure_absent(path: &Path) -> Result<()> {
    match path.symlink_metadata() {
        Ok(_) => bail!("output already exists: {}", path.display()),
        Err(error) if error.kind() == ErrorKind::NotFound => Ok(()),
        Err(error) => Err(error).with_context(|| format!("check output {}", path.display())),
    }
}

struct TempFile(PathBuf);
impl Drop for TempFile {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.0);
    }
}

fn create_temp(parent: &Path) -> Result<(TempFile, File)> {
    static NEXT: AtomicUsize = AtomicUsize::new(0);
    loop {
        let path = parent.join(format!(
            ".snapshots-pack-{}-{}.tmp",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        match OpenOptions::new().write(true).create_new(true).open(&path) {
            Ok(file) => return Ok((TempFile(path), file)),
            Err(error) if error.kind() == ErrorKind::AlreadyExists => continue,
            Err(error) => return Err(error).with_context(|| format!("create {}", path.display())),
        }
    }
}

/// Pack validated frames and publish a new JSONL file without replacing a destination.
pub fn pack_snapshots(
    cfg: &Config,
    inputs: &[PathBuf],
    output: &Path,
    start_ms: Option<i64>,
    end_ms: Option<i64>,
    coins: Option<&[String]>,
) -> Result<PackSummary> {
    ensure_absent(output)?;
    ensure!(
        !output
            .components()
            .any(|part| part == std::path::Component::ParentDir),
        "output must not contain parent traversal"
    );
    ensure!(
        output.extension().is_some_and(|ext| ext == "jsonl"),
        "output must be a .jsonl file"
    );
    let parent = output
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));
    let parent = resolve_output_dir(&cfg.repo_root, parent, false)?;
    let destination = parent.join(output.file_name().context("missing output filename")?);
    ensure_absent(&destination)?;
    ensure!(
        !inputs.is_empty(),
        "at least one recording input is required"
    );
    ensure!(
        start_ms.zip(end_ms).is_none_or(|(start, end)| start <= end),
        "start-ms cannot exceed end-ms"
    );
    let allowed = coins
        .map(|coins| -> Result<BTreeSet<_>> {
            ensure!(!coins.is_empty(), "coins list must not be empty");
            coins
                .iter()
                .map(|coin| {
                    let coin = coin.trim().to_uppercase();
                    ensure!(!coin.is_empty(), "coins list contains an empty symbol");
                    ensure!(!is_banned_from_cfg(&coin, cfg), "blacklisted coin {coin}");
                    Ok(coin)
                })
                .collect()
        })
        .transpose()?;

    let mut frames = Vec::new();
    let mut frames_read = 0;
    let mut previous = None;
    let mut coins_present = BTreeSet::new();
    for input in inputs {
        let file =
            File::open(input).with_context(|| format!("open recording {}", input.display()))?;
        let mut input_has_frames = false;
        for (index, frame) in read_frames(BufReader::new(file)).enumerate() {
            let line = index + 1;
            let mut frame = frame.with_context(|| format!("read recording {}", input.display()))?;
            input_has_frames = true;
            ensure!(previous.is_none_or(|ts| frame.ts_ms > ts),
                "{} line {line}: non-increasing timestamp {} (overlapping or out-of-order recording)",input.display(),frame.ts_ms);
            previous = Some(frame.ts_ms);
            frames_read += 1;
            for (coin, market) in &frame.markets {
                ensure!(
                    coin == &market.snap.coin,
                    "{} line {line}: market key {coin} differs from snapshot {}",
                    input.display(),
                    market.snap.coin
                );
                ensure!(
                    !is_banned_from_cfg(coin, cfg)
                        && cfg.specs.get(coin).is_none_or(|spec| !is_banned_from_cfg(
                            &spec.okx_inst_id,
                            cfg
                        ) && !is_banned_from_cfg(
                            &spec.hl_coin,
                            cfg
                        )),
                    "{} line {line}: blacklisted market {coin}",
                    input.display()
                );
            }
            if start_ms.is_some_and(|start| frame.ts_ms < start)
                || end_ms.is_some_and(|end| frame.ts_ms > end)
            {
                continue;
            }
            if let Some(allowed) = &allowed {
                if !frame.markets.is_empty() {
                    frame.markets.retain(|coin, _| allowed.contains(coin));
                    if frame.markets.is_empty() {
                        continue;
                    }
                }
            }
            coins_present.extend(frame.markets.keys().cloned());
            frames.push(frame);
        }
        ensure!(
            input_has_frames,
            "recording contains 0 frames: {}",
            input.display()
        );
    }
    let start_ts_ms = frames
        .first()
        .context("recording contains 0 frames after filtering")?
        .ts_ms;
    let end_ts_ms = frames
        .last()
        .context("recording contains 0 frames after filtering")?
        .ts_ms;
    ensure_absent(&destination)?;
    fs::create_dir_all(&parent)?;
    let (temp, file) = create_temp(&parent)?;
    let mut writer = BufWriter::new(file);
    for frame in &frames {
        serde_json::to_writer(&mut writer, frame)?;
        writer.write_all(b"\n")?;
    }
    writer.flush()?;
    writer.get_ref().sync_all()?;
    let bytes_written = writer.get_ref().metadata()?.len();
    drop(writer);
    fs::hard_link(&temp.0, &destination).with_context(|| {
        format!(
            "publish new output {} without overwrite",
            destination.display()
        )
    })?;
    fs::remove_file(&temp.0)?;
    Ok(PackSummary {
        output_path: output.to_owned(),
        input_paths: inputs.to_vec(),
        schema_version: SCHEMA_VERSION,
        frames_read,
        frames_written: frames.len(),
        frames_filtered_out: frames_read - frames.len(),
        start_ts_ms,
        end_ts_ms,
        coins_present: coins_present.into_iter().collect(),
        bytes_written,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        config::load_config,
        paper::{acceptance::fixture, record::append_frame},
    };

    #[test]
    fn validation_covers_filtered_frames_and_preserves_original_empty_frames() -> Result<()> {
        let cfg = load_config(None)?;
        let dir = crate::download::report_directory(&std::env::temp_dir())?;
        let input = dir.join("recording.jsonl");
        let output = dir.join("missing/packed.jsonl");
        let btc = fixture(1000, 100., 100.);
        append_frame(&input, 1000, &btc)?;
        append_frame(&input, 2000, &Default::default())?;
        let mut banned = fixture(3000, 100., 100.);
        let mut market = banned.remove("BTC").unwrap();
        market.snap.coin = "SKHX".into();
        banned.insert("SKHX".into(), market);
        append_frame(&input, 3000, &banned)?;
        let error = pack_snapshots(
            &cfg,
            std::slice::from_ref(&input),
            &output,
            None,
            Some(2000),
            Some(&["BTC".into()]),
        )
        .err()
        .context("accepted banned frame")?;
        assert!(error.to_string().contains("line 3: blacklisted"));
        assert!(!output.parent().unwrap().exists());

        fs::write(&input, [])?;
        append_frame(&input, 1000, &btc)?;
        append_frame(&input, 2000, &Default::default())?;
        let report = pack_snapshots(&cfg, &[input], &output, None, None, Some(&[" eth ".into()]))?;
        assert_eq!(
            (
                report.frames_read,
                report.frames_written,
                report.frames_filtered_out
            ),
            (2, 1, 1)
        );
        assert_eq!(report.start_ts_ms, 2000);
        assert!(report.coins_present.is_empty());
        assert_eq!(report.bytes_written, fs::metadata(output)?.len());
        fs::remove_dir_all(dir)?;
        Ok(())
    }

    #[cfg(unix)]
    #[test]
    fn dangling_output_symlink_is_refused_before_opening_input() -> Result<()> {
        let cfg = load_config(None)?;
        let dir = crate::download::report_directory(&std::env::temp_dir())?;
        let output = dir.join("out.jsonl");
        let missing = dir.join("missing.jsonl");
        std::os::unix::fs::symlink(&missing, &output)?;
        let error = pack_snapshots(
            &cfg,
            std::slice::from_ref(&missing),
            &output,
            None,
            None,
            None,
        )
        .err()
        .context("accepted dangling symlink")?;
        assert!(error.to_string().contains("output already exists"));
        assert_eq!(fs::read_link(output)?, missing);
        fs::remove_dir_all(dir)?;
        Ok(())
    }
}
