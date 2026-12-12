//! Frame-based transport shared by the device callback and offline tests.

use crate::local::{LaunchCue, PreparedGrid, Stereo, TrackPosition, Transport, TransportNotice};

pub const BPM: u32 = 120;
pub const BEATS: usize = 4;

#[derive(Clone, Copy)]
pub struct Grid {
    bar: usize,
    fade: usize,
    sample_rate: u32,
}

impl Grid {
    pub fn new(sample_rate: u32) -> Self {
        assert!(sample_rate >= 8_000);
        Self {
            bar: sample_rate as usize * 2,
            fade: sample_rate as usize / 333,
            sample_rate,
        }
    }

    pub fn bar(self) -> usize {
        self.bar
    }

    pub fn beat_start(self, beat: usize) -> usize {
        (self.bar * beat).div_ceil(BEATS)
    }

    pub fn beat(self, phase: usize) -> usize {
        phase * BEATS / self.bar
    }

    pub fn roll_slice(self, phase: usize, capture: usize, division: usize) -> RollSlice {
        let beat = self.beat(phase);
        let start = self.beat_start(beat);
        let beat_length = self.beat_start(beat + 1) - start;
        let beat_offset = phase - start;
        let slice = beat_offset * division / beat_length;
        let slice_start = (beat_length * slice).div_ceil(division);
        let slice_end = (beat_length * (slice + 1)).div_ceil(division);
        let length = slice_end - slice_start;
        let source = self.beat_start(capture);
        RollSlice {
            source: source..(source + length).min(self.beat_start(capture + 1)),
            offset: beat_offset - slice_start,
            length,
        }
    }

    pub fn edge_gain(self, position: usize, length: usize) -> f32 {
        position.min(length - 1 - position).min(self.fade) as f32 / self.fade as f32
    }
}

pub struct RollSlice {
    pub source: std::ops::Range<usize>,
    offset: usize,
    length: usize,
}

impl RollSlice {
    pub fn source_frame(&self) -> usize {
        (self.source.start + self.offset).min(self.source.end - 1)
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Command {
    DubToggle,
    Transition(Pace),
    Hold,
    LoopMix,
    AutoEcho,
    SmartMaster,
    #[cfg(test)]
    Playground,
    Throw(Gesture),
    Keep,
    Clear,
    Blend,
    Steer(bool),
    Highs(bool),
    TradeHighs,
    TradeMids,
    SwapBass,
    Capture {
        displayed_frame: u64,
    },
    Halve,
    Queue,
    Fader(Deck, Step),
    BassEq(Deck, Step),
    Play(Deck),
    Toggle(Deck),
    Sync(Deck),
    Cue(Deck),
    Arm(Deck),
    QueueDeck(Deck, crate::local::LaunchTiming),
    Nudge(Deck, bool),
    SetGrid(Deck, u32, usize),
    Prepare(Deck, PreparedGrid),
    PrepTransport(Deck, Option<usize>),
    Metronome(Option<Deck>),
    Stop,
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Deck {
    A,
    B,
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Step {
    Down,
    Up,
}

impl Step {
    fn apply(self, value: &mut u8) {
        *value = match self {
            Self::Down => value.saturating_sub(10),
            Self::Up => (*value + 10).min(100),
        };
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct ChannelStatus {
    pub fader: u8,
    pub bass_eq: u8,
    pub level: u8,
    pub fader_open: bool,
}

impl ChannelStatus {
    pub fn encode_pair(channels: [Self; 2]) -> u64 {
        let encode = |channel: Self| {
            u64::from(channel.fader)
                | (u64::from(channel.fader_open) << 7)
                | (u64::from(channel.bass_eq) << 8)
                | (u64::from(channel.level) << 16)
        };
        encode(channels[0]) | (encode(channels[1]) << 24)
    }

    pub fn decode_pair(word: u64) -> [Self; 2] {
        let decode = |word: u64| Self {
            fader: (word & 0x7f) as u8,
            fader_open: word & 0x80 != 0,
            bass_eq: (word >> 8) as u8,
            level: (word >> 16) as u8,
        };
        [decode(word), decode(word >> 24)]
    }
}

struct Channel {
    fader: u8,
    bass_eq: u8,
    gain: f32,
    bass: f32,
    low: Stereo,
    peak: f32,
}

impl Channel {
    fn new(fader: u8) -> Self {
        Self {
            fader,
            bass_eq: 100,
            gain: f32::from(fader) * 0.01,
            bass: 1.0,
            low: [0.0; 2],
            peak: 0.0,
        }
    }

    fn process(&mut self, input: Stereo, mixer: Mixer) -> Stereo {
        // A bounded linear ramp reaches both endpoints exactly, including mute.
        let ramp = |value: f32, target: u8| {
            let target = f32::from(target) * 0.01;
            value + (target - value).clamp(-mixer.step, mixer.step)
        };
        self.gain = ramp(self.gain, self.fader);
        self.bass = ramp(self.bass, self.bass_eq);

        // Subtract a variable amount of the low-pass signal for a low shelf.
        let output = std::array::from_fn(|index| {
            let low = &mut self.low[index];
            *low += (input[index] - *low) * mixer.low_pass;
            if input[index] == 0.0 && low.abs() < f32::EPSILON {
                *low = 0.0;
            }
            (input[index] - (1.0 - self.bass) * *low) * self.gain
        });
        let peak = output[0]
            .abs()
            .max(output[1].abs())
            .max(self.peak * mixer.meter_decay);
        // Half a percentage point is the lowest peak the meter can display.
        self.peak = if peak < 0.005 { 0.0 } else { peak };
        output
    }

    fn status(&self) -> ChannelStatus {
        ChannelStatus {
            fader: self.fader,
            fader_open: self.gain > 0.0,
            bass_eq: self.bass_eq,
            level: (self.peak.clamp(0.0, 1.0) * 100.0).round() as u8,
        }
    }
}

#[derive(Clone, Copy)]
struct Mixer {
    step: f32,
    low_pass: f32,
    meter_decay: f32,
}

// Leave headroom for two channels at nominal gain.
const MIX_GAIN: f32 = 0.5;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Snapshot {
    pub frame: u64,
    pub capture: Option<usize>,
    pub division: usize,
    pub queued: bool,
    pub bass: bool,
    pub stopped: bool,
}

impl Snapshot {
    pub fn played_frame(self) -> u64 {
        self.frame.saturating_sub(1)
    }

    pub fn encode(self) -> u64 {
        let capture = self.capture.map_or(0, |beat| beat as u64 + 1);
        let division = self.division >> 1;
        (self.frame << 8)
            | capture
            | ((division as u64) << 3)
            | (u64::from(self.queued) << 5)
            | (u64::from(self.bass) << 6)
            | (u64::from(self.stopped) << 7)
    }

    pub fn decode(word: u64) -> Self {
        let capture = (word & 7) as usize;
        let division = ((word >> 3) & 3) as usize;
        Self {
            frame: word >> 8,
            capture: capture.checked_sub(1),
            division: (division * 2).max(1),
            queued: word & 32 != 0,
            bass: word & 64 != 0,
            stopped: word & 128 != 0,
        }
    }
}

pub(crate) mod dub;
pub use dub::{Gesture, Pace};
pub struct Engine {
    // Paired-cue fixture for the pre-existing sample-by-sample DSP tests.
    #[cfg(test)]
    dub: Option<Box<dub::Dub>>,
    live: Option<Box<dub::Dub>>,
    grid: Grid,
    local: Option<Transport>,
    a: Vec<f32>,
    b: Vec<f32>,
    state: Snapshot,
    launch: Option<u64>,
    channels: [Channel; 2],
    mixer: Mixer,
    last_a: f32,
    blend_from: f32,
    blend_left: usize,
    stop_left: Option<usize>,
}

impl Engine {
    pub fn new(grid: Grid, a: Vec<f32>, b: Vec<f32>) -> Self {
        assert_eq!(a.len(), grid.bar());
        assert_eq!(b.len(), grid.bar());
        Self::with_sources(grid, a, b, None)
    }

    pub fn local(grid: Grid) -> Self {
        Self::with_sources(grid, Vec::new(), Vec::new(), Some(Transport::new()))
    }

    fn with_sources(grid: Grid, a: Vec<f32>, b: Vec<f32>, local: Option<Transport>) -> Self {
        let a_fader = if local.is_some() { 0 } else { 100 };
        Self {
            grid,
            #[cfg(test)]
            dub: None,
            live: local
                .as_ref()
                .map(|_| Box::new(dub::Dub::new(grid.sample_rate, 20_000))),
            local,
            a,
            b,
            state: Snapshot {
                division: 1,
                ..Snapshot::default()
            },
            launch: None,
            channels: [Channel::new(a_fader), Channel::new(0)],
            mixer: Mixer {
                step: 1.0 / (0.020 * grid.sample_rate as f32),
                low_pass: 1.0 - (-std::f32::consts::TAU * 220.0 / grid.sample_rate as f32).exp(),
                meter_decay: (-1.0 / (0.120 * grid.sample_rate as f32)).exp(),
            },
            last_a: 0.0,
            blend_from: 0.0,
            blend_left: 0,
            stop_left: None,
        }
    }

    pub fn is_demo(&self) -> bool {
        self.local.is_none()
    }

    pub fn snapshot(&self) -> Snapshot {
        self.state
    }

    fn processor(&self) -> Option<&dub::Dub> {
        #[cfg(test)]
        if let Some(d) = &self.dub {
            return Some(d);
        }
        self.live.as_deref()
    }

    pub(crate) fn publish(&self, p: &crate::Panel) {
        if let Some(d) = self.processor() {
            d.publish(p);
        } else {
            p.meters.store(0, std::sync::atomic::Ordering::Release);
        }
    }
    pub(crate) fn dub_info(&self) -> u64 {
        self.processor().map_or(0, dub::Dub::snapshot)
    }
    pub fn channel_status(&self) -> [ChannelStatus; 2] {
        #[cfg(test)]
        if let Some(d) = &self.dub {
            let mut status = d.status;
            if d.running && d.history.active() {
                let levels = d.history.meters(d.frame).levels;
                for i in 0..2 {
                    status[i].level = levels[i];
                }
            }
            return status;
        }
        let mut status = self.channels.each_ref().map(Channel::status);
        if let Some(d) = &self.live
            && d.history.active()
        {
            let levels = d.history.meters(d.frame).levels;
            for i in 0..2 {
                status[i].level = if d.running { levels[i] } else { 0 };
            }
        }
        status
    }

    pub fn track_positions(&self) -> [TrackPosition; 2] {
        if let Some(d) = &self.live
            && d.history.active()
        {
            return d.history.replay_positions(d.frame, d.running);
        }
        let Some(tr) = self.local.as_ref() else {
            return Default::default();
        };
        #[cfg(test)]
        if let Some(d) = &self.dub {
            return tr.positions_behind(d.history.behind());
        }
        tr.positions()
    }

    pub fn launch_wait(&self) -> u64 {
        self.local.as_ref().map_or(0, Transport::launch_wait)
    }

    pub fn take_transport_notice(&mut self) -> Option<TransportNotice> {
        self.local.as_mut().and_then(|local| local.notice.take())
    }

    /// Swaps the new and old buffers so the caller can reclaim them off the audio thread.
    pub fn load(&mut self, deck: Deck, samples: &mut Vec<Stereo>) -> bool {
        self.load_prepared(deck, samples, None)
    }

    /// Synchronous preparation for offline callers. The stream receives analyzed buffers.
    pub fn load_prepared(
        &mut self,
        deck: Deck,
        samples: &mut Vec<Stereo>,
        grid: Option<PreparedGrid>,
    ) -> bool {
        let mut audio =
            crate::analysis::Analyzed::new(std::mem::take(samples), self.grid.sample_rate);
        let accepted = self.load_analyzed(deck, &mut audio, grid);
        *samples = audio.samples;
        accepted
    }

    pub(crate) fn load_analyzed(
        &mut self,
        deck: Deck,
        audio: &mut crate::analysis::Analyzed,
        grid: Option<PreparedGrid>,
    ) -> bool {
        let Some(local) = &mut self.local else {
            return false;
        };
        let index = deck as usize;
        let channel = &mut self.channels[index];
        let positions = local.positions();
        let position = positions[index];
        if self.live.as_ref().is_none_or(|d| d.history.armed())
            || self.stop_left.is_some()
            || audio.samples.is_empty()
            || position.armed
            || positions[1 - index].armed
            || (position.playing && (channel.gain > 0.0 || channel.fader > 0))
            || (channel.gain > 0.0
                && (channel.bass < 1.0 || channel.bass_eq < 100)
                && channel
                    .low
                    .iter()
                    .any(|sample| sample.abs() >= f32::EPSILON))
        {
            return false;
        }
        let fader = local.replace(deck, audio);
        *channel = Channel::new(fader);
        self.live
            .as_mut()
            .unwrap()
            .replaced(index, local.playing()[1 - index]);
        if let Some(grid) = grid {
            local.grid(deck, grid);
        }
        true
    }

    /// Returns false if cueing would interrupt playback or a pending launch.
    pub fn cue(&mut self, deck: Deck) -> bool {
        if self.live.as_ref().is_none_or(|d| d.history.armed()) {
            return false;
        }
        if let Some(local) = &mut self.local
            && self.stop_left.is_none()
        {
            let index = deck as usize;
            let positions = local.positions();
            let position = positions[index];
            let channel = &self.channels[index];
            if positions[1 - index].armed
                || ((position.playing || position.armed)
                    && (channel.gain > 0.0 || channel.fader > 0))
            {
                return false;
            }
            local.cue(deck);
            self.live
                .as_mut()
                .unwrap()
                .replaced(index, local.playing()[1 - index]);
        }
        true
    }

    pub fn command(&mut self, command: Command) {
        if command == Command::Stop {
            if self.stop_left.is_none() {
                self.stop_left = Some(self.grid.fade);
            }
            return;
        }
        if self.stop_left.is_some() {
            return;
        }

        #[cfg(test)]
        if command == Command::Playground && self.dub.is_none() {
            if let Some(tr) = &mut self.local {
                match tr.start_pair(self.grid.sample_rate) {
                    Ok((tempo, end)) => {
                        let mut d = self.live.take().unwrap();
                        d.begin(tempo, end, tr.levels());
                        d.suggest(tr);
                        self.dub = Some(d);
                    }
                    Err(reason) => tr.notice = Some(reason),
                }
            }
            return;
        }
        #[cfg(test)]
        if let Some(d) = &mut self.dub {
            if d.exiting || (d.frame == d.end && command != Command::Playground) {
                return;
            }
            d.dismiss_trade_notice();
            match command {
                Command::Playground => {
                    d.running = false;
                    d.exiting = true;
                }
                Command::DubToggle if d.frame < d.end => {
                    d.running = !d.running;
                    if d.running {
                        self.local.as_mut().unwrap().dub_play(true);
                    }
                }
                Command::Clear => {
                    d.clear();
                    d.suggest(self.local.as_ref().unwrap());
                }
                Command::LoopMix => d.loop_mix(),
                Command::Transition(pace) => d.commit(self.local.as_ref().unwrap(), pace),
                Command::TradeHighs | Command::TradeMids => {
                    let band = if command == Command::TradeHighs { 2 } else { 1 };
                    d.trade(self.local.as_ref().unwrap(), band);
                }
                _ if d.history.active() => return,
                Command::Hold => {
                    d.hold();
                    d.suggest(self.local.as_ref().unwrap());
                }
                Command::Throw(kind) => d.trigger(kind),
                Command::Keep => d.keep(),
                Command::AutoEcho => d.auto_echo = !d.auto_echo,
                Command::SmartMaster => d.toggle_master(),
                Command::Blend => {
                    d.history.disarm();
                    d.finish_or_open(self.local.as_ref().unwrap());
                }
                Command::Steer(b) => {
                    d.steer(b);
                    d.suggest(self.local.as_ref().unwrap());
                }
                Command::Highs(b) => d.highs(b),
                Command::SwapBass => d.swap(),
                Command::Fader(deck, step) => step.apply(&mut d.trims[deck as usize * 2]),
                Command::BassEq(deck, step) => step.apply(&mut d.trims[deck as usize * 2 + 1]),
                _ => {}
            }
            return;
        }
        if let (Some(d), Some(tr)) = (&mut self.live, &mut self.local) {
            match d.live_command(tr, &mut self.channels, command) {
                Ok(true) => return,
                Err(reason) => {
                    tr.notice = Some(reason);
                    return;
                }
                Ok(false) => {}
            }
        }
        if let Command::Cue(deck) = command {
            self.cue(deck);
            return;
        }

        if let Some(local) = &mut self.local {
            let playing = local.playing();
            let clocks = [0, 1].map(|i| local.clock(i, self.grid.sample_rate));
            match command {
                Command::Play(deck) => local.play(deck),
                Command::Toggle(deck) => local.toggle(deck, self.grid.sample_rate),
                Command::Sync(deck) => local.sync(deck, self.grid.sample_rate),
                Command::Arm(deck) => {
                    local.arm(deck, self.grid.sample_rate, crate::local::LaunchTiming::Bar)
                }
                Command::QueueDeck(deck, timing) => {
                    local.queue(deck, self.grid.sample_rate, timing)
                }
                Command::Nudge(deck, earlier) => local.nudge(deck, earlier, self.grid.sample_rate),
                Command::SetGrid(deck, bpm, anchor) => local.grid(
                    deck,
                    PreparedGrid {
                        bpm,
                        anchor,
                        cue: LaunchCue::GridStart,
                    },
                ),
                Command::Prepare(deck, grid) => local.grid(deck, grid),
                Command::PrepTransport(deck, seek) => {
                    local.prep_transport(deck, seek, self.grid.sample_rate)
                }
                Command::Metronome(deck) => local.metronome(deck),
                Command::Fader(deck, step) => step.apply(&mut self.channels[deck as usize].fader),
                Command::BassEq(deck, step) => {
                    step.apply(&mut self.channels[deck as usize].bass_eq)
                }
                _ => {}
            }
            if let Some(d) = &mut self.live {
                d.after_transport(local, playing, clocks);
            }
            return;
        }

        let bar = self.grid.bar() as u64;
        match command {
            Command::Fader(deck, step) => step.apply(&mut self.channels[deck as usize].fader),
            Command::BassEq(deck, step) => step.apply(&mut self.channels[deck as usize].bass_eq),
            Command::Capture { displayed_frame } => {
                let phase = (displayed_frame % bar) as usize;
                self.state.capture = Some(self.grid.beat(phase));
                self.state.division = 1;
                self.start_blend();
            }
            Command::Halve if self.state.capture.is_some() && self.state.division < 4 => {
                self.state.division *= 2;
                self.start_blend();
            }
            Command::Queue if !self.state.bass && self.launch.is_none() => {
                // A command observed exactly on a downbeat targets the following bar.
                self.launch = Some((self.state.frame / bar + 1) * bar);
                self.state.queued = true;
            }
            _ => {}
        }
    }

    fn start_blend(&mut self) {
        self.blend_from = self.last_a;
        self.blend_left = self.grid.fade;
    }

    pub fn render(&mut self, frames: usize, mut write: impl FnMut(f32)) {
        self.render_stereo(frames, |[left, right]| write((left + right) * 0.5));
    }

    pub fn render_stereo(&mut self, frames: usize, mut write: impl FnMut(Stereo)) {
        for _ in 0..frames {
            write(self.next_sample());
        }
    }

    fn next_sample(&mut self) -> Stereo {
        if self.state.stopped {
            return [0.0; 2];
        }

        #[cfg(test)]
        if self.dub.as_ref().is_some_and(|d| d.finished_exit()) {
            self.dub.as_mut().unwrap().clear();
            self.live = self.dub.take();
            let tr = self.local.as_mut().unwrap();
            tr.cue(Deck::A);
            tr.cue(Deck::B);
            // Discard any residual pre-performance EQ without changing mixer settings.
            for ch in &mut self.channels {
                ch.low = [0.; 2];
                ch.peak = 0.;
            }
        }
        let mut sample = if let Some(local) = &mut self.local {
            if let Some(d) = &mut self.live {
                d.live_sample(local, &mut self.channels, self.mixer, self.grid.sample_rate)
            } else {
                #[cfg(test)]
                {
                    self.dub.as_mut().unwrap().next(
                        local,
                        self.grid.sample_rate,
                        self.mixer.meter_decay,
                        None,
                    )
                }
                #[cfg(not(test))]
                unreachable!("local transport always has its preallocated mixer")
            }
        } else {
            let [a, b] = self.demo_inputs();
            let a = self.channels[0].process(a, self.mixer);
            let b = self.channels[1].process(b, self.mixer);
            std::array::from_fn(|index| MIX_GAIN * (a[index] + b[index]))
        };
        if let Some(left) = &mut self.stop_left {
            *left -= 1;
            let gain = *left as f32 / self.grid.fade as f32;
            sample = sample.map(|value| value * gain);
            self.state.stopped = *left == 0;
            if self.state.stopped {
                for channel in &mut self.channels {
                    channel.peak = 0.0;
                }
            }
        }

        self.state.frame += 1;
        sample
    }

    fn demo_inputs(&mut self) -> [Stereo; 2] {
        let frame = self.state.frame;
        let phase = (frame % self.grid.bar() as u64) as usize;
        if self.launch == Some(frame) {
            self.state.bass = true;
            self.state.queued = false;
            self.launch = None;
        }

        let mut a = if let Some(capture) = self.state.capture {
            let roll = self.grid.roll_slice(phase, capture, self.state.division);
            self.a[roll.source_frame()] * self.grid.edge_gain(roll.offset, roll.length)
        } else {
            self.a[phase]
        };

        if self.blend_left != 0 {
            let weight = self.blend_left as f32 / self.grid.fade as f32;
            a += (self.blend_from - a) * weight;
            self.blend_left -= 1;
        }
        self.last_a = a;
        let b = if self.state.bass { self.b[phase] } else { 0.0 };
        [[a; 2], [b; 2]]
    }
}
