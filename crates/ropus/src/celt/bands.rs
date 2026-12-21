//! Band shape coding: theta split, recursive band splitting, time-frequency changes, folding, stereo merge, denormalisation and anti-collapse.

use super::pvq;
use super::rate::{BITRES, bits_to_pulses, cache, get_pulses, pulses_to_bits};
use super::tables::*;
use crate::rc::{Coder, ilog};

pub(crate) fn lcg(seed: u32) -> u32 {
    seed.wrapping_mul(1_664_525).wrapping_add(1_013_904_223)
}

fn eb(j: usize) -> usize {
    EBAND5MS[j] as usize
}

fn frac_mul16(a: i32, b: i32) -> i32 {
    (16384 + a * b) >> 15
}

fn bitexact_cos(x: i32) -> i32 {
    let tmp = (4096 + x * x) >> 13;
    let x2 = tmp;
    let x2 = (32767 - x2) + frac_mul16(x2, -7651 + frac_mul16(x2, 8277 + frac_mul16(-626, x2)));
    1 + x2
}

fn bitexact_log2tan(isin: i32, icos: i32) -> i32 {
    let lc = ilog(icos as u32);
    let ls = ilog(isin as u32);
    let icos = icos << (15 - lc);
    let isin = isin << (15 - ls);
    (ls - lc) * (1 << 11) + frac_mul16(isin, frac_mul16(isin, -2597) + 7932)
        - frac_mul16(icos, frac_mul16(icos, -2597) + 7932)
}

fn isqrt32(mut val: u32) -> u32 {
    let mut g = 0u32;
    let mut bshift = (ilog(val) - 1) >> 1;
    let mut b = 1u32 << bshift;
    while bshift >= 0 {
        let t = ((g << 1) + b) << bshift;
        if t <= val {
            g += b;
            val -= t;
        }
        b >>= 1;
        bshift -= 1;
    }
    g
}

pub(crate) fn denormalise(
    x: &[f32],
    freq: &mut [f32],
    log_e: &[f32],
    start: usize,
    end: usize,
    m: usize,
    silence: bool,
) {
    let n = m * 120;
    let mut bound = m * eb(end);
    let mut start = start;
    let mut end = end;
    if silence {
        bound = 0;
        start = 0;
        end = 0;
    }
    for f in freq.iter_mut().take(m * eb(start)) {
        *f = 0.0;
    }
    for i in start..end {
        let lg = log_e[i] + f32::from(EMEANS[i]) / 16.0;
        let g = lg.min(32.0).exp2();
        for j in m * eb(i)..m * eb(i + 1) {
            freq[j] = x[j] * g;
        }
    }
    for f in freq.iter_mut().take(n).skip(bound) {
        *f = 0.0;
    }
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn anti_collapse(
    x: &mut [f32],
    masks: &[u8],
    lm: i32,
    channels: usize,
    size: usize,
    start: usize,
    end: usize,
    log_e: &[f32],
    prev1: &[f32],
    prev2: &[f32],
    pulses: &[i32],
    mut seed: u32,
) {
    for i in start..end {
        let n0 = eb(i + 1) - eb(i);
        let depth = ((1 + pulses[i]) / n0 as i32) >> lm;
        let thresh = 0.5 * (-0.125 * depth as f32).exp2();
        let sqrt_1 = 1.0 / ((n0 << lm) as f32).sqrt();
        for c in 0..channels {
            let mut p1 = prev1[c * NB_EBANDS + i];
            let mut p2 = prev2[c * NB_EBANDS + i];
            if channels == 1 {
                p1 = p1.max(prev1[NB_EBANDS + i]);
                p2 = p2.max(prev2[NB_EBANDS + i]);
            }
            let ediff = (log_e[c * NB_EBANDS + i] - p1.min(p2)).max(0.0);
            let mut r = 2.0 * (-ediff).exp2();
            if lm == 3 {
                r *= std::f32::consts::SQRT_2;
            }
            r = thresh.min(r) * sqrt_1;
            let base = c * size + (eb(i) << lm);
            let mut renorm = false;
            for k in 0..1usize << lm {
                if masks[i * channels + c] & (1 << k) == 0 {
                    for j in 0..n0 {
                        seed = lcg(seed);
                        x[base + (j << lm) + k] = if seed & 0x8000 != 0 { r } else { -r };
                    }
                    renorm = true;
                }
            }
            if renorm {
                pvq::renormalise(&mut x[base..base + (n0 << lm)], 1.0);
            }
        }
    }
}

fn haar1(x: &mut [f32], n0: usize, stride: usize) {
    let n0 = n0 >> 1;
    let k = std::f32::consts::FRAC_1_SQRT_2;
    for i in 0..stride {
        for j in 0..n0 {
            let a = k * x[stride * 2 * j + i];
            let b = k * x[stride * (2 * j + 1) + i];
            x[stride * 2 * j + i] = a + b;
            x[stride * (2 * j + 1) + i] = a - b;
        }
    }
}

fn deinterleave_hadamard(x: &mut [f32], n0: usize, stride: usize, hadamard: bool) {
    let n = n0 * stride;
    let mut tmp = vec![0.0f32; n];
    if hadamard {
        let order = &ORDERY_TABLE[stride - 2..];
        for i in 0..stride {
            for j in 0..n0 {
                tmp[order[i] as usize * n0 + j] = x[j * stride + i];
            }
        }
    } else {
        for i in 0..stride {
            for j in 0..n0 {
                tmp[i * n0 + j] = x[j * stride + i];
            }
        }
    }
    x[..n].copy_from_slice(&tmp);
}

fn interleave_hadamard(x: &mut [f32], n0: usize, stride: usize, hadamard: bool) {
    let n = n0 * stride;
    let mut tmp = vec![0.0f32; n];
    if hadamard {
        let order = &ORDERY_TABLE[stride - 2..];
        for i in 0..stride {
            for j in 0..n0 {
                tmp[j * stride + i] = x[order[i] as usize * n0 + j];
            }
        }
    } else {
        for i in 0..stride {
            for j in 0..n0 {
                tmp[j * stride + i] = x[i * n0 + j];
            }
        }
    }
    x[..n].copy_from_slice(&tmp);
}

fn stereo_merge(x: &mut [f32], y: &mut [f32], mid: f32, n: usize) {
    let xp: f32 = y[..n].iter().zip(&x[..n]).map(|(a, b)| a * b).sum();
    let side: f32 = y[..n].iter().map(|a| a * a).sum();
    let xp = mid * xp;
    let el = mid * mid + side - 2.0 * xp;
    let er = mid * mid + side + 2.0 * xp;
    if er < 6e-4 || el < 6e-4 {
        y[..n].copy_from_slice(&x[..n]);
        return;
    }
    let lgain = 1.0 / el.sqrt();
    let rgain = 1.0 / er.sqrt();
    for j in 0..n {
        let l = mid * x[j];
        let r = y[j];
        x[j] = lgain * (l - r);
        y[j] = rgain * (l + r);
    }
}

struct Context<'a, 'b> {
    rc: Coder<'a, 'b>,
    remaining: i32,
    band: usize,
    intensity: usize,
    spread: u32,
    tf_change: i32,
    seed: u32,
    avoid_split_noise: bool,
}

struct Split {
    inv: bool,
    imid: i32,
    iside: i32,
    delta: i32,
    itheta: i32,
    qalloc: i32,
}

fn compute_qn(n: i32, b: i32, offset: i32, pulse_cap: i32, stereo: bool) -> i32 {
    const EXP2: [i32; 8] = [16384, 17866, 19483, 21247, 23170, 25267, 27554, 30048];
    let mut n2 = 2 * n - 1;
    if stereo && n == 2 {
        n2 -= 1;
    }
    let mut qb = (b + n2 * offset) / n2;
    qb = qb.min(b - pulse_cap - (4 << BITRES));
    qb = qb.min(8 << BITRES);
    if qb < (1 << BITRES >> 1) {
        1
    } else {
        let qn = EXP2[(qb & 7) as usize] >> (14 - (qb >> BITRES));
        (qn + 1) >> 1 << 1
    }
}

#[allow(clippy::too_many_arguments)]
fn compute_theta(
    ctx: &mut Context,
    x: &[f32],
    y: &[f32],
    n: usize,
    b: &mut i32,
    bb: usize,
    b0: usize,
    lm: i32,
    stereo: bool,
    fill: &mut u32,
) -> Split {
    let pulse_cap = i32::from(LOG_N400[ctx.band]) + lm * (1 << BITRES);
    let offset = (pulse_cap >> 1) - if stereo && n == 2 { 16 } else { 4 };
    let mut qn = compute_qn(n as i32, *b, offset, pulse_cap, stereo);
    if stereo && ctx.band >= ctx.intensity {
        qn = 1;
    }
    let tell = ctx.rc.tell_frac();
    let mut itheta = 0i32;
    let mut inv = false;
    if let Coder::Enc(_) = ctx.rc {
        let emid: f32 = 1e-15 + x[..n].iter().map(|v| v * v).sum::<f32>();
        let eside: f32 = 1e-15 + y[..n].iter().map(|v| v * v).sum::<f32>();
        let theta = (0.5 + 16384.0 * std::f32::consts::FRAC_2_PI * eside.sqrt().atan2(emid.sqrt())).floor() as i32;
        itheta = theta.clamp(0, 16384);
    }
    if qn != 1 {
        match &mut ctx.rc {
            Coder::Dec(dec) => {
                if stereo && n > 2 {
                    let p0 = 3;
                    let x0 = qn / 2;
                    let ft = p0 * (x0 + 1) + x0;
                    let fs = dec.decode(ft as u32) as i32;
                    let xv = if fs < (x0 + 1) * p0 { fs / p0 } else { x0 + 1 + (fs - (x0 + 1) * p0) };
                    let (fl, fh) = if xv <= x0 {
                        (p0 * xv, p0 * (xv + 1))
                    } else {
                        ((xv - 1 - x0) + (x0 + 1) * p0, (xv - x0) + (x0 + 1) * p0)
                    };
                    dec.update(fl as u32, fh as u32, ft as u32);
                    itheta = xv;
                } else if b0 > 1 || stereo {
                    itheta = dec.uint((qn + 1) as u32) as i32;
                } else {
                    let ft = ((qn >> 1) + 1) * ((qn >> 1) + 1);
                    let fm = dec.decode(ft as u32) as i32;
                    let (fs, fl);
                    if fm < (((qn >> 1) * ((qn >> 1) + 1)) >> 1) {
                        itheta = (isqrt32(8 * fm as u32 + 1) as i32 - 1) >> 1;
                        fs = itheta + 1;
                        fl = (itheta * (itheta + 1)) >> 1;
                    } else {
                        itheta = (2 * (qn + 1) - isqrt32(8 * (ft - fm - 1) as u32 + 1) as i32) >> 1;
                        fs = qn + 1 - itheta;
                        fl = ft - (((qn + 1 - itheta) * (qn + 2 - itheta)) >> 1);
                    }
                    dec.update(fl as u32, (fl + fs) as u32, ft as u32);
                }
                itheta = itheta * 16384 / qn;
            }
            Coder::Enc(enc) => {
                itheta = (itheta * qn + 8192) >> 14;
                if b0 > 1 || stereo {
                    enc.uint(itheta as u32, (qn + 1) as u32);
                } else {
                    let ft = ((qn >> 1) + 1) * ((qn >> 1) + 1);
                    let fs = if itheta <= qn >> 1 { itheta + 1 } else { qn + 1 - itheta };
                    let fl = if itheta <= qn >> 1 {
                        (itheta * (itheta + 1)) >> 1
                    } else {
                        ft - (((qn + 1 - itheta) * (qn + 2 - itheta)) >> 1)
                    };
                    enc.encode(fl as u32, (fl + fs) as u32, ft as u32);
                }
                itheta = itheta * 16384 / qn;
            }
        }
    } else if stereo {
        if *b > 2 << BITRES && ctx.remaining > 2 << BITRES {
            match &mut ctx.rc {
                Coder::Dec(dec) => inv = dec.bit_logp(2),
                Coder::Enc(enc) => enc.bit_logp(false, 2),
            }
        }
        itheta = 0;
    } else {
        itheta = 0;
    }
    let qalloc = ctx.rc.tell_frac() - tell;
    *b -= qalloc;
    let (imid, iside, delta);
    if itheta == 0 {
        imid = 32767;
        iside = 0;
        *fill &= (1 << bb) - 1;
        delta = -16384;
    } else if itheta == 16384 {
        imid = 0;
        iside = 32767;
        *fill &= ((1 << bb) - 1) << bb;
        delta = 16384;
    } else {
        imid = bitexact_cos(itheta);
        iside = bitexact_cos(16384 - itheta);
        delta = frac_mul16((n as i32 - 1) << 7, bitexact_log2tan(iside, imid));
    }
    Split { inv, imid, iside, delta, itheta, qalloc }
}

fn quant_band_n1(
    ctx: &mut Context,
    x: &mut [f32],
    y: Option<&mut [f32]>,
    mut b: i32,
    lowband_out: Option<&mut [f32]>,
) -> u32 {
    let mut first = true;
    let mut sign;
    let mut targets: Vec<&mut [f32]> = vec![x];
    if let Some(y) = y {
        targets.push(y);
    }
    for t in targets.iter_mut() {
        sign = 0;
        if ctx.remaining >= 1 << BITRES {
            sign = match &mut ctx.rc {
                Coder::Dec(dec) => dec.bits(1),
                Coder::Enc(enc) => {
                    let s = u32::from(t[0] < 0.0);
                    enc.bits(s, 1);
                    s
                }
            };
            ctx.remaining -= 1 << BITRES;
            b -= 1 << BITRES;
        }
        t[0] = if sign != 0 { -1.0 } else { 1.0 };
        first = false;
    }
    let _ = (b, first);
    if let Some(out) = lowband_out {
        out[0] = targets[0][0] / 16.0;
    }
    1
}

#[allow(clippy::too_many_arguments)]
fn quant_partition(
    ctx: &mut Context,
    x: &mut [f32],
    n: usize,
    b: i32,
    bb: usize,
    lowband: Option<&[f32]>,
    lm: i32,
    gain: f32,
    mut fill: u32,
) -> u32 {
    let mut b = b;
    let mut bb = bb;
    let b0 = bb;
    let mut lm = lm;
    let mut n = n;
    let c = cache(lm, ctx.band);
    if lm != -1 && b > i32::from(c[usize::from(c[0])]) + 12 && n > 2 {
        n >>= 1;
        lm -= 1;
        if bb == 1 {
            fill = (fill & 1) | (fill << 1);
        }
        bb = (bb + 1) >> 1;
        let (left, right) = x.split_at_mut(n);
        let sp = compute_theta(ctx, left, right, n, &mut b, bb, b0, lm, false, &mut fill);
        let mid = sp.imid as f32 / 32768.0;
        let side = sp.iside as f32 / 32768.0;
        let mut delta = sp.delta;
        if b0 > 1 && (sp.itheta & 0x3fff) != 0 {
            if sp.itheta > 8192 {
                delta -= delta >> (4 - lm);
            } else {
                delta = 0.min(delta + ((n as i32) << BITRES >> (5 - lm)));
            }
        }
        let mut mbits = 0.max(b.min((b - delta) / 2));
        let mut sbits = b - mbits;
        ctx.remaining -= sp.qalloc;
        let next_lowband2 = lowband.map(|l| &l[n..]);
        let mut rebalance = ctx.remaining;

        let cm = if mbits >= sbits {
            let mut cm_a = quant_partition(ctx, left, n, mbits, bb, lowband, lm, gain * mid, fill);
            rebalance = mbits - (rebalance - ctx.remaining);
            if rebalance > 3 << BITRES && sp.itheta != 0 {
                sbits += rebalance - (3 << BITRES);
            }
            cm_a |= quant_partition(ctx, right, n, sbits, bb, next_lowband2, lm, gain * side, fill >> bb) << (b0 >> 1);
            cm_a
        } else {
            let mut cm_a =
                quant_partition(ctx, right, n, sbits, bb, next_lowband2, lm, gain * side, fill >> bb) << (b0 >> 1);
            rebalance = sbits - (rebalance - ctx.remaining);
            if rebalance > 3 << BITRES && sp.itheta != 16384 {
                mbits += rebalance - (3 << BITRES);
            }
            cm_a |= quant_partition(ctx, left, n, mbits, bb, lowband, lm, gain * mid, fill);
            cm_a
        };
        return cm;
    }
    let mut q = bits_to_pulses(ctx.band, lm, b);
    let mut curr_bits = pulses_to_bits(ctx.band, lm, q);
    ctx.remaining -= curr_bits;
    while ctx.remaining < 0 && q > 0 {
        ctx.remaining += curr_bits;
        q -= 1;
        curr_bits = pulses_to_bits(ctx.band, lm, q);
        ctx.remaining -= curr_bits;
    }
    if q != 0 {
        let k = get_pulses(q) as usize;
        return match &mut ctx.rc {
            Coder::Dec(dec) => pvq::unquant(x, n, k, ctx.spread, bb, dec, gain),
            Coder::Enc(enc) => pvq::quant(x, n, k, ctx.spread, bb, enc, gain),
        };
    }
    let cm_mask = ((1u64 << bb) - 1) as u32;
    fill &= cm_mask;
    if fill == 0 {
        for v in x.iter_mut().take(n) {
            *v = 0.0;
        }
        return 0;
    }

    let cm = match lowband {
        None => {
            for v in x.iter_mut().take(n) {
                ctx.seed = lcg(ctx.seed);
                *v = (ctx.seed as i32 >> 20) as f32;
            }
            cm_mask
        }
        Some(low) => {
            for j in 0..n {
                ctx.seed = lcg(ctx.seed);
                let tmp = 1.0 / 256.0;
                let tmp = if ctx.seed & 0x8000 != 0 { tmp } else { -tmp };
                x[j] = low[j] + tmp;
            }
            fill
        }
    };
    pvq::renormalise(&mut x[..n], gain);
    cm
}

#[allow(clippy::too_many_arguments)]
fn quant_band(
    ctx: &mut Context,
    x: &mut [f32],
    n: usize,
    b: i32,
    bb: usize,
    lowband: Option<&[f32]>,
    lm: i32,
    lowband_out: Option<&mut [f32]>,
    gain: f32,
    mut fill: u32,
) -> u32 {
    const INTERLEAVE: [u32; 16] = [0, 1, 1, 1, 2, 3, 3, 3, 2, 3, 3, 3, 2, 3, 3, 3];
    const DEINTERLEAVE: [u32; 16] =
        [0x00, 0x03, 0x0C, 0x0F, 0x30, 0x33, 0x3C, 0x3F, 0xC0, 0xC3, 0xCC, 0xCF, 0xF0, 0xF3, 0xFC, 0xFF];
    let n0 = n;
    let mut n_b = n;
    let mut b0 = bb;
    let mut bb = bb;
    let mut time_divide = 0;
    let mut recombine = 0usize;
    let long_blocks = b0 == 1;
    n_b /= bb;
    if n == 1 {
        return quant_band_n1(ctx, x, None, b, lowband_out);
    }
    let mut tf_change = ctx.tf_change;

    if tf_change > 0 {
        recombine = tf_change as usize;
    }
    let mut local: Option<Vec<f32>> = None;
    if let Some(low) = lowband
        && (recombine > 0 || ((n_b & 1) == 0 && tf_change < 0) || b0 > 1)
    {
        local = Some(low[..n].to_vec());
    }
    let low_ref: Option<&[f32]> = lowband;
    let mut work: Option<Vec<f32>> = local;
    for k in 0..recombine {
        if let Some(w) = work.as_mut() {
            haar1(w, n >> k, 1 << k);
        }
        fill = INTERLEAVE[(fill & 0xF) as usize] | INTERLEAVE[(fill >> 4) as usize] << 2;
    }
    bb >>= recombine;
    n_b <<= recombine;
    while (n_b & 1) == 0 && tf_change < 0 {
        if let Some(w) = work.as_mut() {
            haar1(w, n_b, bb);
        }
        fill |= fill << bb;
        bb <<= 1;
        n_b >>= 1;
        time_divide += 1;
        tf_change += 1;
    }
    b0 = bb;
    let n_b0 = n_b;
    if b0 > 1
        && let Some(w) = work.as_mut()
    {
        deinterleave_hadamard(w, n_b >> recombine, b0 << recombine, long_blocks);
    }
    let low_used: Option<&[f32]> = match work.as_ref() {
        Some(w) => Some(w.as_slice()),
        None => low_ref,
    };
    let mut cm = quant_partition(ctx, x, n, b, bb, low_used, lm, gain, fill);
    if b0 > 1 {
        interleave_hadamard(x, n_b >> recombine, b0 << recombine, long_blocks);
    }
    let mut n_b = n_b0;
    let mut bb = b0;
    for _ in 0..time_divide {
        bb >>= 1;
        n_b <<= 1;
        cm |= cm >> bb;
        haar1(x, n_b, bb);
    }
    for k in 0..recombine {
        cm = DEINTERLEAVE[cm as usize & 15];
        haar1(x, n0 >> k, 1 << k);
    }
    bb <<= recombine;
    if let Some(out) = lowband_out {
        let scale = (n0 as f32).sqrt();
        for j in 0..n0 {
            out[j] = scale * x[j];
        }
    }
    cm & ((1u32 << bb) - 1)
}

#[allow(clippy::too_many_arguments)]
fn quant_band_stereo(
    ctx: &mut Context,
    x: &mut [f32],
    y: &mut [f32],
    n: usize,
    b: i32,
    bb: usize,
    lowband: Option<&[f32]>,
    lm: i32,
    lowband_out: Option<&mut [f32]>,
    fill: u32,
) -> u32 {
    if n == 1 {
        return quant_band_n1(ctx, x, Some(y), b, lowband_out);
    }
    let orig_fill = fill;
    let mut fill = fill;
    let mut b = b;
    let sp = compute_theta(ctx, x, y, n, &mut b, bb, bb, lm, true, &mut fill);
    let mid = sp.imid as f32 / 32768.0;
    let side = sp.iside as f32 / 32768.0;
    let mut cm;
    if n == 2 {
        let mut mbits = b;
        let mut sbits = 0;
        if sp.itheta != 0 && sp.itheta != 16384 {
            sbits = 1 << BITRES;
        }
        mbits -= sbits;
        let c = sp.itheta > 8192;
        ctx.remaining -= sp.qalloc + sbits;
        let mut sign = 0;
        if sbits > 0 {
            sign = match &mut ctx.rc {
                Coder::Dec(dec) => dec.bits(1) as i32,
                Coder::Enc(_) => 0,
            };
        }
        let sign = 1 - 2 * sign;
        let (x2, y2) = if c { (&mut *y, &mut *x) } else { (&mut *x, &mut *y) };
        cm = quant_band(ctx, x2, n, mbits, bb, lowband, lm, lowband_out, 1.0, orig_fill);
        y2[0] = -(sign as f32) * x2[1];
        y2[1] = sign as f32 * x2[0];
        x[0] *= mid;
        x[1] *= mid;
        y[0] *= side;
        y[1] *= side;
        let t = x[0];
        x[0] = t - y[0];
        y[0] += t;
        let t = x[1];
        x[1] = t - y[1];
        y[1] += t;
    } else {
        let mut mbits = 0.max(b.min((b - sp.delta) / 2));
        let mut sbits = b - mbits;
        ctx.remaining -= sp.qalloc;
        let mut rebalance = ctx.remaining;
        if mbits >= sbits {
            cm = quant_band(ctx, x, n, mbits, bb, lowband, lm, lowband_out, 1.0, fill);
            rebalance = mbits - (rebalance - ctx.remaining);
            if rebalance > 3 << BITRES && sp.itheta != 0 {
                sbits += rebalance - (3 << BITRES);
            }
            cm |= quant_band(ctx, y, n, sbits, bb, None, lm, None, side, fill >> bb);
        } else {
            cm = quant_band(ctx, y, n, sbits, bb, None, lm, None, side, fill >> bb);
            rebalance = sbits - (rebalance - ctx.remaining);
            if rebalance > 3 << BITRES && sp.itheta != 16384 {
                mbits += rebalance - (3 << BITRES);
            }
            cm |= quant_band(ctx, x, n, mbits, bb, lowband, lm, lowband_out, 1.0, fill);
        }
        stereo_merge(x, y, mid, n);
    }
    if sp.inv {
        for v in y.iter_mut().take(n) {
            *v = -*v;
        }
    }
    cm
}

pub(crate) struct BandsInput<'a> {
    pub start: usize,
    pub end: usize,
    pub pulses: &'a [i32; NB_EBANDS],
    pub short_blocks: bool,
    pub spread: u32,
    pub dual_stereo: bool,
    pub intensity: usize,
    pub tf_res: &'a [i32; NB_EBANDS],
    pub total_bits: i32,
    pub balance: i32,
    pub coded_bands: usize,
    pub lm: i32,
}

pub(crate) fn quant_all_bands(
    rc: Coder,
    input: &BandsInput,
    x: &mut [f32],
    mut y: Option<&mut [f32]>,
    masks: &mut [u8],
    seed: &mut u32,
) {
    let (start, end, lm) = (input.start, input.end, input.lm);
    let m = 1usize << lm;
    let bb = if input.short_blocks { m } else { 1 };
    let channels = if y.is_some() { 2 } else { 1 };
    let norm_offset = m * eb(start);
    let norm_len = m * eb(NB_EBANDS - 1) - norm_offset;
    let mut norm = vec![0.0f32; channels * norm_len.max(1) + m * 22];
    let (norm1, norm2) = norm.split_at_mut(norm_len.max(1));
    let mut lowband_offset = 0usize;
    let mut update_lowband = true;
    let mut dual_stereo = input.dual_stereo;
    let mut balance = input.balance;
    let mut ctx = Context {
        rc,
        remaining: 0,
        band: 0,
        intensity: input.intensity,
        spread: input.spread,
        tf_change: 0,
        seed: *seed,
        avoid_split_noise: bb > 1,
    };
    for i in start..end {
        ctx.band = i;
        let last = i == end - 1;
        let n = m * (eb(i + 1) - eb(i));
        let tell = ctx.rc.tell_frac();
        if i != start {
            balance -= tell;
        }
        let remaining_bits = input.total_bits - tell - 1;
        ctx.remaining = remaining_bits;

        let b = if i < input.coded_bands {
            let curr_balance = balance / 3.min((input.coded_bands - i) as i32);
            0.max(16383.min((remaining_bits + 1).min(input.pulses[i] + curr_balance)))
        } else {
            0
        };
        if (m * eb(i) >= m * eb(start) + n || i == start + 1) && (update_lowband || lowband_offset == 0) {
            lowband_offset = i;
        }
        if i == start + 1 {
            let n1 = m * (eb(start + 1) - eb(start));
            let n2 = m * (eb(start + 2) - eb(start + 1));
            if n2 > n1 {
                let (a, b2) = (n1, 2 * n1 - n2);
                let tmp: Vec<f32> = norm1[b2..b2 + (n2 - n1)].to_vec();
                norm1[a..a + (n2 - n1)].copy_from_slice(&tmp);
                if dual_stereo {
                    let tmp: Vec<f32> = norm2[b2..b2 + (n2 - n1)].to_vec();
                    norm2[a..a + (n2 - n1)].copy_from_slice(&tmp);
                }
            }
        }
        ctx.tf_change = input.tf_res[i];
        let tf_change = ctx.tf_change;
        let mut effective_lowband: Option<usize> = None;
        let (mut x_cm, mut y_cm);
        if lowband_offset != 0 && (input.spread != 3 || bb > 1 || tf_change < 0) {
            let el = (m * eb(lowband_offset)).saturating_sub(norm_offset + n);
            effective_lowband = Some(el);
            let mut fold_start = lowband_offset;
            loop {
                fold_start -= 1;
                if m * eb(fold_start) <= el + norm_offset {
                    break;
                }
            }
            let mut fold_end = lowband_offset - 1;
            loop {
                fold_end += 1;
                if !(fold_end < i && m * eb(fold_end) < el + norm_offset + n) {
                    break;
                }
            }
            x_cm = 0u32;
            y_cm = 0u32;
            for f in fold_start..fold_end {
                x_cm |= u32::from(masks[f * channels]);
                y_cm |= u32::from(masks[f * channels + channels - 1]);
            }
        } else {
            x_cm = (1u32 << bb) - 1;
            y_cm = x_cm;
        }
        if dual_stereo && i == input.intensity {
            dual_stereo = false;
            for j in 0..m * eb(i) - norm_offset {
                norm1[j] = 0.5 * (norm1[j] + norm2[j]);
            }
        }
        let band_start = m * eb(i);
        let out_at = band_start - norm_offset;
        let xs = &mut x[band_start..band_start + n];
        if dual_stereo {
            let ys = &mut y.as_mut().unwrap()[band_start..band_start + n];
            let low1: Option<Vec<f32>> = effective_lowband.map(|e| norm1[e..e + n.min(norm1.len() - e)].to_vec());
            let low2: Option<Vec<f32>> = effective_lowband.map(|e| norm2[e..e + n.min(norm2.len() - e)].to_vec());
            let out1 = if last { None } else { Some(&mut norm1[out_at..out_at + n]) };
            x_cm = quant_band(&mut ctx, xs, n, b / 2, bb, low1.as_deref(), lm, out1, 1.0, x_cm);
            let out2 = if last { None } else { Some(&mut norm2[out_at..out_at + n]) };
            y_cm = quant_band(&mut ctx, ys, n, b / 2, bb, low2.as_deref(), lm, out2, 1.0, y_cm);
        } else {
            let low1: Option<Vec<f32>> = effective_lowband.map(|e| norm1[e..e + n.min(norm1.len() - e)].to_vec());
            if let Some(ys) = y.as_mut() {
                let ys = &mut ys[band_start..band_start + n];
                let out1 = if last { None } else { Some(&mut norm1[out_at..out_at + n]) };
                x_cm = quant_band_stereo(&mut ctx, xs, ys, n, b, bb, low1.as_deref(), lm, out1, x_cm | y_cm);
            } else {
                let out1 = if last { None } else { Some(&mut norm1[out_at..out_at + n]) };
                x_cm = quant_band(&mut ctx, xs, n, b, bb, low1.as_deref(), lm, out1, 1.0, x_cm | y_cm);
            }
            y_cm = x_cm;
        }
        masks[i * channels] = x_cm as u8;
        masks[i * channels + channels - 1] = y_cm as u8;
        balance += input.pulses[i] + tell;
        update_lowband = b > (n as i32) << BITRES;
        ctx.avoid_split_noise = false;
    }
    *seed = ctx.seed;
}
