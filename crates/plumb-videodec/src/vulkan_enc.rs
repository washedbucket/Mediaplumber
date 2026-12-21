//! H.264, H.265 and AV1 encoding on Vulkan Video. One key frame every two seconds, every other frame predicted from
//! the one before it; the driver's rate control holds the bit rate. Parameter sets are made here and read back from the
//! driver, which may have changed what its hardware needs changed. 8-bit 4:2:0.

use std::collections::VecDeque;

use super::*;
use crate::hw::{EncodeOptions, Encoded, Encoder};

const ENCODE_H264: u32 = 0x1_0000;
const ENCODE_H265: u32 = 0x2_0000;
const ENCODE_AV1: u32 = 0x4_0000;
const IMAGE_COPY_DST: u32 = 0x2;
const IMAGE_ENCODE_SRC: u32 = 0x4000;
const IMAGE_ENCODE_DPB: u32 = 0x8000;
const BUFFER_COPY_SRC: u32 = 0x1;
const BUFFER_ENCODE_DST: u32 = 0x8000;
const LAYOUT_COPY_DST: u32 = 7;
const LAYOUT_ENCODE_SRC: u32 = 1_000_299_001;
const LAYOUT_ENCODE_DPB: u32 = 1_000_299_002;
const QUERY_FEEDBACK: u32 = 1_000_299_000;
/// Query results: wait for them and report a status after them.
const QUERY_WAIT_STATUS: u32 = 0x2 | 0x10;
const RATE_CBR: u32 = 0x2;
const RATE_VBR: u32 = 0x4;
const CONTROL_RESET: u32 = 0x1;
const CONTROL_RATE: u32 = 0x2;
/// AV1: no primary reference frame.
const NO_PRIMARY: u8 = 7;

macro_rules! typed {
    ($($name:ident = $type:expr),*) => {$(
        impl Typed for $name {
            const TYPE: u32 = $type;
        }
    )*};
}

#[repr(C)]
#[derive(Clone, Copy)]
pub(super) struct Av1Features {
    s_type: u32,
    next: *mut c_void,
    pub encode: u32,
}

typed!(Av1Features = 1_000_513_004);

api! {
    vkCreateQueryPool(Handle, *const VkQueryPoolCreateInfo, *const c_void, *mut u64) -> i32;
    vkDestroyQueryPool(Handle, u64, *const c_void) -> ();
    vkGetQueryPoolResults(Handle, u64, u32, u32, usize, *mut c_void, u64, u32) -> i32;
    vkCmdResetQueryPool(Handle, u64, u32, u32) -> ();
    vkCmdBeginQuery(Handle, u64, u32, u32) -> ();
    vkCmdEndQuery(Handle, u64, u32) -> ();
    vkCmdEncodeVideoKHR(Handle, *const VkVideoEncodeInfoKHR) -> ();
    vkCmdCopyBufferToImage(Handle, u64, u64, u32, u32, *const VkBufferImageCopy) -> ();
    vkGetEncodedVideoSessionParametersKHR(Handle, *const VkVideoEncodeSessionParametersGetInfoKHR, *mut c_void, *mut usize, *mut c_void) -> i32;
}

#[derive(Clone, Copy, PartialEq)]
enum Kind {
    H264,
    H265,
    Av1,
}

impl Kind {
    fn tag(self) -> u32 {
        match self {
            Kind::H264 => TAG_ENCODE | ENCODE_H264,
            Kind::H265 => TAG_ENCODE | ENCODE_H265,
            Kind::Av1 => TAG_ENCODE | ENCODE_AV1,
        }
    }

    fn extension(self) -> &'static std::ffi::CStr {
        match self {
            Kind::H264 => c"VK_KHR_video_encode_h264",
            Kind::H265 => c"VK_KHR_video_encode_h265",
            Kind::Av1 => c"VK_KHR_video_encode_av1",
        }
    }
}

/// The video profile behind an encoding `tag`, for everything that takes one.
pub(super) fn with_profile<R>(tag: u32, f: impl FnOnce(&VkVideoProfileInfoKHR, &VkVideoProfileListInfoKHR) -> R) -> R {
    let mut h264: VkVideoEncodeH264ProfileInfoKHR = new();
    h264.stdProfileIdc = 77;
    let mut h265: VkVideoEncodeH265ProfileInfoKHR = new();
    h265.stdProfileIdc = 1;
    let av1: VkVideoEncodeAV1ProfileInfoKHR = new();
    let mut profile: VkVideoProfileInfoKHR = new();
    profile.videoCodecOperation = tag & !TAG_ENCODE;
    profile.pNext = match profile.videoCodecOperation {
        ENCODE_H264 => (&raw const h264).cast(),
        ENCODE_H265 => (&raw const h265).cast(),
        _ => (&raw const av1).cast(),
    };
    profile.chromaSubsampling = CHROMA_420;
    profile.lumaBitDepth = DEPTH_8;
    profile.chromaBitDepth = DEPTH_8;
    let mut list: VkVideoProfileListInfoKHR = new();
    list.profileCount = 1;
    list.pProfiles = &profile;
    f(&profile, &list)
}

/// What the GPU's encoder for one codec can do.
struct Limits {
    video: VkVideoCapabilitiesKHR,
    encode: VkVideoEncodeCapabilitiesKHR,
    h264: VkVideoEncodeH264CapabilitiesKHR,
    h265: VkVideoEncodeH265CapabilitiesKHR,
    av1: VkVideoEncodeAV1CapabilitiesKHR,
}

fn limits(gpu: &Gpu, kind: Kind) -> Result<Box<Limits>> {
    let mut l = Box::new(Limits { video: new(), encode: new(), h264: new(), h265: new(), av1: new() });
    l.encode.pNext = match kind {
        Kind::H264 => (&raw mut l.h264).cast(),
        Kind::H265 => (&raw mut l.h265).cast(),
        Kind::Av1 => (&raw mut l.av1).cast(),
    };
    l.video.pNext = (&raw mut l.encode).cast();
    with_profile(kind.tag(), |profile, _| {
        // SAFETY: the structure chain this profile asks for, boxed and alive across the call.
        let result = unsafe { (gpu.vk.vkGetPhysicalDeviceVideoCapabilitiesKHR)(gpu.physical, profile, &mut l.video) };
        check(result, "asking for the encoder's capabilities")
    })?;
    Ok(l)
}

/// Sizes and settings fixed for the whole stream.
struct Plan {
    kind: Kind,
    /// Visible size.
    size: (u32, u32),
    /// Coded size: what the images hold and the headers say.
    coded: (u32, u32),
    fps: (u32, u32),
    bitrate: u32,
    /// Frames from one key frame to the next.
    period: u32,
    rate_mode: u32,
    /// AV1 codes a q index of 0 losslessly, with other headers than the ones given: rate control must stay above it.
    av1_min_q: u32,
}

struct Vulkan {
    gpu: Gpu,
    vk: Api,
    plan: Plan,
    session: u64,
    session_memory: Vec<u64>,
    parameters: u64,
    query: u64,
    source: Image,
    /// Two layers: the reference and the picture being reconstructed take turns.
    pictures: Image,
    staging: Buffer,
    stream: Buffer,
    /// Parameter sets that precede each key frame.
    headers: Vec<u8>,
    frames: u64,
    out: VecDeque<Encoded>,
}

/// SAFETY: Vulkan handles may be used from any thread, one at a time, which `&mut self` ensures.
unsafe impl Send for Vulkan {}

impl Drop for Vulkan {
    fn drop(&mut self) {
        let (vk, device) = (&self.gpu.vk, self.gpu.device);
        // SAFETY: every submission was waited for, and each handle is null or ours.
        unsafe {
            (vk.vkDeviceWaitIdle)(device);
            (self.vk.vkDestroyQueryPool)(device, self.query, null());
            (vk.vkDestroyVideoSessionParametersKHR)(device, self.parameters, null());
            (vk.vkDestroyVideoSessionKHR)(device, self.session, null());
            for &memory in &self.session_memory {
                (vk.vkFreeMemory)(device, memory, null());
            }
            for image in [self.source, self.pictures] {
                (vk.vkDestroyImageView)(device, image.view, null());
                (vk.vkDestroyImage)(device, image.image, null());
                (vk.vkFreeMemory)(device, image.memory, null());
            }
            for buffer in [self.staging, self.stream] {
                (vk.vkDestroyBuffer)(device, buffer.buffer, null());
                (vk.vkFreeMemory)(device, buffer.memory, null());
            }
        }
    }
}

pub(crate) fn open_encoder(options: &EncodeOptions) -> Result<Box<dyn Encoder>> {
    let kind = match options.codec {
        Codec::H264 => Kind::H264,
        Codec::Hevc => Kind::H265,
        Codec::Av1 | Codec::Mjpeg => Kind::Av1,
        _ => return Err(unavailable("Vulkan Video encodes H.264, H.265 and AV1 only")),
    };
    let gpu = Gpu::encoding(kind.extension(), kind == Kind::Av1)?;
    let limits = limits(&gpu, kind)?;
    let video = &limits.video;
    let rate_mode = [RATE_CBR, RATE_VBR]
        .into_iter()
        .find(|mode| limits.encode.rateControlModes & mode != 0)
        .ok_or_else(|| unavailable("the encoder has no bit rate control"))?;
    let size = (options.width, options.height);
    // AV1 says its exact size in the sequence header; the others crop a whole number of blocks.
    let coded = match kind {
        Kind::H264 => (size.0.next_multiple_of(16), size.1.next_multiple_of(16)),
        Kind::H265 => (size.0.next_multiple_of(8), size.1.next_multiple_of(8)),
        Kind::Av1 => size,
    };
    let fits = |v: u32, low: u32, high: u32| v >= low && v <= high;
    if !fits(coded.0, video.minCodedExtent.width, video.maxCodedExtent.width)
        || !fits(coded.1, video.minCodedExtent.height, video.maxCodedExtent.height)
    {
        return Err(unavailable("the picture size is beyond what this GPU encodes"));
    }
    let grain = video.pictureAccessGranularity;
    let extent = (coded.0.next_multiple_of(grain.width.max(16)), coded.1.next_multiple_of(grain.height.max(16)));
    let fps = options.fps;
    let plan = Plan {
        kind,
        size,
        coded,
        fps,
        bitrate: options.bitrate.min(limits.encode.maxBitrate.min(u64::from(u32::MAX)) as u32),
        period: (2 * fps.0 / fps.1).clamp(1, 600),
        rate_mode,
        av1_min_q: limits.av1.minQIndex.max(1),
    };
    // SAFETY: the loader returns these for an instance whose device has the encode extensions.
    let vk = unsafe { Api::load(gpu.loader, gpu.instance)? };
    let mut encoder = Box::new(Vulkan {
        gpu,
        vk,
        plan,
        session: 0,
        session_memory: Vec::new(),
        parameters: 0,
        query: 0,
        source: Image::default(),
        pictures: Image::default(),
        staging: Buffer::default(),
        stream: Buffer::default(),
        headers: Vec::new(),
        frames: 0,
        out: VecDeque::new(),
    });
    encoder.create(&limits, extent)?;
    Ok(encoder)
}

fn flag(on: bool, at: u32) -> u32 {
    u32::from(on) << at
}

/// The smallest H.264 level_idc (times ten) that takes the size at the rate.
fn h264_level(coded: (u32, u32), fps: (u32, u32)) -> u32 {
    let blocks = u64::from(coded.0 / 16 * (coded.1 / 16));
    let rate = blocks * u64::from(fps.0) / u64::from(fps.1);
    [
        (30, 1620, 40_500),
        (31, 3600, 108_000),
        (40, 8192, 245_760),
        (42, 8704, 522_240),
        (50, 22_080, 589_824),
        (52, 36_864, 2_073_600),
    ]
    .into_iter()
    .find(|&(_, size, speed)| blocks <= size && rate <= speed)
    .map_or(62, |(level, ..)| level)
}

impl Vulkan {
    fn create(&mut self, limits: &Limits, extent: (u32, u32)) -> Result<()> {
        let tag = self.plan.kind.tag();
        let gpu = &self.gpu;
        with_profile(tag, |profile, _| {
            let mut info: VkVideoSessionCreateInfoKHR = new();
            info.queueFamilyIndex = gpu.decode.family;
            info.pVideoProfile = profile;
            info.pictureFormat = NV12;
            info.maxCodedExtent = VkExtent2D { width: extent.0, height: extent.1 };
            info.referencePictureFormat = NV12;
            info.maxDpbSlots = 2;
            info.maxActiveReferencePictures = 1;
            info.pStdHeaderVersion = &limits.video.stdHeaderVersion;
            // SAFETY: the profile and the header version outlive the call.
            let result = unsafe { (gpu.vk.vkCreateVideoSessionKHR)(gpu.device, &info, null(), &mut self.session) };
            check(result, "creating an encode session")
        })?;
        // SAFETY: the usual two calls, then one binding for each requirement with memory that fits it.
        unsafe {
            let mut count = 0;
            let needs_of = gpu.vk.vkGetVideoSessionMemoryRequirementsKHR;
            check(needs_of(gpu.device, self.session, &mut count, null_mut()), "sizing the session")?;
            let mut needs: Vec<VkVideoSessionMemoryRequirementsKHR> = (0..count).map(|_| new()).collect();
            check(needs_of(gpu.device, self.session, &mut count, needs.as_mut_ptr()), "sizing the session")?;
            let mut binds = Vec::with_capacity(needs.len());
            for need in &needs {
                let memory = gpu.allocate(&need.memoryRequirements, DEVICE_LOCAL)?;
                self.session_memory.push(memory);
                let mut bind: VkBindVideoSessionMemoryInfoKHR = new();
                bind.memoryBindIndex = need.memoryBindIndex;
                bind.memory = memory;
                bind.memorySize = need.memoryRequirements.size;
                binds.push(bind);
            }
            let bound =
                (gpu.vk.vkBindVideoSessionMemoryKHR)(gpu.device, self.session, binds.len() as u32, binds.as_ptr());
            check(bound, "binding the session")?;
        }
        image(gpu, tag, extent, 1, IMAGE_ENCODE_SRC | IMAGE_COPY_DST, &mut self.source)?;
        image(gpu, tag, extent, 2, IMAGE_ENCODE_DPB, &mut self.pictures)?;
        let raw = u64::from(extent.0) * u64::from(extent.1) * 3 / 2;
        buffer(gpu, tag, raw, BUFFER_COPY_SRC, &mut self.staging)?;
        let room = (raw * 2).next_multiple_of(limits.video.minBitstreamBufferSizeAlignment.max(1));
        buffer(gpu, tag, room, BUFFER_ENCODE_DST, &mut self.stream)?;
        with_profile(tag, |profile, _| {
            let mut feedback: VkQueryPoolVideoEncodeFeedbackCreateInfoKHR = new();
            feedback.pNext = (profile as *const VkVideoProfileInfoKHR).cast();
            // Where the bytes start in the buffer, and how many were written.
            feedback.encodeFeedbackFlags = 0x1 | 0x2;
            let mut info: VkQueryPoolCreateInfo = new();
            info.pNext = (&raw const feedback).cast();
            info.queryType = QUERY_FEEDBACK;
            info.queryCount = 1;
            // SAFETY: a valid creation with its profile chain alive.
            let result = unsafe { (self.vk.vkCreateQueryPool)(gpu.device, &info, null(), &mut self.query) };
            check(result, "creating a query pool")
        })?;
        match self.plan.kind {
            Kind::H264 => self.h264_parameters(limits),
            Kind::H265 => self.h265_parameters(limits),
            Kind::Av1 => self.av1_parameters(limits),
        }
    }

    fn create_parameters(&mut self, chain: *const c_void) -> Result<()> {
        let mut info: VkVideoSessionParametersCreateInfoKHR = new();
        info.pNext = chain;
        info.videoSession = self.session;
        // SAFETY: the caller's chain is alive; `parameters` is null.
        let result = unsafe {
            (self.gpu.vk.vkCreateVideoSessionParametersKHR)(self.gpu.device, &info, null(), &mut self.parameters)
        };
        check(result, "passing the parameter sets")
    }

    /// Reads the parameter sets as the driver wrote them.
    fn read_headers(&mut self, chain: *const c_void) -> Result<()> {
        let mut info: VkVideoEncodeSessionParametersGetInfoKHR = new();
        info.pNext = chain;
        info.videoSessionParameters = self.parameters;
        let get = self.vk.vkGetEncodedVideoSessionParametersKHR;
        let mut size = 0;
        // SAFETY: the usual two calls: the size, then that many bytes.
        unsafe {
            check(get(self.gpu.device, &info, null_mut(), &mut size, null_mut()), "sizing the headers")?;
            self.headers.resize(size, 0);
            let data = self.headers.as_mut_ptr().cast();
            check(get(self.gpu.device, &info, null_mut(), &mut size, data), "reading the headers")?;
        }
        self.headers.truncate(size);
        Ok(())
    }

    fn h264_parameters(&mut self, limits: &Limits) -> Result<()> {
        let Plan { size, coded, fps, .. } = self.plan;
        let mut sps: StdVideoH264SequenceParameterSet = zero();
        sps.flags = H264_SPS_FRAME_MBS_ONLY_FLAG
            | H264_SPS_DIRECT_8X8_INFERENCE_FLAG
            | if coded != size { H264_SPS_FRAME_CROPPING_FLAG } else { 0 };
        sps.profile_idc = 77;
        sps.level_idc = std_level(h264_level(coded, fps)).min(limits.h264.maxLevelIdc);
        sps.chroma_format_idc = 1;
        sps.log2_max_frame_num_minus4 = 4;
        sps.log2_max_pic_order_cnt_lsb_minus4 = 4;
        sps.max_num_ref_frames = 1;
        sps.pic_width_in_mbs_minus1 = coded.0 / 16 - 1;
        sps.pic_height_in_map_units_minus1 = coded.1 / 16 - 1;
        sps.frame_crop_right_offset = (coded.0 - size.0) / 2;
        sps.frame_crop_bottom_offset = (coded.1 - size.1) / 2;
        let mut pps: StdVideoH264PictureParameterSet = zero();
        pps.flags = H264_PPS_ENTROPY_CODING_MODE_FLAG | H264_PPS_DEBLOCKING_FILTER_CONTROL_PRESENT_FLAG;
        let mut add: VkVideoEncodeH264SessionParametersAddInfoKHR = new();
        add.stdSPSCount = 1;
        add.pStdSPSs = &sps;
        add.stdPPSCount = 1;
        add.pStdPPSs = &pps;
        let mut create: VkVideoEncodeH264SessionParametersCreateInfoKHR = new();
        create.maxStdSPSCount = 1;
        create.maxStdPPSCount = 1;
        create.pParametersAddInfo = &add;
        self.create_parameters((&raw const create).cast())?;
        let mut which: VkVideoEncodeH264SessionParametersGetInfoKHR = new();
        which.writeStdSPS = 1;
        which.writeStdPPS = 1;
        self.read_headers((&raw const which).cast())
    }

    fn h265_parameters(&mut self, limits: &Limits) -> Result<()> {
        let Plan { size, coded, fps, .. } = self.plan;
        // Bit 0 is the smallest size the hardware offers in each mask.
        let top = |mask: u32| 31 - mask.leading_zeros();
        let caps = &limits.h265;
        if caps.ctbSizes == 0 || caps.transformBlockSizes == 0 {
            return Err(unavailable("the H.265 encoder reports no block sizes"));
        }
        let log2_ctb = 4 + top(caps.ctbSizes);
        let log2_min_tb = 2 + caps.transformBlockSizes.trailing_zeros();
        let log2_max_tb = (2 + top(caps.transformBlockSizes)).min(log2_ctb);
        let blocks = u64::from(coded.0) * u64::from(coded.1);
        let rate = blocks * u64::from(fps.0) / u64::from(fps.1);
        // general_level_idc and its index: 3.1, 4, 4.1, 5, 5.1, 5.2, 6.2.
        let level: u32 = [
            (4, 983_040, 33_177_600),
            (5, 2_228_224, 66_846_720),
            (6, 2_228_224, 133_693_440),
            (7, 8_912_896, 267_386_880),
            (8, 8_912_896, 534_773_760),
            (9, 8_912_896, 1_069_547_520),
        ]
        .into_iter()
        .find(|&(_, most, speed)| blocks <= most && rate <= speed)
        .map_or(12, |(level, ..)| level);
        let level = level.min(caps.maxLevelIdc);
        let mut tier: StdVideoH265ProfileTierLevel = zero();
        tier.flags = flag(true, StdVideoH265ProfileTierLevelFlags__general_progressive_source_flag)
            | flag(true, StdVideoH265ProfileTierLevelFlags__general_frame_only_constraint_flag);
        tier.general_profile_idc = 1;
        tier.general_level_idc = level;
        let mut buffering: StdVideoH265DecPicBufMgr = zero();
        buffering.max_dec_pic_buffering_minus1 = [1; 7];
        let mut vps: StdVideoH265VideoParameterSet = zero();
        vps.flags = flag(true, StdVideoH265VpsFlags__vps_temporal_id_nesting_flag)
            | flag(true, StdVideoH265VpsFlags__vps_sub_layer_ordering_info_present_flag);
        vps.pDecPicBufMgr = &buffering;
        vps.pProfileTierLevel = &tier;
        let previous = previous_set();
        let mut sps: StdVideoH265SequenceParameterSet = zero();
        sps.flags = flag(true, StdVideoH265SpsFlags__sps_temporal_id_nesting_flag)
            | flag(true, StdVideoH265SpsFlags__sps_sub_layer_ordering_info_present_flag)
            | flag(coded != size, StdVideoH265SpsFlags__conformance_window_flag)
            | flag(true, StdVideoH265SpsFlags__amp_enabled_flag)
            | flag(true, StdVideoH265SpsFlags__sample_adaptive_offset_enabled_flag);
        sps.chroma_format_idc = 1;
        sps.pic_width_in_luma_samples = coded.0;
        sps.pic_height_in_luma_samples = coded.1;
        sps.log2_max_pic_order_cnt_lsb_minus4 = 4;
        sps.log2_diff_max_min_luma_coding_block_size = (log2_ctb - 3) as u8;
        sps.log2_min_luma_transform_block_size_minus2 = (log2_min_tb - 2) as u8;
        sps.log2_diff_max_min_luma_transform_block_size = (log2_max_tb - log2_min_tb) as u8;
        sps.max_transform_hierarchy_depth_inter = (log2_ctb - log2_min_tb) as u8;
        sps.max_transform_hierarchy_depth_intra = (log2_ctb - log2_min_tb) as u8;
        sps.num_short_term_ref_pic_sets = 1;
        sps.conf_win_right_offset = (coded.0 - size.0) / 2;
        sps.conf_win_bottom_offset = (coded.1 - size.1) / 2;
        sps.pProfileTierLevel = &tier;
        sps.pDecPicBufMgr = &buffering;
        sps.pShortTermRefPicSet = &previous;
        let mut pps: StdVideoH265PictureParameterSet = zero();
        pps.flags = flag(true, StdVideoH265PpsFlags__cu_qp_delta_enabled_flag)
            | flag(true, StdVideoH265PpsFlags__pps_loop_filter_across_slices_enabled_flag);
        let mut add: VkVideoEncodeH265SessionParametersAddInfoKHR = new();
        add.stdVPSCount = 1;
        add.pStdVPSs = &vps;
        add.stdSPSCount = 1;
        add.pStdSPSs = &sps;
        add.stdPPSCount = 1;
        add.pStdPPSs = &pps;
        let mut create: VkVideoEncodeH265SessionParametersCreateInfoKHR = new();
        create.maxStdVPSCount = 1;
        create.maxStdSPSCount = 1;
        create.maxStdPPSCount = 1;
        create.pParametersAddInfo = &add;
        self.create_parameters((&raw const create).cast())?;
        let mut which: VkVideoEncodeH265SessionParametersGetInfoKHR = new();
        which.writeStdVPS = 1;
        which.writeStdSPS = 1;
        which.writeStdPPS = 1;
        self.read_headers((&raw const which).cast())
    }

    fn av1_parameters(&mut self, limits: &Limits) -> Result<()> {
        let size = self.plan.size;
        let mut color: StdVideoAV1ColorConfig = zero();
        color.BitDepth = 8;
        color.subsampling_x = 1;
        color.subsampling_y = 1;
        // Unspecified primaries, transfer and matrix.
        (color.color_primaries, color.transfer_characteristics, color.matrix_coefficients) = (2, 2, 2);
        let bits = |v: u32| 32 - (v - 1).leading_zeros();
        let mut sequence: StdVideoAV1SequenceHeader = zero();
        sequence.flags = flag(true, StdVideoAV1SequenceHeaderFlags__enable_order_hint)
            | flag(true, StdVideoAV1SequenceHeaderFlags__enable_cdef)
            | flag(limits.av1.superblockSizes & 1 == 0, StdVideoAV1SequenceHeaderFlags__use_128x128_superblock);
        sequence.frame_width_bits_minus_1 = (bits(size.0).max(1) - 1) as u8;
        sequence.frame_height_bits_minus_1 = (bits(size.1).max(1) - 1) as u8;
        sequence.max_frame_width_minus_1 = (size.0 - 1) as u16;
        sequence.max_frame_height_minus_1 = (size.1 - 1) as u16;
        sequence.order_hint_bits_minus_1 = 6;
        sequence.pColorConfig = &color;
        let mut point: StdVideoEncodeAV1OperatingPointInfo = zero();
        // Level 5.1, which covers 4K60.
        point.seq_level_idx = 13u8.min(limits.av1.maxLevel as u8);
        let mut create: VkVideoEncodeAV1SessionParametersCreateInfoKHR = new();
        create.pStdSequenceHeader = &sequence;
        create.stdOperatingPointCount = 1;
        create.pStdOperatingPoints = &point;
        self.create_parameters((&raw const create).cast())?;
        self.read_headers(null())
    }

    /// Copies a picture into the source image as NV12, repeating its edges out to the coded size.
    fn upload(&mut self, frame: &VideoFrame) -> Result<()> {
        let (width, height) = (self.plan.size.0 as usize, self.plan.size.1 as usize);
        let grain = |v: u32| v.next_multiple_of(16) as usize;
        let (wide, tall) = (grain(self.plan.coded.0), grain(self.plan.coded.1));
        let (cw, ch) = (width / 2, height / 2);
        if frame.format != PixelFormat::Yuv420P
            || (frame.width, frame.height) != self.plan.size
            || frame.data.len() < width * height + 2 * cw * ch
            || (wide * tall * 3 / 2) as u64 > self.staging.size
        {
            return Err(MediaError::Codec("GPU video: the frame is not the planar 4:2:0 size asked for".into()));
        }
        // SAFETY: the buffer is mapped, coherent, `size` bytes long and not in use: every submission was waited for.
        let staging =
            unsafe { std::slice::from_raw_parts_mut(self.staging.mapped as *mut u8, self.staging.size as usize) };
        let (luma, chroma) = staging.split_at_mut(wide * tall);
        for (y, row) in luma.chunks_exact_mut(wide).enumerate() {
            let from = &frame.data[y.min(height - 1) * width..][..width];
            row[..width].copy_from_slice(from);
            row[width..].fill(from[width - 1]);
        }
        let (u, v) = frame.data[width * height..].split_at(cw * ch);
        for (y, row) in chroma.chunks_exact_mut(wide).take(tall / 2).enumerate() {
            let at = y.min(ch - 1) * cw;
            for (x, pair) in row.as_chunks_mut::<2>().0.iter_mut().enumerate() {
                let x = x.min(cw - 1);
                pair.copy_from_slice(&[u[at + x], v[at + x]]);
            }
        }
        let gpu = &self.gpu;
        let regions = [0, 1].map(|plane| VkBufferImageCopy {
            bufferOffset: if plane == 0 { 0 } else { (wide * tall) as u64 },
            bufferRowLength: 0,
            bufferImageHeight: 0,
            imageSubresource: VkImageSubresourceLayers {
                aspectMask: ASPECT_PLANE[plane],
                mipLevel: 0,
                baseArrayLayer: 0,
                layerCount: 1,
            },
            imageOffset: VkOffset3D { x: 0, y: 0, z: 0 },
            imageExtent: VkExtent3D { width: (wide >> plane) as u32, height: (tall >> plane) as u32, depth: 1 },
        });
        gpu.run(&gpu.copy, |commands| {
            gpu.barrier(commands, self.source.image, (0, 1), LAYOUT_UNDEFINED, LAYOUT_COPY_DST);
            // SAFETY: the image is in the copy-destination layout and the buffer holds both planes.
            unsafe {
                (self.vk.vkCmdCopyBufferToImage)(
                    commands,
                    self.staging.buffer,
                    self.source.image,
                    LAYOUT_COPY_DST,
                    2,
                    regions.as_ptr(),
                )
            };
        })
    }

    /// Codes the picture in the source image. `at` counts from the last key frame.
    fn encode(&mut self, at: u32) -> Result<Vec<u8>> {
        let plan = &self.plan;
        let key = at == 0;
        let (current, previous) = ((at % 2) as usize, ((at + 1) % 2) as usize);
        let resource = |view: u64, layer: usize| {
            let mut r: VkVideoPictureResourceInfoKHR = new();
            r.codedExtent = VkExtent2D { width: plan.coded.0, height: plan.coded.1 };
            r.baseArrayLayer = layer as u32;
            r.imageViewBinding = view;
            r
        };
        let resources = [resource(self.pictures.view, previous), resource(self.pictures.view, current)];

        // H.264: what the two slots hold, and this picture's header.
        let kind264 = |n: u32| if n == 0 { 5 } else { 0 };
        let info264 = |n: u32| StdVideoEncodeH264ReferenceInfo {
            primary_pic_type: kind264(n),
            FrameNum: n % 256,
            PicOrderCnt: (2 * n) as i32,
            ..zero()
        };
        let refs264 = [info264(at.saturating_sub(1)), info264(at)];
        let mut slots264: [VkVideoEncodeH264DpbSlotInfoKHR; 2] = [new(), new()];
        let mut lists264: StdVideoEncodeH264ReferenceListsInfo = zero();
        lists264.RefPicList0 = [0xff; 32];
        lists264.RefPicList1 = [0xff; 32];
        lists264.RefPicList0[0] = previous as u8;
        let mut picture264: StdVideoEncodeH264PictureInfo = zero();
        picture264.flags = flag(key, StdVideoEncodeH264PictureInfoFlags__IdrPicFlag)
            | flag(true, StdVideoEncodeH264PictureInfoFlags__is_reference);
        picture264.idr_pic_id = (self.frames / u64::from(plan.period)) as u16;
        picture264.primary_pic_type = kind264(at);
        picture264.frame_num = at % 256;
        picture264.PicOrderCnt = (2 * at) as i32;
        picture264.pRefLists = &lists264;
        let mut slice264: StdVideoEncodeH264SliceHeader = zero();
        slice264.slice_type = if key { 2 } else { 0 };
        let mut nalu264: VkVideoEncodeH264NaluSliceInfoKHR = new();
        nalu264.pStdSliceHeader = &slice264;
        let mut info264_picture: VkVideoEncodeH264PictureInfoKHR = new();
        info264_picture.naluSliceEntryCount = 1;
        info264_picture.pNaluSliceEntries = &nalu264;
        info264_picture.pStdPictureInfo = &picture264;

        // H.265.
        let kind265 = |n: u32| if n == 0 { 3 } else { 1 };
        let info265 =
            |n: u32| StdVideoEncodeH265ReferenceInfo { pic_type: kind265(n), PicOrderCntVal: n as i32, ..zero() };
        let refs265 = [info265(at.saturating_sub(1)), info265(at)];
        let mut slots265: [VkVideoEncodeH265DpbSlotInfoKHR; 2] = [new(), new()];
        let mut lists265: StdVideoEncodeH265ReferenceListsInfo = zero();
        lists265.RefPicList0 = [0xff; 15];
        lists265.RefPicList1 = [0xff; 15];
        lists265.RefPicList0[0] = previous as u8;
        let set265 = previous_set();
        let mut picture265: StdVideoEncodeH265PictureInfo = zero();
        picture265.flags = flag(true, StdVideoEncodeH265PictureInfoFlags__is_reference)
            | flag(key, StdVideoEncodeH265PictureInfoFlags__IrapPicFlag)
            | flag(true, StdVideoEncodeH265PictureInfoFlags__pic_output_flag)
            | flag(!key, StdVideoEncodeH265PictureInfoFlags__short_term_ref_pic_set_sps_flag);
        picture265.pic_type = kind265(at);
        picture265.PicOrderCntVal = at as i32;
        picture265.pRefLists = &lists265;
        picture265.pShortTermRefPicSet = &set265;
        let mut slice265: StdVideoEncodeH265SliceSegmentHeader = zero();
        slice265.flags = flag(true, StdVideoEncodeH265SliceSegmentHeaderFlags__first_slice_segment_in_pic_flag)
            | flag(true, StdVideoEncodeH265SliceSegmentHeaderFlags__slice_sao_luma_flag)
            | flag(true, StdVideoEncodeH265SliceSegmentHeaderFlags__slice_sao_chroma_flag)
            | flag(true, StdVideoEncodeH265SliceSegmentHeaderFlags__slice_loop_filter_across_slices_enabled_flag);
        slice265.slice_type = if key { 2 } else { 1 };
        slice265.MaxNumMergeCand = 5;
        let mut nalu265: VkVideoEncodeH265NaluSliceSegmentInfoKHR = new();
        nalu265.pStdSliceSegmentHeader = &slice265;
        let mut info265_picture: VkVideoEncodeH265PictureInfoKHR = new();
        info265_picture.naluSliceSegmentEntryCount = 1;
        info265_picture.pNaluSliceSegmentEntries = &nalu265;
        info265_picture.pStdPictureInfo = &picture265;

        // AV1. Frame types: 0 key, 1 inter.
        let hint = |n: u32| (n % 128) as u8;
        let info_av1 =
            |n: u32| StdVideoEncodeAV1ReferenceInfo { frame_type: u32::from(n != 0), OrderHint: hint(n), ..zero() };
        let refs_av1 = [info_av1(at.saturating_sub(1)), info_av1(at)];
        let mut slots_av1: [VkVideoEncodeAV1DpbSlotInfoKHR; 2] = [new(), new()];
        let mi = |v: u32| 2 * v.div_ceil(8) as u16;
        let superblock = 64;
        let columns = [0, mi(plan.coded.0)];
        let rows = [0, mi(plan.coded.1)];
        let wide = [(plan.coded.0.div_ceil(superblock) - 1) as u16];
        let tall = [(plan.coded.1.div_ceil(superblock) - 1) as u16];
        let mut tiles: StdVideoAV1TileInfo = zero();
        tiles.flags = flag(true, StdVideoAV1TileInfoFlags__uniform_tile_spacing_flag);
        (tiles.TileCols, tiles.TileRows) = (1, 1);
        tiles.pMiColStarts = columns.as_ptr();
        tiles.pMiRowStarts = rows.as_ptr();
        tiles.pWidthInSbsMinus1 = wide.as_ptr();
        tiles.pHeightInSbsMinus1 = tall.as_ptr();
        let mut quantization: StdVideoAV1Quantization = zero();
        quantization.base_q_idx = 128;
        let mut loop_filter: StdVideoAV1LoopFilter = zero();
        loop_filter.loop_filter_ref_deltas = [1, 0, 0, 0, -1, 0, -1, -1];
        let cdef: StdVideoAV1CDEF = zero();
        let restoration: StdVideoAV1LoopRestoration = zero();
        let motion: StdVideoAV1GlobalMotion = zero();
        let mut picture_av1: StdVideoEncodeAV1PictureInfo = zero();
        picture_av1.flags = flag(key, StdVideoEncodeAV1PictureInfoFlags__error_resilient_mode)
            | flag(true, StdVideoEncodeAV1PictureInfoFlags__show_frame);
        picture_av1.frame_type = u32::from(!key);
        picture_av1.order_hint = hint(at);
        // Carrying probabilities over from the frame before, through its reference name.
        picture_av1.primary_ref_frame = if key { NO_PRIMARY } else { 0 };
        picture_av1.refresh_frame_flags = if key { 0xff } else { 1 << current };
        picture_av1.render_width_minus_1 = (plan.size.0 - 1) as u16;
        picture_av1.render_height_minus_1 = (plan.size.1 - 1) as u16;
        // TX_MODE_SELECT.
        picture_av1.TxMode = 2;
        // The eight reference buffers: each of the two slots keeps refreshing its own.
        let mut order = [hint(at.saturating_sub(1)); 8];
        order[current] = hint(at.saturating_sub(2));
        picture_av1.ref_order_hint = order;
        picture_av1.ref_frame_idx = [previous as i8; 7];
        picture_av1.pTileInfo = &tiles;
        picture_av1.pQuantization = &quantization;
        picture_av1.pLoopFilter = &loop_filter;
        picture_av1.pCDEF = &cdef;
        picture_av1.pLoopRestoration = &restoration;
        picture_av1.pGlobalMotion = &motion;
        let mut info_av1_picture: VkVideoEncodeAV1PictureInfoKHR = new();
        // Intra only, or one reference.
        info_av1_picture.predictionMode = u32::from(!key);
        info_av1_picture.rateControlGroup = u32::from(!key);
        info_av1_picture.pStdPictureInfo = &picture_av1;
        info_av1_picture.referenceNameSlotIndices = if key { [-1; 7] } else { [previous as i32; 7] };

        for i in 0..2 {
            slots264[i].pStdReferenceInfo = &refs264[i];
            slots265[i].pStdReferenceInfo = &refs265[i];
            slots_av1[i].pStdReferenceInfo = &refs_av1[i];
        }
        let slot_info = |i: usize| -> *const c_void {
            match plan.kind {
                Kind::H264 => (&raw const slots264[i]).cast(),
                Kind::H265 => (&raw const slots265[i]).cast(),
                Kind::Av1 => (&raw const slots_av1[i]).cast(),
            }
        };
        let mut references: [VkVideoReferenceSlotInfoKHR; 2] = [new(), new()];
        for (i, r) in references.iter_mut().enumerate() {
            r.pNext = slot_info(i);
            r.slotIndex = [previous, current][i] as i32;
            r.pPictureResource = &resources[i];
        }
        let setup = references[1];
        // While coding begins, the new picture's resource is bound but belongs to no slot yet.
        let mut bound = references;
        bound[1].slotIndex = -1;

        let mut layer: VkVideoEncodeRateControlLayerInfoKHR = new();
        layer.averageBitrate = u64::from(plan.bitrate);
        layer.maxBitrate = u64::from(plan.bitrate) * if plan.rate_mode == RATE_CBR { 1 } else { 2 };
        layer.frameRateNumerator = plan.fps.0;
        layer.frameRateDenominator = plan.fps.1;
        // The driver wants each codec's own limits chained to the layer, even when they set nothing.
        let layer264: VkVideoEncodeH264RateControlLayerInfoKHR = new();
        let layer265: VkVideoEncodeH265RateControlLayerInfoKHR = new();
        let mut layer_av1: VkVideoEncodeAV1RateControlLayerInfoKHR = new();
        let q = plan.av1_min_q;
        layer_av1.useMinQIndex = 1;
        layer_av1.minQIndex = VkVideoEncodeAV1QIndexKHR { intraQIndex: q, predictiveQIndex: q, bipredictiveQIndex: q };
        layer.pNext = match plan.kind {
            Kind::H264 => (&raw const layer264).cast(),
            Kind::H265 => (&raw const layer265).cast(),
            Kind::Av1 => (&raw const layer_av1).cast(),
        };
        let mut gop264: VkVideoEncodeH264RateControlInfoKHR = new();
        (gop264.gopFrameCount, gop264.idrPeriod, gop264.temporalLayerCount) = (plan.period, plan.period, 1);
        let mut gop265: VkVideoEncodeH265RateControlInfoKHR = new();
        (gop265.gopFrameCount, gop265.idrPeriod, gop265.subLayerCount) = (plan.period, plan.period, 1);
        let mut gop_av1: VkVideoEncodeAV1RateControlInfoKHR = new();
        (gop_av1.gopFrameCount, gop_av1.keyFramePeriod, gop_av1.temporalLayerCount) = (plan.period, plan.period, 1);
        let mut rate: VkVideoEncodeRateControlInfoKHR = new();
        rate.pNext = match plan.kind {
            Kind::H264 => (&raw const gop264).cast(),
            Kind::H265 => (&raw const gop265).cast(),
            Kind::Av1 => (&raw const gop_av1).cast(),
        };
        rate.rateControlMode = plan.rate_mode;
        rate.layerCount = 1;
        rate.pLayers = &layer;
        rate.virtualBufferSizeInMs = 1000;
        rate.initialVirtualBufferSizeInMs = 500;

        let first = self.frames == 0;
        let mut begin: VkVideoBeginCodingInfoKHR = new();
        begin.videoSession = self.session;
        begin.videoSessionParameters = self.parameters;
        // A key frame refers to nothing: only the slot it fills is named.
        let from = usize::from(key);
        begin.referenceSlotCount = 2 - from as u32;
        begin.pReferenceSlots = bound[from..].as_ptr();
        if !first {
            begin.pNext = (&raw const rate).cast();
        }
        let mut info: VkVideoEncodeInfoKHR = new();
        info.pNext = match plan.kind {
            Kind::H264 => (&raw const info264_picture).cast(),
            Kind::H265 => (&raw const info265_picture).cast(),
            Kind::Av1 => (&raw const info_av1_picture).cast(),
        };
        info.dstBuffer = self.stream.buffer;
        info.dstBufferRange = self.stream.size;
        info.srcPictureResource = resource(self.source.view, 0);
        info.pSetupReferenceSlot = &setup;
        info.referenceSlotCount = 1 - from as u32;
        info.pReferenceSlots = references.as_ptr();

        let gpu = &self.gpu;
        gpu.run(&gpu.decode, |commands| {
            let layout = if first { LAYOUT_UNDEFINED } else { LAYOUT_ENCODE_DPB };
            gpu.barrier(commands, self.pictures.image, (0, 2), layout, LAYOUT_ENCODE_DPB);
            gpu.barrier(commands, self.source.image, (0, 1), LAYOUT_COPY_DST, LAYOUT_ENCODE_SRC);
            // SAFETY: recording into a begun buffer on the encode queue; every structure above is still alive.
            unsafe {
                (self.vk.vkCmdResetQueryPool)(commands, self.query, 0, 1);
                (gpu.vk.vkCmdBeginVideoCodingKHR)(commands, &begin);
                if first {
                    let mut control: VkVideoCodingControlInfoKHR = new();
                    control.flags = CONTROL_RESET | CONTROL_RATE;
                    control.pNext = (&raw const rate).cast();
                    (gpu.vk.vkCmdControlVideoCodingKHR)(commands, &control);
                }
                (self.vk.vkCmdBeginQuery)(commands, self.query, 0, 0);
                (self.vk.vkCmdEncodeVideoKHR)(commands, &info);
                (self.vk.vkCmdEndQuery)(commands, self.query, 0);
                let end: VkVideoEndCodingInfoKHR = new();
                (gpu.vk.vkCmdEndVideoCodingKHR)(commands, &end);
            }
        })?;
        // Offset, bytes written, status.
        let mut result = [0u32; 3];
        // SAFETY: room for the one query's two values and its status.
        let got = unsafe {
            (self.vk.vkGetQueryPoolResults)(
                gpu.device,
                self.query,
                0,
                1,
                size_of_val(&result),
                result.as_mut_ptr().cast(),
                size_of_val(&result) as u64,
                QUERY_WAIT_STATUS,
            )
        };
        check(got, "reading the encoder's feedback")?;
        let (offset, length) = (result[0] as u64, result[1] as u64);
        if (result[2] as i32) <= 0 || offset.checked_add(length).is_none_or(|end| end > self.stream.size) {
            return Err(MediaError::Codec("GPU video: the encoder failed on a frame".into()));
        }
        // SAFETY: inside the mapped, coherent buffer, which the finished encode wrote.
        let coded = unsafe {
            std::slice::from_raw_parts((self.stream.mapped as *const u8).add(offset as usize), length as usize)
        };
        let mut data = Vec::with_capacity(self.headers.len() + coded.len() + 2);
        if plan.kind == Kind::Av1 {
            // Temporal delimiter.
            data.extend_from_slice(&[0x12, 0x00]);
        }
        if key {
            data.extend_from_slice(&self.headers);
        }
        data.extend_from_slice(coded);
        Ok(data)
    }
}

/// The H.265 reference picture set every predicted picture uses: the picture just before.
fn previous_set() -> StdVideoH265ShortTermRefPicSet {
    let mut set: StdVideoH265ShortTermRefPicSet = zero();
    set.num_negative_pics = 1;
    set.used_by_curr_pic_s0_flag = 1;
    set
}

impl Encoder for Vulkan {
    fn name(&self) -> &'static str {
        "Vulkan Video"
    }

    fn send(&mut self, frame: &VideoFrame, pts: i64) -> Result<()> {
        self.upload(frame)?;
        let at = (self.frames % u64::from(self.plan.period)) as u32;
        let data = self.encode(at)?;
        self.frames += 1;
        self.out.push_back(Encoded { data, pts, key_frame: at == 0 });
        Ok(())
    }

    fn flush(&mut self) -> Result<()> {
        Ok(())
    }

    fn receive(&mut self) -> Option<Encoded> {
        self.out.pop_front()
    }
}
