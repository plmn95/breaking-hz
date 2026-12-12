use super::*;
use crate::engine::{
    Gesture, Pace,
    dub::{slice, trade_notice},
};

use crate::chrome::{AMBER, BG, DECK, DIM};
pub(super) const HELP: &[&str] = &[
    "Playground   T returns to mixer",
    "Space starts or pauses both.",
    "D trades highs. F trades mids.",
    "Try D over A’s kick, F offbeat,",
    "then F again on the snare.",
    "L arms the loop. Wait for Repeat,",
    "then Enter queues Smart at wrap.",
    "Quiet band? Check trims or wait.",
    "X also controls trade echoes.",
    "Enter Smart finish within 8 bars.",
    "Enter locks the timing. Repeating",
    "it leaves the finish in place.",
    "K exits by the next bar.",
    "J blends for 16–32 bars or until",
    "the shorter track runs out.",
    "Mids trade places for four bars",
    "when there’s room. H keeps the mix.",
    "Tip suggests a bass swap. The end",
    "is when one deck plays solo.",
    "X toggles automatic tape echo.",
    "Smart and Journey send outgoing",
    "mids. Manual effects take over.",
    "H holds the mix. Both decks play.",
    "← A  B → pick the destination.",
    "Enter to finish from here.",
    "L loops two bars through this bar.",
    "Wait for two full bars after Esc.",
    "L again cancels or exits at wrap.",
    "During repeat only Space, L, Esc,",
    "Enter (finish on return), T and",
    "help/quit work. Esc resumes live.",
    "1 Tape echoes this audible beat.",
    "5 Scatter chops it into quarters.",
    "6 Bloom sustains a reverb wash.",
    "7 Ghost recalls the outgoing deck",
    "after a completed handoff.",
    "Repeat a gesture for a variation.",
    "2 locks the reply now. Repeat to",
    "release. Late Keep on next beat.",
    "Keep works up to two bars late.",
    "Esc clears FX and freezes bands.",
    "3 Blend on next bar, then hold.",
    "← → move mids and pick destination.",
    "↑ ↓ move highs toward B / A.",
    "4 swaps bass on the next bar.",
    "3 Finish over two bars.",
    "Drop repeats before a bass lift.",
    "Manual FX favor Smooth.",
    "M toggles Smart Master leveling.",
    "Center dB shows overlap reduction.",
    "L/M/H show audible band levels.",
    "Q/W U/I trim volume A / B.",
    "E/R O/P trim low EQ A / B.",
];
pub(super) fn command(key: KeyCode) -> Option<Command> {
    use KeyCode::*;
    Some(match key {
        Enter => Command::Transition(Pace::Smart),
        Char('j' | 'J') => Command::Transition(Pace::Journey),
        Char('k' | 'K') => Command::Transition(Pace::Quick),
        Char('d' | 'D') => Command::TradeHighs,
        Char('f' | 'F') => Command::TradeMids,
        Char('h' | 'H') => Command::Hold,
        Char('l' | 'L') => Command::LoopMix,
        Char('x' | 'X') => Command::AutoEcho,
        Char('m' | 'M') => Command::SmartMaster,
        Char(' ') => Command::DubToggle,
        Char('1') => Command::Throw(Gesture::Tape),
        Char('2') => Command::Keep,
        Char('3') => Command::Blend,
        Char('4') => Command::SwapBass,
        Char('5') => Command::Throw(Gesture::Scatter),
        Char('6') => Command::Throw(Gesture::Bloom),
        Char('7') => Command::Throw(Gesture::Ghost),
        Left | Right => Command::Steer(key == Right),
        Up | Down => Command::Highs(key == Up),
        Esc => Command::Clear,
        _ => return None,
    })
}

pub(super) struct Scene {
    pub state: u64,
    pub waiting: bool,
    data: u64,
    timeline: [u8; 8],
    meters: [u8; 8],
    revision: u32,
    peaks: [u8; 512],
}
impl Default for Scene {
    fn default() -> Self {
        Self {
            state: 0,
            waiting: false,
            data: 0,
            timeline: [0; 8],
            meters: [0; 8],
            revision: 0,
            peaks: [0; 512],
        }
    }
}
impl Scene {
    pub fn active(&self) -> bool {
        self.waiting || self.state != 0
    }
    pub fn update(&mut self, audio: &AudioState) {
        if audio.playground_reply.swap(false, Acquire) {
            self.waiting = false;
        }
        self.state = audio.dub.load(Acquire);
        if self.state == 0 {
            self.meters = [0; 8];
            return;
        }
        let source = &audio.panel;
        self.data = source.data.load(Acquire);
        self.timeline = source.timeline.load(Acquire).to_le_bytes();
        self.meters = source.meters.load(Acquire).to_le_bytes();
        let revision = source.revision.load(Acquire);
        if self.revision != revision {
            for (dst, word) in self
                .peaks
                .as_chunks_mut::<8>()
                .0
                .iter_mut()
                .zip(&source.wave)
            {
                dst.copy_from_slice(&word.load(Relaxed).to_le_bytes());
            }
            self.revision = revision;
        }
    }
    fn scope(&self, width: u16, kind: Gesture) -> Line<'static> {
        let shape = (self.data >> 48 & 15) as usize;
        let phase = self.data >> 32 & 65535;
        let head = phase * u64::from(width) / 65535;
        Line::from_iter((0..width).map(|x| {
            let mut style = Style::new().fg(AMBER);
            if u64::from(x) == head {
                style = style.add_modifier(Modifier::REVERSED);
            }
            let mut level = 0f32;
            if shape > 0 {
                for n in 0..16 {
                    let t = 4. * (f64::from(x) + n as f64 / 16.) / f64::from(width);
                    let (p, gain) = slice(kind, shape - 1, t);
                    level = level.max(self.peaks[((p * 512.) as usize).min(511)] as f32 * gain);
                }
            }
            Span::styled(
                ["·", "▁", "▂", "▃", "▄", "▅", "▆", "▇", "█"]
                    [(level / 18.).ceil().min(8.) as usize],
                style,
            )
        }))
    }
    pub fn draw(
        &self,
        frame: &mut Frame,
        rate: u32,
        library: &Library,
        positions: [TrackPosition; 2],
        channels: [ChannelStatus; 2],
    ) {
        let area = frame.area();
        let pixels = library.show_live_pixels(area.width, area.height);
        let layout = stage(area.width, area.height);
        let body = chrome::body(area);
        let meter_rows = if area.height >= 28 { 3 } else { 1 };
        let state = self.state;
        let data = self.data;
        let transport = if state >> 39 & 1 != 0 {
            "END"
        } else if state >> 31 & 1 != 0 {
            "PLAY"
        } else {
            "PAUSE"
        };
        let mut lines = Vec::new();
        if layout.is_some() {
            lines.push(Line::styled(
                format!(
                    " ▓ PLAYGROUND  {transport}   Space Start/Pause   T Exit   ? Help   ^C Quit"
                ),
                chrome::rail(ICE),
            ));
        } else {
            lines.push(Line::styled(
                format!("▓ PLAYGROUND {transport} Space T Exit ?"),
                chrome::rail(ICE),
            ));
        }
        for (i, color) in DECK.into_iter().enumerate() {
            let Some(track) = &library.tracks[i] else {
                return;
            };
            let pos = positions[i];
            let volume = state >> (24 + i * 16) & 127;
            let eq = state >> (32 + i * 16) & 127;
            let name = ["A", "B"][i];
            let remaining = library.remaining(i, pos, rate);
            let bpm = format_bpm(pos.bpm_milli);
            if layout.is_some() {
                lines.push(chrome::deck_strip(
                    i,
                    transport,
                    remaining,
                    &bpm,
                    &track.name,
                    false,
                ));
            } else {
                lines.push(Line::styled(
                    format!(
                        "{name} V{volume:3} L{eq:3} ▸{:3} {remaining}s {bpm}b {}",
                        channels[i].level, track.name
                    ),
                    chrome::rail(color),
                ));
            }
            let grid = track
                .prep
                .map(|p| BeatGrid::new(rate, p.bpm, Prep::frame(p.anchor, rate)));
            let mut view = library.mix_view(i, track, pos, rate, grid.as_ref());
            if let Some(l) = layout {
                view.palette = [Palette::DeckA, Palette::DeckB][i];
                if pixels {
                    lines.resize(lines.len() + usize::from(l.rows), Line::default());
                } else if !library.detail_classic
                    && let Some(spectrum) = &track.spectrum
                {
                    lines.extend(spectrum.text(&view, area.width.into(), l.rows.into()));
                } else {
                    lines.extend(track.wave.detail(
                        area.width,
                        view.frames_per_second,
                        track.length,
                        pos.source_frame(),
                        grid.as_ref(),
                        color,
                    ));
                    lines.resize(lines.len() + usize::from(l.rows - 2), Line::default());
                }
            } else if area.height >= 21
                && let Some(spectrum) = &track.spectrum
            {
                view.palette = [Palette::DeckA, Palette::DeckB][i];
                let rows = ((area.height - 14 - meter_rows) / 2).min(12);
                lines.extend(spectrum.text(&view, area.width.into(), rows.into()));
            } else {
                let [wave, markers] = track.wave.detail(
                    area.width,
                    view.frames_per_second,
                    track.length,
                    pos.source_frame(),
                    grid.as_ref(),
                    color,
                );
                lines.push(wave);
                if area.height >= 14 {
                    lines.push(markers);
                }
            }
            if area.height >= 16 {
                lines.push(track.wave.overview(
                    area.width,
                    track.length,
                    pos.cursor,
                    chrome::OVERVIEW[i],
                ));
            }
            if layout.is_some() {
                // Playground reports band-weighted faders separately from the player's trims.
                let trims = ChannelStatus {
                    fader: volume as u8,
                    bass_eq: eq as u8,
                    ..channels[i]
                };
                lines.push(mixer_line(
                    trims,
                    &mixer_keys(i, 0, 1),
                    &mixer_keys(i, 2, 3),
                    color,
                    area.width,
                ));
            }
        }
        let dest = usize::from(data >> 26 & 1 != 0);
        let finishing = data >> 25 & 1 != 0;
        let holding = data >> 24 & 1 != 0 && !finishing;
        let action = if finishing {
            if data >> 30 & 1 != 0 {
                "Drop"
            } else {
                "Smooth"
            }
        } else if holding {
            "Hold"
        } else {
            "3 Blend"
        };
        let bass = if data >> 28 & 1 != 0 {
            "Bass queued"
        } else {
            "4 Bass"
        };
        let [pace, why, beats, exit, mode, left, echo, flags] = self.timeline;
        let reply = flags & 0x7f;
        let repeated = flags >> 7 != 0;
        let target = ["A", "B"][dest];
        let reason = ["Smooth", "Bass in", "Bass out", "Mid space", "Rhythm"][why as usize];
        let beats_left = |n| {
            if n == 1 {
                "1 beat".into()
            } else {
                format!("{n} beats")
            }
        };
        let message = if mode > 0 {
            let state = ["", "Armed", "Repeat", "Release", "Release+Smart"][mode as usize];
            format!("L {state} {} → {target}", beats_left(left))
        } else if pace == 2 {
            format!("Quick → {target} in {}", beats_left(exit))
        } else if pace > 0 {
            let name = if pace == 3 { "Journey" } else { "Smart" };
            if area.width >= 72 {
                let swap = if beats > 0 {
                    format!("{reason} · {}", beats_left(beats))
                } else {
                    "Bass swapped".into()
                };
                format!("{name} → {target} {swap}   Solo in {}", beats_left(exit))
            } else if beats > 0 {
                format!("{name} → {target} {reason} {beats}b End {exit}b")
            } else {
                format!("{name} → {target} · Solo in {}", beats_left(exit))
            }
        } else if finishing || data >> 28 & 1 != 0 {
            format!("{action} → {target}   {bass}")
        } else {
            format!("{action} → {target} · Tip {reason} · {beats}b")
        };
        let keys = match mode {
            1 => "L Cancel  H Hold  Enter Finish now",
            2.. => "Locked · L Exit  Enter Finish  Esc",
            _ if repeated && pace == 2 => "Quick set  H Hold  L Loop",
            _ if repeated && pace > 0 => "Already set  K Quick  H Hold  L Loop",
            _ if repeated && !holding => "Solo · Wait a beat to return",
            _ if pace == 2 => "H Hold  L Loop  J Journey",
            _ if pace > 0 => "K Quick  H Hold  L Loop  Committed",
            _ if holding => "Enter Finish  ← A  B →  L Loop",
            _ if area.width < 72 => "Enter Smart J Journey K Quick L Loop",
            _ => "Enter Smart  H Hold  L Loop  4 Bass",
        };
        let mut status = vec![Span::styled(message, Style::new().fg(DECK[dest]).bold())];
        if mode == 0 && area.width >= 72 {
            let choices = match pace {
                1 => "J Journey",
                2 | 3 => "",
                _ => "K Quick  J Journey",
            };
            status.push(Span::raw(format!("   {choices}  3 Manual")));
        }
        let notice = match (data >> 56) as u8 {
            trade_notice::PAUSED if transport == "PAUSE" => "D/F paused · Space to play",
            trade_notice::FINISHING if finishing => "D/F locked · H to hold first",
            trade_notice::A_MIDS => "A mids quiet · F skipped",
            trade_notice::B_MIDS => "B mids quiet · F skipped",
            trade_notice::A_HIGHS => "A highs quiet · D skipped",
            trade_notice::B_HIGHS => "B highs quiet · D skipped",
            _ => "",
        };
        if !notice.is_empty() && mode < 2 && transport != "END" {
            lines.push(Line::styled(notice, Style::new().fg(AMBER).bold()));
        } else {
            lines.push(Line::from(status));
        }
        let lead = |shift: usize| {
            let percent = (data >> shift) & 255;
            let i = usize::from(percent >= 50);
            Span::styled(if percent == 50 { "=" } else { ["A", "B"][i] }, DECK[i])
        };
        if layout.is_some() {
            let n = usize::from((area.width - 32) / 3).min(30);
            let mut bars = vec![Span::styled(" A ", DECK[0])];
            for (i, key) in [" LOW ", " F MID ", " D HIGH "].into_iter().enumerate() {
                let share = ((data >> (8 * i)) & 255).min(100) as usize;
                let pink = (n * share + 50) / 100;
                bars.push(Span::raw(key));
                bars.push(lead(8 * i));
                bars.push(Span::styled("━".repeat(n - pink), DECK[0]));
                bars.push(Span::styled("━".repeat(pink), DECK[1]));
            }
            bars.push(Span::styled(" B ", DECK[1]));
            lines.push(Line::from(bars));
        } else {
            let mut bands = Vec::new();
            for (i, label) in ["Low ", " F Mid ", " D High "].into_iter().enumerate() {
                let b = ((data >> (8 * i)) & 255).min(100);
                bands.push(Span::raw(label));
                bands.push(lead(8 * i));
                bands.push(Span::raw(format!("{:3}%", b.max(100 - b))));
            }
            lines.push(Line::from(bands));
        }
        let index = (data >> 52 & 3) as usize;
        let kind = GESTURES[index];
        let gesture = ["Tape", "Scatter", "Bloom", "Ghost"][index];
        let stage = (state >> 16 & 7) as usize;
        let status = if stage == 0 && state >> 56 != 0 {
            "Tail"
        } else {
            [
                "Ready",
                "Next beat",
                "Answer",
                "Tail",
                "Keep queued",
                "Kept",
                "No audio",
                "Clearing",
            ][stage]
        };
        let hint = if matches!(stage, 4 | 5) {
            "2 Release"
        } else {
            "2 Keep"
        };
        let label = if mode >= 2 {
            "Mix, FX and trims locked".into()
        } else if state >> 39 & 1 != 0 {
            "Track ended · T returns to mixer".into()
        } else if data >> 54 & 1 != 0 {
            "Ghost unavailable · finish blend".into()
        } else if reply > 0 && self.shape() == 0 && stage == 0 {
            format!("MID {}  Bar {reply}/4  H Hold", lead(8).content)
        } else if stage == 0 && self.shape() == 0 {
            "1 Catch a beat".into()
        } else {
            format!("{gesture} {} · {status}  {hint}", 1 + (state >> 22 & 3))
        };
        let mut sampler = vec![Span::styled(label, Style::new().fg(AMBER).bold())];
        if mode < 2
            && pace != 2
            && data >> 54 & 1 == 0
            && state >> 39 & 1 == 0
            && (area.width >= 48 || (stage == 0 && self.shape() == 0))
        {
            let state = ["Off", "On", "Send"][echo as usize];
            sampler.push(Span::styled(
                format!("  X Echo {state}"),
                if echo == 2 {
                    Style::new().bg(AMBER).fg(BG)
                } else {
                    Style::new().fg(AMBER)
                },
            ));
        }
        if layout.is_some() {
            sampler.push(Span::raw(if data >> 55 & 1 != 0 {
                "   Ghost ready"
            } else {
                "   Ghost unavailable"
            }));
        }
        lines.push(Line::from(sampler));
        let gestures = if mode >= 2 {
            "Space Pause   Esc Return now"
        } else {
            "1 Tape  5 Scatter  6 Bloom  7 Ghost"
        };
        let prompt = if mode >= 2 {
            "REPLAYING TWO BARS"
        } else if transport == "END" {
            "T Return to mixer"
        } else if finishing {
            "H Hold to trade highs and mids"
        } else {
            "D Trade highs   F Trade mids"
        };
        if let Some(l) = layout {
            lines.push(Line::styled(
                format!("{keys}  {gestures}"),
                chrome::rail(chrome::ICE),
            ));
            debug_assert_eq!(lines.len(), usize::from(l.tape_y() - body.y));
            chrome::rows(frame, body, lines);
            if pixels {
                for i in 0..2 {
                    chrome::image_lane(
                        frame,
                        l.deck_y(i),
                        l.rows,
                        Some((area.width / 4, Color::White)),
                    );
                }
            }
            if self.shape() > 0 && pixels {
                let x = (u64::from(area.width) * (data >> 32 & 65535) / 65535) as u16;
                chrome::image_lane(
                    frame,
                    l.tape_y(),
                    l.tape,
                    Some((x.min(area.width - 1), AMBER)),
                );
            } else if self.shape() > 0 {
                frame.render_widget(
                    self.scope(area.width, kind),
                    ratatui::layout::Rect::new(0, l.tape_y() + l.tape / 2, area.width, 1),
                );
            } else {
                frame.render_widget(
                    Line::styled(format!(" ── {prompt} ── "), AMBER).centered(),
                    ratatui::layout::Rect::new(0, l.tape_y() + l.tape / 2, area.width, 1),
                );
            }
            self.draw_meters(frame, meter_rows);
            return;
        }
        lines.push(if mode >= 2 || self.shape() == 0 {
            Line::styled(prompt, AMBER).centered()
        } else {
            self.scope(area.width, kind)
        });
        lines.push(Line::from(gestures));
        lines.push(Line::from(keys));
        if area.height >= 17 {
            lines.push(Line::from(format!(
                "{} BPM   Ghost {}",
                format_bpm(positions[0].bpm_milli),
                if data >> 55 & 1 != 0 {
                    "ready"
                } else {
                    "unavailable"
                }
            )));
        }
        if area.height >= 19 {
            lines.push(Line::styled(
                "A   Q/W Volume   E/R Low EQ",
                Style::new().fg(DECK[0]),
            ));
            lines.push(Line::styled(
                "B   U/I Volume   O/P Low EQ",
                Style::new().fg(DECK[1]),
            ));
        }
        chrome::rows(frame, body, lines);
        self.draw_meters(frame, meter_rows);
    }

    fn draw_meters(&self, frame: &mut Frame, rows: u16) {
        use ratatui::layout::Rect;
        let area = frame.area();
        let wide = area.width >= 72;
        let side = (area.width - if wide { 20 } else { 14 }) / 2;
        let center = area.width - 2 * side;
        let enabled = self.data >> 29 & 1 != 0;
        let label = if enabled {
            format!("M -{:.1}dB", self.meters[7] as f32 / 10.)
        } else {
            "M BYPASS".into()
        };
        for row in 0..rows {
            let y = area.height - rows + row;
            for (i, color) in DECK.into_iter().enumerate() {
                let mut spans = vec![Span::styled(["A", "B"][i], color)];
                let names = if wide || rows == 3 {
                    [" LOW", " MID", " HIGH"]
                } else {
                    ["L", "M", "H"]
                };
                let n = if rows == 3 {
                    side - 6
                } else if wide {
                    (side - 14) / 3
                } else {
                    (side - 4) / 3
                };
                for (j, name) in names.into_iter().enumerate() {
                    if rows == 1 || j == usize::from(row) {
                        spans.push(Span::styled(name, color));
                        segments(&mut spans, self.meters[3 * i + j], n, color);
                    }
                }
                let line = Line::from(spans);
                let x = if i == 0 { 0 } else { area.width - side };
                frame.render_widget(
                    if i == 0 { line } else { line.right_aligned() },
                    Rect::new(x, y, side, 1),
                );
            }
            let mut middle = Vec::new();
            if rows == 3 && row == 0 {
                middle.push(Span::raw("Smart Master"));
            } else {
                if row == 0 || row == 2 {
                    middle.push(Span::raw(label.clone()));
                }
                if row != 2 {
                    middle.push(Span::raw(" "));
                    segments(
                        &mut middle,
                        self.meters[6],
                        if rows == 3 { center - 2 } else { center - 10 },
                        Color::White,
                    );
                }
            }
            frame.render_widget(Line::from(middle).centered(), Rect::new(side, y, center, 1));
        }
    }
}

fn segments(spans: &mut Vec<Span<'static>>, value: u8, n: u16, color: Color) {
    let count = if value < 5 {
        0
    } else {
        (usize::from(value) * usize::from(n)).div_ceil(255)
    };
    spans.push(Span::styled("▮".repeat(count), color));
    spans.push(Span::styled("▮".repeat(usize::from(n) - count), DIM));
}

#[derive(Clone, Copy)]
pub(super) struct Stage {
    logo: u16,
    pub rows: u16,
    tape: u16,
    width: u16,
}
impl Stage {
    pub fn deck_y(self, i: u16) -> u16 {
        self.logo + 2 + i * (3 + self.rows)
    }
    fn tape_y(self) -> u16 {
        self.logo + 11 + 2 * self.rows
    }
}
pub(super) fn stage(width: u16, height: u16) -> Option<Stage> {
    if width < 72 || height < 24 {
        return None;
    }
    let logo = chrome::header_rows(width, height);
    let available = height - logo - 11 - if height >= 28 { 3 } else { 1 };
    let rows = (available.min(36) * 2 / 5).min(14);
    Some(Stage {
        logo,
        rows,
        tape: (available - 2 * rows).min(8),
        width,
    })
}
impl Scene {
    fn shape(&self) -> usize {
        if self.timeline[4] >= 2 {
            return 0;
        }
        (self.data >> 48 & 15) as usize
    }
    pub fn show_tape(
        &self,
        tape: &mut crate::live_pixels::Tape,
        layout: Option<Stage>,
    ) -> std::io::Result<()> {
        let Some(l) = layout.filter(|_| self.shape() > 0) else {
            return tape.clear();
        };
        let index = (self.data >> 52 & 3) as usize;
        let kind = GESTURES[index];
        tape.show(
            l.width,
            l.tape_y(),
            l.tape,
            self.revision,
            self.shape() | (index << 4),
            |x| {
                let (p, gain) = slice(kind, self.shape() - 1, x * 4.);
                f32::from(self.peaks[((p * 512.) as usize).min(511)]) * gain / 160.
            },
        )
    }
}
#[test]
fn pixel_lanes_fit() {
    assert!(stage(71, 45).is_none());
    assert!(stage(120, 23).is_none());
    for h in 24..100 {
        let l = stage(100, h).unwrap();
        assert!(l.rows >= 3 && l.tape >= 2);
        assert!(l.tape_y() + l.tape <= h - if h >= 28 { 3 } else { 1 });
        assert!(l.deck_y(0) + l.rows < l.deck_y(1));
    }
}
const GESTURES: [Gesture; 4] = [
    Gesture::Tape,
    Gesture::Scatter,
    Gesture::Bloom,
    Gesture::Ghost,
];
