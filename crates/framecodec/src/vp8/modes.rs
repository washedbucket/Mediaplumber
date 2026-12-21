//! Per-macroblock prediction records from the first partition (RFC 6386 sections 10, 11, 16 and 17).
//!
//! `Macroblock` holds the luma mode, chroma mode, reference frame, segment, skip flag, whether any coefficient was coded, sixteen subblock modes and sixteen motion vectors. Vectors are row, column in eighths of a luma pixel (the coded quarter-pixel value doubled). Intra macroblocks store zero vectors.
//!
//! `Position` gives the macroblock coordinates and clamps a predicted vector so the block stays within one macroblock of the picture.
//!
//! - `read_macroblock`: segment id, skip flag, intra or inter. Key frames use contextual subblock mode probabilities from the blocks above and left; inter frames use fixed or frame-header probabilities.
//! - `survey`: the near vector search over the above, left and above-left neighbours with weights 2, 2, 1, including sign bias inversion, and the mode probabilities derived from the scores.
//! - `read_split`: the four split layouts and the per-part sub-vector modes, whose probability context compares the left and above vectors.
//! - `read_component`: one vector component, short tree or long bits.

use super::bool::BoolDecoder;
use super::header::FrameHeader;
use super::tables::*;

pub const DC: u8 = 0;
pub const VERTICAL: u8 = 1;
pub const HORIZONTAL: u8 = 2;
pub const TRUE_MOTION: u8 = 3;
pub const SUBBLOCKS: u8 = 4;
pub const NEAREST: u8 = 5;
pub const NEAR: u8 = 6;
pub const ZERO: u8 = 7;
pub const NEW: u8 = 8;
pub const SPLIT: u8 = 9;

pub const INTRA: u8 = 0;
pub const LAST: u8 = 1;
pub const GOLDEN: u8 = 2;
pub const ALTREF: u8 = 3;

pub type MotionVector = [i16; 2];

#[derive(Clone, Copy, Default)]
pub struct Macroblock {
    pub mode: u8,
    pub chroma_mode: u8,
    pub reference: u8,
    pub segment: u8,
    pub skip: bool,
    pub coded: bool,
    pub submodes: [u8; 16],
    pub vectors: [MotionVector; 16],
}

pub struct Position {
    pub x: usize,
    pub y: usize,
    pub columns: usize,
    pub rows: usize,
}

impl Position {
    fn index(&self) -> usize {
        self.y * self.columns + self.x
    }

    fn clamp(&self, vector: MotionVector) -> MotionVector {
        let bound = |value: i16, before: usize, count: usize| {
            let low = -(before as i32) * 128 - 128;
            let high = (count - 1 - before) as i32 * 128 + 128;
            i32::from(value).clamp(low, high) as i16
        };
        [bound(vector[0], self.y, self.rows), bound(vector[1], self.x, self.columns)]
    }
}

fn submode_of(mode: u8) -> u8 {
    match mode {
        VERTICAL => 2,
        HORIZONTAL => 3,
        TRUE_MOTION => 1,
        _ => 0,
    }
}

fn read_submode(bits: &mut BoolDecoder, p: &[u8; 9]) -> u8 {
    if !bits.read(p[0]) {
        0
    } else if !bits.read(p[1]) {
        1
    } else if !bits.read(p[2]) {
        2
    } else if !bits.read(p[3]) {
        if !bits.read(p[4]) {
            3
        } else if !bits.read(p[5]) {
            5
        } else {
            6
        }
    } else if !bits.read(p[6]) {
        4
    } else if !bits.read(p[7]) {
        7
    } else if !bits.read(p[8]) {
        8
    } else {
        9
    }
}

fn read_chroma_mode(bits: &mut BoolDecoder, p: &[u8; 3]) -> u8 {
    if !bits.read(p[0]) {
        DC
    } else if !bits.read(p[1]) {
        VERTICAL
    } else if !bits.read(p[2]) {
        HORIZONTAL
    } else {
        TRUE_MOTION
    }
}

fn read_component(bits: &mut BoolDecoder, p: &[u8; 19]) -> i16 {
    let mut magnitude: i32 = 0;
    if bits.read(p[0]) {
        for bit in [0, 1, 2, 9, 8, 7, 6, 5, 4] {
            magnitude |= i32::from(bits.read(p[9 + bit])) << bit;
        }
        if magnitude & 0xfff0 == 0 || bits.read(p[12]) {
            magnitude += 8;
        }
    } else {
        let tree = &p[2..9];
        if !bits.read(tree[0]) {
            let high = bits.read(tree[1]);
            let low = bits.read(tree[if high { 3 } else { 2 }]);
            magnitude = i32::from(high) * 2 + i32::from(low);
        } else {
            let high = bits.read(tree[4]);
            let low = bits.read(tree[if high { 6 } else { 5 }]);
            magnitude = 4 + i32::from(high) * 2 + i32::from(low);
        }
    }
    if magnitude != 0 && bits.read(p[1]) {
        magnitude = -magnitude;
    }
    (magnitude * 2) as i16
}

fn read_vector(bits: &mut BoolDecoder, header: &FrameHeader, base: MotionVector) -> MotionVector {
    let row = read_component(bits, &header.mv_probs[0]);
    let column = read_component(bits, &header.mv_probs[1]);
    [base[0].wrapping_add(row), base[1].wrapping_add(column)]
}

struct Candidates {
    best: MotionVector,
    nearest: MotionVector,
    near: MotionVector,
    probabilities: [u8; 4],
}

fn survey(header: &FrameHeader, macroblocks: &[Macroblock], at: &Position, reference: u8) -> Candidates {
    let index = at.index();
    let above = (at.y > 0).then(|| &macroblocks[index - at.columns]);
    let left = (at.x > 0).then(|| &macroblocks[index - 1]);
    let corner = (at.y > 0 && at.x > 0).then(|| &macroblocks[index - at.columns - 1]);
    let sign_bias = [false, false, header.sign_bias_golden, header.sign_bias_altref];

    let mut vectors = [[0i16; 2]; 4];
    let mut scores = [0usize; 4];
    let mut found = 0;
    for (neighbour, weight) in [(above, 2), (left, 2), (corner, 1)] {
        let Some(neighbour) = neighbour.filter(|n| n.reference != INTRA) else { continue };
        let mut vector = neighbour.vectors[15];
        if vector == [0, 0] {
            scores[0] += weight;
            continue;
        }
        if sign_bias[usize::from(neighbour.reference)] != sign_bias[usize::from(reference)] {
            vector = [vector[0].wrapping_neg(), vector[1].wrapping_neg()];
        }
        if found == 0 || vector != vectors[found] {
            found += 1;
            vectors[found] = vector;
        }
        scores[found] += weight;
    }
    if scores[3] > 0 && vectors[found] == vectors[1] {
        scores[1] += 1;
    }
    let split = |n: Option<&Macroblock>| usize::from(n.is_some_and(|n| n.reference != INTRA && n.mode == SPLIT));
    scores[3] = (split(above) + split(left)) * 2 + split(corner);
    if scores[2] > scores[1] {
        scores.swap(1, 2);
        vectors.swap(1, 2);
    }
    if scores[1] >= scores[0] {
        vectors[0] = vectors[1];
    }
    Candidates {
        best: at.clamp(vectors[0]),
        nearest: at.clamp(vectors[1]),
        near: at.clamp(vectors[2]),
        probabilities: std::array::from_fn(|i| MODE_CONTEXTS[scores[i]][i]),
    }
}

fn read_split(
    bits: &mut BoolDecoder,
    header: &FrameHeader,
    macroblocks: &mut [Macroblock],
    at: &Position,
    best: MotionVector,
) {
    let layout = if !bits.read(SPLIT_PROBS[0]) {
        3
    } else if !bits.read(SPLIT_PROBS[1]) {
        2
    } else {
        usize::from(bits.read(SPLIT_PROBS[2]))
    };
    let map = &SPLIT_MAPS[layout];
    let index = at.index();
    let above = if at.y > 0 { macroblocks[index - at.columns].vectors } else { [[0; 2]; 16] };
    let left = if at.x > 0 { macroblocks[index - 1].vectors } else { [[0; 2]; 16] };
    let mut vectors = [[0i16; 2]; 16];
    for part in 0..=map[15] {
        let first = map.iter().position(|&p| p == part).unwrap_or(0);
        let l = if first % 4 > 0 { vectors[first - 1] } else { left[first + 3] };
        let a = if first >= 4 { vectors[first - 4] } else { above[first + 12] };
        let context = if l == a {
            if l == [0, 0] { 4 } else { 3 }
        } else if a == [0, 0] {
            2
        } else if l == [0, 0] {
            1
        } else {
            0
        };
        let p = &SUB_MV_PROBS[context];
        let vector = if !bits.read(p[0]) {
            l
        } else if !bits.read(p[1]) {
            a
        } else if !bits.read(p[2]) {
            [0, 0]
        } else {
            read_vector(bits, header, best)
        };
        for (slot, &owner) in vectors.iter_mut().zip(map) {
            if owner == part {
                *slot = vector;
            }
        }
    }
    macroblocks[index].vectors = vectors;
}

pub fn read_macroblock(bits: &mut BoolDecoder, header: &FrameHeader, macroblocks: &mut [Macroblock], at: &Position) {
    let index = at.index();
    if header.update_segment_map {
        let p = &header.segment_tree_probs;
        macroblocks[index].segment =
            if !bits.read(p[0]) { u8::from(bits.read(p[1])) } else { 2 + u8::from(bits.read(p[2])) };
    }
    macroblocks[index].skip = header.skip_enabled && bits.read(header.prob_skip_false);

    if !header.key_frame && bits.read(header.prob_intra) {
        read_inter(bits, header, macroblocks, at);
        return;
    }

    let mode = if header.key_frame {
        let p = &KF_Y_MODE_PROBS;
        if !bits.read(p[0]) {
            SUBBLOCKS
        } else if !bits.read(p[1]) {
            if bits.read(p[2]) { VERTICAL } else { DC }
        } else if bits.read(p[3]) {
            TRUE_MOTION
        } else {
            HORIZONTAL
        }
    } else {
        let p = &header.y_mode_probs;
        if !bits.read(p[0]) {
            DC
        } else if !bits.read(p[1]) {
            if bits.read(p[2]) { HORIZONTAL } else { VERTICAL }
        } else if bits.read(p[3]) {
            SUBBLOCKS
        } else {
            TRUE_MOTION
        }
    };

    let mut submodes = [submode_of(mode); 16];
    if mode == SUBBLOCKS {
        for block in 0..16 {
            submodes[block] = if header.key_frame {
                let above = if block >= 4 {
                    submodes[block - 4]
                } else if at.y > 0 {
                    macroblocks[index - at.columns].submodes[block + 12]
                } else {
                    0
                };
                let left = if block % 4 > 0 {
                    submodes[block - 1]
                } else if at.x > 0 {
                    macroblocks[index - 1].submodes[block + 3]
                } else {
                    0
                };
                read_submode(bits, &KF_SUBMODE_PROBS[usize::from(above)][usize::from(left)])
            } else {
                read_submode(bits, &SUBMODE_PROBS)
            };
        }
    }
    let chroma_probs = if header.key_frame { &KF_UV_MODE_PROBS } else { &header.uv_mode_probs };
    let chroma_mode = read_chroma_mode(bits, chroma_probs);
    let info = &mut macroblocks[index];
    info.mode = mode;
    info.chroma_mode = chroma_mode;
    info.reference = INTRA;
    info.submodes = submodes;
    info.vectors = [[0; 2]; 16];
}

fn read_inter(bits: &mut BoolDecoder, header: &FrameHeader, macroblocks: &mut [Macroblock], at: &Position) {
    let reference = if !bits.read(header.prob_last) {
        LAST
    } else if !bits.read(header.prob_golden) {
        GOLDEN
    } else {
        ALTREF
    };
    let near = survey(header, macroblocks, at, reference);
    let p = near.probabilities;
    let (mode, vector) = if !bits.read(p[0]) {
        (ZERO, [0, 0])
    } else if !bits.read(p[1]) {
        (NEAREST, near.nearest)
    } else if !bits.read(p[2]) {
        (NEAR, near.near)
    } else if !bits.read(p[3]) {
        (NEW, read_vector(bits, header, near.best))
    } else {
        (SPLIT, [0, 0])
    };
    let index = at.index();
    if mode == SPLIT {
        read_split(bits, header, macroblocks, at, near.best);
    } else {
        macroblocks[index].vectors = [vector; 16];
    }
    let info = &mut macroblocks[index];
    info.mode = mode;
    info.reference = reference;
    info.submodes = [0; 16];
}
