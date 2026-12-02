//! The shared examples in `vectors.json`, for this crate's tests.

use serde::Deserialize;

#[derive(Deserialize)]
pub(crate) struct Vectors {
    pub(crate) controller_state: Vec<Binary>,
    pub(crate) state_ack: Vec<Binary>,
    pub(crate) control_in: Vec<Text>,
    pub(crate) control_out: Vec<Text>,
}

#[derive(Deserialize)]
pub(crate) struct Binary {
    pub(crate) name: String,
    pub(crate) message: serde_json::Value,
    pub(crate) hex: String,
}

#[derive(Deserialize)]
pub(crate) struct Text {
    pub(crate) name: String,
    pub(crate) json: String,
}

impl Vectors {
    pub(crate) fn load() -> Self {
        serde_json::from_str(include_str!("../vectors.json")).expect("vectors.json parses")
    }
}

/// Bytes from hex, spaces ignored.
pub(crate) fn hex(text: &str) -> Vec<u8> {
    let digits: Vec<u8> = text.bytes().filter(|b| !b.is_ascii_whitespace()).collect();
    digits
        .chunks(2)
        .map(|pair| u8::from_str_radix(std::str::from_utf8(pair).unwrap(), 16).unwrap())
        .collect()
}
