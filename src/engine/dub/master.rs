use super::{Stereo, lp};

pub(super) struct Master {
    pub enabled: bool,
    balance: [f32; 2],
    pub gains: [f32; 2],
    pub meters: [f32; 7],
    reference: f32,
    mixed: f32,
    gain: f32,
    attack: f32,
    release: f32,
}

impl Master {
    fn balance(levels: [f32; 2]) -> [f32; 2] {
        let mut balance = [1.; 2];
        let hot = usize::from(levels[1] > levels[0]);
        if levels[1 - hot] > 0. {
            // Half the measured dB difference, capped at 4 dB.
            balance[hot] = (levels[1 - hot] / levels[hot]).sqrt().max(0.631);
        }
        balance
    }

    pub(super) fn rebalance(&mut self, levels: [f32; 2]) {
        self.balance = Self::balance(levels);
    }

    pub fn new(rate: f32, levels: [f32; 2]) -> Self {
        let balance = Self::balance(levels);
        Self {
            enabled: true,
            balance,
            gains: balance,
            meters: [0.; 7],
            reference: 0.,
            mixed: 0.,
            gain: 1.,
            attack: 1. - (-1. / (rate * 0.06)).exp(),
            release: 1. - (-1. / (rate * 0.45)).exp(),
        }
    }

    pub(super) fn reset_levels(&mut self) {
        self.reference = 0.;
        self.mixed = 0.;
        self.gain = 1.;
        self.balance = [1.; 2];
        self.gains = self.balance;
        self.meters.fill(0.);
    }

    pub fn toggle(&mut self, silent: bool) {
        self.enabled = !self.enabled;
        if silent {
            self.gains = if self.enabled { self.balance } else { [1.; 2] };
            self.gain = 1.;
        }
    }

    pub fn update(&mut self, decay: f32) {
        for v in &mut self.meters {
            *v *= decay;
        }
        for i in 0..2 {
            lp(
                &mut self.gains[i],
                if self.enabled { self.balance[i] } else { 1. },
                self.attack,
            );
        }
    }

    pub fn clear_solo(&mut self, step: f32) {
        self.reference = 0.;
        self.mixed = 0.;
        super::slide(&mut self.gain, 1., step * 0.25);
    }

    // Stop measuring the blend, but release any existing reduction at
    // the same rate as the wet path before returning to exact dry samples.
    pub fn dry(&mut self, mix: Stereo) -> Stereo {
        self.reference = 0.;
        self.mixed = 0.;
        if self.gain < 1. {
            let speed = if self.enabled {
                self.release
            } else {
                self.attack
            };
            lp(&mut self.gain, 1., speed);
            if 1. - self.gain < 0.0005 {
                self.gain = 1.;
            }
        }
        let output = mix.map(|x| x * self.gain);
        self.meters[6] = self.meters[6].max(output[0].abs()).max(output[1].abs());
        output
    }

    pub fn process(&mut self, mut mix: Stereo, dry_power: f32) -> Stereo {
        // Compare summed audio (including returns) to the incoherent dry sum.
        // On solo these powers agree. Ignore low-level tails and background noise.
        let power = mix[0] * mix[0] + mix[1] * mix[1];
        lp(&mut self.reference, dry_power, self.attack);
        lp(&mut self.mixed, power, self.attack);
        let target = if self.enabled && self.mixed > 0.001 {
            ((self.reference.max(0.001) * 1.06 / self.mixed).sqrt()).clamp(0.79433, 1.)
        } else {
            1.
        };
        let speed = if target < self.gain || !self.enabled {
            self.attack
        } else {
            self.release
        };
        lp(&mut self.gain, target, speed);
        for sample in &mut mix {
            let x = *sample * self.gain * 0.55;
            *sample = if x.abs() <= 0.8 {
                x
            } else {
                x.signum() * (0.8 + 0.19 * ((x.abs() - 0.8) / 0.19).tanh())
            };
            self.meters[6] = self.meters[6].max(sample.abs());
        }
        mix
    }

    pub fn snapshot(&self) -> u64 {
        let mut bytes = [0; 8];
        bytes[..7].copy_from_slice(&self.meters.map(|x| (255. * x.sqrt()) as u8));
        bytes[7] = (-200. * self.gain.log10()).round() as u8;
        u64::from_le_bytes(bytes)
    }
}
