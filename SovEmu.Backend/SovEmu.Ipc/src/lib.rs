//! What the server and a session's worker agree on, and nobody else: the messages they exchange
//! (one JSON object per line on the worker's stdin and stdout), and in [`net`] the addresses a
//! session advertises. The client contract is `sovemu-protocol`; the worker relays parts of it
//! (the client's offer, its stats, the pipeline) to the server as they are.
//!
//! Server ↔ worker messages: one JSON object per line on the worker's stdin and stdout.
//!
//! The server starts `sovemu-worker session …` per game session. Requests carry an `id` the
//! worker echoes in its reply, so several can be in flight. Events (`progress`, `ready`, `pipeline`,
//! `health`, `client_*`) carry none. The worker exits when its stdin closes, so a crashed server
//! never leaves orphans.

use serde::{Deserialize, Serialize};

use sovemu_protocol::{ClientFacts, ClientStats, Pipeline, SessionDescription};

pub mod net;

/// The most frames a session's picture may run ahead of the game (`sovemu-worker session
/// --run-ahead`): beyond it, games visibly skip ahead. The server refuses more; the worker clamps.
pub const MAX_RUN_AHEAD: u32 = 4;

/// Server → worker.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum Request {
    /// A client's SDP offer; answered with [`Reply::Answer`]. `codec` is the video codec the
    /// server chose for this client (`vp9`); absent, the worker keeps to its own
    /// `--video-codec`. Optional on purpose: the connection test's offer carries no media, so it
    /// names none.
    Offer {
        id: u64,
        offer: SessionDescription,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        codec: Option<String>,
    },
    /// Write a save state to `slot` (and a screenshot beside it).
    SaveState { id: u64, slot: u32 },
    /// Restore the save state in `slot`.
    LoadState { id: u64, slot: u32 },
    /// Press the console's reset button.
    Reset { id: u64 },
    /// Change a multi-disc game's disc to `disc` (0-based): open the tray, swap, close it.
    SetDisc { id: u64, disc: u32 },
    /// Replace the active cheats with these codes (format depends on the core: Game Genie,
    /// Pro Action Replay, …). Empty clears them.
    SetCheats { id: u64, codes: Vec<String> },
    /// Flush battery saves and exit.
    Shutdown { id: u64 },
    /// The built-in relay forwards a client's packets to this session from `from` (the address
    /// the worker sees them come from), having been reached over `transport`. Sent the first
    /// time an allocation sends to the session: the worker cannot tell a relayed client from
    /// one on the server's own machine (or, with workers on one address, on the LAN) by itself.
    Relayed { id: u64, from: std::net::SocketAddr, transport: RelayTransport },
}

/// How a client reaches the built-in relay, in [`Request::Relayed`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RelayTransport {
    Udp,
    Tcp,
}

impl Request {
    pub fn id(&self) -> u64 {
        match self {
            Self::Offer { id, .. }
            | Self::SaveState { id, .. }
            | Self::LoadState { id, .. }
            | Self::Reset { id }
            | Self::SetDisc { id, .. }
            | Self::SetCheats { id, .. }
            | Self::Shutdown { id }
            | Self::Relayed { id, .. } => *id,
        }
    }
}

/// What a worker is doing before it is ready, reported in [`Reply::Progress`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum LoadPhase {
    /// Applying the game's patch to a copy of it, before the core opens.
    Patch,
    /// Opening the emulator core.
    Core,
    /// The core is loading the game: SovEmu reading the file into memory, or the core reading
    /// a disc itself (then there is no total).
    Content,
}

/// A core option as the core declares it (core options v2 where the core uses them): what the
/// probe reports, and what a session reports once its game has loaded.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CoreOption {
    pub key: String,
    pub description: String,
    /// What it does, where the core explains it.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub info: String,
    /// The key of its [`CoreCategory`], where the core groups its options.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub category: Option<String>,
    pub choices: Vec<String>,
    /// A display label per choice.
    #[serde(default)]
    pub labels: Vec<String>,
    /// The core's own default.
    pub default: String,
}

/// A group of core options ("Video", "Audio", …).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CoreCategory {
    pub key: String,
    pub description: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub info: String,
}

/// Worker → server.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum Reply {
    /// Loading, before [`Reply::Ready`]: sent when the phase changes and about four times a
    /// second while it lasts. `read` is the bytes read so far in this phase (absent where the
    /// platform cannot say), `total` how many it will read when that is known.
    Progress {
        phase: LoadPhase,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        read: Option<u64>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        total: Option<u64>,
    },
    /// The options the core declared, sent just before [`Reply::Ready`]. Some cores only
    /// declare them once a game is loaded, which the probe (no game) cannot see.
    Options {
        options: Vec<CoreOption>,
        #[serde(default)]
        categories: Vec<CoreCategory>,
    },
    /// Loading failed (the core, the game, its patch): why, for the player. The worker exits
    /// after sending it, instead of [`Reply::Ready`].
    Failed {
        message: String,
    },
    /// The core is loaded and the worker is listening for WebRTC on `udp_port`.
    Ready {
        udp_port: u16,
        core: String,
        width: u32,
        height: u32,
        fps: f64,
        /// A multi-disc game's disc count (absent for one disc, or a core without disk control).
        #[serde(default, skip_serializing_if = "Option::is_none")]
        discs: Option<u32>,
    },
    /// The answer to [`Request::Offer`].
    Answer {
        id: u64,
        answer: SessionDescription,
    },
    /// A request succeeded with nothing else to say.
    Done {
        id: u64,
    },
    /// A request failed.
    Error {
        id: u64,
        message: String,
    },
    ClientConnected,
    ClientDisconnected,
    /// How the stream is made, sent when a client connects and whenever it changes: the same
    /// [`Pipeline`] the client gets on its DataChannel.
    Pipeline {
        pipeline: Pipeline,
    },
    /// The worker's numbers for the last `session health` interval, while a client is connected.
    Health {
        health: SessionHealth,
    },
    /// The client's measurements as they arrive (once a second), with what it said of itself.
    ClientStats {
        stats: ClientStats,
        #[serde(default)]
        facts: ClientFacts,
    },
    /// The worker is about to exit, its saves written, and why. A worker that crashes (or is
    /// killed) never sends it, which is how the server tells those apart.
    Exiting {
        reason: ExitReason,
    },
}

/// One `session health` interval, in [`Reply::Health`].
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct SessionHealth {
    /// Frames shown per second.
    pub fps: f64,
    /// The share of ticks that ran over their frame period, 0 to 1.
    pub overran: f64,
    /// The share of the interval the game was paused (the player's menu open), 0 to 1.
    pub paused: f64,
    pub tick_mean_ms: f64,
    pub encode_mean_ms: f64,
    /// Inside the core, and reading GPU frames back, per frame the core ran.
    pub core_mean_ms: f64,
    pub readback_mean_ms: f64,
    /// What the encoder produced, and what it was aiming for.
    pub video_kbps: f64,
    pub video_kbps_target: u32,
    /// The send-bandwidth estimate, where there is one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub estimate_kbps: Option<u64>,
    /// In the interval: frames encoded, and of those the ones the send queue refused (dropped
    /// before they left); keyframes sent, keyframes the client asked for and asks ignored (a
    /// burst answered with one); dropouts (the client silent, then heard again); and the
    /// largest frame, bytes. What explains a stutter, beside the means above.
    #[serde(default)]
    pub encoded: u64,
    #[serde(default)]
    pub unsent: u64,
    #[serde(default)]
    pub keyframes: u64,
    #[serde(default)]
    pub keyframe_requests: u64,
    #[serde(default)]
    pub keyframe_requests_ignored: u64,
    #[serde(default)]
    pub dropouts: u64,
    #[serde(default)]
    pub largest_frame: u64,
}

/// Why a worker stopped on its own terms, in [`Reply::Exiting`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ExitReason {
    /// The server asked it to (`shutdown`).
    Stopped,
    /// No client was connected for its idle timeout.
    Idle,
    /// Its stdin closed: the server went away.
    ControllerGone,
    /// The stream loop failed.
    Error,
    /// It went over its memory limit (`--memory-limit-mb`): saved and left, or, when it could
    /// not, aborted right after saying so.
    MemoryLimit,
}

#[cfg(test)]
mod tests {
    use super::*;
    use sovemu_protocol::SdpKind;

    #[test]
    fn json_shapes() {
        let offer = Request::Offer {
            id: 7,
            offer: SessionDescription { kind: SdpKind::Offer, sdp: "v=0".into() },
            codec: None,
        };
        assert_eq!(
            serde_json::to_string(&offer).unwrap(),
            r#"{"type":"offer","id":7,"offer":{"type":"offer","sdp":"v=0"}}"#
        );
        // The server's choice of codec rides with a game's offer; the connection test's names none.
        let Request::Offer { offer: description, .. } = offer.clone() else { unreachable!() };
        let chosen = Request::Offer { id: 7, offer: description, codec: Some("vp9".into()) };
        assert_eq!(
            serde_json::to_string(&chosen).unwrap(),
            r#"{"type":"offer","id":7,"offer":{"type":"offer","sdp":"v=0"},"codec":"vp9"}"#
        );
        assert_eq!(
            serde_json::from_str::<Request>(&serde_json::to_string(&offer).unwrap()).unwrap(),
            offer
        );
        assert_eq!(offer.id(), 7);
        let save: Request =
            serde_json::from_str(r#"{"type":"save_state","id":2,"slot":1}"#).unwrap();
        assert_eq!(save, Request::SaveState { id: 2, slot: 1 });
        let disc: Request = serde_json::from_str(r#"{"type":"set_disc","id":3,"disc":1}"#).unwrap();
        assert_eq!(disc, Request::SetDisc { id: 3, disc: 1 });
        assert_eq!(disc.id(), 3);
        let relayed = Request::Relayed {
            id: 4,
            from: "127.0.0.1:41000".parse().unwrap(),
            transport: RelayTransport::Tcp,
        };
        assert_eq!(
            serde_json::to_string(&relayed).unwrap(),
            r#"{"type":"relayed","id":4,"from":"127.0.0.1:41000","transport":"tcp"}"#
        );
        assert_eq!(relayed.id(), 4);
        assert_eq!(
            serde_json::to_string(&Reply::ClientConnected).unwrap(),
            r#"{"type":"client_connected"}"#
        );
        let ready: Reply = serde_json::from_str(
            r#"{"type":"ready","udp_port":50001,"core":"FCEUmm","width":256,"height":224,"fps":60.1}"#,
        )
        .unwrap();
        assert!(matches!(ready, Reply::Ready { udp_port: 50001, .. }));
        let progress = Reply::Progress { phase: LoadPhase::Content, read: Some(5), total: None };
        assert_eq!(
            serde_json::to_string(&progress).unwrap(),
            r#"{"type":"progress","phase":"content","read":5}"#
        );
    }
}
