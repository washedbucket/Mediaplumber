//! Opus (RFC 6716) in Ogg (RFC 7845): decoding and encoding through ropus, our Opus codec written from RFC 6716. Mono,
//! stereo and surround up to 7.1 (mapping family 1) are handled, along with pre-skip, end trimming and output gain.

use crate::core::{MediaError, Result};
use crate::{dsp, ogg};
use ropus::{OPUS_APPLICATION_AUDIO, OPUS_OK, OpusMSDecoder, OpusMSEncoder};

fn err(s: impl std::fmt::Display) -> MediaError {
    MediaError::Codec(format!("Opus: {s}"))
}

/// Opus always decodes at 48 kHz.
pub const RATE: u32 = 48_000;
const MAX_FRAME: usize = 5760;

#[derive(Debug, Clone, PartialEq)]
pub struct Head {
    pub channels: u8,
    pub pre_skip: u16,
    /// The rate the source had before encoding, kept for information.
    pub input_rate: u32,
    /// Output gain in Q7.8 dB.
    pub gain: i16,
    pub family: u8,
    pub streams: u8,
    pub coupled: u8,
    pub mapping: Vec<u8>,
}

impl Head {
    pub fn parse(p: &[u8]) -> Result<Head> {
        if p.len() < 19 || &p[..8] != b"OpusHead" {
            return Err(err("missing OpusHead"));
        }
        if p[8] >> 4 != 0 {
            return Err(err("unsupported header version"));
        }
        let channels = p[9];
        let family = p[18];
        let (streams, coupled, mapping) = if family == 0 {
            if channels == 0 || channels > 2 {
                return Err(err("family 0 holds one or two channels"));
            }
            (1, channels - 1, (0..channels).collect())
        } else {
            let end = 21 + channels as usize;
            if p.len() < end {
                return Err(err("channel mapping table is cut short"));
            }
            (p[19], p[20], p[21..end].to_vec())
        };
        Ok(Head {
            channels,
            pre_skip: u16::from_le_bytes([p[10], p[11]]),
            input_rate: u32::from_le_bytes(p[12..16].try_into().unwrap()),
            gain: i16::from_le_bytes([p[16], p[17]]),
            family,
            streams,
            coupled,
            mapping,
        })
    }

    pub fn bytes(&self) -> Vec<u8> {
        let mut b = b"OpusHead".to_vec();
        b.push(1);
        b.push(self.channels);
        b.extend_from_slice(&self.pre_skip.to_le_bytes());
        b.extend_from_slice(&self.input_rate.to_le_bytes());
        b.extend_from_slice(&self.gain.to_le_bytes());
        b.push(self.family);
        if self.family != 0 {
            b.push(self.streams);
            b.push(self.coupled);
            b.extend_from_slice(&self.mapping);
        }
        b
    }
}

#[derive(Debug, Clone)]
pub struct Decoded {
    pub head: Head,
    pub sample_rate: u32,
    pub channels: u32,
    /// Interleaved samples scaled to -1..1.
    pub samples: Vec<f32>,
}

/// Decodes raw Opus packets that share one header, as found in Ogg, WebM and MP4.
pub struct PacketDecoder {
    head: Head,
    inner: OpusMSDecoder,
    pcm: Vec<i16>,
}

impl PacketDecoder {
    pub fn new(head: Head) -> Result<Self> {
        let inner = OpusMSDecoder::new(
            RATE as i32,
            head.channels as i32,
            head.streams as i32,
            head.coupled as i32,
            &head.mapping,
        )
        .map_err(|c| err(format!("decoder setup failed ({c})")))?;
        let pcm = vec![0; MAX_FRAME * head.channels as usize];
        Ok(Self { head, inner, pcm })
    }

    pub fn head(&self) -> &Head {
        &self.head
    }

    /// Appends one packet's samples; an empty packet conceals a lost one.
    pub fn decode(&mut self, packet: &[u8], out: &mut Vec<f32>) -> Result<usize> {
        let data = if packet.is_empty() { None } else { Some(packet) };
        let n = self
            .inner
            .decode(data, packet.len() as i32, &mut self.pcm, MAX_FRAME as i32, false)
            .map_err(|c| err(format!("bad packet ({c})")))? as usize;
        let ch = self.head.channels as usize;
        out.extend(self.pcm[..n * ch].iter().map(|s| *s as f32 / 32768.0));
        Ok(n)
    }
}

/// Decodes the first Opus stream of an Ogg file.
pub fn decode(data: &[u8]) -> Result<Decoded> {
    let packets = ogg::read(data)?;
    let first = packets
        .iter()
        .position(|p| p.data.starts_with(b"OpusHead"))
        .ok_or_else(|| err("no Opus stream in this file"))?;
    let serial = packets[first].serial;
    let head = Head::parse(&packets[first].data)?;
    let stream: Vec<&ogg::Packet> = packets[first + 1..].iter().filter(|p| p.serial == serial).collect();
    let mut dec = PacketDecoder::new(head.clone())?;
    let mut samples = Vec::new();
    let mut end = -1i64;
    for p in stream.iter().skip_while(|p| p.data.starts_with(b"OpusTags")) {
        if !p.data.is_empty() {
            dec.decode(&p.data, &mut samples)?;
        }
        if p.granule >= 0 {
            end = p.granule;
        }
    }
    let ch = head.channels as usize;
    let skip = (head.pre_skip as usize * ch).min(samples.len());
    samples.drain(..skip);
    if end >= 0 {
        let keep = (end - head.pre_skip as i64).max(0) as usize * ch;
        samples.truncate(keep);
    }
    if head.gain != 0 {
        let g = 10f32.powf(head.gain as f32 / (256.0 * 20.0));
        samples.iter_mut().for_each(|s| *s *= g);
    }
    Ok(Decoded { head, sample_rate: RATE, channels: ch as u32, samples })
}

#[derive(Debug, Clone)]
pub struct Encoded {
    pub head: Head,
    /// Each packet holds 20 ms; its granule is the 48 kHz sample its audio ends on, counting the pre-skip.
    pub packets: Vec<(Vec<u8>, i64)>,
}

/// Encodes interleaved samples to Opus packets. Rates other than 48 kHz are resampled first; up to eight channels.
pub fn encode_packets(samples: &[f32], sample_rate: u32, channels: u32, bitrate: u32) -> Result<Encoded> {
    if channels == 0 || channels > 8 {
        return Err(err("Opus files here hold one to eight channels"));
    }
    let ch = channels as usize;
    let pcm = if sample_rate == RATE { samples.to_vec() } else { dsp::resample(samples, ch, sample_rate, RATE) };
    let family = if ch <= 2 { 0 } else { 1 };
    let (mut enc, streams, coupled, mapping) =
        OpusMSEncoder::new_surround(RATE as i32, ch as i32, family, OPUS_APPLICATION_AUDIO)
            .map_err(|c| err(format!("encoder setup failed ({c})")))?;
    if enc.set_bitrate(bitrate.max(6000) as i32) != OPUS_OK {
        return Err(err("bitrate out of range"));
    }
    enc.set_complexity(10);
    let pre_skip = enc.get_encoder(0).map(|e| e.get_lookahead()).unwrap_or(312).max(0) as u16;
    let head = Head {
        channels: ch as u8,
        pre_skip,
        input_rate: sample_rate,
        gain: 0,
        family: family as u8,
        streams: streams as u8,
        coupled: coupled as u8,
        mapping,
    };

    const FRAME: usize = 960;
    let total = pcm.len() / ch;
    let end = pre_skip as usize + total;
    let mut packets = Vec::new();
    let mut frame = vec![0i16; FRAME * ch];
    let mut buf = vec![0u8; 4000 * streams.max(1) as usize];
    let mut at = 0;
    while at < end {
        for (i, s) in frame.iter_mut().enumerate() {
            let idx = at * ch + i;
            *s = pcm.get(idx).map(|v| (v.clamp(-1.0, 1.0) * 32767.0).round() as i16).unwrap_or(0);
        }
        let cap = buf.len() as i32;
        let n = enc.encode(&frame, FRAME as i32, &mut buf, cap).map_err(|c| err(format!("encoding failed ({c})")))?
            as usize;
        at += FRAME;
        packets.push((buf[..n].to_vec(), at.min(end) as i64));
    }
    Ok(Encoded { head, packets })
}

fn tags() -> Vec<u8> {
    let vendor = b"rust-media-framework";
    let mut t = b"OpusTags".to_vec();
    t.extend_from_slice(&(vendor.len() as u32).to_le_bytes());
    t.extend_from_slice(vendor);
    t.extend_from_slice(&0u32.to_le_bytes());
    t
}

/// Writes an .opus file: interleaved samples in, Ogg Opus out. `bitrate` is in bits per second (96 000 is a good
/// stereo music default).
pub fn encode(samples: &[f32], sample_rate: u32, channels: u32, bitrate: u32) -> Result<Vec<u8>> {
    let e = encode_packets(samples, sample_rate, channels, bitrate)?;
    let serial = samples.len() as u32 ^ 0x5eed_0b05;
    let mut w = ogg::Writer::new(serial);
    w.packet(&e.head.bytes(), 0, true);
    w.packet(&tags(), 0, true);
    for (p, g) in &e.packets {
        w.packet(p, *g, false);
    }
    Ok(w.finish())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tone_round_trips() {
        let rate = 48_000;
        let samples: Vec<f32> = (0..rate * 2)
            .flat_map(|i| {
                let v = (i as f32 * 440.0 * std::f32::consts::TAU / rate as f32).sin() * 0.5;
                [v, v]
            })
            .collect();
        let file = encode(&samples, rate, 2, 128_000).unwrap();
        let d = decode(&file).unwrap();
        assert_eq!(d.channels, 2);
        assert_eq!(d.samples.len(), samples.len());
        // Lossy, but a clean tone must come back close once the codec settles.
        let mid = samples.len() / 2;
        let err: f32 = (mid..mid + 4800).map(|i| (d.samples[i] - samples[i]).powi(2)).sum::<f32>() / 4800.0;
        assert!(err < 0.01, "error {err}");
    }

    #[test]
    fn head_round_trips() {
        let h = Head {
            channels: 6,
            pre_skip: 312,
            input_rate: 44100,
            gain: -256,
            family: 1,
            streams: 4,
            coupled: 2,
            mapping: vec![0, 4, 1, 2, 3, 5],
        };
        assert_eq!(Head::parse(&h.bytes()).unwrap(), h);
    }
}
