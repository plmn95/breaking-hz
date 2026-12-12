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
    energy: Vec<[f64; 3]>,
}

pub(crate) struct Window<'a> {
    pub profile: &'a Profile,
    pub landing: f64,
    pub grid_start: usize,
    pub beat: f64,
}

#[derive(Clone, Copy, PartialEq, Debug)]
pub(crate) enum Figure {
    Exchange(u8),
    Theft(u8),
}

impl Window<'_> {
    // All offsets are in matched beats. Reject clipped windows.
    fn power(&self, start: f64, end: f64) -> Option<[f64; 3]> {
        let p = self.profile;
        let index = |t: f64| ((self.landing + t * self.beat) / p.stride as f64).round() as usize;
        if p.stride == 0 || self.landing + start * self.beat < 0. {
            return None;
        }
        let (a, b) = (index(start), index(end));
        if b <= a || b >= p.energy.len() {
            return None;
        }
        Some(std::array::from_fn(|i| {
            (p.energy[b][i] - p.energy[a][i]) / (2 * p.stride * (b - a)) as f64
        }))
    }

    pub fn gap(&self) -> Option<Figure> {
        let baseline = self.power(-4., 0.)?[0];
        if baseline < 0.0004 || self.power(0., 4.)?[0] < 0.0001 {
            return None;
        }
        // Answer only the strongest contrast. A full-band rest takes
        // precedence over a treble dip, including at the bar entrance.
        // Use the last bar of each eight-bar grid cycle as a fill opportunity.
        // This is a timing convention, not a claim about the track's structure.
        let bar = ((self.landing - self.grid_start as f64) / (4. * self.beat)).round() as u64;
        let fill = bar % 8 == 7;
        let mut best = None;
        let mut score = 0.;
        for slot in 0..8 {
            let t = f64::from(slot) * 0.5;
            let [full, _, high] = self.power(t, t + 0.5)?;
            let neighbors = self.power(t - 0.5, t)?[2].min(self.power(t + 0.5, t + 1.)?[2]);
            let (candidate, weight) = if full * 4. < baseline {
                (Figure::Exchange(slot), 2. - full / baseline)
            } else if full > 0.0002 && neighbors > 0.00008 && high * 4. < neighbors {
                (Figure::Theft(slot), 1. - high / neighbors)
            } else {
                continue;
            };
            // Leave a recurring rest alone unless this opening has deepened
            // by another 3 dB. Compare the same slot one bar earlier.
            let prior = t - 4.;
            let [old, _, treble] = self.power(prior, prior + 0.5)?;
            let repeated = match candidate {
                Figure::Exchange(_) => old <= 2. * full && old * 2. < baseline,
                Figure::Theft(_) => {
                    let adjacent = self.power(prior - 0.5, prior)?[2]
                        .min(self.power(prior + 0.5, prior + 1.)?[2]);
                    treble <= 2. * high && treble * 2. < adjacent
                }
            };
            if repeated && !fill {
                continue;
            }
            if weight > score {
                score = weight;
                best = Some(candidate);
            }
        }
        best
    }

    // Favor attacks over sustained notes in the outgoing bar.
    pub fn accent(&self, figure: Figure) -> Option<f64> {
        let mut best = None;
        let mut score = 0.;
        for i in 0..=30 {
            let t = -4. + f64::from(i) / 8.;
            let strength = |[full, low, high]: [f64; 3]| match figure {
                Figure::Exchange(_) => (full - low).max(0.) + high,
                Figure::Theft(_) => high,
            };
            let now = strength(self.power(t, t + 0.125)?);
            let before = strength(self.power(t - 0.125, t)?);
            let weight = now + 2. * (now - before).max(0.);
            if now > 0.00008 && now > 2. * before && weight > score {
                score = weight;
                best = Some(t);
            }
        }
        best
    }
}

impl Profile {
    fn new(samples: &[Stereo], rate: u32) -> Self {
        let stride = (rate as usize / 200).max(1);
        let mut energy = Vec::with_capacity(samples.len() / stride + 1);
        let mut sum = [0.; 3];
        let mut body = [0.; 2];
        let cutoff = 1. - (-std::f32::consts::TAU * 2200. / rate as f32).exp();
        energy.push(sum);
        let mut low = [0.; 2];
        let alpha = 1. - (-std::f32::consts::TAU * 150. / rate as f32).exp();
        for block in samples.chunks_exact(stride) {
            for frame in block {
                for ((y, z), &x) in low.iter_mut().zip(&mut body).zip(frame) {
                    *z += cutoff * (x - *z);
                    sum[2] += f64::from((x - *z).powi(2));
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

#[test]
fn repeated_gaps_wait_for_a_fill_or_a_deeper_opening() {
    // Half-beat blocks with one recurrent dip at slot 2. Bar 3 adds
    // extra contrast and bar 7 ends an eight-bar cycle.
    for band in [0, 2] {
        let mut profile = Profile {
            stride: 1,
            ..Profile::default()
        };
        let mut sum = [0.; 3];
        profile.energy.push(sum);
        for n in 0..80 {
            let mut power = [1., 0.2, 0.2];
            if n % 8 == 2 {
                power[band] *= if n / 8 == 3 { 0.01 } else { 0.1 };
            }
            for (s, x) in sum.iter_mut().zip(power) {
                *s += x;
            }
            profile.energy.push(sum);
        }
        let gap = |bar: usize, grid_start| {
            Window {
                profile: &profile,
                landing: (8 * bar) as f64,
                grid_start,
                beat: 2.,
            }
            .gap()
        };
        let wanted = Some(if band == 0 {
            Figure::Exchange(2)
        } else {
            Figure::Theft(2)
        });
        assert_eq!(gap(2, 0), None);
        assert_eq!(gap(3, 0), wanted);
        assert_eq!(gap(7, 0), wanted);
        assert_eq!(gap(7, 8), None);
        assert_eq!(gap(8, 8), wanted);
    }
}

#[test]
fn sustained_tone_has_no_accent() {
    let samples: Vec<_> = (0..48000)
        .map(|i| [(i as f32 * 2.1).sin() * 0.5; 2])
        .collect();
    let profile = Profile::new(&samples, 8000);
    let window = Window {
        profile: &profile,
        landing: 32000.,
        grid_start: 0,
        beat: 4000.,
    };
    for figure in [Figure::Exchange(0), Figure::Theft(0)] {
        assert_eq!(window.accent(figure), None);
    }
}
