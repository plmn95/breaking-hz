use std::error::Error;
use std::ops::Range;
use std::sync::atomic::Ordering::{Acquire, Relaxed};
use std::time::Duration;

use crate::engine::{BEATS, BPM, ChannelStatus, Command, Deck, Grid, Snapshot, Step};
use crossterm::event::{self, Event, KeyCode, KeyEventKind, KeyModifiers};
use ratatui::layout::{Constraint, Layout, Rect};
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, Paragraph};
use ratatui::{DefaultTerminal, Frame};
use rtrb::Producer;

use crate::AudioState;
use crate::chrome::{self, AMBER, DECK, ICE, mixer_line, rail};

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

    fn rows(&self, width: u16, height: u16, length: usize, deck: DeckView) -> Vec<Line<'static>> {
        let width = width as usize;
        let glyphs = ["▁", "▂", "▃", "▄", "▅", "▆", "▇", "█"];
        let to_column = |frame: usize| {
            (frame.saturating_mul(width) / length.max(1)).min(width.saturating_sub(1))
        };
        let playhead = deck.phase.map(to_column);
        let highlighted = deck
            .loop_region
            .map(|region| to_column(region.start)..=to_column(region.end - 1));
        let mut rows = vec![Line::default(); height.into()];
        for column in 0..width {
            let start = column * WAVE_COLUMNS / width;
            let end = ((column + 1) * WAVE_COLUMNS / width).max(start + 1);
            let peak = self.0[start..end].iter().copied().fold(0.0, f32::max);
            let level = (peak.clamp(0., 1.) * (8. * f32::from(height) - 1.)).ceil() as usize;
            let mut style = Style::default().fg(deck.color);
            if highlighted
                .as_ref()
                .is_some_and(|region| region.contains(&column))
            {
                style = style.bg(Color::DarkGray).fg(AMBER);
            }
            if playhead == Some(column) || (deck.queued && column == 0) {
                style = style.add_modifier(Modifier::REVERSED | Modifier::BOLD);
            }
            for (row, line) in rows.iter_mut().rev().enumerate() {
                let glyph = if row == 0 || level >= 8 * row {
                    glyphs[level.saturating_sub(8 * row).min(7)]
                } else {
                    " "
                };
                line.push_span(Span::styled(glyph, style));
            }
        }
        rows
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
        if audio.stop.load(Relaxed) {
            return Ok(());
        }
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
    let area = chrome::body(frame.area());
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
        Constraint::Length(if area.height >= 20 {
            (area.height - 2) / 2
        } else {
            5
        }),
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
        color: DECK[0],
        phase: Some(roll.as_ref().map_or(phase, |slice| slice.source_frame())),
        loop_region: roll.map(|slice| slice.source),
        queued: false,
    };
    let deck_b = DeckView {
        color: DECK[1],
        phase: state.bass.then_some(phase),
        loop_region: None,
        queued: state.queued,
    };
    let mut audible = channels;
    if !state.bass {
        audible[1].level = 0;
    }
    let seconds = |deck: &DeckView| deck.phase.unwrap_or_default() as f64 * 2. / grid.bar() as f64;
    chrome::paint(
        frame,
        audible,
        [
            chrome::Reel {
                title: "Breakbeat",
                status: format!("{a_status}{roll_status}"),
                seconds: seconds(&deck_a),
            },
            chrome::Reel {
                title: "Bassline",
                status: b_status.clone(),
                seconds: seconds(&deck_b),
            },
        ],
    );
    chrome::rows(
        frame,
        header,
        [
            Line::styled(position, rail(ICE)),
            Line::styled("R Capture H Halve B Queue Q Quit", rail(AMBER)),
        ],
    );
    waveform(
        frame,
        a,
        &waves[0],
        grid,
        deck_a,
        (
            format!(" A Breakbeat · {a_status}{roll_status} "),
            mixer_line(audible[0], "Z/X", "C/V", DECK[0], a.width - 2),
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
            mixer_line(audible[1], "U/I", "O/P", DECK[1], b.width - 2),
        ),
    );
}

fn waveform(
    frame: &mut Frame,
    area: Rect,
    wave: &Waveform,
    grid: Grid,
    deck: DeckView,
    (title, mixer): (String, Line<'static>),
) {
    let block = Block::bordered()
        .border_style(Style::new().fg(chrome::DIM))
        .title(Line::styled(title, rail(deck.color)));
    let inner = block.inner(area);
    frame.render_widget(block, area);

    let mut beats = vec![' '; inner.width as usize];
    for beat in 0..BEATS {
        let column = beat * beats.len() / BEATS;
        beats[column] = char::from(b'1' + beat as u8);
    }
    let mut lines = wave.rows(inner.width, inner.height - 2, grid.bar(), deck);
    lines.push(Line::styled(beats.into_iter().collect::<String>(), ICE));
    lines.push(mixer);
    chrome::rows(frame, inner, lines);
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

#[test]
fn demo_reels_and_peaks_wait_for_the_bass_launch() {
    use ratatui::{Terminal, backend::TestBackend};
    let grid = Grid::new(8000);
    let waves = [Waveform([0.6; WAVE_COLUMNS]), Waveform([0.3; WAVE_COLUMNS])];
    let mut terminal = Terminal::new(TestBackend::new(130, 40)).unwrap();
    for bass in [false, true] {
        let snapshot = Snapshot {
            frame: 1001,
            bass,
            ..Default::default()
        };
        terminal
            .draw(|frame| {
                draw(
                    frame,
                    grid,
                    &waves,
                    snapshot,
                    [ChannelStatus {
                        level: 75,
                        ..Default::default()
                    }; 2],
                    false,
                )
            })
            .unwrap();
        let b = terminal.backend().buffer();
        assert_eq!(b[(57, 9)].symbol(), "╱");
        assert_eq!(b[(72, 9)].symbol(), if bass { "╱" } else { "─" });
        assert_eq!(b[(87, 10)].fg, if bass { DECK[1] } else { chrome::DIM });
        assert_eq!(b[(1, 38)].bg, chrome::RAIL);
    }
}

#[test]
fn shortest_roll_turns_the_spindle_before_it_wraps() {
    use ratatui::{Terminal, backend::TestBackend};
    let mut term = Terminal::new(TestBackend::new(130, 40)).unwrap();
    let waves = [Waveform([0.3; WAVE_COLUMNS]), Waveform([0.4; WAVE_COLUMNS])];
    let mut spindle = |frame| {
        let state = Snapshot {
            frame,
            capture: Some(2),
            division: 4,
            ..Default::default()
        };
        term.draw(|f| draw(f, Grid::new(8000), &waves, state, Default::default(), false))
            .unwrap();
        term.backend().buffer()[(57, 9)].symbol().to_string()
    };
    let start = spindle(1);
    assert_ne!(start, spindle(950));
    assert_eq!(start, spindle(1001));
}
