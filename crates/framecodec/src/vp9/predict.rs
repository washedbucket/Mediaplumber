//! Intra prediction (ten modes) and motion compensation: eight tap filtering in two passes, rounding and clamping after each, averaging for compound blocks, edge samples repeated outside the reference, and the specification's position scaling for references of another size.

use super::data::FILTER_KERNELS;
use super::state::*;

pub struct Edges {
    pub above: bool,
    pub left: bool,
    pub right: bool,
}

pub fn predict_intra(f: &mut Frame, plane: usize, x: usize, y: usize, tx: usize, mode: u8, edges: Edges) {
    let n = 4usize << tx;
    let depth = f.picture.bit_depth;
    let middle = 1i32 << (depth - 1);
    let max_x = ((f.mi_cols * 8) >> usize::from(plane > 0 && f.h.subsampling_x)) - 1;
    let max_y = ((f.mi_rows * 8) >> usize::from(plane > 0 && f.h.subsampling_y)) - 1;
    let p = &mut f.picture.planes[plane];
    let stride = p.stride;
    let at = y * stride + x;
    let mut above = [middle - 1; 65];
    let mut left = [middle + 1; 32];
    if edges.above {
        let row = (y - 1) * stride;
        let have = if edges.right && n == 4 { 2 * n } else { n };
        for i in 0..2 * n {
            above[1 + i] = i32::from(p.data[row + (x + i.min(have - 1)).min(max_x)]);
        }
        above[0] = if edges.left { i32::from(p.data[row + x - 1]) } else { middle + 1 };
    }
    if edges.left {
        #[allow(clippy::needless_range_loop)]
        for i in 0..n {
            left[i] = i32::from(p.data[(y + i).min(max_y) * stride + x - 1]);
        }
    }
    let a = |i: isize| above[(i + 1) as usize];
    let l = |i: usize| left[i];
    let two = |a: i32, b: i32| (a + b + 1) >> 1;
    let three = |a: i32, b: i32, c: i32| (a + 2 * b + c + 2) >> 2;
    let mut out = [0i32; 1024];
    match mode {
        0 => {
            let top: i32 = (0..n).map(|i| a(i as isize)).sum();
            let side: i32 = left[..n].iter().sum();
            let shift = tx + 2;
            let value = match (edges.above, edges.left) {
                (true, true) => (top + side + n as i32) >> (shift + 1),
                (true, false) => (top + (n as i32 >> 1)) >> shift,
                (false, true) => (side + (n as i32 >> 1)) >> shift,
                (false, false) => middle,
            };
            out[..n * n].fill(value);
        }
        1 => (0..n * n).for_each(|k| out[k] = a((k % n) as isize)),
        2 => (0..n * n).for_each(|k| out[k] = l(k / n)),
        3 => (0..n * n).for_each(|k| {
            let s = (k / n + k % n) as isize;
            out[k] = if (s as usize) + 2 < 2 * n { three(a(s), a(s + 1), a(s + 2)) } else { a(2 * n as isize - 1) };
        }),
        4 => {
            for i in 0..n {
                for j in 0..n {
                    out[i * n + j] = if i > 0 && j > 0 {
                        out[(i - 1) * n + j - 1]
                    } else if i == 0 && j == 0 {
                        three(l(0), a(-1), a(0))
                    } else if i == 0 {
                        three(a(j as isize - 2), a(j as isize - 1), a(j as isize))
                    } else if i == 1 {
                        three(a(-1), l(0), l(1))
                    } else {
                        three(l(i - 2), l(i - 1), l(i))
                    };
                }
            }
        }
        5 => {
            for i in 0..n {
                for j in 0..n {
                    let k = j as isize;
                    out[i * n + j] = if i == 0 {
                        two(a(k - 1), a(k))
                    } else if i == 1 {
                        if j == 0 { three(l(0), a(-1), a(0)) } else { three(a(k - 2), a(k - 1), a(k)) }
                    } else if j > 0 {
                        out[(i - 2) * n + j - 1]
                    } else if i == 2 {
                        three(a(-1), l(0), l(1))
                    } else {
                        three(l(i - 3), l(i - 2), l(i - 1))
                    };
                }
            }
        }
        6 => {
            for i in 0..n {
                for j in 0..n {
                    out[i * n + j] = match (i, j) {
                        (0, 0) => two(a(-1), l(0)),
                        (_, 0) => two(l(i - 1), l(i)),
                        (0, 1) => three(l(0), a(-1), a(0)),
                        (1, 1) => three(a(-1), l(0), l(1)),
                        (_, 1) => three(l(i - 2), l(i - 1), l(i)),
                        (0, _) => three(a(j as isize - 3), a(j as isize - 2), a(j as isize - 1)),
                        _ => out[(i - 1) * n + j - 2],
                    };
                }
            }
        }
        7 => {
            out[(n - 1) * n..n * n].fill(l(n - 1));
            for i in 0..n - 1 {
                out[i * n] = two(l(i), l(i + 1));
                out[i * n + 1] = three(l(i), l(i + 1), l((i + 2).min(n - 1)));
            }
            for j in 2..n {
                for i in (0..n - 1).rev() {
                    out[i * n + j] = out[(i + 1) * n + j - 2];
                }
            }
        }
        8 => (0..n * n).for_each(|k| {
            let (i, j) = (k / n, k % n);
            let s = (i / 2 + j) as isize;
            out[k] = if i & 1 != 0 { three(a(s), a(s + 1), a(s + 2)) } else { two(a(s), a(s + 1)) };
        }),
        _ => {
            let top = (1i32 << depth) - 1;
            (0..n * n).for_each(|k| out[k] = (l(k / n) + a((k % n) as isize) - a(-1)).clamp(0, top));
        }
    }
    for (row, line) in out[..n * n].chunks_exact(n).enumerate() {
        for (dst, &v) in p.data[at + row * stride..at + row * stride + n].iter_mut().zip(line) {
            *dst = v as u16;
        }
    }
}

fn average(values: &[i16], half: i32) -> i16 {
    let sum: i32 = values.iter().map(|&v| i32::from(v)).sum();
    ((sum + if sum < 0 { -half } else { half }) / values.len() as i32) as i16
}

fn chroma_vector(info: &Info, list: usize, block: usize, ss_x: bool, ss_y: bool) -> Mv {
    let pick: &[usize] = match (ss_x, ss_y) {
        (false, false) => return info.mv[block][list],
        (false, true) => &[0, 2],
        (true, false) => &[0, 1],
        (true, true) => &[0, 1, 2, 3],
    };
    let mut rows = [0i16; 4];
    let mut cols = [0i16; 4];
    for (i, &offset) in pick.iter().enumerate() {
        let mv = info.mv[block + offset][list];
        rows[i] = mv.row;
        cols[i] = mv.col;
    }
    let half = pick.len() as i32 / 2;
    Mv { row: average(&rows[..pick.len()], half), col: average(&cols[..pick.len()], half) }
}

pub fn predict_inter(f: &mut Frame, info: &Info, row: usize, col: usize) {
    let size = usize::from(info.size).max(3);
    let lists = if info.compound() { 2 } else { 1 };
    for list in 0..lists {
        let Some(reference) = f.refs[(info.reference[list] - LAST) as usize].clone() else { continue };
        for plane in 0..3 {
            let ss_x = plane > 0 && f.h.subsampling_x;
            let ss_y = plane > 0 && f.h.subsampling_y;
            let (sx, sy) = (usize::from(ss_x), usize::from(ss_y));
            let width = (WIDE[size] * 4) >> sx;
            let height = (HIGH[size] * 4) >> sy;
            let x = (col * 8) >> sx;
            let y = (row * 8) >> sy;
            let (mi_wide, mi_high) = ((WIDE[size] / 2) as i32, (HIGH[size] / 2) as i32);
            let split = info.size < 3;
            let (step_x, step_y) = if split { (4, 4) } else { (width, height) };
            for by in (0..height).step_by(step_y) {
                for bx in (0..width).step_by(step_x) {
                    let mv = if split {
                        chroma_vector(info, list, by / 4 * 2 + bx / 4, ss_x, ss_y)
                    } else {
                        info.mv[3][list]
                    };
                    let spel_left = (4 + width as i32) << 4;
                    let spel_top = (4 + height as i32) << 4;
                    let scale_x = 1 << (1 - sx);
                    let scale_y = 1 << (1 - sy);
                    let left = -(col as i32) * 64 * scale_x - spel_left;
                    let right = (f.mi_cols as i32 - mi_wide - col as i32) * 64 * scale_x + spel_left - 16;
                    let top = -(row as i32) * 64 * scale_y - spel_top;
                    let bottom = (f.mi_rows as i32 - mi_high - row as i32) * 64 * scale_y + spel_top - 16;
                    let mv_x = (i32::from(mv.col) * scale_x).clamp(left, right);
                    let mv_y = (i32::from(mv.row) * scale_y).clamp(top, bottom);
                    let source = &reference.planes[plane];
                    let target = &mut f.picture.planes[plane];
                    let area = Target {
                        x: x + bx,
                        y: y + by,
                        width: step_x,
                        height: step_y,
                        average: list == 1,
                        depth: f.picture.bit_depth,
                    };
                    let horizontal = Axis::new(x + bx, mv_x, reference.width, f.picture.width);
                    let vertical = Axis::new(y + by, mv_y, reference.height, f.picture.height);
                    filter(source, target, &area, horizontal, vertical, usize::from(info.filter));
                }
            }
        }
    }
}

struct Axis {
    start: i64,
    step: i64,
}

impl Axis {
    fn new(position: usize, mv: i32, reference: usize, current: usize) -> Self {
        let scale = ((reference as i64) << 14) / current as i64;
        if scale == 1 << 14 {
            return Self { start: ((position as i64) << 4) + i64::from(mv), step: 16 };
        }
        let scaled = |v: i64| (v * scale) >> 14;
        let start = (scaled(position as i64) << 4) + scaled(i64::from(mv)) + (scaled((position as i64) << 4) & 15);
        Self { start, step: scaled(16) }
    }
}

struct Target {
    x: usize,
    y: usize,
    width: usize,
    height: usize,
    average: bool,
    depth: u8,
}

fn filter(source: &Plane, target: &mut Plane, area: &Target, horizontal: Axis, vertical: Axis, kind: usize) {
    plumb_simd::run(|| filter_any(source, target, area, horizontal, vertical, kind));
}

#[inline(always)]
fn filter_any(source: &Plane, target: &mut Plane, area: &Target, horizontal: Axis, vertical: Axis, kind: usize) {
    let kernels = &FILTER_KERNELS[kind];
    let top = (1i32 << area.depth) - 1;
    let first_row = (vertical.start >> 4) - 3;
    let rows = ((((area.height as i64 - 1) * vertical.step + (vertical.start & 15)) >> 4) + 8) as usize;
    let mut temporary = [0u16; 64 * 135];
    let last_x = source.width as i64 - 1;
    let last_y = source.height as i64 - 1;
    // Without scaling every column has the same phase: whole rows are copied or filtered side by side.
    let unscaled = horizontal.step == 16 && vertical.step == 16;
    let phase = (horizontal.start & 15) as usize;
    let left = (horizontal.start >> 4) - 3;
    let inside = unscaled && left >= 0 && left + area.width as i64 + 7 <= source.width as i64;
    for r in 0..rows {
        let line = (first_row + r as i64).clamp(0, last_y) as usize * source.stride;
        if inside {
            let pixels = &source.data[line + left as usize..][..area.width + 7];
            let out = &mut temporary[r * 64..][..area.width];
            if phase == 0 {
                out.copy_from_slice(&pixels[3..][..area.width]);
                continue;
            }
            let taps = &kernels[phase];
            let columns: [&[u16]; 8] = std::array::from_fn(|i| &pixels[i..][..area.width]);
            for (c, value) in out.iter_mut().enumerate() {
                let mut sum = 64;
                for i in 0..8 {
                    sum += i32::from(taps[i]) * i32::from(columns[i][c]);
                }
                *value = (sum >> 7).clamp(0, top) as u16;
            }
            continue;
        }
        let mut q = horizontal.start;
        for c in 0..area.width {
            let from = (q >> 4) - 3;
            let taps = &kernels[(q & 15) as usize];
            let mut sum = 64;
            if from >= 0 && from + 7 <= last_x {
                let pixels = &source.data[line + from as usize..line + from as usize + 8];
                for (&tap, &v) in taps.iter().zip(pixels) {
                    sum += i32::from(tap) * i32::from(v);
                }
            } else {
                for (i, &tap) in taps.iter().enumerate() {
                    sum += i32::from(tap) * i32::from(source.data[line + (from + i as i64).clamp(0, last_x) as usize]);
                }
            }
            temporary[r * 64 + c] = (sum >> 7).clamp(0, top) as u16;
            q += horizontal.step;
        }
    }
    let mut q = vertical.start & 15;
    for r in 0..area.height {
        let from = (q >> 4) as usize;
        let taps = &kernels[(q & 15) as usize];
        let start = (area.y + r) * target.stride + area.x;
        let line = &mut target.data[start..start + area.width];
        if unscaled {
            let average = area.average;
            let put = |out: &mut u16, value: u16| {
                *out = if average { ((u32::from(*out) + u32::from(value) + 1) >> 1) as u16 } else { value };
            };
            if q & 15 == 0 {
                line.iter_mut().zip(&temporary[(from + 3) * 64..][..area.width]).for_each(|(o, &v)| put(o, v));
            } else {
                let columns: [&[u16]; 8] = std::array::from_fn(|i| &temporary[(from + i) * 64..][..area.width]);
                for (c, out) in line.iter_mut().enumerate() {
                    let mut sum = 64;
                    for i in 0..8 {
                        sum += i32::from(taps[i]) * i32::from(columns[i][c]);
                    }
                    put(out, (sum >> 7).clamp(0, top) as u16);
                }
            }
            q += vertical.step;
            continue;
        }
        for (c, out) in line.iter_mut().enumerate() {
            let mut sum = 64;
            for (i, &tap) in taps.iter().enumerate() {
                sum += i32::from(tap) * i32::from(temporary[(from + i) * 64 + c]);
            }
            let value = (sum >> 7).clamp(0, top) as u16;
            *out = if area.average { ((u32::from(*out) + u32::from(value) + 1) >> 1) as u16 } else { value };
        }
        q += vertical.step;
    }
}
