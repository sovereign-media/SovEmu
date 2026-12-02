//! The music every client plays in its menus, served by the server so the web, Android and iOS
//! clients play the same tracks and none ships its own. The built-in tracks (`assets/music/`) are
//! written into the built-in artwork folder's `music/` ([`write_builtin`]: the image's
//! `/opt/sovemu/artwork/music`) and served from there; the admin's own, in
//! `<data>/artwork/music`, are played as well, and one with a built-in track's name replaces it.
//! Clients get the list from `menuMusic`, the playlist: each track's file name, title, artist and
//! a signed `/media/music/<id>` URL, served with range requests (the apps' players stream them).
//! A file named `Song Title(Artist).mp3` gives its title and artist ([`title_and_artist`]).

use std::path::{Path, PathBuf};

use sovemu_library::layout::ArtworkDir;

/// The built-in tracks: `(file name, bytes)`, written under that name, which gives their title and
/// artist ([`title_and_artist`]).
const BUILTIN_TRACKS: &[(&str, &[u8])] = &[
    ("8-Bit_Sunshine(SovEmu).mp3", include_bytes!("../assets/music/8-Bit_Sunshine(SovEmu).mp3")),
    (
        "Cavernous_Breaths(SovEmu).mp3",
        include_bytes!("../assets/music/Cavernous_Breaths(SovEmu).mp3"),
    ),
    ("Guitar_Skanks(SovEmu).mp3", include_bytes!("../assets/music/Guitar_Skanks(SovEmu).mp3")),
    ("Room_Reverb(SovEmu).mp3", include_bytes!("../assets/music/Room_Reverb(SovEmu).mp3")),
    ("Rubbery_Stabs(SovEmu).mp3", include_bytes!("../assets/music/Rubbery_Stabs(SovEmu).mp3")),
    ("Shadowed(SovEmu).mp3", include_bytes!("../assets/music/Shadowed(SovEmu).mp3")),
];

/// The formats every client plays: MP3, and AAC in an MP4 container.
const EXTENSIONS: &[&str] = &["mp3", "m4a"];

/// A track the menus play.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Track {
    /// Its name in URLs: the file's name without its extension, made URL-safe ([`slug`]).
    pub(crate) id: String,
    /// The file's own name: `Green Hill Zone(Masato Nakamura).mp3`.
    pub(crate) filename: String,
    /// From the file's name: "Green Hill Zone"; "title-theme" from `title-theme.mp3`.
    pub(crate) title: String,
    /// From the file's name, when it has one in brackets: "Masato Nakamura".
    pub(crate) artist: Option<String>,
    pub(crate) path: PathBuf,
    /// One SovEmu ships, rather than the admin's own.
    pub(crate) builtin: bool,
}

/// The tracks there are: the built-in folder's, then the data folder's (one of the same id
/// replaces the built-in one, in its place).
pub(crate) fn load(builtin: &ArtworkDir, data: &ArtworkDir) -> Vec<Track> {
    let mut tracks: Vec<Track> =
        list(&builtin.music()).into_iter().map(|(id, path)| track(id, path, true)).collect();
    for (id, path) in list(&data.music()) {
        let track = track(id.clone(), path, false);
        match tracks.iter_mut().find(|t| t.id == id) {
            Some(existing) => *existing = track,
            None => tracks.push(track),
        }
    }
    tracks
}

fn track(id: String, path: PathBuf, builtin: bool) -> Track {
    let stem = path.file_stem().map(|s| s.to_string_lossy().into_owned()).unwrap_or_default();
    let (title, artist) = title_and_artist(&stem);
    let filename = path.file_name().map(|s| s.to_string_lossy().into_owned()).unwrap_or_default();
    Track { id, filename, title, artist, path, builtin }
}

/// A track's title and artist from its file's name (without the extension). `Song_Title(Artist)`
/// gives "Song Title" by "Artist", underscores read as spaces; any other name is the title as it
/// is, with no artist (`title-theme` → "title-theme").
pub(crate) fn title_and_artist(stem: &str) -> (String, Option<String>) {
    let words = |s: &str| s.replace('_', " ").split_whitespace().collect::<Vec<_>>().join(" ");
    if let Some(open) = stem.strip_suffix(')').and_then(|s| s.rfind('(')) {
        let (title, artist) = (words(&stem[..open]), words(&stem[open + 1..stem.len() - 1]));
        if !title.is_empty() && !artist.is_empty() {
            return (title, Some(artist));
        }
    }
    (stem.to_owned(), None)
}

/// A file's name made into a URL-safe id: lower case, each run of anything but ASCII letters and
/// digits one `-`. `Green Hill Zone(Masato Nakamura)` → `green-hill-zone-masato-nakamura`. A
/// name with none (`緑の丘`) gets `track-` and a hash of the name, the same at every scan.
fn slug(stem: &str) -> String {
    let lower = stem.to_lowercase();
    let words: Vec<&str> =
        lower.split(|c: char| !c.is_ascii_alphanumeric()).filter(|w| !w.is_empty()).collect();
    let mut id = words.join("-");
    id.truncate(64);
    let id = id.trim_end_matches('-').to_owned();
    if !id.is_empty() {
        return id;
    }
    // FNV-1a: stable across runs and builds, unlike std's hasher.
    let hash = stem
        .bytes()
        .fold(0xcbf2_9ce4_8422_2325_u64, |h, b| (h ^ u64::from(b)).wrapping_mul(0x0100_0000_01b3));
    format!("track-{hash:016x}")
}

/// The tracks in `dir` in a format clients play, by id ([`slug`]). One id twice (an MP3 and an
/// M4A, or two names that make the same id): the first in order.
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
            let id = slug(p.file_stem()?.to_str()?);
            crate::appearance::plain_id(&id).then_some((id, p))
        })
        .collect();
    found.sort();
    found.dedup_by(|a, b| a.0 == b.0);
    found
}

/// Writes the built-in tracks into `dir`'s `music/`, under their names, and removes any track
/// there that SovEmu no longer ships (the folder is SovEmu's own, never the admin's).
pub(crate) fn write_builtin(dir: &ArtworkDir) -> std::io::Result<()> {
    std::fs::create_dir_all(dir.music())?;
    for (_, path) in list(&dir.music()) {
        let name = path.file_name().and_then(|n| n.to_str()).unwrap_or_default();
        if !BUILTIN_TRACKS.iter().any(|(builtin, _)| *builtin == name) {
            std::fs::remove_file(&path)?;
        }
    }
    for (name, bytes) in BUILTIN_TRACKS {
        std::fs::write(dir.music().join(name), bytes)?;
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
        let on_disk: Vec<String> = list(&assets)
            .into_iter()
            .map(|(_, path)| path.file_name().unwrap().to_string_lossy().into_owned())
            .collect();
        let mut built_in: Vec<&str> = BUILTIN_TRACKS.iter().map(|(name, _)| *name).collect();
        built_in.sort_by_key(|name| slug(Path::new(name).file_stem().unwrap().to_str().unwrap()));
        assert_eq!(on_disk, built_in, "a track in assets/music is missing from BUILTIN_TRACKS");
    }

    #[test]
    fn the_data_folder_adds_tracks_and_replaces_built_in_ones_by_name() {
        let (builtin, data) = (dir("builtin"), dir("data"));
        let (builtin, data) = (ArtworkDir::new(&builtin), ArtworkDir::new(&data));
        // A track an older SovEmu shipped is removed when the built-in ones are written.
        std::fs::create_dir_all(builtin.music()).unwrap();
        std::fs::write(builtin.music().join("007.mp3"), b"no longer shipped").unwrap();
        write_builtin(&builtin).unwrap();
        assert!(!builtin.music().join("007.mp3").exists());
        std::fs::create_dir_all(data.music()).unwrap();
        std::fs::write(data.music().join("title-theme.m4a"), b"m4a").unwrap();
        std::fs::write(data.music().join("notes.txt"), b"not a track").unwrap();
        std::fs::write(data.music().join("Green_Hill Zone(Masato Nakamura).mp3"), b"mp3").unwrap();
        std::fs::write(data.music().join("notes.mp3.txt"), b"not a track either").unwrap();
        // Ogg plays on Android and in some browsers, not on iOS: every client must play it.
        std::fs::write(data.music().join("loop.ogg"), b"ogg").unwrap();

        let tracks = load(&builtin, &data);
        let ids: Vec<&str> = tracks.iter().map(|t| t.id.as_str()).collect();
        assert_eq!(
            ids,
            [
                "8-bit-sunshine-sovemu",
                "cavernous-breaths-sovemu",
                "guitar-skanks-sovemu",
                "room-reverb-sovemu",
                "rubbery-stabs-sovemu",
                "shadowed-sovemu",
                "green-hill-zone-masato-nakamura",
                "title-theme",
            ]
        );
        assert!(tracks[5].builtin && !tracks[6].builtin);
        assert_eq!(
            (tracks[0].title.as_str(), tracks[0].artist.as_deref()),
            ("8-Bit Sunshine", Some("SovEmu"))
        );
        assert_eq!(
            (tracks[5].title.as_str(), tracks[5].artist.as_deref()),
            ("Shadowed", Some("SovEmu"))
        );
        assert_eq!(tracks[6].filename, "Green_Hill Zone(Masato Nakamura).mp3");
        assert_eq!(
            (tracks[6].title.as_str(), tracks[6].artist.as_deref()),
            ("Green Hill Zone", Some("Masato Nakamura"))
        );
        assert_eq!((tracks[7].title.as_str(), tracks[7].artist.as_deref()), ("title-theme", None));

        std::fs::write(data.music().join("Room Reverb (SovEmu).m4a"), b"the admin's own").unwrap();
        let tracks = load(&builtin, &data);
        assert_eq!(tracks.len(), 8, "replaced, not added");
        assert!(!tracks[3].builtin && tracks[3].path.starts_with(data.root()), "in its place");
        for d in [builtin.root(), data.root()] {
            std::fs::remove_dir_all(d).ok();
        }
    }

    #[test]
    fn a_files_name_gives_its_title_and_artist() {
        let read = |stem| title_and_artist(stem);
        assert_eq!(read("Song_Title(Artist)"), ("Song Title".into(), Some("Artist".into())));
        assert_eq!(
            read("Into the Wild (Ann  Lee)"),
            ("Into the Wild".into(), Some("Ann Lee".into()))
        );
        // The last brackets are the artist's.
        let nested = read("Wily Stage (Part 1)(Takashi Tateishi)");
        assert_eq!(nested, ("Wily Stage (Part 1)".into(), Some("Takashi Tateishi".into())));
        assert_eq!(read("A (B)"), ("A".into(), Some("B".into())));
        // Half the format, or none of it: no artist, and the name as it is.
        assert_eq!(read("(Artist)"), ("(Artist)".into(), None));
        assert_eq!(read("Title()"), ("Title()".into(), None));
        assert_eq!(read("title-theme"), ("title-theme".into(), None));
    }

    #[test]
    fn ids_are_url_safe() {
        assert_eq!(slug("Green Hill Zone(Masato Nakamura)"), "green-hill-zone-masato-nakamura");
        assert_eq!(slug("Shadowed(SovEmu)"), "shadowed-sovemu");
        assert_eq!(slug("Café"), "caf");
        assert_eq!(slug("緑の丘"), slug("緑の丘"), "the same at every scan");
        assert!(slug("緑の丘").starts_with("track-") && slug("緑の丘") != slug("青い海"));
        assert!(slug(&"long ".repeat(20)).len() <= 64);
    }

    #[test]
    fn an_absent_folder_has_no_tracks() {
        let none = ArtworkDir::new("/nonexistent");
        assert!(load(&none, &none).is_empty());
    }
}
