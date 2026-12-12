use std::io::{self, Write};
use std::sync::{Arc, mpsc};

use crate::local::BeatGrid;

use crate::spectrum::{Palette, Spectrum, Viewport, base64, pixel_size, png};

pub struct LiveLane<'a> {
    pub wave: &'a Arc<Spectrum>,
    pub view: Viewport<'a>,
    pub y: u16,
    pub track_revision: u64,
    pub advancing: bool,
}

#[derive(Clone, Copy, PartialEq)]
struct StripKey {
    revision: u64,
    origin: i64,
    frames_per_pixel: f64,
    width: usize,
    height: usize,
    color: Palette,
    grid: Option<(u128, u128)>,
    cue: Option<usize>,
}

#[derive(Default)]
struct LaneState {
    strip: Option<(usize, StripKey)>,
    placement: Option<(usize, u16, u16, u16)>,
    staged: Option<(usize, StripKey)>,
    pending: Option<StripKey>,
    rendered: Option<(StripKey, Vec<u8>)>,
}

struct RasterJob {
    lane: usize,
    key: StripKey,
    wave: Arc<Spectrum>,
    frames: usize,
    grid: Option<BeatGrid>,
}

impl RasterJob {
    fn encode(&self) -> io::Result<Vec<u8>> {
        let key = self.key;
        let view = Viewport {
            frames: self.frames,
            frames_per_second: 0.0,
            cursor: 0.0,
            seconds: 0.0,
            playhead_fraction: 0.0,
            page: false,
            palette: key.color,
            grid: self.grid.as_ref(),
            cue: key.cue,
        };
        let mut pixels = self.wave.raster(&view, key.width, key.height, None, |x| {
            (key.origin + x as i64) as f64 * key.frames_per_pixel
        });
        filter_rows(&mut pixels, key.width);
        Ok(base64(&png(&pixels, key.width, key.height)?))
    }
}

pub struct LivePixels {
    lanes: [LaneState; 2],
    requests: mpsc::SyncSender<RasterJob>,
    ready: mpsc::Receiver<(usize, StripKey, io::Result<Vec<u8>>)>,
}

impl LivePixels {
    pub fn new() -> Self {
        let (requests, jobs) = mpsc::sync_channel::<RasterJob>(2);
        let (responses, ready) = mpsc::channel();
        std::thread::spawn(move || {
            while let Ok(job) = jobs.recv() {
                if responses.send((job.lane, job.key, job.encode())).is_err() {
                    break;
                }
            }
        });
        Self {
            lanes: Default::default(),
            requests,
            ready,
        }
    }

    pub fn show(
        &mut self,
        lanes: [Option<LiveLane<'_>>; 2],
        cols: u16,
        rows: u16,
    ) -> io::Result<()> {
        let (width, height) = pixel_size(cols, rows);
        // Keep the scaled source and the destination cell rectangle at the same aspect ratio.
        let scale = (1600.0 / width as f64).min(200.0 / height as f64).min(1.0);
        let width = (width as f64 * scale).round().max(1.0) as usize;
        let height = (height as f64 * scale).round().max(1.0) as usize;
        let extension = (width / 2).clamp(160, 768);
        while let Ok((index, key, result)) = self.ready.try_recv() {
            let state = &mut self.lanes[index];
            if state.pending == Some(key) {
                state.pending = None;
                state.rendered = result.ok().map(|pixels| (key, pixels));
            }
        }
        let mut commands = Vec::new();
        for (index, lane) in lanes.into_iter().enumerate() {
            let state = &mut self.lanes[index];
            let base_id = 900 + 2 * index;
            let Some(lane) = lane else {
                if let Some((id, _)) = state.strip.take() {
                    delete(&mut commands, id)?;
                    state.placement = None;
                }
                if let Some((id, _)) = state.staged.take() {
                    delete(&mut commands, id)?;
                }
                state.pending = None;
                state.rendered = None;
                continue;
            };
            let view = &lane.view;
            let frames_per_pixel = view.seconds * view.frames_per_second / width as f64;
            let playhead = usize::from(cols / 4) * width / usize::from(cols);
            let left = (view.cursor / frames_per_pixel).round() as i64 - playhead as i64;
            let strip_origin = left.div_euclid(extension as i64) * extension as i64;
            let crop = (left - strip_origin) as usize;
            let grid = view
                .grid
                .map(|grid| (grid.frame_at_beat(0), grid.frame_at_beat(1)));
            let key = StripKey {
                revision: lane.track_revision,
                origin: strip_origin,
                frames_per_pixel,
                width: width + extension,
                height,
                color: view.palette,
                grid,
                cue: view.cue,
            };
            let old = state.strip;
            let reusable = old.is_some_and(|(_, cached)| cached == key);
            let job = |key| RasterJob {
                lane: index,
                key,
                wave: Arc::clone(lane.wave),
                frames: view.frames,
                grid: view.grid.copied(),
            };
            let id = if let Some((id, _)) = old.filter(|_| reusable) {
                id
            } else if let Some((id, _)) = state.staged.take().filter(|(_, staged)| *staged == key) {
                state.strip = Some((id, key));
                id
            } else {
                let id = next_id(base_id, old);
                let encoded = job(key).encode()?;
                upload(&mut commands, id, &encoded)?;
                state.strip = Some((id, key));
                id
            };
            let placement = (crop, cols, rows, lane.y);
            if !reusable || state.placement != Some(placement) {
                // Both deck placements are committed inside one synchronized terminal update.
                write!(
                    commands,
                    "\x1b[{};1H\x1b_Ga=p,i={id},p=1,x={crop},w={width},h={height},c={cols},r={rows},z=-1,C=1,q=2;\x1b\\",
                    lane.y + 1
                )?;
                state.placement = Some(placement);
            }
            if !reusable && let Some((other, _)) = old {
                delete(&mut commands, other)?;
            }

            let next_key = StripKey {
                origin: key.origin + extension as i64,
                ..key
            };
            if lane.advancing && crop >= extension / 3 && state.staged.is_none() {
                if let Some((_, encoded)) = state
                    .rendered
                    .take()
                    .filter(|(rendered, _)| *rendered == next_key)
                {
                    let staged_id = next_id(base_id, state.strip);
                    upload(&mut commands, staged_id, &encoded)?;
                    state.staged = Some((staged_id, next_key));
                } else if state.pending != Some(next_key)
                    && self.requests.try_send(job(next_key)).is_ok()
                {
                    state.pending = Some(next_key);
                }
            }
        }
        if !commands.is_empty() {
            let mut out = io::stdout().lock();
            out.write_all(b"\x1b[?2026h\x1b7")?;
            out.write_all(&commands)?;
            out.write_all(b"\x1b8\x1b[?2026l")?;
            out.flush()?;
        }
        Ok(())
    }

    pub fn clear(&mut self) -> io::Result<()> {
        if self
            .lanes
            .iter()
            .all(|lane| lane.strip.is_none() && lane.staged.is_none())
        {
            return Ok(());
        }
        self.clear_to(io::stdout().lock())
    }

    fn clear_to(&mut self, mut out: impl Write) -> io::Result<()> {
        for lane in &mut self.lanes {
            if let Some((id, _)) = lane.strip.take() {
                delete(&mut out, id)?;
            }
            if let Some((id, _)) = lane.staged.take() {
                delete(&mut out, id)?;
            }
            lane.pending = None;
            lane.rendered = None;
            lane.placement = None;
        }
        out.flush()
    }
}

impl Drop for LivePixels {
    fn drop(&mut self) {
        let _ = self.clear();
    }
}

fn next_id(base: usize, active: Option<(usize, StripKey)>) -> usize {
    if active.is_some_and(|(id, _)| id == base) {
        base + 1
    } else {
        base
    }
}

// PNG's Up filter makes adjacent rows of the waveform and grid cheap to transmit.
fn filter_rows(rgb: &mut [u8], width: usize) {
    let stride = 3 * width + 1;
    for offset in (stride..rgb.len()).step_by(stride).rev() {
        let (before, remaining) = rgb.split_at_mut(offset);
        let previous = &before[offset - stride + 1..];
        let row = &mut remaining[..stride];
        row[0] = 2;
        for (byte, above) in row[1..].iter_mut().zip(previous) {
            *byte = byte.wrapping_sub(*above);
        }
    }
}

fn upload(out: &mut impl Write, id: usize, encoded: &[u8]) -> io::Result<()> {
    for (index, chunk) in encoded.chunks(4096).enumerate() {
        let more = u8::from((index + 1) * 4096 < encoded.len());
        if index == 0 {
            write!(out, "\x1b_Ga=t,f=100,t=d,i={id},m={more},q=2;")?;
        } else {
            write!(out, "\x1b_Gm={more},q=2;")?;
        }
        out.write_all(chunk)?;
        out.write_all(b"\x1b\\")?;
    }
    Ok(())
}

fn delete(out: &mut impl Write, id: usize) -> io::Result<()> {
    write!(out, "\x1b_Ga=d,d=I,i={id},q=2;\x1b\\")
}

#[derive(Default)]
pub struct VisualHistory {
    points: std::collections::VecDeque<crate::VisualPoint>,
}

impl VisualHistory {
    pub fn collect(&mut self, input: &mut rtrb::Consumer<crate::VisualPoint>) {
        while let Ok(point) = input.pop() {
            if self
                .points
                .back()
                .is_some_and(|last| last.playback >= point.playback)
            {
                continue;
            }
            if self.points.len() == 128 {
                self.points.pop_front();
            }
            self.points.push_back(point);
        }
    }

    pub fn cursors(
        &mut self,
        now: cpal::StreamInstant,
        rate: u32,
        fallback: [crate::local::TrackPosition; 2],
    ) -> [f64; 2] {
        while self.points.len() > 2 && self.points[1].playback <= now {
            self.points.pop_front();
        }
        let Some(first) = self.points.front() else {
            return fallback.map(|position| position.source_frame());
        };
        let Some(second) = self.points.get(1) else {
            return first.decks.map(|position| position.source_frame());
        };
        let spacing = second.playback.duration_since(first.playback).as_secs_f64();
        let phase =
            (now.saturating_duration_since(first.playback).as_secs_f64() / spacing).clamp(0.0, 2.0);
        std::array::from_fn(|index| {
            let from = first.decks[index];
            let to = second.decks[index];
            let advanced = to.source_frame() - from.source_frame();
            // Cue, load, launch and pause may jump. Only interpolate continuous playback.
            if from.playing
                && to.playing
                && advanced >= 0.0
                && advanced <= 3.0 * spacing * f64::from(rate)
            {
                from.source_frame() + phase * advanced
            } else if phase >= 1.0 {
                to.source_frame()
            } else {
                from.source_frame()
            }
        })
    }
}

#[test]
fn cleanup_reclaims_staged_and_visible_strips_once() {
    let mut live = LivePixels::new();
    let key = StripKey {
        revision: 1,
        origin: 0,
        frames_per_pixel: 10.,
        width: 400,
        height: 50,
        color: Palette::Spectrum,
        grid: None,
        cue: None,
    };
    for (index, lane) in live.lanes.iter_mut().enumerate() {
        lane.strip = Some((900 + 2 * index, key));
        lane.staged = Some((901 + 2 * index, key));
        lane.pending = Some(key);
    }
    let mut out = Vec::new();
    live.clear_to(&mut out).unwrap();
    live.clear_to(&mut out).unwrap();
    let out = String::from_utf8(out).unwrap();
    for id in 900..904 {
        assert_eq!(out.matches(&format!("a=d,d=I,i={id},")).count(), 1);
    }
    assert!(live.lanes.iter().all(|lane| lane.pending.is_none()));
}

#[derive(Default)]
pub(crate) struct Tape(Option<(u16, u16, u16, u32, usize)>);
impl Tape {
    pub fn show(
        &mut self,
        cols: u16,
        y: u16,
        rows: u16,
        revision: u32,
        shape: usize,
        peak: impl Fn(f64) -> f32,
    ) -> io::Result<()> {
        let key = (cols, y, rows, revision, shape);
        if self.0 == Some(key) {
            return Ok(());
        }
        let width = (cols as usize * 10).min(2048);
        let height = rows as usize * 18;
        let mut rgb = vec![0; (width * 3 + 1) * height];
        for x in 0..width {
            let n = peak((x as f64 + 0.5) / width as f64).sqrt();
            for j in 0..height {
                let d = ((j as f32 + 0.5) * 2. / height as f32 - 1.).abs();
                let color = if d < n * 0.94 {
                    [255, (127. + 94. * d) as u8, (25. + 112. * d) as u8]
                } else if x * 8 % width < 8 {
                    [106, 76, 45]
                } else if d < 1.5 / height as f32 {
                    [69, 50, 37]
                } else {
                    [13, 14, 23]
                };
                let offset = j * (width * 3 + 1) + 1 + x * 3;
                rgb[offset..offset + 3].copy_from_slice(&color);
            }
        }
        filter_rows(&mut rgb, width);
        let payload = base64(&png(&rgb, width, height)?);
        let mut bytes = Vec::new();
        bytes.extend_from_slice(b"\x1b[?2026h\x1b7");
        if self.0.is_some() {
            delete(&mut bytes, 906)?;
        }
        upload(&mut bytes, 906, &payload)?;
        write!(
            bytes,
            "\x1b[{};1H\x1b_Ga=p,i=906,p=1,c={cols},r={rows},z=-1,C=1,q=2;\x1b\\\x1b8\x1b[?2026l",
            y + 1
        )?;
        let mut out = io::stdout().lock();
        out.write_all(&bytes)?;
        out.flush()?;
        self.0 = Some(key);
        Ok(())
    }
    pub fn clear(&mut self) -> io::Result<()> {
        if self.0.take().is_some() {
            let mut out = io::stdout().lock();
            delete(&mut out, 906)?;
            out.flush()?;
        }
        Ok(())
    }
}
impl Drop for Tape {
    fn drop(&mut self) {
        let _ = self.clear();
    }
}
