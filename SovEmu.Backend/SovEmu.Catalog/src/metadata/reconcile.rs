//! The game information and artwork kept for the library, reconciled with the library and with
//! what is on disk ([`Job::Reconcile`](crate::jobs::Job::Reconcile)), after every scan and when
//! an admin asks:
//!
//! - a game no longer in the library loses its information (the scan deletes its row, and the
//!   row's `ON DELETE CASCADE` takes the information; any left over goes here), its downloaded
//!   pictures and video (its folder, `artwork/games/<id>/`), and its copies at each width
//!   (`cache/artwork/games/<id>/`);
//! - a downloaded file that has gone (deleted by hand, a volume restored without it) is forgotten,
//!   and its link queued again, so the download job fetches it again;
//! - a downloaded picture whose shape is not known (stored before shapes were kept, or not
//!   readable when it came) is measured from its header, and each system's box shape is worked
//!   out again ([`BoxShapes`](crate::library::BoxShapes));
//! - games with no information yet are counted; the lookup that follows asks for them, and ends
//!   by downloading what is missing.
//!
//! Only SovEmu's own files are deleted: numbered game folders, and in them
//! `<box|shot|marquee>.<png|jpg|webp>` and `video.mp4`.
//! A file no row names but whose game still exists may be a download being recorded, so it is
//! only deleted while no downloads run.

use std::collections::HashSet;
use std::path::PathBuf;

use crate::AppState;

/// What one run did.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub(crate) struct Report {
    /// Information of games no longer in the library, deleted.
    pub(crate) rows: u64,
    /// Downloaded files no game refers to, deleted.
    pub(crate) files: u64,
    /// Games whose copies at each width were deleted with them.
    pub(crate) copies: u64,
    /// Downloaded files that had gone, to be downloaded again.
    pub(crate) missing: u64,
    /// Pictures whose shape was measured.
    pub(crate) measured: u64,
    /// Games with no information yet.
    pub(crate) unknown: u64,
}

impl std::fmt::Display for Report {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "{} removed games' information, {} files and {} games' resized copies deleted; \
             {} missing files to download again; {} pictures measured; {} games without \
             information",
            self.rows, self.files, self.copies, self.missing, self.measured, self.unknown
        )
    }
}

/// The columns that name a downloaded file, and the statement that forgets one so the download
/// job fetches it again (its link is queued afresh in `game_media`).
const FILE_COLUMNS: [(&str, &str); 4] = [
    ("box_art", "UPDATE game_metadata SET box_art = NULL WHERE game_id = ? AND box_art = ?"),
    (
        "screenshot",
        "UPDATE game_metadata SET screenshot = NULL WHERE game_id = ? AND screenshot = ?",
    ),
    ("marquee", "UPDATE game_metadata SET marquee = NULL WHERE game_id = ? AND marquee = ?"),
    ("video", "UPDATE game_metadata SET video = NULL WHERE game_id = ? AND video = ?"),
];

/// Queues a gone file's link again.
const REQUEUE: &str = "UPDATE game_media SET state = 'queued', attempts = 0, error = NULL,
       updated_at = datetime('now')
     WHERE game_id = ? AND kind = ? AND ref IS NOT NULL";

type FileRow = (i64, Option<String>, Option<String>, Option<String>, Option<String>);

/// One run (see the module's notes).
pub(crate) async fn reconcile(state: &AppState) -> anyhow::Result<Report> {
    let db = &state.db;
    let media = state.metadata.media_dir.clone();
    let mut report = Report {
        rows: sqlx::query("DELETE FROM game_metadata WHERE game_id NOT IN (SELECT id FROM games)")
            .execute(db)
            .await?
            .rows_affected(),
        ..Report::default()
    };

    // Files the table names that are not on disk.
    let rows: Vec<FileRow> = sqlx::query_as(
        "SELECT game_id, box_art, screenshot, marquee, video FROM game_metadata
         WHERE box_art IS NOT NULL OR screenshot IS NOT NULL OR marquee IS NOT NULL
           OR video IS NOT NULL",
    )
    .fetch_all(db)
    .await?;
    let named: Vec<(i64, usize, String)> = rows
        .into_iter()
        .flat_map(|(id, a, b, c, d)| {
            [a, b, c, d].into_iter().enumerate().filter_map(move |(i, f)| Some((id, i, f?)))
        })
        .collect();
    let dir = media.clone();
    let (named, missing) = tokio::task::spawn_blocking(move || {
        named.into_iter().partition::<Vec<_>, _>(|(_, _, name)| dir.join(name).is_file())
    })
    .await?;
    // One transaction for them all, not a commit per file.
    if !missing.is_empty() {
        let mut tx = crate::db::write_tx(db).await?;
        for (id, column, name) in &missing {
            let (kind, forget) = FILE_COLUMNS[*column];
            let forgotten =
                sqlx::query(forget).bind(id).bind(name).execute(&mut *tx).await?.rows_affected();
            if forgotten > 0 {
                sqlx::query(REQUEUE).bind(id).bind(kind).execute(&mut *tx).await?;
            }
            report.missing += forgotten;
        }
        tx.commit().await?;
    }
    if report.missing > 0 {
        tracing::info!(files = report.missing, "downloaded files gone: downloading them again");
    }

    report.measured = measure_shapes(state).await?;
    state.box_shapes.refresh(db).await?;

    // Files on disk no row names.
    let games: HashSet<i64> =
        sqlx::query_scalar("SELECT id FROM games").fetch_all(db).await?.into_iter().collect();
    let kept: HashSet<String> = named.into_iter().map(|(_, _, name)| name).collect();
    let downloading = state.metadata.artwork_status().running;
    // A folder per game: a removed game's goes whole, a kept game's loses what no row names.
    if let Ok(mut folders) = tokio::fs::read_dir(&media).await {
        while let Some(folder) = folders.next_entry().await? {
            let Ok(id) = folder.file_name().to_string_lossy().parse::<i64>() else { continue };
            if !folder.file_type().await?.is_dir() {
                continue;
            }
            let Ok(mut files) = tokio::fs::read_dir(folder.path()).await else { continue };
            let removed_game = !games.contains(&id);
            let mut left = 0;
            while let Some(file) = files.next_entry().await? {
                let name = file.file_name().to_string_lossy().into_owned();
                if !super::is_game_file(&name) || kept.contains(&format!("{id}/{name}")) {
                    left += 1;
                    continue;
                }
                if (removed_game || !downloading)
                    && tokio::fs::remove_file(file.path()).await.is_ok()
                {
                    report.files += 1;
                } else {
                    left += 1;
                }
            }
            if left == 0 {
                let _ = tokio::fs::remove_dir(folder.path()).await;
            }
        }
    }

    // Copies at each width of games no longer in the library.
    let widths: PathBuf = state.config.paths().artwork_widths().join("games");
    if let Ok(mut entries) = tokio::fs::read_dir(&widths).await {
        while let Some(entry) = entries.next_entry().await? {
            let name = entry.file_name().to_string_lossy().into_owned();
            let Ok(id) = name.parse::<i64>() else { continue };
            if !games.contains(&id) && tokio::fs::remove_dir_all(entry.path()).await.is_ok() {
                report.copies += 1;
            }
        }
    }

    report.unknown = sqlx::query_scalar::<_, i64>(
        "SELECT COUNT(*) FROM games g LEFT JOIN game_metadata m ON m.game_id = g.id
         WHERE m.game_id IS NULL",
    )
    .fetch_one(db)
    .await? as u64;
    Ok(report)
}

/// The picture columns whose shape is kept beside them (`<column>_aspect`).
const PICTURE_COLUMNS: [&str; 3] = ["box_art", "screenshot", "marquee"];

/// Measures the stored pictures whose shape is not known; returns how many it measured. One
/// that cannot be read stays unknown, and is tried again next time.
async fn measure_shapes(state: &AppState) -> anyhow::Result<u64> {
    let db = &state.db;
    let select = PICTURE_COLUMNS
        .iter()
        .enumerate()
        .map(|(i, c)| {
            format!(
                "SELECT game_id, {i} AS kind, {c} AS name FROM game_metadata
                 WHERE {c} IS NOT NULL AND {c}_aspect IS NULL"
            )
        })
        .collect::<Vec<_>>()
        .join(" UNION ALL ");
    let unmeasured: Vec<(i64, i64, String)> = sqlx::query_as(&select).fetch_all(db).await?;
    if unmeasured.is_empty() {
        return Ok(0);
    }
    let dir = state.metadata.media_dir.clone();
    let shapes: Vec<(i64, usize, String, f64)> = tokio::task::spawn_blocking(move || {
        unmeasured
            .into_iter()
            .filter_map(|(id, kind, name)| {
                let aspect = sovemu_library::artwork::aspect(&dir.join(&name))?;
                Some((id, kind as usize, name, aspect))
            })
            .collect()
    })
    .await?;
    let mut measured = 0;
    let mut tx = crate::db::write_tx(db).await?;
    for (id, kind, name, aspect) in &shapes {
        let column = PICTURE_COLUMNS[*kind];
        // Only the file measured: one replaced since keeps the shape its download recorded.
        measured += sqlx::query(&format!(
            "UPDATE game_metadata SET {column}_aspect = ? WHERE game_id = ? AND {column} = ?"
        ))
        .bind(aspect)
        .bind(id)
        .bind(name)
        .execute(&mut *tx)
        .await?
        .rows_affected();
    }
    tx.commit().await?;
    tracing::info!(pictures = measured, "pictures' shapes measured");
    Ok(measured)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_file_column_has_its_statement() {
        for (column, sql) in FILE_COLUMNS {
            assert!(
                sql.contains(&format!("SET {column} = NULL WHERE game_id = ? AND {column} = ?")),
                "{sql}"
            );
            assert!(sovemu_library::info::MediaKind::from_key(column).is_some(), "{column}");
        }
    }
}
