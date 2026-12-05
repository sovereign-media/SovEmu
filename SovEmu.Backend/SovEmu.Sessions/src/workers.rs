//! Game sessions: one `sovemu-worker session` process each.
//!
//! Every session gets its own UDP port from a fixed range (publish that range from the
//! container) and its own worker, so a crashing core takes down only its session. The server
//! talks to a worker in JSON lines ([`sovemu_ipc`]), matching replies to requests by
//! id. A user has at most one session: starting a game ends the previous one, and a user's
//! starts run one at a time, so two quick starts never load two games side by side.
//!
//! Each worker has a reaper task that owns its process: it waits for the exit, returns the
//! port to the pool and runs the session's `after_exit`. Nothing else waits on the process, so
//! a worker that will not die (blocked in the kernel on a network share, where even SIGKILL
//! waits) is left to the reaper instead of blocking the next start.

use std::collections::{BTreeSet, HashMap};
use std::net::{IpAddr, SocketAddr};
use std::path::PathBuf;
use std::process::Stdio;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use serde::Serialize;
use sovemu_ipc::SessionHealth;
use sovemu_ipc::{CoreCategory, CoreOption};
use sovemu_ipc::{ExitReason, Reply, Request};
use sovemu_protocol::{ClientFacts, ClientStats, Pipeline, SessionDescription};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::process::{Child, ChildStdin, Command};
use tokio::sync::{oneshot, watch};
use tracing::Instrument;

use crate::limits::{Cgroup, Cgroups, Limits};
use crate::starts::{Phase, Starts};
use crate::{EndReason, Ended, Error, Observer};

type Result<T> = std::result::Result<T, Error>;

/// How long a request to a worker may take.
const REQUEST_TIMEOUT: Duration = Duration::from_secs(10);

/// How long a killed worker gets to go before it is reported stuck and left to its reaper.
const KILL_WAIT: Duration = Duration::from_secs(5);

#[derive(Debug, Clone)]
pub struct WorkerConfig {
    pub worker_bin: PathBuf,
    pub ports: (u16, u16),
    pub bind_ip: IpAddr,
    pub advertise_ip: Option<IpAddr>,
    /// The IPv6 address sessions are offered at too (`SovEmu__Streaming__AdvertiseAddressV6`).
    pub advertise_ipv6: sovemu_ipc::net::Ipv6Advertise,
    /// STUN servers (`stun:host:port`) a session asks for its public address.
    pub stun_servers: Vec<String>,
    /// The public address the home router forwards to each session port, as the server last
    /// heard (UPnP or NAT-PMP): a worker offers its port's beside STUN's (`--public`).
    pub forwarded: ForwardedPorts,
    /// BIOS files, in any layout (see [`sovemu_library::bios`]).
    pub bios_dir: PathBuf,
    pub idle_timeout_secs: u64,
    /// The video bitrate a stream starts at, and the floor and ceiling it adapts between.
    pub video_kbps: u32,
    pub video_min_kbps: u32,
    pub video_max_kbps: u32,
    pub audio_kbps: u32,
    /// The VP9 encoder's settings every session shares, as `--video-*`.
    pub video: crate::encoders::VideoSettings,
    /// Testing only: `--replay-frames` (`SovEmu__Streaming__Debug__ReplayFrames`).
    pub replay_frames: Option<PathBuf>,
    /// How long a worker may take to load its core and game. Generous by default: a disc image
    /// on a remote share takes tens of seconds to open.
    pub start_timeout: Duration,
    /// How long a worker may take to write its saves and exit before it is killed.
    pub stop_timeout: Duration,
    pub rewind_seconds: u32,
    pub rewind_max_mb: u32,
    pub fast_forward: u32,
    pub keyframe_interval: u32,
    /// Testing only: the share (percent) of video packets workers throw away
    /// (`SovEmu__Streaming__Debug__VideoDropPercent`); 0 for none.
    pub drop_video_percent: f64,
    /// Testing only: milliseconds workers hold each video packet
    /// (`SovEmu__Streaming__Debug__VideoDelayMilliseconds`); 0 for none.
    pub delay_video_ms: u32,
    /// Testing only: milliseconds of every 10 seconds in which workers drop all video packets
    /// (`SovEmu__Streaming__Debug__VideoDropBurstMilliseconds`); 0 for none.
    pub drop_video_burst_ms: u32,
    /// Testing only: the most video a worker's link carries, kbit/s
    /// (`SovEmu__Streaming__Debug__VideoLimitKbps`); 0 for no limit.
    pub limit_video_kbps: u32,
    /// Testing only: the most workers vary each video packet's delay by, milliseconds
    /// (`SovEmu__Streaming__Debug__VideoJitterMilliseconds`); 0 for none.
    pub jitter_video_ms: u32,
    /// Milliseconds a client is silent before its return is answered with a keyframe
    /// (`SovEmu__Streaming__Video__DropoutKeyframeMilliseconds`); 0 for never.
    pub dropout_keyframe_ms: u32,
    /// How long a new player's link is checked before the stream starts, and on the server's
    /// own network, in milliseconds (`SovEmu__Streaming__Probe__Milliseconds`,
    /// `…__LanMilliseconds`); 0 for no check.
    pub probe_ms: u32,
    pub probe_lan_ms: u32,
    /// How long a worker keeps held buttons and sticks held once the client stops refreshing
    /// them, in milliseconds (`SovEmu__Streaming__Input__LapseMilliseconds`).
    pub input_lapse_ms: u32,
    /// The DSCP value workers mark the stream's packets with (`SovEmu__Streaming__Udp__Dscp`); 0 for none.
    pub udp_dscp: u8,
    /// Seconds between a worker's `session health` log lines (0: none).
    pub health_interval_secs: u32,
    /// `--gpu` for workers: a render node, `software` or `off` (see [`crate::gpu`]).
    pub gpu: String,
    /// How workers write their log lines (`--log-format`: `text` or `json`, as the server does);
    /// each also gets its session id.
    pub log_format: &'static str,
    /// Told when sessions start and end (the server records metrics).
    pub observer: Arc<dyn Observer>,
    /// A cgroup per worker, where the server's is delegated to it (see [`crate::limits`]).
    pub cgroups: Option<Cgroups>,
    /// Whether sessions run in their sandbox (`SovEmu__Sessions__Sandbox`; see
    /// [`crate::sandbox`]), and the folders it lets them read beside their own files and the
    /// BIOS folder: where games are played from (the library, its mirror or cache, the disc
    /// playlists).
    pub sandbox: bool,
    pub sandbox_read: Vec<PathBuf>,
}

/// The public address the home router forwards to each session port (UPnP or NAT-PMP), shared
/// between the server, which asks the router, and the workers it starts.
#[derive(Debug, Clone, Default)]
pub struct ForwardedPorts(Arc<Mutex<HashMap<u16, SocketAddr>>>);

impl ForwardedPorts {
    /// Replaces what the router forwards: session port → public address.
    pub fn set(&self, forwarded: HashMap<u16, SocketAddr>) {
        *self.0.lock().unwrap_or_else(|e| e.into_inner()) = forwarded;
    }

    /// The public address the router forwards to `port`, if it does.
    pub fn get(&self, port: u16) -> Option<SocketAddr> {
        self.0.lock().unwrap_or_else(|e| e.into_inner()).get(&port).copied()
    }
}

/// The only environment a worker inherits. Cores are third-party code: they get no credentials
/// (the NAS password, API keys) and nothing else of the server's environment.
pub(crate) const WORKER_ENV: &[&str] = &[
    "PATH",
    "HOME",
    "TMPDIR",
    "LANG",
    // The time zone, so a worker's log lines carry the same local times as the server's.
    "TZ",
    "RUST_LOG",
    "RUST_BACKTRACE",
    // Mesa's own knobs (driver choice, llvmpipe threads): tuning, never secrets.
    "MESA_LOADER_DRIVER_OVERRIDE",
    "GALLIUM_DRIVER",
    "LP_NUM_THREADS",
    // Where an instrumented build writes its coverage (cargo-llvm-cov sets it for test runs):
    // without it a worker started by a test writes `default_*.profraw` into the working folder,
    // and its coverage is lost.
    "LLVM_PROFILE_FILE",
    "LIBGL_ALWAYS_SOFTWARE",
];

/// A new session's temp folder, `sovemu-session-<id>` in the server's own, readable by this
/// user alone.
fn session_tmp(id: &str) -> std::io::Result<PathBuf> {
    use std::os::unix::fs::DirBuilderExt;
    let dir = std::env::temp_dir().join(format!("sovemu-session-{id}"));
    std::fs::DirBuilder::new().mode(0o700).create(&dir)?;
    Ok(dir)
}

/// The allow-listed part of this process's environment, for a worker.
pub fn worker_env() -> Vec<(String, String)> {
    WORKER_ENV.iter().filter_map(|k| std::env::var(k).ok().map(|v| ((*k).to_owned(), v))).collect()
}

/// What a session is playing, as the API reports it.
#[derive(Debug, Clone, Serialize)]
pub struct SessionInfo {
    pub id: String,
    pub game_id: i64,
    pub system: String,
    pub title: String,
    pub core: String,
    pub width: u32,
    pub height: u32,
    pub fps: f64,
    pub connected: bool,
    /// How many discs the game has (1 for most), and which is in the tray (1-based).
    pub discs: u32,
    pub disc: u32,
}

/// What to start.
impl std::fmt::Debug for Launch {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Launch")
            .field("game_id", &self.game_id)
            .field("rom", &self.rom)
            .finish_non_exhaustive()
    }
}

pub struct Launch {
    pub user_id: i64,
    pub game_id: i64,
    pub system: String,
    pub title: String,
    pub core: PathBuf,
    pub rom: PathBuf,
    pub save_dir: PathBuf,
    pub state_dir: PathBuf,
    /// A soft patch to apply as the game loads, and its name (`patches.rs`).
    pub patch: Option<(PathBuf, String)>,
    /// Core options (`key`, `value`).
    pub variables: Vec<(String, String)>,
    /// Frames the picture runs ahead of the game, hiding its own input lag (0: off).
    pub run_ahead: u32,
    /// Times the picture is scaled up before it is encoded, 1 or 2 (`--video-prescale`: the
    /// system's `SovEmu__Systems__<id>__Prescale`, as the server resolved it).
    pub prescale: u32,
    /// Threads a frame is encoded on, 1 to 8 (`--video-threads`: the system's
    /// `SovEmu__Systems__<id>__VideoThreads`, as the server resolved it).
    pub video_threads: u32,
    /// VP9 tuned for screen content rather than camera pictures (`--video-screen-content`:
    /// `SovEmu__Systems__<id>__ScreenContent`, or the system's default, on for 2D).
    pub screen_content: bool,
    /// What its worker may use (the system's `SovEmu__Systems__<id>__Limits__*`, as the server
    /// resolved them).
    pub limits: Limits,
    /// Run once the worker has exited (for example, to cache a large disc image only after the
    /// session that streamed it, so the copy does not compete with the game for the network).
    pub after_exit: Option<Box<dyn FnOnce() + Send + Sync>>,
    /// The client's id for following this start's progress.
    pub start_id: Option<String>,
}

pub struct Session {
    pub id: String,
    pub user_id: i64,
    port: u16,
    info: SessionInfo,
    stdin: tokio::sync::Mutex<ChildStdin>,
    process: Process,
    pending: Mutex<HashMap<u64, oneshot::Sender<Reply>>>,
    next_id: AtomicU64,
    connected: AtomicBool,
    /// The disc in the tray (1-based), after any change.
    disc: std::sync::atomic::AtomicU32,
    /// The options the core declared with its game loaded (the worker's `options` reply).
    declared: Mutex<Option<Declared>>,
    /// When it started, as a Unix time.
    started_at: f64,
    /// What the worker and the client last reported about the stream.
    live: Mutex<Live>,
    /// The `session` span: its id, game, system and user, on every line logged about it.
    span: tracing::Span,
}

/// What a session's worker and client last reported about its stream.
#[derive(Debug, Clone, Default)]
pub struct Live {
    /// How the worker makes the stream (renderer, codec, encoder and its fallbacks, audio).
    pub pipeline: Option<Pipeline>,
    /// The worker's last `session health` interval.
    pub health: Option<SessionHealth>,
    /// The client's last measurements, what it said of itself, and when they came.
    pub client_stats: Option<(ClientStats, ClientFacts, Instant)>,
    /// The client playing it (`web`, `android 1.4.0 (…)`), as it named itself.
    pub client: Option<String>,
    /// The codec the server chose for that client and why, in a line; none when it left the
    /// choice to the worker's setting.
    pub codec_choice: Option<String>,
    /// The device behind the current offer (the server's name for it), for what its decoder
    /// measures.
    device: Option<String>,
    /// The client's decode times since its offer: their sum in ms, and how many; and how many
    /// reports carried one, warm-up included.
    decode_ms_sum: f64,
    decode_samples: u32,
    decode_seen: u32,
}

/// A client's first reports with a decode time are its decoder warming up: not counted.
const DECODE_WARMUP: u32 = 3;
/// Reports at a lower frame rate are a paused game (a menu open) or a stall: not counted.
const DECODE_MIN_FPS: f64 = 10.0;
/// A client that leaves with at least this many counted reports since the last told mean has
/// its mean told then, so a short session counts too.
const DECODE_FLUSH_MIN: u32 = 5;

impl Live {
    /// Takes a client's report: its decode time joins the mean, and every
    /// [`crate::DECODE_REPORT_SAMPLES`] reports the mean so far is returned to be told, with
    /// the device and codec it was measured on.
    fn measure(&mut self, stats: &ClientStats) -> Option<(String, String, f64, u32)> {
        let decode_ms = stats.decode_ms.filter(|ms| ms.is_finite() && *ms > 0.0)?;
        self.decode_seen += 1;
        if self.decode_seen <= DECODE_WARMUP || stats.fps.is_some_and(|fps| fps < DECODE_MIN_FPS) {
            return None;
        }
        self.decode_ms_sum += decode_ms;
        self.decode_samples += 1;
        if !self.decode_samples.is_multiple_of(crate::DECODE_REPORT_SAMPLES) {
            return None;
        }
        self.told_mean()
    }

    /// The client is going (it left, or another replaced it): the mean of what it measured
    /// since the last told, if there is enough of it, and the count starts over.
    fn flush(&mut self) -> Option<(String, String, f64, u32)> {
        let untold = self.decode_samples % crate::DECODE_REPORT_SAMPLES;
        let told = (untold >= DECODE_FLUSH_MIN).then(|| self.told_mean()).flatten();
        self.decode_ms_sum = 0.0;
        self.decode_samples = 0;
        self.decode_seen = 0;
        told
    }

    /// The mean so far, with the device and codec it was measured on.
    fn told_mean(&self) -> Option<(String, String, f64, u32)> {
        let device = self.device.clone()?;
        let codec = self.pipeline.as_ref()?.video.codec.clone();
        Some((
            device,
            codec,
            self.decode_ms_sum / f64::from(self.decode_samples),
            self.decode_samples,
        ))
    }
}

/// Tells the observer a mean decode time [`Live::measure`] or [`Live::flush`] gave.
fn tell_decoded(observer: &dyn Observer, measured: Option<(String, String, f64, u32)>) {
    if let Some((device, codec, mean_ms, samples)) = measured {
        observer.decode_measured(&crate::Decoded {
            device: &device,
            codec: &codec,
            mean_ms,
            samples,
        });
    }
}

/// Client stats older than this are dropped: the panel was closed.
const CLIENT_STATS_FRESH: Duration = Duration::from_secs(5);

/// A core's options and categories, as a session reported them.
pub type Declared = (Vec<CoreOption>, Vec<CoreCategory>);

impl Session {
    /// The options the core declared once its game loaded, taken (once) to be remembered.
    pub fn take_declared(&self) -> Option<Declared> {
        self.declared.lock().unwrap_or_else(|e| e.into_inner()).take()
    }
}

impl std::fmt::Debug for Session {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Session").field("id", &self.id).field("port", &self.port).finish()
    }
}

/// What the reaper needs to say why a worker ended.
struct Exit {
    user_id: i64,
    game_id: i64,
    title: String,
    system: String,
    core: String,
    told: Arc<Mutex<Told>>,
    /// Closes once the start has settled (ready, failed or abandoned), so [`Told`] says how it
    /// went: the worker's exit and the start's outcome reach the server in either order.
    settled: oneshot::Receiver<()>,
    last_words: LastWords,
    /// Its cgroup, removed once it has exited.
    cgroup: Option<Cgroup>,
    limits: Limits,
}

/// What the server learnt from a worker while it ran, for its reaper.
#[derive(Debug, Default)]
struct Told {
    /// It said it was ready: an end before that is an end while starting.
    loaded: bool,
    /// Why its start failed, if it did.
    start_error: Option<String>,
    /// What it said as it went ([`Reply::Exiting`]), if it did.
    exiting: Option<ExitReason>,
}

impl Told {
    fn change(told: &Mutex<Self>, change: impl FnOnce(&mut Self)) {
        change(&mut told.lock().unwrap_or_else(|e| e.into_inner()));
    }
}

/// Why a worker ended: the server's own kill first, then its cgroup's memory kill, then what
/// the worker said, then how the process ended. A worker refused a thread over its cgroup's
/// limit that then crashed or failed was ended by that limit.
fn end_reason(
    we_killed: bool,
    events: crate::limits::Events,
    reported: Option<ExitReason>,
    signal: Option<i32>,
    code: Option<i32>,
) -> EndReason {
    if we_killed {
        return EndReason::Killed;
    }
    if events.oom_killed {
        return EndReason::OverLimit;
    }
    let reason = match reported {
        Some(ExitReason::Stopped) => EndReason::Stopped,
        Some(ExitReason::Idle) => EndReason::Idle,
        Some(ExitReason::ControllerGone) => EndReason::ControllerGone,
        Some(ExitReason::Error) => EndReason::Error,
        Some(ExitReason::MemoryLimit) => EndReason::OverLimit,
        None if signal.is_some() => EndReason::Crashed,
        None if code.is_some_and(|c| c != 0) => EndReason::Error,
        None => EndReason::Exited,
    };
    match reason {
        EndReason::Crashed | EndReason::Error if events.threads_refused => EndReason::OverLimit,
        reason => reason,
    }
}

/// Which limit ended a worker, in words, for the failures list.
fn over_limit(events: crate::limits::Events, limits: &Limits) -> String {
    if events.threads_refused && !events.oom_killed {
        format!("it needed more than its {} threads", limits.threads)
    } else {
        format!("it used more than its {} MiB of memory", limits.memory_mb)
    }
}

#[cfg(unix)]
fn signal_of(status: &std::process::ExitStatus) -> Option<i32> {
    std::os::unix::process::ExitStatusExt::signal(status)
}

#[cfg(not(unix))]
fn signal_of(_: &std::process::ExitStatus) -> Option<i32> {
    None
}

/// `snes9x_libretro` for `/opt/sovemu/cores/snes9x_libretro.so`: the metric's core label.
fn core_name(core: &std::path::Path) -> String {
    core.file_stem().map_or_else(String::new, |s| s.to_string_lossy().into_owned())
}

/// The worker's stderr (its log), passed through to the server's own and its last lines kept,
/// so a crash's log line carries what the worker (and its core) said just before.
struct LastWords {
    lines: Arc<Mutex<std::collections::VecDeque<String>>>,
    reader: tokio::task::JoinHandle<()>,
}

/// Lines kept for a crash's log line.
const LAST_WORDS: usize = 20;

impl LastWords {
    /// Follows session `id`'s worker's stderr, passing each line to `observer` too.
    fn follow(
        stderr: tokio::process::ChildStderr,
        id: String,
        observer: Arc<dyn Observer>,
    ) -> Self {
        let lines = Arc::new(Mutex::new(std::collections::VecDeque::with_capacity(LAST_WORDS)));
        let kept = lines.clone();
        let reader = tokio::spawn(async move {
            let mut stderr = BufReader::new(stderr).lines();
            while let Ok(Some(line)) = stderr.next_line().await {
                // Still in the container's log, as when the worker wrote to it directly.
                eprintln!("{line}");
                observer.worker_line(&id, &line);
                let mut kept = kept.lock().unwrap_or_else(|e| e.into_inner());
                if kept.len() == LAST_WORDS {
                    kept.pop_front();
                }
                kept.push_back(line);
            }
        });
        Self { lines, reader }
    }

    /// The last lines, once the worker's stderr has closed (or after a second, if a child of
    /// its keeps it open).
    async fn finish(self) -> Vec<String> {
        let _ = tokio::time::timeout(Duration::from_secs(1), self.reader).await;
        self.lines.lock().unwrap_or_else(|e| e.into_inner()).iter().cloned().collect()
    }
}

/// A handle on a worker process, whose reaper task owns the [`Child`].
struct Process {
    pid: Option<u32>,
    /// Tells the reaper to kill the worker. Dropping it does not: a worker whose start was
    /// abandoned finishes loading, sees its stdin closed and exits cleanly.
    kill: Mutex<Option<oneshot::Sender<()>>>,
    /// True once the worker has exited.
    exited: watch::Receiver<bool>,
}

impl Process {
    /// Starts the reaper for `child`, which returns `port` and runs `after_exit` once it exits,
    /// and logs why it did.
    fn reap(
        mut child: Child,
        id: String,
        port: u16,
        workers: Arc<Workers>,
        after_exit: Option<Box<dyn FnOnce() + Send + Sync>>,
        span: tracing::Span,
        exit: Exit,
    ) -> Self {
        let pid = child.id();
        let started = Instant::now();
        let (kill, mut killed) = oneshot::channel::<()>();
        let (exit_tx, exited) = watch::channel(false);
        tokio::spawn(
            async move {
                let mut we_killed = false;
                let status = tokio::select! {
                    status = child.wait() => status,
                    Ok(()) = &mut killed => {
                        we_killed = true;
                        let _ = child.start_kill();
                        child.wait().await
                    }
                };
                let ran = started.elapsed();
                let events = exit.cgroup.as_ref().map(Cgroup::events).unwrap_or_default();
                if let Some(cgroup) = exit.cgroup {
                    cgroup.remove();
                }
                // Its last lines (on stderr, after its exit) come in a moment after the exit.
                let last_words = exit.last_words.finish().await;
                let _ = exit.settled.await;
                let told =
                    std::mem::take(&mut *exit.told.lock().unwrap_or_else(|e| e.into_inner()));
                let signal = status.as_ref().ok().and_then(signal_of);
                let code = status.as_ref().ok().and_then(std::process::ExitStatus::code);
                let reason = end_reason(we_killed, events, told.exiting, signal, code);
                let over_limit =
                    (reason == EndReason::OverLimit).then(|| over_limit(events, &exit.limits));
                if matches!(reason, EndReason::Crashed | EndReason::Killed | EndReason::OverLimit) {
                    tracing::warn!(
                        reason = reason.as_str(),
                        over_limit,
                        signal,
                        code,
                        core = %exit.core,
                        duration_s = ran.as_secs(),
                        last_lines = %last_words.join("\n"),
                        "session ended"
                    );
                } else {
                    tracing::info!(
                        reason = reason.as_str(),
                        code,
                        core = %exit.core,
                        duration_s = ran.as_secs(),
                        "session ended"
                    );
                }
                workers.config.observer.session_ended(&Ended {
                    user_id: exit.user_id,
                    game_id: exit.game_id,
                    title: &exit.title,
                    system: &exit.system,
                    core: &exit.core,
                    reason,
                    ran,
                    loaded: told.loaded,
                    start_error: told.start_error.as_deref(),
                    over_limit: over_limit.as_deref(),
                    code,
                    signal,
                    last_lines: &last_words,
                });
                let _ = exit_tx.send(true);
                workers.forget(&id, port);
                if let Some(after) = after_exit {
                    after();
                }
            }
            .instrument(span),
        );
        Self { pid, kill: Mutex::new(Some(kill)), exited }
    }

    fn kill(&self) {
        if let Some(kill) = self.kill.lock().unwrap_or_else(|e| e.into_inner()).take() {
            let _ = kill.send(());
        }
    }

    /// Waits until the worker has exited, or `deadline`; true if it exited.
    async fn exited_by(&self, deadline: tokio::time::Instant) -> bool {
        let mut exited = self.exited.clone();
        matches!(tokio::time::timeout_at(deadline, exited.wait_for(|e| *e)).await, Ok(Ok(_)))
    }
}

impl Session {
    pub fn info(&self) -> SessionInfo {
        SessionInfo {
            connected: self.connected.load(Ordering::Relaxed),
            disc: self.disc.load(Ordering::Relaxed),
            ..self.info.clone()
        }
    }

    /// When the session started, as a Unix time.
    pub fn started_at(&self) -> f64 {
        self.started_at
    }

    /// What the worker and client last reported, without client stats gone stale.
    pub fn live(&self) -> Live {
        let mut live = self.live.lock().unwrap_or_else(|e| e.into_inner()).clone();
        if live.client_stats.as_ref().is_some_and(|(_, _, at)| at.elapsed() > CLIENT_STATS_FRESH) {
            live.client_stats = None;
        }
        live
    }

    /// Records the client that sent the current offer.
    pub fn set_client(&self, client: Option<String>) {
        self.with_live(|live| live.client = client);
    }

    fn with_live(&self, change: impl FnOnce(&mut Live)) {
        change(&mut self.live.lock().unwrap_or_else(|e| e.into_inner()));
    }

    /// Records a disc change the worker made.
    pub fn set_current_disc(&self, disc: u32) {
        self.disc.store(disc, Ordering::Relaxed);
    }

    /// Sends a request and waits for its reply.
    pub async fn request(&self, make: impl FnOnce(u64) -> Request) -> Result<Reply> {
        self.request_within(REQUEST_TIMEOUT, make).await
    }

    /// Sends a request and waits up to `limit` for its reply.
    async fn request_within(
        &self,
        limit: Duration,
        make: impl FnOnce(u64) -> Request,
    ) -> Result<Reply> {
        let id = self.next_id.fetch_add(1, Ordering::Relaxed);
        let request = make(id);
        let (tx, rx) = oneshot::channel();
        self.pending.lock().unwrap_or_else(|e| e.into_inner()).insert(id, tx);
        let mut line = serde_json::to_string(&request)?;
        line.push('\n');
        let result = async {
            {
                let mut stdin = self.stdin.lock().await;
                stdin.write_all(line.as_bytes()).await.map_err(|_| Error::Closed)?;
                stdin.flush().await.map_err(|_| Error::Closed)?;
            }
            match tokio::time::timeout(limit, rx).await {
                Ok(Ok(Reply::Error { message, .. })) => Err(Error::Worker(message)),
                Ok(Ok(reply)) => Ok(reply),
                Ok(Err(_)) => Err(Error::Ended),
                Err(_) => Err(Error::Timeout("the session did not answer in time")),
            }
        }
        .await;
        if result.is_err() {
            self.pending.lock().unwrap_or_else(|e| e.into_inner()).remove(&id);
        }
        result
    }

    /// Answers a client's offer. `codec` is the video codec chosen for this client (`vp8`, `vp9`;
    /// none leaves it to the worker's setting) and `choice` why, in a line; `device`
    /// names the client's device, for what its decoder then measures
    /// ([`crate::Observer::decode_measured`]).
    pub async fn offer(
        &self,
        offer: SessionDescription,
        codec: Option<String>,
        choice: Option<String>,
        device: Option<String>,
    ) -> Result<SessionDescription> {
        match self.request(|id| Request::Offer { id, offer, codec }).await? {
            Reply::Answer { answer, .. } => {
                // A new client: its decoder's times start over.
                // (A client it replaced was told as it disconnected.)
                self.with_live(|live| {
                    live.codec_choice = choice;
                    live.device = device;
                    live.decode_ms_sum = 0.0;
                    live.decode_samples = 0;
                    live.decode_seen = 0;
                });
                Ok(answer)
            }
            other => Err(Error::Unexpected(format!("{other:?}"))),
        }
    }
}

#[derive(Debug, Default)]
pub(crate) struct Inner {
    sessions: HashMap<String, Arc<Session>>,
    pub(crate) free_ports: BTreeSet<u16>,
    /// One lock per user, held for the whole of a start (stopping the old session included).
    starting: HashMap<i64, Arc<tokio::sync::Mutex<()>>>,
    /// The connection tests running, by port (`connection_test.rs`).
    pub(crate) tests: HashMap<u16, crate::connection_test::Running>,
    /// When each user's recent tests started, oldest first.
    pub(crate) tests_started: HashMap<i64, std::collections::VecDeque<std::time::Instant>>,
}

#[derive(Debug)]
pub struct Workers {
    config: WorkerConfig,
    inner: Mutex<Inner>,
    /// Starts' progress, for clients' loading bars.
    pub starts: Starts,
}

impl Workers {
    pub fn new(config: WorkerConfig) -> Arc<Self> {
        let free_ports = (config.ports.0..=config.ports.1).collect();
        Arc::new(Self {
            config,
            inner: Mutex::new(Inner { free_ports, ..Inner::default() }),
            starts: Starts::default(),
        })
    }

    /// The worker binary, for one-off jobs (probing a core's settings).
    pub fn worker_bin(&self) -> PathBuf {
        self.config.worker_bin.clone()
    }

    pub(crate) fn config(&self) -> &WorkerConfig {
        &self.config
    }

    pub(crate) fn lock(&self) -> std::sync::MutexGuard<'_, Inner> {
        self.inner.lock().unwrap_or_else(|e| e.into_inner())
    }

    pub fn get(&self, id: &str) -> Option<Arc<Session>> {
        self.lock().sessions.get(id).cloned()
    }

    pub fn for_user(&self, user_id: i64) -> Option<Arc<Session>> {
        self.lock().sessions.values().find(|s| s.user_id == user_id).cloned()
    }

    /// The session whose worker listens on UDP `port`.
    pub fn at_port(&self, port: u16) -> Option<Arc<Session>> {
        self.lock().sessions.values().find(|s| s.port == port).cloned()
    }

    /// Every running session, oldest first.
    pub fn all(&self) -> Vec<Arc<Session>> {
        let mut all: Vec<_> = self.lock().sessions.values().cloned().collect();
        all.sort_by(|a, b| a.started_at.total_cmp(&b.started_at));
        all
    }

    pub fn count(&self) -> usize {
        self.lock().sessions.len()
    }

    /// Starts a session, ending the user's current one first. A user's starts take turns: a
    /// second one waits for the first to finish loading, then ends its session.
    pub async fn start(self: &Arc<Self>, mut launch: Launch) -> Result<Arc<Session>> {
        let turn = self.lock().starting.entry(launch.user_id).or_default().clone();
        let _turn = turn.lock().await;
        let phase = |phase| {
            if let Some(id) = &launch.start_id {
                self.starts.update(id, phase, None, None, Instant::now());
            }
        };
        if let Some(existing) = self.for_user(launch.user_id) {
            phase(Phase::Stopping);
            self.stop(&existing.id).await;
        }
        phase(Phase::Launching);
        let port = self.take_port()?;
        let after_exit = launch.after_exit.take();
        // From here the port goes back to the pool when the worker exits (`Process::reap`).
        let session = self.spawn(&launch, port, after_exit).await?;
        self.lock().sessions.insert(session.id.clone(), session.clone());
        Ok(session)
    }

    /// Ports held: by a session, or by a worker that has not exited yet.
    pub fn ports_in_use(&self) -> usize {
        self.port_count() - self.lock().free_ports.len()
    }

    /// The UDP ports there are, one per concurrent session.
    pub fn port_count(&self) -> usize {
        (self.config.ports.1 - self.config.ports.0) as usize + 1
    }

    async fn spawn(
        self: &Arc<Self>,
        launch: &Launch,
        port: u16,
        after_exit: Option<Box<dyn FnOnce() + Send + Sync>>,
    ) -> Result<Arc<Session>> {
        let id = random_id();
        // The session's own temp folder, the worker's `TMPDIR`: the only temp folder its sandbox
        // lets it write, so a core sees no other session's files and leaves nothing behind, as
        // the whole folder is removed once the worker exits.
        let tmp = match std::fs::create_dir_all(&launch.save_dir).and_then(|()| session_tmp(&id)) {
            Ok(tmp) => tmp,
            Err(e) => {
                self.release_port(port);
                return Err(e.into());
            }
        };
        // The system's BIOS files, wherever they are in the BIOS folder, linked under the names
        // the core reads them by: the worker's system folder, in its temp folder. Most systems
        // need none, so a folder that cannot be made is no reason to refuse the game.
        let bios = tmp.join("system");
        let linked = {
            let (dir, system, dest) =
                (self.config.bios_dir.clone(), launch.system.clone(), bios.clone());
            tokio::task::spawn_blocking(move || {
                sovemu_library::bios::link_session(&dir, &system, &dest)
            })
            .await
        };
        match linked {
            Ok(Ok(n)) => tracing::debug!(files = n, "BIOS files linked"),
            Ok(Err(e)) => tracing::warn!(error = %e, "cannot link the BIOS files"),
            Err(e) => tracing::warn!(error = %e, "cannot link the BIOS files"),
        }
        let forget_bios = {
            let tmp = tmp.clone();
            // Removes the BIOS links only, never the files they point to.
            move || {
                let _ = std::fs::remove_dir_all(&tmp);
            }
        };
        let after_exit: Option<Box<dyn FnOnce() + Send + Sync>> = Some(match after_exit {
            Some(then) => Box::new(move || {
                forget_bios();
                then();
            }),
            None => Box::new(forget_bios),
        });
        let span = tracing::info_span!(
            "session",
            session.id = %id,
            game.id = launch.game_id,
            system = %launch.system,
            user.id = launch.user_id,
        );
        // Everything that decides how the game runs, so a report about one game can be read
        // against what it was started with.
        tracing::info!(
            parent: &span,
            game = %launch.title,
            core = %launch.core.display(),
            rom = %launch.rom.display(),
            patch = launch.patch.as_ref().map(|(_, name)| name.as_str()),
            options = launch.variables.len(),
            run_ahead = launch.run_ahead,
            prescale = launch.prescale,
            video_threads = launch.video_threads,
            memory_limit_mb = launch.limits.memory_mb,
            udp.port = port,
            "session starting"
        );
        let started = Instant::now();
        let mut command = self.worker_command("session", port);
        command.env("TMPDIR", &tmp);
        // Workarounds the core's build needs (a Mesa extension hidden from a buggy renderer).
        let core = core_name(&launch.core);
        for (var, value) in sovemu_library::cores::worker_env(core.trim_end_matches("_libretro")) {
            tracing::debug!(parent: &span, var, value, "core workaround");
            command.env(var, value);
        }
        command
            .arg("--video-kbps")
            .arg(self.config.video_kbps.to_string())
            .arg("--video-min-kbps")
            .arg(self.config.video_min_kbps.to_string())
            .arg("--video-max-kbps")
            .arg(self.config.video_max_kbps.to_string())
            .arg("--audio-kbps")
            .arg(self.config.audio_kbps.to_string())
            .arg("--video-prescale")
            .arg(launch.prescale.to_string())
            .args(self.config.video.args())
            .arg(format!("--video-threads={}", launch.video_threads))
            .arg(format!("--video-screen-content={}", launch.screen_content))
            .arg("--core")
            .arg(&launch.core)
            .arg("--rom")
            .arg(&launch.rom)
            .arg("--system-dir")
            .arg(&bios)
            .arg("--bios-path")
            .arg(sovemu_library::bios::core_path(&launch.system))
            .arg("--save-dir")
            .arg(&launch.save_dir)
            .arg("--state-dir")
            .arg(&launch.state_dir)
            .arg("--idle-timeout")
            .arg(self.config.idle_timeout_secs.to_string())
            .arg("--rewind-seconds")
            .arg(self.config.rewind_seconds.to_string())
            .arg("--rewind-max-mb")
            .arg(self.config.rewind_max_mb.to_string())
            .arg("--fast-forward")
            .arg(self.config.fast_forward.to_string())
            .arg("--keyframe-interval")
            .arg(self.config.keyframe_interval.to_string())
            .arg("--drop-video-percent")
            .arg(self.config.drop_video_percent.to_string())
            .arg("--delay-video-ms")
            .arg(self.config.delay_video_ms.to_string())
            .arg("--drop-video-burst-ms")
            .arg(self.config.drop_video_burst_ms.to_string())
            .arg("--limit-video-kbps")
            .arg(self.config.limit_video_kbps.to_string())
            .arg("--jitter-video-ms")
            .arg(self.config.jitter_video_ms.to_string())
            .arg("--dropout-keyframe-ms")
            .arg(self.config.dropout_keyframe_ms.to_string())
            .arg("--probe-ms")
            .arg(self.config.probe_ms.to_string())
            .arg("--probe-lan-ms")
            .arg(self.config.probe_lan_ms.to_string())
            .arg("--input-lapse-ms")
            .arg(self.config.input_lapse_ms.to_string())
            .arg("--udp-dscp")
            .arg(self.config.udp_dscp.to_string())
            .arg("--gpu")
            .arg(&self.config.gpu)
            .arg("--health-interval")
            .arg(self.config.health_interval_secs.to_string())
            .arg("--session-id")
            .arg(&id)
            .arg("--system")
            .arg(&launch.system)
            .arg("--memory-limit-mb")
            .arg(launch.limits.memory_mb.to_string())
            .arg("--open-files-limit")
            .arg(launch.limits.open_files.to_string());
        if self.config.sandbox {
            // The session's own folders (core, game, saves, system folder) it works out itself.
            for dir in std::iter::once(&self.config.bios_dir).chain(&self.config.sandbox_read) {
                command.arg("--sandbox-read").arg(dir);
            }
        } else {
            command.arg("--no-sandbox");
        }
        if let Some((patch, name)) = &launch.patch {
            command.arg("--patch").arg(patch).arg("--patch-name").arg(name);
        }
        for (key, value) in &launch.variables {
            command.arg("--var").arg(format!("{key}={value}"));
        }
        if launch.run_ahead > 0 {
            command.arg("--run-ahead").arg(launch.run_ahead.to_string());
        }
        if let Some(frames) = &self.config.replay_frames {
            command.arg("--replay-frames").arg(frames);
        }
        // Made before the worker starts, so a cgroup that cannot be made is only a warning.
        let cgroup = self.config.cgroups.as_ref().and_then(|cgroups| {
            cgroups
                .create(&id, &launch.limits)
                .inspect_err(|e| {
                    tracing::warn!(parent: &span, error = %e, "cannot make the session's cgroup")
                })
                .ok()
        });
        let spawned = command
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .map_err(|e| Error::Spawn(self.config.worker_bin.clone(), e));
        let mut child = match spawned {
            Ok(child) => child,
            Err(e) => {
                self.release_port(port);
                let _ = std::fs::remove_dir_all(&tmp);
                if let Some(cgroup) = cgroup {
                    cgroup.remove();
                }
                return Err(e);
            }
        };
        // At once: the worker applies its own limits and only then loads the core.
        let cgroup = cgroup.and_then(|cgroup| {
            match child.id().map(|pid| cgroup.add(pid)) {
                Some(Ok(())) => return Some(cgroup),
                Some(Err(e)) => {
                    tracing::warn!(parent: &span, error = %e, "cannot move the worker into its cgroup")
                }
                None => {}
            }
            cgroup.remove();
            None
        });
        let stdin = child.stdin.take().expect("piped");
        let mut lines = BufReader::new(child.stdout.take().expect("piped")).lines();
        let told = Arc::new(Mutex::new(Told::default()));
        // Held until this start returns, however it does.
        let (_settling, settled) = oneshot::channel::<()>();
        let last_words = LastWords::follow(
            child.stderr.take().expect("piped"),
            id.clone(),
            self.config.observer.clone(),
        );
        let process = Process::reap(
            child,
            id.clone(),
            port,
            self.clone(),
            after_exit,
            span.clone(),
            Exit {
                user_id: launch.user_id,
                game_id: launch.game_id,
                title: launch.title.clone(),
                system: launch.system.clone(),
                core: core_name(&launch.core),
                told: told.clone(),
                settled,
                last_words,
                cgroup,
                limits: launch.limits,
            },
        );

        let mut declared = None;
        // When the core had loaded and the game began to: splits the load time in two.
        let mut content_from = None;
        let ready = tokio::time::timeout(self.config.start_timeout, async {
            while let Some(line) = lines.next_line().await? {
                match serde_json::from_str::<Reply>(&line) {
                    Ok(Reply::Failed { message }) => return Err(Error::Worker(message)),
                    Ok(Reply::Ready { core, width, height, fps, discs, .. }) => {
                        return Ok((core, width, height, fps, discs));
                    }
                    Ok(Reply::Options { options, categories }) => {
                        declared = Some((options, categories));
                    }
                    Ok(Reply::Progress { phase, read, total }) => {
                        if phase == sovemu_ipc::LoadPhase::Content {
                            content_from.get_or_insert_with(Instant::now);
                        }
                        if let Some(id) = &launch.start_id {
                            self.starts.update(id, phase.into(), read, total, Instant::now());
                        }
                    }
                    Ok(other) => tracing::debug!(reply = ?other, "worker replied before ready"),
                    Err(_) => {
                        tracing::debug!(line = %line, "worker wrote a line that is not a reply")
                    }
                }
            }
            Err(Error::Exited)
        })
        .await;
        let ready = match ready
            .unwrap_or(Err(Error::Timeout("the worker took too long to load the game")))
        {
            Ok(ready) => {
                Told::change(&told, |t| t.loaded = true);
                ready
            }
            Err(e) => {
                Told::change(&told, |t| t.start_error = Some(e.to_string()));
                if matches!(e, Error::Timeout(_)) {
                    process.kill();
                }
                tracing::warn!(
                    parent: &span,
                    error = %e,
                    load_ms = started.elapsed().as_millis() as u64,
                    "session failed to start"
                );
                return Err(e);
            }
        };
        let ready_at = Instant::now();
        let core_ms = content_from.unwrap_or(ready_at).duration_since(started).as_millis() as u64;
        let content_ms = content_from.map(|from| ready_at.duration_since(from).as_millis() as u64);

        let (core, width, height, fps, discs) = ready;
        let session = Arc::new(Session {
            id: id.clone(),
            user_id: launch.user_id,
            port,
            info: SessionInfo {
                id: id.clone(),
                game_id: launch.game_id,
                system: launch.system.clone(),
                title: launch.title.clone(),
                core,
                width,
                height,
                fps,
                connected: false,
                discs: discs.unwrap_or(1),
                disc: 1,
            },
            stdin: tokio::sync::Mutex::new(stdin),
            process,
            pending: Mutex::new(HashMap::new()),
            next_id: AtomicU64::new(1),
            connected: AtomicBool::new(false),
            disc: std::sync::atomic::AtomicU32::new(1),
            declared: Mutex::new(declared),
            started_at: std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map_or(0.0, |d| d.as_secs_f64()),
            live: Mutex::new(Live::default()),
            span: span.clone(),
        });
        tracing::info!(
            parent: &span,
            game = %launch.title,
            udp.port = port,
            core.name = %session.info.core,
            width = session.info.width,
            height = session.info.height,
            fps = session.info.fps,
            run_ahead = launch.run_ahead,
            load_ms = ready_at.duration_since(started).as_millis() as u64,
            core_ms,
            content_ms,
            "session started"
        );
        self.config.observer.session_started(&launch.system);

        let reader = session.clone();
        let observer = self.config.observer.clone();
        tokio::spawn(async move {
            while let Ok(Some(line)) = lines.next_line().await {
                let Ok(reply) = serde_json::from_str::<Reply>(&line) else { continue };
                match reply {
                    Reply::Exiting { reason } => Told::change(&told, |t| t.exiting = Some(reason)),
                    Reply::ClientConnected => reader.connected.store(true, Ordering::Relaxed),
                    Reply::ClientDisconnected => {
                        reader.connected.store(false, Ordering::Relaxed);
                        let mut measured = None;
                        reader.with_live(|live| {
                            live.client_stats = None;
                            measured = live.flush();
                        });
                        tell_decoded(observer.as_ref(), measured);
                    }
                    Reply::Pipeline { pipeline } => {
                        reader.with_live(|live| live.pipeline = Some(pipeline));
                    }
                    Reply::Health { health } => reader.with_live(|live| live.health = Some(health)),
                    Reply::ClientStats { stats, facts } => {
                        let mut measured = None;
                        reader.with_live(|live| {
                            measured = live.measure(&stats);
                            live.client_stats = Some((stats, facts, Instant::now()));
                        });
                        tell_decoded(observer.as_ref(), measured);
                    }
                    Reply::Answer { id, .. } | Reply::Done { id } | Reply::Error { id, .. } => {
                        let waiter =
                            reader.pending.lock().unwrap_or_else(|e| e.into_inner()).remove(&id);
                        if let Some(tx) = waiter {
                            let _ = tx.send(reply);
                        }
                    }
                    Reply::Ready { .. }
                    | Reply::Progress { .. }
                    | Reply::Options { .. }
                    | Reply::Failed { .. } => {}
                }
            }
            // The worker is going (idle timeout, shutdown, a crash): nothing more will answer,
            // and what its client measured since the last told mean is told now.
            reader.pending.lock().unwrap_or_else(|e| e.into_inner()).clear();
            let mut measured = None;
            reader.with_live(|live| measured = live.flush());
            tell_decoded(observer.as_ref(), measured);
        });
        Ok(session)
    }

    /// The worker of session `id` has exited: its port is free again.
    fn forget(&self, id: &str, port: u16) {
        self.lock().sessions.remove(id);
        self.release_port(port);
    }

    /// A UDP port from the pool, for a session or a connection test.
    pub(crate) fn take_port(&self) -> Result<u16> {
        self.lock().free_ports.pop_first().ok_or_else(|| Error::NoPort(self.port_count()))
    }

    /// Puts `port` back in the pool, once its worker has exited.
    pub(crate) fn release_port(&self, port: u16) {
        self.lock().free_ports.insert(port);
    }

    /// The worker binary in `mode`, on UDP `port`, with the allow-listed environment only (no
    /// secrets) and what every mode shares: the log format and the address clients reach.
    pub(crate) fn worker_command(&self, mode: &str, port: u16) -> Command {
        let mut command = Command::new(&self.config.worker_bin);
        command.env_clear();
        for var in WORKER_ENV {
            if let Some(value) = std::env::var_os(var) {
                command.env(var, value);
            }
        }
        command
            .arg(mode)
            .arg("--udp")
            .arg(format!("{}:{port}", self.config.bind_ip))
            .arg("--log-format")
            .arg(self.config.log_format);
        if let Some(ip) = self.config.advertise_ip {
            command.arg("--advertise-ip").arg(ip.to_string());
        }
        if self.config.advertise_ipv6 != sovemu_ipc::net::Ipv6Advertise::Auto {
            command.arg("--advertise-ipv6").arg(self.config.advertise_ipv6.to_string());
        }
        for server in &self.config.stun_servers {
            command.arg("--stun").arg(server.strip_prefix("stun:").unwrap_or(server));
        }
        if let Some(public) = self.config.forwarded.get(port) {
            command.arg("--public").arg(public.to_string());
        }
        command
    }

    /// Ends a session: asks the worker to write its saves and exit, and kills it only if it has
    /// not gone within the stop timeout. Returns once it has exited or is known to be stuck (a
    /// stuck worker keeps its port until it finally exits).
    pub async fn stop(&self, id: &str) {
        let Some(session) = self.lock().sessions.remove(id) else { return };
        let limit = self.config.stop_timeout;
        let deadline = tokio::time::Instant::now() + limit;
        if let Err(e) = session.request_within(limit, |id| Request::Shutdown { id }).await {
            tracing::warn!(parent: &session.span, error = %format!("{e:#}"), "session did not acknowledge shutdown");
        }
        if session.process.exited_by(deadline).await {
            return;
        }
        tracing::warn!(parent: &session.span, ?limit, "session still running after shutdown; killing it");
        session.process.kill();
        if !session.process.exited_by(tokio::time::Instant::now() + KILL_WAIT).await {
            tracing::error!(
                parent: &session.span,
                pid = ?session.process.pid,
                "session did not die when killed: it is blocked in the kernel, most likely on \
                 the network share; leaving it"
            );
        }
    }

    /// Ends every session at once (server shutdown).
    pub async fn stop_all(self: &Arc<Self>) {
        let ids: Vec<String> = self.lock().sessions.keys().cloned().collect();
        let mut stops = tokio::task::JoinSet::new();
        for id in ids {
            let workers = self.clone();
            stops.spawn(async move { workers.stop(&id).await });
        }
        stops.join_all().await;
    }
}

fn random_id() -> String {
    let mut bytes = [0u8; 12];
    getrandom::fill(&mut bytes).expect("the OS random source works");
    hex::encode(bytes)
}

#[cfg(test)]
mod tests {
    use std::os::unix::fs::PermissionsExt;
    use std::path::Path;

    use super::*;

    /// A stand-in worker: says it is ready, then answers every request with `done`. After a
    /// shutdown it runs `then` (`exit 0`, or a sleep for a worker slow to go).
    const WORKER: &str = r#"#!/bin/sh
echo "$@" > "$(dirname "$0")/args"
echo '{"type":"ready","udp_port":1,"core":"fake","width":320,"height":240,"fps":60.0}'
while read -r line; do
  id=$(echo "$line" | sed 's/.*"id":\([0-9]*\).*/\1/')
  echo "{\"type\":\"done\",\"id\":$id}"
  case "$line" in *shutdown*) THEN ;; esac
done
"#;

    fn dir(name: &str) -> PathBuf {
        let dir =
            std::env::temp_dir().join(format!("sovemu-workers-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    /// Writes an executable script. Tests run in parallel and spawn processes, and a child forked
    /// while this process holds the script open for writing keeps that handle until it execs;
    /// running the script meanwhile fails with ETXTBSY ("Text file busy"). So `cp` writes it: the
    /// handle only ever exists in cp's process, which no test's child can inherit.
    fn write_script(path: &Path, contents: &str) {
        let source = path.with_extension("src");
        std::fs::write(&source, contents).unwrap();
        let copied = std::process::Command::new("cp").arg(&source).arg(path).status().unwrap();
        assert!(copied.success(), "cp {} {}", source.display(), path.display());
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o755)).unwrap();
    }

    fn workers(dir: &Path, then: &str, stop_timeout: Duration) -> Arc<Workers> {
        workers_with(dir, &WORKER.replace("THEN", then), stop_timeout, Arc::new(()))
    }

    /// Whether it had loaded, its exit code, its last lines, and why its start failed.
    type Details = (bool, Option<i32>, Vec<String>, Option<String>);

    /// Remembers why each session ended, and its core.
    #[derive(Debug, Default)]
    struct Recorder(Mutex<Vec<(EndReason, String)>>, Mutex<Vec<Details>>);

    impl Observer for Recorder {
        fn session_ended(&self, ended: &Ended<'_>) {
            self.0.lock().unwrap().push((ended.reason, ended.core.to_owned()));
            self.1.lock().unwrap().push((
                ended.loaded,
                ended.code,
                ended.last_lines.to_vec(),
                ended.start_error.map(str::to_owned),
            ));
        }
    }

    impl Recorder {
        /// The reasons recorded, once `n` sessions have ended.
        async fn ended(&self, n: usize) -> Vec<EndReason> {
            for _ in 0..200 {
                let ended = self.0.lock().unwrap().clone();
                if ended.len() >= n {
                    return ended.into_iter().map(|(reason, _)| reason).collect();
                }
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
            panic!("{n} session(s) did not end: {:?}", self.0.lock().unwrap());
        }
    }

    fn workers_with(
        dir: &Path,
        script: &str,
        stop_timeout: Duration,
        observer: Arc<dyn Observer>,
    ) -> Arc<Workers> {
        let bin = dir.join("worker.sh");
        write_script(&bin, script);
        Workers::new(WorkerConfig {
            worker_bin: bin,
            ports: (40000, 40001),
            bind_ip: "127.0.0.1".parse().unwrap(),
            advertise_ip: None,
            advertise_ipv6: sovemu_ipc::net::Ipv6Advertise::Auto,
            stun_servers: Vec::new(),
            forwarded: ForwardedPorts::default(),
            bios_dir: dir.join("bios"),
            idle_timeout_secs: 0,
            video_kbps: 1000,
            video_min_kbps: 300,
            video_max_kbps: 2000,
            audio_kbps: 64,
            video: crate::encoders::VideoSettings {
                cpu_used: 7,
                min_quantizer: 2,
                error_resilient: false,
                chroma_444: true,
            },
            replay_frames: None,
            start_timeout: Duration::from_secs(10),
            stop_timeout,
            rewind_seconds: 0,
            rewind_max_mb: 0,
            fast_forward: 1,
            keyframe_interval: 60,
            drop_video_percent: 0.0,
            delay_video_ms: 0,
            drop_video_burst_ms: 0,
            limit_video_kbps: 0,
            jitter_video_ms: 0,
            dropout_keyframe_ms: 700,
            probe_ms: 2000,
            probe_lan_ms: 750,
            input_lapse_ms: 500,
            udp_dscp: 0,
            health_interval_secs: 10,
            gpu: "off".into(),
            log_format: "text",
            observer,
            cgroups: None,
            sandbox: true,
            sandbox_read: Vec::new(),
        })
    }

    fn launch(dir: &Path, user_id: i64, game_id: i64) -> Launch {
        Launch {
            user_id,
            game_id,
            system: "nes".into(),
            title: format!("game {game_id}"),
            core: dir.join("core.so"),
            rom: dir.join("game.nes"),
            save_dir: dir.join("saves"),
            state_dir: dir.join("states"),
            patch: None,
            variables: Vec::new(),
            run_ahead: 0,
            prescale: 1,
            video_threads: 1,
            screen_content: false,
            limits: Limits::default(),
            after_exit: None,
            start_id: None,
        }
    }

    fn free_ports(workers: &Workers) -> usize {
        workers.lock().free_ports.len()
    }

    /// The reaper returns a port just after the exit; give it a moment.
    async fn settle(workers: &Workers, ports: usize) {
        for _ in 0..100 {
            if free_ports(workers) == ports {
                return;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        assert_eq!(free_ports(workers), ports, "ports back in the pool");
    }

    #[tokio::test]
    async fn a_new_start_ends_the_previous_session_and_reuses_its_port() {
        let dir = dir("restart");
        let workers = workers(&dir, "exit 0", Duration::from_secs(5));
        for game in 1..=5 {
            let session = workers.start(launch(&dir, 1, game)).await.unwrap();
            assert_eq!(session.info().game_id, game);
            assert_eq!(workers.count(), 1, "one session per user");
        }
        workers.stop_all().await;
        settle(&workers, 2).await;
        assert_eq!(workers.count(), 0);
    }

    #[tokio::test]
    async fn a_worker_logs_with_its_session_id_and_the_servers_format() {
        let dir = dir("args");
        let workers = workers(&dir, "exit 0", Duration::from_secs(5));
        let session = workers.start(launch(&dir, 1, 1)).await.unwrap();
        let args = std::fs::read_to_string(dir.join("args")).unwrap();
        assert!(args.contains(&format!("--session-id {}", session.id)), "{args}");
        assert!(args.contains("--log-format text"), "{args}");
        workers.stop_all().await;
    }

    #[tokio::test]
    async fn each_session_has_a_temp_folder_of_its_own_until_it_ends() {
        let dir = dir("tmp");
        let script = WORKER.replace("THEN", "exit 0").replacen(
            "echo '{",
            "echo \"$TMPDIR\" > \"$(dirname \"$0\")/tmpdir\"\ntouch \"$TMPDIR/scratch\"\necho '{",
            1,
        );
        let recorder = Arc::new(Recorder::default());
        let workers = workers_with(&dir, &script, Duration::from_secs(5), recorder.clone());
        let session = workers.start(launch(&dir, 1, 1)).await.unwrap();
        let tmp = PathBuf::from(std::fs::read_to_string(dir.join("tmpdir")).unwrap().trim());
        assert_eq!(tmp, std::env::temp_dir().join(format!("sovemu-session-{}", session.id)));
        assert!(tmp.join("scratch").exists(), "the worker writes there");
        let mode = std::fs::metadata(&tmp).unwrap().permissions().mode();
        assert_eq!(mode & 0o777, 0o700);
        let args = std::fs::read_to_string(dir.join("args")).unwrap();
        assert!(args.contains(&format!("--system-dir {}", tmp.join("system").display())), "{args}");

        workers.stop_all().await;
        recorder.ended(1).await;
        settle(&workers, 2).await;
        assert!(!tmp.exists(), "removed with what the worker left in it");
    }

    #[tokio::test]
    async fn a_start_that_fails_before_its_worker_gives_its_port_back() {
        let dir = dir("early-failure");
        let workers = workers(&dir, "exit 0", Duration::from_secs(5));
        std::fs::write(dir.join("not-a-folder"), b"").unwrap();
        let save_dir = dir.join("not-a-folder").join("saves");
        assert!(workers.start(Launch { save_dir, ..launch(&dir, 1, 1) }).await.is_err());
        assert_eq!(free_ports(&workers), 2);
    }

    /// A connection-test worker: answers the offer, then lingers as a real one would.
    const ANSWERING: &str = r#"#!/bin/sh
echo "$@" > "$(dirname "$0")/args"
read offer
echo '{"type":"answer","id":1,"answer":{"type":"answer","sdp":"v=0 test"}}'
sleep 0.3
"#;

    #[tokio::test]
    async fn a_connection_test_answers_on_a_pooled_port_and_gives_it_back() {
        let dir = dir("conntest");
        let workers = workers_with(&dir, ANSWERING, Duration::from_secs(5), Arc::new(()));
        let offer = SessionDescription { kind: sovemu_protocol::SdpKind::Offer, sdp: "v=0".into() };
        let answer = workers.test_connection(offer, 1).await.unwrap();
        assert_eq!(answer.sdp, "v=0 test");
        let args = std::fs::read_to_string(dir.join("args")).unwrap();
        assert!(args.starts_with("connection-test --udp 127.0.0.1:4000"), "{args}");
        assert!(args.contains("--timeout 30"), "{args}");
        assert!(
            args.contains("--video-max-kbps 2000 --audio-kbps 64"),
            "the stream's ceiling: {args}"
        );
        assert_eq!(workers.ports_in_use(), 1, "held while the worker runs");
        settle(&workers, 2).await;
        assert_eq!(workers.count(), 0, "a test is not a session");
    }

    #[tokio::test]
    async fn connection_tests_are_limited_per_user_and_server_wide() {
        let dir = dir("conntest-limits");
        let workers = workers_with(&dir, ANSWERING, Duration::from_secs(5), Arc::new(()));
        let offer =
            || SessionDescription { kind: sovemu_protocol::SdpKind::Offer, sdp: "v=0".into() };
        let refused = |e: Error| match e {
            Error::Refused(why) => why,
            e => panic!("expected a refusal: {e}"),
        };
        workers.test_connection(offer(), 1).await.unwrap();
        let why = refused(workers.test_connection(offer(), 1).await.unwrap_err());
        assert!(why.contains("already running for you"), "{why}");
        workers.test_connection(offer(), 2).await.unwrap();
        // Both ports are held now, but the limit on running tests says so before the pool does.
        let why = refused(workers.test_connection(offer(), 3).await.unwrap_err());
        assert!(why.contains("Two connection tests are running"), "{why}");
        settle(&workers, 2).await;

        // Five starts in ten minutes (the first was above), then no more.
        let now = Instant::now();
        let (tell, _told) = tokio::sync::mpsc::unbounded_channel();
        for _ in 0..4 {
            let port = workers.admit_test(1, tell.clone(), now).unwrap();
            workers.end_test(port);
        }
        let why = refused(workers.admit_test(1, tell.clone(), now).unwrap_err());
        assert!(why.contains("five connection tests in ten minutes"), "{why}");
        let later = now + Duration::from_secs(601);
        let port = workers.admit_test(1, tell, later).expect("the window has passed");
        workers.end_test(port);
    }

    #[tokio::test]
    async fn the_relay_reaches_a_running_test_on_its_port() {
        let dir = dir("conntest-relay");
        let script = r#"#!/bin/sh
read offer
echo '{"type":"answer","id":1,"answer":{"type":"answer","sdp":"v=0 test"}}'
read relayed
echo "$relayed" > "$(dirname "$0")/relayed"
"#;
        let workers = workers_with(&dir, script, Duration::from_secs(5), Arc::new(()));
        let offer = SessionDescription { kind: sovemu_protocol::SdpKind::Offer, sdp: "v=0".into() };
        workers.test_connection(offer, 1).await.unwrap();
        let relayed = Request::Relayed {
            id: 0,
            from: "127.0.0.1:61000".parse().unwrap(),
            transport: sovemu_ipc::RelayTransport::Tcp,
        };
        assert!(!workers.tell_test(40001, relayed.clone()), "no test on that port");
        assert!(workers.tell_test(40000, relayed));
        settle(&workers, 2).await;
        let line = std::fs::read_to_string(dir.join("relayed")).unwrap();
        assert!(line.contains(r#""type":"relayed""#) && line.contains("tcp"), "{line}");
    }

    #[tokio::test]
    async fn workers_are_told_the_ipv6_setting_only_when_it_is_not_auto() {
        let dir = dir("ipv6-arg");
        let workers = workers(&dir, "exit 0", Duration::from_secs(5));
        let args = |workers: &Workers| -> Vec<String> {
            let command = workers.worker_command("session", 4000);
            command.as_std().get_args().map(|a| a.to_string_lossy().into_owned()).collect()
        };
        assert!(
            !args(&workers).contains(&"--advertise-ipv6".to_string()),
            "auto is the worker's own default"
        );
        for (setting, arg) in [
            (sovemu_ipc::net::Ipv6Advertise::Off, "off"),
            (sovemu_ipc::net::Ipv6Advertise::Address("2600::5".parse().unwrap()), "2600::5"),
        ] {
            let set =
                Workers::new(WorkerConfig { advertise_ipv6: setting, ..workers.config.clone() });
            let args = args(&set);
            let at = args.iter().position(|a| a == "--advertise-ipv6").expect("passed");
            assert_eq!(args[at + 1], arg);
        }
    }

    #[tokio::test]
    async fn a_connection_test_that_never_answers_says_so_and_frees_its_port() {
        let dir = dir("conntest-silent");
        let workers =
            workers_with(&dir, "#!/bin/sh\nexit 3\n", Duration::from_secs(5), Arc::new(()));
        let offer = SessionDescription { kind: sovemu_protocol::SdpKind::Offer, sdp: "v=0".into() };
        let e = workers.test_connection(offer, 1).await.unwrap_err();
        assert!(matches!(e, Error::Exited), "{e}");
        settle(&workers, 2).await;
    }

    #[tokio::test]
    async fn a_connection_test_needs_a_free_port() {
        let dir = dir("conntest-full");
        let workers = workers(&dir, "exec sleep 600", Duration::from_millis(300));
        workers.start(launch(&dir, 1, 1)).await.unwrap();
        workers.start(launch(&dir, 2, 2)).await.unwrap();
        let offer = SessionDescription { kind: sovemu_protocol::SdpKind::Offer, sdp: "v=0".into() };
        let e = workers.test_connection(offer, 1).await.unwrap_err();
        assert!(matches!(e, Error::NoPort(2)), "{e}");
        workers.stop_all().await;
        settle(&workers, 2).await;
    }

    #[tokio::test]
    async fn run_ahead_reaches_the_worker_only_when_on() {
        let dir = dir("runahead");
        let workers = workers(&dir, "exit 0", Duration::from_secs(5));
        workers.start(Launch { run_ahead: 2, ..launch(&dir, 1, 1) }).await.unwrap();
        let args = std::fs::read_to_string(dir.join("args")).unwrap();
        assert!(args.contains("--run-ahead 2"), "{args}");
        workers.start(launch(&dir, 1, 2)).await.unwrap();
        let args = std::fs::read_to_string(dir.join("args")).unwrap();
        assert!(!args.contains("--run-ahead"), "off is the worker's default: {args}");
        workers.stop_all().await;
        settle(&workers, 2).await;
    }

    #[tokio::test]
    async fn the_launch_s_limits_reach_the_worker() {
        let dir = dir("limits");
        let workers = workers(&dir, "exit 0", Duration::from_secs(5));
        let limits = Limits { memory_mb: 768, open_files: 99, ..Limits::default() };
        workers.start(Launch { limits, ..launch(&dir, 1, 1) }).await.unwrap();
        let args = std::fs::read_to_string(dir.join("args")).unwrap();
        assert!(args.contains("--memory-limit-mb 768 --open-files-limit 99"), "{args}");
        workers.stop_all().await;
        settle(&workers, 2).await;
    }

    #[tokio::test]
    async fn the_launch_s_prescale_reaches_the_worker() {
        let dir = dir("prescale");
        let workers = workers(&dir, "exit 0", Duration::from_secs(5));
        workers.start(Launch { prescale: 2, ..launch(&dir, 1, 1) }).await.unwrap();
        let args = std::fs::read_to_string(dir.join("args")).unwrap();
        assert!(args.contains("--video-prescale 2"), "{args}");
        workers.start(launch(&dir, 1, 2)).await.unwrap();
        let args = std::fs::read_to_string(dir.join("args")).unwrap();
        assert!(args.contains("--video-prescale 1"), "{args}");
        workers.stop_all().await;
        settle(&workers, 2).await;
    }

    #[tokio::test]
    async fn the_vp9_settings_reach_the_worker_each_as_one_argument() {
        // Joined with `=`: as two words, a negative speed would read as a flag of its own.
        let dir = dir("cpu-used");
        let workers = workers(&dir, "exit 0", Duration::from_secs(5));
        workers.start(launch(&dir, 1, 1)).await.unwrap();
        let args = std::fs::read_to_string(dir.join("args")).unwrap();
        for expected in [
            "--video-cpu-used=7",
            "--video-min-quantizer=2",
            "--video-error-resilient=false",
            "--video-chroma-444=true",
            "--video-threads=1",
            "--video-screen-content=false",
        ] {
            assert!(args.contains(expected), "{expected} in {args}");
        }
        assert!(!args.contains("--video-codec") && !args.contains("--video-vp9"), "{args}");
        workers.stop_all().await;
        settle(&workers, 2).await;
    }

    #[test]
    fn why_a_worker_ended() {
        use EndReason as R;
        let none = crate::limits::Events::default();
        assert_eq!(end_reason(true, none, Some(ExitReason::Stopped), None, Some(0)), R::Killed);
        assert_eq!(end_reason(false, none, Some(ExitReason::Idle), None, Some(0)), R::Idle);
        assert_eq!(end_reason(false, none, Some(ExitReason::Error), None, Some(1)), R::Error);
        assert_eq!(end_reason(false, none, None, Some(11), None), R::Crashed, "a segfault");
        assert_eq!(end_reason(false, none, None, None, Some(1)), R::Error, "a failed load");
        assert_eq!(end_reason(false, none, None, None, Some(0)), R::Exited);
        let memory = Some(ExitReason::MemoryLimit);
        assert_eq!(end_reason(false, none, memory, Some(6), None), R::OverLimit, "it said so");
    }

    #[test]
    fn a_cgroup_s_kills_are_the_limits_and_say_which() {
        use crate::limits::Events;
        use EndReason as R;
        let oom = Events { oom_killed: true, threads_refused: false };
        let threads = Events { oom_killed: false, threads_refused: true };
        assert_eq!(end_reason(false, oom, None, Some(9), None), R::OverLimit);
        assert_eq!(end_reason(true, oom, None, Some(9), None), R::Killed, "the server's own kill");
        assert_eq!(end_reason(false, threads, None, Some(6), None), R::OverLimit);
        assert_eq!(
            end_reason(false, threads, Some(ExitReason::Stopped), None, Some(0)),
            R::Stopped,
            "a refused thread it lived through"
        );
        let limits = Limits { memory_mb: 512, threads: 64, ..Limits::default() };
        assert_eq!(over_limit(oom, &limits), "it used more than its 512 MiB of memory");
        assert_eq!(over_limit(threads, &limits), "it needed more than its 64 threads");
        assert_eq!(
            over_limit(Events::default(), &limits),
            "it used more than its 512 MiB of memory"
        );
    }

    #[tokio::test]
    async fn a_worker_that_says_why_it_stops_is_recorded_so() {
        let dir = dir("exiting");
        let recorder = Arc::new(Recorder::default());
        let then = r#"echo '{"type":"exiting","reason":"stopped"}'; exit 0"#;
        let workers = workers_with(
            &dir,
            &WORKER.replace("THEN", then),
            Duration::from_secs(5),
            recorder.clone(),
        );
        workers.start(launch(&dir, 1, 1)).await.unwrap();
        workers.stop_all().await;
        assert_eq!(recorder.ended(1).await, [EndReason::Stopped]);
        assert_eq!(recorder.0.lock().unwrap()[0].1, "core", "the core's file name");
    }

    #[tokio::test]
    async fn a_worker_killed_by_a_signal_is_a_crash() {
        let dir = dir("crash");
        let recorder = Arc::new(Recorder::default());
        let crash = r#"#!/bin/sh
echo '{"type":"ready","udp_port":1,"core":"fake","width":320,"height":240,"fps":60.0}'
echo "the core's last words" >&2
kill -SEGV $$
"#;
        let workers = workers_with(&dir, crash, Duration::from_secs(5), recorder.clone());
        workers.start(launch(&dir, 1, 1)).await.unwrap();
        assert_eq!(recorder.ended(1).await, [EndReason::Crashed]);
        let (loaded, _, lines, start_error) = recorder.1.lock().unwrap()[0].clone();
        assert!(loaded, "it had loaded: a crash while playing");
        assert_eq!(start_error, None);
        assert_eq!(lines, ["the core's last words"], "what to tell the admin");
        settle(&workers, 2).await;
    }

    #[tokio::test]
    async fn a_game_that_fails_to_load_says_so_with_its_last_words() {
        let dir = dir("load-fails");
        let recorder = Arc::new(Recorder::default());
        let fails = r#"#!/bin/sh
echo "missing BIOS: scph5501.bin" >&2
echo '{"type":"failed","message":"the core could not load the game"}'
exit 2
"#;
        let workers = workers_with(&dir, fails, Duration::from_secs(5), recorder.clone());
        assert!(workers.start(launch(&dir, 1, 1)).await.is_err());
        assert_eq!(recorder.ended(1).await, [EndReason::Error]);
        let (loaded, code, lines, start_error) = recorder.1.lock().unwrap()[0].clone();
        assert_eq!((loaded, code), (false, Some(2)), "ended while starting");
        assert_eq!(lines, ["missing BIOS: scph5501.bin"]);
        assert_eq!(start_error.as_deref(), Some("the core could not load the game"));
        settle(&workers, 2).await;
    }

    #[tokio::test]
    async fn a_worker_that_exits_quietly_while_loading_is_a_failed_start() {
        let dir = dir("load-quiet");
        let recorder = Arc::new(Recorder::default());
        let workers =
            workers_with(&dir, "#!/bin/sh\nexit 0\n", Duration::from_secs(5), recorder.clone());
        assert!(workers.start(launch(&dir, 1, 1)).await.is_err());
        assert_eq!(recorder.ended(1).await, [EndReason::Exited], "a clean exit, but no game");
        let (loaded, _, _, start_error) = recorder.1.lock().unwrap()[0].clone();
        assert!(!loaded);
        assert_eq!(start_error.as_deref(), Some("the worker exited while loading the game"));
        settle(&workers, 2).await;
    }

    #[tokio::test]
    async fn a_worker_binary_that_will_not_start_fails_before_any_worker() {
        let dir = dir("no-binary");
        let workers = workers(&dir, "exit 0", Duration::from_secs(5));
        let workers = Workers::new(WorkerConfig {
            worker_bin: dir.join("missing"),
            ..workers.config.clone()
        });
        let e = workers.start(launch(&dir, 1, 1)).await.unwrap_err();
        assert!(e.before_worker(), "{e}");
        settle(&workers, 2).await;
    }

    #[test]
    fn a_clients_decode_times_are_told_as_a_mean_every_so_many_reports() {
        let stats = |decode_ms| ClientStats { decode_ms, ..ClientStats::default() };
        let mut live = Live { device: Some("family-1".into()), ..Live::default() };
        let video = sovemu_protocol::VideoPath { codec: "vp8".into(), ..Default::default() };
        live.pipeline = Some(Pipeline { video, ..Pipeline::default() });
        // Reports with no decode time, or a senseless one, are not counted; nor are the
        // decoder's first, warming up, nor any from a paused game.
        assert_eq!(live.measure(&stats(None)), None);
        assert_eq!(live.measure(&stats(Some(f64::NAN))), None);
        assert_eq!(live.measure(&stats(Some(0.0))), None);
        for _ in 0..DECODE_WARMUP {
            assert_eq!(live.measure(&stats(Some(40.0))), None);
        }
        let paused =
            ClientStats { decode_ms: Some(40.0), fps: Some(0.0), ..ClientStats::default() };
        assert_eq!(live.measure(&paused), None);
        let mut told = Vec::new();
        for n in 0..crate::DECODE_REPORT_SAMPLES * 2 {
            told.extend(live.measure(&stats(Some(if n % 2 == 0 { 6.0 } else { 8.0 }))));
        }
        let twenty = crate::DECODE_REPORT_SAMPLES;
        assert_eq!(
            told,
            [
                ("family-1".to_owned(), "vp8".to_owned(), 7.0, twenty),
                ("family-1".to_owned(), "vp8".to_owned(), 7.0, twenty * 2)
            ]
        );
        // A client leaving with a few reports since the last mean has them told; with fewer,
        // nothing. Either way its count starts over.
        for _ in 0..DECODE_FLUSH_MIN {
            live.measure(&stats(Some(9.0)));
        }
        let flushed = live.flush().unwrap();
        assert_eq!(
            (flushed.2 * 100.0).round() / 100.0,
            ((7.0 * 40.0 + 9.0 * 5.0) / 45.0 * 100.0_f64).round() / 100.0
        );
        assert_eq!(flushed.3, twenty * 2 + DECODE_FLUSH_MIN);
        assert_eq!(live.flush(), None);
        // Nothing is told of a client whose device is not known (it sent no capabilities).
        let mut unknown = Live { pipeline: live.pipeline.clone(), ..Live::default() };
        for _ in 0..twenty {
            assert_eq!(unknown.measure(&stats(Some(5.0))), None);
        }
    }

    #[test]
    fn a_failed_start_or_a_crash_is_a_failure_and_quitting_is_not() {
        let ended = |reason, start_error: Option<&'static str>| Ended {
            user_id: 1,
            game_id: 1,
            title: "",
            system: "nes",
            core: "core",
            reason,
            ran: Duration::ZERO,
            loaded: start_error.is_none(),
            code: None,
            signal: None,
            last_lines: &[],
            start_error,
            over_limit: None,
        };
        for reason in [EndReason::Stopped, EndReason::Idle, EndReason::ControllerGone] {
            assert!(!ended(reason, None).failed(), "{reason:?}");
        }
        for reason in
            [EndReason::Error, EndReason::Crashed, EndReason::Killed, EndReason::OverLimit]
        {
            assert!(ended(reason, None).failed(), "{reason:?}");
        }
        assert!(ended(EndReason::Exited, Some("exited while loading")).failed());
    }

    /// Remembers each worker line, with its session.
    #[derive(Debug, Default)]
    struct Lines(Mutex<Vec<(String, String)>>);

    impl Observer for Lines {
        fn worker_line(&self, session_id: &str, line: &str) {
            self.0.lock().unwrap().push((session_id.to_owned(), line.to_owned()));
        }
    }

    #[tokio::test]
    async fn a_workers_lines_reach_the_observer_with_its_session() {
        let dir = dir("worker-lines");
        let lines = Arc::new(Lines::default());
        let script = r#"#!/bin/sh
echo '{"type":"ready","udp_port":1,"core":"fake","width":320,"height":240,"fps":60.0}'
echo "INFO core: loaded the game" >&2
exit 0
"#;
        let workers = workers_with(&dir, script, Duration::from_secs(5), lines.clone());
        let session = workers.start(launch(&dir, 1, 1)).await.unwrap();
        for _ in 0..100 {
            if !lines.0.lock().unwrap().is_empty() {
                break;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        assert_eq!(
            lines.0.lock().unwrap().as_slice(),
            [(session.id.clone(), "INFO core: loaded the game".to_owned())]
        );
        settle(&workers, 2).await;
    }

    #[tokio::test]
    async fn a_worker_the_server_kills_is_recorded_as_killed() {
        let dir = dir("killed");
        let recorder = Arc::new(Recorder::default());
        let script = WORKER.replace("THEN", "exec sleep 600");
        let workers = workers_with(&dir, &script, Duration::from_millis(300), recorder.clone());
        workers.start(launch(&dir, 1, 1)).await.unwrap();
        workers.stop_all().await;
        assert_eq!(recorder.ended(1).await, [EndReason::Killed]);
    }

    #[tokio::test]
    async fn a_worker_slow_to_exit_is_killed_after_the_stop_timeout() {
        let dir = dir("slow");
        let workers = workers(&dir, "exec sleep 600", Duration::from_millis(500));
        let first = workers.start(launch(&dir, 1, 1)).await.unwrap();
        let began = Instant::now();
        let second = workers.start(launch(&dir, 1, 2)).await.unwrap();
        let took = began.elapsed();
        assert!(took >= Duration::from_millis(500), "it had its stop timeout: {took:?}");
        assert!(took < Duration::from_secs(5), "then was killed: {took:?}");
        assert!(*first.process.exited.borrow(), "the first worker is gone");
        assert_eq!(workers.get(&second.id).unwrap().info().game_id, 2);
        workers.stop_all().await;
        settle(&workers, 2).await;
    }

    #[tokio::test]
    async fn a_users_starts_take_turns() {
        let dir = dir("turns");
        let workers = workers(&dir, "exit 0", Duration::from_secs(5));
        let (a, b) =
            tokio::join!(workers.start(launch(&dir, 1, 1)), workers.start(launch(&dir, 1, 2)));
        let (a, b) = (a.unwrap(), b.unwrap());
        assert_eq!(workers.count(), 1, "the second start ended the first: never two at once");
        let live = workers.for_user(1).unwrap();
        assert!(live.id == a.id || live.id == b.id);
        workers.stop_all().await;
        settle(&workers, 2).await;
    }

    #[tokio::test]
    async fn an_abandoned_start_does_not_leak_its_port() {
        let dir = dir("abandoned");
        let workers = workers(&dir, "exit 0", Duration::from_secs(5));
        // Cancel a start while it waits for the worker (as when the browser leaves the page).
        let slow = dir.join("slow.sh");
        write_script(&slow, "#!/bin/sh\nsleep 0.3\nexec \"$0.real\" \"$@\"\n");
        std::fs::rename(dir.join("worker.sh"), dir.join("slow.sh.real")).unwrap();
        let workers = Workers::new(WorkerConfig { worker_bin: slow, ..workers.config.clone() });
        let start = workers.start(launch(&dir, 1, 1));
        assert!(tokio::time::timeout(Duration::from_millis(50), start).await.is_err());
        assert_eq!(free_ports(&workers), 1, "the abandoned worker still has its port");
        assert_eq!((workers.ports_in_use(), workers.count()), (1, 0), "held without a session");
        // It finishes loading, finds its stdin closed, and exits on its own.
        settle(&workers, 2).await;
        assert_eq!((workers.ports_in_use(), workers.port_count()), (0, 2));
    }

    #[tokio::test]
    async fn a_worker_is_told_the_address_the_router_forwards_to_its_port() {
        let dir = dir("forwarded");
        let workers = workers(&dir, "exit 0", Duration::from_secs(5));
        let public: SocketAddr = "203.0.113.7:51000".parse().unwrap();
        workers.config.forwarded.set(HashMap::from([(40000, public)]));
        let args = |port| -> Vec<String> {
            let command = workers.worker_command("session", port);
            command.as_std().get_args().map(|a| a.to_string_lossy().into_owned()).collect()
        };
        let first = args(40000);
        assert!(first.windows(2).any(|w| w == ["--public", "203.0.113.7:51000"]), "{first:?}");
        assert!(!args(40001).contains(&"--public".to_owned()), "that port isn't forwarded");
    }
}
