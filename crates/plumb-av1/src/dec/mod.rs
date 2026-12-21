//! The AV1 decoder: takes temporal units apart into OBUs, decodes each frame's tiles, filters the result and keeps
//! it for the frames that refer to it.

pub mod bits;
mod cdef;
mod cdf_defaults;
mod cdfs;
mod consts;
mod deblock;
mod frame;
mod grain;
pub mod headers;
mod inter;
mod inter_info;
mod intra;
mod itx;
mod msac;
mod mvpred;
mod residual;
mod restoration;
mod setup;
mod spec_tables;
mod tile;
mod warp;
mod wedge;

use crate::core::Result;
use bits::bad;
use cdfs::Cdfs;
use frame::{FrameData, Plane, RefFrame, SavedMv};
use headers::{FilmGrain, Frame, Headers, INTRA_ONLY, KEY, Sequence};
use setup::FrameContext;
use std::sync::Arc;
use tile::{Tile, TileArea};

/// A decoded picture ready to be shown.
pub struct Picture {
    pub planes: [Plane; 3],
    pub num_planes: usize,
    pub width: usize,
    pub height: usize,
    pub sx: usize,
    pub sy: usize,
    pub bit_depth: u32,
}

/// The frame whose tile groups are still arriving.
struct Pending {
    header: Frame,
    context: FrameContext,
    data: FrameData,
    start: Box<Cdfs>,
    saved: Option<Box<Cdfs>>,
}

#[derive(Default)]
pub struct Decoder {
    headers: Headers,
    refs: [Option<Arc<RefFrame>>; 8],
    pending: Option<Pending>,
}

/// Reads an unsigned LEB128 number, returning it and the bytes it took.
fn leb128(data: &[u8]) -> Result<(usize, usize)> {
    let mut value = 0u64;
    for (i, &byte) in data.iter().enumerate().take(8) {
        value |= u64::from(byte & 0x7f) << (7 * i);
        if byte & 0x80 == 0 {
            return Ok((usize::try_from(value).map_err(|_| bad("an OBU size"))?, i + 1));
        }
    }
    Err(bad("an OBU size"))
}

impl Decoder {
    pub fn new() -> Decoder {
        Decoder::default()
    }

    /// Decodes one temporal unit, adding the pictures it shows to `out`.
    pub fn decode(&mut self, mut data: &[u8], out: &mut Vec<Picture>) -> Result<()> {
        while !data.is_empty() {
            let head = data[0];
            let kind = head >> 3 & 15;
            let extension = head & 4 != 0;
            let mut at = 1;
            let (mut temporal, mut spatial) = (0, 0);
            if extension {
                let byte = *data.get(1).ok_or_else(|| bad("a cut OBU"))?;
                temporal = u32::from(byte >> 5);
                spatial = u32::from(byte >> 3 & 3);
                at = 2;
            }
            let size = if head & 2 != 0 {
                let (size, used) = leb128(data.get(at..).ok_or_else(|| bad("a cut OBU"))?)?;
                at += used;
                size
            } else {
                data.len().checked_sub(at).ok_or_else(|| bad("a cut OBU"))?
            };
            let end = at.checked_add(size).filter(|&e| e <= data.len()).ok_or_else(|| bad("a cut OBU"))?;
            let payload = &data[at..end];
            data = &data[end..];

            if extension && kind != 1 {
                let layers = self.headers.sequence.as_ref().and_then(|s| s.operating_idc.first().copied());
                if let Some(idc) = layers.filter(|&idc| idc != 0) {
                    if idc >> temporal & 1 == 0 || idc >> (spatial + 8) & 1 == 0 {
                        continue;
                    }
                }
            }
            match kind {
                1 => self.headers.sequence = Some(Sequence::parse(payload)?),
                3 => {
                    self.begin_frame(payload, temporal, spatial, out)?;
                }
                6 => {
                    let header_bytes = self.begin_frame(payload, temporal, spatial, out)?;
                    if self.pending.is_some() {
                        self.tile_group(payload.get(header_bytes..).ok_or_else(|| bad("a cut frame"))?, out)?;
                    }
                }
                4 => self.tile_group(payload, out)?,
                _ => {}
            }
        }
        Ok(())
    }

    /// Reads a frame header and prepares to decode it. Returns the bytes the header took.
    fn begin_frame(&mut self, payload: &[u8], temporal: u32, spatial: u32, out: &mut Vec<Picture>) -> Result<usize> {
        // A repeated header of the frame being decoded changes nothing.
        if let Some(p) = &self.pending {
            return Ok(p.header.header_bytes);
        }
        let header = self.headers.parse(payload, temporal, spatial)?;
        let seq = self.headers.sequence.clone().ok_or_else(|| bad("a frame before the sequence header"))?;
        let bytes = header.header_bytes;
        if let Some(slot) = header.show_existing {
            let held = self.refs[slot].clone().ok_or_else(|| bad("a missing frame is shown"))?;
            out.push(picture(&seq, &held, &held.grain));
            if held.key {
                self.refs = std::array::from_fn(|_| Some(held.clone()));
            }
            return Ok(bytes);
        }
        if header.width == 0
            || header.height == 0
            || u64::from(header.upscaled_width) * u64::from(header.height) > 1 << 26
        {
            return Err(bad("an unreasonable frame size"));
        }

        let inter = header.frame_type != KEY && header.frame_type != INTRA_ONLY;
        if inter {
            for &slot in &header.ref_idx {
                let held = self.refs[slot as usize].as_ref().ok_or_else(|| bad("a missing reference frame"))?;
                if held.bit_depth != seq.bit_depth || held.sx != seq.sx as usize || held.sy != seq.sy as usize {
                    return Err(bad("a reference frame of another format"));
                }
                // A reference may be at most twice as large and at most sixteen times as small.
                let fits = |size: u32, held: usize| 2 * size as usize >= held && size as usize <= 16 * held;
                if !fits(header.width, held.upscaled_width) || !fits(header.height, held.height) {
                    return Err(bad("a reference frame of an unusable size"));
                }
            }
        }
        let primary = (header.primary_ref_frame != 7)
            .then(|| self.refs[header.ref_idx[header.primary_ref_frame as usize] as usize].clone())
            .flatten();
        let start = Box::new(match &primary {
            Some(held) => (*held.cdfs).clone(),
            None => Cdfs::new(header.base_q_idx as u8),
        });
        let data = FrameData::new(&seq, &header);
        let mut context = FrameContext::new(&seq, &header, &self.refs);
        context.prev_segment_ids = match &primary {
            Some(held) if held.mi_cols == data.mi_cols && held.mi_rows == data.mi_rows => held.segment_ids.clone(),
            _ => vec![0; data.mi_cols * data.mi_rows],
        };
        context.project_motion_field(&header, &self.refs, data.mi_rows, data.mi_cols);
        self.pending = Some(Pending { header, context, data, start, saved: None });
        Ok(bytes)
    }

    fn tile_group(&mut self, payload: &[u8], out: &mut Vec<Picture>) -> Result<()> {
        let pending = self.pending.as_mut().ok_or_else(|| bad("tiles without a frame"))?;
        let seq = self.headers.sequence.as_ref().ok_or_else(|| bad("a frame before the sequence header"))?;
        let header = &pending.header;
        let (start, tiles, last) = headers::tile_group(payload, header)?;
        let sb4 = if seq.use_128 { 32 } else { 16 };
        let edge = |sizes: &[u32], n: usize| sizes.iter().take(n).map(|&s| s as usize * sb4).sum::<usize>();
        for tile in tiles {
            let number = tile.number as usize;
            let (tile_row, tile_col) = (number / header.tile_cols as usize, number % header.tile_cols as usize);
            let area = TileArea {
                row_start: edge(&header.row_sbs, tile_row).min(pending.data.mi_rows),
                row_end: edge(&header.row_sbs, tile_row + 1).min(pending.data.mi_rows),
                col_start: edge(&header.col_sbs, tile_col).min(pending.data.mi_cols),
                col_end: edge(&header.col_sbs, tile_col + 1).min(pending.data.mi_cols),
            };
            let bytes =
                payload.get(start + tile.offset..start + tile.offset + tile.size).ok_or_else(|| bad("a cut tile"))?;
            let mut decoder = Tile::new(
                seq,
                header,
                &pending.context,
                &self.refs,
                &mut pending.data,
                bytes,
                (*pending.start).clone(),
                area,
            );
            decoder.decode();
            if tile.number == header.context_update_tile {
                pending.saved = Some(Box::new(decoder.cdf));
            }
        }
        if last {
            self.finish_frame(out)?;
        }
        Ok(())
    }

    /// Runs the loop filters, stores the frame in the slots it refreshes and shows it if it is to be shown.
    fn finish_frame(&mut self, out: &mut Vec<Picture>) -> Result<()> {
        let Some(Pending { header, context, mut data, start, saved }) = self.pending.take() else { return Ok(()) };
        let seq = self.headers.sequence.clone().ok_or_else(|| bad("a frame before the sequence header"))?;
        if data.mi.iter().any(|m| m.size == u8::MAX) {
            return Err(bad("tiles of a frame are missing"));
        }
        post_filter(&seq, &header, &context, &mut data);

        let mut cdfs = match saved {
            Some(saved) if !header.disable_frame_end_update_cdf => saved,
            _ => start,
        };
        cdfs.reset_counts();
        let (rows8, cols8) = (data.mi_rows >> 1, data.mi_cols >> 1);
        let mut mvs = vec![SavedMv::default(); rows8 * cols8];
        if !context.intra_frame {
            for row in 0..rows8 {
                for col in 0..cols8 {
                    let m = data.mi_at(2 * row + 1, 2 * col + 1);
                    for list in 0..2 {
                        let reference = m.ref_frame[list];
                        if reference <= 0 || !m.is_inter {
                            continue;
                        }
                        let [distance, _] = context.ref_distance([reference, reference]);
                        let mv = m.mv[list];
                        if distance < 0 && mv.iter().all(|&v| i32::from(v).abs() < (1 << 12)) {
                            mvs[row * cols8 + col] = SavedMv { reference, mv };
                        }
                    }
                }
            }
        }
        let mut planes: [Plane; 3] = Default::default();
        for (to, from) in planes.iter_mut().zip(&mut data.planes) {
            *to = std::mem::take(from);
        }
        let frame = Arc::new(RefFrame {
            planes,
            upscaled_width: header.upscaled_width as usize,
            height: header.height as usize,
            mi_cols: data.mi_cols,
            mi_rows: data.mi_rows,
            sx: data.sx,
            sy: data.sy,
            bit_depth: data.bit_depth,
            intra_only: context.intra_frame,
            key: header.frame_type == KEY,
            saved_order_hints: header.order_hints,
            mvs,
            segment_ids: data.mi.iter().map(|m| m.segment_id).collect(),
            cdfs,
            grain: header.grain.clone(),
        });
        for (i, slot) in self.refs.iter_mut().enumerate() {
            if header.refresh >> i & 1 != 0 {
                *slot = Some(frame.clone());
            }
        }
        if header.show {
            out.push(picture(&seq, &frame, &header.grain));
        }
        Ok(())
    }
}

fn post_filter(seq: &Sequence, header: &Frame, context: &FrameContext, data: &mut FrameData) {
    if header.allow_intrabc {
        return;
    }
    deblock::deblock(data, header);
    let restore = !context.all_lossless && header.restoration.iter().any(|&r| r != 0);
    let mut deblocked = if restore { data.planes.to_vec() } else { Vec::new() };
    if seq.cdef && !context.coded_lossless {
        cdef::filter(data, header);
    }
    if header.width != header.upscaled_width {
        let (from, to) = (header.width as usize, header.upscaled_width as usize);
        let rows = header.height as usize;
        let coded = data.mi_cols * 4;
        for (planes, count) in [(&mut data.planes[..], data.num_planes), (&mut deblocked[..], data.num_planes)] {
            for (plane, p) in planes.iter_mut().enumerate().take(count) {
                let (sx, sy) = if plane > 0 { (data.sx, data.sy) } else { (0, 0) };
                restoration::upscale(
                    p,
                    (from + sx) >> sx,
                    (coded + sx) >> sx,
                    (to + sx) >> sx,
                    (rows + sy) >> sy,
                    data.bit_depth,
                );
            }
        }
    }
    if restore {
        restoration::restore(data, header, &deblocked);
        deblocked.clear();
    }
}

/// Adds film grain to a tightly packed 8-bit 4:2:0 picture, for decoders that hand back the clean one.
pub fn add_grain(grain: &headers::FilmGrain, identity: bool, width: usize, height: usize, data: &mut [u8]) {
    if !grain.apply {
        return;
    }
    let (cw, ch) = (width.div_ceil(2), height.div_ceil(2));
    let sizes = [(width, height), (cw, ch), (cw, ch)];
    let mut at = 0;
    let mut planes: [Plane; 3] = std::array::from_fn(|i| {
        let (w, h) = sizes[i];
        let mut plane = Plane::new(w, h);
        for y in 0..h {
            for (to, &from) in plane.row_mut(y)[..w].iter_mut().zip(&data[at + y * w..]) {
                *to = u16::from(from);
            }
        }
        at += w * h;
        plane
    });
    grain::apply(grain, &grain::Picture { bit_depth: 8, planes: 3, sx: 1, sy: 1, identity }, &mut planes);
    let samples = planes.iter().zip(sizes).flat_map(|(p, (w, h))| (0..h).flat_map(move |y| &p.row(y)[..w]));
    for (to, &from) in data.iter_mut().zip(samples) {
        *to = from.min(255) as u8;
    }
}

fn picture(seq: &Sequence, frame: &RefFrame, grain: &FilmGrain) -> Picture {
    let mut planes = frame.planes.clone();
    let num_planes = if seq.mono { 1 } else { 3 };
    if grain.apply {
        let shape = grain::Picture {
            bit_depth: frame.bit_depth,
            planes: num_planes,
            sx: frame.sx,
            sy: frame.sy,
            identity: seq.matrix == 0,
        };
        grain::apply(grain, &shape, &mut planes);
    }
    Picture {
        planes,
        num_planes,
        width: frame.upscaled_width,
        height: frame.height,
        sx: frame.sx,
        sy: frame.sy,
        bit_depth: frame.bit_depth,
    }
}
