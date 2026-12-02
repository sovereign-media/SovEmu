//! The library's jobs and their administration: scans, mirror syncs, lookups and their status.

use serde::Serialize;

use crate::Catalog;
use crate::Error;
use crate::library::{self, ScanReport};
use crate::metadata::{self, JobStatus};
use sovemu_config::LibraryMode;
use sovemu_jobs::{Job, JobError, Summary, Trigger};
use sovemu_library::decorations;
use sovemu_library::mirror::{self, SyncStatus};

/// Rescans the library ([`Job::Scan`](sovemu_jobs::Job::Scan)'s work, and the end of a mirror
/// sync's).
pub async fn scan(state: Catalog) -> crate::Result<ScanReport> {
    // Decoration sets may have been added beside the library: list them again too.
    state.reload_decorations();
    // And backgrounds and system photos.
    state.settings.reload_appearance();
    let started = std::time::Instant::now();
    let r = library::scan(&state.db, &state.config.roms_dir).await?;
    state.game_counts.refresh(&state.db).await?;
    // Games came or went: the declared collections hold what the library now has.
    let declared = crate::collections::declare(&state.db, &state.config.collections).await?;
    if !declared.missing.is_empty() {
        tracing::warn!(
            games = %declared.missing.join(", "),
            "declared collections name games the library does not have"
        );
    }
    tracing::info!(
        library = %state.config.roms_dir.display(),
        games = r.found,
        added = r.added,
        removed = r.removed,
        elapsed_s = started.elapsed().as_secs_f64(),
        "library scanned"
    );
    Ok(r)
}

impl Summary for ScanReport {
    fn summary(&self) -> Option<String> {
        Some(format!("{} games: {} added, {} removed", self.found, self.added, self.removed))
    }
}

/// After a scan: look up game information for games that have none yet, if configured to, and
/// wait for it.
pub async fn after_scan(state: &Catalog, trigger: Trigger) {
    let s = state.clone();
    let _ = state.jobs.run(Job::Reconcile, trigger, async move { reconcile(&s).await }).await;
    if state.config.metadata_auto {
        let _ = state
            .jobs
            .run(
                Job::Metadata,
                trigger,
                lookup(state.clone(), metadata::Scope::automatic(&state.config)),
            )
            .await;
    } else {
        download_missing(state);
    }
}

/// [`after_scan`] without waiting: a scheduled scan's run ends when the scan does.
pub fn after_scan_in_background(state: &Catalog) {
    let s = state.clone();
    let _ = state.jobs.start(Job::Reconcile, Trigger::Schedule, async move {
        let report = reconcile(&s).await?;
        fetch_missing(&s, Trigger::Schedule);
        Ok::<_, Error>(report)
    });
}

/// Reconciles game information and artwork with the library ([`Job::Reconcile`]'s work).
pub async fn reconcile(state: &Catalog) -> crate::Result<String> {
    Ok(metadata::reconcile::reconcile(state).await?.to_string())
}

/// What follows a reconcile, without waiting: the lookup of games without information, which
/// ends by downloading the artwork that is missing (with `SovEmu__Metadata__AutoLookup`, or when an admin
/// asked); else only the downloads.
pub fn fetch_missing(state: &Catalog, trigger: Trigger) {
    if state.config.metadata_auto || trigger == Trigger::Admin {
        let _ = state.jobs.start(
            Job::Metadata,
            trigger,
            lookup(state.clone(), metadata::Scope::automatic(&state.config)),
        );
    } else {
        download_missing(state);
    }
}

/// Starts the downloads ([`Job::Downloads`]) unless they are running; a running one takes what
/// was queued since in its next round.
pub fn download_missing(state: &Catalog) {
    start_downloads(state, Trigger::Schedule);
}

fn start_downloads(state: &Catalog, trigger: Trigger) {
    let running =
        |on: bool| state.metadata.artwork.lock().unwrap_or_else(|e| e.into_inner()).running = on;
    // Running from before it starts, so a lookup that ends by starting them never reads as all
    // idle (the run itself clears it when it ends).
    running(true);
    match state.jobs.start(Job::Downloads, trigger, metadata::artwork::run(state.clone())) {
        Ok(_) => {}
        // The running one looks at the queue again before it ends.
        Err(JobError::Running) => {
            state.metadata.downloads_again.store(true, std::sync::atomic::Ordering::SeqCst)
        }
        Err(_) => running(false),
    }
}

/// Queues downloads (one system's or all, of `kinds` or every kind, or only `games`') and starts
/// them: those waiting, those that failed or gave up, or every one again. Returns how many are
/// queued in that scope.
pub async fn queue_downloads(
    state: &Catalog,
    system: Option<&str>,
    kinds: &[sovemu_library::info::MediaKind],
    games: &[i64],
    which: metadata::media::Downloads,
) -> crate::Result<u64> {
    let queued = metadata::media::queue(&state.db, system, kinds, games, which).await?;
    if queued > 0 {
        start_downloads(state, Trigger::Admin);
    }
    Ok(queued)
}

/// Looks up game information ([`Job::Metadata`]'s work) for the games `scope` covers.
pub async fn lookup(state: Catalog, scope: metadata::Scope) -> crate::Result<String> {
    metadata::run_job(state.clone(), scope).await;
    let s = state.metadata.status();
    let mut summary =
        format!("{} found, {} not found, {} to retry", s.found, s.not_found, s.failed);
    for note in &s.notes {
        summary.push_str("; ");
        summary.push_str(note);
    }
    Ok(summary)
}

/// Mirrors the source into the local library, then rescans it ([`Job::MirrorSync`]'s work).
/// Fails if the source cannot be reached; files that failed to copy are counted.
pub async fn sync_then_scan(state: Catalog) -> crate::Result<String> {
    let Some(source) = state.config.source_dir.clone() else {
        return Err(Error::bad_request("the library is not in mirror mode"));
    };
    let (dest, only, status) =
        (state.config.roms_dir.clone(), state.config.mirror_systems.clone(), state.mirror.clone());
    let threads = state.config.copy_threads;
    // A file is copied to `<name>.part` and renamed into place, so a sync cut short (the
    // server stopping) leaves no half-copied game behind.
    tokio::task::spawn_blocking(move || mirror::sync(&source, &dest, &only, threads, &status))
        .await?;
    let s = state.mirror.lock().unwrap_or_else(|e| e.into_inner()).clone();
    if let Some(error) = s.error {
        return Err(Error::failed(error));
    }
    let report = scan(state).await?;
    Ok(format!(
        "{} files copied, {} removed, {} failed; {}",
        s.files_done,
        s.removed,
        s.failed,
        report.summary().unwrap_or_default()
    ))
}

#[derive(Debug, Serialize)]
pub struct LibraryStatus {
    pub mode: LibraryMode,
    pub games: i64,
    /// `cache` mode: bytes on local disk.
    pub cache_bytes: Option<u64>,
    /// `mirror` mode: the current or last sync.
    pub mirror: Option<SyncStatus>,
}

pub async fn library_status(state: &Catalog) -> crate::Result<LibraryStatus> {
    let games: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM games").fetch_one(&state.db).await?;
    let cache_bytes = if state.config.library_mode == LibraryMode::Cache {
        // A walk of the cache: off the async threads.
        let dir = state.config.paths().cache_games();
        tokio::task::spawn_blocking(move || {
            let mut total = 0u64;
            let mut stack = vec![dir];
            while let Some(d) = stack.pop() {
                for e in std::fs::read_dir(&d).into_iter().flatten().flatten() {
                    match e.metadata() {
                        Ok(m) if m.is_dir() => stack.push(e.path()),
                        Ok(m) => total += m.len(),
                        Err(_) => {}
                    }
                }
            }
            total
        })
        .await
        .ok()
    } else {
        None
    };
    let mirror = (state.config.library_mode == LibraryMode::Mirror)
        .then(|| state.mirror.lock().unwrap_or_else(|e| e.into_inner()).clone());
    Ok(LibraryStatus { mode: state.config.library_mode, games, cache_bytes, mirror })
}

/// Starts a mirror sync (then a rescan) in the background.
pub fn library_sync(state: &Catalog) -> crate::Result<()> {
    if state.config.library_mode != LibraryMode::Mirror {
        return Err(Error::bad_request("the library is not in mirror mode"));
    }
    let s = state.clone();
    state
        .jobs
        .start(Job::MirrorSync, Trigger::Admin, async move {
            let summary = sync_then_scan(s.clone()).await?;
            after_scan_in_background(&s);
            Ok::<_, Error>(summary)
        })
        .map(drop)
        .map_err(Error::from)
}

pub fn metadata_status(state: &Catalog) -> JobStatus {
    state.metadata.status()
}

/// Starts looking up game information in the background (`system`: one system only; `force`:
/// look up games that already have it too).
pub fn metadata_fetch(state: &Catalog, scope: metadata::Scope) -> crate::Result<JobStatus> {
    if let Some(unknown) = scope.providers.iter().find(|id| state.metadata.provider(id).is_none()) {
        let known: Vec<&str> = state.metadata.providers.iter().map(|p| p.id()).collect();
        return Err(Error::bad_request(format!(
            "{unknown} is not a configured source (configured: {})",
            known.join(", ")
        )));
    }
    state.jobs.start(Job::Metadata, Trigger::Admin, lookup(state.clone(), scope)).map_err(|e| {
        match e {
            JobError::Running => Error::conflict("a metadata job is already running"),
            e => e.into(),
        }
    })?;
    Ok(state.metadata.status())
}

/// The decoration sets found, and the set each system's games are framed with.
#[derive(Debug)]
pub struct DecorationsReport {
    /// Each set, by name, and what it holds.
    pub sets: Vec<(String, decorations::SetSummary)>,
    /// `SovEmu__Decorations__Set`: the set for systems without one of their own.
    pub default: String,
    /// The folders sets are read from, first wins.
    pub folders: Vec<String>,
    pub systems: Vec<SystemDecoration>,
}

#[derive(Debug)]
pub struct SystemDecoration {
    pub system: crate::games::SystemSummary,
    pub set: String,
    /// Chosen for this system (`SovEmu__Systems__<id>__Decoration`), not the default.
    pub per_system: bool,
    /// What its games are framed with when they have no image of their own: the system's
    /// image, else the set's default. None for `none`, or a set that isn't there.
    pub preview: Option<decorations::Decoration>,
}

/// Every system with its decoration set and a preview, and every set found.
pub async fn decorations_report(state: &Catalog) -> crate::Result<DecorationsReport> {
    let found = state.decorations();
    let systems = crate::games::systems_with_games(state).await?;
    let config = &state.config;
    Ok(DecorationsReport {
        sets: found
            .sets()
            .into_iter()
            .filter_map(|s| Some((s.clone(), found.summary(&s)?)))
            .collect(),
        default: config.decoration.clone(),
        folders: config.decoration_dirs().iter().map(|d| d.display().to_string()).collect(),
        systems: systems
            .into_iter()
            .map(|system| {
                let id = system.system.id;
                let set = config.decoration_for(id).to_owned();
                let per_system = config.systems.get(id).is_some_and(|s| s.decoration.is_some());
                let preview =
                    (set != decorations::NONE).then(|| found.for_game(&set, id, "")).flatten();
                SystemDecoration { system, set, per_system, preview }
            })
            .collect(),
    })
}
