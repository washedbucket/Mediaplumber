//! Bits read most significant first from header bytes, and the error the header readers give.

use crate::core::{MediaError, Result};

pub fn bad(what: &str) -> MediaError {
    MediaError::Codec(format!("video headers: {what}"))
}

/// Bits, most significant first.
pub struct Bits<'a> {
    data: &'a [u8],
    at: usize,
}

impl<'a> Bits<'a> {
    pub fn new(data: &'a [u8]) -> Bits<'a> {
        Bits { data, at: 0 }
    }

    /// Bits read so far.
    pub fn position(&self) -> usize {
        self.at
    }

    /// Up to 32 bits.
    pub fn get(&mut self, count: u32) -> Result<u32> {
        let mut value = 0u32;
        for _ in 0..count {
            let byte = self.data.get(self.at / 8).ok_or_else(|| bad("cut short"))?;
            value = value << 1 | u32::from(byte >> (7 - self.at % 8) & 1);
            self.at += 1;
        }
        Ok(value)
    }

    pub fn flag(&mut self) -> Result<bool> {
        Ok(self.get(1)? != 0)
    }

    /// AV1's uvlc(), which is also H.265's ue(v).
    pub fn uvlc(&mut self) -> Result<u32> {
        let mut zeros = 0;
        while !self.flag()? {
            zeros += 1;
            if zeros >= 32 {
                return Ok(u32::MAX);
            }
        }
        Ok(self.get(zeros)? + (1u32 << zeros) - 1)
    }
}
