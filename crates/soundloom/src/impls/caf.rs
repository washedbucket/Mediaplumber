//! Core Audio Format (`.caf`): linear PCM, A-law, µ-law and Apple Lossless packets.

use crate::core::audio::Channels;
use crate::core::codecs::audio::well_known::*;
use crate::core::codecs::audio::{AudioCodecId, AudioCodecParameters};
use crate::core::errors::{Error, Result, SeekErrorKind};
use crate::core::formats::{FormatId, FormatInfo, FormatReader, Packet, Track};
use crate::core::units::TimeBase;
use crate::impls::pcm::{PcmReader, params, sample_bytes};

const INFO: FormatInfo = FormatInfo { format: FormatId::new(0x103), short_name: "caf", long_name: "Core Audio Format" };

pub(crate) fn sniff(d: &[u8]) -> bool {
    d.len() >= 8 && &d[..4] == b"caff"
}

fn be32(d: &[u8], at: usize) -> Option<u32> {
    Some(u32::from_be_bytes(d.get(at..at + 4)?.try_into().ok()?))
}

fn be64(d: &[u8], at: usize) -> Option<u64> {
    Some(u64::from_be_bytes(d.get(at..at + 8)?.try_into().ok()?))
}

/// One variable-length integer of a packet table: seven bits per byte, high bit set while more follow.
fn varint(d: &[u8], at: &mut usize) -> Option<u64> {
    let mut v = 0u64;
    for _ in 0..9 {
        let b = *d.get(*at)?;
        *at += 1;
        v = v << 7 | (b & 0x7f) as u64;
        if b & 0x80 == 0 {
            return Some(v);
        }
    }
    None
}

struct Desc {
    rate: f64,
    format: [u8; 4],
    flags: u32,
    bytes_per_packet: u32,
    frames_per_packet: u32,
    channels: u32,
    bits: u32,
}

fn pcm_codec(desc: &Desc) -> Option<AudioCodecId> {
    let float = desc.flags & 1 != 0;
    let little = desc.flags & 2 != 0;
    Some(match (&desc.format, float, desc.bits, little) {
        (b"lpcm", true, 32, true) => CODEC_ID_PCM_F32LE,
        (b"lpcm", true, 32, false) => CODEC_ID_PCM_F32BE,
        (b"lpcm", true, 64, true) => CODEC_ID_PCM_F64LE,
        (b"lpcm", true, 64, false) => CODEC_ID_PCM_F64BE,
        (b"lpcm", false, 8, _) => CODEC_ID_PCM_S8,
        (b"lpcm", false, 16, true) => CODEC_ID_PCM_S16LE,
        (b"lpcm", false, 16, false) => CODEC_ID_PCM_S16BE,
        (b"lpcm", false, 24, true) => CODEC_ID_PCM_S24LE,
        (b"lpcm", false, 24, false) => CODEC_ID_PCM_S24BE,
        (b"lpcm", false, 32, true) => CODEC_ID_PCM_S32LE,
        (b"lpcm", false, 32, false) => CODEC_ID_PCM_S32BE,
        (b"alaw", ..) => CODEC_ID_PCM_ALAW,
        (b"ulaw", ..) => CODEC_ID_PCM_MULAW,
        _ => return None,
    })
}

/// The ALAC magic cookie inside a CAF `kuki` chunk: the bytes after the `alac` atom's version and flags.
fn alac_cookie(kuki: &[u8]) -> Option<&[u8]> {
    let at = (0..kuki.len().saturating_sub(4))
        .find(|&i| &kuki[i..i + 4] == b"alac" && i >= 4 && be32(kuki, i - 4).is_some_and(|n| n >= 36))?;
    kuki.get(at + 8..)
}

pub(crate) fn open(d: Vec<u8>) -> Result<Box<dyn FormatReader>> {
    if !sniff(&d) {
        return Err(Error::DecodeError("caf: missing file header"));
    }
    let (mut desc, mut data, mut pakt, mut kuki) = (None, None, None, None);
    let mut at = 8;
    while at + 12 <= d.len() {
        let kind = &d[at..at + 4];
        let size = be64(&d, at + 4).unwrap_or(0) as i64;
        let body = at + 12;
        // A size of -1 on the last chunk means "to the end of the file".
        let end = if size < 0 { d.len() } else { (body + size as usize).min(d.len()) };
        match kind {
            b"desc" if end >= body + 32 => {
                desc = Some(Desc {
                    rate: f64::from_bits(be64(&d, body).unwrap_or(0)),
                    format: [d[body + 8], d[body + 9], d[body + 10], d[body + 11]],
                    flags: be32(&d, body + 12).unwrap_or(0),
                    bytes_per_packet: be32(&d, body + 16).unwrap_or(0),
                    frames_per_packet: be32(&d, body + 20).unwrap_or(0),
                    channels: be32(&d, body + 24).unwrap_or(0),
                    bits: be32(&d, body + 28).unwrap_or(0),
                });
            }
            b"data" if end >= body + 4 => data = Some((body + 4, end)),
            b"pakt" => pakt = Some(&d[body..end]),
            b"kuki" => kuki = Some(&d[body..end]),
            _ => {}
        }
        if end <= at {
            break;
        }
        at = end;
    }
    let desc = desc.ok_or(Error::DecodeError("caf: no desc chunk"))?;
    let (start, end) = data.ok_or(Error::DecodeError("caf: no data chunk"))?;
    let rate = desc.rate.round() as u32;
    if desc.channels == 0 || rate == 0 {
        return Err(Error::DecodeError("caf: no channels or no sample rate"));
    }
    let channels = desc.channels as usize;

    if let Some(codec) = pcm_codec(&desc) {
        let align = (desc.bytes_per_packet as usize).max(sample_bytes(codec).unwrap_or(1) * channels);
        let bits = if desc.bits == 0 { 8 } else { desc.bits };
        return Ok(Box::new(PcmReader::new(
            INFO,
            params(codec, rate, Channels::for_count(channels), bits),
            d,
            start,
            end,
            align,
        )));
    }

    if &desc.format == b"alac" {
        let cookie = alac_cookie(kuki.ok_or(Error::DecodeError("caf: ALAC needs a kuki chunk"))?)
            .ok_or(Error::DecodeError("caf: no alac atom in kuki"))?;
        let mut p = AudioCodecParameters::new();
        p.for_codec(CODEC_ID_ALAC).with_sample_rate(rate).with_channels(Channels::for_count(channels));
        p.with_bits_per_sample(*cookie.get(5).unwrap_or(&16) as u32);
        p.with_extra_data(cookie.to_vec().into_boxed_slice());
        // The packet table gives every packet's size (and its frame count when the frame count varies).
        let table = pakt.ok_or(Error::DecodeError("caf: ALAC needs a pakt chunk"))?;
        let count = be64(table, 0).ok_or(Error::DecodeError("caf: short pakt chunk"))? as usize;
        let mut cur = 24;
        let mut packets = Vec::new();
        let (mut offset, mut ts) = (start, 0u64);
        for _ in 0..count {
            let size = varint(table, &mut cur).ok_or(Error::DecodeError("caf: short pakt chunk"))? as usize;
            let frames = if desc.frames_per_packet == 0 {
                varint(table, &mut cur).ok_or(Error::DecodeError("caf: short pakt chunk"))?
            } else {
                desc.frames_per_packet as u64
            };
            if offset + size > end {
                break;
            }
            packets.push((offset, size, ts, frames));
            offset += size;
            ts += frames;
        }
        let mut track = Track::new(0);
        track.time_base = Some(TimeBase::new(1, rate));
        track.num_frames = Some(ts);
        track.codec_params = Some(p.into());
        return Ok(Box::new(CafPackets { tracks: vec![track], data: d, packets, next: 0 }));
    }
    Err(Error::Unsupported("caf: unsupported audio format"))
}

/// Packets located through the packet table: (offset, size, first frame, frames).
struct CafPackets {
    tracks: Vec<Track>,
    data: Vec<u8>,
    packets: Vec<(usize, usize, u64, u64)>,
    next: usize,
}

impl FormatReader for CafPackets {
    fn format_info(&self) -> &FormatInfo {
        &INFO
    }

    fn tracks(&self) -> &[Track] {
        &self.tracks
    }

    fn next_packet(&mut self) -> Result<Option<Packet>> {
        let Some(&(at, size, ts, frames)) = self.packets.get(self.next) else { return Ok(None) };
        self.next += 1;
        Ok(Some(Packet::new(0, ts, frames, &self.data[at..at + size])))
    }

    fn seek_ts(&mut self, _track_id: u32, ts: u64) -> Result<u64> {
        let at = self.packets.iter().rposition(|p| p.2 <= ts).ok_or(Error::SeekError(SeekErrorKind::OutOfRange))?;
        self.next = at;
        Ok(self.packets[at].2)
    }
}
