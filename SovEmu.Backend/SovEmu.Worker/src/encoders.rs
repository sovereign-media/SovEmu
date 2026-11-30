//! `sovemu-worker encoders`: which video encoders work on this host, and what a frame costs
//! with each.
//!
//! The server runs this once at startup, before any game can start (codecs only ever load in
//! workers), and keeps the answer: it orders the codecs it offers a client by it. As Sovereign's
//! startup probe, an encoder's presence is not proof that it works, so each one is run for
//! real; unlike it, each is also timed.
//!
//! Every encoder runs exactly as a session would run it (the same settings, the same threads:
//! VP8's speed and threads are the server's, `--video-cpu-used` and `--video-threads`),
//! on a moving picture like a game's at that size (see [`SIZES`]), and the time measured is the
//! whole step a session pays: colour conversion and the encode. They run one after another, never side by side, so one encoder's threads do not slow
//! another's timing. The whole test fits a budget (`--budget-ms`, 10 seconds): each encoder has
//! an equal share. One still running when its share is up works at the sizes it finished and is
//! reported too slow at the one it was on (`too_slow_at`), which the server will not send it at;
//! one that finished no size does not work.
//!
//! The encoders are libvpx's VP8 and VP9 (#342), each with the session's settings for it. H.264
//! was removed (sovereign-media/SovEmu#336).

use std::io::Write;
use std::sync::mpsc;
use std::time::{Duration, Instant};

use anyhow::Result;
use serde::Serialize;
use sovemu_media::{Vp8Config, VpxEncoder};

/// The sizes timed, and the picture at each: a 2D console's at 1× and at 2× (a Mega Drive's
/// 320×224 doubled, as the 2D systems are sent by default), and 720p for a 3D system scaled up.
/// A 2D game's picture, flat colour that scrolls, costs an encoder a fraction of a 3D scene's:
/// timed on a 3D scene, VP8 on one thread took 30 ms a frame at 640×448 where a Mega Drive
/// game's scroll takes 6.5.
const SIZES: [(u32, u32, Scene); 3] =
    [(256, 224, Scene::Console(1)), (640, 448, Scene::Console(2)), (1280, 720, Scene::ThreeD)];

/// What a size's picture looks like.
#[derive(Debug, Clone, Copy)]
enum Scene {
    /// A 2D game's: tiles of flat colour scrolling, sprites over them, each pixel this many
    /// pixels across.
    Console(u32),
    /// A 3D game's: textured blocks that scroll, with a little noise.
    ThreeD,
}
/// Frames encoded at each size before timing starts: the keyframe, and an encoder settling.
const WARM_UP: usize = 6;
/// Frames timed at each size.
const TIMED: usize = 60;
/// Different pictures the frames cycle through.
const PICTURES: usize = 12;
/// The bitrate tested at, kbit/s: a stream's default start.
const KBPS: u32 = 5000;
/// How long past its deadline an encoder is waited for, for the frame being encoded as the
/// deadline passes. It comes out of the encoder's share, so the test ends within its budget.
const PATIENCE: Duration = Duration::from_millis(100);

/// One size's result for an encoder.
#[derive(Debug, Serialize)]
struct Timing {
    width: u32,
    height: u32,
    /// Frames timed.
    frames: usize,
    /// Milliseconds a frame, on average and at the 95th percentile.
    mean_ms: f64,
    p95_ms: f64,
}

/// One encoder's result.
#[derive(Debug, Serialize)]
struct Encoder {
    /// `vp8` or `vp9`.
    codec: &'static str,
    /// `libvpx`.
    encoder: &'static str,
    /// It encodes on a GPU.
    hardware: bool,
    /// CPU threads a frame is encoded on; none for a GPU's encoder.
    threads: Option<u32>,
    works: bool,
    /// Why it does not work (it did not open, failed, held frames back, or finished no size in
    /// time), or, when it works, why it stopped short of the last size.
    error: Option<String>,
    /// A row for each size it finished.
    timings: Vec<Timing>,
    /// The size it ran out of time at, having finished the ones before: sessions are not sent
    /// with it at that size.
    too_slow_at: Option<(u32, u32)>,
}

#[derive(Debug, Serialize)]
struct Report {
    encoders: Vec<Encoder>,
    /// How long the whole test took, and how long it was given.
    took_ms: u64,
    budget_ms: u64,
}

/// An encoder to test.
#[derive(Debug, Clone, Copy)]
enum Candidate {
    Vp8,
    Vp9,
}

impl Candidate {
    /// Every encoder a session could use on this platform, in the order they are tested.
    fn all() -> Vec<Self> {
        vec![Self::Vp8, Self::Vp9]
    }

    fn describe(self, config: &Vp8Config) -> Encoder {
        let (codec, encoder, hardware, threads) = match self {
            Self::Vp8 => ("vp8", "libvpx", false, Some(config.threads)),
            Self::Vp9 => ("vp9", "libvpx", false, Some(config.threads)),
        };
        Encoder {
            codec,
            encoder,
            hardware,
            threads,
            works: false,
            error: None,
            timings: Vec::new(),
            too_slow_at: None,
        }
    }
}

/// Frame `n` of a `width` × `height` picture of `scene`.
fn picture(width: u32, height: u32, scene: Scene, n: u32) -> Vec<u8> {
    match scene {
        Scene::Console(scale) => console_picture(width, height, scale.max(1), n),
        Scene::ThreeD => scene_3d(width, height, n),
    }
}

/// A 2D game's picture: 16-pixel tiles from a palette of twelve flat colours, scrolling two
/// pixels a frame, with eight 16-pixel sprites moving over them; each pixel `scale` across.
fn console_picture(width: u32, height: u32, scale: u32, n: u32) -> Vec<u8> {
    const PALETTE: [[u8; 3]; 12] = [
        [24, 24, 40],
        [40, 96, 200],
        [80, 160, 72],
        [200, 172, 96],
        [232, 232, 232],
        [168, 48, 48],
        [56, 56, 88],
        [120, 200, 240],
        [248, 184, 0],
        [104, 64, 32],
        [0, 120, 112],
        [216, 112, 160],
    ];
    let (w, h) = (width / scale, height / scale);
    let colour = |x: u32, y: u32| -> [u8; 3] {
        for i in 0..8u32 {
            let (sx, sy) = ((i * 37 + n * (1 + i % 3)) % w, (i * 53 + n * (i % 2 + 1)) % h);
            if x.wrapping_sub(sx) < 16 && y.wrapping_sub(sy) < 16 {
                let ring = (x - sx).min(15 - (x - sx)).min(y - sy).min(15 - (y - sy));
                return PALETTE[if ring < 2 { 0 } else { (i as usize + 4) % 12 }];
            }
        }
        let (tx, ty) = ((x + n * 2) / 16, y / 16);
        PALETTE[((tx * 7 + ty * 13 + (tx ^ ty)) % 12) as usize]
    };
    let mut out = Vec::with_capacity((width * height * 4) as usize);
    for y in 0..height {
        for x in 0..width {
            let [r, g, b] = colour((x / scale).min(w - 1), (y / scale).min(h - 1));
            out.extend_from_slice(&[r, g, b, 255]);
        }
    }
    out
}

/// A 3D game's scene: textured blocks that scroll, with a little noise.
fn scene_3d(width: u32, height: u32, n: u32) -> Vec<u8> {
    let mut out = Vec::with_capacity((width * height * 4) as usize);
    for y in 0..height {
        for x in 0..width {
            let (sx, sy) = (x + n * 3, y + n);
            let block = ((sx / 16) * 73 + (sy / 16) * 151) % 251;
            let texture = ((sx * 7) ^ (sy * 13)) % 61;
            let noise =
                (x.wrapping_mul(2_654_435_761).wrapping_add(y * 40_503 + n * 9_973) >> 13) % 9;
            let v = (block + texture + noise) as u8;
            out.extend_from_slice(&[v, v.wrapping_mul(3), v.wrapping_add(90), 255]);
        }
    }
    out
}

/// What a test thread tells the main one.
enum Progress {
    Timing(Timing),
    Done(Result<Option<(u32, u32)>, String>),
}

/// Runs one encoder over every size until `deadline`, reporting each size as it finishes.
/// `Ok(Some(size))`: it ran out of time at `size`, having finished the sizes before it.
fn test(
    candidate: Candidate,
    config: Vp8Config,
    pictures: &[Vec<Vec<u8>>],
    deadline: Instant,
    progress: &mpsc::Sender<Progress>,
) -> Result<Option<(u32, u32)>, String> {
    let mut encoder = match candidate {
        Candidate::Vp8 => VpxEncoder::new(Vp8Config { bitrate_kbps: KBPS, ..config }),
        Candidate::Vp9 => VpxEncoder::vp9(Vp8Config { bitrate_kbps: KBPS, ..config }),
    };
    for (i, (&(width, height, _), frames)) in SIZES.iter().zip(pictures).enumerate() {
        let mut times = Vec::with_capacity(TIMED);
        for n in 0..WARM_UP + TIMED {
            if Instant::now() >= deadline {
                if i == 0 {
                    return Err("ran out of time: too slow to be of use".into());
                }
                return Ok(Some((width, height)));
            }
            let rgba = &frames[n % frames.len()];
            let from = Instant::now();
            let encoded = encoder.encode(rgba, width, height);
            let took = from.elapsed();
            encoded.map_err(|e| e.to_string())?;
            if n >= WARM_UP {
                times.push(took.as_secs_f64() * 1000.0);
            }
        }
        times.sort_by(f64::total_cmp);
        let timing = Timing {
            width,
            height,
            frames: times.len(),
            mean_ms: round(times.iter().sum::<f64>() / times.len() as f64),
            p95_ms: round(times[(times.len() * 95 / 100).min(times.len() - 1)]),
        };
        let _ = progress.send(Progress::Timing(timing));
    }
    Ok(None)
}

/// To a hundredth of a millisecond.
fn round(ms: f64) -> f64 {
    (ms * 100.0).round() / 100.0
}

/// Runs the test and prints its report. `vp8` and `vp9` are how sessions encode each (their
/// bitrate aside).
pub(crate) fn run(budget_ms: u64, vp8: Vp8Config, vp9: Vp8Config) -> Result<()> {
    // Drivers may print to stdout; the JSON report must be the only thing on it.
    let mut out = sovemu_retro_host::take_stdout()?;
    let started = Instant::now();
    let budget = Duration::from_millis(budget_ms);
    let pictures: std::sync::Arc<Vec<Vec<Vec<u8>>>> = std::sync::Arc::new(
        SIZES
            .iter()
            .map(|&(w, h, scene)| (0..PICTURES as u32).map(|n| picture(w, h, scene, n)).collect())
            .collect(),
    );

    let candidates = Candidate::all();
    let mut encoders = Vec::with_capacity(candidates.len());
    for (i, candidate) in candidates.iter().copied().enumerate() {
        let config = match candidate {
            Candidate::Vp8 => vp8,
            Candidate::Vp9 => vp9,
        };
        let mut result = candidate.describe(&config);
        // An equal share of what is left: an encoder that fails at once leaves its share to
        // the rest. The wait past the deadline comes out of it.
        let left = budget.saturating_sub(started.elapsed());
        let share = left / (candidates.len() - i) as u32;
        let deadline = Instant::now() + share.saturating_sub(PATIENCE);
        let (tx, rx) = mpsc::channel();
        let pictures = pictures.clone();
        // On a thread of its own, so an encoder stuck inside its library cannot hold the
        // report up: it is left behind, and ends with the process.
        std::thread::spawn(move || {
            let done = test(candidate, config, &pictures, deadline, &tx);
            let _ = tx.send(Progress::Done(done));
        });
        // A little past the deadline, for the frame being encoded as it passes.
        let patience = deadline + PATIENCE;
        loop {
            match rx.recv_timeout(patience.saturating_duration_since(Instant::now())) {
                Ok(Progress::Timing(timing)) => result.timings.push(timing),
                Ok(Progress::Done(Ok(too_slow_at))) => {
                    result.works = true;
                    if let Some((w, h)) = too_slow_at {
                        result.error = Some(format!("too slow at {w}×{h}: ran out of time"));
                    }
                    result.too_slow_at = too_slow_at;
                    break;
                }
                Ok(Progress::Done(Err(why))) => {
                    result.error = Some(why);
                    break;
                }
                // Still inside a frame past its deadline and the wait: too slow at the size it
                // was on, having finished the ones before (a slow 720p frame on a loaded machine
                // is not an encoder that fails), or, with none finished, of no use.
                Err(_) => {
                    if let Some(&(w, h, _)) = SIZES.get(result.timings.len())
                        && !result.timings.is_empty()
                    {
                        result.works = true;
                        result.too_slow_at = Some((w, h));
                        result.error = Some(format!("too slow at {w}×{h}: ran out of time"));
                    } else {
                        result.error = Some("ran out of time: it stopped answering".into());
                    }
                    break;
                }
            }
        }
        encoders.push(result);
    }

    let report = Report { encoders, took_ms: started.elapsed().as_millis() as u64, budget_ms };
    writeln!(out, "{}", serde_json::to_string_pretty(&report)?)?;
    out.flush()?;
    // A stuck encoder's thread may still be running: leave without waiting for it.
    std::process::exit(0);
}
