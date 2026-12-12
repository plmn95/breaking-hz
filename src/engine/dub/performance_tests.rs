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
        m.process([0.6; 2], 2. * 0.3 * 0.3, 1.);
    }
    assert_eq!(m.snapshot().to_le_bytes()[7], 20);
    m.toggle(false);
    let mut previous = m.process([0.6; 2], 0.18, 1.)[0];
    for _ in 0..8000 {
        let x = m.process([0.6; 2], 0.18, 1.)[0];
        assert!((x - previous).abs() < 0.001);
        previous = x;
    }
    assert!((previous - 0.33).abs() < 0.001);
    assert!(m.process([4.; 2], 1., 1.)[0] < 1.);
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

fn gap_pair(dest: usize, theft: bool) -> Engine {
    let landing = if dest == 1 { 8 } else { 20 };
    let mut e = pair(|i, n, beat| {
        let low = 0.32 * (n as f32 * 0.058).sin();
        let top = 0.22 * (n as f32 * 2.1).sin();
        if i != dest {
            let accent = ((landing - 2) * beat..(landing - 2) * beat + beat / 4).contains(&n);
            return top * if accent { 1.8 } else { 0.25 };
        }
        if (landing * beat + 3 * beat / 2..(landing + 2) * beat).contains(&n) {
            if theft { low } else { 0. }
        } else {
            low + top
        }
    });
    if dest == 0 {
        e.command(Command::Blend);
        e.command(Command::Blend);
        peak(&mut e, 12 * BEAT + 1);
    }
    e.command(Command::Blend);
    e.command(Command::Blend);
    e
}

#[test]
fn gap_answers_use_matched_accent_and_different_rendered_rhythms() {
    for dest in 0..2 {
        for theft in [false, true] {
            let mut wet = gap_pair(dest, theft);
            let mut dry = gap_pair(dest, theft);
            dry.dub.as_mut().unwrap().discard_auto();
            let d = wet.dub.as_ref().unwrap();
            let p = d.plan.as_ref().unwrap();
            assert_eq!(
                p.figure,
                if theft {
                    Figure::Theft(3)
                } else {
                    Figure::Exchange(3)
                }
            );
            let p_figure = p.figure;
            let wait = p.at - d.frame;
            let render = |e: &mut Engine| {
                peak(e, wait);
                let mut samples = Vec::new();
                e.render_stereo(BEAT, |s| samples.push(s[0]));
                samples
            };
            let (a, b) = (render(&mut wet), render(&mut dry));
            let delta = |i: usize| {
                (i * BEAT / 8..(i + 1) * BEAT / 8)
                    .map(|j| (a[j] - b[j]).abs())
                    .fold(0., f32::max)
            };
            assert!(delta(0) > 0.025);
            assert_eq!(delta(1) > delta(3), !theft);
            // Both answers now send to tape. Only the return should
            // remain at the dotted eighth, after the direct taps end.
            let late = 6 * BEAT / 8;
            let (pos, gain) = p_figure.slice(1.5 + late as f64 / BEAT as f64);
            assert!(pos.is_finite() && gain == 0.);
            assert!(
                delta(6) > 0.02,
                "echo peak {} for {p_figure:?} into {dest}",
                delta(6)
            );
        }
    }
}

#[test]
fn automatic_catch_keeps_offset_across_wrap_and_late_recall() {
    for tap in [19 * BEAT / 2, 12 * BEAT - 1, 12 * BEAT, 12 * BEAT + 1] {
        let mut e = gap_pair(1, true);
        peak(&mut e, 8 * BEAT);
        let mut first = Vec::new();
        for n in 8 * BEAT..17 * BEAT {
            if n == tap {
                e.command(Command::Keep);
            }
            e.render_stereo(1, |_| {});
            let reply = e.dub.as_ref().unwrap().reply;
            let start = if tap > 12 * BEAT { 13 } else { 12 };
            if n < 12 * BEAT {
                first.push(reply);
            } else if n >= start * BEAT && n < (start + 4) * BEAT {
                assert_eq!(reply, first[n - start * BEAT]);
            }
        }
        assert!(first.iter().any(|s| s[0].abs() > 0.05));
        e.command(Command::Keep);
        assert_eq!(e.dub_info() >> 16 & 7, 3);
        e.command(Command::Throw(Gesture::Scatter));
        peak(&mut e, BEAT + 1);
        let d = e.dub.as_ref().unwrap();
        assert!(d.figure.is_none() && d.launch.is_some() && d.kind == Gesture::Scatter);
    }
}

#[test]
fn automatic_answer_forgets_cancelled_muted_and_expired_material() {
    for action in [
        Command::Clear,
        Command::Blend,
        Command::Throw(Gesture::Tape),
    ] {
        let mut e = gap_pair(1, false);
        peak(&mut e, 7 * BEAT);
        e.command(action);
        peak(&mut e, 3 * BEAT);
        let d = e.dub.as_ref().unwrap();
        assert!(d.plan.is_none() && d.figure.is_none());
    }
    let mut e = gap_pair(1, true);
    e.dub.as_mut().unwrap().trims[0] = 0;
    peak(&mut e, 10 * BEAT);
    e.command(Command::Keep);
    assert_eq!(e.dub_info() >> 16 & 7, 6);
    let mut e = gap_pair(1, false);
    peak(&mut e, 20 * BEAT + 1);
    e.command(Command::Keep);
    let d = e.dub.as_ref().unwrap();
    assert!(d.empty && d.figure.is_none() && d.ghost.len > 0);
}

#[test]
fn second_finish_retires_only_uncaught_auto_and_respects_manual_recall() {
    for caught in [false, true] {
        let mut e = gap_pair(1, false);
        peak(&mut e, 10 * BEAT);
        if caught {
            e.command(Command::Keep);
        }
        peak(&mut e, 2 * BEAT + 1);
        e.command(Command::Blend);
        e.command(Command::Blend);
        let d = e.dub.as_ref().unwrap();
        assert_eq!(d.figure.is_some(), caught);
        assert!(d.blend.finish && !d.auto_finish);
    }
    let mut e = gap_pair(1, true);
    e.command(Command::Blend);
    e.command(Command::Throw(Gesture::Bloom));
    e.command(Command::Keep);
    peak(&mut e, BEAT + 1);
    e.command(Command::Keep);
    e.command(Command::Blend);
    e.command(Command::Blend);
    let d = e.dub.as_ref().unwrap();
    assert!(d.blend.finish && d.plan.is_none() && d.len > 0);
    e.command(Command::Keep);
    peak(&mut e, 10 * BEAT);
    let d = e.dub.as_ref().unwrap();
    assert!(d.held && d.kind == Gesture::Bloom && d.figure.is_none());
}

#[test]
fn releasing_at_a_beat_boundary_preserves_eight_beats_of_recall() {
    let mut e = gap_pair(1, true);
    peak(&mut e, 10 * BEAT);
    e.command(Command::Keep);
    peak(&mut e, 2 * BEAT);
    e.command(Command::Keep);
    peak(&mut e, 8 * BEAT - 1);
    assert!(e.dub.as_ref().unwrap().figure.is_some());
    peak(&mut e, 2);
    assert!(e.dub.as_ref().unwrap().figure.is_none());
}

#[test]
fn sweep_follows_only_the_outgoing_deck_and_releases_on_cancel() {
    for dest in 0..2 {
        for theft in [false, true] {
            let mut e = gap_pair(dest, theft);
            peak(&mut e, 7 * BEAT + BEAT / 2);
            let depth = |e: &Engine| e.dub.as_ref().unwrap().sweeps.map(|s| s.depth);
            let before = depth(&e);
            assert_eq!(before[dest], 0.);
            let active = before[1 - dest];
            assert!(if theft { active > 0.7 } else { active < -0.8 });
            e.command(Command::Blend);
            peak(&mut e, 1);
            assert!((active - depth(&e)[1 - dest]).abs() < 0.02);
            peak(&mut e, BEAT / 10);
            assert_eq!(depth(&e), [0.; 2]);
        }
    }
}

#[test]
fn sweep_removes_the_intended_band_at_device_rates() {
    for rate in [8000., 44100., 48000.] {
        for depth in [-0.88, 0.78] {
            let mut sweep = automatic::Sweep::default();
            let mut power = [0.; 2];
            for n in 0..rate as usize / 4 {
                let t = std::f32::consts::TAU * n as f32 / rate;
                let output = sweep.apply(
                    [(60. * t).sin(), (3000. * t).sin()],
                    depth,
                    rate,
                    1. / (rate * 0.008),
                );
                if n >= rate as usize / 8 {
                    for (sum, sample) in power.iter_mut().zip(output) {
                        *sum += sample * sample;
                    }
                }
            }
            let pass = usize::from(depth > 0.);
            assert!(
                power[pass] > rate * 0.04 && power[1 - pass] < power[pass] * 0.3,
                "rate {rate}, depth {depth}, power {power:?}"
            );
        }
    }
}

#[test]
fn theft_roll_accelerates_then_leaves_room_and_does_not_repeat_on_catch() {
    for dest in 0..2 {
        let mut e = gap_pair(dest, true);
        let landing = if dest == 1 { 8 } else { 20 } * BEAT;
        let start = landing - 2 * BEAT;
        let wait = start - e.dub.as_ref().unwrap().frame;
        peak(&mut e, wait);
        for span in [
            BEAT / 2,
            BEAT / 2,
            BEAT / 4,
            BEAT / 4,
            BEAT / 8,
            BEAT / 8,
            BEAT / 4,
        ] {
            let time = e.dub.as_ref().unwrap().frame;
            let mut max = 0f32;
            for _ in 0..span {
                e.render_stereo(1, |_| {});
                max = max.max(e.dub.as_ref().unwrap().roll_hit[0].abs());
            }
            assert_eq!(
                max > 0.001,
                time < landing - BEAT / 4,
                "frame {time} peak {max}"
            );
            assert!(e.dub.as_ref().unwrap().roll_hit[0].abs() < 0.001);
        }
        peak(&mut e, 2 * BEAT);
        e.command(Command::Keep);
        peak(&mut e, BEAT);
        let d = e.dub.as_ref().unwrap();
        assert!(d.held && d.roll_hit == [0.; 2] && d.roll_duck == 0.);
    }
}

#[test]
fn cancelling_theft_mid_roll_releases_the_duck_and_drains_the_hit() {
    let mut e = gap_pair(1, true);
    peak(&mut e, 6 * BEAT + BEAT / 8);
    assert!(e.dub.as_ref().unwrap().roll_duck > 0.7);
    e.command(Command::Blend);
    peak(&mut e, 1);
    assert!(e.dub.as_ref().unwrap().roll_duck > 0.65);
    peak(&mut e, BEAT / 8);
    let d = e.dub.as_ref().unwrap();
    assert!(d.plan.is_none() && d.roll_hit == [0.; 2] && d.roll_duck == 0.);
}
