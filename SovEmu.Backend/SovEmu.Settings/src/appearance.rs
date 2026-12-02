//! How the server looks in every client: the background behind every screen, and a photo of
//! each system's hardware for its card. Both are served to the clients (`/media/backgrounds/…`,
//! `/media/systems/…`), so the web, Android and iOS show the same, and the admin's choice reaches
//! them all.
//!
//! The built-in images (SovEmu's own backgrounds, public-domain photos: `SovEmu.Backend/artwork`,
//! see its `README.md`) are the files in the built-in artwork folder's `backgrounds/` and
//! `systems/` (the image's `/opt/sovemu/artwork`), never compiled in. The admin's own sit at the
//! same paths in `<data>/artwork` (and
//! `SovEmu__Appearance__BackgroundDirectories`); an image there wins over a built-in one of the same name, and the
//! folders are listed again after each library scan. One background is shown
//! to everyone: `SovEmu__Appearance__Background`, else the admin's choice, else a different one each visit.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use sqlx::SqlitePool;

use sovemu_library::layout::ArtworkDir;

use crate::Error;
use crate::Settings;

/// Each visit gets one of the backgrounds, at random.
pub const RANDOM: &str = "random";
/// No background: the surface colour alone.
pub const NONE: &str = "none";

/// The image formats every client can show.
const EXTENSIONS: &[&str] = &["webp", "png", "jpg", "jpeg"];

/// Where an image comes from.
#[derive(Debug, Clone)]
pub enum Source {
    /// A file in the built-in artwork folder.
    Builtin(PathBuf),
    /// A file of the admin's own.
    File(PathBuf),
}

#[derive(Debug, Clone)]
pub struct Image {
    /// Its name in URLs and settings: the file's name without its extension.
    pub id: String,
    /// Its name as shown: "Lattice", "Sunset beach" from `sunset-beach.png`.
    pub name: String,
    pub source: Source,
}

impl Image {
    pub fn builtin(&self) -> bool {
        matches!(self.source, Source::Builtin(_))
    }

    /// Its file.
    pub fn path(&self) -> &Path {
        match &self.source {
            Source::Builtin(path) | Source::File(path) => path,
        }
    }

    /// Its content type, from its extension.
    pub fn content_type(&self) -> &'static str {
        match extension(self.path()).as_deref() {
            Some("png") => "image/png",
            Some("jpg" | "jpeg") => "image/jpeg",
            _ => "image/webp",
        }
    }

    /// Its bytes, read from its file.
    pub async fn bytes(&self) -> std::io::Result<Vec<u8>> {
        tokio::fs::read(self.path()).await
    }
}

fn extension(path: &Path) -> Option<String> {
    path.extension().map(|e| e.to_string_lossy().to_ascii_lowercase())
}

/// An id is a plain name: it goes into URLs and settings.
pub fn plain_id(id: &str) -> bool {
    !id.is_empty()
        && id.len() <= 64
        && id.chars().all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_')
}

/// "sunset-beach" → "Sunset beach".
pub fn display_name(id: &str) -> String {
    let words = id.replace(['-', '_'], " ");
    let mut chars = words.chars();
    chars.next().map_or_else(String::new, |c| c.to_uppercase().chain(chars).collect())
}

/// The images in `dir` with a plain name and a format clients show, by id.
fn list_images(dir: &Path) -> Vec<(String, PathBuf)> {
    let mut found: Vec<(String, PathBuf)> = std::fs::read_dir(dir)
        .into_iter()
        .flatten()
        .flatten()
        .map(|e| e.path())
        .filter(|p| p.is_file() && extension(p).is_some_and(|e| EXTENSIONS.contains(&e.as_str())))
        .filter_map(|p| {
            let id = p.file_stem()?.to_str()?.to_owned();
            plain_id(&id).then_some((id, p))
        })
        .collect();
    found.sort();
    found
}

/// The backgrounds and system photos there are.
#[derive(Debug, Clone, Default)]
pub struct Appearance {
    /// The built-in ones first, then the folders' (a folder's image of the same id replaces the
    /// built-in one, in its place).
    pub backgrounds: Vec<Image>,
    pub photos: BTreeMap<String, Image>,
    /// The menus' music (`music`): the built-in tracks, then the data folder's.
    pub music: Vec<crate::music::Track>,
    /// The ESRB ratings with an icon in the artwork folders: a game's `esrbBadgeUrl` asks this,
    /// not the disk, so a list of games makes no file check per game.
    pub esrb_badges: Vec<sovemu_library::info::Esrb>,
}

impl Appearance {
    /// Lists the folders: `background_dirs` (first wins), the built-in ones in `builtin`,
    /// `photo_dir` (`<system id>.webp`) and the music in `builtin` and `data`.
    pub fn load(
        background_dirs: &[PathBuf],
        builtin: &ArtworkDir,
        photo_dir: &Path,
        data: &ArtworkDir,
    ) -> Self {
        let mut backgrounds: Vec<Image> = list_images(&builtin.backgrounds())
            .into_iter()
            .filter(|(id, _)| id != RANDOM && id != NONE)
            .map(|(id, path)| Image { name: display_name(&id), id, source: Source::Builtin(path) })
            .collect();
        let mut taken: Vec<String> = Vec::new();
        for dir in background_dirs {
            for (id, path) in list_images(dir) {
                if taken.contains(&id) || id == RANDOM || id == NONE {
                    continue;
                }
                let image =
                    Image { name: display_name(&id), id: id.clone(), source: Source::File(path) };
                match backgrounds.iter_mut().find(|b| b.id == id) {
                    Some(builtin) => *builtin = image,
                    None => backgrounds.push(image),
                }
                taken.push(id);
            }
        }
        let mut photos: BTreeMap<String, Image> = list_images(&builtin.systems())
            .into_iter()
            .map(|(id, path)| {
                (id.clone(), Image { name: id.clone(), id, source: Source::Builtin(path) })
            })
            .collect();
        for (id, path) in list_images(photo_dir) {
            photos.insert(id.clone(), Image { name: id.clone(), id, source: Source::File(path) });
        }
        let artwork = [data.clone(), builtin.clone()];
        let esrb_badges = sovemu_library::info::Esrb::ALL
            .into_iter()
            .filter(|&rating| sovemu_library::layout::esrb_file(&artwork, rating).is_some())
            .collect();
        Self { backgrounds, photos, music: crate::music::load(builtin, data), esrb_badges }
    }

    pub fn background(&self, id: &str) -> Option<&Image> {
        self.backgrounds.iter().find(|b| b.id == id)
    }

    pub fn photo(&self, system: &str) -> Option<&Image> {
        self.photos.get(system)
    }
}

/// The background setting: the environment's, else the admin's, else [`RANDOM`]; and whether
/// the environment set it (then the admin page shows it locked).
pub async fn chosen(state: &Settings) -> crate::Result<(String, bool)> {
    if let Some(id) = state.config.background.as_deref().filter(|id| !id.is_empty()) {
        return Ok((id.to_owned(), true));
    }
    let stored: Option<String> =
        sqlx::query_scalar("SELECT value FROM server_settings WHERE key = 'background'")
            .fetch_optional(&state.db)
            .await?;
    Ok((stored.unwrap_or_else(|| RANDOM.to_owned()), false))
}

/// The background to show now: the one chosen, one at random, or none. A chosen one that is not
/// there (its file was removed) shows as random.
pub async fn current(state: &Settings) -> crate::Result<Option<Image>> {
    let (id, _) = chosen(state).await?;
    let appearance = state.appearance();
    if id == NONE {
        return Ok(None);
    }
    if let Some(image) = appearance.background(&id) {
        return Ok(Some(image.clone()));
    }
    let all = &appearance.backgrounds;
    if all.is_empty() {
        return Ok(None);
    }
    Ok(Some(all[random_index(all.len())].clone()))
}

/// An index below `len`, different from one call to the next.
fn random_index(len: usize) -> usize {
    use std::hash::{BuildHasher, Hasher};
    let mut h = std::collections::hash_map::RandomState::new().build_hasher();
    h.write_u128(
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |d| d.as_nanos()),
    );
    (h.finish() % len as u64) as usize
}

/// The admin's choice: a background's id, [`RANDOM`] or [`NONE`]. Refused while the environment
/// sets it.
pub async fn choose(state: &Settings, id: &str) -> crate::Result<()> {
    if state.config.background.as_deref().is_some_and(|v| !v.is_empty()) {
        return Err(Error::conflict("the background is set by SovEmu__Appearance__Background"));
    }
    if id != RANDOM && id != NONE && state.appearance().background(id).is_none() {
        return Err(Error::not_found("background"));
    }
    set_setting(&state.db, "background", id).await
}

async fn set_setting(db: &SqlitePool, key: &str, value: &str) -> crate::Result<()> {
    sqlx::query(
        "INSERT INTO server_settings (key, value) VALUES (?, ?)
         ON CONFLICT(key) DO UPDATE SET value = excluded.value",
    )
    .bind(key)
    .bind(value)
    .execute(db)
    .await?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn dir(name: &str) -> PathBuf {
        let d =
            std::env::temp_dir().join(format!("sovemu-appearance-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        d
    }

    /// What SovEmu ships: `SovEmu.Backend/artwork`, which the image copies into its built-in
    /// folder.
    fn shipped() -> ArtworkDir {
        ArtworkDir::new(Path::new(env!("CARGO_MANIFEST_DIR")).join("../artwork"))
    }

    #[test]
    fn every_shipped_photo_is_a_systems() {
        let photos = list_images(&shipped().systems());
        assert!(photos.len() >= 31, "{photos:?}");
        for (id, path) in photos {
            assert!(sovemu_library::systems::by_id(&id).is_some(), "{id} is not a system");
            assert_eq!(extension(&path).as_deref(), Some("webp"), "{id}");
        }
    }

    #[test]
    fn folders_add_backgrounds_and_replace_built_in_ones_by_name() {
        let (first, second, photos) = (dir("first"), dir("second"), dir("photos"));
        std::fs::write(first.join("sunset-beach.png"), b"png").unwrap();
        std::fs::write(first.join("lattice.jpg"), b"jpg").unwrap();
        std::fs::write(second.join("sunset-beach.webp"), b"later folder: loses").unwrap();
        std::fs::write(first.join("notes.txt"), b"not an image").unwrap();
        std::fs::write(first.join("random.png"), b"a reserved name").unwrap();
        std::fs::write(first.join("bad name!.png"), b"not a plain name").unwrap();
        std::fs::write(photos.join("nes.png"), b"my nes").unwrap();
        std::fs::write(photos.join("vectrex.webp"), b"a system with no built-in photo").unwrap();

        let none = ArtworkDir::new("/nonexistent");
        let a = Appearance::load(&[first.clone(), second.clone()], &shipped(), &photos, &none);
        let ids: Vec<&str> = a.backgrounds.iter().map(|b| b.id.as_str()).collect();
        assert_eq!(ids, ["dither", "lattice", "screens", "sunset-beach"]);
        let lattice = a.background("lattice").unwrap();
        assert!(!lattice.builtin(), "the folder's replaces the built-in one");
        assert_eq!(lattice.content_type(), "image/jpeg");
        let beach = a.background("sunset-beach").unwrap();
        assert_eq!((beach.name.as_str(), beach.content_type()), ("Sunset beach", "image/png"));
        assert!(matches!(&beach.source, Source::File(p) if p.starts_with(&first)), "first wins");
        assert!(!a.photo("nes").unwrap().builtin());
        assert!(a.photo("snes").unwrap().builtin());
        assert!(a.photo("vectrex").is_some());
        for d in [first, second, photos] {
            std::fs::remove_dir_all(d).ok();
        }
    }

    #[test]
    fn names_read_well_and_ids_stay_plain() {
        assert_eq!(display_name("sunset-beach"), "Sunset beach");
        assert_eq!(display_name("8_bit"), "8 bit");
        assert!(plain_id("lattice") && plain_id("my-bg_2"));
        assert!(
            !plain_id("") && !plain_id("../etc") && !plain_id("a b") && !plain_id(&"x".repeat(65))
        );
    }

    #[tokio::test]
    async fn built_in_images_are_served_from_the_built_in_folder() {
        let none = ArtworkDir::new("/nonexistent");
        let a = Appearance::load(&[], &shipped(), Path::new("/nonexistent"), &none);
        let lattice = a.background("lattice").unwrap();
        assert!(lattice.builtin());
        assert_eq!((lattice.name.as_str(), lattice.content_type()), ("Lattice", "image/webp"));
        assert!(lattice.path().starts_with(shipped().root()));
        let bytes = lattice.bytes().await.unwrap();
        assert_eq!((&bytes[..4], &bytes[8..12]), (&b"RIFF"[..], &b"WEBP"[..]));
        assert!(a.photo("snes").unwrap().builtin());
    }

    #[test]
    fn without_a_built_in_folder_there_are_no_built_in_images() {
        let none = ArtworkDir::new("/nonexistent");
        let a = Appearance::load(&[], &none, Path::new("/nonexistent"), &none);
        assert!(a.backgrounds.is_empty() && a.photos.is_empty() && a.music.is_empty());
    }
}
