//! Cascade's own AV1 encoder. It turns one picture at a time into a temporal unit (temporal delimiter, a sequence
//! header before key frames, and one frame OBU holding one tile).
//!
//! What it emits:
//!
//! - 8-bit 4:2:0 (profile 0), 4:4:4 (profile 1) and 4:2:2 (profile 2), up to 4096x2304.
//! - Key frames, and inter frames that predict from the frame before them.
//! - 64x64 superblocks split into square blocks of 32, 16 or 8 pixels, each transformed with one DCT of its own size.
//! - Intra modes DC, vertical, horizontal, the three smooth modes and Paeth for luma; DC for chroma.
//! - In inter frames every block is inter coded, with a motion vector in steps of two luma pixels so that chroma never
//!   needs interpolation.
//! - Loop filter, CDEF and loop restoration off. Inter frames are error resilient, so the probability tables restart
//!   every frame.
//!
//! Decisions:
//!
//! - A block is split while the variance of the source (key frames) or of the difference from the previous frame (inter
//!   frames) is large compared with the quantiser step. `speed` of 9 and above stops at 16x16; 8 and above tries four
//!   intra modes instead of seven and searches motion within 16 pixels instead of 64.
//! - Motion search starts from no motion and the predicted vector, then walks eight directions with halving steps.
//!
//! How it was checked:
//!
//! The reconstruction returned by `encode_picture` was compared byte for byte with what dav1d decodes from the same
//! bytes, for intra and six-frame moving sequences, sizes from 8x8 to 642x362, the three subsamplings and quantiser
//! indexes from 1 to 255.

use crate::cdf::{CoeffCdfs, ModeCdfs};
use crate::coeffs::{base_context, base_eob_context, br_context};
use crate::ec::Writer;
use crate::inter::{self, BlockInfo, Candidates, Vector};
use crate::intra::{Edges, Mode, predict};
use crate::tables as t;
use crate::txfm::{ForwardDct, reconstruct_dct};

const INTRA_CONTEXT: [usize; 13] = [0, 1, 2, 3, 4, 4, 4, 4, 3, 0, 1, 2, 0];
const MODES: [Mode; 7] = [
    Mode::Dc,
    Mode::Vertical,
    Mode::Horizontal,
    Mode::Smooth,
    Mode::SmoothVertical,
    Mode::SmoothHorizontal,
    Mode::Paeth,
];
const PARTITION_NONE: usize = 0;
const PARTITION_SPLIT: usize = 3;

#[derive(Debug, Clone, Copy)]
pub struct Layout {
    pub width: usize,
    pub height: usize,
    pub sub_x: usize,
    pub sub_y: usize,
    pub speed: u8,
}

impl Layout {
    fn mi_cols(&self) -> usize {
        2 * ((self.width + 7) >> 3)
    }

    fn mi_rows(&self) -> usize {
        2 * ((self.height + 7) >> 3)
    }

    fn profile(&self) -> u32 {
        match (self.sub_x, self.sub_y) {
            (1, 1) => 0,
            (0, 0) => 1,
            _ => 2,
        }
    }

    pub fn plane_size(&self, plane: usize) -> (usize, usize) {
        if plane == 0 {
            (self.width, self.height)
        } else {
            ((self.width + self.sub_x) >> self.sub_x, (self.height + self.sub_y) >> self.sub_y)
        }
    }

    pub fn supports(width: usize, height: usize) -> bool {
        width > 0 && height > 0 && width <= 4096 && height <= 2304
    }
}

#[derive(Default)]
struct Bits {
    bytes: Vec<u8>,
    count: u32,
}

impl Bits {
    fn put(&mut self, bits: u32, value: u32) {
        for i in (0..bits).rev() {
            if self.count.is_multiple_of(8) {
                self.bytes.push(0);
            }
            let bit = ((value >> i) & 1) as u8;
            *self.bytes.last_mut().unwrap() |= bit << (7 - self.count % 8);
            self.count += 1;
        }
    }
}

fn obu(kind: u8, payload: &[u8], out: &mut Vec<u8>) {
    out.push(kind << 3 | 2);
    let mut size = payload.len();
    loop {
        let more = if size > 127 { 0x80 } else { 0 };
        out.push((size & 0x7f) as u8 | more);
        size >>= 7;
        if size == 0 {
            break;
        }
    }
    out.extend_from_slice(payload);
}

pub fn sequence_header(layout: &Layout) -> Vec<u8> {
    let mut w = Bits::default();
    let profile = layout.profile();
    w.put(3, profile);
    w.put(4, 0);
    w.put(5, 0);
    w.put(12, 0);
    w.put(5, 13);
    w.put(1, 0);
    let need = |n: usize| (usize::BITS - (n - 1).leading_zeros()).max(1);
    let (wb, hb) = (need(layout.width), need(layout.height));
    w.put(4, wb - 1);
    w.put(4, hb - 1);
    w.put(wb, layout.width as u32 - 1);
    w.put(hb, layout.height as u32 - 1);
    w.put(1, 0);
    w.put(3, 0);
    w.put(4, 0);
    w.put(1, 0);
    w.put(2, 0);
    w.put(3, 0);
    w.put(1, 0);
    if profile != 1 {
        w.put(1, 0);
    }
    w.put(1, 0);
    w.put(1, 0);
    if profile == 0 {
        w.put(2, 0);
    }
    w.put(1, 0);
    w.put(1, 0);
    w.put(1, 1);
    let mut out = Vec::new();
    obu(1, &w.bytes, &mut out);
    out
}

pub fn codec_config(layout: &Layout) -> Vec<u8> {
    let mut out =
        vec![0x81, (layout.profile() as u8) << 5 | 13, (layout.sub_x as u8) << 3 | (layout.sub_y as u8) << 2, 0];
    out.extend(sequence_header(layout));
    out
}

fn tile_log2(block: usize, target: usize) -> u32 {
    let mut k = 0;
    while (block << k) < target {
        k += 1;
    }
    k
}

fn frame_header(layout: &Layout, qindex: u8, key: bool) -> Vec<u8> {
    let mut w = Bits::default();
    w.put(1, 0);
    w.put(2, u32::from(!key));
    w.put(1, 1);
    if key {
        w.put(1, 0);
        w.put(1, 0);
        w.put(1, 0);
    } else {
        w.put(1, 1);
        w.put(1, 0);
        w.put(1, 0);
        w.put(8, 0xFF);
        w.put(21, 0);
        w.put(1, 0);
        w.put(1, 0);
        w.put(1, 0);
        w.put(2, 0);
        w.put(1, 0);
    }
    w.put(1, 1);
    w.put(1, 1);
    let sb_cols = (layout.mi_cols() + 15) >> 4;
    let sb_rows = (layout.mi_rows() + 15) >> 4;
    if tile_log2(1, sb_cols.min(64)) > 0 {
        w.put(1, 0);
    }
    if tile_log2(1, sb_rows.min(64)) > 0 {
        w.put(1, 0);
    }
    w.put(8, u32::from(qindex));
    w.put(1, 0);
    w.put(2, 0);
    w.put(1, 0);
    w.put(1, 0);
    w.put(1, 0);
    w.put(6, 0);
    w.put(6, 0);
    w.put(3, 0);
    w.put(1, 0);
    w.put(1, 0);
    if !key {
        w.put(1, 0);
    }
    w.put(1, 1);
    if !key {
        w.put(7, 0);
    }
    w.bytes
}

struct Plane {
    stride: usize,
    limit_x: usize,
    limit_y: usize,
    source: Vec<u8>,
    recon: Vec<u8>,
    above_level: Vec<u8>,
    above_dc: Vec<u8>,
    left_level: Vec<u8>,
    left_dc: Vec<u8>,
}

impl Plane {
    fn new(data: &[u8], width: usize, height: usize, limit_x: usize, limit_y: usize) -> Self {
        let (padded_width, padded_height) = (limit_x.next_multiple_of(64), limit_y.next_multiple_of(64));
        let mut source = Vec::with_capacity(padded_width * padded_height);
        for y in 0..padded_height {
            let row = &data[y.min(height - 1) * width..][..width];
            source.extend_from_slice(row);
            source.extend(std::iter::repeat_n(row[width - 1], padded_width - width));
        }
        Self {
            stride: padded_width,
            limit_x,
            limit_y,
            recon: vec![0; source.len()],
            source,
            above_level: vec![0; limit_x / 4],
            above_dc: vec![0; limit_x / 4],
            left_level: vec![0; limit_y / 4],
            left_dc: vec![0; limit_y / 4],
        }
    }
}

struct Transformed {
    width: usize,
    height: usize,
    levels: Vec<i32>,
    coeffs: Vec<i32>,
    eob: usize,
}

fn scan(width: usize, height: usize) -> &'static [u16] {
    match (width, height) {
        (4, 4) => &t::SCAN_4X4,
        (8, 8) => &t::SCAN_8X8,
        (16, 16) => &t::SCAN_16X16,
        (4, 8) => &t::SCAN_4X8,
        (8, 4) => &t::SCAN_8X4,
        (8, 16) => &t::SCAN_8X16,
        (16, 8) => &t::SCAN_16X8,
        (16, 32) => &t::SCAN_16X32,
        (32, 16) => &t::SCAN_32X16,
        _ => &t::SCAN_32X32,
    }
}

/// With `MEDIAPLUMBER_GPU=1`, a full search of every 16x16 block on the GPU: (row, column) offsets in whole pixels,
/// row by row. Empty otherwise; they are only extra starting points, so the stream stays valid either way.
fn motion_hints(layout: &Layout, source: &[u8], reference: &[u8]) -> Vec<(i32, i32)> {
    #[cfg(not(target_family = "wasm"))]
    if let Some(gpu) = std::env::var("MEDIAPLUMBER_GPU").is_ok_and(|v| v == "1").then(plumb_gpu::shared).flatten() {
        match gpu.motion_search(source, reference, layout.width, layout.height, 16) {
            Ok(found) => return found.into_iter().map(|(x, y, _)| (y, x)).collect(),
            Err(e) => eprintln!("GPU: {e}; searching on the processor"),
        }
    }
    let _ = (layout, source, reference);
    Vec::new()
}

struct Tile<'a> {
    reference: Option<&'a [Vec<u8>; 3]>,
    hints: Vec<(i32, i32)>,
    layout: Layout,
    qindex: u8,
    planes: [Plane; 3],
    info: Vec<BlockInfo>,
    modes: ModeCdfs,
    coeffs: CoeffCdfs,
    writer: Writer,
    dct: ForwardDct,
}

impl Tile<'_> {
    fn partition_context(&self, row: usize, col: usize, log2: u32) -> usize {
        let cols = self.layout.mi_cols();
        let above = row > 0 && u32::from(self.info[(row - 1) * cols + col].width).trailing_zeros() < log2;
        let left = col > 0 && u32::from(self.info[row * cols + col - 1].height).trailing_zeros() < log2;
        usize::from(left) * 2 + usize::from(above)
    }

    fn should_split(&self, row: usize, col: usize, size: usize) -> bool {
        if size >= 16 {
            return true;
        }
        if size <= 2 || (size == 4 && self.layout.speed >= 9) {
            return false;
        }
        let plane = &self.planes[0];
        let pixels = size * 4;
        let (width, height) = self.layout.plane_size(0);
        let (mut sum, mut square) = (0i64, 0i64);
        for y in 0..pixels {
            let source = &plane.source[(row * 4 + y) * plane.stride + col * 4..][..pixels];
            for (x, &p) in source.iter().enumerate() {
                let before = self
                    .reference
                    .map_or(0, |r| r[0][(row * 4 + y).min(height - 1) * width + (col * 4 + x).min(width - 1)]);
                let value = i64::from(p) - i64::from(before);
                sum += value;
                square += value * value;
            }
        }
        let count = (pixels * pixels) as i64;
        let variance = ((square - sum * sum / count) / count) as u64;
        let step = u64::from(t::AC_Q8[usize::from(self.qindex)]) / 8;
        variance > (step * step).max(16) * if size == 4 { 4 } else { 1 }
    }

    fn partition(&mut self, row: usize, col: usize, size: usize) {
        if row >= self.layout.mi_rows() || col >= self.layout.mi_cols() {
            return;
        }
        let half = size / 2;
        let has_rows = row + half < self.layout.mi_rows();
        let has_cols = col + half < self.layout.mi_cols();
        let log2 = size.trailing_zeros();
        let split = !has_rows || !has_cols || self.should_split(row, col, size);
        let ctx = self.partition_context(row, col, log2);
        let value = if split { PARTITION_SPLIT } else { PARTITION_NONE };
        if size >= 2 {
            let index = (log2 as usize).saturating_sub(2) * 4 + ctx;
            if has_rows && has_cols {
                if size == 2 {
                    self.writer.symbol(value, &mut self.modes.partition8[ctx]);
                } else {
                    self.writer.symbol(value, &mut self.modes.partition[index]);
                }
            } else if has_rows || has_cols {
                let cdf = self.modes.partition[index];
                let probability = |e: usize| {
                    let before = if e == 0 { 32768 } else { u32::from(cdf[e - 1]) };
                    before - if e == 9 { 0 } else { u32::from(cdf[e]) }
                };
                let taken: [usize; 6] = if has_cols { [2, 3, 4, 6, 7, 9] } else { [1, 3, 4, 5, 6, 8] };
                let sum: u32 = taken.iter().map(|&e| probability(e)).sum();
                self.writer.fixed_bool(true, sum as u16);
            }
        }
        if split && size > 2 {
            for (dr, dc) in [(0, 0), (0, half), (half, 0), (half, half)] {
                self.partition(row + dr, col + dc, half);
            }
        } else {
            self.block(row, col, size);
        }
    }

    fn vector_error(&self, row: usize, col: usize, size: usize, vector: Vector) -> u32 {
        let Some(reference) = self.reference else { return u32::MAX };
        let plane = &self.planes[0];
        let (width, height) = self.layout.plane_size(0);
        let pixels = size * 4;
        let mut error = 0;
        for i in 0..pixels {
            let y = ((row * 4 + i) as isize + vector.0 as isize / 8).clamp(0, height as isize - 1) as usize;
            let source = &plane.source[(row * 4 + i) * plane.stride + col * 4..][..pixels];
            for (j, &p) in source.iter().enumerate() {
                let x = ((col * 4 + j) as isize + vector.1 as isize / 8).clamp(0, width as isize - 1) as usize;
                error += u32::from(p.abs_diff(reference[0][y * width + x]));
            }
        }
        error
    }

    fn motion_search(&self, row: usize, col: usize, size: usize, predicted: Vector) -> Vector {
        let reach = if self.layout.speed >= 8 { 16 * 8 } else { 64 * 8 };
        let penalty = |v: Vector| u32::from(v != (0, 0)) * (size * size) as u32 * 2;
        let score = |v: Vector| self.vector_error(row, col, size, v).saturating_add(penalty(v));
        let mut best = (score((0, 0)), (0, 0));
        let start = (predicted.0 / 16 * 16, predicted.1 / 16 * 16);
        if start != (0, 0) && start.0.abs() <= reach && start.1.abs() <= reach {
            let s = score(start);
            if s < best.0 {
                best = (s, start);
            }
        }
        let columns = self.layout.width / 16;
        let (x, y) = (col * 4 / 16, row * 4 / 16);
        // A GPU hint already came from a search of every whole-pixel offset, so the processor has nothing to add.
        let mut step = 8 * 16;
        if let Some(&(dr, dc)) = self.hints.get(y * columns + x).filter(|_| x < columns) {
            step = 0;
            let v: Vector = ((dr * 8) as _, (dc * 8) as _);
            if v.0.abs() <= reach && v.1.abs() <= reach {
                let s = score(v);
                if s < best.0 {
                    best = (s, v);
                }
            }
        }
        while step >= 16 {
            let centre = best.1;
            for (dr, dc) in [(-1, -1), (-1, 0), (-1, 1), (0, -1), (0, 1), (1, -1), (1, 0), (1, 1)] {
                let v = (centre.0 + dr * step, centre.1 + dc * step);
                if v.0.abs() > reach || v.1.abs() > reach {
                    continue;
                }
                let s = score(v);
                if s < best.0 {
                    best = (s, v);
                }
            }
            if best.1 == centre {
                step /= 2;
            }
        }
        best.1
    }

    fn best_mode(&self, row: usize, col: usize, size: usize) -> Mode {
        let plane = &self.planes[0];
        let pixels = size * 4;
        let edges = Edges::read(
            &plane.recon,
            plane.stride,
            (col * 4, row * 4),
            (pixels, pixels),
            (plane.limit_x, plane.limit_y),
        );
        let mut prediction = vec![0u8; pixels * pixels];
        let count = if self.layout.speed >= 8 { 4 } else { MODES.len() };
        MODES[..count]
            .iter()
            .map(|&mode| {
                predict(mode, &edges, pixels, pixels, &mut prediction);
                let error: u32 = (0..pixels)
                    .map(|y| {
                        let source = &plane.source[(row * 4 + y) * plane.stride + col * 4..][..pixels];
                        source
                            .iter()
                            .zip(&prediction[y * pixels..])
                            .map(|(&a, &b)| u32::from(a.abs_diff(b)))
                            .sum::<u32>()
                    })
                    .sum();
                (error, mode)
            })
            .min_by_key(|(error, _)| *error)
            .map_or(Mode::Dc, |(_, mode)| mode)
    }

    #[allow(clippy::too_many_arguments)]
    fn transform(
        &mut self,
        plane: usize,
        x: usize,
        y: usize,
        width: usize,
        height: usize,
        mode: Mode,
        vector: Option<Vector>,
    ) -> Transformed {
        let (frame_width, frame_height) = self.layout.plane_size(plane);
        let (sx, sy) = if plane == 0 { (0, 0) } else { (self.layout.sub_x, self.layout.sub_y) };
        let p = &mut self.planes[plane];
        let mut prediction = vec![0u8; width * height];
        match (vector, self.reference) {
            (Some(v), Some(reference)) => {
                let shift = (((v.1 / 8) >> sx) as isize, ((v.0 / 8) >> sy) as isize);
                inter::predict(
                    &reference[plane],
                    frame_width,
                    frame_height,
                    (x, y),
                    (width, height),
                    shift,
                    &mut prediction,
                );
            }
            _ => {
                let edges = Edges::read(&p.recon, p.stride, (x, y), (width, height), (p.limit_x, p.limit_y));
                predict(mode, &edges, width, height, &mut prediction);
            }
        }
        let mut residual = vec![0i16; width * height];
        for i in 0..height {
            let at = (y + i) * p.stride + x;
            p.recon[at..at + width].copy_from_slice(&prediction[i * width..][..width]);
            for j in 0..width {
                residual[i * width + j] = i16::from(p.source[at + j]) - i16::from(prediction[i * width + j]);
            }
        }
        let mut raw = vec![0f32; width * height];
        self.dct.run(&residual, width, height, &mut raw);
        let denom = if width * height >= 512 { 2 } else { 1 };
        let q = usize::from(self.qindex);
        let mut levels = vec![0i32; width * height];
        let mut coeffs = vec![0i32; width * height];
        for (i, &value) in raw.iter().enumerate() {
            let step = i32::from(if i == 0 { t::DC_Q8[q] } else { t::AC_Q8[q] });
            let bias = if i == 0 { 0.5 } else { 0.34 };
            let level = ((value.abs() * denom as f32 / step as f32 + bias) as i32).min(32767 * denom / step);
            let dequantised = level * step / denom;
            levels[i] = if value < 0.0 { -level } else { level };
            coeffs[i] = if value < 0.0 { -dequantised } else { dequantised };
        }
        let eob = scan(width, height).iter().rposition(|&pos| levels[usize::from(pos)] != 0).map_or(0, |i| i + 1);
        Transformed { width, height, levels, coeffs, eob }
    }

    fn block(&mut self, row: usize, col: usize, size: usize) {
        let cols = self.layout.mi_cols();
        let motion = self.reference.is_some().then(|| {
            let found = inter::candidates(&self.info, cols, self.layout.mi_rows(), row, col, size);
            let vector = self.motion_search(row, col, size, found.predicted());
            (found, vector)
        });
        let mode = if motion.is_some() { Mode::Dc } else { self.best_mode(row, col, size) };
        let vector = motion.as_ref().map(|m| m.1);
        let (sx, sy) = (self.layout.sub_x, self.layout.sub_y);
        let pixels = size * 4;
        let (cx, cy) = ((col * 4) >> sx, (row * 4) >> sy);
        let blocks = [
            self.transform(0, col * 4, row * 4, pixels, pixels, mode, vector),
            self.transform(1, cx, cy, pixels >> sx, pixels >> sy, Mode::Dc, vector),
            self.transform(2, cx, cy, pixels >> sx, pixels >> sy, Mode::Dc, vector),
        ];
        let skip = blocks.iter().all(|b| b.eob == 0);
        let above = (row > 0).then(|| self.info[(row - 1) * cols + col]);
        let left = (col > 0).then(|| self.info[row * cols + col - 1]);
        let skip_ctx = usize::from(above.is_some_and(|b| b.skip)) + usize::from(left.is_some_and(|b| b.skip));
        self.writer.symbol(usize::from(skip), &mut self.modes.skip[skip_ctx]);
        let y_mode = mode.symbol();
        let neighbours = above.is_some() || left.is_some();
        if let Some((found, vector)) = &motion {
            self.inter_mode(found, *vector, neighbours);
        } else {
            let above_ctx = INTRA_CONTEXT[above.map_or(0, |b| usize::from(b.mode))];
            let left_ctx = INTRA_CONTEXT[left.map_or(0, |b| usize::from(b.mode))];
            self.writer.symbol(y_mode, &mut self.modes.kf_y_mode[above_ctx][left_ctx]);
            if matches!(mode, Mode::Vertical | Mode::Horizontal) {
                self.writer.symbol(3, &mut self.modes.angle_delta[y_mode - 1]);
            }
            if pixels <= 32 {
                self.writer.symbol(0, &mut self.modes.uv_mode_cfl[y_mode]);
            } else {
                self.writer.symbol(0, &mut self.modes.uv_mode[y_mode]);
            }
        }
        let entry = BlockInfo {
            width: size as u8,
            height: size as u8,
            skip,
            mode: y_mode as u8,
            new_vector: vector.is_some_and(|v| v != (0, 0)),
            vector: vector.unwrap_or_default(),
        };
        for r in row..(row + size).min(self.layout.mi_rows()) {
            for c in col..(col + size).min(cols) {
                self.info[r * cols + c] = entry;
            }
        }
        for (plane, block) in blocks.iter().enumerate() {
            let x = if plane == 0 { col * 4 } else { (col * 4) >> sx };
            let y = if plane == 0 { row * 4 } else { (row * 4) >> sy };
            if skip {
                let p = &mut self.planes[plane];
                let (x4, y4) = (x / 4, y / 4);
                let w4 = (block.width / 4).min(p.above_level.len() - x4);
                let h4 = (block.height / 4).min(p.left_level.len() - y4);
                p.above_level[x4..x4 + w4].fill(0);
                p.above_dc[x4..x4 + w4].fill(0);
                p.left_level[y4..y4 + h4].fill(0);
                p.left_dc[y4..y4 + h4].fill(0);
                continue;
            }
            self.coefficients(plane, x / 4, y / 4, block, y_mode, vector.is_some());
            if block.eob > 0 {
                let p = &mut self.planes[plane];
                let at = y * p.stride + x;
                reconstruct_dct(&block.coeffs, block.width, block.height, &mut p.recon[at..], p.stride);
            }
        }
    }

    fn inter_mode(&mut self, found: &Candidates, vector: Vector, neighbours: bool) {
        self.writer.symbol(1, &mut self.modes.intra_inter[0]);
        let forward = if neighbours { 2 } else { 1 };
        for stage in [0, 2, 3] {
            self.writer.symbol(0, &mut self.modes.single_ref[forward][stage]);
        }
        let new = vector != (0, 0);
        self.writer.symbol(usize::from(!new), &mut self.modes.new_vector[found.new_context]);
        if new {
            if found.stack.len() > 1 {
                self.writer.symbol(0, &mut self.modes.drl[found.drl_context()]);
            }
            let predicted = found.predicted();
            self.modes.vectors.write(&mut self.writer, (vector.0 - predicted.0, vector.1 - predicted.1));
        } else {
            self.writer.symbol(0, &mut self.modes.zero_vector[0]);
        }
    }

    fn coefficients(&mut self, plane: usize, x4: usize, y4: usize, block: &Transformed, y_mode: usize, inter: bool) {
        let (width, height) = (block.width, block.height);
        let (w4, h4) = (width / 4, height / 4);
        let small = width.min(height).trailing_zeros() as usize - 2;
        let large = width.max(height).trailing_zeros() as usize - 2;
        let size_ctx = (small + large + 1) >> 1;
        let kind = usize::from(plane > 0);
        let p = &self.planes[plane];
        let max_x = p.above_level.len();
        let max_y = p.left_level.len();
        let across = x4..(x4 + w4).min(max_x);
        let down = y4..(y4 + h4).min(max_y);
        let zero_ctx = if plane == 0 {
            0
        } else {
            let above = across.clone().any(|i| p.above_level[i] != 0 || p.above_dc[i] != 0);
            let left = down.clone().any(|i| p.left_level[i] != 0 || p.left_dc[i] != 0);
            7 + usize::from(above) + usize::from(left)
        };
        let mut sign_sum = 0i32;
        for dc in across.clone().map(|i| p.above_dc[i]).chain(down.clone().map(|i| p.left_dc[i])) {
            sign_sum += match dc {
                1 => -1,
                2 => 1,
                _ => 0,
            };
        }
        let sign_ctx = match sign_sum.signum() {
            -1 => 1,
            1 => 2,
            _ => 0,
        };
        let w = &mut self.writer;
        let cdfs = &mut self.coeffs;
        w.symbol(usize::from(block.eob == 0), &mut cdfs.txb_skip[size_ctx][zero_ctx]);
        let mut total = 0u32;
        let mut dc_category = 0u8;
        if block.eob > 0 {
            if plane == 0 && inter {
                w.symbol(1, &mut self.modes.inter_tx3[small]);
            } else if plane == 0 && width < 32 {
                w.symbol(1, &mut self.modes.intra_tx2[small][y_mode]);
            }
            let order = scan(width, height);
            let eob = block.eob;
            let point = if eob <= 2 { eob } else { (usize::BITS - (eob - 1).leading_zeros()) as usize + 1 };
            let symbol = point - 1;
            match (width * height).trailing_zeros() - 4 {
                0 => w.symbol(symbol, &mut cdfs.eob16[kind][0]),
                1 => w.symbol(symbol, &mut cdfs.eob32[kind][0]),
                2 => w.symbol(symbol, &mut cdfs.eob64[kind][0]),
                3 => w.symbol(symbol, &mut cdfs.eob128[kind][0]),
                4 => w.symbol(symbol, &mut cdfs.eob256[kind][0]),
                5 => w.symbol(symbol, &mut cdfs.eob512[kind][0]),
                _ => w.symbol(symbol, &mut cdfs.eob1024[kind][0]),
            }
            if point >= 3 {
                let extra = (eob - (1 << (point - 2)) - 1) as u32;
                let shift = point as u32 - 3;
                w.symbol(((extra >> shift) & 1) as usize, &mut cdfs.eob_extra[size_ctx][kind][point - 3]);
                w.literal(shift, extra & ((1 << shift) - 1));
            }
            let mut levels = vec![0u32; width * height];
            for c in (0..eob).rev() {
                let pos = usize::from(order[c]);
                let level = block.levels[pos].unsigned_abs();
                if c == eob - 1 {
                    let ctx = base_eob_context(c, width, height);
                    w.symbol(level.min(3) as usize - 1, &mut cdfs.base_eob[size_ctx][kind][ctx]);
                } else {
                    let ctx = base_context(&levels, width, height, pos);
                    w.symbol(level.min(3) as usize, &mut cdfs.base[size_ctx][kind][ctx]);
                }
                if level > 2 {
                    let ctx = br_context(&levels, width, height, pos);
                    let mut rest = level.min(15) - 3;
                    for _ in 0..4 {
                        let step = rest.min(3);
                        w.symbol(step as usize, &mut cdfs.br[size_ctx.min(3)][kind][ctx]);
                        rest -= step;
                        if step < 3 {
                            break;
                        }
                    }
                }
                levels[pos] = level.min(15);
            }
            for (c, &pos) in order[..eob].iter().enumerate() {
                let value = block.levels[usize::from(pos)];
                if value == 0 {
                    continue;
                }
                let negative = usize::from(value < 0);
                if c == 0 {
                    w.symbol(negative, &mut cdfs.dc_sign[kind][sign_ctx]);
                } else {
                    w.literal(1, negative as u32);
                }
                let level = value.unsigned_abs();
                if level >= 15 {
                    let golomb = level - 14;
                    let length = u32::BITS - golomb.leading_zeros();
                    w.literal(length - 1, 0);
                    w.literal(length, golomb);
                }
                if pos == 0 {
                    dc_category = if value < 0 { 1 } else { 2 };
                }
                total += level;
            }
        }
        let p = &mut self.planes[plane];
        let level = total.min(63) as u8;
        p.above_level[across.clone()].fill(level);
        p.above_dc[across].fill(dc_category);
        p.left_level[down.clone()].fill(level);
        p.left_dc[down].fill(dc_category);
    }
}

pub struct Picture {
    pub data: Vec<u8>,
    pub reconstruction: [Vec<u8>; 3],
}

pub fn encode_picture(layout: &Layout, planes: [&[u8]; 3], qindex: u8, reference: Option<&[Vec<u8>; 3]>) -> Picture {
    let qindex = qindex.max(1);
    let (cols, rows) = (layout.mi_cols(), layout.mi_rows());
    let padded = |plane: usize, data: &[u8]| {
        let (w, h) = layout.plane_size(plane);
        let (sx, sy) = if plane == 0 { (0, 0) } else { (layout.sub_x, layout.sub_y) };
        Plane::new(data, w, h, (cols * 4) >> sx, (rows * 4) >> sy)
    };
    let key = reference.is_none();
    let hints = match reference {
        Some(reference) => motion_hints(layout, planes[0], &reference[0]),
        None => Vec::new(),
    };
    let mut tile = Tile {
        reference,
        hints,
        layout: *layout,
        qindex,
        planes: [padded(0, planes[0]), padded(1, planes[1]), padded(2, planes[2])],
        info: vec![BlockInfo::default(); cols * rows],
        modes: ModeCdfs::new(),
        coeffs: CoeffCdfs::new(qindex),
        writer: Writer::new(),
        dct: ForwardDct::new(),
    };
    for row in (0..rows).step_by(16) {
        for col in (0..cols).step_by(16) {
            tile.partition(row, col, 16);
        }
    }
    let mut frame = frame_header(layout, qindex, key);
    frame.extend(std::mem::replace(&mut tile.writer, Writer::new()).finish());
    let mut data = vec![0x12, 0x00];
    if key {
        data.extend(sequence_header(layout));
    }
    obu(6, &frame, &mut data);
    let reconstruction = std::array::from_fn(|plane| {
        let (w, h) = layout.plane_size(plane);
        tile.planes[plane].recon.chunks(tile.planes[plane].stride).take(h).flat_map(|row| &row[..w]).copied().collect()
    });
    Picture { data, reconstruction }
}
