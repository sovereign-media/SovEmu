//! The music every client plays in its menus, served by the server so the web, Android and iOS
//! clients play the same tracks and none ships its own. The built-in tracks (`assets/music/`) are
//! written into the built-in artwork folder's `music/` ([`write_builtin`]: the image's
//! `/opt/sovemu/artwork/music`) and served from there; the admin's own, in
//! `<data>/artwork/music`, are played as well, and one with a built-in track's name replaces it.
//! Clients get the list from `menuMusic`, each track a signed `/media/music/<id>` URL, served with
//! range requests (the apps' players stream them).

use std::path::{Path, PathBuf};

use sovemu_library::layout::ArtworkDir;

/// The built-in tracks: `(id, bytes)`, written as `<id>.mp3`.
const BUILTIN_TRACKS: &[(&str, &[u8])] = &[("007", include_bytes!("../assets/music/007.mp3"))];

/// The formats every client plays: MP3, and AAC in an MP4 container.
const EXTENSIONS: &[&str] = &["mp3", "m4a"];

/// A track the menus play.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Track {
    /// Its name in URLs: the file's name without its extension.
    pub(crate) id: String,
    /// As shown: "Title theme" from `title-theme.mp3`.
    pub(crate) name: String,
    pub(crate) path: PathBuf,
    /// One SovEmu ships, rather than the admin's own.
    pub(crate) builtin: bool,
}

/// The tracks there are: the built-in folder's, then the data folder's (one of the same id
/// replaces the built-in one, in its place).
pub(crate) fn load(builtin: &ArtworkDir, data: &ArtworkDir) -> Vec<Track> {
    let mut tracks: Vec<Track> = list(&builtin.music())
        .into_iter()
        .map(|(id, path)| Track {
            name: crate::appearance::display_name(&id),
            id,
            path,
            builtin: true,
        })
        .collect();
    for (id, path) in list(&data.music()) {
        let track = Track {
            name: crate::appearance::display_name(&id),
            id: id.clone(),
            path,
            builtin: false,
        };
        match tracks.iter_mut().find(|t| t.id == id) {
            Some(existing) => *existing = track,
            None => tracks.push(track),
        }
    }
    tracks
}

/// The tracks in `dir` with a plain name and a format clients play, by id. One id twice (an MP3
/// and an M4A): the first in order.
fn list(dir: &Path) -> Vec<(String, PathBuf)> {
    let mut found: Vec<(String, PathBuf)> = std::fs::read_dir(dir)
        .into_iter()
        .flatten()
        .flatten()
        .map(|e| e.path())
        .filter(|p| {
            p.is_file()
                && p.extension()
                    .and_then(|e| e.to_str())
                    .is_some_and(|e| EXTENSIONS.contains(&e.to_ascii_lowercase().as_str()))
        })
        .filter_map(|p| {
            let id = p.file_stem()?.to_str()?.to_owned();
            crate::appearance::plain_id(&id).then_some((id, p))
        })
        .collect();
    found.sort();
    found.dedup_by(|a, b| a.0 == b.0);
    found
}

/// Writes the built-in tracks into `dir`'s `music/`, as `<id>.mp3`.
pub(crate) fn write_builtin(dir: &ArtworkDir) -> std::io::Result<()> {
    std::fs::create_dir_all(dir.music())?;
    for (id, bytes) in BUILTIN_TRACKS {
        std::fs::write(dir.music().join(format!("{id}.mp3")), bytes)?;
    }
    Ok(())
}

/// `/media/music/{id}`: a track, for a signed URL, with range support.
pub(crate) async fn track_file(
    axum::extract::State(state): axum::extract::State<crate::AppState>,
    _user: crate::assets::SignedUser,
    axum::extract::Path(id): axum::extract::Path<String>,
    request: axum::extract::Request,
) -> crate::error::ApiResult<axum::response::Response> {
    let track = state.appearance().music.iter().find(|t| t.id == id).cloned();
    let track = track.ok_or_else(|| crate::error::ApiError::not_found("track"))?;
    crate::api::serve_media(track.path, request).await
}

#[cfg(test)]
mod tests {
    use super::*;

    fn dir(name: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("sovemu-music-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        d
    }

    #[test]
    fn every_track_in_assets_is_built_in() {
        let assets = Path::new(env!("CARGO_MANIFEST_DIR")).join("assets/music");
        let on_disk: Vec<String> = list(&assets).into_iter().map(|(id, _)| id).collect();
        let built_in: Vec<&str> = BUILTIN_TRACKS.iter().map(|(id, _)| *id).collect();
        assert_eq!(on_disk, built_in, "a track in assets/music is missing from BUILTIN_TRACKS");
    }

    #[test]
    fn the_data_folder_adds_tracks_and_replaces_built_in_ones_by_name() {
        let (builtin, data) = (dir("builtin"), dir("data"));
        let (builtin, data) = (ArtworkDir::new(&builtin), ArtworkDir::new(&data));
        write_builtin(&builtin).unwrap();
        std::fs::create_dir_all(data.music()).unwrap();
        std::fs::write(data.music().join("title-theme.m4a"), b"m4a").unwrap();
        std::fs::write(data.music().join("notes.txt"), b"not a track").unwrap();
        std::fs::write(data.music().join("bad name!.mp3"), b"not a plain name").unwrap();
        // Ogg plays on Android and in some browsers, not on iOS: every client must play it.
        std::fs::write(data.music().join("loop.ogg"), b"ogg").unwrap();

        let tracks = load(&builtin, &data);
        let ids: Vec<&str> = tracks.iter().map(|t| t.id.as_str()).collect();
        assert_eq!(ids, ["007", "title-theme"]);
        assert!(tracks[0].builtin && !tracks[1].builtin);
        assert_eq!(tracks[1].name, "Title theme");

        std::fs::write(data.music().join("007.mp3"), b"the admin's own").unwrap();
        let tracks = load(&builtin, &data);
        assert_eq!(tracks.len(), 2, "replaced, not added");
        assert!(!tracks[0].builtin && tracks[0].path.starts_with(data.root()), "in its place");
        for d in [builtin.root(), data.root()] {
            std::fs::remove_dir_all(d).ok();
        }
    }

    #[test]
    fn an_absent_folder_has_no_tracks() {
        let none = ArtworkDir::new("/nonexistent");
        assert!(load(&none, &none).is_empty());
    }
}
