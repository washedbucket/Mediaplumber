//! Video on any GPU on Windows. Decoding uses the system's Media Foundation decoders, given a Direct3D 11 device so
//! that they run on the video engine (DXVA) of whichever vendor made it; encoding uses the hardware encoders the GPU's
//! driver registers. Everything is loaded at run time; vtable positions
//! and GUIDs are those of the Windows 10.0.26100 headers.
//!
//! Current limit: NV12 (8-bit 4:2:0) output only, read back to host memory, on the default adapter.

use std::collections::VecDeque;
use std::ffi::c_void;
use std::ptr::{null, null_mut};

use libloading::Library;

use crate::core::{MediaError, PixelFormat, Result, VideoFrame};
use crate::hw::{EncodeOptions, Encoded, Encoder, Engine, nv12_to_planar};
use crate::videodec::Codec;

type Ptr = *mut c_void;

#[repr(C)]
#[derive(Clone, Copy, PartialEq, Eq)]
struct Guid(u32, u16, u16, [u8; 8]);

/// A media subtype named by a four-character code.
const fn fourcc(code: &[u8; 4]) -> Guid {
    Guid(u32::from_le_bytes(*code), 0x0000, 0x0010, [0x80, 0x00, 0x00, 0xaa, 0x00, 0x38, 0x9b, 0x71])
}

const MEDIA_TYPE_VIDEO: Guid = fourcc(b"vids");
const NV12: Guid = fourcc(b"NV12");
const CATEGORY_VIDEO_DECODER: Guid = Guid(0xd6c02d4b, 0x6833, 0x45b4, [0x97, 0x1a, 0x05, 0xa4, 0xb0, 0x4b, 0xab, 0x91]);
const MT_MAJOR_TYPE: Guid = Guid(0x48eba18e, 0xf8c9, 0x4687, [0xbf, 0x11, 0x0a, 0x74, 0xc9, 0xf9, 0x6a, 0x8f]);
const MT_SUBTYPE: Guid = Guid(0xf7e34c9a, 0x42e8, 0x4714, [0xb7, 0x4b, 0xcb, 0x29, 0xd7, 0x2c, 0x35, 0xe5]);
const MT_FRAME_SIZE: Guid = Guid(0x1652c33d, 0xd6b2, 0x4012, [0xb8, 0x34, 0x72, 0x03, 0x08, 0x49, 0xa3, 0x7d]);
const MT_APERTURE: Guid = Guid(0xd7388766, 0x18fe, 0x48c6, [0xa1, 0x77, 0xee, 0x89, 0x48, 0x67, 0xc8, 0xc4]);
const IID_TRANSFORM: Guid = Guid(0xbf94c121, 0x5b05, 0x4e6f, [0x80, 0x00, 0xba, 0x59, 0x89, 0x61, 0x41, 0x4d]);
const IID_MULTITHREAD: Guid = Guid(0x9b7e4e00, 0x342c, 0x4106, [0xa1, 0x9f, 0x4f, 0x27, 0x04, 0xf6, 0x89, 0xf0]);

const NEED_MORE_INPUT: u32 = 0xc00d_6d72;
const STREAM_CHANGE: u32 = 0xc00d_6d61;
const NOT_ACCEPTING: u32 = 0xc00d_36b5;
const SET_D3D_MANAGER: u32 = 0x2;
const DRAIN: u32 = 0x1;
const PROVIDES_SAMPLES: u32 = 0x100 | 0x200;

/// A COM reference, released when dropped.
struct Com(Ptr);

impl Drop for Com {
    fn drop(&mut self) {
        if !self.0.is_null() {
            // SAFETY: an owned reference to a live COM object; Release is method 2 of every interface.
            unsafe { method::<unsafe extern "system" fn(Ptr) -> u32>(self.0, 2)(self.0) };
        }
    }
}

/// Safety:
/// `object` is a live COM object whose vtable holds a method of type `F` at `index`.
unsafe fn method<F: Copy>(object: Ptr, index: usize) -> F {
    unsafe { std::mem::transmute_copy(&*(*object.cast::<*const usize>()).add(index)) }
}

// Calls vtable method `$index` of the COM object `$object`.
macro_rules! com {
    ($object:expr, $index:expr, ($($ty:ty),*) $(, $arg:expr)*) => {{
        let object: Ptr = $object;
        method::<unsafe extern "system" fn(Ptr $(, $ty)*) -> i32>(object, $index)(object $(, $arg)*)
    }};
}

fn error(what: &str, hr: i32) -> MediaError {
    MediaError::Codec(format!("Media Foundation: {what} failed with {:#010x}", hr as u32))
}

fn check(hr: i32, what: &str) -> Result<()> {
    if hr >= 0 { Ok(()) } else { Err(error(what, hr)) }
}

fn made(hr: i32, object: Ptr, what: &str) -> Result<Com> {
    let object = Com(object);
    check(hr, what)?;
    if object.0.is_null() { Err(error(what, hr)) } else { Ok(object) }
}

macro_rules! api {
    ($($field:ident: $library:literal $symbol:literal fn($($arg:ty),*) -> $ret:ty;)*) => {
        struct Api {
            $($field: unsafe extern "system" fn($($arg),*) -> $ret,)*
            /// The function pointers above stay valid while these are loaded.
            _libraries: Vec<Library>,
        }

        impl Api {
            fn load() -> Result<Api> {
                let missing = |what: &str| MediaError::UnsupportedCodec(format!("Media Foundation: {what} is missing"));
                let mut libraries = Vec::new();
                // SAFETY: system libraries, and each symbol is given its documented signature.
                unsafe {
                    $(let $field = {
                        let library = Library::new($library).map_err(|_| missing($library))?;
                        let f = *library.get::<unsafe extern "system" fn($($arg),*) -> $ret>(concat!($symbol, "\0").as_bytes()).map_err(|_| missing($symbol))?;
                        libraries.push(library);
                        f
                    };)*
                    Ok(Api { $($field,)* _libraries: libraries })
                }
            }
        }
    };
}

api! {
    co_initialize: "ole32.dll" "CoInitializeEx" fn(Ptr, u32) -> i32;
    co_free: "ole32.dll" "CoTaskMemFree" fn(Ptr) -> ();
    startup: "mfplat.dll" "MFStartup" fn(u32, u32) -> i32;
    media_type: "mfplat.dll" "MFCreateMediaType" fn(*mut Ptr) -> i32;
    sample: "mfplat.dll" "MFCreateSample" fn(*mut Ptr) -> i32;
    buffer: "mfplat.dll" "MFCreateMemoryBuffer" fn(u32, *mut Ptr) -> i32;
    device_manager: "mfplat.dll" "MFCreateDXGIDeviceManager" fn(*mut u32, *mut Ptr) -> i32;
    enumerate: "mfplat.dll" "MFTEnumEx" fn(Guid, u32, *const [Guid; 2], *const [Guid; 2], *mut *mut Ptr, *mut u32) -> i32;
    d3d_device: "d3d11.dll" "D3D11CreateDevice" fn(Ptr, u32, Ptr, u32, *const u32, u32, u32, *mut Ptr, *mut u32, *mut Ptr) -> i32;
}

#[repr(C)]
struct OutputBuffer {
    stream: u32,
    sample: Ptr,
    status: u32,
    events: Ptr,
}

#[repr(C)]
#[derive(Default)]
struct StreamInfo {
    flags: u32,
    size: u32,
    alignment: u32,
}

struct Decoder {
    /// Dropped in this order: the transform lets go of the device manager before the device goes.
    transform: Com,
    _manager: Com,
    _device: Com,
    api: Api,
    /// The coded size of the output surfaces, and the visible rectangle inside them.
    surface: (usize, usize),
    visible: (usize, usize, usize, usize),
    frames: VecDeque<(VideoFrame, i64)>,
}

/// SAFETY: the objects live in the multithreaded apartment, the device is multithread-protected, and all use goes
/// through `&mut self`.
unsafe impl Send for Decoder {}

/// Starts COM and Media Foundation and makes a Direct3D 11 video device with the manager that shares it.
///
/// Safety:
/// `api` holds the system's functions.
unsafe fn platform(api: &Api) -> Result<(Com, Com)> {
    unsafe {
        // A thread already in another apartment keeps it; Media Foundation works either way.
        (api.co_initialize)(null_mut(), 0);
        check((api.startup)(0x0002_0070, 0), "starting")?;

        let (mut device, mut context) = (null_mut(), null_mut());
        // Hardware driver, with video and BGRA support, SDK version 7.
        let hr = (api.d3d_device)(
            null_mut(),
            1,
            null_mut(),
            0x800 | 0x20,
            null(),
            0,
            7,
            &mut device,
            null_mut(),
            &mut context,
        );
        drop(Com(context));
        let device = made(hr, device, "creating a Direct3D device")?;
        let mut multithread = null_mut();
        let hr = com!(device.0, 0, (*const Guid, *mut Ptr), &IID_MULTITHREAD, &mut multithread);
        let multithread = made(hr, multithread, "protecting the device")?;
        com!(multithread.0, 5, (i32), 1);
        let (mut token, mut manager) = (0u32, null_mut());
        let hr = (api.device_manager)(&mut token, &mut manager);
        let manager = made(hr, manager, "creating the device manager")?;
        check(com!(manager.0, 7, (Ptr, u32), device.0, token), "sharing the device")?;
        Ok((device, manager))
    }
}

/// Opens the system decoder for `codec` on the default GPU. Fails when Windows has no decoder for it that takes a
/// Direct3D device.
pub(crate) fn open(codec: Codec) -> Result<Box<dyn Engine>> {
    let subtype = fourcc(match codec {
        Codec::H264 => b"H264",
        Codec::Hevc => b"HEVC",
        Codec::Vp8 => b"VP80",
        Codec::Vp9 => b"VP90",
        Codec::Av1 | Codec::Mjpeg => b"AV01",
    });
    let api = Api::load()?;
    // SAFETY: COM and Media Foundation calls with the signatures and vtable positions of the Windows headers; every
    // returned reference is owned by a `Com`.
    unsafe {
        let (device, manager) = platform(&api)?;
        let wanted = [MEDIA_TYPE_VIDEO, subtype];
        let (mut list, mut count) = (null_mut::<Ptr>(), 0u32);
        // Synchronous decoders, best first.
        check(
            (api.enumerate)(CATEGORY_VIDEO_DECODER, 0x1 | 0x40, &wanted, null(), &mut list, &mut count),
            "listing decoders",
        )?;
        let activates: Vec<Com> = (0..count as usize).map(|i| Com(*list.add(i))).collect();
        (api.co_free)(list.cast());
        let transform = activates.iter().find_map(|a| {
            let mut transform = null_mut();
            let hr = com!(a.0, 33, (*const Guid, *mut Ptr), &IID_TRANSFORM, &mut transform);
            let transform = made(hr, transform, "starting a decoder").ok()?;
            // A decoder that cannot use the GPU refuses the device manager.
            (com!(transform.0, 23, (u32, usize), SET_D3D_MANAGER, manager.0 as usize) >= 0).then_some(transform)
        });
        let transform = transform.ok_or_else(|| {
            MediaError::UnsupportedCodec(format!("Media Foundation: no GPU decoder for {}", codec.name()))
        })?;

        let mut input = null_mut();
        let hr = (api.media_type)(&mut input);
        let input = made(hr, input, "describing the input")?;
        check(
            com!(input.0, 24, (*const Guid, *const Guid), &MT_MAJOR_TYPE, &MEDIA_TYPE_VIDEO),
            "describing the input",
        )?;
        check(com!(input.0, 24, (*const Guid, *const Guid), &MT_SUBTYPE, &subtype), "describing the input")?;
        check(com!(transform.0, 15, (u32, Ptr, u32), 0, input.0, 0), "setting the input type")?;

        let mut decoder = Decoder {
            transform,
            _manager: manager,
            _device: device,
            api,
            surface: (0, 0),
            visible: (0, 0, 0, 0),
            frames: VecDeque::new(),
        };
        // Some decoders offer output types only once they have seen data; they then report a stream change.
        let _ = decoder.negotiate();
        Ok(Box::new(decoder))
    }
}

impl Decoder {
    /// Picks the NV12 output type and reads the picture geometry from it.
    unsafe fn negotiate(&mut self) -> Result<()> {
        unsafe {
            for index in 0.. {
                let mut offered = null_mut();
                let hr = com!(self.transform.0, 14, (u32, u32, *mut Ptr), 0, index, &mut offered);
                let offered = made(hr, offered, "finding an NV12 output (10-bit video is not read back)")?;
                let mut subtype = Guid(0, 0, 0, [0; 8]);
                if com!(offered.0, 10, (*const Guid, *mut Guid), &MT_SUBTYPE, &mut subtype) < 0 || subtype != NV12 {
                    continue;
                }
                check(com!(self.transform.0, 16, (u32, Ptr, u32), 0, offered.0, 0), "setting the output type")?;
                let mut size = 0u64;
                check(
                    com!(offered.0, 8, (*const Guid, *mut u64), &MT_FRAME_SIZE, &mut size),
                    "reading the frame size",
                )?;
                self.surface = ((size >> 32) as usize, (size & 0xffff_ffff) as usize);
                // MFVideoArea: two 16.16 offsets, then width and height.
                let mut area = [0u32; 4];
                let hr = com!(
                    offered.0,
                    15,
                    (*const Guid, *mut u8, u32, *mut u32),
                    &MT_APERTURE,
                    area.as_mut_ptr().cast(),
                    16,
                    null_mut()
                );
                self.visible = if hr >= 0 {
                    ((area[0] >> 16) as usize, (area[1] >> 16) as usize, area[2] as usize, area[3] as usize)
                } else {
                    (0, 0, self.surface.0, self.surface.1)
                };
                return Ok(());
            }
            unreachable!("the loop ends when no further type is offered")
        }
    }

    /// Takes every picture the decoder has ready.
    unsafe fn pull(&mut self) -> Result<()> {
        unsafe {
            loop {
                let mut info = StreamInfo::default();
                check(
                    com!(self.transform.0, 7, (u32, *mut StreamInfo), 0, &mut info),
                    "reading the output requirements",
                )?;
                let ours = if info.flags & PROVIDES_SAMPLES == 0 { Some(self.new_sample(info.size)?.0) } else { None };
                let mut output = OutputBuffer {
                    stream: 0,
                    sample: ours.as_ref().map_or(null_mut(), |s| s.0),
                    status: 0,
                    events: null_mut(),
                };
                let mut status = 0u32;
                let hr =
                    com!(self.transform.0, 25, (u32, u32, *mut OutputBuffer, *mut u32), 0, 1, &mut output, &mut status);
                drop(Com(output.events));
                // A sample the decoder made is ours to release.
                let theirs = Com(if ours.is_none() { output.sample } else { null_mut() });
                match hr as u32 {
                    NEED_MORE_INPUT => return Ok(()),
                    STREAM_CHANGE => self.negotiate()?,
                    _ => {
                        check(hr, "decoding")?;
                        self.read(ours.as_ref().unwrap_or(&theirs).0)?;
                    }
                }
            }
        }
    }

    /// See [`new_sample`].
    unsafe fn new_sample(&self, size: u32) -> Result<(Com, Com)> {
        unsafe { new_sample(&self.api, size) }
    }

    /// Copies a decoded NV12 sample out as planar 4:2:0.
    unsafe fn read(&mut self, sample: Ptr) -> Result<()> {
        // SAFETY: as in `open`; the buffer holds `size` bytes, so the copy stays inside it.
        unsafe {
            if sample.is_null() {
                return Err(MediaError::Codec("Media Foundation: the decoder returned no picture".into()));
            }
            let mut time = 0i64;
            com!(sample, 35, (*mut i64), &mut time);
            let mut buffer = null_mut();
            let hr = com!(sample, 41, (*mut Ptr), &mut buffer);
            let buffer = made(hr, buffer, "reading a picture")?;
            let (mut data, mut length) = (null_mut::<u8>(), 0u32);
            check(
                com!(buffer.0, 3, (*mut *mut u8, *mut u32, *mut u32), &mut data, null_mut(), &mut length),
                "locking a picture",
            )?;
            let frame = nv12_to_planar(std::slice::from_raw_parts(data, length as usize), self.surface, self.visible);
            com!(buffer.0, 4, ());
            self.frames.push_back((frame?, time / 10));
            Ok(())
        }
    }
}

impl Engine for Decoder {
    fn name(&self) -> &'static str {
        "Media Foundation"
    }

    fn send(&mut self, packet: &[u8], pts: i64) -> Result<()> {
        if packet.is_empty() {
            return Ok(());
        }
        let size = u32::try_from(packet.len())
            .map_err(|_| MediaError::Codec("Media Foundation: a packet is too large".into()))?;
        // SAFETY: as in `open`.
        unsafe {
            let sample = filled(&self.api, packet, size, pts)?;
            let mut hr = com!(self.transform.0, 24, (u32, Ptr, u32), 0, sample.0, 0);
            if hr as u32 == NOT_ACCEPTING {
                self.pull()?;
                hr = com!(self.transform.0, 24, (u32, Ptr, u32), 0, sample.0, 0);
            }
            check(hr, "feeding the decoder")?;
            self.pull()
        }
    }

    fn flush(&mut self) -> Result<()> {
        unsafe {
            check(com!(self.transform.0, 23, (u32, usize), DRAIN, 0), "draining")?;
            self.pull()
        }
    }

    fn receive(&mut self) -> Option<(VideoFrame, i64)> {
        self.frames.pop_front()
    }
}

/// A sample holding one empty buffer of `size` bytes, and that buffer.
///
/// Safety:
/// `api` holds the system's functions.
unsafe fn new_sample(api: &Api, size: u32) -> Result<(Com, Com)> {
    unsafe {
        let mut buffer = null_mut();
        let hr = (api.buffer)(size, &mut buffer);
        let buffer = made(hr, buffer, "allocating a buffer")?;
        let mut sample = null_mut();
        let hr = (api.sample)(&mut sample);
        let sample = made(hr, sample, "allocating a sample")?;
        check(com!(sample.0, 42, (Ptr), buffer.0), "filling a sample")?;
        Ok((sample, buffer))
    }
}

/// A sample holding `bytes` (`size` of them), stamped with `pts` in microseconds.
///
/// Safety:
/// `api` holds the system's functions and `size` is the length of `bytes`.
unsafe fn filled(api: &Api, bytes: &[u8], size: u32, pts: i64) -> Result<Com> {
    unsafe {
        let (sample, buffer) = new_sample(api, size)?;
        let mut data = null_mut::<u8>();
        check(
            com!(buffer.0, 3, (*mut *mut u8, *mut u32, *mut u32), &mut data, null_mut(), null_mut()),
            "locking a buffer",
        )?;
        std::ptr::copy_nonoverlapping(bytes.as_ptr(), data, bytes.len());
        com!(buffer.0, 4, ());
        check(com!(buffer.0, 6, (u32), size), "sizing a buffer")?;
        check(com!(sample.0, 36, (i64), pts.saturating_mul(10)), "stamping a sample")?;
        Ok(sample)
    }
}

/// --- encoding ----------------------------------------------------------------
const CATEGORY_VIDEO_ENCODER: Guid = Guid(0xf79eac7d, 0xe545, 0x4387, [0xbd, 0xee, 0xd6, 0x47, 0xd7, 0xbd, 0xe4, 0x2a]);
const ASYNC_UNLOCK: Guid = Guid(0xe5666d6b, 0x3422, 0x4eb6, [0xa4, 0x21, 0xda, 0x7d, 0xb1, 0xf8, 0xe2, 0x07]);
const MT_BITRATE: Guid = Guid(0x20332624, 0xfb0d, 0x4d9e, [0xbd, 0x0d, 0xcb, 0xf6, 0x78, 0x6c, 0x10, 0x2e]);
const MT_FRAME_RATE: Guid = Guid(0xc459a2e8, 0x3d2c, 0x4e44, [0xb1, 0x32, 0xfe, 0xe5, 0x15, 0x6c, 0x7b, 0xb0]);
const MT_INTERLACE: Guid = Guid(0xe2724bb8, 0xe676, 0x4806, [0xb4, 0xb2, 0xa8, 0xd6, 0xef, 0xb4, 0x4c, 0xcd]);
const CLEAN_POINT: Guid = Guid(0x9cdf01d8, 0xa0f0, 0x43ba, [0xb0, 0x77, 0xea, 0xa0, 0x6c, 0xbd, 0x72, 0x8a]);
const IID_EVENTS: Guid = Guid(0x2cd0bd52, 0xbcd5, 0x4b89, [0xb6, 0x2c, 0xea, 0xdc, 0x0c, 0x03, 0x1e, 0x7d]);
const NEED_INPUT: u32 = 601;
const HAVE_OUTPUT: u32 = 602;
const DRAIN_COMPLETE: u32 = 603;
const BEGIN_STREAMING: u32 = 0x1000_0000;
const END_OF_STREAM: u32 = 0x1000_0002;
const START_OF_STREAM: u32 = 0x1000_0003;

/// A hardware encoder. These are asynchronous: they ask for input and announce output through events.
/// Current limit: events are waited for without a time limit, as Media Foundation offers none; a hung driver hangs the call.
struct HardwareEncoder {
    events: Com,
    transform: Com,
    _manager: Com,
    _device: Com,
    api: Api,
    size: (usize, usize),
    /// Frames the encoder has asked for and not yet been given.
    wanted: u32,
    drained: bool,
    out: VecDeque<Encoded>,
}

/// SAFETY: as for `Decoder`.
unsafe impl Send for HardwareEncoder {}

/// Safety:
/// `type_` is a live IMFMediaType.
unsafe fn describe(type_: Ptr, subtype: &Guid, o: &EncodeOptions) -> Result<()> {
    let pair = |a: u32, b: u32| (a as u64) << 32 | b as u64;
    unsafe {
        check(com!(type_, 24, (*const Guid, *const Guid), &MT_MAJOR_TYPE, &MEDIA_TYPE_VIDEO), "describing a type")?;
        check(com!(type_, 24, (*const Guid, *const Guid), &MT_SUBTYPE, subtype), "describing a type")?;
        check(com!(type_, 22, (*const Guid, u64), &MT_FRAME_SIZE, pair(o.width, o.height)), "setting the size")?;
        check(com!(type_, 22, (*const Guid, u64), &MT_FRAME_RATE, pair(o.fps.0, o.fps.1)), "setting the frame rate")?;
        // Progressive.
        check(com!(type_, 21, (*const Guid, u32), &MT_INTERLACE, 2), "setting the scan type")
    }
}

/// Opens the first hardware encoder for the codec that accepts the default GPU.
pub(crate) fn open_encoder(o: &EncodeOptions) -> Result<Box<dyn Encoder>> {
    let subtype = fourcc(match o.codec {
        Codec::H264 => b"H264",
        Codec::Hevc => b"HEVC",
        Codec::Vp8 => b"VP80",
        Codec::Vp9 => b"VP90",
        Codec::Av1 | Codec::Mjpeg => b"AV01",
    });
    let none = || MediaError::UnsupportedCodec(format!("Media Foundation: no hardware encoder for {}", o.codec.name()));
    let api = Api::load()?;
    // SAFETY: as in `open`.
    unsafe {
        let (device, manager) = platform(&api)?;
        let wanted = [MEDIA_TYPE_VIDEO, subtype];
        let (mut list, mut count) = (null_mut::<Ptr>(), 0u32);
        // Hardware encoders, best first.
        check(
            (api.enumerate)(CATEGORY_VIDEO_ENCODER, 0x4 | 0x40, null(), &wanted, &mut list, &mut count),
            "listing encoders",
        )?;
        let activates: Vec<Com> = (0..count as usize).map(|i| Com(*list.add(i))).collect();
        (api.co_free)(list.cast());
        let transform = activates.iter().find_map(|a| {
            let mut transform = null_mut();
            let hr = com!(a.0, 33, (*const Guid, *mut Ptr), &IID_TRANSFORM, &mut transform);
            let transform = made(hr, transform, "starting an encoder").ok()?;
            let mut attributes = null_mut();
            let hr = com!(transform.0, 8, (*mut Ptr), &mut attributes);
            let attributes = made(hr, attributes, "reading an encoder").ok()?;
            check(com!(attributes.0, 21, (*const Guid, u32), &ASYNC_UNLOCK, 1), "unlocking").ok()?;
            (com!(transform.0, 23, (u32, usize), SET_D3D_MANAGER, manager.0 as usize) >= 0).then_some(transform)
        });
        let transform = transform.ok_or_else(none)?;

        let mut output = null_mut();
        let hr = (api.media_type)(&mut output);
        let output = made(hr, output, "describing the output")?;
        describe(output.0, &subtype, o)?;
        check(com!(output.0, 21, (*const Guid, u32), &MT_BITRATE, o.bitrate), "setting the bit rate")?;
        check(com!(transform.0, 16, (u32, Ptr, u32), 0, output.0, 0), "setting the output type")?;
        let mut input = null_mut();
        let hr = (api.media_type)(&mut input);
        let input = made(hr, input, "describing the input")?;
        describe(input.0, &NV12, o)?;
        check(com!(transform.0, 15, (u32, Ptr, u32), 0, input.0, 0), "setting the input type")?;

        let mut events = null_mut();
        let hr = com!(transform.0, 0, (*const Guid, *mut Ptr), &IID_EVENTS, &mut events);
        let events = made(hr, events, "listening to the encoder")?;
        check(com!(transform.0, 23, (u32, usize), BEGIN_STREAMING, 0), "starting")?;
        check(com!(transform.0, 23, (u32, usize), START_OF_STREAM, 0), "starting")?;
        Ok(Box::new(HardwareEncoder {
            events,
            transform,
            _manager: manager,
            _device: device,
            api,
            size: (o.width as usize, o.height as usize),
            wanted: 0,
            drained: false,
            out: VecDeque::new(),
        }))
    }
}

impl HardwareEncoder {
    /// Waits for the next event and acts on it.
    unsafe fn pump(&mut self) -> Result<()> {
        unsafe {
            let mut event = null_mut();
            let hr = com!(self.events.0, 3, (u32, *mut Ptr), 0, &mut event);
            let event = made(hr, event, "waiting for the encoder")?;
            let (mut kind, mut status) = (0u32, 0i32);
            check(com!(event.0, 33, (*mut u32), &mut kind), "reading an event")?;
            check(com!(event.0, 35, (*mut i32), &mut status), "reading an event")?;
            check(status, "encoding")?;
            match kind {
                NEED_INPUT => self.wanted += 1,
                HAVE_OUTPUT => self.take()?,
                DRAIN_COMPLETE => self.drained = true,
                _ => {}
            }
            Ok(())
        }
    }

    /// Reads the packet the encoder announced.
    unsafe fn take(&mut self) -> Result<()> {
        // SAFETY: as in `open`; the size fits, since both sides are at most 8192.
        unsafe {
            let mut info = StreamInfo::default();
            check(com!(self.transform.0, 7, (u32, *mut StreamInfo), 0, &mut info), "reading the output requirements")?;
            let ours =
                if info.flags & PROVIDES_SAMPLES == 0 { Some(new_sample(&self.api, info.size)?.0) } else { None };
            let mut output = OutputBuffer {
                stream: 0,
                sample: ours.as_ref().map_or(null_mut(), |s| s.0),
                status: 0,
                events: null_mut(),
            };
            let mut status = 0u32;
            let hr =
                com!(self.transform.0, 25, (u32, u32, *mut OutputBuffer, *mut u32), 0, 1, &mut output, &mut status);
            drop(Com(output.events));
            let theirs = Com(if ours.is_none() { output.sample } else { null_mut() });
            if hr as u32 == STREAM_CHANGE {
                let mut offered = null_mut();
                let hr = com!(self.transform.0, 14, (u32, u32, *mut Ptr), 0, 0, &mut offered);
                let offered = made(hr, offered, "renegotiating")?;
                return check(com!(self.transform.0, 16, (u32, Ptr, u32), 0, offered.0, 0), "renegotiating");
            }
            check(hr, "reading a packet")?;
            let sample = ours.as_ref().unwrap_or(&theirs).0;
            if sample.is_null() {
                return Err(MediaError::Codec("Media Foundation: the encoder returned no packet".into()));
            }
            let (mut time, mut key) = (0i64, 0u32);
            com!(sample, 35, (*mut i64), &mut time);
            let key_frame = com!(sample, 7, (*const Guid, *mut u32), &CLEAN_POINT, &mut key) >= 0 && key != 0;
            let mut buffer = null_mut();
            let hr = com!(sample, 41, (*mut Ptr), &mut buffer);
            let buffer = made(hr, buffer, "reading a packet")?;
            let (mut data, mut length) = (null_mut::<u8>(), 0u32);
            check(
                com!(buffer.0, 3, (*mut *mut u8, *mut u32, *mut u32), &mut data, null_mut(), &mut length),
                "locking a packet",
            )?;
            let bytes = std::slice::from_raw_parts(data, length as usize).to_vec();
            com!(buffer.0, 4, ());
            self.out.push_back(Encoded { data: bytes, pts: time / 10, key_frame });
            Ok(())
        }
    }
}

impl Encoder for HardwareEncoder {
    fn name(&self) -> &'static str {
        "Media Foundation"
    }

    fn send(&mut self, frame: &VideoFrame, pts: i64) -> Result<()> {
        let (w, h) = self.size;
        let (luma, chroma) = (w * h, w * h / 4);
        if frame.format != PixelFormat::Yuv420P
            || (frame.width as usize, frame.height as usize) != self.size
            || frame.data.len() < luma + 2 * chroma
        {
            return Err(MediaError::Codec(
                "Media Foundation: the frame is not the planar 4:2:0 size the encoder was made for".into(),
            ));
        }
        let mut nv12 = frame.data[..luma].to_vec();
        let (u, v) = frame.data[luma..luma + 2 * chroma].split_at(chroma);
        nv12.extend(u.iter().zip(v).flat_map(|(&u, &v)| [u, v]));
        // SAFETY: as in `open`.
        unsafe {
            while self.wanted == 0 {
                self.pump()?;
            }
            let sample = filled(&self.api, &nv12, nv12.len() as u32, pts)?;
            check(com!(self.transform.0, 24, (u32, Ptr, u32), 0, sample.0, 0), "feeding the encoder")?;
            self.wanted -= 1;
            Ok(())
        }
    }

    fn flush(&mut self) -> Result<()> {
        unsafe {
            self.drained = false;
            check(com!(self.transform.0, 23, (u32, usize), END_OF_STREAM, 0), "ending the stream")?;
            check(com!(self.transform.0, 23, (u32, usize), DRAIN, 0), "draining")?;
            while !self.drained {
                self.pump()?;
            }
            Ok(())
        }
    }

    fn receive(&mut self) -> Option<Encoded> {
        self.out.pop_front()
    }
}
