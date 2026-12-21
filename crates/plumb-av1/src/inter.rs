//! The parts of inter frames: the motion vector candidate list, motion vector coding and whole-pixel motion compensation.
//!
//! - `BlockInfo`: what is remembered about each 4x4 position for the blocks that come after it.
//! - `candidates`: the specification's motion vector prediction process for a single reference without temporal
//!   candidates. It scans the row above, the column to the left, the corners and two rows and columns further out,
//!   weights each vector, and derives the context for the "new vector" flag.
//! - `VectorCdfs`: the adaptive probabilities of vector differences and how a difference is written.
//! - `predict`: copies a block from the reference at a whole-pixel offset, repeating the edge pixels outside it.

use crate::ec::Writer;

const CATEGORY_LEVEL: u32 = 640;

pub type Vector = (i32, i32);

#[derive(Clone, Copy, Default)]
pub struct BlockInfo {
    pub width: u8,
    pub height: u8,
    pub skip: bool,
    pub mode: u8,
    pub new_vector: bool,
    pub vector: Vector,
}

#[derive(Clone, Copy)]
pub struct Candidate {
    pub vector: Vector,
    pub weight: u32,
}

pub struct Candidates {
    pub stack: Vec<Candidate>,
    pub new_context: usize,
}

impl Candidates {
    pub fn predicted(&self) -> Vector {
        self.stack.first().map_or((0, 0), |c| c.vector)
    }

    pub fn drl_context(&self) -> usize {
        match (self.stack[0].weight >= CATEGORY_LEVEL, self.stack[1].weight >= CATEGORY_LEVEL) {
            (true, true) => 0,
            (true, false) => 1,
            _ => 2,
        }
    }
}

struct Search<'a> {
    info: &'a [BlockInfo],
    cols: usize,
    rows: usize,
    stack: Vec<Candidate>,
    new_matches: usize,
}

impl Search<'_> {
    fn add(&mut self, row: usize, col: usize, weight: u32, count_new: bool) {
        let block = self.info[row * self.cols + col];
        if count_new && block.new_vector {
            self.new_matches += 1;
        }
        if let Some(found) = self.stack.iter_mut().find(|c| c.vector == block.vector) {
            found.weight += weight;
        } else if self.stack.len() < 8 {
            self.stack.push(Candidate { vector: block.vector, weight });
        }
    }

    fn line(
        &mut self,
        along_row: bool,
        at: (usize, usize),
        size: usize,
        offset: usize,
        limit: usize,
        count_new: bool,
    ) -> (bool, usize) {
        let (row, col) = at;
        let room = if along_row { self.cols - col } else { self.rows - row };
        let end = size.min(room).min(16);
        let skew = usize::from(offset > 1);
        let mut processed = 0;
        let mut found = false;
        let mut i = 0;
        while i < end {
            let (r, c) = if along_row { (row - offset, col + skew + i) } else { (row + skew + i, col - offset) };
            let block = self.info[r * self.cols + c];
            let (length, depth) = if along_row { (block.width, block.height) } else { (block.height, block.width) };
            let mut length_used = size.min(usize::from(length));
            if size >= 16 {
                length_used = length_used.max(4);
            } else if offset > 1 {
                length_used = length_used.max(2);
            }
            let mut weight = 2;
            if size >= 2 && size <= usize::from(length) {
                let reach = (limit + 1 - offset).min(usize::from(depth));
                weight = weight.max(reach);
                processed = reach + offset - 1;
            }
            self.add(r, c, (length_used * weight) as u32, count_new);
            found = true;
            i += length_used;
        }
        (found, processed)
    }
}

fn top_right_decoded(row: usize, col: usize, size: usize) -> bool {
    let (mask_row, mask_col) = (row & 15, col & 15);
    let mut level = size;
    let mut available = !(mask_row & level != 0 && mask_col & level != 0);
    while level < 16 && mask_col & level != 0 {
        if mask_col & (2 * level) != 0 && mask_row & (2 * level) != 0 {
            available = false;
            break;
        }
        level <<= 1;
    }
    available
}

pub fn candidates(info: &[BlockInfo], cols: usize, rows: usize, row: usize, col: usize, size: usize) -> Candidates {
    let mut search = Search { info, cols, rows, stack: Vec::new(), new_matches: 0 };
    let row_limit = row.min(6);
    let col_limit = col.min(6);
    let (mut row_found, mut rows_done, mut col_found, mut cols_done) = (false, 0, false, 0);
    if row_limit >= 1 {
        (row_found, rows_done) = search.line(true, (row, col), size, 1, row_limit, true);
    }
    if col_limit >= 1 {
        (col_found, cols_done) = search.line(false, (row, col), size, 1, col_limit, true);
    }
    if size <= 16 && row > 0 && col + size < cols && top_right_decoded(row, col, size) {
        search.add(row - 1, col + size, 4, true);
        row_found = true;
    }
    let nearest = usize::from(row_found) + usize::from(col_found);
    let near_count = search.stack.len();
    let new_matches = search.new_matches;
    search.stack.iter_mut().for_each(|c| c.weight += CATEGORY_LEVEL);
    if row > 0 && col > 0 {
        search.add(row - 1, col - 1, 4, false);
        row_found = true;
    }
    for offset in [3, 5] {
        if offset <= row_limit && offset > rows_done {
            let (found, done) = search.line(true, (row, col), size, offset, row_limit, false);
            row_found |= found;
            if done > 0 {
                rows_done = done;
            }
        }
        if offset <= col_limit && offset > cols_done {
            let (found, done) = search.line(false, (row, col), size, offset, col_limit, false);
            col_found |= found;
            if done > 0 {
                cols_done = done;
            }
        }
    }
    let total = usize::from(row_found) + usize::from(col_found);
    let new_context = match nearest {
        0 => total.min(1),
        1 => 3 - new_matches.min(1),
        _ => 5 - new_matches.min(1),
    };
    let mut stack = search.stack;
    let (near, far) = stack.split_at_mut(near_count);
    near.sort_by_key(|a| std::cmp::Reverse(a.weight));
    far.sort_by_key(|a| std::cmp::Reverse(a.weight));
    let low = |v: i32, at: usize, extent: usize| {
        let border = 128 + (size * 32) as i32;
        v.clamp(-((at * 32) as i32) - border, (extent as i32 - size as i32 - at as i32) * 32 + border)
    };
    for c in &mut stack {
        c.vector = (low(c.vector.0, row, rows), low(c.vector.1, col, cols));
    }
    Candidates { stack, new_context }
}

#[derive(Clone)]
pub struct ComponentCdfs {
    sign: [u16; 2],
    classes: [u16; 11],
    class0: [u16; 2],
    bits: [[u16; 2]; 10],
    class0_fraction: [[u16; 4]; 2],
    fraction: [u16; 4],
}

#[derive(Clone)]
pub struct VectorCdfs {
    joint: [u16; 4],
    components: [ComponentCdfs; 2],
}

fn inverted<const N: usize>(values: &[u16]) -> [u16; N] {
    let mut out = [0; N];
    for (slot, &v) in out.iter_mut().zip(values) {
        *slot = 32768 - v;
    }
    out
}

impl VectorCdfs {
    pub fn new() -> Self {
        let component = ComponentCdfs {
            sign: inverted(&[16384]),
            classes: inverted(&[28672, 30976, 31858, 32320, 32551, 32656, 32740, 32757, 32762, 32767]),
            class0: inverted(&[27648]),
            bits: [17408, 17920, 18944, 20480, 22528, 24576, 28672, 29952, 29952, 30720].map(|p| inverted(&[p])),
            class0_fraction: [inverted(&[16384, 24576, 26624]), inverted(&[12288, 21248, 24128])],
            fraction: inverted(&[8192, 17408, 21248]),
        };
        Self { joint: inverted(&[4096, 11264, 19328]), components: [component.clone(), component] }
    }

    pub fn write(&mut self, writer: &mut Writer, difference: Vector) {
        let joint = usize::from(difference.0 != 0) * 2 + usize::from(difference.1 != 0);
        writer.symbol(joint, &mut self.joint);
        for (cdfs, value) in self.components.iter_mut().zip([difference.0, difference.1]) {
            if value == 0 {
                continue;
            }
            writer.symbol(usize::from(value < 0), &mut cdfs.sign);
            let magnitude = value.unsigned_abs() - 1;
            let class = if magnitude < 16 { 0 } else { (31 - (magnitude >> 3).leading_zeros()) as usize };
            writer.symbol(class, &mut cdfs.classes);
            let offset = magnitude - if class == 0 { 0 } else { 8 << class };
            let whole = offset >> 3;
            if class == 0 {
                writer.symbol(whole as usize, &mut cdfs.class0);
            } else {
                for (i, cdf) in cdfs.bits.iter_mut().take(class).enumerate() {
                    writer.symbol(((whole >> i) & 1) as usize, cdf);
                }
            }
            let fraction = ((offset >> 1) & 3) as usize;
            if class == 0 {
                writer.symbol(fraction, &mut cdfs.class0_fraction[whole as usize]);
            } else {
                writer.symbol(fraction, &mut cdfs.fraction);
            }
        }
    }
}

pub fn predict(
    reference: &[u8],
    width: usize,
    height: usize,
    at: (usize, usize),
    size: (usize, usize),
    shift: (isize, isize),
    out: &mut [u8],
) {
    for i in 0..size.1 {
        let y = ((at.1 + i) as isize + shift.1).clamp(0, height as isize - 1) as usize;
        let row = &reference[y * width..][..width];
        for j in 0..size.0 {
            let x = ((at.0 + j) as isize + shift.0).clamp(0, width as isize - 1) as usize;
            out[i * size.0 + j] = row[x];
        }
    }
}
