//! AV1 decoding on Vulkan Video. The sequence and frame headers are read by Cascade's own parser (`av1headers`) and
//! handed to the driver as std structures; the GPU's video engine decodes the tiles into the layers of one image that
//! stand for the eight reference slots. The parts shared with H.264 (instance, queues, buffers, images) are in the parent.
//!
//! Current limit: 8-bit 4:2:0 colour streams of profile 0, one operating point, and no film grain (the profile is made
//! without it, so the driver puts none on the output).

use std::collections::VecDeque;

use super::*;
use crate::av1headers::{Frame, Headers, Sequence, tile_group};
use crate::vpxheaders::obus;

/// The eight slots, and one more to decode into when all of them hold something.
const LAYERS: u32 = 9;
const AV1_MAIN: u32 = 0;
const WARP_ONE: i32 = 1 << 16;

/// A frame whose tile groups are still coming.
struct Pending {
    frame: Frame,
    /// The OBUs of the frame as they came, which the driver reads.
    data: Vec<u8>,
    /// Offset and size of each tile in `data`.
    tiles: Vec<(u32, u32)>,
}

struct Av1 {
    gpu: Gpu,
    stream: Stream,
    key: Option<Key>,
    headers: Headers,
    /// The layer each reference slot holds.
    slots: [Option<usize>; 8],
    pending: Option<Pending>,
    out: VecDeque<(VideoFrame, i64)>,
}

/// SAFETY: Vulkan handles may be used from any thread, one at a time, which `&mut self` ensures.
unsafe impl Send for Av1 {}

impl Drop for Av1 {
    fn drop(&mut self) {
        self.stream.destroy(&self.gpu);
    }
}

pub(super) fn open(gpu: Gpu) -> Result<Box<dyn Engine>> {
    Ok(Box::new(Av1 {
        gpu,
        stream: Stream::default(),
        key: None,
        headers: Headers::new(),
        slots: [None; 8],
        pending: None,
        out: VecDeque::new(),
    }))
}

fn flag(on: bool, bit: u32) -> u32 {
    u32::from(on) << bit
}

impl Av1 {
    fn sequence(&mut self, payload: &[u8]) -> Result<()> {
        let s = Sequence::parse(payload)?;
        if s.profile != 0 || s.bit_depth != 8 || s.mono {
            return Err(unavailable("only 8-bit 4:2:0 colour AV1 is decoded"));
        }
        if self.headers.sequence.as_ref() == Some(&s) {
            return Ok(());
        }
        let profile = TAG_AV1 | AV1_MAIN;
        let slots = self.gpu.capabilities(profile)?.video.maxDpbSlots.min(LAYERS) as usize;
        let key = Key { profile, width: s.max_width, height: s.max_height, slots };
        if self.key != Some(key) {
            self.stream.destroy(&self.gpu);
            self.key = None;
            self.slots = [None; 8];
            create_stream(&self.gpu, key, 7, 0, &mut self.stream)?;
            self.key = Some(key);
        }
        self.create_parameters(&s)?;
        self.headers.sequence = Some(s);
        Ok(())
    }

    /// Hands the driver the sequence header.
    fn create_parameters(&mut self, s: &Sequence) -> Result<()> {
        let mut color: StdVideoAV1ColorConfig = zero();
        color.flags = flag(s.mono, StdVideoAV1ColorConfigFlags__mono_chrome)
            | flag(s.color_range, StdVideoAV1ColorConfigFlags__color_range)
            | flag(s.separate_uv_delta_q, StdVideoAV1ColorConfigFlags__separate_uv_delta_q);
        color.BitDepth = 8;
        color.subsampling_x = s.sx as u8;
        color.subsampling_y = s.sy as u8;
        color.color_primaries = 2;
        color.transfer_characteristics = 2;
        color.matrix_coefficients = s.matrix;
        color.chroma_sample_position = s.chroma_position;
        let mut std: StdVideoAV1SequenceHeader = zero();
        std.flags = flag(s.still, StdVideoAV1SequenceHeaderFlags__still_picture)
            | flag(s.reduced, StdVideoAV1SequenceHeaderFlags__reduced_still_picture_header)
            | flag(s.use_128, StdVideoAV1SequenceHeaderFlags__use_128x128_superblock)
            | flag(s.filter_intra, StdVideoAV1SequenceHeaderFlags__enable_filter_intra)
            | flag(s.intra_edge, StdVideoAV1SequenceHeaderFlags__enable_intra_edge_filter)
            | flag(s.interintra, StdVideoAV1SequenceHeaderFlags__enable_interintra_compound)
            | flag(s.masked, StdVideoAV1SequenceHeaderFlags__enable_masked_compound)
            | flag(s.warped, StdVideoAV1SequenceHeaderFlags__enable_warped_motion)
            | flag(s.dual_filter, StdVideoAV1SequenceHeaderFlags__enable_dual_filter)
            | flag(s.order_hint, StdVideoAV1SequenceHeaderFlags__enable_order_hint)
            | flag(s.jnt_comp, StdVideoAV1SequenceHeaderFlags__enable_jnt_comp)
            | flag(s.ref_frame_mvs, StdVideoAV1SequenceHeaderFlags__enable_ref_frame_mvs)
            | flag(s.frame_ids, StdVideoAV1SequenceHeaderFlags__frame_id_numbers_present_flag)
            | flag(s.superres, StdVideoAV1SequenceHeaderFlags__enable_superres)
            | flag(s.cdef, StdVideoAV1SequenceHeaderFlags__enable_cdef)
            | flag(s.restoration, StdVideoAV1SequenceHeaderFlags__enable_restoration)
            | flag(s.film_grain_present, StdVideoAV1SequenceHeaderFlags__film_grain_params_present);
        std.seq_profile = s.profile;
        std.frame_width_bits_minus_1 = (s.width_bits - 1) as u8;
        std.frame_height_bits_minus_1 = (s.height_bits - 1) as u8;
        std.max_frame_width_minus_1 = (s.max_width - 1) as u16;
        std.max_frame_height_minus_1 = (s.max_height - 1) as u16;
        std.delta_frame_id_length_minus_2 = s.delta_id_bits.saturating_sub(2) as u8;
        std.additional_frame_id_length_minus_1 = s.id_bits.saturating_sub(s.delta_id_bits + 1) as u8;
        std.order_hint_bits_minus_1 = s.order_hint_bits.saturating_sub(1) as u8;
        std.seq_force_integer_mv = s.force_integer_mv as u8;
        std.seq_force_screen_content_tools = s.force_screen_content as u8;
        std.pColorConfig = &color;

        let mut av1: VkVideoDecodeAV1SessionParametersCreateInfoKHR = new();
        av1.pStdSequenceHeader = &std;
        let mut info: VkVideoSessionParametersCreateInfoKHR = new();
        info.pNext = (&raw const av1).cast();
        info.videoSession = self.stream.session;
        // SAFETY: every pointer in the chain is to a local that outlives the call; the old object is not in use.
        unsafe {
            (self.gpu.vk.vkDestroyVideoSessionParametersKHR)(
                self.gpu.device,
                std::mem::take(&mut self.stream.parameters),
                null(),
            );
            check(
                (self.gpu.vk.vkCreateVideoSessionParametersKHR)(
                    self.gpu.device,
                    &info,
                    null(),
                    &mut self.stream.parameters,
                ),
                "passing the sequence header",
            )
        }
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
                        let layer =
                            self.slots[slot].ok_or_else(|| unavailable("a frame shown again that is not held"))?;
                        let picture = self.read(layer, &frame)?;
                        self.out.push_back((picture, pts));
                        if frame.refresh == 0xff {
                            self.slots = [Some(layer); 8];
                        }
                        continue;
                    }
                    self.pending = Some(Pending { frame, data: Vec::new(), tiles: Vec::new() });
                    let skip = if kind == 6 {
                        self.pending.as_ref().map_or(0, |p| p.frame.header_bytes)
                    } else {
                        payload.len()
                    };
                    self.tiles(whole, payload, skip, pts)?;
                }
                4 => self.tiles(whole, payload, 0, pts)?,
                _ => {}
            }
        }
        Ok(())
    }

    /// Takes in an OBU holding the frame header (and perhaps tiles) or a tile group: `skip` bytes of its payload are
    /// the frame header, which has no tiles in it.
    fn tiles(&mut self, whole: &[u8], payload: &[u8], skip: usize, pts: i64) -> Result<()> {
        let Some(pending) = self.pending.as_mut() else { return Ok(()) };
        let base = pending.data.len();
        pending.data.extend_from_slice(whole);
        if skip >= payload.len() {
            return Ok(());
        }
        let payload_at = base + whole.len() - payload.len();
        let (start, tiles, last) = tile_group(&payload[skip..], &pending.frame)?;
        for t in tiles {
            pending.tiles.push(((payload_at + skip + start + t.offset) as u32, t.size as u32));
        }
        if last {
            let done = self.pending.take().ok_or_else(|| unavailable("no frame"))?;
            self.decode(done, pts)?;
        }
        Ok(())
    }

    /// A layer the frame can be decoded into: not one it refers to, and not one a slot it leaves alone holds.
    fn free_layer(&self, f: &Frame, layers: usize) -> Option<usize> {
        let referenced: Vec<usize> = f
            .ref_idx
            .iter()
            .filter(|_| f.frame_type == 1 || f.frame_type == 3)
            .filter_map(|&i| self.slots[i as usize])
            .collect();
        let kept = |layer: usize| (0..8).any(|i| self.slots[i] == Some(layer) && f.refresh >> i & 1 == 0);
        (0..layers).find(|l| !referenced.contains(l) && !kept(*l))
    }

    fn dist(&self, a: u32, b: u32) -> i32 {
        let Some(s) = self.headers.sequence.as_ref().filter(|s| s.order_hint) else { return 0 };
        let diff = a as i32 - b as i32;
        let m = 1i32 << (s.order_hint_bits - 1);
        (diff & (m - 1)) - (diff & m)
    }

    fn decode(&mut self, pending: Pending, pts: i64) -> Result<()> {
        let Pending { frame: f, data, tiles } = pending;
        let key = self.key.ok_or_else(|| unavailable("no sequence"))?;
        let inter = f.frame_type == 1 || f.frame_type == 3;
        let layer = self.free_layer(&f, key.slots).ok_or_else(|| unavailable("no free reference layer"))?;
        let caps = self.gpu.capabilities(key.profile)?;
        let alignment = caps.video.minBitstreamBufferSizeAlignment.max(1);
        let size = (data.len() as u64).next_multiple_of(alignment);
        if self.stream.bitstream.size < size {
            let old = std::mem::take(&mut self.stream.bitstream);
            // SAFETY: the last decode that read the old buffer has been waited for.
            unsafe {
                (self.gpu.vk.vkDestroyBuffer)(self.gpu.device, old.buffer, null());
                (self.gpu.vk.vkFreeMemory)(self.gpu.device, old.memory, null());
            }
            let capacity = size.max(1 << 20).next_power_of_two().next_multiple_of(alignment);
            buffer(&self.gpu, key.profile, capacity, BUFFER_DECODE_SRC, &mut self.stream.bitstream)?;
        }
        let mut padded = data;
        padded.resize(size as usize, 0);
        // SAFETY: the buffer is mapped, holds at least `size` bytes and is not being read.
        unsafe {
            std::ptr::copy_nonoverlapping(padded.as_ptr(), self.stream.bitstream.mapped as *mut u8, padded.len())
        };

        let seq = self.headers.sequence.clone().ok_or_else(|| unavailable("no sequence"))?;
        // The std structures the picture's headers become.
        let mi_cols = 2 * ((f.width + 7) >> 3);
        let mi_rows = 2 * ((f.height + 7) >> 3);
        let sb_shift = if seq.use_128 { 5 } else { 4 };
        // One entry per tile and a last one where the frame ends, which drivers read to size the last tile.
        let starts = |sizes: &[u32], total: u32| -> Vec<u16> {
            let mut at = 0;
            let ends = sizes.iter().map(|s| {
                at += s;
                (at << sb_shift).min(total) as u16
            });
            std::iter::once(0).chain(ends).collect()
        };
        let (mi_col_starts, mi_row_starts) = (starts(&f.col_sbs, mi_cols), starts(&f.row_sbs, mi_rows));
        let widths: Vec<u16> = f.col_sbs.iter().map(|s| (s - 1) as u16).collect();
        let heights: Vec<u16> = f.row_sbs.iter().map(|s| (s - 1) as u16).collect();
        let mut tile_info: StdVideoAV1TileInfo = zero();
        tile_info.flags = flag(f.uniform_tiles, StdVideoAV1TileInfoFlags__uniform_tile_spacing_flag);
        tile_info.TileCols = f.tile_cols as u8;
        tile_info.TileRows = f.tile_rows as u8;
        tile_info.context_update_tile_id = f.context_update_tile as u16;
        tile_info.tile_size_bytes_minus_1 = f.tile_size_bytes.saturating_sub(1) as u8;
        tile_info.pMiColStarts = mi_col_starts.as_ptr();
        tile_info.pMiRowStarts = mi_row_starts.as_ptr();
        tile_info.pWidthInSbsMinus1 = widths.as_ptr();
        tile_info.pHeightInSbsMinus1 = heights.as_ptr();

        let mut quantization: StdVideoAV1Quantization = zero();
        quantization.flags = flag(f.qm.is_some(), StdVideoAV1QuantizationFlags__using_qmatrix)
            | flag(
                f.delta_q[3] != f.delta_q[1] || f.delta_q[4] != f.delta_q[2],
                StdVideoAV1QuantizationFlags__diff_uv_delta,
            );
        quantization.base_q_idx = f.base_q_idx as u8;
        [
            quantization.DeltaQYDc,
            quantization.DeltaQUDc,
            quantization.DeltaQUAc,
            quantization.DeltaQVDc,
            quantization.DeltaQVAc,
        ] = f.delta_q.map(|d| d as i8);
        if let Some([y, u, v]) = f.qm {
            (quantization.qm_y, quantization.qm_u, quantization.qm_v) = (y as u8, u as u8, v as u8);
        }

        let mut segmentation: StdVideoAV1Segmentation = zero();
        segmentation.FeatureEnabled = f.segmentation.mask;
        segmentation.FeatureData = f.segmentation.data;

        let mut loop_filter: StdVideoAV1LoopFilter = zero();
        loop_filter.flags = flag(f.lf_delta_enabled, StdVideoAV1LoopFilterFlags__loop_filter_delta_enabled)
            | flag(f.lf_delta_update, StdVideoAV1LoopFilterFlags__loop_filter_delta_update);
        loop_filter.loop_filter_level = f.filter_level.map(|l| l as u8);
        loop_filter.loop_filter_sharpness = f.sharpness as u8;
        // The deltas are the final ones, so every one is a harmless update.
        loop_filter.update_ref_delta = if f.lf_delta_update { 0xff } else { 0 };
        loop_filter.update_mode_delta = if f.lf_delta_update { 0xff } else { 0 };
        loop_filter.loop_filter_ref_deltas = f.ref_deltas;
        loop_filter.loop_filter_mode_deltas = f.mode_deltas;

        let mut cdef: StdVideoAV1CDEF = zero();
        cdef.cdef_damping_minus_3 = f.cdef_damping_minus_3 as u8;
        cdef.cdef_bits = f.cdef_bits as u8;
        for i in 0..8 {
            cdef.cdef_y_pri_strength[i] = f.cdef_y[i] >> 2;
            cdef.cdef_y_sec_strength[i] = f.cdef_y[i] & 3;
            cdef.cdef_uv_pri_strength[i] = f.cdef_uv[i] >> 2;
            cdef.cdef_uv_sec_strength[i] = f.cdef_uv[i] & 3;
        }

        let mut restoration: StdVideoAV1LoopRestoration = zero();
        restoration.FrameRestorationType = f.restoration;
        // Sizes are coded as in the frame header: 1 for 64 samples, one more for each doubling.
        let (luma, chroma) = (1 + f.lr_unit_shift, 1 + f.lr_unit_shift - f.lr_uv_shift);
        restoration.LoopRestorationSize = [luma as u16, chroma as u16, chroma as u16];

        let mut motion: StdVideoAV1GlobalMotion = zero();
        for r in 0..8 {
            motion.gm_params[r] = [0, 0, WARP_ONE, 0, 0, WARP_ONE];
        }
        for (i, w) in f.warps.iter().enumerate() {
            motion.GmType[i + 1] = w.kind as u8;
            motion.gm_params[i + 1] = w.matrix;
        }

        let g = &f.segmentation;
        let flags = flag(f.error_resilient, StdVideoDecodeAV1PictureInfoFlags__error_resilient_mode)
            | flag(f.disable_cdf_update, StdVideoDecodeAV1PictureInfoFlags__disable_cdf_update)
            | flag(f.use_superres, StdVideoDecodeAV1PictureInfoFlags__use_superres)
            | flag(f.render_different, StdVideoDecodeAV1PictureInfoFlags__render_and_frame_size_different)
            | flag(f.allow_screen_content, StdVideoDecodeAV1PictureInfoFlags__allow_screen_content_tools)
            | flag(f.interp_filter == 4, StdVideoDecodeAV1PictureInfoFlags__is_filter_switchable)
            | flag(f.force_integer_mv, StdVideoDecodeAV1PictureInfoFlags__force_integer_mv)
            | flag(f.size_override, StdVideoDecodeAV1PictureInfoFlags__frame_size_override_flag)
            | flag(f.allow_intrabc, StdVideoDecodeAV1PictureInfoFlags__allow_intrabc)
            | flag(f.short_signaling, StdVideoDecodeAV1PictureInfoFlags__frame_refs_short_signaling)
            | flag(f.allow_high_precision_mv, StdVideoDecodeAV1PictureInfoFlags__allow_high_precision_mv)
            | flag(f.motion_mode_switchable, StdVideoDecodeAV1PictureInfoFlags__is_motion_mode_switchable)
            | flag(f.use_ref_frame_mvs, StdVideoDecodeAV1PictureInfoFlags__use_ref_frame_mvs)
            | flag(f.disable_frame_end_update_cdf, StdVideoDecodeAV1PictureInfoFlags__disable_frame_end_update_cdf)
            | flag(f.allow_warped_motion, StdVideoDecodeAV1PictureInfoFlags__allow_warped_motion)
            | flag(f.reduced_tx_set, StdVideoDecodeAV1PictureInfoFlags__reduced_tx_set)
            | flag(f.reference_select, StdVideoDecodeAV1PictureInfoFlags__reference_select)
            | flag(f.skip_mode_present, StdVideoDecodeAV1PictureInfoFlags__skip_mode_present)
            | flag(f.delta_q_present, StdVideoDecodeAV1PictureInfoFlags__delta_q_present)
            | flag(f.delta_lf_present, StdVideoDecodeAV1PictureInfoFlags__delta_lf_present)
            | flag(f.delta_lf_multi, StdVideoDecodeAV1PictureInfoFlags__delta_lf_multi)
            | flag(g.enabled, StdVideoDecodeAV1PictureInfoFlags__segmentation_enabled)
            | flag(g.update_map, StdVideoDecodeAV1PictureInfoFlags__segmentation_update_map)
            | flag(g.temporal_update, StdVideoDecodeAV1PictureInfoFlags__segmentation_temporal_update)
            | flag(g.update_data, StdVideoDecodeAV1PictureInfoFlags__segmentation_update_data)
            | flag(f.uses_lr, StdVideoDecodeAV1PictureInfoFlags__UsesLr)
            | flag(f.uses_chroma_lr, StdVideoDecodeAV1PictureInfoFlags__usesChromaLr);
        let mut std: StdVideoDecodeAV1PictureInfo = zero();
        std.flags = flags;
        std.frame_type = f.frame_type;
        std.OrderHint = f.order_hint as u8;
        std.primary_ref_frame = f.primary_ref_frame as u8;
        std.refresh_frame_flags = f.refresh as u8;
        std.interpolation_filter = f.interp_filter;
        std.TxMode = f.tx_mode;
        std.delta_q_res = f.delta_q_res as u8;
        std.delta_lf_res = f.delta_lf_res as u8;
        std.SkipModeFrame = f.skip_mode_frames;
        std.coded_denom = f.coded_denom as u8;
        std.OrderHints = f.order_hints;
        std.pTileInfo = &tile_info;
        std.pQuantization = &quantization;
        std.pSegmentation = &segmentation;
        std.pLoopFilter = &loop_filter;
        std.pCDEF = &cdef;
        std.pLoopRestoration = &restoration;
        std.pGlobalMotion = &motion;

        // The layers the frame refers to, once each, then the one it is decoded into.
        let mut name_slots = [-1i32; 7];
        let mut used: Vec<(usize, usize)> = Vec::new();
        if inter {
            #[allow(clippy::needless_range_loop)]
            for i in 0..7 {
                let slot = f.ref_idx[i] as usize;
                if let Some(l) = self.slots[slot] {
                    name_slots[i] = l as i32;
                    if !used.iter().any(|(u, _)| *u == l) {
                        used.push((l, slot));
                    }
                }
            }
        }
        let mut infos: Vec<StdVideoDecodeAV1ReferenceInfo> = used
            .iter()
            .map(|&(_, slot)| {
                let held = &f.slots[slot];
                let mut r: StdVideoDecodeAV1ReferenceInfo = zero();
                r.flags = flag(held.disable_end_cdf, StdVideoDecodeAV1ReferenceInfoFlags__disable_frame_end_update_cdf)
                    | flag(held.segmentation, StdVideoDecodeAV1ReferenceInfoFlags__segmentation_enabled);
                r.frame_type = held.frame_type as u8;
                r.RefFrameSignBias = u8::from(self.dist(held.order_hint, f.order_hint) > 0);
                r.OrderHint = held.order_hint as u8;
                r.SavedOrderHints = held.saved_order_hints;
                r
            })
            .collect();
        let mut current: StdVideoDecodeAV1ReferenceInfo = zero();
        current.flags =
            flag(f.disable_frame_end_update_cdf, StdVideoDecodeAV1ReferenceInfoFlags__disable_frame_end_update_cdf)
                | flag(g.enabled, StdVideoDecodeAV1ReferenceInfoFlags__segmentation_enabled);
        current.frame_type = f.frame_type as u8;
        current.OrderHint = f.order_hint as u8;
        current.SavedOrderHints = f.order_hints;
        infos.push(current);

        let stream = &self.stream;
        let resource = |view: u64, layer: usize| {
            let mut r: VkVideoPictureResourceInfoKHR = new();
            // The frame's own size, not the padded size of the images: the driver lays the picture out by it.
            r.codedExtent = VkExtent2D { width: f.upscaled_width, height: f.height };
            r.baseArrayLayer = layer as u32;
            r.imageViewBinding = view;
            r
        };
        let layers: Vec<usize> = used.iter().map(|&(l, _)| l).chain([layer]).collect();
        let dpb_infos: Vec<VkVideoDecodeAV1DpbSlotInfoKHR> = infos
            .iter()
            .map(|info| {
                let mut d: VkVideoDecodeAV1DpbSlotInfoKHR = new();
                d.pStdReferenceInfo = info;
                d
            })
            .collect();
        let resources: Vec<VkVideoPictureResourceInfoKHR> =
            layers.iter().map(|&l| resource(stream.pictures.view, l)).collect();
        let mut references: Vec<VkVideoReferenceSlotInfoKHR> = (0..layers.len())
            .map(|i| {
                let mut r: VkVideoReferenceSlotInfoKHR = new();
                r.pNext = (&raw const dpb_infos[i]).cast();
                r.slotIndex = layers[i] as i32;
                r.pPictureResource = &resources[i];
                r
            })
            .collect();
        let setup = references[layers.len() - 1];
        let count = layers.len() - 1;
        // While coding begins, the new picture's resource is bound but belongs to no slot yet.
        references[count].slotIndex = -1;

        let mut begin: VkVideoBeginCodingInfoKHR = new();
        begin.videoSession = stream.session;
        begin.videoSessionParameters = stream.parameters;
        begin.referenceSlotCount = references.len() as u32;
        begin.pReferenceSlots = references.as_ptr();

        let offsets: Vec<u32> = tiles.iter().map(|t| t.0).collect();
        let sizes: Vec<u32> = tiles.iter().map(|t| t.1).collect();
        let mut picture: VkVideoDecodeAV1PictureInfoKHR = new();
        picture.pStdPictureInfo = &std;
        picture.referenceNameSlotIndices = name_slots;
        picture.frameHeaderOffset = 0;
        picture.tileCount = tiles.len() as u32;
        picture.pTileOffsets = offsets.as_ptr();
        picture.pTileSizes = sizes.as_ptr();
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

        let picture = if f.show { Some(self.read(layer, &f)?) } else { None };
        for (i, slot) in self.slots.iter_mut().enumerate() {
            if f.refresh >> i & 1 == 1 {
                *slot = Some(layer);
            }
        }
        if let Some(picture) = picture {
            self.out.push_back((picture, pts));
        }
        Ok(())
    }

    /// Copies a picture out of the GPU, cut to the frame's size.
    fn read(&self, layer: usize, f: &Frame) -> Result<VideoFrame> {
        let (gpu, stream) = (&self.gpu, &self.stream);
        let (image, layer, layout) = match &stream.output {
            Some(output) => (output.image, 0, LAYOUT_DECODE_DST),
            None => (stream.pictures.image, layer as u32, LAYOUT_DPB),
        };
        let (width, height) = stream.extent;
        let luma = width as u64 * height as u64;
        let regions = [0, 1].map(|plane| VkBufferImageCopy {
            bufferOffset: if plane == 0 { 0 } else { luma },
            bufferRowLength: 0,
            bufferImageHeight: 0,
            imageSubresource: VkImageSubresourceLayers {
                aspectMask: ASPECT_PLANE[plane],
                mipLevel: 0,
                baseArrayLayer: layer,
                layerCount: 1,
            },
            imageOffset: VkOffset3D { x: 0, y: 0, z: 0 },
            imageExtent: VkExtent3D { width: width >> plane, height: height >> plane, depth: 1 },
        });
        gpu.run(&gpu.copy, |commands| {
            gpu.barrier(commands, image, (layer, 1), layout, LAYOUT_COPY_SRC);
            // SAFETY: the image is in the copy-source layout and the buffer holds both planes.
            unsafe {
                (gpu.vk.vkCmdCopyImageToBuffer)(
                    commands,
                    image,
                    LAYOUT_COPY_SRC,
                    stream.readback.buffer,
                    2,
                    regions.as_ptr(),
                )
            };
            gpu.barrier(commands, image, (layer, 1), LAYOUT_COPY_SRC, layout);
        })?;
        // SAFETY: the buffer is mapped, coherent, `size` bytes long, and the copy has finished.
        let data =
            unsafe { std::slice::from_raw_parts(stream.readback.mapped as *const u8, stream.readback.size as usize) };
        let (w, h) = (f.upscaled_width as usize, f.height as usize);
        let mut picture = nv12_to_planar(data, (width as usize, height as usize), (0, 0, w, h))?;
        // The profile asks for no grain synthesis, so the hardware hands back the clean picture.
        let identity = self.headers.sequence.as_ref().is_some_and(|s| s.matrix == 0);
        plumb_av1::dec::add_grain(&f.grain, identity, w, h, &mut picture.data);
        Ok(picture)
    }
}

impl Engine for Av1 {
    fn name(&self) -> &'static str {
        "Vulkan Video"
    }

    fn send(&mut self, data: &[u8], pts: i64) -> Result<()> {
        if data.is_empty() {
            return Ok(());
        }
        self.unit(data, pts)
    }

    fn flush(&mut self) -> Result<()> {
        Ok(())
    }

    fn receive(&mut self) -> Option<(VideoFrame, i64)> {
        self.out.pop_front()
    }
}
