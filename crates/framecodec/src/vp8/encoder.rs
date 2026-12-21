//! VP8 key-frame encoder (RFC 6386), the counterpart of the decoder next to it. Every frame it writes is a key frame:
//! each macroblock takes one of the four whole-block intra modes (DC, vertical, horizontal, TrueMotion) by the smallest
//! sum of absolute differences, luma goes through the 4x4 DCT and the second-order Walsh-Hadamard transform of the
//! sixteen DC values, chroma through the plain 4x4 DCT, and the coefficients are coded with the default token
//! probabilities. There is no loop filter, no segmentation, no 4x4 subblock modes and no inter prediction. The
//! reconstruction runs through the decoder's own prediction and inverse transform code, so prediction never drifts.
//!
//! - `BoolEncoder`: the boolean entropy encoder of RFC 6386 section 7.3.
//! - `Vp8Encoder::new(width, height, quality)`: `quality` 0..=100 picks the quantizer index.
//! - `Vp8Encoder::encode`: one frame from three planar 4:2:0 planes (chroma planes are `ceil(w/2)` wide) to a VP8 frame.
#![allow(clippy::needless_range_loop)]

use super::intra::predict_block;
use super::modes::{DC, HORIZONTAL, TRUE_MOTION, VERTICAL};
use super::picture::Picture;
use super::tables::*;
use super::transform::{idct_add, walsh_hadamard};

struct BoolEncoder {
    out: Vec<u8>,
    range: u32,
    bottom: u32,
    bit_count: i32,
}

impl BoolEncoder {
    fn new() -> BoolEncoder {
        BoolEncoder { out: Vec::new(), range: 255, bottom: 0, bit_count: 24 }
    }

    fn carry(&mut self) {
        let mut i = self.out.len();
        while i > 0 {
            i -= 1;
            if self.out[i] == 255 {
                self.out[i] = 0;
            } else {
                self.out[i] += 1;
                break;
            }
        }
    }

    fn write(&mut self, probability: u8, bit: bool) {
        let split = 1 + (((self.range - 1) * u32::from(probability)) >> 8);
        if bit {
            self.bottom = self.bottom.wrapping_add(split);
            self.range -= split;
        } else {
            self.range = split;
        }
        while self.range < 128 {
            self.range <<= 1;
            if self.bottom & (1 << 31) != 0 {
                self.carry();
            }
            self.bottom <<= 1;
            self.bit_count -= 1;
            if self.bit_count == 0 {
                self.out.push((self.bottom >> 24) as u8);
                self.bottom &= (1 << 24) - 1;
                self.bit_count = 8;
            }
        }
    }

    fn flag(&mut self, bit: bool) {
        self.write(128, bit);
    }

    fn literal(&mut self, value: u32, bits: u32) {
        for i in (0..bits).rev() {
            self.flag(value >> i & 1 == 1);
        }
    }

    fn finish(mut self) -> Vec<u8> {
        let mut c = self.bit_count;
        let mut v = self.bottom;
        if c <= 32 && v & (1u32.checked_shl((32 - c) as u32).unwrap_or(0)) != 0 {
            self.carry();
        }
        v <<= c & 7;
        c >>= 3;
        for _ in 0..c {
            v <<= 8;
        }
        for _ in 0..4 {
            self.out.push((v >> 24) as u8);
            v <<= 8;
        }
        self.out
    }
}

/// 4x4 DCT scaled the way the VP8 inverse transform expects: twice the orthonormal one.
fn forward_dct(block: &[i32; 16]) -> [f64; 16] {
    let basis: [[f64; 4]; 4] = std::array::from_fn(|u| {
        std::array::from_fn(|i| {
            let a = if u == 0 { 0.5 } else { std::f64::consts::FRAC_1_SQRT_2 };
            a * ((2 * i + 1) as f64 * u as f64 * std::f64::consts::PI / 8.0).cos()
        })
    });
    let mut out = [0f64; 16];
    for v in 0..4 {
        for u in 0..4 {
            let mut sum = 0.0;
            for i in 0..4 {
                for j in 0..4 {
                    sum += basis[v][i] * basis[u][j] * f64::from(block[i * 4 + j]);
                }
            }
            out[v * 4 + u] = 2.0 * sum;
        }
    }
    out
}

/// The second-order transform of the luma DC values, the inverse of the decoder's Walsh-Hadamard step.
fn forward_wht(dc: &[f64; 16]) -> [f64; 16] {
    const T: [[f64; 4]; 4] =
        [[1.0, 1.0, 1.0, 1.0], [1.0, 1.0, -1.0, -1.0], [1.0, -1.0, -1.0, 1.0], [1.0, -1.0, 1.0, -1.0]];
    let mut out = [0f64; 16];
    for r in 0..4 {
        for c in 0..4 {
            let mut sum = 0.0;
            for i in 0..4 {
                for j in 0..4 {
                    sum += T[i][r] * dc[i * 4 + j] * T[j][c];
                }
            }
            out[r * 4 + c] = sum / 2.0;
        }
    }
    out
}

fn quantize(coefficient: f64, factor: u16) -> i32 {
    let q = coefficient.abs() / f64::from(factor) + 0.42;
    let q = q.floor() as i32;
    if coefficient < 0.0 { -q } else { q }
}

#[derive(Clone, Copy, Default)]
struct Contexts {
    y: [u8; 4],
    u: [u8; 2],
    v: [u8; 2],
    y2: u8,
}

type BandProbs = [[[u8; 11]; 3]; 8];

/// Writes one block's tokens; returns whether anything other than an immediate end of block was written.
fn write_block(bits: &mut BoolEncoder, probs: &BandProbs, context: usize, first: usize, levels: &[i32; 16]) -> bool {
    let coded: [i32; 16] = std::array::from_fn(|position| levels[ZIGZAG[position]]);
    let Some(last) = (first..16).rev().find(|&p| coded[p] != 0) else {
        bits.write(probs[COEFF_BANDS[first]][context][0], false);
        return false;
    };
    let mut position = first;
    let mut p = &probs[COEFF_BANDS[position]][context];
    bits.write(p[0], true);
    loop {
        while coded[position] == 0 {
            bits.write(p[1], false);
            position += 1;
            p = &probs[COEFF_BANDS[position]][0];
        }
        bits.write(p[1], true);
        let magnitude = coded[position].abs();
        let next;
        if magnitude == 1 {
            bits.write(p[2], false);
            next = 1;
        } else {
            bits.write(p[2], true);
            next = 2;
            if magnitude <= 4 {
                bits.write(p[3], false);
                if magnitude == 2 {
                    bits.write(p[4], false);
                } else {
                    bits.write(p[4], true);
                    bits.write(p[5], magnitude == 4);
                }
            } else {
                bits.write(p[3], true);
                let category = if magnitude <= 10 {
                    bits.write(p[6], false);
                    let second = magnitude >= 7;
                    bits.write(p[7], second);
                    usize::from(second)
                } else {
                    bits.write(p[6], true);
                    let high = magnitude >= 35;
                    bits.write(p[8], high);
                    let low = if high { magnitude >= 67 } else { magnitude >= 19 };
                    bits.write(p[9 + usize::from(high)], low);
                    2 + usize::from(high) * 2 + usize::from(low)
                };
                let extra = magnitude - EXTRA_BIT_BASE[category];
                let count = EXTRA_BIT_PROBS[category].len();
                for (i, &probability) in EXTRA_BIT_PROBS[category].iter().enumerate() {
                    bits.write(probability, extra >> (count - 1 - i) & 1 == 1);
                }
            }
        }
        bits.flag(coded[position] < 0);
        position += 1;
        if position == 16 {
            return true;
        }
        p = &probs[COEFF_BANDS[position]][next];
        if position > last {
            bits.write(p[0], false);
            return true;
        }
        bits.write(p[0], true);
    }
}

pub struct Vp8Encoder {
    width: usize,
    height: usize,
    columns: usize,
    rows: usize,
    qi: usize,
}

impl Vp8Encoder {
    pub fn new(width: usize, height: usize, quality: u32) -> Result<Vp8Encoder, &'static str> {
        if width == 0 || height == 0 || width > 16383 || height > 16383 {
            return Err("vp8: the size must be 1 to 16383 in each direction");
        }
        let qi = (127 - (quality.min(100) as usize * 127 / 100)).min(127);
        Ok(Vp8Encoder { width, height, columns: width.div_ceil(16), rows: height.div_ceil(16), qi })
    }

    /// Copies a tightly packed plane into a macroblock-aligned picture plane, repeating the last row and column.
    fn load(plane: &mut super::picture::Plane, data: &[u8], width: usize, height: usize) {
        for y in 0..plane.height {
            let row = &data[y.min(height - 1) * width..][..width];
            let at = plane.at(0, y);
            for x in 0..plane.width {
                plane.data[at + x] = row[x.min(width - 1)];
            }
        }
    }

    /// Encodes one frame as a key frame. The planes are tightly packed: `width * height` luma samples and
    /// `ceil(width / 2) * ceil(height / 2)` for each chroma plane.
    pub fn encode(&self, y: &[u8], u: &[u8], v: &[u8]) -> Vec<u8> {
        let (cw, ch) = (self.width.div_ceil(2), self.height.div_ceil(2));
        let mut source = Picture::new(self.columns, self.rows);
        Self::load(&mut source.planes[0], y, self.width, self.height);
        Self::load(&mut source.planes[1], u, cw, ch);
        Self::load(&mut source.planes[2], v, cw, ch);
        let mut recon = Picture::new(self.columns, self.rows);
        let qi = self.qi;
        let factors: [[u16; 2]; 3] = [
            [DC_QUANT[qi], AC_QUANT[qi]],
            [DC_QUANT[qi] * 2, (u32::from(AC_QUANT[qi]) * 155 / 100).max(8) as u16],
            [DC_QUANT[qi].min(132), AC_QUANT[qi]],
        ];
        let mut modes = BoolEncoder::new();
        let mut tokens = BoolEncoder::new();
        modes.literal(0, 2);
        modes.flag(false);
        modes.flag(false);
        modes.literal(0, 6);
        modes.literal(0, 3);
        modes.flag(false);
        modes.literal(0, 2);
        modes.literal(qi as u32, 7);
        for _ in 0..5 {
            modes.flag(false);
        }
        modes.flag(true);
        for &update in COEFF_UPDATE_PROBS.as_flattened().as_flattened().as_flattened() {
            modes.write(update, false);
        }
        modes.flag(true);
        let prob_skip = 160u8;
        modes.literal(u32::from(prob_skip), 8);

        let mut above = vec![Contexts::default(); self.columns];
        for my in 0..self.rows {
            let mut left = Contexts::default();
            if my > 0 {
                let luma = &mut recon.planes[0];
                let edge = luma.at(luma.width - 1, my * 16 - 1);
                let value = luma.data[edge];
                luma.data[edge + 1..edge + 5].fill(value);
            }
            for mx in 0..self.columns {
                let (above_edge, left_edge) = (my > 0, mx > 0);
                let mut best = [(DC, u64::MAX); 2];
                for (slot, size) in [(0usize, 16usize), (1, 8)] {
                    for mode in [DC, VERTICAL, HORIZONTAL, TRUE_MOTION] {
                        if (mode == VERTICAL && !above_edge) || (mode == HORIZONTAL && !left_edge) {
                            continue;
                        }
                        let mut cost = 0u64;
                        let planes = if slot == 0 { 0..1 } else { 1..3 };
                        for p in planes {
                            let at = recon.planes[p].at(mx * size, my * size);
                            let stride = recon.planes[p].stride;
                            predict_block(&mut recon.planes[p].data, at, stride, size, mode, above_edge, left_edge);
                            let sat = source.planes[p].at(mx * size, my * size);
                            for row in 0..size {
                                for col in 0..size {
                                    let a = i32::from(recon.planes[p].data[at + row * stride + col]);
                                    let b = i32::from(source.planes[p].data[sat + row * stride + col]);
                                    cost += (a - b).unsigned_abs() as u64;
                                }
                            }
                        }
                        if cost < best[slot].1 {
                            best[slot] = (mode, cost);
                        }
                    }
                }
                let (luma_mode, chroma_mode) = (best[0].0, best[1].0);
                let mut levels = [[0i32; 16]; 25];
                let mut dequant = [[0i16; 16]; 24];
                let mut y2_dequant = [0i16; 16];
                // Prediction first, then the residual of every block against it.
                for (slot, size, mode) in [(0usize, 16usize, luma_mode), (1, 8, chroma_mode)] {
                    let planes = if slot == 0 { 0..1 } else { 1..3 };
                    for p in planes {
                        let at = recon.planes[p].at(mx * size, my * size);
                        let stride = recon.planes[p].stride;
                        predict_block(&mut recon.planes[p].data, at, stride, size, mode, above_edge, left_edge);
                    }
                }
                let mut dc = [0f64; 16];
                for b in 0..16 {
                    let (bx, by) = (b % 4, b / 4);
                    let at = recon.planes[0].at(mx * 16 + bx * 4, my * 16 + by * 4);
                    let sat = source.planes[0].at(mx * 16 + bx * 4, my * 16 + by * 4);
                    let stride = recon.planes[0].stride;
                    let residual: [i32; 16] = std::array::from_fn(|i| {
                        let (r, c) = (i / 4, i % 4);
                        i32::from(source.planes[0].data[sat + r * stride + c])
                            - i32::from(recon.planes[0].data[at + r * stride + c])
                    });
                    let coefficients = forward_dct(&residual);
                    dc[b] = coefficients[0];
                    for i in 1..16 {
                        let q = quantize(coefficients[i], factors[0][1]);
                        levels[b][i] = q;
                        dequant[b][i] = (q * i32::from(factors[0][1])) as i16;
                    }
                }
                for (i, c) in forward_wht(&dc).into_iter().enumerate() {
                    let q = quantize(c, factors[1][0]);
                    levels[24][i] = q;
                    y2_dequant[i] = (q * i32::from(factors[1][0])) as i16;
                }
                // The Y2 block has its own AC factor for every position but the first.
                let y2_ac = forward_wht(&dc);
                for i in 1..16 {
                    let q = quantize(y2_ac[i], factors[1][1]);
                    levels[24][i] = q;
                    y2_dequant[i] = (q * i32::from(factors[1][1])) as i16;
                }
                for (number, dcs) in walsh_hadamard(&y2_dequant).into_iter().enumerate() {
                    dequant[number][0] = dcs;
                }
                for plane in 1..3 {
                    for b in 0..4 {
                        let (bx, by) = (b % 2, b / 2);
                        let at = recon.planes[plane].at(mx * 8 + bx * 4, my * 8 + by * 4);
                        let sat = source.planes[plane].at(mx * 8 + bx * 4, my * 8 + by * 4);
                        let stride = recon.planes[plane].stride;
                        let residual: [i32; 16] = std::array::from_fn(|i| {
                            let (r, c) = (i / 4, i % 4);
                            i32::from(source.planes[plane].data[sat + r * stride + c])
                                - i32::from(recon.planes[plane].data[at + r * stride + c])
                        });
                        let coefficients = forward_dct(&residual);
                        let number = 16 + (plane - 1) * 4 + b;
                        for i in 0..16 {
                            let factor = factors[2][usize::from(i > 0)];
                            let q = quantize(coefficients[i], factor);
                            levels[number][i] = q;
                            dequant[number][i] = (q * i32::from(factor)) as i16;
                        }
                    }
                }
                let skip = levels[24].iter().all(|&q| q == 0)
                    && levels[..16].iter().all(|b| b[1..].iter().all(|&q| q == 0))
                    && levels[16..24].iter().all(|b| b.iter().all(|&q| q == 0));
                // Modes.
                modes.write(prob_skip, skip);
                let p = &KF_Y_MODE_PROBS;
                match luma_mode {
                    DC => {
                        modes.write(p[0], true);
                        modes.write(p[1], false);
                        modes.write(p[2], false);
                    }
                    VERTICAL => {
                        modes.write(p[0], true);
                        modes.write(p[1], false);
                        modes.write(p[2], true);
                    }
                    HORIZONTAL => {
                        modes.write(p[0], true);
                        modes.write(p[1], true);
                        modes.write(p[3], false);
                    }
                    _ => {
                        modes.write(p[0], true);
                        modes.write(p[1], true);
                        modes.write(p[3], true);
                    }
                }
                let q = &KF_UV_MODE_PROBS;
                match chroma_mode {
                    DC => modes.write(q[0], false),
                    VERTICAL => {
                        modes.write(q[0], true);
                        modes.write(q[1], false);
                    }
                    HORIZONTAL => {
                        modes.write(q[0], true);
                        modes.write(q[1], true);
                        modes.write(q[2], false);
                    }
                    _ => {
                        modes.write(q[0], true);
                        modes.write(q[1], true);
                        modes.write(q[2], true);
                    }
                }
                // Tokens.
                let context = &mut above[mx];
                if skip {
                    *context = Contexts::default();
                    left = Contexts::default();
                } else {
                    let probs = &DEFAULT_COEFF_PROBS;
                    let mut put = |a: &mut u8, l: &mut u8, kind: usize, first: usize, block: &[i32; 16]| {
                        let coded = write_block(&mut tokens, &probs[kind], usize::from(*a + *l), first, block);
                        *a = u8::from(coded);
                        *l = u8::from(coded);
                    };
                    put(&mut context.y2, &mut left.y2, 1, 0, &levels[24]);
                    for i in 0..16 {
                        put(&mut context.y[i % 4], &mut left.y[i / 4], 0, 1, &levels[i]);
                    }
                    for i in 0..4 {
                        put(&mut context.u[i % 2], &mut left.u[i / 2], 2, 0, &levels[16 + i]);
                    }
                    for i in 0..4 {
                        put(&mut context.v[i % 2], &mut left.v[i / 2], 2, 0, &levels[20 + i]);
                    }
                }
                // Reconstruction.
                if !skip {
                    for b in 0..16 {
                        let at = recon.planes[0].at(mx * 16 + (b % 4) * 4, my * 16 + (b / 4) * 4);
                        let stride = recon.planes[0].stride;
                        idct_add(&dequant[b], &mut recon.planes[0].data, at, stride);
                    }
                    for plane in 1..3 {
                        for b in 0..4 {
                            let at = recon.planes[plane].at(mx * 8 + (b % 2) * 4, my * 8 + (b / 2) * 4);
                            let stride = recon.planes[plane].stride;
                            idct_add(&dequant[16 + (plane - 1) * 4 + b], &mut recon.planes[plane].data, at, stride);
                        }
                    }
                }
            }
        }
        let first = modes.finish();
        let second = tokens.finish();
        let mut frame = Vec::with_capacity(10 + first.len() + second.len());
        let tag = (first.len() as u32) << 5 | 1 << 4;
        frame.extend_from_slice(&tag.to_le_bytes()[..3]);
        frame.extend_from_slice(&[0x9d, 0x01, 0x2a]);
        frame.extend_from_slice(&(self.width as u16).to_le_bytes());
        frame.extend_from_slice(&(self.height as u16).to_le_bytes());
        frame.extend_from_slice(&first);
        frame.extend_from_slice(&second);
        frame
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{DecoderConfig, VideoDecoder};
    use oximedia_core::CodecId;

    #[test]
    fn decodes_back_close_to_the_input() {
        let (w, h) = (50usize, 38usize);
        let y: Vec<u8> = (0..w * h).map(|i| ((i % w) * 4 + (i / w) * 3) as u8).collect();
        let (cw, ch) = (w.div_ceil(2), h.div_ceil(2));
        let u: Vec<u8> = (0..cw * ch).map(|i| (100 + i % cw) as u8).collect();
        let v: Vec<u8> = (0..cw * ch).map(|i| (150 - i / cw) as u8).collect();
        let frame = Vp8Encoder::new(w, h, 90).unwrap().encode(&y, &u, &v);
        let mut d = super::super::Vp8Decoder::new(DecoderConfig { codec: CodecId::Vp8, ..Default::default() }).unwrap();
        d.send_packet(&frame, 0).unwrap();
        let out = d.receive_frame().unwrap().unwrap();
        assert_eq!((out.width as usize, out.height as usize), (w, h));
        for (plane, src) in out.planes.iter().zip([&y, &u, &v]) {
            let err: f64 =
                plane.data.iter().zip(src.iter()).map(|(a, b)| (f64::from(*a) - f64::from(*b)).powi(2)).sum::<f64>()
                    / src.len() as f64;
            assert!(err < 12.0, "mse {err}");
        }
    }
}
