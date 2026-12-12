use super::*;
use crate::pulse;
use std::io;

#[derive(Clone, Copy, PartialEq)]
pub(super) enum Source {
    Automatic,
    Saved,
}

pub(super) struct Choice {
    pub selected: Source,
    pub reply: mpsc::Sender<Source>,
    automatic: Prep,
    saved: Prep,
    bar: &'static str,
    auto_drift: bool,
    saved_drift: bool,
    different_curves: bool,
    cue_off_grid: bool,
}

fn timing(p: Prep, rate: u32) -> String {
    let seconds = Prep::frame(p.anchor, rate) as f64 / f64::from(rate);
    format!("  {} BPM · Start {seconds:.6}s", format_bpm(p.bpm))
}

impl Choice {
    pub fn lines(
        &self,
        deck: Deck,
        name: &str,
        channels: [ChannelStatus; 2],
        rate: u32,
    ) -> Vec<Line<'static>> {
        let option = |source, label: &str, detail: &str| {
            let (marker, style) = if self.selected == source {
                (">", chrome::selected())
            } else {
                (" ", rail(ICE))
            };
            Line::styled(format!("{marker} {label} · {detail}"), style)
        };
        let drift = |changed| {
            if changed {
                "drift adjusted"
            } else {
                "no drift edit"
            }
        };
        let cue = match self.saved.cue {
            Some(t) if self.cue_off_grid => format!("  Cue {t:.3}s off grid"),
            Some(t) => format!("  Cue {t:.3}s only with Saved"),
            None => "  Cue at Grid Start".into(),
        };
        vec![
            Line::styled(
                format!("Deck {} · Choose grid    Ctrl+C Quit", deck_name(deck)),
                rail(DECK[deck as usize]),
            ),
            name.to_owned().into(),
            option(Source::Automatic, "Automatic", self.bar),
            timing(self.automatic, rate).into(),
            format!("  {} · No saved cue", drift(self.auto_drift)).into(),
            option(
                Source::Saved,
                "Saved",
                if self.different_curves {
                    "different drift curve"
                } else {
                    drift(self.saved_drift)
                },
            ),
            timing(self.saved, rate).into(),
            Line::styled(cue, AMBER),
            "Automatic is for this load only".into(),
            Line::styled("↑↓ Select   Enter Load   Esc Cancel", rail(AMBER)),
            Line::styled(
                format!(
                    "A  Q/W Vol {:3}   E/R Low {:3}",
                    channels[0].fader, channels[0].bass_eq
                ),
                rail(DECK[0]),
            ),
            Line::styled(
                format!(
                    "B  U/I Vol {:3}   O/P Low {:3}",
                    channels[1].fader, channels[1].bass_eq
                ),
                rail(DECK[1]),
            ),
        ]
    }
}

pub(super) enum LoadEvent {
    Choose(Choice),
    Ready(io::Result<Box<Prepared>>),
}

struct Timeline {
    prep: Prep,
    offsets: Vec<i32>,
    corrected: Option<Vec<Stereo>>,
    bar: &'static str,
}

impl Timeline {
    fn detect(samples: &[Stereo], rate: u32) -> Option<Self> {
        let (bpm, anchor, mut offsets) = pulse::detect(samples, rate)?;
        let corrected = pulse::stabilize(samples, rate, &offsets);
        let samples = corrected.as_deref().unwrap_or(samples);
        if corrected.is_none() {
            offsets.clear();
        }
        let anchor = pulse::kick_phase(samples, rate, bpm, anchor);
        let shift = pulse::downbeat(samples, rate, bpm, anchor);
        let anchor = anchor + shift.unwrap_or(0) as f64 * 60000.0 / f64::from(bpm);
        let prep = Prep {
            bpm,
            anchor,
            cue: None,
        };
        prep.engine(rate, samples.len())?;
        Some(Self {
            prep,
            offsets,
            corrected,
            bar: if shift.is_some() {
                "Auto 4/4"
            } else {
                "Check beat 1"
            },
        })
    }

    fn applied_curve(&self, rate: u32) -> Vec<i32> {
        let mut curve = pulse::correction(&self.offsets).unwrap_or_default();
        // Each eight-second interval uses the next knot. Beyond the last
        // knot the resampler keeps the offset constant.
        if let Some(audio) = &self.corrected {
            curve.truncate(audio.len().div_ceil(rate as usize * 8) + 1);
        }
        while curve.len() > 1 && curve.last() == curve.get(curve.len() - 2) {
            curve.pop();
        }
        if curve.len() == 1 {
            curve.clear();
        }
        curve
    }

    fn agrees(&self, saved: &Self, rate: u32) -> bool {
        self.prep.bpm == saved.prep.bpm
            && Prep::frame(self.prep.anchor, rate) == Prep::frame(saved.prep.anchor, rate)
            && self.applied_curve(rate) == saved.applied_curve(rate)
    }
}

pub(super) fn prepare(
    bytes: Vec<u8>,
    name: String,
    directory: Option<PathBuf>,
    rate: u32,
    events: &mpsc::Sender<LoadEvent>,
) -> io::Result<Box<Prepared>> {
    let original = decode_wav(&bytes, rate)?;
    let mut record = directory.map(|dir| record_path(&dir, &bytes));
    drop(bytes);
    let automatic = Timeline::detect(&original, rate);
    let mut read_notice = String::new();
    let mut saved = None;
    if let Some(path) = &record {
        let result = Prep::read_record(path).and_then(|entry| {
            let Some((prep, offsets)) = entry else {
                return Ok(None);
            };
            let invalid = || io::Error::new(io::ErrorKind::InvalidData, "Invalid saved timing");
            // Both candidates start from the same unmodified decode.
            let corrected = if offsets.is_empty() {
                None
            } else {
                Some(pulse::stabilize(&original, rate, &offsets).ok_or_else(invalid)?)
            };
            let length = corrected.as_ref().unwrap_or(&original).len();
            let grid = prep.engine(rate, length).ok_or_else(invalid)?;
            Ok(Some((
                Timeline {
                    prep,
                    offsets,
                    corrected,
                    bar: "Saved",
                },
                grid.cue,
            )))
        });
        match result {
            Ok(entry) => saved = entry,
            Err(error) => {
                read_notice = UNREADABLE_PREP.into();
                if error.kind() == io::ErrorKind::InvalidData {
                    record = None;
                }
            }
        }
    }
    // Hold only candidate PCM while the DJ decides. Build visualizations once.
    let mut original = Some(original);
    if automatic.as_ref().is_some_and(|t| t.corrected.is_some())
        && saved.as_ref().is_none_or(|(t, _)| t.corrected.is_some())
    {
        original = None;
    }
    let mut temporary = false;
    if let (Some(auto), Some((stored, cue))) = (&automatic, &saved)
        && !auto.agrees(stored, rate)
    {
        let (reply, answer) = mpsc::channel();
        let choice = Choice {
            selected: Source::Automatic,
            reply,
            automatic: auto.prep,
            saved: stored.prep,
            bar: auto.bar,
            auto_drift: !auto.offsets.is_empty(),
            saved_drift: !stored.offsets.is_empty(),
            different_curves: auto.corrected.is_some()
                && stored.corrected.is_some()
                && auto.applied_curve(rate) != stored.applied_curve(rate),
            cue_off_grid: *cue == LaunchCue::Incompatible,
        };
        let cancelled = || io::Error::other("Load cancelled");
        events
            .send(LoadEvent::Choose(choice))
            .map_err(|_| cancelled())?;
        temporary = answer.recv().map_err(|_| cancelled())? == Source::Automatic;
    }
    let suggestion = automatic.as_ref().map(|t| t.prep.bpm);
    let saved_record = saved.as_ref().map(|(t, _)| (t.prep, t.offsets.clone()));
    let mut timeline = if saved.is_some() && !temporary {
        drop(automatic);
        saved.map(|(t, _)| t)
    } else {
        drop(saved);
        if let Some(auto) = &automatic
            && read_notice.is_empty()
        {
            let timing = if auto.offsets.is_empty() {
                ""
            } else {
                " · drift adjusted"
            };
            read_notice = format!(
                "{} · grid starts at {:.3}s{timing}",
                auto.bar, auto.prep.anchor
            );
        }
        automatic
    };
    let samples = timeline
        .as_mut()
        .and_then(|t| t.corrected.take())
        .or(original)
        .expect("Selected PCM");
    let suggestion = suggestion.or_else(|| crate::tempo::estimate(&samples, rate));
    Ok(Box::new(Prepared {
        view: TrackView {
            name,
            length: samples.len(),
            wave: LocalWave::new(&samples, rate),
            spectrum: Some(std::sync::Arc::new(Spectrum::new(&samples, rate))),
            prep: timeline.as_ref().map(|t| t.prep),
            bar_label: timeline.as_ref().map_or("Manual", |t| t.bar),
            drift: timeline.map_or_else(Vec::new, |t| t.offsets),
            saved_record,
            temporary,
            suggestion,
            record,
            read_notice,
        },
        audio: crate::analysis::Analyzed::new(samples, rate),
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn agreement_uses_native_bpm_device_frames_and_applied_curve() {
        let prep = Prep {
            bpm: 125323,
            anchor: 1.232,
            cue: None,
        };
        let auto = Timeline {
            prep,
            offsets: vec![0, 15, 30, 45, 60],
            corrected: None,
            bar: "Auto 4/4",
        };
        let mut saved = Timeline {
            prep: Prep {
                cue: Some(prep.anchor),
                ..prep
            },
            offsets: vec![3, 18, 33, 48, 63],
            corrected: None,
            bar: "Saved",
        };
        assert!(auto.agrees(&saved, 48000));
        saved.prep.bpm += 1;
        assert!(!auto.agrees(&saved, 48000));
        saved.prep = prep;
        saved.prep.anchor += 0.00003;
        assert!(auto.agrees(&saved, 8000));
        assert!(!auto.agrees(&saved, 48000));
        saved.prep = prep;
        saved.offsets = vec![0, 15, 31, 45, 60];
        assert!(!auto.agrees(&saved, 48000));

        let a = Prep {
            anchor: 1.232010,
            ..prep
        };
        let b = Prep {
            anchor: 1.232011,
            ..prep
        };
        assert_ne!(timing(a, 48000), timing(b, 48000));
        assert_eq!(timing(a, 8000), timing(b, 8000));
    }
}
