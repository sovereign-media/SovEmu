//! Playing a game: starting a session for a player (`beginSession`, docs/GAMEPLAY.md) and
//! driving it while it runs (the client's offer, discs, resets, save states, stopping it), and
//! where each player's saves live. The workers themselves are `sovemu_sessions`'.

use std::path::PathBuf;
use std::time::Instant;

use serde::Serialize;
use sovemu_catalog::games::{Game, fetch_game, system_by_id};
use sovemu_identity::User;
use sovemu_library::systems;
use sovemu_protocol::{SdpKind, SessionDescription};
use sovemu_sessions::workers::{Launch, SessionInfo};

use crate::Error;
use crate::Play;
use crate::capabilities::ClientCapabilities;

/// Starts `game_id` for `user` and returns at once (`beginSession`, `docs/GAMEPLAY.md`): the
/// client follows it with `start_progress(start_id)`, which names the session once ready. With
/// `slot`, that save is loaded before the start is reported ready, so a client never connects
/// to a fresh boot of a game it continues. `started` is called with the session once it is.
pub fn begin_session(
    state: &Play,
    user: &User,
    game_id: i64,
    start_id: &str,
    slot: Option<u32>,
    started: impl FnOnce(&SessionInfo) + Send + 'static,
) -> crate::Result<()> {
    if !sovemu_sessions::starts::valid_id(start_id) {
        return Err(Error::bad_request("start_id: 8 to 64 letters, digits, - or _"));
    }
    if let Some(slot) = slot {
        check_slot(slot)?;
    }
    state
        .workers
        .starts
        .begin(start_id, user.id, Instant::now())
        .map_err(|why| Error::too_many_requests(why.to_string()))?;
    let (state, user, start_id) = (state.clone(), user.clone(), start_id.to_owned());
    tokio::spawn(async move {
        let starts = &state.workers.starts;
        match launch(&state, &user, game_id, Some(start_id.clone())).await {
            Ok(session) => {
                if let Some(slot) = slot
                    && let Err(e) = load_state(&state, &user, &session.id, slot).await
                {
                    tracing::warn!(session = %session.id, slot, error = %e.message(), "could not continue from a save");
                }
                starts.ready(&start_id, &session.id, Instant::now());
                started(&session);
            }
            Err(e) => starts.finish(&start_id, Some(e.message().to_owned()), Instant::now()),
        }
    });
    Ok(())
}

/// How far the start `start_id` has got (see [`sovemu_sessions::starts`]).
pub fn start_progress(
    state: &Play,
    user: &User,
    start_id: &str,
) -> crate::Result<sovemu_sessions::starts::StartStatus> {
    state
        .workers
        .starts
        .get(start_id, user.id, Instant::now())
        .ok_or_else(|| Error::not_found("start"))
}

async fn launch(
    state: &Play,
    user: &User,
    game_id: i64,
    start_id: Option<String>,
) -> crate::Result<SessionInfo> {
    let state = state.clone();
    let game = fetch_game(&state.catalog, user.id, game_id).await?;
    let system = system_by_id(&state.catalog, &game.system)?;
    let refuse =
        |core: Option<&std::path::Path>, error: Error| refused(&state, user, &game, core, error);
    if system.needs_gpu && state.gpu.mode == sovemu_sessions::gpu::Mode::Off {
        return Err(refuse(
            None,
            Error::unavailable(format!(
                "{} needs 3D rendering, which is unavailable on this server ({})",
                system.name,
                state.gpu.note.as_deref().unwrap_or("SovEmu__Rendering__Gpu")
            )),
        ));
    }
    let core = sovemu_settings::find_core(&state.config, system).ok_or_else(|| {
        refuse(None, Error::unavailable(format!("no core installed for {}", system.name)))
    })?;
    let original = state.config.roms_dir.join(&game.path);
    if !original.is_file() {
        return Err(refuse(
            Some(&core),
            Error::gone("the game file is missing; rescan the library"),
        ));
    }
    let (save_dir, state_dir) = save_dirs(&state, user.id, &game);
    // A multi-disc game plays from an .m3u of its discs, which the core reads and swaps
    // between. Its files are read where they are, as a .cue's tracks are (never cached).
    let discs: Vec<String> = if game.discs > 1 {
        sovemu_catalog::games::disc_paths(&state.catalog, game.id).await?
    } else {
        Vec::new()
    };
    // A local copy when the library is on a slow share and the game has been played before.
    // Otherwise the original: small games are copied for next time straight away, large ones
    // (disc images) only once this session ends, so the copy never competes with the game.
    let cached =
        if discs.is_empty() { state.cache.cached("roms", &game.path, &original) } else { None };
    let large =
        game.size.max(0).unsigned_abs() > state.config.cache_large_game_mb.saturating_mul(1 << 20);
    let rom = match &cached {
        _ if !discs.is_empty() => {
            write_playlist(&state, game.id, &discs).map_err(|e| Error::failed(format!("{e:#}")))?
        }
        Some(copy) => copy.clone(),
        None if large => original.clone(),
        None => state.cache.local_or_fetch("roms", &game.path, &original),
    };
    let after_exit: Option<Box<dyn FnOnce() + Send + Sync>> =
        (discs.is_empty() && cached.is_none() && large).then(|| {
            let (cache, path, original) =
                (state.cache.clone(), game.path.clone(), original.clone());
            Box::new(move || {
                cache.local_or_fetch("roms", &path, &original);
            }) as Box<dyn FnOnce() + Send + Sync>
        });
    let session = state
        .workers
        .start(Launch {
            user_id: user.id,
            game_id: game.id,
            system: game.system.clone(),
            title: game.title.clone(),
            core: core.clone(),
            rom,
            save_dir,
            state_dir,
            patch: sovemu_catalog::patches::effective(&state.catalog, user.id, game.id).await?.map(
                |p| {
                    (
                        state.config.roms_dir.join(&p.path),
                        sovemu_catalog::patches::file_label(&p.name),
                    )
                },
            ),
            variables: sovemu_settings::emulator::for_launch(&state.settings, system).await?,
            run_ahead: sovemu_settings::emulator::run_ahead_for_launch(&state.settings, system)
                .await?,
            prescale: state.config.prescale_for(system),
            video_threads: state.config.video_threads_for(system),
            screen_content: state.config.screen_content_for(system),
            limits: state.config.limits_for(system),
            after_exit,
            start_id,
        })
        .await
        .map_err(|e| {
            let error = Error::unavailable(format!("{e:#}"));
            // A worker that ran reports its own failure (`failures`, as the workers' observer).
            if e.before_worker() { refuse(Some(&core), error) } else { error }
        })?;
    if let Some(declared) = session.take_declared() {
        sovemu_settings::emulator::remember(&state.db, &core, &declared).await;
    }
    let codes = crate::cheats::enabled_codes(&state, user.id, game.id).await?;
    if !codes.is_empty()
        && let Err(e) = session.request(|id| sovemu_ipc::Request::SetCheats { id, codes }).await
    {
        tracing::warn!(error = %format!("{e:#}"), "could not apply cheats");
    }
    sovemu_catalog::games::record_play(&state.catalog, user.id, game.id).await?;
    Ok(session.info())
}

/// Keeps a start the server refused, before any worker ran, for the admin's failures list.
fn refused(
    state: &Play,
    user: &User,
    game: &Game,
    core: Option<&std::path::Path>,
    error: Error,
) -> Error {
    let start = crate::failures::Refused {
        user_id: user.id,
        game_id: game.id,
        title: &game.title,
        system: &game.system,
        core,
    };
    state.failures.refused(start, error.message());
    error
}

/// Writes `<data>/cache/discs/<game>.m3u`, listing a multi-disc game's files (absolute paths,
/// as every disc core reads them), and returns its path.
fn write_playlist(
    state: &Play,
    game_id: i64,
    discs: &[String],
) -> std::io::Result<std::path::PathBuf> {
    let dir = state.config.paths().disc_playlists();
    std::fs::create_dir_all(&dir)?;
    let mut text = String::new();
    for disc in discs {
        text.push_str(&state.config.roms_dir.join(disc).to_string_lossy());
        text.push('\n');
    }
    let path = dir.join(format!("{game_id}.m3u"));
    // Its own temp file per writer: two players starting the same game at once each write
    // theirs, and the last rename wins with the same content.
    let temp = dir.join(format!("{game_id}.m3u.{}.tmp", uuid_like()));
    std::fs::write(&temp, text)?;
    std::fs::rename(&temp, &path)?;
    Ok(path)
}

/// A name unique to this process and moment, for a temp file.
fn uuid_like() -> String {
    static NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let n = NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    format!("{}-{n}", std::process::id())
}

/// Changes a multi-disc game's disc (1-based), as a player swaps discs when the game asks.
pub async fn set_disc(state: &Play, user: &User, id: &str, disc: u32) -> crate::Result<()> {
    let session = owned_session(state, user.id, id)?;
    let count = session.info().discs;
    if disc == 0 || disc > count {
        return Err(Error::bad_request(format!("disc: 1 to {count}")));
    }
    session_request(state, user.id, id, |rid| sovemu_ipc::Request::SetDisc {
        id: rid,
        disc: disc - 1,
    })
    .await?;
    session.set_current_disc(disc);
    Ok(())
}

/// A running session as the admin's sessions page shows it.
#[derive(Debug)]
pub struct ActiveSession {
    pub info: SessionInfo,
    pub user_id: i64,
    /// The player's name; none if the account has gone.
    pub username: Option<String>,
    pub started_at: f64,
    pub live: sovemu_sessions::workers::Live,
}

/// Every running session, oldest first, with what its worker and client last reported.
pub async fn active_sessions(state: &Play) -> crate::Result<Vec<ActiveSession>> {
    let sessions = state.workers.all();
    if sessions.is_empty() {
        return Ok(Vec::new());
    }
    let names = crate::usernames(state).await?;
    Ok(sessions
        .into_iter()
        .map(|s| ActiveSession {
            info: s.info(),
            user_id: s.user_id,
            username: names.get(&s.user_id).cloned(),
            started_at: s.started_at(),
            live: s.live(),
        })
        .collect())
}

pub fn current_session(state: &Play, user: &User) -> Option<SessionInfo> {
    state.workers.for_user(user.id).map(|s| s.info())
}

fn owned_session(
    state: &Play,
    user_id: i64,
    id: &str,
) -> crate::Result<std::sync::Arc<sovemu_sessions::workers::Session>> {
    state
        .workers
        .get(id)
        .filter(|s| s.user_id == user_id)
        .ok_or_else(|| Error::not_found("session"))
}

/// A client's offer for a session: its SDP, what it calls itself, and what it can decode.
#[derive(Debug)]
pub struct Offer {
    pub sdp: String,
    pub client: Option<String>,
    pub capabilities: Option<ClientCapabilities>,
}

/// Answers a client's offer. Its capabilities are checked first and kept against the sign-in
/// that `headers`' token belongs to, so a document the server cannot read stops the offer.
pub async fn offer(
    state: &Play,
    user: &User,
    headers: &http::HeaderMap,
    id: &str,
    offer: Offer,
) -> crate::Result<String> {
    let Offer { sdp, client, capabilities } = offer;
    let session = owned_session(state, user.id, id)?;
    let capabilities =
        capabilities.map(ClientCapabilities::checked).transpose().map_err(Error::bad_request)?;
    // The sign-in the document is kept under: the device its decoder's measurements belong to.
    let mut device = None;
    if let Some(capabilities) = &capabilities {
        device = state.identity.keep_capabilities(headers, &capabilities.to_json()).await?;
        tracing::info!(
            session.id = id,
            client = client.as_deref().unwrap_or_default(),
            decoders = %capabilities.summary(),
            display.width = capabilities.display.width,
            display.height = capabilities.display.height,
            display.refresh_hz = capabilities.display.refresh_hz,
            kept = device.is_some(),
            "client capabilities"
        );
    }
    let measured = match &device {
        Some(device) => crate::decode_times::of(&state.db, device).await?,
        None => Vec::new(),
    };
    let info = session.info();
    let choice = crate::codec::choose(&crate::codec::Inputs {
        test: &state.encoders,
        capabilities: capabilities.as_ref(),
        sdp: &sdp,
        measured: &measured,
        size: (info.width, info.height),
    });
    tracing::info!(
        session.id = id,
        codec = choice.codec.map_or("the setting's", |c| c.name()),
        reason = %choice.reason,
        "video codec chosen"
    );
    let codec = choice.codec.map(|c| c.name().to_owned());
    let answer = session
        .offer(SessionDescription { kind: SdpKind::Offer, sdp }, codec, Some(choice.reason), device)
        .await
        .map_err(|e| Error::bad_request(format!("{e:#}")))?;
    // A name, not a message: one line, and short.
    let client = client
        .map(|c| c.lines().next().unwrap_or_default().chars().take(80).collect::<String>())
        .filter(|c| !c.trim().is_empty());
    session.set_client(client);
    Ok(answer.sdp)
}

pub async fn reset(state: &Play, user: &User, id: &str) -> crate::Result<()> {
    let session = owned_session(state, user.id, id)?;
    session
        .request(|id| sovemu_ipc::Request::Reset { id })
        .await
        .map_err(|e| Error::bad_gateway(format!("{e:#}")))?;
    Ok(())
}

/// Ends a session: the player's own, or, for an admin, anyone's (the Sessions page). Through
/// `Workers::stop`, which asks the worker to write its saves before anything is killed; the
/// player's client sees the game end as after an idle timeout.
/// Ends a session: the player's own, or anyone's for an admin. Whose it was, and its game.
pub async fn stop_session(state: &Play, user: &User, id: &str) -> crate::Result<(i64, String)> {
    let session = if user.is_admin() {
        state.workers.get(id).ok_or_else(|| Error::not_found("session"))?
    } else {
        owned_session(state, user.id, id)?
    };
    if session.user_id != user.id {
        tracing::info!(by = %user.username, player = session.user_id, "session stopped by an admin");
    }
    state.workers.stop(id).await;
    Ok((session.user_id, session.info().title))
}

/// Where a user's saves for a game live: battery saves in
/// `saves/<user>/<system>/<game>.srm`, states in `saves/<user>/<system>/states/<game>/`. A
/// patched game is `<game> [<patch>]`: its saves are its own.
pub fn save_dirs(state: &Play, user_id: i64, game: &Game) -> (PathBuf, PathBuf) {
    let save_dir = state.config.paths().saves(user_id, &game.system);
    let mut stem = std::path::Path::new(&game.path)
        .file_stem()
        .map_or_else(|| game.id.to_string(), |s| s.to_string_lossy().into_owned());
    if let Some(patch) = &game.patch {
        stem = format!("{stem} [{}]", sovemu_catalog::patches::file_label(patch));
    }
    let state_dir = save_dir.join("states").join(stem);
    (save_dir, state_dir)
}

/// The highest save-state slot (slot 0 is the auto state).
const MAX_SLOT: u32 = 9;

#[derive(Debug, Serialize)]
pub struct SaveSlot {
    pub slot: u32,
    /// Unix seconds.
    pub saved_at: u64,
    pub screenshot: bool,
    /// The shape its screenshot is shown at ([`screenshot_aspect`]); `None` without one.
    pub screenshot_aspect: Option<f64>,
}

/// A game's save slots (0 is the auto save), from the files in its state folder.
pub fn slots(state: &Play, user_id: i64, game: &Game) -> Vec<SaveSlot> {
    let (_, dir) = save_dirs(state, user_id, game);
    (0..=MAX_SLOT).filter_map(|slot| slot_in(&dir, &game.system, slot)).collect()
}

/// One save state of the game, if it has been saved (slot 0 is the auto save).
pub fn slot(state: &Play, user_id: i64, game: &Game, slot: u32) -> Option<SaveSlot> {
    let (_, dir) = save_dirs(state, user_id, game);
    slot_in(&dir, &game.system, slot)
}

fn slot_in(dir: &std::path::Path, system: &str, slot: u32) -> Option<SaveSlot> {
    let meta = std::fs::metadata(dir.join(format!("slot{slot}.state"))).ok()?;
    let saved_at = meta.modified().ok()?.duration_since(std::time::UNIX_EPOCH).ok()?.as_secs();
    let png = dir.join(format!("slot{slot}.png"));
    let screenshot = png.is_file();
    let screenshot_aspect = screenshot.then(|| screenshot_aspect(system, &png)).flatten();
    Some(SaveSlot { slot, saved_at, screenshot, screenshot_aspect })
}

/// The shape a save's screenshot is shown at, as the player shows its game: its system's screen
/// ([`System::screen_aspect`]), or for a handheld the picture's own (from its header).
fn screenshot_aspect(system: &str, png: &std::path::Path) -> Option<f64> {
    systems::by_id(system)
        .and_then(|s| s.screen_aspect())
        .or_else(|| sovemu_library::artwork::aspect(png))
}

pub async fn delete_state(state: &Play, user: &User, id: i64, slot: u32) -> crate::Result<()> {
    check_slot(slot)?;
    let game = fetch_game(&state.catalog, user.id, id).await?;
    let (_, dir) = save_dirs(state, user.id, &game);
    let state_file = dir.join(format!("slot{slot}.state"));
    if !state_file.is_file() {
        return Err(Error::not_found("save state"));
    }
    let _ = tokio::fs::remove_file(&state_file).await;
    let _ = tokio::fs::remove_file(dir.join(format!("slot{slot}.png"))).await;
    Ok(())
}

async fn session_request(
    state: &Play,
    user_id: i64,
    id: &str,
    make: impl FnOnce(u64) -> sovemu_ipc::Request,
) -> crate::Result<()> {
    let session = owned_session(state, user_id, id)?;
    session.request(make).await.map_err(|e| Error::bad_request(format!("{e:#}")))?;
    Ok(())
}

/// Slots a player saves to: 1 to [`MAX_SLOT`]. Slot 0 is the auto save, which only the worker
/// writes (as a session ends); a slot above the last is never listed, so a save there is lost.
fn check_save_slot(slot: u32) -> crate::Result<()> {
    if (1..=MAX_SLOT).contains(&slot) {
        Ok(())
    } else {
        Err(Error::bad_request(format!("save slots are 1 to {MAX_SLOT}")))
    }
}

/// Slots a player loads or deletes: the auto save (0) too.
pub fn check_slot(slot: u32) -> crate::Result<()> {
    if slot <= MAX_SLOT {
        Ok(())
    } else {
        Err(Error::bad_request(format!("slots are 0 to {MAX_SLOT}")))
    }
}

pub async fn save_state(state: &Play, user: &User, id: &str, slot: u32) -> crate::Result<()> {
    check_save_slot(slot)?;
    session_request(state, user.id, id, |rid| sovemu_ipc::Request::SaveState { id: rid, slot })
        .await
}

pub async fn load_state(state: &Play, user: &User, id: &str, slot: u32) -> crate::Result<()> {
    check_slot(slot)?;
    session_request(state, user.id, id, |rid| sovemu_ipc::Request::LoadState { id: rid, slot })
        .await
}
