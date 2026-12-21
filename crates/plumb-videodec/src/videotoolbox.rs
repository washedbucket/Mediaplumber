//! Video decoding and encoding on Apple's media engine through VideoToolbox, the system interface beside Metal (Metal
//! itself has no video decoder). The frameworks come with macOS.
//!
//! Decodes H.264, HEVC, VP9 and AV1 (what the Mac's engine has, as 8-bit 4:2:0) and encodes H.264 and HEVC; Apple's
//! engines encode neither VP9 nor AV1.

use std::collections::VecDeque;
use std::ffi::c_void;
use std::ptr::{null, null_mut};
use std::sync::Mutex;

use crate::core::{MediaError, PixelFormat, Result, VideoFrame};
use crate::h264dpb::{Display, Dpb, Pps, Sets, Slice, Sps};
use crate::hevc;
use crate::hw::{EncodeOptions, Encoded, Encoder, Engine};
use crate::videodec::Codec;
use crate::vpxheaders::{self, Bits, Setup};

type Ref = *const c_void;
type Status = i32;

#[repr(C)]
#[derive(Clone, Copy)]
struct Time {
    value: i64,
    timescale: i32,
    flags: u32,
    epoch: i64,
}

#[repr(C)]
struct CallbackRecord {
    callback: unsafe extern "C" fn(*mut c_void, *mut c_void, Status, u32, Ref, Time, Time),
    context: *mut c_void,
}

#[link(name = "CoreFoundation", kind = "framework")]
unsafe extern "C" {
    static kCFTypeDictionaryKeyCallBacks: c_void;
    static kCFTypeDictionaryValueCallBacks: c_void;
    fn CFDictionaryCreate(
        allocator: Ref,
        keys: *const Ref,
        values: *const Ref,
        count: isize,
        key_callbacks: *const c_void,
        value_callbacks: *const c_void,
    ) -> Ref;
    fn CFNumberCreate(allocator: Ref, kind: isize, value: *const c_void) -> Ref;
    static kCFBooleanTrue: Ref;
    static kCFBooleanFalse: Ref;
    fn CFRelease(object: Ref);
    fn CFStringCreateWithCString(allocator: Ref, text: *const u8, encoding: u32) -> Ref;
    fn CFDataCreate(allocator: Ref, bytes: *const u8, length: isize) -> Ref;
}

#[link(name = "CoreMedia", kind = "framework")]
unsafe extern "C" {
    static kCMFormatDescriptionExtension_SampleDescriptionExtensionAtoms: Ref;
    fn CMVideoFormatDescriptionCreate(
        allocator: Ref,
        codec: u32,
        width: i32,
        height: i32,
        extensions: Ref,
        out: *mut Ref,
    ) -> Status;
    fn CMVideoFormatDescriptionCreateFromHEVCParameterSets(
        allocator: Ref,
        count: usize,
        sets: *const *const u8,
        sizes: *const usize,
        length_size: i32,
        extensions: Ref,
        out: *mut Ref,
    ) -> Status;
    fn CMVideoFormatDescriptionCreateFromH264ParameterSets(
        allocator: Ref,
        count: usize,
        sets: *const *const u8,
        sizes: *const usize,
        length_size: i32,
        out: *mut Ref,
    ) -> Status;
    fn CMBlockBufferCreateWithMemoryBlock(
        allocator: Ref,
        block: *mut c_void,
        length: usize,
        block_allocator: Ref,
        source: *const c_void,
        offset: usize,
        data_length: usize,
        flags: u32,
        out: *mut Ref,
    ) -> Status;
    fn CMBlockBufferReplaceDataBytes(source: *const c_void, destination: Ref, offset: usize, length: usize) -> Status;
    fn CMSampleBufferCreateReady(
        allocator: Ref,
        data: Ref,
        format: Ref,
        samples: isize,
        timings: isize,
        timing: *const c_void,
        sizes: isize,
        size: *const usize,
        out: *mut Ref,
    ) -> Status;
    fn CMSampleBufferGetDataBuffer(sample: Ref) -> Ref;
    fn CMSampleBufferGetFormatDescription(sample: Ref) -> Ref;
    fn CMBlockBufferGetDataLength(block: Ref) -> usize;
    fn CMBlockBufferCopyDataBytes(source: Ref, offset: usize, length: usize, destination: *mut c_void) -> Status;
    fn CMVideoFormatDescriptionGetH264ParameterSetAtIndex(
        format: Ref,
        index: usize,
        set: *mut *const u8,
        size: *mut usize,
        count: *mut usize,
        length_size: *mut i32,
    ) -> Status;
    fn CMVideoFormatDescriptionGetHEVCParameterSetAtIndex(
        format: Ref,
        index: usize,
        set: *mut *const u8,
        size: *mut usize,
        count: *mut usize,
        length_size: *mut i32,
    ) -> Status;
}

#[link(name = "CoreVideo", kind = "framework")]
unsafe extern "C" {
    static kCVPixelBufferPixelFormatTypeKey: Ref;
    fn CVPixelBufferLockBaseAddress(buffer: Ref, flags: u64) -> Status;
    fn CVPixelBufferUnlockBaseAddress(buffer: Ref, flags: u64) -> Status;
    fn CVPixelBufferGetBaseAddressOfPlane(buffer: Ref, plane: usize) -> *const u8;
    fn CVPixelBufferGetBytesPerRowOfPlane(buffer: Ref, plane: usize) -> usize;
    fn CVPixelBufferGetWidth(buffer: Ref) -> usize;
    fn CVPixelBufferGetHeight(buffer: Ref) -> usize;
    fn CVPixelBufferCreate(
        allocator: Ref,
        width: usize,
        height: usize,
        format: u32,
        attributes: Ref,
        out: *mut Ref,
    ) -> Status;
}

#[link(name = "VideoToolbox", kind = "framework")]
unsafe extern "C" {
    fn VTDecompressionSessionCreate(
        allocator: Ref,
        format: Ref,
        specification: Ref,
        attributes: Ref,
        callback: *const CallbackRecord,
        out: *mut Ref,
    ) -> Status;
    fn VTDecompressionSessionDecodeFrame(
        session: Ref,
        sample: Ref,
        flags: u32,
        frame_context: *mut c_void,
        info: *mut u32,
    ) -> Status;
    fn VTDecompressionSessionWaitForAsynchronousFrames(session: Ref) -> Status;
    fn VTDecompressionSessionInvalidate(session: Ref);
    fn VTIsHardwareDecodeSupported(codec: u32) -> u8;
    fn VTRegisterSupplementalVideoDecoderIfAvailable(codec: u32);
    static kVTVideoEncoderSpecification_RequireHardwareAcceleratedVideoEncoder: Ref;
    static kVTCompressionPropertyKey_AverageBitRate: Ref;
    static kVTCompressionPropertyKey_ExpectedFrameRate: Ref;
    static kVTCompressionPropertyKey_AllowFrameReordering: Ref;
    static kVTCompressionPropertyKey_RealTime: Ref;
    fn VTCompressionSessionCreate(
        allocator: Ref,
        width: i32,
        height: i32,
        codec: u32,
        specification: Ref,
        source_attributes: Ref,
        data_allocator: Ref,
        callback: unsafe extern "C" fn(*mut c_void, *mut c_void, Status, u32, Ref),
        context: *mut c_void,
        out: *mut Ref,
    ) -> Status;
    fn VTCompressionSessionEncodeFrame(
        session: Ref,
        image: Ref,
        pts: Time,
        duration: Time,
        properties: Ref,
        frame_context: *mut c_void,
        info: *mut u32,
    ) -> Status;
    fn VTCompressionSessionCompleteFrames(session: Ref, until: Time) -> Status;
    fn VTCompressionSessionInvalidate(session: Ref);
    fn VTSessionSetProperty(session: Ref, key: Ref, value: Ref) -> Status;
}

fn unavailable(s: &str) -> MediaError {
    MediaError::UnsupportedCodec(format!("VideoToolbox: {s}"))
}

fn check(status: Status, what: &str) -> Result<()> {
    if status == 0 { Ok(()) } else { Err(MediaError::Codec(format!("VideoToolbox: {what} failed with {status}"))) }
}

/// An owned Core Foundation object.
struct Owned(Ref);

impl Drop for Owned {
    fn drop(&mut self) {
        if !self.0.is_null() {
            // SAFETY: a reference this value owns.
            unsafe { CFRelease(self.0) };
        }
    }
}

type Picture = Option<Result<VideoFrame>>;

struct Session {
    session: Owned,
    format: Owned,
    /// The parameter sets or setup record the session was made from.
    made_from: Vec<Vec<u8>>,
}

impl Drop for Session {
    fn drop(&mut self) {
        // SAFETY: a live session; invalidating it waits for nothing, as every frame was waited for.
        unsafe { VTDecompressionSessionInvalidate(self.session.0) };
    }
}

/// Copies a bi-planar 4:2:0 pixel buffer out as three planes.
///
/// Safety:
/// `buffer` is a live CVPixelBuffer of that format.
unsafe fn copy(buffer: Ref) -> Result<VideoFrame> {
    unsafe {
        // Read only.
        check(CVPixelBufferLockBaseAddress(buffer, 1), "locking a picture")?;
        let (w, h) = (CVPixelBufferGetWidth(buffer), CVPixelBufferGetHeight(buffer));
        let (cw, ch) = (w.div_ceil(2), h.div_ceil(2));
        let planes = [0, 1]
            .map(|p| (CVPixelBufferGetBaseAddressOfPlane(buffer, p), CVPixelBufferGetBytesPerRowOfPlane(buffer, p)));
        let usable = !planes[0].0.is_null() && !planes[1].0.is_null() && planes[0].1 >= w && planes[1].1 >= 2 * cw;
        let mut data = Vec::new();
        if usable {
            data.reserve(w * h + 2 * cw * ch);
            for row in 0..h {
                data.extend_from_slice(std::slice::from_raw_parts(planes[0].0.add(row * planes[0].1), w));
            }
            for component in 0..2 {
                for row in 0..ch {
                    let line = std::slice::from_raw_parts(planes[1].0.add(row * planes[1].1), 2 * cw);
                    data.extend(line.iter().skip(component).step_by(2));
                }
            }
        }
        CVPixelBufferUnlockBaseAddress(buffer, 1);
        if !usable {
            return Err(unavailable("the picture is not bi-planar"));
        }
        Ok(VideoFrame { width: w as u32, height: h as u32, format: PixelFormat::Yuv420P, data, stride: w as u32 })
    }
}

unsafe extern "C" fn decoded(
    _: *mut c_void,
    frame: *mut c_void,
    status: Status,
    _: u32,
    buffer: Ref,
    _: Time,
    _: Time,
) {
    // SAFETY: `frame` is the `Picture` of the decode call in progress, which waits for this callback.
    let picture = unsafe { &mut *frame.cast::<Picture>() };
    *picture = match check(status, "decoding") {
        /// SAFETY: a successful callback hands out the decoded buffer, if the frame was not dropped.
        Ok(()) if !buffer.is_null() => Some(unsafe { copy(buffer) }),
        Ok(()) => None,
        Err(e) => Some(Err(e)),
    };
}

/// A one-entry dictionary, which retains both.
///
/// Safety:
/// `key` and `value` are live Core Foundation objects.
unsafe fn dictionary(key: Ref, value: Ref) -> Owned {
    /// SAFETY: the caller's; the callbacks are the ones for Core Foundation objects.
    Owned(unsafe {
        CFDictionaryCreate(
            null(),
            &key,
            &value,
            1,
            &raw const kCFTypeDictionaryKeyCallBacks,
            &raw const kCFTypeDictionaryValueCallBacks,
        )
    })
}

/// A decompression session handing out 8-bit bi-planar pictures.
fn session(format: Owned, made_from: Vec<Vec<u8>>) -> Result<Session> {
    // SAFETY: Core Foundation and VideoToolbox calls with their documented signatures; each created object is owned by
    // an `Owned`.
    unsafe {
        // '420v': bi-planar 4:2:0 in video range. kCFNumberSInt32Type is 3.
        let kind: i32 = i32::from_be_bytes(*b"420v");
        let number = Owned(CFNumberCreate(null(), 3, (&raw const kind).cast()));
        let attributes = dictionary(kCVPixelBufferPixelFormatTypeKey, number.0);
        let record = CallbackRecord { callback: decoded, context: null_mut() };
        let mut session = null();
        check(
            VTDecompressionSessionCreate(null(), format.0, null(), attributes.0, &record, &mut session),
            "creating a session",
        )?;
        Ok(Session { session: Owned(session), format, made_from })
    }
}

/// Decodes one frame and waits for its picture, if it shows one.
fn run(session: &Session, data: &[u8]) -> Result<Option<VideoFrame>> {
    let mut picture: Picture = None;
    // SAFETY: the block owns a copy of `data`; the decode is synchronous (no flags) and waited for, so `picture`
    // outlives the callback.
    unsafe {
        let mut block = null();
        // kCMBlockBufferAssureMemoryNowFlag.
        check(
            CMBlockBufferCreateWithMemoryBlock(
                null(),
                null_mut(),
                data.len(),
                null(),
                null(),
                0,
                data.len(),
                1,
                &mut block,
            ),
            "allocating",
        )?;
        let block = Owned(block);
        check(CMBlockBufferReplaceDataBytes(data.as_ptr().cast(), block.0, 0, data.len()), "copying")?;
        let mut sample = null();
        let size = data.len();
        check(
            CMSampleBufferCreateReady(null(), block.0, session.format.0, 1, 0, null(), 1, &size, &mut sample),
            "wrapping a picture",
        )?;
        let sample = Owned(sample);
        let mut info = 0;
        let status =
            VTDecompressionSessionDecodeFrame(session.session.0, sample.0, 0, (&raw mut picture).cast(), &mut info);
        VTDecompressionSessionWaitForAsynchronousFrames(session.session.0);
        check(status, "decoding")?;
    }
    picture.transpose()
}

fn h264_session(sps: &[u8], pps: &[u8]) -> Result<Session> {
    let sets = [sps.as_ptr(), pps.as_ptr()];
    let sizes = [sps.len(), pps.len()];
    let mut format = null();
    // SAFETY: two parameter sets with their sizes.
    check(
        unsafe {
            CMVideoFormatDescriptionCreateFromH264ParameterSets(
                null(),
                2,
                sets.as_ptr(),
                sizes.as_ptr(),
                4,
                &mut format,
            )
        },
        "reading the parameter sets",
    )?;
    session(Owned(format), vec![sps.to_vec(), pps.to_vec()])
}

fn hevc_session(parameters: Vec<Vec<u8>>) -> Result<Session> {
    let sets: Vec<*const u8> = parameters.iter().map(|p| p.as_ptr()).collect();
    let sizes: Vec<usize> = parameters.iter().map(Vec::len).collect();
    let mut format = null();
    // SAFETY: as many pointers as sizes, each set that long.
    check(
        unsafe {
            CMVideoFormatDescriptionCreateFromHEVCParameterSets(
                null(),
                sets.len(),
                sets.as_ptr(),
                sizes.as_ptr(),
                4,
                null(),
                &mut format,
            )
        },
        "reading the parameter sets",
    )?;
    session(Owned(format), parameters)
}

/// A session for VP9 or AV1, described by the record an MP4 file would carry.
fn record_session(kind: u32, atom: &[u8], setup: &Setup) -> Result<Session> {
    let side = |n: u32| i32::try_from(n).map_err(|_| unavailable("the picture is too large"));
    // SAFETY: Core Foundation and Core Media calls with their documented signatures; `atom` ends in a NUL and
    // 0x08000100 is UTF-8.
    let format = unsafe {
        let name = Owned(CFStringCreateWithCString(null(), atom.as_ptr(), 0x0800_0100));
        let record = Owned(CFDataCreate(null(), setup.config.as_ptr(), setup.config.len() as isize));
        let atoms = dictionary(name.0, record.0);
        let extensions = dictionary(kCMFormatDescriptionExtension_SampleDescriptionExtensionAtoms, atoms.0);
        let mut format = null();
        check(
            CMVideoFormatDescriptionCreate(
                null(),
                kind,
                side(setup.width)?,
                side(setup.height)?,
                extensions.0,
                &mut format,
            ),
            "describing the stream",
        )?;
        Owned(format)
    };
    session(format, vec![setup.config.clone()])
}

/// VP9 and AV1: every packet is one sample, and pictures come out in the order they go in.
struct Recorded {
    codec: Codec,
    session: Option<Session>,
    out: VecDeque<(VideoFrame, i64)>,
}

/// SAFETY: VideoToolbox sessions may be used from any thread, one at a time, which `&mut self` ensures.
unsafe impl Send for Recorded {}

impl Engine for Recorded {
    fn name(&self) -> &'static str {
        "VideoToolbox"
    }

    fn send(&mut self, data: &[u8], pts: i64) -> Result<()> {
        if data.is_empty() {
            return Ok(());
        }
        let vp9 = self.codec == Codec::Vp9;
        let setup = if vp9 { vpxheaders::vp9_key_frame(data)? } else { vpxheaders::av1_sequence(data)? };
        if let Some(setup) = setup {
            if self.session.as_ref().is_none_or(|s| s.made_from[0] != setup.config) {
                let (kind, atom): (&[u8; 4], &[u8]) = if vp9 { (b"vp09", b"vpcC\0") } else { (b"av01", b"av1C\0") };
                self.session = Some(record_session(u32::from_be_bytes(*kind), atom, &setup)?);
            }
        }
        let session = self.session.as_ref().ok_or_else(|| unavailable("the stream does not start at a key frame"))?;
        if let Some(frame) = run(session, data)? {
            self.out.push_back((frame, pts));
        }
        Ok(())
    }

    fn flush(&mut self) -> Result<()> {
        Ok(())
    }

    fn receive(&mut self) -> Option<(VideoFrame, i64)> {
        self.out.pop_front()
    }
}

/// The picture being gathered: its place and its slices, each behind a four-byte length.
type Gathered = Option<(hevc::Place, Vec<u8>)>;

struct Hevc {
    parser: hevc::Decoder,
    /// The latest VPS and SPS, and the latest PPS of each id.
    parameters: Vec<((u8, u32), Vec<u8>)>,
    session: Option<Session>,
    display: Display,
    sequence: u32,
}

/// SAFETY: as for `Recorded`; the parser is never shared, and its reference counts stay inside it.
unsafe impl Send for Hevc {}

impl Hevc {
    fn picture(&mut self, (place, data): (hevc::Place, Vec<u8>), pts: i64) -> Result<()> {
        if place.sequence != self.sequence {
            self.sequence = place.sequence;
            self.display.show(0);
        }
        let parameters: Vec<Vec<u8>> = self.parameters.iter().map(|(_, n)| n.clone()).collect();
        if self.session.as_ref().is_none_or(|s| s.made_from != parameters) {
            self.session = Some(hevc_session(parameters)?);
        }
        let session = self.session.as_ref().ok_or_else(|| unavailable("no session"))?;
        let frame = run(session, &data)?;
        if let (Some(frame), true) = (frame, place.output) {
            self.display.push(place.poc, pts, frame, place.reorder);
        }
        Ok(())
    }
}

impl Engine for Hevc {
    fn name(&self) -> &'static str {
        "VideoToolbox"
    }

    fn send(&mut self, data: &[u8], pts: i64) -> Result<()> {
        let mut gathered: Gathered = None;
        for nal in crate::h264dec::split_annexb(data) {
            if nal.len() < 3 {
                continue;
            }
            let kind = nal[0] >> 1 & 63;
            let place = self.parser.place(nal)?;
            match kind {
                32..=34 => {
                    // VPS and SPS are kept one each; a PPS by its id, its first field.
                    let id = if kind == 34 { Bits::new(&nal[2..]).uvlc()? } else { 0 };
                    let key = (kind, id);
                    match self.parameters.iter_mut().find(|(k, _)| *k == key) {
                        Some(entry) => entry.1 = nal.to_vec(),
                        None => self.parameters.push((key, nal.to_vec())),
                    }
                }
                0..=31 => {
                    if let Some(place) = place {
                        if let Some(done) = gathered.replace((place, Vec::new())) {
                            if !done.0.skip {
                                self.picture(done, pts)?;
                            }
                        }
                    }
                    if let Some((_, bytes)) = &mut gathered {
                        let length = u32::try_from(nal.len()).map_err(|_| unavailable("a NAL unit is too large"))?;
                        bytes.extend_from_slice(&length.to_be_bytes());
                        bytes.extend_from_slice(nal);
                    }
                }
                _ => {}
            }
        }
        match gathered {
            Some(done) if !done.0.skip => self.picture(done, pts),
            _ => Ok(()),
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

struct Decoder {
    sets: Sets,
    /// The latest SPS and PPS NAL units by id.
    raw_sps: Vec<(u8, Vec<u8>)>,
    raw_pps: Vec<(u8, Vec<u8>)>,
    session: Option<Session>,
    dpb: Dpb,
    display: Display,
}

/// SAFETY: VideoToolbox sessions may be used from any thread, one at a time, which `&mut self` ensures.
unsafe impl Send for Decoder {}

pub(crate) fn open(codec: Codec) -> Result<Box<dyn Engine>> {
    let kind = match codec {
        Codec::H264 => b"avc1",
        Codec::Hevc => b"hvc1",
        Codec::Vp9 => b"vp09",
        Codec::Av1 | Codec::Mjpeg => b"av01",
        Codec::Vp8 => return Err(unavailable("Macs have no VP8 engine")),
    };
    let kind = u32::from_be_bytes(*kind);
    // SAFETY: plain queries; registering is what makes the VP9 and AV1 decoders visible.
    let supported = unsafe {
        if matches!(codec, Codec::Vp9 | Codec::Av1) {
            VTRegisterSupplementalVideoDecoderIfAvailable(kind);
        }
        VTIsHardwareDecodeSupported(kind) != 0
    };
    if !supported {
        return Err(unavailable("this Mac has no engine for the codec"));
    }
    Ok(match codec {
        Codec::Vp9 | Codec::Av1 | Codec::Mjpeg => Box::new(Recorded { codec, session: None, out: VecDeque::new() }),
        Codec::Hevc => Box::new(Hevc {
            parser: hevc::Decoder::new(),
            parameters: Vec::new(),
            session: None,
            display: Display::default(),
            sequence: 0,
        }),
        _ => Box::new(Decoder {
            sets: Sets::default(),
            raw_sps: Vec::new(),
            raw_pps: Vec::new(),
            session: None,
            dpb: Dpb::default(),
            display: Display::default(),
        }),
    })
}

impl Decoder {
    fn picture(&mut self, first: Slice, data: Vec<u8>, pts: i64) -> Result<()> {
        let sps =
            self.sets.sps.iter().find(|s| s.id == first.sps_id).cloned().ok_or_else(|| unavailable("a missing SPS"))?;
        let find = |list: &[(u8, Vec<u8>)], id: u8| list.iter().find(|(i, _)| *i == id).map(|(_, n)| n.clone());
        let (Some(raw_sps), Some(raw_pps)) = (find(&self.raw_sps, first.sps_id), find(&self.raw_pps, first.pps_id))
        else {
            return Err(unavailable("missing parameter sets"));
        };
        if first.idr {
            self.display.show(0);
        }
        if self.session.as_ref().is_none_or(|s| s.made_from[0] != raw_sps || s.made_from[1] != raw_pps) {
            // Current limit: a stream that switches between several PPS makes a new session each time; put every parameter
            // set into the format description when such streams matter. A new session is only safe at a key frame.
            if self.session.is_some() && !first.idr {
                return Err(unavailable("the parameter sets changed between key frames"));
            }
            self.session = Some(h264_session(&raw_sps, &raw_pps)?);
        }
        let session = self.session.as_ref().ok_or_else(|| unavailable("no session"))?;
        let frame = run(session, &data)?.ok_or_else(|| unavailable("no picture came out"))?;
        let order = self.dpb.order(&sps, &first);
        let reset = self.dpb.mark(&sps, &first, order, 0);
        let mut count = order.poc[0].min(order.poc[1]);
        if reset {
            self.display.show(0);
            count = 0;
        }
        self.display.push(count, pts, frame, sps.reorder);
        Ok(())
    }
}

impl Engine for Decoder {
    fn name(&self) -> &'static str {
        "VideoToolbox"
    }

    fn send(&mut self, data: &[u8], pts: i64) -> Result<()> {
        // The picture being gathered: its first slice header and its slices, each behind a four-byte length.
        let mut coded: Option<(Slice, Vec<u8>)> = None;
        for nal in crate::h264dec::split_annexb(data) {
            let Some(&header) = nal.first() else { continue };
            let length = u32::try_from(nal.len()).map_err(|_| unavailable("a NAL unit is too large"))?.to_be_bytes();
            match header & 0x1f {
                1 | 5 => {
                    let slice = Slice::parse(nal, &self.sets)?;
                    if slice.first_mb == 0 || coded.is_none() {
                        if let Some((first, bytes)) = coded.replace((slice, Vec::new())) {
                            self.picture(first, bytes, pts)?;
                        }
                    }
                    if let Some((_, bytes)) = &mut coded {
                        bytes.extend_from_slice(&length);
                        bytes.extend_from_slice(nal);
                    }
                }
                2..=4 => return Err(unavailable("data partitioning")),
                kind @ (7 | 8) => {
                    if let Some((first, bytes)) = coded.take() {
                        self.picture(first, bytes, pts)?;
                    }
                    let (id, list) = if kind == 7 {
                        let sps = Sps::parse(&nal[1..])?;
                        let id = sps.id;
                        self.sets.add_sps(sps);
                        (id, &mut self.raw_sps)
                    } else {
                        let pps = Pps::parse(&nal[1..])?;
                        let id = pps.id;
                        self.sets.add_pps(pps);
                        (id, &mut self.raw_pps)
                    };
                    list.retain(|(i, _)| *i != id);
                    list.push((id, nal.to_vec()));
                }
                _ => {}
            }
        }
        match coded {
            Some((first, bytes)) => self.picture(first, bytes, pts),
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

/// What the encoder's callback fills, from whichever thread VideoToolbox picks.
struct Sink {
    codec: Codec,
    out: Mutex<VecDeque<Result<Encoded>>>,
}

/// Reads a compressed sample out as Annex B, with the parameter sets in front of a key frame.
///
/// Safety:
/// `sample` is a live CMSampleBuffer holding one frame of `codec`.
unsafe fn packet(codec: Codec, sample: Ref, pts: i64) -> Result<Encoded> {
    type ParameterSet = unsafe extern "C" fn(Ref, usize, *mut *const u8, *mut usize, *mut usize, *mut i32) -> Status;
    unsafe {
        let parameter_set: ParameterSet = if codec == Codec::H264 {
            CMVideoFormatDescriptionGetH264ParameterSetAtIndex
        } else {
            CMVideoFormatDescriptionGetHEVCParameterSetAtIndex
        };
        let format = CMSampleBufferGetFormatDescription(sample);
        let block = CMSampleBufferGetDataBuffer(sample);
        if format.is_null() || block.is_null() {
            return Err(unavailable("an empty packet"));
        }
        let (mut count, mut length_size) = (0usize, 0i32);
        check(
            parameter_set(format, 0, null_mut(), null_mut(), &mut count, &mut length_size),
            "reading the parameter sets",
        )?;
        let mut coded = vec![0u8; CMBlockBufferGetDataLength(block)];
        check(CMBlockBufferCopyDataBytes(block, 0, coded.len(), coded.as_mut_ptr().cast()), "reading a packet")?;
        let length_size = usize::try_from(length_size)
            .ok()
            .filter(|n| (1..=4).contains(n))
            .ok_or_else(|| unavailable("a bad NAL length size"))?;
        let mut data = Vec::with_capacity(coded.len() + 64);
        let mut key_frame = false;
        let mut rest = &coded[..];
        while !rest.is_empty() {
            let (head, tail) = rest.split_at_checked(length_size).ok_or_else(|| unavailable("a truncated packet"))?;
            let length = head.iter().fold(0usize, |n, &b| n << 8 | usize::from(b));
            let (nal, tail) = tail.split_at_checked(length).ok_or_else(|| unavailable("a truncated packet"))?;
            if let Some(&header) = nal.first() {
                key_frame |=
                    if codec == Codec::H264 { header & 0x1f == 5 } else { (16..=23).contains(&(header >> 1 & 0x3f)) };
            }
            data.extend_from_slice(&[0, 0, 0, 1]);
            data.extend_from_slice(nal);
            rest = tail;
        }
        if key_frame {
            let mut sets = Vec::new();
            for index in 0..count {
                let (mut set, mut size) = (null(), 0usize);
                check(
                    parameter_set(format, index, &mut set, &mut size, null_mut(), null_mut()),
                    "reading a parameter set",
                )?;
                sets.extend_from_slice(&[0, 0, 0, 1]);
                sets.extend_from_slice(std::slice::from_raw_parts(set, size));
            }
            sets.append(&mut data);
            data = sets;
        }
        Ok(Encoded { data, pts, key_frame })
    }
}

unsafe extern "C" fn encoded(context: *mut c_void, frame: *mut c_void, status: Status, _: u32, sample: Ref) {
    // SAFETY: `context` is the session's `Sink`, which outlives the session.
    let sink = unsafe { &*context.cast::<Sink>() };
    let result = match check(status, "encoding") {
        /// A dropped frame has no sample.
        Ok(()) if sample.is_null() => return,
        /// SAFETY: a successful callback hands out the compressed sample; `frame` carries the pts, not a pointer.
        Ok(()) => unsafe { packet(sink.codec, sample, frame as i64) },
        Err(e) => Err(e),
    };
    if let Ok(mut out) = sink.out.lock() {
        out.push_back(result);
    }
}

struct Compressor {
    session: Owned,
    sink: Box<Sink>,
    ready: VecDeque<Encoded>,
    size: (usize, usize),
    duration: i64,
}

/// SAFETY: VideoToolbox sessions may be used from any thread, one at a time, which `&mut self` ensures; the callback
/// touches only the `Sink`, behind its mutex.
unsafe impl Send for Compressor {}

impl Drop for Compressor {
    fn drop(&mut self) {
        // SAFETY: a live session; completing it first lets no callback run after the `Sink` is gone.
        unsafe {
            VTCompressionSessionCompleteFrames(self.session.0, Time { value: 0, timescale: 0, flags: 0, epoch: 0 });
            VTCompressionSessionInvalidate(self.session.0);
        }
    }
}

pub(crate) fn open_encoder(options: &EncodeOptions) -> Result<Box<dyn Encoder>> {
    // 'avc1' and 'hvc1'.
    let kind = match options.codec {
        Codec::H264 => u32::from_be_bytes(*b"avc1"),
        Codec::Hevc => u32::from_be_bytes(*b"hvc1"),
        _ => return Err(unavailable("encodes H.264 and HEVC only")),
    };
    let sink = Box::new(Sink { codec: options.codec, out: Mutex::new(VecDeque::new()) });
    // SAFETY: Core Foundation and VideoToolbox calls with their documented signatures; each created object is owned by
    // an `Owned`, and the `Sink` is boxed and kept as long as the session.
    unsafe {
        let specification = Owned(CFDictionaryCreate(
            null(),
            &kVTVideoEncoderSpecification_RequireHardwareAcceleratedVideoEncoder,
            &kCFBooleanTrue,
            1,
            &raw const kCFTypeDictionaryKeyCallBacks,
            &raw const kCFTypeDictionaryValueCallBacks,
        ));
        let context = (&raw const *sink).cast_mut().cast();
        let mut session = null();
        // Both sides are at most 8192.
        check(
            VTCompressionSessionCreate(
                null(),
                options.width as i32,
                options.height as i32,
                kind,
                specification.0,
                null(),
                null(),
                encoded,
                context,
                &mut session,
            ),
            "creating an encoder",
        )?;
        let (num, den) = options.fps;
        let compressor = Compressor {
            session: Owned(session),
            sink,
            ready: VecDeque::new(),
            size: (options.width as usize, options.height as usize),
            duration: 1_000_000 * i64::from(den) / i64::from(num),
        };
        // kCFNumberSInt64Type is 4, kCFNumberFloat64Type is 6.
        let bitrate = i64::from(options.bitrate);
        let bitrate = Owned(CFNumberCreate(null(), 4, (&raw const bitrate).cast()));
        check(
            VTSessionSetProperty(session, kVTCompressionPropertyKey_AverageBitRate, bitrate.0),
            "setting the bit rate",
        )?;
        let rate = f64::from(num) / f64::from(den);
        let rate = Owned(CFNumberCreate(null(), 6, (&raw const rate).cast()));
        check(
            VTSessionSetProperty(session, kVTCompressionPropertyKey_ExpectedFrameRate, rate.0),
            "setting the frame rate",
        )?;
        // Packets in the order the frames went in.
        check(
            VTSessionSetProperty(session, kVTCompressionPropertyKey_AllowFrameReordering, kCFBooleanFalse),
            "turning reordering off",
        )?;
        /// A hint; an encoder without it still encodes.
        VTSessionSetProperty(session, kVTCompressionPropertyKey_RealTime, kCFBooleanTrue);
        Ok(Box::new(compressor))
    }
}

impl Compressor {
    /// Moves what the callback made to where `receive` reads, and reports its first failure.
    fn collect(&mut self) -> Result<()> {
        let mut out = self.sink.out.lock().map_err(|_| unavailable("the encoder callback panicked"))?;
        while let Some(result) = out.pop_front() {
            self.ready.push_back(result?);
        }
        Ok(())
    }
}

impl Encoder for Compressor {
    fn name(&self) -> &'static str {
        "VideoToolbox"
    }

    fn send(&mut self, frame: &VideoFrame, pts: i64) -> Result<()> {
        let (w, h) = self.size;
        let (cw, ch) = (w / 2, h / 2);
        if frame.format != PixelFormat::Yuv420P
            || (frame.width as usize, frame.height as usize) != self.size
            || frame.data.len() < w * h + 2 * cw * ch
        {
            return Err(unavailable("the frame is not the planar 4:2:0 size the encoder was made for"));
        }
        let (y, chroma) = frame.data.split_at(w * h);
        let (u, v) = chroma[..2 * cw * ch].split_at(cw * ch);
        // SAFETY: the buffer is locked while written, and each row written lies within its plane, whose stride is
        // checked.
        unsafe {
            let mut buffer = null();
            check(
                CVPixelBufferCreate(null(), w, h, u32::from_be_bytes(*b"420v"), null(), &mut buffer),
                "allocating a picture",
            )?;
            let buffer = Owned(buffer);
            check(CVPixelBufferLockBaseAddress(buffer.0, 0), "locking a picture")?;
            let planes = [0, 1].map(|p| {
                (
                    CVPixelBufferGetBaseAddressOfPlane(buffer.0, p).cast_mut(),
                    CVPixelBufferGetBytesPerRowOfPlane(buffer.0, p),
                )
            });
            let usable = planes.iter().all(|&(base, stride)| !base.is_null() && stride >= w);
            if usable {
                for (row, line) in y.chunks_exact(w).enumerate() {
                    std::ptr::copy_nonoverlapping(line.as_ptr(), planes[0].0.add(row * planes[0].1), w);
                }
                for row in 0..ch {
                    let line = std::slice::from_raw_parts_mut(planes[1].0.add(row * planes[1].1), w);
                    for (x, pair) in line.chunks_exact_mut(2).enumerate() {
                        pair.copy_from_slice(&[u[row * cw + x], v[row * cw + x]]);
                    }
                }
            }
            CVPixelBufferUnlockBaseAddress(buffer.0, 0);
            if !usable {
                return Err(unavailable("the picture is not bi-planar"));
            }
            // kCMTimeFlags_Valid is 1.
            let time = |value| Time { value, timescale: 1_000_000, flags: 1, epoch: 0 };
            let mut info = 0;
            // The pts rides in the frame's context pointer (macOS is 64-bit).
            check(
                VTCompressionSessionEncodeFrame(
                    self.session.0,
                    buffer.0,
                    time(pts),
                    time(self.duration),
                    null(),
                    pts as *mut c_void,
                    &mut info,
                ),
                "encoding",
            )?;
        }
        self.collect()
    }

    fn flush(&mut self) -> Result<()> {
        // SAFETY: a live session; an invalid time means every frame.
        check(
            unsafe {
                VTCompressionSessionCompleteFrames(self.session.0, Time { value: 0, timescale: 0, flags: 0, epoch: 0 })
            },
            "draining",
        )?;
        self.collect()
    }

    fn receive(&mut self) -> Option<Encoded> {
        // A failure the callback left is reported by the next `send` or `flush`.
        if self.ready.is_empty() {
            let mut out = self.sink.out.lock().ok()?;
            while out.front().is_some_and(Result::is_ok) {
                self.ready.extend(out.pop_front().and_then(Result::ok));
            }
        }
        self.ready.pop_front()
    }
}
