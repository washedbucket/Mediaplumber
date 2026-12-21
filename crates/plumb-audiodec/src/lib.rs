//! Part of `media-framework`, which re-exports it.

pub(crate) use plumb_core::core;
pub(crate) use plumb_flac::flac;
pub(crate) use plumb_mkv::mkv;
pub(crate) use plumb_ogg::ogg;
pub(crate) use plumb_opus::opus;
#[cfg(test)]
pub(crate) use plumb_wav::wav;
pub mod audiodec;
