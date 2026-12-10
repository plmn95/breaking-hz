mod ui;

use std::error::Error;
use std::sync::Arc;
use std::sync::atomic::{
    AtomicBool, AtomicU64,
    Ordering::{Acquire, Relaxed, Release},
};
use std::thread;
use std::time::{Duration, Instant};

use breaking_hz::demo;
use breaking_hz::engine::{ChannelStatus, Command, Engine, Grid, Snapshot};
use cpal::traits::{DeviceTrait, HostTrait, StreamTrait};
use cpal::{FromSample, I24, SampleFormat, SizedSample};
use rtrb::{Consumer, RingBuffer};

const COMMAND_CAPACITY: usize = 32;

#[derive(Default)]
struct AudioState {
    snapshot: AtomicU64,
    channels: AtomicU64,
    failed: AtomicBool,
    stop: AtomicBool,
    drain_micros: AtomicU64,
}

fn main() -> Result<(), Box<dyn Error>> {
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
    let (a, b) = demo::loops(config.sample_rate);
    let waves = [ui::Waveform::new(&a), ui::Waveform::new(&b)];
    let engine = Engine::new(grid, a, b);
    let (commands, receive) = RingBuffer::new(COMMAND_CAPACITY);
    let state = Arc::new(AudioState {
        snapshot: AtomicU64::new(engine.snapshot().encode()),
        channels: AtomicU64::new(ChannelStatus::encode_pair(engine.channel_status())),
        ..AudioState::default()
    });

    macro_rules! output {
        ($sample:ty) => {
            stream::<$sample>(&device, config, engine, receive, Arc::clone(&state))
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

    let restore = RestoreTerminal;
    let mut terminal = ratatui::try_init()?;
    stream
        .play()
        .map_err(|error| format!("Could not start the default audio output stream: {error}"))?;
    let result = ui::run(&mut terminal, grid, &waves, &state, commands);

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
    mut commands: Consumer<Command>,
    state: Arc<AudioState>,
) -> Result<cpal::Stream, cpal::Error> {
    let channels = config.channels as usize;
    let sample_rate = u64::from(config.sample_rate);
    let errors = Arc::clone(&state);
    let mut drained = false;
    device.build_output_stream(
        config,
        move |output: &mut [T], info| {
            if state.stop.load(Relaxed) {
                engine.command(Command::Stop);
            }
            for _ in 0..COMMAND_CAPACITY {
                let Ok(command) = commands.pop() else { break };
                engine.command(command);
            }

            let mut frames = output.chunks_mut(channels);
            let frame_count = frames.len();
            engine.render(frame_count, |sample| {
                if let Some(frame) = frames.next() {
                    frame.fill(T::from_sample(sample));
                }
            });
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
