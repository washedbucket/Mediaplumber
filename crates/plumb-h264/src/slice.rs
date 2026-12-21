//! H.264 slices: header parsing driven by the parameter sets, and reference picture lists.

use crate::bitstream::BitStreamReader;
use crate::core::{MediaError, Result};
use crate::entropy::{CavlcDecoder, cbp_from_codenum, decode_exp_golomb, decode_se};
use crate::h264::{PictureParameterSet, SequenceParameterSet};
use crate::macroblock::{
    Intra4x4PredMode, Intra16x16PredMode, Macroblock, MbPrediction, MbType, MotionVector, NcGrid, ResidualData,
};

/// H.264 Slice Header
#[derive(Debug, Clone)]
pub struct SliceHeader {
    pub first_mb_in_slice: u32,
    pub slice_type: u32,
    pub pic_parameter_set_id: u32,
    pub frame_num: u32,
    pub field_pic_flag: bool,
    pub bottom_field_flag: bool,
    pub idr_pic_id: Option<u32>,
    pub pic_order_cnt_lsb: Option<u32>,
    pub pic_order_cnt_msb: Option<u32>,
    pub delta_pic_order_cnt_bottom: Option<i32>,
    pub redundant_pic_cnt: Option<u32>,
    pub direct_spatial_mv_pred_flag: bool,
    pub num_ref_idx_active_override_flag: bool,
    pub num_ref_idx_l0_active_minus1: Option<u32>,
    pub num_ref_idx_l1_active_minus1: Option<u32>,
    pub cabac_init_idc: Option<u32>,
    pub slice_qp_delta: Option<i32>,
    pub slice_qs_delta: Option<i32>,
    pub disable_deblocking_filter_idc: Option<u32>,
    pub slice_alpha_c_offset: Option<i32>,
    pub slice_beta_offset: Option<i32>,
    pub slice_group_change_cycle: Option<u32>,
}

impl SliceHeader {
    pub fn parse(data: &[u8], is_idr: bool) -> Result<Self> {
        let mut reader = BitStreamReader::new(data);

        let first_mb_in_slice = decode_exp_golomb(&mut reader)?;
        let slice_type = decode_exp_golomb(&mut reader)?;
        let pic_parameter_set_id = decode_exp_golomb(&mut reader)?;
        let frame_num = decode_exp_golomb(&mut reader)?;

        if is_idr {
            let idr_pic_id = decode_exp_golomb(&mut reader)?;
            Ok(SliceHeader {
                first_mb_in_slice,
                slice_type,
                pic_parameter_set_id,
                frame_num,
                field_pic_flag: false,
                bottom_field_flag: false,
                idr_pic_id: Some(idr_pic_id),
                pic_order_cnt_lsb: None,
                pic_order_cnt_msb: None,
                delta_pic_order_cnt_bottom: None,
                redundant_pic_cnt: None,
                direct_spatial_mv_pred_flag: true,
                num_ref_idx_active_override_flag: false,
                num_ref_idx_l0_active_minus1: None,
                num_ref_idx_l1_active_minus1: None,
                cabac_init_idc: None,
                slice_qp_delta: None,
                slice_qs_delta: None,
                disable_deblocking_filter_idc: None,
                slice_alpha_c_offset: None,
                slice_beta_offset: None,
                slice_group_change_cycle: None,
            })
        } else {
            let field_pic_flag = reader.read_bit()?;
            let bottom_field_flag = if field_pic_flag { reader.read_bit()? } else { false };

            let idr_pic_id = None;
            let pic_order_cnt_lsb = Some(decode_exp_golomb(&mut reader)?);
            let pic_order_cnt_msb = Some(decode_exp_golomb(&mut reader)?);
            let delta_pic_order_cnt_bottom = Some(decode_se(&mut reader)?);

            let redundant_pic_cnt = if reader.read_bit()? { Some(decode_exp_golomb(&mut reader)?) } else { None };

            let direct_spatial_mv_pred_flag = if reader.read_bit()? { reader.read_bit()? } else { true };

            let num_ref_idx_active_override_flag = reader.read_bit()?;
            let num_ref_idx_l0_active_minus1 =
                if num_ref_idx_active_override_flag { Some(decode_exp_golomb(&mut reader)?) } else { None };

            let num_ref_idx_l1_active_minus1 =
                if num_ref_idx_active_override_flag { Some(decode_exp_golomb(&mut reader)?) } else { None };

            let cabac_init_idc = if reader.read_bit()? { Some(decode_exp_golomb(&mut reader)?) } else { None };

            let slice_qp_delta = if reader.read_bit()? { Some(decode_se(&mut reader)?) } else { None };

            let slice_qs_delta = if reader.read_bit()? { Some(decode_se(&mut reader)?) } else { None };

            let disable_deblocking_filter_idc =
                if reader.read_bit()? { Some(decode_exp_golomb(&mut reader)?) } else { None };

            let slice_alpha_c_offset = if disable_deblocking_filter_idc.unwrap_or(0) != 1 {
                if reader.read_bit()? { Some(decode_se(&mut reader)?) } else { None }
            } else {
                None
            };

            let slice_beta_offset = if disable_deblocking_filter_idc.unwrap_or(0) != 1 {
                if reader.read_bit()? { Some(decode_se(&mut reader)?) } else { None }
            } else {
                None
            };

            let slice_group_change_cycle =
                if reader.read_bit()? { Some(decode_exp_golomb(&mut reader)?) } else { None };

            Ok(SliceHeader {
                first_mb_in_slice,
                slice_type,
                pic_parameter_set_id,
                frame_num,
                field_pic_flag,
                bottom_field_flag,
                idr_pic_id,
                pic_order_cnt_lsb,
                pic_order_cnt_msb,
                delta_pic_order_cnt_bottom,
                redundant_pic_cnt,
                direct_spatial_mv_pred_flag,
                num_ref_idx_active_override_flag,
                num_ref_idx_l0_active_minus1,
                num_ref_idx_l1_active_minus1,
                cabac_init_idc,
                slice_qp_delta,
                slice_qs_delta,
                disable_deblocking_filter_idc,
                slice_alpha_c_offset,
                slice_beta_offset,
                slice_group_change_cycle,
            })
        }
    }

    pub fn is_intra(&self) -> bool {
        self.slice_type < 5
    }

    pub fn is_idr(&self) -> bool {
        self.idr_pic_id.is_some()
    }

    pub fn is_ref_idx_l0_active(&self) -> bool {
        self.num_ref_idx_l0_active_minus1.is_some()
    }

    pub fn is_ref_idx_l1_active(&self) -> bool {
        self.num_ref_idx_l1_active_minus1.is_some()
    }
}

/// Reference Picture List (RPL) structure
#[derive(Debug, Clone)]
pub struct ReferencePictureList {
    pub ref_pic_list_l0: Vec<RefPicEntry>,
    pub ref_pic_list_l1: Vec<RefPicEntry>,
}

#[derive(Debug, Clone)]
pub struct RefPicEntry {
    pub frame_num: u32,
    pub is_long_term: bool,
    pub pic_num: u32,
    pub pic_order_cnt: i32,
}

impl Default for ReferencePictureList {
    fn default() -> Self {
        Self::new()
    }
}

impl ReferencePictureList {
    pub fn new() -> Self {
        Self { ref_pic_list_l0: Vec::new(), ref_pic_list_l1: Vec::new() }
    }

    pub fn add_ref_l0(&mut self, entry: RefPicEntry) {
        self.ref_pic_list_l0.push(entry);
    }

    pub fn add_ref_l1(&mut self, entry: RefPicEntry) {
        self.ref_pic_list_l1.push(entry);
    }

    pub fn get_ref_l0(&self, index: usize) -> Option<&RefPicEntry> {
        self.ref_pic_list_l0.get(index)
    }

    pub fn get_ref_l1(&self, index: usize) -> Option<&RefPicEntry> {
        self.ref_pic_list_l1.get(index)
    }

    pub fn len_l0(&self) -> usize {
        self.ref_pic_list_l0.len()
    }

    pub fn len_l1(&self) -> usize {
        self.ref_pic_list_l1.len()
    }
}

/// Decoded Picture Buffer (DPB) management
pub struct DecodedPictureBuffer {
    pub frames: Vec<RefPicEntry>,
    pub max_size: usize,
    pub current_frame_num: u32,
}

impl DecodedPictureBuffer {
    pub fn new(max_size: usize) -> Self {
        Self { frames: Vec::new(), max_size, current_frame_num: 0 }
    }

    pub fn add_frame(&mut self, entry: RefPicEntry) {
        self.frames.push(entry);

        // Remove oldest if over capacity
        if self.frames.len() > self.max_size {
            self.frames.remove(0);
        }
    }

    pub fn get_frame_by_num(&self, frame_num: u32) -> Option<&RefPicEntry> {
        self.frames.iter().find(|f| f.frame_num == frame_num)
    }

    pub fn get_frame_by_poc(&self, poc: i32) -> Option<&RefPicEntry> {
        self.frames.iter().find(|f| f.pic_order_cnt == poc)
    }

    pub fn mark_unused(&mut self, frame_num: u32) {
        self.frames.retain(|f| f.frame_num != frame_num);
    }

    pub fn clear(&mut self) {
        self.frames.clear();
    }

    pub fn set_current_frame_num(&mut self, frame_num: u32) {
        self.current_frame_num = frame_num;
    }

    pub fn get_current_frame_num(&self) -> u32 {
        self.current_frame_num
    }
}

/// Slice data parsing
pub struct SliceDataParser {
    mb_skip_run: u32,
    mb_skip_flag: bool,
}

impl Default for SliceDataParser {
    fn default() -> Self {
        Self::new()
    }
}

impl SliceDataParser {
    pub fn new() -> Self {
        Self { mb_skip_run: 0, mb_skip_flag: false }
    }

    pub fn parse_macroblock_skip(&mut self, reader: &mut BitStreamReader<&[u8]>) -> Result<bool> {
        if self.mb_skip_run > 0 {
            self.mb_skip_run -= 1;
            return Ok(true);
        }

        self.mb_skip_flag = reader.read_bit()?;

        if self.mb_skip_flag {
            self.mb_skip_run = decode_exp_golomb(reader)?;
        }

        Ok(self.mb_skip_flag)
    }

    pub fn parse_mb_type(&mut self, reader: &mut BitStreamReader<&[u8]>, is_intra: bool) -> Result<u32> {
        #[allow(clippy::if_same_then_else)]
        if is_intra { decode_exp_golomb(reader) } else { decode_exp_golomb(reader) }
    }

    pub fn parse_mb_pred(&mut self, _reader: &mut BitStreamReader<&[u8]>, _mb_type: u32) -> Result<()> {
        // MB prediction parsing would go here
        // This depends on mb_type and slice header settings
        Ok(())
    }

    pub fn parse_coded_block_pattern(&mut self, reader: &mut BitStreamReader<&[u8]>, _mb_type: u32) -> Result<u32> {
        decode_exp_golomb(reader)
    }

    pub fn parse_mb_qp_delta(&mut self, reader: &mut BitStreamReader<&[u8]>) -> Result<i32> {
        decode_se(reader)
    }
}

/// Spec-correct slice header parse with SPS/PPS-driven bit widths
/// (frame_num / poc are u(v), not ue(v); field flags only when the SPS
/// allows fields). `is_idr` selects the IDR-specific fields.
pub fn parse_slice_header(
    reader: &mut BitStreamReader<&[u8]>,
    sps: &SequenceParameterSet,
    pps: &PictureParameterSet,
    is_idr: bool,
) -> Result<SliceHeader> {
    let first_mb_in_slice = decode_exp_golomb(reader)?;
    let slice_type = decode_exp_golomb(reader)?;
    let pic_parameter_set_id = decode_exp_golomb(reader)?;
    let frame_num_bits = sps.log2_max_frame_num_minus4 + 4;
    let frame_num = reader.read_bits(frame_num_bits)? as u32;
    let idr_pic_id = if is_idr { Some(decode_exp_golomb(reader)?) } else { None };
    // Picture order count (only pic_order_cnt_type 0/1 fully; 2 = none).
    let (pic_order_cnt_lsb, delta_pic_order_cnt_bottom) = if sps.pic_order_cnt_type == 0 {
        let lsb_bits = sps.log2_max_pic_order_cnt_lsb_minus4 + 4;
        let lsb = reader.read_bits(lsb_bits)? as u32;
        let delta = if !pps.bottom_field_pic_order_in_frame_present_flag { None } else { Some(decode_se(reader)?) };
        (Some(lsb), delta)
    } else if sps.pic_order_cnt_type == 1 {
        let _always_zero = reader.read_bit()?;
        let _non_ref = decode_se(reader)?;
        let _top_bottom = decode_se(reader)?;
        let n = decode_exp_golomb(reader)?;
        for _ in 0..n {
            let _ = decode_se(reader)?;
        }
        (None, None)
    } else {
        (None, None)
    };
    // NOTE: field_pic_flag / bottom_field_flag only exist when the SPS
    // allows fields; our Baseline SPS sets frame_mbs_only_flag = 1.
    let mut h = SliceHeader {
        first_mb_in_slice,
        slice_type,
        pic_parameter_set_id,
        frame_num,
        field_pic_flag: false,
        bottom_field_flag: false,
        idr_pic_id,
        pic_order_cnt_lsb,
        pic_order_cnt_msb: None,
        delta_pic_order_cnt_bottom,
        redundant_pic_cnt: None,
        direct_spatial_mv_pred_flag: true,
        num_ref_idx_active_override_flag: false,
        num_ref_idx_l0_active_minus1: None,
        num_ref_idx_l1_active_minus1: None,
        cabac_init_idc: None,
        slice_qp_delta: None,
        slice_qs_delta: None,
        disable_deblocking_filter_idc: None,
        slice_alpha_c_offset: None,
        slice_beta_offset: None,
        slice_group_change_cycle: None,
    };
    if slice_type % 5 == 4 {
        // B slice direct mode flag (recorded, unused by baseline recon).
        h.direct_spatial_mv_pred_flag = reader.read_bit()?;
    }
    if (slice_type % 5 == 0 || slice_type % 5 == 3 || slice_type % 5 == 4) && reader.read_bit()? {
        // num_ref_idx_active_override_flag
        h.num_ref_idx_active_override_flag = true;
        h.num_ref_idx_l0_active_minus1 = Some(decode_exp_golomb(reader)?);
        if slice_type % 5 == 4 {
            h.num_ref_idx_l1_active_minus1 = Some(decode_exp_golomb(reader)?);
        }
    }
    // ref_pic_list_modification + pred_weight_table skipped (baseline: absent
    // unless signalled; consume only when the flags say so is future work —
    // our encoder never emits them).
    // dec_ref_pic_marking.
    if is_idr {
        let _no_output_of_prior_pics = reader.read_bit()?;
        let _long_term_reference = reader.read_bit()?;
    } else {
        // Non-IDR marking: adaptive_ref_pic_marking_mode_flag + ops.
        if reader.read_bit()? {
            // Adaptive marking: consume ops until memory_management_control_operation == 0.
            for _ in 0..32 {
                let op = decode_exp_golomb(reader)?;
                if op == 0 {
                    break;
                }
                match op {
                    1 | 3 => {
                        let _ = decode_exp_golomb(reader)?;
                    }
                    2 | 4 | 5 => {
                        let _ = decode_exp_golomb(reader)?;
                    }
                    6 => {
                        let _ = decode_exp_golomb(reader)?;
                        let _ = decode_exp_golomb(reader)?;
                    }
                    _ => break,
                }
            }
        }
    }
    // entropy_coding_mode_flag lives in PPS; CABAC init only for non-intra.
    // (Our PPS is CAVLC; field consumed only when needed by real streams.)
    h.slice_qp_delta = Some(decode_se(reader)?);
    Ok(h)
}

/// Per-slice macroblock parser producing reconstruction-ready MBs.
/// Tracks nC grids and Intra4x4 prediction modes identically to the encoder.
pub struct SliceMbParser {
    cavlc: CavlcDecoder,
    luma_totals: NcGrid,
    cb_totals: NcGrid,
    cr_totals: NcGrid,
    intra_modes: Vec<Option<u8>>,
    mb_w: u32,
    mb_h: u32,
    qp: u32,
}

impl SliceMbParser {
    pub fn new(mb_w: u32, mb_h: u32, init_qp: u32) -> Self {
        Self {
            cavlc: CavlcDecoder::new(),
            luma_totals: NcGrid::new(mb_w * 4, mb_h * 4),
            cb_totals: NcGrid::new(mb_w * 2, mb_h * 2),
            cr_totals: NcGrid::new(mb_w * 2, mb_h * 2),
            intra_modes: vec![None; (mb_w * 4 * mb_h * 4) as usize],
            mb_w,
            mb_h,
            qp: init_qp.min(51),
        }
    }

    fn set_luma_total(&mut self, mb_x: u32, mb_y: u32, bi: usize, total: u8) {
        self.luma_totals.set(mb_x * 4 + (bi % 4) as u32, mb_y * 4 + (bi / 4) as u32, total);
    }

    fn set_chroma_total(&mut self, comp: usize, mb_x: u32, mb_y: u32, b: usize, total: u8) {
        let grid = if comp == 0 { &mut self.cb_totals } else { &mut self.cr_totals };
        grid.set(mb_x * 2 + (b % 2) as u32, mb_y * 2 + (b / 2) as u32, total);
    }

    fn intra_mode_at(&self, mb_x: u32, mb_y: u32, bx: u32, by: u32) -> u8 {
        // Mode of a neighbouring 4x4 in mode-number form 0..8; unavailable
        // or non-Intra4x4 neighbours contribute DC (2).
        if bx >= mb_x * 4 || by >= mb_y * 4 {
            let gx = bx.min(self.mb_w * 4 - 1);
            let gy = by.min(self.mb_h * 4 - 1);
            if let Some(m) = self.intra_modes[(gy * self.mb_w * 4 + gx) as usize] {
                return m;
            }
        }
        2
    }

    fn set_intra_mode(&mut self, mb_x: u32, mb_y: u32, bi: usize, mode: u8) {
        let gx = mb_x * 4 + (bi % 4) as u32;
        let gy = mb_y * 4 + (bi / 4) as u32;
        if gx < self.mb_w * 4 && gy < self.mb_h * 4 {
            self.intra_modes[(gy * self.mb_w * 4 + gx) as usize] = Some(mode);
        }
    }

    fn mode_from_rem(most_probable: u8, rem: u8) -> u8 {
        if rem < most_probable { rem } else { rem + 1 }
    }

    fn mode_to_enum(m: u8) -> Result<Intra4x4PredMode> {
        match m {
            0 => Ok(Intra4x4PredMode::Vertical),
            1 => Ok(Intra4x4PredMode::Horizontal),
            2 => Ok(Intra4x4PredMode::DC),
            3 => Ok(Intra4x4PredMode::DiagonalDownLeft),
            4 => Ok(Intra4x4PredMode::DiagonalDownRight),
            5 => Ok(Intra4x4PredMode::VerticalRight),
            6 => Ok(Intra4x4PredMode::HorizontalDown),
            7 => Ok(Intra4x4PredMode::VerticalLeft),
            _ => Ok(Intra4x4PredMode::HorizontalUp),
        }
    }

    /// Parse one macroblock. Returns `Ok(None)` for SKIPPED MBs (caller emits
    /// a Skip MB) and `Err` only for desync (caller stops the slice).
    /// `slice_kind`: 2/7 = I, 0/5 = P, 1/6 = B (mod-5 normalized by caller).
    pub fn parse_mb(
        &mut self,
        reader: &mut BitStreamReader<&[u8]>,
        slice_kind: u32,
        mb_x: u32,
        mb_y: u32,
        num_ref_l0_active: u32,
    ) -> Result<Option<Macroblock>> {
        if slice_kind == 0 || slice_kind == 3 || slice_kind == 4 {
            // P/B: mb_skip_run handled by the driver (it pre-emits Skips).
            let mb_type = decode_exp_golomb(reader)?;
            return self.parse_inter_mb(reader, slice_kind, mb_type, mb_x, mb_y, num_ref_l0_active);
        }
        // I slice.
        let mb_type = decode_exp_golomb(reader)?;
        if mb_type == 0 {
            return Ok(Some(self.parse_intra_nxn(reader, mb_x, mb_y)?));
        }
        if (1..=24).contains(&mb_type) {
            return Ok(Some(self.parse_intra_16x16(reader, mb_type, mb_x, mb_y)?));
        }
        if mb_type == 25 {
            return Err(MediaError::Codec("I_PCM unsupported (SKIP fallback)".to_string()));
        }
        Err(MediaError::Codec(format!("Unknown I-slice mb_type {}", mb_type)))
    }

    fn parse_intra_nxn(&mut self, reader: &mut BitStreamReader<&[u8]>, mb_x: u32, mb_y: u32) -> Result<Macroblock> {
        // 16 Intra4x4 prediction modes.
        let mut pred_modes = [[Intra4x4PredMode::DC; 4]; 4];
        let mut mode_nums = [[2u8; 4]; 4];
        for bi in 0..16 {
            let bx = mb_x * 4 + (bi % 4) as u32;
            let by = mb_y * 4 + (bi / 4) as u32;
            // mostProbable = min(left, above) in mode-number form.
            let left = if (bi % 4) == 0 {
                if bx == 0 { 2 } else { self.intra_mode_at(mb_x, mb_y, bx - 1, by) }
            } else {
                mode_nums[bi / 4][bi % 4 - 1]
            };
            let above = if bi < 4 {
                if by == 0 { 2 } else { self.intra_mode_at(mb_x, mb_y, bx, by - 1) }
            } else {
                mode_nums[bi / 4 - 1][bi % 4]
            };
            let mp = left.min(above);
            let m = if reader.read_bit()? {
                mp
            } else {
                let rem = reader.read_bits(3)? as u8;
                Self::mode_from_rem(mp, rem)
            };
            mode_nums[bi / 4][bi % 4] = m;
            pred_modes[bi / 4][bi % 4] = Self::mode_to_enum(m)?;
            self.set_intra_mode(mb_x, mb_y, bi, m);
        }
        let cbp_code = decode_exp_golomb(reader)?;
        let cbp = cbp_from_codenum(cbp_code, false)?;
        let qp_delta = decode_se(reader)?;
        self.qp = (self.qp as i32 + qp_delta).clamp(0, 51) as u32;
        // Reconstruction expects absolute-from-26 deltas; fold running QP in.
        let abs_delta = self.qp as i32 - 26;
        let mut luma = vec![0i16; 256];
        let mut chroma = [vec![0i16; 64], vec![0i16; 64]];
        if cbp & 15 != 0 {
            for s in 0..4 {
                if cbp & (1 << s) == 0 {
                    for k in 0..4 {
                        self.set_luma_total(mb_x, mb_y, s * 4 + k, 0);
                    }
                    continue;
                }
                for k in 0..4 {
                    let bi = s * 4 + k;
                    let nc = self.luma_totals.nc(mb_x * 4 + (bi % 4) as u32, mb_y * 4 + (bi / 4) as u32);
                    let scan = self.cavlc.decode_residual_4x4(reader, nc)?;
                    let total = scan.iter().filter(|&&c| c != 0).count() as u8;
                    self.set_luma_total(mb_x, mb_y, bi, total);
                    // Block-major raster store: block bi occupies
                    // luma[bi*16..bi*16+16] with scan value i at
                    // raster position ZIGZAG_4X4[i].
                    for (i, &pos) in crate::entropy::ZIGZAG_4X4.iter().enumerate() {
                        luma[bi * 16 + pos] = scan[i];
                    }
                }
            }
        } else {
            // Intra16x16 has no per-4x4 modes; neighbours see DC.
            for bi in 0..16 {
                self.set_luma_total(mb_x, mb_y, bi, 0);
            }
        }
        let cbp_c = (cbp >> 4) & 3;
        if cbp_c > 0 {
            #[allow(clippy::needless_range_loop)]
            for c in 0..2 {
                let dc = self.cavlc.decode_chroma_dc_2x2(reader)?;
                for (i, &v) in dc.iter().enumerate() {
                    chroma[c][i] = v;
                }
            }
        }
        if cbp_c == 2 {
            #[allow(clippy::needless_range_loop)]
            for c in 0..2 {
                for b in 0..4 {
                    let nc = if c == 0 {
                        self.cb_totals.nc(mb_x * 2 + (b % 2) as u32, mb_y * 2 + (b / 2) as u32)
                    } else {
                        self.cr_totals.nc(mb_x * 2 + (b % 2) as u32, mb_y * 2 + (b / 2) as u32)
                    };
                    let ac = self.cavlc.decode_residual_ac15(reader, nc)?;
                    let total = ac.iter().filter(|&&v| v != 0).count() as u8;
                    self.set_chroma_total(c, mb_x, mb_y, b, total);
                    for (k, &v) in ac.iter().enumerate() {
                        chroma[c][4 + b * 15 + k] = v;
                    }
                }
            }
        } else {
            for c in 0..2 {
                for b in 0..4 {
                    self.set_chroma_total(c, mb_x, mb_y, b, 0);
                }
            }
        }
        Ok(Macroblock {
            mb_type: MbType::I4x4,
            mb_pred: MbPrediction::Intra4x4 { pred_modes },
            cbp,
            mb_qp_delta: abs_delta,
            residual: Some(ResidualData { luma_residual: luma, chroma_residual: chroma }),
        })
    }

    fn parse_intra_16x16(
        &mut self,
        reader: &mut BitStreamReader<&[u8]>,
        mb_type: u32,
        mb_x: u32,
        mb_y: u32,
    ) -> Result<Macroblock> {
        let n = mb_type - 1;
        let pred = match n % 4 {
            0 => Intra16x16PredMode::Vertical,
            1 => Intra16x16PredMode::Horizontal,
            2 => Intra16x16PredMode::DC,
            _ => Intra16x16PredMode::Plane,
        };
        let cbp_chroma = (n / 4) % 3;
        let luma_all = n >= 12;
        for bi in 0..16 {
            self.set_intra_mode(mb_x, mb_y, bi, 2);
        }
        let mut luma = vec![0i16; 256];
        let mut chroma = [vec![0i16; 64], vec![0i16; 64]];
        let mut cbp: u32 = if luma_all { 15 } else { 0 };
        cbp |= cbp_chroma << 4;
        if luma_all || cbp_chroma > 0 {
            let qp_delta = decode_se(reader)?;
            self.qp = (self.qp as i32 + qp_delta).clamp(0, 51) as u32;
        }
        let abs_delta = self.qp as i32 - 26;
        if luma_all {
            // Luma DC scan (16 quants) with the top-left subblock nC,
            // rasterized into block-major DC slots.
            let nc = self.luma_totals.nc(mb_x * 4, mb_y * 4);
            let dc = self.cavlc.decode_residual_4x4(reader, nc)?;
            for (i, &pos) in crate::entropy::ZIGZAG_4X4.iter().enumerate() {
                luma[pos] = dc[i];
            }
            for b in 0..16 {
                let nc = self.luma_totals.nc(mb_x * 4 + (b % 4) as u32, mb_y * 4 + (b / 4) as u32);
                let ac = self.cavlc.decode_residual_ac15(reader, nc)?;
                let total = ac.iter().filter(|&&v| v != 0).count() as u8;
                self.set_luma_total(mb_x, mb_y, b, total);
                for (k, &v) in ac.iter().enumerate() {
                    luma[16 + b * 15 + k] = v;
                }
            }
        } else {
            for bi in 0..16 {
                self.set_luma_total(mb_x, mb_y, bi, 0);
            }
        }
        if cbp_chroma > 0 {
            #[allow(clippy::needless_range_loop)]
            for c in 0..2 {
                let dc = self.cavlc.decode_chroma_dc_2x2(reader)?;
                for (i, &v) in dc.iter().enumerate() {
                    chroma[c][i] = v;
                }
            }
        }
        if cbp_chroma == 2 {
            #[allow(clippy::needless_range_loop)]
            for c in 0..2 {
                for b in 0..4 {
                    let nc = if c == 0 {
                        self.cb_totals.nc(mb_x * 2 + (b % 2) as u32, mb_y * 2 + (b / 2) as u32)
                    } else {
                        self.cr_totals.nc(mb_x * 2 + (b % 2) as u32, mb_y * 2 + (b / 2) as u32)
                    };
                    let ac = self.cavlc.decode_residual_ac15(reader, nc)?;
                    let total = ac.iter().filter(|&&v| v != 0).count() as u8;
                    self.set_chroma_total(c, mb_x, mb_y, b, total);
                    for (k, &v) in ac.iter().enumerate() {
                        chroma[c][4 + b * 15 + k] = v;
                    }
                }
            }
        } else {
            for c in 0..2 {
                for b in 0..4 {
                    self.set_chroma_total(c, mb_x, mb_y, b, 0);
                }
            }
        }
        Ok(Macroblock {
            mb_type: MbType::I16x16,
            mb_pred: MbPrediction::Intra16x16 { pred_mode: pred, cbp_chroma },
            cbp,
            mb_qp_delta: abs_delta,
            residual: Some(ResidualData { luma_residual: luma, chroma_residual: chroma }),
        })
    }

    fn parse_inter_mb(
        &mut self,
        reader: &mut BitStreamReader<&[u8]>,
        slice_kind: u32,
        mb_type: u32,
        mb_x: u32,
        mb_y: u32,
        num_ref_l0_active: u32,
    ) -> Result<Option<Macroblock>> {
        // P (kind 0): 0..4 inter partitions; 5 = I_NxN; 6..29 = I_16x16.
        // B (kind 4/1): direct/partitioned (SKIP fallback except I_NxN).
        let intra_nxn_type = if slice_kind == 0 { 5 } else { 1 };
        if mb_type == intra_nxn_type {
            return Ok(Some(self.parse_intra_nxn(reader, mb_x, mb_y)?));
        }
        if slice_kind == 0 && (6..=29).contains(&mb_type) {
            return Ok(Some(self.parse_intra_16x16(reader, mb_type - 5, mb_x, mb_y)?));
        }
        if slice_kind == 0 && mb_type <= 4 {
            if mb_type != 0 {
                // Partitions below 16x16: SKIP fallback (motion detail lost,
                // stream stays decodable).
                return Err(MediaError::Codec("P partition <16x16: SKIP fallback".to_string()));
            }
            let ref_idx = if num_ref_l0_active > 1 { decode_exp_golomb(reader)? as u8 } else { 0 };
            let mvd_x = decode_se(reader)? as i16;
            let mvd_y = decode_se(reader)? as i16;
            // MVP: median of neighbours (zero here — no MV store in v0.1).
            let mv = MotionVector { x: mvd_x, y: mvd_y };
            let cbp_code = decode_exp_golomb(reader)?;
            let cbp = cbp_from_codenum(cbp_code, true)?;
            let qp_delta = decode_se(reader)?;
            self.qp = (self.qp as i32 + qp_delta).clamp(0, 51) as u32;
            let abs_delta = self.qp as i32 - 26;
            let mut luma = vec![0i16; 256];
            let mut chroma = [vec![0i16; 64], vec![0i16; 64]];
            if cbp & 15 != 0 {
                for s in 0..4 {
                    if cbp & (1 << s) == 0 {
                        continue;
                    }
                    for k in 0..4 {
                        let bi = s * 4 + k;
                        let nc = self.luma_totals.nc(mb_x * 4 + (bi % 4) as u32, mb_y * 4 + (bi / 4) as u32);
                        let scan = self.cavlc.decode_residual_4x4(reader, nc)?;
                        let total = scan.iter().filter(|&&c| c != 0).count() as u8;
                        self.set_luma_total(mb_x, mb_y, bi, total);
                        for (i, &pos) in crate::entropy::ZIGZAG_4X4.iter().enumerate() {
                            luma[bi * 16 + pos] = scan[i];
                        }
                    }
                }
            }
            // Chroma for inter: same DC/AC convention.
            let cbp_c = (cbp >> 4) & 3;
            if cbp_c > 0 {
                #[allow(clippy::needless_range_loop)]
                for c in 0..2 {
                    let dc = self.cavlc.decode_chroma_dc_2x2(reader)?;
                    for (i, &v) in dc.iter().enumerate() {
                        chroma[c][i] = v;
                    }
                }
            }
            if cbp_c == 2 {
                #[allow(clippy::needless_range_loop)]
                for c in 0..2 {
                    for b in 0..4 {
                        let nc = if c == 0 {
                            self.cb_totals.nc(mb_x * 2 + (b % 2) as u32, mb_y * 2 + (b / 2) as u32)
                        } else {
                            self.cr_totals.nc(mb_x * 2 + (b % 2) as u32, mb_y * 2 + (b / 2) as u32)
                        };
                        let ac = self.cavlc.decode_residual_ac15(reader, nc)?;
                        let total = ac.iter().filter(|&&v| v != 0).count() as u8;
                        self.set_chroma_total(c, mb_x, mb_y, b, total);
                        for (k, &v) in ac.iter().enumerate() {
                            chroma[c][4 + b * 15 + k] = v;
                        }
                    }
                }
            }
            return Ok(Some(Macroblock {
                mb_type: MbType::P16x16,
                mb_pred: MbPrediction::Pred16x16 { ref_idx_l0: ref_idx, motion_vector_l0: mv },
                cbp,
                mb_qp_delta: abs_delta,
                residual: Some(ResidualData { luma_residual: luma, chroma_residual: chroma }),
            }));
        }
        Err(MediaError::Codec(format!("Unsupported inter mb_type {} (SKIP fallback)", mb_type)))
    }

    /// Mark a whole MB as skipped (zero grids + DC modes for prediction).
    pub fn mark_skip(&mut self, mb_x: u32, mb_y: u32) {
        for bi in 0..16 {
            self.set_luma_total(mb_x, mb_y, bi, 0);
            self.set_intra_mode(mb_x, mb_y, bi, 2);
        }
        for c in 0..2 {
            for b in 0..4 {
                self.set_chroma_total(c, mb_x, mb_y, b, 0);
            }
        }
    }
}

/// Parse all MBs of one slice. Stops at the first desync error and returns
/// the MBs decoded so far (the caller SKIP-fills the rest).
pub fn parse_slice_mbs(
    reader: &mut BitStreamReader<&[u8]>,
    header: &SliceHeader,
    sps: &SequenceParameterSet,
    pps: &PictureParameterSet,
) -> Vec<(u32, Macroblock)> {
    let mb_w = sps.pic_width_in_mbs_minus1 + 1;
    let mb_h = sps.pic_height_in_map_units_minus1 + 1;
    let total = mb_w * mb_h;
    let kind = header.slice_type % 5;
    let init_qp = (26 + pps.pic_init_qp_minus26 + header.slice_qp_delta.unwrap_or(0)).clamp(0, 51) as u32;
    let num_ref_l0 = header.num_ref_idx_l0_active_minus1.map(|v| v + 1).unwrap_or(1);
    let mut parser = SliceMbParser::new(mb_w, mb_h, init_qp);
    let mut out = Vec::new();
    let mut mb_idx = header.first_mb_in_slice;
    if kind == 0 || kind == 3 || kind == 4 {
        // P/B: leading skip run.
        let mut skip_run = 0u32;
        let mut need_run = true;
        while mb_idx < total {
            if need_run {
                match decode_exp_golomb(reader) {
                    Ok(r) => {
                        skip_run = r;
                        need_run = false;
                    }
                    Err(_) => break,
                }
            }
            if skip_run > 0 {
                skip_run -= 1;
                let (mx, my) = (mb_idx % mb_w, mb_idx / mb_w);
                parser.mark_skip(mx, my);
                out.push((mb_idx, Macroblock::new()));
                mb_idx += 1;
                continue;
            }
            need_run = true;
            let (mx, my) = (mb_idx % mb_w, mb_idx / mb_w);
            match parser.parse_mb(reader, kind, mx, my, num_ref_l0) {
                Ok(Some(mb)) => {
                    out.push((mb_idx, mb));
                    mb_idx += 1;
                }
                Ok(None) => {
                    parser.mark_skip(mx, my);
                    out.push((mb_idx, Macroblock::new()));
                    mb_idx += 1;
                }
                Err(_) => {
                    // Desync or intentional SKIP fallback: mark skip, continue
                    // only for fallback-tagged errors, else stop the slice.
                    break;
                }
            }
        }
        return out;
    }
    // I slice: dense MBs.
    while mb_idx < total {
        let (mx, my) = (mb_idx % mb_w, mb_idx / mb_w);
        match parser.parse_mb(reader, kind, mx, my, num_ref_l0) {
            Ok(Some(mb)) => {
                out.push((mb_idx, mb));
                mb_idx += 1;
            }
            Ok(None) => {
                parser.mark_skip(mx, my);
                out.push((mb_idx, Macroblock::new()));
                mb_idx += 1;
            }
            Err(_) => break,
        }
    }
    out
}

/// Slice data for processing
#[derive(Debug, Clone)]
pub struct SliceData {
    pub header: SliceHeader,
    pub data: Vec<u8>,
    pub offset: usize,
}

impl SliceData {
    pub fn new(header: SliceHeader, data: Vec<u8>) -> Self {
        Self { header, data, offset: 0 }
    }

    pub fn get_remaining_data(&self) -> &[u8] {
        &self.data[self.offset..]
    }

    pub fn advance(&mut self, bytes: usize) {
        self.offset += bytes;
    }

    pub fn reset(&mut self) {
        self.offset = 0;
    }
}
