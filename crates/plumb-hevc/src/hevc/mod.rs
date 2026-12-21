//! H.265/HEVC decoder (Main and Main 10, 4:2:0).
//!
//! Decodes I, P and B slices with every coding tool of the Main and Main 10 profiles: coding quadtrees from 8x8
//! to 64x64, intra prediction (35 modes, strong smoothing, constrained intra), merge/AMVP motion with temporal
//! candidates, asymmetric partitions, explicit weighted prediction, transform skip, lossless (transquant bypass)
//! and PCM blocks, scaling lists, sign data hiding, tiles, wavefronts, dependent slice segments, short- and
//! long-term reference picture sets, the deblocking filter and sample adaptive offset. Pictures come out in
//! decoding order with their coded video sequence number and picture order count.

mod ctu;
mod filter;
mod hw;
mod pred;
mod tables;

use crate::core::{MediaError, Result};
use crate::h264dec::Rbsp;
use std::rc::Rc;

pub use hw::{Described, Held, Role, Start, emulation_bytes};
pub use tables::{DIAG4, DIAG8};

fn bad(msg: &str) -> MediaError {
    MediaError::Bitstream(format!("H.265: {msg}"))
}

fn unsupported(msg: &str) -> MediaError {
    MediaError::UnsupportedFormat(format!("H.265: {msg}"))
}

/// A decoded, cropped 4:2:0 picture; samples are `bit_depth` bits wide.
#[derive(Clone, Debug)]
pub struct Picture {
    pub width: usize,
    pub height: usize,
    pub bit_depth: u32,
    /// Coded video sequence number (counts IDR, BLA and CRA pictures that start a sequence).
    pub sequence: u32,
    /// Picture order count within the sequence: output order is (sequence, poc).
    pub poc: i32,
    /// Y, Cb and Cr planes, rows packed (strides width, width / 2, width / 2).
    pub planes: [Vec<u16>; 3],
}

/// Splits an Annex B byte stream into NAL units (start codes removed).
pub fn split_annexb(data: &[u8]) -> Vec<&[u8]> {
    crate::h264dec::split_annexb(data)
}

/// --- Parameter sets --------------------------------------------------------
/// Short-term reference picture set: (delta POC, used by the current picture) before and after it.
#[derive(Clone, Default)]
pub struct Rps {
    pub s0: Vec<(i32, bool)>,
    pub s1: Vec<(i32, bool)>,
}

/// Scaling factors per sizeId (4x4 to 32x32) and matrixId (intra Y, Cb, Cr, inter Y, Cb, Cr), raster order.
pub struct Scaling {
    pub f: [[Vec<u8>; 6]; 4],
}

pub struct Pcm {
    pub bits: [u32; 2],
    pub log2_min: u32,
    pub log2_max: u32,
    pub no_filter: bool,
}

pub struct Sps {
    pub width: usize,
    pub height: usize,
    /// Conformance window in luma samples: left, right, top, bottom.
    pub crop: [usize; 4],
    pub bit_depth: u32,
    pub bit_depth_c: u32,
    pub log2_max_lsb: u32,
    pub log2_min_cb: u32,
    pub log2_ctb: u32,
    pub log2_min_tb: u32,
    pub log2_max_tb: u32,
    pub depth_inter: u32,
    pub depth_intra: u32,
    pub scaling: Option<Rc<Scaling>>,
    pub amp: bool,
    pub sao: bool,
    pub pcm: Option<Pcm>,
    pub rps: Vec<Rps>,
    /// Long-term candidates: (POC LSB, used by the current picture); `None` without long-term pictures.
    pub lt: Option<Vec<(u32, bool)>>,
    pub tmvp: bool,
    pub strong_smoothing: bool,
    /// sps_max_dec_pic_buffering_minus1 of the highest sub-layer.
    pub max_dec: u32,
    /// sps_max_num_reorder_pics of the highest sub-layer.
    pub reorder: usize,
    pub vps_id: u32,
    /// sps_max_sub_layers_minus1.
    pub sub_layers: u32,
    pub nesting: bool,
    pub profile: u32,
    pub level: u32,
}

pub struct Pps {
    pub sps_id: usize,
    pub dependent_slices: bool,
    pub output_flag: bool,
    pub extra_bits: u32,
    pub sign_hiding: bool,
    pub cabac_init_present: bool,
    pub num_ref: [u32; 2],
    pub init_qp: i32,
    pub constrained_intra: bool,
    pub transform_skip: bool,
    /// diff_cu_qp_delta_depth when cu_qp_delta_enabled_flag is set.
    pub qp_delta_depth: Option<u32>,
    pub cb_offset: i32,
    pub cr_offset: i32,
    pub slice_chroma_offsets: bool,
    pub weighted: [bool; 2],
    pub bypass: bool,
    /// Tile column widths and row heights in CTBs (`None`: uniform spacing with that many columns/rows).
    pub tiles: Option<(Option<(Vec<u32>, Vec<u32>)>, u32, u32)>,
    pub tiles_across: bool,
    pub wpp: bool,
    pub across_slices: bool,
    pub deblock_override: bool,
    pub deblock_disabled: bool,
    pub beta: i32,
    pub tc: i32,
    pub scaling: Option<Rc<Scaling>>,
    pub list_modification: bool,
    pub log2_merge_level: u32,
    pub header_extension: bool,
}

/// Reads profile_tier_level and returns general_profile_idc and general_level_idc.
fn parse_ptl(r: &mut Rbsp, sub_layers: u32) -> Result<(u32, u32)> {
    // profile (88 bits) and level (8 bits)
    let profile = r.bits(32)? >> 24 & 31;
    r.bits(32)?;
    let level = r.bits(32)? & 255;
    let mut present = [(false, false); 8];
    for p in present.iter_mut().take(sub_layers as usize) {
        *p = (r.flag()?, r.flag()?);
    }
    if sub_layers > 0 {
        for _ in sub_layers..8 {
            r.bits(2)?;
        }
    }
    for &(profile, level) in present.iter().take(sub_layers as usize) {
        if profile {
            r.bits(32)?;
            r.bits(32)?;
            r.bits(24)?;
        }
        if level {
            r.bits(8)?;
        }
    }
    Ok((profile, level))
}

fn parse_scaling(r: &mut Rbsp) -> Result<Scaling> {
    let mut lists = [[[16u8; 64]; 6]; 4];
    let mut dc = [[16u8; 6]; 4];
    for size in 0..4 {
        let step = if size == 3 { 3 } else { 1 };
        let mut m = 0;
        while m < 6 {
            if !r.flag()? {
                let delta = r.ue()? as usize * step;
                if delta == 0 {
                    lists[size][m] = default_list(size, m);
                    dc[size][m] = 16;
                } else {
                    let rm = m.checked_sub(delta).ok_or_else(|| bad("scaling_list_pred_matrix_id_delta"))?;
                    lists[size][m] = lists[size][rm];
                    dc[size][m] = dc[size][rm];
                }
            } else {
                let mut next = 8i32;
                if size > 1 {
                    let v = r.se()? + 8;
                    if !(1..=255).contains(&v) {
                        return Err(bad("scaling_list_dc_coef"));
                    }
                    next = v;
                    dc[size][m] = v as u8;
                }
                #[allow(clippy::needless_range_loop)]
                for i in 0..(16usize << (2 * size)).min(64) {
                    next = (next + r.se()? + 256).rem_euclid(256);
                    lists[size][m][i] = next as u8;
                }
            }
            m += step;
        }
    }
    Ok(Scaling {
        f: core::array::from_fn(|size| core::array::from_fn(|m| factors(size, &lists[size][m], dc[size][m]))),
    })
}

fn default_list(size: usize, m: usize) -> [u8; 64] {
    if size == 0 { [16; 64] } else { tables::DEFAULT_8X8[(m >= 3) as usize] }
}

/// ScalingFactor of one list (7.4.5): the coded 4x4/8x8 list placed in diagonal order, upsampled for 16x16 and
/// 32x32 with its own DC value.
fn factors(size: usize, list: &[u8; 64], dc: u8) -> Vec<u8> {
    let n = 4usize << size;
    let mut f = vec![0u8; n * n];
    if size == 0 {
        for (i, &(x, y)) in tables::DIAG4.iter().enumerate() {
            f[y as usize * 4 + x as usize] = list[i];
        }
        return f;
    }
    let rep = n / 8;
    for (i, &(x, y)) in tables::DIAG8.iter().enumerate() {
        for j in 0..rep {
            for k in 0..rep {
                f[(y as usize * rep + j) * n + x as usize * rep + k] = list[i];
            }
        }
    }
    if size > 1 {
        f[0] = dc;
    }
    f
}

fn default_scaling() -> Scaling {
    Scaling { f: core::array::from_fn(|size| core::array::from_fn(|m| factors(size, &default_list(size, m), 16))) }
}

/// NumDeltaPocs of the set an st_ref_pic_set in a slice header is predicted from, 0 if it is coded in full.
fn predicted_from(mut r: Rbsp, sets: &[Rps]) -> u32 {
    if sets.is_empty() || !r.flag().unwrap_or(false) {
        return 0;
    }
    let back = r.ue().map_or(0, |d| d as usize + 1);
    sets.len().checked_sub(back).map_or(0, |i| (sets[i].s0.len() + sets[i].s1.len()) as u32)
}

/// st_ref_pic_set( idx ) (7.3.7), with inter RPS prediction from `sets`.
fn parse_rps(r: &mut Rbsp, idx: usize, sets: &[Rps], in_slice: bool) -> Result<Rps> {
    if idx != 0 && r.flag()? {
        let delta_idx = if in_slice { r.ue()? as usize + 1 } else { 1 };
        let ref_rps =
            sets.get(idx.checked_sub(delta_idx).ok_or_else(|| bad("delta_idx_minus1"))?).ok_or_else(|| bad("RPS"))?;
        let sign = r.flag()?;
        let abs = r.ue()? as i32 + 1;
        if abs > 1 << 15 {
            return Err(bad("abs_delta_rps"));
        }
        let delta_rps = if sign { -abs } else { abs };
        let n = ref_rps.s0.len() + ref_rps.s1.len();
        let mut used = vec![false; n + 1];
        let mut use_delta = vec![true; n + 1];
        for j in 0..=n {
            used[j] = r.flag()?;
            if !used[j] {
                use_delta[j] = r.flag()?;
            }
        }
        let (n0, n1) = (ref_rps.s0.len(), ref_rps.s1.len());
        let mut out = Rps::default();
        // (7-61)
        for j in (0..n1).rev() {
            let d = ref_rps.s1[j].0 + delta_rps;
            if d < 0 && use_delta[n0 + j] {
                out.s0.push((d, used[n0 + j]));
            }
        }
        if delta_rps < 0 && use_delta[n] {
            out.s0.push((delta_rps, used[n]));
        }
        for j in 0..n0 {
            let d = ref_rps.s0[j].0 + delta_rps;
            if d < 0 && use_delta[j] {
                out.s0.push((d, used[j]));
            }
        }
        // (7-62)
        for j in (0..n0).rev() {
            let d = ref_rps.s0[j].0 + delta_rps;
            if d > 0 && use_delta[j] {
                out.s1.push((d, used[j]));
            }
        }
        if delta_rps > 0 && use_delta[n] {
            out.s1.push((delta_rps, used[n]));
        }
        for j in 0..n1 {
            let d = ref_rps.s1[j].0 + delta_rps;
            if d > 0 && use_delta[n0 + j] {
                out.s1.push((d, used[n0 + j]));
            }
        }
        if out.s0.len() + out.s1.len() > 16 {
            return Err(bad("RPS size"));
        }
        return Ok(out);
    }
    let (neg, pos) = (r.ue()?, r.ue()?);
    if neg > 16 || pos > 16 - neg {
        return Err(bad("RPS size"));
    }
    let mut out = Rps::default();
    let mut poc = 0i32;
    for _ in 0..neg {
        poc -= r.ue()? as i32 + 1;
        out.s0.push((poc, r.flag()?));
    }
    poc = 0;
    for _ in 0..pos {
        poc += r.ue()? as i32 + 1;
        out.s1.push((poc, r.flag()?));
    }
    Ok(out)
}

fn parse_sps(r: &mut Rbsp) -> Result<(usize, Sps)> {
    let vps_id = r.bits(4)?;
    let sub_layers = r.bits(3)?;
    let nesting = r.flag()?;
    let (profile, level) = parse_ptl(r, sub_layers)?;
    let id = r.ue()? as usize;
    if id > 15 {
        return Err(bad("sps id"));
    }
    let chroma = r.ue()?;
    if chroma != 1 {
        return Err(unsupported("only 4:2:0 chroma is supported"));
    }
    let (width, height) = (r.ue()? as usize, r.ue()? as usize);
    if width == 0 || height == 0 || width > 16384 || height > 16384 {
        return Err(bad("picture size"));
    }
    let mut crop = [0usize; 4];
    if r.flag()? {
        for c in crop.iter_mut() {
            *c = r.ue()? as usize * 2;
        }
        if crop[0] + crop[1] >= width || crop[2] + crop[3] >= height {
            return Err(bad("conformance window"));
        }
    }
    let bit_depth = r.ue()? + 8;
    let bit_depth_c = r.ue()? + 8;
    if bit_depth > 10 || bit_depth_c != bit_depth {
        return Err(unsupported("bit depth above 10 or different for chroma"));
    }
    let log2_max_lsb = r.ue()? + 4;
    if log2_max_lsb > 16 {
        return Err(bad("log2_max_pic_order_cnt_lsb"));
    }
    let all = r.flag()?;
    let (mut reorder, mut max_dec) = (0, 0);
    for _ in (if all { 0 } else { sub_layers })..=sub_layers {
        max_dec = r.ue()?.min(15);
        reorder = r.ue()?.min(16) as usize;
        r.ue()?;
    }
    let log2_min_cb = r.ue()? + 3;
    let log2_ctb = log2_min_cb + r.ue()?;
    let log2_min_tb = r.ue()? + 2;
    let log2_max_tb = log2_min_tb + r.ue()?;
    if !(4..=6).contains(&log2_ctb) || log2_min_tb >= log2_min_cb || log2_max_tb > log2_ctb.min(5) {
        return Err(bad("block sizes"));
    }
    if width % (1 << log2_min_cb) != 0 || height % (1 << log2_min_cb) != 0 {
        return Err(bad("picture size not a multiple of the minimum coding block"));
    }
    let depth_inter = r.ue()?;
    let depth_intra = r.ue()?;
    if depth_inter > 4 || depth_intra > 4 {
        return Err(bad("transform hierarchy depth"));
    }
    let scaling =
        if r.flag()? { Some(Rc::new(if r.flag()? { parse_scaling(r)? } else { default_scaling() })) } else { None };
    let amp = r.flag()?;
    let sao = r.flag()?;
    let pcm = if r.flag()? {
        let bits = [r.bits(4)? + 1, r.bits(4)? + 1];
        let log2_min = r.ue()? + 3;
        let log2_max = log2_min + r.ue()?;
        if bits[0] > bit_depth || bits[1] > bit_depth_c || log2_max > log2_ctb.min(5) {
            return Err(bad("PCM parameters"));
        }
        Some(Pcm { bits, log2_min, log2_max, no_filter: r.flag()? })
    } else {
        None
    };
    let n = r.ue()? as usize;
    if n > 64 {
        return Err(bad("num_short_term_ref_pic_sets"));
    }
    let mut rps = Vec::with_capacity(n);
    for i in 0..n {
        let s = parse_rps(r, i, &rps, false)?;
        rps.push(s);
    }
    let lt = if r.flag()? {
        let n = r.ue()?;
        if n > 32 {
            return Err(bad("num_long_term_ref_pics_sps"));
        }
        let mut v = Vec::new();
        for _ in 0..n {
            v.push((r.bits(log2_max_lsb)?, r.flag()?));
        }
        Some(v)
    } else {
        None
    };
    let tmvp = r.flag()?;
    let strong_smoothing = r.flag()?;
    // VUI and the extensions only carry tools of other profiles.
    Ok((
        id,
        Sps {
            width,
            height,
            crop,
            bit_depth,
            bit_depth_c,
            log2_max_lsb,
            log2_min_cb,
            log2_ctb,
            log2_min_tb,
            log2_max_tb,
            depth_inter,
            depth_intra,
            scaling,
            amp,
            sao,
            pcm,
            rps,
            lt,
            tmvp,
            strong_smoothing,
            reorder,
            max_dec,
            vps_id,
            sub_layers,
            nesting,
            profile,
            level,
        },
    ))
}

fn parse_pps(r: &mut Rbsp) -> Result<(usize, Pps)> {
    let id = r.ue()? as usize;
    let sps_id = r.ue()? as usize;
    if id > 63 || sps_id > 15 {
        return Err(bad("pps id"));
    }
    let dependent_slices = r.flag()?;
    let output_flag = r.flag()?;
    let extra_bits = r.bits(3)?;
    let sign_hiding = r.flag()?;
    let cabac_init_present = r.flag()?;
    let num_ref = [r.ue()? + 1, r.ue()? + 1];
    if num_ref[0] > 15 || num_ref[1] > 15 {
        return Err(bad("num_ref_idx_default_active"));
    }
    let init_qp = 26 + r.se()?;
    let constrained_intra = r.flag()?;
    let transform_skip = r.flag()?;
    let qp_delta_depth = if r.flag()? { Some(r.ue()?) } else { None };
    let cb_offset = r.se()?;
    let cr_offset = r.se()?;
    if !(-12..=12).contains(&cb_offset) || !(-12..=12).contains(&cr_offset) || !(-26..=52).contains(&init_qp) {
        return Err(bad("QP offsets"));
    }
    let slice_chroma_offsets = r.flag()?;
    let weighted = [r.flag()?, r.flag()?];
    let bypass = r.flag()?;
    let tiles_enabled = r.flag()?;
    let wpp = r.flag()?;
    let mut tiles = None;
    let mut tiles_across = true;
    if tiles_enabled {
        let (cols, rows) = (r.ue()? + 1, r.ue()? + 1);
        if cols > 64 || rows > 64 {
            return Err(bad("tile count"));
        }
        let sizes = if !r.flag()? {
            let mut c = Vec::new();
            for _ in 1..cols {
                c.push(r.ue()? + 1);
            }
            let mut rr = Vec::new();
            for _ in 1..rows {
                rr.push(r.ue()? + 1);
            }
            Some((c, rr))
        } else {
            None
        };
        tiles_across = r.flag()?;
        tiles = Some((sizes, cols, rows));
    }
    let across_slices = r.flag()?;
    let (mut deblock_override, mut deblock_disabled, mut beta, mut tc) = (false, false, 0, 0);
    if r.flag()? {
        deblock_override = r.flag()?;
        deblock_disabled = r.flag()?;
        if !deblock_disabled {
            beta = r.se()? * 2;
            tc = r.se()? * 2;
            if !(-12..=12).contains(&beta) || !(-12..=12).contains(&tc) {
                return Err(bad("deblocking offsets"));
            }
        }
    }
    let scaling = if r.flag()? { Some(Rc::new(parse_scaling(r)?)) } else { None };
    let list_modification = r.flag()?;
    let log2_merge_level = r.ue()? + 2;
    let header_extension = r.flag()?;
    if log2_merge_level > 6 {
        return Err(bad("log2_parallel_merge_level"));
    }
    Ok((
        id,
        Pps {
            sps_id,
            dependent_slices,
            output_flag,
            extra_bits,
            sign_hiding,
            cabac_init_present,
            num_ref,
            init_qp,
            constrained_intra,
            transform_skip,
            qp_delta_depth,
            cb_offset,
            cr_offset,
            slice_chroma_offsets,
            weighted,
            bypass,
            tiles,
            tiles_across,
            wpp,
            across_slices,
            deblock_override,
            deblock_disabled,
            beta,
            tc,
            scaling,
            list_modification,
            log2_merge_level,
            header_extension,
        },
    ))
}

/// --- Picture geometry (6.5) ------------------------------------------------
/// CTB raster/tile scan conversion, tiles and z-scan order for one SPS/PPS pair.
struct Geo {
    w: usize,
    h: usize,
    ctb_log2: u32,
    /// Picture size in CTBs.
    wc: usize,
    hc: usize,
    rs2ts: Vec<u32>,
    ts2rs: Vec<u32>,
    /// Tile of each CTB, by tile-scan address.
    tile: Vec<u16>,
    /// Size in 4x4 blocks.
    w4: usize,
    h4: usize,
    /// Decoding (z-scan) order of each 4x4 block, raster indexed.
    zs: Vec<u32>,
}

impl Geo {
    fn new(sps: &Sps, pps: &Pps) -> Result<Self> {
        let ctb_log2 = sps.log2_ctb;
        let ctb = 1usize << ctb_log2;
        let (wc, hc) = (sps.width.div_ceil(ctb), sps.height.div_ceil(ctb));
        let (cols, rows) = match &pps.tiles {
            None => (vec![wc as u32], vec![hc as u32]),
            Some((None, nc, nr)) => {
                let split = |n: u32, total: usize| {
                    (0..n)
                        .map(|i| (((i + 1) as usize * total) / n as usize - (i as usize * total) / n as usize) as u32)
                        .collect::<Vec<_>>()
                };
                (split(*nc, wc), split(*nr, hc))
            }
            Some((Some((c, r)), _, _)) => {
                let fill = |mut v: Vec<u32>, total: usize| {
                    let sum: usize = v.iter().map(|&x| x as usize).sum();
                    if sum >= total {
                        return None;
                    }
                    v.push((total - sum) as u32);
                    Some(v)
                };
                (
                    fill(c.clone(), wc).ok_or_else(|| bad("tile columns"))?,
                    fill(r.clone(), hc).ok_or_else(|| bad("tile rows"))?,
                )
            }
        };
        if cols.contains(&0) || rows.contains(&0) {
            return Err(bad("empty tile"));
        }
        let col_bd: Vec<usize> = cols
            .iter()
            .scan(0usize, |s, &c| {
                let b = *s;
                *s += c as usize;
                Some(b)
            })
            .collect();
        let row_bd: Vec<usize> = rows
            .iter()
            .scan(0usize, |s, &c| {
                let b = *s;
                *s += c as usize;
                Some(b)
            })
            .collect();
        let n = wc * hc;
        let mut rs2ts = vec![0u32; n];
        for (rs, ts) in rs2ts.iter_mut().enumerate() {
            let (tx, ty) = (rs % wc, rs / wc);
            let tile_x = col_bd.iter().rposition(|&b| tx >= b).unwrap_or(0);
            let tile_y = row_bd.iter().rposition(|&b| ty >= b).unwrap_or(0);
            let mut v = 0;
            for &c in &cols[..tile_x] {
                v += rows[tile_y] as usize * c as usize;
            }
            for &r in &rows[..tile_y] {
                v += wc * r as usize;
            }
            v += (ty - row_bd[tile_y]) * cols[tile_x] as usize + tx - col_bd[tile_x];
            *ts = v as u32;
        }
        let mut ts2rs = vec![0u32; n];
        for (rs, &ts) in rs2ts.iter().enumerate() {
            ts2rs[ts as usize] = rs as u32;
        }
        let mut tile = vec![0u16; n];
        let mut t = 0u16;
        for (j, &rb) in row_bd.iter().enumerate() {
            for (i, &cb) in col_bd.iter().enumerate() {
                for y in rb..rb + rows[j] as usize {
                    for x in cb..cb + cols[i] as usize {
                        tile[rs2ts[y * wc + x] as usize] = t;
                    }
                }
                t += 1;
            }
        }
        let (w4, h4) = (sps.width.div_ceil(4), sps.height.div_ceil(4));
        let shift = 2 * (ctb_log2 - 2);
        let mut zs = vec![0u32; w4 * h4];
        for y in 0..h4 {
            for x in 0..w4 {
                let rs = (y >> (ctb_log2 - 2)) * wc + (x >> (ctb_log2 - 2));
                let (lx, ly) = (x & ((ctb >> 2) - 1), y & ((ctb >> 2) - 1));
                let mut m = 0;
                for i in 0..4 {
                    m |= ((lx >> i) & 1) << (2 * i) | ((ly >> i) & 1) << (2 * i + 1);
                }
                zs[y * w4 + x] = (rs2ts[rs] << shift) | m as u32;
            }
        }
        Ok(Self { w: sps.width, h: sps.height, ctb_log2, wc, hc, rs2ts, ts2rs, tile, w4, h4, zs })
    }
}

/// --- Slice header ------------------------------------------------------------
#[derive(Clone, Copy, Default)]
pub struct Weight {
    /// Luma (weight, offset), then Cb and Cr.
    pub w: [(i32, i32); 3],
}

#[derive(Clone)]
pub struct Weights {
    pub log2: [u32; 2],
    pub lists: [Vec<Weight>; 2],
}

#[derive(Clone)]
pub struct SliceHeader {
    pub nal_type: u8,
    pub first: bool,
    pub pps_id: usize,
    pub dependent: bool,
    pub address: usize,
    /// 0 = B, 1 = P, 2 = I.
    pub slice_type: u32,
    pub output: bool,
    pub poc_lsb: u32,
    pub rps: Rps,
    /// Long-term entries: (POC or POC LSB, delta_poc_msb_present_flag, used by the current picture).
    pub lt: Vec<(i32, bool, bool)>,
    pub tmvp: bool,
    pub sao: [bool; 2],
    pub num_ref: [usize; 2],
    pub list_entry: [Option<Vec<u32>>; 2],
    pub mvd_l1_zero: bool,
    pub cabac_init: bool,
    pub col_l0: bool,
    pub col_ref: usize,
    pub weights: Option<Weights>,
    pub max_merge: u32,
    pub qp: i32,
    pub cb_offset: i32,
    pub cr_offset: i32,
    pub deblock_disabled: bool,
    pub beta: i32,
    pub tc: i32,
    pub across_slices: bool,
    /// Bits the short_term_ref_pic_set in the header takes (0 when the SPS's is used).
    pub rps_bits: u32,
    /// NumDeltaPocs of the set the header's own reference picture set is predicted from.
    pub rps_ref_deltas: u32,
    /// Bytes up to the slice data, counting the NAL header and not the emulation prevention bytes.
    pub data_offset: usize,
    pub entry_points: u32,
}

fn is_irap(t: u8) -> bool {
    (16..=23).contains(&t)
}

fn is_idr(t: u8) -> bool {
    t == 19 || t == 20
}

fn bits_for(n: usize) -> u32 {
    if n <= 1 { 0 } else { usize::BITS - (n - 1).leading_zeros() }
}

fn parse_pred_weights(r: &mut Rbsp, num_ref: [usize; 2], lists: usize, bit_depth: u32) -> Result<Weights> {
    let l = r.ue()?;
    let c = l as i32 + r.se()?;
    if l > 7 || !(0..=7).contains(&c) {
        return Err(bad("weight denominators"));
    }
    let log2 = [l, c as u32];
    let shift = bit_depth - 8;
    let mut out: [Vec<Weight>; 2] = [Vec::new(), Vec::new()];
    for (list, out) in out.iter_mut().enumerate().take(lists) {
        let n = num_ref[list];
        let mut luma = [false; 16];
        let mut chroma = [false; 16];
        for f in luma.iter_mut().take(n) {
            *f = r.flag()?;
        }
        for f in chroma.iter_mut().take(n) {
            *f = r.flag()?;
        }
        for i in 0..n {
            let mut w = Weight { w: [(1 << log2[0], 0), (1 << log2[1], 0), (1 << log2[1], 0)] };
            if luma[i] {
                let dw = r.se()?;
                let o = r.se()?;
                if !(-128..=127).contains(&dw) || !(-128..=127).contains(&o) {
                    return Err(bad("luma weight"));
                }
                w.w[0] = ((1 << log2[0]) + dw, o << shift);
            }
            if chroma[i] {
                for c in 1..3 {
                    let dw = r.se()?;
                    let doff = r.se()?;
                    if !(-128..=127).contains(&dw) || !(-512..=511).contains(&doff) {
                        return Err(bad("chroma weight"));
                    }
                    let cw = (1 << log2[1]) + dw;
                    let o = (128 - ((128 * cw) >> log2[1]) + doff).clamp(-128, 127);
                    w.w[c] = (cw, o << shift);
                }
            }
            out.push(w);
        }
    }
    Ok(Weights { log2, lists: out })
}

/// --- Decoded picture buffer ------------------------------------------------
/// Motion of one 16x16 block of a reference picture, as the temporal candidate reads it (8.5.3.2.8).
#[derive(Clone, Copy, Default)]
struct ColMv {
    /// Per list: used, vector, referenced POC and whether that reference was long-term.
    used: [bool; 2],
    mv: [[i32; 2]; 2],
    poc: [i32; 2],
    lt: [bool; 2],
}

/// A decoded picture held for reference.
struct RefPic {
    id: u32,
    poc: i32,
    long: bool,
    planes: Rc<[Vec<u16>; 3]>,
    /// Motion per 16x16 block (raster), for temporal motion vector prediction.
    col: Rc<Vec<ColMv>>,
    col_w: usize,
}

/// Reference list entry of a slice.
#[derive(Clone)]
struct RefEntry {
    id: u32,
    poc: i32,
    long: bool,
    planes: Rc<[Vec<u16>; 3]>,
    col: Rc<Vec<ColMv>>,
    col_w: usize,
}

#[derive(Clone, Copy, Default)]
struct Sao {
    /// Per component: type (0 off, 1 band, 2 edge), band position or edge class, offsets.
    kind: [u8; 3],
    class: [u8; 3],
    off: [[i16; 4]; 3],
}

/// What the loop filters need of each slice of the current picture.
#[derive(Clone)]
struct SliceInfo {
    /// SliceAddrRs: address of the first CTB of the (independent) slice.
    addr: usize,
    deblock_disabled: bool,
    beta: i32,
    tc: i32,
    across_slices: bool,
    /// Reference picture ids per list, for deblocking strength.
    ids: [Vec<u32>; 2],
}

/// Motion of one 4x4 block of the current picture.
#[derive(Clone, Copy, Default, PartialEq, Eq)]
struct Pu {
    mv: [[i16; 2]; 2],
    /// Reference index per list; -1 when the list is unused.
    ref_idx: [i8; 2],
}

const INTRA: u8 = 1;
const SKIP: u8 = 2;
/// Samples the loop filters leave alone (PCM with pcm_loop_filter_disabled_flag, transquant bypass).
const NO_FILTER: u8 = 4;
/// Inside a luma transform block with coefficients.
const CODED: u8 = 8;

/// The picture being decoded and its per-block side information.
struct Cur {
    id: u32,
    poc: i32,
    sequence: u32,
    output: bool,
    planes: [Vec<u16>; 3],
    pu: Vec<Pu>,
    flags: Vec<u8>,
    depth: Vec<u8>,
    ipm: Vec<u8>,
    qp: Vec<i8>,
    /// Boundary strength of the left / top edge of each 4x4 block (8.7.2.4).
    bs_v: Vec<u8>,
    bs_h: Vec<u8>,
    /// Per CTB (raster): slice index into `slices`, `u16::MAX` before decoding.
    ctb_slice: Vec<u16>,
    sao: Vec<Sao>,
    slices: Vec<SliceInfo>,
    /// Reference POCs / long-term flags per slice and list, for the temporal candidate store.
    slice_refs: Vec<[Vec<(i32, bool)>; 2]>,
}

/// Where a picture goes in output order, read from its headers alone (for hardware decoders).
#[derive(Clone, Copy, Debug)]
pub struct Place {
    /// Output order is (sequence, poc).
    pub sequence: u32,
    pub poc: i32,
    pub output: bool,
    /// How many pictures may wait to be shown.
    pub reorder: usize,
    /// A leading picture whose references the stream does not hold: it is not to be decoded.
    pub skip: bool,
}

#[derive(Default)]
pub struct Decoder {
    sps: Vec<Option<Rc<Sps>>>,
    pps: Vec<Option<Rc<Pps>>>,
    geo: Option<(Rc<Sps>, Rc<Pps>, Rc<Geo>)>,
    dpb: Vec<RefPic>,
    cur: Option<Cur>,
    ready: Vec<Picture>,
    next_id: u32,
    sequence: u32,
    /// PicOrderCntVal of the previous TemporalId 0 picture (8.3.1).
    prev_tid0_poc: i32,
    /// No picture decoded yet, or the last NAL was an end of sequence.
    new_sequence: bool,
    /// The last IRAP picture had NoRaslOutputFlag: its RASL pictures are skipped.
    skip_rasl: bool,
    /// Skipping the slices of the current picture.
    skipping: bool,
    /// Header of the last independent slice segment, inherited by dependent ones.
    last: Option<SliceHeader>,
    /// Entropy coder state shared by the slice segments of a picture.
    carry: ctu::Carry,
    lists: [Vec<RefEntry>; 2],
    started: bool,
    /// What the hardware decoders' interface keeps (see `describe`).
    hw: hw::State,
}

impl Decoder {
    pub fn new() -> Self {
        Self {
            sps: (0..16).map(|_| None).collect(),
            pps: (0..64).map(|_| None).collect(),
            new_sequence: true,
            ..Default::default()
        }
    }

    /// Decodes one NAL unit (without start code). Finished pictures are collected with [`Decoder::next_picture`].
    pub fn decode_nal(&mut self, nal: &[u8]) -> Result<()> {
        if nal.len() < 3 {
            return Ok(());
        }
        let t = (nal[0] >> 1) & 63;
        let layer = ((nal[0] & 1) << 5) | (nal[1] >> 3);
        let tid = (nal[1] & 7) as i32 - 1;
        if layer != 0 || tid < 0 {
            return Ok(());
        }
        match t {
            33 => {
                let mut r = Rbsp::new(&nal[2..]);
                let (id, sps) = parse_sps(&mut r)?;
                self.sps[id] = Some(Rc::new(sps));
            }
            34 => {
                let mut r = Rbsp::new(&nal[2..]);
                let (id, pps) = parse_pps(&mut r)?;
                self.pps[id] = Some(Rc::new(pps));
            }
            36 | 37 => {
                self.finish();
                self.new_sequence = true;
            }
            0..=9 | 16..=21 => self.slice(nal, t, tid)?,
            _ => {}
        }
        Ok(())
    }

    /// The next finished picture, in decoding order.
    pub fn next_picture(&mut self) -> Option<Picture> {
        if self.ready.is_empty() { None } else { Some(self.ready.remove(0)) }
    }

    /// Finishes the picture in progress (end of stream).
    pub fn flush(&mut self) {
        self.finish();
    }

    fn slice(&mut self, nal: &[u8], t: u8, tid: i32) -> Result<()> {
        let mut r = Rbsp::new(&nal[2..]);
        let first = r.flag()?;
        if first {
            self.finish();
            self.skipping = false;
        } else if self.skipping || !self.started {
            return Ok(());
        }
        let sh = match self.header(&mut r, t, first) {
            Ok(sh) => sh,
            Err(e) => {
                if first {
                    self.skipping = true;
                }
                return Err(e);
            }
        };
        let pps = self.pps[sh.pps_id].clone().ok_or_else(|| bad("missing PPS"))?;
        let sps = self.sps[pps.sps_id].clone().ok_or_else(|| bad("missing SPS"))?;
        if first {
            if self.begin(t) {
                self.skipping = true;
                return Ok(());
            }
            self.start_picture(&sh, &sps, &pps, t, tid)?;
            self.new_sequence = false;
        }
        if !sh.dependent {
            self.build_lists(&sh)?;
            self.last = Some(sh.clone());
        }
        let geo = match &self.geo {
            Some((s, p, g)) if Rc::ptr_eq(s, &sps) && Rc::ptr_eq(p, &pps) => g.clone(),
            _ => {
                let g = Rc::new(Geo::new(&sps, &pps)?);
                self.geo = Some((sps.clone(), pps.clone(), g.clone()));
                g
            }
        };
        let base = self.last.as_ref().ok_or_else(|| bad("dependent slice without a slice"))?;
        if sh.dependent && base.pps_id != sh.pps_id {
            return Err(bad("dependent slice PPS"));
        }
        let mut full = base.clone();
        full.address = sh.address;
        full.dependent = sh.dependent;
        full.first = sh.first;
        let cur = self.cur.as_mut().ok_or_else(|| bad("slice without picture"))?;
        if (cur.planes[0].len()) != sps.width * sps.height {
            return Err(bad("SPS changed inside a picture"));
        }
        let slice_addr = if sh.dependent {
            cur.slices.last().map(|s| s.addr).ok_or_else(|| bad("dependent slice without a slice"))?
        } else {
            sh.address
        };
        if !sh.dependent {
            cur.slices.push(SliceInfo {
                addr: slice_addr,
                deblock_disabled: full.deblock_disabled,
                beta: full.beta,
                tc: full.tc,
                across_slices: full.across_slices,
                ids: [self.lists[0].iter().map(|e| e.id).collect(), self.lists[1].iter().map(|e| e.id).collect()],
            });
            cur.slice_refs.push([
                self.lists[0].iter().map(|e| (e.poc, e.long)).collect(),
                self.lists[1].iter().map(|e| (e.poc, e.long)).collect(),
            ]);
        }
        if cur.slices.len() > u16::MAX as usize - 1 {
            return Err(bad("too many slices"));
        }
        let slice_idx = (cur.slices.len() - 1) as u16;
        let dec = ctu::SliceDec::new(cur, &sps, &pps, &geo, &full, &self.lists, slice_idx, slice_addr);
        dec.decode(r, &mut self.carry)
    }

    /// Notes the start of a picture of NAL type `t`; true when it is to be skipped.
    fn begin(&mut self, t: u8) -> bool {
        if is_irap(t) {
            let no_rasl = is_idr(t) || (16..=18).contains(&t) || self.new_sequence;
            self.skip_rasl = no_rasl;
            if no_rasl {
                self.sequence += 1;
            }
            false
        } else {
            (t == 8 || t == 9) && self.skip_rasl
        }
    }

    /// PicOrderCntVal (8.3.1).
    fn count(&mut self, sh: &SliceHeader, sps: &Sps, t: u8, tid: i32) -> i32 {
        let max_lsb = 1i32 << sps.log2_max_lsb;
        let msb = if is_irap(t) && self.skip_rasl {
            0
        } else {
            let prev_lsb = self.prev_tid0_poc & (max_lsb - 1);
            let prev_msb = self.prev_tid0_poc - prev_lsb;
            let lsb = sh.poc_lsb as i32;
            if lsb < prev_lsb && prev_lsb - lsb >= max_lsb / 2 {
                prev_msb + max_lsb
            } else if lsb > prev_lsb && lsb - prev_lsb > max_lsb / 2 {
                prev_msb - max_lsb
            } else {
                prev_msb
            }
        };
        let poc = msb + sh.poc_lsb as i32;
        // Sub-layer non-reference, RADL and RASL pictures do not update prevTid0Pic.
        if tid == 0 && !(t <= 14 && t.is_multiple_of(2)) && !(6..=9).contains(&t) {
            self.prev_tid0_poc = poc;
        }
        poc
    }

    /// Reads one NAL unit's headers without decoding anything: the place of the picture a first slice begins. A
    /// decoder is used either for this or for `decode_nal`, not both.
    pub fn place(&mut self, nal: &[u8]) -> Result<Option<Place>> {
        if nal.len() < 3 {
            return Ok(None);
        }
        let t = (nal[0] >> 1) & 63;
        let layer = ((nal[0] & 1) << 5) | (nal[1] >> 3);
        let tid = (nal[1] & 7) as i32 - 1;
        if layer != 0 || tid < 0 {
            return Ok(None);
        }
        if !matches!(t, 0..=9 | 16..=21) {
            self.decode_nal(nal)?;
            return Ok(None);
        }
        let mut r = Rbsp::new(&nal[2..]);
        if !r.flag()? {
            return Ok(None);
        }
        let sh = self.header(&mut r, t, true)?;
        let pps = self.pps[sh.pps_id].clone().ok_or_else(|| bad("missing PPS"))?;
        let sps = self.sps[pps.sps_id].clone().ok_or_else(|| bad("missing SPS"))?;
        let skip = self.begin(t);
        let poc = if skip { 0 } else { self.count(&sh, &sps, t, tid) };
        self.new_sequence &= skip;
        Ok(Some(Place { sequence: self.sequence, poc, output: sh.output, reorder: sps.reorder, skip }))
    }

    fn header(&mut self, r: &mut Rbsp, t: u8, first: bool) -> Result<SliceHeader> {
        if is_irap(t) {
            r.flag()?;
        }
        let pps_id = r.ue()? as usize;
        let pps = self.pps.get(pps_id).cloned().flatten().ok_or_else(|| bad("missing PPS"))?;
        let sps = self.sps[pps.sps_id].clone().ok_or_else(|| bad("missing SPS"))?;
        let ctb = 1usize << sps.log2_ctb;
        let n_ctb = sps.width.div_ceil(ctb) * sps.height.div_ceil(ctb);
        let mut dependent = false;
        let mut address = 0;
        if !first {
            if pps.dependent_slices {
                dependent = r.flag()?;
            }
            address = r.bits(bits_for(n_ctb))? as usize;
            if address >= n_ctb {
                return Err(bad("slice_segment_address"));
            }
        }
        let mut sh = SliceHeader {
            nal_type: t,
            first,
            pps_id,
            dependent,
            address,
            slice_type: 2,
            output: true,
            poc_lsb: 0,
            rps: Rps::default(),
            lt: Vec::new(),
            tmvp: false,
            sao: [false; 2],
            num_ref: [0; 2],
            list_entry: [None, None],
            mvd_l1_zero: false,
            cabac_init: false,
            col_l0: true,
            col_ref: 0,
            weights: None,
            max_merge: 5,
            qp: 26,
            cb_offset: 0,
            cr_offset: 0,
            deblock_disabled: false,
            beta: 0,
            tc: 0,
            across_slices: false,
            rps_bits: 0,
            rps_ref_deltas: 0,
            data_offset: 0,
            entry_points: 0,
        };
        if dependent {
            sh.entry_points = self.skip_entry_points(r, &pps)?;
            sh.data_offset = 2 + r.position() / 8;
            return Ok(sh);
        }
        r.bits(pps.extra_bits)?;
        sh.slice_type = r.ue()?;
        if sh.slice_type > 2 {
            return Err(bad("slice_type"));
        }
        if pps.output_flag {
            sh.output = r.flag()?;
        }
        if !is_idr(t) {
            sh.poc_lsb = r.bits(sps.log2_max_lsb)?;
            sh.rps = if !r.flag()? {
                let before = r.position();
                let peek = r.clone();
                let rps = parse_rps(r, sps.rps.len(), &sps.rps, true)?;
                sh.rps_bits = (r.position() - before) as u32;
                sh.rps_ref_deltas = predicted_from(peek, &sps.rps);
                rps
            } else {
                let idx = r.bits(bits_for(sps.rps.len()))? as usize;
                sps.rps.get(idx).cloned().ok_or_else(|| bad("short_term_ref_pic_set_idx"))?
            };
            if let Some(lt_sps) = &sps.lt {
                let num_sps = if !lt_sps.is_empty() { r.ue()? as usize } else { 0 };
                let num_pics = r.ue()? as usize;
                if num_sps > lt_sps.len() || num_sps + num_pics + sh.rps.s0.len() + sh.rps.s1.len() > 16 {
                    return Err(bad("long-term pictures"));
                }
                let mut msb_cycle = 0u32;
                for i in 0..num_sps + num_pics {
                    let (lsb, used) = if i < num_sps {
                        let idx = r.bits(bits_for(lt_sps.len()))? as usize;
                        *lt_sps.get(idx).ok_or_else(|| bad("lt_idx_sps"))?
                    } else {
                        (r.bits(sps.log2_max_lsb)?, r.flag()?)
                    };
                    let present = r.flag()?;
                    let mut value = lsb as i32;
                    if present {
                        let d = r.ue()?;
                        msb_cycle = if i == 0 || i == num_sps { d } else { msb_cycle + d };
                        // Full POC relative to this picture's MSB: completed once the POC is known.
                        value = lsb as i32 - ((msb_cycle as i32) << sps.log2_max_lsb) - sh.poc_lsb as i32;
                    }
                    sh.lt.push((value, present, used));
                }
            }
            if sps.tmvp {
                sh.tmvp = r.flag()?;
            }
        }
        if sps.sao {
            sh.sao = [r.flag()?, r.flag()?];
        }
        if sh.slice_type < 2 {
            sh.num_ref = [pps.num_ref[0] as usize, if sh.slice_type == 0 { pps.num_ref[1] as usize } else { 0 }];
            if r.flag()? {
                sh.num_ref[0] = r.ue()? as usize + 1;
                if sh.slice_type == 0 {
                    sh.num_ref[1] = r.ue()? as usize + 1;
                }
                if sh.num_ref[0] > 15 || sh.num_ref[1] > 15 {
                    return Err(bad("num_ref_idx_active"));
                }
            }
            let total =
                sh.rps.s0.iter().chain(&sh.rps.s1).filter(|e| e.1).count() + sh.lt.iter().filter(|e| e.2).count();
            if total == 0 {
                return Err(bad("P/B slice without reference pictures"));
            }
            if pps.list_modification && total > 1 {
                for l in 0..(2 - sh.slice_type as usize) {
                    if r.flag()? {
                        let mut v = Vec::new();
                        for _ in 0..sh.num_ref[l] {
                            let e = r.bits(bits_for(total))?;
                            if e as usize >= total {
                                return Err(bad("list_entry"));
                            }
                            v.push(e);
                        }
                        sh.list_entry[l] = Some(v);
                    }
                }
            }
            if sh.slice_type == 0 {
                sh.mvd_l1_zero = r.flag()?;
            }
            if pps.cabac_init_present {
                sh.cabac_init = r.flag()?;
            }
            if sh.tmvp {
                if sh.slice_type == 0 {
                    sh.col_l0 = r.flag()?;
                }
                let l = if sh.col_l0 { 0 } else { 1 };
                if sh.num_ref[l] > 1 {
                    sh.col_ref = r.ue()? as usize;
                    if sh.col_ref >= sh.num_ref[l] {
                        return Err(bad("collocated_ref_idx"));
                    }
                }
            }
            if pps.weighted[1 - sh.slice_type as usize] {
                sh.weights = Some(parse_pred_weights(r, sh.num_ref, 2 - sh.slice_type as usize, sps.bit_depth)?);
            }
            sh.max_merge = 5 - r.ue()?.min(5);
            if sh.max_merge == 0 {
                return Err(bad("five_minus_max_num_merge_cand"));
            }
        }
        sh.qp = pps.init_qp + r.se()?;
        let qp_min = -6 * (sps.bit_depth as i32 - 8);
        if !(qp_min..=51).contains(&sh.qp) {
            return Err(bad("slice_qp_delta"));
        }
        if pps.slice_chroma_offsets {
            sh.cb_offset = r.se()?;
            sh.cr_offset = r.se()?;
            if !(-12..=12).contains(&sh.cb_offset) || !(-12..=12).contains(&sh.cr_offset) {
                return Err(bad("slice chroma QP offsets"));
            }
        }
        sh.deblock_disabled = pps.deblock_disabled;
        sh.beta = pps.beta;
        sh.tc = pps.tc;
        if pps.deblock_override && r.flag()? {
            sh.deblock_disabled = r.flag()?;
            if !sh.deblock_disabled {
                sh.beta = r.se()? * 2;
                sh.tc = r.se()? * 2;
                if !(-12..=12).contains(&sh.beta) || !(-12..=12).contains(&sh.tc) {
                    return Err(bad("deblocking offsets"));
                }
            }
        }
        sh.across_slices = pps.across_slices;
        if pps.across_slices && (sh.sao[0] || sh.sao[1] || !sh.deblock_disabled) {
            sh.across_slices = r.flag()?;
        }
        sh.entry_points = self.skip_entry_points(r, &pps)?;
        sh.data_offset = 2 + r.position() / 8;
        Ok(sh)
    }

    /// Reads the entry points and the rest of the header; the number of entry points.
    fn skip_entry_points(&self, r: &mut Rbsp, pps: &Pps) -> Result<u32> {
        let mut entries = 0;
        if pps.tiles.is_some() || pps.wpp {
            let n = r.ue()?;
            entries = n;
            if n > 1 << 16 {
                return Err(bad("num_entry_point_offsets"));
            }
            if n > 0 {
                let len = r.ue()? + 1;
                if len > 32 {
                    return Err(bad("offset_len_minus1"));
                }
                for _ in 0..n {
                    r.bits(len)?;
                }
            }
        }
        if pps.header_extension {
            let n = r.ue()?;
            if n > 256 {
                return Err(bad("slice_segment_header_extension_length"));
            }
            for _ in 0..n {
                r.bits(8)?;
            }
        }
        // byte_alignment(): a one bit, then zero bits.
        if r.bit()? != 1 {
            return Err(bad("byte_alignment"));
        }
        r.align();
        Ok(entries)
    }

    /// POC (8.3.1), reference picture set (8.3.2) and a new current picture.
    fn start_picture(&mut self, sh: &SliceHeader, sps: &Sps, pps: &Pps, t: u8, tid: i32) -> Result<()> {
        let max_lsb = 1i32 << sps.log2_max_lsb;
        let poc = self.count(sh, sps, t, tid);
        // Reference picture set.
        let mut keep = vec![None::<bool>; self.dpb.len()];
        let mut missing: Vec<(i32, bool)> = Vec::new();
        if !is_idr(t) {
            for &(d, used) in sh.rps.s0.iter().chain(&sh.rps.s1) {
                match self.dpb.iter().position(|p| !p.long && p.poc == poc + d) {
                    Some(i) => keep[i] = Some(false),
                    None if used => missing.push((poc + d, false)),
                    None => {}
                }
            }
            for &(v, present, used) in &sh.lt {
                let (target, full) = if present { (v + poc, true) } else { (v, false) };
                let found =
                    self.dpb.iter().position(|p| if full { p.poc == target } else { p.poc & (max_lsb - 1) == target });
                match found {
                    Some(i) => keep[i] = Some(true),
                    None if used => missing.push((target, true)),
                    None => {}
                }
            }
        }
        let mut i = 0;
        self.dpb.retain(|_| {
            let k = keep[i].is_some();
            i += 1;
            k
        });
        let kept: Vec<bool> = keep.into_iter().flatten().collect();
        for (p, long) in self.dpb.iter_mut().zip(kept) {
            p.long |= long;
        }
        // References lost from the stream are replaced by grey pictures without motion.
        for (target, long) in missing {
            let (w, h) = (sps.width, sps.height);
            let grey = 1u16 << (sps.bit_depth - 1);
            let id = self.next_id;
            self.next_id += 1;
            self.dpb.push(RefPic {
                id,
                poc: target,
                long,
                planes: Rc::new([vec![grey; w * h], vec![grey; w * h / 4], vec![grey; w * h / 4]]),
                col: Rc::new(vec![ColMv::default(); w.div_ceil(16) * h.div_ceil(16)]),
                col_w: w.div_ceil(16),
            });
        }
        let (w, h) = (sps.width, sps.height);
        let (w4, h4) = (w.div_ceil(4), h.div_ceil(4));
        let ctb = 1usize << sps.log2_ctb;
        let n_ctb = w.div_ceil(ctb) * h.div_ceil(ctb);
        let id = self.next_id;
        self.next_id += 1;
        let _ = pps;
        self.cur = Some(Cur {
            id,
            poc,
            sequence: self.sequence,
            output: sh.output && !((t == 8 || t == 9) && self.skip_rasl),
            planes: [vec![0; w * h], vec![0; w * h / 4], vec![0; w * h / 4]],
            pu: vec![Pu { ref_idx: [-1, -1], ..Default::default() }; w4 * h4],
            flags: vec![0; w4 * h4],
            depth: vec![0; w4 * h4],
            ipm: vec![1; w4 * h4],
            qp: vec![0; w4 * h4],
            bs_v: vec![0; w4 * h4],
            bs_h: vec![0; w4 * h4],
            ctb_slice: vec![u16::MAX; n_ctb],
            sao: vec![Sao::default(); n_ctb],
            slices: Vec::new(),
            slice_refs: Vec::new(),
        });
        self.started = true;
        Ok(())
    }

    /// RefPicList0/1 of a slice (8.3.4).
    fn build_lists(&mut self, sh: &SliceHeader) -> Result<()> {
        self.lists = [Vec::new(), Vec::new()];
        if sh.slice_type == 2 {
            return Ok(());
        }
        let cur = self.cur.as_ref().ok_or_else(|| bad("slice without picture"))?;
        let poc = cur.poc;
        let sps =
            self.sps[self.pps[sh.pps_id].as_ref().map_or(0, |p| p.sps_id)].clone().ok_or_else(|| bad("missing SPS"))?;
        let max_lsb = 1i32 << sps.log2_max_lsb;
        let find = |target: i32, long: bool, full: bool| -> Option<RefEntry> {
            self.dpb
                .iter()
                .find(|p| p.long == long && if full { p.poc == target } else { p.poc & (max_lsb - 1) == target })
                .map(|p| RefEntry {
                    id: p.id,
                    poc: p.poc,
                    long,
                    planes: p.planes.clone(),
                    col: p.col.clone(),
                    col_w: p.col_w,
                })
        };
        let mut before = Vec::new();
        let mut after = Vec::new();
        let mut lt = Vec::new();
        for &(d, used) in &sh.rps.s0 {
            if used {
                before.push(find(poc + d, false, true).ok_or_else(|| bad("missing reference picture"))?);
            }
        }
        for &(d, used) in &sh.rps.s1 {
            if used {
                after.push(find(poc + d, false, true).ok_or_else(|| bad("missing reference picture"))?);
            }
        }
        for &(v, present, used) in &sh.lt {
            if used {
                let e = if present { find(v + poc, true, true) } else { find(v, true, false) };
                lt.push(e.ok_or_else(|| bad("missing long-term reference picture"))?);
            }
        }
        for l in 0..(2 - sh.slice_type as usize) {
            let order: Vec<&RefEntry> = if l == 0 {
                before.iter().chain(&after).chain(&lt).collect()
            } else {
                after.iter().chain(&before).chain(&lt).collect()
            };
            let n = sh.num_ref[l].max(order.len());
            let temp: Vec<&RefEntry> = order.iter().cycle().take(n).copied().collect();
            self.lists[l] = (0..sh.num_ref[l])
                .map(|i| {
                    let j = sh.list_entry[l].as_ref().map_or(i, |e| e[i] as usize);
                    temp[j].clone()
                })
                .collect();
        }
        Ok(())
    }

    /// Runs the loop filters on the current picture, keeps it for reference and queues it for output.
    fn finish(&mut self) {
        let Some(mut cur) = self.cur.take() else { return };
        let Some((sps, pps, geo)) = self.geo.clone() else { return };
        filter::deblock(&mut cur, &sps, &pps, &geo);
        filter::sao(&mut cur, &sps, &pps, &geo);
        let col = filter::col_motion(&cur, &geo);
        let planes = Rc::new(std::mem::take(&mut cur.planes));
        if cur.output {
            let (w, h) = (sps.width, sps.height);
            let [l, r, t, b] = sps.crop;
            let crop = |p: &Vec<u16>, s: usize| -> Vec<u16> {
                let (pw, x0, x1, y0, y1) = (w / s, l / s, (w - r) / s, t / s, (h - b) / s);
                (y0..y1).flat_map(|y| p[y * pw + x0..y * pw + x1].iter().copied()).collect()
            };
            self.ready.push(Picture {
                width: w - l - r,
                height: h - t - b,
                bit_depth: sps.bit_depth,
                sequence: cur.sequence,
                poc: cur.poc,
                planes: [crop(&planes[0], 1), crop(&planes[1], 2), crop(&planes[2], 2)],
            });
        }
        self.dpb.push(RefPic {
            id: cur.id,
            poc: cur.poc,
            long: false,
            planes,
            col: Rc::new(col),
            col_w: geo.w.div_ceil(16),
        });
        // A conforming stream never holds more than 16 pictures; drop the oldest if it does.
        if self.dpb.len() > 17 {
            self.dpb.remove(0);
        }
    }
}
