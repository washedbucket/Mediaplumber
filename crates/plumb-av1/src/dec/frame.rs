//! What one frame holds while it is decoded and what is kept of it for the frames that refer to it.

use super::cdfs::Cdfs;
use super::headers::{FilmGrain, Frame, Sequence};

/// One colour plane. The buffer covers whole superblocks, so prediction and reconstruction never step outside it.
#[derive(Clone, Default)]
pub struct Plane {
    pub data: Vec<u16>,
    pub stride: usize,
    pub rows: usize,
    /// The part of the buffer that is picture.
    pub width: usize,
    pub height: usize,
}

impl Plane {
    pub fn new(width: usize, height: usize) -> Plane {
        let stride = (width + 127) & !127;
        let rows = (height + 127) & !127;
        Plane { data: vec![0; stride * rows], stride, rows, width, height }
    }

    #[inline]
    pub fn at(&self, x: usize, y: usize) -> u16 {
        self.data[y * self.stride + x]
    }

    #[inline]
    pub fn row_mut(&mut self, y: usize) -> &mut [u16] {
        let s = self.stride;
        &mut self.data[y * s..(y + 1) * s]
    }

    #[inline]
    pub fn row(&self, y: usize) -> &[u16] {
        &self.data[y * self.stride..(y + 1) * self.stride]
    }
}

/// What a block's neighbours and the loop filters need to know about it, stored for every 4x4 it covers.
#[derive(Clone, Copy)]
pub struct Mi {
    pub size: u8,
    pub skip: bool,
    pub skip_mode: bool,
    pub is_inter: bool,
    pub intrabc: bool,
    pub y_mode: u8,
    pub uv_mode: u8,
    pub segment_id: u8,
    pub ref_frame: [i8; 2],
    /// Row then column, in eighths of a sample.
    pub mv: [[i16; 2]; 2],
    pub interp: [u8; 2],
    pub tx_size: u8,
    pub inter_tx: u8,
    pub tx_type: u8,
    pub motion_mode: u8,
    pub comp_group_idx: u8,
    pub compound_idx: u8,
    pub palette_size: [u8; 2],
    pub palette: [[u16; 8]; 2],
    pub delta_lf: [i8; 4],
}

impl Default for Mi {
    fn default() -> Mi {
        Mi {
            // Marks a position not decoded yet.
            size: u8::MAX,
            skip: false,
            skip_mode: false,
            is_inter: false,
            intrabc: false,
            y_mode: 0,
            uv_mode: 0,
            segment_id: 0,
            ref_frame: [0, -1],
            mv: [[0; 2]; 2],
            interp: [0; 2],
            tx_size: 0,
            inter_tx: 0,
            tx_type: 0,
            motion_mode: 0,
            comp_group_idx: 0,
            compound_idx: 1,
            palette_size: [0; 2],
            palette: [[0; 8]; 2],
            delta_lf: [0; 4],
        }
    }
}

/// The motion of one 4x4 that later frames project from: the reference it points at (or -1) and the vector.
#[derive(Clone, Copy, Default)]
pub struct SavedMv {
    pub reference: i8,
    pub mv: [i16; 2],
}

/// Loop restoration coefficients of one unit.
#[derive(Clone, Copy, Default)]
pub struct LrUnit {
    /// 0 none, 1 Wiener, 2 self-guided.
    pub kind: u8,
    pub wiener: [[i32; 3]; 2],
    pub set: u8,
    pub xqd: [i32; 2],
}

/// The grid of one frame: what was decoded at each position, filled tile by tile.
pub struct FrameData {
    pub mi_cols: usize,
    pub mi_rows: usize,
    pub num_planes: usize,
    pub sx: usize,
    pub sy: usize,
    pub bit_depth: u32,
    pub planes: [Plane; 3],
    pub mi: Vec<Mi>,
    /// The CDEF strength index of each 64x64, or -1.
    pub cdef_idx: Vec<i8>,
    pub cdef_cols: usize,
    /// Transform size of every 4x4 of each plane, for the deblocking filter.
    pub lf_tx: [Vec<u8>; 3],
    pub lf_stride: [usize; 3],
    pub lr: [Vec<LrUnit>; 3],
    pub lr_cols: [usize; 3],
    pub lr_rows: [usize; 3],
    pub lr_size: [usize; 3],
}

impl FrameData {
    pub fn new(seq: &Sequence, f: &Frame) -> FrameData {
        let mi_cols = 2 * ((f.width as usize + 7) >> 3);
        let mi_rows = 2 * ((f.height as usize + 7) >> 3);
        let num_planes = if seq.mono { 1 } else { 3 };
        let (sx, sy) = (seq.sx as usize, seq.sy as usize);
        let mut planes: [Plane; 3] = Default::default();
        let mut lf_tx: [Vec<u8>; 3] = Default::default();
        let mut lf_stride = [0; 3];
        for p in 0..num_planes {
            let (px, py) = if p > 0 { (sx, sy) } else { (0, 0) };
            let w = (f.upscaled_width as usize + px) >> px;
            let h = (f.height as usize + py) >> py;
            planes[p] = Plane::new(w.max((mi_cols * 4) >> px), h.max((mi_rows * 4) >> py));
            planes[p].width = w;
            planes[p].height = h;
            lf_stride[p] = (mi_cols >> px) + 32;
            lf_tx[p] = vec![0; lf_stride[p] * ((mi_rows >> py) + 32)];
        }
        let cdef_cols = mi_cols.div_ceil(16) + 1;
        let mut lr: [Vec<LrUnit>; 3] = Default::default();
        let (mut lr_cols, mut lr_rows, mut lr_size) = ([0; 3], [0; 3], [0; 3]);
        for p in 0..num_planes {
            if f.restoration[p] == 0 {
                continue;
            }
            let (px, py) = if p > 0 { (sx, sy) } else { (0, 0) };
            let mut size = 256 >> (2 - f.lr_unit_shift.min(2));
            if p > 0 {
                size >>= f.lr_uv_shift;
            }
            let units = |length: usize| ((length + (size >> 1)) / size).max(1);
            lr_size[p] = size;
            lr_cols[p] = units((f.upscaled_width as usize + px) >> px);
            lr_rows[p] = units((f.height as usize + py) >> py);
            lr[p] = vec![LrUnit::default(); lr_cols[p] * lr_rows[p]];
        }
        FrameData {
            mi_cols,
            mi_rows,
            num_planes,
            sx,
            sy,
            bit_depth: seq.bit_depth,
            planes,
            mi: vec![Mi::default(); mi_cols * mi_rows],
            cdef_idx: vec![-1; cdef_cols * (mi_rows.div_ceil(16) + 1)],
            cdef_cols,
            lf_tx,
            lf_stride,
            lr,
            lr_cols,
            lr_rows,
            lr_size,
        }
    }

    #[inline]
    pub fn mi_at(&self, row: usize, col: usize) -> &Mi {
        &self.mi[row * self.mi_cols + col]
    }

    #[inline]
    pub fn mi_at_mut(&mut self, row: usize, col: usize) -> &mut Mi {
        &mut self.mi[row * self.mi_cols + col]
    }
}

/// A decoded frame as later frames see it.
#[derive(Clone)]
pub struct RefFrame {
    /// The filtered picture at its output width.
    pub planes: [Plane; 3],
    pub upscaled_width: usize,
    pub height: usize,
    pub mi_cols: usize,
    pub mi_rows: usize,
    pub sx: usize,
    pub sy: usize,
    pub bit_depth: u32,
    pub intra_only: bool,
    pub key: bool,
    pub saved_order_hints: [u8; 8],
    pub mvs: Vec<SavedMv>,
    pub segment_ids: Vec<u8>,
    pub cdfs: Box<Cdfs>,
    pub grain: FilmGrain,
}
