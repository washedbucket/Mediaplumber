//! The VP9 decoder, written from the bitstream specification. `Vp9Decoder` implements the crate's `VideoDecoder` trait. `UncompressedHeader`, `Superframe` and `quantizer_steps` are public because the VA-API path parses headers itself. It handles profiles 0 to 3 (8, 10 and 12 bit, all chroma layouts) and scaled references.
//!
//! `scan_for` picks the coefficient order and its neighbour table for a transform size and type.

mod bits;
mod block;
#[allow(dead_code)]
mod data;
mod decoder;
mod header;
mod itx;
mod loopfilter;
mod modes;
mod mvpred;
mod predict;
mod probs;
mod state;
mod superframe;

pub use decoder::Vp9Decoder;
pub use header::{
    ColorSpace, LoopFilterHeader, QuantHeader, SegmentationHeader, UncompressedHeader, Vp9FrameType,
    Vp9FrameType as HeaderFrameType,
};
pub use superframe::{Superframe, SuperframeIndex};

use data::*;

#[must_use]
pub fn quantizer_steps(dc_index: i32, ac_index: i32) -> (i16, i16) {
    (DC_QLOOKUP[dc_index.clamp(0, 255) as usize], AC_QLOOKUP[ac_index.clamp(0, 255) as usize])
}

fn quantizer_steps_at(dc_index: i32, ac_index: i32, depth: u8) -> (i32, i32) {
    let (dc, ac) = match depth {
        10 => (&DC_QLOOKUP_10, &AC_QLOOKUP_10),
        12 => (&DC_QLOOKUP_12, &AC_QLOOKUP_12),
        _ => (&DC_QLOOKUP, &AC_QLOOKUP),
    };
    (i32::from(dc[dc_index.clamp(0, 255) as usize]), i32::from(ac[ac_index.clamp(0, 255) as usize]))
}

fn scan_for(tx: usize, kind: usize) -> (&'static [i16], &'static [i16]) {
    match (tx, kind) {
        (0, 1) => (&ROW_SCAN_4X4, &ROW_SCAN_4X4_NB),
        (0, 2) => (&COL_SCAN_4X4, &COL_SCAN_4X4_NB),
        (0, _) => (&DEFAULT_SCAN_4X4, &DEFAULT_SCAN_4X4_NB),
        (1, 1) => (&ROW_SCAN_8X8, &ROW_SCAN_8X8_NB),
        (1, 2) => (&COL_SCAN_8X8, &COL_SCAN_8X8_NB),
        (1, _) => (&DEFAULT_SCAN_8X8, &DEFAULT_SCAN_8X8_NB),
        (2, 1) => (&ROW_SCAN_16X16, &ROW_SCAN_16X16_NB),
        (2, 2) => (&COL_SCAN_16X16, &COL_SCAN_16X16_NB),
        (2, _) => (&DEFAULT_SCAN_16X16, &DEFAULT_SCAN_16X16_NB),
        _ => (&DEFAULT_SCAN_32X32, &DEFAULT_SCAN_32X32_NB),
    }
}
