use std::error::Error;
use std::ops::Range;
use std::sync::atomic::Ordering::{Acquire, Relaxed};
use std::time::Duration;

use breaking_hz::engine::{BEATS, BPM, ChannelStatus, Command, Deck, Grid, Snapshot, Step};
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

    pub fn stereo(samples: &[[f32; 2]]) -> Self {
        Self(std::array::from_fn(|column| {
            let start = column * samples.len() / WAVE_COLUMNS;
            let end = ((column + 1) * samples.len() / WAVE_COLUMNS).max(start + 1);
            samples[start..end]
                .iter()
                .flat_map(|frame| frame.iter())
                .map(|sample| sample.abs())
                .fold(0.0, f32::max)
        }))
    }

    pub(crate) fn line(&self, width: u16, length: usize, deck: DeckView) -> Line<'static> {
        let width = width as usize;
        let glyphs = ["▁", "▂", "▃", "▄", "▅", "▆", "▇", "█"];
        let to_column = |frame: usize| {
            (frame.saturating_mul(width) / length.max(1)).min(width.saturating_sub(1))
        };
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

pub(crate) struct DeckView {
    pub(crate) color: Color,
    pub(crate) phase: Option<usize>,
    pub(crate) loop_region: Option<Range<usize>>,
    pub(crate) queued: bool,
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

        let snapshot = Snapshot::decode(audio.snapshot.load(Acquire));
        let channels = ChannelStatus::decode_pair(audio.channels.load(Relaxed));
        terminal.draw(|frame| draw(frame, grid, waves, snapshot, channels, queue_full))?;

        if event::poll(Duration::from_millis(20))?
            && let Event::Key(key) = event::read()?
            && key.kind == KeyEventKind::Press
        {
            let code = match key.code {
                KeyCode::Char(character) => KeyCode::Char(character.to_ascii_lowercase()),
                code => code,
            };
            let command = match code {
                KeyCode::Char('q') | KeyCode::Esc => return Ok(()),
                KeyCode::Char('c') if key.modifiers.contains(KeyModifiers::CONTROL) => {
                    return Ok(());
                }
                KeyCode::Char('r') => Command::Capture {
                    displayed_frame: snapshot.played_frame(),
                },
                KeyCode::Char('h') => Command::Halve,
                KeyCode::Char('b') => Command::Queue,
                _ => match mixer_command(code) {
                    Some(command) => command,
                    None => continue,
                },
            };
            queue_full = commands.push(command).is_err();
        }
    }
}

pub fn mixer_command(code: KeyCode) -> Option<Command> {
    Some(match code {
        KeyCode::Char('z') => Command::Fader(Deck::A, Step::Down),
        KeyCode::Char('x') => Command::Fader(Deck::A, Step::Up),
        KeyCode::Char('c') => Command::BassEq(Deck::A, Step::Down),
        KeyCode::Char('v') => Command::BassEq(Deck::A, Step::Up),
        KeyCode::Char('u') => Command::Fader(Deck::B, Step::Down),
        KeyCode::Char('i') => Command::Fader(Deck::B, Step::Up),
        KeyCode::Char('o') => Command::BassEq(Deck::B, Step::Down),
        KeyCode::Char('p') => Command::BassEq(Deck::B, Step::Up),
        _ => return None,
    })
}

fn draw(
    frame: &mut Frame,
    grid: Grid,
    waves: &[Waveform; 2],
    state: Snapshot,
    channels: [ChannelStatus; 2],
    queue_full: bool,
) {
    let area = frame.area();
    if area.height < 12 || area.width < 36 {
        frame.render_widget(
            Paragraph::new(
                "Q Quit · Resize to 36 × 12.
R Capture H Halve B Queue
A Vol Z/X Low C/V
B Vol U/I Low O/P",
            ),
            area,
        );
        return;
    }

    let [header, a, b] = Layout::vertical([
        Constraint::Length(2),
        Constraint::Length(5),
        Constraint::Min(5),
    ])
    .areas(area);

    let played = state.played_frame();
    let bar = played / grid.bar() as u64;
    let phase = (played % grid.bar() as u64) as usize;
    let beat = grid.beat(phase);
    let position = if queue_full {
        "Tap dropped. Try again.".to_owned()
    } else {
        let mut clock = format!("Bar {} Beat {}  ·  {BPM} BPM", bar + 1, beat + 1);
        let title = "  ·  Breaking Hz";
        if clock.chars().count() + title.chars().count() <= usize::from(area.width) {
            clock.push_str(title);
        }
        clock
    };
    frame.render_widget(
        Paragraph::new(vec![
            Line::from(position),
            Line::from("R Capture H Halve B Queue Q Quit"),
        ]),
        header,
    );

    let live_status = |channel: ChannelStatus| {
        if !channel.fader_open {
            "Silent"
        } else {
            "Audible"
        }
    };
    let a_status = live_status(channels[0]);
    let roll_status = state.capture.map_or_else(String::new, |capture| {
        format!("  Beat {} 1/{}", capture + 1, state.division)
    });
    let b_status = if state.bass {
        live_status(channels[1]).to_owned()
    } else if state.queued {
        format!("Queued · Bar {}", bar + 2)
    } else {
        "Ready".into()
    };

    let roll = state
        .capture
        .map(|capture| grid.roll_slice(phase, capture, state.division));
    let deck_a = DeckView {
        color: Color::Cyan,
        phase: Some(roll.as_ref().map_or(phase, |slice| slice.source_frame())),
        loop_region: roll.map(|slice| slice.source),
        queued: false,
    };
    let deck_b = DeckView {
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
        (
            format!(" A Breakbeat · {a_status}{roll_status} "),
            mixer_line(channels[0], "Z/X", "C/V", Color::Cyan),
        ),
    );
    waveform(
        frame,
        b,
        &waves[1],
        grid,
        deck_b,
        (
            format!(" B Bassline · {b_status} "),
            mixer_line(
                ChannelStatus {
                    level: if state.bass { channels[1].level } else { 0 },
                    ..channels[1]
                },
                "U/I",
                "O/P",
                Color::Magenta,
            ),
        ),
    );
}

pub(crate) fn mixer_line(
    channel: ChannelStatus,
    volume_keys: &str,
    eq_keys: &str,
    color: Color,
) -> Line<'static> {
    let filled = usize::from(channel.level).div_ceil(20);
    Line::from(vec![
        Span::raw(format!(
            "Vol {volume_keys} {:>3} Low {eq_keys} {:>3} ",
            channel.fader, channel.bass_eq
        )),
        Span::styled("■".repeat(filled), Style::default().fg(color)),
        Span::styled("·".repeat(5 - filled), Style::default().fg(Color::DarkGray)),
    ])
}

fn waveform(
    frame: &mut Frame,
    area: Rect,
    wave: &Waveform,
    grid: Grid,
    deck: DeckView,
    (title, mixer): (String, Line<'static>),
) {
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
            wave.line(inner.width, grid.bar(), deck),
            Line::from(beats.into_iter().collect::<String>()),
            mixer,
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
                    .draw(|frame| {
                        draw(
                            frame,
                            grid,
                            &waves,
                            snapshot,
                            [ChannelStatus::default(); 2],
                            false,
                        )
                    })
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
            .draw(|frame| {
                draw(
                    frame,
                    grid,
                    &waves,
                    snapshot,
                    [ChannelStatus::default(); 2],
                    false,
                )
            })
            .unwrap();
        assert!(row(terminal.backend(), 2).contains("Beat 4 1/4"));
        assert!(row(terminal.backend(), 7).contains("Queued · Bar 2"));

        terminal.backend_mut().resize(30, 8);
        terminal
            .draw(|frame| {
                draw(
                    frame,
                    grid,
                    &waves,
                    snapshot,
                    [ChannelStatus::default(); 2],
                    false,
                )
            })
            .unwrap();
        assert!(row(terminal.backend(), 0).contains("Resize"));

        terminal.backend_mut().resize(36, 12);
        snapshot.frame = 1_000 * grid.bar() as u64;
        let channels = [
            ChannelStatus {
                fader: 100,
                fader_open: true,
                ..ChannelStatus::default()
            },
            ChannelStatus::default(),
        ];
        terminal
            .draw(|frame| draw(frame, grid, &waves, snapshot, channels, false))
            .unwrap();
        assert!(row(terminal.backend(), 2).contains("Beat 4 1/4"));
        assert!(row(terminal.backend(), 7).contains("Queued · Bar 1001"));

        snapshot.frame += 1;
        snapshot.queued = false;
        snapshot.bass = true;
        terminal
            .draw(|frame| draw(frame, grid, &waves, snapshot, channels, false))
            .unwrap();
        assert!(row(terminal.backend(), 7).contains("B Bassline · Silent"));
        assert!(row(terminal.backend(), 2).contains("Beat 4 1/4"));
        assert!(row(terminal.backend(), 0).contains("Bar 1001 Beat 1"));
        assert!(row(terminal.backend(), 1).contains("B Queue Q Quit"));
        assert!(row(terminal.backend(), 5).contains("Vol Z/X 100 Low C/V   0"));
        assert!(row(terminal.backend(), 10).contains("Vol U/I   0 Low O/P   0"));
    }
}
