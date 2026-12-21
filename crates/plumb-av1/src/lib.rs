//! Part of `media-framework`, which re-exports it.
#![allow(clippy::type_complexity)]

pub(crate) use plumb_core::core;
pub(crate) use plumb_mkv::mkv;
pub(crate) use plumb_opus::opus;
pub(crate) use plumb_scale::scale;
pub mod av1;
mod cdf;
mod coeffs;
pub mod dec;
mod ec;
mod encoder;
mod inter;
mod intra;
mod tables;
mod txfm;
