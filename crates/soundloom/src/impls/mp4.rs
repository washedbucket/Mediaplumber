//! ISO base media files (`.m4a`, `.mp4`, `.m4b`, `.mov`): reads the sample tables of every audio track and hands out
//! the samples in file order. AAC (esds), ALAC (alac cookie) and MP3 tracks are recognized.

use crate::core::audio::Channels;
use crate::core::codecs::audio::well_known::*;
use crate::core::codecs::audio::{AudioCodecId, AudioCodecParameters};
use crate::core::errors::{Error, Result, SeekErrorKind};
use crate::core::formats::{FormatId, FormatInfo, FormatReader, Packet, Track};
use crate::core::units::TimeBase;

const INFO: FormatInfo =
    FormatInfo { format: FormatId::new(0x400), short_name: "isomp4", long_name: "ISO Base Media File Format" };

pub(crate) fn sniff(d: &[u8]) -> bool {
    d.len() >= 12 && matches!(&d[4..8], b"ftyp" | b"moov" | b"mdat" | b"free" | b"wide" | b"skip")
}

fn be32(d: &[u8], at: usize) -> Option<u32> {
    Some(u32::from_be_bytes(d.get(at..at + 4)?.try_into().ok()?))
}

fn be64(d: &[u8], at: usize) -> Option<u64> {
    Some(u64::from_be_bytes(d.get(at..at + 8)?.try_into().ok()?))
}

fn be16(d: &[u8], at: usize) -> Option<u16> {
    Some(u16::from_be_bytes(d.get(at..at + 2)?.try_into().ok()?))
}

/// The boxes of a byte range as (fourcc, payload).
fn boxes(d: &[u8]) -> Vec<([u8; 4], &[u8])> {
    let mut out = Vec::new();
    let mut at = 0;
    while at + 8 <= d.len() {
        let size = be32(d, at).unwrap_or(0) as u64;
        let kind: [u8; 4] = d[at + 4..at + 8].try_into().unwrap();
        let (head, size) = match size {
            0 => (8, (d.len() - at) as u64),
            1 => match be64(d, at + 8) {
                Some(s) => (16, s),
                None => break,
            },
            s => (8, s),
        };
        if size < head as u64 || at as u64 + size > d.len() as u64 {
            // A box that runs past the end (a truncated file): keep what is there.
            if size >= head as u64 {
                out.push((kind, &d[at + head..]));
            }
            break;
        }
        out.push((kind, &d[at + head..at + size as usize]));
        at += size as usize;
    }
    out
}

fn find<'a>(list: &[([u8; 4], &'a [u8])], kind: &[u8; 4]) -> Option<&'a [u8]> {
    list.iter().find(|(k, _)| k == kind).map(|(_, p)| *p)
}

/// One MPEG-4 descriptor: tag and payload.
fn descriptor(d: &[u8], at: &mut usize) -> Option<(u8, std::ops::Range<usize>)> {
    let tag = *d.get(*at)?;
    *at += 1;
    let mut len = 0usize;
    for _ in 0..4 {
        let b = *d.get(*at)?;
        *at += 1;
        len = len << 7 | (b & 0x7f) as usize;
        if b & 0x80 == 0 {
            break;
        }
    }
    let end = (*at + len).min(d.len());
    let r = *at..end;
    Some((tag, r))
}

/// (object type, decoder specific info) from an esds box payload.
fn esds(d: &[u8]) -> Option<(u8, Vec<u8>)> {
    let d = d.get(4..)?;
    let mut at = 0;
    let (tag, r) = descriptor(d, &mut at)?;
    if tag != 3 {
        return None;
    }
    let es = &d[r];
    let flags = *es.get(2)?;
    let mut p = 3;
    if flags & 0x80 != 0 {
        p += 2;
    }
    if flags & 0x40 != 0 {
        p += 1 + *es.get(p)? as usize;
    }
    if flags & 0x20 != 0 {
        p += 2;
    }
    let es = es.get(p..)?;
    let mut at = 0;
    let (tag, r) = descriptor(es, &mut at)?;
    if tag != 4 {
        return None;
    }
    let dc = &es[r];
    let object = *dc.first()?;
    let rest = dc.get(13..)?;
    let mut at = 0;
    let info = match descriptor(rest, &mut at) {
        Some((5, r)) => rest[r].to_vec(),
        _ => Vec::new(),
    };
    Some((object, info))
}

struct Sample {
    offset: u64,
    size: u32,
    pts: u64,
    dur: u32,
    track: u32,
    /// Frames to drop from the start and end of the decoded packet (edit list).
    trim_start: u32,
    trim_end: u32,
}

pub(crate) fn open(d: Vec<u8>) -> Result<Box<dyn FormatReader>> {
    let top = boxes(&d);
    let moov = find(&top, b"moov").ok_or(Error::DecodeError("mp4: no moov box"))?;
    let moov_boxes = boxes(moov);
    let movie_scale = find(&moov_boxes, b"mvhd")
        .and_then(|h| if *h.first()? == 1 { be32(h, 20) } else { be32(h, 12) })
        .unwrap_or(1000)
        .max(1);
    let mut tracks = Vec::new();
    let mut samples = Vec::new();
    let mut edits = Vec::new();
    for (kind, trak) in &moov_boxes {
        if kind != b"trak" {
            continue;
        }
        if let Some((t, s, e)) = read_track(trak) {
            edits.push((t.id, e));
            tracks.push(t);
            samples.extend(s);
        }
    }
    if tracks.is_empty() {
        return Err(Error::Unsupported("mp4: no audio track with a supported codec"));
    }
    read_fragments(&d, &top, find(&moov_boxes, b"mvex"), &mut tracks, &mut samples);
    apply_edits(&mut tracks, &mut samples, &edits, movie_scale);
    samples.sort_by_key(|s| s.offset);
    let tags = find(&moov_boxes, b"udta").map(ilst_tags).unwrap_or_default();
    Ok(Box::new(Mp4Reader { tracks, tags, samples, next: 0, data: d }))
}

/// The iTunes-style tags in `udta/meta/ilst`.
fn ilst_tags(udta: &[u8]) -> Vec<crate::core::meta::Tag> {
    let mut out = Vec::new();
    let Some(meta) = find(&boxes(udta), b"meta") else { return out };
    // `meta` is a full box: four bytes of version and flags come before its children.
    let Some(ilst) = meta.get(4..).and_then(|m| find(&boxes(m), b"ilst")) else { return out };
    for (kind, item) in boxes(ilst) {
        let key = match &kind {
            [0xa9, b'n', b'a', b'm'] => "TITLE",
            [0xa9, b'A', b'R', b'T'] => "ARTIST",
            [0xa9, b'a', b'l', b'b'] => "ALBUM",
            b"aART" => "ALBUMARTIST",
            [0xa9, b'd', b'a', b'y'] => "DATE",
            [0xa9, b'g', b'e', b'n'] => "GENRE",
            [0xa9, b'w', b'r', b't'] => "COMPOSER",
            [0xa9, b'c', b'm', b't'] => "COMMENT",
            b"trkn" => "TRACKNUMBER",
            b"disk" => "DISCNUMBER",
            _ => continue,
        };
        let inner = boxes(item);
        let Some(data) = find(&inner, b"data") else { continue };
        let Some(value) = data.get(8..) else { continue };
        let text = if matches!(&kind, b"trkn" | b"disk") {
            // Two reserved bytes, the number, then the total.
            match value.get(2..4) {
                Some(n) => u16::from_be_bytes([n[0], n[1]]).to_string(),
                None => continue,
            }
        } else {
            String::from_utf8_lossy(value).into_owned()
        };
        if !text.is_empty() && text != "0" {
            out.push(crate::core::meta::Tag { key: key.to_string(), value: text });
        }
    }
    out
}

/// Appends the samples of every `moof` fragment (fragmented MP4: `moov` holds only the track set-up).
fn read_fragments(
    d: &[u8],
    top: &[([u8; 4], &[u8])],
    mvex: Option<&[u8]>,
    tracks: &mut [Track],
    samples: &mut Vec<Sample>,
) {
    // Defaults per track: duration, size.
    let mut trex: Vec<(u32, u32, u32)> = Vec::new();
    for (kind, b) in mvex.map(boxes).unwrap_or_default() {
        if &kind == b"trex"
            && let (Some(id), Some(dur), Some(size)) = (be32(b, 4), be32(b, 12), be32(b, 16))
        {
            trex.push((id, dur, size));
        }
    }
    // Where each track's next fragment starts in media time.
    let mut next_ts: Vec<(u32, u64)> = tracks
        .iter()
        .map(|t| (t.id, samples.iter().filter(|s| s.track == t.id).map(|s| s.pts + s.dur as u64).max().unwrap_or(0)))
        .collect();
    for (kind, moof) in top {
        if kind != b"moof" {
            continue;
        }
        // The payload starts 8 bytes after the box, which is where `data_offset` counts from.
        let moof_start = (moof.as_ptr() as usize - d.as_ptr() as usize).saturating_sub(8);
        for (k, traf) in boxes(moof) {
            if &k != b"traf" {
                continue;
            }
            let tb = boxes(traf);
            let Some(tfhd) = find(&tb, b"tfhd") else { continue };
            let (Some(flags), Some(id)) = (be32(tfhd, 0).map(|v| v & 0xff_ffff), be32(tfhd, 4)) else { continue };
            if !tracks.iter().any(|t| t.id == id) {
                continue;
            }
            let mut at = 8;
            let mut base = moof_start as u64;
            if flags & 1 != 0 {
                base = be64(tfhd, at).unwrap_or(base);
                at += 8;
            }
            if flags & 2 != 0 {
                at += 4;
            }
            let (_, mut def_dur, mut def_size) = trex.iter().find(|t| t.0 == id).copied().unwrap_or((id, 0, 0));
            if flags & 8 != 0 {
                def_dur = be32(tfhd, at).unwrap_or(def_dur);
                at += 4;
            }
            if flags & 0x10 != 0 {
                def_size = be32(tfhd, at).unwrap_or(def_size);
            }
            let slot = next_ts.iter().position(|t| t.0 == id).unwrap();
            if let Some(tfdt) = find(&tb, b"tfdt") {
                next_ts[slot].1 =
                    if *tfdt.first().unwrap_or(&0) == 1 { be64(tfdt, 4) } else { be32(tfdt, 4).map(u64::from) }
                        .unwrap_or(next_ts[slot].1);
            }
            let mut cursor = base;
            for (k, trun) in boxes(traf) {
                if &k != b"trun" {
                    continue;
                }
                let (Some(tf), Some(count)) = (be32(trun, 0).map(|v| v & 0xff_ffff), be32(trun, 4)) else { continue };
                let mut p = 8;
                if tf & 1 != 0 {
                    cursor = (base as i64 + be32(trun, p).unwrap_or(0) as i32 as i64) as u64;
                    p += 4;
                }
                if tf & 4 != 0 {
                    p += 4;
                }
                for _ in 0..count {
                    let mut dur = def_dur;
                    let mut size = def_size;
                    if tf & 0x100 != 0 {
                        dur = be32(trun, p).unwrap_or(0);
                        p += 4;
                    }
                    if tf & 0x200 != 0 {
                        size = be32(trun, p).unwrap_or(0);
                        p += 4;
                    }
                    if tf & 0x400 != 0 {
                        p += 4;
                    }
                    if tf & 0x800 != 0 {
                        p += 4;
                    }
                    samples.push(Sample {
                        offset: cursor,
                        size,
                        pts: next_ts[slot].1,
                        dur,
                        track: id,
                        trim_start: 0,
                        trim_end: 0,
                    });
                    cursor += size as u64;
                    next_ts[slot].1 += dur as u64;
                }
            }
        }
    }
    for t in tracks.iter_mut() {
        if t.num_frames.unwrap_or(0) == 0 {
            t.num_frames = next_ts.iter().find(|n| n.0 == t.id).map(|n| n.1);
        }
    }
}

/// (first media time kept, length of the kept part in movie time) of a track's first non-empty edit.
type Edit = Option<(u64, Option<u64>)>;

/// Turns the first edit of each track into frames to drop at the start and end (the encoder delay and padding).
/// Current limit: only the first non-empty edit counts and a leading empty edit (silence before the track) is ignored;
/// upgrade when a file with several edits or a start offset turns up.
fn apply_edits(tracks: &mut [Track], samples: &mut [Sample], edits: &[(u32, Edit)], movie_scale: u32) {
    for t in tracks.iter_mut() {
        let Some((start, seg)) = edits.iter().find(|e| e.0 == t.id).and_then(|e| e.1) else { continue };
        let scale = t.time_base.map_or(1, |b| b.denom) as u64;
        let mut idx: Vec<usize> = (0..samples.len()).filter(|&i| samples[i].track == t.id).collect();
        idx.sort_by_key(|&i| samples[i].pts);
        let total: u64 = idx.iter().map(|&i| samples[i].dur as u64).sum();
        let keep =
            seg.filter(|&s| s > 0).map(|s| s * scale / movie_scale as u64).unwrap_or(total.saturating_sub(start));
        let end_cut = total.saturating_sub(start + keep);
        let mut left = start;
        for &i in &idx {
            let cut = left.min(samples[i].dur as u64);
            samples[i].trim_start = cut as u32;
            left -= cut;
        }
        let mut left = end_cut;
        for &i in idx.iter().rev() {
            let cut = left.min(samples[i].dur as u64 - samples[i].trim_start as u64);
            samples[i].trim_end = cut as u32;
            left -= cut;
        }
        t.delay = Some(start as u32);
        t.padding = Some(end_cut as u32);
        t.num_frames = Some(keep);
    }
}

fn read_track(trak: &[u8]) -> Option<(Track, Vec<Sample>, Edit)> {
    let tb = boxes(trak);
    let tkhd = find(&tb, b"tkhd")?;
    let id = if *tkhd.first()? == 1 { be32(tkhd, 20)? } else { be32(tkhd, 12)? };
    let mdia = boxes(find(&tb, b"mdia")?);
    let hdlr = find(&mdia, b"hdlr")?;
    if hdlr.get(8..12)? != b"soun" {
        return None;
    }
    let mdhd = find(&mdia, b"mdhd")?;
    let (timescale, duration) = if *mdhd.first()? == 1 {
        (be32(mdhd, 20)?, be64(mdhd, 24)?)
    } else {
        (be32(mdhd, 12)?, be32(mdhd, 16)? as u64)
    };
    let minf = boxes(find(&mdia, b"minf")?);
    let stbl = boxes(find(&minf, b"stbl")?);
    let params = read_entry(find(&stbl, b"stsd")?)?;

    // Time to sample: per sample duration.
    let stts = find(&stbl, b"stts")?;
    let mut durs: Vec<u32> = Vec::new();
    for i in 0..be32(stts, 4)? as usize {
        let (n, delta) = (be32(stts, 8 + i * 8)?, be32(stts, 12 + i * 8)?);
        durs.extend(std::iter::repeat_n(delta, n as usize));
    }
    // Sample sizes.
    let stsz = find(&stbl, b"stsz")?;
    let fixed = be32(stsz, 4)?;
    let count = be32(stsz, 8)? as usize;
    let sizes: Vec<u32> = if fixed != 0 {
        vec![fixed; count]
    } else {
        (0..count).map(|i| be32(stsz, 12 + i * 4)).collect::<Option<_>>()?
    };
    // Chunk offsets and sample-to-chunk runs.
    let offsets: Vec<u64> = if let Some(co) = find(&stbl, b"stco") {
        (0..be32(co, 4)? as usize).map(|i| be32(co, 8 + i * 4).map(u64::from)).collect::<Option<_>>()?
    } else {
        let co = find(&stbl, b"co64")?;
        (0..be32(co, 4)? as usize).map(|i| be64(co, 8 + i * 8)).collect::<Option<_>>()?
    };
    let stsc = find(&stbl, b"stsc")?;
    let runs: Vec<(u32, u32)> = (0..be32(stsc, 4)? as usize)
        .map(|i| Some((be32(stsc, 8 + i * 12)?, be32(stsc, 12 + i * 12)?)))
        .collect::<Option<_>>()?;

    let mut out = Vec::with_capacity(count);
    let (mut s, mut pts) = (0usize, 0u64);
    for (c, &chunk_off) in offsets.iter().enumerate() {
        let chunk_no = c as u32 + 1;
        let per = runs.iter().rev().find(|(first, _)| *first <= chunk_no).map_or(0, |r| r.1) as usize;
        let mut off = chunk_off;
        for _ in 0..per {
            let (Some(&size), Some(&dur)) = (sizes.get(s), durs.get(s)) else { break };
            out.push(Sample { offset: off, size, pts, dur, track: id, trim_start: 0, trim_end: 0 });
            off += size as u64;
            pts += dur as u64;
            s += 1;
        }
    }
    // The edit list: the first non-empty edit says where the real audio starts and how long it lasts.
    let edit = find(&tb, b"edts").and_then(|e| find(&boxes(e), b"elst")).and_then(|elst| {
        let v1 = *elst.first()? == 1;
        (0..be32(elst, 4)? as usize).find_map(|i| {
            let (seg, time) = if v1 {
                (be64(elst, 8 + i * 20)?, be64(elst, 16 + i * 20)? as i64)
            } else {
                (be32(elst, 8 + i * 12)? as u64, be32(elst, 12 + i * 12)? as i32 as i64)
            };
            (time >= 0).then_some((time as u64, (seg > 0).then_some(seg)))
        })
    });
    let mut t = Track::new(id);
    t.time_base = Some(TimeBase::new(1, timescale.max(1)));
    t.num_frames = Some(duration);
    t.codec_params = Some(params.into());
    Some((t, out, edit))
}

fn read_entry(stsd: &[u8]) -> Option<AudioCodecParameters> {
    let entries = boxes(stsd.get(8..)?);
    let (kind, e) = entries.first()?;
    let channels = be16(e, 16)? as usize;
    let rate = be32(e, 24)? >> 16;
    let version = be16(e, 8)?;
    let children = boxes(e.get(
        28 + if version == 1 {
            16
        } else if version == 2 {
            36
        } else {
            0
        }..,
    )?);
    let mut p = AudioCodecParameters::new();
    let codec: AudioCodecId;
    match kind {
        b"mp4a" => {
            let (object, info) = esds(find(&children, b"esds")?)?;
            match object {
                0x40 | 0x66..=0x68 => {
                    codec = CODEC_ID_AAC;
                    let asc = parse_asc(&info)?;
                    p.with_sample_rate(asc.rate).with_channels(Channels::for_count(asc.channels));
                    p.profile = Some(asc.object as u16);
                    p.with_extra_data(info.into_boxed_slice());
                }
                0x69 | 0x6b => {
                    codec = CODEC_ID_MP3;
                    p.with_sample_rate(rate).with_channels(Channels::for_count(channels.max(1)));
                }
                _ => return None,
            }
        }
        b"alac" => {
            codec = CODEC_ID_ALAC;
            let cookie = find(&children, b"alac")?.get(4..)?;
            // The cookie holds the real rate, channel count and bit depth.
            p.with_sample_rate(be32(cookie, 20).unwrap_or(rate))
                .with_channels(Channels::for_count(*cookie.get(9)? as usize));
            p.with_bits_per_sample(*cookie.get(5)? as u32);
            p.with_extra_data(cookie.to_vec().into_boxed_slice());
        }
        _ => return None,
    }
    p.for_codec(codec);
    Some(p)
}

/// The parts of an AudioSpecificConfig the decoder front end needs.
pub(crate) struct Asc {
    pub object: u32,
    pub rate: u32,
    pub channels: usize,
    /// GASpecificConfig frameLengthFlag: 960-line frames.
    pub frame960: bool,
}

pub(crate) const AAC_RATES: [u32; 13] =
    [96_000, 88_200, 64_000, 48_000, 44_100, 32_000, 24_000, 22_050, 16_000, 12_000, 11_025, 8_000, 7_350];

pub(crate) fn parse_asc(d: &[u8]) -> Option<Asc> {
    let mut pos = 0usize;
    let mut bits = |n: usize| -> Option<u32> {
        let mut v = 0u32;
        for _ in 0..n {
            let b = d.get(pos >> 3)?;
            v = v << 1 | ((b >> (7 - (pos & 7))) & 1) as u32;
            pos += 1;
        }
        Some(v)
    };
    let mut object = bits(5)?;
    if object == 31 {
        object = 32 + bits(6)?;
    }
    let idx = bits(4)? as usize;
    let rate = if idx == 15 { bits(24)? } else { *AAC_RATES.get(idx)? };
    let cfg = bits(4)? as usize;
    let channels = match cfg {
        1..=6 => cfg,
        7 => 8,
        // channel config 0 needs a program config element
        _ => return None,
    };
    // Explicit SBR signalling puts the real object type behind the extension rate.
    let inner = if object == 5 || object == 29 {
        if bits(4)? == 15 {
            bits(24)?;
        }
        bits(5)?
    } else {
        object
    };
    let frame960 = matches!(inner, 1 | 2 | 3 | 4 | 6 | 7 | 17 | 19 | 20 | 21 | 22 | 23) && bits(1)? == 1;
    Some(Asc { object, rate, channels, frame960 })
}

struct Mp4Reader {
    tracks: Vec<Track>,
    tags: Vec<crate::core::meta::Tag>,
    samples: Vec<Sample>,
    next: usize,
    data: Vec<u8>,
}

impl FormatReader for Mp4Reader {
    fn format_info(&self) -> &FormatInfo {
        &INFO
    }

    fn tracks(&self) -> &[Track] {
        &self.tracks
    }

    fn metadata(&self) -> &[crate::core::meta::Tag] {
        &self.tags
    }

    fn seek_ts(&mut self, track_id: u32, ts: u64) -> Result<u64> {
        // The last sample of the track that starts at or before the target; every audio sample is a sync sample.
        let at = self
            .samples
            .iter()
            .rposition(|s| s.track == track_id && s.pts <= ts)
            .or_else(|| self.samples.iter().position(|s| s.track == track_id))
            .ok_or(Error::SeekError(SeekErrorKind::OutOfRange))?;
        self.next = at;
        Ok(self.samples[at].pts)
    }

    fn next_packet(&mut self) -> Result<Option<Packet>> {
        while let Some(s) = self.samples.get(self.next) {
            self.next += 1;
            let (a, b) = (s.offset as usize, s.offset as usize + s.size as usize);
            if let Some(bytes) = self.data.get(a..b) {
                let mut packet = Packet::new(s.track, s.pts, s.dur as u64, bytes);
                (packet.trim_start, packet.trim_end) = (s.trim_start, s.trim_end);
                return Ok(Some(packet));
            }
        }
        Ok(None)
    }
}
