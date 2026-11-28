# Button to photon on a Fire TV Stick

Measurements for sovereign-media/SovEmu#311 and #315, towards #278, taken on 2026-11-28: how long it takes
from a button being pressed to the picture changing on a TV, through SovEmu's Android TV app on a
Fire TV Stick (the slowest client measured so far), against the target in
[ARCHITECTURE.md](../ARCHITECTURE.md#latency-target) of under ~80 ms on a good network. The target
leaves out the game's own lag (run-ahead is what hides that), so the game's lag is measured on its
own and subtracted. The per-press readings are in
[`button-to-photon-firetv-2026-11/presses.csv`](button-to-photon-firetv-2026-11/presses.csv), and
how to take them again in [`commands.md`](button-to-photon-firetv-2026-11/commands.md).

## Summary: 217–242 ms, of which the app accounts for 36

**A press takes a median of 242 ms to reach the screen with run-ahead off, and 217 ms with it
on.** After the game's own lag, SovEmu, the stick, the controller and the TV together take about
140–160 ms (off) and 135–150 ms (on): nearly twice the 80 ms target.

**The app's own stats account for 36 ms of that** (input round trip, network, jitter buffer and
decode). **The other ~100–115 ms is outside what the app measures.** #315 split it (see
[Where the rest goes](#where-the-rest-goes)):

| Part | ms | How it was found |
|---|---|---|
| The stick's display path: render, GPU draw, compositor | ~58 | SurfaceFlinger's timings and a GPU timer |
| The controller, its Bluetooth link and the stick's Bluetooth stack | ~40–50 | By elimination |
| The TV in game mode | ~10–20 | Game mode verified on; typical figure, not filmed |

**None of it is SovEmu's to win back.** The display path is mostly Android's own, and the one
saving on offer (a smaller surface, ~4 ms) costs sharpness on every frame. The input side happens
before Fire OS's input system has the press: the app sends it 3 ms after that. The remedy is
hardware: a controller with its own 2.4 GHz USB receiver, or a wired one.

**Run-ahead 1 saves about 25 ms**, close to the one frame (16.6 ms) it should, within the ±8 ms
the readings carry.

| Run | Presses | Median | Middle half | Range | Game's own lag | Left after the game's lag |
|---|---|---|---|---|---|---|
| Run-ahead off | 27 | **242 ms** | 234–250 | 213–275 | 83–100 ms | ~140–160 ms |
| Run-ahead 1 | 27 | **217 ms** | 204–229 | 204–254 | 67–83 ms | ~135–150 ms |

Still unmeasured: the TV's own lag, filmed from a local source, and a run with a controller that
doesn't use the stick's Bluetooth. Neither changes what SovEmu does.

## The test screen

Artemio's 240p Test Suite, SNES build (`240p Test Suite.sfc`, from `scripts/fetch-free-roms.sh`),
on snes9x: **Test Patterns → Color & Black → White & RGB Screen**. R moves the whole screen to the
next colour and L to the previous one, so every press changes the whole picture, the easiest change
to see on film. (A opens a small RGB editor in the corner instead.) From the main menu: A, A,
Down ×7, A.

## The game's own lag

`sovemu-worker headless` runs the same core and ROM with no server, one emulated frame per step
(16.64 ms at the SNES's 60.10 Hz), and saves every frame. Four presses of R at each setting:

| Run-ahead | Frames to the change | Game's own lag |
|---|---|---|
| 0 | 5, 6, 6, 6 | 5–6 frames, 83–100 ms |
| 1 | 4, 5, 5, 5 | 4–5 frames, 67–83 ms |
| 2 | 3, 4, 4, 4 | 3–4 frames, 50–67 ms |

- **The screen reacts to the press, not the release**: holding R for 1, 2, 6 or 16 frames changes
  the screen at the same frame. Holding a bumper on the TV confirmed the same through the app.
- **This screen is slow for the suite**: its Controller Test shows a press in 3 frames. The colour
  screen is still the one to film, because the Controller Test changes only a word.

## Method on the TV

- **Server**: `main` at `f6bb737` on a Mac on the same LAN as the stick (host to host over UDP, no
  TURN), with `SovEmu__Systems__snes__RunAhead` set to 0 and then 1.
- **Device**: Fire TV Stick AFTMA08C15 (MediaTek MT8696), its display 1920×1080 at 59.94 Hz.
  Decoders: VP8, VP9 and AV1 in software, H.264 and H.265 in hardware; the stream was VP8 (libvpx),
  512×448 (the 2× pre-scale).
- **App**: the release build of `:apps:firetv`, compiled with `cmd package compile -f -m
  speed-profile`. The stats overlay was off while filming: a take with it on is in the CSV but not
  counted (it came out 13 ms faster, within the noise, so the overlay made no difference that
  shows).
- **Controller**: Xbox Wireless Controller over Bluetooth. The bumper (LB or RB) was pressed.
- **TV**: game mode requested by the app; the TV doesn't report whether it is on, but its own
  settings showed it on for that input.
- **Camera**: a Pixel 11 in slow motion at 1/8 (240 fps capture, 4.17 ms a frame), side-on to the
  bumper with the TV behind it, pulled from the phone over `adb` unchanged.
- **Presses**: about 30 per run at uneven intervals, each a fast tap from 2 cm above the bumper.

### Counting

- **The change**: the first frame where a patch of the TV that the hand never crosses starts to
  take the new colour.
- **The press**: the first frame where the fingertip is on the bumper, read by eye from strips of
  every third frame (so each reading is good to about ±1.5 frames, ±6 ms). With a fast tap, the
  bumper clicks within a frame or two of that. A press where the finger was already resting on
  the bumper is left out, because its click can't be seen (an Xbox bumper has a light first part
  to its travel): 2 of 29 presses with run-ahead off and 6 of 33 with it on.
- **Time from timestamps, not frame counts**: the Pixel drops 8 frames at a time every 0.6–0.8 s
  in some clips, and the timestamps carry those gaps.

Two takes were not usable and are not in the results: one with the controller facing the camera
(the finger hid the bumper), and one where the finger rested on the bumper before each press.

## What the app sees

The stats overlay during the run-ahead off session
([`overlay.csv`](button-to-photon-firetv-2026-11/overlay.csv)):

| Stat | Value |
|---|---|
| Estimated button→pixel | 36 ms |
| Measured button→frame | 19 ms |
| Input round trip | 16 ms (p95 24) |
| Network RTT | 7.0 ms |
| Jitter buffer | 0.4 ms |
| Decode | 1.5 ms (VP8, libvpx in software) |
| Video | 512×448 at 57 fps |
| TV game mode | Asked; the display does not report status |

On the server, the session was clean: 59.0 fps, no overruns or dropouts, encode 1.1 ms mean.

## Where the rest goes

Measured for #315 on the same stick, server and screen, from read-only checks and test builds of
the app that were never merged.

### The stick's display path: ~58 ms

`dumpsys SurfaceFlinger --latency` for the video layer, three samples of 126 frames, and a test
build with `glFinish()` around the draw:

| Frame arrives in the app → | ms |
|---|---|
| swap requested (texture upload, draw, a free buffer) | ~16 |
| the GPU finishes drawing | ~19 |
| on the display | ~24 |
| **Total** | **~58** |

- **24 ms is SurfaceFlinger's minimum**, not a full queue: a ready buffer waits on average half a
  refresh for the next composition, then a refresh for the display. Stamping frames with their
  arrival time (`EglRenderer`'s `usePresentationTimeStamp`) so the compositor could drop stale ones
  changed nothing (24.0 ms before and after).
- **The draw takes ~10 ms** (p90 11.5): one quad over a 1440×1080 viewport, about 6.4 ns a
  fragment. Uploading the decoded frame's planes takes another 2–3 ms.
- **Drawing into a 4× surface (1024×896)** and letting the display hardware scale it would save
  about 4 ms, perhaps 5–8. The hardware scaler is bilinear, so every frame would lose its sharp
  pixels. Not worth it.
- 123 of 125 frames were shown one refresh apart (16.68 ms, 59.94 Hz): the 60.10 fps stream
  costs an occasional held frame, not a standing delay.

### The input side: ~40–50 ms, before the app

- **By elimination**: the filmed 217 ms (run-ahead 1), less the game's lag, the overlay's figures,
  the display path and the TV in game mode.
- **Fire OS and the app add ~3 ms.** A test build logged each press's age (`KeyEvent.eventTime`,
  when the input system received it) when the app got it and when the input pump sent it, over 95
  presses: 2 ms and 3 ms at the median (p90 6 and 10, max 24 and 25). So the time goes in the
  controller, its Bluetooth link or the stick's Bluetooth stack, none of which the app can see.
- **Not the controller's firmware**: after updating it (Xbox Accessories), a filmed run of 33
  presses gave the same median, 217 ms (middle half 217–229, range 204–292).
- **The link is otherwise clean**: Wi-Fi at 5 GHz, −40 dBm, 1.2 Gbit/s; no Bluetooth audio. Fire OS
  had been scanning for Bluetooth LE devices continuously since boot (~32 h), which shares the
  radio with the controller. Possible, not proven, and not something an app can stop.
- **What helps**: a controller with its own 2.4 GHz USB receiver on the stick through OTG, or a
  wired one, bypasses the stick's Bluetooth. Run-ahead 2 hides one more frame (~17 ms) of
  whatever the cause, for more CPU on the server. The Android app's **Check latency**
  (sovereign-media/SovEmu.Android#139) shows how often a controller reports, which tells players
  when a different controller would help.
