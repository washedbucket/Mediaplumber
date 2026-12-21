//! Inter prediction of a block: motion compensation from reference frames, warped and overlapped motion, and the
//! compound and inter-intra blends (specification 7.11.3).

use super::consts::*;
use super::frame::{Mi, Plane};
use super::spec_tables::{OBMC_MASKS, SUBPEL_FILTERS};
use super::tile::{Block, Tile};
use super::warp::{Warp, estimate, shear};
use super::wedge::wedge_mask;

/// Scratch space for one prediction.
pub struct InterBuffers {
    pub pred: [Vec<i32>; 2],
    temp: Vec<i32>,
    mask: Vec<u8>,
    mask_stride: usize,
    local: Option<([i32; 6], [i32; 4])>,
}

impl InterBuffers {
    pub fn new() -> InterBuffers {
        InterBuffers {
            pred: [vec![0; 128 * 128], vec![0; 128 * 128]],
            temp: vec![0; (2 * 128 + 16) * 128],
            mask: vec![0; 128 * 128],
            mask_stride: 128,
            local: None,
        }
    }
}

const WEIGHTS_1D: [u8; 32] =
    [60, 52, 45, 39, 34, 30, 26, 22, 19, 17, 15, 13, 11, 10, 8, 7, 6, 6, 5, 4, 4, 3, 3, 2, 2, 2, 2, 1, 1, 1, 1, 1];

/// Where a prediction starts in the reference and how far each sample moves, in 1/1024 of a sample.
struct Motion {
    x: i64,
    y: i64,
    step_x: i64,
    step_y: i64,
    last_x: i64,
    last_y: i64,
}

struct Filter {
    x: usize,
    y: usize,
    round0: u32,
    round1: u32,
}

fn filter_index(kind: u8, length: usize) -> usize {
    match kind {
        0 | 2 if length <= 4 => 4,
        1 if length <= 4 => 5,
        k => k as usize,
    }
}

/// The separable eight tap filter over the reference.
fn convolve(source: &Plane, m: &Motion, f: &Filter, w: usize, h: usize, temp: &mut [i32], out: &mut [i32]) {
    plumb_simd::run(|| convolve_any(source, m, f, w, h, temp, out));
}

#[inline(always)]
fn convolve_any(source: &Plane, m: &Motion, f: &Filter, w: usize, h: usize, temp: &mut [i32], out: &mut [i32]) {
    let rows = (((h - 1) as i64 * m.step_y + 1023) >> 10) as usize + 8;
    let top = (m.y >> 10) - 3;
    for r in 0..rows {
        let line = source.row((top + r as i64).clamp(0, m.last_y) as usize);
        let out = &mut temp[r * w..(r + 1) * w];
        let mut position = m.x;
        // Without scaling every column has the same taps, so neighbouring columns are filtered side by side.
        let left = (m.x >> 10) - 3;
        if m.step_x == 1024 && left >= 0 && left + w as i64 + 6 <= m.last_x {
            let taps = &SUBPEL_FILTERS[f.x][((m.x >> 6) & 15) as usize];
            let pixels = &line[left as usize..][..w + 7];
            let columns: [_; 8] = std::array::from_fn(|t| &pixels[t..][..w]);
            for (c, v) in out.iter_mut().enumerate() {
                let mut sum = 0;
                for t in 0..8 {
                    sum += i32::from(taps[t]) * i32::from(columns[t][c]);
                }
                *v = round2(sum, f.round0);
            }
            continue;
        }
        for v in out {
            let taps = &SUBPEL_FILTERS[f.x][((position >> 6) & 15) as usize];
            let first = (position >> 10) - 3;
            let sum: i32 = if first >= 0 && first + 7 <= m.last_x {
                let window = &line[first as usize..first as usize + 8];
                window.iter().zip(taps).map(|(&s, &t)| i32::from(s) * i32::from(t)).sum()
            } else {
                (0..8)
                    .map(|t| i32::from(taps[t]) * i32::from(line[(first + t as i64).clamp(0, m.last_x) as usize]))
                    .sum()
            };
            *v = round2(sum, f.round0);
            position += m.step_x;
        }
    }
    for r in 0..h {
        let position = (m.y & 1023) + m.step_y * r as i64;
        let taps = &SUBPEL_FILTERS[f.y][((position >> 6) & 15) as usize];
        let base = (position >> 10) as usize;
        let columns: [&[i32]; 8] = std::array::from_fn(|t| &temp[(base + t) * w..][..w]);
        for (c, v) in out[r * w..][..w].iter_mut().enumerate() {
            let mut sum = 0;
            for t in 0..8 {
                sum += i32::from(taps[t]) * columns[t][c];
            }
            *v = round2(sum, f.round1);
        }
    }
}

impl Tile<'_> {
    fn rounding(&self, compound: bool) -> (u32, u32) {
        let twelve = self.f.bit_depth == 12;
        let round0 = if twelve { 5 } else { 3 };
        let round1 = match (compound, twelve) {
            (true, _) => 7,
            (false, true) => 9,
            _ => 11,
        };
        (round0, round1)
    }

    /// Where the block at (`x`, `y`) of a plane lands in a reference of the given size.
    #[allow(clippy::too_many_arguments)]
    fn motion(&self, plane: usize, x: usize, y: usize, mv: [i16; 2], ref_width: usize, ref_height: usize) -> Motion {
        let (sx, sy) = if plane > 0 { (self.f.sx, self.f.sy) } else { (0, 0) };
        let (width, height) = (self.hdr.width as i64, self.hdr.height as i64);
        let x_scale = (((ref_width as i64) << 14) + width / 2) / width;
        let y_scale = (((ref_height as i64) << 14) + height / 2) / height;
        let start = |position: usize, mv: i16, sub: usize, scale: i64| {
            let original = ((position as i64) << 4) + ((2 * i64::from(mv)) >> sub) + 8;
            let v = original * scale - (8 << 14);
            let shifted = if v < 0 { -round2_i64(-v, 8) } else { round2_i64(v, 8) };
            shifted + 32
        };
        Motion {
            x: start(x, mv[1], sx, x_scale),
            y: start(y, mv[0], sy, y_scale),
            step_x: round2_i64(x_scale, 4),
            step_y: round2_i64(y_scale, 4),
            last_x: ((ref_width + sx) >> sx) as i64 - 1,
            last_y: ((ref_height + sy) >> sy) as i64 - 1,
        }
    }

    /// Fills `buffers.pred[list]` with the prediction from one reference of the block `m`.
    #[allow(clippy::too_many_arguments)]
    fn predict_from(
        &mut self,
        b: &Block,
        m: &Mi,
        list: usize,
        plane: usize,
        x: usize,
        y: usize,
        w: usize,
        h: usize,
        round: (u32, u32),
    ) {
        let (sx, sy) = if plane > 0 { (self.f.sx, self.f.sy) } else { (0, 0) };
        let reference = m.ref_frame[list];
        let buffers = &mut self.inter;
        let out = &mut buffers.pred[list];
        if m.intrabc {
            let mut motion = self.motion(plane, x, y, m.mv[list], self.hdr.width as usize, self.hdr.height as usize);
            motion.last_x = ((self.f.mi_cols * 4) >> sx) as i64 - 1;
            motion.last_y = ((self.f.mi_rows * 4) >> sy) as i64 - 1;
            let filter = Filter { x: 3, y: 3, round0: round.0, round1: round.1 };
            let buffers = &mut self.inter;
            convolve(&self.f.planes[plane], &motion, &filter, w, h, &mut buffers.temp, &mut buffers.pred[list]);
            return;
        }
        let slot = self.hdr.ref_idx[reference as usize - 1] as usize;
        let Some(source) = self.refs[slot].clone() else {
            out[..w * h].fill(0);
            return;
        };

        if w.min(h) >= 8 && !self.hdr.force_integer_mv {
            let warp = if b.mi.motion_mode == WARPED && buffers.local.is_some() {
                buffers.local
            } else if matches!(b.mi.y_mode, GLOBALMV | GLOBAL_GLOBALMV)
                && self.hdr.warps[reference as usize - 1].kind > 1
                && !self.ctx.is_scaled(reference as usize)
                && b.w4.min(b.h4) >= 2
            {
                let model = self.hdr.warps[reference as usize - 1].matrix;
                shear(&model).map(|s| (model, s))
            } else {
                None
            };
            if let Some((model, shear)) = warp {
                let warp = Warp {
                    source: &source.planes[plane],
                    last_x: ((source.upscaled_width + sx) >> sx) as i64 - 1,
                    last_y: ((source.height + sy) >> sy) as i64 - 1,
                    model,
                    shear,
                    sx,
                    sy,
                    round0: round.0,
                    round1: round.1,
                };
                warp.predict(x, y, w, h, out);
                return;
            }
        }

        let motion = self.motion(plane, x, y, m.mv[list], source.upscaled_width, source.height);
        let filter = Filter {
            x: filter_index(m.interp[1], w),
            y: filter_index(m.interp[0], h),
            round0: round.0,
            round1: round.1,
        };
        let buffers = &mut self.inter;
        convolve(&source.planes[plane], &motion, &filter, w, h, &mut buffers.temp, &mut buffers.pred[list]);
    }

    /// The motion prediction of every plane of an inter block.
    pub fn predict_inter(&mut self, b: &mut Block) {
        self.inter.local = None;
        if b.mi.motion_mode == WARPED {
            let mid_x = (b.col * 4 + b.w4 * 2) as i32 - 1;
            let mid_y = (b.row * 4 + b.h4 * 2) as i32 - 1;
            let samples = &b.stack.sample[..b.stack.samples.min(8)];
            self.inter.local = estimate(samples, mid_x, mid_y, b.mi.mv[0]).and_then(|m| shear(&m).map(|s| (m, s)));
        }
        let interintra = b.mi.ref_frame[1] == INTRA;
        for plane in 0..1 + 2 * b.has_chroma as usize {
            let (sx, sy) = if plane > 0 { (self.f.sx, self.f.sy) } else { (0, 0) };
            let width = ((b.w4 * 4) >> sx).max(4);
            let height = ((b.h4 * 4) >> sy).max(4);
            let base_x = (b.col >> sx) * 4;
            let base_y = (b.row >> sy) * 4;
            if interintra {
                self.predict_interintra_intra(b, plane, base_x, base_y, width, height);
            }

            // A chroma block shared by several luma blocks predicts each part with that block's vector.
            let back_rows = (plane > 0 && b.h4 == 1 && sy == 1) as usize;
            let back_cols = (plane > 0 && b.w4 == 1 && sx == 1) as usize;
            let mut shared = back_rows + back_cols > 0;
            for row in b.row - back_rows..=b.row {
                for col in b.col - back_cols..=b.col {
                    if self.f.mi_at(row, col).ref_frame[0] <= INTRA {
                        shared = false;
                    }
                }
            }
            if shared {
                let part_w = (b.w4 * 4) >> sx;
                let part_h = (b.h4 * 4) >> sy;
                for (r, y) in (0..height).step_by(part_h).enumerate() {
                    for (c, x) in (0..width).step_by(part_w).enumerate() {
                        let row = b.row - back_rows + r;
                        let col = b.col - back_cols + c;
                        self.predict_part(b, plane, base_x + x, base_y + y, part_w, part_h, row, col);
                    }
                }
            } else {
                self.predict_part(b, plane, base_x, base_y, width, height, b.row, b.col);
            }
        }
    }

    fn predict_interintra_intra(&mut self, b: &Block, plane: usize, x: usize, y: usize, w: usize, h: usize) {
        let (sx, sy) = if plane > 0 { (self.f.sx, self.f.sy) } else { (0, 0) };
        let mask = self.sb4 - 1;
        let (sub_row, sub_col) = ((b.row & mask) >> sy, (b.col & mask) >> sx);
        let done = |r: usize, c: usize| r < 34 && c < 34 && self.decoded[plane][r * 34 + c] != 0;
        let above_right = done(sub_row, sub_col + w / 4 + 1);
        let below_left = done(sub_row + h / 4 + 1, sub_col);
        let mode = [DC_PRED, V_PRED, H_PRED, SMOOTH_PRED][b.interintra.unwrap_or(0) as usize & 3];
        let have_left = if plane == 0 { b.avail_l } else { b.avail_l_chroma };
        let have_above = if plane == 0 { b.avail_u } else { b.avail_u_chroma };
        self.predict_intra(b, plane, x, y, have_left, have_above, above_right, below_left, mode, tx_size(w, h));
    }

    #[allow(clippy::too_many_arguments)]
    fn predict_part(
        &mut self,
        b: &Block,
        plane: usize,
        x: usize,
        y: usize,
        w: usize,
        h: usize,
        row: usize,
        col: usize,
    ) {
        let m = *self.f.mi_at(row, col);
        let compound = m.ref_frame[1] > INTRA;
        let interintra = b.mi.ref_frame[1] == INTRA;
        let round = self.rounding(compound);
        let post = 14 - (round.0 + round.1);
        for list in 0..1 + compound as usize {
            self.predict_from(b, &m, list, plane, x, y, w, h, round);
        }
        self.prepare_mask(b, plane, w, h, post);

        let depth = self.f.bit_depth;
        let max = (1i32 << depth) - 1;
        let (sx, sy) = if plane > 0 { (self.f.sx, self.f.sy) } else { (0, 0) };
        let weights = self.distance_weights(b.mi.ref_frame);
        let InterBuffers { pred, mask, mask_stride, .. } = &self.inter;
        let stride = *mask_stride;
        let subsampled = |i: usize, j: usize| -> i32 {
            // Wedge and difference masks are made at luma size.
            let (kx, ky) = (sx, sy);
            let (x0, y0) = (j << kx, i << ky);
            let mut sum = i32::from(mask[y0 * stride + x0]);
            if kx == 1 {
                sum += i32::from(mask[y0 * stride + x0 + 1]);
            }
            if ky == 1 {
                sum += i32::from(mask[(y0 + 1) * stride + x0]);
                if kx == 1 {
                    sum += i32::from(mask[(y0 + 1) * stride + x0 + 1]);
                }
            }
            round2(sum, (kx + ky) as u32)
        };
        let target = &mut self.f.planes[plane];
        for i in 0..h.min(target.rows.saturating_sub(y)) {
            let start = (y + i) * target.stride + x;
            let n = w.min(target.stride - x);
            for (j, pixel) in target.data[start..start + n].iter_mut().enumerate() {
                let p0 = pred[0][i * w + j];
                let value = if interintra {
                    let weight = if b.wedge_interintra { subsampled(i, j) } else { i32::from(mask[i * stride + j]) };
                    round2(weight * i32::from(*pixel) + (64 - weight) * round2(p0, post), 6)
                } else if !compound {
                    round2(p0, post)
                } else {
                    let p1 = pred[1][i * w + j];
                    match b.compound_type {
                        COMPOUND_AVERAGE => round2(p0 + p1, 1 + post),
                        COMPOUND_DISTANCE => round2(weights[0] * p0 + weights[1] * p1, 4 + post),
                        _ => {
                            let weight = subsampled(i, j);
                            round2(weight * p0 + (64 - weight) * p1, 6 + post)
                        }
                    }
                };
                *pixel = value.clamp(0, max) as u16;
            }
        }
        if b.mi.motion_mode == OBMC {
            self.overlap(b, plane, w, h);
        }
    }

    /// Builds the blend mask a block needs: wedges and difference weights once at luma size, the smooth inter-intra
    /// ramps for each plane.
    fn prepare_mask(&mut self, b: &Block, plane: usize, w: usize, h: usize, post: u32) {
        let interintra = b.mi.ref_frame[1] == INTRA;
        let buffers = &mut self.inter;
        if interintra && !b.wedge_interintra {
            buffers.mask_stride = w;
            let scale = 32 / w.max(h);
            for i in 0..h {
                for j in 0..w {
                    buffers.mask[i * w + j] = match b.interintra {
                        Some(1) => WEIGHTS_1D[i * scale],
                        Some(2) => WEIGHTS_1D[j * scale],
                        Some(3) => WEIGHTS_1D[i.min(j) * scale],
                        _ => 32,
                    };
                }
            }
            return;
        }
        if plane != 0 {
            return;
        }
        if interintra || (b.mi.ref_frame[1] > INTRA && b.compound_type == COMPOUND_WEDGE) {
            buffers.mask_stride = w;
            wedge_mask(w, h, b.wedge_index as usize, b.wedge_sign, &mut buffers.mask);
        } else if b.mi.ref_frame[1] > INTRA && b.compound_type == COMPOUND_DIFFWTD {
            buffers.mask_stride = w;
            let shift = self.f.bit_depth - 8 + post;
            for i in 0..w * h {
                let difference = round2((buffers.pred[0][i] - buffers.pred[1][i]).abs(), shift);
                let m = (38 + difference / 16).clamp(0, 64) as u8;
                buffers.mask[i] = if b.mask_type != 0 { 64 - m } else { m };
            }
        }
    }

    /// The weights of a distance compound: the nearer reference counts for more.
    fn distance_weights(&self, refs: [i8; 2]) -> [i32; 2] {
        if refs[1] <= INTRA {
            return [8, 8];
        }
        const WEIGHT: [[i32; 2]; 4] = [[2, 3], [2, 5], [2, 7], [1, 31]];
        const LOOKUP: [[i32; 2]; 4] = [[9, 7], [11, 5], [12, 4], [13, 3]];
        let [a, c] = self.ctx.ref_distance(refs);
        let (d0, d1) = (c.abs().min(31), a.abs().min(31));
        let order = (d0 <= d1) as usize;
        let mut i = 3;
        if d0 != 0 && d1 != 0 {
            i = 0;
            while i < 3 {
                let (c0, c1) = (WEIGHT[i][order], WEIGHT[i][1 - order]);
                if (order == 1 && d0 * c0 < d1 * c1) || (order == 0 && d0 * c0 > d1 * c1) {
                    break;
                }
                i += 1;
            }
        }
        [LOOKUP[i][order], LOOKUP[i][1 - order]]
    }

    /// Blends in what the vectors of the blocks above and to the left predict (specification 7.11.3.9).
    fn overlap(&mut self, b: &Block, plane: usize, w: usize, h: usize) {
        let (sx, sy) = if plane > 0 { (self.f.sx, self.f.sy) } else { (0, 0) };
        let small = plane > 0 && ((b.w4 * 4) >> sx).max(4) * ((b.h4 * 4) >> sy).max(4) < 64;
        if b.avail_u && !small {
            let limit = (b.w4.trailing_zeros() as usize).min(4);
            let pred_h = (b.h4 * 2).min(32) >> sy;
            let (mut count, mut col) = (0, b.col);
            while count < limit && col < self.f.mi_cols.min(b.col + b.w4) {
                let candidate = *self.f.mi_at(b.row - 1, (col | 1).min(self.f.mi_cols - 1));
                let step = BLOCK_W4[candidate.size as usize].clamp(2, 16);
                if candidate.ref_frame[0] > INTRA {
                    count += 1;
                    let pred_w = ((step * 4) >> sx).min(w);
                    let x = (col * 4) >> sx;
                    let y = (b.row * 4) >> sy;
                    self.overlap_from(b, &candidate, plane, x, y, pred_w, pred_h, true);
                }
                col += step;
            }
        }
        if b.avail_l {
            let limit = (b.h4.trailing_zeros() as usize).min(4);
            let pred_w = (b.w4 * 2).min(32) >> sx;
            let (mut count, mut row) = (0, b.row);
            while count < limit && row < self.f.mi_rows.min(b.row + b.h4) {
                let candidate = *self.f.mi_at((row | 1).min(self.f.mi_rows - 1), b.col - 1);
                let step = BLOCK_H4[candidate.size as usize].clamp(2, 16);
                if candidate.ref_frame[0] > INTRA {
                    count += 1;
                    let pred_h = ((step * 4) >> sy).min(h);
                    let x = (b.col * 4) >> sx;
                    let y = (row * 4) >> sy;
                    self.overlap_from(b, &candidate, plane, x, y, pred_w, pred_h, false);
                }
                row += step;
            }
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn overlap_from(
        &mut self,
        b: &Block,
        candidate: &Mi,
        plane: usize,
        x: usize,
        y: usize,
        w: usize,
        h: usize,
        above: bool,
    ) {
        if w == 0 || h == 0 {
            return;
        }
        let round = self.rounding(false);
        let post = 14 - (round.0 + round.1);
        // The neighbour's own motion, without the current block's warping.
        let mut own = b.clone();
        own.mi.motion_mode = SIMPLE;
        own.mi.y_mode = NEWMV;
        self.predict_from(&own, candidate, 0, plane, x, y, w, h, round);
        let length = if above { h } else { w };
        let max = (1i32 << self.f.bit_depth) - 1;
        let pred = &self.inter.pred[0];
        let target = &mut self.f.planes[plane];
        for i in 0..h.min(target.rows.saturating_sub(y)) {
            let start = (y + i) * target.stride + x;
            let n = w.min(target.stride.saturating_sub(x));
            for (j, pixel) in target.data[start..start + n].iter_mut().enumerate() {
                let keep = i32::from(OBMC_MASKS[length + if above { i } else { j }]);
                let other = round2(pred[i * w + j], post).clamp(0, max);
                *pixel = round2(keep * i32::from(*pixel) + (64 - keep) * other, 6) as u16;
            }
        }
    }
}
