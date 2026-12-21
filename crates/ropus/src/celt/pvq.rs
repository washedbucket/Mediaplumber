//! Pyramid vector quantizer: codeword count, ranking and unranking of pulse vectors, spreading rotation, collapse masks, search and quantization.

use crate::rc::{RangeDecoder, RangeEncoder};
use std::sync::OnceLock;

const SIZE: usize = 280;

fn table() -> &'static Vec<Vec<u32>> {
    static TABLE: OnceLock<Vec<Vec<u32>>> = OnceLock::new();
    TABLE.get_or_init(|| {
        let mut u = vec![vec![0u32; SIZE]; SIZE];
        #[allow(clippy::needless_range_loop)]
        for k in 1..SIZE {
            u[1][k] = 1;
        }
        for n in 2..SIZE {
            for k in 1..SIZE {
                u[n][k] = u[n - 1][k].wrapping_add(u[n][k - 1]).wrapping_add(u[n - 1][k - 1]);
            }
        }
        u
    })
}

fn u(n: usize, k: usize) -> u32 {
    table()[n][k]
}

pub(crate) fn pvq_count(n: usize, k: usize) -> u32 {
    u(n, k).wrapping_add(u(n, k + 1))
}

pub(crate) fn unrank(n: usize, k: usize, mut i: u32, y: &mut [i32]) {
    let (mut n, mut k) = (n, k);
    let mut at = 0;
    while n > 2 {
        if k >= n {
            let p = u(n, k + 1);
            let s = if i >= p { -1i32 } else { 0 };
            if i >= p {
                i -= p;
            }
            let k0 = k;
            let q = u(n, n);
            let mut p;
            if q > i {
                k = n;
                loop {
                    k -= 1;
                    p = u(k, n);
                    if p <= i {
                        break;
                    }
                }
            } else {
                p = u(n, k);
                while p > i {
                    k -= 1;
                    p = u(n, k);
                }
            }
            i -= p;
            y[at] = ((k0 - k) as i32 + s) ^ s;
        } else {
            let p = u(k, n);
            let q = u(k + 1, n);
            if p <= i && i < q {
                i -= p;
                y[at] = 0;
            } else {
                let s = if i >= q { -1i32 } else { 0 };
                if i >= q {
                    i -= q;
                }
                let k0 = k;
                let mut p;
                loop {
                    k -= 1;
                    p = u(k, n);
                    if p <= i {
                        break;
                    }
                }
                i -= p;
                y[at] = ((k0 - k) as i32 + s) ^ s;
            }
        }
        at += 1;
        n -= 1;
    }
    let p = (2 * k + 1) as u32;
    let s = if i >= p { -1i32 } else { 0 };
    if i >= p {
        i -= p;
    }
    let k0 = k;
    k = ((i + 1) >> 1) as usize;
    if k > 0 {
        i -= (2 * k - 1) as u32;
    }
    y[at] = ((k0 - k) as i32 + s) ^ s;
    let s = -(i as i32);
    y[at + 1] = (k as i32 + s) ^ s;
}

pub(crate) fn rank(n: usize, y: &[i32]) -> u32 {
    let mut j = n - 1;
    let mut i = u32::from(y[j] < 0);
    let mut k = y[j].unsigned_abs() as usize;
    while j > 0 {
        j -= 1;
        i = i.wrapping_add(u(n - j, k));
        k += y[j].unsigned_abs() as usize;
        if y[j] < 0 {
            i = i.wrapping_add(u(n - j, k + 1));
        }
    }
    i
}

pub(crate) fn unquant(
    x: &mut [f32],
    n: usize,
    k: usize,
    spread: u32,
    b: usize,
    dec: &mut RangeDecoder,
    gain: f32,
) -> u32 {
    let mut iy = vec![0i32; n];
    let idx = dec.uint(pvq_count(n, k));
    unrank(n, k, idx, &mut iy);
    let energy: f32 = iy.iter().map(|&v| (v * v) as f32).sum();
    let g = gain / energy.sqrt();
    for (xi, &yi) in x.iter_mut().zip(&iy) {
        *xi = g * yi as f32;
    }
    exp_rotation(x, n, -1, b, k, spread);
    collapse_mask(&iy, n, b)
}

pub(crate) fn collapse_mask(iy: &[i32], n: usize, b: usize) -> u32 {
    if b <= 1 {
        return 1;
    }
    let n0 = n / b;
    let mut mask = 0;
    for i in 0..b {
        let mut tmp = 0;
        for j in 0..n0 {
            tmp |= iy[i * n0 + j];
        }
        mask |= u32::from(tmp != 0) << i;
    }
    mask
}

fn rotate(x: &mut [f32], len: usize, stride: usize, c: f32, s: f32) {
    let ms = -s;
    if len > stride {
        for i in 0..len - stride {
            let x1 = x[i];
            let x2 = x[i + stride];
            x[i + stride] = c * x2 + s * x1;
            x[i] = c * x1 + ms * x2;
        }
    }
    if len > 2 * stride {
        for i in (0..len - 2 * stride).rev() {
            let x1 = x[i];
            let x2 = x[i + stride];
            x[i + stride] = c * x2 + s * x1;
            x[i] = c * x1 + ms * x2;
        }
    }
}

pub(crate) fn exp_rotation(x: &mut [f32], len: usize, dir: i32, stride: usize, k: usize, spread: u32) {
    const SPREAD_FACTOR: [usize; 3] = [15, 10, 5];
    if 2 * k >= len || spread == 0 {
        return;
    }
    let factor = SPREAD_FACTOR[spread as usize - 1];
    let gain = len as f32 / (len + factor * k) as f32;
    let theta = 0.5 * gain * gain;
    let angle = std::f32::consts::FRAC_PI_2 * theta;
    let (s, c) = angle.sin_cos();
    let mut stride2 = 0;
    if len >= 8 * stride {
        stride2 = 1;
        while (stride2 * stride2 + stride2) * stride + (stride >> 2) < len {
            stride2 += 1;
        }
    }
    let len = len / stride;
    for i in 0..stride {
        let part = &mut x[i * len..(i + 1) * len];
        if dir < 0 {
            if stride2 > 0 {
                rotate(part, len, stride2, s, c);
            }
            rotate(part, len, 1, c, s);
        } else {
            rotate(part, len, 1, c, -s);
            if stride2 > 0 {
                rotate(part, len, stride2, s, -c);
            }
        }
    }
}

pub(crate) fn renormalise(x: &mut [f32], gain: f32) {
    let e: f32 = 1e-27 + x.iter().map(|v| v * v).sum::<f32>();
    let g = gain / e.sqrt();
    for v in x.iter_mut() {
        *v *= g;
    }
}

pub(crate) fn quant(
    x: &mut [f32],
    n: usize,
    k: usize,
    spread: u32,
    b: usize,
    enc: &mut RangeEncoder,
    gain: f32,
) -> u32 {
    exp_rotation(x, n, 1, b, k, spread);
    let mut y = vec![0.0f32; n];
    let mut iy = vec![0i32; n];
    let sign: Vec<bool> = x[..n].iter().map(|v| *v < 0.0).collect();
    let ax: Vec<f32> = x[..n].iter().map(|v| v.abs()).collect();
    let mut left = k as i32;
    let mut xy = 0.0f32;
    let mut yy = 0.0f32;
    if k > n >> 1 {
        let mut sum: f32 = ax.iter().sum();
        let mut ax2 = ax.clone();
        if !(sum > 1e-15 && sum < 64.0) {
            ax2.iter_mut().for_each(|v| *v = 0.0);
            ax2[0] = 1.0;
            sum = 1.0;
        }
        let rcp = (k as f32 - 1.0 + 1e-15) / sum;
        for j in 0..n {
            iy[j] = (rcp * ax2[j]).floor() as i32;
            y[j] = iy[j] as f32;
            yy += y[j] * y[j];
            xy += ax2[j] * y[j];
            y[j] *= 2.0;
            left -= iy[j];
        }
    }
    if left > n as i32 + 3 {
        let tmp = left as f32;
        yy += tmp * tmp + tmp * y[0];
        iy[0] += left;
        left = 0;
    }
    for _ in 0..left {
        yy += 1.0;
        let mut best = 0;
        let mut rxy = xy + ax[0];
        let ryy = yy + y[0];
        rxy *= rxy;
        let (mut best_den, mut best_num) = (ryy, rxy);
        for j in 1..n {
            let mut rxy = xy + ax[j];
            let ryy = yy + y[j];
            rxy *= rxy;
            if best_den * rxy > ryy * best_num {
                best_den = ryy;
                best_num = rxy;
                best = j;
            }
        }
        xy += ax[best];
        yy += y[best];
        y[best] += 2.0;
        iy[best] += 1;
    }
    for j in 0..n {
        if sign[j] {
            iy[j] = -iy[j];
        }
    }
    enc.uint(rank(n, &iy), pvq_count(n, k));
    let energy: f32 = iy.iter().map(|&v| (v * v) as f32).sum();
    let g = gain / energy.sqrt();
    for (xi, &yi) in x.iter_mut().zip(&iy) {
        *xi = g * yi as f32;
    }
    exp_rotation(x, n, -1, b, k, spread);
    collapse_mask(&iy, n, b)
}
