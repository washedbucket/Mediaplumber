//! The deblocking loop filter (specification 7.14): every vertical edge of a plane, then every horizontal one.

use super::consts::*;
use super::frame::{FrameData, Mi, Plane};
use super::headers::Frame;

/// The strength of the filter for one block and edge direction.
fn level(f: &FrameData, hdr: &Frame, m: &Mi, plane: usize, pass: usize) -> i32 {
    let i = if plane == 0 { pass } else { plane + 1 };
    let mut level = hdr.filter_level[i] as i32;
    if hdr.delta_lf_present {
        let delta = i32::from(m.delta_lf[if hdr.delta_lf_multi { i } else { 0 }]);
        level = (level + delta).clamp(0, 63);
    }
    let seg = &hdr.segmentation;
    let feature = 1 + i;
    if seg.enabled && seg.mask[m.segment_id as usize] >> feature & 1 != 0 {
        level = (level + i32::from(seg.data[m.segment_id as usize][feature])).clamp(0, 63);
    }
    if hdr.lf_delta_enabled {
        let scale = level >> 5;
        if m.ref_frame[0] <= INTRA {
            level += i32::from(hdr.ref_deltas[0]) << scale;
        } else {
            let mode = (m.y_mode >= NEARESTMV && m.y_mode != GLOBALMV && m.y_mode != GLOBAL_GLOBALMV) as usize;
            level += (i32::from(hdr.ref_deltas[m.ref_frame[0] as usize]) << scale)
                + (i32::from(hdr.mode_deltas[mode]) << scale);
        }
        level = level.clamp(0, 63);
    }
    let _ = f;
    level
}

struct Thresholds {
    limit: i32,
    blimit: i32,
    hev: i32,
    flat: i32,
    depth: u32,
}

/// Filters the samples across one edge; `at` is the first sample past it and `step` leads away from it.
fn filter_line(data: &mut [u16], at: usize, step: usize, size: usize, plane: usize, t: &Thresholds) {
    let reach = match size {
        4 => 2,
        6 => 3,
        8 => 4,
        _ => 7,
    };
    let mut p = [0i32; 7];
    let mut q = [0i32; 7];
    for i in 0..reach {
        p[i] = i32::from(data[at - step * (i + 1)]);
        q[i] = i32::from(data[at + step * i]);
    }
    let near = |a: i32, b: i32, limit: i32| (a - b).abs() <= limit;
    let inner = match size {
        4 => 1,
        6 => 2,
        _ => 3,
    };
    let mask = (1..=inner).all(|i| near(p[i], p[i - 1], t.limit) && near(q[i], q[i - 1], t.limit))
        && (p[0] - q[0]).abs() * 2 + (p[1] - q[1]).abs() / 2 <= t.blimit;
    if !mask {
        return;
    }
    let flat = size > 4 && (1..=inner).all(|i| near(p[i], p[0], t.flat) && near(q[i], q[0], t.flat));
    if !flat {
        let hev = (p[1] - p[0]).abs() > t.hev || (q[1] - q[0]).abs() > t.hev;
        let offset = 0x80 << (t.depth - 8);
        let limit = 1i32 << (t.depth - 1);
        let clamp = |v: i32| v.clamp(-limit, limit - 1);
        let (ps1, ps0, qs0, qs1) = (p[1] - offset, p[0] - offset, q[0] - offset, q[1] - offset);
        let base = if hev { clamp(ps1 - qs1) } else { 0 };
        let filter = clamp(base + 3 * (qs0 - ps0));
        let first = clamp(filter + 4) >> 3;
        let second = clamp(filter + 3) >> 3;
        data[at] = (clamp(qs0 - first) + offset) as u16;
        data[at - step] = (clamp(ps0 + second) + offset) as u16;
        if !hev {
            let outer = (first + 1) >> 1;
            data[at + step] = (clamp(qs1 - outer) + offset) as u16;
            data[at - 2 * step] = (clamp(ps1 + outer) + offset) as u16;
        }
        return;
    }
    let flat_outer = size == 16 && (4..7).all(|i| near(p[i], p[0], t.flat) && near(q[i], q[0], t.flat));
    let (n, log2): (isize, u32) = if flat_outer {
        (6, 4)
    } else if plane == 0 {
        (3, 3)
    } else {
        (2, 3)
    };
    let twice = if log2 == 3 && plane == 0 { 0 } else { 1 };
    let get = |i: isize| if i >= 0 { q[i as usize] } else { p[(-i - 1) as usize] };
    for i in -n..n {
        let mut sum = 0;
        for j in -n..=n {
            let tap = if j.abs() <= twice { 2 } else { 1 };
            sum += get((i + j).clamp(-(n + 1), n)) * tap;
        }
        data[(at as isize + i * step as isize) as usize] = round2(sum, log2) as u16;
    }
}

fn filter_plane(f: &mut FrameData, hdr: &Frame, plane: usize, pass: usize) {
    let (sx, sy) = if plane > 0 { (f.sx, f.sy) } else { (0, 0) };
    let shift = f.bit_depth - 8;
    let sharpness = hdr.sharpness as i32;
    let sharp_shift = if sharpness > 4 { 2 } else { (sharpness > 0) as i32 };
    let width = (hdr.width as usize + sx) >> sx;
    let height = (hdr.height as usize + sy) >> sy;
    let mut out: Plane = std::mem::take(&mut f.planes[plane]);
    let stride = f.lf_stride[plane];
    for y in (0..height).step_by(4) {
        for x in (0..width).step_by(4) {
            if (pass == 0 && x == 0) || (pass == 1 && y == 0) {
                continue;
            }
            let row = (((y << sy) / 4) | sy).min(f.mi_rows - 1);
            let col = (((x << sx) / 4) | sx).min(f.mi_cols - 1);
            let (prev_row, prev_col) = if pass == 0 { (row, col - (1 << sx)) } else { (row - (1 << sy), col) };
            let tx = f.lf_tx[plane][(y / 4) * stride + x / 4] as usize;
            let along = if pass == 0 { x } else { y };
            let tx_length = if pass == 0 { TX_W[tx] } else { TX_H[tx] };
            if along % tx_length != 0 {
                continue;
            }
            let prev_tx = f.lf_tx[plane]
                [if pass == 0 { (y / 4) * stride + x / 4 - 1 } else { (y / 4 - 1) * stride + x / 4 }]
                as usize;
            let m = f.mi_at(row, col);
            let prev = f.mi_at(prev_row, prev_col);
            let block = m.size as usize;
            let block_length =
                if pass == 0 { ((BLOCK_W4[block] * 4) >> sx).max(4) } else { ((BLOCK_H4[block] * 4) >> sy).max(4) };
            let skipped = |m: &Mi| m.skip && m.ref_frame[0] > INTRA;
            if along % block_length != 0 && skipped(m) && skipped(prev) {
                continue;
            }
            let mut strength = level(f, hdr, m, plane, pass);
            if strength == 0 {
                strength = level(f, hdr, prev, plane, pass);
            }
            if strength == 0 {
                continue;
            }
            let base = tx_length.min(if pass == 0 { TX_W[prev_tx] } else { TX_H[prev_tx] });
            let size = base.min(if plane == 0 { 16 } else { 6 });
            let limit = if sharpness > 0 {
                (strength >> sharp_shift).clamp(1, 9 - sharpness)
            } else {
                (strength >> sharp_shift).max(1)
            };
            let t = Thresholds {
                limit: limit << shift,
                blimit: (2 * (strength + 2) + limit) << shift,
                hev: (strength >> 4) << shift,
                flat: 1 << shift,
                depth: f.bit_depth,
            };
            for i in 0..4 {
                let (at, step) =
                    if pass == 0 { ((y + i) * out.stride + x, 1) } else { (y * out.stride + x + i, out.stride) };
                filter_line(&mut out.data, at, step, size, plane, &t);
            }
        }
    }
    f.planes[plane] = out;
}

pub fn deblock(f: &mut FrameData, hdr: &Frame) {
    if hdr.filter_level[0] == 0 && hdr.filter_level[1] == 0 {
        return;
    }
    for plane in 0..f.num_planes {
        if plane > 0 && hdr.filter_level[plane + 1] == 0 {
            continue;
        }
        for pass in 0..2 {
            filter_plane(f, hdr, plane, pass);
        }
    }
}
