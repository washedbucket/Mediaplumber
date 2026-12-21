//! What is worked out once per frame before its tiles are decoded.

use super::consts::*;
use super::frame::{RefFrame, SavedMv};
use super::headers::{Frame, INTRA_ONLY, KEY, Sequence};
use std::sync::Arc;

pub struct FrameContext {
    pub intra_frame: bool,
    pub segment_id_pre_skip: bool,
    pub last_active_segment: usize,
    pub lossless: [bool; 8],
    pub coded_lossless: bool,
    pub all_lossless: bool,
    /// The quantiser index of each segment before block level deltas.
    pub qindex: [i32; 8],
    pub qm_level: [[u8; 3]; 8],
    pub prev_segment_ids: Vec<u8>,
    /// Vectors projected from the reference frames, one per 8x8, with the distance to the frame each points at.
    pub motion_field: Vec<([i16; 2], i32)>,
    pub order_hint: u32,
    pub order_hint_bits: u32,
    pub ref_order_hint: [u8; 8],
    pub ref_scaled: [bool; 8],
    pub sign_bias: [bool; 8],
}

/// The signed distance from order hint `b` to `a`.
pub fn relative_distance(a: u32, b: u32, bits: u32) -> i32 {
    if bits == 0 {
        return 0;
    }
    let diff = a as i32 - b as i32;
    let m = 1 << (bits - 1);
    (diff & (m - 1)) - (diff & m)
}

pub fn segment_qindex(f: &Frame, segment: usize, base: i32) -> i32 {
    let s = &f.segmentation;
    if s.enabled && s.mask[segment] & 1 != 0 {
        (base + i32::from(s.data[segment][SEG_ALT_Q])).clamp(0, 255)
    } else {
        base
    }
}

impl FrameContext {
    pub fn new(seq: &Sequence, f: &Frame, refs: &[Option<Arc<RefFrame>>; 8]) -> FrameContext {
        let s = &f.segmentation;
        let mut pre_skip = false;
        let mut last_active = 0;
        if s.enabled {
            for i in 0..8 {
                for j in 0..8 {
                    if s.mask[i] >> j & 1 != 0 {
                        last_active = i;
                        pre_skip |= j >= SEG_REF_FRAME;
                    }
                }
            }
        }
        let mut lossless = [false; 8];
        let mut qindex = [0; 8];
        let mut qm_level = [[15u8; 3]; 8];
        let no_deltas = f.delta_q.iter().all(|&d| d == 0);
        for i in 0..8 {
            qindex[i] = segment_qindex(f, i, f.base_q_idx as i32);
            lossless[i] = qindex[i] == 0 && no_deltas;
            if let Some(levels) = f.qm {
                if !lossless[i] {
                    qm_level[i] = [levels[0] as u8, levels[1] as u8, levels[2] as u8];
                }
            }
        }
        let coded_lossless = lossless.iter().all(|&l| l);
        let intra_frame = f.frame_type == KEY || f.frame_type == INTRA_ONLY;
        let mut ref_scaled = [false; 8];
        let mut sign_bias = [false; 8];
        let mut ref_order_hint = [0; 8];
        if !intra_frame {
            for i in 0..7 {
                let name = i + 1;
                ref_order_hint[name] = f.order_hints[name];
                sign_bias[name] = seq.order_hint
                    && relative_distance(u32::from(f.order_hints[name]), f.order_hint, seq.order_hint_bits) > 0;
                if let Some(r) = &refs[f.ref_idx[i] as usize] {
                    ref_scaled[name] = r.upscaled_width != f.width as usize || r.height != f.height as usize;
                }
            }
        }
        FrameContext {
            intra_frame,
            segment_id_pre_skip: pre_skip,
            last_active_segment: last_active,
            lossless,
            coded_lossless,
            all_lossless: coded_lossless && f.width == f.upscaled_width,
            qindex,
            qm_level,
            prev_segment_ids: Vec::new(),
            motion_field: Vec::new(),
            order_hint: f.order_hint,
            order_hint_bits: seq.order_hint_bits,
            ref_order_hint,
            ref_scaled,
            sign_bias,
        }
    }

    pub fn is_scaled(&self, reference: usize) -> bool {
        self.ref_scaled[reference]
    }

    /// The distances from the current frame to the two references of a compound block.
    pub fn ref_distance(&self, refs: [i8; 2]) -> [i32; 2] {
        let d = |r: i8| {
            relative_distance(u32::from(self.ref_order_hint[r as usize]), self.order_hint, self.order_hint_bits)
        };
        [d(refs[0]), d(refs[1])]
    }

    /// Projects the vectors saved with the reference frames onto this frame's 8x8 grid (specification 7.9).
    pub fn project_motion_field(
        &mut self,
        f: &Frame,
        refs: &[Option<Arc<RefFrame>>; 8],
        mi_rows: usize,
        mi_cols: usize,
    ) {
        if !f.use_ref_frame_mvs {
            return;
        }
        let (rows8, cols8) = (mi_rows >> 1, mi_cols >> 1);
        self.motion_field = vec![([0; 2], 0); rows8 * cols8];
        let slot = |name: i8| refs[f.ref_idx[name as usize - 1] as usize].as_ref();
        let hint = |name: i8| u32::from(f.order_hints[name as usize]);
        let bits = self.order_hint_bits;
        let current = self.order_hint;
        let after = |name: i8| relative_distance(hint(name), current, bits) > 0;

        let mut stamp: i32 = 2;
        if let Some(last) = slot(LAST) {
            if last.saved_order_hints[ALTREF as usize] != f.order_hints[GOLDEN as usize] {
                self.project(slot(LAST), hint(LAST), -1, rows8, cols8);
            }
            stamp -= 1;
        }
        for name in [BWDREF, ALTREF2, ALTREF] {
            if after(name) && (name != ALTREF || stamp >= 0) && self.project(slot(name), hint(name), 1, rows8, cols8) {
                stamp -= 1;
            }
        }
        if stamp >= 0 {
            self.project(slot(LAST2), hint(LAST2), -1, rows8, cols8);
        }
    }

    fn project(
        &mut self,
        source: Option<&Arc<RefFrame>>,
        source_hint: u32,
        direction: i32,
        rows8: usize,
        cols8: usize,
    ) -> bool {
        let Some(src) = source else { return false };
        if src.intra_only || src.mi_rows >> 1 != rows8 || src.mi_cols >> 1 != cols8 || src.mvs.is_empty() {
            return false;
        }
        let bits = self.order_hint_bits;
        for row in 0..rows8 {
            for col in 0..cols8 {
                let SavedMv { reference, mv } = src.mvs[row * cols8 + col];
                if reference <= INTRA {
                    continue;
                }
                let to_current = relative_distance(source_hint, self.order_hint, bits);
                let ref_hint = u32::from(src.saved_order_hints[reference as usize]);
                let span = relative_distance(source_hint, ref_hint, bits);
                if !(1..=31).contains(&span) || to_current.abs() > 31 {
                    continue;
                }
                let projected = project_mv(mv, to_current * direction, span);
                let offset = |v: i16| {
                    let v = i32::from(v);
                    if v >= 0 { v >> 6 } else { -((-v) >> 6) }
                };
                let pos_row = row as i32 + direction * offset(projected[0]);
                let pos_col = col as i32 + direction * offset(projected[1]);
                let base_col = (col as i32 >> 3) << 3;
                if pos_row < 0
                    || pos_row >= rows8 as i32
                    || pos_col < 0
                    || pos_col >= cols8 as i32
                    || pos_row >> 3 != row as i32 >> 3
                    || pos_col < base_col - 8
                    || pos_col >= base_col + 16
                {
                    continue;
                }
                self.motion_field[pos_row as usize * cols8 + pos_col as usize] = (mv, span);
            }
        }
        true
    }
}

const DIV_MULT: [i32; 32] = [
    0, 16384, 8192, 5461, 4096, 3276, 2730, 2340, 2048, 1820, 1638, 1489, 1365, 1260, 1170, 1092, 1024, 963, 910, 862,
    819, 780, 744, 712, 682, 655, 630, 606, 585, 564, 546, 528,
];

/// Scales a vector that spans `denominator` frames to one that spans `numerator`.
pub fn project_mv(mv: [i16; 2], numerator: i32, denominator: i32) -> [i16; 2] {
    let d = denominator.clamp(0, 31);
    let n = numerator.clamp(-31, 31);
    let one =
        |v: i16| round2_signed(i32::from(v) * n * DIV_MULT[d as usize], 14).clamp(-(1 << 14) + 1, (1 << 14) - 1) as i16;
    [one(mv[0]), one(mv[1])]
}
