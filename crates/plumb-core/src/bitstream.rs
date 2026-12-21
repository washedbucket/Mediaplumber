//! Bit-level reading and writing, Exp-Golomb codes, and H.264 NAL unit splitting (Annex B and length-prefixed) with
//! emulation prevention.

use crate::core::Result;
use std::io::{Read, Write};

/// Simple bitstream reader without external dependencies
pub struct BitStreamReader<R: Read> {
    reader: R,
    buffer: u64,
    bits_remaining: u32,
}

impl<R: Read> BitStreamReader<R> {
    pub fn new(reader: R) -> Self {
        Self { reader, buffer: 0, bits_remaining: 0 }
    }

    pub fn read_bit(&mut self) -> Result<bool> {
        if self.bits_remaining == 0 {
            self.fill_buffer()?;
        }
        let bit = (self.buffer >> (self.bits_remaining - 1)) & 1 == 1;
        self.bits_remaining -= 1;
        Ok(bit)
    }

    pub fn read_bits(&mut self, n: u32) -> Result<u64> {
        if n == 0 {
            return Ok(0);
        }

        let mut result = 0u64;
        for _ in 0..n {
            result = (result << 1) | if self.read_bit()? { 1 } else { 0 };
        }
        Ok(result)
    }

    pub fn read_u8(&mut self) -> Result<u8> {
        Ok(self.read_bits(8)? as u8)
    }

    pub fn read_u16(&mut self) -> Result<u16> {
        Ok(self.read_bits(16)? as u16)
    }

    pub fn read_u32(&mut self) -> Result<u32> {
        Ok(self.read_bits(32)? as u32)
    }

    pub fn read_exp_golomb(&mut self) -> Result<u32> {
        let mut zeros = 0;
        while !self.read_bit()? {
            zeros += 1;
        }
        let mut value = 1u32;
        for _ in 0..zeros {
            value = (value << 1) + if self.read_bit()? { 1 } else { 0 };
        }
        Ok(value - 1)
    }

    pub fn read_signed_exp_golomb(&mut self) -> Result<i32> {
        let code = self.read_exp_golomb()?;
        if code % 2 == 0 { Ok(-(code as i32 / 2)) } else { Ok((code as i32 + 1) / 2) }
    }

    pub fn align(&mut self) -> Result<()> {
        self.bits_remaining = 0;
        self.buffer = 0;
        Ok(())
    }

    fn fill_buffer(&mut self) -> Result<()> {
        let mut byte = [0u8; 1];
        self.reader.read_exact(&mut byte)?;
        self.buffer = byte[0] as u64;
        self.bits_remaining = 8;
        Ok(())
    }
}

/// Simple bitstream writer without external dependencies
pub struct BitStreamWriter<W: Write> {
    writer: W,
    buffer: u8,
    bits_remaining: u32,
}

impl<W: Write> BitStreamWriter<W> {
    pub fn new(writer: W) -> Self {
        Self { writer, buffer: 0, bits_remaining: 8 }
    }

    pub fn write_bit(&mut self, bit: bool) -> Result<()> {
        if bit {
            self.buffer |= 1 << (self.bits_remaining - 1);
        }
        self.bits_remaining -= 1;

        if self.bits_remaining == 0 {
            self.flush_byte()?;
        }

        Ok(())
    }

    pub fn write_bits(&mut self, n: u32, value: u64) -> Result<()> {
        for i in (0..n).rev() {
            self.write_bit((value >> i) & 1 == 1)?;
        }
        Ok(())
    }

    pub fn write_u8(&mut self, value: u8) -> Result<()> {
        self.write_bits(8, value as u64)
    }

    pub fn write_u16(&mut self, value: u16) -> Result<()> {
        self.write_bits(16, value as u64)
    }

    pub fn write_u32(&mut self, value: u32) -> Result<()> {
        self.write_bits(32, value as u64)
    }

    pub fn write_exp_golomb(&mut self, value: u32) -> Result<()> {
        let encoded = value + 1;
        let bit_length = 32 - encoded.leading_zeros();

        for _ in 0..bit_length - 1 {
            self.write_bit(false)?;
        }

        for i in (0..bit_length).rev() {
            self.write_bit((encoded >> i) & 1 == 1)?;
        }

        Ok(())
    }

    pub fn write_signed_exp_golomb(&mut self, value: i32) -> Result<()> {
        let encoded = if value <= 0 { (-value * 2) as u32 } else { (value * 2 - 1) as u32 };
        self.write_exp_golomb(encoded)
    }

    pub fn align(&mut self) -> Result<()> {
        if self.bits_remaining < 8 {
            self.flush_byte()?;
        }
        Ok(())
    }

    pub fn flush(&mut self) -> Result<()> {
        self.align()?;
        Ok(())
    }

    fn flush_byte(&mut self) -> Result<()> {
        let byte = [self.buffer];
        self.writer.write_all(&byte)?;
        self.buffer = 0;
        self.bits_remaining = 8;
        Ok(())
    }
}

/// H.264 NAL Unit parser
pub struct NalParser {
    data: Vec<u8>,
    position: usize,
}

impl NalParser {
    pub fn new(data: Vec<u8>) -> Self {
        Self { data, position: 0 }
    }

    pub fn parse_nal_units(&mut self) -> Result<Vec<NalUnit>> {
        let mut nal_units = Vec::new();

        while self.position < self.data.len() {
            // Find NAL unit start code
            if let Some((start, sc_len)) = self.find_start_code(self.position) {
                self.position = start;

                // Find next start code or end of data
                let end = if let Some((next_start, _)) = self.find_start_code(self.position + sc_len) {
                    next_start
                } else {
                    self.data.len()
                };

                let raw = &self.data[self.position + sc_len..end];
                // Remove emulation-prevention bytes (0x000003 -> 0x0000).
                // NOTE: no trailing-zero stripping here — trailing 0x00 can be
                // valid slice data; padding is handled by start-code search.
                let mut nal_data = remove_emulation_prevention(raw);
                // Drop empty trailing padding NALs (zero-length after strip).
                while nal_data.len() > 1 && nal_data.iter().all(|&b| b == 0) {
                    nal_data.pop();
                }

                if !nal_data.is_empty() {
                    let nal_type = nal_data[0] & 0x1F;
                    let ref_idc = (nal_data[0] >> 5) & 0x03;

                    nal_units.push(NalUnit { ref_idc, nal_type, data: nal_data });
                }

                self.position = end;
            } else {
                break;
            }
        }

        Ok(nal_units)
    }

    /// Returns (offset, start_code_len). Prefers 4-byte match at same offset.
    fn find_start_code(&self, start: usize) -> Option<(usize, usize)> {
        let mut i = start;
        while i + 3 <= self.data.len() {
            if i + 4 <= self.data.len()
                && self.data[i] == 0x00
                && self.data[i + 1] == 0x00
                && self.data[i + 2] == 0x00
                && self.data[i + 3] == 0x01
            {
                return Some((i, 4));
            }
            if self.data[i] == 0x00 && self.data[i + 1] == 0x00 && self.data[i + 2] == 0x01 {
                return Some((i, 3));
            }
            i += 1;
        }
        None
    }

    /// Parse length-prefixed (AVCC/mp4) NAL units: 4-byte BE sizes.
    pub fn parse_avcc(&mut self) -> Result<Vec<NalUnit>> {
        let mut out = Vec::new();
        let mut pos = 0usize;
        while pos + 4 <= self.data.len() {
            let len = u32::from_be_bytes([self.data[pos], self.data[pos + 1], self.data[pos + 2], self.data[pos + 3]])
                as usize;
            pos += 4;
            if len == 0 {
                continue;
            }
            if pos + len > self.data.len() {
                return Err(crate::core::MediaError::InvalidData("AVCC NAL length overruns buffer".to_string()));
            }
            let nal_data = remove_emulation_prevention(&self.data[pos..pos + len]);
            if !nal_data.is_empty() {
                out.push(NalUnit { ref_idc: (nal_data[0] >> 5) & 0x03, nal_type: nal_data[0] & 0x1F, data: nal_data });
            }
            pos += len;
        }
        Ok(out)
    }
}

/// Remove H.264 emulation-prevention bytes: 0x000003 -> 0x0000
/// (only when 0x03 follows two zero bytes).
pub fn remove_emulation_prevention(data: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(data.len());
    let mut zeros = 0u8;
    for &b in data {
        if zeros >= 2 && b == 0x03 {
            // Skip emulation prevention byte, reset zero count.
            zeros = 0;
            continue;
        }
        out.push(b);
        if b == 0x00 {
            zeros = zeros.saturating_add(1).min(3);
        } else {
            zeros = 0;
        }
    }
    out
}

/// Add emulation-prevention bytes (for the encoder path).
pub fn add_emulation_prevention(data: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(data.len() + data.len() / 64);
    let mut zeros = 0u8;
    for &b in data {
        if zeros >= 2 && b <= 0x03 {
            out.push(0x03);
            zeros = 0;
        }
        out.push(b);
        if b == 0x00 {
            zeros += 1;
        } else {
            zeros = 0;
        }
    }
    out
}

#[derive(Debug, Clone)]
pub struct NalUnit {
    pub ref_idc: u8,
    pub nal_type: u8,
    pub data: Vec<u8>,
}

impl NalUnit {
    pub fn is_slice(&self) -> bool {
        self.nal_type >= 1 && self.nal_type <= 5
    }

    pub fn is_key_frame(&self) -> bool {
        // IDR slice
        self.nal_type == 5
    }

    pub fn is_sps(&self) -> bool {
        self.nal_type == 7
    }

    pub fn is_pps(&self) -> bool {
        self.nal_type == 8
    }
}

/// Byte reading utilities
pub fn read_u16_be(data: &[u8], offset: usize) -> u16 {
    u16::from_be_bytes([data[offset], data[offset + 1]])
}

pub fn read_u32_be(data: &[u8], offset: usize) -> u32 {
    u32::from_be_bytes([data[offset], data[offset + 1], data[offset + 2], data[offset + 3]])
}

pub fn read_u16_le(data: &[u8], offset: usize) -> u16 {
    u16::from_le_bytes([data[offset], data[offset + 1]])
}

pub fn read_u32_le(data: &[u8], offset: usize) -> u32 {
    u32::from_le_bytes([data[offset], data[offset + 1], data[offset + 2], data[offset + 3]])
}

pub fn write_u16_be(data: &mut [u8], offset: usize, value: u16) {
    data[offset..offset + 2].copy_from_slice(&value.to_be_bytes());
}

pub fn write_u32_be(data: &mut [u8], offset: usize, value: u32) {
    data[offset..offset + 4].copy_from_slice(&value.to_be_bytes());
}

pub fn write_u16_le(data: &mut [u8], offset: usize, value: u16) {
    data[offset..offset + 2].copy_from_slice(&value.to_le_bytes());
}

pub fn write_u32_le(data: &mut [u8], offset: usize, value: u32) {
    data[offset..offset + 4].copy_from_slice(&value.to_le_bytes());
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Cursor;

    #[test]
    fn bit_roundtrip() {
        let mut buf = Vec::new();
        {
            let mut w = BitStreamWriter::new(&mut buf);
            w.write_bit(true).unwrap();
            w.write_bit(false).unwrap();
            w.write_bits(8, 0xAB).unwrap();
            w.write_exp_golomb(5).unwrap();
            w.write_signed_exp_golomb(-3).unwrap();
            w.flush().unwrap();
        }
        let mut r = BitStreamReader::new(Cursor::new(buf));
        assert!(r.read_bit().unwrap());
        assert!(!r.read_bit().unwrap());
        assert_eq!(r.read_bits(8).unwrap(), 0xAB);
        assert_eq!(r.read_exp_golomb().unwrap(), 5);
        assert_eq!(r.read_signed_exp_golomb().unwrap(), -3);
    }

    #[test]
    fn nal_3_and_4_byte_start_codes() {
        let data = vec![0, 0, 1, 0x65, 0x11, 0, 0, 0, 1, 0x67, 0x42, 0x00];
        let mut p = NalParser::new(data);
        let units = p.parse_nal_units().unwrap();
        assert_eq!(units.len(), 2);
        assert_eq!(units[0].nal_type, 5);
        assert_eq!(units[1].nal_type, 7);
    }

    #[test]
    fn emulation_prevention_roundtrip() {
        let raw = vec![0x00, 0x00, 0x01, 0x02, 0x00, 0x00, 0x03, 0x04];
        let stripped = remove_emulation_prevention(&raw);
        // 0x00000303 -> only the 0x03 after 00 00 that precedes <=0x03 is EPB.
        // Here 0x03 follows 00 00, so removed; 0x04 kept.
        assert_eq!(stripped, vec![0x00, 0x00, 0x01, 0x02, 0x00, 0x00, 0x04]);
        let added = add_emulation_prevention(&stripped);
        // Re-adding must be a superset containing the EPB again.
        assert_eq!(remove_emulation_prevention(&added), stripped);
    }

    #[test]
    fn avcc_parsing() {
        let mut data = Vec::new();
        data.extend_from_slice(&3u32.to_be_bytes());
        data.extend_from_slice(&[0x65, 0x11, 0x22]);
        data.extend_from_slice(&2u32.to_be_bytes());
        data.extend_from_slice(&[0x67, 0x42]);
        let mut p = NalParser::new(data);
        let units = p.parse_avcc().unwrap();
        assert_eq!(units.len(), 2);
        assert_eq!(units[0].nal_type, 5);
    }
}
