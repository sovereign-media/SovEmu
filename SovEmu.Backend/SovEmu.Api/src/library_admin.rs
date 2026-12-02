//! The admin's library: scans, the mirror, game information, soft patches, decorations and the game cache.

use super::*;
use sovemu_ops::activity::{Entry, Kind};

/// A soft patch in the library, as the admin sees it.
#[derive(SimpleObject)]
pub(super) struct AdminPatch {
    pub(super) id: i64,
    /// From its file: "BPS patch" beside the game, else the file's name.
    pub(super) name: String,
    /// The file, relative to the ROM folder.
    pub(super) file: String,
    /// `IPS`, `UPS` or `BPS`.
    pub(super) format: String,
    /// Named like its game, so applied unless a player chose otherwise.
    pub(super) is_default: bool,
    pub(super) game_id: i64,
    pub(super) game_title: String,
    /// The game's system, by id.
    pub(super) system: String,
    /// Players who chose this patch.
    pub(super) chosen_by: i32,
    /// Players who chose the original for its game, over the default.
    pub(super) original_by: i32,
}

/// The decoration sets found, and the set each system's games are framed with.
pub(super) struct DecorationsReportNode(pub(super) sovemu_catalog::admin::DecorationsReport);

#[Object(name = "DecorationsReport")]
impl DecorationsReportNode {
    /// Every set found in the decoration folders, by name (`sovemu` is the built-in one).
    async fn sets(&self) -> Vec<DecorationSet> {
        self.0
            .sets
            .iter()
            .map(|(name, s)| DecorationSet {
                name: name.clone(),
                builtin: name == sovemu_library::decorations::BUILTIN,
                has_default: s.has_default,
                systems: s.systems.clone(),
                games: s.games as i32,
            })
            .collect()
    }
    /// The set for systems without one of their own (`SovEmu__Decorations__Set`; `none`: no frame).
    async fn default(&self) -> &str {
        &self.0.default
    }
    /// The folders sets are read from, the first winning for the same file: those in
    /// `SovEmu__Decorations__Directories`, `<data>/decorations`, then the built-in one.
    async fn folders(&self) -> &[String] {
        &self.0.folders
    }
    async fn systems(&self) -> Vec<SystemDecorationNode<'_>> {
        self.0.systems.iter().map(SystemDecorationNode).collect()
    }
}

/// A decoration set, and what it holds.
#[derive(SimpleObject)]
pub(super) struct DecorationSet {
    pub(super) name: String,
    /// SovEmu's own set, drawn at build time.
    pub(super) builtin: bool,
    /// It has an image for every game nothing closer covers (`default.png`).
    pub(super) has_default: bool,
    /// The systems with an image of their own, by id.
    pub(super) systems: Vec<String>,
    /// Images for single games.
    pub(super) games: i32,
}

/// A system and the decoration set its games are framed with.
pub(super) struct SystemDecorationNode<'a>(pub(super) &'a sovemu_catalog::admin::SystemDecoration);

#[Object(name = "SystemDecoration")]
impl SystemDecorationNode<'_> {
    async fn system(&self) -> SystemNode {
        SystemNode(self.0.system.clone())
    }
    /// The set (`none`: no frame).
    async fn set(&self) -> &str {
        &self.0.set
    }
    /// Chosen for this system (`SovEmu__Systems__<id>__Decoration`) rather than the default.
    async fn per_system(&self) -> bool {
        self.0.per_system
    }
    /// What its games are framed with when they have no image of their own. None for `none`,
    /// or a set that isn't there.
    async fn preview(&self) -> Option<DecorationNode> {
        self.0.preview.clone().map(DecorationNode)
    }
}

#[derive(SimpleObject)]
pub(super) struct ScanReport {
    pub(super) found: i64,
    pub(super) added: i64,
    pub(super) removed: i64,
}

/// How the library is read.
#[derive(Enum, Clone, Copy, PartialEq, Eq)]
pub(super) enum LibraryMode {
    /// Straight from the library (local disk or a share on the LAN).
    Direct,
    /// From the library, keeping local copies of what is used.
    Cache,
    /// From a full local copy kept in sync.
    Mirror,
}

/// A mirror sync's progress.
#[derive(SimpleObject)]
pub(super) struct MirrorSync {
    pub(super) running: bool,
    pub(super) files_total: i64,
    pub(super) files_done: i64,
    /// Bytes.
    pub(super) bytes_total: f64,
    /// Bytes.
    pub(super) bytes_done: f64,
    pub(super) removed: i64,
    pub(super) failed: i64,
    /// Unix seconds when the last sync finished.
    pub(super) finished_at: Option<f64>,
    pub(super) error: Option<String>,
}

#[derive(SimpleObject)]
pub(super) struct LibraryStatus {
    pub(super) mode: LibraryMode,
    pub(super) games: i64,
    /// `CACHE` mode: bytes on local disk.
    pub(super) cache_bytes: Option<f64>,
    /// `MIRROR` mode: the current or last sync.
    pub(super) mirror: Option<MirrorSync>,
}

/// A game-information lookup's progress.
#[derive(SimpleObject)]
pub(super) struct MetadataStatus {
    pub(super) running: bool,
    pub(super) total: i64,
    pub(super) done: i64,
    pub(super) found: i64,
    pub(super) not_found: i64,
    pub(super) failed: i64,
    /// The configured sources, in the order they are asked.
    pub(super) sources: Vec<String>,
    /// Why a source stopped early (bad credentials, quota) or is not used, if one did.
    pub(super) notes: Vec<String>,
    /// The artwork and video downloads that follow a lookup, in the background.
    pub(super) artwork: ArtworkStatus,
    /// The games being looked up now: several at once when a source's account allows it.
    pub(super) working: Vec<MetadataCurrent>,
    /// When the current (or last) lookup started and finished, Unix seconds.
    pub(super) started_at: Option<f64>,
    pub(super) finished_at: Option<f64>,
    /// Seconds left, from the time per game so far.
    pub(super) eta_seconds: Option<f64>,
    /// Each system's share of the lookup.
    pub(super) systems: Vec<MetadataSystemProgress>,
    /// What each source answered.
    pub(super) providers: Vec<MetadataProviderProgress>,
    /// The last games looked up, most recent first.
    pub(super) recent: Vec<MetadataRecent>,
}

/// What a source is doing for the game being looked up.
#[derive(Enum, Copy, Clone, Eq, PartialEq)]
pub(super) enum MetadataStep {
    /// Hashing the game's file, for a source that matches by hash.
    Hashing,
    Asking,
    /// Pacing between requests, or backing off a busy service.
    Waiting,
}

/// The game a lookup is on.
#[derive(SimpleObject)]
pub(super) struct MetadataCurrent {
    pub(super) game_id: i64,
    pub(super) title: String,
    pub(super) system: String,
    /// The source being asked, if one is.
    pub(super) provider: Option<String>,
    pub(super) step: MetadataStep,
}

#[derive(SimpleObject)]
pub(super) struct MetadataSystemProgress {
    pub(super) system: String,
    pub(super) total: i64,
    pub(super) done: i64,
}

/// A service's own count of today's requests.
#[derive(SimpleObject)]
pub(super) struct MetadataQuota {
    pub(super) requests_today: f64,
    pub(super) max_requests_per_day: Option<f64>,
    /// What else the source says about today's requests.
    pub(super) details: Vec<MetadataDetail>,
}

#[derive(SimpleObject)]
pub(super) struct MetadataProviderProgress {
    pub(super) id: String,
    pub(super) name: String,
    pub(super) asked: i64,
    pub(super) found: i64,
    pub(super) not_found: i64,
    pub(super) errors: i64,
    pub(super) quota: Option<MetadataQuota>,
    /// The account the source uses, as the service last described it.
    pub(super) account: Option<MetadataAccount>,
    /// Requests the source takes at once, lookups and downloads together, from its account's
    /// limits (and `SovEmu__Metadata__ScreenScraper__Threads`).
    pub(super) threads: i32,
    /// Whether it is asked now.
    pub(super) state: SourceStatus,
    /// While paused: when it is asked again, Unix seconds.
    pub(super) paused_until: Option<f64>,
    /// Why it is paused or stopped.
    pub(super) state_reason: Option<String>,
}

/// Whether a source is asked now.
#[derive(Enum, Copy, Clone, Eq, PartialEq)]
pub(super) enum SourceStatus {
    Ready,
    /// Busy, or its daily quota used up: asked again at `pausedUntil`. What waits for it is
    /// not counted as failed.
    Paused,
    /// Its credentials were refused: not asked until the server restarts.
    Stopped,
}

/// One more thing a source says about its account or quota, shown as given.
#[derive(SimpleObject)]
pub(super) struct MetadataDetail {
    /// Stable: `level`, `contribution`, `misses_today`, …
    pub(super) key: String,
    pub(super) label: String,
    pub(super) value: String,
}

impl From<&sovemu_library::info::Detail> for MetadataDetail {
    fn from(d: &sovemu_library::info::Detail) -> Self {
        Self { key: d.key.to_owned(), label: d.label.to_owned(), value: d.value.clone() }
    }
}

/// A source's state, its pause's end and its reason.
pub(super) fn source_state(
    s: &sovemu_library::info::SourceState,
) -> (SourceStatus, Option<f64>, Option<String>) {
    use sovemu_library::info::SourceState as S;
    match s {
        S::Ready => (SourceStatus::Ready, None, None),
        S::Paused { until, reason } => (
            SourceStatus::Paused,
            until.duration_since(std::time::UNIX_EPOCH).ok().map(|d| d.as_secs_f64()),
            Some(reason.clone()),
        ),
        S::Stopped { reason } => (SourceStatus::Stopped, None, Some(reason.clone())),
    }
}

/// A source's account: its level and the limits that come with it.
#[derive(SimpleObject)]
pub(super) struct MetadataAccount {
    /// The user name it signs in as; null for a guest.
    pub(super) user: Option<String>,
    pub(super) max_threads: Option<i32>,
    pub(super) max_requests_per_minute: Option<i32>,
    pub(super) max_requests_per_day: Option<f64>,
    /// What else the source says about the account (ScreenScraper: its level and contribution).
    pub(super) details: Vec<MetadataDetail>,
}

impl From<&sovemu_library::info::Account> for MetadataAccount {
    fn from(a: &sovemu_library::info::Account) -> Self {
        Self {
            user: a.user.clone(),
            max_threads: a.threads.map(|n| n as i32),
            max_requests_per_minute: a.requests_per_minute.map(|n| n as i32),
            max_requests_per_day: a.requests_per_day.map(|n| n as f64),
            details: a.details.iter().map(Into::into).collect(),
        }
    }
}

impl From<&sovemu_library::info::Quota> for MetadataQuota {
    fn from(q: &sovemu_library::info::Quota) -> Self {
        Self {
            requests_today: q.requests_today as f64,
            max_requests_per_day: q.max_requests_per_day.map(|n| n as f64),
            details: q.details.iter().map(Into::into).collect(),
        }
    }
}

#[derive(Enum, Copy, Clone, Eq, PartialEq)]
pub(super) enum MetadataOutcome {
    Found,
    NotFound,
    /// Not stored: asked again by the next lookup.
    Failed,
}

/// A game a lookup has just looked up.
#[derive(SimpleObject)]
pub(super) struct MetadataRecent {
    pub(super) game_id: i64,
    /// Its title after the lookup.
    pub(super) title: String,
    pub(super) system: String,
    pub(super) outcome: MetadataOutcome,
    /// The sources that found something.
    pub(super) sources: Vec<String>,
    /// Why it failed, if it did.
    pub(super) detail: Option<String>,
}

/// Artwork (box art, screenshots, logos) and videos being downloaded after a lookup.
#[derive(SimpleObject)]
pub(super) struct ArtworkStatus {
    pub(super) running: bool,
    /// Downloads queued since the job started.
    pub(super) total: i64,
    pub(super) done: i64,
    pub(super) downloaded: i64,
    pub(super) failed: i64,
    /// Left queued because their source is paused or stopped (not failed).
    pub(super) waiting: i64,
    /// Each kind's share, box art first.
    pub(super) kinds: Vec<ArtworkKindProgress>,
    /// Why downloads failed in this job (or the last), in the order each reason first came
    /// (at most 20 reasons). Older failures are in `gamesNeedingAttention(kind:
    /// DOWNLOAD_GAVE_UP)`.
    pub(super) failures: Vec<ArtworkFailure>,
}

/// A kind of media: what a download is.
#[derive(Enum, Clone, Copy, PartialEq, Eq)]
pub(super) enum ArtworkKind {
    BoxArt,
    Screenshot,
    /// The game's logo.
    Marquee,
    /// A gameplay video.
    Video,
}

impl From<sovemu_library::info::MediaKind> for ArtworkKind {
    fn from(k: sovemu_library::info::MediaKind) -> Self {
        use sovemu_library::info::MediaKind;
        match k {
            MediaKind::BoxArt => Self::BoxArt,
            MediaKind::Screenshot => Self::Screenshot,
            MediaKind::Marquee => Self::Marquee,
            MediaKind::Video => Self::Video,
        }
    }
}

impl From<ArtworkKind> for sovemu_library::info::MediaKind {
    fn from(k: ArtworkKind) -> Self {
        match k {
            ArtworkKind::BoxArt => Self::BoxArt,
            ArtworkKind::Screenshot => Self::Screenshot,
            ArtworkKind::Marquee => Self::Marquee,
            ArtworkKind::Video => Self::Video,
        }
    }
}

/// One kind's downloads in the current (or last) download job.
#[derive(SimpleObject)]
pub(super) struct ArtworkKindProgress {
    pub(super) kind: ArtworkKind,
    /// Queued since the job started (a retry counts again).
    pub(super) total: i64,
    pub(super) downloaded: i64,
    pub(super) failed: i64,
}

/// A reason downloads failed, and how many did.
#[derive(SimpleObject)]
pub(super) struct ArtworkFailure {
    pub(super) kind: ArtworkKind,
    /// What went wrong, with what the source answered: "refused (HTTP 430): …", "not an MP4
    /// video: …", "no answer (…)".
    pub(super) reason: String,
    pub(super) count: i64,
}

impl From<sovemu_catalog::metadata::JobStatus> for MetadataStatus {
    fn from(j: sovemu_catalog::metadata::JobStatus) -> Self {
        use sovemu_catalog::metadata::Outcome;
        use sovemu_library::info::Step;
        Self {
            running: j.running,
            total: j.total as i64,
            done: j.done as i64,
            found: j.found as i64,
            not_found: j.not_found as i64,
            failed: j.failed as i64,
            sources: j.sources.into_iter().map(str::to_owned).collect(),
            notes: j.notes,
            artwork: ArtworkStatus {
                running: j.artwork.running,
                total: j.artwork.total as i64,
                done: j.artwork.done as i64,
                downloaded: j.artwork.downloaded as i64,
                failed: j.artwork.failed as i64,
                waiting: j.artwork.waiting as i64,
                kinds: j
                    .artwork
                    .kinds
                    .into_iter()
                    .map(|k| ArtworkKindProgress {
                        kind: k.kind.into(),
                        total: k.total as i64,
                        downloaded: k.downloaded as i64,
                        failed: k.failed as i64,
                    })
                    .collect(),
                failures: j
                    .artwork
                    .failures
                    .into_iter()
                    .map(|f| ArtworkFailure {
                        kind: f.kind.into(),
                        reason: f.reason,
                        count: f.count as i64,
                    })
                    .collect(),
            },
            working: j
                .working
                .into_iter()
                .map(|c| MetadataCurrent {
                    game_id: c.game_id,
                    title: c.title,
                    system: c.system,
                    provider: c.provider.map(str::to_owned),
                    step: match c.step {
                        Step::Hashing => MetadataStep::Hashing,
                        Step::Asking => MetadataStep::Asking,
                        Step::Waiting => MetadataStep::Waiting,
                    },
                })
                .collect(),
            started_at: j.started_at,
            finished_at: j.finished_at,
            eta_seconds: j.eta_seconds,
            systems: j
                .systems
                .into_iter()
                .map(|s| MetadataSystemProgress {
                    system: s.system,
                    total: s.total as i64,
                    done: s.done as i64,
                })
                .collect(),
            providers: j
                .providers
                .into_iter()
                .map(|p| {
                    let (state, paused_until, state_reason) = source_state(&p.state);
                    MetadataProviderProgress {
                        id: p.id.to_owned(),
                        name: p.name.to_owned(),
                        asked: p.asked as i64,
                        found: p.found as i64,
                        not_found: p.not_found as i64,
                        errors: p.errors as i64,
                        account: p.account.as_ref().map(Into::into),
                        quota: p.quota.as_ref().map(Into::into),
                        threads: p.threads as i32,
                        state,
                        paused_until,
                        state_reason,
                    }
                })
                .collect(),
            recent: j
                .recent
                .into_iter()
                .map(|r| MetadataRecent {
                    game_id: r.game_id,
                    title: r.title,
                    system: r.system,
                    outcome: match r.outcome {
                        Outcome::Found => MetadataOutcome::Found,
                        Outcome::NotFound => MetadataOutcome::NotFound,
                        Outcome::Failed => MetadataOutcome::Failed,
                    },
                    sources: r.sources.into_iter().map(str::to_owned).collect(),
                    detail: r.detail,
                })
                .collect(),
        }
    }
}

#[derive(Default)]
pub(super) struct LibraryAdminQuery;

#[Object]
impl LibraryAdminQuery {
    /// Admins: how the library is played (direct, cache or mirror), its size, and the mirror's
    /// sync. Its errors can name the share's paths.
    async fn library_status(&self, ctx: &Context<'_>) -> Result<LibraryStatus> {
        admin(ctx).await?;
        let s = sovemu_catalog::admin::library_status(&state(ctx).catalog).await.api()?;
        Ok(LibraryStatus {
            mode: match s.mode {
                sovemu_config::LibraryMode::Direct => LibraryMode::Direct,
                sovemu_config::LibraryMode::Cache => LibraryMode::Cache,
                sovemu_config::LibraryMode::Mirror => LibraryMode::Mirror,
            },
            games: s.games,
            cache_bytes: s.cache_bytes.map(|b| b as f64),
            mirror: s.mirror.map(|m| MirrorSync {
                running: m.running,
                files_total: m.files_total as i64,
                files_done: m.files_done as i64,
                bytes_total: m.bytes_total as f64,
                bytes_done: m.bytes_done as f64,
                removed: m.removed as i64,
                failed: m.failed as i64,
                finished_at: m.finished_at.map(|t| t as f64),
                error: m.error,
            }),
        })
    }

    /// Admins: the game-information lookup's progress and its notes.
    async fn metadata_status(&self, ctx: &Context<'_>) -> Result<MetadataStatus> {
        admin(ctx).await?;
        Ok(sovemu_catalog::admin::metadata_status(&state(ctx).catalog).into())
    }

    /// Admins: every soft patch in the library, with its game and how many players chose it.
    async fn patches(&self, ctx: &Context<'_>) -> Result<Vec<AdminPatch>> {
        admin(ctx).await?;
        let all = sovemu_catalog::patches::all(&state(ctx).catalog).await.api()?;
        Ok(all
            .into_iter()
            .map(|p| AdminPatch {
                format: p.format(),
                id: p.id,
                name: p.name,
                file: p.path,
                is_default: p.is_default,
                game_id: p.game_id,
                game_title: p.game_title,
                system: p.system,
                chosen_by: p.chosen_by as i32,
                original_by: p.original_by as i32,
            })
            .collect())
    }

    /// Admins: the decoration sets found, and the set each system's games are framed with.
    async fn decorations(&self, ctx: &Context<'_>) -> Result<DecorationsReportNode> {
        admin(ctx).await?;
        sovemu_catalog::admin::decorations_report(&state(ctx).catalog)
            .await
            .api()
            .map(DecorationsReportNode)
    }
}

#[derive(Default)]
pub(super) struct LibraryAdminMutation;

#[Object]
impl LibraryAdminMutation {
    /// Admins: rescans the library.
    async fn scan_library(&self, ctx: &Context<'_>) -> Result<ScanReport> {
        let me = admin(ctx).await?;
        let r = sovemu_catalog::games::scan(&state(ctx).catalog).await.api()?;
        record(ctx, &me, Entry::new(Kind::JobRun).about(sovemu_jobs::Job::Scan.label()));
        Ok(ScanReport { found: r.found as i64, added: r.added as i64, removed: r.removed as i64 })
    }

    /// Admins: starts a mirror sync in the background (`MIRROR` mode only).
    async fn sync_library(&self, ctx: &Context<'_>) -> Result<bool> {
        let me = admin(ctx).await?;
        sovemu_catalog::admin::library_sync(&state(ctx).catalog).api()?;
        record(ctx, &me, Entry::new(Kind::JobRun).about(sovemu_jobs::Job::MirrorSync.label()));
        Ok(true)
    }

    /// Plays a game with one of its soft patches from now on (`Game.patches`), or the original
    /// (`patchId` null). Its next session loads it so; a patched game keeps its own saves.
    /// Admins: deletes the game cache's copies (mode `cache`), but those of games being played;
    /// the bytes freed. Games are copied again as they are played.
    async fn clear_cache(&self, ctx: &Context<'_>) -> Result<f64> {
        let me = admin(ctx).await?;
        let freed = sovemu_ops::storage::clear_cache(&state(ctx).ops).await.api()?;
        let entry =
            Entry::new(Kind::CacheCleared).detail(format!("{} MB freed", freed / 1_000_000));
        record(ctx, &me, entry);
        Ok(freed as f64)
    }
}
