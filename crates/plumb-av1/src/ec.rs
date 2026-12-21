//! The AV1 arithmetic coder, writing side: adaptive symbols (probabilities stored as 32768 minus the cumulative value,
//! with the adaptation count in the last slot), fixed-probability bits, literals and the final carry propagation.

const PROB_SHIFT: u32 = 6;
const MIN_PROB: u32 = 4;

pub struct Writer {
    pre: Vec<u16>,
    low: u32,
    range: u32,
    count: i32,
}

impl Writer {
    pub fn new() -> Self {
        Self { pre: Vec::new(), low: 0, range: 0x8000, count: -9 }
    }

    fn normalize(&mut self, mut low: u32, range: u32) {
        let shift = range.leading_zeros() as i32 - 16;
        let mut count = self.count;
        let mut ready = count + shift;
        if ready >= 0 {
            count += 16;
            let mut mask = (1u32 << count) - 1;
            if ready >= 8 {
                self.pre.push((low >> count) as u16);
                low &= mask;
                count -= 8;
                mask >>= 8;
            }
            self.pre.push((low >> count) as u16);
            ready = count + shift - 24;
            low &= mask;
        }
        self.low = low << shift;
        self.range = range << shift;
        self.count = ready;
    }

    fn put(&mut self, fl: u32, fh: u32, value: usize, n: usize) {
        let (mut low, mut range) = (self.low, self.range);
        let last = (n - 1) as u32;
        let s = value as u32;
        let v = (((range >> 8) * (fh >> PROB_SHIFT)) >> (7 - PROB_SHIFT)) + MIN_PROB * (last - s);
        if fl < 32768 {
            let u = (((range >> 8) * (fl >> PROB_SHIFT)) >> (7 - PROB_SHIFT)) + MIN_PROB * (last - s + 1);
            low += range - u;
            range = u - v;
        } else {
            range -= v;
        }
        self.normalize(low, range);
    }

    fn encode(&mut self, value: usize, cdf: &[u16]) {
        let n = cdf.len();
        let fl = if value > 0 { u32::from(cdf[value - 1]) } else { 32768 };
        let fh = if value + 1 < n { u32::from(cdf[value]) } else { 0 };
        self.put(fl, fh, value, n);
    }

    pub fn symbol<const N: usize>(&mut self, value: usize, cdf: &mut [u16; N]) {
        self.encode(value, &cdf[..]);
        let (probs, count) = cdf.split_at_mut(N - 1);
        adapt(probs, &mut count[0], value);
    }

    pub fn fixed_bool(&mut self, value: bool, inverse_cdf: u16) {
        self.encode(usize::from(value), &[inverse_cdf, 0]);
    }

    pub fn literal(&mut self, bits: u32, value: u32) {
        for i in (0..bits).rev() {
            self.fixed_bool((value >> i) & 1 != 0, 16384);
        }
    }

    pub fn finish(mut self) -> Vec<u8> {
        let mut count = self.count;
        let mut rest = 10 + count;
        let mut end = ((self.low + 0x3FFF) & !0x3FFF) | 0x4000;
        if rest > 0 {
            let mut mask = (1u32 << (count + 16)) - 1;
            loop {
                self.pre.push((end >> (count + 16)) as u16);
                end &= mask;
                rest -= 8;
                count -= 8;
                mask >>= 8;
                if rest <= 0 {
                    break;
                }
            }
        }
        let mut out = vec![0u8; self.pre.len()];
        let mut carry = 0u32;
        for i in (0..self.pre.len()).rev() {
            carry += u32::from(self.pre[i]);
            out[i] = carry as u8;
            carry >>= 8;
        }
        out
    }
}

fn adapt(probs: &mut [u16], count: &mut u16, value: usize) {
    let n = probs.len() + 1;
    let rate = 3 + u32::from(*count > 15) + u32::from(*count > 31) + (usize::BITS - 1 - n.leading_zeros()).min(2);
    for (i, p) in probs.iter_mut().enumerate() {
        if i < value {
            *p += (32768 - *p) >> rate;
        } else {
            *p -= *p >> rate;
        }
    }
    *count += u16::from(*count < 32);
}
