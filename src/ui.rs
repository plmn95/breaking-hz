use std::error::Error;
use std::ops::Range;
use std::sync::atomic::Ordering::Relaxed;
use std::time::Duration;

use breaking_hz::engine::{BEATS, BPM, Command, Grid, Snapshot};
use crossterm::event::{self, Event, KeyCode, KeyEventKind, KeyModifiers};
use ratatui::layout::{Constraint, Layout, Rect};
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, Paragraph};
use ratatui::{DefaultTerminal, Frame};
use rtrb::Producer;

use crate::AudioState;

const WAVE_COLUMNS: usize = 256;

pub struct Waveform([f32; WAVE_COLUMNS]);

impl Waveform {
    pub fn new(samples: &[f32]) -> Self {
        Self(std::array::from_fn(|column| {
            let start = column * samples.len() / WAVE_COLUMNS;
            let end = (column + 1) * samples.len() / WAVE_COLUMNS;
            samples[start..end]
                .iter()
                .map(|sample| sample.abs())
                .fold(0.0, f32::max)
        }))
    }

    fn line(&self, width: u16, grid: Grid, deck: Deck) -> Line<'static> {
        let width = width as usize;
        let glyphs = ["▁", "▂", "▃", "▄", "▅", "▆", "▇", "█"];
        let to_column = |frame: usize| frame * width / grid.bar();
        let playhead = deck.phase.map(to_column);
        let highlighted = deck
            .loop_region
            .map(|region| to_column(region.start)..=to_column(region.end - 1));
        let spans = (0..width).map(|column| {
            let start = column * WAVE_COLUMNS / width;
            let end = ((column + 1) * WAVE_COLUMNS / width).max(start + 1);
            let peak = self.0[start..end].iter().copied().fold(0.0, f32::max);
            let glyph = glyphs[(peak.clamp(0.0, 1.0) * 7.0).ceil() as usize];
            let mut style = Style::default().fg(deck.color);
            if highlighted
                .as_ref()
                .is_some_and(|region| region.contains(&column))
            {
                style = style.bg(Color::DarkGray).fg(Color::Yellow);
            }
            if playhead == Some(column) || (deck.queued && column == 0) {
                style = style.add_modifier(Modifier::REVERSED | Modifier::BOLD);
            }
            Span::styled(glyph, style)
        });
        Line::from_iter(spans)
    }
}

struct Deck {
    color: Color,
    phase: Option<usize>,
    loop_region: Option<Range<usize>>,
    queued: bool,
}

pub fn run(
    terminal: &mut DefaultTerminal,
    grid: Grid,
    waves: &[Waveform; 2],
    audio: &AudioState,
    mut commands: Producer<Command>,
) -> Result<(), Box<dyn Error>> {
    let mut queue_full = false;
    loop {
        if audio.failed.load(Relaxed) {
            return Err("Audio output stopped. Check the default device and restart.".into());
        }

        let snapshot = Snapshot::decode(audio.snapshot.load(Relaxed));
        terminal.draw(|frame| draw(frame, grid, waves, snapshot, queue_full))?;

        if event::poll(Duration::from_millis(20))?
            && let Event::Key(key) = event::read()?
            && key.kind == KeyEventKind::Press
        {
            let command = match key.code {
                KeyCode::Char('q') | KeyCode::Esc => return Ok(()),
                KeyCode::Char('c') if key.modifiers.contains(KeyModifiers::CONTROL) => {
                    return Ok(());
                }
                KeyCode::Char('r') => Command::Capture {
                    displayed_frame: snapshot.played_frame(),
                },
                KeyCode::Char('h') => Command::Halve,
                KeyCode::Char('b') => Command::Queue,
                _ => continue,
            };
            queue_full = commands.push(command).is_err();
        }
    }
}

fn draw(frame: &mut Frame, grid: Grid, waves: &[Waveform; 2], state: Snapshot, queue_full: bool) {
    let area = frame.area();
    if area.height < 12 || area.width < 36 {
        frame.render_widget(Paragraph::new("Resize to 36 × 12. Q quits."), area);
        return;
    }

    let [header, a, b, controls] = Layout::vertical([
        Constraint::Length(2),
        Constraint::Length(4),
        Constraint::Length(4),
        Constraint::Min(2),
    ])
    .areas(area);

    let played = state.played_frame();
    let bar = played / grid.bar() as u64;
    let phase = (played % grid.bar() as u64) as usize;
    let beat = grid.beat(phase);
    frame.render_widget(
        Paragraph::new(format!(
            "Breaking Hz  ·  {BPM} BPM  ·  Bar {}  Beat {}",
            bar + 1,
            beat + 1
        )),
        header,
    );

    let a_status = if state.bass {
        "stopped".into()
    } else if let Some(capture) = state.capture {
        format!(
            "beat {} captured · 1/{} beat roll",
            capture + 1,
            state.division
        )
    } else {
        "playing".into()
    };
    let b_status = if state.bass {
        "playing".into()
    } else if state.queued {
        let next_bar = bar + 2;
        format!("queued · bar {next_bar}")
    } else {
        "ready".into()
    };

    let roll = state
        .capture
        .filter(|_| !state.bass)
        .map(|capture| grid.roll_slice(phase, capture, state.division));
    let deck_a = Deck {
        color: Color::Cyan,
        phase: (!state.bass).then(|| roll.as_ref().map_or(phase, |slice| slice.source_frame())),
        loop_region: roll.map(|slice| slice.source),
        queued: false,
    };
    let deck_b = Deck {
        color: Color::Magenta,
        phase: state.bass.then_some(phase),
        loop_region: None,
        queued: state.queued,
    };
    waveform(
        frame,
        a,
        &waves[0],
        grid,
        deck_a,
        format!(" A / Breakbeat · {a_status} "),
    );
    waveform(
        frame,
        b,
        &waves[1],
        grid,
        deck_b,
        format!(" B / Bassline · {b_status} "),
    );

    let status = if queue_full {
        "Tap dropped. Try again."
    } else {
        "B  Next bar    Q  Quit"
    };
    frame.render_widget(
        Paragraph::new(format!("R  Capture    H  Halve\n{status}")),
        controls,
    );
}

fn waveform(frame: &mut Frame, area: Rect, wave: &Waveform, grid: Grid, deck: Deck, title: String) {
    let block = Block::bordered().title(title);
    let inner = block.inner(area);
    frame.render_widget(block, area);

    let mut beats = vec![' '; inner.width as usize];
    for beat in 0..BEATS {
        let column = beat * beats.len() / BEATS;
        beats[column] = char::from(b'1' + beat as u8);
    }
    frame.render_widget(
        Paragraph::new(vec![
            wave.line(inner.width, grid, deck),
            Line::from(beats.into_iter().collect::<String>()),
        ]),
        inner,
    );
}

#[cfg(test)]
mod tests {
    use super::*;
    use ratatui::{Terminal, backend::TestBackend};

    #[test]
    fn waveform_cursor_wraps_inside_the_captured_slice() {
        let grid = Grid::new(8_000);
        let waves = [Waveform([0.6; WAVE_COLUMNS]), Waveform([0.3; WAVE_COLUMNS])];
        let mut terminal = Terminal::new(TestBackend::new(72, 16)).unwrap();
        let width = 70;
        let column = |frame: usize| frame * width / grid.bar();
        let source = grid.beat_start(3);

        for division in [1, 2, 4] {
            let length = grid.beat_start(1) / division;
            for (played, offset) in [
                (grid.bar(), 0),
                (grid.bar() - 1, length - 1),
                (grid.bar() + length - 1, length - 1),
                (grid.bar() + length, 0),
            ] {
                let snapshot = Snapshot {
                    frame: played as u64 + 1,
                    capture: Some(3),
                    division,
                    ..Snapshot::default()
                };
                terminal
                    .draw(|frame| draw(frame, grid, &waves, snapshot, false))
                    .unwrap();
                for x in 0..width {
                    let cell = &terminal.backend().buffer()[(x as u16 + 1, 3)];
                    assert_eq!(
                        cell.modifier.contains(Modifier::REVERSED),
                        x == column(source + offset),
                        "cursor at division {division}, played {played}, column {x}"
                    );
                    assert_eq!(
                        cell.bg == Color::DarkGray,
                        (column(source)..=column(source + length - 1)).contains(&x),
                        "highlight at division {division}, played {played}, column {x}"
                    );
                }
            }
        }
    }

    #[test]
    fn rolling_view_returns_after_a_resize() {
        let grid = Grid::new(8_000);
        let waves = [Waveform([0.6; WAVE_COLUMNS]), Waveform([0.3; WAVE_COLUMNS])];
        let mut terminal = Terminal::new(TestBackend::new(72, 16)).unwrap();
        let mut snapshot = Snapshot {
            frame: (grid.bar() - 20) as u64,
            capture: Some(3),
            division: 4,
            queued: true,
            ..Snapshot::default()
        };
        let row = |backend: &TestBackend, y| {
            (0..backend.buffer().area.width)
                .map(|x| backend.buffer()[(x, y)].symbol())
                .collect::<String>()
        };

        terminal
            .draw(|frame| draw(frame, grid, &waves, snapshot, false))
            .unwrap();
        assert!(row(terminal.backend(), 2).contains("beat 4 captured · 1/4 beat roll"));
        assert!(row(terminal.backend(), 6).contains("queued · bar 2"));

        terminal.backend_mut().resize(30, 8);
        terminal
            .draw(|frame| draw(frame, grid, &waves, snapshot, false))
            .unwrap();
        assert!(row(terminal.backend(), 0).contains("Resize"));

        terminal.backend_mut().resize(64, 12);
        snapshot.frame = grid.bar() as u64;
        terminal
            .draw(|frame| draw(frame, grid, &waves, snapshot, false))
            .unwrap();
        assert!(row(terminal.backend(), 2).contains("beat 4 captured · 1/4 beat roll"));
        assert!(row(terminal.backend(), 6).contains("queued · bar 2"));

        snapshot.frame += 1;
        snapshot.queued = false;
        snapshot.bass = true;
        terminal
            .draw(|frame| draw(frame, grid, &waves, snapshot, false))
            .unwrap();
        assert!(row(terminal.backend(), 6).contains("B / Bassline · playing"));
    }
}
