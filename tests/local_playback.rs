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
    engine.command(Command::SetGrid(Deck::B, 100_000, 100));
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
    assert_eq!(render(&mut engine, 3), b_only[cursor..cursor + 3]);

    assert!(engine.load(Deck::A, &mut c));
    assert_eq!(c.len(), DEVICE as usize * 5, "old A buffer returned");
    assert_eq!(engine.track_positions()[0].cursor, 0);
    assert_eq!(engine.channel_status()[0].fader, 0);
    assert_eq!(render(&mut engine, 3), b_only[cursor + 3..cursor + 6]);

    engine.command(Command::SetGrid(Deck::A, 135_000, 73));
    engine.command(Command::Arm(Deck::A));
    fader(&mut engine, Deck::A, Step::Up);
    let b_bar = 100 + DEVICE as usize * 24 / 10;
    let cursor = engine.track_positions()[1].cursor;
    engine.render_stereo(b_bar - cursor - 2, |_| {});
    assert_eq!(render(&mut engine, 2), b_only[b_bar - 2..b_bar]);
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
    assert_eq!(render(&mut engine, 3), b_only[cursor..cursor + 3]);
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
    engine.command(Command::Play(Deck::A));
    fader(&mut engine, Deck::A, Step::Down);
    engine.render_stereo(1200, |_| {});
    assert!(!engine.channel_status()[0].fader_open);
    engine.command(Command::Arm(Deck::B));
    assert!(!engine.cue(Deck::A));
    assert!(engine.track_positions()[0].playing);
    assert!(engine.track_positions()[1].armed);
    engine.render_stereo(grid.bar() - 1199, |_| {});
    assert!(engine.track_positions()[1].playing);
    assert!(engine.cue(Deck::A));
}
