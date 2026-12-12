use super::*;

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Pace {
    Smart,
    Quick,
    Journey,
}

#[derive(Clone, Copy)]
pub(super) struct Plan {
    pub pace: Pace,
    start: usize,
    pub landing: usize,
    pub exit: usize,
    pub reason: u8,
    rhythm: f32,
    space: f32,
    replies: Option<Replies>,
}

#[derive(Clone, Copy)]
struct Replies {
    first_bar: usize,
    return_to: f32,
    release: usize,
}

impl Dub {
    fn choose(&self, tr: &Transport, pace: Pace, dest: bool) -> Plan {
        let beat = self.beat.round() as usize;
        let last = self.end.saturating_sub(1).max(self.frame);
        let next = self.bar_ahead(1);
        let first = if next < self.frame + beat / 2 { 2 } else { 1 };
        let exit = match pace {
            Pace::Quick => next,
            Pace::Smart => self.bar_ahead(first + 1),
            Pace::Journey => self.bar_ahead(16),
        }
        .min(last);
        let landing = if pace == Pace::Journey {
            (first..=12)
                .rev()
                .map(|bar| self.bar_ahead(bar))
                .find(|at| at + 4 * beat <= exit)
                .unwrap_or_else(|| self.bar_ahead(first))
        } else {
            self.bar_ahead(first)
        };
        let mut plan = Plan {
            pace,
            start: self.frame,
            landing: if pace == Pace::Quick {
                exit
            } else if landing < exit {
                landing
            } else {
                self.frame + (exit - self.frame) / 2
            },
            exit,
            reason: 0,
            rhythm: 0.,
            space: 0.,
            replies: None,
        };
        if pace == Pace::Quick {
            return plan;
        }
        let mut best = (false, 0.32);
        let limit = if pace == Pace::Journey { 32 } else { 8 };
        for bar in first..limit {
            let at = self.bar_ahead(bar);
            if at + 8 * beat > self.end {
                break;
            }
            let changes = tr.changes(at - self.frame, self.beat);
            let [bass, mid, high] = changes[dest as usize];
            let [old, body, top] = changes[!dest as usize];
            let rhythm = (high - top).clamp(-1., 1.);
            let space = (mid - body).clamp(-1., 1.);
            let signals = [bass, -old, space * 0.85, rhythm * 0.9];
            let bass_change = bass.max(-old) > 0.4 && bass.min(-old) > -0.4;
            let mut reason = 0;
            let count = if bass_change { 2 } else { signals.len() };
            for k in 1..count {
                if signals[k] > signals[reason] {
                    reason = k;
                }
            }
            let score = signals[reason] + signals.iter().sum::<f32>() * 0.18;
            if score > 0.32 && (bass_change, score) > best {
                best = (bass_change, score);
                plan = Plan {
                    landing: at,
                    exit: if pace == Pace::Journey {
                        exit.max(self.bar_ahead(bar + 1))
                    } else {
                        self.bar_ahead(bar + 1)
                    },
                    reason: reason as u8 + 1,
                    rhythm,
                    space,
                    ..plan
                };
            }
        }
        plan
    }

    pub fn suggest(&mut self, tr: &Transport) {
        let dest = self.destination();
        self.suggestion = Some(self.choose(tr, Pace::Smart, dest));
    }
    pub(super) fn destination(&self) -> bool {
        if self.blend.open {
            self.blend.target_b
        } else {
            self.blend.bands[1] < 0.5
        }
    }
    pub fn hold(&mut self) {
        let dest = self.destination();
        self.last_enter = None;
        self.history.disarm();
        self.cancel_blend();
        self.blend.open = true;
        self.blend.target_b = dest;
    }
    fn repeated_enter(&self) -> bool {
        self.last_enter
            .is_some_and(|last| self.frame - last <= self.beat.round() as usize)
    }
    pub fn commit(&mut self, tr: &Transport, pace: Pace) {
        if self.history.active() {
            if pace == Pace::Smart {
                self.history.release(true);
            }
            return;
        }
        if pace == Pace::Smart
            && (self.plan.is_some() || (self.repeated_enter() && !self.blend.open))
        {
            self.last_enter = Some(self.frame);
            return;
        }
        if self
            .plan
            .is_some_and(|p| p.pace == pace || p.exit <= self.frame)
        {
            return;
        }
        self.hold();
        let to = f32::from(self.blend.target_b);
        let mut plan = self.choose(tr, pace, self.blend.target_b);
        self.start_finish();
        let now = self.frame;
        let span = plan.exit - now;
        if pace == Pace::Quick && self.gate > 0. {
            self.history.guard_short_fade(span);
        }
        let lead = plan.landing - now;
        let beat = self.beat.round() as usize;
        let width = if plan.reason == 0 {
            (span / 2).min(beat)
        } else {
            beat / 2
        };
        let start = lead.saturating_sub(width / 2);
        let b = &mut self.blend;
        if pace == Pace::Journey && span >= 16 * beat {
            let release = plan.landing.max(plan.exit - (span / 3).min(16 * beat));
            let split = |from: f32, share: f32| from + (to - from) * share;
            let high = split(b.bands[2], 0.78 + 0.12 * plan.rhythm);
            let mid = split(b.bands[1], 0.26 + 0.12 * plan.space);
            let finish = Some((release, plan.exit));
            b.schedule(2, now, 4 * beat, high).finish = finish;
            b.schedule(1, now, 8 * beat, mid).finish = finish;
            let bar = 4. * self.beat;
            let swap = ((plan.landing as f64 + self.live.phase_shift) / bar).round() as usize;
            let edge = |n: usize| (n as f64 * bar - self.live.phase_shift).round() as usize;
            plan.replies = [swap + 1, swap.saturating_sub(4)]
                .into_iter()
                .find(|&n| edge(n) >= now + 8 * beat && edge(n + 3) + beat < release)
                .map(|first_bar| Replies {
                    first_bar,
                    return_to: mid,
                    release,
                });
        } else {
            let high_duration = (lead as f32 * (0.95 - 0.35 * plan.rhythm)) as usize;
            let mid_delay = (lead as f32 * (0.32 - 0.22 * plan.space)) as usize;
            b.schedule(2, now, high_duration.min(span), to);
            b.schedule(1, now + mid_delay, span - mid_delay, to);
        }
        b.schedule(0, now + start, width.min(span - start), to);
        self.plan = Some(plan);
    }

    pub(super) fn trade_mids(&mut self) {
        let Some(plan) = self.plan else { return };
        let Some(phrase) = plan.replies else { return };
        let bar = self.tick / 4;
        if !(phrase.first_bar..phrase.first_bar + 4).contains(&bar) {
            return;
        }
        let target = if (bar - phrase.first_bar).is_multiple_of(2) {
            let dest = f32::from(self.blend.target_b);
            phrase.return_to + 0.9 * (dest - phrase.return_to)
        } else {
            phrase.return_to
        };
        let fade = (self.beat * 0.25).round() as usize;
        self.blend.schedule(1, self.frame, fade, target).finish = Some((phrase.release, plan.exit));
    }

    pub(super) fn start_finish(&mut self) {
        self.blend.finish = true;
        self.frozen = false;
        self.candidate_audible = false;
        self.candidate.len = 0;
        self.candidate.peaks.fill(0);
    }

    pub(super) fn echo_throw(&self) -> f32 {
        let Some(p) = self.plan else { return 0. };
        if !self.echo_available() || p.pace == Pace::Quick || self.tick % 4 != 3 {
            return 0.;
        }
        let beat = self.beat;
        let edge = self.boundary;
        if ((edge - p.start) as f64) < beat - 1. || edge > p.exit {
            return 0.;
        }
        let bar = (self.tick + 1) / 4;
        let level = match p.pace {
            Pace::Smart if edge == p.landing => 0.9,
            Pace::Smart if self.bar_ahead(3) == p.landing => 0.55,
            Pace::Journey if edge == p.landing => 1.,
            Pace::Journey if p.replies.is_some_and(|r| bar == r.first_bar) => 0.68,
            Pace::Journey if p.replies.is_some_and(|r| bar == r.first_bar + 2) => 0.95,
            _ => return 0.,
        };
        let phase = 1. - (edge - self.frame) as f64 / beat;
        level * ramp(0., 0.06, phase) * (1. - ramp(0.52, 0.93, phase))
    }

    pub(super) fn timeline(&self) -> u64 {
        let mut bytes = [0; 8];
        if let Some(p) = self.plan.or(self.suggestion) {
            bytes[0] = self.plan.map_or(0, |p| p.pace as u8 + 1);
            bytes[1] = p.reason;
            bytes[2] = beats_left(p.landing.saturating_sub(self.frame), self.beat);
            bytes[3] = beats_left(p.exit.saturating_sub(self.frame), self.beat);
        }
        if self.blend.finish && self.plan.is_none() {
            let exit = self
                .blend
                .moves
                .iter()
                .flatten()
                .map(|m| m.start + m.duration)
                .max()
                .unwrap_or(self.frame);
            bytes[3] = beats_left(exit.saturating_sub(self.frame), self.beat);
        }
        (bytes[4], bytes[5]) = self.history.feedback(self.frame, self.beat);
        bytes[6] = if !self.auto_echo {
            0
        } else if self.throw_level > 0. || self.trade_send.is_some() {
            2
        } else {
            1
        };
        if let Some(r) = self.plan.and_then(|p| p.replies)
            && let Some(step @ 0..=3) = (self.tick / 4).checked_sub(r.first_bar)
        {
            bytes[7] = step as u8 + 1;
        }
        bytes[7] |= u8::from(self.repeated_enter()) << 7;
        u64::from_le_bytes(bytes)
    }
}
