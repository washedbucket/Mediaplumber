//! Matroska and WebM: reads the tracks and every (Simple)Block of the clusters, including laced blocks, and hands out
//! the frames in file order. Title and SimpleTags are exposed as metadata; seeking is exact because every frame is
//! indexed up front, so Cues are not needed. Audio tracks with Vorbis, Opus, AAC, MP3, FLAC, ALAC or PCM are recognized.

use crate::core::audio::Channels;
use crate::core::codecs::audio::AudioCodecParameters;
use crate::core::codecs::audio::well_known::*;
use crate::core::errors::{Error, Result, SeekErrorKind};
use crate::core::formats::{FormatId, FormatInfo, FormatReader, Packet, Track};
use crate::core::meta::Tag;
use crate::core::units::TimeBase;
use crate::impls::mp4::parse_asc;

const INFO: FormatInfo =
    FormatInfo { format: FormatId::new(0x600), short_name: "matroska", long_name: "Matroska / WebM" };

const SEGMENT: u32 = 0x1853_8067;
const INFO_ID: u32 = 0x1549_A966;
const TRACKS: u32 = 0x1654_AE6B;
const TAGS: u32 = 0x1254_C367;
const CLUSTER: u32 = 0x1F43_B675;
/// Top level elements that end a cluster of unknown size.
const LEVEL1: [u32; 8] = [CLUSTER, 0x1C53_BB6B, 0x1254_C367, 0x1043_A770, 0x1941_A469, 0x114D_9B74, INFO_ID, TRACKS];

pub(crate) fn sniff(d: &[u8]) -> bool {
    d.starts_with(&[0x1a, 0x45, 0xdf, 0xa3])
}

fn vint(d: &[u8], at: &mut usize, keep_marker: bool) -> Option<(u64, bool)> {
    let first = *d.get(*at)?;
    let len = first.leading_zeros() as usize + 1;
    if len > 8 || *at + len > d.len() {
        return None;
    }
    let mut v = if keep_marker { first as u64 } else { (first as u64) & ((1 << (8 - len)) - 1) };
    let mut all_ones = (first as u64 | !((1u64 << (8 - len)) - 1) & 0xff) == 0xff;
    for i in 1..len {
        let b = d[*at + i];
        v = v << 8 | b as u64;
        all_ones &= b == 0xff;
    }
    *at += len;
    Some((v, all_ones))
}

struct El<'a> {
    id: u32,
    body: &'a [u8],
}

fn elements(d: &[u8]) -> Vec<El<'_>> {
    let mut out = Vec::new();
    let mut at = 0;
    while at < d.len() {
        let Some((id, _)) = vint(d, &mut at, true) else { break };
        let Some((size, unknown)) = vint(d, &mut at, false) else { break };
        let start = at;
        let end = if unknown && id as u32 == SEGMENT {
            d.len()
        } else if unknown {
            // Unknown size: runs to the next top level element (or the end of the data).
            let mut p = start;
            loop {
                let mut q = p;
                let Some((cid, _)) = vint(d, &mut q, true) else { break d.len() };
                if p > start && LEVEL1.contains(&(cid as u32)) {
                    break p;
                }
                let Some((sz, unk)) = vint(d, &mut q, false) else { break d.len() };
                if unk {
                    break d.len();
                }
                p = (q + sz as usize).min(d.len());
                if p >= d.len() {
                    break d.len();
                }
            }
        } else {
            (start + size as usize).min(d.len())
        };
        out.push(El { id: id as u32, body: &d[start..end] });
        at = end;
    }
    out
}

fn uint(b: &[u8]) -> u64 {
    b.iter().fold(0, |a, &x| a << 8 | x as u64)
}

fn float(b: &[u8]) -> f64 {
    match b.len() {
        4 => f32::from_be_bytes(b.try_into().unwrap()) as f64,
        8 => f64::from_be_bytes(b.try_into().unwrap()),
        _ => 0.0,
    }
}

struct Frame {
    track: u32,
    pts: u64,
    dur: u64,
    data: Vec<u8>,
}

pub(crate) fn open(d: Vec<u8>) -> Result<Box<dyn FormatReader>> {
    let top = elements(&d);
    let seg = top.iter().find(|e| e.id == SEGMENT).ok_or(Error::DecodeError("mkv: no segment"))?;
    let mut timescale = 1_000_000u64;
    let mut tracks: Vec<(u64, Track)> = Vec::new();
    let mut frames: Vec<Frame> = Vec::new();
    let mut tags: Vec<Tag> = Vec::new();
    let children = elements(seg.body);
    for e in &children {
        if e.id == INFO_ID {
            for i in elements(e.body) {
                if i.id == 0x2A_D7B1 {
                    timescale = uint(i.body).max(1);
                }
                if i.id == 0x7BA9 {
                    tags.push(Tag { key: "TITLE".into(), value: String::from_utf8_lossy(i.body).into_owned() });
                }
            }
        }
    }
    for e in &children {
        match e.id {
            TRACKS => {
                for t in elements(e.body).into_iter().filter(|t| t.id == 0xAE) {
                    if let Some(entry) = read_track(&t, tracks.len() as u32, timescale) {
                        tracks.push(entry);
                    }
                }
            }
            CLUSTER => read_cluster(e.body, &tracks, &mut frames),
            TAGS => simple_tags(e.body, &mut tags),
            _ => {}
        }
    }
    if tracks.is_empty() {
        return Err(Error::Unsupported("mkv: no audio track with a supported codec"));
    }
    Ok(Box::new(MkvReader { tracks: tracks.into_iter().map(|(_, t)| t).collect(), frames, next: 0, tags }))
}

/// Collects every SimpleTag (name and string) below a Tags element, at any nesting depth.
fn simple_tags(body: &[u8], out: &mut Vec<Tag>) {
    for e in elements(body) {
        match e.id {
            0x7373 => simple_tags(e.body, out),
            0x67C8 => {
                let (mut name, mut value, mut nested) = (None, None, false);
                for f in elements(e.body) {
                    match f.id {
                        0x45A3 => name = Some(String::from_utf8_lossy(f.body).into_owned()),
                        0x4487 => value = Some(String::from_utf8_lossy(f.body).into_owned()),
                        0x67C8 => nested = true,
                        _ => {}
                    }
                }
                if nested {
                    simple_tags(e.body, out);
                }
                if let (Some(key), Some(value)) = (name, value) {
                    out.push(Tag { key: key.to_uppercase(), value });
                }
            }
            _ => {}
        }
    }
}

fn read_track(t: &El, id: u32, timescale: u64) -> Option<(u64, Track)> {
    let (mut number, mut kind, mut codec, mut private) = (0, 0, String::new(), Vec::new());
    let (mut rate, mut channels, mut bits) = (8000.0, 1u64, 0u64);
    for e in elements(t.body) {
        match e.id {
            0xD7 => number = uint(e.body),
            0x83 => kind = uint(e.body),
            0x86 => codec = String::from_utf8_lossy(e.body).into_owned(),
            0x63A2 => private = e.body.to_vec(),
            0xE1 => {
                for a in elements(e.body) {
                    match a.id {
                        0xB5 => rate = float(a.body),
                        0x9F => channels = uint(a.body),
                        0x6264 => bits = uint(a.body),
                        _ => {}
                    }
                }
            }
            _ => {}
        }
    }
    if kind != 2 {
        return None;
    }
    let mut p = AudioCodecParameters::new();
    let ch = Channels::for_count(channels.max(1) as usize);
    match codec.as_str() {
        "A_VORBIS" => {
            // Xiph lacing: packet count - 1, the lengths of all but the last packet, then the packets.
            let count = *private.first()? as usize + 1;
            let mut at = 1;
            let mut lens = Vec::new();
            for _ in 0..count - 1 {
                let mut n = 0usize;
                loop {
                    let b = *private.get(at)? as usize;
                    at += 1;
                    n += b;
                    if b != 255 {
                        break;
                    }
                }
                lens.push(n);
            }
            let mut extra = Vec::new();
            for n in lens {
                extra.extend_from_slice(&(n as u32).to_be_bytes());
                extra.extend_from_slice(private.get(at..at + n)?);
                at += n;
            }
            let rest = private.get(at..)?;
            extra.extend_from_slice(&(rest.len() as u32).to_be_bytes());
            extra.extend_from_slice(rest);
            p.for_codec(CODEC_ID_VORBIS)
                .with_sample_rate(rate as u32)
                .with_channels(ch)
                .with_extra_data(extra.into_boxed_slice());
        }
        "A_OPUS" => {
            super::opus::head(&private)?;
            p.for_codec(CODEC_ID_OPUS)
                .with_sample_rate(48000)
                .with_channels(ch)
                .with_extra_data(private.into_boxed_slice());
        }
        c if c.starts_with("A_AAC") => {
            let asc = parse_asc(&private)?;
            p.for_codec(CODEC_ID_AAC)
                .with_sample_rate(asc.rate)
                .with_channels(Channels::for_count(asc.channels))
                .with_extra_data(private.into_boxed_slice());
            p.profile = Some(asc.object as u16);
        }
        c if c.starts_with("A_MPEG/L3") => {
            p.for_codec(CODEC_ID_MP3).with_sample_rate(rate as u32).with_channels(ch);
        }
        "A_FLAC" => {
            let info = private.get(8..42)?;
            p.for_codec(CODEC_ID_FLAC)
                .with_sample_rate(rate as u32)
                .with_channels(ch)
                .with_bits_per_sample(bits as u32)
                .with_extra_data(info.to_vec().into_boxed_slice());
        }
        "A_ALAC" => {
            let cookie = if private.len() >= 36 && &private[4..8] == b"alac" { &private[12..] } else { &private[..] };
            p.for_codec(CODEC_ID_ALAC)
                .with_sample_rate(rate as u32)
                .with_channels(ch)
                .with_extra_data(cookie.to_vec().into_boxed_slice());
        }
        "A_PCM/INT/LIT" => {
            let id = match bits {
                8 => CODEC_ID_PCM_U8,
                16 => CODEC_ID_PCM_S16LE,
                24 => CODEC_ID_PCM_S24LE,
                32 => CODEC_ID_PCM_S32LE,
                _ => return None,
            };
            p.for_codec(id).with_sample_rate(rate as u32).with_channels(ch).with_bits_per_sample(bits as u32);
        }
        "A_PCM/FLOAT/IEEE" => {
            p.for_codec(if bits == 64 { CODEC_ID_PCM_F64LE } else { CODEC_ID_PCM_F32LE })
                .with_sample_rate(rate as u32)
                .with_channels(ch)
                .with_bits_per_sample(bits.max(32) as u32);
        }
        _ => return None,
    }
    let mut track = Track::new(id);
    track.time_base = Some(TimeBase::new(timescale.min(u32::MAX as u64) as u32, 1_000_000_000));
    track.codec_params = Some(p.into());
    Some((number, track))
}

fn read_cluster(body: &[u8], tracks: &[(u64, Track)], out: &mut Vec<Frame>) {
    let mut base = 0u64;
    for e in elements(body) {
        match e.id {
            0xE7 => base = uint(e.body),
            0xA3 => block(e.body, base, 0, tracks, out),
            0xA0 => {
                let (mut dur, mut data) = (0, None);
                for g in elements(e.body) {
                    match g.id {
                        0x9B => dur = uint(g.body),
                        0xA1 => data = Some(g.body),
                        _ => {}
                    }
                }
                if let Some(b) = data {
                    block(b, base, dur, tracks, out);
                }
            }
            _ => {}
        }
    }
}

fn block(b: &[u8], cluster_tc: u64, dur: u64, tracks: &[(u64, Track)], out: &mut Vec<Frame>) {
    let mut at = 0;
    let Some((number, _)) = vint(b, &mut at, false) else { return };
    let Some(index) = tracks.iter().position(|(n, _)| *n == number) else { return };
    if b.len() < at + 3 {
        return;
    }
    let rel = i16::from_be_bytes([b[at], b[at + 1]]) as i64;
    let flags = b[at + 2];
    at += 3;
    let pts = (cluster_tc as i64 + rel).max(0) as u64;
    let track = tracks[index].1.id;
    let lacing = (flags >> 1) & 3;
    let sizes: Vec<usize> = if lacing == 0 {
        vec![b.len() - at]
    } else {
        let Some(&n) = b.get(at) else { return };
        let n = n as usize + 1;
        at += 1;
        let mut sizes = Vec::new();
        match lacing {
            1 => {
                for _ in 0..n - 1 {
                    let mut s = 0usize;
                    loop {
                        let Some(&v) = b.get(at) else { return };
                        at += 1;
                        s += v as usize;
                        if v != 255 {
                            break;
                        }
                    }
                    sizes.push(s);
                }
            }
            3 => {
                let Some((first, _)) = vint(b, &mut at, false) else { return };
                sizes.push(first as usize);
                for _ in 1..n - 1 {
                    let start = at;
                    let Some((raw, _)) = vint(b, &mut at, false) else { return };
                    let len = at - start;
                    let delta = raw as i64 - ((1i64 << (7 * len - 1)) - 1);
                    let prev = *sizes.last().unwrap() as i64;
                    sizes.push((prev + delta).max(0) as usize);
                }
            }
            _ => {
                let each = (b.len() - at) / n;
                sizes = vec![each; n - 1];
            }
        }
        let used: usize = sizes.iter().sum();
        if b.len() < at + used {
            return;
        }
        sizes.push(b.len() - at - used);
        sizes
    };
    for s in sizes {
        let Some(data) = b.get(at..at + s) else { return };
        out.push(Frame { track, pts, dur, data: data.to_vec() });
        at += s;
    }
}

struct MkvReader {
    tracks: Vec<Track>,
    frames: Vec<Frame>,
    next: usize,
    tags: Vec<Tag>,
}

impl FormatReader for MkvReader {
    fn format_info(&self) -> &FormatInfo {
        &INFO
    }

    fn tracks(&self) -> &[Track] {
        &self.tracks
    }

    fn metadata(&self) -> &[Tag] {
        &self.tags
    }

    fn seek_ts(&mut self, track_id: u32, ts: u64) -> Result<u64> {
        let at = self
            .frames
            .iter()
            .rposition(|f| f.track == track_id && f.pts <= ts)
            .or_else(|| self.frames.iter().position(|f| f.track == track_id))
            .ok_or(Error::SeekError(SeekErrorKind::OutOfRange))?;
        self.next = at;
        Ok(self.frames[at].pts)
    }

    fn next_packet(&mut self) -> Result<Option<Packet>> {
        let Some(f) = self.frames.get(self.next) else { return Ok(None) };
        self.next += 1;
        Ok(Some(Packet::new(f.track, f.pts, f.dur, &f.data[..])))
    }
}
