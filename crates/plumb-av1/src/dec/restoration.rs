//! Superresolution upscaling (specification 7.16) and loop restoration with the Wiener and self-guided filters
//! (7.17).

use super::consts::round2;
use super::frame::{FrameData, LrUnit, Plane};
use super::headers::Frame;
use super::spec_tables::UPSCALE_FILTERS;

/// Widens every row of a plane from the coded width to the output width.
pub fn upscale(p: &mut Plane, from: usize, coded: usize, to: usize, rows: usize, depth: u32) {
    let step = (((from as i64) << 14) + (to as i64 / 2)) / to as i64;
    let error = to as i64 * step - ((from as i64) << 14);
    let start = ((-(((to - from) as i64) << 13) + to as i64 / 2) / to as i64 + (1 << 7) - error / 2) & 0x3fff;
    let max = (1i32 << depth) - 1;
    let mut line = vec![0u16; coded];
    for y in 0..rows.min(p.rows) {
        let row = p.row_mut(y);
        line.copy_from_slice(&row[..coded]);
        for (x, out) in row.iter_mut().enumerate().take(to) {
            let position = start + x as i64 * step;
            let base = position >> 14;
            let taps = &UPSCALE_FILTERS[((position & 0x3fff) >> 8) as usize];
            let sum: i32 = (0..8)
                .map(|k| {
                    i32::from(taps[k]) * i32::from(line[(base + k as i64 - 4).clamp(0, coded as i64 - 1) as usize])
                })
                .sum();
            *out = round2(sum, 7).clamp(0, max) as u16;
        }
    }
}

/// The samples one stripe of a unit filters: inside the stripe the CDEF output, outside it the deblocked frame.
struct Source<'a> {
    cdef: &'a Plane,
    deblocked: &'a Plane,
    end_x: isize,
    end_y: isize,
    stripe_start: isize,
    stripe_end: isize,
}

impl Source<'_> {
    #[inline]
    fn at(&self, x: isize, y: isize) -> i32 {
        let x = x.clamp(0, self.end_x) as usize;
        let y = y.clamp(0, self.end_y);
        let value = if y < self.stripe_start {
            self.deblocked.at(x, y.max(self.stripe_start - 2) as usize)
        } else if y > self.stripe_end {
            self.deblocked.at(x, y.min(self.stripe_end + 2) as usize)
        } else {
            self.cdef.at(x, y as usize)
        };
        i32::from(value)
    }
}

struct Area {
    x: usize,
    y: usize,
    w: usize,
    h: usize,
}

fn wiener(source: &Source, out: &mut Plane, area: &Area, unit: &LrUnit, depth: u32) {
    let taps = |c: [i32; 3]| [c[0], c[1], c[2], 128 - 2 * (c[0] + c[1] + c[2]), c[2], c[1], c[0]];
    let vertical = taps(unit.wiener[0]);
    let horizontal = taps(unit.wiener[1]);
    let round0 = if depth == 12 { 5 } else { 3 };
    let round1 = 14 - round0;
    let offset = 1i32 << (depth + 7 - round0 - 1);
    let limit = (1i32 << (depth + 1 + 7 - round0)) - 1;
    let max = (1i32 << depth) - 1;
    let w = area.w;
    let mut temp = vec![0i32; (area.h + 6) * w];
    for r in 0..area.h + 6 {
        let y = (area.y + r) as isize - 3;
        for c in 0..w {
            let sum: i32 = (0..7).map(|t| horizontal[t] * source.at((area.x + c + t) as isize - 3, y)).sum();
            temp[r * w + c] = round2(sum, round0).clamp(-offset, limit - offset);
        }
    }
    for r in 0..area.h {
        for c in 0..w {
            let sum: i32 = (0..7).map(|t| vertical[t] * temp[(r + t) * w + c]).sum();
            let at = (area.y + r) * out.stride + area.x + c;
            out.data[at] = round2(sum, round1).clamp(0, max) as u16;
        }
    }
}

/// Radius and strength of the two self-guided passes of each parameter set.
const SGR: [[i32; 4]; 16] = [
    [2, 140, 1, 3236],
    [2, 112, 1, 2158],
    [2, 93, 1, 1618],
    [2, 80, 1, 1438],
    [2, 70, 1, 1295],
    [2, 58, 1, 1177],
    [2, 47, 1, 1079],
    [2, 37, 1, 996],
    [2, 30, 1, 925],
    [2, 25, 1, 863],
    [0, -1, 1, 2589],
    [0, -1, 1, 1618],
    [0, -1, 1, 1177],
    [0, -1, 1, 925],
    [2, 56, 0, -1],
    [2, 22, 0, -1],
];

/// One guided filter pass, in 1/16 of a sample. The first pass only measures every other row.
fn box_filter(source: &Source, area: &Area, radius: i32, strength: i32, pass: usize, depth: u32) -> Vec<i32> {
    let (w, h) = (area.w as isize, area.h as isize);
    let r = radius as isize;
    let count = (2 * radius + 1) * (2 * radius + 1);
    let s = i64::from(strength);
    let one_over = ((1i64 << 12) + i64::from(count) / 2) / i64::from(count);
    let stride = area.w + 2;
    let mut a = vec![0i64; stride * (area.h + 2)];
    let mut b = vec![0i64; stride * (area.h + 2)];
    let step = if pass == 0 { 2 } else { 1 };
    let mut i = -1isize;
    while i <= h {
        for j in -1..=w {
            let (mut squares, mut sum) = (0i64, 0i64);
            for dy in -r..=r {
                for dx in -r..=r {
                    let c = i64::from(source.at(area.x as isize + j + dx, area.y as isize + i + dy));
                    squares += c * c;
                    sum += c;
                }
            }
            let down = |v: i64, n: u32| if n == 0 { v } else { (v + (1 << (n - 1))) >> n };
            let mean_square = down(squares, 2 * (depth - 8));
            let mean = down(sum, depth - 8);
            let spread = (mean_square * i64::from(count) - mean * mean).max(0);
            let z = down(spread * s, 20);
            let weight = if z >= 255 {
                256
            } else if z == 0 {
                1
            } else {
                ((z << 8) + z / 2) / (z + 1)
            };
            let at = (i + 1) as usize * stride + (j + 1) as usize;
            a[at] = weight;
            b[at] = down((256 - weight) * sum * one_over, 12);
        }
        i += step;
    }
    let mut out = vec![0i32; area.w * area.h];
    for i in 0..area.h {
        let odd = pass == 0 && i & 1 != 0;
        let shift = if odd { 4 } else { 5 };
        for j in 0..area.w {
            let at = (i + 1) * stride + j + 1;
            let gather = |v: &[i64]| {
                if pass == 1 {
                    4 * (v[at] + v[at - 1] + v[at + 1] + v[at - stride] + v[at + stride])
                        + 3 * (v[at - stride - 1] + v[at - stride + 1] + v[at + stride - 1] + v[at + stride + 1])
                } else if odd {
                    6 * v[at] + 5 * (v[at - 1] + v[at + 1])
                } else {
                    6 * (v[at - stride] + v[at + stride])
                        + 5 * (v[at - stride - 1] + v[at - stride + 1] + v[at + stride - 1] + v[at + stride + 1])
                }
            };
            let current = i64::from(source.cdef.at(area.x + j, area.y + i));
            let v = gather(&a) * current + gather(&b);
            let n = 8 + shift - 4;
            out[i * area.w + j] = ((v + (1 << (n - 1))) >> n) as i32;
        }
    }
    out
}

fn self_guided(source: &Source, out: &mut Plane, area: &Area, unit: &LrUnit, depth: u32) {
    let [r0, e0, r1, e1] = SGR[unit.set as usize];
    let first = (r0 > 0).then(|| box_filter(source, area, r0, e0, 0, depth));
    let second = (r1 > 0).then(|| box_filter(source, area, r1, e1, 1, depth));
    let w0 = unit.xqd[0];
    let w1 = unit.xqd[1];
    let w2 = 128 - w0 - w1;
    let max = (1i32 << depth) - 1;
    for i in 0..area.h {
        for j in 0..area.w {
            let k = i * area.w + j;
            let u = i32::from(source.cdef.at(area.x + j, area.y + i)) << 4;
            let v = w1 * u + w0 * first.as_ref().map_or(u, |f| f[k]) + w2 * second.as_ref().map_or(u, |f| f[k]);
            let at = (area.y + i) * out.stride + area.x + j;
            out.data[at] = round2(v, 11).clamp(0, max) as u16;
        }
    }
}

/// Applies loop restoration to the planes, given the frame as it was after deblocking.
pub fn restore(f: &mut FrameData, hdr: &Frame, deblocked: &[Plane]) {
    let depth = f.bit_depth;
    #[allow(clippy::needless_range_loop)]
    for plane in 0..f.num_planes {
        if hdr.restoration[plane] == 0 {
            continue;
        }
        let (sx, sy) = if plane > 0 { (f.sx, f.sy) } else { (0, 0) };
        let width = (hdr.upscaled_width as usize + sx) >> sx;
        let height = (hdr.height as usize + sy) >> sy;
        let cdef = f.planes[plane].clone();
        let size = f.lr_size[plane];
        let (cols, rows) = (f.lr_cols[plane], f.lr_rows[plane]);
        let offset = 8 >> sy;
        let stripe_height = 64 >> sy;
        let mut y = 0;
        while y < height {
            let stripe = (y + offset) / stripe_height;
            let row = ((y + offset) / size).min(rows - 1);
            let stripe_end = (stripe + 1) * stripe_height - offset;
            let unit_end = if row + 1 == rows { height } else { (row + 1) * size - offset.min(size) };
            let next = stripe_end.min(unit_end).min(height).max(y + 1);
            let source = Source {
                cdef: &cdef,
                deblocked: &deblocked[plane],
                end_x: width as isize - 1,
                end_y: height as isize - 1,
                stripe_start: (stripe * stripe_height) as isize - offset as isize,
                stripe_end: stripe_end as isize - 1,
            };
            for col in 0..cols {
                let x = col * size;
                let w = if col + 1 == cols { width.saturating_sub(x) } else { size };
                if w == 0 {
                    continue;
                }
                let unit = f.lr[plane][row * cols + col];
                let area = Area { x, y, w, h: next - y };
                match unit.kind {
                    1 => wiener(&source, &mut f.planes[plane], &area, &unit, depth),
                    2 => self_guided(&source, &mut f.planes[plane], &area, &unit, depth),
                    _ => {}
                }
            }
            y = next;
        }
    }
}
