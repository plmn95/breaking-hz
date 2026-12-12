use super::*;

pub(super) struct Plan {
    pub figure: Figure,
    start: usize,
    pub at: usize,
    tick: usize,
    length: usize,
    power: f32,
    roll_low: Stereo,
    roll_power: f32,
    low: Stereo,
    top: Stereo,
}

impl Figure {
    pub(crate) fn code(self) -> u64 {
        match self {
            Self::Exchange(slot) => 1 + u64::from(slot),
            Self::Theft(slot) => 9 + u64::from(slot),
        }
    }

    pub(crate) fn decode(code: u64) -> Option<Self> {
        match code {
            1..=8 => Some(Self::Exchange(code as u8 - 1)),
            9..=16 => Some(Self::Theft(code as u8 - 9)),
            _ => None,
        }
    }

    pub(crate) fn name(self) -> &'static str {
        match self {
            Self::Exchange(_) => "Dub Exchange",
            Self::Theft(_) => "Rhythm Theft",
        }
    }

    pub(crate) fn offset(self) -> f64 {
        let (Self::Exchange(slot) | Self::Theft(slot)) = self;
        f64::from(slot) / 2.
    }

    pub(crate) fn slice(self, phase: f64) -> (f64, f32) {
        let t = phase - self.offset();
        let (p, gain) = match self {
            Self::Exchange(_) => (t * 4., 0.94),
            Self::Theft(_) => {
                if t < 0.25 {
                    (t * 8., 1.65)
                } else {
                    ((t - 0.3125) * 8., 1.12)
                }
            }
        };
        let env = ramp(0., 0.035, p) * (1. - ramp(0.65, 1., p));
        (p.clamp(0., 1.), gain * env)
    }
}

impl Dub {
    pub(super) fn plan_answer(
        &mut self,
        windows: &[crate::analysis::Window<'_>; 2],
        landing: usize,
    ) {
        let dest = usize::from(self.blend.target_b);
        let Some(figure) = windows[dest].gap() else {
            return;
        };
        let Some(offset) = windows[1 - dest].accent(figure) else {
            return;
        };
        let length = match figure {
            Figure::Exchange(_) => self.beat / 4.,
            Figure::Theft(_) => self.beat / 8.,
        };
        self.plan = Some(Plan {
            figure,
            start: (landing as f64 + offset * self.beat).round() as usize,
            at: landing + (figure.offset() * self.beat).round() as usize,
            tick: (landing as f64 / self.beat).round() as usize,
            length: (length.round() as usize).max(1),
            power: 0.,
            roll_low: [0.; 2],
            roll_power: 0.,
            low: [0.; 2],
            top: [0.; 2],
        });
        self.auto_finish = true;
        self.captured.fill(0);
        self.ghost_missing = false;
    }

    // The sampler is idle while armed. Write the selected accent directly
    // into its reserved buffer, one post-mix frame at a time.
    pub(super) fn sample_answer(&mut self, outgoing: Stereo) {
        let Some(plan) = &mut self.plan else { return };
        let Some(n) = self.frame.checked_sub(plan.start) else {
            return;
        };
        if n < plan.length {
            let col = n * 512 / plan.length;
            for (c, x) in outgoing.into_iter().enumerate() {
                let v = match plan.figure {
                    Figure::Exchange(_) => {
                        let high = x - lp(&mut plan.low[c], x, self.alpha[1]);
                        (1.5 * lp(&mut plan.top[c], high, self.crossover)).tanh()
                    }
                    Figure::Theft(_) => x - lp(&mut plan.low[c], x, self.theft_cutoff),
                };
                self.saved[n][c] = v;
                plan.power += v * v;
                self.captured[col] = self.captured[col].max((v.abs() * 500.) as u8);
            }
            if n + 1 == plan.length && plan.power < plan.length as f32 * 0.00001 {
                self.discard_auto();
            }
        }
    }

    // Commands run before the first frame of a buffer. A catch exactly
    // on the selected slot must see the same launch as rendering does.
    pub(super) fn launch_if_due(&mut self) {
        if let Some(plan) = self.plan.take_if(|p| p.at == self.frame) {
            self.figure = Some(plan.figure);
            self.len = plan.length;
            self.launch = Some(plan.tick);
            self.empty = false;
            self.revision = self.revision.wrapping_add(1);
        }
    }

    pub(super) fn discard_auto(&mut self) {
        self.auto_finish = false;
        self.plan = None;
        if self.figure.take().is_some() {
            self.launch = None;
            self.held = false;
            self.recall = false;
            self.len = 0;
        }
    }
}

#[derive(Default, Copy, Clone)]
pub(super) struct Sweep {
    pub depth: f32,
    low: Stereo,
}

impl Sweep {
    // Negative closes the top, positive lifts the bass cutoff.
    pub(super) fn apply(&mut self, input: Stereo, target: f32, rate: f32, step: f32) -> Stereo {
        slide(&mut self.depth, target, step);
        if self.depth == 0. {
            self.low = input;
            return input;
        }
        let mix = self.depth.abs();
        let hz = if self.depth < 0. {
            480. + 9500. * (1. - mix).powi(3)
        } else {
            35. + 760. * mix * mix
        };
        let w = std::f32::consts::TAU * hz;
        let alpha = w / (rate + w);
        std::array::from_fn(|i| {
            let low = lp(&mut self.low[i], input[i], alpha);
            let cut = if self.depth < 0. { input[i] - low } else { low };
            input[i] - mix * cut
        })
    }
}

impl Plan {
    pub(super) fn sweep(&self, frame: usize, beat: f64) -> f32 {
        let left = self.tick as f64 - frame as f64 / beat;
        let depth = ramp(0., 0.5, left) * (1. - ramp(0.5, 2.5, left));
        match self.figure {
            Figure::Exchange(_) => -0.88 * depth,
            Figure::Theft(_) => 0.78 * depth,
        }
    }
}

// Reuse the Drop buffer. The two finishes are mutually exclusive.
// The roll is a pickup only. Catch owns the separate, later answer.
impl Plan {
    pub(super) fn stage(&self, frame: usize, beat: f64) -> u64 {
        if !matches!(self.figure, Figure::Theft(_)) {
            return 0;
        }
        let left = self.tick as f64 - frame as f64 / beat;
        if left > 3. || (left <= 2. && self.roll_power < beat as f32 * 0.00001) {
            0
        } else if left > 2. {
            1
        } else if left > 0.25 {
            2
        } else {
            3
        }
    }

    fn roll(
        &mut self,
        frame: usize,
        beat: f64,
        outgoing: Stereo,
        buffer: &mut [Stereo],
        alpha: f32,
    ) -> (Stereo, f32) {
        let start = ((self.tick - 3) as f64 * beat).round() as usize;
        let Some(n) = frame.checked_sub(start) else {
            return ([0.; 2], 0.);
        };
        let t = n as f64 / beat;
        if t < 0.5 {
            buffer[n] = std::array::from_fn(|c| {
                outgoing[c] - lp(&mut self.roll_low[c], outgoing[c], alpha)
            });
            self.roll_power += buffer[n].iter().map(|x| x * x).sum::<f32>();
        }
        if !(1.0..3.0).contains(&t) || self.roll_power < beat as f32 * 0.00001 {
            return ([0.; 2], 0.);
        }
        // Two eighths, two sixteenths, two thirty-seconds, then air.
        let span = if t < 2. {
            0.5
        } else if t < 2.5 {
            0.25
        } else {
            0.125
        };
        let pos = t % span;
        let env = ramp(0., 0.009, pos) * (1. - ramp(span * 0.68, span, pos));
        let duck = ramp(1., 1.08, t) * (1. - ramp(2.94, 3., t));
        let index = (pos * beat) as usize;
        let gain = if t < 2.75 {
            env * (0.78 + 0.38 * ramp(1., 2.5, t))
        } else {
            0.
        };
        (buffer[index].map(|x| x * gain), duck * 0.76)
    }
}

impl Dub {
    pub(super) fn roll(&mut self, outgoing: Stereo, step: f32) -> Stereo {
        let source = usize::from(!self.blend.target_b);
        let (hit, duck) = match &mut self.plan {
            Some(p) if matches!(p.figure, Figure::Theft(_)) && self.impact.is_none() => p.roll(
                self.frame,
                self.beat,
                outgoing,
                &mut self.repeat,
                self.alpha[1],
            ),
            _ => ([0.; 2], 0.),
        };
        let (hit, duck) = if self.trims[2 * source] == 0 {
            ([0.; 2], 0.)
        } else {
            (hit, duck)
        };
        slide(&mut self.roll_duck, duck, step);
        for (x, y) in self.roll_hit.iter_mut().zip(hit) {
            slide(x, y, if duck > 0. { 2. } else { step });
        }
        std::array::from_fn(|c| self.roll_hit[c] - self.roll_duck * outgoing[c])
    }
}
