//! Which video encoders work on this host and what a frame costs with each, found once at
//! startup.
//!
//! As for the GPU ([`crate::gpu`]), presence is not proof: the server runs `sovemu-worker
//! encoders`, which runs every encoder for real on a moving picture and times it, and keeps the
//! answer. (The server never loads a codec itself; the test runs in a worker like everything
//! else that does.) The server waits for it before it listens, so no game starts without it,
//! and the whole test may take at most [`BUDGET`].

use std::path::Path;
use std::process::Stdio;
use std::time::{Duration, SystemTime};

use serde::{Deserialize, Serialize};

/// The longest the whole test may take.
pub const BUDGET: Duration = Duration::from_secs(10);
/// How long past [`BUDGET`] a worker that has not answered is given before it is stopped.
const GRACE: Duration = Duration::from_secs(3);

/// One picture size's result for an encoder.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Timing {
    pub width: u32,
    pub height: u32,
    /// Frames timed.
    pub frames: u32,
    /// Milliseconds a frame: colour conversion and the encode.
    pub mean_ms: f64,
    pub p95_ms: f64,
}

/// One encoder the worker tried.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Encoder {
    /// `vp8` or `vp9` (a report stored by a server from before sovereign-media/SovEmu#336 may also hold
    /// `h264` rows, which nothing chooses any more).
    pub codec: String,
    /// `libvpx`.
    pub encoder: String,
    /// It encodes on a GPU.
    pub hardware: bool,
    /// CPU threads a frame is encoded on; none for a GPU's encoder.
    pub threads: Option<u32>,
    pub works: bool,
    /// Why it does not work (it did not open, failed, held frames back, or finished no size in
    /// time), or, when it works, why it stopped short of the largest size.
    pub error: Option<String>,
    /// A row for each size it finished, smallest first.
    #[serde(default)]
    pub timings: Vec<Timing>,
    /// The size it ran out of time at, having finished the smaller ones: it works, but no game
    /// nearer this size than a finished one is sent with it.
    #[serde(default)]
    pub too_slow_at: Option<(u32, u32)>,
}

/// What `sovemu-worker encoders` prints.
#[derive(Debug, Clone, Default, Deserialize)]
struct Report {
    #[serde(default)]
    encoders: Vec<Encoder>,
    #[serde(default)]
    took_ms: u64,
}

/// The test's answer, kept for the life of the process and shown to admins.
#[derive(Debug, Clone, Default, Serialize)]
pub struct EncoderTest {
    pub encoders: Vec<Encoder>,
    /// How long the test took.
    pub took_ms: u64,
    /// Why the test gave no answer (the worker could not be run, or did not answer in time).
    pub note: Option<String>,
    /// When it ran (once, at startup).
    #[serde(skip)]
    pub tested_at: Option<SystemTime>,
}

impl EncoderTest {
    /// A test that gave no answer, and why.
    fn failed(note: String) -> Self {
        Self { note: Some(note), ..Self::default() }
    }

    /// The result in lines, for the startup log.
    pub fn summary(&self) -> String {
        let mut lines: Vec<String> = self
            .encoders
            .iter()
            .map(|e| {
                let how = match e.threads {
                    Some(1) => "1 thread".to_owned(),
                    Some(threads) => format!("{threads} threads"),
                    None => "GPU".to_owned(),
                };
                let result = if e.works {
                    let sizes: Vec<String> = e
                        .timings
                        .iter()
                        .map(|t| format!("{}x{} {:.2} ms", t.width, t.height, t.mean_ms))
                        .collect();
                    let short = e
                        .too_slow_at
                        .map(|(w, h)| format!("; too slow at {w}x{h}"))
                        .unwrap_or_default();
                    format!("works: {}{short}", sizes.join(", "))
                } else {
                    format!("does not work: {}", e.error.as_deref().unwrap_or("no reason given"))
                };
                format!("  {} {} ({how}): {result}", e.codec, e.encoder)
            })
            .collect();
        if let Some(note) = &self.note {
            lines.push(format!("  the encoder test gave no answer: {note}"));
        }
        lines.push(format!("  took {} ms", self.took_ms));
        lines.join("\n")
    }
}

/// How sessions encode VP8, for the test to time the same: `SovEmu__Streaming__Video__CpuUsed`,
/// `SovEmu__Streaming__Video__MinQuantizer` and `SovEmu__Streaming__Video__Threads` (one when unset, as a 2D game is encoded: the test's
/// sizes are a 2D game's).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Vp8Settings {
    pub cpu_used: i32,
    pub min_quantizer: u32,
    pub threads: u32,
    /// VP9's own settings, which the test times VP9 with.
    pub vp9: Vp9Settings,
}

/// VP9's settings beside those it shares with VP8 (`SovEmu__Streaming__Video__Vp9__*`, #342).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Vp9Settings {
    /// Its speed, `cpu_used`: real time runs 5 to 9, faster the higher.
    pub cpu_used: i32,
    /// Tuned for screen content rather than camera pictures.
    pub screen_content: bool,
    /// libvpx's error-resilient mode, which in VP9 also turns off probability adaptation.
    pub error_resilient: bool,
    /// Offer VP9 in 4:4:4 (profile 1), sent unscaled to a client that takes it.
    pub chroma_444: bool,
}

impl Vp9Settings {
    /// The worker's flags for these settings, each joined with `=` (a negative speed must not
    /// read as a flag of its own).
    pub fn args(&self) -> [String; 4] {
        [
            format!("--video-vp9-cpu-used={}", self.cpu_used),
            format!("--video-vp9-screen-content={}", self.screen_content),
            format!("--video-vp9-error-resilient={}", self.error_resilient),
            format!("--video-vp9-chroma-444={}", self.chroma_444),
        ]
    }
}

/// Runs the test in a worker (with the workers' cleared environment).
pub async fn test(worker: &Path, vp8: Vp8Settings, env: &[(String, String)]) -> EncoderTest {
    let mut command = tokio::process::Command::new(worker);
    command
        .arg("encoders")
        // Joined with `=`: as two words, a negative speed would read as a flag of its own.
        .arg(format!("--video-cpu-used={}", vp8.cpu_used))
        .arg(format!("--video-min-quantizer={}", vp8.min_quantizer))
        .args(vp8.vp9.args())
        .arg(format!("--video-threads={}", vp8.threads))
        .arg("--budget-ms")
        .arg(BUDGET.as_millis().to_string())
        .env_clear()
        .envs(env.iter().cloned())
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true);
    let started = std::time::Instant::now();
    let output = match tokio::time::timeout(BUDGET + GRACE, command.output()).await {
        Ok(Ok(output)) => output,
        Ok(Err(e)) => return EncoderTest::failed(format!("running the encoder test: {e}")),
        Err(_) => return EncoderTest::failed("the encoder test did not answer in time".into()),
    };
    let mut test = match serde_json::from_slice::<Report>(&output.stdout) {
        Ok(report) => EncoderTest {
            encoders: report.encoders,
            took_ms: report.took_ms,
            note: None,
            tested_at: None,
        },
        Err(e) => {
            let stderr = String::from_utf8_lossy(&output.stderr);
            let detail = stderr.lines().last().unwrap_or_default().to_owned();
            EncoderTest {
                took_ms: started.elapsed().as_millis() as u64,
                ..EncoderTest::failed(format!("the encoder test failed ({e}): {detail}"))
            }
        }
    };
    test.tested_at = Some(SystemTime::now());
    test
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_workers_report_reads_and_summarises() {
        // As an older server stored it, with H.264's rows: it still reads.
        let json = r#"{
            "encoders": [
                {"codec": "vp8", "encoder": "libvpx", "hardware": false, "threads": 1, "works": true,
                 "error": "too slow at 1280×720: ran out of time", "too_slow_at": [1280, 720],
                 "timings": [
                    {"width": 256, "height": 224, "frames": 60, "mean_ms": 0.79, "p95_ms": 0.98},
                    {"width": 640, "height": 448, "frames": 60, "mean_ms": 2.63, "p95_ms": 3.23}]},
                {"codec": "h264", "encoder": "x264", "hardware": false, "threads": 4, "works": true,
                 "error": null, "timings": []},
                {"codec": "h264", "encoder": "vaapi", "hardware": true, "threads": null,
                 "works": false, "error": "holds 1 frame(s) back", "timings": []}
            ],
            "took_ms": 1033, "budget_ms": 10000
        }"#;
        let report: Report = serde_json::from_str(json).unwrap();
        let test = EncoderTest {
            encoders: report.encoders,
            took_ms: report.took_ms,
            note: None,
            tested_at: None,
        };
        assert_eq!(
            test.summary(),
            "  vp8 libvpx (1 thread): works: 256x224 0.79 ms, 640x448 2.63 ms; too slow at \
             1280x720\n  h264 x264 (4 threads): works: \n  \
             h264 vaapi (GPU): does not work: holds 1 frame(s) back\n  took 1033 ms"
        );
        // A report from before `too_slow_at` (one stored by an older server) still reads.
        assert_eq!(test.encoders[1].too_slow_at, None, "x264's row has no `too_slow_at`");
        assert_eq!(test.encoders[0].too_slow_at, Some((1280, 720)));
    }

    #[tokio::test]
    async fn a_worker_that_cannot_be_run_leaves_a_note_not_an_error() {
        let vp8 = super::Vp8Settings {
            cpu_used: -2,
            min_quantizer: 2,
            threads: 1,
            vp9: Vp9Settings {
                cpu_used: 6,
                screen_content: true,
                error_resilient: false,
                chroma_444: false,
            },
        };
        let test = super::test(Path::new("/no/such/sovemu-worker"), vp8, &[]).await;
        assert!(test.encoders.is_empty());
        assert!(test.note.as_deref().unwrap().starts_with("running the encoder test"));
        assert!(test.summary().contains("gave no answer"));
    }
}
