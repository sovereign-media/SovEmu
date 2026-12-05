//! The `control` channel (`docs/GAMEPLAY.md`, section 5): ordered and reliable, for what must
//! arrive. Each message is one UTF-8 text message holding one JSON object, its kind in `type`;
//! unknown types and keys are ignored, so either side can grow without the other.

use serde::{Deserialize, Serialize};

use crate::DecodeError;

/// The label of the ordered, reliable DataChannel a client opens beside [`crate::INPUT_CHANNEL`],
/// for what must arrive.
pub const CONTROL_CHANNEL: &str = "control";

/// The longest control message accepted, in bytes.
pub const MAX_CONTROL_LEN: usize = 16 * 1024;

/// The client's measurements of the stream, once a second, for adapting the bitrate to them and
/// for the worker's log. What the client knows of itself goes once, as [`ClientFacts`].
/// Times in milliseconds, rates in kbit/s; `None` where the client has no value (yet).
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct ClientStats {
    /// Button to pixel, as the overlay estimates it.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub estimate_ms: Option<f64>,
    /// Button to frame, measured: from sending an input to the first frame handed to the
    /// screen after its ack (which the worker sends just before that frame's video). Median of
    /// recent inputs; the display's own lag comes on top.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub input_to_frame_ms: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub input_rtt_p50_ms: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub input_rtt_p95_ms: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub net_rtt_ms: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub jitter_ms: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub decode_ms: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub width: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub height: Option<u32>,
    /// Frames decoded per second.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub fps: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub kbps: Option<f64>,
    /// Video and audio packets lost, since the stream began. WebRTC's count is signed and goes
    /// negative when duplicates outnumber losses: read as 0, never a reason to drop the message.
    #[serde(skip_serializing_if = "Option::is_none", deserialize_with = "count")]
    pub packets_lost: Option<u64>,
    /// Video frames dropped (not decoded in time, or not shown), since the stream began.
    #[serde(skip_serializing_if = "Option::is_none", deserialize_with = "count")]
    pub frames_dropped: Option<u64>,
    /// The link's `path`, as the worker sees it ([`Link::path`]). Clients no longer send it
    /// (the worker ignores it from those that still do): the worker writes its own in as it
    /// passes the stats on to the server.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub path: Option<String>,
}

/// A count a client may send signed: a negative one is read as 0.
fn count<'de, D: serde::Deserializer<'de>>(deserializer: D) -> Result<Option<u64>, D::Error> {
    Ok(Option::<i64>::deserialize(deserializer)?.map(|n| n.max(0).unsigned_abs()))
}

/// How the worker makes the stream, for the client's stats panel and the admin's sessions page.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Pipeline {
    /// The OpenGL renderer a 3D core draws with (`Mesa Intel(R) Iris(R) Xe Graphics`); none for
    /// a core that draws its frames on the CPU.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub renderer: Option<String>,
    /// The renderer is the software one (llvmpipe), not a GPU.
    pub renderer_software: bool,
    pub video: VideoPath,
    pub audio: AudioPath,
    /// Frames the picture runs ahead of the game (0: off).
    pub run_ahead: u32,
}

/// The video half of a [`Pipeline`].
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct VideoPath {
    /// `vp9`.
    pub codec: String,
    /// `libvpx`.
    pub encoder: String,
    /// The encoder runs on a GPU.
    pub hardware: bool,
    /// Encoders tried before this one, in order, and why each was given up.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub fallbacks: Vec<Fallback>,
    /// The encoded picture, before the client scales it.
    pub width: u32,
    pub height: u32,
    pub fps: f64,
    /// The video bitrate, kbit/s, as last told to the player: it moves in steps worth telling
    /// (see the worker's `adapt`), not with every small change, so a client shows a notice
    /// when it differs from the one before. 0: not known (a worker that predates it).
    pub kbps: u32,
    /// What held the bitrate down when it last fell: `connection` (the send-bandwidth
    /// estimate) or `client` (its decoder was falling behind); empty when it has not fallen.
    pub limited_by: String,
    /// The send-bandwidth estimate now, kbit/s, video and audio together (0: not known).
    pub estimate_kbps: u32,
}

/// The check of the player's connection before a game starts: a `link` message.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Link {
    /// `probing`, then `done`.
    pub state: String,
    /// How long the check has run, and may run, milliseconds.
    pub elapsed_ms: u32,
    pub budget_ms: u32,
    /// Where the link goes, as the worker sees it from the selected pair: `lan` (the same
    /// network, or the server's own machine), `direct` (from elsewhere, straight to the server),
    /// or through the built-in relay, `relay-udp` or `relay-tcp` (how the client reaches it).
    /// Empty while not known. It follows the pair: a `link` comes again when it moves.
    pub path: String,
    /// The client's end of the pair: `host` (its own address), `nat` (its router's, as a
    /// STUN server finds it) or `relay`. Empty while not known.
    #[serde(skip_serializing_if = "String::is_empty")]
    pub client_end: String,
    /// The server's end: `host` (its own address), `public` (its router's public address,
    /// forwarded to it) or `relay`. Empty while not known.
    #[serde(skip_serializing_if = "String::is_empty")]
    pub server_end: String,
    /// The send-bandwidth estimate, kbit/s, video and audio together.
    pub estimate_kbps: u32,
    /// The video rate the stream starts at, kbit/s, once done.
    pub start_kbps: u32,
    /// The best round trip seen during the check, milliseconds: the worker's own (from the
    /// client's receiver reports) or the client's reported one, whichever was lower.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub rtt_ms: Option<f64>,
    /// Why the check ended: `ceiling` (the estimate reached the most the stream may use),
    /// `steady` (it stopped rising), `trouble` (loss or a rising round trip), `budget` (out of
    /// time), `unavailable` (the link cannot be probed) or `off` (turned off). Empty while
    /// probing.
    pub stopped_by: String,
}

impl Link {
    pub const PROBING: &str = "probing";
    pub const DONE: &str = "done";
}

/// An encoder given up, and why.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Fallback {
    pub encoder: String,
    pub reason: String,
}

/// The audio half of a [`Pipeline`].
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct AudioPath {
    /// `opus`.
    pub codec: String,
    /// The core's own sample rate, resampled to 48 kHz.
    pub source_hz: f64,
    pub kbps: u32,
}

/// Client → worker.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum ControlIn {
    /// The in-game menu is open (`paused`) or closed: the game holds still until it closes or
    /// the channel does.
    Pause {
        #[serde(default)]
        paused: bool,
    },
    /// What the client knows of its own end once it plays, sent when known and when changed.
    Facts(ClientFacts),
    /// The client's view of the stream, once a second.
    Stats(Box<ClientStats>),
    /// A message of a kind this worker does not know.
    #[serde(other)]
    Unknown,
}

impl ControlIn {
    pub fn decode(text: &str) -> Result<Self, DecodeError> {
        if text.len() > MAX_CONTROL_LEN {
            return Err(DecodeError::BadControl(format!("{} bytes", text.len())));
        }
        serde_json::from_str(text).map_err(|e| DecodeError::BadControl(e.to_string()))
    }

    pub fn encode(&self) -> String {
        serde_json::to_string(self).expect("control message serializes")
    }
}

/// Facts about the client's end that rarely change: sent once, not with every stats message.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct ClientFacts {
    /// The video decoder (`c2.amlogic.vp9.decoder`, a browser's `ExternalDecoder`).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub decoder: Option<String>,
    /// The decoder runs in its low-latency mode.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub low_latency_decode: Option<bool>,
    /// The TV's low-latency (game) mode was asked for.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub game_mode: Option<bool>,
    /// A low-latency Wi-Fi lock is held.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub wifi_lock: Option<bool>,
}

/// Worker → client.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum ControlOut {
    /// The check of the client's link before its picture starts.
    Link(Link),
    /// How the worker makes the stream. Its `link` is left out: that goes as [`Self::Link`].
    Pipeline(Box<Pipeline>),
    /// The loading bar from the connection check to the first picture ([`crate::loading`]).
    Loading(crate::loading::Progress),
    /// A change of the stream's quality worth telling the player of.
    Notice(Notice),
    /// The connection test's verdict, once its check is done (`connection-test` only).
    TestResult(TestResult),
    /// A message of a kind this client does not know.
    #[serde(other)]
    Unknown,
}

/// A change of the stream's quality, as the player is told of it: what happened (`kind`, which
/// also picks the notice's icon) and the line to show.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Notice {
    /// `slow_connection`, `device_behind`, `connection_improved` or `higher_quality`.
    pub kind: String,
    pub line: String,
}

/// The connection test's verdict: how well a game would stream over the link just checked, as
/// the server judges it. A client shows `line` as it is, and takes its icon from `level` alone.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TestResult {
    /// `good` (games stream at the best quality the server sends), `limited` (they stream, at
    /// a lower quality, or the speed could not be measured) or `slow` (too slow for a game).
    pub level: String,
    pub line: String,
}

impl TestResult {
    pub const GOOD: &str = "good";
    pub const LIMITED: &str = "limited";
    pub const SLOW: &str = "slow";
}

impl Notice {
    /// The notice for the video bitrate the player is told of moving from `was` to `is` kbit/s:
    /// lowered because of the connection or because the device fell behind (`limited_by`), or
    /// raised again (the reason it had fallen, `was_limited_by`, says whether the connection
    /// improved). None when it did not move, or either is unknown (0).
    pub fn between(was: u32, was_limited_by: &str, is: u32, limited_by: &str) -> Option<Self> {
        if was == 0 || is == 0 || was == is {
            return None;
        }
        let (kind, line) = match (is < was, limited_by, was_limited_by) {
            (true, "client", _) => {
                ("device_behind", "This device is falling behind. Playing at a lower quality.")
            }
            (true, _, _) => ("slow_connection", "Slow connection. Playing at a lower quality."),
            (false, _, "client") => ("higher_quality", "Playing at a higher quality."),
            (false, _, _) => {
                ("connection_improved", "Connection improved. Playing at a higher quality.")
            }
        };
        Some(Self { kind: kind.into(), line: line.into() })
    }
}

impl ControlOut {
    pub fn encode(&self) -> String {
        serde_json::to_string(self).expect("control message serializes")
    }

    pub fn decode(text: &str) -> Result<Self, DecodeError> {
        serde_json::from_str(text).map_err(|e| DecodeError::BadControl(e.to_string()))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::vectors::Vectors;

    #[test]
    fn client_messages_match_the_shared_vectors() {
        let vectors = Vectors::load();
        assert!(!vectors.control_in.is_empty());
        for case in &vectors.control_in {
            let decoded =
                ControlIn::decode(&case.json).unwrap_or_else(|e| panic!("{}: {e}", case.name));
            let expected: serde_json::Value = serde_json::from_str(&case.json).unwrap();
            match &decoded {
                ControlIn::Pause { paused } => assert_eq!(expected["paused"], *paused),
                ControlIn::Facts(f) => {
                    assert_eq!(expected["decoder"].as_str(), f.decoder.as_deref())
                }
                ControlIn::Stats(s) => assert_eq!(expected["fps"].as_f64(), s.fps),
                ControlIn::Unknown => assert_eq!(case.name, "unknown type"),
            }
        }
    }

    #[test]
    fn worker_messages_match_the_shared_vectors() {
        let vectors = Vectors::load();
        assert!(!vectors.control_out.is_empty());
        for case in &vectors.control_out {
            let decoded =
                ControlOut::decode(&case.json).unwrap_or_else(|e| panic!("{}: {e}", case.name));
            // What the worker writes reads back the same.
            assert_eq!(ControlOut::decode(&decoded.encode()).unwrap(), decoded, "{}", case.name);
            // A message a client knows is not read as an unknown one.
            if !case.name.starts_with("unknown") {
                assert_ne!(decoded, ControlOut::Unknown, "{}", case.name);
            }
        }
    }

    #[test]
    fn notices_say_what_moved_the_quality_and_why() {
        let n = |was, wl, is, l| Notice::between(was, wl, is, l).map(|n| n.kind);
        assert_eq!(n(5000, "", 3000, "connection").as_deref(), Some("slow_connection"));
        assert_eq!(n(5000, "", 3000, "client").as_deref(), Some("device_behind"));
        assert_eq!(n(3000, "client", 5000, "").as_deref(), Some("higher_quality"));
        assert_eq!(n(3000, "connection", 5000, "").as_deref(), Some("connection_improved"));
        assert_eq!(n(0, "", 5000, ""), None, "the first is no change");
        assert_eq!(n(5000, "", 5000, "connection"), None);
    }

    #[test]
    fn messages_carry_their_type() {
        assert_eq!(ControlIn::Pause { paused: true }.encode(), r#"{"type":"pause","paused":true}"#);
        let link = ControlOut::Link(Link { state: Link::DONE.into(), ..Link::default() }).encode();
        assert!(link.starts_with(r#"{"type":"link","state":"done""#), "{link}");
        let pipeline = ControlOut::Pipeline(Box::default()).encode();
        assert!(pipeline.starts_with(r#"{"type":"pipeline""#), "{pipeline}");
        assert!(!pipeline.contains("\"link\""), "the link goes on its own: {pipeline}");
    }

    #[test]
    fn unknown_keys_and_negative_counts_are_tolerated() {
        let stats = ControlIn::decode(
            r#"{"type":"stats","fps":59.9,"packets_lost":-3,"something_new":[1,2]}"#,
        )
        .unwrap();
        let ControlIn::Stats(stats) = stats else { panic!("stats") };
        assert_eq!(stats.packets_lost, Some(0));
        assert_eq!(stats.fps, Some(59.9));
        assert!(matches!(ControlIn::decode(r#"{"paused":true}"#), Err(DecodeError::BadControl(_))));
        let long = format!(r#"{{"type":"facts","decoder":"{}"}}"#, "x".repeat(MAX_CONTROL_LEN));
        assert!(matches!(ControlIn::decode(&long), Err(DecodeError::BadControl(_))));
    }
}
