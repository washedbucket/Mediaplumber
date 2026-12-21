//! VP9 profile 0 on Vulkan Video. The uncompressed frame header is read here and the state it carries from frame to
//! frame (the eight reference slots, loop filter deltas, segmentation) is kept; the GPU does the rest, probability
//! adaptation included, so there are no session parameters. 8-bit 4:2:0, and every reference the size of the key frame.

use std::collections::VecDeque;

use super::*;
use crate::vpxheaders::Bits;

pub(super) const EXTENSION: &std::ffi::CStr = c"VK_KHR_video_decode_vp9";
const SLOTS: usize = 8;
const REFS: usize = 3;
const INTER: u32 = 1;
const SWITCHABLE: u32 = 4;

macro_rules! typed {
    ($($name:ident = $type:expr),*) => {$(
        impl Typed for $name {
            const TYPE: u32 = $type;
        }
    )*};
}

#[repr(C)]
#[derive(Clone, Copy)]
pub(super) struct Features {
    pub s_type: u32,
    pub next: *mut c_void,
    pub decode: u32,
}

#[repr(C)]
#[derive(Clone, Copy)]
pub(super) struct ProfileInfo {
    pub s_type: u32,
    pub next: *const c_void,
    pub profile: u32,
}

#[repr(C)]
#[derive(Clone, Copy)]
pub(super) struct Capabilities {
    pub s_type: u32,
    pub next: *mut c_void,
    pub max_level: u32,
}

#[repr(C)]
#[derive(Clone, Copy)]
struct PictureInfo {
    s_type: u32,
    next: *const c_void,
    std: *const StdPicture,
    name_slots: [i32; REFS],
    uncompressed: u32,
    compressed: u32,
    tiles: u32,
}

typed!(
    Features = 1_000_514_000,
    Capabilities = 1_000_514_001,
    PictureInfo = 1_000_514_002,
    ProfileInfo = 1_000_514_003
);

#[repr(C)]
#[derive(Clone, Copy)]
struct StdColor {
    flags: u32,
    bit_depth: u8,
    subsampling_x: u8,
    subsampling_y: u8,
    reserved: u8,
    color_space: u32,
}

#[repr(C)]
#[derive(Clone, Copy)]
struct StdLoopFilter {
    flags: u32,
    level: u8,
    sharpness: u8,
    update_ref_delta: u8,
    ref_deltas: [i8; 4],
    update_mode_delta: u8,
    mode_deltas: [i8; 2],
}

#[repr(C)]
#[derive(Clone, Copy)]
struct StdSegmentation {
    flags: u32,
    tree_probs: [u8; 7],
    pred_prob: [u8; 3],
    enabled: [u8; 8],
    data: [[i16; 4]; 8],
}

#[repr(C)]
#[derive(Clone, Copy)]
struct StdPicture {
    flags: u32,
    profile: u32,
    frame_type: u32,
    frame_context_idx: u8,
    reset_frame_context: u8,
    refresh_frame_flags: u8,
    sign_bias: u8,
    interpolation_filter: u32,
    base_q_idx: u8,
    delta_q_y_dc: i8,
    delta_q_uv_dc: i8,
    delta_q_uv_ac: i8,
    tile_cols_log2: u8,
    tile_rows_log2: u8,
    reserved: [u16; 3],
    color: *const StdColor,
    loop_filter: *const StdLoopFilter,
    segmentation: *const StdSegmentation,
}

/// What one frame header says beyond what the decoder keeps.
struct Header {
    std: StdPicture,
    color: StdColor,
    size: (u32, u32),
    /// The reference slots of LAST, GOLDEN and ALTREF; only inter frames have them.
    refs: Option<[usize; REFS]>,
    show: bool,
    key: bool,
    intra_only: bool,
    error_resilient: bool,
    /// Bytes of the uncompressed and of the compressed header.
    lengths: (u32, u32),
}

enum Parsed {
    /// Show the picture already in this slot.
    Show(usize),
    Decode(Box<Header>),
}

/// What frame headers change and later frames inherit.
struct State {
    sizes: [(u32, u32); SLOTS],
    loop_filter: StdLoopFilter,
    segmentation: StdSegmentation,
}

impl Default for State {
    fn default() -> State {
        let mut state = State { sizes: [(0, 0); SLOTS], loop_filter: zero(), segmentation: zero() };
        state.independent();
        state
    }
}

/// Reads a magnitude and then its sign.
fn signed(b: &mut Bits, bits: u32) -> Result<i32> {
    let value = b.get(bits)? as i32;
    Ok(if b.flag()? { -value } else { value })
}

fn color_config(b: &mut Bits, profile: u32) -> Result<StdColor> {
    if profile >= 2 {
        return Err(unavailable("VP9 above 8 bits"));
    }
    let color_space = b.get(3)?;
    if color_space == 7 || profile != 0 {
        return Err(unavailable("VP9 other than 4:2:0"));
    }
    let flags = b.get(1)?;
    Ok(StdColor { flags, bit_depth: 8, subsampling_x: 1, subsampling_y: 1, reserved: 0, color_space })
}

fn frame_size(b: &mut Bits) -> Result<(u32, u32)> {
    Ok((b.get(16)? + 1, b.get(16)? + 1))
}

fn render_size(b: &mut Bits) -> Result<()> {
    if b.flag()? {
        b.get(32)?;
    }
    Ok(())
}

impl State {
    /// setup_past_independence: what an intra or error resilient frame starts from.
    fn independent(&mut self) {
        self.loop_filter.ref_deltas = [1, 0, -1, -1];
        self.loop_filter.mode_deltas = [0, 0];
        self.segmentation = zero();
    }

    fn header(&mut self, frame: &[u8], color: StdColor) -> Result<Parsed> {
        let b = &mut Bits::new(frame);
        if b.get(2)? != 2 {
            return Err(unavailable("not a VP9 frame"));
        }
        let profile = b.get(1)? | b.get(1)? << 1;
        if profile != 0 {
            return Err(unavailable("VP9 beyond profile 0"));
        }
        if b.flag()? {
            return Ok(Parsed::Show(b.get(3)? as usize));
        }
        let key = !b.flag()?;
        let show = b.flag()?;
        let error_resilient = b.flag()?;
        let mut std: StdPicture = zero();
        std.frame_type = if key { 0 } else { INTER };
        let (mut intra_only, mut refs) = (false, None);
        let mut color = color;
        let size;
        if key {
            if b.get(24)? != 0x49_8342 {
                return Err(unavailable("a bad VP9 sync code"));
            }
            color = color_config(b, profile)?;
            size = frame_size(b)?;
            render_size(b)?;
            std.refresh_frame_flags = 0xff;
        } else {
            intra_only = !show && b.flag()?;
            std.reset_frame_context = if error_resilient { 0 } else { b.get(2)? as u8 };
            if intra_only {
                if b.get(24)? != 0x49_8342 {
                    return Err(unavailable("a bad VP9 sync code"));
                }
                // Profile 0 does not say: 8-bit 4:2:0 BT.601.
                color = StdColor {
                    flags: 0,
                    bit_depth: 8,
                    subsampling_x: 1,
                    subsampling_y: 1,
                    reserved: 0,
                    color_space: 1,
                };
                std.refresh_frame_flags = b.get(8)? as u8;
                size = frame_size(b)?;
                render_size(b)?;
            } else {
                std.refresh_frame_flags = b.get(8)? as u8;
                let mut slots = [0; REFS];
                for (i, slot) in slots.iter_mut().enumerate() {
                    *slot = b.get(3)? as usize;
                    std.sign_bias |= (b.get(1)? as u8) << (i + 1);
                }
                let mut found = None;
                for &slot in &slots {
                    if b.flag()? {
                        found = Some(self.sizes[slot]);
                        break;
                    }
                }
                size = match found {
                    Some(size) => size,
                    None => frame_size(b)?,
                };
                render_size(b)?;
                if slots.iter().any(|&s| self.sizes[s] != size) {
                    return Err(unavailable("VP9 references of another size"));
                }
                std.flags |= (b.get(1)?) << 2;
                std.interpolation_filter = if b.flag()? { SWITCHABLE } else { [1, 0, 2, 3][b.get(2)? as usize] };
                refs = Some(slots);
            }
        }
        let (refresh_context, parallel) = if error_resilient { (0, 1) } else { (b.get(1)?, b.get(1)?) };
        std.frame_context_idx = b.get(2)? as u8;
        if key || intra_only || error_resilient {
            self.independent();
        }

        let lf = &mut self.loop_filter;
        lf.level = b.get(6)? as u8;
        lf.sharpness = b.get(3)? as u8;
        lf.flags = b.get(1)?;
        lf.update_ref_delta = 0;
        lf.update_mode_delta = 0;
        if lf.flags != 0 && b.flag()? {
            lf.flags |= 2;
            for i in 0..4 {
                if b.flag()? {
                    lf.ref_deltas[i] = signed(b, 6)? as i8;
                    lf.update_ref_delta |= 1 << i;
                }
            }
            for i in 0..2 {
                if b.flag()? {
                    lf.mode_deltas[i] = signed(b, 6)? as i8;
                    lf.update_mode_delta |= 1 << i;
                }
            }
        }

        std.base_q_idx = b.get(8)? as u8;
        for delta in [&mut std.delta_q_y_dc, &mut std.delta_q_uv_dc, &mut std.delta_q_uv_ac] {
            *delta = if b.flag()? { signed(b, 4)? as i8 } else { 0 };
        }

        let seg = &mut self.segmentation;
        let enabled = b.get(1)?;
        // Update map and temporal update belong to this frame alone; the features stay.
        seg.flags &= 8;
        if enabled != 0 {
            let probability = |b: &mut Bits| -> Result<u8> { Ok(if b.flag()? { b.get(8)? as u8 } else { 255 }) };
            if b.flag()? {
                seg.flags |= 1;
                for p in &mut seg.tree_probs {
                    *p = probability(b)?;
                }
                let temporal = b.get(1)?;
                seg.flags |= temporal << 1;
                for p in &mut seg.pred_prob {
                    *p = if temporal != 0 { probability(b)? } else { 255 };
                }
            }
            if b.flag()? {
                seg.flags = seg.flags & !8 | 4 | b.get(1)? << 3;
                seg.enabled = [0; 8];
                seg.data = [[0; 4]; 8];
                for i in 0..8 {
                    for (j, bits) in [8, 6, 2, 0].into_iter().enumerate() {
                        if b.flag()? {
                            seg.enabled[i] |= 1 << j;
                            seg.data[i][j] = if j < 2 { signed(b, bits)? as i16 } else { b.get(bits)? as i16 };
                        }
                    }
                }
            }
        }

        let columns = size.0.div_ceil(64);
        let mut low = 0;
        // A tile is between 4 and 64 superblocks of 64 pixels wide.
        while (64 << low) < columns {
            low += 1;
        }
        let mut high = 1;
        while (columns >> high) >= 4 {
            high += 1;
        }
        std.tile_cols_log2 = low;
        while std.tile_cols_log2 < high - 1 && b.flag()? {
            std.tile_cols_log2 += 1;
        }
        std.tile_rows_log2 = b.get(1)? as u8;
        if std.tile_rows_log2 != 0 {
            std.tile_rows_log2 += b.get(1)? as u8;
        }
        let compressed = b.get(16)?;
        std.flags |= u32::from(error_resilient)
            | u32::from(intra_only) << 1
            | refresh_context << 3
            | parallel << 4
            | enabled << 5
            | u32::from(show) << 6;
        let lengths = (b.position().div_ceil(8) as u32, compressed);
        let header = Header { std, color, size, refs, show, key, intra_only, error_resilient, lengths };
        Ok(Parsed::Decode(Box::new(header)))
    }
}

/// The frames of a packet, which a superframe index at its end separates.
fn frames(packet: &[u8]) -> Vec<&[u8]> {
    let Some(&marker) = packet.last() else { return Vec::new() };
    if marker & 0xe0 != 0xc0 {
        return vec![packet];
    }
    let (bytes, count) = ((marker >> 3 & 3) as usize + 1, (marker & 7) as usize + 1);
    let index = 2 + bytes * count;
    if packet.len() < index || packet[packet.len() - index] != marker {
        return vec![packet];
    }
    let mut data = &packet[..packet.len() - index];
    packet[packet.len() - index + 1..packet.len() - 1]
        .chunks_exact(bytes)
        .filter_map(|size| {
            let size = size.iter().rev().fold(0usize, |n, &b| n << 8 | b as usize);
            let (frame, rest) = data.split_at_checked(size)?;
            data = rest;
            Some(frame)
        })
        .collect()
}

struct Decoder {
    gpu: Gpu,
    stream: Stream,
    key: Option<Key>,
    state: State,
    color: StdColor,
    /// The image layer each reference slot holds.
    layers: [Option<usize>; SLOTS],
    /// Size of the last frame, whether it was intra only and whether it was shown: what reusing its vectors needs.
    last: Option<((u32, u32), bool, bool)>,
    out: VecDeque<(VideoFrame, i64)>,
    visible: (u32, u32),
}

/// SAFETY: Vulkan handles may be used from any thread, one at a time, which `&mut self` ensures.
unsafe impl Send for Decoder {}

impl Drop for Decoder {
    fn drop(&mut self) {
        self.stream.destroy(&self.gpu);
    }
}

pub(super) fn open(gpu: Gpu) -> Result<Box<dyn Engine>> {
    gpu.capabilities(TAG_VP9)?;
    Ok(Box::new(Decoder {
        gpu,
        stream: Stream::default(),
        key: None,
        state: State::default(),
        color: zero(),
        layers: [None; SLOTS],
        last: None,
        out: VecDeque::new(),
        visible: (0, 0),
    }))
}

impl Decoder {
    fn frame(&mut self, data: &[u8], pts: i64) -> Result<()> {
        let header = match self.state.header(data, self.color)? {
            Parsed::Show(slot) => {
                if let Some(layer) = self.layers[slot] {
                    self.show(layer, self.state.sizes[slot], pts)?;
                }
                return Ok(());
            }
            Parsed::Decode(header) => header,
        };
        // Decoding can only begin at a key frame.
        if self.key.is_none() && !header.key {
            return Ok(());
        }
        let (width, height) = header.size;
        // Below the smallest picture the engine takes, it writes garbage instead of failing.
        let smallest = self.gpu.capabilities(TAG_VP9)?.video.minCodedExtent;
        if width < smallest.width || height < smallest.height {
            return Err(unavailable("a VP9 picture smaller than the GPU decodes"));
        }
        let key = Key { profile: TAG_VP9, width, height, slots: SLOTS + 1 };
        if self.key != Some(key) {
            if !header.key {
                return Err(unavailable("a VP9 size change between key frames"));
            }
            self.stream.destroy(&self.gpu);
            (self.key, self.last) = (None, None);
            self.layers = [None; SLOTS];
            create_stream(&self.gpu, key, REFS as u32, 0, &mut self.stream)?;
            self.key = Some(key);
        }
        let layer = (0..=SLOTS)
            .find(|&l| !self.layers.contains(&Some(l)))
            .ok_or_else(|| unavailable("no free reference slot"))?;
        self.decode(data, &header, layer)?;
        for slot in 0..SLOTS {
            if header.std.refresh_frame_flags >> slot & 1 != 0 {
                self.layers[slot] = Some(layer);
                self.state.sizes[slot] = header.size;
            }
        }
        self.color = header.color;
        self.last = Some((header.size, header.intra_only, header.show));
        if header.show {
            self.show(layer, header.size, pts)?;
        }
        Ok(())
    }

    fn show(&mut self, layer: usize, (width, height): (u32, u32), pts: i64) -> Result<()> {
        self.visible = (width, height);
        let frame = read_picture(&self.gpu, &self.stream, layer, (0, 0, width as usize, height as usize))?;
        self.out.push_back((frame, pts));
        Ok(())
    }

    fn decode(&mut self, data: &[u8], header: &Header, layer: usize) -> Result<()> {
        let key = self.key.ok_or_else(|| unavailable("no video session"))?;
        let caps = self.gpu.capabilities(key.profile)?;
        let length = data.len();
        let size = upload(&self.gpu, &mut self.stream, key.profile, &caps, data.to_vec())?;

        let mut names = [-1; REFS];
        let mut slots: Vec<usize> = Vec::with_capacity(REFS + 1);
        if let Some(refs) = header.refs {
            for (name, slot) in names.iter_mut().zip(refs) {
                let held = self.layers[slot].ok_or_else(|| unavailable("a reference picture that was not decoded"))?;
                *name = held as i32;
                if !slots.contains(&held) {
                    slots.push(held);
                }
            }
        }
        let count = slots.len();
        slots.push(layer);

        let stream = &self.stream;
        let resource = |view: u64, layer: usize| {
            let mut r: VkVideoPictureResourceInfoKHR = new();
            r.codedExtent = VkExtent2D { width: key.width, height: key.height };
            r.baseArrayLayer = layer as u32;
            r.imageViewBinding = view;
            r
        };
        let resources: Vec<VkVideoPictureResourceInfoKHR> =
            slots.iter().map(|&s| resource(stream.pictures.view, s)).collect();
        let mut references: Vec<VkVideoReferenceSlotInfoKHR> = (0..slots.len())
            .map(|i| {
                let mut r: VkVideoReferenceSlotInfoKHR = new();
                r.slotIndex = slots[i] as i32;
                r.pPictureResource = &resources[i];
                r
            })
            .collect();
        let setup = references[count];
        // While coding begins, the new picture's resource is bound but belongs to no slot yet.
        references[count].slotIndex = -1;

        let mut begin: VkVideoBeginCodingInfoKHR = new();
        begin.videoSession = stream.session;
        begin.referenceSlotCount = references.len() as u32;
        begin.pReferenceSlots = references.as_ptr();

        let mut std = header.std;
        let same = self.last.is_some_and(|(size, intra, shown)| size == header.size && !intra && shown);
        std.flags |= u32::from(same && !header.error_resilient) << 7;
        std.color = &header.color;
        std.loop_filter = &self.state.loop_filter;
        std.segmentation = &self.state.segmentation;
        let mut picture: PictureInfo = new();
        picture.std = &std;
        picture.name_slots = names;
        picture.compressed = header.lengths.0;
        picture.tiles = header.lengths.0 + header.lengths.1;
        if picture.tiles as usize > length {
            return Err(unavailable("a truncated VP9 frame"));
        }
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
}

impl Engine for Decoder {
    fn name(&self) -> &'static str {
        "Vulkan Video"
    }

    fn send(&mut self, data: &[u8], pts: i64) -> Result<()> {
        for frame in frames(data) {
            self.frame(frame, pts)?;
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
