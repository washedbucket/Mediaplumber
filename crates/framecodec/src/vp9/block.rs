//! `decode_tile` walks the superblocks of a tile, splits them into blocks, predicts, reads the coefficient tokens and adds the inverse transform. Inter blocks are predicted whole before their residue; intra blocks one transform block at a time.

use super::bits::Bool;
use super::data::*;
use super::modes::read_block;
use super::predict::{Edges, predict_inter, predict_intra};
use super::state::*;
use super::{itx, scan_for};

pub fn decode_tile(f: &mut Frame, b: &mut Bool, row_start: usize, row_end: usize) {
    for row in (row_start..row_end).step_by(8) {
        f.left_nonzero = [[0; 16]; 3];
        f.left_partition = [0; 8];
        f.left_predicted = [0; 8];
        for col in (f.tile_start..f.tile_end).step_by(8) {
            partition(f, b, row, col, 3);
        }
    }
}

fn partition(f: &mut Frame, b: &mut Bool, row: usize, col: usize, level: usize) {
    if row >= f.mi_rows || col >= f.mi_cols {
        return;
    }
    let size = 3 + 3 * level;
    let half = (1 << level) >> 1;
    let above = (f.above_partition[col] >> level) & 1;
    let left = (f.left_partition[row & 7] >> level) & 1;
    let context = level * 4 + usize::from(left) * 2 + usize::from(above);
    let intra = f.h.is_intra_only();
    let probabilities = if intra { KF_PARTITION_PROBS[context] } else { f.probs.partition[context] };
    let has_rows = row + half < f.mi_rows;
    let has_cols = col + half < f.mi_cols;
    let kind = if has_rows && has_cols {
        b.tree(&PARTITION_TREE, &probabilities)
    } else if has_cols {
        if b.read(probabilities[1]) { 3 } else { 1 }
    } else if has_rows {
        if b.read(probabilities[2]) { 3 } else { 2 }
    } else {
        3
    };
    if !intra {
        f.counts.partition[context][kind] += 1;
    }
    let sub = SUBSIZE_LOOKUP[kind][size] as usize;
    if level == 0 {
        block(f, b, row, col, sub);
    } else if kind == 3 {
        for (y, x) in [(0, 0), (0, half), (half, 0), (half, half)] {
            partition(f, b, row + y, col + x, level - 1);
        }
    } else {
        block(f, b, row, col, sub);
        if kind == 1 && has_rows {
            block(f, b, row + half, col, sub);
        } else if kind == 2 && has_cols {
            block(f, b, row, col + half, sub);
        }
    }
    if level == 0 || kind != 3 {
        let [above, left] = PARTITION_CONTEXT_LOOKUP[sub];
        let count = 1 << level;
        for x in col..(col + count).min(f.above_partition.len()) {
            f.above_partition[x] = above;
        }
        for y in (row & 7)..((row & 7) + count).min(8) {
            f.left_partition[y] = left;
        }
    }
}

struct Area {
    wide: usize,
    high: usize,
    max_wide: usize,
    max_high: usize,
    x: usize,
    y: usize,
    tx: usize,
}

fn area(f: &Frame, info: &Info, row: usize, col: usize, plane: usize) -> Area {
    let size = usize::from(info.size).max(3);
    let ss_x = usize::from(plane > 0 && f.h.subsampling_x);
    let ss_y = usize::from(plane > 0 && f.h.subsampling_y);
    let wide = WIDE[size] >> ss_x;
    let high = HIGH[size] >> ss_y;
    let over_x = ((f.mi_cols as isize - (WIDE[size] / 2) as isize - col as isize) * 2).min(0) >> ss_x;
    let over_y = ((f.mi_rows as isize - (HIGH[size] / 2) as isize - row as isize) * 2).min(0) >> ss_y;
    let tx = if plane == 0 {
        usize::from(info.tx)
    } else {
        usize::from(UV_TXSIZE_LOOKUP[usize::from(info.size)][usize::from(info.tx)][ss_x][ss_y])
    };
    Area {
        wide,
        high,
        max_wide: (wide as isize + over_x) as usize,
        max_high: (high as isize + over_y) as usize,
        x: (col * 2) >> ss_x,
        y: (row * 2) >> ss_y,
        tx,
    }
}

fn block(f: &mut Frame, b: &mut Bool, row: usize, col: usize, size: usize) {
    let info = read_block(f, b, row, col, size);
    let inter = info.inter();
    if inter {
        predict_inter(f, &info, row, col);
    }
    if info.skip {
        for plane in 0..3 {
            let a = area(f, &info, row, col, plane);
            let end = (a.x + a.wide).min(f.above_nonzero[plane].len());
            f.above_nonzero[plane][a.x..end].fill(0);
            let start = a.y & 15;
            f.left_nonzero[plane][start..(start + a.high).min(16)].fill(0);
        }
        if inter {
            return;
        }
    }
    let mut total = 0;
    let mut coefficients = [0i32; 1024];
    for plane in 0..3 {
        let a = area(f, &info, row, col, plane);
        let step = 1 << a.tx;
        for y in (0..a.max_high).step_by(step) {
            for x in (0..a.max_wide).step_by(step) {
                let mode = if plane > 0 {
                    info.uv_mode
                } else if info.size < 3 {
                    info.sub_modes[y * 2 + x]
                } else {
                    info.mode
                };
                if !inter {
                    let edges = Edges {
                        above: y > 0 || row > 0,
                        left: x > 0
                            || ((col * 2) >> usize::from(plane > 0 && f.h.subsampling_x)) + x
                                > ((f.tile_start * 2) >> usize::from(plane > 0 && f.h.subsampling_x)),
                        right: x + step < a.wide,
                    };
                    predict_intra(f, plane, (a.x + x) * 4, (a.y + y) * 4, a.tx, mode, edges);
                }
                if info.skip {
                    continue;
                }
                let kind = if a.tx == 3 || plane > 0 || inter || f.h.quant.lossless() {
                    0
                } else {
                    TX_TYPE[usize::from(mode)]
                };
                let eob = tokens(f, b, &info, plane, &a, x, y, kind, &mut coefficients);
                if eob > 0 {
                    total += eob;
                    let p = &mut f.picture.planes[plane];
                    let at = (a.y + y) * 4 * p.stride + (a.x + x) * 4;
                    itx::add(
                        &mut coefficients,
                        &mut p.data[at..],
                        p.stride,
                        a.tx,
                        kind,
                        f.h.quant.lossless(),
                        f.picture.bit_depth,
                    );
                }
            }
        }
    }
    if inter && !info.skip && total == 0 && info.size >= 3 {
        for y in 0..(HIGH[size] / 2).min(f.mi_rows - row) {
            for x in 0..(WIDE[size] / 2).min(f.mi_cols - col) {
                f.info[(row + y) * f.mi_cols + col + x].no_residue = true;
            }
        }
    }
}

const TX_TYPE: [usize; 10] = [0, 1, 2, 0, 3, 1, 2, 2, 1, 3];

const CATEGORY: [(i32, &[u8]); 5] =
    [(5, &CAT1_PROB), (7, &CAT2_PROB), (11, &CAT3_PROB), (19, &CAT4_PROB), (35, &CAT5_PROB)];

fn extra(b: &mut Bool, probabilities: &[u8]) -> i32 {
    probabilities.iter().fold(0, |v, &p| v << 1 | i32::from(b.read(p)))
}

#[allow(clippy::too_many_arguments)]
fn tokens(
    f: &mut Frame,
    b: &mut Bool,
    info: &Info,
    plane: usize,
    a: &Area,
    x: usize,
    y: usize,
    kind: usize,
    out: &mut [i32; 1024],
) -> usize {
    let tx = a.tx;
    let step = 1usize << tx;
    let (column, line) = (a.x + x, (a.y + y) & 15);
    let above =
        f.above_nonzero[plane][column..(column + step).min(f.above_nonzero[plane].len())].iter().any(|&v| v != 0);
    let left = f.left_nonzero[plane][line..(line + step).min(16)].iter().any(|&v| v != 0);
    let mut context = usize::from(above) + usize::from(left);
    let (scan, neighbours) = scan_for(tx, kind);
    let chroma = usize::from(plane > 0);
    let inter = usize::from(info.inter());
    let limit = 16 << (2 * tx);
    let dequant = f.dequant[usize::from(info.segment)][chroma];
    let shift = u32::from(tx == 3);
    let cat6: &[u8] = &CAT6_PROB_HIGH12[18 - (usize::from(f.picture.bit_depth) + 6)..];
    let probabilities = &f.probs.coef[tx][chroma][inter];
    let counts = &mut f.counts.coef[tx][chroma][inter];
    let checked = &mut f.counts.eob_branch[tx][chroma][inter];
    let mut cache = [0u8; 1024];
    let mut c = 0;
    let band_of = |c: usize| usize::from(if tx == 0 { COEFBAND_TRANS_4X4[c] } else { COEFBAND_TRANS_8X8PLUS[c] });
    'block: while c < limit {
        let mut band = band_of(c);
        let mut p = probabilities[band][context];
        checked[band][context] += 1;
        if !b.read(p[0]) {
            counts[band][context][3] += 1;
            break;
        }
        while !b.read(p[1]) {
            counts[band][context][0] += 1;
            cache[scan[c] as usize] = 0;
            c += 1;
            if c >= limit {
                break 'block;
            }
            context = (1
                + usize::from(cache[neighbours[2 * c] as usize])
                + usize::from(cache[neighbours[2 * c + 1] as usize]))
                >> 1;
            band = band_of(c);
            p = probabilities[band][context];
        }
        let (value, class) = if !b.read(p[2]) {
            counts[band][context][1] += 1;
            (1, 1)
        } else {
            counts[band][context][2] += 1;
            let q = &PARETO8_FULL[usize::from(p[2]) - 1];
            if !b.read(q[0]) {
                if !b.read(q[1]) { (2, 2) } else { (3 + i32::from(b.read(q[2])), 3) }
            } else if !b.read(q[3]) {
                let (base, bits) = CATEGORY[usize::from(b.read(q[4]))];
                (base + extra(b, bits), 4)
            } else if !b.read(q[5]) {
                let (base, bits) = CATEGORY[2 + usize::from(b.read(q[6]))];
                (base + extra(b, bits), 5)
            } else if !b.read(q[7]) {
                let (base, bits) = CATEGORY[4];
                (base + extra(b, bits), 5)
            } else {
                (67 + extra(b, cat6), 5)
            }
        };
        let position = scan[c] as usize;
        cache[position] = class;
        let magnitude = ((i64::from(value) * i64::from(dequant[usize::from(c > 0)])) >> shift) as i32;
        out[position] = if b.read(128) { -magnitude } else { magnitude };
        c += 1;
        if c < limit {
            context = (1
                + usize::from(cache[neighbours[2 * c] as usize])
                + usize::from(cache[neighbours[2 * c + 1] as usize]))
                >> 1;
        }
    }
    let nonzero = u8::from(c > 0);
    let width = f.above_nonzero[plane].len();
    let over_above = (a.max_wide < a.wide).then_some(a.max_wide);
    for i in 0..step {
        if column + i < width {
            f.above_nonzero[plane][column + i] = if over_above.is_some_and(|m| x + i >= m) { 0 } else { nonzero };
        }
        if line + i < 16 {
            f.left_nonzero[plane][line + i] = if a.max_high < a.high && y + i >= a.max_high { 0 } else { nonzero };
        }
    }
    c
}
