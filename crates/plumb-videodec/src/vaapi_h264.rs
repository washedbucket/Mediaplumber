//! H.264 decoding through VA-API. Cascade reads the parameter sets and slice headers and keeps the reference pictures
//! and their lists (`h264dpb`); the driver gets them as buffers and decodes into surfaces, which serve as the
//! reference pictures too.
//!
//! Current limit: progressive 8-bit 4:2:0 only, like the other GPU H.264 decoders; SP and SI slices are refused.

use std::ffi::{c_int, c_uint};
use std::fs::File;
use std::os::fd::AsRawFd;
use std::ptr::null_mut;

use super::{
    ATTRIBUTE_RT_FORMAT, Api, Attribute, Block, CONSTRAINED_BASELINE, Display, INVALID, INVALID_PICTURE, MAIN,
    PROGRESSIVE, SHORT_TERM, YUV420, check, new_image, read_surface, unavailable,
};
use crate::core::{Result, VideoFrame};
use crate::h264dec::{DEFAULT4, DEFAULT8};
use crate::h264dpb::{Display as Queue, Dpb, Order, Pps, Reference, Scaling, Sets, Slice, Sps};
use crate::hw::Engine;

const HIGH: c_int = 7;
const DECODE: c_int = 1;
const PICTURE_PARAMETERS: c_int = 0;
const MATRIX: c_int = 1;
const SLICE_PARAMETERS: c_int = 4;
const SLICE_DATA: c_int = 5;
const LONG_TERM: u32 = 0x10;
/// Raster positions of the zig-zag scan, which the scaling lists are sent in.
const ZIGZAG4: [usize; 16] = [0, 1, 4, 8, 5, 2, 3, 6, 9, 12, 13, 10, 7, 11, 14, 15];
#[rustfmt::skip]
const ZIGZAG8: [usize; 64] = [
    0, 1, 8, 16, 9, 2, 3, 10, 17, 24, 32, 25, 18, 11, 4, 5, 12, 19, 26, 33, 40, 48, 41, 34, 27, 20, 13, 6, 7, 14, 21, 28,
    35, 42, 49, 56, 57, 50, 43, 36, 29, 22, 15, 23, 30, 37, 44, 51, 58, 59, 52, 45, 38, 31, 39, 46, 53, 60, 61, 54, 47, 55, 62, 63,
];

/// What a stream's context and surfaces are made for.
#[derive(Clone, Copy, PartialEq)]
struct Key {
    profile: u32,
    width_mbs: u32,
    height_mbs: u32,
    /// Surfaces: one for each reference and one for the picture being decoded.
    slots: usize,
}

struct Stream {
    key: Key,
    config: u32,
    context: u32,
    surfaces: Vec<u32>,
    /// VAImage to read pictures back through.
    image: Block,
}

/// The slices of one picture, each with its parsed header.
struct Coded<'a> {
    first: Slice,
    slices: Vec<(Slice, &'a [u8])>,
}

struct H264 {
    api: Api,
    _node: File,
    display: Display,
    sets: Sets,
    dpb: Dpb,
    queue: Queue,
    stream: Option<Stream>,
    started: bool,
}

/// SAFETY: a VA display may be used from any thread, one at a time, which `&mut self` ensures.
unsafe impl Send for H264 {}

impl Drop for H264 {
    fn drop(&mut self) {
        self.close();
        // SAFETY: the display, once; its streams are gone.
        unsafe { (self.api.terminate)(self.display) };
    }
}

pub(crate) fn open(node: File) -> Result<Box<dyn Engine>> {
    let api = Api::load()?;
    // SAFETY: the node stays open as long as the display, which `H264` keeps both of.
    let display = unsafe { (api.display_drm)(node.as_raw_fd()) };
    if display.is_null() {
        return Err(unavailable("no display on the render node"));
    }
    let (mut major, mut minor) = (0, 0);
    // SAFETY: a fresh display.
    let started = check(unsafe { (api.initialize)(display, &mut major, &mut minor) }, "initialising the driver");
    if started.is_err() {
        // SAFETY: the display was made and not initialised.
        unsafe { (api.terminate)(display) };
    }
    started?;
    Ok(Box::new(H264 {
        api,
        _node: node,
        display,
        sets: Sets::default(),
        dpb: Dpb::default(),
        queue: Queue::default(),
        stream: None,
        started: false,
    }))
}

/// A VAPictureH264 (36 bytes) at `at`.
fn put(block: &mut Block, at: usize, surface: u32, number: u32, flags: u32, poc: [i32; 2]) {
    for (i, value) in [surface, number, flags, poc[0] as u32, poc[1] as u32].into_iter().enumerate() {
        block.word(at + 4 * i, value);
    }
}

fn put_reference(block: &mut Block, at: usize, surfaces: &[u32], r: Option<&Reference>) {
    match r {
        Some(r) => {
            let (number, flags) = match r.long_term {
                Some(index) => (index, LONG_TERM),
                None => (r.frame_num, SHORT_TERM),
            };
            put(block, at, surfaces[r.slot], number, flags, r.poc);
        }
        None => put(block, at, INVALID, 0, INVALID_PICTURE, [0; 2]),
    }
}

/// The scaling lists in coding order with the fall-back rules applied (Table 7-2): `base` are the sequence's lists
/// for rule set B, none for rule set A.
fn resolve(given: &Scaling, base: Option<&[[u8; 64]; 8]>) -> [[u8; 64]; 8] {
    let mut out = [[16u8; 64]; 8];
    for i in 0..8 {
        let mut default = [0u8; 64];
        if i < 6 {
            default[..16].copy_from_slice(&DEFAULT4[usize::from(i >= 3)]);
        } else {
            default = DEFAULT8[i - 6];
        }
        out[i] = if given.present >> i & 1 == 1 {
            let mut list = [0u8; 64];
            if i < 6 {
                list[..16].copy_from_slice(&given.list4[i]);
            } else {
                list = given.list8[i - 6];
            }
            list
        } else if given.use_default >> i & 1 == 1 {
            default
        } else {
            match (i, base) {
                (0 | 3 | 6 | 7, Some(b)) => b[i],
                (0 | 3 | 6 | 7, None) => default,
                _ => out[i - 1],
            }
        };
    }
    out
}

/// VAIQMatrixBufferH264: six 4x4 and two 8x8 lists in raster order.
fn matrix(sps: &Sps, pps: &Pps) -> Block {
    let lists = match (&sps.scaling, &pps.scaling) {
        (None, None) => [[16u8; 64]; 8],
        (Some(s), None) => resolve(s, None),
        (s, Some(p)) => resolve(p, s.as_ref().map(|s| resolve(s, None)).as_ref()),
    };
    let mut block = Block::new(240);
    for i in 0..6 {
        for j in 0..16 {
            block.byte(16 * i + ZIGZAG4[j], lists[i][j]);
        }
    }
    for i in 0..2 {
        for j in 0..64 {
            block.byte(96 + 64 * i + ZIGZAG8[j], lists[6 + i][j]);
        }
    }
    block
}

/// VASliceParameterBufferH264 for a slice of `size` bytes.
fn slice_parameters(
    slice: &Slice,
    size: usize,
    surfaces: &[u32],
    lists: &[Vec<Option<Reference>>; 2],
) -> Result<Block> {
    let mut s = Block::new(3128);
    s.word(0, u32::try_from(size).map_err(|_| unavailable("a slice is too large"))?);
    s.half(12, u16::try_from(slice.header_bits).map_err(|_| unavailable("a slice header is too long"))?);
    s.half(14, u16::try_from(slice.first_mb).map_err(|_| unavailable("a slice starts too far in"))?);
    s.byte(16, slice.kind as u8);
    s.byte(17, u8::from(slice.direct_spatial));
    s.byte(18, slice.num_ref[0].saturating_sub(1) as u8);
    s.byte(19, slice.num_ref[1].saturating_sub(1) as u8);
    s.byte(20, slice.cabac_init_idc as u8);
    s.byte(21, slice.qp_delta as u8);
    s.byte(22, slice.deblock.0 as u8);
    s.byte(23, slice.deblock.1 as u8);
    s.byte(24, slice.deblock.2 as u8);
    for (list, at) in [(0, 28), (1, 1180)] {
        for i in 0..32 {
            put_reference(&mut s, at + 36 * i, surfaces, lists[list].get(i).and_then(Option::as_ref));
        }
    }
    if let Some(table) = &slice.weights {
        s.byte(2332, table.denominators[0] as u8);
        s.byte(2333, table.denominators[1] as u8);
        for (list, at) in [(0, 2334), (1, 2722)] {
            let entries = &table.entries[list];
            s.byte(at, u8::from(entries.iter().any(|e| e.0.is_some())));
            s.byte(at + 130, u8::from(entries.iter().any(|e| e.1.is_some())));
            for (i, (luma, chroma)) in entries.iter().enumerate().take(32) {
                let (weight, offset) = luma.unwrap_or((1 << table.denominators[0], 0));
                s.half(at + 2 + 2 * i, weight as u16);
                s.half(at + 66 + 2 * i, offset as u16);
                let [(cb_weight, cb_offset), (cr_weight, cr_offset)] =
                    chroma.unwrap_or([(1 << table.denominators[1], 0); 2]);
                s.half(at + 132 + 4 * i, cb_weight as u16);
                s.half(at + 134 + 4 * i, cr_weight as u16);
                s.half(at + 260 + 4 * i, cb_offset as u16);
                s.half(at + 262 + 4 * i, cr_offset as u16);
            }
        }
    }
    Ok(s)
}

impl H264 {
    fn close(&mut self) {
        let Some(mut stream) = self.stream.take() else { return };
        let image = stream.image.get(0);
        // SAFETY: each object is destroyed once, on the display that made it, the context before its surfaces.
        unsafe {
            if image != INVALID {
                (self.api.destroy_image)(self.display, image);
            }
            if stream.context != INVALID {
                (self.api.destroy_context)(self.display, stream.context);
            }
            if stream.surfaces[0] != INVALID {
                (self.api.destroy_surfaces)(self.display, stream.surfaces.as_mut_ptr(), stream.surfaces.len() as c_int);
            }
            if stream.config != INVALID {
                (self.api.destroy_config)(self.display, stream.config);
            }
        }
    }

    fn open_stream(&mut self, key: Key) -> Result<()> {
        self.close();
        let (w, h) = (key.width_mbs * 16, key.height_mbs * 16);
        if w > 8192 || h > 8192 {
            return Err(unavailable("the picture size is out of range"));
        }
        let mut image = Block::new(120);
        image.word(0, INVALID);
        let stream = self.stream.insert(Stream {
            key,
            config: INVALID,
            context: INVALID,
            surfaces: vec![INVALID; key.slots],
            image,
        });
        // Constrained baseline decodes as main or high where a driver has no baseline.
        let profiles: &[c_int] = match key.profile {
            66 => &[CONSTRAINED_BASELINE, MAIN, HIGH],
            77 => &[MAIN, HIGH],
            _ => &[HIGH],
        };
        let mut last = unavailable("no profile for this stream");
        for &profile in profiles {
            let mut attribute = Attribute { kind: ATTRIBUTE_RT_FORMAT, value: YUV420 };
            // SAFETY: one attribute and a place for the id.
            match check(
                unsafe {
                    (self.api.create_config)(self.display, profile, DECODE, &mut attribute, 1, &mut stream.config)
                },
                "configuring the H.264 decoder",
            ) {
                Ok(()) => break,
                Err(e) => {
                    stream.config = INVALID;
                    last = e;
                }
            }
        }
        if stream.config == INVALID {
            return Err(last);
        }
        // SAFETY: the counts match the surface array.
        unsafe {
            check(
                (self.api.create_surfaces)(
                    self.display,
                    YUV420,
                    w,
                    h,
                    stream.surfaces.as_mut_ptr(),
                    key.slots as c_uint,
                    null_mut(),
                    0,
                ),
                "creating surfaces",
            )?;
            check(
                (self.api.create_context)(
                    self.display,
                    stream.config,
                    w as c_int,
                    h as c_int,
                    PROGRESSIVE,
                    stream.surfaces.as_mut_ptr(),
                    key.slots as c_int,
                    &mut stream.context,
                ),
                "creating a context",
            )?;
        }
        stream.image = new_image(&self.api, self.display, (w, h))?;
        Ok(())
    }

    fn read(&mut self, sps: &Sps, slot: usize) -> Result<VideoFrame> {
        let stream = self.stream.as_mut().ok_or_else(|| unavailable("no stream"))?;
        let size = (stream.key.width_mbs * 16, stream.key.height_mbs * 16);
        read_surface(&self.api, self.display, stream.surfaces[slot], &mut stream.image, size, sps.visible())
    }

    fn picture(&mut self, coded: Coded, pts: i64) -> Result<()> {
        let first = &coded.first;
        // Decoding can only begin at a picture that needs no earlier one.
        if !self.started && !first.idr && !first.intra {
            return Ok(());
        }
        if coded.slices.iter().any(|(s, _)| s.kind > 2) {
            return Err(unavailable("SP and SI slices"));
        }
        if coded.slices.iter().any(|(s, _)| s.num_ref.iter().any(|&n| n > 16)) {
            return Err(unavailable("more than 16 references"));
        }
        self.started = true;
        let sps =
            self.sets.sps.iter().find(|s| s.id == first.sps_id).cloned().ok_or_else(|| unavailable("a missing SPS"))?;
        let pps =
            self.sets.pps.iter().find(|p| p.id == first.pps_id).cloned().ok_or_else(|| unavailable("a missing PPS"))?;
        if first.idr {
            self.queue.show(0);
        }
        let key = Key {
            profile: sps.profile,
            width_mbs: sps.width_mbs,
            height_mbs: sps.height_mbs,
            slots: sps.max_refs.max(1) as usize + 1,
        };
        if self.stream.as_ref().is_none_or(|s| s.key != key) {
            self.queue.show(0);
            self.close();
            self.dpb = Dpb::default();
            self.open_stream(key)?;
        }
        let order = self.dpb.order(&sps, first);
        let slot = self.dpb.free_slot(key.slots).ok_or_else(|| unavailable("no free reference slot"))?;
        self.decode(&coded, &sps, &pps, order, slot)?;
        let frame = self.read(&sps, slot)?;
        let reset = self.dpb.mark(&sps, first, order, slot);
        let mut count = order.poc[0].min(order.poc[1]);
        if reset {
            self.queue.show(0);
            count = 0;
        }
        self.queue.push(count, pts, frame, sps.reorder);
        Ok(())
    }

    /// Passes the picture's parameters and slices to the driver and waits for it to decode into `slot`.
    fn decode(&mut self, coded: &Coded, sps: &Sps, pps: &Pps, order: Order, slot: usize) -> Result<()> {
        let stream = self.stream.as_ref().ok_or_else(|| unavailable("no stream"))?;
        let (context, surfaces) = (stream.context, &stream.surfaces);
        let first = &coded.first;

        // VAPictureParameterBufferH264.
        let mut p = Block::new(672);
        put(
            &mut p,
            0,
            surfaces[slot],
            first.frame_num,
            if first.reference { if first.long_term_idr { LONG_TERM } else { SHORT_TERM } } else { 0 },
            order.poc,
        );
        for i in 0..16 {
            put_reference(&mut p, 36 + 36 * i, surfaces, self.dpb.refs.get(i));
        }
        p.half(612, (sps.width_mbs - 1) as u16);
        p.half(614, (sps.height_mbs - 1) as u16);
        p.byte(618, sps.max_refs as u8);
        // 4:2:0
        let sequence = 1
            | u32::from(sps.gaps_allowed) << 3
            // frame_mbs_only
            | 1 << 4
            | u32::from(sps.direct_8x8) << 6
            | u32::from(sps.level >= 31) << 7
            | (sps.log2_max_frame_num - 4) << 8
            | sps.poc_type << 12
            | (sps.log2_max_poc_lsb - 4) << 14
            | u32::from(sps.delta_always_zero) << 18;
        p.word(620, sequence);
        p.byte(628, pps.init_qp as u8);
        p.byte(629, pps.init_qs as u8);
        p.byte(630, pps.chroma_offset[0] as u8);
        p.byte(631, pps.chroma_offset[1] as u8);
        let picture = u32::from(pps.cabac)
            | u32::from(pps.weighted_pred) << 1
            | pps.weighted_bipred << 2
            | u32::from(pps.transform_8x8) << 4
            | u32::from(pps.constrained_intra) << 6
            | u32::from(pps.bottom_field_order) << 7
            | u32::from(pps.deblocking_control) << 8
            | u32::from(pps.redundant_count) << 9
            | u32::from(first.reference) << 10;
        p.word(632, picture);
        p.half(636, first.frame_num as u16);

        let mut matrix = matrix(sps, pps);
        let mut buffers: Vec<(c_int, Vec<u8>)> =
            vec![(PICTURE_PARAMETERS, p.bytes().to_vec()), (MATRIX, matrix.bytes().to_vec())];
        for (slice, nal) in &coded.slices {
            let lists = self.dpb.lists(sps, slice, order);
            buffers.push((SLICE_PARAMETERS, slice_parameters(slice, nal.len(), surfaces, &lists)?.bytes().to_vec()));
            buffers.push((SLICE_DATA, nal.to_vec()));
        }

        let mut ids = Vec::new();
        let decoded = (|| {
            for (kind, bytes) in &buffers {
                let mut id = INVALID;
                // SAFETY: one element of that many bytes, which the driver copies.
                check(
                    unsafe {
                        (self.api.create_buffer)(
                            self.display,
                            context,
                            *kind,
                            bytes.len() as c_uint,
                            1,
                            bytes.as_ptr().cast(),
                            &mut id,
                        )
                    },
                    "creating a buffer",
                )?;
                ids.push(id);
            }
            // SAFETY: this display's context, surface and the buffers just made.
            unsafe {
                check((self.api.begin)(self.display, context, surfaces[slot]), "starting a picture")?;
                let rendered = check(
                    (self.api.render)(self.display, context, ids.as_mut_ptr(), ids.len() as c_int),
                    "passing the picture",
                );
                let ended = check((self.api.end)(self.display, context), "decoding");
                rendered.and(ended)?;
                check((self.api.sync)(self.display, surfaces[slot]), "waiting for the decoder")
            }
        })();
        for id in ids {
            // SAFETY: made above; the picture that used it is done.
            unsafe { (self.api.destroy_buffer)(self.display, id) };
        }
        decoded
    }
}

impl Engine for H264 {
    fn name(&self) -> &'static str {
        "VA-API"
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
                        Some(c) if slice.first_mb != 0 => c.slices.push((slice, nal)),
                        _ => {
                            if let Some(done) =
                                coded.replace(Coded { first: slice.clone(), slices: vec![(slice, nal)] })
                            {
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
        self.queue.show(0);
        Ok(())
    }

    fn receive(&mut self) -> Option<(VideoFrame, i64)> {
        self.queue.pop()
    }
}
