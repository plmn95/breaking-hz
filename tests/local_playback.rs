use breaking_hz::engine::{Command, Deck, Engine, Grid, Step};
use breaking_hz::local::{Stereo, decode_wav};

const SOURCE: u32 = 44_100;
const DEVICE: u32 = 48_000;

fn fixture(frames: u32, mut sample: impl FnMut(u32) -> [i16; 2]) -> Vec<u8> {
    let n = frames * 4;
    let mut wav = b"RIFF".to_vec();
    wav.extend((36 + n).to_le_bytes());
    wav.extend(b"WAVEfmt ");
    wav.extend(16_u32.to_le_bytes());
    wav.extend([1, 0, 2, 0]);
    wav.extend(SOURCE.to_le_bytes());
    wav.extend((SOURCE * 4).to_le_bytes());
    wav.extend([4, 0, 16, 0]);
    wav.extend(b"data");
    wav.extend(n.to_le_bytes());
    for i in 0..frames {
        for channel in sample(i) {
            wav.extend(channel.to_le_bytes());
        }
    }
    wav
}

fn render(engine: &mut Engine, frames: usize) -> Vec<Stereo> {
    let mut out = Vec::new();
    engine.render_stereo(frames, |frame| out.push(frame));
    out
}

fn close_frames(actual: &[Stereo], expected: &[Stereo], tolerance: f32) {
    assert_eq!(actual.len(), expected.len());
    for (frame, (actual, expected)) in actual.iter().zip(expected).enumerate() {
        assert!(
            (actual[0] - expected[0]).abs() <= tolerance
                && (actual[1] - expected[1]).abs() <= tolerance,
            "frame {frame}: expected {expected:?}, got {actual:?}"
        );
    }
}

fn fader(engine: &mut Engine, deck: Deck, step: Step) {
    for _ in 0..10 {
        engine.command(Command::Fader(deck, step));
    }
}

#[test]
fn wav_preserves_stereo_duration_and_pitch_at_the_device_rate() {
    // Alternating ramps make an incorrect resampling cursor visible.
    let bytes = fixture(441, |i| [i as i16 * 32, -(i as i16) * 16]);
    let mut audio = decode_wav(&bytes, DEVICE).unwrap();
    assert_eq!(audio.len(), 480);
    assert!((audio[1][0] - 0.000_897_216_8).abs() < 1e-8);
    assert_eq!(audio[160], [147.0 / 1024.0, -147.0 / 2048.0]);
    let mut engine = Engine::local(Grid::new(DEVICE));
    assert!(engine.load(Deck::B, &mut audio));
    assert_eq!(engine.channel_status()[1].fader, 100);
    assert_eq!(render(&mut engine, 1), [[0.0, 0.0]]);
    engine.command(Command::Play(Deck::B));
    let out = render(&mut engine, 481);
    assert_eq!(out[160], [147.0 / 2048.0, -147.0 / 4096.0]);
    assert_eq!(out[479], [440.0 / 2048.0, -440.0 / 4096.0]);
    assert_eq!(out[480], [0.0, 0.0]);
    assert_eq!(engine.track_positions()[1].cursor, 480);
    assert!(!engine.track_positions()[1].playing);
}

#[test]
fn three_tracks_blend_with_uninterrupted_outgoing_audio() {
    let a_bytes = fixture(SOURCE * 5, |_| [8192, -4096]);
    let b_bytes = fixture(SOURCE * 6, |i| [4096 + (i % 1024) as i16, -8192]);
    let c_bytes = fixture(SOURCE * 4, |_| [-4096, 8192]);
    let mut a = decode_wav(&a_bytes, DEVICE).unwrap();
    let mut b = decode_wav(&b_bytes, DEVICE).unwrap();
    let mut c = decode_wav(&c_bytes, DEVICE).unwrap();
    let b_at = |frame: usize| b[frame].map(|value| value * 0.5);
    let b_only: Vec<_> = (0..DEVICE as usize * 3).map(b_at).collect();

    let mut engine = Engine::local(Grid::new(DEVICE));
    assert!(engine.load(Deck::A, &mut a));
    assert!(engine.load(Deck::B, &mut b));
    assert_eq!(engine.channel_status().map(|status| status.fader), [100, 0]);
    engine.command(Command::SetGrid(Deck::A, 120_000, 0));
    engine.command(Command::SetGrid(Deck::B, 120_000, 100));
    engine.command(Command::Play(Deck::A));
    engine.command(Command::Arm(Deck::B));
    assert!(engine.track_positions()[1].armed);
    assert!(!engine.load(Deck::B, &mut c), "armed B must keep its track");
    assert!(engine.track_positions()[1].armed);
    engine.command(Command::Cue(Deck::B));
    assert!(!engine.track_positions()[1].armed);
    engine.command(Command::Arm(Deck::B));
    let a_bar = DEVICE as usize * 2;
    engine.render_stereo(a_bar - 7, |_| {});
    let crossing = render(&mut engine, 11);
    assert!(crossing.iter().all(|sample| *sample == [0.125, -0.0625]));
    assert_eq!(engine.track_positions()[1].cursor, 104);
    assert!(engine.track_positions()[1].playing);
    fader(&mut engine, Deck::B, Step::Up);
    let overlap = render(&mut engine, 1200);
    assert_eq!(overlap[1199], [0.125 + b_only[1303][0], -0.1875]);

    let c_ptr = c.as_ptr();
    assert!(!engine.load(Deck::A, &mut c));
    assert!(!engine.load(Deck::B, &mut c));
    assert_eq!(c.as_ptr(), c_ptr);
    fader(&mut engine, Deck::A, Step::Down);
    render(&mut engine, 1);
    assert!(
        !engine.load(Deck::A, &mut c),
        "the fader ramp is still audible"
    );
    engine.render_stereo(1200, |_| {});
    assert!(engine.track_positions()[0].playing);
    assert!(!engine.channel_status()[0].fader_open);

    let cursor = engine.track_positions()[1].cursor;
    assert!(decode_wav(&c_bytes[..c_bytes.len() - 3], DEVICE).is_err());
    let mut unsupported = c_bytes.clone();
    unsupported[34] = 24;
    assert!(decode_wav(&unsupported, DEVICE).is_err());
    close_frames(&render(&mut engine, 3), &b_only[cursor..cursor + 3], 0.0);

    assert!(engine.load(Deck::A, &mut c));
    assert_eq!(c.len(), DEVICE as usize * 5, "old A buffer returned");
    assert_eq!(engine.track_positions()[0].cursor, 0);
    assert_eq!(engine.channel_status()[0].fader, 0);
    close_frames(
        &render(&mut engine, 3),
        &b_only[cursor + 3..cursor + 6],
        0.0,
    );

    engine.command(Command::SetGrid(Deck::A, 120_000, 73));
    engine.command(Command::Arm(Deck::A));
    fader(&mut engine, Deck::A, Step::Up);
    let b_bar = 100 + DEVICE as usize * 2;
    let cursor = engine.track_positions()[1].cursor;
    engine.render_stereo(b_bar - cursor - 2, |_| {});
    close_frames(&render(&mut engine, 2), &b_only[b_bar - 2..b_bar], 0.0);
    assert!(engine.track_positions()[0].armed);
    assert_eq!(
        render(&mut engine, 1),
        [[b_only[b_bar][0] - 0.0625, b_only[b_bar][1] + 0.125]]
    );
    assert_eq!(engine.track_positions()[0].cursor, 74);
    assert_eq!(engine.track_positions()[1].cursor, b_bar + 1);

    engine.command(Command::Cue(Deck::A));
    assert_eq!(engine.track_positions()[0].cursor, 74);
    assert!(engine.track_positions()[0].playing);
    assert_eq!(
        render(&mut engine, 1)[0],
        [b_only[b_bar + 1][0] - 0.0625, b_only[b_bar + 1][1] + 0.125]
    );
    fader(&mut engine, Deck::A, Step::Down);
    engine.render_stereo(1200, |_| {});
    engine.command(Command::Cue(Deck::A));
    assert_eq!(engine.track_positions()[0].cursor, 73);
    let cursor = engine.track_positions()[1].cursor;
    close_frames(&render(&mut engine, 3), &b_only[cursor..cursor + 3], 0.0);
    engine.command(Command::Stop);
    let fade = render(&mut engine, 200);
    assert!(fade[0][1].abs() < b_only[b_bar][1].abs());
    assert_eq!(fade[199], [0.0, 0.0]);
}

#[test]
fn downsampling_rejects_high_frequencies_and_keeps_dc() {
    let source = fixture(4410, |i| [if i % 2 == 0 { 16384 } else { -16384 }, 8192]);
    let audio = decode_wav(&source, 22_050).unwrap();
    assert_eq!(audio.len(), 2205);
    for (frame, &[left, right]) in audio.iter().enumerate().skip(32).take(2141) {
        assert!(
            left.abs() < 0.001,
            "aliased sample at frame {frame}: {left}"
        );
        assert!(
            (right - 0.25).abs() < 0.00001,
            "DC changed at frame {frame}: {right}"
        );
    }
}

#[test]
fn loading_waits_for_an_open_decks_eq_tail_to_decay() {
    let mut engine = Engine::local(Grid::new(DEVICE));
    let mut a = vec![[0.5; 2]; 512];
    let mut b = vec![[0.25; 2]; 512];
    assert!(engine.load(Deck::A, &mut a));
    engine.command(Command::Play(Deck::A));
    engine.command(Command::BassEq(Deck::A, Step::Down));
    engine.render_stereo(512, |_| {});
    assert!(!engine.track_positions()[0].playing);
    assert!(!engine.load(Deck::A, &mut b));
    engine.render_stereo(1000, |_| {});
    assert!(engine.load(Deck::A, &mut b));
}

#[test]
fn cue_cannot_stop_a_muted_deck_that_drives_a_pending_launch() {
    let grid = Grid::new(DEVICE);
    let mut engine = Engine::local(grid);
    assert!(engine.load(Deck::A, &mut vec![[0.25; 2]; grid.bar() * 2]));
    assert!(engine.load(Deck::B, &mut vec![[0.5; 2]; grid.bar()]));
    engine.command(Command::SetGrid(Deck::A, 120_000, 0));
    engine.command(Command::SetGrid(Deck::B, 120_000, 0));
    engine.command(Command::Play(Deck::A));
    fader(&mut engine, Deck::A, Step::Down);
    engine.render_stereo(1200, |_| {});
    assert!(!engine.channel_status()[0].fader_open);
    engine.command(Command::Arm(Deck::B));
    assert!(!engine.cue(Deck::A));
    assert!(!engine.load(Deck::A, &mut vec![[0.0; 2]; 64]));
    assert!(engine.track_positions()[0].playing);
    assert!(engine.track_positions()[1].armed);
    engine.render_stereo(grid.bar() - 1199, |_| {});
    assert!(engine.track_positions()[1].playing);
    assert!(engine.cue(Deck::A));
}

fn render_buffered(engine: &mut Engine, frames: usize, mut output: impl FnMut(Stereo)) {
    let mut remaining = frames;
    for size in [127, 521, 19, 1024].into_iter().cycle() {
        let count = size.min(remaining);
        engine.render_stereo(count, &mut output);
        remaining -= count;
        if remaining == 0 {
            break;
        }
    }
}

const TIMING_RATE: u32 = 12_000;
const LEFT_CUE: u32 = 3_720;
const RIGHT_CUE: u32 = 5_160;

#[test]
fn repitched_launch_renders_the_exact_marked_source_frame() {
    let mut engine = Engine::local(Grid::new(TIMING_RATE));
    let mut reference = vec![[0.0; 2]; 1_000];
    let mut follower = vec![[0.0; 2]; 40_000];
    assert!(engine.load(Deck::A, &mut reference));
    assert!(engine.load(Deck::B, &mut follower));
    engine.command(Command::SetGrid(Deck::A, 100_001, 240));
    engine.command(Command::SetGrid(Deck::B, 120_000, 113));
    engine.command(Command::Play(Deck::A));
    engine.command(Command::Arm(Deck::B));
    render_buffered(&mut engine, 500, |_| {});
    fader(&mut engine, Deck::A, Step::Down);
    render_buffered(&mut engine, 500, |_| {});

    let mut incoming = vec![[0.0; 2]; 1_000];
    incoming[127..130].copy_from_slice(&[[0.2, 0.4], [0.6, -0.4], [-0.8, 0.8]]);
    assert!(engine.load(Deck::A, &mut incoming));
    engine.command(Command::SetGrid(Deck::A, 140_000, 128));
    fader(&mut engine, Deck::A, Step::Up);
    engine.command(Command::Arm(Deck::A));
    let bar = u64::from(TIMING_RATE) * 240_000;
    let launch = 240 + bar.div_ceil(100_001) as usize;
    render_buffered(&mut engine, launch - 1_000, |[left, right]| {
        assert_eq!([left, right], [0.0; 2], "audio before the handoff bar");
    });
    close_frames(&render(&mut engine, 1), &[[0.3, -0.2]], 1e-6);
    assert!(engine.track_positions()[0].source_frame() > 128.9);
}

fn click_track(bpm: u32, cue: u32, channel: usize) -> Vec<Stereo> {
    let cue = f64::from(cue) * f64::from(SOURCE) / f64::from(TIMING_RATE);
    let beat_frames = f64::from(SOURCE) * 60_000.0 / f64::from(bpm);
    let bytes = fixture((cue + 134.0 * beat_frames).ceil() as u32, |index| {
        let phase = (f64::from(index) - cue) / beat_frames;
        let delta = (phase - phase.round()) * beat_frames;
        let mut sample = [0; 2];
        if phase > -0.5 && delta.abs() < 30.0 {
            sample[channel] = (28_000.0 * (-0.5 * (delta / 8.0).powi(2)).exp()) as i16;
        }
        sample
    });
    decode_wav(&bytes, TIMING_RATE).unwrap()
}

#[test]
fn stereo_clicks_match_for_32_bars_at_fractional_tempos_in_both_directions() {
    let cases = [
        (Deck::A, Deck::B, 173_457, 149_231),
        (Deck::B, Deck::A, 149_231, 173_457),
    ];
    for (reference, incoming, effective, native) in cases {
        let mut engine = Engine::local(Grid::new(TIMING_RATE));
        assert!(engine.load(reference, &mut click_track(effective, LEFT_CUE, 0)));
        assert!(engine.load(incoming, &mut click_track(native, RIGHT_CUE, 1)));
        engine.command(Command::SetGrid(reference, effective, LEFT_CUE as usize));
        engine.command(Command::SetGrid(incoming, native, RIGHT_CUE as usize));
        engine.command(Command::Play(reference));
        // At the first downbeat, the current render position targets bar two.
        render_buffered(&mut engine, LEFT_CUE as usize, |_| {});
        engine.command(Command::Arm(incoming));
        fader(&mut engine, incoming, Step::Up);
        let beat = u64::from(TIMING_RATE) * 60_000;
        let launch = (4 * beat).div_ceil(u64::from(effective)) as usize;
        let mut frame = 0;
        render_buffered(&mut engine, launch, |sample| {
            assert_eq!(
                sample[1], 0.0,
                "incoming audio before launch at frame {frame}"
            );
            frame += 1;
        });
        assert!(engine.track_positions()[incoming as usize].armed);
        let mut next_beat = 1;
        let mut peaks = [(0.0_f32, 0); 2];
        let count = (132 * beat).div_ceil(u64::from(effective)) as usize - launch + 20;
        frame = launch;
        render_buffered(&mut engine, count, |sample| {
            if frame == launch {
                assert!(sample[1] > 0.1, "missing cue click at frame {frame}");
            }
            if next_beat <= 128 {
                let center = ((next_beat + 4) * beat / u64::from(effective)) as usize;
                if frame.abs_diff(center) <= 12 {
                    for channel in 0..2 {
                        if sample[channel] > peaks[channel].0 {
                            peaks[channel] = (sample[channel], frame);
                        }
                    }
                    if frame == center + 12 {
                        for (level, peak) in peaks {
                            assert!(level > 0.1, "missing beat {next_beat} at frame {center}");
                            assert!(
                                peak.abs_diff(center) <= 1,
                                "beat {next_beat}: expected frame {center}, got {peak}"
                            );
                        }
                        assert!(
                            peaks[0].1.abs_diff(peaks[1].1) <= 1,
                            "beat {next_beat}: click frame delta {}",
                            peaks[0].1.abs_diff(peaks[1].1)
                        );
                        peaks = [(0.0, 0); 2];
                        next_beat += 1;
                    }
                }
            }
            frame += 1;
        });
        assert_eq!(next_beat, 129);
        let position = engine.track_positions()[incoming as usize];
        assert!(position.synced);
        assert_eq!(position.bpm_milli, effective);
    }
}

#[test]
fn arm_errors_and_grid_edits_leave_outgoing_playback_intact() {
    use breaking_hz::local::TransportNotice::*;

    let mut engine = Engine::local(Grid::new(TIMING_RATE));
    engine.command(Command::Arm(Deck::B));
    assert!(matches!(engine.take_transport_notice(), Some(LoadB)));
    assert!(engine.load(Deck::B, &mut vec![[0.25; 2]; 20_000]));
    engine.command(Command::Arm(Deck::B));
    assert!(matches!(engine.take_transport_notice(), Some(NeedGridB)));
    engine.command(Command::SetGrid(Deck::B, 100_111, 203));
    engine.command(Command::Arm(Deck::B));
    assert!(matches!(engine.take_transport_notice(), Some(LoadA)));
    assert!(engine.load(Deck::A, &mut vec![[0.25; 2]; 20_000]));
    for _ in 0..10 {
        fader(&mut engine, Deck::A, Step::Up);
    }
    render(&mut engine, TIMING_RATE as usize / 10);
    engine.command(Command::Arm(Deck::B));
    assert!(matches!(engine.take_transport_notice(), Some(NeedGridA)));
    engine.command(Command::SetGrid(Deck::A, 120_123, 302));
    engine.command(Command::Arm(Deck::B));
    assert!(matches!(engine.take_transport_notice(), Some(PlayA)));
    engine.command(Command::Play(Deck::A));
    engine.command(Command::Arm(Deck::B));
    assert!(engine.track_positions()[1].armed);
    engine.command(Command::SetGrid(Deck::B, 100_111, 203));
    assert!(engine.track_positions()[1].armed);
    engine.command(Command::SetGrid(Deck::B, 100_222, 203));
    assert!(matches!(
        engine.take_transport_notice(),
        Some(GridCancelled)
    ));
    assert!(!engine.track_positions()[1].armed);
    close_frames(&render(&mut engine, 302), &[[0.125; 2]; 302], 0.0);
    engine.command(Command::Arm(Deck::B));
    assert!(matches!(engine.take_transport_notice(), Some(NoBarA)));
    assert!(engine.track_positions()[0].playing);
}

#[test]
fn carried_tempo_and_phase_survive_nudges_reference_end_and_replacement() {
    let rate = TIMING_RATE;
    let effective = 135_127;
    let native = 98_764;
    let mut engine = Engine::local(Grid::new(rate));
    assert!(engine.load(Deck::A, &mut vec![[0.25; 2]; 1_000]));
    assert!(engine.load(Deck::B, &mut vec![[0.5; 2]; 90_000]));
    engine.command(Command::SetGrid(Deck::A, effective, 313));
    engine.command(Command::SetGrid(Deck::B, native, 487));
    engine.command(Command::Play(Deck::A));
    engine.command(Command::Arm(Deck::B));
    render_buffered(&mut engine, 313, |_| {});
    assert!(engine.track_positions()[1].armed);
    render_buffered(&mut engine, 1, |_| {});
    assert!(engine.track_positions()[1].synced);
    let nudge_frames = rate as usize / 10;
    let delta = effective / 20;
    engine.command(Command::Nudge(Deck::B, false));
    assert_eq!(engine.track_positions()[1].bpm_milli, effective - delta);
    render_buffered(&mut engine, nudge_frames, |_| {});
    let before = engine.track_positions()[1];
    let expected = 487.0
        + f64::from(effective + (effective - delta) * nudge_frames as u32) / f64::from(native);
    assert!((before.source_frame() - expected).abs() < 1.0 / 256.0);
    assert_eq!(before.bpm_milli, effective);
    assert!(before.reference);
    assert!(!engine.track_positions()[0].playing);

    engine.command(Command::Nudge(Deck::B, true));
    render_buffered(&mut engine, nudge_frames, |_| {});
    let after = engine.track_positions()[1];
    let expected = 487.0 + f64::from(effective * (1 + 2 * nudge_frames as u32)) / f64::from(native);
    assert!((after.source_frame() - expected).abs() < 1.0 / 256.0);
    fader(&mut engine, Deck::A, Step::Down);
    assert!(engine.load(Deck::A, &mut vec![[0.75; 2]; 60_000]));
    assert_eq!(
        engine.track_positions()[1].source_frame(),
        after.source_frame()
    );
    engine.command(Command::SetGrid(Deck::A, 150_765, 721));
    engine.command(Command::Arm(Deck::A));
    assert_eq!(engine.track_positions()[0].bpm_milli, effective);
    let bar = (u64::from(rate) * 240_000).div_ceil(u64::from(effective)) as usize;
    render_buffered(&mut engine, bar - 1 - 2 * nudge_frames, |_| {});
    assert!(engine.track_positions()[0].armed);
    render_buffered(&mut engine, 1, |_| {});
    assert!(engine.track_positions()[0].synced);
    assert_eq!(engine.track_positions()[0].bpm_milli, effective);
    let b = engine.track_positions()[1];
    assert!(engine.cue(Deck::A));
    assert_eq!(engine.track_positions()[0].bpm_milli, 150_765);
    assert_eq!(engine.track_positions()[0].cursor, 721);
    assert_eq!(engine.track_positions()[1].source_frame(), b.source_frame());
}

#[test]
fn repitch_speedup_filters_frequencies_above_output_nyquist() {
    let mut engine = Engine::local(Grid::new(TIMING_RATE));
    assert!(engine.load(Deck::A, &mut vec![[0.0; 2]; 2000]));
    let mut high = (0..4096)
        .map(|frame| {
            [
                (frame as f32 * std::f32::consts::TAU * 0.30).sin() * 0.5,
                0.25,
            ]
        })
        .collect();
    assert!(engine.load(Deck::B, &mut high));
    engine.command(Command::SetGrid(Deck::A, 240_000, 128));
    engine.command(Command::SetGrid(Deck::B, 120_000, 128));
    engine.command(Command::Play(Deck::A));
    engine.command(Command::Arm(Deck::B));
    fader(&mut engine, Deck::B, Step::Up);
    render_buffered(&mut engine, 512, |_| {});
    close_frames(&render(&mut engine, 256), &[[0.0, 0.125]; 256], 0.001);
}

#[test]
fn nudging_across_unity_fades_the_speedup_filter_in_and_out() {
    let mut engine = Engine::local(Grid::new(TIMING_RATE));
    assert!(engine.load(Deck::A, &mut vec![[0.0; 2]; 4_000]));
    let mut high = (0..4_000)
        .map(|frame| {
            let tone = (f64::from(frame) * std::f64::consts::TAU * 0.46).cos() as f32 * 0.5;
            [tone, 0.0]
        })
        .collect();
    assert!(engine.load(Deck::B, &mut high));
    engine.command(Command::SetGrid(Deck::A, 120_000, 100));
    engine.command(Command::SetGrid(Deck::B, 120_000, 100));
    fader(&mut engine, Deck::B, Step::Up);
    engine.command(Command::Play(Deck::A));
    engine.command(Command::Arm(Deck::B));
    render_buffered(&mut engine, 500, |_| {});

    engine.command(Command::Nudge(Deck::B, true));
    close_frames(&render(&mut engine, 1), &[[0.25, 0.0]], 1e-6);
    render_buffered(&mut engine, TIMING_RATE as usize / 10 - 1, |_| {});

    assert_eq!(engine.track_positions()[1].bpm_milli, 120_000);
    close_frames(&render(&mut engine, 1), &[[0.0, 0.0]], 0.003);
    render_buffered(&mut engine, 64, |_| {});
    close_frames(&render(&mut engine, 1), &[[-0.25, 0.0]], 1e-6);

    engine.command(Command::Nudge(Deck::B, false));
    render_buffered(&mut engine, 100, |_| {});
    let slower_sample = (1921.0 * std::f64::consts::TAU * 0.46).cos() as f32 * 0.25;
    close_frames(&render(&mut engine, 1), &[[slower_sample, 0.0]], 1e-6);
}

#[test]
fn replacing_a_muted_reference_preserves_the_synced_deck_mid_track() {
    let rate = TIMING_RATE;
    let effective = 141_573;
    let native = 171_239;
    let mut engine = Engine::local(Grid::new(rate));
    assert!(engine.load(Deck::A, &mut vec![[0.2; 2]; 90_000]));
    assert!(engine.load(Deck::B, &mut vec![[0.4; 2]; 90_000]));
    engine.command(Command::SetGrid(Deck::A, effective, 211));
    engine.command(Command::SetGrid(Deck::B, native, 449));
    engine.command(Command::Play(Deck::A));
    // Arm after the cue, so the launch carries a fractional overshoot.
    render_buffered(&mut engine, 212, |_| {});
    engine.command(Command::Arm(Deck::B));
    fader(&mut engine, Deck::B, Step::Up);
    let bar = u64::from(rate) * 240_000;
    let at_bar = |bar_number: u64| 211 + (bar * bar_number).div_ceil(u64::from(effective)) as usize;
    render_buffered(&mut engine, at_bar(1) - 212 + 300, |_| {});
    fader(&mut engine, Deck::A, Step::Down);
    render_buffered(&mut engine, 300, |_| {});
    let before = engine.track_positions()[1];
    assert!(engine.track_positions()[0].playing);
    assert!(engine.load(Deck::A, &mut vec![[0.0; 2]; 90_000]));
    let after = engine.track_positions()[1];
    assert_eq!(before.source_frame(), after.source_frame());
    assert_eq!(after.bpm_milli, effective);
    assert!(after.reference);
    engine.command(Command::SetGrid(Deck::A, 133_123, 123));
    engine.command(Command::Arm(Deck::A));
    let mut frame = at_bar(1) + 600;
    render_buffered(&mut engine, at_bar(2) - frame, |sample| {
        assert!(
            (sample[0] - 0.2).abs() < 1e-6,
            "frame {frame}: expected 0.2, got {}",
            sample[0]
        );
        frame += 1;
    });
    assert!(engine.track_positions()[0].armed);
    render_buffered(&mut engine, 1, |_| {});
    assert!(engine.track_positions()[0].synced);
    assert_eq!(engine.track_positions()[0].bpm_milli, effective);
}

#[test]
fn metronome_follows_the_trusted_grid_after_seeking_late() {
    use breaking_hz::local::BeatGrid;

    let rate = 8_000;
    let bpm = 123_456;
    let anchor = rate as usize * 7;
    let grid = BeatGrid::new(rate, bpm, anchor);
    let mut engine = Engine::local(Grid::new(rate));
    let mut track = vec![[0.0; 2]; rate as usize * 50];
    for beat in 0..=78 {
        track[grid.frame_at_beat(beat) as usize][1] = 0.5;
    }
    assert!(engine.load(Deck::A, &mut track));
    engine.command(Command::SetGrid(Deck::A, bpm, anchor));
    engine.command(Command::Metronome(Some(Deck::A)));
    engine.command(Command::Play(Deck::A));
    assert!(
        render(&mut engine, anchor)
            .iter()
            .all(|sample| *sample == [0.0; 2])
    );

    let early = render(&mut engine, 4);
    assert_eq!(early[0], [0.0, 0.25]);
    assert!(early[1][0] > 0.05, "accent must start on the grid anchor");

    let late = grid.frame_at_beat(77) as usize;
    engine.command(Command::PrepTransport(Deck::A, Some(late - 9)));
    let click = render(&mut engine, 13);
    assert!(click[..9].iter().all(|sample| *sample == [0.0; 2]));
    assert_eq!(click[9][0], 0.0);
    assert!(
        click[9][1] > 0.04,
        "late beat must start at the click onset"
    );
    assert!(
        (0.04..0.06).contains(&click[10][0]),
        "late unaccented click: {click:?}"
    );

    engine.command(Command::Metronome(None));
    let next = grid.frame_at_beat(78) as usize;
    engine.command(Command::PrepTransport(Deck::A, Some(next - 2)));
    let click_off = render(&mut engine, 6);
    assert!(click_off.iter().all(|sample| sample[0] == 0.0));
    assert!(click_off[2][1] > 0.0);
}

#[test]
fn prep_fades_through_seek_and_pause_on_an_audible_deck() {
    let rate = 8_000;
    let mut engine = Engine::local(Grid::new(rate));
    let mut track = vec![[0.5; 2]; rate as usize * 2];
    track[rate as usize..].fill([-0.5; 2]);
    assert!(engine.load(Deck::A, &mut track));
    engine.command(Command::PrepTransport(Deck::A, None));
    engine.render_stereo(100, |_| {});
    assert_eq!(render(&mut engine, 1)[0], [0.25; 2]);

    engine.command(Command::PrepTransport(Deck::A, Some(rate as usize)));
    let seek = render(&mut engine, 41);
    assert_eq!(seek[0], [0.25; 2]);
    assert_eq!(seek[40], [-0.25; 2]);

    engine.command(Command::PrepTransport(Deck::A, None));
    let pause = render(&mut engine, 41);
    assert_eq!(pause[0], [-0.25; 2]);
    assert_eq!(pause[40], [0.0; 2]);
}
