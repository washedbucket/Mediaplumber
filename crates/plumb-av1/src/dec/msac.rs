//! The arithmetic decoder of one tile (specification 8.2). Probabilities are stored as 32768 minus the cumulative
//! value with the adaptation count in the last slot, so a table of N entries codes N symbols. The window keeps the
//! coded bits inverted, which makes running past the end read as ones, as the specification pads.

const WINDOW: i32 = 64;
const PROB_SHIFT: u32 = 6;
const MIN_PROB: u32 = 4;

pub struct Decoder<'a> {
    data: &'a [u8],
    at: usize,
    window: u64,
    range: u32,
    count: i32,
    adapt: bool,
}

impl<'a> Decoder<'a> {
    pub fn new(data: &'a [u8], adapt: bool) -> Decoder<'a> {
        let mut d = Decoder { data, at: 0, window: 0, range: 0x8000, count: -15, adapt };
        d.refill();
        d
    }

    fn refill(&mut self) {
        let mut shift = WINDOW - self.count - 24;
        loop {
            let Some(&byte) = self.data.get(self.at) else {
                // Past the end every bit reads as one, and there is nothing left to load.
                self.window |= !(!0u64 << (shift + 8));
                self.count = i32::MAX / 2;
                return;
            };
            self.at += 1;
            self.window |= u64::from(byte ^ 0xff) << shift;
            shift -= 8;
            if shift < 0 {
                break;
            }
        }
        self.count = WINDOW - shift - 24;
    }

    fn normalize(&mut self, window: u64, range: u32) {
        let shift = range.leading_zeros() as i32 - 16;
        self.window = window << shift;
        self.range = range << shift;
        self.count -= shift;
        if self.count < 0 {
            self.refill();
        }
    }

    fn decode(&mut self, cdf: &[u16]) -> usize {
        let last = cdf.len() as u32 - 1;
        let value = (self.window >> (WINDOW - 16)) as u32;
        let scale = self.range >> 8;
        let (mut upper, mut symbol) = (self.range, 0u32);
        let mut lower;
        loop {
            lower = if symbol < last {
                ((scale * u32::from(cdf[symbol as usize] >> PROB_SHIFT)) >> (7 - PROB_SHIFT))
                    + MIN_PROB * (last - symbol)
            } else {
                0
            };
            if value >= lower {
                break;
            }
            upper = lower;
            symbol += 1;
        }
        self.normalize(self.window - (u64::from(lower) << (WINDOW - 16)), upper - lower);
        symbol as usize
    }

    /// A symbol of an adaptive table with `cdf.len()` values.
    pub fn symbol(&mut self, cdf: &mut [u16]) -> usize {
        let symbol = self.decode(cdf);
        if self.adapt {
            let n = cdf.len();
            let (probs, count) = cdf.split_at_mut(n - 1);
            let count = &mut count[0];
            let rate =
                3 + u32::from(*count > 15) + u32::from(*count > 31) + (usize::BITS - 1 - n.leading_zeros()).min(2);
            for (i, p) in probs.iter_mut().enumerate() {
                if i < symbol {
                    *p += (32768 - *p) >> rate;
                } else {
                    *p -= *p >> rate;
                }
            }
            *count += u16::from(*count < 32);
        }
        symbol
    }

    pub fn flag(&mut self, cdf: &mut [u16; 2]) -> bool {
        self.symbol(cdf) != 0
    }

    /// A two-way choice with a probability that does not adapt.
    pub fn fixed(&mut self, inverse_cdf: u16) -> bool {
        self.decode(&[inverse_cdf, 0]) != 0
    }

    pub fn bit(&mut self) -> u32 {
        u32::from(self.fixed(16384))
    }

    pub fn literal(&mut self, bits: u32) -> u32 {
        (0..bits).fold(0, |v, _| v << 1 | self.bit())
    }

    /// NS(n): a value below `n` in as few equally likely bits as it takes.
    pub fn uniform(&mut self, n: u32) -> u32 {
        if n <= 1 {
            return 0;
        }
        let w = 32 - n.leading_zeros();
        let m = (1u32 << w) - n;
        let v = self.literal(w - 1);
        if v < m { v } else { (v << 1) - m + self.bit() }
    }

    pub fn golomb(&mut self) -> u32 {
        let mut length = 0;
        while self.bit() == 0 && length < 31 {
            length += 1;
        }
        (0..length).fold(1u32, |v, _| v << 1 | self.bit()).wrapping_sub(1)
    }

    /// decode_signed_subexp_with_ref: a value in `low..high` coded around `reference`.
    pub fn signed_subexp(&mut self, low: i32, high: i32, k: u32, reference: i32) -> i32 {
        let (mx, r) = (high - low, reference - low);
        let (mut i, mut mk) = (0u32, 0i32);
        let v = loop {
            let bits = if i > 0 { k + i - 1 } else { k };
            let a = 1i32 << bits;
            if mx <= mk + 3 * a {
                break self.uniform((mx - mk) as u32) as i32 + mk;
            }
            if self.bit() == 1 {
                i += 1;
                mk += a;
            } else {
                break self.literal(bits) as i32 + mk;
            }
        };
        let recenter = |r: i32, v: i32| {
            if v > 2 * r {
                v
            } else if v & 1 != 0 {
                r - ((v + 1) >> 1)
            } else {
                r + (v >> 1)
            }
        };
        low + if (r << 1) <= mx { recenter(r, v) } else { mx - 1 - recenter(mx - 1 - r, v) }
    }
}
