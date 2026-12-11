use std::error::Error;
use std::path::PathBuf;
use std::sync::atomic::Ordering::{Acquire, Relaxed};
use std::sync::mpsc::{self, Receiver, TryRecvError};
use std::time::Duration;

use breaking_hz::engine::{ChannelStatus, Command, Deck, Step};
use breaking_hz::local::{BeatGrid, LaunchCue, Stereo, TrackPosition, TransportNotice, decode_wav};
use crossterm::event::{self, Event, KeyCode, KeyEvent, KeyEventKind, KeyModifiers};
use ratatui::layout::{Constraint, Layout};
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, Paragraph};
use ratatui::{DefaultTerminal, Frame};
use rtrb::{Consumer, Producer};

use crate::local_wave::LocalWave;
use crate::prep::{Prep, record_directory, record_path};
use crate::ui::mixer_line;
use crate::{AudioState, LoadRequest, LoadResult};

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
    (Action::Grid, "Prep", ['F', ';']),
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

fn format_bpm(bpm: u32) -> String {
    (f64::from(bpm) / 1000.0).to_string()
}

struct TrackView {
    name: String,
    length: usize,
    wave: LocalWave,
    prep: Option<Prep>,
    saved_prep: Option<Prep>,
    suggestion: Option<u32>,
    record: Option<PathBuf>,
    read_notice: String,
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
    Prep(PrepView),
}

struct PrepView {
    deck: Deck,
    from_results: bool,
    input: Option<String>,
    input_anchor: f64,
    metronome: bool,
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
    positions: [TrackPosition; 2],
    record_directory: Option<PathBuf>,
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
            positions: Default::default(),
            record_directory: record_directory(),
        })
    }

    pub fn run(
        mut self,
        terminal: &mut DefaultTerminal,
        rate: u32,
        audio: &AudioState,
        mut commands: Producer<Command>,
        mut loads: Producer<LoadRequest>,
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
            self.poll_load(rate, &mut loads, &mut results);
            if let Some(message) = TransportNotice::message(audio.transport_notice.swap(0, Relaxed))
            {
                self.notice = message.into();
            }
            audio.snapshot.load(Acquire);
            let positions = audio
                .tracks
                .each_ref()
                .map(|slot| TrackPosition::decode(slot.load(Relaxed)));
            self.positions = positions;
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
            Focus::Prep(_) => {
                self.prep_key(key.code, rate, commands);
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
                } else if self.tracks[deck as usize].is_some() {
                    self.focus = Focus::Prep(PrepView {
                        deck,
                        from_results: matches!(self.focus, Focus::Results),
                        input: None,
                        input_anchor: 0.0,
                        metronome: false,
                    });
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

    fn prep_key(&mut self, code: KeyCode, rate: u32, commands: &mut Producer<Command>) {
        let Focus::Prep(view) = &mut self.focus else {
            return;
        };
        let deck = view.deck;
        let index = deck as usize;
        let track = self.tracks[index].as_mut().expect("prep needs a track");
        let cursor = self.positions[index].cursor.min(track.length - 1);
        let seconds = cursor as f64 / f64::from(rate);
        if let Some(input) = &mut view.input {
            match code {
                KeyCode::Esc => view.input = None,
                KeyCode::Backspace => {
                    input.pop();
                }
                KeyCode::Char(c) => input.push(c),
                KeyCode::Enter => {
                    let mut fields = input.split_whitespace();
                    let bpm = fields.next().and_then(|v| v.parse::<f64>().ok());
                    let anchor = fields
                        .next()
                        .map_or(Some(view.input_anchor), |v| v.parse().ok());
                    match (bpm, anchor, fields.next()) {
                        (Some(bpm), Some(anchor), None) if (20.0..=400.0).contains(&bpm) => {
                            let prep = Prep {
                                bpm: (bpm * 1000.0).round() as u32,
                                anchor,
                                cue: track.prep.and_then(|p| p.cue),
                            };
                            if Self::apply_prep(track, deck, prep, rate, commands, &mut self.notice)
                            {
                                view.input = None;
                            }
                        }
                        _ => self.notice = "Enter BPM 20–400 [grid seconds]".into(),
                    }
                }
                _ => {}
            }
            return;
        }

        let mut edit = track.prep;
        let command = match code {
            KeyCode::Esc => {
                if view.metronome && commands.push(Command::Metronome(None)).is_err() {
                    self.notice = "Audio busy. Press Esc again.".into();
                } else {
                    self.focus = if view.from_results {
                        Focus::Results
                    } else {
                        Focus::Playback
                    };
                }
                return;
            }
            KeyCode::Char('?') => {
                if view.metronome && commands.push(Command::Metronome(None)).is_err() {
                    self.notice = "Audio busy. Press ? again.".into();
                } else {
                    view.metronome = false;
                    self.help_scroll = Some(0);
                }
                return;
            }
            KeyCode::Char('t' | 'T' | 'g' | 'G') if edit.is_none() => {
                view.input_anchor = seconds;
                view.input = Some(track.suggestion.map_or_else(String::new, format_bpm));
                return;
            }
            KeyCode::Char('t' | 'T') => {
                view.input_anchor = track.prep.unwrap().anchor;
                view.input = Some(String::new());
                return;
            }
            KeyCode::Char('b' | 'B') => {
                if let Some(bpm) = track.suggestion {
                    view.input_anchor = track.prep.map_or(seconds, |prep| prep.anchor);
                    view.input = Some(format_bpm(bpm));
                } else {
                    self.notice = "BPM undetermined. Press T".into();
                }
                return;
            }
            KeyCode::Char('m' | 'M') => {
                if track.prep.is_none() {
                    self.notice = "Set Grid Start or BPM first".into();
                } else if commands
                    .push(Command::Metronome((!view.metronome).then_some(deck)))
                    .is_ok()
                {
                    view.metronome = !view.metronome;
                } else {
                    self.notice = "Audio busy. Try again.".into();
                }
                return;
            }
            KeyCode::Char(' ') => Some(Command::PrepTransport(deck, None)),
            KeyCode::Char('+' | '=') => Some(Command::Fader(deck, Step::Up)),
            KeyCode::Char('-') => Some(Command::Fader(deck, Step::Down)),
            KeyCode::Left
            | KeyCode::Right
            | KeyCode::Up
            | KeyCode::Down
            | KeyCode::PageUp
            | KeyCode::PageDown
            | KeyCode::Home
            | KeyCode::End => {
                let step = (rate / 100) as usize;
                let frame = match code {
                    KeyCode::Left => cursor.saturating_sub(step),
                    KeyCode::Right => cursor + step,
                    KeyCode::Up => cursor + rate as usize,
                    KeyCode::Down => cursor.saturating_sub(rate as usize),
                    KeyCode::PageUp => cursor + 10 * rate as usize,
                    KeyCode::PageDown => cursor.saturating_sub(10 * rate as usize),
                    KeyCode::Home => 0,
                    _ => track.length - 1,
                };
                Some(Command::PrepTransport(deck, Some(frame)))
            }
            KeyCode::Char('g' | 'G') => {
                edit.as_mut().unwrap().anchor = seconds;
                None
            }
            KeyCode::Char(',' | '.' | '[' | ']') => {
                let Some(prep) = &mut edit else {
                    self.notice = "T Enter BPM first".into();
                    return;
                };
                prep.anchor += match code {
                    KeyCode::Char(',') => -0.01,
                    KeyCode::Char('.') => 0.01,
                    KeyCode::Char('[') => -prep.bar_seconds() / 4.0,
                    _ => prep.bar_seconds() / 4.0,
                };
                None
            }
            KeyCode::Char('c' | 'C') => {
                let Some(prep) = &mut edit else {
                    self.notice = "T Enter BPM first".into();
                    return;
                };
                if cursor < Prep::frame(prep.anchor, rate) {
                    self.notice = "Seek to a bar at/after Grid Start".into();
                    return;
                }
                let bar = ((seconds - prep.anchor) / prep.bar_seconds())
                    .round()
                    .max(0.0);
                prep.cue = Some(prep.anchor + bar * prep.bar_seconds());
                if !prep
                    .engine(rate, track.length)
                    .is_some_and(|grid| matches!(grid.cue, LaunchCue::Bar(_)))
                {
                    self.notice = "Bar outside track. Seek earlier.".into();
                    return;
                }
                None
            }
            KeyCode::Char('x' | 'X') if track.prep.is_some() => {
                edit.as_mut().unwrap().cue = None;
                None
            }
            KeyCode::Char('y' | 'Y') if track.prep.is_some() => {
                if track.prep == track.saved_prep {
                    self.notice = "No unsaved prep changes".into();
                    return;
                }
                None
            }
            _ => return,
        };
        if let Some(command) = command {
            if commands.push(command).is_err() {
                self.notice = "Audio busy. Try again.".into();
            }
        } else if let Some(prep) = edit {
            Self::apply_prep(track, deck, prep, rate, commands, &mut self.notice);
        }
    }

    fn apply_prep(
        track: &mut TrackView,
        deck: Deck,
        prep: Prep,
        rate: u32,
        commands: &mut Producer<Command>,
        notice: &mut String,
    ) -> bool {
        let Some(grid) = prep.engine(rate, track.length) else {
            *notice = "Grid outside track or BPM range".into();
            return false;
        };
        let current = track
            .record
            .as_deref()
            .and_then(|path| match Prep::read(path) {
                Ok(prep) => Some(prep),
                Err(error) if error.kind() == std::io::ErrorKind::InvalidData => Some(None),
                Err(_) => None,
            });
        if current.is_some_and(|current| current != track.saved_prep) {
            *notice = "Prep changed. Reload this track".into();
            return false;
        }
        if commands.push(Command::Prepare(deck, grid)).is_err() {
            *notice = "Audio busy. Try again.".into();
            return false;
        }
        track.prep = Some(prep);
        let saved = current.is_some()
            && track
                .record
                .as_deref()
                .is_some_and(|path| prep.save(path).is_ok());
        if saved {
            track.saved_prep = Some(prep);
        }
        *notice = if !saved {
            "Save failed. Check folder. Y retry"
        } else if grid.cue == LaunchCue::Incompatible {
            "Cue off grid. Seek and press C"
        } else {
            "Prep saved"
        }
        .into();
        true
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
        let directory = self.record_directory.clone();
        let (sender, receiver) = mpsc::channel();
        let worker = std::thread::Builder::new().spawn(move || {
            let prepared = std::fs::read(path).and_then(|bytes| {
                let samples = decode_wav(&bytes, rate)?;
                let record = directory
                    .as_deref()
                    .map(|directory| record_path(directory, &bytes));
                let mut read_notice = String::new();
                let saved_prep = record.as_deref().and_then(|path| match Prep::read(path) {
                    Ok(prep) => prep,
                    _ => {
                        read_notice = "Saved prep unreadable. Open Prep".into();
                        None
                    }
                });
                let prep = saved_prep.filter(|prep| prep.engine(rate, samples.len()).is_some());
                if prep != saved_prep {
                    read_notice = "Saved prep unreadable. Open Prep".into();
                }
                Ok(Prepared {
                    view: TrackView {
                        name: worker_name,
                        length: samples.len(),
                        wave: LocalWave::new(&samples, rate),
                        prep,
                        saved_prep,
                        suggestion: crate::tempo::estimate(&samples, rate),
                        record,
                        read_notice,
                    },
                    samples,
                })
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
        rate: u32,
        loads: &mut Producer<LoadRequest>,
        results: &mut Consumer<LoadResult>,
    ) {
        let Some(mut load) = self.loading.take() else {
            return;
        };
        let failure = match load.stage {
            LoadStage::Decoding(ref receiver) => match receiver.try_recv() {
                Ok(Ok(prepared)) => {
                    let grid = prepared
                        .view
                        .prep
                        .and_then(|prep| prep.engine(rate, prepared.view.length));
                    if loads.push((load.deck, prepared.samples, grid)).is_ok() {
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
                        self.notice = if view.read_notice.is_empty() {
                            format!("{} loaded {}", deck_name(load.deck), load.name)
                        } else {
                            view.read_notice.clone()
                        };
                        self.tracks[load.deck as usize] = Some(view);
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

    fn draw_prep(&self, frame: &mut Frame, view: &PrepView, rate: u32, position: TrackPosition) {
        let area = frame.area();
        let track = self.tracks[view.deck as usize]
            .as_ref()
            .expect("prep track");
        let color = [Color::Cyan, Color::Magenta][view.deck as usize];
        let grid = track
            .prep
            .map(|prep| BeatGrid::new(rate, prep.bpm, Prep::frame(prep.anchor, rate)));
        let anchor = track
            .prep
            .map_or("unset".into(), |prep| format!("{:.3}s", prep.anchor));
        let cue = track
            .prep
            .and_then(|prep| prep.cue)
            .map_or("unset".into(), |cue| {
                let incompatible = track
                    .prep
                    .and_then(|prep| prep.engine(rate, track.length))
                    .is_some_and(|grid| grid.cue == LaunchCue::Incompatible);
                format!(
                    "{cue:.3}s{}",
                    if incompatible { " off grid: C" } else { "" }
                )
            });
        let grid_line = match track.prep {
            Some(prep) => format!("Grid Start {anchor} · BPM {}", format_bpm(prep.bpm)),
            None => match track.suggestion {
                Some(bpm) => format!("Grid unset · Suggested BPM {}", format_bpm(bpm)),
                None => "BPM undetermined · T Enter manually".into(),
            },
        };
        let mut lines = vec![
            Line::from(format!("{} Prep · {}", deck_name(view.deck), track.name)),
            Line::from(grid_line),
            Line::from(format!("Launch Cue {cue}")),
            Line::from(format!(
                "Metronome {} · {:.3}s {}",
                if view.metronome { "On" } else { "Off" },
                position.source_frame() / f64::from(rate),
                if position.playing { "▶" } else { "■" }
            )),
        ];
        lines.extend(track.wave.detail(
            area.width,
            f64::from(rate),
            track.length,
            position.source_frame(),
            grid.as_ref(),
            color,
        ));
        lines.push(
            track
                .wave
                .overview(area.width, track.length, position.cursor, color),
        );
        if let Some(input) = &view.input {
            lines.push(Line::from(input_line(
                "BPM [seconds] > ",
                input,
                area.width,
            )));
            lines.push(Line::from(format!(
                "Default {:.3}s · Enter Save · Esc",
                view.input_anchor
            )));
        } else {
            lines.push(Line::from("←→↑↓ Seek   Space Play/Pause   +/-"));
            lines.push(Line::from("G Grid Start   T BPM   M Click"));
            let cue_keys = match (track.prep, track.suggestion) {
                (Some(prep), Some(bpm)) if prep.bpm != bpm => {
                    format!("C Cue X Clear B Use {} BPM ?", format_bpm(bpm))
                }
                _ => "C Set Cue   X Clear   ? Help".into(),
            };
            lines.push(Line::from(cue_keys));
            lines.push(Line::from("Esc Back   , . / [ ] Move Grid"));
        }
        lines.push(Line::from(self.notice.as_str()));
        frame.render_widget(Paragraph::new(lines), area);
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
            "Prepare a loaded track".into(),
            format!("{a_grid} opens A. {b_grid} opens B."),
            "←/→ seek 10 ms. ↑/↓ seek 1 s.".into(),
            "PgUp/PgDn seek 10 s. Home/End jump.".into(),
            "Space plays/pauses. +/- set level.".into(),
            "T BPM [seconds]. Enter confirms.".into(),
            "B opens the detected BPM for review.".into(),
            "G sets Grid Start here. Confirm BPM.".into(),
            ",/. move grid 10 ms. [/] move 1 beat".into(),
            "C selects the nearest trusted bar.".into(),
            "X clears the cue. Y retries save.".into(),
            "M toggles the click. Esc exits.".into(),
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

        if let Focus::Prep(view) = &self.focus {
            self.draw_prep(frame, view, rate, positions[view.deck as usize]);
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
            Focus::Prep(_) => unreachable!(),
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
                let native_bpm = track.prep.map_or(0, |prep| prep.bpm);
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
                    .prep
                    .map(|prep| BeatGrid::new(rate, prep.bpm, Prep::frame(prep.anchor, rate)));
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
        let make_track = |name: &str, grid: Option<(u32, usize)>| TrackView {
            name: name.into(),
            length: samples.len(),
            wave: LocalWave::new(&samples, rate),
            prep: grid.map(|(bpm, anchor)| Prep {
                bpm,
                anchor: anchor as f64 / f64::from(rate),
                cue: None,
            }),
            saved_prep: None,
            suggestion: None,
            record: None,
            read_notice: String::new(),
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
            positions: Default::default(),
            record_directory: None,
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

        library.tracks[1].as_mut().unwrap().prep = Some(Prep {
            bpm: 180_000,
            anchor: downbeat as f64 / f64::from(rate),
            cue: None,
        });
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

    struct RemoveFolder(PathBuf);
    impl Drop for RemoveFolder {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    fn wav_header(length: u32) -> Vec<u8> {
        let mut wav = b"RIFF".to_vec();
        wav.extend((36 + length).to_le_bytes());
        wav.extend(b"WAVEfmt \x10\0\0\0\x01\0\x02\0");
        wav.extend(8_000_u32.to_le_bytes());
        wav.extend(32_000_u32.to_le_bytes());
        wav.extend(b"\x04\0\x10\0data");
        wav.extend(length.to_le_bytes());
        wav
    }
    fn install(
        library: &mut Library,
        engine: &mut breaking_hz::engine::Engine,
        deck: Deck,
        rate: u32,
    ) -> bool {
        install_while(library, engine, deck, rate, |_| {})
    }
    fn install_while(
        library: &mut Library,
        engine: &mut breaking_hz::engine::Engine,
        deck: Deck,
        rate: u32,
        mut render: impl FnMut(&mut breaking_hz::engine::Engine),
    ) -> bool {
        let (mut loads, mut requests) = RingBuffer::new(1);
        let (mut replies, mut results) = RingBuffer::new(1);
        library.begin_load(deck, rate);
        let deadline = std::time::Instant::now() + Duration::from_secs(2);
        let (deck, mut samples, grid) = loop {
            render(engine);
            library.poll_load(rate, &mut loads, &mut results);
            if let Ok(request) = requests.pop() {
                break request;
            }
            assert!(std::time::Instant::now() < deadline);
            std::thread::sleep(Duration::from_millis(1));
        };
        let accepted = engine.load_prepared(deck, &mut samples, grid);
        assert!(
            replies
                .push(LoadResult {
                    accepted,
                    armed: false,
                    drives_launch: false,
                    buffer: samples,
                })
                .is_ok()
        );
        library.poll_load(rate, &mut loads, &mut results);
        accepted
    }
    #[test]
    fn suggestion_needs_confirmation_and_saved_grid_wins_on_both_decks() {
        use breaking_hz::engine::{Engine, Grid};
        let folder = std::env::temp_dir().join(format!("breaking-hz-tempo-{}", std::process::id()));
        std::fs::create_dir(&folder).unwrap();
        let _cleanup = RemoveFolder(folder.clone());
        let state = folder.join("state");
        let rate = 8000;
        let mut audio = vec![[0.0; 2]; 8000 * 6];
        audio.extend(crate::tempo::rhythm(8000, 18, 125.35));
        let mut wav = wav_header(audio.len() as u32 * 4);
        for sample in audio.into_iter().flatten() {
            wav.extend(((sample * 32767.0) as i16).to_le_bytes());
        }
        std::fs::write(folder.join("Pulse.wav"), &wav).unwrap();
        let mut library = Library::open(folder).unwrap();
        library.record_directory = Some(state.clone());
        let mut engine = Engine::local(Grid::new(rate));
        let mut outgoing = vec![[0.25; 2]; 8000 * 8];
        assert!(engine.load(Deck::A, &mut outgoing));
        engine.command(Command::SetGrid(Deck::A, 100_000, 0));
        engine.command(Command::Play(Deck::A));
        assert!(install_while(
            &mut library,
            &mut engine,
            Deck::B,
            rate,
            |engine| {
                engine.render_stereo(64, |frame| assert_eq!(frame, [0.125; 2]));
            }
        ));
        engine.render_stereo(64, |frame| assert_eq!(frame, [0.125; 2]));
        engine.command(Command::Arm(Deck::B));
        library.positions = engine.track_positions();
        assert!(!library.positions[1].armed);
        assert_eq!(library.positions[1].bpm_milli, 0);
        let suggestion = library.tracks[1].as_ref().unwrap().suggestion.unwrap();
        assert!(suggestion.abs_diff(125_350) <= 300, "{suggestion}");
        let (mut commands, mut receive) = RingBuffer::new(4);
        let mut press = |library: &mut Library, code| {
            library.key(KeyEvent::new(code, KeyModifiers::NONE), rate, &mut commands);
        };
        press(&mut library, KeyCode::Char(';'));
        let screen = |library: &mut Library| {
            let mut terminal = Terminal::new(TestBackend::new(36, 12)).unwrap();
            terminal
                .draw(|frame| {
                    library.draw(
                        frame,
                        rate,
                        library.positions,
                        [ChannelStatus::default(); 2],
                    )
                })
                .unwrap();
            terminal
                .backend()
                .buffer()
                .content
                .iter()
                .map(|cell| cell.symbol())
                .collect::<String>()
        };
        assert!(
            screen(&mut library).contains(&format!("Suggested BPM {}", format_bpm(suggestion)))
        );
        press(&mut library, KeyCode::Up);
        engine.command(receive.pop().unwrap());
        library.positions = engine.track_positions();
        press(&mut library, KeyCode::Char('t'));
        assert!(
            screen(&mut library).contains(&format!("BPM [seconds] > {}", format_bpm(suggestion)))
        );
        press(&mut library, KeyCode::Esc);
        assert!(receive.pop().is_err());
        assert!(!state.exists());
        press(&mut library, KeyCode::Char('g'));
        press(&mut library, KeyCode::Enter);
        engine.command(receive.pop().unwrap());
        assert_eq!(engine.track_positions()[1].bpm_milli, suggestion);
        let path = record_path(&state, &wav);
        assert_eq!(Prep::read(&path).unwrap().unwrap().anchor, 1.0);
        let saved = Prep {
            bpm: 112_500,
            anchor: 0.5,
            cue: Some(0.5 + 240.0 / 112.5),
        };
        saved.save(&path).unwrap();
        let mut engine = Engine::local(Grid::new(rate));
        for deck in [Deck::A, Deck::B] {
            assert!(install(&mut library, &mut engine, deck, rate));
            let track = library.tracks[deck as usize].as_ref().unwrap();
            assert_eq!(track.suggestion, Some(suggestion));
            assert!(track.prep == Some(saved));
            assert_eq!(engine.track_positions()[deck as usize].bpm_milli, saved.bpm);
        }
        press(&mut library, KeyCode::Char(';'));
        let prep_screen = screen(&mut library);
        assert!(prep_screen.contains("Grid Start 0.500s · BPM 112.5"));
        assert!(prep_screen.contains("X Clear"));
        assert!(prep_screen.contains(&format!("B Use {} BPM", format_bpm(suggestion))));
        press(&mut library, KeyCode::Char('b'));
        assert!(
            screen(&mut library).contains(&format!("BPM [seconds] > {}", format_bpm(suggestion)))
        );
        press(&mut library, KeyCode::Esc);
        assert!(receive.pop().is_err());
        assert!(Prep::read(&path).unwrap() == Some(saved));
        press(&mut library, KeyCode::Char('b'));
        press(&mut library, KeyCode::Enter);
        engine.command(receive.pop().unwrap());
        assert_eq!(engine.track_positions()[1].bpm_milli, suggestion);
        let updated = Prep::read(&path).unwrap().unwrap();
        assert_eq!((updated.anchor, updated.cue), (saved.anchor, saved.cue));
    }

    #[test]
    fn prep_restores_after_restart_and_rename_at_a_new_device_rate() {
        use breaking_hz::engine::{Engine, Grid};

        let folder = std::env::temp_dir().join(format!("breaking-hz-prep-{}", std::process::id()));
        std::fs::create_dir(&folder).unwrap();
        let _cleanup = RemoveFolder(folder.clone());
        let state = folder.join("state");
        let length = 8_000_u32 * 12 * 4;
        let mut wav = wav_header(length);
        wav.resize(44 + length as usize, 0);
        let kick_seconds = [4, 6, 8];
        for second in kick_seconds {
            let frame = 44 + second * 8_000 * 4;
            wav[frame..frame + 4].copy_from_slice(&[0, 64, 0, 64]);
        }
        let path = folder.join("Original.wav");
        std::fs::write(&path, &wav).unwrap();

        let mut library = Library::open(folder.clone()).unwrap();
        library.record_directory = Some(state.clone());
        let (mut commands, mut receive) = RingBuffer::new(4);
        let mut engine = Engine::local(Grid::new(8_000));
        assert!(install(&mut library, &mut engine, Deck::A, 8_000));
        let press = |library: &mut Library, commands: &mut Producer<_>, code| {
            library.key(KeyEvent::new(code, KeyModifiers::NONE), 8_000, commands);
        };
        press(&mut library, &mut commands, KeyCode::Char('f'));
        for _ in 0..4 {
            press(&mut library, &mut commands, KeyCode::Up);
            engine.command(receive.pop().unwrap());
            library.positions = engine.track_positions();
        }
        assert_eq!(library.positions[0].cursor, 32_000);
        let mut compact = Terminal::new(TestBackend::new(36, 12)).unwrap();
        compact
            .draw(|frame| library.draw(frame, 8000, library.positions, engine.channel_status()))
            .unwrap();
        let buffer = compact.backend().buffer();
        let status: String = (0..36).map(|x| buffer[(x, 1)].symbol()).collect();
        assert!(status.contains("BPM undetermined · T Enter manually"));
        press(&mut library, &mut commands, KeyCode::Char(']'));
        assert!(receive.pop().is_err());
        press(&mut library, &mut commands, KeyCode::Char('g'));
        assert!(receive.pop().is_err());
        for c in "120".chars() {
            press(&mut library, &mut commands, KeyCode::Char(c));
        }
        press(&mut library, &mut commands, KeyCode::Enter);
        engine.command(receive.pop().unwrap());
        assert!(install(&mut library, &mut engine, Deck::B, 8_000));
        press(&mut library, &mut commands, KeyCode::Char('f'));
        library.positions[0].cursor = 48_000;
        press(&mut library, &mut commands, KeyCode::Char('c'));
        engine.command(receive.pop().unwrap());
        library.positions[0].cursor = 64_000;
        press(&mut library, &mut commands, KeyCode::Char('c'));
        engine.command(receive.pop().unwrap());
        press(&mut library, &mut commands, KeyCode::Char('m'));
        assert!(matches!(
            receive.pop(),
            Ok(Command::Metronome(Some(Deck::A)))
        ));
        let mut terminal = Terminal::new(TestBackend::new(36, 12)).unwrap();
        terminal
            .draw(|frame| library.draw(frame, 8_000, library.positions, engine.channel_status()))
            .unwrap();
        let buffer = terminal.backend().buffer();
        let row = |y| (0..36).map(|x| buffer[(x, y)].symbol()).collect::<String>();
        assert!(row(0).contains("A Prep"));
        assert!(row(1).contains("Grid Start 4.000s"));
        assert!(row(2).contains("Launch Cue 8.000s"));
        assert!(row(3).contains("Metronome On"));
        assert!(row(4).contains('▄'));
        press(&mut library, &mut commands, KeyCode::Esc);
        assert!(matches!(receive.pop(), Ok(Command::Metronome(None))));
        press(&mut library, &mut commands, KeyCode::Char(';'));
        library.positions[1].cursor = 48_000;
        press(&mut library, &mut commands, KeyCode::Char('c'));
        assert_eq!(library.notice, "Prep changed. Reload this track");
        assert!(receive.pop().is_err());
        press(&mut library, &mut commands, KeyCode::Char('y'));
        assert_eq!(library.notice, "No unsaved prep changes");
        assert!(receive.pop().is_err());
        drop(library);

        let renamed = folder.join("Renamed.wav");
        std::fs::rename(path, &renamed).unwrap();
        let rate = 16_000;
        let mut library = Library::open(folder.clone()).unwrap();
        library.record_directory = Some(state.clone());
        let mut engine = Engine::local(Grid::new(rate));
        let mut outgoing = vec![[0.25; 2]; rate as usize * 8];
        assert!(engine.load(Deck::A, &mut outgoing));
        engine.command(Command::SetGrid(Deck::A, 120_000, 0));
        engine.command(Command::Play(Deck::A));
        assert!(!install(&mut library, &mut engine, Deck::A, rate));
        assert_eq!(engine.track_positions()[0].bpm_milli, 120_000);
        assert!(install(&mut library, &mut engine, Deck::B, rate));
        let restored = library.tracks[1].as_ref().unwrap().prep.unwrap();
        assert_eq!((restored.anchor, restored.cue), (4.0, Some(8.0)));
        engine.command(Command::Prepare(
            Deck::B,
            Prep {
                anchor: 5.0,
                ..restored
            }
            .engine(rate, rate as usize * 12)
            .unwrap(),
        ));
        engine.command(Command::Arm(Deck::B));
        assert!(!engine.track_positions()[1].armed);
        assert!(engine.track_positions()[0].playing);
        engine.command(Command::Prepare(
            Deck::B,
            restored.engine(rate, rate as usize * 12).unwrap(),
        ));
        engine.command(Command::Arm(Deck::B));
        assert!(engine.track_positions()[1].armed);
        engine.command(Command::PrepTransport(Deck::A, Some(rate as usize)));
        assert_eq!(engine.track_positions()[0].cursor, 0);
        for _ in 0..10 {
            engine.command(Command::Fader(Deck::B, Step::Up));
        }
        engine.render_stereo(rate as usize * 2, |sample| assert_eq!(sample, [0.125; 2]));
        engine.render_stereo(1, |sample| assert_eq!(sample, [0.375; 2]));
        assert_eq!(engine.track_positions()[1].cursor, rate as usize * 8 + 1);
        let original = std::fs::read(renamed).unwrap();
        assert_eq!(original.len(), wav.len(), "WAV length changed");
        assert_eq!(
            original
                .iter()
                .zip(&wav)
                .enumerate()
                .find(|(_, (actual, expected))| actual != expected),
            None,
            "WAV contents changed (byte offset, actual, expected)"
        );

        let record = record_path(&state, &wav);
        let explicit_zero = Prep {
            bpm: 120_000,
            anchor: 0.0,
            cue: Some(0.0),
        };
        explicit_zero.save(&record).unwrap();
        assert_eq!(Prep::read(&record).unwrap().unwrap().cue, Some(0.0));
        assert!(matches!(
            explicit_zero.engine(rate, rate as usize * 12).unwrap().cue,
            LaunchCue::Bar(0)
        ));

        std::fs::remove_file(&record).unwrap();
        std::fs::create_dir(&record).unwrap(); // Blocks both record reading and its atomic replacement.
        let mut library = Library::open(folder).unwrap();
        library.record_directory = Some(state);
        let mut engine = Engine::local(Grid::new(8_000));
        assert!(install(&mut library, &mut engine, Deck::A, 8_000));
        assert!(library.notice.contains("Saved prep unreadable"));
        assert_eq!(engine.track_positions()[0].bpm_milli, 0);
        press(&mut library, &mut commands, KeyCode::Char('f'));
        press(&mut library, &mut commands, KeyCode::Char('g'));
        assert!(receive.pop().is_err());
        for c in "120".chars() {
            press(&mut library, &mut commands, KeyCode::Char(c));
        }
        press(&mut library, &mut commands, KeyCode::Enter);
        assert!(library.notice.contains("Y retry"));
        engine.command(receive.pop().unwrap());
        press(&mut library, &mut commands, KeyCode::Char(' '));
        engine.command(receive.pop().unwrap());
        assert!(engine.track_positions()[0].playing);
    }

    #[test]
    fn search_keeps_literal_digits_and_spaces_and_loads_from_result_focus() {
        let folder =
            std::env::temp_dir().join(format!("breaking-hz-browser-{}", std::process::id()));
        std::fs::create_dir(&folder).unwrap();
        let _cleanup = RemoveFolder(folder.clone());
        let wav = b"RIFF\x28\0\0\0WAVEfmt \x10\0\0\0\x01\0\x02\0\x44\xac\0\0\x10\xb1\x02\0\x04\0\x10\0data\x04\0\0\0\0\x20\0\xe0";
        std::fs::write(folder.join("B Bass.wav"), wav).unwrap();
        std::fs::write(folder.join("C's 3rd ? Alt.wav"), wav).unwrap();
        std::fs::write(folder.join("C's 3rd ? Take.WAV"), wav).unwrap();
        std::fs::write(folder.join("Bad.wav"), b"broken").unwrap();
        std::fs::write(folder.join("Ignored.txt"), wav).unwrap();

        let mut library = Library::open(folder).unwrap();
        library.record_directory = None;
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
                    library.poll_load(rate, loads, results);
                    if let Ok(request) = requests.pop() {
                        return request;
                    }
                    assert!(std::time::Instant::now() < deadline);
                    std::thread::sleep(Duration::from_millis(1));
                }
            };
        let (deck, mut buffer, prep) = await_request(&mut library, &mut loads, &mut results);
        let mut engine = breaking_hz::engine::Engine::local(breaking_hz::engine::Grid::new(rate));
        let mut outgoing = vec![[0.25; 2]; rate as usize * 3];
        library.tracks[0] = Some(TrackView {
            name: "Outgoing.wav".into(),
            length: outgoing.len(),
            wave: LocalWave::new(&outgoing, rate),
            prep: Some(Prep {
                bpm: 120_000,
                anchor: 0.0,
                cue: None,
            }),
            saved_prep: None,
            suggestion: None,
            record: None,
            read_notice: String::new(),
        });
        assert!(engine.load(Deck::A, &mut outgoing));
        engine.command(Command::Play(Deck::A));
        let accepted = engine.load_prepared(deck, &mut buffer, prep);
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
        library.poll_load(rate, &mut loads, &mut results);
        key(&mut library, &mut commands, KeyCode::Esc);
        assert!(matches!(library.focus, Focus::Playback));
        assert!(draw(&mut library, playing).contains("Lower A fader to 0 to load"));
        key(&mut library, &mut commands, KeyCode::Tab);
        assert!(matches!(library.focus, Focus::Results));
        assert_eq!(library.query, "c's 3rd ?");
        assert_eq!(library.selected, 1);
        assert!(draw(&mut library, playing).contains("Lower A fader to 0 to load"));

        key(&mut library, &mut commands, KeyCode::Char('2'));
        let (deck, mut buffer, prep) = await_request(&mut library, &mut loads, &mut results);
        assert!(deck == Deck::B);
        assert_eq!(buffer, [[0.25, -0.25]; 2]);
        assert!(engine.load_prepared(deck, &mut buffer, prep));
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
        library.poll_load(rate, &mut loads, &mut results);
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
        key(&mut library, &mut commands, KeyCode::Char('t'));
        key(&mut library, &mut commands, KeyCode::Char('?'));
        assert!(
            matches!(&library.focus, Focus::Prep(PrepView { deck: Deck::B, input: Some(value), from_results: true, .. }) if value == "?")
        );
        key(&mut library, &mut commands, KeyCode::Esc);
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
            library.poll_load(rate, &mut loads, &mut results);
            assert!(std::time::Instant::now() < deadline);
            std::thread::sleep(Duration::from_millis(1));
        }
        assert!(requests.pop().is_err());
        let screen = draw(&mut library, playing);
        assert!(screen.contains("A load failed"));
        assert!(screen.contains("B Playing 1s — BPM · C's 3rd ? Take.WAV"));
    }
}
