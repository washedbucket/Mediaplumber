//! VP9 decoding through VA-API. The headers are read with Cascade's own VP9 parser; the driver gets them with the
//! state VP9 carries from frame to frame, and decodes into surfaces that serve as the eight reference slots.
//!
//! Current limit: profile 0 (8-bit 4:2:0) only, and references of another size (spatial layers) are refused.

use std::collections::VecDeque;
use std::ffi::{c_int, c_uint};
use std::fs::File;
use std::os::fd::AsRawFd;
use std::ptr::null_mut;

use oximedia_codec::vp9::{Superframe, UncompressedHeader, quantizer_steps};

use super::{
    ATTRIBUTE_RT_FORMAT, Api, Attribute, Block, Display, INVALID, PROGRESSIVE, YUV420, check, new_image, on_node,
    read_surface, unavailable,
};
use crate::core::{MediaError, Result, VideoFrame};
use crate::hw::Engine;
use crate::videodec::Codec;

const VP9_PROFILE0: c_int = 19;
const DECODE: c_int = 1;
const PICTURE_PARAMETERS: c_int = 0;
const SLICE_PARAMETERS: c_int = 4;
const SLICE_DATA: c_int = 5;
/// Eight slots can hold eight surfaces; the picture being decoded needs one more, and one is spare.
const SURFACES: usize = 10;

/// The values a VP9 frame may leave to earlier ones (what `setup_past_independence` resets).
struct Carried {
    ref_deltas: [i8; 4],
    mode_deltas: [i8; 2],
    absolute: bool,
    enabled: [[bool; 4]; 8],
    data: [[i16; 4]; 8],
}

impl Default for Carried {
    fn default() -> Carried {
        Carried {
            ref_deltas: [1, 0, -1, -1],
            mode_deltas: [0, 0],
            absolute: false,
            enabled: [[false; 4]; 8],
            data: [[0; 4]; 8],
        }
    }
}

impl Carried {
    fn update(&mut self, h: &UncompressedHeader) {
        if h.is_intra_only() || h.error_resilient {
            *self = Carried::default();
        }
        let lf = &h.loop_filter;
        if lf.delta_enabled && lf.delta_update {
            for i in 0..4 {
                if lf.ref_delta_updated[i] {
                    self.ref_deltas[i] = lf.ref_deltas[i];
                }
            }
            for i in 0..2 {
                if lf.mode_delta_updated[i] {
                    self.mode_deltas[i] = lf.mode_deltas[i];
                }
            }
        }
        if h.seg.enabled && h.seg.update_data {
            (self.absolute, self.enabled, self.data) = (h.seg.abs_delta, h.seg.feature_enabled, h.seg.feature_data);
        }
    }

    /// A segment's value of a feature (0 the quantizer, 1 the loop filter) applied to the frame's.
    fn feature(&self, h: &UncompressedHeader, segment: usize, feature: usize, base: i32, limit: i32) -> i32 {
        if !h.seg.enabled || !self.enabled[segment][feature] {
            return base;
        }
        let data = i32::from(self.data[segment][feature]);
        (if self.absolute { data } else { base + data }).clamp(0, limit)
    }

    /// VASegmentParameterVP9: flags, filter levels per reference and mode, and the quantizer steps.
    fn segment(&self, h: &UncompressedHeader, id: usize, block: &mut Block, at: usize) {
        let on = |feature: usize| h.seg.enabled && self.enabled[id][feature];
        let flags = u16::from(on(2)) | ((self.data[id][2] as u16 & 3) << 1) * u16::from(on(2)) | u16::from(on(3)) << 3;
        block.half(at, flags);
        let base = i32::from(h.loop_filter.filter_level);
        if base != 0 {
            let level = self.feature(h, id, 1, base, 63);
            let scale = 1 << (level >> 5);
            for reference in 0..4 {
                for mode in 0..2 {
                    let value = if !h.loop_filter.delta_enabled {
                        level
                    } else if reference == 0 {
                        if mode == 1 { 0 } else { (level + i32::from(self.ref_deltas[0]) * scale).clamp(0, 63) }
                    } else {
                        (level + (i32::from(self.ref_deltas[reference]) + i32::from(self.mode_deltas[mode])) * scale)
                            .clamp(0, 63)
                    };
                    block.byte(at + 2 + reference * 2 + mode, value as u8);
                }
            }
        }
        let q = self.feature(h, id, 0, i32::from(h.quant.base_q_idx), 255);
        let (y_dc, y_ac) = quantizer_steps(q + h.quant.y_dc_delta, q);
        let (uv_dc, uv_ac) = quantizer_steps(q + h.quant.uv_dc_delta, q + h.quant.uv_ac_delta);
        for (i, step) in [y_ac, y_dc, uv_ac, uv_dc].into_iter().enumerate() {
            block.half(at + 10 + 2 * i, step as u16);
        }
    }
}

/// The context and surfaces for one picture size.
struct Stream {
    size: (u32, u32),
    context: u32,
    surfaces: [u32; SURFACES],
    /// VAImage to read pictures back through.
    image: Block,
}

struct Vp9 {
    api: Api,
    _node: File,
    display: Display,
    config: u32,
    stream: Option<Stream>,
    /// Each reference slot's surface (an index) and size.
    slots: [Option<(usize, (u32, u32))>; 8],
    carried: Carried,
    out: VecDeque<(VideoFrame, i64)>,
}

/// SAFETY: a VA display may be used from any thread, one at a time, which `&mut self` ensures.
unsafe impl Send for Vp9 {}

impl Drop for Vp9 {
    fn drop(&mut self) {
        self.close();
        // SAFETY: the configuration and then its display, each once.
        unsafe {
            if self.config != INVALID {
                (self.api.destroy_config)(self.display, self.config);
            }
            (self.api.terminate)(self.display);
        }
    }
}

pub(crate) fn open(codec: Codec) -> Result<Box<dyn Engine>> {
    if codec != Codec::Vp9 {
        return Err(unavailable("decodes VP9 only so far"));
    }
    on_node(|node| start(node).map(|decoder| Box::new(decoder) as Box<dyn Engine>))
}

fn start(node: File) -> Result<Vp9> {
    let api = Api::load()?;
    // SAFETY: the node stays open as long as the display, which `Vp9` keeps both of.
    let display = unsafe { (api.display_drm)(node.as_raw_fd()) };
    if display.is_null() {
        return Err(unavailable("no display on the render node"));
    }
    let (mut major, mut minor) = (0, 0);
    // SAFETY: a fresh display.
    check(unsafe { (api.initialize)(display, &mut major, &mut minor) }, "initialising the driver")?;
    let mut decoder = Vp9 {
        api,
        _node: node,
        display,
        config: INVALID,
        stream: None,
        slots: [None; 8],
        carried: Carried::default(),
        out: VecDeque::new(),
    };
    let mut attribute = Attribute { kind: ATTRIBUTE_RT_FORMAT, value: YUV420 };
    // SAFETY: one attribute and a place for the id.
    let made = check(
        unsafe { (decoder.api.create_config)(display, VP9_PROFILE0, DECODE, &mut attribute, 1, &mut decoder.config) },
        "configuring the VP9 decoder",
    );
    if made.is_err() {
        decoder.config = INVALID;
    }
    made?;
    Ok(decoder)
}

impl Vp9 {
    fn close(&mut self) {
        self.slots = [None; 8];
        let Some(mut stream) = self.stream.take() else { return };
        let image = stream.image.get(0);
        // SAFETY: each object is destroyed once, on the display that made it.
        unsafe {
            if image != INVALID {
                (self.api.destroy_image)(self.display, image);
            }
            if stream.context != INVALID {
                (self.api.destroy_context)(self.display, stream.context);
            }
            if stream.surfaces[0] != INVALID {
                (self.api.destroy_surfaces)(self.display, stream.surfaces.as_mut_ptr(), SURFACES as c_int);
            }
        }
    }

    fn resize(&mut self, size: (u32, u32)) -> Result<()> {
        self.close();
        let (w, h) = size;
        if w == 0 || h == 0 || w > 8192 || h > 8192 {
            return Err(unavailable("the picture size is out of range"));
        }
        let mut image = Block::new(120);
        image.word(0, INVALID);
        let stream = self.stream.insert(Stream { size, context: INVALID, surfaces: [INVALID; SURFACES], image });
        // SAFETY: counts match the arrays.
        unsafe {
            check(
                (self.api.create_surfaces)(
                    self.display,
                    YUV420,
                    w,
                    h,
                    stream.surfaces.as_mut_ptr(),
                    SURFACES as c_uint,
                    null_mut(),
                    0,
                ),
                "creating surfaces",
            )?;
            check(
                (self.api.create_context)(
                    self.display,
                    self.config,
                    w as c_int,
                    h as c_int,
                    PROGRESSIVE,
                    stream.surfaces.as_mut_ptr(),
                    SURFACES as c_int,
                    &mut stream.context,
                ),
                "creating a context",
            )?;
        }
        stream.image = new_image(&self.api, self.display, size)?;
        Ok(())
    }

    /// Copies a surface out as planar 4:2:0.
    fn read(&mut self, surface: usize, (w, h): (u32, u32)) -> Result<VideoFrame> {
        let stream = self.stream.as_mut().ok_or_else(|| unavailable("no stream"))?;
        read_surface(
            &self.api,
            self.display,
            stream.surfaces[surface],
            &mut stream.image,
            (w, h),
            (0, 0, w as usize, h as usize),
        )
    }

    fn frame(&mut self, data: &[u8], pts: i64) -> Result<()> {
        let sizes = std::array::from_fn(|i| self.slots[i].map(|(_, size)| size));
        let header = UncompressedHeader::parse_with_ref_sizes(data, &sizes)
            .map_err(|e| MediaError::Codec(format!("VP9: {e}")))?;
        if header.show_existing_frame {
            if let Some((surface, size)) = self.slots[usize::from(header.frame_to_show & 7)] {
                let picture = self.read(surface, size)?;
                self.out.push_back((picture, pts));
            }
            return Ok(());
        }
        if header.profile != 0 {
            return Err(unavailable("only VP9 profile 0 is decoded"));
        }
        let size = (header.width, header.height);
        if self.stream.as_ref().is_none_or(|s| s.size != size) {
            if !header.is_keyframe() {
                return Err(unavailable("the size changes, or the stream starts, between key frames"));
            }
            self.resize(size)?;
        }
        self.carried.update(&header);
        let used = self.slots.map(|s| s.map(|(i, _)| i));
        let target = (0..SURFACES).find(|i| !used.contains(&Some(*i))).ok_or_else(|| unavailable("no free surface"))?;
        let stream = self.stream.as_ref().ok_or_else(|| unavailable("no stream"))?;
        let (context, surfaces) = (stream.context, stream.surfaces);

        // VADecPictureParameterBufferVP9.
        let mut p = Block::new(92);
        p.half(0, header.width as u16);
        p.half(2, header.height as u16);
        for (i, slot) in self.slots.iter().enumerate() {
            p.word(4 + 4 * i, slot.map_or(INVALID, |(s, _)| surfaces[s]));
        }
        let bit = |value: bool, at: u32| u32::from(value) << at;
        let reference = |i: usize| u32::from(header.ref_frame_idx[i] & 7);
        let fields = bit(header.subsampling_x, 0)
            | bit(header.subsampling_y, 1)
            | bit(!header.is_keyframe(), 2)
            | bit(header.show_frame, 3)
            | bit(header.error_resilient, 4)
            | bit(header.intra_only, 5)
            | bit(header.allow_high_precision_mv, 6)
            // The two bits as coded, mapped to the order of the filters; 4 is switchable.
            | u32::from(*[1u8, 0, 2, 3].get(usize::from(header.interp_filter)).unwrap_or(&4)) << 7
            | bit(header.frame_parallel_decoding, 10)
            | u32::from(header.reset_frame_context & 3) << 11
            | bit(header.refresh_frame_context, 13)
            | u32::from(header.frame_context_idx & 3) << 14
            | bit(header.seg.enabled, 16)
            | bit(header.seg.temporal_update, 17)
            | bit(header.seg.update_map, 18)
            | reference(0) << 19
            | bit(header.ref_frame_sign_bias[1], 22)
            | reference(1) << 23
            | bit(header.ref_frame_sign_bias[2], 26)
            | reference(2) << 27
            | bit(header.ref_frame_sign_bias[3], 30)
            | bit(header.quant.lossless(), 31);
        p.word(36, fields);
        p.byte(40, header.loop_filter.filter_level);
        p.byte(41, header.loop_filter.sharpness);
        p.byte(42, header.tile_rows_log2);
        p.byte(43, header.tile_cols_log2);
        p.byte(
            44,
            u8::try_from(header.uncompressed_header_bytes).map_err(|_| unavailable("the frame header is too long"))?,
        );
        p.half(46, header.compressed_header_size);
        p.set(48, &header.seg.tree_probs);
        p.set(55, &header.seg.pred_probs);
        p.byte(58, header.profile);
        p.byte(59, header.bit_depth);

        // VASliceParameterBufferVP9: the whole frame, then the eight segments.
        let mut s = Block::new(316);
        s.word(0, u32::try_from(data.len()).map_err(|_| unavailable("a frame is too large"))?);
        for id in 0..8 {
            self.carried.segment(&header, id, &mut s, 12 + 36 * id);
        }

        let mut ids = Vec::new();
        let decoded = (|| {
            for (kind, bytes) in
                [(PICTURE_PARAMETERS, &*p.bytes()), (SLICE_PARAMETERS, &*s.bytes()), (SLICE_DATA, data)]
            {
                let mut id = INVALID;
                // SAFETY: one element of that many bytes, which the driver copies.
                check(
                    unsafe {
                        (self.api.create_buffer)(
                            self.display,
                            context,
                            kind,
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
                check((self.api.begin)(self.display, context, surfaces[target]), "starting a picture")?;
                let rendered = check(
                    (self.api.render)(self.display, context, ids.as_mut_ptr(), ids.len() as c_int),
                    "passing the frame",
                );
                let ended = check((self.api.end)(self.display, context), "decoding");
                rendered.and(ended)?;
                check((self.api.sync)(self.display, surfaces[target]), "waiting for the decoder")
            }
        })();
        for id in ids {
            // SAFETY: made above; the picture that used it is done.
            unsafe { (self.api.destroy_buffer)(self.display, id) };
        }
        decoded?;
        for (i, slot) in self.slots.iter_mut().enumerate() {
            if header.refresh_frame_flags >> i & 1 != 0 {
                *slot = Some((target, size));
            }
        }
        if header.show_frame {
            let picture = self.read(target, size)?;
            self.out.push_back((picture, pts));
        }
        Ok(())
    }
}

impl Engine for Vp9 {
    fn name(&self) -> &'static str {
        "VA-API"
    }

    fn send(&mut self, data: &[u8], pts: i64) -> Result<()> {
        if data.is_empty() {
            return Ok(());
        }
        let packet = Superframe::parse(data).map_err(|e| MediaError::Codec(format!("VP9: {e}")))?;
        for frame in packet.iter() {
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
