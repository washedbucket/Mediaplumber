//! Generated from the Vulkan headers (vulkan_core.h, vk_video/*h264std*.h): the structures the video decoder passes
//! to the driver, and each one's `sType`. Do not edit by hand.

#![allow(non_snake_case, non_camel_case_types, dead_code)]

use std::ffi::c_void;

#[repr(C)]
#[derive(Clone, Copy)]
pub struct VkApplicationInfo {
    pub sType: u32,
    pub pNext: *const c_void,
    pub pApplicationName: *const u8,
    pub applicationVersion: u32,
    pub pEngineName: *const u8,
    pub engineVersion: u32,
    pub apiVersion: u32,
}
#[repr(C)]
#[derive(Clone, Copy)]
pub struct VkInstanceCreateInfo {
    pub sType: u32,
    pub pNext: *const c_void,
    pub flags: u32,
    pub pApplicationInfo: *const VkApplicationInfo,
    pub enabledLayerCount: u32,
    pub ppEnabledLayerNames: *const *const u8,
    pub enabledExtensionCount: u32,
    pub ppEnabledExtensionNames: *const *const u8,
}
#[repr(C)]
#[derive(Clone, Copy)]
pub struct VkExtensionProperties {
    pub extensionName: [u8; 256],
    pub specVersion: u32,
}
#[repr(C)]
#[derive(Clone, Copy)]
pub struct VkExtent3D {
    pub width: u32,
    pub height: u32,
    pub depth: u32,
}
#[repr(C)]
#[derive(Clone, Copy)]
pub struct VkQueueFamilyProperties {
    pub queueFlags: u32,
    pub queueCount: u32,
    pub timestampValidBits: u32,
    pub minImageTransferGranularity: VkExtent3D,
}
#[repr(C)]
#[derive(Clone, Copy)]
pub struct VkDeviceQueueCreateInfo {
    pub sType: u32,
    pub pNext: *const c_void,
    pub flags: u32,
    pub queueFamilyIndex: u32,
    pub queueCount: u32,
    pub pQueuePriorities: *const f32,
}
#[repr(C)]
#[derive(Clone, Copy)]
pub struct VkPhysicalDeviceFeatures {
    pub robustBufferAccess: u32,
    pub fullDrawIndexUint32: u32,
    pub imageCubeArray: u32,
    pub independentBlend: u32,
    pub geometryShader: u32,
    pub tessellationShader: u32,
    pub sampleRateShading: u32,
    pub dualSrcBlend: u32,
    pub logicOp: u32,
    pub multiDrawIndirect: u32,
    pub drawIndirectFirstInstance: u32,
    pub depthClamp: u32,
    pub depthBiasClamp: u32,
    pub fillModeNonSolid: u32,
    pub depthBounds: u32,
    pub wideLines: u32,
    pub largePoints: u32,
    pub alphaToOne: u32,
    pub multiViewport: u32,
    pub samplerAnisotropy: u32,
    pub textureCompressionETC2: u32,
    pub textureCompressionASTC_LDR: u32,
    pub textureCompressionBC: u32,
    pub occlusionQueryPrecise: u32,
    pub pipelineStatisticsQuery: u32,
    pub vertexPipelineStoresAndAtomics: u32,
    pub fragmentStoresAndAtomics: u32,
    pub shaderTessellationAndGeometryPointSize: u32,
    pub shaderImageGatherExtended: u32,
    pub shaderStorageImageExtendedFormats: u32,
    pub shaderStorageImageMultisample: u32,
    pub shaderStorageImageReadWithoutFormat: u32,
    pub shaderStorageImageWriteWithoutFormat: u32,
    pub shaderUniformBufferArrayDynamicIndexing: u32,
    pub shaderSampledImageArrayDynamicIndexing: u32,
    pub shaderStorageBufferArrayDynamicIndexing: u32,
    pub shaderStorageImageArrayDynamicIndexing: u32,
    pub shaderClipDistance: u32,
    pub shaderCullDistance: u32,
    pub shaderFloat64: u32,
    pub shaderInt64: u32,
    pub shaderInt16: u32,
    pub shaderResourceResidency: u32,
    pub shaderResourceMinLod: u32,
    pub sparseBinding: u32,
    pub sparseResidencyBuffer: u32,
    pub sparseResidencyImage2D: u32,
    pub sparseResidencyImage3D: u32,
    pub sparseResidency2Samples: u32,
    pub sparseResidency4Samples: u32,
    pub sparseResidency8Samples: u32,
    pub sparseResidency16Samples: u32,
    pub sparseResidencyAliased: u32,
    pub variableMultisampleRate: u32,
    pub inheritedQueries: u32,
}
#[repr(C)]
#[derive(Clone, Copy)]
pub struct VkDeviceCreateInfo {
    pub sType: u32,
    pub pNext: *const c_void,
    pub flags: u32,
    pub queueCreateInfoCount: u32,
    pub pQueueCreateInfos: *const VkDeviceQueueCreateInfo,
    pub enabledLayerCount: u32,
    pub ppEnabledLayerNames: *const *const u8,
    pub enabledExtensionCount: u32,
    pub ppEnabledExtensionNames: *const *const u8,
    pub pEnabledFeatures: *const VkPhysicalDeviceFeatures,
}
#[repr(C)]
#[derive(Clone, Copy)]
pub struct VkPhysicalDeviceSynchronization2Features {
    pub sType: u32,
    pub pNext: *mut c_void,
    pub synchronization2: u32,
}
#[repr(C)]
#[derive(Clone, Copy)]
pub struct VkVideoProfileInfoKHR {
    pub sType: u32,
    pub pNext: *const c_void,
    pub videoCodecOperation: u32,
    pub chromaSubsampling: u32,
    pub lumaBitDepth: u32,
    pub chromaBitDepth: u32,
}
#[repr(C)]
#[derive(Clone, Copy)]
pub struct VkVideoDecodeH264ProfileInfoKHR {
    pub sType: u32,
    pub pNext: *const c_void,
    pub stdProfileIdc: u32,
    pub pictureLayout: u32,
}
#[repr(C)]
#[derive(Clone, Copy)]
pub struct VkVideoProfileListInfoKHR {
    pub sType: u32,
    pub pNext: *const c_void,
    pub profileCount: u32,
    pub pProfiles: *const VkVideoProfileInfoKHR,
}
#[repr(C)]
#[derive(Clone, Copy)]
pub struct VkExtent2D {
    pub width: u32,
    pub height: u32,
}
#[repr(C)]
#[derive(Clone, Copy)]
pub struct VkVideoCapabilitiesKHR {
    pub sType: u32,
    pub pNext: *mut c_void,
    pub flags: u32,
    pub minBitstreamBufferOffsetAlignment: u64,
    pub minBitstreamBufferSizeAlignment: u64,
    pub pictureAccessGranularity: VkExtent2D,
    pub minCodedExtent: VkExtent2D,
    pub maxCodedExtent: VkExtent2D,
    pub maxDpbSlots: u32,
    pub maxActiveReferencePictures: u32,
    pub stdHeaderVersion: VkExtensionProperties,
}
#[repr(C)]
#[derive(Clone, Copy)]
pub struct VkVideoDecodeCapabilitiesKHR {
    pub sType: u32,
    pub pNext: *mut c_void,
    pub flags: u32,
}
#[repr(C)]
#[derive(Clone, Copy)]
pub struct VkOffset2D {
    pub x: i32,
    pub y: i32,
}
#[repr(C)]
#[derive(Clone, Copy)]
pub struct VkVideoDecodeH264CapabilitiesKHR {
    pub sType: u32,
    pub pNext: *mut c_void,
    pub maxLevelIdc: u32,
    pub fieldOffsetGranularity: VkOffset2D,
}
#[repr(C)]
#[derive(Clone, Copy)]
pub struct VkPhysicalDeviceVideoFormatInfoKHR {
    pub sType: u32,
    pub pNext: *const c_void,
    pub imageUsage: u32,
}
#[repr(C)]
#[derive(Clone, Copy)]
pub struct VkComponentMapping {
    pub r: u32,
    pub g: u32,
    pub b: u32,
    pub a: u32,
}
#[repr(C)]
#[derive(Clone, Copy)]
pub struct VkVideoFormatPropertiesKHR {
    pub sType: u32,
    pub pNext: *mut c_void,
    pub format: u32,
    pub componentMapping: VkComponentMapping,
    pub imageCreateFlags: u32,
    pub imageType: u32,
    pub imageTiling: u32,
    pub imageUsageFlags: u32,
}
#[repr(C)]
#[derive(Clone, Copy)]
pub struct VkVideoSessionCreateInfoKHR {
    pub sType: u32,
    pub pNext: *const c_void,
    pub queueFamilyIndex: u32,
    pub flags: u32,
    pub pVideoProfile: *const VkVideoProfileInfoKHR,
    pub pictureFormat: u32,
    pub maxCodedExtent: VkExtent2D,
    pub referencePictureFormat: u32,
    pub maxDpbSlots: u32,
    pub maxActiveReferencePictures: u32,
    pub pStdHeaderVersion: *const VkExtensionProperties,
}
#[repr(C)]
#[derive(Clone, Copy)]
pub struct VkMemoryRequirements {
    pub size: u64,
    pub alignment: u64,
    pub memoryTypeBits: u32,
}
#[repr(C)]
#[derive(Clone, Copy)]
pub struct VkVideoSessionMemoryRequirementsKHR {
    pub sType: u32,
    pub pNext: *mut c_void,
    pub memoryBindIndex: u32,
    pub memoryRequirements: VkMemoryRequirements,
}
#[repr(C)]
#[derive(Clone, Copy)]
pub struct VkBindVideoSessionMemoryInfoKHR {
    pub sType: u32,
    pub pNext: *const c_void,
    pub memoryBindIndex: u32,
    pub memory: u64,
    pub memoryOffset: u64,
    pub memorySize: u64,
}
#[repr(C)]
#[derive(Clone, Copy)]
pub struct VkMemoryType {
    pub propertyFlags: u32,
    pub heapIndex: u32,
}
#[repr(C)]
#[derive(Clone, Copy)]
pub struct VkMemoryHeap {
    pub size: u64,
    pub flags: u32,
}
#[repr(C)]
#[derive(Clone, Copy)]
pub struct VkPhysicalDeviceMemoryProperties {
    pub memoryTypeCount: u32,
    pub memoryTypes: [VkMemoryType; 32],
    pub memoryHeapCount: u32,
    pub memoryHeaps: [VkMemoryHeap; 16],
}
#[repr(C)]
#[derive(Clone, Copy)]
pub struct VkMemoryAllocateInfo {
    pub sType: u32,
    pub pNext: *const c_void,
    pub allocationSize: u64,
    pub memoryTypeIndex: u32,
}
#[repr(C)]
#[derive(Clone, Copy)]
pub struct VkVideoSessionParametersCreateInfoKHR {
    pub sType: u32,
    pub pNext: *const c_void,
    pub flags: u32,
    pub videoSessionParametersTemplate: u64,
    pub videoSession: u64,
}
pub type StdVideoH264SpsFlags = u32;
#[repr(C)]
#[derive(Clone, Copy)]
pub struct StdVideoH264ScalingLists {
    pub scaling_list_present_mask: u16,
    pub use_default_scaling_matrix_mask: u16,
    pub ScalingList4x4: [[u8; 16]; 6],
    pub ScalingList8x8: [[u8; 64]; 6],
}
pub type StdVideoH264SpsVuiFlags = u32;
#[repr(C)]
#[derive(Clone, Copy)]
pub struct StdVideoH264HrdParameters {
    pub cpb_cnt_minus1: u8,
    pub bit_rate_scale: u8,
    pub cpb_size_scale: u8,
    pub reserved1: u8,
    pub bit_rate_value_minus1: [u32; 32],
    pub cpb_size_value_minus1: [u32; 32],
    pub cbr_flag: [u8; 32],
    pub initial_cpb_removal_delay_length_minus1: u32,
    pub cpb_removal_delay_length_minus1: u32,
    pub dpb_output_delay_length_minus1: u32,
    pub time_offset_length: u32,
}
#[repr(C)]
#[derive(Clone, Copy)]
pub struct StdVideoH264SequenceParameterSetVui {
    pub flags: StdVideoH264SpsVuiFlags,
    pub aspect_ratio_idc: u32,
    pub sar_width: u16,
    pub sar_height: u16,
    pub video_format: u8,
    pub colour_primaries: u8,
    pub transfer_characteristics: u8,
    pub matrix_coefficients: u8,
    pub num_units_in_tick: u32,
    pub time_scale: u32,
    pub max_num_reorder_frames: u8,
    pub max_dec_frame_buffering: u8,
    pub chroma_sample_loc_type_top_field: u8,
    pub chroma_sample_loc_type_bottom_field: u8,
    pub reserved1: u32,
    pub pHrdParameters: *const StdVideoH264HrdParameters,
}
#[repr(C)]
#[derive(Clone, Copy)]
pub struct StdVideoH264SequenceParameterSet {
    pub flags: StdVideoH264SpsFlags,
    pub profile_idc: u32,
    pub level_idc: u32,
    pub chroma_format_idc: u32,
    pub seq_parameter_set_id: u8,
    pub bit_depth_luma_minus8: u8,
    pub bit_depth_chroma_minus8: u8,
    pub log2_max_frame_num_minus4: u8,
    pub pic_order_cnt_type: u32,
    pub offset_for_non_ref_pic: i32,
    pub offset_for_top_to_bottom_field: i32,
    pub log2_max_pic_order_cnt_lsb_minus4: u8,
    pub num_ref_frames_in_pic_order_cnt_cycle: u8,
    pub max_num_ref_frames: u8,
    pub reserved1: u8,
    pub pic_width_in_mbs_minus1: u32,
    pub pic_height_in_map_units_minus1: u32,
    pub frame_crop_left_offset: u32,
    pub frame_crop_right_offset: u32,
    pub frame_crop_top_offset: u32,
    pub frame_crop_bottom_offset: u32,
    pub reserved2: u32,
    pub pOffsetForRefFrame: *const i32,
    pub pScalingLists: *const StdVideoH264ScalingLists,
    pub pSequenceParameterSetVui: *const StdVideoH264SequenceParameterSetVui,
}
pub type StdVideoH264PpsFlags = u32;
#[repr(C)]
#[derive(Clone, Copy)]
pub struct StdVideoH264PictureParameterSet {
    pub flags: StdVideoH264PpsFlags,
    pub seq_parameter_set_id: u8,
    pub pic_parameter_set_id: u8,
    pub num_ref_idx_l0_default_active_minus1: u8,
    pub num_ref_idx_l1_default_active_minus1: u8,
    pub weighted_bipred_idc: u32,
    pub pic_init_qp_minus26: i8,
    pub pic_init_qs_minus26: i8,
    pub chroma_qp_index_offset: i8,
    pub second_chroma_qp_index_offset: i8,
    pub pScalingLists: *const StdVideoH264ScalingLists,
}
#[repr(C)]
#[derive(Clone, Copy)]
pub struct VkVideoDecodeH264SessionParametersAddInfoKHR {
    pub sType: u32,
    pub pNext: *const c_void,
    pub stdSPSCount: u32,
    pub pStdSPSs: *const StdVideoH264SequenceParameterSet,
    pub stdPPSCount: u32,
    pub pStdPPSs: *const StdVideoH264PictureParameterSet,
}
#[repr(C)]
#[derive(Clone, Copy)]
pub struct VkVideoDecodeH264SessionParametersCreateInfoKHR {
    pub sType: u32,
    pub pNext: *const c_void,
    pub maxStdSPSCount: u32,
    pub maxStdPPSCount: u32,
    pub pParametersAddInfo: *const VkVideoDecodeH264SessionParametersAddInfoKHR,
}
#[repr(C)]
#[derive(Clone, Copy)]
pub struct VkBufferCreateInfo {
    pub sType: u32,
    pub pNext: *const c_void,
    pub flags: u32,
    pub size: u64,
    pub usage: u32,
    pub sharingMode: u32,
    pub queueFamilyIndexCount: u32,
    pub pQueueFamilyIndices: *const u32,
}
#[repr(C)]
#[derive(Clone, Copy)]
pub struct VkImageCreateInfo {
    pub sType: u32,
    pub pNext: *const c_void,
    pub flags: u32,
    pub imageType: u32,
    pub format: u32,
    pub extent: VkExtent3D,
    pub mipLevels: u32,
    pub arrayLayers: u32,
    pub samples: u32,
    pub tiling: u32,
    pub usage: u32,
    pub sharingMode: u32,
    pub queueFamilyIndexCount: u32,
    pub pQueueFamilyIndices: *const u32,
    pub initialLayout: u32,
}
#[repr(C)]
#[derive(Clone, Copy)]
pub struct VkImageSubresourceRange {
    pub aspectMask: u32,
    pub baseMipLevel: u32,
    pub levelCount: u32,
    pub baseArrayLayer: u32,
    pub layerCount: u32,
}
#[repr(C)]
#[derive(Clone, Copy)]
pub struct VkImageViewCreateInfo {
    pub sType: u32,
    pub pNext: *const c_void,
    pub flags: u32,
    pub image: u64,
    pub viewType: u32,
    pub format: u32,
    pub components: VkComponentMapping,
    pub subresourceRange: VkImageSubresourceRange,
}
#[repr(C)]
#[derive(Clone, Copy)]
pub struct VkCommandPoolCreateInfo {
    pub sType: u32,
    pub pNext: *const c_void,
    pub flags: u32,
    pub queueFamilyIndex: u32,
}
#[repr(C)]
#[derive(Clone, Copy)]
pub struct VkCommandBufferAllocateInfo {
    pub sType: u32,
    pub pNext: *const c_void,
    pub commandPool: u64,
    pub level: u32,
    pub commandBufferCount: u32,
}
#[repr(C)]
#[derive(Clone, Copy)]
pub struct VkCommandBufferInheritanceInfo {
    pub sType: u32,
    pub pNext: *const c_void,
    pub renderPass: u64,
    pub subpass: u32,
    pub framebuffer: u64,
    pub occlusionQueryEnable: u32,
    pub queryFlags: u32,
    pub pipelineStatistics: u32,
}
#[repr(C)]
#[derive(Clone, Copy)]
pub struct VkCommandBufferBeginInfo {
    pub sType: u32,
    pub pNext: *const c_void,
    pub flags: u32,
    pub pInheritanceInfo: *const VkCommandBufferInheritanceInfo,
}
#[repr(C)]
#[derive(Clone, Copy)]
pub struct VkFenceCreateInfo {
    pub sType: u32,
    pub pNext: *const c_void,
    pub flags: u32,
}
#[repr(C)]
#[derive(Clone, Copy)]
pub struct VkSubmitInfo {
    pub sType: u32,
    pub pNext: *const c_void,
    pub waitSemaphoreCount: u32,
    pub pWaitSemaphores: *const u64,
    pub pWaitDstStageMask: *const u32,
    pub commandBufferCount: u32,
    pub pCommandBuffers: *const *mut c_void,
    pub signalSemaphoreCount: u32,
    pub pSignalSemaphores: *const u64,
}
#[repr(C)]
#[derive(Clone, Copy)]
pub struct VkVideoPictureResourceInfoKHR {
    pub sType: u32,
    pub pNext: *const c_void,
    pub codedOffset: VkOffset2D,
    pub codedExtent: VkExtent2D,
    pub baseArrayLayer: u32,
    pub imageViewBinding: u64,
}
#[repr(C)]
#[derive(Clone, Copy)]
pub struct VkVideoReferenceSlotInfoKHR {
    pub sType: u32,
    pub pNext: *const c_void,
    pub slotIndex: i32,
    pub pPictureResource: *const VkVideoPictureResourceInfoKHR,
}
pub type StdVideoDecodeH264ReferenceInfoFlags = u32;
#[repr(C)]
#[derive(Clone, Copy)]
pub struct StdVideoDecodeH264ReferenceInfo {
    pub flags: StdVideoDecodeH264ReferenceInfoFlags,
    pub FrameNum: u16,
    pub reserved: u16,
    pub PicOrderCnt: [i32; 2],
}
#[repr(C)]
#[derive(Clone, Copy)]
pub struct VkVideoDecodeH264DpbSlotInfoKHR {
    pub sType: u32,
    pub pNext: *const c_void,
    pub pStdReferenceInfo: *const StdVideoDecodeH264ReferenceInfo,
}
#[repr(C)]
#[derive(Clone, Copy)]
pub struct VkVideoBeginCodingInfoKHR {
    pub sType: u32,
    pub pNext: *const c_void,
    pub flags: u32,
    pub videoSession: u64,
    pub videoSessionParameters: u64,
    pub referenceSlotCount: u32,
    pub pReferenceSlots: *const VkVideoReferenceSlotInfoKHR,
}
#[repr(C)]
#[derive(Clone, Copy)]
pub struct VkVideoEndCodingInfoKHR {
    pub sType: u32,
    pub pNext: *const c_void,
    pub flags: u32,
}
#[repr(C)]
#[derive(Clone, Copy)]
pub struct VkVideoCodingControlInfoKHR {
    pub sType: u32,
    pub pNext: *const c_void,
    pub flags: u32,
}
#[repr(C)]
#[derive(Clone, Copy)]
pub struct VkVideoDecodeInfoKHR {
    pub sType: u32,
    pub pNext: *const c_void,
    pub flags: u32,
    pub srcBuffer: u64,
    pub srcBufferOffset: u64,
    pub srcBufferRange: u64,
    pub dstPictureResource: VkVideoPictureResourceInfoKHR,
    pub pSetupReferenceSlot: *const VkVideoReferenceSlotInfoKHR,
    pub referenceSlotCount: u32,
    pub pReferenceSlots: *const VkVideoReferenceSlotInfoKHR,
}
pub type StdVideoDecodeH264PictureInfoFlags = u32;
#[repr(C)]
#[derive(Clone, Copy)]
pub struct StdVideoDecodeH264PictureInfo {
    pub flags: StdVideoDecodeH264PictureInfoFlags,
    pub seq_parameter_set_id: u8,
    pub pic_parameter_set_id: u8,
    pub reserved1: u8,
    pub reserved2: u8,
    pub frame_num: u16,
    pub idr_pic_id: u16,
    pub PicOrderCnt: [i32; 2],
}
#[repr(C)]
#[derive(Clone, Copy)]
pub struct VkVideoDecodeH264PictureInfoKHR {
    pub sType: u32,
    pub pNext: *const c_void,
    pub pStdPictureInfo: *const StdVideoDecodeH264PictureInfo,
    pub sliceCount: u32,
    pub pSliceOffsets: *const u32,
}
#[repr(C)]
#[derive(Clone, Copy)]
pub struct VkImageMemoryBarrier2 {
    pub sType: u32,
    pub pNext: *const c_void,
    pub srcStageMask: u64,
    pub srcAccessMask: u64,
    pub dstStageMask: u64,
    pub dstAccessMask: u64,
    pub oldLayout: u32,
    pub newLayout: u32,
    pub srcQueueFamilyIndex: u32,
    pub dstQueueFamilyIndex: u32,
    pub image: u64,
    pub subresourceRange: VkImageSubresourceRange,
}
#[repr(C)]
#[derive(Clone, Copy)]
pub struct VkMemoryBarrier2 {
    pub sType: u32,
    pub pNext: *const c_void,
    pub srcStageMask: u64,
    pub srcAccessMask: u64,
    pub dstStageMask: u64,
    pub dstAccessMask: u64,
}
#[repr(C)]
#[derive(Clone, Copy)]
pub struct VkBufferMemoryBarrier2 {
    pub sType: u32,
    pub pNext: *const c_void,
    pub srcStageMask: u64,
    pub srcAccessMask: u64,
    pub dstStageMask: u64,
    pub dstAccessMask: u64,
    pub srcQueueFamilyIndex: u32,
    pub dstQueueFamilyIndex: u32,
    pub buffer: u64,
    pub offset: u64,
    pub size: u64,
}
#[repr(C)]
#[derive(Clone, Copy)]
pub struct VkDependencyInfo {
    pub sType: u32,
    pub pNext: *const c_void,
    pub dependencyFlags: u32,
    pub memoryBarrierCount: u32,
    pub pMemoryBarriers: *const VkMemoryBarrier2,
    pub bufferMemoryBarrierCount: u32,
    pub pBufferMemoryBarriers: *const VkBufferMemoryBarrier2,
    pub imageMemoryBarrierCount: u32,
    pub pImageMemoryBarriers: *const VkImageMemoryBarrier2,
}
#[repr(C)]
#[derive(Clone, Copy)]
pub struct VkImageSubresourceLayers {
    pub aspectMask: u32,
    pub mipLevel: u32,
    pub baseArrayLayer: u32,
    pub layerCount: u32,
}
#[repr(C)]
#[derive(Clone, Copy)]
pub struct VkOffset3D {
    pub x: i32,
    pub y: i32,
    pub z: i32,
}
#[repr(C)]
#[derive(Clone, Copy)]
pub struct VkBufferImageCopy {
    pub bufferOffset: u64,
    pub bufferRowLength: u32,
    pub bufferImageHeight: u32,
    pub imageSubresource: VkImageSubresourceLayers,
    pub imageOffset: VkOffset3D,
    pub imageExtent: VkExtent3D,
}

/// A structure with an `sType`, all other fields zero.
pub trait Typed: Copy {
    const TYPE: u32;
}

impl Typed for VkApplicationInfo {
    const TYPE: u32 = 0;
}
impl Typed for VkInstanceCreateInfo {
    const TYPE: u32 = 1;
}
impl Typed for VkDeviceQueueCreateInfo {
    const TYPE: u32 = 2;
}
impl Typed for VkDeviceCreateInfo {
    const TYPE: u32 = 3;
}
impl Typed for VkPhysicalDeviceSynchronization2Features {
    const TYPE: u32 = 1000314007;
}
impl Typed for VkVideoProfileInfoKHR {
    const TYPE: u32 = 1000023000;
}
impl Typed for VkVideoDecodeH264ProfileInfoKHR {
    const TYPE: u32 = 1000040003;
}
impl Typed for VkVideoProfileListInfoKHR {
    const TYPE: u32 = 1000023013;
}
impl Typed for VkVideoCapabilitiesKHR {
    const TYPE: u32 = 1000023001;
}
impl Typed for VkVideoDecodeCapabilitiesKHR {
    const TYPE: u32 = 1000024001;
}
impl Typed for VkVideoDecodeH264CapabilitiesKHR {
    const TYPE: u32 = 1000040000;
}
impl Typed for VkPhysicalDeviceVideoFormatInfoKHR {
    const TYPE: u32 = 1000023014;
}
impl Typed for VkVideoFormatPropertiesKHR {
    const TYPE: u32 = 1000023015;
}
impl Typed for VkVideoSessionCreateInfoKHR {
    const TYPE: u32 = 1000023005;
}
impl Typed for VkVideoSessionMemoryRequirementsKHR {
    const TYPE: u32 = 1000023003;
}
impl Typed for VkBindVideoSessionMemoryInfoKHR {
    const TYPE: u32 = 1000023004;
}
impl Typed for VkMemoryAllocateInfo {
    const TYPE: u32 = 5;
}
impl Typed for VkVideoSessionParametersCreateInfoKHR {
    const TYPE: u32 = 1000023006;
}
impl Typed for VkVideoDecodeH264SessionParametersAddInfoKHR {
    const TYPE: u32 = 1000040005;
}
impl Typed for VkVideoDecodeH264SessionParametersCreateInfoKHR {
    const TYPE: u32 = 1000040004;
}
impl Typed for VkBufferCreateInfo {
    const TYPE: u32 = 12;
}
impl Typed for VkImageCreateInfo {
    const TYPE: u32 = 14;
}
impl Typed for VkImageViewCreateInfo {
    const TYPE: u32 = 15;
}
impl Typed for VkCommandPoolCreateInfo {
    const TYPE: u32 = 39;
}
impl Typed for VkCommandBufferAllocateInfo {
    const TYPE: u32 = 40;
}
impl Typed for VkCommandBufferInheritanceInfo {
    const TYPE: u32 = 41;
}
impl Typed for VkCommandBufferBeginInfo {
    const TYPE: u32 = 42;
}
impl Typed for VkFenceCreateInfo {
    const TYPE: u32 = 8;
}
impl Typed for VkSubmitInfo {
    const TYPE: u32 = 4;
}
impl Typed for VkVideoPictureResourceInfoKHR {
    const TYPE: u32 = 1000023002;
}
impl Typed for VkVideoReferenceSlotInfoKHR {
    const TYPE: u32 = 1000023011;
}
impl Typed for VkVideoDecodeH264DpbSlotInfoKHR {
    const TYPE: u32 = 1000040006;
}
impl Typed for VkVideoBeginCodingInfoKHR {
    const TYPE: u32 = 1000023008;
}
impl Typed for VkVideoEndCodingInfoKHR {
    const TYPE: u32 = 1000023009;
}
impl Typed for VkVideoCodingControlInfoKHR {
    const TYPE: u32 = 1000023010;
}
impl Typed for VkVideoDecodeInfoKHR {
    const TYPE: u32 = 1000024000;
}
impl Typed for VkVideoDecodeH264PictureInfoKHR {
    const TYPE: u32 = 1000040001;
}
impl Typed for VkImageMemoryBarrier2 {
    const TYPE: u32 = 1000314002;
}
impl Typed for VkMemoryBarrier2 {
    const TYPE: u32 = 1000314000;
}
impl Typed for VkBufferMemoryBarrier2 {
    const TYPE: u32 = 1000314001;
}
impl Typed for VkDependencyInfo {
    const TYPE: u32 = 1000314003;
}

/// Bit positions in the flag words.
pub const H264_SPS_CONSTRAINT_SET0_FLAG: u32 = 1 << 0;
pub const H264_SPS_CONSTRAINT_SET1_FLAG: u32 = 1 << 1;
pub const H264_SPS_CONSTRAINT_SET2_FLAG: u32 = 1 << 2;
pub const H264_SPS_CONSTRAINT_SET3_FLAG: u32 = 1 << 3;
pub const H264_SPS_CONSTRAINT_SET4_FLAG: u32 = 1 << 4;
pub const H264_SPS_CONSTRAINT_SET5_FLAG: u32 = 1 << 5;
pub const H264_SPS_DIRECT_8X8_INFERENCE_FLAG: u32 = 1 << 6;
pub const H264_SPS_MB_ADAPTIVE_FRAME_FIELD_FLAG: u32 = 1 << 7;
pub const H264_SPS_FRAME_MBS_ONLY_FLAG: u32 = 1 << 8;
pub const H264_SPS_DELTA_PIC_ORDER_ALWAYS_ZERO_FLAG: u32 = 1 << 9;
pub const H264_SPS_SEPARATE_COLOUR_PLANE_FLAG: u32 = 1 << 10;
pub const H264_SPS_GAPS_IN_FRAME_NUM_VALUE_ALLOWED_FLAG: u32 = 1 << 11;
pub const H264_SPS_QPPRIME_Y_ZERO_TRANSFORM_BYPASS_FLAG: u32 = 1 << 12;
pub const H264_SPS_FRAME_CROPPING_FLAG: u32 = 1 << 13;
pub const H264_SPS_SEQ_SCALING_MATRIX_PRESENT_FLAG: u32 = 1 << 14;
pub const H264_SPS_VUI_PARAMETERS_PRESENT_FLAG: u32 = 1 << 15;
pub const H264_SPS_VUI_ASPECT_RATIO_INFO_PRESENT_FLAG: u32 = 1 << 0;
pub const H264_SPS_VUI_OVERSCAN_INFO_PRESENT_FLAG: u32 = 1 << 1;
pub const H264_SPS_VUI_OVERSCAN_APPROPRIATE_FLAG: u32 = 1 << 2;
pub const H264_SPS_VUI_VIDEO_SIGNAL_TYPE_PRESENT_FLAG: u32 = 1 << 3;
pub const H264_SPS_VUI_VIDEO_FULL_RANGE_FLAG: u32 = 1 << 4;
pub const H264_SPS_VUI_COLOR_DESCRIPTION_PRESENT_FLAG: u32 = 1 << 5;
pub const H264_SPS_VUI_CHROMA_LOC_INFO_PRESENT_FLAG: u32 = 1 << 6;
pub const H264_SPS_VUI_TIMING_INFO_PRESENT_FLAG: u32 = 1 << 7;
pub const H264_SPS_VUI_FIXED_FRAME_RATE_FLAG: u32 = 1 << 8;
pub const H264_SPS_VUI_BITSTREAM_RESTRICTION_FLAG: u32 = 1 << 9;
pub const H264_SPS_VUI_NAL_HRD_PARAMETERS_PRESENT_FLAG: u32 = 1 << 10;
pub const H264_SPS_VUI_VCL_HRD_PARAMETERS_PRESENT_FLAG: u32 = 1 << 11;
pub const H264_PPS_TRANSFORM_8X8_MODE_FLAG: u32 = 1 << 0;
pub const H264_PPS_REDUNDANT_PIC_CNT_PRESENT_FLAG: u32 = 1 << 1;
pub const H264_PPS_CONSTRAINED_INTRA_PRED_FLAG: u32 = 1 << 2;
pub const H264_PPS_DEBLOCKING_FILTER_CONTROL_PRESENT_FLAG: u32 = 1 << 3;
pub const H264_PPS_WEIGHTED_PRED_FLAG: u32 = 1 << 4;
pub const H264_PPS_BOTTOM_FIELD_PIC_ORDER_IN_FRAME_PRESENT_FLAG: u32 = 1 << 5;
pub const H264_PPS_ENTROPY_CODING_MODE_FLAG: u32 = 1 << 6;
pub const H264_PPS_PIC_SCALING_MATRIX_PRESENT_FLAG: u32 = 1 << 7;
pub const DECODE_H264_REFERENCE_INFO_TOP_FIELD_FLAG: u32 = 1 << 0;
pub const DECODE_H264_REFERENCE_INFO_BOTTOM_FIELD_FLAG: u32 = 1 << 1;
pub const DECODE_H264_REFERENCE_INFO_USED_FOR_LONG_TERM_REFERENCE: u32 = 1 << 2;
pub const DECODE_H264_REFERENCE_INFO_IS_NON_EXISTING: u32 = 1 << 3;
pub const DECODE_H264_PICTURE_INFO_FIELD_PIC_FLAG: u32 = 1 << 0;
pub const DECODE_H264_PICTURE_INFO_IS_INTRA: u32 = 1 << 1;
pub const DECODE_H264_PICTURE_INFO_IDRPICFLAG: u32 = 1 << 2;
pub const DECODE_H264_PICTURE_INFO_BOTTOM_FIELD_FLAG: u32 = 1 << 3;
pub const DECODE_H264_PICTURE_INFO_IS_REFERENCE: u32 = 1 << 4;
pub const DECODE_H264_PICTURE_INFO_COMPLEMENTARY_FIELD_PAIR: u32 = 1 << 5;
