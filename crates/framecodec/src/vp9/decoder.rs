//! Per frame orchestration: header, reference checks, persistent state, compressed header, tiles, loop filter, probability adaptation, reference slot update and output. `Carry` holds everything that lives between frames.

use super::bits::{Bool, invalid};
use super::block::decode_tile;
use super::header::{UncompressedHeader, Vp9FrameType};
use super::probs::{Probs, adapt_coefficients, adapt_modes, read_compressed};
use super::state::*;
use super::superframe::Superframe;
use super::{loopfilter, quantizer_steps_at};
use crate::error::{CodecError, CodecResult};
use crate::frame::{Plane as OutputPlane, VideoFrame};
use crate::traits::{DecoderConfig, VideoDecoder};
use oximedia_core::{CodecId, PixelFormat};
use std::collections::VecDeque;
use std::sync::Arc;

const MAX_PIXELS: u64 = 8192 * 4352;

struct Carry {
    contexts: Box<[Probs; 4]>,
    pictures: [Option<Arc<Picture>>; 8],
    features: Features,
    deltas: ([i8; 4], [i8; 2]),
    segments: Vec<u8>,
    motion: Vec<Saved>,
    size: (usize, usize),
    bit_depth: u8,
    subsampling: (bool, bool),
    last_intra_only: bool,
    last_shown: bool,
    last_key: bool,
}

impl Carry {
    fn new() -> Self {
        Self {
            contexts: Box::new(std::array::from_fn(|_| Probs::default())),
            pictures: std::array::from_fn(|_| None),
            features: Features::default(),
            deltas: ([1, 0, -1, -1], [0, 0]),
            segments: Vec::new(),
            motion: Vec::new(),
            size: (0, 0),
            bit_depth: 8,
            subsampling: (true, true),
            last_intra_only: false,
            last_shown: false,
            last_key: false,
        }
    }
}

pub struct Vp9Decoder {
    carry: Carry,
    queue: VecDeque<VideoFrame>,
    width: u32,
    height: u32,
    format: PixelFormat,
    flushing: bool,
}

impl std::fmt::Debug for Vp9Decoder {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Vp9Decoder").field("width", &self.width).field("height", &self.height).finish_non_exhaustive()
    }
}

impl Vp9Decoder {
    pub fn new(_config: DecoderConfig) -> CodecResult<Self> {
        Ok(Self {
            carry: Carry::new(),
            queue: VecDeque::new(),
            width: 0,
            height: 0,
            format: PixelFormat::Yuv420p,
            flushing: false,
        })
    }

    fn decode_frame(&mut self, data: &[u8], pts: i64) -> CodecResult<()> {
        let sizes = std::array::from_fn(|i| self.carry.pictures[i].as_ref().map(|p| (p.width as u32, p.height as u32)));
        let mut h = UncompressedHeader::parse_with_ref_sizes(data, &sizes)?;
        if h.show_existing_frame {
            let picture = self.carry.pictures[usize::from(h.frame_to_show)]
                .clone()
                .ok_or_else(|| invalid("asked to show an empty reference"))?;
            self.emit(&picture, pts, false);
            self.carry.last_shown = true;
            return Ok(());
        }
        if !h.is_intra_only() {
            h.bit_depth = self.carry.bit_depth;
            (h.subsampling_x, h.subsampling_y) = self.carry.subsampling;
        }
        let (width, height) = (h.width as usize, h.height as usize);
        if h.width == 0 || h.height == 0 || u64::from(h.width) * u64::from(h.height) > MAX_PIXELS {
            return Err(invalid("frame size out of range"));
        }
        let mut refs: [Option<Arc<Picture>>; 3] = [None, None, None];
        if !h.is_intra_only() {
            for (out, &index) in refs.iter_mut().zip(&h.ref_frame_idx) {
                let picture = self.carry.pictures[usize::from(index)]
                    .clone()
                    .ok_or_else(|| invalid("missing reference frame"))?;
                let fits = 2 * width >= picture.width
                    && 2 * height >= picture.height
                    && width <= 16 * picture.width
                    && height <= 16 * picture.height;
                if !fits
                    || picture.bit_depth != h.bit_depth
                    || picture.subsampling_x != h.subsampling_x
                    || picture.subsampling_y != h.subsampling_y
                {
                    return Err(invalid("reference frame does not fit this frame"));
                }
                *out = Some(picture);
            }
        }
        let carry = &mut self.carry;
        let independent = h.is_intra_only() || h.error_resilient;
        let resized = carry.size != (width, height);
        let (mi_cols, mi_rows) = (width.div_ceil(8), height.div_ceil(8));
        let cells = mi_cols * mi_rows;
        if resized || independent {
            carry.segments.clear();
        }
        carry.segments.resize(cells, 0);
        let mut context = usize::from(h.frame_context_idx);
        if independent {
            carry.features = Features::default();
            carry.deltas = ([1, 0, -1, -1], [0, 0]);
            if h.is_keyframe() || h.error_resilient || h.reset_frame_context == 3 {
                carry.contexts.iter_mut().for_each(|c| *c = Probs::default());
            } else if h.reset_frame_context == 2 {
                carry.contexts[context] = Probs::default();
            }
            context = 0;
        }
        let lf = &h.loop_filter;
        for i in 0..4 {
            if lf.ref_delta_updated[i] {
                carry.deltas.0[i] = lf.ref_deltas[i];
            }
        }
        for i in 0..2 {
            if lf.mode_delta_updated[i] {
                carry.deltas.1[i] = lf.mode_deltas[i];
            }
        }
        if h.seg.enabled && h.seg.update_data {
            carry.features =
                Features { absolute: h.seg.abs_delta, enabled: h.seg.feature_enabled, data: h.seg.feature_data };
        }

        let header_end = h.uncompressed_header_bytes;
        let compressed_end = header_end + usize::from(h.compressed_header_size);
        let compressed = data.get(header_end..compressed_end).ok_or_else(|| invalid("truncated compressed header"))?;
        let mut probs = carry.contexts[context].clone();
        let modes = read_compressed(&mut Bool::new(compressed)?, &mut probs, &h);
        let tx_mode = modes.tx_mode;

        let (ss_x, ss_y) = (usize::from(h.subsampling_x), usize::from(h.subsampling_y));
        let chroma = ((width + ss_x) >> ss_x, (height + ss_y) >> ss_y);
        let picture = Picture {
            width,
            height,
            bit_depth: h.bit_depth,
            subsampling_x: h.subsampling_x,
            subsampling_y: h.subsampling_y,
            planes: [Plane::new(width, height), Plane::new(chroma.0, chroma.1), Plane::new(chroma.0, chroma.1)],
        };
        let mut dequant = [[[0; 2]; 2]; 8];
        for (segment, out) in dequant.iter_mut().enumerate() {
            let mut q = i32::from(h.quant.base_q_idx);
            if h.seg.enabled && carry.features.enabled[segment][Features::QUANT] {
                let value = i32::from(carry.features.data[segment][Features::QUANT]);
                q = if carry.features.absolute { value } else { q + value }.clamp(0, 255);
            }
            let (y_dc, y_ac) = quantizer_steps_at(q + h.quant.y_dc_delta, q, h.bit_depth);
            let (uv_dc, uv_ac) = quantizer_steps_at(q + h.quant.uv_dc_delta, q + h.quant.uv_ac_delta, h.bit_depth);
            *out = [[y_dc, y_ac], [uv_dc, uv_ac]];
        }
        let previous_motion =
            !h.error_resilient && !resized && !carry.last_intra_only && carry.last_shown && carry.motion.len() == cells;
        let above_width = (mi_cols.next_multiple_of(8)) * 2;
        let mut frame = Frame {
            h: &h,
            probs,
            modes,
            mi_rows,
            mi_cols,
            info: vec![Info::default(); cells],
            segments: vec![0; cells],
            old_segments: &carry.segments,
            old_motion: previous_motion.then_some(carry.motion.as_slice()),
            features: carry.features.clone(),
            dequant,
            counts: Box::default(),
            picture,
            refs,
            above_nonzero: std::array::from_fn(|_| vec![0; above_width]),
            left_nonzero: [[0; 16]; 3],
            above_partition: vec![0; mi_cols.next_multiple_of(8)],
            left_partition: [0; 8],
            above_predicted: vec![0; mi_cols],
            left_predicted: [0; 8],
            tile_start: 0,
            tile_end: mi_cols,
        };

        let superblocks = mi_cols.div_ceil(8);
        let superblock_rows = mi_rows.div_ceil(8);
        let (columns, rows) = (1usize << h.tile_cols_log2, 1usize << h.tile_rows_log2);
        let offset = |index: usize, log2: u8, count: usize, limit: usize| (((index * count) >> log2) * 8).min(limit);
        let mut rest = &data[compressed_end..];
        for tile_row in 0..rows {
            let row_start = offset(tile_row, h.tile_rows_log2, superblock_rows, mi_rows);
            let row_end = offset(tile_row + 1, h.tile_rows_log2, superblock_rows, mi_rows);
            for tile_col in 0..columns {
                let tile = if tile_row + 1 == rows && tile_col + 1 == columns {
                    rest
                } else {
                    let size = rest
                        .get(..4)
                        .map(|b| u32::from_be_bytes([b[0], b[1], b[2], b[3]]) as usize)
                        .ok_or_else(|| invalid("truncated tile size"))?;
                    let tile = rest.get(4..).and_then(|r| r.get(..size)).ok_or_else(|| invalid("truncated tile"))?;
                    rest = &rest[4 + size..];
                    tile
                };
                frame.tile_start = offset(tile_col, h.tile_cols_log2, superblocks, mi_cols);
                frame.tile_end = offset(tile_col + 1, h.tile_cols_log2, superblocks, mi_cols);
                if frame.tile_start >= frame.tile_end || row_start >= row_end {
                    continue;
                }
                decode_tile(&mut frame, &mut Bool::new(tile)?, row_start, row_end);
            }
        }
        frame.tile_start = 0;
        frame.tile_end = mi_cols;
        loopfilter::apply(&mut frame, &carry.deltas);

        let Frame { mut probs, counts, info, segments, picture, .. } = frame;
        if !h.error_resilient && !h.frame_parallel_decoding {
            let before = &carry.contexts[context];
            let factor = if !h.is_intra_only() && carry.last_key { 128 } else { 112 };
            adapt_coefficients(&mut probs, before, &counts, factor);
            if !h.is_intra_only() {
                adapt_modes(&mut probs, before, &counts, &h, tx_mode);
            }
        }
        if h.refresh_frame_context {
            carry.contexts[context] = probs;
        }
        carry.motion = info.iter().map(|i| Saved { reference: i.reference, mv: i.mv[3] }).collect();
        if h.seg.enabled {
            carry.segments = segments;
        }
        carry.size = (width, height);
        carry.bit_depth = h.bit_depth;
        carry.subsampling = (h.subsampling_x, h.subsampling_y);
        carry.last_intra_only = h.intra_only;
        carry.last_shown = h.show_frame;
        carry.last_key = h.frame_type == Vp9FrameType::Key;
        let picture = Arc::new(picture);
        for (i, slot) in carry.pictures.iter_mut().enumerate() {
            if h.refresh_frame_flags >> i & 1 != 0 {
                *slot = Some(picture.clone());
            }
        }
        if h.show_frame {
            self.emit(&picture, pts, h.is_keyframe());
        }
        Ok(())
    }

    fn emit(&mut self, picture: &Picture, pts: i64, keyframe: bool) {
        let format = format_for(picture.bit_depth, picture.subsampling_x, picture.subsampling_y);
        let bytes = if picture.bit_depth > 8 { 2 } else { 1 };
        let planes = picture
            .planes
            .iter()
            .map(|p| {
                let mut data = Vec::with_capacity(p.width * p.height * bytes);
                for row in p.data.chunks_exact(p.stride).take(p.height) {
                    if bytes == 1 {
                        data.extend(row[..p.width].iter().map(|&v| v as u8));
                    } else {
                        row[..p.width].iter().for_each(|v| data.extend_from_slice(&v.to_le_bytes()));
                    }
                }
                OutputPlane { data, stride: p.width * bytes, width: p.width as u32, height: p.height as u32 }
            })
            .collect();
        self.width = picture.width as u32;
        self.height = picture.height as u32;
        self.format = format;
        self.queue.push_back(VideoFrame {
            format,
            width: self.width,
            height: self.height,
            planes,
            timestamp: pts,
            keyframe,
            corrupt: false,
        });
    }

    #[must_use]
    pub fn pending_frames(&self) -> usize {
        self.queue.len()
    }
}

fn format_for(bit_depth: u8, ss_x: bool, ss_y: bool) -> PixelFormat {
    match (bit_depth, ss_x, ss_y) {
        (8, false, true) => PixelFormat::Yuv440p,
        (10, false, true) => PixelFormat::Yuv440p10le,
        (12, false, true) => PixelFormat::Yuv440p12le,
        (8, true, false) => PixelFormat::Yuv422p,
        (8, false, _) => PixelFormat::Yuv444p,
        (10, true, false) => PixelFormat::Yuv422p10le,
        (10, false, _) => PixelFormat::Yuv444p10le,
        (10, true, true) => PixelFormat::Yuv420p10le,
        (12, true, false) => PixelFormat::Yuv422p12le,
        (12, false, _) => PixelFormat::Yuv444p12le,
        (12, true, true) => PixelFormat::Yuv420p12le,
        _ => PixelFormat::Yuv420p,
    }
}

impl VideoDecoder for Vp9Decoder {
    fn codec(&self) -> CodecId {
        CodecId::Vp9
    }

    fn send_packet(&mut self, data: &[u8], pts: i64) -> CodecResult<()> {
        if self.flushing {
            return Err(CodecError::InvalidParameter("Cannot send packet while flushing".into()));
        }
        for (i, frame) in Superframe::parse(data)?.iter().enumerate() {
            self.decode_frame(frame, pts + i as i64)?;
        }
        Ok(())
    }

    fn receive_frame(&mut self) -> CodecResult<Option<VideoFrame>> {
        match self.queue.pop_front() {
            None if self.flushing => Err(CodecError::Eof),
            frame => Ok(frame),
        }
    }

    fn flush(&mut self) -> CodecResult<()> {
        self.flushing = true;
        Ok(())
    }

    fn reset(&mut self) {
        self.queue.clear();
        self.carry = Carry::new();
        self.flushing = false;
    }

    fn output_format(&self) -> Option<PixelFormat> {
        self.dimensions().map(|_| self.format)
    }

    fn dimensions(&self) -> Option<(u32, u32)> {
        (self.width > 0 && self.height > 0).then_some((self.width, self.height))
    }
}
