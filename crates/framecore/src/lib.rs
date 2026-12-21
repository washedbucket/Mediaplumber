//! Cascade's own core media types, mirroring the part of `oximedia-core` the workspace uses (`CodecId`) plus the
//! small companions codec crates pass around: media kinds, pixel and sample formats, rationals and an error type.

use std::fmt;

/// Which codec a stream uses.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum CodecId {
    #[default]
    Av1,
    Vp9,
    Vp8,
    Theora,
    Opus,
    Vorbis,
    Flac,
    Pcm,
}

impl CodecId {
    pub fn media_type(&self) -> MediaType {
        match self {
            CodecId::Av1 | CodecId::Vp9 | CodecId::Vp8 | CodecId::Theora => MediaType::Video,
            CodecId::Opus | CodecId::Vorbis | CodecId::Flac | CodecId::Pcm => MediaType::Audio,
        }
    }

    pub fn name(&self) -> &'static str {
        match self {
            CodecId::Av1 => "av1",
            CodecId::Vp9 => "vp9",
            CodecId::Vp8 => "vp8",
            CodecId::Theora => "theora",
            CodecId::Opus => "opus",
            CodecId::Vorbis => "vorbis",
            CodecId::Flac => "flac",
            CodecId::Pcm => "pcm",
        }
    }
}

impl fmt::Display for CodecId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.name())
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum MediaType {
    Video,
    Audio,
    Subtitle,
    Data,
}

/// Planar and packed pixel layouts.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum PixelFormat {
    #[default]
    Yuv420p,
    Yuv422p,
    Yuv444p,
    Yuv420p10le,
    Yuv422p10le,
    Yuv444p10le,
    Yuv420p12le,
    Yuv422p12le,
    Yuv444p12le,
    Yuv440p,
    Yuv440p10le,
    Yuv440p12le,
    Gray8,
    Rgb24,
    Rgba32,
}

impl PixelFormat {
    /// Horizontal and vertical chroma subsampling as shifts.
    pub fn chroma_shift(&self) -> (u32, u32) {
        match self {
            PixelFormat::Yuv420p | PixelFormat::Yuv420p10le | PixelFormat::Yuv420p12le => (1, 1),
            PixelFormat::Yuv422p | PixelFormat::Yuv422p10le | PixelFormat::Yuv422p12le => (1, 0),
            PixelFormat::Yuv440p | PixelFormat::Yuv440p10le | PixelFormat::Yuv440p12le => (0, 1),
            _ => (0, 0),
        }
    }

    pub fn is_planar(&self) -> bool {
        !matches!(self, PixelFormat::Rgb24 | PixelFormat::Rgba32)
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum SampleFormat {
    U8,
    S16,
    S32,
    #[default]
    F32,
    F64,
}

impl SampleFormat {
    pub fn bytes_per_sample(&self) -> usize {
        match self {
            SampleFormat::U8 => 1,
            SampleFormat::S16 => 2,
            SampleFormat::S32 | SampleFormat::F32 => 4,
            SampleFormat::F64 => 8,
        }
    }
}

/// A fraction such as a time base or frame rate.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct Rational {
    pub num: i64,
    pub den: i64,
}

impl Rational {
    pub const fn new(num: i64, den: i64) -> Rational {
        Rational { num, den }
    }

    pub fn to_f64(&self) -> f64 {
        if self.den == 0 { 0.0 } else { self.num as f64 / self.den as f64 }
    }
}

impl Default for Rational {
    fn default() -> Self {
        Rational { num: 1, den: 1 }
    }
}

/// Errors shared by codec crates.
#[derive(Clone, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum OxiError {
    InvalidData(String),
    Unsupported(String),
    /// More input is needed before output can come out.
    NeedMoreData,
    Eof,
}

impl fmt::Display for OxiError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            OxiError::InvalidData(s) => write!(f, "invalid data: {s}"),
            OxiError::Unsupported(s) => write!(f, "unsupported: {s}"),
            OxiError::NeedMoreData => f.write_str("more data needed"),
            OxiError::Eof => f.write_str("end of stream"),
        }
    }
}

impl std::error::Error for OxiError {}

pub type OxiResult<T> = Result<T, OxiError>;
