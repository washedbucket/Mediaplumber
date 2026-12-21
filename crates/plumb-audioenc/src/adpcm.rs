//! ADPCM encoders that write WAV files: IMA ADPCM (format tag 0x11, 4 bits per sample, one predictor and step index
//! per channel and block) and Microsoft ADPCM (tag 0x02, 4 bits per sample, an adaptive step and one of seven fixed
//! two-tap predictors per block, picked by trying all seven). Both are the blocked layouts WAV players expect.
#![allow(clippy::needless_range_loop)]

use crate::core::{MediaError, Result};

const IMA_STEPS: [i32; 89] = [
    7, 8, 9, 10, 11, 12, 13, 14, 16, 17, 19, 21, 23, 25, 28, 31, 34, 37, 41, 45, 50, 55, 60, 66, 73, 80, 88, 97, 107,
    118, 130, 143, 157, 173, 190, 209, 230, 253, 279, 307, 337, 371, 408, 449, 494, 544, 598, 658, 724, 796, 876, 963,
    1060, 1166, 1282, 1411, 1552, 1707, 1878, 2066, 2272, 2499, 2749, 3024, 3327, 3660, 4026, 4428, 4871, 5358, 5894,
    6484, 7132, 7845, 8630, 9493, 10442, 11487, 12635, 13899, 15289, 16818, 18500, 20350, 22385, 24623, 27086, 29794,
    32767,
];
const IMA_INDEX: [i32; 8] = [-1, -1, -1, -1, 2, 4, 6, 8];
const MS_ADAPT: [i32; 16] = [230, 230, 230, 230, 307, 409, 512, 614, 768, 614, 512, 409, 307, 230, 230, 230];
const MS_COEF: [(i32, i32); 7] = [(256, 0), (512, -256), (0, 0), (192, 64), (240, 0), (460, -208), (392, -232)];

fn pcm16(samples: &[f32]) -> Vec<i32> {
    samples.iter().map(|s| (s.clamp(-1.0, 1.0) * 32767.0).round() as i32).collect()
}

/// One channel's samples, padded with its last value to a whole number of blocks.
fn channel(pcm: &[i32], channels: usize, c: usize, frames: usize) -> Vec<i32> {
    let mut v: Vec<i32> = pcm.iter().skip(c).step_by(channels).copied().collect();
    let last = v.last().copied().unwrap_or(0);
    v.resize(frames, last);
    v
}

#[allow(clippy::too_many_arguments)]
fn wav(
    tag: u16,
    channels: usize,
    rate: u32,
    align: usize,
    per_block: usize,
    extra: &[u8],
    total: usize,
    data: &[u8],
) -> Vec<u8> {
    let mut fmt = Vec::new();
    fmt.extend_from_slice(&tag.to_le_bytes());
    fmt.extend_from_slice(&(channels as u16).to_le_bytes());
    fmt.extend_from_slice(&rate.to_le_bytes());
    fmt.extend_from_slice(&((u64::from(rate) * align as u64 / per_block as u64) as u32).to_le_bytes());
    fmt.extend_from_slice(&(align as u16).to_le_bytes());
    fmt.extend_from_slice(&4u16.to_le_bytes());
    fmt.extend_from_slice(&(extra.len() as u16).to_le_bytes());
    fmt.extend_from_slice(extra);
    let chunk = |id: &[u8; 4], body: &[u8]| {
        let mut c = id.to_vec();
        c.extend_from_slice(&(body.len() as u32).to_le_bytes());
        c.extend_from_slice(body);
        if body.len() % 2 == 1 {
            c.push(0);
        }
        c
    };
    let mut body = b"WAVE".to_vec();
    body.extend(chunk(b"fmt ", &fmt));
    body.extend(chunk(b"fact", &(total as u32).to_le_bytes()));
    body.extend(chunk(b"data", data));
    let mut out = b"RIFF".to_vec();
    out.extend_from_slice(&(body.len() as u32).to_le_bytes());
    out.extend(body);
    out
}

fn check(channels: u32, max: u32) -> Result<usize> {
    if channels == 0 || channels > max {
        return Err(MediaError::Codec(format!("this ADPCM takes 1 to {max} channels")));
    }
    Ok(channels as usize)
}

/// One IMA step: the 4-bit code for `sample` and the predictor and index the decoder ends up with.
fn ima_step(sample: i32, p: i32, idx: i32) -> (u8, i32, i32) {
    let step = IMA_STEPS[idx as usize];
    let mut diff = sample - p;
    let mut nib = 0u8;
    if diff < 0 {
        nib = 8;
        diff = -diff;
    }
    let mut t = step;
    for bit in [4u8, 2, 1] {
        if diff >= t {
            nib |= bit;
            diff -= t;
        }
        t >>= 1;
    }
    let mut q = step >> 3;
    for (bit, shift) in [(1u8, 2), (2, 1), (4, 0)] {
        if nib & bit != 0 {
            q += step >> shift;
        }
    }
    let p = (if nib & 8 != 0 { p - q } else { p + q }).clamp(-32768, 32767);
    (nib, p, (idx + IMA_INDEX[(nib & 7) as usize]).clamp(0, 88))
}

pub fn encode_ima(samples: &[f32], rate: u32, channels: u32) -> Result<Vec<u8>> {
    let n = check(channels, 8)?;
    let pcm = pcm16(samples);
    let total = pcm.len() / n;
    let align = 1024 * n;
    let per_block = (align - 4 * n) * 2 / n + 1;
    let blocks = total.div_ceil(per_block).max(1);
    let chans: Vec<Vec<i32>> = (0..n).map(|c| channel(&pcm, n, c, blocks * per_block)).collect();
    let mut state = vec![(0i32, 0i32); n];
    let mut out = Vec::with_capacity(blocks * align);
    for b in 0..blocks {
        let at = b * per_block;
        for (c, s) in chans.iter().enumerate() {
            // The index carries over from the previous block; the predictor restarts at this block's first sample.
            state[c].0 = s[at];
            out.extend_from_slice(&(s[at] as i16).to_le_bytes());
            out.push(state[c].1 as u8);
            out.push(0);
        }
        let mut codes = vec![Vec::with_capacity(per_block - 1); n];
        for (c, s) in chans.iter().enumerate() {
            let (mut p, mut idx) = state[c];
            for &v in &s[at + 1..at + per_block] {
                let (nib, np, ni) = ima_step(v, p, idx);
                codes[c].push(nib);
                (p, idx) = (np, ni);
            }
            state[c] = (p, idx);
        }
        for group in 0..(per_block - 1) / 8 {
            for c in 0..n {
                for k in 0..4 {
                    let i = group * 8 + k * 2;
                    out.push(codes[c][i] | codes[c][i + 1] << 4);
                }
            }
        }
    }
    Ok(wav(0x11, n, rate, align, per_block, &(per_block as u16).to_le_bytes(), total, &out))
}

/// The nibbles for one channel's block, and how far the decoded samples are from the input.
fn ms_run(s: &[i32], pred: usize, delta0: i32) -> (Vec<u8>, i64) {
    let (c1, c2) = MS_COEF[pred];
    let (mut s2, mut s1, mut delta) = (s[0], s[1], delta0);
    let mut nibbles = Vec::with_capacity(s.len() - 2);
    let mut error = 0i64;
    for &v in &s[2..] {
        let p = (s1 * c1 + s2 * c2) >> 8;
        let q = ((v - p) as f32 / delta as f32).round().clamp(-8.0, 7.0) as i32;
        let nib = (q & 15) as u8;
        let r = (p + q * delta).clamp(-32768, 32767);
        error += i64::from((v - r).abs());
        s2 = s1;
        s1 = r;
        delta = ((MS_ADAPT[nib as usize] * delta) >> 8).max(16);
        nibbles.push(nib);
    }
    (nibbles, error)
}

pub fn encode_ms(samples: &[f32], rate: u32, channels: u32) -> Result<Vec<u8>> {
    let n = check(channels, 2)?;
    let pcm = pcm16(samples);
    let total = pcm.len() / n;
    let align = 1024 * n;
    let per_block = (align - 7 * n) * 2 / n + 2;
    let blocks = total.div_ceil(per_block).max(1);
    let chans: Vec<Vec<i32>> = (0..n).map(|c| channel(&pcm, n, c, blocks * per_block)).collect();
    let mut out = Vec::with_capacity(blocks * align);
    for b in 0..blocks {
        let at = b * per_block;
        let mut chosen = Vec::new();
        for s in &chans {
            let block = &s[at..at + per_block];
            let delta0 = 16.max((block[1] - block[0]).abs() / 4);
            let best = (0..7).map(|p| (p, ms_run(block, p, delta0))).min_by_key(|(_, (_, e))| *e).unwrap();
            chosen.push((best.0, delta0, best.1.0));
        }
        out.extend(chosen.iter().map(|c| c.0 as u8));
        out.extend(chosen.iter().flat_map(|c| (c.1 as i16).to_le_bytes()));
        out.extend(chans.iter().flat_map(|s| (s[at + 1] as i16).to_le_bytes()));
        out.extend(chans.iter().flat_map(|s| (s[at] as i16).to_le_bytes()));
        for i in 0..per_block - 2 {
            out.extend(chosen.iter().map(|c| c.2[i]));
        }
    }
    // Two nibbles share a byte: the first sample of the pair goes in the high half.
    let header = 7 * n;
    let mut packed = Vec::with_capacity(out.len() / 2 + header * blocks);
    for block in 0..blocks {
        let size = header + n * (per_block - 2);
        let raw = &out[block * size..(block + 1) * size];
        packed.extend_from_slice(&raw[..header]);
        packed.extend(raw[header..].chunks(2).map(|p| p[0] << 4 | p.get(1).copied().unwrap_or(0)));
    }
    let mut extra = (per_block as u16).to_le_bytes().to_vec();
    extra.extend_from_slice(&7u16.to_le_bytes());
    for (a, b) in MS_COEF {
        extra.extend_from_slice(&(a as i16).to_le_bytes());
        extra.extend_from_slice(&(b as i16).to_le_bytes());
    }
    Ok(wav(0x02, n, rate, align, per_block, &extra, total, &packed))
}
