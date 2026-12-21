//! VP8 decoding through VA-API. The frame headers are read with Cascade's own VP8 parser (`oximedia_codec::vp8`); the
//! driver gets them with the probabilities and the state of the boolean decoder, and decodes into surfaces that serve
//! as the last, golden and altref frames.

use std::collections::VecDeque;
use std::ffi::{c_int, c_uint};
use std::fs::File;
use std::os::fd::AsRawFd;
use std::ptr::null_mut;

use oximedia_codec::vp8::Headers;

use super::{
    ATTRIBUTE_RT_FORMAT, Api, Attribute, Block, Display, INVALID, PROGRESSIVE, YUV420, check, new_image, read_surface,
    unavailable,
};
use crate::core::{MediaError, Result, VideoFrame};
use crate::hw::Engine;

const VP8_VERSION0_3: c_int = 14;
const DECODE: c_int = 1;
const PICTURE_PARAMETERS: c_int = 0;
const MATRIX: c_int = 1;
const SLICE_PARAMETERS: c_int = 4;
const SLICE_DATA: c_int = 5;
const PROBABILITIES: c_int = 3;
/// Three references, the frame being decoded, and a spare.
const SURFACES: usize = 5;
const LAST: usize = 0;
const GOLDEN: usize = 1;
const ALTREF: usize = 2;

/// The context and surfaces for one picture size.
struct Stream {
    size: (u32, u32),
    context: u32,
    surfaces: [u32; SURFACES],
    /// VAImage to read pictures back through.
    image: Block,
}

struct Vp8 {
    api: Api,
    _node: File,
    display: Display,
    config: u32,
    headers: Headers,
    stream: Option<Stream>,
    /// The surface (an index) of the last, golden and altref frames.
    refs: [Option<usize>; 3],
    out: VecDeque<(VideoFrame, i64)>,
}

/// SAFETY: a VA display may be used from any thread, one at a time, which `&mut self` ensures.
unsafe impl Send for Vp8 {}

impl Drop for Vp8 {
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

pub(crate) fn open(node: File) -> Result<Box<dyn Engine>> {
    let api = Api::load()?;
    // SAFETY: the node stays open as long as the display, which `Vp8` keeps both of.
    let display = unsafe { (api.display_drm)(node.as_raw_fd()) };
    if display.is_null() {
        return Err(unavailable("no display on the render node"));
    }
    let (mut major, mut minor) = (0, 0);
    // SAFETY: a fresh display.
    check(unsafe { (api.initialize)(display, &mut major, &mut minor) }, "initialising the driver")?;
    let mut decoder = Vp8 {
        api,
        _node: node,
        display,
        config: INVALID,
        headers: Headers::new(),
        stream: None,
        refs: [None; 3],
        out: VecDeque::new(),
    };
    let mut attribute = Attribute { kind: ATTRIBUTE_RT_FORMAT, value: YUV420 };
    // SAFETY: one attribute and a place for the id.
    let made = check(
        unsafe { (decoder.api.create_config)(display, VP8_VERSION0_3, DECODE, &mut attribute, 1, &mut decoder.config) },
        "configuring the VP8 decoder",
    );
    if made.is_err() {
        decoder.config = INVALID;
    }
    made?;
    Ok(Box::new(decoder))
}

impl Vp8 {
    fn close(&mut self) {
        self.refs = [None; 3];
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
        let (w, h) = (size.0.next_multiple_of(16), size.1.next_multiple_of(16));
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
        stream.image = new_image(&self.api, self.display, (w, h))?;
        Ok(())
    }

    fn frame(&mut self, data: &[u8], pts: i64) -> Result<()> {
        let h = self.headers.parse(data).map_err(|e| MediaError::Codec(format!("VP8: {e}")))?;
        let size = (h.width as u32, h.height as u32);
        if self.stream.as_ref().is_none_or(|s| s.size != size) {
            if !h.key_frame {
                return Err(unavailable("the stream starts, or changes size, between key frames"));
            }
            self.resize(size)?;
        }
        let target =
            (0..SURFACES).find(|i| !self.refs.contains(&Some(*i))).ok_or_else(|| unavailable("no free surface"))?;
        let stream = self.stream.as_ref().ok_or_else(|| unavailable("no stream"))?;
        let (context, surfaces) = (stream.context, stream.surfaces);
        let reference = |slot: usize| self.refs[slot].map_or(INVALID, |i| surfaces[i]);

        // VAPictureParameterBufferVP8.
        let mut p = Block::new(112);
        p.word(0, size.0);
        p.word(4, size.1);
        for (slot, at) in [(LAST, 8), (GOLDEN, 12), (ALTREF, 16)] {
            p.word(at, reference(slot));
        }
        p.word(20, INVALID);
        let bit = |value: bool, at: u32| u32::from(value) << at;
        let fields = bit(!h.key_frame, 0)
            | h.version << 1
            | bit(h.segmentation_enabled, 4)
            | bit(h.update_segment_map, 5)
            | bit(h.update_segment_data, 6)
            | bit(h.simple_filter, 7)
            | u32::from(h.sharpness) << 8
            | bit(h.delta_enabled, 11)
            | bit(h.delta_update, 12)
            | bit(h.sign_bias_golden, 13)
            | bit(h.sign_bias_altref, 14)
            | bit(h.skip_enabled, 15)
            | bit(h.filter_level == 0, 16);
        p.word(24, fields);
        p.set(28, &h.segment_tree_probs);
        p.set(31, &h.filter_levels);
        p.set(35, &h.ref_deltas.map(|d| d as u8));
        p.set(39, &h.mode_deltas.map(|d| d as u8));
        p.byte(43, h.prob_skip_false);
        p.byte(44, h.prob_intra);
        p.byte(45, h.prob_last);
        p.byte(46, h.prob_golden);
        p.set(47, &h.y_mode_probs);
        p.set(51, &h.uv_mode_probs);
        p.set(54, &h.mv_probs[0]);
        p.set(73, &h.mv_probs[1]);
        p.byte(92, h.range);
        p.byte(93, h.value);
        p.byte(94, h.count);

        // VAProbabilityDataBufferVP8 and VAIQMatrixBufferVP8.
        let mut probabilities = Block::new(1072);
        probabilities.set(0, h.coeff_probs.as_flattened().as_flattened().as_flattened());
        let mut matrix = Block::new(64);
        for (i, q) in h.quantizers.iter().flatten().enumerate() {
            matrix.half(2 * i, *q);
        }

        // VASliceParameterBufferVP8: the whole frame, the control partition's rest, then the token partitions.
        let mut s = Block::new(72);
        s.word(0, u32::try_from(data.len()).map_err(|_| unavailable("a frame is too large"))?);
        s.word(4, h.first_partition_offset as u32);
        s.word(12, h.macroblock_offset as u32);
        s.byte(16, 1 + h.partition_sizes.len() as u8);
        s.word(20, h.first_partition_size.saturating_sub(h.macroblock_offset.div_ceil(8)) as u32);
        for (i, size) in h.partition_sizes.iter().enumerate() {
            s.word(24 + 4 * i, *size as u32);
        }

        let mut ids = Vec::new();
        let decoded = (|| {
            for (kind, bytes) in [
                (PICTURE_PARAMETERS, &*p.bytes()),
                (PROBABILITIES, &*probabilities.bytes()),
                (MATRIX, &*matrix.bytes()),
                (SLICE_PARAMETERS, &*s.bytes()),
                (SLICE_DATA, data),
            ] {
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

        // The copies come before the refreshes, and the altref's before the golden's.
        match h.copy_altref {
            1 => self.refs[ALTREF] = self.refs[LAST],
            2 => self.refs[ALTREF] = self.refs[GOLDEN],
            _ => {}
        }
        match h.copy_golden {
            1 => self.refs[GOLDEN] = self.refs[LAST],
            2 => self.refs[GOLDEN] = self.refs[ALTREF],
            _ => {}
        }
        for (refresh, slot) in [(h.refresh_golden, GOLDEN), (h.refresh_altref, ALTREF), (h.refresh_last, LAST)] {
            if refresh {
                self.refs[slot] = Some(target);
            }
        }
        if h.show {
            let stream = self.stream.as_mut().ok_or_else(|| unavailable("no stream"))?;
            let aligned = (size.0.next_multiple_of(16), size.1.next_multiple_of(16));
            let picture = read_surface(
                &self.api,
                self.display,
                stream.surfaces[target],
                &mut stream.image,
                aligned,
                (0, 0, size.0 as usize, size.1 as usize),
            )?;
            self.out.push_back((picture, pts));
        }
        Ok(())
    }
}

impl Engine for Vp8 {
    fn name(&self) -> &'static str {
        "VA-API"
    }

    fn send(&mut self, data: &[u8], pts: i64) -> Result<()> {
        if data.is_empty() {
            return Ok(());
        }
        self.frame(data, pts)
    }

    fn flush(&mut self) -> Result<()> {
        Ok(())
    }

    fn receive(&mut self) -> Option<(VideoFrame, i64)> {
        self.out.pop_front()
    }
}
