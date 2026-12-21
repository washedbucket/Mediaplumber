//! Cascade's own video decoder on Vulkan Video, for any GPU whose driver offers it (AMD, Intel and NVIDIA on Windows,
//! Linux and the BSDs). The GPU's video engine decodes the slices; parameter sets, slice headers, picture order and
//! reference marking are done here (`h264dpb`). The loader is opened at run time.
//!
//! Current limit: progressive 8-bit 4:2:0 only. Each picture is waited for and copied to host memory; queue several and hand
//! device images on when a caller can use them.

use std::ffi::{c_char, c_void};
use std::mem::zeroed;
use std::ptr::{null, null_mut};
use std::rc::Rc;

use libloading::Library;

use crate::core::{MediaError, PixelFormat, Result, VideoFrame};
use crate::h264dpb::{Display, Dpb, Order, Pps, Scaling, Sets, Slice, Sps};
use crate::hw::{Engine, nv12_to_planar};
use crate::videodec::Codec;
use crate::vulkan_abi::*;
use crate::vulkan_abi2::*;

#[path = "vulkan_av1.rs"]
mod av1;
#[path = "vulkan_hevc.rs"]
mod hevc;
#[path = "vulkan_vp9.rs"]
mod vp9;

type Handle = *mut c_void;

const API_1_3: u32 = 1 << 22 | 3 << 12;
const QUEUE_TRANSFERS: u32 = 0x1 | 0x2 | 0x4;
const QUEUE_DECODE: u32 = 0x20;
const QUEUE_ENCODE: u32 = 0x40;
const DECODE_H264: u32 = 0x1;
const DECODE_AV1: u32 = 0x4;
const DECODE_H265: u32 = 0x2;
const TAG_H265: u32 = 1 << 9;
const DECODE_VP9: u32 = 0x8;
const TAG_ENCODE: u32 = 1 << 31;
const TAG_VP9: u32 = 1 << 10;
/// A profile number carries its codec above the low byte; H.264's has none.
const TAG_AV1: u32 = 1 << 8;
const CHROMA_420: u32 = 0x2;
const DEPTH_8: u32 = 0x1;
const OUTPUT_COINCIDES: u32 = 0x1;
const IMAGE_COPY_SRC: u32 = 0x1;
const IMAGE_DECODE_DST: u32 = 0x400;
const IMAGE_DPB: u32 = 0x1000;
const BUFFER_COPY_DST: u32 = 0x2;
const BUFFER_DECODE_SRC: u32 = 0x2000;
const NV12: u32 = 1_000_156_003;
const DEVICE_LOCAL: u32 = 0x1;
const HOST_VISIBLE: u32 = 0x2 | 0x4;
/// Cached on the processor side. Reading pictures back from uncached memory is over ten times slower.
const HOST_CACHED: u32 = HOST_VISIBLE | 0x8;
const LAYOUT_UNDEFINED: u32 = 0;
const LAYOUT_COPY_SRC: u32 = 6;
const LAYOUT_DECODE_DST: u32 = 1_000_024_000;
const LAYOUT_DPB: u32 = 1_000_024_002;
const ALL_COMMANDS: u64 = 0x1_0000;
const MEMORY_READ_WRITE: u64 = 0x8000 | 0x1_0000;
const VIEW_2D_ARRAY: u32 = 5;
const ASPECT_COLOR: u32 = 0x1;
const ASPECT_PLANE: [u32; 2] = [0x10, 0x20];
const TIMEOUT_NS: u64 = 5_000_000_000;

/// A Vulkan structure with its `sType` set and everything else zero.
fn new<T: Typed>() -> T {
    // SAFETY: every `Typed` structure is plain data that starts with `sType`; all zeroes is a valid value of it.
    unsafe {
        let mut value: T = zeroed();
        (&raw mut value).cast::<u32>().write(T::TYPE);
        value
    }
}

fn zero<T: Copy>() -> T {
    // SAFETY: only used for the plain-data structures of `vulkan_abi`.
    unsafe { zeroed() }
}

fn unavailable(s: &str) -> MediaError {
    MediaError::UnsupportedCodec(format!("Vulkan Video: {s}"))
}

fn check(result: i32, what: &str) -> Result<()> {
    if result == 0 { Ok(()) } else { Err(MediaError::Codec(format!("Vulkan Video: {what} failed with {result}"))) }
}

macro_rules! api {
    ($($name:ident($($ty:ty),*) -> $ret:ty;)*) => {
        #[allow(non_snake_case)]
        struct Api { $($name: unsafe extern "system" fn($($ty),*) -> $ret,)* }

        impl Api {
            unsafe fn load(get: GetProc, instance: Handle) -> Result<Api> {
                Ok(Api {
                    $($name: {
                        let f = unsafe { get(instance, concat!(stringify!($name), "\0").as_ptr().cast()) };
                        if f.is_null() {
                            return Err(unavailable(concat!(stringify!($name), " is missing")));
                        }
                        // SAFETY: the loader returned this function, which has this signature in the Vulkan headers.
                        unsafe { std::mem::transmute::<*const c_void, unsafe extern "system" fn($($ty),*) -> $ret>(f) }
                    },)*
                })
            }
        }
    };
}

type GetProc = unsafe extern "system" fn(Handle, *const c_char) -> *const c_void;

#[path = "vulkan_enc.rs"]
pub(crate) mod enc;

api! {
    vkDestroyInstance(Handle, *const c_void) -> ();
    vkEnumeratePhysicalDevices(Handle, *mut u32, *mut Handle) -> i32;
    vkEnumerateDeviceExtensionProperties(Handle, *const c_char, *mut u32, *mut VkExtensionProperties) -> i32;
    vkGetPhysicalDeviceQueueFamilyProperties(Handle, *mut u32, *mut VkQueueFamilyProperties) -> ();
    vkGetPhysicalDeviceMemoryProperties(Handle, *mut VkPhysicalDeviceMemoryProperties) -> ();
    vkGetPhysicalDeviceVideoCapabilitiesKHR(Handle, *const VkVideoProfileInfoKHR, *mut VkVideoCapabilitiesKHR) -> i32;
    vkGetPhysicalDeviceVideoFormatPropertiesKHR(Handle, *const VkPhysicalDeviceVideoFormatInfoKHR, *mut u32, *mut VkVideoFormatPropertiesKHR) -> i32;
    vkCreateDevice(Handle, *const VkDeviceCreateInfo, *const c_void, *mut Handle) -> i32;
    vkDestroyDevice(Handle, *const c_void) -> ();
    vkDeviceWaitIdle(Handle) -> i32;
    vkGetDeviceQueue(Handle, u32, u32, *mut Handle) -> ();
    vkCreateVideoSessionKHR(Handle, *const VkVideoSessionCreateInfoKHR, *const c_void, *mut u64) -> i32;
    vkDestroyVideoSessionKHR(Handle, u64, *const c_void) -> ();
    vkGetVideoSessionMemoryRequirementsKHR(Handle, u64, *mut u32, *mut VkVideoSessionMemoryRequirementsKHR) -> i32;
    vkBindVideoSessionMemoryKHR(Handle, u64, u32, *const VkBindVideoSessionMemoryInfoKHR) -> i32;
    vkCreateVideoSessionParametersKHR(Handle, *const VkVideoSessionParametersCreateInfoKHR, *const c_void, *mut u64) -> i32;
    vkDestroyVideoSessionParametersKHR(Handle, u64, *const c_void) -> ();
    vkAllocateMemory(Handle, *const VkMemoryAllocateInfo, *const c_void, *mut u64) -> i32;
    vkFreeMemory(Handle, u64, *const c_void) -> ();
    vkMapMemory(Handle, u64, u64, u64, u32, *mut *mut u8) -> i32;
    vkCreateBuffer(Handle, *const VkBufferCreateInfo, *const c_void, *mut u64) -> i32;
    vkDestroyBuffer(Handle, u64, *const c_void) -> ();
    vkGetBufferMemoryRequirements(Handle, u64, *mut VkMemoryRequirements) -> ();
    vkBindBufferMemory(Handle, u64, u64, u64) -> i32;
    vkCreateImage(Handle, *const VkImageCreateInfo, *const c_void, *mut u64) -> i32;
    vkDestroyImage(Handle, u64, *const c_void) -> ();
    vkGetImageMemoryRequirements(Handle, u64, *mut VkMemoryRequirements) -> ();
    vkBindImageMemory(Handle, u64, u64, u64) -> i32;
    vkCreateImageView(Handle, *const VkImageViewCreateInfo, *const c_void, *mut u64) -> i32;
    vkDestroyImageView(Handle, u64, *const c_void) -> ();
    vkCreateCommandPool(Handle, *const VkCommandPoolCreateInfo, *const c_void, *mut u64) -> i32;
    vkDestroyCommandPool(Handle, u64, *const c_void) -> ();
    vkAllocateCommandBuffers(Handle, *const VkCommandBufferAllocateInfo, *mut Handle) -> i32;
    vkBeginCommandBuffer(Handle, *const VkCommandBufferBeginInfo) -> i32;
    vkEndCommandBuffer(Handle) -> i32;
    vkCreateFence(Handle, *const VkFenceCreateInfo, *const c_void, *mut u64) -> i32;
    vkDestroyFence(Handle, u64, *const c_void) -> ();
    vkWaitForFences(Handle, u32, *const u64, u32, u64) -> i32;
    vkResetFences(Handle, u32, *const u64) -> i32;
    vkQueueSubmit(Handle, u32, *const VkSubmitInfo, u64) -> i32;
    vkCmdBeginVideoCodingKHR(Handle, *const VkVideoBeginCodingInfoKHR) -> ();
    vkCmdEndVideoCodingKHR(Handle, *const VkVideoEndCodingInfoKHR) -> ();
    vkCmdControlVideoCodingKHR(Handle, *const VkVideoCodingControlInfoKHR) -> ();
    vkCmdDecodeVideoKHR(Handle, *const VkVideoDecodeInfoKHR) -> ();
    vkCmdPipelineBarrier2(Handle, *const VkDependencyInfo) -> ();
    vkCmdCopyImageToBuffer(Handle, u64, u32, u64, u32, *const VkBufferImageCopy) -> ();
}

/// Calls `f` with the profile of 8-bit 4:2:0 progressive H.264 and the one-profile list resources are made for.
fn with_profile<R>(idc: u32, f: impl FnOnce(&VkVideoProfileInfoKHR, &VkVideoProfileListInfoKHR) -> R) -> R {
    if idc & TAG_ENCODE != 0 {
        return enc::with_profile(idc, f);
    }
    if idc & TAG_AV1 != 0 {
        let mut av1: VkVideoDecodeAV1ProfileInfoKHR = new();
        av1.stdProfile = idc & 0xff;
        let mut profile: VkVideoProfileInfoKHR = new();
        profile.pNext = (&raw const av1).cast();
        profile.videoCodecOperation = DECODE_AV1;
        profile.chromaSubsampling = CHROMA_420;
        profile.lumaBitDepth = DEPTH_8;
        profile.chromaBitDepth = DEPTH_8;
        let mut list: VkVideoProfileListInfoKHR = new();
        list.profileCount = 1;
        list.pProfiles = &profile;
        return f(&profile, &list);
    }
    if idc & TAG_H265 != 0 {
        let mut h265: VkVideoDecodeH265ProfileInfoKHR = new();
        h265.stdProfileIdc = idc & 0xff;
        let mut profile: VkVideoProfileInfoKHR = new();
        profile.pNext = (&raw const h265).cast();
        profile.videoCodecOperation = DECODE_H265;
        profile.chromaSubsampling = CHROMA_420;
        profile.lumaBitDepth = DEPTH_8;
        profile.chromaBitDepth = DEPTH_8;
        let mut list: VkVideoProfileListInfoKHR = new();
        list.profileCount = 1;
        list.pProfiles = &profile;
        return f(&profile, &list);
    }
    if idc & TAG_VP9 != 0 {
        let mut vp9: vp9::ProfileInfo = new();
        vp9.profile = idc & 0xff;
        let mut profile: VkVideoProfileInfoKHR = new();
        profile.pNext = (&raw const vp9).cast();
        profile.videoCodecOperation = DECODE_VP9;
        profile.chromaSubsampling = CHROMA_420;
        profile.lumaBitDepth = DEPTH_8;
        profile.chromaBitDepth = DEPTH_8;
        let mut list: VkVideoProfileListInfoKHR = new();
        list.profileCount = 1;
        list.pProfiles = &profile;
        return f(&profile, &list);
    }
    let mut h264: VkVideoDecodeH264ProfileInfoKHR = new();
    h264.stdProfileIdc = idc;
    let mut profile: VkVideoProfileInfoKHR = new();
    profile.pNext = (&raw const h264).cast();
    profile.videoCodecOperation = DECODE_H264;
    profile.chromaSubsampling = CHROMA_420;
    profile.lumaBitDepth = DEPTH_8;
    profile.chromaBitDepth = DEPTH_8;
    let mut list: VkVideoProfileListInfoKHR = new();
    list.profileCount = 1;
    list.pProfiles = &profile;
    f(&profile, &list)
}

struct Caps {
    video: VkVideoCapabilitiesKHR,
    coincide: bool,
    max_level: u32,
}

struct Queue {
    family: u32,
    queue: Handle,
    pool: u64,
    commands: Handle,
}

struct Gpu {
    vk: Api,
    instance: Handle,
    physical: Handle,
    device: Handle,
    decode: Queue,
    copy: Queue,
    fence: u64,
    memory: VkPhysicalDeviceMemoryProperties,
    /// vkGetInstanceProcAddr, for the functions only encoding needs.
    loader: GetProc,
    /// Last, so the library outlives everything above.
    _library: Library,
}

impl Drop for Gpu {
    fn drop(&mut self) {
        // SAFETY: every handle is null or was created from this device, which is idle before they go.
        unsafe {
            if !self.device.is_null() {
                (self.vk.vkDeviceWaitIdle)(self.device);
                (self.vk.vkDestroyFence)(self.device, self.fence, null());
                (self.vk.vkDestroyCommandPool)(self.device, self.decode.pool, null());
                (self.vk.vkDestroyCommandPool)(self.device, self.copy.pool, null());
                (self.vk.vkDestroyDevice)(self.device, null());
            }
            (self.vk.vkDestroyInstance)(self.instance, null());
        }
    }
}

impl Gpu {
    /// A GPU that decodes H.264, on its decode queue.
    fn new() -> Result<Gpu> {
        let mut gpu = Gpu::instance()?;
        // SAFETY: the instance is fresh and has no device yet.
        unsafe { gpu.choose()? };
        Ok(gpu)
    }

    /// A GPU that encodes with `extension`, on its encode queue (which `decode` then names).
    fn encoding(extension: &std::ffi::CStr, av1: bool) -> Result<Gpu> {
        let mut gpu = Gpu::instance()?;
        let wanted = [c"VK_KHR_video_queue", c"VK_KHR_video_encode_queue", extension];
        // SAFETY: the instance is fresh and has no device yet.
        unsafe { gpu.pick(&wanted, QUEUE_ENCODE, av1)? };
        Ok(gpu)
    }

    fn instance() -> Result<Gpu> {
        let name = if cfg!(windows) { "vulkan-1.dll" } else { "libvulkan.so.1" };
        // SAFETY: the Vulkan loader, called with the signatures and structures of its headers.
        unsafe {
            let library = Library::new(name)
                .or_else(|_| Library::new("libvulkan.so"))
                .map_err(|_| unavailable("no Vulkan loader"))?;
            let get: GetProc =
                *library.get(b"vkGetInstanceProcAddr\0").map_err(|_| unavailable("not a Vulkan loader"))?;
            let create = get(null_mut(), c"vkCreateInstance".as_ptr());
            if create.is_null() {
                return Err(unavailable("vkCreateInstance is missing"));
            }
            let create: unsafe extern "system" fn(*const VkInstanceCreateInfo, *const c_void, *mut Handle) -> i32 =
                std::mem::transmute(create);
            let mut app: VkApplicationInfo = new();
            app.apiVersion = API_1_3;
            let mut info: VkInstanceCreateInfo = new();
            info.pApplicationInfo = &app;
            let mut instance = null_mut();
            check(create(&info, null(), &mut instance), "creating an instance")?;
            // Without its functions the instance cannot be destroyed either; that only happens with a broken loader.
            let vk = Api::load(get, instance)?;
            let none = Queue { family: 0, queue: null_mut(), pool: 0, commands: null_mut() };
            let gpu = Gpu {
                vk,
                instance,
                physical: null_mut(),
                device: null_mut(),
                decode: none,
                copy: Queue { family: 0, queue: null_mut(), pool: 0, commands: null_mut() },
                fence: 0,
                memory: zero(),
                loader: get,
                _library: library,
            };
            Ok(gpu)
        }
    }

    /// Picks the first GPU that decodes H.264 and creates the device and its queues.
    unsafe fn choose(&mut self) -> Result<()> {
        let wanted = [c"VK_KHR_video_queue", c"VK_KHR_video_decode_queue", c"VK_KHR_video_decode_h264"];
        // SAFETY: passed on from the caller.
        unsafe { self.pick(&wanted, QUEUE_DECODE, false) }
    }

    /// Picks the first GPU with `wanted` and a queue of the `video` kind, and creates the device and its queues.
    unsafe fn pick(&mut self, wanted: &[&std::ffi::CStr], video: u32, av1_encode: bool) -> Result<()> {
        unsafe {
            let mut count = 0;
            check((self.vk.vkEnumeratePhysicalDevices)(self.instance, &mut count, null_mut()), "listing GPUs")?;
            let mut devices = vec![null_mut(); count as usize];
            check(
                (self.vk.vkEnumeratePhysicalDevices)(self.instance, &mut count, devices.as_mut_ptr()),
                "listing GPUs",
            )?;
            for &physical in devices.iter().take(count as usize) {
                let mut n = 0;
                (self.vk.vkEnumerateDeviceExtensionProperties)(physical, null(), &mut n, null_mut());
                let mut extensions: Vec<VkExtensionProperties> = vec![zero(); n as usize];
                (self.vk.vkEnumerateDeviceExtensionProperties)(physical, null(), &mut n, extensions.as_mut_ptr());
                let has = |wanted: &std::ffi::CStr| {
                    extensions.iter().any(|e| e.extensionName.starts_with(wanted.to_bytes_with_nul()))
                };
                if !wanted.iter().all(|e| has(e)) {
                    continue;
                }
                let more: Vec<&std::ffi::CStr> =
                    [c"VK_KHR_video_decode_h265", c"VK_KHR_video_decode_av1", vp9::EXTENSION]
                        .into_iter()
                        .filter(|e| video == QUEUE_DECODE && has(e))
                        .collect();
                (self.vk.vkGetPhysicalDeviceQueueFamilyProperties)(physical, &mut n, null_mut());
                let mut families: Vec<VkQueueFamilyProperties> = vec![zero(); n as usize];
                (self.vk.vkGetPhysicalDeviceQueueFamilyProperties)(physical, &mut n, families.as_mut_ptr());
                let Some(decode) = families.iter().position(|f| f.queueFlags & video != 0) else { continue };
                let copy = if families[decode].queueFlags & QUEUE_TRANSFERS != 0 {
                    Some(decode)
                } else {
                    families.iter().position(|f| f.queueFlags & QUEUE_TRANSFERS != 0)
                };
                let Some(copy) = copy else { continue };
                self.physical = physical;
                if video == QUEUE_DECODE && self.capabilities(100).is_err() {
                    continue;
                }

                let priority = 1.0f32;
                let queues: Vec<VkDeviceQueueCreateInfo> = [decode, copy]
                    .iter()
                    .take(if decode == copy { 1 } else { 2 })
                    .map(|&family| {
                        let mut q: VkDeviceQueueCreateInfo = new();
                        q.queueFamilyIndex = family as u32;
                        q.queueCount = 1;
                        q.pQueuePriorities = &priority;
                        q
                    })
                    .collect();
                let names: Vec<*const u8> = wanted.iter().chain(&more).map(|e| e.as_ptr().cast()).collect();
                let mut sync: VkPhysicalDeviceSynchronization2Features = new();
                sync.synchronization2 = 1;
                let mut info: VkDeviceCreateInfo = new();
                let mut features: vp9::Features = new();
                features.decode = 1;
                if more.contains(&vp9::EXTENSION) {
                    sync.pNext = (&raw mut features).cast();
                }
                let mut av1: enc::Av1Features = new();
                av1.encode = 1;
                if av1_encode {
                    sync.pNext = (&raw mut av1).cast();
                }
                info.pNext = (&raw const sync).cast();
                info.queueCreateInfoCount = queues.len() as u32;
                info.pQueueCreateInfos = queues.as_ptr();
                info.enabledExtensionCount = names.len() as u32;
                info.ppEnabledExtensionNames = names.as_ptr();
                check((self.vk.vkCreateDevice)(physical, &info, null(), &mut self.device), "creating a device")?;
                (self.vk.vkGetPhysicalDeviceMemoryProperties)(physical, &mut self.memory);
                self.decode = self.queue(decode as u32)?;
                self.copy = self.queue(copy as u32)?;
                let fence: VkFenceCreateInfo = new();
                return check(
                    (self.vk.vkCreateFence)(self.device, &fence, null(), &mut self.fence),
                    "creating a fence",
                );
            }
            Err(unavailable("no GPU here has this codec through Vulkan"))
        }
    }

    unsafe fn queue(&self, family: u32) -> Result<Queue> {
        unsafe {
            let mut q = Queue { family, queue: null_mut(), pool: 0, commands: null_mut() };
            (self.vk.vkGetDeviceQueue)(self.device, family, 0, &mut q.queue);
            let mut pool: VkCommandPoolCreateInfo = new();
            // Command buffers are reset one by one.
            pool.flags = 0x2;
            pool.queueFamilyIndex = family;
            check((self.vk.vkCreateCommandPool)(self.device, &pool, null(), &mut q.pool), "creating a command pool")?;
            let mut commands: VkCommandBufferAllocateInfo = new();
            commands.commandPool = q.pool;
            commands.commandBufferCount = 1;
            check(
                (self.vk.vkAllocateCommandBuffers)(self.device, &commands, &mut q.commands),
                "allocating a command buffer",
            )?;
            Ok(q)
        }
    }

    fn capabilities(&self, profile: u32) -> Result<Caps> {
        with_profile(profile, |profile_info, _| {
            let av1 = profile & TAG_AV1 != 0;
            let h265 = profile & TAG_H265 != 0;
            let mut h265_caps: VkVideoDecodeH265CapabilitiesKHR = new();
            let vp9 = profile & TAG_VP9 != 0;
            let mut vp9_caps: vp9::Capabilities = new();
            let mut h264: VkVideoDecodeH264CapabilitiesKHR = new();
            let mut av1_caps: VkVideoDecodeAV1CapabilitiesKHR = new();
            let mut decode: VkVideoDecodeCapabilitiesKHR = new();
            decode.pNext = if av1 {
                (&raw mut av1_caps).cast()
            } else if h265 {
                (&raw mut h265_caps).cast()
            } else if vp9 {
                (&raw mut vp9_caps).cast()
            } else {
                (&raw mut h264).cast()
            };
            let mut video: VkVideoCapabilitiesKHR = new();
            video.pNext = (&raw mut decode).cast();
            // SAFETY: the structure chain the H.264 decode profile asks for, alive across the call.
            let result =
                unsafe { (self.vk.vkGetPhysicalDeviceVideoCapabilitiesKHR)(self.physical, profile_info, &mut video) };
            check(result, "asking for the decoder's capabilities")?;
            Ok(Caps {
                video,
                coincide: decode.flags & OUTPUT_COINCIDES != 0,
                max_level: if av1 {
                    av1_caps.maxLevel
                } else if h265 {
                    h265_caps.maxLevelIdc
                } else if vp9 {
                    vp9_caps.max_level
                } else {
                    h264.maxLevelIdc
                },
            })
        })
    }

    /// Whether the decoder makes NV12 images that can be used as `usage`.
    fn takes_nv12(&self, profile: u32, usage: u32) -> bool {
        with_profile(profile, |_, list| {
            let mut info: VkPhysicalDeviceVideoFormatInfoKHR = new();
            info.pNext = (list as *const VkVideoProfileListInfoKHR).cast();
            info.imageUsage = usage;
            let mut count = 0;
            // SAFETY: the usual two calls; the array holds `count` initialised structures.
            unsafe {
                if (self.vk.vkGetPhysicalDeviceVideoFormatPropertiesKHR)(self.physical, &info, &mut count, null_mut())
                    != 0
                {
                    return false;
                }
                let mut formats: Vec<VkVideoFormatPropertiesKHR> = (0..count).map(|_| new()).collect();
                if (self.vk.vkGetPhysicalDeviceVideoFormatPropertiesKHR)(
                    self.physical,
                    &info,
                    &mut count,
                    formats.as_mut_ptr(),
                ) != 0
                {
                    return false;
                }
                formats.iter().any(|f| f.format == NV12)
            }
        })
    }

    /// Allocates memory that fits `needs`, with the `wanted` properties if any type has them.
    fn allocate(&self, needs: &VkMemoryRequirements, wanted: u32) -> Result<u64> {
        let types = &self.memory.memoryTypes[..self.memory.memoryTypeCount.min(32) as usize];
        let fits = |i: &usize| needs.memoryTypeBits & (1 << i) != 0;
        let index = (0..types.len())
            .filter(fits)
            .find(|&i| types[i].propertyFlags & wanted == wanted)
            .or_else(|| (wanted == DEVICE_LOCAL).then(|| (0..types.len()).find(fits)).flatten())
            .ok_or_else(|| unavailable("no suitable memory"))?;
        let mut info: VkMemoryAllocateInfo = new();
        info.allocationSize = needs.size;
        info.memoryTypeIndex = index as u32;
        let mut memory = 0;
        // SAFETY: a valid allocation request on a live device.
        check(unsafe { (self.vk.vkAllocateMemory)(self.device, &info, null(), &mut memory) }, "allocating memory")?;
        Ok(memory)
    }

    /// Records commands on a queue, submits them and waits until they are done.
    fn run(&self, queue: &Queue, record: impl FnOnce(Handle)) -> Result<()> {
        let mut begin: VkCommandBufferBeginInfo = new();
        // one time
        // SAFETY: the one command buffer of this queue is idle, since every run waits for its fence.
        begin.flags = 0x1;
        unsafe {
            check((self.vk.vkBeginCommandBuffer)(queue.commands, &begin), "beginning commands")?;
            record(queue.commands);
            check((self.vk.vkEndCommandBuffer)(queue.commands), "ending commands")?;
            check((self.vk.vkResetFences)(self.device, 1, &self.fence), "resetting the fence")?;
            let mut submit: VkSubmitInfo = new();
            submit.commandBufferCount = 1;
            submit.pCommandBuffers = &queue.commands;
            check((self.vk.vkQueueSubmit)(queue.queue, 1, &submit, self.fence), "submitting")?;
            check((self.vk.vkWaitForFences)(self.device, 1, &self.fence, 1, TIMEOUT_NS), "waiting for the GPU")
        }
    }

    fn barrier(&self, commands: Handle, image: u64, layers: (u32, u32), from: u32, to: u32) {
        let mut barrier: VkImageMemoryBarrier2 = new();
        barrier.srcStageMask = ALL_COMMANDS;
        barrier.srcAccessMask = MEMORY_READ_WRITE;
        barrier.dstStageMask = ALL_COMMANDS;
        barrier.dstAccessMask = MEMORY_READ_WRITE;
        barrier.oldLayout = from;
        barrier.newLayout = to;
        barrier.srcQueueFamilyIndex = u32::MAX;
        barrier.dstQueueFamilyIndex = u32::MAX;
        barrier.image = image;
        barrier.subresourceRange = VkImageSubresourceRange {
            aspectMask: ASPECT_COLOR,
            baseMipLevel: 0,
            levelCount: 1,
            baseArrayLayer: layers.0,
            layerCount: layers.1,
        };
        let mut dependency: VkDependencyInfo = new();
        dependency.imageMemoryBarrierCount = 1;
        dependency.pImageMemoryBarriers = &barrier;
        // SAFETY: recording into a begun command buffer; the structures outlive the call.
        unsafe { (self.vk.vkCmdPipelineBarrier2)(commands, &dependency) };
    }
}

#[derive(Clone, Copy, Default)]
struct Buffer {
    buffer: u64,
    memory: u64,
    mapped: usize,
    size: u64,
}

#[derive(Clone, Copy, Default)]
struct Image {
    image: u64,
    memory: u64,
    view: u64,
}

/// What a session was made for; a change makes a new one.
#[derive(Clone, Copy, PartialEq, Eq)]
struct Key {
    profile: u32,
    width: u32,
    height: u32,
    slots: usize,
}

/// A video session and everything sized for it.
#[derive(Default)]
struct Stream {
    session: u64,
    session_memory: Vec<u64>,
    parameters: u64,
    /// The SPS the parameters were made for.
    active_sps: u8,
    /// One layer for each reference slot.
    pictures: Image,
    /// Where pictures come out, on GPUs that do not write them into the reference slot.
    output: Option<Image>,
    bitstream: Buffer,
    readback: Buffer,
    extent: (u32, u32),
    started: bool,
}

impl Stream {
    fn destroy(&mut self, gpu: &Gpu) {
        let vk = &gpu.vk;
        // SAFETY: nothing is in flight (every submission was waited for), and each handle is null or ours.
        unsafe {
            (vk.vkDeviceWaitIdle)(gpu.device);
            (vk.vkDestroyVideoSessionParametersKHR)(gpu.device, self.parameters, null());
            (vk.vkDestroyVideoSessionKHR)(gpu.device, self.session, null());
            for &m in &self.session_memory {
                (vk.vkFreeMemory)(gpu.device, m, null());
            }
            for image in std::iter::once(self.pictures).chain(self.output) {
                (vk.vkDestroyImageView)(gpu.device, image.view, null());
                (vk.vkDestroyImage)(gpu.device, image.image, null());
                (vk.vkFreeMemory)(gpu.device, image.memory, null());
            }
            for buffer in [self.bitstream, self.readback] {
                (vk.vkDestroyBuffer)(gpu.device, buffer.buffer, null());
                (vk.vkFreeMemory)(gpu.device, buffer.memory, null());
            }
        }
        *self = Stream::default();
    }
}

fn buffer(gpu: &Gpu, profile: u32, size: u64, usage: u32, out: &mut Buffer) -> Result<()> {
    with_profile(profile, |_, list| {
        let mut info: VkBufferCreateInfo = new();
        if usage == BUFFER_DECODE_SRC {
            info.pNext = (list as *const VkVideoProfileListInfoKHR).cast();
        }
        info.size = size;
        info.usage = usage;
        // SAFETY: valid creation, allocation, binding and mapping on a live device; `out` owns what succeeds.
        unsafe {
            check((gpu.vk.vkCreateBuffer)(gpu.device, &info, null(), &mut out.buffer), "creating a buffer")?;
            let mut needs: VkMemoryRequirements = zero();
            (gpu.vk.vkGetBufferMemoryRequirements)(gpu.device, out.buffer, &mut needs);
            out.memory = match usage {
                BUFFER_DECODE_SRC => gpu.allocate(&needs, HOST_VISIBLE)?,
                _ => gpu.allocate(&needs, HOST_CACHED).or_else(|_| gpu.allocate(&needs, HOST_VISIBLE))?,
            };
            check((gpu.vk.vkBindBufferMemory)(gpu.device, out.buffer, out.memory, 0), "binding a buffer")?;
            let mut mapped = null_mut();
            check((gpu.vk.vkMapMemory)(gpu.device, out.memory, 0, size, 0, &mut mapped), "mapping a buffer")?;
            out.mapped = mapped as usize;
            out.size = size;
            Ok(())
        }
    })
}

fn image(gpu: &Gpu, profile: u32, extent: (u32, u32), layers: u32, usage: u32, out: &mut Image) -> Result<()> {
    if !gpu.takes_nv12(profile, usage) {
        return Err(unavailable("the decoder's images cannot be read back"));
    }
    let families = [gpu.decode.family, gpu.copy.family];
    with_profile(profile, |_, list| {
        let mut info: VkImageCreateInfo = new();
        info.pNext = (list as *const VkVideoProfileListInfoKHR).cast();
        // 2D
        info.imageType = 1;
        info.format = NV12;
        info.extent = VkExtent3D { width: extent.0, height: extent.1, depth: 1 };
        info.mipLevels = 1;
        info.arrayLayers = layers;
        info.samples = 1;
        info.usage = usage;
        if families[0] != families[1] {
            // concurrent
            info.sharingMode = 1;
            info.queueFamilyIndexCount = 2;
            info.pQueueFamilyIndices = families.as_ptr();
        }
        // SAFETY: valid creation, allocation and binding on a live device; `out` owns what succeeds.
        unsafe {
            check((gpu.vk.vkCreateImage)(gpu.device, &info, null(), &mut out.image), "creating an image")?;
            let mut needs: VkMemoryRequirements = zero();
            (gpu.vk.vkGetImageMemoryRequirements)(gpu.device, out.image, &mut needs);
            out.memory = gpu.allocate(&needs, DEVICE_LOCAL)?;
            check((gpu.vk.vkBindImageMemory)(gpu.device, out.image, out.memory, 0), "binding an image")?;
            let mut view: VkImageViewCreateInfo = new();
            view.image = out.image;
            view.viewType = VIEW_2D_ARRAY;
            view.format = NV12;
            view.subresourceRange = VkImageSubresourceRange {
                aspectMask: ASPECT_COLOR,
                baseMipLevel: 0,
                levelCount: 1,
                baseArrayLayer: 0,
                layerCount: layers,
            };
            check((gpu.vk.vkCreateImageView)(gpu.device, &view, null(), &mut out.view), "creating an image view")
        }
    })
}

fn create_stream(gpu: &Gpu, key: Key, max_refs: u32, level: u32, s: &mut Stream) -> Result<()> {
    let caps = gpu.capabilities(key.profile)?;
    let limits = &caps.video;
    let align = |v: u32, to: u32| v.next_multiple_of(to.max(1));
    let extent = (
        align(key.width.max(limits.minCodedExtent.width), limits.pictureAccessGranularity.width),
        align(key.height.max(limits.minCodedExtent.height), limits.pictureAccessGranularity.height),
    );
    if extent.0 > limits.maxCodedExtent.width
        || extent.1 > limits.maxCodedExtent.height
        || key.slots as u32 > limits.maxDpbSlots
        || max_refs > limits.maxActiveReferencePictures
        || level > caps.max_level
    {
        return Err(unavailable("the stream is beyond what this GPU decodes"));
    }
    s.extent = extent;
    with_profile(key.profile, |profile, _| {
        let mut info: VkVideoSessionCreateInfoKHR = new();
        info.queueFamilyIndex = gpu.decode.family;
        info.pVideoProfile = profile;
        info.pictureFormat = NV12;
        info.maxCodedExtent = VkExtent2D { width: extent.0, height: extent.1 };
        info.referencePictureFormat = NV12;
        info.maxDpbSlots = key.slots as u32;
        info.maxActiveReferencePictures = max_refs;
        info.pStdHeaderVersion = &limits.stdHeaderVersion;
        // SAFETY: the profile and the header version outlive the call.
        check(
            unsafe { (gpu.vk.vkCreateVideoSessionKHR)(gpu.device, &info, null(), &mut s.session) },
            "creating a video session",
        )
    })?;
    // SAFETY: the usual two calls, then one binding for each requirement with memory that fits it.
    unsafe {
        let mut count = 0;
        check(
            (gpu.vk.vkGetVideoSessionMemoryRequirementsKHR)(gpu.device, s.session, &mut count, null_mut()),
            "sizing the session",
        )?;
        let mut needs: Vec<VkVideoSessionMemoryRequirementsKHR> = (0..count).map(|_| new()).collect();
        check(
            (gpu.vk.vkGetVideoSessionMemoryRequirementsKHR)(gpu.device, s.session, &mut count, needs.as_mut_ptr()),
            "sizing the session",
        )?;
        let mut binds = Vec::with_capacity(needs.len());
        for need in &needs {
            let memory = gpu.allocate(&need.memoryRequirements, DEVICE_LOCAL)?;
            s.session_memory.push(memory);
            let mut bind: VkBindVideoSessionMemoryInfoKHR = new();
            bind.memoryBindIndex = need.memoryBindIndex;
            bind.memory = memory;
            bind.memorySize = need.memoryRequirements.size;
            binds.push(bind);
        }
        check(
            (gpu.vk.vkBindVideoSessionMemoryKHR)(gpu.device, s.session, binds.len() as u32, binds.as_ptr()),
            "binding the session",
        )?;
    }
    if caps.coincide {
        image(
            gpu,
            key.profile,
            extent,
            key.slots as u32,
            IMAGE_DPB | IMAGE_DECODE_DST | IMAGE_COPY_SRC,
            &mut s.pictures,
        )?;
    } else {
        image(gpu, key.profile, extent, key.slots as u32, IMAGE_DPB, &mut s.pictures)?;
        image(gpu, key.profile, extent, 1, IMAGE_DECODE_DST | IMAGE_COPY_SRC, s.output.insert(Image::default()))?;
    }
    let size = extent.0 as u64 * extent.1 as u64 * 3 / 2;
    buffer(gpu, key.profile, size, BUFFER_COPY_DST, &mut s.readback)
}

fn std_scaling(s: &Scaling) -> StdVideoH264ScalingLists {
    StdVideoH264ScalingLists {
        scaling_list_present_mask: s.present,
        use_default_scaling_matrix_mask: s.use_default,
        ScalingList4x4: s.list4,
        ScalingList8x8: s.list8,
    }
}

/// level_idc as the std headers number the levels.
fn std_level(level: u32) -> u32 {
    const LEVELS: [u32; 19] = [10, 11, 12, 13, 20, 21, 22, 30, 31, 32, 40, 41, 42, 50, 51, 52, 60, 61, 62];
    LEVELS.iter().position(|&l| l >= level).unwrap_or(LEVELS.len() - 1) as u32
}

/// Hands the driver the active sequence parameter set and the picture parameter sets that use it.
fn create_parameters(gpu: &Gpu, s: &mut Stream, sps: &Sps, sets: &Sets) -> Result<()> {
    let lists = sps.scaling.as_ref().map(std_scaling);
    let mut std: StdVideoH264SequenceParameterSet = zero();
    let flag = |on: bool, bit: u32| if on { bit } else { 0 };
    std.flags = sps.constraints
        | flag(sps.direct_8x8, H264_SPS_DIRECT_8X8_INFERENCE_FLAG)
        | H264_SPS_FRAME_MBS_ONLY_FLAG
        | flag(sps.delta_always_zero, H264_SPS_DELTA_PIC_ORDER_ALWAYS_ZERO_FLAG)
        | flag(sps.gaps_allowed, H264_SPS_GAPS_IN_FRAME_NUM_VALUE_ALLOWED_FLAG)
        | flag(sps.crop != [0; 4], H264_SPS_FRAME_CROPPING_FLAG)
        | flag(lists.is_some(), H264_SPS_SEQ_SCALING_MATRIX_PRESENT_FLAG);
    std.profile_idc = sps.profile;
    std.level_idc = std_level(sps.level);
    std.chroma_format_idc = 1;
    std.seq_parameter_set_id = sps.id;
    std.log2_max_frame_num_minus4 = (sps.log2_max_frame_num - 4) as u8;
    std.pic_order_cnt_type = sps.poc_type;
    std.offset_for_non_ref_pic = sps.offset_non_ref;
    std.offset_for_top_to_bottom_field = sps.offset_top_bottom;
    std.log2_max_pic_order_cnt_lsb_minus4 = (sps.log2_max_poc_lsb - 4) as u8;
    std.num_ref_frames_in_pic_order_cnt_cycle = sps.ref_offsets.len() as u8;
    std.max_num_ref_frames = sps.max_refs as u8;
    std.pic_width_in_mbs_minus1 = sps.width_mbs - 1;
    std.pic_height_in_map_units_minus1 = sps.height_mbs - 1;
    [
        std.frame_crop_left_offset,
        std.frame_crop_right_offset,
        std.frame_crop_top_offset,
        std.frame_crop_bottom_offset,
    ] = sps.crop;
    std.pOffsetForRefFrame = sps.ref_offsets.as_ptr();
    std.pScalingLists = lists.as_ref().map_or(null(), |l| l as *const _);

    let used: Vec<&Pps> = sets.pps.iter().filter(|p| p.sps_id == sps.id).collect();
    let picture_lists: Vec<Option<StdVideoH264ScalingLists>> =
        used.iter().map(|p| p.scaling.as_ref().map(std_scaling)).collect();
    let pictures: Vec<StdVideoH264PictureParameterSet> = used
        .iter()
        .zip(&picture_lists)
        .map(|(p, lists)| {
            let mut std: StdVideoH264PictureParameterSet = zero();
            std.flags = flag(p.transform_8x8, H264_PPS_TRANSFORM_8X8_MODE_FLAG)
                | flag(p.redundant_count, H264_PPS_REDUNDANT_PIC_CNT_PRESENT_FLAG)
                | flag(p.constrained_intra, H264_PPS_CONSTRAINED_INTRA_PRED_FLAG)
                | flag(p.deblocking_control, H264_PPS_DEBLOCKING_FILTER_CONTROL_PRESENT_FLAG)
                | flag(p.weighted_pred, H264_PPS_WEIGHTED_PRED_FLAG)
                | flag(p.bottom_field_order, H264_PPS_BOTTOM_FIELD_PIC_ORDER_IN_FRAME_PRESENT_FLAG)
                | flag(p.cabac, H264_PPS_ENTROPY_CODING_MODE_FLAG)
                | flag(lists.is_some(), H264_PPS_PIC_SCALING_MATRIX_PRESENT_FLAG);
            std.seq_parameter_set_id = p.sps_id;
            std.pic_parameter_set_id = p.id;
            std.num_ref_idx_l0_default_active_minus1 = (p.num_ref[0] - 1) as u8;
            std.num_ref_idx_l1_default_active_minus1 = (p.num_ref[1] - 1) as u8;
            std.weighted_bipred_idc = p.weighted_bipred;
            std.pic_init_qp_minus26 = p.init_qp as i8;
            std.pic_init_qs_minus26 = p.init_qs as i8;
            std.chroma_qp_index_offset = p.chroma_offset[0] as i8;
            std.second_chroma_qp_index_offset = p.chroma_offset[1] as i8;
            std.pScalingLists = lists.as_ref().map_or(null(), |l| l as *const _);
            std
        })
        .collect();

    let mut add: VkVideoDecodeH264SessionParametersAddInfoKHR = new();
    add.stdSPSCount = 1;
    add.pStdSPSs = &std;
    add.stdPPSCount = pictures.len() as u32;
    add.pStdPPSs = pictures.as_ptr();
    let mut h264: VkVideoDecodeH264SessionParametersCreateInfoKHR = new();
    h264.maxStdSPSCount = 1;
    h264.maxStdPPSCount = pictures.len() as u32;
    h264.pParametersAddInfo = &add;
    let mut info: VkVideoSessionParametersCreateInfoKHR = new();
    info.pNext = (&raw const h264).cast();
    info.videoSession = s.session;
    // SAFETY: every pointer in the chain is to a local that outlives the call; the old object is not in use.
    unsafe {
        (gpu.vk.vkDestroyVideoSessionParametersKHR)(gpu.device, std::mem::take(&mut s.parameters), null());
        check(
            (gpu.vk.vkCreateVideoSessionParametersKHR)(gpu.device, &info, null(), &mut s.parameters),
            "passing the parameter sets",
        )?;
    }
    s.active_sps = sps.id;
    Ok(())
}

/// Puts `data` in the stream's bitstream buffer, padded as the decoder wants it, and returns the padded size.
fn upload(gpu: &Gpu, stream: &mut Stream, profile: u32, caps: &Caps, mut data: Vec<u8>) -> Result<u64> {
    let alignment = caps.video.minBitstreamBufferSizeAlignment.max(1);
    let size = (data.len() as u64).next_multiple_of(alignment);
    if stream.bitstream.size < size {
        let old = std::mem::take(&mut stream.bitstream);
        // SAFETY: the last decode that read the old buffer has been waited for.
        unsafe {
            (gpu.vk.vkDestroyBuffer)(gpu.device, old.buffer, null());
            (gpu.vk.vkFreeMemory)(gpu.device, old.memory, null());
        }
        let capacity = size.max(1 << 20).next_power_of_two().next_multiple_of(alignment);
        buffer(gpu, profile, capacity, BUFFER_DECODE_SRC, &mut stream.bitstream)?;
    }
    data.resize(size as usize, 0);
    // SAFETY: the buffer is mapped, holds at least `size` bytes and is not being read.
    unsafe { std::ptr::copy_nonoverlapping(data.as_ptr(), stream.bitstream.mapped as *mut u8, data.len()) };
    Ok(size)
}

/// One coded picture: its first slice header and all its slice NAL units.
struct Coded<'a> {
    first: Slice,
    slices: Vec<&'a [u8]>,
}

struct Decoder {
    gpu: Gpu,
    stream: Stream,
    key: Option<Key>,
    sets: Sets,
    changed: bool,
    dpb: Dpb,
    started: bool,
    display: Display,
}

/// SAFETY: Vulkan handles may be used from any thread, one at a time, which `&mut self` ensures.
unsafe impl Send for Decoder {}

impl Drop for Decoder {
    fn drop(&mut self) {
        self.stream.destroy(&self.gpu);
    }
}

/// Opens the Vulkan Video decoder on the first GPU that has one.
pub(crate) fn open(codec: Codec) -> Result<Box<dyn Engine>> {
    if codec == Codec::Av1 {
        return av1::open(Gpu::new()?);
    }
    if codec == Codec::Hevc {
        return hevc::open(Gpu::new()?);
    }
    if codec == Codec::Vp9 {
        return vp9::open(Gpu::new()?);
    }
    if codec != Codec::H264 {
        return Err(unavailable("VP8 has no Vulkan Video decoder"));
    }
    Ok(Box::new(Decoder {
        gpu: Gpu::new()?,
        stream: Stream::default(),
        key: None,
        sets: Sets::default(),
        changed: false,
        dpb: Dpb::default(),
        started: false,
        display: Display::default(),
    }))
}

impl Decoder {
    fn picture(&mut self, coded: Coded, pts: i64) -> Result<()> {
        let first = &coded.first;
        // Decoding can only begin at a picture that needs no earlier one.
        if !self.started && !first.idr && !first.intra {
            return Ok(());
        }
        self.started = true;
        let sps =
            self.sets.sps.iter().find(|s| s.id == first.sps_id).cloned().ok_or_else(|| unavailable("a missing SPS"))?;
        if first.idr {
            self.display.show(0);
        }
        // Constrained baseline streams decode as main, which GPUs offer; true baseline features (FMO) are refused.
        let profile = if sps.profile == 66 { 77 } else { sps.profile };
        let key = Key {
            profile,
            width: sps.width_mbs * 16,
            height: sps.height_mbs * 16,
            slots: sps.max_refs.max(1) as usize + 1,
        };
        if self.key != Some(key) {
            self.display.show(0);
            self.stream.destroy(&self.gpu);
            self.key = None;
            self.dpb = Dpb::default();
            create_stream(&self.gpu, key, sps.max_refs.max(1), std_level(sps.level), &mut self.stream)?;
            self.key = Some(key);
            self.changed = true;
        }
        if self.changed || self.stream.active_sps != sps.id {
            create_parameters(&self.gpu, &mut self.stream, &sps, &self.sets)?;
            self.changed = false;
        }
        let order = self.dpb.order(&sps, first);
        let slot = self.dpb.free_slot(key.slots).ok_or_else(|| unavailable("no free reference slot"))?;
        self.decode(key, &coded, order, slot)?;
        let frame = self.read(&sps, slot)?;
        let reset = self.dpb.mark(&sps, first, order, slot);
        let mut count = order.poc[0].min(order.poc[1]);
        if reset {
            self.display.show(0);
            count = 0;
        }
        self.display.push(count, pts, frame, sps.reorder);
        Ok(())
    }

    /// Puts the slices in the bitstream buffer and has the video engine decode them into `slot`.
    fn decode(&mut self, key: Key, coded: &Coded, order: Order, slot: usize) -> Result<()> {
        let caps = self.gpu.capabilities(key.profile)?;
        let mut data = Vec::new();
        let mut offsets = Vec::with_capacity(coded.slices.len());
        for slice in &coded.slices {
            offsets.push(u32::try_from(data.len()).map_err(|_| unavailable("a picture is too large"))?);
            data.extend_from_slice(&[0, 0, 1]);
            data.extend_from_slice(slice);
        }
        let size = upload(&self.gpu, &mut self.stream, key.profile, &caps, data)?;

        let stream = &self.stream;
        let resource = |view: u64, layer: usize| {
            let mut r: VkVideoPictureResourceInfoKHR = new();
            r.codedExtent = VkExtent2D { width: stream.extent.0, height: stream.extent.1 };
            r.baseArrayLayer = layer as u32;
            r.imageViewBinding = view;
            r
        };
        let first = &coded.first;
        // The references, then the picture being decoded. Each list is complete before pointers into it are taken.
        let slots: Vec<usize> = self.dpb.refs.iter().map(|r| r.slot).chain([slot]).collect();
        let infos: Vec<StdVideoDecodeH264ReferenceInfo> = self
            .dpb
            .refs
            .iter()
            .map(|r| StdVideoDecodeH264ReferenceInfo {
                flags: if r.long_term.is_some() { DECODE_H264_REFERENCE_INFO_USED_FOR_LONG_TERM_REFERENCE } else { 0 },
                FrameNum: r.long_term.unwrap_or(r.frame_num) as u16,
                reserved: 0,
                PicOrderCnt: r.poc,
            })
            .chain([StdVideoDecodeH264ReferenceInfo {
                flags: 0,
                FrameNum: first.frame_num as u16,
                reserved: 0,
                PicOrderCnt: order.poc,
            }])
            .collect();
        let dpb_infos: Vec<VkVideoDecodeH264DpbSlotInfoKHR> = infos
            .iter()
            .map(|info| {
                let mut d: VkVideoDecodeH264DpbSlotInfoKHR = new();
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
        let setup = references[slots.len() - 1];
        let count = slots.len() - 1;
        // While coding begins, the new picture's resource is bound but belongs to no slot yet.
        references[count].slotIndex = -1;

        let mut begin: VkVideoBeginCodingInfoKHR = new();
        begin.videoSession = stream.session;
        begin.videoSessionParameters = stream.parameters;
        begin.referenceSlotCount = references.len() as u32;
        begin.pReferenceSlots = references.as_ptr();

        let flags = if first.idr { DECODE_H264_PICTURE_INFO_IDRPICFLAG } else { 0 }
            | if coded.first.intra { DECODE_H264_PICTURE_INFO_IS_INTRA } else { 0 }
            | if first.reference { DECODE_H264_PICTURE_INFO_IS_REFERENCE } else { 0 };
        let std = StdVideoDecodeH264PictureInfo {
            flags,
            seq_parameter_set_id: first.sps_id,
            pic_parameter_set_id: first.pps_id,
            reserved1: 0,
            reserved2: 0,
            frame_num: first.frame_num as u16,
            idr_pic_id: first.idr_pic_id as u16,
            PicOrderCnt: order.poc,
        };
        let mut picture: VkVideoDecodeH264PictureInfoKHR = new();
        picture.pStdPictureInfo = &std;
        picture.sliceCount = offsets.len() as u32;
        picture.pSliceOffsets = offsets.as_ptr();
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

    /// Copies the picture just decoded into `slot` out of the GPU.
    fn read(&self, sps: &Sps, slot: usize) -> Result<VideoFrame> {
        read_picture(&self.gpu, &self.stream, slot, sps.visible())
    }
}

/// Copies the picture in `slot` out of the GPU and crops it to `visible` (left, top, width, height).
fn read_picture(gpu: &Gpu, stream: &Stream, slot: usize, visible: (usize, usize, usize, usize)) -> Result<VideoFrame> {
    let (image, layer, layout) = match &stream.output {
        Some(output) => (output.image, 0, LAYOUT_DECODE_DST),
        None => (stream.pictures.image, slot as u32, LAYOUT_DPB),
    };
    let (width, height) = stream.extent;
    let luma = width as u64 * height as u64;
    let regions = [0, 1].map(|plane| VkBufferImageCopy {
        bufferOffset: if plane == 0 { 0 } else { luma },
        bufferRowLength: 0,
        bufferImageHeight: 0,
        imageSubresource: VkImageSubresourceLayers {
            aspectMask: ASPECT_PLANE[plane],
            mipLevel: 0,
            baseArrayLayer: layer,
            layerCount: 1,
        },
        imageOffset: VkOffset3D { x: 0, y: 0, z: 0 },
        imageExtent: VkExtent3D { width: width >> plane, height: height >> plane, depth: 1 },
    });
    gpu.run(&gpu.copy, |commands| {
        gpu.barrier(commands, image, (layer, 1), layout, LAYOUT_COPY_SRC);
        // SAFETY: the image is in the copy-source layout and the buffer holds both planes.
        unsafe {
            (gpu.vk.vkCmdCopyImageToBuffer)(
                commands,
                image,
                LAYOUT_COPY_SRC,
                stream.readback.buffer,
                2,
                regions.as_ptr(),
            )
        };
        gpu.barrier(commands, image, (layer, 1), LAYOUT_COPY_SRC, layout);
    })?;
    // SAFETY: the buffer is mapped, coherent, `size` bytes long, and the copy has finished.
    let data =
        unsafe { std::slice::from_raw_parts(stream.readback.mapped as *const u8, stream.readback.size as usize) };
    nv12_to_planar(data, (width as usize, height as usize), visible)
}

impl Engine for Decoder {
    fn name(&self) -> &'static str {
        "Vulkan Video"
    }

    /// `data` holds whole pictures: one for a packet of a container, any number for a raw stream.
    fn send(&mut self, data: &[u8], pts: i64) -> Result<()> {
        let mut coded: Option<Coded> = None;
        for nal in crate::h264dec::split_annexb(data) {
            let Some(&header) = nal.first() else { continue };
            match header & 0x1f {
                1 | 5 => {
                    let slice = Slice::parse(nal, &self.sets)?;
                    match &mut coded {
                        Some(c) if slice.first_mb != 0 => c.slices.push(nal),
                        _ => {
                            if let Some(done) = coded.replace(Coded { first: slice, slices: vec![nal] }) {
                                self.picture(done, pts)?;
                            }
                        }
                    }
                }
                2..=4 => return Err(unavailable("data partitioning")),
                kind @ (7 | 8) => {
                    if let Some(done) = coded.take() {
                        self.picture(done, pts)?;
                    }
                    if kind == 7 {
                        self.sets.add_sps(Sps::parse(&nal[1..])?);
                    } else {
                        self.sets.add_pps(Pps::parse(&nal[1..])?);
                    }
                    self.changed = true;
                }
                _ => {}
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
