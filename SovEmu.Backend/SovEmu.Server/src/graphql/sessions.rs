//! Game sessions: starting one and following its start, the WebRTC offer, saves and states, and discs.

use super::*;
use crate::activity::{Entry, Kind};

/// A running game: one worker streaming over WebRTC.
pub(super) struct SessionNode(pub(super) sovemu_sessions::workers::SessionInfo);

/// A game that failed: the server refused to start it, it failed to start, or it crashed,
/// errored or had to be killed while playing. The newest the server keeps
/// (`SovEmu__Sessions__FailuresKept`).
#[derive(SimpleObject)]
pub(super) struct SessionFailure {
    /// When it ended (Unix seconds).
    pub(super) at: f64,
    /// Null for an account since deleted.
    pub(super) username: Option<String>,
    pub(super) game_id: i64,
    pub(super) title: String,
    pub(super) system: String,
    /// The core's file name without its extension (`pcsx2_libretro`); null for a start refused
    /// before a core was found.
    pub(super) core: Option<String>,
    /// It had loaded: it failed while playing; else while starting.
    pub(super) while_playing: bool,
    /// `refused` (the server would not start it: no core, a missing file, no 3D rendering, every
    /// port in use), `error`, `crashed` (a signal: in the core, most often), `killed` (it would
    /// not stop, or its start timed out), `over_limit` (it went over its memory or thread limit:
    /// `message` says which) or `exited` (it left while loading without saying why).
    pub(super) reason: String,
    /// What went wrong, in words: why the server refused it, why its start failed, or which
    /// limit it went over; null for any other failure while playing (its last lines say what
    /// there is).
    pub(super) message: Option<String>,
    pub(super) exit_code: Option<i32>,
    pub(super) signal: Option<i32>,
    /// The worker's last log lines (the core's own, most often), oldest first.
    pub(super) last_lines: Vec<String>,
    /// How long it ran, seconds.
    pub(super) ran_seconds: f64,
}

/// A game being played, as the admin's sessions page shows it.
pub(super) struct ActiveSessionNode(pub(super) crate::api::ActiveSession);

#[Object(name = "ActiveSession")]
impl ActiveSessionNode {
    async fn id(&self) -> ID {
        ID::from(&self.0.info.id)
    }
    async fn user_id(&self) -> i64 {
        self.0.user_id
    }
    /// The player; null if the account has been deleted since.
    async fn username(&self) -> Option<&str> {
        self.0.username.as_deref()
    }
    /// The app and device playing it, as the client named itself (null until it connects, or
    /// for a client that predates naming itself).
    async fn client(&self) -> Option<&str> {
        self.0.live.client.as_deref()
    }
    async fn game_id(&self) -> i64 {
        self.0.info.game_id
    }
    async fn title(&self) -> &str {
        &self.0.info.title
    }
    async fn system(&self) -> &str {
        &self.0.info.system
    }
    /// The core's name.
    async fn core(&self) -> &str {
        &self.0.info.core
    }
    /// When it started, as a Unix time in seconds.
    async fn started_at(&self) -> f64 {
        self.0.started_at
    }
    /// A client is streaming it (else it waits, for a client to come back or its idle timeout).
    async fn connected(&self) -> bool {
        self.0.info.connected
    }
    /// Why its client is sent the video codec it is: each codec priced for it (what a frame
    /// takes to encode here and to decode there), cheapest first, or the setting that decided.
    /// Null until a client has offered.
    async fn codec_choice(&self) -> Option<&str> {
        self.0.live.codec_choice.as_deref()
    }
    /// How the stream is made; null until the first frame is encoded.
    async fn pipeline(&self) -> Option<StreamPipeline> {
        self.0.live.pipeline.as_ref().map(StreamPipeline::from)
    }
    /// The worker's last health interval (every 10 s while a client is connected).
    async fn health(&self) -> Option<StreamHealth> {
        self.0.live.health.as_ref().map(StreamHealth::from)
    }
    /// The client's own view of the stream, as it last reported it (once a second while playing).
    async fn client_stats(&self) -> Option<ClientStreamStats> {
        self.0.live.client_stats.as_ref().map(|(s, f, _)| ClientStreamStats::from((s, f)))
    }
}

/// How a session's stream is made: what draws the picture, the video codec and encoder (and
/// any encoder it fell back from), the audio, and run-ahead.
#[derive(SimpleObject)]
pub(super) struct StreamPipeline {
    /// The OpenGL renderer a 3D core draws with; null for a core that draws on the CPU.
    pub(super) renderer: Option<String>,
    /// The renderer is the software one (llvmpipe), not a GPU.
    pub(super) renderer_software: bool,
    /// `vp9`.
    pub(super) video_codec: String,
    /// `libvpx`.
    pub(super) video_encoder: String,
    /// The encoder runs on a GPU.
    pub(super) video_hardware: bool,
    /// Encoders given up before this one, in order, with why.
    pub(super) fallbacks: Vec<EncoderFallback>,
    pub(super) width: i32,
    pub(super) height: i32,
    pub(super) fps: f64,
    /// `opus`.
    pub(super) audio_codec: String,
    /// The core's own sample rate, resampled to 48 kHz.
    pub(super) audio_source_hz: f64,
    pub(super) audio_kbps: i32,
    /// Frames the picture runs ahead of the game (0: off).
    pub(super) run_ahead: i32,
}

impl From<&sovemu_protocol::Pipeline> for StreamPipeline {
    fn from(p: &sovemu_protocol::Pipeline) -> Self {
        Self {
            renderer: p.renderer.clone(),
            renderer_software: p.renderer_software,
            video_codec: p.video.codec.clone(),
            video_encoder: p.video.encoder.clone(),
            video_hardware: p.video.hardware,
            fallbacks: p
                .video
                .fallbacks
                .iter()
                .map(|f| EncoderFallback { encoder: f.encoder.clone(), reason: f.reason.clone() })
                .collect(),
            width: p.video.width as i32,
            height: p.video.height as i32,
            fps: p.video.fps,
            audio_codec: p.audio.codec.clone(),
            audio_source_hz: p.audio.source_hz,
            audio_kbps: p.audio.kbps as i32,
            run_ahead: p.run_ahead as i32,
        }
    }
}

/// An encoder a session gave up, and why.
#[derive(SimpleObject)]
pub(super) struct EncoderFallback {
    pub(super) encoder: String,
    pub(super) reason: String,
}

/// A session's last `session health` interval.
#[derive(SimpleObject)]
pub(super) struct StreamHealth {
    /// Frames shown per second.
    pub(super) fps: f64,
    /// The share of frames that took longer than a frame period, 0 to 1.
    pub(super) overran: f64,
    /// The share of the interval the game was paused (the player's menu open), 0 to 1.
    pub(super) paused: f64,
    pub(super) tick_mean_ms: f64,
    pub(super) encode_mean_ms: f64,
    /// Inside the core, per frame it ran (run-ahead's included).
    pub(super) core_mean_ms: f64,
    /// Reading a GPU frame back, per frame the core ran (0 for cores that draw on the CPU).
    pub(super) readback_mean_ms: f64,
    /// What the encoder produced, and what it aimed for, kbit/s.
    pub(super) video_kbps: f64,
    pub(super) video_kbps_target: i32,
    /// The send-bandwidth estimate, kbit/s.
    pub(super) estimate_kbps: Option<f64>,
    /// In the interval: frames encoded, and of those the ones dropped before they left (the
    /// send queue was full).
    pub(super) encoded: f64,
    pub(super) unsent: f64,
    /// Keyframes sent, keyframes the player asked for (after loss), and asks ignored (a burst
    /// answered with one keyframe).
    pub(super) keyframes: f64,
    pub(super) keyframe_requests: f64,
    pub(super) keyframe_requests_ignored: f64,
    /// Times the player went silent (Wi-Fi, mostly) and was heard again.
    pub(super) dropouts: f64,
    /// The largest frame, bytes.
    pub(super) largest_frame: f64,
}

impl From<&sovemu_ipc::SessionHealth> for StreamHealth {
    fn from(h: &sovemu_ipc::SessionHealth) -> Self {
        Self {
            fps: h.fps,
            overran: h.overran,
            paused: h.paused,
            tick_mean_ms: h.tick_mean_ms,
            encode_mean_ms: h.encode_mean_ms,
            core_mean_ms: h.core_mean_ms,
            readback_mean_ms: h.readback_mean_ms,
            video_kbps: h.video_kbps,
            video_kbps_target: h.video_kbps_target as i32,
            estimate_kbps: h.estimate_kbps.map(|k| k as f64),
            encoded: h.encoded as f64,
            unsent: h.unsent as f64,
            keyframes: h.keyframes as f64,
            keyframe_requests: h.keyframe_requests as f64,
            keyframe_requests_ignored: h.keyframe_requests_ignored as f64,
            dropouts: h.dropouts as f64,
            largest_frame: h.largest_frame as f64,
        }
    }
}

/// What a player's stats panel shows (times in ms, rates in kbit/s); null where the client has
/// no value.
#[derive(SimpleObject)]
pub(super) struct ClientStreamStats {
    /// Button to pixel, as the client estimates it.
    pub(super) estimate_ms: Option<f64>,
    /// Button to frame, as the client measures it (the display's own lag comes on top).
    pub(super) input_to_frame_ms: Option<f64>,
    /// The input round trip, median and 95th percentile.
    pub(super) input_rtt_ms: Option<f64>,
    pub(super) input_rtt_p95_ms: Option<f64>,
    pub(super) net_rtt_ms: Option<f64>,
    pub(super) jitter_ms: Option<f64>,
    pub(super) decode_ms: Option<f64>,
    pub(super) fps: Option<f64>,
    pub(super) kbps: Option<f64>,
    /// Packets lost, and frames dropped (not decoded in time, or not shown), since the stream
    /// began.
    pub(super) packets_lost: Option<f64>,
    pub(super) frames_dropped: Option<f64>,
    /// The picture the player decodes.
    pub(super) width: Option<i32>,
    pub(super) height: Option<i32>,
    /// How the player reaches the worker: `direct`, or through the relay over `relay-udp`,
    /// `relay-tcp` or `relay-tls`.
    pub(super) path: Option<String>,
    /// The player's video decoder.
    pub(super) decoder: Option<String>,
    /// Whether that decoder runs in low-latency mode; null where the client cannot tell.
    pub(super) low_latency_decode: Option<bool>,
}

impl From<(&sovemu_protocol::ClientStats, &sovemu_protocol::ClientFacts)> for ClientStreamStats {
    fn from((s, f): (&sovemu_protocol::ClientStats, &sovemu_protocol::ClientFacts)) -> Self {
        Self {
            estimate_ms: s.estimate_ms,
            input_to_frame_ms: s.input_to_frame_ms,
            input_rtt_ms: s.input_rtt_p50_ms,
            input_rtt_p95_ms: s.input_rtt_p95_ms,
            net_rtt_ms: s.net_rtt_ms,
            jitter_ms: s.jitter_ms,
            decode_ms: s.decode_ms,
            fps: s.fps,
            kbps: s.kbps,
            packets_lost: s.packets_lost.map(|n| n as f64),
            frames_dropped: s.frames_dropped.map(|n| n as f64),
            width: s.width.map(|w| w as i32),
            height: s.height.map(|h| h as i32),
            path: s.path.clone(),
            decoder: f.decoder.clone(),
            low_latency_decode: f.low_latency_decode,
        }
    }
}

#[Object(name = "GameSession")]
impl SessionNode {
    async fn id(&self) -> ID {
        ID::from(&self.0.id)
    }
    async fn game_id(&self) -> i64 {
        self.0.game_id
    }
    async fn system(&self) -> &str {
        &self.0.system
    }
    async fn title(&self) -> &str {
        &self.0.title
    }
    /// The core's name.
    async fn core(&self) -> &str {
        &self.0.core
    }
    async fn width(&self) -> i32 {
        self.0.width as i32
    }
    async fn height(&self) -> i32 {
        self.0.height as i32
    }
    async fn fps(&self) -> f64 {
        self.0.fps
    }
    /// A client is streaming it.
    async fn connected(&self) -> bool {
        self.0.connected
    }
    /// How many discs the game has (1 for most games).
    async fn discs(&self) -> i32 {
        self.0.discs as i32
    }
    /// The disc in the tray, from 1.
    async fn disc(&self) -> i32 {
        self.0.disc as i32
    }
}

/// An `RTCIceServer`.
#[derive(SimpleObject)]
pub(super) struct IceServer {
    pub(super) urls: Vec<String>,
    /// For a TURN server.
    pub(super) username: Option<String>,
    pub(super) credential: Option<String>,
}

impl IceServer {
    /// The ICE servers for this request's player: the STUN servers, then the built-in relay
    /// (TURN) with the player's own credentials, which last a day, when it runs.
    fn for_player(ctx: &Context<'_>, user: &User) -> Vec<Self> {
        let state = state(ctx);
        crate::relay::ice_servers(
            &state.config,
            state.relay.as_deref(),
            user.id,
            request_headers(ctx),
            std::time::SystemTime::now(),
        )
        .iter()
        .map(Self::from_json)
        .collect()
    }

    fn from_json(server: &serde_json::Value) -> Self {
        let urls = match &server["urls"] {
            serde_json::Value::String(url) => vec![url.clone()],
            serde_json::Value::Array(urls) => {
                urls.iter().filter_map(|u| u.as_str().map(str::to_owned)).collect()
            }
            _ => Vec::new(),
        };
        let text = |key: &str| server[key].as_str().map(str::to_owned);
        Self { urls, username: text("username"), credential: text("credential") }
    }
}

/// What a game start is doing.
#[derive(Enum, Clone, Copy, PartialEq, Eq)]
pub(super) enum StartPhase {
    /// Saving and stopping the player's previous session.
    Stopping,
    /// Starting the emulator's process.
    Launching,
    /// Applying the game's patch.
    Patch,
    /// Opening the emulator.
    Core,
    /// Reading the game.
    Content,
    Ready,
    Failed,
}

/// How far a game start has got, for a loading bar.
#[derive(SimpleObject)]
pub(super) struct StartStatus {
    pub(super) phase: StartPhase,
    /// Where the loading bar is, 0 to 1 along the whole start to the first picture
    /// (`docs/GAMEPLAY.md`, "The loading bar"); 0 once failed. A client keeps it from moving back.
    pub(super) fraction: f64,
    /// What the bar says (`Loading the game`), and below it the megabytes read and the seconds
    /// waited, or why the start failed.
    pub(super) label: String,
    pub(super) detail: String,
    /// Bytes read so far in this phase, where known.
    pub(super) read: Option<f64>,
    /// Bytes this phase will read, when known.
    pub(super) total: Option<f64>,
    /// Since the start began.
    pub(super) elapsed_ms: f64,
    /// Since this phase began.
    pub(super) phase_ms: f64,
    pub(super) error: Option<String>,
    /// The game, once `READY`: what to connect to (`sessionOffer`).
    pub(super) session: Option<SessionNode>,
    /// The ICE servers to connect to this game with (`RTCIceServer`s): the STUN servers, then
    /// the built-in relay (TURN) with this player's own credentials, which last a day. In
    /// `beginSession`'s answer, so a client can make its connection ready while the game loads.
    pub(super) ice_servers: Vec<IceServer>,
}

impl From<sovemu_sessions::starts::StartStatus> for StartStatus {
    fn from(s: sovemu_sessions::starts::StartStatus) -> Self {
        use sovemu_sessions::starts::Phase;
        let bar = s.phase.stage().map(|stage| {
            sovemu_protocol::loading::start(stage, s.read, s.total, s.phase_ms, s.elapsed_ms)
        });
        let (fraction, label, detail) = match bar {
            Some(bar) => (bar.fraction, bar.label, bar.detail),
            None => (0.0, "Could not start".to_owned(), s.error.clone().unwrap_or_default()),
        };
        Self {
            fraction,
            label,
            detail,
            phase: match s.phase {
                Phase::Stopping => StartPhase::Stopping,
                Phase::Launching => StartPhase::Launching,
                Phase::Patch => StartPhase::Patch,
                Phase::Core => StartPhase::Core,
                Phase::Content => StartPhase::Content,
                Phase::Ready => StartPhase::Ready,
                Phase::Failed => StartPhase::Failed,
            },
            read: s.read.map(|n| n as f64),
            total: s.total.map(|n| n as f64),
            elapsed_ms: s.elapsed_ms as f64,
            phase_ms: s.phase_ms as f64,
            error: s.error,
            session: None,
            ice_servers: Vec::new(),
        }
    }
}

#[derive(Default)]
pub(super) struct SessionsQuery;

#[Object]
impl SessionsQuery {
    /// This user's running game, if any.
    async fn current_session(&self, ctx: &Context<'_>) -> Result<Option<SessionNode>> {
        let user = user(ctx).await?;
        Ok(crate::api::current_session(state(ctx), &user).map(SessionNode))
    }

    /// How far the start `startId` (given to `beginSession`) has got: poll it every 250 ms
    /// until it is `READY`, with its `session`, or `FAILED`. Kept a minute after it finishes.
    async fn start_progress(&self, ctx: &Context<'_>, start_id: String) -> Result<StartStatus> {
        let user = user(ctx).await?;
        let state = state(ctx);
        let progress = crate::api::start_progress(state, &user, &start_id).api()?;
        let session = progress.session.clone();
        let mut status = StartStatus::from(progress);
        status.session = session.and_then(|id| {
            crate::api::current_session(state, &user).filter(|s| s.id == id).map(SessionNode)
        });
        status.ice_servers = IceServer::for_player(ctx, &user);
        Ok(status)
    }

    /// Admins: every game being played now, oldest first, with how each stream is made.
    async fn active_sessions(&self, ctx: &Context<'_>) -> Result<Vec<ActiveSessionNode>> {
        admin(ctx).await?;
        let sessions = crate::api::active_sessions(state(ctx)).await.api()?;
        Ok(sessions.into_iter().map(ActiveSessionNode).collect())
    }

    /// Admins: the games that failed most recently, newest first, with the core's last lines.
    async fn session_failures(&self, ctx: &Context<'_>) -> Result<Vec<SessionFailure>> {
        admin(ctx).await?;
        let failures = crate::failures::recent_with_players(state(ctx)).await.api()?;
        Ok(failures
            .into_iter()
            .map(|(f, username)| SessionFailure {
                at: f.at,
                username,
                game_id: f.game_id,
                title: f.title,
                system: f.system,
                core: f.core,
                while_playing: f.loaded,
                reason: f.reason.map_or("refused", |r| r.as_str()).to_owned(),
                message: f.message,
                exit_code: f.code,
                signal: f.signal,
                last_lines: f.last_lines,
                ran_seconds: f.ran_s,
            })
            .collect())
    }
}

#[derive(Default)]
pub(super) struct SessionsMutation;

#[Object]
impl SessionsMutation {
    /// Starts a game (ending this user's running one first, saved) and answers at once: follow
    /// it with `startProgress(startId)` until it is ready (`docs/GAMEPLAY.md`). `startId` is the
    /// client's own, 8–64 letters, digits, `-` or `_`. Give a `slot` to continue from that save
    /// state: it is loaded before the start is reported ready. A state that cannot be loaded is
    /// logged and the game starts afresh.
    async fn begin_session(
        &self,
        ctx: &Context<'_>,
        game_id: i64,
        start_id: String,
        slot: Option<u32>,
    ) -> Result<StartStatus> {
        let user = user(ctx).await?;
        let state = state(ctx);
        let address = ctx.data_opt::<crate::client_ip::ClientIp>().and_then(|c| c.0);
        let (log, player) = (state.clone(), user.clone());
        crate::api::begin_session(state, &user, game_id, &start_id, slot, move |session| {
            let entry = Entry::new(Kind::GameStarted).about(&session.title).detail(&session.system);
            log.activity.record(entry.by(&player).from(address));
        })
        .api()?;
        let mut status: StartStatus =
            crate::api::start_progress(state, &user, &start_id).api()?.into();
        status.ice_servers = IceServer::for_player(ctx, &user);
        Ok(status)
    }

    /// Starts a game (ending this user's running one first) and returns once it is ready to
    /// stream. Give a `startId` (8–64 letters, digits, `-` or `_`) to follow its progress with
    /// `startProgress` meanwhile. Give a `slot` to continue from that save state: it is loaded
    /// as the game starts, as `loadState` would, without a request of its own before the
    /// client connects. A state that cannot be loaded is logged and the game starts afresh.
    #[graphql(deprecation = "Use beginSession, which answers at once, and poll startProgress.")]
    async fn start_session(
        &self,
        ctx: &Context<'_>,
        game_id: i64,
        start_id: Option<String>,
        slot: Option<u32>,
    ) -> Result<SessionNode> {
        let user = user(ctx).await?;
        if let Some(slot) = slot {
            crate::api::check_slot(slot).api()?;
        }
        let state = state(ctx);
        let session =
            crate::api::start_session(state, &user, game_id, start_id.as_deref()).await.api()?;
        if let Some(slot) = slot
            && let Err(e) = crate::api::load_state(state, &user, &session.id, slot).await
        {
            tracing::warn!(session = %session.id, slot, error = %e.message, "could not continue from a save");
        }
        let entry = Entry::new(Kind::GameStarted).about(&session.title).detail(&session.system);
        record(ctx, &user, entry);
        Ok(SessionNode(session))
    }

    /// Ends a session, the player's own or (admins) anyone's; the worker writes the battery save
    /// and the auto save first.
    async fn stop_session(&self, ctx: &Context<'_>, id: ID) -> Result<bool> {
        let user = user(ctx).await?;
        let state = state(ctx);
        let (player, title) = crate::api::stop_session(state, &user, &id).await.api()?;
        // A player quitting is their game ending (recorded as it ends); an admin stopping
        // someone else's game is the admin's doing.
        if player != user.id {
            let name = state.identity.user(player).await.ok().flatten().map(|u| u.username);
            let detail = name
                .map_or_else(|| "a deleted account's game".to_owned(), |n| format!("{n}'s game"));
            record(ctx, &user, Entry::new(Kind::SessionStopped).about(title).detail(detail));
        }
        Ok(true)
    }

    /// Answers a client's WebRTC offer (SDP) for a session with the worker's answer (SDP).
    /// `client` names the app and device (`web`, `android 1.4.0 (Mi TV)`), as its stats do,
    /// for the admin's sessions page. `capabilities` is what the client can decode and show:
    /// the whole document, every time. It is kept against the sign-in's device; `BAD_REQUEST`
    /// for one of another version (the message asks the player to update the app) or one that
    /// does not hold together.
    async fn session_offer(
        &self,
        ctx: &Context<'_>,
        id: ID,
        sdp: String,
        client: Option<String>,
        capabilities: Option<crate::capabilities::ClientCapabilities>,
    ) -> Result<String> {
        let user = user(ctx).await?;
        let offer = crate::api::Offer { sdp, client, capabilities };
        crate::api::offer(state(ctx), &user, request_headers(ctx), &id, offer).await.api()
    }

    /// Presses the console's reset button.
    async fn reset_session(&self, ctx: &Context<'_>, id: ID) -> Result<bool> {
        let user = user(ctx).await?;
        crate::api::reset(state(ctx), &user, &id).await.api()?;
        Ok(true)
    }

    /// Changes a multi-disc game's disc (from 1), as when the game asks for the next one.
    async fn set_disc(&self, ctx: &Context<'_>, session_id: ID, disc: u32) -> Result<bool> {
        let user = user(ctx).await?;
        crate::api::set_disc(state(ctx), &user, &session_id, disc).await.api()?;
        Ok(true)
    }

    /// Saves the session's game to a slot (1–9), with a screenshot.
    async fn save_state(&self, ctx: &Context<'_>, session_id: ID, slot: u32) -> Result<bool> {
        let user = user(ctx).await?;
        crate::api::save_state(state(ctx), &user, &session_id, slot).await.api()?;
        Ok(true)
    }

    /// Loads a slot (0 is the auto save) into the session's game.
    async fn load_state(&self, ctx: &Context<'_>, session_id: ID, slot: u32) -> Result<bool> {
        let user = user(ctx).await?;
        crate::api::load_state(state(ctx), &user, &session_id, slot).await.api()?;
        Ok(true)
    }
}
