//! Motion compensation (RFC 6386 section 18).
//!
//! `predict` builds one block of width 4, 8 or 16. Vector bits 0..2 select the filter phase and the rest the whole-pixel offset. When the source area leaves the reference plane it is first copied into a patch with coordinates clamped to the plane, which equals an unbounded edge extension.
//!
//! The six-tap filter runs horizontally over `height + 5` rows and then vertically; a zero phase skips its pass. Bilinear filtering uses the same code with two-tap tables.

use super::modes::MotionVector;
use super::picture::Plane;
use super::tables::{BILINEAR_TAPS, SIXTAP_TAPS};

const EDGE: usize = 16 + 5;

#[inline(always)]
fn filter<const W: usize>(
    source: &[u8],
    source_stride: usize,
    step: usize,
    taps: &[i32; 6],
    out: &mut [u8],
    out_stride: usize,
    rows: usize,
) {
    for row in 0..rows {
        let base = row * source_stride;
        let columns: [&[u8]; 6] = std::array::from_fn(|k| &source[base + k * step..][..W]);
        let line = &mut out[row * out_stride..][..W];
        // Every sum plus 64 * 128 lies in 0..65536 for these taps, so 16-bit lanes are exact.
        for x in 0..W {
            let mut sum: u16 = 64 + (64 << 7);
            for k in 0..6 {
                sum = sum.wrapping_add(u16::from(columns[k][x]).wrapping_mul(taps[k] as u16));
            }
            line[x] = (sum >> 7).saturating_sub(64).min(255) as u8;
        }
    }
}

#[inline(always)]
fn interpolate<const W: usize>(
    source: &[u8],
    source_stride: usize,
    height: usize,
    fraction: [usize; 2],
    bilinear: bool,
    out: &mut [u8],
    out_stride: usize,
) {
    let table = if bilinear { &BILINEAR_TAPS } else { &SIXTAP_TAPS };
    let [fy, fx] = fraction;
    let origin = 2 * source_stride + 2;
    match (fx, fy) {
        (0, 0) => {
            for row in 0..height {
                out[row * out_stride..][..W].copy_from_slice(&source[origin + row * source_stride..][..W]);
            }
        }
        (_, 0) => filter::<W>(&source[origin - 2..], source_stride, 1, &table[fx], out, out_stride, height),
        (0, _) => filter::<W>(&source[2..], source_stride, source_stride, &table[fy], out, out_stride, height),
        _ => {
            let mut middle = [0u8; 16 * EDGE];
            filter::<W>(source, source_stride, 1, &table[fx], &mut middle, W, height + 5);
            filter::<W>(&middle, W, W, &table[fy], out, out_stride, height);
        }
    }
}

pub struct Block {
    pub x: usize,
    pub y: usize,
    pub width: usize,
    pub height: usize,
}

pub fn predict(reference: &Plane, target: &mut Plane, block: Block, vector: MotionVector, bilinear: bool) {
    plumb_simd::run(|| predict_any(reference, target, block, vector, bilinear));
}

#[inline(always)]
fn predict_any(reference: &Plane, target: &mut Plane, block: Block, vector: MotionVector, bilinear: bool) {
    let Block { x, y, width, height } = block;
    let fraction = [(vector[0] & 7) as usize, (vector[1] & 7) as usize];
    let left = x as isize + isize::from(vector[1] >> 3) - 2;
    let top = y as isize + isize::from(vector[0] >> 3) - 2;
    let (span_x, span_y) = (width + 5, height + 5);
    let mut patch = [0u8; EDGE * EDGE];
    let inside =
        left >= 0 && top >= 0 && left as usize + span_x <= reference.width && top as usize + span_y <= reference.height;
    let (source, stride) = if inside {
        (&reference.data[reference.at(left as usize, top as usize)..], reference.stride)
    } else {
        for row in 0..span_y {
            let sy = (top + row as isize).clamp(0, reference.height as isize - 1) as usize;
            let line = &reference.data[reference.at(0, sy)..][..reference.width];
            for (column, pixel) in patch[row * EDGE..][..span_x].iter_mut().enumerate() {
                *pixel = line[(left + column as isize).clamp(0, reference.width as isize - 1) as usize];
            }
        }
        (&patch[..], EDGE)
    };
    let at = target.at(x, y);
    let out_stride = target.stride;
    let out = &mut target.data[at..];
    match width {
        16 => interpolate::<16>(source, stride, height, fraction, bilinear, out, out_stride),
        8 => interpolate::<8>(source, stride, height, fraction, bilinear, out, out_stride),
        _ => interpolate::<4>(source, stride, height, fraction, bilinear, out, out_stride),
    }
}
