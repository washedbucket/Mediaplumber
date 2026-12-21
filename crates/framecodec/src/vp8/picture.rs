//! Frame storage in macroblock-aligned size. Each plane has one border row above (127), one border column left (129, the corner above it 127) and seven spare columns right.
//!
//! - `Plane::at(x, y)`: index of a pixel.
//! - `Plane::cropped`: tightly packed copy of the visible area.
//! - `Picture`: Y, U and V planes.

const LEFT: usize = 1;
const RIGHT: usize = 7;

pub struct Plane {
    pub data: Vec<u8>,
    pub stride: usize,
    pub width: usize,
    pub height: usize,
}

impl Plane {
    fn new(width: usize, height: usize) -> Self {
        let stride = width + LEFT + RIGHT;
        let mut data = vec![0; stride * (height + 1)];
        data[..stride].fill(127);
        for row in data.chunks_exact_mut(stride).skip(1) {
            row[0] = 129;
        }
        Plane { data, stride, width, height }
    }

    pub fn at(&self, x: usize, y: usize) -> usize {
        (y + 1) * self.stride + x + LEFT
    }

    pub fn cropped(&self, width: usize, height: usize) -> Vec<u8> {
        let mut out = Vec::with_capacity(width * height);
        for y in 0..height {
            out.extend_from_slice(&self.data[self.at(0, y)..][..width]);
        }
        out
    }
}

pub struct Picture {
    pub planes: [Plane; 3],
}

impl Picture {
    pub fn new(columns: usize, rows: usize) -> Self {
        Picture {
            planes: [
                Plane::new(columns * 16, rows * 16),
                Plane::new(columns * 8, rows * 8),
                Plane::new(columns * 8, rows * 8),
            ],
        }
    }
}
