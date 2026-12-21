//! Generated from the Vulkan headers (vulkan_core.h, vk_video/*std*.h): the H.265, AV1 and VP9 decode and the
//! H.264, H.265 and AV1 encode structures, beside those of `vulkan_abi`. Do not edit by hand.

#![allow(non_snake_case, non_camel_case_types, non_upper_case_globals, dead_code)]

use std::ffi::c_void;

use super::vulkan_abi::*;

#[repr(C)]
#[derive(Clone, Copy)]
pub struct VkVideoDecodeH265ProfileInfoKHR {
    pub sType: u32,
    pub pNext: *const c_void,
    pub stdProfileIdc: u32,
}
impl Typed for VkVideoDecodeH265ProfileInfoKHR {
    const TYPE: u32 = 1000187003;
}
#[repr(C)]
#[derive(Clone, Copy)]
pub struct VkVideoDecodeH265CapabilitiesKHR {
    pub sType: u32,
    pub pNext: *mut c_void,
    pub maxLevelIdc: u32,
}
impl Typed for VkVideoDecodeH265CapabilitiesKHR {
    const TYPE: u32 = 1000187000;
}
pub type StdVideoH265VpsFlags = u32;
#[repr(C)]
#[derive(Clone, Copy)]
pub struct StdVideoH265DecPicBufMgr {
    pub max_latency_increase_plus1: [u32; 7],
    pub max_dec_pic_buffering_minus1: [u8; 7],
    pub max_num_reorder_pics: [u8; 7],
}
pub type StdVideoH265HrdFlags = u32;
#[repr(C)]
#[derive(Clone, Copy)]
pub struct StdVideoH265SubLayerHrdParameters {
    pub bit_rate_value_minus1: [u32; 32],
    pub cpb_size_value_minus1: [u32; 32],
    pub cpb_size_du_value_minus1: [u32; 32],
    pub bit_rate_du_value_minus1: [u32; 32],
    pub cbr_flag: u32,
}
#[repr(C)]
#[derive(Clone, Copy)]
pub struct StdVideoH265HrdParameters {
    pub flags: StdVideoH265HrdFlags,
    pub tick_divisor_minus2: u8,
    pub du_cpb_removal_delay_increment_length_minus1: u8,
    pub dpb_output_delay_du_length_minus1: u8,
    pub bit_rate_scale: u8,
    pub cpb_size_scale: u8,
    pub cpb_size_du_scale: u8,
    pub initial_cpb_removal_delay_length_minus1: u8,
    pub au_cpb_removal_delay_length_minus1: u8,
    pub dpb_output_delay_length_minus1: u8,
    pub cpb_cnt_minus1: [u8; 7],
    pub elemental_duration_in_tc_minus1: [u16; 7],
    pub reserved: [u16; 3],
    pub pSubLayerHrdParametersNal: *const StdVideoH265SubLayerHrdParameters,
    pub pSubLayerHrdParametersVcl: *const StdVideoH265SubLayerHrdParameters,
}
pub type StdVideoH265ProfileTierLevelFlags = u32;
#[repr(C)]
#[derive(Clone, Copy)]
pub struct StdVideoH265ProfileTierLevel {
    pub flags: StdVideoH265ProfileTierLevelFlags,
    pub general_profile_idc: u32,
    pub general_level_idc: u32,
}
#[repr(C)]
#[derive(Clone, Copy)]
pub struct StdVideoH265VideoParameterSet {
    pub flags: StdVideoH265VpsFlags,
    pub vps_video_parameter_set_id: u8,
    pub vps_max_sub_layers_minus1: u8,
    pub reserved1: u8,
    pub reserved2: u8,
    pub vps_num_units_in_tick: u32,
    pub vps_time_scale: u32,
    pub vps_num_ticks_poc_diff_one_minus1: u32,
    pub reserved3: u32,
    pub pDecPicBufMgr: *const StdVideoH265DecPicBufMgr,
    pub pHrdParameters: *const StdVideoH265HrdParameters,
    pub pProfileTierLevel: *const StdVideoH265ProfileTierLevel,
}
pub type StdVideoH265SpsFlags = u32;
#[repr(C)]
#[derive(Clone, Copy)]
pub struct StdVideoH265ScalingLists {
    pub ScalingList4x4: [[u8; 16]; 6],
    pub ScalingList8x8: [[u8; 64]; 6],
    pub ScalingList16x16: [[u8; 64]; 6],
    pub ScalingList32x32: [[u8; 64]; 2],
    pub ScalingListDCCoef16x16: [u8; 6],
    pub ScalingListDCCoef32x32: [u8; 2],
}
pub type StdVideoH265ShortTermRefPicSetFlags = u32;
#[repr(C)]
#[derive(Clone, Copy)]
pub struct StdVideoH265ShortTermRefPicSet {
    pub flags: StdVideoH265ShortTermRefPicSetFlags,
    pub delta_idx_minus1: u32,
    pub use_delta_flag: u16,
    pub abs_delta_rps_minus1: u16,
    pub used_by_curr_pic_flag: u16,
    pub used_by_curr_pic_s0_flag: u16,
    pub used_by_curr_pic_s1_flag: u16,
    pub reserved1: u16,
    pub reserved2: u8,
    pub reserved3: u8,
    pub num_negative_pics: u8,
    pub num_positive_pics: u8,
    pub delta_poc_s0_minus1: [u16; 16],
    pub delta_poc_s1_minus1: [u16; 16],
}
#[repr(C)]
#[derive(Clone, Copy)]
pub struct StdVideoH265LongTermRefPicsSps {
    pub used_by_curr_pic_lt_sps_flag: u32,
    pub lt_ref_pic_poc_lsb_sps: [u32; 32],
}
pub type StdVideoH265SpsVuiFlags = u32;
#[repr(C)]
#[derive(Clone, Copy)]
pub struct StdVideoH265SequenceParameterSetVui {
    pub flags: StdVideoH265SpsVuiFlags,
    pub aspect_ratio_idc: u32,
    pub sar_width: u16,
    pub sar_height: u16,
    pub video_format: u8,
    pub colour_primaries: u8,
    pub transfer_characteristics: u8,
    pub matrix_coeffs: u8,
    pub chroma_sample_loc_type_top_field: u8,
    pub chroma_sample_loc_type_bottom_field: u8,
    pub reserved1: u8,
    pub reserved2: u8,
    pub def_disp_win_left_offset: u16,
    pub def_disp_win_right_offset: u16,
    pub def_disp_win_top_offset: u16,
    pub def_disp_win_bottom_offset: u16,
    pub vui_num_units_in_tick: u32,
    pub vui_time_scale: u32,
    pub vui_num_ticks_poc_diff_one_minus1: u32,
    pub min_spatial_segmentation_idc: u16,
    pub reserved3: u16,
    pub max_bytes_per_pic_denom: u8,
    pub max_bits_per_min_cu_denom: u8,
    pub log2_max_mv_length_horizontal: u8,
    pub log2_max_mv_length_vertical: u8,
    pub pHrdParameters: *const StdVideoH265HrdParameters,
}
#[repr(C)]
#[derive(Clone, Copy)]
pub struct StdVideoH265PredictorPaletteEntries {
    pub PredictorPaletteEntries: [[u16; 128]; 3],
}
#[repr(C)]
#[derive(Clone, Copy)]
pub struct StdVideoH265SequenceParameterSet {
    pub flags: StdVideoH265SpsFlags,
    pub chroma_format_idc: u32,
    pub pic_width_in_luma_samples: u32,
    pub pic_height_in_luma_samples: u32,
    pub sps_video_parameter_set_id: u8,
    pub sps_max_sub_layers_minus1: u8,
    pub sps_seq_parameter_set_id: u8,
    pub bit_depth_luma_minus8: u8,
    pub bit_depth_chroma_minus8: u8,
    pub log2_max_pic_order_cnt_lsb_minus4: u8,
    pub log2_min_luma_coding_block_size_minus3: u8,
    pub log2_diff_max_min_luma_coding_block_size: u8,
    pub log2_min_luma_transform_block_size_minus2: u8,
    pub log2_diff_max_min_luma_transform_block_size: u8,
    pub max_transform_hierarchy_depth_inter: u8,
    pub max_transform_hierarchy_depth_intra: u8,
    pub num_short_term_ref_pic_sets: u8,
    pub num_long_term_ref_pics_sps: u8,
    pub pcm_sample_bit_depth_luma_minus1: u8,
    pub pcm_sample_bit_depth_chroma_minus1: u8,
    pub log2_min_pcm_luma_coding_block_size_minus3: u8,
    pub log2_diff_max_min_pcm_luma_coding_block_size: u8,
    pub reserved1: u8,
    pub reserved2: u8,
    pub palette_max_size: u8,
    pub delta_palette_max_predictor_size: u8,
    pub motion_vector_resolution_control_idc: u8,
    pub sps_num_palette_predictor_initializers_minus1: u8,
    pub conf_win_left_offset: u32,
    pub conf_win_right_offset: u32,
    pub conf_win_top_offset: u32,
    pub conf_win_bottom_offset: u32,
    pub pProfileTierLevel: *const StdVideoH265ProfileTierLevel,
    pub pDecPicBufMgr: *const StdVideoH265DecPicBufMgr,
    pub pScalingLists: *const StdVideoH265ScalingLists,
    pub pShortTermRefPicSet: *const StdVideoH265ShortTermRefPicSet,
    pub pLongTermRefPicsSps: *const StdVideoH265LongTermRefPicsSps,
    pub pSequenceParameterSetVui: *const StdVideoH265SequenceParameterSetVui,
    pub pPredictorPaletteEntries: *const StdVideoH265PredictorPaletteEntries,
}
pub type StdVideoH265PpsFlags = u32;
#[repr(C)]
#[derive(Clone, Copy)]
pub struct StdVideoH265PictureParameterSet {
    pub flags: StdVideoH265PpsFlags,
    pub pps_pic_parameter_set_id: u8,
    pub pps_seq_parameter_set_id: u8,
    pub sps_video_parameter_set_id: u8,
    pub num_extra_slice_header_bits: u8,
    pub num_ref_idx_l0_default_active_minus1: u8,
    pub num_ref_idx_l1_default_active_minus1: u8,
    pub init_qp_minus26: i8,
    pub diff_cu_qp_delta_depth: u8,
    pub pps_cb_qp_offset: i8,
    pub pps_cr_qp_offset: i8,
    pub pps_beta_offset_div2: i8,
    pub pps_tc_offset_div2: i8,
    pub log2_parallel_merge_level_minus2: u8,
    pub log2_max_transform_skip_block_size_minus2: u8,
    pub diff_cu_chroma_qp_offset_depth: u8,
    pub chroma_qp_offset_list_len_minus1: u8,
    pub cb_qp_offset_list: [i8; 6],
    pub cr_qp_offset_list: [i8; 6],
    pub log2_sao_offset_scale_luma: u8,
    pub log2_sao_offset_scale_chroma: u8,
    pub pps_act_y_qp_offset_plus5: i8,
    pub pps_act_cb_qp_offset_plus5: i8,
    pub pps_act_cr_qp_offset_plus3: i8,
    pub pps_num_palette_predictor_initializers: u8,
    pub luma_bit_depth_entry_minus8: u8,
    pub chroma_bit_depth_entry_minus8: u8,
    pub num_tile_columns_minus1: u8,
    pub num_tile_rows_minus1: u8,
    pub reserved1: u8,
    pub reserved2: u8,
    pub column_width_minus1: [u16; 19],
    pub row_height_minus1: [u16; 21],
    pub reserved3: u32,
    pub pScalingLists: *const StdVideoH265ScalingLists,
    pub pPredictorPaletteEntries: *const StdVideoH265PredictorPaletteEntries,
}
#[repr(C)]
#[derive(Clone, Copy)]
pub struct VkVideoDecodeH265SessionParametersAddInfoKHR {
    pub sType: u32,
    pub pNext: *const c_void,
    pub stdVPSCount: u32,
    pub pStdVPSs: *const StdVideoH265VideoParameterSet,
    pub stdSPSCount: u32,
    pub pStdSPSs: *const StdVideoH265SequenceParameterSet,
    pub stdPPSCount: u32,
    pub pStdPPSs: *const StdVideoH265PictureParameterSet,
}
impl Typed for VkVideoDecodeH265SessionParametersAddInfoKHR {
    const TYPE: u32 = 1000187002;
}
#[repr(C)]
#[derive(Clone, Copy)]
pub struct VkVideoDecodeH265SessionParametersCreateInfoKHR {
    pub sType: u32,
    pub pNext: *const c_void,
    pub maxStdVPSCount: u32,
    pub maxStdSPSCount: u32,
    pub maxStdPPSCount: u32,
    pub pParametersAddInfo: *const VkVideoDecodeH265SessionParametersAddInfoKHR,
}
impl Typed for VkVideoDecodeH265SessionParametersCreateInfoKHR {
    const TYPE: u32 = 1000187001;
}
pub type StdVideoDecodeH265PictureInfoFlags = u32;
#[repr(C)]
#[derive(Clone, Copy)]
pub struct StdVideoDecodeH265PictureInfo {
    pub flags: StdVideoDecodeH265PictureInfoFlags,
    pub sps_video_parameter_set_id: u8,
    pub pps_seq_parameter_set_id: u8,
    pub pps_pic_parameter_set_id: u8,
    pub NumDeltaPocsOfRefRpsIdx: u8,
    pub PicOrderCntVal: i32,
    pub NumBitsForSTRefPicSetInSlice: u16,
    pub reserved: u16,
    pub RefPicSetStCurrBefore: [u8; 8],
    pub RefPicSetStCurrAfter: [u8; 8],
    pub RefPicSetLtCurr: [u8; 8],
}
#[repr(C)]
#[derive(Clone, Copy)]
pub struct VkVideoDecodeH265PictureInfoKHR {
    pub sType: u32,
    pub pNext: *const c_void,
    pub pStdPictureInfo: *const StdVideoDecodeH265PictureInfo,
    pub sliceSegmentCount: u32,
    pub pSliceSegmentOffsets: *const u32,
}
impl Typed for VkVideoDecodeH265PictureInfoKHR {
    const TYPE: u32 = 1000187004;
}
pub type StdVideoDecodeH265ReferenceInfoFlags = u32;
#[repr(C)]
#[derive(Clone, Copy)]
pub struct StdVideoDecodeH265ReferenceInfo {
    pub flags: StdVideoDecodeH265ReferenceInfoFlags,
    pub PicOrderCntVal: i32,
}
#[repr(C)]
#[derive(Clone, Copy)]
pub struct VkVideoDecodeH265DpbSlotInfoKHR {
    pub sType: u32,
    pub pNext: *const c_void,
    pub pStdReferenceInfo: *const StdVideoDecodeH265ReferenceInfo,
}
impl Typed for VkVideoDecodeH265DpbSlotInfoKHR {
    const TYPE: u32 = 1000187005;
}
#[repr(C)]
#[derive(Clone, Copy)]
pub struct VkVideoDecodeAV1ProfileInfoKHR {
    pub sType: u32,
    pub pNext: *const c_void,
    pub stdProfile: u32,
    pub filmGrainSupport: u32,
}
impl Typed for VkVideoDecodeAV1ProfileInfoKHR {
    const TYPE: u32 = 1000512003;
}
#[repr(C)]
#[derive(Clone, Copy)]
pub struct VkVideoDecodeAV1CapabilitiesKHR {
    pub sType: u32,
    pub pNext: *mut c_void,
    pub maxLevel: u32,
}
impl Typed for VkVideoDecodeAV1CapabilitiesKHR {
    const TYPE: u32 = 1000512000;
}
pub type StdVideoAV1SequenceHeaderFlags = u32;
pub type StdVideoAV1ColorConfigFlags = u32;
#[repr(C)]
#[derive(Clone, Copy)]
pub struct StdVideoAV1ColorConfig {
    pub flags: StdVideoAV1ColorConfigFlags,
    pub BitDepth: u8,
    pub subsampling_x: u8,
    pub subsampling_y: u8,
    pub reserved1: u8,
    pub color_primaries: u32,
    pub transfer_characteristics: u32,
    pub matrix_coefficients: u32,
    pub chroma_sample_position: u32,
}
pub type StdVideoAV1TimingInfoFlags = u32;
#[repr(C)]
#[derive(Clone, Copy)]
pub struct StdVideoAV1TimingInfo {
    pub flags: StdVideoAV1TimingInfoFlags,
    pub num_units_in_display_tick: u32,
    pub time_scale: u32,
    pub num_ticks_per_picture_minus_1: u32,
}
#[repr(C)]
#[derive(Clone, Copy)]
pub struct StdVideoAV1SequenceHeader {
    pub flags: StdVideoAV1SequenceHeaderFlags,
    pub seq_profile: u32,
    pub frame_width_bits_minus_1: u8,
    pub frame_height_bits_minus_1: u8,
    pub max_frame_width_minus_1: u16,
    pub max_frame_height_minus_1: u16,
    pub delta_frame_id_length_minus_2: u8,
    pub additional_frame_id_length_minus_1: u8,
    pub order_hint_bits_minus_1: u8,
    pub seq_force_integer_mv: u8,
    pub seq_force_screen_content_tools: u8,
    pub reserved1: [u8; 5],
    pub pColorConfig: *const StdVideoAV1ColorConfig,
    pub pTimingInfo: *const StdVideoAV1TimingInfo,
}
#[repr(C)]
#[derive(Clone, Copy)]
pub struct VkVideoDecodeAV1SessionParametersCreateInfoKHR {
    pub sType: u32,
    pub pNext: *const c_void,
    pub pStdSequenceHeader: *const StdVideoAV1SequenceHeader,
}
impl Typed for VkVideoDecodeAV1SessionParametersCreateInfoKHR {
    const TYPE: u32 = 1000512004;
}
pub type StdVideoDecodeAV1PictureInfoFlags = u32;
pub type StdVideoAV1TileInfoFlags = u32;
#[repr(C)]
#[derive(Clone, Copy)]
pub struct StdVideoAV1TileInfo {
    pub flags: StdVideoAV1TileInfoFlags,
    pub TileCols: u8,
    pub TileRows: u8,
    pub context_update_tile_id: u16,
    pub tile_size_bytes_minus_1: u8,
    pub reserved1: [u8; 7],
    pub pMiColStarts: *const u16,
    pub pMiRowStarts: *const u16,
    pub pWidthInSbsMinus1: *const u16,
    pub pHeightInSbsMinus1: *const u16,
}
pub type StdVideoAV1QuantizationFlags = u32;
#[repr(C)]
#[derive(Clone, Copy)]
pub struct StdVideoAV1Quantization {
    pub flags: StdVideoAV1QuantizationFlags,
    pub base_q_idx: u8,
    pub DeltaQYDc: i8,
    pub DeltaQUDc: i8,
    pub DeltaQUAc: i8,
    pub DeltaQVDc: i8,
    pub DeltaQVAc: i8,
    pub qm_y: u8,
    pub qm_u: u8,
    pub qm_v: u8,
}
#[repr(C)]
#[derive(Clone, Copy)]
pub struct StdVideoAV1Segmentation {
    pub FeatureEnabled: [u8; 8],
    pub FeatureData: [[i16; 8]; 8],
}
pub type StdVideoAV1LoopFilterFlags = u32;
#[repr(C)]
#[derive(Clone, Copy)]
pub struct StdVideoAV1LoopFilter {
    pub flags: StdVideoAV1LoopFilterFlags,
    pub loop_filter_level: [u8; 4],
    pub loop_filter_sharpness: u8,
    pub update_ref_delta: u8,
    pub loop_filter_ref_deltas: [i8; 8],
    pub update_mode_delta: u8,
    pub loop_filter_mode_deltas: [i8; 2],
}
#[repr(C)]
#[derive(Clone, Copy)]
pub struct StdVideoAV1CDEF {
    pub cdef_damping_minus_3: u8,
    pub cdef_bits: u8,
    pub cdef_y_pri_strength: [u8; 8],
    pub cdef_y_sec_strength: [u8; 8],
    pub cdef_uv_pri_strength: [u8; 8],
    pub cdef_uv_sec_strength: [u8; 8],
}
#[repr(C)]
#[derive(Clone, Copy)]
pub struct StdVideoAV1LoopRestoration {
    pub FrameRestorationType: [u32; 3],
    pub LoopRestorationSize: [u16; 3],
}
#[repr(C)]
#[derive(Clone, Copy)]
pub struct StdVideoAV1GlobalMotion {
    pub GmType: [u8; 8],
    pub gm_params: [[i32; 6]; 8],
}
pub type StdVideoAV1FilmGrainFlags = u32;
#[repr(C)]
#[derive(Clone, Copy)]
pub struct StdVideoAV1FilmGrain {
    pub flags: StdVideoAV1FilmGrainFlags,
    pub grain_scaling_minus_8: u8,
    pub ar_coeff_lag: u8,
    pub ar_coeff_shift_minus_6: u8,
    pub grain_scale_shift: u8,
    pub grain_seed: u16,
    pub film_grain_params_ref_idx: u8,
    pub num_y_points: u8,
    pub point_y_value: [u8; 14],
    pub point_y_scaling: [u8; 14],
    pub num_cb_points: u8,
    pub point_cb_value: [u8; 10],
    pub point_cb_scaling: [u8; 10],
    pub num_cr_points: u8,
    pub point_cr_value: [u8; 10],
    pub point_cr_scaling: [u8; 10],
    pub ar_coeffs_y_plus_128: [i8; 24],
    pub ar_coeffs_cb_plus_128: [i8; 25],
    pub ar_coeffs_cr_plus_128: [i8; 25],
    pub cb_mult: u8,
    pub cb_luma_mult: u8,
    pub cb_offset: u16,
    pub cr_mult: u8,
    pub cr_luma_mult: u8,
    pub cr_offset: u16,
}
#[repr(C)]
#[derive(Clone, Copy)]
pub struct StdVideoDecodeAV1PictureInfo {
    pub flags: StdVideoDecodeAV1PictureInfoFlags,
    pub frame_type: u32,
    pub current_frame_id: u32,
    pub OrderHint: u8,
    pub primary_ref_frame: u8,
    pub refresh_frame_flags: u8,
    pub reserved1: u8,
    pub interpolation_filter: u32,
    pub TxMode: u32,
    pub delta_q_res: u8,
    pub delta_lf_res: u8,
    pub SkipModeFrame: [u8; 2],
    pub coded_denom: u8,
    pub reserved2: [u8; 3],
    pub OrderHints: [u8; 8],
    pub expectedFrameId: [u32; 8],
    pub pTileInfo: *const StdVideoAV1TileInfo,
    pub pQuantization: *const StdVideoAV1Quantization,
    pub pSegmentation: *const StdVideoAV1Segmentation,
    pub pLoopFilter: *const StdVideoAV1LoopFilter,
    pub pCDEF: *const StdVideoAV1CDEF,
    pub pLoopRestoration: *const StdVideoAV1LoopRestoration,
    pub pGlobalMotion: *const StdVideoAV1GlobalMotion,
    pub pFilmGrain: *const StdVideoAV1FilmGrain,
}
#[repr(C)]
#[derive(Clone, Copy)]
pub struct VkVideoDecodeAV1PictureInfoKHR {
    pub sType: u32,
    pub pNext: *const c_void,
    pub pStdPictureInfo: *const StdVideoDecodeAV1PictureInfo,
    pub referenceNameSlotIndices: [i32; 7],
    pub frameHeaderOffset: u32,
    pub tileCount: u32,
    pub pTileOffsets: *const u32,
    pub pTileSizes: *const u32,
}
impl Typed for VkVideoDecodeAV1PictureInfoKHR {
    const TYPE: u32 = 1000512001;
}
pub type StdVideoDecodeAV1ReferenceInfoFlags = u32;
#[repr(C)]
#[derive(Clone, Copy)]
pub struct StdVideoDecodeAV1ReferenceInfo {
    pub flags: StdVideoDecodeAV1ReferenceInfoFlags,
    pub frame_type: u8,
    pub RefFrameSignBias: u8,
    pub OrderHint: u8,
    pub SavedOrderHints: [u8; 8],
}
#[repr(C)]
#[derive(Clone, Copy)]
pub struct VkVideoDecodeAV1DpbSlotInfoKHR {
    pub sType: u32,
    pub pNext: *const c_void,
    pub pStdReferenceInfo: *const StdVideoDecodeAV1ReferenceInfo,
}
impl Typed for VkVideoDecodeAV1DpbSlotInfoKHR {
    const TYPE: u32 = 1000512005;
}
#[repr(C)]
#[derive(Clone, Copy)]
pub struct VkVideoDecodeVP9ProfileInfoKHR {
    pub sType: u32,
    pub pNext: *const c_void,
    pub stdProfile: u32,
}
impl Typed for VkVideoDecodeVP9ProfileInfoKHR {
    const TYPE: u32 = 1000514003;
}
#[repr(C)]
#[derive(Clone, Copy)]
pub struct VkVideoDecodeVP9CapabilitiesKHR {
    pub sType: u32,
    pub pNext: *mut c_void,
    pub maxLevel: u32,
}
impl Typed for VkVideoDecodeVP9CapabilitiesKHR {
    const TYPE: u32 = 1000514001;
}
pub type StdVideoDecodeVP9PictureInfoFlags = u32;
pub type StdVideoVP9ColorConfigFlags = u32;
#[repr(C)]
#[derive(Clone, Copy)]
pub struct StdVideoVP9ColorConfig {
    pub flags: StdVideoVP9ColorConfigFlags,
    pub BitDepth: u8,
    pub subsampling_x: u8,
    pub subsampling_y: u8,
    pub reserved1: u8,
    pub color_space: u32,
}
pub type StdVideoVP9LoopFilterFlags = u32;
#[repr(C)]
#[derive(Clone, Copy)]
pub struct StdVideoVP9LoopFilter {
    pub flags: StdVideoVP9LoopFilterFlags,
    pub loop_filter_level: u8,
    pub loop_filter_sharpness: u8,
    pub update_ref_delta: u8,
    pub loop_filter_ref_deltas: [i8; 4],
    pub update_mode_delta: u8,
    pub loop_filter_mode_deltas: [i8; 2],
}
pub type StdVideoVP9SegmentationFlags = u32;
#[repr(C)]
#[derive(Clone, Copy)]
pub struct StdVideoVP9Segmentation {
    pub flags: StdVideoVP9SegmentationFlags,
    pub segmentation_tree_probs: [u8; 7],
    pub segmentation_pred_prob: [u8; 3],
    pub FeatureEnabled: [u8; 8],
    pub FeatureData: [[i16; 4]; 8],
}
#[repr(C)]
#[derive(Clone, Copy)]
pub struct StdVideoDecodeVP9PictureInfo {
    pub flags: StdVideoDecodeVP9PictureInfoFlags,
    pub profile: u32,
    pub frame_type: u32,
    pub frame_context_idx: u8,
    pub reset_frame_context: u8,
    pub refresh_frame_flags: u8,
    pub ref_frame_sign_bias_mask: u8,
    pub interpolation_filter: u32,
    pub base_q_idx: u8,
    pub delta_q_y_dc: i8,
    pub delta_q_uv_dc: i8,
    pub delta_q_uv_ac: i8,
    pub tile_cols_log2: u8,
    pub tile_rows_log2: u8,
    pub reserved1: [u16; 3],
    pub pColorConfig: *const StdVideoVP9ColorConfig,
    pub pLoopFilter: *const StdVideoVP9LoopFilter,
    pub pSegmentation: *const StdVideoVP9Segmentation,
}
#[repr(C)]
#[derive(Clone, Copy)]
pub struct VkVideoDecodeVP9PictureInfoKHR {
    pub sType: u32,
    pub pNext: *const c_void,
    pub pStdPictureInfo: *const StdVideoDecodeVP9PictureInfo,
    pub referenceNameSlotIndices: [i32; 3],
    pub uncompressedHeaderOffset: u32,
    pub compressedHeaderOffset: u32,
    pub tilesOffset: u32,
}
impl Typed for VkVideoDecodeVP9PictureInfoKHR {
    const TYPE: u32 = 1000514002;
}
#[repr(C)]
#[derive(Clone, Copy)]
pub struct VkVideoEncodeInfoKHR {
    pub sType: u32,
    pub pNext: *const c_void,
    pub flags: u32,
    pub dstBuffer: u64,
    pub dstBufferOffset: u64,
    pub dstBufferRange: u64,
    pub srcPictureResource: VkVideoPictureResourceInfoKHR,
    pub pSetupReferenceSlot: *const VkVideoReferenceSlotInfoKHR,
    pub referenceSlotCount: u32,
    pub pReferenceSlots: *const VkVideoReferenceSlotInfoKHR,
    pub precedingExternallyEncodedBytes: u32,
}
impl Typed for VkVideoEncodeInfoKHR {
    const TYPE: u32 = 1000299000;
}
#[repr(C)]
#[derive(Clone, Copy)]
pub struct VkVideoEncodeCapabilitiesKHR {
    pub sType: u32,
    pub pNext: *mut c_void,
    pub flags: u32,
    pub rateControlModes: u32,
    pub maxRateControlLayers: u32,
    pub maxBitrate: u64,
    pub maxQualityLevels: u32,
    pub encodeInputPictureGranularity: VkExtent2D,
    pub supportedEncodeFeedbackFlags: u32,
}
impl Typed for VkVideoEncodeCapabilitiesKHR {
    const TYPE: u32 = 1000299003;
}
#[repr(C)]
#[derive(Clone, Copy)]
pub struct VkVideoEncodeUsageInfoKHR {
    pub sType: u32,
    pub pNext: *const c_void,
    pub videoUsageHints: u32,
    pub videoContentHints: u32,
    pub tuningMode: u32,
}
impl Typed for VkVideoEncodeUsageInfoKHR {
    const TYPE: u32 = 1000299004;
}
#[repr(C)]
#[derive(Clone, Copy)]
pub struct VkVideoEncodeRateControlLayerInfoKHR {
    pub sType: u32,
    pub pNext: *const c_void,
    pub averageBitrate: u64,
    pub maxBitrate: u64,
    pub frameRateNumerator: u32,
    pub frameRateDenominator: u32,
}
impl Typed for VkVideoEncodeRateControlLayerInfoKHR {
    const TYPE: u32 = 1000299002;
}
#[repr(C)]
#[derive(Clone, Copy)]
pub struct VkVideoEncodeRateControlInfoKHR {
    pub sType: u32,
    pub pNext: *const c_void,
    pub flags: u32,
    pub rateControlMode: u32,
    pub layerCount: u32,
    pub pLayers: *const VkVideoEncodeRateControlLayerInfoKHR,
    pub virtualBufferSizeInMs: u32,
    pub initialVirtualBufferSizeInMs: u32,
}
impl Typed for VkVideoEncodeRateControlInfoKHR {
    const TYPE: u32 = 1000299001;
}
#[repr(C)]
#[derive(Clone, Copy)]
pub struct VkQueryPoolCreateInfo {
    pub sType: u32,
    pub pNext: *const c_void,
    pub flags: u32,
    pub queryType: u32,
    pub queryCount: u32,
    pub pipelineStatistics: u32,
}
impl Typed for VkQueryPoolCreateInfo {
    const TYPE: u32 = 11;
}
#[repr(C)]
#[derive(Clone, Copy)]
pub struct VkQueryPoolVideoEncodeFeedbackCreateInfoKHR {
    pub sType: u32,
    pub pNext: *const c_void,
    pub encodeFeedbackFlags: u32,
}
impl Typed for VkQueryPoolVideoEncodeFeedbackCreateInfoKHR {
    const TYPE: u32 = 1000299005;
}
#[repr(C)]
#[derive(Clone, Copy)]
pub struct VkVideoEncodeSessionParametersGetInfoKHR {
    pub sType: u32,
    pub pNext: *const c_void,
    pub videoSessionParameters: u64,
}
impl Typed for VkVideoEncodeSessionParametersGetInfoKHR {
    const TYPE: u32 = 1000299009;
}
#[repr(C)]
#[derive(Clone, Copy)]
pub struct VkVideoEncodeSessionParametersFeedbackInfoKHR {
    pub sType: u32,
    pub pNext: *mut c_void,
    pub hasOverrides: u32,
}
impl Typed for VkVideoEncodeSessionParametersFeedbackInfoKHR {
    const TYPE: u32 = 1000299010;
}
#[repr(C)]
#[derive(Clone, Copy)]
pub struct VkVideoEncodeH264ProfileInfoKHR {
    pub sType: u32,
    pub pNext: *const c_void,
    pub stdProfileIdc: u32,
}
impl Typed for VkVideoEncodeH264ProfileInfoKHR {
    const TYPE: u32 = 1000038007;
}
#[repr(C)]
#[derive(Clone, Copy)]
pub struct VkVideoEncodeH264CapabilitiesKHR {
    pub sType: u32,
    pub pNext: *mut c_void,
    pub flags: u32,
    pub maxLevelIdc: u32,
    pub maxSliceCount: u32,
    pub maxPPictureL0ReferenceCount: u32,
    pub maxBPictureL0ReferenceCount: u32,
    pub maxL1ReferenceCount: u32,
    pub maxTemporalLayerCount: u32,
    pub expectDyadicTemporalLayerPattern: u32,
    pub minQp: i32,
    pub maxQp: i32,
    pub prefersGopRemainingFrames: u32,
    pub requiresGopRemainingFrames: u32,
    pub stdSyntaxFlags: u32,
}
impl Typed for VkVideoEncodeH264CapabilitiesKHR {
    const TYPE: u32 = 1000038000;
}
#[repr(C)]
#[derive(Clone, Copy)]
pub struct VkVideoEncodeH264SessionCreateInfoKHR {
    pub sType: u32,
    pub pNext: *const c_void,
    pub useMaxLevelIdc: u32,
    pub maxLevelIdc: u32,
}
impl Typed for VkVideoEncodeH264SessionCreateInfoKHR {
    const TYPE: u32 = 1000038010;
}
#[repr(C)]
#[derive(Clone, Copy)]
pub struct VkVideoEncodeH264SessionParametersAddInfoKHR {
    pub sType: u32,
    pub pNext: *const c_void,
    pub stdSPSCount: u32,
    pub pStdSPSs: *const StdVideoH264SequenceParameterSet,
    pub stdPPSCount: u32,
    pub pStdPPSs: *const StdVideoH264PictureParameterSet,
}
impl Typed for VkVideoEncodeH264SessionParametersAddInfoKHR {
    const TYPE: u32 = 1000038002;
}
#[repr(C)]
#[derive(Clone, Copy)]
pub struct VkVideoEncodeH264SessionParametersCreateInfoKHR {
    pub sType: u32,
    pub pNext: *const c_void,
    pub maxStdSPSCount: u32,
    pub maxStdPPSCount: u32,
    pub pParametersAddInfo: *const VkVideoEncodeH264SessionParametersAddInfoKHR,
}
impl Typed for VkVideoEncodeH264SessionParametersCreateInfoKHR {
    const TYPE: u32 = 1000038001;
}
#[repr(C)]
#[derive(Clone, Copy)]
pub struct VkVideoEncodeH264SessionParametersGetInfoKHR {
    pub sType: u32,
    pub pNext: *const c_void,
    pub writeStdSPS: u32,
    pub writeStdPPS: u32,
    pub stdSPSId: u32,
    pub stdPPSId: u32,
}
impl Typed for VkVideoEncodeH264SessionParametersGetInfoKHR {
    const TYPE: u32 = 1000038012;
}
#[repr(C)]
#[derive(Clone, Copy)]
pub struct VkVideoEncodeH264SessionParametersFeedbackInfoKHR {
    pub sType: u32,
    pub pNext: *mut c_void,
    pub hasStdSPSOverrides: u32,
    pub hasStdPPSOverrides: u32,
}
impl Typed for VkVideoEncodeH264SessionParametersFeedbackInfoKHR {
    const TYPE: u32 = 1000038013;
}
pub type StdVideoEncodeH264SliceHeaderFlags = u32;
#[repr(C)]
#[derive(Clone, Copy)]
pub struct StdVideoEncodeH264WeightTableFlags {
    pub luma_weight_l0_flag: u32,
    pub chroma_weight_l0_flag: u32,
    pub luma_weight_l1_flag: u32,
    pub chroma_weight_l1_flag: u32,
}
#[repr(C)]
#[derive(Clone, Copy)]
pub struct StdVideoEncodeH264WeightTable {
    pub flags: StdVideoEncodeH264WeightTableFlags,
    pub luma_log2_weight_denom: u8,
    pub chroma_log2_weight_denom: u8,
    pub luma_weight_l0: [i8; 32],
    pub luma_offset_l0: [i8; 32],
    pub chroma_weight_l0: [[i8; 2]; 32],
    pub chroma_offset_l0: [[i8; 2]; 32],
    pub luma_weight_l1: [i8; 32],
    pub luma_offset_l1: [i8; 32],
    pub chroma_weight_l1: [[i8; 2]; 32],
    pub chroma_offset_l1: [[i8; 2]; 32],
}
#[repr(C)]
#[derive(Clone, Copy)]
pub struct StdVideoEncodeH264SliceHeader {
    pub flags: StdVideoEncodeH264SliceHeaderFlags,
    pub first_mb_in_slice: u32,
    pub slice_type: u32,
    pub slice_alpha_c0_offset_div2: i8,
    pub slice_beta_offset_div2: i8,
    pub slice_qp_delta: i8,
    pub reserved1: u8,
    pub cabac_init_idc: u32,
    pub disable_deblocking_filter_idc: u32,
    pub pWeightTable: *const StdVideoEncodeH264WeightTable,
}
#[repr(C)]
#[derive(Clone, Copy)]
pub struct VkVideoEncodeH264NaluSliceInfoKHR {
    pub sType: u32,
    pub pNext: *const c_void,
    pub antQp: i32,
    pub pStdSliceHeader: *const StdVideoEncodeH264SliceHeader,
}
impl Typed for VkVideoEncodeH264NaluSliceInfoKHR {
    const TYPE: u32 = 1000038005;
}
pub type StdVideoEncodeH264PictureInfoFlags = u32;
pub type StdVideoEncodeH264ReferenceListsInfoFlags = u32;
#[repr(C)]
#[derive(Clone, Copy)]
pub struct StdVideoEncodeH264RefListModEntry {
    pub modification_of_pic_nums_idc: u32,
    pub abs_diff_pic_num_minus1: u16,
    pub long_term_pic_num: u16,
}
#[repr(C)]
#[derive(Clone, Copy)]
pub struct StdVideoEncodeH264RefPicMarkingEntry {
    pub memory_management_control_operation: u32,
    pub difference_of_pic_nums_minus1: u16,
    pub long_term_pic_num: u16,
    pub long_term_frame_idx: u16,
    pub max_long_term_frame_idx_plus1: u16,
}
#[repr(C)]
#[derive(Clone, Copy)]
pub struct StdVideoEncodeH264ReferenceListsInfo {
    pub flags: StdVideoEncodeH264ReferenceListsInfoFlags,
    pub num_ref_idx_l0_active_minus1: u8,
    pub num_ref_idx_l1_active_minus1: u8,
    pub RefPicList0: [u8; 32],
    pub RefPicList1: [u8; 32],
    pub refList0ModOpCount: u8,
    pub refList1ModOpCount: u8,
    pub refPicMarkingOpCount: u8,
    pub reserved1: [u8; 7],
    pub pRefList0ModOperations: *const StdVideoEncodeH264RefListModEntry,
    pub pRefList1ModOperations: *const StdVideoEncodeH264RefListModEntry,
    pub pRefPicMarkingOperations: *const StdVideoEncodeH264RefPicMarkingEntry,
}
#[repr(C)]
#[derive(Clone, Copy)]
pub struct StdVideoEncodeH264PictureInfo {
    pub flags: StdVideoEncodeH264PictureInfoFlags,
    pub seq_parameter_set_id: u8,
    pub pic_parameter_set_id: u8,
    pub idr_pic_id: u16,
    pub primary_pic_type: u32,
    pub frame_num: u32,
    pub PicOrderCnt: i32,
    pub temporal_id: u8,
    pub reserved1: [u8; 3],
    pub pRefLists: *const StdVideoEncodeH264ReferenceListsInfo,
}
#[repr(C)]
#[derive(Clone, Copy)]
pub struct VkVideoEncodeH264PictureInfoKHR {
    pub sType: u32,
    pub pNext: *const c_void,
    pub naluSliceEntryCount: u32,
    pub pNaluSliceEntries: *const VkVideoEncodeH264NaluSliceInfoKHR,
    pub pStdPictureInfo: *const StdVideoEncodeH264PictureInfo,
    pub generatePrefixNalu: u32,
}
impl Typed for VkVideoEncodeH264PictureInfoKHR {
    const TYPE: u32 = 1000038003;
}
pub type StdVideoEncodeH264ReferenceInfoFlags = u32;
#[repr(C)]
#[derive(Clone, Copy)]
pub struct StdVideoEncodeH264ReferenceInfo {
    pub flags: StdVideoEncodeH264ReferenceInfoFlags,
    pub primary_pic_type: u32,
    pub FrameNum: u32,
    pub PicOrderCnt: i32,
    pub long_term_pic_num: u16,
    pub long_term_frame_idx: u16,
    pub temporal_id: u8,
}
#[repr(C)]
#[derive(Clone, Copy)]
pub struct VkVideoEncodeH264DpbSlotInfoKHR {
    pub sType: u32,
    pub pNext: *const c_void,
    pub pStdReferenceInfo: *const StdVideoEncodeH264ReferenceInfo,
}
impl Typed for VkVideoEncodeH264DpbSlotInfoKHR {
    const TYPE: u32 = 1000038004;
}
#[repr(C)]
#[derive(Clone, Copy)]
pub struct VkVideoEncodeH264RateControlInfoKHR {
    pub sType: u32,
    pub pNext: *const c_void,
    pub flags: u32,
    pub gopFrameCount: u32,
    pub idrPeriod: u32,
    pub consecutiveBFrameCount: u32,
    pub temporalLayerCount: u32,
}
impl Typed for VkVideoEncodeH264RateControlInfoKHR {
    const TYPE: u32 = 1000038008;
}
#[repr(C)]
#[derive(Clone, Copy)]
pub struct VkVideoEncodeH264QpKHR {
    pub qpI: i32,
    pub qpP: i32,
    pub qpB: i32,
}
#[repr(C)]
#[derive(Clone, Copy)]
pub struct VkVideoEncodeH264FrameSizeKHR {
    pub frameISize: u32,
    pub framePSize: u32,
    pub frameBSize: u32,
}
#[repr(C)]
#[derive(Clone, Copy)]
pub struct VkVideoEncodeH264RateControlLayerInfoKHR {
    pub sType: u32,
    pub pNext: *const c_void,
    pub useMinQp: u32,
    pub minQp: VkVideoEncodeH264QpKHR,
    pub useMaxQp: u32,
    pub maxQp: VkVideoEncodeH264QpKHR,
    pub useMaxFrameSize: u32,
    pub maxFrameSize: VkVideoEncodeH264FrameSizeKHR,
}
impl Typed for VkVideoEncodeH264RateControlLayerInfoKHR {
    const TYPE: u32 = 1000038009;
}
#[repr(C)]
#[derive(Clone, Copy)]
pub struct VkVideoEncodeH265ProfileInfoKHR {
    pub sType: u32,
    pub pNext: *const c_void,
    pub stdProfileIdc: u32,
}
impl Typed for VkVideoEncodeH265ProfileInfoKHR {
    const TYPE: u32 = 1000039007;
}
#[repr(C)]
#[derive(Clone, Copy)]
pub struct VkVideoEncodeH265CapabilitiesKHR {
    pub sType: u32,
    pub pNext: *mut c_void,
    pub flags: u32,
    pub maxLevelIdc: u32,
    pub maxSliceSegmentCount: u32,
    pub maxTiles: VkExtent2D,
    pub ctbSizes: u32,
    pub transformBlockSizes: u32,
    pub maxPPictureL0ReferenceCount: u32,
    pub maxBPictureL0ReferenceCount: u32,
    pub maxL1ReferenceCount: u32,
    pub maxSubLayerCount: u32,
    pub expectDyadicTemporalSubLayerPattern: u32,
    pub minQp: i32,
    pub maxQp: i32,
    pub prefersGopRemainingFrames: u32,
    pub requiresGopRemainingFrames: u32,
    pub stdSyntaxFlags: u32,
}
impl Typed for VkVideoEncodeH265CapabilitiesKHR {
    const TYPE: u32 = 1000039000;
}
#[repr(C)]
#[derive(Clone, Copy)]
pub struct VkVideoEncodeH265SessionCreateInfoKHR {
    pub sType: u32,
    pub pNext: *const c_void,
    pub useMaxLevelIdc: u32,
    pub maxLevelIdc: u32,
}
impl Typed for VkVideoEncodeH265SessionCreateInfoKHR {
    const TYPE: u32 = 1000039011;
}
#[repr(C)]
#[derive(Clone, Copy)]
pub struct VkVideoEncodeH265SessionParametersAddInfoKHR {
    pub sType: u32,
    pub pNext: *const c_void,
    pub stdVPSCount: u32,
    pub pStdVPSs: *const StdVideoH265VideoParameterSet,
    pub stdSPSCount: u32,
    pub pStdSPSs: *const StdVideoH265SequenceParameterSet,
    pub stdPPSCount: u32,
    pub pStdPPSs: *const StdVideoH265PictureParameterSet,
}
impl Typed for VkVideoEncodeH265SessionParametersAddInfoKHR {
    const TYPE: u32 = 1000039002;
}
#[repr(C)]
#[derive(Clone, Copy)]
pub struct VkVideoEncodeH265SessionParametersCreateInfoKHR {
    pub sType: u32,
    pub pNext: *const c_void,
    pub maxStdVPSCount: u32,
    pub maxStdSPSCount: u32,
    pub maxStdPPSCount: u32,
    pub pParametersAddInfo: *const VkVideoEncodeH265SessionParametersAddInfoKHR,
}
impl Typed for VkVideoEncodeH265SessionParametersCreateInfoKHR {
    const TYPE: u32 = 1000039001;
}
#[repr(C)]
#[derive(Clone, Copy)]
pub struct VkVideoEncodeH265SessionParametersGetInfoKHR {
    pub sType: u32,
    pub pNext: *const c_void,
    pub writeStdVPS: u32,
    pub writeStdSPS: u32,
    pub writeStdPPS: u32,
    pub stdVPSId: u32,
    pub stdSPSId: u32,
    pub stdPPSId: u32,
}
impl Typed for VkVideoEncodeH265SessionParametersGetInfoKHR {
    const TYPE: u32 = 1000039013;
}
#[repr(C)]
#[derive(Clone, Copy)]
pub struct VkVideoEncodeH265SessionParametersFeedbackInfoKHR {
    pub sType: u32,
    pub pNext: *mut c_void,
    pub hasStdVPSOverrides: u32,
    pub hasStdSPSOverrides: u32,
    pub hasStdPPSOverrides: u32,
}
impl Typed for VkVideoEncodeH265SessionParametersFeedbackInfoKHR {
    const TYPE: u32 = 1000039014;
}
pub type StdVideoEncodeH265SliceSegmentHeaderFlags = u32;
#[repr(C)]
#[derive(Clone, Copy)]
pub struct StdVideoEncodeH265WeightTableFlags {
    pub luma_weight_l0_flag: u16,
    pub chroma_weight_l0_flag: u16,
    pub luma_weight_l1_flag: u16,
    pub chroma_weight_l1_flag: u16,
}
#[repr(C)]
#[derive(Clone, Copy)]
pub struct StdVideoEncodeH265WeightTable {
    pub flags: StdVideoEncodeH265WeightTableFlags,
    pub luma_log2_weight_denom: u8,
    pub delta_chroma_log2_weight_denom: i8,
    pub delta_luma_weight_l0: [i8; 15],
    pub luma_offset_l0: [i8; 15],
    pub delta_chroma_weight_l0: [[i8; 2]; 15],
    pub delta_chroma_offset_l0: [[i8; 2]; 15],
    pub delta_luma_weight_l1: [i8; 15],
    pub luma_offset_l1: [i8; 15],
    pub delta_chroma_weight_l1: [[i8; 2]; 15],
    pub delta_chroma_offset_l1: [[i8; 2]; 15],
}
#[repr(C)]
#[derive(Clone, Copy)]
pub struct StdVideoEncodeH265SliceSegmentHeader {
    pub flags: StdVideoEncodeH265SliceSegmentHeaderFlags,
    pub slice_type: u32,
    pub slice_segment_address: u32,
    pub collocated_ref_idx: u8,
    pub MaxNumMergeCand: u8,
    pub slice_cb_qp_offset: i8,
    pub slice_cr_qp_offset: i8,
    pub slice_beta_offset_div2: i8,
    pub slice_tc_offset_div2: i8,
    pub slice_act_y_qp_offset: i8,
    pub slice_act_cb_qp_offset: i8,
    pub slice_act_cr_qp_offset: i8,
    pub slice_qp_delta: i8,
    pub reserved1: u16,
    pub pWeightTable: *const StdVideoEncodeH265WeightTable,
}
#[repr(C)]
#[derive(Clone, Copy)]
pub struct VkVideoEncodeH265NaluSliceSegmentInfoKHR {
    pub sType: u32,
    pub pNext: *const c_void,
    pub antQp: i32,
    pub pStdSliceSegmentHeader: *const StdVideoEncodeH265SliceSegmentHeader,
}
impl Typed for VkVideoEncodeH265NaluSliceSegmentInfoKHR {
    const TYPE: u32 = 1000039005;
}
pub type StdVideoEncodeH265PictureInfoFlags = u32;
pub type StdVideoEncodeH265ReferenceListsInfoFlags = u32;
#[repr(C)]
#[derive(Clone, Copy)]
pub struct StdVideoEncodeH265ReferenceListsInfo {
    pub flags: StdVideoEncodeH265ReferenceListsInfoFlags,
    pub num_ref_idx_l0_active_minus1: u8,
    pub num_ref_idx_l1_active_minus1: u8,
    pub RefPicList0: [u8; 15],
    pub RefPicList1: [u8; 15],
    pub list_entry_l0: [u8; 15],
    pub list_entry_l1: [u8; 15],
}
#[repr(C)]
#[derive(Clone, Copy)]
pub struct StdVideoEncodeH265LongTermRefPics {
    pub num_long_term_sps: u8,
    pub num_long_term_pics: u8,
    pub lt_idx_sps: [u8; 32],
    pub poc_lsb_lt: [u8; 16],
    pub used_by_curr_pic_lt_flag: u16,
    pub delta_poc_msb_present_flag: [u8; 48],
    pub delta_poc_msb_cycle_lt: [u8; 48],
}
#[repr(C)]
#[derive(Clone, Copy)]
pub struct StdVideoEncodeH265PictureInfo {
    pub flags: StdVideoEncodeH265PictureInfoFlags,
    pub pic_type: u32,
    pub sps_video_parameter_set_id: u8,
    pub pps_seq_parameter_set_id: u8,
    pub pps_pic_parameter_set_id: u8,
    pub short_term_ref_pic_set_idx: u8,
    pub PicOrderCntVal: i32,
    pub TemporalId: u8,
    pub reserved1: [u8; 7],
    pub pRefLists: *const StdVideoEncodeH265ReferenceListsInfo,
    pub pShortTermRefPicSet: *const StdVideoH265ShortTermRefPicSet,
    pub pLongTermRefPics: *const StdVideoEncodeH265LongTermRefPics,
}
#[repr(C)]
#[derive(Clone, Copy)]
pub struct VkVideoEncodeH265PictureInfoKHR {
    pub sType: u32,
    pub pNext: *const c_void,
    pub naluSliceSegmentEntryCount: u32,
    pub pNaluSliceSegmentEntries: *const VkVideoEncodeH265NaluSliceSegmentInfoKHR,
    pub pStdPictureInfo: *const StdVideoEncodeH265PictureInfo,
}
impl Typed for VkVideoEncodeH265PictureInfoKHR {
    const TYPE: u32 = 1000039003;
}
pub type StdVideoEncodeH265ReferenceInfoFlags = u32;
#[repr(C)]
#[derive(Clone, Copy)]
pub struct StdVideoEncodeH265ReferenceInfo {
    pub flags: StdVideoEncodeH265ReferenceInfoFlags,
    pub pic_type: u32,
    pub PicOrderCntVal: i32,
    pub TemporalId: u8,
}
#[repr(C)]
#[derive(Clone, Copy)]
pub struct VkVideoEncodeH265DpbSlotInfoKHR {
    pub sType: u32,
    pub pNext: *const c_void,
    pub pStdReferenceInfo: *const StdVideoEncodeH265ReferenceInfo,
}
impl Typed for VkVideoEncodeH265DpbSlotInfoKHR {
    const TYPE: u32 = 1000039004;
}
#[repr(C)]
#[derive(Clone, Copy)]
pub struct VkVideoEncodeH265RateControlInfoKHR {
    pub sType: u32,
    pub pNext: *const c_void,
    pub flags: u32,
    pub gopFrameCount: u32,
    pub idrPeriod: u32,
    pub consecutiveBFrameCount: u32,
    pub subLayerCount: u32,
}
impl Typed for VkVideoEncodeH265RateControlInfoKHR {
    const TYPE: u32 = 1000039009;
}
#[repr(C)]
#[derive(Clone, Copy)]
pub struct VkVideoEncodeH265QpKHR {
    pub qpI: i32,
    pub qpP: i32,
    pub qpB: i32,
}
#[repr(C)]
#[derive(Clone, Copy)]
pub struct VkVideoEncodeH265FrameSizeKHR {
    pub frameISize: u32,
    pub framePSize: u32,
    pub frameBSize: u32,
}
#[repr(C)]
#[derive(Clone, Copy)]
pub struct VkVideoEncodeH265RateControlLayerInfoKHR {
    pub sType: u32,
    pub pNext: *const c_void,
    pub useMinQp: u32,
    pub minQp: VkVideoEncodeH265QpKHR,
    pub useMaxQp: u32,
    pub maxQp: VkVideoEncodeH265QpKHR,
    pub useMaxFrameSize: u32,
    pub maxFrameSize: VkVideoEncodeH265FrameSizeKHR,
}
impl Typed for VkVideoEncodeH265RateControlLayerInfoKHR {
    const TYPE: u32 = 1000039010;
}
#[repr(C)]
#[derive(Clone, Copy)]
pub struct VkVideoEncodeAV1ProfileInfoKHR {
    pub sType: u32,
    pub pNext: *const c_void,
    pub stdProfile: u32,
}
impl Typed for VkVideoEncodeAV1ProfileInfoKHR {
    const TYPE: u32 = 1000513005;
}
#[repr(C)]
#[derive(Clone, Copy)]
pub struct VkVideoEncodeAV1CapabilitiesKHR {
    pub sType: u32,
    pub pNext: *mut c_void,
    pub flags: u32,
    pub maxLevel: u32,
    pub codedPictureAlignment: VkExtent2D,
    pub maxTiles: VkExtent2D,
    pub minTileSize: VkExtent2D,
    pub maxTileSize: VkExtent2D,
    pub superblockSizes: u32,
    pub maxSingleReferenceCount: u32,
    pub singleReferenceNameMask: u32,
    pub maxUnidirectionalCompoundReferenceCount: u32,
    pub maxUnidirectionalCompoundGroup1ReferenceCount: u32,
    pub unidirectionalCompoundReferenceNameMask: u32,
    pub maxBidirectionalCompoundReferenceCount: u32,
    pub maxBidirectionalCompoundGroup1ReferenceCount: u32,
    pub maxBidirectionalCompoundGroup2ReferenceCount: u32,
    pub bidirectionalCompoundReferenceNameMask: u32,
    pub maxTemporalLayerCount: u32,
    pub maxSpatialLayerCount: u32,
    pub maxOperatingPoints: u32,
    pub minQIndex: u32,
    pub maxQIndex: u32,
    pub prefersGopRemainingFrames: u32,
    pub requiresGopRemainingFrames: u32,
    pub stdSyntaxFlags: u32,
}
impl Typed for VkVideoEncodeAV1CapabilitiesKHR {
    const TYPE: u32 = 1000513000;
}
#[repr(C)]
#[derive(Clone, Copy)]
pub struct VkVideoEncodeAV1SessionCreateInfoKHR {
    pub sType: u32,
    pub pNext: *const c_void,
    pub useMaxLevel: u32,
    pub maxLevel: u32,
}
impl Typed for VkVideoEncodeAV1SessionCreateInfoKHR {
    const TYPE: u32 = 1000513009;
}
#[repr(C)]
#[derive(Clone, Copy)]
pub struct StdVideoEncodeAV1DecoderModelInfo {
    pub buffer_delay_length_minus_1: u8,
    pub buffer_removal_time_length_minus_1: u8,
    pub frame_presentation_time_length_minus_1: u8,
    pub reserved1: u8,
    pub num_units_in_decoding_tick: u32,
}
pub type StdVideoEncodeAV1OperatingPointInfoFlags = u32;
#[repr(C)]
#[derive(Clone, Copy)]
pub struct StdVideoEncodeAV1OperatingPointInfo {
    pub flags: StdVideoEncodeAV1OperatingPointInfoFlags,
    pub operating_point_idc: u16,
    pub seq_level_idx: u8,
    pub seq_tier: u8,
    pub decoder_buffer_delay: u32,
    pub encoder_buffer_delay: u32,
    pub initial_display_delay_minus_1: u8,
}
#[repr(C)]
#[derive(Clone, Copy)]
pub struct VkVideoEncodeAV1SessionParametersCreateInfoKHR {
    pub sType: u32,
    pub pNext: *const c_void,
    pub pStdSequenceHeader: *const StdVideoAV1SequenceHeader,
    pub pStdDecoderModelInfo: *const StdVideoEncodeAV1DecoderModelInfo,
    pub stdOperatingPointCount: u32,
    pub pStdOperatingPoints: *const StdVideoEncodeAV1OperatingPointInfo,
}
impl Typed for VkVideoEncodeAV1SessionParametersCreateInfoKHR {
    const TYPE: u32 = 1000513001;
}
pub type StdVideoEncodeAV1PictureInfoFlags = u32;
#[repr(C)]
#[derive(Clone, Copy)]
pub struct StdVideoEncodeAV1ExtensionHeader {
    pub temporal_id: u8,
    pub spatial_id: u8,
}
#[repr(C)]
#[derive(Clone, Copy)]
pub struct StdVideoEncodeAV1PictureInfo {
    pub flags: StdVideoEncodeAV1PictureInfoFlags,
    pub frame_type: u32,
    pub frame_presentation_time: u32,
    pub current_frame_id: u32,
    pub order_hint: u8,
    pub primary_ref_frame: u8,
    pub refresh_frame_flags: u8,
    pub coded_denom: u8,
    pub render_width_minus_1: u16,
    pub render_height_minus_1: u16,
    pub interpolation_filter: u32,
    pub TxMode: u32,
    pub delta_q_res: u8,
    pub delta_lf_res: u8,
    pub ref_order_hint: [u8; 8],
    pub ref_frame_idx: [i8; 7],
    pub reserved1: [u8; 3],
    pub delta_frame_id_minus_1: [u32; 7],
    pub pTileInfo: *const StdVideoAV1TileInfo,
    pub pQuantization: *const StdVideoAV1Quantization,
    pub pSegmentation: *const StdVideoAV1Segmentation,
    pub pLoopFilter: *const StdVideoAV1LoopFilter,
    pub pCDEF: *const StdVideoAV1CDEF,
    pub pLoopRestoration: *const StdVideoAV1LoopRestoration,
    pub pGlobalMotion: *const StdVideoAV1GlobalMotion,
    pub pExtensionHeader: *const StdVideoEncodeAV1ExtensionHeader,
    pub pBufferRemovalTimes: *const u32,
}
#[repr(C)]
#[derive(Clone, Copy)]
pub struct VkVideoEncodeAV1PictureInfoKHR {
    pub sType: u32,
    pub pNext: *const c_void,
    pub predictionMode: u32,
    pub rateControlGroup: u32,
    pub antQIndex: u32,
    pub pStdPictureInfo: *const StdVideoEncodeAV1PictureInfo,
    pub referenceNameSlotIndices: [i32; 7],
    pub primaryReferenceCdfOnly: u32,
    pub generateObuExtensionHeader: u32,
}
impl Typed for VkVideoEncodeAV1PictureInfoKHR {
    const TYPE: u32 = 1000513002;
}
pub type StdVideoEncodeAV1ReferenceInfoFlags = u32;
#[repr(C)]
#[derive(Clone, Copy)]
pub struct StdVideoEncodeAV1ReferenceInfo {
    pub flags: StdVideoEncodeAV1ReferenceInfoFlags,
    pub RefFrameId: u32,
    pub frame_type: u32,
    pub OrderHint: u8,
    pub reserved1: [u8; 3],
    pub pExtensionHeader: *const StdVideoEncodeAV1ExtensionHeader,
}
#[repr(C)]
#[derive(Clone, Copy)]
pub struct VkVideoEncodeAV1DpbSlotInfoKHR {
    pub sType: u32,
    pub pNext: *const c_void,
    pub pStdReferenceInfo: *const StdVideoEncodeAV1ReferenceInfo,
}
impl Typed for VkVideoEncodeAV1DpbSlotInfoKHR {
    const TYPE: u32 = 1000513003;
}
#[repr(C)]
#[derive(Clone, Copy)]
pub struct VkVideoEncodeAV1RateControlInfoKHR {
    pub sType: u32,
    pub pNext: *const c_void,
    pub flags: u32,
    pub gopFrameCount: u32,
    pub keyFramePeriod: u32,
    pub consecutiveBipredictiveFrameCount: u32,
    pub temporalLayerCount: u32,
}
impl Typed for VkVideoEncodeAV1RateControlInfoKHR {
    const TYPE: u32 = 1000513006;
}
#[repr(C)]
#[derive(Clone, Copy)]
pub struct VkVideoEncodeAV1QIndexKHR {
    pub intraQIndex: u32,
    pub predictiveQIndex: u32,
    pub bipredictiveQIndex: u32,
}
#[repr(C)]
#[derive(Clone, Copy)]
pub struct VkVideoEncodeAV1FrameSizeKHR {
    pub intraFrameSize: u32,
    pub predictiveFrameSize: u32,
    pub bipredictiveFrameSize: u32,
}
#[repr(C)]
#[derive(Clone, Copy)]
pub struct VkVideoEncodeAV1RateControlLayerInfoKHR {
    pub sType: u32,
    pub pNext: *const c_void,
    pub useMinQIndex: u32,
    pub minQIndex: VkVideoEncodeAV1QIndexKHR,
    pub useMaxQIndex: u32,
    pub maxQIndex: VkVideoEncodeAV1QIndexKHR,
    pub useMaxFrameSize: u32,
    pub maxFrameSize: VkVideoEncodeAV1FrameSizeKHR,
}
impl Typed for VkVideoEncodeAV1RateControlLayerInfoKHR {
    const TYPE: u32 = 1000513007;
}
pub const StdVideoH265VpsFlags__vps_temporal_id_nesting_flag: u32 = 0;
pub const StdVideoH265VpsFlags__vps_sub_layer_ordering_info_present_flag: u32 = 1;
pub const StdVideoH265VpsFlags__vps_timing_info_present_flag: u32 = 2;
pub const StdVideoH265VpsFlags__vps_poc_proportional_to_timing_flag: u32 = 3;
pub const StdVideoH265HrdFlags__nal_hrd_parameters_present_flag: u32 = 0;
pub const StdVideoH265HrdFlags__vcl_hrd_parameters_present_flag: u32 = 1;
pub const StdVideoH265HrdFlags__sub_pic_hrd_params_present_flag: u32 = 2;
pub const StdVideoH265HrdFlags__sub_pic_cpb_params_in_pic_timing_sei_flag: u32 = 3;
pub const StdVideoH265HrdFlags__fixed_pic_rate_general_flag: u32 = 4;
pub const StdVideoH265HrdFlags__fixed_pic_rate_within_cvs_flag: u32 = 12;
pub const StdVideoH265HrdFlags__low_delay_hrd_flag: u32 = 20;
pub const StdVideoH265ProfileTierLevelFlags__general_tier_flag: u32 = 0;
pub const StdVideoH265ProfileTierLevelFlags__general_progressive_source_flag: u32 = 1;
pub const StdVideoH265ProfileTierLevelFlags__general_interlaced_source_flag: u32 = 2;
pub const StdVideoH265ProfileTierLevelFlags__general_non_packed_constraint_flag: u32 = 3;
pub const StdVideoH265ProfileTierLevelFlags__general_frame_only_constraint_flag: u32 = 4;
pub const StdVideoH265SpsFlags__sps_temporal_id_nesting_flag: u32 = 0;
pub const StdVideoH265SpsFlags__separate_colour_plane_flag: u32 = 1;
pub const StdVideoH265SpsFlags__conformance_window_flag: u32 = 2;
pub const StdVideoH265SpsFlags__sps_sub_layer_ordering_info_present_flag: u32 = 3;
pub const StdVideoH265SpsFlags__scaling_list_enabled_flag: u32 = 4;
pub const StdVideoH265SpsFlags__sps_scaling_list_data_present_flag: u32 = 5;
pub const StdVideoH265SpsFlags__amp_enabled_flag: u32 = 6;
pub const StdVideoH265SpsFlags__sample_adaptive_offset_enabled_flag: u32 = 7;
pub const StdVideoH265SpsFlags__pcm_enabled_flag: u32 = 8;
pub const StdVideoH265SpsFlags__pcm_loop_filter_disabled_flag: u32 = 9;
pub const StdVideoH265SpsFlags__long_term_ref_pics_present_flag: u32 = 10;
pub const StdVideoH265SpsFlags__sps_temporal_mvp_enabled_flag: u32 = 11;
pub const StdVideoH265SpsFlags__strong_intra_smoothing_enabled_flag: u32 = 12;
pub const StdVideoH265SpsFlags__vui_parameters_present_flag: u32 = 13;
pub const StdVideoH265SpsFlags__sps_extension_present_flag: u32 = 14;
pub const StdVideoH265SpsFlags__sps_range_extension_flag: u32 = 15;
pub const StdVideoH265SpsFlags__transform_skip_rotation_enabled_flag: u32 = 16;
pub const StdVideoH265SpsFlags__transform_skip_context_enabled_flag: u32 = 17;
pub const StdVideoH265SpsFlags__implicit_rdpcm_enabled_flag: u32 = 18;
pub const StdVideoH265SpsFlags__explicit_rdpcm_enabled_flag: u32 = 19;
pub const StdVideoH265SpsFlags__extended_precision_processing_flag: u32 = 20;
pub const StdVideoH265SpsFlags__intra_smoothing_disabled_flag: u32 = 21;
pub const StdVideoH265SpsFlags__high_precision_offsets_enabled_flag: u32 = 22;
pub const StdVideoH265SpsFlags__persistent_rice_adaptation_enabled_flag: u32 = 23;
pub const StdVideoH265SpsFlags__cabac_bypass_alignment_enabled_flag: u32 = 24;
pub const StdVideoH265SpsFlags__sps_scc_extension_flag: u32 = 25;
pub const StdVideoH265SpsFlags__sps_curr_pic_ref_enabled_flag: u32 = 26;
pub const StdVideoH265SpsFlags__palette_mode_enabled_flag: u32 = 27;
pub const StdVideoH265SpsFlags__sps_palette_predictor_initializers_present_flag: u32 = 28;
pub const StdVideoH265SpsFlags__intra_boundary_filtering_disabled_flag: u32 = 29;
pub const StdVideoH265ShortTermRefPicSetFlags__inter_ref_pic_set_prediction_flag: u32 = 0;
pub const StdVideoH265ShortTermRefPicSetFlags__delta_rps_sign: u32 = 1;
pub const StdVideoH265SpsVuiFlags__aspect_ratio_info_present_flag: u32 = 0;
pub const StdVideoH265SpsVuiFlags__overscan_info_present_flag: u32 = 1;
pub const StdVideoH265SpsVuiFlags__overscan_appropriate_flag: u32 = 2;
pub const StdVideoH265SpsVuiFlags__video_signal_type_present_flag: u32 = 3;
pub const StdVideoH265SpsVuiFlags__video_full_range_flag: u32 = 4;
pub const StdVideoH265SpsVuiFlags__colour_description_present_flag: u32 = 5;
pub const StdVideoH265SpsVuiFlags__chroma_loc_info_present_flag: u32 = 6;
pub const StdVideoH265SpsVuiFlags__neutral_chroma_indication_flag: u32 = 7;
pub const StdVideoH265SpsVuiFlags__field_seq_flag: u32 = 8;
pub const StdVideoH265SpsVuiFlags__frame_field_info_present_flag: u32 = 9;
pub const StdVideoH265SpsVuiFlags__default_display_window_flag: u32 = 10;
pub const StdVideoH265SpsVuiFlags__vui_timing_info_present_flag: u32 = 11;
pub const StdVideoH265SpsVuiFlags__vui_poc_proportional_to_timing_flag: u32 = 12;
pub const StdVideoH265SpsVuiFlags__vui_hrd_parameters_present_flag: u32 = 13;
pub const StdVideoH265SpsVuiFlags__bitstream_restriction_flag: u32 = 14;
pub const StdVideoH265SpsVuiFlags__tiles_fixed_structure_flag: u32 = 15;
pub const StdVideoH265SpsVuiFlags__motion_vectors_over_pic_boundaries_flag: u32 = 16;
pub const StdVideoH265SpsVuiFlags__restricted_ref_pic_lists_flag: u32 = 17;
pub const StdVideoH265PpsFlags__dependent_slice_segments_enabled_flag: u32 = 0;
pub const StdVideoH265PpsFlags__output_flag_present_flag: u32 = 1;
pub const StdVideoH265PpsFlags__sign_data_hiding_enabled_flag: u32 = 2;
pub const StdVideoH265PpsFlags__cabac_init_present_flag: u32 = 3;
pub const StdVideoH265PpsFlags__constrained_intra_pred_flag: u32 = 4;
pub const StdVideoH265PpsFlags__transform_skip_enabled_flag: u32 = 5;
pub const StdVideoH265PpsFlags__cu_qp_delta_enabled_flag: u32 = 6;
pub const StdVideoH265PpsFlags__pps_slice_chroma_qp_offsets_present_flag: u32 = 7;
pub const StdVideoH265PpsFlags__weighted_pred_flag: u32 = 8;
pub const StdVideoH265PpsFlags__weighted_bipred_flag: u32 = 9;
pub const StdVideoH265PpsFlags__transquant_bypass_enabled_flag: u32 = 10;
pub const StdVideoH265PpsFlags__tiles_enabled_flag: u32 = 11;
pub const StdVideoH265PpsFlags__entropy_coding_sync_enabled_flag: u32 = 12;
pub const StdVideoH265PpsFlags__uniform_spacing_flag: u32 = 13;
pub const StdVideoH265PpsFlags__loop_filter_across_tiles_enabled_flag: u32 = 14;
pub const StdVideoH265PpsFlags__pps_loop_filter_across_slices_enabled_flag: u32 = 15;
pub const StdVideoH265PpsFlags__deblocking_filter_control_present_flag: u32 = 16;
pub const StdVideoH265PpsFlags__deblocking_filter_override_enabled_flag: u32 = 17;
pub const StdVideoH265PpsFlags__pps_deblocking_filter_disabled_flag: u32 = 18;
pub const StdVideoH265PpsFlags__pps_scaling_list_data_present_flag: u32 = 19;
pub const StdVideoH265PpsFlags__lists_modification_present_flag: u32 = 20;
pub const StdVideoH265PpsFlags__slice_segment_header_extension_present_flag: u32 = 21;
pub const StdVideoH265PpsFlags__pps_extension_present_flag: u32 = 22;
pub const StdVideoH265PpsFlags__cross_component_prediction_enabled_flag: u32 = 23;
pub const StdVideoH265PpsFlags__chroma_qp_offset_list_enabled_flag: u32 = 24;
pub const StdVideoH265PpsFlags__pps_curr_pic_ref_enabled_flag: u32 = 25;
pub const StdVideoH265PpsFlags__residual_adaptive_colour_transform_enabled_flag: u32 = 26;
pub const StdVideoH265PpsFlags__pps_slice_act_qp_offsets_present_flag: u32 = 27;
pub const StdVideoH265PpsFlags__pps_palette_predictor_initializers_present_flag: u32 = 28;
pub const StdVideoH265PpsFlags__monochrome_palette_flag: u32 = 29;
pub const StdVideoH265PpsFlags__pps_range_extension_flag: u32 = 30;
pub const StdVideoDecodeH265PictureInfoFlags__IrapPicFlag: u32 = 0;
pub const StdVideoDecodeH265PictureInfoFlags__IdrPicFlag: u32 = 1;
pub const StdVideoDecodeH265PictureInfoFlags__IsReference: u32 = 2;
pub const StdVideoDecodeH265PictureInfoFlags__short_term_ref_pic_set_sps_flag: u32 = 3;
pub const StdVideoDecodeH265ReferenceInfoFlags__used_for_long_term_reference: u32 = 0;
pub const StdVideoDecodeH265ReferenceInfoFlags__unused_for_reference: u32 = 1;
pub const StdVideoAV1SequenceHeaderFlags__still_picture: u32 = 0;
pub const StdVideoAV1SequenceHeaderFlags__reduced_still_picture_header: u32 = 1;
pub const StdVideoAV1SequenceHeaderFlags__use_128x128_superblock: u32 = 2;
pub const StdVideoAV1SequenceHeaderFlags__enable_filter_intra: u32 = 3;
pub const StdVideoAV1SequenceHeaderFlags__enable_intra_edge_filter: u32 = 4;
pub const StdVideoAV1SequenceHeaderFlags__enable_interintra_compound: u32 = 5;
pub const StdVideoAV1SequenceHeaderFlags__enable_masked_compound: u32 = 6;
pub const StdVideoAV1SequenceHeaderFlags__enable_warped_motion: u32 = 7;
pub const StdVideoAV1SequenceHeaderFlags__enable_dual_filter: u32 = 8;
pub const StdVideoAV1SequenceHeaderFlags__enable_order_hint: u32 = 9;
pub const StdVideoAV1SequenceHeaderFlags__enable_jnt_comp: u32 = 10;
pub const StdVideoAV1SequenceHeaderFlags__enable_ref_frame_mvs: u32 = 11;
pub const StdVideoAV1SequenceHeaderFlags__frame_id_numbers_present_flag: u32 = 12;
pub const StdVideoAV1SequenceHeaderFlags__enable_superres: u32 = 13;
pub const StdVideoAV1SequenceHeaderFlags__enable_cdef: u32 = 14;
pub const StdVideoAV1SequenceHeaderFlags__enable_restoration: u32 = 15;
pub const StdVideoAV1SequenceHeaderFlags__film_grain_params_present: u32 = 16;
pub const StdVideoAV1SequenceHeaderFlags__timing_info_present_flag: u32 = 17;
pub const StdVideoAV1SequenceHeaderFlags__initial_display_delay_present_flag: u32 = 18;
pub const StdVideoAV1SequenceHeaderFlags__reserved: u32 = 19;
pub const StdVideoAV1ColorConfigFlags__mono_chrome: u32 = 0;
pub const StdVideoAV1ColorConfigFlags__color_range: u32 = 1;
pub const StdVideoAV1ColorConfigFlags__separate_uv_delta_q: u32 = 2;
pub const StdVideoAV1ColorConfigFlags__color_description_present_flag: u32 = 3;
pub const StdVideoAV1ColorConfigFlags__reserved: u32 = 4;
pub const StdVideoAV1TimingInfoFlags__equal_picture_interval: u32 = 0;
pub const StdVideoAV1TimingInfoFlags__reserved: u32 = 1;
pub const StdVideoDecodeAV1PictureInfoFlags__error_resilient_mode: u32 = 0;
pub const StdVideoDecodeAV1PictureInfoFlags__disable_cdf_update: u32 = 1;
pub const StdVideoDecodeAV1PictureInfoFlags__use_superres: u32 = 2;
pub const StdVideoDecodeAV1PictureInfoFlags__render_and_frame_size_different: u32 = 3;
pub const StdVideoDecodeAV1PictureInfoFlags__allow_screen_content_tools: u32 = 4;
pub const StdVideoDecodeAV1PictureInfoFlags__is_filter_switchable: u32 = 5;
pub const StdVideoDecodeAV1PictureInfoFlags__force_integer_mv: u32 = 6;
pub const StdVideoDecodeAV1PictureInfoFlags__frame_size_override_flag: u32 = 7;
pub const StdVideoDecodeAV1PictureInfoFlags__buffer_removal_time_present_flag: u32 = 8;
pub const StdVideoDecodeAV1PictureInfoFlags__allow_intrabc: u32 = 9;
pub const StdVideoDecodeAV1PictureInfoFlags__frame_refs_short_signaling: u32 = 10;
pub const StdVideoDecodeAV1PictureInfoFlags__allow_high_precision_mv: u32 = 11;
pub const StdVideoDecodeAV1PictureInfoFlags__is_motion_mode_switchable: u32 = 12;
pub const StdVideoDecodeAV1PictureInfoFlags__use_ref_frame_mvs: u32 = 13;
pub const StdVideoDecodeAV1PictureInfoFlags__disable_frame_end_update_cdf: u32 = 14;
pub const StdVideoDecodeAV1PictureInfoFlags__allow_warped_motion: u32 = 15;
pub const StdVideoDecodeAV1PictureInfoFlags__reduced_tx_set: u32 = 16;
pub const StdVideoDecodeAV1PictureInfoFlags__reference_select: u32 = 17;
pub const StdVideoDecodeAV1PictureInfoFlags__skip_mode_present: u32 = 18;
pub const StdVideoDecodeAV1PictureInfoFlags__delta_q_present: u32 = 19;
pub const StdVideoDecodeAV1PictureInfoFlags__delta_lf_present: u32 = 20;
pub const StdVideoDecodeAV1PictureInfoFlags__delta_lf_multi: u32 = 21;
pub const StdVideoDecodeAV1PictureInfoFlags__segmentation_enabled: u32 = 22;
pub const StdVideoDecodeAV1PictureInfoFlags__segmentation_update_map: u32 = 23;
pub const StdVideoDecodeAV1PictureInfoFlags__segmentation_temporal_update: u32 = 24;
pub const StdVideoDecodeAV1PictureInfoFlags__segmentation_update_data: u32 = 25;
pub const StdVideoDecodeAV1PictureInfoFlags__UsesLr: u32 = 26;
pub const StdVideoDecodeAV1PictureInfoFlags__usesChromaLr: u32 = 27;
pub const StdVideoDecodeAV1PictureInfoFlags__apply_grain: u32 = 28;
pub const StdVideoDecodeAV1PictureInfoFlags__reserved: u32 = 29;
pub const StdVideoAV1TileInfoFlags__uniform_tile_spacing_flag: u32 = 0;
pub const StdVideoAV1TileInfoFlags__reserved: u32 = 1;
pub const StdVideoAV1QuantizationFlags__using_qmatrix: u32 = 0;
pub const StdVideoAV1QuantizationFlags__diff_uv_delta: u32 = 1;
pub const StdVideoAV1QuantizationFlags__reserved: u32 = 2;
pub const StdVideoAV1LoopFilterFlags__loop_filter_delta_enabled: u32 = 0;
pub const StdVideoAV1LoopFilterFlags__loop_filter_delta_update: u32 = 1;
pub const StdVideoAV1LoopFilterFlags__reserved: u32 = 2;
pub const StdVideoAV1FilmGrainFlags__chroma_scaling_from_luma: u32 = 0;
pub const StdVideoAV1FilmGrainFlags__overlap_flag: u32 = 1;
pub const StdVideoAV1FilmGrainFlags__clip_to_restricted_range: u32 = 2;
pub const StdVideoAV1FilmGrainFlags__update_grain: u32 = 3;
pub const StdVideoAV1FilmGrainFlags__reserved: u32 = 4;
pub const StdVideoDecodeAV1ReferenceInfoFlags__disable_frame_end_update_cdf: u32 = 0;
pub const StdVideoDecodeAV1ReferenceInfoFlags__segmentation_enabled: u32 = 1;
pub const StdVideoDecodeAV1ReferenceInfoFlags__reserved: u32 = 2;
pub const StdVideoDecodeVP9PictureInfoFlags__error_resilient_mode: u32 = 0;
pub const StdVideoDecodeVP9PictureInfoFlags__intra_only: u32 = 1;
pub const StdVideoDecodeVP9PictureInfoFlags__allow_high_precision_mv: u32 = 2;
pub const StdVideoDecodeVP9PictureInfoFlags__refresh_frame_context: u32 = 3;
pub const StdVideoDecodeVP9PictureInfoFlags__frame_parallel_decoding_mode: u32 = 4;
pub const StdVideoDecodeVP9PictureInfoFlags__segmentation_enabled: u32 = 5;
pub const StdVideoDecodeVP9PictureInfoFlags__show_frame: u32 = 6;
pub const StdVideoDecodeVP9PictureInfoFlags__UsePrevFrameMvs: u32 = 7;
pub const StdVideoDecodeVP9PictureInfoFlags__reserved: u32 = 8;
pub const StdVideoVP9ColorConfigFlags__color_range: u32 = 0;
pub const StdVideoVP9ColorConfigFlags__reserved: u32 = 1;
pub const StdVideoVP9LoopFilterFlags__loop_filter_delta_enabled: u32 = 0;
pub const StdVideoVP9LoopFilterFlags__loop_filter_delta_update: u32 = 1;
pub const StdVideoVP9LoopFilterFlags__reserved: u32 = 2;
pub const StdVideoVP9SegmentationFlags__segmentation_update_map: u32 = 0;
pub const StdVideoVP9SegmentationFlags__segmentation_temporal_update: u32 = 1;
pub const StdVideoVP9SegmentationFlags__segmentation_update_data: u32 = 2;
pub const StdVideoVP9SegmentationFlags__segmentation_abs_or_delta_update: u32 = 3;
pub const StdVideoVP9SegmentationFlags__reserved: u32 = 4;
pub const StdVideoEncodeH264SliceHeaderFlags__direct_spatial_mv_pred_flag: u32 = 0;
pub const StdVideoEncodeH264SliceHeaderFlags__num_ref_idx_active_override_flag: u32 = 1;
pub const StdVideoEncodeH264SliceHeaderFlags__reserved: u32 = 2;
pub const StdVideoEncodeH264PictureInfoFlags__IdrPicFlag: u32 = 0;
pub const StdVideoEncodeH264PictureInfoFlags__is_reference: u32 = 1;
pub const StdVideoEncodeH264PictureInfoFlags__no_output_of_prior_pics_flag: u32 = 2;
pub const StdVideoEncodeH264PictureInfoFlags__long_term_reference_flag: u32 = 3;
pub const StdVideoEncodeH264PictureInfoFlags__adaptive_ref_pic_marking_mode_flag: u32 = 4;
pub const StdVideoEncodeH264PictureInfoFlags__reserved: u32 = 5;
pub const StdVideoEncodeH264ReferenceListsInfoFlags__ref_pic_list_modification_flag_l0: u32 = 0;
pub const StdVideoEncodeH264ReferenceListsInfoFlags__ref_pic_list_modification_flag_l1: u32 = 1;
pub const StdVideoEncodeH264ReferenceListsInfoFlags__reserved: u32 = 2;
pub const StdVideoEncodeH264ReferenceInfoFlags__used_for_long_term_reference: u32 = 0;
pub const StdVideoEncodeH264ReferenceInfoFlags__reserved: u32 = 1;
pub const StdVideoEncodeH265SliceSegmentHeaderFlags__first_slice_segment_in_pic_flag: u32 = 0;
pub const StdVideoEncodeH265SliceSegmentHeaderFlags__dependent_slice_segment_flag: u32 = 1;
pub const StdVideoEncodeH265SliceSegmentHeaderFlags__slice_sao_luma_flag: u32 = 2;
pub const StdVideoEncodeH265SliceSegmentHeaderFlags__slice_sao_chroma_flag: u32 = 3;
pub const StdVideoEncodeH265SliceSegmentHeaderFlags__num_ref_idx_active_override_flag: u32 = 4;
pub const StdVideoEncodeH265SliceSegmentHeaderFlags__mvd_l1_zero_flag: u32 = 5;
pub const StdVideoEncodeH265SliceSegmentHeaderFlags__cabac_init_flag: u32 = 6;
pub const StdVideoEncodeH265SliceSegmentHeaderFlags__cu_chroma_qp_offset_enabled_flag: u32 = 7;
pub const StdVideoEncodeH265SliceSegmentHeaderFlags__deblocking_filter_override_flag: u32 = 8;
pub const StdVideoEncodeH265SliceSegmentHeaderFlags__slice_deblocking_filter_disabled_flag: u32 = 9;
pub const StdVideoEncodeH265SliceSegmentHeaderFlags__collocated_from_l0_flag: u32 = 10;
pub const StdVideoEncodeH265SliceSegmentHeaderFlags__slice_loop_filter_across_slices_enabled_flag: u32 = 11;
pub const StdVideoEncodeH265SliceSegmentHeaderFlags__reserved: u32 = 12;
pub const StdVideoEncodeH265PictureInfoFlags__is_reference: u32 = 0;
pub const StdVideoEncodeH265PictureInfoFlags__IrapPicFlag: u32 = 1;
pub const StdVideoEncodeH265PictureInfoFlags__used_for_long_term_reference: u32 = 2;
pub const StdVideoEncodeH265PictureInfoFlags__discardable_flag: u32 = 3;
pub const StdVideoEncodeH265PictureInfoFlags__cross_layer_bla_flag: u32 = 4;
pub const StdVideoEncodeH265PictureInfoFlags__pic_output_flag: u32 = 5;
pub const StdVideoEncodeH265PictureInfoFlags__no_output_of_prior_pics_flag: u32 = 6;
pub const StdVideoEncodeH265PictureInfoFlags__short_term_ref_pic_set_sps_flag: u32 = 7;
pub const StdVideoEncodeH265PictureInfoFlags__slice_temporal_mvp_enabled_flag: u32 = 8;
pub const StdVideoEncodeH265PictureInfoFlags__reserved: u32 = 9;
pub const StdVideoEncodeH265ReferenceListsInfoFlags__ref_pic_list_modification_flag_l0: u32 = 0;
pub const StdVideoEncodeH265ReferenceListsInfoFlags__ref_pic_list_modification_flag_l1: u32 = 1;
pub const StdVideoEncodeH265ReferenceListsInfoFlags__reserved: u32 = 2;
pub const StdVideoEncodeH265ReferenceInfoFlags__used_for_long_term_reference: u32 = 0;
pub const StdVideoEncodeH265ReferenceInfoFlags__unused_for_reference: u32 = 1;
pub const StdVideoEncodeH265ReferenceInfoFlags__reserved: u32 = 2;
pub const StdVideoEncodeAV1OperatingPointInfoFlags__decoder_model_present_for_this_op: u32 = 0;
pub const StdVideoEncodeAV1OperatingPointInfoFlags__low_delay_mode_flag: u32 = 1;
pub const StdVideoEncodeAV1OperatingPointInfoFlags__initial_display_delay_present_for_this_op: u32 = 2;
pub const StdVideoEncodeAV1OperatingPointInfoFlags__reserved: u32 = 3;
pub const StdVideoEncodeAV1PictureInfoFlags__error_resilient_mode: u32 = 0;
pub const StdVideoEncodeAV1PictureInfoFlags__disable_cdf_update: u32 = 1;
pub const StdVideoEncodeAV1PictureInfoFlags__use_superres: u32 = 2;
pub const StdVideoEncodeAV1PictureInfoFlags__render_and_frame_size_different: u32 = 3;
pub const StdVideoEncodeAV1PictureInfoFlags__allow_screen_content_tools: u32 = 4;
pub const StdVideoEncodeAV1PictureInfoFlags__is_filter_switchable: u32 = 5;
pub const StdVideoEncodeAV1PictureInfoFlags__force_integer_mv: u32 = 6;
pub const StdVideoEncodeAV1PictureInfoFlags__frame_size_override_flag: u32 = 7;
pub const StdVideoEncodeAV1PictureInfoFlags__buffer_removal_time_present_flag: u32 = 8;
pub const StdVideoEncodeAV1PictureInfoFlags__allow_intrabc: u32 = 9;
pub const StdVideoEncodeAV1PictureInfoFlags__frame_refs_short_signaling: u32 = 10;
pub const StdVideoEncodeAV1PictureInfoFlags__allow_high_precision_mv: u32 = 11;
pub const StdVideoEncodeAV1PictureInfoFlags__is_motion_mode_switchable: u32 = 12;
pub const StdVideoEncodeAV1PictureInfoFlags__use_ref_frame_mvs: u32 = 13;
pub const StdVideoEncodeAV1PictureInfoFlags__disable_frame_end_update_cdf: u32 = 14;
pub const StdVideoEncodeAV1PictureInfoFlags__allow_warped_motion: u32 = 15;
pub const StdVideoEncodeAV1PictureInfoFlags__reduced_tx_set: u32 = 16;
pub const StdVideoEncodeAV1PictureInfoFlags__skip_mode_present: u32 = 17;
pub const StdVideoEncodeAV1PictureInfoFlags__delta_q_present: u32 = 18;
pub const StdVideoEncodeAV1PictureInfoFlags__delta_lf_present: u32 = 19;
pub const StdVideoEncodeAV1PictureInfoFlags__delta_lf_multi: u32 = 20;
pub const StdVideoEncodeAV1PictureInfoFlags__segmentation_enabled: u32 = 21;
pub const StdVideoEncodeAV1PictureInfoFlags__segmentation_update_map: u32 = 22;
pub const StdVideoEncodeAV1PictureInfoFlags__segmentation_temporal_update: u32 = 23;
pub const StdVideoEncodeAV1PictureInfoFlags__segmentation_update_data: u32 = 24;
pub const StdVideoEncodeAV1PictureInfoFlags__UsesLr: u32 = 25;
pub const StdVideoEncodeAV1PictureInfoFlags__usesChromaLr: u32 = 26;
pub const StdVideoEncodeAV1PictureInfoFlags__show_frame: u32 = 27;
pub const StdVideoEncodeAV1PictureInfoFlags__showable_frame: u32 = 28;
pub const StdVideoEncodeAV1PictureInfoFlags__reserved: u32 = 29;
pub const StdVideoEncodeAV1ReferenceInfoFlags__disable_frame_end_update_cdf: u32 = 0;
pub const StdVideoEncodeAV1ReferenceInfoFlags__segmentation_enabled: u32 = 1;
pub const StdVideoEncodeAV1ReferenceInfoFlags__reserved: u32 = 2;
