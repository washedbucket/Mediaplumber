//! Intra prediction: the edge pixels above and to the left of a block with the specification's substitutes when a side
//! is missing, and the DC, vertical, horizontal, smooth and Paeth predictors.

use crate::tables::SM_WEIGHTS;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Mode {
    Dc,
    Vertical,
    Horizontal,
    Smooth,
    SmoothVertical,
    SmoothHorizontal,
    Paeth,
}

impl Mode {
    pub fn symbol(self) -> usize {
        match self {
            Mode::Dc => 0,
            Mode::Vertical => 1,
            Mode::Horizontal => 2,
            Mode::Smooth => 9,
            Mode::SmoothVertical => 10,
            Mode::SmoothHorizontal => 11,
            Mode::Paeth => 12,
        }
    }
}

pub struct Edges {
    pub above: [u8; 64],
    pub left: [u8; 64],
    pub top_left: u8,
    pub have_above: bool,
    pub have_left: bool,
}

impl Edges {
    pub fn read(plane: &[u8], stride: usize, at: (usize, usize), size: (usize, usize), limit: (usize, usize)) -> Self {
        let ((x, y), (width, height)) = (at, size);
        let (have_above, have_left) = (y > 0, x > 0);
        let mut above = [127u8; 64];
        let mut left = [129u8; 64];
        for i in 0..width {
            above[i] = if have_above {
                plane[(y - 1) * stride + (x + i).min(limit.0 - 1)]
            } else if have_left {
                plane[y * stride + x - 1]
            } else {
                127
            };
        }
        for i in 0..height {
            left[i] = if have_left {
                plane[(y + i).min(limit.1 - 1) * stride + x - 1]
            } else if have_above {
                plane[(y - 1) * stride + x]
            } else {
                129
            };
        }
        let top_left = match (have_above, have_left) {
            (true, true) => plane[(y - 1) * stride + x - 1],
            (true, false) => plane[(y - 1) * stride + x],
            (false, true) => plane[y * stride + x - 1],
            (false, false) => 128,
        };
        Self { above, left, top_left, have_above, have_left }
    }
}

pub fn predict(mode: Mode, e: &Edges, width: usize, height: usize, out: &mut [u8]) {
    let top = &e.above[..width];
    let side = &e.left[..height];
    let sum = |v: &[u8]| v.iter().map(|&p| u32::from(p)).sum::<u32>();
    let dc = match (e.have_above, e.have_left) {
        (true, true) => (sum(top) + sum(side) + ((width + height) as u32 >> 1)) / (width + height) as u32,
        (true, false) => (sum(top) + (width as u32 >> 1)) / width as u32,
        (false, true) => (sum(side) + (height as u32 >> 1)) / height as u32,
        (false, false) => 128,
    } as u8;
    let wx = &SM_WEIGHTS[width..2 * width];
    let wy = &SM_WEIGHTS[height..2 * height];
    let (bottom, right) = (u32::from(side[height - 1]), u32::from(top[width - 1]));
    for i in 0..height {
        for j in 0..width {
            let (a, l) = (u32::from(top[j]), u32::from(side[i]));
            let (vw, hw) = (u32::from(wy[i]), u32::from(wx[j]));
            let vertical = vw * a + (256 - vw) * bottom;
            let horizontal = hw * l + (256 - hw) * right;
            out[i * width + j] = match mode {
                Mode::Dc => dc,
                Mode::Vertical => top[j],
                Mode::Horizontal => side[i],
                Mode::Smooth => ((vertical + horizontal + 256) >> 9) as u8,
                Mode::SmoothVertical => ((vertical + 128) >> 8) as u8,
                Mode::SmoothHorizontal => ((horizontal + 128) >> 8) as u8,
                Mode::Paeth => paeth(side[i], top[j], e.top_left),
            };
        }
    }
}

fn paeth(left: u8, top: u8, corner: u8) -> u8 {
    let base = i32::from(top) + i32::from(left) - i32::from(corner);
    let (dl, dt, dc) =
        ((base - i32::from(left)).abs(), (base - i32::from(top)).abs(), (base - i32::from(corner)).abs());
    if dl <= dt && dl <= dc {
        left
    } else if dt <= dc {
        top
    } else {
        corner
    }
}
