mod loading;
#[cfg(test)]
mod playground_tests;
mod scene;
use loading::{Choice, LoadEvent, Source};
use std::error::Error;
use std::path::PathBuf;
use std::sync::atomic::Ordering::{Acquire, Relaxed};
use std::sync::mpsc::{self, Receiver, TryRecvError};
use std::time::{Duration, Instant};

use crate::chrome::{self, AMBER, DECK, ICE, mixer_line, rail};
use crate::engine::{ChannelStatus, Command, Deck, Step};
use crate::local::{BeatGrid, LaunchCue, Stereo, TrackPosition, TransportNotice, decode_wav};
use crossterm::event::{
    self, Event, KeyCode, KeyEvent, KeyEventKind, KeyModifiers, MouseButton, MouseEvent,
    MouseEventKind,
};
use ratatui::layout::{Constraint, Layout, Rect};
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, Paragraph};
use ratatui::{DefaultTerminal, Frame};
use rtrb::{Consumer, Producer};

use crate::VisualPoint;
use crate::folders::{self, Entry, Jobs, Listing};
use crate::live_pixels::{LiveLane, LivePixels, VisualHistory};
use crate::local::LaunchTiming;
use crate::local_wave::LocalWave;
use crate::prep::{Prep, record_path};
use crate::spectrum::{Palette, PrepPixels, Spectrum, Viewport};

use crate::{AudioState, LoadRequest, LoadResult};
use cpal::traits::StreamTrait;

#[derive(Clone, Copy)]
enum Action {
    Volume(Step),
    LowEq(Step),
    Play,
    Cue,
    Arm,
    Sync,
    Grid,
    Nudge(bool),
}

// Each row supplies the keys for both decks in dispatch and on screen.
const BINDINGS: [(Action, &str, [char; 2]); 11] = [
    (Action::Volume(Step::Down), "Volume down", ['Q', 'U']),
    (Action::Volume(Step::Up), "Volume up", ['W', 'I']),
    (Action::LowEq(Step::Down), "Low EQ down", ['E', 'O']),
    (Action::LowEq(Step::Up), "Low EQ up", ['R', 'P']),
    (Action::Play, "Play", ['A', 'J']),
    (Action::Cue, "Cue", ['S', 'K']),
    (Action::Arm, "Queue", ['D', 'L']),
    (Action::Grid, "Prep", ['F', ';']),
    (Action::Nudge(true), "Nudge earlier", ['G', '[']),
    (Action::Nudge(false), "Nudge later", ['H', ']']),
    (Action::Sync, "Sync BPM", ['Z', 'M']),
];

fn mixer_keys(index: usize, down: usize, up: usize) -> String {
    format!("{}/{}", BINDINGS[down].2[index], BINDINGS[up].2[index])
}

fn transport_keys(index: usize, position: TrackPosition, width: u16) -> Line<'static> {
    let color = DECK[index];
    let mut keys = Line::default().style(rail(ICE));
    if width >= 52 {
        keys.push_span(Span::styled([" A  ", " B  "][index], color));
    }
    for (action, label, pair) in &BINDINGS[4..8] {
        let label = match action {
            Action::Play if width < 43 => {
                if position.playing {
                    "‖"
                } else {
                    "▶"
                }
            }
            Action::Arm if position.armed => "Cancel",
            Action::Play if position.playing => "Pause",
            _ => label,
        };
        keys.push_span(chrome::key(pair[index].to_string(), color));
        if width >= 43
            || !(matches!(action, Action::Play) || position.armed && matches!(action, Action::Arm))
        {
            keys.push_span(" ");
        }
        keys.push_span(label);
        keys.push_span(if width >= 62 { "   " } else { " " });
    }
    keys.push_span(chrome::key(BINDINGS[10].2[index].to_string(), color));
    keys.push_span(if width >= 62 { " Sync   " } else { " Sync " });
    keys.push_span(chrome::key(mixer_keys(index, 8, 9), color));
    keys.push_span(if width >= 62 { " ± Nudge" } else { " ±" });
    keys
}

fn format_bpm(bpm: u32) -> String {
    (f64::from(bpm) / 1000.0).to_string()
}

const UNREADABLE_PREP: &str = "Saved prep unreadable. Open Prep";

struct TrackView {
    name: String,
    length: usize,
    wave: LocalWave,
    spectrum: Option<std::sync::Arc<Spectrum>>,
    prep: Option<Prep>,
    saved_record: Option<(Prep, Vec<i32>)>,
    temporary: bool,
    drift: Vec<i32>,
    suggestion: Option<u32>,
    record: Option<PathBuf>,
    read_notice: String,
    bar_label: &'static str,
}

enum Detail {
    Pixels,
    Spectrum,
    Classic,
}

impl Detail {
    fn mode(pixels: bool, spectrum: bool) -> Self {
        if pixels {
            Self::Pixels
        } else if spectrum {
            Self::Spectrum
        } else {
            Self::Classic
        }
    }
}

impl TrackView {
    fn status(&self, position: TrackPosition) -> &'static str {
        match (
            position.armed,
            position.playing,
            position.reference,
            position.synced,
        ) {
            (true, ..) => "Queued",
            (_, true, true, true) => "Ref Sync",
            (_, true, true, false) => "Ref",
            (_, true, false, true) => "Synced",
            (_, true, false, false) => "Playing",
            (_, false, _, true) => "Matched",
            _ if position.cursor > 0 && position.cursor < self.length => "Paused",
            _ => "Loaded",
        }
    }

    fn append_detail(
        &self,
        lines: &mut Vec<Line<'static>>,
        view: &Viewport<'_>,
        width: u16,
        rows: u16,
        color: Color,
        mode: Detail,
    ) {
        let end = lines.len() + usize::from(rows);
        match (mode, &self.spectrum) {
            (Detail::Pixels, Some(_)) => {}
            (Detail::Spectrum, Some(spectrum)) => {
                lines.extend(spectrum.text(view, width.into(), rows.into()))
            }
            _ => lines.extend(self.wave.detail(
                width,
                view.frames_per_second,
                self.length,
                view.cursor,
                view.grid,
                color,
            )),
        }
        lines.resize(end, Line::default());
    }
}

struct Prepared {
    view: TrackView,
    audio: crate::analysis::Analyzed,
}

enum LoadStage {
    Decoding(Receiver<LoadEvent>, Option<Choice>),
    Installing(Box<TrackView>),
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

pub struct MixerChannels {
    pub commands: Producer<Command>,
    pub loads: Producer<LoadRequest>,
    pub results: Consumer<LoadResult>,
    pub timeline: Consumer<VisualPoint>,
}

pub struct Library {
    scene: scene::Scene,
    folder: Option<PathBuf>,
    folder_state: Option<PathBuf>,
    folder_notice: String,
    scans: Jobs<Listing, 2>,
    saves: Jobs<(), 1>,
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
    detail_pixels: bool,
    detail_classic: bool,
    timing: LaunchTiming,
    launch_wait: u64,
    graphics: bool,
    live_pixels: bool,
    revisions: [u64; 2],
    detail_zoom: usize,
    detail_page: bool,
    detail_spectrum: bool,
}

impl Library {
    pub fn launch(explicit: Option<PathBuf>) -> Self {
        let mut library = Self::new(crate::state::state_directory());
        let state = library.folder_state.clone();
        library.scans.request(move || {
            folders::initial(explicit, state.as_deref(), std::path::Path::new("."))
        });
        library
    }

    #[cfg(test)]
    fn open(folder: PathBuf) -> std::io::Result<Self> {
        let mut library = Self::new(None);
        library.install_listing(folders::scan(folder)?);
        Ok(library)
    }

    fn new(state: Option<PathBuf>) -> Self {
        Self {
            folder: None,
            folder_state: state.as_ref().map(|root| root.join("last-folder")),
            folder_notice: String::new(),
            scans: Jobs::new(),
            saves: Jobs::new(),
            matches: Vec::new(),
            entries: Vec::new(),
            query: String::new(),
            selected: 0,
            focus: Focus::Results,
            tracks: [None, None],
            loading: None,
            help_scroll: None,
            notice: String::new(),
            positions: Default::default(),
            record_directory: state.map(|root| root.join("prep")),
            detail_pixels: true,
            detail_classic: false,
            live_pixels: true,
            graphics: crate::terminal::graphics(),
            revisions: [0; 2],
            detail_zoom: 1,
            timing: LaunchTiming::Bar,
            launch_wait: 0,
            detail_page: true,
            scene: Default::default(),
            detail_spectrum: false,
        }
    }

    fn filter(&mut self) {
        let query = self.query.to_lowercase();
        self.matches = self
            .entries
            .iter()
            .enumerate()
            .filter_map(|(i, entry)| entry.search_name.contains(&query).then_some(i))
            .collect();
        self.selected = 0;
    }

    fn install_listing(&mut self, listing: Listing) {
        let previous = self.folder.replace(listing.folder);
        self.entries = listing.entries;
        if previous.is_some() {
            self.query.clear();
        }
        self.filter();
        if let Some(child) = previous
            && let Some(index) = self.entries.iter().position(|entry| entry.path == child)
        {
            self.selected = index;
        }
        self.folder_notice = listing.warning.into();
    }

    fn poll_folders(&mut self) {
        if let Some(result) = self.scans.poll() {
            match result {
                Ok(mut listing) => {
                    if !listing.fallback
                        && let Some(path) = self.folder_state.clone()
                    {
                        let folder = listing.folder.clone();
                        self.saves
                            .request(move || folders::remember(&path, &folder));
                    } else if listing.warning.is_empty() {
                        listing.warning = "Cannot remember folder";
                    }
                    self.install_listing(listing);
                }
                Err(error) => self.folder_notice = format!("Cannot open folder: {}", error.kind()),
            }
        }
        if let Some(Err(_)) = self.saves.poll()
            && self.folder_notice.is_empty()
        {
            self.folder_notice = "Cannot remember folder".into();
        }
    }

    fn keep_selection(&mut self) {
        if self.folder.is_some() {
            self.scans.cancel();
            self.folder_notice.clear();
        }
    }

    // Audio and the terminal are already restored. A disconnected state
    // volume must not trap the process on exit.
    pub fn finish_save(&mut self) -> std::io::Result<()> {
        let deadline = Instant::now() + Duration::from_secs(5);
        while self.saves.pending() {
            if let Some(result) = self.saves.poll() {
                return result;
            }
            if Instant::now() >= deadline {
                return Err(std::io::ErrorKind::TimedOut.into());
            }
            std::thread::sleep(Duration::from_millis(2));
        }
        Ok(())
    }

    pub fn run(
        &mut self,
        terminal: &mut DefaultTerminal,
        rate: u32,
        audio: &AudioState,
        channels: MixerChannels,
        stream: &cpal::Stream,
    ) -> Result<(), Box<dyn Error>> {
        let MixerChannels {
            mut commands,
            mut loads,
            mut results,
            mut timeline,
        } = channels;
        struct RestoreMouse;
        impl Drop for RestoreMouse {
            fn drop(&mut self) {
                let _ = crossterm::execute!(std::io::stdout(), event::DisableMouseCapture);
            }
        }
        crossterm::execute!(std::io::stdout(), event::EnableMouseCapture)?;
        let _restore_mouse = RestoreMouse;
        let mut pixels = PrepPixels::default();
        let mut live = LivePixels::new();
        let mut tape = crate::live_pixels::Tape::default();
        let mut next_live = Instant::now();
        let mut history = VisualHistory::default();
        let mut next_pixels = Instant::now();
        let mut previous_layout = None;
        loop {
            if audio.stop.load(Relaxed) {
                return Ok(());
            }
            if audio.failed.load(Relaxed) {
                return Err("Audio output stopped. Check the default device and restart.".into());
            }
            self.scene.update(audio);
            self.poll_folders();
            self.poll_load(rate, &mut loads, &mut results);
            let refused = audio.refused_cues.swap(0, Relaxed);
            if refused != 0 {
                self.folder_notice.clear();
            }
            match refused {
                blocked if blocked & 4 != 0 => {
                    self.notice = "Wait for the armed deck to start".into()
                }
                1 => self.notice = Self::cue_notice(Deck::A),
                2 => self.notice = Self::cue_notice(Deck::B),
                3 => self.notice = "Lower A/B faders before cue".into(),
                _ => {}
            }
            if let Some(message) = TransportNotice::message(audio.transport_notice.swap(0, Relaxed))
            {
                self.folder_notice.clear();
                self.notice = message.into();
            }
            audio.snapshot.load(Acquire);
            let positions = audio
                .tracks
                .each_ref()
                .map(|slot| TrackPosition::decode(slot.load(Relaxed)));
            self.positions = positions;
            self.launch_wait = audio.launch_wait.load(Relaxed);
            let channels = ChannelStatus::decode_pair(audio.channels.load(Relaxed));
            let size = terminal.size()?;
            let layout = (size, self.scene.state != 0);
            if previous_layout.replace(layout) != Some(layout) {
                live.clear()?;
                tape.clear()?;
                pixels.clear()?;
                next_live = Instant::now();
                next_pixels = next_live;
            }
            let live_visible = self.show_live_pixels(size.width, size.height);
            if !live_visible {
                live.clear()?;
                tape.clear()?;
            }
            if !self.show_pixels(size.width, size.height) {
                pixels.clear()?;
            }
            history.collect(&mut timeline);
            // The reels and pixel strips must wrap on the same audible frame.
            let audible_cursors = history.cursors(stream.now(), rate, positions);
            let area = terminal
                .draw(|frame| self.draw_at(frame, rate, positions, channels, audible_cursors))?
                .area;
            if self.show_live_pixels(area.width, area.height) && Instant::now() >= next_live {
                let layout = if self.scene.state != 0 {
                    scene::stage(area.width, area.height)
                } else {
                    None
                };
                let rows = layout.map_or_else(|| Self::mix_lane(area, 0).height, |l| l.rows);
                let grids: [Option<BeatGrid>; 2] = self.tracks.each_ref().map(|track| {
                    let prep = track.as_ref()?.prep?;
                    Some(BeatGrid::new(
                        rate,
                        prep.bpm,
                        Prep::frame(prep.anchor, rate),
                    ))
                });

                let lanes = std::array::from_fn(|index| {
                    let track = self.tracks[index].as_ref()?;
                    let position = positions[index];
                    let mut view =
                        self.mix_view(index, track, position, rate, grids[index].as_ref());
                    view.cursor = audible_cursors[index];
                    if layout.is_some() {
                        view.palette = [Palette::DeckA, Palette::DeckB][index];
                    }
                    Some(LiveLane {
                        wave: track.spectrum.as_ref()?,
                        view,
                        track_revision: self.revisions[index],
                        advancing: position.playing,
                        y: layout.map_or_else(
                            || Self::mix_lane(area, index as u16).y,
                            |l| l.deck_y(index as u16),
                        ),
                    })
                });
                live.show(lanes, area.width, rows)?;
                self.scene.show_tape(&mut tape, layout)?;
                next_live = advance_frame(next_live, Duration::from_nanos(16_666_667));
            }
            if self.show_pixels(area.width, area.height)
                && Instant::now() >= next_pixels
                && let Focus::Prep(view) = &self.focus
                && let Some(track) = &self.tracks[view.deck as usize]
                && let Some(wave) = &track.spectrum
            {
                let grid = track
                    .prep
                    .map(|prep| BeatGrid::new(rate, prep.bpm, Prep::frame(prep.anchor, rate)));
                let viewport = self.prep_viewport(
                    view.deck,
                    track,
                    rate,
                    positions[view.deck as usize],
                    grid.as_ref(),
                );
                let lane = Self::prep_lane(area);
                pixels.show(
                    wave,
                    &viewport,
                    view.deck as u8,
                    lane.width,
                    lane.height,
                    lane.y,
                )?;
                next_pixels = next_pixels.max(Instant::now() - Duration::from_millis(16))
                    + Duration::from_millis(33);
            }
            let wait = if live_visible {
                next_live.saturating_duration_since(Instant::now())
            } else if self.show_pixels(size.width, size.height) {
                next_pixels
                    .saturating_duration_since(Instant::now())
                    .min(Duration::from_millis(20))
            } else {
                Duration::from_millis(20)
            };
            if event::poll(wait)? {
                match event::read()? {
                    Event::Key(key) if key.kind == KeyEventKind::Press => {
                        if self.choosing()
                            && matches!(
                                key.code,
                                KeyCode::Enter
                                    | KeyCode::Up
                                    | KeyCode::Down
                                    | KeyCode::Left
                                    | KeyCode::Right
                            )
                        {
                            let current = terminal.size()?;
                            if !Self::fits(area.width, area.height)
                                || !Self::fits(current.width, current.height)
                            {
                                continue;
                            }
                        }
                        if self.key(key, rate, &mut commands) {
                            return Ok(());
                        }
                    }
                    Event::Resize(..) => previous_layout = None,
                    Event::Mouse(mouse) => {
                        self.detail_mouse(mouse, size.width, size.height, &mut commands)
                    }
                    _ => {}
                }
            }
        }
    }

    fn mix_lane(area: Rect, index: u16) -> Rect {
        let body = chrome::body(area);
        let rows = ((body.height - 11) / 2).clamp(3, 14);
        Rect::new(0, body.y + 4 + index * (3 + rows), body.width, rows)
    }

    fn show_live_pixels(&self, width: u16, height: u16) -> bool {
        width >= 36
            && height >= 18
            && self.graphics
            && (!self.scene.active()
                || (self.scene.state != 0
                    && scene::stage(width, height).is_some()
                    && self
                        .tracks
                        .iter()
                        .all(|t| t.as_ref().is_some_and(|t| t.spectrum.is_some()))))
            && self.live_pixels
            && !self.choosing()
            && !self.detail_classic
            && self.help_scroll.is_none()
            && matches!(self.focus, Focus::Playback)
    }

    fn mix_view<'a>(
        &self,
        index: usize,
        track: &TrackView,
        position: TrackPosition,
        rate: u32,
        grid: Option<&'a BeatGrid>,
    ) -> Viewport<'a> {
        let speed = match (position.bpm_milli, track.prep) {
            (0, _) | (_, None) => 1.0,
            (bpm, Some(prep)) => f64::from(bpm) / f64::from(prep.bpm),
        };
        Viewport {
            frames: track.length,
            frames_per_second: f64::from(rate) * speed,
            cursor: position.source_frame(),
            seconds: 4.0,
            playhead_fraction: 0.25,
            page: false,
            palette: self.wave_palette(index),
            grid,
            cue: track
                .prep
                .and_then(|prep| prep.cue)
                .map(|cue| Prep::frame(cue, rate)),
        }
    }

    fn prep_lane(area: Rect) -> Rect {
        let body = chrome::body(area);
        Rect::new(
            0,
            body.y + 4,
            body.width,
            body.height.saturating_sub(11).clamp(2, 16),
        )
    }

    fn show_pixels(&self, width: u16, height: u16) -> bool {
        width >= 36
            && height >= 15
            && self.graphics
            && self.detail_pixels
            && self.help_scroll.is_none()
            && matches!(self.focus, Focus::Prep(_))
    }

    fn prep_viewport<'a>(
        &self,
        deck: Deck,
        track: &TrackView,
        rate: u32,
        position: TrackPosition,
        grid: Option<&'a BeatGrid>,
    ) -> Viewport<'a> {
        Viewport {
            frames: track.length,
            frames_per_second: f64::from(rate),
            cursor: position.source_frame(),
            seconds: [8.0, 4.0, 1.0, 0.25][self.detail_zoom],
            playhead_fraction: 0.5,
            page: self.detail_page,
            palette: self.wave_palette(deck as usize),
            grid,
            cue: track
                .prep
                .and_then(|prep| prep.cue)
                .map(|cue| Prep::frame(cue, rate)),
        }
    }

    fn wave_palette(&self, index: usize) -> Palette {
        if self.detail_spectrum {
            Palette::Spectrum
        } else {
            [Palette::DeckA, Palette::DeckB][index]
        }
    }

    fn palette_name(&self) -> &'static str {
        if self.detail_spectrum {
            "Spectrum"
        } else {
            "Deck"
        }
    }

    fn detail_mouse(
        &mut self,
        mouse: MouseEvent,
        width: u16,
        height: u16,
        commands: &mut Producer<Command>,
    ) {
        if self.help_scroll.is_some() || width < 36 || height < 12 {
            return;
        }
        if let Focus::Prep(view) = &self.focus
            && view.input.is_none()
        {
            let lane = Self::prep_lane(Rect::new(0, 0, width, height));
            let overview = lane.bottom();
            match mouse.kind {
                MouseEventKind::Down(MouseButton::Left)
                | MouseEventKind::Drag(MouseButton::Left)
                    if mouse.row == overview =>
                {
                    let track = self.tracks[view.deck as usize]
                        .as_ref()
                        .expect("prep track");
                    let frame = usize::from(mouse.column) * track.length / usize::from(width);
                    let _ = commands.push(Command::PrepTransport(view.deck, Some(frame)));
                }
                MouseEventKind::ScrollUp if (lane.y..overview).contains(&mouse.row) => {
                    self.detail_zoom = (self.detail_zoom + 1).min(3)
                }
                MouseEventKind::ScrollDown if (lane.y..overview).contains(&mouse.row) => {
                    self.detail_zoom = self.detail_zoom.saturating_sub(1)
                }
                _ => {}
            }
        }
    }

    fn fits(width: u16, height: u16) -> bool {
        width >= 36 && height >= 12
    }

    // Never intercept Enter or arrows while another editor or Help owns them.
    fn choosing(&self) -> bool {
        matches!(self.focus, Focus::Playback | Focus::Results)
            && self.help_scroll.is_none()
            && matches!(
                self.loading.as_ref().map(|l| &l.stage),
                Some(LoadStage::Decoding(_, Some(_)))
            )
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
        let choosing = self.choosing();
        if choosing
            && let Some(Loading {
                deck,
                stage: LoadStage::Decoding(_, pending),
                ..
            }) = &mut self.loading
        {
            let choice = pending.as_mut().unwrap();
            match key.code {
                KeyCode::Esc => {
                    self.notice = format!("{} load cancelled", deck_name(*deck));
                    self.loading = None;
                }
                KeyCode::Enter => {
                    let _ = choice.reply.send(choice.selected);
                    *pending = None;
                }
                KeyCode::Up | KeyCode::Left => choice.selected = Source::Automatic,
                KeyCode::Down | KeyCode::Right => choice.selected = Source::Saved,
                KeyCode::Char(c) => return self.mixer_key(c, commands),
                _ => {}
            }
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
        if matches!(self.focus, Focus::Playback) {
            if self.scene.waiting {
                return false;
            }
            if matches!(key.code, KeyCode::Char('t' | 'T')) {
                self.notice = if self.loading.is_some() {
                    "Wait for loading to finish"
                } else if commands.push(Command::Playground).is_err() {
                    "Audio busy. Try T again."
                } else {
                    self.scene.waiting = true;
                    ""
                }
                .into();
                return false;
            }
            if self.scene.active() {
                if key.code == KeyCode::Char('?') {
                    self.help_scroll = Some(0);
                } else if let Some(command) = scene::command(key.code) {
                    if commands.push(command).is_err() {
                        self.notice = "Tap dropped. Try again.".into();
                    }
                } else if let KeyCode::Char(c) = key.code
                    && "QWERUIOP".contains(c.to_ascii_uppercase())
                {
                    self.mixer_key(c, commands);
                }
                return false;
            }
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
                self.keep_selection();
                self.filter();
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
                KeyCode::Enter => {
                    if let Some(&index) = self.matches.get(self.selected)
                        && self.entries[index].directory
                    {
                        let path = self.entries[index].path.clone();
                        self.scans.request(move || folders::scan(path));
                    }
                    return false;
                }
                KeyCode::Backspace => {
                    if let Some(parent) = self.folder.as_deref().and_then(|path| path.parent()) {
                        let path = parent.to_owned();
                        self.scans.request(move || folders::scan(path));
                    } else if self.folder.is_none() {
                        self.scans
                            .request(|| folders::initial(None, None, std::path::Path::new(".")));
                    }
                    return false;
                }
                KeyCode::Up => {
                    self.keep_selection();
                    self.selected = self.selected.saturating_sub(1);
                    return false;
                }
                KeyCode::Down => {
                    self.keep_selection();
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
        if matches!(character, 'y' | 'Y') && matches!(self.focus, Focus::Playback) {
            self.timing = match self.timing {
                LaunchTiming::Bar => LaunchTiming::Beat,
                LaunchTiming::Beat => LaunchTiming::Bar,
            };
            self.notice = "Timing applies to the next queue request".into();
            return false;
        }
        if matches!(character, 'n' | 'N') && matches!(self.focus, Focus::Playback) {
            self.detail_spectrum = !self.detail_spectrum;
            return false;
        }
        if matches!(character, 'v' | 'V') && matches!(self.focus, Focus::Playback) {
            if self.graphics && self.live_pixels && !self.detail_classic {
                self.live_pixels = false;
            } else if self.detail_classic {
                self.detail_classic = false;
                self.live_pixels = true;
            } else {
                self.detail_classic = true;
            }
            return false;
        }
        self.mixer_key(character, commands)
    }

    fn mixer_key(&mut self, character: char, commands: &mut Producer<Command>) -> bool {
        let Some((action, deck)) = BINDINGS.iter().find_map(|&(action, _, keys)| {
            keys.iter()
                .position(|&key| key == character.to_ascii_uppercase())
                .map(|index| (action, [Deck::A, Deck::B][index]))
        }) else {
            return false;
        };
        if self.choosing() && !matches!(action, Action::Volume(_) | Action::LowEq(_)) {
            return false;
        }
        self.folder_notice.clear();
        let command = match action {
            Action::Volume(step) => Command::Fader(deck, step),
            Action::LowEq(step) => Command::BassEq(deck, step),
            Action::Play => Command::Toggle(deck),
            Action::Sync => Command::Sync(deck),
            Action::Cue => Command::Cue(deck),
            Action::Arm => Command::QueueDeck(deck, self.timing),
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
                            if Self::apply_prep(
                                track,
                                deck,
                                prep,
                                rate,
                                commands,
                                &mut self.notice,
                                false,
                            ) {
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
            KeyCode::Char('v' | 'V') => {
                self.detail_pixels = !self.detail_pixels;
                return;
            }
            KeyCode::Char('n' | 'N') => {
                self.detail_spectrum = !self.detail_spectrum;
                return;
            }
            KeyCode::Char('p' | 'P') => {
                self.detail_page = !self.detail_page;
                return;
            }
            KeyCode::Char(zoom @ '1'..='4') => {
                self.detail_zoom = usize::from(zoom as u8 - b'1');
                return;
            }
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
            KeyCode::Char('0') => {
                let Some(prep) = &mut edit else {
                    self.notice = "T Enter BPM first".into();
                    return;
                };
                let beat = prep.bar_seconds() / 4.;
                let nearest = ((seconds - prep.anchor) / beat).round();
                let new_start = prep.anchor + nearest * beat;
                if new_start < 0. || Prep::frame(new_start, rate) >= track.length {
                    self.notice = "Choose a beat inside the track".into();
                    return;
                }
                // Rotate the bar numbering while retaining the whole intro grid.
                let start = new_start.rem_euclid(prep.bar_seconds());
                prep.anchor = if prep.bar_seconds() - start < 0.5 / f64::from(rate) {
                    0.
                } else {
                    start
                };
                None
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
                if !track.temporary
                    && track
                        .saved_record
                        .as_ref()
                        .is_some_and(|(p, d)| Some(*p) == track.prep && *d == track.drift)
                {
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
            Self::apply_prep(
                track,
                deck,
                prep,
                rate,
                commands,
                &mut self.notice,
                matches!(code, KeyCode::Char('y' | 'Y')),
            );
        }
    }

    fn apply_prep(
        track: &mut TrackView,
        deck: Deck,
        prep: Prep,
        rate: u32,
        commands: &mut Producer<Command>,
        notice: &mut String,
        explicit: bool,
    ) -> bool {
        let Some(grid) = prep.engine(rate, track.length) else {
            *notice = "Grid outside track or BPM range".into();
            return false;
        };
        let current = track
            .record
            .as_deref()
            .and_then(|path| Prep::read_record(path).ok());
        if current
            .as_ref()
            .is_some_and(|current| current != &track.saved_record)
        {
            *notice = "Prep changed. Reload this track".into();
            return false;
        }
        if commands.push(Command::Prepare(deck, grid)).is_err() {
            *notice = "Audio busy. Try again.".into();
            return false;
        }
        if track
            .prep
            .is_none_or(|old| old.anchor != prep.anchor || old.bpm != prep.bpm)
        {
            track.bar_label = "Manual";
        }
        track.prep = Some(prep);
        if track.temporary && !explicit {
            *notice = "In memory. Y replaces saved prep".into();
            return true;
        }
        let saved = current.is_some()
            && track
                .record
                .as_deref()
                .is_some_and(|path| prep.save_record(path, &track.drift).is_ok());
        if saved {
            track.saved_record = Some((prep, track.drift.clone()));
            track.temporary = false;
        }
        *notice = if track.record.is_none() && track.read_notice == UNREADABLE_PREP {
            "In memory. Repair Prep and reload"
        } else if !saved {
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
        self.keep_selection();
        let entry = &self.entries[index];
        if entry.directory {
            self.folder_notice = "Enter opens a folder".into();
            return;
        }
        let path = entry.path.clone();
        let name = entry.name.clone();
        let worker_name = name.clone();
        let directory = self.record_directory.clone();
        let (sender, receiver) = mpsc::channel();
        let worker = std::thread::Builder::new().spawn(move || {
            let prepared = std::fs::read(path)
                .and_then(|bytes| loading::prepare(bytes, worker_name, directory, rate, &sender));
            let _ = sender.send(LoadEvent::Ready(prepared));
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
            stage: LoadStage::Decoding(receiver, None),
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
            LoadStage::Decoding(ref receiver, ref mut pending) => match receiver.try_recv() {
                Ok(LoadEvent::Choose(choice)) => {
                    *pending = Some(choice);
                    self.loading = Some(load);
                    return;
                }
                Ok(LoadEvent::Ready(Ok(prepared))) => {
                    let grid = prepared
                        .view
                        .prep
                        .and_then(|prep| prep.engine(rate, prepared.view.length));
                    if loads.push((load.deck, prepared.audio, grid)).is_ok() {
                        load.stage = LoadStage::Installing(Box::new(prepared.view));
                        self.loading = Some(load);
                        return;
                    }
                    "Audio load queue is busy".into()
                }
                Ok(LoadEvent::Ready(Err(error))) => error.to_string(),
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
                        self.tracks[load.deck as usize] = Some(*view);
                        self.revisions[load.deck as usize] += 1;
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
        let area = chrome::body(frame.area());
        let track = self.tracks[view.deck as usize]
            .as_ref()
            .expect("prep track");
        let color = DECK[view.deck as usize];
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
            Some(prep) => format!(
                "Grid Start {anchor} · BPM {} · {}",
                format_bpm(prep.bpm),
                track.bar_label
            ),
            None => match track.suggestion {
                Some(bpm) => format!("Grid unset · Suggested BPM {}", format_bpm(bpm)),
                None => "BPM undetermined · T Enter manually".into(),
            },
        };
        let mut lines = vec![
            Line::from(if track.temporary {
                format!("{} Prep · Y replaces grid and cue", deck_name(view.deck))
            } else {
                format!("{} Prep · {}", deck_name(view.deck), track.name)
            }),
            Line::from(grid_line),
            Line::from(format!("Launch Cue {cue}")),
            Line::from(format!(
                "Metronome {} · {:.3}s {}",
                if view.metronome { "On" } else { "Off" },
                position.source_frame() / f64::from(rate),
                if position.playing { "▶" } else { "■" }
            )),
        ];
        let lane = Self::prep_lane(frame.area());
        let rows = lane.height;
        let pixels = self.show_pixels(area.width, frame.area().height) && track.spectrum.is_some();
        let viewport = self.prep_viewport(view.deck, track, rate, position, grid.as_ref());
        lines[0].style = rail(color);
        lines[2].style = Style::new().fg(AMBER);
        lines[3].style = rail(ICE);
        if pixels {
            lines.resize(lines.len() + usize::from(rows), Line::default());
        } else if let Some(wave) = &track.spectrum {
            lines.extend(wave.text(&viewport, usize::from(area.width), usize::from(rows)));
        } else {
            lines.extend(track.wave.detail(
                area.width,
                f64::from(rate),
                track.length,
                position.source_frame(),
                grid.as_ref(),
                color,
            ));
        }
        lines.resize(4 + usize::from(rows), Line::default());
        lines.push(track.wave.overview(
            area.width,
            track.length,
            position.cursor,
            chrome::OVERVIEW[view.deck as usize],
        ));
        let keys = lines.len();
        if let Some(input) = &view.input {
            lines.push(Line::from(input_line(
                "BPM [seconds] > ",
                input,
                area.width,
            )));
            lines.push(Line::from(format!(
                "Enter Apply Esc · Start {:.3}s",
                view.input_anchor
            )));
        } else {
            lines.push(Line::from("←→↑↓ Seek   Space Play/Pause   +/-"));
            lines.push(Line::from(if area.width < 51 {
                "G Grid  T BPM  M Click  0 Beat one"
            } else {
                "G Grid Start   T BPM   M Click   0 Nearest beat = 1"
            }));
            let cue_keys = match (track.prep, track.suggestion) {
                (Some(prep), Some(bpm)) if prep.bpm != bpm => {
                    format!("C Cue X Clear B Use {} BPM ?", format_bpm(bpm))
                }
                _ => "C Set Cue   X Clear   ? Help".into(),
            };
            lines.push(Line::from(cue_keys));
            lines.push(Line::from(format!(
                "1–4 {}s V {} P {} N {}",
                viewport.seconds,
                if pixels || !self.graphics {
                    "Cells"
                } else {
                    "Pixels"
                },
                if self.detail_page { "Page" } else { "Scroll" },
                if area.width < 39 {
                    "Color"
                } else {
                    self.palette_name()
                }
            )));
            if area.height >= 15 {
                lines.push(Line::from("Click/Drag overview · Esc Back"));
            }
        }
        for line in &mut lines[keys..] {
            line.style = rail(ICE);
        }
        if view.input.is_some() {
            lines[keys].style = rail(AMBER);
        }
        lines.push(Line::styled(self.notice.as_str(), AMBER));
        chrome::rows(frame, area, lines);
        if pixels {
            chrome::image_lane(frame, lane.y, rows, None);
        }
    }

    fn draw_help(&mut self, frame: &mut Frame) {
        let area = chrome::body(frame.area());
        let [header, body] =
            Layout::vertical([Constraint::Length(2), Constraint::Min(0)]).areas(area);
        frame.render_widget(
            Paragraph::new("Help  ↑↓ Scroll  Esc / ? Back\nCtrl+C Quit").style(rail(AMBER)),
            header,
        );

        let heading = |text: &'static str| Line::styled(text, rail(DECK[0]));
        let mut lines = vec![heading("Load a track")];
        lines.extend(
            [
                "Esc closes this help screen.",
                "Tab opens the track list.",
                "↑↓ picks a folder or WAV.",
                "Enter opens [DIR]. Backspace up.",
                "1 loads Deck A. 2 loads Deck B.",
                "/ searches. Enter shows matches.",
                "T Playground needs both beat grids.",
            ]
            .map(Line::from),
        );
        lines.push(heading("Mixer keys        Deck A Deck B"));
        lines.extend(BINDINGS.iter().map(|(_, action, [a, b])| {
            Line::from(vec![
                Span::raw(format!("{action:<20}")),
                chrome::key(a.to_string(), DECK[0]),
                Span::raw("      "),
                chrome::key(b.to_string(), DECK[1]),
            ])
        }));
        let a_arm = BINDINGS[6].2[0];
        let b_arm = BINDINGS[6].2[1];
        let a_grid = BINDINGS[7].2[0];
        let b_grid = BINDINGS[7].2[1];
        lines.extend([
            Line::default(),
            heading("T Playground"),
            "Stop both decks and cancel queues.".into(),
            "Each track needs a grid and a beat".into(),
            "left after its launch cue.".into(),
            Line::default(),
            "A/J play or pause each deck.".into(),
            "Z matches A to B. M matches B to A.".into(),
            "During playback Sync snaps to the".into(),
            "nearest beat and matches tempo.".into(),
            "Sync uses re-pitch. Cue resets it.".into(),
            "Both grids required. Cancel any".into(),
            "queue before matching tempo.".into(),
            "V switches views. N changes colors.".into(),
            "Pixels in Ghostty, Rex or Kitty.".into(),
            "Use 36×18 for mixer, 36×15 in Prep.".into(),
            "Rex needs rex and jq on PATH.".into(),
            heading("Queue a launch"),
            "Y chooses next bar or next beat.".into(),
            "Repeat the queue key to cancel.".into(),
            "Starts at launch cue or grid start.".into(),
            "Set both grids and play a deck.".into(),
            format!("Press {b_arm} for B or {a_arm} for A.").into(),
            "Raise its fader after launch.".into(),
            "Re-pitch matches tempo and changes".into(),
            "pitch. Nudge while synced.".into(),
            Line::default(),
            heading("Prepare a loaded track"),
            "On grid conflicts use ↑↓ and Enter.".into(),
            "Esc cancels. Automatic is temporary.".into(),
            "Saved keeps its cue and drift.".into(),
            "In temporary Prep, Y replaces both".into(),
            "the saved grid and cue.".into(),
            "Auto grid for steady 4/4, 95–155.".into(),
            "Check beat 1 and drift by ear.".into(),
            "Weak pulse? Set a manual grid.".into(),
            "1–4 zoom. P pages or scrolls.".into(),
            "V cells/pixels. N changes colors.".into(),
            "Click or drag overview to seek.".into(),
            format!("{a_grid} opens A. {b_grid} opens B.").into(),
            "←/→ seek 10 ms. ↑/↓ seek 1 s.".into(),
            "PgUp/PgDn seek 10 s. Home/End jump.".into(),
            "Space plays/pauses. +/- set level.".into(),
            "T BPM [seconds]. Enter confirms.".into(),
            "B opens the detected BPM for review.".into(),
            "G sets Grid Start here. Confirm BPM.".into(),
            ",/. move grid 10 ms. [/] move 1 beat".into(),
            "C selects the nearest trusted bar.".into(),
            "X clears cue. Y saves or retries.".into(),
            "M toggles the click. Esc exits.".into(),
            "0 makes the nearest beat beat one.".into(),
            Line::default(),
            heading("Recover a blocked load"),
            "Lower its fader to zero and wait".into(),
            "for the fade. D/L cancels a queue.".into(),
            "Retry from the same WAV result.".into(),
        ]);
        if self.scene.active() {
            lines = scene::HELP.iter().copied().map(Line::from).collect();
        }
        if body.width < 36 {
            frame.render_widget(Paragraph::new("Resize for help. Esc Back"), body);
            return;
        }
        let max = lines.len().saturating_sub(usize::from(body.height)) as u16;
        let scroll = self.help_scroll.as_mut().expect("help is open");
        *scroll = (*scroll).min(max);
        chrome::rows(frame, body, lines.into_iter().skip(usize::from(*scroll)));
    }

    fn playground_hint(&self, positions: [TrackPosition; 2]) -> &'static str {
        if self.loading.is_some() {
            "Wait for loading to finish"
        } else if self.tracks[0].is_none() {
            "Tab Tracks · 1 Load A"
        } else if self.tracks[1].is_none() {
            "Tab Tracks · 2 Load B"
        } else if positions.iter().any(|p| p.armed) {
            "Cancel queued starts with D or L"
        } else if positions.iter().any(|p| p.playing) {
            "Pause both decks before T"
        } else if self.tracks.iter().flatten().any(|t| t.prep.is_none()) {
            "Set both grids in Prep (F or ;)"
        } else {
            "Open paused · Space starts both"
        }
    }

    fn remaining(&self, i: usize, pos: TrackPosition, rate: u32) -> usize {
        let Some(track) = &self.tracks[i] else {
            return 0;
        };
        let speed = self.mix_view(i, track, pos, rate, None).frames_per_second;
        (track.length.saturating_sub(pos.cursor) as f64 / speed).ceil() as usize
    }

    #[cfg(test)]
    fn draw(
        &mut self,
        frame: &mut Frame,
        rate: u32,
        positions: [TrackPosition; 2],
        channels: [ChannelStatus; 2],
    ) {
        self.draw_at(
            frame,
            rate,
            positions,
            channels,
            positions.map(|p| p.source_frame()),
        );
    }

    fn draw_at(
        &mut self,
        frame: &mut Frame,
        rate: u32,
        positions: [TrackPosition; 2],
        channels: [ChannelStatus; 2],
        audible_cursors: [f64; 2],
    ) {
        chrome::paint(
            frame,
            channels,
            std::array::from_fn(|i| {
                let pos = positions[i];
                if let Some(track) = &self.tracks[i] {
                    let state = track.status(pos);
                    chrome::Reel {
                        title: &track.name,
                        status: format!("{state}   {}s left", self.remaining(i, pos, rate)),
                        seconds: audible_cursors[i] / f64::from(rate),
                    }
                } else {
                    chrome::Reel {
                        title: "Empty",
                        status: format!("{} Load from results", i + 1),
                        seconds: 0.,
                    }
                }
            }),
        );
        if self.help_scroll.is_some() {
            self.draw_help(frame);
            return;
        }
        let area = chrome::body(frame.area());
        if !Self::fits(area.width, area.height) {
            frame.render_widget(Paragraph::new("Resize to 36 × 12. Ctrl+C Quit"), area);
            return;
        }

        if self.choosing()
            && let Some(Loading {
                deck,
                name,
                stage: LoadStage::Decoding(_, Some(choice)),
            }) = &self.loading
        {
            chrome::rows(frame, area, choice.lines(*deck, name, channels, rate));
            return;
        }
        if let Focus::Prep(view) = &self.focus {
            self.draw_prep(frame, view, rate, positions[view.deck as usize]);
            return;
        }
        if self.scene.state != 0 {
            self.scene.draw(frame, rate, self, positions, channels);
            return;
        }
        let browse = matches!(self.focus, Focus::Results | Focus::Search);
        let show_overview = area.height >= 14;
        let tall = !browse && !self.detail_classic && area.height >= 18;
        let wave_rows = if tall {
            Self::mix_lane(frame.area(), 0).height
        } else {
            2
        };
        let pixels = self.show_live_pixels(area.width, frame.area().height);
        let deck_height = 2 + wave_rows + u16::from(show_overview);
        // The cassette already shows empty decks. Give those rows to the library.
        let deck_rows = self.tracks.each_ref().map(|t| {
            if browse && t.is_none() {
                if chrome::has_cassette(frame.area()) {
                    0
                } else {
                    1
                }
            } else {
                deck_height
            }
        });
        let [header, a, b, footer] = Layout::vertical([
            Constraint::Length(3),
            Constraint::Length(deck_rows[0]),
            Constraint::Length(deck_rows[1]),
            Constraint::Min(1),
        ])
        .areas(area);
        let notice = self.loading.as_ref().map_or_else(
            || self.notice.clone(),
            |load| format!("{} loading {}", deck_name(load.deck), load.name),
        );
        let timing = match self.timing {
            LaunchTiming::Bar => "Bar",
            LaunchTiming::Beat => "Beat",
        };
        let path = || {
            self.folder.as_ref().map_or_else(String::new, |path| {
                input_line("", &folders::display(path.as_os_str()), area.width)
            })
        };
        let status = if self.scans.pending() {
            "Opening folder…"
        } else if !self.folder_notice.is_empty() {
            &self.folder_notice
        } else {
            &notice
        };
        let hints = match &self.focus {
            Focus::Search => [
                Line::styled(
                    input_line("Search > ", &self.query, area.width),
                    rail(AMBER),
                ),
                Line::styled("Enter/Esc Results · Ctrl+C Quit", rail(ICE)),
                if status.is_empty() {
                    Line::styled(path(), DECK[0])
                } else {
                    Line::styled(status, AMBER)
                },
            ],
            Focus::Prep(_) => unreachable!(),
            Focus::Results => {
                let wide = area.width >= 72;
                let keys = if wide {
                    Line::from(vec![
                        chrome::key(" TRACKS ", ICE),
                        Span::raw("  ↑↓ Pick   "),
                        chrome::key("1", DECK[0]),
                        Span::raw(" Load A  "),
                        chrome::key("2", DECK[1]),
                        Span::raw(" Load B   "),
                        chrome::key("Enter", ICE),
                        Span::raw(" Open   "),
                        chrome::key("/", ICE),
                        Span::raw(" Find   "),
                        chrome::key("?", ICE),
                        Span::raw(" Help"),
                    ])
                    .style(rail(ICE))
                } else if status.is_empty() {
                    Line::styled("↑↓ Pick  1 Load A  2 Load B  ? Help", rail(AMBER))
                } else {
                    Line::styled("↑↓ 1 Load A 2 Load B Enter / BS Up ?", rail(AMBER))
                };
                let context = if !status.is_empty() {
                    Line::styled(status, rail(AMBER))
                } else if !self.query.is_empty() {
                    Line::styled(
                        input_line(
                            if wide {
                                "Tab Mixer   / Filter · "
                            } else {
                                "Enter Open BS Up / "
                            },
                            &self.query,
                            area.width,
                        ),
                        rail(ICE),
                    )
                } else {
                    Line::styled(
                        if wide {
                            " Backspace Up   Tab Mixer   Ctrl+C Quit"
                        } else {
                            "Enter Open Backspace Up /Find Tab"
                        },
                        rail(ICE),
                    )
                };
                [keys, context, Line::styled(path(), DECK[0])]
            }
            Focus::Playback => {
                let mode = if pixels {
                    "Cells"
                } else if self.detail_classic && self.graphics {
                    "Pixels"
                } else if self.detail_classic {
                    "Cells"
                } else {
                    "Classic"
                };
                let controls = if area.width >= 72 {
                    Line::from(vec![
                        chrome::key("T", AMBER),
                        Span::raw(" Playground  "),
                        chrome::key("Tab", ICE),
                        Span::raw(" Tracks  "),
                        chrome::key("/", ICE),
                        Span::raw(" Find  "),
                        chrome::key("Y", ICE),
                        Span::raw(format!(" {timing}  ")),
                        chrome::key("V", ICE),
                        Span::raw(format!(" {mode}  ")),
                        chrome::key("N", ICE),
                        Span::raw(format!(" {}  ", self.palette_name())),
                        chrome::key("?", ICE),
                        Span::raw(" Help ^C"),
                    ])
                } else if footer.height == 1 && !notice.is_empty() {
                    Line::from(format!("T Playground 2 grids · Tab Y {timing} ?"))
                } else {
                    Line::from(format!("T Playground Tab Y {timing} ? Help"))
                };
                [
                    controls.style(rail(ICE)),
                    transport_keys(0, positions[0], area.width),
                    transport_keys(1, positions[1], area.width),
                ]
            }
        };
        chrome::rows(frame, header, hints);

        for (index, deck_area) in [a, b].into_iter().enumerate() {
            if deck_area.is_empty() {
                continue;
            }
            let label = ["A", "B"][index];
            if deck_area.height == 1 {
                chrome::rows(
                    frame,
                    deck_area,
                    [Line::styled(format!(" {label}  Empty"), rail(DECK[index]))],
                );
                continue;
            }
            let color = DECK[index];
            let position = positions[index];
            let mut lines = Vec::new();
            if let Some(track) = &self.tracks[index] {
                let status = if position.armed {
                    let wait = self.launch_wait as f64 / f64::from(rate);
                    Span::styled(
                        if area.width < 50 {
                            format!("Q{wait:.1}s")
                        } else {
                            format!("Queued {wait:.2}s")
                        },
                        AMBER,
                    )
                } else {
                    Span::raw(track.status(position))
                };
                let native_bpm = track.prep.map_or(0, |prep| prep.bpm);
                let effective_bpm = if position.bpm_milli == 0 {
                    native_bpm
                } else {
                    position.bpm_milli
                };

                let remaining = self.remaining(index, position, rate);
                let bpm = if effective_bpm == 0 {
                    "—".into()
                } else {
                    (f64::from(effective_bpm) / 1000.0).to_string()
                };
                lines.push(chrome::deck_strip(
                    index,
                    status,
                    remaining,
                    &bpm,
                    &track.name,
                    track.bar_label == "Check beat 1",
                    deck_area.width,
                ));
                let grid = track
                    .prep
                    .map(|prep| BeatGrid::new(rate, prep.bpm, Prep::frame(prep.anchor, rate)));
                let view = self.mix_view(index, track, position, rate, grid.as_ref());
                track.append_detail(
                    &mut lines,
                    &view,
                    deck_area.width,
                    wave_rows,
                    color,
                    Detail::mode(pixels, tall),
                );
                if show_overview {
                    lines.push(track.wave.overview(
                        deck_area.width,
                        track.length,
                        position.cursor,
                        chrome::OVERVIEW[index],
                    ));
                }
            } else {
                lines.push(Line::from(vec![
                    Span::styled(label, Style::new().bg(color).fg(chrome::BG)),
                    Span::raw(" Empty"),
                ]));
                let hint = if self
                    .loading
                    .as_ref()
                    .is_some_and(|load| load.deck as usize == index)
                {
                    "Loading WAV…".into()
                } else {
                    format!("Tab Tracks · {} Load {label}", index + 1)
                };
                lines.resize(1 + usize::from((wave_rows - 1) / 2), Line::default());
                lines.push(Line::styled(hint, ICE).centered());
                lines.resize(usize::from(deck_height - 1), Line::default());
            }
            lines[0].style = rail(color);
            lines.push(mixer_line(
                channels[index],
                &mixer_keys(index, 0, 1),
                &mixer_keys(index, 2, 3),
                color,
                area.width,
            ));
            chrome::rows(frame, deck_area, lines);
            if pixels
                && self.tracks[index]
                    .as_ref()
                    .is_some_and(|track| track.spectrum.is_some())
            {
                let lane = Self::mix_lane(frame.area(), index as u16);
                chrome::image_lane(frame, lane.y, lane.height, Some((lane.width / 4, ICE)));
            }
        }

        if !browse {
            if footer.height > 0 {
                let mut lines = Vec::new();
                if !notice.is_empty() {
                    lines.push(Line::styled(notice, rail(AMBER)));
                }
                let hint = self.playground_hint(positions);
                let label = if area.width >= 50 {
                    "T Playground  ·  "
                } else {
                    "T · "
                };
                lines.push(Line::styled(format!("{label}{hint}"), rail(ICE)));
                chrome::rows(frame, footer, lines);
            }
        } else {
            let results = footer;
            let empty = if self.scans.pending() {
                "Scanning…"
            } else if self.query.is_empty() {
                "Empty · Backspace Up"
            } else {
                "No matches"
            };
            let mut block = Block::bordered()
                .border_style(Style::new().fg(chrome::DIM))
                .title(Line::styled(
                    format!(" Folders & WAVs ({}) ", self.matches.len()),
                    rail(ICE),
                ));
            if area.width >= 72
                && !self.query.is_empty()
                && matches!(self.focus, Focus::Results)
                && !status.is_empty()
            {
                block = block.title_bottom(Line::styled(
                    input_line(" / Filter  ", &self.query, area.width - 2),
                    rail(AMBER),
                ));
            }
            let inner = block.inner(results);
            if results.height < 3 {
                let selected = self
                    .matches
                    .get(self.selected)
                    .map_or_else(|| empty.to_owned(), |&i| self.entries[i].label());
                frame.render_widget(selected_result(&selected, results.width), results);
                return;
            }
            frame.render_widget(block, results);
            let visible = usize::from(inner.height);
            let start = self.selected.saturating_sub(visible.saturating_sub(1));
            let lines = if self.matches.is_empty() {
                vec![Line::from(empty)]
            } else {
                self.matches
                    .iter()
                    .enumerate()
                    .skip(start)
                    .take(visible)
                    .map(|(row, &index)| {
                        let entry = &self.entries[index];
                        if row == self.selected {
                            selected_result(&entry.label(), inner.width)
                        } else {
                            Line::styled(
                                format!("  {}", entry.label()),
                                if entry.directory { AMBER } else { ICE },
                            )
                        }
                    })
                    .collect()
            };
            chrome::rows(frame, inner, lines);
        }
    }
}

fn advance_frame(previous: Instant, period: Duration) -> Instant {
    let next = previous + period;
    let now = Instant::now();
    if next < now { now + period } else { next }
}

fn selected_result(label: &str, width: u16) -> Line<'static> {
    let mut text = String::from("> ");
    let span = Span::raw(label);
    let mut left = usize::from(width).saturating_sub(2);
    if span.width() > left {
        left = left.saturating_sub(1);
        for glyph in span.styled_graphemes(Style::new()) {
            let Some(rest) = left.checked_sub(Span::raw(glyph.symbol).width()) else {
                break;
            };
            text.push_str(glyph.symbol);
            left = rest;
        }
        text.push('…');
    } else {
        text.push_str(label);
    }
    Line::styled(text, chrome::selected())
}

fn input_line(label: &str, value: &str, width: u16) -> String {
    let mut available = usize::from(width).saturating_sub(Span::raw(label).width());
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
            spectrum: None,
            prep: grid.map(|(bpm, anchor)| Prep {
                bpm,
                anchor: anchor as f64 / f64::from(rate),
                cue: None,
            }),
            saved_record: None,
            temporary: false,
            drift: vec![],
            suggestion: None,
            record: None,
            read_notice: String::new(),
            bar_label: "Manual",
        };
        let mut library = Library {
            tracks: [
                Some(make_track("Intro.wav", Some((123_456, downbeat)))),
                Some(make_track("Bass.wav", None)),
            ],
            folder: Some("/music".into()),
            folder_state: None,
            folder_notice: String::new(),
            scans: Jobs::new(),
            saves: Jobs::new(),
            entries: vec![Entry {
                directory: false,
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
            detail_pixels: false,
            detail_classic: true,
            graphics: false,
            live_pixels: false,
            revisions: [0; 2],
            detail_zoom: 1,
            timing: LaunchTiming::Bar,
            launch_wait: 0,
            detail_page: true,
            scene: Default::default(),
            detail_spectrum: true,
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
        assert!(row(&cue, 3).contains("A Paused"));
        assert!(row(&cue, 7).contains("B Paused"));
        assert!(row(&cue, 6).contains("Vol Q/W"));
        assert!(row(&cue, 10).contains("Vol U/I"));
        assert_eq!(row(&cue, 9), " ".repeat(36));
        assert_eq!(cue[(9, 4)].symbol(), "▁");
        assert_eq!(cue[(9, 4)].fg, Color::Rgb(39, 233, 255));
        assert_eq!(cue[(9, 8)].fg, Color::Rgb(255, 91, 181));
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
        assert!(row(&playing, 1).contains("Enter Open Backspace Up /Find Tab"));
        assert!(row(&playing, 2).starts_with("/music"));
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
        assert!(row(&footer_at_fourteen, 0).contains("T Playground 2 grids"));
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
    fn mixer_bindings_and_graphics_follow_focus() {
        let mut library = Library::open(std::env::current_dir().unwrap()).unwrap();
        library.focus = Focus::Playback;
        library.graphics = false;
        let (mut commands, mut receive) = RingBuffer::new(8);
        let mut press = |lib: &mut Library, key| {
            lib.key(
                KeyEvent::new(KeyCode::Char(key), KeyModifiers::NONE),
                8000,
                &mut commands,
            );
        };
        for key in "ajdzmylvvv".chars() {
            press(&mut library, key);
        }
        for expected in [
            Command::Toggle(Deck::A),
            Command::Toggle(Deck::B),
            Command::QueueDeck(Deck::A, LaunchTiming::Bar),
            Command::Sync(Deck::A),
            Command::Sync(Deck::B),
            Command::QueueDeck(Deck::B, LaunchTiming::Beat),
        ] {
            assert!(receive.pop().unwrap() == expected);
        }
        assert!(!library.show_live_pixels(80, 24));
        library.graphics = true;
        press(&mut library, 'v');
        assert!(library.show_live_pixels(80, 24));
        assert!(!library.show_live_pixels(80, 12));
        press(&mut library, '?');
        assert!(!library.show_live_pixels(80, 24));
        press(&mut library, 'a');
        press(&mut library, '?');
        press(&mut library, '/');
        for key in "zym".chars() {
            press(&mut library, key);
        }
        assert_eq!(library.query, "zym");
        assert!(receive.pop().is_err());
    }

    struct RemoveFolder(PathBuf);
    impl Drop for RemoveFolder {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    fn sandbox(label: &str) -> RemoveFolder {
        let path = std::env::temp_dir().join(format!("breaking-hz-{label}-{}", std::process::id()));
        std::fs::create_dir(&path).unwrap();
        RemoveFolder(path.canonicalize().unwrap())
    }

    fn settle(library: &mut Library) {
        let deadline = Instant::now() + Duration::from_secs(2);
        while library.scans.pending() || library.saves.pending() {
            assert!(Instant::now() < deadline);
            library.poll_folders();
            std::thread::sleep(Duration::from_millis(1));
        }
    }

    #[test]
    fn cue_in_browser_replaces_folder_warning() {
        let mut library = Library::new(None);
        let (mut commands, mut receive) = RingBuffer::new(1);
        library.folder_notice = "Cannot open folder".into();
        library.key(
            KeyEvent::new(KeyCode::Char('s'), KeyModifiers::NONE),
            48000,
            &mut commands,
        );
        assert!(matches!(receive.pop(), Ok(Command::Cue(Deck::A))));
        assert!(library.folder_notice.is_empty());
    }

    #[test]
    fn quitting_flushes_latest_folder_after_slow_previous_write() {
        let root = sandbox("flush");
        let file = root.0.join("last-folder");
        let mut library = Library::new(None);
        let old = file.clone();
        library.saves.request(move || {
            std::thread::sleep(Duration::from_millis(1100));
            folders::remember(&old, std::path::Path::new("/old"))
        });
        library.poll_folders();
        let latest = file.clone();
        library
            .saves
            .request(move || folders::remember(&latest, std::path::Path::new("/latest")));
        library.finish_save().unwrap();
        assert_eq!(std::fs::read(&file).unwrap(), b"/latest");
    }

    #[test]
    fn unavailable_music_drive_is_remembered_until_user_navigates() {
        let root = sandbox("reconnect");
        let file = root.0.join("state/last-folder");
        let drive = root.0.join("music drive");
        folders::remember(&file, &drive).unwrap();
        let fallback = folders::initial(None, Some(&file), &root.0).unwrap();
        let mut library = Library::new(None);
        library.folder_state = Some(file.clone());
        library.scans.request(move || Ok(fallback));
        settle(&mut library);
        assert_eq!(library.folder.as_ref(), Some(&root.0));
        std::fs::create_dir(&drive).unwrap();
        assert_eq!(
            folders::initial(None, Some(&file), &root.0).unwrap().folder,
            drive
        );
        let other = root.0.join("other");
        std::fs::create_dir(&other).unwrap();
        let next = other.clone();
        library.scans.request(move || folders::scan(next));
        settle(&mut library);
        assert_eq!(
            folders::initial(None, Some(&file), &root.0).unwrap().folder,
            other
        );
    }

    #[test]
    fn launch_prefers_explicit_then_native_saved_path_then_current_directory() {
        use std::os::unix::ffi::OsStrExt;
        let root = sandbox("launch");
        let file = root.0.join("state/last-folder");
        let raw = root.0.join(std::ffi::OsStr::from_bytes(b"mix \xff\n"));
        folders::remember(&file, &raw).unwrap();
        assert_eq!(std::fs::read(&file).unwrap(), raw.as_os_str().as_bytes());
        std::fs::remove_file(&file).unwrap();
        let saved = if cfg!(target_os = "linux") {
            raw
        } else {
            root.0.join("mix 夜\n")
        };
        let explicit = root.0.join("other");
        std::fs::create_dir(&saved).unwrap();
        std::fs::create_dir(&explicit).unwrap();
        let launch = |arg: Option<&str>| {
            folders::initial(arg.map(PathBuf::from), Some(&file), &root.0).unwrap()
        };
        assert_eq!(launch(None).folder, root.0);
        folders::remember(&file, &saved).unwrap();
        assert_eq!(launch(Some("other")).folder, explicit);
        assert_eq!(launch(None).folder, saved);
        let fallback = launch(Some("missing"));
        assert_eq!(fallback.folder, saved);
        assert!(fallback.warning.contains("Requested"));
        std::fs::remove_dir(&saved).unwrap();
        let recovered = launch(None);
        assert_eq!(recovered.folder, root.0);
        assert!(recovered.warning.contains("Saved"));
        std::fs::write(&file, b"relative").unwrap();
        assert_eq!(launch(None).folder, root.0);
    }

    #[test]
    fn open_empty_folder_restore_child_and_recover_from_failed_navigation() {
        let root = sandbox("navigate");
        let music = root.0.join("music");
        let child = music.join("Z mixes");
        std::fs::create_dir_all(&child).unwrap();
        for n in 0..50 {
            std::fs::write(music.join(format!("{n}.wav")), []).unwrap();
        }
        std::fs::write(music.join("bad\x1b[2J\n.wav"), []).unwrap();
        std::fs::write(music.join("ignored.mp3"), []).unwrap();
        let mut library = Library::open(music.clone()).unwrap();
        let file = root.0.join("state/last-folder");
        library.folder_state = Some(file.clone());
        assert_eq!(library.entries.len(), 52);
        assert!(!library.entries[50].name.contains(char::is_control));
        let (mut commands, _) = RingBuffer::new(1);
        let mut press = |lib: &mut Library, code| {
            lib.key(KeyEvent::new(code, KeyModifiers::NONE), 8000, &mut commands);
        };
        press(&mut library, KeyCode::Char('/'));
        press(&mut library, KeyCode::Char('z'));
        press(&mut library, KeyCode::Enter);
        assert_eq!(library.entries[library.matches[0]].label(), "[DIR] Z mixes");
        press(&mut library, KeyCode::Char('1'));
        assert!(library.loading.is_none());
        press(&mut library, KeyCode::Enter);
        settle(&mut library);
        assert!(library.entries.is_empty() && library.query.is_empty());
        assert_eq!(
            folders::initial(None, Some(&file), &root.0).unwrap().folder,
            child
        );
        press(&mut library, KeyCode::Backspace);
        settle(&mut library);
        assert_eq!(library.selected, 51);
        std::fs::remove_dir(&child).unwrap();
        press(&mut library, KeyCode::Enter);
        settle(&mut library);
        assert!(library.folder_notice.contains("Cannot open"));
        assert_eq!(library.selected, 51);
        assert_eq!(library.folder.as_ref(), Some(&music));
        assert_eq!(
            folders::initial(None, Some(&file), &root.0).unwrap().folder,
            music
        );
    }

    #[test]
    fn late_scan_cannot_redirect_a_load_or_interrupt_playback() {
        use crate::engine::{Engine, Grid};
        let root = sandbox("switch");
        let music = root.0.join("music");
        let child = music.join("next");
        std::fs::create_dir_all(&child).unwrap();
        let mut wav = wav_header(32000);
        wav.extend([0, 32, 0, 32].repeat(8000));
        std::fs::write(music.join("a.wav"), wav).unwrap();
        std::fs::write(child.join("a.wav"), b"broken").unwrap();
        let mut lib = Library::open(music.clone()).unwrap();
        lib.folder_state = Some(root.0.join("state/last-folder"));
        let mut engine = Engine::local(Grid::new(8000));
        assert!(install(&mut lib, &mut engine, Deck::A, 8000));
        engine.render_stereo(64, |sample| assert_eq!(sample, [0.; 2]));
        engine.command(Command::Play(Deck::A));
        let (release, wait) = mpsc::channel();
        lib.scans.request(move || {
            wait.recv().unwrap();
            folders::scan(music)
        });
        lib.poll_folders();
        engine.render_stereo(256, |_| {});
        let (mut commands, mut mixer) = RingBuffer::new(1);
        let mut key = |code| {
            lib.key(KeyEvent::new(code, KeyModifiers::NONE), 8000, &mut commands);
        };
        key(KeyCode::Tab);
        key(KeyCode::Char('2'));
        key(KeyCode::Tab);
        key(KeyCode::Down);
        key(KeyCode::Enter);
        settle(&mut lib);
        assert_eq!(lib.folder.as_ref(), Some(&child));
        release.send(()).unwrap();
        let (mut loads, mut requests) = RingBuffer::new(1);
        let (_, mut results) = RingBuffer::new(1);
        let deadline = Instant::now() + Duration::from_secs(2);
        while lib.scans.busy() {
            assert!(Instant::now() < deadline);
            lib.poll_folders();
            std::thread::yield_now();
        }
        loop {
            lib.poll_load(8000, &mut loads, &mut results);
            if let Ok((deck, audio, _)) = requests.pop() {
                assert!(deck == Deck::B);
                assert_eq!(audio.samples.len(), 8000);
                break;
            }
            assert!(Instant::now() < deadline);
            std::thread::yield_now();
        }
        assert!(mixer.pop().is_err());
        engine.render_stereo(64, |sample| assert!(sample[0] > 0.1));
        assert_eq!(engine.track_positions()[0].cursor, 320);
        assert_eq!(lib.folder.as_ref(), Some(&child));
        assert!(lib.tracks[0].is_some());
    }

    pub(super) fn wav_header(length: u32) -> Vec<u8> {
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
        engine: &mut crate::engine::Engine,
        deck: Deck,
        rate: u32,
    ) -> bool {
        install_while(
            library,
            engine,
            deck,
            rate,
            |_| {},
            |_| panic!("Unexpected grid choice"),
        )
    }
    fn install_while(
        library: &mut Library,
        engine: &mut crate::engine::Engine,
        deck: Deck,
        rate: u32,
        mut render: impl FnMut(&mut crate::engine::Engine),
        mut choose: impl FnMut(&mut Library),
    ) -> bool {
        let (mut loads, mut requests) = RingBuffer::new(1);
        let (mut replies, mut results) = RingBuffer::new(1);
        library.begin_load(deck, rate);
        let deadline = std::time::Instant::now() + Duration::from_secs(2);
        let (deck, mut samples, grid) = loop {
            render(engine);
            library.poll_load(rate, &mut loads, &mut results);
            if library.choosing() {
                assert!(requests.pop().is_err());
                choose(library);
                if library.loading.is_none() {
                    assert!(requests.pop().is_err());
                    return false;
                }
            }
            if let Ok(request) = requests.pop() {
                assert!(request.0 == deck);
                break request;
            }
            assert!(std::time::Instant::now() < deadline);
            std::thread::sleep(Duration::from_millis(1));
        };
        let accepted = engine.load_analyzed(deck, &mut samples, grid);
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
    fn auto_grid_and_saved_timelines_load_independently() {
        use crate::engine::{Engine, Grid};
        let folder = std::env::temp_dir().join(format!("breaking-hz-grid-{}", std::process::id()));
        std::fs::create_dir(&folder).unwrap();
        let _cleanup = RemoveFolder(folder.clone());
        let state = folder.join("state");
        let audio = crate::tempo::rhythm(8000, 48, 125.35);
        let mut wav = wav_header(audio.len() as u32 * 4);
        for sample in audio.iter().flatten() {
            wav.extend(((sample * 32767.) as i16).to_le_bytes());
        }
        std::fs::write(folder.join("Beat.wav"), &wav).unwrap();
        let mut library = Library::open(folder).unwrap();
        library.record_directory = Some(state.clone());
        let path = record_path(&state, &wav);
        let mut engine = Engine::local(Grid::new(8000));
        assert!(install(&mut library, &mut engine, Deck::A, 8000));
        assert!(engine.track_positions()[0].bpm_milli.abs_diff(125350) < 100);
        assert!(!path.exists());

        let track = library.tracks[0].as_ref().unwrap();
        let auto = track.prep.unwrap();
        let auto_bar = track.bar_label;
        let with_cue = Prep {
            anchor: auto.anchor + 1e-10,
            cue: Some(auto.anchor + auto.bar_seconds()),
            ..auto
        };
        // A correction starting after this 48-second file changes no audio.
        with_cue
            .save_record(&path, &[0, 0, 0, 0, 0, 0, 0, 30, 60])
            .unwrap();
        assert!(install(&mut library, &mut engine, Deck::B, 8000));
        assert!(library.tracks[1].as_ref().unwrap().prep == Some(with_cue));
        with_cue.save(&path).unwrap();
        assert!(install(&mut library, &mut engine, Deck::B, 8000));
        assert!(library.tracks[1].as_ref().unwrap().prep == Some(with_cue));
        let (mut commands, mut receive) = RingBuffer::new(8);
        let mut press = |lib: &mut Library, code| {
            assert!(!lib.key(KeyEvent::new(code, KeyModifiers::NONE), 8000, &mut commands));
        };
        let prep = Prep {
            bpm: 120000,
            anchor: 0.25,
            cue: Some(24.25),
        };
        let offsets = [0, 10, 20, 30, 40, 50, 60];
        for drift in [&offsets[..], &[]] {
            prep.save_record(&path, drift).unwrap();
            let mut prompted = false;
            assert!(install_while(
                &mut library,
                &mut engine,
                Deck::A,
                8000,
                |_| {},
                |lib| {
                    prompted = true;
                    press(lib, KeyCode::Down);
                    press(lib, KeyCode::Enter);
                }
            ));
            assert!(prompted);
            let track = library.tracks[0].as_ref().unwrap();
            assert!(track.prep == Some(prep));
            assert_eq!(track.bar_label, "Saved");
            assert_eq!(track.drift, drift);
            // The curve consumes 801 input frames per 800 output frames.
            let expected = if drift.is_empty() {
                audio.len()
            } else {
                (audio.len() * 800).div_ceil(801)
            };
            assert_eq!(track.length, expected);
        }
        // Identical native grid, different applied drift.
        with_cue.save_record(&path, &offsets).unwrap();
        engine.command(Command::Play(Deck::A));
        let previous = library.revisions;
        assert!(!install_while(
            &mut library,
            &mut engine,
            Deck::B,
            8000,
            |e| {
                e.render_stereo(16, |_| {});
                assert!(e.track_positions()[0].playing);
            },
            |lib| {
                let mut terminal = Terminal::new(TestBackend::new(36, 12)).unwrap();
                terminal
                    .draw(|frame| {
                        lib.draw(frame, 8000, lib.positions, [ChannelStatus::default(); 2])
                    })
                    .unwrap();
                let screen = terminal
                    .backend()
                    .buffer()
                    .content
                    .iter()
                    .map(|c| c.symbol())
                    .collect::<String>();
                for text in [
                    "Deck B",
                    "Beat.wav",
                    "> Automatic",
                    auto_bar,
                    "Saved",
                    "drift adjusted",
                    "only with Saved",
                    "Esc Cancel",
                ] {
                    assert!(screen.contains(text), "{screen}");
                }
                let (mut quit_commands, _) = RingBuffer::new(1);
                assert!(lib.key(
                    KeyEvent::new(KeyCode::Char('c'), KeyModifiers::CONTROL),
                    8000,
                    &mut quit_commands
                ));
                for c in "12ajzmdl/?f;".chars() {
                    press(lib, KeyCode::Char(c));
                }
                assert!(receive.pop().is_err());
                press(lib, KeyCode::Char('w'));
                assert!(matches!(
                    receive.pop(),
                    Ok(Command::Fader(Deck::A, Step::Up))
                ));
                lib.focus = Focus::Search;
                press(lib, KeyCode::Char('B'));
                press(lib, KeyCode::Enter);
                assert_eq!(lib.query, "B");
                assert!(lib.choosing());
                lib.help_scroll = Some(0);
                press(lib, KeyCode::Esc);
                assert!(lib.choosing());
                press(lib, KeyCode::Esc);
            }
        ));
        assert_eq!(library.revisions, previous);
        assert!(engine.track_positions()[0].cursor > 0);
        assert!(library.tracks[1].as_ref().unwrap().prep == Some(with_cue));
        assert!(install_while(
            &mut library,
            &mut engine,
            Deck::B,
            8000,
            |_| {},
            |lib| {
                press(lib, KeyCode::Enter);
            }
        ));
        let track = library.tracks[1].as_ref().unwrap();
        assert!(track.temporary && track.prep == Some(auto));
        assert_eq!(track.bar_label, auto_bar);
        assert_eq!(track.length, audio.len());
        assert!(track.drift.is_empty());
        press(&mut library, KeyCode::Char(';'));
        press(&mut library, KeyCode::Char('.'));
        assert!(matches!(receive.pop(), Ok(Command::Prepare(Deck::B, _))));
        assert!(Prep::read_record(&path).unwrap() == Some((with_cue, offsets.to_vec())));
        with_cue
            .save_record(&path, &[0, 10, 20, 30, 40, 50, 61])
            .unwrap();
        press(&mut library, KeyCode::Char('y'));
        assert!(library.notice.contains("Reload"));
        assert!(receive.pop().is_err());
        with_cue.save_record(&path, &offsets).unwrap();
        press(&mut library, KeyCode::Char('y'));
        let (updated, curve) = Prep::read_record(&path).unwrap().unwrap();
        assert_eq!(updated.anchor, auto.anchor + 0.01);
        assert!(updated.cue.is_none() && curve.is_empty());
        assert!(!library.tracks[1].as_ref().unwrap().temporary);
    }

    #[test]
    fn malformed_record_survives_manual_edits_and_retry() {
        let folder = sandbox("broken-prep");
        let mut wav = wav_header(32000);
        wav.extend([0; 32000]);
        std::fs::write(folder.0.join("Quiet.wav"), &wav).unwrap();
        let mut library = Library::open(folder.0.clone()).unwrap();
        let state = folder.0.join("state");
        std::fs::create_dir(&state).unwrap();
        let path = record_path(&state, &wav);
        let invalid = "v2 120000 0 - 0 invalid";
        std::fs::write(&path, invalid).unwrap();
        library.record_directory = Some(state);
        let mut engine = crate::engine::Engine::local(crate::engine::Grid::new(8000));
        assert!(install(&mut library, &mut engine, Deck::A, 8000));
        assert!(library.notice.contains("unreadable"));
        let (mut commands, mut receive) = RingBuffer::new(4);
        for code in [
            KeyCode::Char('f'),
            KeyCode::Char('t'),
            KeyCode::Char('1'),
            KeyCode::Char('2'),
            KeyCode::Char('0'),
            KeyCode::Enter,
            KeyCode::Char('y'),
        ] {
            library.key(KeyEvent::new(code, KeyModifiers::NONE), 8000, &mut commands);
        }
        assert!(matches!(receive.pop(), Ok(Command::Prepare(Deck::A, _))));
        assert_eq!(std::fs::read_to_string(path).unwrap(), invalid);
    }

    #[test]
    fn suggestion_needs_confirmation_and_saved_grid_wins_on_both_decks() {
        use crate::engine::{Engine, Grid};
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
            },
            |_| panic!("Suggestion alone must not trigger a choice")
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
        use crate::engine::{Engine, Grid};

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
        assert!(row(4).contains('▀'));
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
        let mut engine = crate::engine::Engine::local(crate::engine::Grid::new(rate));
        let mut outgoing = vec![[0.25; 2]; rate as usize * 3];
        library.tracks[0] = Some(TrackView {
            name: "Outgoing.wav".into(),
            length: outgoing.len(),
            wave: LocalWave::new(&outgoing, rate),
            spectrum: None,
            prep: Some(Prep {
                bpm: 120_000,
                anchor: 0.0,
                cue: None,
            }),
            saved_record: None,
            temporary: false,
            drift: vec![],
            suggestion: None,
            record: None,
            read_notice: String::new(),
            bar_label: "Manual",
        });
        assert!(engine.load(Deck::A, &mut outgoing));
        engine.command(Command::Play(Deck::A));
        let accepted = engine.load_analyzed(deck, &mut buffer, prep);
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
        assert_eq!(buffer.samples, [[0.25, -0.25]; 2]);
        assert!(engine.load_analyzed(deck, &mut buffer, prep));
        assert_eq!(engine.channel_status()[1].fader, 0);
        assert_eq!(engine.track_positions()[1].encode(), 0);
        let positions = engine.track_positions();
        assert!(
            replies
                .push(LoadResult {
                    accepted: true,
                    armed: false,
                    drives_launch: false,
                    buffer
                })
                .is_ok()
        );
        library.poll_load(rate, &mut loads, &mut results);
        assert!(draw(&mut library, positions).contains("B Loaded 1s — BPM · C's 3rd ? Take.WAV"));

        let tap = |mixer: &mut Consumer<_>,
                   library: &mut Library,
                   commands: &mut Producer<_>,
                   engine: &mut crate::engine::Engine,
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
                    engine: &crate::engine::Engine| {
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
        for _ in 0..100 {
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

#[test]
fn launch_browser_scales_without_losing_selection_or_notices() {
    use ratatui::{Terminal, backend::TestBackend};
    let mut lib = Library::new(None);
    lib.folder = Some("music/音楽".into());
    let name = format!("{}🎧.wav", "音楽".repeat(80));
    lib.entries.push(Entry {
        path: name.clone().into(),
        directory: false,
        search_name: name.clone(),
        name,
    });
    lib.filter();
    let mut term = Terminal::new(TestBackend::new(36, 12)).unwrap();
    for (w, h) in [
        (210, 54),
        (130, 40),
        (80, 24),
        (36, 12),
        (37, 15),
        (130, 40),
    ] {
        term.backend_mut().resize(w, h);
        lib.folder_notice = "Folder unavailable".into();
        term.draw(|f| lib.draw(f, 8000, Default::default(), Default::default()))
            .unwrap();
        let b = term.backend().buffer();
        let text = b.content.iter().map(|c| c.symbol()).collect::<String>();
        for label in [
            "Folder unavailable",
            "music/音",
            "1 Load A",
            "2 Load B",
            "> 音",
        ] {
            assert!(text.contains(label), "{w} {label}");
        }
        // Even at 36×12 the empty decks leave space for a bordered list.
        let x = 1;
        let y = (0..h).find(|&y| b[(x, y)].symbol() == ">").unwrap();
        assert!(y + 3 < h);
        assert!(text.contains("Folders & WAVs (1)"));
        assert!(text.contains('…'));
        assert_eq!(b[(x, y)].bg, DECK[0]);
        assert_eq!(b[(w - x - 1, y)].bg, DECK[0]);
        if h >= 40 {
            assert!(text.contains("B H Z"));
            assert!(text.contains("( ─ ) ▓▓▒░░▒▓▓ ( ─ )"));
            // The headphone arches sit beyond the wordmark on both sides.
            for x in [9, w - 10] {
                assert_ne!(b[(x, 0)].fg, ICE);
            }
        } else {
            assert!(!text.contains("B H Z"));
            if h == 24 {
                assert!(text.contains('▀'));
            }
        }
    }
}
