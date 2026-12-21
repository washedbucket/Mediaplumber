//! Opus decoding on the own `ropus` crate: reads the `OpusHead` the container hands over, drops the pre-skip samples,
//! applies the header's output gain and returns 48 kHz interleaved samples. Mapping family 0 (mono or stereo) uses the plain decoder; families 1 and 255 go through the multistream decoder with the
//! header's stream layout. Current limit: channels come out in the stream's own (Vorbis) order, upgrade if a player needs WAV order.

use crate::core::audio::{AudioSpec, Channels, GenericAudioBufferRef};
use crate::core::codecs::CodecInfo;
use crate::core::codecs::audio::{AudioCodecParameters, AudioDecoder, AudioDecoderOptions};
use crate::core::errors::{Error, Result};
use crate::core::formats::Packet;
use ropus::{OpusDecoder as Decoder, OpusMSDecoder};

/// Opus always decodes at 48 kHz here, whatever rate the source was recorded at.
const RATE: u32 = 48000;
/// The longest Opus frame, 120 ms.
const MAX_FRAME: usize = 5760;

/// The pre-skip (samples at 48 kHz) and linear output gain of an `OpusHead` packet.
pub(crate) fn head(h: &[u8]) -> Option<(usize, f32)> {
    if h.len() < 19 || &h[..8] != b"OpusHead" || !matches!(h[18], 0 | 1 | 255) {
        return None;
    }
    let skip = u16::from_le_bytes([h[10], h[11]]) as usize;
    let gain_q8 = i16::from_le_bytes([h[16], h[17]]);
    Some((skip, 10f32.powf(f32::from(gain_q8) / (20.0 * 256.0))))
}

/// Stream count, coupled stream count and channel mapping of an `OpusHead` with mapping family 1 or 255.
fn layout(h: &[u8]) -> Option<(i32, i32, Vec<u8>)> {
    if h.get(18).copied().unwrap_or(0) == 0 {
        return None;
    }
    let n = h[9] as usize;
    Some((i32::from(*h.get(19)?), i32::from(*h.get(20)?), h.get(21..21 + n)?.to_vec()))
}

/// Samples per channel at 48 kHz that one Opus packet decodes to, from its table-of-contents byte.
pub(crate) fn packet_samples(p: &[u8]) -> u64 {
    let Some(&toc) = p.first() else { return 0 };
    let size = match toc >> 3 {
        0..=11 => [480, 960, 1920, 2880][(toc >> 3 & 3) as usize],
        12..=15 => [480, 960][(toc >> 3 & 1) as usize],
        c => [120, 240, 480, 960][(c & 3) as usize],
    };
    let frames = match toc & 3 {
        0 => 1,
        1 | 2 => 2,
        _ => u64::from(p.get(1).map_or(0, |b| b & 0x3f)),
    };
    size * frames
}

pub struct OpusDecoder {
    params: AudioCodecParameters,
    info: CodecInfo,
    spec: AudioSpec,
    dec: Decoder,
    /// Set for mapping family 1 or 255; replaces `dec`.
    ms: Option<OpusMSDecoder>,
    pre_skip: usize,
    /// Samples per channel still to drop.
    skip: usize,
    gain: f32,
    buf: Vec<f32>,
}

impl OpusDecoder {
    pub(crate) fn boxed(params: &AudioCodecParameters, _o: &AudioDecoderOptions) -> Result<Box<dyn AudioDecoder>> {
        let (pre_skip, gain) = params.extra_data.as_deref().and_then(head).unwrap_or((0, 1.0));
        let n = params.channels.as_ref().map_or(2, |c| c.count());
        let head = params.extra_data.as_deref();
        let ms = match head.and_then(layout) {
            Some((streams, coupled, map)) => Some(
                OpusMSDecoder::new(RATE as i32, n as i32, streams, coupled, &map)
                    .map_err(|_| Error::DecodeError("opus: bad channel mapping"))?,
            ),
            None => None,
        };
        let layout = match n {
            1 => 1,
            2 => 2,
            _ if ms.is_some() => 2,
            _ => return Err(Error::Unsupported("opus: more than two channels need mapping family 1")),
        };
        let dec = Decoder::new(RATE as i32, layout).map_err(|_| Error::DecodeError("opus: decoder init failed"))?;
        let info = CodecInfo { short_name: "opus", long_name: "Opus", profiles: &[] };
        Ok(Box::new(OpusDecoder {
            params: params.clone(),
            info,
            spec: AudioSpec::new(RATE, Channels::for_count(n)),
            dec,
            ms,
            pre_skip,
            skip: pre_skip,
            gain,
            buf: Vec::new(),
        }))
    }
}

impl OpusDecoder {
    /// Drops what is left of the pre-skip, applies the output gain and hands out the rest.
    fn finish(&mut self, out: &[f32], n: usize, ch: usize) -> Result<GenericAudioBufferRef<'_>> {
        let drop = self.skip.min(n);
        self.skip -= drop;
        self.buf.clear();
        self.buf.extend(out[drop * ch..n * ch].iter().map(|s| s * self.gain));
        Ok(GenericAudioBufferRef { spec: &self.spec, samples: &self.buf })
    }
}

impl AudioDecoder for OpusDecoder {
    fn reset(&mut self) {
        // Rebuilding clears the codec's history; the pre-skip applies again after a seek.
        if let Some(ms) = &mut self.ms {
            ms.reset();
        }
        if let Ok(d) = Decoder::new(RATE as i32, if self.spec.channels().count() == 1 { 1 } else { 2 }) {
            self.dec = d;
        }
        self.skip = self.pre_skip;
    }

    fn codec_info(&self) -> &CodecInfo {
        &self.info
    }

    fn codec_params(&self) -> &AudioCodecParameters {
        &self.params
    }

    fn decode(&mut self, packet: &Packet) -> Result<GenericAudioBufferRef<'_>> {
        let ch = self.spec.channels().count();
        let mut out = vec![0f32; MAX_FRAME * ch];
        if let Some(ms) = &mut self.ms {
            let mut pcm = vec![0i16; MAX_FRAME * ch];
            let n = ms
                .decode(Some(&packet.data), packet.data.len() as i32, &mut pcm, MAX_FRAME as i32, false)
                .map_err(|_| Error::DecodeError("opus: bad packet"))? as usize;
            for (o, p) in out.iter_mut().zip(&pcm[..n * ch]) {
                *o = f32::from(*p) / 32768.0;
            }
            return self.finish(&out, n, ch);
        }
        let n = self
            .dec
            .decode_float(Some(&packet.data), &mut out, MAX_FRAME)
            .map_err(|_| Error::DecodeError("opus: bad packet"))?;
        self.finish(&out, n, ch)
    }

    fn last_decoded(&self) -> GenericAudioBufferRef<'_> {
        GenericAudioBufferRef { spec: &self.spec, samples: &self.buf }
    }
}
