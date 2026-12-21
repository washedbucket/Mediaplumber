//! Cascade's own replacement for the `oxideav-aac` encoder API: an AAC-LC encoder writing ADTS frames.
#![allow(clippy::type_complexity)]

pub mod encoder;
pub mod sbr;
mod sbr_bands;
mod sbr_huff;
mod sbr_window;
mod tables;

use std::fmt;

/// Errors from the encoder.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Error {
    /// Unsupported sample rate or channel count, zero bitrate, or a badly sized PCM buffer.
    EncoderInvalidConfig,
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Error::EncoderInvalidConfig => write!(f, "invalid AAC encoder configuration"),
        }
    }
}

impl std::error::Error for Error {}

/// Result type of the encoder.
pub type Result<T> = core::result::Result<T, Error>;
