//! SBR band tables for the encoder: first and last band, the master table (linear or warped), and the high, low and noise tables.

#![allow(dead_code)]

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct BandError;
type Result<T> = core::result::Result<T, BandError>;

const OFFSETS: [[i32; 16]; 6] = [
    [-8, -7, -6, -5, -4, -3, -2, -1, 0, 1, 2, 3, 4, 5, 6, 7],
    [-5, -4, -3, -2, -1, 0, 1, 2, 3, 4, 5, 6, 7, 9, 11, 13],
    [-5, -3, -2, -1, 0, 1, 2, 3, 4, 5, 6, 7, 9, 11, 13, 16],
    [-6, -4, -2, -1, 0, 1, 2, 3, 4, 5, 6, 7, 9, 11, 13, 16],
    [-4, -2, -1, 0, 1, 2, 3, 4, 5, 6, 7, 9, 11, 13, 16, 20],
    [-2, -1, 0, 1, 2, 3, 4, 5, 6, 7, 9, 11, 13, 16, 20, 24],
];

fn class(fs: u32) -> Result<usize> {
    match fs {
        16000 => Ok(0),
        22050 => Ok(1),
        24000 => Ok(2),
        32000 => Ok(3),
        44100 | 48000 | 64000 => Ok(4),
        88200 | 96000 | 128000 | 176400 | 192000 => Ok(5),
        _ => Err(BandError),
    }
}

fn reference(fs: u32, low: i64, mid: i64, high: i64) -> i32 {
    let hz = if fs < 32000 {
        low
    } else if fs < 64000 {
        mid
    } else {
        high
    };
    ((hz << 7) + i64::from(fs >> 1)) as i32 / fs as i32
}

fn rounded(value: f64) -> i32 {
    value.round_ties_even() as i32
}

fn geometric(start: i32, stop: i32, count: usize) -> Vec<i32> {
    let base = (f64::from(stop) / f64::from(start)).powf(1.0 / count as f64);
    let mut product = f64::from(start);
    let mut previous = start;
    let mut out = Vec::with_capacity(count);
    for _ in 0..count.saturating_sub(1) {
        product *= base;
        let present = rounded(product);
        out.push(present - previous);
        previous = present;
    }
    out.push(stop - previous);
    out
}

pub(crate) fn k0(fs_sbr: u32, bs_start_freq: u8) -> Result<i32> {
    let row = &OFFSETS[class(fs_sbr)?];
    Ok(reference(fs_sbr, 3000, 4000, 5000) + row[usize::from(bs_start_freq & 15)])
}

pub(crate) fn k2(fs_sbr: u32, bs_stop_freq: u8, k0_val: i32) -> Result<i32> {
    class(fs_sbr)?;
    let min = reference(fs_sbr, 6000, 8000, 10000);
    Ok(match bs_stop_freq {
        15 => (3 * k0_val).min(64),
        14 => (2 * k0_val).min(64),
        n => {
            let mut steps = geometric(min, 64, 13);
            steps.sort_unstable();
            (min + steps.iter().take(usize::from(n)).sum::<i32>()).min(64)
        }
    })
}

pub(crate) fn master_table(k0_val: i32, k2_val: i32, bs_freq_scale: u8, bs_alter_scale: bool) -> Result<Vec<i32>> {
    if k2_val <= k0_val || bs_freq_scale > 3 {
        return Err(BandError);
    }
    let mut master = vec![k0_val];
    if bs_freq_scale == 0 {
        let dk = if bs_alter_scale { 2 } else { 1 };
        let count = (2 * ((k2_val - k0_val) / (2 * dk))) as usize;
        let mut steps = vec![dk; count];
        let mut diff = k2_val - (k0_val + count as i32 * dk);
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
            master.push(master[master.len() - 1] + s);
        }
    } else {
        let per_octave = [12.0, 10.0, 8.0][usize::from(bs_freq_scale - 1)];
        let warp = if bs_alter_scale { 1.3 } else { 1.0 };
        let two = f64::from(k2_val) / f64::from(k0_val) > 2.2449;
        let k1 = if two { 2 * k0_val } else { k2_val };
        let count0 = (2 * rounded(per_octave * (f64::from(k1) / f64::from(k0_val)).log2() / 2.0)) as usize;
        let mut first = geometric(k0_val, k1, count0.max(1));
        first.sort_unstable();
        for s in &first {
            master.push(master[master.len() - 1] + s);
        }
        if two {
            let count1 = (2 * rounded(per_octave * (f64::from(k2_val) / f64::from(k1)).log2() / (2.0 * warp))) as usize;
            let mut second = geometric(k1, k2_val, count1.max(1));
            second.sort_unstable();
            let last = first[first.len() - 1];
            if second[0] < last {
                let change = last - second[0];
                second[0] += change;
                let n = second.len();
                second[n - 1] -= change;
            }
            for s in &second {
                master.push(master[master.len() - 1] + s);
            }
        }
    }
    Ok(master)
}

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub(crate) struct HiLoTables {
    pub f_table_high: Vec<i32>,
    pub f_table_low: Vec<i32>,
    pub f_table_noise: Vec<i32>,
    pub m: i32,
    pub k_x: i32,
}

impl HiLoTables {
    pub(crate) fn n_high(&self) -> usize {
        self.f_table_high.len() - 1
    }

    pub(crate) fn n_low(&self) -> usize {
        self.f_table_low.len() - 1
    }

    pub(crate) fn n_q(&self) -> usize {
        self.f_table_noise.len() - 1
    }

    pub(crate) fn derive(f_master: &[i32], bs_xover_band: u8, bs_noise_bands: u8) -> Result<Self> {
        if f_master.len() < 2 || bs_noise_bands > 3 {
            return Err(BandError);
        }
        let n_master = f_master.len() - 1;
        let xover = usize::from(bs_xover_band);
        if xover >= n_master {
            return Err(BandError);
        }
        let high: Vec<i32> = f_master[xover..].to_vec();
        let n_high = high.len() - 1;
        let k_x = high[0];
        let m = high[n_high] - k_x;
        let n_low = n_high - n_high / 2;
        let odd = n_high & 1;
        let mut low = vec![high[0]];
        for k in 1..=n_low {
            low.push(*high.get(2 * k - odd).ok_or(BandError)?);
        }
        let n_q = if bs_noise_bands == 0 {
            1
        } else {
            rounded(f64::from(bs_noise_bands) * (f64::from(low[n_low]) / f64::from(k_x)).log2()).max(1) as usize
        };
        let mut noise = vec![low[0]];
        let mut at = 0usize;
        for k in 1..=n_q {
            at += (n_low - at) / (n_q + 1 - k);
            noise.push(*low.get(at).ok_or(BandError)?);
        }
        Ok(Self { f_table_high: high, f_table_low: low, f_table_noise: noise, m, k_x })
    }
}
