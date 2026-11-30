//! The session's video encoder: VP9 through libvpx, on the CPU (sovereign-media/SovEmu#348).
//!
//! VP9 is the only codec: on SovEmu's clips it needs about half VP8's bits for a 3D game's
//! picture, and in 4:4:4 (profile 1) it sends a 2D game every pixel's colour with no 2× pre-scale
//! (#342). VP8 and H.264 (#336) were removed. A system sent with the pre-scale goes in 4:4:4 to a
//! client that takes it, unscaled, and in 4:2:0, doubled, to one that does not; the encoder
//! belongs to the session (it outlives clients), so a client that needs the other gets a new
//! encoder, starting with a keyframe.

use sovemu_media::{EncodedFrame, PixelLayout, VpxConfig, VpxEncoder};
use sovemu_protocol::VideoPath;
use sovemu_retro_host::{PixelFormat, VideoFrame};

/// Keeps a frame the core drew as the picture to encode, as it came: the encoder converts
/// straight from the core's format (or takes a GPU core's I420 as it is).
pub(crate) fn keep_picture(frame: &VideoFrame, picture: &mut VideoFrame) {
    picture.clone_from(frame);
}

/// The encoder's name for a packed format; `None` for I420, which is not packed pixels.
fn layout(format: PixelFormat) -> Option<PixelLayout> {
    Some(match format {
        PixelFormat::Rgba8888 => PixelLayout::Rgba8888,
        PixelFormat::Xrgb8888 => PixelLayout::Xrgb8888,
        PixelFormat::Rgb565 => PixelLayout::Rgb565,
        PixelFormat::Rgb1555 => PixelLayout::Rgb1555,
        PixelFormat::I420 => return None,
    })
}

/// A video codec the worker can send: VP9 alone, the enum kept for the codecs to come.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum VideoCodec {
    Vp9,
}

impl VideoCodec {
    pub(crate) fn name(self) -> &'static str {
        match self {
            Self::Vp9 => "vp9",
        }
    }
}

/// The codec the server chose for a client (`vp9`), from the offer's IPC message.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(crate) enum CodecSetting {
    #[default]
    Auto,
    Only(VideoCodec),
}

impl std::str::FromStr for CodecSetting {
    type Err = String;
    fn from_str(s: &str) -> Result<Self, Self::Err> {
        Ok(match s.trim() {
            "" | "auto" => Self::Auto,
            "vp9" => Self::Only(VideoCodec::Vp9),
            "vp8" => return Err("VP8 was removed (sovereign-media/SovEmu#348): vp9".into()),
            "h264" => return Err("H.264 was removed (sovereign-media/SovEmu#336): vp9".into()),
            other => return Err(format!("unknown video codec {other:?} (vp9)")),
        })
    }
}

impl CodecSetting {
    /// The codec to send, given whether the client's offer has VP9.
    fn pick(self, vp9: bool) -> Option<VideoCodec> {
        match self {
            Self::Auto | Self::Only(VideoCodec::Vp9) if vp9 => Some(VideoCodec::Vp9),
            _ => None,
        }
    }
}

/// What the session's encoder is made with.
#[derive(Debug, Clone)]
pub(crate) struct VideoSettings {
    pub(crate) bitrate_kbps: u32,
    pub(crate) fps: u32,
    pub(crate) keyframe_interval: u32,
    /// Pictures are scaled up this many times (1 or 2) by repeating pixels before encoding
    /// (`SovEmu__Systems__<id>__Prescale`), while the result fits [`PRESCALE_MAX`].
    pub(crate) prescale: u32,
    /// VP9's speed, `cpu_used`: real time runs 5 to 9, faster the higher
    /// (`SovEmu__Streaming__Video__CpuUsed`).
    pub(crate) cpu_used: i32,
    /// The lowest quantizer (`SovEmu__Streaming__Video__MinQuantizer`).
    pub(crate) min_quantizer: u32,
    /// Threads a frame is encoded on (`SovEmu__Streaming__Video__Threads`).
    pub(crate) threads: u32,
    /// Tuned for screen content (flat colour, sharp edges) rather than camera pictures: the
    /// system's (`SovEmu__Streaming__Video__ScreenContent`, on for the 2D systems).
    pub(crate) screen_content: bool,
    /// libvpx's error-resilient mode, which in VP9 also turns off probability adaptation
    /// (`SovEmu__Streaming__Video__ErrorResilient`).
    pub(crate) error_resilient: bool,
    /// Offer 4:4:4 (profile 1) and send it, unscaled, to a client that accepts it, on a system
    /// sent with the pre-scale (`SovEmu__Streaming__Video__Chroma444`).
    pub(crate) chroma_444: bool,
}

/// The largest picture a pre-scale makes, width by height: a PC Engine's 352×240 doubled, the
/// largest measured (sovereign-media/SovEmu#266). A frame larger than half of it (a SNES game's
/// 512×448 hi-res screens, a PlayStation's 368-wide and 640×480 modes) is encoded at its own
/// size: four times its pixels were never measured, and such a frame already has a pixel per
/// chroma sample's worth of detail to spare. A SNES game switching to hi-res then keeps its
/// stream's size, 512×448 either way.
const PRESCALE_MAX: (u32, u32) = (704, 480);

/// The session's encoder. Both codecs are libvpx's, which knows which it runs.
enum Encoder {
    Vpx(VpxEncoder),
}

pub(crate) struct Video {
    settings: VideoSettings,
    /// The codec allowed for the client being answered: the server's choice for it, if any.
    client_codec: CodecSetting,
    encoder: Encoder,
    /// The encoder sends 4:4:4 (VP9 profile 1): a colour for every pixel, so no pre-scale.
    full_chroma: bool,
    /// The encoder last logged, so a change (a fallback) is logged once.
    logged: Option<&'static str>,
    /// The pre-scaled picture, kept between frames (empty at a prescale of 1).
    scaled: Vec<u8>,
    /// An I420 picture as RGBA, for the pre-scale (empty unless one needed it).
    unpacked: Vec<u8>,
}

impl Video {
    pub(crate) fn new(settings: VideoSettings) -> Self {
        let encoder = Self::make(&settings, VideoCodec::Vp9, false, settings.bitrate_kbps);
        Self {
            client_codec: CodecSetting::Auto,
            settings,
            encoder,
            full_chroma: false,
            logged: None,
            scaled: Vec::new(),
            unpacked: Vec::new(),
        }
    }

    fn make(
        settings: &VideoSettings,
        codec: VideoCodec,
        full_chroma: bool,
        bitrate_kbps: u32,
    ) -> Encoder {
        let config = VpxConfig {
            bitrate_kbps,
            fps: settings.fps,
            keyframe_interval: settings.keyframe_interval,
            min_quantizer: settings.min_quantizer,
            threads: settings.threads,
            screen_content: u8::from(settings.screen_content),
            cpu_used: settings.cpu_used,
            error_resilient: settings.error_resilient,
            chroma_444: full_chroma,
            ..VpxConfig::default()
        };
        match codec {
            VideoCodec::Vp9 => Encoder::Vpx(VpxEncoder::vp9(config)),
        }
    }

    /// The codec the next client may be sent: the server's choice for it, if any.
    pub(crate) fn allow_for_client(&mut self, codecs: CodecSetting) {
        self.client_codec = codecs;
    }

    pub(crate) fn codec(&self) -> VideoCodec {
        VideoCodec::Vp9
    }

    /// Picks the codec for a client whose offer has VP9 in 4:2:0 (`vp9`) or 4:4:4 (`vp9_444`),
    /// making a new encoder if the last client had the other. `None`: no VP9 in its offer.
    pub(crate) fn negotiate(&mut self, vp9: bool, vp9_444: bool) -> Option<VideoCodec> {
        let codec = self.client_codec.pick(vp9 || vp9_444)?;
        let full_chroma = vp9_444 && self.offers_444();
        if full_chroma != self.full_chroma {
            self.encoder = Self::make(&self.settings, codec, full_chroma, self.bitrate_kbps());
            self.full_chroma = full_chroma;
            self.logged = None;
        }
        Some(codec)
    }

    /// Whether answers offer VP9 in 4:4:4 (profile 1): the setting asks, and the session's
    /// system is one sent with the 2× pre-scale (the 2D ones, by default), which 4:4:4 replaces.
    /// A 3D system's frames come from the GPU already in 4:2:0, so 4:4:4 would cost more to
    /// encode and decode for no colour the picture still has.
    pub(crate) fn offers_444(&self) -> bool {
        self.settings.chroma_444 && self.settings.prescale > 1
    }

    /// Whether the stream is 4:4:4 (VP9 profile 1).
    pub(crate) fn full_chroma(&self) -> bool {
        self.full_chroma
    }

    pub(crate) fn bitrate_kbps(&self) -> u32 {
        match &self.encoder {
            Encoder::Vpx(e) => e.config().bitrate_kbps,
        }
    }

    /// The encoder in use: `libvpx`, for VP8 and VP9 alike. `None` is for an encoder that picks
    /// its backend on its first frame and has not yet.
    pub(crate) fn encoder_name(&self) -> Option<&'static str> {
        match &self.encoder {
            Encoder::Vpx(_) if self.full_chroma => Some("libvpx 4:4:4"),
            Encoder::Vpx(_) => Some("libvpx"),
        }
    }

    /// How many times a `width`×`height` picture is scaled up before it is encoded: never in
    /// 4:4:4, which keeps every pixel's colour without it.
    fn scale(&self, width: u32, height: u32) -> u32 {
        if self.full_chroma {
            return 1;
        }
        let p = self.settings.prescale.max(1);
        if p > 1 && width * p <= PRESCALE_MAX.0 && height * p <= PRESCALE_MAX.1 { p } else { 1 }
    }

    /// The video half of the pipeline the client and the server are told about.
    pub(crate) fn path(&self, width: u32, height: u32, fps: f64) -> VideoPath {
        // Nothing encodes on a GPU, or falls back from one, today.
        let (hardware, fallbacks) = match &self.encoder {
            Encoder::Vpx(_) => (false, Vec::new()),
        };
        VideoPath {
            codec: self.codec().name().into(),
            encoder: self.encoder_name().unwrap_or_default().into(),
            hardware,
            fallbacks,
            width: width * self.scale(width, height),
            height: height * self.scale(width, height),
            fps: (fps * 100.0).round() / 100.0,
            // The session's, which knows what the player was last told.
            kbps: 0,
            limited_by: String::new(),
            estimate_kbps: 0,
        }
    }

    pub(crate) fn request_keyframe(&mut self) {
        match &mut self.encoder {
            Encoder::Vpx(e) => e.request_keyframe(),
        }
    }

    /// Whether changing the bitrate reopens the encoder (with a keyframe), as hardware encoders
    /// that take their rate control at open do. libvpx changes it in place.
    pub(crate) fn rate_change_reopens(&self) -> bool {
        match &self.encoder {
            Encoder::Vpx(_) => false,
        }
    }

    pub(crate) fn set_bitrate(&mut self, kbps: u32) -> Result<(), sovemu_media::Error> {
        match &mut self.encoder {
            Encoder::Vpx(e) => e.set_bitrate(kbps),
        }
    }

    /// Encodes a picture [`keep_picture`] kept: packed pixels in any of the cores' formats,
    /// converted straight into the encoder, or I420 copied in (unless it is to be pre-scaled,
    /// which works on packed pixels).
    pub(crate) fn encode_picture(
        &mut self,
        picture: &VideoFrame,
    ) -> Result<Option<EncodedFrame>, sovemu_media::Error> {
        let (width, height) = (picture.width, picture.height);
        if let Some(layout) = layout(picture.format) {
            return self.encode_packed(&picture.data, layout, width, height);
        }
        // 4:4:4 takes packed pixels: a GPU core's I420 has already lost the colour it would keep,
        // but is sent as RGBA all the same.
        if self.scale(width, height) > 1 || self.full_chroma {
            let mut rgba = std::mem::take(&mut self.unpacked);
            picture.write_rgba8(&mut rgba);
            let encoded = self.encode(&rgba, width, height);
            self.unpacked = rgba;
            return encoded;
        }
        let encoded = match &mut self.encoder {
            Encoder::Vpx(e) => e.encode_i420(&picture.data, width, height),
        }?;
        self.log_encoder();
        Ok(encoded)
    }

    /// Encodes tightly packed RGBA.
    pub(crate) fn encode(
        &mut self,
        rgba: &[u8],
        width: u32,
        height: u32,
    ) -> Result<Option<EncodedFrame>, sovemu_media::Error> {
        self.encode_packed(rgba, PixelLayout::Rgba8888, width, height)
    }

    /// Encodes packed pixels in `layout`, pre-scaled first if the setting asks.
    fn encode_packed(
        &mut self,
        pixels: &[u8],
        layout: PixelLayout,
        width: u32,
        height: u32,
    ) -> Result<Option<EncodedFrame>, sovemu_media::Error> {
        let (pixels, width, height) = match self.scale(width, height) {
            2 => {
                let bpp = layout.bytes_per_pixel();
                prescale_2x(pixels, bpp, width as usize, height as usize, &mut self.scaled);
                (self.scaled.as_slice(), width * 2, height * 2)
            }
            _ => (pixels, width, height),
        };
        let encoded = match &mut self.encoder {
            Encoder::Vpx(e) => e.encode_pixels(pixels, layout, width, height),
        }?;
        self.log_encoder();
        Ok(encoded)
    }

    /// Logs the encoder the first time it is used, and again when it changes (a fallback).
    fn log_encoder(&mut self) {
        let name = self.encoder_name();
        if name.is_some() && name != self.logged {
            self.logged = name;
            tracing::info!(
                codec = self.codec().name(),
                encoder = name.unwrap_or_default(),
                hardware = false,
                "video encoder"
            );
        }
    }
}

/// Scales tightly packed pixels of `bpp` bytes up 2× by repeating each into a 2×2 block.
fn prescale_2x(pixels: &[u8], bpp: usize, width: usize, height: usize, out: &mut Vec<u8>) {
    out.clear();
    out.reserve(width * height * bpp * 4);
    for row in pixels.chunks_exact(width * bpp).take(height) {
        let start = out.len();
        for pixel in row.chunks_exact(bpp) {
            out.extend_from_slice(pixel);
            out.extend_from_slice(pixel);
        }
        out.extend_from_within(start..);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn vp9_is_sent_to_a_client_that_offers_it_and_the_old_codecs_are_refused() {
        for setting in ["auto", "", "vp9"] {
            let codecs: CodecSetting = setting.parse().unwrap();
            assert_eq!(codecs.pick(true), Some(VideoCodec::Vp9), "{setting:?}");
            assert_eq!(codecs.pick(false), None, "{setting:?}: a client without VP9 gets nothing");
        }
        for removed in ["vp8", "h264"] {
            let e = removed.parse::<CodecSetting>().unwrap_err();
            assert!(e.contains("removed"), "{e}");
        }
        assert!("av1".parse::<CodecSetting>().is_err());
    }

    /// One thread: on several, libvpx does not make the same stream twice.
    fn settings() -> VideoSettings {
        VideoSettings {
            bitrate_kbps: 1000,
            fps: 60,
            keyframe_interval: 600,
            prescale: 1,
            cpu_used: 6,
            min_quantizer: 2,
            threads: 1,
            screen_content: true,
            error_resilient: false,
            chroma_444: true,
        }
    }

    #[test]
    fn prescale_2x_makes_each_pixel_a_block() {
        let rgba = [1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13, 14, 15, 16];
        let mut out = Vec::new();
        prescale_2x(&rgba, 4, 2, 2, &mut out);
        let p = |i: u8| [i * 4 + 1, i * 4 + 2, i * 4 + 3, i * 4 + 4];
        let row = |a: u8, b: u8| [p(a), p(a), p(b), p(b)].concat();
        assert_eq!(out, [row(0, 1), row(0, 1), row(2, 3), row(2, 3)].concat());
    }

    #[test]
    fn a_prescaled_stream_is_twice_the_size_and_says_so() {
        let mut video = Video::new(VideoSettings { prescale: 2, ..settings() });
        let rgba = [200u8, 30, 30, 255].repeat(64 * 48);
        let frame = video.encode(&rgba, 64, 48).unwrap().expect("a frame");
        let pic = sovemu_media::VpxDecoder::vp9().unwrap().decode(&frame.data);
        assert_eq!(pic.unwrap().map(|p| (p.width, p.height)), Some((128, 96)));
        let path = video.path(64, 48, 60.0);
        assert_eq!((path.width, path.height), (128, 96));
        assert_eq!((path.codec.as_str(), path.encoder.as_str()), ("vp9", "libvpx"));
    }

    #[test]
    fn only_frames_that_fit_once_doubled_are_prescaled() {
        let video = Video::new(VideoSettings { prescale: 2, ..settings() });
        // NES, SNES, GBA, Game Boy, Genesis (and PAL), PC Engine.
        for (w, h) in
            [(256, 240), (256, 224), (240, 160), (160, 144), (320, 224), (320, 240), (352, 240)]
        {
            assert_eq!(video.scale(w, h), 2, "{w}×{h}");
        }
        // SNES hi-res, and its interlaced-only and wide-only modes; a PlayStation's 368-wide and
        // 640×480 modes.
        for (w, h) in [(512, 448), (256, 448), (512, 224), (368, 240), (640, 480)] {
            assert_eq!(video.scale(w, h), 1, "{w}×{h}");
        }
        let path = video.path(512, 448, 60.0);
        assert_eq!((path.width, path.height), (512, 448), "hi-res keeps the 2× stream's size");
        let off = Video::new(settings());
        assert_eq!(off.scale(160, 144), 1);
    }

    #[test]
    fn an_i420_picture_encodes_as_its_rgba_does_prescaled_or_not() {
        for prescale in [1, 2] {
            let video = || Video::new(VideoSettings { prescale, ..settings() });
            let (mut from_rgba, mut from_i420) = (video(), video());
            // Flat colour in 2×2 blocks: I420 loses nothing, so the two pictures are the same.
            let rgba: Vec<u8> = (0..32 * 24)
                .flat_map(|i| {
                    let (x, y) = ((i % 32) / 2, (i / 32) / 2);
                    [(x * 16) as u8, (y * 20) as u8, 90, 255]
                })
                .collect();
            let drawn = VideoFrame {
                width: 32,
                height: 24,
                format: PixelFormat::Rgba8888,
                data: rgba.clone(),
            };
            let i420 = VideoFrame {
                width: 32,
                height: 24,
                format: PixelFormat::I420,
                data: i420_of(&rgba, 32, 24),
            };
            let mut kept = VideoFrame::default();
            keep_picture(&drawn, &mut kept);
            assert_eq!(kept, drawn, "a drawn frame is kept as it came");
            keep_picture(&i420, &mut kept);
            assert_eq!(kept, i420, "I420 is kept as it is");
            let a = from_rgba.encode(&rgba, 32, 24).unwrap();
            let b = from_i420.encode_picture(&kept).unwrap();
            assert_eq!(a.is_some(), b.is_some(), "prescale {prescale}");
            if prescale == 1 {
                assert_eq!(a, b, "the same stream from either");
            }
        }
    }

    #[test]
    fn a_picture_encodes_from_the_cores_format_as_from_its_rgba() {
        let (w, h) = (33u32, 21u32);
        for format in [
            PixelFormat::Rgba8888,
            PixelFormat::Xrgb8888,
            PixelFormat::Rgb565,
            PixelFormat::Rgb1555,
        ] {
            for prescale in [1, 2] {
                let video = || Video::new(VideoSettings { prescale, ..settings() });
                let len = (w * h) as usize * format.bytes_per_pixel();
                let data = (0..len).map(|i| (i.wrapping_mul(2_654_435_761) >> 11) as u8).collect();
                let frame = VideoFrame { width: w, height: h, format, data };
                let (mut direct, mut via_rgba) = (video(), video());
                for _ in 0..3 {
                    let a = direct.encode_picture(&frame).unwrap();
                    let b = via_rgba.encode(&frame.to_rgba8(), w, h).unwrap();
                    assert_eq!(a, b, "{format:?} at prescale {prescale}");
                }
            }
        }
    }

    fn i420_of(rgba: &[u8], w: usize, h: usize) -> Vec<u8> {
        use sovemu_media::yuv::{I420Planes, chroma_len, rgba_to_i420};
        let (cw, ch) = (chroma_len(w), chroma_len(h));
        let (mut y, mut u, mut v) = (vec![0; w * h], vec![0; cw * ch], vec![0; cw * ch]);
        let planes =
            I420Planes { y: &mut y, y_stride: w, u: &mut u, u_stride: cw, v: &mut v, v_stride: cw };
        rgba_to_i420(rgba, w, h, planes);
        [y, u, v].concat()
    }

    #[test]
    fn the_bitrate_is_kept_and_a_client_without_vp9_gets_nothing() {
        let mut video = Video::new(settings());
        assert_eq!(video.codec(), VideoCodec::Vp9);
        video.set_bitrate(700).unwrap();
        video.allow_for_client("vp9".parse().unwrap());
        assert_eq!(video.negotiate(true, false), Some(VideoCodec::Vp9));
        assert_eq!(video.negotiate(false, false), None, "no VP9 in the offer: no video");
        assert_eq!(video.bitrate_kbps(), 700);
        let rgba = vec![128; 64 * 64 * 4];
        let frame = video.encode(&rgba, 64, 64).unwrap().unwrap();
        assert!(frame.keyframe);
        let pic = sovemu_media::VpxDecoder::vp9().unwrap().decode(&frame.data).unwrap();
        assert_eq!(pic.map(|p| (p.width, p.height)), Some((64, 64)));
        assert_eq!(video.encoder_name(), Some("libvpx"));
        assert!(!video.rate_change_reopens(), "libvpx changes its rate in place");
    }

    #[test]
    fn four_four_four_goes_only_to_a_system_sent_doubled_and_back() {
        let with = |prescale| Video::new(VideoSettings { prescale, ..settings() });
        // A 2D system (pre-scaled): offered, and sent unscaled to a client that takes it.
        let mut two_d = with(2);
        assert!(two_d.offers_444());
        two_d.set_bitrate(900).unwrap();
        assert_eq!(two_d.negotiate(true, true), Some(VideoCodec::Vp9));
        assert!(two_d.full_chroma());
        assert_eq!(two_d.bitrate_kbps(), 900, "the new encoder keeps the rate");
        let rgba = [200u8, 30, 30, 255].repeat(64 * 48);
        let frame = two_d.encode(&rgba, 64, 48).unwrap().unwrap();
        let pic = sovemu_media::VpxDecoder::vp9().unwrap().decode(&frame.data).unwrap().unwrap();
        assert!(pic.chroma_full && (pic.width, pic.height) == (64, 48), "unscaled 4:4:4");
        assert_eq!(two_d.encoder_name(), Some("libvpx 4:4:4"));
        // The next client takes 4:2:0 only: doubled again, with a keyframe.
        assert_eq!(two_d.negotiate(true, false), Some(VideoCodec::Vp9));
        assert!(!two_d.full_chroma());
        let frame = two_d.encode(&rgba, 64, 48).unwrap().unwrap();
        assert!(frame.keyframe);
        let pic = sovemu_media::VpxDecoder::vp9().unwrap().decode(&frame.data).unwrap().unwrap();
        assert!(!pic.chroma_full && (pic.width, pic.height) == (128, 96), "doubled 4:2:0");
        // A 3D system (no pre-scale): never offered, and 4:2:0 even if a client takes 4:4:4.
        let mut three_d = with(1);
        assert!(!three_d.offers_444());
        assert_eq!(three_d.negotiate(true, true), Some(VideoCodec::Vp9));
        assert!(!three_d.full_chroma());
        // Off by the setting, nobody gets it.
        let mut off = Video::new(VideoSettings { prescale: 2, chroma_444: false, ..settings() });
        assert!(!off.offers_444());
        off.negotiate(true, true);
        assert!(!off.full_chroma());
    }
}
