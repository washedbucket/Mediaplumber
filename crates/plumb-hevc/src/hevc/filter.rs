//! In-loop filters (8.7): deblocking (8.7.2) and sample adaptive offset (8.7.3), then the 16x16 motion store the
//! temporal candidate of later pictures reads (8.5.3.2.8).

use super::tables::{BETA, TC, chroma_qp};
use super::*;

/// Index `i` samples away from `base` along `step` (negative: the P side of an edge).
#[inline]
fn at(base: usize, i: isize, step: usize) -> usize {
    (base as isize + i * step as isize) as usize
}

/// Deblocking of the whole picture: every vertical edge first, then every horizontal edge on the result.
pub(super) fn deblock(cur: &mut Cur, sps: &Sps, pps: &Pps, geo: &Geo) {
    if cur.slices.iter().all(|s| s.deblock_disabled) {
        return;
    }
    let Cur { planes, bs_v, bs_h, qp, flags, ctb_slice, slices, .. } = cur;
    let (w, wc, w4, h4) = (geo.w, geo.w / 2, geo.w4, geo.h4);
    let (bd, bdc) = (sps.bit_depth, sps.bit_depth_c);
    let (max, maxc) = ((1i32 << bd) - 1, (1i32 << bdc) - 1);
    for vertical in [true, false] {
        let bs = if vertical { &*bs_v } else { &*bs_h };
        for by in 0..h4 {
            for bx in 0..w4 {
                let i = by * w4 + bx;
                let b = bs[i] as i32;
                let (x, y) = (bx * 4, by * 4);
                let edge = if vertical { x } else { y };
                if b == 0 || edge % 8 != 0 {
                    continue;
                }
                // Offsets and the on/off switch come from the slice holding q0,0.
                let s = ctb_slice[(y >> geo.ctb_log2) * geo.wc + (x >> geo.ctb_log2)];
                let Some(sl) = slices.get(s as usize) else { continue };
                if sl.deblock_disabled {
                    continue;
                }
                let ip = if vertical { i - 1 } else { i - w4 };
                let (np, nq) = (flags[ip] & NO_FILTER != 0, flags[i] & NO_FILTER != 0);
                let qpl = (qp[i] as i32 + qp[ip] as i32 + 1) >> 1;
                let beta = (BETA[(qpl + sl.beta).clamp(0, 51) as usize] as i32) << (bd - 8);
                let tc = (TC[(qpl + 2 * (b - 1) + sl.tc).clamp(0, 53) as usize] as i32) << (bd - 8);
                let (step, along) = if vertical { (1, w) } else { (w, 1) };
                luma_edge(&mut planes[0], y * w + x, step, along, beta, tc, np, nq, max);
                // Chroma: intra edges on the 8x8 chroma grid, two chroma lines per 4x4 luma block (4:2:0).
                if b == 2 && edge % 16 == 0 {
                    let (step, along) = if vertical { (1, wc) } else { (wc, 1) };
                    let q0 = (y / 2) * wc + x / 2;
                    for (c, off) in [(1, pps.cb_offset), (2, pps.cr_offset)] {
                        let tc = (TC[(chroma_qp(qpl + off) + 2 + sl.tc).clamp(0, 53) as usize] as i32) << (bdc - 8);
                        if tc == 0 {
                            continue;
                        }
                        for k in 0..2 {
                            chroma_line(&mut planes[c], q0 + k * along, step, tc, np, nq, maxc);
                        }
                    }
                }
            }
        }
    }
}

/// Decisions (8.7.2.5.3) and filtering (8.7.2.5.7) of one 4-line luma edge segment; `q0` is q0,0.
#[allow(clippy::too_many_arguments)]
fn luma_edge(pl: &mut [u16], q0: usize, step: usize, along: usize, beta: i32, tc: i32, np: bool, nq: bool, max: i32) {
    let v = |pl: &[u16], k: usize, i: isize| pl[at(q0 + k * along, i, step)] as i32;
    let dp = |pl: &[u16], k: usize| (v(pl, k, -3) - 2 * v(pl, k, -2) + v(pl, k, -1)).abs();
    let dq = |pl: &[u16], k: usize| (v(pl, k, 2) - 2 * v(pl, k, 1) + v(pl, k, 0)).abs();
    let (dp0, dp3, dq0, dq3) = (dp(pl, 0), dp(pl, 3), dq(pl, 0), dq(pl, 3));
    let (dpq0, dpq3) = (dp0 + dq0, dp3 + dq3);
    if dpq0 + dpq3 >= beta {
        return;
    }
    let sam = |pl: &[u16], k: usize, dpq: i32| {
        2 * dpq < (beta >> 2)
            && (v(pl, k, -4) - v(pl, k, -1)).abs() + (v(pl, k, 0) - v(pl, k, 3)).abs() < (beta >> 3)
            && (v(pl, k, -1) - v(pl, k, 0)).abs() < ((5 * tc + 1) >> 1)
    };
    let strong = sam(pl, 0, dpq0) && sam(pl, 3, dpq3);
    let side = (beta + (beta >> 1)) >> 3;
    let (dep, deq) = (dp0 + dp3 < side, dq0 + dq3 < side);
    for k in 0..4 {
        let base = q0 + k * along;
        let s: [i32; 8] = core::array::from_fn(|j| pl[at(base, j as isize - 4, step)] as i32);
        let [p3, p2, p1, p0, q0v, q1, q2, q3] = s;
        let mut out = s;
        let (mut n_p, mut n_q);
        if strong {
            let c = |x: i32, val: i32| val.clamp(x - 2 * tc, x + 2 * tc);
            out[3] = c(p0, (p2 + 2 * p1 + 2 * p0 + 2 * q0v + q1 + 4) >> 3);
            out[2] = c(p1, (p2 + p1 + p0 + q0v + 2) >> 2);
            out[1] = c(p2, (2 * p3 + 3 * p2 + p1 + p0 + q0v + 4) >> 3);
            out[4] = c(q0v, (p1 + 2 * p0 + 2 * q0v + 2 * q1 + q2 + 4) >> 3);
            out[5] = c(q1, (p0 + q0v + q1 + q2 + 2) >> 2);
            out[6] = c(q2, (p0 + q0v + q1 + 3 * q2 + 2 * q3 + 4) >> 3);
            (n_p, n_q) = (3, 3);
        } else {
            let mut d = (9 * (q0v - p0) - 3 * (q1 - p1) + 8) >> 4;
            if d.abs() >= tc * 10 {
                continue;
            }
            d = d.clamp(-tc, tc);
            out[3] = (p0 + d).clamp(0, max);
            out[4] = (q0v - d).clamp(0, max);
            if dep {
                let dp = ((((p2 + p0 + 1) >> 1) - p1 + d) >> 1).clamp(-(tc >> 1), tc >> 1);
                out[2] = (p1 + dp).clamp(0, max);
            }
            if deq {
                let dq = ((((q2 + q0v + 1) >> 1) - q1 - d) >> 1).clamp(-(tc >> 1), tc >> 1);
                out[5] = (q1 + dq).clamp(0, max);
            }
            (n_p, n_q) = (1 + dep as usize, 1 + deq as usize);
        }
        if np {
            n_p = 0;
        }
        if nq {
            n_q = 0;
        }
        for j in 0..n_p {
            pl[at(base, -(j as isize) - 1, step)] = out[3 - j] as u16;
        }
        for j in 0..n_q {
            pl[at(base, j as isize, step)] = out[4 + j] as u16;
        }
    }
}

/// Chroma edge filtering of one line (8.7.2.5.8).
fn chroma_line(pl: &mut [u16], q0: usize, step: usize, tc: i32, np: bool, nq: bool, max: i32) {
    let v = |i: isize| pl[at(q0, i, step)] as i32;
    let (p1, p0, q0v, q1) = (v(-2), v(-1), v(0), v(1));
    let d = ((((q0v - p0) << 2) + p1 - q1 + 4) >> 3).clamp(-tc, tc);
    if !np {
        pl[at(q0, -1, step)] = (p0 + d).clamp(0, max) as u16;
    }
    if !nq {
        pl[q0] = (q0v - d).clamp(0, max) as u16;
    }
}

/// Edge offset neighbour pairs per class: horizontal, vertical, 135° and 45°.
const DIRS: [[(isize, isize); 2]; 4] = [[(-1, 0), (1, 0)], [(0, -1), (0, 1)], [(-1, -1), (1, 1)], [(1, -1), (-1, 1)]];

/// Sample adaptive offset on the deblocked picture.
pub(super) fn sao(cur: &mut Cur, sps: &Sps, pps: &Pps, geo: &Geo) {
    if !sps.sao || cur.sao.iter().all(|s| s.kind == [0; 3]) {
        return;
    }
    let n_ctb = geo.wc * geo.hc;
    // Whether edge offset may read samples of each neighbouring CTB, index (dy + 1) * 3 + dx + 1: inside the
    // picture, decoded, and not across a tile or slice boundary that disables in-loop filtering.
    let nb: Vec<[bool; 9]> = (0..n_ctb)
        .map(|rs| {
            let (rx, ry) = ((rs % geo.wc) as isize, (rs / geo.wc) as isize);
            let s = cur.ctb_slice[rs];
            core::array::from_fn(|d| {
                let (nx, ny) = (rx + d as isize % 3 - 1, ry + d as isize / 3 - 1);
                if nx < 0 || ny < 0 || nx >= geo.wc as isize || ny >= geo.hc as isize {
                    return false;
                }
                let rn = ny as usize * geo.wc + nx as usize;
                let sn = cur.ctb_slice[rn];
                if rn == rs {
                    return true;
                }
                if s == u16::MAX || sn == u16::MAX {
                    return false;
                }
                if !pps.tiles_across && geo.tile[geo.rs2ts[rn] as usize] != geo.tile[geo.rs2ts[rs] as usize] {
                    return false;
                }
                // Across a slice boundary the later slice's flag decides.
                let later = if geo.rs2ts[rn] < geo.rs2ts[rs] { s } else { sn };
                sn == s || cur.slices[later as usize].across_slices
            })
        })
        .collect();
    let no_filter = cur.flags.iter().any(|f| f & NO_FILTER != 0);
    let Cur { planes, flags, sao, .. } = cur;
    let flags = &*flags;
    for (c, dst) in planes.iter_mut().enumerate() {
        let sub = (c > 0) as u32;
        let (w, h) = (geo.w >> sub, geo.h >> sub);
        let ctb = 1usize << (geo.ctb_log2 - sub);
        let bd = if c == 0 { sps.bit_depth } else { sps.bit_depth_c };
        let max = (1i32 << bd) - 1;
        let shift = bd - bd.min(10);
        // pcm_loop_filter_disabled_flag PCM and transquant bypass samples keep their deblocked value.
        let skip =
            |x: usize, y: usize| no_filter && flags[((y << sub) >> 2) * geo.w4 + ((x << sub) >> 2)] & NO_FILTER != 0;
        let src = dst.clone();
        for (rs, p) in sao.iter().enumerate() {
            let kind = p.kind[c];
            if kind == 0 {
                continue;
            }
            let off = p.off[c].map(|o| (o as i32) << shift);
            let (x0, y0) = ((rs % geo.wc) * ctb, (rs / geo.wc) * ctb);
            let (x1, y1) = ((x0 + ctb).min(w), (y0 + ctb).min(h));
            if kind == 1 {
                let pos = p.class[c] as i32;
                for y in y0..y1 {
                    for x in x0..x1 {
                        let v = src[y * w + x] as i32;
                        let k = ((v >> (bd - 5)) - pos) & 31;
                        if k < 4 && !skip(x, y) {
                            dst[y * w + x] = (v + off[k as usize]).clamp(0, max) as u16;
                        }
                    }
                }
                continue;
            }
            let [(ax, ay), (bx, by)] = DIRS[p.class[c] as usize];
            let n = &nb[rs];
            let region = |xn: isize, yn: isize| {
                let r = |v: isize, lo: usize, hi: usize| {
                    if v < lo as isize {
                        0
                    } else if v >= hi as isize {
                        2
                    } else {
                        1
                    }
                };
                n[r(yn, y0, y1) * 3 + r(xn, x0, x1)]
            };
            for y in y0..y1 {
                for x in x0..x1 {
                    let (xa, ya, xb, yb) = (x as isize + ax, y as isize + ay, x as isize + bx, y as isize + by);
                    if !region(xa, ya) || !region(xb, yb) || skip(x, y) {
                        continue;
                    }
                    let v = src[y * w + x] as i32;
                    let a = src[ya as usize * w + xa as usize] as i32;
                    let b = src[yb as usize * w + xb as usize] as i32;
                    let e = 2 + (v > a) as usize + (v > b) as usize - (v < a) as usize - (v < b) as usize;
                    let k = [1, 2, 0, 3, 4][e];
                    if k != 0 {
                        dst[y * w + x] = (v + off[k - 1]).clamp(0, max) as u16;
                    }
                }
            }
        }
    }
}

/// Motion of the top-left 4x4 block of each 16x16 block, with the POCs and long-term marking of its references.
pub(super) fn col_motion(cur: &Cur, geo: &Geo) -> Vec<ColMv> {
    let (cw, ch) = (geo.w.div_ceil(16), geo.h.div_ceil(16));
    let mut out = vec![ColMv::default(); cw * ch];
    for by in 0..ch {
        for bx in 0..cw {
            let (x, y) = (bx * 16, by * 16);
            let i = (y >> 2) * geo.w4 + (x >> 2);
            if cur.flags[i] & INTRA != 0 {
                continue;
            }
            let s = cur.ctb_slice[(y >> geo.ctb_log2) * geo.wc + (x >> geo.ctb_log2)];
            let Some(refs) = cur.slice_refs.get(s as usize) else { continue };
            let pu = cur.pu[i];
            let m = &mut out[by * cw + bx];
            #[allow(clippy::needless_range_loop)]
            for l in 0..2 {
                let Ok(r) = usize::try_from(pu.ref_idx[l]) else { continue };
                if let Some(&(poc, lt)) = refs[l].get(r) {
                    m.used[l] = true;
                    m.mv[l] = [pu.mv[l][0] as i32, pu.mv[l][1] as i32];
                    m.poc[l] = poc;
                    m.lt[l] = lt;
                }
            }
        }
    }
    out
}
