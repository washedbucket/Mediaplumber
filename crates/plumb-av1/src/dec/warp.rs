//! Warped motion: fitting the local model to the neighbours' vectors, checking that a model can be applied by
//! shearing, and the warp filter (specification 7.11.3.5 to 7.11.3.8).

use super::consts::*;
use super::frame::Plane;
use super::spec_tables::WARPED_FILTERS;

/// The reciprocal of a positive number as a multiplier and a right shift.
fn divisor(d: i64) -> (i64, u32) {
    let magnitude = d.unsigned_abs();
    let n = 63 - magnitude.leading_zeros();
    let e = magnitude - (1u64 << n);
    let f = if n > 8 { (e + (1 << (n - 9))) >> (n - 8) } else { e << (8 - n) };
    let factor = ((1i64 << 22) + (256 + f as i64) / 2) / (256 + f as i64);
    (if d < 0 { -factor } else { factor }, n + 14)
}

fn signed_shift(v: i64, n: u32) -> i64 {
    if v < 0 { -round2_i64(-v, n) } else { round2_i64(v, n) }
}

/// The four shear parameters of a model, or `None` if it warps too strongly to be applied.
pub fn shear(m: &[i32; 6]) -> Option<[i32; 4]> {
    if m[2] <= 0 {
        return None;
    }
    let clamp = |v: i64| v.clamp(-32768, 32767);
    let (factor, shift) = divisor(i64::from(m[2]));
    let alpha = clamp(i64::from(m[2]) - 65536);
    let beta = clamp(i64::from(m[3]));
    let v = i64::from(m[4]) << 16;
    let gamma = clamp(signed_shift(v * factor, shift));
    let w = i64::from(m[3]) * i64::from(m[4]);
    let delta = clamp(i64::from(m[5]) - signed_shift(w * factor, shift) - 65536);
    let reduce = |v: i64| (signed_shift(v, 6) << 6) as i32;
    let [a, b, g, d] = [reduce(alpha), reduce(beta), reduce(gamma), reduce(delta)];
    (4 * a.abs() + 7 * b.abs() < 65536 && 4 * g.abs() + 4 * d.abs() < 65536).then_some([a, b, g, d])
}

/// The affine model that best maps the sample positions to where their vectors point, anchored at the block's middle.
pub fn estimate(samples: &[[i32; 4]], mid_x: i32, mid_y: i32, mv: [i16; 2]) -> Option<[i32; 6]> {
    let (mut a00, mut a01, mut a11) = (0i64, 0i64, 0i64);
    let (mut bx0, mut bx1, mut by0, mut by1) = (0i64, 0i64, 0i64, 0i64);
    let (suy, sux) = (mid_y * 8, mid_x * 8);
    let (duy, dux) = (suy + i32::from(mv[0]), sux + i32::from(mv[1]));
    let product = |a: i32, b: i32| i64::from(((a * b) >> 2) + (a + b));
    for &[cy, cx, ty, tx] in samples {
        let (sy, sx) = (cy - suy, cx - sux);
        let (dy, dx) = (ty - duy, tx - dux);
        if (sx - dx).abs() < 256 && (sy - dy).abs() < 256 {
            a00 += product(sx, sx) + 8;
            a01 += product(sx, sy) + 4;
            a11 += product(sy, sy) + 8;
            bx0 += product(sx, dx) + 8;
            bx1 += product(sy, dx) + 4;
            by0 += product(sx, dy) + 4;
            by1 += product(sy, dy) + 8;
        }
    }
    let det = a00 * a11 - a01 * a01;
    if det == 0 {
        return None;
    }
    let (mut factor, mut shift) = divisor(det);
    if shift < 16 {
        factor <<= 16 - shift;
        shift = 0;
    } else {
        shift -= 16;
    }
    let solve = |v: i64, low: i64, high: i64| {
        let scaled = i128::from(v) * i128::from(factor);
        let half = if shift == 0 { 0 } else { 1i128 << (shift - 1) };
        let magnitude = (scaled.abs() + half) >> shift;
        (if scaled < 0 { -magnitude } else { magnitude }).clamp(i128::from(low), i128::from(high)) as i32
    };
    let off = (1i64 << 13) - 1;
    let diagonal = |v: i64| solve(v, 65536 - off, 65536 + off);
    let other = |v: i64| solve(v, -off, off);
    let mut m = [0i32; 6];
    m[2] = diagonal(a11 * bx0 - a01 * bx1);
    m[3] = other(-a01 * bx0 + a00 * bx1);
    m[4] = other(a11 * by0 - a01 * by1);
    m[5] = diagonal(-a01 * by0 + a00 * by1);
    let limit = 1i64 << 23;
    let vx = i64::from(mv[1]) * (1 << 13)
        - (i64::from(mid_x) * (i64::from(m[2]) - 65536) + i64::from(mid_y) * i64::from(m[3]));
    let vy = i64::from(mv[0]) * (1 << 13)
        - (i64::from(mid_x) * i64::from(m[4]) + i64::from(mid_y) * (i64::from(m[5]) - 65536));
    m[0] = vx.clamp(-limit, limit - 1) as i32;
    m[1] = vy.clamp(-limit, limit - 1) as i32;
    Some(m)
}

/// One warped prediction: the model and its shear parameters, and where the source picture ends.
pub struct Warp<'a> {
    pub source: &'a Plane,
    pub last_x: i64,
    pub last_y: i64,
    pub model: [i32; 6],
    pub shear: [i32; 4],
    pub sx: usize,
    pub sy: usize,
    pub round0: u32,
    pub round1: u32,
}

impl Warp<'_> {
    /// Predicts the `w` by `h` block at (`x`, `y`) of its plane, eight by eight.
    pub fn predict(&self, x: usize, y: usize, w: usize, h: usize, out: &mut [i32]) {
        let [alpha, beta, gamma, delta] = self.shear;
        let m = self.model.map(i64::from);
        let mut temp = [[0i32; 8]; 15];
        for i8 in 0..h.div_ceil(8) {
            for j8 in 0..w.div_ceil(8) {
                let source_x = ((x + j8 * 8 + 4) << self.sx) as i64;
                let source_y = ((y + i8 * 8 + 4) << self.sy) as i64;
                let x4 = (m[2] * source_x + m[3] * source_y + m[0]) >> self.sx;
                let y4 = (m[4] * source_x + m[5] * source_y + m[1]) >> self.sy;
                let (ix, iy) = (x4 >> 16, y4 >> 16);
                let mut fx = (x4 & 0xffff) as i32 - 4 * alpha - 4 * beta;
                let mut fy = (y4 & 0xffff) as i32 - 4 * gamma - 4 * delta;
                fx &= !63;
                fy &= !63;
                for (k, row) in temp.iter_mut().enumerate() {
                    let line = self.source.row((iy + k as i64 - 7).clamp(0, self.last_y) as usize);
                    let mut position = fx + beta * (k as i32 - 3);
                    for (l, out) in row.iter_mut().enumerate() {
                        let taps = &WARPED_FILTERS[(round2(position, 10) + 64).clamp(0, 192) as usize];
                        let first = ix + l as i64 - 7;
                        let sum: i32 = (0..8)
                            .map(|t| {
                                i32::from(taps[t]) * i32::from(line[(first + t as i64).clamp(0, self.last_x) as usize])
                            })
                            .sum();
                        *out = round2(sum, self.round0);
                        position += alpha;
                    }
                }
                for k in 0..8.min(h - i8 * 8) {
                    let mut position = fy + delta * k as i32;
                    for l in 0..8.min(w - j8 * 8) {
                        let taps = &WARPED_FILTERS[(round2(position, 10) + 64).clamp(0, 192) as usize];
                        let sum: i32 = (0..8).map(|t| i32::from(taps[t]) * temp[k + t][l]).sum();
                        out[(i8 * 8 + k) * w + j8 * 8 + l] = round2(sum, self.round1);
                        position += gamma;
                    }
                }
            }
        }
    }
}
