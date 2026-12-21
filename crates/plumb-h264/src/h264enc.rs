//! Intra-only H.264 encoder (Constrained Baseline, CAVLC, 4:2:0).
//!
//! Every frame is an IDR made of Intra16x16 macroblocks. The encoder is
//! closed-loop: predictions come from its own reconstruction, which is
//! bit-exact with any conforming decoder (intra prediction reads samples
//! before the deblocking filter, so the in-loop filter can stay enabled).
//!
//! Per macroblock the luma mode (vertical / horizontal / DC / plane) and the
//! chroma mode (DC / horizontal / vertical / plane) are picked by SAD.
//! It is a dependency-free export fallback for hosts without a hardware
//! encoder; files are larger than inter-coded streams at the same quality.

use crate::core::{MediaError, Result};

/// --- bit writer ----------------------------------------------------------
#[derive(Default)]
struct Bits {
    out: Vec<u8>,
    acc: u64,
    n: u32,
}

impl Bits {
    fn put(&mut self, len: u32, value: u32) {
        debug_assert!(len <= 32);
        if len == 0 {
            return;
        }
        self.acc = (self.acc << len) | (value as u64 & ((1u64 << len) - 1));
        self.n += len;
        while self.n >= 8 {
            self.n -= 8;
            self.out.push((self.acc >> self.n) as u8);
        }
    }
    fn flag(&mut self, b: bool) {
        self.put(1, b as u32);
    }
    fn ue(&mut self, v: u32) {
        let x = v as u64 + 1;
        let len = 64 - x.leading_zeros();
        self.put(len - 1, 0);
        self.put(len, x as u32);
    }
    fn se(&mut self, v: i32) {
        self.ue(if v > 0 { (2 * v - 1) as u32 } else { (-2 * v) as u32 });
    }
    /// rbsp_trailing_bits: stop bit then zero alignment.
    fn trailing(mut self) -> Vec<u8> {
        self.flag(true);
        if self.n > 0 {
            let pad = 8 - self.n;
            self.put(pad, 0);
        }
        self.out
    }
}

/// Insert emulation-prevention bytes (00 00 0x -> 00 00 03 0x, x <= 3).
pub fn escape_rbsp(rbsp: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(rbsp.len() + rbsp.len() / 64);
    let mut zeros = 0;
    for &b in rbsp {
        if zeros >= 2 && b <= 3 {
            out.push(3);
            zeros = 0;
        }
        out.push(b);
        zeros = if b == 0 { zeros + 1 } else { 0 };
    }
    out
}

/// --- parameter sets ------------------------------------------------------
fn level_for(mbs: u32) -> u32 {
    match mbs {
        0..=396 => 21,
        397..=1620 => 30,
        1621..=3600 => 31,
        3601..=8192 => 40,
        8193..=22080 => 51,
        _ => 52,
    }
}

/// SPS RBSP (without NAL header) for `mb_w` x `mb_h` macroblocks; crop
/// offsets are in 2-pixel units (4:2:0).
pub fn encode_sps(mb_w: u32, mb_h: u32, crop_right: u32, crop_bottom: u32) -> Vec<u8> {
    sps(mb_w, mb_h, crop_right, crop_bottom, false)
}

/// Like [`encode_sps`], plus VUI that signals BT.709 limited-range colour,
/// so players convert RGB the same way the encoder's caller did.
pub fn encode_sps_bt709(mb_w: u32, mb_h: u32, crop_right: u32, crop_bottom: u32) -> Vec<u8> {
    sps(mb_w, mb_h, crop_right, crop_bottom, true)
}

fn sps(mb_w: u32, mb_h: u32, crop_right: u32, crop_bottom: u32, bt709: bool) -> Vec<u8> {
    let mut w = Bits::default();
    // profile_idc: Baseline
    w.put(8, 66);
    // constraint_set0 + constraint_set1: Constrained Baseline
    w.put(8, 0xC0);
    w.put(8, level_for(mb_w * mb_h));
    // seq_parameter_set_id
    w.ue(0);
    // log2_max_frame_num_minus4
    w.ue(0);
    // pic_order_cnt_type
    w.ue(0);
    // log2_max_pic_order_cnt_lsb_minus4
    w.ue(0);
    // max_num_ref_frames: intra only
    w.ue(0);
    // gaps_in_frame_num_value_allowed_flag
    w.flag(false);
    w.ue(mb_w - 1);
    w.ue(mb_h - 1);
    // frame_mbs_only_flag
    w.flag(true);
    // direct_8x8_inference_flag
    w.flag(true);
    let crop = crop_right > 0 || crop_bottom > 0;
    w.flag(crop);
    if crop {
        w.ue(0);
        w.ue(crop_right);
        w.ue(0);
        w.ue(crop_bottom);
    }
    // vui_parameters_present_flag
    w.flag(bt709);
    if bt709 {
        // aspect_ratio_info_present_flag
        w.flag(false);
        // overscan_info_present_flag
        w.flag(false);
        // video_signal_type_present_flag
        w.flag(true);
        // video_format: unspecified
        w.put(3, 5);
        // video_full_range_flag
        w.flag(false);
        // colour_description_present_flag
        w.flag(true);
        // colour_primaries: BT.709
        w.put(8, 1);
        // transfer_characteristics: BT.709
        w.put(8, 1);
        // matrix_coefficients: BT.709
        w.put(8, 1);
        // chroma_loc_info_present_flag
        w.flag(false);
        // timing_info_present_flag
        w.flag(false);
        // nal_hrd_parameters_present_flag
        w.flag(false);
        // vcl_hrd_parameters_present_flag
        w.flag(false);
        // pic_struct_present_flag
        w.flag(false);
        // bitstream_restriction_flag
        w.flag(true);
        // motion_vectors_over_pic_boundaries_flag
        w.flag(true);
        // max_bytes_per_pic_denom
        w.ue(0);
        // max_bits_per_mb_denom
        w.ue(0);
        // log2_max_mv_length_horizontal
        w.ue(16);
        // log2_max_mv_length_vertical
        w.ue(16);
        // max_num_reorder_frames: no B-frames, no output delay
        w.ue(0);
        // max_dec_frame_buffering
        w.ue(1);
    }
    w.trailing()
}

/// PPS RBSP (without NAL header): CAVLC, QP base 26, deblocking control on.
pub fn encode_pps() -> Vec<u8> {
    let mut w = Bits::default();
    // pic_parameter_set_id
    w.ue(0);
    // seq_parameter_set_id
    w.ue(0);
    // entropy_coding_mode_flag: CAVLC
    w.flag(false);
    // bottom_field_pic_order_in_frame_present_flag
    w.flag(false);
    // num_slice_groups_minus1
    w.ue(0);
    // num_ref_idx_l0_default_active_minus1
    w.ue(0);
    // num_ref_idx_l1_default_active_minus1
    w.ue(0);
    // weighted_pred_flag
    w.flag(false);
    // weighted_bipred_idc
    w.put(2, 0);
    // pic_init_qp_minus26
    w.se(0);
    // pic_init_qs_minus26
    w.se(0);
    // chroma_qp_index_offset
    w.se(0);
    // deblocking_filter_control_present_flag
    w.flag(true);
    // constrained_intra_pred_flag
    w.flag(false);
    // redundant_pic_cnt_present_flag
    w.flag(false);
    w.trailing()
}

/// --- CAVLC tables (ITU-T H.264 tables 9-5, 9-7, 9-8, 9-9, 9-10) ------------
pub const COEFF_TOKEN_LEN: [[u8; 68]; 4] = [
    [
        1, 0, 0, 0, 6, 2, 0, 0, 8, 6, 3, 0, 9, 8, 7, 5, 10, 9, 8, 6, 11, 10, 9, 7, 13, 11, 10, 8, 13, 13, 11, 9, 13,
        13, 13, 10, 14, 14, 13, 11, 14, 14, 14, 13, 15, 15, 14, 14, 15, 15, 15, 14, 16, 15, 15, 15, 16, 16, 16, 15, 16,
        16, 16, 16, 16, 16, 16, 16,
    ],
    [
        2, 0, 0, 0, 6, 2, 0, 0, 6, 5, 3, 0, 7, 6, 6, 4, 8, 6, 6, 4, 8, 7, 7, 5, 9, 8, 8, 6, 11, 9, 9, 6, 11, 11, 11, 7,
        12, 11, 11, 9, 12, 12, 12, 11, 12, 12, 12, 11, 13, 13, 13, 12, 13, 13, 13, 13, 13, 14, 13, 13, 14, 14, 14, 13,
        14, 14, 14, 14,
    ],
    [
        4, 0, 0, 0, 6, 4, 0, 0, 6, 5, 4, 0, 6, 5, 5, 4, 7, 5, 5, 4, 7, 5, 5, 4, 7, 6, 6, 4, 7, 6, 6, 4, 8, 7, 7, 5, 8,
        8, 7, 6, 9, 8, 8, 7, 9, 9, 8, 8, 9, 9, 9, 8, 10, 9, 9, 9, 10, 10, 10, 10, 10, 10, 10, 10, 10, 10, 10, 10,
    ],
    [6; 68],
];

pub const COEFF_TOKEN_BITS: [[u8; 68]; 4] = [
    [
        1, 0, 0, 0, 5, 1, 0, 0, 7, 4, 1, 0, 7, 6, 5, 3, 7, 6, 5, 3, 7, 6, 5, 4, 15, 6, 5, 4, 11, 14, 5, 4, 8, 10, 13,
        4, 15, 14, 9, 4, 11, 10, 13, 12, 15, 14, 9, 12, 11, 10, 13, 8, 15, 1, 9, 12, 11, 14, 13, 8, 7, 10, 9, 12, 4, 6,
        5, 8,
    ],
    [
        3, 0, 0, 0, 11, 2, 0, 0, 7, 7, 3, 0, 7, 10, 9, 5, 7, 6, 5, 4, 4, 6, 5, 6, 7, 6, 5, 8, 15, 6, 5, 4, 11, 14, 13,
        4, 15, 10, 9, 4, 11, 14, 13, 12, 8, 10, 9, 8, 15, 14, 13, 12, 11, 10, 9, 12, 7, 11, 6, 8, 9, 8, 10, 1, 7, 6, 5,
        4,
    ],
    [
        15, 0, 0, 0, 15, 14, 0, 0, 11, 15, 13, 0, 8, 12, 14, 12, 15, 10, 11, 11, 11, 8, 9, 10, 9, 14, 13, 9, 8, 10, 9,
        8, 15, 14, 13, 13, 11, 14, 10, 12, 15, 10, 13, 12, 11, 14, 9, 12, 8, 10, 13, 8, 13, 7, 9, 12, 9, 12, 11, 10, 5,
        8, 7, 6, 1, 4, 3, 2,
    ],
    [
        3, 0, 0, 0, 0, 1, 0, 0, 4, 5, 6, 0, 8, 9, 10, 11, 12, 13, 14, 15, 16, 17, 18, 19, 20, 21, 22, 23, 24, 25, 26,
        27, 28, 29, 30, 31, 32, 33, 34, 35, 36, 37, 38, 39, 40, 41, 42, 43, 44, 45, 46, 47, 48, 49, 50, 51, 52, 53, 54,
        55, 56, 57, 58, 59, 60, 61, 62, 63,
    ],
];

pub const CHROMA_DC_TOKEN_LEN: [u8; 20] = [2, 0, 0, 0, 6, 1, 0, 0, 6, 6, 3, 0, 6, 7, 7, 6, 6, 8, 8, 7];
pub const CHROMA_DC_TOKEN_BITS: [u8; 20] = [1, 0, 0, 0, 7, 1, 0, 0, 4, 6, 1, 0, 3, 3, 2, 5, 2, 3, 2, 0];

pub const TOTAL_ZEROS_LEN: [&[u8]; 15] = [
    &[1, 3, 3, 4, 4, 5, 5, 6, 6, 7, 7, 8, 8, 9, 9, 9],
    &[3, 3, 3, 3, 3, 4, 4, 4, 4, 5, 5, 6, 6, 6, 6],
    &[4, 3, 3, 3, 4, 4, 3, 3, 4, 5, 5, 6, 5, 6],
    &[5, 3, 4, 4, 3, 3, 3, 4, 3, 4, 5, 5, 5],
    &[4, 4, 4, 3, 3, 3, 3, 3, 4, 5, 4, 5],
    &[6, 5, 3, 3, 3, 3, 3, 3, 4, 3, 6],
    &[6, 5, 3, 3, 3, 2, 3, 4, 3, 6],
    &[6, 4, 5, 3, 2, 2, 3, 3, 6],
    &[6, 6, 4, 2, 2, 3, 2, 5],
    &[5, 5, 3, 2, 2, 2, 4],
    &[4, 4, 3, 3, 1, 3],
    &[4, 4, 2, 1, 3],
    &[3, 3, 1, 2],
    &[2, 2, 1],
    &[1, 1],
];
pub const TOTAL_ZEROS_BITS: [&[u8]; 15] = [
    &[1, 3, 2, 3, 2, 3, 2, 3, 2, 3, 2, 3, 2, 3, 2, 1],
    &[7, 6, 5, 4, 3, 5, 4, 3, 2, 3, 2, 3, 2, 1, 0],
    &[5, 7, 6, 5, 4, 3, 4, 3, 2, 3, 2, 1, 1, 0],
    &[3, 7, 5, 4, 6, 5, 4, 3, 3, 2, 2, 1, 0],
    &[5, 4, 3, 7, 6, 5, 4, 3, 2, 1, 1, 0],
    &[1, 1, 7, 6, 5, 4, 3, 2, 1, 1, 0],
    &[1, 1, 5, 4, 3, 3, 2, 1, 1, 0],
    &[1, 1, 1, 3, 3, 2, 2, 1, 0],
    &[1, 0, 1, 3, 2, 1, 1, 1],
    &[1, 0, 1, 3, 2, 1, 1],
    &[0, 1, 1, 2, 1, 3],
    &[0, 1, 1, 1, 1],
    &[0, 1, 1, 1],
    &[0, 1, 1],
    &[0, 1],
];
pub const CHROMA_DC_ZEROS_LEN: [[u8; 4]; 3] = [[1, 2, 3, 3], [1, 2, 2, 0], [1, 1, 0, 0]];
pub const CHROMA_DC_ZEROS_BITS: [[u8; 4]; 3] = [[1, 1, 1, 0], [1, 1, 0, 0], [1, 0, 0, 0]];

pub const RUN_LEN: [&[u8]; 7] = [
    &[1, 1],
    &[1, 2, 2],
    &[2, 2, 2, 2],
    &[2, 2, 2, 3, 3],
    &[2, 2, 3, 3, 3, 3],
    &[2, 3, 3, 3, 3, 3, 3],
    &[3, 3, 3, 3, 3, 3, 3, 4, 5, 6, 7, 8, 9, 10, 11],
];
pub const RUN_BITS: [&[u8]; 7] = [
    &[1, 0],
    &[1, 1, 0],
    &[3, 2, 1, 0],
    &[3, 2, 1, 1, 0],
    &[3, 2, 3, 2, 1, 0],
    &[3, 0, 1, 3, 2, 5, 4],
    &[7, 6, 5, 4, 3, 2, 1, 1, 1, 1, 1, 1, 1, 1, 1],
];

/// Frame zig-zag scan as raster indices (x + 4y).
pub const ZIGZAG: [usize; 16] = [0, 1, 4, 8, 5, 2, 3, 6, 9, 12, 13, 10, 7, 11, 14, 15];

/// Largest level magnitude the Baseline escape (level_prefix 15) can carry.
const MAX_LEVEL: i32 = 2047;

/// Write one CAVLC residual block. `coeffs` is in scan order; `nc` is the
/// predicted coefficient count (-1 selects the chroma DC table).
/// Returns TotalCoeff.
fn write_residual(w: &mut Bits, coeffs: &[i32], nc: i32) -> u32 {
    let max = coeffs.len();
    let nz: Vec<usize> = (0..max).filter(|&i| coeffs[i] != 0).collect();
    let total = nz.len();
    // Highest frequency first.
    let levels: Vec<i32> = nz.iter().rev().map(|&i| coeffs[i]).collect();
    let mut t1 = 0;
    while t1 < 3 && t1 < total && levels[t1].abs() == 1 {
        t1 += 1;
    }

    let idx = total * 4 + t1;
    if nc < 0 {
        w.put(CHROMA_DC_TOKEN_LEN[idx] as u32, CHROMA_DC_TOKEN_BITS[idx] as u32);
    } else {
        let table = match nc {
            0..=1 => 0,
            2..=3 => 1,
            4..=7 => 2,
            _ => 3,
        };
        w.put(COEFF_TOKEN_LEN[table][idx] as u32, COEFF_TOKEN_BITS[table][idx] as u32);
    }
    if total == 0 {
        return 0;
    }

    for &l in &levels[..t1] {
        w.flag(l < 0);
    }
    let mut suffix_len: u32 = if total > 10 && t1 < 3 { 1 } else { 0 };
    for (k, &level) in levels.iter().enumerate().skip(t1) {
        let mut code = if level > 0 { 2 * level - 2 } else { -2 * level - 1 } as u32;
        if k == t1 && t1 < 3 {
            code -= 2;
        }
        if suffix_len == 0 {
            if code < 14 {
                w.put(code, 0);
                w.flag(true);
            } else if code < 30 {
                w.put(14, 0);
                w.flag(true);
                w.put(4, code - 14);
            } else {
                w.put(15, 0);
                w.flag(true);
                w.put(12, code - 30);
            }
        } else if code < (15 << suffix_len) {
            w.put(code >> suffix_len, 0);
            w.flag(true);
            w.put(suffix_len, code & ((1 << suffix_len) - 1));
        } else {
            w.put(15, 0);
            w.flag(true);
            w.put(12, code - (15 << suffix_len));
        }
        if suffix_len == 0 {
            suffix_len = 1;
        }
        if level.unsigned_abs() > (3 << (suffix_len - 1)) && suffix_len < 6 {
            suffix_len += 1;
        }
    }

    let last = *nz.last().unwrap();
    let mut zeros_left = last + 1 - total;
    if total < max {
        if nc < 0 {
            let (l, b) = (CHROMA_DC_ZEROS_LEN[total - 1][zeros_left], CHROMA_DC_ZEROS_BITS[total - 1][zeros_left]);
            w.put(l as u32, b as u32);
        } else {
            let (l, b) = (TOTAL_ZEROS_LEN[total - 1][zeros_left], TOTAL_ZEROS_BITS[total - 1][zeros_left]);
            w.put(l as u32, b as u32);
        }
    }
    // run_before, highest frequency first, not for the last coefficient.
    for j in (1..total).rev() {
        if zeros_left == 0 {
            break;
        }
        let run = nz[j] - nz[j - 1] - 1;
        let t = zeros_left.min(7) - 1;
        w.put(RUN_LEN[t][run] as u32, RUN_BITS[t][run] as u32);
        zeros_left -= run;
    }
    total as u32
}

/// --- transform and quantisation -------------------------------------------
const MF: [[i32; 3]; 6] = [
    [13107, 5243, 8066],
    [11916, 4660, 7490],
    [10082, 4194, 6554],
    [9362, 3647, 5825],
    [8192, 3355, 5243],
    [7282, 2893, 4559],
];
pub const V: [[i32; 3]; 6] = [[10, 16, 13], [11, 18, 14], [13, 20, 16], [14, 23, 18], [16, 25, 20], [18, 29, 23]];
const CHROMA_QP: [u32; 22] = [29, 30, 31, 32, 32, 33, 34, 34, 35, 35, 36, 36, 37, 37, 37, 38, 38, 38, 39, 39, 39, 39];

pub fn chroma_qp(qp: u32) -> u32 {
    if qp < 30 { qp } else { CHROMA_QP[(qp - 30) as usize] }
}

pub fn pos_class(i: usize) -> usize {
    let (x, y) = (i % 4, i / 4);
    match (x % 2, y % 2) {
        (0, 0) => 0,
        (1, 1) => 1,
        _ => 2,
    }
}

fn forward4(r: &[i32; 16]) -> [i32; 16] {
    let mut t = [0i32; 16];
    for y in 0..4 {
        let p = &r[y * 4..y * 4 + 4];
        let (s0, s1, s2, s3) = (p[0] + p[3], p[1] + p[2], p[1] - p[2], p[0] - p[3]);
        t[y * 4] = s0 + s1;
        t[y * 4 + 1] = 2 * s3 + s2;
        t[y * 4 + 2] = s0 - s1;
        t[y * 4 + 3] = s3 - 2 * s2;
    }
    let mut o = [0i32; 16];
    for x in 0..4 {
        let (a, b, c, d) = (t[x], t[4 + x], t[8 + x], t[12 + x]);
        let (s0, s1, s2, s3) = (a + d, b + c, b - c, a - d);
        o[x] = s0 + s1;
        o[4 + x] = 2 * s3 + s2;
        o[8 + x] = s0 - s1;
        o[12 + x] = s3 - 2 * s2;
    }
    o
}

pub fn inverse4(d: &[i32; 16]) -> [i32; 16] {
    let mut t = [0i32; 16];
    for y in 0..4 {
        let p = &d[y * 4..y * 4 + 4];
        let (e0, e1, e2, e3) = (p[0] + p[2], p[0] - p[2], (p[1] >> 1) - p[3], p[1] + (p[3] >> 1));
        t[y * 4] = e0 + e3;
        t[y * 4 + 1] = e1 + e2;
        t[y * 4 + 2] = e1 - e2;
        t[y * 4 + 3] = e0 - e3;
    }
    let mut o = [0i32; 16];
    for x in 0..4 {
        let (a, b, c, dd) = (t[x], t[4 + x], t[8 + x], t[12 + x]);
        let (e0, e1, e2, e3) = (a + c, a - c, (b >> 1) - dd, b + (dd >> 1));
        o[x] = (e0 + e3 + 32) >> 6;
        o[4 + x] = (e1 + e2 + 32) >> 6;
        o[8 + x] = (e1 - e2 + 32) >> 6;
        o[12 + x] = (e0 - e3 + 32) >> 6;
    }
    o
}

pub fn hadamard4(m: &[i32; 16]) -> [i32; 16] {
    let mut t = [0i32; 16];
    for y in 0..4 {
        let p = &m[y * 4..y * 4 + 4];
        let (s0, s1, s2, s3) = (p[0] + p[1], p[2] + p[3], p[0] - p[1], p[2] - p[3]);
        t[y * 4] = s0 + s1;
        t[y * 4 + 1] = s0 - s1;
        t[y * 4 + 2] = s2 - s3;
        t[y * 4 + 3] = s2 + s3;
    }
    let mut o = [0i32; 16];
    for x in 0..4 {
        let (a, b, c, d) = (t[x], t[4 + x], t[8 + x], t[12 + x]);
        let (s0, s1, s2, s3) = (a + b, c + d, a - b, c - d);
        o[x] = s0 + s1;
        o[4 + x] = s0 - s1;
        o[8 + x] = s2 - s3;
        o[12 + x] = s2 + s3;
    }
    o
}

fn quant(c: i32, mf: i32, f: i64, shift: u32) -> i32 {
    let v = ((c.unsigned_abs() as i64 * mf as i64 + f) >> shift) as i32;
    let v = v.min(MAX_LEVEL);
    if c < 0 { -v } else { v }
}

/// Quantise AC (positions 1..16) of a forward-transformed block in place;
/// returns whether any AC level is non-zero.
fn quant_ac(w: &mut [i32; 16], qp: u32) -> bool {
    let qbits = 15 + qp / 6;
    let f = (1i64 << qbits) / 3;
    let mut any = false;
    for i in 1..16 {
        w[i] = quant(w[i], MF[(qp % 6) as usize][pos_class(i)], f, qbits);
        any |= w[i] != 0;
    }
    any
}

/// Dequantise AC levels in place (DC slot untouched).
pub fn dequant_ac(c: &mut [i32; 16], qp: u32) {
    for i in 1..16 {
        c[i] = (c[i] * V[(qp % 6) as usize][pos_class(i)]) << (qp / 6);
    }
}

/// --- prediction ------------------------------------------------------------
pub fn clip(v: i32) -> u8 {
    v.clamp(0, 255) as u8
}

/// Neighbour samples of an `n`x`n` block at (x0, y0) in a reconstructed plane.
pub struct Edges {
    pub top: Option<Vec<i32>>,
    pub left: Option<Vec<i32>>,
    pub corner: Option<i32>,
}

fn edges(plane: &[u8], stride: usize, x0: usize, y0: usize, n: usize) -> Edges {
    edges_with(plane, stride, x0, y0, n, y0 > 0, x0 > 0, x0 > 0 && y0 > 0)
}

/// Neighbour samples with explicit availability (decoder: slice-aware).
#[allow(clippy::too_many_arguments)]
pub fn edges_with(
    plane: &[u8],
    stride: usize,
    x0: usize,
    y0: usize,
    n: usize,
    top: bool,
    left: bool,
    corner: bool,
) -> Edges {
    let top = top.then(|| (0..n).map(|i| plane[(y0 - 1) * stride + x0 + i] as i32).collect());
    let left = left.then(|| (0..n).map(|i| plane[(y0 + i) * stride + x0 - 1] as i32).collect());
    let corner = corner.then(|| plane[(y0 - 1) * stride + x0 - 1] as i32);
    Edges { top, left, corner }
}

/// Luma 16x16 prediction; `mode`: 0 V, 1 H, 2 DC, 3 plane.
pub fn predict16(e: &Edges, mode: u32) -> Option<[u8; 256]> {
    let mut p = [0u8; 256];
    match mode {
        0 => {
            let t = e.top.as_ref()?;
            for i in 0..256 {
                p[i] = t[i % 16] as u8;
            }
        }
        1 => {
            let l = e.left.as_ref()?;
            for i in 0..256 {
                p[i] = l[i / 16] as u8;
            }
        }
        2 => {
            let dc = match (&e.top, &e.left) {
                (Some(t), Some(l)) => (t.iter().sum::<i32>() + l.iter().sum::<i32>() + 16) >> 5,
                (Some(t), None) => (t.iter().sum::<i32>() + 8) >> 4,
                (None, Some(l)) => (l.iter().sum::<i32>() + 8) >> 4,
                (None, None) => 128,
            };
            p = [dc as u8; 256];
        }
        _ => {
            let (t, l, c) = (e.top.as_ref()?, e.left.as_ref()?, e.corner?);
            let top = |i: i32| if i < 0 { c } else { t[i as usize] };
            let left = |i: i32| if i < 0 { c } else { l[i as usize] };
            let mut h = 0;
            let mut v = 0;
            for k in 0..8i32 {
                h += (k + 1) * (top(8 + k) - top(6 - k));
                v += (k + 1) * (left(8 + k) - left(6 - k));
            }
            let a = 16 * (l[15] + t[15]);
            let b = (5 * h + 32) >> 6;
            let cc = (5 * v + 32) >> 6;
            for y in 0..16i32 {
                for x in 0..16i32 {
                    p[(y * 16 + x) as usize] = clip((a + b * (x - 7) + cc * (y - 7) + 16) >> 5);
                }
            }
        }
    }
    Some(p)
}

/// Chroma 8x8 prediction; `mode`: 0 DC, 1 H, 2 V, 3 plane.
pub fn predict8(e: &Edges, mode: u32) -> Option<[u8; 64]> {
    let mut p = [0u8; 64];
    match mode {
        0 => {
            for blk in 0..4 {
                let (bx, by) = ((blk % 2) * 4, (blk / 2) * 4);
                let st = e.top.as_ref().map(|t| t[bx..bx + 4].iter().sum::<i32>());
                let sl = e.left.as_ref().map(|l| l[by..by + 4].iter().sum::<i32>());
                let dc = match (blk, st, sl) {
                    (0 | 3, Some(t), Some(l)) => (t + l + 4) >> 3,
                    (1, Some(t), _) => (t + 2) >> 2,
                    (2, _, Some(l)) => (l + 2) >> 2,
                    (_, Some(t), None) => (t + 2) >> 2,
                    (_, None, Some(l)) => (l + 2) >> 2,
                    // unreachable: kept total
                    (_, Some(_), Some(l)) => (l + 2) >> 2,
                    (_, None, None) => 128,
                };
                for y in 0..4 {
                    for x in 0..4 {
                        p[(by + y) * 8 + bx + x] = dc as u8;
                    }
                }
            }
        }
        1 => {
            let l = e.left.as_ref()?;
            for i in 0..64 {
                p[i] = l[i / 8] as u8;
            }
        }
        2 => {
            let t = e.top.as_ref()?;
            for i in 0..64 {
                p[i] = t[i % 8] as u8;
            }
        }
        _ => {
            let (t, l, c) = (e.top.as_ref()?, e.left.as_ref()?, e.corner?);
            let top = |i: i32| if i < 0 { c } else { t[i as usize] };
            let left = |i: i32| if i < 0 { c } else { l[i as usize] };
            let mut h = 0;
            let mut v = 0;
            for k in 0..4i32 {
                h += (k + 1) * (top(4 + k) - top(2 - k));
                v += (k + 1) * (left(4 + k) - left(2 - k));
            }
            let a = 16 * (l[7] + t[7]);
            let b = (34 * h + 32) >> 6;
            let cc = (34 * v + 32) >> 6;
            for y in 0..8i32 {
                for x in 0..8i32 {
                    p[(y * 8 + x) as usize] = clip((a + b * (x - 3) + cc * (y - 3) + 16) >> 5);
                }
            }
        }
    }
    Some(p)
}

fn sad(src: &[u8], stride: usize, x0: usize, y0: usize, n: usize, pred: &[u8]) -> u32 {
    let mut s = 0;
    for y in 0..n {
        for x in 0..n {
            s += (src[(y0 + y) * stride + x0 + x] as i32 - pred[y * n + x] as i32).unsigned_abs();
        }
    }
    s
}

/// --- encoder ---------------------------------------------------------------
/// Total-coefficient grid for CAVLC nC prediction.
struct Counts {
    w: usize,
    v: Vec<u8>,
}

impl Counts {
    fn new(w: usize, h: usize) -> Self {
        Self { w, v: vec![0; w * h] }
    }
    fn nc(&self, x: usize, y: usize) -> i32 {
        let a = (x > 0).then(|| self.v[y * self.w + x - 1] as i32);
        let b = (y > 0).then(|| self.v[(y - 1) * self.w + x] as i32);
        match (a, b) {
            (Some(a), Some(b)) => (a + b + 1) >> 1,
            (Some(a), None) => a,
            (None, Some(b)) => b,
            (None, None) => 0,
        }
    }
    fn set(&mut self, x: usize, y: usize, n: u32) {
        self.v[y * self.w + x] = n as u8;
    }
}

pub struct IntraEncoder {
    mb_w: u32,
    mb_h: u32,
    qp: u32,
    deblock: bool,
    idr_count: u32,
    rec: [Vec<u8>; 3],
}

impl IntraEncoder {
    pub fn new(mb_w: u32, mb_h: u32, qp: u32) -> Self {
        let n = (mb_w * mb_h * 256) as usize;
        Self {
            mb_w,
            mb_h,
            qp: qp.min(51),
            deblock: true,
            idr_count: 0,
            rec: [vec![0; n], vec![0; n / 4], vec![0; n / 4]],
        }
    }

    /// Quantiser (0 = best, 51 = smallest). ~18-23 is visually transparent.
    pub fn set_qp(&mut self, qp: u32) {
        self.qp = qp.min(51);
    }

    /// Turn the in-loop deblocking filter on or off (on by default).
    pub fn set_deblocking(&mut self, on: bool) {
        self.deblock = on;
    }

    /// Reconstructed Y, U, V planes of the last frame, before deblocking.
    /// Equal to decoder output when deblocking is off.
    pub fn reconstruction(&self) -> (&[u8], &[u8], &[u8]) {
        (&self.rec[0], &self.rec[1], &self.rec[2])
    }

    /// Encode one MB-aligned YUV420 frame as an IDR access unit.
    /// Returns the NAL with a 4-byte Annex-B start code.
    pub fn encode_idr(&mut self, y: &[u8], u: &[u8], v: &[u8], width: u32, height: u32) -> Result<Vec<u8>> {
        if width != self.mb_w * 16 || height != self.mb_h * 16 {
            return Err(MediaError::InvalidData(format!(
                "encode_idr needs MB-aligned {}x{}, got {}x{}",
                self.mb_w * 16,
                self.mb_h * 16,
                width,
                height
            )));
        }
        let (w, h) = (width as usize, height as usize);
        if y.len() < w * h || u.len() < w * h / 4 || v.len() < w * h / 4 {
            return Err(MediaError::InvalidData("encode_idr: plane too small".into()));
        }

        let mut bits = Bits::default();
        // first_mb_in_slice
        bits.ue(0);
        // slice_type: I (all slices)
        bits.ue(7);
        // pic_parameter_set_id
        bits.ue(0);
        // frame_num (0 for IDR)
        bits.put(4, 0);
        // idr_pic_id
        bits.ue(self.idr_count & 0xFFFF);
        // pic_order_cnt_lsb
        bits.put(4, 0);
        // no_output_of_prior_pics_flag
        bits.flag(false);
        // long_term_reference_flag
        bits.flag(false);
        // slice_qp_delta
        bits.se(self.qp as i32 - 26);
        // disable_deblocking_filter_idc
        bits.ue(if self.deblock { 0 } else { 1 });
        if self.deblock {
            // slice_alpha_c0_offset_div2
            bits.se(0);
            // slice_beta_offset_div2
            bits.se(0);
        }

        let mut luma = Counts::new(w / 4, h / 4);
        let mut cb = Counts::new(w / 8, h / 8);
        let mut cr = Counts::new(w / 8, h / 8);
        for my in 0..self.mb_h as usize {
            for mx in 0..self.mb_w as usize {
                self.encode_mb(&mut bits, [y, u, v], w, mx, my, &mut luma, [&mut cb, &mut cr]);
            }
        }
        self.idr_count = self.idr_count.wrapping_add(1);

        let mut nal = vec![0, 0, 0, 1, 0x65];
        nal.extend_from_slice(&escape_rbsp(&bits.trailing()));
        Ok(nal)
    }

    #[allow(clippy::too_many_arguments)]
    fn encode_mb(
        &mut self,
        bits: &mut Bits,
        src: [&[u8]; 3],
        w: usize,
        mx: usize,
        my: usize,
        luma: &mut Counts,
        chroma: [&mut Counts; 2],
    ) {
        let qp = self.qp;
        let (x0, y0) = (mx * 16, my * 16);

        // Luma: best Intra16x16 mode by SAD.
        let e = edges(&self.rec[0], w, x0, y0, 16);
        let (mode, pred) = (0..4)
            .filter_map(|m| predict16(&e, m).map(|p| (m, p)))
            .min_by_key(|(_, p)| sad(src[0], w, x0, y0, 16, p))
            .unwrap();

        // raster block order (bx + 4*by)
        let mut blocks = [[0i32; 16]; 16];
        let mut dc = [0i32; 16];
        for b in 0..16 {
            let (bx, by) = ((b % 4) * 4, (b / 4) * 4);
            let mut r = [0i32; 16];
            #[allow(clippy::needless_range_loop)]
            for i in 0..16 {
                let (x, y) = (bx + i % 4, by + i / 4);
                r[i] = src[0][(y0 + y) * w + x0 + x] as i32 - pred[y * 16 + x] as i32;
            }
            blocks[b] = forward4(&r);
            dc[b] = blocks[b][0];
        }
        let mut any_ac = false;
        for blk in blocks.iter_mut() {
            any_ac |= quant_ac(blk, qp);
        }
        // Luma DC: Hadamard, halve, quantise with doubled rounding.
        let qbits = 15 + qp / 6;
        let f = (1i64 << qbits) / 3;
        let hd = hadamard4(&dc);
        let mut dc_lv = [0i32; 16];
        for i in 0..16 {
            dc_lv[i] = quant(hd[i] >> 1, MF[(qp % 6) as usize][0], 2 * f, qbits + 1);
        }

        // Chroma: one mode for both planes.
        let cqp = chroma_qp(qp);
        let (cx0, cy0, cw) = (mx * 8, my * 8, w / 2);
        let ce = [edges(&self.rec[1], cw, cx0, cy0, 8), edges(&self.rec[2], cw, cx0, cy0, 8)];
        let (cmode, cpred) = (0..4)
            .filter_map(|m| Some((m, [predict8(&ce[0], m)?, predict8(&ce[1], m)?])))
            .min_by_key(|(_, p)| sad(src[1], cw, cx0, cy0, 8, &p[0]) + sad(src[2], cw, cx0, cy0, 8, &p[1]))
            .unwrap();
        let mut cblocks = [[[0i32; 16]; 4]; 2];
        let mut cdc_lv = [[0i32; 4]; 2];
        let mut chroma_ac = false;
        let mut chroma_dc = false;
        let cqbits = 15 + cqp / 6;
        let cf = (1i64 << cqbits) / 3;
        for c in 0..2 {
            let mut d = [0i32; 4];
            for b in 0..4 {
                let (bx, by) = ((b % 2) * 4, (b / 2) * 4);
                let mut r = [0i32; 16];
                #[allow(clippy::needless_range_loop)]
                for i in 0..16 {
                    let (x, y) = (bx + i % 4, by + i / 4);
                    r[i] = src[1 + c][(cy0 + y) * cw + cx0 + x] as i32 - cpred[c][y * 8 + x] as i32;
                }
                cblocks[c][b] = forward4(&r);
                d[b] = cblocks[c][b][0];
                chroma_ac |= quant_ac(&mut cblocks[c][b], cqp);
            }
            let hd = [
                d[0] + d[1] + d[2] + d[3],
                d[0] - d[1] + d[2] - d[3],
                d[0] + d[1] - d[2] - d[3],
                d[0] - d[1] - d[2] + d[3],
            ];
            for i in 0..4 {
                cdc_lv[c][i] = quant(hd[i], MF[(cqp % 6) as usize][0], 2 * cf, cqbits + 1);
                chroma_dc |= cdc_lv[c][i] != 0;
            }
        }
        let cbp_chroma = if chroma_ac {
            2
        } else if chroma_dc {
            1
        } else {
            0
        };
        if !any_ac {
            for blk in blocks.iter_mut() {
                blk[1..].fill(0);
            }
        }
        if cbp_chroma < 2 {
            #[allow(clippy::needless_range_loop)]
            for c in 0..2 {
                #[allow(clippy::needless_range_loop)]
                for b in 0..4 {
                    cblocks[c][b][1..].fill(0);
                }
            }
        }

        // Syntax.
        let mb_type = 1 + mode + 4 * cbp_chroma + if any_ac { 12 } else { 0 };
        bits.ue(mb_type);
        // intra_chroma_pred_mode
        bits.ue(cmode);
        // mb_qp_delta
        bits.se(0);

        let scan_dc: Vec<i32> = ZIGZAG.iter().map(|&i| dc_lv[i]).collect();
        write_residual(bits, &scan_dc, luma.nc(mx * 4, my * 4));
        for b8 in 0..4 {
            for s in 0..4 {
                let bx = (b8 % 2) * 2 + s % 2;
                let by = (b8 / 2) * 2 + s / 2;
                let (gx, gy) = (mx * 4 + bx, my * 4 + by);
                let total = if any_ac {
                    let ac: Vec<i32> = ZIGZAG[1..].iter().map(|&i| blocks[by * 4 + bx][i]).collect();
                    write_residual(bits, &ac, luma.nc(gx, gy))
                } else {
                    0
                };
                luma.set(gx, gy, total);
            }
        }
        if cbp_chroma > 0 {
            for lv in &cdc_lv {
                write_residual(bits, lv, -1);
            }
        }
        for (c, counts) in chroma.into_iter().enumerate() {
            #[allow(clippy::needless_range_loop)]
            for b in 0..4 {
                let (gx, gy) = (mx * 2 + b % 2, my * 2 + b / 2);
                let total = if cbp_chroma == 2 {
                    let ac: Vec<i32> = ZIGZAG[1..].iter().map(|&i| cblocks[c][b][i]).collect();
                    write_residual(bits, &ac, counts.nc(gx, gy))
                } else {
                    0
                };
                counts.set(gx, gy, total);
            }
        }

        // Reconstruction (decoder process, 8.5.10 / 8.5.11).
        let ihd = hadamard4(&{
            let mut m = [0i32; 16];
            m.copy_from_slice(&dc_lv);
            m
        });
        let v00 = V[(qp % 6) as usize][0] * 16;
        for b in 0..16 {
            let mut c = blocks[b];
            dequant_ac(&mut c, qp);
            c[0] = if qp >= 36 {
                (ihd[b] * v00) << (qp / 6 - 6)
            } else {
                (ihd[b] * v00 + (1 << (5 - qp / 6))) >> (6 - qp / 6)
            };
            let r = inverse4(&c);
            let (bx, by) = ((b % 4) * 4, (b / 4) * 4);
            #[allow(clippy::needless_range_loop)]
            for i in 0..16 {
                let (x, y) = (bx + i % 4, by + i / 4);
                self.rec[0][(y0 + y) * w + x0 + x] = clip(pred[y * 16 + x] as i32 + r[i]);
            }
        }
        let cv00 = V[(cqp % 6) as usize][0] * 16;
        for c in 0..2 {
            let l = cdc_lv[c];
            let f = [
                l[0] + l[1] + l[2] + l[3],
                l[0] - l[1] + l[2] - l[3],
                l[0] + l[1] - l[2] - l[3],
                l[0] - l[1] - l[2] + l[3],
            ];
            for b in 0..4 {
                let mut co = cblocks[c][b];
                dequant_ac(&mut co, cqp);
                co[0] = ((f[b] * cv00) << (cqp / 6)) >> 5;
                let r = inverse4(&co);
                let (bx, by) = ((b % 2) * 4, (b / 2) * 4);
                #[allow(clippy::needless_range_loop)]
                for i in 0..16 {
                    let (x, y) = (bx + i % 4, by + i / 4);
                    self.rec[1 + c][(cy0 + y) * cw + cx0 + x] = clip(cpred[c][y * 8 + x] as i32 + r[i]);
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn exp_golomb_and_trailing_bits() {
        let mut b = Bits::default();
        // 1
        b.ue(0);
        // 00100
        b.ue(3);
        // 011
        b.se(-1);
        assert_eq!(b.trailing(), vec![0b1001_0001, 0b1100_0000]);
    }

    #[test]
    fn emulation_prevention() {
        assert_eq!(escape_rbsp(&[0, 0, 1, 0, 0, 0, 5]), vec![0, 0, 3, 1, 0, 0, 3, 0, 5]);
    }

    #[test]
    fn transform_roundtrip_is_near_lossless_at_low_qp() {
        let r: [i32; 16] = core::array::from_fn(|i| (i as i32 * 7) % 23 - 11);
        let mut c = forward4(&r);
        let dc = c[0];
        quant_ac(&mut c, 0);
        dequant_ac(&mut c, 0);
        // DC through the 4x4 path at qp 0: level = round(dc * MF / 2^15).
        let lv = quant(dc, MF[0][0], (1 << 15) / 3, 15);
        c[0] = lv * V[0][0];
        let o = inverse4(&c);
        for i in 0..16 {
            assert!((o[i] - r[i]).abs() <= 1, "{:?} vs {:?}", o, r);
        }
    }

    #[test]
    fn idr_is_deterministic_and_reconstructs() {
        let mut enc = IntraEncoder::new(2, 2, 20);
        let y: Vec<u8> = (0..32 * 32).map(|i| ((i % 32) * 4 + (i / 32) * 3) as u8).collect();
        let u = vec![120u8; 256];
        let v = vec![150u8; 256];
        let a = enc.encode_idr(&y, &u, &v, 32, 32).unwrap();
        let err: f64 =
            enc.rec[0].iter().zip(&y).map(|(a, b)| (*a as f64 - *b as f64).abs()).sum::<f64>() / y.len() as f64;
        assert!(err < 2.0, "mean luma error {err}");
        assert!(enc.rec[1].iter().all(|&c| (c as i32 - 120).abs() <= 1));
        let b = enc.encode_idr(&y, &u, &v, 32, 32).unwrap();
        assert_eq!(a.len(), b.len());
        assert_eq!(a[4], 0x65);
    }
}
