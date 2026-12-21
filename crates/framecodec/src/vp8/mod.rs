//! VP8 decoder written from the RFC 6386 bitstream specification. Public surface: `Vp8Decoder`, `Headers`, `FrameHeader`.
//!
//! Decoder state:
//!
//! - `headers`: persistent header state (see header.md).
//! - `macroblocks`, `grid`: one record per macroblock, kept between frames because the segment map persists when a frame does not update it. Reallocated, with references dropped, when the macroblock grid changes.
//! - `references`: last, golden and alternate reference pictures, shared with `Arc`.
//! - `pending`: the newest shown frame not yet received. A newer one replaces it.
//! - `size`: coded size of the last decoded frame.
//!
//! Decoding a packet:
//!
//! 1. An empty packet is a dropped frame: nothing happens.
//! 2. The header is parsed; the returned boolean decoder continues in the first partition with the per-macroblock modes.
//! 3. One boolean decoder is created for each coefficient partition. Macroblock row `r` uses partition `r % count`.
//! 4. For each macroblock in raster order: read modes, read coefficients (or clear the contexts if skipped), apply the second-order transform, predict, add the residual.
//! 5. The loop filter runs over the whole picture when the frame level is not zero, so intra prediction always sees unfiltered pixels.
//! 6. A shown frame is cropped to the coded size and stored as I420.
//! 7. Reference update. All copies take their source from the buffers as they were before this frame. A key frame replaces all three.
//!
//! Before each macroblock row below the top one, the four luma pixels right of the picture edge in the row above are filled with the last pixel, for above-right subblock prediction. On the top row they hold the border value 127.
//!
//! Prediction helpers:
//!
//! - `predict_intra`: whole-block chroma and luma prediction, or sixteen 4x4 luma subblocks each followed by its residual.
//! - `predict_inter`: luma as one 16x16 block, or for split mode as 8x8 quadrants when their four vectors match and 4x4 blocks otherwise. Chroma vectors are the luma vector halved, or for split mode the average of the four luma vectors of the quadrant, rounded away from zero. Version 3 drops the fraction of chroma vectors. Versions other than 0 use bilinear filters.
//! - `add_residual`: inverse transform of every remaining block onto the prediction.
//!
//! `reset` returns the decoder to its initial state. `flush` does nothing because frames are never delayed.

mod bool;
mod encoder;
mod header;
mod inter;
mod intra;
mod loopfilter;
mod modes;
mod picture;
mod residual;
mod tables;
mod transform;

pub use encoder::Vp8Encoder;
pub use header::{FrameHeader, Headers};

use self::bool::BoolDecoder;
use crate::{CodecError, CodecResult, DecoderConfig, Plane, VideoDecoder, VideoFrame};
use modes::{INTRA, LAST, Macroblock, MotionVector, Position, SPLIT, SUBBLOCKS};
use oximedia_core::{CodecId, PixelFormat};
use picture::Picture;
use residual::{Contexts, Residual};
use std::sync::Arc;

pub struct Vp8Decoder {
    headers: Headers,
    macroblocks: Vec<Macroblock>,
    grid: (usize, usize),
    references: Option<[Arc<Picture>; 3]>,
    pending: Option<VideoFrame>,
    size: Option<(u32, u32)>,
}

impl Vp8Decoder {
    pub fn new(config: DecoderConfig) -> CodecResult<Self> {
        if config.codec != CodecId::Vp8 {
            return Err(CodecError::InvalidParameter(format!("expected VP8, got {:?}", config.codec)));
        }
        Ok(Self::empty())
    }

    fn empty() -> Self {
        Vp8Decoder {
            headers: Headers::new(),
            macroblocks: Vec::new(),
            grid: (0, 0),
            references: None,
            pending: None,
            size: None,
        }
    }

    fn decode(&mut self, data: &[u8], pts: i64) -> CodecResult<()> {
        let (header, mut modes) = self.headers.parse_with_decoder(data)?;
        let grid = (header.width.div_ceil(16), header.height.div_ceil(16));
        if grid != self.grid {
            self.grid = grid;
            self.macroblocks = vec![Macroblock::default(); grid.0 * grid.1];
            self.references = None;
        }
        if !header.key_frame && self.references.is_none() {
            return Err(CodecError::InvalidBitstream("VP8: no reference frame".to_string()));
        }
        let mut picture = Picture::new(grid.0, grid.1);
        let mut partitions = Vec::with_capacity(header.partition_sizes.len());
        let mut start =
            header.first_partition_offset + header.first_partition_size + 3 * (header.partition_sizes.len() - 1);
        for &size in &header.partition_sizes {
            partitions.push(BoolDecoder::new(&data[start..start + size]));
            start += size;
        }
        self.decode_macroblocks(&header, &mut modes, &mut partitions, &mut picture);
        if header.filter_level != 0 {
            loopfilter::filter_frame(&header, &self.macroblocks, grid.0, &mut picture);
        }

        self.size = Some((header.width as u32, header.height as u32));
        if header.show {
            self.pending = Some(export(&header, &picture, pts));
        }
        let picture = Arc::new(picture);
        self.references = Some(match &self.references {
            Some([last, golden, altref]) if !header.key_frame => {
                let next_golden = match header.copy_golden {
                    _ if header.refresh_golden => &picture,
                    1 => last,
                    2 => altref,
                    _ => golden,
                };
                let next_altref = match header.copy_altref {
                    _ if header.refresh_altref => &picture,
                    1 => last,
                    2 => golden,
                    _ => altref,
                };
                let next_last = if header.refresh_last { &picture } else { last };
                [next_last.clone(), next_golden.clone(), next_altref.clone()]
            }
            _ => [picture.clone(), picture.clone(), picture],
        });
        Ok(())
    }

    fn decode_macroblocks(
        &mut self,
        header: &FrameHeader,
        modes: &mut BoolDecoder,
        partitions: &mut [BoolDecoder],
        picture: &mut Picture,
    ) {
        let (columns, rows) = self.grid;
        let factors: [[[u16; 2]; 3]; 4] = header.quantizers.map(|q| {
            let q = q.map(usize::from);
            [
                [tables::DC_QUANT[q[1]], tables::AC_QUANT[q[0]]],
                [tables::DC_QUANT[q[2]] * 2, (u32::from(tables::AC_QUANT[q[3]]) * 155 / 100).max(8) as u16],
                [tables::DC_QUANT[q[4]].min(132), tables::AC_QUANT[q[5]]],
            ]
        });
        let mut above = vec![Contexts::default(); columns];
        for y in 0..rows {
            let mut left = Contexts::default();
            if y > 0 {
                let luma = &mut picture.planes[0];
                let edge = luma.at(luma.width - 1, y * 16 - 1);
                let value = luma.data[edge];
                luma.data[edge + 1..edge + 5].fill(value);
            }
            let partition = &mut partitions[y % partitions.len()];
            for (x, context) in above.iter_mut().enumerate() {
                let at = Position { x, y, columns, rows };
                modes::read_macroblock(modes, header, &mut self.macroblocks, &at);
                let info = &mut self.macroblocks[y * columns + x];
                let has_y2 = info.mode != SUBBLOCKS && info.mode != SPLIT;
                let mut residual = Residual::new();
                info.coded = false;
                if info.skip {
                    context.clear(has_y2);
                    left.clear(has_y2);
                } else {
                    info.coded = residual::read_residual(
                        partition,
                        &header.coeff_probs,
                        &factors[usize::from(info.segment)],
                        has_y2,
                        context,
                        &mut left,
                        &mut residual,
                    );
                }
                if info.coded && has_y2 {
                    for (block, dc) in residual.blocks.iter_mut().zip(transform::walsh_hadamard(&residual.y2)) {
                        block[0] = dc;
                    }
                }
                if info.reference == INTRA {
                    predict_intra(info, &residual, x, y, picture);
                } else if let Some(references) = &self.references {
                    let reference = &references[usize::from(info.reference - LAST)];
                    predict_inter(header.version, info, reference, x, y, picture);
                }
                if info.coded {
                    add_residual(info, &residual, x, y, picture);
                }
            }
        }
    }
}

fn predict_intra(info: &Macroblock, residual: &Residual, x: usize, y: usize, picture: &mut Picture) {
    let (above, left) = (y > 0, x > 0);
    for plane in &mut picture.planes[1..] {
        let at = plane.at(x * 8, y * 8);
        intra::predict_block(&mut plane.data, at, plane.stride, 8, info.chroma_mode, above, left);
    }
    let luma = &mut picture.planes[0];
    let at = luma.at(x * 16, y * 16);
    let stride = luma.stride;
    if info.mode != SUBBLOCKS {
        intra::predict_block(&mut luma.data, at, stride, 16, info.mode, above, left);
        return;
    }
    let beyond: [u8; 4] = std::array::from_fn(|i| luma.data[at - stride + 16 + i]);
    for block in 0..16 {
        let here = at + (block / 4) * 4 * stride + (block % 4) * 4;
        let above_right =
            if block % 4 == 3 { beyond } else { std::array::from_fn(|i| luma.data[here - stride + 4 + i]) };
        intra::predict_subblock(&mut luma.data, here, stride, info.submodes[block], above_right);
        if info.coded {
            transform::idct_add(&residual.blocks[block], &mut luma.data, here, stride);
        }
    }
}

fn predict_inter(version: u32, info: &Macroblock, reference: &Picture, x: usize, y: usize, picture: &mut Picture) {
    let bilinear = version != 0;
    let mask = if version == 3 { !7 } else { !0 };
    let [luma, u, v] = &mut picture.planes;
    let [reference_y, reference_u, reference_v] = &reference.planes;
    let mut chroma = |px: usize, py: usize, size: usize, vector: MotionVector| {
        for (source, target) in [(reference_u, &mut *u), (reference_v, &mut *v)] {
            let block = inter::Block { x: px, y: py, width: size, height: size };
            inter::predict(source, target, block, vector, bilinear);
        }
    };
    let mut luminance = |px: usize, py: usize, size: usize, vector: MotionVector| {
        let block = inter::Block { x: px, y: py, width: size, height: size };
        inter::predict(reference_y, luma, block, vector, bilinear);
    };
    if info.mode != SPLIT {
        let vector = info.vectors[15];
        luminance(x * 16, y * 16, 16, vector);
        chroma(x * 8, y * 8, 8, vector.map(|c| (c / 2) & mask));
        return;
    }
    for quadrant in 0..4 {
        let (column, row) = (quadrant % 2, quadrant / 2);
        let first = row * 8 + column * 2;
        let members = [first, first + 1, first + 4, first + 5];
        let vectors = members.map(|m| info.vectors[m]);
        if vectors.iter().all(|&v| v == vectors[0]) {
            luminance(x * 16 + column * 8, y * 16 + row * 8, 8, vectors[0]);
        } else {
            for (i, &vector) in vectors.iter().enumerate() {
                luminance(x * 16 + column * 8 + (i % 2) * 4, y * 16 + row * 8 + (i / 2) * 4, 4, vector);
            }
        }
        let average: MotionVector = std::array::from_fn(|axis| {
            let sum: i32 = vectors.iter().map(|v| i32::from(v[axis])).sum();
            ((sum + 4 * if sum < 0 { -1 } else { 1 }) / 8) as i16 & mask
        });
        chroma(x * 8 + column * 4, y * 8 + row * 4, 4, average);
    }
}

fn add_residual(info: &Macroblock, residual: &Residual, x: usize, y: usize, picture: &mut Picture) {
    let subblocks_done = info.reference == INTRA && info.mode == SUBBLOCKS;
    for (number, plane) in picture.planes.iter_mut().enumerate() {
        if number == 0 && subblocks_done {
            continue;
        }
        let (size, first) = [(16, 0), (8, 16), (8, 20)][number];
        let at = plane.at(x * size, y * size);
        let across = size / 4;
        for block in 0..across * across {
            let here = at + (block / across) * 4 * plane.stride + (block % across) * 4;
            transform::idct_add(&residual.blocks[first + block], &mut plane.data, here, plane.stride);
        }
    }
}

fn export(header: &FrameHeader, picture: &Picture, pts: i64) -> VideoFrame {
    let (width, height) = (header.width, header.height);
    let planes = picture
        .planes
        .iter()
        .enumerate()
        .map(|(number, plane)| {
            let (w, h) = if number == 0 { (width, height) } else { (width.div_ceil(2), height.div_ceil(2)) };
            Plane { data: plane.cropped(w, h), stride: w, width: w as u32, height: h as u32 }
        })
        .collect();
    VideoFrame {
        format: PixelFormat::Yuv420p,
        width: width as u32,
        height: height as u32,
        planes,
        timestamp: pts,
        keyframe: header.key_frame,
        corrupt: false,
    }
}

impl VideoDecoder for Vp8Decoder {
    fn codec(&self) -> CodecId {
        CodecId::Vp8
    }

    fn send_packet(&mut self, data: &[u8], pts: i64) -> CodecResult<()> {
        if data.is_empty() {
            return Ok(());
        }
        self.decode(data, pts)
    }

    fn receive_frame(&mut self) -> CodecResult<Option<VideoFrame>> {
        Ok(self.pending.take())
    }

    fn flush(&mut self) -> CodecResult<()> {
        Ok(())
    }

    fn reset(&mut self) {
        *self = Self::empty();
    }

    fn output_format(&self) -> Option<PixelFormat> {
        self.size.map(|_| PixelFormat::Yuv420p)
    }

    fn dimensions(&self) -> Option<(u32, u32)> {
        self.size
    }
}
