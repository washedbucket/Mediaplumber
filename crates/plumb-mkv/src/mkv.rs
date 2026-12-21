//! Matroska and WebM (.mkv, .webm, .mka): a demuxer that reads the track list (codec, size, sample rate, codec
//! private data) and every frame with its time and keyframe flag, through SimpleBlocks and BlockGroups with all four
//! lacing modes and clusters of unknown size; and a muxer that writes tracks and frames back, clustered at keyframes.

use crate::core::{MediaError, Result};

const EBML: u32 = 0x1A45DFA3;
const DOC_TYPE: u32 = 0x4282;
const SEGMENT: u32 = 0x18538067;
const INFO: u32 = 0x1549A966;
const TIMESCALE: u32 = 0x2AD7B1;
const DURATION: u32 = 0x4489;
const MUXING_APP: u32 = 0x4D80;
const WRITING_APP: u32 = 0x5741;
const TRACKS: u32 = 0x1654AE6B;
const TRACK_ENTRY: u32 = 0xAE;
const TRACK_NUMBER: u32 = 0xD7;
const TRACK_UID: u32 = 0x73C5;
const TRACK_TYPE: u32 = 0x83;
const CODEC_ID: u32 = 0x86;
const CODEC_PRIVATE: u32 = 0x63A2;
const DEFAULT_DURATION: u32 = 0x23E383;
const LANGUAGE: u32 = 0x22B59C;
const NAME: u32 = 0x536E;
const VIDEO: u32 = 0xE0;
const PIXEL_WIDTH: u32 = 0xB0;
const PIXEL_HEIGHT: u32 = 0xBA;
const AUDIO: u32 = 0xE1;
const SAMPLING: u32 = 0xB5;
const CHANNELS: u32 = 0x9F;
const BIT_DEPTH: u32 = 0x6264;
const CLUSTER: u32 = 0x1F43B675;
const TIMECODE: u32 = 0xE7;
const SIMPLE_BLOCK: u32 = 0xA3;
const BLOCK_GROUP: u32 = 0xA0;
const BLOCK: u32 = 0xA1;
const BLOCK_DURATION: u32 = 0x9B;
const REFERENCE_BLOCK: u32 = 0xFB;
const TOP_LEVEL: [u32; 7] = [CLUSTER, 0x1C53BB6B, 0x1941A469, 0x1043A770, 0x1254C367, 0x114D9B74, TRACKS];

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    Video,
    Audio,
    Subtitle,
    Other,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Track {
    pub number: u64,
    pub kind: Kind,
    pub codec: String,
    pub private: Vec<u8>,
    pub width: u32,
    pub height: u32,
    pub sample_rate: f64,
    pub channels: u32,
    pub bit_depth: u32,
    pub language: String,
    pub name: String,
    /// Nanoseconds per frame, when the file says.
    pub default_duration: u64,
}

impl Default for Track {
    fn default() -> Self {
        Self {
            number: 0,
            kind: Kind::Other,
            codec: String::new(),
            private: Vec::new(),
            width: 0,
            height: 0,
            sample_rate: 0.0,
            channels: 0,
            bit_depth: 0,
            language: "und".into(),
            name: String::new(),
            default_duration: 0,
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct Frame {
    pub track: u64,
    /// Presentation time in nanoseconds.
    pub time: i64,
    pub keyframe: bool,
    pub data: Vec<u8>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Matroska {
    pub doc_type: String,
    /// Nanoseconds per timecode tick (1 000 000 by default: millisecond ticks).
    pub timescale: u64,
    /// Seconds.
    pub duration: f64,
    pub tracks: Vec<Track>,
    pub frames: Vec<Frame>,
}

fn err(s: &str) -> MediaError {
    MediaError::Format(format!("Matroska: {s}"))
}

/// An element ID with its length marker kept, as the spec writes them.
fn read_id(d: &[u8], at: &mut usize) -> Result<u32> {
    let first = *d.get(*at).ok_or_else(|| err("ends inside an element ID"))?;
    let len = first.leading_zeros() as usize + 1;
    if len > 4 {
        return Err(err("bad element ID"));
    }
    let bytes = d.get(*at..*at + len).ok_or_else(|| err("ends inside an element ID"))?;
    *at += len;
    Ok(bytes.iter().fold(0u32, |a, b| (a << 8) | *b as u32))
}

/// A size; `None` means unknown (all value bits set).
fn read_size(d: &[u8], at: &mut usize) -> Result<Option<u64>> {
    let first = *d.get(*at).ok_or_else(|| err("ends inside a size"))?;
    let len = first.leading_zeros() as usize + 1;
    if len > 8 {
        return Err(err("bad size"));
    }
    let bytes = d.get(*at..*at + len).ok_or_else(|| err("ends inside a size"))?;
    *at += len;
    let mut v = (first as u64) & (0xFF >> len);
    for b in &bytes[1..] {
        v = (v << 8) | *b as u64;
    }
    Ok(if v == (1u64 << (7 * len)) - 1 { None } else { Some(v) })
}

fn vint(d: &[u8], at: &mut usize) -> Result<u64> {
    read_size(d, at)?.ok_or_else(|| err("reserved value"))
}

fn uint(b: &[u8]) -> u64 {
    b.iter().take(8).fold(0u64, |a, x| (a << 8) | *x as u64)
}

fn float(b: &[u8]) -> f64 {
    match b.len() {
        4 => f32::from_be_bytes([b[0], b[1], b[2], b[3]]) as f64,
        8 => f64::from_be_bytes([b[0], b[1], b[2], b[3], b[4], b[5], b[6], b[7]]),
        _ => 0.0,
    }
}

fn string(b: &[u8]) -> String {
    String::from_utf8_lossy(b).trim_end_matches('\0').to_string()
}

/// Calls `f(id, body)` for each child in `d`, stopping at the end or at an unknown-size element (whose remaining
/// children are then read as if they were siblings, which is how such clusters are laid out).
fn children(d: &[u8], mut f: impl FnMut(u32, &[u8]) -> Result<()>) -> Result<()> {
    let mut at = 0;
    while at < d.len() {
        let id = read_id(d, &mut at)?;
        let size = read_size(d, &mut at)?;
        match size {
            Some(n) => {
                let end = (at + n as usize).min(d.len());
                f(id, &d[at..end])?;
                at = end;
            }
            None => {
                // Unknown size: the element runs until the next top-level element or the end.
                let mut end = at;
                let mut probe = at;
                while probe < d.len() {
                    let start = probe;
                    let Ok(cid) = read_id(d, &mut probe) else { break };
                    if TOP_LEVEL.contains(&cid) && cid != id || (cid == id && start != at) {
                        end = start;
                        break;
                    }
                    let Ok(Some(n)) = read_size(d, &mut probe) else {
                        end = d.len();
                        break;
                    };
                    probe += n as usize;
                    end = probe.min(d.len());
                }
                f(id, &d[at..end])?;
                at = end;
            }
        }
    }
    Ok(())
}

fn parse_track(body: &[u8]) -> Result<Track> {
    let mut t = Track::default();
    children(body, |id, b| {
        match id {
            TRACK_NUMBER => t.number = uint(b),
            TRACK_TYPE => {
                t.kind = match uint(b) {
                    1 => Kind::Video,
                    2 => Kind::Audio,
                    0x11 => Kind::Subtitle,
                    _ => Kind::Other,
                }
            }
            CODEC_ID => t.codec = string(b),
            CODEC_PRIVATE => t.private = b.to_vec(),
            DEFAULT_DURATION => t.default_duration = uint(b),
            LANGUAGE => t.language = string(b),
            NAME => t.name = string(b),
            VIDEO => children(b, |id, b| {
                match id {
                    PIXEL_WIDTH => t.width = uint(b) as u32,
                    PIXEL_HEIGHT => t.height = uint(b) as u32,
                    _ => {}
                }
                Ok(())
            })?,
            AUDIO => children(b, |id, b| {
                match id {
                    SAMPLING => t.sample_rate = float(b),
                    CHANNELS => t.channels = uint(b) as u32,
                    BIT_DEPTH => t.bit_depth = uint(b) as u32,
                    _ => {}
                }
                Ok(())
            })?,
            _ => {}
        }
        Ok(())
    })?;
    if t.channels == 0 && t.kind == Kind::Audio {
        t.channels = 1;
    }
    if t.sample_rate == 0.0 && t.kind == Kind::Audio {
        t.sample_rate = 8000.0;
    }
    Ok(t)
}

/// Splits a block's payload into its laced frames.
fn unlace(d: &[u8], lacing: u8) -> Result<Vec<&[u8]>> {
    if lacing == 0 {
        return Ok(vec![d]);
    }
    let count = *d.first().ok_or_else(|| err("empty laced block"))? as usize + 1;
    let mut at = 1;
    let mut sizes = Vec::with_capacity(count);
    match lacing {
        1 => {
            for _ in 0..count - 1 {
                let mut n = 0usize;
                loop {
                    let b = *d.get(at).ok_or_else(|| err("bad Xiph lacing"))?;
                    at += 1;
                    n += b as usize;
                    if b != 255 {
                        break;
                    }
                }
                sizes.push(n);
            }
        }
        3 => {
            let first = vint(d, &mut at)? as i64;
            sizes.push(first as usize);
            let mut prev = first;
            for _ in 1..count - 1 {
                let start = at;
                let raw = vint(d, &mut at)? as i64;
                let len = at - start;
                let bias = (1i64 << (7 * len - 1)) - 1;
                prev += raw - bias;
                if prev < 0 {
                    return Err(err("bad EBML lacing"));
                }
                sizes.push(prev as usize);
            }
        }
        2 => {
            let each = (d.len() - 1) / count;
            sizes = vec![each; count - 1];
        }
        _ => unreachable!(),
    }
    let used: usize = sizes.iter().sum();
    if at + used > d.len() {
        return Err(err("laced frames overrun the block"));
    }
    sizes.push(d.len() - at - used);
    let mut out = Vec::with_capacity(count);
    for s in sizes {
        out.push(&d[at..at + s]);
        at += s;
    }
    Ok(out)
}

fn block(
    d: &[u8],
    cluster_time: i64,
    timescale: u64,
    simple: bool,
    keyframe_hint: bool,
    tracks: &[Track],
    out: &mut Vec<Frame>,
) -> Result<()> {
    let mut at = 0;
    let track = vint(d, &mut at)?;
    let rel = i16::from_be_bytes([
        *d.get(at).ok_or_else(|| err("short block"))?,
        *d.get(at + 1).ok_or_else(|| err("short block"))?,
    ]) as i64;
    let flags = *d.get(at + 2).ok_or_else(|| err("short block"))?;
    at += 3;
    let keyframe = if simple { flags & 0x80 != 0 } else { keyframe_hint };
    let lacing = (flags >> 1) & 3;
    let frames = unlace(&d[at..], lacing)?;
    let step = tracks.iter().find(|t| t.number == track).map(|t| t.default_duration as i64).unwrap_or(0);
    let base = (cluster_time + rel) * timescale as i64;
    for (i, f) in frames.into_iter().enumerate() {
        out.push(Frame {
            track,
            time: base + step * i as i64,
            keyframe: keyframe && i == 0 || keyframe && lacing != 0,
            data: f.to_vec(),
        });
    }
    Ok(())
}

/// Reads a whole Matroska or WebM file.
pub fn read(data: &[u8]) -> Result<Matroska> {
    let mut m = Matroska {
        doc_type: "matroska".into(),
        timescale: 1_000_000,
        duration: 0.0,
        tracks: Vec::new(),
        frames: Vec::new(),
    };
    let mut found_segment = false;
    let mut duration_ticks = 0.0;
    children(data, |id, body| {
        match id {
            EBML => children(body, |id, b| {
                if id == DOC_TYPE {
                    m.doc_type = string(b);
                }
                Ok(())
            })?,
            SEGMENT => {
                found_segment = true;
                children(body, |id, b| {
                    match id {
                        INFO => children(b, |id, b| {
                            match id {
                                TIMESCALE => m.timescale = uint(b).max(1),
                                DURATION => duration_ticks = float(b),
                                _ => {}
                            }
                            Ok(())
                        })?,
                        TRACKS => children(b, |id, b| {
                            if id == TRACK_ENTRY {
                                m.tracks.push(parse_track(b)?);
                            }
                            Ok(())
                        })?,
                        CLUSTER => {
                            let mut time = 0i64;
                            let (scale, tracks) = (m.timescale, m.tracks.clone());
                            let frames = &mut m.frames;
                            children(b, |id, b| {
                                match id {
                                    TIMECODE => time = uint(b) as i64,
                                    SIMPLE_BLOCK => block(b, time, scale, true, false, &tracks, frames)?,
                                    BLOCK_GROUP => {
                                        let mut payload = None;
                                        let mut referenced = false;
                                        children(b, |id, b| {
                                            match id {
                                                BLOCK => payload = Some(b.to_vec()),
                                                REFERENCE_BLOCK => referenced = true,
                                                BLOCK_DURATION => {}
                                                _ => {}
                                            }
                                            Ok(())
                                        })?;
                                        if let Some(p) = payload {
                                            block(&p, time, scale, false, !referenced, &tracks, frames)?;
                                        }
                                    }
                                    _ => {}
                                }
                                Ok(())
                            })?;
                        }
                        _ => {}
                    }
                    Ok(())
                })?;
            }
            _ => {}
        }
        Ok(())
    })?;
    if !found_segment {
        return Err(err("no Segment; not a Matroska file"));
    }
    m.duration = duration_ticks * m.timescale as f64 / 1e9;
    if m.duration == 0.0 {
        m.duration = m.frames.iter().map(|f| f.time).max().unwrap_or(0) as f64 / 1e9;
    }
    Ok(m)
}

/// --- muxer -----------------------------------------------------------------------------------
fn put_id(out: &mut Vec<u8>, id: u32) {
    let bytes = id.to_be_bytes();
    let skip = bytes.iter().position(|b| *b != 0).unwrap_or(3);
    out.extend_from_slice(&bytes[skip..]);
}

fn put_size(out: &mut Vec<u8>, n: u64) {
    let mut len = 1;
    while len < 8 && n >= (1u64 << (7 * len)) - 1 {
        len += 1;
    }
    let v = n | (1u64 << (7 * len));
    out.extend_from_slice(&v.to_be_bytes()[8 - len..]);
}

fn element(out: &mut Vec<u8>, id: u32, body: &[u8]) {
    put_id(out, id);
    put_size(out, body.len() as u64);
    out.extend_from_slice(body);
}

fn uint_bytes(v: u64) -> Vec<u8> {
    let b = v.to_be_bytes();
    let skip = b.iter().position(|x| *x != 0).unwrap_or(7);
    b[skip..].to_vec()
}

/// Writes tracks and frames (frames in any order; they are sorted by time) as Matroska, or WebM when `doc_type` is
/// "webm".
pub fn write(m: &Matroska) -> Result<Vec<u8>> {
    let mut out = Vec::new();
    let mut header = Vec::new();
    element(&mut header, 0x4286, &[1]);
    element(&mut header, 0x42F7, &[1]);
    element(&mut header, 0x42F2, &[4]);
    element(&mut header, 0x42F3, &[8]);
    element(&mut header, DOC_TYPE, m.doc_type.as_bytes());
    element(&mut header, 0x4287, &[4]);
    element(&mut header, 0x4285, &[2]);
    element(&mut out, EBML, &header);

    let scale = m.timescale.max(1);
    let mut segment = Vec::new();
    let mut info = Vec::new();
    element(&mut info, TIMESCALE, &uint_bytes(scale));
    let end = m.frames.iter().map(|f| f.time).max().unwrap_or(0) as f64;
    element(&mut info, DURATION, &((m.duration * 1e9).max(end) / scale as f64).to_be_bytes());
    element(&mut info, MUXING_APP, b"rust-media-framework");
    element(&mut info, WRITING_APP, b"rust-media-framework");
    element(&mut segment, INFO, &info);

    let mut tracks = Vec::new();
    for t in &m.tracks {
        let mut e = Vec::new();
        element(&mut e, TRACK_NUMBER, &uint_bytes(t.number));
        element(&mut e, TRACK_UID, &uint_bytes(t.number));
        element(
            &mut e,
            TRACK_TYPE,
            &[match t.kind {
                Kind::Video => 1,
                Kind::Audio => 2,
                Kind::Subtitle => 0x11,
                Kind::Other => 0x20,
            }],
        );
        element(&mut e, CODEC_ID, t.codec.as_bytes());
        if !t.private.is_empty() {
            element(&mut e, CODEC_PRIVATE, &t.private);
        }
        if t.default_duration > 0 {
            element(&mut e, DEFAULT_DURATION, &uint_bytes(t.default_duration));
        }
        element(&mut e, LANGUAGE, t.language.as_bytes());
        if !t.name.is_empty() {
            element(&mut e, NAME, t.name.as_bytes());
        }
        match t.kind {
            Kind::Video => {
                let mut v = Vec::new();
                element(&mut v, PIXEL_WIDTH, &uint_bytes(t.width as u64));
                element(&mut v, PIXEL_HEIGHT, &uint_bytes(t.height as u64));
                element(&mut e, VIDEO, &v);
            }
            Kind::Audio => {
                let mut a = Vec::new();
                element(&mut a, SAMPLING, &t.sample_rate.to_be_bytes());
                element(&mut a, CHANNELS, &uint_bytes(t.channels as u64));
                if t.bit_depth > 0 {
                    element(&mut a, BIT_DEPTH, &uint_bytes(t.bit_depth as u64));
                }
                element(&mut e, AUDIO, &a);
            }
            _ => {}
        }
        element(&mut tracks, TRACK_ENTRY, &e);
    }
    element(&mut segment, TRACKS, &tracks);

    let mut frames: Vec<&Frame> = m.frames.iter().collect();
    frames.sort_by_key(|f| f.time);
    let video = m.tracks.iter().find(|t| t.kind == Kind::Video).map(|t| t.number);
    let mut cluster: Vec<u8> = Vec::new();
    let mut cluster_time = 0i64;
    let mut open = false;
    let flush = |segment: &mut Vec<u8>, cluster: &mut Vec<u8>, time: i64| {
        let mut body = Vec::new();
        element(&mut body, TIMECODE, &uint_bytes(time.max(0) as u64));
        body.extend_from_slice(cluster);
        element(segment, CLUSTER, &body);
        cluster.clear();
    };
    for f in frames {
        let ticks = f.time / scale as i64;
        let new_cluster = !open
            || ticks - cluster_time > i16::MAX as i64
            || ticks < cluster_time
            || (f.keyframe && Some(f.track) == video && ticks != cluster_time);
        if new_cluster {
            if open {
                flush(&mut segment, &mut cluster, cluster_time);
            }
            cluster_time = ticks;
            open = true;
        }
        let mut b = Vec::new();
        put_size(&mut b, f.track);
        b.extend_from_slice(&((ticks - cluster_time) as i16).to_be_bytes());
        b.push(if f.keyframe { 0x80 } else { 0 });
        b.extend_from_slice(&f.data);
        element(&mut cluster, SIMPLE_BLOCK, &b);
    }
    if open {
        flush(&mut segment, &mut cluster, cluster_time);
    }
    element(&mut out, SEGMENT, &segment);
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tracks_and_frames_round_trip() {
        let tracks = vec![
            Track {
                number: 1,
                kind: Kind::Video,
                codec: "V_VP9".into(),
                width: 640,
                height: 360,
                ..Default::default()
            },
            Track {
                number: 2,
                kind: Kind::Audio,
                codec: "A_OPUS".into(),
                sample_rate: 48000.0,
                channels: 2,
                private: b"OpusHead".to_vec(),
                ..Default::default()
            },
        ];
        let mut frames = Vec::new();
        for i in 0..90i64 {
            frames.push(Frame {
                track: 1,
                time: i * 33_000_000,
                keyframe: i % 30 == 0,
                data: vec![i as u8; 100 + i as usize],
            });
            frames.push(Frame { track: 2, time: i * 20_000_000, keyframe: true, data: vec![200; 60] });
        }
        frames.sort_by_key(|f| f.time);
        let m = Matroska { doc_type: "webm".into(), timescale: 1_000_000, duration: 0.0, tracks, frames };
        let back = read(&write(&m).unwrap()).unwrap();
        assert_eq!(back.doc_type, "webm");
        assert_eq!(back.tracks, m.tracks);
        let key = |f: &Frame| (f.time, f.track);
        let mut a = m.frames.clone();
        let mut b = back.frames.clone();
        a.sort_by_key(key);
        b.sort_by_key(key);
        assert_eq!(a, b);
    }

    #[test]
    fn xiph_and_ebml_lacing_split_frames() {
        let payload = [2u8, 3, 2, 1, 1, 1, 2, 2, 3, 3, 3, 3];
        let parts = unlace(&payload, 1).unwrap();
        assert_eq!(parts, vec![&[1u8, 1, 1][..], &[2, 2][..], &[3, 3, 3, 3][..]]);
        // EBML lacing: first size 3 (0x83), second as a signed difference -1 (62 with bias 63), last implied.
        let ebml = [2u8, 0x83, 0xBE, 1, 1, 1, 2, 2, 3];
        let parts = unlace(&ebml, 3).unwrap();
        assert_eq!(parts, vec![&[1u8, 1, 1][..], &[2, 2][..], &[3][..]]);
    }
}
