use breaking_hz::local::{BeatGrid, Stereo};
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};

const LEVELS: [&str; 9] = [" ", "▁", "▂", "▃", "▄", "▅", "▆", "▇", "█"];

pub struct LocalWave {
    peaks: Vec<f32>,
    frames_per_peak: usize,
    cumulative_level: Vec<f64>,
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
        let mut cumulative_level = Vec::with_capacity(peaks.len() + 1);
        cumulative_level.push(0.0);
        let mut total = 0.0;
        for (window, &peak) in samples.chunks(frames_per_peak).zip(&peaks) {
            total += f64::from(peak) * window.len() as f64;
            cumulative_level.push(total);
        }
        Self {
            peaks,
            frames_per_peak,
            cumulative_level,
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
            let start = (column * length).div_ceil(width);
            let end = ((column + 1) * length).div_ceil(width);
            let average = if start < end {
                ((self.level_through(end) - self.level_through(start)) / (end - start) as f64)
                    as f32
            } else {
                0.0
            };
            let mut style = Style::default().fg(color);
            if column == playhead {
                style = style.add_modifier(Modifier::REVERSED | Modifier::BOLD);
            }
            Span::styled(level(average), style)
        }))
    }

    fn level_through(&self, frame: usize) -> f64 {
        let bin = frame / self.frames_per_peak;
        let offset = frame % self.frames_per_peak;
        self.cumulative_level[bin]
            + f64::from(self.peaks.get(bin).copied().unwrap_or_default()) * offset as f64
    }

    pub fn detail(
        &self,
        width: u16,
        source_frames_per_second: f64,
        length: usize,
        cursor: f64,
        grid: Option<&BeatGrid>,
        color: Color,
    ) -> [Line<'static>; 2] {
        let width = i64::from(width);
        let playhead = width / 4;
        let window = source_frames_per_second * 4.0;
        let boundary = |column: i64| {
            (cursor + (column - playhead) as f64 * window / width as f64)
                .floor()
                .clamp(0.0, length as f64) as usize
        };
        let mut wave = Line::default();
        let mut markers = Line::default();
        for column in 0..width {
            let start = boundary(column);
            let end = boundary(column + 1);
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

fn level(amplitude: f32) -> &'static str {
    LEVELS[(amplitude.clamp(0.0, 1.0) * 8.0).ceil() as usize]
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn overview_places_a_partial_peak_at_the_actual_final_frame() {
        let mut samples = [[0.0; 2]; 41];
        samples[40] = [1.0; 2];
        let wave = LocalWave::new(&samples, 8_000);
        let row = wave.overview(64, samples.len(), 40, Color::Cyan);
        assert!(row.spans[..62].iter().all(|span| span.content == " "));
        assert_eq!(row.spans[62].content, "█");
        assert!(
            row.spans[62]
                .style
                .add_modifier
                .contains(Modifier::REVERSED)
        );
        assert_eq!(row.spans[63].content, " ");
    }
}
