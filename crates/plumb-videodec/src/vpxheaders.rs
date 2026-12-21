//! What hardware decoders need from VP9 and AV1 headers to be set up: the size, the format and the codec's
//! configuration record.

use crate::core::{MediaError, Result};

pub(crate) fn bad(what: &str) -> MediaError {
    MediaError::Codec(format!("video headers: {what}"))
}

/// Bits, most significant first.
pub(crate) struct Bits<'a> {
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

/// What a decoder is made for.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct Setup {
    pub width: u32,
    pub height: u32,
    /// The vpcC or av1C record.
    pub config: Vec<u8>,
}

/// The setup a VP9 frame carries, when it is a key frame.
pub(crate) fn vp9_key_frame(frame: &[u8]) -> Result<Option<Setup>> {
    let mut b = Bits::new(frame);
    if b.get(2)? != 2 {
        return Err(bad("not a VP9 frame"));
    }
    let profile = b.get(1)? | b.get(1)? << 1;
    if profile == 3 {
        b.get(1)?;
    }
    // show_existing_frame, then frame_type (0 is a key frame).
    if b.flag()? || b.flag()? {
        return Ok(None);
    }
    b.get(2)?;
    if b.get(24)? != 0x49_83_42 {
        return Err(bad("a VP9 key frame without its sync code"));
    }
    let depth = if profile >= 2 { if b.flag()? { 12 } else { 10 } } else { 8 };
    let color_space = b.get(3)?;
    let odd = profile == 1 || profile == 3;
    let (full_range, sx, sy) = if color_space != 7 {
        let full = b.get(1)?;
        let (sx, sy) = if odd {
            let s = (b.get(1)?, b.get(1)?);
            b.get(1)?;
            s
        } else {
            (1, 1)
        };
        (full, sx, sy)
    } else {
        if odd {
            b.get(1)?;
        }
        (1, 0, 0)
    };
    let (width, height) = (b.get(16)? + 1, b.get(16)? + 1);
    let subsampling = match (sx, sy) {
        (1, 1) => 1,
        (1, 0) => 2,
        _ => 3,
    };
    // Version 1, no flags, profile, level 6.2 (the highest), depth and sampling, unspecified colour, no setup data.
    let config = vec![1, 0, 0, 0, profile as u8, 62, (depth << 4 | subsampling << 1 | full_range) as u8, 2, 2, 2, 0, 0];
    Ok(Some(Setup { width, height, config }))
}

/// The open bitstream units of a temporal unit: (type, whole unit, payload).
pub(crate) fn obus(mut data: &[u8]) -> impl Iterator<Item = Result<(u8, &[u8], &[u8])>> {
    std::iter::from_fn(move || {
        let &header = data.first()?;
        let unit = (|| {
            let extension = usize::from(header & 4 != 0);
            let mut at = 1 + extension;
            let size = if header & 2 != 0 {
                let mut size = 0u64;
                for i in 0..8 {
                    let byte = *data.get(at).ok_or_else(|| bad("a cut OBU"))?;
                    at += 1;
                    size |= u64::from(byte & 0x7f) << (7 * i);
                    if byte & 0x80 == 0 {
                        break;
                    }
                }
                usize::try_from(size).map_err(|_| bad("an OBU is too large"))?
            } else {
                data.len().checked_sub(at).ok_or_else(|| bad("a cut OBU"))?
            };
            let end = at.checked_add(size).filter(|&end| end <= data.len()).ok_or_else(|| bad("a cut OBU"))?;
            Ok((header >> 3 & 15, &data[..end], &data[at..end]))
        })();
        data = match &unit {
            Ok((_, whole, _)) => &data[whole.len()..],
            Err(_) => &[],
        };
        Some(unit)
    })
}

/// The setup an AV1 temporal unit carries, when it holds a sequence header.
pub(crate) fn av1_sequence(unit: &[u8]) -> Result<Option<Setup>> {
    for obu in obus(unit) {
        let (kind, whole, payload) = obu?;
        if kind == 1 {
            return av1_parse(whole, payload).map(Some);
        }
    }
    Ok(None)
}

fn av1_parse(whole: &[u8], payload: &[u8]) -> Result<Setup> {
    let mut b = Bits::new(payload);
    let profile = b.get(3)?;
    b.get(1)?;
    let reduced = b.flag()?;
    let (level, mut tier) = (if reduced { b.get(5)? } else { 0 }, 0);
    let mut first_level = level;
    if !reduced {
        let mut delay_bits = None;
        if b.flag()? {
            // timing_info
            b.get(32)?;
            b.get(32)?;
            if b.flag()? {
                b.uvlc()?;
            }
            if b.flag()? {
                // decoder_model_info
                delay_bits = Some(b.get(5)? + 1);
                b.get(32)?;
                b.get(10)?;
            }
        }
        let display_delay = b.flag()?;
        for point in 0..=b.get(5)? {
            b.get(12)?;
            let level = b.get(5)?;
            let high = if level > 7 { b.get(1)? } else { 0 };
            if point == 0 {
                (first_level, tier) = (level, high);
            }
            if let Some(bits) = delay_bits {
                if b.flag()? {
                    b.get(bits)?;
                    b.get(bits)?;
                    b.get(1)?;
                }
            }
            if display_delay && b.flag()? {
                b.get(4)?;
            }
        }
    }
    let (width_bits, height_bits) = (b.get(4)? + 1, b.get(4)? + 1);
    let (width, height) = (b.get(width_bits)? + 1, b.get(height_bits)? + 1);
    if !reduced && b.flag()? {
        b.get(7)?;
    }
    b.get(3)?;
    if !reduced {
        b.get(4)?;
        let order_hint = b.flag()?;
        if order_hint {
            b.get(2)?;
        }
        let screen_content = if b.flag()? { 2 } else { b.get(1)? };
        if screen_content > 0 && !b.flag()? {
            b.get(1)?;
        }
        if order_hint {
            b.get(3)?;
        }
    }
    b.get(3)?;
    // color_config
    let high = b.get(1)?;
    let twelve = if profile == 2 && high == 1 { b.get(1)? } else { 0 };
    let mono = if profile == 1 { 0 } else { b.get(1)? };
    let color = if b.flag()? { Some((b.get(8)?, b.get(8)?, b.get(8)?)) } else { None };
    let (mut sx, mut sy, mut position) = (1, 1, 0);
    if mono == 1 {
        b.get(1)?;
    } else if color == Some((1, 13, 0)) {
        (sx, sy) = (0, 0);
    } else {
        b.get(1)?;
        match profile {
            0 => {}
            1 => (sx, sy) = (0, 0),
            _ if twelve == 1 => {
                sx = b.get(1)?;
                sy = if sx == 1 { b.get(1)? } else { 0 };
            }
            _ => sy = 0,
        }
        if sx == 1 && sy == 1 {
            position = b.get(2)?;
        }
    }
    let mut config = vec![
        0x81,
        (profile << 5 | first_level) as u8,
        (tier << 7 | high << 6 | twelve << 5 | mono << 4 | sx << 3 | sy << 2 | position) as u8,
        0,
    ];
    config.extend_from_slice(whole);
    Ok(Setup { width, height, config })
}
