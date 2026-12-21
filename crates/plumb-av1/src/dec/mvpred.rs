//! Predicting motion vectors from the blocks around and from earlier frames (specification 7.10.2), and finding the
//! samples a local warp is fitted to (7.10.4).

use super::consts::*;
use super::setup::project_mv;
use super::tile::{Block, Tile};

const MAX_STACK: usize = 8;
const NEAREST_WEIGHT: u32 = 640;

type Mv = [i16; 2];

#[derive(Clone, Default)]
pub struct MvStack {
    pub found: usize,
    pub mvs: [[Mv; 2]; MAX_STACK],
    weight: [u32; MAX_STACK],
    pub global: [Mv; 2],
    pub new_mv_context: usize,
    pub ref_mv_context: usize,
    pub zero_mv_context: usize,
    pub drl_context: [usize; MAX_STACK],
    new_count: usize,
    matched: bool,
    id_count: [usize; 2],
    id_mvs: [[Mv; 2]; 2],
    diff_count: [usize; 2],
    diff_mvs: [[Mv; 2]; 2],
    pub samples: usize,
    scanned: usize,
    /// Row and column of a sample and where its vector points, in eighths of a sample.
    pub sample: [[i32; 4]; 8],
}

impl MvStack {
    fn add(&mut self, pair: [Mv; 2], compound: bool, weight: u32) {
        let same = |a: &[Mv; 2]| a[0] == pair[0] && (!compound || a[1] == pair[1]);
        if let Some(i) = self.mvs[..self.found].iter().position(same) {
            self.weight[i] += weight;
        } else if self.found < MAX_STACK {
            self.mvs[self.found] = pair;
            self.weight[self.found] = weight;
            self.found += 1;
        }
    }

    /// Stable sort by falling weight of one part of the stack.
    fn sort(&mut self, from: usize, to: usize) {
        for i in from + 1..to {
            let mut j = i;
            while j > from && self.weight[j - 1] < self.weight[j] {
                self.weight.swap(j - 1, j);
                self.mvs.swap(j - 1, j);
                j -= 1;
            }
        }
    }
}

fn has_new_mv(mode: u8) -> bool {
    matches!(mode, NEWMV | NEW_NEWMV | NEAR_NEWMV | NEW_NEARMV | NEAREST_NEWMV | NEW_NEARESTMV)
}

impl Tile<'_> {
    fn lower_precision(&self, mv: &mut Mv) {
        if self.hdr.allow_high_precision_mv {
            return;
        }
        for v in mv {
            if self.hdr.force_integer_mv {
                let whole = (i32::from(v.unsigned_abs()) + 3) >> 3;
                *v = (i32::from(v.signum()) * (whole << 3)) as i16;
            } else if *v & 1 != 0 {
                *v -= v.signum();
            }
        }
    }

    /// The vector global motion gives the middle of the block.
    fn global_mv(&self, b: &Block, reference: i8) -> Mv {
        if reference <= INTRA {
            return [0, 0];
        }
        let warp = &self.hdr.warps[reference as usize - 1];
        let gm = &warp.matrix;
        let mut mv = match warp.kind {
            0 => return [0, 0],
            1 => [(gm[0] >> (WARPEDMODEL_PREC_BITS - 3)) as i16, (gm[1] >> (WARPEDMODEL_PREC_BITS - 3)) as i16],
            _ => {
                let x = (b.col * 4 + b.w4 * 2) as i64 - 1;
                let y = (b.row * 4 + b.h4 * 2) as i64 - 1;
                let one = 1i64 << WARPEDMODEL_PREC_BITS;
                let xc = (i64::from(gm[2]) - one) * x + i64::from(gm[3]) * y + i64::from(gm[0]);
                let yc = i64::from(gm[4]) * x + (i64::from(gm[5]) - one) * y + i64::from(gm[1]);
                let part = |v: i64| {
                    let high = self.hdr.allow_high_precision_mv;
                    let shift = WARPEDMODEL_PREC_BITS - if high { 3 } else { 2 };
                    let magnitude = round2_i64(v.abs(), shift) * if high { 1 } else { 2 };
                    (if v < 0 { -magnitude } else { magnitude }).clamp(-32768, 32767) as i16
                };
                [part(yc), part(xc)]
            }
        };
        self.lower_precision(&mut mv);
        mv
    }

    fn global_applies(&self, mode: u8, size: u8, reference: i8) -> bool {
        matches!(mode, GLOBALMV | GLOBAL_GLOBALMV)
            && reference > INTRA
            && self.hdr.warps[reference as usize - 1].kind > 1
            && BLOCK_W4[size as usize].min(BLOCK_H4[size as usize]) >= 2
    }

    fn add_candidate(&mut self, b: &mut Block, row: usize, col: usize, compound: bool, weight: u32) {
        let m = *self.f.mi_at(row, col);
        if !m.is_inter {
            return;
        }
        let lists: &[usize] = if compound { &[0] } else { &[0, 1] };
        for &list in lists {
            let matches = if compound { m.ref_frame == b.mi.ref_frame } else { m.ref_frame[list] == b.mi.ref_frame[0] };
            if !matches {
                continue;
            }
            let mut pair = [[0; 2]; 2];
            #[allow(clippy::needless_range_loop)]
            for i in 0..1 + compound as usize {
                pair[i] = if self.global_applies(m.y_mode, m.size, b.mi.ref_frame[i]) {
                    b.stack.global[i]
                } else {
                    m.mv[if compound { i } else { list }]
                };
                self.lower_precision(&mut pair[i]);
            }
            if has_new_mv(m.y_mode) {
                b.stack.new_count += 1;
            }
            b.stack.matched = true;
            b.stack.add(pair, compound, weight);
        }
    }

    fn scan_row(&mut self, b: &mut Block, mut delta_row: isize, compound: bool) {
        let end = b.w4.min(self.f.mi_cols - b.col).min(16);
        let mut delta_col = 0;
        if delta_row.abs() > 1 {
            delta_row += (b.row & 1) as isize;
            delta_col = 1 - (b.col & 1);
        }
        let mut i = 0;
        while i < end {
            let row = b.row as isize + delta_row;
            let col = b.col + delta_col + i;
            if !self.is_inside(row, col as isize) {
                break;
            }
            let row = row as usize;
            let mut len = b.w4.min(BLOCK_W4[self.f.mi_at(row, col).size as usize]);
            if delta_row.abs() > 1 {
                len = len.max(2);
            }
            if b.w4 >= 16 {
                len = len.max(4);
            }
            self.add_candidate(b, row, col, compound, 2 * len as u32);
            i += len;
        }
    }

    fn scan_col(&mut self, b: &mut Block, mut delta_col: isize, compound: bool) {
        let end = b.h4.min(self.f.mi_rows - b.row).min(16);
        let mut delta_row = 0;
        if delta_col.abs() > 1 {
            delta_row = 1 - (b.row & 1);
            delta_col += (b.col & 1) as isize;
        }
        let mut i = 0;
        while i < end {
            let row = b.row + delta_row + i;
            let col = b.col as isize + delta_col;
            if !self.is_inside(row as isize, col) {
                break;
            }
            let col = col as usize;
            let mut len = b.h4.min(BLOCK_H4[self.f.mi_at(row, col).size as usize]);
            if delta_col.abs() > 1 {
                len = len.max(2);
            }
            if b.h4 >= 16 {
                len = len.max(4);
            }
            self.add_candidate(b, row, col, compound, 2 * len as u32);
            i += len;
        }
    }

    /// The position at an offset from the block, if it is in the tile and has been decoded.
    fn decoded_position(&self, b: &Block, delta_row: isize, delta_col: isize) -> Option<(usize, usize)> {
        let (row, col) = (b.row as isize + delta_row, b.col as isize + delta_col);
        if !self.is_inside(row, col) || row >= self.f.mi_rows as isize || col >= self.f.mi_cols as isize {
            return None;
        }
        let (row, col) = (row as usize, col as usize);
        (self.f.mi_at(row, col).size != u8::MAX).then_some((row, col))
    }

    fn scan_point(&mut self, b: &mut Block, delta_row: isize, delta_col: isize, compound: bool) {
        if let Some((row, col)) = self.decoded_position(b, delta_row, delta_col) {
            self.add_candidate(b, row, col, compound, 4);
        }
    }

    fn temporal_candidate(&mut self, b: &mut Block, delta_row: isize, delta_col: isize, compound: bool) {
        let row = (b.row as isize + delta_row) | 1;
        let col = (b.col as isize + delta_col) | 1;
        if !self.is_inside(row, col) || row >= self.f.mi_rows as isize || col >= self.f.mi_cols as isize {
            return;
        }
        let first = delta_row == 0 && delta_col == 0;
        if first {
            b.stack.zero_mv_context = 1;
        }
        let at = (row as usize >> 1) * (self.f.mi_cols >> 1) + (col as usize >> 1);
        let Some(&(saved, span)) = self.ctx.motion_field.get(at) else { return };
        if span == 0 {
            return;
        }
        let mut pair = [[0; 2]; 2];
        #[allow(clippy::needless_range_loop)]
        for i in 0..1 + compound as usize {
            let [distance, _] = self.ctx.ref_distance([b.mi.ref_frame[i], b.mi.ref_frame[i]]);
            pair[i] = project_mv(saved, -distance, span);
            self.lower_precision(&mut pair[i]);
        }
        if first {
            let far = (0..1 + compound as usize)
                .any(|i| (0..2).any(|c| (i32::from(pair[i][c]) - i32::from(b.stack.global[i][c])).abs() >= 16));
            b.stack.zero_mv_context = far as usize;
        }
        b.stack.add(pair, compound, 2);
    }

    fn temporal_scan(&mut self, b: &mut Block, compound: bool) {
        let step_w = if b.w4 >= 16 { 4 } else { 2 };
        let step_h = if b.h4 >= 16 { 4 } else { 2 };
        for y in (0..b.h4.min(16)).step_by(step_h) {
            for x in (0..b.w4.min(16)).step_by(step_w) {
                self.temporal_candidate(b, y as isize, x as isize, compound);
            }
        }
        if (2..16).contains(&b.h4) && (2..16).contains(&b.w4) {
            let (w, h) = (b.w4 as isize, b.h4 as isize);
            for (y, x) in [(h, -2), (h, w), (h - 2, w)] {
                let row = (b.row & 15) as isize + y;
                let col = (b.col & 15) as isize + x;
                if (0..16).contains(&row) && (0..16).contains(&col) {
                    self.temporal_candidate(b, y, x, compound);
                }
            }
        }
    }

    fn extra_candidate(&mut self, b: &mut Block, row: usize, col: usize, compound: bool) {
        let m = *self.f.mi_at(row, col);
        let bias = self.ctx.sign_bias;
        for list in 0..2 {
            let reference = m.ref_frame[list];
            if reference <= INTRA {
                continue;
            }
            let s = &mut b.stack;
            let flip = |mv: Mv, target: i8| {
                if bias[reference as usize] != bias[target as usize] { [-mv[0], -mv[1]] } else { mv }
            };
            if compound {
                for i in 0..2 {
                    if reference == b.mi.ref_frame[i] && s.id_count[i] < 2 {
                        s.id_mvs[i][s.id_count[i]] = m.mv[list];
                        s.id_count[i] += 1;
                    } else if s.diff_count[i] < 2 {
                        s.diff_mvs[i][s.diff_count[i]] = flip(m.mv[list], b.mi.ref_frame[i]);
                        s.diff_count[i] += 1;
                    }
                }
            } else {
                let mv = flip(m.mv[list], b.mi.ref_frame[0]);
                if !s.mvs[..s.found].iter().any(|p| p[0] == mv) {
                    s.mvs[s.found][0] = mv;
                    s.weight[s.found] = 2;
                    s.found += 1;
                }
            }
        }
    }

    fn extra_search(&mut self, b: &mut Block, compound: bool) {
        let w = b.w4.min(16).min(self.f.mi_cols - b.col);
        let h = b.h4.min(16).min(self.f.mi_rows - b.row);
        let count = w.min(h);
        for pass in 0..2 {
            let mut i = 0;
            while i < count && b.stack.found < 2 {
                let (row, col) = if pass == 0 {
                    (b.row as isize - 1, (b.col + i) as isize)
                } else {
                    ((b.row + i) as isize, b.col as isize - 1)
                };
                if !self.is_inside(row, col) {
                    break;
                }
                let (row, col) = (row as usize, col as usize);
                self.extra_candidate(b, row, col, compound);
                let size = self.f.mi_at(row, col).size as usize;
                i += if pass == 0 { BLOCK_W4[size] } else { BLOCK_H4[size] };
            }
        }
        let s = &mut b.stack;
        if compound {
            let mut combined = [[[0i16; 2]; 2]; 2];
            #[allow(clippy::needless_range_loop)]
            for i in 0..2 {
                let mut n = 0;
                for j in 0..s.id_count[i] {
                    combined[n][i] = s.id_mvs[i][j];
                    n += 1;
                }
                let mut j = 0;
                while j < s.diff_count[i] && n < 2 {
                    combined[n][i] = s.diff_mvs[i][j];
                    n += 1;
                    j += 1;
                }
                while n < 2 {
                    combined[n][i] = s.global[i];
                    n += 1;
                }
            }
            if s.found == 1 {
                s.mvs[1] = if combined[0] == s.mvs[0] { combined[1] } else { combined[0] };
                s.weight[1] = 2;
            } else {
                #[allow(clippy::needless_range_loop)]
                for i in 0..2 {
                    s.mvs[i] = combined[i];
                    s.weight[i] = 2;
                }
            }
            s.found = 2;
        } else {
            for i in s.found..2 {
                s.mvs[i][0] = s.global[0];
            }
        }
    }

    pub fn find_mv_stack(&mut self, b: &mut Block, compound: bool) {
        b.stack = MvStack::default();
        for i in 0..1 + compound as usize {
            b.stack.global[i] = self.global_mv(b, b.mi.ref_frame[i]);
        }
        let large = b.w4.max(b.h4) <= 16;
        b.stack.matched = false;
        self.scan_row(b, -1, compound);
        let mut above = std::mem::take(&mut b.stack.matched);
        self.scan_col(b, -1, compound);
        let mut left = std::mem::take(&mut b.stack.matched);
        if large {
            self.scan_point(b, -1, b.w4 as isize, compound);
        }
        above |= std::mem::take(&mut b.stack.matched);
        let close = above as usize + left as usize;
        let nearest = b.stack.found;
        let new_count = b.stack.new_count;
        b.stack.weight[..nearest].iter_mut().for_each(|w| *w += NEAREST_WEIGHT);
        if self.hdr.use_ref_frame_mvs {
            self.temporal_scan(b, compound);
        }
        b.stack.matched = false;
        self.scan_point(b, -1, -1, compound);
        above |= std::mem::take(&mut b.stack.matched);
        self.scan_row(b, -3, compound);
        above |= std::mem::take(&mut b.stack.matched);
        self.scan_col(b, -3, compound);
        left |= std::mem::take(&mut b.stack.matched);
        if b.h4 > 1 {
            self.scan_row(b, -5, compound);
        }
        above |= std::mem::take(&mut b.stack.matched);
        if b.w4 > 1 {
            self.scan_col(b, -5, compound);
        }
        left |= std::mem::take(&mut b.stack.matched);
        let total = above as usize + left as usize;
        let found = b.stack.found;
        b.stack.sort(0, nearest);
        b.stack.sort(nearest, found);
        if b.stack.found < 2 {
            self.extra_search(b, compound);
        }

        let s = &mut b.stack;
        for i in 0..s.found {
            let mut context = 0;
            if i + 1 < s.found {
                let (a, c) = (s.weight[i] >= NEAREST_WEIGHT, s.weight[i + 1] >= NEAREST_WEIGHT);
                if a && !c {
                    context = 1;
                } else if !a && !c {
                    context = 2;
                }
            }
            s.drl_context[i] = context;
        }
        let border_row = 128 + (b.h4 * 32) as i32;
        let border_col = 128 + (b.w4 * 32) as i32;
        let top = -((b.row * 32) as i32) - border_row;
        let bottom = (self.f.mi_rows as i32 - b.h4 as i32 - b.row as i32) * 32 + border_row;
        let lo = -((b.col * 32) as i32) - border_col;
        let hi = (self.f.mi_cols as i32 - b.w4 as i32 - b.col as i32) * 32 + border_col;
        for pair in &mut s.mvs[..s.found] {
            for mv in pair.iter_mut().take(1 + compound as usize) {
                mv[0] = i32::from(mv[0]).clamp(top, bottom) as i16;
                mv[1] = i32::from(mv[1]).clamp(lo, hi) as i16;
            }
        }
        (s.new_mv_context, s.ref_mv_context) = match close {
            0 => (total.min(1), total),
            1 => (3 - new_count.min(1), 2 + total),
            _ => (5 - new_count.min(1), 5),
        };
    }

    fn add_sample(&mut self, b: &mut Block, delta_row: isize, delta_col: isize) {
        if b.stack.scanned >= 8 {
            return;
        }
        let Some((row, col)) = self.decoded_position(b, delta_row, delta_col) else { return };
        let m = *self.f.mi_at(row, col);
        if m.ref_frame[0] != b.mi.ref_frame[0] || m.ref_frame[1] != NONE_FRAME {
            return;
        }
        let (w4, h4) = (BLOCK_W4[m.size as usize], BLOCK_H4[m.size as usize]);
        let mid_y = ((row & !(h4 - 1)) * 4 + h4 * 2) as i32 - 1;
        let mid_x = ((col & !(w4 - 1)) * 4 + w4 * 2) as i32 - 1;
        let threshold = (b.w4.max(b.h4) as i32 * 4).clamp(16, 112);
        let difference = (i32::from(m.mv[0][0]) - i32::from(b.mi.mv[0][0])).abs()
            + (i32::from(m.mv[0][1]) - i32::from(b.mi.mv[0][1])).abs();
        let valid = difference <= threshold;
        let s = &mut b.stack;
        s.scanned += 1;
        if !valid && s.scanned > 1 {
            return;
        }
        if s.samples < 8 {
            s.sample[s.samples] =
                [mid_y * 8, mid_x * 8, mid_y * 8 + i32::from(m.mv[0][0]), mid_x * 8 + i32::from(m.mv[0][1])];
        }
        if valid {
            s.samples += 1;
        }
    }

    pub fn find_warp_samples(&mut self, b: &mut Block) {
        b.stack.samples = 0;
        b.stack.scanned = 0;
        let mut top_left = true;
        let mut top_right = true;
        if b.avail_u {
            let size = self.f.mi_at(b.row - 1, b.col).size as usize;
            let width = BLOCK_W4[size];
            if b.w4 <= width {
                let offset = b.col & (width - 1);
                if offset > 0 {
                    top_left = false;
                }
                if width - offset > b.w4 {
                    top_right = false;
                }
                self.add_sample(b, -1, 0);
            } else {
                let mut i = 0;
                while i < b.w4.min(self.f.mi_cols - b.col) {
                    let size = self.f.mi_at(b.row - 1, b.col + i).size as usize;
                    self.add_sample(b, -1, i as isize);
                    i += b.w4.min(BLOCK_W4[size]);
                }
            }
        }
        if b.avail_l {
            let size = self.f.mi_at(b.row, b.col - 1).size as usize;
            let height = BLOCK_H4[size];
            if b.h4 <= height {
                if b.row & (height - 1) > 0 {
                    top_left = false;
                }
                self.add_sample(b, 0, -1);
            } else {
                let mut i = 0;
                while i < b.h4.min(self.f.mi_rows - b.row) {
                    let size = self.f.mi_at(b.row + i, b.col - 1).size as usize;
                    self.add_sample(b, i as isize, -1);
                    i += b.h4.min(BLOCK_H4[size]);
                }
            }
        }
        if top_left {
            self.add_sample(b, -1, -1);
        }
        if top_right && b.w4.max(b.h4) <= 16 {
            self.add_sample(b, -1, b.w4 as isize);
        }
        if b.stack.samples == 0 && b.stack.scanned > 0 {
            b.stack.samples = 1;
        }
    }
}
