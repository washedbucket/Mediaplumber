//! WAV (RIFF WAVE): PCM, IEEE float, A-law and µ-law, plain or WAVE_FORMAT_EXTENSIBLE.

use crate::core::audio::{Channels, Position};
use crate::core::codecs::audio::AudioCodecId;
use crate::core::codecs::audio::well_known::*;
use crate::core::errors::{Error, Result};
use crate::core::formats::{FormatId, FormatInfo, FormatReader};
use crate::impls::pcm::{PcmReader, params};

pub type WavReader = PcmReader;

const INFO: FormatInfo =
    FormatInfo { format: FormatId::new(0x100), short_name: "wave", long_name: "Waveform Audio File Format" };

pub(crate) fn sniff(d: &[u8]) -> bool {
    d.len() >= 12 && &d[..4] == b"RIFF" && &d[8..12] == b"WAVE"
}

fn u16le(d: &[u8], at: usize) -> u16 {
    u16::from_le_bytes([d[at], d[at + 1]])
}

fn u32le(d: &[u8], at: usize) -> u32 {
    u32::from_le_bytes([d[at], d[at + 1], d[at + 2], d[at + 3]])
}

/// WAVE_FORMAT_EXTENSIBLE speaker bits, in order.
const MASK: [Position; 11] = [
    Position::FRONT_LEFT,
    Position::FRONT_RIGHT,
    Position::FRONT_CENTER,
    Position::LFE1,
    Position::REAR_LEFT,
    Position::REAR_RIGHT,
    Position::FRONT_LEFT_CENTER,
    Position::FRONT_RIGHT_CENTER,
    Position::REAR_CENTER,
    Position::SIDE_LEFT,
    Position::SIDE_RIGHT,
];

fn codec(tag: u16, container_bits: u32) -> Option<AudioCodecId> {
    Some(match (tag, container_bits) {
        (1, 8) => CODEC_ID_PCM_U8,
        (1, 16) => CODEC_ID_PCM_S16LE,
        (1, 24) => CODEC_ID_PCM_S24LE,
        (1, 32) => CODEC_ID_PCM_S32LE,
        (3, 32) => CODEC_ID_PCM_F32LE,
        (3, 64) => CODEC_ID_PCM_F64LE,
        (6, 8) => CODEC_ID_PCM_ALAW,
        (7, 8) => CODEC_ID_PCM_MULAW,
        (2, _) => CODEC_ID_ADPCM_MS,
        (0x11, _) => CODEC_ID_ADPCM_IMA_WAV,
        _ => return None,
    })
}

/// The `LIST`/`INFO` strings (`INAM` title, `IART` artist, ...) anywhere in the file.
fn info_tags(d: &[u8]) -> Vec<crate::core::meta::Tag> {
    let mut out = Vec::new();
    let mut at = 12;
    while at + 8 <= d.len() {
        let size = u32le(d, at + 4) as usize;
        let body = at + 8;
        if &d[at..at + 4] == b"LIST" && d.get(body..body + 4) == Some(b"INFO") {
            let end = (body + size).min(d.len());
            let mut p = body + 4;
            while p + 8 <= end {
                let len = u32le(d, p + 4) as usize;
                let key = match &d[p..p + 4] {
                    b"INAM" => "TITLE",
                    b"IART" => "ARTIST",
                    b"IPRD" => "ALBUM",
                    b"ICRD" => "DATE",
                    b"IGNR" => "GENRE",
                    b"ICMT" => "COMMENT",
                    b"ITRK" | b"IPRT" => "TRACKNUMBER",
                    b"IMUS" | b"ICMS" => "COMPOSER",
                    _ => "",
                };
                if let Some(v) = d.get(p + 8..(p + 8 + len).min(end)).filter(|_| !key.is_empty()) {
                    let value = String::from_utf8_lossy(v).trim_matches('\0').trim().to_string();
                    if !value.is_empty() {
                        out.push(crate::core::meta::Tag { key: key.to_string(), value });
                    }
                }
                p += 8 + len + (len & 1);
            }
        }
        at = body.saturating_add(size).saturating_add(size & 1);
    }
    out
}

pub(crate) fn open(d: Vec<u8>) -> Result<Box<dyn FormatReader>> {
    if !sniff(&d) {
        return Err(Error::DecodeError("wav: missing riff/wave header"));
    }
    let tags = info_tags(&d);
    let mut at = 12;
    let mut fmt = None;
    while at + 8 <= d.len() {
        let id = &d[at..at + 4];
        let size = u32le(&d, at + 4) as usize;
        let body = at + 8;
        if id == b"fmt " {
            if size < 16 || body + 16 > d.len() {
                return Err(Error::DecodeError("wav: fmt chunk is too short"));
            }
            let mut tag = u16le(&d, body);
            let channels = u16le(&d, body + 2) as usize;
            let rate = u32le(&d, body + 4);
            let align = u16le(&d, body + 12) as usize;
            let bits = u16le(&d, body + 14) as u32;
            let mut layout = Channels::for_count(channels);
            if tag == 0xFFFE && size >= 40 && body + 40 <= d.len() {
                let mask = u32le(&d, body + 20);
                tag = u16le(&d, body + 24);
                let picked = MASK
                    .iter()
                    .enumerate()
                    .filter(|(i, _)| mask & (1 << i) != 0)
                    .fold(Position::empty(), |a, (_, p)| a | *p);
                if mask != 0 && picked.count() == channels {
                    layout = Channels::Positioned(picked);
                }
            }
            if channels == 0 || rate == 0 {
                return Err(Error::DecodeError("wav: no channels or no sample rate"));
            }
            let container = if align > 0 { (align / channels * 8) as u32 } else { bits.div_ceil(8) * 8 };
            let extra = (size >= 20 && body + size <= d.len() && u16le(&d, body + 16) as usize + 18 <= size)
                .then(|| d[body + 18..body + 18 + u16le(&d, body + 16) as usize].to_vec().into_boxed_slice());
            fmt = Some((tag, layout, rate, align.max(1), bits, container, extra));
        } else if id == b"data" {
            let (tag, layout, rate, align, bits, container, extra) =
                fmt.ok_or(Error::DecodeError("wav: data before fmt"))?;
            let id = codec(tag, container).ok_or(Error::Unsupported("wav: unsupported sample format"))?;
            let end = if size == u32::MAX as usize { d.len() } else { (body + size).min(d.len()) };
            let mut p = params(id, rate, layout, bits);
            let adpcm = id == CODEC_ID_ADPCM_MS || id == CODEC_ID_ADPCM_IMA_WAV;
            if adpcm {
                let ch = p.channels.as_ref().map_or(1, |c| c.count());
                let frames = crate::impls::adpcm::block_frames(id == CODEC_ID_ADPCM_MS, ch, align);
                p.frames_per_block = Some(frames);
                p.bits_per_coded_sample = Some(4);
                p.extra_data = extra;
                let r = PcmReader::new(INFO, p, d, body, end, align).with_blocks(frames).with_tags(tags);
                return Ok(Box::new(r));
            }
            return Ok(Box::new(PcmReader::new(INFO, p, d, body, end, align).with_tags(tags)));
        }
        at = body + size + (size & 1);
    }
    Err(Error::DecodeError("wav: no data chunk"))
}
