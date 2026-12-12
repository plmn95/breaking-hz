use crate::local::Stereo;

pub fn detect(samples: &[Stereo], rate: u32) -> Option<(u32, f64, Vec<i32>)> {
    let mut bass = [0.0f32; 2];
    let alpha = 1.0 - (-std::f32::consts::TAU * 135.0 / rate as f32).exp();
    let mut energy = Vec::new();
    let step = rate as usize / 500;
    for block in samples.chunks_exact(step) {
        let mut power = 0.0;
        for frame in block {
            for c in 0..2 {
                bass[c] += alpha * (frame[c] - bass[c]);
                power += bass[c] * bass[c] + 0.035 * frame[c] * frame[c];
            }
        }
        energy.push((power / step as f32).sqrt());
    }
    let tick = step as f64 / rate as f64;
    let attacks: Vec<_> = energy
        .windows(9)
        .enumerate()
        .map(|(i, w)| {
            let change = w[5..].iter().sum::<f32>() - w[..4].iter().sum::<f32>();
            ((i + 4) as f64 * tick, change.max(0.0))
        })
        .collect();
    let mut peaks = Vec::new();
    for block in attacks.chunks(60) {
        let &(t, v) = block.iter().max_by(|a, b| a.1.total_cmp(&b.1))?;
        if v > 0.01 {
            peaks.push((t, v as f64));
        }
    }
    if peaks.len() < 90 {
        return None;
    }
    let score = |bpm: u32| {
        let mut bins = [0.0f64; 128];
        for &(t, w) in &peaks {
            let phase = (t * bpm as f64 / 60000.0).fract();
            bins[(phase * 128.0) as usize] += w * w;
        }
        (0..128)
            .map(|i| {
                let sum = (0..7)
                    .map(|j| bins[(i + j + 125) % 128] * (4 - i32::abs(j as i32 - 3)) as f64)
                    .sum::<f64>();
                (sum, i)
            })
            .max_by(|a, b| a.0.total_cmp(&b.0))
            .unwrap()
    };
    let candidates: Vec<_> = (95000..=155000)
        .step_by(10)
        .map(|bpm| (score(bpm).0, bpm))
        .collect();
    let &(strength, rough) = candidates.iter().max_by(|a, b| a.0.total_cmp(&b.0))?;
    // Two unrelated, similarly strong tempi make a single grid unreliable.
    if candidates
        .iter()
        .any(|&(power, bpm)| bpm.abs_diff(rough) > 1000 && power >= strength * 0.9)
    {
        return None;
    }
    let ((power, index), bpm) = ((rough - 12).max(95000)..=(rough + 12).min(155000))
        .map(|bpm| (score(bpm), bpm))
        .max_by(|a, b| a.0.0.total_cmp(&b.0.0))?;
    let period = 60000.0 / bpm as f64;
    let phase = (index as f64 + 0.5) / 128.0 * period;
    let confidence = power / (4.0 * peaks.iter().map(|(_, w)| w * w).sum::<f64>());
    if !confidence.is_finite() || confidence < 0.13 || peaks.last()?.0 - peaks[0].0 < 48.0 * period
    {
        return None;
    }
    let mut offset = 0.0;
    let mut map = Vec::new();
    for index in 0..=(samples.len() / rate as usize).div_ceil(8) {
        let center = (index * 8) as f64;
        let mut weights = [0.0; 161];
        for &(time, w) in &peaks {
            if (time - center).abs() > 10.0 {
                continue;
            }
            let error =
                ((time - phase - offset + period / 2.).rem_euclid(period) - period / 2.) * 1000.;
            if error.abs() > 80.0 {
                continue;
            }
            let bin = (80.0 + error).round() as usize;
            weights[bin] += w * w;
        }
        let mut best = 0.0;
        let mut change = 0.;
        let total = weights.iter().sum::<f64>();
        for i in 45..=115 {
            let score = weights[i - 10..=i + 10]
                .iter()
                .enumerate()
                .map(|(j, w)| w * (1. - (j as f64 - 10.).abs() / 11.))
                .sum::<f64>();
            if score > best {
                best = score;
                change = (i as f64 - 80.) / 1000.;
            }
        }
        if best > total * 0.19 && total > 0.1 {
            offset += change;
        }
        map.push((offset * 1000.).round() as i32);
    }
    // A single loud transient can dominate the energy score. Require
    // repeated attacks near the fitted grid, even after tracking drift.
    let hits = peaks
        .iter()
        .filter(|&&(time, _)| {
            let offset = f64::from(map[((time / 8.).round() as usize).min(map.len() - 1)]) / 1000.;
            let error = (time - phase - offset + period / 2.).rem_euclid(period) - period / 2.;
            error.abs() < 0.018
        })
        .count();
    if hits < 32 || hits * 8 < peaks.len() {
        return None;
    }
    let anchor = (phase + f64::from(map[0]) / 1000.0).rem_euclid(period);
    Some((bpm, anchor, map))
}

// Only correct sustained drift. Stable tracks bypass resampling entirely.
pub fn correction(offsets: &[i32]) -> Option<Vec<i32>> {
    if offsets.len() < 5 || offsets.last().unwrap().abs_diff(offsets[0]) < 50 {
        return None;
    }
    let mut curve = offsets.to_vec();
    for (i, w) in offsets.windows(3).enumerate() {
        let mut values = [w[0], w[1], w[2]];
        values.sort();
        curve[i + 1] = values[1];
    }
    let origin = curve[0];
    for point in &mut curve {
        *point -= origin;
    }
    Some(curve)
}

pub fn stabilize(samples: &[Stereo], rate: u32, offsets: &[i32]) -> Option<Vec<Stereo>> {
    let curve = correction(offsets)?;
    let stride = rate as usize * 8;
    let mut output = Vec::with_capacity(samples.len());
    for (i, points) in curve.windows(2).enumerate() {
        let start = (points[0] - curve[0]) as f64 * rate as f64 / 1000.;
        let slope = (points[1] - points[0]) as f64 / 8000.;
        for j in 0..stride {
            let at = (i * stride + j) as f64 + start + slope * j as f64;
            let index = at.floor() as usize;
            if index >= samples.len() {
                break;
            }
            let t = at.fract() as f32;
            let [a, b, c, d] = [index.saturating_sub(1), index, index + 1, index + 2]
                .map(|k| samples[k.min(samples.len() - 1)]);
            output.push(std::array::from_fn(|ch| {
                let (a, b, c, d) = (a[ch], b[ch], c[ch], d[ch]);
                b + 0.5
                    * t
                    * ((c - a) + t * ((2. * a - 5. * b + 4. * c - d) + t * (3. * (b - c) + d - a)))
            }));
        }
    }
    if output.len() == (curve.len() - 1) * stride {
        let consumed = output.len() as i64
            + i64::from(curve.last().unwrap() - curve[0]) * i64::from(rate) / 1000;
        output.extend_from_slice(&samples[(consumed as usize).min(samples.len())..]);
    }
    Some(output)
}

// Score the four possible bar starts separately from the kick tempo.
pub fn downbeat(samples: &[Stereo], rate: u32, bpm: u32, anchor: f64) -> Option<usize> {
    if bpm == 0 || rate < 8000 || !anchor.is_finite() || anchor < 0.0 {
        return None;
    }
    let period = 60000.0 / f64::from(bpm);
    let frame = |beat: f64| {
        ((anchor + beat * period) * f64::from(rate))
            .round()
            .max(0.0) as usize
    };
    let count = ((samples.len() as f64 / f64::from(rate) - anchor) / period).floor() as usize;
    if count < 48 {
        return None;
    }
    let mut features = vec![[0.0f64; 16]; count];
    let filters =
        [100., 400., 3200.].map(|hz| 1. - (-std::f32::consts::TAU * hz / rate as f32).exp());
    let mut state = [[0f32; 3]; 2];
    for (i, beat) in features.iter_mut().enumerate() {
        for sub in 0..4 {
            let at = i as f64 + sub as f64 / 4.0 - 0.025;
            let block = &samples[frame(at)..frame(at + 0.25)];
            let mut energy = [0f32; 4];
            for sample in block {
                for (channel, &value) in sample.iter().enumerate() {
                    let levels = &mut state[channel];
                    for j in 0..3 {
                        levels[j] += filters[j] * (value - levels[j]);
                    }
                    let [low, mid, high] = *levels;
                    for (total, band) in
                        energy
                            .iter_mut()
                            .zip([low, mid - low, high - mid, value - high])
                    {
                        *total += band * band;
                    }
                }
            }
            for (j, power) in energy.into_iter().enumerate() {
                beat[4 * sub + j] = (1. + 1000. * f64::from(power) / block.len() as f64).ln();
            }
        }
    }
    let mut accents = [0.; 4];
    let mut boundaries = Vec::new();
    for i in 8..count - 8 {
        let mut change = 0.;
        for j in 0..16 {
            let sum = |section: &[[f64; 16]]| section.iter().map(|b| b[j]).sum::<f64>();
            let contrast = sum(&features[i..i + 8]) - sum(&features[i - 8..i]);
            change += contrast * contrast;
        }
        boundaries.push((i, change));
        accents[i % 4] += features[i][0] - features[i - 1][12];
    }
    let mut events = vec![];
    for region in boundaries.windows(9) {
        let (i, value) = region[4];
        if region.iter().any(|&(_, v)| v > value) {
            continue;
        }
        let prominence = value - (region[0].1 + region[8].1) * 0.5;
        if prominence > 1.0 {
            events.push((i, prominence));
        }
    }
    events.sort_by(|a, b| b.1.total_cmp(&a.1));
    // Cap the weight of an isolated drop, and count recurring phrase starts.
    let mut votes = [0.0; 16];
    if let Some(&(_, limit)) = events.get(3) {
        for &(beat, power) in events.iter().take(24) {
            votes[beat % 16] += (power / limit).min(1.0).sqrt();
        }
    }
    let mut scores = [0.0; 4];
    for (i, score) in scores.iter_mut().enumerate() {
        let phases = [votes[i], votes[i + 4], votes[i + 8], votes[i + 12]];
        *score = phases.iter().sum::<f64>() + phases.into_iter().fold(0., f64::max);
    }
    let mut ranked = [0, 1, 2, 3];
    ranked.sort_by(|&a, &b| scores[b].total_cmp(&scores[a]));

    if scores[ranked[0]] > 2. && scores[ranked[0]] > scores[ranked[1]] * 1.25 {
        return Some(ranked[0]);
    }
    let mut by_accent = [0, 1, 2, 3];
    by_accent.sort_by(|&a, &b| accents[b].total_cmp(&accents[a]));
    let difference = (accents[by_accent[0]] - accents[by_accent[1]]) * 4. / count as f64;
    (difference > 0.6 && scores[ranked[0]] < 2.).then_some(by_accent[0])
}

#[cfg(test)]
mod bar_tests {
    use super::*;
    #[test]
    fn finds_all_four_bar_rotations_and_rejects_an_unaccented_click() {
        let rate = 8000;
        for phase in [None, Some(0), Some(1), Some(2), Some(3)] {
            let mut audio = vec![[0.0; 2]; 4000 * 128];
            for (index, beat) in audio.chunks_mut(4000).enumerate() {
                let gain = if Some(index % 4) == phase { 0.95 } else { 0.19 };
                for (i, sample) in beat[..800].iter_mut().enumerate() {
                    let value = gain * (i as f32 * 0.05).sin();
                    *sample = [value, -value];
                }
            }
            assert_eq!(downbeat(&audio, rate, 120000, 0.0), phase);
        }
    }
}

// A syncopated bass note can outweigh the kick in a full-track energy sum.
// Compare attacks in the kick body across beats, then check for bass sustain.
pub fn kick_phase(samples: &[Stereo], rate: u32, bpm: u32, anchor: f64) -> f64 {
    if rate < 8000 || !(95000..=155000).contains(&bpm) {
        return anchor;
    }
    let period = 60000. / bpm as f64;
    let beats = (samples.len() as f64 / rate as f64 / period) as usize;
    if beats < 32 || !(0.0..period).contains(&anchor) {
        return anchor;
    }
    let tick = rate as usize / 1000;
    let seconds = tick as f64 / rate as f64;
    let mut slow = [0f32; 2];
    let mut fast = [0f32; 2];
    let [a, b] = [85., 400.].map(|hz| 1. - (-std::f32::consts::TAU * hz / rate as f32).exp());
    let mut sum = [0f64; 2];
    let mut levels = vec![sum];
    for block in samples.chunks_exact(tick) {
        let mut energy = [0f32; 2];
        for frame in block {
            for c in 0..2 {
                slow[c] += a * (frame[c] - slow[c]);
                fast[c] += b * (frame[c] - fast[c]);
                energy[0] += (fast[c] - slow[c]).powi(2);
                energy[1] += slow[c].powi(2);
            }
        }
        for i in 0..2 {
            sum[i] += (energy[i] / tick as f32).sqrt() as f64;
        }
        levels.push(sum);
    }

    let mut candidates = Vec::new();
    let mean = |start: usize, len: usize, band: usize| {
        (levels[start + len][band] - levels[start][band]) / len as f64
    };
    let radius = (period / seconds / 2.).round() as i32;
    for offset in -radius..radius {
        let mut strength = 0.;
        let mut hits = 0;
        for i in 1..beats - 2 {
            let at = ((anchor + i as f64 * period) / seconds).round() as usize;
            let at = at.checked_add_signed(offset as isize).unwrap();
            let attack = mean(at, 14, 0) - mean(at - 14, 14, 0);
            let sustain = mean(at + 8, 64, 1);
            let score = attack.max(0.) * sustain;
            strength += score.min(0.025);
            if score > 0.002 {
                hits += 1;
            }
        }
        candidates.push((strength * hits as f64, offset, hits));
    }
    candidates.sort_by(|a, b| b.0.total_cmp(&a.0));
    let (power, offset, hits) = candidates[0];
    let old = candidates.iter().find(|(_, k, _)| k.abs() < 18).unwrap();

    if hits * 3 < beats || power < old.0 * 1.6 || offset.abs() < 18 {
        return anchor;
    }
    (anchor + offset as f64 * seconds).rem_euclid(period)
}

#[test]
fn recurring_kick_corrects_offbeat_bass_grid() {
    let mut audio = vec![[0.; 2]; 8000 * 24];
    assert_eq!(kick_phase(&audio, 8000, 120000, 0.01), 0.01);
    for (n, beat) in audio.chunks_mut(4000).enumerate() {
        for (start, hz, amp) in [(80, 40., 0.8), (2080, 135., 0.55)] {
            if start == 80 && n % 2 == 1 {
                continue;
            }
            for (i, s) in beat[start..start + 1000].iter_mut().enumerate() {
                *s = [amp * (std::f32::consts::TAU * hz * i as f32 / 8000.).sin(); 2];
            }
        }
    }
    let phase = kick_phase(&audio, 8000, 120000, 0.01);
    assert!((phase - 0.26).abs() < 0.01, "phase {phase}");
}

#[test]
fn automatic_grid_needs_a_recurring_pulse() {
    let audio = crate::tempo::rhythm(8000, 48, 125.35);
    let (bpm, phase, offsets) = detect(&audio, 8000).unwrap();
    assert!(bpm.abs_diff(125350) < 100);
    assert!(phase.min(60000. / bpm as f64 - phase) < 0.012);
    assert!(stabilize(&audio, 8000, &offsets).is_none());
    assert!(detect(&vec![[0.; 2]; audio.len()], 8000).is_none());
    let mut conflicting = crate::tempo::rhythm(8000, 40, 120.);
    conflicting.extend(crate::tempo::rhythm(8000, 40, 130.));
    assert!(detect(&conflicting, 8000).is_none());
}

#[test]
fn sustained_drift_is_corrected_on_both_channels() {
    let mut samples = vec![[0.; 2]; 8000 * 33];
    samples[8000 * 24 + 480] = [1., -1.];
    let samples = stabilize(&samples, 8000, &[0, 20, 40, 60, 80]).unwrap();
    assert_eq!(samples[8000 * 24], [1., -1.]);
}
