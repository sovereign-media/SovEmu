//! From a core's audio to Opus packets.
//!
//! A core produces 16-bit interleaved stereo at its own rate (NES ≈ 48 000 or 44 100, SNES
//! 32 040.5 Hz, …) in frame-sized bursts. [`AudioEncoder`] resamples that to 48 kHz with a
//! polynomial resampler (cheap, and fine for console audio) and sends each burst on at once:
//! every whole 5 ms of it, as one Opus packet of 5 ms frames. Whatever is held back waits for
//! the next burst, a whole emulated frame later, and the player's jitter buffer sizes itself for
//! the latest sound, so little is held back: under 5 ms of encoder input and under a millisecond
//! of resampler input. Fixed 10 ms packets held back up to 10 ms, and 256-sample resampler
//! chunks up to 8 ms more. The resampler is the asynchronous kind, so a later phase can nudge
//! its ratio to track clock drift between the emulated and real time.

use audioadapter_buffers::direct::InterleavedSlice;
use rubato::{Async, FixedAsync, PolynomialDegree, Resampler};

use crate::opus::OpusEncoder;
use crate::{Error, OPUS_SAMPLE_RATE};

const CHANNELS: usize = 2;
/// Samples per channel in one Opus frame: 5 ms at 48 kHz.
pub const FRAME_SAMPLES: usize = 240;
/// The most frames one packet carries (60 ms); a longer burst becomes several packets.
const MAX_PACKET_FRAMES: usize = 12;
/// Input frames per resampler call: 32, a millisecond at the SNES rate, is the most that waits
/// for the next burst.
const CHUNK: usize = 32;

/// One Opus packet and its length.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AudioPacket {
    pub data: Vec<u8>,
    /// Samples per channel at 48 kHz: how far the packet moves the RTP clock.
    pub samples: usize,
}

/// Resamples a core's audio to 48 kHz and encodes each burst as Opus packets at once.
#[derive(Debug)]
pub struct AudioEncoder {
    input_rate: f64,
    resampler: Option<Box<Async<f32>>>,
    /// Interleaved input not yet resampled.
    pending_in: Vec<f32>,
    /// Interleaved 48 kHz output not yet encoded.
    pending_out: Vec<i16>,
    resampled: Vec<f32>,
    opus: OpusEncoder,
}

impl AudioEncoder {
    /// `input_rate` is the core's sample rate in Hz.
    pub fn new(input_rate: f64, bitrate_bps: u32) -> Result<Self, Error> {
        let mut encoder = Self {
            input_rate: 0.0,
            resampler: None,
            pending_in: Vec::new(),
            pending_out: Vec::new(),
            resampled: Vec::new(),
            opus: OpusEncoder::new(bitrate_bps)?,
        };
        encoder.set_input_rate(input_rate)?;
        Ok(encoder)
    }

    /// The core's sample rate this encoder expects.
    pub fn input_rate(&self) -> f64 {
        self.input_rate
    }

    /// Changes the input rate (the core changed its timing). Buffered audio is dropped.
    pub fn set_input_rate(&mut self, input_rate: f64) -> Result<(), Error> {
        if !(1_000.0..=384_000.0).contains(&input_rate) {
            return Err(Error::Resampler(format!("unsupported sample rate {input_rate}")));
        }
        self.input_rate = input_rate;
        self.pending_in.clear();
        self.pending_out.clear();
        self.resampler = if (input_rate - OPUS_SAMPLE_RATE as f64).abs() < 0.5 {
            None
        } else {
            let resampler = Async::<f32>::new_poly(
                OPUS_SAMPLE_RATE as f64 / input_rate,
                1.1,
                PolynomialDegree::Quintic,
                CHUNK,
                CHANNELS,
                FixedAsync::Input,
            )
            .map_err(|e| Error::Resampler(e.to_string()))?;
            self.resampled = vec![0.0; resampler.output_frames_max() * CHANNELS];
            Some(Box::new(resampler))
        };
        Ok(())
    }

    /// Feeds interleaved stereo samples at the input rate (one emulated frame's) and returns
    /// them as Opus packets, oldest first: usually one, of every whole [`FRAME_SAMPLES`] ready.
    pub fn push(&mut self, samples: &[i16]) -> Result<Vec<AudioPacket>, Error> {
        match &mut self.resampler {
            None => self.pending_out.extend_from_slice(samples),
            Some(resampler) => {
                self.pending_in.extend(samples.iter().map(|&s| s as f32 / 32_768.0));
                let mut consumed = 0;
                loop {
                    let needed = resampler.input_frames_next();
                    let available = (self.pending_in.len() - consumed) / CHANNELS;
                    if available < needed {
                        break;
                    }
                    let input = InterleavedSlice::new(
                        &self.pending_in[consumed..consumed + needed * CHANNELS],
                        CHANNELS,
                        needed,
                    )
                    .map_err(|e| Error::Resampler(e.to_string()))?;
                    let capacity = self.resampled.len() / CHANNELS;
                    let mut output =
                        InterleavedSlice::new_mut(&mut self.resampled, CHANNELS, capacity)
                            .map_err(|e| Error::Resampler(e.to_string()))?;
                    let (read, written) = resampler
                        .process_into_buffer(&input, &mut output, None)
                        .map_err(|e| Error::Resampler(e.to_string()))?;
                    consumed += read * CHANNELS;
                    self.pending_out.extend(
                        self.resampled[..written * CHANNELS]
                            .iter()
                            .map(|&s| (s * 32_768.0).clamp(-32_768.0, 32_767.0) as i16),
                    );
                }
                self.pending_in.drain(..consumed);
            }
        }

        let frame_len = FRAME_SAMPLES * CHANNELS;
        let ready = self.pending_out.len() / frame_len * frame_len;
        let mut packets = Vec::new();
        for pcm in self.pending_out[..ready].chunks(MAX_PACKET_FRAMES * frame_len) {
            packets.push(AudioPacket {
                data: self.opus.encode_frames(pcm, FRAME_SAMPLES)?,
                samples: pcm.len() / CHANNELS,
            });
        }
        self.pending_out.drain(..ready);
        Ok(packets)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::opus::OpusDecoder;

    fn tone(rate: f64, frames: usize, offset: usize) -> Vec<i16> {
        (offset..offset + frames)
            .flat_map(|i| {
                let v = ((i as f64 * 440.0 / rate * std::f64::consts::TAU).sin() * 8000.0) as i16;
                [v, v]
            })
            .collect()
    }

    /// Feeds `seconds` of audio at `rate` in 60 fps bursts; returns the packets produced.
    fn run(rate: f64, seconds: f64) -> Vec<AudioPacket> {
        let mut enc = AudioEncoder::new(rate, 128_000).unwrap();
        let mut packets = Vec::new();
        let mut fed = 0usize;
        for frame in 1..=(seconds * 60.0) as usize {
            let target = (frame as f64 * rate / 60.0) as usize;
            packets.extend(enc.push(&tone(rate, target - fed, fed)).unwrap());
            fed = target;
        }
        packets
    }

    fn samples(packets: &[AudioPacket]) -> usize {
        packets.iter().map(|p| p.samples).sum()
    }

    #[test]
    fn native_48k_passes_straight_through_a_packet_a_burst() {
        // 2 s at 48 kHz in 120 bursts of 800 samples: one packet each, of 15 or 20 ms (what is
        // held back is under 5 ms), and all but the last 5 ms frame's remainder sent.
        let packets = run(48_000.0, 2.0);
        assert_eq!(packets.len(), 120);
        assert!(packets.iter().all(|p| p.samples == 720 || p.samples == 960), "{packets:?}");
        assert!(96_000 - samples(&packets) < FRAME_SAMPLES);
    }

    #[test]
    fn resamples_snes_and_cd_rates_to_48k() {
        for rate in [32_040.5, 44_100.0] {
            let packets = run(rate, 2.0);
            assert_eq!(packets.len(), 120, "{rate} Hz: a packet a burst");
            // Within a frame and the resampler's own few samples of 96 000: little held back.
            let held = 96_000 - samples(&packets);
            assert!(held < FRAME_SAMPLES + 16, "{rate} Hz: {held} samples held back");
            let mut dec = OpusDecoder::new().unwrap();
            for p in &packets[60..64] {
                let pcm = dec.decode(&p.data).unwrap();
                assert_eq!(pcm.len(), p.samples * 2);
                assert!(p.samples.is_multiple_of(FRAME_SAMPLES));
                assert!(pcm.iter().any(|&s| s.abs() > 1000), "{rate} Hz: tone survived");
            }
        }
    }

    #[test]
    fn a_long_burst_is_split_into_packets_opus_can_carry() {
        // 200 ms at once (after a stall): 60 ms packets, then the rest.
        let mut enc = AudioEncoder::new(48_000.0, 128_000).unwrap();
        let packets = enc.push(&tone(48_000.0, 9_600, 0)).unwrap();
        let lens: Vec<usize> = packets.iter().map(|p| p.samples).collect();
        assert_eq!(lens, [2_880, 2_880, 2_880, 960]);
    }

    #[test]
    fn rejects_absurd_rates() {
        assert!(AudioEncoder::new(0.0, 128_000).is_err());
        assert!(AudioEncoder::new(f64::NAN, 128_000).is_err());
    }
}
