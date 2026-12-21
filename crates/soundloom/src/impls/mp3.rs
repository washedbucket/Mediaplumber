//! MPEG audio (MP1/MP2/MP3) frame headers and the raw `.mp3` container reader: skips ID3v2, finds frames by sync
//! word, hands out one frame per packet and reads the Xing/Info/LAME header for gapless information.

use crate::core::audio::Channels;
use crate::core::codecs::audio::AudioCodecParameters;
use crate::core::codecs::audio::well_known::*;
use crate::core::errors::{Error, Result, SeekErrorKind};
use crate::core::formats::{FormatId, FormatInfo, FormatReader, Packet, Track};
use crate::core::units::TimeBase;

const INFO: FormatInfo =
    FormatInfo { format: FormatId::new(0x300), short_name: "mp3", long_name: "MPEG Audio Layer 1/2/3 (raw)" };

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Version {
    V1,
    V2,
    V25,
}

/// A parsed four-byte frame header.
#[derive(Clone, Copy, Debug)]
pub(crate) struct Header {
    pub version: Version,
    pub layer: u8,
    pub bitrate: u32,
    pub rate: u32,
    /// Index into the nine-entry scale factor band tables: three per MPEG version.
    pub rate_idx: usize,
    /// 0 stereo, 1 joint stereo, 2 dual channel, 3 mono.
    pub mode: u8,
    pub mode_ext: u8,
    pub crc: bool,
    /// Frame length in bytes including the header.
    pub len: usize,
}

const BR_V1: [[u32; 14]; 3] = [
    [32, 64, 96, 128, 160, 192, 224, 256, 288, 320, 352, 384, 416, 448],
    [32, 48, 56, 64, 80, 96, 112, 128, 160, 192, 224, 256, 320, 384],
    [32, 40, 48, 56, 64, 80, 96, 112, 128, 160, 192, 224, 256, 320],
];
const BR_V2: [[u32; 14]; 3] = [
    [32, 48, 56, 64, 80, 96, 112, 128, 144, 160, 176, 192, 224, 256],
    [8, 16, 24, 32, 40, 48, 56, 64, 80, 96, 112, 128, 144, 160],
    [8, 16, 24, 32, 40, 48, 56, 64, 80, 96, 112, 128, 144, 160],
];

impl Header {
    pub fn parse(h: &[u8]) -> Option<Header> {
        if h.len() < 4 || h[0] != 0xff || h[1] & 0xe0 != 0xe0 {
            // free-format streams need the frame length from the next sync, which is not supported
            return None;
        }
        let version = match (h[1] >> 3) & 3 {
            3 => Version::V1,
            2 => Version::V2,
            0 => Version::V25,
            _ => return None,
        };
        let layer = match (h[1] >> 1) & 3 {
            3 => 1,
            2 => 2,
            1 => 3,
            _ => return None,
        };
        let br_idx = (h[2] >> 4) as usize;
        if br_idx == 0 || br_idx == 15 {
            return None;
        }
        let table = if version == Version::V1 { &BR_V1 } else { &BR_V2 };
        let bitrate = table[layer as usize - 1][br_idx - 1] * 1000;
        let base = match version {
            Version::V1 => [44_100, 48_000, 32_000],
            Version::V2 => [22_050, 24_000, 16_000],
            Version::V25 => [11_025, 12_000, 8_000],
        };
        let ri = ((h[2] >> 2) & 3) as usize;
        if ri == 3 {
            return None;
        }
        let rate = base[ri];
        let rate_idx = ri
            + match version {
                Version::V1 => 0,
                Version::V2 => 3,
                Version::V25 => 6,
            };
        let pad = ((h[2] >> 1) & 1) as usize;
        let len = match layer {
            1 => (12 * bitrate / rate) as usize * 4 + pad * 4,
            3 if version != Version::V1 => (72 * bitrate / rate) as usize + pad,
            _ => (144 * bitrate / rate) as usize + pad,
        };
        let mode = h[3] >> 6;
        Some(Header {
            version,
            layer,
            bitrate,
            rate,
            rate_idx,
            mode,
            mode_ext: (h[3] >> 4) & 3,
            crc: h[1] & 1 == 0,
            len,
        })
    }

    pub fn channels(&self) -> usize {
        if self.mode == 3 { 1 } else { 2 }
    }

    pub fn frames(&self) -> usize {
        match (self.layer, self.version) {
            (1, _) => 384,
            (3, Version::V1) | (2, _) => 1152,
            _ => 576,
        }
    }

    pub fn side_info_len(&self) -> usize {
        match (self.version == Version::V1, self.mode == 3) {
            (true, true) => 17,
            (true, false) => 32,
            (false, true) => 9,
            (false, false) => 17,
        }
    }

    fn same_stream(&self, o: &Header) -> bool {
        self.layer == o.layer && self.version == o.version && self.rate == o.rate
    }
}

/// Offset just past a leading ID3v2 tag, or 0.
fn skip_id3(d: &[u8]) -> usize {
    if d.len() >= 10 && &d[..3] == b"ID3" && d[6..10].iter().all(|b| b & 0x80 == 0) {
        let size = d[6..10].iter().fold(0usize, |a, b| a << 7 | *b as usize);
        return (10 + size + if d[5] & 0x10 != 0 { 10 } else { 0 }).min(d.len());
    }
    0
}

/// First frame at or after `from` (within `limit` bytes) that is followed by another frame of the same stream.
fn find_frame(d: &[u8], from: usize, limit: usize) -> Option<(usize, Header)> {
    let stop = d.len().saturating_sub(4).min(from.saturating_add(limit));
    (from..=stop).find_map(|i| {
        let h = Header::parse(&d[i..])?;
        let next = i + h.len;
        let ok = next + 4 > d.len() || Header::parse(&d[next..]).is_some_and(|n| n.same_stream(&h));
        ok.then_some((i, h))
    })
}

pub(crate) fn sniff(d: &[u8]) -> bool {
    let start = skip_id3(d);
    find_frame(d, start, 8192).is_some()
}

pub(crate) fn open(d: Vec<u8>) -> Result<Box<dyn FormatReader>> {
    let start = skip_id3(&d);
    let (first, h) = find_frame(&d, start, 1 << 20).ok_or(Error::DecodeError("mp3: no frame found"))?;
    let codec = match h.layer {
        1 => CODEC_ID_MP1,
        2 => CODEC_ID_MP2,
        _ => CODEC_ID_MP3,
    };
    let mut p = AudioCodecParameters::new();
    p.for_codec(codec).with_sample_rate(h.rate).with_channels(Channels::for_count(h.channels()));
    p.max_frames_per_packet = Some(h.frames() as u64);
    let mut track = Track::new(0);
    track.time_base = Some(TimeBase::new(1, h.rate));
    let mut pos = first;
    // The first frame of a VBR file is often an empty frame carrying a Xing/Info tag.
    if let Some(tag) = xing(&d[first..(first + h.len).min(d.len())], &h) {
        pos = first + h.len;
        track.num_frames = tag.frames.map(|f| f * h.frames() as u64);
        if let Some((delay, pad)) = tag.gapless {
            track.delay = Some(delay);
            track.padding = Some(pad);
            track.num_frames = track.num_frames.map(|n| n.saturating_sub((delay + pad) as u64));
        }
    } else {
        // Current limit: the frame count of a file without a Xing tag is not scanned, upgrade to a header-only pass
        // when callers need an exact duration up front.
        track.num_frames = None;
    }
    track.codec_params = Some(p.into());
    Ok(Box::new(MpaReader { tracks: vec![track], tags: super::tags::id3v2(&d), data: d, pos, first: pos, ts: 0 }))
}

struct XingTag {
    frames: Option<u64>,
    gapless: Option<(u32, u32)>,
}

fn xing(frame: &[u8], h: &Header) -> Option<XingTag> {
    let at = 4 + if h.crc { 2 } else { 0 } + h.side_info_len();
    let t = frame.get(at..)?;
    if t.len() < 8 || !(&t[..4] == b"Xing" || &t[..4] == b"Info") {
        return None;
    }
    let flags = u32::from_be_bytes([t[4], t[5], t[6], t[7]]);
    let mut o = 8;
    let frames =
        (flags & 1 != 0 && t.len() >= o + 4).then(|| u32::from_be_bytes([t[o], t[o + 1], t[o + 2], t[o + 3]]) as u64);
    for (bit, size) in [(1, 4), (2, 4), (4, 100), (8, 4)] {
        if flags & bit != 0 {
            o += size;
        }
    }
    // LAME extension: 9 bytes of version, then 12 bytes before the delay and padding words.
    let gapless = t
        .get(o + 21..o + 24)
        .filter(|_| {
            t.len() >= o + 4
                && (&t[o..o + 4] == b"LAME"
                    || &t[o..o + 4] == b"Lavf"
                    || &t[o..o + 4] == b"Lavc"
                    || &t[o..o + 4] == b"Casc")
        })
        .map(|b| {
            let delay = (b[0] as u32) << 4 | (b[1] as u32) >> 4;
            let pad = ((b[1] as u32) & 15) << 8 | b[2] as u32;
            // The decoder adds 528 + 1 samples of its own delay.
            (delay + 529, pad.saturating_sub(529))
        });
    Some(XingTag { frames, gapless })
}

struct MpaReader {
    tracks: Vec<Track>,
    tags: Vec<crate::core::meta::Tag>,
    data: Vec<u8>,
    pos: usize,
    first: usize,
    ts: u64,
}

impl FormatReader for MpaReader {
    fn format_info(&self) -> &FormatInfo {
        &INFO
    }

    fn tracks(&self) -> &[Track] {
        &self.tracks
    }

    fn metadata(&self) -> &[crate::core::meta::Tag] {
        &self.tags
    }

    fn seek_ts(&mut self, _track_id: u32, ts: u64) -> Result<u64> {
        // Current limit: walks frames from the start, and the bit reservoir of the landing frame is empty so its first
        // granule is silence; upgrade by landing two frames early and discarding their output.
        (self.pos, self.ts) = (self.first, 0);
        loop {
            let (pos, at) = (self.pos, self.ts);
            match self.next_packet()? {
                Some(p) if at + p.dur > ts => {
                    (self.pos, self.ts) = (pos, at);
                    return Ok(at);
                }
                Some(_) => {}
                None => {
                    (self.pos, self.ts) = (pos, at);
                    return Err(Error::SeekError(SeekErrorKind::OutOfRange));
                }
            }
        }
    }

    fn next_packet(&mut self) -> Result<Option<Packet>> {
        let Some((at, h)) = find_frame(&self.data, self.pos, usize::MAX) else { return Ok(None) };
        let end = at + h.len;
        if end > self.data.len() {
            // a truncated last frame cannot be decoded
            return Ok(None);
        }
        self.pos = end;
        let dur = h.frames() as u64;
        let p = Packet::new(0, self.ts, dur, &self.data[at..end]);
        self.ts += dur;
        Ok(Some(p))
    }
}
