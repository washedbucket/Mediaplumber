//! `OpusMSDecoder` and `OpusMSEncoder`: channel mapping tables, self-delimited packet joining and splitting, bitrate split between streams, Vorbis channel layouts for families 1 and 255.

use crate::encoder::OpusEncoder;
use crate::opus::{OpusDecoder, parse_packet};

const BAD_ARG: i32 = -1;
const INVALID_PACKET: i32 = -4;

pub struct OpusMSDecoder {
    channels: usize,
    streams: usize,
    coupled: usize,
    mapping: Vec<u8>,
    decoders: Vec<OpusDecoder>,
}

impl OpusMSDecoder {
    pub fn new(fs: i32, channels: i32, streams: i32, coupled: i32, mapping: &[u8]) -> Result<Self, i32> {
        if channels < 1
            || streams < 1
            || coupled < 0
            || coupled > streams
            || streams + coupled > 255
            || mapping.len() < channels as usize
        {
            return Err(BAD_ARG);
        }
        for &m in &mapping[..channels as usize] {
            if m != 255 && i32::from(m) >= streams + coupled {
                return Err(BAD_ARG);
            }
        }
        let mut decoders = Vec::new();
        for s in 0..streams {
            decoders.push(OpusDecoder::new(fs, if s < coupled { 2 } else { 1 })?);
        }
        Ok(Self {
            channels: channels as usize,
            streams: streams as usize,
            coupled: coupled as usize,
            mapping: mapping[..channels as usize].to_vec(),
            decoders,
        })
    }

    pub fn reset(&mut self) {
        self.decoders.iter_mut().for_each(OpusDecoder::reset);
    }

    pub fn decode(
        &mut self,
        data: Option<&[u8]>,
        len: i32,
        pcm: &mut [i16],
        frame_size: i32,
        _decode_fec: bool,
    ) -> Result<i32, i32> {
        let mut float = vec![0.0f32; frame_size as usize * self.channels];
        let n = self.decode_float(data, len, &mut float, frame_size)?;
        for (d, s) in pcm.iter_mut().zip(&float[..n as usize * self.channels]) {
            *d = (s * 32768.0).round().clamp(-32768.0, 32767.0) as i16;
        }
        Ok(n)
    }

    pub fn decode_float(
        &mut self,
        data: Option<&[u8]>,
        len: i32,
        pcm: &mut [f32],
        frame_size: i32,
    ) -> Result<i32, i32> {
        let frame_size = frame_size as usize;
        let mut outputs: Vec<Vec<f32>> = Vec::new();
        let mut samples = frame_size;
        match data.filter(|d| len > 1 && !d.is_empty()) {
            None => {
                for dec in self.decoders.iter_mut() {
                    let cc = if outputs.len() < self.coupled { 2 } else { 1 };
                    let mut buf = vec![0.0f32; frame_size * cc];
                    samples = dec.conceal(&mut buf, frame_size);
                    outputs.push(buf);
                }
            }
            Some(data) => {
                let mut rest = &data[..(len as usize).min(data.len())];
                for s in 0..self.streams {
                    let last = s == self.streams - 1;
                    let (toc, frames, used) = parse_packet(rest, !last)?;
                    let cc = if s < self.coupled { 2 } else { 1 };
                    let mut buf = vec![0.0f32; frame_size * cc];
                    let n = self.decoders[s].decode_parsed(&toc, &frames, &mut buf, frame_size)?;
                    if s > 0 && n != samples {
                        return Err(INVALID_PACKET);
                    }
                    samples = n;
                    outputs.push(buf);
                    rest = &rest[used.min(rest.len())..];
                }
            }
        }
        for c in 0..self.channels {
            let m = self.mapping[c];
            for i in 0..samples {
                pcm[i * self.channels + c] = if m == 255 {
                    0.0
                } else {
                    let m = usize::from(m);
                    if m < 2 * self.coupled {
                        outputs[m / 2][i * 2 + (m & 1)]
                    } else {
                        outputs[self.coupled + (m - 2 * self.coupled)][i]
                    }
                };
            }
        }
        Ok(samples as i32)
    }
}

struct Layout {
    streams: i32,
    coupled: i32,
    mapping: [u8; 8],
}

const VORBIS: [Layout; 8] = [
    Layout { streams: 1, coupled: 0, mapping: [0, 0, 0, 0, 0, 0, 0, 0] },
    Layout { streams: 1, coupled: 1, mapping: [0, 1, 0, 0, 0, 0, 0, 0] },
    Layout { streams: 2, coupled: 1, mapping: [0, 2, 1, 0, 0, 0, 0, 0] },
    Layout { streams: 2, coupled: 2, mapping: [0, 1, 2, 3, 0, 0, 0, 0] },
    Layout { streams: 3, coupled: 2, mapping: [0, 4, 1, 2, 3, 0, 0, 0] },
    Layout { streams: 4, coupled: 2, mapping: [0, 4, 1, 2, 3, 5, 0, 0] },
    Layout { streams: 4, coupled: 3, mapping: [0, 4, 1, 2, 3, 5, 6, 0] },
    Layout { streams: 5, coupled: 3, mapping: [0, 6, 1, 2, 3, 4, 5, 7] },
];

pub struct OpusMSEncoder {
    channels: usize,
    streams: usize,
    coupled: usize,
    mapping: Vec<u8>,
    encoders: Vec<OpusEncoder>,
    bitrate: i32,
}

impl OpusMSEncoder {
    pub fn new(
        fs: i32,
        channels: i32,
        streams: i32,
        coupled: i32,
        mapping: &[u8],
        _application: i32,
    ) -> Result<Self, i32> {
        if channels < 1 || streams < 1 || coupled < 0 || coupled > streams || mapping.len() < channels as usize {
            return Err(BAD_ARG);
        }
        let mut encoders = Vec::new();
        for s in 0..streams {
            encoders.push(OpusEncoder::new(fs, if s < coupled { 2 } else { 1 }, 2049)?);
        }
        let mut e = Self {
            channels: channels as usize,
            streams: streams as usize,
            coupled: coupled as usize,
            mapping: mapping[..channels as usize].to_vec(),
            encoders,
            bitrate: 0,
        };
        e.set_bitrate(64000 * (streams + coupled));
        Ok(e)
    }

    pub fn new_surround(
        fs: i32,
        channels: i32,
        family: i32,
        application: i32,
    ) -> Result<(Self, i32, i32, Vec<u8>), i32> {
        let (streams, coupled, mapping): (i32, i32, Vec<u8>) = match family {
            0 if channels == 1 => (1, 0, vec![0]),
            0 if channels == 2 => (1, 1, vec![0, 1]),
            1 if (1..=8).contains(&channels) => {
                let l = &VORBIS[channels as usize - 1];
                (l.streams, l.coupled, l.mapping[..channels as usize].to_vec())
            }
            255 if (1..=255).contains(&channels) => (channels, 0, (0..channels).map(|i| i as u8).collect()),
            _ => return Err(BAD_ARG),
        };
        let enc = Self::new(fs, channels, streams, coupled, &mapping, application)?;
        Ok((enc, streams, coupled, mapping))
    }

    pub fn set_bitrate(&mut self, bitrate: i32) -> i32 {
        let weights: Vec<i32> = (0..self.streams).map(|s| if s < self.coupled { 2 } else { 1 }).collect();
        let sum: i32 = weights.iter().sum();
        for (e, w) in self.encoders.iter_mut().zip(&weights) {
            e.set_bitrate((i64::from(bitrate) * i64::from(*w) / i64::from(sum)).max(500) as i32);
        }
        self.bitrate = bitrate;
        0
    }

    pub fn set_complexity(&mut self, _value: i32) -> i32 {
        0
    }

    pub fn get_encoder(&self, stream: usize) -> Option<&OpusEncoder> {
        self.encoders.get(stream)
    }

    pub fn encode(&mut self, pcm: &[i16], frame_size: i32, data: &mut [u8], max_bytes: i32) -> Result<i32, i32> {
        let n = frame_size as usize;
        let mut at = 0usize;
        let per = (max_bytes as usize / self.streams).max(2);
        for s in 0..self.streams {
            let cc = if s < self.coupled { 2 } else { 1 };
            let mut buf = vec![0i16; n * cc];
            for c in 0..self.channels {
                let m = usize::from(self.mapping[c]);
                if m == 255 {
                    continue;
                }
                let slot = if m < 2 * self.coupled {
                    if m / 2 == s { Some(m & 1) } else { None }
                } else if self.coupled + (m - 2 * self.coupled) == s {
                    Some(0)
                } else {
                    None
                };
                if let Some(k) = slot {
                    for i in 0..n {
                        buf[i * cc + k] = pcm[i * self.channels + c];
                    }
                }
            }
            let mut packet = vec![0u8; per.min(1275)];
            let len = self.encoders[s].encode(&buf, frame_size, &mut packet, per.min(1275) as i32)? as usize;
            let last = s == self.streams - 1;
            if last {
                if at + len > data.len() {
                    return Err(-2);
                }
                data[at..at + len].copy_from_slice(&packet[..len]);
                at += len;
            } else {
                let payload = len - 1;
                let mut head = vec![packet[0]];
                if payload < 252 {
                    head.push(payload as u8);
                } else {
                    let b0 = 252 + (payload & 3);
                    head.push(b0 as u8);
                    head.push(((payload - b0) >> 2) as u8);
                }
                if at + head.len() + payload > data.len() {
                    return Err(-2);
                }
                data[at..at + head.len()].copy_from_slice(&head);
                at += head.len();
                data[at..at + payload].copy_from_slice(&packet[1..len]);
                at += payload;
            }
        }
        Ok(at as i32)
    }
}
