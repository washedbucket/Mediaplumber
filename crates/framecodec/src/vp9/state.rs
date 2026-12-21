//! Shared types. `Info` is the decoded mode information of one 8x8 position, `Picture` a reference frame with planes of 16 bit samples (padded to multiples of 64), `Frame` everything one frame's tiles need, including the above and left contexts.

use super::header::UncompressedHeader;
use super::probs::{Counts, FrameModes, Probs};
use std::sync::Arc;

pub const INTRA: i8 = 0;
pub const LAST: i8 = 1;
pub const GOLDEN: i8 = 2;
pub const ALTREF: i8 = 3;
pub const NONE: i8 = -1;

pub const DC: u8 = 0;
pub const NEARESTMV: u8 = 10;
pub const NEARMV: u8 = 11;
pub const ZEROMV: u8 = 12;
pub const NEWMV: u8 = 13;

pub const WIDE: [usize; 13] = [1, 1, 2, 2, 2, 4, 4, 4, 8, 8, 8, 16, 16];
pub const HIGH: [usize; 13] = [1, 2, 1, 2, 4, 2, 4, 8, 4, 8, 16, 8, 16];

#[derive(Clone, Copy, Default, PartialEq, Eq, Debug)]
pub struct Mv {
    pub row: i16,
    pub col: i16,
}

#[derive(Clone, Copy)]
pub struct Info {
    pub size: u8,
    pub skip: bool,
    pub no_residue: bool,
    pub tx: u8,
    pub segment: u8,
    pub reference: [i8; 2],
    pub mode: u8,
    pub sub_modes: [u8; 4],
    pub uv_mode: u8,
    pub filter: u8,
    pub mv: [[Mv; 2]; 4],
}

impl Default for Info {
    fn default() -> Self {
        Self {
            size: 0,
            skip: false,
            no_residue: false,
            tx: 0,
            segment: 0,
            reference: [INTRA, NONE],
            mode: DC,
            sub_modes: [DC; 4],
            uv_mode: DC,
            filter: 3,
            mv: [[Mv::default(); 2]; 4],
        }
    }
}

impl Info {
    pub fn inter(&self) -> bool {
        self.reference[0] > INTRA
    }

    pub fn compound(&self) -> bool {
        self.reference[1] > INTRA
    }
}

#[derive(Clone, Copy, Default)]
pub struct Saved {
    pub reference: [i8; 2],
    pub mv: [Mv; 2],
}

#[derive(Clone, Default)]
pub struct Plane {
    pub data: Vec<u16>,
    pub width: usize,
    pub height: usize,
    pub stride: usize,
}

impl Plane {
    pub fn new(width: usize, height: usize) -> Self {
        let stride = width.next_multiple_of(64);
        Self { data: vec![0; stride * height.next_multiple_of(64)], width, height, stride }
    }
}

#[derive(Clone)]
pub struct Picture {
    pub width: usize,
    pub height: usize,
    pub bit_depth: u8,
    pub subsampling_x: bool,
    pub subsampling_y: bool,
    pub planes: [Plane; 3],
}

#[derive(Clone, Default)]
pub struct Features {
    pub absolute: bool,
    pub enabled: [[bool; 4]; 8],
    pub data: [[i16; 4]; 8],
}

impl Features {
    pub const QUANT: usize = 0;
    pub const FILTER: usize = 1;
    pub const REFERENCE: usize = 2;
    pub const SKIP: usize = 3;
}

pub struct Frame<'a> {
    pub h: &'a UncompressedHeader,
    pub probs: Probs,
    pub modes: FrameModes,
    pub mi_rows: usize,
    pub mi_cols: usize,
    pub info: Vec<Info>,
    pub segments: Vec<u8>,
    pub old_segments: &'a [u8],
    pub old_motion: Option<&'a [Saved]>,
    pub features: Features,
    pub dequant: [[[i32; 2]; 2]; 8],
    pub counts: Box<Counts>,
    pub picture: Picture,
    pub refs: [Option<Arc<Picture>>; 3],
    pub above_nonzero: [Vec<u8>; 3],
    pub left_nonzero: [[u8; 16]; 3],
    pub above_partition: Vec<u8>,
    pub left_partition: [u8; 8],
    pub above_predicted: Vec<u8>,
    pub left_predicted: [u8; 8],
    pub tile_start: usize,
    pub tile_end: usize,
}

impl Frame<'_> {
    pub fn feature(&self, segment: u8, feature: usize) -> Option<i32> {
        (self.h.seg.enabled && self.features.enabled[usize::from(segment)][feature])
            .then(|| i32::from(self.features.data[usize::from(segment)][feature]))
    }

    pub fn above(&self, row: usize, col: usize) -> Option<&Info> {
        (row > 0).then(|| &self.info[(row - 1) * self.mi_cols + col])
    }

    pub fn left(&self, row: usize, col: usize) -> Option<&Info> {
        (col > self.tile_start).then(|| &self.info[row * self.mi_cols + col - 1])
    }
}
