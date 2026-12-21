//! H.264 frame reconstruction: dequantization, inverse transforms, prediction, deblocking and reference management.
//!
//! let mut p_top = [0i16; 9]; // index 0 <=> x=-1 (top_left), 1..=4 top[0..3], 5..=8 extended:
//! Extended reference arrays p[x], x=-1..8 (top) with top-right availability
//! assumed (encoder-friendly default: replicate top[3]).

use crate::core::{PixelFormat, Result, VideoFrame};
use crate::entropy::ZIGZAG_4X4;
use crate::h264::{PictureParameterSet, SequenceParameterSet};
use crate::macroblock::{Intra4x4PredMode, Intra16x16PredMode, Macroblock, MbPrediction, MbType, MotionVector};
use crate::motion::{ReferenceFrame, ReferenceFrameManager};
use crate::transform::{
    deblocking_filter_edge, dequantize_4x4, dequantize_dc_scalar, get_deblocking_params, get_quantization_matrix_qp26,
    inverse_hadamard_transform_2x2, inverse_hadamard_transform_4x4, inverse_hadamard_transform_4x4_dc,
};

/// Residual layout convention (shared with the slice parser and encoder).
/// ResidualData is uniformly QUANTIZED coefficients; reconstruction applies
/// scalar DC dequant + inverse Hadamard itself for the DC scans:
/// - Intra4x4 / inter luma: 256 coeffs = 16 full 4x4 blocks in MB raster
///   order (block by=b/4, bx=b%4 covers pixels [bx*4..bx*4+4)x[by*4..by*4+4)).
/// - Intra16x16 luma: [16 DC-scan quants (raster), then 16x15 AC quants].
/// - chroma_residual[c]: [4 DC-scan quants, then 4x15 AC quants].
///
/// Short vectors are treated as zero-filled (robust against truncated input).
pub struct FrameReconstructor {
    sps: Option<SequenceParameterSet>,
    pps: Option<PictureParameterSet>,
    ref_manager: ReferenceFrameManager,
    current_frame: Option<VideoFrame>,
    mb_width: u32,
    mb_height: u32,
}

impl FrameReconstructor {
    pub fn new() -> Self {
        Self {
            sps: None,
            pps: None,
            ref_manager: ReferenceFrameManager::new(16, 4),
            current_frame: None,
            mb_width: 0,
            mb_height: 0,
        }
    }

    pub fn set_sps(&mut self, sps: SequenceParameterSet) {
        self.mb_width = sps.pic_width_in_mbs_minus1 + 1;
        self.mb_height = sps.pic_height_in_map_units_minus1 + 1;
        self.sps = Some(sps);
    }

    pub fn set_pps(&mut self, pps: PictureParameterSet) {
        self.pps = Some(pps);
    }

    pub fn ref_manager(&self) -> &ReferenceFrameManager {
        &self.ref_manager
    }

    fn qp(&self, mb: &Macroblock) -> u32 {
        let init = self.pps.as_ref().map(|p| p.pic_init_qp_minus26).unwrap_or(0);
        (26 + init + mb.mb_qp_delta).clamp(0, 51) as u32
    }

    pub fn start_frame(&mut self, width: u32, height: u32) -> Result<()> {
        let y_size = (width * height) as usize;
        let uv_size = (width * height / 4) as usize;

        let frame_data = vec![128u8; y_size + uv_size * 2];

        self.current_frame =
            Some(VideoFrame { width, height, format: PixelFormat::Yuv420P, data: frame_data, stride: width });

        Ok(())
    }

    pub fn reconstruct_macroblock(&mut self, mb_x: u32, mb_y: u32, mb: &Macroblock) -> Result<()> {
        // P_SKIP/B_SKIP with no residual: copy co-located prediction.
        if mb.mb_type == MbType::Skip {
            self.reconstruct_skip(mb_x, mb_y)?;
            return Ok(());
        }
        match &mb.mb_pred {
            MbPrediction::Intra4x4 { pred_modes } => {
                let modes = *pred_modes;
                self.reconstruct_intra_4x4(mb_x, mb_y, &modes, mb)?;
            }
            MbPrediction::Intra8x8 { pred_modes } => {
                self.reconstruct_intra_8x8(mb_x, mb_y, pred_modes, mb)?;
            }
            MbPrediction::Intra16x16 { pred_mode, .. } => {
                self.reconstruct_intra_16x16(mb_x, mb_y, *pred_mode, mb)?;
            }
            MbPrediction::Pred16x16 { ref_idx_l0: _, motion_vector_l0 } => {
                self.reconstruct_inter(mb_x, mb_y, *motion_vector_l0, mb)?;
            }
            MbPrediction::Pred16x8 { motion_vector_l0, .. } => {
                // Two 16x8 partitions: approximate each half with its MV.
                self.reconstruct_inter_half(mb_x, mb_y, motion_vector_l0[0], motion_vector_l0[1], mb)?;
            }
            MbPrediction::Pred8x16 { motion_vector_l0, .. } => {
                self.reconstruct_inter_half_v(mb_x, mb_y, motion_vector_l0[0], motion_vector_l0[1], mb)?;
            }
            MbPrediction::Pred8x8 { motion_vector_l0, .. } => {
                // Average the four 8x8 MVs for the v0.1 path.
                let mut sx = 0i32;
                let mut sy = 0i32;
                for row in motion_vector_l0 {
                    for mv in row {
                        sx += mv.x as i32;
                        sy += mv.y as i32;
                    }
                }
                let avg = MotionVector { x: (sx / 4) as i16, y: (sy / 4) as i16 };
                self.reconstruct_inter(mb_x, mb_y, avg, mb)?;
            }
            MbPrediction::None => {
                self.reconstruct_skip(mb_x, mb_y)?;
            }
        }
        Ok(())
    }

    /// -- prediction + residual helpers -------------------------------------
    /// (Free functions below; methods keep only `qp`, called before any
    /// mutable frame borrow to satisfy the borrow checker.)
    fn reconstruct_intra_4x4(
        &mut self,
        mb_x: u32,
        mb_y: u32,
        modes: &[[Intra4x4PredMode; 4]; 4],
        mb: &Macroblock,
    ) -> Result<()> {
        let qp = self.qp(mb);
        let frame = self
            .current_frame
            .as_mut()
            .ok_or_else(|| crate::core::MediaError::Codec("No current frame".to_string()))?;
        let w = frame.width as i32;
        let h = frame.height as i32;
        let bx = (mb_x * 16) as i32;
        let by = (mb_y * 16) as i32;

        for (bi, row) in modes.iter().enumerate() {
            for (bj, mode) in row.iter().enumerate() {
                let px = bx + bj as i32 * 4;
                let py = by + bi as i32 * 4;
                // Gather neighbours (already reconstructed: raster order).
                let mut top = [128i16; 4];
                let mut left = [128i16; 4];
                for k in 0..4 {
                    top[k] = y_sample(frame, px + k as i32, py - 1, w, h) as i16;
                    left[k] = y_sample(frame, px - 1, py + k as i32, w, h) as i16;
                }
                let top_left = y_sample(frame, px - 1, py - 1, w, h) as i16;
                let pred = intra_4x4_predict(*mode, &top, &left, top_left);
                let coeffs = luma_block(mb, bi * 4 + bj);
                let res = residual_4x4(qp, coeffs);
                for y in 0..4 {
                    for x in 0..4 {
                        let xx = px + x as i32;
                        let yy = py + y as i32;
                        if xx < 0 || yy < 0 || xx >= w || yy >= h {
                            continue;
                        }
                        let idx = yy as usize * w as usize + xx as usize;
                        if idx < y_plane_len(frame) {
                            let v = (pred[y * 4 + x] as i32 + res[y * 4 + x] as i32).clamp(0, 255) as u8;
                            frame.data[idx] = v;
                        }
                    }
                }
            }
        }
        let chroma = chroma_blocks_for(qp, mb);
        self.add_chroma_mb(mb_x, mb_y, &chroma)?;
        Ok(())
    }

    fn reconstruct_intra_8x8(
        &mut self,
        mb_x: u32,
        mb_y: u32,
        modes: &[[crate::macroblock::Intra8x8PredMode; 2]; 2],
        mb: &Macroblock,
    ) -> Result<()> {
        // Map each 8x8 to four 4x4 predictions using the 4x4-equivalent mode.
        let mut mapped = [[Intra4x4PredMode::DC; 4]; 4];
        for bi in 0..2 {
            for bj in 0..2 {
                let m = match modes[bi][bj] {
                    crate::macroblock::Intra8x8PredMode::Vertical => Intra4x4PredMode::Vertical,
                    crate::macroblock::Intra8x8PredMode::Horizontal => Intra4x4PredMode::Horizontal,
                    crate::macroblock::Intra8x8PredMode::DC => Intra4x4PredMode::DC,
                    crate::macroblock::Intra8x8PredMode::DiagonalDownLeft => Intra4x4PredMode::DiagonalDownLeft,
                    crate::macroblock::Intra8x8PredMode::DiagonalDownRight => Intra4x4PredMode::DiagonalDownRight,
                    crate::macroblock::Intra8x8PredMode::VerticalRight => Intra4x4PredMode::VerticalRight,
                    crate::macroblock::Intra8x8PredMode::HorizontalDown => Intra4x4PredMode::HorizontalDown,
                    crate::macroblock::Intra8x8PredMode::VerticalLeft => Intra4x4PredMode::VerticalLeft,
                    crate::macroblock::Intra8x8PredMode::HorizontalUp => Intra4x4PredMode::HorizontalUp,
                };
                for dy in 0..2 {
                    for dx in 0..2 {
                        mapped[bi * 2 + dy][bj * 2 + dx] = m;
                    }
                }
            }
        }
        self.reconstruct_intra_4x4(mb_x, mb_y, &mapped, mb)
    }

    fn reconstruct_intra_16x16(
        &mut self,
        mb_x: u32,
        mb_y: u32,
        mode: Intra16x16PredMode,
        mb: &Macroblock,
    ) -> Result<()> {
        let qp = self.qp(mb);
        let frame = self
            .current_frame
            .as_mut()
            .ok_or_else(|| crate::core::MediaError::Codec("No current frame".to_string()))?;
        let w = frame.width as i32;
        let h = frame.height as i32;
        let bx = (mb_x * 16) as i32;
        let by = (mb_y * 16) as i32;

        let mut top = [128i16; 16];
        let mut left = [128i16; 16];
        for k in 0..16 {
            top[k] = y_sample(frame, bx + k as i32, by - 1, w, h) as i16;
            left[k] = y_sample(frame, bx - 1, by + k as i32, w, h) as i16;
        }
        let pred = match mode {
            Intra16x16PredMode::Vertical => crate::macroblock::intra_16x16_predict_vertical(&top),
            Intra16x16PredMode::Horizontal => crate::macroblock::intra_16x16_predict_horizontal(&left),
            Intra16x16PredMode::DC => crate::macroblock::intra_16x16_predict_dc(&top, &left),
            Intra16x16PredMode::Plane => crate::macroblock::intra_16x16_predict_plane(&top, &left),
        };
        // Intra16x16 residual: 16 DC-scan quants + 16x15 AC quants.
        // DC path: scalar dequant + inverse 4x4 DC Hadamard.
        let mut dc_q = [0i16; 16];
        if let Some(ref res) = mb.residual {
            #[allow(clippy::needless_range_loop)]
            for i in 0..16 {
                if i < res.luma_residual.len() {
                    dc_q[i] = res.luma_residual[i];
                }
            }
        }
        let dc_dq: Vec<i16> = dc_q.iter().map(|&q| dequantize_dc_scalar(q, qp)).collect();
        let dc_arr: [i16; 16] = dc_dq.try_into().unwrap_or([0i16; 16]);
        let dc_final = inverse_hadamard_transform_4x4_dc(&dc_arr);
        // AC quants follow the DC section: 15 per block (zig-zag 1..15 order).
        let ac_base = 16usize;
        let mut res_full = [0i16; 256];
        #[allow(clippy::needless_range_loop)]
        for b in 0..16 {
            let mut ac = [0i16; 15];
            if let Some(ref res) = mb.residual {
                #[allow(clippy::needless_range_loop)]
                for k in 0..15 {
                    let idx = ac_base + b * 15 + k;
                    if idx < res.luma_residual.len() {
                        ac[k] = res.luma_residual[idx];
                    }
                }
            }
            let r = residual_4x4_with_dc(qp, dc_final[b], &ac);
            let ox = (b % 4) * 4;
            let oy = (b / 4) * 4;
            for y in 0..4 {
                for x in 0..4 {
                    res_full[(oy + y) * 16 + ox + x] = r[y * 4 + x];
                }
            }
        }
        for y in 0..16 {
            for x in 0..16 {
                let xx = bx + x as i32;
                let yy = by + y as i32;
                if xx < 0 || yy < 0 || xx >= w || yy >= h {
                    continue;
                }
                let idx = yy as usize * w as usize + xx as usize;
                if idx < y_plane_len(frame) {
                    let v = (pred[y * 16 + x] as i32 + res_full[y * 16 + x] as i32).clamp(0, 255) as u8;
                    frame.data[idx] = v;
                }
            }
        }
        let chroma = chroma_blocks_for(qp, mb);
        self.add_chroma_mb(mb_x, mb_y, &chroma)?;
        Ok(())
    }

    fn add_chroma_mb(&mut self, mb_x: u32, mb_y: u32, chroma: &[[i16; 64]; 2]) -> Result<()> {
        let frame = self
            .current_frame
            .as_mut()
            .ok_or_else(|| crate::core::MediaError::Codec("No current frame".to_string()))?;
        let w = frame.width as usize;
        let h = frame.height as usize;
        let y_size = w * h;
        let cw = w / 2;
        let ch = h / 2;
        let cx = (mb_x * 8) as usize;
        let cy = (mb_y * 8) as usize;
        #[allow(clippy::needless_range_loop)]
        for c in 0..2 {
            let base = y_size + c * (cw * ch);
            for y in 0..8 {
                for x in 0..8 {
                    let xx = cx + x;
                    let yy = cy + y;
                    if xx >= cw || yy >= ch {
                        continue;
                    }
                    let idx = base + yy * cw + xx;
                    if idx < frame.data.len() {
                        frame.data[idx] = chroma[c][y * 8 + x].clamp(0, 255) as u8;
                    }
                }
            }
        }
        Ok(())
    }

    fn reconstruct_skip(&mut self, mb_x: u32, mb_y: u32) -> Result<()> {
        // SKIP: co-located copy from latest short-term reference, else mid-grey.
        let (w, h, ref_luma) = {
            let frame = self
                .current_frame
                .as_ref()
                .ok_or_else(|| crate::core::MediaError::Codec("No current frame".to_string()))?;
            let w = frame.width;
            let h = frame.height;
            let r = self.ref_manager.get_latest_short_term().map(|r| r.luma.clone());
            (w, h, r)
        };
        let frame = self.current_frame.as_mut().unwrap();
        let bx = (mb_x * 16) as usize;
        let by = (mb_y * 16) as usize;
        for y in 0..16 {
            for x in 0..16 {
                let xx = bx + x;
                let yy = by + y;
                if xx >= w as usize || yy >= h as usize {
                    continue;
                }
                let idx = yy * w as usize + xx;
                if idx < y_plane_len(frame) {
                    frame.data[idx] =
                        ref_luma.as_ref().and_then(|l| l.get(yy * w as usize + xx).copied()).unwrap_or(128);
                }
            }
        }
        // Chroma SKIP: copy or flat 128.
        let (cu, cv) = {
            let r = self.ref_manager.get_latest_short_term();
            (r.map(|r| r.chroma_u.clone()), r.map(|r| r.chroma_v.clone()))
        };
        let cw = w as usize / 2;
        let cx = mb_x as usize * 8;
        let cy = mb_y as usize * 8;
        let y_size = w as usize * h as usize;
        for y in 0..8 {
            for x in 0..8 {
                let xx = cx + x;
                let yy = cy + y;
                if xx >= cw || yy >= h as usize / 2 {
                    continue;
                }
                let ui = y_size + yy * cw + xx;
                let vi = y_size + cw * (h as usize / 2) + yy * cw + xx;
                if ui < frame.data.len() {
                    frame.data[ui] = cu.as_ref().and_then(|c| c.get(yy * cw + xx).copied()).unwrap_or(128);
                }
                if vi < frame.data.len() {
                    frame.data[vi] = cv.as_ref().and_then(|c| c.get(yy * cw + xx).copied()).unwrap_or(128);
                }
            }
        }
        Ok(())
    }

    fn reconstruct_inter(&mut self, mb_x: u32, mb_y: u32, mv: MotionVector, mb: &Macroblock) -> Result<()> {
        // Motion-compensate luma from latest reference (quarter-pel units in MV).
        let pred = {
            let r = self.ref_manager.get_latest_short_term();
            match r {
                Some(rf) => crate::motion::motion_compensate_16x16(rf, mb_x, mb_y, mv, true).to_vec(),
                None => vec![128u8; 256],
            }
        };
        // Residual (computed before the mutable frame borrow).
        let qp = self.qp(mb);
        let mut res_full = [0i16; 256];
        for b in 0..16 {
            let coeffs = luma_block(mb, b);
            let r = residual_4x4(qp, coeffs);
            let ox = (b % 4) * 4;
            let oy = (b / 4) * 4;
            for y in 0..4 {
                for x in 0..4 {
                    res_full[(oy + y) * 16 + ox + x] = r[y * 4 + x];
                }
            }
        }
        let chroma = chroma_blocks_for(qp, mb);
        let frame = self
            .current_frame
            .as_mut()
            .ok_or_else(|| crate::core::MediaError::Codec("No current frame".to_string()))?;
        let w = frame.width as usize;
        let h = frame.height as usize;
        let bx = mb_x as usize * 16;
        let by = mb_y as usize * 16;
        for y in 0..16 {
            for x in 0..16 {
                let xx = bx + x;
                let yy = by + y;
                if xx >= w || yy >= h {
                    continue;
                }
                let idx = yy * w + xx;
                if idx < y_plane_len(frame) {
                    let v = (pred[y * 16 + x] as i32 + res_full[y * 16 + x] as i32).clamp(0, 255) as u8;
                    frame.data[idx] = v;
                }
            }
        }
        self.add_chroma_mb(mb_x, mb_y, &chroma)?;
        Ok(())
    }

    fn reconstruct_inter_half(
        &mut self,
        mb_x: u32,
        mb_y: u32,
        top: MotionVector,
        bottom: MotionVector,
        mb: &Macroblock,
    ) -> Result<()> {
        // Split MB horizontally: top 16x8 uses `top`, bottom uses `bottom`.
        // Implemented via two half-height inter reconstructions sharing residual.
        self.reconstruct_inter(mb_x, mb_y, top, mb)?;
        // Overwrite bottom half with bottom MV prediction.
        let pred = {
            let r = self.ref_manager.get_latest_short_term();
            match r {
                Some(rf) => {
                    let full = crate::motion::motion_compensate_16x16(rf, mb_x, mb_y, bottom, true);
                    full[128..].to_vec()
                }
                None => vec![128u8; 128],
            }
        };
        // Bottom-half residuals up front (immutable borrow first).
        let qp = self.qp(mb);
        let mut bottom_res = [[[0i16; 16]; 4]; 2];
        #[allow(clippy::needless_range_loop)]
        for yy in 0..2 {
            #[allow(clippy::needless_range_loop)]
            for xx in 0..4 {
                let b = (8 + yy * 4 + xx).min(15);
                bottom_res[yy][xx] = residual_4x4(qp, luma_block(mb, b));
            }
        }
        let frame = self
            .current_frame
            .as_mut()
            .ok_or_else(|| crate::core::MediaError::Codec("No current frame".to_string()))?;
        let w = frame.width as usize;
        let h = frame.height as usize;
        let bx = mb_x as usize * 16;
        let by = mb_y as usize * 16 + 8;
        for y in 0..8 {
            for x in 0..16 {
                let xx = bx + x;
                let yy = by + y;
                if xx >= w || yy >= h {
                    continue;
                }
                let idx = yy * w + xx;
                if idx < y_plane_len(frame) {
                    let r = bottom_res[y / 4][x / 4];
                    let v = (pred[y * 16 + x] as i32 + r[(y % 4) * 4 + (x % 4)] as i32).clamp(0, 255) as u8;
                    frame.data[idx] = v;
                }
            }
        }
        Ok(())
    }

    fn reconstruct_inter_half_v(
        &mut self,
        mb_x: u32,
        mb_y: u32,
        left: MotionVector,
        right: MotionVector,
        mb: &Macroblock,
    ) -> Result<()> {
        self.reconstruct_inter(mb_x, mb_y, left, mb)?;
        let pred = {
            let r = self.ref_manager.get_latest_short_term();
            match r {
                Some(rf) => crate::motion::motion_compensate_16x16(rf, mb_x, mb_y, right, true).to_vec(),
                None => vec![128u8; 256],
            }
        };
        let qp = self.qp(mb);
        let mut right_res = [[[0i16; 16]; 2]; 4];
        #[allow(clippy::needless_range_loop)]
        for yy in 0..4 {
            #[allow(clippy::needless_range_loop)]
            for xx in 0..2 {
                let b = (yy * 4 + 2 + xx).min(15);
                right_res[yy][xx] = residual_4x4(qp, luma_block(mb, b));
            }
        }
        let frame = self
            .current_frame
            .as_mut()
            .ok_or_else(|| crate::core::MediaError::Codec("No current frame".to_string()))?;
        let w = frame.width as usize;
        let h = frame.height as usize;
        let bx = mb_x as usize * 16 + 8;
        let by = mb_y as usize * 16;
        for y in 0..16 {
            for x in 0..8 {
                let xx = bx + x;
                let yy = by + y;
                if xx >= w || yy >= h {
                    continue;
                }
                let idx = yy * w + xx;
                if idx < y_plane_len(frame) {
                    let r = right_res[y / 4][x / 4];
                    let v = (pred[y * 16 + x + 8] as i32 + r[(y % 4) * 4 + (x % 4)] as i32).clamp(0, 255) as u8;
                    frame.data[idx] = v;
                }
            }
        }
        Ok(())
    }

    pub fn apply_deblocking(&mut self) -> Result<()> {
        let (w, h, qp) = {
            let f = self
                .current_frame
                .as_ref()
                .ok_or_else(|| crate::core::MediaError::Codec("No current frame".to_string()))?;
            let qp = self.pps.as_ref().map(|p| (26 + p.pic_init_qp_minus26).clamp(0, 51) as u32).unwrap_or(26);
            (f.width as usize, f.height as usize, qp)
        };
        let (alpha, beta) = get_deblocking_params(qp);
        if alpha == 0 && beta == 0 {
            return Ok(());
        }
        let frame = self.current_frame.as_mut().unwrap();
        // Vertical MB boundaries (luma).
        let mut x = 16usize;
        while x < w {
            for y in 0..h {
                let idx_p1 = y * w + x.saturating_sub(2);
                let idx_p0 = y * w + x.saturating_sub(1);
                let idx_q0 = y * w + x;
                let idx_q1 = y * w + (x + 1).min(w - 1);
                if idx_q1 >= y_plane_len(frame) {
                    break;
                }
                let edge = [
                    frame.data[idx_p1] as i16,
                    frame.data[idx_p0] as i16,
                    frame.data[idx_q0] as i16,
                    frame.data[idx_q1] as i16,
                ];
                let out = deblocking_filter_edge(false, &edge, qp, alpha, beta);
                frame.data[idx_p0] = out[1].clamp(0, 255) as u8;
                frame.data[idx_q0] = out[2].clamp(0, 255) as u8;
            }
            x += 16;
        }
        // Horizontal MB boundaries (luma).
        let mut y = 16usize;
        while y < h {
            for x in 0..w {
                let idx_p1 = y.saturating_sub(2) * w + x;
                let idx_p0 = y.saturating_sub(1) * w + x;
                let idx_q0 = y * w + x;
                let idx_q1 = ((y + 1).min(h - 1)) * w + x;
                if idx_q1 >= y_plane_len(frame) {
                    break;
                }
                let edge = [
                    frame.data[idx_p1] as i16,
                    frame.data[idx_p0] as i16,
                    frame.data[idx_q0] as i16,
                    frame.data[idx_q1] as i16,
                ];
                let out = deblocking_filter_edge(true, &edge, qp, alpha, beta);
                frame.data[idx_p0] = out[1].clamp(0, 255) as u8;
                frame.data[idx_q0] = out[2].clamp(0, 255) as u8;
            }
            y += 16;
        }
        Ok(())
    }

    pub fn finish_frame(&mut self, is_reference: bool, frame_num: u32) -> Result<VideoFrame> {
        let frame =
            self.current_frame.take().ok_or_else(|| crate::core::MediaError::Codec("No current frame".to_string()))?;

        if is_reference {
            // Store a real copy of the decoded pixels (Y + subsampled UV).
            let w = frame.width as usize;
            let h = frame.height as usize;
            let y_size = w * h;
            let mut rf = ReferenceFrame::new(frame.width, frame.height);
            let copy_y = y_size.min(frame.data.len()).min(rf.luma.len());
            rf.luma[..copy_y].copy_from_slice(&frame.data[..copy_y]);
            let uv_size = w * h / 4;
            for c in 0..2 {
                let src_base = y_size + c * uv_size;
                let dst = if c == 0 { &mut rf.chroma_u } else { &mut rf.chroma_v };
                for i in 0..uv_size.min(dst.len()) {
                    if src_base + i < frame.data.len() {
                        dst[i] = frame.data[src_base + i];
                    }
                }
            }
            rf.frame_num = frame_num;
            self.ref_manager.add_short_term(rf);
        }

        Ok(frame)
    }

    pub fn get_current_frame(&self) -> Option<&VideoFrame> {
        self.current_frame.as_ref()
    }
}

impl Default for FrameReconstructor {
    fn default() -> Self {
        Self::new()
    }
}

/// -- free helpers --------------------------------------------------------
fn luma_block(mb: &Macroblock, block_idx: usize) -> [i16; 16] {
    let mut c = [0i16; 16];
    if let Some(ref res) = mb.residual {
        let base = block_idx * 16;
        #[allow(clippy::needless_range_loop)]
        for i in 0..16 {
            if base + i < res.luma_residual.len() {
                c[i] = res.luma_residual[base + i];
            }
        }
    }
    c
}

/// Dequantise + inverse-transform one 4x4 block.
fn residual_4x4(qp: u32, coeffs: [i16; 16]) -> [i16; 16] {
    if coeffs.iter().all(|&c| c == 0) {
        return [0i16; 16];
    }
    let qm = get_quantization_matrix_qp26();
    let deq = dequantize_4x4(&coeffs, qp, &qm);
    inverse_hadamard_transform_4x4(&deq)
}

fn chroma_blocks_for(qp: u32, mb: &Macroblock) -> [[i16; 64]; 2] {
    let mut out = [[128i16; 64]; 2];
    #[allow(clippy::needless_range_loop)]
    for c in 0..2 {
        // DC scan quants -> scalar dequant -> inverse 2x2 Hadamard.
        let mut dc_q = [0i16; 4];
        if let Some(ref res) = mb.residual {
            if let Some(ch) = res.chroma_residual.get(c) {
                for i in 0..4 {
                    if i < ch.len() {
                        dc_q[i] = ch[i];
                    }
                }
            }
        }
        let dc_dq = [
            dequantize_dc_scalar(dc_q[0], qp),
            dequantize_dc_scalar(dc_q[1], qp),
            dequantize_dc_scalar(dc_q[2], qp),
            dequantize_dc_scalar(dc_q[3], qp),
        ];
        let dc_final = inverse_hadamard_transform_2x2(&dc_dq);
        #[allow(clippy::needless_range_loop)]
        for b in 0..4 {
            // AC quants follow the 4 DC quants: 15 per block.
            let mut ac = [0i16; 15];
            if let Some(ref res) = mb.residual {
                if let Some(ch) = res.chroma_residual.get(c) {
                    #[allow(clippy::needless_range_loop)]
                    for k in 0..15 {
                        let idx = 4 + b * 15 + k;
                        if idx < ch.len() {
                            ac[k] = ch[idx];
                        }
                    }
                }
            }
            let r = residual_4x4_with_dc(qp, dc_final[b], &ac);
            let ox = (b % 2) * 4;
            let oy = (b / 2) * 4;
            for y in 0..4 {
                for x in 0..4 {
                    // Baseline chroma prediction is flat 128.
                    out[c][(oy + y) * 8 + ox + x] = 128 + r[y * 4 + x];
                }
            }
        }
    }
    out
}

/// Combine a final (fully scaled) DC coefficient with 15 quantized AC
/// coefficients (zig-zag positions 1..15 order) into a pixel residual block:
/// dequantize AC positions only, then inverse-transform.
fn residual_4x4_with_dc(qp: u32, dc_final: i16, ac_quant: &[i16; 15]) -> [i16; 16] {
    use crate::transform::dequantize_scalar;
    let qm = get_quantization_matrix_qp26();
    let mut coeffs = [0i16; 16];
    coeffs[ZIGZAG_4X4[0]] = dc_final;
    for (k, &q) in ac_quant.iter().enumerate() {
        let pos = ZIGZAG_4X4[k + 1];
        coeffs[pos] = if q == 0 { 0 } else { dequantize_scalar(q, qp, qm[pos]) };
    }
    inverse_hadamard_transform_4x4(&coeffs)
}

fn y_plane_len(frame: &VideoFrame) -> usize {
    frame.width as usize * frame.height as usize
}

/// Luma sample with edge extension (out-of-frame reads clamp to border,
///
/// H.264 8.3.1 intra sample availability equivalent for our purposes).
fn y_sample(frame: &VideoFrame, x: i32, y: i32, w: i32, h: i32) -> u8 {
    let xx = x.clamp(0, w - 1) as usize;
    let yy = y.clamp(0, h - 1) as usize;
    let idx = yy * w as usize + xx;
    if idx < y_plane_len(frame) { frame.data[idx] } else { 128 }
}

/// Full 9-mode 4x4 intra prediction (spec 8.3.1.2) on i16 neighbour samples.
fn intra_4x4_predict(mode: Intra4x4PredMode, top: &[i16; 4], left: &[i16; 4], top_left: i16) -> [i16; 16] {
    use Intra4x4PredMode::*;
    // index 0 <=> x=-1 (top_left), 1..=4 top[0..3], 5..=8 extended
    let mut p_top = [0i16; 9];
    p_top[0] = top_left;
    #[allow(clippy::manual_memcpy)]
    for i in 0..4 {
        p_top[1 + i] = top[i];
    }
    #[allow(clippy::needless_range_loop)]
    for i in 5..9 {
        p_top[i] = top[3];
    }
    // index 0 <=> y=-1 (top_left), 1..=4 left[0..3]
    let mut p_left = [0i16; 5];
    p_left[0] = top_left;
    #[allow(clippy::manual_memcpy)]
    for i in 0..4 {
        p_left[1 + i] = left[i];
    }

    let mut out = [0i16; 16];
    let at = |x: i32, y: i32| -> i16 {
        if y == -1 {
            p_top[(x + 1).clamp(0, 8) as usize]
        } else if x == -1 {
            p_left[(y + 1).clamp(0, 4) as usize]
        } else {
            128
        }
    };
    match mode {
        Vertical => {
            for y in 0..4 {
                for x in 0..4 {
                    out[y * 4 + x] = at(x as i32, -1);
                }
            }
        }
        Horizontal => {
            for y in 0..4 {
                for x in 0..4 {
                    out[y * 4 + x] = at(-1, y as i32);
                }
            }
        }
        DC => {
            let s: i32 = top.iter().map(|&v| v as i32).sum::<i32>() + left.iter().map(|&v| v as i32).sum::<i32>();
            let dc = ((s + 4) >> 3) as i16;
            out = [dc; 16];
        }
        DiagonalDownLeft => {
            for y in 0..4 {
                for x in 0..4 {
                    let v = if (x + y) & 1 == 0 {
                        (at(x as i32 + y as i32, -1)
                            + 2 * at(x as i32 + y as i32 + 1, -1)
                            + at(x as i32 + y as i32 + 2, -1)
                            + 2)
                            >> 2
                    } else {
                        (at(x as i32 + y as i32, -1) + at(x as i32 + y as i32 + 1, -1) + 1) >> 1
                    };
                    out[y * 4 + x] = v;
                }
            }
        }
        DiagonalDownRight => {
            for y in 0..4 {
                for x in 0..4 {
                    let v = if x > y {
                        (at(x as i32 - y as i32 - 2, -1)
                            + 2 * at(x as i32 - y as i32 - 1, -1)
                            + at(x as i32 - y as i32, -1)
                            + 2)
                            >> 2
                    } else if x < y {
                        (at(-1, y as i32 - x as i32)
                            + 2 * at(-1, y as i32 - x as i32 - 1)
                            + at(-1, y as i32 - x as i32 - 2)
                            + 2)
                            >> 2
                    } else {
                        (at(0, -1) + 2 * at(-1, -1) + at(-1, 0) + 2) >> 2
                    };
                    out[y * 4 + x] = v;
                }
            }
        }
        VerticalRight => {
            for y in 0..4 {
                for x in 0..4 {
                    let zvr = 2 * x as i32 - y as i32;
                    let v = if zvr >= 0 {
                        if zvr & 1 == 0 {
                            (at(x as i32 - (y >> 1) as i32 - 1, -1) + at(x as i32 - (y >> 1) as i32, -1) + 1) >> 1
                        } else {
                            (at(x as i32 - (y >> 1) as i32 - 2, -1)
                                + 2 * at(x as i32 - (y >> 1) as i32 - 1, -1)
                                + at(x as i32 - (y >> 1) as i32, -1)
                                + 2)
                                >> 2
                        }
                    } else if zvr == -1 {
                        (at(-1, 0) + 2 * at(-1, -1) + at(0, -1) + 2) >> 2
                    } else {
                        (at(-1, y as i32 - 2 * x as i32 - 1)
                            + 2 * at(-1, y as i32 - 2 * x as i32 - 2)
                            + at(-1, y as i32 - 2 * x as i32 - 3)
                            + 2)
                            >> 2
                    };
                    out[y * 4 + x] = v;
                }
            }
        }
        HorizontalDown => {
            for y in 0..4 {
                for x in 0..4 {
                    let zhd = 2 * y as i32 - x as i32;
                    let v = if zhd >= 0 {
                        if zhd & 1 == 0 {
                            (at(-1, y as i32 - (x >> 1) as i32 - 1) + at(-1, y as i32 - (x >> 1) as i32) + 1) >> 1
                        } else {
                            (at(-1, y as i32 - (x >> 1) as i32 - 2)
                                + 2 * at(-1, y as i32 - (x >> 1) as i32 - 1)
                                + at(-1, y as i32 - (x >> 1) as i32)
                                + 2)
                                >> 2
                        }
                    } else if zhd == -1 {
                        (at(-1, 0) + 2 * at(-1, -1) + at(0, -1) + 2) >> 2
                    } else {
                        (at(x as i32 - 2 * y as i32 - 1, -1)
                            + 2 * at(x as i32 - 2 * y as i32 - 2, -1)
                            + at(x as i32 - 2 * y as i32 - 3, -1)
                            + 2)
                            >> 2
                    };
                    out[y * 4 + x] = v;
                }
            }
        }
        VerticalLeft => {
            for y in 0..4 {
                for x in 0..4 {
                    let v = if y & 1 == 0 {
                        (at(x as i32 + (y >> 1) as i32, -1) + at(x as i32 + (y >> 1) as i32 + 1, -1) + 1) >> 1
                    } else {
                        (at(x as i32 + (y >> 1) as i32, -1)
                            + 2 * at(x as i32 + (y >> 1) as i32 + 1, -1)
                            + at(x as i32 + (y >> 1) as i32 + 2, -1)
                            + 2)
                            >> 2
                    };
                    out[y * 4 + x] = v;
                }
            }
        }
        HorizontalUp => {
            for y in 0..4 {
                for x in 0..4 {
                    let zhu = x as i32 + 2 * y as i32;
                    let v = if zhu < 5 {
                        if zhu & 1 == 0 {
                            (at(-1, 2 + (zhu >> 1)) + at(-1, 3 + (zhu >> 1)) + 1) >> 1
                        } else {
                            (at(-1, 2 + (zhu >> 1)) + 2 * at(-1, 3 + (zhu >> 1)) + at(-1, 4 + (zhu >> 1)) + 2) >> 2
                        }
                    } else {
                        at(-1, 3)
                    };
                    out[y * 4 + x] = v;
                }
            }
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::macroblock::ResidualData;

    fn intra_mb(mode: Intra16x16PredMode) -> Macroblock {
        Macroblock {
            mb_type: MbType::I16x16,
            mb_pred: MbPrediction::Intra16x16 { pred_mode: mode, cbp_chroma: 0 },
            cbp: 0,
            mb_qp_delta: 0,
            residual: None,
        }
    }

    #[test]
    fn intra16_dc_flat_frame() {
        let mut r = FrameReconstructor::new();
        r.start_frame(32, 32).unwrap();
        r.reconstruct_macroblock(0, 0, &intra_mb(Intra16x16PredMode::DC)).unwrap();
        let f = r.get_current_frame().unwrap();
        // Top-left MB with all-128 neighbours predicts 128.
        assert_eq!(f.data[0], 128);
    }

    #[test]
    fn residual_adds_to_prediction() {
        let mut r = FrameReconstructor::new();
        r.start_frame(16, 16).unwrap();
        let mut mb = intra_mb(Intra16x16PredMode::DC);
        // One non-zero quantised coeff in block 0 (large enough to survive
        // dequant + inverse-transform rounding at QP 26).
        let mut luma = vec![0i16; 256];
        luma[0] = 40;
        mb.residual = Some(ResidualData { luma_residual: luma, chroma_residual: [vec![0; 64], vec![0; 64]] });
        r.reconstruct_macroblock(0, 0, &mb).unwrap();
        let f = r.get_current_frame().unwrap();
        // Residual must perturb at least one pixel away from flat 128.
        assert!(f.data[0..256].iter().any(|&v| v != 128));
    }

    #[test]
    fn skip_copies_reference() {
        let mut r = FrameReconstructor::new();
        r.start_frame(16, 16).unwrap();
        // Make block 0 a reference with marker value.
        r.reconstruct_macroblock(0, 0, &intra_mb(Intra16x16PredMode::Plane)).unwrap();
        let f = r.finish_frame(true, 0).unwrap();
        assert_eq!(f.width, 16);
        assert!(r.ref_manager().short_term.len() == 1);
        // New frame SKIP should copy the stored reference, not 128.
        // (Plane prediction of flat-128 neighbours is 128.)
        r.start_frame(16, 16).unwrap();
        // Poison the fresh frame to prove SKIP overwrites from the reference.
        if let Some(f) = r.current_frame.as_mut() {
            f.data[0] = 0;
        }
        let skip = Macroblock::new();
        r.reconstruct_macroblock(0, 0, &skip).unwrap();
        let f2 = r.get_current_frame().unwrap();
        // plane value copied from ref (was poisoned to 0)
        assert_eq!(f2.data[0], 128);
    }

    #[test]
    fn intra4x4_all_modes_no_panic() {
        use crate::macroblock::Intra4x4PredMode as M;
        let modes = [
            M::Vertical,
            M::Horizontal,
            M::DC,
            M::DiagonalDownLeft,
            M::DiagonalDownRight,
            M::VerticalRight,
            M::HorizontalDown,
            M::VerticalLeft,
            M::HorizontalUp,
        ];
        for m in modes {
            let mut pred_modes = [[M::DC; 4]; 4];
            pred_modes[0][0] = m;
            let mb = Macroblock {
                mb_type: MbType::I4x4,
                mb_pred: MbPrediction::Intra4x4 { pred_modes },
                cbp: 0,
                mb_qp_delta: 0,
                residual: None,
            };
            let mut r = FrameReconstructor::new();
            r.start_frame(16, 16).unwrap();
            r.reconstruct_macroblock(0, 0, &mb).unwrap();
        }
    }
}
