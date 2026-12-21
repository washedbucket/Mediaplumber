//! MPEG-1 Layer I and Layer II audio encoder (ISO/IEC 11172-3), the counterpart of `mp12.rs`. Both layers cut the signal
//! into 32 subbands with the polyphase filter bank, scale each block of 12 samples by a 6-bit scale factor and
//! quantize it with the number of bits a greedy allocation gives that subband. The allocation minimizes the total
//! squared error inside the frame's bit budget (no psychoacoustic model, no joint stereo, no CRC). Layer II keeps the
//! scale factor selection information so equal factors are sent once, and packs 3, 5 and 9 level samples in groups.
#![allow(clippy::needless_range_loop)]

use std::f64::consts::PI;
use std::sync::OnceLock;

use crate::impls::mp3tables::SYNTHESIS_D;
use crate::impls::mp12::{QUANT, SBI, SBQ, scalefactor};

const RATES: [u32; 3] = [44_100, 48_000, 32_000];
const KBPS_1: [u32; 14] = [32, 64, 96, 128, 160, 192, 224, 256, 288, 320, 352, 384, 416, 448];
const KBPS_2: [u32; 14] = [32, 48, 56, 64, 80, 96, 112, 128, 160, 192, 224, 256, 320, 384];

struct Filter {
    window: [f32; 512],
    matrix: Vec<[f32; 64]>,
}

fn filter() -> &'static Filter {
    static F: OnceLock<Filter> = OnceLock::new();
    F.get_or_init(|| {
        let mut window = [0f32; 512];
        for (w, d) in window.iter_mut().zip(SYNTHESIS_D.iter()) {
            *w = d / 32.0;
        }
        let matrix = (0..32)
            .map(|k| {
                let mut r = [0f32; 64];
                for (i, c) in r.iter_mut().enumerate() {
                    *c = ((2 * k + 1) as f64 * (i as f64 - 16.0) * PI / 64.0).cos() as f32;
                }
                r
            })
            .collect();
        Filter { window, matrix }
    })
}

/// Feeds 32 new samples through the analysis filter bank and returns one sample for each of the 32 subbands.
fn analyze(x: &mut [f32; 512], input: &[f32]) -> [f32; 32] {
    let f = filter();
    x.copy_within(0..480, 32);
    for i in 0..32 {
        x[31 - i] = input[i];
    }
    let mut y = [0f32; 64];
    for (i, yi) in y.iter_mut().enumerate() {
        *yi = (0..8).map(|j| f.window[i + 64 * j] * x[i + 64 * j]).sum();
    }
    std::array::from_fn(|k| f.matrix[k].iter().zip(&y).map(|(a, b)| a * b).sum())
}

#[derive(Default)]
struct Bits {
    out: Vec<u8>,
    acc: u64,
    n: u32,
}

impl Bits {
    fn put(&mut self, v: u32, n: u32) {
        self.acc = self.acc << n | u64::from(v) & ((1u64 << n) - 1);
        self.n += n;
        while self.n >= 8 {
            self.n -= 8;
            self.out.push((self.acc >> self.n) as u8);
        }
    }

    fn len(&self) -> usize {
        self.out.len() * 8 + self.n as usize
    }
}

/// The scale factor index whose factor just covers `peak`.
fn scale_index(peak: f32) -> u32 {
    (0..=62u32).rev().find(|&i| scalefactor(i) >= peak).unwrap_or(0)
}

/// The signed code for `x` (already divided by its scale factor) in a quantizer with `width` bits and `levels` values.
fn quantize(x: f32, c: f32, d: f32, width: u32, levels: u32) -> u32 {
    let half = 1i32 << (width - 1);
    let signed = ((x / c - d) * half as f32).round() as i32;
    let signed = signed.clamp(-half, -half + levels as i32 - 1);
    ((signed as u32) & ((1u32 << width) - 1)) ^ half as u32
}

pub struct Mp12Encoder {
    layer: u8,
    channels: usize,
    rate: u32,
    rate_idx: usize,
    bitrate: u32,
    br_idx: usize,
    x: Vec<[f32; 512]>,
    pending: Vec<Vec<f32>>,
    rest: u32,
    out: Vec<u8>,
}

impl Mp12Encoder {
    /// `layer` is 1 or 2; the bitrate snaps to the nearest one the layer and channel count allow.
    pub fn new(layer: u8, bitrate_kbps: u32, channels: usize, sample_rate: u32) -> Result<Mp12Encoder, &'static str> {
        if channels == 0 || channels > 2 {
            return Err("mp1/mp2: one or two channels");
        }
        let rate_idx =
            RATES.iter().position(|&r| r == sample_rate).ok_or("mp1/mp2: rate must be 32000, 44100 or 48000")?;
        let table: &[u32] = if layer == 1 { &KBPS_1 } else { &KBPS_2 };
        // Layer II forbids some stereo and mono rates.
        let allowed = |k: u32| layer == 1 || if channels == 1 { k <= 192 } else { k >= 64 };
        let br_idx = (0..table.len())
            .filter(|&i| allowed(table[i]))
            .min_by_key(|&i| table[i].abs_diff(bitrate_kbps))
            .ok_or("mp1/mp2: no such bitrate")?;
        Ok(Mp12Encoder {
            layer,
            channels,
            rate: sample_rate,
            rate_idx,
            bitrate: table[br_idx] * 1000,
            br_idx,
            x: vec![[0.0; 512]; channels],
            pending: vec![Vec::new(); channels],
            rest: 0,
            out: Vec::new(),
        })
    }

    fn frame_samples(&self) -> usize {
        if self.layer == 1 { 384 } else { 1152 }
    }

    pub fn push_pcm(&mut self, interleaved: &[f32]) {
        for part in interleaved.chunks(self.frame_samples() * self.channels) {
            for frame in part.chunks_exact(self.channels) {
                for (c, s) in frame.iter().enumerate() {
                    self.pending[c].push(s.clamp(-1.0, 1.0));
                }
            }
            while self.pending[0].len() >= self.frame_samples() {
                self.frame();
            }
        }
    }

    pub fn finish(mut self) -> Vec<u8> {
        let n = self.frame_samples();
        let left = self.pending[0].len();
        // Whole frames of silence push the filter bank's delay out as well.
        let pad = if left == 0 { 0 } else { n - left } + n;
        for p in &mut self.pending {
            p.resize(p.len() + pad, 0.0);
        }
        while self.pending[0].len() >= n {
            self.frame();
        }
        self.out
    }

    fn frame(&mut self) {
        let n = self.frame_samples();
        let slots = n / 32;
        let mut sb = vec![vec![[0f32; 32]; slots]; self.channels];
        for c in 0..self.channels {
            let block: Vec<f32> = self.pending[c].drain(..n).collect();
            for (s, row) in sb[c].iter_mut().enumerate() {
                *row = analyze(&mut self.x[c], &block[s * 32..s * 32 + 32]);
            }
        }
        // Slot size is 4 bytes in layer I and 1 byte in layer II; the padding slot keeps the average rate exact.
        let (unit, slots_per_frame) = if self.layer == 1 { (4usize, 12u32) } else { (1, 144) };
        let exact = slots_per_frame * self.bitrate;
        self.rest += exact % self.rate;
        let pad = if self.rest >= self.rate {
            self.rest -= self.rate;
            1
        } else {
            0
        };
        let bytes = (exact / self.rate + pad) as usize * unit;
        let mut w = Bits::default();
        let layer_bits = if self.layer == 1 { 3 } else { 2 };
        w.put(0xfff, 12);
        w.put(1, 1);
        w.put(layer_bits, 2);
        w.put(1, 1);
        w.put(self.br_idx as u32 + 1, 4);
        w.put(self.rate_idx as u32, 2);
        w.put(pad, 1);
        w.put(0, 1);
        w.put(if self.channels == 1 { 3 } else { 0 }, 2);
        w.put(0, 6);
        if self.layer == 1 {
            self.layer1(&sb, &mut w, bytes * 8);
        } else {
            self.layer2(&sb, &mut w, bytes * 8);
        }
        while w.len() < bytes * 8 {
            w.put(0, 1);
        }
        self.out.extend_from_slice(&w.out);
    }

    fn layer1(&self, sb: &[Vec<[f32; 32]>], w: &mut Bits, budget: usize) {
        let nch = self.channels;
        let mut sf = vec![[0u32; 32]; nch];
        let mut energy = vec![[0f64; 32]; nch];
        for c in 0..nch {
            for k in 0..32 {
                let peak = sb[c].iter().map(|r| r[k].abs()).fold(0.0, f32::max);
                sf[c][k] = scale_index(peak);
                energy[c][k] = sb[c].iter().map(|r| f64::from(r[k]).powi(2)).sum();
            }
        }
        // Allocation code a means a + 1 bits per sample.
        let step = |a: u32| {
            let b = a + 1;
            f64::from(((1u64 << b) as f32 / ((1u64 << b) - 1) as f32) / (1u64 << (b - 1)) as f32)
        };
        let noise = |c: usize, k: usize, a: u32| {
            if a == 0 {
                return energy[c][k];
            }
            let f = f64::from(scalefactor(sf[c][k]));
            energy[c][k].min(12.0 * f * f * step(a).powi(2) / 12.0)
        };
        let mut alloc = vec![[0u32; 32]; nch];
        let mut left = budget as i64 - 32 - 4 * 32 * nch as i64;
        loop {
            let mut best: Option<(f64, usize, usize, i64)> = None;
            for c in 0..nch {
                for k in 0..32 {
                    let a = alloc[c][k];
                    if a >= 14 {
                        continue;
                    }
                    let cost = if a == 0 { 12 * 2 + 6 } else { 12 };
                    if cost as i64 > left {
                        continue;
                    }
                    let gain = noise(c, k, a) - noise(c, k, a + 1);
                    if gain > 1e-10 && best.is_none_or(|b| gain / cost as f64 > b.0) {
                        best = Some((gain / cost as f64, c, k, cost as i64));
                    }
                }
            }
            let Some((_, c, k, cost)) = best else { break };
            alloc[c][k] += 1;
            left -= cost;
        }
        for k in 0..32 {
            for a in alloc.iter().take(nch) {
                w.put(a[k], 4);
            }
        }
        for k in 0..32 {
            for c in 0..nch {
                if alloc[c][k] != 0 {
                    w.put(sf[c][k], 6);
                }
            }
        }
        for t in 0..12 {
            for k in 0..32 {
                for c in 0..nch {
                    let a = alloc[c][k];
                    if a == 0 {
                        continue;
                    }
                    let b = a + 1;
                    let cc = (1u64 << b) as f32 / ((1u64 << b) - 1) as f32;
                    let d = 1.0 / (1u64 << (b - 1)) as f32;
                    let x = sb[c][t][k] / scalefactor(sf[c][k]);
                    w.put(quantize(x, cc, d, b, (1 << b) - 1), b);
                }
            }
        }
    }

    fn layer2(&self, sb: &[Vec<[f32; 32]>], w: &mut Bits, budget: usize) {
        let nch = self.channels;
        let per_channel = self.bitrate / nch as u32;
        let table = if per_channel <= 48_000 {
            if self.rate == 32_000 { 3 } else { 2 }
        } else if per_channel <= 80_000 {
            0
        } else {
            (self.rate != 48_000) as usize
        };
        let (limit, bands) = SBI[table];
        let mut idx = vec![[[0u32; 32]; 3]; nch];
        let mut energy = vec![[0f64; 32]; nch];
        let mut mean_sq = vec![[0f64; 32]; nch];
        for c in 0..nch {
            for k in 0..limit {
                for p in 0..3 {
                    let part = &sb[c][p * 12..p * 12 + 12];
                    idx[c][p][k] = scale_index(part.iter().map(|r| r[k].abs()).fold(0.0, f32::max));
                    mean_sq[c][k] += f64::from(scalefactor(idx[c][p][k])).powi(2) / 3.0;
                }
                energy[c][k] = sb[c].iter().map(|r| f64::from(r[k]).powi(2)).sum();
            }
        }
        // 0: three factors, 1: first two equal, 2: all equal, 3: last two equal.
        let pattern = |i: [u32; 3]| match (i[0] == i[1], i[1] == i[2]) {
            (true, true) => 2usize,
            (true, false) => 1,
            (false, true) => 3,
            _ => 0,
        };
        let sf_bits = [18i64, 12, 6, 12];
        let class_of = |k: usize, code: u32| QUANT[SBQ[bands[k] as usize].1[code as usize] as usize];
        let width_of = |q: (f32, f32, bool, u32, u32)| if q.2 { q.4.next_power_of_two().trailing_zeros() } else { q.3 };
        let sample_bits = |k: usize, code: u32| -> i64 {
            if code == 0 {
                return 0;
            }
            let q = class_of(k, code);
            12 * if q.2 { q.3 as i64 } else { 3 * q.3 as i64 }
        };
        let noise = |c: usize, k: usize, code: u32| {
            if code == 0 {
                return energy[c][k];
            }
            let q = class_of(k, code);
            let step = f64::from(q.0) / f64::from(1u32 << (width_of(q) - 1));
            energy[c][k].min(36.0 * mean_sq[c][k] * step * step / 12.0)
        };
        let mut alloc = vec![[0u32; 32]; nch];
        let mut left = budget as i64 - 32;
        for k in 0..limit {
            left -= nch as i64 * i64::from(SBQ[bands[k] as usize].0);
        }
        loop {
            let mut best: Option<(f64, usize, usize, i64)> = None;
            for c in 0..nch {
                for k in 0..limit {
                    let nbal = SBQ[bands[k] as usize].0;
                    let code = alloc[c][k];
                    if code + 1 >= 1 << nbal {
                        continue;
                    }
                    let side =
                        if code == 0 { 2 + sf_bits[pattern([idx[c][0][k], idx[c][1][k], idx[c][2][k]])] } else { 0 };
                    let cost = sample_bits(k, code + 1) - sample_bits(k, code) + side;
                    if cost > left {
                        continue;
                    }
                    let gain = noise(c, k, code) - noise(c, k, code + 1);
                    if gain > 1e-10 && best.is_none_or(|b| gain / cost as f64 > b.0) {
                        best = Some((gain / cost as f64, c, k, cost));
                    }
                }
            }
            let Some((_, c, k, cost)) = best else { break };
            alloc[c][k] += 1;
            left -= cost;
        }
        for k in 0..limit {
            for a in alloc.iter().take(nch) {
                w.put(a[k], SBQ[bands[k] as usize].0);
            }
        }
        let pat: Vec<[usize; 32]> = (0..nch)
            .map(|c| {
                std::array::from_fn(|k| if k < limit { pattern([idx[c][0][k], idx[c][1][k], idx[c][2][k]]) } else { 0 })
            })
            .collect();
        for k in 0..limit {
            for c in 0..nch {
                if alloc[c][k] != 0 {
                    w.put(pat[c][k] as u32, 2);
                }
            }
        }
        for k in 0..limit {
            for c in 0..nch {
                if alloc[c][k] == 0 {
                    continue;
                }
                let i = [idx[c][0][k], idx[c][1][k], idx[c][2][k]];
                match pat[c][k] {
                    0 => i.iter().for_each(|&v| w.put(v, 6)),
                    1 => [i[0], i[2]].iter().for_each(|&v| w.put(v, 6)),
                    2 => w.put(i[0], 6),
                    _ => [i[0], i[1]].iter().for_each(|&v| w.put(v, 6)),
                }
            }
        }
        for gr in 0..12 {
            for k in 0..limit {
                for c in 0..nch {
                    let code = alloc[c][k];
                    if code == 0 {
                        continue;
                    }
                    let q = class_of(k, code);
                    let width = width_of(q);
                    let f = scalefactor(idx[c][gr / 4][k]);
                    let raw: [u32; 3] =
                        std::array::from_fn(|j| quantize(sb[c][gr * 3 + j][k] / f, q.0, q.1, width, q.4));
                    if q.2 {
                        w.put(raw[0] + raw[1] * q.4 + raw[2] * q.4 * q.4, q.3);
                    } else {
                        raw.iter().for_each(|&r| w.put(r, q.3));
                    }
                }
            }
        }
    }
}
