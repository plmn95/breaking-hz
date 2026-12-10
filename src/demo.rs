//! Original synthesized demo loops. Frame zero is the downbeat on both decks.

use std::f32::consts::TAU;

use crate::engine::Grid;

pub fn loops(sample_rate: u32) -> (Vec<f32>, Vec<f32>) {
    let grid = Grid::new(sample_rate);
    let mut noise_state = 0xB34C_2026_u32;
    let mut previous_noise = 0.0;
    let mut drums = Vec::with_capacity(grid.bar());
    let mut bass = Vec::with_capacity(grid.bar());

    for frame in 0..grid.bar() {
        let beat = grid.beat(frame);
        let offset = frame - grid.beat_start(beat);
        let length = grid.beat_start(beat + 1) - grid.beat_start(beat);
        let t = offset as f32 / sample_rate as f32;
        let edge = grid.edge_gain(offset, length);

        noise_state ^= noise_state << 13;
        noise_state ^= noise_state >> 17;
        noise_state ^= noise_state << 5;
        let noise = noise_state as f32 / u32::MAX as f32 * 2.0 - 1.0;
        let bright = (noise - previous_noise) * 0.5;
        previous_noise = noise;

        let mut drum = match beat {
            0 => kick(t) + kick(t - 0.375) * 0.65,
            1 | 3 => snare(t, noise, bright),
            _ => kick(t - 0.125) + kick(t - 0.375) * 0.75,
        };
        let hat_time = t % 0.125;
        let accent = if ((t / 0.125) as usize).is_multiple_of(2) {
            0.14
        } else {
            0.08
        };
        drum += bright * accent * envelope(hat_time, 0.003, 0.035);
        drums.push(drum * edge);

        let frequencies = [
            [55.0, 55.0],
            [65.406, 55.0],
            [48.999, 48.999],
            [41.203, 48.999],
        ];
        let second_note = usize::from(t >= 0.30);
        let note_time = if second_note == 0 { t } else { t - 0.30 };
        let phase = TAU * frequencies[beat][second_note] * note_time;
        let tone = phase.sin() + 0.32 * (phase * 2.0).sin() + 0.14 * (phase * 3.0).sin();
        let release = if second_note == 0 {
            (0.30 - t).min(0.018) / 0.018
        } else {
            edge
        };
        bass.push(tone * 0.44 * envelope(note_time, 0.008, 0.30) * release * edge);
    }
    (drums, bass)
}

fn envelope(t: f32, attack: f32, decay: f32) -> f32 {
    (t / attack).clamp(0.0, 1.0) * (-t.max(0.0) / decay).exp()
}

fn kick(t: f32) -> f32 {
    let phase = TAU * (49.0 * t + 2.2 * (1.0 - (-t.max(0.0) * 45.0).exp()));
    phase.sin() * 0.79 * envelope(t, 0.004, 0.095)
}

fn snare(t: f32, noise: f32, bright: f32) -> f32 {
    let body = (TAU * 178.0 * t).sin() * 0.26 * envelope(t, 0.004, 0.048);
    body + (noise * 0.35 + bright * 0.23) * envelope(t, 0.004, 0.092)
}
