use super::*;

#[derive(Clone, Copy, Default)]
pub(in crate::engine) struct ReplayMeters {
    pub master: u64,
    pub levels: [u8; 2],
    pub bands: [u8; 3],
}

pub(in crate::engine) struct History {
    audio: Vec<Stereo>,
    positions: Vec<[u64; 2]>,
    meters: Vec<ReplayMeters>,
    valid_from: usize,
    seam: Option<(usize, usize)>,
    remaining: usize,
    release: bool,
    finish: bool,
    bridge: Option<(Stereo, usize)>,
    bridge_on_release: bool,
    fade: usize,
    pub(super) last: Stereo,
}
impl History {
    pub fn new(size: usize, rate: u32) -> Self {
        Self {
            audio: vec![[0.; 2]; size],
            positions: vec![[0; 2]; size],
            meters: vec![ReplayMeters::default(); size.div_ceil(128)],
            valid_from: 0,
            seam: None,
            remaining: 0,
            release: false,
            finish: false,
            bridge: None,
            bridge_on_release: false,
            last: [0.; 2],
            fade: (rate as usize / 250).max(1),
        }
    }
    pub(super) fn guard_short_fade(&mut self, frames: usize) {
        if frames < self.fade {
            self.bridge = Some((self.last, 0));
        }
    }
    pub fn clear(&mut self, frame: usize, sounding: bool) {
        self.bridge = (self.active() && sounding).then_some((self.last, 0));
        if !sounding {
            self.last = [0.; 2];
        }
        self.valid_from = frame;
        self.remaining = 0;
        self.disarm();
    }
    pub fn disarm(&mut self) {
        self.seam = None;
        self.release = false;
        self.finish = false;
    }
    pub fn active(&self) -> bool {
        self.remaining > 0
    }
    pub(super) fn store_positions(&mut self, frame: usize, positions: [TrackPosition; 2]) {
        self.positions[frame % self.audio.len()] = positions.map(TrackPosition::encode);
    }
    pub(in crate::engine) fn replay_positions(
        &self,
        frame: usize,
        running: bool,
    ) -> [TrackPosition; 2] {
        self.positions[(frame - self.remaining) % self.audio.len()].map(|word| {
            let mut pos = TrackPosition::decode(word);
            pos.playing &= running;
            pos.armed = false;
            pos
        })
    }
    #[cfg(test)]
    pub fn behind(&self) -> usize {
        self.remaining
    }
    pub fn release(&mut self, finish: bool) {
        self.release = true;
        self.finish |= finish;
    }
    pub fn feedback(&self, frame: usize, beat: f64) -> (u8, u8) {
        let Some((at, _)) = self.seam else {
            return (0, 0);
        };
        let (mode, left) = if !self.active() {
            (1, at - frame)
        } else {
            (
                if self.finish {
                    4
                } else if self.release {
                    3
                } else {
                    2
                },
                self.remaining,
            )
        };
        (mode, beats_left(left, beat))
    }
    fn smooth(&mut self, mut sample: Stereo) -> Stereo {
        if let Some((from, n)) = self.bridge {
            let t = ramp(0., self.fade as f64, n as f64);
            for c in 0..2 {
                sample[c] = from[c] * (1. - t) + sample[c] * t;
            }
            self.bridge = (n + 1 < self.fade).then_some((from, n + 1));
        }
        self.last = sample;
        sample
    }
    pub(super) fn record(
        &mut self,
        frame: usize,
        sample: Stereo,
        gate: f32,
        master: &master::Master,
        status: &[ChannelStatus; 2],
        blend: &Blend,
    ) -> Stereo {
        let sample = self.smooth(sample).map(|x| x * gate);
        let i = frame % self.audio.len();
        self.audio[i] = sample;
        if i.is_multiple_of(128) || frame == self.valid_from {
            self.meters[i / 128] = ReplayMeters {
                master: master.snapshot(),
                levels: status.map(|ch| ch.level),
                bands: blend.percentages(),
            };
        }
        if let Some((at, len)) = self.seam
            && frame + 1 == at
        {
            // A pause can leave the last recorded sample partway through
            // a fade. Bridge back to full-level live audio only in that case.
            self.bridge_on_release = gate < 1.;
            self.remaining = len;
        }
        sample
    }
    pub fn meters(&self, frame: usize) -> ReplayMeters {
        self.meters[((frame - self.remaining) % self.audio.len()) / 128]
    }
}
impl Dub {
    pub(super) fn follow_armed_bar(&mut self) {
        if let Some((at, len)) = self.history.seam {
            let beat = ((at as f64 + self.live.phase_shift) / self.beat).round() as usize;
            let adjusted = self.beat_frame(beat).max(self.frame + 1);
            let start = adjusted.saturating_sub(len).max(self.history.valid_from);
            self.history.seam = Some((adjusted, adjusted - start));
        }
    }

    pub fn loop_mix(&mut self) {
        if self.history.active() {
            self.history.release(false);
            return;
        }
        if self.history.seam.is_some() {
            self.history.disarm();
            return;
        }
        let bar = self.tick / 4
            + usize::from(self.frame >= self.boundary && (self.tick + 1).is_multiple_of(4));
        for next in bar + 1..=bar + 3 {
            if next < 2 {
                continue;
            }
            let edge = |n: usize| self.beat_frame(n * 4);
            let (start, end) = (edge(next - 2), edge(next));
            if start >= self.history.valid_from && end < self.end {
                // Arming stops automation. Finish any tap that arrived just
                // before T, including taps in the very same audio buffer.
                let trades = self.blend.moves.map(|m| m.filter(|m| m.trade));
                self.hold();
                self.blend.moves = trades;
                if let Some(mid) = trades[1] {
                    self.blend.bias = mid.to;
                }
                if let Some(high) = trades[2] {
                    self.blend.high = high.to;
                }
                self.history.seam = Some((end, end - start));
                break;
            }
        }
    }
    pub(super) fn replay(&mut self, tr: &Transport) -> Stereo {
        let h = &mut self.history;
        let (at, len) = h.seam.unwrap();
        if h.remaining == len {
            // The live gate is applied below. The recorded sample at the
            // seam already includes it, so start from the pre-gate output.
            h.bridge = Some((h.last, 0));
        }
        let sample = h.smooth(h.audio[(at - h.remaining) % h.audio.len()]);
        h.remaining -= 1;
        if h.remaining == 0 {
            if h.release {
                if h.bridge_on_release {
                    h.bridge = Some((h.last, 0));
                }
                let finish = h.finish;
                h.disarm();
                if finish {
                    self.commit(tr, Pace::Smart);
                }
            } else {
                h.remaining = len;
            }
        }
        sample.map(|x| x * self.gate)
    }
}
impl History {
    pub(in crate::engine) fn armed(&self) -> bool {
        self.seam.is_some()
    }
}
