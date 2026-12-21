//! H.265 Main on Vulkan Video: `hevc::Decoder::describe` reads the headers, keeps the reference picture set and names
//! the pictures; the GPU decodes the slice segments into one layer per name. 8-bit 4:2:0 only, like the images.

use super::*;
use crate::hevc::{self, DIAG4, DIAG8, Role, SliceHeader, Start};

const PROFILE_MAIN: u32 = 1;
/// Entries of the StdVideo reference lists, and of a reference picture set.
const LIST: usize = 8;
const UNUSED: u8 = 0xff;

/// One picture: what began it and its slice segments.
struct Coded<'a> {
    start: Start,
    header: SliceHeader,
    slices: Vec<&'a [u8]>,
}

struct Decoder {
    gpu: Gpu,
    stream: Stream,
    key: Option<Key>,
    parser: hevc::Decoder,
    /// The picture name held by each image layer.
    owner: Vec<Option<u32>>,
    /// The SPS and PPS the session parameters were made from.
    active: Option<(Rc<hevc::Sps>, Rc<hevc::Pps>)>,
    sequence: u32,
    display: Display,
}

/// SAFETY: Vulkan handles may be used from any thread, one at a time, which `&mut self` ensures. The parser's shared
/// parameter sets never leave this decoder.
unsafe impl Send for Decoder {}

impl Drop for Decoder {
    fn drop(&mut self) {
        self.stream.destroy(&self.gpu);
    }
}

pub(super) fn open(gpu: Gpu) -> Result<Box<dyn Engine>> {
    gpu.capabilities(PROFILE_MAIN | TAG_H265)?;
    Ok(Box::new(Decoder {
        gpu,
        stream: Stream::default(),
        key: None,
        parser: hevc::Decoder::new(),
        owner: Vec::new(),
        active: None,
        sequence: 0,
        display: Display::default(),
    }))
}

fn failed(e: impl std::fmt::Display) -> MediaError {
    MediaError::Codec(format!("H.265: {e}"))
}

fn bit(on: bool, at: u32) -> u32 {
    u32::from(on) << at
}

/// StdVideoH265LevelIdc from general_level_idc (30 times the level).
fn std_level(level: u32) -> u32 {
    const LEVELS: [u32; 13] = [30, 60, 63, 90, 93, 120, 123, 150, 153, 156, 180, 183, 186];
    LEVELS.iter().position(|&l| l >= level).unwrap_or(LEVELS.len() - 1) as u32
}

/// The lists as coded, in up-right diagonal order, recovered from the scaling factors, which repeat each coded entry
/// and hold the DC value at the origin.
fn std_scaling(s: &hevc::Scaling) -> Box<StdVideoH265ScalingLists> {
    let mut out: Box<StdVideoH265ScalingLists> = Box::new(zero());
    let list = |size: usize, matrix: usize| {
        let (n, repeat) = (4usize << size, if size < 2 { 1 } else { 1 << (size - 1) });
        DIAG8.map(|(x, y)| {
            let (x, y) = (x as usize * repeat, y as usize * repeat);
            // The DC value overwrote the first entry; its neighbour still holds it.
            let at = if x == 0 && y == 0 && repeat > 1 { 1 } else { y * n + x };
            s.f[size][matrix][at]
        })
    };
    for m in 0..6 {
        out.ScalingList4x4[m] = DIAG4.map(|(x, y)| s.f[0][m][y as usize * 4 + x as usize]);
        out.ScalingList8x8[m] = list(1, m);
        out.ScalingList16x16[m] = list(2, m);
        out.ScalingListDCCoef16x16[m] = s.f[2][m][0];
    }
    for i in 0..2 {
        out.ScalingList32x32[i] = list(3, 3 * i);
        out.ScalingListDCCoef32x32[i] = s.f[3][3 * i][0];
    }
    out
}

fn short_term_set(set: &hevc::Rps) -> StdVideoH265ShortTermRefPicSet {
    let mut std: StdVideoH265ShortTermRefPicSet = zero();
    let fill = |entries: &[(i32, bool)], deltas: &mut [u16; 16], used: &mut u16, towards: i32| {
        let mut last = 0;
        for (i, &(delta, use_it)) in entries.iter().take(16).enumerate() {
            deltas[i] = ((delta - last) * towards - 1) as u16;
            *used |= u16::from(use_it) << i;
            last = delta;
        }
        entries.len().min(16) as u8
    };
    std.num_negative_pics = fill(&set.s0, &mut std.delta_poc_s0_minus1, &mut std.used_by_curr_pic_s0_flag, -1);
    std.num_positive_pics = fill(&set.s1, &mut std.delta_poc_s1_minus1, &mut std.used_by_curr_pic_s1_flag, 1);
    std
}

/// Makes the session parameters for one SPS and one PPS. The stream's VPS carries nothing the picture decode needs,
/// so one is made from the SPS.
fn create_parameters(
    gpu: &Gpu,
    s: &mut Stream,
    sps: &hevc::Sps,
    pps: &hevc::Pps,
    sps_id: u8,
    pps_id: u8,
) -> Result<()> {
    let mut tier: StdVideoH265ProfileTierLevel = zero();
    tier.flags = bit(true, StdVideoH265ProfileTierLevelFlags__general_progressive_source_flag)
        | bit(true, StdVideoH265ProfileTierLevelFlags__general_frame_only_constraint_flag);
    tier.general_profile_idc = PROFILE_MAIN;
    tier.general_level_idc = std_level(sps.level);
    let mut buffering: StdVideoH265DecPicBufMgr = zero();
    for i in 0..7 {
        buffering.max_dec_pic_buffering_minus1[i] = sps.max_dec as u8;
        buffering.max_num_reorder_pics[i] = sps.reorder as u8;
    }
    let mut vps: StdVideoH265VideoParameterSet = zero();
    vps.flags = bit(sps.nesting, StdVideoH265VpsFlags__vps_temporal_id_nesting_flag);
    vps.vps_video_parameter_set_id = sps.vps_id as u8;
    vps.vps_max_sub_layers_minus1 = sps.sub_layers as u8;
    vps.pDecPicBufMgr = &buffering;
    vps.pProfileTierLevel = &tier;

    let sets: Vec<StdVideoH265ShortTermRefPicSet> = sps.rps.iter().map(short_term_set).collect();
    let mut long: StdVideoH265LongTermRefPicsSps = zero();
    let candidates = sps.lt.as_deref().unwrap_or_default();
    for (i, &(lsb, used)) in candidates.iter().take(32).enumerate() {
        long.lt_ref_pic_poc_lsb_sps[i] = lsb;
        long.used_by_curr_pic_lt_sps_flag |= u32::from(used) << i;
    }
    let lists = sps.scaling.as_deref().map(std_scaling);
    let mut std: StdVideoH265SequenceParameterSet = zero();
    std.flags = bit(sps.nesting, StdVideoH265SpsFlags__sps_temporal_id_nesting_flag)
        | bit(sps.crop != [0; 4], StdVideoH265SpsFlags__conformance_window_flag)
        | bit(lists.is_some(), StdVideoH265SpsFlags__scaling_list_enabled_flag)
        | bit(lists.is_some(), StdVideoH265SpsFlags__sps_scaling_list_data_present_flag)
        | bit(sps.amp, StdVideoH265SpsFlags__amp_enabled_flag)
        | bit(sps.sao, StdVideoH265SpsFlags__sample_adaptive_offset_enabled_flag)
        | bit(sps.pcm.is_some(), StdVideoH265SpsFlags__pcm_enabled_flag)
        | bit(sps.pcm.as_ref().is_some_and(|p| p.no_filter), StdVideoH265SpsFlags__pcm_loop_filter_disabled_flag)
        | bit(sps.lt.is_some(), StdVideoH265SpsFlags__long_term_ref_pics_present_flag)
        | bit(sps.tmvp, StdVideoH265SpsFlags__sps_temporal_mvp_enabled_flag)
        | bit(sps.strong_smoothing, StdVideoH265SpsFlags__strong_intra_smoothing_enabled_flag);
    std.chroma_format_idc = 1;
    std.pic_width_in_luma_samples = sps.width as u32;
    std.pic_height_in_luma_samples = sps.height as u32;
    std.sps_video_parameter_set_id = sps.vps_id as u8;
    std.sps_max_sub_layers_minus1 = sps.sub_layers as u8;
    std.sps_seq_parameter_set_id = sps_id;
    std.log2_max_pic_order_cnt_lsb_minus4 = (sps.log2_max_lsb - 4) as u8;
    std.log2_min_luma_coding_block_size_minus3 = (sps.log2_min_cb - 3) as u8;
    std.log2_diff_max_min_luma_coding_block_size = (sps.log2_ctb - sps.log2_min_cb) as u8;
    std.log2_min_luma_transform_block_size_minus2 = (sps.log2_min_tb - 2) as u8;
    std.log2_diff_max_min_luma_transform_block_size = (sps.log2_max_tb - sps.log2_min_tb) as u8;
    std.max_transform_hierarchy_depth_inter = sps.depth_inter as u8;
    std.max_transform_hierarchy_depth_intra = sps.depth_intra as u8;
    std.num_short_term_ref_pic_sets = sets.len() as u8;
    std.num_long_term_ref_pics_sps = candidates.len() as u8;
    if let Some(pcm) = &sps.pcm {
        std.pcm_sample_bit_depth_luma_minus1 = (pcm.bits[0] - 1) as u8;
        std.pcm_sample_bit_depth_chroma_minus1 = (pcm.bits[1] - 1) as u8;
        std.log2_min_pcm_luma_coding_block_size_minus3 = (pcm.log2_min - 3) as u8;
        std.log2_diff_max_min_pcm_luma_coding_block_size = (pcm.log2_max - pcm.log2_min) as u8;
    }
    let crop = sps.crop.map(|c| c as u32 / 2);
    [std.conf_win_left_offset, std.conf_win_right_offset, std.conf_win_top_offset, std.conf_win_bottom_offset] = crop;
    std.pProfileTierLevel = &tier;
    std.pDecPicBufMgr = &buffering;
    std.pScalingLists = lists.as_deref().map_or(null(), |l| l as *const _);
    std.pShortTermRefPicSet = sets.as_ptr();
    std.pLongTermRefPicsSps = &long;

    let picture_lists = pps.scaling.as_deref().map(std_scaling);
    let mut picture: StdVideoH265PictureParameterSet = zero();
    picture.flags = bit(pps.dependent_slices, StdVideoH265PpsFlags__dependent_slice_segments_enabled_flag)
        | bit(pps.output_flag, StdVideoH265PpsFlags__output_flag_present_flag)
        | bit(pps.sign_hiding, StdVideoH265PpsFlags__sign_data_hiding_enabled_flag)
        | bit(pps.cabac_init_present, StdVideoH265PpsFlags__cabac_init_present_flag)
        | bit(pps.constrained_intra, StdVideoH265PpsFlags__constrained_intra_pred_flag)
        | bit(pps.transform_skip, StdVideoH265PpsFlags__transform_skip_enabled_flag)
        | bit(pps.qp_delta_depth.is_some(), StdVideoH265PpsFlags__cu_qp_delta_enabled_flag)
        | bit(pps.slice_chroma_offsets, StdVideoH265PpsFlags__pps_slice_chroma_qp_offsets_present_flag)
        | bit(pps.weighted[0], StdVideoH265PpsFlags__weighted_pred_flag)
        | bit(pps.weighted[1], StdVideoH265PpsFlags__weighted_bipred_flag)
        | bit(pps.bypass, StdVideoH265PpsFlags__transquant_bypass_enabled_flag)
        | bit(pps.tiles.is_some(), StdVideoH265PpsFlags__tiles_enabled_flag)
        | bit(pps.wpp, StdVideoH265PpsFlags__entropy_coding_sync_enabled_flag)
        | bit(pps.tiles_across, StdVideoH265PpsFlags__loop_filter_across_tiles_enabled_flag)
        | bit(pps.across_slices, StdVideoH265PpsFlags__pps_loop_filter_across_slices_enabled_flag)
        | bit(
            pps.deblock_override || pps.deblock_disabled || pps.beta != 0 || pps.tc != 0,
            StdVideoH265PpsFlags__deblocking_filter_control_present_flag,
        )
        | bit(pps.deblock_override, StdVideoH265PpsFlags__deblocking_filter_override_enabled_flag)
        | bit(pps.deblock_disabled, StdVideoH265PpsFlags__pps_deblocking_filter_disabled_flag)
        | bit(picture_lists.is_some(), StdVideoH265PpsFlags__pps_scaling_list_data_present_flag)
        | bit(pps.list_modification, StdVideoH265PpsFlags__lists_modification_present_flag);
    if let Some((sizes, columns, rows)) = &pps.tiles {
        picture.num_tile_columns_minus1 = (columns - 1) as u8;
        picture.num_tile_rows_minus1 = (rows - 1) as u8;
        match sizes {
            None => picture.flags |= bit(true, StdVideoH265PpsFlags__uniform_spacing_flag),
            Some((widths, heights)) => {
                for (to, &w) in picture.column_width_minus1.iter_mut().zip(widths) {
                    *to = (w - 1) as u16;
                }
                for (to, &h) in picture.row_height_minus1.iter_mut().zip(heights) {
                    *to = (h - 1) as u16;
                }
            }
        }
    }
    picture.pps_pic_parameter_set_id = pps_id;
    picture.pps_seq_parameter_set_id = sps_id;
    picture.sps_video_parameter_set_id = sps.vps_id as u8;
    picture.num_extra_slice_header_bits = pps.extra_bits as u8;
    picture.num_ref_idx_l0_default_active_minus1 = (pps.num_ref[0] - 1) as u8;
    picture.num_ref_idx_l1_default_active_minus1 = (pps.num_ref[1] - 1) as u8;
    picture.init_qp_minus26 = (pps.init_qp - 26) as i8;
    picture.diff_cu_qp_delta_depth = pps.qp_delta_depth.unwrap_or(0) as u8;
    picture.pps_cb_qp_offset = pps.cb_offset as i8;
    picture.pps_cr_qp_offset = pps.cr_offset as i8;
    picture.pps_beta_offset_div2 = (pps.beta / 2) as i8;
    picture.pps_tc_offset_div2 = (pps.tc / 2) as i8;
    picture.log2_parallel_merge_level_minus2 = (pps.log2_merge_level - 2) as u8;
    picture.pScalingLists = picture_lists.as_deref().map_or(null(), |l| l as *const _);
    if pps.header_extension {
        return Err(unavailable("slice header extensions"));
    }

    let mut add: VkVideoDecodeH265SessionParametersAddInfoKHR = new();
    add.stdVPSCount = 1;
    add.pStdVPSs = &vps;
    add.stdSPSCount = 1;
    add.pStdSPSs = &std;
    add.stdPPSCount = 1;
    add.pStdPPSs = &picture;
    let mut h265: VkVideoDecodeH265SessionParametersCreateInfoKHR = new();
    h265.maxStdVPSCount = 1;
    h265.maxStdSPSCount = 1;
    h265.maxStdPPSCount = 1;
    h265.pParametersAddInfo = &add;
    let mut info: VkVideoSessionParametersCreateInfoKHR = new();
    info.pNext = (&raw const h265).cast();
    info.videoSession = s.session;
    // SAFETY: every pointer in the chain is to a local that outlives the call; the old object is not in use.
    unsafe {
        (gpu.vk.vkDestroyVideoSessionParametersKHR)(gpu.device, std::mem::take(&mut s.parameters), null());
        check(
            (gpu.vk.vkCreateVideoSessionParametersKHR)(gpu.device, &info, null(), &mut s.parameters),
            "passing the parameter sets",
        )
    }
}

impl Decoder {
    fn picture(&mut self, coded: Coded, pts: i64) -> Result<()> {
        let start = &coded.start;
        let (sps, pps, place) = (&start.sps, &start.pps, &start.place);
        if sps.bit_depth != 8 {
            return Err(unavailable("H.265 above 8 bits"));
        }
        if place.sequence != self.sequence {
            self.display.show(0);
            self.sequence = place.sequence;
        }
        let key = Key {
            profile: PROFILE_MAIN | TAG_H265,
            width: sps.width as u32,
            height: sps.height as u32,
            slots: (sps.max_dec as usize + 2).min(17),
        };
        if self.key != Some(key) {
            self.display.show(0);
            self.stream.destroy(&self.gpu);
            (self.key, self.active) = (None, None);
            let refs = (key.slots - 1) as u32;
            create_stream(&self.gpu, key, refs, std_level(sps.level), &mut self.stream)?;
            self.key = Some(key);
            self.owner = vec![None; key.slots];
        }
        let (pps_id, sps_id) = (coded.header.pps_id as u8, pps.sps_id as u8);
        if !self.active.as_ref().is_some_and(|(s, p)| Rc::ptr_eq(s, sps) && Rc::ptr_eq(p, pps)) {
            create_parameters(&self.gpu, &mut self.stream, sps, pps, sps_id, pps_id)?;
            self.active = Some((sps.clone(), pps.clone()));
        }
        for owner in &mut self.owner {
            if owner.is_some_and(|id| start.freed.contains(&id)) {
                *owner = None;
            }
        }
        let slot = self.owner.iter().position(Option::is_none).ok_or_else(|| unavailable("no free reference slot"))?;
        self.owner[slot] = Some(start.id);
        self.decode(&coded, slot, sps_id, pps_id)?;
        if place.output {
            let [left, right, top, bottom] = sps.crop;
            let visible = (left, top, sps.width - left - right, sps.height - top - bottom);
            let frame = read_picture(&self.gpu, &self.stream, slot, visible)?;
            self.display.push(place.poc, pts, frame, sps.reorder);
        }
        Ok(())
    }

    /// Puts the slice segments in the bitstream buffer and has the video engine decode them into `slot`.
    fn decode(&mut self, coded: &Coded, slot: usize, sps_id: u8, pps_id: u8) -> Result<()> {
        let key = self.key.ok_or_else(|| unavailable("no video session"))?;
        let caps = self.gpu.capabilities(key.profile)?;
        let start = &coded.start;
        let mut data = Vec::new();
        let mut offsets = Vec::with_capacity(coded.slices.len());
        for slice in &coded.slices {
            offsets.push(u32::try_from(data.len()).map_err(|_| unavailable("a picture is too large"))?);
            data.extend_from_slice(&[0, 0, 1]);
            data.extend_from_slice(slice);
        }
        let size = upload(&self.gpu, &mut self.stream, key.profile, &caps, data)?;

        // The held pictures with their layers, then the picture being decoded.
        let mut slots = Vec::with_capacity(start.held.len() + 1);
        let mut infos = Vec::with_capacity(start.held.len() + 1);
        let mut sets = [[UNUSED; LIST]; 3];
        let mut filled = [0; 3];
        // Each set lists its pictures nearest first, the order the reference picture lists are built in.
        let mut held = start.held.clone();
        held.sort_by_key(|h| if h.role == Role::Before { -h.poc } else { h.poc });
        for held in &held {
            let layer = self.owner.iter().position(|&id| id == Some(held.id));
            let layer = layer.ok_or_else(|| unavailable("a reference picture that was not decoded"))?;
            let set = match held.role {
                Role::Before => Some(0),
                Role::After => Some(1),
                Role::Long => Some(2),
                Role::Unused => None,
            };
            if let Some(set) = set {
                let entry = sets[set].get_mut(filled[set]).ok_or_else(|| unavailable("more than 8 references"))?;
                *entry = layer as u8;
                filled[set] += 1;
            }
            slots.push(layer);
            infos.push(StdVideoDecodeH265ReferenceInfo {
                flags: bit(held.long, StdVideoDecodeH265ReferenceInfoFlags__used_for_long_term_reference),
                PicOrderCntVal: held.poc,
            });
        }
        slots.push(slot);
        infos.push(StdVideoDecodeH265ReferenceInfo { flags: 0, PicOrderCntVal: start.place.poc });

        let stream = &self.stream;
        let resource = |view: u64, layer: usize| {
            let mut r: VkVideoPictureResourceInfoKHR = new();
            r.codedExtent = VkExtent2D { width: key.width, height: key.height };
            r.baseArrayLayer = layer as u32;
            r.imageViewBinding = view;
            r
        };
        let dpb_infos: Vec<VkVideoDecodeH265DpbSlotInfoKHR> = infos
            .iter()
            .map(|info| {
                let mut d: VkVideoDecodeH265DpbSlotInfoKHR = new();
                d.pStdReferenceInfo = info;
                d
            })
            .collect();
        let resources: Vec<VkVideoPictureResourceInfoKHR> =
            slots.iter().map(|&s| resource(stream.pictures.view, s)).collect();
        let mut references: Vec<VkVideoReferenceSlotInfoKHR> = (0..slots.len())
            .map(|i| {
                let mut r: VkVideoReferenceSlotInfoKHR = new();
                r.pNext = (&raw const dpb_infos[i]).cast();
                r.slotIndex = slots[i] as i32;
                r.pPictureResource = &resources[i];
                r
            })
            .collect();
        let count = slots.len() - 1;
        let setup = references[count];
        // While coding begins, the new picture's resource is bound but belongs to no slot yet.
        references[count].slotIndex = -1;

        let mut begin: VkVideoBeginCodingInfoKHR = new();
        begin.videoSession = stream.session;
        begin.videoSessionParameters = stream.parameters;
        begin.referenceSlotCount = references.len() as u32;
        begin.pReferenceSlots = references.as_ptr();

        let kind = coded.header.nal_type;
        let mut std: StdVideoDecodeH265PictureInfo = zero();
        std.flags = bit((16..=23).contains(&kind), StdVideoDecodeH265PictureInfoFlags__IrapPicFlag)
            | bit(matches!(kind, 19 | 20), StdVideoDecodeH265PictureInfoFlags__IdrPicFlag)
            // Sub-layer non-reference pictures have the even types below 16.
            | bit(kind >= 16 || kind % 2 == 1, StdVideoDecodeH265PictureInfoFlags__IsReference)
            | bit(coded.header.rps_bits == 0, StdVideoDecodeH265PictureInfoFlags__short_term_ref_pic_set_sps_flag);
        std.sps_video_parameter_set_id = start.sps.vps_id as u8;
        std.pps_seq_parameter_set_id = sps_id;
        std.pps_pic_parameter_set_id = pps_id;
        std.NumDeltaPocsOfRefRpsIdx = coded.header.rps_ref_deltas as u8;
        std.PicOrderCntVal = start.place.poc;
        std.NumBitsForSTRefPicSetInSlice = coded.header.rps_bits as u16;
        [std.RefPicSetStCurrBefore, std.RefPicSetStCurrAfter, std.RefPicSetLtCurr] = sets;
        let mut picture: VkVideoDecodeH265PictureInfoKHR = new();
        picture.pStdPictureInfo = &std;
        picture.sliceSegmentCount = offsets.len() as u32;
        picture.pSliceSegmentOffsets = offsets.as_ptr();
        let mut decode: VkVideoDecodeInfoKHR = new();
        decode.pNext = (&raw const picture).cast();
        decode.srcBuffer = stream.bitstream.buffer;
        decode.srcBufferRange = size;
        decode.dstPictureResource = match &stream.output {
            Some(output) => resource(output.view, 0),
            None => resources[count],
        };
        decode.pSetupReferenceSlot = &setup;
        decode.referenceSlotCount = count as u32;
        decode.pReferenceSlots = references.as_ptr();

        let gpu = &self.gpu;
        let started = stream.started;
        gpu.run(&gpu.decode, |commands| {
            let from = if started { LAYOUT_DPB } else { LAYOUT_UNDEFINED };
            gpu.barrier(commands, stream.pictures.image, (0, key.slots as u32), from, LAYOUT_DPB);
            if let Some(output) = &stream.output {
                gpu.barrier(commands, output.image, (0, 1), LAYOUT_UNDEFINED, LAYOUT_DECODE_DST);
            }
            // SAFETY: recording into a begun buffer on the decode queue; every structure above is still alive.
            unsafe {
                (gpu.vk.vkCmdBeginVideoCodingKHR)(commands, &begin);
                if !started {
                    let mut control: VkVideoCodingControlInfoKHR = new();
                    // reset
                    control.flags = 0x1;
                    (gpu.vk.vkCmdControlVideoCodingKHR)(commands, &control);
                }
                (gpu.vk.vkCmdDecodeVideoKHR)(commands, &decode);
                let end: VkVideoEndCodingInfoKHR = new();
                (gpu.vk.vkCmdEndVideoCodingKHR)(commands, &end);
            }
        })?;
        self.stream.started = true;
        Ok(())
    }
}

impl Engine for Decoder {
    fn name(&self) -> &'static str {
        "Vulkan Video"
    }

    /// `data` holds whole pictures: one for a packet of a container, any number for a raw stream.
    fn send(&mut self, data: &[u8], pts: i64) -> Result<()> {
        let mut coded: Option<Coded> = None;
        for nal in hevc::split_annexb(data) {
            let Some(described) = self.parser.describe(nal).map_err(failed)? else { continue };
            if let Some(start) = described.start {
                if let Some(done) = coded.replace(Coded { start, header: described.header, slices: vec![nal] }) {
                    self.picture(done, pts)?;
                }
            } else if let Some(c) = &mut coded {
                c.slices.push(nal);
            }
        }
        match coded {
            Some(done) => self.picture(done, pts),
            None => Ok(()),
        }
    }

    fn flush(&mut self) -> Result<()> {
        self.display.show(0);
        Ok(())
    }

    fn receive(&mut self) -> Option<(VideoFrame, i64)> {
        self.display.pop()
    }
}
