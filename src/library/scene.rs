use super::*;
use crate::engine::{Gesture, dub::slice};
use Color::Rgb;

const AMBER: Color = Rgb(255, 179, 65);
const DECK: [Color; 2] = [Rgb(39, 233, 255), Rgb(255, 91, 181)];
pub(super) const HELP: &[&str] = &[
    "Playground   T returns to mixer",
    "Space starts or pauses both.",
    "1 Tape echoes this audible beat.",
    "5 Scatter chops it into quarters.",
    "6 Bloom sustains a reverb wash.",
    "7 Ghost recalls the outgoing deck",
    "after a completed handoff.",
    "Repeat a gesture for a variation.",
    "2 Keep on next bar, again release.",
    "Keep works up to two bars late.",
    "Esc clears FX and freezes bands.",
    "3 Blend on next bar, then hold.",
    "← → move mids and pick destination.",
    "↑ ↓ move highs toward B / A.",
    "4 swaps bass on the next bar.",
    "3 Finish over two bars.",
    "Q/W U/I trim volume A / B.",
    "E/R O/P trim low EQ A / B.",
];
pub(super) fn command(key: KeyCode) -> Option<Command> {
    use KeyCode::*;
    Some(match key {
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
    revision: u32,
    peaks: [u8; 512],
}
impl Default for Scene {
    fn default() -> Self {
        Self {
            state: 0,
            waiting: false,
            data: 0,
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
            return;
        }
        let source = &audio.panel;
        self.data = source.data.load(Acquire);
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
        let state = self.state;
        let data = self.data;
        let transport = if state >> 39 & 1 != 0 {
            "END"
        } else if state >> 31 & 1 != 0 {
            "PLAY"
        } else {
            "PAUSE"
        };
        let mut lines = vec![Line::styled(
            format!("▓ PLAYGROUND {transport} Space T Exit ?"),
            Style::new().fg(Color::White).bold(),
        )];
        for (i, color) in DECK.into_iter().enumerate() {
            let Some(track) = &library.tracks[i] else {
                return;
            };
            let pos = positions[i];
            let volume = state >> (24 + i * 16) & 127;
            let eq = state >> (32 + i * 16) & 127;
            let name = ["A", "B"][i];
            lines.push(Line::styled(
                format!(
                    "{name} V{volume:3} L{eq:3} ▸{:3} {}",
                    channels[i].level, track.name
                ),
                Style::new().fg(color).bg(Rgb(24, 30, 52)).bold(),
            ));
            let grid = track
                .prep
                .map(|p| BeatGrid::new(rate, p.bpm, Prep::frame(p.anchor, rate)));
            let mut view = library.mix_view(i, track, pos, rate, grid.as_ref());
            if area.height >= 21
                && let Some(spectrum) = &track.spectrum
            {
                view.palette = [Palette::DeckA, Palette::DeckB][i];
                let rows = ((area.height - 15) / 2).min(12);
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
                lines.push(
                    track
                        .wave
                        .overview(area.width, track.length, pos.cursor, color),
                );
            }
        }
        let dest = usize::from(data >> 26 & 1 != 0);
        let action = if data >> 25 & 1 != 0 {
            "Finishing"
        } else if data >> 24 & 1 != 0 {
            "Hold 3 Finish"
        } else {
            "3 Blend"
        };
        let bass = if data >> 28 & 1 != 0 {
            "Bass queued"
        } else {
            "4 Bass"
        };
        lines.push(Line::styled(
            format!("{action} → {}   {bass}", ["A", "B"][dest]),
            Style::new().fg(DECK[dest]).bold(),
        ));
        lines.push(Line::from(format!(
            "B% Low {:3}  ↔ Mid {:3}  ↕ High {:3}",
            data & 255,
            data >> 8 & 255,
            data >> 16 & 255
        )));
        let index = (data >> 52 & 3) as usize;
        let kind = [
            Gesture::Tape,
            Gesture::Scatter,
            Gesture::Bloom,
            Gesture::Ghost,
        ][index];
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
        let label = if state >> 39 & 1 != 0 {
            "Track ended · T returns to mixer".into()
        } else if data >> 54 & 1 != 0 {
            "Ghost unavailable · finish blend".into()
        } else {
            format!("{gesture} {} · {status}  {hint}", 1 + (state >> 22 & 3))
        };
        lines.push(Line::styled(label, Style::new().fg(AMBER).bold()));
        lines.push(self.scope(area.width, kind));
        lines.push(Line::from("1 Tape  5 Scatter  6 Bloom  7 Ghost"));
        lines.push(Line::from("←→ Mids + target  ↑↓ Highs"));
        lines.push(Line::from("Esc Clear   ? Help   Ctrl+C Quit"));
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
        frame.render_widget(
            Paragraph::new(lines).style(Style::new().bg(Rgb(8, 12, 21)).fg(Rgb(219, 232, 255))),
            area,
        );
    }
}
