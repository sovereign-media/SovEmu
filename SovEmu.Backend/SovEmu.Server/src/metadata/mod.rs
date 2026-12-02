//! Game information from metadata services, in two steps an admin can ask for separately, one
//! system at a time or all:
//!
//! - **Lookups** ([`run_job`]): the sources are asked about games, for their information, where
//!   their media are, or both ([`Scope`]). Information goes into `game_metadata`; each kind of
//!   media's link (or that the source has none) into `game_media`, and each source's answer
//!   (found, not found, or failed and why) into `game_lookups` ([`media`]).
//! - **Downloads** ([`artwork`]): the media links are fetched, by the source that gave them.
//!
//! The sources are [`Provider`]s, asked in the order `SovEmu__Metadata__Sources` gives
//! (`fbneo,screenscraper` by default). An earlier source's field wins, and a source is asked only
//! while it could add something asked for. The job names no provider: a source can be swapped
//! for another in `sovemu-library` without touching it, and each keeps to its own account's
//! limits (requests at once, pacing, retries, pausing when it fails).
//!
//! What a lookup stores is merged into what the game had ([`merge_row`]): information is replaced
//! only when it was asked for, or the game had none; a source that finds nothing never clears a
//! field; each field remembers which source filled it (`field_sources`), and each source's own id
//! for the game is kept (`provider_ids`), so a later lookup asks for that game rather than
//! matching the file again.

pub(crate) mod artwork;
pub(crate) mod media;
pub(crate) mod reconcile;

use sovemu_library::info::{
    Account, Found, GameInfo, LookupInput, MediaKind, MetaError, Provider, Quota, SourceState,
    Step, md5_file,
};

use std::collections::{BTreeMap, VecDeque};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Instant, SystemTime, UNIX_EPOCH};

use crate::AppState;

/// A configured provider, shared by the lookup and download jobs.
pub(crate) type SharedProvider = Arc<dyn Provider>;

/// The games a status lists as just looked up.
const RECENT: usize = 20;

/// The game being looked up now.
#[derive(Debug, Clone)]
pub struct Current {
    pub game_id: i64,
    pub title: String,
    pub system: String,
    /// The provider being asked, if one is.
    pub provider: Option<&'static str>,
    pub step: Step,
}

/// A system's share of a job.
#[derive(Debug, Clone, Default)]
pub struct SystemProgress {
    pub system: String,
    pub total: u64,
    pub done: u64,
}

/// A source: what it answered in the current (or last) lookup, and how it stands now.
#[derive(Debug, Clone)]
pub struct ProviderProgress {
    pub id: &'static str,
    pub name: &'static str,
    pub asked: u64,
    pub found: u64,
    pub not_found: u64,
    pub errors: u64,
    /// Today's quota, as the service last reported it.
    pub quota: Option<Quota>,
    /// The account it uses, as the service last described it.
    pub account: Option<Account>,
    /// Requests it takes at once, from the account's limits.
    pub threads: usize,
    /// Whether it is asked now (or paused, or stopped, and why).
    pub state: SourceState,
}

impl ProviderProgress {
    fn of(p: &dyn Provider) -> Self {
        Self {
            id: p.id(),
            name: p.name(),
            asked: 0,
            found: 0,
            not_found: 0,
            errors: 0,
            quota: None,
            account: None,
            threads: 1,
            state: SourceState::Ready,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Outcome {
    Found,
    NotFound,
    /// Asked again by the next lookup.
    Failed,
}

/// A game the job has just looked up.
#[derive(Debug, Clone)]
pub struct Recent {
    pub game_id: i64,
    /// Its title after the lookup.
    pub title: String,
    pub system: String,
    pub outcome: Outcome,
    /// The providers that found something.
    pub sources: Vec<&'static str>,
    /// Why it failed, if it did.
    pub detail: Option<String>,
}

/// Progress of the current (or last) lookup.
#[derive(Debug, Clone, Default)]
pub struct JobStatus {
    pub running: bool,
    pub total: u64,
    pub done: u64,
    pub found: u64,
    pub not_found: u64,
    pub failed: u64,
    /// Which sources are configured, in order.
    pub sources: Vec<&'static str>,
    /// Why a source paused or stopped, or is not used.
    pub notes: Vec<String>,
    /// The downloads, which follow a lookup or run on their own.
    pub artwork: artwork::ArtworkStatus,
    /// The games being looked up now (several when a source takes requests in parallel).
    pub working: Vec<Current>,
    /// Unix times.
    pub started_at: Option<f64>,
    pub finished_at: Option<f64>,
    /// Seconds left, from the time per game so far.
    pub eta_seconds: Option<f64>,
    pub systems: Vec<SystemProgress>,
    pub providers: Vec<ProviderProgress>,
    /// The last games looked up, most recent first.
    pub recent: VecDeque<Recent>,
}

/// The configured sources and the jobs' shared state.
pub struct Metadata {
    /// In the order they are asked.
    pub providers: Vec<Arc<dyn Provider>>,
    /// Why a configured source is not in `providers` (no credentials), shown with each job.
    pub setup_notes: Vec<String>,
    pub media_dir: PathBuf,
    pub status: Mutex<JobStatus>,
    pub artwork: Mutex<artwork::ArtworkStatus>,
    /// Downloads at once, at most (each source also keeps to its own account's limit).
    pub artwork_downloads: usize,
    /// Pictures are asked for at most this many pixels wide and high
    /// (`SovEmu__Artwork__MaxPixels`).
    pub artwork_max_px: Option<u32>,
    /// Pictures are kept as lossy WebP at this quality (`SovEmu__Artwork__WebpQuality`).
    pub artwork_quality: f32,
    /// Whether gameplay videos are downloaded (`SovEmu__Metadata__Videos`).
    pub videos: bool,
    /// Downloads were queued while a run was going: it looks at the queue again before it ends.
    pub(crate) downloads_again: std::sync::atomic::AtomicBool,
    /// When the running lookup started, for its ETA.
    started: Mutex<Option<Instant>>,
}

impl std::fmt::Debug for Metadata {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Metadata").finish_non_exhaustive()
    }
}

impl Metadata {
    pub fn new(
        paths: &crate::paths::DataPaths,
        providers: Vec<Arc<dyn Provider>>,
        setup_notes: Vec<String>,
        artwork_downloads: usize,
        artwork_max_px: u32,
        artwork_quality: u8,
        videos: bool,
    ) -> Arc<Self> {
        let sources = providers.iter().map(|p| p.id()).collect();
        Arc::new(Self {
            providers,
            status: Mutex::new(JobStatus {
                sources,
                notes: setup_notes.clone(),
                ..JobStatus::default()
            }),
            setup_notes,
            media_dir: paths.game_artwork(),
            artwork: Mutex::new(artwork::ArtworkStatus::default()),
            artwork_downloads,
            artwork_max_px: (artwork_max_px > 0).then_some(artwork_max_px),
            artwork_quality: f32::from(artwork_quality),
            videos,
            downloads_again: std::sync::atomic::AtomicBool::new(false),
            started: Mutex::new(None),
        })
    }

    /// Checks each source's account (who it signs in as, and its limits), so the admin pages
    /// show them before the first lookup. A source that cannot be used says why.
    pub(crate) async fn check_accounts(&self) {
        let mut notes = Vec::new();
        for p in &self.providers {
            match p.prepare().await {
                Ok(n) => notes.extend(n),
                Err(e) => notes.push(format!("{}: {e}", p.name())),
            }
        }
        for note in &notes {
            tracing::warn!(note = %note, "game information");
        }
        self.update(|s| {
            if !s.running {
                s.notes = self.setup_notes.iter().cloned().chain(notes).collect();
            }
        });
    }

    pub fn status(&self) -> JobStatus {
        let mut status = self.status.lock().unwrap_or_else(|e| e.into_inner()).clone();
        status.artwork = self.artwork_status();
        let started = *self.started.lock().unwrap_or_else(|e| e.into_inner());
        status.eta_seconds = match started {
            Some(t) if status.running && status.done > 0 && status.total >= status.done => {
                let per_game = t.elapsed().as_secs_f64() / status.done as f64;
                Some(per_game * (status.total - status.done) as f64)
            }
            _ => None,
        };
        // Before a first job, every configured source, with nothing asked yet.
        if status.providers.is_empty() {
            status.providers = self.providers.iter().map(|p| ProviderProgress::of(&**p)).collect();
        }
        for p in &mut status.providers {
            if let Some(provider) = self.provider(p.id) {
                p.quota = provider.quota();
                p.account = provider.account();
                p.threads = provider.threads();
                p.state = provider.state();
            }
        }
        status
    }

    pub fn artwork_status(&self) -> artwork::ArtworkStatus {
        self.artwork.lock().unwrap_or_else(|e| e.into_inner()).clone()
    }

    /// The provider with this id, if it is configured.
    pub fn provider(&self, id: &str) -> Option<&Arc<dyn Provider>> {
        self.providers.iter().find(|p| p.id() == id)
    }

    fn update(&self, f: impl FnOnce(&mut JobStatus)) {
        f(&mut self.status.lock().unwrap_or_else(|e| e.into_inner()));
    }
}

fn now_unix() -> f64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_secs_f64()).unwrap_or(0.0)
}

/// Which games a lookup asks about.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Which {
    /// Those missing what is asked for: information never found (by the sources asked so far), a
    /// kind of media no source was asked for, a lookup that failed; and, given a number of days,
    /// those last looked up longer ago.
    Missing { stale_after_days: Option<u32> },
    /// Every game in the scope.
    All,
}

/// Which games a lookup covers, and what it asks for.
#[derive(Debug, Clone)]
pub(crate) struct Scope {
    /// One system's, or every system's.
    pub(crate) system: Option<String>,
    /// Only these games (empty: every game).
    pub(crate) games: Vec<i64>,
    pub(crate) which: Which,
    /// The information (title, description, …).
    pub(crate) information: bool,
    /// Where these kinds of media are.
    pub(crate) media: Vec<MediaKind>,
    /// Only these sources are asked (empty: every configured one).
    pub(crate) providers: Vec<String>,
}

impl Default for Scope {
    fn default() -> Self {
        Self {
            system: None,
            games: Vec::new(),
            which: Which::Missing { stale_after_days: None },
            information: true,
            media: MediaKind::ALL.to_vec(),
            providers: Vec::new(),
        }
    }
}

impl Scope {
    /// The lookup that follows a scan: everything missing, and what is older than
    /// `SovEmu__Metadata__RefreshDays` (when set).
    pub(crate) fn automatic(config: &crate::Config) -> Self {
        Self {
            which: Which::Missing {
                stale_after_days: (config.metadata_refresh_days > 0)
                    .then_some(config.metadata_refresh_days),
            },
            ..Self::default()
        }
    }
}

#[derive(sqlx::FromRow)]
struct Pending {
    id: i64,
    system: String,
    path: String,
    title: String,
    size: i64,
    /// `found`, `not_found`, `refresh`, or null for a game never looked up.
    status: Option<String>,
    /// Last looked up longer ago than the scope's days.
    stale: bool,
    /// The sources that found it, and that did not, comma-separated.
    found_by: Option<String>,
    not_found_by: Option<String>,
    /// Its last lookup at some source failed.
    failed: bool,
    /// The kinds of media a source was asked for, comma-separated.
    kinds: Option<String>,
}

fn list(s: &Option<String>) -> Vec<&str> {
    s.as_deref().unwrap_or("").split(',').filter(|x| !x.is_empty()).collect()
}

/// Whether `game` is missing what `scope` asks for, given the sources `available`.
fn missing(game: &Pending, scope: &Scope, available: &[Arc<dyn Provider>]) -> bool {
    if game.failed || game.stale {
        return true;
    }
    let (found_by, not_found_by) = (list(&game.found_by), list(&game.not_found_by));
    let information = scope.information
        && match game.status.as_deref() {
            // Never looked up, or left unfinished by a source that stopped.
            None | Some("refresh") => true,
            // A source not asked yet could know it.
            Some("not_found") => available
                .iter()
                .any(|p| !found_by.contains(&p.id()) && !not_found_by.contains(&p.id())),
            Some(_) => false,
        };
    let kinds = list(&game.kinds);
    let media = scope.media.iter().any(|k| {
        !kinds.contains(&k.key())
            && available
                .iter()
                .any(|p| p.media_kinds().contains(k) && !not_found_by.contains(&p.id()))
    });
    information || media
}

/// What a game has stored, read before a lookup so the lookup merges into it.
#[derive(Debug, Clone, Default, PartialEq, sqlx::FromRow)]
pub(crate) struct Row {
    pub(crate) status: Option<String>,
    pub(crate) title: Option<String>,
    pub(crate) description: Option<String>,
    pub(crate) release_date: Option<String>,
    pub(crate) developer: Option<String>,
    pub(crate) publisher: Option<String>,
    pub(crate) genre: Option<String>,
    pub(crate) players: Option<String>,
    pub(crate) rating: Option<f64>,
    pub(crate) esrb: Option<String>,
    pub(crate) modes: Option<String>,
    pub(crate) series: Option<String>,
    pub(crate) themes: Option<String>,
    /// JSON: field key → provider id.
    pub(crate) field_sources: String,
    /// JSON: provider id → its id for the game.
    pub(crate) provider_ids: String,
}

impl Row {
    fn sources(&self) -> BTreeMap<String, String> {
        serde_json::from_str(&self.field_sources).unwrap_or_default()
    }

    fn ids(&self) -> BTreeMap<String, String> {
        serde_json::from_str(&self.provider_ids).unwrap_or_default()
    }

    /// Whether it has information (rather than none, or none found).
    fn has_information(&self) -> bool {
        matches!(self.status.as_deref(), Some("found" | "refresh"))
    }
}

/// The information fields, by their key in `field_sources`.
const INFO_FIELDS: [&str; 12] = [
    "title",
    "description",
    "release_date",
    "developer",
    "publisher",
    "genre",
    "players",
    "rating",
    "esrb",
    "modes",
    "series",
    "themes",
];

/// What one lookup found: the fields, the provider that filled each, the providers' ids and
/// which providers found the game.
#[derive(Debug, Default)]
pub(crate) struct Lookup {
    pub(crate) info: GameInfo,
    pub(crate) field_sources: BTreeMap<&'static str, &'static str>,
    pub(crate) ids: BTreeMap<&'static str, String>,
    pub(crate) found_by: Vec<&'static str>,
}

impl Lookup {
    /// Adds what `provider` found: the fields still empty are its.
    fn add(&mut self, provider: &'static str, found: Found) {
        let before = self.info.clone();
        self.info.merge(found.info);
        let i = &self.info;
        let filled = [
            ("title", before.title.is_none() && i.title.is_some()),
            ("description", before.description.is_none() && i.description.is_some()),
            ("release_date", before.release_date.is_none() && i.release_date.is_some()),
            ("developer", before.developer.is_none() && i.developer.is_some()),
            ("publisher", before.publisher.is_none() && i.publisher.is_some()),
            ("genre", before.genre.is_none() && i.genre.is_some()),
            ("players", before.players.is_none() && i.players.is_some()),
            ("rating", before.rating.is_none() && i.rating.is_some()),
            ("esrb", before.esrb.is_none() && i.esrb.is_some()),
            ("modes", before.modes.is_none() && i.modes.is_some()),
            ("series", before.series.is_none() && i.series.is_some()),
            ("themes", before.themes.is_none() && i.themes.is_some()),
        ];
        for (key, new) in filled {
            if new {
                self.field_sources.insert(key, provider);
            }
        }
        for kind in MediaKind::ALL {
            if before.media(kind).is_none() && i.media(kind).is_some() {
                self.field_sources.insert(kind.key(), provider);
            }
        }
        if let Some(id) = found.id {
            self.ids.insert(provider, id);
        }
        self.found_by.push(provider);
    }
}

/// `old` with what `new` found merged in: with `information`, each information field `new` has
/// replaces the old one, so a lookup never clears what a game had. The providers' ids are added
/// to the old ones either way.
pub(crate) fn merge_row(old: &Row, new: &Lookup, information: bool) -> Row {
    let mut sources = old.sources();
    let mut row = old.clone();
    macro_rules! take {
        ($name:ident) => {
            if information && new.info.$name.is_some() {
                row.$name = new.info.$name.clone();
                if let Some(p) = new.field_sources.get(stringify!($name)) {
                    sources.insert(stringify!($name).to_owned(), (*p).to_owned());
                }
            }
        };
    }
    take!(title);
    take!(description);
    take!(release_date);
    take!(developer);
    take!(publisher);
    take!(genre);
    take!(players);
    take!(rating);
    take!(esrb);
    take!(modes);
    take!(series);
    take!(themes);
    // Which source gives each kind of media is kept with the media; here only information.
    sources.retain(|k, _| INFO_FIELDS.contains(&k.as_str()));
    row.field_sources = serde_json::to_string(&sources).unwrap_or_else(|_| "{}".into());
    let mut ids = old.ids();
    ids.extend(new.ids.iter().map(|(k, v)| ((*k).to_owned(), v.clone())));
    row.provider_ids = serde_json::to_string(&ids).unwrap_or_else(|_| "{}".into());
    row
}

/// Looks up the games `scope` covers, asking the configured providers in order, and records
/// what they found; the downloads follow. Returns at once if a lookup is already running.
pub(crate) async fn run_job(state: AppState, scope: Scope) {
    let meta = state.metadata.clone();
    {
        let mut s = meta.status.lock().unwrap_or_else(|e| e.into_inner());
        if s.running {
            return;
        }
        let sources = std::mem::take(&mut s.sources);
        *s = JobStatus {
            running: true,
            sources,
            notes: meta.setup_notes.clone(),
            started_at: Some(now_unix()),
            ..JobStatus::default()
        };
    }
    *meta.started.lock().unwrap_or_else(|e| e.into_inner()) = Some(Instant::now());
    // Clears `running` however the job ends: a panic (which `Jobs` records as a failed run)
    // would otherwise leave every later lookup returning at once.
    let _running = scopeguard(meta.clone(), |m| {
        m.update(|s| {
            s.running = false;
            s.working.clear();
        })
    });
    let providers: Vec<Arc<dyn Provider>> = meta
        .providers
        .iter()
        .filter(|p| scope.providers.is_empty() || scope.providers.iter().any(|id| id == p.id()))
        .cloned()
        .collect();
    let available: Vec<&str> = providers.iter().map(|p| p.id()).collect();
    meta.update(|s| s.providers = providers.iter().map(|p| ProviderProgress::of(&**p)).collect());
    // Each source checks its account first (who it signs in as, and its limits).
    for p in &providers {
        match p.prepare().await {
            Ok(notes) => meta.update(|s| s.notes.extend(notes)),
            Err(e) => {
                tracing::warn!(provider = p.id(), error = %e, "metadata: provider not used");
                meta.update(|s| s.notes.push(format!("{}: {e}", p.name())));
            }
        }
    }

    let stale = match scope.which {
        Which::Missing { stale_after_days: Some(d) } => Some(format!("-{d} days")),
        _ => None,
    };
    let games: Vec<Pending> = sqlx::query_as::<_, Pending>(
        "SELECT g.id, g.system, g.path, g.title, g.size, m.status,
           (?3 IS NOT NULL AND m.fetched_at < datetime('now', ?3)) AS stale,
           (SELECT group_concat(source) FROM game_lookups l
            WHERE l.game_id = g.id AND l.state = 'found') AS found_by,
           (SELECT group_concat(source) FROM game_lookups l
            WHERE l.game_id = g.id AND l.state = 'not_found') AS not_found_by,
           EXISTS (SELECT 1 FROM game_lookups l WHERE l.game_id = g.id AND l.state = 'failed')
             AS failed,
           (SELECT group_concat(kind) FROM game_media gm WHERE gm.game_id = g.id) AS kinds
         FROM games g
         LEFT JOIN game_metadata m ON m.game_id = g.id
         WHERE (?1 IS NULL OR g.system = ?1)
           AND (?2 = '[]' OR g.id IN (SELECT value FROM json_each(?2)))
         ORDER BY g.system, g.title",
    )
    .bind(&scope.system)
    .bind(serde_json::to_string(&scope.games).unwrap_or_else(|_| "[]".into()))
    .bind(&stale)
    .fetch_all(&state.db)
    .await
    .unwrap_or_default()
    .into_iter()
    .filter(|g| scope.which == Which::All || missing(g, &scope, &providers))
    .collect();
    let mut systems: Vec<SystemProgress> = Vec::new();
    for g in &games {
        match systems.last_mut() {
            Some(s) if s.system == g.system => s.total += 1,
            _ => systems.push(SystemProgress { system: g.system.clone(), total: 1, done: 0 }),
        }
    }
    meta.update(|s| {
        s.total = games.len() as u64;
        s.systems = systems;
    });
    tracing::info!(count = games.len(), sources = ?available, "metadata lookup started");

    // As many games at once as the busiest source takes; each source keeps to its own limit.
    let parallel = providers.iter().map(|p| p.threads()).max().unwrap_or(1).max(1);
    let slots = Arc::new(tokio::sync::Semaphore::new(parallel));
    let providers = Arc::new(providers);
    let scope = Arc::new(scope);
    let mut tasks = tokio::task::JoinSet::new();
    for game in games {
        let Ok(slot) = slots.clone().acquire_owned().await else { break };
        let (state, providers, scope) = (state.clone(), providers.clone(), scope.clone());
        tasks.spawn(async move {
            look_up(&state, &providers, &scope, game).await;
            drop(slot);
        });
    }
    while tasks.join_next().await.is_some() {}
    // Game information renames games: which share a title may have changed.
    if let Err(e) = crate::releases::refresh(&state.db).await {
        tracing::warn!(error = %e, "metadata: updating release labels");
    }
    // The downloads first, so the lookup never reads as done with nothing running.
    crate::admin::download_missing(&state);
    meta.update(|s| {
        s.running = false;
        s.working.clear();
        s.finished_at = Some(now_unix());
        // A source that paused or stopped says so.
        for p in providers.iter() {
            match p.state() {
                SourceState::Ready => {}
                state => {
                    let note = format!("{}: {}", p.name(), MetaError::Unavailable(state));
                    if !s.notes.contains(&note) {
                        s.notes.push(note);
                    }
                }
            }
        }
    });
    let s = meta.status();
    tracing::info!(
        found = s.found,
        not_found = s.not_found,
        failed = s.failed,
        "metadata lookup done"
    );
}

/// Looks one game up: asks the providers in order while one could add what is asked for,
/// stores what they found merged into what it had, and counts the result.
async fn look_up(state: &AppState, providers: &[Arc<dyn Provider>], scope: &Scope, game: Pending) {
    let meta = &state.metadata;
    let old: Row = sqlx::query_as(
        "SELECT status, title, description, release_date, developer, publisher, genre, players,
           rating, esrb, modes, series, themes, field_sources, provider_ids
         FROM game_metadata WHERE game_id = ?",
    )
    .bind(game.id)
    .fetch_optional(&state.db)
    .await
    .ok()
    .flatten()
    .unwrap_or_else(|| Row {
        field_sources: "{}".into(),
        provider_ids: "{}".into(),
        ..Row::default()
    });
    // A game without information takes the information its lookup brings, asked for or not.
    let information = scope.information || !old.has_information();
    meta.update(|s| {
        s.working.push(Current {
            game_id: game.id,
            title: game.title.clone(),
            system: game.system.clone(),
            provider: None,
            step: Step::Hashing,
        })
    });
    let known_ids = old.ids();
    let path = state.config.roms_dir.join(&game.path);
    // Hashed only for a provider that matches by hash, is asked now and does not know the game.
    let hash = providers.iter().any(|p| {
        p.wants_md5() && p.state() == SourceState::Ready && !known_ids.contains_key(p.id())
    });
    let input = LookupInput {
        system: game.system.clone(),
        title: game.title.clone(),
        file_name: Path::new(&game.path)
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_default(),
        size: game.size as u64,
        md5: if hash {
            tokio::task::spawn_blocking(move || md5_file(&path)).await.ok().flatten()
        } else {
            None
        },
        known_ids,
    };

    let mut found = Lookup::default();
    let mut failed = None;
    // A provider not asked because it is paused or stopped: the game is not done with.
    let mut skipped = None;
    for provider in providers {
        let id = provider.id();
        // Asked only while it could add something asked for.
        let wants_information = information && !found.info.complete();
        let wants_media = scope
            .media
            .iter()
            .any(|k| found.info.media(*k).is_none() && provider.media_kinds().contains(k));
        if !wants_information && !wants_media {
            continue;
        }
        meta.update(|s| {
            if let Some(c) = s.working.iter_mut().find(|c| c.game_id == game.id) {
                c.provider = Some(id);
                c.step = Step::Asking;
            }
        });
        let progress_meta = meta.clone();
        let game_id = game.id;
        let progress = move |step: Step| {
            progress_meta.update(|s| {
                if let Some(c) = s.working.iter_mut().find(|c| c.game_id == game_id) {
                    c.step = step;
                }
            })
        };
        let answer = provider.lookup(&input, &progress).await;
        let count = |f: fn(&mut ProviderProgress)| {
            meta.update(|s| {
                if let Some(p) = s.providers.iter_mut().find(|p| p.id == id) {
                    p.asked += 1;
                    f(p);
                }
            })
        };
        let recorded = match answer {
            Ok(Some(answer)) => {
                count(|p| p.found += 1);
                found.add(id, answer);
                Some(media::Answer::Found)
            }
            Ok(None) => {
                count(|p| p.not_found += 1);
                Some(media::Answer::NotFound)
            }
            Err(MetaError::Unavailable(_)) => {
                skipped = Some(id);
                None
            }
            Err(e) => {
                count(|p| p.errors += 1);
                tracing::debug!(game = %game.title, provider = id, error = %e, "metadata: lookup failed");
                failed = Some(e.to_string());
                Some(media::Answer::Failed(e.to_string()))
            }
        };
        if let Some(answer) = recorded
            && let Err(e) = media::record_lookup(&state.db, game.id, id, &answer).await
        {
            tracing::warn!(game = %game.title, error = %e, "metadata: cannot record a lookup");
        }
    }

    let any = !found.found_by.is_empty();
    if failed.is_none()
        && !any
        && let Some(id) = skipped
    {
        failed = Some(format!("not asked: {id} is paused"));
    }
    let outcome = if any {
        Outcome::Found
    } else if failed.is_some() {
        Outcome::Failed
    } else {
        Outcome::NotFound
    };
    if let Err(e) =
        store(state, &game, &old, &found, scope, information, skipped.is_some(), &outcome).await
    {
        tracing::warn!(game = %game.title, error = %e, "metadata: cannot store");
    }
    let title = found.info.title.clone().or(old.title.clone()).unwrap_or(game.title.clone());
    let sources: Vec<&'static str> =
        providers.iter().map(|p| p.id()).filter(|id| found.found_by.contains(id)).collect();
    meta.update(|s| {
        s.working.retain(|c| c.game_id != game.id);
        s.done += 1;
        match outcome {
            Outcome::Found => s.found += 1,
            Outcome::NotFound => s.not_found += 1,
            Outcome::Failed => s.failed += 1,
        }
        if let Some(sys) = s.systems.iter_mut().find(|x| x.system == game.system) {
            sys.done += 1;
        }
        s.recent.push_front(Recent {
            game_id: game.id,
            title,
            system: game.system.clone(),
            outcome,
            sources,
            detail: if outcome == Outcome::Failed { failed } else { None },
        });
        s.recent.truncate(RECENT);
    });
}

/// Stores a lookup: the information (when `information`) into `game_metadata`, and where each
/// kind of media asked for is (or that it has none) into `game_media`. A lookup that failed and
/// found nothing stores nothing but its failure ([`media::record_lookup`]).
#[allow(clippy::too_many_arguments)]
async fn store(
    state: &AppState,
    game: &Pending,
    old: &Row,
    found: &Lookup,
    scope: &Scope,
    information: bool,
    unfinished: bool,
    outcome: &Outcome,
) -> Result<(), sqlx::Error> {
    if *outcome == Outcome::Failed {
        return Ok(());
    }
    let row = merge_row(old, found, information);
    let sources_map = row.sources();
    let sources: Vec<&str> = state
        .metadata
        .providers
        .iter()
        .map(|p| p.id())
        .filter(|id| sources_map.values().any(|s| s == id))
        .collect();
    // A paused source still owes it a lookup (one that found nothing at all failed, above).
    let status = if unfinished {
        "refresh"
    } else if !found.found_by.is_empty() || old.has_information() {
        "found"
    } else {
        "not_found"
    };
    // Information is written when asked for (or the game had none); otherwise only a row for the
    // media to be recorded against, if there is none.
    if information {
        sqlx::query(
            "INSERT INTO game_metadata (game_id, status, sources, title, description, release_date,
               developer, publisher, genre, players, rating, field_sources, provider_ids, esrb,
               modes, series, themes, fetched_at)
             VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, datetime('now'))
             ON CONFLICT(game_id) DO UPDATE SET status = excluded.status,
               sources = excluded.sources, title = excluded.title,
               description = excluded.description, release_date = excluded.release_date,
               developer = excluded.developer, publisher = excluded.publisher,
               genre = excluded.genre, players = excluded.players, rating = excluded.rating,
               esrb = excluded.esrb, modes = excluded.modes, series = excluded.series,
               themes = excluded.themes, field_sources = excluded.field_sources,
               provider_ids = excluded.provider_ids, fetched_at = excluded.fetched_at",
        )
        .bind(game.id)
        .bind(status)
        .bind(sources.join(","))
        .bind(&row.title)
        .bind(&row.description)
        .bind(&row.release_date)
        .bind(&row.developer)
        .bind(&row.publisher)
        .bind(&row.genre)
        .bind(&row.players)
        .bind(row.rating)
        .bind(&row.field_sources)
        .bind(&row.provider_ids)
        .bind(&row.esrb)
        .bind(&row.modes)
        .bind(&row.series)
        .bind(&row.themes)
        .execute(&state.db)
        .await?;
    } else {
        sqlx::query(
            "INSERT INTO game_metadata (game_id, status, provider_ids) VALUES (?, ?, ?)
             ON CONFLICT(game_id) DO UPDATE SET provider_ids = excluded.provider_ids",
        )
        .bind(game.id)
        .bind(status)
        .bind(&row.provider_ids)
        .execute(&state.db)
        .await?;
    }
    for kind in &scope.media {
        let link = found.info.media(*kind).and_then(|m| {
            let source = found.field_sources.get(kind.key())?;
            Some(media::Found::Link(m.clone(), source))
        });
        // A source that has this kind found the game without one: it has none.
        let none = || {
            state
                .metadata
                .providers
                .iter()
                .find(|p| found.found_by.contains(&p.id()) && p.media_kinds().contains(kind))
                .map(|p| media::Found::None(p.id()))
        };
        if let Some(f) = link.or_else(none) {
            media::record(&state.db, game.id, *kind, &f).await?;
        }
    }
    Ok(())
}

/// Whether `name` is one of SovEmu's downloads in a game's folder: `video.mp4`, or a picture,
/// `<box|shot|marquee>.<webp|png|jpg>`. Nothing else in the folder is ever touched.
pub(crate) fn is_game_file(name: &str) -> bool {
    if name == "video.mp4" {
        return true;
    }
    let Some((kind, ext)) = name.rsplit_once('.') else { return false };
    [MediaKind::BoxArt, MediaKind::Screenshot, MediaKind::Marquee]
        .iter()
        .any(|k| file_stem(*k) == kind)
        && ["png", "jpg", "webp"].contains(&ext)
}

/// A kind of media's file name in the game's folder, without its extension: `box`, `shot`,
/// `marquee`, `video`.
pub(crate) fn file_stem(kind: MediaKind) -> &'static str {
    match kind {
        MediaKind::BoxArt => "box",
        MediaKind::Screenshot => "shot",
        MediaKind::Marquee => "marquee",
        MediaKind::Video => "video",
    }
}

/// Runs `f(value)` when dropped: on return, `?`, or a panic unwinding.
pub(crate) fn scopeguard<T, F: FnOnce(&T)>(value: T, f: F) -> impl Drop {
    struct Guard<T, F: FnOnce(&T)>(T, Option<F>);
    impl<T, F: FnOnce(&T)> Drop for Guard<T, F> {
        fn drop(&mut self) {
            if let Some(f) = self.1.take() {
                f(&self.0);
            }
        }
    }
    Guard(value, Some(f))
}

#[cfg(test)]
mod tests {
    use super::*;
    use sovemu_library::info::{BoxFuture, MediaRef, Progress};

    #[test]
    fn a_scope_guard_runs_on_panic_too() {
        use std::sync::atomic::{AtomicBool, Ordering};
        static RAN: AtomicBool = AtomicBool::new(false);
        let unwound = std::panic::catch_unwind(|| {
            let _g = scopeguard((), |_| RAN.store(true, Ordering::SeqCst));
            panic!("a job that panics");
        });
        assert!(unwound.is_err());
        assert!(RAN.load(Ordering::SeqCst));
    }

    fn found(title: &str, description: Option<&str>, id: Option<&str>) -> Found {
        Found {
            info: GameInfo {
                title: Some(title.into()),
                description: description.map(Into::into),
                video: Some(MediaRef::new("v")),
                ..GameInfo::default()
            },
            id: id.map(Into::into),
        }
    }

    fn empty_row() -> Row {
        Row { field_sources: "{}".into(), provider_ids: "{}".into(), ..Row::default() }
    }

    #[test]
    fn a_lookup_remembers_which_source_filled_each_field() {
        let mut l = Lookup::default();
        l.add("fbneo", found("Metal Slug", None, None));
        l.add("screenscraper", found("METAL SLUG", Some("Run and gun."), Some("42")));
        assert_eq!(l.info.title.as_deref(), Some("Metal Slug"), "the earlier source wins");
        assert_eq!(l.field_sources["title"], "fbneo");
        assert_eq!(l.field_sources["description"], "screenscraper");
        assert_eq!(l.field_sources["video"], "fbneo");
        assert_eq!(l.ids["screenscraper"], "42");
        assert_eq!(l.found_by, ["fbneo", "screenscraper"]);
    }

    #[test]
    fn merging_never_clears_and_keeps_information_not_asked_for() {
        let mut first = Lookup::default();
        first.add("screenscraper", found("Castlevania", Some("Old text."), Some("1234")));
        let row = merge_row(&empty_row(), &first, true);
        assert_eq!(row.title.as_deref(), Some("Castlevania"));
        assert!(row.provider_ids.contains("1234"));
        assert!(!row.field_sources.contains("video"), "media sources are kept with the media");

        // Media only: the information is kept as it was, the ids are added.
        let mut second = Lookup::default();
        second.add("screenscraper", found("CASTLEVANIA", Some("New text."), Some("99")));
        let media_only = merge_row(&row, &second, false);
        assert_eq!(media_only.description.as_deref(), Some("Old text."));
        assert!(media_only.provider_ids.contains("99"));
        let row = merge_row(&row, &second, true);
        assert_eq!(row.description.as_deref(), Some("New text."));

        // A source that finds nothing changes nothing.
        let row2 = merge_row(&row, &Lookup::default(), true);
        assert_eq!(row2, row);
    }

    #[test]
    fn game_files_are_told_by_name() {
        for name in ["box.webp", "box.png", "shot.webp", "marquee.webp", "video.mp4"] {
            assert!(is_game_file(name), "{name}");
        }
        for name in ["box.webp.part", "video.mp4.part", "other.webp", "notes.txt", "box"] {
            assert!(!is_game_file(name), "{name}");
        }
    }

    /// A source in name only, with media or not.
    #[derive(Debug)]
    struct Fake(&'static str, bool);

    impl Provider for Fake {
        fn id(&self) -> &'static str {
            self.0
        }
        fn name(&self) -> &'static str {
            self.0
        }
        fn media_kinds(&self) -> &'static [MediaKind] {
            if self.1 { &MediaKind::ALL } else { &[] }
        }
        fn lookup<'a>(
            &'a self,
            _: &'a LookupInput,
            _: Progress<'a>,
        ) -> BoxFuture<'a, Result<Option<Found>, MetaError>> {
            Box::pin(async { Ok(None) })
        }
    }

    fn pending(status: Option<&str>, found_by: &str, not_found_by: &str, kinds: &str) -> Pending {
        let some = |s: &str| (!s.is_empty()).then(|| s.to_owned());
        Pending {
            id: 1,
            system: "nes".into(),
            path: "nes/x.nes".into(),
            title: "X".into(),
            size: 1,
            status: status.map(Into::into),
            stale: false,
            found_by: some(found_by),
            not_found_by: some(not_found_by),
            failed: false,
            kinds: some(kinds),
        }
    }

    #[test]
    fn asks_only_what_is_missing_and_could_be_found() {
        let fbneo: Arc<dyn Provider> = Arc::new(Fake("fbneo", false));
        let ss: Arc<dyn Provider> = Arc::new(Fake("screenscraper", true));
        let both = [fbneo.clone(), ss.clone()];
        let info = Scope { media: vec![], ..Scope::default() };
        let video = Scope { information: false, media: vec![MediaKind::Video], ..Scope::default() };
        let all_kinds = "box_art,screenshot,marquee,video";

        assert!(missing(&pending(None, "", "", ""), &info, &both), "never looked up");
        assert!(!missing(
            &pending(Some("found"), "screenscraper", "", all_kinds),
            &Scope::default(),
            &both
        ));
        assert!(missing(&pending(Some("refresh"), "screenscraper", "", ""), &info, &both));
        assert!(!missing(
            &pending(Some("not_found"), "", "fbneo", ""),
            &info,
            std::slice::from_ref(&fbneo)
        ));
        assert!(
            missing(&pending(Some("not_found"), "", "fbneo", ""), &info, &both),
            "a new source"
        );
        assert!(!missing(&pending(Some("not_found"), "", "fbneo,screenscraper", ""), &info, &both));
        // Media: a kind no source was asked for, unless the source that has it did not know the game.
        assert!(missing(&pending(Some("found"), "screenscraper", "", "box_art"), &video, &both));
        assert!(!missing(&pending(Some("found"), "screenscraper", "", "video"), &video, &both));
        assert!(!missing(&pending(Some("not_found"), "", "screenscraper", ""), &video, &both));
        assert!(
            !missing(
                &pending(Some("found"), "fbneo", "", ""),
                &video,
                std::slice::from_ref(&fbneo)
            ),
            "no source has it"
        );
        let mut failed = pending(Some("found"), "screenscraper", "", all_kinds);
        failed.failed = true;
        assert!(missing(&failed, &info, &both), "a failed lookup is asked again");
    }
}
