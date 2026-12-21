//! Ogg container: splits the pages of every logical stream into packets and hands out the audio packets of Vorbis and
//! Opus and FLAC-in-Ogg streams in file order. Other codecs in the file (Speex, video) are skipped.

use crate::core::audio::Channels;
use crate::core::codecs::audio::AudioCodecParameters;
use crate::core::codecs::audio::well_known::*;
use crate::core::errors::{Error, Result, SeekErrorKind};
use crate::core::formats::{FormatId, FormatInfo, FormatReader, Packet, Track};
use crate::core::units::TimeBase;

const INFO: FormatInfo = FormatInfo { format: FormatId::new(0x500), short_name: "ogg", long_name: "Ogg" };

pub(crate) fn sniff(d: &[u8]) -> bool {
    d.starts_with(b"OggS")
}

struct Raw {
    serial: u32,
    data: Vec<u8>,
    /// Granule position of the page this packet ended on, when it was that page's last packet.
    granule: Option<i64>,
}

/// Every packet of the file, with the logical stream it belongs to.
fn packets(d: &[u8]) -> Vec<Raw> {
    let mut out: Vec<Raw> = Vec::new();
    let mut partial: Vec<(u32, Vec<u8>)> = Vec::new();
    let mut pos = 0;
    while pos + 27 <= d.len() {
        if &d[pos..pos + 4] != b"OggS" {
            // lost sync: look for the next page
            pos += 1;
            continue;
        }
        let nseg = d[pos + 26] as usize;
        if pos + 27 + nseg > d.len() {
            break;
        }
        let granule = i64::from_le_bytes(d[pos + 6..pos + 14].try_into().unwrap());
        let serial = u32::from_le_bytes(d[pos + 14..pos + 18].try_into().unwrap());
        let lacing = &d[pos + 27..pos + 27 + nseg];
        let body = pos + 27 + nseg;
        let size: usize = lacing.iter().map(|&l| l as usize).sum();
        if body + size > d.len() {
            break;
        }
        let slot = match partial.iter().position(|(s, _)| *s == serial) {
            Some(i) => i,
            None => {
                partial.push((serial, Vec::new()));
                partial.len() - 1
            }
        };
        let mut at = body;
        let first_new = out.len();
        for &l in lacing {
            partial[slot].1.extend_from_slice(&d[at..at + l as usize]);
            at += l as usize;
            if l < 255 {
                out.push(Raw { serial, data: std::mem::take(&mut partial[slot].1), granule: None });
            }
        }
        if granule >= 0 && out.len() > first_new {
            out.last_mut().unwrap().granule = Some(granule);
        }
        pos = body + size;
    }
    out
}

struct Stream {
    serial: u32,
    track: u32,
    skip: usize,
    skip0: usize,
    /// Opus packets carry their duration in the TOC byte, so their times are exact.
    opus: bool,
}

pub(crate) fn open(d: Vec<u8>) -> Result<Box<dyn FormatReader>> {
    let all = packets(&d);
    let mut tracks = Vec::new();
    let mut streams: Vec<Stream> = Vec::new();
    let mut seen = Vec::new();
    for p in &all {
        if seen.contains(&p.serial) {
            continue;
        }
        seen.push(p.serial);
        let id = tracks.len() as u32;
        let mut params = AudioCodecParameters::new();
        let skip;
        let mut opus_skip = None;
        if p.data.len() >= 30 && p.data[0] == 1 && &p.data[1..7] == b"vorbis" {
            let (channels, rate) = (p.data[11] as usize, u32::from_le_bytes(p.data[12..16].try_into().unwrap()));
            if channels == 0 || rate == 0 {
                continue;
            }
            // The decoder gets the three header packets, each prefixed by its length.
            let heads: Vec<&Raw> = all.iter().filter(|r| r.serial == p.serial).take(3).collect();
            if heads.len() < 3 {
                continue;
            }
            let mut extra = Vec::new();
            for h in heads {
                extra.extend_from_slice(&(h.data.len() as u32).to_be_bytes());
                extra.extend_from_slice(&h.data);
            }
            params
                .for_codec(CODEC_ID_VORBIS)
                .with_sample_rate(rate)
                .with_channels(Channels::for_count(channels))
                .with_extra_data(extra.into_boxed_slice());
            skip = 3;
        } else if let Some((pre_skip, _)) = super::opus::head(&p.data) {
            let channels = p.data[9] as usize;
            if channels == 0 || (channels > 2 && p.data[18] == 0) {
                continue;
            }
            params
                .for_codec(CODEC_ID_OPUS)
                .with_sample_rate(48000)
                .with_channels(Channels::for_count(channels))
                .with_extra_data(p.data.clone().into_boxed_slice());
            skip = 2;
            opus_skip = Some(pre_skip as u64);
        } else if p.data.len() >= 51 && p.data[0] == 0x7f && &p.data[1..5] == b"FLAC" {
            let info = &p.data[17..51];
            let rate = (info[10] as u32) << 12 | (info[11] as u32) << 4 | (info[12] as u32) >> 4;
            let channels = ((info[12] >> 1) & 7) as usize + 1;
            let bits = (((info[12] & 1) << 4) | (info[13] >> 4)) as u32 + 1;
            params
                .for_codec(CODEC_ID_FLAC)
                .with_sample_rate(rate)
                .with_channels(Channels::for_count(channels))
                .with_bits_per_sample(bits)
                .with_extra_data(info.to_vec().into_boxed_slice());
            skip = 1 + u16::from_be_bytes([p.data[7], p.data[8]]) as usize;
        } else {
            continue;
        }
        let mut t = Track::new(id);
        t.time_base = params.sample_rate.map(|r| TimeBase::new(1, r));
        t.num_frames = all
            .iter()
            .filter(|r| r.serial == p.serial)
            .filter_map(|r| r.granule)
            .max()
            .filter(|&g| g > 0)
            .map(|g| g as u64 - opus_skip.unwrap_or(0).min(g as u64));
        t.codec_params = Some(params.into());
        tracks.push(t);
        streams.push(Stream { serial: p.serial, track: id, skip, skip0: skip, opus: opus_skip.is_some() });
    }
    if tracks.is_empty() {
        return Err(Error::Unsupported("ogg: no Vorbis, Opus or FLAC stream found"));
    }
    // The comment header: the second packet of a Vorbis stream (after "\x03vorbis") or a FLAC `VORBIS_COMMENT` block.
    let mut tags = Vec::new();
    for s in &streams {
        for r in all.iter().filter(|r| r.serial == s.serial).skip(1).take(s.skip.max(1)) {
            if r.data.starts_with(b"OpusTags") {
                tags.extend(super::tags::vorbis_comment(&r.data[8..]));
            } else if r.data.len() > 7 && r.data[0] == 3 && &r.data[1..7] == b"vorbis" {
                tags.extend(super::tags::vorbis_comment(&r.data[7..]));
            } else if r.data.len() > 4 && r.data[0] & 0x7f == 4 {
                tags.extend(super::tags::vorbis_comment(&r.data[4..]));
            }
        }
    }
    Ok(Box::new(OggReader { tracks, tags, streams, all, next: 0, ts: Vec::new() }))
}

struct OggReader {
    tracks: Vec<Track>,
    tags: Vec<crate::core::meta::Tag>,
    streams: Vec<Stream>,
    all: Vec<Raw>,
    next: usize,
    /// Last granule position seen per track.
    ts: Vec<u64>,
}

impl FormatReader for OggReader {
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
        // Replays the file from the header packets and stops before the first packet of the track that starts after
        // the target. Current limit: packet times are page granules, so the landing point is only page-accurate.
        self.next = 0;
        self.ts = vec![0; self.tracks.len()];
        for s in &mut self.streams {
            s.skip = s.skip0;
        }
        let mut best = (0usize, self.ts.clone(), self.streams.iter().map(|s| s.skip).collect::<Vec<_>>(), 0u64);
        loop {
            let state = (self.next, self.ts.clone(), self.streams.iter().map(|s| s.skip).collect::<Vec<_>>());
            match self.next_packet()? {
                Some(p) if p.track_id == track_id => {
                    if p.pts > ts {
                        break;
                    }
                    best = (state.0, state.1, state.2, p.pts);
                }
                Some(_) => {}
                None => break,
            }
        }
        self.next = best.0;
        self.ts = best.1;
        for (s, k) in self.streams.iter_mut().zip(best.2) {
            s.skip = k;
        }
        if self.next >= self.all.len() {
            return Err(Error::SeekError(SeekErrorKind::OutOfRange));
        }
        Ok(best.3)
    }

    fn next_packet(&mut self) -> Result<Option<Packet>> {
        self.ts.resize(self.tracks.len(), 0);
        while let Some(p) = self.all.get(self.next) {
            self.next += 1;
            let Some(s) = self.streams.iter_mut().find(|s| s.serial == p.serial) else { continue };
            if s.skip > 0 {
                s.skip -= 1;
                continue;
            }
            let t = s.track as usize;
            // Current limit: a packet's duration is not known without parsing the codec, so the timestamp is the granule
            // position of the last page that ended before it, upgrade when callers need sample-accurate seeking.
            let pts = self.ts[t];
            if s.opus {
                let dur = super::opus::packet_samples(&p.data);
                self.ts[t] += dur;
                return Ok(Some(Packet::new(s.track, pts, dur, &p.data[..])));
            }
            if let Some(g) = p.granule.filter(|&g| g > 0) {
                self.ts[t] = g as u64;
            }
            return Ok(Some(Packet::new(s.track, pts, 0, &p.data[..])));
        }
        Ok(None)
    }
}
