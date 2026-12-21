//! Hardware video encoding on NVIDIA GPUs (NVENC) through the driver's own libraries, loaded at run time. The ABI
//! follows the MIT-licensed nv-codec-headers (NVENCAPI 13.1). The structures are large and mostly reserved space, so
//! each is a zeroed block filled at the offsets a C compiler gives for that header.
//!
//! Current limit: one frame in flight, from host memory, without B frames or lookahead; add a ring of buffers and device
//! frames when throughput or bits per quality call for them.

use std::collections::VecDeque;
use std::ffi::{c_int, c_uint, c_void};
use std::ptr::{null_mut, read_unaligned};

use libloading::Library;

use crate::core::{MediaError, PixelFormat, Result, VideoFrame};
use crate::hw::{EncodeOptions, Encoded, Encoder};
use crate::videodec::Codec;

type Handle = *mut c_void;

#[repr(C)]
#[derive(Clone, Copy)]
struct Guid(u32, u16, u16, [u8; 8]);

const H264: Guid = Guid(0x6bc82762, 0x4e63, 0x4ca4, [0xaa, 0x85, 0x1e, 0x50, 0xf3, 0x21, 0xf6, 0xbf]);
const HEVC: Guid = Guid(0x790cdc88, 0x4522, 0x4d7b, [0x94, 0x25, 0xbd, 0xa9, 0x97, 0x5f, 0x76, 0x03]);
const AV1: Guid = Guid(0x0a352289, 0x0aa7, 0x4759, [0x86, 0x2d, 0x5d, 0x15, 0xcd, 0x16, 0xd2, 0x54]);
const PRESET_P4: Guid = Guid(0x90a7b826, 0xdf06, 0x4862, [0xb9, 0xd2, 0xcd, 0x6d, 0x73, 0xa0, 0x86, 0x81]);

const API_VERSION: u32 = 0x0100_000d;
/// 13.1 as `NvEncodeAPIGetMaxSupportedVersion` writes it.
const NEEDED: u32 = 13 << 4 | 1;
const LOW_LATENCY: u32 = 2;
const CBR: u32 = 2;
const NV12: u32 = 1;
const FRAME: u32 = 1;
const END_OF_STREAM: u32 = 8;
const IDR: u32 = 3;
const DEVICE_CUDA: u32 = 1;
const CONFIG_SIZE: usize = 3584;
const CONFIG_VERSION: u32 = 0xf109_000d;

/// A driver structure: zeroed, eight-byte aligned, its version first.
struct Block(Vec<u64>);

impl Block {
    fn new(size: usize, version: u32) -> Block {
        let mut block = Block(vec![0; size / 8]);
        block.put(0, version);
        block
    }

    fn bytes(&mut self) -> &mut [u8] {
        // SAFETY: the same memory, viewed as bytes.
        unsafe { std::slice::from_raw_parts_mut(self.0.as_mut_ptr().cast(), self.0.len() * 8) }
    }

    fn put(&mut self, at: usize, value: u32) {
        self.bytes()[at..at + 4].copy_from_slice(&value.to_ne_bytes());
    }

    fn put64(&mut self, at: usize, value: u64) {
        self.bytes()[at..at + 8].copy_from_slice(&value.to_ne_bytes());
    }

    fn put_pointer(&mut self, at: usize, value: *const c_void) {
        self.put64(at, value as u64);
    }

    fn put_guid(&mut self, at: usize, g: Guid) {
        self.put(at, g.0);
        self.bytes()[at + 4..at + 6].copy_from_slice(&g.1.to_ne_bytes());
        self.bytes()[at + 6..at + 8].copy_from_slice(&g.2.to_ne_bytes());
        self.bytes()[at + 8..at + 16].copy_from_slice(&g.3);
    }

    fn get<T: Copy>(&mut self, at: usize) -> T {
        let bytes = &self.bytes()[at..at + size_of::<T>()];
        // SAFETY: in bounds, and read only as integers and raw pointers, for which any bits are valid.
        unsafe { read_unaligned(bytes.as_ptr().cast()) }
    }

    fn pointer(&mut self) -> *mut c_void {
        self.0.as_mut_ptr().cast()
    }
}

fn unavailable(s: impl std::fmt::Display) -> MediaError {
    MediaError::UnsupportedCodec(format!("NVENC: {s}"))
}

fn check(status: c_int, what: &str) -> Result<()> {
    if status == 0 { Ok(()) } else { Err(MediaError::Codec(format!("NVENC: {what} failed with status {status}"))) }
}

/// Safety:
/// `name` is a symbol of `library` with the signature `T`.
unsafe fn symbol<T: Copy>(library: &Library, name: &str) -> Result<T> {
    // SAFETY: the caller's.
    unsafe { library.get::<T>(name.as_bytes()).map(|s| *s).map_err(|e| unavailable(format!("{name}: {e}"))) }
}

type Context = unsafe extern "system" fn(Handle) -> c_int;
type Pop = unsafe extern "system" fn(*mut Handle) -> c_int;
type OnBlock = unsafe extern "system" fn(Handle, *mut c_void) -> c_int;
type OnHandle = unsafe extern "system" fn(Handle, Handle) -> c_int;
type Destroy = unsafe extern "system" fn(Handle) -> c_int;
type OpenSession = unsafe extern "system" fn(*mut c_void, *mut Handle) -> c_int;
type Preset = unsafe extern "system" fn(Handle, Guid, Guid, c_uint, *mut c_void) -> c_int;

struct Api {
    context_destroy: Context,
    context_push: Context,
    context_pop: Pop,
    initialize: OnBlock,
    create_input: OnBlock,
    destroy_input: OnHandle,
    create_output: OnBlock,
    destroy_output: OnHandle,
    encode: OnBlock,
    lock_output: OnBlock,
    unlock_output: OnHandle,
    lock_input: OnBlock,
    unlock_input: OnHandle,
    destroy: Destroy,
    open_session: OpenSession,
    preset: Preset,
    /// The function pointers above stay valid while these are loaded.
    _libraries: [Library; 2],
}

/// Loads the driver and makes a CUDA context on the first GPU, left current on this thread.
fn load() -> Result<(Api, Handle)> {
    let names =
        if cfg!(windows) { ["nvcuda.dll", "nvEncodeAPI64.dll"] } else { ["libcuda.so.1", "libnvidia-encode.so.1"] };
    // SAFETY: these are the NVIDIA driver's libraries; each symbol and each entry of the function list is given its
    // documented signature, at the offset the header's layout puts it.
    unsafe {
        let cuda = Library::new(names[0]).map_err(|e| unavailable(format!("{}: {e}", names[0])))?;
        let nvenc = Library::new(names[1]).map_err(|e| unavailable(format!("{}: {e}", names[1])))?;
        let supported: unsafe extern "system" fn(*mut u32) -> c_int =
            symbol(&nvenc, "NvEncodeAPIGetMaxSupportedVersion\0")?;
        let create_instance: unsafe extern "system" fn(*mut c_void) -> c_int =
            symbol(&nvenc, "NvEncodeAPICreateInstance\0")?;
        let mut version = 0;
        check(supported(&mut version), "asking for the driver's version")?;
        if version < NEEDED {
            return Err(unavailable("the driver is older than NVENCAPI 13.1"));
        }
        let mut list = Block::new(2552, 0x7102_000d);
        check(create_instance(list.pointer()), "loading the function list")?;
        macro_rules! entry {
            ($at:literal) => {{
                let address: usize = list.get($at);
                if address == 0 {
                    return Err(unavailable("the driver left a function out"));
                }
                #[allow(clippy::missing_transmute_annotations)]
                std::mem::transmute::<usize, _>(address)
            }};
        }
        let init: unsafe extern "system" fn(c_uint) -> c_int = symbol(&cuda, "cuInit\0")?;
        let device_get: unsafe extern "system" fn(*mut c_int, c_int) -> c_int = symbol(&cuda, "cuDeviceGet\0")?;
        let context_create: unsafe extern "system" fn(*mut Handle, c_uint, c_int) -> c_int =
            symbol(&cuda, "cuCtxCreate_v2\0")?;
        let api = Api {
            context_destroy: symbol(&cuda, "cuCtxDestroy_v2\0")?,
            context_push: symbol(&cuda, "cuCtxPushCurrent_v2\0")?,
            context_pop: symbol(&cuda, "cuCtxPopCurrent_v2\0")?,
            initialize: entry!(96),
            create_input: entry!(104),
            destroy_input: entry!(112),
            create_output: entry!(120),
            destroy_output: entry!(128),
            encode: entry!(136),
            lock_output: entry!(144),
            unlock_output: entry!(152),
            lock_input: entry!(160),
            unlock_input: entry!(168),
            destroy: entry!(224),
            open_session: entry!(240),
            preset: entry!(320),
            _libraries: [cuda, nvenc],
        };
        check(init(0), "starting CUDA")?;
        let mut device = 0;
        check(device_get(&mut device, 0), "finding a GPU")?;
        let mut context = null_mut();
        check(context_create(&mut context, 0, device), "creating a context")?;
        Ok((api, context))
    }
}

struct Nvenc {
    api: Api,
    context: Handle,
    session: Handle,
    input: Handle,
    output: Handle,
    size: (usize, usize),
    count: u32,
    packets: VecDeque<Encoded>,
}

/// SAFETY: the session is used only through `&mut self`, and its CUDA context is made current on whichever thread calls.
unsafe impl Send for Nvenc {}

impl Drop for Nvenc {
    fn drop(&mut self) {
        // SAFETY: each handle is destroyed once, the context that owns them being current and destroyed last.
        unsafe {
            (self.api.context_push)(self.context);
            if !self.input.is_null() {
                (self.api.destroy_input)(self.session, self.input);
            }
            if !self.output.is_null() {
                (self.api.destroy_output)(self.session, self.output);
            }
            if !self.session.is_null() {
                (self.api.destroy)(self.session);
            }
            let mut popped = null_mut();
            (self.api.context_pop)(&mut popped);
            (self.api.context_destroy)(self.context);
        }
    }
}

pub(crate) fn open_encoder(options: &EncodeOptions) -> Result<Box<dyn Encoder>> {
    let codec = match options.codec {
        Codec::H264 => H264,
        Codec::Hevc => HEVC,
        Codec::Av1 | Codec::Mjpeg => AV1,
        _ => return Err(unavailable("encodes H.264, HEVC and AV1 only")),
    };
    let (api, context) = load()?;
    let mut encoder = Nvenc {
        api,
        context,
        session: null_mut(),
        input: null_mut(),
        output: null_mut(),
        size: (options.width as usize, options.height as usize),
        count: 0,
        packets: VecDeque::new(),
    };
    let result = encoder.start(codec, options);
    let mut popped = null_mut();
    // SAFETY: `load` left the context current.
    unsafe { (encoder.api.context_pop)(&mut popped) };
    result?;
    Ok(Box::new(encoder))
}

impl Nvenc {
    /// Opens and configures the session; the context is current.
    fn start(&mut self, codec: Guid, o: &EncodeOptions) -> Result<()> {
        let mut open = Block::new(1552, 0x7101_000d);
        open.put(4, DEVICE_CUDA);
        open.put_pointer(8, self.context);
        open.put(24, API_VERSION);
        // SAFETY (for the calls below): each block has the size, version and field offsets of the structure its call
        // takes; `Drop` releases whatever was made before a failure.
        check(unsafe { (self.api.open_session)(open.pointer(), &mut self.session) }, "opening a session")?;

        let mut preset = Block::new(5128, 0xf105_000d);
        preset.put(8, CONFIG_VERSION);
        check(
            unsafe { (self.api.preset)(self.session, codec, PRESET_P4, LOW_LATENCY, preset.pointer()) },
            "reading the preset (is the codec supported by this GPU?)",
        )?;
        let mut config = Block::new(CONFIG_SIZE, CONFIG_VERSION);
        config.bytes().copy_from_slice(&preset.bytes()[8..8 + CONFIG_SIZE]);
        // A key frame every two seconds, and no B frames.
        let gop = (2 * u64::from(o.fps.0) / u64::from(o.fps.1)).clamp(1, u64::from(u32::MAX)) as u32;
        config.put(20, gop);
        config.put(24, 1);
        config.put(44, CBR);
        config.put(60, o.bitrate);
        config.put(64, o.bitrate);
        // The driver's own buffer sizes for the new bit rate, and no lookahead.
        config.put(68, 0);
        config.put(72, 0);
        config.bytes()[76] &= !0x20;
        /// Parameter sets (the sequence header for AV1) in front of every key frame, and where the codec's IDR period is.
        const CODEC: usize = 168;
        let (flags, mask, period) = match o.codec {
            Codec::H264 => (1, 0x10, 8),
            Codec::Hevc => (16, 0x80, 20),
            _ => (16, 0x20, 20),
        };
        config.bytes()[CODEC + flags] |= mask;
        config.put(CODEC + period, gop);

        let mut init = Block::new(1800, 0xf107_000d);
        init.put_guid(4, codec);
        init.put_guid(20, PRESET_P4);
        for (at, value) in [
            (36, o.width),
            (40, o.height),
            (44, o.width),
            (48, o.height),
            (52, o.fps.0),
            (56, o.fps.1),
            (64, 1),
            (96, o.width),
            (100, o.height),
            (136, LOW_LATENCY),
        ] {
            init.put(at, value);
        }
        init.put_pointer(88, config.pointer());
        check(unsafe { (self.api.initialize)(self.session, init.pointer()) }, "starting the encoder")?;

        let mut input = Block::new(776, 0x7102_000d);
        input.put(4, o.width);
        input.put(8, o.height);
        input.put(16, NV12);
        check(unsafe { (self.api.create_input)(self.session, input.pointer()) }, "creating an input buffer")?;
        self.input = input.get::<usize>(24) as Handle;
        let mut output = Block::new(776, 0x7101_000d);
        check(unsafe { (self.api.create_output)(self.session, output.pointer()) }, "creating an output buffer")?;
        self.output = output.get::<usize>(16) as Handle;
        Ok(())
    }

    fn within<T>(&mut self, work: impl FnOnce(&mut Self) -> Result<T>) -> Result<T> {
        // SAFETY: a live context, popped again below.
        check(unsafe { (self.api.context_push)(self.context) }, "entering the context")?;
        let result = work(self);
        let mut popped = null_mut();
        // SAFETY: pops the context pushed above.
        unsafe { (self.api.context_pop)(&mut popped) };
        result
    }

    /// Writes the frame into the input buffer as NV12 and returns the buffer's pitch.
    fn upload(&mut self, y: &[u8], u: &[u8], v: &[u8]) -> Result<u32> {
        let (w, h) = self.size;
        let mut lock = Block::new(1544, 0x7101_000d);
        lock.put_pointer(8, self.input);
        // SAFETY: as in `start`.
        check(unsafe { (self.api.lock_input)(self.session, lock.pointer()) }, "locking the input buffer")?;
        let data = lock.get::<usize>(16) as *mut u8;
        let pitch: u32 = lock.get(24);
        let stride = pitch as usize;
        let usable = !data.is_null() && stride >= w;
        if usable {
            // SAFETY: a locked NV12 buffer is `pitch` wide: the luma rows, then half as many interleaved chroma rows.
            let buffer = unsafe { std::slice::from_raw_parts_mut(data, stride * (h + h / 2)) };
            let (luma, chroma) = buffer.split_at_mut(stride * h);
            for (to, from) in luma.chunks_exact_mut(stride).zip(y.chunks_exact(w)) {
                to[..w].copy_from_slice(from);
            }
            for ((to, u), v) in chroma.chunks_exact_mut(stride).zip(u.chunks_exact(w / 2)).zip(v.chunks_exact(w / 2)) {
                for ((pair, &u), &v) in to.as_chunks_mut::<2>().0.iter_mut().zip(u).zip(v) {
                    pair.copy_from_slice(&[u, v]);
                }
            }
        }
        // SAFETY: locked just above.
        check(unsafe { (self.api.unlock_input)(self.session, self.input) }, "unlocking the input buffer")?;
        if usable {
            Ok(pitch)
        } else {
            Err(MediaError::Codec("NVENC: the input buffer is narrower than the picture".into()))
        }
    }

    /// Reads the packet of the frame just encoded.
    fn take(&mut self) -> Result<()> {
        let mut lock = Block::new(1544, 0xf102_000d);
        lock.put_pointer(8, self.output);
        // SAFETY: as in `start`; this waits until the packet is ready.
        check(unsafe { (self.api.lock_output)(self.session, lock.pointer()) }, "locking a packet")?;
        let size: u32 = lock.get(36);
        let pts: i64 = lock.get(40);
        let data = lock.get::<usize>(56) as *const u8;
        let kind: u32 = lock.get(64);
        // SAFETY: a locked bitstream holds `size` bytes.
        let bytes = (!data.is_null()).then(|| unsafe { std::slice::from_raw_parts(data, size as usize) }.to_vec());
        // SAFETY: locked just above.
        check(unsafe { (self.api.unlock_output)(self.session, self.output) }, "unlocking a packet")?;
        let data = bytes.ok_or_else(|| MediaError::Codec("NVENC: the encoder returned no packet".into()))?;
        self.packets.push_back(Encoded { data, pts, key_frame: kind == IDR });
        Ok(())
    }
}

impl Encoder for Nvenc {
    fn name(&self) -> &'static str {
        "NVENC"
    }

    fn send(&mut self, frame: &VideoFrame, pts: i64) -> Result<()> {
        let (w, h) = self.size;
        let (luma, chroma) = (w * h, w * h / 4);
        if frame.format != PixelFormat::Yuv420P
            || (frame.width as usize, frame.height as usize) != self.size
            || frame.data.len() < luma + 2 * chroma
        {
            return Err(MediaError::Codec(
                "NVENC: the frame is not the planar 4:2:0 size the encoder was made for".into(),
            ));
        }
        let (y, rest) = frame.data.split_at(luma);
        let (u, v) = rest[..2 * chroma].split_at(chroma);
        self.within(|s| {
            let pitch = s.upload(y, u, v)?;
            let mut picture = Block::new(3360, 0xf107_000d);
            // Both sides are at most 8192.
            for (at, value) in [(4, w as u32), (8, h as u32), (12, pitch), (20, s.count), (64, NV12), (68, FRAME)] {
                picture.put(at, value);
            }
            picture.put64(24, pts as u64);
            picture.put_pointer(40, s.input);
            picture.put_pointer(48, s.output);
            // SAFETY: as in `start`. Without B frames or lookahead every frame gives its packet at once.
            check(unsafe { (s.api.encode)(s.session, picture.pointer()) }, "encoding")?;
            s.count = s.count.wrapping_add(1);
            s.take()
        })
    }

    fn flush(&mut self) -> Result<()> {
        // Nothing waits inside, so this only tells the driver the stream is over.
        self.within(|s| {
            let mut picture = Block::new(3360, 0xf107_000d);
            picture.put(16, END_OF_STREAM);
            // SAFETY: as in `start`.
            check(unsafe { (s.api.encode)(s.session, picture.pointer()) }, "ending the stream")
        })
    }

    fn receive(&mut self) -> Option<Encoded> {
        self.packets.pop_front()
    }
}
