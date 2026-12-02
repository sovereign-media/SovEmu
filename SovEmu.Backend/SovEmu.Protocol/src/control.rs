//! The `control` channel (`docs/GAMEPLAY.md`, section 5): ordered and reliable, for what must
//! arrive. Each message is one UTF-8 text message holding one JSON object, its kind in `type`;
//! unknown types and keys are ignored, so either side can grow without the other.

use serde::{Deserialize, Serialize};

use crate::input::{ClientStats, DecodeError, Link, Pipeline};

/// The label of the ordered, reliable DataChannel a client opens beside [`crate::INPUT_CHANNEL`].
pub const CONTROL_CHANNEL: &str = "control";

/// The longest control message accepted, in bytes.
pub const MAX_CONTROL_LEN: usize = 16 * 1024;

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

impl ClientFacts {
    /// `stats` with these facts filled in, for the server and the log, which see one record.
    pub fn fill(&self, stats: &mut ClientStats) {
        if stats.decoder.is_none() {
            stats.decoder.clone_from(&self.decoder);
        }
        stats.low_latency_decode = stats.low_latency_decode.or(self.low_latency_decode);
        stats.game_mode = stats.game_mode.or(self.game_mode);
        stats.wifi_lock = stats.wifi_lock.or(self.wifi_lock);
    }
}

/// Worker → client.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum ControlOut {
    /// The check of the client's link before its picture starts.
    Link(Link),
    /// How the worker makes the stream. Its `link` is left out: that goes as [`Self::Link`].
    Pipeline(Box<Pipeline>),
    /// A message of a kind this client does not know.
    #[serde(other)]
    Unknown,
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
        }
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

    #[test]
    fn facts_fill_the_stats_they_are_missing_from() {
        let facts = ClientFacts {
            decoder: Some("c2.vp9".into()),
            game_mode: Some(true),
            ..ClientFacts::default()
        };
        let mut stats = ClientStats { fps: Some(60.0), ..ClientStats::default() };
        facts.fill(&mut stats);
        assert_eq!(stats.decoder.as_deref(), Some("c2.vp9"));
        assert_eq!(stats.game_mode, Some(true));
        assert_eq!(stats.wifi_lock, None);
    }
}
