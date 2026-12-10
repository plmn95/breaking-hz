use breaking_hz::demo;
use breaking_hz::engine::{BEATS, Command, Engine, Grid, Snapshot};

fn render(engine: &mut Engine, output: &mut Vec<f32>, until: usize, buffer: usize) {
    while output.len() < until {
        engine.render(buffer.min(until - output.len()), |sample| {
            output.push(sample)
        });
    }
}

fn transition(sample_rate: u32, buffer: usize, marked_downbeat: bool) {
    let grid = Grid::new(sample_rate);
    let downbeat = sample_rate as usize * 2;
    let (a, mut b) = demo::loops(sample_rate);
    if marked_downbeat {
        // Distinguish frame zero of B from the silent final frame of the roll.
        b[0] = 0.875;
    }
    let mut engine = Engine::new(grid, a.clone(), b.clone());
    let mut output = Vec::new();

    let fourth_beat = (sample_rate as usize * 3).div_ceil(2);
    render(&mut engine, &mut output, fourth_beat + 100, buffer);
    assert_eq!(output, a[..output.len()]);
    engine.command(Command::Capture {
        displayed_frame: engine.snapshot().played_frame(),
    });
    assert_eq!(engine.snapshot().capture, Some(3));

    render(&mut engine, &mut output, fourth_beat + 500, buffer);
    engine.command(Command::Halve);
    assert_eq!(engine.snapshot().division, 2);
    render(&mut engine, &mut output, fourth_beat + 1000, buffer);
    engine.command(Command::Halve);
    assert_eq!(engine.snapshot().division, 4);

    let quarter = (downbeat - fourth_beat).div_ceil(4);
    let queue_frame = fourth_beat + quarter + 1;
    render(&mut engine, &mut output, queue_frame, buffer);
    assert_eq!(output[fourth_beat + quarter], 0.0);
    engine.command(Command::Queue);
    assert!(engine.snapshot().queued);
    assert!(!engine.snapshot().bass);

    // Keep the callback schedule uninterrupted across the boundary.
    render(&mut engine, &mut output, downbeat * 2 + 123, buffer);
    assert!(engine.snapshot().bass);
    assert!(!engine.snapshot().queued);
    assert_eq!(output[downbeat - 1], 0.0);
    assert_eq!(&output[downbeat..downbeat * 2], b.as_slice());
    assert_eq!(&output[downbeat * 2..], &b[..123]);
    if marked_downbeat {
        assert_eq!(
            output.iter().position(|&sample| sample == b[0]),
            Some(downbeat)
        );
    }

    // Away from the short command and edge fades, all four slices restart
    // from the same snare source frame.
    for slice in 1..4 {
        let start = fourth_beat + ((downbeat - fourth_beat) * slice).div_ceil(4);
        assert_eq!(output[start + 400], a[fourth_beat + 400]);
    }
    assert_eq!(
        engine.snapshot(),
        Snapshot::decode(engine.snapshot().encode())
    );
}

#[test]
fn renders_the_demo_transition_across_rates_and_callback_sizes() {
    for rate in [44_100, 48_000, 48_001, 96_000] {
        for buffer in [1, 64, 257, 1024] {
            transition(rate, buffer, false);
            transition(rate, buffer, true);
        }
    }
}

#[test]
fn capture_keeps_the_beat_shown_when_the_key_was_pressed() {
    let grid = Grid::new(48_000);
    let mut engine = Engine::new(grid, vec![0.0; grid.bar()], vec![0.0; grid.bar()]);
    engine.render(grid.bar(), |_| {});
    let displayed_frame = engine.snapshot().played_frame();
    assert_eq!(displayed_frame, grid.bar() as u64 - 1);
    // The device has already begun the next bar when it receives the tap.
    engine.render(512, |_| {});
    engine.command(Command::Capture { displayed_frame });
    assert_eq!(engine.snapshot().capture, Some(3));
}

#[test]
fn a_tap_observed_on_a_downbeat_queues_the_following_bar() {
    let grid = Grid::new(8_000);
    let bar = grid.bar();
    let mut engine = Engine::new(grid, vec![0.25; bar], vec![0.5; bar]);
    let mut output = Vec::new();
    render(&mut engine, &mut output, bar, 257);
    engine.command(Command::Queue);
    render(&mut engine, &mut output, 2 * bar - 1, 257);
    engine.command(Command::Queue);
    engine.render(4, |sample| output.push(sample));
    assert_eq!(output[bar], 0.25);
    assert_eq!(&output[2 * bar - 1..], &[0.0, 0.5, 0.5, 0.5]);
}

#[test]
fn demo_loops_have_silent_edges_and_sound_in_every_beat() {
    for rate in [44_100, 48_001] {
        let grid = Grid::new(rate);
        let (a, b) = demo::loops(rate);
        for samples in [a, b] {
            assert_eq!(samples.len(), grid.bar());
            for beat in 0..BEATS {
                let samples = &samples[grid.beat_start(beat)..grid.beat_start(beat + 1)];
                assert_eq!(samples[0], 0.0);
                assert_eq!(samples[samples.len() - 1], 0.0);
                assert!(
                    samples
                        .iter()
                        .all(|sample| sample.is_finite() && sample.abs() <= 1.0)
                );
                assert!(samples.iter().any(|sample| sample.abs() > 0.1));
            }
        }
    }
}

#[test]
fn stopping_fades_then_outputs_silence() {
    let grid = Grid::new(48_000);
    let mut engine = Engine::new(grid, vec![0.5; grid.bar()], vec![0.5; grid.bar()]);
    engine.render(32, |_| {});
    engine.command(Command::Stop);
    let mut output = Vec::new();
    engine.render(256, |sample| output.push(sample));
    assert!(output[0] > 0.4);
    assert!(output.windows(2).all(|pair| pair[0] >= pair[1]));
    assert_eq!(output[255], 0.0);
    assert!(engine.snapshot().stopped);
}
