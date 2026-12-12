//! Local track preparation and frame-based transport.
use std::io::{self, ErrorKind};
use std::path::Path;

use crate::engine::Deck;

pub type Stereo = [f32; 2];

pub fn read_wav(path: &Path, device_rate: u32) -> io::Result<Vec<Stereo>> {
    decode_wav(&std::fs::read(path)?, device_rate)
}

pub fn decode_wav(bytes: &[u8], device_rate: u32) -> io::Result<Vec<Stereo>> {
    let invalid = || io::Error::new(ErrorKind::InvalidData, "Invalid or truncated WAV");
    let unsupported = || io::Error::new(ErrorKind::InvalidData, "Expected stereo 16-bit PCM WAV");
    let word = |bytes: &[u8]| u16::from_le_bytes([bytes[0], bytes[1]]);
    let dword = |bytes: &[u8]| u32::from_le_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]);
    if bytes.len() < 12 || &bytes[..4] != b"RIFF" || &bytes[8..12] != b"WAVE" {
        return Err(invalid());
    }
    let end = (dword(&bytes[4..]) as usize)
        .checked_add(8)
        .ok_or_else(invalid)?;
    let mut chunks = bytes.get(12..end).ok_or_else(invalid)?;
    let mut rate = None;
    let mut data = None;
    while !chunks.is_empty() {
        let header = chunks.get(..8).ok_or_else(invalid)?;
        let size = dword(&header[4..]) as usize;
        let payload = chunks.get(8..8 + size).ok_or_else(invalid)?;
        match &header[..4] {
            b"fmt " if rate.is_none() => {
                if size < 16 {
                    return Err(invalid());
                }
                let pcm = word(payload) == 1
                    || (word(payload) == 0xfffe
                        && size >= 40
                        && word(&payload[16..]) >= 22
                        && word(&payload[18..]) == 16
                        && payload[24..40]
                            == [1, 0, 0, 0, 0, 0, 16, 0, 128, 0, 0, 170, 0, 56, 155, 113]);
                if !pcm
                    || word(&payload[2..]) != 2
                    || word(&payload[12..]) != 4
                    || word(&payload[14..]) != 16
                {
                    return Err(unsupported());
                }
                let sample_rate = dword(&payload[4..]);
                if !(8_000..=384_000).contains(&sample_rate) {
                    return Err(io::Error::new(
                        ErrorKind::InvalidData,
                        "Unsupported WAV sample rate",
                    ));
                }
                rate = Some(sample_rate);
            }
            b"data" if data.is_none() => data = Some(payload),
            _ => {}
        }
        chunks = chunks.get(8 + size + size % 2..).ok_or_else(invalid)?;
    }
    let rate = u64::from(rate.filter(|&rate| rate != 0).ok_or_else(invalid)?);
    let data = data
        .filter(|data| !data.is_empty() && data.len() % 4 == 0)
        .ok_or_else(invalid)?;
    let source_len = data.len() / 4;
    let device_rate = u64::from(device_rate);
    if device_rate == 0 {
        return Err(invalid());
    }
    let length =
        usize::try_from((source_len as u64 * device_rate).div_ceil(rate)).map_err(|_| invalid())?;
    let mut samples = Vec::new();
    samples
        .try_reserve_exact(length)
        .map_err(io::Error::other)?;
    let sample = |frame: usize, channel: usize| {
        let offset = frame * 4 + channel * 2;
        i16::from_le_bytes([data[offset], data[offset + 1]]) as f32 / 32768.0
    };
    if device_rate < rate {
        downsample(&mut samples, length, source_len, rate, device_rate, sample);
        return Ok(samples);
    }
    for frame in 0..length {
        let position = frame as u64 * rate;
        let left = (position / device_rate) as usize;
        let right = (left + 1).min(source_len - 1);
        let fraction = (position % device_rate) as f32 / device_rate as f32;
        samples.push(std::array::from_fn(|channel| {
            let from = sample(left, channel);
            from + (sample(right, channel) - from) * fraction
        }));
    }
    Ok(samples)
}

fn downsample(
    output: &mut Vec<Stereo>,
    length: usize,
    source_len: usize,
    source_rate: u64,
    device_rate: u64,
    sample: impl Fn(usize, usize) -> f32,
) {
    // Precompute a windowed low-pass kernel for fractional source positions.
    const PHASES: u64 = 128;
    let ratio = device_rate as f64 / source_rate as f64;
    let radius = (16.0 / ratio).ceil() as i64;
    let kernels: Vec<Vec<f32>> = (0..PHASES)
        .map(|phase| {
            let fraction = phase as f64 / PHASES as f64;
            let mut taps: Vec<_> = (-radius..=radius)
                .map(|offset| {
                    let distance = offset as f64 - fraction;
                    let width = distance / radius as f64;
                    if width.abs() >= 1.0 {
                        return 0.0;
                    }
                    let angle = std::f64::consts::PI * ratio * 0.94 * distance;
                    let sinc = if angle == 0.0 {
                        1.0
                    } else {
                        angle.sin() / angle
                    };
                    (sinc * (1.0 + (std::f64::consts::PI * width).cos())) as f32
                })
                .collect();
            let scale: f32 = taps.iter().sum();
            taps.iter_mut().for_each(|tap| *tap /= scale);
            taps
        })
        .collect();
    for frame in 0..length {
        let position = frame as u64 * source_rate;
        let center = (position / device_rate) as i64;
        let phase = (position % device_rate) * PHASES / device_rate;
        let mut stereo = [0.0; 2];
        for (offset, &tap) in (-radius..=radius).zip(&kernels[phase as usize]) {
            let index = (center + offset).clamp(0, source_len as i64 - 1) as usize;
            for (channel, value) in stereo.iter_mut().enumerate() {
                *value += sample(index, channel) * tap;
            }
        }
        output.push(stereo);
    }
}

#[derive(Clone, Copy, Default)]
pub struct TrackPosition {
    pub cursor: usize,
    pub fractional_frame: u8,
    pub bpm_milli: u32,
    pub playing: bool,
    pub armed: bool,
    pub synced: bool,
    pub reference: bool,
}

impl TrackPosition {
    pub fn encode(self) -> u64 {
        (self.cursor.min(u32::MAX as usize) as u64) << 32
            | u64::from(self.fractional_frame) << 24
            | u64::from(self.bpm_milli) << 4
            | u64::from(self.reference) << 3
            | u64::from(self.synced) << 2
            | u64::from(self.armed) << 1
            | u64::from(self.playing)
    }

    pub fn decode(word: u64) -> Self {
        Self {
            cursor: (word >> 32) as usize,
            fractional_frame: (word >> 24) as u8,
            bpm_milli: ((word >> 4) & 0x000f_ffff) as u32,
            reference: word & 8 != 0,
            synced: word & 4 != 0,
            armed: word & 2 != 0,
            playing: word & 1 != 0,
        }
    }

    pub fn source_frame(self) -> f64 {
        self.cursor as f64 + f64::from(self.fractional_frame) / 256.0
    }
}

/// A manual grid starting at the first downbeat, in output-device frames.
#[derive(Clone, Copy)]
pub struct BeatGrid {
    beat_numerator: u128,
    bpm_milli: u128,
    downbeat: usize,
}

impl BeatGrid {
    pub fn new(rate: u32, bpm_milli: u32, downbeat: usize) -> Self {
        Self {
            beat_numerator: u128::from(rate) * 60_000,
            bpm_milli: u128::from(bpm_milli),
            downbeat,
        }
    }

    pub fn frame_at_beat(&self, beat: u128) -> u128 {
        self.downbeat as u128 + (beat * self.beat_numerator).div_ceil(self.bpm_milli)
    }

    pub fn beat_at_or_after(&self, frame: usize) -> u128 {
        if frame <= self.downbeat {
            return 0;
        }
        // Invert the ceiling by finding the first beat strictly after the prior frame.
        let prior = (frame - self.downbeat - 1) as u128;
        prior * self.bpm_milli / self.beat_numerator + 1
    }
}

#[derive(Clone, Copy, Default, PartialEq, Eq)]
pub enum LaunchCue {
    #[default]
    GridStart,
    Bar(u64),
    Incompatible,
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub struct PreparedGrid {
    pub bpm: u32,
    pub anchor: usize,
    pub cue: LaunchCue,
}

const FILTER_PHASES: usize = 32;
const FILTER_RADIUS: usize = 96;
const FILTER_TAPS: usize = FILTER_RADIUS * 2;
const FILTER_BANDS: usize = 36;
const FILTER_BAND_RATIO: f64 = 1.095;

struct RepitchFilter(Vec<[f32; FILTER_TAPS]>);

impl RepitchFilter {
    fn new() -> Self {
        // Built before the stream starts. Each band covers speeds up to its
        // upper edge, with a transition band below the output Nyquist limit.
        let mut kernels = Vec::with_capacity(FILTER_BANDS * FILTER_PHASES);
        for band in 1..=FILTER_BANDS {
            let cutoff = 0.94 / FILTER_BAND_RATIO.powi(band as i32) - 0.012;
            for phase in 0..FILTER_PHASES {
                let fraction = phase as f64 / FILTER_PHASES as f64;
                let mut taps = std::array::from_fn(|tap| {
                    let distance = tap as f64 + 1.0 - FILTER_RADIUS as f64 - fraction;
                    let width = distance / FILTER_RADIUS as f64;
                    let angle = std::f64::consts::PI * cutoff * distance;
                    let sinc = if angle == 0.0 {
                        1.0
                    } else {
                        angle.sin() / angle
                    };
                    (sinc * (1.0 + (std::f64::consts::PI * width).cos())) as f32
                });
                let sum: f32 = taps.iter().sum();
                taps.iter_mut().for_each(|tap| *tap /= sum);
                kernels.push(taps);
            }
        }
        Self(kernels)
    }

    fn band(speed: f64) -> usize {
        ((speed.ln() / FILTER_BAND_RATIO.ln()).ceil() as usize)
            .saturating_sub(1)
            .min(FILTER_BANDS - 1)
    }

    fn sample(&self, samples: &[Stereo], frame: usize, fraction: f32, band: usize) -> Stereo {
        let phase = (fraction * FILTER_PHASES as f32) as usize;
        let taps = &self.0[band * FILTER_PHASES + phase];
        let mut stereo = [0.0; 2];
        for (index, &tap) in taps.iter().enumerate() {
            let source = (frame + index + 1)
                .saturating_sub(FILTER_RADIUS)
                .min(samples.len() - 1);
            stereo[0] += samples[source][0] * tap;
            stereo[1] += samples[source][1] * tap;
        }
        stereo
    }
}

#[derive(Clone, Copy, Default)]
struct Nudge {
    delta: i32,
    frames: u32,
    mix: u32,
    fade_frames: u32,
}

impl Nudge {
    fn advance(&mut self) {
        self.mix = if self.delta > 0 {
            (self.mix + 1).min(self.fade_frames)
        } else {
            self.mix.saturating_sub(1)
        };
        if self.frames > 0 {
            self.frames -= 1;
            if self.frames == 0 {
                self.delta = 0;
            }
        }
    }
}

#[derive(Default)]
struct PrepFade {
    last: Stereo,
    start: Stereo,
    remaining: u32,
    length: u32,
}

impl PrepFade {
    fn restart(&mut self, rate: u32) {
        self.start = self.last;
        self.length = rate.div_ceil(200);
        self.remaining = self.length;
    }

    fn render(&mut self, mut sample: Stereo) -> Stereo {
        if self.remaining > 0 {
            let weight = self.remaining as f32 / self.length as f32;
            sample = std::array::from_fn(|channel| {
                sample[channel] + (self.start[channel] - sample[channel]) * weight
            });
            self.remaining -= 1;
        }
        self.last = sample;
        sample
    }
}

#[derive(Default)]
struct Track {
    profile: crate::analysis::Profile,
    samples: Vec<Stereo>,
    // Source frames in units of 1/native BPM (milli-BPM). Each output
    // frame advances by effective milli-BPM, with no fractional truncation.
    cursor: u64,
    playing: bool,
    downbeat: usize,
    bpm_milli: u32,
    matched_bpm: Option<u32>,
    nudge: Nudge,
    filter_band: Option<usize>,
    nudge_band: Option<usize>,
    first_sample: bool,
    launch_cue: LaunchCue,
    click_previous: Option<u64>,
    click_left: u32,
    prep_fade: PrepFade,
}

impl Track {
    fn denominator(&self) -> u64 {
        u64::from(self.bpm_milli.max(1))
    }

    fn cue(&self) -> u64 {
        self.downbeat as u64 * self.denominator()
    }

    fn launch_position(&self, rate: u32) -> Option<u64> {
        let bar = match self.launch_cue {
            LaunchCue::GridStart => 0,
            LaunchCue::Bar(bar) => bar,
            LaunchCue::Incompatible => return None,
        };
        let position = bar
            .checked_mul(u64::from(rate) * 240_000)?
            .checked_add(self.cue())?;
        (position < self.end()).then_some(position)
    }

    fn click(&mut self, rate: u32) -> f32 {
        if !self.playing || self.bpm_milli == 0 {
            self.click_previous = None;
            self.click_left = 0;
            return 0.0;
        }
        let anchor = self.cue();
        let beat = u64::from(rate) * 60_000;
        let length = rate / 100;
        let previous = self.click_previous.replace(self.cursor);
        if self.cursor >= anchor {
            let elapsed = self.cursor - anchor;
            if previous.map_or(elapsed % beat < self.step(), |p| {
                p < anchor || (p - anchor) / beat < elapsed / beat
            }) {
                self.click_left = length;
            }
        }
        if self.click_left == 0 {
            return 0.0;
        }
        let age = length - self.click_left;
        let frequency = if (self.cursor.saturating_sub(anchor) / beat).is_multiple_of(4) {
            1600.0
        } else {
            1000.0
        };
        let phase = std::f32::consts::TAU * frequency * age as f32 / rate as f32;
        let sample = 0.16 * phase.sin() * self.click_left as f32 / length as f32;
        self.click_left -= 1;
        sample
    }

    fn end(&self) -> u64 {
        self.samples.len() as u64 * self.denominator()
    }

    fn bpm(&self) -> u32 {
        self.matched_bpm.unwrap_or(self.bpm_milli)
    }

    fn step(&self) -> u64 {
        u64::from(self.bpm().max(1).saturating_add_signed(self.nudge.delta))
    }

    fn update_filter(&mut self) {
        let denominator = self.denominator() as f64;
        let band = |bpm: u32| {
            let speed = f64::from(bpm) / denominator;
            (speed > 1.0).then(|| RepitchFilter::band(speed))
        };
        let bpm = self.bpm();
        self.filter_band = band(bpm);
        // Keep the speed-up cutoff available while a reversal fades it out.
        self.nudge_band = band(bpm + bpm / 20);
    }

    fn reset_rate(&mut self) {
        self.matched_bpm = None;
        self.nudge = Nudge::default();
        self.filter_band = None;
        self.nudge_band = None;
        self.first_sample = false;
    }

    fn next_boundary(&self, rate: u32, timing: LaunchTiming) -> Option<u64> {
        let cue = self.cue();
        let interval = u64::from(rate)
            * match timing {
                LaunchTiming::Beat => 60_000,
                LaunchTiming::Bar => 240_000,
            };
        let target = if self.cursor < cue {
            cue
        } else {
            cue + ((self.cursor - cue) / interval + 1) * interval
        };
        self.can_reach(target).then_some(target)
    }

    fn can_reach(&self, target: u64) -> bool {
        let distance = target.saturating_sub(self.cursor);
        let nudged_distance = u64::from(self.nudge.frames) * self.step();
        let crossing = if distance <= nudged_distance {
            self.cursor + distance.div_ceil(self.step()) * self.step()
        } else {
            let step = u64::from(self.bpm());
            self.cursor + nudged_distance + (distance - nudged_distance).div_ceil(step) * step
        };
        crossing < self.end()
    }

    fn next(&mut self, filter: &RepitchFilter, rate: u32) -> Stereo {
        if !self.playing {
            return self.prep_fade.render([0.0; 2]);
        }
        let denominator = self.denominator();
        let position = if std::mem::take(&mut self.first_sample) {
            self.launch_position(rate).expect("validated launch cue")
        } else {
            self.cursor
        };
        let frame = (position / denominator) as usize;
        let fraction = (position % denominator) as f32 / denominator as f32;
        let step = self.step();
        let sample_at = |band| {
            if let Some(band) = band {
                filter.sample(&self.samples, frame, fraction, band)
            } else if fraction == 0.0 {
                self.samples[frame]
            } else {
                let next = self.samples[(frame + 1).min(self.samples.len() - 1)];
                std::array::from_fn(|channel| {
                    let from = self.samples[frame][channel];
                    from + (next[channel] - from) * fraction
                })
            }
        };
        let sample = if self.nudge.mix == 0 || self.filter_band == self.nudge_band {
            sample_at(self.filter_band)
        } else if self.nudge.mix == self.nudge.fade_frames {
            sample_at(self.nudge_band)
        } else {
            let mix = self.nudge.mix as f32 / self.nudge.fade_frames as f32;
            let normal = sample_at(self.filter_band);
            let nudged = sample_at(self.nudge_band);
            std::array::from_fn(|channel| {
                normal[channel] + (nudged[channel] - normal[channel]) * mix
            })
        };
        self.cursor = (self.cursor + step).min(self.end());
        self.playing = self.cursor < self.end();
        if self.playing {
            self.nudge.advance();
        } else {
            self.reset_rate();
        }
        self.prep_fade.render(sample)
    }
}

#[derive(Clone, Copy)]
#[repr(u64)]
pub enum TransportNotice {
    NeedGridA = 1,
    NeedGridB,
    PlayA,
    PlayB,
    NoBarA,
    NoBarB,
    LoadA,
    LoadB,
    CueA,
    CueB,
    GridCancelled,
    NudgeCancelled,
    PlayCancelled,
    BadLaunchCue,
    PrepTransportBlocked,
    InvalidGrid,
    SyncBlocked,
    SyncA,
    SyncB,
    Paused,
    Resumed,
    Cancelled,
    NoBeat,
    PairMissing,
    PairBusy,
    PairGrid,
    PairShort,
    MatchTempo,
    StartFirst,
    Locked,
    BothPlaying,
    NoReply,
    FinishLocked,
    RaiseVolume,
    NothingToHold,
    NeedMoreAudio,
}

impl TransportNotice {
    pub fn message(code: u64) -> Option<&'static str> {
        Some(match code {
            1 => "Set A’s grid in Prep (F)",
            2 => "Set B’s grid in Prep (;)",
            3 => "Play reference A before arming",
            4 => "Play reference B before arming",
            5 => "A ends before its next bar",
            6 => "B ends before its next bar",
            7 => "Load deck A before arming",
            8 => "Load deck B before arming",
            9 => "Cue deck A before arming",
            10 => "Cue deck B before arming",
            11 => "Launch cancelled by grid edit",
            12 => "Nudge cancelled launch: track end",
            13 => "Launch cancelled by direct Play",
            14 => "Cue off grid. Open Prep, press C",
            15 => "Prep blocked by active mix/arm",
            16 => "Grid outside track or BPM range",
            17 => "Sync needs two grids and no pending launch",
            18 => "A matched to B · S resets at cue",
            19 => "B matched to A · K resets at cue",
            20 => "Paused · pending launch cleared",
            21 => "Playing",
            22 => "Launch cancelled",
            23 => "Reference ends before next beat",
            24 => "Tab · load the other WAV first",
            25 => "Cancel queue with D/L first",
            26 => "Set both grids in Prep (F and ;)",
            27 => "Too short · try an earlier cue",
            28 => "Match tempo first with Z or M",
            29 => "Start a deck with A or J first",
            30 => "Repeat locked · T release or Esc",
            31 => "Start both decks with 3 Blend",
            32 => "No reply · tap 1, 5 or 6 first",
            33 => "Finishing · B Hold to steer",
            34 => "Raise volume with W or I first",
            35 => "Nothing to hold · 3 starts a blend",
            36 => "Too close to end · try 8 Quick",
            _ => return None,
        })
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum LaunchTiming {
    Beat,
    Bar,
}

pub(crate) struct Transport {
    tracks: [Track; 2],
    launch: Option<(usize, u64)>,
    reference: Option<usize>,
    filter: RepitchFilter,
    metronome: Option<Deck>,
    pub(crate) notice: Option<TransportNotice>,
}

impl Transport {
    pub(crate) fn new() -> Self {
        Self {
            tracks: Default::default(),
            launch: None,
            reference: None,
            filter: RepitchFilter::new(),
            metronome: None,
            notice: None,
        }
    }

    pub(crate) fn positions(&self) -> [TrackPosition; 2] {
        self.positions_behind(0)
    }
    pub(crate) fn positions_behind(&self, behind: usize) -> [TrackPosition; 2] {
        let reference =
            self.reference
                .or_else(|| match self.tracks.each_ref().map(|track| track.playing) {
                    [true, false] if self.tracks[0].bpm_milli != 0 => Some(0),
                    [false, true] if self.tracks[1].bpm_milli != 0 => Some(1),
                    _ => None,
                });
        std::array::from_fn(|index| {
            let track = &self.tracks[index];
            let armed = self.launch.is_some_and(|(incoming, _)| incoming == index);
            let cursor = if track.playing {
                track.cursor.saturating_sub(behind as u64 * track.step())
            } else {
                track.cursor
            };
            TrackPosition {
                cursor: (cursor / track.denominator()) as usize,
                fractional_frame: ((cursor % track.denominator()) * 256 / track.denominator())
                    as u8,
                bpm_milli: if armed {
                    self.tracks[1 - index].bpm()
                } else {
                    track.bpm().saturating_add_signed(track.nudge.delta)
                },
                armed,
                playing: track.playing,
                synced: track.matched_bpm.is_some(),
                reference: reference == Some(index),
            }
        })
    }

    pub(crate) fn replace(&mut self, deck: Deck, audio: &mut crate::analysis::Analyzed) -> u8 {
        let fader = if self.tracks.iter().all(|track| track.samples.is_empty()) {
            100
        } else {
            0
        };
        let track = &mut self.tracks[deck as usize];
        std::mem::swap(&mut track.samples, &mut audio.samples);
        std::mem::swap(&mut track.profile, &mut audio.profile);
        track.cursor = 0;
        track.playing = false;
        track.downbeat = 0;
        track.bpm_milli = 0;
        track.launch_cue = LaunchCue::GridStart;
        track.click_previous = None;
        track.click_left = 0;
        track.prep_fade = PrepFade::default();
        track.reset_rate();
        if self.reference == Some(deck as usize) {
            self.reference = None;
        }
        fader
    }

    pub(crate) fn play(&mut self, deck: Deck) {
        let index = deck as usize;
        let track = &mut self.tracks[index];
        if !track.playing && !track.samples.is_empty() {
            if self.launch.take().is_some() {
                self.notice = Some(TransportNotice::PlayCancelled);
            }
            if track.cursor == track.end() {
                track.cursor = track.cue();
            }
            track.playing = true;
        }
    }

    pub(crate) fn toggle(&mut self, deck: Deck, rate: u32) {
        let index = deck as usize;
        let track = &mut self.tracks[index];
        if track.samples.is_empty() {
            return;
        }
        track.prep_fade.restart(rate);
        if track.playing {
            track.playing = false;
            track.nudge = Nudge::default();
            self.launch = None;
            self.reference = None;
            self.notice = Some(TransportNotice::Paused);
        } else {
            self.notice = Some(TransportNotice::Resumed);
            self.play(deck);
        }
    }

    pub(crate) fn toggle_selected(&mut self, selected: [bool; 2], rate: u32) {
        for (i, deck) in [Deck::A, Deck::B].into_iter().enumerate() {
            if selected[i] {
                self.toggle(deck, rate);
            }
        }
    }

    pub(crate) fn sync(&mut self, deck: Deck, rate: u32) {
        let index = deck as usize;
        let reference = &self.tracks[1 - index];
        if self.launch.is_some()
            || self
                .tracks
                .iter()
                .any(|t| t.bpm_milli == 0 || t.samples.is_empty())
        {
            self.notice = Some(TransportNotice::SyncBlocked);
            return;
        }
        let bpm = reference.bpm();
        let beat = i128::from(rate) * 60_000;
        let phase = i128::from(reference.cursor) - i128::from(reference.cue());
        let align = reference.playing && self.tracks[index].playing;
        let nudge = if align {
            reference.nudge
        } else {
            Nudge::default()
        };
        self.reference = reference.playing.then_some(1 - index);
        let track = &mut self.tracks[index];
        if track.playing {
            track.prep_fade.restart(rate);
        }
        if align {
            let current = i128::from(track.cursor) - i128::from(track.cue());
            let delta = (phase - current + beat / 2).rem_euclid(beat) - beat / 2;
            let mut target = i128::from(track.cursor) + delta;
            if target < 0 {
                target += beat;
            }
            if target >= i128::from(track.end()) {
                target -= beat;
            }
            if (0..i128::from(track.end())).contains(&target) {
                track.cursor = target as u64;
                track.click_previous = None;
            }
        }
        track.matched_bpm = Some(bpm);
        track.nudge = nudge;
        track.update_filter();
        self.notice = Some([TransportNotice::SyncA, TransportNotice::SyncB][index]);
    }

    pub(crate) fn cue(&mut self, deck: Deck) {
        let track = &mut self.tracks[deck as usize];
        track.cursor = track.cue();
        track.playing = false;
        track.prep_fade = PrepFade::default();
        track.reset_rate();
        self.launch = None;
        if self.reference == Some(deck as usize) {
            self.reference = None;
        }
    }

    pub(crate) fn grid(&mut self, deck: Deck, grid: PreparedGrid) {
        let track = &mut self.tracks[deck as usize];
        let PreparedGrid { bpm, anchor, cue } = grid;
        if anchor >= track.samples.len() || !(20_000..=400_000).contains(&bpm) {
            self.notice = Some(TransportNotice::InvalidGrid);
            return;
        }
        if (bpm, anchor, cue) == (track.bpm_milli, track.downbeat, track.launch_cue) {
            return;
        }
        track.cursor =
            ((u128::from(track.cursor) * u128::from(bpm)) / u128::from(track.denominator())) as u64;
        track.bpm_milli = bpm;
        track.downbeat = anchor;
        track.launch_cue = cue;
        track.click_previous = None;
        track.click_left = 0;
        track.update_filter();
        if self.launch.take().is_some() {
            self.notice = Some(TransportNotice::GridCancelled);
        }
    }

    pub(crate) fn prep_transport(&mut self, deck: Deck, seek: Option<usize>, rate: u32) {
        let index = deck as usize;
        if self.launch.is_some()
            || (self.tracks[1 - index].playing && (self.tracks[index].playing || seek.is_none()))
        {
            self.notice = Some(TransportNotice::PrepTransportBlocked);
            return;
        }
        let track = &mut self.tracks[index];
        if track.samples.is_empty() {
            return;
        }
        if track.playing || seek.is_none() {
            track.prep_fade.restart(rate);
        }
        if let Some(frame) = seek {
            track.cursor = frame.min(track.samples.len() - 1) as u64 * track.denominator();
            track.click_previous = None;
            track.click_left = 0;
        } else if track.playing {
            track.playing = false;
        } else {
            self.play(deck);
        }
    }

    pub(crate) fn metronome(&mut self, deck: Option<Deck>) {
        if let Some(deck) = deck {
            let track = &mut self.tracks[deck as usize];
            track.click_previous = None;
            track.click_left = 0;
        }
        self.metronome = deck;
    }

    pub(crate) fn launch_wait(&self) -> u64 {
        let Some((incoming, target)) = self.launch else {
            return 0;
        };
        let track = &self.tracks[1 - incoming];
        let distance = target.saturating_sub(track.cursor);
        let nudged = distance
            .div_ceil(track.step())
            .min(u64::from(track.nudge.frames));
        nudged
            + distance
                .saturating_sub(nudged * track.step())
                .div_ceil(u64::from(track.bpm()))
    }

    pub(crate) fn queue(&mut self, deck: Deck, rate: u32, timing: LaunchTiming) {
        if self
            .launch
            .is_some_and(|(incoming, _)| incoming == deck as usize)
        {
            self.launch = None;
            self.notice = Some(TransportNotice::Cancelled);
            return;
        }
        self.arm(deck, rate, timing);
    }

    pub(crate) fn arm(&mut self, deck: Deck, rate: u32, timing: LaunchTiming) {
        use TransportNotice::*;
        let index = deck as usize;
        let track = &self.tracks[index];
        let reference = &self.tracks[1 - index];
        let notice = if track.samples.is_empty() {
            [LoadA, LoadB][index]
        } else if track.playing {
            [CueA, CueB][index]
        } else if track.bpm_milli == 0 {
            [NeedGridA, NeedGridB][index]
        } else if track.launch_position(rate).is_none() {
            BadLaunchCue
        } else if reference.samples.is_empty() {
            [LoadA, LoadB][1 - index]
        } else if reference.bpm_milli == 0 {
            [NeedGridA, NeedGridB][1 - index]
        } else if !reference.playing {
            [PlayA, PlayB][1 - index]
        } else if let Some(target) = reference.next_boundary(rate, timing) {
            self.reference = Some(1 - index);
            self.launch = Some((index, target));
            self.notice = None;
            return;
        } else {
            if timing == LaunchTiming::Beat {
                NoBeat
            } else {
                [NoBarA, NoBarB][1 - index]
            }
        };
        self.notice = Some(notice);
    }

    pub(crate) fn nudge(&mut self, deck: Deck, earlier: bool, rate: u32) {
        let index = deck as usize;
        let track = &mut self.tracks[index];
        if track.playing && track.matched_bpm.is_some() {
            let delta = (track.bpm() / 20) as i32;
            track.nudge = Nudge {
                delta: if earlier { delta } else { -delta },
                frames: (rate / 10).max(1),
                mix: track.nudge.mix,
                fade_frames: rate.div_ceil(200),
            };
            if self
                .launch
                .is_some_and(|(incoming, target)| incoming != index && !track.can_reach(target))
            {
                self.launch = None;
                self.notice = Some(TransportNotice::NudgeCancelled);
            }
        }
    }

    pub(crate) fn launch_due(&mut self, rate: u32) {
        if let Some((incoming, target)) = self.launch
            && self.tracks[1 - incoming].cursor >= target
        {
            let reference = &self.tracks[1 - incoming];
            let overshoot = reference.cursor - target;
            let (bpm, nudge) = (reference.bpm(), reference.nudge);
            let track = &mut self.tracks[incoming];
            // Render the marked cue first and carry sub-frame bar phase so
            // subsequent beats land on the same output frames as the reference.
            let cue = track.launch_position(rate).expect("validated launch cue");
            track.cursor = (cue + overshoot).min(track.end() - 1);
            track.click_previous = cue.checked_sub(1);
            track.prep_fade = PrepFade::default();
            track.first_sample = true;
            track.playing = true;
            track.matched_bpm = Some(bpm);
            track.nudge = nudge;
            track.update_filter();
            self.launch = None;
        }
    }
    pub(crate) fn next(&mut self, rate: u32) -> ([Stereo; 2], f32) {
        self.launch_due(rate);
        let click = self
            .metronome
            .map_or(0.0, |deck| self.tracks[deck as usize].click(rate));
        let audio = std::array::from_fn(|index| self.tracks[index].next(&self.filter, rate));
        if self
            .reference
            .is_some_and(|index| !self.tracks[index].playing)
        {
            self.reference = None;
        }
        (audio, click)
    }
}

impl Transport {
    pub(crate) fn levels(&self) -> [f32; 2] {
        self.tracks.each_ref().map(|t| t.profile.level)
    }
    pub(crate) fn band_rms(&self, ahead: f64, duration: f64, band: usize) -> [f32; 2] {
        self.tracks.each_ref().map(|t| {
            let native = t.denominator() as f64;
            let speed = t.step() as f64 / native;
            t.profile.band_rms(
                t.cursor as f64 / native + ahead * speed,
                duration * speed,
                band,
            )
        })
    }

    pub(crate) fn changes(&self, ahead: usize, beat: f64) -> [[f32; 3]; 2] {
        self.tracks.each_ref().map(|t| {
            let speed = t.step() as f64 / t.denominator() as f64;
            t.profile.band_changes(
                t.cursor as f64 / t.denominator() as f64 + ahead as f64 * speed,
                beat * speed,
            )
        })
    }
    pub(crate) fn incoming_drop(&self, target_b: bool, ahead: usize, rate: u32) -> bool {
        let t = &self.tracks[usize::from(target_b)];
        let native = t.denominator() as f64;
        let frame = (t.cursor as f64 + ahead as f64 * t.step() as f64) / native;
        t.profile.drop_at(frame, rate as f64 * 60000. / native)
    }
    #[cfg(test)]
    pub(crate) fn start_pair(&mut self, rate: u32) -> Result<(u32, usize), TransportNotice> {
        use TransportNotice::*;
        if self.tracks.iter().any(|t| t.samples.is_empty()) {
            return Err(PairMissing);
        }
        if self.launch.is_some() || self.tracks.iter().any(|t| t.playing) {
            return Err(PairBusy);
        }
        if self
            .tracks
            .iter()
            .any(|t| !(20000..=400000).contains(&t.bpm_milli))
        {
            return Err(PairGrid);
        }
        let bpm = self.tracks[0].bpm_milli;
        let mut remaining = u64::MAX;
        let mut cues = [0; 2];
        for (t, cue) in self.tracks.iter().zip(&mut cues) {
            *cue = t.launch_position(rate).ok_or(BadLaunchCue)?;
            remaining = remaining.min(t.end() - *cue);
        }
        if remaining < u64::from(rate) * 60000 {
            return Err(PairShort);
        }
        for (i, (t, cue)) in self.tracks.iter_mut().zip(cues).enumerate() {
            t.reset_rate();
            t.prep_fade = PrepFade::default();
            t.cursor = cue;
            if i == 1 {
                t.matched_bpm = Some(bpm);
            }
            t.update_filter();
        }
        self.metronome = None;
        self.reference = Some(0);
        Ok((bpm, remaining.div_ceil(u64::from(bpm)) as usize))
    }
    pub(crate) fn dub_play(&mut self, run: bool) {
        for t in &mut self.tracks {
            t.playing = run;
        }
        self.reference = Some(0);
    }
}

impl Transport {
    pub(crate) fn playing(&self) -> [bool; 2] {
        self.tracks.each_ref().map(|t| t.playing)
    }

    pub(crate) fn clock(&self, index: usize, rate: u32) -> Option<(u32, usize)> {
        let t = &self.tracks[index];
        let bpm = t.bpm();
        if bpm == 0 {
            return None;
        }
        let bar = u64::from(rate) * 240_000;
        let phase = (t.cursor % bar + bar - t.cue() % bar) % bar;
        Some((bpm, phase.div_ceil(u64::from(bpm)) as usize))
    }

    pub(crate) fn nudge_shift(&self, i: usize) -> f64 {
        let t = &self.tracks[i];
        if t.nudge.delta == 0 {
            0.
        } else {
            f64::from(t.nudge.delta) / f64::from(t.bpm().max(1))
        }
    }

    pub(crate) fn remaining(&self, i: usize) -> usize {
        let t = &self.tracks[i];
        (t.end() - t.cursor).div_ceil(t.step()) as usize
    }

    pub(crate) fn mix_remaining(&self, reference: usize) -> usize {
        let left = self.remaining(reference);
        if self.tracks[1 - reference].playing {
            left.min(self.remaining(1 - reference))
        } else {
            left
        }
    }

    pub(crate) fn queued(&self) -> bool {
        self.launch.is_some()
    }

    pub(crate) fn cancel(&mut self) {
        self.launch = None;
        self.reference = None;
    }

    pub(crate) fn prepare_entry(
        &mut self,
        incoming: usize,
        rate: u32,
    ) -> Result<(), TransportNotice> {
        use TransportNotice::*;
        if self.queued() {
            return Err(PairBusy);
        }
        let t = &self.tracks[incoming];
        let r = &self.tracks[1 - incoming];
        if t.samples.is_empty() {
            return Err(PairMissing);
        }
        if !r.playing {
            return Err(StartFirst);
        }
        if t.bpm_milli == 0 || r.bpm_milli == 0 {
            return Err(PairGrid);
        }
        let beat = u64::from(rate) * 60_000;
        if t.playing {
            if t.bpm() != r.bpm() {
                return Err(MatchTempo);
            }
            if [r, t].iter().any(|d| d.end() - d.cursor < beat) {
                return Err(PairShort);
            }
        } else {
            let cue = t.launch_position(rate).ok_or(BadLaunchCue)?;
            let target = r
                .next_boundary(rate, LaunchTiming::Bar)
                .ok_or([NoBarA, NoBarB][1 - incoming])?;
            if t.end() - cue < beat || r.end() - target < beat {
                return Err(PairShort);
            }
            self.arm([Deck::A, Deck::B][incoming], rate, LaunchTiming::Bar);
        }
        Ok(())
    }
}
