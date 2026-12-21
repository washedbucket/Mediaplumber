//! Loop filter (RFC 6386 section 15).
//!
//! - `level_of`: segment level plus reference and mode deltas, clamped to 0..63. Level 0 skips the macroblock.
//! - `limits_for`: interior limit (reduced by sharpness), macroblock and subblock edge limits, high edge variance threshold.
//! - `filter_frame`: macroblocks in raster order; for each plane the left edge, inner vertical edges, top edge, inner horizontal edges. Inner edges are skipped for macroblocks without coefficients that are neither subblock nor split mode. The simple filter touches luma only.
//! - `filter_lanes`: filters eight edge positions at once without branches per pixel so the compiler can vectorize it.

use super::header::FrameHeader;
use super::modes::{INTRA, Macroblock, SPLIT, SUBBLOCKS, ZERO};
use super::picture::{Picture, Plane};

const LANES: usize = 8;
type Lanes = [i16; LANES];
const SIMPLE: u8 = 0;
const MACROBLOCK: u8 = 1;
const SUBBLOCK: u8 = 2;

#[derive(Clone, Copy)]
struct Limits {
    edge: i16,
    interior: i16,
    threshold: i16,
}

#[derive(Clone, Copy)]
enum Kind {
    Simple,
    Macroblock,
    Subblock,
}

fn clamp(value: i16) -> i16 {
    value.clamp(-128, 127)
}

#[inline(always)]
fn filter_lanes<const KIND: u8>(taps: &mut [Lanes; 8], limits: Limits) {
    let [p3, p2, p1, p0, q0, q1, q2, q3] = taps;
    for i in 0..LANES {
        let simple = (p0[i] - q0[i]).abs() * 2 + ((p1[i] - q1[i]).abs() >> 1) <= limits.edge;
        let smooth = (p3[i] - p2[i]).abs() <= limits.interior
            && (p2[i] - p1[i]).abs() <= limits.interior
            && (p1[i] - p0[i]).abs() <= limits.interior
            && (q1[i] - q0[i]).abs() <= limits.interior
            && (q2[i] - q1[i]).abs() <= limits.interior
            && (q3[i] - q2[i]).abs() <= limits.interior;
        let mask = -i16::from(simple && (KIND == SIMPLE || smooth));
        let hev = -i16::from((p1[i] - p0[i]).abs() > limits.threshold || (q1[i] - q0[i]).abs() > limits.threshold);
        let (sp2, sp1, sp0) = (p2[i] - 128, p1[i] - 128, p0[i] - 128);
        let (sq0, sq1, sq2) = (q0[i] - 128, q1[i] - 128, q2[i] - 128);
        let step = 3 * (sq0 - sp0);
        match KIND {
            SIMPLE => {
                let a = clamp(clamp(sp1 - sq1) + step) & mask;
                q0[i] = clamp(sq0 - (clamp(a + 4) >> 3)) + 128;
                p0[i] = clamp(sp0 + (clamp(a + 3) >> 3)) + 128;
            }
            SUBBLOCK => {
                let a = clamp((clamp(sp1 - sq1) & hev) + step) & mask;
                let first = clamp(a + 4) >> 3;
                let second = clamp(a + 3) >> 3;
                let outer = ((first + 1) >> 1) & !hev;
                q0[i] = clamp(sq0 - first) + 128;
                p0[i] = clamp(sp0 + second) + 128;
                q1[i] = clamp(sq1 - outer) + 128;
                p1[i] = clamp(sp1 + outer) + 128;
            }
            _ => {
                let w = clamp(clamp(sp1 - sq1) + step) & mask;
                let sharp = w & hev;
                let sq0 = clamp(sq0 - (clamp(sharp + 4) >> 3));
                let sp0 = clamp(sp0 + (clamp(sharp + 3) >> 3));
                let flat = w & !hev;
                let near = clamp((27 * flat + 63) >> 7);
                let middle = clamp((18 * flat + 63) >> 7);
                let far = clamp((9 * flat + 63) >> 7);
                q0[i] = clamp(sq0 - near) + 128;
                p0[i] = clamp(sp0 + near) + 128;
                q1[i] = clamp(sq1 - middle) + 128;
                p1[i] = clamp(sp1 + middle) + 128;
                q2[i] = clamp(sq2 - far) + 128;
                p2[i] = clamp(sp2 + far) + 128;
            }
        }
    }
}

fn filter_edge(data: &mut [u8], at: usize, across: usize, along: usize, count: usize, limits: Limits, kind: Kind) {
    // One copy of the loop per filter, so that each has no branch on the kind and vectorizes.
    match kind {
        Kind::Simple => edge::<SIMPLE>(data, at, across, along, count, limits),
        Kind::Macroblock => edge::<MACROBLOCK>(data, at, across, along, count, limits),
        Kind::Subblock => edge::<SUBBLOCK>(data, at, across, along, count, limits),
    }
}

fn edge<const KIND: u8>(data: &mut [u8], at: usize, across: usize, along: usize, count: usize, limits: Limits) {
    let start = at - 4 * across;
    for group in 0..count / LANES {
        let base = start + group * LANES * along;
        let mut taps = [[0i16; LANES]; 8];
        // Eight neighbouring bytes are read at a time: a row of one tap across a horizontal edge, or every tap of
        // one position along a vertical edge.
        for outer in 0..LANES {
            let from = base + outer * if along == 1 { across } else { along };
            let bytes: [u8; LANES] = data[from..from + LANES].try_into().expect("eight bytes");
            for (inner, &byte) in bytes.iter().enumerate() {
                if along == 1 {
                    taps[outer][inner] = i16::from(byte);
                } else {
                    taps[inner][outer] = i16::from(byte);
                }
            }
        }
        filter_lanes::<KIND>(&mut taps, limits);
        if along == 1 {
            for (tap, lanes) in taps.iter().enumerate().take(7).skip(1) {
                let to = base + tap * across;
                data[to..to + LANES].copy_from_slice(&lanes.map(|lane| lane as u8));
            }
        } else {
            for i in 0..LANES {
                let to = base + i * along;
                let bytes: [u8; LANES] = std::array::from_fn(|tap| taps[tap][i] as u8);
                data[to..to + LANES].copy_from_slice(&bytes);
            }
        }
    }
}

fn level_of(header: &FrameHeader, info: &Macroblock) -> i32 {
    let mut level = i32::from(header.filter_levels[usize::from(info.segment)]);
    if header.delta_enabled {
        level += i32::from(header.ref_deltas[usize::from(info.reference)]);
        let mode = if info.reference == INTRA {
            (info.mode == SUBBLOCKS).then_some(0)
        } else {
            Some(match info.mode {
                ZERO => 1,
                SPLIT => 3,
                _ => 2,
            })
        };
        level += mode.map_or(0, |m| i32::from(header.mode_deltas[m]));
    }
    level.clamp(0, 63)
}

fn limits_for(header: &FrameHeader, level: i32) -> (Limits, Limits) {
    let mut interior = level;
    if header.sharpness > 0 {
        interior >>= if header.sharpness > 4 { 2 } else { 1 };
        interior = interior.min(9 - i32::from(header.sharpness));
    }
    let interior = interior.max(1);
    let threshold = match (header.key_frame, level) {
        (_, 40..) => 2 + i16::from(!header.key_frame),
        (false, 20..) => 2,
        (_, 15..) => 1,
        _ => 0,
    };
    let limits = |edge: i32| Limits { edge: edge as i16, interior: interior as i16, threshold };
    (limits((level + 2) * 2 + interior), limits(level * 2 + interior))
}

pub fn filter_frame(header: &FrameHeader, macroblocks: &[Macroblock], columns: usize, picture: &mut Picture) {
    let [y, u, v] = &mut picture.planes;
    if header.simple_filter || cfg!(target_family = "wasm") {
        if !header.simple_filter {
            filter_plane(header, macroblocks, columns, u, 8);
            filter_plane(header, macroblocks, columns, v, 8);
        }
        return filter_plane(header, macroblocks, columns, y, 16);
    }
    // The planes do not touch each other, so chroma is filtered beside luma.
    std::thread::scope(|scope| {
        scope.spawn(|| {
            filter_plane(header, macroblocks, columns, u, 8);
            filter_plane(header, macroblocks, columns, v, 8);
        });
        filter_plane(header, macroblocks, columns, y, 16);
    });
}

fn filter_plane(header: &FrameHeader, macroblocks: &[Macroblock], columns: usize, plane: &mut Plane, size: usize) {
    for (index, info) in macroblocks.iter().enumerate() {
        let level = level_of(header, info);
        if level == 0 {
            continue;
        }
        let (x, y) = (index % columns, index / columns);
        let (outer, inner) = limits_for(header, level);
        let inside = info.coded || info.mode == SUBBLOCKS || info.mode == SPLIT;
        let (edge_kind, inner_kind) =
            if header.simple_filter { (Kind::Simple, Kind::Simple) } else { (Kind::Macroblock, Kind::Subblock) };
        let stride = plane.stride;
        let at = plane.at(x * size, y * size);
        let data = &mut plane.data[..];
        if x > 0 {
            filter_edge(data, at, 1, stride, size, outer, edge_kind);
        }
        if inside {
            for offset in (4..size).step_by(4) {
                filter_edge(data, at + offset, 1, stride, size, inner, inner_kind);
            }
        }
        if y > 0 {
            filter_edge(data, at, stride, 1, size, outer, edge_kind);
        }
        if inside {
            for offset in (4..size).step_by(4) {
                filter_edge(data, at + offset * stride, stride, 1, size, inner, inner_kind);
            }
        }
    }
}
