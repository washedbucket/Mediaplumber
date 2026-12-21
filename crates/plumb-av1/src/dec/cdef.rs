//! The constrained directional enhancement filter (specification 7.15).

use super::frame::{FrameData, Plane};
use super::headers::Frame;

/// Row and column offsets of the two taps along each of the eight directions.
const DIRECTIONS: [[[isize; 2]; 2]; 8] = [
    [[-1, 1], [-2, 2]],
    [[0, 1], [-1, 2]],
    [[0, 1], [0, 2]],
    [[0, 1], [1, 2]],
    [[1, 1], [2, 2]],
    [[1, 0], [2, 1]],
    [[1, 0], [2, 0]],
    [[1, 0], [2, -1]],
];

/// The dominant edge direction of an 8x8 luma block and how much stronger it is than the one across it.
fn direction(p: &Plane, x0: usize, y0: usize, shift: u32) -> (usize, i32) {
    const DIVIDE: [i64; 9] = [0, 840, 420, 280, 210, 168, 140, 120, 105];
    let mut partial = [[0i64; 15]; 8];
    for i in 0..8 {
        for j in 0..8 {
            let x = i64::from(p.at(x0 + j, y0 + i) >> shift) - 128;
            partial[0][i + j] += x;
            partial[1][i + j / 2] += x;
            partial[2][i] += x;
            partial[3][3 + i - j / 2] += x;
            partial[4][7 + i - j] += x;
            partial[5][3 - i / 2 + j] += x;
            partial[6][j] += x;
            partial[7][i / 2 + j] += x;
        }
    }
    let square = |v: i64| v * v;
    let mut cost = [0i64; 8];
    #[allow(clippy::needless_range_loop)]
    for i in 0..8 {
        cost[2] += square(partial[2][i]);
        cost[6] += square(partial[6][i]);
    }
    cost[2] *= DIVIDE[8];
    cost[6] *= DIVIDE[8];
    for k in [0, 4] {
        for i in 0..7 {
            cost[k] += (square(partial[k][i]) + square(partial[k][14 - i])) * DIVIDE[i + 1];
        }
        cost[k] += square(partial[k][7]) * DIVIDE[8];
    }
    for k in [1, 3, 5, 7] {
        for j in 0..5 {
            cost[k] += square(partial[k][3 + j]);
        }
        cost[k] *= DIVIDE[8];
        for j in 0..3 {
            cost[k] += (square(partial[k][j]) + square(partial[k][10 - j])) * DIVIDE[2 * j + 2];
        }
    }
    let mut best = 0;
    for i in 1..8 {
        if cost[i] > cost[best] {
            best = i;
        }
    }
    (best, ((cost[best] - cost[(best + 4) & 7]) >> 10) as i32)
}

/// Limits a neighbour's difference so that strong edges are left alone.
fn constrain(difference: i32, threshold: i32, damping: u32) -> i32 {
    if threshold == 0 {
        return 0;
    }
    let adjust = damping.saturating_sub(31 - threshold.leading_zeros());
    let magnitude = difference.abs();
    let value = magnitude.min((threshold - (magnitude >> adjust)).max(0));
    value * difference.signum()
}

struct Area {
    x: usize,
    y: usize,
    w: usize,
    h: usize,
    /// The part of the plane inside the frame's mode information grid.
    limit_x: isize,
    limit_y: isize,
}

#[allow(clippy::too_many_arguments)]
fn filter_block(
    source: &Plane,
    target: &mut Plane,
    area: &Area,
    primary: i32,
    secondary: i32,
    damping: u32,
    dir: usize,
    shift: u32,
) {
    let primary_taps = if (primary >> shift) & 1 != 0 { [3, 3] } else { [4, 2] };
    let secondary_taps = [2, 1];
    for i in 0..area.h {
        for j in 0..area.w {
            let (px, py) = (area.x + j, area.y + i);
            let x = i32::from(source.at(px, py));
            let (mut sum, mut max, mut min) = (0, x, x);
            let mut tap = |d: usize, k: usize, sign: isize, strength: i32, weight: i32| {
                let row = py as isize + sign * DIRECTIONS[d][k][0];
                let col = px as isize + sign * DIRECTIONS[d][k][1];
                if row < 0 || col < 0 || row >= area.limit_y || col >= area.limit_x {
                    return;
                }
                let p = i32::from(source.at(col as usize, row as usize));
                sum += weight * constrain(p - x, strength, damping);
                max = max.max(p);
                min = min.min(p);
            };
            for k in 0..2 {
                for sign in [-1, 1] {
                    tap(dir, k, sign, primary, primary_taps[k]);
                    tap((dir + 6) & 7, k, sign, secondary, secondary_taps[k]);
                    tap((dir + 2) & 7, k, sign, secondary, secondary_taps[k]);
                }
            }
            let value = x + ((8 + sum - (sum < 0) as i32) >> 4);
            let at = py * target.stride + px;
            target.data[at] = value.clamp(min, max) as u16;
        }
    }
}

pub fn filter(f: &mut FrameData, hdr: &Frame) {
    let shift = f.bit_depth - 8;
    let source: Vec<Plane> = f.planes[..f.num_planes].to_vec();
    let damping = hdr.cdef_damping_minus_3 + 3 + shift;
    let secondary = |v: u8| {
        let s = i32::from(v & 3);
        (s + (s == 3) as i32) << shift
    };
    for row64 in 0..f.mi_rows.div_ceil(16) {
        for col64 in 0..f.mi_cols.div_ceil(16) {
            let index = f.cdef_idx[row64 * f.cdef_cols + col64];
            if index < 0 {
                continue;
            }
            let index = index as usize;
            for row in (row64 * 16..(row64 * 16 + 16).min(f.mi_rows)).step_by(2) {
                for col in (col64 * 16..(col64 * 16 + 16).min(f.mi_cols)).step_by(2) {
                    let skipped = |r: usize, c: usize| f.mi_at(r.min(f.mi_rows - 1), c.min(f.mi_cols - 1)).skip;
                    if skipped(row, col) && skipped(row + 1, col) && skipped(row, col + 1) && skipped(row + 1, col + 1)
                    {
                        continue;
                    }
                    let (dir, variance) = direction(&source[0], col * 4, row * 4, shift);
                    #[allow(clippy::needless_range_loop)]
                    for plane in 0..f.num_planes {
                        let (sx, sy) = if plane > 0 { (f.sx, f.sy) } else { (0, 0) };
                        let strengths = if plane == 0 { hdr.cdef_y[index] } else { hdr.cdef_uv[index] };
                        let mut primary = i32::from(strengths >> 2) << shift;
                        let mut block_damping = damping;
                        let block_dir = if primary == 0 {
                            0
                        } else if plane == 0 {
                            dir
                        } else {
                            match (sx, sy) {
                                (1, 0) => [7, 0, 2, 4, 5, 6, 6, 6][dir],
                                (0, 1) => [1, 2, 2, 2, 3, 4, 6, 0][dir],
                                _ => dir,
                            }
                        };
                        if plane == 0 {
                            let v = variance >> 6;
                            let strength = if v != 0 { (31 - v.leading_zeros() as i32).min(12) } else { 0 };
                            primary = if variance != 0 { (primary * (4 + strength) + 8) >> 4 } else { 0 };
                        } else {
                            block_damping -= 1;
                        }
                        let area = Area {
                            x: (col * 4) >> sx,
                            y: (row * 4) >> sy,
                            w: 8 >> sx,
                            h: 8 >> sy,
                            limit_x: ((f.mi_cols * 4) >> sx) as isize,
                            limit_y: ((f.mi_rows * 4) >> sy) as isize,
                        };
                        filter_block(
                            &source[plane],
                            &mut f.planes[plane],
                            &area,
                            primary,
                            secondary(strengths),
                            block_damping,
                            block_dir,
                            shift,
                        );
                    }
                }
            }
        }
    }
}
