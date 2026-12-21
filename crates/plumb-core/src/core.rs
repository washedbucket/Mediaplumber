//! Core types: errors, media types, rationals, codec parameters, packets and frames.

pub type Result<T> = std::result::Result<T, MediaError>;

#[derive(Debug)]
pub enum MediaError {
    Io(std::io::Error),
    Format(String),
    Codec(String),
    Bitstream(String),
    UnsupportedFormat(String),
    UnsupportedCodec(String),
    InvalidData(String),
    BufferOverflow,
    Eof,
    Other(String),
}

/// Written out instead of derived so the framework does not need a derive-macro crate for ten messages.
impl std::fmt::Display for MediaError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Io(e) => write!(f, "IO error: {e}"),
            Self::Format(m) => write!(f, "Format error: {m}"),
            Self::Codec(m) => write!(f, "Codec error: {m}"),
            Self::Bitstream(m) => write!(f, "Bitstream error: {m}"),
            Self::UnsupportedFormat(m) => write!(f, "Unsupported format: {m}"),
            Self::UnsupportedCodec(m) => write!(f, "Unsupported codec: {m}"),
            Self::InvalidData(m) => write!(f, "Invalid data: {m}"),
            Self::BufferOverflow => write!(f, "Buffer overflow"),
            Self::Eof => write!(f, "EOF reached"),
            Self::Other(m) => write!(f, "Other error: {m}"),
        }
    }
}

impl std::error::Error for MediaError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Io(e) => Some(e),
            _ => None,
        }
    }
}

impl From<std::io::Error> for MediaError {
    fn from(e: std::io::Error) -> Self {
        Self::Io(e)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MediaType {
    Video,
    Audio,
    Subtitle,
    Data,
    Unknown,
}

#[derive(Debug, Clone)]
pub struct Rational {
    pub numerator: i64,
    pub denominator: i64,
}

impl Rational {
    pub fn new(numerator: i64, denominator: i64) -> Self {
        Self { numerator, denominator }
    }

    pub fn as_f64(&self) -> f64 {
        if self.denominator == 0 { 0.0 } else { self.numerator as f64 / self.denominator as f64 }
    }

    pub fn simplify(&self) -> Self {
        let gcd = gcd(self.numerator.abs(), self.denominator.abs());
        Self { numerator: self.numerator / gcd, denominator: self.denominator / gcd }
    }
}

fn gcd(a: i64, b: i64) -> i64 {
    if b == 0 { a } else { gcd(b, a % b) }
}

#[derive(Debug, Clone)]
pub struct CodecParameters {
    pub codec_type: MediaType,
    pub codec_id: String,
    pub width: Option<u32>,
    pub height: Option<u32>,
    pub sample_rate: Option<u32>,
    pub channels: Option<u32>,
    pub bit_rate: Option<u64>,
    pub time_base: Option<Rational>,
    pub frame_rate: Option<Rational>,
    pub extra_data: Option<Vec<u8>>,
}

impl Default for CodecParameters {
    fn default() -> Self {
        Self {
            codec_type: MediaType::Unknown,
            codec_id: String::new(),
            width: None,
            height: None,
            sample_rate: None,
            channels: None,
            bit_rate: None,
            time_base: None,
            frame_rate: None,
            extra_data: None,
        }
    }
}

#[derive(Debug, Clone)]
pub struct Packet {
    pub stream_index: usize,
    pub data: Vec<u8>,
    pub pts: Option<i64>,
    pub dts: Option<i64>,
    pub duration: Option<i64>,
    pub flags: PacketFlags,
}

#[derive(Debug, Clone, Copy, Default)]
pub struct PacketFlags {
    pub key_frame: bool,
    pub corrupt: bool,
    pub discard: bool,
}

#[derive(Debug, Clone)]
pub struct Frame {
    pub stream_index: usize,
    pub data: FrameData,
    pub pts: Option<i64>,
    pub duration: Option<i64>,
}

#[derive(Debug, Clone)]
pub enum FrameData {
    Audio(AudioFrame),
    Video(VideoFrame),
}

#[derive(Debug, Clone)]
pub struct AudioFrame {
    pub samples: Vec<f32>,
    pub sample_rate: u32,
    pub channels: u32,
}

#[derive(Debug, Clone, PartialEq)]
pub struct VideoFrame {
    pub width: u32,
    pub height: u32,
    pub format: PixelFormat,
    pub data: Vec<u8>,
    pub stride: u32,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PixelFormat {
    Yuv420P,
    Yuv422P,
    Yuv444P,
    Rgb24,
    Bgr24,
    Rgba,
    Argb,
    Gray8,
    Gray16,
}

impl PixelFormat {
    pub fn bytes_per_pixel(&self) -> u32 {
        match self {
            // per plane
            PixelFormat::Yuv420P => 1,
            PixelFormat::Yuv422P => 1,
            PixelFormat::Yuv444P => 1,
            PixelFormat::Rgb24 => 3,
            PixelFormat::Bgr24 => 3,
            PixelFormat::Rgba => 4,
            PixelFormat::Argb => 4,
            PixelFormat::Gray8 => 1,
            PixelFormat::Gray16 => 2,
        }
    }

    pub fn planes(&self) -> u32 {
        match self {
            PixelFormat::Yuv420P => 3,
            PixelFormat::Yuv422P => 3,
            PixelFormat::Yuv444P => 3,
            _ => 1,
        }
    }
}

#[derive(Debug, Clone)]
pub struct Stream {
    pub index: usize,
    pub parameters: CodecParameters,
    pub duration: Option<i64>,
    pub nb_frames: Option<i64>,
}
