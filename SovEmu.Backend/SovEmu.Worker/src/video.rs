//! The session's video encoder, for the codec the client and `SovEmu__Streaming__Video__Codec`
//! agree on.
//!
//! VP8 is the default; VP9 (both through libvpx, on the CPU) is sent when the setting or the
//! server's choice for a client names it (#342). H.264 was removed (sovereign-media/SovEmu#336),
//! since neither x264 nor a GPU's encoder kept up with play. The codec is decided per client,
//! from its offer, while the encoder belongs to the session (it outlives clients), so a client
//! that negotiates another codec than the last gets a new encoder, starting with a keyframe.

use sovemu_media::{EncodedFrame, PixelLayout, Vp8Config, VpxCodec, VpxEncoder};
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

/// A video codec the worker can send.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum VideoCodec {
    Vp8,
    Vp9,
}

impl VideoCodec {
    pub(crate) fn name(self) -> &'static str {
        match self {
            Self::Vp8 => "vp8",
            Self::Vp9 => "vp9",
        }
    }
}

/// `--video-codec`: `auto` (VP8 if the client offers it, else VP9), `vp8` or `vp9`. The server
/// names the codec for each client it chooses for, so `auto` here is only a client with no
/// choice made.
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
            "vp8" => Self::Only(VideoCodec::Vp8),
            "vp9" => Self::Only(VideoCodec::Vp9),
            "h264" => {
                return Err(
                    "H.264 was removed (sovereign-media/SovEmu#336): auto, vp8 or vp9".into()
                );
            }
            other => return Err(format!("unknown video codec {other:?} (auto, vp8 or vp9)")),
        })
    }
}

impl CodecSetting {
    /// Whether to offer this codec in the answer at all.
    pub(crate) fn allows(self, codec: VideoCodec) -> bool {
        self == Self::Auto || self == Self::Only(codec)
    }

    /// The codec to send, given what the client's offer has.
    fn pick(self, vp8: bool, vp9: bool) -> Option<VideoCodec> {
        match self {
            Self::Auto if vp8 => Some(VideoCodec::Vp8),
            Self::Auto if vp9 => Some(VideoCodec::Vp9),
            Self::Only(VideoCodec::Vp8) if vp8 => Some(VideoCodec::Vp8),
            Self::Only(VideoCodec::Vp9) if vp9 => Some(VideoCodec::Vp9),
            _ => None,
        }
    }
}

/// What the session's encoders are made with.
#[derive(Debug, Clone)]
pub(crate) struct VideoSettings {
    pub(crate) codec: CodecSetting,
    pub(crate) bitrate_kbps: u32,
    pub(crate) fps: u32,
    pub(crate) keyframe_interval: u32,
    /// Pictures are scaled up this many times (1 or 2) by repeating pixels before encoding
    /// (`SovEmu__Systems__<id>__Prescale`), while the result fits [`PRESCALE_MAX`].
    pub(crate) prescale: u32,
    /// VP8's screen-content mode, 0 to 2 (`SovEmu__Streaming__Video__ScreenContent`).
    pub(crate) screen_content: u8,
    /// VP8's speed, `cpu_used` (`SovEmu__Streaming__Video__CpuUsed`).
    pub(crate) cpu_used: i32,
    /// VP8's lowest quantizer (`SovEmu__Streaming__Video__MinQuantizer`).
    pub(crate) min_quantizer: u32,
    /// Threads a frame is encoded on, VP8 or VP9 (`SovEmu__Streaming__Video__Threads`).
    pub(crate) threads: u32,
    /// VP9's own settings (`SovEmu__Streaming__Video__Vp9__*`).
    pub(crate) vp9: Vp9Settings,
}

/// VP9's settings beside the ones it shares with VP8 (bitrates, keyframes, threads, the lowest
/// quantizer).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Vp9Settings {
    /// Its speed, `cpu_used`: real time runs 5 to 9, faster the higher.
    pub(crate) cpu_used: i32,
    /// Tuned for screen content (flat colour, sharp edges) rather than camera pictures.
    pub(crate) screen_content: bool,
    /// libvpx's error-resilient mode, which in VP9 also turns off probability adaptation.
    pub(crate) error_resilient: bool,
    /// Offer VP9 in 4:4:4 (profile 1) and send it, unscaled, to a client that accepts it.
    pub(crate) chroma_444: bool,
}

impl Default for Vp9Settings {
    /// What #342's bench found best on SovEmu's clips.
    fn default() -> Self {
        Self { cpu_used: 6, screen_content: true, error_resilient: false, chroma_444: false }
    }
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
    /// The codecs allowed for the client being answered: the server's choice for it, when it
    /// made one, else the setting.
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
        let codec = match settings.codec {
            CodecSetting::Only(codec) => codec,
            CodecSetting::Auto => VideoCodec::Vp8,
        };
        let encoder = Self::make(&settings, codec, false, settings.bitrate_kbps);
        Self {
            client_codec: settings.codec,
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
        let shared = Vp8Config {
            bitrate_kbps,
            fps: settings.fps,
            keyframe_interval: settings.keyframe_interval,
            min_quantizer: settings.min_quantizer,
            threads: settings.threads,
            ..Vp8Config::default()
        };
        match codec {
            VideoCodec::Vp8 => Encoder::Vpx(VpxEncoder::new(Vp8Config {
                screen_content: settings.screen_content,
                cpu_used: settings.cpu_used,
                ..shared
            })),
            VideoCodec::Vp9 => Encoder::Vpx(VpxEncoder::vp9(Vp8Config {
                screen_content: u8::from(settings.vp9.screen_content),
                cpu_used: settings.vp9.cpu_used,
                error_resilient: settings.vp9.error_resilient,
                chroma_444: full_chroma,
                ..shared
            })),
        }
    }

    pub(crate) fn codec_setting(&self) -> CodecSetting {
        self.settings.codec
    }

    /// The codecs the next client may be sent: what its answer offered it.
    pub(crate) fn allow_for_client(&mut self, codecs: CodecSetting) {
        self.client_codec = codecs;
    }

    pub(crate) fn codec(&self) -> VideoCodec {
        match &self.encoder {
            Encoder::Vpx(e) => match e.codec() {
                VpxCodec::Vp8 => VideoCodec::Vp8,
                VpxCodec::Vp9 => VideoCodec::Vp9,
            },
        }
    }

    /// Picks the codec for a client whose offer has (or lacks) each one, switching encoders if
    /// the last client used another. `vp9_444`: the client takes VP9 in 4:4:4 (profile 1), sent
    /// when the setting asks. `None`: nothing in common.
    pub(crate) fn negotiate(&mut self, vp8: bool, vp9: bool, vp9_444: bool) -> Option<VideoCodec> {
        let codec = self.client_codec.pick(vp8, vp9 || vp9_444)?;
        let full_chroma = codec == VideoCodec::Vp9 && vp9_444 && self.offers_444();
        if codec != self.codec() || full_chroma != self.full_chroma {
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
        self.settings.vp9.chroma_444 && self.settings.prescale > 1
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
                hardware = !matches!(name, Some("libvpx")),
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
    fn auto_prefers_vp8_and_a_named_codec_is_sent_only_if_offered() {
        for setting in ["auto", ""] {
            let codecs: CodecSetting = setting.parse().unwrap();
            assert_eq!(codecs.pick(true, true), Some(VideoCodec::Vp8), "{setting:?}");
            assert_eq!(codecs.pick(false, true), Some(VideoCodec::Vp9), "{setting:?}");
            assert_eq!(codecs.pick(false, false), None, "{setting:?}: nothing in common");
            assert!(codecs.allows(VideoCodec::Vp8) && codecs.allows(VideoCodec::Vp9));
        }
        let vp8: CodecSetting = "vp8".parse().unwrap();
        assert_eq!(vp8.pick(true, true), Some(VideoCodec::Vp8));
        assert_eq!(vp8.pick(false, true), None);
        assert!(!vp8.allows(VideoCodec::Vp9));
        let vp9: CodecSetting = "vp9".parse().unwrap();
        assert_eq!(vp9.pick(true, true), Some(VideoCodec::Vp9));
        assert_eq!(vp9.pick(true, false), None, "a client that offers no VP9 gets no video");
        assert!(!vp9.allows(VideoCodec::Vp8));
        let removed = "h264".parse::<CodecSetting>().unwrap_err();
        assert!(removed.contains("removed"), "{removed}");
        assert!("av1".parse::<CodecSetting>().is_err());
    }

    fn settings(codec: CodecSetting) -> VideoSettings {
        VideoSettings {
            codec,
            bitrate_kbps: 1000,
            fps: 60,
            keyframe_interval: 600,
            prescale: 1,
            screen_content: 0,
            cpu_used: -2,
            min_quantizer: 2,
            threads: 1,
            vp9: Vp9Settings::default(),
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
        let mut video = Video::new(VideoSettings {
            prescale: 2,
            ..settings(CodecSetting::Only(VideoCodec::Vp8))
        });
        let rgba = [200u8, 30, 30, 255].repeat(64 * 48);
        let frame = video.encode(&rgba, 64, 48).unwrap().expect("a frame");
        let pic = sovemu_media::Vp8Decoder::new().unwrap().decode(&frame.data);
        assert_eq!(pic.unwrap().map(|p| (p.width, p.height)), Some((128, 96)));
        let path = video.path(64, 48, 60.0);
        assert_eq!((path.width, path.height), (128, 96));
        assert_eq!((path.codec.as_str(), path.encoder.as_str()), ("vp8", "libvpx"));
    }

    #[test]
    fn only_frames_that_fit_once_doubled_are_prescaled() {
        let video = Video::new(VideoSettings {
            prescale: 2,
            ..settings(CodecSetting::Only(VideoCodec::Vp8))
        });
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
        let off = Video::new(settings(CodecSetting::Only(VideoCodec::Vp8)));
        assert_eq!(off.scale(160, 144), 1);
    }

    #[test]
    fn an_i420_picture_encodes_as_its_rgba_does_prescaled_or_not() {
        for prescale in [1, 2] {
            let video = || {
                // One thread (the settings'): on several, libvpx does not make the same stream
                // twice.
                Video::new(VideoSettings {
                    prescale,
                    ..settings(CodecSetting::Only(VideoCodec::Vp8))
                })
            };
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
                let video = || {
                    // One thread (the settings'): on several, libvpx does not make the same
                    // stream twice.
                    Video::new(VideoSettings {
                        prescale,
                        ..settings(CodecSetting::Only(VideoCodec::Vp8))
                    })
                };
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
    fn the_servers_choice_for_a_client_is_used_and_the_bitrate_kept() {
        let mut video = Video::new(settings(CodecSetting::Auto));
        assert_eq!(video.codec(), VideoCodec::Vp8);
        video.set_bitrate(700).unwrap();
        video.allow_for_client("vp8".parse().unwrap());
        assert_eq!(video.negotiate(true, true, false), Some(VideoCodec::Vp8));
        assert_eq!(video.negotiate(false, false, false), None, "nothing in common: no video");
        assert_eq!((video.codec(), video.bitrate_kbps()), (VideoCodec::Vp8, 700));
        let rgba = vec![128; 64 * 64 * 4];
        assert!(video.encode(&rgba, 64, 64).unwrap().unwrap().keyframe);
        assert_eq!(video.encoder_name(), Some("libvpx"));
        assert!(!video.rate_change_reopens(), "libvpx changes its rate in place");
    }

    #[test]
    fn a_client_sent_vp9_gets_a_new_vp9_encoder_at_the_same_bitrate_and_back() {
        let mut video = Video::new(settings(CodecSetting::Auto));
        video.set_bitrate(900).unwrap();
        let rgba = vec![128; 64 * 64 * 4];
        assert!(video.encode(&rgba, 64, 64).unwrap().is_some());
        // The server chose VP9 for this client.
        video.allow_for_client("vp9".parse().unwrap());
        assert_eq!(video.negotiate(true, true, false), Some(VideoCodec::Vp9));
        assert_eq!((video.codec(), video.bitrate_kbps()), (VideoCodec::Vp9, 900));
        let frame = video.encode(&rgba, 64, 64).unwrap().unwrap();
        assert!(frame.keyframe, "a new encoder starts with a keyframe");
        let pic = sovemu_media::VpxDecoder::vp9().unwrap().decode(&frame.data).unwrap();
        assert_eq!(pic.map(|p| (p.width, p.height)), Some((64, 64)));
        let path = video.path(64, 64, 60.0);
        assert_eq!((path.codec.as_str(), path.encoder.as_str()), ("vp9", "libvpx"));
        // The next client, with no choice made, is the setting's again.
        video.allow_for_client(video.codec_setting());
        assert_eq!(video.negotiate(true, true, false), Some(VideoCodec::Vp8));
        assert!(video.encode(&rgba, 64, 64).unwrap().unwrap().keyframe);
    }

    #[test]
    fn four_four_four_goes_only_to_a_system_sent_doubled() {
        let with = |prescale| {
            let vp9 = Vp9Settings { chroma_444: true, ..Vp9Settings::default() };
            Video::new(VideoSettings { prescale, vp9, ..settings(CodecSetting::Auto) })
        };
        // A 2D system (pre-scaled): offered, and sent to a client that takes it.
        let mut two_d = with(2);
        assert!(two_d.offers_444());
        two_d.allow_for_client("vp9".parse().unwrap());
        assert_eq!(two_d.negotiate(false, true, true), Some(VideoCodec::Vp9));
        assert!(two_d.full_chroma());
        // A 3D system (no pre-scale): never offered, and 4:2:0 even if a client takes 4:4:4.
        let mut three_d = with(1);
        assert!(!three_d.offers_444());
        three_d.allow_for_client("vp9".parse().unwrap());
        assert_eq!(three_d.negotiate(false, true, true), Some(VideoCodec::Vp9));
        assert!(!three_d.full_chroma());
    }
}
