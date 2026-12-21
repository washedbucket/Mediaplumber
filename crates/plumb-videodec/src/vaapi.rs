//! Hardware H.264 encoding through VA-API, the video interface of Intel's and AMD's drivers on Linux and the BSDs,
//! loaded at run time and reached through a DRM render node. The structures are large, so each is a zeroed block filled
//! at the offsets a C compiler gives for libva 2.22's headers on 64-bit Unix.
//!
//! Current limit: encodes H.264, H.265 and AV1 with one frame in flight, one reference and no B frames; VP9 is not encoded
//! (no VA-API driver offers it on the GPUs that matter here). Decodes H.264, H.265, VP8, VP9 and AV1, each on Cascade's own
//! parsing of the headers.

use std::collections::VecDeque;
use std::ffi::{c_int, c_uint, c_void};
use std::fs::File;
use std::os::fd::AsRawFd;
use std::ptr::{null, null_mut};

use libloading::Library;

use crate::core::{MediaError, PixelFormat, Result, VideoFrame};
use crate::hw::{EncodeOptions, Encoded, Encoder, Engine, nv12_to_planar};
use crate::videodec::Codec;

#[path = "vaapi_av1.rs"]
mod av1;
#[path = "vaapi_av1_enc.rs"]
mod av1_enc;
#[path = "vaapi_decode.rs"]
mod decode;
#[path = "vaapi_h264.rs"]
mod h264;
#[path = "vaapi_hevc.rs"]
mod h265;
#[path = "vaapi_hevc_enc.rs"]
mod hevc_enc;
#[path = "vaapi_vp8.rs"]
mod vp8;

pub(crate) fn open(codec: Codec) -> Result<Box<dyn Engine>> {
    match codec {
        Codec::H264 => on_node(h264::open),
        Codec::Hevc => on_node(h265::open),
        Codec::Vp8 => on_node(vp8::open),
        Codec::Av1 | Codec::Mjpeg => on_node(av1::open),
        _ => decode::open(codec),
    }
}

type Display = *mut c_void;

const MAIN: c_int = 6;
const HEVC_MAIN: c_int = 17;
const AV1_PROFILE0: c_int = 32;
const ATTRIBUTE_PACKED_HEADERS: u32 = 10;
const ATTRIBUTE_UNSUPPORTED: u32 = 0x8000_0000;
const CONSTRAINED_BASELINE: c_int = 13;
const ENCODE_SLICE: c_int = 6;
const ENCODE_SLICE_LOW_POWER: c_int = 8;
const ATTRIBUTE_RT_FORMAT: u32 = 0;
const ATTRIBUTE_RATE_CONTROL: u32 = 5;
const CODED_BUFFER: c_int = 0x15;
const SEQUENCE_BUFFER: c_int = 0x16;
const PICTURE_BUFFER: c_int = 0x17;
const SLICE_BUFFER: c_int = 0x18;
const MISC_BUFFER: c_int = 0x1b;
const MISC_FRAME_RATE: u32 = 0;
const MISC_RATE_CONTROL: u32 = 1;
const YUV420: u32 = 1;
const CBR: u32 = 2;
const PROGRESSIVE: c_int = 1;
const NV12: u32 = 0x3231_564e;
const SHORT_TERM: u32 = 8;
const INVALID_PICTURE: u32 = 1;
const INVALID: u32 = u32::MAX;
const OVERFLOW: u32 = 0x200;
/// Both counters in the slice headers are eight bits.
const COUNTER: u32 = 256;
const QP: u8 = 26;
const LEVEL: u8 = 51;

#[repr(C)]
struct Attribute {
    kind: u32,
    value: u32,
}

#[repr(C)]
struct Segment {
    size: u32,
    bit_offset: u32,
    status: u32,
    reserved: u32,
    data: *const u8,
    next: *const Segment,
}

/// A parameter structure: zeroed and eight-byte aligned.
struct Block(Vec<u64>, usize);

impl Block {
    fn new(size: usize) -> Block {
        Block(vec![0; size.div_ceil(8)], size)
    }

    fn bytes(&mut self) -> &mut [u8] {
        // SAFETY: the same memory, viewed as bytes; `new` made at least that many.
        unsafe { std::slice::from_raw_parts_mut(self.0.as_mut_ptr().cast(), self.1) }
    }

    fn set(&mut self, at: usize, value: &[u8]) {
        self.bytes()[at..at + value.len()].copy_from_slice(value);
    }

    fn word(&mut self, at: usize, value: u32) {
        self.set(at, &value.to_ne_bytes());
    }

    fn half(&mut self, at: usize, value: u16) {
        self.set(at, &value.to_ne_bytes());
    }

    fn byte(&mut self, at: usize, value: u8) {
        self.set(at, &[value]);
    }

    fn get(&mut self, at: usize) -> u32 {
        u32::from_ne_bytes(std::array::from_fn(|i| self.bytes()[at + i]))
    }

    /// A VAPictureH264 (36 bytes): a surface, its frame number, flags and both field order counts.
    fn picture(&mut self, at: usize, picture: Option<(u32, u32, u32, u32)>) {
        let (surface, number, flags, order) = picture.unwrap_or((INVALID, 0, INVALID_PICTURE, 0));
        for (i, value) in [surface, number, flags, order, order].into_iter().enumerate() {
            self.word(at + 4 * i, value);
        }
    }
}

macro_rules! api {
    ($($field:ident: $symbol:literal fn($($arg:ty),*);)*) => {
        struct Api {
            $($field: unsafe extern "C" fn($($arg),*) -> c_int,)*
            display_drm: unsafe extern "C" fn(c_int) -> Display,
            /// The function pointers above stay valid while these are loaded.
            _libraries: [Library; 2],
        }

        impl Api {
            fn load() -> Result<Api> {
                // SAFETY: these are libva's libraries, and each symbol is given its documented signature.
                unsafe {
                    let va = Library::new("libva.so.2").map_err(|e| unavailable(format!("libva.so.2: {e}")))?;
                    let drm = Library::new("libva-drm.so.2").map_err(|e| unavailable(format!("libva-drm.so.2: {e}")))?;
                    $(let $field = *va
                        .get::<unsafe extern "C" fn($($arg),*) -> c_int>(concat!($symbol, "\0").as_bytes())
                        .map_err(|e| unavailable(format!("{}: {e}", $symbol)))?;)*
                    let display_drm = *drm.get::<unsafe extern "C" fn(c_int) -> Display>(b"vaGetDisplayDRM\0").map_err(|e| unavailable(format!("vaGetDisplayDRM: {e}")))?;
                    Ok(Api { $($field,)* display_drm, _libraries: [va, drm] })
                }
            }
        }
    };
}

api! {
    initialize: "vaInitialize" fn(Display, *mut c_int, *mut c_int);
    terminate: "vaTerminate" fn(Display);
    create_config: "vaCreateConfig" fn(Display, c_int, c_int, *mut Attribute, c_int, *mut u32);
    destroy_config: "vaDestroyConfig" fn(Display, u32);
    create_surfaces: "vaCreateSurfaces" fn(Display, c_uint, c_uint, c_uint, *mut u32, c_uint, *mut c_void, c_uint);
    destroy_surfaces: "vaDestroySurfaces" fn(Display, *mut u32, c_int);
    create_context: "vaCreateContext" fn(Display, u32, c_int, c_int, c_int, *mut u32, c_int, *mut u32);
    destroy_context: "vaDestroyContext" fn(Display, u32);
    create_buffer: "vaCreateBuffer" fn(Display, u32, c_int, c_uint, c_uint, *const c_void, *mut u32);
    destroy_buffer: "vaDestroyBuffer" fn(Display, u32);
    map: "vaMapBuffer" fn(Display, u32, *mut *mut c_void);
    unmap: "vaUnmapBuffer" fn(Display, u32);
    begin: "vaBeginPicture" fn(Display, u32, u32);
    render: "vaRenderPicture" fn(Display, u32, *mut u32, c_int);
    end: "vaEndPicture" fn(Display, u32);
    sync: "vaSyncSurface" fn(Display, u32);
    derive_image: "vaDeriveImage" fn(Display, u32, *mut c_void);
    destroy_image: "vaDestroyImage" fn(Display, u32);
    create_image: "vaCreateImage" fn(Display, *mut c_void, c_int, c_int, *mut c_void);
    get_image: "vaGetImage" fn(Display, u32, c_int, c_int, c_uint, c_uint, u32);
    config_attributes: "vaGetConfigAttributes" fn(Display, c_int, c_int, *mut Attribute, c_int);
}

fn unavailable(s: impl std::fmt::Display) -> MediaError {
    MediaError::UnsupportedCodec(format!("VA-API: {s}"))
}

fn check(status: c_int, what: &str) -> Result<()> {
    if status == 0 { Ok(()) } else { Err(MediaError::Codec(format!("VA-API: {what} failed with status {status}"))) }
}

/// Runs `start` on each DRM render node (one per GPU, numbered from 128) until one works.
fn on_node<T>(start: impl Fn(File) -> Result<T>) -> Result<T> {
    let mut last = unavailable("no DRM render node");
    for number in 128..136 {
        let Ok(node) = File::options().read(true).write(true).open(format!("/dev/dri/renderD{number}")) else {
            continue;
        };
        match start(node) {
            Ok(found) => return Ok(found),
            Err(e) => last = e,
        }
    }
    Err(last)
}

/// A VAImage in NV12 to read surfaces of `size` back through; its id is the first word, INVALID until made.
fn new_image(api: &Api, display: Display, (w, h): (u32, u32)) -> Result<Block> {
    let mut image = Block::new(120);
    image.word(0, INVALID);
    // VAImageFormat: NV12, least significant byte first, twelve bits per pixel.
    let mut format = Block::new(48);
    for (at, value) in [(0, NV12), (4, 1), (8, 12)] {
        format.word(at, value);
    }
    // SAFETY: `format` and `image` have their structures' sizes.
    check(
        unsafe {
            (api.create_image)(
                display,
                format.bytes().as_mut_ptr().cast(),
                w.next_multiple_of(2) as c_int,
                h.next_multiple_of(2) as c_int,
                image.bytes().as_mut_ptr().cast(),
            )
        },
        "creating a picture to read into",
    )?;
    Ok(image)
}

/// Copies a decoded surface of `size` out through `image` as planar 4:2:0, cut to the `visible` rectangle.
fn read_surface(
    api: &Api,
    display: Display,
    surface: u32,
    image: &mut Block,
    (w, h): (u32, u32),
    visible: (usize, usize, usize, usize),
) -> Result<VideoFrame> {
    let (id, buffer, size) = (image.get(0), image.get(52), image.get(60) as usize);
    let pitches = [image.get(68) as usize, image.get(72) as usize];
    let offsets = [image.get(80) as usize, image.get(84) as usize];
    let (ew, eh) = (w.next_multiple_of(2), h.next_multiple_of(2));
    // SAFETY: a decoded surface of this display, read into an image of its size.
    check(unsafe { (api.get_image)(display, surface, 0, 0, ew, eh, id) }, "reading a picture")?;
    let (ew, eh) = (ew as usize, eh as usize);
    if pitches.iter().any(|&p| p < ew)
        || offsets[0] + pitches[0] * eh > size
        || offsets[1] + pitches[1] * (eh / 2) > size
    {
        return Err(unavailable("the picture's layout does not fit its buffer"));
    }
    let mut data = null_mut();
    // SAFETY: the image's buffer.
    check(unsafe { (api.map)(display, buffer, &mut data) }, "mapping a picture")?;
    if data.is_null() {
        return Err(unavailable("the picture did not map"));
    }
    // SAFETY: the mapping holds `size` bytes, and both planes were checked to lie within it.
    let mapped = unsafe { std::slice::from_raw_parts(data.cast::<u8>(), size) };
    let mut nv12 = Vec::with_capacity(ew * eh * 3 / 2);
    for (plane, rows) in [(0, eh), (1, eh / 2)] {
        for row in 0..rows {
            nv12.extend_from_slice(&mapped[offsets[plane] + row * pitches[plane]..][..ew]);
        }
    }
    // SAFETY: mapped above.
    check(unsafe { (api.unmap)(display, buffer) }, "unmapping a picture")?;
    nv12_to_planar(&nv12, (ew, eh), visible)
}

/// Writes the bits of a parameter set.
#[derive(Default)]
struct Writer {
    bytes: Vec<u8>,
    held: u8,
    count: u8,
}

impl Writer {
    fn bits(&mut self, count: u32, value: u32) {
        for i in (0..count).rev() {
            self.held = self.held << 1 | (value >> i & 1) as u8;
            self.count += 1;
            if self.count == 8 {
                self.bytes.push(self.held);
                (self.held, self.count) = (0, 0);
            }
        }
    }

    fn ue(&mut self, value: u32) {
        let code = value + 1;
        let length = 32 - code.leading_zeros();
        self.bits(length - 1, 0);
        self.bits(length, code);
    }

    /// Ends the set and returns it as a NAL unit behind a start code, with emulation prevention.
    fn nal(mut self, header: u8) -> Vec<u8> {
        self.bits(1, 1);
        while self.count != 0 {
            self.bits(1, 0);
        }
        let mut out = vec![0, 0, 0, 1, header];
        let mut zeros = 0;
        for byte in self.bytes {
            if zeros >= 2 && byte <= 3 {
                out.push(3);
                zeros = 0;
            }
            zeros = if byte == 0 { zeros + 1 } else { 0 };
            out.push(byte);
        }
        out
    }
}

/// The SPS and PPS that say what the sequence and picture parameters tell the driver.
fn parameter_sets(main: bool, mbs: (u32, u32), size: (u32, u32), fps: (u32, u32)) -> Vec<u8> {
    let mut s = Writer::default();
    s.bits(8, if main { 77 } else { 66 });
    // constraint_set0 and 1 for constrained baseline.
    s.bits(8, if main { 0 } else { 0xc0 });
    s.bits(8, u32::from(LEVEL));
    // seq_parameter_set_id, log2_max_frame_num - 4, pic_order_cnt_type, log2_max_poc_lsb - 4, max_num_ref_frames.
    for value in [0, 4, 0, 4, 1] {
        s.ue(value);
    }
    s.bits(1, 0);
    s.ue(mbs.0 - 1);
    s.ue(mbs.1 - 1);
    // frame_mbs_only, direct_8x8_inference.
    s.bits(2, 3);
    let crop = ((mbs.0 * 16 - size.0) / 2, (mbs.1 * 16 - size.1) / 2);
    let cropped = crop != (0, 0);
    s.bits(1, u32::from(cropped));
    if cropped {
        for value in [0, crop.0, 0, crop.1] {
            s.ue(value);
        }
    }
    // A VUI holding the timing only.
    s.bits(1, 1);
    s.bits(4, 0);
    s.bits(1, 1);
    s.bits(32, fps.1);
    s.bits(32, fps.0.saturating_mul(2));
    s.bits(5, 0);
    let mut out = s.nal(0x67);

    let mut p = Writer::default();
    p.ue(0);
    p.ue(0);
    p.bits(1, u32::from(main));
    p.bits(1, 0);
    // One slice group, one reference in each list.
    for _ in 0..3 {
        p.ue(0);
    }
    p.bits(3, 0);
    // pic_init_qp, pic_init_qs and the chroma offset, all at their zero points.
    for _ in 0..3 {
        p.ue(0);
    }
    // deblocking_filter_control_present; no constrained intra or redundant pictures.
    p.bits(3, 4);
    out.extend(p.nal(0x68));
    out
}

struct Vaapi {
    api: Api,
    _node: File,
    display: Display,
    config: u32,
    context: u32,
    /// The input picture, then two reconstructions that take turns as reference.
    surfaces: [u32; 3],
    coded: u32,
    main: bool,
    /// The packed headers the driver takes: 1 sequence, 2 picture, 4 slice.
    packed: u32,
    options: EncodeOptions,
    mbs: (u32, u32),
    gop: u32,
    /// Frames encoded, and key frames started.
    count: u64,
    keys: u16,
    packets: VecDeque<Encoded>,
}

/// SAFETY: a VA display may be used from any thread, one at a time, which `&mut self` ensures.
unsafe impl Send for Vaapi {}

impl Drop for Vaapi {
    fn drop(&mut self) {
        // SAFETY: each object is destroyed once, before the display it lives on.
        unsafe {
            if self.coded != INVALID {
                (self.api.destroy_buffer)(self.display, self.coded);
            }
            if self.context != INVALID {
                (self.api.destroy_context)(self.display, self.context);
            }
            if self.surfaces[0] != INVALID {
                (self.api.destroy_surfaces)(self.display, self.surfaces.as_mut_ptr(), 3);
            }
            if self.config != INVALID {
                (self.api.destroy_config)(self.display, self.config);
            }
            (self.api.terminate)(self.display);
        }
    }
}

pub(crate) fn open_encoder(options: &EncodeOptions) -> Result<Box<dyn Encoder>> {
    if !matches!(options.codec, Codec::H264 | Codec::Hevc | Codec::Av1) {
        return Err(unavailable("encodes H.264, H.265 and AV1 only"));
    }
    let mut last = unavailable("no DRM render node");
    // One node per GPU, numbered from 128.
    for number in 128..136 {
        let Ok(node) = File::options().read(true).write(true).open(format!("/dev/dri/renderD{number}")) else {
            continue;
        };
        match start(node, options) {
            Ok(encoder) => return Ok(Box::new(encoder)),
            Err(e) => last = e,
        }
    }
    Err(last)
}

fn start(node: File, options: &EncodeOptions) -> Result<Vaapi> {
    let api = Api::load()?;
    // SAFETY: the node stays open as long as the display, which `Vaapi` keeps both of.
    let display = unsafe { (api.display_drm)(node.as_raw_fd()) };
    if display.is_null() {
        return Err(unavailable("no display on the render node"));
    }
    let (mut major, mut minor) = (0, 0);
    // SAFETY: a fresh display.
    check(unsafe { (api.initialize)(display, &mut major, &mut minor) }, "initialising the driver")?;
    let (w, h) = (options.width, options.height);
    let mbs = (w.div_ceil(16), h.div_ceil(16));
    // A key frame every two seconds.
    let gop = (2 * u64::from(options.fps.0) / u64::from(options.fps.1)).clamp(1, u64::from(u32::MAX)) as u32;
    let mut va = Vaapi {
        api,
        _node: node,
        display,
        config: INVALID,
        context: INVALID,
        surfaces: [INVALID; 3],
        coded: INVALID,
        main: true,
        packed: 0,
        options: *options,
        mbs,
        gop,
        count: 0,
        keys: 0,
        packets: VecDeque::new(),
    };

    let hevc = options.codec == Codec::Hevc;
    let av1 = options.codec == Codec::Av1;
    let profiles: &[c_int] = if hevc {
        &[HEVC_MAIN]
    } else if av1 {
        &[AV1_PROFILE0]
    } else {
        &[MAIN, CONSTRAINED_BASELINE]
    };
    let mut made = unavailable(format!("the GPU has no {} encoder", options.codec.name()));
    'search: for &profile in profiles {
        for entry in [ENCODE_SLICE, ENCODE_SLICE_LOW_POWER] {
            // H.265 slice headers are not the driver's to write everywhere: take the packed headers it accepts.
            let mut packed = 0;
            if hevc || av1 {
                let mut wanted = [Attribute { kind: ATTRIBUTE_PACKED_HEADERS, value: 0 }];
                // SAFETY: one attribute to fill.
                let asked = check(
                    unsafe { (va.api.config_attributes)(display, profile, entry, wanted.as_mut_ptr(), 1) },
                    "asking for the packed headers",
                );
                if asked.is_ok() && wanted[0].value != ATTRIBUTE_UNSUPPORTED {
                    packed = wanted[0].value & 7;
                }
            }
            let mut attributes = [
                Attribute { kind: ATTRIBUTE_RT_FORMAT, value: YUV420 },
                Attribute { kind: ATTRIBUTE_RATE_CONTROL, value: CBR },
                Attribute { kind: ATTRIBUTE_PACKED_HEADERS, value: packed },
            ];
            let count = if packed != 0 { 3 } else { 2 };
            // The driver cannot write AV1 headers: both of them are ours to pass.
            if av1 && packed & 3 != 3 {
                made = unavailable("the AV1 encoder takes no packed headers");
                continue;
            }
            // SAFETY: the attributes counted and a place for the id.
            match check(
                unsafe {
                    (va.api.create_config)(display, profile, entry, attributes.as_mut_ptr(), count, &mut va.config)
                },
                "configuring the encoder",
            ) {
                Ok(()) => {
                    va.main = profile == MAIN;
                    va.packed = packed;
                    break 'search;
                }
                Err(e) => {
                    va.config = INVALID;
                    made = e;
                }
            }
        }
    }
    if va.config == INVALID {
        return Err(made);
    }
    let (cw, ch) = (mbs.0 * 16, mbs.1 * 16);
    // SAFETY: counts match the arrays; sizes are at most 8192, so they fit.
    unsafe {
        check(
            (va.api.create_surfaces)(display, YUV420, cw, ch, va.surfaces.as_mut_ptr(), 3, null_mut(), 0),
            "creating surfaces",
        )?;
        check(
            (va.api.create_context)(
                display,
                va.config,
                cw as c_int,
                ch as c_int,
                PROGRESSIVE,
                va.surfaces.as_mut_ptr(),
                3,
                &mut va.context,
            ),
            "creating a context",
        )?;
        let size = cw * ch * 3 / 2 + 0x1_0000;
        check(
            (va.api.create_buffer)(display, va.context, CODED_BUFFER, size, 1, null(), &mut va.coded),
            "creating the output buffer",
        )?;
    }
    Ok(va)
}

impl Vaapi {
    /// Writes the frame into the input surface through an image of it.
    fn upload(&mut self, y: &[u8], u: &[u8], v: &[u8]) -> Result<()> {
        let (w, h) = (self.options.width as usize, self.options.height as usize);
        let mut image = Block::new(120);
        // SAFETY: a VAImage to fill, for a surface of this display.
        check(
            unsafe { (self.api.derive_image)(self.display, self.surfaces[0], image.bytes().as_mut_ptr().cast()) },
            "reaching the input surface",
        )?;
        let word = |image: &mut Block, at: usize| u32::from_ne_bytes(std::array::from_fn(|i| image.bytes()[at + i]));
        let (id, format, buffer, size) =
            (word(&mut image, 0), word(&mut image, 4), word(&mut image, 52), word(&mut image, 60) as usize);
        let pitches = [word(&mut image, 68) as usize, word(&mut image, 72) as usize];
        let offsets = [word(&mut image, 80) as usize, word(&mut image, 84) as usize];
        let fits = format == NV12
            && pitches.iter().all(|&p| p >= w)
            && offsets[0] + pitches[0] * h <= size
            && offsets[1] + pitches[1] * (h / 2) <= size;
        let written = (|| {
            if !fits {
                return Err(unavailable("the input surface is not NV12 of the picture's size"));
            }
            let mut data = null_mut();
            // SAFETY: the image's buffer.
            check(unsafe { (self.api.map)(self.display, buffer, &mut data) }, "mapping the input surface")?;
            if data.is_null() {
                return Err(unavailable("the input surface did not map"));
            }
            // SAFETY: the mapping holds `size` bytes, and both planes were checked to lie within it.
            let mapped = unsafe { std::slice::from_raw_parts_mut(data.cast::<u8>(), size) };
            for (row, line) in y.chunks_exact(w).enumerate() {
                mapped[offsets[0] + row * pitches[0]..][..w].copy_from_slice(line);
            }
            for (row, (u, v)) in u.chunks_exact(w / 2).zip(v.chunks_exact(w / 2)).enumerate() {
                let line = &mut mapped[offsets[1] + row * pitches[1]..][..w];
                for ((pair, &u), &v) in line.chunks_exact_mut(2).zip(u).zip(v) {
                    pair.copy_from_slice(&[u, v]);
                }
            }
            // SAFETY: mapped just above.
            check(unsafe { (self.api.unmap)(self.display, buffer) }, "unmapping the input surface")
        })();
        // SAFETY: the image derived above.
        unsafe { (self.api.destroy_image)(self.display, id) };
        written
    }

    /// The rate control and frame rate buffers of a sequence.
    fn rate_buffers(&self, qp: u8) -> Vec<(c_int, Block)> {
        let o = &self.options;
        let mut rate = Block::new(4 + 60);
        rate.word(0, MISC_RATE_CONTROL);
        for (at, value) in [(0, o.bitrate), (4, 100), (8, 1000), (12, u32::from(qp))] {
            rate.word(4 + at, value);
        }
        let mut buffers = vec![(MISC_BUFFER, rate)];
        if o.fps.0 <= 0xffff && o.fps.1 <= 0xffff {
            let mut speed = Block::new(4 + 24);
            speed.word(0, MISC_FRAME_RATE);
            speed.word(4, o.fps.0 | o.fps.1 << 16);
            buffers.push((MISC_BUFFER, speed));
        }
        buffers
    }

    /// The parameter buffers of one frame.
    fn parameters(&self, key: bool, number: u32) -> Vec<(c_int, Block)> {
        match self.options.codec {
            Codec::Hevc => return hevc_enc::parameters(self, key, number),
            Codec::Av1 | Codec::Mjpeg => return av1_enc::parameters(self, key, number),
            _ => {}
        }
        let o = &self.options;
        let order = number * 2 % COUNTER;
        let frame = number % COUNTER;
        let recon = self.surfaces[1 + (self.count % 2) as usize];
        let reference = (!key).then(|| {
            (
                self.surfaces[1 + ((self.count + 1) % 2) as usize],
                (number - 1) % COUNTER,
                SHORT_TERM,
                (number - 1) * 2 % COUNTER,
            )
        });
        let mut buffers = Vec::new();
        if key {
            let mut s = Block::new(1132);
            s.byte(1, LEVEL);
            s.word(4, self.gop);
            s.word(8, self.gop);
            s.word(12, 1);
            s.word(16, o.bitrate);
            s.word(20, 1);
            s.half(24, self.mbs.0 as u16);
            s.half(26, self.mbs.1 as u16);
            // 4:2:0, frames only, direct 8x8 inference, eight-bit frame numbers and order counts.
            s.word(28, 1 | 1 << 2 | 1 << 5 | 4 << 6 | 4 << 12);
            let crop = ((self.mbs.0 * 16 - o.width) / 2, (self.mbs.1 * 16 - o.height) / 2);
            s.byte(1068, u8::from(crop != (0, 0)));
            s.word(1076, crop.0);
            s.word(1084, crop.1);
            // A VUI holding the timing.
            s.byte(1088, 1);
            s.word(1092, 1 << 1);
            s.word(1108, o.fps.1);
            s.word(1112, o.fps.0.saturating_mul(2));
            buffers.push((SEQUENCE_BUFFER, s));

            let mut rate = Block::new(4 + 60);
            rate.word(0, MISC_RATE_CONTROL);
            for (at, value) in [(0, o.bitrate), (4, 100), (8, 1000), (12, u32::from(QP))] {
                rate.word(4 + at, value);
            }
            buffers.push((MISC_BUFFER, rate));
            if o.fps.0 <= 0xffff && o.fps.1 <= 0xffff {
                let mut speed = Block::new(4 + 24);
                speed.word(0, MISC_FRAME_RATE);
                speed.word(4, o.fps.0 | o.fps.1 << 16);
                buffers.push((MISC_BUFFER, speed));
            }
        }
        let mut p = Block::new(648);
        p.picture(0, Some((recon, frame, 0, order)));
        for i in 0..16 {
            p.picture(36 + 36 * i, if i == 0 { reference } else { None });
        }
        p.word(612, self.coded);
        p.half(620, frame as u16);
        p.byte(622, QP);
        // IDR, a reference, CABAC in the main profile, deblocking control in the slice headers.
        p.word(628, u32::from(key) | 1 << 1 | u32::from(self.main) << 3 | 1 << 9);
        buffers.push((PICTURE_BUFFER, p));

        let mut s = Block::new(3140);
        s.word(4, self.mbs.0 * self.mbs.1);
        s.word(8, INVALID);
        // slice_type: I or P.
        s.byte(12, if key { 2 } else { 0 });
        s.half(14, self.keys);
        s.half(16, order as u16);
        for i in 0..32 {
            s.picture(36 + 36 * i, if i == 0 { reference } else { None });
            s.picture(1188 + 36 * i, None);
        }
        buffers.push((SLICE_BUFFER, s));
        buffers
    }

    /// Encodes the input surface into the coded buffer.
    fn run(&mut self, buffers: Vec<(c_int, Block)>) -> Result<()> {
        let mut ids = Vec::new();
        let result = (|| {
            for (kind, mut block) in buffers {
                let mut id = INVALID;
                let bytes = block.bytes();
                // SAFETY: one element of the block's size, which the driver copies.
                check(
                    unsafe {
                        (self.api.create_buffer)(
                            self.display,
                            self.context,
                            kind,
                            bytes.len() as c_uint,
                            1,
                            bytes.as_ptr().cast(),
                            &mut id,
                        )
                    },
                    "creating a parameter buffer",
                )?;
                ids.push(id);
            }
            // SAFETY: this display's context, surface and the buffers just made.
            unsafe {
                check((self.api.begin)(self.display, self.context, self.surfaces[0]), "starting a picture")?;
                let rendered = check(
                    (self.api.render)(self.display, self.context, ids.as_mut_ptr(), ids.len() as c_int),
                    "passing the parameters",
                );
                // A started picture is always ended.
                let ended = check((self.api.end)(self.display, self.context), "encoding");
                rendered.and(ended)?;
                check((self.api.sync)(self.display, self.surfaces[0]), "waiting for the encoder")
            }
        })();
        for id in ids {
            // SAFETY: made above; the picture that used it is done.
            unsafe { (self.api.destroy_buffer)(self.display, id) };
        }
        result
    }

    /// Reads the coded buffer.
    fn read(&mut self) -> Result<Vec<u8>> {
        let mut first = null_mut();
        // SAFETY: the coded buffer of the picture just synchronised.
        check(unsafe { (self.api.map)(self.display, self.coded, &mut first) }, "mapping the packet")?;
        let mut data = Vec::new();
        let mut overflowed = false;
        let mut segment = first.cast::<Segment>().cast_const();
        // SAFETY: a mapped coded buffer is a list of segments, each with `size` bytes, until unmapped.
        unsafe {
            while let Some(s) = segment.as_ref() {
                overflowed |= s.status & OVERFLOW != 0;
                if !s.data.is_null() {
                    data.extend_from_slice(std::slice::from_raw_parts(s.data, s.size as usize));
                }
                segment = s.next;
            }
        }
        // SAFETY: mapped above.
        check(unsafe { (self.api.unmap)(self.display, self.coded) }, "unmapping the packet")?;
        if overflowed || data.is_empty() {
            return Err(MediaError::Codec("VA-API: the packet did not fit its buffer".into()));
        }
        Ok(data)
    }
}

impl Encoder for Vaapi {
    fn name(&self) -> &'static str {
        "VA-API"
    }

    fn send(&mut self, frame: &VideoFrame, pts: i64) -> Result<()> {
        let (w, h) = (self.options.width as usize, self.options.height as usize);
        let (luma, chroma) = (w * h, w * h / 4);
        if frame.format != PixelFormat::Yuv420P
            || (frame.width as usize, frame.height as usize) != (w, h)
            || frame.data.len() < luma + 2 * chroma
        {
            return Err(unavailable("the frame is not the planar 4:2:0 size the encoder was made for"));
        }
        let (y, rest) = frame.data.split_at(luma);
        let (u, v) = rest[..2 * chroma].split_at(chroma);
        self.upload(y, u, v)?;
        let number = (self.count % u64::from(self.gop)) as u32;
        let key = number == 0;
        if key {
            self.keys = self.keys.wrapping_add(1);
        }
        let buffers = self.parameters(key, number);
        self.run(buffers)?;
        let mut data = self.read()?;
        // Some drivers write the parameter sets themselves; the others leave them to us.
        if self.options.codec == Codec::Av1 {
            // A temporal unit begins with its delimiter, which the driver leaves out.
            if data.first() != Some(&0x12) {
                data.splice(0..0, [0x12, 0]);
            }
        } else if key && self.options.codec == Codec::Hevc {
            if !crate::h264dec::split_annexb(&data).iter().any(|n| n.first().is_some_and(|&b| b >> 1 & 0x3f == 32)) {
                let sets = hevc_enc::parameter_sets(
                    (self.mbs.0 * 16, self.mbs.1 * 16),
                    (self.options.width, self.options.height),
                );
                data.splice(0..0, sets.concat());
            }
        } else if key && !crate::h264dec::split_annexb(&data).iter().any(|n| n.first().is_some_and(|&b| b & 0x1f == 7))
        {
            let mut whole =
                parameter_sets(self.main, self.mbs, (self.options.width, self.options.height), self.options.fps);
            whole.append(&mut data);
            data = whole;
        }
        self.count += 1;
        self.packets.push_back(Encoded { data, pts, key_frame: key });
        /// Every frame gives its packet at once.
        Ok(())
    }

    fn flush(&mut self) -> Result<()> {
        Ok(())
    }

    fn receive(&mut self) -> Option<Encoded> {
        self.packets.pop_front()
    }
}
