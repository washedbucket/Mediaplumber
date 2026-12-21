//! Hardware video decoding on NVIDIA GPUs (NVDEC) through the driver's own libraries, loaded at run time. The driver
//! parses the bitstream and the fixed-function engine decodes it; only the finished pictures are copied back. The ABI
//! follows the MIT-licensed nv-codec-headers (NVDECAPI 13.1).
//!
//! Current limit: 8-bit 4:2:0 only, and every picture is copied to host memory; add P016 output and hand device frames on
//! when a caller can use them.

use std::collections::VecDeque;
use std::ffi::{c_int, c_uint, c_ulong, c_void};
use std::ptr::{null, null_mut};

use libloading::Library;

use crate::core::{MediaError, PixelFormat, Result, VideoFrame};
use crate::hw::Engine;
use crate::videodec::Codec;

type Handle = *mut c_void;

#[repr(C)]
struct ParserParams {
    codec: c_uint,
    max_decode_surfaces: c_uint,
    clock_rate: c_uint,
    error_threshold: c_uint,
    max_display_delay: c_uint,
    bits: c_uint,
    reserved1: [c_uint; 4],
    user: *mut c_void,
    sequence: unsafe extern "system" fn(*mut c_void, *const Format) -> c_int,
    decode: unsafe extern "system" fn(*mut c_void, *mut c_void) -> c_int,
    display: unsafe extern "system" fn(*mut c_void, *const DisplayInfo) -> c_int,
    operating_point: *const c_void,
    sei: *const c_void,
    reserved2: [*mut c_void; 5],
    ext: *mut c_void,
}

#[repr(C)]
struct Packet {
    flags: c_ulong,
    size: c_ulong,
    payload: *const u8,
    timestamp: i64,
}

#[repr(C)]
struct DisplayInfo {
    index: c_int,
    progressive: c_int,
    top_field_first: c_int,
    repeat_first_field: c_int,
    timestamp: i64,
}

/// The leading fields of CUVIDEOFORMAT; the parser owns the rest and only these are read.
#[repr(C)]
struct Format {
    codec: c_uint,
    frame_rate: [c_uint; 2],
    progressive: u8,
    luma_depth_minus8: u8,
    chroma_depth_minus8: u8,
    min_surfaces: u8,
    coded_width: c_uint,
    coded_height: c_uint,
    display: [c_int; 4],
    chroma_format: c_uint,
}

#[repr(C)]
struct CreateInfo {
    width: c_ulong,
    height: c_ulong,
    decode_surfaces: c_ulong,
    codec: c_uint,
    chroma_format: c_uint,
    creation_flags: c_ulong,
    depth_minus8: c_ulong,
    intra_only: c_ulong,
    max_width: c_ulong,
    max_height: c_ulong,
    reserved1: c_ulong,
    display: [i16; 4],
    output_format: c_uint,
    deinterlace: c_uint,
    target_width: c_ulong,
    target_height: c_ulong,
    output_surfaces: c_ulong,
    lock: Handle,
    target_rect: [i16; 4],
    histogram: c_ulong,
    features: c_ulong,
    reserved2: [c_ulong; 3],
}

#[repr(C)]
struct ProcParams {
    progressive: c_int,
    second_field: c_int,
    top_field_first: c_int,
    unpaired_field: c_int,
    reserved_flags: c_uint,
    reserved_zero: c_uint,
    raw_input: u64,
    raw_input_pitch: c_uint,
    raw_input_format: c_uint,
    raw_output: u64,
    raw_output_pitch: c_uint,
    reserved1: c_uint,
    stream: Handle,
    reserved: [c_uint; 46],
    histogram: *mut u64,
    ext: *mut c_void,
}

const _: () = assert!(std::mem::size_of::<ParserParams>() == 136 && std::mem::size_of::<ProcParams>() == 264);

const END_OF_STREAM: c_ulong = 0x01;
const TIMESTAMP: c_ulong = 0x02;
const PREFER_CUVID: c_ulong = 0x04;
const CHROMA_420: c_uint = 1;
const NV12: c_uint = 0;

macro_rules! api {
    ($($field:ident: $symbol:literal fn($($arg:ty),*);)*) => {
        struct Api {
            $($field: unsafe extern "system" fn($($arg),*) -> c_int,)*
            /// The function pointers above stay valid while these are loaded.
            _libraries: [Library; 2],
        }

        impl Api {
            fn load() -> Result<Api> {
                let names = if cfg!(windows) { ["nvcuda.dll", "nvcuvid.dll"] } else { ["libcuda.so.1", "libnvcuvid.so.1"] };
                // SAFETY: these are the NVIDIA driver's libraries, and each symbol is given its documented signature.
                unsafe {
                    let cuda = Library::new(names[0]).map_err(|e| unavailable(format!("{}: {e}", names[0])))?;
                    let cuvid = Library::new(names[1]).map_err(|e| unavailable(format!("{}: {e}", names[1])))?;
                    $(let $field = *cuda
                        .get::<unsafe extern "system" fn($($arg),*) -> c_int>(concat!($symbol, "\0").as_bytes())
                        .or_else(|_| cuvid.get(concat!($symbol, "\0").as_bytes()))
                        .map_err(|e| unavailable(format!("{}: {e}", $symbol)))?;)*
                    Ok(Api { $($field,)* _libraries: [cuda, cuvid] })
                }
            }
        }
    };
}

api! {
    init: "cuInit" fn(c_uint);
    device: "cuDeviceGet" fn(*mut c_int, c_int);
    context_create: "cuCtxCreate_v2" fn(*mut Handle, c_uint, c_int);
    context_destroy: "cuCtxDestroy_v2" fn(Handle);
    context_push: "cuCtxPushCurrent_v2" fn(Handle);
    context_pop: "cuCtxPopCurrent_v2" fn(*mut Handle);
    copy_to_host: "cuMemcpyDtoH_v2" fn(*mut c_void, u64, usize);
    parser_create: "cuvidCreateVideoParser" fn(*mut Handle, *mut ParserParams);
    parse: "cuvidParseVideoData" fn(Handle, *mut Packet);
    parser_destroy: "cuvidDestroyVideoParser" fn(Handle);
    decoder_create: "cuvidCreateDecoder" fn(*mut Handle, *mut CreateInfo);
    decode_picture: "cuvidDecodePicture" fn(Handle, *mut c_void);
    map: "cuvidMapVideoFrame64" fn(Handle, c_int, *mut u64, *mut c_uint, *mut ProcParams);
    unmap: "cuvidUnmapVideoFrame64" fn(Handle, u64);
    decoder_destroy: "cuvidDestroyDecoder" fn(Handle);
}

fn unavailable(s: impl std::fmt::Display) -> MediaError {
    MediaError::UnsupportedCodec(format!("NVDEC: {s}"))
}

fn check(code: c_int, what: &str) -> Result<()> {
    if code == 0 { Ok(()) } else { Err(MediaError::Codec(format!("NVDEC: {what} failed with code {code}"))) }
}

struct Session {
    api: Api,
    context: Handle,
    parser: Handle,
    decoder: Handle,
    /// The visible size, and the even size of the decoder's output surfaces.
    size: (usize, usize),
    surface: (usize, usize),
    frames: VecDeque<(VideoFrame, i64)>,
    staging: Vec<u8>,
    /// The first error inside a callback; the parser only reports that one failed.
    error: Option<MediaError>,
}

impl Drop for Session {
    fn drop(&mut self) {
        // SAFETY: each handle is destroyed once, while the context that owns it is still current.
        unsafe {
            if !self.parser.is_null() {
                (self.api.parser_destroy)(self.parser);
            }
            if !self.decoder.is_null() {
                (self.api.decoder_destroy)(self.decoder);
            }
            if !self.context.is_null() {
                (self.api.context_destroy)(self.context);
            }
        }
    }
}

impl Session {
    /// A new sequence: (re)creates the decoder and returns how many surfaces the parser should use.
    fn start(&mut self, f: &Format) -> Result<c_int> {
        if f.chroma_format != CHROMA_420 || f.luma_depth_minus8 != 0 || f.chroma_depth_minus8 != 0 {
            return Err(unavailable("only 8-bit 4:2:0 video is read back"));
        }
        let [left, top, right, bottom] = f.display;
        if left < 0
            || top < 0
            || right <= left
            || bottom <= top
            || right > i16::MAX as c_int
            || bottom > i16::MAX as c_int
        {
            return Err(unavailable("the stream has no usable display area"));
        }
        let (width, height) = ((right - left) as usize, (bottom - top) as usize);
        let surface = (width.next_multiple_of(2), height.next_multiple_of(2));
        let surfaces = (f.min_surfaces as c_int + 4).min(32);
        let mut info = CreateInfo {
            width: f.coded_width as c_ulong,
            height: f.coded_height as c_ulong,
            decode_surfaces: surfaces as c_ulong,
            codec: f.codec,
            chroma_format: f.chroma_format,
            creation_flags: PREFER_CUVID,
            depth_minus8: 0,
            intra_only: 0,
            max_width: f.coded_width as c_ulong,
            max_height: f.coded_height as c_ulong,
            reserved1: 0,
            display: [left as i16, top as i16, right as i16, bottom as i16],
            output_format: NV12,
            deinterlace: if f.progressive != 0 { 0 } else { 2 },
            target_width: surface.0 as c_ulong,
            target_height: surface.1 as c_ulong,
            output_surfaces: 2,
            lock: null_mut(),
            target_rect: [0; 4],
            histogram: 0,
            features: 0,
            reserved2: [0; 3],
        };
        // SAFETY: the old decoder is not used again, and `info` is fully initialised.
        unsafe {
            if !self.decoder.is_null() {
                (self.api.decoder_destroy)(std::mem::replace(&mut self.decoder, null_mut()));
            }
            check(
                (self.api.decoder_create)(&mut self.decoder, &mut info),
                "creating the decoder (is the codec supported by this GPU?)",
            )?;
        }
        self.size = (width, height);
        self.surface = surface;
        Ok(surfaces)
    }

    /// Copies one picture, in display order, out of the GPU as planar 4:2:0.
    fn take(&mut self, d: &DisplayInfo) -> Result<()> {
        // SAFETY: an all-zero CUVIDPROCPARAMS is valid.
        let mut params: ProcParams = unsafe { std::mem::zeroed() };
        params.progressive = d.progressive;
        params.second_field = d.repeat_first_field + 1;
        params.top_field_first = d.top_field_first;
        params.unpaired_field = (d.repeat_first_field < 0) as c_int;
        let (mut address, mut pitch) = (0u64, 0 as c_uint);
        // SAFETY: the picture index comes from the parser for the current decoder.
        check(
            unsafe { (self.api.map)(self.decoder, d.index, &mut address, &mut pitch, &mut params) },
            "mapping a picture",
        )?;
        let pitch = pitch as usize;
        let (width, height) = self.size;
        let luma = pitch * self.surface.1;
        let mut nv12 = std::mem::take(&mut self.staging);
        nv12.resize(luma + pitch * self.surface.1 / 2, 0);
        // SAFETY: a mapped NV12 surface is `pitch` wide: the luma rows, then half as many interleaved chroma rows.
        let copied = unsafe { (self.api.copy_to_host)(nv12.as_mut_ptr().cast(), address, nv12.len()) };
        // SAFETY: `address` was just mapped from this decoder.
        unsafe { (self.api.unmap)(self.decoder, address) };
        check(copied, "copying a picture")?;
        if pitch < self.surface.0 {
            return Err(MediaError::Codec("NVDEC: the surface is narrower than the picture".into()));
        }
        let (cw, ch) = (width.div_ceil(2), height.div_ceil(2));
        let mut data = Vec::with_capacity(width * height + 2 * cw * ch);
        for row in nv12[..luma].chunks_exact(pitch).take(height) {
            data.extend_from_slice(&row[..width]);
        }
        for plane in 0..2 {
            for row in nv12[luma..].chunks_exact(pitch).take(ch) {
                data.extend(row[..cw * 2].chunks_exact(2).map(|pair| pair[plane]));
            }
        }
        self.staging = nv12;
        self.frames.push_back((
            VideoFrame {
                width: width as u32,
                height: height as u32,
                format: PixelFormat::Yuv420P,
                data,
                stride: width as u32,
            },
            d.timestamp,
        ));
        Ok(())
    }

    fn report<T>(&mut self, result: Result<T>, ok: impl FnOnce(T) -> c_int) -> c_int {
        match result {
            Ok(v) => ok(v),
            Err(e) => {
                self.error.get_or_insert(e);
                0
            }
        }
    }
}

unsafe extern "system" fn on_sequence(user: *mut c_void, format: *const Format) -> c_int {
    // SAFETY: `user` is the Session given to the parser, which only calls back from inside `parse`.
    let (session, format) = unsafe { (&mut *user.cast::<Session>(), &*format) };
    let result = session.start(format);
    session.report(result, |surfaces| surfaces)
}

unsafe extern "system" fn on_decode(user: *mut c_void, picture: *mut c_void) -> c_int {
    // SAFETY: as in `on_sequence`; the picture parameters go straight back to the driver that wrote them.
    let session = unsafe { &mut *user.cast::<Session>() };
    let code = unsafe { (session.api.decode_picture)(session.decoder, picture) };
    session.report(check(code, "decoding a picture"), |()| 1)
}

unsafe extern "system" fn on_display(user: *mut c_void, info: *const DisplayInfo) -> c_int {
    // SAFETY: as in `on_sequence`; a null `info` only marks the end of the stream.
    let session = unsafe { &mut *user.cast::<Session>() };
    let Some(info) = (unsafe { info.as_ref() }) else { return 1 };
    let result = session.take(info);
    session.report(result, |()| 1)
}

/// One stream on the NVIDIA engine. Callers may move between threads, so the context is pushed for each call only.
struct Decoder(*mut Session);

/// SAFETY: the session is reached only through `&mut self`, and its CUDA context is made current on whichever thread calls.
unsafe impl Send for Decoder {}

/// Opens a decoder on the first NVIDIA GPU. Fails without one or without its driver.
pub(crate) fn open(codec: Codec) -> Result<Box<dyn Engine>> {
    let id = match codec {
        Codec::H264 => 4,
        Codec::Hevc => 8,
        Codec::Vp8 => 9,
        Codec::Vp9 => 10,
        Codec::Av1 | Codec::Mjpeg => 11,
    };
    let session = Box::into_raw(Box::new(Session {
        api: Api::load()?,
        context: null_mut(),
        parser: null_mut(),
        decoder: null_mut(),
        size: (0, 0),
        surface: (0, 0),
        frames: VecDeque::new(),
        staging: Vec::new(),
        error: None,
    }));
    let decoder = Decoder(session);
    // SAFETY: `session` stays at this address until `Decoder` is dropped, and is reached only through this pointer,
    // by `Decoder` and by the callbacks that run inside `parse`.
    unsafe {
        check(((*session).api.init)(0), "starting CUDA")?;
        let mut device = 0;
        check(((*session).api.device)(&mut device, 0), "finding a GPU")?;
        // Creating the context makes it current on this thread; it is popped again right after.
        check(((*session).api.context_create)(&raw mut (*session).context, 0, device), "creating a context")?;
        let mut params = ParserParams {
            codec: id,
            max_decode_surfaces: 1,
            // Timestamps are microseconds.
            clock_rate: 1_000_000,
            error_threshold: 100,
            max_display_delay: 0,
            bits: 0,
            reserved1: [0; 4],
            user: session.cast(),
            sequence: on_sequence,
            decode: on_decode,
            display: on_display,
            operating_point: null(),
            sei: null(),
            reserved2: [null_mut(); 5],
            ext: null_mut(),
        };
        let created =
            check(((*session).api.parser_create)(&raw mut (*session).parser, &mut params), "creating the parser");
        let mut popped = null_mut();
        ((*session).api.context_pop)(&mut popped);
        created?;
    }
    Ok(Box::new(decoder))
}

impl Decoder {
    fn parse(&mut self, flags: c_ulong, data: &[u8], pts: i64) -> Result<()> {
        let size =
            c_ulong::try_from(data.len()).map_err(|_| MediaError::Codec("NVDEC: a packet is too large".into()))?;
        let mut packet =
            Packet { flags, size, payload: if data.is_empty() { null() } else { data.as_ptr() }, timestamp: pts };
        let s = self.0;
        // SAFETY: as in `open`; no reference to the session is held while the callbacks run.
        unsafe {
            check(((*s).api.context_push)((*s).context), "entering the context")?;
            let (parse, parser) = ((*s).api.parse, (*s).parser);
            let code = parse(parser, &mut packet);
            let mut popped = null_mut();
            ((*s).api.context_pop)(&mut popped);
            match (*s).error.take() {
                Some(e) => Err(e),
                None => check(code, "parsing"),
            }
        }
    }
}

impl Engine for Decoder {
    fn name(&self) -> &'static str {
        "NVDEC"
    }

    fn send(&mut self, data: &[u8], pts: i64) -> Result<()> {
        if data.is_empty() { Ok(()) } else { self.parse(TIMESTAMP, data, pts) }
    }

    fn flush(&mut self) -> Result<()> {
        self.parse(END_OF_STREAM, &[], 0)
    }

    fn receive(&mut self) -> Option<(VideoFrame, i64)> {
        // SAFETY: as in `open`; nothing else runs on the session now.
        unsafe { (*self.0).frames.pop_front() }
    }
}

impl Drop for Decoder {
    fn drop(&mut self) {
        // SAFETY: made by Box::into_raw in `open` and dropped once; the context is current while its handles go.
        unsafe {
            if !(*self.0).context.is_null() {
                ((*self.0).api.context_push)((*self.0).context);
            }
            drop(Box::from_raw(self.0));
        }
    }
}
