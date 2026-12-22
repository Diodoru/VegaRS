//! The video encoders an export can use, in software or on the graphics card.
//!
//! An FFmpeg build knows many hardware encoders whatever the machine it runs
//! on, and some even open before failing on the first picture. The only way
//! to know that one works is to encode something: see [`available_encoders`].

use std::sync::OnceLock;

use ffmpeg_next as ffmpeg;
use ffmpeg_next::format::Pixel;
use ffmpeg_next::util::color;
use ffmpeg_next::{codec, encoder, frame, Dictionary, Packet, Rational};
use vegars_core::FrameRate;

use crate::color::ColorMatrix;
use crate::error::MediaError;
use crate::probe;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum VideoCodec {
    H264,
    Hevc,
    Av1,
}

impl VideoCodec {
    /// Name to show, as users know it.
    pub fn name(self) -> &'static str {
        match self {
            VideoCodec::H264 => "H.264",
            VideoCodec::Hevc => "HEVC (H.265)",
            VideoCodec::Av1 => "AV1",
        }
    }

    /// Worst quality value ([`RateControl::Quality`]) of the codec; 0 is the best.
    pub fn max_quality(self) -> u8 {
        match self {
            VideoCodec::H264 | VideoCodec::Hevc => 51,
            VideoCodec::Av1 => 63,
        }
    }

    /// A quality value hard to tell from the original.
    pub fn default_quality(self) -> u8 {
        match self {
            VideoCodec::H264 => 20,
            VideoCodec::Hevc => 22,
            VideoCodec::Av1 => 28,
        }
    }
}

/// Who does the encoding.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum EncoderFamily {
    Software,
    Nvidia,
    Amd,
    Intel,
}

/// A video encoder of FFmpeg.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct VideoEncoder {
    /// Its name in FFmpeg.
    pub id: &'static str,
    pub codec: VideoCodec,
    pub family: EncoderFamily,
}

const fn known(id: &'static str, codec: VideoCodec, family: EncoderFamily) -> VideoEncoder {
    VideoEncoder { id, codec, family }
}

/// Encoder used by default, and when the chosen one does not work.
pub const FALLBACK: VideoEncoder = known("libx264", VideoCodec::H264, EncoderFamily::Software);

/// The encoders offered when they work, by codec.
pub const ENCODERS: [VideoEncoder; 12] = [
    FALLBACK,
    known("h264_nvenc", VideoCodec::H264, EncoderFamily::Nvidia),
    known("h264_amf", VideoCodec::H264, EncoderFamily::Amd),
    known("h264_qsv", VideoCodec::H264, EncoderFamily::Intel),
    known("libx265", VideoCodec::Hevc, EncoderFamily::Software),
    known("hevc_nvenc", VideoCodec::Hevc, EncoderFamily::Nvidia),
    known("hevc_amf", VideoCodec::Hevc, EncoderFamily::Amd),
    known("hevc_qsv", VideoCodec::Hevc, EncoderFamily::Intel),
    known("libsvtav1", VideoCodec::Av1, EncoderFamily::Software),
    known("av1_nvenc", VideoCodec::Av1, EncoderFamily::Nvidia),
    known("av1_amf", VideoCodec::Av1, EncoderFamily::Amd),
    known("av1_qsv", VideoCodec::Av1, EncoderFamily::Intel),
];

/// How the size of the video is decided.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RateControl {
    /// Average bits per second.
    Bitrate(usize),
    /// Constant quality, whatever the size: the CRF of software encoders and
    /// its equivalent on graphics cards. Lower is better.
    Quality(u8),
}

/// What an encoder needs to know about the pictures.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct VideoFormat {
    pub width: u32,
    pub height: u32,
    pub frame_rate: FrameRate,
    pub rate: RateControl,
    /// What the pixels stand for.
    pub matrix: ColorMatrix,
    pub full_range: bool,
    /// Frames between two key frames, for files read in any order; `None` for
    /// the usual two seconds, for files played from start to end.
    pub key_interval: Option<u32>,
}

impl VideoFormat {
    /// Pictures as exports produce them: BT.709 in video range.
    pub fn export(width: u32, height: u32, frame_rate: FrameRate, rate: RateControl) -> Self {
        let matrix = ColorMatrix::Bt709;
        Self { width, height, frame_rate, rate, matrix, full_range: false, key_interval: None }
    }
}

impl VideoEncoder {
    /// The encoder called `id` in FFmpeg, among those offered.
    pub fn find(id: &str) -> Option<Self> {
        ENCODERS.into_iter().find(|encoder| encoder.id == id)
    }

    /// Whether it runs on the graphics card.
    pub fn is_hardware(self) -> bool {
        self.family != EncoderFamily::Software
    }

    /// Pixel format it takes: some software encoders want the chroma
    /// channels in separate planes.
    pub(crate) fn pixel_format(self) -> Pixel {
        match self.id {
            "libx265" | "libsvtav1" => Pixel::YUV420P,
            _ => Pixel::NV12,
        }
    }

    /// Options of FFmpeg for a speed close to the default one of each
    /// encoder, and for the wanted size.
    fn options(self, rate: RateControl) -> Vec<(&'static str, String)> {
        let mut options = match self.id {
            "libx264" | "libx265" => vec![("preset", "veryfast".to_owned())],
            "libsvtav1" => vec![("preset", "9".to_owned())],
            _ if self.family == EncoderFamily::Nvidia => vec![("preset", "p5".to_owned())],
            _ => Vec::new(),
        };
        if self.id == "libx265" {
            // It writes its statistics on the console by itself.
            options.push(("x265-params", "log-level=error".to_owned()));
        }
        match (rate, self.family) {
            (RateControl::Bitrate(_), EncoderFamily::Amd) => options.push(("rc", "vbr_peak".to_owned())),
            (RateControl::Bitrate(_), EncoderFamily::Nvidia) => options.push(("rc", "vbr".to_owned())),
            (RateControl::Bitrate(_), _) => {}
            (RateControl::Quality(quality), family) => {
                let quality = quality.min(self.codec.max_quality());
                match family {
                    EncoderFamily::Software => options.push(("crf", quality.to_string())),
                    EncoderFamily::Nvidia => {
                        options.extend([("rc", "vbr".to_owned()), ("cq", quality.max(1).to_string())]);
                    }
                    EncoderFamily::Amd => {
                        // AV1 quantisers go up to 255.
                        let scale = if self.codec == VideoCodec::Av1 { 4 } else { 1 };
                        let quantiser = (u32::from(quality) * scale).to_string();
                        options.extend([("rc", "cqp".to_owned()), ("qp_i", quantiser.clone()), ("qp_p", quantiser)]);
                    }
                    EncoderFamily::Intel => options.push(("global_quality", quality.max(1).to_string())),
                }
            }
        }
        options
    }

    /// Open the encoder for pictures of `format`.
    pub(crate) fn open(
        self,
        format: &VideoFormat,
        global_header: bool,
    ) -> Result<encoder::video::Encoder, ffmpeg::Error> {
        probe::init();
        let codec = encoder::find_by_name(self.id).ok_or(ffmpeg::Error::EncoderNotFound)?;
        let rate = Rational::new(format.frame_rate.num as i32, format.frame_rate.den as i32);
        let mut video = codec::context::Context::new_with_codec(codec).encoder().video()?;
        video.set_width(format.width);
        video.set_height(format.height);
        video.set_format(self.pixel_format());
        video.set_time_base(rate.invert());
        video.set_frame_rate(Some(rate));
        video.set_bit_rate(match format.rate {
            RateControl::Bitrate(bits) => bits,
            RateControl::Quality(_) => 0,
        });
        match format.key_interval {
            Some(frames) => {
                video.set_gop(frames);
                // Frames that depend on later ones would slow seeking down.
                video.set_max_b_frames(0);
            }
            None => video.set_gop((format.frame_rate.as_f64() * 2.0).round().max(1.0) as u32),
        }
        video.set_colorspace(match format.matrix {
            ColorMatrix::Bt709 => color::Space::BT709,
            ColorMatrix::Bt601 => color::Space::SMPTE170M,
        });
        video.set_color_range(if format.full_range { color::Range::JPEG } else { color::Range::MPEG });
        if global_header {
            video.set_flags(codec::Flags::GLOBAL_HEADER);
        }
        let mut options = Dictionary::new();
        for (name, value) in self.options(format.rate) {
            options.set(name, &value);
        }
        video.open_with(options)
    }

    /// Whether the encoder really works here: a few pictures go through it.
    pub fn works(self) -> bool {
        // Hardware encoders refuse tiny pictures.
        let quality = RateControl::Quality(self.codec.default_quality());
        let format = VideoFormat::export(640, 360, FrameRate::FPS_30, quality);
        let trial = || -> Result<bool, ffmpeg::Error> {
            let mut encoder = self.open(&format, false)?;
            let mut packets = 0;
            let mut packet = Packet::empty();
            for index in 0..3 {
                let mut picture = frame::Video::new(self.pixel_format(), format.width, format.height);
                for plane in 0..picture.planes() {
                    picture.data_mut(plane).fill(128);
                }
                picture.set_pts(Some(index));
                encoder.send_frame(&picture)?;
                while encoder.receive_packet(&mut packet).is_ok() {
                    packets += 1;
                }
            }
            encoder.send_eof()?;
            while encoder.receive_packet(&mut packet).is_ok() {
                packets += 1;
            }
            Ok(packets == 3)
        };
        trial().unwrap_or(false)
    }
}

/// The encoders that work on this machine. The first call tries them all,
/// which takes a moment: make it away from the interface thread.
pub fn available_encoders() -> &'static [VideoEncoder] {
    static AVAILABLE: OnceLock<Vec<VideoEncoder>> = OnceLock::new();
    AVAILABLE.get_or_init(|| {
        probe::init();
        // Those of the other makes fail, loudly.
        ffmpeg::log::set_level(ffmpeg::log::Level::Quiet);
        let working: Vec<_> = ENCODERS.into_iter().filter(|encoder| encoder.works()).collect();
        ffmpeg::log::set_level(ffmpeg::log::Level::Error);
        tracing::info!(encoders = ?working.iter().map(|encoder| encoder.id).collect::<Vec<_>>(), "video encoders");
        working
    })
}

/// Open `wanted` or, when it does not take this format or this machine, the
/// encoder that always works. Returns the one that was opened.
pub(crate) fn open_or_fall_back(
    wanted: VideoEncoder,
    format: &VideoFormat,
    global_header: bool,
) -> Result<(VideoEncoder, encoder::video::Encoder), MediaError> {
    match wanted.open(format, global_header) {
        Ok(encoder) => return Ok((wanted, encoder)),
        Err(error) => tracing::warn!(encoder = wanted.id, %error, "encoder replaced by {}", FALLBACK.id),
    }
    let format = match format.rate {
        // The scale of another codec means nothing to this one.
        RateControl::Quality(_) if wanted.codec != FALLBACK.codec => {
            VideoFormat { rate: RateControl::Quality(FALLBACK.codec.default_quality()), ..*format }
        }
        _ => *format,
    };
    match FALLBACK.open(&format, global_header) {
        Ok(encoder) => Ok((FALLBACK, encoder)),
        Err(error) => Err(MediaError::Encoder(format!("{}: {error}", FALLBACK.id))),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn value(encoder: VideoEncoder, rate: RateControl, name: &str) -> Option<String> {
        encoder.options(rate).into_iter().find(|(key, _)| *key == name).map(|(_, value)| value)
    }

    #[test]
    fn encoders_are_found_by_their_name() {
        assert_eq!(VideoEncoder::find("libx264"), Some(FALLBACK));
        let nvenc = VideoEncoder::find("hevc_nvenc").unwrap();
        assert!(nvenc.is_hardware() && nvenc.codec == VideoCodec::Hevc);
        assert_eq!(VideoEncoder::find("h264_unknown"), None);
        assert!(!FALLBACK.is_hardware());
    }

    #[test]
    fn each_family_has_its_own_way_to_ask_for_a_quality() {
        let find = |id| VideoEncoder::find(id).unwrap();
        let quality = RateControl::Quality(23);
        assert_eq!(value(find("libx264"), quality, "crf").as_deref(), Some("23"));
        assert_eq!(value(find("h264_nvenc"), quality, "cq").as_deref(), Some("23"));
        assert_eq!(value(find("h264_amf"), quality, "qp_i").as_deref(), Some("23"));
        assert_eq!(value(find("av1_amf"), quality, "qp_p").as_deref(), Some("92"));
        assert_eq!(value(find("h264_qsv"), quality, "global_quality").as_deref(), Some("23"));
        // Zero means "automatic" to NVENC: the best explicit value is 1.
        assert_eq!(value(find("h264_nvenc"), RateControl::Quality(0), "cq").as_deref(), Some("1"));
        assert_eq!(value(find("libx264"), RateControl::Quality(200), "crf").as_deref(), Some("51"));
        for encoder in ENCODERS {
            for name in ["crf", "cq", "qp_i", "global_quality"] {
                assert_eq!(value(encoder, RateControl::Bitrate(1), name), None, "{}", encoder.id);
            }
        }
    }

    #[test]
    fn the_software_encoders_work_everywhere_and_are_offered() {
        let available = available_encoders();
        assert_eq!(available.first(), Some(&FALLBACK));
        for id in ["libx264", "libx265", "libsvtav1"] {
            assert!(available.iter().any(|encoder| encoder.id == id), "{id}");
        }
        let hardware: Vec<_> = available.iter().filter(|encoder| encoder.is_hardware()).map(|e| e.id).collect();
        eprintln!("hardware encoders of this machine: {hardware:?}");
    }

    #[test]
    fn an_encoder_that_refuses_the_pictures_is_replaced() {
        // No hardware encoder takes pictures this small, on any machine.
        let format = VideoFormat::export(16, 16, FrameRate::FPS_25, RateControl::Quality(40));
        let wanted = VideoEncoder::find("hevc_nvenc").unwrap();
        let (used, _) = open_or_fall_back(wanted, &format, true).unwrap();
        assert_eq!(used, FALLBACK);
    }
}
