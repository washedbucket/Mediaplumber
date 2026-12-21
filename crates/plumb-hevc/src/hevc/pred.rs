//! Prediction: prediction unit syntax, merge and AMVP motion derivation with temporal candidates (8.5.3.2),
//! fractional sample interpolation and weighted sample prediction (8.5.3.3), and intra prediction (8.4.4.2).

use super::ctu::{Cu, PART_2NXN, PART_2NXND, PART_2NXNU, PART_NLX2N, PART_NRX2N, PART_NX2N, SliceDec, Sx};
use super::tables::*;
use super::*;

type Cand = Pu;

const NONE: Pu = Pu { mv: [[0; 2]; 2], ref_idx: [-1, -1] };

fn scale_mv(mv: [i16; 2], td: i32, tb: i32) -> [i16; 2] {
    let td = td.clamp(-128, 127);
    let tb = tb.clamp(-128, 127);
    if td == 0 {
        return mv;
    }
    let tx = (16384 + (td.abs() >> 1)) / td;
    let f = ((tb * tx + 32) >> 6).clamp(-4096, 4095);
    mv.map(|m| {
        let p = f * m as i32;
        (p.signum() * ((p.abs() + 127) >> 8)).clamp(-32768, 32767) as i16
    })
}

impl SliceDec<'_> {
    /// prediction_unit (7.3.8.6): motion syntax, derivation, storage and motion compensation. Returns merge_flag.
    #[allow(clippy::too_many_arguments)]
    pub(super) fn prediction_unit(
        &mut self,
        s: &mut Sx,
        cu: &Cu,
        x: usize,
        y: usize,
        w: usize,
        h: usize,
        part: usize,
        skip: bool,
    ) -> Result<bool> {
        let merge = skip || s.bin(MERGE_FLAG)?;
        let pu = if merge {
            let mut idx = 0;
            while idx + 1 < self.sh.max_merge as usize && (if idx == 0 { s.bin(MERGE_IDX)? } else { s.byp()? }) {
                idx += 1;
            }
            self.merge(cu, x, y, w, h, part, idx)
        } else {
            let pred = if self.sh.slice_type == 0 {
                if w + h != 12 && s.bin(INTER_PRED + cu.depth as usize)? { 2 } else { s.bin(INTER_PRED + 4)? as usize }
            } else {
                0
            };
            let mut pu = NONE;
            let mut mvd = [[0i32; 2]; 2];
            let mut mvp = [false; 2];
            for l in 0..2 {
                if pred != 2 && pred != l {
                    continue;
                }
                let n = self.sh.num_ref[l];
                let mut r = 0;
                while r + 1 < n && (if r < 2 { s.bin(REF_IDX + r)? } else { s.byp()? }) {
                    r += 1;
                }
                pu.ref_idx[l] = r as i8;
                if !(l == 1 && self.sh.mvd_l1_zero && pred == 2) {
                    let g0 = [s.bin(MVD_GT0)?, s.bin(MVD_GT0)?];
                    let g1 = [g0[0] && s.bin(MVD_GT1)?, g0[1] && s.bin(MVD_GT1)?];
                    for c in 0..2 {
                        if g0[c] {
                            let mut v = 1i32;
                            if g1[c] {
                                let mut k = 1;
                                let mut a = 0i32;
                                while s.byp()? {
                                    a += 1 << k;
                                    k += 1;
                                    if k > 16 {
                                        return Err(bad("abs_mvd_minus2"));
                                    }
                                }
                                v = 2 + a + s.bits(k)? as i32;
                            }
                            mvd[l][c] = if s.byp()? { -v } else { v };
                        }
                    }
                }
                mvp[l] = s.bin(MVP)?;
            }
            for l in 0..2 {
                if pu.ref_idx[l] >= 0 {
                    let p = self.amvp(cu, x, y, w, h, part, l, pu.ref_idx[l] as usize, mvp[l]);
                    pu.mv[l] = [(p[0] as i32 + mvd[l][0]) as i16, (p[1] as i32 + mvd[l][1]) as i16];
                }
            }
            pu
        };
        let w4 = self.geo.w4;
        for by in y >> 2..(y + h) >> 2 {
            self.p.pu[by * w4 + (x >> 2)..by * w4 + ((x + w) >> 2)].fill(pu);
        }
        self.motion_compensate(x, y, w, h, &pu);
        Ok(merge)
    }

    /// Availability of a neighbouring prediction block (6.4.2): z-scan availability, the not yet decoded second
    /// NxN partition, and intra blocks.
    #[allow(clippy::too_many_arguments)]
    fn avail_pb(&self, cu: &Cu, x: usize, y: usize, w: usize, h: usize, part: usize, xn: isize, yn: isize) -> bool {
        let n = 1isize << cu.log2;
        let (xc, yc) = (cu.x as isize, cu.y as isize);
        let same_cb = xc <= xn && yc <= yn && xn < xc + n && yn < yc + n;
        let ok = if !same_cb {
            self.avail(x, y, xn, yn)
        } else {
            !((w as isize) << 1 == n
                && (h as isize) << 1 == n
                && part == 1
                && yc + h as isize <= yn
                && xc + w as isize > xn)
        };
        ok && self.p.flags[self.idx(xn as usize, yn as usize)] & INTRA == 0
    }

    #[allow(clippy::too_many_arguments)]
    fn merge(&self, cu: &Cu, xo: usize, yo: usize, wo: usize, ho: usize, parto: usize, idx: usize) -> Pu {
        let ml = self.pps.log2_merge_level;
        let n = 1usize << cu.log2;
        let (x, y, w, h, part) = if ml > 2 && n == 8 { (cu.x, cu.y, n, n, 0) } else { (xo, yo, wo, ho, parto) };
        let (xi, yi) = (x as isize, y as isize);
        let mer = |xn: isize, yn: isize| (xi >> ml) == (xn >> ml) && (yi >> ml) == (yn >> ml);
        let get = |xn: isize, yn: isize| -> Option<Cand> {
            if mer(xn, yn) || !self.avail_pb(cu, x, y, w, h, part, xn, yn) {
                None
            } else {
                Some(self.p.pu[self.idx(xn as usize, yn as usize)])
            }
        };
        let mut list: Vec<Cand> = Vec::with_capacity(5);
        let vertical_second = part == 1 && matches!(cu.part, PART_NX2N | PART_NLX2N | PART_NRX2N);
        let horizontal_second = part == 1 && matches!(cu.part, PART_2NXN | PART_2NXNU | PART_2NXND);
        // Pruning compares with the neighbour's motion whenever that neighbour is available, kept or not.
        let a1r = if vertical_second { None } else { get(xi - 1, yi + h as isize - 1) };
        let b1r = if horizontal_second { None } else { get(xi + w as isize - 1, yi - 1) };
        let b1 = b1r.filter(|b| Some(*b) != a1r);
        let b0 = get(xi + w as isize, yi - 1).filter(|b| Some(*b) != b1r);
        let a0 = get(xi - 1, yi + h as isize).filter(|a| Some(*a) != a1r);
        list.extend([a1r, b1, b0, a0].into_iter().flatten());
        if list.len() < 4 {
            if let Some(b2) = get(xi - 1, yi - 1).filter(|b| Some(*b) != a1r && Some(*b) != b1r) {
                list.push(b2);
            }
        }
        let max = self.sh.max_merge as usize;
        if idx >= list.len() {
            let mut col = NONE;
            if let Some(mv) = self.temporal(x, y, w, h, 0, 0) {
                col.ref_idx[0] = 0;
                col.mv[0] = mv;
            }
            if self.sh.slice_type == 0 {
                if let Some(mv) = self.temporal(x, y, w, h, 0, 1) {
                    col.ref_idx[1] = 0;
                    col.mv[1] = mv;
                }
            }
            if col.ref_idx != [-1, -1] && list.len() < max {
                list.push(col);
            }
        }
        if idx >= list.len() && self.sh.slice_type == 0 && list.len() > 1 && list.len() < max {
            const L0: [usize; 12] = [0, 1, 0, 2, 1, 2, 0, 3, 1, 3, 2, 3];
            const L1: [usize; 12] = [1, 0, 2, 0, 2, 1, 3, 0, 3, 1, 3, 2];
            let orig = list.len();
            for c in 0..orig * (orig - 1) {
                let (a, b) = (list[L0[c]], list[L1[c]]);
                if a.ref_idx[0] >= 0 && b.ref_idx[1] >= 0 {
                    let pa = self.lists[0][a.ref_idx[0] as usize].poc;
                    let pb = self.lists[1][b.ref_idx[1] as usize].poc;
                    if pa != pb || a.mv[0] != b.mv[1] {
                        list.push(Pu { mv: [a.mv[0], b.mv[1]], ref_idx: [a.ref_idx[0], b.ref_idx[1]] });
                    }
                }
                if list.len() == max {
                    break;
                }
            }
        }
        let num_ref =
            if self.sh.slice_type == 1 { self.sh.num_ref[0] } else { self.sh.num_ref[0].min(self.sh.num_ref[1]) };
        let mut zero = 0;
        while list.len() <= idx {
            let r = if zero < num_ref { zero as i8 } else { 0 };
            list.push(Pu { mv: [[0; 2]; 2], ref_idx: [r, if self.sh.slice_type == 1 { -1 } else { r }] });
            zero += 1;
        }
        let mut pu = list[idx];
        if pu.ref_idx[0] >= 0 && pu.ref_idx[1] >= 0 && wo + ho == 12 {
            pu.ref_idx[1] = -1;
            pu.mv[1] = [0, 0];
        }
        pu
    }

    /// Luma motion vector prediction (8.5.3.2.6 / 8.5.3.2.7).
    #[allow(clippy::too_many_arguments)]
    fn amvp(
        &self,
        cu: &Cu,
        x: usize,
        y: usize,
        w: usize,
        h: usize,
        part: usize,
        l: usize,
        r: usize,
        flag: bool,
    ) -> [i16; 2] {
        let target = &self.lists[l][r];
        let cur_poc = self.p.poc;
        let (xi, yi, wi, hi) = (x as isize, y as isize, w as isize, h as isize);
        let nb = |xn: isize, yn: isize| -> Option<Pu> {
            if self.avail_pb(cu, x, y, w, h, part, xn, yn) {
                Some(self.p.pu[self.idx(xn as usize, yn as usize)])
            } else {
                None
            }
        };
        // Same reference picture, either list.
        let same = |p: &Pu| -> Option<[i16; 2]> {
            for k in [l, 1 - l] {
                if p.ref_idx[k] >= 0 && self.lists[k][p.ref_idx[k] as usize].poc == target.poc {
                    return Some(p.mv[k]);
                }
            }
            None
        };
        // Any reference of the same long-term kind, scaled when both are short-term.
        let scaled = |p: &Pu| -> Option<[i16; 2]> {
            for k in [l, 1 - l] {
                if p.ref_idx[k] >= 0 {
                    let rp = &self.lists[k][p.ref_idx[k] as usize];
                    if rp.long == target.long {
                        return Some(if !rp.long && !target.long {
                            scale_mv(p.mv[k], cur_poc - rp.poc, cur_poc - target.poc)
                        } else {
                            p.mv[k]
                        });
                    }
                }
            }
            None
        };
        let a = [nb(xi - 1, yi + hi), nb(xi - 1, yi + hi - 1)];
        let is_scaled = a[0].is_some() || a[1].is_some();
        let mut mv_a = a.iter().flatten().find_map(same);
        if mv_a.is_none() {
            mv_a = a.iter().flatten().find_map(scaled);
        }
        let b = [nb(xi + wi, yi - 1), nb(xi + wi - 1, yi - 1), nb(xi - 1, yi - 1)];
        let mut mv_b = b.iter().flatten().find_map(same);
        if !is_scaled && mv_b.is_some() && mv_a.is_none() {
            mv_a = mv_b;
        }
        if !is_scaled {
            mv_b = b.iter().flatten().find_map(scaled);
        }
        let mut cands: [[i16; 2]; 2] = [[0; 2]; 2];
        let mut n = 0;
        if let Some(m) = mv_a {
            cands[n] = m;
            n += 1;
        }
        if let Some(m) = mv_b {
            if n == 0 || cands[0] != m {
                cands[n] = m;
                n += 1;
            }
        }
        if n < 2 && (flag || n == 0) {
            if let Some(m) = self.temporal(x, y, w, h, r, l) {
                cands[n] = m;
                n += 1;
            }
        }
        let _ = n;
        cands[flag as usize]
    }

    /// Temporal luma motion vector prediction (8.5.3.2.8) for reference `r` of list `l`.
    pub(super) fn temporal(&self, x: usize, y: usize, w: usize, h: usize, r: usize, l: usize) -> Option<[i16; 2]> {
        if !self.sh.tmvp {
            return None;
        }
        let col_list = if self.sh.slice_type == 0 && !self.sh.col_l0 { 1 } else { 0 };
        let col = self.lists[col_list].get(self.sh.col_ref)?;
        let target = self.lists[l].get(r)?;
        let at = |xc: usize, yc: usize| -> Option<[i16; 2]> {
            let m = &col.col[(yc >> 4) * col.col_w + (xc >> 4)];
            let k = if !m.used[0] {
                if !m.used[1] {
                    return None;
                }
                1
            } else if !m.used[1] {
                0
            } else if self.no_backward {
                l
            } else {
                self.sh.col_l0 as usize
            };
            if m.lt[k] != target.long {
                return None;
            }
            let mv = [m.mv[k][0] as i16, m.mv[k][1] as i16];
            let col_diff = col.poc - m.poc[k];
            let cur_diff = self.p.poc - target.poc;
            Some(if target.long || col_diff == cur_diff { mv } else { scale_mv(mv, col_diff, cur_diff) })
        };
        let (xb, yb) = (x + w, y + h);
        if (y >> self.geo.ctb_log2) == (yb >> self.geo.ctb_log2) && yb < self.geo.h && xb < self.geo.w {
            if let Some(mv) = at(xb, yb) {
                return Some(mv);
            }
        }
        at(x + w / 2, y + h / 2)
    }

    /// --- Motion compensation ---
    fn motion_compensate(&mut self, x: usize, y: usize, w: usize, h: usize, pu: &Pu) {
        let bd = self.sps.bit_depth;
        let weights =
            self.sh.weights.as_ref().filter(|_| self.pps.weighted[if self.sh.slice_type == 1 { 0 } else { 1 }]);
        let mut pred = [[Vec::new(), Vec::new()], [Vec::new(), Vec::new()], [Vec::new(), Vec::new()]];
        let mut tmp = std::mem::take(&mut self.tmp);
        #[allow(clippy::needless_range_loop)]
        for l in 0..2 {
            if pu.ref_idx[l] < 0 {
                continue;
            }
            let rp = &self.lists[l][pu.ref_idx[l] as usize];
            let mv = pu.mv[l];
            let (lw, lh) = (self.geo.w, self.geo.h);
            pred[0][l] = vec![0i16; w * h];
            interp::<8>(
                &rp.planes[0],
                lw,
                lh,
                x as isize + (mv[0] as isize >> 2),
                y as isize + (mv[1] as isize >> 2),
                w,
                h,
                (mv[0] & 3) as usize,
                (mv[1] & 3) as usize,
                bd,
                &mut tmp,
                &mut pred[0][l],
            );
            #[allow(clippy::needless_range_loop)]
            for c in 1..3 {
                pred[c][l] = vec![0i16; w * h / 4];
                interp::<4>(
                    &rp.planes[c],
                    lw / 2,
                    lh / 2,
                    (x / 2) as isize + (mv[0] as isize >> 3),
                    (y / 2) as isize + (mv[1] as isize >> 3),
                    w / 2,
                    h / 2,
                    (mv[0] & 7) as usize,
                    (mv[1] & 7) as usize,
                    bd,
                    &mut tmp,
                    &mut pred[c][l],
                );
            }
        }
        self.tmp = tmp;
        let max = (1i32 << bd) - 1;
        let shift1 = 14 - bd as i32;
        #[allow(clippy::needless_range_loop)]
        for c in 0..3 {
            let (cx, cy, cw, ch, stride) =
                if c == 0 { (x, y, w, h, self.geo.w) } else { (x / 2, y / 2, w / 2, h / 2, self.geo.w / 2) };
            let plane = &mut self.p.planes[c];
            let both = pu.ref_idx[0] >= 0 && pu.ref_idx[1] >= 0;
            let single = if pu.ref_idx[0] >= 0 { 0 } else { 1 };
            for j in 0..ch {
                for i in 0..cw {
                    let k = j * cw + i;
                    let v = match weights {
                        None if both => {
                            let shift2 = 15 - bd as i32;
                            (pred[c][0][k] as i32 + pred[c][1][k] as i32 + (1 << (shift2 - 1))) >> shift2
                        }
                        None => (pred[c][single][k] as i32 + (1 << (shift1 - 1))) >> shift1,
                        Some(wt) => {
                            let log2wd = wt.log2[(c > 0) as usize] as i32 + shift1;
                            if both {
                                let (w0, o0) = wt.lists[0][pu.ref_idx[0] as usize].w[c];
                                let (w1, o1) = wt.lists[1][pu.ref_idx[1] as usize].w[c];
                                (pred[c][0][k] as i32 * w0 + pred[c][1][k] as i32 * w1 + ((o0 + o1 + 1) << log2wd))
                                    >> (log2wd + 1)
                            } else {
                                let (w0, o0) = wt.lists[single][pu.ref_idx[single] as usize].w[c];
                                let p = pred[c][single][k] as i32;
                                if log2wd >= 1 { ((p * w0 + (1 << (log2wd - 1))) >> log2wd) + o0 } else { p * w0 + o0 }
                            }
                        }
                    };
                    plane[(cy + j) * stride + cx + i] = v.clamp(0, max) as u16;
                }
            }
        }
    }

    /// --- Intra prediction (8.4.4.2) ---
    /// Predicts the `1 << log2` square block of component `c` at (x, y) in that component's samples.
    pub(super) fn intra_predict(&mut self, x: usize, y: usize, log2: u32, c: usize, mode: u8) {
        let n = 1usize << log2;
        let sub = (c > 0) as usize;
        let stride = self.geo.w >> sub;
        let bd = if c == 0 { self.sps.bit_depth } else { self.sps.bit_depth_c };
        // Reference samples p[-1][2n-1] .. p[-1][-1] .. p[2n-1][-1] in one line (left column bottom-up, then top).
        let mut refs = [0i32; 4 * 64 + 1];
        let mut ok = [false; 4 * 64 + 1];
        let (xl, yl) = (x << sub, y << sub);
        let unit = 4 >> sub;
        let constrained = self.pps.constrained_intra;
        let avail = |dec: &Self, xs: isize, ys: isize| -> bool {
            let (xn, yn) = (xs << sub, ys << sub);
            dec.avail(xl, yl, xn, yn) && (!constrained || dec.p.flags[dec.idx(xn as usize, yn as usize)] & INTRA != 0)
        };
        let plane = &self.p.planes[c];
        let mut any = false;
        // Left column, from the bottom.
        for k in (0..2 * n).step_by(unit) {
            let ys = (y + 2 * n - 1 - k) as isize;
            if avail(self, x as isize - 1, ys) {
                any = true;
                for u in 0..unit {
                    let yy = y + 2 * n - 1 - k - u;
                    refs[k + u] = plane[yy * stride + x - 1] as i32;
                    ok[k + u] = true;
                }
            }
        }
        if avail(self, x as isize - 1, y as isize - 1) {
            any = true;
            refs[2 * n] = plane[(y - 1) * stride + x - 1] as i32;
            ok[2 * n] = true;
        }
        for k in (0..2 * n).step_by(unit) {
            if avail(self, (x + k) as isize, y as isize - 1) {
                any = true;
                for u in 0..unit {
                    refs[2 * n + 1 + k + u] = plane[(y - 1) * stride + x + k + u] as i32;
                    ok[2 * n + 1 + k + u] = true;
                }
            }
        }
        let total = 4 * n + 1;
        if !any {
            refs[..total].fill(1 << (bd - 1));
        } else {
            if !ok[0] {
                let first = (1..total).find(|&k| ok[k]).unwrap_or(0);
                refs[0] = refs[first];
            }
            for k in 1..total {
                if !ok[k] {
                    refs[k] = refs[k - 1];
                }
            }
        }
        // left[i] = p[-1][i - 1] (i = 0 is the corner), top[i] = p[i - 1][-1].
        let mut left = [0i32; 2 * 64 + 1];
        let mut top = [0i32; 2 * 64 + 1];
        for i in 0..=2 * n {
            left[i] = refs[2 * n - i];
            top[i] = refs[2 * n + i];
        }
        // Filtering of neighbouring samples (8.4.4.2.3), luma only in 4:2:0.
        if c == 0 && mode != 1 && n != 4 {
            let dist = (mode as i32 - 26).abs().min((mode as i32 - 10).abs());
            let thres = match n {
                8 => 7,
                16 => 1,
                _ => 0,
            };
            if dist > thres {
                let corner = left[0];
                let strong = self.sps.strong_smoothing
                    && n == 32
                    && (corner + top[2 * n] - 2 * top[n]).abs() < (1 << (bd - 5))
                    && (corner + left[2 * n] - 2 * left[n]).abs() < (1 << (bd - 5));
                let (mut fl, mut ft) = (left, top);
                if strong {
                    for i in 1..2 * n {
                        fl[i] = ((64 - i as i32) * corner + i as i32 * left[2 * n] + 32) >> 6;
                        ft[i] = ((64 - i as i32) * corner + i as i32 * top[2 * n] + 32) >> 6;
                    }
                } else {
                    fl[0] = (left[1] + 2 * corner + top[1] + 2) >> 2;
                    ft[0] = fl[0];
                    for i in 1..2 * n {
                        fl[i] = (left[i - 1] + 2 * left[i] + left[i + 1] + 2) >> 2;
                        ft[i] = (top[i - 1] + 2 * top[i] + top[i + 1] + 2) >> 2;
                    }
                }
                left = fl;
                top = ft;
            }
        }
        let max = (1i32 << bd) - 1;
        let edge = c == 0 && n < 32;
        let plane = &mut self.p.planes[c];
        let mut put = |i: usize, j: usize, v: i32| plane[(y + j) * stride + x + i] = v as u16;
        match mode {
            0 => {
                let sh = log2 + 1;
                for j in 0..n {
                    for i in 0..n {
                        let v = ((n - 1 - i) as i32 * left[j + 1]
                            + (i + 1) as i32 * top[n + 1]
                            + (n - 1 - j) as i32 * top[i + 1]
                            + (j + 1) as i32 * left[n + 1]
                            + n as i32)
                            >> sh;
                        put(i, j, v);
                    }
                }
            }
            1 => {
                let dc = ((1..=n).map(|i| top[i] + left[i]).sum::<i32>() + n as i32) >> (log2 + 1);
                for j in 0..n {
                    for i in 0..n {
                        put(i, j, dc);
                    }
                }
                if edge {
                    put(0, 0, (left[1] + 2 * dc + top[1] + 2) >> 2);
                    for i in 1..n {
                        put(i, 0, (top[i + 1] + 3 * dc + 2) >> 2);
                        put(0, i, (left[i + 1] + 3 * dc + 2) >> 2);
                    }
                }
            }
            _ => {
                let angle = INTRA_ANGLE[mode as usize - 2];
                let vertical = mode >= 18;
                // ref[k] for k = -n..=2n, stored at k + n.
                let mut rf = [0i32; 3 * 64 + 1];
                let (main, side) = if vertical { (&top, &left) } else { (&left, &top) };
                #[allow(clippy::manual_memcpy)]
                for k in 0..=n {
                    rf[k + n] = main[k];
                }
                if angle < 0 {
                    let inv = INV_ANGLE[mode as usize - 11];
                    let last = (n as i32 * angle) >> 5;
                    if last < -1 {
                        let mut k = last;
                        while k <= -1 {
                            rf[(k + n as i32) as usize] = side[((k * inv + 128) >> 8) as usize];
                            k += 1;
                        }
                    }
                } else {
                    #[allow(clippy::manual_memcpy)]
                    for k in n + 1..=2 * n {
                        rf[k + n] = main[k];
                    }
                }
                for j in 0..n {
                    let pos = (j as i32 + 1) * angle;
                    let (idx, fact) = (pos >> 5, pos & 31);
                    for i in 0..n {
                        let b = (i as i32 + idx + 1 + n as i32) as usize;
                        let v = if fact != 0 { ((32 - fact) * rf[b] + fact * rf[b + 1] + 16) >> 5 } else { rf[b] };
                        if vertical { put(i, j, v) } else { put(j, i, v) }
                    }
                }
                if edge && angle == 0 {
                    for k in 0..n {
                        let v = (main[1] + ((side[k + 1] - side[0]) >> 1)).clamp(0, max);
                        if vertical { put(0, k, v) } else { put(k, 0, v) }
                    }
                }
            }
        }
    }
}

/// Fractional sample interpolation of one block (8.5.3.3.3) with a `T`-tap filter: 14-bit intermediate samples.
#[allow(clippy::too_many_arguments)]
fn interp<const T: usize>(
    src: &[u16],
    sw: usize,
    sh: usize,
    x0: isize,
    y0: isize,
    w: usize,
    h: usize,
    fx: usize,
    fy: usize,
    bd: u32,
    tmp: &mut Vec<i32>,
    out: &mut [i16],
) {
    plumb_simd::run(|| interp_any::<T>(src, sw, sh, x0, y0, w, h, fx, fy, bd, tmp, out));
}

#[inline(always)]
/// Fractional sample interpolation of one block (8.5.3.3.3) with a `T`-tap filter: 14-bit intermediate samples.
#[allow(clippy::too_many_arguments)]
fn interp_any<const T: usize>(
    src: &[u16],
    sw: usize,
    sh: usize,
    x0: isize,
    y0: isize,
    w: usize,
    h: usize,
    fx: usize,
    fy: usize,
    bd: u32,
    tmp: &mut Vec<i32>,
    out: &mut [i16],
) {
    let half = (T / 2 - 1) as isize;
    let (bw, bh) = (w + T - 1, h + T - 1);
    if tmp.len() < bw * bh * 2 {
        tmp.resize(bw * bh * 2, 0);
    }
    let (block, rows) = tmp.split_at_mut(bw * bh);
    // Reference block with the picture edges extended (padding).
    for j in 0..bh {
        let yy = (y0 - half + j as isize).clamp(0, sh as isize - 1) as usize * sw;
        let line = &mut block[j * bw..][..bw];
        let left = x0 - half;
        if left >= 0 && left as usize + bw <= sw {
            line.iter_mut().zip(&src[yy + left as usize..][..bw]).for_each(|(b, &s)| *b = s as i32);
        } else {
            for (i, b) in line.iter_mut().enumerate() {
                *b = src[yy + (left + i as isize).clamp(0, sw as isize - 1) as usize] as i32;
            }
        }
    }
    let coef = |f: usize| -> [i32; T] {
        core::array::from_fn(|k| if T == 8 { LUMA_FILTER[f - 1][k] } else { CHROMA_FILTER[f - 1][k] })
    };
    let shift1 = bd - 8;
    let h0 = half as usize;
    match (fx, fy) {
        (0, 0) => {
            let s3 = 14 - bd;
            for (j, line) in out.chunks_mut(w).take(h).enumerate() {
                line.iter_mut().zip(&block[(j + h0) * bw + h0..][..w]).for_each(|(o, &v)| *o = (v << s3) as i16);
            }
        }
        (_, 0) => {
            let c = coef(fx);
            for (j, line) in out.chunks_mut(w).take(h).enumerate() {
                let taps: [&[i32]; T] = core::array::from_fn(|k| &block[(j + h0) * bw + k..][..w]);
                for (i, o) in line.iter_mut().enumerate() {
                    *o = (weigh(&c, &taps, i) >> shift1) as i16;
                }
            }
        }
        (0, _) => {
            let c = coef(fy);
            for (j, line) in out.chunks_mut(w).take(h).enumerate() {
                let taps: [&[i32]; T] = core::array::from_fn(|k| &block[(j + k) * bw + h0..][..w]);
                for (i, o) in line.iter_mut().enumerate() {
                    *o = (weigh(&c, &taps, i) >> shift1) as i16;
                }
            }
        }
        _ => {
            let (cx, cy) = (coef(fx), coef(fy));
            for (j, line) in rows.chunks_mut(w).take(bh).enumerate() {
                let taps: [&[i32]; T] = core::array::from_fn(|k| &block[j * bw + k..][..w]);
                for (i, o) in line.iter_mut().enumerate() {
                    *o = weigh(&cx, &taps, i) >> shift1;
                }
            }
            for (j, line) in out.chunks_mut(w).take(h).enumerate() {
                let taps: [&[i32]; T] = core::array::from_fn(|k| &rows[(j + k) * w..][..w]);
                for (i, o) in line.iter_mut().enumerate() {
                    *o = (weigh(&cy, &taps, i) >> 6) as i16;
                }
            }
        }
    }
}

/// The filtered sum at column `i` of `T` shifted rows.
#[inline(always)]
fn weigh<const T: usize>(c: &[i32; T], taps: &[&[i32]; T], i: usize) -> i32 {
    let mut sum = 0;
    for k in 0..T {
        sum += c[k] * taps[k][i];
    }
    sum
}
