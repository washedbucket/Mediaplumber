//! Frequency band tables for one header and sampling rate: master table (linear or warped), high and low resolution tables, noise bands, the patches that copy low bands onto the high ones, and the limiter bands. Start and stop offsets per rate are the standard's.

use super::bits::{Error, Result};
use super::header::SbrHeader;

const OFFSETS: [[i32; 16]; 6] = [
    [-8, -7, -6, -5, -4, -3, -2, -1, 0, 1, 2, 3, 4, 5, 6, 7],
    [-5, -4, -3, -2, -1, 0, 1, 2, 3, 4, 5, 6, 7, 9, 11, 13],
    [-5, -3, -2, -1, 0, 1, 2, 3, 4, 5, 6, 7, 9, 11, 13, 16],
    [-6, -4, -2, -1, 0, 1, 2, 3, 4, 5, 6, 7, 9, 11, 13, 16],
    [-4, -2, -1, 0, 1, 2, 3, 4, 5, 6, 7, 9, 11, 13, 16, 20],
    [-2, -1, 0, 1, 2, 3, 4, 5, 6, 7, 9, 11, 13, 16, 20, 24],
];

#[derive(Debug, Clone)]
pub(crate) struct Bands {
    pub kx: usize,
    pub m: usize,
    pub high: Vec<usize>,
    pub low: Vec<usize>,
    pub noise: Vec<usize>,
    pub limiter: Vec<usize>,
    pub patch_sources: Vec<usize>,
    pub patch_targets: Vec<usize>,
    #[allow(dead_code)]
    pub k0: usize,
}

impl Bands {
    pub(crate) fn n_high(&self) -> usize {
        self.high.len() - 1
    }

    pub(crate) fn n_low(&self) -> usize {
        self.low.len() - 1
    }

    pub(crate) fn n_noise(&self) -> usize {
        self.noise.len() - 1
    }

    pub(crate) fn resolution(&self, high: bool) -> &[usize] {
        if high { &self.high } else { &self.low }
    }
}

fn geometric(start: i64, stop: i64, count: usize) -> Vec<i64> {
    let base = (stop as f64 / start as f64).powf(1.0 / count as f64);
    let mut product = start as f64;
    let mut previous = start;
    let mut out = Vec::with_capacity(count);
    for _ in 0..count.saturating_sub(1) {
        product *= base;
        let present = product.round_ties_even() as i64;
        out.push(present - previous);
        previous = present;
    }
    out.push(stop - previous);
    out
}

fn rounded(v: f64) -> i64 {
    v.round_ties_even() as i64
}

pub(crate) fn build(h: &SbrHeader, fs: u32) -> Result<Bands> {
    let class = match fs {
        0..=16000 => 0,
        16001..=22050 => 1,
        22051..=24000 => 2,
        24001..=32000 => 3,
        32001..=48000 => 4,
        _ => 5,
    };
    let fs = i64::from(fs);
    let (start_ref, stop_ref) = if fs < 32000 {
        (3000, 6000)
    } else if fs < 64000 {
        (4000, 8000)
    } else {
        (5000, 10000)
    };
    let start_min = ((start_ref << 7) + (fs >> 1)) / fs;
    let stop_min = ((stop_ref << 7) + (fs >> 1)) / fs;
    let k0 = start_min + i64::from(OFFSETS[class][usize::from(h.start_freq)]);
    let k2 = match h.stop_freq {
        15 => (3 * k0).min(64),
        14 => (2 * k0).min(64),
        n => {
            let mut steps = geometric(stop_min, 64, 13);
            steps.sort_unstable();
            (stop_min + steps[..usize::from(n)].iter().sum::<i64>()).min(64)
        }
    };
    if k0 < 0 || k2 <= k0 || k2 - k0 > 48 {
        return Err(Error::Invalid("band range"));
    }
    let mut master: Vec<i64> = vec![k0];
    if h.freq_scale == 0 {
        let dk: i64 = if h.alter_scale { 2 } else { 1 };
        let count = (2 * ((k2 - k0) / (2 * dk))) as usize;
        let mut steps = vec![dk; count];
        let mut diff = k2 - (k0 + count as i64 * dk);
        let mut i = 0;
        while diff < 0 && i < count {
            steps[i] -= 1;
            diff += 1;
            i += 1;
        }
        let mut i = count;
        while diff > 0 && i > 0 {
            i -= 1;
            steps[i] += 1;
            diff -= 1;
        }
        for s in steps {
            let last = *master.last().unwrap();
            master.push(last + s);
        }
    } else {
        let per_octave = [12.0, 10.0, 8.0][usize::from(h.freq_scale - 1)];
        let warp = if h.alter_scale { 1.3 } else { 1.0 };
        let two = k2 as f64 / k0 as f64 > 2.2449;
        let k1 = if two { 2 * k0 } else { k2 };
        let count0 = (2 * rounded(per_octave * (k1 as f64 / k0 as f64).log2() / 2.0)) as usize;
        let mut first = geometric(k0, k1, count0.max(1));
        first.sort_unstable();
        for s in &first {
            let last = *master.last().unwrap();
            master.push(last + s);
        }
        if two {
            let count1 = (2 * rounded(per_octave * (k2 as f64 / k1 as f64).log2() / (2.0 * warp))) as usize;
            let mut second = geometric(k1, k2, count1.max(1));
            second.sort_unstable();
            let last0 = *first.last().unwrap();
            if second[0] < last0 {
                let change = last0 - second[0];
                second[0] += change;
                let n = second.len();
                second[n - 1] -= change;
            }
            for s in &second {
                let last = *master.last().unwrap();
                master.push(last + s);
            }
        }
    }
    let n_master = master.len() - 1;
    let xover = usize::from(h.xover_band);
    if xover > n_master || n_master == 0 {
        return Err(Error::Invalid("crossover band"));
    }
    let high: Vec<usize> = master[xover..].iter().map(|&v| v as usize).collect();
    let n_high = high.len() - 1;
    let kx = high[0];
    let m = high[n_high] - kx;
    if kx + m > 64 || m == 0 {
        return Err(Error::Invalid("high band count"));
    }
    let n_low = n_high - n_high / 2;
    let odd = n_high & 1;
    let mut low = vec![high[0]];
    for i in 1..=n_low {
        low.push(high[2 * i - odd]);
    }
    let n_noise = if h.noise_bands == 0 {
        1
    } else {
        (rounded(f64::from(h.noise_bands) * ((kx + m) as f64 / kx as f64).log2()).max(1)) as usize
    };
    let mut noise = vec![low[0]];
    let mut k = 0usize;
    for i in 1..=n_noise {
        k += (n_low - k) / (n_noise + 1 - i);
        noise.push(low[k]);
    }
    let mut sources = Vec::new();
    let goal = ((1000i64 << 11) + (fs >> 1)) / fs;
    let (kx_i, m_i, k0_i) = (kx as i64, m as i64, k0);
    let master_len = n_master;
    let mut k =
        if goal < kx_i + m_i { master.iter().position(|&v| v >= goal).unwrap_or(master_len) } else { master_len };
    let mut msb = k0_i;
    let mut usb = kx_i;
    let mut guard = 0;
    loop {
        let mut i = k;
        let mut sb;
        let mut odd_bit;
        loop {
            sb = master[i];
            odd_bit = (sb + k0_i) & 1;
            if !(i > 0 && sb > k0_i - 1 + msb - odd_bit) {
                break;
            }
            i -= 1;
        }
        let count = (sb - usb).max(0);
        let start = k0_i - odd_bit - count;
        if count > 0 {
            sources.push((start, count));
            usb = sb;
            msb = sb;
        } else {
            msb = kx_i;
        }
        if master[k] - sb < 3 {
            k = master_len;
        }
        guard += 1;
        if sb == kx_i + m_i || guard > 16 {
            break;
        }
    }
    if sources.len() > 1 && sources.last().unwrap().1 < 3 {
        sources.pop();
    }
    if sources.is_empty() || sources.len() > 5 {
        return Err(Error::Invalid("patches"));
    }
    let mut target = kx as i64;
    let mut patch_sources = Vec::new();
    let mut patch_targets = Vec::new();
    for &(start, count) in &sources {
        for j in 0..count {
            patch_sources.push((start + j) as usize);
            patch_targets.push((target + j) as usize);
        }
        target += count;
    }
    let mut borders = vec![kx];
    let mut t = kx;
    for &(_, count) in &sources {
        t += count as usize;
        borders.push(t);
    }
    let limiter = if h.limiter_bands == 0 {
        vec![low[0], low[n_low]]
    } else {
        let per_octave = [1.2f64, 2.0, 3.0][usize::from(h.limiter_bands - 1)];
        let mut table: Vec<usize> = low.clone();
        table.extend_from_slice(&borders[1..borders.len() - 1]);
        table.sort_unstable();
        let is_border = |v: usize| borders.contains(&v);
        let mut out = vec![table[0]];
        for &v in &table[1..] {
            let last = *out.last().unwrap();
            if v == last {
                continue;
            }
            let octaves = (v as f64 / last as f64).log2();
            if octaves * per_octave >= 1.0 {
                out.push(v);
            } else if is_border(v) {
                if is_border(last) {
                    out.push(v);
                } else {
                    *out.last_mut().unwrap() = v;
                }
            }
        }
        out
    };
    Ok(Bands { kx, m, high, low, noise, limiter, patch_sources, patch_targets, k0: k0 as usize })
}
