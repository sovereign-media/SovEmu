//! Games and systems as a player sees them: each game's row with its information, the player's
//! history with it, whether it is one of their favourites and the patch they play it with.
//! Every list of games the API returns comes through here ([`annotate`]).

use serde::Serialize;
use sovemu_identity::User;
use sovemu_library::systems::{self, System};

use crate::Catalog;
use crate::Error;
use crate::library::ScanReport;

#[derive(Debug, Clone, Serialize)]
pub struct SystemSummary {
    #[serde(flatten)]
    pub system: System,
    pub game_count: i64,
    /// Whether a core that plays it is installed (and, for a 3D system, it has a renderer).
    pub playable: bool,
    /// For a 3D system: `gpu`, `software` (slow) or `off` (unplayable here).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub rendering: Option<sovemu_sessions::gpu::Mode>,
    /// Its games' box shape, width over height: the library's own, else the table's.
    pub box_aspect: f64,
}

#[derive(Debug, Clone, Serialize, sqlx::FromRow)]
pub struct Game {
    pub id: i64,
    pub system: String,
    pub title: String,
    pub tags: String,
    pub path: String,
    pub size: i64,
    pub last_played_at: Option<String>,
    pub play_count: Option<i64>,
    /// Artwork downloaded for it (`image`, `thumb`, `marquee`, `video`), comma-separated.
    #[serde(serialize_with = "split_media")]
    pub media: String,
    /// The title from the file name, when metadata supplied a better `title`.
    pub file_title: Option<String>,
    pub description: Option<String>,
    pub release_date: Option<String>,
    pub developer: Option<String>,
    pub publisher: Option<String>,
    pub genre: Option<String>,
    pub players: Option<String>,
    /// 0 to 1.
    pub rating: Option<f64>,
    /// The ESRB's age rating, as `sovemu_library::info::Esrb::code` writes it.
    pub esrb: Option<String>,
    /// Ways to play, series and themes: comma-separated names.
    pub modes: Option<String>,
    pub series: Option<String>,
    pub themes: Option<String>,
    /// Downloaded box art (a file under `<data>/artwork/games`), served as `thumb`.
    #[serde(skip)]
    pub box_art: Option<String>,
    /// A downloaded screenshot (the same folder), served as `image`.
    #[serde(skip)]
    pub screenshot: Option<String>,
    /// The downloaded logo (the same folder), served as `marquee`.
    #[serde(skip)]
    pub marquee: Option<String>,
    /// A downloaded gameplay video (the same folder), served as `video`.
    #[serde(skip)]
    pub box_video: Option<String>,
    /// The shapes (width over height) of its box art, screenshot and logo, as measured.
    #[serde(skip)]
    pub box_art_aspect: Option<f64>,
    #[serde(skip)]
    pub screenshot_aspect: Option<f64>,
    #[serde(skip)]
    pub marquee_aspect: Option<f64>,
    /// How many discs (1 for most games).
    pub discs: i64,
    /// One of this user's favourites (filled in by `collections::mark_favourites`).
    #[sqlx(skip)]
    pub favourite: bool,
    /// What tells it apart from games of the same title on its system (`releases::refresh`).
    pub release: Option<String>,
    /// What a multi-part game's files are (`disc`, `disk`, `tape`, `side`, `part`).
    pub parts: Option<String>,
    /// The soft patch this user plays it with, by name (filled in by `patches::mark`).
    #[sqlx(skip)]
    pub patch: Option<String>,
}

impl Game {
    /// The downloaded file of its artwork of `kind` (`image`, `thumb`, `marquee`, `video`).
    pub fn media_file_name(&self, kind: &str) -> Option<&str> {
        match kind {
            "image" => self.screenshot.as_deref(),
            "thumb" => self.box_art.as_deref(),
            "marquee" => self.marquee.as_deref(),
            "video" => self.box_video.as_deref(),
            _ => None,
        }
    }
}

fn split_media<S: serde::Serializer>(media: &str, s: S) -> Result<S::Ok, S::Error> {
    use serde::ser::SerializeSeq;
    let kinds: Vec<&str> = media.split(',').filter(|k| !k.is_empty()).collect();
    let mut seq = s.serialize_seq(Some(kinds.len()))?;
    for k in kinds {
        seq.serialize_element(k)?;
    }
    seq.end()
}

/// Whether a system is offered (`SovEmu__Systems__<id>__Enabled=false` hides it).
pub fn enabled(state: &Catalog, id: &str) -> bool {
    sovemu_settings::enabled(&state.config, id)
}

/// The system, if it exists and is enabled.
pub fn system_by_id(state: &Catalog, id: &str) -> crate::Result<&'static System> {
    systems::by_id(id).filter(|s| enabled(state, s.id)).ok_or_else(|| Error::not_found("system"))
}

pub async fn list_systems(state: &Catalog) -> crate::Result<Vec<SystemSummary>> {
    let counts = state.game_counts.get();
    let summaries = systems::SYSTEMS
        .iter()
        .filter(|s| enabled(state, s.id))
        .map(|s| SystemSummary {
            system: *s,
            game_count: counts.get(s.id).copied().unwrap_or(0),
            playable: sovemu_settings::find_core(&state.config, s).is_some()
                && (!s.needs_gpu || state.gpu.mode != sovemu_sessions::gpu::Mode::Off),
            rendering: s.needs_gpu.then_some(state.gpu.mode),
            box_aspect: state.box_shapes.of(s),
        })
        .collect();
    Ok(summaries)
}

/// The systems a player is shown: the enabled ones with at least one game. A system with no
/// games is left out everywhere it would be listed (browsing, search, BIOS, the admin's
/// per-system pages), so the list stays short however many systems SovEmu can play.
pub async fn systems_with_games(state: &Catalog) -> crate::Result<Vec<SystemSummary>> {
    Ok(list_systems(state).await?.into_iter().filter(|s| s.game_count > 0).collect())
}

pub const GAME_COLUMNS: &str =
    "g.id, g.system, COALESCE(m.title, g.title) AS title, g.tags, g.path,
     g.size, h.last_played_at, h.play_count,
     TRIM(CASE WHEN m.screenshot IS NOT NULL THEN 'image,' ELSE '' END
       || CASE WHEN m.box_art IS NOT NULL THEN 'thumb,' ELSE '' END
       || CASE WHEN m.marquee IS NOT NULL THEN 'marquee,' ELSE '' END
       || CASE WHEN m.video IS NOT NULL THEN 'video' ELSE '' END, ',') AS media,
     CASE WHEN m.title IS NOT NULL AND m.title != g.title THEN g.title END AS file_title,
     m.description, m.release_date, m.developer, m.publisher, m.genre, m.players, m.rating,
     m.esrb, m.modes, m.series, m.themes,
     m.box_art, m.screenshot, m.marquee, m.video AS box_video,
     m.box_art_aspect, m.screenshot_aspect, m.marquee_aspect, g.release, g.parts,
     MAX(1, (SELECT COUNT(*) FROM game_discs d WHERE d.game_id = g.id)) AS discs";

/// What a list of games carries for this user beyond its rows: which are favourites, and the
/// patch each is played with. Every list the API returns goes through here.
pub async fn annotate(state: &Catalog, user_id: i64, games: &mut [Game]) -> crate::Result<()> {
    crate::collections::mark_favourites(state, user_id, games).await?;
    crate::patches::mark(state, user_id, games).await
}

/// [`annotate`] over several lists at once: the favourites and patch choices are read once for
/// them all (Home's rows), each list keeping its own games in its own order.
pub async fn annotate_all(
    state: &Catalog,
    user_id: i64,
    lists: &mut [&mut Vec<Game>],
) -> crate::Result<()> {
    let lengths: Vec<usize> = lists.iter().map(|l| l.len()).collect();
    let mut all: Vec<Game> = lists.iter_mut().flat_map(|l| l.drain(..)).collect();
    annotate(state, user_id, &mut all).await?;
    let mut games = all.into_iter();
    for (list, length) in lists.iter_mut().zip(lengths) {
        list.extend(games.by_ref().take(length));
    }
    Ok(())
}

/// The games of one system, by title: the system page's list.
pub const LIST_GAMES: &str =
    "WHERE g.system = ? ORDER BY COALESCE(m.title, g.title) COLLATE NOCASE, g.path";
/// One game.
pub const ONE_GAME: &str = "WHERE g.id = ?";

/// A query for games with their user's play history and game information: `tail` is the
/// `WHERE … ORDER BY …` (binds: the user's id, then the tail's).
pub fn games_sql(tail: &str) -> String {
    format!(
        "SELECT {GAME_COLUMNS} FROM games g
         LEFT JOIN play_history h ON h.game_id = g.id AND h.user_id = ?
         LEFT JOIN game_metadata m ON m.game_id = g.id
         {tail}"
    )
}

pub async fn list_games(state: &Catalog, user: &User, system: &str) -> crate::Result<Vec<Game>> {
    system_by_id(state, system)?;
    let games = sqlx::query_as::<_, Game>(&games_sql(LIST_GAMES))
        .bind(user.id)
        .bind(system)
        .fetch_all(&state.db)
        .await?;
    let mut games = games;
    annotate(state, user.id, &mut games).await?;
    Ok(games)
}

/// One game, as this user sees it (favourite, patch).
pub async fn fetch_game(state: &Catalog, user_id: i64, id: i64) -> crate::Result<Game> {
    let mut game = [fetch_row(state, user_id, id).await?];
    annotate(state, user_id, &mut game).await?;
    let [game] = game;
    Ok(game)
}

/// One game's row. A game of a hidden system (`SovEmu__Systems__<id>__Enabled=false`) is not
/// found, as its system is not: by id as by list.
pub async fn fetch_row(state: &Catalog, user_id: i64, id: i64) -> crate::Result<Game> {
    sqlx::query_as::<_, Game>(&games_sql(ONE_GAME))
        .bind(user_id)
        .bind(id)
        .fetch_optional(&state.db)
        .await?
        .filter(|g| enabled(state, &g.system))
        .ok_or_else(|| Error::not_found("game"))
}

/// That a game exists and its system is offered, for a change that names it (a favourite, a
/// collection entry, a cheat, a patch choice).
pub async fn require_game(state: &Catalog, id: i64) -> crate::Result<()> {
    let system: Option<String> = sqlx::query_scalar("SELECT system FROM games WHERE id = ?")
        .bind(id)
        .fetch_optional(&state.db)
        .await?;
    system.filter(|s| enabled(state, s)).map(|_| ()).ok_or_else(|| Error::not_found("game"))
}

pub async fn get_game(state: &Catalog, user: &User, id: i64) -> crate::Result<Game> {
    fetch_game(state, user.id, id).await
}

/// The file of a game's artwork or video (`image`, `thumb`, `marquee`, `video`) for a signed
/// user: what a metadata service supplied, downloaded under `<data>/artwork/games`.
pub async fn media_file(
    state: &Catalog,
    user_id: i64,
    id: i64,
    kind: &str,
) -> crate::Result<std::path::PathBuf> {
    // The row alone: an image needs no favourites or patch (one query per thumbnail, not three).
    let game = fetch_row(state, user_id, id).await?;
    game.media_file_name(kind)
        .map(|name| state.metadata.media_dir.join(name))
        .ok_or_else(|| Error::not_found("media"))
}

/// An admin's rescan, waited for. Refused while a mirror sync runs (it ends with a scan of its
/// own) rather than holding the request until the sync is done.
pub async fn scan(state: &Catalog) -> crate::Result<ScanReport> {
    use sovemu_jobs::{Job, JobError, Trigger};
    let s = state.clone();
    if state.jobs.is_running(Job::MirrorSync) {
        return Err(Error::conflict("a mirror sync is running; it rescans when it finishes"));
    }
    let report = state.jobs.run(Job::Scan, Trigger::Admin, crate::admin::scan(s)).await.map_err(
        |e| match e {
            JobError::Running => Error::conflict("a library scan is already running"),
            e => e.into(),
        },
    )?;
    crate::admin::after_scan_in_background(state);
    Ok(report)
}

/// The files of a multi-disc game's discs, in order (empty for a game of one disc).
pub async fn disc_paths(state: &Catalog, game_id: i64) -> crate::Result<Vec<String>> {
    Ok(sqlx::query_scalar("SELECT path FROM game_discs WHERE game_id = ? ORDER BY disc")
        .bind(game_id)
        .fetch_all(&state.db)
        .await?)
}

/// Notes that `user_id` started `game_id` now: Home's recent games and the play count.
pub async fn record_play(state: &Catalog, user_id: i64, game_id: i64) -> crate::Result<()> {
    sqlx::query(
        "INSERT INTO play_history (user_id, game_id, last_played_at, play_count)
         VALUES (?, ?, datetime('now'), 1)
         ON CONFLICT(user_id, game_id) DO UPDATE SET
           last_played_at = excluded.last_played_at, play_count = play_count + 1",
    )
    .bind(user_id)
    .bind(game_id)
    .execute(&state.db)
    .await?;
    Ok(())
}

/// What an account has played, from `play_history`.
#[derive(Debug, Clone, Default, PartialEq, sqlx::FromRow)]
pub struct Played {
    /// Different games started.
    pub games: i64,
    /// Starts in all.
    pub starts: i64,
    /// The latest (UTC, `YYYY-MM-DD HH:MM:SS`); none if nothing yet.
    pub last_played_at: Option<String>,
}

/// What `user_id` has played: how many games, how many starts, and the latest.
pub async fn played(state: &Catalog, user_id: i64) -> crate::Result<Played> {
    Ok(sqlx::query_as(
        "SELECT COUNT(*) AS games, COALESCE(SUM(play_count), 0) AS starts,
                MAX(last_played_at) AS last_played_at
           FROM play_history WHERE user_id = ?",
    )
    .bind(user_id)
    .fetch_one(&state.db)
    .await?)
}

/// The files of these games (in no order), in one query.
pub async fn paths(state: &Catalog, ids: &[i64]) -> crate::Result<Vec<String>> {
    if ids.is_empty() {
        return Ok(Vec::new());
    }
    let sql = format!("SELECT path FROM games WHERE id IN ({})", vec!["?"; ids.len()].join(", "));
    let mut query = sqlx::query_scalar(&sql);
    for id in ids {
        query = query.bind(id);
    }
    Ok(query.fetch_all(&state.db).await?)
}

/// A game's title, as its file names it; none if there is no such game.
pub async fn title(state: &Catalog, game_id: i64) -> crate::Result<Option<String>> {
    Ok(sqlx::query_scalar("SELECT title FROM games WHERE id = ?")
        .bind(game_id)
        .fetch_optional(&state.db)
        .await?)
}
