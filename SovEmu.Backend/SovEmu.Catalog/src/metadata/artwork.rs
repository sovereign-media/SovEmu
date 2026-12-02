//! Pictures (box art, screenshots, logos) and gameplay videos, downloaded by their own job
//! ([`Job::Downloads`](crate::jobs::Job::Downloads)) from the links lookups recorded.
//!
//! The queue is `game_media` (`state = 'queued'`), so a restart resumes it and an admin fills it
//! ([`media::queue`](super::media::queue)): one system's, one kind's, or what failed. Each file is
//! fetched by the source that gave its link ([`Provider::fetch_media`]), which keeps to its
//! account's limits, retries what is transient and pauses when it keeps failing; at most
//! `SovEmu__Artwork__MaxConcurrentDownloads` are fetched at once. A source that is paused or
//! stopped leaves its files queued, not failed. A file that fails counts an attempt and why
//! (`error`), and is not tried again in the same run, so tries are spread out; after
//! [`MAX_ATTEMPTS`] it gives up, and is tried once more each day after that
//! ([`media::retry_daily`]) or when an admin asks. Videos are fetched only with
//! `SovEmu__Metadata__Videos`. Pictures are asked for at the size they are shown
//! (`SovEmu__Artwork__MaxPixels`) and kept as lossy WebP.

use std::collections::HashSet;
use std::sync::Arc;
use std::sync::atomic::Ordering;

use serde::Serialize;
use sovemu_library::info::{MediaError, MediaKind, MediaRef, MediaStream, Provider, SourceState};
use tokio::sync::Semaphore;

use super::{Metadata, file_stem, media, scopeguard};
use crate::AppState;

/// Downloads of one link that may fail before it gives up.
pub(crate) const MAX_ATTEMPTS: i64 = 3;

/// A failure reason's count is kept for at most this many distinct reasons a run.
const MAX_REASONS: usize = 20;

/// The most of the queue a round takes.
const ROUND: i64 = 1000;

/// One kind's downloads in the current (or last) run.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct KindProgress {
    #[serde(skip)]
    pub kind: MediaKind,
    /// Taken from the queue since the run started.
    pub total: u64,
    pub downloaded: u64,
    pub failed: u64,
}

/// A reason downloads failed, and how often, in the current (or last) run.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Failure {
    #[serde(skip)]
    pub kind: MediaKind,
    pub reason: String,
    pub count: u64,
}

/// Progress of the current (or last) download run.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct ArtworkStatus {
    pub running: bool,
    /// Taken from the queue since the run started.
    pub total: u64,
    pub done: u64,
    pub downloaded: u64,
    pub failed: u64,
    /// Left queued because their source is paused or stopped.
    pub waiting: u64,
    /// Each kind's share, in [`MediaKind::ALL`]'s order.
    pub kinds: Vec<KindProgress>,
    /// Why downloads failed, in the order the reasons first came (at most [`MAX_REASONS`]).
    pub failures: Vec<Failure>,
}

impl Default for ArtworkStatus {
    fn default() -> Self {
        Self {
            running: false,
            total: 0,
            done: 0,
            downloaded: 0,
            failed: 0,
            waiting: 0,
            kinds: MediaKind::ALL
                .into_iter()
                .map(|kind| KindProgress { kind, total: 0, downloaded: 0, failed: 0 })
                .collect(),
            failures: Vec::new(),
        }
    }
}

/// How one download ended.
#[derive(Debug)]
enum Fetched {
    Downloaded,
    Failed(String),
    /// Its source is paused or stopped: still queued.
    Waiting,
}

impl ArtworkStatus {
    fn kind(&mut self, kind: MediaKind) -> &mut KindProgress {
        let i = MediaKind::ALL.iter().position(|k| *k == kind).expect("every kind is listed");
        &mut self.kinds[i]
    }

    /// Counts one finished download; true if its failure's reason is new in this run.
    fn record(&mut self, kind: MediaKind, outcome: &Fetched) -> bool {
        self.done += 1;
        match outcome {
            Fetched::Downloaded => {
                self.downloaded += 1;
                self.kind(kind).downloaded += 1;
                false
            }
            Fetched::Waiting => {
                self.waiting += 1;
                false
            }
            Fetched::Failed(reason) => {
                self.failed += 1;
                self.kind(kind).failed += 1;
                if let Some(f) =
                    self.failures.iter_mut().find(|f| f.kind == kind && f.reason == *reason)
                {
                    f.count += 1;
                    return false;
                }
                if self.failures.len() < MAX_REASONS {
                    self.failures.push(Failure { kind, reason: reason.clone(), count: 1 });
                }
                true
            }
        }
    }
}

#[derive(sqlx::FromRow)]
struct Wanted {
    game_id: i64,
    kind: String,
    reference: String,
    source: String,
}

fn update<T>(meta: &Metadata, f: impl FnOnce(&mut ArtworkStatus) -> T) -> T {
    f(&mut meta.artwork.lock().unwrap_or_else(|e| e.into_inner()))
}

/// The queued downloads whose source is configured and asked now (`ready`).
async fn wanted(state: &AppState, ready: &[&str]) -> Vec<Wanted> {
    let sources = serde_json::to_string(ready).unwrap_or_else(|_| "[]".into());
    sqlx::query_as::<_, Wanted>(
        "SELECT game_id, kind, ref AS reference, source FROM game_media
         WHERE state = 'queued' AND ref IS NOT NULL
           AND source IN (SELECT value FROM json_each(?1))
           AND (?2 OR kind <> 'video')
         ORDER BY kind, game_id LIMIT ?3",
    )
    .bind(sources)
    .bind(state.metadata.videos)
    .bind(ROUND)
    .fetch_all(&state.db)
    .await
    .unwrap_or_default()
}

/// Works through the queue ([`Job::Downloads`](crate::jobs::Job::Downloads)'s work).
pub(crate) async fn run(state: AppState) -> anyhow::Result<String> {
    let meta = state.metadata.clone();
    update(&meta, |s| *s = ArtworkStatus { running: true, ..ArtworkStatus::default() });
    // Clears `running` however the downloads end (a panic included).
    let _running = scopeguard(meta.clone(), |m| update(m, |s| s.running = false));
    // Never more at once than the setting, nor than the busiest source takes.
    let allowed = meta.providers.iter().map(|p| p.threads()).max().unwrap_or(1);
    let slots = Arc::new(Semaphore::new(meta.artwork_downloads.min(allowed).max(1)));
    // Links tried in this run: a failure waits for the next run, so tries are spread out. A new
    // link a lookup found meanwhile is not one of them.
    let mut tried: HashSet<(i64, String, String)> = HashSet::new();
    meta.downloads_again.store(false, Ordering::SeqCst);
    // What gave up more than a day ago gets one more try.
    match media::retry_daily(&state.db).await {
        Ok(0) => {}
        Ok(n) => tracing::info!(count = n, "downloads that gave up: trying them again today"),
        Err(e) => tracing::warn!(error = %e, "cannot queue the downloads that gave up again"),
    }
    loop {
        let ready: Vec<&str> = meta
            .providers
            .iter()
            .filter(|p| p.state() == SourceState::Ready)
            .map(|p| p.id())
            .collect();
        let queue: Vec<(MediaKind, Wanted)> = wanted(&state, &ready)
            .await
            .into_iter()
            .filter(|w| !tried.contains(&(w.game_id, w.kind.clone(), w.reference.clone())))
            .filter_map(|w| Some((MediaKind::from_key(&w.kind)?, w)))
            .collect();
        if queue.is_empty() {
            // Something queued while this run went (a lookup that ended meanwhile): look again.
            if meta.downloads_again.swap(false, Ordering::SeqCst) {
                continue;
            }
            break;
        }
        tracing::info!(count = queue.len(), "artwork download started");
        update(&meta, |s| {
            s.total += queue.len() as u64;
            for (kind, _) in &queue {
                s.kind(*kind).total += 1;
            }
        });
        let mut tasks = tokio::task::JoinSet::new();
        for (kind, item) in queue {
            tried.insert((item.game_id, item.kind.clone(), item.reference.clone()));
            let Some(provider) = meta.provider(&item.source).cloned() else { continue };
            let permit = slots.clone().acquire_owned().await.expect("never closed");
            let state = state.clone();
            tasks.spawn(async move {
                let outcome = fetch(&state, &*provider, kind, &item).await;
                drop(permit);
                let new = update(&state.metadata, |s| s.record(kind, &outcome));
                if let Fetched::Failed(reason) = &outcome {
                    // Once per reason a run: a quota or a refusal fails every download alike.
                    if new {
                        tracing::warn!(game_id = item.game_id, kind = kind.key(), reason = %reason, "artwork download failed");
                    } else {
                        tracing::debug!(game_id = item.game_id, kind = kind.key(), reason = %reason, "artwork download failed");
                    }
                }
            });
        }
        while tasks.join_next().await.is_some() {}
    }
    update(&meta, |s| s.running = false);
    if let Err(e) = state.box_shapes.refresh(&state.db).await {
        tracing::warn!(error = %e, "cannot work out the systems' box shapes");
    }
    let s = meta.artwork_status();
    let videos = s.kinds.iter().find(|k| k.kind == MediaKind::Video).map_or(0, |k| k.downloaded);
    if s.total > 0 {
        let failed = |kind| s.kinds.iter().find(|k| k.kind == kind).map_or(0, |k| k.failed);
        tracing::info!(
            downloaded = s.downloaded,
            videos,
            failed = s.failed,
            waiting = s.waiting,
            box_art_failed = failed(MediaKind::BoxArt),
            screenshots_failed = failed(MediaKind::Screenshot),
            logos_failed = failed(MediaKind::Marquee),
            videos_failed = failed(MediaKind::Video),
            "artwork and video downloads done"
        );
    }
    let mut summary = format!("{} downloaded ({videos} videos), {} failed", s.downloaded, s.failed);
    if s.waiting > 0 {
        summary.push_str(&format!(", {} waiting for a paused source", s.waiting));
    }
    Ok(summary)
}

/// Downloads one game's picture or video and records the file, or the failed attempt and why.
async fn fetch(
    state: &AppState,
    provider: &dyn Provider,
    kind: MediaKind,
    item: &Wanted,
) -> Fetched {
    let meta = &state.metadata;
    let max_px = if kind.is_picture() { meta.artwork_max_px } else { None };
    let media = MediaRef::new(item.reference.clone());
    let file = match provider.fetch_media(&media, kind, max_px).await {
        Ok(stream) if kind.is_picture() => save_picture(meta, item.game_id, kind, stream).await,
        Ok(stream) => save_video(meta, item.game_id, stream).await,
        Err(MediaError::Unavailable(_)) => return Fetched::Waiting,
        Err(MediaError::Failed(reason)) => Err(reason),
    };
    let recorded = match &file {
        Ok(name) => {
            let aspect = match kind.is_picture() {
                true => measure(meta.media_dir.join(name)).await,
                false => None,
            };
            media::downloaded(&state.db, item.game_id, kind, name, aspect).await
        }
        Err(reason) => media::failed(&state.db, item.game_id, kind, reason).await,
    };
    if let Err(e) = recorded {
        tracing::warn!(game_id = item.game_id, kind = kind.key(), error = %e, "cannot record a download");
    }
    match file {
        Ok(_) => Fetched::Downloaded,
        Err(reason) => Fetched::Failed(reason),
    }
}

/// The shape of a stored picture (width over height), read from its header off the runtime's
/// threads; `None` when it cannot be read (the next library check tries again).
pub(crate) async fn measure(path: std::path::PathBuf) -> Option<f64> {
    tokio::task::spawn_blocking(move || sovemu_library::artwork::aspect(&path)).await.ok()?
}

/// A picture larger than this is not an image anyone meant to send: refused rather than kept.
const MAX_PICTURE_BYTES: usize = 32 << 20;

/// Videos larger than this are not a preview anyone meant to send: refused.
const MAX_VIDEO_BYTES: u64 = 200 << 20;

/// The most of an answer kept to say what came instead of a file.
const SAID_CHARS: usize = 160;

/// The image format of `bytes`, from its first bytes (PNG, JPEG or WebP); none for anything
/// else (an HTML error page sent with a 200, say).
fn image_extension(bytes: &[u8]) -> Option<&'static str> {
    match bytes {
        [0x89, b'P', b'N', b'G', ..] => Some("png"),
        [0xFF, 0xD8, 0xFF, ..] => Some("jpg"),
        [b'R', b'I', b'F', b'F', _, _, _, _, b'W', b'E', b'B', b'P', ..] => Some("webp"),
        _ => None,
    }
}

/// What an answer said, if it is text: its start, on one line. Nothing for binary data.
fn said(bytes: &[u8]) -> String {
    let head = &bytes[..bytes.len().min(SAID_CHARS * 4)];
    let text = String::from_utf8_lossy(head);
    let printable = text.chars().filter(|c| !c.is_control() || c.is_whitespace()).count();
    if text.is_empty() || text.contains('\u{FFFD}') || printable < text.chars().count() {
        return String::new();
    }
    let line = text.split_whitespace().collect::<Vec<_>>().join(" ");
    match line.char_indices().nth(SAID_CHARS) {
        Some((i, _)) => format!("{}…", &line[..i]),
        None => line,
    }
}

fn with_said(text: &str, said: &str) -> String {
    if said.is_empty() { text.to_owned() } else { format!("{text}: {said}") }
}

/// Saves a video, streamed to a temp file and renamed once whole; returns its file name. Only
/// an MP4 (`ftyp` at its start), of a sane size.
async fn save_video(
    meta: &Metadata,
    game_id: i64,
    mut stream: MediaStream,
) -> Result<String, String> {
    use tokio::io::AsyncWriteExt;
    let too_large = || format!("larger than {} MB", MAX_VIDEO_BYTES >> 20);
    if stream.content_length().is_some_and(|n| n > MAX_VIDEO_BYTES) {
        return Err(too_large());
    }
    let disk = |e: std::io::Error| format!("could not be saved ({e})");
    let name = format!("{game_id}/{}.mp4", file_stem(MediaKind::Video));
    tokio::fs::create_dir_all(meta.media_dir.join(game_id.to_string())).await.map_err(disk)?;
    let temp = meta.media_dir.join(format!("{name}.part"));
    let written = async {
        let mut file = tokio::fs::File::create(&temp).await.map_err(disk)?;
        let (mut size, mut head) = (0u64, Vec::new());
        while let Some(chunk) = stream.chunk().await.map_err(|e| e.to_string())? {
            size += chunk.len() as u64;
            if size > MAX_VIDEO_BYTES {
                return Err(too_large());
            }
            // Enough of the start to tell an MP4, or to say what came instead.
            if head.len() < SAID_CHARS * 4 {
                head.extend_from_slice(&chunk[..chunk.len().min(SAID_CHARS * 4 - head.len())]);
            }
            file.write_all(&chunk).await.map_err(disk)?;
        }
        file.flush().await.map_err(disk)?;
        if head.get(4..8) == Some(b"ftyp".as_slice()) {
            Ok(())
        } else {
            Err(with_said("not an MP4 video", &said(&head)))
        }
    }
    .await;
    if let Err(e) = written {
        let _ = tokio::fs::remove_file(&temp).await;
        return Err(e);
    }
    tokio::fs::rename(&temp, meta.media_dir.join(&name)).await.map_err(disk)?;
    Ok(name)
}

/// Saves a picture as lossy WebP, capped at `artwork_max_px` (the source may already have scaled
/// it), and returns its file name (`<game id>/box.webp` for box art). Only a picture, of a sane
/// size, written whole; a copy kept under another format goes.
async fn save_picture(
    meta: &Metadata,
    game_id: i64,
    kind: MediaKind,
    mut stream: MediaStream,
) -> Result<String, String> {
    let too_large = || format!("larger than {} MB", MAX_PICTURE_BYTES >> 20);
    if stream.content_length().is_some_and(|n| n > MAX_PICTURE_BYTES as u64) {
        return Err(too_large());
    }
    let mut bytes = Vec::new();
    while let Some(chunk) = stream.chunk().await.map_err(|e| e.to_string())? {
        if bytes.len() + chunk.len() > MAX_PICTURE_BYTES {
            return Err(too_large());
        }
        bytes.extend_from_slice(&chunk);
    }
    drop(stream);
    if image_extension(&bytes).is_none() {
        return Err(with_said("not a picture", &said(&bytes)));
    }
    let stem = file_stem(kind);
    let name = format!("{game_id}/{stem}.webp");
    let path = meta.media_dir.join(&name);
    tokio::fs::create_dir_all(meta.media_dir.join(game_id.to_string()))
        .await
        .map_err(|e| format!("could not be saved ({e})"))?;
    let (max, quality) = (meta.artwork_max_px, meta.artwork_quality);
    tokio::task::spawn_blocking(move || {
        sovemu_library::artwork::to_webp(&bytes, max, max, quality)
            .map_err(|e| format!("the picture could not be read ({e})"))
            .and_then(|webp| {
                sovemu_library::artwork::write_whole(&path, &webp)
                    .map_err(|e| format!("could not be saved ({e})"))
            })
    })
    .await
    .map_err(|e| format!("could not be saved ({e})"))??;
    for other in ["png", "jpg"] {
        let old = meta.media_dir.join(format!("{game_id}/{stem}.{other}"));
        let _ = tokio::fs::remove_file(old).await;
    }
    Ok(name)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_failure_says_what_the_answer_said_on_one_line() {
        assert_eq!(said(b"API closed\n  for non-members\r\n"), "API closed for non-members");
        assert_eq!(said(&[0, 0, 0, 24, 0x66, 0x74, 0x79, 0x70, 0xFF, 0x00]), "", "binary");
        assert_eq!(said(b""), "");
        let long = said("x".repeat(500).as_bytes());
        assert_eq!(long.chars().count(), SAID_CHARS + 1, "cut, with an ellipsis");
        assert_eq!(with_said("not a picture", "Quota exceeded"), "not a picture: Quota exceeded");
        assert_eq!(with_said("not a picture", ""), "not a picture");
    }

    #[test]
    fn pictures_are_told_by_their_bytes() {
        assert_eq!(image_extension(b"\x89PNG\r\n\x1a\n...."), Some("png"));
        assert_eq!(image_extension(&[0xFF, 0xD8, 0xFF, 0xE0, 0, 0]), Some("jpg"));
        assert_eq!(image_extension(b"RIFF\0\0\0\0WEBPVP8 "), Some("webp"));
        assert_eq!(image_extension(b"<!DOCTYPE html><html>"), None, "an error page");
        assert_eq!(image_extension(b""), None);
    }

    #[test]
    fn a_run_counts_each_kind_and_each_reason_once() {
        let mut s = ArtworkStatus::default();
        assert!(s.record(MediaKind::Video, &Fetched::Failed("x".into())));
        assert!(!s.record(MediaKind::Video, &Fetched::Failed("x".into())), "seen");
        assert!(!s.record(MediaKind::BoxArt, &Fetched::Downloaded));
        assert!(!s.record(MediaKind::BoxArt, &Fetched::Waiting));
        assert_eq!((s.done, s.downloaded, s.failed, s.waiting), (4, 1, 2, 1));
        assert_eq!(s.kinds[3].failed, 2);
        assert_eq!(s.failures[0].count, 2);
    }
}
