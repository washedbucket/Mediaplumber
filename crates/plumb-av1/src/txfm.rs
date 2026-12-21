//! The inverse DCT of 4 to 64 points as the specification's butterfly steps, the two-dimensional reconstruction built on
//! it (bit exact with other decoders), and the floating point forward DCT the encoder uses to get coefficients.

use crate::tables::COS128;

fn cos128(angle: i32) -> i64 {
    let a = (angle & 255) as usize;
    i64::from(match a {
        0..=64 => COS128[a],
        65..=128 => -COS128[128 - a],
        129..=192 => -COS128[a - 128],
        _ => COS128[256 - a],
    })
}

fn round2(x: i64, n: u32) -> i32 {
    ((x + ((1i64 << n) >> 1)) >> n) as i32
}

fn brev(bits: u32, x: usize) -> usize {
    if bits == 0 { 0 } else { x.reverse_bits() >> (usize::BITS - bits) }
}

struct Stage<'a> {
    t: &'a mut [i32],
    lo: i32,
    hi: i32,
}

impl Stage<'_> {
    fn b(&mut self, a: usize, b: usize, angle: usize) {
        let angle = angle as i32;
        let (ta, tb) = (i64::from(self.t[a]), i64::from(self.t[b]));
        let (c, s) = (cos128(angle), cos128(angle - 64));
        self.t[a] = round2(ta * c - tb * s, 12);
        self.t[b] = round2(ta * s + tb * c, 12);
    }

    fn bf(&mut self, a: usize, b: usize, angle: usize) {
        self.b(a, b, angle);
        self.t.swap(a, b);
    }

    fn h(&mut self, a: usize, b: usize, flip: usize) {
        let (a, b) = if flip & 1 == 1 { (b, a) } else { (a, b) };
        let (x, y) = (self.t[a], self.t[b]);
        self.t[a] = x.saturating_add(y).clamp(self.lo, self.hi);
        self.t[b] = x.saturating_sub(y).clamp(self.lo, self.hi);
    }
}

pub fn inverse_dct(t: &mut [i32], range: u32) {
    let len = t.len();
    let n = len.trailing_zeros();
    let mut copy = [0i32; 64];
    copy[..len].copy_from_slice(t);
    for (i, v) in t.iter_mut().enumerate() {
        *v = copy[brev(n, i)];
    }
    let s = &mut Stage { t, lo: -(1 << (range - 1)), hi: (1 << (range - 1)) - 1 };
    if n == 6 {
        (0..16).for_each(|i| s.b(32 + i, 63 - i, 63 - 4 * brev(4, i)));
    }
    if n >= 5 {
        (0..8).for_each(|i| s.b(16 + i, 31 - i, 6 + (brev(3, 7 - i) << 3)));
    }
    if n == 6 {
        (0..16).for_each(|i| s.h(32 + i * 2, 33 + i * 2, i));
    }
    if n >= 4 {
        (0..4).for_each(|i| s.b(8 + i, 15 - i, 12 + (brev(2, 3 - i) << 4)));
    }
    if n >= 5 {
        (0..8).for_each(|i| s.h(16 + 2 * i, 17 + 2 * i, i));
    }
    if n == 6 {
        for i in 0..4 {
            for j in 0..2 {
                s.bf(62 - i * 4 - j, 33 + i * 4 + j, 60 - 16 * brev(2, i) + 64 * j);
            }
        }
    }
    if n >= 3 {
        (0..2).for_each(|i| s.b(4 + i, 7 - i, 56 - 32 * i));
    }
    if n >= 4 {
        (0..4).for_each(|i| s.h(8 + 2 * i, 9 + 2 * i, i));
    }
    if n >= 5 {
        for i in 0..2 {
            for j in 0..2 {
                s.bf(30 - 4 * i - j, 17 + 4 * i + j, 24 + (j << 6) + ((1 - i) << 5));
            }
        }
    }
    if n == 6 {
        for i in 0..8 {
            for j in 0..2 {
                s.h(32 + i * 4 + j, 35 + i * 4 - j, i);
            }
        }
    }
    for i in 0..2 {
        if i == 0 {
            s.bf(0, 1, 32);
        } else {
            s.b(2, 3, 48);
        }
    }
    if n >= 3 {
        (0..2).for_each(|i| s.h(4 + 2 * i, 5 + 2 * i, i));
    }
    if n >= 4 {
        (0..2).for_each(|i| s.bf(14 - i, 9 + i, 48 + 64 * i));
    }
    if n >= 5 {
        for i in 0..4 {
            for j in 0..2 {
                s.h(16 + 4 * i + j, 19 + 4 * i - j, i);
            }
        }
    }
    if n == 6 {
        for i in 0..2 {
            for j in 0..4 {
                s.bf(61 - i * 8 - j, 34 + i * 8 + j, 56 - i * 32 + (j >> 1) * 64);
            }
        }
    }
    (0..2).for_each(|i| s.h(i, 3 - i, 0));
    if n >= 3 {
        s.bf(6, 5, 32);
    }
    if n >= 4 {
        for i in 0..2 {
            for j in 0..2 {
                s.h(8 + 4 * i + j, 11 + 4 * i - j, i);
            }
        }
    }
    if n >= 5 {
        (0..4).for_each(|i| s.bf(29 - i, 18 + i, 48 + (i >> 1) * 64));
    }
    if n == 6 {
        for i in 0..4 {
            for j in 0..4 {
                s.h(32 + 8 * i + j, 39 + 8 * i - j, i);
            }
        }
    }
    if n >= 3 {
        (0..4).for_each(|i| s.h(i, 7 - i, 0));
    }
    if n >= 4 {
        (0..2).for_each(|i| s.bf(13 - i, 10 + i, 32));
    }
    if n >= 5 {
        for i in 0..2 {
            for j in 0..4 {
                s.h(16 + 8 * i + j, 23 + 8 * i - j, i);
            }
        }
    }
    if n == 6 {
        (0..8).for_each(|i| s.bf(59 - i, 36 + i, if i < 4 { 48 } else { 112 }));
    }
    if n >= 4 {
        (0..8).for_each(|i| s.h(i, 15 - i, 0));
    }
    if n >= 5 {
        (0..4).for_each(|i| s.bf(27 - i, 20 + i, 32));
    }
    if n == 6 {
        for i in 0..8 {
            s.h(32 + i, 47 - i, 0);
            s.h(48 + i, 63 - i, 1);
        }
    }
    if n >= 5 {
        (0..16).for_each(|i| s.h(i, 31 - i, 0));
    }
    if n == 6 {
        (0..8).for_each(|i| s.bf(55 - i, 40 + i, 32));
        (0..32).for_each(|i| s.h(i, 63 - i, 0));
    }
}

pub fn row_shift(width: usize, height: usize) -> u32 {
    match (width, height) {
        (4, 4) | (4, 8) | (8, 4) => 0,
        (8, 8) | (8, 16) | (16, 8) | (16, 32) | (32, 16) | (32, 64) | (64, 32) | (4, 16) | (16, 4) => 1,
        _ => 2,
    }
}

pub fn reconstruct_dct(coeffs: &[i32], width: usize, height: usize, pixels: &mut [u8], stride: usize) {
    let mut block = vec![0i32; width * height];
    let rect = width == 2 * height || height == 2 * width;
    for i in 0..height {
        let mut t = [0i32; 64];
        if i < 32 {
            for j in 0..width.min(32) {
                t[j] = coeffs[i * width + j];
            }
        }
        let row = &mut t[..width];
        if rect {
            row.iter_mut().for_each(|v| *v = round2(i64::from(*v) * 2896, 12));
        }
        row.iter_mut().for_each(|v| *v = (*v).clamp(-(1 << 15), (1 << 15) - 1));
        inverse_dct(row, 16);
        let shift = row_shift(width, height);
        for j in 0..width {
            block[i * width + j] = round2(i64::from(row[j]), shift).clamp(-(1 << 15), (1 << 15) - 1);
        }
    }
    for j in 0..width {
        let mut t = [0i32; 64];
        for i in 0..height {
            t[i] = block[i * width + j];
        }
        inverse_dct(&mut t[..height], 16);
        for i in 0..height {
            let p = &mut pixels[i * stride + j];
            *p = (i32::from(*p) + round2(i64::from(t[i]), 4)).clamp(0, 255) as u8;
        }
    }
}

pub struct ForwardDct {
    basis: [Vec<f32>; 5],
}

impl ForwardDct {
    pub fn new() -> Self {
        let basis = std::array::from_fn(|log| {
            let n = 4usize << log;
            let mut m = Vec::with_capacity(n * n);
            for k in 0..n {
                let scale = if k == 0 { (1.0 / n as f64).sqrt() } else { (2.0 / n as f64).sqrt() };
                for x in 0..n {
                    m.push(
                        (scale * (std::f64::consts::PI * (2 * x + 1) as f64 * k as f64 / (2 * n) as f64).cos()) as f32,
                    );
                }
            }
            m
        });
        Self { basis }
    }

    pub fn run(&self, residual: &[i16], width: usize, height: usize, out: &mut [f32]) {
        let row = &self.basis[width.trailing_zeros() as usize - 2];
        let col = &self.basis[height.trailing_zeros() as usize - 2];
        let mut mid = vec![0f32; width * height];
        for i in 0..height {
            for k in 0..width {
                mid[i * width + k] = (0..width).map(|x| row[k * width + x] * f32::from(residual[i * width + x])).sum();
            }
        }
        let scale = if width.min(height) >= 32 { 4.0 } else { 8.0 };
        for k in 0..height {
            for j in 0..width {
                out[k * width + j] = scale * (0..height).map(|i| col[k * height + i] * mid[i * width + j]).sum::<f32>();
            }
        }
    }
}
