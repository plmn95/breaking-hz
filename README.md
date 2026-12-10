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

## Verify

```sh
cargo test --locked
```

The offline suite compares both demo sources against eight bars of mixed
samples at multiple sample rates and buffer sizes. It checks the exact bass
entrance, fader endpoints, frequency-selective EQ, channel meters, roll
restarts, loop boundaries, and the quit fade. The Linux and macOS pull-request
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
