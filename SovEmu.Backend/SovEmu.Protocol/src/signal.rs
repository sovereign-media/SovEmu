//! Session descriptions, as JSON. The shape is the browser's own `RTCSessionDescriptionInit`
//! (`{"type": "offer", "sdp": "..."}`), so a web client can post `pc.localDescription` as is.
//!
//! Signalling is non-trickle: the client gathers all its ICE candidates before sending the
//! offer, and the answer carries all of the worker's. One request, one response: the
//! `sessionOffer` mutation, which the server relays to the session's worker
//! (`ipc::Request::Offer`) and which returns the worker's answer. The standalone development
//! worker (`sovemu-worker serve`) takes the same JSON on `POST /api/offer` instead.

use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum SdpKind {
    Offer,
    Answer,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SessionDescription {
    #[serde(rename = "type")]
    pub kind: SdpKind,
    pub sdp: String,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn matches_the_browser_json_shape() {
        let json = r#"{"type":"offer","sdp":"v=0\r\n"}"#;
        let desc: SessionDescription = serde_json::from_str(json).unwrap();
        assert_eq!(desc, SessionDescription { kind: SdpKind::Offer, sdp: "v=0\r\n".into() });
        let answer = SessionDescription { kind: SdpKind::Answer, sdp: "x".into() };
        assert_eq!(serde_json::to_string(&answer).unwrap(), r#"{"type":"answer","sdp":"x"}"#);
    }
}
