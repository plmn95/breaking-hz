//! Paired transport, three-band crossfade and a one-beat sampler.
//! Buffers are reserved for the slowest legal tempo before starting the stream.
mod history;
mod live;
mod master;
mod transition;
pub use transition::Pace;
mod space;
use super::*;

pub(crate) const CAN_RESUME: u64 = 1 << 14;

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Gesture {
    Tape,
    Scatter,
    Bloom,
    Ghost,
}

struct Fragment {
    audio: Vec<Stereo>,
    peaks: [u8; 512],
    len: usize,
}
impl Fragment {
    fn new(n: usize) -> Self {
        Self {
            audio: vec![[0.; 2]; n],
            peaks: [0; 512],
            len: 0,
        }
    }
}

fn beats_left(frames: usize, beat: f64) -> u8 {
    if frames == 0 {
        0
    } else {
        1 + ((frames - 1) as f64 / beat) as u8
    }
}
fn ramp(start: f64, end: f64, t: f64) -> f32 {
    let x = ((t - start) / (end - start)).clamp(0., 1.) as f32;
    x * x * (3. - 2. * x)
}
struct Delay {
    buf: Vec<f32>,
    n: usize,
    filled: usize,
}
impl Delay {
    fn new(len: usize) -> Self {
        Self {
            buf: vec![0.; len],
            n: 0,
            filled: 0,
        }
    }
    fn read(&self) -> f32 {
        if self.filled < self.buf.len() {
            0.
        } else {
            self.buf[self.n]
        }
    }
    fn push(&mut self, v: f32) {
        self.buf[self.n] = v;
        self.n = (self.n + 1) % self.buf.len();
        self.filled = (self.filled + 1).min(self.buf.len());
    }
}
fn lp(y: &mut f32, x: f32, a: f32) -> f32 {
    *y += a * (x - *y);
    *y
}
fn slide(y: &mut f32, to: f32, step: f32) {
    *y += (to - *y).clamp(-step, step);
}
#[derive(Clone, Copy)]
struct Move {
    trade: bool,
    start: usize,
    duration: usize,
    from: f32,
    to: f32,
    finish: Option<(usize, usize)>,
}
#[derive(Default)]
struct Blend {
    bands: [f32; 3],
    moves: [Option<Move>; 3],
    open: bool,
    finish: bool,
    target_b: bool,
    bias: f32,
    bass_b: bool,
    high: f32,
}
impl Blend {
    fn percentages(&self) -> [u8; 3] {
        self.bands.map(|v| (100. * v).round() as u8)
    }

    fn schedule(&mut self, band: usize, start: usize, duration: usize, to: f32) -> &mut Move {
        self.moves[band].insert(Move {
            trade: false,
            start,
            duration,
            from: self.bands[band],
            to,
            finish: None,
        })
    }
    fn advance(&mut self, frame: usize) {
        for i in 0..3 {
            if let Some(m) = self.moves[i]
                && frame >= m.start
            {
                if frame - m.start >= m.duration {
                    self.bands[i] = m.to;
                    if let Some((resume, exit)) = m.finish {
                        self.schedule(i, resume, exit - resume, f32::from(self.target_b));
                    } else {
                        self.moves[i] = None;
                    }
                } else {
                    self.bands[i] = m.from
                        + (m.to - m.from) * ramp(0., m.duration as f64, (frame - m.start) as f64);
                }
            }
        }
        if self.finish && self.moves.iter().all(Option::is_none) {
            self.open = false;
            self.finish = false;
        }
    }
    fn stop(&mut self) {
        self.moves = [None; 3];
        self.finish = false;
        self.open = self.bands != [0.; 3] && self.bands != [1.; 3];
        self.bias = self.bands[1];
        self.high = self.bands[2];
        self.bass_b = self.bands[0] >= 0.5;
    }
}
// Shared by the audio and terminal sides of the packed panel word.
pub(crate) mod trade_notice {
    pub const PAUSED: u8 = 1;
    pub const FINISHING: u8 = 2;
    pub const A_MIDS: u8 = 3;
    pub const B_MIDS: u8 = 4;
    pub const A_HIGHS: u8 = 5;
    pub const B_HIGHS: u8 = 6;
}

struct TradeSend {
    start: usize,
    deck: usize,
    band: usize,
    level: f32,
}

pub(super) struct Dub {
    live: live::Live,
    trade_send: Option<TradeSend>,
    trade_notice: (u8, usize),
    #[cfg(test)]
    pub exiting: bool,
    pub(super) history: history::History,
    plan: Option<transition::Plan>,
    last_enter: Option<usize>,
    pub auto_echo: bool,
    throw_level: f32,
    throw_deck: usize,
    suggestion: Option<transition::Plan>,
    master: master::Master,
    impact: Option<usize>,
    repeat: Vec<Stereo>,
    repeat_power: [f32; 4],
    repeat_start: usize,
    repeat_gain: f32,
    cancel_repeat: bool,
    kind: Gesture,
    bloom: space::Space,
    bloom_active: bool,
    ghost: Fragment,
    candidate: Fragment,
    frozen: bool,
    candidate_audible: bool,
    ghost_missing: bool,
    ghost_in_saved: bool,
    pub running: bool,
    pub frame: usize,
    pub end: usize,
    pub trims: [u8; 4],
    pub status: [ChannelStatus; 2],
    smoothed: [f32; 4],
    peak: Stereo,
    gate: f32,
    rate: f32,
    beat: f64,
    tick: usize,
    boundary: usize,
    tape: space::Space,
    bass: [Stereo; 2],
    reply: Stereo,
    hp: Stereo,
    color: Stereo,
    alpha: [f32; 3],
    record: Vec<Stereo>,
    saved: Vec<Stereo>,
    written: usize,
    len: usize,
    bins: [f32; 8],
    trace: u16,
    pending: bool,
    change: bool,
    shape: usize,
    launch: Option<usize>,
    held: bool,
    recall: bool,
    until: usize,
    pulse: f32,
    fade: f32,
    clearing: bool,
    after_clear: Option<(Gesture, bool)>,
    capture_tick: usize,
    fx: f32,
    blend: Blend,
    upper: [Stereo; 2],
    crossover: f32,
    recording: [u8; 512],
    captured: [u8; 512],
    revision: u32,
    empty: bool,
}

impl Dub {
    pub fn new(rate: u32, tempo: u32) -> Self {
        let beat = rate as f64 * 60000. / tempo as f64;
        // A sustained negative nudge can stretch even the slowest beat.
        let n = (beat / 0.95).ceil() as usize + 2;
        Self {
            live: Default::default(),
            trade_send: None,
            trade_notice: (0, 0),
            #[cfg(test)]
            exiting: false,
            history: history::History::new(8 * n, rate),
            plan: None,
            last_enter: None,
            auto_echo: true,
            throw_level: 0.,
            throw_deck: 0,
            suggestion: None,
            master: master::Master::new(rate as f32, [0.; 2]),
            impact: None,
            repeat: vec![[0.; 2]; 4 * n.div_ceil(4)],
            repeat_power: [0.; 4],
            repeat_start: 0,
            repeat_gain: 0.,
            cancel_repeat: false,
            kind: Gesture::Tape,
            bloom: space::Space::new(2, rate as f32, (beat * 4.) as f32),
            bloom_active: false,
            ghost: Fragment::new(n),
            candidate: Fragment::new(n),
            frozen: false,
            candidate_audible: false,
            ghost_missing: false,
            ghost_in_saved: false,
            running: false,
            frame: 0,
            end: 0,
            trims: [100; 4],
            status: [
                ChannelStatus {
                    fader: 100,
                    bass_eq: 100,
                    fader_open: true,
                    ..Default::default()
                },
                ChannelStatus {
                    bass_eq: 0,
                    ..Default::default()
                },
            ],
            smoothed: [1.; 4],
            peak: [0.; 2],
            gate: 0.,
            rate: rate as f32,
            beat,
            tick: 0,
            boundary: beat.round() as usize,
            tape: space::Space::new(0, rate as f32, (beat * 4.) as f32),
            bass: [[0.; 2]; 2],
            reply: [0.; 2],
            hp: [0.; 2],
            color: [0.; 2],
            alpha: [165., 235., 5900.]
                .map(|f| 1. - (-std::f32::consts::TAU * f / rate as f32).exp()),
            record: vec![[0.; 2]; n],
            saved: vec![[0.; 2]; n],
            written: 0,
            len: 0,
            bins: [0.; 8],
            trace: 0,
            pending: false,
            change: false,
            shape: 0,
            launch: None,
            held: false,
            recall: false,
            until: 0,
            pulse: 0.,
            fade: 1.,
            clearing: false,
            after_clear: None,
            capture_tick: 0,
            fx: 0.,
            blend: Blend::default(),
            upper: [[0.; 2]; 2],
            crossover: 1. - (-std::f32::consts::TAU * 3300. / rate as f32).exp(),
            recording: [0; 512],
            captured: [0; 512],
            revision: 0,
            empty: false,
        }
    }
    #[cfg(test)]
    pub fn finished_exit(&self) -> bool {
        self.exiting && self.gate == 0.
    }
    #[cfg(test)]
    pub fn begin(&mut self, tempo: u32, end: usize, levels: [f32; 2]) {
        self.master = master::Master::new(self.rate, levels);
        self.beat = f64::from(self.rate) * 60000. / f64::from(tempo);
        self.tape.set_beat(self.beat as f32);
        self.bloom.set_beat(self.beat as f32);
        self.end = end;
        self.exiting = false;
        self.running = false;
        self.trims = [100; 4];
        self.smoothed = [1.; 4];
        self.status = [
            ChannelStatus {
                fader: 100,
                bass_eq: 100,
                fader_open: true,
                level: 0,
            },
            ChannelStatus::default(),
        ];
        self.kind = Gesture::Tape;
        self.shape = 0;
        self.reset();
    }
    fn wipe(&mut self) {
        self.impact = None;
        self.repeat_gain = 0.;
        self.cancel_repeat = false;
        self.ghost.len = 0;
        self.ghost_in_saved = false;
        self.ghost_missing = false;
        self.candidate.len = 0;
        self.bloom.reset();
        self.bloom_active = false;
        self.reply = [0.; 2];
        self.pending = false;
        self.change = false;
        self.launch = None;
        self.held = false;
        self.recall = false;
        self.len = 0;
        self.trace = 0;
        self.pulse = 0.;
        self.throw_level = 0.;
        self.trade_send = None;
        self.trade_notice = (0, 0);
        self.empty = false;
        self.until = 0;
    }
    fn reset(&mut self) {
        self.after_clear = None;
        self.wipe();
        self.tape.reset();
        self.history.clear(0, false);
        self.last_enter = None;
        self.plan = None;
        self.suggestion = None;
        self.live.phase_shift = 0.;
        self.frame = 0;
        self.tick = 0;
        self.boundary = self.beat.round() as usize;
        self.written = 0;
        self.bins = [0.; 8];
        self.bass = [[0.; 2]; 2];
        self.reply = [0.; 2];
        self.hp = [0.; 2];
        self.color = [0.; 2];
        self.fx = 0.;
        self.fade = 1.;
        self.clearing = false;
        self.blend = Blend::default();
        self.upper = [[0.; 2]; 2];
        self.recording.fill(0);
        self.peak = [0.; 2];
        self.gate = 0.;
    }
    pub fn clear(&mut self) {
        self.history.clear(self.frame, self.gate > 0.);
        self.after_clear = None;
        self.cancel_blend();
        if self.running && self.gate > 0. {
            self.clearing = true;
        } else {
            self.wipe();
            self.tape.reset();
            self.fx = 0.;
            self.clearing = false;
            self.fade = 0.;
        }
    }
    pub fn trigger(&mut self, kind: Gesture) {
        self.ghost_missing = false;
        if kind == Gesture::Ghost && (self.ghost.len == 0 || self.clearing) {
            self.ghost_missing = true;
            return;
        }
        if self.clearing {
            self.after_clear = Some((kind, false));
            return;
        }
        self.manual_override();
        if self.kind != kind {
            self.pending = false;
            self.recall = false;
            self.launch = None;
            self.held = false;
            self.change = false;
            self.pulse = 0.;
            self.kind = kind;
        }
        self.throw();
    }
    fn throw(&mut self) {
        self.empty = false;
        if self.launch.is_some() || self.pending || self.recall {
            self.change = true;
        } else {
            self.pending = true;
            // A command can arrive before on_beat processes the first frame of a new beat.
            self.capture_tick = self.tick + 1 + usize::from(self.frame >= self.boundary);
            self.len = 0;
            self.trace = 0;
            self.held = false;
        }
        if self.kind == Gesture::Tape {
            self.pulse = 1.;
        }
    }
    pub fn keep(&mut self) {
        self.ghost_missing = false;
        if self.clearing {
            if let Some((_, keep)) = &mut self.after_clear {
                *keep = !*keep;
            }
            return;
        }
        if self.held || self.recall {
            self.held = false;
            self.recall = false;
            self.change = false;
            self.launch = None;
            self.pending = false;
            self.until = self.tick + 8;
        } else if self.len > 0 || self.pending {
            self.manual_override();
            self.held = self.launch.is_some() || self.pending;
            self.recall = !self.held;
            self.empty = false;
        } else {
            self.empty = true;
        }
    }
    fn beat_frame(&self, beat: usize) -> usize {
        (beat as f64 * self.beat - self.live.phase_shift).round() as usize
    }
    fn bar_ahead(&self, bars: usize) -> usize {
        // Commands arrive before processing the frame at a beat boundary.
        let beat = self.tick + usize::from(self.frame >= self.boundary);
        self.beat_frame((beat / 4 + bars) * 4)
    }
    pub fn toggle_master(&mut self) {
        self.master.toggle(self.gate == 0.);
    }
    pub fn finish_or_open(&mut self, tr: &Transport) {
        self.blend();
        if !self.blend.finish
            || self.pending
            || self.launch.is_some()
            || self.recall
            || self.clearing
        {
            return;
        }
        let impact = self.bar_ahead(2);
        if impact + (self.beat * 4.).ceil() as usize > self.end
            || !tr.incoming_drop(self.blend.target_b, impact - self.frame, self.rate as u32)
        {
            return;
        }
        self.impact = Some(impact);
        self.cancel_repeat = false;
        self.repeat_gain = 1.;
        self.repeat_power.fill(0.);
        let fade = (self.beat * 0.08).round() as usize;
        self.blend
            .schedule(0, impact - fade, fade, f32::from(self.blend.target_b));
    }
    fn manual_override(&mut self) {
        if let Some(impact) = self.impact
            && self.frame < impact
            && !self.cancel_repeat
        {
            self.cancel_repeat = true;
            let beat = self.beat.round() as usize;
            let start = (impact - beat).max(self.frame);
            self.blend.schedule(
                0,
                start,
                impact + beat - start,
                f32::from(self.blend.target_b),
            );
        }
    }
    fn pickup(&mut self, outgoing: Stereo, step: f32) -> Stereo {
        let Some(impact) = self.impact else {
            return [0.; 2];
        };
        if self.cancel_repeat {
            slide(&mut self.repeat_gain, 0., step);
            if self.repeat_gain == 0. {
                self.impact = None;
                return [0.; 2];
            }
        }
        // Save four sixteenths of the audible outgoing contribution. Choose
        // once, before either repeat, so a rest cannot erase a usable slice.
        let n = ((self.beat / 4.).round() as usize).max(1);
        if self.frame >= impact || self.frame < impact - 6 * n {
            return [0.; 2];
        }
        let offset = self.frame - (impact - 6 * n);
        let p = (offset % n) as f64 / n as f64;
        let env = ramp(0., 0.04, p) * (1. - ramp(0.82, 1., p));
        if offset < 4 * n {
            let slice = offset / n;
            self.repeat[offset] = outgoing.map(|x| x * env);
            self.repeat_power[slice] += self.repeat[offset].iter().map(|x| x * x).sum::<f32>();
            if offset + 1 == 4 * n && !self.cancel_repeat {
                let mut best = 0;
                for i in 1..4 {
                    if self.repeat_power[i] >= self.repeat_power[best] {
                        best = i;
                    }
                }
                if self.repeat_power[best] < n as f32 * 1e-6 {
                    self.manual_override();
                }
                self.repeat_start = best * n;
            }
            return [0.; 2];
        }
        let gain = if offset < 5 * n { 0.24 } else { 0.15 };
        self.repeat[self.repeat_start + offset % n].map(|x| x * gain * self.repeat_gain)
    }
    pub fn blend(&mut self) {
        self.plan = None;
        let start = self.bar_ahead(1);
        let bar = (4. * self.beat).round() as usize;
        let b = &mut self.blend;
        if b.finish {
            self.cancel_repeat = true;
            b.stop();
            return;
        }
        if !b.open {
            b.open = true;
            let entered_b = b.bands[1] > 0.5;
            b.target_b = !entered_b;
            b.bass_b = entered_b;
            b.bias = if b.target_b { 0.35 } else { 0.65 };
            b.schedule(1, start, bar, b.bias);
            b.high = if b.target_b { 0.85 } else { 0.15 };
            b.schedule(2, start, bar, b.high);
        } else {
            self.start_finish();
            let b = &mut self.blend;
            let to = if b.target_b { 1. } else { 0. };
            for i in 0..3 {
                b.schedule(i, start, bar * 2, to);
            }
            b.schedule(0, start + bar * 3 / 4, bar / 2, to);
        }
    }
    pub fn dismiss_trade_notice(&mut self) {
        self.trade_notice = (0, 0);
    }

    pub fn trade(&mut self, tr: &Transport, band: usize) {
        self.trade_notice = (0, self.frame + self.rate as usize * 2);
        if self.history.active() {
            return;
        }
        if !self.running || self.blend.finish {
            self.trade_notice.0 = if !self.running {
                trade_notice::PAUSED
            } else {
                trade_notice::FINISHING
            };
            return;
        }

        let b = &mut self.blend;
        // Reverse a tap in flight, even before the gains cross. For other
        // moves trade away from the lead the player hears right now.
        let lead = b.moves[band]
            .filter(|m| m.trade)
            .map_or(b.bands[band], |m| m.to);
        let from = usize::from(lead >= 0.5);
        let to = 1 - from;
        let mut rms = tr.band_rms(0., self.beat, band);
        for (i, level) in rms.iter_mut().enumerate() {
            *level *= self.trims[2 * i] as f32 * 0.01;
        }
        if rms[to] < 0.0005_f32.max(rms[from] * 0.06) {
            self.trade_notice.0 = if band == 1 {
                [trade_notice::A_MIDS, trade_notice::B_MIDS][to]
            } else {
                [trade_notice::A_HIGHS, trade_notice::B_HIGHS][to]
            };
            return;
        }
        if !b.open {
            b.stop();
            b.open = true;
            b.target_b = b.bands[1] < 0.5;
        }
        let target = if to == 1 { 0.9 } else { 0.1 };
        if band == 1 {
            b.bias = target;
        } else {
            b.high = target;
        }
        b.schedule(
            band,
            self.frame,
            (self.rate * 0.020).round() as usize,
            target,
        )
        .trade = true;

        // Only one accent at a time. Rapid taps still move the dry mix.
        if self.trade_send.is_none() && self.echo_available() {
            let share = (self.blend.bands[band] - to as f32).abs();
            // The strongest tape repeat arrives three quarters of a beat later.
            // Check the receiving band there, and limit how hard a loud hit
            // on the departing deck can drive the tape.
            let quarter = self.beat * 0.25;
            let hit = tr.band_rms(0., quarter, band)[from] * self.trims[2 * from] as f32 * 0.01;
            let reply =
                tr.band_rms(3. * quarter, quarter, band)[to] * self.trims[2 * to] as f32 * 0.01;
            let space = 0.025 / (0.025 + rms[to]);
            let accent = 1. + 2.7 * (0.09 / (0.09 + reply)) * (0.1 / (0.1 + hit));
            self.trade_send = Some(TradeSend {
                start: self.frame,
                deck: from,
                band,
                level: share.sqrt() * space * 0.75 * accent,
            });
        }
    }

    fn echo_available(&self) -> bool {
        self.auto_echo && !self.clearing && !self.pending && self.launch.is_none() && !self.recall
    }

    fn trade_echo(&mut self) -> Option<(usize, usize, f32)> {
        let send = self.trade_send.as_ref()?;
        let phase = (self.frame - send.start) as f64 / self.beat;
        if phase >= 0.25 || !self.echo_available() {
            self.trade_send = None;
            return None;
        }
        let envelope = ramp(0., 0.015, phase) * (1. - ramp(0.10, 0.25, phase));
        Some((send.deck, send.band, send.level * envelope))
    }

    pub fn steer(&mut self, right: bool) {
        if !self.blend.open || self.blend.finish {
            return;
        }
        let b = &mut self.blend;
        b.open = true;
        b.target_b = right;
        b.bias = (b.bias + if right { 0.10 } else { -0.10 }).clamp(0.05, 0.95);
        let start = b.moves[1].map_or(self.frame, |m| m.start.max(self.frame));
        b.schedule(1, start, (self.beat * 0.5) as usize, b.bias);
    }
    pub fn highs(&mut self, to_b: bool) {
        let b = &mut self.blend;
        if !b.open || b.finish {
            return;
        }
        b.high = (b.high + if to_b { 0.1 } else { -0.1 }).clamp(0., 1.);
        let start = b.moves[2].map_or(self.frame, |m| m.start.max(self.frame));
        b.schedule(2, start, (self.beat * 0.5) as usize, b.high);
    }
    pub fn swap(&mut self) {
        let start = self.bar_ahead(1);
        let b = &mut self.blend;
        if !b.open || b.finish {
            return;
        }

        b.bass_b = !b.bass_b;
        b.schedule(
            0,
            start,
            (self.beat * 0.5) as usize,
            if b.bass_b { 1. } else { 0. },
        );
    }
    pub fn cancel_blend(&mut self) {
        self.plan = None;
        self.cancel_repeat = true;
        self.blend.stop();
    }
    // Panel word: three band percentages, blend flags, 16-bit phase
    // (65535 = parked), one-based pattern, gesture, Ghost and trade notice.
    pub fn publish(&self, out: &crate::Panel) {
        use std::sync::atomic::Ordering::{Relaxed, Release};
        let b = &self.blend;
        // The live blend is parked at the seam. Even while paused, show the
        // trade positions recorded with the current slice of the loop.
        let replay = self
            .history
            .active()
            .then(|| self.history.meters(self.frame));
        let bands = replay
            .map_or_else(|| b.percentages(), |m| m.bands)
            .map(u64::from);
        let phase = self.launch.map_or(65535, |start| {
            ((self.phase(start) / 4.).min(1.) * 65534.) as u64
        });
        let shape = if self.len > 0 {
            self.shape as u64 + 1
        } else {
            0
        };
        let data = bands[0]
            | bands[1] << 8
            | bands[2] << 16
            | (b.open as u64) << 24
            | (b.finish as u64) << 25
            | (self.destination() as u64) << 26
            | (b.moves[0].is_some() as u64) << 28
            | (self.master.enabled as u64) << 29
            | ((self.impact.is_some() && !self.cancel_repeat) as u64) << 30
            | phase << 32
            | shape << 48
            | (self.kind as u64) << 52
            | (self.ghost_missing as u64) << 54
            | ((self.ghost.len > 0) as u64) << 55
            | (u64::from(if self.frame < self.trade_notice.1 {
                self.trade_notice.0
            } else {
                0
            }) << 56);
        if self.revision != out.revision.load(Relaxed) {
            for (chunk, word) in self.captured.as_chunks::<8>().0.iter().zip(&out.wave) {
                word.store(u64::from_le_bytes(*chunk), Relaxed);
            }
            out.revision.store(self.revision, Release);
        }
        out.timeline.store(self.timeline(), Release);
        out.meters.store(
            if self.running {
                replay.map_or_else(|| self.master.snapshot(), |m| m.master)
            } else {
                0
            },
            Release,
        );
        out.data.store(data, Release);
    }
    fn on_beat(&mut self) {
        self.tick += 1;
        self.boundary = self.beat_frame(self.tick + 1);
        if self.pending && self.tick >= self.capture_tick {
            self.pending = false;
            if self.kind == Gesture::Ghost && self.ghost.len > 0 {
                self.ghost_in_saved = false;
                self.len = self.ghost.len;
                self.captured = self.ghost.peaks;
                self.revision = self.revision.wrapping_add(1);
                self.shape = (self.shape + 1) % 4;
                self.launch = Some(self.tick);
            } else if self.kind != Gesture::Ghost
                && self.bins.iter().copied().fold(0., f32::max) > 0.001
            {
                std::mem::swap(&mut self.record, &mut self.saved);
                self.len = self.written;
                self.captured = self.recording;
                self.revision = self.revision.wrapping_add(1);
                self.trace = self.bins.iter().enumerate().fold(0, |mask, (i, x)| {
                    mask | (((x * 10.).ceil().min(3.) as u16) << (i * 2))
                });
                self.shape = (self.frame ^ (self.trace as usize >> 4) ^ self.tick) % 4;
                self.launch = Some(self.tick);
            } else {
                self.recall = false;
                self.held = false;
                self.change = false;
                self.empty = true;
            }
        }
        if self.candidate.len > 0 && self.blend.finish && !self.frozen {
            self.frozen = self.candidate_audible && self.candidate.len == self.written;
            if !self.frozen {
                self.candidate_audible = false;
                self.candidate.peaks.fill(0);
                self.candidate.len = 0;
            }
        }
        self.bins = [0.; 8];
        self.recording.fill(0);
        self.written = 0;
        if self.change && self.len > 0 {
            self.shape = (self.shape + 1 + self.tick % 3) % 4;
            self.launch = Some(self.tick);
            self.change = false;
        }
        if self.recall && self.len > 0 {
            self.held = true;
            self.recall = false;
            self.launch = Some(self.tick);
        }
        if let Some(at) = self.launch
            && self.tick >= at + 4
        {
            if self.held {
                self.launch = Some(self.tick);
            } else {
                self.launch = None;
                self.until = self.tick + 8;
            }
        }
        if self.launch.is_none() && !self.recall && self.tick >= self.until {
            self.len = 0;
            self.trace = 0;
        }
    }
    // Count from the actual launch sample so each kept bar starts at phase zero.
    fn phase(&self, start: usize) -> f64 {
        let first = self.beat_frame(start);
        self.frame.saturating_sub(first) as f64 / self.beat
    }
    fn answer(&self) -> Stereo {
        let Some(start) = self.launch else {
            return [0.; 2];
        };
        let phase = self.phase(start);
        let (position, gain) = slice(self.kind, self.shape, phase);
        let source = if self.kind == Gesture::Ghost && !self.ghost_in_saved {
            &self.ghost.audio
        } else {
            &self.saved
        };
        source[((position * self.len as f64).round() as usize).min(self.len - 1)].map(|x| x * gain)
    }
    pub fn snapshot(&self) -> u64 {
        let stage = if self.clearing {
            7
        } else if self.empty {
            6
        } else if self.recall || (self.held && self.pending) {
            4
        } else if self.held {
            5
        } else if self.pending {
            1
        } else if self.launch.is_some() {
            2
        } else if self.len > 0 {
            3
        } else {
            0
        };
        // Trim values use seven bits. Spare high bits carry mode and transport.
        1 << 47
            | if self.live.resume.contains(&true) {
                CAN_RESUME
            } else {
                0
            }
            | (self.live.entry.is_some() as u64) << 15
            | stage << 16
            | (self.shape as u64) << 22
            | self
                .trims
                .iter()
                .enumerate()
                .fold(0, |m, (i, v)| m | (*v as u64) << (24 + i * 8))
            | (self.running as u64) << 31
            | ((self.frame == self.end && self.end != 0) as u64) << 39
            | ((self.fx * 255.).min(255.) as u64) << 56
    }
    pub fn next(
        &mut self,
        tr: &mut Transport,
        rate: u32,
        meter_decay: f32,
        mut local: Option<(&mut [Channel; 2], Mixer)>,
    ) -> Stereo {
        let step = 1. / (self.rate * 0.008);
        slide(&mut self.gate, if self.running { 1. } else { 0. }, step);
        if local.is_none() && !self.history.active() {
            self.gate = self.gate.min((self.end - self.frame) as f32 * step);
        }
        if self.gate == 0. {
            self.master.meters = [0.; 7];
            self.fx = 0.;
            for ch in &mut self.status {
                ch.level = 0;
            }
            if self.clearing {
                self.clear();
            }
            tr.dub_play(false);
            return [0.; 2];
        }
        if self.history.active() {
            return self.replay(tr);
        }
        if self.frame >= self.boundary {
            self.on_beat();
            if self.tick.is_multiple_of(4) {
                if self.plan.is_some() {
                    self.trade_mids();
                } else {
                    self.suggest(tr);
                }
            }
        }
        let finishing = self.blend.finish;
        self.blend.advance(self.frame);
        if finishing && !self.blend.finish {
            self.plan = None;
            self.suggest(tr);
            self.impact = None;
            // A kept Ghost must survive replacement of the outgoing memory.
            if self.kind == Gesture::Ghost && !self.ghost_in_saved && self.len > 0 {
                std::mem::swap(&mut self.saved, &mut self.ghost.audio);
                self.ghost_in_saved = true;
            }
            if !self.frozen {
                self.candidate.len = 0;
            }
            std::mem::swap(&mut self.ghost, &mut self.candidate);
            self.ghost_missing = false;
        }
        let col = ((self.written as f64 * 512. / self.beat) as usize).min(511);
        for k in 0..4 {
            slide(&mut self.smoothed[k], self.trims[k] as f32 * 0.01, step);
        }
        let (mut tracks, click) = tr.next(rate);
        if let Some((channels, mixer)) = &mut local {
            for i in 0..2 {
                tracks[i] = channels[i].process(tracks[i], *mixer);
                self.trims[2 * i] = channels[i].fader;
                self.trims[2 * i + 1] = channels[i].bass_eq;
            }
            slide(&mut self.live.depth, f32::from(self.live.engaged), step);
        }
        // The displayed segments use square-root compression.
        self.master.update(meter_decay * meter_decay);
        let mut bed = [0.; 2];
        let trade = self.trade_echo();
        let throw = self.echo_throw();
        // During the fade-out a new steering command can reverse the
        // destination. Keep the retiring send and attenuation on its source.
        if throw > 0. {
            self.throw_deck = usize::from(!self.blend.target_b);
        }
        slide(&mut self.throw_level, throw, step);
        let mut echo_send = [0.; 2];
        let mut outgoing = [0.; 2];
        let mut dry_power = 0.;
        for i in 0..2 {
            let mut peak = 0f32;
            let [lo, mid, hi] = self
                .blend
                .bands
                .map(|p| if i == 0 { (1. - p).sqrt() } else { p.sqrt() });
            // Local channels have already applied the fader and low EQ.
            // Resolve the gains once for both stereo samples.
            let (weights, gain, low_eq, mix_gain) = if local.is_some() {
                (
                    [lo, mid, hi].map(|v| 1. + (v - 1.) * self.live.depth),
                    self.master.gains[i],
                    1.,
                    MIX_GAIN,
                )
            } else {
                (
                    [lo, mid, hi],
                    self.smoothed[i * 2] * self.master.gains[i],
                    self.smoothed[i * 2 + 1],
                    0.77,
                )
            };
            let [lo, mid, hi] = weights;
            for c in 0..2 {
                let x = tracks[i][c];
                let bass = lp(&mut self.bass[i][c], x, self.alpha[0]);
                let body = lp(&mut self.upper[i][c], x, self.crossover);
                let mut bands = [lo * low_eq * bass, mid * (body - bass), hi * (x - body)];
                if i == self.throw_deck && self.throw_level > 0. {
                    echo_send[c] = gain * self.throw_level * (bands[1] + 0.25 * bands[2]);
                    bands[1] *= 1. - 0.58 * self.throw_level;
                    bands[2] *= 1. - 0.75 * self.throw_level;
                }
                if let Some((deck, band, level)) = trade
                    && deck == i
                {
                    let departing = if band == 1 { body - bass } else { x - body };
                    echo_send[c] += gain * level * departing;
                }
                for (j, v) in bands.iter().enumerate() {
                    let meter = &mut self.master.meters[i * 3 + j];
                    *meter = meter.max((gain * v).abs());
                }
                let sample = if local.is_some() && self.live.depth == 0. {
                    gain * x
                } else {
                    gain * (bands[0] + bands[1] + bands[2])
                };
                let contribution = mix_gain * sample;
                dry_power += contribution * contribution;
                if i == usize::from(!self.blend.target_b) {
                    outgoing[c] = contribution;
                }
                peak = peak.max(sample.abs());
                bed[c] += contribution;
                // Capture only the outgoing contribution after band gains and trims.
                if self.blend.finish
                    && i == usize::from(!self.blend.target_b)
                    && self.blend.moves[1].is_some_and(|m| self.frame >= m.start)
                    && !self.frozen
                {
                    self.candidate_audible |= sample.abs() > 1e-7;
                    self.candidate.audio[self.candidate.len][c] = contribution;
                    self.candidate.peaks[col] =
                        self.candidate.peaks[col].max((sample.abs() * 308.) as u8);
                    self.candidate.len += usize::from(c == 1);
                }
            }
            self.peak[i] = (self.peak[i] * meter_decay).max(peak);
            self.status[i] = ChannelStatus {
                fader: (self.trims[2 * i] as f32 * mid).round() as u8,
                bass_eq: (self.trims[2 * i + 1] as f32 * lo).round() as u8,
                fader_open: self.trims[2 * i] > 0 && lo + mid + hi > 0.,
                level: (self.peak[i] * 100.).min(100.) as u8,
            };
        }
        let mut filtered = [0.; 2];
        for c in 0..2 {
            let high = bed[c] - lp(&mut self.hp[c], bed[c], self.alpha[1]);
            filtered[c] = lp(&mut self.color[c], high, self.alpha[2]);
        }
        self.record[self.written] = filtered;
        self.recording[col] =
            self.recording[col].max((filtered[0].abs().max(filtered[1].abs()) * 400.) as u8);
        let bin = ((self.written as f64 * 8. / self.beat) as usize).min(7);
        self.bins[bin] = self.bins[bin].max(filtered[0].abs().max(filtered[1].abs()));
        self.written += 1;
        slide(&mut self.fade, if self.clearing { 0. } else { 1. }, step);
        if self.clearing && matches!(self.blend.bands, [0., 0., 0.] | [1., 1., 1.]) {
            self.master.clear_solo(step);
        }
        if self.clearing && self.fade == 0. {
            self.wipe();
            self.tape.reset();
            self.clearing = false;
            self.fx = 0.;
            if let Some((kind, keep)) = self.after_clear.take() {
                self.trigger(kind);
                if keep {
                    self.keep();
                }
            }
        }
        let mut answer = self.answer();
        let key = bed[0].abs().max(bed[1].abs());
        let wash = self.kind == Gesture::Bloom && self.launch.is_some();
        self.bloom_active |= wash;
        let cloud = if self.bloom_active {
            self.bloom.process(if wash { answer } else { [0.; 2] }, key)
        } else {
            [0.; 2]
        };
        if wash {
            answer = [0.; 2];
        }
        let mut send = [0.; 2];
        for c in 0..2 {
            slide(
                &mut self.reply[c],
                answer[c],
                if self.launch.is_none() { step } else { 2. },
            );
            send[c] = self.pulse * filtered[c] * 1.3 + self.reply[c] * 0.83 + echo_send[c] * 2.2;
        }
        self.pulse = (self.pulse - 1. / (self.rate * 0.36)).max(0.);
        let tail = self.tape.process(send, key);
        let pickup = self.pickup(outgoing, step);
        let mut mix = [0.; 2];
        self.fx *= meter_decay;
        for c in 0..2 {
            let fx = pickup[c] + (self.reply[c] + 1.26 * tail[c] + 1.45 * cloud[c]) * self.fade;
            self.fx = self.fx.max(fx.abs());
            mix[c] = bed[c] + fx;
        }
        let result = if let Some((channels, _)) = &mut local {
            for (i, ch) in channels.iter_mut().enumerate() {
                self.status[i].level = (self.peak[i] * 100.).round().min(100.) as u8;
                if self.live.engaged {
                    ch.peak = self.peak[i];
                }
            }
            if finishing && !self.blend.finish {
                let out = usize::from(!self.blend.target_b);
                channels[out].gain = 0.;
                channels[out].fader = 0;
                self.release_mix();
            }
            if self.live.engaged && !tr.playing().iter().all(|v| *v) {
                self.release_mix();
            }
            if self.live.depth > 0. || self.fx > 0.000001 {
                self.master.process(
                    mix.map(|v| (v + click * MIX_GAIN) / 0.55),
                    dry_power / (0.55 * 0.55),
                )
            } else {
                self.master.dry(mix.map(|v| v + click * MIX_GAIN))
            }
        } else {
            self.master.process(mix, dry_power)
        };
        let result = self.history.record(
            self.frame,
            result,
            self.gate,
            &self.master,
            &self.status,
            &self.blend,
        );
        self.frame += 1;
        if local.is_none() && self.frame >= self.end {
            self.running = false;
            self.clear();
            self.gate = 0.;
            tr.dub_play(false);
        }
        result
    }
}
// Shared by the sampler and ANSI scope. Phase is measured in beats within a bar.
pub(crate) fn slice(kind: Gesture, shape: usize, phase: f64) -> (f64, f32) {
    let (divisions, source) = match kind {
        Gesture::Scatter => (4., SCATTER[shape].get((phase * 4.) as usize)),
        Gesture::Bloom => {
            let p = phase.fract();
            let speed = [0.5, 0.75, 1., 1.25][shape];
            let pos = (phase * speed).fract();
            let env = ramp(0., 0.08, pos) * (1. - ramp(0.82, 1., pos));
            return (
                pos,
                env * (0.6 + 0.28 * (std::f64::consts::TAU * p).sin() as f32),
            );
        }
        Gesture::Ghost => (2., GHOST[shape].get((phase * 2.) as usize)),
        Gesture::Tape => (2., PATTERNS[shape].get((phase * 2.) as usize)),
    };
    let Some(&v) = source else { return (0., 0.) };
    if v == 0 {
        return (0., 0.);
    }
    let p = (phase * divisions).fract();
    let env = ramp(0., 0.018, p) * (1. - ramp(0.82, 1., p));
    (
        (p + (v - 1) as f64) / divisions,
        env * if phase * divisions < 1. { 0.65 } else { 0.53 },
    )
}
const SCATTER: [[usize; 16]; 4] = [
    [1, 0, 3, 2, 0, 4, 0, 1, 2, 0, 0, 3, 0, 4, 2, 0],
    [3, 1, 0, 4, 0, 2, 1, 0, 0, 4, 0, 3, 2, 0, 1, 4],
    [2, 0, 0, 1, 3, 0, 4, 2, 0, 3, 1, 0, 4, 0, 0, 1],
    [4, 3, 2, 0, 1, 0, 0, 2, 4, 0, 3, 1, 0, 0, 2, 3],
];
const GHOST: [[usize; 8]; 4] = [
    [1, 2, 0, 0, 0, 1, 0, 0],
    [2, 1, 0, 0, 2, 0, 0, 0],
    [1, 0, 0, 2, 0, 0, 1, 2],
    [2, 0, 1, 0, 0, 2, 0, 0],
];
const PATTERNS: [[usize; 8]; 4] = [
    [1, 2, 0, 1, 0, 2, 0, 0],
    [1, 0, 2, 0, 1, 2, 0, 1],
    [1, 2, 0, 0, 0, 1, 2, 0],
    [2, 0, 1, 2, 0, 0, 1, 0],
];
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn late_recall_preserves_source_and_resolved_rhythm() {
        for rate in [44100, 48000, 96000] {
            let mut d = Dub::new(rate, 125323);
            d.throw();
            d.bins = [0.35; 8];
            d.written = d.boundary;
            d.record[..d.written].fill([0.3, -0.5]);
            d.frame = d.boundary;
            d.on_beat();
            assert_eq!(d.launch, Some(1));
            let shape = d.shape;
            d.throw();
            d.frame = d.boundary;
            d.on_beat();
            assert_ne!(d.shape, shape);
            let signature = (d.trace, d.shape);
            for _ in 0..11 {
                d.frame = d.boundary;
                d.on_beat();
            }
            assert!(d.launch.is_none());
            assert!(d.len > 0);
            d.keep();
            assert!(d.recall);
            d.frame = d.boundary;
            d.on_beat();
            assert!(d.held);
            assert_eq!(d.launch, Some(14));
            assert_eq!((d.trace, d.shape), signature);
            d.frame += (d.beat * 0.25) as usize;
            assert!(d.answer()[0] > 0.);
            for _ in 0..2 {
                d.frame = d.boundary;
                d.on_beat();
                assert_eq!(d.launch, Some(14));
            }
            d.keep();
            assert!(d.launch.is_none());
            for _ in 0..8 {
                d.frame = d.boundary;
                d.on_beat();
            }
            d.keep();
            assert!(!d.recall);
        }
    }
    #[test]
    fn silent_capture_cannot_recall_an_old_sample() {
        let mut d = Dub::new(48000, 125323);
        d.throw();
        d.keep();
        d.on_beat();
        assert!(d.empty && d.launch.is_none() && !d.recall);
    }
}

#[test]
fn band_changes_are_independent_and_reversible() {
    let mut d = Dub::new(48000, 125323);
    d.blend();
    d.frame = (d.beat * 9.) as usize;
    d.tick = 9;
    d.blend.advance(d.frame);
    let initial = d.blend.bands;
    assert_eq!(initial, [0., 0.35, 0.85]);
    d.steer(false);
    d.frame += 24000;
    d.blend.advance(d.frame);
    assert_eq!(d.blend.bands, [0., 0.25, 0.85]);
    d.steer(true);
    d.frame += 24000;
    d.blend.advance(d.frame);
    assert_eq!(d.blend.bands, initial);
    d.highs(false);
    d.frame += 24000;
    d.blend.advance(d.frame);
    assert_eq!(d.blend.bands, [0., 0.35, 0.75]);
    d.swap();
    let start = d.blend.moves[0].unwrap().start;
    d.blend.advance(start - 1);
    assert_eq!(d.blend.bands[0], 0.);
    d.blend.advance(start + 24000);
    assert_eq!(d.blend.bands, [1., 0.35, 0.75]);
    d.cancel_blend();
    d.blend.advance(start * 3);
    assert_eq!(d.blend.bands, [1., 0.35, 0.75]);
}

#[test]
fn tap_at_boundary_waits_for_the_new_beat() {
    let mut d = Dub::new(48000, 120000);
    d.frame = d.boundary;
    d.trigger(Gesture::Tape);
    d.bins.fill(0.5);
    d.on_beat();
    assert!(d.pending && d.launch.is_none());
    d.frame = d.boundary;
    d.bins.fill(0.25);
    d.written = 24000;
    d.on_beat();
    assert_eq!(d.launch, Some(2));
}
#[test]
fn kept_bars_read_the_same_samples() {
    let mut d = Dub::new(48000, 120000);
    d.len = 24000;
    d.kind = Gesture::Tape;
    for i in 0..d.len {
        d.saved[i] = [i as f32; 2];
    }
    for i in 0..96000 {
        d.launch = Some(4);
        d.frame = 96000 + i;
        let first = d.answer();
        d.launch = Some(400);
        d.frame = 9600000 + i;
        assert_eq!(first, d.answer(), "frame {i}");
    }
}
#[test]
fn retrigger_waits_for_fade_and_steering_respects_finish() {
    let mut d = Dub::new(48000, 120000);
    d.running = true;
    d.gate = 1.;
    d.fade = 0.7;
    d.clear();
    d.trigger(Gesture::Scatter);
    assert!(d.clearing && d.after_clear == Some((Gesture::Scatter, false)));
    assert_eq!(d.fade, 0.7);
    d.blend();
    d.blend();
    d.steer(false);
    assert!(d.blend.finish && d.blend.target_b);
    d.blend.advance(95999);
    assert_eq!(d.blend.bands, [0.; 3]);
}

#[cfg(test)]
mod performance_tests;
