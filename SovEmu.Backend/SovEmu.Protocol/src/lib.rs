//! The gameplay contract (`docs/GAMEPLAY.md`): what a client and a session's worker exchange,
//! and nothing else. Every client (web, Android, iOS, and any other) implements these formats,
//! so this crate is the reference: change one here, in `vectors.json` and in every client
//! together. What the server and its workers say to each other is `sovemu-ipc`.
//!
//! - [`controller`]: the `input` DataChannel's messages since revision 2 of the gameplay
//!   contract (`docs/GAMEPLAY.md`): the controller state and its ack.
//! - [`control`]: the `control` DataChannel's JSON messages, revision 2's.
//! - [`input`]: the `input` DataChannel's messages before revision 2, which the worker still
//!   serves to clients that open no `control` channel.
//! - [`signal`]: the JSON session descriptions exchanged to set up the peer connection.

pub mod control;
pub mod controller;
pub mod input;
pub mod signal;
#[cfg(test)]
mod vectors;

pub use control::{CONTROL_CHANNEL, ClientFacts, ControlIn, ControlOut};
pub use controller::{ControllerState, StateAck};
pub use input::{
    Analog, AnalogPacket, AudioPath, ClientMessage, ClientStats, DecodeError, Fallback, Hotkeys,
    InputAck, InputPacket, Link, MAX_PORTS, Pipeline, VideoPath, seq_is_newer,
};
pub use signal::{SdpKind, SessionDescription};

/// The version byte of the input channel's messages.
pub const INPUT_VERSION: u8 = 1;

/// The label of the DataChannel carrying input and acks. Clients open it unordered with no
/// retransmits: each packet carries the whole controller state, so a lost one is corrected by
/// the next. Its ordered, reliable partner is [`CONTROL_CHANNEL`].
pub const INPUT_CHANNEL: &str = "input";
