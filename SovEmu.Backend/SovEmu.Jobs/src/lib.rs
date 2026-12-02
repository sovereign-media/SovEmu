//! The job runner: background work the server does on its own or an admin starts, with the
//! same guarantees for every job. What each job does, and when it runs, is the server's; this
//! crate only runs them.
//!
//! Every run goes through [`Jobs`], which gives each job the same guarantees:
//! - one run of a job at a time: starting one that is running is [`JobError::Running`];
//! - jobs that would get in each other's way wait for each other (a scan and a mirror sync both
//!   rewrite the games table, so they share a lane);
//! - every run is a row in `job_runs` (what started it, how it ended, how long it took, what it
//!   did) and runs in a `job` span, so its log lines carry the job's name;
//! - a run that panics is a failed run, and its schedule carries on;
//! - on shutdown ([`Jobs::shutdown`]) every run is cancelled and recorded as cancelled, and no
//!   new one starts.
//!
//! A scheduled job ([`Jobs::schedule`]) runs its interval after the previous scheduled run
//! ended, so a slow run is never followed by a burst of catch-up runs. Work too frequent to be a
//! job (a reading every few seconds) is a sampler ([`Jobs::sampler`]): stopped on shutdown and
//! kept alive through panics like a job, but with no history.

use std::collections::HashMap;
use std::future::Future;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime};

use opentelemetry::KeyValue;
use sqlx::SqlitePool;
use tokio::task::AbortHandle;
use tokio_util::sync::CancellationToken;
use tokio_util::task::TaskTracker;
use tracing::Instrument;

/// The jobs there are. Their names are stored in `job_runs`: never rename one.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Job {
    Scan,
    MirrorSync,
    Metadata,
    Maintenance,
    Backup,
    Reconcile,
    /// Downloads the pictures and videos lookups found.
    Downloads,
}

/// Jobs that must not run at the same time share a lane, and wait for each other in it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Lane {
    /// Rewrites the games table: a scan, and a mirror sync (which ends with one); or reads it to
    /// delete what removed games left (a reconcile).
    Library,
}

impl Job {
    pub const ALL: [Job; 7] = [
        Job::Scan,
        Job::MirrorSync,
        Job::Reconcile,
        Job::Metadata,
        Job::Downloads,
        Job::Maintenance,
        Job::Backup,
    ];

    pub fn name(self) -> &'static str {
        match self {
            Job::Scan => "scan",
            Job::MirrorSync => "mirror_sync",
            Job::Metadata => "metadata",
            Job::Maintenance => "maintenance",
            Job::Backup => "backup",
            Job::Reconcile => "reconcile",
            Job::Downloads => "downloads",
        }
    }

    /// Its name for people, as the Jobs page shows it.
    pub fn label(self) -> &'static str {
        match self {
            Job::Scan => "Library scan",
            Job::MirrorSync => "Mirror sync",
            Job::Metadata => "Game information",
            Job::Maintenance => "Database upkeep",
            Job::Backup => "Backup",
            Job::Reconcile => "Library check",
            Job::Downloads => "Artwork and videos",
        }
    }

    fn from_name(name: &str) -> Option<Job> {
        Job::ALL.into_iter().find(|j| j.name() == name)
    }

    pub fn description(self) -> &'static str {
        match self {
            Job::Scan => {
                "Rescans the library: new games added, changed ones updated, missing ones removed."
            }
            Job::MirrorSync => {
                "Copies the library's source into the local mirror, then rescans it."
            }
            Job::Metadata => {
                "Looks up game information, and where its artwork and video are, for games missing them."
            }
            Job::Downloads => {
                "Downloads the box art, screenshots, logos and videos lookups found, from the source that found each."
            }
            Job::Maintenance => {
                "Deletes expired sign-ins and old job history, and keeps the database compact and its query plans current."
            }
            Job::Backup => {
                "Backs up the database, the signing keys and every save into one file, keeping the newest."
            }
            Job::Reconcile => {
                "Deletes the game information and artwork of games no longer in the library, and fetches again what is missing."
            }
        }
    }

    fn lane(self) -> Option<Lane> {
        match self {
            Job::Scan | Job::MirrorSync | Job::Reconcile => Some(Lane::Library),
            Job::Metadata | Job::Downloads | Job::Maintenance | Job::Backup => None,
        }
    }
}

/// What started a run. Stored in `job_runs`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Trigger {
    Startup,
    Schedule,
    Admin,
}

impl Trigger {
    pub fn as_str(self) -> &'static str {
        match self {
            Trigger::Startup => "startup",
            Trigger::Schedule => "schedule",
            Trigger::Admin => "admin",
        }
    }

    fn from_str(s: &str) -> Trigger {
        match s {
            "startup" => Trigger::Startup,
            "schedule" => Trigger::Schedule,
            _ => Trigger::Admin,
        }
    }
}

/// How a run ended. Stored in `job_runs`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Outcome {
    Running,
    Succeeded,
    Failed,
    /// Stopped by the server shutting down.
    Cancelled,
    /// Found still running at startup: the server stopped without finishing it.
    Interrupted,
}

impl Outcome {
    pub fn as_str(self) -> &'static str {
        match self {
            Outcome::Running => "running",
            Outcome::Succeeded => "succeeded",
            Outcome::Failed => "failed",
            Outcome::Cancelled => "cancelled",
            Outcome::Interrupted => "interrupted",
        }
    }

    fn from_str(s: &str) -> Outcome {
        match s {
            "running" => Outcome::Running,
            "succeeded" => Outcome::Succeeded,
            "cancelled" => Outcome::Cancelled,
            "interrupted" => Outcome::Interrupted,
            _ => Outcome::Failed,
        }
    }
}

/// Why a run did not succeed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum JobError {
    /// The job is already running; this run did not start.
    Running,
    /// The job is not available on this server (a mirror sync outside `mirror` mode).
    Unavailable,
    /// The server is shutting down: the run was cancelled, or never started.
    Cancelled,
    /// The run failed (or panicked): why.
    Failed(String),
}

impl std::fmt::Display for JobError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Running => f.write_str("that job is already running"),
            Self::Unavailable => f.write_str("that job does not run on this server"),
            Self::Cancelled => f.write_str("the server is shutting down"),
            Self::Failed(message) => f.write_str(message),
        }
    }
}

impl std::error::Error for JobError {}

/// What a run did, for its `job_runs` row.
pub trait Summary {
    fn summary(&self) -> Option<String>;
}

impl Summary for () {
    fn summary(&self) -> Option<String> {
        None
    }
}

impl Summary for String {
    fn summary(&self) -> Option<String> {
        Some(self.clone())
    }
}

/// A job's state now: whether it is running, and when it next runs on its own.
#[derive(Debug, Clone)]
pub struct JobInfo {
    pub job: Job,
    pub every: Option<Duration>,
    pub next_at: Option<SystemTime>,
    pub running: Option<(Trigger, SystemTime)>,
}

/// One run, as `job_runs` has it. Times are Unix seconds.
#[derive(Debug, Clone)]
pub struct JobRun {
    pub id: i64,
    pub job: Job,
    pub trigger: Trigger,
    pub outcome: Outcome,
    pub started_at: i64,
    pub finished_at: Option<i64>,
    pub duration_ms: Option<i64>,
    pub message: Option<String>,
}

#[derive(Debug, Default)]
struct Slot {
    running: Option<(Trigger, SystemTime)>,
    next_at: Option<SystemTime>,
}

/// Runs the jobs (see the module's notes). Cheap to clone: shared.
#[derive(Clone)]
pub struct Jobs(Arc<Inner>);

struct Inner {
    db: SqlitePool,
    cancel: CancellationToken,
    tasks: TaskTracker,
    library: tokio::sync::Mutex<()>,
    slots: Mutex<HashMap<Job, Slot>>,
}

impl std::fmt::Debug for Jobs {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Jobs").finish_non_exhaustive()
    }
}

/// Clears a job's `running` mark however its run ends.
struct Release(Arc<Inner>, Job);

impl Drop for Release {
    fn drop(&mut self) {
        if let Some(slot) = self.0.slots.lock().unwrap_or_else(|e| e.into_inner()).get_mut(&self.1)
        {
            slot.running = None;
        }
    }
}

/// Aborts a run's task if whatever waits on it is dropped (the server shutting down).
struct AbortOnDrop(AbortHandle);

impl Drop for AbortOnDrop {
    fn drop(&mut self) {
        self.0.abort();
    }
}

impl Jobs {
    /// The job runner, over the database its history goes in. A run left `running` by a
    /// server that stopped without finishing it is marked `interrupted`.
    pub async fn new(db: SqlitePool) -> sqlx::Result<Self> {
        sqlx::query(
            "UPDATE job_runs SET outcome = 'interrupted', finished_at = datetime('now')
             WHERE outcome = 'running'",
        )
        .execute(&db)
        .await?;
        Ok(Self(Arc::new(Inner {
            db,
            cancel: CancellationToken::new(),
            tasks: TaskTracker::new(),
            library: tokio::sync::Mutex::new(()),
            slots: Mutex::default(),
        })))
    }

    /// Starts a run of `job` in the background and returns at once; the handle gives its
    /// result. [`JobError::Running`] (and nothing started) if it is running already.
    pub fn start<T, E, F>(
        &self,
        job: Job,
        trigger: Trigger,
        work: F,
    ) -> Result<tokio::task::JoinHandle<Result<T, JobError>>, JobError>
    where
        T: Summary + Send + 'static,
        E: std::fmt::Display + Send + 'static,
        F: Future<Output = Result<T, E>> + Send + 'static,
    {
        if self.0.cancel.is_cancelled() {
            return Err(JobError::Cancelled);
        }
        {
            let mut slots = self.0.slots.lock().unwrap_or_else(|e| e.into_inner());
            let slot = slots.entry(job).or_default();
            if slot.running.is_some() {
                return Err(JobError::Running);
            }
            slot.running = Some((trigger, SystemTime::now()));
        }
        let release = Release(self.0.clone(), job);
        let inner = self.0.clone();
        let span = tracing::info_span!("job", job = job.name(), trigger = trigger.as_str());
        Ok(self.0.tasks.spawn(
            async move {
                let _release = release;
                let id = record_start(&inner.db, job, trigger).await;
                let started = Instant::now();
                let result = tokio::select! {
                    r = execute(&inner, job, work) => r,
                    () = inner.cancel.cancelled() => Err(JobError::Cancelled),
                };
                let elapsed = started.elapsed();
                let (outcome, message) = match &result {
                    Ok(v) => (Outcome::Succeeded, v.summary()),
                    Err(JobError::Failed(m)) => (Outcome::Failed, Some(m.clone())),
                    Err(_) => (Outcome::Cancelled, None),
                };
                match outcome {
                    Outcome::Failed => tracing::warn!(
                        elapsed_s = elapsed.as_secs_f64(),
                        error = message.as_deref().unwrap_or_default(),
                        "job failed"
                    ),
                    _ => tracing::info!(
                        outcome = outcome.as_str(),
                        elapsed_s = elapsed.as_secs_f64(),
                        summary = message.as_deref().unwrap_or_default(),
                        "job finished"
                    ),
                }
                job_duration().record(
                    elapsed.as_secs_f64(),
                    &[KeyValue::new("job", job.name()), KeyValue::new("outcome", outcome.as_str())],
                );
                if let Some(id) = id {
                    record_end(&inner.db, id, outcome, elapsed, message.as_deref()).await;
                }
                result
            }
            .instrument(span),
        ))
    }

    /// Runs `job` and waits for it. The run carries on (and is recorded) if the caller stops
    /// waiting: an admin's request that times out does not cut a scan short.
    pub async fn run<T, E, F>(&self, job: Job, trigger: Trigger, work: F) -> Result<T, JobError>
    where
        T: Summary + Send + 'static,
        E: std::fmt::Display + Send + 'static,
        F: Future<Output = Result<T, E>> + Send + 'static,
    {
        match self.start(job, trigger, work)?.await {
            Ok(result) => result,
            Err(_) => Err(JobError::Cancelled),
        }
    }

    /// Runs `job` every `every`, measured from the end of the previous scheduled run, until the
    /// server shuts down. A turn that finds the job already running (an admin started it) is
    /// skipped.
    pub fn schedule<T, E, F, Fut>(&self, job: Job, every: Duration, make: F)
    where
        T: Summary + Send + 'static,
        F: Fn() -> Fut + Send + 'static,
        E: std::fmt::Display + Send + 'static,
        Fut: Future<Output = Result<T, E>> + Send + 'static,
    {
        let jobs = self.clone();
        self.0.tasks.spawn(async move {
            loop {
                jobs.slot(job, |s| s.next_at = Some(SystemTime::now() + every));
                tokio::select! {
                    () = tokio::time::sleep(every) => {}
                    () = jobs.0.cancel.cancelled() => return,
                }
                jobs.slot(job, |s| s.next_at = None);
                match jobs.run(job, Trigger::Schedule, make()).await {
                    Err(JobError::Running) => {
                        tracing::debug!(job = job.name(), "already running; skipping its turn");
                    }
                    Err(JobError::Cancelled) => return,
                    _ => {}
                }
            }
        });
    }

    /// Runs `work` as a task of the runner's, which [`Jobs::shutdown`] waits for: work that
    /// starts jobs in turn (startup's scan, then what follows it).
    pub fn spawn(&self, work: impl Future<Output = ()> + Send + 'static) {
        self.0.tasks.spawn(work);
    }

    pub fn is_running(&self, job: Job) -> bool {
        let slots = self.0.slots.lock().unwrap_or_else(|e| e.into_inner());
        slots.get(&job).is_some_and(|s| s.running.is_some())
    }

    /// Runs `tick` every `every` until the server shuts down: a sampler, for work too frequent
    /// to be a job (a reading every few seconds). It keeps no history; each tick runs in a task
    /// of its own, so a panic is a failed tick, and a failure is logged once, until a tick
    /// succeeds again. Ticks never overlap, and a late one is not made up.
    pub fn sampler<E, F, Fut>(&self, name: &'static str, every: Duration, tick: F)
    where
        F: Fn() -> Fut + Send + 'static,
        E: std::fmt::Display + Send + 'static,
        Fut: Future<Output = Result<(), E>> + Send + 'static,
    {
        let cancel = self.0.cancel.clone();
        let span = tracing::info_span!("sampler", sampler = name);
        self.0.tasks.spawn(
            async move {
                let mut interval = tokio::time::interval(every);
                interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
                let mut failing = false;
                loop {
                    tokio::select! {
                        _ = interval.tick() => {}
                        () = cancel.cancelled() => return,
                    }
                    let task = tokio::spawn(tick().in_current_span());
                    let _abort = AbortOnDrop(task.abort_handle());
                    let result = tokio::select! {
                        r = task => r,
                        () = cancel.cancelled() => return,
                    };
                    let error = match result {
                        Ok(Ok(())) => None,
                        Ok(Err(e)) => Some(format!("{e:#}")),
                        Err(e) if e.is_panic() => Some("panicked".to_owned()),
                        Err(_) => return,
                    };
                    match error {
                        Some(e) if !failing => {
                            tracing::warn!(error = %e, "sampling failed; logged once until it recovers");
                            failing = true;
                        }
                        None if failing => {
                            tracing::info!("sampling recovered");
                            failing = false;
                        }
                        _ => {}
                    }
                }
            }
            .instrument(span),
        );
    }

    fn slot(&self, job: Job, f: impl FnOnce(&mut Slot)) {
        f(self.0.slots.lock().unwrap_or_else(|e| e.into_inner()).entry(job).or_default());
    }

    /// The state now of each job given, with how often it runs on its own: the jobs this
    /// server has (the server knows which, and their schedules).
    pub fn info(&self, jobs: impl IntoIterator<Item = (Job, Option<Duration>)>) -> Vec<JobInfo> {
        let slots = self.0.slots.lock().unwrap_or_else(|e| e.into_inner());
        jobs.into_iter()
            .map(|(job, every)| {
                let slot = slots.get(&job);
                JobInfo {
                    job,
                    every,
                    next_at: slot.and_then(|s| s.next_at),
                    running: slot.and_then(|s| s.running),
                }
            })
            .collect()
    }

    /// The latest runs, newest first: of one job, or of all.
    pub async fn runs(&self, job: Option<Job>, limit: u32) -> sqlx::Result<Vec<JobRun>> {
        let rows: Vec<RunRow> = sqlx::query_as(
            "SELECT id, job, trigger, outcome, unixepoch(started_at), unixepoch(finished_at),
                    duration_ms, message
             FROM job_runs WHERE ?1 IS NULL OR job = ?1 ORDER BY id DESC LIMIT ?2",
        )
        .bind(job.map(Job::name))
        .bind(limit)
        .fetch_all(&self.0.db)
        .await?;
        Ok(rows.into_iter().filter_map(RunRow::into_run).collect())
    }

    /// Each job's latest run.
    pub async fn last_runs(&self) -> sqlx::Result<HashMap<Job, JobRun>> {
        let rows: Vec<RunRow> = sqlx::query_as(
            "SELECT id, job, trigger, outcome, unixepoch(started_at), unixepoch(finished_at),
                    duration_ms, message
             FROM job_runs WHERE id IN (SELECT MAX(id) FROM job_runs GROUP BY job)",
        )
        .fetch_all(&self.0.db)
        .await?;
        Ok(rows.into_iter().filter_map(RunRow::into_run).map(|r| (r.job, r)).collect())
    }

    /// Cancels every run and schedule, and waits up to `grace` for their history to be written.
    /// Nothing starts afterwards.
    pub async fn shutdown(&self, grace: Duration) {
        self.0.cancel.cancel();
        self.0.tasks.close();
        if tokio::time::timeout(grace, self.0.tasks.wait()).await.is_err() {
            tracing::warn!("background jobs did not stop in time");
        }
    }
}

/// Runs the work in a task of its own (so a panic is the run's failure, not the server's), in
/// its lane if it has one.
async fn execute<T, E, F>(inner: &Inner, job: Job, work: F) -> Result<T, JobError>
where
    T: Send + 'static,
    E: std::fmt::Display + Send + 'static,
    F: Future<Output = Result<T, E>> + Send + 'static,
{
    let _lane = match job.lane() {
        Some(Lane::Library) => Some(inner.library.lock().await),
        None => None,
    };
    let task = tokio::spawn(work.in_current_span());
    let _abort = AbortOnDrop(task.abort_handle());
    match task.await {
        Ok(Ok(v)) => Ok(v),
        Ok(Err(e)) => Err(JobError::Failed(format!("{e:#}"))),
        Err(e) if e.is_panic() => {
            let panic = e.into_panic();
            let what = panic
                .downcast_ref::<&str>()
                .map(|s| (*s).to_owned())
                .or_else(|| panic.downcast_ref::<String>().cloned())
                .unwrap_or_else(|| "unknown panic".into());
            Err(JobError::Failed(format!("panicked: {what}")))
        }
        Err(_) => Err(JobError::Cancelled),
    }
}

type RunRow = (i64, String, String, String, i64, Option<i64>, Option<i64>, Option<String>);

trait IntoRun {
    fn into_run(self) -> Option<JobRun>;
}

impl IntoRun for RunRow {
    fn into_run(self) -> Option<JobRun> {
        let (id, job, trigger, outcome, started_at, finished_at, duration_ms, message) = self;
        Some(JobRun {
            id,
            // A job since removed: its old rows are left for maintenance to prune.
            job: Job::from_name(&job)?,
            trigger: Trigger::from_str(&trigger),
            outcome: Outcome::from_str(&outcome),
            started_at,
            finished_at,
            duration_ms,
            message,
        })
    }
}

/// The run's row; none if it could not be written (the run goes ahead regardless).
async fn record_start(db: &SqlitePool, job: Job, trigger: Trigger) -> Option<i64> {
    let id = sqlx::query_scalar("INSERT INTO job_runs (job, trigger) VALUES (?, ?) RETURNING id")
        .bind(job.name())
        .bind(trigger.as_str())
        .fetch_one(db)
        .await;
    id.inspect_err(|e| tracing::warn!(error = %e, "recording a job's start")).ok()
}

async fn record_end(
    db: &SqlitePool,
    id: i64,
    outcome: Outcome,
    elapsed: Duration,
    message: Option<&str>,
) {
    let r = sqlx::query(
        "UPDATE job_runs SET outcome = ?, finished_at = datetime('now'), duration_ms = ?,
           message = ?
         WHERE id = ?",
    )
    .bind(outcome.as_str())
    .bind(i64::try_from(elapsed.as_millis()).unwrap_or(i64::MAX))
    .bind(message)
    .bind(id)
    .execute(db)
    .await;
    if let Err(e) = r {
        tracing::warn!(error = %e, "recording a job's end");
    }
}

impl Jobs {
    /// Deletes the runs that started more than `history_days` ago (0: keeps them all), for the
    /// server's upkeep. How many it deleted.
    pub async fn prune(&self, history_days: u32) -> sqlx::Result<u64> {
        if history_days == 0 {
            return Ok(0);
        }
        Ok(sqlx::query("DELETE FROM job_runs WHERE started_at < datetime('now', ?)")
            .bind(format!("-{history_days} days"))
            .execute(&self.0.db)
            .await?
            .rows_affected())
    }
}

/// `sovemu.job.duration`: seconds each run took, by job and outcome. Made on first use, after
/// the server has installed its exporter, if any.
fn job_duration() -> &'static opentelemetry::metrics::Histogram<f64> {
    static HISTOGRAM: std::sync::OnceLock<opentelemetry::metrics::Histogram<f64>> =
        std::sync::OnceLock::new();
    HISTOGRAM.get_or_init(|| {
        opentelemetry::global::meter(METER)
            .f64_histogram("sovemu.job.duration")
            .with_unit("s")
            .with_description("How long background jobs' runs took, by job and outcome.")
            .with_boundaries(vec![1.0, 5.0, 30.0, 60.0, 300.0, 900.0, 3600.0, 14400.0])
            .build()
    })
}

/// The meter the server's instruments are made with (its service name).
const METER: &str = "sovemu-server";

#[cfg(test)]
mod tests {
    use super::*;

    async fn db(name: &str) -> (SqlitePool, std::path::PathBuf) {
        let dir = std::env::temp_dir().join(format!("sovemu-jobs-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        (sovemu_db::open(&dir.join("jobs.db")).await.unwrap(), dir)
    }

    async fn outcomes(db: &SqlitePool) -> Vec<(String, String, Option<String>)> {
        sqlx::query_as("SELECT job, outcome, message FROM job_runs ORDER BY id")
            .fetch_all(db)
            .await
            .unwrap()
    }

    #[tokio::test]
    async fn a_run_is_recorded_and_a_second_one_is_refused_while_it_runs() {
        let (db, dir) = db("once").await;
        let jobs = Jobs::new(db.clone()).await.unwrap();
        let (go, wait) = tokio::sync::oneshot::channel::<()>();
        let first = jobs
            .start(Job::Scan, Trigger::Admin, async move {
                wait.await.ok();
                Ok::<_, anyhow::Error>("did it".to_owned())
            })
            .unwrap();
        assert_eq!(
            jobs.start(Job::Scan, Trigger::Schedule, async { Ok::<_, anyhow::Error>(()) })
                .unwrap_err(),
            JobError::Running
        );
        // Another job is not held up by it.
        jobs.run(Job::Maintenance, Trigger::Admin, async { Ok::<_, anyhow::Error>(()) })
            .await
            .unwrap();
        go.send(()).unwrap();
        assert_eq!(first.await.unwrap().unwrap(), "did it");
        // Each run writes its row from its own task, so the two rows may land in either order.
        let mut rows = outcomes(&db).await;
        rows.sort();
        assert_eq!(
            rows,
            [
                ("maintenance".into(), "succeeded".into(), None),
                ("scan".into(), "succeeded".into(), Some("did it".into())),
            ]
        );
        // Not running any more, so it can start again.
        jobs.run(Job::Scan, Trigger::Admin, async { Ok::<_, anyhow::Error>(()) }).await.unwrap();
        let last = jobs.last_runs().await.unwrap();
        assert_eq!(last[&Job::Scan].trigger, Trigger::Admin);
        assert_eq!(jobs.runs(Some(Job::Scan), 10).await.unwrap().len(), 2);
        std::fs::remove_dir_all(&dir).ok();
    }

    #[tokio::test]
    async fn failures_and_panics_are_failed_runs() {
        let (db, dir) = db("fail").await;
        let jobs = Jobs::new(db.clone()).await.unwrap();
        let e = jobs
            .run(Job::Scan, Trigger::Admin, async {
                anyhow::bail!("no library") as anyhow::Result<()>
            })
            .await
            .unwrap_err();
        assert_eq!(e, JobError::Failed("no library".into()));
        let e = jobs
            .run(Job::Scan, Trigger::Admin, async {
                if true {
                    panic!("boom");
                }
                Ok::<_, anyhow::Error>(())
            })
            .await
            .unwrap_err();
        assert_eq!(e, JobError::Failed("panicked: boom".into()));
        let rows = outcomes(&db).await;
        assert_eq!(rows[0].1, "failed");
        assert_eq!(rows[1], ("scan".into(), "failed".into(), Some("panicked: boom".into())));
        // A panic does not leave the job marked as running.
        jobs.run(Job::Scan, Trigger::Admin, async { Ok::<_, anyhow::Error>(()) }).await.unwrap();
        std::fs::remove_dir_all(&dir).ok();
    }

    #[tokio::test]
    async fn jobs_in_a_lane_wait_for_each_other() {
        let (db, dir) = db("lane").await;
        let jobs = Jobs::new(db).await.unwrap();
        let order = Arc::new(Mutex::new(Vec::new()));
        let (go, wait) = tokio::sync::oneshot::channel::<()>();
        let (inside, holding) = tokio::sync::oneshot::channel::<()>();
        let o = order.clone();
        let sync = jobs
            .start(Job::MirrorSync, Trigger::Admin, async move {
                inside.send(()).ok();
                wait.await.ok();
                o.lock().unwrap().push("sync");
                Ok::<_, anyhow::Error>(())
            })
            .unwrap();
        // The sync's work runs only once it holds the lane.
        holding.await.unwrap();
        let o = order.clone();
        let scan = jobs
            .start(Job::Scan, Trigger::Admin, async move {
                o.lock().unwrap().push("scan");
                Ok::<_, anyhow::Error>(())
            })
            .unwrap();
        tokio::time::sleep(Duration::from_millis(50)).await;
        assert!(order.lock().unwrap().is_empty(), "the scan waits for the sync");
        go.send(()).unwrap();
        sync.await.unwrap().unwrap();
        scan.await.unwrap().unwrap();
        assert_eq!(*order.lock().unwrap(), ["sync", "scan"]);
        std::fs::remove_dir_all(&dir).ok();
    }

    #[tokio::test]
    async fn shutdown_cancels_runs_and_refuses_new_ones() {
        let (db, dir) = db("shutdown").await;
        let jobs = Jobs::new(db.clone()).await.unwrap();
        let run = jobs
            .start(Job::Scan, Trigger::Admin, async {
                std::future::pending::<()>().await;
                Ok::<_, anyhow::Error>(())
            })
            .unwrap();
        tokio::task::yield_now().await;
        jobs.shutdown(Duration::from_secs(5)).await;
        assert_eq!(run.await.unwrap().unwrap_err(), JobError::Cancelled);
        assert_eq!(outcomes(&db).await[0].1, "cancelled");
        assert_eq!(
            jobs.start(Job::Scan, Trigger::Admin, async { Ok::<_, anyhow::Error>(()) })
                .unwrap_err(),
            JobError::Cancelled
        );
        std::fs::remove_dir_all(&dir).ok();
    }

    #[tokio::test]
    async fn a_run_left_running_is_interrupted_at_the_next_start() {
        let (db, dir) = db("interrupted").await;
        sqlx::query("INSERT INTO job_runs (job, trigger) VALUES ('scan', 'startup')")
            .execute(&db)
            .await
            .unwrap();
        let jobs = Jobs::new(db.clone()).await.unwrap();
        let last = jobs.last_runs().await.unwrap();
        assert_eq!(last[&Job::Scan].outcome, Outcome::Interrupted);
        assert!(last[&Job::Scan].finished_at.is_some());
        std::fs::remove_dir_all(&dir).ok();
    }
}
