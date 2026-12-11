use std::io::{self, ErrorKind, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use breaking_hz::local::{LaunchCue, PreparedGrid};

#[derive(Clone, Copy, PartialEq)]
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
                || bar > u64::MAX as f64
                || (self.anchor + bar * self.bar_seconds() - seconds).abs() > 1e-8
            {
                return LaunchCue::Incompatible;
            }
            let bar = bar as u64;
            let bpm = u128::from(self.bpm);
            let position = anchor as u128 * bpm + u128::from(bar) * u128::from(rate) * 240_000;
            if position >= length as u128 * bpm {
                LaunchCue::Incompatible
            } else {
                LaunchCue::Bar(bar)
            }
        });
        Some(PreparedGrid {
            bpm: self.bpm,
            anchor,
            cue,
        })
    }

    pub fn read(path: &Path) -> io::Result<Option<Self>> {
        Ok(Self::read_record(path)?.map(|(prep, _)| prep))
    }

    pub fn read_record(path: &Path) -> io::Result<Option<(Self, Vec<i32>)>> {
        let text = match std::fs::read_to_string(path) {
            Ok(text) => text,
            Err(error) if error.kind() == ErrorKind::NotFound => return Ok(None),
            Err(error) => return Err(error),
        };
        let invalid = || io::Error::new(ErrorKind::InvalidData, "invalid prep record");
        let mut fields = text.split_whitespace();
        let version = fields.next();
        if !matches!(version, Some("v1" | "v2")) {
            return Err(invalid());
        }
        let bpm = fields
            .next()
            .and_then(|v| v.parse().ok())
            .ok_or_else(invalid)?;
        let anchor = fields
            .next()
            .and_then(|v| v.parse::<f64>().ok())
            .filter(|seconds| seconds.is_finite() && *seconds >= 0.0)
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
        // v1 records always refer to the unmodified WAV. Only edits on
        // drift-corrected audio need the eight-second offsets (milliseconds).
        let mut offsets = Vec::new();
        if version == Some("v2") {
            for field in fields.by_ref() {
                let value = field.parse::<i32>().map_err(|_| invalid())?;
                if value.abs_diff(offsets.last().copied().unwrap_or(0)) > 35 {
                    return Err(invalid());
                }
                offsets.push(value);
            }
            if offsets.len() < 5 {
                return Err(invalid());
            }
        }
        if fields.next().is_some() {
            return Err(invalid());
        }
        Ok(Some((Self { bpm, anchor, cue }, offsets)))
    }

    #[cfg(test)]
    pub fn save(self, path: &Path) -> io::Result<()> {
        self.save_record(path, &[])
    }

    pub fn save_record(self, path: &Path, offsets: &[i32]) -> io::Result<()> {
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
        let version = if offsets.is_empty() { "v1" } else { "v2" };
        let result = (|| {
            write!(file, "{version} {} {} {cue}", self.bpm, self.anchor)?;
            for offset in offsets {
                write!(file, " {offset}")?;
            }
            writeln!(file)
        })()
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
    const FNV1A_128_OFFSET: u128 = 0x6c62272e07bb014262b821756295c58d;
    const FNV1A_128_PRIME: u128 = 0x1000000000000000000013b;
    let digest = bytes.iter().fold(FNV1A_128_OFFSET, |hash, byte| {
        (hash ^ u128::from(*byte)).wrapping_mul(FNV1A_128_PRIME)
    });
    directory.join(format!("{digest:032x}.txt"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_fractional_bar_in_the_final_frame_is_a_valid_launch_cue() {
        let mut prep = Prep {
            bpm: 399_933,
            anchor: 0.0,
            cue: None,
        };
        prep.cue = Some(prep.bar_seconds());
        assert!(matches!(
            prep.engine(8_000, 4_801).unwrap().cue,
            LaunchCue::Bar(1)
        ));
        assert!(matches!(
            prep.engine(8_000, 4_800).unwrap().cue,
            LaunchCue::Incompatible
        ));
    }
}
