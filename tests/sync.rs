use breaking_hz::engine::{Command, Deck, Engine, Grid};
#[test]
fn sync_and_pause() {
    let mut engine = Engine::local(Grid::new(48000));
    for (deck, bpm, anchor) in [(Deck::A, 125910, 10336), (Deck::B, 125323, 580)] {
        assert!(engine.load(deck, &mut vec![[0.1; 2]; 480000]));
        engine.command(Command::SetGrid(deck, bpm, anchor));
        engine.command(Command::Toggle(deck));
        engine.render(5120, |_| {});
    }
    engine.command(Command::Sync(Deck::B));
    for _ in 0..300 {
        engine.render(1024, |_| {});
        let [a, b] = engine.track_positions();
        assert_eq!(a.bpm_milli, b.bpm_milli);
        let phase = ((a.source_frame() - 10336.) * 125910. - (b.source_frame() - 580.) * 125323.)
            / (48000. * 60000.);
        assert!((phase - phase.round()).abs() < 0.00001);
    }
    engine.command(Command::Toggle(Deck::A));
    let before = engine.track_positions();
    engine.render(5000, |_| {});
    let after = engine.track_positions();
    assert_eq!(before[0].cursor, after[0].cursor);
    assert!(after[1].cursor > before[1].cursor);
}

#[test]
fn queued_launch_respects_boundaries_and_cancellation() {
    use breaking_hz::local::LaunchTiming;
    for (timing, frames) in [(LaunchTiming::Beat, 24000), (LaunchTiming::Bar, 96000)] {
        for incoming in [Deck::A, Deck::B] {
            let reference = if incoming == Deck::A {
                Deck::B
            } else {
                Deck::A
            };
            let mut engine = Engine::local(Grid::new(48000));
            for (deck, bpm, anchor) in [(reference, 120000, 300), (incoming, 126000, 500)] {
                assert!(engine.load(deck, &mut vec![[0.1; 2]; 240000]));
                engine.command(Command::SetGrid(deck, bpm, anchor));
            }
            engine.command(Command::Play(reference));
            engine.command(Command::QueueDeck(incoming, timing));
            assert_eq!(engine.launch_wait(), 300);
            engine.command(Command::QueueDeck(incoming, timing));
            assert!(!engine.track_positions()[incoming as usize].armed);
            engine.render(300, |_| {});
            engine.command(Command::QueueDeck(incoming, timing));
            assert_eq!(engine.launch_wait(), frames);
            engine.render(frames as usize, |_| {});
            assert!(engine.track_positions()[incoming as usize].armed);
            engine.render(1, |_| {});
            let track = engine.track_positions()[incoming as usize];
            assert!(track.playing && track.synced);
            assert_eq!(track.bpm_milli, 120000);
            assert!((track.source_frame() - 500. - 120. / 126.).abs() < 0.004);
        }
    }
}

#[test]
fn beat_queue_carries_fractional_phase_across_buffers() {
    use breaking_hz::local::LaunchTiming;
    let mut engine = Engine::local(Grid::new(44100));
    for (deck, bpm) in [(Deck::A, 125910), (Deck::B, 125323)] {
        assert!(engine.load(deck, &mut vec![[0.1; 2]; 100000]));
        engine.command(Command::SetGrid(deck, bpm, 0));
    }
    engine.command(Command::Toggle(Deck::A));
    engine.command(Command::QueueDeck(Deck::B, LaunchTiming::Beat));
    let beat = 44100_u64 * 60000;
    let wait = beat.div_ceil(125910);
    assert_eq!(engine.launch_wait(), wait);
    engine.render(wait as usize - 7, |_| {});
    assert_eq!(engine.launch_wait(), 7);
    engine.render(512, |_| {});
    let [a, b] = engine.track_positions();
    assert!(a.playing && b.playing);
    let elapsed = (wait + 505) * 125910 - beat;
    assert!((b.source_frame() - elapsed as f64 / 125323.).abs() < 0.004);
}

#[test]
fn sync_after_end_survives_restart() {
    let mut engine = Engine::local(Grid::new(48000));
    for (deck, bpm) in [(Deck::A, 120000), (Deck::B, 126000)] {
        assert!(engine.load(deck, &mut vec![[0.1; 2]; 4800]));
        engine.command(Command::SetGrid(deck, bpm, 0));
    }
    engine.command(Command::Play(Deck::B));
    engine.render(4800, |_| {});
    assert!(!engine.track_positions()[1].playing);
    engine.command(Command::Sync(Deck::B));
    engine.command(Command::Toggle(Deck::B));
    engine.render(126, |_| {});
    let b = engine.track_positions()[1];
    assert_eq!(b.bpm_milli, 120000);
    assert_eq!(b.source_frame(), 120.);
}

#[test]
fn live_sync_follows_remaining_nudge() {
    let mut engine = Engine::local(Grid::new(48000));
    for deck in [Deck::A, Deck::B] {
        assert!(engine.load(deck, &mut vec![[0.1; 2]; 48000]));
        engine.command(Command::SetGrid(deck, 120000, 0));
        engine.command(Command::Play(deck));
    }
    engine.command(Command::Sync(Deck::A));
    engine.command(Command::Nudge(Deck::A, true));
    engine.render(1024, |_| {});
    engine.command(Command::Sync(Deck::B));
    engine.render(6000, |_| {});
    let [a, b] = engine.track_positions();
    assert_eq!(a.cursor, b.cursor);
}
