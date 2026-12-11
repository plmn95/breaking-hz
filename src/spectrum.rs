use std::io::{self, Write};
use std::os::raw::{c_int, c_ulong};

use breaking_hz::local::{BeatGrid, Stereo};
use ratatui::style::{Color, Style};
use ratatui::text::{Line, Span};

type Rgb = [u8; 3];
const BG: Rgb = [8, 12, 21];
const BEAT: Rgb = [33, 45, 64];
const BAR: Rgb = [62, 83, 115];
const PLAYHEAD: Rgb = [243, 250, 255];
const CUE: Rgb = [255, 190, 90];

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Palette {
    Spectrum,
    DeckA,
    DeckB,
}

impl Palette {
    fn bands(self) -> [Rgb; 3] {
        match self {
            Self::Spectrum => [[158, 111, 252], [31, 227, 197], [255, 207, 123]],
            Self::DeckA => [[44, 131, 216], [42, 220, 227], [193, 252, 245]],
            Self::DeckB => [[187, 67, 144], [250, 115, 124], [255, 224, 162]],
        }
    }
}

#[derive(Clone, Copy, Default)]
struct Bin {
    upper: f32,
    lower: f32,
    bands: [f32; 3],
}

impl Bin {
    fn include(&mut self, other: Self) {
        self.upper = self.upper.max(other.upper);
        self.lower = self.lower.max(other.lower);
        for (band, other) in self.bands.iter_mut().zip(other.bands) {
            *band = band.max(other);
        }
    }

    fn ink(self, palette: Palette) -> Rgb {
        let [low, mid, high] = self.bands;
        let weights = [low, mid * 1.25, high * 1.45].map(|energy| energy * energy);
        let sum = weights.iter().sum::<f32>().max(f32::EPSILON);
        let bands = palette.bands();
        std::array::from_fn(|channel| {
            (bands
                .iter()
                .zip(weights)
                .map(|(color, weight)| f32::from(color[channel]) * weight)
                .sum::<f32>()
                / sum)
                .min(255.0) as u8
        })
    }

    fn heights(self) -> [f32; 2] {
        [self.upper, self.lower].map(|x| (x * 1.4).clamp(0.0, 1.0).sqrt())
    }
}

pub struct Spectrum {
    step: usize,
    bins: Vec<Bin>,
}

pub struct Viewport<'a> {
    pub frames: usize,
    pub frames_per_second: f64,
    pub cursor: f64,
    pub seconds: f64,
    pub playhead_fraction: f64,
    pub page: bool,
    pub palette: Palette,
    pub grid: Option<&'a BeatGrid>,
    pub cue: Option<usize>,
}

impl Viewport<'_> {
    fn origin(&self, width: usize) -> f64 {
        let span = self.span();
        if self.page {
            return (self.cursor / span).floor() * span;
        }
        let frames_per_column = span / width as f64;
        let centered = self.cursor - span * self.playhead_fraction;
        (centered / frames_per_column).round() * frames_per_column
    }

    fn playhead(&self, width: usize) -> Option<usize> {
        if self.page {
            self.column(self.cursor, width)
        } else {
            Some((self.playhead_fraction * width as f64) as usize)
        }
    }

    fn span(&self) -> f64 {
        self.seconds * self.frames_per_second
    }

    fn interval(&self, x: usize, width: usize) -> (usize, usize) {
        let frame = |column| {
            (self.origin(width) + self.span() * column as f64 / width as f64)
                .ceil()
                .clamp(0.0, self.frames as f64) as usize
        };
        (frame(x), frame(x + 1))
    }

    fn column(&self, frame: f64, width: usize) -> Option<usize> {
        let x = ((frame - self.origin(width)) / self.span() * width as f64).floor();
        (x >= 0.0 && x < width as f64).then_some(x as usize)
    }

    fn marker(&self, start: usize, end: usize) -> Rgb {
        if let Some(grid) = self.grid
            && start < end
        {
            let beat = grid.beat_at_or_after(start);
            if grid.frame_at_beat(beat.div_ceil(4) * 4) < end as u128 {
                return BAR;
            }
            if grid.frame_at_beat(beat) < end as u128 {
                return BEAT;
            }
        }
        BG
    }
}

impl Spectrum {
    pub fn new(samples: &[Stereo], rate: u32) -> Self {
        let step = (rate as usize).div_ceil(2000);
        let alpha = |hz: f32| 1.0 - (-std::f32::consts::TAU * hz / rate as f32).exp();
        let mut bass = [0.0; 2];
        let mut mid = [0.0; 2];
        let bass_alpha = alpha(160.0);
        let mid_alpha = alpha(2200.0);
        let bins = samples
            .chunks(step)
            .map(|segment| {
                let mut bin = Bin::default();
                for frame in segment {
                    for (channel, &value) in frame.iter().enumerate() {
                        bass[channel] += bass_alpha * (value - bass[channel]);
                        mid[channel] += mid_alpha * (value - mid[channel]);
                        bin.upper = bin.upper.max(value);
                        bin.lower = bin.lower.max(-value);
                        for (maximum, sample) in bin.bands.iter_mut().zip([
                            bass[channel],
                            mid[channel] - bass[channel],
                            value - mid[channel],
                        ]) {
                            *maximum = maximum.max(sample.abs());
                        }
                    }
                }
                bin
            })
            .collect();
        Self { step, bins }
    }

    fn sample(&self, start: usize, end: usize) -> Bin {
        if start >= end {
            return Bin::default();
        }
        let first = ((start + self.step / 2) / self.step).min(self.bins.len());
        let last = ((end + self.step / 2) / self.step).min(self.bins.len());
        if first >= last {
            return self
                .bins
                .get(start / self.step)
                .copied()
                .unwrap_or_default();
        }
        let mut result = Bin::default();
        for &bin in &self.bins[first..last] {
            result.include(bin);
        }
        result
    }

    pub fn text(&self, viewport: &Viewport, width: usize, rows: usize) -> Vec<Line<'static>> {
        let mut lines = vec![Line::default(); rows];
        let height = rows * 2;
        let center = height as f32 / 2.0;
        let playhead = viewport.playhead(width);
        let cue = viewport
            .cue
            .and_then(|cue| viewport.column(cue as f64, width));
        for x in 0..width {
            let (start, end) = viewport.interval(x, width);
            let bin = self.sample(start, end);
            let [upper, lower] = bin.heights();
            let ink = bin.ink(viewport.palette);
            let faint = viewport.marker(start, end);
            let shade = |y: usize| {
                let position = (y as f32 + 0.5 - center) / center;
                let wave = if position < 0.0 {
                    -position <= upper
                } else {
                    position <= lower
                };
                if Some(x) == playhead {
                    return blend(
                        if wave { ink } else { faint },
                        PLAYHEAD,
                        if wave { 0.78 } else { 0.54 },
                    );
                }
                if Some(x) == cue {
                    return blend(if wave { ink } else { faint }, CUE, 0.75);
                }
                if wave && faint != BG {
                    return blend(ink, faint, 0.35);
                }
                if wave { ink } else { faint }
            };
            for (row, line) in lines.iter_mut().enumerate() {
                line.spans.push(Span::styled(
                    "▀",
                    Style::new()
                        .fg(color(shade(2 * row)))
                        .bg(color(shade(2 * row + 1))),
                ));
            }
        }
        lines
    }

    fn pixels(&self, view: &Viewport, width: usize, height: usize) -> Vec<u8> {
        let origin = view.origin(width);
        let step = view.span() / width as f64;
        self.raster(view, width, height, view.playhead(width), |x| {
            origin + x as f64 * step
        })
    }

    pub(super) fn raster(
        &self,
        view: &Viewport,
        width: usize,
        height: usize,
        cursor: Option<usize>,
        frame_at: impl Fn(usize) -> f64,
    ) -> Vec<u8> {
        let mut data = vec![0; (width * 3 + 1) * height];
        let center = height as f32 / 2.0;
        let boundary = |x| frame_at(x).ceil().clamp(0.0, view.frames as f64) as usize;
        for x in 0..width {
            let (start, end) = (boundary(x), boundary(x + 1));
            let bin = self.sample(start, end);
            let [upper, lower] = bin.heights();
            let top = center - upper * (center - 3.0);
            let bottom = center + lower * (center - 3.0);
            let grid = view.marker(start, end);
            let ink = bin.ink(view.palette);
            let fill = blend(ink, BG, 0.19);
            let outline = blend(ink, PLAYHEAD, 0.28);
            let upper = upper * (center - 3.0);
            let lower = lower * (center - 3.0);
            for y in 0..height {
                let py = y as f32 + 0.5;
                let coverage = (py + 0.5 - top).min(bottom - py + 0.5).clamp(0.0, 1.0);
                let distance = (py - center).abs();
                let extent = if py < center { upper } else { lower };
                let edge = (distance - extent + 1.35).clamp(0.0, 1.0);
                let base = if grid != BG {
                    grid
                } else if y == height / 2 {
                    BEAT
                } else {
                    BG
                };
                let mut color = blend(base, blend(fill, outline, edge), coverage);
                if grid == BAR {
                    color = blend(color, [197, 224, 255], 0.39);
                }
                if grid != BG && (y < 3 || y + 3 >= height) {
                    color = blend(grid, PLAYHEAD, if grid == BAR { 0.56 } else { 0.22 });
                }
                if start < end && view.cue.is_some_and(|cue| (start..end).contains(&cue)) {
                    color = CUE;
                }
                if Some(x) == cursor {
                    color = PLAYHEAD;
                }
                let index = y * (width * 3 + 1) + 1 + x * 3;
                data[index..index + 3].copy_from_slice(&color);
            }
        }
        data
    }
}

fn color(rgb: Rgb) -> Color {
    Color::Rgb(rgb[0], rgb[1], rgb[2])
}

fn blend(a: Rgb, b: Rgb, amount: f32) -> Rgb {
    std::array::from_fn(|i| (f32::from(a[i]) + (f32::from(b[i]) - f32::from(a[i])) * amount) as u8)
}

#[link(name = "z")]
unsafe extern "C" {
    fn compressBound(source_len: c_ulong) -> c_ulong;
    fn compress2(
        dest: *mut u8,
        dest_len: *mut c_ulong,
        source: *const u8,
        source_len: c_ulong,
        level: c_int,
    ) -> c_int;
    fn crc32(crc: c_ulong, buf: *const u8, len: u32) -> c_ulong;
}

fn chunk(png: &mut Vec<u8>, name: &[u8; 4], bytes: &[u8]) {
    png.extend((bytes.len() as u32).to_be_bytes());
    let start = png.len();
    png.extend(name);
    png.extend(bytes);
    let slice = &png[start..];
    let crc = unsafe { crc32(0, slice.as_ptr(), slice.len() as u32) as u32 };
    png.extend(crc.to_be_bytes());
}

pub(super) fn png(rgb: &[u8], width: usize, height: usize) -> io::Result<Vec<u8>> {
    let source_len = rgb.len() as c_ulong;
    let mut length = unsafe { compressBound(source_len) };
    let mut data = vec![0; length as usize];
    if unsafe { compress2(data.as_mut_ptr(), &mut length, rgb.as_ptr(), source_len, 1) } != 0 {
        return Err(io::Error::other("could not compress the waveform spectrum"));
    }
    let mut png = b"\x89PNG\r\n\x1a\n".to_vec();
    let mut header = Vec::new();
    header.extend((width as u32).to_be_bytes());
    header.extend((height as u32).to_be_bytes());
    header.extend([8, 2, 0, 0, 0]);
    chunk(&mut png, b"IHDR", &header);
    chunk(&mut png, b"IDAT", &data[..length as usize]);
    chunk(&mut png, b"IEND", &[]);
    Ok(png)
}

pub(super) fn base64(bytes: &[u8]) -> Vec<u8> {
    const ALPHABET: &[u8] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut result = Vec::with_capacity(bytes.len().div_ceil(3) * 4);
    for group in bytes.chunks(3) {
        let a = usize::from(group[0]);
        let b = usize::from(group.get(1).copied().unwrap_or(0));
        let c = usize::from(group.get(2).copied().unwrap_or(0));
        result.extend([
            ALPHABET[a >> 2],
            ALPHABET[((a & 3) << 4) | (b >> 4)],
            if group.len() > 1 {
                ALPHABET[((b & 15) << 2) | (c >> 6)]
            } else {
                b'='
            },
            if group.len() > 2 {
                ALPHABET[c & 63]
            } else {
                b'='
            },
        ]);
    }
    result
}

pub(super) fn pixel_size(cols: u16, rows: u16) -> (usize, usize) {
    let metrics = crossterm::terminal::window_size().ok();
    let cell = metrics
        .and_then(|v| {
            (v.width > 0 && v.height > 0 && v.columns > 0 && v.rows > 0)
                .then(|| ((v.width / v.columns).max(4), (v.height / v.rows).max(8)))
        })
        .unwrap_or((10, 20));
    (
        usize::from(cols) * usize::from(cell.0),
        usize::from(rows) * usize::from(cell.1),
    )
}

#[derive(PartialEq)]
struct PixelFrame {
    deck: u8,
    origin: f64,
    playhead: Option<usize>,
    width: usize,
    height: usize,
    cols: u16,
    rows: u16,
    span: f64,
    cue: Option<usize>,
    grid: Option<(u128, u128)>,
    palette: Palette,
}

#[derive(Default)]
pub struct PrepPixels {
    active: bool,
    serial: usize,
    previous: Option<PixelFrame>,
}

impl PrepPixels {
    pub fn show(
        &mut self,
        wave: &Spectrum,
        view: &Viewport,
        deck: u8,
        cols: u16,
        rows: u16,
        y: u16,
    ) -> io::Result<()> {
        let (width, height) = pixel_size(cols, rows);
        let (width, height) = (width.min(1440), height.min(250));
        let signature = PixelFrame {
            deck,
            origin: view.origin(width),
            playhead: view.playhead(width),
            width,
            height,
            cols,
            rows,
            span: view.span(),
            cue: view.cue,
            grid: view
                .grid
                .map(|grid| (grid.frame_at_beat(0), grid.frame_at_beat(1))),
            palette: view.palette,
        };
        if self.previous.as_ref() == Some(&signature) {
            return Ok(());
        }
        let image = png(&wave.pixels(view, width, height), width, height)?;
        let encoded = base64(&image);
        let mut out = io::stdout().lock();
        let id = 814 + self.serial;
        write!(out, "\x1b[?2026h\x1b7\x1b[{};1H", y + 1)?;
        let chunks = encoded.chunks(4096);
        let last = chunks.len() - 1;
        for (i, chunk) in chunks.enumerate() {
            let more = u8::from(i != last);
            if i == 0 {
                write!(
                    out,
                    "\x1b_Ga=T,f=100,t=d,i={id},p=1,c={cols},r={rows},C=1,q=2,m={more};"
                )?;
            } else {
                write!(out, "\x1b_Gm={more},q=2;")?;
            }
            out.write_all(chunk)?;
            out.write_all(b"\x1b\\")?;
        }
        if self.active {
            let previous = 814 + (self.serial ^ 1);
            write!(out, "\x1b_Ga=d,d=I,i={previous},q=2;\x1b\\")?;
        }
        out.write_all(b"\x1b8\x1b[?2026l")?;
        out.flush()?;
        self.active = true;
        self.serial ^= 1;
        self.previous = Some(signature);
        Ok(())
    }

    pub fn clear(&mut self) -> io::Result<()> {
        if self.active {
            let mut out = io::stdout().lock();
            write!(
                out,
                "\x1b_Ga=d,d=I,i=814,q=2;\x1b\\\x1b_Ga=d,d=I,i=815,q=2;\x1b\\"
            )?;
            out.flush()?;
        }
        self.active = false;
        self.previous = None;
        Ok(())
    }
}

impl Drop for PrepPixels {
    fn drop(&mut self) {
        let _ = self.clear();
    }
}

#[test]
fn bars_and_beats_scroll_under_the_fixed_cell_and_pixel_playheads() {
    let wave = Spectrum::new(&vec![[0.; 2]; 64000], 8000);
    let grid = BeatGrid::new(8000, 120000, 0);
    let mut view = Viewport {
        frames: 64000,
        frames_per_second: 8000.,
        cursor: 8000.,
        seconds: 4.,
        playhead_fraction: 0.25,
        page: false,
        palette: Palette::Spectrum,
        grid: Some(&grid),
        cue: None,
    };
    for bar in [40, 30] {
        let cells = wave.text(&view, 80, 4);
        assert_eq!(cells[0].spans[bar].style.fg, Some(color(BAR)));
        assert_eq!(cells[0].spans[bar + 10].style.fg, Some(color(BEAT)));
        assert_eq!(view.playhead(80), Some(20));
        let pixels = wave.pixels(&view, 80, 16);
        assert_eq!(&pixels[61..64], &PLAYHEAD);
        assert_ne!(&pixels[1 + bar * 3..4 + bar * 3], &BG);
        view.cursor += 4000.;
    }
}
