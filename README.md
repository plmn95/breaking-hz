# breaking-hz

Terminal DJ instrument for macOS and Linux. Deck A starts with a breakbeat and
deck B holds a bassline. Both are original, redistributable demo loops
synthesized by the project before playback. They run at 120 BPM in 4/4 and
start on a downbeat. The MIT License covers the source and both generated loops.

## Run

Install Rust 1.88 or later. On Debian or Ubuntu, install the ALSA development
headers before building.

```sh
sudo apt-get install libasound2-dev pkg-config
```

With a default audio output device available, open a terminal at least
36 columns wide and 12 rows high.

```sh
cargo run --locked
```

## Controls

| Key | Action |
| --- | --- |
| R | Capture the displayed beat on deck A |
| H | Halve A’s roll, from one beat to half a beat to a quarter beat |
| B | Queue deck B for the next downbeat, starting at source frame zero |
| Z / X | Lower / raise A’s volume |
| C / V | Cut / restore A’s bass |
| U / I | Lower / raise B’s volume |
| O / P | Cut / restore B’s bass |
| Q / Esc / Ctrl+C | Fade out and return to the shell |

Mixer keys move in ten-point steps. Volume runs from 0 (silence) to 100
(nominal). Low EQ runs from 0 (maximum bass cut) to 100 (neutral). Each
deck’s meter shows its post-EQ, post-fader peak. Both running decks keep
their position with their faders down. Deck B’s launch leaves A and its
roll playing.

## Rehearse an eight-bar blend

1. On A’s beat 4, tap **R** to capture the snare. Tap **H** twice to reach
   a quarter-beat roll. Cut B’s bass with **O**, then tap **B** before the
   downbeat where you want the blend to begin.
2. Count the launch as bar 1 of the blend. B moves from queued to silent
   with its cursor running. Across bars 1–2, tap **I** to bring it up
   against A’s roll.
3. Across bars 3–6, tap **C** and **P** to trade the low end from A to B.
   Listen for the bass coming forward as the roll thins out.
4. Across bars 7–8, tap **Z** until A reaches zero. Its roll cursor keeps
   moving while B carries the mix. Tap **Q** to finish or relaunch to
   rehearse from the beginning.

The output device's rendered frame count drives the playhead. The audio
callback reads taps at the start of each buffer and can start deck B at any
frame in that buffer. A tap received by the callback exactly on a downbeat
targets the following bar.

## Play local WAVs

```sh
cargo run --locked -- "/path/to/music folder"
```

The browser lists WAVs in that folder by filename. It accepts stereo 16-bit
PCM, including 44.1 kHz files, and converts both channels to the output
device's sample rate. Each track keeps its recorded tempo and pitch.
Tracks play to the end and then stop.

| Key | Action |
| --- | --- |
| Tab | Open or close the browser |
| / | Search WAV filenames |
| Enter / Esc | Return from search to results |
| ↑ / ↓ | Select a result |
| 1 / 2 | Load the selection into A / B from results |
| A / J | Play A / B |
| S / K | Stop and return A / B to its cue |
| D / L | Arm A / B to start at its cue on the other deck's next four-beat bar |
| F / ; | Edit the BPM and cue for A / B |
| Q/W, E/R | Adjust A's volume and low EQ |
| U/I, O/P | Adjust B's volume and low EQ |
| ? | Open help from playback or results |
| Ctrl+C | Fade out and quit |

In help, use ↑ / ↓ to scroll and Esc or ? to return. Playback and armed
launches continue while help is open. Esc returns from results to the mixer.
Search and grid entry accept spaces, digits and punctuation, including ?.
For a grid, enter BPM followed by the first downbeat's offset in seconds,
for example `120 0.35`. Press Enter to save or Esc to leave the editor. The
first downbeat doubles as the cue and defaults to frame zero. Loading leaves
the track paused at frame zero. To start from an offset manually, cue before
pressing Play. Set a grid on the outgoing deck before arming the incoming
one. The upcoming bar must fall within the outgoing track.

Both decks show the same four-second waveform window. The highlighted
playhead sits one quarter of the way across, leaving about three seconds
of look-ahead. After you set a grid, `│` marks a beat and `┃` marks a
bar start. At 14 rows or more, each deck also shows a full-track overview
of average short-window peaks with its current position highlighted.

The first successful load in a session sets its fader to 100. Later loads
start at zero. Lower a playing deck's fader to zero and let the fade finish
before cueing or replacing it. Cue an armed deck with its fader muted to
cancel the launch before replacing it. If the audio engine refuses a load,
the browser returns to the same selection. An unreadable or unsupported WAV
leaves its assigned deck untouched.

### Rehearse a three-track handoff

1. Load a WAV into A with **1** and another into B with **2**. Set their
   grids with **F** and **;**. Start A, arm B with **L**, and bring B up
   with **I** once it starts on A's bar.
2. While both play, search for the third WAV. Fade A down with **Q** until
   it reaches zero, then load the selected WAV onto A with **1**.
3. Set C's grid and cue on A with **F**, arm A with **D**, and bring A up
   with **W**. C starts on B's next bar. Use short overlaps when the
   tracks have different tempos.

## Verify

```sh
cargo test --locked
```

The offline suite compares both demo sources against eight bars of mixed
samples at multiple sample rates and buffer sizes. It checks the exact bass
entrance, fader endpoints, frequency-selective EQ, channel meters, roll
restarts, loop boundaries, and the quit fade. Generated local WAV fixtures
also check stereo resampling and duration, sample-accurate bar launches,
replacement protection, and outgoing audio through a three-track handoff. The Linux and macOS pull-request
jobs build the app and run the suite without an audio device.

For a live check, repeat the transition in Ghostty on macOS and Linux and in
Rex on macOS. While the roll is active, shrink and expand the terminal. Check
that the roll keeps playing, the waveform view returns, the bass enters on
the queued downbeat, the cuts are clean, and quitting returns to a usable
shell.

On macOS, an eight-bar Rex rehearsal verified the overlap, bass swap, fade
to B alone and roll display at 36 × 12. Ghostty also verified mixer input.
Both restored the terminal settings on quit. Live Linux Ghostty playback
and a listening check on headphones or speakers are pending.
