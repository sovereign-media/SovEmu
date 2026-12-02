//! Messages on the `input` DataChannel. All integers are little-endian.
//!
//! ## Client → worker: [`InputPacket`]
//!
//! | Offset | Size | Field |
//! |---|---|---|
//! | 0 | 1 | message type, `0x01` |
//! | 1 | 1 | version, [`crate::INPUT_VERSION`] |
//! | 2 | 4 | `seq`: increments with every packet sent |
//! | 6 | 4 | `client_time_ms`: the client's clock, echoed back in the ack |
//! | 10 | 1 | `n`: number of ports that follow, 1 to [`MAX_PORTS`] |
//! | 11 | 2·n | buttons for ports 0..n, one bit per libretro `RETRO_DEVICE_ID_JOYPAD_*` id |
//!
//! Clients send a packet whenever the state changes and at least every 100 ms regardless.
//! The worker ignores any packet whose `seq` is not newer than the last it applied (comparison
//! wraps), since the channel is unordered. Held buttons lapse like hotkeys: if no packet arrives
//! for half a second (`SovEmu__Streaming__Input__LapseMilliseconds`, 300 to 5000) or the channel
//! closes, the worker releases them, so a client that goes quiet cannot leave a button held for
//! the rest of the session.
//!
//! ## Client → worker: [`Hotkeys`]
//!
//! | Offset | Size | Field |
//! |---|---|---|
//! | 0 | 1 | message type, `0x02` |
//! | 1 | 1 | version |
//! | 2 | 1 | flags: bit 0 fast-forward, bit 1 rewind, bit 2 pause (held while set) |
//!
//! Sent whenever the flags change, and with every input heartbeat while any is set; the worker
//! clears them if none arrives for half a second, so a lost release cannot leave a game spinning.
//!
//! ## Client → worker: [`AnalogPacket`]
//!
//! | Offset | Size | Field |
//! |---|---|---|
//! | 0 | 1 | message type, `0x03` |
//! | 1 | 1 | version |
//! | 2 | 4 | `seq`: its own counter, independent of the button packets' |
//! | 6 | 1 | `n`: number of ports that follow, 1 to [`MAX_PORTS`] |
//! | 7 | 12·n | per port, six `i16`: left stick x, y; right stick x, y; L2, R2 |
//!
//! Sticks run from −32768 to 32767, x to the right and y **down** (libretro's convention);
//! triggers from 0 (released) to 32767. Sent like button packets: on change and at least every
//! 100 ms while any value is off-centre (the worker centres sticks not refreshed for half a
//! second). Added after version 1 without bumping it: clients that
//! never send it leave the sticks centred, and workers that predate it ignore the type.
//!
//! ## Client → worker: [`ClientStats`]
//!
//! | Offset | Size | Field |
//! |---|---|---|
//! | 0 | 1 | message type, `0x04` |
//! | 1 | 1 | version |
//! | 2 | rest | a UTF-8 JSON object, at most [`MAX_STATS_LEN`] bytes in all |
//!
//! The client's view of the stream, sent once a second while it plays (the numbers its stats
//! overlay shows, whether or not the overlay is open). The worker lowers the video bitrate
//! for a client that is not keeping up (`fps`, `frames_dropped`, `decode_ms`), which the
//! send-bandwidth estimate cannot see, and logs the client's view beside its own
//! (`client stats`). A client that sends none is adapted to by the estimate alone. Every key is
//! optional and unknown keys are ignored, so clients can send what they measure. JSON rather
//! than fixed fields because it is a diagnostic, not part of play: it can grow without a new
//! layout. Added after version 1 without bumping it: workers that predate it drop the type.
//!
//! ## Worker → client: [`InputAck`]
//!
//! | Offset | Size | Field |
//! |---|---|---|
//! | 0 | 1 | message type, `0x81` |
//! | 1 | 1 | version |
//! | 2 | 4 | `seq` of the packet acknowledged |
//! | 6 | 4 | `client_time_ms`, echoed |
//! | 10 | 4 | `frame`: the emulated frame that first saw this input |
//!
//! Sent after the frame that consumed the input has run, so `now - client_time_ms` on the
//! client is the input round trip up to emulation: network both ways plus frame alignment. It
//! goes out just before that frame's video, so the first frame the client draws after the ack
//! is the one showing the input: the client measures button to frame from it
//! (`input_to_frame_ms` in its stats).
//!
//! ## Worker → client: [`Pipeline`]
//!
//! | Offset | Size | Field |
//! |---|---|---|
//! | 0 | 1 | message type, `0x82` |
//! | 1 | 1 | version |
//! | 2 | rest | a UTF-8 JSON object, at most [`MAX_PIPELINE_LEN`] bytes in all |
//!
//! How the worker is making the stream: what renders the picture, the video codec and encoder
//! (and any encoder it fell back from, with why), the audio, and run-ahead. Sent when the
//! channel opens, again whenever any of it changes (a fallback, a new resolution, a new
//! bitrate; a new bandwidth estimate alone is no change), and every 2 s regardless, so a
//! client's stats panel can show the server's side beside its own. `video.kbps` is the bitrate
//! as last told to the player: when it differs from the one before, a client shows a notice
//! at the top of the screen (quality raised, or lowered and why, from `video.limited_by`). JSON, like
//! [`ClientStats`]: unknown keys are ignored. Added after version 1 without bumping it:
//! clients that predate it drop the type.
//!
//! ## Worker → client: [`Link`]
//!
//! | Offset | Size | Field |
//! |---|---|---|
//! | 0 | 1 | message type, `0x83` |
//! | 1 | 1 | version |
//! | 2 | rest | a UTF-8 JSON object, at most [`MAX_LINK_LEN`] bytes in all |
//!
//! The check of the player's connection before a game starts (#243): while `state` is
//! `probing` the worker sends no video and measures the link, and the client's loading bar
//! shows "Checking your connection" from `elapsed_ms` of `budget_ms`; once `done`, the stream
//! starts at `start_kbps` and the client shows the first picture. Sent as the channel opens, a
//! few times a second while probing, and once when done. JSON, like [`Pipeline`]: unknown keys
//! are ignored. Added after version 1 without bumping it: clients that predate it drop the
//! type, and only keep their loading screen up while the worker probes.

use std::fmt;

use serde::{Deserialize, Serialize};

use crate::INPUT_VERSION;

/// The most controller ports a packet can carry.
pub const MAX_PORTS: usize = 4;

const TYPE_INPUT: u8 = 0x01;
const TYPE_HOTKEYS: u8 = 0x02;
const TYPE_ANALOG: u8 = 0x03;
const TYPE_STATS: u8 = 0x04;
const ANALOG_HEADER: usize = 7;
const ANALOG_PORT: usize = 12;
const TYPE_ACK: u8 = 0x81;
const TYPE_PIPELINE: u8 = 0x82;
const TYPE_LINK: u8 = 0x83;
const INPUT_HEADER: usize = 11;
const ACK_LEN: usize = 14;

/// Why a message could not be decoded.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DecodeError {
    TooShort,
    WrongType(u8),
    UnsupportedVersion(u8),
    BadPortCount(u8),
    /// A stats message whose body is not a JSON object of the expected shape, or too long.
    BadStats(String),
    /// A pipeline message whose body is not a JSON object of the expected shape, or too long.
    BadPipeline(String),
    /// A link message whose body is not a JSON object of the expected shape, or too long.
    BadLink(String),
    /// A control channel message that is not a JSON object of a known shape, or too long.
    BadControl(String),
}

impl fmt::Display for DecodeError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::TooShort => f.write_str("message too short"),
            Self::WrongType(t) => write!(f, "unexpected message type {t:#04x}"),
            Self::UnsupportedVersion(v) => write!(f, "unsupported input protocol version {v}"),
            Self::BadPortCount(n) => write!(f, "invalid port count {n}"),
            Self::BadStats(e) => write!(f, "invalid stats message: {e}"),
            Self::BadPipeline(e) => write!(f, "invalid pipeline message: {e}"),
            Self::BadLink(e) => write!(f, "invalid link message: {e}"),
            Self::BadControl(e) => write!(f, "invalid control message: {e}"),
        }
    }
}

impl std::error::Error for DecodeError {}

/// The full controller state of every port the client drives.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InputPacket {
    pub seq: u32,
    pub client_time_ms: u32,
    /// Buttons for ports `0..ports.len()`.
    pub ports: Vec<u16>,
}

impl InputPacket {
    pub fn encode(&self) -> Vec<u8> {
        let ports = &self.ports[..self.ports.len().min(MAX_PORTS)];
        let mut out = Vec::with_capacity(INPUT_HEADER + 2 * ports.len());
        out.extend_from_slice(&[TYPE_INPUT, INPUT_VERSION]);
        out.extend_from_slice(&self.seq.to_le_bytes());
        out.extend_from_slice(&self.client_time_ms.to_le_bytes());
        out.push(ports.len() as u8);
        for buttons in ports {
            out.extend_from_slice(&buttons.to_le_bytes());
        }
        out
    }

    pub fn decode(bytes: &[u8]) -> Result<Self, DecodeError> {
        let header = check_header(bytes, TYPE_INPUT, INPUT_HEADER)?;
        let n = header[10];
        if n == 0 || n as usize > MAX_PORTS {
            return Err(DecodeError::BadPortCount(n));
        }
        let body =
            bytes.get(INPUT_HEADER..INPUT_HEADER + 2 * n as usize).ok_or(DecodeError::TooShort)?;
        Ok(Self {
            seq: u32_at(bytes, 2),
            client_time_ms: u32_at(bytes, 6),
            ports: body.as_chunks::<2>().0.iter().map(|b| u16::from_le_bytes(*b)).collect(),
        })
    }

    /// Whether this packet is newer than one with sequence number `last` (wrapping).
    pub fn is_newer_than(&self, last: u32) -> bool {
        seq_is_newer(self.seq, last)
    }
}

/// Whether packet number `seq` comes after `last`: numbers wrap, so "after" is less than half
/// the number space ahead.
pub fn seq_is_newer(seq: u32, last: u32) -> bool {
    let diff = seq.wrapping_sub(last);
    diff != 0 && diff < u32::MAX / 2
}

/// Emulator hotkeys held on the client.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Hotkeys {
    pub fast_forward: bool,
    pub rewind: bool,
    /// The game is paused (the client's in-game menu is open): no frames run. A worker that
    /// predates it ignores the bit, so it needs no new [`INPUT_VERSION`].
    pub pause: bool,
}

impl Hotkeys {
    pub fn encode(&self) -> [u8; 3] {
        let flags = u8::from(self.fast_forward)
            | (u8::from(self.rewind) << 1)
            | (u8::from(self.pause) << 2);
        [TYPE_HOTKEYS, INPUT_VERSION, flags]
    }

    pub fn decode(bytes: &[u8]) -> Result<Self, DecodeError> {
        check_header(bytes, TYPE_HOTKEYS, 3)?;
        Ok(Self {
            fast_forward: bytes[2] & 1 != 0,
            rewind: bytes[2] & 2 != 0,
            pause: bytes[2] & 4 != 0,
        })
    }
}

/// One port's analog controls.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Analog {
    /// Left stick, x right and y down, −32768 to 32767.
    pub left: (i16, i16),
    pub right: (i16, i16),
    /// Triggers, 0 to 32767.
    pub l2: i16,
    pub r2: i16,
}

/// The analog state of every port the client drives.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AnalogPacket {
    pub seq: u32,
    pub ports: Vec<Analog>,
}

impl AnalogPacket {
    pub fn encode(&self) -> Vec<u8> {
        let ports = &self.ports[..self.ports.len().min(MAX_PORTS)];
        let mut out = Vec::with_capacity(ANALOG_HEADER + ANALOG_PORT * ports.len());
        out.extend_from_slice(&[TYPE_ANALOG, INPUT_VERSION]);
        out.extend_from_slice(&self.seq.to_le_bytes());
        out.push(ports.len() as u8);
        for a in ports {
            for v in [a.left.0, a.left.1, a.right.0, a.right.1, a.l2, a.r2] {
                out.extend_from_slice(&v.to_le_bytes());
            }
        }
        out
    }

    pub fn decode(bytes: &[u8]) -> Result<Self, DecodeError> {
        check_header(bytes, TYPE_ANALOG, ANALOG_HEADER)?;
        let n = bytes[6];
        if n == 0 || n as usize > MAX_PORTS {
            return Err(DecodeError::BadPortCount(n));
        }
        let body = bytes
            .get(ANALOG_HEADER..ANALOG_HEADER + ANALOG_PORT * n as usize)
            .ok_or(DecodeError::TooShort)?;
        let ports = body
            .as_chunks::<ANALOG_PORT>()
            .0
            .iter()
            .map(|p| {
                let v = |i: usize| i16::from_le_bytes([p[2 * i], p[2 * i + 1]]);
                Analog { left: (v(0), v(1)), right: (v(2), v(3)), l2: v(4), r2: v(5) }
            })
            .collect();
        Ok(Self { seq: u32_at(bytes, 2), ports })
    }

    /// Whether this packet is newer than one with sequence number `last` (wrapping).
    pub fn is_newer_than(&self, last: u32) -> bool {
        seq_is_newer(self.seq, last)
    }
}

/// A count a client may send signed: a negative one is read as 0.
fn count<'de, D: serde::Deserializer<'de>>(deserializer: D) -> Result<Option<u64>, D::Error> {
    Ok(Option::<i64>::deserialize(deserializer)?.map(|n| n.max(0).unsigned_abs()))
}

/// The longest stats message accepted, header included.
pub const MAX_STATS_LEN: usize = 2048;

/// The client's view of the stream, for adapting the bitrate to it and for the worker's log.
/// Times in milliseconds, rates in kbit/s; `None` where the client has no value (yet).
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct ClientStats {
    /// The client and its version, `android 1.4.0`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub client: Option<String>,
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
    /// TV game mode (ALLM) asked for, and the low-latency Wi-Fi lock held.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub game_mode: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub wifi_lock: Option<bool>,
    /// The client's video decoder runs in low-latency mode (the decoder supports it, and the
    /// client turned it on). Absent where the client cannot tell (browsers).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub low_latency_decode: Option<bool>,
    /// The client's video decoder (`c2.amlogic.avc.decoder`, a browser's `ExternalDecoder`).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub decoder: Option<String>,
    /// How the client reaches the worker, from its selected candidate pair: `direct` (its own
    /// address, or one a STUN server saw), or through the relay over `relay-udp`, `relay-tcp`
    /// or `relay-tls`. Only the client can tell the relay's transports apart: the relay
    /// forwards UDP to the worker whichever the client used.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub path: Option<String>,
}

/// The longest [`Pipeline`] message, header included.
pub const MAX_PIPELINE_LEN: usize = 4096;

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
    /// The check of the connection before the stream started, once done: what the stats panel
    /// shows as measured at start. None while it runs, or when there was none.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub link: Option<Link>,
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

/// The longest [`Link`] message, header included.
pub const MAX_LINK_LEN: usize = 1024;

/// The check of the player's connection before a game starts: a `0x83` message.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Link {
    /// `probing`, then `done`.
    pub state: String,
    /// How long the check has run, and may run, milliseconds.
    pub elapsed_ms: u32,
    pub budget_ms: u32,
    /// Where the link goes: `lan` (the same network), `direct` (from elsewhere, straight to
    /// the server), or through the relay, `relay-udp`, `relay-tcp` or `relay-tls` (just `relay`
    /// until the client has said which). Empty while not known.
    pub path: String,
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

    pub fn encode(&self) -> Vec<u8> {
        let mut out = vec![TYPE_LINK, INPUT_VERSION];
        serde_json::to_writer(&mut out, self).expect("link serializes");
        out
    }

    pub fn decode(bytes: &[u8]) -> Result<Self, DecodeError> {
        check_header(bytes, TYPE_LINK, 2)?;
        if bytes.len() > MAX_LINK_LEN {
            return Err(DecodeError::BadLink(format!("{} bytes", bytes.len())));
        }
        serde_json::from_slice(&bytes[2..]).map_err(|e| DecodeError::BadLink(e.to_string()))
    }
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

impl Pipeline {
    pub fn encode(&self) -> Vec<u8> {
        let mut out = vec![TYPE_PIPELINE, INPUT_VERSION];
        serde_json::to_writer(&mut out, self).expect("pipeline serializes");
        out
    }

    pub fn decode(bytes: &[u8]) -> Result<Self, DecodeError> {
        check_header(bytes, TYPE_PIPELINE, 2)?;
        if bytes.len() > MAX_PIPELINE_LEN {
            return Err(DecodeError::BadPipeline(format!("{} bytes", bytes.len())));
        }
        serde_json::from_slice(&bytes[2..]).map_err(|e| DecodeError::BadPipeline(e.to_string()))
    }
}

impl ClientStats {
    pub fn encode(&self) -> Vec<u8> {
        let mut out = vec![TYPE_STATS, INPUT_VERSION];
        serde_json::to_writer(&mut out, self).expect("stats serialize");
        out
    }

    pub fn decode(bytes: &[u8]) -> Result<Self, DecodeError> {
        check_header(bytes, TYPE_STATS, 2)?;
        if bytes.len() > MAX_STATS_LEN {
            return Err(DecodeError::BadStats(format!("{} bytes", bytes.len())));
        }
        serde_json::from_slice(&bytes[2..]).map_err(|e| DecodeError::BadStats(e.to_string()))
    }
}

/// A message from the client on the input channel.
#[derive(Debug, Clone, PartialEq)]
pub enum ClientMessage {
    Input(InputPacket),
    Hotkeys(Hotkeys),
    Analog(AnalogPacket),
    Stats(Box<ClientStats>),
    /// Revision 2's whole controller state ([`crate::controller`]).
    State(crate::controller::ControllerState),
}

impl ClientMessage {
    pub fn decode(bytes: &[u8]) -> Result<Self, DecodeError> {
        match bytes.first() {
            Some(&crate::controller::TYPE_STATE) => {
                crate::controller::ControllerState::decode(bytes).map(Self::State)
            }
            Some(&TYPE_HOTKEYS) => Hotkeys::decode(bytes).map(Self::Hotkeys),
            Some(&TYPE_ANALOG) => AnalogPacket::decode(bytes).map(Self::Analog),
            Some(&TYPE_STATS) => ClientStats::decode(bytes).map(|s| Self::Stats(Box::new(s))),
            _ => InputPacket::decode(bytes).map(Self::Input),
        }
    }
}

/// Acknowledges that the frame `frame` consumed input packet `seq`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct InputAck {
    pub seq: u32,
    pub client_time_ms: u32,
    pub frame: u32,
}

impl InputAck {
    pub fn encode(&self) -> [u8; ACK_LEN] {
        let mut out = [0u8; ACK_LEN];
        out[0] = TYPE_ACK;
        out[1] = INPUT_VERSION;
        out[2..6].copy_from_slice(&self.seq.to_le_bytes());
        out[6..10].copy_from_slice(&self.client_time_ms.to_le_bytes());
        out[10..14].copy_from_slice(&self.frame.to_le_bytes());
        out
    }

    pub fn decode(bytes: &[u8]) -> Result<Self, DecodeError> {
        check_header(bytes, TYPE_ACK, ACK_LEN)?;
        Ok(Self {
            seq: u32_at(bytes, 2),
            client_time_ms: u32_at(bytes, 6),
            frame: u32_at(bytes, 10),
        })
    }
}

fn check_header(bytes: &[u8], kind: u8, min_len: usize) -> Result<&[u8], DecodeError> {
    if bytes.len() < min_len {
        return Err(DecodeError::TooShort);
    }
    if bytes[0] != kind {
        return Err(DecodeError::WrongType(bytes[0]));
    }
    if bytes[1] != INPUT_VERSION {
        return Err(DecodeError::UnsupportedVersion(bytes[1]));
    }
    Ok(bytes)
}

fn u32_at(bytes: &[u8], at: usize) -> u32 {
    u32::from_le_bytes([bytes[at], bytes[at + 1], bytes[at + 2], bytes[at + 3]])
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn input_round_trips() {
        let packet = InputPacket { seq: 7, client_time_ms: 123_456, ports: vec![0x0108, 0] };
        let bytes = packet.encode();
        assert_eq!(bytes.len(), 15);
        assert_eq!(InputPacket::decode(&bytes), Ok(packet));
    }

    #[test]
    fn input_layout_is_stable() {
        // Clients in other languages are tested against these exact bytes.
        let bytes =
            InputPacket { seq: 0x0403_0201, client_time_ms: 0x0807_0605, ports: vec![0x0a09] }
                .encode();
        assert_eq!(bytes, [0x01, 1, 1, 2, 3, 4, 5, 6, 7, 8, 1, 0x09, 0x0a]);
        let ack = InputAck { seq: 1, client_time_ms: 2, frame: 3 }.encode();
        assert_eq!(ack, [0x81, 1, 1, 0, 0, 0, 2, 0, 0, 0, 3, 0, 0, 0]);
    }

    #[test]
    fn hotkeys_round_trip_and_dispatch() {
        let both = Hotkeys { fast_forward: true, rewind: true, pause: false };
        assert_eq!(both.encode(), [0x02, 1, 0b11]);
        let ff = Hotkeys { fast_forward: true, ..Hotkeys::default() };
        assert_eq!(ff.encode(), [0x02, 1, 0b01]);
        assert_eq!(
            Hotkeys::decode(&[0x02, 1, 0b10]),
            Ok(Hotkeys { fast_forward: false, rewind: true, pause: false })
        );
        let pause = Hotkeys { pause: true, ..Hotkeys::default() };
        assert_eq!(pause.encode(), [0x02, 1, 0b100]);
        assert_eq!(Hotkeys::decode(&[0x02, 1, 0b100]), Ok(pause));
        assert_eq!(ClientMessage::decode(&both.encode()), Ok(ClientMessage::Hotkeys(both)));
        let input = InputPacket { seq: 1, client_time_ms: 2, ports: vec![3] };
        assert_eq!(ClientMessage::decode(&input.encode()), Ok(ClientMessage::Input(input)));
        let stats = ClientStats { jitter_ms: Some(1.5), ..ClientStats::default() };
        assert_eq!(
            ClientMessage::decode(&stats.encode()),
            Ok(ClientMessage::Stats(Box::new(stats)))
        );
        assert_eq!(Hotkeys::decode(&[0x02, 1]), Err(DecodeError::TooShort));
    }

    #[test]
    fn analog_layout_is_stable_and_round_trips() {
        // Clients in other languages are tested against these exact bytes.
        let packet = AnalogPacket {
            seq: 0x0403_0201,
            ports: vec![Analog { left: (-32768, 32767), right: (1, -2), l2: 0, r2: 0x1234 }],
        };
        let bytes = packet.encode();
        assert_eq!(
            bytes,
            [0x03, 1, 1, 2, 3, 4, 1, 0x00, 0x80, 0xff, 0x7f, 1, 0, 0xfe, 0xff, 0, 0, 0x34, 0x12]
        );
        assert_eq!(AnalogPacket::decode(&bytes), Ok(packet.clone()));
        assert_eq!(ClientMessage::decode(&bytes), Ok(ClientMessage::Analog(packet)));
        assert_eq!(AnalogPacket::decode(&bytes[..10]), Err(DecodeError::TooShort));
        let mut zero = bytes.clone();
        zero[6] = 0;
        assert_eq!(AnalogPacket::decode(&zero), Err(DecodeError::BadPortCount(0)));
    }

    #[test]
    fn ack_round_trips() {
        let ack = InputAck { seq: u32::MAX, client_time_ms: 9, frame: 600 };
        assert_eq!(InputAck::decode(&ack.encode()), Ok(ack));
    }

    #[test]
    fn rejects_malformed_input() {
        assert_eq!(InputPacket::decode(&[0x01, 1]), Err(DecodeError::TooShort));
        let mut bytes = InputPacket { seq: 1, client_time_ms: 0, ports: vec![1] }.encode();
        bytes[0] = 0x02;
        assert_eq!(InputPacket::decode(&bytes), Err(DecodeError::WrongType(0x02)));
        bytes[0] = 0x01;
        bytes[1] = 9;
        assert_eq!(InputPacket::decode(&bytes), Err(DecodeError::UnsupportedVersion(9)));
        bytes[1] = 1;
        bytes[10] = 0;
        assert_eq!(InputPacket::decode(&bytes), Err(DecodeError::BadPortCount(0)));
        bytes[10] = 2; // claims two ports but carries one
        assert_eq!(InputPacket::decode(&bytes), Err(DecodeError::TooShort));
        assert_eq!(InputAck::decode(&bytes), Err(DecodeError::TooShort));
    }

    #[test]
    fn sequence_comparison_wraps() {
        let packet = |seq| InputPacket { seq, client_time_ms: 0, ports: vec![0] };
        assert!(packet(2).is_newer_than(1));
        assert!(!packet(1).is_newer_than(1));
        assert!(!packet(1).is_newer_than(2));
        assert!(packet(0).is_newer_than(u32::MAX));
        assert!(packet(5).is_newer_than(u32::MAX - 5));
    }

    /// The same bytes as `protocol.test.ts`: only the values known, in declaration order.
    #[test]
    fn stats_are_json_after_the_header() {
        let stats = ClientStats {
            jitter_ms: Some(1.5),
            packets_lost: Some(2),
            frames_dropped: Some(3),
            ..Default::default()
        };
        let mut expected = vec![0x04, 1];
        expected.extend_from_slice(br#"{"jitter_ms":1.5,"packets_lost":2,"frames_dropped":3}"#);
        assert_eq!(stats.encode(), expected);
        assert_eq!(ClientStats::decode(&expected), Ok(stats));
    }

    #[test]
    fn stats_ignore_unknown_keys_and_refuse_what_is_not_an_object_or_too_long() {
        let mut newer = vec![0x04, 1];
        newer.extend_from_slice(br#"{"fps":59.9,"from_a_newer_client":true}"#);
        assert_eq!(ClientStats::decode(&newer).unwrap().fps, Some(59.9));
        // WebRTC's signed packet count, negative after duplicates, keeps the rest of the message.
        let mut negative = vec![0x04, 1];
        negative.extend_from_slice(br#"{"fps":60,"packets_lost":-3}"#);
        let stats = ClientStats::decode(&negative).unwrap();
        assert_eq!((stats.fps, stats.packets_lost), (Some(60.0), Some(0)));
        assert!(matches!(ClientStats::decode(b"\x04\x01\"fast\""), Err(DecodeError::BadStats(_))));
        let mut long = vec![0x04, 1, b'{'];
        long.resize(MAX_STATS_LEN + 1, b' ');
        assert!(matches!(ClientStats::decode(&long), Err(DecodeError::BadStats(_))));
    }

    /// The same bytes as `protocol.test.ts` (and the apps' protocol tests decode them too). Its
    /// H.264 values are from before #336 removed H.264: they are only strings to the format, and
    /// the vector is the clients' too, so it is left as it is.
    pub(crate) const PIPELINE_VECTOR: &[u8] = br#"{"renderer":"llvmpipe","renderer_software":true,"video":{"codec":"h264","encoder":"x264","hardware":false,"fallbacks":[{"encoder":"vaapi","reason":"no device"}],"width":256,"height":224,"fps":60.0,"kbps":3500,"limited_by":"client","estimate_kbps":4200},"audio":{"codec":"opus","source_hz":32040.0,"kbps":128},"run_ahead":1}"#;

    #[test]
    fn the_pipeline_is_json_after_the_header() {
        let pipeline = Pipeline {
            renderer: Some("llvmpipe".into()),
            renderer_software: true,
            video: VideoPath {
                codec: "h264".into(),
                encoder: "x264".into(),
                hardware: false,
                fallbacks: vec![Fallback { encoder: "vaapi".into(), reason: "no device".into() }],
                width: 256,
                height: 224,
                fps: 60.0,
                kbps: 3500,
                limited_by: "client".into(),
                estimate_kbps: 4200,
            },
            audio: AudioPath { codec: "opus".into(), source_hz: 32040.0, kbps: 128 },
            run_ahead: 1,
            link: None,
        };
        let mut expected = vec![0x82, 1];
        expected.extend_from_slice(PIPELINE_VECTOR);
        assert_eq!(pipeline.encode(), expected);
        assert_eq!(Pipeline::decode(&expected), Ok(pipeline));
    }

    #[test]
    fn a_pipeline_tolerates_missing_and_unknown_keys_and_refuses_the_wrong_type() {
        let mut sparse = vec![0x82, 1];
        sparse.extend_from_slice(br#"{"video":{"codec":"vp8","newer":1},"later":true}"#);
        let decoded = Pipeline::decode(&sparse).unwrap();
        assert_eq!((decoded.video.codec.as_str(), decoded.renderer), ("vp8", None));
        assert!(matches!(Pipeline::decode(b"\x82\x01\"fast\""), Err(DecodeError::BadPipeline(_))));
        assert!(matches!(Pipeline::decode(b"\x04\x01{}"), Err(DecodeError::WrongType(0x04))));
    }

    /// The same bytes as `protocol.test.ts` (and the apps' protocol tests decode them too). Its
    /// H.264 values are from before #336 removed H.264: they are only strings to the format, and
    /// the vector is the clients' too, so it is left as it is.
    pub(crate) const LINK_VECTOR: &[u8] = br#"{"state":"done","elapsed_ms":640,"budget_ms":2000,"path":"relay-udp","estimate_kbps":18200,"start_kbps":12000,"rtt_ms":24.5,"stopped_by":"ceiling"}"#;

    #[test]
    fn the_link_is_json_after_the_header() {
        let link = Link {
            state: Link::DONE.into(),
            elapsed_ms: 640,
            budget_ms: 2000,
            path: "relay-udp".into(),
            estimate_kbps: 18200,
            start_kbps: 12000,
            rtt_ms: Some(24.5),
            stopped_by: "ceiling".into(),
        };
        let mut expected = vec![0x83, 1];
        expected.extend_from_slice(LINK_VECTOR);
        assert_eq!(link.encode(), expected);
        assert_eq!(Link::decode(&expected), Ok(link));
    }

    #[test]
    fn a_link_tolerates_missing_and_unknown_keys_and_refuses_the_wrong_type() {
        // Probing, before the path is known: most fields still at their defaults.
        let mut sparse = vec![0x83, 1];
        sparse.extend_from_slice(br#"{"state":"probing","elapsed_ms":100,"newer":1}"#);
        let decoded = Link::decode(&sparse).unwrap();
        assert_eq!(
            (decoded.state.as_str(), decoded.path.as_str(), decoded.rtt_ms),
            ("probing", "", None)
        );
        assert!(matches!(Link::decode(b"\x83\x01[1]"), Err(DecodeError::BadLink(_))));
        assert!(matches!(Link::decode(b"\x82\x01{}"), Err(DecodeError::WrongType(0x82))));
        let long = [&[0x83, 1][..], &vec![b' '; MAX_LINK_LEN]].concat();
        assert!(matches!(Link::decode(&long), Err(DecodeError::BadLink(_))));
    }
}
