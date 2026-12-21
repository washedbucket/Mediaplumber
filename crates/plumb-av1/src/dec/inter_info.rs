//! The mode information of blocks in inter frames: reference frames, motion modes, compound types and vectors
//! (specification 5.11.15 to 5.11.32).

use super::consts::*;
use super::tile::{Block, Tile, is_directional};

/// The neighbours' reference frames, as the reference contexts see them.
struct Neighbours {
    above: Option<[i8; 2]>,
    left: Option<[i8; 2]>,
}

impl Neighbours {
    /// How many times the neighbours use a reference in `from..=to`.
    fn count(&self, from: i8, to: i8) -> usize {
        [self.above, self.left]
            .iter()
            .flatten()
            .filter(|r| r[0] > INTRA)
            .map(|r| r.iter().filter(|&&f| f >= from && f <= to).count())
            .sum()
    }

    /// The context comparing the uses of two groups of references.
    fn compare(&self, a: (i8, i8), b: (i8, i8)) -> usize {
        let (x, y) = (self.count(a.0, a.1), self.count(b.0, b.1));
        match x.cmp(&y) {
            std::cmp::Ordering::Less => 0,
            std::cmp::Ordering::Equal => 1,
            std::cmp::Ordering::Greater => 2,
        }
    }
}

fn backward(f: i8) -> bool {
    f >= BWDREF
}

fn comp_mode_context(n: &Neighbours) -> usize {
    let single = |r: [i8; 2]| r[1] <= INTRA;
    let intra = |r: [i8; 2]| r[0] <= INTRA;
    match (n.above, n.left) {
        (Some(a), Some(l)) => {
            if single(a) && single(l) {
                (backward(a[0]) ^ backward(l[0])) as usize
            } else if single(a) {
                2 + (backward(a[0]) || intra(a)) as usize
            } else if single(l) {
                2 + (backward(l[0]) || intra(l)) as usize
            } else {
                4
            }
        }
        (Some(r), None) | (None, Some(r)) => {
            if single(r) {
                backward(r[0]) as usize
            } else {
                3
            }
        }
        (None, None) => 1,
    }
}

fn comp_ref_type_context(n: &Neighbours) -> usize {
    let intra = |r: [i8; 2]| r[0] <= INTRA;
    let compound = |r: Option<[i8; 2]>| r.is_some_and(|r| !intra(r) && r[1] > INTRA);
    let same = |a: i8, b: i8| backward(a) == backward(b);
    let uni = |r: Option<[i8; 2]>| compound(r) && r.is_some_and(|r| same(r[0], r[1]));
    let (above_comp, left_comp) = (compound(n.above), compound(n.left));
    let (above_uni, left_uni) = (uni(n.above), uni(n.left));
    match (n.above, n.left) {
        (Some(a), Some(l)) if !intra(a) && !intra(l) => {
            let direction = same(a[0], l[0]) as usize;
            if !above_comp && !left_comp {
                1 + 2 * direction
            } else if !above_comp {
                if !left_uni { 1 } else { 3 + direction }
            } else if !left_comp {
                if !above_uni { 1 } else { 3 + direction }
            } else if !above_uni && !left_uni {
                0
            } else if !above_uni || !left_uni {
                2
            } else {
                3 + ((a[0] == BWDREF) == (l[0] == BWDREF)) as usize
            }
        }
        (Some(_), Some(_)) => {
            if above_comp {
                1 + 2 * above_uni as usize
            } else if left_comp {
                1 + 2 * left_uni as usize
            } else {
                2
            }
        }
        _ => {
            if above_comp {
                4 * above_uni as usize
            } else if left_comp {
                4 * left_uni as usize
            } else {
                2
            }
        }
    }
}

pub fn has_near_mv(mode: u8) -> bool {
    matches!(mode, NEARMV | NEAR_NEARMV | NEAR_NEWMV | NEW_NEARMV)
}

/// The mode of one reference of a compound mode.
pub fn mode_of(y_mode: u8, list: usize) -> u8 {
    match y_mode {
        NEAREST_NEARESTMV => NEARESTMV,
        NEAR_NEARMV => NEARMV,
        GLOBAL_GLOBALMV => GLOBALMV,
        NEW_NEWMV => NEWMV,
        NEAREST_NEWMV => [NEARESTMV, NEWMV][list],
        NEW_NEARESTMV => [NEWMV, NEARESTMV][list],
        NEAR_NEWMV => [NEARMV, NEWMV][list],
        NEW_NEARMV => [NEWMV, NEARMV][list],
        other => other,
    }
}

impl Tile<'_> {
    pub fn inter_frame_info(&mut self, b: &mut Block) {
        self.inter_segment_id(b, true);
        b.mi.skip_mode = self.read_skip_mode(b);
        if b.mi.skip_mode {
            b.mi.skip = true;
        } else {
            self.read_skip(b);
        }
        if !self.ctx.segment_id_pre_skip {
            self.inter_segment_id(b, false);
        }
        b.lossless = self.ctx.lossless[b.mi.segment_id as usize];
        self.read_cdef(b);
        self.read_delta_q(b);
        self.read_delta_lf(b);
        self.read_deltas = false;
        b.mi.is_inter = self.read_is_inter(b);
        if b.mi.is_inter {
            self.inter_block(b);
        } else {
            b.mi.ref_frame = [INTRA, NONE_FRAME];
            let cdf = &mut self.cdf.m.y_mode[SIZE_GROUP[b.size]];
            b.mi.y_mode = self.msac.symbol(cdf) as u8;
            self.intra_modes(b);
        }
    }

    fn read_skip_mode(&mut self, b: &Block) -> bool {
        let segment = b.mi.segment_id;
        if self.segment_feature(segment, SEG_SKIP).is_some()
            || self.segment_feature(segment, SEG_REF_FRAME).is_some()
            || self.segment_feature(segment, SEG_GLOBALMV).is_some()
            || !self.hdr.skip_mode_present
            || b.w4 < 2
            || b.h4 < 2
        {
            return false;
        }
        let mut ctx = 0;
        if b.avail_u {
            ctx += self.f.mi_at(b.row - 1, b.col).skip_mode as usize;
        }
        if b.avail_l {
            ctx += self.f.mi_at(b.row, b.col - 1).skip_mode as usize;
        }
        self.msac.flag(&mut self.cdf.m.skip_mode[ctx])
    }

    fn read_is_inter(&mut self, b: &Block) -> bool {
        if b.mi.skip_mode {
            return true;
        }
        if let Some(frame) = self.segment_feature(b.mi.segment_id, SEG_REF_FRAME) {
            return frame != INTRA as i32;
        }
        if self.segment_feature(b.mi.segment_id, SEG_GLOBALMV).is_some() {
            return true;
        }
        let above = b.avail_u.then(|| self.f.mi_at(b.row - 1, b.col).ref_frame[0] <= INTRA);
        let left = b.avail_l.then(|| self.f.mi_at(b.row, b.col - 1).ref_frame[0] <= INTRA);
        let ctx = match (above, left) {
            (Some(a), Some(l)) => {
                if a && l {
                    3
                } else {
                    (a || l) as usize
                }
            }
            (Some(x), None) | (None, Some(x)) => 2 * x as usize,
            (None, None) => 0,
        };
        self.msac.flag(&mut self.cdf.m.is_inter[ctx])
    }

    fn read_ref_frames(&mut self, b: &mut Block) {
        if b.mi.skip_mode {
            b.mi.ref_frame = [self.hdr.skip_mode_frames[0] as i8, self.hdr.skip_mode_frames[1] as i8];
            return;
        }
        if let Some(frame) = self.segment_feature(b.mi.segment_id, SEG_REF_FRAME) {
            b.mi.ref_frame = [frame as i8, NONE_FRAME];
            return;
        }
        if self.segment_feature(b.mi.segment_id, SEG_SKIP).is_some()
            || self.segment_feature(b.mi.segment_id, SEG_GLOBALMV).is_some()
        {
            b.mi.ref_frame = [LAST, NONE_FRAME];
            return;
        }
        let n = Neighbours {
            above: b.avail_u.then(|| self.f.mi_at(b.row - 1, b.col).ref_frame),
            left: b.avail_l.then(|| self.f.mi_at(b.row, b.col - 1).ref_frame),
        };
        let compound = self.hdr.reference_select
            && b.w4.min(b.h4) >= 2
            && self.msac.flag(&mut self.cdf.m.comp_mode[comp_mode_context(&n)]);
        let fwd_backward = n.compare((LAST, GOLDEN), (BWDREF, ALTREF));
        let last2_golden = n.compare((LAST, LAST2), (LAST3, GOLDEN));
        let last_last2 = n.compare((LAST, LAST), (LAST2, LAST2));
        let last3_golden = n.compare((LAST3, LAST3), (GOLDEN, GOLDEN));
        let bwd_altref = n.compare((BWDREF, ALTREF2), (ALTREF, ALTREF));
        let bwd_altref2 = n.compare((BWDREF, BWDREF), (ALTREF2, ALTREF2));
        if compound {
            let type_ctx = comp_ref_type_context(&n);
            let bidirectional = self.msac.flag(&mut self.cdf.m.comp_ref_type[type_ctx]);
            b.mi.ref_frame = if !bidirectional {
                if self.msac.flag(&mut self.cdf.m.uni_comp_ref[0][fwd_backward]) {
                    [BWDREF, ALTREF]
                } else {
                    let ctx = n.compare((LAST2, LAST2), (LAST3, GOLDEN));
                    if !self.msac.flag(&mut self.cdf.m.uni_comp_ref[1][ctx]) {
                        [LAST, LAST2]
                    } else if self.msac.flag(&mut self.cdf.m.uni_comp_ref[2][last3_golden]) {
                        [LAST, GOLDEN]
                    } else {
                        [LAST, LAST3]
                    }
                }
            } else {
                let first = if !self.msac.flag(&mut self.cdf.m.comp_ref[0][last2_golden]) {
                    if self.msac.flag(&mut self.cdf.m.comp_ref[1][last_last2]) { LAST2 } else { LAST }
                } else if self.msac.flag(&mut self.cdf.m.comp_ref[2][last3_golden]) {
                    GOLDEN
                } else {
                    LAST3
                };
                let second = if !self.msac.flag(&mut self.cdf.m.comp_bwd_ref[0][bwd_altref]) {
                    if self.msac.flag(&mut self.cdf.m.comp_bwd_ref[1][bwd_altref2]) { ALTREF2 } else { BWDREF }
                } else {
                    ALTREF
                };
                [first, second]
            };
            return;
        }
        let frame = if self.msac.flag(&mut self.cdf.m.single_ref[0][fwd_backward]) {
            if !self.msac.flag(&mut self.cdf.m.single_ref[1][bwd_altref]) {
                if self.msac.flag(&mut self.cdf.m.single_ref[5][bwd_altref2]) { ALTREF2 } else { BWDREF }
            } else {
                ALTREF
            }
        } else if self.msac.flag(&mut self.cdf.m.single_ref[2][last2_golden]) {
            if self.msac.flag(&mut self.cdf.m.single_ref[4][last3_golden]) { GOLDEN } else { LAST3 }
        } else if self.msac.flag(&mut self.cdf.m.single_ref[3][last_last2]) {
            LAST2
        } else {
            LAST
        };
        b.mi.ref_frame = [frame, NONE_FRAME];
    }

    fn inter_block(&mut self, b: &mut Block) {
        self.read_ref_frames(b);
        let compound = b.mi.ref_frame[1] > INTRA;
        self.find_mv_stack(b, compound);
        let segment = b.mi.segment_id;
        if b.mi.skip_mode {
            b.mi.y_mode = NEAREST_NEARESTMV;
        } else if self.segment_feature(segment, SEG_SKIP).is_some()
            || self.segment_feature(segment, SEG_GLOBALMV).is_some()
        {
            b.mi.y_mode = GLOBALMV;
        } else if compound {
            const MAP: [[usize; 5]; 3] = [[0, 1, 1, 1, 1], [1, 2, 3, 4, 4], [4, 4, 5, 6, 7]];
            let ctx = MAP[b.stack.ref_mv_context >> 1][b.stack.new_mv_context.min(4)];
            b.mi.y_mode = NEAREST_NEARESTMV + self.msac.symbol(&mut self.cdf.m.compound_mode[ctx]) as u8;
        } else {
            b.mi.y_mode = if !self.msac.flag(&mut self.cdf.m.new_mv[b.stack.new_mv_context]) {
                NEWMV
            } else if !self.msac.flag(&mut self.cdf.m.global_mv[b.stack.zero_mv_context]) {
                GLOBALMV
            } else if !self.msac.flag(&mut self.cdf.m.ref_mv[b.stack.ref_mv_context]) {
                NEARESTMV
            } else {
                NEARMV
            };
        }
        b.ref_mv_idx = 0;
        if b.mi.y_mode == NEWMV || b.mi.y_mode == NEW_NEWMV {
            for i in 0..2 {
                if b.stack.found > i + 1 {
                    if !self.msac.flag(&mut self.cdf.m.drl[b.stack.drl_context[i]]) {
                        break;
                    }
                    b.ref_mv_idx = i + 1;
                }
            }
        } else if has_near_mv(b.mi.y_mode) {
            b.ref_mv_idx = 1;
            for i in 1..3 {
                if b.stack.found > i + 1 {
                    if !self.msac.flag(&mut self.cdf.m.drl[b.stack.drl_context[i]]) {
                        break;
                    }
                    b.ref_mv_idx = i + 1;
                }
            }
        }
        self.assign_mv(b, compound);
        self.read_inter_intra(b, compound);
        self.read_motion_mode(b, compound);
        self.read_compound_type(b, compound);
        self.read_interp_filter(b);
    }

    pub fn assign_mv(&mut self, b: &mut Block, compound: bool) {
        for i in 0..1 + compound as usize {
            let mode = if b.mi.intrabc { NEWMV } else { mode_of(b.mi.y_mode, i) };
            let prediction: [i16; 2] = if b.mi.intrabc {
                let mut p = b.stack.mvs[0][0];
                if p == [0, 0] {
                    p = b.stack.mvs[1][0];
                }
                if p == [0, 0] {
                    let sb4 = self.sb4 as i32;
                    p = if (b.row as i32) - sb4 < self.row_start as i32 {
                        [0, (-(sb4 * 4 + 256) * 8) as i16]
                    } else {
                        [(-(sb4 * 4 * 8)) as i16, 0]
                    };
                }
                // Whole samples only.
                [(p[0] >> 3) << 3, (p[1] >> 3) << 3]
            } else if mode == GLOBALMV {
                b.stack.global[i]
            } else {
                let mut pos = if mode == NEARESTMV { 0 } else { b.ref_mv_idx };
                if mode == NEWMV && b.stack.found <= 1 {
                    pos = 0;
                }
                b.stack.mvs[pos][i]
            };
            b.mi.mv[i] = if mode == NEWMV { self.read_mv(b, prediction) } else { prediction };
        }
    }

    fn read_mv(&mut self, b: &Block, prediction: [i16; 2]) -> [i16; 2] {
        let which = b.mi.intrabc as usize;
        let force_integer = self.hdr.force_integer_mv || b.mi.intrabc;
        let high = self.hdr.allow_high_precision_mv && !force_integer;
        let joint = self.msac.symbol(&mut self.cdf.mv[which].joint);
        let mut out = prediction;
        #[allow(clippy::needless_range_loop)]
        for comp in 0..2 {
            // Joint values: bit 1 says the row differs, bit 0 the column.
            if joint & (2 >> comp) == 0 {
                continue;
            }
            let c = &mut self.cdf.mv[which].comp[comp];
            let sign = self.msac.flag(&mut c.mv_sign);
            let class = self.msac.symbol(&mut c.mv_classes);
            let (offset, fraction_high) = if class == 0 {
                let bit = self.msac.symbol(&mut c.mv_class0);
                let fr = if force_integer { 3 } else { self.msac.symbol(&mut c.mv_class0_fr[bit]) };
                let hp = if high { self.msac.symbol(&mut c.mv_class0_hp) } else { 1 };
                ((bit << 3 | fr << 1 | hp) as i32, 0)
            } else {
                let mut d = 0;
                for i in 0..class {
                    d |= self.msac.symbol(&mut c.mv_bit[i]) << i;
                }
                let fr = if force_integer { 3 } else { self.msac.symbol(&mut c.mv_fr) };
                let hp = if high { self.msac.symbol(&mut c.mv_hp) } else { 1 };
                ((d << 3 | fr << 1 | hp) as i32, 2i32 << (class + 2))
            };
            let magnitude = offset + fraction_high + 1;
            let diff = if sign { -magnitude } else { magnitude };
            out[comp] = (i32::from(out[comp]) + diff) as i16;
        }
        out
    }

    fn read_inter_intra(&mut self, b: &mut Block, compound: bool) {
        if b.mi.skip_mode || !self.seq.interintra || compound || !(BLOCK_8X8..=BLOCK_32X32).contains(&b.size) {
            return;
        }
        let ctx = SIZE_GROUP[b.size];
        if !self.msac.flag(&mut self.cdf.m.interintra[ctx]) {
            return;
        }
        b.interintra = Some(self.msac.symbol(&mut self.cdf.m.interintra_mode[ctx]) as u8);
        b.mi.ref_frame[1] = INTRA;
        b.angle_delta = [0, 0];
        b.filter_intra = None;
        let wedge = wedge_context(b.size);
        b.wedge_interintra = self.msac.flag(&mut self.cdf.m.interintra_wedge[wedge]);
        if b.wedge_interintra {
            b.wedge_index = self.msac.symbol(&mut self.cdf.m.wedge_index[wedge]) as u8;
            b.wedge_sign = 0;
        }
    }

    fn has_overlappable_candidates(&self, b: &Block) -> bool {
        if b.avail_u {
            let mut x = b.col;
            while x < self.f.mi_cols.min(b.col + b.w4) {
                if (x | 1) < self.f.mi_cols && self.f.mi_at(b.row - 1, x | 1).ref_frame[0] > INTRA {
                    return true;
                }
                x += 2;
            }
        }
        if b.avail_l {
            let mut y = b.row;
            while y < self.f.mi_rows.min(b.row + b.h4) {
                if (y | 1) < self.f.mi_rows && self.f.mi_at(y | 1, b.col - 1).ref_frame[0] > INTRA {
                    return true;
                }
                y += 2;
            }
        }
        false
    }

    fn read_motion_mode(&mut self, b: &mut Block, compound: bool) {
        b.mi.motion_mode = SIMPLE;
        if b.mi.skip_mode || !self.hdr.motion_mode_switchable || b.w4.min(b.h4) < 2 {
            return;
        }
        let first = b.mi.ref_frame[0] as usize;
        if !self.hdr.force_integer_mv
            && matches!(b.mi.y_mode, GLOBALMV | GLOBAL_GLOBALMV)
            && self.hdr.warps[first - 1].kind > 1
        {
            return;
        }
        if compound || b.mi.ref_frame[1] == INTRA || !self.has_overlappable_candidates(b) {
            return;
        }
        self.find_warp_samples(b);
        let size = SIZE_FROM_LARGEST[b.size];
        if self.hdr.force_integer_mv
            || b.stack.samples == 0
            || !self.hdr.allow_warped_motion
            || self.ctx.is_scaled(first)
        {
            if self.msac.flag(&mut self.cdf.m.use_obmc[size]) {
                b.mi.motion_mode = OBMC;
            }
        } else {
            b.mi.motion_mode = self.msac.symbol(&mut self.cdf.m.motion_mode[size]) as u8;
        }
    }

    fn read_compound_type(&mut self, b: &mut Block, compound: bool) {
        b.mi.comp_group_idx = 0;
        b.mi.compound_idx = 1;
        if b.mi.skip_mode {
            b.compound_type = COMPOUND_AVERAGE;
            return;
        }
        if !compound {
            b.compound_type = match b.interintra {
                Some(_) if b.wedge_interintra => COMPOUND_WEDGE,
                Some(_) => COMPOUND_INTRA,
                None => COMPOUND_AVERAGE,
            };
            return;
        }
        let above = b.avail_u.then(|| *self.f.mi_at(b.row - 1, b.col));
        let left = b.avail_l.then(|| *self.f.mi_at(b.row, b.col - 1));
        let wedge = wedge_context(b.size);
        let wedge_allowed = has_wedge(b.size);
        if self.seq.masked {
            let mut ctx = 0;
            for n in [above, left].iter().flatten() {
                if n.ref_frame[1] > INTRA {
                    ctx += n.comp_group_idx as usize;
                } else if n.ref_frame[0] == ALTREF {
                    ctx += 3;
                }
            }
            b.mi.comp_group_idx = self.msac.flag(&mut self.cdf.m.comp_group[ctx.min(5)]) as u8;
        }
        if b.mi.comp_group_idx == 0 {
            if self.seq.jnt_comp {
                let [first, second] = self.ctx.ref_distance(b.mi.ref_frame);
                let mut ctx = if first.abs() == second.abs() { 3 } else { 0 };
                for n in [above, left].iter().flatten() {
                    if n.ref_frame[1] > INTRA {
                        ctx += n.compound_idx as usize;
                    } else if n.ref_frame[0] == ALTREF {
                        ctx += 1;
                    }
                }
                b.mi.compound_idx = self.msac.flag(&mut self.cdf.m.compound_idx[ctx]) as u8;
                b.compound_type = if b.mi.compound_idx != 0 { COMPOUND_AVERAGE } else { COMPOUND_DISTANCE };
            } else {
                b.compound_type = COMPOUND_AVERAGE;
            }
        } else {
            b.compound_type = if wedge_allowed && !self.msac.flag(&mut self.cdf.m.compound_type[wedge]) {
                COMPOUND_WEDGE
            } else {
                COMPOUND_DIFFWTD
            };
            if b.compound_type == COMPOUND_WEDGE {
                b.wedge_index = self.msac.symbol(&mut self.cdf.m.wedge_index[wedge]) as u8;
                b.wedge_sign = self.msac.bit() as u8;
            } else {
                b.mask_type = self.msac.bit() as u8;
            }
        }
    }

    fn read_interp_filter(&mut self, b: &mut Block) {
        if self.hdr.interp_filter != 4 {
            b.mi.interp = [self.hdr.interp_filter as u8; 2];
            return;
        }
        let large = b.w4.min(b.h4) >= 2;
        let translation = |t: &Tile, frame: i8| t.hdr.warps[frame as usize - 1].kind == 1;
        let needed = if b.mi.skip_mode || b.mi.motion_mode == WARPED {
            false
        } else if large && b.mi.y_mode == GLOBALMV {
            translation(self, b.mi.ref_frame[0])
        } else if large && b.mi.y_mode == GLOBAL_GLOBALMV {
            translation(self, b.mi.ref_frame[0]) || translation(self, b.mi.ref_frame[1])
        } else {
            true
        };
        let dirs = if self.seq.dual_filter { 2 } else { 1 };
        for dir in 0..dirs {
            if !needed {
                b.mi.interp[dir] = 0;
                continue;
            }
            let neighbour = |available: bool, row: usize, col: usize| -> usize {
                if !available {
                    return 3;
                }
                let m = self.f.mi_at(row, col);
                if m.ref_frame[0] == b.mi.ref_frame[0] || m.ref_frame[1] == b.mi.ref_frame[0] {
                    m.interp[dir] as usize
                } else {
                    3
                }
            };
            let left = neighbour(b.avail_l, b.row, b.col.wrapping_sub(1));
            let above = neighbour(b.avail_u, b.row.wrapping_sub(1), b.col);
            let kind = if left == above {
                left
            } else if left == 3 {
                above
            } else if above == 3 {
                left
            } else {
                3
            };
            let comp = (b.mi.ref_frame[1] > INTRA) as usize;
            let ctx = comp * 4 + kind;
            b.mi.interp[dir] = self.msac.symbol(&mut self.cdf.m.interp_filter[dir][ctx]) as u8;
        }
        if !self.seq.dual_filter {
            b.mi.interp[1] = b.mi.interp[0];
        }
    }
}

pub fn has_wedge(block: usize) -> bool {
    let (w, h) = (BLOCK_W4[block] * 4, BLOCK_H4[block] * 4);
    w.min(h) >= 8 && w.max(h) <= 32
}

/// The position of a block size among those that can use a wedge.
pub fn wedge_context(block: usize) -> usize {
    match (BLOCK_W4[block] * 4, BLOCK_H4[block] * 4) {
        (8, 8) => 0,
        (8, 16) => 1,
        (16, 8) => 2,
        (16, 16) => 3,
        (16, 32) => 4,
        (32, 16) => 5,
        (32, 32) => 6,
        (8, 32) => 7,
        _ => 8,
    }
}

const _: fn(u8) -> bool = is_directional;
