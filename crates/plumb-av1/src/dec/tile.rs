//! Decoding one tile: the partition tree, each block's mode information and palette (specification 5.11).

use super::cdfs::Cdfs;
use super::consts::*;
use super::frame::{FrameData, LrUnit, Mi, RefFrame};
use super::headers::{Frame, Sequence};
use super::inter::InterBuffers;
use super::msac::Decoder as Msac;
use super::mvpred::MvStack;
use super::setup::FrameContext;
use std::sync::Arc;

/// Everything about the block being decoded that does not outlive it.
#[derive(Clone, Default)]
pub struct Block {
    pub row: usize,
    pub col: usize,
    pub size: usize,
    pub w4: usize,
    pub h4: usize,
    pub has_chroma: bool,
    pub avail_u: bool,
    pub avail_l: bool,
    pub avail_u_chroma: bool,
    pub avail_l_chroma: bool,
    pub mi: Mi,
    pub lossless: bool,
    pub angle_delta: [i32; 2],
    pub filter_intra: Option<u8>,
    pub cfl_alpha: [i32; 2],
    pub interintra: Option<u8>,
    pub wedge_interintra: bool,
    pub wedge_index: u8,
    pub wedge_sign: u8,
    pub mask_type: u8,
    pub compound_type: u8,
    pub ref_mv_idx: usize,
    /// Colours of the second chroma plane's palette; the other two are in `mi`.
    pub v_palette: [u16; 8],
    pub max_luma_w: usize,
    pub max_luma_h: usize,
    pub stack: MvStack,
}

pub struct Tile<'a> {
    pub seq: &'a Sequence,
    pub hdr: &'a Frame,
    pub ctx: &'a FrameContext,
    pub refs: &'a [Option<Arc<RefFrame>>; 8],
    pub f: &'a mut FrameData,
    pub msac: Msac<'a>,
    pub cdf: Cdfs,
    pub row_start: usize,
    pub row_end: usize,
    pub col_start: usize,
    pub col_end: usize,
    pub sb4: usize,

    pub above_level: [Vec<u8>; 3],
    pub above_dc: [Vec<u8>; 3],
    pub left_level: [Vec<u8>; 3],
    pub left_dc: [Vec<u8>; 3],
    pub above_seg_pred: Vec<u8>,
    pub left_seg_pred: Vec<u8>,
    /// Which 4x4s of the superblock and its border have been reconstructed, per plane.
    pub decoded: [[u8; 34 * 34]; 3],
    pub current_q: i32,
    pub delta_lf: [i32; 4],
    pub read_deltas: bool,
    pub wiener_ref: [[[i32; 3]; 2]; 3],
    pub sgr_ref: [[i32; 2]; 3],
    pub color_map: [Vec<u8>; 2],
    pub coeffs: Vec<i32>,
    pub residual: Vec<i32>,
    pub inter: InterBuffers,
}

pub struct TileArea {
    pub row_start: usize,
    pub row_end: usize,
    pub col_start: usize,
    pub col_end: usize,
}

impl<'a> Tile<'a> {
    #[allow(clippy::too_many_arguments)]
    pub fn new(
        seq: &'a Sequence,
        hdr: &'a Frame,
        ctx: &'a FrameContext,
        refs: &'a [Option<Arc<RefFrame>>; 8],
        f: &'a mut FrameData,
        data: &'a [u8],
        cdf: Cdfs,
        area: TileArea,
    ) -> Tile<'a> {
        let cols = f.mi_cols + 32;
        let line = || [vec![0u8; cols], vec![0u8; cols], vec![0u8; cols]];
        Tile {
            seq,
            hdr,
            ctx,
            refs,
            f,
            msac: Msac::new(data, !hdr.disable_cdf_update),
            cdf,
            row_start: area.row_start,
            row_end: area.row_end,
            col_start: area.col_start,
            col_end: area.col_end,
            sb4: if seq.use_128 { 32 } else { 16 },
            above_level: line(),
            above_dc: line(),
            left_level: line_of(32),
            left_dc: line_of(32),
            above_seg_pred: vec![0; cols],
            left_seg_pred: vec![0; 32],
            decoded: [[0; 34 * 34]; 3],
            current_q: hdr.base_q_idx as i32,
            delta_lf: [0; 4],
            read_deltas: false,
            wiener_ref: [[[3, -7, 15]; 2]; 3],
            sgr_ref: [[-32, 31]; 3],
            color_map: [vec![0; 64 * 64], vec![0; 64 * 64]],
            coeffs: vec![0; 32 * 32],
            residual: vec![0; 64 * 64],
            inter: InterBuffers::new(),
        }
    }

    /// Decodes every superblock of the tile.
    pub fn decode(&mut self) {
        let size = if self.seq.use_128 { BLOCK_128X128 } else { BLOCK_64X64 };
        let sb4 = self.sb4;
        for row in (self.row_start..self.row_end).step_by(sb4) {
            self.left_level.iter_mut().for_each(|v| v.fill(0));
            self.left_dc.iter_mut().for_each(|v| v.fill(0));
            self.left_seg_pred.fill(0);
            for col in (self.col_start..self.col_end).step_by(sb4) {
                self.read_deltas = self.hdr.delta_q_present;
                self.clear_cdef(row, col);
                self.clear_decoded(row, col);
                self.read_lr(row, col, size);
                self.partition(row, col, size);
            }
        }
    }

    /// The loop restoration coefficients of the units that start inside this superblock (specification 5.11.57).
    fn read_lr(&mut self, row: usize, col: usize, size: usize) {
        if self.hdr.allow_intrabc {
            return;
        }
        let (w4, h4) = (BLOCK_W4[size], BLOCK_H4[size]);
        for plane in 0..self.f.num_planes {
            if self.hdr.restoration[plane] == 0 {
                continue;
            }
            let (sx, sy) = if plane > 0 { (self.f.sx, self.f.sy) } else { (0, 0) };
            let unit = self.f.lr_size[plane];
            let first_row = (row * (4 >> sy)).div_ceil(unit);
            let end_row = self.f.lr_rows[plane].min(((row + h4) * (4 >> sy)).div_ceil(unit));
            let (numerator, denominator) = if self.hdr.use_superres {
                ((4 >> sx) * self.hdr.superres_denominator as usize, unit * 8)
            } else {
                (4 >> sx, unit)
            };
            let first_col = (col * numerator).div_ceil(denominator);
            let end_col = self.f.lr_cols[plane].min(((col + w4) * numerator).div_ceil(denominator));
            for r in first_row..end_row {
                for c in first_col..end_col {
                    let value = self.lr_unit(plane);
                    let at = r * self.f.lr_cols[plane] + c;
                    self.f.lr[plane][at] = value;
                }
            }
        }
    }

    #[allow(clippy::field_reassign_with_default)]
    fn lr_unit(&mut self, plane: usize) -> LrUnit {
        let mut unit = LrUnit::default();
        unit.kind = match self.hdr.restoration[plane] {
            1 => self.msac.flag(&mut self.cdf.m.use_wiener) as u8,
            2 => 2 * self.msac.flag(&mut self.cdf.m.use_sgrproj) as u8,
            _ => self.msac.symbol(&mut self.cdf.m.restore_switchable) as u8,
        };
        if unit.kind == 1 {
            const LOW: [i32; 3] = [-5, -23, -17];
            const HIGH: [i32; 3] = [10, 8, 46];
            for pass in 0..2 {
                for j in (plane > 0) as usize..3 {
                    let reference = self.wiener_ref[plane][pass][j];
                    let value = self.msac.signed_subexp(LOW[j], HIGH[j] + 1, j as u32 + 1, reference);
                    unit.wiener[pass][j] = value;
                    self.wiener_ref[plane][pass][j] = value;
                }
            }
        } else if unit.kind == 2 {
            unit.set = self.msac.literal(4) as u8;
            const LOW: [i32; 2] = [-96, -32];
            const HIGH: [i32; 2] = [31, 95];
            // Sets 10 to 13 have no first pass, sets 14 and 15 no second.
            let used = [!(10..14).contains(&unit.set), unit.set < 14];
            for i in 0..2 {
                let value = if used[i] {
                    let reference = self.sgr_ref[plane][i];
                    self.msac.signed_subexp(LOW[i], HIGH[i] + 1, 4, reference)
                } else if i == 1 {
                    (128 - self.sgr_ref[plane][0]).clamp(LOW[i], HIGH[i])
                } else {
                    0
                };
                unit.xqd[i] = value;
                self.sgr_ref[plane][i] = value;
            }
        }
        unit
    }

    pub fn is_inside(&self, row: isize, col: isize) -> bool {
        col >= self.col_start as isize
            && col < self.col_end as isize
            && row >= self.row_start as isize
            && row < self.row_end as isize
    }

    fn clear_cdef(&mut self, row: usize, col: usize) {
        let n = if self.seq.use_128 { 2 } else { 1 };
        for y in 0..n {
            for x in 0..n {
                let at = (row / 16 + y) * self.f.cdef_cols + col / 16 + x;
                if let Some(v) = self.f.cdef_idx.get_mut(at) {
                    *v = -1;
                }
            }
        }
    }

    fn clear_decoded(&mut self, row: usize, col: usize) {
        for p in 0..self.f.num_planes {
            let (sx, sy) = if p > 0 { (self.f.sx, self.f.sy) } else { (0, 0) };
            let width = (self.col_end - col) as isize >> sx;
            let height = (self.row_end - row) as isize >> sy;
            let (w4, h4) = ((self.sb4 >> sx) as isize, (self.sb4 >> sy) as isize);
            for y in -1..=h4 {
                for x in -1..=w4 {
                    let v = (y < 0 && x < width) || (x < 0 && y < height);
                    self.decoded[p][((y + 1) * 34 + x + 1) as usize] = v as u8;
                }
            }
            self.decoded[p][((h4 + 1) * 34) as usize] = 0;
        }
    }

    fn partition(&mut self, row: usize, col: usize, size: usize) {
        if row >= self.f.mi_rows || col >= self.f.mi_cols {
            return;
        }
        let n4 = BLOCK_W4[size];
        let half = n4 >> 1;
        let quarter = half >> 1;
        let has_rows = row + half < self.f.mi_rows;
        let has_cols = col + half < self.f.mi_cols;
        let split = if size < BLOCK_8X8 {
            0
        } else {
            let bsl = n4.trailing_zeros() as usize;
            let above = self.is_inside(row as isize - 1, col as isize)
                && (BLOCK_W4[self.f.mi_at(row - 1, col).size as usize].trailing_zeros() as usize) < bsl;
            let left = self.is_inside(row as isize, col as isize - 1)
                && (BLOCK_H4[self.f.mi_at(row, col - 1).size as usize].trailing_zeros() as usize) < bsl;
            let ctx = left as usize * 2 + above as usize;
            let level = 5 - bsl;
            let symbols = [8, 10, 10, 10, 4][level];
            let cdf = &mut self.cdf.m.partition[level][ctx];
            if has_rows && has_cols {
                self.msac.symbol(&mut cdf[..symbols])
            } else if has_cols || has_rows {
                let probability = |i: usize| -> u32 {
                    if i >= symbols {
                        return 0;
                    }
                    let low = if i == 0 { 32768 } else { u32::from(cdf[i - 1]) };
                    let high = if i == symbols - 1 { 0 } else { u32::from(cdf[i]) };
                    low - high
                };
                let list: &[usize] = if has_cols { &[2, 3, 4, 6, 7, 9] } else { &[1, 3, 4, 5, 6, 8] };
                let sum: u32 = list
                    .iter()
                    .filter(|&&i| i < symbols && !(size == BLOCK_128X128 && i >= 8))
                    .map(|&i| probability(i))
                    .sum();
                if self.msac.fixed(sum as u16) {
                    3
                } else if has_cols {
                    1
                } else {
                    2
                }
            } else {
                3
            }
        };
        let (w, h) = (n4, BLOCK_H4[size]);
        match split {
            0 => self.block(row, col, size),
            1 => {
                let sub = block_size(w, h / 2);
                self.block(row, col, sub);
                if has_rows {
                    self.block(row + half, col, sub);
                }
            }
            2 => {
                let sub = block_size(w / 2, h);
                self.block(row, col, sub);
                if has_cols {
                    self.block(row, col + half, sub);
                }
            }
            3 => {
                let sub = block_size(w / 2, h / 2);
                for (y, x) in [(0, 0), (0, half), (half, 0), (half, half)] {
                    self.partition(row + y, col + x, sub);
                }
            }
            4 => {
                let (a, b) = (block_size(w / 2, h / 2), block_size(w, h / 2));
                self.block(row, col, a);
                self.block(row, col + half, a);
                self.block(row + half, col, b);
            }
            5 => {
                let (a, b) = (block_size(w, h / 2), block_size(w / 2, h / 2));
                self.block(row, col, a);
                self.block(row + half, col, b);
                self.block(row + half, col + half, b);
            }
            6 => {
                let (a, b) = (block_size(w / 2, h / 2), block_size(w / 2, h));
                self.block(row, col, a);
                self.block(row + half, col, a);
                self.block(row, col + half, b);
            }
            7 => {
                let (a, b) = (block_size(w / 2, h), block_size(w / 2, h / 2));
                self.block(row, col, a);
                self.block(row, col + half, b);
                self.block(row + half, col + half, b);
            }
            8 => {
                let sub = block_size(w, h / 4);
                for i in 0..4 {
                    if i < 3 || row + quarter * 3 < self.f.mi_rows {
                        self.block(row + quarter * i, col, sub);
                    }
                }
            }
            _ => {
                let sub = block_size(w / 4, h);
                for i in 0..4 {
                    if i < 3 || col + quarter * 3 < self.f.mi_cols {
                        self.block(row, col + quarter * i, sub);
                    }
                }
            }
        }
    }

    fn block(&mut self, row: usize, col: usize, size: usize) {
        if row >= self.f.mi_rows || col >= self.f.mi_cols {
            return;
        }
        let (w4, h4) = (BLOCK_W4[size], BLOCK_H4[size]);
        let (sx, sy) = (self.f.sx, self.f.sy);
        let has_chroma =
            self.f.num_planes > 1 && !(h4 == 1 && sy == 1 && row & 1 == 0) && !(w4 == 1 && sx == 1 && col & 1 == 0);
        let avail_u = self.is_inside(row as isize - 1, col as isize);
        let avail_l = self.is_inside(row as isize, col as isize - 1);
        let mut b = Block {
            row,
            col,
            size,
            w4,
            h4,
            has_chroma,
            avail_u,
            avail_l,
            avail_u_chroma: avail_u,
            avail_l_chroma: avail_l,
            ..Block::default()
        };
        if has_chroma {
            if sy == 1 && h4 == 1 {
                b.avail_u_chroma = self.is_inside(row as isize - 2, col as isize);
            }
            if sx == 1 && w4 == 1 {
                b.avail_l_chroma = self.is_inside(row as isize, col as isize - 2);
            }
        } else {
            b.avail_u_chroma = false;
            b.avail_l_chroma = false;
        }
        b.mi.size = size as u8;
        if self.ctx.intra_frame {
            self.intra_frame_info(&mut b);
        } else {
            self.inter_frame_info(&mut b);
        }
        b.mi.delta_lf = self.delta_lf.map(|d| d as i8);
        self.palette_tokens(&mut b);
        self.block_tx_size(&mut b);
        if b.mi.skip {
            self.reset_block_context(&b);
        }
        let rows = h4.min(self.f.mi_rows - row);
        let cols = w4.min(self.f.mi_cols - col);
        for y in 0..rows {
            for x in 0..cols {
                let at = (row + y) * self.f.mi_cols + col + x;
                // Transform sizes of an inter block were already placed, position by position.
                let inter_tx = self.f.mi[at].inter_tx;
                self.f.mi[at] = b.mi;
                if b.mi.is_inter && !b.mi.skip && !b.lossless && self.hdr.tx_mode == 2 && size > BLOCK_4X4 {
                    self.f.mi[at].inter_tx = inter_tx;
                }
            }
        }
        if b.mi.is_inter {
            self.predict_inter(&mut b);
        }
        self.reconstruct_block(&mut b);
    }

    fn reset_block_context(&mut self, b: &Block) {
        let planes = if b.has_chroma { 3 } else { 1 };
        for p in 0..planes {
            let (sx, sy) = if p > 0 { (self.f.sx, self.f.sy) } else { (0, 0) };
            let (x0, x1) = (b.col >> sx, (b.col + b.w4 - 1) >> sx);
            let (y0, y1) = ((b.row >> sy) & 31, ((b.row + b.h4 - 1) >> sy) - (b.row >> sy));
            self.above_level[p][x0..=x1].fill(0);
            self.above_dc[p][x0..=x1].fill(0);
            let end = (y0 + y1).min(31);
            self.left_level[p][y0..=end].fill(0);
            self.left_dc[p][y0..=end].fill(0);
        }
    }

    pub fn segment_feature(&self, segment: u8, feature: usize) -> Option<i32> {
        let s = &self.hdr.segmentation;
        (s.enabled && s.mask[segment as usize] >> feature & 1 != 0)
            .then(|| i32::from(s.data[segment as usize][feature]))
    }

    fn intra_frame_info(&mut self, b: &mut Block) {
        if self.ctx.segment_id_pre_skip {
            self.intra_segment_id(b);
        }
        self.read_skip(b);
        if !self.ctx.segment_id_pre_skip {
            self.intra_segment_id(b);
        }
        b.lossless = self.ctx.lossless[b.mi.segment_id as usize];
        self.read_cdef(b);
        self.read_delta_q(b);
        self.read_delta_lf(b);
        self.read_deltas = false;
        b.mi.ref_frame = [INTRA, NONE_FRAME];
        if self.hdr.allow_intrabc && self.msac.flag(&mut self.cdf.m.intrabc) {
            b.mi.intrabc = true;
            b.mi.is_inter = true;
            b.mi.y_mode = DC_PRED;
            b.mi.uv_mode = DC_PRED;
            b.mi.interp = [3, 3];
            b.compound_type = COMPOUND_AVERAGE;
            self.find_mv_stack(b, false);
            self.assign_mv(b, false);
            return;
        }
        let above = if b.avail_u { self.f.mi_at(b.row - 1, b.col).y_mode } else { DC_PRED };
        let left = if b.avail_l { self.f.mi_at(b.row, b.col - 1).y_mode } else { DC_PRED };
        let context = |m: u8| INTRA_MODE_CONTEXT[(m as usize).min(12)];
        let cdf = &mut self.cdf.m.kf_y_mode[context(above)][context(left)];
        b.mi.y_mode = self.msac.symbol(cdf) as u8;
        self.intra_modes(b);
    }

    /// What follows the luma mode of an intra block, in key frames and others alike.
    pub fn intra_modes(&mut self, b: &mut Block) {
        let angles = b.size >= BLOCK_8X8;
        if angles && is_directional(b.mi.y_mode) {
            let cdf = &mut self.cdf.m.angle_delta[(b.mi.y_mode - V_PRED) as usize];
            b.angle_delta[0] = self.msac.symbol(&mut cdf[..7]) as i32 - 3;
        }
        if b.has_chroma {
            let (w, h) = (b.w4 * 4, b.h4 * 4);
            let cfl_allowed = if b.lossless {
                // Only when the chroma block is a single 4x4.
                (w >> self.f.sx).max(4) == 4 && (h >> self.f.sy).max(4) == 4
            } else {
                w.max(h) <= 32
            };
            let cdf = &mut self.cdf.m.uv_mode[cfl_allowed as usize][b.mi.y_mode as usize];
            b.mi.uv_mode = self.msac.symbol(&mut cdf[..13 + cfl_allowed as usize]) as u8;
            if b.mi.uv_mode == CFL_PRED {
                self.read_cfl_alphas(b);
            }
            if angles && is_directional(b.mi.uv_mode) {
                let cdf = &mut self.cdf.m.angle_delta[(b.mi.uv_mode - V_PRED) as usize];
                b.angle_delta[1] = self.msac.symbol(&mut cdf[..7]) as i32 - 3;
            }
        }
        if b.size >= BLOCK_8X8 && b.w4 <= 16 && b.h4 <= 16 && self.hdr.allow_screen_content {
            self.palette_mode_info(b);
        }
        if self.seq.filter_intra && b.mi.y_mode == DC_PRED && b.mi.palette_size[0] == 0 && b.w4.max(b.h4) <= 8 {
            let cdf = &mut self.cdf.m.use_filter_intra[SIZE_FROM_LARGEST[b.size]];
            if self.msac.flag(cdf) {
                b.filter_intra = Some(self.msac.symbol(&mut self.cdf.m.filter_intra_mode) as u8);
            }
        }
    }

    fn read_cfl_alphas(&mut self, b: &mut Block) {
        let signs = self.msac.symbol(&mut self.cdf.m.cfl_sign);
        let (u, v) = ((signs + 1) / 3, (signs + 1) % 3);
        // Sign values: 0 zero, 1 negative, 2 positive.
        if u != 0 {
            let cdf = &mut self.cdf.m.cfl_alpha[(u - 1) * 3 + v];
            let a = 1 + self.msac.symbol(cdf) as i32;
            b.cfl_alpha[0] = if u == 1 { -a } else { a };
        }
        if v != 0 {
            let cdf = &mut self.cdf.m.cfl_alpha[(v - 1) * 3 + u];
            let a = 1 + self.msac.symbol(cdf) as i32;
            b.cfl_alpha[1] = if v == 1 { -a } else { a };
        }
    }

    #[allow(clippy::if_same_then_else)]
    fn read_segment_id(&mut self, b: &mut Block) {
        let id = |t: &Tile, r: usize, c: usize| i32::from(t.f.mi_at(r, c).segment_id);
        let up_left = if b.avail_u && b.avail_l { id(self, b.row - 1, b.col - 1) } else { -1 };
        let up = if b.avail_u { id(self, b.row - 1, b.col) } else { -1 };
        let left = if b.avail_l { id(self, b.row, b.col - 1) } else { -1 };
        let prediction = if up == -1 {
            if left == -1 { 0 } else { left }
        } else if left == -1 {
            up
        } else if up_left == up {
            up
        } else {
            left
        };
        if b.mi.skip {
            b.mi.segment_id = prediction as u8;
            return;
        }
        let ctx = if up_left < 0 {
            0
        } else if up_left == up && up_left == left {
            2
        } else if up_left == up || up_left == left || up == left {
            1
        } else {
            0
        };
        let diff = self.msac.symbol(&mut self.cdf.m.segment_id[ctx]) as i32;
        let max = self.ctx.last_active_segment as i32 + 1;
        let value = neg_deinterleave(diff, prediction, max);
        b.mi.segment_id = value.clamp(0, 7) as u8;
    }

    fn intra_segment_id(&mut self, b: &mut Block) {
        if self.hdr.segmentation.enabled && self.hdr.segmentation.update_map {
            self.read_segment_id(b);
        }
    }

    pub fn inter_segment_id(&mut self, b: &mut Block, pre_skip: bool) {
        let seg = self.hdr.segmentation;
        if !seg.enabled {
            b.mi.segment_id = 0;
            return;
        }
        let predicted = {
            let mut id = 7;
            let cols = b.w4.min(self.f.mi_cols - b.col);
            let rows = b.h4.min(self.f.mi_rows - b.row);
            for y in 0..rows {
                for x in 0..cols {
                    let at = (b.row + y) * self.f.mi_cols + b.col + x;
                    id = id.min(self.ctx.prev_segment_ids.get(at).copied().unwrap_or(0));
                }
            }
            id
        };
        if !seg.update_map {
            b.mi.segment_id = predicted;
            return;
        }
        if pre_skip && !self.ctx.segment_id_pre_skip {
            b.mi.segment_id = 0;
            return;
        }
        let (col, row) = (b.col, b.row & 31);
        if !pre_skip && b.mi.skip {
            self.above_seg_pred[col..col + b.w4].fill(0);
            self.left_seg_pred[row..(row + b.h4).min(32)].fill(0);
            self.read_segment_id(b);
            return;
        }
        if seg.temporal_update {
            let ctx = (self.left_seg_pred[row] + self.above_seg_pred[col]) as usize;
            let used = self.msac.flag(&mut self.cdf.m.seg_pred[ctx]);
            if used {
                b.mi.segment_id = predicted;
            } else {
                self.read_segment_id(b);
            }
            self.above_seg_pred[col..col + b.w4].fill(used as u8);
            self.left_seg_pred[row..(row + b.h4).min(32)].fill(used as u8);
        } else {
            self.read_segment_id(b);
        }
    }

    pub fn read_skip(&mut self, b: &mut Block) {
        if self.ctx.segment_id_pre_skip && self.segment_feature(b.mi.segment_id, SEG_SKIP).is_some() {
            b.mi.skip = true;
            return;
        }
        let mut ctx = 0;
        if b.avail_u {
            ctx += self.f.mi_at(b.row - 1, b.col).skip as usize;
        }
        if b.avail_l {
            ctx += self.f.mi_at(b.row, b.col - 1).skip as usize;
        }
        b.mi.skip = self.msac.flag(&mut self.cdf.m.skip[ctx]);
    }

    pub fn read_cdef(&mut self, b: &Block) {
        if b.mi.skip || self.ctx.coded_lossless || !self.seq.cdef || self.hdr.allow_intrabc {
            return;
        }
        let (r, c) = (b.row / 16, b.col / 16);
        let at = r * self.f.cdef_cols + c;
        if self.f.cdef_idx[at] == -1 {
            let value = self.msac.literal(self.hdr.cdef_bits) as i8;
            for y in 0..b.h4.div_ceil(16) {
                for x in 0..b.w4.div_ceil(16) {
                    let i = (r + y) * self.f.cdef_cols + c + x;
                    if let Some(v) = self.f.cdef_idx.get_mut(i) {
                        *v = value;
                    }
                }
            }
        }
    }

    pub fn read_delta_q(&mut self, b: &Block) {
        let sb = if self.seq.use_128 { BLOCK_128X128 } else { BLOCK_64X64 };
        if (b.size == sb && b.mi.skip) || !self.read_deltas {
            return;
        }
        let mut abs = self.msac.symbol(&mut self.cdf.m.delta_q) as i32;
        if abs == 3 {
            let bits = self.msac.literal(3) + 1;
            abs = self.msac.literal(bits) as i32 + (1 << bits) + 1;
        }
        if abs != 0 {
            let value = if self.msac.bit() == 1 { -abs } else { abs };
            self.current_q = (self.current_q + (value << self.hdr.delta_q_res)).clamp(1, 255);
        }
    }

    pub fn read_delta_lf(&mut self, b: &Block) {
        let sb = if self.seq.use_128 { BLOCK_128X128 } else { BLOCK_64X64 };
        if !(self.read_deltas && self.hdr.delta_lf_present) || (b.size == sb && b.mi.skip) {
            return;
        }
        let count = if self.hdr.delta_lf_multi { if self.f.num_planes > 1 { 4 } else { 2 } } else { 1 };
        for i in 0..count {
            let cdf = &mut self.cdf.m.delta_lf[if self.hdr.delta_lf_multi { i + 1 } else { 0 }];
            let mut abs = self.msac.symbol(cdf) as i32;
            if abs == 3 {
                let bits = self.msac.literal(3) + 1;
                abs = self.msac.literal(bits) as i32 + (1 << bits) + 1;
            }
            if abs != 0 {
                let value = if self.msac.bit() == 1 { -abs } else { abs };
                self.delta_lf[i] = (self.delta_lf[i] + (value << self.hdr.delta_lf_res)).clamp(-63, 63);
            }
        }
    }

    fn palette_mode_info(&mut self, b: &mut Block) {
        let size_ctx = (b.w4.trailing_zeros() + b.h4.trailing_zeros() - 2) as usize;
        let depth = self.f.bit_depth;
        if b.mi.y_mode == DC_PRED {
            let mut ctx = 0;
            if b.avail_u && self.f.mi_at(b.row - 1, b.col).palette_size[0] > 0 {
                ctx += 1;
            }
            if b.avail_l && self.f.mi_at(b.row, b.col - 1).palette_size[0] > 0 {
                ctx += 1;
            }
            if self.msac.flag(&mut self.cdf.m.palette_y[size_ctx][ctx]) {
                let n = self.msac.symbol(&mut self.cdf.m.palette_size[0][size_ctx]) + 2;
                b.mi.palette_size[0] = n as u8;
                b.mi.palette[0] = self.palette_colors(b, 0, n);
            }
        }
        if b.has_chroma && b.mi.uv_mode == DC_PRED {
            let ctx = (b.mi.palette_size[0] > 0) as usize;
            if self.msac.flag(&mut self.cdf.m.palette_uv[ctx]) {
                let n = self.msac.symbol(&mut self.cdf.m.palette_size[1][size_ctx]) + 2;
                b.mi.palette_size[1] = n as u8;
                b.mi.palette[1] = self.palette_colors(b, 1, n);
                // The second chroma plane's colours are coded on their own.
                let max = 1i32 << depth;
                let mut v = [0u16; 8];
                if self.msac.bit() == 1 {
                    let bits = depth - 4 + self.msac.literal(2);
                    v[0] = self.msac.literal(depth) as u16;
                    for i in 1..n {
                        let mut delta = self.msac.literal(bits) as i32;
                        if delta != 0 && self.msac.bit() == 1 {
                            delta = -delta;
                        }
                        let mut value = i32::from(v[i - 1]) + delta;
                        if value < 0 {
                            value += max;
                        }
                        if value >= max {
                            value -= max;
                        }
                        v[i] = value.clamp(0, max - 1) as u16;
                    }
                } else {
                    for value in v.iter_mut().take(n) {
                        *value = self.msac.literal(depth) as u16;
                    }
                }
                b.v_palette = v;
            }
        }
    }

    /// The colours of the luma (`plane` 0) or first chroma palette, coded against the neighbours' colours.
    fn palette_colors(&mut self, b: &Block, plane: usize, n: usize) -> [u16; 8] {
        let depth = self.f.bit_depth;
        let above: &[u16] = if !(b.row * 4).is_multiple_of(64) && b.avail_u {
            let m = self.f.mi_at(b.row - 1, b.col);
            &m.palette[plane][..m.palette_size[plane] as usize]
        } else {
            &[]
        };
        let left: &[u16] = if b.avail_l {
            let m = self.f.mi_at(b.row, b.col - 1);
            &m.palette[plane][..m.palette_size[plane] as usize]
        } else {
            &[]
        };
        let mut cache = [0u16; 16];
        let mut len = 0;
        let (mut a, mut l) = (0, 0);
        let mut push = |v: u16| {
            if len == 0 || v != cache[len - 1] {
                cache[len] = v;
                len += 1;
            }
        };
        while a < above.len() && l < left.len() {
            if left[l] < above[a] {
                push(left[l]);
                l += 1;
            } else {
                push(above[a]);
                if left[l] == above[a] {
                    l += 1;
                }
                a += 1;
            }
        }
        above[a..].iter().chain(&left[l..]).for_each(|&v| push(v));

        let mut colors = [0u16; 8];
        let mut i = 0;
        for &c in &cache[..len] {
            if i >= n {
                break;
            }
            if self.msac.bit() == 1 {
                colors[i] = c;
                i += 1;
            }
        }
        if i < n {
            colors[i] = self.msac.literal(depth) as u16;
            i += 1;
        }
        if i < n {
            let mut bits = depth - 3 + self.msac.literal(2);
            let luma = (plane == 0) as i32;
            while i < n {
                let delta = self.msac.literal(bits) as i32 + luma;
                let value = (i32::from(colors[i - 1]) + delta).clamp(0, (1 << depth) - 1);
                colors[i] = value as u16;
                let range = (1 << depth) - value - luma;
                bits = bits.min(ceil_log2(range as u32));
                i += 1;
            }
        }
        colors[..n].sort_unstable();
        colors
    }

    fn palette_tokens(&mut self, b: &mut Block) {
        let (mut bw, mut bh) = (b.w4 * 4, b.h4 * 4);
        let mut on_w = bw.min((self.f.mi_cols - b.col) * 4);
        let mut on_h = bh.min((self.f.mi_rows - b.row) * 4);
        if b.mi.palette_size[0] > 0 {
            let n = b.mi.palette_size[0] as usize;
            self.palette_map(0, n, bw, bh, on_w, on_h);
        }
        if b.mi.palette_size[1] > 0 {
            let n = b.mi.palette_size[1] as usize;
            bw >>= self.f.sx;
            bh >>= self.f.sy;
            on_w >>= self.f.sx;
            on_h >>= self.f.sy;
            if bw < 4 {
                bw += 2;
                on_w += 2;
            }
            if bh < 4 {
                bh += 2;
                on_h += 2;
            }
            self.palette_map(1, n, bw, bh, on_w, on_h);
        }
    }

    fn palette_map(&mut self, plane: usize, n: usize, bw: usize, bh: usize, on_w: usize, on_h: usize) {
        let mut map = std::mem::take(&mut self.color_map[plane]);
        map[0] = self.msac.uniform(n as u32) as u8;
        for i in 1..on_h + on_w - 1 {
            let first = i.min(on_w - 1);
            let last = i.saturating_sub(on_h - 1);
            for c in (last..=first).rev() {
                let r = i - c;
                let mut scores = [0u32; 8];
                let mut order: [u8; 8] = [0, 1, 2, 3, 4, 5, 6, 7];
                if c > 0 {
                    scores[map[r * 64 + c - 1] as usize] += 2;
                }
                if r > 0 && c > 0 {
                    scores[map[(r - 1) * 64 + c - 1] as usize] += 1;
                }
                if r > 0 {
                    scores[map[(r - 1) * 64 + c] as usize] += 2;
                }
                for i in 0..3 {
                    let (mut best, mut at) = (scores[i], i);
                    #[allow(clippy::needless_range_loop)]
                    for j in i + 1..n {
                        if scores[j] > best {
                            best = scores[j];
                            at = j;
                        }
                    }
                    if at != i {
                        let color = order[at];
                        for k in (i + 1..=at).rev() {
                            scores[k] = scores[k - 1];
                            order[k] = order[k - 1];
                        }
                        scores[i] = best;
                        order[i] = color;
                    }
                }
                let hash = (scores[0] + 2 * scores[1] + 2 * scores[2]) as usize;
                let ctx = [0usize, 0, 0, 0, 0, 4, 3, 2, 1][hash.min(8)];
                let symbol = self.msac.symbol(&mut self.cdf.m.color_map[plane][n - 2][ctx][..n]);
                map[r * 64 + c] = order[symbol];
            }
        }
        for r in 0..on_h {
            let v = map[r * 64 + on_w - 1];
            map[r * 64 + on_w..r * 64 + bw].fill(v);
        }
        for r in on_h..bh {
            map.copy_within((on_h - 1) * 64..(on_h - 1) * 64 + bw, r * 64);
        }
        self.color_map[plane] = map;
    }

    fn block_tx_size(&mut self, b: &mut Block) {
        let select = self.hdr.tx_mode == 2;
        if select && b.size > BLOCK_4X4 && b.mi.is_inter && !b.mi.skip && !b.lossless {
            let max = max_rect_tx(b.size);
            let (step_w, step_h) = (TX_W[max] / 4, TX_H[max] / 4);
            for y in (0..b.h4).step_by(step_h) {
                for x in (0..b.w4).step_by(step_w) {
                    self.var_tx_size(b, b.row + y, b.col + x, max, 0);
                }
            }
        } else {
            self.read_tx_size(b, !b.mi.skip || !b.mi.is_inter);
            b.mi.inter_tx = b.mi.tx_size;
        }
    }

    fn above_tx_width(&self, b: &Block, row: usize, col: usize) -> usize {
        if row == b.row {
            if !b.avail_u {
                return 64;
            }
            let m = self.f.mi_at(row - 1, col);
            if m.skip && m.is_inter {
                return BLOCK_W4[m.size as usize] * 4;
            }
        }
        TX_W[self.f.mi_at(row - 1, col).inter_tx as usize]
    }

    fn left_tx_height(&self, b: &Block, row: usize, col: usize) -> usize {
        if col == b.col {
            if !b.avail_l {
                return 64;
            }
            let m = self.f.mi_at(row, col - 1);
            if m.skip && m.is_inter {
                return BLOCK_H4[m.size as usize] * 4;
            }
        }
        TX_H[self.f.mi_at(row, col - 1).inter_tx as usize]
    }

    fn read_tx_size(&mut self, b: &mut Block, allow_select: bool) {
        if b.lossless {
            b.mi.tx_size = TX_4X4 as u8;
            return;
        }
        let max = max_rect_tx(b.size);
        let depth = MAX_TX_DEPTH[b.size];
        let mut tx = max;
        if b.size > BLOCK_4X4 && allow_select && self.hdr.tx_mode == 2 {
            let (mw, mh) = (TX_W[max], TX_H[max]);
            let above = if b.avail_u && self.f.mi_at(b.row - 1, b.col).is_inter {
                BLOCK_W4[self.f.mi_at(b.row - 1, b.col).size as usize] * 4
            } else if b.avail_u {
                self.above_tx_width(b, b.row, b.col)
            } else {
                0
            };
            let left = if b.avail_l && self.f.mi_at(b.row, b.col - 1).is_inter {
                BLOCK_H4[self.f.mi_at(b.row, b.col - 1).size as usize] * 4
            } else if b.avail_l {
                self.left_tx_height(b, b.row, b.col)
            } else {
                0
            };
            let ctx = (above >= mw) as usize + (left >= mh) as usize;
            let category = depth.min(4) - 1;
            let symbols = if category == 0 { 2 } else { 3 };
            let steps = self.msac.symbol(&mut self.cdf.m.tx_depth[category][ctx][..symbols]);
            for _ in 0..steps {
                tx = split_tx(tx);
            }
        }
        b.mi.tx_size = tx as u8;
    }

    fn var_tx_size(&mut self, b: &mut Block, row: usize, col: usize, tx: usize, depth: usize) {
        if row >= self.f.mi_rows || col >= self.f.mi_cols {
            return;
        }
        let split = if tx == TX_4X4 || depth == 2 {
            false
        } else {
            let above = (self.above_tx_width(b, row, col) < TX_W[tx]) as usize;
            let left = (self.left_tx_height(b, row, col) < TX_H[tx]) as usize;
            let size = 64.min(b.w4.max(b.h4) * 4);
            let max = tx_square(tx_size(size, size));
            let mut ctx = (tx_square_up(tx) != max && max > TX_8X8) as usize;
            ctx += (4 - max) * 2;
            self.msac.flag(&mut self.cdf.m.txfm_split[ctx][above + left])
        };
        let (w4, h4) = (TX_W[tx] / 4, TX_H[tx] / 4);
        if split {
            let sub = split_tx(tx);
            let (step_w, step_h) = (TX_W[sub] / 4, TX_H[sub] / 4);
            for y in (0..h4).step_by(step_h) {
                for x in (0..w4).step_by(step_w) {
                    self.var_tx_size(b, row + y, col + x, sub, depth + 1);
                }
            }
        } else {
            for y in row..(row + h4).min(self.f.mi_rows) {
                for x in col..(col + w4).min(self.f.mi_cols) {
                    self.f.mi_at_mut(y, x).inter_tx = tx as u8;
                }
            }
            b.mi.tx_size = tx as u8;
        }
    }
}

fn line_of(n: usize) -> [Vec<u8>; 3] {
    [vec![0; n], vec![0; n], vec![0; n]]
}

pub fn is_directional(mode: u8) -> bool {
    (V_PRED..=D67_PRED).contains(&mode)
}

fn ceil_log2(x: u32) -> u32 {
    if x < 2 { 0 } else { 32 - (x - 1).leading_zeros() }
}

fn neg_deinterleave(diff: i32, reference: i32, max: i32) -> i32 {
    if reference == 0 {
        return diff;
    }
    if reference >= max - 1 {
        return max - diff - 1;
    }
    let near = if 2 * reference < max { reference } else { max - reference - 1 };
    if diff <= 2 * near {
        if diff & 1 != 0 { reference + ((diff + 1) >> 1) } else { reference - (diff >> 1) }
    } else if 2 * reference < max {
        diff
    } else {
        max - (diff + 1)
    }
}
