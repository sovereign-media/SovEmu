//! Encoding for the SovEmu stream.
//!
//! - [`yuv`]: a core's frame → I420, I444 or NV12 (BT.601, limited range), what the encoders take.
//! - [`vpx`]: VP9 (the stream's codec, sovereign-media/SovEmu#348) and VP8 (for the quality
//!   bench) through the system libvpx, tuned for real time: one pass, CBR, no lag, keyframes on
//!   demand; VP9 also in 4:4:4 (profile 1).
//! - [`opus`]: Opus through the system libopus, restricted-low-delay mode.
//! - [`audio`]: [`AudioEncoder`], which takes a core's 16-bit stereo at whatever rate it runs
//!   (32 040.5 Hz for a SNES), resamples to 48 kHz and sends each burst on at once as Opus packets of 5 ms frames.
//!
//! This crate knows nothing about libretro: it takes RGBA frames and interleaved samples.
//! Video is encoded at the console's native resolution; clients scale it up.

mod ffi;

pub mod audio;
pub mod opus;
pub mod vpx;
pub mod yuv;

pub use audio::{AudioEncoder, AudioPacket};
pub use opus::{OpusDecoder, OpusEncoder};
pub use vpx::{DecodedFrame, VpxCodec, VpxConfig, VpxDecoder, VpxEncoder};
pub use yuv::PixelLayout;

/// One encoded frame.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EncodedFrame {
    pub data: Vec<u8>,
    pub keyframe: bool,
}

/// Errors from the codec libraries.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Error {
    /// libvpx returned an error: the operation and libvpx's message.
    Vpx(&'static str, String),
    /// libopus returned an error: the operation and libopus's message.
    Opus(&'static str, String),
    /// The resampler could not be set up for this rate.
    Resampler(String),
    /// A frame's buffer does not match its stated size.
    BadFrame { expected: usize, actual: usize },
}

impl std::fmt::Display for Error {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Vpx(op, msg) => write!(f, "libvpx {op}: {msg}"),
            Self::Opus(op, msg) => write!(f, "libopus {op}: {msg}"),
            Self::Resampler(msg) => write!(f, "resampler: {msg}"),
            Self::BadFrame { expected, actual } => {
                write!(f, "frame buffer is {actual} bytes, expected {expected}")
            }
        }
    }
}

impl std::error::Error for Error {}

/// Opus and WebRTC audio run at 48 kHz.
pub const OPUS_SAMPLE_RATE: u32 = 48_000;
