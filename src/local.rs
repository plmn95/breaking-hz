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
    pub playing: bool,
    pub armed: bool,
}

impl TrackPosition {
    pub fn encode(self) -> u64 {
        (self.cursor as u64) << 2 | u64::from(self.playing) | (u64::from(self.armed) << 1)
    }

    pub fn decode(word: u64) -> Self {
        Self {
            cursor: (word >> 2) as usize,
            playing: word & 1 != 0,
            armed: word & 2 != 0,
        }
    }
}

/// A manual grid starting at the first downbeat, in output-device frames.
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

#[derive(Default)]
struct Track {
    samples: Vec<Stereo>,
    position: TrackPosition,
    downbeat: usize,
    bpm_milli: u32,
}

impl Track {
    fn next_bar(&self, rate: u32) -> Option<usize> {
        if !self.position.playing || self.bpm_milli == 0 {
            return None;
        }
        let grid = BeatGrid::new(rate, self.bpm_milli, self.downbeat);
        let beat = grid.beat_at_or_after(self.position.cursor + 1);
        let target = grid.frame_at_beat(beat.div_ceil(4) * 4);
        (target < self.samples.len() as u128).then_some(target as usize)
    }

    fn next(&mut self) -> Stereo {
        if !self.position.playing {
            return [0.0; 2];
        }
        let sample = self.samples[self.position.cursor];
        self.position.cursor += 1;
        self.position.playing = self.position.cursor < self.samples.len();
        sample
    }
}

#[derive(Default)]
pub(crate) struct Transport {
    tracks: [Track; 2],
    launch: Option<(usize, usize)>,
}

impl Transport {
    pub(crate) fn positions(&self) -> [TrackPosition; 2] {
        std::array::from_fn(|index| {
            let mut position = self.tracks[index].position;
            position.armed = self.launch.is_some_and(|(incoming, _)| incoming == index);
            position
        })
    }

    pub(crate) fn replace(&mut self, deck: Deck, samples: &mut Vec<Stereo>) -> u8 {
        let fader = if self.tracks.iter().all(|track| track.samples.is_empty()) {
            100
        } else {
            0
        };
        let track = &mut self.tracks[deck as usize];
        std::mem::swap(&mut track.samples, samples);
        track.position = TrackPosition::default();
        track.downbeat = 0;
        track.bpm_milli = 0;
        self.launch = None;
        fader
    }

    pub(crate) fn play(&mut self, deck: Deck) {
        let track = &mut self.tracks[deck as usize];
        if !track.position.playing && !track.samples.is_empty() {
            self.launch = None;
            if track.position.cursor == track.samples.len() {
                track.position.cursor = track.downbeat;
            }
            track.position.playing = true;
        }
    }

    pub(crate) fn cue(&mut self, deck: Deck) {
        let track = &mut self.tracks[deck as usize];
        track.position.cursor = track.downbeat;
        track.position.playing = false;
        self.launch = None;
    }

    pub(crate) fn grid(&mut self, deck: Deck, bpm_milli: u32, downbeat: usize) {
        let track = &mut self.tracks[deck as usize];
        if downbeat < track.samples.len() && (20_000..=400_000).contains(&bpm_milli) {
            track.bpm_milli = bpm_milli;
            track.downbeat = downbeat;
            self.launch = None;
        }
    }

    pub(crate) fn arm(&mut self, deck: Deck, rate: u32) {
        let index = deck as usize;
        let track = &self.tracks[index];
        if !track.samples.is_empty() && !track.position.playing {
            self.launch = self.tracks[1 - index]
                .next_bar(rate)
                .map(|target| (index, target));
        }
    }

    pub(crate) fn next(&mut self) -> [Stereo; 2] {
        if let Some((incoming, target)) = self.launch
            && self.tracks[1 - incoming].position.cursor == target
        {
            let track = &mut self.tracks[incoming];
            track.position.cursor = track.downbeat;
            track.position.playing = true;
            self.launch = None;
        }
        [self.tracks[0].next(), self.tracks[1].next()]
    }
}
