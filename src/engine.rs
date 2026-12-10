//! Frame-based transport shared by the device callback and offline tests.

pub const BPM: u32 = 120;
pub const BEATS: usize = 4;

#[derive(Clone, Copy)]
pub struct Grid {
    bar: usize,
    fade: usize,
}

impl Grid {
    pub fn new(sample_rate: u32) -> Self {
        assert!(sample_rate >= 8_000);
        Self {
            bar: sample_rate as usize * 2,
            fade: sample_rate as usize / 333,
        }
    }

    pub fn bar(self) -> usize {
        self.bar
    }

    pub fn beat_start(self, beat: usize) -> usize {
        (self.bar * beat).div_ceil(BEATS)
    }

    pub fn beat(self, phase: usize) -> usize {
        phase * BEATS / self.bar
    }

    pub fn roll_slice(self, phase: usize, capture: usize, division: usize) -> RollSlice {
        let beat = self.beat(phase);
        let start = self.beat_start(beat);
        let beat_length = self.beat_start(beat + 1) - start;
        let beat_offset = phase - start;
        let slice = beat_offset * division / beat_length;
        let slice_start = (beat_length * slice).div_ceil(division);
        let slice_end = (beat_length * (slice + 1)).div_ceil(division);
        let length = slice_end - slice_start;
        let source = self.beat_start(capture);
        RollSlice {
            source: source..(source + length).min(self.beat_start(capture + 1)),
            offset: beat_offset - slice_start,
            length,
        }
    }

    pub fn edge_gain(self, position: usize, length: usize) -> f32 {
        position.min(length - 1 - position).min(self.fade) as f32 / self.fade as f32
    }
}

pub struct RollSlice {
    pub source: std::ops::Range<usize>,
    offset: usize,
    length: usize,
}

impl RollSlice {
    pub fn source_frame(&self) -> usize {
        (self.source.start + self.offset).min(self.source.end - 1)
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Command {
    Capture { displayed_frame: u64 },
    Halve,
    Queue,
    Stop,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Snapshot {
    pub frame: u64,
    pub capture: Option<usize>,
    pub division: usize,
    pub queued: bool,
    pub bass: bool,
    pub stopped: bool,
}

impl Snapshot {
    pub fn played_frame(self) -> u64 {
        self.frame.saturating_sub(1)
    }

    pub fn encode(self) -> u64 {
        let capture = self.capture.map_or(0, |beat| beat as u64 + 1);
        let division = self.division >> 1;
        (self.frame << 8)
            | capture
            | ((division as u64) << 3)
            | (u64::from(self.queued) << 5)
            | (u64::from(self.bass) << 6)
            | (u64::from(self.stopped) << 7)
    }

    pub fn decode(word: u64) -> Self {
        let capture = (word & 7) as usize;
        let division = ((word >> 3) & 3) as usize;
        Self {
            frame: word >> 8,
            capture: capture.checked_sub(1),
            division: (division * 2).max(1),
            queued: word & 32 != 0,
            bass: word & 64 != 0,
            stopped: word & 128 != 0,
        }
    }
}

pub struct Engine {
    grid: Grid,
    a: Vec<f32>,
    b: Vec<f32>,
    state: Snapshot,
    launch: Option<u64>,
    last_sample: f32,
    blend_from: f32,
    blend_left: usize,
    stop_left: Option<usize>,
}

impl Engine {
    pub fn new(grid: Grid, a: Vec<f32>, b: Vec<f32>) -> Self {
        assert_eq!(a.len(), grid.bar());
        assert_eq!(b.len(), grid.bar());
        Self {
            grid,
            a,
            b,
            state: Snapshot {
                division: 1,
                ..Snapshot::default()
            },
            launch: None,
            last_sample: 0.0,
            blend_from: 0.0,
            blend_left: 0,
            stop_left: None,
        }
    }

    pub fn snapshot(&self) -> Snapshot {
        self.state
    }

    pub fn command(&mut self, command: Command) {
        if command == Command::Stop {
            if self.stop_left.is_none() {
                self.stop_left = Some(self.grid.fade);
            }
            return;
        }
        if self.state.bass || self.stop_left.is_some() {
            return;
        }

        let bar = self.grid.bar() as u64;
        match command {
            Command::Capture { displayed_frame } => {
                let phase = (displayed_frame % bar) as usize;
                self.state.capture = Some(self.grid.beat(phase));
                self.state.division = 1;
                self.start_blend();
            }
            Command::Halve if self.state.capture.is_some() && self.state.division < 4 => {
                self.state.division *= 2;
                self.start_blend();
            }
            Command::Queue if self.launch.is_none() => {
                // A command observed exactly on a downbeat targets the following bar.
                self.launch = Some((self.state.frame / bar + 1) * bar);
                self.state.queued = true;
            }
            _ => {}
        }
    }

    fn start_blend(&mut self) {
        self.blend_from = self.last_sample;
        self.blend_left = self.grid.fade;
    }

    pub fn render(&mut self, frames: usize, mut write: impl FnMut(f32)) {
        for _ in 0..frames {
            write(self.next_sample());
        }
    }

    fn next_sample(&mut self) -> f32 {
        if self.state.stopped {
            return 0.0;
        }

        let frame = self.state.frame;
        let phase = (frame % self.grid.bar() as u64) as usize;
        if self.launch == Some(frame) {
            self.state.bass = true;
            self.state.queued = false;
            self.blend_left = 0;
        }

        let mut sample = if self.state.bass {
            self.b[phase]
        } else if let Some(capture) = self.state.capture {
            let roll = self.grid.roll_slice(phase, capture, self.state.division);
            self.a[roll.source_frame()] * self.grid.edge_gain(roll.offset, roll.length)
        } else {
            self.a[phase]
        };

        if self.blend_left != 0 {
            let weight = self.blend_left as f32 / self.grid.fade as f32;
            sample += (self.blend_from - sample) * weight;
            self.blend_left -= 1;
        }
        if self.state.queued {
            // Also covers a control tap immediately before the bar during a blend.
            let remaining = self.grid.bar() - 1 - phase;
            sample *= remaining.min(self.grid.fade) as f32 / self.grid.fade as f32;
        }
        if let Some(left) = &mut self.stop_left {
            *left -= 1;
            sample *= *left as f32 / self.grid.fade as f32;
            self.state.stopped = *left == 0;
        }

        self.state.frame += 1;
        self.last_sample = sample;
        sample
    }
}
