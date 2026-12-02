//! Which video codec a client's session is sent, decided when it offers (sovereign-media/SovEmu#184).
//!
//! Each codec this server can encode and the client can decode is priced, in milliseconds a
//! frame, and the cheapest is sent.
//!
//! - **Encoding** is what the startup encoder test measured on this host
//!   (`sovemu_sessions::encoders`), for the encoder a session would get, at the tested picture
//!   size nearest the game's. An encoder that did not work there is never chosen, nor one for a
//!   game nearer the size it ran out of time at than any it finished.
//! - **Decoding** is what this device measured the last time it played with that codec
//!   (`decode_times`), when it has; until then it is judged from what the device declares
//!   ([`ClientCapabilities`]). A declared hardware decoder can still be the slow one (a TV's
//!   H.264 decoder took 23 ms a frame where its software VP8 took 4), so a measurement always
//!   replaces the judgement.
//!
//! VP9 is the only codec encoded (#348; VP8 and H.264, #336, were removed), so the choice comes
//! down to whether the client can take it: the machinery stays for the codecs to come. Prices
//! closer than [`TIE_MS`] are a tie, since a short test at startup is not that exact: a tie goes
//! to the codec encoded on the GPU (it leaves the CPU to the emulator), then to the one decoded
//! in hardware, then to [`ENCODED`]'s first.
//!
//! A plain function of its inputs, so it is tested with a table of devices and can be asked
//! again of a stored document.

use sovemu_sessions::encoders::{Encoder, EncoderTest};

use crate::capabilities::{ClientCapabilities, VideoCodec, VideoDecoder};

/// Prices within this of each other are a tie.
const TIE_MS: f64 = 1.0;
/// What a hardware decoder with a low-latency mode is taken to cost a frame, until measured.
const HARDWARE_DECODE_MS: f64 = 4.0;
/// What a hardware decoder without one adds: it may hold a frame back, at 60 a second.
const HELD_FRAME_MS: f64 = 16.7;
/// What a software decoder is taken to cost a 640×448 frame, until measured; other sizes in
/// proportion, within [`SOFTWARE_DECODE_RANGE_MS`].
const SOFTWARE_DECODE_MS: f64 = 6.0;
const SOFTWARE_DECODE_RANGE_MS: (f64, f64) = (2.0, 30.0);

/// The codecs the worker can encode, in the order a tie between equals falls.
const ENCODED: [VideoCodec; 1] = [VideoCodec::Vp9];

/// What the decision reads.
#[derive(Debug, Clone, Copy)]
pub(crate) struct Inputs<'a> {
    pub(crate) test: &'a EncoderTest,
    /// What the client sent with its offer, if it sent a document.
    pub(crate) capabilities: Option<&'a ClientCapabilities>,
    /// The client's offer (SDP): a codec it does not carry cannot be sent, whatever the
    /// document says (a browser may say it decodes H.264 and still not offer it).
    pub(crate) sdp: &'a str,
    /// What this device's decoder has measured, by codec name (`vp9`), in ms a frame.
    pub(crate) measured: &'a [(String, f64)],
    /// The game's picture, in pixels.
    pub(crate) size: (u32, u32),
}

/// The decision: the codec to tell the worker for this client, and why, in a line.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct Choice {
    pub(crate) codec: Option<VideoCodec>,
    pub(crate) reason: String,
}

/// One codec priced for a client.
struct Priced<'a> {
    codec: VideoCodec,
    encoder: &'a Encoder,
    encode_ms: f64,
    decoder: &'a VideoDecoder,
    decode_ms: f64,
    measured: bool,
}

impl Priced<'_> {
    fn total(&self) -> f64 {
        self.encode_ms + self.decode_ms
    }

    /// Lower wins a tie: encoded on the GPU, then decoded in hardware, then [`ENCODED`]'s first.
    fn tie_rank(&self) -> (bool, bool, bool) {
        (!self.encoder.hardware, !self.decoder.hardware, self.codec != ENCODED[0])
    }

    fn describe(&self) -> String {
        let decode = if self.measured {
            "measured".to_owned()
        } else {
            let how = if self.decoder.hardware { "hardware" } else { "software" };
            let latency = if self.decoder.low_latency { ", low latency" } else { "" };
            format!("declared {how}{latency}")
        };
        format!(
            "{} on {}: {:.1} ms to encode + {:.1} ms to decode ({decode}) = {:.1} ms",
            self.codec.name(),
            self.encoder.encoder,
            self.encode_ms,
            self.decode_ms,
            self.total()
        )
    }
}

/// Whether an offer (SDP) carries `codec`: an `a=rtpmap` line naming it.
fn offered(sdp: &str, codec: VideoCodec) -> bool {
    let name = format!(" {}/90000", codec.name());
    sdp.lines().any(|line| {
        let line = line.trim().to_ascii_lowercase();
        line.starts_with("a=rtpmap:") && line.ends_with(&name)
    })
}

/// The encoder a session would get for `codec`, if one works: VP8 and VP9 are libvpx's. No
/// other codec is encoded.
fn session_encoder(test: &EncoderTest, codec: VideoCodec) -> Option<&Encoder> {
    let working = |name: &str| {
        test.encoders.iter().find(|e| e.codec == codec.name() && e.encoder == name && e.works)
    };
    match codec {
        VideoCodec::Vp9 => working("libvpx"),
        _ => None,
    }
}

/// What `encoder` took a frame at the tested size nearest `size`, by area. `None` when `size`
/// is nearer the size it ran out of time at: it cannot keep up with this game.
fn encode_ms(encoder: &Encoder, size: (u32, u32)) -> Option<f64> {
    let pixels = f64::from(size.0) * f64::from(size.1);
    let distance = |(w, h): (u32, u32)| (f64::from(w) * f64::from(h) - pixels).abs();
    let nearest = encoder
        .timings
        .iter()
        .min_by(|a, b| distance((a.width, a.height)).total_cmp(&distance((b.width, b.height))));
    if let (Some(slow), Some(t)) = (encoder.too_slow_at, nearest)
        && distance(slow) < distance((t.width, t.height))
    {
        return None;
    }
    Some(nearest.map_or(0.0, |t| t.mean_ms))
}

/// What a decoder is taken to cost a frame of `size` from what the device declares of it.
fn declared_decode_ms(decoder: &VideoDecoder, size: (u32, u32)) -> f64 {
    if decoder.hardware {
        HARDWARE_DECODE_MS + if decoder.low_latency { 0.0 } else { HELD_FRAME_MS }
    } else {
        let scale = f64::from(size.0) * f64::from(size.1) / (640.0 * 448.0);
        (SOFTWARE_DECODE_MS * scale).clamp(SOFTWARE_DECODE_RANGE_MS.0, SOFTWARE_DECODE_RANGE_MS.1)
    }
}

pub(crate) fn choose(i: &Inputs<'_>) -> Choice {
    let vp9 = |reason: &str| Choice { codec: Some(VideoCodec::Vp9), reason: reason.to_owned() };
    let Some(capabilities) = i.capabilities else {
        return vp9("the client sent no capabilities: VP9, the only codec");
    };
    if i.test.encoders.is_empty() {
        return vp9("the startup encoder test gave no answer: VP9, the only codec");
    }

    let mut priced: Vec<Priced<'_>> = ENCODED
        .iter()
        .filter(|&&codec| offered(i.sdp, codec))
        .filter_map(|&codec| {
            let decoder = capabilities.video_decoders.iter().find(|d| d.codec == codec)?;
            let encoder = session_encoder(i.test, codec)?;
            let measured = i.measured.iter().find(|(name, _)| name == codec.name()).map(|m| m.1);
            Some(Priced {
                codec,
                encoder,
                encode_ms: encode_ms(encoder, i.size)?,
                decoder,
                decode_ms: measured.unwrap_or_else(|| declared_decode_ms(decoder, i.size)),
                measured: measured.is_some(),
            })
        })
        .collect();
    if priced.is_empty() {
        return vp9("the client did not offer VP9, or say it decodes it: VP9, the only codec");
    }
    let cheapest = priced.iter().map(Priced::total).fold(f64::INFINITY, f64::min);
    // The cheapest and everything within a tie of it, then the tie's order.
    priced.sort_by(|a, b| {
        let beyond = |p: &Priced<'_>| p.total() - cheapest > TIE_MS;
        let tie = |p: &Priced<'_>| if beyond(p) { (true, true, true) } else { p.tie_rank() };
        (beyond(a), tie(a)).cmp(&(beyond(b), tie(b))).then(a.total().total_cmp(&b.total()))
    });
    let reason = priced.iter().map(Priced::describe).collect::<Vec<_>>().join("; ");
    Choice { codec: Some(priced[0].codec), reason }
}

#[cfg(test)]
mod tests {
    use sovemu_sessions::encoders::Timing;

    use super::*;
    use crate::capabilities::tests::mi_tv;
    use crate::capabilities::{Display, VERSION};

    fn encoder(codec: &str, name: &str, hardware: bool, works: bool, ms_at_448p: f64) -> Encoder {
        let timing = |width, height, scale: f64| Timing {
            width,
            height,
            frames: 60,
            mean_ms: ms_at_448p * scale,
            p95_ms: ms_at_448p * scale * 1.2,
        };
        Encoder {
            codec: codec.into(),
            encoder: name.into(),
            hardware,
            threads: (!hardware).then_some(1),
            works,
            error: (!works).then(|| "it did not open".into()),
            timings: if works {
                vec![timing(256, 224, 0.3), timing(640, 448, 1.0), timing(1280, 720, 3.0)]
            } else {
                Vec::new()
            },
            too_slow_at: None,
        }
    }

    fn test_of(encoders: Vec<Encoder>) -> EncoderTest {
        EncoderTest { encoders, took_ms: 1000, note: None, tested_at: None }
    }

    /// A server's test: libvpx's VP9, working.
    fn server() -> EncoderTest {
        test_of(vec![encoder("vp9", "libvpx", false, true, 3.0)])
    }

    fn decoder(codec: VideoCodec, hardware: bool, low_latency: bool) -> VideoDecoder {
        VideoDecoder { codec, hardware, low_latency, name: None }
    }

    fn device(decoders: Vec<VideoDecoder>) -> ClientCapabilities {
        ClientCapabilities {
            version: VERSION,
            video_decoders: decoders,
            display: Display { width: 1920, height: 1080, refresh_hz: 60.0 },
        }
    }

    fn inputs<'a>(
        test: &'a EncoderTest,
        capabilities: Option<&'a ClientCapabilities>,
        measured: &'a [(String, f64)],
    ) -> Inputs<'a> {
        Inputs { test, capabilities, sdp: OFFER, measured, size: (640, 448) }
    }

    /// An offer's video codecs, as libwebrtc writes them.
    const OFFER: &str = "v=0\r\nm=video 9 UDP/TLS/RTP/SAVPF 96 98\r\na=rtpmap:96 VP8/90000\r\na=rtpmap:98 VP9/90000\r\n";
    const VP8_ONLY: &str = "v=0\r\nm=video 9 UDP/TLS/RTP/SAVPF 96\r\na=rtpmap:96 VP8/90000\r\n";

    /// An Android device that decodes VP9 in software, as the app's own decoder does.
    fn phone() -> ClientCapabilities {
        device(vec![decoder(VideoCodec::Vp9, false, true), decoder(VideoCodec::Vp8, false, true)])
    }

    #[test]
    fn a_client_with_no_document_or_a_server_with_no_test_gets_vp9() {
        let test = server();
        let choice = choose(&inputs(&test, None, &[]));
        assert_eq!(choice.codec, Some(VideoCodec::Vp9));
        assert!(choice.reason.contains("no capabilities"));
        let unanswered = EncoderTest { note: Some("timed out".into()), ..EncoderTest::default() };
        let tv = mi_tv();
        let choice = choose(&inputs(&unanswered, Some(&tv), &[]));
        assert_eq!(choice.codec, Some(VideoCodec::Vp9));
        assert!(choice.reason.contains("gave no answer"));
    }

    #[test]
    fn vp9_is_priced_from_what_the_device_declares_until_it_measures() {
        // The Mi TV declares hardware VP9 with a low-latency mode, and others VP9 does not use.
        let (test, tv) = (server(), mi_tv());
        let measured = [("h264".to_owned(), 23.0), ("vp8".to_owned(), 7.0)];
        for measured in [&measured[..], &[]] {
            let choice = choose(&inputs(&test, Some(&tv), measured));
            assert_eq!(choice.codec, Some(VideoCodec::Vp9));
            assert_eq!(
                choice.reason,
                "vp9 on libvpx: 3.0 ms to encode + 4.0 ms to decode (declared hardware, low \
                 latency) = 7.0 ms"
            );
        }
        // A measurement replaces what the device declares.
        let measured = [("vp9".to_owned(), 6.9)];
        let choice = choose(&inputs(&test, Some(&tv), &measured));
        assert!(choice.reason.contains("6.9 ms to decode (measured)"), "{}", choice.reason);
    }

    #[test]
    fn an_offer_or_a_document_without_vp9_still_gets_an_answer_to_refuse() {
        // The worker refuses video it has no codec in common for; the reason says why.
        let test = server();
        let vp8_only = device(vec![decoder(VideoCodec::Vp8, false, true)]);
        let choice = choose(&inputs(&test, Some(&vp8_only), &[]));
        assert_eq!(choice.codec, Some(VideoCodec::Vp9));
        assert!(choice.reason.contains("did not offer VP9"), "{}", choice.reason);
        let choice = choose(&Inputs { sdp: VP8_ONLY, ..inputs(&test, Some(&phone()), &[]) });
        assert!(choice.reason.contains("did not offer VP9"), "{}", choice.reason);
    }

    #[test]
    fn an_encoder_that_does_not_work_or_is_too_slow_is_not_priced() {
        let phone = phone();
        let broken = test_of(vec![encoder("vp9", "libvpx", false, false, 0.0)]);
        let choice = choose(&inputs(&broken, Some(&phone), &[]));
        assert!(choice.reason.contains("did not offer VP9"), "{}", choice.reason);
        // VP9 finished 256×224 and 640×448 and ran out of time at 1280×720.
        let mut vp9 = encoder("vp9", "libvpx", false, true, 3.0);
        vp9.timings.truncate(2);
        vp9.too_slow_at = Some((1280, 720));
        let slow = test_of(vec![vp9]);
        let at = |size| choose(&Inputs { size, ..inputs(&slow, Some(&phone), &[]) }).reason;
        assert!(at((512, 448)).starts_with("vp9 on libvpx"), "{}", at((512, 448)));
        assert!(at((1280, 720)).contains("did not offer VP9"), "{}", at((1280, 720)));
    }

    #[test]
    fn a_picture_is_priced_at_the_tested_size_nearest_its_own() {
        let (test, phone) = (server(), phone());
        let at = |size| choose(&Inputs { size, ..inputs(&test, Some(&phone), &[]) }).reason;
        // A SNES picture: the 256×224 timing, and a small software decode.
        assert!(
            at((256, 239)).starts_with("vp9 on libvpx: 0.9 ms to encode + 2.0 ms to decode"),
            "{}",
            at((256, 239))
        );
        // 720p: three times the 448p timing, and a larger decode.
        assert!(
            at((1280, 720)).starts_with("vp9 on libvpx: 9.0 ms to encode + 19.3 ms"),
            "{}",
            at((1280, 720))
        );
    }
}
