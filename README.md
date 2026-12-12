# breaking-hz

Terminal DJ instrument for macOS and Linux. In demo mode, deck A starts with a breakbeat and
deck B holds a bassline. Both are original, redistributable demo loops
synthesized by the project before playback. They run at 120 BPM in 4/4 and
start on a downbeat. The MIT License covers the source and both generated loops.

## Run

Install Rust 1.88 or later. On Debian or Ubuntu, install the ALSA development
headers and zlib development files before building. On macOS, install
the Xcode command line tools for the system linker and zlib.

```sh
sudo apt-get install libasound2-dev pkg-config zlib1g-dev
```

In Rex, put the `rex` CLI and `jq` on PATH. When `REX_BLOCK` is set, the app
checks for a connected Rex app in the pane's session. Three consecutive
failed checks, including missing tools, stop playback. A terminal hangup
or SIGTERM also stops playback.

With a default audio output device available, open a terminal at least
36 columns wide and 12 rows high.

Install both native commands from this checkout. They share the same app
and settings. No shell aliases are needed.

```sh
cargo install --path . --locked
breakinghz
breaking-hz "/path/to/music folder"
breakinghz --demo
```

**Migration** — Starting either command without arguments now opens the
[local browser](#play-local-wavs). Local mode stays silent until you press
Play. Use `--demo` for the previous automatic breakbeat start. From source,
use `cargo run --locked` for the browser or the following for the demo.

```sh
cargo run --locked -- --demo
```

## Read the decks

The browser opens with two deck strips above the results. Follow the
highlighted **>** row, press **Enter** to open a folder, or pick a WAV
and press **1** for cyan A or **2** for pink B. After loading, use **A**
or **J** to play. Press **Tab** to pick another track. With one gridded deck playing,
try **1** for Tape. Load the other deck and press **3** to blend.

The deck strips show transport, seconds left and effective BPM.
Waveforms start in deck colors. Press **N** in the mixer or Prep to
switch between deck colors and the frequency spectrum. The
quieter waveform below the scrolling detail shows your place in the
whole track. The next row has volume, low EQ and a peak meter. A moving
waveform can be silent with the fader down.

At 36 × 12 the browser keeps the selected result and compact controls.
At 80 × 24 the Breaking Hz crest fits above the decks. At 130 × 40
and 210 × 54 both headphone skulls and a five-line cassette fit too.
The artwork works in ordinary terminal cells. Each spindle follows its
own source position, holds on pause and follows the recorded playhead
during Repeat. The amber sampler lane and master meter stay below the decks.
Each gridded deck counts bars and beats from Grid Start. Four groups of
four steps mark sixteenths, with the current step tallest. Intro means the
playhead is before Grid Start. No grid means you can play normally and
use Prep to enable beat effects.

## Demo controls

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

An explicit folder takes priority over the last folder the browser opened
successfully. If neither is available, browsing starts in the current
directory. If a saved drive is unavailable, the browser shows a notice and keeps its
path for the next launch unless you open another folder. The browser remembers
the absolute path in `last-folder` next to the `prep` directory described
below. Demo mode leaves this setting alone.

The browser shows the current path, child folders marked `[DIR]` and WAVs
sorted by name. Open a folder with Enter or go up with Backspace, even
from an empty folder. Going up highlights the folder you left. If a folder
cannot open, the previous list and selection stay in place. While a folder
opens, moving the selection, editing the filter or choosing a WAV keeps
the displayed list. Browsing leaves playback, queued starts and pending
loads alone.

The player accepts stereo 16-bit
PCM, including 44.1 kHz files, and converts both channels to the output
device's sample rate. Tracks play to the end and then stop.
The loader analyzes the WAV and builds its waveform in the background.
Long tracks can take several seconds to load and must fit in memory.

| Key | Action |
| --- | --- |
| Tab | Open or close the browser |
| / | Filter folder and WAV names |
| Enter / Esc | Return from search to results |
| ↑ / ↓ | Select a result |
| Enter | Open the selected folder from results |
| Backspace | Go up one folder from results |
| 1 / 2 | Load the selected WAV into A / B from results |
| A / J | Play or pause A / B at the current position |
| S / K | Stop and return A / B to its cue |
| D / L | Queue A / B against the playing deck, or press again to cancel |
| T | Repeat two bars of the live mix |
| Y | In the mixer, switch the next queue request between bar (default) and beat |
| Z / M | Match A to B / B to A, snapping to the nearest beat if both play |
| V / N | In the mixer, cycle waveform views / switch spectrum and deck colors |
| G / H | Nudge synced A earlier / later |
| [ / ] | Nudge synced B earlier / later |
| F / ; | Open track prep for A / B |
| Q/W, E/R | Adjust A's volume and low EQ |
| U/I, O/P | Adjust B's volume and low EQ |
| ? | Open help from playback or results |
| Ctrl+C | Fade out and quit |

In help, use ↑ / ↓ to scroll and Esc or ? to return. Playback and armed
launches continue while help is open. Esc returns from results to the mixer.
Search accepts spaces, digits and punctuation, including ?.

### Play a live blend

1. Load a gridded WAV into A, press **A** and tap **1** partway through
   a beat. Press **2** to keep the reply, then **2** again to release.
   Try **5** or **6**. These gestures work with either deck alone.
2. While A plays, press **Tab**, pick a WAV and load B with **2**.
   Check its grid with **;**. In the mixer press **3**. B starts at
   Launch Cue or Grid Start on A’s next bar, using Re-pitch to match A.
   A zero incoming fader rises automatically. Press **3** again to finish.
3. When B takes over, load another track into silent A with **Tab**, then
   **1**. Try **Enter**, **8** or **9** to start the return. Press **B**
   to hold the band balance and **Enter** to finish from there.

A stopped partner needs a valid cue and both tracks need at least one
beat left at launch. Correct an incompatible cue with **C** or **X** in
Prep. Cancel an existing queue with **D** or **L** first. When both decks
already play, the blend keeps their positions. Match different tempos
with **Z** or **M** first. **Space** pauses only the playing decks and
resumes them together. **Esc** cancels a pending creative launch.

| Key | Live mixer action |
| --- | --- |
| Space | Pause the running decks or resume just those decks |
| Enter | Start Smart or queue a Smart finish on loop return |
| B | Hold the current low, mid and high balance while both records advance |
| 8 / 9 | Finish by the next bar with Quick or start a longer Journey |
| , / . | Trade highs / mids between decks while playing |
| X | Toggle automatic tape echo for trades, Smart and Journey |
| T | Arm a two-bar mix loop, cancel while armed or release at the next wrap |
| 1 | Throw the current audible beat into tape echo and a one-bar reply |
| 5 | Scatter the beat into syncopated quarter-beat slices |
| 6 | Bloom into a sustained, modulated reverb wash |
| 7 | Recall a Ghost of the outgoing deck from the last completed handoff |
| 2 | Lock the pending or playing reply in phase, or release into a tail |
| C | Bypass or restore Smart Master |
| Esc | Fade out effects, forget captures and hold the current band balance |
| 3 | Start a blend next bar, then press again to finish over two bars |
| ← / → | Move mids and choose A / B as the finish destination |
| ↑ / ↓ | Move highs toward B / A independently |
| 4 | Swap the bass on the next bar |
| Q/W, E/R and U/I, O/P | Trim volume and low EQ on A and B |
| ? | Show help |

#### Trade highs and mids

During the blend press **,** to bring B’s hats over A’s kick. Tap **.** on
an offbeat and **.** again on the snare. Press **T** and wait for
**Repeat**. Now **Enter** queues a Smart finish at the next wrap.
If you press **Enter** while **Armed**, the loop is canceled and Smart
starts right away.

Each tap trades the lead of one band over 20 ms, even mid-ramp. The
letters beside the bands show who leads. On small screens the number
shows that deck’s share of the band. Bass and destination stay put.
Use the arrows to fine-tune and **4** to queue the bass. During a finish,
press **B** before trading. During Repeat, release the loop first.

The player checks the next beat at each deck’s matched speed and volume.
If the requested band is too quiet, the mix stays put. Check the trim or
try again a beat later. Each frequency band can contain several instruments.
The outgoing band briefly feeds tape echo. A gap on the receiving deck
three quarters of a beat later makes room for a stronger reply. Loud
outgoing hits get less boost. Rapid taps share one accent. **X** stops
new sends and manual sampler gestures take priority.

#### Stay in a blend

Press **Enter** while playing. Smart heads for the other deck and
finishes within eight bars. Listen as the incoming rhythm joins the mix.
Press **B** when you want to stay there. Both records keep moving in time.
Use **←** or **→** to choose A or B and adjust mids, **↑** or **↓** to
adjust highs and **4** to trade bass. Press **Enter** to plan again from
the current sound and positions, even to return to the original deck.

While live, **Tip** shows a suggestion that updates each bar. The loader
measures bass, mid and treble energy on the selected WAV timeline,
including drift correction. The player compares half-bar windows on
both matched records for up to two bars on each side of a downbeat.
It also compares the first quarter of each beat (a sixteenth note)
across two bars on each side. A stray kick can survive a breakdown, so
the player checks whether the pulse persists across a majority of beats.
It checks bright attacks on odd and even beats separately to catch a
new backbeat.
Watch for incoming bass, fading outgoing bass, midrange space or a rhythm
change. A clear, sustained bass change takes priority over a brighter
percussion change. The countdown separates the bass swap from the point
when the other deck plays solo.

#### Choose the pace

- **8** takes you to the destination by the next bar. Quick adds no echo.
- **Enter** starts Smart. It takes up to eight bars and usually two when
  neither track has a clear change ahead. Repeated presses leave the plan
  alone. If you kept tapping through the exit, let a beat pass before you
  use Enter for the return. Use **8** to shorten a plan.
- **9** starts Journey. It aims for the 16th bar line and can wait up to
  the 32nd for a later change. An early bass swap leaves both decks in the
  mix. The incoming highs enter first. When there is room, the decks trade
  the midrange for four bars around the swap. Watch **MID A** and **MID B**.
  Press **B** to keep that balance or **T** to repeat what you heard.

Smart and Journey send short accents from the outgoing track into a
filtered, beat-synced tape echo. **X** stops new sends or turns them
back on. Existing tails decay. Manual sampler gestures take priority.
**X** keeps its setting until you quit the app.

All three moves shorten near a track end. They leave the playheads
running. The timing depends on the grids. Band changes can miss gradual
or syncopated entrances. The player cannot identify lyrics, separate
instruments, check key compatibility or guarantee a drop.

#### Repeat what you heard

Press **T** to hold the blend and arm a loop through the end of the
current bar. A tap exactly on a bar line includes the new bar. The player
waits for two complete live bars after loading or Clear. It needs room to
resume before either record ends. Press **T** again or **B** while armed
to stay live in Hold. A successful launch or finish before Repeat begins
cancels the pending loop. A rejected launch leaves it armed.

During Repeat, you hear the captured stereo mix with trims, effects and
mastering. The waveforms show each source at its replay position. The
meters and band shares follow the recording. A short ramp smooths each wrap.
Both live sources and the sampler wait at the seam. Steering, trims,
master changes and sampler commands are locked. **Space** pauses replay.
Press **T** to release at the next wrap. During a blend, **Enter**
releases and starts a new Smart finish there. **Esc** returns immediately, clears captures
and fades effects. **2** still
controls a single sampler reply during live playback.

#### Blend manually

Press **3** while playing. The first bar of the blend brings in highs
and some mids, then holds until you steer or finish. The cyan and pink
bars show each deck’s share of the lows, mids and highs. Compact mode
shows the leading deck and its share of each band. An **=** means an
even split. Watch the destination before pressing **3** again. Steering
locks during the finish. After the handoff, **3** opens the return blend.
The outgoing fader closes at handoff. Low EQ stays where you set it.

On the second **3**, watch for **Smooth** or **Drop** and the destination.
Both finishes take two bars. The loader measures bass and full-band power
in roughly 5 ms blocks. At Finish, the player checks the incoming record at
the matched midpoint downbeat. A sharp onset followed by two stronger beats
can trigger Drop. You’ll hear two short, tapered sixteenth-note repeats of
the outgoing deck just before the bass lands. The loudest of four recent
slices supplies both repeats. If all four are quiet, Finish switches to Smooth. Weak evidence, an isolated
hit, insufficient audio or an active reply keeps the smooth bass crossfade.
Manual gestures take priority. **Esc** cancels the finish. This depends on
accurate grids and can miss gradual or offbeat drops.

The bottom segments show A in cyan and B in pink after band blending,
volume and low EQ. L/M/H stand for low, mid and high. The center shows
output peak and dynamic gain reduction in dB. **Smart Master** starts enabled. It compares active 200 ms windows and
cuts only the louder deck by up to 4 dB. It never boosts quiet sections.
Sustained extra power from overlapping decks or effects can reduce the
mix by another 2 dB, easing back on solo. **C** bypasses both adjustments.
Peak protection stays on. These are power estimates, so use the trims
to fine-tune the balance by ear.

Tap **1**, **5** or **6** during a blend to sample what you hear from
both records. The reply starts on the next beat. Tap the same key again
during a reply to vary it. The amber waveform shows the repeating slices.
Press **2** before or during the reply to keep the sample and rhythm
through a handoff. It wraps four beats from its own start, even off the
bar. Up to two bars after it ends, **2** recalls it on the next beat.
Press **2** again to release it into a tail. **7** uses the outgoing deck’s
audible contribution during the finish and supports the same variation,
Keep and Clear controls. Ghost needs a complete audible beat during the
handoff. A muted deck or a last-instant Quick can leave no Ghost.
Captures stay in memory for this performance only.

### Prepare a track

Load a WAV onto either deck, then press **F** for A or **;** for B from
the mixer or browser. The prep view shows the waveform and the current
playhead, Grid Start, Launch Cue, BPM, and metronome state.

| Key | Action |
| --- | --- |
| ← / → | Seek backward / forward 10 ms |
| ↑ / ↓ | Seek forward / backward one second |
| PgUp / PgDn | Seek forward / backward ten seconds |
| Home / End | Jump to the start / end |
| Space | Play or pause |
| − / + | Lower / raise the prep deck's fader |
| G | Set Grid Start at the playhead |
| T | Enter BPM, optionally followed by Grid Start in seconds |
| B | Open the detected BPM for review |
| , / . | Move Grid Start 10 ms earlier / later |
| [ / ] | Move Grid Start one beat earlier / later |
| C | Set Launch Cue to the nearest trusted bar |
| X | Clear the explicit Launch Cue |
| M | Toggle the metronome |
| 0 | Make the nearest beat beat one, extending the grid back toward the start |
| 1–4 | Zoom to 8, 4, 1 or 0.25 seconds, or use the wheel over the waveform |
| P | Switch between pages and continuous scrolling |
| V / N | Toggle pixels where supported / switch colors |
| Y | Save the automatic grid or retry saving |
| ? / Esc | Open Help / leave prep |

Click or drag on the overview to seek. For steady 4/4 music at 95–155 BPM,
the loader looks for recurring kicks, estimates the bar start and corrects
sustained drift in memory. This can slightly change speed and pitch.
**Check beat 1** means the beat is usable but the bar start is uncertain.
Check the click early and late and use **0** to correct the bar rotation.
Automatic grids stay in memory until you edit or save them.

### Choose a grid at load time

Every load checks the original WAV for timing in the background. If the
detected tempo, Grid Start frame and drift correction agree with Saved,
the saved cue carries over automatically. If detection is unreliable, the
player uses Saved when available or leaves the grid unset for manual Prep.

When the timelines differ, compare **Automatic** and **Saved** before
loading. Use the arrows to select, **Enter** to load or **Esc** to cancel.
The other deck keeps playing. Volume and low EQ keys still work. If you
opened Search, Help or Prep during detection, finish there first.

- **Automatic** is selected by default and applies only to this load.
  Launch Cue starts unset, so launches use the detected Grid Start.
  Prep edits stay in memory until you press **Y** in Prep to replace the
  saved grid, drift correction and cue. This also clears the old cue if
  you haven't set a new one. Autosave resumes after a successful save.
- **Saved** restores the previous grid and cue. Older records use the
  original audio. Records with drift correction apply that correction once.

Reload if the record changed elsewhere. If it is unreadable, the player
leaves it untouched. Check the file and permissions, then reload before
saving. No WAV data is written.

### Review tempo and save Prep

Short tracks, weak pulses or competing tempos can leave the grid unset.
A separate estimate across up to six excerpts may suggest 60–200 BPM.
A suggestion alone does not enable sync.
When a saved grid has a different tempo, press **B** in Prep to review the
suggestion. Enter applies it at the saved Grid Start. The Launch Cue stays
at its saved time. Select it again if the new tempo puts it off the grid.

If the grid is unset, pause on a downbeat and press **T** or **G** to create the first grid.
Accept the prefilled BPM, edit it with Backspace, or type a tempo if the
field is empty. Enter saves the grid at the position where you opened the
editor. To specify a different start in seconds, enter both values, for
example `124.5 0.35`. Esc cancels. Once prepared, **G** moves Grid Start
and **T** keeps the saved anchor unless you enter a new one.

The metronome
accents the first beat of each bar and switches off when you leave prep or
open Help. Use the fader to hear the music with the click. Seek and
play/pause are blocked during a queued launch, and you cannot seek or
pause a deck while both decks play.

For a metered intro, place Grid Start at its first trusted downbeat. Set
Launch Cue there to include the intro, or seek to a later bar and press C
to skip it. For a beatless intro, anchor the grid on the first clear
downbeat. Cue selection and the metronome start at that anchor. Check the
click against the music near Grid Start and again late in the track.

Except for temporary Automatic choices, edits save automatically. The
record follows identical WAV contents across names, decks, and restarts. On macOS, records are under
`~/Library/Application Support/breaking-hz/prep`. On Linux, they are under
`$XDG_STATE_HOME/breaking-hz/prep` or `~/.local/state/breaking-hz/prep`.
If a save fails, check that the state directory is writable and press Y
to retry. WAV files remain untouched.

Both decks need grids for queueing, blending or tempo matching. Start the outgoing
deck and pause the incoming one before queueing. Switch timing with **Y**
before pressing **D** or **L**. Changing timing leaves an existing queue
alone. Pausing the reference or starting the incoming deck cancels the queue.
The incoming deck starts at its saved Launch Cue on the outgoing deck's
next reachable bar or beat and matches its effective BPM. An unset Launch Cue
uses Grid Start. If an edit puts a saved cue off the grid, seek and press
C to reselect a bar, or press X to clear it. A/J let both decks play independently.
Cancel any queue before using **Z** or **M**. With both decks running, the
matched deck may jump up to half a beat for phase alignment away from track
edges. With either paused, only the tempo changes. The mixer Cue keys return
the deck to Grid Start and reset its speed.

Re-pitch changes playback speed and pitch together. During an intro the
first marked downbeat is the first available bar. A queue request on an exact
boundary targets the following boundary. Editing either
grid or the saved cue while a launch is queued cancels the launch and
displays a notice.

The deck headers show effective BPM and label the reference, armed and
synced decks. Each nudge briefly changes the synced deck's speed by 5% for
100 ms. It keeps the resulting phase shift and returns to the matched
tempo. Cue or load resets the affected deck to its recorded rate.

Both mixer waveforms scroll through four seconds of playback under fixed
playheads a quarter of the way across. Taller views show low, mid and high
frequencies in purple, green and gold. Brighter grid lines mark bar starts.
Ghostty, Rex and Kitty use inline images at 36 × 18 or larger in the mixer
and 36 × 15 in Prep. Other terminals, tmux and screen use cells. At 12–17
rows, use **V** to cycle from the sixteenth-note counters to the classic
grid, with `│` for beats and `┃` for bars. Full-track overviews appear
from 14 rows and scrolling detail from 16 rows.

Sync uses re-pitch without key lock. Use the mixer for manual or automatic transitions. The browser only plays local files.

The first successful load in a session sets its fader to 100. Later loads
start at zero. Lower a playing deck's fader to zero and let the fade finish
before cueing or replacing it. Cancel a queued launch with D or L
before replacing either deck or cueing its reference. If the audio engine refuses a load,
the browser keeps its current selection. An unreadable or unsupported WAV
leaves its assigned deck untouched.

### Rehearse a three-track handoff

1. Load a WAV into A with **1** and another into B with **2**. Prepare their
   grids with **F** and **;**. Start A, arm B with **L**, and bring B up
   with **I** once it starts on A's bar.
2. While both play, search for the third WAV. Fade A down with **Q** until
   it reaches zero, then load the selected WAV onto A with **1**.
3. Prepare C's grid and launch cue on A with **F**, arm A with **D**, and bring A up
   with **W**. C starts on B's next bar and matches the tempo B carried
   from A. If the clicks or transients sit apart, nudge the synced deck
   earlier or later and listen after the rate settles.

## Verify

```sh
cargo fmt --all -- --check
cargo clippy --locked --all-targets -- -D warnings
cargo build --locked
cargo test --locked
cargo test --locked --all-targets
```

The offline suite compares both demo sources against eight bars of mixed
samples at multiple sample rates and buffer sizes. It checks the exact bass
entrance, fader endpoints, frequency-selective EQ, channel meters, roll
restarts, loop boundaries, and the quit fade. Generated local WAV fixtures
also check stereo resampling and duration, sample-accurate bar launches,
replacement protection, and outgoing audio through a three-track handoff.
Fractional-tempo fixtures also verify Re-pitch click alignment across 32
bars in both deck directions, nudge, cancellation and tempo carryover. The
prep tests also cover the compact view, cue restoration after reload at a
different device rate, and metronome timing early and late. Generated fixtures also check kick
phase against offbeat bass, automatic bar selection, drift correction,
beat queues, pause, waveform markers, graphics cleanup and hangup detection.
Grid choice tests cover both timelines, cancellation during playback,
keyboard focus, cue retention and stale saves.
Generated stereo WAVs exercise live mixer key dispatch, distinct effects,
muted-deck isolation, late Keep, both handoff directions, dry output after
Clear, cue alignment, track end and the 36 × 12 scene. Generated signals
also check off-bar wraps, Smooth and Drop timing, manual overrides,
Smart Master bypass, band meters and resizing through 72 × 24.
Unequal-tempo stereo tests check Smart in both directions, Hold and
replanning, Quick and Journey deadlines, loop seams, return positions,
pause, Clear and reentry.
Offscreen terminal tests exercise the browser and live mixer at
36 × 12, 80 × 24, 130 × 40 and 210 × 54. They check Unicode selection,
spindle motion, paused positions, cell waveforms and the space reserved
for inline images. These tests do not capture a live terminal or assess
sound quality.
The Linux and macOS pull-request jobs build the app and run the suite without
an audio device.

For a live check, repeat the transition in Ghostty on macOS and Linux and in
Rex on macOS. While the roll is active, shrink and expand the terminal. Check
that the roll keeps playing, the waveform view returns, the bass enters on
the queued downbeat, the cuts are clean, and quitting returns to a usable
shell.

On macOS, an eight-bar Rex rehearsal verified the overlap, bass swap, fade
to B alone and roll display at 36 × 12. Ghostty also verified mixer input.
Both restored the terminal settings on quit. Live Linux Ghostty playback
and a listening check on headphones or speakers are pending. To rehearse
Re-pitch in Rex, try both a small and a larger tempo correction with local
tracks. Check the reference and effective BPM on screen, then listen for
bar alignment, the pitch change and the result of a nudge.

For a local WAV check, compare automatic grids with the click, queue on
both timing settings and cancel a queue during playback. Open Help and
Prep and resize across the image thresholds while both decks run. Check for
leftover images. Close a Rex pane and disconnect the last Rex app separately
to confirm that audio stops.
