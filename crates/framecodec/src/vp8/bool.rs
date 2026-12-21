//! The boolean entropy decoder of RFC 6386 section 7, with a 64-bit window instead of two bytes.
//!
//! - `value` is left aligned; `bits` counts the valid bits in it. Bytes past the end of the data read as zero.
//! - `read(p)`: splits `range` in proportion to `p / 256`, picks a side, then shifts until `range` is at least 128.
//! - `flag`, `literal`, `signed` (magnitude then sign), `optional_signed` (present flag, then `signed`).
//! - `consumed_bits`, `range`, `window_top` describe the decoder position. `FrameHeader` exports them so a hardware decoder can resume in the first partition.

#[derive(Clone)]
pub struct BoolDecoder<'a> {
    data: &'a [u8],
    loaded: usize,
    value: u64,
    bits: u32,
    range: u32,
}

impl<'a> BoolDecoder<'a> {
    pub fn new(data: &'a [u8]) -> Self {
        let mut decoder = BoolDecoder { data, loaded: 0, value: 0, bits: 0, range: 255 };
        decoder.fill();
        decoder
    }

    #[cold]
    fn fill(&mut self) {
        while self.bits <= 56 {
            let byte = self.data.get(self.loaded).copied().unwrap_or(0);
            self.value |= u64::from(byte) << (56 - self.bits);
            self.loaded += 1;
            self.bits += 8;
        }
    }

    #[inline(always)]
    pub fn read(&mut self, probability: u8) -> bool {
        if self.bits < 8 {
            self.fill();
        }
        let split = 1 + (((self.range - 1) * u32::from(probability)) >> 8);
        let big = u64::from(split) << 56;
        let bit = self.value >= big;
        if bit {
            self.range -= split;
            self.value -= big;
        } else {
            self.range = split;
        }
        let shift = self.range.leading_zeros() - 24;
        self.range <<= shift;
        self.value <<= shift;
        self.bits -= shift;
        bit
    }

    pub fn flag(&mut self) -> bool {
        self.read(128)
    }

    pub fn literal(&mut self, count: u32) -> u32 {
        (0..count).fold(0, |value, _| value << 1 | u32::from(self.flag()))
    }

    pub fn signed(&mut self, count: u32) -> i32 {
        let magnitude = self.literal(count) as i32;
        if self.flag() { -magnitude } else { magnitude }
    }

    pub fn optional_signed(&mut self, count: u32) -> i32 {
        if self.flag() { self.signed(count) } else { 0 }
    }

    pub fn consumed_bits(&self) -> usize {
        self.loaded * 8 - self.bits as usize
    }

    pub fn range(&self) -> u8 {
        self.range as u8
    }

    pub fn window_top(&mut self) -> u8 {
        if self.bits < 8 {
            self.fill();
        }
        (self.value >> 56) as u8
    }
}
