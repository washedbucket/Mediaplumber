//! HE-AAC spectral band replication and parametric stereo, written from ISO/IEC 14496-3. `SbrExtensionData::parse` reads one SBR extension payload from a fill element, `SbrDecoder::process_frame` turns the decoded core samples and that payload into samples at twice the rate (two channels when the payload carries parametric stereo), `upsample_frame` does the same without SBR data. `crc` is the 10 bit CRC of the payload.

mod adjust;
mod bands;
mod bits;
mod data;
mod decoder;
mod header;
mod ps;
mod qmf;
mod tables;

pub(crate) use bits::BitReader;
pub(crate) use data::SbrExtensionData;
pub(crate) use decoder::SbrDecoder;
pub(crate) use header::SbrHeader;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(u8)]
pub(crate) enum IdSynEle {
    Sce = 0,
    Cpe = 1,
    Cce = 2,
    Lfe = 3,
    Dse = 4,
    Pce = 5,
    Fil = 6,
    End = 7,
}

impl IdSynEle {
    pub(crate) fn from_bits(bits: u8) -> Self {
        match bits & 7 {
            0 => Self::Sce,
            1 => Self::Cpe,
            2 => Self::Cce,
            3 => Self::Lfe,
            4 => Self::Dse,
            5 => Self::Pce,
            6 => Self::Fil,
            _ => Self::End,
        }
    }
}

pub(crate) fn crc(data: &[u8], start_bit: u64, end_bit: u64) -> u16 {
    let mut register = 0u32;
    for position in start_bit..end_bit {
        let bit = data.get((position / 8) as usize).is_some_and(|byte| byte & (0x80 >> (position % 8)) != 0);
        let feedback = (register & 0x200 != 0) != bit;
        register = (register << 1) & 0x3ff;
        if feedback {
            register ^= 0x233;
        }
    }
    register as u16
}
