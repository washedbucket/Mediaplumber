//! A bit reader over a byte slice, the error type of the module, and `code`, which reads one Huffman code word from a table of (length, code) pairs and returns the table index.

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Error {
    Eof,
    Invalid(&'static str),
}

pub(crate) type Result<T> = std::result::Result<T, Error>;

pub(crate) struct BitReader<'a> {
    data: &'a [u8],
    pos: usize,
}

impl<'a> BitReader<'a> {
    pub(crate) fn new(data: &'a [u8]) -> Self {
        Self { data, pos: 0 }
    }

    pub(crate) fn position(&self) -> usize {
        self.pos
    }

    pub(crate) fn bits_left(&self) -> usize {
        (self.data.len() * 8).saturating_sub(self.pos)
    }

    pub(crate) fn bit(&mut self) -> Result<bool> {
        let byte = *self.data.get(self.pos >> 3).ok_or(Error::Eof)?;
        let value = byte >> (7 - (self.pos & 7)) & 1;
        self.pos += 1;
        Ok(value != 0)
    }

    pub(crate) fn read(&mut self, count: u32) -> Result<u32> {
        let mut value = 0u32;
        for _ in 0..count {
            value = value << 1 | u32::from(self.bit()?);
        }
        Ok(value)
    }

    pub(crate) fn copy_bits(&mut self, count: usize) -> Result<Vec<u8>> {
        if self.bits_left() < count {
            return Err(Error::Eof);
        }
        let mut out = vec![0u8; count.div_ceil(8)];
        for i in 0..count {
            if self.bit()? {
                out[i >> 3] |= 0x80 >> (i & 7);
            }
        }
        Ok(out)
    }

    pub(crate) fn skip(&mut self, count: usize) -> Result<()> {
        if self.bits_left() < count {
            return Err(Error::Eof);
        }
        self.pos += count;
        Ok(())
    }

    pub(crate) fn code(&mut self, table: &[(u8, u32)]) -> Result<usize> {
        let mut length = 0u8;
        let mut value = 0u32;
        while length < 24 {
            value = value << 1 | u32::from(self.bit()?);
            length += 1;
            if let Some(index) = table.iter().position(|&(l, c)| l == length && c == value) {
                return Ok(index);
            }
        }
        Err(Error::Invalid("unknown code word"))
    }
}
