use super::*;
use crate::engine::{
    Gesture, Pace,
    dub::{slice, trade_notice},
};

use crate::chrome::{AMBER, BG, DECK, DIM};
pub(super) const HELP: &[&str] = &[
    "Live mixer · Tab for tracks",
    "Play A. Tap 1 for Tape, 2 to keep.",
    "Tab, load B with 2. Try 3 or Enter.",
    "A stopped deck joins next bar.",
    "Its zero fader rises automatically.",
    "D/L cancels a queue. Z/M matches",
    "two running tracks before a blend.",
    "After handoff, Tab to replace the",
    "silent deck and blend back.",
    "Space pauses/resumes playing decks.",
    ", trades highs. . trades mids.",
    "Try , over A’s kick, . offbeat,",
    "then . again on the snare.",
    "T arms the loop. Wait for Repeat,",
    "then Enter queues Smart at wrap.",
    "Quiet band? Check trims or wait.",
    "X also controls trade echoes.",
    "Enter Smart finish within 8 bars.",
    "Enter locks the timing. Repeating",
    "it leaves the finish in place.",
    "8 exits by the next bar.",
    "9 blends for 16–32 bars or until",
    "the shorter track runs out.",
    "Mids trade places for four bars",
    "when there’s room. B keeps the mix.",
    "Tip suggests a bass swap. The end",
    "is when one deck plays solo.",
    "X toggles automatic tape echo.",
    "Smart and Journey send outgoing",
    "mids. Manual effects take over.",
    "B holds the mix. Both decks play.",
    "← A  B → pick the destination.",
    "Enter to finish from here.",
    "T loops two bars through this bar.",
    "Wait for two full bars after Esc.",
    "T again cancels or exits at wrap.",
    "During repeat only Space, T, Esc,",
    "Enter (finish on return) and",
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
    "C toggles Smart Master leveling.",
    "Center dB shows overlap reduction.",
    "L/M/H show audible band levels.",
    "Q/W U/I trim volume A / B.",
    "E/R O/P trim low EQ A / B.",
];
pub(super) fn command(key: KeyCode) -> Option<Command> {
    use KeyCode::*;
    Some(match key {
        Enter => Command::Transition(Pace::Smart),
        Char('9') => Command::Transition(Pace::Journey),
        Char('8') => Command::Transition(Pace::Quick),
        Char(',') => Command::TradeHighs,
        Char('.') => Command::TradeMids,
        Char('b' | 'B') => Command::Hold,
        Char('t' | 'T') => Command::LoopMix,
        Char('x' | 'X') => Command::AutoEcho,
        Char('c' | 'C') => Command::SmartMaster,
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
            data: 0,
            timeline: [0; 8],
            meters: [0; 8],
            revision: 0,
            peaks: [0; 512],
        }
    }
}
impl Scene {
    pub fn looping(&self) -> bool {
        self.timeline[4] > 0
    }
    pub fn update(&mut self, audio: &AudioState) {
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
        cursors: [f64; 2],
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
        let timing = if library.timing == LaunchTiming::Bar {
            "Bar"
        } else {
            "Beat"
        };
        let finishing = data >> 25 & 1 != 0;
        let holding = data >> 24 & 1 != 0 && !finishing;
        let [pace, why, beats, exit, mode, left, echo, flags] = self.timeline;
        let mut header = Line::default().style(chrome::rail(ICE));
        if area.width >= 72 {
            header.push_span(" MIXER  ");
            header.push_span(chrome::key("A/J", ICE));
            header.push_span(" Play  ");
            header.push_span(chrome::key("Space", ICE));
            header.push_span(
                if transport == "PAUSE"
                    && (mode >= 2 || state & crate::engine::dub::CAN_RESUME != 0)
                {
                    " Resume  "
                } else {
                    " Pause  "
                },
            );
            header.push_span(chrome::key("Tab", ICE));
            header.push_span(" Tracks  ");
            let (key, action) = if mode >= 2 {
                ("T", " Exit  ")
            } else if finishing {
                ("3", " Hold  ")
            } else if holding {
                ("3", " Finish  ")
            } else {
                ("3", " Blend  ")
            };
            header.push_span(chrome::key(key, AMBER));
            header.push_span(action);
            header.push_span(chrome::key("?", ICE));
            header.push_span(format!(" Help  Y {timing}  V/N"));
            for extra in [
                " View",
                "  D/L Queue  F/; Prep",
                "  Z/M Sync  / Find",
                "  Ctrl+C Quit",
            ] {
                if header.width() + extra.len() > usize::from(area.width) {
                    break;
                }
                header.push_span(extra);
            }
        } else {
            header.push_span(format!("MIXER A/J Tab ? Y {timing} 3 Blend T Loop"));
        }
        lines.push(header);
        for (i, color) in DECK.into_iter().enumerate() {
            let pos = positions[i];
            let Some(track) = &library.tracks[i] else {
                lines.push(Line::styled(
                    format!("{} Empty · Tab then {} Load", ["A", "B"][i], i + 1),
                    chrome::rail(color),
                ));
                let extra = layout.map_or(
                    1 + usize::from(area.height >= 14) + usize::from(area.height >= 16),
                    |l| usize::from(l.rows) + 2 + usize::from(area.width < 72),
                );
                lines.resize(lines.len() + extra, Line::default());
                continue;
            };
            let grid = track
                .prep
                .map(|p| BeatGrid::new(rate, p.bpm, Prep::frame(p.anchor, rate)));
            let counter = steps(track.prep, rate, cursors[i]);
            let bpm = if pos.bpm_milli == 0 {
                "—".into()
            } else {
                format_bpm(pos.bpm_milli)
            };
            let strip = chrome::deck_strip(
                i,
                if pos.armed {
                    Span::styled(
                        format!("Q{:.1}s", library.launch_wait as f64 / f64::from(rate)),
                        AMBER,
                    )
                } else {
                    Span::raw(track.status(pos))
                },
                library.remaining(i, pos, rate),
                &bpm,
                &track.name,
                track.bar_label == "Check beat 1",
                if layout.is_some() && area.width >= 72 {
                    area.width - 28
                } else {
                    area.width
                },
            );
            lines.push(strip);
            let mut view = library.mix_view(i, track, pos, rate, grid.as_ref());
            view.cursor = cursors[i];
            let ch = channels[i];
            if let Some(l) = layout {
                if area.width < 72 {
                    lines.push(Line::styled(counter, color));
                }
                let mode = Detail::mode(pixels, !library.detail_classic);
                track.append_detail(&mut lines, &view, area.width, l.rows, color, mode);
                lines.push(track.wave.overview(
                    area.width,
                    track.length,
                    cursors[i] as usize,
                    chrome::OVERVIEW[i],
                ));
                lines.push(mixer_line(
                    ch,
                    &mixer_keys(i, 0, 1),
                    &mixer_keys(i, 2, 3),
                    color,
                    area.width,
                ));
            } else {
                // At 12–17 rows, classic view trades the steps for the exact
                // beat grid. Keep an overview whenever a third row fits.
                let detail = || {
                    track.wave.detail(
                        area.width,
                        view.frames_per_second,
                        track.length,
                        cursors[i],
                        grid.as_ref(),
                        color,
                    )
                };
                if library.detail_classic && grid.is_some() {
                    let [wave, markers] = detail();
                    if area.height >= 16 {
                        lines.push(wave);
                    }
                    lines.push(markers);
                } else {
                    lines.push(Line::styled(
                        format!("{counter} V{} L{}", ch.fader, ch.bass_eq),
                        color,
                    ));
                    if area.height >= 16 {
                        let [wave, _] = detail();
                        lines.push(wave);
                    }
                }
                if area.height >= 14 {
                    lines.push(track.wave.overview(
                        area.width,
                        track.length,
                        cursors[i] as usize,
                        chrome::OVERVIEW[i],
                    ));
                }
            }
        }
        let dest = usize::from(data >> 26 & 1 != 0);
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
        let message = if mode == 0
            && let Some(i) = positions.iter().position(|p| p.armed)
        {
            format!(
                "{} queued {} · {} cancel",
                if state >> 15 & 1 != 0 {
                    "Blend"
                } else {
                    "Launch"
                },
                ["A", "B"][i],
                ["D", "L"][i]
            )
        } else if mode > 0 {
            let state = ["", "Armed", "Repeat", "Release", "Release+Smart"][mode as usize];
            format!("T {state} {} → {target}", beats_left(left))
        } else if !positions.iter().any(|p| p.playing) && !holding && !finishing {
            "A / J Play · Tab Tracks".into()
        } else if positions.iter().filter(|p| p.playing).count() == 1 && !holding && !finishing {
            let i = usize::from(positions[1].playing);
            if positions[i].bpm_milli == 0 {
                format!("No grid · {} Prep", ["F", ";"][i])
            } else if library.tracks[1 - i].is_none() {
                format!("Solo {} · Tab load {}", ["A", "B"][i], 2 - i)
            } else {
                format!("Solo {} · 3 Blend → {}", ["A", "B"][i], ["B", "A"][i])
            }
        } else if !holding && !finishing && channels.iter().filter(|ch| ch.fader > 0).count() == 1 {
            let i = usize::from(channels[0].fader == 0);
            format!(
                "Solo {} · Tab replace {} or 3 Blend",
                ["A", "B"][i],
                ["B", "A"][i]
            )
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
        } else if finishing {
            format!("{action} → {target} · Solo in {exit}b")
        } else if data >> 28 & 1 != 0 {
            format!("{action} → {target}   {bass}")
        } else {
            format!("{action} → {target} · Tip {reason} · {beats}b")
        };
        let keys = match mode {
            2.. if !holding => "Locked · T Exit",
            1 => "T Cancel  B Hold  Enter Finish now",
            2.. => "Locked · T Exit  Enter Finish",
            _ if repeated && pace == 2 => "Quick set  B Hold  T Loop",
            _ if repeated && pace > 0 => "Already set  8 Quick  B Hold  T Loop",
            _ if repeated && !holding => "Solo · Wait a beat to return",
            _ if pace == 2 => "B Hold  T Loop  9 Journey",
            _ if pace > 0 => "8 Quick  B Hold  T Loop  Committed",
            _ if holding => "Enter Finish  ← A  B →  T Loop",
            _ if area.width < 72 => "Enter Smart 9 Journey 8 Quick T Loop",
            _ => "Enter Smart  B Hold  T Loop  4 Bass",
        };
        let mut status = vec![Span::styled(
            message,
            Style::new()
                .fg(if mode > 0 { AMBER } else { DECK[dest] })
                .bold(),
        )];
        if mode == 0 && area.width >= 72 {
            let choices = match pace {
                1 => "9 Journey",
                2 | 3 => "",
                _ => "8 Quick  9 Journey",
            };
            status.push(Span::raw(format!("   {choices}")));
        }
        let notice = match (data >> 56) as u8 {
            trade_notice::PAUSED if transport == "PAUSE" => ",/. paused · Space to play",
            trade_notice::FINISHING if finishing => ",/. locked · B to hold first",
            trade_notice::A_MIDS => "A mids quiet · . skipped",
            trade_notice::B_MIDS => "B mids quiet · . skipped",
            trade_notice::A_HIGHS => "A highs quiet · , skipped",
            trade_notice::B_HIGHS => "B highs quiet · , skipped",
            _ => "",
        };
        if mode == 0
            && let Some(load) = &library.loading
        {
            lines.push(Line::styled(
                format!("{} loading {}", deck_name(load.deck), load.name),
                AMBER,
            ));
        } else if !library.notice.is_empty() && mode == 0 {
            lines.push(Line::styled(library.notice.clone(), AMBER));
        } else if !notice.is_empty() && mode < 2 && transport != "END" {
            lines.push(Line::styled(notice, Style::new().fg(AMBER).bold()));
        } else {
            lines.push(Line::from(status));
        }
        let lead = |shift: usize| {
            let percent = (data >> shift) & 255;
            let i = usize::from(percent >= 50);
            Span::styled(if percent == 50 { "=" } else { ["A", "B"][i] }, DECK[i])
        };
        if area.width >= 72 {
            let n = usize::from((area.width - 45) / 3).min(48);
            let mut bars = vec![Span::styled(" A ", DECK[0])];
            for (i, key) in [" LOW ", " . MID ", " , HIGH "].into_iter().enumerate() {
                let share = ((data >> (8 * i)) & 255).min(100) as usize;
                let pink = (n * share + 50) / 100;
                bars.push(Span::raw(key));
                bars.push(lead(8 * i));
                bars.push(Span::raw(format!("{:3}% ", share.max(100 - share))));
                bars.push(Span::styled("━".repeat(n - pink), DECK[0]));
                bars.push(Span::styled("━".repeat(pink), DECK[1]));
            }
            bars.push(Span::styled(" B ", DECK[1]));
            lines.push(Line::from(bars));
        } else {
            let mut bands = Vec::new();
            for (i, label) in ["Low ", " . Mid ", " , High "].into_iter().enumerate() {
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
        let label = if mode > 0 && !library.notice.is_empty() {
            library.notice.clone()
        } else if mode >= 2 && transport == "PAUSE" {
            "Paused · Space resumes Repeat".into()
        } else if mode >= 2 {
            format!(
                "Bar {}/2 · Mix & trims locked",
                if left > 4 { 1 } else { 2 }
            )
        } else if state >> 39 & 1 != 0 {
            "Track ended · A/J restart".into()
        } else if data >> 54 & 1 != 0 {
            "Ghost unavailable · finish blend".into()
        } else if reply > 0 && self.shape() == 0 && stage == 0 {
            format!("MID {}  Bar {reply}/4  B Hold", lead(8).content)
        } else if stage == 0 && !positions.iter().any(|p| p.playing && p.bpm_milli > 0) {
            "A/J Play · F/; Prep".into()
        } else if stage == 0 && self.shape() == 0 {
            "1 Catch · 2 Keep".into()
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
        if area.width >= 72 && data >> 54 & 1 == 0 {
            sampler.push(Span::raw(if data >> 55 & 1 != 0 {
                "   Ghost ready"
            } else {
                "   Ghost unavailable"
            }));
        }
        lines.push(Line::from(sampler));
        let gestures = if mode >= 2 && transport == "PAUSE" {
            "Space Resume   Esc Return now"
        } else if mode >= 2 {
            "Space Pause   Esc Return now"
        } else {
            "1 Tape  5 Scatter  6 Bloom  7 Ghost"
        };
        let prompt = if mode >= 2 {
            if transport == "PAUSE" {
                "TWO BARS PAUSED"
            } else {
                "REPLAYING TWO BARS"
            }
        } else if transport == "END" {
            "Tab Tracks"
        } else if positions.iter().all(|p| !p.playing) {
            "1 Tape · 2 Keep · 3 Blend"
        } else if !holding && !finishing && !positions.iter().all(|p| p.playing) {
            "Tab Tracks · ? Help"
        } else if finishing {
            "B Hold to trade highs and mids"
        } else {
            ", Trade highs   . Trade mids"
        };
        if let Some(l) = layout {
            lines.push(Line::styled(
                if area.width < 72 {
                    gestures.into()
                } else {
                    format!("{keys}  {gestures}")
                },
                chrome::rail(chrome::ICE),
            ));
            if area.width < 72 {
                lines.push(Line::styled(keys, chrome::rail(ICE)));
            }
            debug_assert_eq!(lines.len(), usize::from(l.tape_y() - body.y));
            chrome::rows(frame, body, lines);
            for (i, track) in library.tracks.iter().enumerate() {
                if area.width >= 72
                    && let Some(t) = track
                {
                    let y = l.deck_y(i as u16) - 1;
                    frame.render_widget(
                        ratatui::widgets::Clear,
                        Rect::new(area.width - 28, y, 28, 1),
                    );
                    frame.render_widget(
                        Line::styled(
                            format!(" {}", steps(t.prep, rate, cursors[i])),
                            chrome::rail(DECK[i]),
                        ),
                        Rect::new(area.width - 28, y, 28, 1),
                    );
                }
            }
            if pixels {
                for i in 0..2 {
                    if library.tracks[i as usize].is_none() {
                        continue;
                    }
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
            if area.height >= 28 {
                for (i, pos) in positions.into_iter().enumerate() {
                    frame.render_widget(
                        transport_keys(i, pos, area.width),
                        Rect::new(0, area.height - meter_rows - 2 + i as u16, area.width, 1),
                    );
                }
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
            format!("C -{:.1}dB", self.meters[7] as f32 / 10.)
        } else {
            "C BYPASS".into()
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
    spans.push(Span::styled("·".repeat(usize::from(n) - count), DIM));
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
        self.logo + 2 + i * (3 + self.rows) + (1 + i) * u16::from(self.width < 72)
    }
    fn tape_y(self) -> u16 {
        self.logo + 11 + 2 * self.rows + 3 * u16::from(self.width < 72)
    }
}
pub(super) fn stage(width: u16, height: u16) -> Option<Stage> {
    if width < 36 || height < 18 {
        return None;
    }
    let logo = chrome::header_rows(width, height);
    let available =
        height - logo - 11 - 3 * u16::from(width < 72) - if height >= 28 { 5 } else { 1 };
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
    assert!(stage(35, 45).is_none());
    assert!(stage(120, 17).is_none());
    for h in 24..100 {
        let l = stage(100, h).unwrap();
        assert!(l.rows >= 3 && l.tape >= 2);
        assert!(l.tape_y() + l.tape <= h - if h >= 28 { 5 } else { 1 });
        assert!(l.deck_y(0) + l.rows < l.deck_y(1));
    }
}
const GESTURES: [Gesture; 4] = [
    Gesture::Tape,
    Gesture::Scatter,
    Gesture::Bloom,
    Gesture::Ghost,
];

fn steps(prep: Option<Prep>, rate: u32, cursor: f64) -> String {
    let Some(p) = prep else {
        return "No grid".into();
    };
    let elapsed = cursor - Prep::frame(p.anchor, rate) as f64;
    if elapsed < 0. {
        return "Intro".into();
    }
    let step = (elapsed * f64::from(p.bpm) / (15000. * f64::from(rate))).floor() as usize;
    let mut line = format!("{:03}.{}", step / 16 + 1, step / 4 % 4 + 1);
    for n in 0..16 {
        if n % 4 == 0 {
            line.push(' ');
        }
        line.push(if n == step % 16 {
            '█'
        } else if n / 4 == step % 16 / 4 {
            '▄'
        } else {
            '▂'
        });
    }
    line
}
