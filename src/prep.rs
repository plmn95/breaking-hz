use std::io::{self, ErrorKind, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use breaking_hz::local::{LaunchCue, PreparedGrid};

#[derive(Clone, Copy)]
pub struct Prep {
    pub bpm: u32,
    pub anchor: f64,
    pub cue: Option<f64>,
}

impl Prep {
    pub fn frame(seconds: f64, rate: u32) -> usize {
        (seconds * f64::from(rate)).round() as usize
    }

    pub fn bar_seconds(self) -> f64 {
        240_000.0 / f64::from(self.bpm)
    }

    pub fn engine(self, rate: u32, length: usize) -> Option<PreparedGrid> {
        let anchor = Self::frame(self.anchor, rate);
        if !(20_000..=400_000).contains(&self.bpm)
            || !self.anchor.is_finite()
            || self.anchor < 0.0
            || anchor >= length
        {
            return None;
        }
        let cue = self.cue.map_or(LaunchCue::GridStart, |seconds| {
            let bar = ((seconds - self.anchor) / self.bar_seconds()).round();
            if !seconds.is_finite()
                || bar < 0.0
                || (self.anchor + bar * self.bar_seconds() - seconds).abs() > 1e-8
                || Self::frame(seconds, rate) >= length
            {
                LaunchCue::Incompatible
            } else {
                LaunchCue::Bar(bar as u64)
            }
        });
        Some(PreparedGrid {
            bpm: self.bpm,
            anchor,
            cue,
        })
    }

    pub fn read(path: &Path) -> io::Result<Option<Self>> {
        let text = match std::fs::read_to_string(path) {
            Ok(text) => text,
            Err(error) if error.kind() == ErrorKind::NotFound => return Ok(None),
            Err(error) => return Err(error),
        };
        let invalid = || io::Error::new(ErrorKind::InvalidData, "invalid prep record");
        let mut fields = text.split_whitespace();
        if fields.next() != Some("v1") {
            return Err(invalid());
        }
        let bpm = fields
            .next()
            .and_then(|v| v.parse().ok())
            .ok_or_else(invalid)?;
        let anchor = fields
            .next()
            .and_then(|v| v.parse().ok())
            .ok_or_else(invalid)?;
        let cue = match fields.next() {
            Some("-") => None,
            Some(v) => Some(
                v.parse::<f64>()
                    .ok()
                    .filter(|v| v.is_finite() && *v >= 0.0)
                    .ok_or_else(invalid)?,
            ),
            None => return Err(invalid()),
        };
        if fields.next().is_some() {
            return Err(invalid());
        }
        Ok(Some(Self { bpm, anchor, cue }))
    }

    pub fn save(self, path: &Path) -> io::Result<()> {
        static NEXT_TEMP: AtomicU64 = AtomicU64::new(0);
        let parent = path.parent().expect("prep path has a parent");
        std::fs::create_dir_all(parent)?;
        let temp = parent.join(format!(
            ".prep-{}-{}.tmp",
            std::process::id(),
            NEXT_TEMP.fetch_add(1, Ordering::Relaxed)
        ));
        let mut file = std::fs::File::create_new(&temp)?;
        let cue = self.cue.map_or_else(|| "-".into(), |cue| cue.to_string());
        let result = writeln!(file, "v1 {} {} {cue}", self.bpm, self.anchor)
            .and_then(|()| file.sync_all())
            .and_then(|()| std::fs::rename(&temp, path));
        if result.is_err() {
            let _ = std::fs::remove_file(temp);
        }
        result
    }
}

pub fn record_directory() -> Option<PathBuf> {
    let home = || std::env::var_os("HOME").map(PathBuf::from);
    let state = if cfg!(target_os = "macos") {
        home()?.join("Library/Application Support")
    } else {
        std::env::var_os("XDG_STATE_HOME")
            .map(PathBuf::from)
            .filter(|path| path.is_absolute())
            .or_else(|| home().map(|path| path.join(".local/state")))?
    };
    Some(state.join("breaking-hz/prep"))
}

pub fn record_path(directory: &Path, bytes: &[u8]) -> PathBuf {
    // Stable FNV-1a over the original file, shared by byte-identical copies.
    let digest = bytes
        .iter()
        .fold(0x6c62272e07bb014262b821756295c58du128, |hash, byte| {
            (hash ^ u128::from(*byte)).wrapping_mul(0x1000000000000000000013b)
        });
    directory.join(format!("{digest:032x}.txt"))
}
