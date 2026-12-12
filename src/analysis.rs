//! Built on the selected (possibly drift-corrected) PCM in the loader.
//! Prefix sums give constant-cost power queries even at the slowest tempo.
use crate::local::Stereo;

pub(crate) struct Analyzed {
    pub samples: Vec<Stereo>,
    pub profile: Profile,
}
impl Analyzed {
    pub fn new(samples: Vec<Stereo>, rate: u32) -> Self {
        let profile = Profile::new(&samples, rate);
        Self { samples, profile }
    }
}

#[derive(Default)]
pub(crate) struct Profile {
    pub level: f32,
    stride: usize,
    energy: Vec<[f64; 2]>,
}

impl Profile {
    fn new(samples: &[Stereo], rate: u32) -> Self {
        let stride = (rate as usize / 200).max(1);
        let mut energy = Vec::with_capacity(samples.len() / stride + 1);
        let mut sum = [0.; 2];
        energy.push(sum);
        let mut low = [0.; 2];
        let alpha = 1. - (-std::f32::consts::TAU * 150. / rate as f32).exp();
        for block in samples.chunks_exact(stride) {
            for frame in block {
                for (y, &x) in low.iter_mut().zip(frame) {
                    *y += alpha * (x - *y);
                    sum[0] += f64::from(x * x);
                    sum[1] += f64::from(*y * *y);
                }
            }
            energy.push(sum);
        }
        // Upper tercile of active 200 ms windows ignores silence and rare peaks.
        let mut active = Vec::new();
        for i in (40..energy.len()).step_by(40) {
            let power = (energy[i][0] - energy[i - 40][0]) / (80 * stride) as f64;
            if power > 0.0001 {
                active.push(power);
            }
        }
        active.sort_unstable_by(f64::total_cmp);
        let level = active
            .get(active.len() * 2 / 3)
            .copied()
            .unwrap_or_default()
            .sqrt() as f32;
        Self {
            level,
            stride,
            energy,
        }
    }

    pub fn drop_at(&self, frame: f64, beat: f64) -> bool {
        if self.stride == 0 || frame < 2. * beat {
            return false;
        }
        let index = |offset: f64| ((frame + offset * beat) / self.stride as f64).round() as usize;
        if index(2.) >= self.energy.len() {
            return false;
        }
        let power = |a, b| {
            let (i, j) = (index(a), index(b));
            [0, 1].map(|k| {
                (self.energy[j][k] - self.energy[i][k]) / (2 * self.stride * (j - i).max(1)) as f64
            })
        };
        let [full, low] = power(-2., 0.);
        let onset = power(0., 0.125)[0];
        onset > (power(-0.25, 0.)[0] * 2.5).max(0.001)
            && onset > full * 2.
            // A single long kick can spill across the seam. Require energy
            // well inside beat two, beyond that initial tail.
            && power(1.25, 2.)[0] > (full * 1.5).max(0.001)
            && [power(0., 1.), power(1., 2.)]
                .iter()
                .all(|&[p, l]| p > (full * 1.8).max(0.001) && l > (low * 2.).max(0.0004))
    }
}

#[test]
fn single_hit_spilling_into_second_beat_is_not_a_drop() {
    let beat = 2400;
    for length in [2560, 4800] {
        let mut audio = vec![[0.; 2]; beat * 6];
        for (i, s) in audio[beat * 2..][..length].iter_mut().enumerate() {
            *s = [0.6 * (i as f32 * 0.047).sin(); 2];
        }
        assert_eq!(
            Profile::new(&audio, 8000).drop_at(4800., 2400.),
            length == 4800
        );
    }
}
