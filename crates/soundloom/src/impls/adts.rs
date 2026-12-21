//! Raw AAC in ADTS framing (`.aac`): each frame becomes one packet without its header, and the track carries a
//! synthesized AudioSpecificConfig.

use crate::core::audio::Channels;
use crate::core::codecs::audio::AudioCodecParameters;
use crate::core::codecs::audio::well_known::CODEC_ID_AAC;
use crate::core::errors::{Error, Result, SeekErrorKind};
use crate::core::formats::{FormatId, FormatInfo, FormatReader, Packet, Track};
use crate::core::units::TimeBase;
use crate::impls::mp4::AAC_RATES;

const INFO: FormatInfo =
    FormatInfo { format: FormatId::new(0x401), short_name: "aac", long_name: "Advanced Audio Coding (ADTS)" };

struct Adts {
    profile: u32,
    rate_idx: usize,
    channels: usize,
    header: usize,
    len: usize,
}

fn parse(d: &[u8]) -> Option<Adts> {
    if d.len() < 7 || d[0] != 0xff || d[1] & 0xf6 != 0xf0 {
        return None;
    }
    let rate_idx = ((d[2] >> 2) & 15) as usize;
    let cfg = ((d[2] & 1) << 2 | d[3] >> 6) as usize;
    let len = ((d[3] & 3) as usize) << 11 | (d[4] as usize) << 3 | (d[5] >> 5) as usize;
    let header = if d[1] & 1 == 0 { 9 } else { 7 };
    if rate_idx >= AAC_RATES.len() || cfg == 0 || cfg > 7 || len < header {
        return None;
    }
    Some(Adts { profile: (d[2] >> 6) as u32 + 1, rate_idx, channels: if cfg == 7 { 8 } else { cfg }, header, len })
}

fn find_frame(d: &[u8], from: usize) -> Option<(usize, Adts)> {
    (from..d.len().saturating_sub(7)).find_map(|i| {
        let h = parse(&d[i..])?;
        let next = i + h.len;
        let ok = next + 7 > d.len() || parse(&d[next..]).is_some_and(|n| n.rate_idx == h.rate_idx);
        ok.then_some((i, h))
    })
}

pub(crate) fn sniff(d: &[u8]) -> bool {
    find_frame(d, 0).is_some_and(|(i, _)| i < 4096)
}

pub(crate) fn open(d: Vec<u8>) -> Result<Box<dyn FormatReader>> {
    let (first, h) = find_frame(&d, 0).ok_or(Error::DecodeError("aac: no ADTS frame found"))?;
    let cfg = if h.channels == 8 { 7 } else { h.channels } as u32;
    let asc = (h.profile << 11 | (h.rate_idx as u32) << 7 | cfg << 3) as u16;
    let mut p = AudioCodecParameters::new();
    p.for_codec(CODEC_ID_AAC)
        .with_sample_rate(AAC_RATES[h.rate_idx])
        .with_channels(Channels::for_count(h.channels))
        .with_extra_data(asc.to_be_bytes().to_vec().into_boxed_slice());
    p.profile = Some(h.profile as u16);
    p.max_frames_per_packet = Some(1024);
    let mut t = Track::new(0);
    t.time_base = Some(TimeBase::new(1, AAC_RATES[h.rate_idx]));
    t.codec_params = Some(p.into());
    Ok(Box::new(AdtsReader { tracks: vec![t], data: d, pos: first, first, ts: 0 }))
}

struct AdtsReader {
    tracks: Vec<Track>,
    data: Vec<u8>,
    pos: usize,
    first: usize,
    ts: u64,
}

impl FormatReader for AdtsReader {
    fn format_info(&self) -> &FormatInfo {
        &INFO
    }

    fn tracks(&self) -> &[Track] {
        &self.tracks
    }

    fn seek_ts(&mut self, _track_id: u32, ts: u64) -> Result<u64> {
        // Current limit: frames have no index, so a seek walks from the start; upgrade to a sparse index for long files.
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
        let Some((at, h)) = find_frame(&self.data, self.pos) else { return Ok(None) };
        let end = at + h.len;
        if end > self.data.len() {
            return Ok(None);
        }
        self.pos = end;
        let p = Packet::new(0, self.ts, 1024, &self.data[at + h.header..end]);
        self.ts += 1024;
        Ok(Some(p))
    }
}
