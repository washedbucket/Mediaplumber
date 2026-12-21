//! Part of `media-framework`, which re-exports it.

#[cfg(test)]
pub(crate) use plumb_audiodec::audiodec;
pub(crate) use plumb_core::core;
pub(crate) use plumb_dsp::dsp;
pub(crate) use plumb_flac::flac;
pub(crate) use plumb_mp4::mp4;
pub(crate) use plumb_ogg::ogg;
pub(crate) use plumb_opus::opus;
pub(crate) use plumb_wav::wav;
mod adpcm;
mod alac;
pub mod audioenc;
mod pcmfile;
