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
    pub landing: usize,
    pub exit: usize,
    pub reason: u8,
    rhythm: f32,
    space: f32,
}

impl Dub {
    fn choose(&self, tr: &Transport, pace: Pace, dest: bool) -> Plan {
        let beat = self.beat.round() as usize;
        let last = self.end.saturating_sub(1).max(self.frame);
        let quick = pace == Pace::Quick;
        let exit = self.bar_ahead(if quick { 1 } else { 2 }).min(last);
        let mut plan = Plan {
            pace,
            landing: if quick {
                exit
            } else {
                self.frame + (exit - self.frame) / 2
            },
            exit,
            reason: 0,
            rhythm: 0.,
            space: 0.,
        };
        if quick {
            return plan;
        }
        let mut best = 0.32;
        // Leave room for the outgoing mids after the bass trade.
        let bars = if pace == Pace::Journey { 16..32 } else { 1..8 };
        for bar in bars {
            let at = self.bar_ahead(bar);
            if at + 8 * beat > self.end {
                break;
            }
            if at < self.frame + beat / 2 {
                continue;
            }
            let changes = tr.changes(at - self.frame, self.beat);
            let [bass, mid, high] = changes[dest as usize];
            let [old, body, top] = changes[!dest as usize];
            let rhythm = (high - top).clamp(-1., 1.);
            let space = (mid - body).clamp(-1., 1.);
            let signals = [bass, -old, space * 0.85, rhythm * 0.9];
            let mut reason = 0;
            for k in 1..4 {
                if signals[k] > signals[reason] {
                    reason = k;
                }
            }
            let score = signals[reason] + signals.iter().sum::<f32>() * 0.18;
            if score > best {
                best = score;
                plan = Plan {
                    pace,
                    landing: at,
                    exit: self.bar_ahead(bar + 1),
                    reason: reason as u8 + 1,
                    rhythm,
                    space,
                };
            }
        }
        plan
    }

    pub fn suggest(&mut self, tr: &Transport) {
        let dest = self.destination();
        self.suggestion = Some(self.choose(tr, Pace::Smart, dest));
    }
    fn destination(&self) -> bool {
        if self.blend.open {
            self.blend.target_b
        } else {
            self.blend.bands[1] < 0.5
        }
    }
    pub fn hold(&mut self) {
        let dest = self.destination();
        self.cancel_blend();
        self.blend.open = true;
        self.blend.target_b = dest;
    }
    pub fn commit(&mut self, tr: &Transport, mut pace: Pace) {
        if self.history.active() {
            if pace == Pace::Smart {
                self.history.release(true);
            }
            return;
        }
        self.history.disarm();
        if let Some(plan) = self.plan {
            if pace == Pace::Smart {
                pace = Pace::Quick;
            }
            if plan.pace == pace || (pace == Pace::Quick && plan.exit <= self.frame) {
                return;
            }
        }
        self.hold();
        let to = f32::from(self.blend.target_b);
        let plan = self.choose(tr, pace, self.blend.target_b);
        self.plan = Some(plan);
        self.start_finish();
        let now = self.frame;
        let span = plan.exit - now;
        if pace == Pace::Quick && self.gate > 0. && self.end - plan.exit > self.rate as usize / 100
        {
            self.history.guard_short_fade(span);
        }
        let lead = plan.landing - now;
        let beat = self.beat.round() as usize;
        // Let bright incoming percussion enter early. If the outgoing
        // body opens up, fill it sooner, otherwise carry it past landing.
        let high = (lead as f32 * (0.95 - 0.35 * plan.rhythm)) as usize;
        let delay = (lead as f32 * (0.32 - 0.22 * plan.space)) as usize;
        let width = if plan.reason == 0 {
            (span / 2).min(beat)
        } else {
            beat / 2
        };
        let start = lead.saturating_sub(width / 2);
        let b = &mut self.blend;
        b.schedule(2, now, high.min(span), to);
        b.schedule(1, now + delay, span - delay, to);
        b.schedule(0, now + start, width.min(span - start), to);
    }
    pub(super) fn start_finish(&mut self) {
        self.blend.finish = true;
        self.frozen = false;
        self.candidate_audible = false;
        self.candidate.len = 0;
        self.candidate.peaks.fill(0);
    }

    pub(super) fn timeline(&self) -> u64 {
        let mut bytes = [0; 8];
        if let Some(p) = self.plan.or(self.suggestion) {
            bytes[0] = self.plan.map_or(0, |p| p.pace as u8 + 1);
            bytes[1] = p.reason;
            bytes[2] = (p.landing.saturating_sub(self.frame) as f64 / self.beat).ceil() as u8;
            bytes[3] = (p.exit.saturating_sub(self.frame) as f64 / self.beat).ceil() as u8;
        }
        (bytes[4], bytes[5]) = self.history.feedback(self.frame, self.beat);
        u64::from_le_bytes(bytes)
    }
}
