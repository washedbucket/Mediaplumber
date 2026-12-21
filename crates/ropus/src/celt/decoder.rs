//! CELT frame decoder: header flags, coarse and fine energy, allocation, bands, overlap-add synthesis with the low overlap window, pitch post filter, de-emphasis and a simple concealment.

use super::bands::{BandsInput, anti_collapse, denormalise, lcg, quant_all_bands};
use super::fft::Mdct;
use super::rate::{BITRES, MAX_FINE_BITS, compute_allocation, init_caps};
use super::tables::*;
use crate::rc::RangeDecoder;
use std::f32::consts::{FRAC_PI_2, PI};

const OVERLAP: usize = 120;
const HIST: usize = 2048;
const PREEMPH: f32 = 0.850_006_1;
const PRED_COEF: [f32; 4] = [29440.0 / 32768.0, 26112.0 / 32768.0, 21248.0 / 32768.0, 16384.0 / 32768.0];
const BETA_COEF: [f32; 4] = [30147.0 / 32768.0, 22282.0 / 32768.0, 12124.0 / 32768.0, 6554.0 / 32768.0];
const BETA_INTRA: f32 = 4915.0 / 32768.0;
const COMB_GAINS: [[f32; 3]; 3] =
    [[0.306_640_63, 0.217_041_02, 0.129_638_67], [0.463_867_2, 0.268_066_4, 0.0], [0.799_804_7, 0.100_097_656, 0.0]];
const MIN_PERIOD: i32 = 15;

fn laplace_decode(dec: &mut RangeDecoder, mut fs: u32, decay: u32) -> i32 {
    const MINP: u32 = 1;
    const NMIN: u32 = 16;
    let mut val = 0i32;
    let fm = dec.decode_bin(15);
    let mut fl = 0u32;
    if fm >= fs {
        val += 1;
        fl = fs;
        let ft = 32768 - MINP * (2 * NMIN) - fs;
        fs = ((ft * (16384 - decay)) >> 15) + MINP;
        while fs > MINP && fm >= fl + 2 * fs {
            fs *= 2;
            fl += fs;
            fs = (((fs - 2 * MINP) * decay) >> 15) + MINP;
            val += 1;
        }
        if fs <= MINP {
            let di = (fm - fl) >> 1;
            val += di as i32;
            fl += 2 * di * MINP;
        }
        if fm < fl + fs {
            val = -val;
        } else {
            fl += fs;
        }
    }
    dec.update(fl, (fl + fs).min(32768), 32768);
    val
}

pub(crate) struct CeltDecoder {
    channels: usize,
    old_band: [f32; 2 * NB_EBANDS],
    old_log: [f32; 2 * NB_EBANDS],
    old_log2: [f32; 2 * NB_EBANDS],
    background: [f32; 2 * NB_EBANDS],
    rng: u32,
    hist: [Vec<f32>; 2],
    tail: [Vec<f32>; 2],
    deemph: [f32; 2],
    pf_period: i32,
    pf_period_old: i32,
    pf_gain: f32,
    pf_gain_old: f32,
    pf_tapset: usize,
    pf_tapset_old: usize,
    loss_count: u32,
    window: Vec<f32>,
    mdct: Vec<Mdct>,
}

impl CeltDecoder {
    pub(crate) fn new(channels: usize) -> Self {
        let window = (0..OVERLAP)
            .map(|i| {
                let s = (0.5 * PI * (i as f32 + 0.5) / OVERLAP as f32).sin();
                (0.5 * PI * s * s).sin()
            })
            .collect();
        let mut d = Self {
            channels,
            old_band: [0.0; 2 * NB_EBANDS],
            old_log: [-28.0; 2 * NB_EBANDS],
            old_log2: [-28.0; 2 * NB_EBANDS],
            background: [-28.0; 2 * NB_EBANDS],
            rng: 0,
            hist: [vec![0.0; HIST], vec![0.0; HIST]],
            tail: [vec![0.0; OVERLAP], vec![0.0; OVERLAP]],
            deemph: [0.0; 2],
            pf_period: 0,
            pf_period_old: 0,
            pf_gain: 0.0,
            pf_gain_old: 0.0,
            pf_tapset: 0,
            pf_tapset_old: 0,
            loss_count: 0,
            window,
            mdct: [120, 240, 480, 960].iter().map(|&n| Mdct::new(n)).collect(),
        };
        d.reset();
        d
    }

    pub(crate) fn window_at(&self, i: usize) -> f32 {
        self.window[i]
    }

    pub(crate) fn reset(&mut self) {
        self.old_band = [0.0; 2 * NB_EBANDS];
        self.old_log = [-28.0; 2 * NB_EBANDS];
        self.old_log2 = [-28.0; 2 * NB_EBANDS];
        self.background = [-28.0; 2 * NB_EBANDS];
        self.rng = 0;
        for c in 0..2 {
            self.hist[c].iter_mut().for_each(|v| *v = 0.0);
            self.tail[c].iter_mut().for_each(|v| *v = 0.0);
        }
        self.deemph = [0.0; 2];
        self.pf_period = 0;
        self.pf_period_old = 0;
        self.pf_gain = 0.0;
        self.pf_gain_old = 0.0;
        self.pf_tapset = 0;
        self.pf_tapset_old = 0;
        self.loss_count = 0;
    }

    fn unquant_coarse(&mut self, dec: &mut RangeDecoder, start: usize, end: usize, intra: bool, lm: usize) {
        let model = &E_PROB_MODEL[lm][usize::from(intra)];
        let mut prev = [0.0f32; 2];
        let budget = dec.storage() as i32 * 8;
        let (coef, beta) = if intra { (0.0, BETA_INTRA) } else { (PRED_COEF[lm], BETA_COEF[lm]) };
        for i in start..end {
            #[allow(clippy::needless_range_loop)]
            for c in 0..self.channels {
                let left = budget - dec.tell();
                let qi = if left >= 15 {
                    let pi = 2 * i.min(20);
                    laplace_decode(dec, u32::from(model[pi]) << 7, u32::from(model[pi + 1]) << 6)
                } else if left >= 2 {
                    let q = dec.icdf(&SMALL_ENERGY_ICDF, 2) as i32;
                    (q >> 1) ^ -(q & 1)
                } else if left >= 1 {
                    -i32::from(dec.bit_logp(1))
                } else {
                    -1
                };
                let q = qi as f32;
                let old = self.old_band[i + c * NB_EBANDS].max(-9.0);
                self.old_band[i + c * NB_EBANDS] = coef * old + prev[c] + q;
                prev[c] = prev[c] + q - beta * q;
            }
        }
    }

    fn unquant_fine(&mut self, dec: &mut RangeDecoder, start: usize, end: usize, fine: &[i32; NB_EBANDS]) {
        #[allow(clippy::needless_range_loop)]
        for i in start..end {
            if fine[i] <= 0 {
                continue;
            }
            for c in 0..self.channels {
                let q2 = dec.bits(fine[i] as u32) as f32;
                let offset = (q2 + 0.5) / (1u32 << fine[i]) as f32 - 0.5;
                self.old_band[i + c * NB_EBANDS] += offset;
            }
        }
    }

    fn finalise(
        &mut self,
        dec: &mut RangeDecoder,
        start: usize,
        end: usize,
        fine: &[i32; NB_EBANDS],
        priority: &[i32; NB_EBANDS],
        mut bits_left: i32,
    ) {
        for prio in 0..2 {
            for i in start..end {
                if bits_left < self.channels as i32 {
                    break;
                }
                if fine[i] >= MAX_FINE_BITS || priority[i] != prio {
                    continue;
                }
                for c in 0..self.channels {
                    let q2 = dec.bits(1) as f32;
                    let offset = (q2 - 0.5) / (1u32 << (fine[i] + 1)) as f32;
                    self.old_band[i + c * NB_EBANDS] += offset;
                    bits_left -= 1;
                }
            }
        }
    }

    fn tf_decode(dec: &mut RangeDecoder, start: usize, end: usize, transient: bool, lm: usize) -> [i32; NB_EBANDS] {
        let mut res = [0i32; NB_EBANDS];
        let mut budget = dec.storage() as i32 * 8;
        let mut tell = dec.tell();
        let mut logp = if transient { 2 } else { 4 };
        let select_rsv = lm > 0 && tell + logp < budget;
        budget -= i32::from(select_rsv);
        let mut changed = 0;
        let mut curr = 0;
        #[allow(clippy::needless_range_loop)]
        for i in start..end {
            if tell + logp <= budget {
                curr ^= i32::from(dec.bit_logp(logp as u32));
                tell = dec.tell();
                changed |= curr;
            }
            res[i] = curr;
            logp = if transient { 4 } else { 5 };
        }
        let t = usize::from(transient);
        let mut select = 0;
        if select_rsv
            && TF_SELECT_TABLE[lm][4 * t + changed as usize] != TF_SELECT_TABLE[lm][4 * t + 2 + changed as usize]
        {
            select = usize::from(dec.bit_logp(1));
        }
        for i in start..end {
            res[i] = i32::from(TF_SELECT_TABLE[lm][4 * t + 2 * select + res[i] as usize]);
        }
        res
    }

    #[allow(clippy::too_many_arguments)]
    pub(crate) fn decode_stream(
        &mut self,
        dec: &mut RangeDecoder,
        frame_size: usize,
        start: usize,
        end: usize,
        cc: usize,
        stereo: bool,
        out: &mut [f32],
    ) {
        self.channels = if stereo { 2 } else { 1 };
        self.decode(dec, frame_size, start, end, cc, out);
    }

    pub(crate) fn decode(
        &mut self,
        dec: &mut RangeDecoder,
        frame_size: usize,
        start: usize,
        end: usize,
        cc: usize,
        out: &mut [f32],
    ) {
        let lm = (frame_size / 120).trailing_zeros() as usize;
        let m = 1usize << lm;
        let n = frame_size;
        let c = self.channels;
        let len = dec.storage();
        let total_bits = len as i32 * 8;
        let mut tell = dec.tell();
        let silence = if tell >= total_bits {
            true
        } else if tell == 1 {
            dec.bit_logp(15)
        } else {
            false
        };
        if silence {
            tell = len as i32 * 8;
            dec.total_bits += tell - dec.tell();
        }
        let mut pf_gain = 0.0f32;
        let mut pf_pitch = 0i32;
        let mut pf_tapset = 0usize;
        if !silence && start == 0 && tell + 16 <= total_bits && dec.bit_logp(1) {
            let octave = dec.uint(6);
            pf_pitch = (16 << octave) + dec.bits(4 + octave) as i32 - 1;
            let qg = dec.bits(3);
            if dec.tell() + 2 <= total_bits {
                pf_tapset = dec.icdf(&TAPSET_ICDF, 2);
            }
            pf_gain = 0.093_75 * (qg + 1) as f32;
        }
        tell = dec.tell();
        let transient = if lm > 0 && tell + 3 <= total_bits {
            let t = dec.bit_logp(3);
            tell = dec.tell();
            t
        } else {
            false
        };
        let intra = tell + 3 <= total_bits && dec.bit_logp(3);
        self.unquant_coarse(dec, start, end, intra, lm);
        let tf_res = Self::tf_decode(dec, start, end, transient, lm);
        tell = dec.tell();
        let spread = if tell + 4 <= total_bits { dec.icdf(&SPREAD_ICDF, 5) as u32 } else { 2 };
        let cap = init_caps(lm as i32, c);
        let mut offsets = [0i32; NB_EBANDS];
        let mut dynalloc_logp = 6;
        let mut total_frac = total_bits << BITRES;
        let mut tell_frac = dec.tell_frac();
        for i in start..end {
            let width = ((c as i32) * i32::from(EBAND5MS[i + 1] - EBAND5MS[i])) << lm;
            let quanta = (width << BITRES).min((6 << BITRES).max(width));
            let mut loop_logp = dynalloc_logp;
            let mut boost = 0;
            while tell_frac + (loop_logp << BITRES) < total_frac && boost < cap[i] {
                let flag = dec.bit_logp(loop_logp as u32);
                tell_frac = dec.tell_frac();
                if !flag {
                    break;
                }
                boost += quanta;
                total_frac -= quanta;
                loop_logp = 1;
            }
            offsets[i] = boost;
            if boost > 0 {
                dynalloc_logp = 2.max(dynalloc_logp - 1);
            }
        }
        let trim = if tell_frac + (6 << BITRES) <= total_frac { dec.icdf(&TRIM_ICDF, 7) as i32 } else { 5 };
        let mut bits = ((len as i32 * 8) << BITRES) - dec.tell_frac() - 1;
        let anti_rsv = if transient && lm >= 2 && bits >= ((lm as i32 + 2) << BITRES) { 1 << BITRES } else { 0 };
        bits -= anti_rsv;
        let alloc =
            compute_allocation(start, end, &offsets, &cap, trim, bits, c, lm as i32, &mut crate::rc::Coder::Dec(dec));
        self.unquant_fine(dec, start, end, &alloc.fine);
        let mut x = vec![0.0f32; c * n];
        let mut masks = vec![0u8; c * NB_EBANDS];
        {
            let (xa, xb) = x.split_at_mut(n);
            let input = BandsInput {
                start,
                end,
                pulses: &alloc.pulses,
                short_blocks: transient,
                spread,
                dual_stereo: alloc.dual_stereo,
                intensity: alloc.intensity,
                tf_res: &tf_res,
                total_bits: len as i32 * (8 << BITRES) - anti_rsv,
                balance: alloc.balance,
                coded_bands: alloc.coded_bands,
                lm: lm as i32,
            };
            let mut seed = self.rng;
            quant_all_bands(
                crate::rc::Coder::Dec(dec),
                &input,
                xa,
                if c == 2 { Some(xb) } else { None },
                &mut masks,
                &mut seed,
            );
            self.rng = seed;
        }
        let anti_on = anti_rsv > 0 && dec.bits(1) != 0;
        let left = len as i32 * 8 - dec.tell();
        self.finalise(dec, start, end, &alloc.fine, &alloc.priority, left);
        if anti_on {
            let mut log_e = [0.0f32; 2 * NB_EBANDS];
            log_e.copy_from_slice(&self.old_band);
            anti_collapse(
                &mut x,
                &masks,
                lm as i32,
                c,
                n,
                start,
                end,
                &log_e,
                &self.old_log,
                &self.old_log2,
                &alloc.pulses,
                self.rng,
            );
        }
        if silence {
            self.old_band = [-28.0; 2 * NB_EBANDS];
        }
        self.synthesise(&x, n, m, start, end, c, cc, transient, silence, out, pf_pitch, pf_gain, pf_tapset);
        if c == 1 {
            let (a, b) = self.old_band.split_at_mut(NB_EBANDS);
            b.copy_from_slice(a);
        }
        if !transient {
            self.old_log2 = self.old_log;
            self.old_log = self.old_band;
        } else {
            for i in 0..2 * NB_EBANDS {
                self.old_log[i] = self.old_log[i].min(self.old_band[i]);
            }
        }
        let inc = if self.loss_count < 10 { m as f32 * 0.001 } else { 1.0 };
        for i in 0..2 * NB_EBANDS {
            self.background[i] = (self.background[i] + inc).min(self.old_band[i]);
        }
        for ch in 0..2 {
            for i in 0..start {
                self.old_band[ch * NB_EBANDS + i] = 0.0;
                self.old_log[ch * NB_EBANDS + i] = -28.0;
                self.old_log2[ch * NB_EBANDS + i] = -28.0;
            }
            for i in end..NB_EBANDS {
                self.old_band[ch * NB_EBANDS + i] = 0.0;
                self.old_log[ch * NB_EBANDS + i] = -28.0;
                self.old_log2[ch * NB_EBANDS + i] = -28.0;
            }
        }
        self.rng = dec.rng;
        self.loss_count = 0;
    }

    #[allow(clippy::too_many_arguments)]
    fn synthesise(
        &mut self,
        x: &[f32],
        n: usize,
        m: usize,
        start: usize,
        end: usize,
        c: usize,
        cc: usize,
        transient: bool,
        silence: bool,
        out: &mut [f32],
        pf_pitch: i32,
        pf_gain: f32,
        pf_tapset: usize,
    ) {
        let blocks = if transient { m } else { 1 };
        let size = if transient { 120 } else { n };
        let mdct_index = match size {
            120 => 0,
            240 => 1,
            480 => 2,
            _ => 3,
        };
        let mut chans: Vec<Vec<f32>> = Vec::new();
        for ch in 0..cc {
            let src = if c == 1 { 0 } else { ch.min(c - 1) };
            let mut freq = vec![0.0f32; n];
            denormalise(
                &x[src * n..(src + 1) * n],
                &mut freq,
                &self.old_band[src * NB_EBANDS..(src + 1) * NB_EBANDS],
                start,
                end,
                m,
                silence,
            );
            if c == 2 && cc == 1 {
                let mut f2 = vec![0.0f32; n];
                denormalise(&x[n..2 * n], &mut f2, &self.old_band[NB_EBANDS..2 * NB_EBANDS], start, end, m, silence);
                for i in 0..n {
                    freq[i] = 0.5 * freq[i] + 0.5 * f2[i];
                }
            }
            let mut buf = vec![0.0f32; HIST + n];
            buf[..HIST].copy_from_slice(&self.hist[ch]);
            let tail = &mut self.tail[ch];
            let mut y = vec![0.0f32; 2 * size];
            let mut coef = vec![0.0f32; size];
            for b in 0..blocks {
                for j in 0..size {
                    coef[j] = freq[j * blocks + b];
                }
                self.mdct[mdct_index].inverse(&coef, &mut y);
                let lead = size / 2 - OVERLAP / 2;
                let base = HIST + b * size;
                for j in 0..size {
                    let mut v = y[lead + j] * window_at(&self.window, lead + j, size);
                    if j < OVERLAP {
                        v += tail[j];
                    }
                    buf[base + j] = v * MDCT_SCALE;
                }
                #[allow(clippy::needless_range_loop)]
                for j in 0..OVERLAP {
                    let idx = lead + size + j;
                    tail[j] = if idx < 2 * size { y[idx] * window_at(&self.window, idx, size) } else { 0.0 };
                }
            }
            self.pf_period = self.pf_period.max(MIN_PERIOD);
            self.pf_period_old = self.pf_period_old.max(MIN_PERIOD);
            let (p, po, g, go, t, to) = (
                self.pf_period,
                self.pf_period_old,
                self.pf_gain,
                self.pf_gain_old,
                self.pf_tapset,
                self.pf_tapset_old,
            );
            comb_filter(&mut buf, HIST, po, p, 120, go, g, to, t, &self.window);
            if m > 1 {
                comb_filter(&mut buf, HIST + 120, p, pf_pitch, n - 120, g, pf_gain, t, pf_tapset, &self.window);
            }
            self.hist[ch].copy_from_slice(&buf[n..n + HIST]);
            let mem = &mut self.deemph[ch];
            let mut pcm = vec![0.0f32; n];
            for j in 0..n {
                let tmp = buf[HIST + j] + *mem;
                *mem = PREEMPH * tmp;
                pcm[j] = tmp;
            }
            chans.push(pcm);
        }
        self.pf_period_old = self.pf_period;
        self.pf_gain_old = self.pf_gain;
        self.pf_tapset_old = self.pf_tapset;
        self.pf_period = pf_pitch;
        self.pf_gain = pf_gain;
        self.pf_tapset = pf_tapset;
        if m > 1 {
            self.pf_period_old = self.pf_period;
            self.pf_gain_old = self.pf_gain;
            self.pf_tapset_old = self.pf_tapset;
        }
        for (ch, pcm) in chans.iter().enumerate() {
            for j in 0..n {
                out[j * cc + ch] = pcm[j];
            }
        }
    }

    pub(crate) fn conceal(&mut self, frame_size: usize, cc: usize, out: &mut [f32]) {
        let lm = (frame_size / 120).trailing_zeros() as usize;
        let m = 1usize << lm;
        let n = frame_size;
        let c = self.channels;
        let mut x = vec![0.0f32; c * n];
        for ch in 0..c {
            for i in 0..NB_EBANDS {
                self.old_band[ch * NB_EBANDS + i] = (self.old_band[ch * NB_EBANDS + i] - 1.0).max(-28.0);
                let lo = m * EBAND5MS[i] as usize;
                let hi = m * EBAND5MS[i + 1] as usize;
                let mut e = 1e-27f32;
                for j in lo..hi {
                    self.rng = lcg(self.rng);
                    let v = (self.rng as i32 >> 20) as f32;
                    x[ch * n + j] = v;
                    e += v * v;
                }
                let g = 1.0 / e.sqrt();
                for j in lo..hi {
                    x[ch * n + j] *= g;
                }
            }
        }
        self.synthesise(&x, n, m, 0, NB_EBANDS, c, cc, false, false, out, 0, 0.0, 0);
        self.loss_count += 1;
    }
}

const MDCT_SCALE: f32 = 1.0 / 32768.0;

fn window_at(w: &[f32], i: usize, size: usize) -> f32 {
    let ov = OVERLAP;
    let z = (size - ov) / 2;
    if i < z {
        0.0
    } else if i < z + ov {
        w[i - z]
    } else if i < size + z {
        1.0
    } else if i < size + z + ov {
        w[ov - 1 - (i - size - z)]
    } else {
        0.0
    }
}

#[allow(clippy::too_many_arguments)]
fn comb_filter(
    buf: &mut [f32],
    at: usize,
    t0: i32,
    t1: i32,
    n: usize,
    g0: f32,
    g1: f32,
    tap0: usize,
    tap1: usize,
    window: &[f32],
) {
    if g0 == 0.0 && g1 == 0.0 {
        return;
    }
    let t0 = t0.max(MIN_PERIOD) as usize;
    let t1 = t1.max(MIN_PERIOD) as usize;
    let gains = |g: f32, t: usize| [g * COMB_GAINS[t][0], g * COMB_GAINS[t][1], g * COMB_GAINS[t][2]];
    let [g00, g01, g02] = gains(g0, tap0);
    let [g10, g11, g12] = gains(g1, tap1);
    let overlap = if g0 == g1 && t0 == t1 && tap0 == tap1 { 0 } else { OVERLAP.min(n) };
    let mut x1 = buf[at + 1 - t1];
    let mut x2 = buf[at - t1];
    let mut x3 = buf[at - t1 - 1];
    let mut x4 = buf[at - t1 - 2];
    for i in 0..overlap {
        let x0 = buf[at + i + 2 - t1];
        let f = window[i] * window[i];
        let o0 = at + i - t0;
        buf[at + i] = buf[at + i]
            + (1.0 - f) * g00 * buf[o0]
            + (1.0 - f) * g01 * (buf[o0 + 1] + buf[o0 - 1])
            + (1.0 - f) * g02 * (buf[o0 + 2] + buf[o0 - 2])
            + f * g10 * x2
            + f * g11 * (x1 + x3)
            + f * g12 * (x0 + x4);
        x4 = x3;
        x3 = x2;
        x2 = x1;
        x1 = x0;
    }
    if g1 == 0.0 {
        return;
    }
    for i in overlap..n {
        let x0 = buf[at + i + 2 - t1];
        buf[at + i] = buf[at + i] + g10 * x2 + g11 * (x1 + x3) + g12 * (x0 + x4);
        x4 = x3;
        x3 = x2;
        x2 = x1;
        x1 = x0;
    }
    let _ = FRAC_PI_2;
}
