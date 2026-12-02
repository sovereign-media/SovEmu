//! Game information and its media, for the admin page of that name: the sources and how each
//! stands, each system's counts, the failed lookups and downloads, and the actions (look up
//! information, look up where media are, download media, retry failures), one system at a time
//! or all. Live progress is `metadataStatus`.

use super::library_admin::{
    ArtworkKind, MetadataDetail, MetadataStatus, SourceStatus, source_state,
};
use super::*;
use sovemu_catalog::metadata::media::{self, Downloads};
use sovemu_catalog::metadata::{Scope, Which};
use sovemu_library::info::MediaKind;
use sovemu_ops::activity::{Entry, Kind as Activity};

/// A source, how it signs in and how it stands.
#[derive(SimpleObject)]
pub(super) struct InformationSource {
    pub(super) id: String,
    pub(super) name: String,
    /// The user name it signs in as; null for a guest (or a source without accounts).
    pub(super) user: Option<String>,
    /// Whether it takes user accounts at all (ScreenScraper does).
    pub(super) has_accounts: bool,
    pub(super) state: SourceStatus,
    /// While paused: when it is asked again, Unix seconds.
    pub(super) paused_until: Option<f64>,
    /// Why it is paused or stopped.
    pub(super) state_reason: Option<String>,
    /// Requests it takes at once, lookups and downloads together.
    pub(super) threads: i32,
    pub(super) requests_per_minute: Option<i32>,
    pub(super) requests_today: Option<f64>,
    pub(super) max_requests_per_day: Option<f64>,
    /// What else it says about its account and today's requests.
    pub(super) details: Vec<MetadataDetail>,
}

/// One kind of media's counts in a system.
#[derive(SimpleObject)]
pub(super) struct MediaCounts {
    pub(super) kind: ArtworkKind,
    pub(super) downloaded: i32,
    /// Waiting to be downloaded.
    pub(super) queued: i32,
    /// Failed, and tried again by the next downloads.
    pub(super) failing: i32,
    /// Failed 3 times: tried once a day after that, or when asked.
    pub(super) gave_up: i32,
    /// Its source has none for the game.
    pub(super) none: i32,
    /// No source asked yet.
    pub(super) not_asked: i32,
}

/// A system's game information and media, as they stand.
#[derive(SimpleObject)]
pub(super) struct SystemInformation {
    /// The system's id; null for every system together.
    pub(super) system: Option<ID>,
    pub(super) name: String,
    pub(super) games: i32,
    /// Games with information.
    pub(super) found: i32,
    /// Looked up, and no source knew them.
    pub(super) not_found: i32,
    /// Never looked up.
    pub(super) never_looked_up: i32,
    /// Owed a lookup by a source that paused before reaching them.
    pub(super) waiting: i32,
    /// Games whose last lookup at some source failed.
    pub(super) lookups_failed: i32,
    /// Each kind of media, box art first.
    pub(super) media: Vec<MediaCounts>,
    /// Fetches that failed: lookups, and downloads failing or given up.
    pub(super) errors: i32,
}

impl SystemInformation {
    fn of(c: &media::SystemCounts, system: Option<&str>, name: String) -> Self {
        Self {
            system: system.map(ID::from),
            name,
            games: c.games as i32,
            found: c.found as i32,
            not_found: c.not_found as i32,
            never_looked_up: c.never as i32,
            waiting: c.waiting as i32,
            lookups_failed: c.lookup_failed as i32,
            media: c
                .media
                .iter()
                .map(|(kind, m)| MediaCounts {
                    kind: (*kind).into(),
                    downloaded: m.downloaded as i32,
                    queued: m.queued as i32,
                    failing: m.failing as i32,
                    gave_up: m.gave_up as i32,
                    none: m.none as i32,
                    not_asked: m.not_asked as i32,
                })
                .collect(),
            errors: c.errors() as i32,
        }
    }
}

/// Every system's counts added up.
fn total(all: &[media::SystemCounts]) -> media::SystemCounts {
    let mut t = media::SystemCounts {
        media: MediaKind::ALL.into_iter().map(|k| (k, media::KindCounts::default())).collect(),
        ..media::SystemCounts::default()
    };
    for c in all {
        t.games += c.games;
        t.found += c.found;
        t.not_found += c.not_found;
        t.never += c.never;
        t.waiting += c.waiting;
        t.lookup_failed += c.lookup_failed;
        for ((_, sum), (_, m)) in t.media.iter_mut().zip(&c.media) {
            sum.downloaded += m.downloaded;
            sum.queued += m.queued;
            sum.failing += m.failing;
            sum.gave_up += m.gave_up;
            sum.none += m.none;
            sum.not_asked += m.not_asked;
        }
    }
    t
}

/// The sources, and every system's counts.
#[derive(SimpleObject)]
pub(super) struct GameInformation {
    pub(super) sources: Vec<InformationSource>,
    /// Why a configured source is not used (no credentials), or paused or stopped.
    pub(super) notes: Vec<String>,
    /// Every system together.
    pub(super) all: SystemInformation,
    /// Each system with games, by name.
    pub(super) systems: Vec<SystemInformation>,
    /// Whether videos are downloaded (`SovEmu__Metadata__Videos`).
    pub(super) videos: bool,
}

/// Which step failed.
#[derive(Enum, Clone, Copy, PartialEq, Eq)]
pub(super) enum FailureStep {
    /// Asking a source about the game.
    Lookup,
    /// Downloading a picture or video it gave.
    Download,
}

impl From<FailureStep> for media::Step {
    fn from(s: FailureStep) -> Self {
        match s {
            FailureStep::Lookup => Self::Lookup,
            FailureStep::Download => Self::Download,
        }
    }
}

/// A failed lookup or download.
#[derive(SimpleObject)]
pub(super) struct InformationFailure {
    pub(super) game_id: i64,
    pub(super) system: ID,
    pub(super) title: String,
    pub(super) step: FailureStep,
    /// The kind of media, for a download.
    pub(super) kind: Option<ArtworkKind>,
    /// The source asked.
    pub(super) source: Option<String>,
    /// Why, in English.
    pub(super) reason: String,
    /// Downloads tried so far.
    pub(super) attempts: i32,
    /// A download that failed 3 times: tried once a day after that, or when asked.
    pub(super) gave_up: bool,
    /// When, Unix seconds.
    pub(super) at: f64,
}

/// Which games a lookup asks about.
#[derive(Enum, Clone, Copy, PartialEq, Eq, Default)]
pub(super) enum LookupScope {
    /// Those missing what is asked for (never looked up, not found by the sources asked so
    /// far, a kind of media no source was asked for, or a lookup that failed).
    #[default]
    Missing,
    /// Every game, again.
    All,
}

/// Which downloads to start.
#[derive(Enum, Clone, Copy, PartialEq, Eq, Default)]
pub(super) enum DownloadScope {
    /// Those waiting.
    #[default]
    Missing,
    /// Those that failed or gave up, from their first attempt again.
    Failed,
    /// Every one, downloaded or not, fetched again.
    All,
}

impl From<DownloadScope> for Downloads {
    fn from(s: DownloadScope) -> Self {
        match s {
            DownloadScope::Missing => Self::Missing,
            DownloadScope::Failed => Self::Failed,
            DownloadScope::All => Self::All,
        }
    }
}

fn system_name(id: &str) -> String {
    sovemu_library::systems::by_id(id).map_or_else(|| id.to_owned(), |s| s.name.to_owned())
}

fn kinds(kinds: &[ArtworkKind]) -> Vec<MediaKind> {
    kinds.iter().map(|k| (*k).into()).collect()
}

fn scope_detail(system: &Option<ID>, what: &str) -> String {
    match system {
        Some(s) => format!("{what} ({})", system_name(s.as_str())),
        None => format!("{what} (every system)"),
    }
}

#[derive(Default)]
pub(super) struct InformationQuery;

#[Object]
impl InformationQuery {
    /// Admins: the sources (who each signs in as, and whether it is asked now) and every
    /// system's game information and media, as they stand.
    async fn game_information(&self, ctx: &Context<'_>) -> Result<GameInformation> {
        admin(ctx).await?;
        let state = state(ctx);
        let meta = &state.catalog.metadata;
        let counts = media::counts(&state.db).await.map_err(ApiError::from).api()?;
        let mut systems: Vec<SystemInformation> = counts
            .iter()
            .map(|c| SystemInformation::of(c, Some(&c.system), system_name(&c.system)))
            .collect();
        systems.sort_by(|a, b| a.name.cmp(&b.name));
        let sources = meta
            .providers
            .iter()
            .map(|p| {
                let (status, paused_until, state_reason) = source_state(&p.state());
                let (account, quota) = (p.account(), p.quota());
                let mut details: Vec<MetadataDetail> = account
                    .iter()
                    .flat_map(|a| a.details.iter())
                    .chain(quota.iter().flat_map(|q| q.details.iter()))
                    .map(Into::into)
                    .collect();
                details.dedup_by(|a, b| a.key == b.key);
                InformationSource {
                    id: p.id().to_owned(),
                    name: p.name().to_owned(),
                    user: account.as_ref().and_then(|a| a.user.clone()),
                    has_accounts: p.has_accounts(),
                    state: status,
                    paused_until,
                    state_reason,
                    threads: p.threads() as i32,
                    requests_per_minute: account
                        .as_ref()
                        .and_then(|a| a.requests_per_minute)
                        .map(|n| n as i32),
                    requests_today: quota.as_ref().map(|q| q.requests_today as f64),
                    max_requests_per_day: quota
                        .as_ref()
                        .and_then(|q| q.max_requests_per_day)
                        .or(account.as_ref().and_then(|a| a.requests_per_day))
                        .map(|n| n as f64),
                    details,
                }
            })
            .collect();
        Ok(GameInformation {
            sources,
            notes: meta.status().notes,
            all: SystemInformation::of(&total(&counts), None, "All systems".into()),
            systems,
            videos: meta.videos,
        })
    }

    /// Admins: failed lookups and downloads (failing or given up), newest first: one system's
    /// or all, one step's or both, one kind of media's or all (at most `limit`, up to 1000).
    async fn information_failures(
        &self,
        ctx: &Context<'_>,
        system: Option<ID>,
        step: Option<FailureStep>,
        kind: Option<ArtworkKind>,
        #[graphql(default = 200)] limit: i32,
    ) -> Result<Vec<InformationFailure>> {
        admin(ctx).await?;
        let failures = media::failures(
            &state(ctx).db,
            system.as_ref().map(|s| s.as_str()),
            step.map(Into::into),
            kind.map(Into::into),
            limit.clamp(1, 1000) as u32,
        )
        .await
        .map_err(ApiError::from)
        .api()?;
        Ok(failures
            .into_iter()
            .map(|f| InformationFailure {
                game_id: f.game_id,
                system: ID::from(f.system),
                title: f.title,
                step: if f.step == "lookup" { FailureStep::Lookup } else { FailureStep::Download },
                kind: f.kind.as_deref().and_then(MediaKind::from_key).map(Into::into),
                source: f.source,
                reason: f.reason,
                attempts: f.attempts as i32,
                gave_up: f.gave_up,
                at: f.at,
            })
            .collect())
    }
}

#[derive(Default)]
pub(super) struct InformationMutation;

#[Object]
impl InformationMutation {
    /// Admins: looks up game information in the background, one system's or all: the games
    /// missing it, or every game, or (with `staleAfterDays`) also those last looked up longer
    /// ago. Where their media are comes too, for kinds not asked yet. `CONFLICT` while a lookup
    /// runs.
    async fn look_up_information(
        &self,
        ctx: &Context<'_>,
        system: Option<ID>,
        #[graphql(default)] scope: LookupScope,
        stale_after_days: Option<i32>,
    ) -> Result<MetadataStatus> {
        let me = admin(ctx).await?;
        if stale_after_days.is_some_and(|d| d < 1) {
            return Err(ApiError::bad_request("staleAfterDays must be 1 or more")).api();
        }
        let detail =
            scope_detail(&system, if scope == LookupScope::All { "every game" } else { "missing" });
        let status = sovemu_catalog::admin::metadata_fetch(
            &state(ctx).catalog,
            Scope {
                system: system.map(|s| s.to_string()),
                which: match scope {
                    LookupScope::Missing => {
                        Which::Missing { stale_after_days: stale_after_days.map(|d| d as u32) }
                    }
                    LookupScope::All => Which::All,
                },
                information: true,
                ..Scope::default()
            },
        )
        .api()?;
        record(
            ctx,
            &me,
            Entry::new(Activity::JobRun).about("Look up game information").detail(detail),
        );
        Ok(status.into())
    }

    /// Admins: looks up where games' media are, of `kinds` (empty: every kind), one system's or
    /// all: the games no source was asked about for a kind yet (skipping those whose source has
    /// none), or every game. Their information is kept as it is; the downloads follow.
    /// `CONFLICT` while a lookup runs.
    async fn look_up_media(
        &self,
        ctx: &Context<'_>,
        system: Option<ID>,
        #[graphql(default)] kinds: Vec<ArtworkKind>,
        #[graphql(default)] scope: LookupScope,
    ) -> Result<MetadataStatus> {
        let me = admin(ctx).await?;
        let media = if kinds.is_empty() { MediaKind::ALL.to_vec() } else { self::kinds(&kinds) };
        let detail =
            scope_detail(&system, &media.iter().map(|k| k.key()).collect::<Vec<_>>().join(", "));
        let status = sovemu_catalog::admin::metadata_fetch(
            &state(ctx).catalog,
            Scope {
                system: system.map(|s| s.to_string()),
                which: match scope {
                    LookupScope::Missing => Which::Missing { stale_after_days: None },
                    LookupScope::All => Which::All,
                },
                information: false,
                media,
                ..Scope::default()
            },
        )
        .api()?;
        record(ctx, &me, Entry::new(Activity::JobRun).about("Look up media").detail(detail));
        Ok(status.into())
    }

    /// Admins: downloads media of `kinds` (empty: every kind), one system's or all, from the
    /// links lookups found (no lookup is spent): those waiting, those that failed or gave up, or
    /// every one again. Returns how many are queued.
    async fn download_media(
        &self,
        ctx: &Context<'_>,
        system: Option<ID>,
        #[graphql(default)] kinds: Vec<ArtworkKind>,
        #[graphql(default)] scope: DownloadScope,
    ) -> Result<i32> {
        let me = admin(ctx).await?;
        let queued = sovemu_catalog::admin::queue_downloads(
            &state(ctx).catalog,
            system.as_ref().map(|s| s.as_str()),
            &self::kinds(&kinds),
            &[],
            scope.into(),
        )
        .await
        .api()?;
        let entry = Entry::new(Activity::JobRun)
            .about(sovemu_jobs::Job::Downloads.label())
            .detail(scope_detail(&system, &format!("{queued} queued")));
        record(ctx, &me, entry);
        Ok(queued as i32)
    }

    /// Admins: looks one game up again (its information and where its media are), as a
    /// background job, whether or not it has them already. `CONFLICT` while a lookup runs.
    async fn look_up_game(&self, ctx: &Context<'_>, game_id: i64) -> Result<MetadataStatus> {
        let me = admin(ctx).await?;
        let state = state(ctx);
        sovemu_catalog::games::require_game(&state.catalog, game_id).await.api()?;
        let scope = Scope { games: vec![game_id], which: Which::All, ..Scope::default() };
        let status = sovemu_catalog::admin::metadata_fetch(&state.catalog, scope).api()?;
        let title = sovemu_catalog::games::title(&state.catalog, game_id).await.ok().flatten();
        let entry = Entry::new(Activity::JobRun)
            .about(sovemu_jobs::Job::Metadata.label())
            .detail(title.unwrap_or_else(|| format!("game {game_id}")));
        record(ctx, &me, entry);
        Ok(status.into())
    }

    /// Admins: tries the failures again, one system's or all, of one step or both, of one kind of
    /// media or all, or only `gameIds`': a failed lookup is asked again (in the background,
    /// unless a lookup runs), a failed download is queued from its first attempt. Returns how
    /// many were tried again.
    async fn retry_failures(
        &self,
        ctx: &Context<'_>,
        system: Option<ID>,
        step: Option<FailureStep>,
        kind: Option<ArtworkKind>,
        #[graphql(default)] game_ids: Vec<i64>,
    ) -> Result<i32> {
        let me = admin(ctx).await?;
        let state = state(ctx);
        let sys = system.as_ref().map(|s| s.as_str());
        let mut retried = 0;
        if step != Some(FailureStep::Lookup) {
            let kinds: Vec<MediaKind> = kind.map(Into::into).into_iter().collect();
            let before = media::failures(
                &state.db,
                sys,
                Some(media::Step::Download),
                kinds.first().copied(),
                100_000,
            )
            .await
            .map_err(ApiError::from)
            .api()?
            .into_iter()
            .filter(|f| game_ids.is_empty() || game_ids.contains(&f.game_id))
            .count();
            sovemu_catalog::admin::queue_downloads(
                &state.catalog,
                sys,
                &kinds,
                &game_ids,
                Downloads::Failed,
            )
            .await
            .api()?;
            retried += before;
        }
        if step != Some(FailureStep::Download) && kind.is_none() {
            let games = media::failed_lookups(&state.db, sys, &game_ids)
                .await
                .map_err(ApiError::from)
                .api()?;
            if !games.is_empty() {
                retried += games.len();
                let scope = Scope { games, which: Which::All, ..Scope::default() };
                sovemu_catalog::admin::metadata_fetch(&state.catalog, scope).api()?;
            }
        }
        let entry = Entry::new(Activity::JobRun)
            .about("Retry failed fetches")
            .detail(scope_detail(&system, &format!("{retried} tried again")));
        record(ctx, &me, entry);
        Ok(retried as i32)
    }
}
