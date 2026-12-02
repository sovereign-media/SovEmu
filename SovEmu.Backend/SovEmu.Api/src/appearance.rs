//! How the server looks and sounds in every client: the background behind every screen (one for
//! everyone, the admin's choice), each system's photo (`System.photoUrl`, in `library`), and the
//! menus' music.

use super::*;
use sovemu_ops::activity::{Entry, Kind};

/// A background clients draw behind every screen: a transparent image laid over the surface
/// colour, scaled to cover the screen.
#[derive(SimpleObject)]
pub(super) struct Background {
    /// Its name in settings (`SovEmu__Appearance__Background`): `lattice`, or a file's name in the folders.
    pub(super) id: String,
    /// As shown: "Lattice", "Sunset beach".
    pub(super) name: String,
    /// The image (WebP, PNG or JPEG): a URL signed for this user.
    pub(super) url: String,
    /// One SovEmu ships, rather than the admin's own.
    pub(super) builtin: bool,
}

impl Background {
    pub(super) fn of(
        ctx: &Context<'_>,
        user: &User,
        image: &sovemu_settings::appearance::Image,
    ) -> Self {
        let path = format!("/media/backgrounds/{}", image.id);
        Self {
            id: image.id.clone(),
            name: image.name.clone(),
            url: state(ctx).assets.sign(user.id, &path),
            builtin: image.builtin(),
        }
    }
}

/// A track the menus play: the built-in ones, and the admin's own from `<data>/artwork/music`.
#[derive(SimpleObject)]
pub(super) struct MusicTrack {
    /// Its id in URLs, from its file's name: `guitar-skanks-sovemu`, `green-hill-zone-masato-nakamura`.
    pub(super) id: String,
    /// The file's own name: `Green Hill Zone(Masato Nakamura).mp3`.
    pub(super) filename: String,
    /// From the file's name: "Green Hill Zone" from `Green Hill Zone(Masato Nakamura).mp3`,
    /// underscores read as spaces. Without the brackets, the name as it is: `title-theme.mp3`
    /// is "title-theme".
    pub(super) title: String,
    /// From the file's name, in brackets at its end: "Masato Nakamura". Null without one.
    pub(super) artist: Option<String>,
    /// The track (MP3 or M4A): a URL signed for this user, served with range requests.
    pub(super) url: String,
    /// One SovEmu ships, rather than the admin's own.
    pub(super) builtin: bool,
}

/// The backgrounds there are, and the one chosen.
#[derive(SimpleObject)]
pub(super) struct AppearanceSettings {
    /// The built-in ones, then the admin's own (from `<data>/backgrounds` and
    /// `SovEmu__Appearance__BackgroundDirectories`).
    pub(super) backgrounds: Vec<Background>,
    /// A background's id, `random` (a different one each visit) or `none`.
    pub(super) chosen: String,
    /// `SovEmu__Appearance__Background` sets it: the page cannot change it.
    pub(super) from_environment: bool,
    /// The choice as the line that sets it, to move it into the environment.
    pub(super) environment: String,
}

#[derive(Default)]
pub(super) struct AppearanceQuery;

#[Object]
impl AppearanceQuery {
    /// The background to draw behind every screen now: the one chosen, or one at random each
    /// time it is asked (`random`); null for none.
    async fn background(&self, ctx: &Context<'_>) -> Result<Option<Background>> {
        let user = user(ctx).await?;
        let image = sovemu_settings::appearance::current(&state(ctx).settings).await.api()?;
        Ok(image.map(|i| Background::of(ctx, &user, &i)))
    }

    /// The music clients play in their menus, shuffled: the playlist, each track's file, title
    /// and artist; empty for none. A client plays these rather than any of its own.
    async fn menu_music(&self, ctx: &Context<'_>) -> Result<Vec<MusicTrack>> {
        let user = user(ctx).await?;
        let assets = &state(ctx).assets;
        Ok(state(ctx)
            .settings
            .appearance()
            .music
            .iter()
            .map(|t| MusicTrack {
                id: t.id.clone(),
                filename: t.filename.clone(),
                title: t.title.clone(),
                artist: t.artist.clone(),
                url: assets.sign(user.id, &format!("/media/music/{}", t.id)),
                builtin: t.builtin,
            })
            .collect())
    }

    /// Admins: every background, and the one chosen.
    async fn appearance(&self, ctx: &Context<'_>) -> Result<AppearanceSettings> {
        let user = admin(ctx).await?;
        let (chosen, from_environment) =
            sovemu_settings::appearance::chosen(&state(ctx).settings).await.api()?;
        let backgrounds = state(ctx)
            .settings
            .appearance()
            .backgrounds
            .iter()
            .map(|i| Background::of(ctx, &user, i))
            .collect();
        Ok(AppearanceSettings {
            backgrounds,
            environment: format!("SovEmu__Appearance__Background={chosen}"),
            chosen,
            from_environment,
        })
    }
}

#[derive(Default)]
pub(super) struct AppearanceMutation;

#[Object]
impl AppearanceMutation {
    /// Admins: the background for everyone: a background's id, `random` or `none`. `CONFLICT`
    /// while `SovEmu__Appearance__Background` sets it; `NOT_FOUND` for a background that is not there.
    async fn set_background(&self, ctx: &Context<'_>, id: String) -> Result<bool> {
        let me = admin(ctx).await?;
        sovemu_settings::appearance::choose(&state(ctx).settings, id.trim()).await.api()?;
        let entry = Entry::new(Kind::SettingsChanged).about("Background").detail(id.trim());
        record(ctx, &me, entry);
        Ok(true)
    }
}
