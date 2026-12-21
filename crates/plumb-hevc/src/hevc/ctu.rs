//! Slice segment data: CTU, SAO, coding quadtree, coding unit, transform tree and residual syntax (7.3.8) with
//! the CABAC context selection of 9.3.4.2, dequantisation and inverse transforms (8.6).

use super::tables::*;
use super::*;
use crate::h264cabac::{CONTEXTS, Cabac};

pub(super) const PART_2NX2N: u8 = 0;
pub(super) const PART_2NXN: u8 = 1;
pub(super) const PART_NX2N: u8 = 2;
pub(super) const PART_NXN: u8 = 3;
pub(super) const PART_2NXNU: u8 = 4;
pub(super) const PART_2NXND: u8 = 5;
pub(super) const PART_NLX2N: u8 = 6;
pub(super) const PART_NRX2N: u8 = 7;

/// Entropy state carried from one slice segment to the next (dependent slices, wavefront rows).
#[derive(Default)]
pub(super) struct Carry {
    pub(super) ds: Option<[u8; CONTEXTS]>,
    pub(super) wpp: Option<[u8; CONTEXTS]>,
    pub(super) last_qp: i32,
}

/// The coding unit being decoded.
#[derive(Clone, Copy, Default)]
pub(super) struct Cu {
    pub(super) x: usize,
    pub(super) y: usize,
    pub(super) log2: u32,
    pub(super) intra: bool,
    pub(super) part: u8,
    pub(super) bypass: bool,
    pub(super) chroma_mode: u8,
    pub(super) max_depth: u32,
    pub(super) depth: u8,
}

pub(super) struct SliceDec<'a> {
    pub(super) p: &'a mut Cur,
    pub(super) sps: &'a Sps,
    pub(super) pps: &'a Pps,
    pub(super) geo: &'a Geo,
    pub(super) sh: &'a SliceHeader,
    pub(super) lists: &'a [Vec<RefEntry>; 2],
    pub(super) slice_idx: u16,
    pub(super) slice_addr: usize,
    pub(super) ctb_ts: usize,
    /// No reference picture follows the current one in output order (NoBackwardPredFlag).
    pub(super) no_backward: bool,
    qp_y: i32,
    last_qp: i32,
    qp_pred: i32,
    qg_new: bool,
    qg: (usize, usize),
    delta_coded: bool,
    delta: i32,
    coef: Vec<i32>,
    pub(super) tmp: Vec<i32>,
}

/// Inverse transform helpers on a whole block of `1 << log2` squared coefficients, raster order.
fn inverse_transform(coef: &mut [i32], tmp: &mut [i32], log2: u32, dst: bool, bd: u32) {
    let n = 1usize << log2;
    let (mut max_x, mut max_y) = (0, 0);
    for y in 0..n {
        for x in 0..n {
            if coef[y * n + x] != 0 {
                max_x = max_x.max(x);
                max_y = max_y.max(y);
            }
        }
    }
    let step = 5 - log2;
    let basis = |j: usize, i: usize| -> i32 { if dst { DST[j][i] } else { DCT[j << step][i] as i32 } };
    // Columns, then rows (8.6.4.2).
    for x in 0..=max_x {
        for y in 0..n {
            let mut e = 0i32;
            for j in 0..=max_y {
                e += basis(j, y) * coef[j * n + x];
            }
            tmp[y * n + x] = ((e + 64) >> 7).clamp(-32768, 32767);
        }
    }
    let shift = 20 - bd;
    let round = 1 << (shift - 1);
    for y in 0..n {
        for x in 0..n {
            let mut r = 0i32;
            for j in 0..=max_x {
                r += basis(j, x) * tmp[y * n + j];
            }
            coef[y * n + x] = (r + round) >> shift;
        }
    }
}

impl<'a> SliceDec<'a> {
    #[allow(clippy::too_many_arguments)]
    pub(super) fn new(
        p: &'a mut Cur,
        sps: &'a Sps,
        pps: &'a Pps,
        geo: &'a Geo,
        sh: &'a SliceHeader,
        lists: &'a [Vec<RefEntry>; 2],
        slice_idx: u16,
        slice_addr: usize,
    ) -> Self {
        let poc = p.poc;
        let no_backward = lists.iter().flatten().all(|e| e.poc <= poc);
        Self {
            p,
            sps,
            pps,
            geo,
            sh,
            lists,
            slice_idx,
            slice_addr,
            ctb_ts: 0,
            no_backward,
            qp_y: sh.qp,
            last_qp: sh.qp,
            qp_pred: sh.qp,
            qg_new: false,
            qg: (0, 0),
            delta_coded: false,
            delta: 0,
            coef: vec![0; 32 * 32],
            tmp: vec![0; 80 * 80],
        }
    }

    fn init_type(&self) -> usize {
        match self.sh.slice_type {
            2 => 0,
            1 => 1 + self.sh.cabac_init as usize,
            _ => 2 - self.sh.cabac_init as usize,
        }
    }

    /// Decodes the CTUs of the slice segment (7.3.8.1). `ds` holds the contexts at the end of the previous slice
    /// segment and receives those at the end of this one.
    pub(super) fn decode(mut self, mut r: Rbsp, carry: &mut Carry) -> Result<()> {
        let geo = self.geo;
        let init = &INIT[self.init_type()];
        let mut c = Cabac::hevc(&mut r, self.sh.qp, init)?;
        let mut ts = geo.rs2ts[self.sh.address] as usize;
        let ctb = 1usize << geo.ctb_log2;
        let mut first = true;
        loop {
            let rs = geo.ts2rs[ts] as usize;
            let (x0, y0) = ((rs % geo.wc) << geo.ctb_log2, (rs / geo.wc) << geo.ctb_log2);
            let tile_start = ts == 0 || geo.tile[ts] != geo.tile[ts - 1];
            let row_start =
                self.pps.wpp && (rs.is_multiple_of(geo.wc) || geo.tile[ts] != geo.tile[geo.rs2ts[rs - 1] as usize]);
            self.ctb_ts = ts;
            self.p.ctb_slice[rs] = self.slice_idx;
            if tile_start {
                if !first {
                    c = Cabac::hevc(&mut r, self.sh.qp, init)?;
                }
                self.last_qp = self.sh.qp;
            } else if row_start {
                if !first {
                    c = Cabac::hevc(&mut r, self.sh.qp, init)?;
                }
                // Contexts from the second CTB of the row above, when that CTB is available.
                if self.avail(x0, y0, (x0 + ctb) as isize, y0 as isize - ctb as isize) {
                    if let Some(s) = carry.wpp {
                        c.set_contexts(s);
                    }
                }
                self.last_qp = self.sh.qp;
            } else if first && self.sh.dependent {
                if let Some(s) = carry.ds {
                    c.set_contexts(s);
                }
                self.last_qp = carry.last_qp;
            }
            if first && !self.sh.dependent {
                self.last_qp = self.sh.qp;
            }
            first = false;
            let mut sx = Sx { c: &mut c, r: &mut r };
            self.ctu(&mut sx, x0, y0, rs)?;
            let end = sx.c.terminate(sx.r)?;
            if self.pps.wpp && (rs % geo.wc == 1 || (rs > 1 && geo.tile[ts] != geo.tile[geo.rs2ts[rs - 2] as usize])) {
                carry.wpp = Some(c.contexts());
            }
            ts += 1;
            if end {
                if self.pps.dependent_slices {
                    carry.ds = Some(c.contexts());
                    carry.last_qp = self.last_qp;
                }
                return Ok(());
            }
            if ts >= geo.rs2ts.len() {
                return Err(bad("slice runs past the picture"));
            }
            let nrs = geo.ts2rs[ts] as usize;
            if geo.tile[ts] != geo.tile[ts - 1]
                || (self.pps.wpp
                    && (nrs.is_multiple_of(geo.wc) || geo.tile[ts] != geo.tile[geo.rs2ts[nrs - 1] as usize]))
            {
                if !c.terminate(&mut r)? {
                    return Err(bad("end_of_subset_one_bit"));
                }
                r.align();
            }
        }
    }

    /// Availability of a neighbouring luma location in z-scan order (6.4.1).
    pub(super) fn avail(&self, xc: usize, yc: usize, xn: isize, yn: isize) -> bool {
        let geo = self.geo;
        if xn < 0 || yn < 0 || xn as usize >= geo.w || yn as usize >= geo.h {
            return false;
        }
        let (xn, yn) = (xn as usize, yn as usize);
        if geo.zs[(yn >> 2) * geo.w4 + (xn >> 2)] > geo.zs[(yc >> 2) * geo.w4 + (xc >> 2)] {
            return false;
        }
        let rs = (yn >> geo.ctb_log2) * geo.wc + (xn >> geo.ctb_log2);
        let s = self.p.ctb_slice[rs];
        s != u16::MAX
            && self.p.slices[s as usize].addr == self.slice_addr
            && geo.tile[geo.rs2ts[rs] as usize] == geo.tile[self.ctb_ts]
    }

    #[inline]
    pub(super) fn idx(&self, x: usize, y: usize) -> usize {
        (y >> 2) * self.geo.w4 + (x >> 2)
    }

    /// Sets a per-4x4 value over a luma rectangle.
    fn fill<T: Copy>(v: &mut [T], w4: usize, x: usize, y: usize, w: usize, h: usize, val: T) {
        for by in y >> 2..(y + h) >> 2 {
            v[by * w4 + (x >> 2)..by * w4 + ((x + w) >> 2)].fill(val);
        }
    }

    fn ctu(&mut self, s: &mut Sx, x0: usize, y0: usize, rs: usize) -> Result<()> {
        if self.sh.sao[0] || self.sh.sao[1] {
            self.sao_syntax(s, x0 >> self.geo.ctb_log2, y0 >> self.geo.ctb_log2, rs)?;
        }
        self.quadtree(s, x0, y0, self.geo.ctb_log2, 0)
    }

    fn sao_syntax(&mut self, s: &mut Sx, rx: usize, ry: usize, rs: usize) -> Result<()> {
        let geo = self.geo;
        let tile = geo.tile[self.ctb_ts];
        if rx > 0 && rs > self.slice_addr && geo.tile[geo.rs2ts[rs - 1] as usize] == tile && s.bin(SAO_MERGE)? {
            self.p.sao[rs] = self.p.sao[rs - 1];
            return Ok(());
        }
        if ry > 0
            && rs >= self.slice_addr + geo.wc
            && geo.tile[geo.rs2ts[rs - geo.wc] as usize] == tile
            && s.bin(SAO_MERGE)?
        {
            self.p.sao[rs] = self.p.sao[rs - geo.wc];
            return Ok(());
        }
        let mut sao = Sao::default();
        let max = (1 << (self.sps.bit_depth.min(10) - 5)) - 1;
        for c in 0..3 {
            if !self.sh.sao[(c > 0) as usize] {
                continue;
            }
            sao.kind[c] = if c == 2 {
                sao.kind[1]
            } else if s.bin(SAO_TYPE)? {
                if s.byp()? { 2 } else { 1 }
            } else {
                0
            };
            if sao.kind[c] == 0 {
                continue;
            }
            let mut abs = [0i16; 4];
            for a in abs.iter_mut() {
                let mut v = 0;
                while v < max && s.byp()? {
                    v += 1;
                }
                *a = v as i16;
            }
            if sao.kind[c] == 1 {
                for a in abs.iter_mut() {
                    if *a != 0 && s.byp()? {
                        *a = -*a;
                    }
                }
                sao.class[c] = s.bits(5)? as u8;
                sao.off[c] = abs;
            } else {
                sao.off[c] = [abs[0], abs[1], -abs[2], -abs[3]];
                sao.class[c] = if c == 2 { sao.class[1] } else { s.bits(2)? as u8 };
            }
        }
        self.p.sao[rs] = sao;
        Ok(())
    }

    fn quadtree(&mut self, s: &mut Sx, x0: usize, y0: usize, log2: u32, depth: u8) -> Result<()> {
        let size = 1usize << log2;
        let (w, h) = (self.geo.w, self.geo.h);
        let split = if x0 + size <= w && y0 + size <= h && log2 > self.sps.log2_min_cb {
            let d = |dec: &Self, xn: isize, yn: isize| {
                dec.avail(x0, y0, xn, yn) && dec.p.depth[dec.idx(xn as usize, yn as usize)] > depth
            };
            let inc = d(self, x0 as isize - 1, y0 as isize) as usize + d(self, x0 as isize, y0 as isize - 1) as usize;
            s.bin(SPLIT_CU + inc)?
        } else {
            log2 > self.sps.log2_min_cb
        };
        if log2 + self.pps.qp_delta_depth.unwrap_or(0) >= self.geo.ctb_log2 {
            self.qg_new = true;
            self.qg = (x0, y0);
            self.delta_coded = false;
            self.delta = 0;
        }
        if split {
            let half = size / 2;
            self.quadtree(s, x0, y0, log2 - 1, depth + 1)?;
            if x0 + half < w {
                self.quadtree(s, x0 + half, y0, log2 - 1, depth + 1)?;
            }
            if y0 + half < h {
                self.quadtree(s, x0, y0 + half, log2 - 1, depth + 1)?;
            }
            if x0 + half < w && y0 + half < h {
                self.quadtree(s, x0 + half, y0 + half, log2 - 1, depth + 1)?;
            }
            Ok(())
        } else {
            self.coding_unit(s, x0, y0, log2, depth)
        }
    }

    /// QpY of a coding unit from qPY_PRED and CuQpDeltaVal (8.6.1).
    fn qp_from(&self, delta: i32) -> i32 {
        let off = 6 * (self.sps.bit_depth as i32 - 8);
        (self.qp_pred + delta + 52 + 2 * off).rem_euclid(52 + off) - off
    }

    /// qPY_PRED of the quantization group starting at `self.qg`.
    fn predict_qp(&self) -> i32 {
        let (xq, yq) = self.qg;
        let prev = self.last_qp;
        let ctb_mask = !((1usize << self.geo.ctb_log2) - 1);
        let same_ctb = |x: usize, y: usize| (x & ctb_mask) == (xq & ctb_mask) && (y & ctb_mask) == (yq & ctb_mask);
        let a = if xq > 0 && self.avail(xq, yq, xq as isize - 1, yq as isize) && same_ctb(xq - 1, yq) {
            self.p.qp[self.idx(xq - 1, yq)] as i32
        } else {
            prev
        };
        let b = if yq > 0 && self.avail(xq, yq, xq as isize, yq as isize - 1) && same_ctb(xq, yq - 1) {
            self.p.qp[self.idx(xq, yq - 1)] as i32
        } else {
            prev
        };
        (a + b + 1) >> 1
    }

    fn coding_unit(&mut self, s: &mut Sx, x0: usize, y0: usize, log2: u32, depth: u8) -> Result<()> {
        let n = 1usize << log2;
        let w4 = self.geo.w4;
        if self.qg_new {
            self.qg_new = false;
            self.qp_pred = self.predict_qp();
        }
        self.qp_y = self.qp_from(self.delta);
        let mut cu = Cu { x: x0, y: y0, log2, depth, ..Default::default() };
        cu.bypass = self.pps.bypass && s.bin(BYPASS)?;
        Self::fill(&mut self.p.depth, w4, x0, y0, n, n, depth);
        let mut skip = false;
        if self.sh.slice_type != 2 {
            let f = |dec: &Self, xn: isize, yn: isize| {
                dec.avail(x0, y0, xn, yn) && dec.p.flags[dec.idx(xn as usize, yn as usize)] & SKIP != 0
            };
            let inc = f(self, x0 as isize - 1, y0 as isize) as usize + f(self, x0 as isize, y0 as isize - 1) as usize;
            skip = s.bin(CU_SKIP + inc)?;
        }
        let mut no_filter = cu.bypass;
        let mut residual = true;
        if skip {
            Self::fill(&mut self.p.flags, w4, x0, y0, n, n, SKIP | if cu.bypass { NO_FILTER } else { 0 });
            self.prediction_unit(s, &cu, x0, y0, n, n, 0, true)?;
            residual = false;
        } else {
            cu.intra = self.sh.slice_type == 2 || s.bin(PRED_MODE)?;
            cu.part =
                if !cu.intra || log2 == self.sps.log2_min_cb { self.part_mode(s, cu.intra, log2)? } else { PART_2NX2N };
            let mut pcm = false;
            if cu.intra {
                Self::fill(&mut self.p.flags, w4, x0, y0, n, n, INTRA | if cu.bypass { NO_FILTER } else { 0 });
                if let Some(pc) = &self.sps.pcm {
                    if cu.part == PART_2NX2N && (pc.log2_min..=pc.log2_max).contains(&log2) {
                        pcm = s.c.terminate(s.r)?;
                    }
                }
                if pcm {
                    self.pcm_sample(s, x0, y0, log2)?;
                    no_filter |= self.sps.pcm.as_ref().is_some_and(|p| p.no_filter);
                    if no_filter {
                        Self::fill(&mut self.p.flags, w4, x0, y0, n, n, INTRA | NO_FILTER);
                    }
                    residual = false;
                } else {
                    self.intra_modes(s, &mut cu)?;
                }
            } else {
                if cu.bypass {
                    Self::fill(&mut self.p.flags, w4, x0, y0, n, n, NO_FILTER);
                }
                let (h2, q) = (n / 2, n / 4);
                let parts: &[(usize, usize, usize, usize)] = match cu.part {
                    PART_2NX2N => &[(0, 0, n, n)],
                    PART_2NXN => &[(0, 0, n, h2), (0, h2, n, h2)],
                    PART_NX2N => &[(0, 0, h2, n), (h2, 0, h2, n)],
                    PART_2NXNU => &[(0, 0, n, q), (0, q, n, n - q)],
                    PART_2NXND => &[(0, 0, n, n - q), (0, n - q, n, q)],
                    PART_NLX2N => &[(0, 0, q, n), (q, 0, n - q, n)],
                    PART_NRX2N => &[(0, 0, n - q, n), (n - q, 0, q, n)],
                    _ => &[(0, 0, h2, h2), (h2, 0, h2, h2), (0, h2, h2, h2), (h2, h2, h2, h2)],
                };
                let mut merge0 = false;
                for (i, &(px, py, pw, ph)) in parts.iter().enumerate() {
                    let m = self.prediction_unit(s, &cu, x0 + px, y0 + py, pw, ph, i, false)?;
                    if i == 0 {
                        merge0 = m;
                    }
                }
                residual = (cu.part == PART_2NX2N && merge0) || s.bin(ROOT_CBF)?;
            }
        }
        if residual {
            let intra_split = cu.intra && cu.part == PART_NXN;
            cu.max_depth = if cu.intra { self.sps.depth_intra + intra_split as u32 } else { self.sps.depth_inter };
            self.transform_tree(s, &cu, x0, y0, x0, y0, log2, 0, 0, [true, true])?;
        } else if !self.sh.deblock_disabled {
            // The coding block is one transform block without coefficients.
            self.tu_edges(&cu, x0, y0, n);
        }
        if !self.sh.deblock_disabled && !cu.intra {
            self.pu_edges(&cu);
        }
        Self::fill(&mut self.p.qp, w4, x0, y0, n, n, self.qp_y as i8);
        self.last_qp = self.qp_y;
        Ok(())
    }

    fn part_mode(&mut self, s: &mut Sx, intra: bool, log2: u32) -> Result<u8> {
        if s.bin(PART_MODE)? {
            return Ok(PART_2NX2N);
        }
        if intra {
            return Ok(PART_NXN);
        }
        if log2 == self.sps.log2_min_cb {
            if s.bin(PART_MODE + 1)? {
                return Ok(PART_2NXN);
            }
            if log2 == 3 {
                return Ok(PART_NX2N);
            }
            return Ok(if s.bin(PART_MODE + 2)? { PART_NX2N } else { PART_NXN });
        }
        let horizontal = s.bin(PART_MODE + 1)?;
        if !self.sps.amp {
            return Ok(if horizontal { PART_2NXN } else { PART_NX2N });
        }
        Ok(match (horizontal, s.bin(PART_MODE + 3)?) {
            (true, true) => PART_2NXN,
            (false, true) => PART_NX2N,
            (true, false) => {
                if s.byp()? {
                    PART_2NXND
                } else {
                    PART_2NXNU
                }
            }
            (false, false) => {
                if s.byp()? {
                    PART_NRX2N
                } else {
                    PART_NLX2N
                }
            }
        })
    }

    fn pcm_sample(&mut self, s: &mut Sx, x0: usize, y0: usize, log2: u32) -> Result<()> {
        let pcm = self.sps.pcm.as_ref().ok_or_else(|| bad("PCM"))?;
        s.r.align();
        let n = 1usize << log2;
        let w = self.geo.w;
        let shift = [self.sps.bit_depth - pcm.bits[0], self.sps.bit_depth_c - pcm.bits[1]];
        for y in 0..n {
            for x in 0..n {
                self.p.planes[0][(y0 + y) * w + x0 + x] = (s.r.bits(pcm.bits[0])? << shift[0]) as u16;
            }
        }
        for c in 1..3 {
            for y in 0..n / 2 {
                for x in 0..n / 2 {
                    self.p.planes[c][(y0 / 2 + y) * (w / 2) + x0 / 2 + x] = (s.r.bits(pcm.bits[1])? << shift[1]) as u16;
                }
            }
        }
        s.c.start(s.r)?;
        Ok(())
    }

    /// prev_intra_luma_pred_flag, mpm_idx, rem_intra_luma_pred_mode and intra_chroma_pred_mode, with the luma
    /// mode derivation of 8.4.2.
    fn intra_modes(&mut self, s: &mut Sx, cu: &mut Cu) -> Result<()> {
        let n = 1usize << cu.log2;
        let parts = if cu.part == PART_NXN { 4 } else { 1 };
        let pb = if parts == 4 { n / 2 } else { n };
        let mut prev = [false; 4];
        for p in prev.iter_mut().take(parts) {
            *p = s.bin(PREV_INTRA)?;
        }
        for (i, &flag) in prev.iter().enumerate().take(parts) {
            let (x, y) = (cu.x + (i & 1) * pb, cu.y + (i >> 1) * pb);
            let cand = |dec: &Self, xn: isize, yn: isize, above: bool| -> u8 {
                if !dec.avail(x, y, xn, yn) || (above && (yn as usize) < ((y >> dec.geo.ctb_log2) << dec.geo.ctb_log2))
                {
                    1
                } else {
                    dec.p.ipm[dec.idx(xn as usize, yn as usize)]
                }
            };
            let a = cand(self, x as isize - 1, y as isize, false);
            let b = cand(self, x as isize, y as isize - 1, true);
            let mut list = if a == b {
                if a < 2 { [0, 1, 26] } else { [a, 2 + ((a + 29) % 32), 2 + ((a - 2 + 1) % 32)] }
            } else {
                [
                    a,
                    b,
                    if a != 0 && b != 0 {
                        0
                    } else if a != 1 && b != 1 {
                        1
                    } else {
                        26
                    },
                ]
            };
            let mode = if flag {
                let idx = if !s.byp()? {
                    0
                } else if !s.byp()? {
                    1
                } else {
                    2
                };
                list[idx]
            } else {
                list.sort_unstable();
                let mut m = s.bits(5)? as u8;
                for &l in &list {
                    if m >= l {
                        m += 1;
                    }
                }
                m
            };
            Self::fill(&mut self.p.ipm, self.geo.w4, x, y, pb, pb, mode);
        }
        let idc = if !s.bin(CHROMA_MODE)? { 4 } else { s.bits(2)? as u8 };
        let luma = self.p.ipm[self.idx(cu.x, cu.y)];
        cu.chroma_mode = match idc {
            4 => luma,
            _ => {
                let m = [0u8, 26, 10, 1][idc as usize];
                if m == luma { 34 } else { m }
            }
        };
        Ok(())
    }

    #[allow(clippy::too_many_arguments)]
    fn transform_tree(
        &mut self,
        s: &mut Sx,
        cu: &Cu,
        x0: usize,
        y0: usize,
        xb: usize,
        yb: usize,
        log2: u32,
        depth: u32,
        blk: usize,
        parent: [bool; 2],
    ) -> Result<()> {
        let intra_split = cu.intra && cu.part == PART_NXN;
        let split = if log2 <= self.sps.log2_max_tb
            && log2 > self.sps.log2_min_tb
            && depth < cu.max_depth
            && !(intra_split && depth == 0)
        {
            s.bin(SPLIT_TU + 5 - log2 as usize)?
        } else {
            let inter_split = self.sps.depth_inter == 0 && !cu.intra && cu.part != PART_2NX2N && depth == 0;
            log2 > self.sps.log2_max_tb || (intra_split && depth == 0) || inter_split
        };
        let mut cbf = [false; 2];
        if log2 > 2 {
            for (c, f) in cbf.iter_mut().enumerate() {
                if depth == 0 || parent[c] {
                    *f = s.bin(CBF_CHROMA + depth as usize)?;
                }
            }
        }
        if split {
            let h = 1usize << (log2 - 1);
            for i in 0..4 {
                self.transform_tree(s, cu, x0 + (i & 1) * h, y0 + (i >> 1) * h, x0, y0, log2 - 1, depth + 1, i, cbf)?;
            }
            return Ok(());
        }
        let cbf_luma =
            if cu.intra || depth != 0 || cbf[0] || cbf[1] { s.bin(CBF_LUMA + (depth == 0) as usize)? } else { true };
        // A 4x4 luma block carries the chroma of its 8x8 parent (coded with the fourth block).
        let cbf_c = if log2 == 2 { parent } else { cbf };
        if (cbf_luma || cbf_c[0] || cbf_c[1]) && self.pps.qp_delta_depth.is_some() && !self.delta_coded {
            let mut v = 0;
            while v < 5 && s.bin(QP_DELTA + (v > 0) as usize)? {
                v += 1;
            }
            if v == 5 {
                let mut k = 0;
                while s.byp()? {
                    v += 1 << k;
                    k += 1;
                    if k > 16 {
                        return Err(bad("cu_qp_delta_abs"));
                    }
                }
                v += s.bits(k)? as i32;
            }
            if v > 0 && s.byp()? {
                v = -v;
            }
            let off = 3 * (self.sps.bit_depth as i32 - 8);
            if !(-(26 + off)..=25 + off).contains(&v) {
                return Err(bad("CuQpDeltaVal"));
            }
            self.delta_coded = true;
            self.delta = v;
            self.qp_y = self.qp_from(v);
        }
        let n = 1usize << log2;
        let w4 = self.geo.w4;
        if cu.intra {
            let mode = self.p.ipm[self.idx(x0, y0)];
            self.intra_predict(x0, y0, log2, 0, mode);
        }
        if cbf_luma {
            self.residual(s, cu, x0, y0, log2, 0)?;
            for by in y0 >> 2..(y0 + n) >> 2 {
                for f in &mut self.p.flags[by * w4 + (x0 >> 2)..by * w4 + ((x0 + n) >> 2)] {
                    *f |= CODED;
                }
            }
        }
        if !self.sh.deblock_disabled {
            self.tu_edges(cu, x0, y0, n);
        }
        if log2 > 2 || blk == 3 {
            let (xc, yc, lc) = if log2 > 2 { (x0, y0, log2 - 1) } else { (xb, yb, 2) };
            for c in 1..3 {
                if cu.intra {
                    self.intra_predict(xc / 2, yc / 2, lc, c, cu.chroma_mode);
                }
                if cbf_c[c - 1] {
                    self.residual(s, cu, xc, yc, lc, c)?;
                }
            }
        }
        Ok(())
    }

    /// residual_coding (7.3.8.11) of the block at luma location (x0, y0), then scaling, transform and
    /// reconstruction into the picture.
    fn residual(&mut self, s: &mut Sx, cu: &Cu, x0: usize, y0: usize, log2: u32, c: usize) -> Result<()> {
        let n = 1usize << log2;
        let mut coef = std::mem::take(&mut self.coef);
        coef[..n * n].fill(0);
        let tskip = self.pps.transform_skip && !cu.bypass && log2 == 2 && s.bin(TSKIP + (c > 0) as usize)?;
        let pred_mode = if c == 0 { self.p.ipm[self.idx(x0, y0)] } else { cu.chroma_mode };
        let scan = if cu.intra && (log2 == 2 || (log2 == 3 && c == 0)) {
            match pred_mode {
                6..=14 => 2,
                22..=30 => 1,
                _ => 0,
            }
        } else {
            0
        };
        let (off, shift) = if c == 0 {
            (3 * (log2 as usize - 2) + ((log2 as usize - 1) >> 2), (log2 as usize + 1) >> 2)
        } else {
            (15, log2 as usize - 2)
        };
        let max = (log2 as usize) * 2 - 1;
        let mut px = 0;
        while px < max && s.bin(LAST_X + off + (px >> shift))? {
            px += 1;
        }
        let mut py = 0;
        while py < max && s.bin(LAST_Y + off + (py >> shift))? {
            py += 1;
        }
        let suffix = |s: &mut Sx, p: usize| -> Result<usize> {
            Ok(if p > 3 {
                let nb = (p >> 1) - 1;
                (1 << nb) * (2 + (p & 1)) + s.bits(nb as u32)? as usize
            } else {
                p
            })
        };
        let mut lx = suffix(s, px)?;
        let mut ly = suffix(s, py)?;
        if scan == 2 {
            std::mem::swap(&mut lx, &mut ly);
        }
        if lx >= n || ly >= n {
            return Err(bad("last significant coefficient"));
        }
        let sb_log2 = log2 as usize - 2;
        let sbs = 1usize << sb_log2;
        let pos = |scan: usize, l: usize, i: usize| -> (usize, usize) {
            let size = 1usize << l;
            match scan {
                0 => match l {
                    0 => (0, 0),
                    1 => (DIAG2[i].0 as usize, DIAG2[i].1 as usize),
                    2 => (DIAG4[i].0 as usize, DIAG4[i].1 as usize),
                    _ => (DIAG8[i].0 as usize, DIAG8[i].1 as usize),
                },
                1 => (i & (size - 1), i >> l),
                _ => (i >> l, i & (size - 1)),
            }
        };
        let last_sb = (0..sbs * sbs).find(|&i| pos(scan, sb_log2, i) == (lx >> 2, ly >> 2)).unwrap_or(0);
        let last_pos = (0..16).find(|&i| pos(scan, 2, i) == (lx & 3, ly & 3)).unwrap_or(0);
        let mut csbf = [false; 64];
        let mut greater1_ctx = 1usize;
        let chroma = c > 0;
        let sign_hiding = self.pps.sign_hiding && !cu.bypass;
        for i in (0..=last_sb).rev() {
            let (xs, ys) = pos(scan, sb_log2, i);
            let right = xs + 1 < sbs && csbf[ys * 8 + xs + 1];
            let below = ys + 1 < sbs && csbf[(ys + 1) * 8 + xs];
            let mut infer_dc = false;
            let coded = if i < last_sb && i > 0 {
                infer_dc = true;
                s.bin(CSBF + (right || below) as usize + if chroma { 2 } else { 0 })?
            } else {
                true
            };
            csbf[ys * 8 + xs] = coded;
            let mut sig = [0u8; 16];
            let mut nsig = 0;
            let start = if i == last_sb {
                sig[0] = last_pos as u8;
                nsig = 1;
                last_pos as isize - 1
            } else {
                15
            };
            if coded {
                let prev = right as usize | (below as usize) << 1;
                let mut k = start;
                while k >= 0 {
                    let nk = k as usize;
                    let (xp, yp) = pos(scan, 2, nk);
                    let (xc, yc) = (xs * 4 + xp, ys * 4 + yp);
                    if nk > 0 || !infer_dc {
                        let ctx = if log2 == 2 {
                            CTX_IDX_MAP[(yc << 2) + xc] as usize
                        } else if xc + yc == 0 {
                            0
                        } else {
                            let mut sc = match prev {
                                0 => match xp + yp {
                                    0 => 2,
                                    1 | 2 => 1,
                                    _ => 0,
                                },
                                1 => match yp {
                                    0 => 2,
                                    1 => 1,
                                    _ => 0,
                                },
                                2 => match xp {
                                    0 => 2,
                                    1 => 1,
                                    _ => 0,
                                },
                                _ => 2,
                            };
                            if !chroma {
                                if xs + ys > 0 {
                                    sc += 3;
                                }
                                sc += if log2 == 3 { if scan == 0 { 9 } else { 15 } } else { 21 };
                            } else {
                                sc += if log2 == 3 { 9 } else { 12 };
                            }
                            sc
                        };
                        if s.bin(SIG + ctx + if chroma { 27 } else { 0 })? {
                            sig[nsig] = nk as u8;
                            nsig += 1;
                            infer_dc = false;
                        }
                    } else {
                        sig[nsig] = 0;
                        nsig += 1;
                    }
                    k -= 1;
                }
            }
            if nsig == 0 {
                continue;
            }
            let mut ctx_set = if i == 0 || chroma { 0 } else { 2 };
            if i != last_sb && greater1_ctx == 0 {
                ctx_set += 1;
            }
            greater1_ctx = 1;
            let mut gt1 = [false; 16];
            let mut first_gt1 = None;
            for (k, g) in gt1.iter_mut().enumerate().take(nsig.min(8)) {
                let f = s.bin(GT1 + ctx_set * 4 + greater1_ctx + if chroma { 16 } else { 0 })?;
                *g = f;
                if f {
                    greater1_ctx = 0;
                    if first_gt1.is_none() {
                        first_gt1 = Some(k);
                    }
                } else if greater1_ctx > 0 && greater1_ctx < 3 {
                    greater1_ctx += 1;
                }
            }
            let gt2 = first_gt1.is_some() && s.bin(GT2 + ctx_set + if chroma { 4 } else { 0 })?;
            let hidden = sign_hiding && sig[0] as i32 - sig[nsig - 1] as i32 > 3;
            let nsigns = if hidden { nsig - 1 } else { nsig };
            let signs = s.bits(nsigns as u32)?;
            let mut rice = 0u32;
            let mut sum = 0i32;
            for k in 0..nsig {
                let base = 1 + gt1[k] as i32 + (first_gt1 == Some(k) && gt2) as i32;
                let thresh = if k < 8 { if first_gt1 == Some(k) { 3 } else { 2 } } else { 1 };
                let mut level = base;
                if base == thresh {
                    let mut prefix = 0;
                    while prefix < 32 && s.byp()? {
                        prefix += 1;
                    }
                    let rem = if prefix <= 3 {
                        ((prefix as i64) << rice) + s.bits(rice)? as i64
                    } else {
                        let e = prefix - 3;
                        if e + rice > 31 {
                            return Err(bad("coeff_abs_level_remaining"));
                        }
                        ((((1i64) << e) + 2) << rice) + s.bits(e + rice)? as i64
                    };
                    level = (base as i64 + rem).min(1 << 20) as i32;
                    if level > 3 * (1 << rice) {
                        rice = (rice + 1).min(4);
                    }
                }
                sum += level;
                let neg = if hidden && k == nsig - 1 { sum & 1 == 1 } else { (signs >> (nsigns - 1 - k)) & 1 == 1 };
                let (xp, yp) = pos(scan, 2, sig[k] as usize);
                coef[(ys * 4 + yp) * n + xs * 4 + xp] = if neg { -level } else { level };
            }
        }
        // Scaling and transform (8.6.2 - 8.6.4).
        let bd = if c == 0 { self.sps.bit_depth } else { self.sps.bit_depth_c };
        if !cu.bypass {
            let qp = if c == 0 {
                self.qp_y + 6 * (bd as i32 - 8)
            } else {
                let off = if c == 1 {
                    self.pps.cb_offset + self.sh.cb_offset
                } else {
                    self.pps.cr_offset + self.sh.cr_offset
                };
                chroma_qp((self.qp_y + off).clamp(-6 * (bd as i32 - 8), 57)) + 6 * (bd as i32 - 8)
            };
            let scale = (LEVEL_SCALE[(qp % 6) as usize] as i64) << (qp / 6);
            let bd_shift = bd + log2 - 5;
            let round = 1i64 << (bd_shift - 1);
            let list = self.pps.scaling.as_ref().or(self.sps.scaling.as_ref());
            let m = list.map(|l| &l.f[log2 as usize - 2][c + if cu.intra { 0 } else { 3 }]);
            // 32x32 chroma never occurs in 4:2:0; 32x32 luma lists sit at matrixId 0 and 3.
            for (i, v) in coef[..n * n].iter_mut().enumerate() {
                if *v != 0 {
                    let f = m.map_or(16, |m| m[i] as i64);
                    *v = ((*v as i64 * f * scale + round) >> bd_shift).clamp(-32768, 32767) as i32;
                }
            }
            if tskip {
                let shift = 20 - bd;
                for v in coef[..n * n].iter_mut() {
                    *v = ((*v << 7) + (1 << (shift - 1))) >> shift;
                }
            } else {
                inverse_transform(&mut coef, &mut self.tmp, log2, cu.intra && c == 0 && log2 == 2, bd);
            }
        }
        let (stride, xc, yc) = if c == 0 { (self.geo.w, x0, y0) } else { (self.geo.w / 2, x0 / 2, y0 / 2) };
        let max = (1i32 << bd) - 1;
        let plane = &mut self.p.planes[c];
        for y in 0..n {
            let row = &mut plane[(yc + y) * stride + xc..(yc + y) * stride + xc + n];
            for (p, &r) in row.iter_mut().zip(&coef[y * n..y * n + n]) {
                *p = (*p as i32 + r).clamp(0, max) as u16;
            }
        }
        self.coef = coef;
        Ok(())
    }

    /// --- Deblocking boundary strength (8.7.2.4), computed while decoding ---
    /// Edge strengths of the left and top edges of a transform block (or a coding block without one).
    fn tu_edges(&mut self, cu: &Cu, x0: usize, y0: usize, n: usize) {
        let geo = self.geo;
        if x0.is_multiple_of(8) && x0 > 0 && (x0 != cu.x || self.filter_cb_edge(x0, y0, true)) {
            for y in (y0..y0 + n).step_by(4) {
                let b = self.strength(x0 - 1, y, x0, y, true);
                let i = self.idx(x0, y);
                self.p.bs_v[i] = b;
            }
        }
        if y0.is_multiple_of(8) && y0 > 0 && (y0 != cu.y || self.filter_cb_edge(x0, y0, false)) {
            for x in (x0..x0 + n).step_by(4) {
                let b = self.strength(x, y0 - 1, x, y0, true);
                let i = self.idx(x, y0);
                self.p.bs_h[i] = b;
            }
        }
        let _ = geo;
    }

    /// Prediction block edges inside an inter coding unit.
    fn pu_edges(&mut self, cu: &Cu) {
        let n = 1usize << cu.log2;
        let (h, q) = (n / 2, n / 4);
        let vert: &[usize] = match cu.part {
            PART_NX2N | PART_NXN => &[h],
            PART_NLX2N => &[q],
            PART_NRX2N => &[n - q],
            _ => &[],
        };
        let hor: &[usize] = match cu.part {
            PART_2NXN | PART_NXN => &[h],
            PART_2NXNU => &[q],
            PART_2NXND => &[n - q],
            _ => &[],
        };
        for &dx in vert {
            let x = cu.x + dx;
            if !x.is_multiple_of(8) {
                continue;
            }
            for y in (cu.y..cu.y + n).step_by(4) {
                let b = self.strength(x - 1, y, x, y, false);
                let i = self.idx(x, y);
                self.p.bs_v[i] = self.p.bs_v[i].max(b);
            }
        }
        for &dy in hor {
            let y = cu.y + dy;
            if !y.is_multiple_of(8) {
                continue;
            }
            for x in (cu.x..cu.x + n).step_by(4) {
                let b = self.strength(x, y - 1, x, y, false);
                let i = self.idx(x, y);
                self.p.bs_h[i] = self.p.bs_h[i].max(b);
            }
        }
    }

    /// filterLeftCbEdgeFlag / filterTopCbEdgeFlag of a coding block edge that is not a picture edge.
    fn filter_cb_edge(&self, x0: usize, y0: usize, left: bool) -> bool {
        let geo = self.geo;
        let (xn, yn) = if left { (x0 - 1, y0) } else { (x0, y0 - 1) };
        let rs_n = (yn >> geo.ctb_log2) * geo.wc + (xn >> geo.ctb_log2);
        let rs_c = (y0 >> geo.ctb_log2) * geo.wc + (x0 >> geo.ctb_log2);
        if rs_n == rs_c {
            return true;
        }
        if !self.pps.tiles_across && geo.tile[geo.rs2ts[rs_n] as usize] != geo.tile[geo.rs2ts[rs_c] as usize] {
            return false;
        }
        let sn = self.p.ctb_slice[rs_n];
        if !self.sh.across_slices && (sn == u16::MAX || self.p.slices[sn as usize].addr != self.slice_addr) {
            return false;
        }
        true
    }

    fn strength(&self, xp: usize, yp: usize, xq: usize, yq: usize, tu_edge: bool) -> u8 {
        let (ip, iq) = (self.idx(xp, yp), self.idx(xq, yq));
        let (fp, fq) = (self.p.flags[ip], self.p.flags[iq]);
        if (fp | fq) & INTRA != 0 {
            return 2;
        }
        if tu_edge && (fp | fq) & CODED != 0 {
            return 1;
        }
        let geo = self.geo;
        let slice_of =
            |x: usize, y: usize| self.p.ctb_slice[(y >> geo.ctb_log2) * geo.wc + (x >> geo.ctb_log2)] as usize;
        let pics = |pu: &Pu, s: usize| -> [u32; 2] {
            core::array::from_fn(|l| {
                if pu.ref_idx[l] < 0 { u32::MAX } else { self.p.slices[s].ids[l][pu.ref_idx[l] as usize] }
            })
        };
        let (a, b) = (self.p.pu[ip], self.p.pu[iq]);
        let (pa, pb) = (pics(&a, slice_of(xp, yp)), pics(&b, slice_of(xq, yq)));
        motion_strength(&a, pa, &b, pb)
    }
}

/// bS (0 or 1) from the motion of two inter blocks: different references, vector count or a vector difference of
/// at least one integer sample.
pub(super) fn motion_strength(a: &Pu, pa: [u32; 2], b: &Pu, pb: [u32; 2]) -> u8 {
    let far = |m: [i16; 2], n: [i16; 2]| {
        ((m[0] as i32 - n[0] as i32).abs() >= 4 || (m[1] as i32 - n[1] as i32).abs() >= 4) as u8
    };
    let na = (pa[0] != u32::MAX) as u8 + (pa[1] != u32::MAX) as u8;
    let nb = (pb[0] != u32::MAX) as u8 + (pb[1] != u32::MAX) as u8;
    if na != nb {
        return 1;
    }
    if na == 1 {
        let (ra, ma) = if pa[0] != u32::MAX { (pa[0], a.mv[0]) } else { (pa[1], a.mv[1]) };
        let (rb, mb) = if pb[0] != u32::MAX { (pb[0], b.mv[0]) } else { (pb[1], b.mv[1]) };
        return if ra != rb { 1 } else { far(ma, mb) };
    }
    if !((pa[0] == pb[0] && pa[1] == pb[1]) || (pa[0] == pb[1] && pa[1] == pb[0])) {
        return 1;
    }
    if pa[0] != pa[1] {
        if pa[0] == pb[0] {
            far(a.mv[0], b.mv[0]) | far(a.mv[1], b.mv[1])
        } else {
            far(a.mv[0], b.mv[1]) | far(a.mv[1], b.mv[0])
        }
    } else {
        (far(a.mv[0], b.mv[0]) | far(a.mv[1], b.mv[1])) & (far(a.mv[0], b.mv[1]) | far(a.mv[1], b.mv[0]))
    }
}

/// CABAC engine and the bit reader under it.
pub(super) struct Sx<'b> {
    pub(super) c: &'b mut Cabac,
    pub(super) r: &'b mut Rbsp,
}

impl Sx<'_> {
    #[inline]
    pub(super) fn bin(&mut self, ctx: usize) -> Result<bool> {
        self.c.decision(self.r, ctx)
    }
    #[inline]
    pub(super) fn byp(&mut self) -> Result<bool> {
        self.c.bypass(self.r)
    }
    /// `n` bypass bins as an unsigned number, most significant first.
    pub(super) fn bits(&mut self, n: u32) -> Result<u32> {
        let mut v = 0;
        for _ in 0..n {
            v = (v << 1) | self.byp()? as u32;
        }
        Ok(v)
    }
}
