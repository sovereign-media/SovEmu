//! The server's background jobs: which it has, when each runs (intervals set in the environment)
//! and what each does. `sovemu_jobs` runs them, with the same guarantees for every job.
//!
//! - [`Job::Scan`]: rescans the library (at startup, then `SovEmu__Library__ScanIntervalMinutes`).
//! - [`Job::MirrorSync`]: in `mirror` mode, copies the source into the local library, then
//!   rescans it (at startup, then `SovEmu__Library__Mirror__IntervalMinutes`).
//! - [`Job::Metadata`]: looks up game information for games without it (after each scan with
//!   `SovEmu__Metadata__AutoLookup`).
//! - [`Job::Reconcile`]: after every scan (and before its lookup), the game information and
//!   artwork of games no longer in the library deleted, and downloaded files that went missing
//!   queued to download again (`metadata/reconcile.rs`).
//! - [`Job::Maintenance`] (`SovEmu__Jobs__MaintenanceIntervalMinutes`): expired sign-ins and old job
//!   history deleted, the query planner's statistics refreshed (`PRAGMA optimize`) and the
//!   write-ahead log folded back into the database, so none of them grows without end.
//!
//! - [`Job::Backup`] (`SovEmu__Backups__IntervalHours`, off by default): a backup of the database,
//!   the signing keys and the saves (`backup`).
//!
//! Work too frequent to be a job (the resource readings, every few seconds) is a sampler
//! ([`Jobs::sampler`]): stopped on shutdown and kept alive through panics like a job, but with
//! no history.
//!

use std::time::Duration;

use sqlx::SqlitePool;

pub use sovemu_jobs::{Job, JobError, JobInfo, Jobs, Summary, Trigger};

use sovemu_catalog::admin;
use sovemu_config::LibraryMode;

use crate::Ops;

/// Whether this server has the job at all (a mirror sync only in `mirror` mode).
pub fn available(state: &Ops, job: Job) -> bool {
    job != Job::MirrorSync || state.config.library_mode == LibraryMode::Mirror
}

/// How often a job runs on its own, if it does.
fn every(state: &Ops, job: Job) -> Option<Duration> {
    let minutes = match job {
        Job::Scan => state.config.scan_interval_minutes,
        Job::MirrorSync => state.config.mirror_interval_minutes,
        // Follow each scan rather than keeping a clock of their own.
        Job::Metadata | Job::Reconcile | Job::Downloads => 0,
        Job::Maintenance => state.config.maintenance_interval_minutes,
        Job::Backup => state.config.backup_interval_hours.saturating_mul(60),
    };
    (minutes > 0 && available(state, job)).then(|| Duration::from_secs(minutes * 60))
}

/// Every job this server has, and its state now.
pub fn info(state: &Ops) -> Vec<JobInfo> {
    state
        .jobs
        .info(Job::ALL.into_iter().filter(|&j| available(state, j)).map(|j| (j, every(state, j))))
}

/// Startup's runs, then every schedule: a scan of what is already in the library (in `mirror`
/// mode a sync, and the scan that ends it, follow), game information for what it found, and
/// each job's interval from then on.
pub fn spawn(state: &Ops) {
    let jobs = &state.jobs;
    if state.resources.sample_seconds > 0 {
        let s = state.clone();
        let every = Duration::from_secs(u64::from(s.resources.sample_seconds));
        jobs.sampler("resources", every, move || {
            let s = s.clone();
            async move { s.resources.tick(&s.db).await }
        });
    }
    let first = state.clone();
    jobs.spawn(async move {
        let _ =
            first.jobs.run(Job::Scan, Trigger::Startup, admin::scan(first.catalog.clone())).await;
        if first.config.library_mode == LibraryMode::Mirror {
            let _ = first
                .jobs
                .run(
                    Job::MirrorSync,
                    Trigger::Startup,
                    admin::sync_then_scan(first.catalog.clone()),
                )
                .await;
        }
        admin::after_scan(&first.catalog, Trigger::Startup).await;
    });
    if let Some(every) = every(state, Job::Scan) {
        let state = state.clone();
        jobs.schedule(Job::Scan, every, move || {
            let state = state.clone();
            async move {
                let report = admin::scan(state.catalog.clone()).await?;
                admin::after_scan_in_background(&state.catalog);
                Ok::<_, sovemu_catalog::Error>(report)
            }
        });
    }
    if let Some(every) = every(state, Job::MirrorSync) {
        let state = state.clone();
        jobs.schedule(Job::MirrorSync, every, move || {
            let state = state.clone();
            async move {
                let summary = admin::sync_then_scan(state.catalog.clone()).await?;
                admin::after_scan_in_background(&state.catalog);
                Ok::<_, sovemu_catalog::Error>(summary)
            }
        });
    }
    if let Some(every) = every(state, Job::Maintenance) {
        let state = state.clone();
        jobs.schedule(Job::Maintenance, every, move || maintain(state.clone()));
    }
    if let Some(every) = every(state, Job::Backup) {
        let state = state.clone();
        jobs.schedule(Job::Backup, every, move || crate::backup::back_up(state.clone()));
    }
}

/// Starts `job` as an admin asked: in the background, with its usual work.
pub fn start_by_admin(state: &Ops, job: Job) -> Result<(), JobError> {
    if !available(state, job) {
        return Err(JobError::Unavailable);
    }
    let jobs = &state.jobs;
    let s = state.clone();
    match job {
        Job::Scan => jobs
            .start(Job::Scan, Trigger::Admin, async move {
                let report = admin::scan(s.catalog.clone()).await?;
                admin::after_scan_in_background(&s.catalog);
                Ok::<_, sovemu_catalog::Error>(report)
            })
            .map(drop),
        Job::MirrorSync => jobs
            .start(Job::MirrorSync, Trigger::Admin, async move {
                let summary = admin::sync_then_scan(s.catalog.clone()).await?;
                admin::after_scan_in_background(&s.catalog);
                Ok::<_, sovemu_catalog::Error>(summary)
            })
            .map(drop),
        Job::Metadata => jobs
            .start(
                Job::Metadata,
                Trigger::Admin,
                admin::lookup(
                    s.catalog.clone(),
                    sovemu_catalog::metadata::Scope::automatic(&s.config),
                ),
            )
            .map(drop),
        Job::Downloads => jobs
            .start(
                Job::Downloads,
                Trigger::Admin,
                sovemu_catalog::metadata::artwork::run(s.catalog.clone()),
            )
            .map(drop),
        Job::Maintenance => jobs.start(Job::Maintenance, Trigger::Admin, maintain(s)).map(drop),
        Job::Backup => jobs.start(Job::Backup, Trigger::Admin, crate::backup::back_up(s)).map(drop),
        Job::Reconcile => jobs
            .start(Job::Reconcile, Trigger::Admin, async move {
                let report = admin::reconcile(&s.catalog).await?;
                admin::fetch_missing(&s.catalog, Trigger::Admin);
                Ok::<_, sovemu_catalog::Error>(report)
            })
            .map(drop),
    }
}

/// One round of upkeep (see the module's notes).
async fn maintain(state: Ops) -> crate::Result<String> {
    let samples = crate::resources::prune(&state.db, state.config.resource_history_days).await?;
    let now = sovemu_db::now_unix();
    let events =
        crate::client_events::prune(&state.db, state.config.client_event_days, now).await?;
    let activity =
        crate::activity::prune(&state.db, state.config.activity_history_days, now).await?;
    let (expired, pruned) =
        maintain_db(&state.db, &state.jobs, &state.identity, state.config.job_history_days).await?;
    Ok(format!(
        "{expired} expired sign-ins deleted, {pruned} old job runs, {samples} old resource \
         samples, {events} old client errors and {activity} old activity entries pruned"
    ))
}

/// Expired sign-ins, codes and tokens deleted (`sovemu_identity`), job runs older than
/// `history_days` deleted (0: kept), the query planner's statistics refreshed, the write-ahead
/// log folded back. How many records expired, and how many runs were pruned.
pub async fn maintain_db(
    db: &SqlitePool,
    jobs: &Jobs,
    identity: &sovemu_identity::Identity,
    history_days: u32,
) -> crate::Result<(u64, u64)> {
    let expired = identity.maintain().await?;
    let pruned = jobs.prune(history_days).await?;
    sqlx::query("PRAGMA optimize").execute(db).await?;
    // PASSIVE: never waits on a reader or writer; what it cannot fold back now waits for the
    // next round.
    sqlx::query("PRAGMA wal_checkpoint(PASSIVE)").execute(db).await?;
    Ok((expired, pruned))
}

#[cfg(test)]
mod tests {
    use super::*;

    async fn db(name: &str) -> (SqlitePool, std::path::PathBuf) {
        let dir = std::env::temp_dir().join(format!("sovemu-jobs-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        (sovemu_db::open(&dir.join("jobs.db")).await.unwrap(), dir)
    }

    #[tokio::test]
    async fn maintenance_deletes_only_expired_sign_ins_and_old_runs() {
        let (db, dir) = db("maintain").await;
        let config = sovemu_identity::Config {
            public_urls: vec!["http://localhost:8080".into()],
            clients: sovemu_identity::ClientIds {
                web: "web".into(),
                device: "device".into(),
                mobile: "mobile".into(),
            },
            token_secret: "test".into(),
            access_token_minutes: 60,
            session_days: 30,
            secure_cookies: false,
            password_sign_in: true,
            max_failures: 5,
            max_failures_per_ip: 20,
            lockout: std::time::Duration::from_secs(300),
            refresh_retry: std::time::Duration::ZERO,
            observer: std::sync::Arc::new(()),
        };
        let identity = sovemu_identity::Identity::new(db.clone(), config).await.unwrap();
        let jobs = Jobs::new(db.clone()).await.unwrap();
        sqlx::query("INSERT INTO users (username, password_hash) VALUES ('a', 'x')")
            .execute(&db)
            .await
            .unwrap();
        for (token, expires) in [("old", "-1 day"), ("live", "+1 day")] {
            sqlx::query(
                "INSERT INTO auth_sessions (token_hash, user_id, expires_at)
                 VALUES (?, 1, datetime('now', ?))",
            )
            .bind(token)
            .bind(expires)
            .execute(&db)
            .await
            .unwrap();
        }
        for started in ["-40 days", "-1 day"] {
            sqlx::query(
                "INSERT INTO job_runs (job, trigger, outcome, started_at)
                 VALUES ('scan', 'schedule', 'succeeded', datetime('now', ?))",
            )
            .bind(started)
            .execute(&db)
            .await
            .unwrap();
        }
        assert_eq!(maintain_db(&db, &jobs, &identity, 30).await.unwrap(), (1, 1));
        let left: Vec<String> = sqlx::query_scalar("SELECT token_hash FROM auth_sessions")
            .fetch_all(&db)
            .await
            .unwrap();
        assert_eq!(left, ["live"]);
        assert_eq!(maintain_db(&db, &jobs, &identity, 30).await.unwrap(), (0, 0), "nothing left");
        std::fs::remove_dir_all(&dir).ok();
    }
}
