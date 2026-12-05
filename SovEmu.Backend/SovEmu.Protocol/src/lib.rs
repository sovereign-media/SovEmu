//! The gameplay contract (`docs/GAMEPLAY.md`): what a client and a session's worker exchange,
//! and nothing else. Every client (web, Android, iOS, and any other) implements these formats,
//! so this crate is the reference: change one here, in `vectors.json` and in every client
//! together. What the server and its workers say to each other is `sovemu-ipc`.
//!
//! - [`controller`]: the `input` DataChannel, unordered and lossy: the controller state and
//!   its ack.
//! - [`control`]: the `control` DataChannel, ordered and reliable: JSON text messages.
//! - [`loading`]: the loading bar, worked out by the server and the worker for every client.
//! - [`signal`]: the session descriptions of the offer and the answer.

use std::fmt;

pub mod control;
pub mod controller;
pub mod loading;
pub mod signal;
#[cfg(test)]
mod vectors;

pub use control::{
    AudioPath, CONTROL_CHANNEL, ClientFacts, ClientStats, ControlIn, ControlOut, Fallback, Link,
    Notice, Pipeline, TestResult, VideoPath,
};
pub use controller::{Analog, ControllerState, INPUT_CHANNEL, MAX_PORTS, StateAck, seq_is_newer};
pub use signal::{SdpKind, SessionDescription};

/// Why a message could not be decoded.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DecodeError {
    TooShort,
    WrongType(u8),
    BadPortCount(u8),
    /// A control message that is not a JSON object of a known shape, or too long.
    BadControl(String),
}

impl fmt::Display for DecodeError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::TooShort => f.write_str("message too short"),
            Self::WrongType(t) => write!(f, "unexpected message type {t:#04x}"),
            Self::BadPortCount(n) => write!(f, "invalid port count {n}"),
            Self::BadControl(e) => write!(f, "invalid control message: {e}"),
        }
    }
}

impl std::error::Error for DecodeError {}
