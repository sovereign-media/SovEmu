//! The `input` channel's messages in the gameplay contract
//! (`docs/GAMEPLAY.md`, section 4): the whole controller state in one packet, `0x10`, and its
//! ack, `0x90`. All integers are little-endian.

use crate::DecodeError;

/// The most controller ports a packet can carry.
pub const MAX_PORTS: usize = 4;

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

/// Whether packet number `seq` comes after `last`: numbers wrap, so "after" is less than half
/// the number space ahead.
pub fn seq_is_newer(seq: u32, last: u32) -> bool {
    let diff = seq.wrapping_sub(last);
    diff != 0 && diff < u32::MAX / 2
}

/// The label of the unordered DataChannel with no retransmits that carries the controller state
/// and its acks: each packet is the whole state, so a lost one is put right by the next. Its
/// ordered, reliable partner is [`crate::CONTROL_CHANNEL`].
pub const INPUT_CHANNEL: &str = "input";

const TYPE_STATE: u8 = 0x10;
const TYPE_STATE_ACK: u8 = 0x90;
const STATE_HEADER: usize = 11;
const STATE_ACK_LEN: usize = 13;
const ANALOG_PORT: usize = 12;

const FAST_FORWARD: u8 = 1;
const REWIND: u8 = 1 << 1;
const ANALOG: u8 = 1 << 2;

/// Everything the client's controllers hold: `0x10`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ControllerState {
    /// Up by one for each new state or heartbeat, wrapping; a resend keeps its number.
    pub seq: u32,
    /// The client's monotonic clock, in ms modulo 2³², echoed in the ack.
    pub client_time_ms: u32,
    pub fast_forward: bool,
    pub rewind: bool,
    /// Buttons for ports `0..buttons.len()`, one bit per libretro `RETRO_DEVICE_ID_JOYPAD_*` id.
    pub buttons: Vec<u16>,
    /// Each port's sticks and triggers, one per port in `buttons`; none: every stick centred.
    pub analog: Option<Vec<Analog>>,
}

impl ControllerState {
    pub fn encode(&self) -> Vec<u8> {
        let n = self.buttons.len().min(MAX_PORTS);
        let analog = self.analog.as_ref();
        let mut flags = 0;
        if self.fast_forward {
            flags |= FAST_FORWARD;
        }
        if self.rewind {
            flags |= REWIND;
        }
        if analog.is_some() {
            flags |= ANALOG;
        }
        let mut out = Vec::with_capacity(STATE_HEADER + n * (2 + ANALOG_PORT));
        out.push(TYPE_STATE);
        out.extend_from_slice(&self.seq.to_le_bytes());
        out.extend_from_slice(&self.client_time_ms.to_le_bytes());
        out.push(flags);
        out.push(n as u8);
        for buttons in &self.buttons[..n] {
            out.extend_from_slice(&buttons.to_le_bytes());
        }
        if let Some(analog) = analog {
            for i in 0..n {
                let a = analog.get(i).copied().unwrap_or_default();
                for v in [a.left.0, a.left.1, a.right.0, a.right.1, a.l2, a.r2] {
                    out.extend_from_slice(&v.to_le_bytes());
                }
            }
        }
        out
    }

    pub fn decode(bytes: &[u8]) -> Result<Self, DecodeError> {
        if bytes.len() < STATE_HEADER {
            return Err(DecodeError::TooShort);
        }
        if bytes[0] != TYPE_STATE {
            return Err(DecodeError::WrongType(bytes[0]));
        }
        let flags = bytes[9];
        let n = bytes[10];
        if n == 0 || n as usize > MAX_PORTS {
            return Err(DecodeError::BadPortCount(n));
        }
        let n = n as usize;
        let buttons_end = STATE_HEADER + 2 * n;
        let buttons = bytes.get(STATE_HEADER..buttons_end).ok_or(DecodeError::TooShort)?;
        let analog = if flags & ANALOG != 0 {
            let body = bytes
                .get(buttons_end..buttons_end + ANALOG_PORT * n)
                .ok_or(DecodeError::TooShort)?;
            Some(
                body.as_chunks::<ANALOG_PORT>()
                    .0
                    .iter()
                    .map(|p| {
                        let v = |i: usize| i16::from_le_bytes([p[2 * i], p[2 * i + 1]]);
                        Analog { left: (v(0), v(1)), right: (v(2), v(3)), l2: v(4), r2: v(5) }
                    })
                    .collect(),
            )
        } else {
            None
        };
        Ok(Self {
            seq: u32_at(bytes, 1),
            client_time_ms: u32_at(bytes, 5),
            fast_forward: flags & FAST_FORWARD != 0,
            rewind: flags & REWIND != 0,
            buttons: buttons.as_chunks::<2>().0.iter().map(|b| u16::from_le_bytes(*b)).collect(),
            analog,
        })
    }
}

/// The worker took the state `seq` into a frame whose video follows: `0x90`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct StateAck {
    pub seq: u32,
    pub client_time_ms: u32,
    /// The emulated frame that took it: how many frames run between two acks shows
    /// fast-forward and run-ahead at work.
    pub frame: u32,
}

impl StateAck {
    pub fn encode(&self) -> [u8; STATE_ACK_LEN] {
        let mut out = [0u8; STATE_ACK_LEN];
        out[0] = TYPE_STATE_ACK;
        out[1..5].copy_from_slice(&self.seq.to_le_bytes());
        out[5..9].copy_from_slice(&self.client_time_ms.to_le_bytes());
        out[9..13].copy_from_slice(&self.frame.to_le_bytes());
        out
    }

    pub fn decode(bytes: &[u8]) -> Result<Self, DecodeError> {
        if bytes.len() < STATE_ACK_LEN {
            return Err(DecodeError::TooShort);
        }
        if bytes[0] != TYPE_STATE_ACK {
            return Err(DecodeError::WrongType(bytes[0]));
        }
        Ok(Self {
            seq: u32_at(bytes, 1),
            client_time_ms: u32_at(bytes, 5),
            frame: u32_at(bytes, 9),
        })
    }
}

fn u32_at(bytes: &[u8], at: usize) -> u32 {
    u32::from_le_bytes([bytes[at], bytes[at + 1], bytes[at + 2], bytes[at + 3]])
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::vectors::{Vectors, hex};

    fn state(v: &serde_json::Value) -> ControllerState {
        let analog = v["analog"].as_array().map(|ports| {
            ports
                .iter()
                .map(|p| {
                    let a: Vec<i16> =
                        p.as_array().unwrap().iter().map(|x| x.as_i64().unwrap() as i16).collect();
                    Analog { left: (a[0], a[1]), right: (a[2], a[3]), l2: a[4], r2: a[5] }
                })
                .collect()
        });
        ControllerState {
            seq: v["seq"].as_u64().unwrap() as u32,
            client_time_ms: v["client_time_ms"].as_u64().unwrap() as u32,
            fast_forward: v["fast_forward"].as_bool().unwrap(),
            rewind: v["rewind"].as_bool().unwrap(),
            buttons: v["buttons"]
                .as_array()
                .unwrap()
                .iter()
                .map(|b| b.as_u64().unwrap() as u16)
                .collect(),
            analog,
        }
    }

    #[test]
    fn controller_states_match_the_shared_vectors() {
        let vectors = Vectors::load();
        assert!(!vectors.controller_state.is_empty());
        for case in &vectors.controller_state {
            let expected = state(&case.message);
            let bytes = hex(&case.hex);
            assert_eq!(expected.encode(), bytes, "{}: encode", case.name);
            assert_eq!(ControllerState::decode(&bytes), Ok(expected), "{}: decode", case.name);
        }
    }

    #[test]
    fn acks_match_the_shared_vectors() {
        let vectors = Vectors::load();
        assert!(!vectors.state_ack.is_empty());
        for case in &vectors.state_ack {
            let ack = StateAck {
                seq: case.message["seq"].as_u64().unwrap() as u32,
                client_time_ms: case.message["client_time_ms"].as_u64().unwrap() as u32,
                frame: case.message["frame"].as_u64().unwrap() as u32,
            };
            let bytes = hex(&case.hex);
            assert_eq!(ack.encode().to_vec(), bytes, "{}: encode", case.name);
            assert_eq!(StateAck::decode(&bytes), Ok(ack), "{}: decode", case.name);
        }
    }

    #[test]
    fn bad_states_are_refused() {
        let good = ControllerState {
            seq: 1,
            client_time_ms: 2,
            fast_forward: false,
            rewind: false,
            buttons: vec![0, 0],
            analog: Some(vec![Analog::default(); 2]),
        }
        .encode();
        assert_eq!(ControllerState::decode(&good[..10]), Err(DecodeError::TooShort));
        assert_eq!(ControllerState::decode(&good[..good.len() - 1]), Err(DecodeError::TooShort));
        let mut none = good.clone();
        none[10] = 0;
        assert_eq!(ControllerState::decode(&none), Err(DecodeError::BadPortCount(0)));
        let mut five = good.clone();
        five[10] = 5;
        assert_eq!(ControllerState::decode(&five), Err(DecodeError::BadPortCount(5)));
        assert_eq!(ControllerState::decode(&[0x01; 20]), Err(DecodeError::WrongType(0x01)));
        assert_eq!(StateAck::decode(&[0x90, 1, 0, 0]), Err(DecodeError::TooShort));
    }

    #[test]
    fn unknown_flag_bits_are_ignored() {
        let mut bytes = ControllerState {
            seq: 1,
            client_time_ms: 2,
            fast_forward: true,
            rewind: false,
            buttons: vec![5],
            analog: None,
        }
        .encode();
        bytes[9] |= 0b1000_0000;
        let state = ControllerState::decode(&bytes).unwrap();
        assert!(state.fast_forward && !state.rewind && state.analog.is_none());
        assert_eq!(state.buttons, [5]);
    }
}
