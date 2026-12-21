//! The part of H.264 a hardware decoder leaves to its caller: parameter sets and slice headers (7.3), picture order
//! counts (8.2.1), reference marking (8.2.5) and the choice of surface for each reference.
//!
//! Current limit: progressive 8-bit 4:2:0 only (no fields or MBAFF, no slice groups); gaps in frame_num are not filled in.

use std::collections::VecDeque;

use crate::core::{MediaError, Result, VideoFrame};

fn bad(s: &str) -> MediaError {
    MediaError::Codec(format!("H.264: {s}"))
}

fn unsupported(s: &str) -> MediaError {
    MediaError::UnsupportedCodec(format!("H.264 on the GPU: {s}"))
}

/// A bit reader over a NAL payload with its emulation prevention bytes removed.
struct Bits {
    data: Vec<u8>,
    at: usize,
}

impl Bits {
    /// `limit` bounds the bytes looked at, so reading a slice header does not copy the whole slice.
    fn new(payload: &[u8], limit: usize) -> Bits {
        let mut data = Vec::with_capacity(payload.len().min(limit));
        let mut zeros = 0;
        for &b in payload.iter().take(limit) {
            if zeros >= 2 && b == 3 {
                zeros = 0;
                continue;
            }
            zeros = if b == 0 { zeros + 1 } else { 0 };
            data.push(b);
        }
        Bits { data, at: 0 }
    }

    fn bit(&mut self) -> Result<u32> {
        let byte = *self.data.get(self.at / 8).ok_or_else(|| bad("a header ends early"))?;
        let bit = (byte >> (7 - self.at % 8)) & 1;
        self.at += 1;
        Ok(bit as u32)
    }

    fn flag(&mut self) -> Result<bool> {
        Ok(self.bit()? == 1)
    }

    fn u(&mut self, n: u32) -> Result<u32> {
        let mut v = 0u64;
        for _ in 0..n {
            v = v << 1 | self.bit()? as u64;
        }
        Ok(v as u32)
    }

    fn ue(&mut self) -> Result<u32> {
        let mut zeros = 0;
        while self.bit()? == 0 {
            zeros += 1;
            if zeros > 31 {
                return Err(bad("an exp-Golomb code is too long"));
            }
        }
        Ok(((1u64 << zeros) - 1 + self.u(zeros)? as u64) as u32)
    }

    fn ue_max(&mut self, max: u32, what: &str) -> Result<u32> {
        let v = self.ue()?;
        if v > max { Err(bad(what)) } else { Ok(v) }
    }

    fn se(&mut self) -> Result<i32> {
        let v = self.ue()? as i64;
        Ok(if v & 1 == 1 { (v + 1) / 2 } else { -(v / 2) } as i32)
    }

    /// Whether anything but the stop bit and its padding is left.
    fn more(&self) -> bool {
        let last = self.data.iter().rposition(|&b| b != 0);
        last.is_some_and(|i| self.at < i * 8 + 7 - self.data[i].trailing_zeros() as usize)
    }
}

/// Scaling lists as sent, in coding order: six 4x4 and two 8x8.
#[derive(Clone, Debug)]
pub(crate) struct Scaling {
    pub present: u16,
    pub use_default: u16,
    pub list4: [[u8; 16]; 6],
    pub list8: [[u8; 64]; 6],
}

fn scaling(b: &mut Bits, count: usize) -> Result<Scaling> {
    let mut out = Scaling { present: 0, use_default: 0, list4: [[0; 16]; 6], list8: [[0; 64]; 6] };
    for i in 0..count.min(12) {
        if !b.flag()? {
            continue;
        }
        let size = if i < 6 { 16 } else { 64 };
        let (mut list, mut last, mut next) = ([0u8; 64], 8i32, 8i32);
        let mut default = false;
        for (j, v) in list.iter_mut().enumerate().take(size) {
            if next != 0 {
                let delta = b.se()?;
                if !(-128..=127).contains(&delta) {
                    return Err(bad("delta_scale"));
                }
                next = (last + delta + 256) % 256;
                default |= j == 0 && next == 0;
            }
            *v = if next == 0 { last } else { next } as u8;
            last = *v as i32;
        }
        if default {
            out.use_default |= 1 << i;
        } else {
            out.present |= 1 << i;
            match i {
                0..=5 => out.list4[i].copy_from_slice(&list[..16]),
                _ => out.list8[i - 6] = list,
            }
        }
    }
    Ok(out)
}

#[derive(Clone, Debug)]
pub(crate) struct Sps {
    pub id: u8,
    pub profile: u32,
    /// constraint_set0..5_flag, set0 in bit 0.
    pub constraints: u32,
    pub level: u32,
    pub scaling: Option<Scaling>,
    pub log2_max_frame_num: u32,
    pub poc_type: u32,
    pub log2_max_poc_lsb: u32,
    pub delta_always_zero: bool,
    pub offset_non_ref: i32,
    pub offset_top_bottom: i32,
    pub ref_offsets: Vec<i32>,
    pub max_refs: u32,
    pub gaps_allowed: bool,
    pub width_mbs: u32,
    pub height_mbs: u32,
    pub direct_8x8: bool,
    /// Cropping offsets as coded (in chroma units): left, right, top, bottom.
    pub crop: [u32; 4],
    /// How many pictures may wait for a later one before being shown.
    pub reorder: usize,
}

impl Sps {
    /// The visible rectangle in luma samples: x, y, width, height.
    pub fn visible(&self) -> (usize, usize, usize, usize) {
        let [l, r, t, b] = self.crop.map(|c| c as usize * 2);
        (l, t, self.width_mbs as usize * 16 - l - r, self.height_mbs as usize * 16 - t - b)
    }

    pub fn parse(payload: &[u8]) -> Result<Sps> {
        let b = &mut Bits::new(payload, 4096);
        let profile = b.u(8)?;
        let mut constraints = 0;
        for i in 0..6 {
            constraints |= b.bit()? << i;
        }
        b.u(2)?;
        let level = b.u(8)?;
        let id = b.ue_max(31, "sps id")? as u8;
        let mut lists = None;
        if matches!(profile, 100 | 110 | 122 | 244 | 44 | 83 | 86 | 118 | 128 | 138 | 139 | 134 | 135) {
            if b.ue()? != 1 {
                return Err(unsupported("only 4:2:0 chroma"));
            }
            if b.ue()? != 0 || b.ue()? != 0 {
                return Err(unsupported("only 8-bit video"));
            }
            if b.flag()? {
                return Err(unsupported("lossless transform bypass"));
            }
            if b.flag()? {
                lists = Some(scaling(b, 8)?);
            }
        }
        let log2_max_frame_num = b.ue_max(12, "log2_max_frame_num")? + 4;
        let poc_type = b.ue_max(2, "pic_order_cnt_type")?;
        let (mut log2_max_poc_lsb, mut delta_always_zero, mut offset_non_ref, mut offset_top_bottom) = (4, false, 0, 0);
        let mut ref_offsets = Vec::new();
        if poc_type == 0 {
            log2_max_poc_lsb = b.ue_max(12, "log2_max_pic_order_cnt_lsb")? + 4;
        } else if poc_type == 1 {
            delta_always_zero = b.flag()?;
            offset_non_ref = b.se()?;
            offset_top_bottom = b.se()?;
            for _ in 0..b.ue_max(255, "num_ref_frames_in_pic_order_cnt_cycle")? {
                ref_offsets.push(b.se()?);
            }
        }
        let max_refs = b.ue_max(16, "max_num_ref_frames")?;
        let gaps_allowed = b.flag()?;
        let width_mbs = b.ue_max(1023, "picture width")? + 1;
        let height_mbs = b.ue_max(1023, "picture height")? + 1;
        if !b.flag()? {
            return Err(unsupported("interlaced video"));
        }
        let direct_8x8 = b.flag()?;
        let mut crop = [0u32; 4];
        if b.flag()? {
            for c in &mut crop {
                *c = b.ue_max(8192, "cropping")?;
            }
        }
        if (crop[0] + crop[1]) * 2 >= width_mbs * 16 || (crop[2] + crop[3]) * 2 >= height_mbs * 16 {
            return Err(bad("cropping"));
        }
        // MaxDpbMbs by level (Table A-1) bounds how many pictures can be held.
        let max_dpb_mbs: u32 = match level {
            0..=10 => 396,
            11 => 900,
            12 | 13 | 20 => 2376,
            21 => 4752,
            22 | 30 => 8100,
            31 => 18000,
            32 => 20480,
            40 | 41 => 32768,
            42 => 34816,
            50 => 110400,
            51 | 52 => 184320,
            _ => 696320,
        };
        let held = (max_dpb_mbs / (width_mbs * height_mbs)).min(16) as usize;
        let default = if profile == 66 || poc_type == 2 { 0 } else { held };
        let reorder = if b.flag()? { vui_reorder(b).ok().flatten().map_or(default, |n| n.min(16)) } else { default };
        Ok(Sps {
            id,
            profile,
            constraints,
            level,
            scaling: lists,
            log2_max_frame_num,
            poc_type,
            log2_max_poc_lsb,
            delta_always_zero,
            offset_non_ref,
            offset_top_bottom,
            ref_offsets,
            max_refs,
            gaps_allowed,
            width_mbs,
            height_mbs,
            direct_8x8,
            crop,
            reorder,
        })
    }
}

/// max_num_reorder_frames from the VUI, when its bitstream restriction is present (E.1.1).
fn vui_reorder(b: &mut Bits) -> Result<Option<usize>> {
    if b.flag()? && b.u(8)? == 255 {
        b.u(32)?;
    }
    if b.flag()? {
        b.flag()?;
    }
    if b.flag()? {
        b.u(4)?;
        if b.flag()? {
            b.u(24)?;
        }
    }
    if b.flag()? {
        b.ue()?;
        b.ue()?;
    }
    if b.flag()? {
        b.u(32)?;
        b.u(32)?;
        b.flag()?;
    }
    let mut any_hrd = false;
    for _ in 0..2 {
        if b.flag()? {
            any_hrd = true;
            let n = b.ue_max(31, "hrd cpb count")? + 1;
            b.u(8)?;
            for _ in 0..n {
                b.ue()?;
                b.ue()?;
                b.flag()?;
            }
            b.u(20)?;
        }
    }
    if any_hrd {
        b.flag()?;
    }
    b.flag()?;
    if !b.flag()? {
        return Ok(None);
    }
    b.flag()?;
    for _ in 0..4 {
        b.ue()?;
    }
    Ok(Some(b.ue()? as usize))
}

#[derive(Clone, Debug)]
pub(crate) struct Pps {
    pub id: u8,
    pub sps_id: u8,
    pub cabac: bool,
    pub bottom_field_order: bool,
    pub num_ref: [u32; 2],
    pub weighted_pred: bool,
    pub weighted_bipred: u32,
    pub init_qp: i32,
    pub init_qs: i32,
    pub chroma_offset: [i32; 2],
    pub deblocking_control: bool,
    pub constrained_intra: bool,
    pub redundant_count: bool,
    pub transform_8x8: bool,
    pub scaling: Option<Scaling>,
}

impl Pps {
    pub fn parse(payload: &[u8]) -> Result<Pps> {
        let b = &mut Bits::new(payload, 4096);
        let id = b.ue_max(255, "pps id")? as u8;
        let sps_id = b.ue_max(31, "sps id")? as u8;
        let cabac = b.flag()?;
        let bottom_field_order = b.flag()?;
        if b.ue()? != 0 {
            return Err(unsupported("slice groups"));
        }
        let num_ref = [b.ue_max(31, "num_ref_idx")? + 1, b.ue_max(31, "num_ref_idx")? + 1];
        let weighted_pred = b.flag()?;
        let weighted_bipred = b.u(2)?;
        let init_qp = b.se()?;
        let init_qs = b.se()?;
        let first = b.se()?;
        let deblocking_control = b.flag()?;
        let constrained_intra = b.flag()?;
        let redundant_count = b.flag()?;
        let (mut transform_8x8, mut second, mut lists) = (false, first, None);
        if b.more() {
            transform_8x8 = b.flag()?;
            if b.flag()? {
                lists = Some(scaling(b, 6 + 2 * transform_8x8 as usize)?);
            }
            second = b.se()?;
        }
        if ![first, second].iter().all(|o| (-12..=12).contains(o))
            || ![init_qp, init_qs].iter().all(|q| (-62..=25).contains(q))
        {
            return Err(bad("a quantiser offset is out of range"));
        }
        Ok(Pps {
            id,
            sps_id,
            cabac,
            bottom_field_order,
            num_ref,
            weighted_pred,
            weighted_bipred,
            init_qp,
            init_qs,
            chroma_offset: [first, second],
            deblocking_control,
            constrained_intra,
            redundant_count,
            transform_8x8,
            scaling: lists,
        })
    }
}

/// The parameter sets seen so far.
#[derive(Default)]
pub(crate) struct Sets {
    pub sps: Vec<Sps>,
    pub pps: Vec<Pps>,
}

impl Sets {
    pub fn add_sps(&mut self, sps: Sps) {
        self.sps.retain(|s| s.id != sps.id);
        self.sps.push(sps);
    }

    pub fn add_pps(&mut self, pps: Pps) {
        self.pps.retain(|p| p.id != pps.id);
        self.pps.push(pps);
    }
}

/// A memory management control operation: its number and arguments.
type Mmco = (u32, u32, u32);

/// What the first slice header of a picture says about the picture.
// only the VA-API decoder builds lists
#[allow(dead_code)]
#[derive(Debug, Clone)]
pub(crate) struct Slice {
    pub first_mb: u32,
    pub intra: bool,
    pub idr: bool,
    pub reference: bool,
    pub sps_id: u8,
    pub pps_id: u8,
    pub frame_num: u32,
    pub idr_pic_id: u32,
    poc_lsb: u32,
    delta_bottom: i32,
    delta: [i32; 2],
    pub long_term_idr: bool,
    /// `None` for sliding window marking.
    mmco: Option<Vec<Mmco>>,
    /// 0 P, 1 B, 2 I, 3 SP, 4 SI.
    pub kind: u32,
    pub direct_spatial: bool,
    /// Active references per list (zero for a list the slice does not use).
    pub num_ref: [u32; 2],
    /// The reference list modification commands as coded, per list: (idc, value).
    pub modifications: [Vec<(u32, u32)>; 2],
    pub weights: Option<Weights>,
    pub cabac_init_idc: u32,
    pub qp_delta: i32,
    /// disable_deblocking_filter_idc and the two offsets, halved as coded.
    pub deblock: (u32, i32, i32),
    /// Bits of the header up to the slice data, counting the NAL header byte but not emulation prevention bytes.
    pub header_bits: usize,
}

// the VA-API decoder reads the fields other decoders ignore
/// The prediction weight table of a slice.
#[allow(dead_code)]
#[derive(Debug, Clone, Default)]
pub(crate) struct Weights {
    /// log2 of the luma and the chroma denominator.
    pub denominators: [u32; 2],
    /// Per list and reference: luma (weight, offset) and chroma [(weight, offset); 2], each when sent.
    pub entries: [Vec<(Option<(i32, i32)>, Option<[(i32, i32); 2]>)>; 2],
}

impl Slice {
    pub fn parse(nal: &[u8], sets: &Sets) -> Result<Slice> {
        let header = *nal.first().ok_or_else(|| bad("an empty NAL unit"))?;
        let (idr, reference) = (header & 0x1f == 5, header & 0x60 != 0);
        let b = &mut Bits::new(&nal[1..], 2048);
        let first_mb = b.ue()?;
        let kind = b.ue_max(9, "slice_type")? % 5;
        let pps_id = b.ue_max(255, "pps id")? as u8;
        let pps = sets.pps.iter().find(|p| p.id == pps_id).ok_or_else(|| bad("a slice names a missing PPS"))?;
        let sps = sets.sps.iter().find(|s| s.id == pps.sps_id).ok_or_else(|| bad("a PPS names a missing SPS"))?;
        let frame_num = b.u(sps.log2_max_frame_num)?;
        let idr_pic_id = if idr { b.ue_max(65535, "idr_pic_id")? } else { 0 };
        let (mut poc_lsb, mut delta_bottom, mut delta) = (0, 0, [0; 2]);
        if sps.poc_type == 0 {
            poc_lsb = b.u(sps.log2_max_poc_lsb)?;
            if pps.bottom_field_order {
                delta_bottom = b.se()?;
            }
        } else if sps.poc_type == 1 && !sps.delta_always_zero {
            delta[0] = b.se()?;
            if pps.bottom_field_order {
                delta[1] = b.se()?;
            }
        }
        if pps.redundant_count {
            b.ue()?;
        }
        // Slice types: 0 P, 1 B, 2 I, 3 SP, 4 SI.
        let (b_slice, intra) = (kind == 1, kind == 2 || kind == 4);
        let direct_spatial = if b_slice { b.flag()? } else { false };
        let mut num_ref = [0, 0];
        let mut modifications = [Vec::new(), Vec::new()];
        if !intra {
            num_ref = [pps.num_ref[0], if b_slice { pps.num_ref[1] } else { 0 }];
            if b.flag()? {
                num_ref[0] = b.ue_max(31, "num_ref_idx")? + 1;
                if b_slice {
                    num_ref[1] = b.ue_max(31, "num_ref_idx")? + 1;
                }
            }
            #[allow(clippy::needless_range_loop)]
            for list in 0..1 + b_slice as usize {
                if b.flag()? {
                    for step in 0.. {
                        match b.ue_max(3, "modification_of_pic_nums_idc")? {
                            3 => break,
                            _ if step > 64 => return Err(bad("the reference list is changed too often")),
                            idc => modifications[list].push((idc, b.ue()?)),
                        };
                    }
                }
            }
        }
        let mut weights = None;
        if (pps.weighted_pred && (kind == 0 || kind == 3)) || (pps.weighted_bipred == 1 && b_slice) {
            let mut table = Weights {
                denominators: [b.ue_max(7, "luma_log2_weight_denom")?, b.ue_max(7, "chroma_log2_weight_denom")?],
                entries: [Vec::new(), Vec::new()],
            };
            #[allow(clippy::needless_range_loop)]
            for list in 0..1 + b_slice as usize {
                for _ in 0..num_ref[list] {
                    let luma = if b.flag()? { Some((b.se()?, b.se()?)) } else { None };
                    let chroma = if b.flag()? { Some([(b.se()?, b.se()?), (b.se()?, b.se()?)]) } else { None };
                    table.entries[list].push((luma, chroma));
                }
            }
            weights = Some(table);
        }
        let (mut long_term_idr, mut mmco) = (false, None);
        if reference {
            if idr {
                b.flag()?;
                long_term_idr = b.flag()?;
            } else if b.flag()? {
                let mut ops = Vec::new();
                loop {
                    let op = b.ue_max(6, "memory_management_control_operation")?;
                    if op == 0 {
                        break;
                    }
                    let first = if op == 5 { 0 } else { b.ue()? };
                    let second = if op == 3 { b.ue()? } else { 0 };
                    ops.push((op, first, second));
                    if ops.len() > 66 {
                        return Err(bad("too many memory management operations"));
                    }
                }
                mmco = Some(ops);
            }
        }
        let cabac_init_idc = if pps.cabac && !intra { b.ue_max(2, "cabac_init_idc")? } else { 0 };
        let qp_delta = b.se()?;
        if kind == 3 || kind == 4 {
            if kind == 3 {
                b.flag()?;
            }
            b.se()?;
        }
        let mut deblock = (0, 0, 0);
        if pps.deblocking_control {
            deblock.0 = b.ue_max(2, "disable_deblocking_filter_idc")?;
            if deblock.0 != 1 {
                deblock.1 = b.se()?;
                deblock.2 = b.se()?;
            }
        }
        let header_bits = 8 + b.at;
        Ok(Slice {
            first_mb,
            intra,
            idr,
            reference,
            sps_id: sps.id,
            pps_id,
            frame_num,
            idr_pic_id,
            poc_lsb,
            delta_bottom,
            delta,
            long_term_idr,
            mmco,
            kind,
            direct_spatial,
            num_ref,
            modifications,
            weights,
            cabac_init_idc,
            qp_delta,
            deblock,
            header_bits,
        })
    }
}

/// A picture kept for prediction, in the decoder surface `slot`.
#[derive(Debug, Clone, Copy)]
pub(crate) struct Reference {
    pub slot: usize,
    pub frame_num: u32,
    /// The long-term index, for a long-term reference.
    pub long_term: Option<u32>,
    pub poc: [i32; 2],
}

/// The references and counters that carry over from picture to picture.
#[derive(Default)]
pub(crate) struct Dpb {
    pub refs: Vec<Reference>,
    prev_msb: i32,
    prev_lsb: i32,
    prev_frame_num: u32,
    prev_offset: i32,
    max_long: Option<u32>,
}

/// The order counts of the picture about to be decoded.
#[derive(Debug, Clone, Copy)]
pub(crate) struct Order {
    pub poc: [i32; 2],
    msb: i32,
    offset: i32,
}

impl Dpb {
    pub fn order(&self, sps: &Sps, s: &Slice) -> Order {
        let max_frame_num = 1i32 << sps.log2_max_frame_num;
        let offset = if s.idr {
            0
        } else if self.prev_frame_num > s.frame_num {
            self.prev_offset.wrapping_add(max_frame_num)
        } else {
            self.prev_offset
        };
        let mut msb = 0;
        let poc = match sps.poc_type {
            0 => {
                let (prev_msb, prev_lsb) = if s.idr { (0, 0) } else { (self.prev_msb, self.prev_lsb) };
                let (lsb, max) = (s.poc_lsb as i32, 1i32 << sps.log2_max_poc_lsb);
                msb = if lsb < prev_lsb && prev_lsb - lsb >= max / 2 {
                    prev_msb.wrapping_add(max)
                } else if lsb > prev_lsb && lsb - prev_lsb > max / 2 {
                    prev_msb.wrapping_sub(max)
                } else {
                    prev_msb
                };
                let top = msb.wrapping_add(lsb);
                [top, top.wrapping_add(s.delta_bottom)]
            }
            1 => {
                let count = sps.ref_offsets.len() as i64;
                let mut n = if count != 0 { offset as i64 + s.frame_num as i64 } else { 0 };
                if !s.reference && n > 0 {
                    n -= 1;
                }
                let mut expected = 0i64;
                if n > 0 {
                    let cycle: i64 = sps.ref_offsets.iter().map(|&o| o as i64).sum();
                    expected = (n - 1) / count * cycle
                        + sps.ref_offsets.iter().take(((n - 1) % count) as usize + 1).map(|&o| o as i64).sum::<i64>();
                }
                if !s.reference {
                    expected += sps.offset_non_ref as i64;
                }
                let top = (expected as i32).wrapping_add(s.delta[0]);
                [top, top.wrapping_add(sps.offset_top_bottom).wrapping_add(s.delta[1])]
            }
            _ => {
                let v = if s.idr {
                    0
                } else {
                    (offset.wrapping_add(s.frame_num as i32)).wrapping_mul(2) - !s.reference as i32
                };
                [v, v]
            }
        };
        Order { poc, msb, offset }
    }

    /// A surface no reference occupies, out of `slots`.
    pub fn free_slot(&self, slots: usize) -> Option<usize> {
        (0..slots).find(|&i| self.refs.iter().all(|r| r.slot != i))
    }

    // only the VA-API decoder reads it
    /// The reference picture lists of a slice (8.2.4): initial order, then the slice's modifications. A list is
    /// `num_ref` long, with `None` where it has no picture.
    #[allow(dead_code)]
    pub fn lists(&self, sps: &Sps, s: &Slice, order: Order) -> [Vec<Option<Reference>>; 2] {
        let max_frame_num = 1i64 << sps.log2_max_frame_num;
        let pic_num = |r: &Reference| {
            if i64::from(r.frame_num) > i64::from(s.frame_num) {
                i64::from(r.frame_num) - max_frame_num
            } else {
                i64::from(r.frame_num)
            }
        };
        let count = |r: &Reference| r.poc[0].min(r.poc[1]);
        let mut short: Vec<Reference> = self.refs.iter().filter(|r| r.long_term.is_none()).copied().collect();
        let mut long: Vec<Reference> = self.refs.iter().filter(|r| r.long_term.is_some()).copied().collect();
        long.sort_by_key(|r| r.long_term);
        let mut lists: [Vec<Option<Reference>>; 2] = [Vec::new(), Vec::new()];
        if s.kind == 1 {
            let current = order.poc[0].min(order.poc[1]);
            let (mut before, mut after): (Vec<Reference>, Vec<Reference>) =
                short.iter().copied().partition(|r| count(r) < current);
            before.sort_by_key(|r| std::cmp::Reverse(count(r)));
            after.sort_by_key(count);
            let first: Vec<Reference> = before.iter().chain(&after).chain(&long).copied().collect();
            let mut second: Vec<Reference> = after.iter().chain(&before).chain(&long).copied().collect();
            if second.len() > 1 && first.iter().zip(&second).all(|(a, b)| a.slot == b.slot) {
                second.swap(0, 1);
            }
            lists = [first.into_iter().map(Some).collect(), second.into_iter().map(Some).collect()];
        } else if !s.intra {
            short.sort_by_key(|r| std::cmp::Reverse(pic_num(r)));
            lists[0] = short.into_iter().chain(long).map(Some).collect();
        }
        for (list, entries) in lists.iter_mut().enumerate() {
            let num = s.num_ref[list] as usize;
            entries.resize(num, None);
            let (mut predicted, mut at) = (i64::from(s.frame_num), 0);
            for &(idc, value) in &s.modifications[list] {
                if at >= num {
                    break;
                }
                let pick = if idc == 2 {
                    self.refs.iter().find(|r| r.long_term == Some(value))
                } else {
                    let step = i64::from(value) + 1;
                    predicted = if idc == 0 { predicted - step } else { predicted + step };
                    if predicted < 0 {
                        predicted += max_frame_num;
                    } else if predicted >= max_frame_num {
                        predicted -= max_frame_num;
                    }
                    let wanted = if predicted > i64::from(s.frame_num) { predicted - max_frame_num } else { predicted };
                    self.refs.iter().find(|r| r.long_term.is_none() && pic_num(r) == wanted)
                };
                if let Some(&pick) = pick {
                    entries.insert(at, Some(pick));
                    at += 1;
                    let mut i = at;
                    while i < entries.len() {
                        if entries[i].is_some_and(|r| r.slot == pick.slot) {
                            entries.remove(i);
                        } else {
                            i += 1;
                        }
                    }
                    entries.truncate(num);
                }
            }
        }
        lists
    }

    /// Marks references after the picture in `slot` was decoded. True when it reset the order counts (operation 5),
    /// so pictures before it must all be shown first.
    pub fn mark(&mut self, sps: &Sps, s: &Slice, order: Order, slot: usize) -> bool {
        let max_frame_num = 1i64 << sps.log2_max_frame_num;
        let wrapped = |fn_: u32| if fn_ > s.frame_num { fn_ as i64 - max_frame_num } else { fn_ as i64 };
        let mut current = Reference { slot, frame_num: s.frame_num, long_term: None, poc: order.poc };
        let mut reset = false;
        if s.reference {
            if s.idr {
                self.refs.clear();
                current.long_term = s.long_term_idr.then_some(0);
                self.max_long = current.long_term;
            } else if let Some(ops) = &s.mmco {
                for &(op, a, c) in ops {
                    let target = s.frame_num as i64 - (a as i64 + 1);
                    match op {
                        1 => self.refs.retain(|r| r.long_term.is_some() || wrapped(r.frame_num) != target),
                        2 => self.refs.retain(|r| r.long_term != Some(a)),
                        3 => {
                            self.refs.retain(|r| r.long_term != Some(c));
                            if let Some(r) =
                                self.refs.iter_mut().find(|r| r.long_term.is_none() && wrapped(r.frame_num) == target)
                            {
                                r.long_term = Some(c);
                            }
                        }
                        4 => {
                            self.max_long = a.checked_sub(1);
                            let max = self.max_long;
                            self.refs.retain(|r| r.long_term.is_none_or(|i| max.is_some_and(|m| i <= m)));
                        }
                        5 => {
                            self.refs.clear();
                            self.max_long = None;
                            reset = true;
                        }
                        _ => {
                            self.refs.retain(|r| r.long_term != Some(a));
                            current.long_term = Some(a);
                        }
                    }
                }
            }
            if reset {
                current.frame_num = 0;
                let low = current.poc[0].min(current.poc[1]);
                current.poc = [current.poc[0] - low, current.poc[1] - low];
            }
            // The sliding window, and a bound on streams whose operations do not make room.
            while self.refs.len() >= sps.max_refs.max(1) as usize {
                let oldest = (0..self.refs.len())
                    .min_by_key(|&i| (self.refs[i].long_term.is_some(), wrapped(self.refs[i].frame_num)));
                let Some(oldest) = oldest else { break };
                self.refs.remove(oldest);
            }
            self.refs.push(current);
            if sps.poc_type == 0 {
                (self.prev_msb, self.prev_lsb) =
                    if reset { (0, current.poc[0]) } else { (order.msb, s.poc_lsb as i32) };
            }
        }
        self.prev_frame_num = if reset { 0 } else { s.frame_num };
        self.prev_offset = if reset { 0 } else { order.offset };
        reset
    }
}

/// Puts decoded pictures in display order: each waits until more than `depth` are held.
#[derive(Default)]
pub(crate) struct Display {
    /// Order count, timestamp, picture.
    held: Vec<(i32, i64, VideoFrame)>,
    out: VecDeque<(VideoFrame, i64)>,
}

impl Display {
    pub fn push(&mut self, count: i32, pts: i64, frame: VideoFrame, depth: usize) {
        self.held.push((count, pts, frame));
        self.show(depth);
    }

    /// Shows waiting pictures, earliest first, until at most `keep` are left.
    pub fn show(&mut self, keep: usize) {
        while self.held.len() > keep {
            let Some(next) = (0..self.held.len()).min_by_key(|&i| self.held[i].0) else { break };
            let (_, pts, frame) = self.held.remove(next);
            self.out.push_back((frame, pts));
        }
    }

    pub fn pop(&mut self) -> Option<(VideoFrame, i64)> {
        self.out.pop_front()
    }
}
