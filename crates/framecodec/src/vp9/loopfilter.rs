//! The deblocking filter, run after all tiles, superblock by superblock and plane by plane, vertical edges before horizontal ones. Edge choice follows block and transform borders; the level comes from the frame, segment, reference and mode deltas.

use super::data::{MODE_LF_LUT, UV_TXSIZE_LOOKUP};
use super::header::UncompressedHeader;
use super::state::*;

fn level_of(f: &Frame, info: &Info, deltas: &([i8; 4], [i8; 2])) -> i32 {
    let lf = &f.h.loop_filter;
    let mut level = i32::from(lf.filter_level);
    if let Some(value) = f.feature(info.segment, Features::FILTER) {
        level = if f.features.absolute { value } else { level + value }.clamp(0, 63);
    }
    if lf.delta_enabled {
        let scale = 1 << (level >> 5);
        level += i32::from(deltas.0[info.reference[0].max(0) as usize]) * scale;
        if info.inter() {
            level += i32::from(deltas.1[usize::from(MODE_LF_LUT[usize::from(info.mode)])]) * scale;
        }
    }
    level.clamp(0, 63)
}

#[derive(Clone, Copy)]
struct Limits {
    inner: i32,
    edge: i32,
    variance: i32,
}

fn limits(h: &UncompressedHeader, level: i32, depth: u8) -> Limits {
    let sharpness = i32::from(h.loop_filter.sharpness);
    let shift = if sharpness > 4 { 2 } else { i32::from(sharpness > 0) };
    let mut inner = level >> shift;
    if sharpness > 0 {
        inner = inner.min(9 - sharpness);
    }
    let inner = inner.max(1);
    let up = depth - 8;
    Limits { inner: inner << up, edge: (2 * (level + 2) + inner) << up, variance: (level >> 4) << up }
}

fn smooth<const N: usize>(v: &[i32; N], data: &mut [u16], at: usize, step: usize, shift: i32) {
    let radius = (N / 2 - 1) as isize;
    for i in 1..N - 1 {
        let mut sum = v[i] + (1 << (shift - 1));
        for j in i as isize - radius..=i as isize + radius {
            sum += v[j.clamp(0, N as isize - 1) as usize];
        }
        data[at + i * step - N / 2 * step] = (sum >> shift) as u16;
    }
}

fn filter_line(data: &mut [u16], at: usize, step: usize, size: usize, limit: Limits, depth: u8) {
    let get = |i: isize| i32::from(data[(at as isize + i * step as isize) as usize]);
    let (p3, p2, p1, p0, q0, q1, q2, q3) = (get(-4), get(-3), get(-2), get(-1), get(0), get(1), get(2), get(3));
    let close = |a: i32, b: i32| (a - b).abs();
    if close(p3, p2) > limit.inner
        || close(p2, p1) > limit.inner
        || close(p1, p0) > limit.inner
        || close(q1, q0) > limit.inner
        || close(q2, q1) > limit.inner
        || close(q3, q2) > limit.inner
        || close(p0, q0) * 2 + close(p1, q1) / 2 > limit.edge
    {
        return;
    }
    let one = 1 << (depth - 8);
    let flat = size >= 8
        && [p1, p2, p3].iter().all(|&p| close(p, p0) <= one)
        && [q1, q2, q3].iter().all(|&q| close(q, q0) <= one);
    if flat {
        if size == 16 {
            let v: [i32; 16] = std::array::from_fn(|i| get(i as isize - 8));
            if (0..4).all(|i| close(v[i], p0) <= one) && (12..16).all(|i| close(v[i], q0) <= one) {
                smooth(&v, data, at, step, 4);
                return;
            }
        }
        smooth(&[p3, p2, p1, p0, q0, q1, q2, q3], data, at, step, 3);
        return;
    }
    let middle = 0x80 << (depth - 8);
    let signed = |v: i32| v.clamp(-middle, middle - 1);
    let high = close(p1, p0) > limit.variance || close(q1, q0) > limit.variance;
    let (s1, s0, t0, t1) = (p1 - middle, p0 - middle, q0 - middle, q1 - middle);
    let mut filter = if high { signed(s1 - t1) } else { 0 };
    filter = signed(filter + 3 * (t0 - s0));
    let down = signed(filter + 4) >> 3;
    let up = signed(filter + 3) >> 3;
    data[at] = (signed(t0 - down) + middle) as u16;
    data[at - step] = (signed(s0 + up) + middle) as u16;
    if !high {
        let outer = (down + 1) >> 1;
        data[at + step] = (signed(t1 - outer) + middle) as u16;
        data[at - 2 * step] = (signed(s1 + outer) + middle) as u16;
    }
}

struct Unit {
    levels: Vec<u8>,
}

pub fn apply(f: &mut Frame, deltas: &([i8; 4], [i8; 2])) {
    if f.h.loop_filter.filter_level == 0 {
        return;
    }
    let unit = Unit { levels: f.info.iter().map(|info| level_of(f, info, deltas) as u8).collect() };
    for row in (0..f.mi_rows).step_by(8) {
        for col in (0..f.mi_cols).step_by(8) {
            for plane in 0..3 {
                for horizontal in [false, true] {
                    edges(f, &unit, plane, row, col, horizontal);
                }
            }
        }
    }
}

fn edges(f: &mut Frame, unit: &Unit, plane: usize, row: usize, col: usize, horizontal: bool) {
    let ss_x = usize::from(plane > 0 && f.h.subsampling_x);
    let ss_y = usize::from(plane > 0 && f.h.subsampling_y);
    let depth = f.picture.bit_depth;
    let wide = 64 >> ss_x;
    let high = 64 >> ss_y;
    let origin_x = (col * 8) >> ss_x;
    let origin_y = (row * 8) >> ss_y;
    let (outer, inner) = if horizontal { (high, wide) } else { (wide, high) };
    for edge in (0..outer).step_by(4) {
        for along in (0..inner).step_by(4) {
            let (x, y) = if horizontal { (along, edge) } else { (edge, along) };
            let (px, py) = (origin_x + x, origin_y + y);
            let mi_col = col + ((x / 8) << ss_x);
            let mi_row = row + ((y / 8) << ss_y);
            if mi_col >= f.mi_cols || mi_row >= f.mi_rows || (if horizontal { py } else { px }) == 0 {
                continue;
            }
            let at_mi = mi_row * f.mi_cols + mi_col;
            let level = i32::from(unit.levels[at_mi]);
            if level == 0 {
                continue;
            }
            let info = &f.info[at_mi];
            let tx = if plane == 0 {
                usize::from(info.tx)
            } else {
                usize::from(UV_TXSIZE_LOOKUP[usize::from(info.size)][usize::from(info.tx)][ss_x][ss_y])
            };
            let quiet = info.inter() && (info.skip || info.no_residue);
            let position = if horizontal { py } else { px };
            let inside = position % 8 != 0;
            let odd_end =
                if horizontal { ss_y == 1 && mi_row == f.mi_rows - 1 } else { ss_x == 1 && mi_col == f.mi_cols - 1 };
            let size = if inside {
                if tx != 0 || quiet || (horizontal && odd_end) || (ss_x == 1 && mi_col == f.mi_cols - 1) {
                    continue;
                }
                4
            } else {
                let (mi, blocks) = if horizontal {
                    (mi_row, HIGH[usize::from(info.size)] / 2)
                } else {
                    (mi_col, WIDE[usize::from(info.size)] / 2)
                };
                let block_edge = mi % blocks.max(1) == 0;
                let transform_edge = !quiet && position % (4 << tx).max(8) == 0;
                if !block_edge && !transform_edge {
                    continue;
                }
                match tx {
                    0 if position % 32 != 0 => 4,
                    0 | 1 => 8,
                    _ if odd_end && matches!(if horizontal { f.mi_rows - row } else { f.mi_cols - col }, 1 | 5) => 8,
                    _ => 16,
                }
            };
            let limit = limits(f.h, level, depth);
            let p = &mut f.picture.planes[plane];
            let (step, next) = if horizontal { (p.stride, 1) } else { (1, p.stride) };
            let at = py * p.stride + px;
            for i in 0..4 {
                filter_line(&mut p.data, at + i * next, step, size, limit, depth);
            }
        }
    }
}
