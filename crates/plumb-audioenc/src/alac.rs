//! Apple Lossless (ALAC) encoder writing an M4A file. Each 4096 sample frame is one packet. Stereo is coded as mid/side
//! (`u = (l + r) >> 1`, `v = l - r`); every channel is predicted by a 8 tap adaptive sign LMS filter whose starting
//! coefficients come from a Levinson-Durbin fit of the frame, and the residual is coded with adaptive Rice codes and
//! zero runs. The predictor and the adaptation rules mirror the decoder step for step, so the stream is exact. Only
//! 16 bit input is produced; the shifted-bytes and raw escape modes are not used.

use std::io::Cursor;

use crate::core::{MediaError, Result};
use crate::mp4;

const FRAME: usize = 4096;
const ORDER: usize = 8;
const DEN_SHIFT: u32 = 9;
const PB: u32 = 40;
const MB: u32 = 10;
const KB: u32 = 14;
const PB_FACTOR: u32 = 4;

struct Bits {
    out: Vec<u8>,
    acc: u64,
    n: u32,
}

impl Bits {
    fn put(&mut self, v: u32, n: u32) {
        if n == 0 {
            return;
        }
        self.acc = self.acc << n | u64::from(v) & ((1u64 << n) - 1);
        self.n += n;
        while self.n >= 8 {
            self.n -= 8;
            self.out.push((self.acc >> self.n) as u8);
        }
    }

    fn finish(mut self) -> Vec<u8> {
        if self.n > 0 {
            let pad = 8 - self.n;
            self.put(0, pad);
        }
        self.out
    }
}

/// Writes one value: unary quotient, then the remainder in `k` bits (`k - 1` when it is zero); large values escape.
fn put_rice(w: &mut Bits, value: u32, k: u32, bps: u32) {
    let m = (1u32 << k) - 1;
    let q = value / m;
    if q < 9 {
        for _ in 0..q {
            w.put(1, 1);
        }
        w.put(0, 1);
        if k > 1 {
            let r = value % m;
            if r > 0 {
                w.put(r + 1, k);
            } else {
                w.put(0, k - 1);
            }
        }
    } else {
        for _ in 0..9 {
            w.put(1, 1);
        }
        w.put(value, bps);
    }
}

fn clip(v: i32, bps: u32) -> i32 {
    let s = 32 - bps;
    v.wrapping_shl(s) >> s
}

/// Fits `ORDER` coefficients (scaled by `2^DEN_SHIFT`) to the signal with Levinson-Durbin on its autocorrelation.
fn fit(x: &[i32]) -> [i32; ORDER] {
    let n = x.len();
    let mut r = [0f64; ORDER + 1];
    for (lag, v) in r.iter_mut().enumerate() {
        *v = (lag..n).map(|i| f64::from(x[i]) * f64::from(x[i - lag])).sum();
    }
    let mut out = [0i32; ORDER];
    if r[0] < 1.0 {
        out[0] = 1 << DEN_SHIFT;
        return out;
    }
    r[0] *= 1.0 + 1e-9;
    let mut a = [0f64; ORDER + 1];
    let mut err = r[0];
    for i in 1..=ORDER {
        let acc: f64 = r[i] - (1..i).map(|j| a[j] * r[i - j]).sum::<f64>();
        let k = acc / err;
        let prev = a;
        a[i] = k;
        for j in 1..i {
            a[j] = prev[j] - k * prev[i - j];
        }
        err *= 1.0 - k * k;
        if err <= 0.0 {
            break;
        }
    }
    // The decoder predicts `past0 + sum(c * (s - past0))`, which is a plain linear predictor when the weights sum to 1.
    let sum: f64 = a[1..].iter().sum();
    a[1] += 1.0 - sum;
    let scale = f64::from(1 << DEN_SHIFT);
    for (o, w) in out.iter_mut().zip(&a[1..]) {
        *o = (w * scale).round().clamp(-32768.0, 32767.0) as i32;
    }
    out
}

/// Residuals of one channel; the decoder's prediction, update and clipping rules, run forward.
fn predict(x: &[i32], bps: u32, coefs: &mut [i32; ORDER]) -> Vec<i32> {
    let n = x.len();
    let mut res = vec![0i32; n];
    if n == 0 {
        return res;
    }
    res[0] = x[0];
    for i in 1..(1 + ORDER).min(n) {
        res[i] = clip(x[i].wrapping_sub(x[i - 1]), bps);
    }
    for i in 1 + ORDER..n {
        let past0 = x[i - ORDER - 1];
        let sum = coefs
            .iter()
            .rev()
            .zip(&x[i - ORDER..i])
            .fold(0i32, |a, (&c, &s)| a.wrapping_add(c.wrapping_mul(s - past0)));
        let val = sum.wrapping_add((1 << DEN_SHIFT) >> 1) >> DEN_SHIFT;
        let r = clip(x[i].wrapping_sub(past0).wrapping_sub(val), bps);
        res[i] = r;
        let mut left = r;
        if r != 0 {
            let pairs = coefs.iter_mut().rev().zip(&x[i - ORDER..i]).enumerate();
            if r > 0 {
                for (j, (coef, &s)) in pairs {
                    let d = past0 - s;
                    let sign = d.signum();
                    *coef -= sign;
                    left -= (1 + j as i32) * ((sign * d) >> DEN_SHIFT);
                    if left <= 0 {
                        break;
                    }
                }
            } else {
                for (j, (coef, &s)) in pairs {
                    let d = past0 - s;
                    let sign = d.signum();
                    *coef += sign;
                    left -= (1 + j as i32) * ((-sign * d) >> DEN_SHIFT);
                    if left >= 0 {
                        break;
                    }
                }
            }
        }
    }
    res
}

fn put_residuals(w: &mut Bits, res: &[i32], bps: u32) {
    let mut mb = MB;
    let mut toggle = false;
    let mut i = 0;
    while i < res.len() {
        let mut val = if res[i] >= 0 { (res[i] as u32) << 1 } else { ((-(res[i] as i64) as u32) << 1) - 1 };
        let coded = if toggle { val.saturating_sub(1) } else { val };
        let k = (31 - ((mb >> 9) + 3).leading_zeros()).min(KB);
        put_rice(w, coded, k, bps);
        if val > 0xffff {
            val = 0xffff;
            mb = val;
        } else {
            mb = mb.wrapping_add(PB_FACTOR * PB / 4 * val).wrapping_sub((PB_FACTOR * PB / 4).wrapping_mul(mb) >> 9);
        }
        toggle = false;
        i += 1;
        if mb < 128 && i < res.len() {
            let run = res[i..].iter().take_while(|&&v| v == 0).count().min(0xffff);
            let k = (mb.leading_zeros() - 24 + ((mb + 16) >> 6)).min(KB);
            put_rice(w, run as u32, k, 16);
            toggle = run < 0xffff;
            mb = 0;
            i += run;
        }
    }
}

/// One channel's lane header (mode, denominator shift, Rice factor, order, coefficients).
fn put_lane(w: &mut Bits, coefs: &[i32; ORDER]) {
    w.put(0, 4);
    w.put(DEN_SHIFT, 4);
    w.put(PB_FACTOR, 3);
    w.put(ORDER as u32, 5);
    for &c in coefs {
        w.put(c as u32 & 0xffff, 16);
    }
}

fn packet(chunk: &[i32], channels: usize) -> Vec<u8> {
    let n = chunk.len() / channels;
    let mut w = Bits { out: Vec::new(), acc: 0, n: 0 };
    let header = |w: &mut Bits| {
        w.put(0, 4);
        w.put(0, 12);
        w.put((n != FRAME) as u32, 1);
        w.put(0, 2);
        w.put(0, 1);
        if n != FRAME {
            w.put(n as u32, 32);
        }
    };
    if channels == 1 {
        w.put(0, 3);
        header(&mut w);
        w.put(0, 8);
        w.put(0, 8);
        let mut coefs = fit(chunk);
        put_lane(&mut w, &coefs);
        let res = predict(chunk, 16, &mut coefs);
        put_residuals(&mut w, &res, 16);
    } else {
        w.put(1, 3);
        header(&mut w);
        let (mut mid, mut side) = (Vec::with_capacity(n), Vec::with_capacity(n));
        for f in chunk.as_chunks::<2>().0 {
            mid.push((f[0] + f[1]) >> 1);
            side.push(f[0] - f[1]);
        }
        w.put(1, 8);
        w.put(1, 8);
        let (mut c0, mut c1) = (fit(&mid), fit(&side));
        put_lane(&mut w, &c0);
        put_lane(&mut w, &c1);
        let r0 = predict(&mid, 17, &mut c0);
        let r1 = predict(&side, 17, &mut c1);
        put_residuals(&mut w, &r0, 17);
        put_residuals(&mut w, &r1, 17);
    }
    w.put(7, 3);
    w.finish()
}

/// `samples` are interleaved mono or stereo floats in -1..1.
pub fn encode(samples: &[f32], sample_rate: u32, channels: usize) -> Result<Vec<u8>> {
    if channels == 0 || channels > 2 {
        return Err(MediaError::Codec("alac: one or two channels".into()));
    }
    let pcm: Vec<i32> = samples.iter().map(|s| (s.clamp(-1.0, 1.0) * 32767.0).round() as i32).collect();
    let frames = pcm.len() / channels;
    let mut cookie = Vec::with_capacity(24);
    cookie.extend_from_slice(&(FRAME as u32).to_be_bytes());
    cookie.extend_from_slice(&[0, 16, PB as u8, MB as u8, KB as u8, channels as u8]);
    cookie.extend_from_slice(&255u16.to_be_bytes());
    cookie.extend_from_slice(&0u32.to_be_bytes());
    cookie.extend_from_slice(&0u32.to_be_bytes());
    cookie.extend_from_slice(&sample_rate.to_be_bytes());
    let mut w = mp4::Writer::new(Cursor::new(Vec::new()))?;
    let track = w.add_track(mp4::TrackSetup::Alac { sample_rate, channels: channels as u32, cookie }, sample_rate);
    for chunk in pcm.chunks(FRAME * channels) {
        let data = packet(chunk, channels);
        w.write_sample(track, &data, (chunk.len() / channels) as u32, 0, true)?;
    }
    w.set_edit(track, 0, frames as u64);
    Ok(w.finish()?.into_inner())
}
