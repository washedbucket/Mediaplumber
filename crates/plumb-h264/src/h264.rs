//! H.264 headers: NAL units, sequence and picture parameter sets.

use crate::bitstream::BitStreamReader;
use crate::core::{MediaError, Result};

/// H.264 NAL Unit Types
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NalUnitType {
    Unspecified = 0,
    Slice = 1,
    SliceDPA = 2,
    SliceDPB = 3,
    SliceDPC = 4,
    SliceIDR = 5,
    SEI = 6,
    SPS = 7,
    PPS = 8,
    AUD = 9,
    EndOfSequence = 10,
    EndOfStream = 11,
    Filler = 12,
    SPSEXT = 13,
    Prefix = 14,
    SubsetSPS = 15,
    SliceLayerExt = 19,
    SliceAux = 20,
}

impl NalUnitType {
    pub fn from_u8(value: u8) -> Result<Self> {
        match value {
            0 => Ok(NalUnitType::Unspecified),
            1 => Ok(NalUnitType::Slice),
            2 => Ok(NalUnitType::SliceDPA),
            3 => Ok(NalUnitType::SliceDPB),
            4 => Ok(NalUnitType::SliceDPC),
            5 => Ok(NalUnitType::SliceIDR),
            6 => Ok(NalUnitType::SEI),
            7 => Ok(NalUnitType::SPS),
            8 => Ok(NalUnitType::PPS),
            9 => Ok(NalUnitType::AUD),
            10 => Ok(NalUnitType::EndOfSequence),
            11 => Ok(NalUnitType::EndOfStream),
            12 => Ok(NalUnitType::Filler),
            13 => Ok(NalUnitType::SPSEXT),
            14 => Ok(NalUnitType::Prefix),
            15 => Ok(NalUnitType::SubsetSPS),
            19 => Ok(NalUnitType::SliceLayerExt),
            20 => Ok(NalUnitType::SliceAux),
            _ => Err(MediaError::Codec(format!("Unknown NAL unit type: {}", value))),
        }
    }
}

/// H.264 NAL Unit Header
#[derive(Debug, Clone)]
pub struct NalHeader {
    pub forbidden_zero_bit: bool,
    pub nal_ref_idc: u8,
    pub nal_unit_type: NalUnitType,
}

impl NalHeader {
    pub fn parse(reader: &mut BitStreamReader<&[u8]>) -> Result<Self> {
        let forbidden_zero_bit = reader.read_bit()?;
        if forbidden_zero_bit {
            return Err(MediaError::Codec("Forbidden zero bit set in NAL header".to_string()));
        }

        let nal_ref_idc = reader.read_bits(2)? as u8;
        let nal_unit_type = reader.read_bits(5)? as u8;

        Ok(NalHeader { forbidden_zero_bit, nal_ref_idc, nal_unit_type: NalUnitType::from_u8(nal_unit_type)? })
    }

    pub fn is_key_frame(&self) -> bool {
        self.nal_unit_type == NalUnitType::SliceIDR
    }

    pub fn is_slice(&self) -> bool {
        matches!(self.nal_unit_type, NalUnitType::Slice | NalUnitType::SliceIDR)
    }

    pub fn is_parameter_set(&self) -> bool {
        matches!(self.nal_unit_type, NalUnitType::SPS | NalUnitType::PPS)
    }
}

/// Sequence Parameter Set (SPS)
#[derive(Debug, Clone)]
pub struct SequenceParameterSet {
    pub profile_idc: u8,
    pub constraint_set0_flag: bool,
    pub constraint_set1_flag: bool,
    pub constraint_set2_flag: bool,
    pub constraint_set3_flag: bool,
    pub constraint_set4_flag: bool,
    pub constraint_set5_flag: bool,
    pub reserved_zero_2bits: u8,
    pub level_idc: u8,
    pub seq_parameter_set_id: u32,
    pub chroma_format_idc: u32,
    pub bit_depth_luma_minus8: u32,
    pub bit_depth_chroma_minus8: u32,
    pub qprimey_minus8: u32,
    pub seq_scaling_matrix_present_flag: bool,
    pub log2_max_frame_num_minus4: u32,
    pub pic_order_cnt_type: u32,
    pub log2_max_pic_order_cnt_lsb_minus4: u32,
    pub delta_pic_order_always_zero_flag: bool,
    pub offset_for_non_ref_pic: i32,
    pub offset_for_top_to_bottom_field: i32,
    pub num_ref_frames_in_pic_order_cnt_cycle: u32,
    pub max_num_ref_frames: u32,
    pub gaps_in_frame_num_value_allowed_flag: bool,
    pub pic_width_in_mbs_minus1: u32,
    pub pic_height_in_map_units_minus1: u32,
    pub frame_mbs_only_flag: bool,
    pub mb_adaptive_frame_field_flag: bool,
    pub direct_8x8_inference_flag: bool,
    pub frame_cropping_flag: bool,
    pub frame_crop_left_offset: u32,
    pub frame_crop_right_offset: u32,
    pub frame_crop_top_offset: u32,
    pub frame_crop_bottom_offset: u32,
    pub vui_parameters_present_flag: bool,
}

/// Skip one scaling list (spec 7.3.2.1.1.1) without storing it.
fn skip_scaling_list(reader: &mut BitStreamReader<&[u8]>, size: usize) -> Result<()> {
    let mut next_scale: i32 = 8;
    let mut last_scale: i32 = 8;
    for j in 0..size {
        if next_scale != 0 {
            let delta = reader.read_signed_exp_golomb()?;
            next_scale = (last_scale + delta + 256) % 256;
            let _use_default = j == 0 && next_scale == 0;
        }
        last_scale = if next_scale == 0 { last_scale } else { next_scale };
    }
    Ok(())
}

impl SequenceParameterSet {
    pub fn parse(data: &[u8]) -> Result<Self> {
        let mut reader = BitStreamReader::new(data);

        let profile_idc = reader.read_u8()?;
        let constraint_set0_flag = reader.read_bit()?;
        let constraint_set1_flag = reader.read_bit()?;
        let constraint_set2_flag = reader.read_bit()?;
        let constraint_set3_flag = reader.read_bit()?;
        let constraint_set4_flag = reader.read_bit()?;
        let constraint_set5_flag = reader.read_bit()?;
        let reserved_zero_2bits = reader.read_bits(2)? as u8;
        let level_idc = reader.read_u8()?;

        let seq_parameter_set_id = reader.read_exp_golomb()?;

        let high_profile = profile_idc == 100
            || profile_idc == 110
            || profile_idc == 122
            || profile_idc == 244
            || profile_idc == 44
            || profile_idc == 83
            || profile_idc == 86
            || profile_idc == 118
            || profile_idc == 128
            || profile_idc == 138
            || profile_idc == 139
            || profile_idc == 134;

        let chroma_format_idc = if high_profile {
            reader.read_exp_golomb()?
        } else {
            // Default 4:2:0
            1
        };

        let separate_colour_plane_flag =
            if high_profile && chroma_format_idc == 3 { reader.read_bit()? } else { false };
        let _ = separate_colour_plane_flag;

        let bit_depth_luma_minus8 = if high_profile { reader.read_exp_golomb()? } else { 0 };

        let bit_depth_chroma_minus8 = if high_profile { reader.read_exp_golomb()? } else { 0 };

        let qpprime_y_zero_transform_bypass_flag = if high_profile { reader.read_bit()? } else { false };
        let _ = qpprime_y_zero_transform_bypass_flag;

        // NOTE: no `qprimey_minus8` field exists in H.264 (an earlier
        // revision of this parser misread it as ue(v) here and desynced
        // every Baseline SPS).
        let qprimey_minus8 = 0u32;

        let seq_scaling_matrix_present_flag = if high_profile { reader.read_bit()? } else { false };

        if seq_scaling_matrix_present_flag {
            // Skip scaling lists: 8 (4:2:0/4:0:0) or 12 (4:4:4) lists.
            let list_count = if chroma_format_idc == 3 { 12 } else { 8 };
            for i in 0..list_count {
                if !reader.read_bit()? {
                    // seq_scaling_list_present_flag == 0
                    continue;
                }
                let size = if i < 6 { 16 } else { 64 };
                skip_scaling_list(&mut reader, size)?;
            }
        }

        let log2_max_frame_num_minus4 = reader.read_exp_golomb()?;
        let pic_order_cnt_type = reader.read_exp_golomb()?;

        let (
            log2_max_pic_order_cnt_lsb_minus4,
            delta_pic_order_always_zero_flag,
            offset_for_non_ref_pic,
            offset_for_top_to_bottom_field,
            num_ref_frames_in_pic_order_cnt_cycle,
        ) = if pic_order_cnt_type == 0 {
            let lsb = reader.read_exp_golomb()?;
            (lsb, false, 0, 0, 0)
        } else if pic_order_cnt_type == 1 {
            let delta_pic_order_always_zero_flag = reader.read_bit()?;
            let offset_for_non_ref_pic = reader.read_signed_exp_golomb()?;
            let offset_for_top_to_bottom_field = reader.read_signed_exp_golomb()?;
            let num_ref_frames_in_pic_order_cnt_cycle = reader.read_exp_golomb()?;

            for _ in 0..num_ref_frames_in_pic_order_cnt_cycle {
                // offset_for_ref_frame
                reader.read_signed_exp_golomb()?;
            }

            (
                0,
                delta_pic_order_always_zero_flag,
                offset_for_non_ref_pic,
                offset_for_top_to_bottom_field,
                num_ref_frames_in_pic_order_cnt_cycle,
            )
        } else {
            (0, false, 0, 0, 0)
        };

        let max_num_ref_frames = reader.read_exp_golomb()?;
        let gaps_in_frame_num_value_allowed_flag = reader.read_bit()?;
        let pic_width_in_mbs_minus1 = reader.read_exp_golomb()?;
        let pic_height_in_map_units_minus1 = reader.read_exp_golomb()?;
        let frame_mbs_only_flag = reader.read_bit()?;

        let mb_adaptive_frame_field_flag = if !frame_mbs_only_flag { reader.read_bit()? } else { false };

        let direct_8x8_inference_flag = reader.read_bit()?;
        let frame_cropping_flag = reader.read_bit()?;

        let (frame_crop_left_offset, frame_crop_right_offset, frame_crop_top_offset, frame_crop_bottom_offset) =
            if frame_cropping_flag {
                (
                    reader.read_exp_golomb()?,
                    reader.read_exp_golomb()?,
                    reader.read_exp_golomb()?,
                    reader.read_exp_golomb()?,
                )
            } else {
                (0, 0, 0, 0)
            };

        let vui_parameters_present_flag = reader.read_bit()?;

        // VUI parameters parsing would go here
        Ok(SequenceParameterSet {
            profile_idc,
            constraint_set0_flag,
            constraint_set1_flag,
            constraint_set2_flag,
            constraint_set3_flag,
            constraint_set4_flag,
            constraint_set5_flag,
            reserved_zero_2bits,
            level_idc,
            seq_parameter_set_id,
            chroma_format_idc,
            bit_depth_luma_minus8,
            bit_depth_chroma_minus8,
            qprimey_minus8,
            seq_scaling_matrix_present_flag,
            log2_max_frame_num_minus4,
            pic_order_cnt_type,
            log2_max_pic_order_cnt_lsb_minus4,
            delta_pic_order_always_zero_flag,
            offset_for_non_ref_pic,
            offset_for_top_to_bottom_field,
            num_ref_frames_in_pic_order_cnt_cycle,
            max_num_ref_frames,
            gaps_in_frame_num_value_allowed_flag,
            pic_width_in_mbs_minus1,
            pic_height_in_map_units_minus1,
            frame_mbs_only_flag,
            mb_adaptive_frame_field_flag,
            direct_8x8_inference_flag,
            frame_cropping_flag,
            frame_crop_left_offset,
            frame_crop_right_offset,
            frame_crop_top_offset,
            frame_crop_bottom_offset,
            vui_parameters_present_flag,
        })
    }

    pub fn width(&self) -> u32 {
        (self.pic_width_in_mbs_minus1 + 1) * 16
    }

    pub fn height(&self) -> u32 {
        let height = (self.pic_height_in_map_units_minus1 + 1) * 16;
        if self.frame_mbs_only_flag { height } else { height * 2 }
    }
}

/// Picture Parameter Set (PPS)
#[derive(Debug, Clone)]
pub struct PictureParameterSet {
    pub pic_parameter_set_id: u32,
    pub seq_parameter_set_id: u32,
    pub entropy_coding_mode_flag: bool,
    pub bottom_field_pic_order_in_frame_present_flag: bool,
    pub num_slice_groups_minus1: u32,
    pub num_ref_idx_l0_default_active_minus1: u32,
    pub num_ref_idx_l1_default_active_minus1: u32,
    pub weighted_pred_flag: bool,
    pub weighted_bipred_idc: u32,
    pub pic_init_qp_minus26: i32,
    pub pic_init_qs_minus26: i32,
    pub chroma_qp_index_offset: i32,
    pub deblocking_filter_control_present_flag: bool,
    pub constrained_intra_pred_flag: bool,
    pub redundant_pic_cnt_present_flag: bool,
    // Slice group mapping (omitted for brevity)
    // This would need complex slice group parsing
}

impl PictureParameterSet {
    pub fn parse(data: &[u8]) -> Result<Self> {
        let mut reader = BitStreamReader::new(data);

        let pic_parameter_set_id = reader.read_exp_golomb()?;
        let seq_parameter_set_id = reader.read_exp_golomb()?;
        let entropy_coding_mode_flag = reader.read_bit()?;
        let bottom_field_pic_order_in_frame_present_flag = reader.read_bit()?;
        let num_slice_groups_minus1 = reader.read_exp_golomb()?;

        let num_ref_idx_l0_default_active_minus1 = reader.read_exp_golomb()?;
        let num_ref_idx_l1_default_active_minus1 = reader.read_exp_golomb()?;
        let weighted_pred_flag = reader.read_bit()?;
        let weighted_bipred_idc = reader.read_bits(2)? as u32;
        let pic_init_qp_minus26 = reader.read_signed_exp_golomb()?;
        let pic_init_qs_minus26 = reader.read_signed_exp_golomb()?;
        let chroma_qp_index_offset = reader.read_signed_exp_golomb()?;
        let deblocking_filter_control_present_flag = reader.read_bit()?;
        let constrained_intra_pred_flag = reader.read_bit()?;
        let redundant_pic_cnt_present_flag = reader.read_bit()?;

        Ok(PictureParameterSet {
            pic_parameter_set_id,
            seq_parameter_set_id,
            entropy_coding_mode_flag,
            bottom_field_pic_order_in_frame_present_flag,
            num_slice_groups_minus1,
            num_ref_idx_l0_default_active_minus1,
            num_ref_idx_l1_default_active_minus1,
            weighted_pred_flag,
            weighted_bipred_idc,
            pic_init_qp_minus26,
            pic_init_qs_minus26,
            chroma_qp_index_offset,
            deblocking_filter_control_present_flag,
            constrained_intra_pred_flag,
            redundant_pic_cnt_present_flag,
        })
    }
}

/// H.264 Decoder State
pub struct H264DecoderState {
    pub sps: Option<SequenceParameterSet>,
    pub pps: Option<PictureParameterSet>,
    pub current_frame_num: u32,
    pub reference_frames: Vec<FrameBuffer>,
}

impl Default for H264DecoderState {
    fn default() -> Self {
        Self::new()
    }
}

impl H264DecoderState {
    pub fn new() -> Self {
        Self { sps: None, pps: None, current_frame_num: 0, reference_frames: Vec::new() }
    }

    pub fn process_nal_unit(&mut self, nal_data: &[u8]) -> Result<NalHeader> {
        // Strip Annex-B start code if caller passed it through.
        let mut off = 0usize;
        while off + 3 <= nal_data.len()
            && nal_data[off] == 0x00
            && nal_data[off + 1] == 0x00
            && (nal_data[off + 2] == 0x01
                || (off + 4 <= nal_data.len() && nal_data[off + 2] == 0x00 && nal_data[off + 3] == 0x01))
        {
            if nal_data[off + 2] == 0x01 {
                off += 3;
            } else {
                off += 4;
            }
        }
        let nal_data = &nal_data[off..];
        if nal_data.is_empty() {
            return Err(MediaError::InvalidData("Empty NAL unit".to_string()));
        }
        let mut reader = BitStreamReader::new(nal_data);
        let header = NalHeader::parse(&mut reader)?;

        match header.nal_unit_type {
            NalUnitType::SPS => {
                // Truncated/corrupt SPS in the wild must not kill the stream:
                // keep the header so callers can request more data.
                match SequenceParameterSet::parse(&nal_data[1..]) {
                    Ok(sps) => self.sps = Some(sps),
                    Err(_) => return Ok(header),
                    // Slice payload parsing happens in slice.rs / codec.rs.
                }
            }
            NalUnitType::PPS => match PictureParameterSet::parse(&nal_data[1..]) {
                Ok(pps) => self.pps = Some(pps),
                Err(_) => return Ok(header),
            },
            NalUnitType::Slice | NalUnitType::SliceIDR => {}
            _ => {}
        }

        Ok(header)
    }
}

/// Frame buffer for reference frames
#[derive(Debug, Clone)]
pub struct FrameBuffer {
    pub width: u32,
    pub height: u32,
    pub data: Vec<u8>,
    pub frame_num: u32,
    pub is_reference: bool,
}

impl FrameBuffer {
    pub fn new(width: u32, height: u32) -> Self {
        Self {
            width,
            height,
            // YUV420
            data: vec![0u8; (width * height * 3 / 2) as usize],
            frame_num: 0,
            is_reference: false,
        }
    }
}
