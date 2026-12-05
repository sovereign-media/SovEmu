//! `sovemu-server`: the SovEmu web client, its API, the ROM library and game sessions.
//!
//! One process serves the web client's static build and `/api/*` on one port. Each game runs in
//! its own `sovemu-worker session` process (see [`workers`]), which streams to the browser over
//! WebRTC on a UDP port of its own.

mod assets;
#[cfg(test)]
mod http_tests;
mod media;
mod ops;
#[cfg(test)]
mod query_plans;

use std::path::PathBuf;
use std::sync::Arc;

use anyhow::{Context, Result};
use axum::Router;
use axum::extract::Request;
use axum::http::HeaderValue;
use axum::http::header::{self, CACHE_CONTROL};
use axum::middleware::{self, Next};
use axum::response::Response;
use axum::routing::get;
use sovemu_catalog::{Catalog, metadata, releases};
use sovemu_library::{bios, cache};
use sovemu_ops::{Ops, activity, backup, logs, telemetry};
use sovemu_play::{Play, decode_times, failures, play_stats, port_mapping, relay};
use sovemu_sessions::{encoders, gpu, workers};
use tower::Layer;
use tower_http::limit::RequestBodyLimitLayer;
use tower_http::services::{ServeDir, ServeFile};
use tower_http::set_header::SetResponseHeaderLayer;

use sovemu_sessions::workers::{WorkerConfig, Workers};

pub(crate) use sovemu_api::AppState;
pub(crate) use sovemu_config::{Config, LibraryMode, structured};

/// The most a GraphQL request may carry. async-graphql reads the body itself, past axum's
/// `DefaultBodyLimit`, so without this anyone, signed in or not, could send one as large as the
/// server's memory. The API takes no uploads; its largest requests are a few kilobytes.
pub(crate) const GRAPHQL_BODY_LIMIT: usize = 1024 * 1024;

pub fn router(state: AppState) -> Router {
    // The API is GraphQL. Files (artwork, videos, save screenshots) are plain HTTP, at URLs
    // the API hands out; so are sign-in (OpenID Connect defines its own routes) and the health
    // probe. Every route runs in a traced `request` span
    // (the web client's static files, the fallback, do not).
    let mut app = Router::new()
        .route(
            "/graphql",
            get(sovemu_api::graphiql)
                .post(sovemu_api::handler)
                .layer(RequestBodyLimitLayer::new(GRAPHQL_BODY_LIMIT)),
        )
        // Files, at the signed URLs the API hands out (assets.rs): no cookie, the signature says
        // whose they are.
        .merge(
            Router::new()
                .route("/media/games/{id}/{kind}", get(media::game_media))
                .route("/media/games/{id}/{kind}/{width}", get(media::game_media_width))
                .route("/media/games/{id}/saves/{slot}", get(media::state_screenshot))
                .route("/media/decorations/{set}/{*path}", get(media::decoration_file))
                .route("/media/backgrounds/{id}", get(media::background_file))
                .route("/media/systems/{id}", get(media::photo_file))
                .route("/media/music/{id}", get(media::track_file))
                .route("/media/ratings/esrb/{file}", get(media::esrb_file))
                .route("/media/backups/{name}", get(media::backup_file))
                .route_layer(middleware::from_fn_with_state(
                    state.clone(),
                    assets::require_signature,
                )),
        )
        .route("/health", get(ops::health))
        .with_state(state.clone())
        // Sign-in: OpenID Connect discovery, `/oauth/…` and the device page (sovemu_identity).
        .merge(state.identity.router())
        .route_layer(middleware::from_fn(ops::trace_request))
        .route_layer(middleware::from_fn_with_state(
            state.clone(),
            sovemu_api::client_ip::remember,
        ));
    // The web client is one page (`index.html`) that routes its screens itself, so every other
    // path is answered with it; its fingerprinted assets are served as files, a missing one 404.
    if let Some(dir) = &state.config.web_dir {
        let page = ServeFile::new(dir.join("index.html"));
        let pages = ServeDir::new(dir).append_index_html_on_directories(true).fallback(page);
        app = app.nest_service("/assets", ServeDir::new(dir.join("assets"))).fallback_service(
            SetResponseHeaderLayer::if_not_present(
                header::CONTENT_SECURITY_POLICY,
                HeaderValue::from_static(WEB_CLIENT_CSP),
            )
            .layer(pages),
        );
    }
    app.layer(middleware::from_fn(cache_headers))
        .layer(middleware::from_fn(ops::security_headers))
        .layer(ops::compression())
}

/// What the web client's pages may load: only this server's own scripts, styles, images, sounds
/// and API, so a script injected into a page could neither run nor send anything elsewhere.
/// Styles may be inline (the UI library sets some), images and sounds `data:` and `blob:`, and
/// workers `blob:` (the frame ticker). No `form-action`: signing in through the browser ends in
/// a redirect to an app's own scheme, which it would block.
const WEB_CLIENT_CSP: &str = "default-src 'self'; script-src 'self'; style-src 'self' 'unsafe-inline'; \
     img-src 'self' data: blob:; media-src 'self' blob:; font-src 'self' data:; connect-src 'self'; \
     worker-src 'self' blob:; object-src 'none'; base-uri 'self'; frame-ancestors 'none'";

/// Vite fingerprints everything under `/assets/`, so those are immutable; the page and the API
/// must always revalidate.
async fn cache_headers(request: Request, next: Next) -> Response {
    let immutable = request.uri().path().starts_with("/assets/");
    let mut response = next.run(request).await;
    let value = if immutable { "public, max-age=31536000, immutable" } else { "no-cache" };
    response.headers_mut().entry(CACHE_CONTROL).or_insert(HeaderValue::from_static(value));
    response
}

/// Where games are played from, which a session's sandbox lets it read: the library (its
/// mirror, and the source it mirrors), the cache of copies, and the disc playlists the server
/// writes.
fn played_from(config: &Config, paths: &sovemu_config::paths::DataPaths) -> Vec<PathBuf> {
    let mut dirs = vec![config.roms_dir.clone(), paths.cache_games(), paths.disc_playlists()];
    dirs.extend(config.source_dir.clone());
    dirs
}

/// Marks the server not dumpable, so its `/proc/<pid>/` entries (its environment, which holds
/// the secrets, its open files, its memory) belong to root: a process without `CAP_SYS_PTRACE`,
/// such as a session's worker running as the same user, can no longer read them. A session's
/// sandbox (`sovemu-worker`'s sandbox.rs) closes the server's files but not these. The server
/// reads its own entries as before, and writes no core dumps (it never needed them).
fn close_proc() {
    #[cfg(target_os = "linux")]
    if let Err(e) =
        rustix::process::set_dumpable_behavior(rustix::process::DumpableBehavior::NotDumpable)
    {
        tracing::warn!(error = %e, "cannot keep sessions from reading the server's /proc entries");
    }
}

/// The workers' cgroups, when `SovEmu__Sessions__Limits__Cgroups` is on and the server's cgroup
/// is delegated to it; logged either way, since without one CPU and thread limits do nothing.
fn worker_cgroups(enabled: bool) -> Option<sovemu_sessions::limits::Cgroups> {
    if !enabled {
        tracing::info!("session cgroups are off: CPU and thread limits are not applied");
        return None;
    }
    match sovemu_sessions::limits::Cgroups::take() {
        Ok(cgroups) => {
            tracing::info!(controllers = ?cgroups.controllers(), "each session gets a cgroup");
            Some(cgroups)
        }
        Err(e) => {
            tracing::info!(
                reason = %e,
                "no session cgroups: memory and open-file limits only, no CPU or thread limits"
            );
            None
        }
    }
}

fn default_worker() -> PathBuf {
    let name = format!("sovemu-worker{}", std::env::consts::EXE_SUFFIX);
    std::env::current_exe()
        .ok()
        .and_then(|exe| exe.parent().map(|dir| dir.join(&name)))
        .filter(|p| p.is_file())
        .unwrap_or_else(|| PathBuf::from(name))
}

include!(concat!(env!("OUT_DIR"), "/builtin_screenscraper.rs"));

/// Keep in step with `KEY` in `build.rs`.
const BUILTIN_KEY: &[u8] = b"SovEmu/ScreenScraper";

/// Undoes `build.rs`'s scrambling.
fn unscramble(bytes: &[u8]) -> String {
    bytes.iter().zip(BUILTIN_KEY.iter().cycle()).map(|(b, k)| (b ^ k) as char).collect()
}

/// SovEmu's own ScreenScraper developer credentials, if this build has them (release images do;
/// see `build.rs`).
fn builtin_screenscraper() -> Option<(String, String)> {
    let (id, password) = (unscramble(BUILTIN_DEVID), unscramble(BUILTIN_DEVPASSWORD));
    (!id.is_empty() && !password.is_empty()).then_some((id, password))
}

/// The ScreenScraper developer credentials to use: the settings when both are set, else the
/// ones this build carries. ScreenScraper answers no request without a pair; they say which
/// program asks, while the user account (`SovEmu__Metadata__ScreenScraper__Username`) says who.
fn screenscraper_developer(
    config: &Config,
    builtin: Option<(String, String)>,
) -> Option<((String, String), &'static str)> {
    match (&config.screenscraper_devid, &config.screenscraper_devpassword) {
        (Some(id), Some(pw)) if !id.is_empty() && !pw.is_empty() => {
            Some(((id.clone(), pw.clone()), "settings"))
        }
        _ => builtin.map(|pair| (pair, "built in")),
    }
}

/// The game-information providers `SovEmu__Metadata__Sources` names, in its order, and a note for
/// each one named but not usable (ScreenScraper without its developer credentials). The library
/// builds them ([`sovemu_library::info::build`]); this only gathers their settings.
fn metadata_providers(
    config: &Config,
    paths: &sovemu_config::paths::DataPaths,
) -> Result<(Vec<metadata::SharedProvider>, Vec<String>)> {
    use sovemu_library::info::{self, screenscraper};
    let screenscraper = screenscraper_developer(config, builtin_screenscraper()).map(
        |((dev_id, dev_password), from)| {
            tracing::info!(developer_credentials = from, "ScreenScraper");
            screenscraper::Settings {
                base: config.screenscraper_url.clone(),
                credentials: screenscraper::Credentials {
                    dev_id,
                    dev_password,
                    user: config
                        .screenscraper_user
                        .clone()
                        .filter(|u| !u.is_empty())
                        .zip(config.screenscraper_password.clone()),
                },
                regions: config.metadata_regions.clone(),
                languages: config.metadata_languages.clone(),
                delay: std::time::Duration::from_millis(config.screenscraper_delay_ms),
                threads: config.screenscraper_threads,
            }
        },
    );
    let (providers, notes) = info::build(info::Sources {
        ids: config.metadata_sources.clone(),
        fbneo_dir: paths.fbneo_dats(),
        screenscraper,
    })
    .map_err(anyhow::Error::msg)?;
    for note in &notes {
        tracing::warn!(note = %note, "game information");
    }
    Ok((providers, notes))
}

/// Draws the built-in artwork that is drawn rather than shipped as files (the `sovemu`
/// decorations) into `dir`, laid out as `<data>/artwork`. Every other built-in file is only ever
/// a file in the built-in folder (`SovEmu.Backend/artwork`, the image's `/opt/sovemu/artwork`).
fn draw_builtin_artwork(dir: &sovemu_library::layout::ArtworkDir) -> std::io::Result<()> {
    sovemu_library::decorations::write_builtin(&dir.decorations())
}

pub async fn build_state(mut config: Config) -> Result<AppState> {
    let paths = config.paths();
    let library = config.library_dir();
    // `SovEmu__Library__Mirror__Systems=` (empty) means all systems, not a system called "".
    config.mirror_systems.retain(|s| !s.trim().is_empty());
    for s in &mut config.mirror_systems {
        *s = s.trim().to_lowercase();
    }
    if config.library_mode == LibraryMode::Mirror {
        config.roms_dir = paths.mirror();
        config.source_dir = Some(library);
    } else {
        config.roms_dir = library;
    }
    std::fs::create_dir_all(&config.data_dir)
        .with_context(|| format!("creating {}", config.data_dir.display()))?;
    std::fs::create_dir_all(&config.roms_dir).ok();
    bios::prepare(&config.bios_dir());
    // A restore replaces the database, so it comes before the database opens.
    if let Some(file) = config.restore_from.as_ref().filter(|p| !p.as_os_str().is_empty()) {
        match backup::restore(&paths, file)? {
            backup::Restored::Done { aside } => tracing::warn!(
                backup = %file.display(),
                replaced = %aside.display(),
                "restored a backup; what it replaced is kept"
            ),
            backup::Restored::Already => tracing::info!(
                backup = %file.display(),
                "this backup was restored already; SovEmu__Backups__RestoreFrom can be removed"
            ),
        }
    }
    let db = sovemu_db::open(&paths.database()).await?;
    // The stored release labels, up to date (a new column starts empty).
    releases::refresh(&db).await?;
    let activity = activity::Activity::new(db.clone());
    let worker_bin =
        config.worker().map(std::path::Path::to_path_buf).unwrap_or_else(default_worker);
    let gpu = gpu::detect(&worker_bin, &config.gpu, &workers::worker_env()).await;
    tracing::info!(summary = %gpu.summary(), "GPU probe");
    // The encoder, run and timed before the server listens: no game starts without it. Timed
    // as a 2D game is encoded (its sizes are the test's): one thread, tuned for screen content.
    let test_settings =
        encoders::TestSettings { video: config.video(), threads: 1, screen_content: true };
    let encoders = encoders::test(&worker_bin, test_settings, &workers::worker_env()).await;
    let sandbox = match config.sandbox {
        true => sovemu_sessions::sandbox::check(&worker_bin, &workers::worker_env()).await,
        false => Err("off".into()),
    };
    sovemu_sessions::sandbox::log(config.sandbox, sandbox);
    tracing::info!(
        took_ms = encoders.took_ms,
        working = encoders.encoders.iter().filter(|e| e.works).count(),
        tried = encoders.encoders.len(),
        summary = %format!("\n{}", encoders.summary()),
        "encoder test"
    );
    let session_failures = Arc::new(failures::Failures::new(config.session_failures));
    // Filled in by the port mapper once the router forwards the session ports.
    let forwarded = workers::ForwardedPorts::default();
    // Told as sessions start and end, and of each worker's log lines.
    let mut observers: Vec<Arc<dyn sovemu_sessions::Observer>> = vec![
        Arc::new(telemetry::SessionMetrics),
        session_failures.clone(),
        Arc::new(activity.clone()),
        Arc::new(play_stats::PlayLog::new(db.clone())),
        Arc::new(decode_times::DecodeTimes::new(db.clone())),
    ];
    if let Some(buffer) = logs::installed() {
        observers.push(buffer);
    }
    let workers = Workers::new(WorkerConfig {
        worker_bin,
        ports: config.udp_ports,
        bind_ip: config.udp_bind,
        advertise_ip: config.advertise_ip,
        advertise_ipv6: config.advertise_ipv6,
        stun_servers: config.stun_urls(),
        forwarded: forwarded.clone(),
        bios_dir: config.bios_dir(),
        idle_timeout_secs: config.idle_timeout,
        video_kbps: config.video_kbps,
        video_min_kbps: config.video_min_kbps,
        video_max_kbps: config.video_max_kbps,
        audio_kbps: config.audio_kbps,
        video: config.video(),
        replay_frames: config.debug_replay_frames.clone(),
        start_timeout: std::time::Duration::from_secs(config.worker_start_timeout),
        stop_timeout: std::time::Duration::from_secs(config.worker_stop_timeout),
        rewind_seconds: config.rewind_seconds,
        rewind_max_mb: config.rewind_max_mb,
        fast_forward: config.fast_forward,
        keyframe_interval: config.keyframe_interval,
        drop_video_percent: config.debug_drop_video_percent,
        delay_video_ms: config.debug_delay_video_ms,
        drop_video_burst_ms: config.debug_drop_video_burst_ms,
        limit_video_kbps: config.debug_limit_video_kbps,
        jitter_video_ms: config.debug_jitter_video_ms,
        dropout_keyframe_ms: config.dropout_keyframe_ms,
        probe_ms: config.probe_ms,
        probe_lan_ms: config.probe_lan_ms,
        input_lapse_ms: config.input_lapse_ms,
        udp_dscp: config.udp_dscp,
        health_interval_secs: config.session_health_secs,
        gpu: gpu.worker_arg.clone(),
        log_format: config.log_format.as_arg(),
        observer: Arc::new(sovemu_sessions::Observers(observers)),
        cgroups: worker_cgroups(config.limit_cgroups),
        sandbox: config.sandbox,
        sandbox_read: played_from(&config, &paths),
    });
    let cache_dir = paths.cache_games();
    let cache_bytes = match config.library_mode {
        LibraryMode::Cache => config.cache_gb.unwrap_or(20).saturating_mul(1 << 30),
        _ => 0,
    };
    match config.library_mode {
        LibraryMode::Direct => {
            tracing::info!(path = %config.roms_dir.display(), "library played directly")
        }
        LibraryMode::Cache => tracing::info!(
            path = %config.roms_dir.display(),
            bytes = cache_bytes,
            cache = %cache_dir.display(),
            "library cached"
        ),
        LibraryMode::Mirror => tracing::info!(
            source = %config.source_dir.as_deref().unwrap_or(&config.roms_dir).display(),
            path = %config.roms_dir.display(),
            "library mirrored"
        ),
    }
    let (providers, setup_notes) = metadata_providers(&config, &paths)?;
    let metadata = metadata::Metadata::new(
        &paths,
        providers,
        setup_notes,
        config.artwork_downloads,
        config.artwork_max_px,
        config.artwork_webp_quality,
        config.metadata_videos,
    );
    // The drawn decorations, into the cache, when no built-in folder is set (a server run from a
    // checkout): the image draws them into its own at build. The built-in folder is only read.
    let builtin = config.builtin_artwork();
    if config.artwork_builtin.is_none()
        && let Err(e) = draw_builtin_artwork(&paths.drawn_artwork())
    {
        tracing::warn!(error = %e, "drawing the built-in decorations");
    }
    if !builtin.music().is_dir() {
        tracing::warn!(
            folder = %builtin.root().display(),
            "the built-in artwork folder has no music: set SovEmu__Paths__BuiltInArtwork"
        );
    }
    let clients = client_ids(&config.data_dir)?;
    let asset_key = sovemu_assets::load_key(config.asset_key.as_deref(), &config.data_dir)?;
    let assets = Arc::new(sovemu_assets::AssetSigner::new(asset_key, config.asset_url_hours));
    let token_secret = sovemu_assets::load_secret(
        config.token_key.as_deref(),
        &config.data_dir,
        "tokenSigningKey",
        "token signing key",
    )?;
    let identity = sovemu_identity::Identity::new(
        db.clone(),
        sovemu_identity::Config {
            public_urls: config.public_urls(),
            clients,
            token_secret,
            access_token_minutes: config.access_token_minutes,
            session_days: config.session_days,
            secure_cookies: config.secure_cookies,
            password_sign_in: config.password_sign_in,
            max_failures: config.login_max_failures,
            max_failures_per_ip: config.login_max_failures_per_ip,
            lockout: std::time::Duration::from_secs(config.login_lockout_minutes * 60),
            refresh_retry: std::time::Duration::from_secs(config.refresh_retry_seconds),
            observer: Arc::new(activity.clone()),
        },
    )
    .await?;
    reconcile_users(&identity, &config).await?;
    let jobs = sovemu_jobs::Jobs::new(db.clone()).await?;
    let host = tokio::task::spawn_blocking(sovemu_ops::resources::host::read_system).await?;
    tracing::info!(
        cpu = host.cpu_model.as_deref().unwrap_or("unknown"),
        cpus = host.usable_cpus,
        memory_bytes = host.memory_bytes.unwrap_or_default(),
        features = %host.features.join(","),
        "host"
    );
    let resources =
        Arc::new(sovemu_ops::resources::Monitor::new(host, config.resource_sample_seconds));
    let relay = relay::start(&config).await?;
    if let Some(relay) = &relay {
        relay::tell_sessions(relay, workers.clone());
    }
    let port_mapping = port_mapping::start(&config, relay.as_deref().map(|r| r.port()), forwarded);
    let config = Arc::new(config);
    let gpu = Arc::new(gpu);
    let encoders = Arc::new(encoders);
    let settings =
        sovemu_settings::Settings::new(db.clone(), config.clone(), workers.clone(), gpu.clone());
    let catalog = Catalog::new(
        db.clone(),
        config.clone(),
        metadata,
        gpu.clone(),
        jobs.clone(),
        settings.clone(),
    )
    .await?;
    let play = Play {
        db: db.clone(),
        config: config.clone(),
        workers: workers.clone(),
        cache: cache::Cache::new(cache_dir, cache_bytes),
        gpu: gpu.clone(),
        encoders: encoders.clone(),
        failures: session_failures,
        identity: identity.clone(),
        catalog: catalog.clone(),
        settings: settings.clone(),
    };
    let ops = Ops {
        db: db.clone(),
        config: config.clone(),
        workers: workers.clone(),
        cache: play.cache.clone(),
        identity: identity.clone(),
        jobs: jobs.clone(),
        catalog: catalog.clone(),
        play: play.clone(),
        resources,
        storage: Arc::default(),
        client_events: Arc::default(),
        activity,
        relay: relay.clone(),
    };
    Ok(AppState {
        db,
        config,
        workers,
        gpu,
        encoders,
        schema: sovemu_api::schema(),
        assets,
        identity,
        jobs,
        settings,
        catalog,
        play,
        ops,
        started_at: sovemu_db::now_unix() as f64,
        logs: logs::installed(),
        relay,
        port_mapping,
    })
}

/// Brings the accounts in line with the environment: the admin and every declared user exist
/// with their declared passwords, and with `SovEmu__Users__Prune` nobody else does.
/// The OAuth clients' ids, per install, kept in `server.json` (never a setting: the apps learn
/// them from `bootstrapConfig`), generated on first run.
fn client_ids(data_dir: &std::path::Path) -> Result<sovemu_identity::ClientIds> {
    Ok(sovemu_identity::ClientIds {
        web: sovemu_assets::load_id(data_dir, "webClientId", "web client id")?,
        device: sovemu_assets::load_id(data_dir, "deviceClientId", "device client id")?,
        mobile: sovemu_assets::load_id(data_dir, "mobileClientId", "mobile client id")?,
    })
}

async fn reconcile_users(identity: &sovemu_identity::Identity, config: &Config) -> Result<()> {
    if let (Some(user), Some(password)) = (&config.admin_username, &config.admin_password) {
        identity.ensure_user(user, password, sovemu_identity::Role::Admin).await?;
    }
    for user in &config.users {
        identity.ensure_user(&user.username, &user.password, user.role).await?;
    }
    let declared = sovemu_api::auth::declared_usernames(config);
    if config.users_prune {
        if declared.is_empty() {
            anyhow::bail!(
                "SovEmu__Users__Prune is set but no users are declared: that would delete everyone"
            );
        }
        identity.prune_users(&declared).await?;
    }
    Ok(())
}

/// One change to the environment ([`environment_changes`]).
#[derive(Debug, PartialEq, Eq)]
enum EnvChange {
    Set(String, String),
    Remove(String),
}

/// How the environment becomes what the options read, as .NET reads its configuration:
/// - a setting in any letter case is renamed to its own spelling (`SOVEMU__HTTP__LISTEN`);
/// - a list setting's entries, one per index (`SovEmu__Network__TrustedProxyNetwork__0`, `__1`),
///   are joined into the setting, in index order (a single plain value still works);
/// - an empty setting is unset, as are the NAS mount's credentials (`SOVEMU_NAS_*`): the
///   repository's compose files no longer use them, but an older `.env` that has them still
///   reaches the container through `env_file`, and its password must not stay in the server's
///   environment.
///
/// `known` are the options' variables; `lists` those that take several values.
fn environment_changes(
    known: &[String],
    lists: &[String],
    vars: &[(String, String)],
) -> Vec<EnvChange> {
    let find =
        |name: &str, among: &[String]| among.iter().find(|k| k.eq_ignore_ascii_case(name)).cloned();
    let mut changes = Vec::new();
    let mut entries: std::collections::BTreeMap<String, Vec<(u32, String)>> = Default::default();
    for (name, value) in vars {
        if name.starts_with("SOVEMU_NAS_") {
            changes.push(EnvChange::Remove(name.clone()));
            continue;
        }
        if !name.get(..8).is_some_and(|p| p.eq_ignore_ascii_case("SovEmu__")) {
            continue;
        }
        if value.is_empty() {
            changes.push(EnvChange::Remove(name.clone()));
            continue;
        }
        if let Some(own) = find(name, known) {
            if own != *name {
                changes.push(EnvChange::Remove(name.clone()));
                changes.push(EnvChange::Set(own, value.clone()));
            }
            continue;
        }
        if let Some((list, index)) = name.rsplit_once("__")
            && let Ok(index) = index.parse::<u32>()
            && let Some(own) = find(list, lists)
        {
            entries.entry(own).or_default().push((index, value.clone()));
            changes.push(EnvChange::Remove(name.clone()));
        }
    }
    for (list, mut values) in entries {
        values.sort();
        let joined = values.into_iter().map(|(_, v)| v).collect::<Vec<_>>().join(",");
        changes.push(EnvChange::Set(list, joined));
    }
    changes
}

/// Puts the environment as the options read it ([`environment_changes`]).
fn normalize_environment() {
    use clap::CommandFactory;
    let command = Config::command();
    let env_of = |a: &clap::Arg| a.get_env().and_then(|e| e.to_str()).map(str::to_owned);
    let known: Vec<String> = command.get_arguments().filter_map(env_of).collect();
    let lists: Vec<String> = command
        .get_arguments()
        .filter(|a| a.get_value_delimiter() == Some(','))
        .filter_map(env_of)
        .collect();
    let vars: Vec<(String, String)> = std::env::vars_os()
        .filter_map(|(k, v)| Some((k.into_string().ok()?, v.into_string().ok()?)))
        .collect();
    for change in environment_changes(&known, &lists, &vars) {
        match change {
            // SAFETY: called first thing in `main`, before the runtime or any other thread
            // exists, so nothing can be reading the environment concurrently.
            EnvChange::Set(k, v) => unsafe { std::env::set_var(k, v) },
            // SAFETY: as above.
            EnvChange::Remove(k) => unsafe { std::env::remove_var(k) },
        }
    }
}

/// Ctrl-C, or SIGTERM: what `docker stop` and Kubernetes send. Either way the server stops
/// every worker properly afterwards, so players' saves are written.
async fn shutdown_signal() {
    #[cfg(unix)]
    {
        let mut term =
            tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate()).ok();
        let term = async {
            match term.as_mut() {
                Some(t) => {
                    t.recv().await;
                }
                None => std::future::pending().await,
            }
        };
        tokio::select! {
            _ = tokio::signal::ctrl_c() => {}
            () = term => {}
        }
    }
    #[cfg(not(unix))]
    let _ = tokio::signal::ctrl_c().await;
    tracing::info!("shutting down: stopping game sessions");
}

/// How long shutdown waits for cancelled jobs to record it. A cancelled job stops at its next
/// await, so this is a bound, not a wait anyone tunes.
const JOBS_SHUTDOWN_GRACE: std::time::Duration = std::time::Duration::from_secs(5);

fn main() -> Result<()> {
    sovemu_ops::about::started();
    normalize_environment();
    // `--version` names the release the image was published as (build.json), else the crate's.
    let config =
        Config::parse_as_version(sovemu_ops::about::stamp().version(), std::env::args_os());
    if let Some(dir) = &config.write_artwork {
        let art = sovemu_library::layout::ArtworkDir::new(dir);
        draw_builtin_artwork(&art).with_context(|| format!("writing {}", dir.display()))?;
        println!("built-in decorations: {}", art.decorations().display());
        return Ok(());
    }
    if config.health_check {
        return ops::check_health(config.http);
    }
    let buffer = logs::install(config.log_buffer_lines);
    let telemetry = telemetry::init(config.log_format, config.otel_endpoint.as_deref(), buffer)?;
    close_proc();
    let result =
        tokio::runtime::Builder::new_multi_thread().enable_all().build()?.block_on(run(config));
    // Outside the runtime: the exporters' HTTP client blocks while it flushes.
    telemetry.shutdown();
    result
}

async fn run(mut config: Config) -> Result<()> {
    config.clear_empty_secrets();
    let vars: Vec<(String, String)> = std::env::vars().collect();
    config.given.keep_environment(&vars);
    config.users = structured::users(&vars)?;
    config.systems = structured::systems(&vars)?;
    config.controllers = structured::controllers(&vars)?;
    config.collections = structured::collections(&vars)?;
    let addr = config.http;
    let state = build_state(config).await?;
    tracing::info!(summary = %state.config.summary(), "configuration");
    let _gauges = telemetry::observe(&state.ops);
    // The sources' accounts (level, limits), for the Library page before the first lookup.
    let metadata = state.catalog.metadata.clone();
    tokio::spawn(async move { metadata.check_accounts().await });
    // Scans the library in the background: a network library can take minutes, and the last
    // scan's games are already in the database meanwhile.
    sovemu_ops::schedule::spawn(&state.ops);
    let (workers, jobs) = (state.workers.clone(), state.jobs.clone());
    let port_mapping = state.port_mapping.clone();
    if state.config.web_dir.is_none() {
        tracing::warn!("no --web-dir: serving the API only");
    }

    let listener =
        tokio::net::TcpListener::bind(addr).await.with_context(|| format!("binding {addr}"))?;
    let local = listener.local_addr()?;
    println!("http={local}");
    tracing::info!(url = %format!("http://{local}/"), "SovEmu listening");
    // With each connection's address, for `client_ip` (sign-in throttling, request spans).
    let app = router(state).into_make_service_with_connect_info::<std::net::SocketAddr>();
    axum::serve(listener, app).with_graceful_shutdown(shutdown_signal()).await?;
    // Both at once: the workers write their players' saves while the jobs record that they
    // were cancelled.
    // And the router's port forwards are taken back.
    tokio::join!(workers.stop_all(), jobs.shutdown(JOBS_SHUTDOWN_GRACE), async {
        if let Some(mapper) = &port_mapping {
            mapper.stop().await;
        }
    });
    Ok(())
}

#[cfg(test)]
mod tests {
    use clap::Parser;

    use super::*;

    #[test]
    fn metadata_sources_are_built_in_order() {
        let paths =
            sovemu_config::paths::DataPaths::new(std::env::temp_dir().join("sovemu-sources"));
        let ids = |args: &[&str]| {
            let config = Config::parse_from(["sovemu-server"].iter().chain(args));
            let (providers, notes) = metadata_providers(&config, &paths).unwrap();
            (providers.iter().map(|p| p.id()).collect::<Vec<_>>(), notes.len())
        };
        assert_eq!(ids(&[]), (vec!["fbneo"], 1), "ScreenScraper needs credentials: a note");
        let creds = ["--screenscraper-devid", "d", "--screenscraper-devpassword", "p"];
        assert_eq!(ids(&creds), (vec!["fbneo", "screenscraper"], 0));
        let reversed = [&creds[..], &["--metadata-sources", "screenscraper,fbneo"]].concat();
        assert_eq!(ids(&reversed), (vec!["screenscraper", "fbneo"], 0));
        let config = Config::parse_from(["sovemu-server", "--metadata-sources", "launchbox"]);
        let err = metadata_providers(&config, &paths).err().unwrap().to_string();
        assert!(err.contains("launchbox") && err.contains("screenscraper"), "{err}");
    }

    #[test]
    fn developer_credentials_come_from_settings_else_the_build() {
        let builtin = Some(("sovemu".to_owned(), "secret".to_owned()));
        let none = Config::parse_from(["sovemu-server"]);
        assert_eq!(screenscraper_developer(&none, None), None);
        assert_eq!(
            screenscraper_developer(&none, builtin.clone()),
            Some((("sovemu".into(), "secret".into()), "built in"))
        );
        let own = Config::parse_from([
            "sovemu-server",
            "--screenscraper-devid",
            "mine",
            "--screenscraper-devpassword",
            "pw",
        ]);
        assert_eq!(
            screenscraper_developer(&own, builtin.clone()),
            Some((("mine".into(), "pw".into()), "settings")),
            "the settings win"
        );
        // Half a pair is not a pair: the build's are used.
        let half = Config::parse_from(["sovemu-server", "--screenscraper-devid", "mine"]);
        assert_eq!(screenscraper_developer(&half, builtin).unwrap().1, "built in");
    }

    #[test]
    fn built_in_credentials_unscramble() {
        let scrambled: Vec<u8> =
            "dev-42".bytes().zip(BUILTIN_KEY.iter().cycle()).map(|(b, k)| b ^ k).collect();
        assert_ne!(scrambled, b"dev-42", "not stored as they are");
        assert_eq!(unscramble(&scrambled), "dev-42");
        assert_eq!(unscramble(&[]), "");
    }

    #[tokio::test]
    async fn the_thread_cap_reaches_screenscraper() {
        // An account that may have four requests open; the setting allows two.
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        let app = axum::Router::new().route(
            "/ssuserInfos.php",
            axum::routing::get(|| async {
                "<Data><ssuser><niveau>1</niveau><maxthreads>4</maxthreads>\
                 <requeststoday>0</requeststoday></ssuser></Data>"
            }),
        );
        tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        let paths =
            sovemu_config::paths::DataPaths::new(std::env::temp_dir().join("sovemu-threads"));
        let config = Config::parse_from([
            "sovemu-server",
            "--screenscraper-devid",
            "d",
            "--screenscraper-devpassword",
            "p",
            "--screenscraper-url",
            &base,
            "--screenscraper-threads",
            "2",
            // ssuserInfos.php is only asked with a user account.
            "--screenscraper-user",
            "u",
            "--screenscraper-password",
            "p",
        ]);
        let (providers, _) = metadata_providers(&config, &paths).unwrap();
        let ss = providers.iter().find(|p| p.id() == "screenscraper").unwrap();
        ss.prepare().await.unwrap();
        assert_eq!(ss.account().unwrap().threads, Some(4));
        assert_eq!(ss.threads(), 2, "capped by SovEmu__Metadata__ScreenScraper__Threads");
    }

    #[test]
    fn the_environment_is_read_as_dotnet_reads_its_configuration() {
        let known: Vec<String> = ["SovEmu__Http__Listen", "SovEmu__Network__TrustedProxyNetwork"]
            .map(String::from)
            .to_vec();
        let lists = vec!["SovEmu__Network__TrustedProxyNetwork".to_owned()];
        let vars: Vec<(String, String)> = [
            ("SOVEMU__HTTP__LISTEN", "0.0.0.0:9000"),
            ("SovEmu__Network__TrustedProxyNetwork__1", "10.1.0.0/16"),
            ("sovemu__network__trustedproxynetwork__0", "10.0.0.0/8"),
            ("SovEmu__Metadata__Videos", ""),
            ("SovEmu__Users__0__Username", "kid"),
            ("SOVEMU_NAS_PASSWORD", "hunter2"),
            ("HOME", "/sov-data"),
        ]
        .map(|(k, v)| (k.to_owned(), v.to_owned()))
        .to_vec();
        let changes = environment_changes(&known, &lists, &vars);
        let set = |k: &str, v: &str| EnvChange::Set(k.to_owned(), v.to_owned());
        let removed = |k: &str| EnvChange::Remove(k.to_owned());
        for expected in [
            removed("SOVEMU__HTTP__LISTEN"),
            set("SovEmu__Http__Listen", "0.0.0.0:9000"),
            set("SovEmu__Network__TrustedProxyNetwork", "10.0.0.0/8,10.1.0.0/16"),
            removed("SovEmu__Metadata__Videos"),
            removed("SOVEMU_NAS_PASSWORD"),
        ] {
            assert!(changes.contains(&expected), "{expected:?} in {changes:?}");
        }
        for untouched in ["SovEmu__Users__0__Username", "HOME"] {
            assert!(!changes.iter().any(
                |c| matches!(c, EnvChange::Remove(k) | EnvChange::Set(k, _) if k == untouched)
            ));
        }
    }

    /// The checked-in schema, which the clients build against, matches the server's. Regenerate
    /// it with `UPDATE_SCHEMA=1 cargo test -p sovemu-server schema_file`.
    #[test]
    fn schema_file_is_current() {
        let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("schema.graphql");
        let sdl = sovemu_api::schema().sdl();
        if std::env::var_os("UPDATE_SCHEMA").is_some() {
            std::fs::write(&path, &sdl).unwrap();
        }
        let current = std::fs::read_to_string(&path).unwrap_or_default();
        assert!(
            current == sdl,
            "schema.graphql is out of date: run UPDATE_SCHEMA=1 cargo test -p sovemu-server schema_file"
        );
    }
}
