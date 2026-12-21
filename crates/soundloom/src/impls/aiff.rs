//! AIFF and AIFF-C: big-endian (or `sowt` little-endian) PCM, floats, A-law and µ-law.

use crate::core::audio::Channels;
use crate::core::codecs::audio::AudioCodecId;
use crate::core::codecs::audio::well_known::*;
use crate::core::errors::{Error, Result};
use crate::core::formats::{FormatId, FormatInfo, FormatReader};
use crate::impls::pcm::{PcmReader, params, sample_bytes};

pub type AiffReader = PcmReader;

const INFO: FormatInfo =
    FormatInfo { format: FormatId::new(0x101), short_name: "aiff", long_name: "Audio Interchange File Format" };

pub(crate) fn sniff(d: &[u8]) -> bool {
    d.len() >= 12 && &d[..4] == b"FORM" && (&d[8..12] == b"AIFF" || &d[8..12] == b"AIFC")
}

fn u32be(d: &[u8], at: usize) -> u32 {
    u32::from_be_bytes([d[at], d[at + 1], d[at + 2], d[at + 3]])
}

/// The 80-bit IEEE extended float AIFF uses for the sample rate.
fn extended(b: &[u8]) -> f64 {
    let exp = (((b[0] as i32) & 0x7f) << 8) | b[1] as i32;
    let mant = u64::from_be_bytes([b[2], b[3], b[4], b[5], b[6], b[7], b[8], b[9]]);
    if exp == 0 && mant == 0 {
        return 0.0;
    }
    let v = mant as f64 * 2f64.powi(exp - 16383 - 63);
    if b[0] & 0x80 != 0 { -v } else { v }
}

fn codec(compression: &[u8], bits: u32) -> Option<AudioCodecId> {
    let width = bits.div_ceil(8);
    Some(match (compression, width) {
        (b"NONE" | b"twos", 1) => CODEC_ID_PCM_S8,
        (b"NONE" | b"twos", 2) => CODEC_ID_PCM_S16BE,
        (b"NONE" | b"twos", 3) => CODEC_ID_PCM_S24BE,
        (b"NONE" | b"twos", 4) => CODEC_ID_PCM_S32BE,
        (b"sowt", 1) => CODEC_ID_PCM_S8,
        (b"sowt", 2) => CODEC_ID_PCM_S16LE,
        (b"sowt", 3) => CODEC_ID_PCM_S24LE,
        (b"sowt", 4) => CODEC_ID_PCM_S32LE,
        (b"raw ", 1) => CODEC_ID_PCM_U8,
        (b"fl32" | b"FL32", _) => CODEC_ID_PCM_F32BE,
        (b"fl64" | b"FL64", _) => CODEC_ID_PCM_F64BE,
        (b"alaw" | b"ALAW", _) => CODEC_ID_PCM_ALAW,
        (b"ulaw" | b"ULAW", _) => CODEC_ID_PCM_MULAW,
        _ => return None,
    })
}

pub(crate) fn open(d: Vec<u8>) -> Result<Box<dyn FormatReader>> {
    if !sniff(&d) {
        return Err(Error::DecodeError("aiff: missing form header"));
    }
    let mut at = 12;
    let mut comm = None;
    let mut sound = None;
    while at + 8 <= d.len() {
        let id = &d[at..at + 4];
        let size = u32be(&d, at + 4) as usize;
        let body = at + 8;
        if id == b"COMM" && size >= 18 && body + 18 <= d.len() {
            let channels = u16::from_be_bytes([d[body], d[body + 1]]) as usize;
            let bits = u16::from_be_bytes([d[body + 6], d[body + 7]]) as u32;
            let rate = extended(&d[body + 8..body + 18]).round() as u32;
            let compression: [u8; 4] = if size >= 22 && body + 22 <= d.len() {
                [d[body + 18], d[body + 19], d[body + 20], d[body + 21]]
            } else {
                *b"NONE"
            };
            comm = Some((channels, bits, rate, compression));
        } else if id == b"SSND" && body + 8 <= d.len() {
            let offset = u32be(&d, body) as usize;
            sound = Some((body + 8 + offset, (body + size).min(d.len())));
        }
        at = body + size + (size & 1);
    }
    let (channels, bits, rate, compression) = comm.ok_or(Error::DecodeError("aiff: no COMM chunk"))?;
    let (start, end) = sound.ok_or(Error::DecodeError("aiff: no SSND chunk"))?;
    if channels == 0 || rate == 0 {
        return Err(Error::DecodeError("aiff: no channels or no sample rate"));
    }
    let id = codec(&compression, bits).ok_or(Error::Unsupported("aiff: unsupported compression"))?;
    let align = sample_bytes(id).unwrap_or(1) * channels;
    let p = params(id, rate, Channels::for_count(channels), bits);
    Ok(Box::new(PcmReader::new(INFO, p, d, start, end, align)))
}
