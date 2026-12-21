//! SILK frame decoder: indices, pulses, NLSF to LPC, gains, pitch and LTP, excitation, synthesis, stereo prediction, and the per frame driver with VAD and LBRR flags.

use super::math::*;
use super::resampler::Resampler;
use super::tables::*;
use crate::rc::RangeDecoder;

const TYPE_VOICED: i32 = 2;
const NLSF_QUANT_MAX_AMPLITUDE: i32 = 4;
const MAX_SUBFR: usize = 4;
const SHELL: usize = 16;
const MAX_PULSES: i32 = 16;
const STEREO_INTERP_LEN_MS: usize = 8;
const BWE_AFTER_LOSS_Q16: i32 = 63570;

struct Codebook {
    order: usize,
    quant_step_q16: i32,
    cb1: &'static [u8],
    wght: &'static [i16],
    cb1_icdf: &'static [u8],
    pred: &'static [u8],
    ec_sel: &'static [u8],
    ec_icdf: &'static [u8],
    delta_min: &'static [i16],
}

const CB_NB_MB: Codebook = Codebook {
    order: 10,
    quant_step_q16: 11796,
    cb1: &SILK_NLSF_CB1_NB_MB_Q8,
    wght: &SILK_NLSF_CB1_WGHT_Q9_NB_MB,
    cb1_icdf: &SILK_NLSF_CB1_ICDF_NB_MB,
    pred: &SILK_NLSF_PRED_NB_MB_Q8,
    ec_sel: &SILK_NLSF_CB2_SELECT_NB_MB,
    ec_icdf: &SILK_NLSF_CB2_ICDF_NB_MB,
    delta_min: &SILK_NLSF_DELTA_MIN_NB_MB_Q15,
};
const CB_WB: Codebook = Codebook {
    order: 16,
    quant_step_q16: 9830,
    cb1: &SILK_NLSF_CB1_WB_Q8,
    wght: &SILK_NLSF_CB1_WB_WGHT_Q9,
    cb1_icdf: &SILK_NLSF_CB1_ICDF_WB,
    pred: &SILK_NLSF_PRED_WB_Q8,
    ec_sel: &SILK_NLSF_CB2_SELECT_WB,
    ec_icdf: &SILK_NLSF_CB2_ICDF_WB,
    delta_min: &SILK_NLSF_DELTA_MIN_WB_Q15,
};

#[derive(Default, Clone)]
struct Indices {
    gains: [i32; MAX_SUBFR],
    nlsf: [i32; 17],
    interp: i32,
    lag: i32,
    contour: i32,
    per: usize,
    ltp: [i32; MAX_SUBFR],
    ltp_scale: usize,
    seed: i32,
    signal_type: i32,
    quant_offset: i32,
}

pub(crate) struct Channel {
    fs_khz: usize,
    nb_subfr: usize,
    frame_length: usize,
    subfr_length: usize,
    ltp_mem_length: usize,
    lpc_order: usize,
    first_frame_after_reset: bool,
    prev_gain_q16: i32,
    last_gain_index: i32,
    lag_prev: i32,
    prev_signal_type: i32,
    ec_prev_signal_type: i32,
    ec_prev_lag_index: i32,
    out_buf: Vec<i16>,
    slpc: [i32; 16],
    prev_nlsf: [i32; 16],
    indices: Indices,
    frames_per_packet: usize,
    frames_decoded: usize,
    vad: [bool; 3],
    lbrr_flag: bool,
    lbrr_flags: [bool; 3],
    resampler: Resampler,
    loss_count: u32,
}

impl Channel {
    fn new() -> Self {
        let mut c = Self {
            fs_khz: 0,
            nb_subfr: 4,
            frame_length: 0,
            subfr_length: 0,
            ltp_mem_length: 0,
            lpc_order: 10,
            first_frame_after_reset: true,
            prev_gain_q16: 65536,
            last_gain_index: 10,
            lag_prev: 100,
            prev_signal_type: 0,
            ec_prev_signal_type: 0,
            ec_prev_lag_index: 0,
            out_buf: vec![0; 480 + 160],
            slpc: [0; 16],
            prev_nlsf: [0; 16],
            indices: Indices::default(),
            frames_per_packet: 1,
            frames_decoded: 0,
            vad: [false; 3],
            lbrr_flag: false,
            lbrr_flags: [false; 3],
            resampler: Resampler::new(16000, 48000),
            loss_count: 0,
        };
        c.set_fs(16, 4);
        c.first_frame_after_reset = true;
        c
    }

    fn set_fs(&mut self, fs_khz: usize, nb_subfr: usize) {
        self.nb_subfr = nb_subfr;
        self.subfr_length = 5 * fs_khz;
        let frame_length = nb_subfr * self.subfr_length;
        let changed = self.fs_khz != fs_khz;
        if changed {
            self.resampler = Resampler::new(fs_khz as i32 * 1000, 48000);
            self.ltp_mem_length = 20 * fs_khz;
            self.lpc_order = if fs_khz == 16 { 16 } else { 10 };
            self.first_frame_after_reset = true;
            self.lag_prev = 100;
            self.last_gain_index = 10;
            self.prev_signal_type = 0;
            self.out_buf.iter_mut().for_each(|v| *v = 0);
            self.slpc = [0; 16];
            self.fs_khz = fs_khz;
        }
        self.frame_length = frame_length;
    }

    fn codebook(&self) -> &'static Codebook {
        if self.fs_khz == 16 { &CB_WB } else { &CB_NB_MB }
    }

    fn reset_state(&mut self) {
        self.out_buf.iter_mut().for_each(|v| *v = 0);
        self.slpc = [0; 16];
        self.lag_prev = 100;
        self.last_gain_index = 10;
        self.prev_signal_type = 0;
        self.first_frame_after_reset = true;
    }
}

fn icdf(dec: &mut RangeDecoder, table: &[u8]) -> i32 {
    dec.icdf(table, 8) as i32
}

fn nlsf_unpack(cb: &Codebook, index: usize, ec_ix: &mut [usize; 16], pred: &mut [i32; 16]) {
    let sel = &cb.ec_sel[index * cb.order / 2..];
    for i in (0..cb.order).step_by(2) {
        let entry = i32::from(sel[i / 2]);
        ec_ix[i] = ((entry >> 1) & 7) as usize * (2 * NLSF_QUANT_MAX_AMPLITUDE as usize + 1);
        pred[i] = i32::from(cb.pred[i + (entry & 1) as usize * (cb.order - 1)]);
        ec_ix[i + 1] = ((entry >> 5) & 7) as usize * (2 * NLSF_QUANT_MAX_AMPLITUDE as usize + 1);
        pred[i + 1] = i32::from(cb.pred[i + ((entry >> 4) & 1) as usize * (cb.order - 1) + 1]);
    }
}

fn decode_indices(c: &mut Channel, dec: &mut RangeDecoder, frame: usize, lbrr: bool, cond: bool) {
    let ix = if lbrr || c.vad[frame] {
        icdf(dec, &SILK_TYPE_OFFSET_VAD_ICDF) + 2
    } else {
        icdf(dec, &SILK_TYPE_OFFSET_NO_VAD_ICDF)
    };
    c.indices.signal_type = ix >> 1;
    c.indices.quant_offset = ix & 1;
    if cond {
        c.indices.gains[0] = icdf(dec, &SILK_DELTA_GAIN_ICDF);
    } else {
        c.indices.gains[0] = icdf(dec, &SILK_GAIN_ICDF[c.indices.signal_type as usize]) << 3;
        c.indices.gains[0] += icdf(dec, &SILK_UNIFORM8_ICDF);
    }
    for i in 1..c.nb_subfr {
        c.indices.gains[i] = icdf(dec, &SILK_DELTA_GAIN_ICDF);
    }
    let cb = c.codebook();
    let n_vectors = 32;
    let start = (c.indices.signal_type >> 1) as usize * n_vectors;
    c.indices.nlsf[0] = icdf(dec, &cb.cb1_icdf[start..]);
    let mut ec_ix = [0usize; 16];
    let mut pred = [0i32; 16];
    nlsf_unpack(cb, c.indices.nlsf[0] as usize, &mut ec_ix, &mut pred);
    #[allow(clippy::needless_range_loop)]
    for i in 0..cb.order {
        let mut v = icdf(dec, &cb.ec_icdf[ec_ix[i]..]);
        if v == 0 {
            v -= icdf(dec, &SILK_NLSF_EXT_ICDF);
        } else if v == 2 * NLSF_QUANT_MAX_AMPLITUDE {
            v += icdf(dec, &SILK_NLSF_EXT_ICDF);
        }
        c.indices.nlsf[i + 1] = v - NLSF_QUANT_MAX_AMPLITUDE;
    }
    c.indices.interp = if c.nb_subfr == MAX_SUBFR { icdf(dec, &SILK_NLSF_INTERPOLATION_FACTOR_ICDF) } else { 4 };
    if c.indices.signal_type == TYPE_VOICED {
        let mut absolute = true;
        if cond && c.ec_prev_signal_type == TYPE_VOICED {
            let mut delta = icdf(dec, &SILK_PITCH_DELTA_ICDF);
            if delta > 0 {
                delta -= 9;
                c.indices.lag = c.ec_prev_lag_index + delta;
                absolute = false;
            }
        }
        if absolute {
            c.indices.lag = icdf(dec, &SILK_PITCH_LAG_ICDF) * (c.fs_khz as i32 >> 1);
            let low: &[u8] = match c.fs_khz {
                16 => &SILK_UNIFORM8_ICDF,
                12 => &SILK_UNIFORM6_ICDF,
                _ => &SILK_UNIFORM4_ICDF,
            };
            c.indices.lag += icdf(dec, low);
        }
        c.ec_prev_lag_index = c.indices.lag;
        let contour: &[u8] = match (c.fs_khz == 8, c.nb_subfr == MAX_SUBFR) {
            (true, true) => &SILK_PITCH_CONTOUR_NB_ICDF,
            (true, false) => &SILK_PITCH_CONTOUR_10_MS_NB_ICDF,
            (false, true) => &SILK_PITCH_CONTOUR_ICDF,
            (false, false) => &SILK_PITCH_CONTOUR_10_MS_ICDF,
        };
        c.indices.contour = icdf(dec, contour);
        c.indices.per = icdf(dec, &SILK_LTP_PER_INDEX_ICDF) as usize;
        let table: &[u8] = match c.indices.per {
            0 => &SILK_LTP_GAIN_ICDF_0,
            1 => &SILK_LTP_GAIN_ICDF_1,
            _ => &SILK_LTP_GAIN_ICDF_2,
        };
        for k in 0..c.nb_subfr {
            c.indices.ltp[k] = icdf(dec, table);
        }
        c.indices.ltp_scale = if cond { 0 } else { icdf(dec, &SILK_LTP_SCALE_ICDF) as usize };
    }
    c.ec_prev_signal_type = c.indices.signal_type;
    c.indices.seed = icdf(dec, &SILK_UNIFORM4_ICDF);
}

fn shell_split(dec: &mut RangeDecoder, p: i32, table: &[u8]) -> (i32, i32) {
    if p > 0 {
        let at = SILK_SHELL_CODE_TABLE_OFFSETS[p as usize] as usize;
        let a = icdf(dec, &table[at..]);
        (a, p - a)
    } else {
        (0, 0)
    }
}

fn shell_tree(dec: &mut RangeDecoder, total: i32, out: &mut [i32]) {
    if out.len() == 1 {
        out[0] = total;
        return;
    }
    let table: &[u8] = match out.len() {
        16 => &SILK_SHELL_CODE_TABLE3,
        8 => &SILK_SHELL_CODE_TABLE2,
        4 => &SILK_SHELL_CODE_TABLE1,
        _ => &SILK_SHELL_CODE_TABLE0,
    };
    let (a, b) = shell_split(dec, total, table);
    let (left, right) = out.split_at_mut(out.len() / 2);
    shell_tree(dec, a, left);
    shell_tree(dec, b, right);
}

fn shell_decode(dec: &mut RangeDecoder, out: &mut [i32], total: i32) {
    shell_tree(dec, total, &mut out[..SHELL]);
}

fn decode_pulses(dec: &mut RangeDecoder, pulses: &mut [i32], signal_type: i32, quant_offset: i32, frame_length: usize) {
    let rate = icdf(dec, &SILK_RATE_LEVELS_ICDF[(signal_type >> 1) as usize]) as usize;
    let mut iter = frame_length >> 4;
    if iter * SHELL < frame_length {
        iter += 1;
    }
    let mut sums = vec![0i32; iter];
    let mut shifts = vec![0u32; iter];
    for i in 0..iter {
        sums[i] = icdf(dec, &SILK_PULSES_PER_BLOCK_ICDF[rate]);
        while sums[i] == MAX_PULSES + 1 {
            shifts[i] += 1;
            let at = usize::from(shifts[i] == 10);
            sums[i] = icdf(dec, &SILK_PULSES_PER_BLOCK_ICDF[9][at..]);
        }
    }
    for i in 0..iter {
        let slot = &mut pulses[i * SHELL..(i + 1) * SHELL];
        if sums[i] > 0 {
            shell_decode(dec, slot, sums[i]);
        } else {
            slot.iter_mut().for_each(|v| *v = 0);
        }
    }
    for i in 0..iter {
        if shifts[i] > 0 {
            for k in 0..SHELL {
                let mut abs_q = pulses[i * SHELL + k];
                for _ in 0..shifts[i] {
                    abs_q = (abs_q << 1) + icdf(dec, &SILK_LSB_ICDF);
                }
                pulses[i * SHELL + k] = abs_q;
            }
            sums[i] |= (shifts[i] as i32) << 5;
        }
    }
    let table = &SILK_SIGN_ICDF[(7 * (quant_offset + 2 * signal_type)) as usize..];
    let blocks = (frame_length + SHELL / 2) >> 4;
    for i in 0..blocks {
        let p = sums[i];
        if p > 0 {
            let cdf = [table[(p & 0x1F).min(6) as usize], 0];
            for j in 0..SHELL {
                if pulses[i * SHELL + j] > 0 {
                    pulses[i * SHELL + j] *= icdf(dec, &cdf) * 2 - 1;
                }
            }
        }
    }
}

fn nlsf_stabilize(nlsf: &mut [i32], delta_min: &[i16], l: usize) {
    let dm = |i: usize| i32::from(delta_min[i]);
    let mut loops = 0;
    while loops < 20 {
        let mut min_diff = nlsf[0] - dm(0);
        let mut idx = 0;
        for i in 1..l {
            let diff = nlsf[i] - (nlsf[i - 1] + dm(i));
            if diff < min_diff {
                min_diff = diff;
                idx = i;
            }
        }
        let diff = (1 << 15) - (nlsf[l - 1] + dm(l));
        if diff < min_diff {
            min_diff = diff;
            idx = l;
        }
        if min_diff >= 0 {
            return;
        }
        if idx == 0 {
            nlsf[0] = dm(0);
        } else if idx == l {
            nlsf[l - 1] = (1 << 15) - dm(l);
        } else {
            let mut min_center = 0;
            for k in 0..idx {
                min_center += dm(k);
            }
            min_center += dm(idx) >> 1;
            let mut max_center = 1 << 15;
            for k in (idx + 1..=l).rev() {
                max_center -= dm(k);
            }
            max_center -= dm(idx) >> 1;
            let center = rshift_round(nlsf[idx - 1] + nlsf[idx], 1).clamp(min_center, max_center);
            nlsf[idx - 1] = center - (dm(idx) >> 1);
            nlsf[idx] = nlsf[idx - 1] + dm(idx);
        }
        loops += 1;
    }
    nlsf[..l].sort_unstable();
    nlsf[0] = nlsf[0].max(dm(0));
    for i in 1..l {
        nlsf[i] = nlsf[i].max((nlsf[i - 1] + dm(i)).min(32767));
    }
    nlsf[l - 1] = nlsf[l - 1].min((1 << 15) - dm(l));
    for i in (0..l - 1).rev() {
        nlsf[i] = nlsf[i].min(nlsf[i + 1] - dm(i + 1));
    }
}

fn nlsf_decode(cb: &Codebook, idx: &[i32; 17], out: &mut [i32; 16]) {
    let mut ec_ix = [0usize; 16];
    let mut pred = [0i32; 16];
    nlsf_unpack(cb, idx[0] as usize, &mut ec_ix, &mut pred);
    let mut res = [0i32; 16];
    let mut out_q10 = 0i32;
    for i in (0..cb.order).rev() {
        let pred_q10 = smulbb(out_q10, pred[i]) >> 8;
        out_q10 = idx[i + 1] << 10;
        if out_q10 > 0 {
            out_q10 -= 102;
        } else if out_q10 < 0 {
            out_q10 += 102;
        }
        out_q10 = smlawb(pred_q10, out_q10, cb.quant_step_q16);
        res[i] = out_q10;
    }
    let base = idx[0] as usize * cb.order;
    for i in 0..cb.order {
        let v = (res[i] << 14) / i32::from(cb.wght[base + i]) + (i32::from(cb.cb1[base + i]) << 7);
        out[i] = v.clamp(0, 32767);
    }
    nlsf_stabilize(out, cb.delta_min, cb.order);
}

fn find_poly(out: &mut [i32], c_lsf: &[i32], stride_off: usize, dd: usize) {
    out[0] = 1 << 16;
    out[1] = -c_lsf[stride_off];
    for k in 1..dd {
        let ftmp = c_lsf[stride_off + 2 * k];
        out[k + 1] = (out[k - 1] << 1).wrapping_sub(rshift_round64(i64::from(ftmp) * i64::from(out[k]), 16) as i32);
        for n in (2..=k).rev() {
            out[n] = out[n]
                .wrapping_add(out[n - 2])
                .wrapping_sub(rshift_round64(i64::from(ftmp) * i64::from(out[n - 1]), 16) as i32);
        }
        out[1] -= ftmp;
    }
}

fn bwexpander_32(ar: &mut [i32], d: usize, mut chirp_q16: i32) {
    let minus_one = chirp_q16 - 65536;
    #[allow(clippy::needless_range_loop)]
    for i in 0..d - 1 {
        ar[i] = smulww(chirp_q16, ar[i]);
        chirp_q16 = chirp_q16.wrapping_add(rshift_round(chirp_q16.wrapping_mul(minus_one), 16));
    }
    ar[d - 1] = smulww(chirp_q16, ar[d - 1]);
}

fn bwexpander(ar: &mut [i32], d: usize, mut chirp_q16: i32) {
    let minus_one = chirp_q16 - 65536;
    #[allow(clippy::needless_range_loop)]
    for i in 0..d - 1 {
        ar[i] = rshift_round(chirp_q16.wrapping_mul(ar[i]), 16);
        chirp_q16 = chirp_q16.wrapping_add(rshift_round(chirp_q16.wrapping_mul(minus_one), 16));
    }
    ar[d - 1] = rshift_round(chirp_q16.wrapping_mul(ar[d - 1]), 16);
}

fn inverse_pred_gain_ok(a_q12: &[i32], order: usize) -> bool {
    const QA: u32 = 24;
    const A_LIMIT: i32 = 16_773_022;
    const THRESHOLD: i32 = 107_374;
    let dc: i32 = a_q12[..order].iter().sum();
    if dc >= 4096 {
        return false;
    }
    let mut a = [0i32; 16];
    for k in 0..order {
        a[k] = a_q12[k] << (QA - 12);
    }
    let frac_q = |x: i32, y: i32| rshift_round64(i64::from(x) * i64::from(y), 31) as i32;
    let mut inv_gain_q30 = 1i32 << 30;
    for k in (1..order).rev() {
        if a[k] > A_LIMIT || a[k] < -A_LIMIT {
            return false;
        }
        let rc_q31 = -(a[k] << (31 - QA));
        let mult1 = (1 << 30) - smmul(rc_q31, rc_q31);
        inv_gain_q30 = smmul(inv_gain_q30, mult1) << 2;
        if inv_gain_q30 < THRESHOLD {
            return false;
        }
        let mult2_q = 32 - clz32(mult1.abs());
        let mult2 = inverse32_var_q(mult1, mult2_q + 30);
        for n in 0..(k + 1) >> 1 {
            let tmp1 = a[n];
            let tmp2 = a[k - n - 1];
            let t =
                rshift_round64(i64::from(tmp1.saturating_sub(frac_q(tmp2, rc_q31))) * i64::from(mult2), mult2_q as u32);
            if t > i64::from(i32::MAX) || t < i64::from(i32::MIN) {
                return false;
            }
            a[n] = t as i32;
            let t =
                rshift_round64(i64::from(tmp2.saturating_sub(frac_q(tmp1, rc_q31))) * i64::from(mult2), mult2_q as u32);
            if t > i64::from(i32::MAX) || t < i64::from(i32::MIN) {
                return false;
            }
            a[k - n - 1] = t as i32;
        }
    }
    if a[0] > A_LIMIT || a[0] < -A_LIMIT {
        return false;
    }
    let rc_q31 = -(a[0] << (31 - QA));
    let mult1 = (1 << 30) - smmul(rc_q31, rc_q31);
    inv_gain_q30 = smmul(inv_gain_q30, mult1) << 2;
    inv_gain_q30 >= THRESHOLD
}

fn nlsf2a(a_q12: &mut [i32], nlsf: &[i32], d: usize) {
    const ORDERING16: [usize; 16] = [0, 15, 8, 7, 4, 11, 12, 3, 2, 13, 10, 5, 6, 9, 14, 1];
    const ORDERING10: [usize; 10] = [0, 9, 6, 3, 4, 5, 8, 1, 2, 7];
    let ordering: &[usize] = if d == 16 { &ORDERING16 } else { &ORDERING10 };
    let mut cos_lsf = [0i32; 16];
    for k in 0..d {
        let f_int = (nlsf[k] >> 8) as usize;
        let f_frac = nlsf[k] - ((f_int as i32) << 8);
        let cos_val = i32::from(SILK_LSF_COS_TAB_FIX_Q12[f_int]);
        let delta = i32::from(SILK_LSF_COS_TAB_FIX_Q12[f_int + 1]) - cos_val;
        cos_lsf[ordering[k]] = rshift_round((cos_val << 8) + delta * f_frac, 4);
    }
    let dd = d >> 1;
    let mut p = [0i32; 9];
    let mut q = [0i32; 9];
    find_poly(&mut p, &cos_lsf, 0, dd);
    find_poly(&mut q, &cos_lsf, 1, dd);
    let mut a32 = [0i32; 16];
    for k in 0..dd {
        let ptmp = p[k + 1] + p[k];
        let qtmp = q[k + 1] - q[k];
        a32[k] = -qtmp - ptmp;
        a32[d - k - 1] = qtmp - ptmp;
    }
    let mut i = 0;
    while i < 10 {
        let mut maxabs = 0;
        let mut idx = 0usize;
        #[allow(clippy::needless_range_loop)]
        for k in 0..d {
            let v = a32[k].abs();
            if v > maxabs {
                maxabs = v;
                idx = k;
            }
        }
        maxabs = rshift_round(maxabs, 5);
        if maxabs > 32767 {
            maxabs = maxabs.min(163838);
            let sc = 65470 - (((maxabs - 32767) << 14) / ((maxabs * (idx as i32 + 1)) >> 2));
            bwexpander_32(&mut a32, d, sc);
        } else {
            break;
        }
        i += 1;
    }
    if i == 10 {
        for k in 0..d {
            a_q12[k] = sat16(rshift_round(a32[k], 5));
            a32[k] = a_q12[k] << 5;
        }
    } else {
        for k in 0..d {
            a_q12[k] = rshift_round(a32[k], 5);
        }
    }
    for i in 0..16 {
        if !inverse_pred_gain_ok(a_q12, d) {
            bwexpander_32(&mut a32, d, 65536 - (2 << i));
            for k in 0..d {
                a_q12[k] = rshift_round(a32[k], 5);
            }
        } else {
            break;
        }
    }
}

struct Control {
    gains_q16: [i32; MAX_SUBFR],
    pred_q12: [[i32; 16]; 2],
    pitch: [i32; MAX_SUBFR],
    ltp_q14: [i32; MAX_SUBFR * 5],
    ltp_scale_q14: i32,
}

fn gains_dequant(c: &mut Channel, cond: bool) -> [i32; MAX_SUBFR] {
    let mut out = [0i32; MAX_SUBFR];
    #[allow(clippy::needless_range_loop)]
    for k in 0..c.nb_subfr {
        if k == 0 && !cond {
            c.last_gain_index = c.indices.gains[0].max(c.last_gain_index - 16);
        } else {
            let tmp = c.indices.gains[k] - 4;
            let threshold = 2 * 36 - 64 + c.last_gain_index;
            if tmp > threshold {
                c.last_gain_index += (tmp << 1) - threshold;
            } else {
                c.last_gain_index += tmp;
            }
        }
        c.last_gain_index = c.last_gain_index.clamp(0, 63);
        out[k] = log2lin((smulwb(1907825, c.last_gain_index) + 2090).min(3967));
    }
    out
}

fn decode_pitch(lag_index: i32, contour: i32, fs_khz: usize, nb_subfr: usize, out: &mut [i32; MAX_SUBFR]) {
    let min_lag = 2 * fs_khz as i32;
    let max_lag = 18 * fs_khz as i32;
    let lag = min_lag + lag_index;
    for k in 0..nb_subfr {
        let off = if fs_khz == 8 {
            if nb_subfr == 4 {
                i32::from(SILK_CB_LAGS_STAGE2[k][contour as usize])
            } else {
                i32::from(SILK_CB_LAGS_STAGE2_10_MS[k][contour as usize])
            }
        } else if nb_subfr == 4 {
            i32::from(SILK_CB_LAGS_STAGE3[k][contour as usize])
        } else {
            i32::from(SILK_CB_LAGS_STAGE3_10_MS[k][contour as usize])
        };
        out[k] = (lag + off).clamp(min_lag, max_lag);
    }
}

fn decode_parameters(c: &mut Channel, cond: bool) -> Control {
    let mut ctl = Control {
        gains_q16: gains_dequant(c, cond),
        pred_q12: [[0; 16]; 2],
        pitch: [0; MAX_SUBFR],
        ltp_q14: [0; MAX_SUBFR * 5],
        ltp_scale_q14: 0,
    };
    let cb = c.codebook();
    let mut nlsf = [0i32; 16];
    nlsf_decode(cb, &c.indices.nlsf, &mut nlsf);
    let order = c.lpc_order;
    nlsf2a(&mut ctl.pred_q12[1], &nlsf, order);
    if c.first_frame_after_reset {
        c.indices.interp = 4;
    }
    if c.indices.interp < 4 {
        let mut n0 = [0i32; 16];
        for i in 0..order {
            n0[i] = c.prev_nlsf[i] + ((c.indices.interp * (nlsf[i] - c.prev_nlsf[i])) >> 2);
        }
        let mut a0 = [0i32; 16];
        nlsf2a(&mut a0, &n0, order);
        ctl.pred_q12[0] = a0;
    } else {
        ctl.pred_q12[0] = ctl.pred_q12[1];
    }
    c.prev_nlsf[..order].copy_from_slice(&nlsf[..order]);
    if c.loss_count > 0 {
        for h in 0..2 {
            let mut tmp = ctl.pred_q12[h];
            bwexpander(&mut tmp, order, BWE_AFTER_LOSS_Q16);
            ctl.pred_q12[h] = tmp;
        }
    }
    if c.indices.signal_type == TYPE_VOICED {
        decode_pitch(c.indices.lag, c.indices.contour, c.fs_khz, c.nb_subfr, &mut ctl.pitch);
        let table: &[i8] = match c.indices.per {
            0 => &SILK_LTP_GAIN_VQ_0,
            1 => &SILK_LTP_GAIN_VQ_1,
            _ => &SILK_LTP_GAIN_VQ_2,
        };
        for k in 0..c.nb_subfr {
            let ix = c.indices.ltp[k] as usize;
            for i in 0..5 {
                ctl.ltp_q14[k * 5 + i] = i32::from(table[ix * 5 + i]) << 7;
            }
        }
        ctl.ltp_scale_q14 = i32::from(SILK_LTP_SCALES_TABLE_Q14[c.indices.ltp_scale]);
    }
    ctl
}

fn lpc_analysis_filter(out: &mut [i16], input: &[i16], coef: &[i32], len: usize, d: usize) {
    for ix in d..len {
        let mut acc = 0i32;
        for j in 0..d {
            acc = smlabb(acc, i32::from(input[ix - 1 - j]), coef[j]);
        }
        let v = (i32::from(input[ix]) << 12).wrapping_sub(acc);
        out[ix] = sat16(rshift_round(v, 12)) as i16;
    }
    for v in out.iter_mut().take(d) {
        *v = 0;
    }
}

fn decode_core(c: &mut Channel, ctl: &mut Control, out: &mut [i16], pulses: &[i32]) {
    let subfr = c.subfr_length;
    let ltp_mem = c.ltp_mem_length;
    let order = c.lpc_order;
    let offset_q10 = i32::from(
        SILK_QUANTIZATION_OFFSETS_Q10[(c.indices.signal_type >> 1) as usize][c.indices.quant_offset as usize],
    );
    let interpolated = c.indices.interp < 4;
    let mut exc = vec![0i32; c.frame_length];
    let mut seed = c.indices.seed;
    for i in 0..c.frame_length {
        seed = seed.wrapping_mul(196_314_165).wrapping_add(907_633_515);
        let mut e = pulses[i] << 14;
        if e > 0 {
            e -= 80 << 4;
        } else if e < 0 {
            e += 80 << 4;
        }
        e += offset_q10 << 4;
        if seed < 0 {
            e = -e;
        }
        exc[i] = e;
        seed = seed.wrapping_add(pulses[i]);
    }
    let mut slpc = vec![0i32; subfr + 16];
    slpc[..16].copy_from_slice(&c.slpc);
    let mut sltp = vec![0i16; ltp_mem];
    let mut sltp_q15 = vec![0i32; ltp_mem + c.frame_length];
    let mut sltp_idx = ltp_mem;
    let mut res = vec![0i32; subfr];
    let mut at = 0usize;
    for k in 0..c.nb_subfr {
        let a_q12: Vec<i32> = ctl.pred_q12[k >> 1][..order].to_vec();
        let mut b_q14: [i32; 5] = ctl.ltp_q14[k * 5..k * 5 + 5].try_into().unwrap();
        let mut signal_type = c.indices.signal_type;
        let gain_q10 = ctl.gains_q16[k] >> 6;
        let mut inv_gain_q31 = inverse32_var_q(ctl.gains_q16[k], 47);
        let gain_adj_q16;
        if ctl.gains_q16[k] != c.prev_gain_q16 {
            gain_adj_q16 = div32_var_q(c.prev_gain_q16, ctl.gains_q16[k], 16);
            for v in slpc.iter_mut().take(16) {
                *v = smulww(gain_adj_q16, *v);
            }
        } else {
            gain_adj_q16 = 1 << 16;
        }
        c.prev_gain_q16 = ctl.gains_q16[k];
        let mut lag = ctl.pitch[k];
        if c.loss_count > 0
            && c.prev_signal_type == TYPE_VOICED
            && c.indices.signal_type != TYPE_VOICED
            && k < MAX_SUBFR / 2
        {
            b_q14 = [0, 0, 1 << 12, 0, 0];
            signal_type = TYPE_VOICED;
            lag = c.lag_prev;
            ctl.pitch[k] = lag;
        }
        if signal_type == TYPE_VOICED {
            let lag_u = lag as usize;
            if k == 0 || (k == 2 && interpolated) {
                let start_idx = ltp_mem - lag_u - order - 2;
                if k == 2 {
                    for (j, v) in out[..2 * subfr].iter().enumerate() {
                        c.out_buf[ltp_mem + j] = *v;
                    }
                }
                let src_start = start_idx + k * subfr;
                let len = ltp_mem - start_idx;
                let (head, _) = sltp.split_at_mut(ltp_mem);
                let mut tmp = vec![0i16; len];
                lpc_analysis_filter(&mut tmp, &c.out_buf[src_start..src_start + len], &a_q12, len, order);
                head[start_idx..].copy_from_slice(&tmp);
                if k == 0 {
                    inv_gain_q31 = smulwb(inv_gain_q31, ctl.ltp_scale_q14) << 2;
                }
                for i in 0..lag_u + 2 {
                    sltp_q15[sltp_idx - i - 1] = smulwb(inv_gain_q31, i32::from(sltp[ltp_mem - i - 1]));
                }
            } else if gain_adj_q16 != 1 << 16 {
                for i in 0..lag_u + 2 {
                    sltp_q15[sltp_idx - i - 1] = smulww(gain_adj_q16, sltp_q15[sltp_idx - i - 1]);
                }
            }
            let mut pred_at = sltp_idx - lag_u + 2;
            #[allow(clippy::explicit_counter_loop)]
            for i in 0..subfr {
                let mut ltp = 2i32;
                for j in 0..5 {
                    ltp = smlawb(ltp, sltp_q15[pred_at - j], b_q14[j]);
                }
                pred_at += 1;
                res[i] = exc[at + i].wrapping_add(ltp << 1);
                sltp_q15[sltp_idx] = res[i] << 1;
                sltp_idx += 1;
            }
        } else {
            res[..subfr].copy_from_slice(&exc[at..at + subfr]);
        }
        for i in 0..subfr {
            let mut pred = (order >> 1) as i32;
            for j in 0..order {
                pred = smlawb(pred, slpc[16 + i - 1 - j], a_q12[j]);
            }
            slpc[16 + i] = add_sat32(res[i], lshift_sat32(pred, 4));
            out[at + i] = sat16(rshift_round(smulww(slpc[16 + i], gain_q10), 8)) as i16;
        }
        slpc.copy_within(subfr..subfr + 16, 0);
        at += subfr;
    }
    c.slpc.copy_from_slice(&slpc[..16]);
}

fn decode_frame(c: &mut Channel, dec: &mut RangeDecoder, out: &mut [i16], lost: bool, cond: bool) {
    let l = c.frame_length;
    if !lost {
        decode_indices(c, dec, c.frames_decoded, false, cond);
        let mut pulses = vec![0i32; l + SHELL];
        decode_pulses(dec, &mut pulses, c.indices.signal_type, c.indices.quant_offset, l);
        let mut ctl = decode_parameters(c, cond);
        decode_core(c, &mut ctl, out, &pulses);
        c.loss_count = 0;
        c.prev_signal_type = c.indices.signal_type;
        c.first_frame_after_reset = false;
        c.lag_prev = ctl.pitch[c.nb_subfr - 1];
    } else {
        for v in out.iter_mut().take(l) {
            *v = 0;
        }
        c.loss_count += 1;
    }
    let mv = c.ltp_mem_length - l;
    c.out_buf.copy_within(l..l + mv, 0);
    c.out_buf[mv..mv + l].copy_from_slice(&out[..l]);
}

pub(crate) struct SilkDecoder {
    ch: [Channel; 2],
    pred_prev_q13: [i32; 2],
    mid: [i16; 2],
    side: [i16; 2],
    channels_internal: usize,
    prev_only_middle: bool,
}

impl SilkDecoder {
    pub(crate) fn new() -> Self {
        Self {
            ch: [Channel::new(), Channel::new()],
            pred_prev_q13: [0; 2],
            mid: [0; 2],
            side: [0; 2],
            channels_internal: 0,
            prev_only_middle: false,
        }
    }

    pub(crate) fn reset(&mut self) {
        *self = Self::new();
    }

    fn stereo_pred(dec: &mut RangeDecoder) -> [i32; 2] {
        let n = icdf(dec, &SILK_STEREO_PRED_JOINT_ICDF);
        let mut ix = [[0i32; 3]; 2];
        ix[0][2] = n / 5;
        ix[1][2] = n - 5 * ix[0][2];
        #[allow(clippy::needless_range_loop)]
        for k in 0..2 {
            ix[k][0] = icdf(dec, &SILK_UNIFORM3_ICDF);
            ix[k][1] = icdf(dec, &SILK_UNIFORM5_ICDF);
        }
        let mut pred = [0i32; 2];
        for k in 0..2 {
            ix[k][0] += 3 * ix[k][2];
            let low = i32::from(SILK_STEREO_PRED_QUANT_Q13[ix[k][0] as usize]);
            let step = smulwb(i32::from(SILK_STEREO_PRED_QUANT_Q13[ix[k][0] as usize + 1]) - low, 6554);
            pred[k] = smlabb(low, step, 2 * ix[k][1] + 1);
        }
        pred[0] -= pred[1];
        pred
    }

    #[allow(clippy::too_many_arguments)]
    pub(crate) fn decode(
        &mut self,
        dec: &mut RangeDecoder,
        fs_khz: usize,
        payload_ms: usize,
        internal_channels: usize,
        api_channels: usize,
        first_frame: bool,
        out: &mut [i16],
    ) -> usize {
        let (frames_per_packet, nb_subfr) = match payload_ms {
            10 => (1, 2),
            20 => (1, 4),
            40 => (2, 4),
            _ => (3, 4),
        };
        if first_frame {
            if internal_channels > self.channels_internal && self.channels_internal > 0 {
                self.ch[1] = Channel::new();
            }
            self.channels_internal = internal_channels;
            for n in 0..internal_channels {
                let c = &mut self.ch[n];
                c.frames_decoded = 0;
                c.frames_per_packet = frames_per_packet;
                c.set_fs(fs_khz, nb_subfr);
            }
            for n in 0..internal_channels {
                for i in 0..frames_per_packet {
                    self.ch[n].vad[i] = dec.bit_logp(1);
                }
                self.ch[n].lbrr_flag = dec.bit_logp(1);
            }
            for n in 0..internal_channels {
                self.ch[n].lbrr_flags = [false; 3];
                if self.ch[n].lbrr_flag {
                    if frames_per_packet == 1 {
                        self.ch[n].lbrr_flags[0] = true;
                    } else {
                        let table: &[u8] =
                            if frames_per_packet == 2 { &SILK_LBRR_FLAGS_2_ICDF } else { &SILK_LBRR_FLAGS_3_ICDF };
                        let sym = icdf(dec, table) + 1;
                        for i in 0..frames_per_packet {
                            self.ch[n].lbrr_flags[i] = (sym >> i) & 1 != 0;
                        }
                    }
                }
            }
            for n in 0..internal_channels {
                if self.ch[n].lbrr_flag {
                    for i in 0..frames_per_packet {
                        if self.ch[n].lbrr_flags[i] {
                            if internal_channels == 2 && n == 0 {
                                Self::stereo_pred(dec);
                                if !self.ch[1].lbrr_flags[i] {
                                    icdf(dec, &SILK_STEREO_ONLY_CODE_MID_ICDF);
                                }
                            }
                            let cond = i > 0 && self.ch[n].lbrr_flags[i - 1];
                            let c = &mut self.ch[n];
                            decode_indices(c, dec, i, true, cond);
                            let mut pulses = vec![0i32; c.frame_length + SHELL];
                            decode_pulses(
                                dec,
                                &mut pulses,
                                c.indices.signal_type,
                                c.indices.quant_offset,
                                c.frame_length,
                            );
                        }
                    }
                }
            }
        }
        let frame = self.ch[0].frames_decoded;
        let mut pred = self.pred_prev_q13;
        let mut only_middle = false;
        if internal_channels == 2 {
            pred = Self::stereo_pred(dec);
            if !self.ch[1].vad[frame] {
                only_middle = icdf(dec, &SILK_STEREO_ONLY_CODE_MID_ICDF) != 0;
            }
        }
        if internal_channels == 2 && !only_middle && self.prev_only_middle {
            self.ch[1].reset_state();
        }
        let frame_len = self.ch[0].frame_length;
        let mut tmp: Vec<Vec<i16>> = vec![vec![0i16; frame_len + 2]; 2];
        #[allow(clippy::needless_range_loop)]
        for n in 0..internal_channels {
            if n == 0 || !only_middle {
                let cond = self.ch[n].frames_decoded != 0;
                let c = &mut self.ch[n];
                let mut buf = vec![0i16; frame_len];
                decode_frame(c, dec, &mut buf, false, cond);
                tmp[n][2..2 + frame_len].copy_from_slice(&buf);
            }
            self.ch[n].frames_decoded += 1;
        }
        if api_channels == 2 && internal_channels == 2 {
            let (a, b) = tmp.split_at_mut(1);
            ms_to_lr(self, &mut a[0], &mut b[0], pred, fs_khz, frame_len);
        } else {
            let (a, _) = tmp.split_at_mut(1);
            a[0][..2].copy_from_slice(&self.mid);
            self.mid.copy_from_slice(&a[0][frame_len..frame_len + 2]);
        }
        self.prev_only_middle = only_middle;
        self.pred_prev_q13 = pred;
        let n_out = frame_len * 48 / fs_khz;
        let mut rs = vec![vec![0i16; n_out + 64]; 2];
        for n in 0..api_channels.min(internal_channels) {
            self.ch[n].resampler.process(&mut rs[n], &tmp[n][1..1 + frame_len]);
            for i in 0..n_out {
                out[i * api_channels + n] = rs[n][i];
            }
        }
        if api_channels == 2 && internal_channels == 1 {
            for i in 0..n_out {
                out[i * 2 + 1] = out[i * 2];
            }
        }
        n_out
    }
}

fn ms_to_lr(
    d: &mut SilkDecoder,
    x1: &mut [i16],
    x2: &mut [i16],
    pred_q13: [i32; 2],
    fs_khz: usize,
    frame_length: usize,
) {
    x1[..2].copy_from_slice(&d.mid);
    x2[..2].copy_from_slice(&d.side);
    d.mid.copy_from_slice(&x1[frame_length..frame_length + 2]);
    d.side.copy_from_slice(&x2[frame_length..frame_length + 2]);
    let mut pred0 = d.pred_prev_q13[0];
    let mut pred1 = d.pred_prev_q13[1];
    let interp = STEREO_INTERP_LEN_MS * fs_khz;
    let denom_q16 = (1 << 16) / interp as i32;
    let delta0 = -rshift_round(smulbb(pred_q13[0] - d.pred_prev_q13[0], denom_q16), 16);
    let delta1 = -rshift_round(smulbb(pred_q13[1] - d.pred_prev_q13[1], denom_q16), 16);
    let apply = |x1: &[i16], x2: &mut [i16], n: usize, p0: i32, p1: i32| {
        let sum = (i32::from(x1[n]) + i32::from(x1[n + 2]) + (i32::from(x1[n + 1]) << 1)) << 9;
        let sum = smlawb(i32::from(x2[n + 1]) << 8, sum, p0);
        let sum = smlabb(sum, i32::from(x1[n + 1]) << 11, p1);
        x2[n + 1] = sat16(rshift_round(sum, 8)) as i16;
    };
    for n in 0..interp {
        pred0 += delta0;
        pred1 += delta1;
        apply(x1, x2, n, pred0, pred1);
    }
    for n in interp..frame_length {
        apply(x1, x2, n, pred_q13[0], pred_q13[1]);
    }
    for n in 0..frame_length {
        let sum = i32::from(x1[n + 1]) + i32::from(x2[n + 1]);
        let diff = i32::from(x1[n + 1]) - i32::from(x2[n + 1]);
        x1[n + 1] = sat16(sum) as i16;
        x2[n + 1] = sat16(diff) as i16;
    }
}
