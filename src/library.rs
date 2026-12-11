use std::error::Error;
use std::path::PathBuf;
use std::sync::atomic::Ordering::{Acquire, Relaxed};
use std::sync::mpsc::{self, Receiver, TryRecvError};
use std::time::Duration;

use breaking_hz::engine::{ChannelStatus, Command, Deck, Step};
use breaking_hz::local::{BeatGrid, Stereo, TrackPosition, TransportNotice, read_wav};
use crossterm::event::{self, Event, KeyCode, KeyEvent, KeyEventKind, KeyModifiers};
use ratatui::layout::{Constraint, Layout};
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, Paragraph};
use ratatui::{DefaultTerminal, Frame};
use rtrb::{Consumer, Producer};

use crate::local_wave::LocalWave;
use crate::ui::mixer_line;
use crate::{AudioState, LoadResult};

#[derive(Clone, Copy)]
enum Action {
    Volume(Step),
    LowEq(Step),
    Play,
    Cue,
    Arm,
    Grid,
    Nudge(bool),
}

// Each row supplies the keys for both decks in dispatch and on screen.
const BINDINGS: [(Action, &str, [char; 2]); 10] = [
    (Action::Volume(Step::Down), "Volume down", ['Q', 'U']),
    (Action::Volume(Step::Up), "Volume up", ['W', 'I']),
    (Action::LowEq(Step::Down), "Low EQ down", ['E', 'O']),
    (Action::LowEq(Step::Up), "Low EQ up", ['R', 'P']),
    (Action::Play, "Play", ['A', 'J']),
    (Action::Cue, "Cue", ['S', 'K']),
    (Action::Arm, "Arm", ['D', 'L']),
    (Action::Grid, "Grid", ['F', ';']),
    (Action::Nudge(true), "Nudge earlier", ['G', '[']),
    (Action::Nudge(false), "Nudge later", ['H', ']']),
];

fn mixer_keys(index: usize, down: usize, up: usize) -> String {
    format!("{}/{}", BINDINGS[down].2[index], BINDINGS[up].2[index])
}

fn transport_keys(index: usize) -> String {
    BINDINGS[4..8]
        .iter()
        .map(|(_, label, keys)| format!("{} {label}", keys[index]))
        .collect::<Vec<_>>()
        .join(" ")
}

struct Entry {
    path: PathBuf,
    name: String,
    search_name: String,
}

struct TrackView {
    name: String,
    length: usize,
    wave: LocalWave,
    grid: Option<(u32, usize)>,
}

struct Prepared {
    view: TrackView,
    samples: Vec<Stereo>,
}

enum LoadStage {
    Decoding(Receiver<std::io::Result<Prepared>>),
    Installing(TrackView),
}

struct Loading {
    deck: Deck,
    name: String,
    stage: LoadStage,
}

enum Focus {
    Playback,
    Results,
    Search,
    Grid(Deck, String, bool),
}

pub struct Library {
    entries: Vec<Entry>,
    matches: Vec<usize>,
    query: String,
    selected: usize,
    focus: Focus,
    tracks: [Option<TrackView>; 2],
    loading: Option<Loading>,
    help_scroll: Option<u16>,
    notice: String,
}

impl Library {
    pub fn open(folder: PathBuf) -> std::io::Result<Self> {
        let mut entries = Vec::new();
        for entry in std::fs::read_dir(folder)? {
            let entry = entry?;
            let path = entry.path();
            if path
                .extension()
                .is_some_and(|ext| ext.eq_ignore_ascii_case("wav"))
                && !entry.file_type()?.is_dir()
            {
                let name = entry.file_name().to_string_lossy().into_owned();
                entries.push(Entry {
                    path,
                    search_name: name.to_lowercase(),
                    name,
                });
            }
        }
        entries.sort_by(|a, b| a.search_name.cmp(&b.search_name).then(a.path.cmp(&b.path)));
        Ok(Self {
            matches: (0..entries.len()).collect(),
            entries,
            query: String::new(),
            selected: 0,
            focus: Focus::Results,
            tracks: [None, None],
            loading: None,
            help_scroll: None,
            notice: String::new(),
        })
    }

    pub fn run(
        mut self,
        terminal: &mut DefaultTerminal,
        rate: u32,
        audio: &AudioState,
        mut commands: Producer<Command>,
        mut loads: Producer<(Deck, Vec<Stereo>)>,
        mut results: Consumer<LoadResult>,
    ) -> Result<(), Box<dyn Error>> {
        loop {
            if audio.failed.load(Relaxed) {
                return Err("Audio output stopped. Check the default device and restart.".into());
            }
            match audio.refused_cues.swap(0, Relaxed) {
                blocked if blocked & 4 != 0 => {
                    self.notice = "Wait for the armed deck to start".into()
                }
                1 => self.notice = Self::cue_notice(Deck::A),
                2 => self.notice = Self::cue_notice(Deck::B),
                3 => self.notice = "Lower A/B faders before cue".into(),
                _ => {}
            }
            self.poll_load(&mut loads, &mut results);
            if let Some(message) = TransportNotice::message(audio.transport_notice.swap(0, Relaxed))
            {
                self.notice = message.into();
            }
            audio.snapshot.load(Acquire);
            let positions = audio
                .tracks
                .each_ref()
                .map(|slot| TrackPosition::decode(slot.load(Relaxed)));
            let channels = ChannelStatus::decode_pair(audio.channels.load(Relaxed));
            terminal.draw(|frame| self.draw(frame, rate, positions, channels))?;
            if event::poll(Duration::from_millis(20))?
                && let Event::Key(key) = event::read()?
                && key.kind == KeyEventKind::Press
                && self.key(key, rate, &mut commands)
            {
                return Ok(());
            }
        }
    }

    fn key(&mut self, key: KeyEvent, rate: u32, commands: &mut Producer<Command>) -> bool {
        if key.modifiers.contains(KeyModifiers::CONTROL)
            && matches!(key.code, KeyCode::Char('c' | 'C'))
        {
            return true;
        }
        if key
            .modifiers
            .intersects(KeyModifiers::CONTROL | KeyModifiers::ALT)
        {
            return false;
        }
        if let Some(scroll) = &mut self.help_scroll {
            match key.code {
                KeyCode::Esc | KeyCode::Char('?') => self.help_scroll = None,
                KeyCode::Up => *scroll = scroll.saturating_sub(1),
                KeyCode::Down => *scroll = scroll.saturating_add(1),
                _ => {}
            }
            return false;
        }
        if matches!(self.focus, Focus::Playback | Focus::Results) {
            match key.code {
                KeyCode::Char('?') => {
                    self.help_scroll = Some(0);
                    return false;
                }
                KeyCode::Tab => {
                    self.focus = if matches!(self.focus, Focus::Results) {
                        Focus::Playback
                    } else {
                        Focus::Results
                    };
                    return false;
                }
                KeyCode::Esc => {
                    self.focus = Focus::Playback;
                    return false;
                }
                _ => {}
            }
        }
        match &mut self.focus {
            Focus::Search => {
                match key.code {
                    KeyCode::Enter | KeyCode::Esc => {
                        self.focus = Focus::Results;
                        return false;
                    }
                    KeyCode::Char(c) => self.query.push(c),
                    KeyCode::Backspace => {
                        self.query.pop();
                    }
                    _ => return false,
                }
                let query = self.query.to_lowercase();
                self.matches = self
                    .entries
                    .iter()
                    .enumerate()
                    .filter_map(|(i, entry)| entry.search_name.contains(&query).then_some(i))
                    .collect();
                self.selected = 0;
                return false;
            }
            Focus::Grid(deck, value, from_results) => {
                let back = if *from_results {
                    Focus::Results
                } else {
                    Focus::Playback
                };
                match key.code {
                    KeyCode::Esc => {
                        self.focus = back;
                        self.notice.clear();
                    }
                    KeyCode::Backspace => {
                        value.pop();
                    }
                    KeyCode::Char(c) => value.push(c),
                    KeyCode::Enter => {
                        let deck = *deck;
                        let track = self.tracks[deck as usize]
                            .as_mut()
                            .expect("grid editor needs a track");
                        if let Some((bpm, frame)) = parse_grid(value, rate, track.length) {
                            if commands.push(Command::SetGrid(deck, bpm, frame)).is_ok() {
                                track.grid = Some((bpm, frame));
                                self.focus = back;
                                self.notice.clear();
                            } else {
                                self.notice = "Tap dropped. Try again.".into();
                            }
                        } else {
                            self.notice = "BPM 20–400; cue within track".into();
                        }
                    }
                    _ => {}
                }
                return false;
            }
            Focus::Results => match key.code {
                KeyCode::Char('/') => {
                    self.focus = Focus::Search;
                    return false;
                }
                KeyCode::Up => {
                    self.selected = self.selected.saturating_sub(1);
                    return false;
                }
                KeyCode::Down => {
                    self.selected = (self.selected + 1).min(self.matches.len().saturating_sub(1));
                    return false;
                }
                KeyCode::Char('1' | '2') => {
                    let deck = if key.code == KeyCode::Char('1') {
                        Deck::A
                    } else {
                        Deck::B
                    };
                    self.begin_load(deck, rate);
                    return false;
                }
                _ => {}
            },
            Focus::Playback => {
                if key.code == KeyCode::Char('/') {
                    self.focus = Focus::Search;
                    return false;
                }
            }
        }

        let KeyCode::Char(character) = key.code else {
            return false;
        };
        let Some((action, deck)) = BINDINGS.iter().find_map(|&(action, _, keys)| {
            keys.iter()
                .position(|&key| key == character.to_ascii_uppercase())
                .map(|index| (action, [Deck::A, Deck::B][index]))
        }) else {
            return false;
        };
        let command = match action {
            Action::Volume(step) => Command::Fader(deck, step),
            Action::LowEq(step) => Command::BassEq(deck, step),
            Action::Play => Command::Play(deck),
            Action::Cue => Command::Cue(deck),
            Action::Arm => Command::Arm(deck),
            Action::Nudge(earlier) => Command::Nudge(deck, earlier),
            Action::Grid => {
                if self.loading.as_ref().is_some_and(|load| load.deck == deck) {
                    self.notice = format!("{} is loading. Try again shortly", deck_name(deck));
                } else if let Some(track) = &self.tracks[deck as usize] {
                    let value = track.grid.map_or_else(String::new, |(bpm, frame)| {
                        format!(
                            "{} {:.9}",
                            bpm as f64 / 1000.0,
                            frame as f64 / f64::from(rate)
                        )
                    });
                    self.focus = Focus::Grid(deck, value, matches!(self.focus, Focus::Results));
                    self.notice.clear();
                } else {
                    self.notice = format!("Load a WAV onto {} first", deck_name(deck));
                }
                return false;
            }
        };
        if commands.push(command).is_err() {
            self.notice = "Tap dropped. Try again.".into();
        }
        false
    }

    fn cue_notice(deck: Deck) -> String {
        format!("Lower {} fader to 0 before cue", deck_name(deck))
    }

    fn begin_load(&mut self, deck: Deck, rate: u32) {
        if self.loading.is_some() {
            self.notice = "A load is already in progress.".into();
            return;
        }
        let Some(&index) = self.matches.get(self.selected) else {
            return;
        };
        let entry = &self.entries[index];
        let path = entry.path.clone();
        let name = entry.name.clone();
        let worker_name = name.clone();
        let (sender, receiver) = mpsc::channel();
        let worker = std::thread::Builder::new().spawn(move || {
            let prepared = read_wav(&path, rate).map(|samples| Prepared {
                view: TrackView {
                    name: worker_name,
                    length: samples.len(),
                    wave: LocalWave::new(&samples, rate),
                    grid: None,
                },
                samples,
            });
            let _ = sender.send(prepared);
        });
        if worker.is_err() {
            self.notice = format!("{} load failed: WAV reader", deck_name(deck));
            return;
        }
        self.notice.clear();
        self.focus = Focus::Playback;
        self.loading = Some(Loading {
            deck,
            name,
            stage: LoadStage::Decoding(receiver),
        });
    }

    fn poll_load(
        &mut self,
        loads: &mut Producer<(Deck, Vec<Stereo>)>,
        results: &mut Consumer<LoadResult>,
    ) {
        let Some(mut load) = self.loading.take() else {
            return;
        };
        let failure = match load.stage {
            LoadStage::Decoding(ref receiver) => match receiver.try_recv() {
                Ok(Ok(prepared)) => {
                    if loads.push((load.deck, prepared.samples)).is_ok() {
                        load.stage = LoadStage::Installing(prepared.view);
                        self.loading = Some(load);
                        return;
                    }
                    "Audio load queue is busy".into()
                }
                Ok(Err(error)) => error.to_string(),
                Err(TryRecvError::Disconnected) => "WAV reader stopped".into(),
                Err(TryRecvError::Empty) => {
                    self.loading = Some(load);
                    return;
                }
            },
            LoadStage::Installing(view) => match results.pop() {
                Ok(result) => {
                    drop(result.buffer);
                    if result.accepted {
                        self.tracks[load.deck as usize] = Some(view);
                        self.notice = format!("{} loaded {}", deck_name(load.deck), load.name);
                        return;
                    }
                    if matches!(self.focus, Focus::Playback) && self.help_scroll.is_none() {
                        self.focus = Focus::Results;
                    }
                    self.notice = if result.armed {
                        format!("{} armed. Mute, cue, then load", deck_name(load.deck))
                    } else if result.drives_launch {
                        "Wait for the armed deck to start".into()
                    } else {
                        format!("Lower {} fader to 0 to load", deck_name(load.deck))
                    };
                    return;
                }
                Err(_) => {
                    load.stage = LoadStage::Installing(view);
                    self.loading = Some(load);
                    return;
                }
            },
        };
        self.notice = format!("{} load failed: {failure}", deck_name(load.deck));
    }

    fn draw_help(&mut self, frame: &mut Frame) {
        let area = frame.area();
        let [header, body] =
            Layout::vertical([Constraint::Length(2), Constraint::Min(0)]).areas(area);
        frame.render_widget(
            Paragraph::new("Help  ↑↓ Scroll  Esc / ? Back\nCtrl+C Quit"),
            header,
        );

        let mut lines = [
            "Load a track",
            "Esc closes this help screen.",
            "Tab opens the track list.",
            "↑↓ highlights a track.",
            "1 loads Deck A. 2 loads Deck B.",
            "/ searches. Enter shows matches.",
            "",
            "Mixer keys        Deck A Deck B",
        ]
        .map(str::to_owned)
        .to_vec();
        lines.extend(
            BINDINGS
                .iter()
                .map(|(_, action, [a, b])| format!("{action:<20}{a}      {b}")),
        );
        let a_arm = BINDINGS[6].2[0];
        let b_arm = BINDINGS[6].2[1];
        let a_grid = BINDINGS[7].2[0];
        let b_grid = BINDINGS[7].2[1];
        lines.extend([
            String::new(),
            "Launch on the next bar".into(),
            "Set both grids and play a deck.".into(),
            format!("Press {b_arm} for B or {a_arm} for A."),
            "Raise its fader after launch.".into(),
            "Re-pitch matches tempo and changes".into(),
            "pitch. Nudge while synced.".into(),
            String::new(),
            "Set a grid and cue".into(),
            format!("{a_grid} edits A. {b_grid} edits B."),
            "Type BPM and seconds: 120 0.35".into(),
            "Enter saves. Esc goes back.".into(),
            String::new(),
            "Recover a blocked load".into(),
            "Lower its fader to zero and wait".into(),
            "for the fade. Cue cancels an arm.".into(),
            "Retry from the same WAV result.".into(),
        ]);
        if body.width < 36 {
            frame.render_widget(Paragraph::new("Resize for help. Esc Back"), body);
            return;
        }
        let max = lines.len().saturating_sub(usize::from(body.height)) as u16;
        let scroll = self.help_scroll.as_mut().expect("help is open");
        *scroll = (*scroll).min(max);
        frame.render_widget(Paragraph::new(lines.join("\n")).scroll((*scroll, 0)), body);
    }

    fn draw(
        &mut self,
        frame: &mut Frame,
        rate: u32,
        positions: [TrackPosition; 2],
        channels: [ChannelStatus; 2],
    ) {
        if self.help_scroll.is_some() {
            self.draw_help(frame);
            return;
        }
        let area = frame.area();
        if area.height < 12 || area.width < 36 {
            frame.render_widget(Paragraph::new("Resize to 36 × 12. Ctrl+C Quit"), area);
            return;
        }

        let browse = matches!(self.focus, Focus::Results | Focus::Search);
        let show_overview = area.height >= 14;
        let deck_height = 4 + u16::from(show_overview);
        let [header, a, b, footer] = Layout::vertical([
            Constraint::Length(3),
            Constraint::Length(deck_height),
            Constraint::Length(deck_height),
            Constraint::Min(1),
        ])
        .areas(area);
        let notice = self.loading.as_ref().map_or_else(
            || self.notice.clone(),
            |load| format!("{} loading {}", deck_name(load.deck), load.name),
        );
        let hints = match &self.focus {
            Focus::Search => [
                input_line("Search > ", &self.query, area.width),
                "Enter/Esc Results · Ctrl+C Quit".into(),
                notice.clone(),
            ],
            Focus::Grid(deck, value, _) => [
                input_line(
                    &format!("{} BPM seconds > ", deck_name(*deck)),
                    value,
                    area.width,
                ),
                "Enter Save Esc Back · Ctrl+C Quit".into(),
                notice.clone(),
            ],
            Focus::Results => [
                "↑↓ Pick track  1 Load A  2 Load B".into(),
                "/ Search  Esc Back  ? Help".into(),
                if notice.is_empty() {
                    format!("Find > {}", self.query)
                } else {
                    notice.clone()
                },
            ],
            Focus::Playback => [
                "Tab Tracks / Find ? Help ^C Quit".into(),
                format!("A {} G/H ±", transport_keys(0)),
                format!("B {} [/] ±", transport_keys(1)),
            ],
        };
        frame.render_widget(Paragraph::new(hints.map(Line::from).to_vec()), header);

        for (index, deck_area) in [a, b].into_iter().enumerate() {
            let (label, color) = [("A", Color::Cyan), ("B", Color::Magenta)][index];
            let position = positions[index];
            let mut lines = Vec::new();
            if let Some(track) = &self.tracks[index] {
                let status = if position.armed {
                    "Armed"
                } else if position.reference && position.synced {
                    "Ref Sync"
                } else if position.reference {
                    "Ref"
                } else if position.synced {
                    "Synced"
                } else if position.playing {
                    "Playing"
                } else {
                    "Loaded"
                };
                let native_bpm = track.grid.map_or(0, |(bpm, _)| bpm);
                let effective_bpm = if position.bpm_milli == 0 {
                    native_bpm
                } else {
                    position.bpm_milli
                };
                let speed = if native_bpm == 0 {
                    1.0
                } else {
                    f64::from(effective_bpm) / f64::from(native_bpm)
                };
                let remaining = (track.length.saturating_sub(position.cursor) as f64
                    / (f64::from(rate) * speed))
                    .ceil() as usize;
                let bpm = if effective_bpm == 0 {
                    "—".into()
                } else {
                    (f64::from(effective_bpm) / 1000.0).to_string()
                };
                lines.push(Line::from(format!(
                    "{label} {status} {remaining}s {bpm} BPM · {}",
                    track.name
                )));
                let grid = track
                    .grid
                    .map(|(bpm, downbeat)| BeatGrid::new(rate, bpm, downbeat));
                lines.extend(track.wave.detail(
                    deck_area.width,
                    f64::from(rate) * speed,
                    track.length,
                    position.source_frame(),
                    grid.as_ref(),
                    color,
                ));
                if show_overview {
                    lines.push(track.wave.overview(
                        deck_area.width,
                        track.length,
                        position.cursor,
                        color,
                    ));
                }
            } else {
                lines.push(Line::from(format!("{label} Empty")));
                lines.resize(usize::from(deck_height - 1), Line::default());
            }
            lines.push(mixer_line(
                channels[index],
                &mixer_keys(index, 0, 1),
                &mixer_keys(index, 2, 3),
                color,
            ));
            frame.render_widget(Paragraph::new(lines), deck_area);
        }

        if !browse {
            if footer.height > 0 {
                frame.render_widget(Paragraph::new(notice), footer);
            }
        } else {
            let results = footer;
            let block = Block::bordered().title(format!(" WAVs ({}) ", self.matches.len()));
            let inner = block.inner(results);
            if results.height < 3 {
                let selected = self
                    .matches
                    .get(self.selected)
                    .map_or("No matches", |&i| self.entries[i].name.as_str());
                frame.render_widget(Paragraph::new(format!("> {selected}")), results);
                return;
            }
            frame.render_widget(block, results);
            let visible = usize::from(inner.height);
            let start = self.selected.saturating_sub(visible.saturating_sub(1));
            let lines = if self.matches.is_empty() {
                vec![Line::from("No matching WAVs")]
            } else {
                self.matches
                    .iter()
                    .enumerate()
                    .skip(start)
                    .take(visible)
                    .map(|(row, &index)| {
                        let line = Line::from(self.entries[index].name.as_str());
                        if row == self.selected {
                            line.style(Style::default().add_modifier(Modifier::REVERSED))
                        } else {
                            line
                        }
                    })
                    .collect()
            };
            frame.render_widget(Paragraph::new(lines), inner);
        }
    }
}

fn input_line(label: &str, value: &str, width: u16) -> String {
    let mut available = usize::from(width).saturating_sub(label.len());
    for (offset, character) in value.char_indices().rev() {
        let glyph_width = Span::raw(character.encode_utf8(&mut [0; 4]) as &str).width();
        if glyph_width > available {
            return format!("{label}{}", &value[offset + character.len_utf8()..]);
        }
        available -= glyph_width;
    }
    format!("{label}{value}")
}

fn deck_name(deck: Deck) -> &'static str {
    match deck {
        Deck::A => "A",
        Deck::B => "B",
    }
}

fn parse_grid(value: &str, rate: u32, length: usize) -> Option<(u32, usize)> {
    let mut fields = value.split_whitespace();
    let bpm: f64 = fields.next()?.parse().ok()?;
    let time: f64 = fields.next()?.parse().ok()?;
    let frame = (time * f64::from(rate)).round();
    (fields.next().is_none()
        && (20.0..=400.0).contains(&bpm)
        && time >= 0.0
        && frame < length as f64)
        .then_some(((bpm * 1000.0).round() as u32, frame as usize))
}

#[cfg(test)]
mod tests {
    use super::*;
    use ratatui::{Terminal, backend::TestBackend};
    use rtrb::RingBuffer;

    #[test]
    fn local_waveforms_follow_the_cursor_in_playback_and_browser() {
        let rate = 8_000;
        let downbeat = 9_600;
        let mut samples = vec![[0.1, -0.1]; rate as usize * 16];
        samples[0][1] = -1.0; // A transient in the quiet intro.
        samples[12_000..60_000].fill([0.1, -0.9]);
        let make_track = |name: &str, grid| TrackView {
            name: name.into(),
            length: samples.len(),
            wave: LocalWave::new(&samples, rate),
            grid,
        };
        let mut library = Library {
            tracks: [
                Some(make_track("Intro.wav", Some((123_456, downbeat)))),
                Some(make_track("Bass.wav", None)),
            ],
            entries: vec![Entry {
                path: "Bass.wav".into(),
                name: "Bass.wav".into(),
                search_name: "bass.wav".into(),
            }],
            matches: vec![0],
            query: String::new(),
            selected: 0,
            focus: Focus::Playback,
            loading: None,
            help_scroll: None,
            notice: String::new(),
        };
        let mut terminal = Terminal::new(TestBackend::new(36, 12)).unwrap();
        let mut display = |library: &mut Library, width, height, cursor, playing| {
            terminal.backend_mut().resize(width, height);
            terminal
                .draw(|frame| {
                    let position = TrackPosition {
                        cursor,
                        playing,
                        ..Default::default()
                    };
                    library.draw(frame, rate, [position; 2], [ChannelStatus::default(); 2]);
                })
                .unwrap();
            terminal.backend().buffer().clone()
        };
        let row = |buffer: &ratatui::buffer::Buffer, y| {
            (0..buffer.area.width)
                .map(|x| buffer[(x, y)].symbol())
                .collect::<String>()
        };
        let check_grid = |buffer: &ratatui::buffer::Buffer, y, bpm: u64, cursor| {
            let width = usize::from(buffer.area.width);
            let mut expected = vec![' '; width];
            for beat in 0u64..100 {
                let frame = downbeat + (beat * u64::from(rate) * 60_000).div_ceil(bpm) as usize;
                if frame >= samples.len() {
                    break;
                }
                let offset = frame as i64 - cursor as i64;
                let x = width as i64 / 4
                    - (-(offset + 1) * width as i64).div_euclid(i64::from(rate) * 4)
                    - 1;
                if (0..width as i64).contains(&x) {
                    expected[x as usize] = if beat % 4 == 0 { '┃' } else { '│' };
                }
            }
            assert_eq!(row(buffer, y), expected.into_iter().collect::<String>());
            assert!(
                buffer[(width as u16 / 4, y)]
                    .modifier
                    .contains(Modifier::REVERSED)
            );
        };

        let cue = display(&mut library, 36, 12, downbeat, false);
        assert!(row(&cue, 3).contains("A Loaded"));
        assert!(row(&cue, 7).contains("B Loaded"));
        assert!(row(&cue, 6).contains("Vol Q/W"));
        assert!(row(&cue, 10).contains("Vol U/I"));
        assert_eq!(row(&cue, 9), " ".repeat(36));
        assert_eq!(cue[(9, 4)].symbol(), "▁");
        assert_eq!(cue[(9, 4)].fg, Color::Cyan);
        assert_eq!(cue[(9, 8)].fg, Color::Magenta);
        check_grid(&cue, 5, 123_456, downbeat);

        library.tracks[1].as_mut().unwrap().grid = Some((180_000, downbeat));
        library.focus = Focus::Results;
        let cursor = downbeat + 4_000;
        let playing = display(&mut library, 36, 12, cursor, true);
        assert!(row(&playing, 0).contains("1 Load A  2 Load B"));
        assert!(row(&playing, 11).starts_with("> Bass.wav"));
        assert_eq!(playing[(9, 4)].symbol(), "█");
        assert_eq!(row(&playing, 4), row(&playing, 8));
        check_grid(&playing, 5, 123_456, cursor);
        check_grid(&playing, 9, 180_000, cursor);

        library.focus = Focus::Search;
        library.notice = "B load failed: Invalid WAV".into();
        let searching = display(&mut library, 36, 12, cursor, true);
        assert!(row(&searching, 0).contains("Search >"));
        assert!(row(&searching, 2).contains("B load failed: Invalid WAV"));
        assert!(row(&searching, 11).starts_with("> Bass.wav"));
        library.focus = Focus::Results;
        library.notice.clear();

        library.focus = Focus::Playback;
        library.notice = "B load failed: Invalid WAV".into();
        let footer_at_fourteen = display(&mut library, 36, 14, cursor, true);
        assert!(row(&footer_at_fourteen, 13).contains("B load failed: Invalid WAV"));
        library.focus = Focus::Results;
        library.notice.clear();

        let wide = display(&mut library, 64, 16, cursor, true);
        check_grid(&wide, 5, 123_456, cursor);
        check_grid(&wide, 10, 180_000, cursor);
        assert_eq!(wide[(16, 4)].symbol(), "█");
        assert_eq!(wide[(0, 6)].symbol(), "▁");
        assert_eq!(wide[(16, 6)].symbol(), "█");
        assert!(wide[(6, 6)].modifier.contains(Modifier::REVERSED));

        let end = display(&mut library, 36, 12, samples.len(), false);
        assert_eq!(
            &row(&end, 9).chars().skip(9).collect::<String>(),
            &" ".repeat(27)
        );
        assert_eq!(end[(9, 8)].symbol(), " ");
        check_grid(&end, 9, 180_000, samples.len());

        library.focus = Focus::Playback;
        let returned = display(&mut library, 36, 12, downbeat, false);
        assert_eq!(row(&returned, 4), row(&cue, 4));
        check_grid(&returned, 5, 123_456, downbeat);
        check_grid(&returned, 9, 180_000, downbeat);
    }

    #[test]
    fn search_keeps_literal_digits_and_spaces_and_loads_from_result_focus() {
        let folder =
            std::env::temp_dir().join(format!("breaking-hz-browser-{}", std::process::id()));
        std::fs::create_dir(&folder).unwrap();
        struct RemoveFolder(PathBuf);
        impl Drop for RemoveFolder {
            fn drop(&mut self) {
                let _ = std::fs::remove_dir_all(&self.0);
            }
        }
        let _cleanup = RemoveFolder(folder.clone());
        let wav = b"RIFF\x28\0\0\0WAVEfmt \x10\0\0\0\x01\0\x02\0\x44\xac\0\0\x10\xb1\x02\0\x04\0\x10\0data\x04\0\0\0\0\x20\0\xe0";
        std::fs::write(folder.join("B Bass.wav"), wav).unwrap();
        std::fs::write(folder.join("C's 3rd ? Alt.wav"), wav).unwrap();
        std::fs::write(folder.join("C's 3rd ? Take.WAV"), wav).unwrap();
        std::fs::write(folder.join("Bad.wav"), b"broken").unwrap();
        std::fs::write(folder.join("Ignored.txt"), wav).unwrap();

        let mut library = Library::open(folder).unwrap();
        let (mut commands, mut mixer) = RingBuffer::new(1);
        let (mut loads, mut requests) = RingBuffer::new(1);
        let (mut replies, mut results) = RingBuffer::new(1);
        let rate = 48_000;
        let key = |library: &mut Library, commands: &mut Producer<_>, code| {
            assert!(!library.key(KeyEvent::new(code, KeyModifiers::NONE), rate, commands));
        };
        key(&mut library, &mut commands, KeyCode::Char('/'));
        for character in "c's 3rd ?".chars() {
            key(&mut library, &mut commands, KeyCode::Char(character));
        }
        assert_eq!(library.query, "c's 3rd ?");
        assert_eq!(library.matches.len(), 2);
        assert!(library.loading.is_none());
        assert!(mixer.pop().is_err());
        key(&mut library, &mut commands, KeyCode::Enter);
        key(&mut library, &mut commands, KeyCode::Down);
        key(&mut library, &mut commands, KeyCode::Char('?'));
        key(&mut library, &mut commands, KeyCode::Char('1'));
        assert!(library.loading.is_none());
        key(&mut library, &mut commands, KeyCode::Esc);
        assert!(matches!(library.focus, Focus::Results));
        assert_eq!(library.selected, 1);
        key(&mut library, &mut commands, KeyCode::Char('1'));
        assert!(matches!(library.focus, Focus::Playback));
        assert!(library.loading.is_some());

        let mut terminal = Terminal::new(TestBackend::new(60, 16)).unwrap();
        let mut draw = |library: &mut Library, positions| {
            terminal
                .draw(|frame| {
                    library.draw(frame, rate, positions, [ChannelStatus::default(); 2]);
                })
                .unwrap();
            (0..16)
                .map(|y| {
                    (0..60)
                        .map(|x| terminal.backend().buffer()[(x, y)].symbol())
                        .collect::<String>()
                })
                .collect::<Vec<_>>()
                .join("\n")
        };
        let playing = [
            TrackPosition::default(),
            TrackPosition {
                playing: true,
                ..Default::default()
            },
        ];
        let screen = draw(&mut library, playing);
        assert!(screen.contains("A loading C's 3rd ? Take.WAV"));

        let mut await_request =
            |library: &mut Library, loads: &mut Producer<_>, results: &mut Consumer<_>| {
                let deadline = std::time::Instant::now() + Duration::from_secs(2);
                loop {
                    library.poll_load(loads, results);
                    if let Ok(request) = requests.pop() {
                        return request;
                    }
                    assert!(std::time::Instant::now() < deadline);
                    std::thread::sleep(Duration::from_millis(1));
                }
            };
        let (deck, mut buffer) = await_request(&mut library, &mut loads, &mut results);
        let mut engine = breaking_hz::engine::Engine::local(breaking_hz::engine::Grid::new(rate));
        let mut outgoing = vec![[0.25; 2]; rate as usize * 3];
        library.tracks[0] = Some(TrackView {
            name: "Outgoing.wav".into(),
            length: outgoing.len(),
            wave: LocalWave::new(&outgoing, rate),
            grid: Some((120_000, 0)),
        });
        assert!(engine.load(Deck::A, &mut outgoing));
        engine.command(Command::Play(Deck::A));
        let accepted = engine.load(deck, &mut buffer);
        assert!(!accepted);
        key(&mut library, &mut commands, KeyCode::Char('?'));
        assert!(library.help_scroll.is_some());
        assert!(
            replies
                .push(LoadResult {
                    accepted,
                    armed: false,
                    drives_launch: false,
                    buffer
                })
                .is_ok()
        );
        library.poll_load(&mut loads, &mut results);
        key(&mut library, &mut commands, KeyCode::Esc);
        assert!(matches!(library.focus, Focus::Playback));
        assert!(draw(&mut library, playing).contains("Lower A fader to 0 to load"));
        key(&mut library, &mut commands, KeyCode::Tab);
        assert!(matches!(library.focus, Focus::Results));
        assert_eq!(library.query, "c's 3rd ?");
        assert_eq!(library.selected, 1);
        assert!(draw(&mut library, playing).contains("Lower A fader to 0 to load"));

        key(&mut library, &mut commands, KeyCode::Char('2'));
        let (deck, mut buffer) = await_request(&mut library, &mut loads, &mut results);
        assert!(deck == Deck::B);
        assert_eq!(buffer, [[0.25, -0.25]; 2]);
        assert!(engine.load(deck, &mut buffer));
        assert_eq!(engine.channel_status()[1].fader, 0);
        assert_eq!(engine.track_positions()[1].encode(), 0);
        let positions = engine.track_positions();
        assert!(
            replies
                .push(LoadResult {
                    accepted: true,
                    armed: false,
                    drives_launch: false,
                    buffer: Vec::new()
                })
                .is_ok()
        );
        library.poll_load(&mut loads, &mut results);
        assert!(draw(&mut library, positions).contains("B Loaded 1s — BPM · C's 3rd ? Take.WAV"));

        let tap = |mixer: &mut Consumer<_>,
                   library: &mut Library,
                   commands: &mut Producer<_>,
                   engine: &mut breaking_hz::engine::Engine,
                   code| {
            key(library, commands, code);
            if let Ok(command) = mixer.pop() {
                engine.command(command);
            }
        };
        engine.command(Command::SetGrid(Deck::A, 120_000, 0));
        engine.command(Command::SetGrid(Deck::B, 120_000, 0));
        for character in ['q', 'e', 'o', 'l'] {
            tap(
                &mut mixer,
                &mut library,
                &mut commands,
                &mut engine,
                KeyCode::Char(character),
            );
        }
        assert_eq!(engine.channel_status().map(|status| status.fader), [90, 0]);
        assert_eq!(
            engine.channel_status().map(|status| status.bass_eq),
            [90, 90]
        );
        assert!(engine.track_positions()[1].armed);
        key(&mut library, &mut commands, KeyCode::Char('?'));
        let mut compact = Terminal::new(TestBackend::new(36, 12)).unwrap();
        let show = |library: &mut Library,
                    terminal: &mut Terminal<TestBackend>,
                    engine: &breaking_hz::engine::Engine| {
            terminal
                .draw(|frame| {
                    library.draw(
                        frame,
                        rate,
                        engine.track_positions(),
                        engine.channel_status(),
                    )
                })
                .unwrap();
            let buffer = terminal.backend().buffer();
            (0..buffer.area.height)
                .map(|y| {
                    (0..buffer.area.width)
                        .map(|x| buffer[(x, y)].symbol())
                        .collect::<String>()
                })
                .collect::<Vec<_>>()
                .join("\n")
        };
        let help = show(&mut library, &mut compact, &engine);
        assert!(help.contains("1 loads Deck A. 2 loads Deck B."));
        assert!(help.contains("Volume down         Q      U"));
        for code in [
            KeyCode::Char('w'),
            KeyCode::Char('k'),
            KeyCode::Char('i'),
            KeyCode::Tab,
        ] {
            key(&mut library, &mut commands, code);
        }
        assert!(mixer.pop().is_err(), "help must consume mixer input");
        for _ in 0..30 {
            key(&mut library, &mut commands, KeyCode::Down);
        }
        assert!(show(&mut library, &mut compact, &engine).contains("Recover a blocked load"));
        compact.backend_mut().resize(30, 8);
        assert!(show(&mut library, &mut compact, &engine).contains("Esc Back"));
        compact.backend_mut().resize(48, 36);
        assert!(show(&mut library, &mut compact, &engine).contains("Recover a blocked load"));
        assert!(library.help_scroll.is_some());

        tap(
            &mut mixer,
            &mut library,
            &mut commands,
            &mut engine,
            KeyCode::Char('r'),
        );
        assert_eq!(engine.channel_status()[0].bass_eq, 90);
        let mut crossing = [0.0; 2];
        engine.render_stereo(rate as usize * 2 + 1, |sample| crossing = sample);
        assert_eq!(engine.track_positions()[1].cursor, 1);
        assert!(engine.track_positions()[1].playing);
        let expected = 0.25_f32 * 0.9 * 0.9 * 0.5;
        assert!(
            (crossing[0] - expected).abs() < 1e-6,
            "muted launch sample: {crossing:?}"
        );
        key(&mut library, &mut commands, KeyCode::Char('?'));
        assert!(matches!(library.focus, Focus::Playback));
        let screen = show(&mut library, &mut compact, &engine);
        assert!(screen.contains("A Ref"));
        assert!(screen.contains("B Synced"));
        assert!(screen.contains("120 BPM"));
        assert!(screen.contains("G/H ±"));
        assert!(screen.contains("[/] ±"));
        tap(
            &mut mixer,
            &mut library,
            &mut commands,
            &mut engine,
            KeyCode::Char('i'),
        );
        assert_eq!(engine.channel_status()[1].fader, 10);
        key(&mut library, &mut commands, KeyCode::Tab);
        assert!(matches!(library.focus, Focus::Results));
        assert_eq!(library.selected, 1);
        assert_eq!(library.query, "c's 3rd ?");
        key(&mut library, &mut commands, KeyCode::Char(';'));
        key(&mut library, &mut commands, KeyCode::Char('?'));
        assert!(matches!(&library.focus, Focus::Grid(Deck::B, value, true) if value == "?"));
        assert!(library.help_scroll.is_none());
        key(&mut library, &mut commands, KeyCode::Esc);
        assert!(matches!(library.focus, Focus::Results));
        key(&mut library, &mut commands, KeyCode::Char('?'));
        assert!(library.key(
            KeyEvent::new(KeyCode::Char('c'), KeyModifiers::CONTROL),
            rate,
            &mut commands
        ));
        key(&mut library, &mut commands, KeyCode::Esc);

        key(&mut library, &mut commands, KeyCode::Char('/'));
        for _ in 0..9 {
            key(&mut library, &mut commands, KeyCode::Backspace);
        }
        for character in "bad".chars() {
            key(&mut library, &mut commands, KeyCode::Char(character));
        }
        key(&mut library, &mut commands, KeyCode::Enter);
        key(&mut library, &mut commands, KeyCode::Char('1'));
        let deadline = std::time::Instant::now() + Duration::from_secs(2);
        while library.loading.is_some() {
            library.poll_load(&mut loads, &mut results);
            assert!(std::time::Instant::now() < deadline);
            std::thread::sleep(Duration::from_millis(1));
        }
        assert!(requests.pop().is_err());
        let screen = draw(&mut library, playing);
        assert!(screen.contains("A load failed"));
        assert!(screen.contains("B Playing 1s — BPM · C's 3rd ? Take.WAV"));
    }
}
