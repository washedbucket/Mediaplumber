//! H.265 decoding through VA-API. Cascade reads the parameter sets and slice headers and keeps the reference pictures
//! and their lists (`hevc::Decoder::describe`); the driver gets them as buffers and decodes into surfaces, which serve
//! as the reference pictures too.
//!
//! Current limit: 8-bit 4:2:0 (Main profile) only, and no range extensions.

use std::ffi::{c_int, c_uint};
use std::fs::File;
use std::os::fd::AsRawFd;
use std::ptr::null_mut;

use super::{
    ATTRIBUTE_RT_FORMAT, Api, Attribute, Block, Display, INVALID, INVALID_PICTURE, PROGRESSIVE, YUV420, check,
    new_image, read_surface, unavailable,
};
use crate::core::{Result, VideoFrame};
use crate::h264dpb::Display as Queue;
use crate::hevc::{self, Held, Role, SliceHeader, Start};
use crate::hw::Engine;

const MAIN: c_int = 17;
const DECODE: c_int = 1;
const PICTURE_PARAMETERS: c_int = 0;
const MATRIX: c_int = 1;
const SLICE_PARAMETERS: c_int = 4;
const SLICE_DATA: c_int = 5;
const LONG_TERM: u32 = 8;
const CURRENT_BEFORE: u32 = 0x10;
const CURRENT_AFTER: u32 = 0x20;
const CURRENT_LONG: u32 = 0x40;
/// The most pictures a stream holds for one to refer to.
const REFERENCES: usize = 15;

/// What a stream's context and surfaces are made for.
#[derive(Clone, Copy, PartialEq)]
struct Key {
    width: u32,
    height: u32,
    /// Surfaces: one for each picture held and one for the picture being decoded, and a spare.
    slots: usize,
}

struct Stream {
    key: Key,
    config: u32,
    context: u32,
    surfaces: Vec<u32>,
    /// The picture each surface holds, by the id `describe` gave it.
    owner: Vec<Option<u32>>,
    /// VAImage to read pictures back through.
    image: Block,
}

/// A picture's slice segments, each with its header, lists as picture ids and bytes.
struct Coded<'a> {
    start: Start,
    slices: Vec<(SliceHeader, [Vec<u32>; 2], &'a [u8])>,
}

struct Hevc {
    api: Api,
    _node: File,
    display: Display,
    parser: hevc::Decoder,
    queue: Queue,
    stream: Option<Stream>,
    /// The coded video sequence the pictures shown so far belong to.
    sequence: u32,
}

/// SAFETY: the parser's shared pointers never leave it, and a VA display may be used from any thread, one at a time,
/// which `&mut self` ensures.
unsafe impl Send for Hevc {}

impl Drop for Hevc {
    fn drop(&mut self) {
        self.close();
        // SAFETY: the display, once; its streams are gone.
        unsafe { (self.api.terminate)(self.display) };
    }
}

pub(crate) fn open(node: File) -> Result<Box<dyn Engine>> {
    let api = Api::load()?;
    // SAFETY: the node stays open as long as the display, which `Hevc` keeps both of.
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
    Ok(Box::new(Hevc {
        api,
        _node: node,
        display,
        parser: hevc::Decoder::new(),
        queue: Queue::default(),
        stream: None,
        sequence: 0,
    }))
}

/// A VAPictureHEVC (28 bytes) at `at`.
fn put(block: &mut Block, at: usize, surface: u32, poc: i32, flags: u32) {
    block.word(at, surface);
    block.word(at + 4, poc as u32);
    block.word(at + 8, flags);
}

/// A 16x16 or 32x32 scaling factor list as sent: its 8x8 coded entries, which the factors repeat.
fn coded(lists: &hevc::Scaling, size: usize, matrix: usize) -> Vec<u8> {
    let (n, repeat) = (4usize << size, 1usize << (size - 1));
    (0..64).map(|i| lists.f[size][matrix][(i / 8) * repeat * n + (i % 8) * repeat]).collect()
}

/// VAIQMatrixBufferHEVC from the scaling factors, which hold each list upsampled with its DC value in place.
fn matrix(lists: &hevc::Scaling) -> Block {
    let mut block = Block::new(1016);
    for m in 0..6 {
        block.set(16 * m, &lists.f[0][m][..16]);
        block.set(96 + 64 * m, &lists.f[1][m][..64]);
        block.set(480 + 64 * m, &coded(lists, 2, m));
        block.byte(992 + m, lists.f[2][m][0]);
    }
    // Only intra and inter lists are sent for 32x32.
    for i in 0..2 {
        block.set(864 + 64 * i, &coded(lists, 3, 3 * i));
        block.byte(998 + i, lists.f[3][3 * i][0]);
    }
    block
}

/// VASliceParameterBufferHEVC for a slice segment.
fn slice_parameters(
    header: &SliceHeader,
    lists: &[Vec<u32>; 2],
    held: &[Held],
    nal: &[u8],
    init_qp: i32,
    last: bool,
) -> Result<Block> {
    let mut s = Block::new(264);
    s.word(0, u32::try_from(nal.len()).map_err(|_| unavailable("a slice is too large"))?);
    s.word(12, header.data_offset as u32);
    s.word(16, header.address as u32);
    s.set(20, &[0xff; 30]);
    for (list, ids) in lists.iter().enumerate() {
        for (i, id) in ids.iter().enumerate().take(15) {
            let index = held
                .iter()
                .position(|h| h.id == *id)
                .ok_or_else(|| unavailable("a reference list names a picture that is not held"))?;
            s.byte(20 + 15 * list + i, index as u8);
        }
    }
    let flags = u32::from(last)
        | u32::from(header.dependent) << 1
        | header.slice_type << 2
        | u32::from(header.sao[0]) << 6
        | u32::from(header.sao[1]) << 7
        | u32::from(header.mvd_l1_zero) << 8
        | u32::from(header.cabac_init) << 9
        | u32::from(header.tmvp) << 10
        | u32::from(header.deblock_disabled) << 11
        | u32::from(header.col_l0) << 12
        | u32::from(header.across_slices) << 13;
    s.word(52, flags);
    s.byte(56, header.col_ref as u8);
    s.byte(57, header.num_ref[0].saturating_sub(1) as u8);
    s.byte(58, header.num_ref[1].saturating_sub(1) as u8);
    s.byte(59, (header.qp - init_qp) as u8);
    s.byte(60, header.cb_offset as u8);
    s.byte(61, header.cr_offset as u8);
    s.byte(62, (header.beta / 2) as u8);
    s.byte(63, (header.tc / 2) as u8);
    if let Some(table) = &header.weights {
        s.byte(64, table.log2[0] as u8);
        s.byte(65, (table.log2[1] as i32 - table.log2[0] as i32) as u8);
        // Luma weight and offset, chroma weights and offsets, for list 0 then list 1.
        for (list, [luma_weight, luma_offset, chroma_weight, chroma_offset]) in
            [[66, 81, 96, 126], [156, 171, 186, 216]].into_iter().enumerate()
        {
            for (i, entry) in table.lists[list].iter().enumerate().take(15) {
                s.byte(luma_weight + i, (entry.w[0].0 - (1 << table.log2[0])) as u8);
                s.byte(luma_offset + i, entry.w[0].1 as u8);
                for c in 0..2 {
                    s.byte(chroma_weight + 2 * i + c, (entry.w[1 + c].0 - (1 << table.log2[1])) as u8);
                    s.byte(chroma_offset + 2 * i + c, entry.w[1 + c].1 as u8);
                }
            }
        }
    }
    s.byte(246, (5 - header.max_merge) as u8);
    s.half(248, header.entry_points.min(u32::from(u16::MAX)) as u16);
    s.half(252, hevc::emulation_bytes(nal, header.data_offset) as u16);
    Ok(s)
}

impl Hevc {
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
        if key.width > 8192 || key.height > 8192 {
            return Err(unavailable("the picture size is out of range"));
        }
        let mut image = Block::new(120);
        image.word(0, INVALID);
        let stream = self.stream.insert(Stream {
            key,
            config: INVALID,
            context: INVALID,
            surfaces: vec![INVALID; key.slots],
            owner: vec![None; key.slots],
            image,
        });
        let mut attribute = Attribute { kind: ATTRIBUTE_RT_FORMAT, value: YUV420 };
        // SAFETY: one attribute and a place for the id.
        check(
            unsafe { (self.api.create_config)(self.display, MAIN, DECODE, &mut attribute, 1, &mut stream.config) },
            "configuring the H.265 decoder",
        )?;
        // SAFETY: the counts match the surface array.
        unsafe {
            check(
                (self.api.create_surfaces)(
                    self.display,
                    YUV420,
                    key.width,
                    key.height,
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
                    key.width as c_int,
                    key.height as c_int,
                    PROGRESSIVE,
                    stream.surfaces.as_mut_ptr(),
                    key.slots as c_int,
                    &mut stream.context,
                ),
                "creating a context",
            )?;
        }
        stream.image = new_image(&self.api, self.display, (key.width, key.height))?;
        Ok(())
    }

    fn picture(&mut self, coded: Coded, pts: i64) -> Result<()> {
        let start = &coded.start;
        let sps = &start.sps;
        if sps.bit_depth != 8 {
            return Err(unavailable("only 8-bit video"));
        }
        if start.held.len() > REFERENCES {
            return Err(unavailable("more than 15 held pictures"));
        }
        let place = start.place;
        if place.sequence != self.sequence {
            self.sequence = place.sequence;
            self.queue.show(0);
        }
        let key = Key {
            width: sps.width as u32,
            height: sps.height as u32,
            slots: (sps.max_dec as usize + 2).min(REFERENCES + 2),
        };
        if self.stream.as_ref().is_none_or(|s| s.key != key) {
            self.queue.show(0);
            self.open_stream(key)?;
        }
        let stream = self.stream.as_mut().ok_or_else(|| unavailable("no stream"))?;
        for id in &start.freed {
            if let Some(owner) = stream.owner.iter_mut().find(|o| **o == Some(*id)) {
                *owner = None;
            }
        }
        let slot = stream.owner.iter().position(Option::is_none).ok_or_else(|| unavailable("no free surface"))?;
        stream.owner[slot] = Some(start.id);
        self.decode(&coded, slot)?;
        if place.output {
            let stream = self.stream.as_mut().ok_or_else(|| unavailable("no stream"))?;
            let [left, right, top, bottom] = sps.crop;
            let visible = (left, top, sps.width - left - right, sps.height - top - bottom);
            let frame = read_surface(
                &self.api,
                self.display,
                stream.surfaces[slot],
                &mut stream.image,
                (key.width, key.height),
                visible,
            )?;
            self.queue.push(place.poc, pts, frame, sps.reorder);
        }
        Ok(())
    }

    /// Passes the picture's parameters and slices to the driver and waits for it to decode into `slot`.
    fn decode(&mut self, coded: &Coded, slot: usize) -> Result<()> {
        let stream = self.stream.as_ref().ok_or_else(|| unavailable("no stream"))?;
        let (context, surfaces) = (stream.context, &stream.surfaces);
        let (start, (sps, pps)) = (&coded.start, (&coded.start.sps, &coded.start.pps));
        let first = &coded.slices.first().ok_or_else(|| unavailable("a picture without slices"))?.0;
        let surface_of = |id: u32| -> Result<u32> {
            let index = stream
                .owner
                .iter()
                .position(|o| *o == Some(id))
                .ok_or_else(|| unavailable("a picture has no surface"))?;
            Ok(surfaces[index])
        };

        // VAPictureParameterBufferHEVC.
        let mut p = Block::new(604);
        put(&mut p, 0, surfaces[slot], start.place.poc, 0);
        for i in 0..REFERENCES {
            match start.held.get(i) {
                Some(h) => {
                    let role = match h.role {
                        Role::Before => CURRENT_BEFORE,
                        Role::After => CURRENT_AFTER,
                        Role::Long => CURRENT_LONG,
                        Role::Unused => 0,
                    };
                    put(&mut p, 28 + 28 * i, surface_of(h.id)?, h.poc, role | if h.long { LONG_TERM } else { 0 });
                }
                None => put(&mut p, 28 + 28 * i, INVALID, 0, INVALID_PICTURE),
            }
        }
        p.half(448, sps.width as u16);
        p.half(450, sps.height as u16);
        let intra = coded.slices.iter().all(|s| s.0.slice_type == 2);
        let no_b = coded.slices.iter().all(|s| s.0.slice_type != 0);
        let tiles = pps.tiles.is_some();
        let bit = |value: bool, at: u32| u32::from(value) << at;
        // 4:2:0
        let fields = 1
            | bit(sps.pcm.is_some(), 3)
            | bit(sps.scaling.is_some(), 4)
            | bit(pps.transform_skip, 5)
            | bit(sps.amp, 6)
            | bit(sps.strong_smoothing, 7)
            | bit(pps.sign_hiding, 8)
            | bit(pps.constrained_intra, 9)
            | bit(pps.qp_delta_depth.is_some(), 10)
            | bit(pps.weighted[0], 11)
            | bit(pps.weighted[1], 12)
            | bit(pps.bypass, 13)
            | bit(tiles, 14)
            | bit(pps.wpp, 15)
            | bit(pps.across_slices, 16)
            | bit(pps.tiles_across, 17)
            | bit(sps.pcm.as_ref().is_some_and(|c| c.no_filter), 18)
            | bit(sps.reorder == 0, 19)
            | bit(no_b, 20);
        p.word(452, fields);
        p.byte(456, sps.max_dec as u8);
        // Both bit depths are 8 here.
        if let Some(pcm) = &sps.pcm {
            p.byte(459, (pcm.bits[0] - 1) as u8);
            p.byte(460, (pcm.bits[1] - 1) as u8);
            p.byte(465, (pcm.log2_min - 3) as u8);
            p.byte(466, (pcm.log2_max - pcm.log2_min) as u8);
        }
        p.byte(461, (sps.log2_min_cb - 3) as u8);
        p.byte(462, (sps.log2_ctb - sps.log2_min_cb) as u8);
        p.byte(463, (sps.log2_min_tb - 2) as u8);
        p.byte(464, (sps.log2_max_tb - sps.log2_min_tb) as u8);
        p.byte(467, sps.depth_intra as u8);
        p.byte(468, sps.depth_inter as u8);
        p.byte(469, (pps.init_qp - 26) as u8);
        p.byte(470, pps.qp_delta_depth.unwrap_or(0) as u8);
        p.byte(471, pps.cb_offset as u8);
        p.byte(472, pps.cr_offset as u8);
        p.byte(473, (pps.log2_merge_level - 2) as u8);
        if let Some((sizes, columns, rows)) = &pps.tiles {
            if *columns > 20 || *rows > 22 {
                return Err(unavailable("more tiles than the driver takes"));
            }
            p.byte(474, (*columns - 1) as u8);
            p.byte(475, (*rows - 1) as u8);
            let ctb = 1usize << sps.log2_ctb;
            let across = sps.width.div_ceil(ctb);
            let down = sps.height.div_ceil(ctb);
            for i in 0..*columns as usize - 1 {
                let width = match sizes {
                    Some((widths, _)) => widths[i] as usize,
                    None => (i + 1) * across / *columns as usize - i * across / *columns as usize,
                };
                p.half(476 + 2 * i, (width - 1) as u16);
            }
            for i in 0..*rows as usize - 1 {
                let height = match sizes {
                    Some((_, heights)) => heights[i] as usize,
                    None => (i + 1) * down / *rows as usize - i * down / *rows as usize,
                };
                p.half(514 + 2 * i, (height - 1) as u16);
            }
        }
        let parsing = bit(pps.list_modification, 0)
            | bit(sps.lt.is_some(), 1)
            | bit(sps.tmvp, 2)
            | bit(pps.cabac_init_present, 3)
            | bit(pps.output_flag, 4)
            | bit(pps.dependent_slices, 5)
            | bit(pps.slice_chroma_offsets, 6)
            | bit(sps.sao, 7)
            | bit(pps.deblock_override, 8)
            | bit(pps.deblock_disabled, 9)
            | bit(pps.header_extension, 10)
            | bit((16..=23).contains(&first.nal_type), 11)
            | bit(matches!(first.nal_type, 19 | 20), 12)
            | bit(intra, 13);
        p.word(556, parsing);
        p.byte(560, (sps.log2_max_lsb - 4) as u8);
        p.byte(561, sps.rps.len() as u8);
        p.byte(562, sps.lt.as_ref().map_or(0, Vec::len) as u8);
        p.byte(563, (pps.num_ref[0] - 1) as u8);
        p.byte(564, (pps.num_ref[1] - 1) as u8);
        p.byte(565, (pps.beta / 2) as u8);
        p.byte(566, (pps.tc / 2) as u8);
        p.byte(567, pps.extra_bits as u8);
        p.word(568, first.rps_bits);

        let mut buffers: Vec<(c_int, Vec<u8>)> = vec![(PICTURE_PARAMETERS, p.bytes().to_vec())];
        if let Some(lists) = pps.scaling.as_ref().or(sps.scaling.as_ref()) {
            buffers.push((MATRIX, matrix(lists).bytes().to_vec()));
        }
        for (i, (header, lists, nal)) in coded.slices.iter().enumerate() {
            buffers.push((
                SLICE_PARAMETERS,
                slice_parameters(header, lists, &start.held, nal, pps.init_qp, i + 1 == coded.slices.len())?
                    .bytes()
                    .to_vec(),
            ));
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

impl Engine for Hevc {
    fn name(&self) -> &'static str {
        "VA-API"
    }

    /// `data` holds whole pictures: one for a packet of a container, any number for a raw stream.
    fn send(&mut self, data: &[u8], pts: i64) -> Result<()> {
        let mut coded: Option<Coded> = None;
        for nal in hevc::split_annexb(data) {
            let Some(described) = self.parser.describe(nal)? else { continue };
            if let Some(start) = described.start {
                if let Some(done) = coded.replace(Coded { start, slices: Vec::new() }) {
                    self.picture(done, pts)?;
                }
            }
            if let Some(c) = &mut coded {
                c.slices.push((described.header, described.lists, nal));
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
