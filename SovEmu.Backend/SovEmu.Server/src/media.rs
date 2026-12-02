//! The `/media/…` routes: the files the API hands out signed URLs to (`assets.rs` checks the
//! signature before any of these runs). Each area finds the file; this module serves it.

use axum::extract::{Path, Request, State};
use axum::http::header::{CACHE_CONTROL, CONTENT_TYPE};
use axum::response::{IntoResponse, Response};
use sovemu_settings::appearance::Image;

use crate::assets::SignedUser;
use sovemu_api::AppState;
use sovemu_api::error::{ApiError, ApiResult};

/// An image of the appearance's, for a signed URL.
async fn serve_image(image: Option<Image>, what: &str) -> ApiResult<Response> {
    let image = image.ok_or_else(|| ApiError::not_found(what))?;
    let bytes = image.bytes().await.map_err(|_| ApiError::not_found(what))?;
    // They change only when the admin's folders do; let clients keep them a day.
    Ok((
        [(CONTENT_TYPE, image.content_type()), (CACHE_CONTROL, "private, max-age=86400")],
        bytes.into_owned(),
    )
        .into_response())
}

/// `/media/backgrounds/{id}`.
pub(crate) async fn background_file(
    State(state): State<AppState>,
    _user: SignedUser,
    Path(id): Path<String>,
) -> ApiResult<Response> {
    serve_image(state.settings.appearance().background(&id).cloned(), "background").await
}

/// `/media/systems/{id}`.
pub(crate) async fn photo_file(
    State(state): State<AppState>,
    _user: SignedUser,
    Path(id): Path<String>,
) -> ApiResult<Response> {
    serve_image(state.settings.appearance().photo(&id).cloned(), "photo").await
}

/// `/media/music/{id}`: a track, with range support.
pub(crate) async fn track_file(
    State(state): State<AppState>,
    _user: SignedUser,
    Path(id): Path<String>,
    request: Request,
) -> ApiResult<Response> {
    let track = state.settings.appearance().music.iter().find(|t| t.id == id).cloned();
    let track = track.ok_or_else(|| ApiError::not_found("track"))?;
    serve_media(track.path, request).await
}
pub(crate) async fn state_screenshot(
    State(state): State<AppState>,
    SignedUser(user_id): SignedUser,
    Path((id, slot)): Path<(i64, u32)>,
) -> ApiResult<Response> {
    use axum::response::IntoResponse;
    let game = sovemu_catalog::games::fetch_game(&state.catalog, user_id, id).await?;
    let (_, dir) = sovemu_play::sessions::save_dirs(&state.play, user_id, &game);
    let bytes = tokio::fs::read(dir.join(format!("slot{slot}.png")))
        .await
        .map_err(|_| ApiError::not_found("screenshot"))?;
    Ok(([(axum::http::header::CONTENT_TYPE, "image/png")], bytes).into_response())
}

/// A decoration's image (`/media/decorations/<set>/<path>`, the signed URL `Game.decoration`
/// hands out). Only files the decoration folders list are served, so the path cannot leave them.
pub(crate) async fn decoration_file(
    State(state): State<AppState>,
    SignedUser(_user): SignedUser,
    Path((set, path)): Path<(String, String)>,
    request: axum::extract::Request,
) -> ApiResult<Response> {
    use axum::response::IntoResponse;
    use tower::ServiceExt;
    let decorations = state.catalog.decorations();
    let file = decorations
        .file(&set, &path)
        .filter(|_| path.ends_with(".png"))
        .ok_or_else(|| ApiError::not_found("decoration"))?
        .to_owned();
    let mut response = tower_http::services::ServeFile::new(file)
        .oneshot(request)
        .await
        .map_err(ApiError::internal)?
        .into_response();
    // Decorations change only when a folder's files do; let browsers keep them a day.
    response.headers_mut().insert(
        axum::http::header::CACHE_CONTROL,
        axum::http::HeaderValue::from_static("private, max-age=86400"),
    );
    Ok(response)
}

/// An ESRB rating's icon (`/media/ratings/esrb/<rating>.png`, the signed URL `Game.esrbBadgeUrl`
/// hands out): the data folder's, else the built-in one.
pub(crate) async fn esrb_file(
    State(state): State<AppState>,
    SignedUser(_user): SignedUser,
    Path(file): Path<String>,
    request: axum::extract::Request,
) -> ApiResult<Response> {
    let rating = sovemu_library::info::Esrb::ALL
        .into_iter()
        .find(|r| file == format!("{}.png", r.file_stem()))
        .ok_or_else(|| ApiError::not_found("rating"))?;
    let path = sovemu_library::layout::esrb_file(&state.config.artwork_dirs(), rating)
        .ok_or_else(|| ApiError::not_found("rating"))?;
    serve_media(path, request).await
}

/// Serves `file`, with range support (so browsers can stream a video), kept a day by browsers:
/// artwork changes only on a rescrape.
pub(crate) async fn serve_media(
    file: std::path::PathBuf,
    request: axum::extract::Request,
) -> ApiResult<Response> {
    use axum::response::IntoResponse;
    use tower::ServiceExt;
    let mut response = tower_http::services::ServeFile::new(file)
        .oneshot(request)
        .await
        .map_err(ApiError::internal)?
        .into_response();
    response.headers_mut().insert(
        axum::http::header::CACHE_CONTROL,
        axum::http::HeaderValue::from_static("private, max-age=86400"),
    );
    Ok(response)
}

/// A game's artwork or video (`image`, `thumb`, `marquee`, `video`) as it is.
pub(crate) async fn game_media(
    State(state): State<AppState>,
    SignedUser(user_id): SignedUser,
    Path((id, kind)): Path<(i64, String)>,
    request: axum::extract::Request,
) -> ApiResult<Response> {
    let file = sovemu_catalog::games::media_file(&state.catalog, user_id, id, &kind).await?;
    serve_media(file, request).await
}

/// Copies being made at once: resizing is CPU work, so no more than the machine has cores.
fn copy_slots() -> &'static tokio::sync::Semaphore {
    static SLOTS: std::sync::OnceLock<tokio::sync::Semaphore> = std::sync::OnceLock::new();
    SLOTS.get_or_init(|| {
        tokio::sync::Semaphore::new(std::thread::available_parallelism().map_or(2, |n| n.get()))
    })
}

/// A game's artwork at a width (`/media/games/{id}/{kind}/w{width}`): a lossy WebP copy at most
/// that wide, made from the original the first time it is asked for and kept
/// (`<data>/cache/artwork`), made again once the original is newer. Only widths on the
/// grid are made (`sovemu_library::artwork::on_grid`); the width is in the signed path, so only
/// widths the API handed out reach here. A picture that cannot be read is served as it is.
pub(crate) async fn game_media_width(
    State(state): State<AppState>,
    SignedUser(user_id): SignedUser,
    Path((id, kind, width)): Path<(i64, String, String)>,
    request: axum::extract::Request,
) -> ApiResult<Response> {
    let width: u32 = width
        .strip_prefix('w')
        .and_then(|w| w.parse().ok())
        .filter(|w| sovemu_library::artwork::on_grid(*w))
        .ok_or_else(|| ApiError::not_found("media"))?;
    if kind == "video" {
        return Err(ApiError::not_found("media"));
    }
    let original = sovemu_catalog::games::media_file(&state.catalog, user_id, id, &kind).await?;
    let copy =
        state.config.paths().artwork_widths().join(format!("games/{id}/{kind}/w{width}.webp"));
    let made = {
        let _slot = copy_slots().acquire().await.map_err(ApiError::internal)?;
        let (src, dst) = (original.clone(), copy.clone());
        let quality = state.config.artwork_webp_quality as f32;
        tokio::task::spawn_blocking(move || {
            sovemu_library::artwork::webp_copy(&src, &dst, width, quality)
        })
        .await
        .map_err(ApiError::internal)?
    };
    match made {
        Ok(()) => serve_media(copy, request).await,
        Err(e) => {
            tracing::warn!(game_id = id, kind = %kind, width, error = %e, "cannot make an artwork copy");
            serve_media(original, request).await
        }
    }
}

/// A backup, for an admin only (`/media/backups/<name>`, the signed URL `backups` hands out):
/// it holds every account's password hash and the signing keys.
pub(crate) async fn backup_file(
    axum::extract::State(state): axum::extract::State<AppState>,
    SignedUser(user_id): SignedUser,
    axum::extract::Path(name): axum::extract::Path<String>,
    request: axum::extract::Request,
) -> ApiResult<Response> {
    use axum::http::{HeaderValue, header};
    use axum::response::IntoResponse;
    use tower::ServiceExt;
    let admin = state.identity.user(user_id).await.map_err(ApiError::internal)?;
    if !admin.is_some_and(|u| u.role == sovemu_identity::Role::Admin) {
        return Err(ApiError::forbidden());
    }
    let file = sovemu_ops::backup::find(&state.config.backup_dir(), &name)
        .ok_or_else(|| ApiError::not_found("backup"))?;
    let mut response = tower_http::services::ServeFile::new(file)
        .oneshot(request)
        .await
        .map_err(ApiError::internal)?
        .into_response();
    let headers = response.headers_mut();
    headers.insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    if let Ok(v) = HeaderValue::from_str(&format!("attachment; filename=\"{name}\"")) {
        headers.insert(header::CONTENT_DISPOSITION, v);
    }
    Ok(response)
}
