use super::tests::wav_header;
use super::*;
use crate::engine::{Engine, Grid};
use crate::local::PreparedGrid;
use KeyCode::Char;
use ratatui::{Terminal, backend::TestBackend};
use rtrb::RingBuffer;

const BEAT: usize = 4000;
struct Pair {
    lib: Library,
    engine: Engine,
    audio: AudioState,
}
impl Pair {
    fn new() -> Self {
        Self::with_b(14000.)
    }
    fn with_b(b: f32) -> Self {
        let mut pair = Self::local(b, None);
        pair.fixture_toggle();
        pair
    }
    fn local(b: f32, solo: Option<usize>) -> Self {
        let mut engine = Engine::local(Grid::new(8000));
        let mut lib = Library::new(None);
        lib.focus = Focus::Playback;
        // Put A and B on opposite stereo channels to expose any muted leakage.
        for (i, deck) in [Deck::A, Deck::B].into_iter().enumerate() {
            if solo.is_some_and(|j| j != i) {
                continue;
            }
            let frames = 400000;
            let mut wav = wav_header(frames * 4);
            for n in 0..frames {
                let mut sample = [0i16; 2];
                sample[i] = ((n as f32 * 0.43).sin() * [14000., b][i]) as i16;
                for x in sample {
                    wav.extend(x.to_le_bytes());
                }
            }
            let mut item =
                loading::prepare(wav, format!("Deck {i}.wav"), None, 8000, &mpsc::channel().0)
                    .unwrap();
            let prep = Prep {
                bpm: [120000, 100000][i],
                anchor: 0.125,
                cue: Some([2.125, 2.525][i]),
            };
            item.view.prep = Some(prep);
            let grid = prep.engine(8000, item.audio.samples.len()).unwrap();
            assert!(engine.load_analyzed(deck, &mut item.audio, Some(grid)));
            lib.tracks[i] = Some(item.view);
        }
        Self {
            lib,
            engine,
            audio: AudioState::default(),
        }
    }
    // Seed both decks at their marked cues for the original DSP comparisons.
    fn fixture_toggle(&mut self) {
        self.engine.command(Command::Playground);
        self.advance(1);
    }
    fn tap(&mut self, code: KeyCode) {
        let (mut tx, mut rx) = RingBuffer::new(8);
        assert!(
            !self
                .lib
                .key(KeyEvent::new(code, KeyModifiers::NONE), 8000, &mut tx)
        );
        while let Ok(command) = rx.pop() {
            self.engine.command(command);
        }
        self.advance(1);
    }
    fn advance(&mut self, n: usize) {
        self.engine
            .render_stereo(n, |s| assert!(s.iter().all(|v| v.abs() < 1.)));
        self.engine.publish(&self.audio.panel);
        self.audio.dub.store(self.engine.dub_info(), Release);
        self.lib.scene.update(&self.audio);
    }
    fn render(&mut self) -> Vec<String> {
        self.render_size(36, 12)
    }
    fn render_size(&mut self, w: u16, h: u16) -> Vec<String> {
        let mut terminal = Terminal::new(TestBackend::new(w, h)).unwrap();
        terminal
            .draw(|frame| {
                self.lib.draw(
                    frame,
                    8000,
                    self.engine.track_positions(),
                    self.engine.channel_status(),
                )
            })
            .unwrap();
        let b = terminal.backend().buffer();
        (0..h)
            .map(|y| (0..w).map(|x| b[(x, y)].symbol()).collect())
            .collect()
    }
    fn faders(&self) -> [u8; 2] {
        self.engine.channel_status().map(|ch| ch.fader)
    }
}
use std::sync::atomic::Ordering::Release;

#[test]
fn paired_keys_and_compact_scene() {
    let mut p = Pair::new();
    let decks = p.engine.track_positions();
    assert_eq!(decks.map(|d| d.cursor), [17000, 20200]);
    assert!(decks.iter().all(|d| !d.playing && d.bpm_milli == 120000));
    assert_eq!(p.faders(), [100, 0]);
    p.tap(Char('7'));
    assert!(p.render()[7].contains("Ghost unavailable"));
    p.tap(Char('?'));
    p.tap(Char('3'));
    assert!(p.render()[0].contains("Help"));
    p.tap(KeyCode::Esc);
    p.tap(Char(' '));
    p.tap(Char('3'));
    p.advance(BEAT * 9);
    let held = p.faders();
    assert!(held.iter().all(|&x| x > 0 && x < 100));
    p.tap(KeyCode::Left);
    assert!(p.render()[5].contains("Hold → A"));
    p.tap(KeyCode::Right);
    p.tap(KeyCode::Down);
    p.tap(Char('4'));
    p.advance(BEAT * 5);
    assert_eq!(p.engine.channel_status().map(|ch| ch.bass_eq), [0, 100]);
    p.tap(Char('1'));
    p.advance(BEAT);
    p.tap(Char('2'));
    p.tap(Char('3'));
    assert!(p.render()[5].contains("Smooth → B"));
    p.advance(BEAT * 12);
    assert_eq!(p.faders(), [0, 100]);
    let lines = p.render();
    assert!(lines[0].contains("MIXER"));
    assert!(lines[7].contains("Tape") && lines[7].contains("Kept"));
    assert!(
        lines[8].contains(['▁', '▂', '▃', '▄', '▅', '▆', '▇', '█']) && lines[8].contains('·'),
        "{}",
        lines[8]
    );
    assert!(lines[9].contains("7 Ghost"));
    // A is now silent, but the hybrid still contains A.
    let mut peak = 0f32;
    p.engine
        .render_stereo(BEAT * 4, |s| peak = peak.max(s[0].abs()));
    assert!(peak > 0.02);
    p.tap(Char('7'));
    p.advance(BEAT * 2);
    assert!(p.render()[7].contains("Ghost") && p.render()[7].contains("Answer"));
    p.tap(Char('2'));
    p.advance(BEAT * 5);
    assert!(p.render()[7].contains("Kept"));
    p.tap(KeyCode::Esc);
    p.advance(200);
    p.engine.render_stereo(BEAT, |s| assert_eq!(s[0], 0.));
    p.tap(Char('3'));
    p.advance(BEAT * 9);
    p.tap(Char('3'));
    p.advance(BEAT * 12);
    assert_eq!(p.faders(), [100, 0]);
    p.tap(Char('7'));
    p.advance(BEAT);
    let mut ghost = 0f32;
    p.engine
        .render_stereo(BEAT * 4, |s| ghost = ghost.max(s[1].abs()));
    assert!(ghost > 0.01);
    p.tap(Char(' '));
    p.advance(200);
    p.engine.render_stereo(100, |s| assert_eq!(s, [0.; 2]));
    p.fixture_toggle();
    assert_eq!(p.engine.dub_info() >> 16 & 7, 0);
    assert_eq!(p.engine.track_positions().map(|d| d.cursor), [1000; 2]);
    p.fixture_toggle();
    p.tap(Char('7'));
    assert!(p.render()[7].contains("unavailable"));
}

#[test]
fn gestures_vary_keep_late_and_clear_to_dry() {
    let run = |key| {
        let mut p = Pair::new();
        p.tap(Char(' '));
        p.advance(500);
        p.tap(Char(key));
        p.advance(BEAT);
        let first = p.engine.dub_info() >> 22 & 3;
        p.tap(Char(key));
        p.advance(BEAT);
        let variation = p.engine.dub_info() >> 22 & 3;
        if key != 'x' {
            assert_ne!(variation, first);
        }
        let mut out = Vec::new();
        p.engine.render_stereo(11 * BEAT, |s| {
            out.push(s[0]);
        });
        p.tap(Char('2'));
        p.advance(4 * BEAT);
        if key != 'x' {
            assert!(p.render()[7].contains("Kept"));
            assert_eq!(p.engine.dub_info() >> 22 & 3, variation);
        }
        p.tap(Char('2'));
        p.advance(500);
        p.tap(KeyCode::Esc);
        p.advance(200);
        p.engine.render_stereo(BEAT * 5, |s| out.push(s[0]));
        out
    };
    let dry = run('x');
    let mut previous = &dry;
    let wet = ['1', '5', '6'].map(run);
    for audio in &wet {
        let delta = |other: &Vec<f32>| {
            audio
                .iter()
                .zip(other)
                .take(4 * BEAT)
                .map(|(x, y)| (x - y).abs())
                .fold(0f32, f32::max)
        };
        assert!(delta(previous) > 0.01 && delta(&dry) > 0.01);
        assert!(
            audio[11 * BEAT..] == dry[11 * BEAT..],
            "old tail after clear"
        );
        previous = audio;
    }
}

#[test]
fn pair_refusals_and_shorter_end() {
    let mut e = Engine::local(Grid::new(8000));
    let refuse = |e: &mut Engine, reason: TransportNotice| {
        e.command(Command::Playground);
        assert!(e.track_positions().iter().all(|d| !d.armed));
        assert_eq!(e.take_transport_notice().unwrap() as u64, reason as u64);
    };
    refuse(&mut e, TransportNotice::PairMissing);
    for d in [Deck::A, Deck::B] {
        assert!(e.load(d, &mut vec![[0.2; 2]; 8000]));
    }
    refuse(&mut e, TransportNotice::PairGrid);
    e.command(Command::SetGrid(Deck::A, 120000, 0));
    e.command(Command::Prepare(
        Deck::B,
        PreparedGrid {
            bpm: 120000,
            anchor: 0,
            cue: LaunchCue::Incompatible,
        },
    ));
    refuse(&mut e, TransportNotice::BadLaunchCue);
    e.command(Command::SetGrid(Deck::B, 120000, 7999));
    refuse(&mut e, TransportNotice::PairShort);
    e.command(Command::SetGrid(Deck::B, 120000, 4000));
    e.command(Command::Play(Deck::A));
    refuse(&mut e, TransportNotice::PairBusy);
    e.command(Command::Toggle(Deck::A));
    e.command(Command::Playground);
    e.command(Command::DubToggle);
    e.render_stereo(BEAT, |_| {});
    assert_eq!(e.track_positions().map(|d| d.cursor), [4000, 8000]);
    e.command(Command::DubToggle);
    e.render_stereo(100, |s| assert_eq!(s, [0.; 2]));
    assert!(e.track_positions().iter().all(|d| !d.playing));
}

#[test]
fn muted_record_cannot_affect_stereo_effects() {
    let capture = |b| {
        let mut p = Pair::with_b(b);
        p.tap(Char(' '));
        let mut audio = Vec::new();
        for key in ['1', '5', '6'] {
            p.tap(Char(key));
            p.engine.render_stereo(BEAT * 3, |s| audio.push(s));
        }
        audio
    };
    assert!(capture(0.) == capture(28000.), "muted B changed the output");
}

#[test]
fn muted_outgoing_deck_leaves_no_ghost_and_trim_survives() {
    let mut p = Pair::new();
    p.tap(Char(' '));
    p.tap(Char('3'));
    p.advance(9 * BEAT);
    for _ in 0..10 {
        p.tap(Char('q'));
    }
    p.tap(Char('u'));
    p.tap(Char('3'));
    p.advance(12 * BEAT);
    assert_eq!(p.faders(), [0, 90]);
    p.tap(Char('7'));
    assert!(p.render()[7].contains("Ghost unavailable"));
    p.fixture_toggle();
    p.advance(200);
    assert_eq!(p.engine.dub_info() >> 16 & 7, 0);
    assert!(p.engine.track_positions().iter().all(|d| !d.playing));
    assert_eq!(p.faders(), [100, 0]);
}

#[test]
fn playground_pixel_lanes_leave_room_for_controls_and_revert_on_resize() {
    let mut pair = Pair::new();
    pair.lib.graphics = true;
    pair.lib.live_pixels = true;
    pair.lib.detail_classic = false;
    let paused = pair.render_size(72, 24);
    let silent = paused.last().unwrap();
    assert!(silent.contains("C -0.0dB") && silent.contains('·') && !silent.contains('▮'));
    pair.tap(Char(' '));
    pair.advance(2000);
    for (w, h) in [(72, 24), (88, 30), (210, 58), (36, 12), (36, 28), (72, 24)] {
        let mut term = Terminal::new(TestBackend::new(w, h)).unwrap();
        term.draw(|frame| {
            pair.lib.draw(
                frame,
                8000,
                pair.engine.track_positions(),
                pair.engine.channel_status(),
            )
        })
        .unwrap();
        let buf = term.backend().buffer();
        let rows: Vec<String> = (0..h)
            .map(|y| (0..w).map(|x| buf[(x, y)].symbol()).collect())
            .collect();
        assert!(rows.iter().any(|r| r.contains("Scatter")));
        assert!(
            rows.iter()
                .any(|r| r.contains("Enter Smart") && r.contains("T Loop"))
        );
        assert!(rows.iter().any(|r| r.contains("9 Journey")));
        assert!(rows.iter().any(|r| r.contains("8 Quick")));
        if w >= 72 {
            assert!(rows.iter().any(|r| r.contains("8 Quick  9 Journey")));
        }
        let bottom = rows.last().unwrap();
        assert!(
            bottom.contains("C -0.0dB") && bottom.contains('▮'),
            "{w}x{h} {bottom}"
        );
        if w >= 72 {
            assert!(bottom.contains("HIGH"));
            assert!(
                rows.iter()
                    .any(|r| r.contains(", HIGH") && r.matches('%').count() == 3)
            );
            assert!(rows.iter().rev().take(3).any(|line| line.contains("A LOW")));
        }
        if let Some(stage) = scene::stage(w, h) {
            assert!(pair.lib.show_live_pixels(w, h));
            for i in 0..2 {
                let top = stage.deck_y(i);
                assert_eq!(buf[(w / 4, top)].symbol(), "│");
                assert!(
                    rows[usize::from(top + stage.rows + 1)].contains(if w >= 64 {
                        "Low EQ"
                    } else {
                        "Low "
                    })
                );
            }
        } else {
            assert!(!pair.lib.show_live_pixels(w, h));
        }
    }
}

#[test]
fn ghost_can_remember_audio_below_one_display_step() {
    let mut p = Pair::with_b(32.);
    p.tap(Char(' '));
    for _ in 0..2 {
        p.tap(Char('3'));
        p.advance(BEAT * 9);
        p.tap(Char('3'));
        p.advance(BEAT * 13);
    }
    assert_eq!(p.faders(), [100, 0]);
    p.tap(Char('7'));
    p.advance(BEAT * 2);
    assert!(p.render()[7].contains("Answer"));
    let mut peak = 0f32;
    p.engine
        .render_stereo(BEAT * 2, |s| peak = peak.max(s[1].abs()));
    assert!(peak > 1e-6, "quiet Ghost peak {peak}");
}

#[test]
fn master_key_and_keep_queue_in_compact_mode() {
    let mut p = Pair::new();
    p.tap(Char('c'));
    assert!(p.render()[11].contains("C BYPASS"));
    p.tap(Char('C'));
    assert!(p.render()[11].contains("C -0.0dB"));
    p.tap(Char(' '));
    p.tap(Char('5'));
    p.tap(Char('2'));
    assert!(p.render()[7].contains("Keep queued"));
    p.advance(BEAT);
    assert!(p.render()[7].contains("Kept"));
}

#[test]
fn live_plans_loop_and_reset_at_minimum_size() {
    let mut p = Pair::new();
    p.tap(Char(' '));
    p.tap(KeyCode::Enter);
    let lines = p.render();
    assert!(lines[5].contains("Smart → B Smooth"));
    assert!(lines[10].contains("8 Quick  B Hold  T Loop"));
    assert!(lines[7].contains("X Echo On"));
    p.tap(Char('x'));
    assert!(p.render()[7].contains("X Echo Off"));
    p.tap(KeyCode::Enter);
    assert!(p.render()[5].contains("Smart → B"));
    assert!(p.render()[10].contains("Already set  8 Quick"));
    p.advance(BEAT);
    p.tap(Char('b'));
    p.tap(KeyCode::Left);
    let lines = p.render();
    assert!(lines[5].contains("Hold → A · Tip Smooth"));
    assert!(lines[10].contains("Enter Finish  ← A  B →  T Loop"));
    p.tap(Char('9'));
    assert!(p.render()[5].contains("Journey → A"));
    p.tap(Char('8'));
    assert!(p.render()[5].contains("Quick → A"));
    p.tap(Char('t'));
    assert!(p.render()[5].contains("Armed"));
    p.tap(Char('b'));
    assert!(p.render()[5].contains("Hold → A"));
    p.tap(Char('t'));
    p.advance(8 * BEAT);
    assert!(p.render()[5].contains("Repeat"));
    assert!(p.render()[10].contains("Locked"));
    assert!(p.render()[8].contains("REPLAYING TWO BARS"));
    p.tap(Char(' '));
    p.advance(100);
    let paused = p.engine.track_positions();
    p.advance(BEAT);
    assert_eq!(
        p.engine.track_positions().map(|d| d.cursor),
        paused.map(|d| d.cursor)
    );
    p.tap(Char(' '));
    p.tap(KeyCode::Enter);
    assert!(p.render()[5].contains("Release+Smart"));
    p.advance(7 * BEAT);
    assert!(p.render()[5].contains("Smart → A"));
    p.tap(Char('t'));
    p.advance(4 * BEAT);
    assert!(p.render()[5].contains("Repeat"));
    p.tap(KeyCode::Esc);
    p.tap(Char('t'));
    p.advance(7 * BEAT);
    assert!(p.render()[5].contains("Armed"));
    p.advance(6 * BEAT);
    assert!(p.render()[5].contains("Repeat"));
    p.fixture_toggle();
    p.advance(100);
    p.fixture_toggle();
    p.tap(Char('t'));
    p.tap(Char(' '));
    p.advance(4 * BEAT);
    assert!(p.render()[5].contains("Armed"));
}

#[test]
fn compact_trade_keys_leads_and_refusals() {
    let mut p = Pair::new();
    p.tap(Char(','));
    assert!(p.render()[5].contains(",/. paused"));
    p.tap(Char(' '));
    p.tap(Char(','));
    p.advance(160);
    let rows = p.render();
    assert!(
        rows[6].contains(". Mid A") && rows[6].contains(", High B"),
        "{}",
        rows[6]
    );
    assert!(
        rows[6].contains("Low A100%") && rows[6].trim_end().ends_with(", High B 90%"),
        "{:?}",
        rows[6]
    );
    assert!(rows[8].contains(", Trade highs   . Trade mids"));
    assert!(rows[10].contains("Enter Finish") && rows[10].contains("T Loop"));
    p.tap(Char('.'));
    p.advance(160);
    assert!(p.render()[6].contains(". Mid B"));
    p.tap(KeyCode::Enter);
    p.tap(Char('.'));
    assert!(p.render()[5].contains(",/. locked"));
    let mut p = Pair::with_b(0.);
    p.tap(Char(' '));
    p.tap(Char(','));
    assert!(p.render()[5].contains("B highs quiet"));
    p.tap(Char('.'));
    assert!(p.render()[5].contains("B mids quiet"));
}

#[test]
fn repeat_displays_the_recorded_band_leaders_in_both_layouts() {
    let mut p = Pair::new();
    p.lib.graphics = true;
    p.lib.live_pixels = true;
    p.lib.detail_classic = false;
    p.tap(Char(' '));
    p.advance(BEAT);
    p.tap(Char('.'));
    p.tap(Char(','));
    p.advance(2 * BEAT);
    let first = p.render()[6].clone();
    p.advance(BEAT);
    p.tap(Char('.'));
    p.tap(Char(','));
    p.advance(2 * BEAT);
    let second = p.render()[6].clone();
    assert_ne!(first, second);
    p.tap(Char('t'));
    p.advance(5 * BEAT);
    assert!(p.render()[5].contains("Repeat"));
    assert_eq!(p.render()[6], first);
    assert!(
        p.render_size(88, 30)
            .iter()
            .any(|row| row.contains(". MID B") && row.contains(", HIGH B"))
    );
    p.tap(Char(' '));
    p.advance(BEAT);
    assert_eq!(p.render()[6], first);
    p.tap(Char(' '));
    p.advance(3 * BEAT);
    assert_eq!(p.render()[6], second);
    p.tap(Char('t'));
    p.advance(3 * BEAT);
    assert!(p.render()[5].contains("Hold"));
    assert_eq!(p.render()[6], second);
}

#[test]
fn journey_and_trade_labels_agree_when_mids_are_even() {
    let mut p = Pair::new();
    p.tap(Char(' '));
    p.audio.panel.data.store(50 << 8, Release);
    p.audio.panel.timeline.store(1 << 56, Release);
    p.lib.scene.update(&p.audio);
    let rows = p.render();
    assert!(rows[6].contains(". Mid = 50%"), "{}", rows[6]);
    assert!(rows[7].contains("MID ="), "{}", rows[7]);
}

fn screen(pair: &mut Pair, term: &mut Terminal<TestBackend>) -> ratatui::buffer::Buffer {
    term.draw(|frame| {
        pair.lib.draw(
            frame,
            8000,
            pair.engine.track_positions(),
            pair.engine.channel_status(),
        )
    })
    .unwrap();
    term.backend().buffer().clone()
}

fn row(buf: &ratatui::buffer::Buffer, y: u16) -> String {
    (0..buf.area.width).map(|x| buf[(x, y)].symbol()).collect()
}

#[test]
fn reels_follow_independent_source_positions_and_freeze_on_pause() {
    let mut p = Pair::new();
    p.fixture_toggle();
    p.advance(2000);
    let mut term = Terminal::new(TestBackend::new(130, 40)).unwrap();
    let mut reels = |pair: &mut Pair| {
        let b = screen(pair, &mut term);
        [57, 72].map(|x| b[(x, 9)].symbol().to_string())
    };
    let initial = reels(&mut p);
    p.tap(Char('a'));
    p.advance(1100);
    let moving = reels(&mut p);
    assert_ne!(moving[0], initial[0]);
    assert_eq!(moving[1], initial[1]);
    p.tap(Char('a'));
    let paused = reels(&mut p);
    p.advance(2400);
    assert_eq!(reels(&mut p), paused);
    p.tap(Char('j'));
    p.advance(1200);
    let other = reels(&mut p);
    assert_eq!(other[0], paused[0]);
    assert_ne!(other[1], paused[1]);
}

#[test]
fn mixer_scene_and_prep_keep_images_inside_detail_rows() {
    let mut p = Pair::new();
    let mut term = Terminal::new(TestBackend::new(130, 40)).unwrap();
    for graphics in [false, true] {
        p.lib.graphics = graphics;
        for (w, h) in [(210, 54), (130, 40), (80, 24)] {
            term.backend_mut().resize(w, h);
            let b = screen(&mut p, &mut term);
            let layout = scene::stage(w, h).unwrap();
            for i in 0..2 {
                let top = layout.deck_y(i);
                assert_eq!(b[(w / 4, top)].symbol(), if graphics { "│" } else { "▀" });
                assert_eq!(b[(0, top)].bg == Color::Reset, graphics);
                assert!(row(&b, top + layout.rows + 1).contains("Low EQ"));
            }
            assert!(row(&b, h - 1).contains("C -"));
            assert!(row(&b, chrome::body(b.area).y).contains("MIXER"));
            assert_eq!(row(&b, 8).contains("B H Z"), h >= 40);
        }
    }
    p.fixture_toggle();
    p.advance(2000);
    for (w, h) in [(210, 54), (130, 40), (80, 24), (36, 18)] {
        term.backend_mut().resize(w, h);
        for graphics in [true, false] {
            p.lib.graphics = graphics;
            let b = screen(&mut p, &mut term);
            for i in 0..2 {
                let stage = scene::stage(w, h).unwrap();
                let lane = Rect::new(0, stage.deck_y(i), w, stage.rows);
                for y in lane.y..lane.bottom() {
                    assert_eq!(b[(w / 4, y)].symbol(), if graphics { "│" } else { "▀" });
                    assert_eq!(b[(0, y)].bg == Color::Reset, graphics);
                }
                assert_eq!(b[(0, lane.bottom())].fg, chrome::OVERVIEW[i as usize]);
                assert!(row(&b, lane.bottom() + 1).contains("Low"));
            }
        }
        p.lib.graphics = true;
        p.tap(KeyCode::Tab);
        let b = screen(&mut p, &mut term);
        assert!(b.content.iter().all(|cell| cell.bg != Color::Reset));
        p.tap(Char('/'));
        assert!(row(&screen(&mut p, &mut term), chrome::body(b.area).y).contains("Search >"));
        p.tap(KeyCode::Esc);
        p.tap(Char('?'));
        let b = screen(&mut p, &mut term);
        assert!(b.content.iter().all(|cell| cell.bg != Color::Reset));
        p.tap(KeyCode::Esc);
        p.tap(Char('f'));
        let b = screen(&mut p, &mut term);
        let lane = Library::prep_lane(b.area);
        assert_eq!(b[(0, lane.y)].bg, Color::Reset);
        assert_eq!(b[(0, lane.bottom())].fg, chrome::OVERVIEW[0]);
        let (mut tx, mut rx) = RingBuffer::new(1);
        p.lib.detail_mouse(
            MouseEvent {
                kind: MouseEventKind::Down(MouseButton::Left),
                column: w / 2,
                row: lane.bottom(),
                modifiers: KeyModifiers::NONE,
            },
            w,
            h,
            &mut tx,
        );
        assert!(matches!(
            rx.pop(),
            Ok(Command::PrepTransport(Deck::A, Some(200000)))
        ));
        p.tap(Char('t'));
        assert!(row(&screen(&mut p, &mut term), lane.bottom() + 1).contains("BPM [seconds]"));
        p.tap(KeyCode::Esc);
        p.tap(KeyCode::Esc);
        p.tap(KeyCode::Tab);
    }
}

#[test]
fn active_reply_reserves_its_own_lane_before_master_meters() {
    let mut p = Pair::new();
    p.tap(Char(' '));
    p.tap(Char('5'));
    p.advance(BEAT);
    let mut term = Terminal::new(TestBackend::new(130, 40)).unwrap();
    for graphics in [false, true] {
        p.lib.graphics = graphics;
        let b = screen(&mut p, &mut term);
        let y = (0..40).find(|&y| row(&b, y).contains("1 Tape")).unwrap();
        assert!(row(&b, y - 1).contains("Scatter"));
        assert!(row(&b, 39).contains("C -"));
        if graphics {
            assert_eq!(b[(0, y + 1)].bg, Color::Reset);
            assert!(row(&b, y + 1).contains('│'));
        } else {
            assert!((y + 1..37).any(|line| b[(0, line)].fg == AMBER));
        }
    }
}

#[test]
fn deck_status_and_next_action_agree_on_pause() {
    let mut pair = Pair::new();
    pair.fixture_toggle();
    pair.advance(2000);
    pair.tap(Char('a'));
    pair.advance(1200);
    let mut term = Terminal::new(TestBackend::new(130, 40)).unwrap();
    let b = screen(&mut pair, &mut term);
    assert!(row(&b, 13).contains("A Ref"));
    assert!(
        !b.content
            .iter()
            .map(|c| c.symbol())
            .collect::<String>()
            .contains("A / J Play")
    );
    pair.tap(Char('a'));
    pair.advance(1000);
    let b = screen(&mut pair, &mut term);
    assert!(row(&b, 9).contains("Paused"), "{}", row(&b, 9));
    assert!(row(&b, 13).contains("A Paused"));
}

#[test]
fn compact_strip_reserves_track_and_grid_warning() {
    let mut pair = Pair::new();
    pair.fixture_toggle();
    pair.advance(2000);
    let t = pair.lib.tracks[0].as_mut().unwrap();
    t.name = "Rising Sun.wav".to_owned();
    t.bar_label = "Check beat 1";
    let mut term = Terminal::new(TestBackend::new(36, 12)).unwrap();
    let b = screen(&mut pair, &mut term);
    let strip = row(&b, 1);
    assert!(
        strip.contains("Rising") && strip.contains("beat 1"),
        "{strip}"
    );
}

#[test]
fn cassette_uses_the_audible_frame_for_each_deck() {
    let mut pair = Pair::new();
    let mut term = Terminal::new(TestBackend::new(130, 40)).unwrap();
    for (cursors, expected) in [
        ([720., 0.], "( ╱ ) ▓▓▒░░▒▓▓ ( ─ )"),
        ([0., 720.], "( ─ ) ▓▓▒░░▒▓▓ ( ╱ )"),
    ] {
        term.draw(|frame| {
            pair.lib.draw_at(
                frame,
                8000,
                pair.engine.track_positions(),
                pair.engine.channel_status(),
                cursors,
            )
        })
        .unwrap();
        let tape = row(term.backend().buffer(), 9);
        assert!(tape.contains(expected), "{tape}");
    }
}

#[test]
fn live_solo_effects_follow_the_audible_grid_and_space_only_resumes_that_deck() {
    for i in 0..2 {
        let beat = [4000, 4800][i];
        let mut p = Pair::local(14000., Some(i));
        p.tap(Char(['a', 'j'][i]));
        p.advance(1800);
        for key in ['1', '5', '6'] {
            let frame = p.engine.track_positions()[i].cursor;
            p.tap(Char(key));
            assert_eq!(p.engine.track_positions()[i].cursor, frame + 1);
            assert_eq!(p.faders()[i], 100);
            p.tap(Char('2'));
            let mut wet = 0f32;
            let mut dry = 0f32;
            let mut n = frame + 2;
            p.engine.render_stereo(2 * beat, |sample| {
                let expected = ((n as f32 * 0.43).sin() * 14000.) as i16 as f32 / 65536.;
                dry = dry.max(sample[i].abs());
                wet = wet.max((sample[i] - expected).abs());
                n += 1;
            });
            assert!(
                dry > 0.15 && wet > 0.001,
                "deck {i} key {key}, dry {dry} wet {wet}"
            );
            p.advance(1);
            assert!(p.render()[7].contains("Kept"));
            p.tap(Char('2'));
            p.tap(KeyCode::Esc);
            p.advance(100);
        }
        let meters = p.audio.panel.meters.load(Acquire).to_le_bytes();
        assert!(meters[3 * i..3 * i + 3].iter().all(|v| *v > 0));
        assert_eq!(&meters[3 * (1 - i)..3 * (1 - i) + 3], &[0; 3]);
        assert!(meters[6] > 0);
        p.tap(Char(' '));
        let stopped = p.engine.track_positions()[i].cursor;
        p.advance(200);
        assert_eq!(p.engine.track_positions()[i].cursor, stopped);
        p.tap(Char(' '));
        assert_eq!(
            p.engine.track_positions().map(|t| t.playing),
            [i == 0, i == 1]
        );
        p.tap(KeyCode::Tab);
        p.tap(Char('/'));
        for c in "123456789?bxt".chars() {
            p.tap(Char(c));
        }
        assert_eq!(p.lib.query, "123456789?bxt");
        assert_eq!(p.engine.dub_info() >> 16 & 7, 0);
    }
}

#[test]
fn live_bar_entry_kept_reply_loop_and_third_record() {
    let mut p = Pair::local(14000., None);
    p.tap(Char('a'));
    p.advance(2000);
    p.tap(Char('q'));
    p.tap(Char('e'));
    p.tap(Char('3'));
    assert!(p.engine.track_positions()[1].armed);
    p.tap(Char('l'));
    p.advance(16000);
    assert!(!p.engine.track_positions()[1].playing);
    p.tap(Char('3'));
    let wait = p.engine.launch_wait() as usize;
    p.advance(wait);
    assert_eq!(p.engine.track_positions()[0].cursor, 33000);
    assert_eq!(p.engine.track_positions()[1].cursor, 0);
    p.advance(1);
    let b = p.engine.track_positions()[1];
    assert_eq!((b.cursor, b.bpm_milli), (20201, 120000));
    let mut peak = 0f32;
    p.engine
        .render_stereo(4 * BEAT, |s| peak = peak.max(s[1].abs()));
    assert!(peak > 0.05);
    assert_eq!(p.faders(), [90, 100]);
    assert_eq!(p.engine.channel_status()[0].bass_eq, 90);
    p.tap(Char('5'));
    p.tap(Char('2'));
    p.tap(KeyCode::Enter);
    p.advance(BEAT);
    p.tap(Char('b'));
    let held = p.audio.panel.data.load(Acquire) & 0xffffff;
    p.advance(2 * BEAT);
    assert_eq!(held, p.audio.panel.data.load(Acquire) & 0xffffff);
    p.tap(Char('t'));
    p.advance(2 * BEAT);
    assert!(p.render()[5].contains("Repeat"));
    let at = p.engine.track_positions();
    p.advance(8 * BEAT);
    assert_eq!(
        at.map(TrackPosition::encode),
        p.engine.track_positions().map(TrackPosition::encode)
    );
    p.tap(KeyCode::Enter);
    p.advance(18 * BEAT);
    assert_eq!(p.faders(), [0, 100]);
    assert!(p.render()[7].contains("Kept"));
    let before = p.engine.track_positions()[1].cursor;
    p.tap(KeyCode::Tab);
    let folder = tests::sandbox("live-third");
    let mut third = wav_header(240000 * 4);
    for _ in 0..240000 {
        third.extend([0, 40, 0, 0]);
    }
    std::fs::write(folder.0.join("Third.wav"), third).unwrap();
    p.lib
        .install_listing(folders::scan(folder.0.clone()).unwrap());
    p.tap(Char('1'));
    assert!(p.lib.loading.is_some());
    assert!(tests::finish_install(
        &mut p.lib,
        &mut p.engine,
        Deck::A,
        8000,
        |engine| engine.render_stereo(32, |_| {}),
        |_| panic!("unexpected choice")
    ));
    assert_eq!(p.lib.tracks[0].as_ref().unwrap().name, "Third.wav");
    assert_eq!(p.faders(), [0, 100]);
    p.tap(Char('f'));
    p.tap(Char('t'));
    for _ in 0..12 {
        p.tap(KeyCode::Backspace);
    }
    for c in "96 0.01".chars() {
        p.tap(Char(c));
    }
    p.tap(KeyCode::Enter);
    p.tap(KeyCode::Esc);
    assert_eq!(p.engine.track_positions()[0].bpm_milli, 96000);
    p.tap(Char('8'));
    assert!(p.engine.track_positions()[0].armed);
    p.advance(9 * BEAT);
    assert_eq!(p.faders(), [100, 0]);
    assert!(p.engine.track_positions()[1].cursor > before);
    assert_eq!(p.engine.track_positions()[0].bpm_milli, 120000);
}

#[test]
fn live_layout_uses_audible_native_steps() {
    let mut p = Pair::local(14000., None);
    p.lib.tracks[0].as_mut().unwrap().name = "A".repeat(240);
    p.tap(Char('a'));
    p.advance(1999);
    for (w, h) in [(36, 12), (80, 24), (130, 40), (210, 54)] {
        let lines = p.render_size(w, h);
        let all = lines.join("\n");
        assert!(all.contains("001.1 ▄█▄▄ ▂▂▂▂ ▂▂▂▂ ▂▂▂▂"), "{w}x{h}");
        assert!(all.contains("Intro") && all.contains("1 Tape") && all.contains("T Loop"));
        assert!(lines.last().unwrap().contains('▮'));
        let mixer = chrome::header_rows(w, h) as usize;
        assert!(lines[mixer].contains("3 Blend"), "{w}x{h}");
        if w >= 72 {
            assert!(lines[mixer + 1].contains("A 001.1"));
        }
        if h >= 28 {
            assert!(lines[h as usize - 5].trim_end().ends_with("Nudge"));
        }
    }
}

#[test]
fn live_rejections_leave_transport_and_trims_intact() {
    let mut p = Pair::local(14000., None);
    p.tap(Char('a'));
    p.advance(3200);
    p.engine.command(Command::Prepare(
        Deck::B,
        PreparedGrid {
            bpm: 100000,
            anchor: 1000,
            cue: LaunchCue::Incompatible,
        },
    ));
    p.tap(KeyCode::Enter);
    assert!(matches!(
        p.engine.take_transport_notice(),
        Some(TransportNotice::BadLaunchCue)
    ));
    assert_eq!(p.faders(), [100, 0]);
    assert_eq!(p.engine.track_positions()[0].cursor, 3202);
    assert!(!p.engine.track_positions()[1].armed);
    p.tap(Char('j'));
    p.advance(900);
    p.tap(Char('9'));
    assert!(matches!(
        p.engine.take_transport_notice(),
        Some(TransportNotice::MatchTempo)
    ));
    assert_eq!(
        p.engine.track_positions().map(|pos| pos.cursor),
        [4104, 902]
    );
    p.tap(Char('m'));
    let before = p.engine.track_positions();
    p.tap(Char('9'));
    assert!(p.render()[5].contains("Journey"));
    let after = p.engine.track_positions();
    for i in 0..2 {
        let delta = after[i].source_frame() - before[i].source_frame();
        assert!((delta - [1., 1.2][i]).abs() < 0.005, "advance {delta}");
    }
}

#[test]
fn live_ungridded_solo_and_outgoing_end() {
    let mut p = Pair::local(14000., Some(0));
    p.engine = Engine::local(Grid::new(8000));
    assert!(p.engine.load(Deck::A, &mut vec![[0.4, 0.]; 25000]));
    p.tap(Char('a'));
    p.advance(500);
    p.tap(Char('1'));
    assert!(matches!(
        p.engine.take_transport_notice(),
        Some(TransportNotice::NeedGridA)
    ));
    p.engine.render_stereo(400, |s| assert_eq!(s, [0.2, 0.]));
    p.engine.command(Command::SetGrid(Deck::A, 120000, 0));
    assert!(p.engine.load_prepared(
        Deck::B,
        &mut vec![[0., 0.3]; 80000],
        Some(PreparedGrid {
            bpm: 100000,
            anchor: 0,
            cue: LaunchCue::GridStart
        })
    ));
    p.tap(Char('8'));
    assert!(p.engine.track_positions()[1].armed);
    p.advance(30000);
    assert_eq!(p.engine.track_positions().map(|t| t.playing), [false, true]);
    assert_eq!(p.faders(), [0, 100]);
    p.engine.render_stereo(200, |s| assert!(s[1] > 0.10));
}

#[test]
fn rejected_sync_and_unchanged_prep_preserve_a_kept_beat() {
    let mut p = Pair::local(14000., Some(0));
    p.tap(Char('a'));
    p.advance(1800);
    p.tap(Char('1'));
    p.tap(Char('2'));
    p.advance(2 * BEAT);
    assert!(p.render()[7].contains("Kept"));
    p.tap(Char('z'));
    assert!(matches!(
        p.engine.take_transport_notice(),
        Some(TransportNotice::SyncBlocked)
    ));
    assert!(p.render()[7].contains("Kept"));
    let grid = p.lib.tracks[0]
        .as_ref()
        .unwrap()
        .prep
        .unwrap()
        .engine(8000, 400000)
        .unwrap();
    p.engine.command(Command::Prepare(Deck::A, grid));
    p.advance(1000);
    assert!(p.render()[7].contains("Kept"));
}

#[test]
fn smart_supersedes_an_armed_solo_loop_before_the_launch_boundary() {
    let mut p = Pair::local(14000., None);
    p.tap(Char('a'));
    p.advance(10 * BEAT);
    p.tap(Char('t'));
    assert!(p.render()[5].contains("Armed"));
    p.tap(KeyCode::Enter);
    assert!(p.engine.track_positions()[1].armed);
    p.advance(4 * BEAT);
    assert!(p.engine.track_positions()[1].playing);
    assert!(!p.render()[5].contains("Repeat"));
}

#[test]
fn repeat_checks_the_shorter_playing_record_before_arming() {
    let mut p = Pair::local(14000., Some(0));
    assert!(p.engine.load_prepared(
        Deck::B,
        &mut vec![[0., 0.4]; 44000],
        Some(PreparedGrid {
            bpm: 120000,
            anchor: 1000,
            cue: LaunchCue::GridStart
        })
    ));
    p.tap(Char('a'));
    p.tap(Char('j'));
    p.advance(10 * BEAT);
    p.tap(Char('t'));
    assert!(matches!(
        p.engine.take_transport_notice(),
        Some(TransportNotice::PairShort)
    ));
}

#[test]
fn correlated_mix_releases_master_reduction_without_a_gain_step() {
    let mut e = Engine::local(Grid::new(8000));
    for d in [Deck::A, Deck::B] {
        assert!(e.load_prepared(
            d,
            &mut [[0.44; 2], [-0.44; 2]].repeat(80000),
            Some(PreparedGrid {
                bpm: 120000,
                anchor: 0,
                cue: LaunchCue::GridStart
            })
        ));
    }
    let audio = AudioState::default();
    e.command(Command::AutoEcho);
    e.command(Command::Toggle(Deck::A));
    e.render_stereo(100, |_| {});
    e.command(Command::Blend);
    e.render_stereo(9 * BEAT, |_| {});
    e.command(Command::SwapBass);
    e.render_stereo(4 * BEAT, |_| {});
    e.command(Command::Transition(crate::engine::Pace::Quick));
    let mut previous = None;
    let mut worst = 0f32;
    let mut attenuation = 0;
    for _ in 0..800 {
        e.render_stereo(64, |s| {
            if let Some(last) = previous {
                worst = worst.max(f32::abs(last - s[0].abs()));
            }
            previous = Some(s[0].abs());
        });
        e.publish(&audio.panel);
        attenuation = attenuation.max(audio.panel.meters.load(Acquire).to_le_bytes()[7]);
    }
    assert!(attenuation > 0, "fixture must engage Smart Master");
    assert!(worst < 0.005, "gain step {worst}, reduction {attenuation}");
    assert_eq!(audio.panel.meters.load(Acquire).to_le_bytes()[7], 0);
}

#[test]
fn same_tempo_restart_reanchors_the_two_bar_loop() {
    let mut p = Pair::local(14000., Some(0));
    p.tap(Char('a'));
    p.advance(400100);
    assert!(!p.engine.track_positions()[0].playing);
    p.tap(Char('a'));
    p.advance(2 * BEAT);
    p.tap(Char('t'));
    p.advance(6 * BEAT - 3);
    assert!(p.render()[5].contains("Armed"));
    p.advance(1);
    assert!(p.render()[5].contains("Repeat"));
    assert_eq!(p.engine.track_positions()[0].cursor, 1000);
}

fn constant_deck(engine: &mut Engine, deck: Deck, stereo: [f32; 2]) {
    assert!(engine.load_prepared(
        deck,
        &mut vec![stereo; 120000],
        Some(PreparedGrid {
            bpm: 120000,
            anchor: 0,
            cue: LaunchCue::GridStart
        })
    ));
}

fn repeating_solo() -> Engine {
    let mut e = Engine::local(Grid::new(8000));
    constant_deck(&mut e, Deck::A, [0.44; 2]);
    e.command(Command::Toggle(Deck::A));
    e.render_stereo(BEAT, |_| {});
    e.command(Command::LoopMix);
    e.render_stereo(7 * BEAT, |_| {});
    assert_eq!(e.track_positions()[0].cursor, 0);
    e
}

#[test]
fn pausing_before_return_keeps_the_mix_stopped_through_the_seam() {
    let mut e = repeating_solo();
    e.command(Command::LoopMix);
    e.render_stereo(8 * BEAT - 10, |_| {});
    e.command(Command::DubToggle);
    e.render_stereo(100, |_| {});
    e.render_stereo(256, |s| assert_eq!(s, [0.; 2]));
    assert!(!e.track_positions()[0].playing);
    e.command(Command::DubToggle);
    e.render_stereo(160, |_| {});
    assert!(e.track_positions()[0].cursor >= 8 * BEAT);
}

#[test]
fn escaping_a_paused_repeat_cannot_emit_the_parked_live_sample() {
    let mut e = repeating_solo();
    e.command(Command::DubToggle);
    e.render_stereo(100, |_| {});
    e.command(Command::Clear);
    e.render_stereo(256, |s| assert_eq!(s, [0.; 2]));
    e.command(Command::DubToggle);
    e.render_stereo(100, |_| {});
    e.render_stereo(100, |s| assert!(s[0] > 0.21));
}

#[test]
fn an_ungridded_replacement_cannot_inherit_the_last_stopped_reply() {
    let mut p = Pair::local(14000., Some(0));
    p.tap(Char('a'));
    p.advance(1800);
    p.tap(Char('1'));
    p.tap(Char('2'));
    p.advance(2 * BEAT);
    assert!(p.render()[7].contains("Kept"));
    p.tap(Char('a'));
    p.advance(200);
    assert!(p.engine.load(Deck::A, &mut vec![[0., 0.4]; 80000]));
    for _ in 0..10 {
        p.tap(Char('w'));
    }
    p.tap(Char('a'));
    p.advance(500);
    p.engine
        .render_stereo(4 * BEAT, |s| assert_eq!(s, [0., 0.2]));
}

#[test]
fn repeating_the_nudged_reference_wraps_on_its_shifted_bar() {
    for earlier in [true, false] {
        let mut e = Engine::local(Grid::new(8000));
        constant_deck(&mut e, Deck::B, [0.44; 2]);
        constant_deck(&mut e, Deck::A, [0.; 2]);
        e.command(Command::Sync(Deck::B));
        e.command(Command::Toggle(Deck::B));
        e.render_stereo(2 * BEAT, |_| {});
        e.command(Command::Nudge(Deck::B, earlier));
        e.render_stereo(8 * BEAT, |_| {});
        let at = e.track_positions()[1].cursor;
        assert_eq!(at, if earlier { 40040 } else { 39960 });
        e.command(Command::LoopMix);
        e.render_stereo(12 * BEAT - at, |_| {});
        assert_eq!(e.track_positions()[1].cursor, 4 * BEAT);
    }
}
