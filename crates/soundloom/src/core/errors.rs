//! The error type every reader and decoder returns.

use std::fmt;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SeekErrorKind {
    Unseekable,
    ForwardOnly,
    OutOfRange,
    InvalidTrack,
}

#[derive(Debug)]
#[non_exhaustive]
pub enum Error {
    IoError(std::io::Error),
    DecodeError(&'static str),
    SeekError(SeekErrorKind),
    Unsupported(&'static str),
    LimitError(&'static str),
    ResetRequired,
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Error::IoError(e) => write!(f, "io error: {e}"),
            Error::DecodeError(m) => write!(f, "malformed stream: {m}"),
            Error::SeekError(k) => write!(f, "seek error: {k:?}"),
            Error::Unsupported(m) => write!(f, "unsupported feature: {m}"),
            Error::LimitError(m) => write!(f, "limit reached: {m}"),
            Error::ResetRequired => f.write_str("decoder needs to be reset"),
        }
    }
}

impl std::error::Error for Error {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Error::IoError(e) => Some(e),
            _ => None,
        }
    }
}

impl From<std::io::Error> for Error {
    fn from(e: std::io::Error) -> Error {
        Error::IoError(e)
    }
}

pub type Result<T> = std::result::Result<T, Error>;

pub fn decode_error<T>(desc: &'static str) -> Result<T> {
    Err(Error::DecodeError(desc))
}

pub fn unsupported_error<T>(desc: &'static str) -> Result<T> {
    Err(Error::Unsupported(desc))
}

pub fn end_of_stream_error<T>() -> Result<T> {
    Err(Error::IoError(std::io::Error::new(std::io::ErrorKind::UnexpectedEof, "end of stream")))
}
