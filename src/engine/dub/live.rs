//! The local mixer owns transport and trims. The performance clock observes
//! that transport and never advances a source independently.
use super::*;
use TransportNotice::*;

#[derive(Default)]
pub(super) struct Live {
    pub(super) resume: [bool; 2],
    last: Stereo,
    paused: bool,
    pause_gain: f32,
    pub(super) entry: Option<(usize, Command)>,
    clock: Option<u32>,
    pub(super) phase_shift: f64,
    pub(super) engaged: bool,
    pub(super) depth: f32,
}

impl Dub {
    pub(in crate::engine) fn replaced(&mut self, i: usize, other_playing: bool) {
        self.release_mix();
        if !other_playing && !self.live.resume[1 - i] {
            // The last source went away. An ungridded replacement never
            // calls align, so drop the old reply and sends here.
            self.reset();
            self.live = Live::default();
            self.master.reset_levels();
            self.end = 0;
        }
        self.live.resume[i] = false;

        self.bass[i] = [0.; 2];
        self.upper[i] = [0.; 2];
        self.peak[i] = 0.;
        self.master.meters[i * 3..i * 3 + 3].fill(0.);
        self.history.clear(self.frame, false);
    }

    pub(super) fn release_mix(&mut self) {
        if self.live.engaged {
            self.cancel_blend();
            self.blend.open = false;
            self.live.engaged = false;
            self.master.rebalance([0.; 2]);
        }
    }

    // Only react to accepted transport changes. A rejected sync or an
    // unchanged grid must leave a held reply and the pending loop intact.
    pub(in crate::engine) fn after_transport(
        &mut self,
        tr: &Transport,
        playing: [bool; 2],
        clocks: [Option<(u32, usize)>; 2],
    ) {
        let now = tr.playing();
        if playing != now {
            self.live.resume = [false; 2];
        }
        if tr.queued() {
            self.history.disarm();
        }
        if !self.live.engaged
            && clocks.into_iter().enumerate().any(|(i, before)| {
                (now[i] || !now[1 - i]) && before != tr.clock(i, self.rate as u32)
            })
        {
            self.live.clock = None;
        }
    }

    fn align(&mut self, tr: &Transport, i: usize) {
        let Some((tempo, phase)) = tr.clock(i, self.rate as u32) else {
            return;
        };
        if self.live.clock == Some(tempo) {
            return;
        }
        self.release_mix();
        self.live.clock = Some(tempo);
        self.reset();
        self.beat = f64::from(self.rate) * 60000. / f64::from(tempo);
        self.tape.set_beat(self.beat as f32);
        self.bloom.set_beat(self.beat as f32);
        self.frame = phase;
        self.tick = (phase as f64 / self.beat).floor() as usize;
        self.boundary = ((self.tick + 1) as f64 * self.beat).round() as usize;
        self.history.clear(phase, false);
        self.gate = 1.;
    }

    fn start_move(
        &mut self,
        tr: &Transport,
        channels: &mut [Channel; 2],
        incoming: usize,
        cmd: Command,
        launched: bool,
    ) {
        let outgoing = 1 - incoming;
        self.align(tr, outgoing);
        self.end = self.frame + tr.remaining(0).min(tr.remaining(1));
        if !self.live.engaged {
            self.blend = Blend {
                bands: [if !launched && channels[incoming].gain > 0. {
                    0.5
                } else {
                    outgoing as f32
                }; 3],
                target_b: incoming == 1,
                ..Default::default()
            };
            self.master.rebalance(tr.levels());
            self.live.engaged = true;
            if launched || channels[incoming].gain == 0. {
                // The destination is silent before this frame. Enter with its
                // bands closed, even if its ordinary fader was already up.
                self.live.depth = 1.;
            }
            if channels[incoming].fader == 0 {
                channels[incoming].fader = 100;
            }
        }
        if let Command::Transition(pace) = cmd {
            self.commit(tr, pace);
        } else {
            self.history.disarm();
            self.finish_or_open(tr);
            if launched {
                for m in self.blend.moves.iter_mut().flatten() {
                    m.start = self.frame;
                }
            }
        }
    }

    pub(in crate::engine) fn live_command(
        &mut self,
        tr: &mut Transport,
        channels: &mut [Channel; 2],
        cmd: Command,
    ) -> Result<bool, TransportNotice> {
        let rate = self.rate as u32;
        let playing = tr.playing();
        self.dismiss_trade_notice();
        if self.live.entry.is_some() && !tr.queued() {
            self.live.entry = None;
        }
        if self.history.active() {
            match cmd {
                Command::DubToggle => self.running = !self.running,
                Command::Clear => {
                    if !self.running {
                        // The live decks are parked behind the loop. Fade
                        // from the replay level, never the old live level.
                        self.live.paused = true;
                        self.live.last = self.history.last;
                        self.live.pause_gain = self.gate;
                        self.live.resume = playing;
                        tr.toggle_selected(playing, rate);
                    }
                    self.clear();
                }
                Command::LoopMix => self.loop_mix(),
                Command::Transition(Pace::Smart) if self.live.engaged => self.history.release(true),
                Command::Metronome(None) => return Ok(false),
                _ => return Err(Locked),
            }
            return Ok(true);
        }
        match cmd {
            Command::DubToggle => {
                if playing.contains(&true) {
                    self.live.resume = playing;
                } else if !self.live.resume.contains(&true) {
                    return Err(StartFirst);
                }
                tr.toggle_selected(self.live.resume, rate);
                self.running = tr.playing().contains(&true);
                if self.running {
                    self.live.resume = [false; 2];
                }
                return Ok(true);
            }
            Command::Clear | Command::Hold => {
                if self.live.entry.take().is_some() {
                    tr.cancel();
                    tr.notice = Some(Cancelled);
                } else if cmd == Command::Hold && !self.live.engaged && !self.history.armed() {
                    return Err(NothingToHold);
                }
                if cmd == Command::Clear {
                    self.clear();
                } else if self.live.engaged {
                    self.hold();
                } else {
                    self.history.disarm();
                }
                return Ok(true);
            }
            Command::AutoEcho => {
                self.auto_echo = !self.auto_echo;
                return Ok(true);
            }
            Command::SmartMaster => {
                self.toggle_master();
                return Ok(true);
            }
            Command::Blend
            | Command::Transition(_)
            | Command::Throw(_)
            | Command::Keep
            | Command::LoopMix
            | Command::TradeHighs
            | Command::TradeMids
            | Command::Steer(_)
            | Command::Highs(_)
            | Command::SwapBass => {}
            _ => {
                return Ok(false);
            }
        }
        let Some(reference) = (0..2).find(|&i| playing[i] && channels[i].fader > 0) else {
            return Err(if playing.contains(&true) {
                RaiseVolume
            } else {
                StartFirst
            });
        };
        if tr.clock(reference, rate).is_none() {
            return Err([NeedGridA, NeedGridB][reference]);
        }
        self.align(tr, reference);
        self.running = true;
        if !self.live.engaged {
            self.end = self.frame + tr.mix_remaining(reference);
            self.blend.bands = [reference as f32; 3];
        }
        match cmd {
            Command::Throw(kind) => self.trigger(kind),
            Command::Keep => {
                if !self.pending && self.len == 0 && self.after_clear.is_none() {
                    return Err(NoReply);
                }
                self.keep()
            }
            Command::LoopMix => {
                if tr.queued() {
                    return Err(PairBusy);
                }
                let armed = self.history.armed();
                self.loop_mix();
                if !self.live.engaged {
                    self.blend.open = false;
                }
                if !armed && !self.history.armed() {
                    return Err(PairShort);
                }
            }
            Command::Blend | Command::Transition(_) => {
                let incoming = if self.live.engaged {
                    self.destination() as usize
                } else {
                    1 - reference
                };
                if cmd == Command::Blend && !tr.queued() && playing == [true, true] {
                    let wait = self.bar_ahead(1).saturating_sub(self.frame);
                    let needed = wait
                        + if self.blend.open {
                            (8. * self.beat).ceil() as usize
                        } else {
                            self.beat.ceil() as usize
                        };
                    if tr.remaining(0).min(tr.remaining(1)) <= needed {
                        return Err(NeedMoreAudio);
                    }
                }
                tr.prepare_entry(incoming, rate)?;
                if tr.queued() {
                    // A successful launch owns the next bar. Never hide it behind replay.
                    self.history.disarm();
                    self.live.entry = Some((incoming, cmd));
                } else {
                    self.start_move(tr, channels, incoming, cmd, false);
                }
            }
            _ => {
                if !self.live.engaged
                    && playing == [true, true]
                    && matches!(cmd, Command::TradeHighs | Command::TradeMids)
                {
                    tr.prepare_entry(1 - reference, rate)?;
                    self.blend = Blend {
                        bands: [reference as f32; 3],
                        ..Default::default()
                    };
                    self.trade(tr, if cmd == Command::TradeHighs { 2 } else { 1 });
                    if self.blend.open {
                        self.live.engaged = true;
                        self.master.rebalance(tr.levels());
                        self.end = self.frame + tr.remaining(0).min(tr.remaining(1));
                    }
                    return Ok(true);
                }
                if !self.live.engaged || !self.blend.open {
                    return Err(BothPlaying);
                }
                if self.blend.finish {
                    return Err(FinishLocked);
                }
                match cmd {
                    Command::TradeHighs => self.trade(tr, 2),
                    Command::TradeMids => self.trade(tr, 1),
                    Command::Steer(b) => self.steer(b),
                    Command::Highs(b) => self.highs(b),
                    Command::SwapBass => self.swap(),
                    _ => unreachable!(),
                }
            }
        }
        Ok(true)
    }

    pub(in crate::engine) fn live_sample(
        &mut self,
        tr: &mut Transport,
        channels: &mut [Channel; 2],
        mixer: Mixer,
        rate: u32,
    ) -> Stereo {
        if self.history.active() {
            slide(
                &mut self.gate,
                if self.running { 1. } else { 0. },
                1. / (self.rate * 0.008),
            );
            if !self.running {
                // A fade must never consume the pending return boundary.
                return self.history.last.map(|x| x * self.gate);
            }
            let sample = self.replay(tr);
            if !self.history.active() && self.gate < 1. {
                self.live.paused = true;
                self.live.pause_gain = self.gate;
            }
            return sample;
        }
        if !tr.queued() {
            self.live.entry = None;
        }
        tr.launch_due(rate);
        if !tr.queued()
            && let Some((i, cmd)) = self.live.entry.take()
        {
            self.start_move(tr, channels, i, cmd, true);
        }
        let playing = tr.playing();
        self.running = playing.contains(&true);
        if !self.running {
            let ([a, b], click) = tr.next(rate);
            let a = channels[0].process(a, mixer);
            let b = channels[1].process(b, mixer);
            if self.live.paused || self.live.engaged || self.fx > 0.000001 {
                // Fade the last post-mix frame, never the two unweighted sources.
                self.live.paused = true;
                slide(&mut self.live.pause_gain, 0., mixer.step * 4.);
                return self.live.last.map(|x| x * self.live.pause_gain);
            }
            return std::array::from_fn(|c| MIX_GAIN * (a[c] + b[c] + click));
        }
        if !playing.iter().all(|v| *v) && self.live.engaged {
            self.release_mix();
        }
        if !self.live.engaged {
            let i = usize::from(!playing[0] || (playing[1] && channels[0].fader == 0));
            self.align(tr, i);
            let shift = tr.nudge_shift(i);
            if shift != 0. {
                // Move the grid, never the monotonic history write cursor.
                self.live.phase_shift += shift;
                self.boundary = self.beat_frame(self.tick + 1);
                self.follow_armed_bar();
            }
            if self.live.depth == 0. {
                self.blend.bands =
                    [if playing == [true, true] && channels.iter().all(|c| c.fader > 0) {
                        0.5
                    } else {
                        i as f32
                    }; 3];
            }
            self.end = self.frame + tr.mix_remaining(i);
        }
        self.history.store_positions(self.frame, tr.positions());
        self.gate = 1.;
        let sample = self.next(tr, rate, mixer.meter_decay, Some((channels, mixer)));
        self.live.last = sample;
        if self.live.paused {
            slide(&mut self.live.pause_gain, 1., mixer.step * 4.);
            self.live.paused = self.live.pause_gain < 1.;
            sample.map(|x| x * self.live.pause_gain)
        } else {
            self.live.pause_gain = 1.;
            sample
        }
    }
}
