use breaking_hz::demo;
use breaking_hz::engine::{BEATS, ChannelStatus, Command, Deck, Engine, Grid, Snapshot, Step};

fn render(engine: &mut Engine, output: &mut Vec<f32>, until: usize, buffer: usize) {
    while output.len() < until {
        engine.render(buffer.min(until - output.len()), |sample| {
            output.push(sample)
        });
    }
}

#[track_caller]
fn assert_sample(frame: usize, actual: f32, expected: f32, rate: u32, buffer: usize) {
    assert!(
        actual == expected,
        "frame {frame} ({rate} Hz, buffer {buffer}): expected {expected:?}, actual {actual:?}, difference {difference:?}",
        difference = actual - expected
    );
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
    for _ in 0..10 {
        engine.command(Command::Fader(Deck::B, Step::Up));
    }

    let fourth_beat = (sample_rate as usize * 3).div_ceil(2);
    render(&mut engine, &mut output, fourth_beat + 100, buffer);
    for (frame, &mixed) in output.iter().enumerate() {
        assert_sample(frame, mixed, 0.5 * a[frame], sample_rate, buffer);
    }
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
    assert_sample(
        fourth_beat + quarter,
        output[fourth_beat + quarter],
        0.0,
        sample_rate,
        buffer,
    );
    let queue_frame = downbeat - if buffer == 1 { 1 } else { 17 };
    render(&mut engine, &mut output, queue_frame, buffer);
    engine.command(Command::Queue);
    assert!(engine.snapshot().queued);
    assert!(!engine.snapshot().bass);

    // Keep the callback schedule uninterrupted across the boundary.
    render(&mut engine, &mut output, downbeat * 9 + 123, buffer);
    assert!(engine.snapshot().bass);
    assert!(!engine.snapshot().queued);
    assert_eq!(engine.snapshot().capture, Some(3));
    assert_eq!(engine.snapshot().division, 4);
    assert_sample(downbeat - 1, output[downbeat - 1], 0.0, sample_rate, buffer);
    assert_sample(downbeat, output[downbeat], 0.5 * b[0], sample_rate, buffer);

    for (frame, &mixed) in output.iter().enumerate().skip(downbeat) {
        let phase = frame % downbeat;
        let roll = grid.roll_slice(phase, 3, 4);
        let beat = grid.beat(phase);
        let start = grid.beat_start(beat);
        let length = grid.beat_start(beat + 1) - start;
        let slice = (phase - start) * 4 / length;
        let slice_start = (length * slice).div_ceil(4);
        let slice_end = (length * (slice + 1)).div_ceil(4);
        let gain = grid.edge_gain(phase - start - slice_start, slice_end - slice_start);
        let expected = 0.5 * (a[roll.source_frame()] * gain + b[phase]);
        assert_sample(frame, mixed, expected, sample_rate, buffer);
        assert!(mixed.abs() <= 1.0);
    }

    // Away from the short command and edge fades, all four slices restart
    // from the same snare source frame.
    for slice in 1..4 {
        let start = fourth_beat + ((downbeat - fourth_beat) * slice).div_ceil(4);
        assert_sample(
            start + 400,
            output[start + 400],
            0.5 * a[fourth_beat + 400],
            sample_rate,
            buffer,
        );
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
    for _ in 0..10 {
        engine.command(Command::Fader(Deck::B, Step::Up));
    }
    render(&mut engine, &mut output, bar, 257);
    engine.command(Command::Queue);
    render(&mut engine, &mut output, 2 * bar - 1, 257);
    engine.command(Command::Queue);
    engine.render(4, |sample| output.push(sample));
    assert_sample(bar, output[bar], 0.125, 8_000, 257);
    let start = 2 * bar - 1;
    let expected = [0.125, 0.375, 0.375, 0.375];
    assert_eq!(output.len() - start, expected.len());
    for (offset, sample) in expected.into_iter().enumerate() {
        assert_sample(start + offset, output[start + offset], sample, 8_000, 4);
    }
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
    adjust(&mut engine, Command::Fader(Deck::B, Step::Up));
    engine.command(Command::Queue);
    engine.render(grid.bar() + 32, |_| {});
    engine.command(Command::Stop);
    let mut output = Vec::new();
    engine.render(256, |sample| output.push(sample));
    assert!(output[0] > 0.49);
    assert_eq!(engine.channel_status().map(|channel| channel.level), [0, 0]);
    assert!(output.windows(2).all(|pair| pair[0] >= pair[1]));
    assert_eq!(output[255], 0.0);
    assert!(engine.snapshot().stopped);
}

fn adjust(engine: &mut Engine, command: Command) {
    for _ in 0..12 {
        engine.command(command);
    }
}

fn last_sample(engine: &mut Engine, frames: usize) -> f32 {
    let mut last = 0.0;
    engine.render(frames, |sample| last = sample);
    last
}

#[test]
fn independent_faders_ramp_to_nominal_and_silence_with_live_meters() {
    let grid = Grid::new(8_000);
    let bar = grid.bar();
    let mut engine = Engine::new(grid, vec![0.4; bar], vec![0.8; bar]);
    engine.command(Command::Queue);
    assert_eq!(last_sample(&mut engine, bar + 21), 0.2);
    assert_eq!(engine.channel_status()[0].level, 40);
    assert_eq!(engine.channel_status()[1].level, 0);
    assert!(engine.snapshot().bass);

    adjust(&mut engine, Command::Fader(Deck::B, Step::Up));
    let first = last_sample(&mut engine, 1);
    assert!(first > 0.2 && first < 0.21);
    assert_eq!(last_sample(&mut engine, 200), 0.6);
    let channels = engine.channel_status();
    assert_eq!(
        channels[1],
        ChannelStatus {
            fader: 100,
            bass_eq: 100,
            fader_open: true,
            level: 80
        }
    );
    assert_eq!(
        ChannelStatus::decode_pair(ChannelStatus::encode_pair(channels)),
        channels
    );

    adjust(&mut engine, Command::Fader(Deck::A, Step::Down));
    let first = last_sample(&mut engine, 1);
    assert!(first < 0.6 && first > 0.59);
    assert!(engine.channel_status()[0].fader_open);
    assert_eq!(last_sample(&mut engine, 200), 0.4);
    assert_eq!(engine.channel_status()[0].fader, 0);
    assert!(!engine.channel_status()[0].fader_open);
    assert_eq!(engine.channel_status()[1].level, 80);
    adjust(&mut engine, Command::Fader(Deck::B, Step::Down));
    assert_eq!(last_sample(&mut engine, bar + 77), 0.0);
    assert_eq!(engine.channel_status().map(|channel| channel.level), [0, 0]);
    assert!(engine.snapshot().bass);
    assert!(engine.snapshot().played_frame() > 2 * bar as u64);
}

#[test]
fn bass_eq_attenuates_low_frequencies_independently_and_meters_the_result() {
    let rate = 8_000;
    let grid = Grid::new(rate);
    for frequency in [50.0, 2_000.0] {
        let tone: Vec<f32> = (0..grid.bar())
            .map(|frame| {
                0.5 * (std::f32::consts::TAU * frequency * frame as f32 / rate as f32).sin()
            })
            .collect();
        let mut engine = Engine::new(grid, tone.clone(), tone.clone());
        adjust(&mut engine, Command::Fader(Deck::B, Step::Up));
        engine.command(Command::Queue);
        engine.render(grid.bar() + 1_000, |_| {});
        let neutral = engine.channel_status();
        assert_eq!(neutral.map(|channel| channel.level), [50, 50]);

        for (deck, index) in [(Deck::A, 0), (Deck::B, 1)] {
            adjust(&mut engine, Command::BassEq(deck, Step::Down));
            engine.render(rate as usize, |_| {});
            let channels = engine.channel_status();
            let start = engine.snapshot().frame as usize;
            let mut energy = 0.0;
            let mut neutral_energy = 0.0;
            let mut frame = start;
            engine.render(160, |sample| {
                let dry = tone[frame % grid.bar()];
                let filtered = 2.0 * sample - dry;
                energy += filtered * filtered;
                neutral_energy += dry * dry;
                frame += 1;
            });
            assert_eq!(channels[index].bass_eq, 0);
            assert_eq!(channels[1 - index], neutral[1 - index]);
            if frequency == 50.0 {
                assert!(channels[index].level < 15);
                assert!(energy / neutral_energy < 0.08);
            } else {
                assert!(channels[index].level > 42);
                assert!(energy / neutral_energy > 0.75);
            }
            adjust(&mut engine, Command::BassEq(deck, Step::Up));
            engine.render(1_120, |_| {});
            assert_eq!(engine.channel_status(), neutral);
        }
    }
}

#[test]
fn muted_decks_resume_at_the_current_source_positions() {
    let grid = Grid::new(8_000);
    let bar = grid.bar();
    let a: Vec<_> = (0..bar).map(|phase| phase as f32 / bar as f32).collect();
    let b: Vec<_> = a.iter().map(|sample| -0.5 * sample).collect();
    let mut engine = Engine::new(grid, a.clone(), b.clone());

    adjust(&mut engine, Command::Fader(Deck::A, Step::Down));
    engine.command(Command::Queue);
    assert_eq!(last_sample(&mut engine, 2 * bar + 301), 0.0);

    adjust(&mut engine, Command::Fader(Deck::B, Step::Up));
    assert_eq!(last_sample(&mut engine, 200), 0.5 * b[500]);
    adjust(&mut engine, Command::Fader(Deck::B, Step::Down));
    adjust(&mut engine, Command::Fader(Deck::A, Step::Up));
    assert_eq!(last_sample(&mut engine, 200), 0.5 * a[700]);
}
