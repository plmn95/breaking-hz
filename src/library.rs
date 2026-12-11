use std::error::Error;
use std::path::PathBuf;
use std::sync::atomic::Ordering::{Acquire, Relaxed};
use std::sync::mpsc::{self, Receiver, TryRecvError};
use std::time::Duration;

use breaking_hz::engine::{ChannelStatus, Command, Deck};
use breaking_hz::local::{BeatGrid, Stereo, TrackPosition, read_wav};
use crossterm::event::{self, Event, KeyCode, KeyEvent, KeyEventKind, KeyModifiers};
use ratatui::layout::{Constraint, Layout};
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::Line;
use ratatui::widgets::{Block, Paragraph};
use ratatui::{DefaultTerminal, Frame};
use rtrb::{Consumer, Producer};

use crate::local_wave::LocalWave;
use crate::ui::{mixer_command, mixer_line};
use crate::{AudioState, LoadResult};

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
    Grid(Deck, String),
}

pub struct Library {
    entries: Vec<Entry>,
    matches: Vec<usize>,
    query: String,
    selected: usize,
    focus: Focus,
    tracks: [Option<TrackView>; 2],
    loading: Option<Loading>,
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
            self.poll_load(&mut loads, &mut results);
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
        if key.code == KeyCode::Tab {
            self.focus = if matches!(self.focus, Focus::Results | Focus::Search) {
                Focus::Playback
            } else {
                Focus::Results
            };
            return false;
        }
        match &mut self.focus {
            Focus::Search => {
                match key.code {
                    KeyCode::Enter | KeyCode::Esc | KeyCode::Up | KeyCode::Down => {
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
            Focus::Grid(deck, value) => {
                match key.code {
                    KeyCode::Esc => self.focus = Focus::Playback,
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
                                self.focus = Focus::Playback;
                                self.notice.clear();
                            } else {
                                self.notice = "Tap dropped. Try again.".into();
                            }
                        } else {
                            self.notice =
                                "Use BPM 20–400 and downbeat seconds within track.".into();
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

        let KeyCode::Char(c) = key.code else {
            return key.code == KeyCode::Esc;
        };
        let code = c.to_ascii_lowercase();
        let command = match code {
            'q' => return true,
            'a' => Command::Play(Deck::A),
            's' => Command::Cue(Deck::A),
            'd' => Command::Arm(Deck::A),
            'j' => Command::Play(Deck::B),
            'k' => Command::Cue(Deck::B),
            'l' => Command::Arm(Deck::B),
            'g' | 'h' => {
                let deck = if code == 'g' { Deck::A } else { Deck::B };
                if self.loading.as_ref().is_some_and(|load| load.deck == deck) {
                    self.notice = "Wait for the deck to finish loading.".into();
                } else if let Some(track) = &self.tracks[deck as usize] {
                    let value = track.grid.map_or_else(String::new, |(bpm, frame)| {
                        format!(
                            "{} {:.9}",
                            bpm as f64 / 1000.0,
                            frame as f64 / f64::from(rate)
                        )
                    });
                    self.focus = Focus::Grid(deck, value);
                    self.notice.clear();
                }
                return false;
            }
            _ => match mixer_command(KeyCode::Char(code)) {
                Some(command) => command,
                None => return false,
            },
        };
        if commands.push(command).is_err() {
            self.notice = "Tap dropped. Try again.".into();
        }
        false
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
        if let Err(error) = worker {
            self.notice = format!("{} load failed: {error}", deck_name(deck));
            return;
        }
        self.notice.clear();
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
                        self.notice.clear();
                        return;
                    }
                    "Deck is on air. Fade it to zero first.".into()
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

    fn draw(
        &self,
        frame: &mut Frame,
        rate: u32,
        positions: [TrackPosition; 2],
        channels: [ChannelStatus; 2],
    ) {
        let area = frame.area();
        if area.height < 12 || area.width < 36 {
            frame.render_widget(Paragraph::new("Resize to 36 × 12. Q Quit"), area);
            return;
        }

        let browse = matches!(self.focus, Focus::Results | Focus::Search);
        let show_overview = area.height >= 14;
        let deck_height = 4 + u16::from(show_overview);
        let [header, a, b, footer] = Layout::vertical([
            Constraint::Length(3),
            Constraint::Length(deck_height),
            Constraint::Length(deck_height),
            Constraint::Min(u16::from(browse)),
        ])
        .areas(area);
        let hint = match &self.focus {
            Focus::Search => format!("Search > {}  (Enter: results)", self.query),
            Focus::Grid(deck, value) => format!("{} BPM seconds > {value}", deck_name(*deck)),
            Focus::Results => "Tab Close / Find ↑↓ 1 A 2 B Q Quit".into(),
            Focus::Playback => "Tab Browse / Find · Q Quit".into(),
        };
        let notice = self.loading.as_ref().map_or_else(
            || self.notice.clone(),
            |load| format!("{} loading {}", deck_name(load.deck), load.name),
        );
        frame.render_widget(
            Paragraph::new(vec![
                Line::from(hint),
                Line::from("A: A Play S Cue D Arm G Grid"),
                Line::from(if browse && footer.height == 1 && !notice.is_empty() {
                    notice.as_str()
                } else {
                    "B: J Play K Cue L Arm H Grid"
                }),
            ]),
            header,
        );

        for (index, deck_area) in [a, b].into_iter().enumerate() {
            let (label, color, volume, eq) = if index == 0 {
                ("A", Color::Cyan, "Z/X", "C/V")
            } else {
                ("B", Color::Magenta, "U/I", "O/P")
            };
            let position = positions[index];
            let mut lines = Vec::new();
            if let Some(track) = &self.tracks[index] {
                let status = if position.armed {
                    "Armed"
                } else if position.playing {
                    "Playing"
                } else {
                    "Loaded"
                };
                let remaining = track
                    .length
                    .saturating_sub(position.cursor)
                    .div_ceil(rate as usize);
                let bpm = track
                    .grid
                    .map_or_else(|| "—".into(), |(bpm, _)| (bpm as f64 / 1000.0).to_string());
                lines.push(Line::from(format!(
                    "{label} {status} {remaining}s {bpm} BPM · {}",
                    track.name
                )));
                let grid = track
                    .grid
                    .map(|(bpm, downbeat)| BeatGrid::new(rate, bpm, downbeat));
                lines.extend(track.wave.detail(
                    deck_area.width,
                    rate,
                    track.length,
                    position.cursor,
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
            lines.push(mixer_line(channels[index], volume, eq, color));
            frame.render_widget(Paragraph::new(lines), deck_area);
        }

        if !browse {
            if footer.height > 0 {
                frame.render_widget(Paragraph::new(notice), footer);
            }
        } else {
            let mut results = footer;
            if !notice.is_empty() && results.height > 1 {
                let [status, list] =
                    Layout::vertical([Constraint::Length(1), Constraint::Min(1)]).areas(results);
                frame.render_widget(Paragraph::new(notice), status);
                results = list;
            }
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
            notice: String::new(),
        };
        let mut terminal = Terminal::new(TestBackend::new(36, 12)).unwrap();
        let mut display = |library: &Library, width, height, cursor, playing| {
            terminal.backend_mut().resize(width, height);
            terminal
                .draw(|frame| {
                    let position = TrackPosition {
                        cursor,
                        playing,
                        armed: false,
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

        let cue = display(&library, 36, 12, downbeat, false);
        assert!(row(&cue, 3).contains("A Loaded"));
        assert!(row(&cue, 7).contains("B Loaded"));
        assert!(row(&cue, 6).contains("Vol Z/X"));
        assert!(row(&cue, 10).contains("Vol U/I"));
        assert_eq!(row(&cue, 9), " ".repeat(36));
        assert_eq!(cue[(9, 4)].symbol(), "▁");
        assert_eq!(cue[(9, 4)].fg, Color::Cyan);
        assert_eq!(cue[(9, 8)].fg, Color::Magenta);
        check_grid(&cue, 5, 123_456, downbeat);

        library.tracks[1].as_mut().unwrap().grid = Some((180_000, downbeat));
        library.focus = Focus::Results;
        let cursor = downbeat + 4_000;
        let playing = display(&library, 36, 12, cursor, true);
        assert!(row(&playing, 11).starts_with("> Bass.wav"));
        assert_eq!(playing[(9, 4)].symbol(), "█");
        assert_eq!(row(&playing, 4), row(&playing, 8));
        check_grid(&playing, 5, 123_456, cursor);
        check_grid(&playing, 9, 180_000, cursor);

        library.focus = Focus::Search;
        library.notice = "B load failed: Invalid WAV".into();
        let searching = display(&library, 36, 12, cursor, true);
        assert!(row(&searching, 0).contains("Search >"));
        assert!(row(&searching, 2).contains("B load failed: Invalid WAV"));
        assert!(row(&searching, 11).starts_with("> Bass.wav"));
        library.focus = Focus::Results;
        library.notice.clear();

        let wide = display(&library, 64, 16, cursor, true);
        check_grid(&wide, 5, 123_456, cursor);
        check_grid(&wide, 10, 180_000, cursor);
        assert_eq!(wide[(16, 4)].symbol(), "█");
        assert_eq!(wide[(0, 6)].symbol(), "▁");
        assert_eq!(wide[(16, 6)].symbol(), "█");
        assert!(wide[(6, 6)].modifier.contains(Modifier::REVERSED));

        let end = display(&library, 36, 12, samples.len(), false);
        assert_eq!(
            &row(&end, 9).chars().skip(9).collect::<String>(),
            &" ".repeat(27)
        );
        assert_eq!(end[(9, 8)].symbol(), " ");
        check_grid(&end, 9, 180_000, samples.len());

        library.focus = Focus::Playback;
        let returned = display(&library, 36, 12, downbeat, false);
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
        std::fs::write(folder.join("C's 3rd Take.WAV"), wav).unwrap();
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
        for character in "c's 3".chars() {
            key(&mut library, &mut commands, KeyCode::Char(character));
        }
        assert_eq!(library.query, "c's 3");
        assert_eq!(library.matches.len(), 1);
        assert!(library.loading.is_none());
        assert!(mixer.pop().is_err());
        key(&mut library, &mut commands, KeyCode::Enter);
        key(&mut library, &mut commands, KeyCode::Char('1'));
        assert!(library.loading.is_some());

        let mut terminal = Terminal::new(TestBackend::new(60, 16)).unwrap();
        let mut draw = |library: &Library, positions| {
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
        let screen = draw(&library, playing);
        assert!(screen.contains("A loading C's 3rd Take.WAV"));

        let deadline = std::time::Instant::now() + Duration::from_secs(2);
        let (deck, buffer) = loop {
            library.poll_load(&mut loads, &mut results);
            if let Ok(request) = requests.pop() {
                break request;
            }
            assert!(std::time::Instant::now() < deadline);
            std::thread::sleep(Duration::from_millis(1));
        };
        assert!(deck == Deck::A);
        assert_eq!(buffer, [[0.25, -0.25]; 2]);
        assert!(
            replies
                .push(LoadResult {
                    accepted: true,
                    buffer: Vec::new()
                })
                .is_ok()
        );
        library.poll_load(&mut loads, &mut results);
        assert!(draw(&library, playing).contains("A Loaded 1s — BPM · C's 3rd Take.WAV"));

        key(&mut library, &mut commands, KeyCode::Char('/'));
        for _ in 0..5 {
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
        let screen = draw(&library, playing);
        assert!(screen.contains("A load failed"));
        assert!(screen.contains("A Loaded 1s — BPM · C's 3rd Take.WAV"));
    }
}
