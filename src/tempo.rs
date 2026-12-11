//! Offline tempo suggestions. All periods below are in 5 ms envelope ticks.
use breaking_hz::local::Stereo;

const HZ: usize = 200;

pub fn estimate(samples: &[Stereo], rate: u32) -> Option<u32> {
    let rate = rate as usize;
    if rate < HZ || samples.len() < 8 * rate {
        return None;
    }
    // Spread non-overlapping excerpts across the file, including its tail.
    let count = (samples.len() / (6 * rate)).clamp(2, 6);
    let length = (samples.len() / count).min(12 * rate);
    let mut votes = Vec::new();
    for i in 0..count {
        let start = (samples.len() - length) * i / (count - 1);
        if let Some(bpm) = window(&samples[start..start + length], rate) {
            votes.push(bpm);
        }
    }
    votes.sort_by(f32::total_cmp);
    let median = *votes.get(votes.len() / 2)?;
    let agreeing = votes.iter().filter(|&&b| (b - median).abs() < 0.8).count();
    // Require independent corroboration and at least two thirds of voiced windows.
    (agreeing >= 2 && agreeing * 3 >= votes.len() * 2).then_some((median * 1000.0).round() as u32)
}

fn window(samples: &[Stereo], rate: usize) -> Option<f32> {
    // Combine energy, never signed samples (opposite stereo phases can cancel).
    // Emphasize bass attacks while retaining broadband clicks without low end.
    let alpha = 1.0 - (-std::f32::consts::TAU * 150.0 / rate as f32).exp();
    let mut low = [0.0; 2];
    let ticks = samples.len() * HZ / rate;
    let mut levels = Vec::with_capacity(ticks);
    for i in 0..ticks {
        let block = &samples[i * rate / HZ..(i + 1) * rate / HZ];
        let mut energy = 0.0;
        for frame in block {
            for ch in 0..2 {
                low[ch] += alpha * (frame[ch] - low[ch]);
                energy += frame[ch].powi(2) + 8.0 * low[ch].powi(2);
            }
        }
        levels.push((energy / block.len() as f32).sqrt());
    }
    let mut onset: Vec<_> = levels.windows(4).map(|w| (w[3] - w[0]).max(0.0)).collect();
    let peak = onset.iter().copied().fold(0.0, f32::max);
    if peak < 0.0005 {
        return None;
    }
    // Suppress background fluctuations and limit the influence of isolated hits.
    for x in &mut onset {
        *x = (*x / peak - 0.08).clamp(0.0, 0.6);
    }
    let power: f32 = onset.iter().map(|x| x * x).sum();
    let baseline = onset.iter().sum::<f32>().powi(2) / onset.len() as f32;
    if power < 1.5 || baseline >= power {
        return None;
    }
    // Autocorrelation at up to three beats, skipping empty onset ticks.
    let mut corr = [0.0; 3 * HZ + 3];
    for (i, &x) in onset.iter().enumerate() {
        if x > 0.0 {
            for (bin, y) in corr.iter_mut().zip(&onset[i..]) {
                *bin += x * y;
            }
        }
    }
    for (lag, bin) in corr.iter_mut().enumerate() {
        *bin = (*bin - baseline * (1.0 - lag as f32 / onset.len() as f32)) / (power - baseline);
    }
    // Smooth tick quantization and interpolate fractional periods. A pulse
    // must recur at successive beats, not just at every other beat.
    let at = |lag: f32| {
        let n = lag.round() as usize;
        let smooth = |i: usize| (corr[i - 1] + 2.0 * corr[i] + corr[i + 1]) * 0.25;
        let offset = lag - n as f32;
        let (left, mid, right) = (smooth(n - 1), smooth(n), smooth(n + 1));
        mid + 0.5 * offset * (right - left + offset * (left + right - 2.0 * mid))
    };
    let score = |p| 0.5 * at(p) + 0.3 * at(2.0 * p) + 0.2 * at(3.0 * p);
    let periods = (400..=2000).map(|i| i as f32 / 10.0);
    let mut best = 0.0;
    let mut period = 0.0;
    for p in periods.clone() {
        let s = score(p);
        if s > best {
            best = s;
            period = p;
        }
    }
    if best < 0.22 || at(period) < 0.2 || period < 60.0 {
        return None;
    }
    for p in periods {
        // Repetitions at integer multiples are expected for a regular
        // train of hits. Reject competing rhythms and ambiguous subdivisions.
        let ratio = p / period;
        if (ratio - ratio.round()).abs() > 0.05 && score(p) > best * 0.85 {
            return None;
        }
    }
    Some(60.0 * HZ as f32 / period)
}

#[cfg(test)]
pub(crate) fn rhythm(rate: usize, seconds: usize, bpm: f64) -> Vec<Stereo> {
    (0..rate * seconds)
        .map(|i| {
            let t = i as f64 / rate as f64;
            let beat = t % (60.0 / bpm);
            let kick = (beat * std::f64::consts::TAU * 65.0).sin() * (-beat * 30.0).exp();
            let hat = (t * std::f64::consts::TAU * 2300.0).sin() * (-(t % 0.21) * 90.0).exp();
            [(kick * 0.65 + hat * 0.25) as f32, (-kick * 0.65) as f32]
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fractional_pulses_after_silence_and_a_different_intro() {
        for (rate, bpm) in [(8000, 125.35), (44100, 137.63), (11025, 93.72)] {
            let mut audio = vec![[0.0; 2]; rate * 6];
            audio.extend(rhythm(rate, 6, 104.0));
            audio.extend(rhythm(rate, 24, bpm));
            let result = estimate(&audio, rate as u32);
            assert!(
                result.is_some_and(|v| (v as f64 - bpm * 1000.0).abs() <= 300.0),
                "{bpm}: {result:?}"
            );
        }
    }

    #[test]
    fn broadband_clicks_survive_a_beatless_intro_and_breakdown() {
        let rate = 8000;
        let mut audio = vec![[0.0; 2]; rate * 120];
        for (i, frame) in audio.iter_mut().enumerate() {
            if i < rate * 24 || (rate * 40..rate * 56).contains(&i) {
                frame[0] =
                    0.3 * (std::f64::consts::TAU * 220.0 * i as f64 / rate as f64).sin() as f32;
            } else if (i as f64 % (rate as f64 * 60.0 / 125.35)) < 1.0 {
                frame[1] = 0.8;
            }
        }
        let result = estimate(&audio, rate as u32);
        assert!(
            result.is_some_and(|v| v.abs_diff(125_350) <= 300),
            "{result:?}"
        );
    }

    #[test]
    fn equally_strong_independent_pulses_are_ambiguous() {
        let mut audio = vec![[0.0; 2]; 8000 * 24];
        for (channel, period) in [(0, 3800), (1, 4300)] {
            for frame in audio.iter_mut().step_by(period) {
                frame[channel] = 0.9;
            }
        }
        assert_eq!(estimate(&audio, 8000), None);
    }

    #[test]
    fn silence_sparse_hits_and_conflicting_sections_need_manual_entry() {
        let mut audio = vec![[0.0; 2]; 8000 * 24];
        assert_eq!(estimate(&audio, 8000), None);
        for i in [3, 9, 13, 16, 19] {
            audio[i * 8000][1] = 1.0;
        }
        assert_eq!(estimate(&audio, 8000), None);
        for other in [111.7, 75.0] {
            let mut audio = rhythm(8000, 12, 150.0);
            audio.extend(rhythm(8000, 12, other));
            assert_eq!(estimate(&audio, 8000), None);
        }
    }
}
