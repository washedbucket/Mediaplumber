//! Intra prediction, chroma from luma and palettes (specification 7.11.2, 7.11.4 and 7.11.5).

use super::consts::*;
use super::spec_tables::INTRA_FILTER_TAPS;
use super::tile::{Block, Tile, is_directional};
use crate::tables::SM_WEIGHTS;

/// Where index 0 of an edge sits in its buffer; upsampling reaches two before it.
const ORIGIN: usize = 16;

/// One edge of neighbouring samples, addressed from -2.
struct Edge([i32; 320]);

impl Edge {
    #[inline]
    fn at(&self, i: isize) -> i32 {
        self.0[(ORIGIN as isize + i) as usize]
    }

    #[inline]
    fn set(&mut self, i: isize, v: i32) {
        self.0[(ORIGIN as isize + i) as usize] = v;
    }

    /// Smooths the `size` samples starting at -1, leaving the first.
    fn filter(&mut self, size: usize, strength: usize) {
        if strength == 0 {
            return;
        }
        const KERNEL: [[i32; 5]; 3] = [[0, 4, 8, 4, 0], [0, 5, 6, 5, 0], [2, 4, 4, 4, 2]];
        let mut copy = [0i32; 320];
        for (i, v) in copy.iter_mut().enumerate().take(size) {
            *v = self.at(i as isize - 1);
        }
        for i in 1..size {
            let sum: i32 =
                (0..5).map(|j| KERNEL[strength - 1][j] * copy[(i + j).saturating_sub(2).min(size - 1)]).sum();
            self.set(i as isize - 1, (sum + 8) >> 4);
        }
    }

    /// Doubles the resolution of the `count` samples from 0.
    fn upsample(&mut self, count: usize, max: i32) {
        let mut copy = [0i32; 80];
        copy[0] = self.at(-1);
        for i in -1..count as isize {
            copy[(i + 2) as usize] = self.at(i);
        }
        copy[count + 2] = self.at(count as isize - 1);
        self.set(-2, copy[0]);
        for i in 0..count {
            let s = -copy[i] + 9 * copy[i + 1] + 9 * copy[i + 2] - copy[i + 3];
            self.set(2 * i as isize - 1, ((s + 8) >> 4).clamp(0, max));
            self.set(2 * i as isize, copy[i + 2]);
        }
    }
}

fn filter_strength(w: usize, h: usize, smooth: bool, delta: i32) -> usize {
    let d = delta.abs();
    let size = w + h;
    let steps: &[i32] = match (smooth, size) {
        (false, 0..=8) => &[56],
        (false, 9..=16) => &[40],
        (false, 17..=24) => &[8, 16, 32],
        (false, 25..=32) => &[1, 4, 32],
        (true, 0..=8) => &[40, 64],
        (true, 9..=16) => &[20, 48],
        (true, 17..=24) => return if d >= 4 { 3 } else { 0 },
        _ => return if d >= 1 { 3 } else { 0 },
    };
    steps.iter().filter(|&&s| d >= s).count()
}

fn upsamples(w: usize, h: usize, smooth: bool, delta: i32) -> bool {
    let d = delta.abs();
    d > 0 && d < 40 && w + h <= if smooth { 8 } else { 16 }
}

fn derivative(angle: i32) -> i32 {
    match angle {
        3 => 1023,
        6 => 547,
        9 => 372,
        14 => 273,
        17 => 215,
        20 => 178,
        23 => 151,
        26 => 132,
        29 => 116,
        32 => 102,
        36 => 90,
        39 => 80,
        42 => 71,
        45 => 64,
        48 => 57,
        51 => 51,
        54 => 45,
        58 => 40,
        61 => 35,
        64 => 31,
        67 => 27,
        70 => 23,
        73 => 19,
        76 => 15,
        81 => 11,
        84 => 7,
        _ => 3,
    }
}

impl Tile<'_> {
    /// Whether a neighbouring block used one of the smooth modes, which picks the stronger edge filters.
    fn smooth_neighbours(&self, b: &Block, plane: usize) -> bool {
        let smooth = |row: usize, col: usize| {
            let m = self.f.mi_at(row, col);
            let mode = if plane == 0 {
                m.y_mode
            } else if m.ref_frame[0] > INTRA {
                return false;
            } else {
                m.uv_mode
            };
            (SMOOTH_PRED..=SMOOTH_H_PRED).contains(&mode)
        };
        let mut any = false;
        if if plane == 0 { b.avail_u } else { b.avail_u_chroma } {
            let (mut row, mut col) = (b.row - 1, b.col);
            if plane > 0 {
                if self.f.sx == 1 && b.col & 1 == 0 {
                    col += 1;
                }
                if self.f.sy == 1 && b.row & 1 == 1 {
                    row -= 1;
                }
            }
            any |= smooth(row, col.min(self.f.mi_cols - 1));
        }
        if if plane == 0 { b.avail_l } else { b.avail_l_chroma } {
            let (mut row, mut col) = (b.row, b.col - 1);
            if plane > 0 {
                if self.f.sx == 1 && b.col & 1 == 1 {
                    col -= 1;
                }
                if self.f.sy == 1 && b.row & 1 == 0 {
                    row += 1;
                }
            }
            any |= smooth(row.min(self.f.mi_rows - 1), col);
        }
        any
    }

    #[allow(clippy::too_many_arguments)]
    pub fn predict_intra(
        &mut self,
        b: &Block,
        plane: usize,
        x: usize,
        y: usize,
        have_left: bool,
        have_above: bool,
        above_right: bool,
        below_left: bool,
        mode: u8,
        tx: usize,
    ) {
        let (w, h) = (TX_W[tx], TX_H[tx]);
        let (sx, sy) = if plane > 0 { (self.f.sx, self.f.sy) } else { (0, 0) };
        let max_x = ((self.f.mi_cols * 4) >> sx) - 1;
        let max_y = ((self.f.mi_rows * 4) >> sy) - 1;
        let depth = self.f.bit_depth;
        let max = (1i32 << depth) - 1;
        let base = 1i32 << (depth - 1);
        let p = &self.f.planes[plane];
        let sample = |x: usize, y: usize| i32::from(p.at(x, y));

        let mut above = Edge([0; 320]);
        let mut left = Edge([0; 320]);
        let limit_x = max_x.min(x + if above_right { 2 * w } else { w } - 1);
        let limit_y = max_y.min(y + if below_left { 2 * h } else { h } - 1);
        for i in 0..w + h {
            let value = if have_above {
                sample(limit_x.min(x + i), y - 1)
            } else if have_left {
                sample(x - 1, y)
            } else {
                base - 1
            };
            above.set(i as isize, value);
            let value = if have_left {
                sample(x - 1, limit_y.min(y + i))
            } else if have_above {
                sample(x, y - 1)
            } else {
                base + 1
            };
            left.set(i as isize, value);
        }
        let corner = match (have_above, have_left) {
            (true, true) => sample(x - 1, y - 1),
            (true, false) => sample(x, y - 1),
            (false, true) => sample(x - 1, y),
            _ => base,
        };
        above.set(-1, corner);
        left.set(-1, corner);

        let mut pred = [0u16; 64 * 64];
        let pred = &mut pred[..w * h];
        if let (0, Some(filter)) = (plane, b.filter_intra) {
            for i2 in 0..h / 2 {
                for j4 in 0..w / 4 {
                    let mut n = [0i32; 7];
                    for (i, v) in n.iter_mut().enumerate() {
                        *v = if i < 5 {
                            if i2 == 0 {
                                above.at((j4 * 4 + i) as isize - 1)
                            } else if j4 == 0 && i == 0 {
                                left.at(2 * i2 as isize - 1)
                            } else {
                                i32::from(pred[(2 * i2 - 1) * w + j4 * 4 + i - 1])
                            }
                        } else if j4 == 0 {
                            left.at((2 * i2 + i - 5) as isize)
                        } else {
                            i32::from(pred[(2 * i2 + i - 5) * w + j4 * 4 - 1])
                        };
                    }
                    #[allow(clippy::needless_range_loop)]
                    for k in 0..8 {
                        let sum: i32 = (0..7).map(|i| INTRA_FILTER_TAPS[filter as usize][k][i] * n[i]).sum();
                        let at = (2 * i2 + k / 4) * w + j4 * 4 + k % 4;
                        pred[at] = round2_signed(sum, 4).clamp(0, max) as u16;
                    }
                }
            }
        } else if is_directional(mode) {
            let angle = MODE_TO_ANGLE[mode as usize] + b.angle_delta[(plane > 0) as usize] * 3;
            let mut up_above = 0;
            let mut up_left = 0;
            if self.seq.intra_edge {
                let mut smooth = false;
                if angle != 90 && angle != 180 && angle > 90 && angle < 180 && w + h >= 24 {
                    let v = round2(left.at(0) * 5 + above.at(-1) * 6 + above.at(0) * 5, 4);
                    above.set(-1, v);
                    left.set(-1, v);
                }
                smooth |= self.smooth_neighbours(b, plane);
                if angle != 90 && angle != 180 {
                    if have_above {
                        let count = w.min(max_x + 1 - x) + if angle < 90 { h } else { 0 } + 1;
                        above.filter(count, filter_strength(w, h, smooth, angle - 90));
                    }
                    if have_left {
                        let count = h.min(max_y + 1 - y) + if angle > 180 { w } else { 0 } + 1;
                        left.filter(count, filter_strength(w, h, smooth, angle - 180));
                    }
                }
                if upsamples(w, h, smooth, angle - 90) {
                    above.upsample(w + if angle < 90 { h } else { 0 }, max);
                    up_above = 1;
                }
                if upsamples(w, h, smooth, angle - 180) {
                    left.upsample(h + if angle > 180 { w } else { 0 }, max);
                    up_left = 1;
                }
            }
            let dx = if angle < 90 {
                derivative(angle)
            } else if angle > 90 && angle < 180 {
                derivative(180 - angle)
            } else {
                0
            };
            let dy = if angle > 90 && angle < 180 {
                derivative(angle - 90)
            } else if angle > 180 {
                derivative(270 - angle)
            } else {
                0
            };
            let blend = |e: &Edge, at: i32, shift: i32| {
                round2(e.at(at as isize) * (32 - shift) + e.at(at as isize + 1) * shift, 5)
            };
            for i in 0..h as i32 {
                for j in 0..w as i32 {
                    let value = if angle == 90 {
                        above.at(j as isize)
                    } else if angle == 180 {
                        left.at(i as isize)
                    } else if angle < 90 {
                        let index = (i + 1) * dx;
                        let at = (index >> (6 - up_above)) + (j << up_above);
                        let last = ((w + h - 1) << up_above) as i32;
                        if at < last {
                            blend(&above, at, ((index << up_above) >> 1) & 31)
                        } else {
                            above.at(last as isize)
                        }
                    } else if angle < 180 {
                        let index = (j << 6) - (i + 1) * dx;
                        let at = index >> (6 - up_above);
                        if at >= -(1 << up_above) {
                            blend(&above, at, ((index << up_above) >> 1) & 31)
                        } else {
                            let index = (i << 6) - (j + 1) * dy;
                            blend(&left, index >> (6 - up_left), ((index << up_left) >> 1) & 31)
                        }
                    } else {
                        let index = (j + 1) * dy;
                        let at = (index >> (6 - up_left)) + (i << up_left);
                        let last = ((w + h - 1) << up_left) as i32;
                        if at < last {
                            blend(&left, at, ((index << up_left) >> 1) & 31)
                        } else {
                            left.at(last as isize)
                        }
                    };
                    pred[i as usize * w + j as usize] = value as u16;
                }
            }
        } else {
            let weights_x = &SM_WEIGHTS[w..2 * w];
            let weights_y = &SM_WEIGHTS[h..2 * h];
            let sum_above: i32 = (0..w as isize).map(|i| above.at(i)).sum();
            let sum_left: i32 = (0..h as isize).map(|i| left.at(i)).sum();
            let dc = match (have_above, have_left) {
                (true, true) => (sum_above + sum_left + ((w + h) >> 1) as i32) / (w + h) as i32,
                (true, false) => round2(sum_above, w.trailing_zeros()),
                (false, true) => round2(sum_left, h.trailing_zeros()),
                _ => base,
            };
            for i in 0..h {
                for j in 0..w {
                    let (top, side) = (above.at(j as isize), left.at(i as isize));
                    let (wx, wy) = (i32::from(weights_x[j]), i32::from(weights_y[i]));
                    let bottom = left.at(h as isize - 1);
                    let right = above.at(w as isize - 1);
                    let value = match mode {
                        SMOOTH_PRED => round2(wy * top + (256 - wy) * bottom + wx * side + (256 - wx) * right, 9),
                        SMOOTH_V_PRED => round2(wy * top + (256 - wy) * bottom, 8),
                        SMOOTH_H_PRED => round2(wx * side + (256 - wx) * right, 8),
                        PAETH_PRED => {
                            let corner = above.at(-1);
                            let estimate = top + side - corner;
                            let (l, t, c) =
                                ((estimate - side).abs(), (estimate - top).abs(), (estimate - corner).abs());
                            if l <= t && l <= c {
                                side
                            } else if t <= c {
                                top
                            } else {
                                corner
                            }
                        }
                        _ => dc,
                    };
                    pred[i * w + j] = value as u16;
                }
            }
        }
        self.write_block(plane, x, y, w, h, pred);
    }

    pub fn write_block(&mut self, plane: usize, x: usize, y: usize, w: usize, h: usize, pred: &[u16]) {
        let p = &mut self.f.planes[plane];
        let n = w.min(p.stride.saturating_sub(x));
        for i in 0..h.min(p.rows.saturating_sub(y)) {
            let from = (y + i) * p.stride + x;
            p.data[from..from + n].copy_from_slice(&pred[i * w..i * w + n]);
        }
    }

    pub fn predict_cfl(&mut self, b: &Block, plane: usize, start_x: usize, start_y: usize, tx: usize) {
        let (w, h) = (TX_W[tx], TX_H[tx]);
        let (sx, sy) = (self.f.sx, self.f.sy);
        let alpha = b.cfl_alpha[plane - 1];
        let mut luma = [0i32; 32 * 32];
        let mut sum = 0i32;
        let p = &self.f.planes[0];
        for i in 0..h {
            let y = ((start_y + i) << sy).min(b.max_luma_h - (1 << sy));
            for j in 0..w {
                let x = ((start_x + j) << sx).min(b.max_luma_w - (1 << sx));
                let mut t = 0;
                for dy in 0..=sy {
                    for dx in 0..=sx {
                        t += i32::from(p.at(x + dx, y + dy));
                    }
                }
                let v = t << (3 - sx - sy);
                luma[i * w + j] = v;
                sum += v;
            }
        }
        let average = round2(sum, w.trailing_zeros() + h.trailing_zeros());
        let max = (1i32 << self.f.bit_depth) - 1;
        let p = &mut self.f.planes[plane];
        for i in 0..h {
            let from = (start_y + i) * p.stride + start_x;
            for (j, pixel) in p.data[from..from + w].iter_mut().enumerate() {
                let scaled = round2_signed(alpha * (luma[i * w + j] - average), 6);
                *pixel = (i32::from(*pixel) + scaled).clamp(0, max) as u16;
            }
        }
    }

    #[allow(clippy::too_many_arguments)]
    pub fn predict_palette(
        &mut self,
        b: &Block,
        plane: usize,
        start_x: usize,
        start_y: usize,
        x: usize,
        y: usize,
        tx: usize,
    ) {
        let (w, h) = (TX_W[tx], TX_H[tx]);
        let colors = match plane {
            0 => b.mi.palette[0],
            1 => b.mi.palette[1],
            _ => b.v_palette,
        };
        let map = &self.color_map[(plane > 0) as usize];
        let mut pred = [0u16; 64 * 64];
        for i in 0..h {
            for j in 0..w {
                pred[i * w + j] = colors[map[(y * 4 + i).min(63) * 64 + (x * 4 + j).min(63)] as usize & 7];
            }
        }
        self.write_block(plane, start_x, start_y, w, h, &pred[..w * h]);
    }
}
