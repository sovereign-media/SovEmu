//! Opus through the system libopus, at 48 kHz stereo.
//!
//! The encoder runs in `OPUS_APPLICATION_RESTRICTED_LOWDELAY` mode: CELT only, which drops
//! 2.5 ms of algorithmic delay and suits game music and effects better than the speech modes.
//! [`OpusEncoder::encode_frames`] encodes several short frames and joins them into one packet
//! (libopus's repacketizer), so a packet can carry any whole number of 5 ms frames.

use std::ffi::{CStr, c_int};
use std::ptr::NonNull;

use crate::{Error, OPUS_SAMPLE_RATE, ffi};

const CHANNELS: c_int = 2;
/// Large enough for any single Opus packet.
const MAX_PACKET: usize = 4000;

fn opus_error(op: &'static str, code: c_int) -> Error {
    // SAFETY: opus_strerror returns a static C string for any value.
    let msg = unsafe { CStr::from_ptr(ffi::opus_strerror(code)) };
    Error::Opus(op, msg.to_string_lossy().into_owned())
}

/// A stereo 48 kHz Opus encoder.
#[derive(Debug)]
pub struct OpusEncoder {
    enc: NonNull<ffi::OpusEncoder>,
    rp: NonNull<ffi::OpusRepacketizer>,
    out: Vec<u8>,
    /// The frames of one [`Self::encode_frames`] call, back to back, and where each ends.
    frames: Vec<u8>,
    ends: Vec<usize>,
}

// SAFETY: the encoder and repacketizer states are only used through `&mut self`.
unsafe impl Send for OpusEncoder {}

impl OpusEncoder {
    pub fn new(bitrate_bps: u32) -> Result<Self, Error> {
        let mut err: c_int = 0;
        // SAFETY: valid arguments; `err` is a valid out-parameter.
        let enc = unsafe {
            ffi::opus_encoder_create(
                OPUS_SAMPLE_RATE as i32,
                CHANNELS,
                ffi::OPUS_APPLICATION_RESTRICTED_LOWDELAY as c_int,
                &mut err,
            )
        };
        let enc = NonNull::new(enc).ok_or_else(|| opus_error("create", err))?;
        // SAFETY: no arguments; a null return is an allocation failure, handled below.
        let Some(rp) = NonNull::new(unsafe { ffi::opus_repacketizer_create() }) else {
            // SAFETY: created just above, destroyed once.
            unsafe { ffi::opus_encoder_destroy(enc.as_ptr()) };
            return Err(Error::Opus("create repacketizer", "out of memory".into()));
        };
        let encoder =
            Self { enc, rp, out: vec![0; MAX_PACKET], frames: Vec::new(), ends: Vec::new() };
        // SAFETY: OPUS_SET_BITRATE takes one opus_int32.
        let rc = unsafe {
            ffi::opus_encoder_ctl(
                encoder.enc.as_ptr(),
                ffi::OPUS_SET_BITRATE_REQUEST as c_int,
                bitrate_bps as i32,
            )
        };
        if rc != ffi::OPUS_OK as c_int {
            return Err(opus_error("set bitrate", rc));
        }
        Ok(encoder)
    }

    /// Encodes one frame of interleaved stereo samples. The frame must be a duration Opus
    /// supports: 2.5, 5, 10, 20, 40 or 60 ms (120 to 2880 samples per channel at 48 kHz).
    pub fn encode(&mut self, pcm: &[i16]) -> Result<Vec<u8>, Error> {
        let frame_size = (pcm.len() / CHANNELS as usize) as c_int;
        // SAFETY: `pcm` holds `frame_size` interleaved stereo frames; `out` holds MAX_PACKET.
        let n = unsafe {
            ffi::opus_encode(
                self.enc.as_ptr(),
                pcm.as_ptr(),
                frame_size,
                self.out.as_mut_ptr(),
                MAX_PACKET as i32,
            )
        };
        if n < 0 {
            return Err(opus_error("encode", n));
        }
        Ok(self.out[..n as usize].to_vec())
    }

    /// Encodes `pcm` (interleaved stereo) as consecutive frames of `frame_size` samples per
    /// channel and joins them into one packet. `pcm` must hold a whole number of frames, at most
    /// 120 ms in all (Opus's longest packet).
    pub fn encode_frames(&mut self, pcm: &[i16], frame_size: usize) -> Result<Vec<u8>, Error> {
        let frame_len = frame_size * CHANNELS as usize;
        if frame_len == 0 || pcm.is_empty() || !pcm.len().is_multiple_of(frame_len) {
            return Err(Error::Opus("encode", "not a whole number of frames".into()));
        }
        if pcm.len() == frame_len {
            return self.encode(pcm);
        }
        self.frames.clear();
        self.ends.clear();
        for frame in pcm.chunks_exact(frame_len) {
            let packet = self.encode(frame)?;
            self.frames.extend_from_slice(&packet);
            self.ends.push(self.frames.len());
        }
        // SAFETY: `rp` is a live repacketizer; init only resets its state.
        unsafe { ffi::opus_repacketizer_init(self.rp.as_ptr()) };
        let mut start = 0;
        for &end in &self.ends {
            let frame = &self.frames[start..end];
            // SAFETY: `frame` is one encoded packet; the repacketizer keeps a pointer to it, and
            // `self.frames` is not touched again until `opus_repacketizer_out` below.
            let rc = unsafe {
                ffi::opus_repacketizer_cat(self.rp.as_ptr(), frame.as_ptr(), frame.len() as i32)
            };
            if rc != ffi::OPUS_OK as c_int {
                return Err(opus_error("repacketize", rc));
            }
            start = end;
        }
        // The joined packet: the frames, a table of contents and a length for each frame.
        let mut out = vec![0u8; self.frames.len() + 2 * self.ends.len() + 16];
        // SAFETY: the frames catted above are still in `self.frames`; `out` holds `out.len()`.
        let n = unsafe {
            ffi::opus_repacketizer_out(self.rp.as_ptr(), out.as_mut_ptr(), out.len() as i32)
        };
        if n < 0 {
            return Err(opus_error("repacketize", n));
        }
        out.truncate(n as usize);
        Ok(out)
    }
}

impl Drop for OpusEncoder {
    fn drop(&mut self) {
        // SAFETY: created in `new`, destroyed once.
        unsafe {
            ffi::opus_repacketizer_destroy(self.rp.as_ptr());
            ffi::opus_encoder_destroy(self.enc.as_ptr());
        }
    }
}

/// A stereo 48 kHz Opus decoder, used by tests.
#[derive(Debug)]
pub struct OpusDecoder {
    dec: NonNull<ffi::OpusDecoder>,
}

// SAFETY: the decoder state is only used through `&mut self`.
unsafe impl Send for OpusDecoder {}

impl OpusDecoder {
    pub fn new() -> Result<Self, Error> {
        let mut err: c_int = 0;
        // SAFETY: valid arguments; `err` is a valid out-parameter.
        let dec = unsafe { ffi::opus_decoder_create(OPUS_SAMPLE_RATE as i32, CHANNELS, &mut err) };
        Ok(Self { dec: NonNull::new(dec).ok_or_else(|| opus_error("create decoder", err))? })
    }

    /// Decodes one packet into interleaved stereo samples.
    pub fn decode(&mut self, packet: &[u8]) -> Result<Vec<i16>, Error> {
        let mut pcm = vec![0i16; 5760 * CHANNELS as usize];
        // SAFETY: `packet` is readable; `pcm` holds 5760 stereo frames (120 ms, the maximum).
        let n = unsafe {
            ffi::opus_decode(
                self.dec.as_ptr(),
                packet.as_ptr(),
                packet.len() as i32,
                pcm.as_mut_ptr(),
                5760,
                0,
            )
        };
        if n < 0 {
            return Err(opus_error("decode", n));
        }
        pcm.truncate(n as usize * CHANNELS as usize);
        Ok(pcm)
    }
}

impl Drop for OpusDecoder {
    fn drop(&mut self) {
        // SAFETY: created in `new`, destroyed once.
        unsafe { ffi::opus_decoder_destroy(self.dec.as_ptr()) };
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn round_trips_a_10ms_frame() {
        let mut enc = OpusEncoder::new(128_000).unwrap();
        let mut dec = OpusDecoder::new().unwrap();
        let pcm: Vec<i16> = (0..480)
            .flat_map(|i| {
                let v =
                    ((i as f32 * 440.0 / 48_000.0 * std::f32::consts::TAU).sin() * 8000.0) as i16;
                [v, v]
            })
            .collect();
        for _ in 0..5 {
            let packet = enc.encode(&pcm).unwrap();
            assert!(!packet.is_empty() && packet.len() < 400, "{} bytes", packet.len());
            assert_eq!(dec.decode(&packet).unwrap().len(), 960);
        }
    }

    #[test]
    fn joins_5ms_frames_into_one_packet() {
        let mut enc = OpusEncoder::new(128_000).unwrap();
        let mut dec = OpusDecoder::new().unwrap();
        // 15 ms: what one emulated frame at 60 fps often sends.
        let pcm: Vec<i16> = (0..720)
            .flat_map(|i| {
                let v =
                    ((i as f32 * 440.0 / 48_000.0 * std::f32::consts::TAU).sin() * 8000.0) as i16;
                [v, v]
            })
            .collect();
        for _ in 0..5 {
            let packet = enc.encode_frames(&pcm, 240).unwrap();
            let pcm = dec.decode(&packet).unwrap();
            assert_eq!(pcm.len(), 720 * 2, "three 5 ms frames in one packet");
            assert!(pcm.iter().any(|&s| s.abs() > 1000), "the tone survived");
        }
        assert!(enc.encode_frames(&pcm[..200], 240).is_err(), "not a whole frame");
    }

    #[test]
    fn rejects_an_invalid_frame_size() {
        let mut enc = OpusEncoder::new(128_000).unwrap();
        assert!(matches!(enc.encode(&[0; 2 * 100]), Err(Error::Opus("encode", _))));
    }
}
