//! Dequantisation and the two dimensional inverse transforms (specification 7.12.3 and 7.13).

use super::consts::*;
use super::spec_tables::{QM_32X16, QM_32X32_TRIANGLE};
use crate::txfm::inverse_dct;

#[derive(Clone, Copy, PartialEq)]
enum Kind {
    Dct,
    Adst,
    Identity,
}

/// The vertical and horizontal kind of each transform type, and whether the result is flipped that way.
fn kinds(tx_type: u8) -> (Kind, Kind, bool, bool) {
    use Kind::{Adst as A, Dct as D, Identity as I};
    const VERTICAL: [Kind; 16] = [D, A, D, A, A, D, A, A, A, I, D, I, A, I, A, I];
    const HORIZONTAL: [Kind; 16] = [D, D, A, A, D, A, A, A, A, I, I, D, I, A, I, A];
    let t = tx_type as usize;
    let flip_up_down = matches!(t, 4 | 6 | 8 | 14);
    let flip_left_right = matches!(t, 5 | 6 | 7 | 15);
    (VERTICAL[t], HORIZONTAL[t], flip_up_down, flip_left_right)
}

/// Which quantisation matrix entry applies at (`x`, `y`) of a `w` by `h` transform.
pub fn quant_matrix(level: usize, chroma: usize, w: usize, h: usize, x: usize, y: usize) -> i32 {
    let (w, h) = (w.min(32), h.min(32));
    // The tables are laid out with the block's height across.
    let (a, b, row, col) = if h >= w { (h, w, x, y) } else { (w, h, y, x) };
    let value = if a == b {
        let step = 32 / a;
        let (r, c) = (row * step + (step - 1) / 2, col * step + (step - 1) / 2);
        let (r, c) = (r.max(c), r.min(c));
        QM_32X32_TRIANGLE[level][chroma][r * (r + 1) / 2 + c]
    } else {
        let (hs, vs) = (32 / a, 16 / b);
        let (r, c) = (row * vs + (vs - 1) / 2, col * hs + (hs - 1) / 2);
        QM_32X16[level][chroma][r * 32 + c]
    };
    i32::from(value)
}

const SINPI: [i64; 5] = [0, 1321, 2482, 3344, 3803];

fn adst4(t: &mut [i32]) {
    let [x0, x1, x2, x3] = [i64::from(t[0]), i64::from(t[1]), i64::from(t[2]), i64::from(t[3])];
    let mut s0 = SINPI[1] * x0;
    let mut s1 = SINPI[2] * x0;
    let mut s2 = SINPI[3] * x1;
    let mut s3 = SINPI[4] * x2;
    let s4 = SINPI[1] * x2;
    let s5 = SINPI[2] * x3;
    let s6 = SINPI[4] * x3;
    let s7 = x0 - x2 + x3;
    s0 += s3 + s5;
    s1 -= s4 + s6;
    s3 = s2;
    s2 = SINPI[3] * s7;
    let out = [s0 + s3, s1 + s3, s2, s0 + s1 - s3];
    for (v, o) in t.iter_mut().zip(out) {
        *v = round2_i64(o, 12) as i32;
    }
}

struct Butterfly<const N: usize> {
    x: [i32; N],
    lo: i32,
    hi: i32,
}

impl<const N: usize> Butterfly<N> {
    fn cos(k: usize) -> i64 {
        i64::from(crate::tables::COS128[k])
    }

    /// Rotates the pair at `i`: the first gets `cos(a)*u + cos(b)*v`, the second `cos(b)*u - cos(a)*v`.
    fn rotate(&mut self, i: usize, a: usize, b: usize) {
        let (u, v) = (i64::from(self.x[i]), i64::from(self.x[i + 1]));
        self.x[i] = round2_i64(Self::cos(a) * u + Self::cos(b) * v, 12) as i32;
        self.x[i + 1] = round2_i64(Self::cos(b) * u - Self::cos(a) * v, 12) as i32;
    }

    /// The rotation with its first coefficient negated.
    fn rotate_back(&mut self, i: usize, a: usize, b: usize) {
        let (u, v) = (i64::from(self.x[i]), i64::from(self.x[i + 1]));
        self.x[i] = round2_i64(-Self::cos(a) * u + Self::cos(b) * v, 12) as i32;
        self.x[i + 1] = round2_i64(Self::cos(b) * u + Self::cos(a) * v, 12) as i32;
    }

    /// Sums and differences of elements `distance` apart, within groups of twice that.
    fn combine(&mut self, distance: usize) {
        for start in (0..N).step_by(2 * distance) {
            for i in start..start + distance {
                let (a, b) = (self.x[i], self.x[i + distance]);
                self.x[i] = a.saturating_add(b).clamp(self.lo, self.hi);
                self.x[i + distance] = a.saturating_sub(b).clamp(self.lo, self.hi);
            }
        }
    }

    fn half(&mut self, i: usize) {
        let (u, v) = (i64::from(self.x[i]), i64::from(self.x[i + 1]));
        self.x[i] = round2_i64(Self::cos(32) * (u + v), 12) as i32;
        self.x[i + 1] = round2_i64(Self::cos(32) * (u - v), 12) as i32;
    }
}

fn adst8(t: &mut [i32], range: u32) {
    let order = [7, 0, 5, 2, 3, 4, 1, 6];
    let mut s: Butterfly<8> =
        Butterfly { x: std::array::from_fn(|i| t[order[i]]), lo: -(1 << (range - 1)), hi: (1 << (range - 1)) - 1 };
    for i in 0..4 {
        s.rotate(2 * i, 4 + 16 * i, 60 - 16 * i);
    }
    s.combine(4);
    s.rotate(4, 16, 48);
    s.rotate_back(6, 48, 16);
    s.combine(2);
    s.half(2);
    s.half(6);
    let out = [0, 4, 6, 2, 3, 7, 5, 1];
    for i in 0..8 {
        t[i] = if i & 1 == 1 { -s.x[out[i]] } else { s.x[out[i]] };
    }
}

fn adst16(t: &mut [i32], range: u32) {
    let order = [15, 0, 13, 2, 11, 4, 9, 6, 7, 8, 5, 10, 3, 12, 1, 14];
    let mut s: Butterfly<16> =
        Butterfly { x: std::array::from_fn(|i| t[order[i]]), lo: -(1 << (range - 1)), hi: (1 << (range - 1)) - 1 };
    for i in 0..8 {
        s.rotate(2 * i, 2 + 8 * i, 62 - 8 * i);
    }
    s.combine(8);
    s.rotate(8, 8, 56);
    s.rotate(10, 40, 24);
    s.rotate_back(12, 56, 8);
    s.rotate_back(14, 24, 40);
    s.combine(4);
    for base in [4, 12] {
        s.rotate(base, 16, 48);
        s.rotate_back(base + 2, 48, 16);
    }
    s.combine(2);
    for base in [2, 6, 10, 14] {
        s.half(base);
    }
    let out = [0, 8, 12, 4, 6, 14, 10, 2, 3, 11, 15, 7, 5, 13, 9, 1];
    for i in 0..16 {
        t[i] = if i & 1 == 1 { -s.x[out[i]] } else { s.x[out[i]] };
    }
}

fn identity(t: &mut [i32]) {
    let n = t.len();
    for v in t {
        let x = i64::from(*v);
        *v = match n {
            4 => round2_i64(x * 5793, 12),
            8 => x * 2,
            16 => round2_i64(x * 11586, 12),
            _ => x * 4,
        } as i32;
    }
}

fn transform(kind: Kind, t: &mut [i32], range: u32) {
    match kind {
        Kind::Dct => inverse_dct(t, range),
        Kind::Identity => identity(t),
        Kind::Adst => match t.len() {
            4 => adst4(t),
            8 => adst8(t, range),
            _ => adst16(t, range),
        },
    }
}

fn walsh_hadamard(t: &mut [i32], shift: u32) {
    let mut a = t[0] >> shift;
    let mut c = t[1] >> shift;
    let mut d = t[2] >> shift;
    let mut b = t[3] >> shift;
    a += c;
    d -= b;
    let e = (a - d) >> 1;
    b = e - b;
    c = e - c;
    a -= b;
    d += c;
    t[..4].copy_from_slice(&[a, b, c, d]);
}

/// Turns the dequantised coefficients of a transform, rows of `min(width, 32)`, into the residual of the whole
/// block in `out`, rows of `width`.
pub fn inverse(coeffs: &[i32], out: &mut [i32], tx: usize, tx_type: u8, lossless: bool, bit_depth: u32) {
    let (w, h) = (TX_W[tx], TX_H[tx]);
    let (cw, ch) = (w.min(32), h.min(32));
    let row_shift = if lossless { 0 } else { ROW_SHIFT[tx] };
    let column_shift = if lossless { 0 } else { 4 };
    let row_range = bit_depth + 8;
    let column_range = (bit_depth + 6).max(16);
    let rectangular = w == 2 * h || h == 2 * w;
    let (vertical, horizontal, flip_ud, flip_lr) = kinds(tx_type);
    let mut line = [0i32; 64];
    for i in 0..h {
        line[..w].fill(0);
        if i < ch {
            line[..cw].copy_from_slice(&coeffs[i * cw..(i + 1) * cw]);
        }
        let row = &mut line[..w];
        if rectangular {
            row.iter_mut().for_each(|v| *v = round2_i64(i64::from(*v) * 2896, 12) as i32);
        }
        if lossless {
            walsh_hadamard(row, 2);
        } else {
            let limit = 1i32 << (row_range - 1);
            row.iter_mut().for_each(|v| *v = (*v).clamp(-limit, limit - 1));
            transform(horizontal, row, row_range);
        }
        for j in 0..w {
            out[i * w + if flip_lr { w - 1 - j } else { j }] = round2(row[j], row_shift);
        }
    }
    let limit = 1i32 << (column_range - 1);
    for j in 0..w {
        for i in 0..h {
            line[i] = out[i * w + j];
            if !lossless {
                line[i] = line[i].clamp(-limit, limit - 1);
            }
        }
        if lossless {
            walsh_hadamard(&mut line[..h], 0);
        } else {
            transform(vertical, &mut line[..h], column_range);
        }
        for i in 0..h {
            out[if flip_ud { h - 1 - i } else { i } * w + j] = round2(line[i], column_shift);
        }
    }
}
