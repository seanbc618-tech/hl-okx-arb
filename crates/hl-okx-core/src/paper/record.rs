//! Versioned JSONL frames at the paper engine's input boundary.
use super::market::Markets;
use anyhow::{ensure, Context, Result};
use serde::{Deserialize, Serialize};
use std::{
    fs::OpenOptions,
    io::{BufRead, Write},
    path::Path,
};

pub const SCHEMA_VERSION: u32 = 1;

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RecordedFrame<M = Markets> {
    pub schema_version: u32,
    pub ts_ms: i64,
    pub markets: M,
}

pub fn append_frame(path: &Path, ts_ms: i64, markets: &Markets) -> Result<()> {
    let frame = RecordedFrame {
        schema_version: SCHEMA_VERSION,
        ts_ms,
        markets,
    };
    let mut bytes = serde_json::to_vec(&frame).context("encode market frame")?;
    bytes.push(b'\n');
    OpenOptions::new()
        .create(true)
        .append(true)
        .open(path)
        .and_then(|mut file| {
            file.write_all(&bytes)?;
            file.sync_data()
        })
        .with_context(|| format!("append market frame to {}", path.display()))
}

/// Stream frames in file order, stopping after the first read or schema error.
pub fn read_frames(reader: impl BufRead) -> impl Iterator<Item = Result<RecordedFrame>> {
    reader
        .lines()
        .enumerate()
        .scan(false, |failed, (index, line)| {
            if *failed {
                return None;
            }
            let result = (|| {
                let frame: RecordedFrame = serde_json::from_str(&line?)?;
                ensure!(
                    frame.schema_version == SCHEMA_VERSION,
                    "unsupported market frame schema_version {} (expected {SCHEMA_VERSION})",
                    frame.schema_version
                );
                Ok(frame)
            })()
            .with_context(|| format!("market frame line {}", index + 1));
            *failed = result.is_err();
            Some(result)
        })
}
