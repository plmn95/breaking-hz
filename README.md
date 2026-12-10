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

## Play the transition

1. Listen to deck A and watch the beat counter. Tap **R** during beat 4 to
   capture the snare beat. The captured beat is highlighted on deck A.
2. Tap **H** twice to shorten the roll from a whole beat to half a beat and
   then a quarter beat. You can take more than one bar to make the two taps.
3. Tap **B** to queue the bassline. Deck B marks its entrance at beat 1 and
   shows the target bar. At that downbeat, the roll ends and deck B plays from
   frame zero of its loop. Relaunch the app to play the transition again.
4. Tap **Q**, **Esc**, or **Ctrl+C** to fade out and return to the shell.

The output device's rendered frame count drives the playhead. The audio
callback reads taps at the start of each buffer and can switch decks at any
frame in that buffer. A tap received by the callback exactly on a downbeat
targets the following bar.

## Verify

```sh
cargo test --locked
```

The offline suite renders the demo transition at multiple sample rates and
buffer sizes, checks the exact bass entrance within a buffer, and checks roll
restarts, loop boundaries and the quit fade. The Linux and macOS pull-request
jobs build the app and run the suite without an audio device.

For a live check, repeat the transition in Ghostty on macOS and Linux and in
Rex on macOS. While the roll is active, shrink and expand the terminal. Check
that the roll keeps playing, the waveform view returns, the bass enters on
the queued downbeat, the cuts are clean, and quitting returns to a usable
shell.

On macOS, the controls, quarter-beat roll through a terminal resize, queued
bass entrance, and shell restoration were verified in Rex and Ghostty. Linux
Ghostty playback and listening checks on speakers or headphones are pending.
