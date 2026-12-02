//! Wire formats shared by the SovEmu worker, server and clients.
//!
//! Every client (web, Android, iOS) implements these byte-for-byte, so this crate is the
//! reference: change a format here and in every client in the same release, and bump
//! [`INPUT_VERSION`] if old clients would misread it.
//!
//! - [`controller`]: the `input` DataChannel's messages since revision 2 of the gameplay
//!   contract (`docs/GAMEPLAY.md`): the controller state and its ack.
//! - [`control`]: the `control` DataChannel's JSON messages, revision 2's.
//! - [`input`]: the `input` DataChannel's messages before revision 2, which the worker still
//!   serves to clients that open no `control` channel.
//! - [`signal`]: the JSON session descriptions exchanged to set up the peer connection.
//! - [`ipc`]: the JSON lines the server and a session's worker exchange over stdin/stdout.
//! - [`net`]: the addresses clients send a session's media to (IPv4, and IPv6 where there is one).

pub mod control;
pub mod controller;
pub mod input;
pub mod ipc;
pub mod net;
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
