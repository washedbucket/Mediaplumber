//! Intra prediction (RFC 6386 section 12). Edge pixels come from the current picture, whose border row is 127 and border column 129.
//!
//! - `predict_block`: DC, vertical, horizontal and TrueMotion for 16x16 luma and 8x8 chroma. DC averages only edges that exist, or uses 128.
//! - `predict_subblock`: the ten 4x4 modes, using four pixels above, four above-right, four left and the corner.

use super::modes::{DC, HORIZONTAL, TRUE_MOTION, VERTICAL};

pub fn predict_block(
    plane: &mut [u8],
    at: usize,
    stride: usize,
    size: usize,
    mode: u8,
    has_above: bool,
    has_left: bool,
) {
    let mut above = [0u8; 16];
    let mut left = [0u8; 16];
    above[..size].copy_from_slice(&plane[at - stride..][..size]);
    for (row, value) in left[..size].iter_mut().enumerate() {
        *value = plane[at + row * stride - 1];
    }
    let corner = i32::from(plane[at - stride - 1]);
    let (above, left) = (&above[..size], &left[..size]);
    let sum = |edge: &[u8]| edge.iter().map(|&v| u32::from(v)).sum::<u32>();
    let log = size.trailing_zeros();
    let average = match (has_above, has_left) {
        (true, true) => (sum(above) + sum(left) + size as u32) >> (log + 1),
        (true, false) => (sum(above) + size as u32 / 2) >> log,
        (false, true) => (sum(left) + size as u32 / 2) >> log,
        (false, false) => 128,
    } as u8;
    for y in 0..size {
        let line = &mut plane[at + y * stride..][..size];
        match mode {
            DC => line.fill(average),
            VERTICAL => line.copy_from_slice(above),
            HORIZONTAL => line.fill(left[y]),
            TRUE_MOTION => {
                for (pixel, &a) in line.iter_mut().zip(above) {
                    *pixel = (i32::from(left[y]) + i32::from(a) - corner).clamp(0, 255) as u8;
                }
            }
            _ => unreachable!(),
        }
    }
}

fn mix2(a: i32, b: i32) -> u8 {
    ((a + b + 1) >> 1) as u8
}

fn mix3(a: i32, b: i32, c: i32) -> u8 {
    ((a + 2 * b + c + 2) >> 2) as u8
}

pub fn predict_subblock(plane: &mut [u8], at: usize, stride: usize, mode: u8, above_right: [u8; 4]) {
    let mut a = [0i32; 8];
    for i in 0..4 {
        a[i] = i32::from(plane[at - stride + i]);
        a[i + 4] = i32::from(above_right[i]);
    }
    let l: [i32; 4] = std::array::from_fn(|i| i32::from(plane[at + i * stride - 1]));
    let p = i32::from(plane[at - stride - 1]);
    let e = [l[3], l[2], l[1], l[0], p, a[0], a[1], a[2], a[3], a[4]];
    let smooth = |i: usize| mix3(e[i - 1], e[i], e[i + 1]);
    let half = |i: usize| mix2(e[i], e[i + 1]);
    let mut b = [[0u8; 4]; 4];
    match mode {
        0 => {
            let value = ((a[..4].iter().sum::<i32>() + l.iter().sum::<i32>() + 4) >> 3) as u8;
            b = [[value; 4]; 4];
        }
        1 => {
            for (y, row) in b.iter_mut().enumerate() {
                for (x, pixel) in row.iter_mut().enumerate() {
                    *pixel = (l[y] + a[x] - p).clamp(0, 255) as u8;
                }
            }
        }
        2 => b = [std::array::from_fn(|x| smooth(5 + x)); 4],
        3 => {
            b = [
                [mix3(p, l[0], l[1]); 4],
                [mix3(l[0], l[1], l[2]); 4],
                [mix3(l[1], l[2], l[3]); 4],
                [mix3(l[2], l[3], l[3]); 4],
            ]
        }
        4 => {
            for (y, row) in b.iter_mut().enumerate() {
                for (x, pixel) in row.iter_mut().enumerate() {
                    let i = x + y;
                    *pixel = mix3(a[i], a[i + 1], a[(i + 2).min(7)]);
                }
            }
        }
        5 => {
            for (y, row) in b.iter_mut().enumerate() {
                for (x, pixel) in row.iter_mut().enumerate() {
                    *pixel = smooth(4 + x - y);
                }
            }
        }
        6 => {
            b = [
                [half(4), half(5), half(6), half(7)],
                [smooth(4), smooth(5), smooth(6), smooth(7)],
                [smooth(3), half(4), half(5), half(6)],
                [smooth(2), smooth(4), smooth(5), smooth(6)],
            ]
        }
        7 => {
            let two = |i: usize| mix2(a[i], a[i + 1]);
            let three = |i: usize| mix3(a[i], a[i + 1], a[i + 2]);
            b = [
                [two(0), two(1), two(2), two(3)],
                [three(0), three(1), three(2), three(3)],
                [two(1), two(2), two(3), three(4)],
                [three(1), three(2), three(3), three(5)],
            ]
        }
        8 => {
            b = [
                [half(3), smooth(4), smooth(5), smooth(6)],
                [half(2), smooth(3), half(3), smooth(4)],
                [half(1), smooth(2), half(2), smooth(3)],
                [half(0), smooth(1), half(1), smooth(2)],
            ]
        }
        _ => {
            let (i, j, k, m) = (l[0], l[1], l[2], l[3]);
            let last = m as u8;
            b = [
                [mix2(i, j), mix3(i, j, k), mix2(j, k), mix3(j, k, m)],
                [mix2(j, k), mix3(j, k, m), mix2(k, m), mix3(k, m, m)],
                [mix2(k, m), mix3(k, m, m), last, last],
                [last; 4],
            ]
        }
    }
    for (y, row) in b.iter().enumerate() {
        plane[at + y * stride..][..4].copy_from_slice(row);
    }
}
