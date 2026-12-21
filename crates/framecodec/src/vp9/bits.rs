//! `Raw` reads the fixed bit fields of the uncompressed header. `Bool` is the arithmetic decoder of the compressed header and tiles: a 64 bit window, refilled when it runs low, with zeros past the end of the data. `tree` walks a probability tree; a child that is zero or negative is a leaf.

use crate::error::{CodecError, CodecResult};

pub fn invalid(what: &str) -> CodecError {
    CodecError::InvalidBitstream(format!("VP9: {what}"))
}

pub struct Raw<'a> {
    data: &'a [u8],
    at: usize,
}

impl<'a> Raw<'a> {
    pub fn new(data: &'a [u8]) -> Self {
        Self { data, at: 0 }
    }

    pub fn f(&mut self, count: u32) -> CodecResult<u32> {
        let mut value = 0;
        for _ in 0..count {
            let byte = *self.data.get(self.at / 8).ok_or_else(|| invalid("truncated header"))?;
            value = value << 1 | u32::from(byte >> (7 - self.at % 8) & 1);
            self.at += 1;
        }
        Ok(value)
    }

    pub fn flag(&mut self) -> CodecResult<bool> {
        Ok(self.f(1)? != 0)
    }

    pub fn signed(&mut self, count: u32) -> CodecResult<i32> {
        let value = self.f(count)? as i32;
        Ok(if self.flag()? { -value } else { value })
    }

    pub fn bytes_used(&self) -> usize {
        self.at.div_ceil(8)
    }
}

pub struct Bool<'a> {
    data: &'a [u8],
    at: usize,
    window: u64,
    spare: i32,
    range: u32,
}

impl<'a> Bool<'a> {
    pub fn new(data: &'a [u8]) -> CodecResult<Self> {
        if data.is_empty() {
            return Err(invalid("empty entropy partition"));
        }
        let mut bits = Self { data, at: 0, window: 0, spare: -8, range: 255 };
        bits.fill();
        if bits.read(128) {
            return Err(invalid("entropy marker bit is set"));
        }
        Ok(bits)
    }

    fn fill(&mut self) {
        let mut shift = 48 - self.spare;
        while shift >= 0 {
            let Some(&byte) = self.data.get(self.at) else {
                self.spare = 1 << 30;
                return;
            };
            self.window |= u64::from(byte) << shift;
            self.at += 1;
            self.spare += 8;
            shift -= 8;
        }
    }

    #[inline]
    pub fn read(&mut self, probability: u8) -> bool {
        let split = 1 + (((self.range - 1) * u32::from(probability)) >> 8);
        if self.spare < 0 {
            self.fill();
        }
        let big = u64::from(split) << 56;
        let bit = self.window >= big;
        if bit {
            self.window -= big;
            self.range -= split;
        } else {
            self.range = split;
        }
        let shift = self.range.leading_zeros() - 24;
        self.range <<= shift;
        self.window <<= shift;
        self.spare -= shift as i32;
        bit
    }

    pub fn literal(&mut self, count: u32) -> u32 {
        (0..count).fold(0, |value, _| value << 1 | u32::from(self.read(128)))
    }

    pub fn tree(&mut self, tree: &[i8], probabilities: &[u8]) -> usize {
        let mut node = 0usize;
        loop {
            let next = tree[node + usize::from(self.read(probabilities[node >> 1]))];
            if next <= 0 {
                return (-i32::from(next)) as usize;
            }
            node = next as usize;
        }
    }
}
