# VP8's encoding threads

Measurements taken on 2026-11-28: how many threads VP8 should be encoded on, at the speed
[encode-speed-2026-11.md](encode-speed-2026-11.md) chose (a fixed 2, `cpu_used` −2). Same clips,
bench and scoring as [encode-quality-2026-11.md](encode-quality-2026-11.md); the raw numbers are in
[`encode-threads-2026-11/results.csv`](encode-threads-2026-11/results.csv) and the runs in
[`bench.sh`](encode-threads-2026-11/bench.sh).

## Summary: one thread by default, four token partitions always

**On one thread VP8 sends the same picture or a better one, in up to a quarter fewer bits on
gameplay, for half the CPU.** It is the default from this change
(`SovEmu__Streaming__Video__Threads`, `1`). Frames are cut into four token partitions however many
threads encode them, so a decoder with several cores still decodes them side by side.

- **More threads mostly wait.** A profile of a snes9x session's worker on four threads put about a
  third of its CPU in two spin loops inside libvpx (`pause`, a load, a compare): a thread waiting
  for the one encoding the macroblock row above it. At console sizes there are few rows to share
  (14 at the SNES's 256×224 the profile ran at, 28 at 2×), so the threads spend more time waiting than encoding.
- **And they choose worse.** At the same target, four threads send 15–25% more bits on gameplay
  for the same picture: NES *Nova* 505 against 652 kbit/s at 2,500, SNES *Castle Platformer* 537
  against 672, GBC *uCity* 406 against 553. Where the rate is short, one thread's picture is much
  better: the Mega Drive scroll at 2× has 3.4% of its pixels visibly wrong at 2,500 kbit/s against
  7.5% on four threads, and 18.0% against 27.0% at 1,500. Nowhere is one thread worse by more than
  the runs' noise.
- **The partitions cost nothing.** One thread with four token partitions sends about 1% more bits
  than with one partition, so the stream keeps them for multi-core decoders.
- **Clients decode less.** libvpx's decoder, timed here as a stand-in for a client's, takes 10–20%
  less on the gameplay clips (the fewer bits), and the same on the scrolls.
- **The server encodes for a little longer, and spends half the CPU doing it.** Per frame, mean and
  p95, one thread against four (from the bench, which times encoding before it scores):

  | Clip | One thread | Four threads |
  |---|---|---|
  | GBC *uCity*, 320×288 | 1.6–1.8 / 3.3–3.5 ms | 1.4–1.6 / 2.2–2.9 ms |
  | NES *Nova*, 512×448 | 2.3–2.6 / 3.6–4.4 ms | 2.1–2.2 / 3.1–3.4 ms |
  | SNES *Castle Platformer*, 512×448 | 2.1 / 3.2–3.5 ms | 2.0–2.1 / 2.7–2.8 ms |
  | Mega Drive scroll, 640×448 | 6.5–7.1 / 11.5–12.8 ms | 3.9–4.5 / 6.1–6.8 ms |
  | PS1 scroll, 320×240 (1×) | 3.5–4.2 / 4.9–6.3 ms | 2.5–2.9 / 3.5–3.9 ms |

  The CPU the encoder takes a frame, measured separately (`getrusage` over the same frames):
  NES 2.4 against 4.3 ms, SNES 2.3 against 4.4 ms, Mega Drive 5.7 against 9.5 ms. A server
  running several games at once has that many more cores free.

**Where one thread costs**: on the largest frames, the Mega Drive's 640×448 at 2× most of all, a
frame takes about 2.5 ms more to encode, which reaches the player as that much more latency. An
admin who would rather pay CPU and bits for it sets `SovEmu__Streaming__Video__Threads` to `2` or
`4`.

## The startup encoder test

The server prices each codec from its startup encoder test (`sovemu-worker encoders`), and
never chooses an encoder that failed it. On this 4-core VM, VP8 failed it from speed 2 on
(`main` since the speed change), whatever its threads: its picture was a noisy 3D scene at
every size, on which VP8 took 4–5 ms a frame at 256×224 and 14–30 ms at 640×448, so it ran out of
its 2.5 seconds before 1280×720, and an encoder that ran out of time did not work at all. A
server like this one stopped sending VP8 to any client that also takes H.264.

| VP8 in the startup test | 256×224 | 640×448 | 1280×720 | Works |
|---|---|---|---|---|
| Speed 8, 4 threads (before the speed change) | 2.0–2.3 ms | 6.1 ms | 13.3 ms | yes |
| Speed 2, 4 threads, 3D scene everywhere | 3.9–4.8 ms | 13.5–15.2 ms | not reached | no |
| Speed 2, 1 thread, 3D scene everywhere | 6.7–7.1 ms | 30 ms or not reached | not reached | no |
| Speed 2, 1 thread, game-like 2D at the console sizes | 2.1–2.8 ms | 5.2–6.1 ms | too slow | yes, up to 640×448 |

From this change the two console sizes are timed on a 2D game's picture (flat tiles and sprites
scrolling, doubled to 2×2 blocks at 640×448, as the 2D systems are sent), which puts VP8 where
the captured games put it (the Mega Drive scroll at 2×: 6.5 ms); 1280×720 keeps the 3D scene. An
encoder that runs out of time after finishing a size works at the sizes it finished
(`too_slow_at` names the one it did not), and the server does not send it for a game nearer that
size than one it finished.

## How it was measured

- **Clips**: `nes-nova`, `snes-castle`, `gbc-ucity`, `megadrive-240p-scroll` and
  `psx-240p-scroll` from `scripts/encode-quality-captures.sh`, 1,800 frames each.
- **Sizes**: each at the size sessions encode it: 2× for NES, SNES, GBC and Mega Drive
  (`default_prescale`), 1× for the PlayStation.
- **Settings**: the session's, VP8 at `cpu_used` −2, at 1,500, 2,500 and 5,000 kbit/s, on 1, 2 and
  4 threads (the bench's `--threads`).
- **Machine**: a 4-core x86_64 cloud VM. Encode times are a single run (`--timing-runs 1`), so
  read them to about ±10%.
- **The profile**: `perf record -e cpu-clock:u --call-graph dwarf` on the worker of a
  `frame_pacing` session (`SOVEMU_BENCH_CORE`, `SOVEMU_BENCH_ARGS="--video-codec vp8"`), snes9x
  playing *Castle Platformer*.
