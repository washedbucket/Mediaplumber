//! DCT token decoding and dequantization (RFC 6386 sections 13 and 14.1).
//!
//! - `read_block`: token tree for one 4x4 block. No end-of-block check follows a zero token. Values are multiplied by the DC or AC factor and written in zigzag order, truncated to 16 bits. Returns whether anything other than an immediate end of block was read.
//! - `Contexts`: the nonzero flags of the row above and the column to the left for Y, U, V and Y2. A skipped macroblock without a Y2 block leaves the Y2 flag as it was.
//! - `Residual`: the Y2 block and 24 coefficient blocks (16 Y, 4 U, 4 V).
//! - `read_residual`: reads all blocks of one macroblock. Block types: 1 for Y2, 0 for luma after Y2 (starting at coefficient 1), 2 for chroma, 3 for luma with DC.

use super::bool::BoolDecoder;
use super::header::CoeffProbs;
use super::tables::*;

type BandProbs = [[[u8; 11]; 3]; 8];

fn read_extra(bits: &mut BoolDecoder, category: usize) -> i32 {
    let extra = EXTRA_BIT_PROBS[category].iter().fold(0, |value, &p| value * 2 + i32::from(bits.read(p)));
    EXTRA_BIT_BASE[category] + extra
}

fn read_block(
    bits: &mut BoolDecoder,
    probs: &BandProbs,
    context: usize,
    first: usize,
    factors: [u16; 2],
    out: &mut [i16; 16],
) -> bool {
    let mut position = first;
    let mut p = &probs[COEFF_BANDS[position]][context];
    if !bits.read(p[0]) {
        return false;
    }
    loop {
        while !bits.read(p[1]) {
            position += 1;
            if position == 16 {
                return true;
            }
            p = &probs[COEFF_BANDS[position]][0];
        }
        let mut next = 2;
        let value = if !bits.read(p[2]) {
            next = 1;
            1
        } else if !bits.read(p[3]) {
            if !bits.read(p[4]) { 2 } else { 3 + i32::from(bits.read(p[5])) }
        } else if !bits.read(p[6]) {
            let second = bits.read(p[7]);
            read_extra(bits, usize::from(second))
        } else {
            let high = bits.read(p[8]);
            let low = bits.read(p[9 + usize::from(high)]);
            read_extra(bits, 2 + usize::from(high) * 2 + usize::from(low))
        };
        let signed = if bits.flag() { -value } else { value };
        out[ZIGZAG[position]] = (signed * i32::from(factors[usize::from(position > 0)])) as i16;
        position += 1;
        if position == 16 {
            return true;
        }
        p = &probs[COEFF_BANDS[position]][next];
        if !bits.read(p[0]) {
            return true;
        }
    }
}

#[derive(Clone, Copy, Default)]
pub struct Contexts {
    y: [u8; 4],
    u: [u8; 2],
    v: [u8; 2],
    y2: u8,
}

impl Contexts {
    pub fn clear(&mut self, with_y2: bool) {
        let y2 = if with_y2 { 0 } else { self.y2 };
        *self = Contexts { y2, ..Contexts::default() };
    }
}

pub struct Residual {
    pub y2: [i16; 16],
    pub blocks: [[i16; 16]; 24],
}

impl Residual {
    pub fn new() -> Self {
        Residual { y2: [0; 16], blocks: [[0; 16]; 24] }
    }
}

pub fn read_residual(
    bits: &mut BoolDecoder,
    probs: &CoeffProbs,
    factors: &[[u16; 2]; 3],
    has_y2: bool,
    above: &mut Contexts,
    left: &mut Contexts,
    out: &mut Residual,
) -> bool {
    let mut any = false;
    let mut block = |a: &mut u8, l: &mut u8, kind: usize, first: usize, factor: [u16; 2], target: &mut [i16; 16]| {
        let coded = read_block(bits, &probs[kind], usize::from(*a + *l), first, factor, target);
        *a = u8::from(coded);
        *l = u8::from(coded);
        any |= coded;
    };
    let (mut kind, mut first) = (3, 0);
    if has_y2 {
        block(&mut above.y2, &mut left.y2, 1, 0, factors[1], &mut out.y2);
        (kind, first) = (0, 1);
    }
    for i in 0..16 {
        block(&mut above.y[i % 4], &mut left.y[i / 4], kind, first, factors[0], &mut out.blocks[i]);
    }
    for i in 0..4 {
        block(&mut above.u[i % 2], &mut left.u[i / 2], 2, 0, factors[2], &mut out.blocks[16 + i]);
    }
    for i in 0..4 {
        block(&mut above.v[i % 2], &mut left.v[i / 2], 2, 0, factors[2], &mut out.blocks[20 + i]);
    }
    any
}
