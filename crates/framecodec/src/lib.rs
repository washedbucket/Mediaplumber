//! Cascade's own replacement for the `oximedia-codec` crate: the decoder trait, frame types and errors that
//! the media framework uses, a VP8 decoder written from RFC 6386, and a VP9 decoder written
//! from the VP9 bitstream specification.

use oximedia_core::{CodecId, PixelFormat};
use std::fmt;

#[cfg(feature = "vp8")]
pub mod vp8;
#[cfg(feature = "vp9")]
pub mod vp9;

/// Errors from the decoders.
#[derive(Debug)]
pub enum CodecError {
    /// The bitstream is damaged or not what the decoder expects.
    InvalidBitstream(String),
    /// The stream uses something this crate does not implement.
    UnsupportedFeature(String),
    /// The decoder needs more data.
    NeedMoreData,
    /// A caller passed a bad parameter.
    InvalidParameter(String),
    /// A decoder bug or impossible state.
    Internal(String),
    /// End of stream.
    Eof,
    /// Other decoding failure.
    DecoderError(String),
    /// I/O error.
    Io(std::io::Error),
    /// Error from a lower layer (bit reading).
    Core(String),
}

impl fmt::Display for CodecError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            CodecError::InvalidBitstream(s) => write!(f, "Invalid bitstream: {s}"),
            CodecError::UnsupportedFeature(s) => write!(f, "Unsupported feature: {s}"),
            CodecError::NeedMoreData => write!(f, "Need more data"),
            CodecError::InvalidParameter(s) => write!(f, "Invalid parameter: {s}"),
            CodecError::Internal(s) => write!(f, "Internal error: {s}"),
            CodecError::Eof => write!(f, "End of stream"),
            CodecError::DecoderError(s) => write!(f, "Decoder error: {s}"),
            CodecError::Io(e) => write!(f, "I/O error: {e}"),
            CodecError::Core(s) => write!(f, "Core error: {s}"),
        }
    }
}

impl std::error::Error for CodecError {}

impl From<std::io::Error> for CodecError {
    fn from(e: std::io::Error) -> Self {
        CodecError::Io(e)
    }
}

/// Result type of the decoders.
pub type CodecResult<T> = Result<T, CodecError>;

pub mod error {
    pub use crate::{CodecError, CodecResult};
}
pub mod frame {
    pub use crate::{Plane, VideoFrame};
}
pub mod traits {
    pub use crate::{DecoderConfig, VideoDecoder};
}

/// Decoder configuration.
#[derive(Clone, Debug)]
pub struct DecoderConfig {
    /// Codec to decode.
    pub codec: CodecId,
    /// Extra codec-specific data.
    pub extradata: Option<Vec<u8>>,
    /// Number of decoder threads (0 = auto); the decoders here are single-threaded.
    pub threads: usize,
    /// Low-latency mode; the decoders here never hold frames back.
    pub low_latency: bool,
}

impl Default for DecoderConfig {
    fn default() -> Self {
        DecoderConfig { codec: CodecId::Av1, extradata: None, threads: 0, low_latency: false }
    }
}

/// One plane of a decoded picture.
#[derive(Clone, Debug)]
pub struct Plane {
    /// Pixel data, `stride` bytes per row.
    pub data: Vec<u8>,
    /// Row stride in bytes.
    pub stride: usize,
    /// Plane width in pixels.
    pub width: u32,
    /// Plane height in pixels.
    pub height: u32,
}

impl Plane {
    /// A plane with unknown size.
    pub fn new(data: Vec<u8>, stride: usize) -> Self {
        Plane { data, stride, width: 0, height: 0 }
    }
}

/// A decoded picture.
#[derive(Clone, Debug)]
pub struct VideoFrame {
    /// Pixel format of `planes`.
    pub format: PixelFormat,
    /// Picture width in pixels.
    pub width: u32,
    /// Picture height in pixels.
    pub height: u32,
    /// Y, U and V planes.
    pub planes: Vec<Plane>,
    /// The timestamp passed with the packet.
    /// Current limit: a plain i64 instead of oximedia_core::Timestamp (our oximedia-core has none), add it if a caller needs the time base.
    pub timestamp: i64,
    /// Whether the frame was a key frame.
    pub keyframe: bool,
    /// Whether error concealment was applied (never, here).
    pub corrupt: bool,
}

/// Push-pull video decoder: send packets, then take frames until `Ok(None)`.
pub trait VideoDecoder: Send {
    /// The codec this decoder handles.
    fn codec(&self) -> CodecId;
    /// Decodes one compressed packet.
    fn send_packet(&mut self, data: &[u8], pts: i64) -> CodecResult<()>;
    /// Takes the next decoded frame, or `None` when another packet is needed.
    fn receive_frame(&mut self) -> CodecResult<Option<VideoFrame>>;
    /// Signals the end of the stream.
    fn flush(&mut self) -> CodecResult<()>;
    /// Forgets all state, as if newly created.
    fn reset(&mut self);
    /// Output pixel format, once known.
    fn output_format(&self) -> Option<PixelFormat>;
    /// Picture size, once known.
    fn dimensions(&self) -> Option<(u32, u32)>;
}
