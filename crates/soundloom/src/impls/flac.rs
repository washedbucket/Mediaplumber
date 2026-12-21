//! FLAC: the native-container reader and the decoder. The bit reader, CRCs, subframe and frame decoding come from
//! Cascade's media framework (`media-framework/src/flac.rs`, same BSD 3-Clause license).

use crate::core::audio::{AudioSpec, Channels, GenericAudioBufferRef};
use crate::core::codecs::CodecInfo;
use crate::core::codecs::audio::well_known::CODEC_ID_FLAC;
use crate::core::codecs::audio::{AudioCodecParameters, AudioDecoder, AudioDecoderOptions};
use crate::core::errors::{Error, SeekErrorKind};
use crate::core::formats::{FormatId, FormatInfo, FormatReader, Packet, Track};
use crate::core::units::TimeBase;

type Result<T> = std::result::Result<T, &'static str>;

fn err(s: &'static str) -> &'static str {
    s
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct StreamInfo {
    sample_rate: u32,
    channels: u32,
    bits_per_sample: u32,
    total_samples: u64,
    min_block: u32,
    max_block: u32,
    md5: [u8; 16],
}

struct Bits<'a> {
    data: &'a [u8],
    /// in bits
    pos: usize,
}

impl<'a> Bits<'a> {
    fn new(data: &'a [u8]) -> Self {
        Self { data, pos: 0 }
    }
    fn bit(&mut self) -> Result<u32> {
        let byte = *self.data.get(self.pos >> 3).ok_or_else(|| err("the frame ends early"))?;
        let b = (byte >> (7 - (self.pos & 7))) & 1;
        self.pos += 1;
        Ok(b as u32)
    }
    fn bits(&mut self, n: u32) -> Result<u32> {
        let mut v = 0u64;
        let mut left = n;
        while left > 0 {
            if self.pos & 7 == 0 && left >= 8 {
                let byte = *self.data.get(self.pos >> 3).ok_or_else(|| err("the frame ends early"))?;
                v = (v << 8) | byte as u64;
                self.pos += 8;
                left -= 8;
            } else {
                v = (v << 1) | self.bit()? as u64;
                left -= 1;
            }
        }
        Ok(v as u32)
    }
    fn signed(&mut self, n: u32) -> Result<i32> {
        if n == 0 {
            return Ok(0);
        }
        let v = self.bits(n)? as i64;
        Ok(((v << (64 - n)) >> (64 - n)) as i32)
    }
    fn unary(&mut self) -> Result<u32> {
        let mut n = 0;
        while self.bit()? == 0 {
            n += 1;
            if n > 1 << 20 {
                return Err(err("a unary code is too long"));
            }
        }
        Ok(n)
    }
    fn align(&mut self) {
        self.pos = (self.pos + 7) & !7;
    }
    fn byte_pos(&self) -> usize {
        self.pos >> 3
    }
}

fn crc8(data: &[u8]) -> u8 {
    let mut c = 0u8;
    for &b in data {
        c ^= b;
        for _ in 0..8 {
            c = if c & 0x80 != 0 { (c << 1) ^ 0x07 } else { c << 1 };
        }
    }
    c
}

fn crc16(data: &[u8]) -> u16 {
    let mut c = 0u16;
    for &b in data {
        c ^= (b as u16) << 8;
        for _ in 0..8 {
            c = if c & 0x8000 != 0 { (c << 1) ^ 0x8005 } else { c << 1 };
        }
    }
    c
}

fn utf8_number(r: &mut Bits) -> Result<u64> {
    let first = r.bits(8)?;
    let (mut v, extra) = match first {
        x if x & 0x80 == 0 => (x as u64, 0),
        x if x & 0xE0 == 0xC0 => ((x & 0x1F) as u64, 1),
        x if x & 0xF0 == 0xE0 => ((x & 0x0F) as u64, 2),
        x if x & 0xF8 == 0xF0 => ((x & 0x07) as u64, 3),
        x if x & 0xFC == 0xF8 => ((x & 0x03) as u64, 4),
        x if x & 0xFE == 0xFC => ((x & 0x01) as u64, 5),
        0xFE => (0, 6),
        _ => return Err(err("bad frame number")),
    };
    for _ in 0..extra {
        let b = r.bits(8)?;
        if b & 0xC0 != 0x80 {
            return Err(err("bad frame number"));
        }
        v = (v << 6) | (b & 0x3F) as u64;
    }
    Ok(v)
}

fn residual(r: &mut Bits, block: usize, order: usize, out: &mut [i64]) -> Result<()> {
    let method = r.bits(2)?;
    if method > 1 {
        return Err(err("unknown residual coding"));
    }
    let param_bits = if method == 0 { 4 } else { 5 };
    let escape = (1 << param_bits) - 1;
    let partition_order = r.bits(4)?;
    let partitions = 1usize << partition_order;
    if !block.is_multiple_of(partitions) || block / partitions < order {
        return Err(err("bad residual partitioning"));
    }
    let mut i = order;
    for p in 0..partitions {
        let count = if p == 0 { block / partitions - order } else { block / partitions };
        let k = r.bits(param_bits)?;
        if k == escape {
            let bits = r.bits(5)?;
            for _ in 0..count {
                out[i] = r.signed(bits)? as i64;
                i += 1;
            }
        } else {
            for _ in 0..count {
                let q = r.unary()? as u64;
                let v = (q << k) | r.bits(k)? as u64;
                out[i] = ((v >> 1) as i64) ^ -((v & 1) as i64);
                i += 1;
            }
        }
    }
    Ok(())
}

fn subframe(r: &mut Bits, block: usize, bps: u32) -> Result<Vec<i64>> {
    if r.bit()? != 0 {
        return Err(err("bad subframe padding"));
    }
    let kind = r.bits(6)?;
    let mut wasted = 0;
    if r.bit()? == 1 {
        wasted = r.unary()? + 1;
    }
    let bps = bps - wasted;
    let mut s = vec![0i64; block];
    match kind {
        0 => {
            let v = r.signed(bps)? as i64;
            s.iter_mut().for_each(|x| *x = v);
        }
        1 => {
            for x in s.iter_mut() {
                *x = r.signed(bps)? as i64;
            }
        }
        8..=12 => {
            let order = (kind - 8) as usize;
            for x in s.iter_mut().take(order) {
                *x = r.signed(bps)? as i64;
            }
            let mut res = vec![0i64; block];
            residual(r, block, order, &mut res)?;
            for i in order..block {
                let p = match order {
                    0 => 0,
                    1 => s[i - 1],
                    2 => 2 * s[i - 1] - s[i - 2],
                    3 => 3 * s[i - 1] - 3 * s[i - 2] + s[i - 3],
                    _ => 4 * s[i - 1] - 6 * s[i - 2] + 4 * s[i - 3] - s[i - 4],
                };
                s[i] = p + res[i];
            }
        }
        32..=63 => {
            let order = (kind - 31) as usize;
            for x in s.iter_mut().take(order) {
                *x = r.signed(bps)? as i64;
            }
            let precision = r.bits(4)? + 1;
            if precision == 16 {
                return Err(err("bad LPC precision"));
            }
            let shift = r.signed(5)?;
            if shift < 0 {
                return Err(err("negative LPC shift"));
            }
            let coefs: Vec<i64> = (0..order).map(|_| r.signed(precision).map(|c| c as i64)).collect::<Result<_>>()?;
            let mut res = vec![0i64; block];
            residual(r, block, order, &mut res)?;
            for i in order..block {
                let mut acc = 0i64;
                for (j, c) in coefs.iter().enumerate() {
                    acc += c * s[i - 1 - j];
                }
                s[i] = (acc >> shift) + res[i];
            }
        }
        _ => return Err(err("reserved subframe type")),
    }
    if wasted > 0 {
        s.iter_mut().for_each(|x| *x <<= wasted);
    }
    Ok(s)
}

/// Decodes one frame starting at `data`; returns the interleaved samples and the bytes used.
fn frame(data: &[u8], info: &StreamInfo) -> Result<(Vec<i32>, usize)> {
    let mut r = Bits::new(data);
    if r.bits(14)? != 0x3FFE {
        return Err(err("lost frame sync"));
    }
    r.bit()?;
    let _variable = r.bit()?;
    let bs_code = r.bits(4)?;
    let sr_code = r.bits(4)?;
    let ch_code = r.bits(4)?;
    let bps_code = r.bits(3)?;
    r.bit()?;
    utf8_number(&mut r)?;
    let block = match bs_code {
        1 => 192,
        2..=5 => 576 << (bs_code - 2),
        6 => r.bits(8)? as usize + 1,
        7 => r.bits(16)? as usize + 1,
        8..=15 => 256 << (bs_code - 8),
        _ => return Err(err("reserved block size")),
    };
    match sr_code {
        12 => {
            r.bits(8)?;
        }
        13 | 14 => {
            r.bits(16)?;
        }
        15 => return Err(err("bad sample rate code")),
        _ => {}
    }
    let header_len = r.byte_pos();
    if r.bits(8)? as u8 != crc8(&data[..header_len]) {
        return Err(err("frame header CRC mismatch"));
    }
    let bps = match bps_code {
        0 => info.bits_per_sample,
        1 => 8,
        2 => 12,
        4 => 16,
        5 => 20,
        6 => 24,
        7 => 32,
        _ => return Err(err("reserved sample size")),
    };
    let channels = if ch_code < 8 {
        ch_code as usize + 1
    } else if ch_code <= 10 {
        2
    } else {
        return Err(err("reserved channel layout"));
    };
    let mut chans = Vec::with_capacity(channels);
    for c in 0..channels {
        // The side channel carries one extra bit.
        let extra = match (ch_code, c) {
            (8, 1) | (9, 0) | (10, 1) => 1,
            _ => 0,
        };
        chans.push(subframe(&mut r, block, bps + extra)?);
    }
    match ch_code {
        8 =>
        {
            #[allow(clippy::needless_range_loop)]
            for i in 0..block {
                chans[1][i] = chans[0][i] - chans[1][i];
            }
        }
        9 =>
        {
            #[allow(clippy::needless_range_loop)]
            for i in 0..block {
                chans[0][i] += chans[1][i];
            }
        }
        10 =>
        {
            #[allow(clippy::needless_range_loop)]
            for i in 0..block {
                let mid = (chans[0][i] << 1) | (chans[1][i] & 1);
                let side = chans[1][i];
                chans[0][i] = (mid + side) >> 1;
                chans[1][i] = (mid - side) >> 1;
            }
        }
        _ => {}
    }
    r.align();
    let end = r.byte_pos();
    let crc = r.bits(16)? as u16;
    if crc != crc16(&data[..end]) {
        return Err(err("frame CRC mismatch"));
    }
    let mut out = Vec::with_capacity(block * channels);
    for i in 0..block {
        for ch in &chans {
            out.push(ch[i] as i32);
        }
    }
    Ok((out, end + 2))
}

fn parse_streaminfo(body: &[u8]) -> Result<StreamInfo> {
    if body.len() < 34 {
        return Err(err("short STREAMINFO"));
    }
    let mut r = Bits::new(body);
    let min_block = r.bits(16)?;
    let max_block = r.bits(16)?;
    r.bits(24)?;
    r.bits(24)?;
    let sample_rate = r.bits(20)?;
    let channels = r.bits(3)? + 1;
    let bits_per_sample = r.bits(5)? + 1;
    let total_samples = ((r.bits(4)? as u64) << 32) | r.bits(32)? as u64;
    let mut md5 = [0u8; 16];
    md5.copy_from_slice(&body[18..34]);
    Ok(StreamInfo { sample_rate, channels, bits_per_sample, total_samples, min_block, max_block, md5 })
}

const INFO: FormatInfo =
    FormatInfo { format: FormatId::new(0x200), short_name: "flac", long_name: "Free Lossless Audio Codec Native" };

fn id3_len(d: &[u8]) -> usize {
    if d.len() > 10 && &d[..3] == b"ID3" {
        10 + d[6..10].iter().fold(0usize, |a, b| (a << 7) | (*b as usize & 0x7F))
    } else {
        0
    }
}

pub(crate) fn sniff(d: &[u8]) -> bool {
    let at = id3_len(d);
    d.get(at..at + 4) == Some(b"fLaC")
}

/// Reads FLAC frames out of a native `.flac` file, one packet per frame.
pub struct FlacReader {
    tracks: Vec<Track>,
    tags: Vec<crate::core::meta::Tag>,
    info: StreamInfo,
    data: Vec<u8>,
    pos: usize,
    first: usize,
    ts: u64,
}

pub(crate) fn open(data: Vec<u8>) -> crate::core::errors::Result<Box<dyn FormatReader>> {
    let mut at = id3_len(&data);
    if data.get(at..at + 4) != Some(b"fLaC") {
        return Err(Error::DecodeError("flac: missing fLaC marker"));
    }
    at += 4;
    let mut found = None;
    let mut tags = super::tags::id3v2(&data);
    loop {
        let head = data.get(at..at + 4).ok_or(Error::DecodeError("flac: metadata ends early"))?;
        let last = head[0] & 0x80 != 0;
        let kind = head[0] & 0x7F;
        let len = ((head[1] as usize) << 16) | ((head[2] as usize) << 8) | head[3] as usize;
        let body = data.get(at + 4..at + 4 + len).ok_or(Error::DecodeError("flac: metadata ends early"))?;
        if kind == 4 {
            tags.extend(super::tags::vorbis_comment(body));
        }
        if kind == 0 {
            found = Some((parse_streaminfo(body).map_err(Error::DecodeError)?, body.to_vec()));
        }
        at += 4 + len;
        if last {
            break;
        }
    }
    let (info, raw) = found.ok_or(Error::DecodeError("flac: no STREAMINFO"))?;
    let mut params = AudioCodecParameters::new();
    params
        .for_codec(CODEC_ID_FLAC)
        .with_sample_rate(info.sample_rate)
        .with_channels(Channels::for_count(info.channels as usize))
        .with_bits_per_sample(info.bits_per_sample)
        .with_extra_data(raw.into_boxed_slice());
    params.max_frames_per_packet = Some(info.max_block as u64);
    let mut track = Track::new(0);
    track.num_frames = (info.total_samples > 0).then_some(info.total_samples);
    track.time_base = Some(TimeBase::new(1, info.sample_rate.max(1)));
    track.codec_params = Some(params.into());
    Ok(Box::new(FlacReader { tracks: vec![track], tags, info, data, pos: at, first: at, ts: 0 }))
}

impl FormatReader for FlacReader {
    fn format_info(&self) -> &FormatInfo {
        &INFO
    }

    fn tracks(&self) -> &[Track] {
        &self.tracks
    }

    fn metadata(&self) -> &[crate::core::meta::Tag] {
        &self.tags
    }

    fn seek_ts(&mut self, _track_id: u32, ts: u64) -> crate::core::errors::Result<u64> {
        // Current limit: no SEEKTABLE is read, so a seek walks frames from the start; upgrade by using the table.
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

    fn next_packet(&mut self) -> crate::core::errors::Result<Option<Packet>> {
        let d = &self.data;
        while self.pos + 2 <= d.len() {
            let at = self.pos;
            if d[at] != 0xFF || d[at + 1] & 0xFC != 0xF8 {
                self.pos += 1;
                continue;
            }
            // Current limit: frames are found by decoding them, so each frame decodes twice, upgrade to a header-only
            // scan if reading speed matters.
            match frame(&d[at..], &self.info) {
                Ok((samples, used)) => {
                    let frames = (samples.len() / self.info.channels.max(1) as usize) as u64;
                    let packet = Packet::new(0, self.ts, frames, &d[at..at + used]);
                    self.pos += used;
                    self.ts += frames;
                    return Ok(Some(packet));
                }
                // A false sync inside audio data: move on and look again.
                Err(_) => self.pos += 1,
            }
        }
        Ok(None)
    }
}

/// Decodes FLAC frames; needs STREAMINFO as the codec parameters' extra data.
pub struct FlacDecoder {
    params: AudioCodecParameters,
    info: StreamInfo,
    spec: AudioSpec,
    buf: Vec<f32>,
}

const CODEC_INFO: CodecInfo = CodecInfo { short_name: "flac", long_name: "Free Lossless Audio Codec", profiles: &[] };

impl FlacDecoder {
    pub fn try_new(
        params: &AudioCodecParameters,
        _options: &AudioDecoderOptions,
    ) -> crate::core::errors::Result<FlacDecoder> {
        let extra = params.extra_data.as_deref().ok_or(Error::Unsupported("flac: STREAMINFO is required"))?;
        let info = parse_streaminfo(extra).map_err(Error::DecodeError)?;
        let spec = AudioSpec::new(
            info.sample_rate,
            params.channels.clone().unwrap_or_else(|| Channels::for_count(info.channels as usize)),
        );
        Ok(FlacDecoder { params: params.clone(), info, spec, buf: Vec::new() })
    }

    pub(crate) fn boxed(
        params: &AudioCodecParameters,
        options: &AudioDecoderOptions,
    ) -> crate::core::errors::Result<Box<dyn AudioDecoder>> {
        Ok(Box::new(FlacDecoder::try_new(params, options)?))
    }
}

impl AudioDecoder for FlacDecoder {
    fn reset(&mut self) {}

    fn codec_info(&self) -> &CodecInfo {
        &CODEC_INFO
    }

    fn codec_params(&self) -> &AudioCodecParameters {
        &self.params
    }

    fn decode(&mut self, packet: &Packet) -> crate::core::errors::Result<GenericAudioBufferRef<'_>> {
        let (samples, _) = frame(&packet.data, &self.info).map_err(Error::DecodeError)?;
        let scale = 1.0 / (1u64 << (self.info.bits_per_sample.clamp(1, 32) - 1)) as f64;
        self.buf.clear();
        self.buf.extend(samples.iter().map(|&s| (s as f64 * scale) as f32));
        Ok(GenericAudioBufferRef { spec: &self.spec, samples: &self.buf })
    }

    fn last_decoded(&self) -> GenericAudioBufferRef<'_> {
        GenericAudioBufferRef { spec: &self.spec, samples: &self.buf }
    }
}
