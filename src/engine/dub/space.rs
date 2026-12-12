use super::*;
impl Delay {
    fn tap(&self, frames: f32) -> f32 {
        let i = frames as usize;
        let n = self.buf.len();
        let j = (self.n + n - i) % n;
        let a = if self.filled >= i { self.buf[j] } else { 0. };
        let b = if self.filled > i {
            self.buf[(j + n - 1) % n]
        } else {
            0.
        };
        a + (b - a) * frames.fract()
    }
    fn diffuse(&mut self, x: f32, g: f32) -> f32 {
        let y = self.read() - g * x;
        self.push(x + g * y);
        y
    }
}
pub(super) struct Space {
    id: usize,
    rate: f32,
    tap: f32,
    delay: [Delay; 2],
    pred: [Delay; 2],
    diff: [Delay; 6],
    tank: [Delay; 8],
    pole: [[f32; 4]; 2],
    top: [f32; 8],
    bass: [f32; 8],
    gain: [f32; 8],
    low_gain: [f32; 8],
    freq: [f32; 6],
    phase: [f32; 2],
    envelope: f32,
}
impl Space {
    pub fn new(id: usize, r: f32, bar: f32) -> Self {
        let tap = bar * [3., 2., 3.][id] / 16.;
        let scale = |x: f32| (r * x / 48000.).round() as usize;
        let lens = [1559., 1789., 1987., 2179., 2381., 2671., 2903., 3191.]
            .map(|v| scale(v * [0.86, 0.61, 1.35][id]));
        let decay = |rt: f32| lens.map(|l| 0.001f32.powf(l as f32 / (r * rt)) / 8f32.sqrt());
        Self {
            id,
            rate: r,
            tap,
            delay: std::array::from_fn(|_| Delay::new(tap.ceil() as usize + scale(150.))),
            pred: std::array::from_fn(|i| {
                Delay::new(scale([1152., 912., 2064.][id] + i as f32 * 47.))
            }),
            diff: [149., 241., 379., 179., 277., 431.].map(|x| Delay::new(scale(x))),
            tank: lens.map(Delay::new),
            pole: [[0.; 4]; 2],
            top: [0.; 8],
            bass: [0.; 8],
            gain: decay([2.35, 1.85, 4.35][id]),
            low_gain: decay([1., 0.9, 1.55][id]),
            freq: [
                230.,
                [3100., 5350., 3400.][id],
                260.,
                [4400., 7400., 5000.][id],
                [5000., 7800., 4700.][id],
                390.,
            ]
            .map(|f| 1. - (-std::f32::consts::TAU * f / r).exp()),
            phase: [0.; 2],
            envelope: 0.,
        }
    }
    pub fn set_beat(&mut self, beat: f32) {
        self.tap = beat * 0.75;
    }
    pub fn reset(&mut self) {
        for d in self
            .delay
            .iter_mut()
            .chain(&mut self.pred)
            .chain(&mut self.diff)
            .chain(&mut self.tank)
        {
            d.filled = 0;
        }
        self.pole = [[0.; 4]; 2];
        self.top = [0.; 8];
        self.bass = [0.; 8];
        self.phase = [0.; 2];
        self.envelope = 0.;
    }
    pub fn process(&mut self, send: Stereo, key: f32) -> Stereo {
        let id = self.id;
        let hz = self.freq;
        let time = if key > self.envelope { 0.006 } else { 0.155 };
        self.envelope += (key - self.envelope) / (self.rate * time);
        let duck = 1. / (1. + [1.45, 0.8, 2.4][id] * self.envelope);
        for (p, speed) in self.phase.iter_mut().zip([0.41, 3.8]) {
            *p += std::f32::consts::TAU * speed / self.rate;
            if *p > std::f32::consts::TAU {
                *p -= std::f32::consts::TAU;
            }
        }
        let wow = self.rate * (self.phase[0].sin() * 0.00052 + self.phase[1].sin() * 0.000036);
        let mut echo = [0.; 2];
        let mut src = [0.; 2];
        let mut z = [0.; 8];
        for (j, d) in self.tank.iter().enumerate() {
            let v = if id == 2 {
                d.tap(
                    d.buf.len() as f32
                        - self.rate * 0.0002 * (1. + (self.phase[0] + j as f32 * 1.7).sin()),
                )
            } else {
                d.read()
            };
            let damp = lp(&mut self.top[j], v, hz[4]);
            let low = lp(&mut self.bass[j], damp, hz[5]);
            z[j] = (damp - low) * self.gain[j] + low * self.low_gain[j];
        }
        for n in [1, 2, 4] {
            for j in (0..8).step_by(2 * n) {
                for k in j..j + n {
                    let (u, v) = (z[k], z[k + n]);
                    z[k] = u + v;
                    z[k + n] = u - v;
                }
            }
        }
        let mut output = [0.; 2];
        for c in 0..2 {
            let f = &mut self.pole[c];
            let d = &self.delay[c];
            let v = d.tap(
                self.tap
                    + if id == 0 {
                        wow * (1. - c as f32 * 0.27)
                    } else {
                        0.
                    },
            );
            let hp = v - lp(&mut f[0], v, hz[0]);
            echo[c] = lp(&mut f[1], hp, hz[1]);
            let fill = if id == 0 {
                0.29 * d.tap(self.tap * 2. / 3. + wow * 0.5)
            } else {
                0.
            };
            let input = send[c] + [0.48, 0.16, 0.45][id] * echo[c];
            let clean = input - lp(&mut f[2], input, hz[2]);
            let mut x = self.pred[c].read();
            self.pred[c].push(lp(&mut f[3], clean, hz[3]));
            for d in &mut self.diff[c * 3..c * 3 + 3] {
                x = d.diffuse(x, [0.52, 0.67, 0.6][id]);
            }
            src[c] = x;
            let room = 0.61 * (z[c] + z[c + 4] - z[c + 2] + z[c + 6]);
            output[c] =
                duck * ([0.77, 0.16, 0.36][id] * (echo[c] + fill) + [0.49, 0.96, 1.04][id] * room);
        }
        for j in 0..8 {
            self.tank[j].push(src[j % 2] * (if j & 2 == 0 { 0.48 } else { -0.48 }) + z[j]);
        }
        for c in 0..2 {
            let u = send[c] * if c == 0 { 1. } else { 0.42 } + echo[1 - c] * [0.62, 0.29, 0.44][id];
            self.delay[c].push(if id == 0 { (2.4 * u).tanh() / 2.4 } else { u });
        }
        output
    }
}
