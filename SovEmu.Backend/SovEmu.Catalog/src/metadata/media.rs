//! Where each game's media and lookups stand (`game_media`, `game_lookups`): what a lookup
//! records, the download queue an admin fills, each system's counts and the failures list.
//!
//! A kind of media of a game is, in turn: not asked (no row), `none` (its source was asked and
//! has none), `queued` (a link waiting to be downloaded, `attempts` failed so far), `downloaded`
//! (`game_metadata.<kind>` is the file) or `gave_up` (its download failed
//! [`MAX_ATTEMPTS`](super::artwork::MAX_ATTEMPTS) times). A download that gave up is tried once
//! more each day ([`retry_daily`]), so a small daily quota fills a collection in over time. A
//! lookup asked for a kind queues its download again even when the link is the same, so asking
//! again after the cause is fixed (an account added, a quota reset) is enough. A downloaded file
//! is kept until a new one replaces it.

use sovemu_library::info::{MediaKind, MediaRef};
use sqlx::SqlitePool;

use super::artwork::MAX_ATTEMPTS;

/// What a lookup found for one kind of a game's media.
#[derive(Debug, Clone, PartialEq)]
pub(crate) enum Found {
    /// A link, from this source.
    Link(MediaRef, &'static str),
    /// A source that has this kind found the game without one.
    None(&'static str),
}

/// Records what a lookup found for one kind of a game's media (see the module's notes).
pub(crate) async fn record(
    db: &SqlitePool,
    game_id: i64,
    kind: MediaKind,
    found: &Found,
) -> sqlx::Result<()> {
    match found {
        Found::Link(media, source) => {
            sqlx::query(
                "INSERT INTO game_media (game_id, kind, source, ref, state, checked_at, updated_at)
                 VALUES (?1, ?2, ?3, ?4, 'queued', datetime('now'), datetime('now'))
                 ON CONFLICT (game_id, kind) DO UPDATE SET
                   state = CASE WHEN game_media.state = 'downloaded'
                                  AND game_media.ref IS excluded.ref
                                  AND game_media.source IS excluded.source
                             THEN 'downloaded' ELSE 'queued' END,
                   attempts = CASE WHEN game_media.state = 'downloaded'
                                     AND game_media.ref IS excluded.ref
                                THEN game_media.attempts ELSE 0 END,
                   error = CASE WHEN game_media.state = 'downloaded'
                                  AND game_media.ref IS excluded.ref
                             THEN game_media.error ELSE NULL END,
                   source = excluded.source, ref = excluded.ref,
                   checked_at = excluded.checked_at, updated_at = excluded.updated_at",
            )
            .bind(game_id)
            .bind(kind.key())
            .bind(source)
            .bind(media.as_str())
            .execute(db)
            .await?;
        }
        // A file downloaded before is kept; otherwise the game has none.
        Found::None(source) => {
            sqlx::query(
                "INSERT INTO game_media (game_id, kind, source, state, checked_at, updated_at)
                 VALUES (?1, ?2, ?3, 'none', datetime('now'), datetime('now'))
                 ON CONFLICT (game_id, kind) DO UPDATE SET
                   state = CASE WHEN game_media.state = 'downloaded' THEN 'downloaded'
                                ELSE 'none' END,
                   ref = CASE WHEN game_media.state = 'downloaded' THEN game_media.ref
                              ELSE NULL END,
                   source = CASE WHEN game_media.state = 'downloaded' THEN game_media.source
                                 ELSE excluded.source END,
                   attempts = 0, error = NULL,
                   checked_at = excluded.checked_at, updated_at = excluded.updated_at",
            )
            .bind(game_id)
            .bind(kind.key())
            .bind(source)
            .execute(db)
            .await?;
        }
    }
    Ok(())
}

/// What a source answered about a game: found, not found, or failed and why.
#[derive(Debug, Clone, PartialEq)]
pub(crate) enum Answer {
    Found,
    NotFound,
    Failed(String),
}

pub(crate) async fn record_lookup(
    db: &SqlitePool,
    game_id: i64,
    source: &str,
    answer: &Answer,
) -> sqlx::Result<()> {
    let (state, error) = match answer {
        Answer::Found => ("found", None),
        Answer::NotFound => ("not_found", None),
        Answer::Failed(e) => ("failed", Some(e.as_str())),
    };
    sqlx::query(
        "INSERT INTO game_lookups (game_id, source, state, error, looked_up_at)
         VALUES (?, ?, ?, ?, datetime('now'))
         ON CONFLICT (game_id, source) DO UPDATE SET state = excluded.state,
           error = excluded.error, looked_up_at = excluded.looked_up_at",
    )
    .bind(game_id)
    .bind(source)
    .bind(state)
    .bind(error)
    .execute(db)
    .await?;
    Ok(())
}

/// Which downloads [`queue`] queues.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Downloads {
    /// Those waiting already (nothing changes; the downloads start).
    Missing,
    /// Those that failed or gave up: their attempts start again.
    Failed,
    /// Every one with a link, downloaded or not: each is fetched again.
    All,
}

/// Queues downloads of `kinds` (empty: every kind), one system's or all, or only `games`' (when
/// given). Returns how many are queued now in that scope.
pub(crate) async fn queue(
    db: &SqlitePool,
    system: Option<&str>,
    kinds: &[MediaKind],
    games: &[i64],
    which: Downloads,
) -> sqlx::Result<u64> {
    let kinds = json_keys(kinds);
    let games = serde_json::to_string(games).unwrap_or_else(|_| "[]".into());
    let scope = "(?1 IS NULL OR game_id IN (SELECT id FROM games WHERE system = ?1))
           AND (?2 = '[]' OR kind IN (SELECT value FROM json_each(?2)))
           AND (?3 = '[]' OR game_id IN (SELECT value FROM json_each(?3)))";
    let states = match which {
        Downloads::Missing => None,
        Downloads::Failed => Some("state = 'gave_up' OR (state = 'queued' AND attempts > 0)"),
        Downloads::All => Some("state IN ('downloaded', 'gave_up', 'queued')"),
    };
    if let Some(states) = states {
        sqlx::query(&format!(
            "UPDATE game_media SET state = 'queued', attempts = 0, error = NULL,
               updated_at = datetime('now')
             WHERE ref IS NOT NULL AND ({states}) AND {scope}"
        ))
        .bind(system)
        .bind(&kinds)
        .bind(&games)
        .execute(db)
        .await?;
    }
    let queued: i64 = sqlx::query_scalar(&format!(
        "SELECT COUNT(*) FROM game_media WHERE state = 'queued' AND ref IS NOT NULL AND {scope}"
    ))
    .bind(system)
    .bind(&kinds)
    .bind(&games)
    .fetch_one(db)
    .await?;
    Ok(queued as u64)
}

fn json_keys(kinds: &[MediaKind]) -> String {
    serde_json::to_string(&kinds.iter().map(|k| k.key()).collect::<Vec<_>>())
        .unwrap_or_else(|_| "[]".into())
}

/// One kind of media's counts in a system.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct KindCounts {
    pub(crate) downloaded: u64,
    /// Waiting to be downloaded, never tried yet.
    pub(crate) queued: u64,
    /// Failed, to be tried again.
    pub(crate) failing: u64,
    pub(crate) gave_up: u64,
    /// The source has none.
    pub(crate) none: u64,
    /// No source asked yet (games no source knew are not counted: they are not found).
    pub(crate) not_asked: u64,
}

/// A system's game information and media, as they stand.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct SystemCounts {
    pub(crate) system: String,
    pub(crate) games: u64,
    /// Games with information.
    pub(crate) found: u64,
    /// Looked up, and no source knew them.
    pub(crate) not_found: u64,
    /// Never looked up.
    pub(crate) never: u64,
    /// Owed a lookup by a source that stopped before reaching them.
    pub(crate) waiting: u64,
    /// Games whose last lookup at some source failed.
    pub(crate) lookup_failed: u64,
    /// In [`MediaKind::ALL`]'s order.
    pub(crate) media: Vec<(MediaKind, KindCounts)>,
}

impl SystemCounts {
    /// Fetches that failed: lookups, and downloads failing or given up.
    pub(crate) fn errors(&self) -> u64 {
        self.lookup_failed + self.media.iter().map(|(_, c)| c.failing + c.gave_up).sum::<u64>()
    }
}

/// Every system's counts, by system id.
pub(crate) async fn counts(db: &SqlitePool) -> sqlx::Result<Vec<SystemCounts>> {
    type Info = (String, i64, i64, i64, i64, i64);
    let info: Vec<Info> = sqlx::query_as(
        "SELECT g.system, COUNT(*),
           COALESCE(SUM(m.status IN ('found', 'refresh')), 0),
           COALESCE(SUM(m.status = 'not_found'), 0),
           COALESCE(SUM(m.game_id IS NULL), 0),
           COALESCE(SUM(m.status = 'refresh'), 0)
         FROM games g LEFT JOIN game_metadata m ON m.game_id = g.id
         GROUP BY g.system ORDER BY g.system",
    )
    .fetch_all(db)
    .await?;
    let failed: Vec<(String, i64)> = sqlx::query_as(
        "SELECT g.system, COUNT(DISTINCT l.game_id) FROM game_lookups l
         JOIN games g ON g.id = l.game_id WHERE l.state = 'failed' GROUP BY g.system",
    )
    .fetch_all(db)
    .await?;
    // Games no source knew, with no media recorded: not found rather than not asked.
    let unknown: Vec<(String, i64)> = sqlx::query_as(
        "SELECT g.system, COUNT(*) FROM games g JOIN game_metadata m ON m.game_id = g.id
         WHERE m.status = 'not_found'
           AND NOT EXISTS (SELECT 1 FROM game_media gm WHERE gm.game_id = g.id)
         GROUP BY g.system",
    )
    .fetch_all(db)
    .await?;
    let media: Vec<(String, String, String, bool, i64)> = sqlx::query_as(
        "SELECT g.system, gm.kind, gm.state, gm.attempts > 0, COUNT(*) FROM game_media gm
         JOIN games g ON g.id = gm.game_id GROUP BY 1, 2, 3, 4",
    )
    .fetch_all(db)
    .await?;
    Ok(info
        .into_iter()
        .map(|(system, games, found, not_found, never, waiting)| {
            let games = games as u64;
            let unknown = unknown.iter().find(|u| u.0 == system).map_or(0, |u| u.1 as u64);
            let per_kind = MediaKind::ALL
                .into_iter()
                .map(|kind| {
                    let mut c = KindCounts::default();
                    for (_, _, state, tried, n) in
                        media.iter().filter(|m| m.0 == system && m.1 == kind.key())
                    {
                        let n = *n as u64;
                        match (state.as_str(), tried) {
                            ("downloaded", _) => c.downloaded += n,
                            ("queued", false) => c.queued += n,
                            ("queued", true) => c.failing += n,
                            ("gave_up", _) => c.gave_up += n,
                            ("none", _) => c.none += n,
                            _ => {}
                        }
                    }
                    let asked = c.downloaded + c.queued + c.failing + c.gave_up + c.none;
                    c.not_asked = games.saturating_sub(asked + unknown);
                    (kind, c)
                })
                .collect();
            SystemCounts {
                lookup_failed: failed.iter().find(|f| f.0 == system).map_or(0, |f| f.1 as u64),
                system,
                games,
                found: found as u64,
                not_found: not_found as u64,
                never: never as u64,
                waiting: waiting as u64,
                media: per_kind,
            }
        })
        .collect())
}

/// Which step failed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Step {
    Lookup,
    Download,
}

/// A failed lookup or download.
#[derive(Debug, Clone, PartialEq, sqlx::FromRow)]
pub(crate) struct Failure {
    pub(crate) game_id: i64,
    pub(crate) system: String,
    pub(crate) title: String,
    /// `lookup` or `download`.
    pub(crate) step: String,
    /// The kind of media, for a download.
    pub(crate) kind: Option<String>,
    pub(crate) source: Option<String>,
    pub(crate) reason: String,
    /// Downloads tried so far (for a download), and whether it gave up.
    pub(crate) attempts: i64,
    pub(crate) gave_up: bool,
    /// When, Unix seconds.
    pub(crate) at: f64,
}

/// The failures, one system's or all, of one step and kind or all, newest first.
pub(crate) async fn failures(
    db: &SqlitePool,
    system: Option<&str>,
    step: Option<Step>,
    kind: Option<MediaKind>,
    limit: u32,
) -> sqlx::Result<Vec<Failure>> {
    sqlx::query_as(
        "SELECT * FROM (
           SELECT l.game_id, g.system, COALESCE(m.title, g.title) AS title, 'lookup' AS step,
                  NULL AS kind, l.source, COALESCE(l.error, 'failed') AS reason,
                  1 AS attempts, 0 AS gave_up, CAST(unixepoch(l.looked_up_at) AS REAL) AS at
           FROM game_lookups l JOIN games g ON g.id = l.game_id
           LEFT JOIN game_metadata m ON m.game_id = l.game_id
           WHERE l.state = 'failed' AND ?3 IS NULL
           UNION ALL
           SELECT gm.game_id, g.system, COALESCE(m.title, g.title), 'download', gm.kind,
                  gm.source, COALESCE(gm.error, 'failed'), gm.attempts, gm.state = 'gave_up',
                  CAST(unixepoch(gm.updated_at) AS REAL)
           FROM game_media gm JOIN games g ON g.id = gm.game_id
           LEFT JOIN game_metadata m ON m.game_id = gm.game_id
           WHERE (gm.state = 'gave_up' OR (gm.state = 'queued' AND gm.attempts > 0))
             AND (?3 IS NULL OR gm.kind = ?3)
         )
         WHERE (?1 IS NULL OR system = ?1) AND (?2 IS NULL OR step = ?2)
         ORDER BY at DESC, system, title LIMIT ?4",
    )
    .bind(system)
    .bind(step.map(|s| match s {
        Step::Lookup => "lookup",
        Step::Download => "download",
    }))
    .bind(kind.map(MediaKind::key))
    .bind(limit)
    .fetch_all(db)
    .await
}

/// The games, one system's or all (or only `games`), whose last lookup at some source failed.
pub(crate) async fn failed_lookups(
    db: &SqlitePool,
    system: Option<&str>,
    games: &[i64],
) -> sqlx::Result<Vec<i64>> {
    sqlx::query_scalar(
        "SELECT DISTINCT l.game_id FROM game_lookups l JOIN games g ON g.id = l.game_id
         WHERE l.state = 'failed' AND (?1 IS NULL OR g.system = ?1)
           AND (?2 = '[]' OR l.game_id IN (SELECT value FROM json_each(?2)))",
    )
    .bind(system)
    .bind(serde_json::to_string(games).unwrap_or_else(|_| "[]".into()))
    .fetch_all(db)
    .await
}

/// Queues again, with one try, each download that gave up more than a day ago: one more failure
/// gives it up for another day. Returns how many.
pub(crate) async fn retry_daily(db: &SqlitePool) -> sqlx::Result<u64> {
    Ok(sqlx::query(
        "UPDATE game_media SET state = 'queued', attempts = ?1 - 1, updated_at = datetime('now')
         WHERE state = 'gave_up' AND ref IS NOT NULL
           AND updated_at < datetime('now', '-1 day')",
    )
    .bind(MAX_ATTEMPTS)
    .execute(db)
    .await?
    .rows_affected())
}

/// A downloaded file was recorded: the game shows it, and its download is done.
pub(crate) async fn downloaded(
    db: &SqlitePool,
    game_id: i64,
    kind: MediaKind,
    file: &str,
    aspect: Option<f64>,
) -> sqlx::Result<()> {
    let mut tx = crate::db::write_tx(db).await?;
    let column = kind.key();
    // The column is one of the four kinds' names, never input.
    let set = if kind.is_picture() {
        format!("UPDATE game_metadata SET {column} = ?1, {column}_aspect = ?2 WHERE game_id = ?3")
    } else {
        format!("UPDATE game_metadata SET {column} = ?1 WHERE game_id = ?3 AND ?2 IS NULL")
    };
    sqlx::query(&set).bind(file).bind(aspect).bind(game_id).execute(&mut *tx).await?;
    sqlx::query(
        "UPDATE game_media SET state = 'downloaded', error = NULL, updated_at = datetime('now')
         WHERE game_id = ? AND kind = ?",
    )
    .bind(game_id)
    .bind(column)
    .execute(&mut *tx)
    .await?;
    tx.commit().await
}

/// A download failed: one more attempt, and why; it gives up after the last.
pub(crate) async fn failed(
    db: &SqlitePool,
    game_id: i64,
    kind: MediaKind,
    reason: &str,
) -> sqlx::Result<()> {
    sqlx::query(
        "UPDATE game_media SET attempts = attempts + 1, error = ?1,
           state = CASE WHEN attempts + 1 >= ?2 THEN 'gave_up' ELSE 'queued' END,
           updated_at = datetime('now')
         WHERE game_id = ?3 AND kind = ?4",
    )
    .bind(reason)
    .bind(MAX_ATTEMPTS)
    .bind(game_id)
    .bind(kind.key())
    .execute(db)
    .await?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    async fn db(name: &str) -> SqlitePool {
        let dir = std::env::temp_dir().join(format!("sovemu-media-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let db = crate::db::open(&dir.join("media.db")).await.unwrap();
        for (id, system) in [(1, "nes"), (2, "nes"), (3, "snes")] {
            sqlx::query(
                "INSERT INTO games (id, system, path, title, size, modified)
                 VALUES (?, ?, ?, ?, 1, 0)",
            )
            .bind(id)
            .bind(system)
            .bind(format!("{system}/{id}"))
            .bind(format!("Game {id}"))
            .execute(&db)
            .await
            .unwrap();
            sqlx::query("INSERT INTO game_metadata (game_id, status) VALUES (?, 'found')")
                .bind(id)
                .execute(&db)
                .await
                .unwrap();
        }
        db
    }

    async fn state(db: &SqlitePool, game: i64, kind: MediaKind) -> (String, i64) {
        sqlx::query_as("SELECT state, attempts FROM game_media WHERE game_id = ? AND kind = ?")
            .bind(game)
            .bind(kind.key())
            .fetch_one(db)
            .await
            .unwrap()
    }

    const SS: &str = "screenscraper";

    #[tokio::test]
    async fn a_lookup_asked_again_retries_a_download_that_gave_up() {
        let db = db("gave-up").await;
        let link = Found::Link(MediaRef::new("v1"), SS);
        record(&db, 1, MediaKind::Video, &link).await.unwrap();
        for _ in 0..MAX_ATTEMPTS {
            failed(&db, 1, MediaKind::Video, "API closed for non-members").await.unwrap();
        }
        assert_eq!(state(&db, 1, MediaKind::Video).await, ("gave_up".into(), 3));
        // The same link, asked for again: queued afresh (#362).
        record(&db, 1, MediaKind::Video, &link).await.unwrap();
        assert_eq!(state(&db, 1, MediaKind::Video).await, ("queued".into(), 0));
        // Downloaded, then the same link: kept, not fetched again.
        downloaded(&db, 1, MediaKind::Video, "1/video.mp4", None).await.unwrap();
        record(&db, 1, MediaKind::Video, &link).await.unwrap();
        assert_eq!(state(&db, 1, MediaKind::Video).await.0, "downloaded");
        // A new link: fetched, the old file shown until then.
        record(&db, 1, MediaKind::Video, &Found::Link(MediaRef::new("v2"), SS)).await.unwrap();
        assert_eq!(state(&db, 1, MediaKind::Video).await.0, "queued");
        let file: Option<String> =
            sqlx::query_scalar("SELECT video FROM game_metadata WHERE game_id = 1")
                .fetch_one(&db)
                .await
                .unwrap();
        assert_eq!(file.as_deref(), Some("1/video.mp4"));
        // None found: a downloaded file is kept; otherwise the game has none.
        record(&db, 1, MediaKind::Video, &Found::None(SS)).await.unwrap();
        assert_eq!(state(&db, 1, MediaKind::Video).await.0, "none");
        downloaded(&db, 1, MediaKind::BoxArt, "1/box.webp", Some(0.7)).await.unwrap();
    }

    #[tokio::test]
    async fn a_download_that_gave_up_gets_one_try_a_day() {
        let db = db("daily").await;
        record(&db, 1, MediaKind::Video, &Found::Link(MediaRef::new("v1"), SS)).await.unwrap();
        record(&db, 2, MediaKind::Video, &Found::Link(MediaRef::new("v2"), SS)).await.unwrap();
        for id in [1, 2] {
            for _ in 0..MAX_ATTEMPTS {
                failed(&db, id, MediaKind::Video, "quota").await.unwrap();
            }
        }
        // Game 1 gave up two days ago, game 2 just now.
        sqlx::query(
            "UPDATE game_media SET updated_at = datetime('now', '-2 days') WHERE game_id = 1",
        )
        .execute(&db)
        .await
        .unwrap();
        assert_eq!(retry_daily(&db).await.unwrap(), 1);
        assert_eq!(state(&db, 1, MediaKind::Video).await, ("queued".into(), MAX_ATTEMPTS - 1));
        assert_eq!(state(&db, 2, MediaKind::Video).await.0, "gave_up", "not yet a day");
        // Its one try fails: given up for another day, not tried again today.
        failed(&db, 1, MediaKind::Video, "quota").await.unwrap();
        assert_eq!(state(&db, 1, MediaKind::Video).await.0, "gave_up");
        assert_eq!(retry_daily(&db).await.unwrap(), 0);
    }

    #[tokio::test]
    async fn downloads_are_queued_by_system_kind_and_game() {
        let db = db("queue").await;
        for id in [1, 2, 3] {
            record(&db, id, MediaKind::Video, &Found::Link(MediaRef::new(format!("v{id}")), SS))
                .await
                .unwrap();
            record(&db, id, MediaKind::BoxArt, &Found::Link(MediaRef::new(format!("b{id}")), SS))
                .await
                .unwrap();
        }
        for id in [1, 2, 3] {
            for _ in 0..MAX_ATTEMPTS {
                failed(&db, id, MediaKind::Video, "x").await.unwrap();
            }
        }
        let q = |s, k: &'static [MediaKind], g: &'static [i64], w| queue(&db, s, k, g, w);
        assert_eq!(q(None, &[MediaKind::Video], &[], Downloads::Missing).await.unwrap(), 0);
        assert_eq!(q(Some("nes"), &[MediaKind::Video], &[], Downloads::Failed).await.unwrap(), 2);
        assert_eq!(state(&db, 3, MediaKind::Video).await.0, "gave_up", "another system");
        assert_eq!(q(None, &[], &[3], Downloads::Failed).await.unwrap(), 2, "game 3's two");
        assert_eq!(q(None, &[], &[], Downloads::Missing).await.unwrap(), 6);
    }

    #[tokio::test]
    async fn counts_each_system_and_lists_failures() {
        let db = db("counts").await;
        record(&db, 1, MediaKind::Video, &Found::Link(MediaRef::new("v1"), SS)).await.unwrap();
        record(&db, 2, MediaKind::Video, &Found::None(SS)).await.unwrap();
        failed(&db, 1, MediaKind::Video, "no answer (timed out)").await.unwrap();
        record_lookup(&db, 3, SS, &Answer::Failed("busy".into())).await.unwrap();
        sqlx::query("UPDATE game_metadata SET status = 'not_found' WHERE game_id = 3")
            .execute(&db)
            .await
            .unwrap();
        let counts = counts(&db).await.unwrap();
        let nes = counts.iter().find(|c| c.system == "nes").unwrap();
        assert_eq!((nes.games, nes.found), (2, 2));
        let video = &nes.media.iter().find(|(k, _)| *k == MediaKind::Video).unwrap().1;
        assert_eq!((video.failing, video.none, video.not_asked), (1, 1, 0));
        let boxes = &nes.media[0].1;
        assert_eq!(boxes.not_asked, 2);
        assert_eq!(nes.errors(), 1);
        let snes = counts.iter().find(|c| c.system == "snes").unwrap();
        assert_eq!((snes.lookup_failed, snes.errors(), snes.not_found), (1, 1, 1));
        assert_eq!(snes.media[0].1.not_asked, 0, "not found, not unasked");

        let all = failures(&db, None, None, None, 50).await.unwrap();
        assert_eq!(all.len(), 2);
        let lookups = failures(&db, Some("snes"), Some(Step::Lookup), None, 50).await.unwrap();
        assert_eq!((lookups[0].game_id, lookups[0].reason.as_str()), (3, "busy"));
        let videos =
            failures(&db, None, Some(Step::Download), Some(MediaKind::Video), 50).await.unwrap();
        assert_eq!((videos[0].game_id, videos[0].attempts, videos[0].gave_up), (1, 1, false));
        assert_eq!(failed_lookups(&db, None, &[]).await.unwrap(), [3]);
        assert!(failed_lookups(&db, Some("nes"), &[]).await.unwrap().is_empty());
    }
}
