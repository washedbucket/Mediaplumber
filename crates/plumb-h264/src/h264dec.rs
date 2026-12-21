//! H.264 decoder (8-bit 4:2:0).
//!
//! Decodes I, P and B slices: I_NxN (4x4 and 8x8 transform), Intra16x16 and I_PCM macroblocks, inter
//! partitions down to 4x4 with quarter-sample motion, P_Skip, B_Skip and direct prediction (spatial and
//! temporal), explicit and implicit weighted prediction, short- and long-term reference pictures with memory
//! management, output in picture order, scaling matrices, lossless (transform bypass) macroblocks, multiple
//! slices per picture and the in-loop deblocking filter, with CAVLC or CABAC entropy coding, in progressive and
//! MBAFF (macroblock-adaptive frame/field) frames. That covers Baseline, Main and High streams; field pictures
//! (PAFF) are reported as `Unsupported`.

use crate::core::{MediaError, Result};
use crate::h264cabac::Cabac;
use crate::h264enc::{
    CHROMA_DC_TOKEN_BITS, CHROMA_DC_TOKEN_LEN, CHROMA_DC_ZEROS_BITS, CHROMA_DC_ZEROS_LEN, COEFF_TOKEN_BITS,
    COEFF_TOKEN_LEN, Edges, RUN_BITS, RUN_LEN, TOTAL_ZEROS_BITS, TOTAL_ZEROS_LEN, V, ZIGZAG, chroma_qp, clip,
    hadamard4, inverse4, pos_class, predict8, predict16,
};
use std::rc::Rc;

fn bad(msg: &str) -> MediaError {
    MediaError::Bitstream(msg.to_string())
}

fn unsupported(msg: &str) -> MediaError {
    MediaError::UnsupportedFormat(msg.to_string())
}

/// --- RBSP reader -----------------------------------------------------------
#[derive(Clone)]
pub struct Rbsp {
    data: Vec<u8>,
    pos: usize,
    /// Bit position of the rbsp_stop_one_bit.
    end: usize,
}

impl Rbsp {
    /// Strip emulation-prevention bytes from a NAL payload.
    pub fn new(nal: &[u8]) -> Self {
        let mut data = Vec::with_capacity(nal.len());
        let mut zeros = 0;
        for &b in nal {
            if zeros >= 2 && b == 3 {
                zeros = 0;
                continue;
            }
            data.push(b);
            zeros = if b == 0 { zeros + 1 } else { 0 };
        }
        let mut end = data.len() * 8;
        while let Some(&last) = data.last() {
            if last != 0 {
                end = (data.len() - 1) * 8 + 7 - last.trailing_zeros() as usize;
                break;
            }
            data.pop();
            end = data.len() * 8;
        }
        Self { data, pos: 0, end }
    }
    pub fn bit(&mut self) -> Result<u32> {
        let byte = *self.data.get(self.pos / 8).ok_or_else(|| bad("bitstream: read past end"))?;
        let b = (byte >> (7 - self.pos % 8)) & 1;
        self.pos += 1;
        Ok(b as u32)
    }
    pub fn bits(&mut self, n: u32) -> Result<u32> {
        if self.pos + n as usize > self.data.len() * 8 {
            return Err(bad("bitstream: read past end"));
        }
        let v = self.peek(n);
        self.pos += n as usize;
        Ok(v)
    }
    fn peek(&self, n: u32) -> u32 {
        if n == 0 {
            return 0;
        }
        let tail = self.data.get(self.pos / 8..).unwrap_or_default();
        let word = match tail.first_chunk::<8>() {
            Some(chunk) => u64::from_be_bytes(*chunk),
            None => {
                let mut chunk = [0u8; 8];
                chunk[..tail.len()].copy_from_slice(tail);
                u64::from_be_bytes(chunk)
            }
        };
        ((word << (self.pos % 8)) >> (64 - n)) as u32
    }
    pub fn flag(&mut self) -> Result<bool> {
        Ok(self.bit()? == 1)
    }
    pub fn ue(&mut self) -> Result<u32> {
        let zeros = self.peek(32).leading_zeros();
        if zeros > 31 {
            if self.pos + 32 > self.data.len() * 8 {
                return Err(bad("bitstream: read past end"));
            }
            return Err(bad("bitstream: Exp-Golomb overflow"));
        }
        self.bits(zeros + 1)?;
        Ok(((1u64 << zeros) - 1 + self.bits(zeros)? as u64) as u32)
    }
    pub fn se(&mut self) -> Result<i32> {
        let k = self.ue()? as i64;
        Ok(if k % 2 == 1 { ((k + 1) / 2) as i32 } else { (-(k / 2)) as i32 })
    }
    pub fn more_data(&self) -> bool {
        self.pos < self.end
    }
    /// Bits read so far.
    pub fn position(&self) -> usize {
        self.pos
    }
    pub fn align(&mut self) {
        self.pos = self.pos.div_ceil(8) * 8;
    }
    pub fn aligned(&self) -> bool {
        self.pos.is_multiple_of(8)
    }
}

impl crate::h264cabac::Bits for Rbsp {
    fn bit(&mut self) -> Result<u32> {
        Rbsp::bit(self)
    }

    fn bits(&mut self, count: u32) -> Result<u32> {
        Rbsp::bits(self, count)
    }
}

/// Slice data reader: CAVLC from the bit reader, or CABAC on top of it.
struct Sx<'a> {
    r: &'a mut Rbsp,
    cabac: Option<Cabac>,
    /// mb_qp_delta of the previous macroblock in the slice (a CABAC context input).
    last_dqp: i32,
}

impl Sx<'_> {
    fn d(&mut self, ctx: usize) -> Result<bool> {
        match &mut self.cabac {
            Some(c) => c.decision(&mut *self.r, ctx),
            None => Err(bad("H.264: CABAC state")),
        }
    }
    fn bypass(&mut self) -> Result<bool> {
        match &mut self.cabac {
            Some(c) => c.bypass(&mut *self.r),
            None => Err(bad("H.264: CABAC state")),
        }
    }
    fn terminate(&mut self) -> Result<bool> {
        match &mut self.cabac {
            Some(c) => c.terminate(&mut *self.r),
            None => Err(bad("H.264: CABAC state")),
        }
    }
}

/// prev_intra_pred_mode_flag / rem_intra_pred_mode for a block whose predicted mode is `pred`.
fn read_pred_mode(sx: &mut Sx, pred: u8) -> Result<u8> {
    let rem = if sx.cabac.is_some() {
        if sx.d(68)? {
            return Ok(pred);
        }
        let b0 = sx.d(69)? as u8;
        let b1 = sx.d(69)? as u8;
        b0 | b1 << 1 | (sx.d(69)? as u8) << 2
    } else {
        if sx.r.flag()? {
            return Ok(pred);
        }
        sx.r.bits(3)? as u8
    };
    Ok(if rem < pred { rem } else { rem + 1 })
}

fn read_sub_type(sx: &mut Sx, b: bool) -> Result<u32> {
    if sx.cabac.is_none() {
        return sx.r.ue();
    }
    if !b {
        return Ok(if sx.d(21)? {
            0
        } else if !sx.d(22)? {
            1
        } else if sx.d(23)? {
            2
        } else {
            3
        });
    }
    if !sx.d(36)? {
        return Ok(0);
    }
    if !sx.d(37)? {
        return Ok(1 + sx.d(39)? as u32);
    }
    let mut t = 3;
    if sx.d(38)? {
        if sx.d(39)? {
            return Ok(11 + sx.d(39)? as u32);
        }
        t += 4;
    }
    t += 2 * sx.d(39)? as u32;
    t += sx.d(39)? as u32;
    Ok(t)
}

fn read_dqp(sx: &mut Sx) -> Result<i32> {
    if sx.cabac.is_none() {
        return sx.r.se();
    }
    let mut v = 0;
    if sx.d(60 + (sx.last_dqp != 0) as usize)? {
        let mut k = 1;
        let mut ctx = 62;
        while sx.d(ctx)? {
            ctx = 63;
            k += 1;
            if k > 102 {
                return Err(bad("H.264: mb_qp_delta"));
            }
        }
        v = if k % 2 == 1 { (k + 1) / 2 } else { -(k / 2) };
    }
    sx.last_dqp = v;
    Ok(v)
}

/// Intra mb_type bins (CABAC) from context `base`; `first` is the ctxIdxInc of the first bin in I slices.
fn read_intra_type(sx: &mut Sx, base: usize, first: Option<usize>) -> Result<u32> {
    let mut st = base;
    let i = first.is_some() as usize;
    if let Some(inc) = first {
        if !sx.d(st + inc)? {
            return Ok(0);
        }
        st += 2;
    } else if !sx.d(st)? {
        return Ok(0);
    }
    if sx.terminate()? {
        return Ok(25);
    }
    let mut t = 1 + 12 * sx.d(st + 1)? as u32;
    if sx.d(st + 2)? {
        t += 4 + 4 * sx.d(st + 2 + i)? as u32;
    }
    t += 2 * sx.d(st + 3 + i)? as u32;
    t += sx.d(st + 3 + 2 * i)? as u32;
    Ok(t)
}

/// A residual block, for its CAVLC nC or CABAC coded_block_flag context.
#[derive(Clone, Copy)]
enum Blk {
    LumaDc,
    /// 4x4 block position in the macroblock and category (1: Intra16x16 AC, 2: luma 4x4).
    Luma(usize, usize, usize),
    ChromaDc(usize),
    /// Component and 4x4 block position in the macroblock.
    ChromaAc(usize, usize, usize),
}

/// --- parameter sets ----------------------------------------------------------
/// One scaling list as sent: absent (fall back), the default one, or given (zig-zag order).
#[derive(Clone, Debug)]
enum ScaleList {
    Absent,
    Default,
    Given([u8; 64]),
}

/// scaling_list() for `count` lists: six 4x4 ones, then 8x8 ones (7.3.2.1.1.1).
fn scaling_lists(r: &mut Rbsp, count: usize) -> Result<Vec<ScaleList>> {
    let mut out = Vec::with_capacity(count);
    for i in 0..count {
        if !r.flag()? {
            out.push(ScaleList::Absent);
            continue;
        }
        let size = if i < 6 { 16 } else { 64 };
        let (mut list, mut last, mut next) = ([0u8; 64], 8i32, 8i32);
        let mut default = false;
        for (j, v) in list.iter_mut().enumerate().take(size) {
            if next != 0 {
                let delta = r.se()?;
                if !(-128..=127).contains(&delta) {
                    return Err(bad("H.264: delta_scale"));
                }
                next = (last + delta + 256) % 256;
                default = j == 0 && next == 0;
            }
            *v = if next == 0 { last } else { next } as u8;
            last = *v as i32;
        }
        out.push(if default { ScaleList::Default } else { ScaleList::Given(list) });
    }
    Ok(out)
}

/// Default scaling lists (Tables 7-3, 7-4), zig-zag order: 4x4 intra, 4x4 inter, 8x8 intra, 8x8 inter.
pub const DEFAULT4: [[u8; 16]; 2] = [
    [6, 13, 13, 20, 20, 20, 28, 28, 28, 28, 32, 32, 32, 37, 37, 42],
    [10, 14, 14, 20, 20, 20, 24, 24, 24, 24, 27, 27, 27, 30, 30, 34],
];
#[rustfmt::skip]
pub const DEFAULT8: [[u8; 64]; 2] = [
    [6, 10, 10, 13, 11, 13, 16, 16, 16, 16, 18, 18, 18, 18, 18, 23, 23, 23, 23, 23, 23, 25, 25, 25, 25, 25, 25, 25, 27, 27, 27, 27,
     27, 27, 27, 27, 29, 29, 29, 29, 29, 29, 29, 31, 31, 31, 31, 31, 31, 33, 33, 33, 33, 33, 36, 36, 36, 36, 38, 38, 38, 40, 40, 42],
    [9, 13, 13, 15, 13, 15, 17, 17, 17, 17, 19, 19, 19, 19, 19, 21, 21, 21, 21, 21, 21, 22, 22, 22, 22, 22, 22, 22, 24, 24, 24, 24,
     24, 24, 24, 24, 25, 25, 25, 25, 25, 25, 25, 27, 27, 27, 27, 27, 27, 28, 28, 28, 28, 28, 30, 30, 30, 30, 32, 32, 32, 33, 33, 35],
];

/// Applies fall-back rule A (`base` None) or B (the sequence lists) to lists as sent (Table 7-2).
fn resolve_lists(lists: &[ScaleList], base: Option<&[[u8; 64]; 8]>) -> [[u8; 64]; 8] {
    let mut out = [[16u8; 64]; 8];
    for i in 0..8 {
        let mut default = [0u8; 64];
        match i {
            0..=5 => default[..16].copy_from_slice(&DEFAULT4[(i >= 3) as usize]),
            _ => default = DEFAULT8[i - 6],
        }
        out[i] = match lists.get(i).unwrap_or(&ScaleList::Absent) {
            ScaleList::Given(l) => *l,
            ScaleList::Default => default,
            ScaleList::Absent => match (i, base) {
                (0 | 3 | 6 | 7, Some(b)) => b[i],
                (0 | 3 | 6 | 7, None) => default,
                _ => out[i - 1],
            },
        };
    }
    out
}

/// Level scale weights in raster order: 4x4 (intra Y, Cb, Cr, inter Y, Cb, Cr) and 8x8 (intra, inter).
fn weight_scales(sps: &Sps, pps: &Pps) -> ([[i32; 16]; 6], [[i32; 64]; 2]) {
    let seq = sps.scaling.as_ref().map(|l| resolve_lists(l, None));
    let lists = match (&pps.scaling, &seq) {
        (Some(l), Some(b)) => resolve_lists(l, Some(b)),
        (Some(l), None) => resolve_lists(l, None),
        (None, Some(b)) => *b,
        (None, None) => [[16; 64]; 8],
    };
    let mut w4 = [[0; 16]; 6];
    let mut w8 = [[0; 64]; 2];
    for i in 0..6 {
        for k in 0..16 {
            w4[i][ZIGZAG[k]] = lists[i][k] as i32;
        }
    }
    for i in 0..2 {
        for k in 0..64 {
            w8[i][ZIGZAG8[k]] = lists[6 + i][k] as i32;
        }
    }
    (w4, w8)
}

#[derive(Clone, Debug)]
pub struct Sps {
    pub profile_idc: u32,
    pub mb_w: usize,
    pub mb_h: usize,
    /// Only frame macroblocks (progressive); otherwise pictures may be fields or MBAFF frames.
    frame_mbs_only: bool,
    mbaff: bool,
    log2_max_frame_num: u32,
    poc_type: u32,
    log2_max_poc_lsb: u32,
    delta_pic_order_always_zero: bool,
    offset_non_ref: i32,
    offset_top_bottom: i32,
    ref_offsets: Vec<i32>,
    max_refs: u32,
    direct_8x8: bool,
    /// qpprime_y_zero_transform_bypass_flag: macroblocks at qp 0 are lossless.
    bypass: bool,
    /// Sequence scaling lists, when sent.
    scaling: Option<Vec<ScaleList>>,
    /// Pictures that may wait for a later one before being shown (bitstream restriction, else 16).
    reorder: usize,
    /// left, right, top, bottom in luma pixels
    pub crop: [usize; 4],
}

impl Sps {
    pub fn width(&self) -> usize {
        self.mb_w * 16 - self.crop[0] - self.crop[1]
    }
    pub fn height(&self) -> usize {
        self.mb_h * 16 - self.crop[2] - self.crop[3]
    }

    fn parse(r: &mut Rbsp) -> Result<(u32, Sps)> {
        let profile_idc = r.bits(8)?;
        // constraint flags + level_idc
        r.bits(16)?;
        let id = r.ue()?;
        if id > 31 {
            return Err(bad("H.264: sps id"));
        }
        let (mut bypass, mut scaling) = (false, None);
        if matches!(profile_idc, 100 | 110 | 122 | 244 | 44 | 83 | 86 | 118 | 128 | 138 | 139 | 134 | 135) {
            if r.ue()? != 1 {
                return Err(unsupported("H.264: only 4:2:0 chroma is supported"));
            }
            if r.ue()? != 0 || r.ue()? != 0 {
                return Err(unsupported("H.264: only 8-bit video is supported"));
            }
            bypass = r.flag()?;
            if r.flag()? {
                scaling = Some(scaling_lists(r, 8)?);
            }
        }
        let log2_max_frame_num = r.ue()? + 4;
        let poc_type = r.ue()?;
        let mut log2_max_poc_lsb = 0;
        let mut delta_pic_order_always_zero = false;
        let (mut offset_non_ref, mut offset_top_bottom, mut ref_offsets) = (0, 0, Vec::new());
        match poc_type {
            0 => log2_max_poc_lsb = r.ue()? + 4,
            1 => {
                delta_pic_order_always_zero = r.flag()?;
                offset_non_ref = r.se()?;
                offset_top_bottom = r.se()?;
                let n = r.ue()?;
                if n > 255 {
                    return Err(bad("H.264: num_ref_frames_in_pic_order_cnt_cycle"));
                }
                for _ in 0..n {
                    ref_offsets.push(r.se()?);
                }
            }
            _ => {}
        }
        let max_refs = r.ue()?.min(16);
        // gaps_in_frame_num_value_allowed_flag
        r.flag()?;
        let mb_w = r.ue()? as usize + 1;
        let map_h = r.ue()? as usize + 1;
        // Interlaced streams count the height in macroblock pairs (or field macroblocks).
        let frame_mbs_only = r.flag()?;
        let mbaff = !frame_mbs_only && r.flag()?;
        let mb_h = map_h * if frame_mbs_only { 1 } else { 2 };
        let direct_8x8 = r.flag()?;
        let mut crop = [0; 4];
        if r.flag()? {
            for (i, c) in crop.iter_mut().enumerate() {
                *c = r.ue()? as usize * if i >= 2 && !frame_mbs_only { 4 } else { 2 };
            }
        }
        // Baseline streams and order type 2 never reorder; others may hold up to 16 pictures unless the VUI says.
        let default = if profile_idc == 66 || poc_type == 2 { 0 } else { 16 };
        let reorder = if r.flag()? { vui_reorder(r, default).unwrap_or(default) } else { default };
        if mb_w * mb_h > 139_264 || crop[0] + crop[1] >= mb_w * 16 || crop[2] + crop[3] >= mb_h * 16 {
            return Err(bad("H.264: picture size"));
        }
        Ok((
            id,
            Sps {
                profile_idc,
                mb_w,
                mb_h,
                frame_mbs_only,
                mbaff,
                log2_max_frame_num,
                poc_type,
                log2_max_poc_lsb,
                delta_pic_order_always_zero,
                offset_non_ref,
                offset_top_bottom,
                ref_offsets,
                max_refs,
                direct_8x8,
                bypass,
                scaling,
                reorder,
                crop,
            },
        ))
    }
}

/// max_num_reorder_frames from the VUI, when its bitstream restriction is present (E.1.1).
fn vui_reorder(r: &mut Rbsp, default: usize) -> Result<usize> {
    if r.flag()? && r.bits(8)? == 255 {
        r.bits(32)?;
    }
    if r.flag()? {
        r.flag()?;
    }
    if r.flag()? {
        r.bits(4)?;
        if r.flag()? {
            r.bits(24)?;
        }
    }
    if r.flag()? {
        r.ue()?;
        r.ue()?;
    }
    if r.flag()? {
        r.bits(32)?;
        r.bits(32)?;
        r.flag()?;
    }
    let hrd = |r: &mut Rbsp| -> Result<()> {
        let n = r.ue()? + 1;
        if n > 32 {
            return Err(bad("H.264: hrd cpb count"));
        }
        r.bits(8)?;
        for _ in 0..n {
            r.ue()?;
            r.ue()?;
            r.flag()?;
        }
        r.bits(20)?;
        Ok(())
    };
    let nal = r.flag()?;
    if nal {
        hrd(r)?;
    }
    let vcl = r.flag()?;
    if vcl {
        hrd(r)?;
    }
    if nal || vcl {
        r.flag()?;
    }
    r.flag()?;
    if !r.flag()? {
        return Ok(default);
    }
    r.flag()?;
    for _ in 0..4 {
        r.ue()?;
    }
    Ok((r.ue()? as usize).min(16))
}

#[derive(Clone, Debug)]
struct Pps {
    sps_id: u32,
    bottom_field_pic_order: bool,
    init_qp: i32,
    /// Cb and Cr qp offsets.
    chroma_qp_offset: [i32; 2],
    deblocking_control: bool,
    constrained_intra: bool,
    redundant_pic_cnt: bool,
    cabac: bool,
    num_ref_l0: u32,
    num_ref_l1: u32,
    weighted_p: bool,
    weighted_b: u32,
    transform_8x8: bool,
    /// Picture scaling lists, when sent.
    scaling: Option<Vec<ScaleList>>,
}

impl Pps {
    fn parse(r: &mut Rbsp) -> Result<(u32, Pps)> {
        let id = r.ue()?;
        let sps_id = r.ue()?;
        if id > 255 || sps_id > 31 {
            return Err(bad("H.264: pps id"));
        }
        let cabac = r.flag()?;
        let bottom_field_pic_order = r.flag()?;
        if r.ue()? != 0 {
            return Err(unsupported("H.264: slice groups (FMO)"));
        }
        let num_ref_l0 = r.ue()? + 1;
        let num_ref_l1 = r.ue()? + 1;
        let weighted_p = r.flag()?;
        let weighted_b = r.bits(2)?;
        if num_ref_l0 > 32 || num_ref_l1 > 32 {
            return Err(bad("H.264: num_ref_idx_l0_default_active"));
        }
        let init_qp = 26 + r.se()?;
        r.se()?;
        let chroma_qp_offset = r.se()?;
        let deblocking_control = r.flag()?;
        let constrained_intra = r.flag()?;
        let redundant_pic_cnt = r.flag()?;
        let (mut transform_8x8, mut cr_offset, mut scaling) = (false, chroma_qp_offset, None);
        if r.more_data() {
            transform_8x8 = r.flag()?;
            if r.flag()? {
                scaling = Some(scaling_lists(r, 6 + 2 * transform_8x8 as usize)?);
            }
            cr_offset = r.se()?;
        }
        if !(-12..=12).contains(&chroma_qp_offset) || !(-12..=12).contains(&cr_offset) {
            return Err(bad("H.264: chroma_qp_index_offset"));
        }
        let chroma_qp_offset = [chroma_qp_offset, cr_offset];
        Ok((
            id,
            Pps {
                sps_id,
                bottom_field_pic_order,
                init_qp,
                chroma_qp_offset,
                deblocking_control,
                constrained_intra,
                redundant_pic_cnt,
                cabac,
                num_ref_l0,
                num_ref_l1,
                weighted_p,
                weighted_b,
                transform_8x8,
                scaling,
            },
        ))
    }
}

/// --- CAVLC -------------------------------------------------------------------
fn read_vlc(r: &mut Rbsp, lens: &[u8], codes: &[u8], valid: impl Fn(usize) -> bool) -> Result<usize> {
    for (i, (&l, &c)) in lens.iter().zip(codes).enumerate() {
        if l > 0 && valid(i) && r.peek(l as u32) == c as u32 {
            r.pos += l as usize;
            return Ok(i);
        }
    }
    Err(bad("H.264: invalid CAVLC codeword"))
}

/// Decode one residual block into `out` (scan order). Returns TotalCoeff.
fn read_residual(r: &mut Rbsp, nc: i32, out: &mut [i32]) -> Result<u32> {
    let max = out.len();
    out.fill(0);
    let valid = |i: usize| i % 4 <= (i / 4).min(3);
    let idx = if nc < 0 {
        read_vlc(r, &CHROMA_DC_TOKEN_LEN, &CHROMA_DC_TOKEN_BITS, valid)?
    } else {
        let t = match nc {
            0..=1 => 0,
            2..=3 => 1,
            4..=7 => 2,
            _ => 3,
        };
        read_vlc(r, &COEFF_TOKEN_LEN[t], &COEFF_TOKEN_BITS[t], valid)?
    };
    let (total, t1) = (idx / 4, idx % 4);
    if total == 0 {
        return Ok(0);
    }
    if total > max {
        return Err(bad("H.264: TotalCoeff exceeds block size"));
    }
    let mut levels = [0i32; 16];
    let mut suffix_len = if total > 10 && t1 < 3 { 1 } else { 0 };
    #[allow(clippy::needless_range_loop)]
    for i in 0..total {
        if i < t1 {
            levels[i] = if r.flag()? { -1 } else { 1 };
            continue;
        }
        let mut prefix = 0u32;
        while r.bit()? == 0 {
            prefix += 1;
            if prefix > 31 {
                return Err(bad("H.264: level_prefix"));
            }
        }
        let size = if prefix == 14 && suffix_len == 0 {
            4
        } else if prefix >= 15 {
            prefix - 3
        } else {
            suffix_len
        };
        let suffix = if size > 0 { r.bits(size)? } else { 0 };
        let mut code = ((prefix.min(15) << suffix_len) + suffix) as i64;
        if prefix >= 15 && suffix_len == 0 {
            code += 15;
        }
        if prefix >= 16 {
            code += (1i64 << (prefix - 3)) - 4096;
        }
        if i == t1 && t1 < 3 {
            code += 2;
        }
        let level = if code % 2 == 0 { (code + 2) >> 1 } else { (-code - 1) >> 1 } as i32;
        levels[i] = level;
        if suffix_len == 0 {
            suffix_len = 1;
        }
        if level.unsigned_abs() > (3 << (suffix_len - 1)) && suffix_len < 6 {
            suffix_len += 1;
        }
    }
    let mut zeros_left = if total < max {
        if nc < 0 {
            let (l, c) = (&CHROMA_DC_ZEROS_LEN[total - 1], &CHROMA_DC_ZEROS_BITS[total - 1]);
            read_vlc(r, l, c, |_| true)?
        } else {
            read_vlc(r, TOTAL_ZEROS_LEN[total - 1], TOTAL_ZEROS_BITS[total - 1], |_| true)?
        }
    } else {
        0
    };
    if total + zeros_left > max {
        return Err(bad("H.264: total_zeros"));
    }
    let mut runs = [0usize; 16];
    for run in runs.iter_mut().take(total - 1) {
        if zeros_left == 0 {
            break;
        }
        let t = zeros_left.min(7) - 1;
        *run = read_vlc(r, RUN_LEN[t], RUN_BITS[t], |_| true)?;
        if *run > zeros_left {
            return Err(bad("H.264: run_before"));
        }
        zeros_left -= *run;
    }
    runs[total - 1] = zeros_left;
    let mut pos: isize = -1;
    for i in (0..total).rev() {
        pos += runs[i] as isize + 1;
        out[pos as usize] = levels[i];
    }
    Ok(total as u32)
}

/// coded_block_pattern for inter macroblocks (Table 9-4).
const INTER_CBP: [u8; 48] = [
    0, 16, 1, 2, 4, 8, 32, 3, 5, 10, 12, 15, 47, 7, 11, 13, 14, 6, 9, 31, 35, 37, 42, 44, 33, 34, 36, 40, 39, 43, 45,
    46, 17, 18, 20, 24, 19, 21, 26, 28, 23, 27, 29, 30, 22, 25, 38, 41,
];

const INTRA_CBP: [u8; 48] = [
    47, 31, 15, 0, 23, 27, 29, 30, 7, 11, 13, 14, 39, 43, 45, 46, 16, 3, 5, 10, 12, 19, 21, 26, 28, 35, 37, 42, 44, 1,
    2, 4, 8, 17, 18, 20, 24, 6, 9, 22, 25, 32, 33, 34, 36, 40, 38, 41,
];

/// Luma 4x4 block (x, y) offsets in units of 4 pixels, by luma4x4BlkIdx.
const BLK_XY: [(usize, usize); 16] = [
    (0, 0),
    (1, 0),
    (0, 1),
    (1, 1),
    (2, 0),
    (3, 0),
    (2, 1),
    (3, 1),
    (0, 2),
    (1, 2),
    (0, 3),
    (1, 3),
    (2, 2),
    (3, 2),
    (2, 3),
    (3, 3),
];

/// --- Intra 4x4 prediction ----------------------------------------------------
/// `top` holds 8 samples (4 above + 4 above-right).
fn predict4(mode: u32, top: Option<&[i32; 8]>, left: Option<&[i32; 4]>, corner: Option<i32>) -> Result<[i32; 16]> {
    let need = || bad("H.264: intra 4x4 mode uses unavailable neighbours");
    let mut p = [0i32; 16];
    let t =
        |i: i32| -> Result<i32> { if i < 0 { corner.ok_or_else(need) } else { Ok(top.ok_or_else(need)?[i as usize]) } };
    let l = |i: i32| -> Result<i32> {
        if i < 0 { corner.ok_or_else(need) } else { Ok(left.ok_or_else(need)?[i as usize]) }
    };
    for y in 0..4i32 {
        for x in 0..4i32 {
            p[(y * 4 + x) as usize] = match mode {
                0 => t(x)?,
                1 => l(y)?,
                2 => match (top, left) {
                    (Some(a), Some(b)) => (a[..4].iter().sum::<i32>() + b.iter().sum::<i32>() + 4) >> 3,
                    (None, Some(b)) => (b.iter().sum::<i32>() + 2) >> 2,
                    (Some(a), None) => (a[..4].iter().sum::<i32>() + 2) >> 2,
                    (None, None) => 128,
                },
                3 => {
                    if x == 3 && y == 3 {
                        (t(6)? + 3 * t(7)? + 2) >> 2
                    } else {
                        (t(x + y)? + 2 * t(x + y + 1)? + t(x + y + 2)? + 2) >> 2
                    }
                }
                4 => {
                    if x > y {
                        (t(x - y - 2)? + 2 * t(x - y - 1)? + t(x - y)? + 2) >> 2
                    } else if x < y {
                        (l(y - x - 2)? + 2 * l(y - x - 1)? + l(y - x)? + 2) >> 2
                    } else {
                        (t(0)? + 2 * t(-1)? + l(0)? + 2) >> 2
                    }
                }
                5 => {
                    let z = 2 * x - y;
                    if z >= 0 && z % 2 == 0 {
                        (t(x - (y >> 1) - 1)? + t(x - (y >> 1))? + 1) >> 1
                    } else if z > 0 {
                        (t(x - (y >> 1) - 2)? + 2 * t(x - (y >> 1) - 1)? + t(x - (y >> 1))? + 2) >> 2
                    } else if z == -1 {
                        (l(0)? + 2 * l(-1)? + t(0)? + 2) >> 2
                    } else {
                        (l(y - 1)? + 2 * l(y - 2)? + l(y - 3)? + 2) >> 2
                    }
                }
                6 => {
                    let z = 2 * y - x;
                    if z >= 0 && z % 2 == 0 {
                        (l(y - (x >> 1) - 1)? + l(y - (x >> 1))? + 1) >> 1
                    } else if z > 0 {
                        (l(y - (x >> 1) - 2)? + 2 * l(y - (x >> 1) - 1)? + l(y - (x >> 1))? + 2) >> 2
                    } else if z == -1 {
                        (l(0)? + 2 * l(-1)? + t(0)? + 2) >> 2
                    } else {
                        (t(x - 1)? + 2 * t(x - 2)? + t(x - 3)? + 2) >> 2
                    }
                }
                7 => {
                    let b = x + (y >> 1);
                    if y % 2 == 0 { (t(b)? + t(b + 1)? + 1) >> 1 } else { (t(b)? + 2 * t(b + 1)? + t(b + 2)? + 2) >> 2 }
                }
                8 => {
                    let z = x + 2 * y;
                    let b = y + (x >> 1);
                    match z {
                        0 | 2 | 4 => (l(b)? + l(b + 1)? + 1) >> 1,
                        1 | 3 => (l(b)? + 2 * l(b + 1)? + l(b + 2)? + 2) >> 2,
                        5 => (l(2)? + 3 * l(3)? + 2) >> 2,
                        _ => l(3)?,
                    }
                }
                _ => return Err(bad("H.264: intra 4x4 mode")),
            };
        }
    }
    Ok(p)
}

/// Lossless intra residual (8.5.15): running sums down the columns for vertical prediction, along the rows for
/// horizontal; `r` is `n` wide, raster order.
fn dpcm(r: &mut [i32], n: usize, vertical: bool, horizontal: bool) {
    for i in 0..r.len() {
        if vertical && i >= n {
            r[i] += r[i - n];
        } else if horizontal && i % n > 0 {
            r[i] += r[i - 1];
        }
    }
}

/// --- 8x8 transform -------------------------------------------------------------
/// 8x8 frame zig-zag scan: raster position of each coefficient.
const ZIGZAG8: [usize; 64] = [
    0, 1, 8, 16, 9, 2, 3, 10, 17, 24, 32, 25, 18, 11, 4, 5, 12, 19, 26, 33, 40, 48, 41, 34, 27, 20, 13, 6, 7, 14, 21,
    28, 35, 42, 49, 56, 57, 50, 43, 36, 29, 22, 15, 23, 30, 37, 44, 51, 58, 59, 52, 45, 38, 31, 39, 46, 53, 60, 61, 54,
    47, 55, 62, 63,
];

/// Field scans of 4x4 and 8x8 blocks (Tables 8-13, 8-14): coefficient order of field macroblocks.
const FIELD4: [usize; 16] = [0, 4, 1, 8, 12, 5, 9, 13, 2, 6, 10, 14, 3, 7, 11, 15];
#[rustfmt::skip]
const FIELD8: [usize; 64] = [
    0, 8, 16, 1, 9, 24, 32, 17, 2, 25, 40, 48, 56, 33, 10, 3, 18, 41, 49, 57, 26, 11, 4, 19, 34, 42, 50, 58, 27, 12, 5, 20,
    35, 43, 51, 59, 28, 13, 6, 21, 36, 44, 52, 60, 29, 14, 22, 37, 45, 53, 61, 30, 7, 15, 38, 46, 54, 62, 23, 31, 39, 47, 55, 63,
];

/// normAdjust8x8 by qP % 6 and position class (8.5.9).
const V8: [[i32; 6]; 6] = [
    [20, 18, 32, 19, 25, 24],
    [22, 19, 35, 21, 28, 26],
    [26, 23, 42, 24, 33, 31],
    [28, 25, 45, 26, 35, 33],
    [32, 28, 51, 30, 40, 38],
    [36, 32, 58, 34, 46, 43],
];

/// Scales 4x4 coefficients (raster order) from position `from` with weights `w` (8.5.12.1).
fn dequant4(c: &mut [i32; 16], qp: u32, w: &[i32; 16], from: usize) {
    let v = &V[(qp % 6) as usize];
    for k in from..16 {
        if c[k] != 0 {
            let ls = w[k] * v[pos_class(k)];
            c[k] =
                if qp >= 24 { (c[k] * ls) << (qp / 6 - 4) } else { (c[k] * ls + (1 << (3 - qp / 6))) >> (4 - qp / 6) };
        }
    }
}

/// Scales 8x8 coefficients (raster order) with weights `w` (8.5.13.1).
fn dequant8(c: &mut [i32; 64], qp: u32, w: &[i32; 64]) {
    let v = &V8[(qp % 6) as usize];
    for (k, x) in c.iter_mut().enumerate() {
        if *x == 0 {
            continue;
        }
        let (i, j) = (k / 8, k % 8);
        let class = if i % 4 == 0 && j % 4 == 0 {
            0
        } else if i % 2 == 1 && j % 2 == 1 {
            1
        } else if i % 4 == 2 && j % 4 == 2 {
            2
        } else if (i % 4 == 0 && j % 2 == 1) || (i % 2 == 1 && j % 4 == 0) {
            3
        } else if (i % 4 == 0 && j % 4 == 2) || (i % 4 == 2 && j % 4 == 0) {
            4
        } else {
            5
        };
        let ls = w[k] * v[class];
        *x = if qp >= 36 { (*x * ls) << (qp / 6 - 6) } else { (*x * ls + (1 << (5 - qp / 6))) >> (6 - qp / 6) };
    }
}

/// 8x8 inverse transform, rows then columns, with the final rounding (8.5.13.2).
fn inverse8(d: &[i32; 64]) -> [i32; 64] {
    let tr = |s: [i32; 8]| -> [i32; 8] {
        let (a0, a4) = (s[0] + s[4], s[0] - s[4]);
        let (a2, a6) = ((s[2] >> 1) - s[6], s[2] + (s[6] >> 1));
        let (b0, b2, b4, b6) = (a0 + a6, a4 + a2, a4 - a2, a0 - a6);
        let a1 = -s[3] + s[5] - s[7] - (s[7] >> 1);
        let a3 = s[1] + s[7] - s[3] - (s[3] >> 1);
        let a5 = -s[1] + s[7] + s[5] + (s[5] >> 1);
        let a7 = s[3] + s[5] + s[1] + (s[1] >> 1);
        let (b1, b7, b3, b5) = (a1 + (a7 >> 2), a7 - (a1 >> 2), a3 + (a5 >> 2), (a3 >> 2) - a5);
        [b0 + b7, b2 + b5, b4 + b3, b6 + b1, b6 - b1, b4 - b3, b2 - b5, b0 - b7]
    };
    let mut t = [0i32; 64];
    for i in 0..8 {
        t[i * 8..i * 8 + 8].copy_from_slice(&tr(core::array::from_fn(|j| d[i * 8 + j])));
    }
    let mut out = [0i32; 64];
    for j in 0..8 {
        let c = tr(core::array::from_fn(|i| t[i * 8 + j]));
        for i in 0..8 {
            out[i * 8 + j] = (c[i] + 32) >> 6;
        }
    }
    out
}

/// Intra 8x8 prediction (8.3.2.2) from unfiltered neighbours: `top` holds 16 samples (8 above, 8 above-right,
/// already substituted when missing), `left` 8.
fn predict8x8(mode: u32, top: Option<&[i32; 16]>, left: Option<&[i32; 8]>, corner: Option<i32>) -> Result<[i32; 64]> {
    // Reference sample filtering (8.3.2.2.1).
    let ft = top.map(|t| {
        core::array::from_fn::<i32, 16, _>(|x| match x {
            0 => corner.map_or((3 * t[0] + t[1] + 2) >> 2, |c| (c + 2 * t[0] + t[1] + 2) >> 2),
            15 => (t[14] + 3 * t[15] + 2) >> 2,
            _ => (t[x - 1] + 2 * t[x] + t[x + 1] + 2) >> 2,
        })
    });
    let fl = left.map(|l| {
        core::array::from_fn::<i32, 8, _>(|y| match y {
            0 => corner.map_or((3 * l[0] + l[1] + 2) >> 2, |c| (c + 2 * l[0] + l[1] + 2) >> 2),
            7 => (l[6] + 3 * l[7] + 2) >> 2,
            _ => (l[y - 1] + 2 * l[y] + l[y + 1] + 2) >> 2,
        })
    });
    let fc = corner.map(|c| match (top, left) {
        (Some(t), Some(l)) => (t[0] + 2 * c + l[0] + 2) >> 2,
        (Some(t), None) => (3 * c + t[0] + 2) >> 2,
        (None, Some(l)) => (3 * c + l[0] + 2) >> 2,
        (None, None) => c,
    });
    let need = || bad("H.264: intra 8x8 mode uses unavailable neighbours");
    let t = |i: i32| -> Result<i32> {
        if i < 0 { fc.ok_or_else(need) } else { Ok(ft.as_ref().ok_or_else(need)?[i as usize]) }
    };
    let l = |i: i32| -> Result<i32> {
        if i < 0 { fc.ok_or_else(need) } else { Ok(fl.as_ref().ok_or_else(need)?[i as usize]) }
    };
    let mut p = [0i32; 64];
    for y in 0..8i32 {
        for x in 0..8i32 {
            p[(y * 8 + x) as usize] = match mode {
                0 => t(x)?,
                1 => l(y)?,
                2 => match (&ft, &fl) {
                    (Some(a), Some(b)) => (a[..8].iter().sum::<i32>() + b.iter().sum::<i32>() + 8) >> 4,
                    (None, Some(b)) => (b.iter().sum::<i32>() + 4) >> 3,
                    (Some(a), None) => (a[..8].iter().sum::<i32>() + 4) >> 3,
                    (None, None) => 128,
                },
                3 => {
                    if x == 7 && y == 7 {
                        (t(14)? + 3 * t(15)? + 2) >> 2
                    } else {
                        (t(x + y)? + 2 * t(x + y + 1)? + t(x + y + 2)? + 2) >> 2
                    }
                }
                4 => {
                    if x > y {
                        (t(x - y - 2)? + 2 * t(x - y - 1)? + t(x - y)? + 2) >> 2
                    } else if x < y {
                        (l(y - x - 2)? + 2 * l(y - x - 1)? + l(y - x)? + 2) >> 2
                    } else {
                        (t(0)? + 2 * t(-1)? + l(0)? + 2) >> 2
                    }
                }
                5 => {
                    let z = 2 * x - y;
                    if z >= 0 && z % 2 == 0 {
                        (t(x - (y >> 1) - 1)? + t(x - (y >> 1))? + 1) >> 1
                    } else if z > 0 {
                        (t(x - (y >> 1) - 2)? + 2 * t(x - (y >> 1) - 1)? + t(x - (y >> 1))? + 2) >> 2
                    } else if z == -1 {
                        (l(0)? + 2 * l(-1)? + t(0)? + 2) >> 2
                    } else {
                        (l(y - 2 * x - 1)? + 2 * l(y - 2 * x - 2)? + l(y - 2 * x - 3)? + 2) >> 2
                    }
                }
                6 => {
                    let z = 2 * y - x;
                    if z >= 0 && z % 2 == 0 {
                        (l(y - (x >> 1) - 1)? + l(y - (x >> 1))? + 1) >> 1
                    } else if z > 0 {
                        (l(y - (x >> 1) - 2)? + 2 * l(y - (x >> 1) - 1)? + l(y - (x >> 1))? + 2) >> 2
                    } else if z == -1 {
                        (l(0)? + 2 * l(-1)? + t(0)? + 2) >> 2
                    } else {
                        (t(x - 2 * y - 1)? + 2 * t(x - 2 * y - 2)? + t(x - 2 * y - 3)? + 2) >> 2
                    }
                }
                7 => {
                    let b = x + (y >> 1);
                    if y % 2 == 0 { (t(b)? + t(b + 1)? + 1) >> 1 } else { (t(b)? + 2 * t(b + 1)? + t(b + 2)? + 2) >> 2 }
                }
                8 => {
                    let (z, b) = (x + 2 * y, y + (x >> 1));
                    if z > 13 {
                        l(7)?
                    } else if z == 13 {
                        (l(6)? + 3 * l(7)? + 2) >> 2
                    } else if z % 2 == 0 {
                        (l(b)? + l(b + 1)? + 1) >> 1
                    } else {
                        (l(b)? + 2 * l(b + 1)? + l(b + 2)? + 2) >> 2
                    }
                }
                _ => return Err(bad("H.264: intra 8x8 mode")),
            };
        }
    }
    Ok(p)
}

/// --- deblocking ----------------------------------------------------------------
const ALPHA: [i32; 52] = [
    0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 4, 4, 5, 6, 7, 8, 9, 10, 12, 13, 15, 17, 20, 22, 25, 28, 32, 36,
    40, 45, 50, 56, 63, 71, 80, 90, 101, 113, 127, 144, 162, 182, 203, 226, 255, 255,
];
const BETA: [i32; 52] = [
    0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 2, 2, 2, 3, 3, 3, 3, 4, 4, 4, 6, 6, 7, 7, 8, 8, 9, 9, 10, 10, 11,
    11, 12, 12, 13, 13, 14, 14, 15, 15, 16, 16, 17, 17, 18, 18,
];
/// tC0 by indexA for bS 1, 2 and 3 (Table 8-17).
const TC0: [[i32; 3]; 52] = [
    [0, 0, 0],
    [0, 0, 0],
    [0, 0, 0],
    [0, 0, 0],
    [0, 0, 0],
    [0, 0, 0],
    [0, 0, 0],
    [0, 0, 0],
    [0, 0, 0],
    [0, 0, 0],
    [0, 0, 0],
    [0, 0, 0],
    [0, 0, 0],
    [0, 0, 0],
    [0, 0, 0],
    [0, 0, 0],
    [0, 0, 0],
    [0, 0, 1],
    [0, 0, 1],
    [0, 0, 1],
    [0, 0, 1],
    [0, 1, 1],
    [0, 1, 1],
    [1, 1, 1],
    [1, 1, 1],
    [1, 1, 1],
    [1, 1, 1],
    [1, 1, 2],
    [1, 1, 2],
    [1, 1, 2],
    [1, 1, 2],
    [1, 2, 3],
    [1, 2, 3],
    [2, 2, 3],
    [2, 2, 4],
    [2, 3, 4],
    [2, 3, 4],
    [3, 3, 5],
    [3, 4, 6],
    [3, 4, 6],
    [4, 5, 7],
    [4, 5, 8],
    [4, 6, 9],
    [5, 7, 10],
    [6, 8, 11],
    [6, 8, 13],
    [7, 10, 14],
    [8, 11, 16],
    [9, 12, 18],
    [10, 13, 20],
    [11, 15, 23],
    [13, 17, 25],
];

/// Filter one line across an edge: `s[i]` addresses samples p3..p0 q0..q3
/// at offsets -4..3 from the edge.
#[allow(clippy::too_many_arguments)]
fn filter_line(plane: &mut [u8], at: usize, step: isize, bs: u32, alpha: i32, beta: i32, tc0: i32, chroma: bool) {
    let s: [i32; 8] = core::array::from_fn(|i| {
        let k = i as isize - 4;
        let o = at as isize + k * step;
        // p3/q3 are only read for luma, whose edges always have 4 samples.
        if o >= 0 && (o as usize) < plane.len() { plane[o as usize] as i32 } else { 0 }
    });
    let g = |k: isize| s[(k + 4) as usize];
    let (p0, p1, q0, q1) = (g(-1), g(-2), g(0), g(1));
    if (p0 - q0).abs() >= alpha || (p1 - p0).abs() >= beta || (q1 - q0).abs() >= beta {
        return;
    }
    let mut set = |k: isize, v: i32| plane[(at as isize + k * step) as usize] = clip(v);
    if chroma {
        if bs == 4 {
            set(-1, (2 * p1 + p0 + q1 + 2) >> 2);
            set(0, (2 * q1 + q0 + p1 + 2) >> 2);
        } else {
            let tc = tc0 + 1;
            let d = ((((q0 - p0) << 2) + (p1 - q1) + 4) >> 3).clamp(-tc, tc);
            set(-1, p0 + d);
            set(0, q0 - d);
        }
        return;
    }
    let (p2, q2) = (g(-3), g(2));
    let ap = (p2 - p0).abs() < beta;
    let aq = (q2 - q0).abs() < beta;
    if bs == 4 {
        let strong = (p0 - q0).abs() < (alpha >> 2) + 2;
        let (p3, q3) = (g(-4), g(3));
        if ap && strong {
            set(-1, (p2 + 2 * p1 + 2 * p0 + 2 * q0 + q1 + 4) >> 3);
            set(-2, (p2 + p1 + p0 + q0 + 2) >> 2);
            set(-3, (2 * p3 + 3 * p2 + p1 + p0 + q0 + 4) >> 3);
        } else {
            set(-1, (2 * p1 + p0 + q1 + 2) >> 2);
        }
        if aq && strong {
            set(0, (p1 + 2 * p0 + 2 * q0 + 2 * q1 + q2 + 4) >> 3);
            set(1, (p0 + q0 + q1 + q2 + 2) >> 2);
            set(2, (2 * q3 + 3 * q2 + q1 + q0 + p0 + 4) >> 3);
        } else {
            set(0, (2 * q1 + q0 + p1 + 2) >> 2);
        }
    } else {
        let tc = tc0 + ap as i32 + aq as i32;
        let d = ((((q0 - p0) << 2) + (p1 - q1) + 4) >> 3).clamp(-tc, tc);
        set(-1, p0 + d);
        set(0, q0 - d);
        if ap {
            set(-2, p1 + ((p2 + ((p0 + q0 + 1) >> 1) - (p1 << 1)) >> 1).clamp(-tc0, tc0));
        }
        if aq {
            set(1, q1 + ((q2 + ((p0 + q0 + 1) >> 1) - (q1 << 1)) >> 1).clamp(-tc0, tc0));
        }
    }
}

/// --- decoder -------------------------------------------------------------------
#[derive(Clone, Copy, Default)]
struct MbInfo {
    slice: u32,
    qp: i32,
    pcm: bool,
    intra: bool,
    /// 8x8 luma transform.
    t8x8: bool,
    /// For CABAC contexts: skipped, B_Skip / B_Direct_16x16, Intra16x16, coded_block_pattern (chroma in bits
    /// 4-5), DC blocks coded (luma, Cb, Cr), intra chroma mode and direct-predicted 8x8 blocks.
    skip: bool,
    direct16: bool,
    i16: bool,
    cbp: u8,
    dc: u8,
    chroma_mode: u8,
    direct8: u8,
    filter_idc: u32,
    alpha_off: i32,
    beta_off: i32,
    /// Field macroblock of an MBAFF frame.
    field: bool,
}

/// A decoded, cropped YUV 4:2:0 picture.
#[derive(Clone, Debug)]
pub struct Picture {
    pub width: usize,
    pub height: usize,
    pub y: Vec<u8>,
    pub u: Vec<u8>,
    pub v: Vec<u8>,
}

impl Picture {
    /// Planar I420 bytes (Y then U then V).
    pub fn to_i420(&self) -> Vec<u8> {
        [&self.y[..], &self.u[..], &self.v[..]].concat()
    }
}

/// Motion of a reference picture, per 4x4 block and list, kept for direct prediction in later B slices.
struct Motion {
    mv: Vec<[[i32; 2]; 2]>,
    ref_idx: Vec<[i8; 2]>,
    ref_id: Vec<[u32; 2]>,
    /// Per macroblock: field macroblock of an MBAFF frame.
    field: Vec<bool>,
}

/// A decoded picture kept for prediction (whole macroblocks, before cropping).
#[derive(Clone)]
struct RefPic {
    id: u32,
    frame_num: u32,
    /// LongTermFrameIdx of a long-term reference.
    long: Option<u32>,
    poc: i32,
    /// Order counts of the top and bottom fields.
    pocs: [i32; 2],
    planes: Rc<[Vec<u8>; 3]>,
    motion: Rc<Motion>,
}

/// Slice number that matches every slice in neighbour lookups (deblocking crosses slice boundaries).
const ANY_SLICE: u32 = u32::MAX;

/// No reference picture (intra blocks, unused lists), in the per-block reference grid.
const NO_REF: u32 = u32::MAX;

/// Motion of one list of a block: reference index, reference picture id, vector.
type ListMotion = (i8, u32, [i32; 2]);
const NO_MOTION: ListMotion = (-1, NO_REF, [0, 0]);

/// Picture order count state carried over from earlier pictures (8.2.1).
#[derive(Default)]
struct PocState {
    prev_msb: i32,
    prev_lsb: i32,
    prev_offset: i64,
    prev_frame_num: u32,
}

#[derive(Default)]
pub struct IntraDecoder {
    sps: Vec<Option<Sps>>,
    pps: Vec<Option<Pps>>,
    cur: Option<Frame>,
    ready: std::collections::VecDeque<Picture>,
    /// Decoded pictures waiting for their turn in output (picture order count) order.
    waiting: Vec<(i32, Picture)>,
    dpb: Vec<RefPic>,
    poc: PocState,
    /// MaxLongTermFrameIdx (None: no long-term frame indices).
    max_long: Option<u32>,
    next_id: u32,
}

/// Prediction weights of a slice (8.4.2.3).
enum Weights {
    Default,
    Implicit,
    /// Log2 denominators (luma, chroma) and, per list and reference, (weight, offset) for Y, Cb and Cr.
    Explicit {
        denom: [u32; 2],
        table: [Vec<[(i32, i32); 3]>; 2],
    },
}

/// Weighting of one plane of a block: log2 denominator, weights and offsets of lists 0 and 1.
type PlaneWeight = Option<(u32, i32, i32, i32, i32)>;

/// What a P or B slice predicts from.
struct SliceCtx {
    p: bool,
    b: bool,
    lists: [Vec<RefPic>; 2],
    num_ref: [u32; 2],
    constrained: bool,
    /// transform_size_8x8_flag may be sent.
    t8x8: bool,
    /// Spatial (else temporal) direct prediction in B slices.
    spatial: bool,
    weights: Weights,
    /// Picture order count of the current picture and of its top and bottom fields.
    poc: i32,
    pocs: [i32; 2],
}

impl SliceCtx {
    /// Reference `ref_idx` of `list`: the frame, and for field macroblocks (`field` = their parity, 0 top) the
    /// parity of the field used. Field macroblocks index fields: frame ref_idx / 2, the same parity first.
    fn pic(&self, list: usize, ref_idx: i32, field: Option<usize>) -> Result<(&RefPic, Option<usize>)> {
        let (i, parity) = match field {
            Some(p) => (ref_idx >> 1, Some(p ^ (ref_idx & 1) as usize)),
            None => (ref_idx, None),
        };
        let pic = self.lists[list].get(i as usize).ok_or_else(|| bad("H.264: reference picture is missing"))?;
        Ok((pic, parity))
    }

    /// Identity of the picture referenced (see `ref_key`).
    fn id(&self, list: usize, ref_idx: i32, field: Option<usize>) -> Result<u32> {
        let (pic, parity) = self.pic(list, ref_idx, field)?;
        Ok(ref_key(pic.id, parity))
    }

    /// Weights of a block predicted from references `refs` (-1: list unused), per plane; None is plain averaging.
    fn weights(&self, refs: [i8; 2], field: Option<usize>) -> [PlaneWeight; 3] {
        match &self.weights {
            Weights::Default => [None; 3],
            Weights::Implicit => {
                if refs[0] < 0 || refs[1] < 0 {
                    return [None; 3];
                }
                let (Ok((p0, f0)), Ok((p1, f1))) =
                    (self.pic(0, refs[0] as i32, field), self.pic(1, refs[1] as i32, field))
                else {
                    return [None; 3];
                };
                // Field macroblocks weigh by the distances between fields (8.4.3).
                let poc = |p: &RefPic, f: Option<usize>| f.map_or(p.poc, |f| p.pocs[f]);
                let cur = field.map_or(self.poc, |f| self.pocs[f]);
                let td = (poc(p1, f1) - poc(p0, f0)).clamp(-128, 127);
                let mut w1 = 32;
                if td != 0 && p0.long.is_none() && p1.long.is_none() {
                    let tb = (cur - poc(p0, f0)).clamp(-128, 127);
                    let tx = (16384 + (td / 2).abs()) / td;
                    let dsf = ((tb * tx + 32) >> 6).clamp(-1024, 1023) >> 2;
                    if (-64..=128).contains(&dsf) {
                        w1 = dsf;
                    }
                }
                [Some((5, 64 - w1, w1, 0, 0)); 3]
            }
            Weights::Explicit { denom, table } => {
                // Field macroblocks use the weights of the frame holding the field.
                let shift = field.is_some() as u32;
                let e = |x: usize| {
                    if refs[x] >= 0 {
                        table[x].get((refs[x] >> shift) as usize).copied().unwrap_or_default()
                    } else {
                        Default::default()
                    }
                };
                let (e0, e1) = (e(0), e(1));
                core::array::from_fn(|c| Some((denom[(c > 0) as usize], e0[c].0, e1[c].0, e0[c].1, e1[c].1)))
            }
        }
    }
}

/// Identity of a reference picture in the per-block reference grid: frame id and, for a field, its parity, so that
/// deblocking tells fields of one frame apart.
fn ref_key(id: u32, parity: Option<usize>) -> u32 {
    id << 2 | parity.map_or(3, |p| 1 + p as u32)
}

/// Combines the list 0 and list 1 predictions `a` and `b` of one sample (8.4.2.3).
fn weigh(a: i32, b: i32, used: [bool; 2], w: PlaneWeight) -> u8 {
    clip(match (used, w) {
        ([true, true], None) => (a + b + 1) >> 1,
        ([true, true], Some((l, w0, w1, o0, o1))) => ((a * w0 + b * w1 + (1 << l)) >> (l + 1)) + ((o0 + o1 + 1) >> 1),
        (_, None) => {
            if used[0] {
                a
            } else {
                b
            }
        }
        (_, Some((l, w0, w1, o0, o1))) => {
            let (p, w, o) = if used[0] { (a, w0, o0) } else { (b, w1, o1) };
            if l >= 1 { ((p * w + (1 << (l - 1))) >> l) + o } else { p * w + o }
        }
    })
}

/// pred_weight_table (7.3.3.2).
fn pred_weights(r: &mut Rbsp, num_ref: [u32; 2], lists: usize) -> Result<Weights> {
    let denom = [r.ue()?, r.ue()?];
    if denom[0] > 7 || denom[1] > 7 {
        return Err(bad("H.264: weight denominator"));
    }
    let mut table = [Vec::new(), Vec::new()];
    let pair = |r: &mut Rbsp| -> Result<(i32, i32)> {
        let (w, o) = (r.se()?, r.se()?);
        if !(-128..=127).contains(&w) || !(-128..=127).contains(&o) {
            return Err(bad("H.264: prediction weight"));
        }
        Ok((w, o))
    };
    for x in 0..lists {
        for _ in 0..num_ref[x] {
            let mut e = [(1 << denom[0], 0), (1 << denom[1], 0), (1 << denom[1], 0)];
            if r.flag()? {
                e[0] = pair(r)?;
            }
            if r.flag()? {
                e[1] = pair(r)?;
                e[2] = pair(r)?;
            }
            table[x].push(e);
        }
    }
    Ok(Weights::Explicit { denom, table })
}

/// Reference marking read from a slice header, applied once its picture is complete.
#[derive(Clone, Default)]
struct Marking {
    reference: bool,
    idr: bool,
    /// long_term_reference_flag of an IDR picture.
    long_term: bool,
    adaptive: bool,
    /// memory_management_control_operation and its one or two arguments.
    ops: Vec<(u32, u32, u32)>,
}

struct Frame {
    sps: Sps,
    /// Macroblock-adaptive frame/field coding: macroblocks come in vertical pairs, each pair frame or field coded.
    mbaff: bool,
    chroma_offset: [i32; 2],
    /// Level scale weights of the current slice (see `weight_scales`).
    w4: [[i32; 16]; 6],
    w8: [[i32; 64]; 2],
    planes: [Vec<u8>; 3],
    mbs: Vec<Option<MbInfo>>,
    luma_nz: Vec<u8>,
    chroma_nz: [Vec<u8>; 2],
    modes: Vec<u8>,
    /// Per 4x4 luma block and list: motion vector (quarter samples), reference index and reference picture id.
    mv: Vec<[[i32; 2]; 2]>,
    ref_idx: Vec<[i8; 2]>,
    ref_id: Vec<[u32; 2]>,
    /// |mvd| per 4x4 block, list and component (CABAC context input).
    mvd: Vec<[[u8; 2]; 2]>,
    /// Blocks of the current macroblock whose motion is known, for neighbour lookups inside it.
    local: [bool; 16],
    decoded: usize,
    slices: u32,
    frame_num: u32,
    poc_lsb: u32,
    poc_msb: i32,
    frame_num_offset: i64,
    /// TopFieldOrderCnt, BottomFieldOrderCnt and PicOrderCnt.
    top: i32,
    bottom: i32,
    poc: i32,
    marking: Marking,
    /// Identifies this picture among the references, for deblocking decisions.
    id: u32,
}

#[derive(Clone, Copy, PartialEq)]
enum Shape {
    Plain,
    Upper16x8,
    Lower16x8,
    Left8x16,
    Right8x16,
}

/// List use (bit 0: list 0, bit 1: list 1) of the two partitions of B_X_Y_16x8 / 8x16 types, in mb_type order.
const B_PAIRS: [[u8; 2]; 9] = [[1, 1], [2, 2], [1, 2], [2, 1], [1, 3], [2, 3], [3, 1], [3, 2], [3, 3]];

impl IntraDecoder {
    pub fn new() -> Self {
        Self { sps: vec![None; 32], pps: vec![None; 256], ..Default::default() }
    }

    /// Active SPS (after the first parameter sets were seen).
    pub fn sps(&self) -> Option<&Sps> {
        self.sps.iter().flatten().next()
    }

    /// Decode an Annex-B byte stream; returns every picture, in output order.
    pub fn decode_annexb(&mut self, data: &[u8]) -> Result<Vec<Picture>> {
        for nal in split_annexb(data) {
            self.feed(nal)?;
        }
        let mut out = Vec::new();
        while let Some(p) = self.flush() {
            out.push(p);
        }
        Ok(out)
    }

    /// Decode length-prefixed (MP4 / avcC) sample data; returns the pictures that are due for output.
    pub fn decode_avcc_sample(&mut self, data: &[u8], length_size: usize) -> Result<Vec<Picture>> {
        let mut i = 0;
        while i + length_size <= data.len() {
            let mut n = 0usize;
            for k in 0..length_size {
                n = (n << 8) | data[i + k] as usize;
            }
            i += length_size;
            let end = (i + n).min(data.len());
            self.feed(&data[i..end])?;
            i = end;
        }
        Ok(self.ready.drain(..).collect())
    }

    /// End of stream: finishes a partially decoded picture (missing slices stay grey) and releases the pictures
    /// held for reordering. Returns them one per call, in output order, then None.
    pub fn flush(&mut self) -> Option<Picture> {
        self.close();
        self.drain();
        self.ready.pop_front()
    }

    /// Decode one NAL unit (header byte included, no start code).
    /// Returns a picture once one is due for output.
    pub fn decode_nal(&mut self, nal: &[u8]) -> Result<Option<Picture>> {
        self.feed(nal)?;
        Ok(self.ready.pop_front())
    }

    fn feed(&mut self, nal: &[u8]) -> Result<()> {
        let Some(&header) = nal.first() else { return Ok(()) };
        let ref_idc = header >> 5;
        let kind = header & 0x1F;
        let mut r = Rbsp::new(&nal[1..]);
        match kind {
            7 => {
                let (id, sps) = Sps::parse(&mut r)?;
                self.sps[id as usize] = Some(sps);
                Ok(())
            }
            8 => {
                let (id, pps) = Pps::parse(&mut r)?;
                self.pps[id as usize] = Some(pps);
                Ok(())
            }
            1 | 5 => self.slice(&mut r, kind == 5, ref_idc),
            9 => {
                // End of sequence / stream.
                self.close();
                Ok(())
            }
            10 | 11 => {
                self.close();
                self.drain();
                Ok(())
            }
            _ => Ok(()),
        }
    }

    /// Completes the current picture, if any of it was decoded.
    fn close(&mut self) {
        if let Some(f) = self.cur.take() {
            if f.decoded > 0 {
                self.complete(f);
            }
        }
    }

    /// Moves the waiting picture that comes first in output order to the ready queue.
    fn bump(&mut self) {
        if let Some(i) = (0..self.waiting.len()).min_by_key(|&i| (self.waiting[i].0, i)) {
            let (_, p) = self.waiting.remove(i);
            self.ready.push_back(p);
        }
    }

    fn drain(&mut self) {
        while !self.waiting.is_empty() {
            self.bump();
        }
    }

    /// Picture order count of a new picture: (TopFieldOrderCnt, BottomFieldOrderCnt, PicOrderCntMsb, FrameNumOffset) (8.2.1).
    #[allow(clippy::too_many_arguments)]
    fn picture_order(
        &self,
        sps: &Sps,
        idr: bool,
        ref_idc: u8,
        frame_num: u32,
        lsb: u32,
        delta_bottom: i32,
        delta: [i32; 2],
    ) -> (i32, i32, i32, i64) {
        let st = &self.poc;
        let (mut msb, mut offset) = (0, 0i64);
        let (top, bottom) = if sps.poc_type == 0 {
            let (pm, pl) = if idr { (0, 0) } else { (st.prev_msb, st.prev_lsb) };
            let max = 1i32 << sps.log2_max_poc_lsb;
            let lsb = lsb as i32;
            msb = if lsb < pl && pl - lsb >= max / 2 {
                pm.wrapping_add(max)
            } else if lsb > pl && lsb - pl > max / 2 {
                pm.wrapping_sub(max)
            } else {
                pm
            };
            let top = msb.wrapping_add(lsb);
            (top, top.wrapping_add(delta_bottom))
        } else {
            let max_frame_num = 1i64 << sps.log2_max_frame_num;
            offset = if idr {
                0
            } else if st.prev_frame_num > frame_num {
                st.prev_offset.wrapping_add(max_frame_num)
            } else {
                st.prev_offset
            };
            let abs = offset.wrapping_add(frame_num as i64);
            if sps.poc_type == 1 {
                let n = sps.ref_offsets.len() as i64;
                let mut abs = if n != 0 { abs } else { 0 };
                if ref_idc == 0 && abs > 0 {
                    abs -= 1;
                }
                let mut expected = 0i64;
                if abs > 0 {
                    let cycle: i64 = sps.ref_offsets.iter().map(|&o| o as i64).sum();
                    let (count, inside) = ((abs - 1) / n, (abs - 1) % n);
                    let part: i64 = sps.ref_offsets[..=inside as usize].iter().map(|&o| o as i64).sum();
                    expected = count.wrapping_mul(cycle).wrapping_add(part);
                }
                if ref_idc == 0 {
                    expected = expected.wrapping_add(sps.offset_non_ref as i64);
                }
                let top = expected.wrapping_add(delta[0] as i64);
                (top as i32, top.wrapping_add(sps.offset_top_bottom as i64 + delta[1] as i64) as i32)
            } else {
                let v = if idr { 0 } else { abs.wrapping_mul(2) - (ref_idc == 0) as i64 };
                (v as i32, v as i32)
            }
        };
        (top, bottom, msb, offset)
    }

    /// Finishes a picture: deblocking, reference marking, then into the output queue.
    fn complete(&mut self, mut f: Frame) {
        f.deblock();
        let m = std::mem::take(&mut f.marking);
        let mmco5 = m.adaptive && m.ops.iter().any(|o| o.0 == 5);
        if mmco5 {
            f.top -= f.poc;
            f.bottom -= f.poc;
            f.poc = 0;
        }
        if m.reference && f.sps.poc_type == 0 {
            (self.poc.prev_msb, self.poc.prev_lsb) = if mmco5 { (0, f.top) } else { (f.poc_msb, f.poc_lsb as i32) };
        }
        self.poc.prev_offset = if mmco5 { 0 } else { f.frame_num_offset };
        self.poc.prev_frame_num = if mmco5 { 0 } else { f.frame_num };
        if m.idr || mmco5 {
            self.drain();
        }
        let pic = finish(&f);
        let (poc, reorder) = (f.poc, f.sps.reorder);
        if m.reference {
            let max_frame_num = 1u32 << f.sps.log2_max_frame_num;
            let wrap = |n: u32| if n > f.frame_num { n as i64 - max_frame_num as i64 } else { n as i64 };
            let mut frame_num = f.frame_num;
            let mut current_long = None;
            let pic_num = |diff: u32| f.frame_num as i64 - (diff as i64 + 1);
            if m.idr {
                self.dpb.clear();
                self.max_long = m.long_term.then_some(0);
                current_long = self.max_long;
            } else if m.adaptive {
                // 8.2.5.4
                for &(op, a, b) in &m.ops {
                    match op {
                        1 => self.dpb.retain(|r| r.long.is_some() || wrap(r.frame_num) != pic_num(a)),
                        2 => self.dpb.retain(|r| r.long != Some(a)),
                        3 => {
                            self.dpb.retain(|r| r.long != Some(b));
                            if let Some(r) =
                                self.dpb.iter_mut().find(|r| r.long.is_none() && wrap(r.frame_num) == pic_num(a))
                            {
                                r.long = Some(b);
                            }
                        }
                        4 => {
                            self.max_long = a.checked_sub(1);
                            let max = self.max_long;
                            self.dpb.retain(|r| r.long.is_none_or(|l| max.is_some_and(|m| l <= m)));
                        }
                        5 => {
                            self.dpb.clear();
                            self.max_long = None;
                            frame_num = 0;
                        }
                        6 => {
                            self.dpb.retain(|r| r.long != Some(a));
                            current_long = Some(a);
                        }
                        _ => {}
                    }
                }
            } else if self.dpb.len() >= f.sps.max_refs.max(1) as usize {
                // Sliding window: the short-term reference with the smallest FrameNumWrap goes.
                if let Some(oldest) = (0..self.dpb.len())
                    .filter(|&i| self.dpb[i].long.is_none())
                    .min_by_key(|&i| wrap(self.dpb[i].frame_num))
                {
                    self.dpb.remove(oldest);
                }
            }
            let max = f.sps.max_refs.max(1) as usize;
            let field = f.mbs.iter().map(|m| m.is_some_and(|m| m.field)).collect();
            let motion = Rc::new(Motion { mv: f.mv, ref_idx: f.ref_idx, ref_id: f.ref_id, field });
            self.dpb.push(RefPic {
                id: f.id,
                frame_num,
                long: current_long,
                poc,
                pocs: [f.top, f.bottom],
                planes: Rc::new(f.planes),
                motion,
            });
            while self.dpb.len() > max {
                let i = (0..self.dpb.len()).find(|&i| self.dpb[i].long.is_none()).unwrap_or(0);
                self.dpb.remove(i);
            }
        }
        self.waiting.push((poc, pic));
        while self.waiting.len() > reorder {
            self.bump();
        }
    }

    fn slice(&mut self, r: &mut Rbsp, idr: bool, ref_idc: u8) -> Result<()> {
        let first_mb = r.ue()? as usize;
        let slice_type = r.ue()? % 5;
        if slice_type > 2 {
            return Err(unsupported("H.264: switching slices"));
        }
        let (p, b) = (slice_type == 0, slice_type == 1);
        let pps = self.pps.get(r.ue()? as usize).cloned().flatten().ok_or_else(|| bad("H.264: missing PPS"))?;
        let sps = self.sps[pps.sps_id as usize].clone().ok_or_else(|| bad("H.264: missing SPS"))?;
        let frame_num = r.bits(sps.log2_max_frame_num)?;
        if !sps.frame_mbs_only && r.flag()? {
            return Err(unsupported("H.264: field pictures"));
        }
        let mbaff = sps.mbaff;
        if idr {
            r.ue()?;
        }
        let (mut poc_lsb, mut delta_bottom, mut delta) = (0, 0, [0; 2]);
        if sps.poc_type == 0 {
            poc_lsb = r.bits(sps.log2_max_poc_lsb)?;
            if pps.bottom_field_pic_order {
                delta_bottom = r.se()?;
            }
        } else if sps.poc_type == 1 && !sps.delta_pic_order_always_zero {
            delta[0] = r.se()?;
            if pps.bottom_field_pic_order {
                delta[1] = r.se()?;
            }
        }
        if pps.redundant_pic_cnt && r.ue()? > 0 {
            // redundant slice: primary already decoded
            return Ok(());
        }

        // New picture? Its order count is needed for the B reference lists below.
        let new_pic = match &self.cur {
            None => true,
            Some(f) => {
                first_mb == 0
                    || f.frame_num != frame_num
                    || f.poc_lsb != poc_lsb
                    || f.sps.mb_w != sps.mb_w
                    || f.sps.mb_h != sps.mb_h
            }
        };
        if new_pic {
            self.close();
            let (top, bottom, poc_msb, frame_num_offset) =
                self.picture_order(&sps, idr, ref_idc, frame_num, poc_lsb, delta_bottom, delta);
            let poc = top.min(bottom);
            let n = sps.mb_w * sps.mb_h;
            self.cur = Some(Frame {
                planes: [vec![128; n * 256], vec![128; n * 64], vec![128; n * 64]],
                mbs: vec![None; n],
                luma_nz: vec![0; n * 16],
                chroma_nz: [vec![0; n * 4], vec![0; n * 4]],
                modes: vec![2; n * 16],
                mv: vec![[[0, 0]; 2]; n * 16],
                ref_idx: vec![[-1, -1]; n * 16],
                ref_id: vec![[NO_REF; 2]; n * 16],
                mvd: vec![[[0; 2]; 2]; n * 16],
                local: [false; 16],
                decoded: 0,
                slices: 0,
                frame_num,
                poc_lsb,
                poc_msb,
                frame_num_offset,
                top,
                bottom,
                poc,
                chroma_offset: pps.chroma_qp_offset,
                w4: [[16; 16]; 6],
                w8: [[16; 64]; 2],
                sps: sps.clone(),
                mbaff,
                marking: Marking::default(),
                id: self.next_id,
            });
            // Ids leave room for the parity bits of `ref_key`.
            self.next_id = (self.next_id + 1) % (1 << 29);
        }
        let (cur_poc, cur_pocs) = self.cur.as_ref().map_or((0, [0; 2]), |f| (f.poc, [f.top, f.bottom]));

        let spatial = b && r.flag()?;
        let mut ctx = SliceCtx {
            p,
            b,
            lists: [Vec::new(), Vec::new()],
            num_ref: [0; 2],
            constrained: pps.constrained_intra,
            t8x8: pps.transform_8x8,
            spatial,
            weights: Weights::Default,
            poc: cur_poc,
            pocs: cur_pocs,
        };
        if p || b {
            ctx.num_ref = [pps.num_ref_l0, if b { pps.num_ref_l1 } else { 0 }];
            if r.flag()? {
                ctx.num_ref[0] = r.ue()? + 1;
                if b {
                    ctx.num_ref[1] = r.ue()? + 1;
                }
            }
            if ctx.num_ref[0] > 16 || ctx.num_ref[1] > 16 {
                return Err(bad("H.264: num_ref_idx_active"));
            }
            let max_frame_num = 1i64 << sps.log2_max_frame_num;
            let wrap = |n: u32| if n > frame_num { n as i64 - max_frame_num } else { n as i64 };
            // Initial lists (8.2.4.2): P by descending frame number; B by order count around the current picture.
            // Long-term references follow the short-term ones, by LongTermPicNum.
            let (mut short, mut long): (Vec<RefPic>, Vec<RefPic>) =
                self.dpb.iter().cloned().partition(|r| r.long.is_none());
            long.sort_by_key(|r| r.long);
            let mut init = [Vec::new(), Vec::new()];
            if p {
                short.sort_by_key(|r| std::cmp::Reverse(wrap(r.frame_num)));
                init[0] = [short, long].concat();
            } else {
                let (mut before, mut after): (Vec<RefPic>, Vec<RefPic>) =
                    short.into_iter().partition(|r| r.poc < cur_poc);
                before.sort_by_key(|r| std::cmp::Reverse(r.poc));
                after.sort_by_key(|r| r.poc);
                init[0] = [&before[..], &after[..], &long[..]].concat();
                init[1] = [after, before, long].concat();
                if init[1].len() > 1 && init[0].iter().map(|r| r.id).eq(init[1].iter().map(|r| r.id)) {
                    init[1].swap(0, 1);
                }
            }
            for (x, list) in init.into_iter().enumerate().take(1 + b as usize) {
                let n = ctx.num_ref[x] as usize;
                let mut list = list;
                list.truncate(n);
                if r.flag()? {
                    // ref_pic_list_modification (8.2.4.3.1), short-term pictures only.
                    let mut pred = frame_num as i64;
                    let mut idx = 0usize;
                    loop {
                        let op = r.ue()?;
                        if op == 3 {
                            break;
                        }
                        if op > 2 {
                            return Err(bad("H.264: modification_of_pic_nums_idc"));
                        }
                        if idx >= n {
                            return Err(bad("H.264: too many list modifications"));
                        }
                        let found = if op == 2 {
                            let long_num = r.ue()?;
                            self.dpb.iter().find(|r| r.long == Some(long_num))
                        } else {
                            let diff = r.ue()? as i64 + 1;
                            let mut no_wrap = if op == 0 { pred - diff } else { pred + diff };
                            if no_wrap < 0 {
                                no_wrap += max_frame_num;
                            } else if no_wrap >= max_frame_num {
                                no_wrap -= max_frame_num;
                            }
                            pred = no_wrap;
                            let pic_num = if no_wrap > frame_num as i64 { no_wrap - max_frame_num } else { no_wrap };
                            self.dpb.iter().find(|r| r.long.is_none() && wrap(r.frame_num) == pic_num)
                        };
                        let pic = found.cloned().ok_or_else(|| bad("H.264: reordered picture is missing"))?;
                        let id = pic.id;
                        list.insert(idx.min(list.len()), pic);
                        idx += 1;
                        let at = idx.min(list.len());
                        let tail: Vec<RefPic> = list.drain(at..).filter(|r| r.id != id).collect();
                        list.extend(tail);
                        list.truncate(n);
                    }
                }
                ctx.lists[x] = list;
            }
            if (p && pps.weighted_p) || (b && pps.weighted_b == 1) {
                ctx.weights = pred_weights(r, ctx.num_ref, 1 + b as usize)?;
            } else if b && pps.weighted_b == 2 {
                ctx.weights = Weights::Implicit;
            }
        }
        let mut marking = Marking { reference: ref_idc != 0, idr, ..Default::default() };
        if ref_idc != 0 {
            if idr {
                // no_output_of_prior_pics_flag
                r.flag()?;
                marking.long_term = r.flag()?;
            } else if r.flag()? {
                marking.adaptive = true;
                loop {
                    let op = r.ue()?;
                    match op {
                        0 => break,
                        1 | 2 | 4 | 6 => marking.ops.push((op, r.ue()?, 0)),
                        3 => marking.ops.push((3, r.ue()?, r.ue()?)),
                        5 => marking.ops.push((5, 0, 0)),
                        _ => return Err(bad("H.264: mmco")),
                    }
                    if marking.ops.len() > 66 {
                        return Err(bad("H.264: too many mmco operations"));
                    }
                }
            }
        }
        let mut init_table = 0;
        if pps.cabac && (p || b) {
            init_table = r.ue()? as usize + 1;
            if init_table > 3 {
                return Err(bad("H.264: cabac_init_idc"));
            }
        }
        let mut qp = pps.init_qp + r.se()?;
        if !(0..=51).contains(&qp) {
            return Err(bad("H.264: slice qp"));
        }
        let (mut filter_idc, mut alpha_off, mut beta_off) = (0, 0, 0);
        if pps.deblocking_control {
            filter_idc = r.ue()?;
            if filter_idc != 1 {
                alpha_off = r.se()? * 2;
                beta_off = r.se()? * 2;
            }
        }

        let f = self.cur.as_mut().ok_or_else(|| bad("H.264: no picture"))?;
        (f.w4, f.w8) = weight_scales(&sps, &pps);
        f.chroma_offset = pps.chroma_qp_offset;
        f.marking = marking;
        f.slices += 1;
        let mut info =
            MbInfo { slice: f.slices, qp, intra: true, filter_idc, alpha_off, beta_off, ..Default::default() };
        let total = f.mbs.len();
        let mb_w = f.sps.mb_w;
        let mut sx = Sx { r, cabac: None, last_dqp: 0 };
        let mut addr = if mbaff { first_mb * 2 } else { first_mb };
        if addr >= total {
            return Err(bad("H.264: macroblock address out of range"));
        }
        // MBAFF: a pair that does not say whether it is field coded follows the pair on its left, else the one above
        // (7.4.4); `info.field` carries the last pair's flag along the row.
        let row_start = |f: &Frame, addr: usize, info: &mut MbInfo| {
            if mbaff && addr.is_multiple_of(2) && (addr / 2).is_multiple_of(mb_w) {
                info.field = f.pair_field(addr, 0, -1, info.slice).unwrap_or(false);
            }
        };
        if pps.cabac {
            sx.r.align();
            sx.cabac = Some(Cabac::new(&mut *sx.r, qp, init_table)?);
            let mut next_skip = None;
            loop {
                if addr >= total {
                    return Err(bad("H.264: macroblock address out of range"));
                }
                let top = addr % 2 == 0;
                row_start(f, addr, &mut info);
                let slot = f.slot(addr);
                if mbaff {
                    f.mbs[slot] = Some(info);
                }
                let skip = match (p || b, top, next_skip.take()) {
                    (false, ..) => false,
                    (true, false, Some(s)) => s,
                    _ => f.read_skip(&mut sx, addr, info.slice, b)?,
                };
                if mbaff && top {
                    if skip {
                        // A skipped top macroblock takes the pair's field flag from the bottom one: read ahead.
                        f.mbs[slot] = Some(MbInfo { skip: true, intra: false, ..info });
                        let bottom = f.slot(addr + 1);
                        f.mbs[bottom] = Some(info);
                        let s = f.read_skip(&mut sx, addr + 1, info.slice, b)?;
                        f.mbs[bottom] = None;
                        if !s {
                            info.field = f.read_field(&mut sx, addr, info.slice)?;
                        }
                        next_skip = Some(s);
                    } else {
                        info.field = f.read_field(&mut sx, addr, info.slice)?;
                        f.mbs[slot] = Some(info);
                    }
                }
                if skip {
                    f.skip_mb(addr, qp, info, &ctx)?;
                    sx.last_dqp = 0;
                } else {
                    f.decode_mb(&mut sx, addr, &mut qp, info, &ctx)?;
                }
                f.decoded += 1;
                addr += 1;
                // end_of_slice_flag follows whole pairs in MBAFF frames.
                if !(mbaff && top) && sx.terminate()? {
                    break;
                }
            }
        } else {
            let mut more = true;
            while more {
                if p || b {
                    let skip = sx.r.ue()? as usize;
                    for k in 0..skip {
                        if addr >= total {
                            return Err(bad("H.264: macroblock address out of range"));
                        }
                        row_start(f, addr, &mut info);
                        // A run ending on a top macroblock: the bottom one follows, with the pair's field flag.
                        if mbaff && addr % 2 == 0 && k + 1 == skip && sx.r.more_data() {
                            info.field = sx.r.flag()?;
                        }
                        f.skip_mb(addr, qp, info, &ctx)?;
                        f.decoded += 1;
                        addr += 1;
                    }
                    if skip > 0 && !sx.r.more_data() {
                        break;
                    }
                }
                if addr >= total {
                    return Err(bad("H.264: macroblock address out of range"));
                }
                if mbaff {
                    row_start(f, addr, &mut info);
                    if addr % 2 == 0 {
                        info.field = sx.r.flag()?;
                    }
                    let slot = f.slot(addr);
                    f.mbs[slot] = Some(info);
                }
                f.decode_mb(&mut sx, addr, &mut qp, info, &ctx)?;
                f.decoded += 1;
                addr += 1;
                more = sx.r.more_data();
            }
        }
        if f.decoded >= total {
            self.close();
        }
        Ok(())
    }
}

/// Six-tap filter of the luma interpolation.
fn tap(a: i32, b: i32, c: i32, d: i32, e: i32, f: i32) -> i32 {
    a - 5 * b + 20 * c + 20 * d - 5 * e + f
}

/// One luma sample at quarter-sample position (`x`, `y`) + (`fx`, `fy`)/4 (8.4.2.2.1) of a `w` x `h` picture whose
/// lines start at `off` in `plane`, `stride` apart.
#[allow(clippy::too_many_arguments)]
fn luma_block(
    plane: &[u8],
    off: usize,
    stride: usize,
    w: usize,
    h: usize,
    x: i32,
    y: i32,
    fx: i32,
    fy: i32,
) -> [i32; 16] {
    if fx == 0 && fy == 0 && x >= 0 && y >= 0 && x as usize + 4 <= w && y as usize + 4 <= h {
        let first = off + y as usize * stride + x as usize;
        return std::array::from_fn(|k| i32::from(plane[first + (k / 4) * stride + k % 4]));
    }
    let mut window = [0i32; 81];
    let (left, top) = (x - 2, y - 2);
    if left >= 0 && top >= 0 && left as usize + 9 <= w && top as usize + 9 <= h {
        for (row, line) in window.chunks_exact_mut(9).enumerate() {
            let from = off + (top as usize + row) * stride + left as usize;
            for (value, &sample) in line.iter_mut().zip(&plane[from..from + 9]) {
                *value = i32::from(sample);
            }
        }
    } else {
        for (row, line) in window.chunks_exact_mut(9).enumerate() {
            let at = off + (top + row as i32).clamp(0, h as i32 - 1) as usize * stride;
            for (column, value) in line.iter_mut().enumerate() {
                *value = i32::from(plane[at + (left + column as i32).clamp(0, w as i32 - 1) as usize]);
            }
        }
    }
    let g = |x: i32, y: i32| window[((y + 2) * 9 + x + 2) as usize];
    if fx == 0 && fy == 0 {
        return std::array::from_fn(|k| g((k % 4) as i32, (k / 4) as i32));
    }
    let mut across = [[0i32; 4]; 9];
    if fx != 0 {
        for (row, line) in across.iter_mut().enumerate() {
            let y = row as i32 - 2;
            for (column, value) in line.iter_mut().enumerate() {
                let x = column as i32;
                *value = tap(g(x - 2, y), g(x - 1, y), g(x, y), g(x + 1, y), g(x + 2, y), g(x + 3, y));
            }
        }
    }
    let b1 = |x: i32, y: i32| across[(y + 2) as usize][x as usize];
    let h1 = |x: i32, y: i32| tap(g(x, y - 2), g(x, y - 1), g(x, y), g(x, y + 1), g(x, y + 2), g(x, y + 3));
    let b = |x: i32, y: i32| clip((b1(x, y) + 16) >> 5) as i32;
    let hh = |x: i32, y: i32| clip((h1(x, y) + 16) >> 5) as i32;
    let j = |x: i32, y: i32| {
        clip((tap(b1(x, y - 2), b1(x, y - 1), b1(x, y), b1(x, y + 1), b1(x, y + 2), b1(x, y + 3)) + 512) >> 10) as i32
    };
    let avg = |a: i32, b: i32| (a + b + 1) >> 1;
    std::array::from_fn(|k| {
        let (x, y) = ((k % 4) as i32, (k / 4) as i32);
        match (fx, fy) {
            (0, 0) => g(x, y),
            (0, 1) => avg(g(x, y), hh(x, y)),
            (0, 2) => hh(x, y),
            (0, 3) => avg(g(x, y + 1), hh(x, y)),
            (1, 0) => avg(g(x, y), b(x, y)),
            (2, 0) => b(x, y),
            (3, 0) => avg(g(x + 1, y), b(x, y)),
            (1, 1) => avg(b(x, y), hh(x, y)),
            (3, 1) => avg(b(x, y), hh(x + 1, y)),
            (1, 3) => avg(hh(x, y), b(x, y + 1)),
            (3, 3) => avg(hh(x + 1, y), b(x, y + 1)),
            (2, 1) => avg(b(x, y), j(x, y)),
            (2, 2) => j(x, y),
            (2, 3) => avg(j(x, y), b(x, y + 1)),
            (1, 2) => avg(hh(x, y), j(x, y)),
            _ => avg(j(x, y), hh(x + 1, y)),
        }
    })
}

impl Frame {
    /// Column and row of macroblock `addr` in the picture's macroblock grid, which every per-macroblock and per-block
    /// array follows. MBAFF frames number macroblocks pair by pair, top then bottom.
    fn pos(&self, addr: usize) -> (usize, usize) {
        let w = self.sps.mb_w;
        if self.mbaff {
            let p = addr / 2;
            (p % w, (p / w) * 2 + addr % 2)
        } else {
            (addr % w, addr / w)
        }
    }

    /// Index of macroblock `addr` in the macroblock grid.
    fn slot(&self, addr: usize) -> usize {
        if self.mbaff {
            let (x, y) = self.pos(addr);
            y * self.sps.mb_w + x
        } else {
            addr
        }
    }

    /// The macroblock in grid slot `s` is a field macroblock.
    fn field(&self, s: usize) -> bool {
        self.mbaff && self.mbs[s].is_some_and(|m| m.field)
    }

    /// Sample index of the upper-left sample of macroblock `addr` and the distance between its rows, in a plane
    /// with `n` samples per macroblock side (16 luma, 8 chroma): field macroblocks take every other line of their pair.
    fn origin(&self, addr: usize, n: usize) -> (usize, usize) {
        let w = self.sps.mb_w * n;
        let (mx, my) = self.pos(addr);
        if self.field(my * self.sps.mb_w + mx) {
            (((my & !1) * n + (my & 1)) * w + mx * n, 2 * w)
        } else {
            (my * n * w + mx * n, w)
        }
    }

    /// The neighbouring location (`x`, `y`) of macroblock `addr`, relative to its upper-left sample, with `n` samples
    /// per macroblock side (16 luma, 8 chroma) (6.4.12): the grid slot of the macroblock holding it and the location
    /// inside that macroblock. None when that macroblock is outside the picture or the slice or not decoded yet.
    fn locate(&self, addr: usize, x: isize, y: isize, n: isize, slice: u32) -> Option<(usize, usize, usize)> {
        let w = self.sps.mb_w;
        if y >= n || (x >= n && y >= 0) {
            return None;
        }
        let wrap = |v: isize| ((v + n) % n) as usize;
        let avail = |s: usize| matches!(self.mbs[s], Some(m) if slice == ANY_SLICE || m.slice == slice);
        let inside = x >= 0 && x < n;
        if !self.mbaff {
            if inside && y >= 0 {
                return Some((addr, x as usize, y as usize));
            }
            let mx = (addr % w) as isize + if x < 0 { -1 } else { (x >= n) as isize };
            let my = (addr / w) as isize - (y < 0) as isize;
            if mx < 0 || my < 0 || mx >= w as isize {
                return None;
            }
            let s = my as usize * w + mx as usize;
            return avail(s).then(|| (s, wrap(x), wrap(y)));
        }
        let cur = self.slot(addr);
        if inside && y >= 0 {
            return Some((cur, x as usize, y as usize));
        }
        // Table 6-4: the neighbouring pair (dx, dy), then the macroblock of that pair (0 top, 1 bottom) and row yM.
        let (top, frame) = (addr.is_multiple_of(2), !self.field(cur));
        let (dx, dy) = match (x < 0, y < 0) {
            (true, true) => (-1, if frame && !top { 0 } else { -1 }),
            (true, false) => (-1, 0),
            _ if frame && !top => {
                if x >= n {
                    return None;
                }
                (0, 0)
            }
            _ => ((x >= n) as isize, -1),
        };
        let (qx, qy) = (((addr / 2) % w) as isize + dx, ((addr / 2) / w) as isize + dy);
        if qx < 0 || qy < 0 || qx >= w as isize {
            return None;
        }
        let pair = qy as usize * 2 * w + qx as usize;
        if !avail(pair) {
            return None;
        }
        let xf = !self.field(pair);
        let h = n / 2;
        let (m, ym) = match (x < 0, y < 0) {
            (true, true) => match (frame, top) {
                (true, false) if !xf => (1, (y + n) >> 1),
                (true, false) => (0, y),
                (false, true) if xf => (1, 2 * y),
                (false, true) => (0, y),
                _ => (1, y),
            },
            (true, false) => match (frame, top, xf) {
                (true, true, true) => (0, y),
                (true, true, false) => (y % 2, y >> 1),
                (true, false, true) => (1, y),
                (true, false, false) => (y % 2, (y + n) >> 1),
                (false, true, true) if y < h => (0, y << 1),
                (false, true, true) => (1, (y << 1) - n),
                (false, false, true) if y < h => (0, (y << 1) + 1),
                (false, false, true) => (1, (y << 1) + 1 - n),
                (false, true, false) => (0, y),
                (false, false, false) => (1, y),
            },
            _ => match (frame, top) {
                (true, false) => (0, y),
                (false, true) if xf => (1, 2 * y),
                (false, true) => (0, y),
                _ => (1, y),
            },
        };
        Some((pair + m as usize * w, wrap(x), wrap(ym)))
    }

    /// Index, in a grid with `per` blocks per macroblock side, of the block holding location (`x`, `y`) of the
    /// macroblock in slot `s` (`n` samples per side).
    fn grid(&self, s: usize, x: usize, y: usize, per: usize, n: usize) -> usize {
        let w = self.sps.mb_w;
        let b = n / per;
        ((s / w) * per + y / b) * w * per + (s % w) * per + x / b
    }

    /// The macroblock holding neighbouring luma location (`x`, `y`) of `addr`, when available: (-1, 0) is A, (0, -1) B.
    fn mb_n(&self, addr: usize, x: isize, y: isize, slice: u32) -> Option<MbInfo> {
        self.locate(addr, x, y, 16, slice).and_then(|(s, ..)| self.mbs[s])
    }

    /// Luma location (`x`, `y`) of `addr` is available for intra prediction: in the slice, and intra when
    /// constrained intra prediction is on.
    fn avail_intra(&self, addr: usize, x: isize, y: isize, slice: u32, constrained: bool) -> bool {
        self.locate(addr, x, y, 16, slice).is_some_and(|(s, ..)| !constrained || self.mbs[s].is_some_and(|m| m.intra))
    }

    /// nC of 4x4 block (`bx`, `by`) of `addr` from its left and upper neighbours in a total-coefficient grid with
    /// `per` blocks per macroblock side.
    #[allow(clippy::too_many_arguments)]
    fn nc(&self, addr: usize, grid: &[u8], per: usize, bx: usize, by: usize, slice: u32) -> i32 {
        let n = (per * 4) as isize;
        let get = |x: isize, y: isize| {
            self.locate(addr, x, y, n, slice).map(|(s, x, y)| grid[self.grid(s, x, y, per, n as usize)] as i32)
        };
        let (x, y) = ((bx * 4) as isize, (by * 4) as isize);
        match (get(x - 1, y), get(x, y - 1)) {
            (Some(a), Some(b)) => (a + b + 1) >> 1,
            (Some(a), None) => a,
            (None, Some(b)) => b,
            (None, None) => 0,
        }
    }

    /// Motion in `list` of neighbouring luma location (`x`, `y`) of macroblock `addr`: None when not available,
    /// reference index -1 for intra blocks and unused lists (8.4.1.3.2). Between frame and field macroblocks of
    /// MBAFF frames, vertical vectors and reference indices are converted to the current macroblock's units.
    fn neighbour(&self, addr: usize, x: isize, y: isize, slice: u32, list: usize) -> Option<(i32, [i32; 2])> {
        let (s, xw, yw) = self.locate(addr, x, y, 16, slice)?;
        let cur = self.slot(addr);
        if s == cur && !self.local[(yw / 4) * 4 + xw / 4] {
            return None;
        }
        let i = self.grid(s, xw, yw, 4, 16);
        let (mut r, mut mv) = (self.ref_idx[i][list] as i32, self.mv[i][list]);
        if self.mbaff && r >= 0 {
            match (self.field(cur), self.field(s)) {
                (true, false) => {
                    mv[1] /= 2;
                    r *= 2;
                }
                (false, true) => {
                    mv[1] *= 2;
                    r >>= 1;
                }
                _ => {}
            }
        }
        Some((r, mv))
    }

    /// Motion vector prediction in `list` for a partition at 4x4 block (`bx`, `by`) of `addr`, `w` blocks across (8.4.1.3).
    #[allow(clippy::too_many_arguments)]
    fn predict_mv(
        &self,
        addr: usize,
        bx: usize,
        by: usize,
        w: usize,
        ref_idx: i32,
        shape: Shape,
        slice: u32,
        list: usize,
    ) -> [i32; 2] {
        let (x, y) = ((bx * 4) as isize, (by * 4) as isize);
        let a = self.neighbour(addr, x - 1, y, slice, list);
        let b = self.neighbour(addr, x, y - 1, slice, list);
        let c = self
            .neighbour(addr, x + 4 * w as isize, y - 1, slice, list)
            .or_else(|| self.neighbour(addr, x - 1, y - 1, slice, list));
        let get = |n: Option<(i32, [i32; 2])>| n.unwrap_or((-1, [0, 0]));
        let ((ra, ma), (rb, mb), (rc, mc)) = (get(a), get(b), get(c));
        match shape {
            Shape::Upper16x8 if rb == ref_idx => return mb,
            Shape::Lower16x8 if ra == ref_idx => return ma,
            Shape::Left8x16 if ra == ref_idx => return ma,
            Shape::Right8x16 if rc == ref_idx => return mc,
            _ => {}
        }
        let ((rb, mb), (rc, mc)) =
            if b.is_none() && c.is_none() && a.is_some() { ((ra, ma), (ra, ma)) } else { ((rb, mb), (rc, mc)) };
        let same = [ra == ref_idx, rb == ref_idx, rc == ref_idx];
        if same.iter().filter(|&&s| s).count() == 1 {
            return if same[0] {
                ma
            } else if same[1] {
                mb
            } else {
                mc
            };
        }
        let med = |a: i32, b: i32, c: i32| a.max(b).min(a.min(b).max(c));
        [med(ma[0], mb[0], mc[0]), med(ma[1], mb[1], mc[1])]
    }

    /// Records the motion of both lists for `w` x `h` 4x4 blocks from (`bx`, `by`) in macroblock (`mx`, `my`).
    #[allow(clippy::too_many_arguments)]
    fn set_motion(&mut self, mx: usize, my: usize, bx: usize, by: usize, w: usize, h: usize, m: [ListMotion; 2]) {
        let gw = self.sps.mb_w * 4;
        for y in by..by + h {
            for x in bx..bx + w {
                let i = (my * 4 + y) * gw + mx * 4 + x;
                self.mv[i] = [m[0].2, m[1].2];
                self.ref_idx[i] = [m[0].0, m[1].0];
                self.ref_id[i] = [m[0].1, m[1].1];
                self.local[y * 4 + x] = true;
            }
        }
    }

    /// Inter prediction of the whole macroblock from the motion recorded for its 4x4 blocks. Field macroblocks
    /// predict from the fields of the reference frames, in field lines.
    fn motion_compensate(&mut self, addr: usize, ctx: &SliceCtx) -> Result<()> {
        let mb_w = self.sps.mb_w;
        let (w, h) = (mb_w * 16, self.sps.mb_h * 16);
        let (cw, ch) = (w / 2, h / 2);
        let gw = mb_w * 4;
        let (mx, my) = self.pos(addr);
        let field = self.field(my * mb_w + mx).then_some(my & 1);
        let (base, ls) = self.origin(addr, 16);
        let (cbase, cls) = self.origin(addr, 8);
        // Upper-left luma sample of the macroblock in the (frame or field) picture it predicts.
        let (x0, y0) = (mx * 16, if field.is_some() { (my & !1) * 8 } else { my * 16 });
        for by in 0..4 {
            for bx in 0..4 {
                let i = (my * 4 + by) * gw + mx * 4 + bx;
                let refs = self.ref_idx[i];
                let (px, py) = (x0 + bx * 4, y0 + by * 4);
                // Per list: 16 luma samples, then 4 Cb and 4 Cr.
                let mut pred = [[0i32; 24]; 2];
                for x in 0..2 {
                    if refs[x] < 0 {
                        continue;
                    }
                    let mut mv = self.mv[i][x];
                    let (pic, parity) = ctx.pic(x, refs[x] as i32, field)?;
                    let refp = &pic.planes;
                    // A field is every other line of the frame: (first sample, line distance, height).
                    let (off, stride, lh) = match parity {
                        Some(p) => (p * w, 2 * w, h / 2),
                        None => (0, w, h),
                    };
                    pred[x][..16].copy_from_slice(&luma_block(
                        &refp[0],
                        off,
                        stride,
                        w,
                        lh,
                        px as i32 + (mv[0] >> 2),
                        py as i32 + (mv[1] >> 2),
                        mv[0] & 3,
                        mv[1] & 3,
                    ));
                    // Chroma lines of the other field sit a quarter chroma sample up or down (Table 8-10).
                    if let (Some(cur), Some(p)) = (field, parity) {
                        mv[1] += 2 * (cur as i32 - p as i32);
                    }
                    let (coff, cstride, clh) = match parity {
                        Some(p) => (p * cw, 2 * cw, ch / 2),
                        None => (0, cw, ch),
                    };
                    let (fx, fy) = (mv[0] & 7, mv[1] & 7);
                    for c in 0..2 {
                        let plane = &refp[1 + c];
                        let (left, top) = ((px / 2) as i32 + (mv[0] >> 3), (py / 2) as i32 + (mv[1] >> 3));
                        let inside = left >= 0 && top >= 0 && left as usize + 3 <= cw && top as usize + 3 <= clh;
                        let mut window = [0i32; 9];
                        for (k, value) in window.iter_mut().enumerate() {
                            let (x, y) = (left + (k % 3) as i32, top + (k / 3) as i32);
                            let (x, y) = if inside {
                                (x as usize, y as usize)
                            } else {
                                (x.clamp(0, cw as i32 - 1) as usize, y.clamp(0, clh as i32 - 1) as usize)
                            };
                            *value = i32::from(plane[coff + y * cstride + x]);
                        }
                        let weights = [(8 - fx) * (8 - fy), fx * (8 - fy), (8 - fx) * fy, fx * fy];
                        for k in 0..4 {
                            let at = (k / 2) * 3 + k % 2;
                            pred[x][16 + c * 4 + k] = (weights[0] * window[at]
                                + weights[1] * window[at + 1]
                                + weights[2] * window[at + 3]
                                + weights[3] * window[at + 4]
                                + 32)
                                >> 6;
                        }
                    }
                }
                let used = [refs[0] >= 0, refs[1] >= 0];
                if used == [false, false] {
                    return Err(bad("H.264: inter block without a reference"));
                }
                let wt = ctx.weights(refs, field);
                let at = base + by * 4 * ls + bx * 4;
                #[allow(clippy::needless_range_loop)]
                if let (None, [true, false] | [false, true]) = (wt[0], used) {
                    let from = &pred[usize::from(!used[0])];
                    for (row, line) in from[..16].chunks_exact(4).enumerate() {
                        for (out, &value) in self.planes[0][at + row * ls..][..4].iter_mut().zip(line) {
                            *out = value as u8;
                        }
                    }
                } else {
                    for k in 0..16 {
                        self.planes[0][at + (k / 4) * ls + k % 4] = weigh(pred[0][k], pred[1][k], used, wt[0]);
                    }
                }
                let cat = cbase + by * 2 * cls + bx * 2;
                for c in 0..2 {
                    for k in 0..4 {
                        let j = 16 + c * 4 + k;
                        self.planes[1 + c][cat + (k / 2) * cls + k % 2] =
                            weigh(pred[0][j], pred[1][j], used, wt[1 + c]);
                    }
                }
            }
        }
        Ok(())
    }

    /// P_Skip (motion predicted from the neighbours, zero next to the picture edge or a still neighbour) or
    /// B_Skip (direct prediction); no residual.
    fn skip_mb(&mut self, addr: usize, qp: i32, info: MbInfo, ctx: &SliceCtx) -> Result<()> {
        let mb_w = self.sps.mb_w;
        let (mx, my) = self.pos(addr);
        let slice = info.slice;
        let s = self.slot(addr);
        self.mbs[s] =
            Some(MbInfo { qp, intra: false, skip: true, direct16: ctx.b, direct8: if ctx.b { 15 } else { 0 }, ..info });
        self.local = [false; 16];
        if ctx.b {
            self.direct(addr, 0b1111, slice, ctx)?;
        } else {
            let a = self.neighbour(addr, -1, 0, slice, 0);
            let b = self.neighbour(addr, 0, -1, slice, 0);
            let still = |n: Option<(i32, [i32; 2])>| matches!(n, Some((0, [0, 0])));
            let mv = if a.is_none() || b.is_none() || still(a) || still(b) {
                [0, 0]
            } else {
                self.predict_mv(addr, 0, 0, 4, 0, Shape::Plain, slice, 0)
            };
            let field = self.field(s).then_some(my & 1);
            self.set_motion(mx, my, 0, 0, 4, 4, [(0, ctx.id(0, 0, field)?, mv), NO_MOTION]);
        }
        let gw = mb_w * 4;
        for by in 0..4 {
            for bx in 0..4 {
                self.luma_nz[(my * 4 + by) * gw + mx * 4 + bx] = 0;
                self.modes[(my * 4 + by) * gw + mx * 4 + bx] = 2;
            }
        }
        for c in 0..2 {
            for b in 0..4 {
                self.chroma_nz[c][(my * 2 + b / 2) * mb_w * 2 + mx * 2 + b % 2] = 0;
            }
        }
        self.motion_compensate(addr, ctx)
    }

    /// Direct prediction (8.4.1.2) of the 8x8 blocks of macroblock `addr` set in `subs` (bit k: block k).
    fn direct(&mut self, addr: usize, subs: u8, slice: u32, ctx: &SliceCtx) -> Result<()> {
        let mb_w = self.sps.mb_w;
        let (mx, my) = self.pos(addr);
        let gw = mb_w * 4;
        let cur = my * mb_w + mx;
        let field = self.field(cur).then_some(my & 1);
        let col = ctx.lists[1].first().ok_or_else(|| bad("H.264: reference picture is missing"))?;
        if col.motion.mv.len() != self.mv.len() {
            return Err(bad("H.264: reference picture size"));
        }
        let (inference, mbaff) = (self.sps.direct_8x8, self.mbaff);
        let pair = (my & !1) * mb_w + mx;
        // Co-located block (8.4.1.2.1, Table 8-8): (refIdxCol, mvCol, picture it refers to, vertical vector scale:
        // 0 none, 1 frame to field (halve), 2 field to frame (double)). With 8x8 inference the corner block is used.
        let colocated = |bx: usize, by: usize| -> (i32, [i32; 2], u32, u8) {
            let (bx, by) = if inference { ((bx / 2) * 3, (by / 2) * 3) } else { (bx, by) };
            let m = &col.motion;
            let (slot, by, scale) = match (mbaff, field.is_some(), m.field[pair]) {
                (true, false, true) => {
                    // A frame macroblock over a field pair: the field closer in order, its rows of this half.
                    let bottom = (col.pocs[0] - ctx.poc).abs() >= (col.pocs[1] - ctx.poc).abs();
                    (pair + bottom as usize * mb_w, 2 * (my & 1) + by / 2, 2)
                }
                (true, true, false) => (pair + (by / 2) * mb_w, (2 * by) % 4, 1),
                _ => (cur, by, 0),
            };
            let i = ((slot / mb_w) * 4 + by) * gw + (slot % mb_w) * 4 + bx;
            let x = if m.ref_idx[i][0] >= 0 { 0 } else { 1 };
            if m.ref_idx[i][x] < 0 {
                (-1, [0, 0], NO_REF, scale)
            } else {
                (m.ref_idx[i][x] as i32, m.mv[i][x], m.ref_id[i][x], scale)
            }
        };
        let blocks = (0..16).map(|k| (k % 4, k / 4)).filter(|&(bx, by)| subs & (1 << ((by / 2) * 2 + bx / 2)) != 0);
        if ctx.spatial {
            // Reference indexes and predictors come from the macroblock's neighbours, as for a 16x16 partition.
            let mut refs = [-1i32; 2];
            let mut mvp = [[0i32; 2]; 2];
            let min_positive = |a: i32, b: i32| if a >= 0 && b >= 0 { a.min(b) } else { a.max(b) };
            for (x, rf) in refs.iter_mut().enumerate() {
                let r = |n: Option<(i32, [i32; 2])>| n.map_or(-1, |n| n.0);
                let a = self.neighbour(addr, -1, 0, slice, x);
                let b = self.neighbour(addr, 0, -1, slice, x);
                let c = self.neighbour(addr, 16, -1, slice, x).or_else(|| self.neighbour(addr, -1, -1, slice, x));
                *rf = min_positive(r(a), min_positive(r(b), r(c)));
            }
            let zero = refs == [-1, -1];
            if zero {
                refs = [0, 0];
            } else {
                for x in 0..2 {
                    if refs[x] >= 0 {
                        mvp[x] = self.predict_mv(addr, 0, 0, 4, refs[x], Shape::Plain, slice, x);
                    }
                }
            }
            let ids = [
                if refs[0] >= 0 { ctx.id(0, refs[0], field)? } else { NO_REF },
                if refs[1] >= 0 { ctx.id(1, refs[1], field)? } else { NO_REF },
            ];
            for (bx, by) in blocks {
                // mvCol is compared in its own units (frame or field), unscaled.
                let (rc, mc, _, _) = colocated(bx, by);
                let col_zero = col.long.is_none() && rc == 0 && mc[0].abs() <= 1 && mc[1].abs() <= 1;
                let m = |x: usize| {
                    if refs[x] < 0 {
                        NO_MOTION
                    } else {
                        (refs[x] as i8, ids[x], if zero || (refs[x] == 0 && col_zero) { [0, 0] } else { mvp[x] })
                    }
                };
                self.set_motion(mx, my, bx, by, 1, 1, [m(0), m(1)]);
            }
        } else {
            for (bx, by) in blocks {
                let (rc, mut mc, key, scale) = colocated(bx, by);
                match scale {
                    1 => mc[1] /= 2,
                    2 => mc[1] *= 2,
                    _ => {}
                }
                // refIdxL0 (MapColToList0): the lowest index of the frame holding the picture the co-located block
                // used; field macroblocks index its field of the same or opposite parity. A picture missing from
                // list 0 maps to index 0, as other decoders do.
                let frame = ctx.lists[0].iter().position(|p| p.id == key >> 2).unwrap_or(0) as i32;
                let r0 = match field {
                    _ if rc < 0 => 0,
                    Some(p) if scale == 0 => (frame << 1) | ((key & 3) as usize != 1 + p) as i32,
                    Some(_) => frame << 1,
                    None => frame,
                };
                let (p0, f0) = ctx.pic(0, r0, field)?;
                let poc = |p: &RefPic, f: Option<usize>| f.map_or(p.poc, |f| p.pocs[f]);
                let (cur_poc, col_poc) = match field {
                    Some(f) => (ctx.pocs[f], col.pocs[f]),
                    None => (ctx.poc, col.poc),
                };
                let td = (col_poc - poc(p0, f0)).clamp(-128, 127);
                let (mv0, mv1) = if td == 0 || p0.long.is_some() {
                    (mc, [0, 0])
                } else {
                    let tb = (cur_poc - poc(p0, f0)).clamp(-128, 127);
                    let tx = (16384 + (td / 2).abs()) / td;
                    let dsf = ((tb * tx + 32) >> 6).clamp(-1024, 1023);
                    let m0 = [(dsf * mc[0] + 128) >> 8, (dsf * mc[1] + 128) >> 8];
                    (m0, [m0[0] - mc[0], m0[1] - mc[1]])
                };
                self.set_motion(
                    mx,
                    my,
                    bx,
                    by,
                    1,
                    1,
                    [(r0 as i8, ref_key(p0.id, f0), mv0), (0, ctx.id(1, 0, field)?, mv1)],
                );
            }
        }
        Ok(())
    }

    /// An inter macroblock of a P or B slice: partitions, motion, residual.
    fn decode_inter(
        &mut self,
        sx: &mut Sx,
        addr: usize,
        mb_type: u32,
        qp: &mut i32,
        info: MbInfo,
        ctx: &SliceCtx,
    ) -> Result<()> {
        let mb_w = self.sps.mb_w;
        let (mx, my) = self.pos(addr);
        let slice = info.slice;
        let slot = self.slot(addr);
        self.mbs[slot] = Some(MbInfo { qp: *qp, intra: false, ..info });
        self.local = [false; 16];
        // Layout (0: 16x16, 1: 16x8, 2: 8x16, 3: 8x8, 4: direct) and list use per partition.
        let (layout, mut masks) = if ctx.b {
            match mb_type {
                0 => (4, [0u8; 4]),
                1..=3 => (0, [mb_type as u8, 0, 0, 0]),
                4..=21 => {
                    let k = (mb_type - 4) as usize;
                    let [m0, m1] = B_PAIRS[k / 2];
                    (1 + k % 2, [m0, m1, 0, 0])
                }
                _ => (3, [0; 4]),
            }
        } else {
            match mb_type {
                0 => (0, [1, 0, 0, 0]),
                1 | 2 => (mb_type as usize, [1, 1, 0, 0]),
                _ => (3, [1; 4]),
            }
        };
        // Partitions: (bx, by, w, h, shape, group), group being the macroblock partition the refs belong to.
        let mut parts = [(0usize, 0usize, 0usize, 0usize, Shape::Plain, 0usize); 16];
        let mut n = 0;
        let mut direct = 0u8;
        // Some sub-block is smaller than 8x8 (rules out the 8x8 transform).
        let mut fine = false;
        let mut push = |p: (usize, usize, usize, usize, Shape, usize)| {
            parts[n] = p;
            n += 1;
        };
        match layout {
            0 => push((0, 0, 4, 4, Shape::Plain, 0)),
            1 => {
                push((0, 0, 4, 2, Shape::Upper16x8, 0));
                push((0, 2, 4, 2, Shape::Lower16x8, 1));
            }
            2 => {
                push((0, 0, 2, 4, Shape::Left8x16, 0));
                push((2, 0, 2, 4, Shape::Right8x16, 1));
            }
            3 => {
                #[allow(clippy::needless_range_loop)]
                for g in 0..4 {
                    let s = read_sub_type(sx, ctx.b)?;
                    // Sub-block shape: 0: 8x8, 1: 8x4, 2: 4x8, 3: 4x4.
                    let shape = if ctx.b {
                        match s {
                            0 => {
                                direct |= 1 << g;
                                masks[g] = 0;
                                fine |= !self.sps.direct_8x8;
                                continue;
                            }
                            1..=3 => {
                                masks[g] = s as u8;
                                0
                            }
                            4..=9 => {
                                masks[g] = [1, 2, 3][(s as usize - 4) / 2];
                                1 + (s - 4) % 2
                            }
                            10..=12 => {
                                masks[g] = (s - 9) as u8;
                                3
                            }
                            _ => return Err(bad("H.264: sub_mb_type")),
                        }
                    } else if s > 3 {
                        return Err(bad("H.264: sub_mb_type"));
                    } else {
                        s
                    };
                    let (bx, by) = ((g % 2) * 2, (g / 2) * 2);
                    fine |= shape != 0;
                    match shape {
                        0 => push((bx, by, 2, 2, Shape::Plain, g)),
                        1 => {
                            push((bx, by, 2, 1, Shape::Plain, g));
                            push((bx, by + 1, 2, 1, Shape::Plain, g));
                        }
                        2 => {
                            push((bx, by, 1, 2, Shape::Plain, g));
                            push((bx + 1, by, 1, 2, Shape::Plain, g));
                        }
                        _ => {
                            for k in 0..4 {
                                push((bx + k % 2, by + k / 2, 1, 1, Shape::Plain, g));
                            }
                        }
                    }
                }
            }
            _ => direct = 0b1111,
        }
        let groups = [1, 2, 2, 4, 0][layout];
        // Field macroblocks index the fields of the reference frames: twice as many references.
        let field = self.field(slot).then_some(my & 1);
        // Syntax order: all list 0 refs, all list 1 refs, then the vector differences likewise (7.3.5.1, 7.3.5.2).
        let mut refs = [[0i32; 4]; 2];
        // P_8x8ref0
        let ref0 = !ctx.b && mb_type == 4;
        let gw = mb_w * 4;
        #[allow(clippy::needless_range_loop)]
        for x in 0..2 {
            for g in 0..groups {
                if masks[g] & (1 << x) == 0 {
                    continue;
                }
                let Some(first) = (0..n).find(|&k| parts[k].5 == g) else { continue };
                let num = ctx.num_ref[x] << field.is_some() as u32;
                if num > 1 && !ref0 {
                    let (bx, by) = (parts[first].0, parts[first].1);
                    let v = self.read_ref(sx, addr, bx, by, x, num, slice, direct)?;
                    if v >= num as i32 {
                        return Err(bad("H.264: ref_idx"));
                    }
                    refs[x][g] = v;
                }
                // Known at once for the contexts of the following partitions.
                for &(bx, by, w, h, _, pg) in &parts[..n] {
                    if pg == g {
                        for y in by..by + h {
                            for xx in bx..bx + w {
                                self.ref_idx[(my * 4 + y) * gw + mx * 4 + xx][x] = refs[x][g] as i8;
                            }
                        }
                    }
                }
            }
        }
        let mut mvd = [[[0i32; 2]; 16]; 2];
        #[allow(clippy::needless_range_loop)]
        for x in 0..2 {
            for k in 0..n {
                let (bx, by, w, h, _, g) = parts[k];
                if masks[g] & (1 << x) != 0 {
                    let d = self.read_mvd(sx, addr, bx, by, x, slice)?;
                    mvd[x][k] = d;
                    let a = [d[0].unsigned_abs().min(255) as u8, d[1].unsigned_abs().min(255) as u8];
                    for y in by..by + h {
                        for xx in bx..bx + w {
                            self.mvd[(my * 4 + y) * gw + mx * 4 + xx][x] = a;
                        }
                    }
                }
            }
        }
        // Motion, partition by partition in decoding order, direct 8x8 blocks in their turn.
        let mut k = 0;
        for g in 0..4 {
            if direct & (1 << g) != 0 {
                self.direct(addr, if layout == 4 { 0b1111 } else { 1 << g }, slice, ctx)?;
                if layout == 4 {
                    break;
                }
                continue;
            }
            while k < n && parts[k].5 == g {
                let (bx, by, w, h, shape, _) = parts[k];
                let mut m = [NO_MOTION; 2];
                for (x, mx_) in m.iter_mut().enumerate() {
                    if masks[g] & (1 << x) == 0 {
                        continue;
                    }
                    let rf = refs[x][g];
                    let p = self.predict_mv(addr, bx, by, w, rf, shape, slice, x);
                    let mv = [p[0] + mvd[x][k][0], p[1] + mvd[x][k][1]];
                    if mv[0].abs() > 8192 || mv[1].abs() > 2048 {
                        return Err(bad("H.264: motion vector out of range"));
                    }
                    *mx_ = (rf as i8, ctx.id(x, rf, field)?, mv);
                }
                self.set_motion(mx, my, bx, by, w, h, m);
                k += 1;
            }
        }
        for by in 0..4 {
            for bx in 0..4 {
                self.modes[(my * 4 + by) * gw + mx * 4 + bx] = 2;
            }
        }
        self.motion_compensate(addr, ctx)?;
        let cbp = self.read_cbp(sx, addr, false, slice)?;
        let (cbp_luma, cbp_chroma) = (cbp & 15, cbp >> 4);
        let t8 = cbp_luma > 0
            && ctx.t8x8
            && !fine
            && (layout != 4 || self.sps.direct_8x8)
            && self.read_t8(sx, addr, slice)?;
        if cbp > 0 {
            let d = read_dqp(sx)?;
            if !(-26..=25).contains(&d) {
                return Err(bad("H.264: mb_qp_delta"));
            }
            *qp = (*qp + d + 52) % 52;
        } else {
            sx.last_dqp = 0;
        }
        self.mbs[slot] = Some(MbInfo {
            qp: *qp,
            intra: false,
            t8x8: t8,
            cbp: cbp as u8,
            direct16: layout == 4,
            direct8: direct,
            ..info
        });
        let qpu = *qp as u32;
        let lossless = self.sps.bypass && *qp == 0;
        let (base, ls) = self.origin(addr, 16);
        for b8 in 0..4 {
            if !t8 {
                break;
            }
            if cbp_luma & (1 << b8) == 0 {
                self.clear_nz8(mx, my, b8);
                continue;
            }
            let mut c = self.residual8(sx, addr, b8, slice)?;
            if c.iter().all(|&v| v == 0) {
                continue;
            }
            let res = if lossless {
                c
            } else {
                dequant8(&mut c, qpu, &self.w8[1]);
                inverse8(&c)
            };
            let at0 = base + (b8 / 2) * 8 * ls + (b8 % 2) * 8;
            #[allow(clippy::needless_range_loop)]
            for i in 0..64 {
                let at = at0 + (i / 8) * ls + i % 8;
                self.planes[0][at] = clip(self.planes[0][at] as i32 + res[i]);
            }
        }
        for b in (0..16).filter(|_| !t8) {
            let (bx, by) = BLK_XY[b];
            let (gx, gy) = (mx * 4 + bx, my * 4 + by);
            let mut total = 0;
            let mut c = [0i32; 16];
            if cbp_luma & (1 << (b / 4)) != 0 {
                let mut scan = [0i32; 16];
                total = self.coeffs(sx, addr, slice, Blk::Luma(bx, by, 2), &mut scan)?;
                for k in 0..16 {
                    c[if field.is_some() { FIELD4[k] } else { ZIGZAG[k] }] = scan[k];
                }
            }
            self.luma_nz[gy * gw + gx] = total as u8;
            if total > 0 {
                let res = if lossless {
                    c
                } else {
                    dequant4(&mut c, qpu, &self.w4[3], 0);
                    inverse4(&c)
                };
                let at0 = base + by * 4 * ls + bx * 4;
                #[allow(clippy::needless_range_loop)]
                for i in 0..16 {
                    let at = at0 + (i / 4) * ls + i % 4;
                    self.planes[0][at] = clip(self.planes[0][at] as i32 + res[i]);
                }
            }
        }
        let dc = self.chroma_residual(sx, addr, cbp_chroma, *qp, slice)?;
        if let Some(m) = self.mbs[slot].as_mut() {
            m.dc = dc;
        }
        Ok(())
    }

    /// Field coding of the pair (`dx`, `dy`) pairs away from the pair of `addr` (MBAFF), when that pair is available.
    fn pair_field(&self, addr: usize, dx: isize, dy: isize, slice: u32) -> Option<bool> {
        let w = self.sps.mb_w as isize;
        let (x, y) = ((addr / 2) as isize % w + dx, (addr / 2) as isize / w + dy);
        if x < 0 || y < 0 || x >= w {
            return None;
        }
        let s = (y * 2 * w + x) as usize;
        self.mbs[s].filter(|m| m.slice == slice).map(|m| m.field)
    }

    /// mb_field_decoding_flag of the pair of `addr`.
    fn read_field(&self, sx: &mut Sx, addr: usize, slice: u32) -> Result<bool> {
        if sx.cabac.is_none() {
            return sx.r.flag();
        }
        let cond = |dx, dy| self.pair_field(addr, dx, dy, slice).unwrap_or(false) as usize;
        sx.d(70 + cond(-1, 0) + cond(0, -1))
    }

    /// mb_skip_flag (CABAC).
    fn read_skip(&self, sx: &mut Sx, addr: usize, slice: u32, b: bool) -> Result<bool> {
        let cond = |m: Option<MbInfo>| m.is_some_and(|m| !m.skip) as usize;
        sx.d(if b { 24 } else { 11 } + cond(self.mb_n(addr, -1, 0, slice)) + cond(self.mb_n(addr, 0, -1, slice)))
    }

    /// mb_type, numbered as in CAVLC (P: intra from 5, B: intra from 23).
    fn read_mb_type(&self, sx: &mut Sx, addr: usize, ctx: &SliceCtx, slice: u32) -> Result<u32> {
        if sx.cabac.is_none() {
            return sx.r.ue();
        }
        let (a, b) = (self.mb_n(addr, -1, 0, slice), self.mb_n(addr, 0, -1, slice));
        if ctx.b {
            let cond = |m: Option<MbInfo>| m.is_some_and(|m| !m.direct16) as usize;
            if !sx.d(27 + cond(a) + cond(b))? {
                return Ok(0);
            }
            if !sx.d(30)? {
                return Ok(1 + sx.d(32)? as u32);
            }
            let mut bits = (sx.d(31)? as u32) << 3;
            bits |= (sx.d(32)? as u32) << 2;
            bits |= (sx.d(32)? as u32) << 1;
            bits |= sx.d(32)? as u32;
            return Ok(match bits {
                0..=7 => bits + 3,
                13 => 23 + read_intra_type(sx, 32, None)?,
                14 => 11,
                15 => 22,
                _ => ((bits << 1) | sx.d(32)? as u32) - 4,
            });
        }
        if ctx.p {
            if !sx.d(14)? {
                return Ok(if !sx.d(15)? { 3 * sx.d(16)? as u32 } else { 2 - sx.d(17)? as u32 });
            }
            return Ok(5 + read_intra_type(sx, 17, None)?);
        }
        let cond = |m: Option<MbInfo>| m.is_some_and(|m| m.i16 || m.pcm) as usize;
        read_intra_type(sx, 3, Some(cond(a) + cond(b)))
    }

    /// transform_size_8x8_flag.
    fn read_t8(&self, sx: &mut Sx, addr: usize, slice: u32) -> Result<bool> {
        if sx.cabac.is_none() {
            return sx.r.flag();
        }
        let cond = |m: Option<MbInfo>| m.is_some_and(|m| m.t8x8) as usize;
        sx.d(399 + cond(self.mb_n(addr, -1, 0, slice)) + cond(self.mb_n(addr, 0, -1, slice)))
    }

    fn read_chroma_mode(&self, sx: &mut Sx, addr: usize, slice: u32) -> Result<u32> {
        if sx.cabac.is_none() {
            return sx.r.ue();
        }
        let cond = |m: Option<MbInfo>| m.is_some_and(|m| m.chroma_mode != 0) as usize;
        if !sx.d(64 + cond(self.mb_n(addr, -1, 0, slice)) + cond(self.mb_n(addr, 0, -1, slice)))? {
            return Ok(0);
        }
        if !sx.d(67)? {
            return Ok(1);
        }
        Ok(if sx.d(67)? { 3 } else { 2 })
    }

    /// coded_block_pattern: luma in bits 0-3, chroma in bits 4-5.
    fn read_cbp(&self, sx: &mut Sx, addr: usize, intra: bool, slice: u32) -> Result<u32> {
        if sx.cabac.is_none() {
            let table = if intra { &INTRA_CBP } else { &INTER_CBP };
            return Ok(*table.get(sx.r.ue()? as usize).ok_or_else(|| bad("H.264: coded_block_pattern"))? as u32);
        }
        let (a, b) = (self.mb_n(addr, -1, 0, slice), self.mb_n(addr, 0, -1, slice));
        // The 8x8 block left of / above 8x8 block k; an unavailable neighbour counts as coded.
        let cur = self.slot(addr);
        let coded = |cbp: u32, x: isize, y: isize| match self.locate(addr, x, y, 16, slice) {
            None => true,
            Some((s, xw, yw)) => {
                let k = (yw / 8) * 2 + xw / 8;
                let bits = if s == cur { cbp } else { self.mbs[s].map_or(0, |m| m.cbp as u32) };
                bits >> k & 1 != 0
            }
        };
        let mut cbp = 0u32;
        for k in 0..4 {
            let (x, y) = (((k % 2) * 8) as isize, ((k / 2) * 8) as isize);
            let (left, top) = (coded(cbp, x - 1, y), coded(cbp, x, y - 1));
            if sx.d(73 + !left as usize + 2 * !top as usize)? {
                cbp |= 1 << k;
            }
        }
        let chroma = |m: Option<MbInfo>| m.map_or(0, |m| m.cbp >> 4);
        let (ca, cb) = (chroma(a), chroma(b));
        if sx.d(77 + (ca > 0) as usize + 2 * (cb > 0) as usize)? {
            cbp |= if sx.d(81 + (ca == 2) as usize + 2 * (cb == 2) as usize)? { 0x20 } else { 0x10 };
        }
        Ok(cbp)
    }

    /// ref_idx of the partition whose first 4x4 block is (`bx`, `by`); `direct` marks the current macroblock's
    /// direct-predicted 8x8 blocks.
    #[allow(clippy::too_many_arguments)]
    fn read_ref(
        &self,
        sx: &mut Sx,
        addr: usize,
        bx: usize,
        by: usize,
        list: usize,
        num_ref: u32,
        slice: u32,
        direct: u8,
    ) -> Result<i32> {
        if sx.cabac.is_none() {
            return Ok(if num_ref == 2 { 1 - sx.r.bit()? as i32 } else { sx.r.ue()? as i32 });
        }
        let cur = self.slot(addr);
        let cond = |x: isize, y: isize| -> usize {
            let Some((s, xw, yw)) = self.locate(addr, x, y, 16, slice) else { return 0 };
            let d = if s == cur { direct } else { self.mbs[s].map_or(0, |m| m.direct8) };
            let r = self.ref_idx[self.grid(s, xw, yw, 4, 16)][list];
            // A field neighbour of a frame macroblock indexes fields: index 1 is still the first frame.
            let zero = if !self.field(cur) && self.field(s) { 1 } else { 0 };
            (d & (1 << ((yw / 8) * 2 + xw / 8)) == 0 && r > zero) as usize
        };
        let (x, y) = ((bx * 4) as isize, (by * 4) as isize);
        let mut inc = cond(x - 1, y) + 2 * cond(x, y - 1);
        let mut v = 0;
        while sx.d(54 + inc)? {
            v += 1;
            inc = if inc < 4 { 4 } else { 5 };
            if v >= 32 {
                return Err(bad("H.264: ref_idx"));
            }
        }
        Ok(v)
    }

    /// mvd_lX of the partition whose first 4x4 block is (`bx`, `by`).
    fn read_mvd(&self, sx: &mut Sx, addr: usize, bx: usize, by: usize, list: usize, slice: u32) -> Result<[i32; 2]> {
        if sx.cabac.is_none() {
            return Ok([sx.r.se()?, sx.r.se()?]);
        }
        let cur = self.slot(addr);
        let (x, y) = ((bx * 4) as isize, (by * 4) as isize);
        let mut out = [0i32; 2];
        for (comp, o) in out.iter_mut().enumerate() {
            let near = |x: isize, y: isize| {
                self.locate(addr, x, y, 16, slice).map_or(0, |(s, xw, yw)| {
                    let v = self.mvd[self.grid(s, xw, yw, 4, 16)][list][comp] as i32;
                    // Vertical differences in the current macroblock's units (frame vs field lines).
                    match (comp == 1, self.field(cur), self.field(s)) {
                        (true, false, true) => v * 2,
                        (true, true, false) => v / 2,
                        _ => v,
                    }
                })
            };
            let sum = near(x - 1, y) + near(x, y - 1);
            let base = if comp == 0 { 40 } else { 47 };
            if !sx.d(base
                + if sum < 3 {
                    0
                } else if sum <= 32 {
                    1
                } else {
                    2
                })?
            {
                continue;
            }
            let mut v = 1i32;
            let mut ctx = base + 3;
            while v < 9 && sx.d(ctx)? {
                if v < 4 {
                    ctx += 1;
                }
                v += 1;
            }
            if v >= 9 {
                let mut k = 3;
                while sx.bypass()? {
                    v += 1 << k;
                    k += 1;
                    if k > 24 {
                        return Err(bad("H.264: mvd"));
                    }
                }
                while k > 0 {
                    k -= 1;
                    v += (sx.bypass()? as i32) << k;
                }
            }
            *o = if sx.bypass()? { -v } else { v };
        }
        Ok(out)
    }

    /// One residual block in scan order; returns its number of non-zero coefficients.
    fn coeffs(&self, sx: &mut Sx, addr: usize, slice: u32, blk: Blk, out: &mut [i32]) -> Result<u32> {
        let Some(cabac) = sx.cabac.as_mut() else {
            let nc = match blk {
                Blk::LumaDc => self.nc(addr, &self.luma_nz, 4, 0, 0, slice),
                Blk::Luma(bx, by, _) => self.nc(addr, &self.luma_nz, 4, bx, by, slice),
                Blk::ChromaDc(_) => -1,
                Blk::ChromaAc(c, bx, by) => self.nc(addr, &self.chroma_nz[c], 2, bx, by, slice),
            };
            return read_residual(sx.r, nc, out);
        };
        // coded_block_flag context: an unavailable neighbour counts as coded for intra macroblocks only.
        let intra = self.mbs[self.slot(addr)].is_some_and(|m| m.intra) as usize;
        let blk_cond = |grid: &[u8], bx: usize, by: usize, dx: isize, dy: isize, per: usize| {
            let n = per * 4;
            let (x, y) = ((bx * 4) as isize + dx, (by * 4) as isize + dy);
            self.locate(addr, x, y, n as isize, slice)
                .map_or(intra, |(s, xw, yw)| (grid[self.grid(s, xw, yw, per, n)] > 0) as usize)
        };
        let mb_cond = |x: isize, y: isize, bit: u8| {
            self.mb_n(addr, x, y, slice).map_or(intra, |m| (m.pcm || m.dc & bit != 0) as usize)
        };
        let (cat, inc) = match blk {
            Blk::LumaDc => (0, mb_cond(-1, 0, 1) + 2 * mb_cond(0, -1, 1)),
            Blk::Luma(bx, by, cat) => {
                (cat, blk_cond(&self.luma_nz, bx, by, -1, 0, 4) + 2 * blk_cond(&self.luma_nz, bx, by, 0, -1, 4))
            }
            Blk::ChromaDc(c) => (3, mb_cond(-1, 0, 2 << c) + 2 * mb_cond(0, -1, 2 << c)),
            Blk::ChromaAc(c, bx, by) => {
                (4, blk_cond(&self.chroma_nz[c], bx, by, -1, 0, 2) + 2 * blk_cond(&self.chroma_nz[c], bx, by, 0, -1, 2))
            }
        };
        cabac.residual(&mut *sx.r, cat, inc, self.field(self.slot(addr)), out)
    }

    /// Residual of 8x8 luma block `b8` of `addr` (CAVLC sends it as four interleaved 4x4 blocks, 7.3.5.3); raster order.
    fn residual8(&mut self, sx: &mut Sx, addr: usize, b8: usize, slice: u32) -> Result<[i32; 64]> {
        let gw = self.sps.mb_w * 4;
        let (mx, my) = self.pos(addr);
        let field = self.field(my * self.sps.mb_w + mx);
        let order = if field { &FIELD8 } else { &ZIGZAG8 };
        let mut c = [0i32; 64];
        if let Some(cabac) = &mut sx.cabac {
            // One block of 64; its count stands for all four 4x4 blocks in the neighbours' contexts.
            let mut scan = [0i32; 64];
            let total = cabac.residual(&mut *sx.r, 5, 0, field, &mut scan)?;
            for k in 0..64 {
                c[order[k]] = scan[k];
            }
            for s in 0..4 {
                let (bx, by) = BLK_XY[b8 * 4 + s];
                self.luma_nz[(my * 4 + by) * gw + mx * 4 + bx] = total.min(16) as u8;
            }
            return Ok(c);
        }
        for s in 0..4 {
            let (bx, by) = BLK_XY[b8 * 4 + s];
            let nc = self.nc(addr, &self.luma_nz, 4, bx, by, slice);
            let mut scan = [0i32; 16];
            let total = read_residual(sx.r, nc, &mut scan)?;
            for k in 0..16 {
                c[order[4 * k + s]] = scan[k];
            }
            self.luma_nz[(my * 4 + by) * gw + mx * 4 + bx] = total as u8;
        }
        Ok(c)
    }

    fn clear_nz8(&mut self, mx: usize, my: usize, b8: usize) {
        let gw = self.sps.mb_w * 4;
        for s in 0..4 {
            let (bx, by) = BLK_XY[b8 * 4 + s];
            self.luma_nz[(my * 4 + by) * gw + mx * 4 + bx] = 0;
        }
    }

    /// Chroma DC and AC of an inter macroblock, added to the prediction already in the planes.
    /// Returns the coded chroma DC blocks (bit 1: Cb, bit 2: Cr).
    fn chroma_residual(&mut self, sx: &mut Sx, addr: usize, cbp_chroma: u32, qp: i32, slice: u32) -> Result<u8> {
        let mb_w = self.sps.mb_w;
        let (mx, my) = self.pos(addr);
        let scan4 = if self.field(my * mb_w + mx) { &FIELD4 } else { &ZIGZAG };
        let mut dc = 0u8;
        let mut cdc = [[0i32; 4]; 2];
        let mut cac = [[[0i32; 16]; 4]; 2];
        if cbp_chroma > 0 {
            for (c, lv) in cdc.iter_mut().enumerate() {
                if self.coeffs(sx, addr, slice, Blk::ChromaDc(c), lv)? > 0 {
                    dc |= 2 << c;
                }
            }
        }
        let cgw = mb_w * 2;
        #[allow(clippy::needless_range_loop)]
        for c in 0..2 {
            #[allow(clippy::needless_range_loop)]
            for b in 0..4 {
                let (gx, gy) = (mx * 2 + b % 2, my * 2 + b / 2);
                let mut total = 0;
                if cbp_chroma == 2 {
                    let mut scan = [0i32; 15];
                    total = self.coeffs(sx, addr, slice, Blk::ChromaAc(c, b % 2, b / 2), &mut scan)?;
                    for k in 0..15 {
                        cac[c][b][scan4[k + 1]] = scan[k];
                    }
                }
                self.chroma_nz[c][gy * cgw + gx] = total as u8;
            }
        }
        let (cbase, cls) = self.origin(addr, 8);
        for c in 0..2 {
            let cqp = chroma_qp((qp + self.chroma_offset[c]).clamp(0, 51) as u32);
            let cw4 = self.w4[4 + c];
            let cv00 = V[(cqp % 6) as usize][0] * cw4[0];
            let l = cdc[c];
            let f = [
                l[0] + l[1] + l[2] + l[3],
                l[0] - l[1] + l[2] - l[3],
                l[0] + l[1] - l[2] - l[3],
                l[0] - l[1] - l[2] + l[3],
            ];
            for b in 0..4 {
                let mut co = cac[c][b];
                let res = if self.sps.bypass && qp == 0 {
                    co[0] = l[b];
                    co
                } else {
                    dequant4(&mut co, cqp, &cw4, 1);
                    co[0] = ((f[b] * cv00) << (cqp / 6)) >> 5;
                    inverse4(&co)
                };
                let (bx, by) = ((b % 2) * 4, (b / 2) * 4);
                #[allow(clippy::needless_range_loop)]
                for i in 0..16 {
                    let (x, y) = (bx + i % 4, by + i / 4);
                    let at = cbase + y * cls + x;
                    self.planes[1 + c][at] = clip(self.planes[1 + c][at] as i32 + res[i]);
                }
            }
        }
        Ok(dc)
    }

    fn decode_mb(&mut self, sx: &mut Sx, addr: usize, qp: &mut i32, info: MbInfo, ctx: &SliceCtx) -> Result<()> {
        let mut mb_type = self.read_mb_type(sx, addr, ctx, info.slice)?;
        if ctx.p || ctx.b {
            let intra_from = if ctx.b { 23 } else { 5 };
            if mb_type < intra_from {
                return self.decode_inter(sx, addr, mb_type, qp, info, ctx);
            }
            mb_type -= intra_from;
        }
        let mb_w = self.sps.mb_w;
        let (mx, my) = self.pos(addr);
        let slot = self.slot(addr);
        let slice = info.slice;
        if mb_type > 25 {
            return Err(bad("H.264: mb_type"));
        }
        // Mark as present in this slice up front so lookups inside the macroblock work.
        self.mbs[slot] = Some(MbInfo { qp: *qp, ..info });
        let cons = ctx.constrained;
        let ok = |f: &Self, x: isize, y: isize| f.avail_intra(addr, x, y, slice, cons);
        // Left neighbours per half of the macroblock: in MBAFF frames the left column can come from two macroblocks.
        let left_ok = if self.mbaff {
            [ok(self, -1, 0) && ok(self, -1, 1), ok(self, -1, 8) && ok(self, -1, 9)]
        } else {
            [ok(self, -1, 0); 2]
        };
        let top_ok = ok(self, 0, -1);
        let corner_ok = ok(self, -1, -1);
        let topright_ok = ok(self, 16, -1);
        self.local = [false; 16];
        self.set_motion(mx, my, 0, 0, 4, 4, [NO_MOTION; 2]);
        let (base, ls) = self.origin(addr, 16);
        let (cbase, cls) = self.origin(addr, 8);

        if mb_type == 25 {
            sx.r.align();
            for y in 0..16 {
                for x in 0..16 {
                    self.planes[0][base + y * ls + x] = sx.r.bits(8)? as u8;
                }
            }
            for c in 1..3 {
                for y in 0..8 {
                    for x in 0..8 {
                        self.planes[c][cbase + y * cls + x] = sx.r.bits(8)? as u8;
                    }
                }
            }
            if let Some(c) = &mut sx.cabac {
                c.start(&mut *sx.r)?;
            }
            sx.last_dqp = 0;
            self.mbs[slot] = Some(MbInfo { qp: 0, pcm: true, cbp: 0x2F, dc: 7, ..info });
            #[allow(clippy::needless_range_loop)]
            for b in 0..16 {
                let (bx, by) = BLK_XY[b];
                self.luma_nz[(my * 4 + by) * mb_w * 4 + mx * 4 + bx] = 16;
                self.modes[(my * 4 + by) * mb_w * 4 + mx * 4 + bx] = 2;
            }
            for c in 0..2 {
                for b in 0..4 {
                    self.chroma_nz[c][(my * 2 + b / 2) * mb_w * 2 + mx * 2 + b % 2] = 16;
                }
            }
            return Ok(());
        }

        let t8 = mb_type == 0 && ctx.t8x8 && self.read_t8(sx, addr, slice)?;
        let i16_mode = (mb_type >= 1).then(|| (mb_type - 1) % 4);
        let mut modes4 = [2u8; 16];
        let (mut cbp_luma, mut cbp_chroma) = (0, 0);
        let gw = mb_w * 4;
        if i16_mode.is_some() {
            let k = (mb_type - 1) / 4;
            cbp_chroma = k % 3;
            cbp_luma = if k >= 3 { 15 } else { 0 };
        } else {
            // I_8x8 sends one mode per 8x8 block, predicted from the 4x4 modes of the neighbouring 8x8 blocks: the
            // upper right one on the left, the lower left one above (8.3.2.1).
            let per = if t8 { 4 } else { 1 };
            for b in (0..16).step_by(per) {
                let (bx, by) = BLK_XY[b];
                let mode_at = |f: &Self, x: isize, y: isize, left: bool| -> Option<u8> {
                    let (s, mut xw, mut yw) = f.locate(addr, x, y, 16, slice)?;
                    if cons && !f.mbs[s].is_some_and(|m| m.intra) {
                        return None;
                    }
                    if t8 {
                        // A frame macroblock's lower left block takes the lower right 4x4 mode of a field neighbour.
                        let low = left && b == 8 && !f.field(slot) && f.field(s);
                        (xw, yw) =
                            if left { ((xw & !7) + 4, (yw & !7) + 4 * low as usize) } else { (xw & !7, (yw & !7) + 4) };
                    }
                    Some(f.modes[f.grid(s, xw, yw, 4, 16)])
                };
                let (x, y) = ((bx * 4) as isize, (by * 4) as isize);
                let pred = match (mode_at(self, x - 1, y, true), mode_at(self, x, y - 1, false)) {
                    (Some(a), Some(t)) => a.min(t),
                    _ => 2,
                };
                let mode = read_pred_mode(sx, pred)?;
                for k in b..b + per {
                    let (bx, by) = BLK_XY[k];
                    modes4[k] = mode;
                    self.modes[(my * 4 + by) * gw + mx * 4 + bx] = mode;
                }
            }
        }
        let chroma_mode = self.read_chroma_mode(sx, addr, slice)?;
        if chroma_mode > 3 {
            return Err(bad("H.264: intra_chroma_pred_mode"));
        }
        if i16_mode.is_none() {
            let cbp = self.read_cbp(sx, addr, true, slice)?;
            cbp_luma = cbp & 15;
            cbp_chroma = cbp >> 4;
        } else {
            #[allow(clippy::needless_range_loop)]
            for b in 0..16 {
                let (bx, by) = BLK_XY[b];
                self.modes[(my * 4 + by) * gw + mx * 4 + bx] = 2;
            }
        }
        if cbp_luma > 0 || cbp_chroma > 0 || i16_mode.is_some() {
            let d = read_dqp(sx)?;
            if !(-26..=25).contains(&d) {
                return Err(bad("H.264: mb_qp_delta"));
            }
            *qp = (*qp + d + 52) % 52;
        } else {
            sx.last_dqp = 0;
        }
        let qpu = *qp as u32;
        let lossless = self.sps.bypass && *qp == 0;
        let cbp = (cbp_luma | cbp_chroma << 4) as u8;
        self.mbs[slot] =
            Some(MbInfo { qp: *qp, t8x8: t8, i16: i16_mode.is_some(), cbp, chroma_mode: chroma_mode as u8, ..info });

        // Residual parsing; field macroblocks use the field scan.
        let scan4 = if self.field(slot) { &FIELD4 } else { &ZIGZAG };
        // by blkIdx, raster positions
        let mut coef = [[0i32; 16]; 16];
        let mut coef8 = [[0i32; 64]; 4];
        let mut dc_lv = [0i32; 16];
        let mut dc = 0u8;
        if i16_mode.is_some() {
            let mut scan = [0i32; 16];
            if self.coeffs(sx, addr, slice, Blk::LumaDc, &mut scan)? > 0 {
                dc |= 1;
            }
            for k in 0..16 {
                dc_lv[scan4[k]] = scan[k];
            }
        }
        #[allow(clippy::needless_range_loop)]
        for b8 in 0..4 {
            if t8 {
                if cbp_luma & (1 << b8) != 0 {
                    coef8[b8] = self.residual8(sx, addr, b8, slice)?;
                } else {
                    self.clear_nz8(mx, my, b8);
                }
                continue;
            }
            for s in 0..4 {
                let b = b8 * 4 + s;
                let (bx, by) = BLK_XY[b];
                let mut total = 0;
                if cbp_luma & (1 << b8) != 0 {
                    if i16_mode.is_some() {
                        let mut scan = [0i32; 15];
                        total = self.coeffs(sx, addr, slice, Blk::Luma(bx, by, 1), &mut scan)?;
                        for k in 0..15 {
                            coef[b][scan4[k + 1]] = scan[k];
                        }
                    } else {
                        let mut scan = [0i32; 16];
                        total = self.coeffs(sx, addr, slice, Blk::Luma(bx, by, 2), &mut scan)?;
                        for k in 0..16 {
                            coef[b][scan4[k]] = scan[k];
                        }
                    }
                }
                self.luma_nz[(my * 4 + by) * gw + mx * 4 + bx] = total as u8;
            }
        }
        let mut cdc = [[0i32; 4]; 2];
        let mut cac = [[[0i32; 16]; 4]; 2];
        if cbp_chroma > 0 {
            for (c, lv) in cdc.iter_mut().enumerate() {
                if self.coeffs(sx, addr, slice, Blk::ChromaDc(c), lv)? > 0 {
                    dc |= 2 << c;
                }
            }
        }
        let cgw = mb_w * 2;
        #[allow(clippy::needless_range_loop)]
        for c in 0..2 {
            #[allow(clippy::needless_range_loop)]
            for b in 0..4 {
                let mut total = 0;
                if cbp_chroma == 2 {
                    let mut scan = [0i32; 15];
                    total = self.coeffs(sx, addr, slice, Blk::ChromaAc(c, b % 2, b / 2), &mut scan)?;
                    for k in 0..15 {
                        cac[c][b][scan4[k + 1]] = scan[k];
                    }
                }
                self.chroma_nz[c][(my * 2 + b / 2) * cgw + mx * 2 + b % 2] = total as u8;
            }
        }

        // Luma reconstruction. Neighbour samples sit next to the macroblock in its own line spacing.
        let left_all = left_ok[0] && left_ok[1];
        if let Some(mode) = i16_mode {
            let e = edges_at(&self.planes[0], base, ls, 16, top_ok, left_all, corner_ok);
            let pred = predict16(&e, mode).ok_or_else(|| bad("H.264: Intra16x16 mode uses unavailable neighbours"))?;
            let ihd = hadamard4(&dc_lv);
            let v00 = V[(qpu % 6) as usize][0] * self.w4[0][0];
            let mut res16 = [0i32; 256];
            for b in 0..16 {
                let (bx, by) = BLK_XY[b];
                // raster block index for the DC matrix
                let rb = by * 4 + bx;
                let mut c = coef[b];
                let res = if lossless {
                    c[0] = dc_lv[rb];
                    c
                } else {
                    dequant4(&mut c, qpu, &self.w4[0], 1);
                    c[0] = if qpu >= 36 {
                        (ihd[rb] * v00) << (qpu / 6 - 6)
                    } else {
                        (ihd[rb] * v00 + (1 << (5 - qpu / 6))) >> (6 - qpu / 6)
                    };
                    inverse4(&c)
                };
                for i in 0..16 {
                    res16[(by * 4 + i / 4) * 16 + bx * 4 + i % 4] = res[i];
                }
            }
            if lossless {
                dpcm(&mut res16, 16, mode == 0, mode == 1);
            }
            for i in 0..256 {
                let at = base + (i / 16) * ls + i % 16;
                self.planes[0][at] = clip(pred[i] as i32 + res16[i]);
            }
        } else if t8 {
            for (b8, coef) in coef8.iter().enumerate() {
                let (bx, by) = (b8 % 2, b8 / 2);
                let at = base + by * 8 * ls + bx * 8;
                let has_left = bx > 0 || left_ok[by];
                let has_corner = match (bx > 0, by > 0) {
                    (true, true) => true,
                    (false, true) => left_ok[0],
                    (true, false) => top_ok,
                    (false, false) => corner_ok,
                };
                let has_tr = [top_ok, topright_ok, true, false][b8];
                let plane = &self.planes[0];
                let top = (by > 0 || top_ok).then(|| {
                    core::array::from_fn::<i32, 16, _>(|i| plane[at - ls + if i < 8 || has_tr { i } else { 7 }] as i32)
                });
                let left = has_left.then(|| core::array::from_fn::<i32, 8, _>(|i| plane[at + i * ls - 1] as i32));
                let corner = has_corner.then(|| plane[at - ls - 1] as i32);
                let pred = predict8x8(modes4[b8 * 4] as u32, top.as_ref(), left.as_ref(), corner)?;
                let mut c = *coef;
                let res = if lossless {
                    let m = modes4[b8 * 4];
                    dpcm(&mut c, 8, m == 0, m == 1);
                    c
                } else {
                    dequant8(&mut c, qpu, &self.w8[0]);
                    inverse8(&c)
                };
                for i in 0..64 {
                    self.planes[0][at + (i / 8) * ls + i % 8] = clip(pred[i] + res[i]);
                }
            }
        } else {
            for b in 0..16 {
                let (bx, by) = BLK_XY[b];
                let at = base + by * 4 * ls + bx * 4;
                let has_top = by > 0 || top_ok;
                let has_left = bx > 0 || left_ok[by / 2];
                let has_corner = match (bx > 0, by > 0) {
                    (true, true) => true,
                    (false, true) => left_ok[(by * 4 - 1) / 8],
                    (true, false) => top_ok,
                    (false, false) => corner_ok,
                };
                // Above-right: inside this MB only if that block is decoded.
                let has_tr = if by == 0 {
                    if bx < 3 { top_ok } else { topright_ok }
                } else if bx < 3 {
                    let target = BLK_XY.iter().position(|&p| p == (bx + 1, by - 1)).unwrap();
                    target < b
                } else {
                    false
                };
                let plane = &self.planes[0];
                let top = has_top.then(|| {
                    core::array::from_fn::<i32, 8, _>(|i| plane[at - ls + if i < 4 || has_tr { i } else { 3 }] as i32)
                });
                let left = has_left.then(|| core::array::from_fn::<i32, 4, _>(|i| plane[at + i * ls - 1] as i32));
                let corner = has_corner.then(|| plane[at - ls - 1] as i32);
                let pred = predict4(modes4[b] as u32, top.as_ref(), left.as_ref(), corner)?;
                let mut c = coef[b];
                let res = if lossless {
                    dpcm(&mut c, 4, modes4[b] == 0, modes4[b] == 1);
                    c
                } else {
                    dequant4(&mut c, qpu, &self.w4[0], 0);
                    inverse4(&c)
                };
                for i in 0..16 {
                    self.planes[0][at + (i / 4) * ls + i % 4] = clip(pred[i] + res[i]);
                }
            }
        }

        // Chroma reconstruction.
        for c in 0..2 {
            let cqp = chroma_qp((*qp + self.chroma_offset[c]).clamp(0, 51) as u32);
            let cw4 = self.w4[1 + c];
            let cv00 = V[(cqp % 6) as usize][0] * cw4[0];
            let e = edges_at(&self.planes[1 + c], cbase, cls, 8, top_ok, left_all, corner_ok);
            let mut pred =
                predict8(&e, chroma_mode).ok_or_else(|| bad("H.264: chroma mode uses unavailable neighbours"))?;
            if left_ok[0] != left_ok[1] {
                // MBAFF with constrained intra prediction: only half of the left column may be used (8.3.4.1-3).
                if chroma_mode != 0 {
                    return Err(bad("H.264: chroma mode uses unavailable neighbours"));
                }
                pred = chroma_dc_half(&self.planes[1 + c], cbase, cls, top_ok, left_ok);
            }
            let l = cdc[c];
            let f = [
                l[0] + l[1] + l[2] + l[3],
                l[0] - l[1] + l[2] - l[3],
                l[0] + l[1] - l[2] - l[3],
                l[0] - l[1] - l[2] + l[3],
            ];
            let mut res8 = [0i32; 64];
            for b in 0..4 {
                let mut co = cac[c][b];
                let res = if lossless {
                    co[0] = l[b];
                    co
                } else {
                    dequant4(&mut co, cqp, &cw4, 1);
                    co[0] = ((f[b] * cv00) << (cqp / 6)) >> 5;
                    inverse4(&co)
                };
                let (bx, by) = ((b % 2) * 4, (b / 2) * 4);
                for i in 0..16 {
                    res8[(by + i / 4) * 8 + bx + i % 4] = res[i];
                }
            }
            if lossless {
                dpcm(&mut res8, 8, chroma_mode == 2, chroma_mode == 1);
            }
            for i in 0..64 {
                let at = cbase + (i / 8) * cls + i % 8;
                self.planes[1 + c][at] = clip(pred[i] as i32 + res8[i]);
            }
        }
        if let Some(m) = self.mbs[slot].as_mut() {
            m.dc = dc;
        }
        Ok(())
    }

    /// Boundary strength between 4x4 blocks `p` and `q` (grid indexes) of macroblocks `p_mb` and `q_mb` (8.7.2.1).
    /// `edge`: a macroblock edge; `mixed`: between a field and a frame macroblock pair; `limit`: the vertical
    /// vector difference that counts as a sample (4 quarter frame lines, 2 quarter field lines).
    #[allow(clippy::too_many_arguments)]
    fn strength(
        &self,
        p_mb: &MbInfo,
        q_mb: &MbInfo,
        p: usize,
        q: usize,
        edge: bool,
        vertical: bool,
        mixed: bool,
        limit: i32,
    ) -> u32 {
        if p_mb.intra || q_mb.intra {
            // Horizontal macroblock edges touching a field macroblock filter as strong as inner ones.
            return if edge && (vertical || !(self.field_mb(p_mb) || self.field_mb(q_mb))) { 4 } else { 3 };
        }
        // Coefficients in the transform block of either side (the whole 8x8 block with the 8x8 transform).
        let coded = |mb: &MbInfo, i: usize| {
            if !mb.t8x8 {
                return self.luma_nz[i] > 0;
            }
            let gw = self.sps.mb_w * 4;
            let at = ((i / gw) & !1) * gw + ((i % gw) & !1);
            [0, 1, gw, gw + 1].iter().any(|&o| self.luma_nz[at + o] > 0)
        };
        if coded(p_mb, p) || coded(q_mb, q) {
            return 2;
        }
        if mixed {
            return 1;
        }
        // Same reference pictures and number of vectors, each pair of vectors less than a sample apart.
        let (pr, qr, pm, qm) = (self.ref_id[p], self.ref_id[q], self.mv[p], self.mv[q]);
        let far = |a: [i32; 2], b: [i32; 2]| (a[0] - b[0]).abs() >= 4 || (a[1] - b[1]).abs() >= limit;
        let count = |r: [u32; 2]| r.iter().filter(|&&id| id != NO_REF).count();
        if count(pr) != count(qr) {
            return 1;
        }
        let differ = if count(pr) == 1 {
            let one = |r: [u32; 2], m: [[i32; 2]; 2]| if r[0] != NO_REF { (r[0], m[0]) } else { (r[1], m[1]) };
            let ((a, ma), (b, mb)) = (one(pr, pm), one(qr, qm));
            a != b || far(ma, mb)
        } else if !((pr[0] == qr[0] && pr[1] == qr[1]) || (pr[0] == qr[1] && pr[1] == qr[0])) {
            true
        } else if pr[0] != pr[1] {
            if pr[0] == qr[0] { far(pm[0], qm[0]) || far(pm[1], qm[1]) } else { far(pm[0], qm[1]) || far(pm[1], qm[0]) }
        } else {
            (far(pm[0], qm[0]) || far(pm[1], qm[1])) && (far(pm[0], qm[1]) || far(pm[1], qm[0]))
        };
        differ as u32
    }

    fn field_mb(&self, m: &MbInfo) -> bool {
        self.mbaff && m.field
    }

    /// Filters one edge of 16 luma lines (8 chroma lines) of macroblock `q` (8.7.1, 8.7.2): `at`/`cat` are the
    /// first q0 samples, `along`/`calong` the steps to the next line, `across`/`cacross` the steps across the edge.
    /// Per luma line: boundary strength and the macroblock holding p0; `luma_line` maps a chroma line to its luma one.
    #[allow(clippy::too_many_arguments)]
    fn filter_edge(
        &mut self,
        q: &MbInfo,
        at: usize,
        along: usize,
        across: usize,
        bs: &[u32; 16],
        p: &[MbInfo; 16],
        chroma: Option<(usize, usize, usize, &dyn Fn(usize) -> usize)>,
        luma: bool,
    ) {
        if *bs == [0; 16] {
            return;
        }
        let qpy = |m: &MbInfo| if m.pcm { 0 } else { m.qp };
        let filt = |qpav: i32| {
            let ia = (qpav + q.alpha_off).clamp(0, 51) as usize;
            let ib = (qpav + q.beta_off).clamp(0, 51) as usize;
            (ALPHA[ia], BETA[ib], ia)
        };
        let tc0 = |ia: usize, bs: u32| if bs >= 4 { 0 } else { TC0[ia][bs as usize - 1] };
        if luma {
            for i in 0..16 {
                let s = bs[i];
                if s == 0 {
                    continue;
                }
                let (a, b, ia) = filt((qpy(&p[i]) + qpy(q) + 1) >> 1);
                if a > 0 && b > 0 {
                    filter_line(&mut self.planes[0], at + i * along, across as isize, s, a, b, tc0(ia, s), false);
                }
            }
        }
        let Some((cat, calong, cacross, luma_line)) = chroma else { return };
        let cq = |qp: i32, off: i32| chroma_qp((qp + off).clamp(0, 51) as u32) as i32;
        for c in 1..3 {
            let off = self.chroma_offset[c - 1];
            for k in 0..8 {
                let l = luma_line(k);
                let s = bs[l];
                if s == 0 {
                    continue;
                }
                let (a, b, ia) = filt((cq(qpy(&p[l]), off) + cq(qpy(q), off) + 1) >> 1);
                if a > 0 && b > 0 {
                    filter_line(&mut self.planes[c], cat + k * calong, cacross as isize, s, a, b, tc0(ia, s), true);
                }
            }
        }
    }

    fn deblock(&mut self) {
        let mb_w = self.sps.mb_w;
        let (w, cw) = (mb_w * 16, mb_w * 8);
        for addr in 0..self.mbs.len() {
            let sq = self.slot(addr);
            let Some(q) = self.mbs[sq] else { continue };
            if q.filter_idc == 1 {
                continue;
            }
            let (mx, my) = self.pos(addr);
            let field = self.field(sq);
            let limit = if field { 2 } else { 4 };
            let (base, ls) = self.origin(addr, 16);
            let (cbase, cls) = self.origin(addr, 8);
            let blk = |s: usize, x: usize, y: usize| ((s / mb_w) * 4 + y / 4) * mb_w * 4 + (s % mb_w) * 4 + x / 4;
            // Neighbour across a macroblock edge: any decoded macroblock, or only this slice's for filter_idc 2.
            let slice = if q.filter_idc == 2 { q.slice } else { ANY_SLICE };
            // A chroma line of a frame macroblock lies in the field of its parity: its luma line is the one of the
            // same field (it matters next to a field pair, 8.7.2).
            let frame_line = |k: usize| 4 * (k >> 1) + (k & 1);
            let field_line = |k: usize| 2 * k;
            let vline: &dyn Fn(usize) -> usize = if field || !self.mbaff { &field_line } else { &frame_line };
            let hline: &dyn Fn(usize) -> usize = &field_line;
            // Vertical edges, left to right.
            for e in 0..4 {
                if e % 2 == 1 && q.t8x8 {
                    continue;
                }
                let mut bs = [0u32; 16];
                let mut pm = [q; 16];
                if e == 0 {
                    if mx == 0 || self.locate(addr, -1, 0, 16, slice).is_none() {
                        continue;
                    }
                    // Next to a pair of the other kind each line has its own neighbour; otherwise each 4 lines.
                    let step = match self.locate(addr, -1, 0, 16, ANY_SLICE) {
                        Some((ps, ..)) if self.field(ps) != field => 1,
                        _ => 4,
                    };
                    for k in (0..16).step_by(step) {
                        let Some((ps, _, yw)) = self.locate(addr, -1, k as isize, 16, ANY_SLICE) else { continue };
                        let Some(p) = self.mbs[ps] else { continue };
                        let mixed = step == 1;
                        let v = self.strength(&p, &q, blk(ps, 15, yw), blk(sq, 0, k), true, true, mixed, limit);
                        bs[k..k + step].fill(v);
                        pm[k..k + step].fill(p);
                    }
                } else {
                    for k in (0..16).step_by(4) {
                        let v =
                            self.strength(&q, &q, blk(sq, e * 4 - 1, k), blk(sq, e * 4, k), false, true, false, limit);
                        bs[k..k + 4].fill(v);
                    }
                }
                let chroma = (e % 2 == 0).then_some((cbase + e * 2, cls, 1, vline));
                self.filter_edge(&q, base + e * 4, ls, 1, &bs, &pm, chroma, true);
            }
            // Horizontal edges, top to bottom.
            for e in 0..4 {
                if e % 2 == 1 && q.t8x8 {
                    continue;
                }
                let mut bs = [0u32; 16];
                if e > 0 {
                    for k in (0..16).step_by(4) {
                        let v =
                            self.strength(&q, &q, blk(sq, k, e * 4 - 1), blk(sq, k, e * 4), false, false, false, limit);
                        bs[k..k + 4].fill(v);
                    }
                    let chroma = (e % 2 == 0).then_some((cbase + e * 2 * cls, 1, cls, hline));
                    self.filter_edge(&q, base + e * 4 * ls, 1, ls, &bs, &[q; 16], chroma, true);
                    continue;
                }
                // Top macroblock edge: none at the top of the picture (field macroblocks: of the pair row).
                if my == 0 || (field && my < 2) || self.locate(addr, 0, -1, 16, slice).is_none() {
                    continue;
                }
                let above = (my & !1).wrapping_sub(1).wrapping_mul(mb_w).wrapping_add(mx);
                if self.mbaff && addr % 2 == 0 && !field && self.field(above) {
                    // A frame macroblock under a field pair: filtered once per field, against that field's
                    // macroblock, in field lines (8.7, step 3c).
                    for j in 0..2 {
                        let ps = above - (1 - j) * mb_w;
                        let Some(p) = self.mbs[ps] else { continue };
                        for k in (0..16).step_by(4) {
                            let v = if p.intra || q.intra {
                                3
                            } else {
                                self.strength(&p, &q, blk(ps, k, 15), blk(sq, k, 0), true, false, true, limit)
                            };
                            bs[k..k + 4].fill(v);
                        }
                        let chroma = Some((cbase + j * cw, 1, 2 * cw, hline));
                        self.filter_edge(&q, base + j * w, 1, 2 * w, &bs, &[p; 16], chroma, true);
                    }
                    continue;
                }
                let Some((ps, _, yw)) = self.locate(addr, 0, -1, 16, ANY_SLICE) else { continue };
                let Some(p) = self.mbs[ps] else { continue };
                let mixed = self.mbaff && self.field(ps) != field;
                for k in (0..16).step_by(4) {
                    let v = self.strength(&p, &q, blk(ps, k, yw), blk(sq, k, 0), true, false, mixed, limit);
                    bs[k..k + 4].fill(v);
                }
                let chroma = Some((cbase, 1, cls, hline));
                self.filter_edge(&q, base, 1, ls, &bs, &[p; 16], chroma, true);
            }
        }
    }
}

/// Neighbour samples of an `n`x`n` block whose upper-left sample is at `at`, rows `ls` apart.
#[allow(clippy::too_many_arguments)]
fn edges_at(plane: &[u8], at: usize, ls: usize, n: usize, top: bool, left: bool, corner: bool) -> Edges {
    Edges {
        top: top.then(|| (0..n).map(|i| plane[at - ls + i] as i32).collect()),
        left: left.then(|| (0..n).map(|i| plane[at + i * ls - 1] as i32).collect()),
        corner: corner.then(|| plane[at - ls - 1] as i32),
    }
}

/// Chroma DC prediction when only the upper or the lower half of the left column is available (8.3.4.1-3).
fn chroma_dc_half(plane: &[u8], at: usize, ls: usize, top: bool, left: [bool; 2]) -> [u8; 64] {
    let mut p = [0u8; 64];
    for blk in 0..4 {
        let (bx, by) = ((blk % 2) * 4, (blk / 2) * 4);
        let st = top.then(|| (0..4).map(|i| plane[at - ls + bx + i] as i32).sum::<i32>());
        let sl = left[by / 4].then(|| (0..4).map(|i| plane[at + (by + i) * ls - 1] as i32).sum::<i32>());
        let dc = match (blk, st, sl) {
            (0 | 3, Some(t), Some(l)) => (t + l + 4) >> 3,
            (1, Some(t), _) | (_, Some(t), None) => (t + 2) >> 2,
            (_, _, Some(l)) => (l + 2) >> 2,
            _ => 128,
        };
        for i in 0..16 {
            p[(by + i / 4) * 8 + bx + i % 4] = dc as u8;
        }
    }
    p
}

fn finish(f: &Frame) -> Picture {
    let sps = &f.sps;
    let (w, h) = (sps.width(), sps.height());
    let stride = sps.mb_w * 16;
    let crop = |plane: &[u8], stride: usize, x0: usize, y0: usize, w: usize, h: usize| {
        let mut out = Vec::with_capacity(w * h);
        for y in 0..h {
            out.extend_from_slice(&plane[(y0 + y) * stride + x0..(y0 + y) * stride + x0 + w]);
        }
        out
    };
    Picture {
        width: w,
        height: h,
        y: crop(&f.planes[0], stride, sps.crop[0], sps.crop[2], w, h),
        u: crop(&f.planes[1], stride / 2, sps.crop[0] / 2, sps.crop[2] / 2, w.div_ceil(2), h.div_ceil(2)),
        v: crop(&f.planes[2], stride / 2, sps.crop[0] / 2, sps.crop[2] / 2, w.div_ceil(2), h.div_ceil(2)),
    }
}

/// Split an Annex-B stream at 00 00 01 / 00 00 00 01 start codes.
pub fn split_annexb(data: &[u8]) -> Vec<&[u8]> {
    let mut starts = Vec::new();
    let mut i = 0;
    while i + 3 <= data.len() {
        if data[i] == 0 && data[i + 1] == 0 && data[i + 2] == 1 {
            starts.push(i + 3);
            i += 3;
        } else {
            i += 1;
        }
    }
    let mut out = Vec::new();
    for (k, &s) in starts.iter().enumerate() {
        let mut e = starts.get(k + 1).map_or(data.len(), |&n| n - 3);
        while e > s && data[e - 1] == 0 {
            e -= 1;
        }
        if e > s {
            out.push(&data[s..e]);
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::h264enc::{IntraEncoder, encode_pps, encode_sps, escape_rbsp};

    fn stream(enc: &mut IntraEncoder, y: &[u8], u: &[u8], v: &[u8], w: u32, h: u32) -> Vec<u8> {
        let mut s = vec![0, 0, 0, 1, 0x67];
        s.extend(escape_rbsp(&encode_sps(w / 16, h / 16, 0, 0)));
        s.extend([0, 0, 0, 1, 0x68]);
        s.extend(escape_rbsp(&encode_pps()));
        s.extend(enc.encode_idr(y, u, v, w, h).unwrap());
        s
    }

    #[test]
    fn decodes_own_encoder_bit_exact() {
        let (w, h) = (48u32, 32u32);
        let y: Vec<u8> = (0..w * h).map(|i| ((i % w) * 5 + (i / w) * 3 + (i * 7919 % 13)) as u8).collect();
        let u: Vec<u8> = (0..w * h / 4).map(|i| (100 + i % 40) as u8).collect();
        let v: Vec<u8> = (0..w * h / 4).map(|i| (160 - i % 30) as u8).collect();
        for qp in [0, 22, 45] {
            let mut enc = IntraEncoder::new(w / 16, h / 16, qp);
            enc.set_deblocking(false);
            let s = stream(&mut enc, &y, &u, &v, w, h);
            let pics = IntraDecoder::new().decode_annexb(&s).unwrap();
            assert_eq!(pics.len(), 1);
            let (ry, ru, rv) = enc.reconstruction();
            assert_eq!(pics[0].y, ry, "qp {qp}");
            assert_eq!(pics[0].u, ru);
            assert_eq!(pics[0].v, rv);
        }
    }

    #[test]
    fn rejects_switching_slices() {
        let mut d = IntraDecoder::new();
        let mut s = vec![0, 0, 0, 1, 0x67];
        s.extend(escape_rbsp(&encode_sps(1, 1, 0, 0)));
        s.extend([0, 0, 0, 1, 0x68]);
        s.extend(escape_rbsp(&encode_pps()));
        d.decode_annexb(&s).unwrap();
        // first_mb 0 ('1'), slice_type SP=8 ('0001001'), then padding.
        let err = d.decode_nal(&[0x41, 0b1000_1001, 0x80]).unwrap_err();
        assert!(matches!(err, MediaError::UnsupportedFormat(m) if m.contains("switching")));
    }
}
