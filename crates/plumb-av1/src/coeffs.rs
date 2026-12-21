//! The contexts of coefficient coding for two-dimensional transforms: the end-of-block coefficient, the base level and
//! the extra ranges, each from the already coded neighbours to the right and below.

fn magnitude(levels: &[u32], width: usize, height: usize, pos: usize, offsets: &[(usize, usize)], cap: u32) -> u32 {
    let (row, col) = (pos / width, pos % width);
    offsets
        .iter()
        .filter(|(dr, dc)| row + dr < height && col + dc < width)
        .map(|(dr, dc)| levels[(row + dr) * width + col + dc].min(cap))
        .sum()
}

pub fn base_eob_context(scan_index: usize, width: usize, height: usize) -> usize {
    let area = width * height;
    match scan_index {
        0 => 0,
        i if i <= area / 8 => 1,
        i if i <= area / 4 => 2,
        _ => 3,
    }
}

pub fn base_context(levels: &[u32], width: usize, height: usize, pos: usize) -> usize {
    let mag = magnitude(levels, width, height, pos, &[(0, 1), (1, 0), (1, 1), (0, 2), (2, 0)], 3);
    let ctx = ((mag + 1) >> 1).min(4) as usize;
    let (row, col) = (pos / width, pos % width);
    if pos == 0 {
        return 0;
    }
    let (r, c) = (row.min(4), col.min(4));
    let offset = if width == height {
        match r + c {
            0 => 0,
            1 => 1,
            2 | 3 => 6,
            _ => 21,
        }
    } else if width < height {
        match (r, c) {
            (0 | 1, 0) => [0, 11][r],
            (0 | 1, _) => 11,
            (2, 0 | 1) => 6,
            (3, 0) => 6,
            _ => 21,
        }
    } else {
        match (r, c) {
            (0, 0) => 0,
            (_, 0 | 1) => 16,
            (0, 2 | 3) => 6,
            (1, 2) => 6,
            _ => 21,
        }
    };
    ctx + offset
}

pub fn br_context(levels: &[u32], width: usize, height: usize, pos: usize) -> usize {
    let mag = magnitude(levels, width, height, pos, &[(0, 1), (1, 0), (1, 1)], 15);
    let mag = ((mag + 1) >> 1).min(6) as usize;
    let (row, col) = (pos / width, pos % width);
    if pos == 0 {
        mag
    } else if row < 2 && col < 2 {
        mag + 7
    } else {
        mag + 14
    }
}
