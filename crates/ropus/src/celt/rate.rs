//! Bit allocation: pulse caches, bits to pulses and back, band caps, and the allocation search with band skipping, intensity and dual stereo signalling.

use super::tables::*;
use crate::rc::Coder;

pub(crate) const BITRES: i32 = 3;
const ALLOC_STEPS: usize = 6;
const FINE_OFFSET: i32 = 21;
pub(crate) const MAX_FINE_BITS: i32 = 8;

pub(crate) fn cache(lm: i32, band: usize) -> &'static [u8] {
    let at = CACHE_INDEX50[((lm + 1) as usize) * NB_EBANDS + band];
    &CACHE_BITS50[at as usize..]
}

pub(crate) fn get_pulses(i: i32) -> i32 {
    if i < 8 { i } else { (8 + (i & 7)) << ((i >> 3) - 1) }
}

pub(crate) fn bits_to_pulses(band: usize, lm: i32, bits: i32) -> i32 {
    let c = cache(lm, band);
    let mut lo = 0usize;
    let mut hi = usize::from(c[0]);
    let bits = bits - 1;
    for _ in 0..6 {
        let mid = (lo + hi + 1) >> 1;
        if i32::from(c[mid]) >= bits {
            hi = mid;
        } else {
            lo = mid;
        }
    }
    let low = if lo == 0 { -1 } else { i32::from(c[lo]) };
    if bits - low <= i32::from(c[hi]) - bits { lo as i32 } else { hi as i32 }
}

pub(crate) fn pulses_to_bits(band: usize, lm: i32, pulses: i32) -> i32 {
    if pulses == 0 { 0 } else { i32::from(cache(lm, band)[pulses as usize]) + 1 }
}

pub(crate) fn init_caps(lm: i32, channels: usize) -> [i32; NB_EBANDS] {
    let mut cap = [0; NB_EBANDS];
    for i in 0..NB_EBANDS {
        let n = i32::from(EBAND5MS[i + 1] - EBAND5MS[i]) << lm;
        let base = i32::from(CACHE_CAPS50[NB_EBANDS * (2 * lm as usize + channels - 1) + i]);
        cap[i] = ((base + 64) * channels as i32 * n) >> 2;
    }
    cap
}

pub(crate) struct Allocation {
    pub intensity: usize,
    pub dual_stereo: bool,
    pub balance: i32,
    pub coded_bands: usize,
    pub pulses: [i32; NB_EBANDS],
    pub fine: [i32; NB_EBANDS],
    pub priority: [i32; NB_EBANDS],
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn compute_allocation(
    start: usize,
    end: usize,
    offsets: &[i32; NB_EBANDS],
    cap: &[i32; NB_EBANDS],
    trim: i32,
    mut total: i32,
    channels: usize,
    lm: i32,
    rc: &mut Coder,
) -> Allocation {
    let c = channels as i32;
    total = total.max(0);
    let mut skip_start = start;
    let skip_rsv = if total >= 1 << BITRES { 1 << BITRES } else { 0 };
    total -= skip_rsv;
    let mut intensity_rsv = 0;
    let mut dual_rsv = 0;
    if channels == 2 {
        intensity_rsv = i32::from(LOG2_FRAC_TABLE[end - start]);
        if intensity_rsv > total {
            intensity_rsv = 0;
        } else {
            total -= intensity_rsv;
            dual_rsv = if total >= 1 << BITRES { 1 << BITRES } else { 0 };
            total -= dual_rsv;
        }
    }
    let eb = |j: usize| i32::from(EBAND5MS[j]);
    let mut thresh = [0i32; NB_EBANDS];
    let mut trim_offset = [0i32; NB_EBANDS];
    for j in start..end {
        let w = eb(j + 1) - eb(j);
        thresh[j] = (c << BITRES).max(((3 * w) << lm << BITRES) >> 4);
        trim_offset[j] = (c * w * (trim - 5 - lm) * (end - j - 1) as i32 * (1 << (lm + BITRES))) >> 6;
        if w << lm == 1 {
            trim_offset[j] -= c << BITRES;
        }
    }
    let vector = |idx: usize, j: usize| i32::from(BAND_ALLOCATION[idx * NB_EBANDS + j]);
    let mut lo = 1i32;
    let mut hi = BITALLOC_SIZE as i32 - 1;
    loop {
        let mid = (lo + hi) >> 1;
        let mut psum = 0;
        let mut done = false;
        for j in (start..end).rev() {
            let n = eb(j + 1) - eb(j);
            let mut bitsj = (c * n * vector(mid as usize, j)) << lm >> 2;
            if bitsj > 0 {
                bitsj = (bitsj + trim_offset[j]).max(0);
            }
            bitsj += offsets[j];
            if bitsj >= thresh[j] || done {
                done = true;
                psum += bitsj.min(cap[j]);
            } else if bitsj >= c << BITRES {
                psum += c << BITRES;
            }
        }
        if psum > total {
            hi = mid - 1;
        } else {
            lo = mid + 1;
        }
        if lo > hi {
            break;
        }
    }
    let hi = lo;
    let lo = lo - 1;
    let mut bits1 = [0i32; NB_EBANDS];
    let mut bits2 = [0i32; NB_EBANDS];
    for j in start..end {
        let n = eb(j + 1) - eb(j);
        let mut b1 = (c * n * vector(lo as usize, j)) << lm >> 2;
        let mut b2 = if hi >= BITALLOC_SIZE as i32 { cap[j] } else { (c * n * vector(hi as usize, j)) << lm >> 2 };
        if b1 > 0 {
            b1 = (b1 + trim_offset[j]).max(0);
        }
        if b2 > 0 {
            b2 = (b2 + trim_offset[j]).max(0);
        }
        if lo > 0 {
            b1 += offsets[j];
        }
        b2 += offsets[j];
        if offsets[j] > 0 {
            skip_start = j;
        }
        b2 = (b2 - b1).max(0);
        bits1[j] = b1;
        bits2[j] = b2;
    }
    interpolate(
        start,
        end,
        skip_start,
        &bits1,
        &bits2,
        &thresh,
        cap,
        total,
        skip_rsv,
        intensity_rsv,
        dual_rsv,
        c,
        lm,
        rc,
    )
}

#[allow(clippy::too_many_arguments)]
fn interpolate(
    start: usize,
    end: usize,
    skip_start: usize,
    bits1: &[i32; NB_EBANDS],
    bits2: &[i32; NB_EBANDS],
    thresh: &[i32; NB_EBANDS],
    cap: &[i32; NB_EBANDS],
    mut total: i32,
    skip_rsv: i32,
    mut intensity_rsv: i32,
    mut dual_rsv: i32,
    c: i32,
    lm: i32,
    rc: &mut Coder,
) -> Allocation {
    let eb = |j: usize| i32::from(EBAND5MS[j]);
    let stereo = c > 1;
    let alloc_floor = c << BITRES;
    let log_m = lm << BITRES;
    let mut lo = 0i32;
    let mut hi = 1i32 << ALLOC_STEPS;
    for _ in 0..ALLOC_STEPS {
        let mid = (lo + hi) >> 1;
        let mut psum = 0;
        let mut done = false;
        for j in (start..end).rev() {
            let tmp = bits1[j] + ((mid * bits2[j]) >> ALLOC_STEPS);
            if tmp >= thresh[j] || done {
                done = true;
                psum += tmp.min(cap[j]);
            } else if tmp >= alloc_floor {
                psum += alloc_floor;
            }
        }
        if psum > total {
            hi = mid;
        } else {
            lo = mid;
        }
    }
    let mut bits = [0i32; NB_EBANDS];
    let mut psum = 0;
    let mut done = false;
    for j in (start..end).rev() {
        let mut tmp = bits1[j] + ((lo * bits2[j]) >> ALLOC_STEPS);
        if tmp < thresh[j] && !done {
            tmp = if tmp >= alloc_floor { alloc_floor } else { 0 };
        } else {
            done = true;
        }
        tmp = tmp.min(cap[j]);
        bits[j] = tmp;
        psum += tmp;
    }
    let mut coded = end;
    loop {
        let j = coded - 1;
        if j <= skip_start {
            total += skip_rsv;
            break;
        }
        let left = total - psum;
        let span = eb(coded) - eb(start);
        let percoeff = left / span;
        let left = left - span * percoeff;
        let rem = (left - (eb(j) - eb(start))).max(0);
        let width = eb(coded) - eb(j);
        let mut band_bits = bits[j] + percoeff * width + rem;
        if band_bits >= thresh[j].max(alloc_floor + (1 << BITRES)) {
            let keep = match rc {
                Coder::Dec(dec) => dec.bit_logp(1),
                Coder::Enc(enc) => {
                    enc.bit_logp(true, 1);
                    true
                }
            };
            if keep {
                break;
            }
            psum += 1 << BITRES;
            band_bits -= 1 << BITRES;
        }
        psum -= bits[j] + intensity_rsv;
        if intensity_rsv > 0 {
            intensity_rsv = i32::from(LOG2_FRAC_TABLE[j - start]);
        }
        psum += intensity_rsv;
        if band_bits >= alloc_floor {
            psum += alloc_floor;
            bits[j] = alloc_floor;
        } else {
            bits[j] = 0;
        }
        coded -= 1;
    }
    let intensity = if intensity_rsv > 0 {
        match rc {
            Coder::Dec(dec) => start + dec.uint((coded + 1 - start) as u32) as usize,
            Coder::Enc(enc) => {
                enc.uint((coded - start) as u32, (coded + 1 - start) as u32);
                coded
            }
        }
    } else {
        0
    };
    if intensity <= start {
        total += dual_rsv;
        dual_rsv = 0;
    }
    let dual_stereo = if dual_rsv > 0 {
        match rc {
            Coder::Dec(dec) => dec.bit_logp(1),
            Coder::Enc(enc) => {
                enc.bit_logp(true, 1);
                true
            }
        }
    } else {
        false
    };
    let span = eb(coded) - eb(start);
    let left = total - psum;
    let percoeff = left / span;
    let mut left = left - span * percoeff;
    #[allow(clippy::needless_range_loop)]
    for j in start..coded {
        bits[j] += percoeff * (eb(j + 1) - eb(j));
    }
    #[allow(clippy::needless_range_loop)]
    for j in start..coded {
        let tmp = left.min(eb(j + 1) - eb(j));
        bits[j] += tmp;
        left -= tmp;
    }
    let mut fine = [0i32; NB_EBANDS];
    let mut priority = [0i32; NB_EBANDS];
    let mut balance = 0;
    for j in start..coded {
        let n0 = eb(j + 1) - eb(j);
        let n = n0 << lm;
        let bit = bits[j] + balance;
        let mut excess;
        if n > 1 {
            excess = (bit - cap[j]).max(0);
            bits[j] = bit - excess;
            let den = c * n + if c == 2 && n > 2 && !dual_stereo && j < intensity { 1 } else { 0 };
            let nc_log_n = den * (i32::from(LOG_N400[j]) + log_m);
            let mut offset = (nc_log_n >> 1) - den * FINE_OFFSET;
            if n == 2 {
                offset += den << BITRES >> 2;
            }
            if bits[j] + offset < (den * 2) << BITRES {
                offset += nc_log_n >> 2;
            } else if bits[j] + offset < (den * 3) << BITRES {
                offset += nc_log_n >> 3;
            }
            fine[j] = (bits[j] + offset + (den << (BITRES - 1))).max(0);
            fine[j] = (fine[j] / den) >> BITRES;
            if c * fine[j] > bits[j] >> BITRES {
                fine[j] = bits[j] >> (stereo as i32) >> BITRES;
            }
            fine[j] = fine[j].min(MAX_FINE_BITS);
            priority[j] = i32::from(fine[j] * (den << BITRES) >= bits[j] + offset);
            bits[j] -= (c * fine[j]) << BITRES;
        } else {
            excess = (bit - (c << BITRES)).max(0);
            bits[j] = bit - excess;
            fine[j] = 0;
            priority[j] = 1;
        }
        if excess > 0 {
            let extra_fine = (excess >> (stereo as i32 + BITRES)).min(MAX_FINE_BITS - fine[j]);
            fine[j] += extra_fine;
            let extra_bits = (extra_fine * c) << BITRES;
            priority[j] = i32::from(extra_bits >= excess - balance);
            excess -= extra_bits;
        }
        balance = excess;
    }
    for j in coded..end {
        fine[j] = bits[j] >> (stereo as i32) >> BITRES;
        bits[j] = 0;
        priority[j] = i32::from(fine[j] < 1);
    }
    Allocation { intensity, dual_stereo, balance, coded_bands: coded, pulses: bits, fine, priority }
}
