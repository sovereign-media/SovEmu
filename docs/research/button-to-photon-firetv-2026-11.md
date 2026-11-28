# Button to photon on a Fire TV Stick

Measurements for sovereign-media/SovEmu#311, towards #278, taken on 2026-11-28: how long it takes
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
decode). **The other ~100–115 ms is outside what the app measures**: after a decoded frame is
handed to Android, or before the press reaches the app. The likeliest causes, largest first:

1. **The TV.** The app asks for game mode, but this TV does not report whether it switched
   ("Display does not report status"). A TV outside game mode often adds 50–100 ms on its own.
2. **The stick's display pipeline**: Android's compositor and buffering between the decoded frame
   and the HDMI output, and a 60.10 fps game on a 59.94 Hz display.
3. **The Bluetooth controller and Fire OS's input path**, typically 5–15 ms.

**Run-ahead 1 saves about 25 ms**, close to the one frame (16.6 ms) it should, within the ±8 ms
the readings carry.

| Run | Presses | Median | Middle half | Range | Game's own lag | Left after the game's lag |
|---|---|---|---|---|---|---|
| Run-ahead off | 27 | **242 ms** | 234–250 | 213–275 | 83–100 ms | ~140–160 ms |
| Run-ahead 1 | 27 | **217 ms** | 204–229 | 204–254 | 67–83 ms | ~135–150 ms |

Next, in that order: the TV's own lag, filmed the same way from a local source; then the stick's
display path, which needs a measurement inside the app (when a decoded frame is presented, against
when it was received).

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
- **TV**: game mode requested by the app; the TV doesn't report whether it is on.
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
