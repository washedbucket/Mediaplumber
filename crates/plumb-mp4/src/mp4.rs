//! ISO base media files (MP4, MOV, M4A) with real sample tables: every sample's file offset, size, decode and
//! presentation time and key-frame flag, the codec configuration a hardware decoder needs (`avcC`, `hvcC`, `esds`,
//! `dOps`, `vpcC`) and the WebCodecs codec string. The writer lays out `ftyp`, `mdat` and a `moov` built from the
//! samples it was given, with 64-bit chunk offsets when the file passes 4 GB.

use crate::core::{MediaError, Result};
use std::io::{Read, Seek, SeekFrom, Write};

fn bad(message: impl Into<String>) -> MediaError {
    MediaError::Format(message.into())
}

const MAX_BOX_READ: u64 = 256 << 20;
const MAX_SAMPLES: u64 = 50_000_000;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TrackKind {
    Video,
    Audio,
    Other,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Sample {
    pub offset: u64,
    pub size: u32,
    /// Decode time in track timescale units.
    pub dts: i64,
    /// Presentation time in track timescale units, after the edit list.
    pub pts: i64,
    pub duration: u32,
    pub key: bool,
}

#[derive(Debug, Clone)]
pub struct Track {
    pub id: u32,
    pub kind: TrackKind,
    /// The sample entry four-character code: avc1, avc3, hvc1, hev1, mp4a, Opus, vp09, av01, ...
    pub format: String,
    /// The codec string for WebCodecs, such as `avc1.640028` or `mp4a.40.2`.
    pub codec: String,
    /// The decoder configuration record (`avcC`, `hvcC`, `vpcC`, `av1C` payload) or the AAC AudioSpecificConfig.
    pub description: Vec<u8>,
    pub timescale: u32,
    pub duration: u64,
    pub width: u32,
    pub height: u32,
    pub sample_rate: u32,
    pub channels: u32,
    pub language: String,
    pub samples: Vec<Sample>,
}

impl Track {
    pub fn seconds(&self, t: i64) -> f64 {
        t as f64 / self.timescale.max(1) as f64
    }

    pub fn duration_seconds(&self) -> f64 {
        self.duration as f64 / self.timescale.max(1) as f64
    }

    /// Average frames (or audio packets) per second.
    pub fn rate(&self) -> f64 {
        let d = self.duration_seconds();
        if d > 0.0 { self.samples.len() as f64 / d } else { 0.0 }
    }

    /// The last key frame at or before `pts`, where decoding has to start to show that time.
    pub fn key_before(&self, pts: i64) -> usize {
        let mut best = 0;
        for (i, s) in self.samples.iter().enumerate() {
            if s.key && s.pts <= pts {
                best = i;
            }
            if s.dts > pts {
                break;
            }
        }
        best
    }
}

#[derive(Debug, Clone)]
pub struct Movie {
    pub timescale: u32,
    pub duration: u64,
    pub brand: String,
    pub tracks: Vec<Track>,
}

impl Movie {
    pub fn duration_seconds(&self) -> f64 {
        let own = self.duration as f64 / self.timescale.max(1) as f64;
        self.tracks.iter().map(Track::duration_seconds).fold(own, f64::max)
    }

    pub fn video(&self) -> Option<&Track> {
        self.tracks.iter().find(|t| t.kind == TrackKind::Video)
    }

    pub fn audio(&self) -> Option<&Track> {
        self.tracks.iter().find(|t| t.kind == TrackKind::Audio)
    }
}

struct Cursor<'a> {
    data: &'a [u8],
    pos: usize,
}

impl<'a> Cursor<'a> {
    fn new(data: &'a [u8]) -> Self {
        Self { data, pos: 0 }
    }
    fn take(&mut self, n: usize) -> Result<&'a [u8]> {
        let end = self.pos.checked_add(n).ok_or_else(|| bad("box size overflow"))?;
        let s = self.data.get(self.pos..end).ok_or_else(|| bad("box is truncated"))?;
        self.pos = end;
        Ok(s)
    }
    fn u8(&mut self) -> Result<u8> {
        Ok(self.take(1)?[0])
    }
    fn u16(&mut self) -> Result<u16> {
        Ok(u16::from_be_bytes(self.take(2)?.try_into().unwrap()))
    }
    fn u32(&mut self) -> Result<u32> {
        Ok(u32::from_be_bytes(self.take(4)?.try_into().unwrap()))
    }
    fn i32(&mut self) -> Result<i32> {
        Ok(self.u32()? as i32)
    }
    fn u64(&mut self) -> Result<u64> {
        Ok(u64::from_be_bytes(self.take(8)?.try_into().unwrap()))
    }
    fn skip(&mut self, n: usize) -> Result<()> {
        self.take(n).map(|_| ())
    }
    fn left(&self) -> usize {
        self.data.len().saturating_sub(self.pos)
    }
    fn full(&mut self) -> Result<(u8, u32)> {
        let v = self.u32()?;
        Ok(((v >> 24) as u8, v & 0x00ff_ffff))
    }
}

/// The child boxes of a container box's payload: (type, payload).
fn children(data: &[u8]) -> Result<Vec<([u8; 4], &[u8])>> {
    let mut out = Vec::new();
    let mut pos = 0usize;
    while pos + 8 <= data.len() {
        let size32 = u32::from_be_bytes(data[pos..pos + 4].try_into().unwrap()) as u64;
        let kind: [u8; 4] = data[pos + 4..pos + 8].try_into().unwrap();
        let (header, size) = match size32 {
            1 => {
                let big = data.get(pos + 8..pos + 16).ok_or_else(|| bad("large box header is truncated"))?;
                (16u64, u64::from_be_bytes(big.try_into().unwrap()))
            }
            0 => (8, (data.len() - pos) as u64),
            n => (8, n),
        };
        if size < header || pos as u64 + size > data.len() as u64 {
            return Err(bad(format!("box {} has an invalid size", String::from_utf8_lossy(&kind))));
        }
        out.push((kind, &data[pos + header as usize..pos + size as usize]));
        pos += size as usize;
    }
    Ok(out)
}

fn child<'a>(data: &'a [u8], kind: &[u8; 4]) -> Result<Option<&'a [u8]>> {
    Ok(children(data)?.into_iter().find(|(k, _)| k == kind).map(|(_, p)| p))
}

fn hex2(v: u8) -> String {
    format!("{v:02x}")
}

fn avc_codec(record: &[u8], format: &str) -> String {
    if record.len() >= 4 {
        format!("{format}.{}{}{}", hex2(record[1]), hex2(record[2]), hex2(record[3]))
    } else {
        format!("{format}.42e01e")
    }
}

/// The RFC 6381 string for HEVC from an hvcC record, as browsers expect it (for example `hvc1.1.6.L93.B0`).
fn hevc_codec(record: &[u8], format: &str) -> String {
    if record.len() < 13 {
        return format!("{format}.1.6.L93.B0");
    }
    let space = record[1] >> 6;
    let tier = (record[1] >> 5) & 1;
    let profile = record[1] & 0x1f;
    let compat = u32::from_be_bytes(record[2..6].try_into().unwrap()).reverse_bits();
    let level = record[12];
    let space_letter = ["", "A", "B", "C"][space as usize];
    let mut out = format!("{format}.{space_letter}{profile}.{compat:X}.{}{level}", if tier == 1 { "H" } else { "L" });
    let mut constraints: Vec<u8> = record[6..12].to_vec();
    while constraints.last() == Some(&0) {
        constraints.pop();
    }
    for c in constraints {
        out.push_str(&format!(".{c:X}"));
    }
    out
}

fn vp9_codec(record: &[u8]) -> String {
    if record.len() >= 8 {
        let profile = record[4];
        let level = record[5];
        let depth = record[6] >> 4;
        format!("vp09.{profile:02}.{level:02}.{depth:02}")
    } else {
        "vp09.00.10.08".into()
    }
}

fn av1_codec(record: &[u8]) -> String {
    if record.len() >= 4 {
        let profile = record[1] >> 5;
        let level = record[1] & 0x1f;
        let tier = if record[2] & 0x80 != 0 { "H" } else { "M" };
        let high = record[2] & 0x40 != 0;
        let twelve = record[2] & 0x20 != 0;
        let depth = if high && twelve {
            12
        } else if high {
            10
        } else {
            8
        };
        format!("av01.{profile}.{level:02}{tier}.{depth:02}")
    } else {
        "av01.0.04M.08".into()
    }
}

/// The DecoderSpecificInfo (AudioSpecificConfig for AAC) inside an esds payload.
fn esds_config(payload: &[u8]) -> Result<(u8, Vec<u8>)> {
    let mut c = Cursor::new(payload);
    c.full()?;
    fn descriptor(c: &mut Cursor<'_>) -> Result<(u8, usize)> {
        let tag = c.u8()?;
        let mut len = 0usize;
        for _ in 0..4 {
            let b = c.u8()?;
            len = (len << 7) | (b & 0x7f) as usize;
            if b & 0x80 == 0 {
                break;
            }
        }
        Ok((tag, len))
    }
    let (tag, _) = descriptor(&mut c)?;
    if tag != 3 {
        return Err(bad("esds has no ES descriptor"));
    }
    c.skip(2)?;
    let flags = c.u8()?;
    if flags & 0x80 != 0 {
        c.skip(2)?;
    }
    if flags & 0x40 != 0 {
        let n = c.u8()? as usize;
        c.skip(n)?;
    }
    if flags & 0x20 != 0 {
        c.skip(2)?;
    }
    let (tag, _) = descriptor(&mut c)?;
    if tag != 4 {
        return Err(bad("esds has no decoder configuration"));
    }
    let object = c.u8()?;
    c.skip(12)?;
    if c.left() == 0 {
        return Ok((object, Vec::new()));
    }
    let (tag, len) = descriptor(&mut c)?;
    if tag != 5 {
        return Ok((object, Vec::new()));
    }
    Ok((object, c.take(len)?.to_vec()))
}

fn sample_entry(stsd: &[u8], kind: TrackKind, track: &mut Track) -> Result<()> {
    let mut c = Cursor::new(stsd);
    c.full()?;
    let count = c.u32()?;
    if count == 0 {
        return Err(bad("the track has no sample description"));
    }
    let entries = children(&stsd[8..])?;
    let (format, body) = entries.first().ok_or_else(|| bad("the sample description is empty"))?;
    track.format = String::from_utf8_lossy(format).to_string();
    let mut c = Cursor::new(body);
    c.skip(8)?;
    let rest = match kind {
        TrackKind::Video => {
            c.skip(16)?;
            track.width = c.u16()? as u32;
            track.height = c.u16()? as u32;
            c.skip(50)?;
            &body[c.pos..]
        }
        TrackKind::Audio => {
            let version = c.u16()?;
            c.skip(6)?;
            track.channels = c.u16()? as u32;
            c.skip(6)?;
            track.sample_rate = c.u32()? >> 16;
            let extra = match version {
                1 => 16,
                2 => 36,
                _ => 0,
            };
            if version == 2 {
                let mut v2 = Cursor::new(&body[c.pos..]);
                v2.skip(4)?;
                track.sample_rate = f64::from_bits(v2.u64()?) as u32;
                track.channels = v2.u32()?;
            }
            c.skip(extra)?;
            &body[c.pos..]
        }
        TrackKind::Other => &body[c.pos.min(body.len())..],
    };
    let boxes = children(rest).unwrap_or_default();
    let find = |k: &[u8; 4]| boxes.iter().find(|(kk, _)| kk == k).map(|(_, p)| *p);
    let f = track.format.as_str();
    match f {
        "avc1" | "avc3" => {
            track.description = find(b"avcC").unwrap_or_default().to_vec();
            track.codec = avc_codec(&track.description, f);
        }
        "hvc1" | "hev1" => {
            track.description = find(b"hvcC").unwrap_or_default().to_vec();
            track.codec = hevc_codec(&track.description, f);
        }
        "vp09" => {
            track.description = find(b"vpcC").unwrap_or_default().to_vec();
            track.codec = vp9_codec(&track.description);
        }
        "av01" => {
            track.description = find(b"av1C").unwrap_or_default().to_vec();
            track.codec = av1_codec(&track.description);
        }
        "mp4a" => {
            let (object, config) = match find(b"esds") {
                Some(e) => esds_config(e)?,
                None => (0x40, Vec::new()),
            };
            track.codec = if object == 0x40 || object == 0x67 {
                let aot = config.first().map_or(2, |b| b >> 3);
                format!("mp4a.40.{aot}")
            } else if object == 0x69 || object == 0x6b {
                "mp3".into()
            } else {
                format!("mp4a.{object:02x}")
            };
            track.description = config;
        }
        "Opus" => {
            track.codec = "opus".into();
            track.description = find(b"dOps").map(|d| d.to_vec()).unwrap_or_default();
        }
        "fLaC" => {
            track.codec = "flac".into();
            track.description = find(b"dfLa").map(|d| d.get(4..).unwrap_or_default().to_vec()).unwrap_or_default();
        }
        "lpcm" | "sowt" | "twos" | "in24" | "in32" | "fl32" | "fl64" | "ipcm" | "fpcm" => {
            track.codec = format!("pcm-{f}");
        }
        other => track.codec = other.to_string(),
    }
    Ok(())
}

fn read_track(trak: &[u8], movie_timescale: u32) -> Result<Option<Track>> {
    let tkhd = child(trak, b"tkhd")?.ok_or_else(|| bad("track has no header"))?;
    let mut c = Cursor::new(tkhd);
    let (version, _) = c.full()?;
    if version == 1 {
        c.skip(16)?;
    } else {
        c.skip(8)?;
    }
    let id = c.u32()?;
    let mdia = child(trak, b"mdia")?.ok_or_else(|| bad("track has no media"))?;
    let mdhd = child(mdia, b"mdhd")?.ok_or_else(|| bad("track has no media header"))?;
    let mut c = Cursor::new(mdhd);
    let (version, _) = c.full()?;
    let (timescale, duration) = if version == 1 {
        c.skip(16)?;
        (c.u32()?, c.u64()?)
    } else {
        c.skip(8)?;
        (c.u32()?, c.u32()? as u64)
    };
    let lang = c.u16().unwrap_or(0);
    let language: String = if lang == 0 {
        "und".into()
    } else {
        (0..3).map(|i| (((lang >> (10 - 5 * i)) & 0x1f) as u8 + 0x60) as char).collect()
    };
    if timescale == 0 {
        return Err(bad("track timescale is zero"));
    }
    let hdlr = child(mdia, b"hdlr")?.ok_or_else(|| bad("track has no handler"))?;
    let handler = hdlr.get(8..12).ok_or_else(|| bad("handler is truncated"))?;
    let kind = match handler {
        b"vide" => TrackKind::Video,
        b"soun" => TrackKind::Audio,
        _ => TrackKind::Other,
    };
    if kind == TrackKind::Other {
        return Ok(None);
    }
    let minf = child(mdia, b"minf")?.ok_or_else(|| bad("track has no media information"))?;
    let stbl = child(minf, b"stbl")?.ok_or_else(|| bad("track has no sample table"))?;
    let mut track = Track {
        id,
        kind,
        format: String::new(),
        codec: String::new(),
        description: Vec::new(),
        timescale,
        duration,
        width: 0,
        height: 0,
        sample_rate: 0,
        channels: 0,
        language,
        samples: Vec::new(),
    };
    sample_entry(child(stbl, b"stsd")?.ok_or_else(|| bad("track has no sample description"))?, kind, &mut track)?;

    // Sample sizes.
    let sizes: Vec<u32> = if let Some(stsz) = child(stbl, b"stsz")? {
        let mut c = Cursor::new(stsz);
        c.full()?;
        let fixed = c.u32()?;
        let count = c.u32()? as u64;
        if count > MAX_SAMPLES {
            return Err(bad("the track declares too many samples"));
        }
        if fixed != 0 { vec![fixed; count as usize] } else { (0..count).map(|_| c.u32()).collect::<Result<_>>()? }
    } else if let Some(stz2) = child(stbl, b"stz2")? {
        let mut c = Cursor::new(stz2);
        c.full()?;
        c.skip(3)?;
        let bits = c.u8()?;
        let count = c.u32()? as usize;
        let mut out = Vec::with_capacity(count.min(1 << 20));
        let mut i = 0;
        while i < count {
            match bits {
                4 => {
                    let b = c.u8()?;
                    out.push((b >> 4) as u32);
                    if i + 1 < count {
                        out.push((b & 15) as u32);
                    }
                    i += 2;
                }
                8 => {
                    out.push(c.u8()? as u32);
                    i += 1;
                }
                _ => {
                    out.push(c.u16()? as u32);
                    i += 1;
                }
            }
        }
        out.truncate(count);
        out
    } else {
        return Err(bad("track has no sample sizes"));
    };
    let count = sizes.len();

    // Chunk offsets and the samples in each chunk.
    let offsets: Vec<u64> = if let Some(stco) = child(stbl, b"stco")? {
        let mut c = Cursor::new(stco);
        c.full()?;
        let n = c.u32()?;
        (0..n).map(|_| c.u32().map(u64::from)).collect::<Result<_>>()?
    } else if let Some(co64) = child(stbl, b"co64")? {
        let mut c = Cursor::new(co64);
        c.full()?;
        let n = c.u32()?;
        (0..n).map(|_| c.u64()).collect::<Result<_>>()?
    } else {
        return Err(bad("track has no chunk offsets"));
    };
    let stsc = child(stbl, b"stsc")?.ok_or_else(|| bad("track has no sample-to-chunk table"))?;
    let mut c = Cursor::new(stsc);
    c.full()?;
    let n = c.u32()?;
    let runs: Vec<(u32, u32)> = (0..n)
        .map(|_| -> Result<(u32, u32)> {
            let first = c.u32()?;
            let per = c.u32()?;
            c.skip(4)?;
            Ok((first, per))
        })
        .collect::<Result<_>>()?;
    let mut file_offsets = Vec::with_capacity(count);
    let mut sample = 0usize;
    for (chunk, base) in offsets.iter().enumerate() {
        let number = chunk as u32 + 1;
        let per = runs.iter().rev().find(|(first, _)| *first <= number).map_or(0, |(_, p)| *p);
        let mut at = *base;
        for _ in 0..per {
            if sample >= count {
                break;
            }
            file_offsets.push(at);
            at += sizes[sample] as u64;
            sample += 1;
        }
    }
    if file_offsets.len() != count {
        return Err(bad(format!("the chunk tables place {} of {count} samples", file_offsets.len())));
    }

    // Decode times.
    let stts = child(stbl, b"stts")?.ok_or_else(|| bad("track has no time-to-sample table"))?;
    let mut c = Cursor::new(stts);
    c.full()?;
    let n = c.u32()?;
    let mut durations = Vec::with_capacity(count);
    for _ in 0..n {
        let k = c.u32()?;
        let d = c.u32()?;
        for _ in 0..k {
            if durations.len() < count {
                durations.push(d);
            }
        }
    }
    while durations.len() < count {
        durations.push(*durations.last().unwrap_or(&1));
    }
    // Composition offsets (B-frames).
    let mut composition = vec![0i64; count];
    if let Some(ctts) = child(stbl, b"ctts")? {
        let mut c = Cursor::new(ctts);
        let (version, _) = c.full()?;
        let n = c.u32()?;
        let mut i = 0;
        for _ in 0..n {
            let k = c.u32()?;
            let off = if version == 0 { c.u32()? as i64 } else { c.i32()? as i64 };
            for _ in 0..k {
                if i < count {
                    composition[i] = off;
                    i += 1;
                }
            }
        }
    }
    // Sync samples; without the table every sample is a key frame.
    let keys: Option<Vec<u32>> = match child(stbl, b"stss")? {
        Some(stss) => {
            let mut c = Cursor::new(stss);
            c.full()?;
            let n = c.u32()?;
            Some((0..n).map(|_| c.u32()).collect::<Result<_>>()?)
        }
        None => None,
    };
    // The edit list's first media time shifts presentation so the first frame shows at zero.
    let mut shift = 0i64;
    let elst = match child(trak, b"edts")? {
        Some(edts) => child(edts, b"elst")?,
        None => None,
    };
    if let Some(elst) = elst {
        let mut c = Cursor::new(elst);
        let (version, _) = c.full()?;
        let n = c.u32()?;
        let mut empty = 0i64;
        for _ in 0..n {
            let (dur, media) =
                if version == 1 { (c.u64()? as i64, c.u64()? as i64) } else { (c.u32()? as i64, c.i32()? as i64) };
            if media == -1 {
                empty += dur * timescale as i64 / movie_timescale.max(1) as i64;
            } else {
                shift = media - empty;
                break;
            }
        }
    }
    let mut dts = 0i64;
    let mut samples = Vec::with_capacity(count);
    let mut key_index = 0usize;
    for i in 0..count {
        let key = match &keys {
            None => true,
            Some(list) => {
                while key_index < list.len() && (list[key_index] as usize) < i + 1 {
                    key_index += 1;
                }
                key_index < list.len() && list[key_index] as usize == i + 1
            }
        };
        samples.push(Sample {
            offset: file_offsets[i],
            size: sizes[i],
            dts: dts - shift,
            pts: dts + composition[i] - shift,
            duration: durations[i],
            key,
        });
        dts += durations[i] as i64;
    }
    track.samples = samples;
    if track.duration == 0 {
        track.duration = dts as u64;
    }
    Ok(Some(track))
}

/// Reads the structure of an MP4 or MOV file. Only `ftyp` and `moov` are loaded; samples stay in the file.
pub fn read<R: Read + Seek>(reader: &mut R) -> Result<Movie> {
    let total = reader.seek(SeekFrom::End(0))?;
    let mut pos = 0u64;
    let mut brand = String::new();
    let mut moov: Option<Vec<u8>> = None;
    while pos + 8 <= total {
        reader.seek(SeekFrom::Start(pos))?;
        let mut head = [0u8; 16];
        reader.read_exact(&mut head[..8])?;
        let size32 = u32::from_be_bytes(head[..4].try_into().unwrap()) as u64;
        let kind: [u8; 4] = head[4..8].try_into().unwrap();
        let (header, size) = match size32 {
            1 => {
                reader.read_exact(&mut head[8..16])?;
                (16u64, u64::from_be_bytes(head[8..16].try_into().unwrap()))
            }
            0 => (8, total - pos),
            n => (8, n),
        };
        if size < header || pos + size > total {
            if &kind == b"mdat" {
                break;
            }
            return Err(bad("a top-level box has an invalid size"));
        }
        if &kind == b"ftyp" || &kind == b"moov" {
            if size - header > MAX_BOX_READ {
                return Err(bad("the movie header is implausibly large"));
            }
            let mut payload = vec![0u8; (size - header) as usize];
            reader.read_exact(&mut payload)?;
            if &kind == b"ftyp" {
                brand = String::from_utf8_lossy(payload.get(..4).unwrap_or_default()).to_string();
            } else {
                moov = Some(payload);
            }
        }
        pos += size;
    }
    let moov = moov.ok_or_else(|| bad("the file has no movie header (moov); fragmented files are not supported"))?;
    let mvhd = child(&moov, b"mvhd")?.ok_or_else(|| bad("the movie has no header"))?;
    let mut c = Cursor::new(mvhd);
    let (version, _) = c.full()?;
    let (timescale, duration) = if version == 1 {
        c.skip(16)?;
        (c.u32()?, c.u64()?)
    } else {
        c.skip(8)?;
        (c.u32()?, c.u32()? as u64)
    };
    let mut tracks = Vec::new();
    for (kind, payload) in children(&moov)? {
        if &kind != b"trak" {
            continue;
        }
        if let Some(t) = read_track(payload, timescale)? {
            for s in &t.samples {
                if s.offset + s.size as u64 > total {
                    return Err(bad("a sample lies outside the file"));
                }
            }
            tracks.push(t);
        }
    }
    Ok(Movie { timescale, duration, brand, tracks })
}

/// Reads one sample's bytes.
pub fn sample_bytes<R: Read + Seek>(reader: &mut R, sample: &Sample) -> Result<Vec<u8>> {
    reader.seek(SeekFrom::Start(sample.offset))?;
    let mut out = vec![0u8; sample.size as usize];
    reader.read_exact(&mut out)?;
    Ok(out)
}

/// ----------------------------------------------------------------------------------------------------------------
/// Writing.
/// What a track written to an MP4 file carries.
#[derive(Debug, Clone)]
pub enum TrackSetup {
    /// H.264 with its avcC record (WebCodecs gives it as the encoder's `decoderConfig.description`).
    H264 { width: u32, height: u32, avcc: Vec<u8> },
    /// HEVC with its hvcC record.
    Hevc { width: u32, height: u32, hvcc: Vec<u8> },
    /// AV1 with its av1C record.
    Av1 { width: u32, height: u32, av1c: Vec<u8> },
    /// VP9 with the body of its vpcC record.
    Vp9 { width: u32, height: u32, vpcc: Vec<u8> },
    /// AAC with its AudioSpecificConfig.
    Aac { sample_rate: u32, channels: u32, config: Vec<u8> },
    /// Opus with its OpusHead (as WebCodecs gives it); stored as a dOps box.
    Opus { sample_rate: u32, channels: u32, head: Vec<u8> },
    /// Apple Lossless with its 24-byte magic cookie; stored as an `alac` box inside the `alac` sample entry.
    Alac { sample_rate: u32, channels: u32, cookie: Vec<u8> },
}

struct WriteTrack {
    setup: TrackSetup,
    timescale: u32,
    sizes: Vec<u32>,
    offsets: Vec<u64>,
    durations: Vec<u32>,
    composition: Vec<i32>,
    edit: Option<(u32, u64)>,
    keys: Vec<u32>,
}

/// Writes an MP4: call `add_track` for each track, `write_sample` in decode order, then `finish`.
pub struct Writer<W: Write + Seek> {
    out: W,
    tracks: Vec<WriteTrack>,
    mdat_start: u64,
    written: u64,
}

fn put_box(out: &mut Vec<u8>, kind: &[u8; 4], body: &[u8]) {
    out.extend_from_slice(&((body.len() + 8) as u32).to_be_bytes());
    out.extend_from_slice(kind);
    out.extend_from_slice(body);
}

fn full_box(kind: &[u8; 4], version: u8, flags: u32, body: &[u8]) -> Vec<u8> {
    let mut b = Vec::with_capacity(body.len() + 4);
    b.extend_from_slice(&(((version as u32) << 24) | (flags & 0xff_ffff)).to_be_bytes());
    b.extend_from_slice(body);
    let mut out = Vec::new();
    put_box(&mut out, kind, &b);
    out
}

fn boxed(kind: &[u8; 4], body: &[u8]) -> Vec<u8> {
    let mut out = Vec::new();
    put_box(&mut out, kind, body);
    out
}

fn matrix() -> Vec<u8> {
    let mut m = Vec::new();
    for v in [0x0001_0000u32, 0, 0, 0, 0x0001_0000, 0, 0, 0, 0x4000_0000] {
        m.extend_from_slice(&v.to_be_bytes());
    }
    m
}

fn descriptor(tag: u8, body: &[u8]) -> Vec<u8> {
    let mut out = vec![tag];
    let len = body.len();
    out.extend_from_slice(&[
        0x80 | ((len >> 21) & 0x7f) as u8,
        0x80 | ((len >> 14) & 0x7f) as u8,
        0x80 | ((len >> 7) & 0x7f) as u8,
        (len & 0x7f) as u8,
    ]);
    out.extend_from_slice(body);
    out
}

impl<W: Write + Seek> Writer<W> {
    pub fn new(mut out: W) -> Result<Self> {
        let mut ftyp = Vec::new();
        ftyp.extend_from_slice(b"isom");
        ftyp.extend_from_slice(&0x200u32.to_be_bytes());
        for b in [b"isom", b"iso2", b"avc1", b"mp41"] {
            ftyp.extend_from_slice(b);
        }
        out.write_all(&boxed(b"ftyp", &ftyp))?;
        let mdat_start = out.stream_position()?;
        // A 64-bit mdat header, so files over 4 GB need no rewrite of the samples.
        out.write_all(&1u32.to_be_bytes())?;
        out.write_all(b"mdat")?;
        out.write_all(&0u64.to_be_bytes())?;
        Ok(Self { out, tracks: Vec::new(), mdat_start, written: 16 })
    }

    /// Adds a track; `timescale` is the unit of the times given to `write_sample` (for example 90000 or the sample rate).
    pub fn add_track(&mut self, setup: TrackSetup, timescale: u32) -> usize {
        self.tracks.push(WriteTrack {
            setup,
            timescale: timescale.max(1),
            sizes: Vec::new(),
            offsets: Vec::new(),
            durations: Vec::new(),
            composition: Vec::new(),
            edit: None,
            keys: Vec::new(),
        });
        self.tracks.len() - 1
    }

    /// Sets the track's edit list: `start` media units are skipped (an encoder's delay) and `length` are played.
    pub fn set_edit(&mut self, track: usize, start: u32, length: u64) {
        self.tracks[track].edit = Some((start, length));
    }

    /// Appends one encoded sample. `composition` is pts minus dts (non-zero with B-frames).
    pub fn write_sample(
        &mut self,
        track: usize,
        data: &[u8],
        duration: u32,
        composition: i32,
        key: bool,
    ) -> Result<()> {
        let offset = self.mdat_start + self.written;
        self.out.write_all(data)?;
        self.written += data.len() as u64;
        let t = self.tracks.get_mut(track).ok_or_else(|| bad("no such track"))?;
        t.offsets.push(offset);
        t.sizes.push(data.len() as u32);
        t.durations.push(duration);
        t.composition.push(composition);
        if key {
            t.keys.push(t.sizes.len() as u32);
        }
        Ok(())
    }

    fn trak(&self, index: usize, t: &WriteTrack, wide: bool) -> Vec<u8> {
        let id = index as u32 + 1;
        let media_duration: u64 = t.durations.iter().map(|d| *d as u64).sum();
        let movie_duration = media_duration * 1000 / t.timescale as u64;
        let (video, width, height) = match &t.setup {
            TrackSetup::H264 { width, height, .. }
            | TrackSetup::Hevc { width, height, .. }
            | TrackSetup::Av1 { width, height, .. }
            | TrackSetup::Vp9 { width, height, .. } => (true, *width, *height),
            _ => (false, 0, 0),
        };
        let mut tkhd = Vec::new();
        tkhd.extend_from_slice(&[0u8; 8]);
        tkhd.extend_from_slice(&id.to_be_bytes());
        tkhd.extend_from_slice(&[0u8; 4]);
        tkhd.extend_from_slice(&(movie_duration as u32).to_be_bytes());
        tkhd.extend_from_slice(&[0u8; 8]);
        tkhd.extend_from_slice(&0u16.to_be_bytes());
        tkhd.extend_from_slice(&0u16.to_be_bytes());
        tkhd.extend_from_slice(&(if video { 0u16 } else { 0x0100 }).to_be_bytes());
        tkhd.extend_from_slice(&[0u8; 2]);
        tkhd.extend_from_slice(&matrix());
        tkhd.extend_from_slice(&(width << 16).to_be_bytes());
        tkhd.extend_from_slice(&(height << 16).to_be_bytes());
        let tkhd = full_box(b"tkhd", 0, 3, &tkhd);

        let mut mdhd = Vec::new();
        mdhd.extend_from_slice(&[0u8; 8]);
        mdhd.extend_from_slice(&t.timescale.to_be_bytes());
        mdhd.extend_from_slice(&(media_duration as u32).to_be_bytes());
        mdhd.extend_from_slice(&0x55c4u16.to_be_bytes());
        mdhd.extend_from_slice(&[0u8; 2]);
        let mdhd = full_box(b"mdhd", 0, 0, &mdhd);
        let mut hdlr = vec![0u8; 4];
        hdlr.extend_from_slice(if video { b"vide" } else { b"soun" });
        hdlr.extend_from_slice(&[0u8; 12]);
        hdlr.extend_from_slice(if video { b"VideoHandler\0" } else { b"SoundHandler\0" });
        let hdlr = full_box(b"hdlr", 0, 0, &hdlr);

        let header = if video { full_box(b"vmhd", 0, 1, &[0u8; 8]) } else { full_box(b"smhd", 0, 0, &[0u8; 4]) };
        let dref = full_box(b"dref", 0, 0, &[&1u32.to_be_bytes()[..], &full_box(b"url ", 0, 1, &[])].concat());
        let dinf = boxed(b"dinf", &dref);

        let entry = match &t.setup {
            TrackSetup::H264 { width, height, avcc }
            | TrackSetup::Hevc { width, height, hvcc: avcc }
            | TrackSetup::Av1 { width, height, av1c: avcc }
            | TrackSetup::Vp9 { width, height, vpcc: avcc } => {
                let (format, config) = match t.setup {
                    TrackSetup::H264 { .. } => (b"avc1", b"avcC"),
                    TrackSetup::Hevc { .. } => (b"hvc1", b"hvcC"),
                    TrackSetup::Av1 { .. } => (b"av01", b"av1C"),
                    _ => (b"vp09", b"vpcC"),
                };
                let mut e = vec![0u8; 6];
                e.extend_from_slice(&1u16.to_be_bytes());
                e.extend_from_slice(&[0u8; 16]);
                e.extend_from_slice(&(*width as u16).to_be_bytes());
                e.extend_from_slice(&(*height as u16).to_be_bytes());
                e.extend_from_slice(&0x0048_0000u32.to_be_bytes());
                e.extend_from_slice(&0x0048_0000u32.to_be_bytes());
                e.extend_from_slice(&[0u8; 4]);
                e.extend_from_slice(&1u16.to_be_bytes());
                e.extend_from_slice(&[0u8; 32]);
                e.extend_from_slice(&0x0018u16.to_be_bytes());
                e.extend_from_slice(&0xffffu16.to_be_bytes());
                // vpcC is a full box: version 1, no flags.
                if matches!(t.setup, TrackSetup::Vp9 { .. }) {
                    e.extend(full_box(config, 1, 0, avcc));
                } else {
                    e.extend_from_slice(&boxed(config, avcc));
                }
                boxed(format, &e)
            }
            TrackSetup::Aac { sample_rate, channels, config }
            | TrackSetup::Opus { sample_rate, channels, head: config }
            | TrackSetup::Alac { sample_rate, channels, cookie: config } => {
                let opus = matches!(t.setup, TrackSetup::Opus { .. });
                let alac = matches!(t.setup, TrackSetup::Alac { .. });
                let mut e = vec![0u8; 6];
                e.extend_from_slice(&1u16.to_be_bytes());
                e.extend_from_slice(&[0u8; 8]);
                e.extend_from_slice(&(*channels as u16).to_be_bytes());
                e.extend_from_slice(&16u16.to_be_bytes());
                e.extend_from_slice(&[0u8; 4]);
                e.extend_from_slice(&((*sample_rate).min(65535) << 16).to_be_bytes());
                if opus {
                    // dOps is OpusHead without its magic, with big-endian fields and version 0.
                    let mut d = vec![0u8];
                    if config.len() >= 19 {
                        d.push(config[9]);
                        d.extend_from_slice(&u16::from_le_bytes([config[10], config[11]]).to_be_bytes());
                        d.extend_from_slice(
                            &u32::from_le_bytes([config[12], config[13], config[14], config[15]]).to_be_bytes(),
                        );
                        d.extend_from_slice(&i16::from_le_bytes([config[16], config[17]]).to_be_bytes());
                        d.push(config[18]);
                        d.extend_from_slice(config.get(19..).unwrap_or_default());
                    } else {
                        d.push(*channels as u8);
                        d.extend_from_slice(&312u16.to_be_bytes());
                        d.extend_from_slice(&sample_rate.to_be_bytes());
                        d.extend_from_slice(&0i16.to_be_bytes());
                        d.push(0);
                    }
                    e.extend_from_slice(&boxed(b"dOps", &d));
                    boxed(b"Opus", &e)
                } else if alac {
                    e.extend_from_slice(&full_box(b"alac", 0, 0, config));
                    boxed(b"alac", &e)
                } else {
                    let mut dc = vec![0x40, 0x15, 0, 0, 0];
                    dc.extend_from_slice(&0u32.to_be_bytes());
                    dc.extend_from_slice(&0u32.to_be_bytes());
                    dc.extend_from_slice(&descriptor(5, config));
                    let mut es = vec![0, id as u8, 0];
                    es.extend_from_slice(&descriptor(4, &dc));
                    es.extend_from_slice(&descriptor(6, &[2]));
                    e.extend_from_slice(&full_box(b"esds", 0, 0, &descriptor(3, &es)));
                    boxed(b"mp4a", &e)
                }
            }
        };
        let stsd = full_box(b"stsd", 0, 0, &[&1u32.to_be_bytes()[..], &entry].concat());
        // Run-length tables.
        let mut stts_runs: Vec<(u32, u32)> = Vec::new();
        for d in &t.durations {
            match stts_runs.last_mut() {
                Some((n, v)) if v == d => *n += 1,
                _ => stts_runs.push((1, *d)),
            }
        }
        let mut stts = (stts_runs.len() as u32).to_be_bytes().to_vec();
        for (n, d) in &stts_runs {
            stts.extend_from_slice(&n.to_be_bytes());
            stts.extend_from_slice(&d.to_be_bytes());
        }
        let stts = full_box(b"stts", 0, 0, &stts);
        let ctts = if t.composition.iter().any(|c| *c != 0) {
            let mut runs: Vec<(u32, i32)> = Vec::new();
            for c in &t.composition {
                match runs.last_mut() {
                    Some((n, v)) if v == c => *n += 1,
                    _ => runs.push((1, *c)),
                }
            }
            let mut b = (runs.len() as u32).to_be_bytes().to_vec();
            for (n, c) in &runs {
                b.extend_from_slice(&n.to_be_bytes());
                b.extend_from_slice(&c.to_be_bytes());
            }
            full_box(b"ctts", 1, 0, &b)
        } else {
            Vec::new()
        };
        let stss = if video && t.keys.len() < t.sizes.len() {
            let mut b = (t.keys.len() as u32).to_be_bytes().to_vec();
            for k in &t.keys {
                b.extend_from_slice(&k.to_be_bytes());
            }
            full_box(b"stss", 0, 0, &b)
        } else {
            Vec::new()
        };
        // One sample per chunk keeps interleaving simple and exact.
        let stsc = full_box(
            b"stsc",
            0,
            0,
            &[&1u32.to_be_bytes()[..], &1u32.to_be_bytes(), &1u32.to_be_bytes(), &1u32.to_be_bytes()].concat(),
        );
        let mut stsz = 0u32.to_be_bytes().to_vec();
        stsz.extend_from_slice(&(t.sizes.len() as u32).to_be_bytes());
        for s in &t.sizes {
            stsz.extend_from_slice(&s.to_be_bytes());
        }
        let stsz = full_box(b"stsz", 0, 0, &stsz);
        let mut co = (t.offsets.len() as u32).to_be_bytes().to_vec();
        for o in &t.offsets {
            if wide {
                co.extend_from_slice(&o.to_be_bytes());
            } else {
                co.extend_from_slice(&(*o as u32).to_be_bytes());
            }
        }
        let co = full_box(if wide { b"co64" } else { b"stco" }, 0, 0, &co);
        let stbl = boxed(b"stbl", &[stsd, stts, ctts, stss, stsc, stsz, co].concat());
        let minf = boxed(b"minf", &[header, dinf, stbl].concat());
        let mdia = boxed(b"mdia", &[mdhd, hdlr, minf].concat());
        // An edit list that starts presentation at the first frame's composition time.
        let first = t.composition.first().copied().unwrap_or(0);
        let cut = match t.edit {
            Some((start, len)) => Some((start as i32, len * 1000 / t.timescale as u64)),
            None if first > 0 => Some((first, movie_duration)),
            None => None,
        };
        let edts = if let Some((start, length)) = cut {
            let mut e = 1u32.to_be_bytes().to_vec();
            e.extend_from_slice(&(length as u32).to_be_bytes());
            e.extend_from_slice(&start.to_be_bytes());
            e.extend_from_slice(&0x0001_0000u32.to_be_bytes());
            boxed(b"edts", &full_box(b"elst", 0, 0, &e))
        } else {
            Vec::new()
        };
        boxed(b"trak", &[tkhd, edts, mdia].concat())
    }

    /// Writes the movie header and returns the output.
    pub fn finish(mut self) -> Result<W> {
        let end = self.mdat_start + self.written;
        self.out.seek(SeekFrom::Start(self.mdat_start + 8))?;
        self.out.write_all(&self.written.to_be_bytes())?;
        self.out.seek(SeekFrom::Start(end))?;
        let wide = end > u32::MAX as u64;
        let duration_ms = self
            .tracks
            .iter()
            .map(|t| t.durations.iter().map(|d| *d as u64).sum::<u64>() * 1000 / t.timescale as u64)
            .max()
            .unwrap_or(0);
        let mut mvhd = Vec::new();
        mvhd.extend_from_slice(&[0u8; 8]);
        mvhd.extend_from_slice(&1000u32.to_be_bytes());
        mvhd.extend_from_slice(&(duration_ms as u32).to_be_bytes());
        mvhd.extend_from_slice(&0x0001_0000u32.to_be_bytes());
        mvhd.extend_from_slice(&0x0100u16.to_be_bytes());
        mvhd.extend_from_slice(&[0u8; 10]);
        mvhd.extend_from_slice(&matrix());
        mvhd.extend_from_slice(&[0u8; 24]);
        mvhd.extend_from_slice(&(self.tracks.len() as u32 + 1).to_be_bytes());
        let mut moov = full_box(b"mvhd", 0, 0, &mvhd);
        for (i, t) in self.tracks.iter().enumerate() {
            moov.extend_from_slice(&self.trak(i, t, wide));
        }
        self.out.write_all(&boxed(b"moov", &moov))?;
        self.out.flush()?;
        Ok(self.out)
    }
}

/// Splits an AVCC/HVCC length-prefixed sample into NAL units.
pub fn length_prefixed_nals(sample: &[u8], length_size: usize) -> Vec<&[u8]> {
    let mut out = Vec::new();
    let mut pos = 0;
    while pos + length_size <= sample.len() {
        let mut len = 0usize;
        for b in &sample[pos..pos + length_size] {
            len = (len << 8) | *b as usize;
        }
        pos += length_size;
        if pos + len > sample.len() {
            break;
        }
        out.push(&sample[pos..pos + len]);
        pos += len;
    }
    out
}

/// Converts an AVCC sample to Annex-B (start codes), for decoders that read byte streams.
pub fn avcc_to_annexb(sample: &[u8], length_size: usize) -> Vec<u8> {
    let mut out = Vec::with_capacity(sample.len() + 16);
    for nal in length_prefixed_nals(sample, length_size) {
        out.extend_from_slice(&[0, 0, 0, 1]);
        out.extend_from_slice(nal);
    }
    out
}

/// The SPS and PPS of an avcC record, as Annex-B, and the NAL length size.
pub fn avcc_parameter_sets(avcc: &[u8]) -> Result<(Vec<u8>, usize)> {
    let mut c = Cursor::new(avcc);
    c.skip(4)?;
    let length_size = (c.u8()? & 3) as usize + 1;
    let mut out = Vec::new();
    let sps = c.u8()? & 0x1f;
    for _ in 0..sps {
        let n = c.u16()? as usize;
        out.extend_from_slice(&[0, 0, 0, 1]);
        out.extend_from_slice(c.take(n)?);
    }
    let pps = c.u8()?;
    for _ in 0..pps {
        let n = c.u16()? as usize;
        out.extend_from_slice(&[0, 0, 0, 1]);
        out.extend_from_slice(c.take(n)?);
    }
    Ok((out, length_size))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Cursor as IoCursor;

    #[test]
    fn written_files_read_back_with_the_same_samples() {
        let avcc = vec![1, 0x64, 0, 0x1f, 0xff, 0xe1, 0, 4, 0x67, 0x64, 0, 0x1f, 1, 0, 2, 0x68, 0xee];
        let mut w = Writer::new(IoCursor::new(Vec::new())).unwrap();
        let v = w.add_track(TrackSetup::H264 { width: 320, height: 240, avcc: avcc.clone() }, 90000);
        let a = w.add_track(TrackSetup::Aac { sample_rate: 48000, channels: 2, config: vec![0x11, 0x90] }, 48000);
        let mut expected = Vec::new();
        for i in 0..10u32 {
            let data: Vec<u8> = (0..(100 + i)).map(|b| b as u8).collect();
            w.write_sample(v, &data, 3600, if i % 3 == 1 { 7200 } else { 0 }, i % 5 == 0).unwrap();
            w.write_sample(a, &data[..50], 1024, 0, true).unwrap();
            expected.push(data);
        }
        let bytes = w.finish().unwrap().into_inner();
        let movie = read(&mut IoCursor::new(&bytes)).unwrap();
        assert_eq!(movie.tracks.len(), 2);
        let video = movie.video().unwrap();
        assert_eq!((video.width, video.height, video.codec.as_str()), (320, 240, "avc1.64001f"));
        assert_eq!(video.description, avcc);
        assert_eq!(video.samples.len(), 10);
        assert_eq!(video.samples.iter().filter(|s| s.key).count(), 2);
        assert_eq!(video.samples[1].pts - video.samples[1].dts, 7200);
        for (s, want) in video.samples.iter().zip(&expected) {
            assert_eq!(&sample_bytes(&mut IoCursor::new(&bytes), s).unwrap(), want);
        }
        let audio = movie.audio().unwrap();
        assert_eq!(
            (audio.codec.as_str(), audio.sample_rate, audio.channels, audio.description.as_slice()),
            ("mp4a.40.2", 48000, 2, &[0x11u8, 0x90][..])
        );
        assert_eq!(audio.samples.len(), 10);
    }

    #[test]
    fn hevc_codec_strings_follow_rfc_6381() {
        let mut record = vec![1u8, 0x01, 0x60, 0, 0, 0, 0x90, 0, 0, 0, 0, 0, 93];
        record.extend_from_slice(&[0; 10]);
        assert_eq!(hevc_codec(&record, "hvc1"), "hvc1.1.6.L93.90");
    }
}
