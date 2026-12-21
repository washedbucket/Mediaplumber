//! Walking a block's transforms: prediction, coefficient parsing and reconstruction (specification 5.11.34 to 5.11.39).

use super::consts::*;
use super::itx;
use super::spec_tables::*;
use super::tile::{Block, Tile};

const INTRA_SET1: [u8; 7] = [9, 0, 10, 11, 3, 1, 2];
const INTRA_SET2: [u8; 5] = [9, 0, 3, 1, 2];
const INTER_SET1: [u8; 16] = [9, 10, 11, 12, 13, 14, 15, 0, 1, 2, 4, 5, 3, 6, 7, 8];
const INTER_SET2: [u8; 12] = [9, 10, 11, 0, 1, 2, 4, 5, 3, 6, 7, 8];
const INTER_SET3: [u8; 2] = [9, 0];

const MODE_TO_TX_TYPE: [u8; 14] = [0, 1, 2, 0, 3, 1, 2, 2, 1, 3, 1, 2, 3, 0];

#[derive(Clone, Copy, PartialEq)]
enum TxSet {
    DctOnly,
    Intra1,
    Intra2,
    Inter1,
    Inter2,
    Inter3,
}

impl TxSet {
    fn types(self) -> &'static [u8] {
        match self {
            TxSet::DctOnly => &[0],
            TxSet::Intra1 => &INTRA_SET1,
            TxSet::Intra2 => &INTRA_SET2,
            TxSet::Inter1 => &INTER_SET1,
            TxSet::Inter2 => &INTER_SET2,
            TxSet::Inter3 => &INTER_SET3,
        }
    }
}

fn scan(tx: usize, tx_type: u8) -> &'static [u16] {
    // Longer sides than 32 code only their first 32 rows or columns.
    let (w, h) = match (TX_W[tx], TX_H[tx]) {
        (16, 64) => return &SCAN_16X32,
        (64, 16) => return &SCAN_32X16,
        (w, h) if w == 64 || h == 64 => return &SCAN_32X32,
        size => size,
    };
    let default: &[u16] = match (w, h) {
        (4, 4) => &SCAN_4X4,
        (8, 8) => &SCAN_8X8,
        (16, 16) => &SCAN_16X16,
        (32, 32) => &SCAN_32X32,
        (4, 8) => &SCAN_4X8,
        (8, 4) => &SCAN_8X4,
        (8, 16) => &SCAN_8X16,
        (16, 8) => &SCAN_16X8,
        (16, 32) => &SCAN_16X32,
        (32, 16) => &SCAN_32X16,
        (4, 16) => &SCAN_4X16,
        (16, 4) => &SCAN_16X4,
        (8, 32) => &SCAN_8X32,
        _ => &SCAN_32X8,
    };
    // One dimensional types scan line by line or column by column, which the tables below express as an empty slice.
    if tx_type >= V_DCT { &[] } else { default }
}

/// The position of the `c`th coefficient of a transform with a one dimensional type.
fn line_scan(c: usize, w: usize, h: usize, tx_type: u8) -> usize {
    if tx_type & 1 == 0 { c } else { c / h + (c % h) * w }
}

/// 0 two dimensional, 1 horizontal only, 2 vertical only.
fn tx_class(tx_type: u8) -> usize {
    match tx_type {
        0..=9 => 0,
        t if t & 1 == 1 => 1,
        _ => 2,
    }
}

impl Tile<'_> {
    /// Predicts and reconstructs every transform of the block, 64x64 chunk by chunk.
    pub fn reconstruct_block(&mut self, b: &mut Block) {
        let chunks_x = (b.w4 / 16).max(1);
        let chunks_y = (b.h4 / 16).max(1);
        for chunk_y in 0..chunks_y {
            for chunk_x in 0..chunks_x {
                for plane in 0..1 + 2 * b.has_chroma as usize {
                    let (sx, sy) = if plane > 0 { (self.f.sx, self.f.sy) } else { (0, 0) };
                    if b.mi.is_inter && !b.lossless && plane == 0 {
                        let x = (b.col + chunk_x * 16) * 4;
                        let y = (b.row + chunk_y * 16) * 4;
                        self.transform_tree(b, x, y, b.w4.min(16) * 4, b.h4.min(16) * 4);
                        continue;
                    }
                    let tx = self.plane_tx_size(b, plane);
                    let w4 = (b.w4.min(16) >> sx).max(1);
                    let h4 = (b.h4.min(16) >> sy).max(1);
                    let base_x = (b.col >> sx) * 4;
                    let base_y = (b.row >> sy) * 4;
                    for y in (0..h4).step_by(TX_H[tx] / 4) {
                        for x in (0..w4).step_by(TX_W[tx] / 4) {
                            let off_x = x + ((chunk_x * 16) >> sx);
                            let off_y = y + ((chunk_y * 16) >> sy);
                            self.transform_block(b, plane, base_x, base_y, tx, off_x, off_y);
                        }
                    }
                }
            }
        }
    }

    fn plane_tx_size(&self, b: &Block, plane: usize) -> usize {
        if b.lossless {
            return TX_4X4;
        }
        if plane == 0 {
            return b.mi.tx_size as usize;
        }
        let w = ((b.w4 * 4) >> self.f.sx).max(4);
        let h = ((b.h4 * 4) >> self.f.sy).max(4);
        tx_size(w.min(32), h.min(32))
    }

    fn transform_tree(&mut self, b: &mut Block, x: usize, y: usize, w: usize, h: usize) {
        if x >= self.f.mi_cols * 4 || y >= self.f.mi_rows * 4 {
            return;
        }
        let size = if b.mi.skip { b.mi.tx_size } else { self.f.mi_at(y / 4, x / 4).inter_tx } as usize;
        if w <= TX_W[size] && h <= TX_H[size] {
            self.transform_block(b, 0, x, y, tx_size(w, h), 0, 0);
        } else if w > h {
            self.transform_tree(b, x, y, w / 2, h);
            self.transform_tree(b, x + w / 2, y, w / 2, h);
        } else if h > w {
            self.transform_tree(b, x, y, w, h / 2);
            self.transform_tree(b, x, y + h / 2, w, h / 2);
        } else {
            for (dy, dx) in [(0, 0), (0, w / 2), (h / 2, 0), (h / 2, w / 2)] {
                self.transform_tree(b, x + dx, y + dy, w / 2, h / 2);
            }
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn transform_block(
        &mut self,
        b: &mut Block,
        plane: usize,
        base_x: usize,
        base_y: usize,
        tx: usize,
        x: usize,
        y: usize,
    ) {
        let start_x = base_x + 4 * x;
        let start_y = base_y + 4 * y;
        let (sx, sy) = if plane > 0 { (self.f.sx, self.f.sy) } else { (0, 0) };
        let row = (start_y << sy) / 4;
        let col = (start_x << sx) / 4;
        let mask = self.sb4 - 1;
        let (sub_row, sub_col) = ((row & mask) >> sy, (col & mask) >> sx);
        let (step_x, step_y) = (TX_W[tx] / 4, TX_H[tx] / 4);
        if start_x >= (self.f.mi_cols * 4) >> sx || start_y >= (self.f.mi_rows * 4) >> sy {
            return;
        }
        if !b.mi.is_inter {
            if b.mi.palette_size[(plane > 0) as usize] > 0 {
                self.predict_palette(b, plane, start_x, start_y, x, y, tx);
            } else {
                let cfl = plane > 0 && b.mi.uv_mode == CFL_PRED;
                let mode = match plane {
                    0 => b.mi.y_mode,
                    _ if cfl => DC_PRED,
                    _ => b.mi.uv_mode,
                };
                let have_left = if plane == 0 { b.avail_l } else { b.avail_l_chroma } || x > 0;
                let have_above = if plane == 0 { b.avail_u } else { b.avail_u_chroma } || y > 0;
                let done = |r: usize, c: usize| r < 34 && c < 34 && self.decoded[plane][r * 34 + c] != 0;
                // The map has one extra row and column in front.
                let above_right = done(sub_row, sub_col + step_x + 1);
                let below_left = done(sub_row + step_y + 1, sub_col);
                self.predict_intra(
                    b,
                    plane,
                    start_x,
                    start_y,
                    have_left,
                    have_above,
                    above_right,
                    below_left,
                    mode,
                    tx,
                );
                if cfl {
                    self.predict_cfl(b, plane, start_x, start_y, tx);
                }
            }
            if plane == 0 {
                b.max_luma_w = start_x + TX_W[tx];
                b.max_luma_h = start_y + TX_H[tx];
            }
        }
        if !b.mi.skip {
            let (eob, tx_type) = self.coefficients(b, plane, start_x, start_y, tx);
            if eob > 0 {
                self.reconstruct(b, plane, start_x, start_y, tx, tx_type);
            }
        }
        let stride = self.f.lf_stride[plane];
        for i in 0..step_y {
            let at = ((row >> sy) + i) * stride + (col >> sx);
            if let Some(line) = self.f.lf_tx[plane].get_mut(at..at + step_x) {
                line.fill(tx as u8);
            }
            for j in 0..step_x {
                let (r, c) = (sub_row + i + 1, sub_col + j + 1);
                if r < 34 && c < 34 {
                    self.decoded[plane][r * 34 + c] = 1;
                }
            }
        }
    }

    fn tx_set(&self, b: &Block, tx: usize) -> TxSet {
        let (square, up) = (tx_square(tx), tx_square_up(tx));
        if up > TX_32X32 {
            return TxSet::DctOnly;
        }
        if b.mi.is_inter {
            if self.hdr.reduced_tx_set || up == TX_32X32 {
                TxSet::Inter3
            } else if square == TX_16X16 {
                TxSet::Inter2
            } else {
                TxSet::Inter1
            }
        } else if up == TX_32X32 {
            TxSet::DctOnly
        } else if self.hdr.reduced_tx_set || square == TX_16X16 {
            TxSet::Intra2
        } else {
            TxSet::Intra1
        }
    }

    fn read_tx_type(&mut self, b: &Block, tx: usize) -> u8 {
        let set = self.tx_set(b, tx);
        if set == TxSet::DctOnly || self.ctx.qindex[b.mi.segment_id as usize] == 0 {
            return DCT_DCT;
        }
        let square = tx_square(tx);
        let direction = match b.filter_intra {
            Some(mode) => FILTER_INTRA_DIR[mode as usize],
            None => b.mi.y_mode,
        } as usize;
        let symbol = match set {
            TxSet::Intra1 => self.msac.symbol(&mut self.cdf.m.txtp_intra1[square][direction]),
            TxSet::Intra2 => self.msac.symbol(&mut self.cdf.m.txtp_intra2[square][direction]),
            TxSet::Inter1 => self.msac.symbol(&mut self.cdf.m.txtp_inter1[square]),
            TxSet::Inter2 => self.msac.symbol(&mut self.cdf.m.txtp_inter2),
            _ => self.msac.flag(&mut self.cdf.m.txtp_inter3[square]) as usize,
        };
        set.types()[symbol]
    }

    /// The transform type a transform is reconstructed with (compute_tx_type).
    fn tx_type(&self, b: &Block, plane: usize, tx: usize, x4: usize, y4: usize) -> u8 {
        if b.lossless || tx_square_up(tx) > TX_32X32 {
            return DCT_DCT;
        }
        if plane == 0 {
            return self.f.mi_at(y4, x4).tx_type;
        }
        let set = self.tx_set(b, tx);
        let kind = if b.mi.is_inter {
            let col = b.col.max(x4 << self.f.sx);
            let row = b.row.max(y4 << self.f.sy);
            self.f.mi_at(row, col).tx_type
        } else {
            MODE_TO_TX_TYPE[b.mi.uv_mode as usize]
        };
        if set.types().contains(&kind) { kind } else { DCT_DCT }
    }

    fn all_zero_context(&self, b: &Block, plane: usize, x4: usize, y4: usize, tx: usize) -> usize {
        let (sx, sy) = if plane > 0 { (self.f.sx, self.f.sy) } else { (0, 0) };
        let (max_x, max_y) = (self.f.mi_cols >> sx, self.f.mi_rows >> sy);
        let (w, h) = (TX_W[tx], TX_H[tx]);
        let block_w = ((b.w4 * 4) >> sx).max(4);
        let block_h = ((b.h4 * 4) >> sy).max(4);
        let above = x4..(x4 + w / 4).min(max_x);
        let left = y4..(y4 + h / 4).min(max_y);
        let line = |v: &[u8], range: std::ops::Range<usize>, mask: usize| {
            range.map(|i| v[i & mask]).fold((0u8, 0u8), |(max, any), v| (max.max(v), any | v))
        };
        if plane == 0 {
            let top = line(&self.above_level[0], above, usize::MAX).0;
            let side = line(&self.left_level[0], left, 31).0;
            if block_w == w && block_h == h {
                0
            } else if top == 0 && side == 0 {
                1
            } else if top == 0 || side == 0 {
                2 + (top.max(side) > 3) as usize
            } else if top.max(side) <= 3 {
                4
            } else if top.min(side) <= 3 {
                5
            } else {
                6
            }
        } else {
            let top = line(&self.above_level[plane], above.clone(), usize::MAX).1
                | line(&self.above_dc[plane], above, usize::MAX).1;
            let side = line(&self.left_level[plane], left.clone(), 31).1 | line(&self.left_dc[plane], left, 31).1;
            let ctx = 7 + (top != 0) as usize + (side != 0) as usize;
            ctx + 3 * (block_w * block_h > w * h) as usize
        }
    }

    fn dc_sign_context(&self, plane: usize, x4: usize, y4: usize, tx: usize) -> usize {
        let (sx, sy) = if plane > 0 { (self.f.sx, self.f.sy) } else { (0, 0) };
        let mut sum = 0i32;
        let mut add = |v: u8| sum += [0, -1, 1][v as usize];
        for i in x4..(x4 + TX_W[tx] / 4).min(self.f.mi_cols >> sx) {
            add(self.above_dc[plane][i]);
        }
        for i in y4..(y4 + TX_H[tx] / 4).min(self.f.mi_rows >> sy) {
            add(self.left_dc[plane][i & 31]);
        }
        match sum.cmp(&0) {
            std::cmp::Ordering::Less => 1,
            std::cmp::Ordering::Greater => 2,
            std::cmp::Ordering::Equal => 0,
        }
    }

    /// Reads one transform's coefficients, leaving the signed levels in `coeffs`.
    fn coefficients(&mut self, b: &mut Block, plane: usize, start_x: usize, start_y: usize, tx: usize) -> (usize, u8) {
        let (x4, y4) = (start_x / 4, start_y / 4);
        let (w4, h4) = (TX_W[tx] / 4, TX_H[tx] / 4);
        let size_ctx = (tx_square(tx) + tx_square_up(tx) + 1) >> 1;
        let kind = (plane > 0) as usize;
        let ctx = self.all_zero_context(b, plane, x4, y4, tx);
        if self.msac.flag(&mut self.cdf.coeff.txb_skip[size_ctx][ctx]) {
            if plane == 0 {
                for y in y4..(y4 + h4).min(self.f.mi_rows) {
                    for x in x4..(x4 + w4).min(self.f.mi_cols) {
                        self.f.mi_at_mut(y, x).tx_type = DCT_DCT;
                    }
                }
            }
            self.set_coefficient_context(plane, x4, y4, w4, h4, 0, 0);
            return (0, DCT_DCT);
        }
        if plane == 0 {
            let kind = self.read_tx_type(b, tx);
            for y in y4..(y4 + h4).min(self.f.mi_rows) {
                for x in x4..(x4 + w4).min(self.f.mi_cols) {
                    self.f.mi_at_mut(y, x).tx_type = kind;
                }
            }
        }
        let tx_type = self.tx_type(b, plane, tx, x4, y4);
        let class = tx_class(tx_type);
        let (w, h) = (TX_W[tx].min(32), TX_H[tx].min(32));
        let table = scan(tx, tx_type);
        let position = |c: usize| {
            if table.is_empty() { line_scan(c, w, h, tx_type) } else { table[c] as usize }
        };

        let multi = TX_W[tx].trailing_zeros().min(5) + TX_H[tx].trailing_zeros().min(5) - 4;
        let one = (class != 0) as usize;
        let c = &mut self.cdf.coeff;
        let msac = &mut self.msac;
        let eob_pt = 1 + match multi {
            0 => msac.symbol(&mut c.eob16[kind][one]),
            1 => msac.symbol(&mut c.eob32[kind][one]),
            2 => msac.symbol(&mut c.eob64[kind][one]),
            3 => msac.symbol(&mut c.eob128[kind][one]),
            4 => msac.symbol(&mut c.eob256[kind][one]),
            5 => msac.symbol(&mut c.eob512[kind][0]),
            _ => msac.symbol(&mut c.eob1024[kind][0]),
        };
        let mut eob = if eob_pt < 2 { eob_pt } else { (1 << (eob_pt - 2)) + 1 };
        if eob_pt >= 3 {
            if msac.flag(&mut c.eob_extra[size_ctx][kind][eob_pt - 3]) {
                eob += 1 << (eob_pt - 3);
            }
            for shift in (0..eob_pt - 3).rev() {
                eob += (msac.bit() as usize) << shift;
            }
        }

        let q = &mut self.coeffs;
        q[..w * h].fill(0);
        let br_size = size_ctx.min(3);
        for i in (0..eob).rev() {
            let pos = position(i);
            let (row, col) = (pos / w, pos % w);
            let mut level;
            if i == eob - 1 {
                let ctx = if i == 0 {
                    0
                } else if i <= w * h / 8 {
                    1
                } else if i <= w * h / 4 {
                    2
                } else {
                    3
                };
                level = msac.symbol(&mut c.base_eob[size_ctx][kind][ctx]) as i32 + 1;
            } else {
                let neighbours: [(usize, usize); 5] = match class {
                    0 => [(0, 1), (1, 0), (1, 1), (0, 2), (2, 0)],
                    1 => [(0, 1), (1, 0), (0, 2), (0, 3), (0, 4)],
                    _ => [(0, 1), (1, 0), (2, 0), (3, 0), (4, 0)],
                };
                let mut magnitude = 0;
                for (dr, dc) in neighbours {
                    let (r, cc) = (row + dr, col + dc);
                    if r < h && cc < w {
                        magnitude += q[r * w + cc].min(3);
                    }
                }
                let near = ((magnitude + 1) >> 1).min(4) as usize;
                let ctx = if class == 0 {
                    if pos == 0 { 0 } else { near + base_offset(TX_W[tx], TX_H[tx], row, col) }
                } else {
                    let along = if class == 2 { row } else { col };
                    near + [26, 31, 36][along.min(2)]
                };
                level = msac.symbol(&mut c.base[size_ctx][kind][ctx]) as i32;
            }
            if level > 2 {
                let near: [(usize, usize); 3] = match class {
                    0 => [(0, 1), (1, 0), (1, 1)],
                    1 => [(0, 1), (1, 0), (0, 2)],
                    _ => [(0, 1), (1, 0), (2, 0)],
                };
                let mut magnitude = 0;
                for (dr, dc) in near {
                    let (r, cc) = (row + dr, col + dc);
                    if r < h && cc < w {
                        magnitude += q[r * w + cc].min(15);
                    }
                }
                let near = ((magnitude + 1) >> 1).min(6) as usize;
                let low = match class {
                    0 => row < 2 && col < 2,
                    1 => col == 0,
                    _ => row == 0,
                };
                let ctx = if pos == 0 { near } else { near + if low { 7 } else { 14 } };
                for _ in 0..4 {
                    let more = msac.symbol(&mut c.br[br_size][kind][ctx]) as i32;
                    level += more;
                    if more < 3 {
                        break;
                    }
                }
            }
            q[pos] = level;
        }

        let dc_ctx = if eob > 0 { self.dc_sign_context(plane, x4, y4, tx) } else { 0 };
        let mut total = 0u32;
        let mut dc = 0;
        for i in 0..eob {
            let pos = position(i);
            let mut level = self.coeffs[pos];
            if level == 0 {
                continue;
            }
            let negative =
                if i == 0 { self.msac.flag(&mut self.cdf.coeff.dc_sign[kind][dc_ctx]) } else { self.msac.bit() == 1 };
            if level > 14 {
                level = (self.msac.golomb() as i32).wrapping_add(15);
            }
            if pos == 0 {
                dc = if negative { 1 } else { 2 };
            }
            level &= 0xf_ffff;
            total = total.saturating_add(level as u32);
            self.coeffs[pos] = if negative { -level } else { level };
        }
        self.set_coefficient_context(plane, x4, y4, w4, h4, total.min(63) as u8, dc);
        (eob, tx_type)
    }

    #[allow(clippy::too_many_arguments)]
    fn set_coefficient_context(&mut self, plane: usize, x4: usize, y4: usize, w4: usize, h4: usize, level: u8, dc: u8) {
        let end = (x4 + w4).min(self.above_level[plane].len());
        self.above_level[plane][x4..end].fill(level);
        self.above_dc[plane][x4..end].fill(dc);
        for i in y4..y4 + h4 {
            self.left_level[plane][i & 31] = level;
            self.left_dc[plane][i & 31] = dc;
        }
    }

    /// The quantiser index of the block, with the block level delta applied.
    fn block_qindex(&self, segment: u8) -> i32 {
        let base = if self.hdr.delta_q_present { self.current_q } else { self.hdr.base_q_idx as i32 };
        super::setup::segment_qindex(self.hdr, segment as usize, base)
    }

    fn reconstruct(&mut self, b: &Block, plane: usize, start_x: usize, start_y: usize, tx: usize, tx_type: u8) {
        let (w, h) = (TX_W[tx], TX_H[tx]);
        let (cw, ch) = (w.min(32), h.min(32));
        let depth = self.f.bit_depth;
        let table = ((depth - 8) / 2) as usize;
        let q = self.block_qindex(b.mi.segment_id);
        let [y_dc, u_dc, u_ac, v_dc, v_ac] = self.hdr.delta_q;
        let (dc_delta, ac_delta) = [(y_dc, 0), (u_dc, u_ac), (v_dc, v_ac)][plane];
        let dc = DC_QLOOKUP[table][(q + dc_delta).clamp(0, 255) as usize];
        let ac = AC_QLOOKUP[table][(q + ac_delta).clamp(0, 255) as usize];
        let denominator: i64 = match w * h {
            512 | 1024 => 2,
            2048 | 4096 => 4,
            _ => 1,
        };
        let level = self.ctx.qm_level[b.mi.segment_id as usize][plane] as usize;
        let matrix = level < 15 && tx_type < IDTX;
        let limit = 1i64 << (7 + depth);
        for i in 0..ch {
            for j in 0..cw {
                let value = self.coeffs[i * cw + j];
                if value == 0 {
                    continue;
                }
                let mut step = i64::from(if i == 0 && j == 0 { dc } else { ac });
                if matrix {
                    let weight = itx::quant_matrix(level, (plane > 0) as usize, w, h, j, i);
                    step = round2_i64(step * i64::from(weight), 5);
                }
                let magnitude = ((i64::from(value.unsigned_abs()) * step) & 0xff_ffff) / denominator;
                let signed = if value < 0 { -magnitude } else { magnitude };
                self.coeffs[i * cw + j] = signed.clamp(-limit, limit - 1) as i32;
            }
        }
        itx::inverse(&self.coeffs[..cw * ch], &mut self.residual[..w * h], tx, tx_type, b.lossless, depth);
        let p = &mut self.f.planes[plane];
        let max = (1i32 << depth) - 1;
        for i in 0..h.min(p.rows.saturating_sub(start_y)) {
            let from = (start_y + i) * p.stride + start_x;
            let n = w.min(p.stride - start_x);
            for (pixel, r) in p.data[from..from + n].iter_mut().zip(&self.residual[i * w..]) {
                *pixel = (i32::from(*pixel) + r).clamp(0, max) as u16;
            }
        }
    }
}

/// The context offset of a coefficient by its position, for two dimensional transforms.
#[allow(clippy::if_same_then_else)]
fn base_offset(w: usize, h: usize, row: usize, col: usize) -> usize {
    let (r, c) = (row.min(4), col.min(4));
    if w == h {
        match r + c {
            0 => 0,
            1 => 1,
            2 | 3 => 6,
            _ => 21,
        }
    } else if w < h {
        if r < 2 {
            11
        } else if r == 2 && c < 2 {
            6
        } else if r == 3 && c == 0 {
            6
        } else {
            21
        }
    } else if c < 2 {
        16
    } else if r < 2 && r + c < 4 {
        6
    } else {
        21
    }
}
