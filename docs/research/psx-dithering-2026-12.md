# PlayStation dithering and the stream

Measurements taken on 2026-12-01: whether PlayStation games stream better with the console's
dithering, or with Beetle PSX's 32-bit colour and dithering off. Same bench and scoring as
[encode-quality-2026-11.md](encode-quality-2026-11.md); the raw numbers are in
[`psx-dithering-2026-12/results.csv`](psx-dithering-2026-12/results.csv), the scene in
[`scene.py`](psx-dithering-2026-12/scene.py) and the run in
[`bench.sh`](psx-dithering-2026-12/bench.sh).

## Summary: 32-bit colour without dithering, on a GPU

**The console's dither grain is what the encoder spends its bits on, and it is smeared on the way
anyway.** Dithered, VP9 took all of the bitrate it was given and still drew 14–18% of pixels
visibly wrong. Smooth, it settled at about 1,180 kbps with 1% wrong, and decoded in well under
half the time. From this change, a server with a hardware GPU draws PlayStation games in 32-bit
colour with dithering off (`beetle_psx_hw_depth=32bpp`, `beetle_psx_hw_dither_mode=disabled`,
the system's `gpu_options`). Without a GPU, Beetle's software renderer keeps the console's look.

| Picture (VP9, console size) | Allowed | Sent | Visibly wrong (ΔE2000 > 2.3) | Mean ΔE2000 | PSNR Y | Decode |
|---|---|---|---|---|---|---|
| Dithered 16-bit (the console) | 1,000 kbps | 993 kbps | 18.3% | 1.67 | 42.8 dB | 0.47 ms |
| Dithered 16-bit | 5,000 kbps | 4,951 kbps | 14.4% | 1.52 | 47.5 dB | 1.28 ms |
| Banded 16-bit (no dithering) | 5,000 kbps | 1,944 kbps | 2.4% | 0.77 | 52.1 dB | 0.66 ms |
| Smooth 32-bit (no dithering) | 1,000 kbps | 992 kbps | 1.1% | 0.63 | 54.1 dB | 0.45 ms |
| Smooth 32-bit | 5,000 kbps | 1,181 kbps | 1.0% | 0.61 | 54.5 dB | 0.49 ms |

- **Smooth at 1,000 kbps is closer to what the emulator drew than dithered at 5,000.** That is the
  case that matters on a weak connection or remote play, where the stream sits low.
- **The dither does not survive the stream.** Converting to 4:2:0 alone, before any encoder, puts
  11% of the dithered picture's pixels visibly off (the smooth one's floor: 0.8%), because
  the pattern alternates within each 2×2 block whose colour 4:2:0 keeps once. What a player sees
  of the "authentic" grain is already a smear of it.
- **Banding is not the alternative.** Dithering off at 16 bits streams cheaply too, but shows the
  console's colour steps as bands: the two options go together.
- **VP8 agrees**: dithered, it sent 2,146 kbps at a 5,000 target and drew 14.8% wrong; smooth,
  805 kbps and 1.1%.

## Why on a GPU only

Beetle reads its colour depth only in its OpenGL and Vulkan renderers (its source's
`rhi/rhi_lib_gl.c`), and SovEmu uses OpenGL only on a hardware GPU.
On Mesa's software renderer, Beetle's own software renderer is faster, and it draws 16-bit colour
as the console did. Dithering off without the 32 bits would only trade the grain for bands, so
software keeps the dithering.

## What this does not show

- **The scene is synthetic, and a worst case.** It is dithered from edge to edge; a game dithers
  its shaded and blended polygons, and its plain textures and 2D layers are not dithered. A real
  game saves less, in proportion to how much of its picture is dithered.
- **The options were not seen changing a game's frames.** None of the free content dithers: the
  240p Test Suite's PS1 port draws 2D sprites, and OpenBIOS's start-up cube is flat-shaded (both
  gave the same frames with dithering on and off, in both renderers). PSYQo's `torus` and `teapot`
  examples, which dither, run under OpenBIOS but draw nothing. Check a real game once on a GPU.

## How it was measured

**Scene.** `scene.py` draws ten seconds (600 frames) at the PS1's 320×240 like a 3D game: a dusk
sky whose gradient drifts as the camera tilts, a floor lit by a sweeping light, and a large shaded
ball moving in front. It renders the same frames three ways: 16-bit with the PS1 GPU's 4×4 dither
matrix added before each channel is cut to 5 bits (fixed to the screen, as the console's is),
16-bit without it, and 8 bits a channel. The 240p Test Suite comes first for measurements
([test-roms.md](../../.claude/rules/test-roms.md)), but nothing in it dithers.

**Bench.** `encode_quality bench` encoded each clip through the session's encoders (VP9 and VP8,
the session's settings) at 1,000, 2,500 and 5,000 kbps, at 1× (PlayStation's default) and 2×
prescale, decoded every frame and scored it against that clip's own frames: what each version
of the emulator's picture loses on the way to the player. The table shows 1×.

**Machine**: a 4-core Intel Xeon at 2.1 GHz (a cloud container), Linux, libvpx 1.14.0, Rust
1.100.1. Encode and decode times are this machine's: compare them with each other, not with the
earlier reports' Apple M4 Pro.
