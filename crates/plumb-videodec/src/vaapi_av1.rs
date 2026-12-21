//! AV1 decoding through VA-API. The sequence and frame headers are read by Cascade's own parser (`av1headers`); the
//! driver gets them as picture parameters with the tiles, and decodes into surfaces that serve as the eight reference
//! slots. 8-bit 4:2:0 only (profile 0), and no film grain on a frame shown again.

use std::collections::VecDeque;
use std::ffi::{c_int, c_uint};
use std::fs::File;
use std::os::fd::AsRawFd;
use std::ptr::null_mut;

use super::{
    ATTRIBUTE_RT_FORMAT, Api, Attribute, Block, Display, INVALID, PROGRESSIVE, YUV420, check, new_image, read_surface,
    unavailable,
};
use crate::av1headers::{Frame, Headers, Sequence, Tile, tile_group};
use crate::core::{MediaError, Result, VideoFrame};
use crate::hw::Engine;
use crate::vpxheaders::obus;

const AV1_PROFILE0: c_int = 32;
const DECODE: c_int = 1;
const PICTURE_PARAMETERS: c_int = 0;
const SLICE_PARAMETERS: c_int = 4;
const SLICE_DATA: c_int = 5;
/// The eight slots, the frame being decoded, and one the film grain is put on.
const SURFACES: usize = 10;

/// The context and surfaces for one sequence's size.
struct Stream {
    size: (u32, u32),
    context: u32,
    surfaces: [u32; SURFACES],
    /// VAImage to read pictures back through.
    image: Block,
}

/// A frame whose tiles are still coming.
struct Pending {
    frame: Frame,
    target: usize,
    display: usize,
    /// Per tile group: its bytes and its tiles.
    groups: Vec<(Vec<u8>, Vec<Tile>)>,
}

struct Av1 {
    api: Api,
    _node: File,
    display: Display,
    config: u32,
    headers: Headers,
    stream: Option<Stream>,
    /// The surface (an index) each reference slot holds.
    slots: [Option<usize>; 8],
    pending: Option<Pending>,
    out: VecDeque<(VideoFrame, i64)>,
}

/// SAFETY: a VA display may be used from any thread, one at a time, which `&mut self` ensures.
unsafe impl Send for Av1 {}

impl Drop for Av1 {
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
    // SAFETY: the node stays open as long as the display, which `Av1` keeps both of.
    let display = unsafe { (api.display_drm)(node.as_raw_fd()) };
    if display.is_null() {
        return Err(unavailable("no display on the render node"));
    }
    let (mut major, mut minor) = (0, 0);
    // SAFETY: a fresh display.
    check(unsafe { (api.initialize)(display, &mut major, &mut minor) }, "initialising the driver")?;
    let mut decoder = Av1 {
        api,
        _node: node,
        display,
        config: INVALID,
        headers: Headers::new(),
        stream: None,
        slots: [None; 8],
        pending: None,
        out: VecDeque::new(),
    };
    let mut attribute = Attribute { kind: ATTRIBUTE_RT_FORMAT, value: YUV420 };
    // SAFETY: one attribute and a place for the id.
    let made = check(
        unsafe { (decoder.api.create_config)(display, AV1_PROFILE0, DECODE, &mut attribute, 1, &mut decoder.config) },
        "configuring the AV1 decoder",
    );
    if made.is_err() {
        decoder.config = INVALID;
    }
    made?;
    Ok(Box::new(decoder))
}

impl Av1 {
    fn close(&mut self) {
        self.slots = [None; 8];
        self.pending = None;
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

    /// A sequence header: a stream of another size or format begins.
    fn sequence(&mut self, payload: &[u8]) -> Result<()> {
        let s = Sequence::parse(payload)?;
        if s.profile != 0 || s.bit_depth != 8 || s.mono {
            return Err(unavailable("only 8-bit 4:2:0 colour AV1 is decoded"));
        }
        let size = (s.max_width, s.max_height);
        let same = self.stream.as_ref().is_some_and(|st| st.size == size)
            && self.headers.sequence.as_ref().is_some_and(|old| old.use_128 == s.use_128);
        self.headers.sequence = Some(s);
        if !same {
            self.resize(size)?;
        }
        Ok(())
    }

    fn show(&mut self, surface: usize, frame: &Frame, pts: i64) -> Result<()> {
        let stream = self.stream.as_mut().ok_or_else(|| unavailable("no stream"))?;
        let aligned = (stream.size.0.next_multiple_of(16), stream.size.1.next_multiple_of(16));
        let picture = read_surface(
            &self.api,
            self.display,
            stream.surfaces[surface],
            &mut stream.image,
            aligned,
            (0, 0, frame.upscaled_width as usize, frame.height as usize),
        )?;
        self.out.push_back((picture, pts));
        Ok(())
    }

    fn unit(&mut self, data: &[u8], pts: i64) -> Result<()> {
        for obu in obus(data) {
            let (kind, whole, payload) = obu?;
            let extension = if whole[0] & 4 != 0 { whole.get(1).copied().unwrap_or(0) } else { 0 };
            let (temporal, spatial) = (u32::from(extension >> 5), u32::from(extension >> 3 & 3));
            // Only the first operating point is decoded.
            let idc = self.headers.sequence.as_ref().and_then(|s| s.operating_idc.first().copied()).unwrap_or(0);
            if kind != 1
                && kind != 2
                && idc != 0
                && whole[0] & 4 != 0
                && ((idc >> temporal) & 1 == 0 || (idc >> (spatial + 8)) & 1 == 0)
            {
                continue;
            }
            match kind {
                1 => self.sequence(payload)?,
                3 | 6 => {
                    self.pending = None;
                    let frame = self.headers.parse(payload, temporal, spatial)?;
                    if let Some(slot) = frame.show_existing {
                        let surface =
                            self.slots[slot].ok_or_else(|| unavailable("a frame shown again that is not held"))?;
                        self.show(surface, &frame, pts)?;
                        if frame.refresh == 0xff {
                            self.slots = [Some(surface); 8];
                        }
                        continue;
                    }
                    let held: Vec<usize> = self.slots.iter().flatten().copied().collect();
                    let mut free = (0..SURFACES).filter(|i| !held.contains(i));
                    let target = free.next().ok_or_else(|| unavailable("no free surface"))?;
                    let display = if frame.grain.apply {
                        free.next().ok_or_else(|| unavailable("no free surface"))?
                    } else {
                        target
                    };
                    self.pending = Some(Pending { frame, target, display, groups: Vec::new() });
                    if kind == 6 {
                        let header = self.pending.as_ref().map_or(0, |p| p.frame.header_bytes);
                        self.tiles(payload.get(header..).ok_or_else(|| unavailable("a cut frame"))?, pts)?;
                    }
                }
                4 => self.tiles(payload, pts)?,
                _ => {}
            }
        }
        Ok(())
    }

    fn tiles(&mut self, payload: &[u8], pts: i64) -> Result<()> {
        let Some(pending) = self.pending.as_mut() else { return Ok(()) };
        let (start, tiles, last) = tile_group(payload, &pending.frame)?;
        pending.groups.push((payload[start..].to_vec(), tiles));
        if last {
            let pending = self.pending.take().ok_or_else(|| unavailable("no frame"))?;
            self.decode(pending, pts)?;
        }
        Ok(())
    }

    fn decode(&mut self, pending: Pending, pts: i64) -> Result<()> {
        let Pending { frame: f, target, display: shown, groups } = pending;
        let stream = self.stream.as_ref().ok_or_else(|| unavailable("no stream"))?;
        let (context, surfaces) = (stream.context, stream.surfaces);
        let s = self.headers.sequence.clone().ok_or_else(|| unavailable("no sequence"))?;
        let bit = |value: bool, at: u32| u32::from(value) << at;

        // VADecPictureParameterBufferAV1.
        let mut p = Block::new(1160);
        p.byte(1, s.order_hint_bits.saturating_sub(1) as u8);
        p.byte(2, 0);
        p.byte(3, s.matrix as u8);
        p.word(
            4,
            bit(s.still, 0)
                | bit(s.use_128, 1)
                | bit(s.filter_intra, 2)
                | bit(s.intra_edge, 3)
                | bit(s.interintra, 4)
                | bit(s.masked, 5)
                | bit(s.dual_filter, 6)
                | bit(s.order_hint, 7)
                | bit(s.jnt_comp, 8)
                | bit(s.cdef, 9)
                | bit(s.mono, 10)
                | bit(s.color_range, 11)
                | s.sx << 12
                | s.sy << 13
                | s.chroma_position << 14
                | bit(s.film_grain_present, 15),
        );
        p.word(8, surfaces[target]);
        p.word(12, surfaces[shown]);
        p.half(32, (f.upscaled_width - 1) as u16);
        p.half(34, (f.height - 1) as u16);
        for (i, slot) in self.slots.iter().enumerate() {
            p.word(40 + 4 * i, slot.map_or(INVALID, |s| surfaces[s]));
        }
        for (i, r) in f.ref_idx.iter().enumerate() {
            p.byte(72 + i, *r as u8);
        }
        p.byte(79, f.primary_ref_frame as u8);
        p.byte(80, f.order_hint as u8);
        // seg_info.
        let g = &f.segmentation;
        p.word(84, bit(g.enabled, 0) | bit(g.update_map, 1) | bit(g.temporal_update, 2) | bit(g.update_data, 3));
        for (i, row) in g.data.iter().enumerate() {
            for (j, v) in row.iter().enumerate() {
                p.half(88 + 2 * (8 * i + j), *v as u16);
            }
        }
        p.set(216, &g.mask);
        // film_grain_info.
        let n = &f.grain;
        if n.apply {
            p.word(
                240,
                1 | bit(n.chroma_from_luma, 1)
                    | n.scaling_minus_8 << 2
                    | n.ar_lag << 4
                    | n.ar_shift_minus_6 << 6
                    | n.scale_shift << 8
                    | bit(n.overlap, 10)
                    | bit(n.clip_restricted, 11),
            );
            p.half(244, n.seed);
            for (count, values, scalings, points) in
                [(246, 247, 261, &n.y_points), (275, 276, 286, &n.cb_points), (296, 297, 307, &n.cr_points)]
            {
                p.byte(count, points.len() as u8);
                for (i, (value, scaling)) in points.iter().enumerate() {
                    p.byte(values + i, *value);
                    p.byte(scalings + i, *scaling);
                }
            }
            p.set(317, &n.ar_y.map(|c| c as u8));
            p.set(341, &n.ar_cb.map(|c| c as u8));
            p.set(366, &n.ar_cr.map(|c| c as u8));
            p.byte(391, n.cb_mult);
            p.byte(392, n.cb_luma_mult);
            p.half(394, n.cb_offset);
            p.byte(396, n.cr_mult);
            p.byte(397, n.cr_luma_mult);
            p.half(398, n.cr_offset);
        }
        // Tiles.
        p.byte(416, f.tile_cols as u8);
        p.byte(417, f.tile_rows as u8);
        for (i, w) in f.col_sbs.iter().enumerate() {
            p.half(418 + 2 * i, (w - 1) as u16);
        }
        for (i, h) in f.row_sbs.iter().enumerate() {
            p.half(544 + 2 * i, (h - 1) as u16);
        }
        p.half(670, (f.tile_cols * f.tile_rows - 1) as u16);
        p.half(672, f.context_update_tile as u16);
        p.word(
            676,
            f.frame_type
                | bit(f.show, 2)
                | bit(f.showable, 3)
                | bit(f.error_resilient, 4)
                | bit(f.disable_cdf_update, 5)
                | bit(f.allow_screen_content, 6)
                | bit(f.force_integer_mv, 7)
                | bit(f.allow_intrabc, 8)
                | bit(f.use_superres, 9)
                | bit(f.allow_high_precision_mv, 10)
                | bit(f.motion_mode_switchable, 11)
                | bit(f.use_ref_frame_mvs, 12)
                | bit(f.disable_frame_end_update_cdf, 13)
                | bit(f.uniform_tiles, 14)
                | bit(f.allow_warped_motion, 15),
        );
        p.byte(680, f.superres_denominator as u8);
        p.byte(681, f.interp_filter as u8);
        p.byte(682, f.filter_level[0] as u8);
        p.byte(683, f.filter_level[1] as u8);
        p.byte(684, f.filter_level[2] as u8);
        p.byte(685, f.filter_level[3] as u8);
        p.byte(686, (f.sharpness | bit(f.lf_delta_enabled, 3) | bit(f.lf_delta_update, 4)) as u8);
        p.set(687, &f.ref_deltas.map(|d| d as u8));
        p.set(695, &f.mode_deltas.map(|d| d as u8));
        p.byte(697, f.base_q_idx as u8);
        for (i, d) in f.delta_q.iter().enumerate() {
            p.byte(698 + i, *d as u8);
        }
        if let Some([y, u, v]) = f.qm {
            p.half(704, (1 | y << 1 | u << 5 | v << 9) as u16);
        }
        p.word(
            708,
            bit(f.delta_q_present, 0)
                | f.delta_q_res << 1
                | bit(f.delta_lf_present, 3)
                | f.delta_lf_res << 4
                | bit(f.delta_lf_multi, 6)
                | f.tx_mode << 7
                | bit(f.reference_select, 9)
                | bit(f.reduced_tx_set, 10)
                | bit(f.skip_mode_present, 11),
        );
        p.byte(712, f.cdef_damping_minus_3 as u8);
        p.byte(713, f.cdef_bits as u8);
        p.set(714, &f.cdef_y);
        p.set(722, &f.cdef_uv);
        p.half(
            730,
            (f.restoration[0]
                | f.restoration[1] << 2
                | f.restoration[2] << 4
                | f.lr_unit_shift << 6
                | f.lr_uv_shift << 8) as u16,
        );
        for (i, w) in f.warps.iter().enumerate() {
            let at = 732 + 56 * i;
            p.word(at, w.kind);
            for (j, m) in w.matrix.iter().enumerate() {
                p.word(at + 4 + 4 * j, *m as u32);
            }
        }

        // One slice parameter buffer and one data buffer per tile group, in a single picture.
        let mut buffers: Vec<(c_int, Block, usize, usize)> = vec![(PICTURE_PARAMETERS, p, 1160, 1)];
        let mut data = Vec::new();
        for (bytes, tiles) in &groups {
            let mut slices = Block::new(40 * tiles.len());
            let (first, last) = (tiles[0].number, tiles[tiles.len() - 1].number);
            for (i, t) in tiles.iter().enumerate() {
                let at = 40 * i;
                slices.word(at, t.size as u32);
                slices.word(at + 4, t.offset as u32);
                slices.half(at + 12, (t.number / f.tile_cols) as u16);
                slices.half(at + 14, (t.number % f.tile_cols) as u16);
                slices.half(at + 16, first as u16);
                slices.half(at + 18, last as u16);
            }
            buffers.push((SLICE_PARAMETERS, slices, 40, tiles.len()));
            data.push(bytes.as_slice());
        }

        let mut ids = Vec::new();
        let decoded = (|| {
            let mut next = 0;
            for (kind, block, size, count) in &mut buffers {
                let mut id = INVALID;
                // SAFETY: `count` elements of `size` bytes, which the driver copies.
                check(
                    unsafe {
                        (self.api.create_buffer)(
                            self.display,
                            context,
                            *kind,
                            *size as c_uint,
                            *count as c_uint,
                            block.bytes().as_ptr().cast(),
                            &mut id,
                        )
                    },
                    "creating a buffer",
                )?;
                ids.push(id);
                if *kind == SLICE_PARAMETERS {
                    let bytes = data[next];
                    next += 1;
                    let mut id = INVALID;
                    // SAFETY: one element of that many bytes, which the driver copies.
                    check(
                        unsafe {
                            (self.api.create_buffer)(
                                self.display,
                                context,
                                SLICE_DATA,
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
                check((self.api.sync)(self.display, surfaces[shown]), "waiting for the decoder")
            }
        })();
        for id in ids {
            // SAFETY: made above; the picture that used it is done.
            unsafe { (self.api.destroy_buffer)(self.display, id) };
        }
        decoded?;

        for (i, slot) in self.slots.iter_mut().enumerate() {
            if f.refresh >> i & 1 == 1 {
                *slot = Some(target);
            }
        }
        if f.show {
            self.show(shown, &f, pts)?;
        }
        Ok(())
    }
}

impl Engine for Av1 {
    fn name(&self) -> &'static str {
        "VA-API"
    }

    fn send(&mut self, data: &[u8], pts: i64) -> Result<()> {
        if data.is_empty() {
            return Ok(());
        }
        self.unit(data, pts).map_err(|e| match e {
            MediaError::Codec(m) => MediaError::Codec(format!("AV1: {m}")),
            other => other,
        })
    }

    fn flush(&mut self) -> Result<()> {
        Ok(())
    }

    fn receive(&mut self) -> Option<(VideoFrame, i64)> {
        self.out.pop_front()
    }
}
