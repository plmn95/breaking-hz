mod analysis;
mod chrome;
pub mod demo;
pub mod engine;
mod folders;
mod library;
mod live_pixels;
pub mod local;
mod local_wave;
mod prep;
mod pulse;
mod spectrum;
mod state;
mod tempo;
mod terminal;
mod ui;

use std::error::Error;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{
    AtomicBool, AtomicU64,
    Ordering::{Acquire, Relaxed, Release},
};
use std::thread;
use std::time::{Duration, Instant};

use crate::engine::{ChannelStatus, Command, Deck, Engine, Grid, Snapshot};
use crate::local::{PreparedGrid, TrackPosition};

type LoadRequest = (Deck, analysis::Analyzed, Option<PreparedGrid>);
use cpal::traits::{DeviceTrait, HostTrait, StreamTrait};
use cpal::{FromSample, I24, SampleFormat, SizedSample, StreamInstant};
use rtrb::{Consumer, Producer, RingBuffer};

const COMMAND_CAPACITY: usize = 32;

struct Panel {
    timeline: AtomicU64,
    meters: AtomicU64,
    data: AtomicU64,
    revision: std::sync::atomic::AtomicU32,
    wave: [AtomicU64; 64],
}
impl Default for Panel {
    fn default() -> Self {
        Self {
            timeline: Default::default(),
            meters: AtomicU64::default(),
            data: AtomicU64::new(1 << 26),
            revision: Default::default(),
            wave: std::array::from_fn(|_| AtomicU64::new(0)),
        }
    }
}
#[derive(Default)]
struct AudioState {
    panel: Panel,
    dub: AtomicU64,
    playground_reply: AtomicBool,
    snapshot: AtomicU64,
    channels: AtomicU64,
    tracks: [AtomicU64; 2],
    refused_cues: AtomicU64,
    transport_notice: AtomicU64,
    launch_wait: AtomicU64,
    failed: AtomicBool,
    stop: Arc<AtomicBool>,
    drain_micros: AtomicU64,
}

struct LoadResult {
    accepted: bool,
    armed: bool,
    drives_launch: bool,
    buffer: analysis::Analyzed,
}

#[derive(Clone, Copy)]
struct VisualPoint {
    playback: StreamInstant,
    decks: [TrackPosition; 2],
}

struct AudioInputs {
    commands: Consumer<Command>,
    loads: Consumer<LoadRequest>,
    results: Producer<LoadResult>,
    visuals: Option<Producer<VisualPoint>>,
}

pub fn run() -> Result<(), Box<dyn Error>> {
    let mut args = std::env::args_os().skip(1);
    let folder = args.next().map(PathBuf::from);
    if args.next().is_some() {
        return Err("Usage: breaking-hz [--demo | music-folder]".into());
    }
    let mut library = match folder {
        Some(path) if path.as_os_str() == "--demo" => None,
        explicit => Some(library::Library::launch(explicit)),
    };

    let device = cpal::default_host()
        .default_output_device()
        .ok_or("No default audio output device")?;
    let supported = device.default_output_config().map_err(|error| {
        format!("Could not read the default audio output configuration: {error}")
    })?;
    let format = supported.sample_format();
    let config = supported.config();
    if config.sample_rate < 8_000 || config.channels == 0 {
        return Err("The default device needs at least 8 kHz and one output channel".into());
    }
    let grid = Grid::new(config.sample_rate);
    let (engine, waves) = if library.is_some() {
        (Engine::local(grid), None)
    } else {
        let (a, b) = demo::loops(config.sample_rate);
        let waves = [ui::Waveform::new(&a), ui::Waveform::new(&b)];
        (Engine::new(grid, a, b), Some(waves))
    };
    let sample_rate = config.sample_rate;
    let (commands, receive) = RingBuffer::new(COMMAND_CAPACITY);
    let (loads, pending) = RingBuffer::new(1);
    let (completed, results) = RingBuffer::new(1);
    let (visuals, timeline) = RingBuffer::new(128);
    let inputs = AudioInputs {
        commands: receive,
        loads: pending,
        results: completed,
        visuals: library.is_some().then_some(visuals),
    };
    let state = Arc::new(AudioState {
        snapshot: AtomicU64::new(engine.snapshot().encode()),
        channels: AtomicU64::new(ChannelStatus::encode_pair(engine.channel_status())),
        ..AudioState::default()
    });

    macro_rules! output {
        ($sample:ty) => {
            stream::<$sample>(&device, config, engine, inputs, Arc::clone(&state))
        };
    }
    let stream = match format {
        SampleFormat::I8 => output!(i8),
        SampleFormat::I16 => output!(i16),
        SampleFormat::I24 => output!(I24),
        SampleFormat::I32 => output!(i32),
        SampleFormat::I64 => output!(i64),
        SampleFormat::U8 => output!(u8),
        SampleFormat::U16 => output!(u16),
        SampleFormat::U32 => output!(u32),
        SampleFormat::U64 => output!(u64),
        SampleFormat::F32 => output!(f32),
        SampleFormat::F64 => output!(f64),
        _ => return Err(format!("Unsupported audio sample format {format}").into()),
    }
    .map_err(|error| format!("Could not open the default audio output stream: {error}"))?;

    terminal::monitor(state.stop.clone())?;
    let restore = RestoreTerminal;
    let mut terminal = ratatui::try_init()?;
    stream
        .play()
        .map_err(|error| format!("Could not start the default audio output stream: {error}"))?;
    let result = match (&mut library, waves) {
        (Some(library), _) => library.run(
            &mut terminal,
            sample_rate,
            &state,
            library::MixerChannels {
                commands,
                loads,
                results,
                timeline,
            },
            &stream,
        ),
        (_, Some(waves)) => ui::run(&mut terminal, grid, &waves, &state, commands),
        _ => unreachable!(),
    };

    state.stop.store(true, Relaxed);
    let deadline = Instant::now() + Duration::from_secs(2);
    while !state.failed.load(Relaxed)
        && !Snapshot::decode(state.snapshot.load(Acquire)).stopped
        && Instant::now() < deadline
    {
        thread::sleep(Duration::from_millis(2));
    }
    if Snapshot::decode(state.snapshot.load(Acquire)).stopped && !state.failed.load(Relaxed) {
        let drain = Duration::from_micros(state.drain_micros.load(Relaxed));
        thread::sleep(drain);
    }
    drop(stream);
    drop(restore);
    if let Some(library) = &mut library
        && let Err(error) = library.finish_save()
    {
        eprintln!("Could not remember the last music folder ({error})");
    }
    result
}

struct RestoreTerminal;

impl Drop for RestoreTerminal {
    fn drop(&mut self) {
        ratatui::restore();
    }
}

fn stream<T: SizedSample + FromSample<f32>>(
    device: &cpal::Device,
    config: cpal::StreamConfig,
    mut engine: Engine,
    mut inputs: AudioInputs,
    state: Arc<AudioState>,
) -> Result<cpal::Stream, cpal::Error> {
    let channels = config.channels as usize;
    let demo = engine.is_demo();
    let sample_rate = u64::from(config.sample_rate);
    let errors = Arc::clone(&state);
    let mut drained = false;
    device.build_output_stream(
        config,
        move |output: &mut [T], info| {
            if state.stop.load(Relaxed) {
                engine.command(Command::Stop);
            }
            let mut playground_request = false;
            for _ in 0..COMMAND_CAPACITY {
                let Ok(command) = inputs.commands.pop() else {
                    break;
                };
                playground_request |= command == Command::Playground;
                if let Command::Cue(deck) = command {
                    if !engine.cue(deck) {
                        let index = deck as usize;
                        let reason = if engine.track_positions()[1 - index].armed {
                            4
                        } else {
                            1 << index
                        };
                        state.refused_cues.fetch_or(reason, Relaxed);
                    }
                } else {
                    engine.command(command);
                    if let Some(notice) = engine.take_transport_notice() {
                        state.transport_notice.store(notice as u64, Relaxed);
                    }
                }
            }

            // Reserve the return slot before taking ownership of either buffer.
            let load_result = if let Ok(slot) = inputs.results.write_chunk_uninit(1)
                && let Ok((deck, mut buffer, prep)) = inputs.loads.pop()
            {
                let positions = engine.track_positions();
                let armed = positions[deck as usize].armed;
                let drives_launch = positions[1 - deck as usize].armed;
                let accepted = engine.load_analyzed(deck, &mut buffer, prep);
                Some((
                    slot,
                    LoadResult {
                        accepted,
                        armed,
                        drives_launch,
                        buffer,
                    },
                ))
            } else {
                None
            };

            let mut frames = output.chunks_mut(channels);
            let frame_count = frames.len();
            engine.render_stereo(frame_count, |[left, right]| {
                if let Some(frame) = frames.next() {
                    if demo {
                        frame.fill(T::from_sample(left));
                    } else if channels == 1 {
                        frame[0] = T::from_sample((left + right) * 0.5);
                    } else {
                        frame[0] = T::from_sample(left);
                        frame[1] = T::from_sample(right);
                        frame[2..].fill(T::from_sample(0.0));
                    }
                }
            });
            engine.publish(&state.panel);
            state.dub.store(engine.dub_info(), Release);
            if playground_request {
                state.playground_reply.store(true, Release);
            }
            state.launch_wait.store(engine.launch_wait(), Relaxed);
            let decks = engine.track_positions();
            for (slot, position) in state.tracks.iter().zip(decks) {
                slot.store(position.encode(), Relaxed);
            }
            if let Some(visuals) = &mut inputs.visuals {
                let buffer = Duration::from_secs_f64(frame_count as f64 / sample_rate as f64);
                if let Some(playback) = info.timestamp().playback.checked_add(buffer) {
                    let _ = visuals.push(VisualPoint { playback, decks });
                }
            }
            let snapshot = engine.snapshot();
            if snapshot.stopped && !drained {
                // Keep the stream alive while the device plays the submitted fade.
                let timestamp = info.timestamp();
                let latency = timestamp.playback.duration_since(timestamp.callback);
                let buffer_micros = (frame_count as u64 * 1_000_000).div_ceil(sample_rate);
                let drain = latency.saturating_add(Duration::from_micros(buffer_micros));
                state
                    .drain_micros
                    .store(drain.as_micros().min(2_000_000) as u64, Relaxed);
                drained = true;
            }
            state
                .channels
                .store(ChannelStatus::encode_pair(engine.channel_status()), Relaxed);
            state.snapshot.store(snapshot.encode(), Release);
            if let Some((slot, result)) = load_result {
                slot.fill_from_iter(std::iter::once(result));
            }
        },
        move |error| {
            if !matches!(
                error.kind(),
                cpal::ErrorKind::Xrun | cpal::ErrorKind::RealtimeDenied
            ) {
                errors.failed.store(true, Relaxed);
            }
        },
        None,
    )
}
