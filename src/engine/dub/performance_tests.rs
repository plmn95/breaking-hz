use super::*;

const BEAT: usize = 4000;

fn pair(mut signal: impl FnMut(usize, usize, usize) -> f32) -> Engine {
    let mut e = Engine::local(Grid::new(8000));
    for (i, deck) in [Deck::A, Deck::B].into_iter().enumerate() {
        let beat = [BEAT, 4800][i];
        let anchor = 1230 + i * 500;
        let mut pcm = vec![[0.; 2]; anchor];
        pcm.extend((0..beat * 28).map(|n| [signal(i, n, beat); 2]));
        assert!(e.load(deck, &mut pcm));
        e.command(Command::SetGrid(deck, [120000, 100000][i], anchor));
    }
    e.command(Command::Playground);
    e.command(Command::DubToggle);
    e
}

fn peak(e: &mut Engine, n: usize) -> f32 {
    let mut level = 0f32;
    e.render_stereo(n, |s| level = level.max(s[0].abs()));
    level
}

#[test]
fn keep_never_rephases_off_bar_or_loses_a_wrap() {
    for tap in [
        1,
        BEAT,
        BEAT + 1,
        4 * BEAT - 1,
        4 * BEAT,
        5 * BEAT - 1,
        5 * BEAT,
    ] {
        let mut e = pair(|_, n, _| (n as f32 * 0.53).sin() * 0.4);
        e.command(Command::Throw(Gesture::Scatter));
        peak(&mut e, tap);
        e.command(Command::Keep);
        assert_eq!(e.dub_info() >> 16 & 7, if tap <= BEAT { 4 } else { 5 });
        peak(&mut e, 5 * BEAT - tap);
        let d = e.dub.as_ref().unwrap();
        assert_eq!(d.launch, Some(1), "tap {tap}");
        let shape = d.shape;
        // The dry records and reverb keep evolving. Compare the sampler bus.
        let next_reply = |engine: &mut Engine| {
            engine.render_stereo(1, |_| {});
            engine.dub.as_ref().unwrap().reply
        };
        let first: Vec<_> = (0..4 * BEAT).map(|_| next_reply(&mut e)).collect();
        assert!(first.iter().any(|s| s[0].abs() > 0.01));
        let d = e.dub.as_ref().unwrap();
        assert_eq!((d.launch, d.shape), (Some(5), shape), "tap {tap}");
        for (i, s) in first.into_iter().enumerate() {
            assert_eq!(next_reply(&mut e), s, "tap {tap}, frame {i}");
        }
        e.command(Command::Keep);
        assert_eq!(e.dub_info() >> 16 & 7, 3);
    }
}

fn finish(incoming: usize, sustained: usize) -> Engine {
    // Drop at the midpoint on the destination's native timeline. Cut the
    // outgoing record just before the two repeats so they can be heard alone.
    let landing = if incoming == 1 { 8 } else { 20 };
    let mut e = pair(|i, n, beat| {
        let at = landing * beat;
        if i == incoming {
            if (at..at + sustained * beat / 4).contains(&n) {
                0.48 * (n as f32 * 0.047).sin()
            } else {
                0.
            }
        } else if n < at - beat / 2 {
            0.25 * (n as f32 * 0.41).sin()
        } else {
            0.
        }
    });
    if incoming == 0 {
        e.command(Command::Blend);
        e.command(Command::Blend);
        peak(&mut e, 12 * BEAT + 1);
    }
    e.command(Command::Blend);
    e.command(Command::Blend);
    e
}

#[test]
fn finish_uses_matched_incoming_audio_in_both_directions() {
    for dest in 0..2 {
        let mut e = finish(dest, 8);
        let d = e.dub.as_ref().unwrap();
        let at = d.impact.expect("missing Drop");
        assert_eq!(usize::from(d.blend.target_b), dest);
        let wait = at - d.frame - BEAT / 2;
        peak(&mut e, wait);
        let first = peak(&mut e, BEAT / 4);
        let second = peak(&mut e, BEAT / 4);
        assert!(first > second && second > 0.004, "pickup {first} {second}");
        peak(&mut e, 1);
        assert_eq!(e.channel_status()[dest].bass_eq, 100);
        peak(&mut e, 4 * BEAT);
        let d = e.dub.as_ref().unwrap();
        assert!(!d.blend.finish && d.ghost.len > 0);
        for duration in [0, 1] {
            let mut smooth = finish(dest, duration);
            assert!(smooth.dub.as_ref().unwrap().impact.is_none());
            peak(&mut smooth, wait + 100);
            // Exclude the resampling filter's pre-ringing at the onset.
            let gap = peak(&mut smooth, BEAT / 2 - 200);
            assert!(gap < 0.0001, "smooth {dest} {duration} gap {gap}");
        }
    }
}

#[test]
fn manual_gestures_take_priority_over_pickup() {
    let mut e = finish(1, 8);
    peak(&mut e, 7 * BEAT);
    e.command(Command::Throw(Gesture::Tape));
    e.command(Command::Keep);
    peak(&mut e, BEAT + 1);
    let d = e.dub.as_ref().unwrap();
    assert!(d.impact.is_none() && d.held && d.launch == Some(8));
    assert!(d.blend.bands[0] < 0.6);
    let mut e = finish(1, 8);
    peak(&mut e, 8 * BEAT - 1500);
    e.command(Command::Clear);
    peak(&mut e, 100);
    assert!(peak(&mut e, 1200) < 0.0001);
    let d = e.dub.as_ref().unwrap();
    assert!(!d.blend.finish && d.impact.is_none());
}

#[test]
fn smart_master_balances_only_hot_audio_and_bounds_overlap() {
    for enabled in [false, true] {
        for (levels, share, expected) in [
            ([0.6, 0.15], 0., if enabled { 0.631 } else { 1. }),
            ([0.6, 0.15], 1., 1.),
            ([0.4, 0.4], 0., 1.),
            ([0.4, 0.4], 0.5, if enabled { 0.79433 } else { 1. }),
            ([0.004, 0.004], 0.5, 1.),
        ] {
            let mut e = pair(|i, n, beat| {
                levels[i] * (std::f32::consts::TAU * 50. * (n % beat) as f32 / beat as f32).sin()
            });
            e.dub.as_mut().unwrap().blend.bands = [share; 3];
            if !enabled {
                e.command(Command::SmartMaster);
            }
            peak(&mut e, BEAT * 2);
            let dry = 0.77 * 0.55 * (levels[0] * (1. - share).sqrt() + levels[1] * share.sqrt());
            let ratio = peak(&mut e, BEAT) / dry;
            assert!(
                (ratio - expected).abs() < 0.01,
                "{enabled} {levels:?} {share}: {ratio}"
            );
            e.dub.as_mut().unwrap().blend.bands = [1.; 3];
            peak(&mut e, BEAT * 6);
            assert!(e.dub.as_ref().unwrap().master.snapshot().to_le_bytes()[7] == 0);
        }
    }
}

#[test]
fn meters_follow_trims_band_gains_and_pause() {
    let mut e = pair(|_, n, _| 0.4 * (n as f32 * 0.15).sin());
    let meters = |e: &Engine| {
        let panel = crate::Panel::default();
        e.publish(&panel);
        panel
            .meters
            .load(std::sync::atomic::Ordering::Acquire)
            .to_le_bytes()
    };
    peak(&mut e, BEAT);
    let a = meters(&e);
    assert!(a[..3].iter().all(|&x| x > 0) && a[6] > 0);
    assert_eq!(&a[3..6], &[0; 3]);
    e.dub.as_mut().unwrap().blend.bands = [1., 0., 1.];
    peak(&mut e, 3 * BEAT);
    let mix = meters(&e);
    assert!(mix[1] > 0 && mix[3] > 0 && mix[5] > 0);
    assert_eq!([mix[0], mix[2], mix[4]], [0; 3]);
    for _ in 0..10 {
        e.command(Command::Fader(Deck::A, Step::Down));
        e.command(Command::BassEq(Deck::B, Step::Down));
    }
    peak(&mut e, BEAT * 3);
    let trim = meters(&e);
    assert_eq!(&trim[..5], &[0; 5]);
    assert!(trim[5] > 0);
    e.command(Command::DubToggle);
    assert_eq!(meters(&e), [0; 8]);
}

#[test]
fn active_keep_prevents_drop_and_survives_finish() {
    let mut e = finish(1, 8);
    e.command(Command::Blend); // Cancel the scheduled finish.
    e.command(Command::Throw(Gesture::Scatter));
    e.command(Command::Keep);
    e.command(Command::Blend);
    e.command(Command::Blend);
    peak(&mut e, BEAT + 1);
    let d = e.dub.as_ref().unwrap();
    assert!(d.blend.finish && d.impact.is_none());
    let signature = (d.shape, d.trace);
    peak(&mut e, 11 * BEAT);
    let d = e.dub.as_ref().unwrap();
    assert!(d.held && !d.blend.finish && d.ghost.len > 0);
    assert_eq!((d.shape, d.trace), signature);
}

#[test]
fn master_counts_returns_and_preserves_peak_protection_in_bypass() {
    let mut m = master::Master::new(8000., [0.2; 2]);
    for _ in 0..8000 {
        m.process([0.6; 2], 2. * 0.3 * 0.3);
    }
    assert_eq!(m.snapshot().to_le_bytes()[7], 20);
    m.toggle(false);
    let mut previous = m.process([0.6; 2], 0.18)[0];
    for _ in 0..8000 {
        let x = m.process([0.6; 2], 0.18)[0];
        assert!((x - previous).abs() < 0.001);
        previous = x;
    }
    assert!((previous - 0.33).abs() < 0.001);
    assert!(m.process([4.; 2], 1.)[0] < 1.);
}

#[test]
fn paused_clear_forgets_pickup_before_resuming() {
    let mut e = finish(1, 8);
    peak(&mut e, 8 * BEAT - 1500);
    e.command(Command::DubToggle);
    peak(&mut e, 100);
    e.command(Command::Clear);
    e.command(Command::DubToggle);
    assert!(peak(&mut e, 1200) < 0.0001);
}

#[test]
fn keep_during_clear_latches_the_new_gesture() {
    let mut e = pair(|_, n, _| 0.3 * (n as f32 * 0.4).sin());
    peak(&mut e, BEAT / 2);
    e.command(Command::Clear);
    e.command(Command::Throw(Gesture::Scatter));
    e.command(Command::Keep);
    peak(&mut e, 6 * BEAT);
    let d = e.dub.as_ref().unwrap();
    assert!(d.held && d.launch.is_some());
}

#[test]
fn outgoing_rest_uses_an_earlier_slice_or_returns_to_smooth() {
    for sounding in [false, true] {
        let mut e = pair(|i, n, beat| {
            if (i == 1 && n >= 8 * beat)
                || (sounding && i == 0 && (7 * beat..7 * beat + beat / 5).contains(&n))
            {
                0.4 * (n as f32 * 0.047).sin()
            } else {
                0.
            }
        });
        e.command(Command::Blend);
        e.command(Command::Blend);
        assert!(e.dub.as_ref().unwrap().impact.is_some());
        peak(&mut e, 7 * BEAT + BEAT / 2);
        let first = peak(&mut e, BEAT / 4);
        let second = peak(&mut e, BEAT / 4 - 200);
        assert_eq!(first > 0.004 && second > 0.004, sounding);
        assert_eq!(e.dub.as_ref().unwrap().impact.is_some(), sounding);
    }
}

const BAR: usize = 4 * BEAT;

fn arrangement(incoming: usize, bars: usize, level: impl Fn(usize, usize) -> f32) -> Engine {
    stereo_pair(incoming, bars, |i, b, n| {
        level(i, b) * (0.047 * n as f32).sin()
    })
}

fn stereo_pair(
    incoming: usize,
    bars: usize,
    signal: impl Fn(usize, usize, usize) -> f32,
) -> Engine {
    let mut e = Engine::local(Grid::new(8000));
    for (i, deck) in [Deck::A, Deck::B].into_iter().enumerate() {
        let beat = [BEAT, 4800][i];
        let anchor = 500 + i * 137;
        let mut pcm = vec![[0.; 2]; anchor];
        for n in 0..bars * beat * 4 {
            let mut stereo = [0.; 2];
            stereo[i] = signal(usize::from(i == incoming), n / beat, n);
            pcm.push(stereo);
        }
        assert!(e.load(deck, &mut pcm));
        e.command(Command::SetGrid(deck, [120000, 100000][i], anchor));
    }
    e.command(Command::Playground);
    e.command(Command::DubToggle);
    if incoming == 0 {
        e.command(Command::Transition(Pace::Quick));
        peak(&mut e, BAR + 1);
    }
    e
}

#[test]
fn hold_and_replan_from_matched_positions() {
    for dest in 0..2 {
        let mut e = arrangement(dest, 14, |i, b| match i {
            1 if b >= 12 => 0.55,
            1 => 0.05,
            _ if b >= 32 => 0.11,
            _ => 0.4,
        });
        e.command(Command::Transition(Pace::Smart));
        let d = e.dub.as_ref().unwrap();
        let p = d.plan.unwrap();
        assert_eq!((p.reason, p.landing, p.exit), (1, 3 * BAR, 4 * BAR));
        assert_eq!(d.blend.target_b, dest == 1);
        assert!(d.impact.is_none());
        peak(&mut e, BAR);
        let d = e.dub.as_ref().unwrap();
        assert_eq!(d.plan.unwrap().landing, 3 * BAR);
        let balance = d.blend.bands;
        assert!((0.01..0.99).contains(&balance[2]));
        e.command(Command::Hold);
        let before = e.track_positions();
        peak(&mut e, 3 * BAR);
        assert_eq!(e.dub.as_ref().unwrap().blend.bands, balance);
        for (start, end) in before.iter().zip(e.track_positions()) {
            assert!(start.cursor < end.cursor);
        }
        e.command(Command::Transition(Pace::Smart));
        let p = e.dub.as_ref().unwrap().plan.unwrap();
        assert_eq!((p.reason, p.landing), (2, 8 * BAR));
        peak(&mut e, 5 * BAR + 1);
        let d = e.dub.as_ref().unwrap();
        assert_eq!(d.blend.bands, [dest as f32; 3]);
        assert!(d.plan.is_none() && d.ghost.len > 0);
    }
}

#[test]
fn deadlines_and_weak_evidence() {
    let mut e = arrangement(1, 35, |i, b| if i == 1 && b >= 80 { 0.6 } else { 0.1 });
    e.command(Command::Transition(Pace::Journey));
    let p = e.dub.as_ref().unwrap().plan.unwrap();
    assert_eq!((p.landing, p.exit), (20 * BAR, 21 * BAR));
    peak(&mut e, BAR + 300);
    e.command(Command::Transition(Pace::Smart));
    peak(&mut e, 100);
    e.command(Command::Transition(Pace::Quick));
    assert_eq!(e.dub.as_ref().unwrap().plan.unwrap().exit, 2 * BAR);
    peak(&mut e, BAR - 399);
    assert_eq!(e.dub.as_ref().unwrap().blend.bands, [1.; 3]);
    let mut e = arrangement(1, 10, |i, b| {
        if i == 1 && (b == 12 || b % 8 == 4) {
            0.7
        } else {
            0.15
        }
    });
    e.command(Command::Transition(Pace::Smart));
    let p = e.dub.as_ref().unwrap().plan.unwrap();
    assert_eq!((p.reason, p.exit), (0, 2 * BAR));
    peak(&mut e, 9 * BAR + 1000);
    e.command(Command::Transition(Pace::Journey));
    let p = e.dub.as_ref().unwrap().plan.unwrap();
    assert_eq!((p.reason, p.exit), (0, 10 * BAR - 1));
}

#[track_caller]
fn assert_stereo(actual: &[Stereo], expected: &[Stereo], start: usize, context: &str) {
    assert_eq!(actual.len(), expected.len(), "{context} frame count");
    for (i, (a, e)) in actual.iter().zip(expected).enumerate() {
        if a != e {
            let frame = start + i;
            let difference = [a[0] - e[0], a[1] - e[1]];
            panic!(
                "{context} frame {frame}, expected {e:?}, actual {a:?}, difference {difference:?}"
            );
        }
    }
}

#[test]
fn loop_repeats_stereo_output_and_returns_without_skipping() {
    for tap in [1, 2 * BAR - 1, 2 * BAR, 2 * BAR + 1] {
        let seam = if tap < 2 * BAR { 2 * BAR } else { 3 * BAR };
        let mut e = arrangement(1, 8, |i, b| if i == 1 && b >= 12 { 0.6 } else { 0.2 });
        e.command(Command::Transition(Pace::Smart));
        e.command(Command::Throw(Gesture::Scatter));
        e.command(Command::Keep);
        let mut live = Vec::new();
        e.render_stereo(tap, |s| live.push(s));
        e.command(Command::LoopMix);
        e.render_stereo(seam - tap, |s| live.push(s));
        let parked = e.local.as_ref().unwrap().positions();
        assert_eq!(e.dub.as_ref().unwrap().history.behind(), 2 * BAR);
        assert_eq!(e.track_positions()[0].cursor, 500 + seam - 2 * BAR);
        let mut replay = Vec::new();
        e.render_stereo(2 * BAR, |s| replay.push(s));
        assert_eq!(replay[0], live[seam - 1]);
        assert_stereo(
            &replay[64..],
            &live[seam - 2 * BAR + 64..],
            64,
            &format!("mix at {tap}"),
        );
        assert!(
            replay
                .iter()
                .any(|s| s[0].abs() > 0.001 && s[1].abs() > 0.001)
        );
        e.command(Command::LoopMix);
        e.command(Command::LoopMix);
        e.command(Command::Keep);
        e.command(Command::Steer(false));
        e.render_stereo(2 * BAR, |_| {});
        assert_eq!(
            e.track_positions().map(|p| p.cursor),
            parked.map(|p| p.cursor)
        );
        let d = e.dub.as_ref().unwrap();
        assert!(d.held && d.blend.target_b && !d.history.active());
        peak(&mut e, 1);
        assert_eq!(e.track_positions()[0].cursor, 500 + seam + 1);
    }
}

#[test]
fn isolated_hit_and_recurring_rests_leave_smooth_suggestion() {
    for isolated in [false, true] {
        let mut e = arrangement(1, 12, |i, b| {
            if isolated && i == 1 && b == 12 {
                0.8
            } else if !isolated && (b + i) % 4 == 0 {
                0.
            } else {
                0.12
            }
        });
        peak(&mut e, BAR + 100);
        let d = e.dub.as_ref().unwrap();
        assert_eq!(d.suggestion.unwrap().reason, 0);
        e.command(Command::Transition(Pace::Smart));
        assert_eq!(e.dub.as_ref().unwrap().plan.unwrap().reason, 0);
    }
}

#[test]
fn quick_at_last_sample_preserves_seam() {
    let mut e = pair(|i, _, _| if i == 0 { 0.6 } else { -0.6 });
    let mut previous = 0.;
    e.render_stereo(BAR - 1, |s| previous = s[0]);
    e.command(Command::Transition(Pace::Quick));
    e.render_stereo(2, |s| {
        assert!((s[0] - previous).abs() < 0.01);
        previous = s[0];
    });
    assert_eq!(e.dub.as_ref().unwrap().blend.bands, [1.; 3]);
    e.render_stereo(100, |s| previous = s[0]);
    assert!(previous < -0.2);
}

#[test]
fn smart_tracks_the_kick_pattern_through_an_isolated_hit() {
    for incoming in [true, false] {
        let mut e = pair(|deck, n, beat| {
            let b = n / beat;
            let pulse = if incoming {
                b >= 12 || b == 9
            } else {
                b < 12 || b == 14
            };
            if deck == usize::from(incoming) && pulse && n % beat < beat / 4 {
                0.6 * (0.055 * n as f32).sin()
            } else {
                0.
            }
        });
        e.command(Command::Transition(Pace::Smart));
        let p = e.dub.as_ref().unwrap().plan.unwrap();
        assert_eq!(
            (p.reason, p.landing),
            (if incoming { 1 } else { 2 }, 3 * BAR)
        );
    }
}

#[test]
fn smart_distinguishes_a_new_backbeat_from_a_single_accent() {
    for sustained in [false, true] {
        let mut e = pair(|deck, n, beat| {
            let b = n / beat;
            let accent = b == 9 || (sustained && b >= 12 && b % 2 == 1);
            if deck == 1 && accent && n % beat < beat / 4 {
                0.6 * (2.43 * n as f32).sin()
            } else {
                0.
            }
        });
        e.command(Command::Transition(Pace::Smart));
        let p = e.dub.as_ref().unwrap().plan.unwrap();
        if sustained {
            assert_eq!((p.reason, p.landing), (4, 3 * BAR));
        } else {
            assert_eq!(p.reason, 0);
        }
    }
}

#[test]
fn smooth_mid_bar_request_trades_bass_on_a_downbeat() {
    let mut e = pair(|_, _, _| 0.2);
    peak(&mut e, BEAT);
    e.command(Command::Transition(Pace::Smart));
    let p = e.dub.as_ref().unwrap().plan.unwrap();
    assert_eq!((p.landing, p.exit), (BAR, 2 * BAR));
    peak(&mut e, 3 * BEAT);
    let balance = e.dub.as_ref().unwrap().blend.bands[0];
    assert!((0.49..0.51).contains(&balance), "B bass share {balance}");
}

#[test]
fn pausing_across_a_seam_fades_once_and_resumes_smoothly() {
    for lead in [1, 32, 63] {
        let mut e = pair(|_, _, _| 0.6);
        e.command(Command::LoopMix);
        peak(&mut e, 2 * BAR - lead);
        e.command(Command::DubToggle);
        let mut last = 0.;
        e.render_stereo(lead, |s| last = s[0]);
        e.render_stereo(1, |s| {
            assert!(
                (s[0] - last).abs() < 0.01,
                "pause {lead} frames before seam, {last} to {}",
                s[0]
            );
        });
        peak(&mut e, 64);
        assert!(e.dub.as_ref().unwrap().history.active());
        e.command(Command::DubToggle);
        e.command(Command::LoopMix);
        let left = e.dub.as_ref().unwrap().history.behind();
        e.render_stereo(left, |s| last = s[0]);
        e.render_stereo(64, |s| {
            assert!(
                (s[0] - last).abs() < 0.02,
                "release after {lead}, {last} to {}",
                s[0]
            );
            last = s[0];
        });
        assert!(last > 0.2);
    }
}

#[test]
fn reversing_a_hold_keeps_the_fading_echo_on_its_source() {
    let first = |reverse| {
        let mut e = arrangement(1, 6, |_, _| 0.5);
        e.command(Command::Transition(Pace::Smart));
        peak(&mut e, 3 * BEAT + BEAT / 4);
        assert!(e.dub.as_ref().unwrap().throw_level > 0.5);
        e.command(Command::Hold);
        if reverse {
            e.command(Command::Steer(false));
        }
        let mut first = [0.; 2];
        e.render_stereo(1, |s| first = s);
        first
    };
    assert_eq!(first(true), first(false));
}

#[test]
fn clearing_a_paused_loop_never_replays_a_stale_sample() {
    let mut e = pair(|_, _, _| 0.6);
    e.command(Command::LoopMix);
    peak(&mut e, 2 * BAR + BEAT);
    e.command(Command::DubToggle);
    peak(&mut e, 100);
    assert_eq!(peak(&mut e, 1), 0.);
    e.command(Command::Clear);
    e.command(Command::DubToggle);
    let first = peak(&mut e, 1);
    assert!(first < 0.01, "resume peak {first}");
    assert!(peak(&mut e, 100) > 0.2);
}

#[test]
fn last_instant_quick_stays_smooth_through_track_end() {
    for remaining in [1, 16, 72] {
        let mut e = pair(|i, _, _| if i == 0 { 0.6 } else { -0.6 });
        e.dub.as_mut().unwrap().end = BAR + remaining;
        let mut previous = 0.;
        e.render_stereo(BAR - 1, |s| previous = s[0]);
        e.command(Command::Transition(Pace::Quick));
        e.render_stereo(remaining + 4, |s| {
            assert!(
                (s[0] - previous).abs() < 0.03,
                "{remaining} frames left: {previous} to {}",
                s[0]
            );
            previous = s[0];
        });
        assert_eq!(previous, 0.);
    }
}

#[test]
fn ghost_needs_a_full_outgoing_beat() {
    for lead in [1, 3 * BEAT] {
        let mut e = pair(|_, n, _| (n as f32 * 0.08).sin() * 0.5);
        peak(&mut e, BAR - lead);
        e.command(Command::Transition(Pace::Quick));
        peak(&mut e, lead + 1);
        e.command(Command::Throw(Gesture::Ghost));
        let d = e.dub.as_ref().unwrap();
        assert_eq!(d.ghost_missing, lead == 1, "lead {lead}");
        assert_eq!(d.ghost.len, if lead == 1 { 0 } else { BEAT });
    }
}

#[test]
fn rounded_frame_counts_do_not_add_a_beat_to_the_countdown() {
    let beat = 48000. * 60000. / 125323.;
    assert_eq!(beats_left(1654605, beat), 72);
    assert_eq!(beats_left(183845, beat), 8);
    assert_eq!(beats_left(1, beat), 1);
    assert_eq!(beats_left(0, beat), 0);
}

#[test]
fn journey_keeps_a_split_groove_even_without_a_detected_change() {
    for dest in 0..2 {
        let mut e = arrangement(dest, 40, |_, _| 0.3);
        e.command(Command::Transition(Pace::Journey));
        peak(&mut e, 3 * BAR);
        let d = e.dub.as_ref().unwrap();
        let split = d.blend.bands;
        let [bass, mid, high] = split.map(|v| if dest == 1 { v } else { 1. - v });
        assert!(
            bass == 0. && (0.1..0.45).contains(&mid) && high > 0.6,
            "groove {split:?}"
        );
        peak(&mut e, 5 * BAR);
        assert_eq!(e.dub.as_ref().unwrap().blend.bands, split);
        peak(&mut e, 7 * BAR);
        assert!(e.dub.as_ref().unwrap().blend.finish);
        peak(&mut e, BAR + 1);
        assert_eq!(e.dub.as_ref().unwrap().blend.bands, [dest as f32; 3]);
    }
}

#[test]
fn journey_uses_an_early_bass_change_without_ending_the_mix() {
    let mut e = arrangement(1, 25, |i, b| if i == 0 && b >= 28 { 0.05 } else { 0.4 });
    e.command(Command::Transition(Pace::Journey));
    peak(&mut e, 8 * BAR);
    let [low, mid, high] = e.dub.as_ref().unwrap().blend.bands;
    assert!(
        low == 1. && mid < 0.5 && high > 0.6,
        "bass {low} mid {mid} high {high}"
    );
    e.command(Command::Hold);
    peak(&mut e, 9 * BAR);
    assert_eq!(e.dub.as_ref().unwrap().blend.bands, [low, mid, high]);
    e.command(Command::Steer(false));
    e.command(Command::Transition(Pace::Smart));
    peak(&mut e, 4 * BAR);
    assert_eq!(e.dub.as_ref().unwrap().blend.bands, [0.; 3]);
}

#[test]
fn enter_repeats_do_not_rush_or_reverse_the_handoff() {
    let mut e = arrangement(1, 30, |_, _| 0.3);
    for _ in 0..32 {
        e.command(Command::Transition(Pace::Smart));
        peak(&mut e, BEAT / 2);
    }
    assert_eq!(e.dub.as_ref().unwrap().blend.bands, [1.; 3]);
    peak(&mut e, 2 * BEAT);
    e.command(Command::Transition(Pace::Smart));
    peak(&mut e, 2 * BAR + 1);
    assert_eq!(e.dub.as_ref().unwrap().blend.bands, [0.; 3]);
    e.command(Command::Transition(Pace::Journey));
    e.command(Command::Transition(Pace::Smart));
    peak(&mut e, 2 * BAR);
    assert!(e.dub.as_ref().unwrap().blend.finish);
    e.command(Command::Transition(Pace::Quick));
    peak(&mut e, BAR);
    assert_eq!(e.dub.as_ref().unwrap().blend.bands, [1.; 3]);
}

#[test]
fn journey_trades_bass_when_the_kick_recedes_before_a_brighter_change() {
    let mut e = Engine::local(Grid::new(8000));
    for (i, deck) in [Deck::A, Deck::B].into_iter().enumerate() {
        let mut pcm = (0..24 * BAR)
            .map(|n| {
                let bass = if i == 0 && n >= 7 * BAR { 0.12 } else { 0.3 };
                let hats = if i == 1 && n >= 8 * BAR { 0.6 } else { 0. };
                [bass * (n as f32 * 0.045).sin() + hats * (n as f32 * 2.37).sin(); 2]
            })
            .collect();
        assert!(e.load(deck, &mut pcm));
        e.command(Command::SetGrid(deck, 120000, 0));
    }
    e.command(Command::Playground);
    e.command(Command::Transition(Pace::Journey));
    e.command(Command::DubToggle);
    peak(&mut e, 7 * BAR + BEAT);
    assert_eq!(e.dub.as_ref().unwrap().blend.bands[0], 1.);
}

#[test]
fn automatic_echo_answers_the_outgoing_mids_and_leaves_quick_dry() {
    for pace in [Pace::Journey, Pace::Smart, Pace::Quick] {
        let play = |bypass: bool| {
            let mut e = pair(|i, n, beat| {
                let b = n / beat;
                if i == 0 && (b == 3 || b == 19) && n % beat < beat / 3 {
                    0.38 * (n as f32 * 0.49).sin()
                } else {
                    0.
                }
            });
            if bypass {
                e.command(Command::AutoEcho);
            }
            e.command(Command::Transition(pace));
            let mut reply = 0f32;
            for b in 0..24 {
                peak(&mut e, BEAT * 3 / 4);
                let tail = peak(&mut e, BEAT / 4);
                if b == 3 || b == 19 {
                    reply = reply.max(tail);
                }
            }
            reply
        };
        let (wet, dry) = (play(false), play(true));
        assert!(dry < 0.0001, "dry {dry}");
        if pace == Pace::Quick {
            assert_eq!(wet, dry);
        } else {
            assert!(wet > 0.01, "echo peak {wet}");
        }
    }
}

#[test]
fn journey_answers_in_bars_without_switching_the_kick_back() {
    for dest in 0..2 {
        let start = usize::from(dest == 0);
        let mut e = arrangement(dest, 25, |i, b| if i == 0 && b >= 28 { 0.05 } else { 0.4 });
        e.command(Command::Transition(Pace::Journey));
        peak(&mut e, (8 - start) * BAR + BEAT);
        for answer in [true, false, true, false] {
            let [low, mid, high] = e.dub.as_ref().unwrap().blend.bands;
            let share = if dest == 1 { mid } else { 1. - mid };
            assert_eq!(low, dest as f32);
            assert!((high - dest as f32).abs() < 0.4);
            assert!(
                if answer { share > 0.85 } else { share < 0.4 },
                "answer {answer} mid {mid}"
            );
            peak(&mut e, BAR);
        }
        peak(&mut e, 6 * BAR);
        assert_eq!(e.dub.as_ref().unwrap().blend.bands, [dest as f32; 3]);
    }
}

#[test]
fn muted_outgoing_deck_cannot_feed_the_automatic_echo() {
    let mut e = pair(|i, n, _| {
        if i == 0 {
            0.5 * (n as f32 * 0.45).sin()
        } else {
            0.
        }
    });
    for _ in 0..10 {
        e.command(Command::Fader(Deck::A, Step::Down));
    }
    peak(&mut e, BEAT);
    e.command(Command::Transition(Pace::Journey));
    e.render_stereo(25 * BEAT, |frame| assert_eq!(frame, [0.; 2]));
}

#[test]
fn kept_sampler_owns_the_send_through_the_bass_change() {
    let render = |bypass: bool| {
        let mut e = pair(|_, n, _| 0.3 * (n as f32 * 0.41).sin());
        if bypass {
            e.command(Command::AutoEcho);
        }
        e.command(Command::Transition(Pace::Smart));
        e.command(Command::Throw(Gesture::Tape));
        e.command(Command::Keep);
        let mut audio = Vec::new();
        e.render_stereo(9 * BEAT, |frame| audio.push(frame));
        assert!(e.dub.as_ref().unwrap().held);
        audio
    };
    assert_stereo(&render(false), &render(true), 0, "kept sampler");
}

#[test]
fn trades_reverse_mid_ramp_without_moving_bass_destination_or_transport() {
    for (band, key) in [(1, Command::TradeMids), (2, Command::TradeHighs)] {
        for dest in 0..2 {
            let omega = if band == 1 { 0.53 } else { 2.15 };
            let mut e = stereo_pair(dest, 5, |_, _, n| 0.45 * (omega * n as f32).sin());
            e.command(Command::AutoEcho);
            let start = e.dub.as_ref().unwrap().frame;
            let solo = (1 - dest) as f32;
            e.command(key);
            peak(&mut e, 40);
            let partial = e.dub.as_ref().unwrap().blend.bands[band];
            assert!((partial - solo).abs() < 0.2 && partial != solo);
            e.command(key);
            peak(&mut e, 1);
            assert_eq!(e.dub.as_ref().unwrap().blend.bands[band], partial);
            peak(&mut e, 160);
            let target = [0.1, 0.9];
            assert_eq!(e.dub.as_ref().unwrap().blend.bands[band], target[1 - dest]);
            let power = |e: &mut Engine| {
                let mut sum = 0.;
                e.render_stereo(1000, |s| sum += s[dest].powi(2));
                sum
            };
            let before = power(&mut e);
            e.command(key);
            peak(&mut e, 161);
            let after = power(&mut e);
            assert!(
                after > 6. * before && before > 0.,
                "band {band} deck {dest}: {before} -> {after}"
            );
            peak(&mut e, BAR);
            let d = e.dub.as_ref().unwrap();
            let mut expected = [solo; 3];
            expected[band] = target[dest];
            assert_eq!(d.blend.bands, expected);
            assert!(d.blend.open && !d.blend.finish && d.plan.is_none());
            assert_eq!(d.blend.target_b, dest == 1);
            assert_eq!(d.frame, start + 2362 + BAR);
            let pos = e.track_positions();
            assert_eq!(pos[0].cursor, 500 + d.frame);
            assert_eq!(pos[1].cursor, 637 + d.frame * 6 / 5);
        }
    }
}

#[test]
fn trades_measure_the_next_matched_beat_and_obey_trims() {
    let mut e = pair(|i, n, beat| {
        if i == 0 || (n >= 6 * beat && n < 6 * beat + 300) {
            0.4 * (n as f32 * 0.53).sin()
        } else {
            0.
        }
    });
    peak(&mut e, 4 * BEAT);
    e.command(Command::TradeMids);
    assert!(!e.dub.as_ref().unwrap().blend.open);
    peak(&mut e, BEAT + 200);
    e.dub.as_mut().unwrap().trims[2] = 0;
    e.command(Command::TradeHighs);
    assert!(!e.dub.as_ref().unwrap().blend.open);
    e.dub.as_mut().unwrap().trims[2] = 100;
    e.command(Command::TradeHighs);
    peak(&mut e, 161);
    assert_eq!(e.dub.as_ref().unwrap().blend.bands, [0., 0., 0.9]);
}

#[test]
fn trade_tape_favors_space_and_yields_to_manual_replies() {
    let tail = |dense: bool, bypass: bool, manual: bool| {
        let mut e = pair(|i, n, beat| {
            if n < beat / 4 || (i == 1 && dense && n < beat / 2) {
                (n as f32 * 0.52).sin() * if i == 0 || dense { 0.4 } else { 0.06 }
            } else {
                0.
            }
        });
        if bypass {
            e.command(Command::AutoEcho);
        }
        if manual {
            e.command(Command::Throw(Gesture::Scatter));
        }
        for _ in 0..31 {
            e.command(Command::TradeMids);
            peak(&mut e, 10);
        }
        if let Some(send) = &e.dub.as_ref().unwrap().trade_send {
            assert_eq!(send.start, 0);
        }
        // Measure the main three-quarter-beat tape return after both dry hits.
        peak(&mut e, 3 * BEAT / 4 - 310);
        peak(&mut e, BEAT / 4)
    };
    let sparse = tail(false, false, false);
    let dense = tail(true, false, false);
    assert!(
        sparse > dense * 2. && dense > 0.001,
        "sparse {sparse} dense {dense}"
    );
    assert!(tail(false, true, false) < 0.0001);
    assert!(tail(false, false, true) < 0.0001);
}

#[test]
fn trade_loop_replays_the_exchange_and_releases_to_smart() {
    let mut e = stereo_pair(1, 6, |_, _, n| 0.4 * (1.3 * n as f32).sin());
    let mut live = Vec::new();
    for command in [
        Command::TradeHighs,
        Command::TradeMids,
        Command::TradeMids,
        Command::LoopMix,
    ] {
        e.command(command);
        e.render_stereo(2 * BEAT, |s| live.push(s));
    }
    assert!(e.dub.as_ref().unwrap().history.active());
    e.command(Command::TradeMids);
    e.command(Command::Transition(Pace::Smart));
    let mut frame = 0;
    e.render_stereo(2 * BAR, |s| {
        if frame >= 64 {
            assert_eq!(s, live[frame], "first difference at frame {frame}");
        }
        frame += 1;
    });
    let d = e.dub.as_ref().unwrap();
    assert_eq!(d.frame, 2 * BAR);
    assert!(d.plan.is_some_and(|p| p.pace == Pace::Smart));
    assert_eq!(d.blend.bands, [0., 0.1, 0.9]);
}

#[test]
fn arming_the_loop_preserves_trade_taps_in_the_same_audio_buffer() {
    for elapsed in [0, 40, 100] {
        let mut e = stereo_pair(1, 5, |_, _, n| 0.4 * (1.3 * n as f32).sin());
        e.command(Command::TradeHighs);
        e.command(Command::TradeMids);
        peak(&mut e, elapsed);
        e.command(Command::LoopMix);
        peak(&mut e, 161 - elapsed);
        let b = &e.dub.as_ref().unwrap().blend;
        assert_eq!(b.bands, [0., 0.9, 0.9], "loop armed after {elapsed} frames");
        assert_eq!((b.bias, b.high), (0.9, 0.9));
        peak(&mut e, 2 * BAR - 161);
        assert!(e.dub.as_ref().unwrap().history.active());
    }
}

#[test]
fn a_hit_before_the_cursor_does_not_authorize_a_silent_trade() {
    let mut e = stereo_pair(1, 5, |i, _, n| {
        let gain = if i == 0 {
            0.1
        } else if (4803..4823).contains(&n) {
            0.8
        } else {
            0.
        };
        gain * (2.15 * n as f32).sin()
    });
    peak(&mut e, 4032);
    e.command(Command::TradeHighs);
    peak(&mut e, 161);
    let d = e.dub.as_ref().unwrap();
    assert_eq!(d.blend.bands, [0.; 3]);
    assert!(!d.blend.open);
}

#[test]
fn trade_echo_checks_the_receiving_band_when_the_tape_repeats() {
    let send = |busy_on_reply| {
        let mut e = stereo_pair(1, 5, |i, _, n| {
            let gain = if i == 0 {
                0.2
            } else if n < 4800 && n / 1200 == if busy_on_reply { 3 } else { 1 } {
                0.45
            } else {
                0.
            };
            gain * (0.53 * (n % 1200) as f32).sin()
        });
        e.command(Command::TradeMids);
        e.dub.as_ref().unwrap().trade_send.as_ref().unwrap().level
    };
    let gap = send(false);
    let busy = send(true);
    assert!(
        gap > busy * 1.25,
        "same beat energy, gap {gap}, busy {busy}"
    );
}
