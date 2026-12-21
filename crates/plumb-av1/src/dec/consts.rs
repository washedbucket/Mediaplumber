//! Block sizes, transform sizes, prediction modes and the small lookup tables the specification defines over them.

pub const BLOCK_4X4: usize = 0;
pub const BLOCK_8X8: usize = 3;
pub const BLOCK_32X32: usize = 9;
pub const BLOCK_64X64: usize = 12;
pub const BLOCK_128X128: usize = 15;

/// Width and height of each block size in units of four samples.
pub const BLOCK_W4: [usize; 22] = [1, 1, 2, 2, 2, 4, 4, 4, 8, 8, 8, 16, 16, 16, 32, 32, 1, 4, 2, 8, 4, 16];
pub const BLOCK_H4: [usize; 22] = [1, 2, 1, 2, 4, 2, 4, 8, 4, 8, 16, 8, 16, 32, 16, 32, 4, 1, 8, 2, 16, 4];

/// The block size of `w4` by `h4` units of four samples.
pub fn block_size(w4: usize, h4: usize) -> usize {
    (0..22).find(|&b| BLOCK_W4[b] == w4 && BLOCK_H4[b] == h4).unwrap_or(BLOCK_4X4)
}

pub const SIZE_GROUP: [usize; 22] = [0, 0, 0, 1, 1, 1, 2, 2, 2, 3, 3, 3, 3, 3, 3, 3, 0, 0, 1, 1, 2, 2];

/// The position of a block size in tables laid out from the largest block down.
pub const SIZE_FROM_LARGEST: [usize; 22] =
    [21, 20, 18, 17, 16, 13, 12, 11, 8, 7, 6, 4, 3, 2, 1, 0, 19, 14, 15, 9, 10, 5];

pub const TX_4X4: usize = 0;
pub const TX_8X8: usize = 1;
pub const TX_16X16: usize = 2;
pub const TX_32X32: usize = 3;

pub const TX_W: [usize; 19] = [4, 8, 16, 32, 64, 4, 8, 8, 16, 16, 32, 32, 64, 4, 16, 8, 32, 16, 64];
pub const TX_H: [usize; 19] = [4, 8, 16, 32, 64, 8, 4, 16, 8, 32, 16, 64, 32, 16, 4, 32, 8, 64, 16];

pub fn tx_size(w: usize, h: usize) -> usize {
    (0..19).find(|&t| TX_W[t] == w && TX_H[t] == h).unwrap_or(TX_4X4)
}

/// The square transform size of the shorter and of the longer side.
pub fn tx_square(t: usize) -> usize {
    (TX_W[t].min(TX_H[t]).trailing_zeros() - 2) as usize
}

pub fn tx_square_up(t: usize) -> usize {
    (TX_W[t].max(TX_H[t]).trailing_zeros() - 2) as usize
}

/// One step of splitting a transform.
pub fn split_tx(t: usize) -> usize {
    let (w, h) = (TX_W[t], TX_H[t]);
    if w > h {
        tx_size(w / 2, h)
    } else if h > w {
        tx_size(w, h / 2)
    } else {
        tx_size((w / 2).max(4), (h / 2).max(4))
    }
}

/// The largest transform a block can use.
pub fn max_rect_tx(block: usize) -> usize {
    let (w, h) = (BLOCK_W4[block] * 4, BLOCK_H4[block] * 4);
    tx_size(w.min(64), h.min(64))
}

pub const MAX_TX_DEPTH: [usize; 22] = [0, 1, 1, 1, 2, 2, 2, 3, 3, 3, 4, 4, 4, 4, 4, 4, 2, 2, 3, 3, 4, 4];

pub const ROW_SHIFT: [u32; 19] = [0, 1, 2, 2, 2, 0, 0, 1, 1, 1, 1, 1, 1, 1, 1, 2, 2, 2, 2];

pub const DC_PRED: u8 = 0;
pub const V_PRED: u8 = 1;
pub const H_PRED: u8 = 2;
pub const D67_PRED: u8 = 8;
pub const SMOOTH_PRED: u8 = 9;
pub const SMOOTH_V_PRED: u8 = 10;
pub const SMOOTH_H_PRED: u8 = 11;
pub const PAETH_PRED: u8 = 12;
pub const CFL_PRED: u8 = 13;
pub const NEARESTMV: u8 = 13;
pub const NEARMV: u8 = 14;
pub const GLOBALMV: u8 = 15;
pub const NEWMV: u8 = 16;
pub const NEAREST_NEARESTMV: u8 = 17;
pub const NEAR_NEARMV: u8 = 18;
pub const NEAREST_NEWMV: u8 = 19;
pub const NEW_NEARESTMV: u8 = 20;
pub const NEAR_NEWMV: u8 = 21;
pub const NEW_NEARMV: u8 = 22;
pub const GLOBAL_GLOBALMV: u8 = 23;
pub const NEW_NEWMV: u8 = 24;

pub const MODE_TO_ANGLE: [i32; 13] = [0, 90, 180, 45, 135, 113, 157, 203, 67, 0, 0, 0, 0];
pub const INTRA_MODE_CONTEXT: [usize; 13] = [0, 1, 2, 3, 4, 4, 4, 4, 3, 0, 1, 2, 0];
pub const FILTER_INTRA_DIR: [u8; 5] = [DC_PRED, V_PRED, H_PRED, 6, DC_PRED];

pub const INTRA: i8 = 0;
pub const NONE_FRAME: i8 = -1;
pub const LAST: i8 = 1;
pub const LAST2: i8 = 2;
pub const LAST3: i8 = 3;
pub const GOLDEN: i8 = 4;
pub const BWDREF: i8 = 5;
pub const ALTREF2: i8 = 6;
pub const ALTREF: i8 = 7;

pub const SIMPLE: u8 = 0;
pub const OBMC: u8 = 1;
pub const WARPED: u8 = 2;

pub const COMPOUND_WEDGE: u8 = 0;
pub const COMPOUND_DIFFWTD: u8 = 1;
pub const COMPOUND_AVERAGE: u8 = 2;
pub const COMPOUND_INTRA: u8 = 3;
pub const COMPOUND_DISTANCE: u8 = 4;

pub const DCT_DCT: u8 = 0;
pub const IDTX: u8 = 9;
pub const V_DCT: u8 = 10;

/// Segmentation features, as indices into a segment's data.
pub const SEG_ALT_Q: usize = 0;
pub const SEG_REF_FRAME: usize = 5;
pub const SEG_SKIP: usize = 6;
pub const SEG_GLOBALMV: usize = 7;

pub const WARPEDMODEL_PREC_BITS: u32 = 16;

pub fn round2(x: i32, n: u32) -> i32 {
    if n == 0 { x } else { (x + (1 << (n - 1))) >> n }
}

pub fn round2_i64(x: i64, n: u32) -> i64 {
    if n == 0 { x } else { (x + (1i64 << (n - 1))) >> n }
}

pub fn round2_signed(x: i32, n: u32) -> i32 {
    if x >= 0 { round2(x, n) } else { -round2(-x, n) }
}
