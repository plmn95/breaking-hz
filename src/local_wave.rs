use breaking_hz::local::{BeatGrid, Stereo};
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};

const OVERVIEW_BINS: usize = 256;
const LEVELS: [&str; 9] = [" ", "▁", "▂", "▃", "▄", "▅", "▆", "▇", "█"];

pub struct LocalWave {
    peaks: Vec<f32>,
    frames_per_peak: usize,
    overview: Vec<f32>,
}

impl LocalWave {
    pub fn new(samples: &[Stereo], rate: u32) -> Self {
        // About 5 ms per peak, independent of track duration and terminal size.
        let frames_per_peak = (rate as usize).div_ceil(200);
        let peaks: Vec<_> = samples
            .chunks(frames_per_peak)
            .map(|window| {
                window
                    .iter()
                    .map(|[left, right]| left.abs().max(right.abs()))
                    .fold(0.0, f32::max)
            })
            .collect();
        let bins = peaks.len().min(OVERVIEW_BINS);
        let overview = (0..bins)
            .map(|bin| {
                let start = bin * peaks.len() / bins;
                let end = (bin + 1) * peaks.len() / bins;
                mean(&peaks[start..end])
            })
            .collect();
        Self {
            peaks,
            frames_per_peak,
            overview,
        }
    }

    pub fn overview(
        &self,
        width: u16,
        length: usize,
        cursor: usize,
        color: Color,
    ) -> Line<'static> {
        let width = usize::from(width);
        let playhead = (cursor.min(length - 1) * width / length).min(width - 1);
        Line::from_iter((0..width).map(|column| {
            let start = column * self.overview.len() / width;
            let end = ((column + 1) * self.overview.len() / width).max(start + 1);
            let mut style = Style::default().fg(color);
            if column == playhead {
                style = style.add_modifier(Modifier::REVERSED | Modifier::BOLD);
            }
            Span::styled(level(mean(&self.overview[start..end])), style)
        }))
    }

    pub fn detail(
        &self,
        width: u16,
        rate: u32,
        length: usize,
        cursor: usize,
        grid: Option<&BeatGrid>,
        color: Color,
    ) -> [Line<'static>; 2] {
        let width = i64::from(width);
        let playhead = width / 4;
        let window = i64::from(rate) * 4;
        let boundary =
            |column: i64| cursor as i64 + ((column - playhead) * window).div_euclid(width);
        let mut wave = Line::default();
        let mut markers = Line::default();
        for column in 0..width {
            let start = boundary(column).clamp(0, length as i64) as usize;
            let end = boundary(column + 1).clamp(0, length as i64) as usize;
            let style = Style::default().fg(color);
            let peak = if start < end {
                self.peaks[start / self.frames_per_peak..end.div_ceil(self.frames_per_peak)]
                    .iter()
                    .copied()
                    .fold(0.0, f32::max)
            } else {
                0.0
            };
            let marker = grid.map_or(" ", |grid| {
                let beat = grid.beat_at_or_after(start);
                if grid.frame_at_beat(beat.div_ceil(4) * 4) < end as u128 {
                    "┃"
                } else if grid.frame_at_beat(beat) < end as u128 {
                    "│"
                } else {
                    " "
                }
            });
            let style = if column == playhead {
                style.add_modifier(Modifier::REVERSED | Modifier::BOLD)
            } else {
                style
            };
            wave.spans.push(Span::styled(level(peak), style));
            markers.spans.push(Span::styled(marker, style));
        }
        [wave, markers]
    }
}

fn mean(values: &[f32]) -> f32 {
    values.iter().sum::<f32>() / values.len() as f32
}

fn level(amplitude: f32) -> &'static str {
    LEVELS[(amplitude.clamp(0.0, 1.0) * 8.0).ceil() as usize]
}
