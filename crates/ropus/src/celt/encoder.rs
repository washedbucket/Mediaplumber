//! CELT frame encoder: pre-emphasis, MDCT, band energies, the same header and allocation sequence as the decoder, then band quantization with the range encoder.

use super::bands::{BandsInput, quant_all_bands};
use super::fft::Mdct;
use super::rate::{BITRES, MAX_FINE_BITS, compute_allocation, init_caps};
use super::tables::*;
use crate::rc::{Coder, RangeEncoder};
use std::f32::consts::PI;

const OVERLAP: usize = 120;
const PREEMPH: f32 = 0.850_006_1;
const PRED_COEF: [f32; 4] = [29440.0 / 32768.0, 26112.0 / 32768.0, 21248.0 / 32768.0, 16384.0 / 32768.0];
const BETA_COEF: [f32; 4] = [30147.0 / 32768.0, 22282.0 / 32768.0, 12124.0 / 32768.0, 6554.0 / 32768.0];
const BETA_INTRA: f32 = 4915.0 / 32768.0;

fn laplace_encode(enc: &mut RangeEncoder, value: &mut i32, mut fs: u32, decay: u32) {
    const MINP: u32 = 1;
    const NMIN: u32 = 16;
    let mut fl = 0u32;
    let mut val = *value;
    if val != 0 {
        let s: i32 = -i32::from(val < 0);
        val = (val + s) ^ s;
        fl = fs;
        let ft = 32768 - MINP * (2 * NMIN) - fs;
        fs = (ft * (16384 - decay)) >> 15;
        let mut i = 1;
        while fs > 0 && i < val {
            fs *= 2;
            fl += fs + 2 * MINP;
            fs = (fs * decay) >> 15;
            i += 1;
        }
        if fs == 0 {
            let mut ndi_max = (32768 - fl + MINP - 1) as i32;
            ndi_max = (ndi_max - s) >> 1;
            let di = (val - i).min(ndi_max - 1);
            fl += ((2 * di + 1 + s) as u32) * MINP;
            fs = MINP.min(32768 - fl);
            *value = (i + di + s) ^ s;
        } else {
            fs += MINP;
            if s == 0 {
                fl += fs;
            }
        }
    }
    enc.encode_bin(fl, fl + fs, 15);
}

pub(crate) struct CeltEncoder {
    channels: usize,
    old_band: [f32; 2 * NB_EBANDS],
    hist: [Vec<f32>; 2],
    mem: [f32; 2],
    rng: u32,
    window: Vec<f32>,
    mdct: Vec<Mdct>,
    frames: u64,
}

impl CeltEncoder {
    pub(crate) fn new(channels: usize) -> Self {
        let window = (0..OVERLAP)
            .map(|i| {
                let s = (0.5 * PI * (i as f32 + 0.5) / OVERLAP as f32).sin();
                (0.5 * PI * s * s).sin()
            })
            .collect();
        Self {
            channels,
            old_band: [0.0; 2 * NB_EBANDS],
            hist: [vec![0.0; OVERLAP], vec![0.0; OVERLAP]],
            mem: [0.0; 2],
            rng: 0,
            window,
            mdct: [120, 240, 480, 960].iter().map(|&n| Mdct::new(n)).collect(),
            frames: 0,
        }
    }

    fn window_at(&self, i: usize, size: usize) -> f32 {
        let z = (size - OVERLAP) / 2;
        if i < z {
            0.0
        } else if i < z + OVERLAP {
            self.window[i - z]
        } else if i < size + z {
            1.0
        } else if i < size + z + OVERLAP {
            self.window[OVERLAP - 1 - (i - size - z)]
        } else {
            0.0
        }
    }

    pub(crate) fn encode(&mut self, pcm: &[f32], frame_size: usize, bytes: usize) -> Vec<u8> {
        let n = frame_size;
        let lm = (n / 120).trailing_zeros() as usize;
        let m = 1usize << lm;
        let c = self.channels;
        let index = lm;
        let mut x = vec![0.0f32; c * n];
        for ch in 0..c {
            let mut y = vec![0.0f32; 2 * n];
            let lead = n / 2 - OVERLAP / 2;
            let mut line = Vec::with_capacity(OVERLAP + n);
            line.extend_from_slice(&self.hist[ch]);
            for i in 0..n {
                let v = pcm[i * c + ch] * 32768.0;
                line.push(v - PREEMPH * self.mem[ch]);
                self.mem[ch] = v;
            }
            self.hist[ch].copy_from_slice(&line[n..n + OVERLAP]);
            for j in 0..n + OVERLAP {
                y[lead + j] = line[j] * self.window_at(lead + j, n);
            }
            let mut coef = vec![0.0f32; n];
            self.mdct[index].forward(&y, &mut coef);
            let scale = 2.0 / n as f32;
            for j in 0..n {
                x[ch * n + j] = coef[j] * scale;
            }
        }
        let mut log_e = [0.0f32; 2 * NB_EBANDS];
        for ch in 0..c {
            for i in 0..NB_EBANDS {
                let lo = m * EBAND5MS[i] as usize;
                let hi = m * EBAND5MS[i + 1] as usize;
                let e: f32 = 1e-27 + x[ch * n + lo..ch * n + hi].iter().map(|v| v * v).sum::<f32>();
                let amp = e.sqrt();
                log_e[ch * NB_EBANDS + i] = (amp.log2() - f32::from(EMEANS[i]) / 16.0).max(-9.0);
                for v in &mut x[ch * n + lo..ch * n + hi] {
                    *v /= amp;
                }
            }
        }
        let mut enc = RangeEncoder::new(bytes);
        let total_bits = bytes as i32 * 8;
        let tell0 = enc.tell();
        if tell0 == 1 {
            enc.bit_logp(false, 15);
        }
        if tell0 + 16 <= total_bits {
            enc.bit_logp(false, 1);
        }
        let mut tell = enc.tell();
        if lm > 0 && tell + 3 <= total_bits {
            enc.bit_logp(false, 3);
            tell = enc.tell();
        }
        let intra = self.frames == 0;
        if tell + 3 <= total_bits {
            enc.bit_logp(intra, 3);
        }
        let end = NB_EBANDS;
        let mut error = [0.0f32; 2 * NB_EBANDS];
        {
            let model = &E_PROB_MODEL[lm][usize::from(intra)];
            let mut prev = [0.0f32; 2];
            let budget = bytes as i32 * 8;
            let (coef, beta) = if intra { (0.0, BETA_INTRA) } else { (PRED_COEF[lm], BETA_COEF[lm]) };
            for i in 0..end {
                for ch in 0..c {
                    let xv = log_e[ch * NB_EBANDS + i];
                    let old = self.old_band[ch * NB_EBANDS + i].max(-9.0);
                    let f = xv - coef * old - prev[ch];
                    let mut qi = (0.5 + f).floor() as i32;
                    let tell = enc.tell();
                    let bits_left = budget - tell - 3 * c as i32 * (end - i) as i32;
                    if i != 0 && bits_left < 30 {
                        if bits_left < 24 {
                            qi = qi.min(1);
                        }
                        if bits_left < 16 {
                            qi = qi.max(-1);
                        }
                    }
                    if budget - tell >= 15 {
                        let pi = 2 * i.min(20);
                        laplace_encode(&mut enc, &mut qi, u32::from(model[pi]) << 7, u32::from(model[pi + 1]) << 6);
                    } else if budget - tell >= 2 {
                        qi = qi.clamp(-1, 1);
                        enc.icdf(((2 * qi) ^ -i32::from(qi < 0)) as usize, &SMALL_ENERGY_ICDF, 2);
                    } else if budget - tell >= 1 {
                        qi = qi.min(0);
                        enc.bit_logp(-qi != 0, 1);
                    } else {
                        qi = -1;
                    }
                    error[ch * NB_EBANDS + i] = f - qi as f32;
                    let q = qi as f32;
                    self.old_band[ch * NB_EBANDS + i] = coef * old + prev[ch] + q;
                    prev[ch] = prev[ch] + q - beta * q;
                }
            }
        }
        {
            let mut budget = bytes as i32 * 8;
            let mut tell = enc.tell();
            let logp = 4;
            let rsv = lm > 0 && tell + logp < budget;
            budget -= i32::from(rsv);
            let mut lp = logp;
            for _ in 0..end {
                if tell + lp <= budget {
                    enc.bit_logp(false, lp as u32);
                    tell = enc.tell();
                }
                lp = 5;
            }
            if rsv && TF_SELECT_TABLE[lm][0] != TF_SELECT_TABLE[lm][2] {
                enc.bit_logp(false, 1);
            }
        }
        tell = enc.tell();
        if tell + 4 <= total_bits {
            enc.icdf(2, &SPREAD_ICDF, 5);
        }
        let cap = init_caps(lm as i32, c);
        let offsets = [0i32; NB_EBANDS];
        let mut total_frac = total_bits << BITRES;
        let mut tell_frac = enc.tell_frac();
        #[allow(clippy::needless_range_loop)]
        for i in 0..end {
            let mut loop_logp = 6;
            let boost = 0;
            if tell_frac + (loop_logp << BITRES) < total_frac && boost < cap[i] {
                enc.bit_logp(false, loop_logp as u32);
                tell_frac = enc.tell_frac();
            }
            loop_logp = 6;
            let _ = loop_logp;
        }
        let _ = &mut total_frac;
        if tell_frac + (6 << BITRES) <= total_frac {
            enc.icdf(5, &TRIM_ICDF, 7);
        }
        let bits = ((bytes as i32 * 8) << BITRES) - enc.tell_frac() - 1;
        let alloc = {
            let mut rc = Coder::Enc(&mut enc);
            compute_allocation(0, end, &offsets, &cap, 5, bits, c, lm as i32, &mut rc)
        };
        for i in 0..end {
            if alloc.fine[i] <= 0 {
                continue;
            }
            for ch in 0..c {
                let e = &mut error[ch * NB_EBANDS + i];
                let scale = (1u32 << alloc.fine[i]) as f32;
                let q2 = (((*e + 0.5) * scale).floor() as i32).clamp(0, (1 << alloc.fine[i]) - 1);
                enc.bits(q2 as u32, alloc.fine[i] as u32);
                let offset = (q2 as f32 + 0.5) / scale - 0.5;
                self.old_band[ch * NB_EBANDS + i] += offset;
                *e -= offset;
            }
        }
        let masks = &mut vec![0u8; c * NB_EBANDS];
        {
            let (xa, xb) = x.split_at_mut(n);
            let input = BandsInput {
                start: 0,
                end,
                pulses: &alloc.pulses,
                short_blocks: false,
                spread: 2,
                dual_stereo: alloc.dual_stereo,
                intensity: alloc.intensity,
                tf_res: &[0; NB_EBANDS],
                total_bits: bytes as i32 * (8 << BITRES),
                balance: alloc.balance,
                coded_bands: alloc.coded_bands,
                lm: lm as i32,
            };
            let mut seed = self.rng;
            quant_all_bands(Coder::Enc(&mut enc), &input, xa, if c == 2 { Some(xb) } else { None }, masks, &mut seed);
        }
        let mut bits_left = bytes as i32 * 8 - enc.tell();
        for prio in 0..2 {
            for i in 0..end {
                if bits_left < c as i32 {
                    break;
                }
                if alloc.fine[i] >= MAX_FINE_BITS || alloc.priority[i] != prio {
                    continue;
                }
                for ch in 0..c {
                    let e = &mut error[ch * NB_EBANDS + i];
                    let q2 = u32::from(*e >= 0.0);
                    enc.bits(q2, 1);
                    let offset = (q2 as f32 - 0.5) / (1u32 << (alloc.fine[i] + 1)) as f32;
                    self.old_band[ch * NB_EBANDS + i] += offset;
                    *e -= offset;
                    bits_left -= 1;
                }
            }
        }
        if c == 1 {
            let (a, b) = self.old_band.split_at_mut(NB_EBANDS);
            b.copy_from_slice(a);
        }
        self.rng = enc.rng;
        self.frames += 1;
        enc.finish().0
    }
}
