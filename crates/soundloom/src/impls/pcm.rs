//! PCM: the decoder for every uncompressed sample layout, and the packet reader WAV and AIFF share.

use crate::core::audio::{AudioSpec, Channels, GenericAudioBufferRef};
use crate::core::codecs::CodecInfo;
use crate::core::codecs::audio::well_known::*;
use crate::core::codecs::audio::{AudioCodecId, AudioCodecParameters, AudioDecoder, AudioDecoderOptions};
use crate::core::errors::{Error, Result};
use crate::core::formats::{FormatInfo, FormatReader, Packet, Track};

/// Frames per packet the PCM reader hands out.
const PACKET_FRAMES: usize = 4096;

/// Bytes per sample for a PCM codec, or `None` if it is not PCM.
pub(crate) fn sample_bytes(codec: AudioCodecId) -> Option<usize> {
    Some(match codec {
        c if c == CODEC_ID_PCM_S8 || c == CODEC_ID_PCM_U8 || c == CODEC_ID_PCM_ALAW || c == CODEC_ID_PCM_MULAW => 1,
        c if c == CODEC_ID_PCM_S16LE || c == CODEC_ID_PCM_S16BE => 2,
        c if c == CODEC_ID_PCM_S24LE || c == CODEC_ID_PCM_S24BE => 3,
        c if c == CODEC_ID_PCM_S32LE
            || c == CODEC_ID_PCM_S32BE
            || c == CODEC_ID_PCM_F32LE
            || c == CODEC_ID_PCM_F32BE =>
        {
            4
        }
        c if c == CODEC_ID_PCM_F64LE || c == CODEC_ID_PCM_F64BE => 8,
        _ => return None,
    })
}

/// G.711 A-law to linear 16-bit.
fn alaw(a: u8) -> i16 {
    let a = a ^ 0x55;
    let mut t = ((a & 0x0f) as i16) << 4;
    let seg = (a & 0x70) >> 4;
    match seg {
        0 => t += 8,
        1 => t += 0x108,
        _ => {
            t += 0x108;
            t <<= seg - 1;
        }
    }
    if a & 0x80 != 0 { t } else { -t }
}

/// G.711 µ-law to linear 16-bit.
fn mulaw(u: u8) -> i16 {
    let u = !u;
    let mut t = (((u & 0x0f) as i16) << 3) + 0x84;
    t <<= (u & 0x70) >> 4;
    if u & 0x80 != 0 { 0x84 - t } else { t - 0x84 }
}

fn convert(codec: AudioCodecId, b: &[u8]) -> f32 {
    match codec {
        c if c == CODEC_ID_PCM_S8 => b[0] as i8 as f32 / 128.0,
        c if c == CODEC_ID_PCM_U8 => (b[0] as f32 - 128.0) / 128.0,
        c if c == CODEC_ID_PCM_ALAW => alaw(b[0]) as f32 / 32768.0,
        c if c == CODEC_ID_PCM_MULAW => mulaw(b[0]) as f32 / 32768.0,
        c if c == CODEC_ID_PCM_S16LE => i16::from_le_bytes([b[0], b[1]]) as f32 / 32768.0,
        c if c == CODEC_ID_PCM_S16BE => i16::from_be_bytes([b[0], b[1]]) as f32 / 32768.0,
        c if c == CODEC_ID_PCM_S24LE => (i32::from_le_bytes([0, b[0], b[1], b[2]]) >> 8) as f32 / 8_388_608.0,
        c if c == CODEC_ID_PCM_S24BE => (i32::from_be_bytes([b[0], b[1], b[2], 0]) >> 8) as f32 / 8_388_608.0,
        c if c == CODEC_ID_PCM_S32LE => (i32::from_le_bytes([b[0], b[1], b[2], b[3]]) as f64 / 2_147_483_648.0) as f32,
        c if c == CODEC_ID_PCM_S32BE => (i32::from_be_bytes([b[0], b[1], b[2], b[3]]) as f64 / 2_147_483_648.0) as f32,
        c if c == CODEC_ID_PCM_F32LE => f32::from_le_bytes([b[0], b[1], b[2], b[3]]),
        c if c == CODEC_ID_PCM_F32BE => f32::from_be_bytes([b[0], b[1], b[2], b[3]]),
        c if c == CODEC_ID_PCM_F64LE => f64::from_le_bytes([b[0], b[1], b[2], b[3], b[4], b[5], b[6], b[7]]) as f32,
        c if c == CODEC_ID_PCM_F64BE => f64::from_be_bytes([b[0], b[1], b[2], b[3], b[4], b[5], b[6], b[7]]) as f32,
        _ => 0.0,
    }
}

/// Decodes uncompressed samples.
pub struct PcmDecoder {
    params: AudioCodecParameters,
    info: CodecInfo,
    spec: AudioSpec,
    bytes: usize,
    buf: Vec<f32>,
}

impl PcmDecoder {
    pub fn try_new(params: &AudioCodecParameters, _options: &AudioDecoderOptions) -> Result<PcmDecoder> {
        let bytes = sample_bytes(params.codec).ok_or(Error::Unsupported("pcm: not a PCM codec"))?;
        let channels = params.channels.clone().ok_or(Error::Unsupported("pcm: channels are required"))?;
        let rate = params.sample_rate.ok_or(Error::Unsupported("pcm: sample rate is required"))?;
        let info = crate::default::get_codecs()
            .get_audio_decoder(params.codec)
            .map(|d| d.codec.info)
            .unwrap_or(CodecInfo { short_name: "pcm", long_name: "PCM", profiles: &[] });
        Ok(PcmDecoder { params: params.clone(), info, spec: AudioSpec::new(rate, channels), bytes, buf: Vec::new() })
    }

    pub(crate) fn boxed(params: &AudioCodecParameters, options: &AudioDecoderOptions) -> Result<Box<dyn AudioDecoder>> {
        Ok(Box::new(PcmDecoder::try_new(params, options)?))
    }
}

impl AudioDecoder for PcmDecoder {
    fn reset(&mut self) {}

    fn codec_info(&self) -> &CodecInfo {
        &self.info
    }

    fn codec_params(&self) -> &AudioCodecParameters {
        &self.params
    }

    fn decode(&mut self, packet: &Packet) -> Result<GenericAudioBufferRef<'_>> {
        let frame = self.bytes * self.spec.channels().count().max(1);
        let usable = packet.data.len() / frame * frame;
        self.buf.clear();
        self.buf.extend(packet.data[..usable].chunks_exact(self.bytes).map(|b| convert(self.params.codec, b)));
        Ok(GenericAudioBufferRef { spec: &self.spec, samples: &self.buf })
    }

    fn last_decoded(&self) -> GenericAudioBufferRef<'_> {
        GenericAudioBufferRef { spec: &self.spec, samples: &self.buf }
    }
}

/// Hands out fixed-size packets from a block of interleaved samples (WAV and AIFF).
pub struct PcmReader {
    pub(crate) info: FormatInfo,
    pub(crate) tracks: Vec<Track>,
    pub(crate) data: Vec<u8>,
    pub(crate) pos: usize,
    pub(crate) start: usize,
    pub(crate) end: usize,
    pub(crate) block_align: usize,
    pub(crate) ts: u64,
    /// Frames each "unit" of `block_align` bytes holds (1 for PCM) and units per packet.
    pub(crate) unit_frames: u64,
    pub(crate) packet_units: usize,
    pub(crate) tags: Vec<crate::core::meta::Tag>,
}

impl PcmReader {
    pub(crate) fn new(
        info: FormatInfo,
        params: AudioCodecParameters,
        data: Vec<u8>,
        start: usize,
        end: usize,
        block_align: usize,
    ) -> PcmReader {
        let end = end.min(data.len());
        let block_align = block_align.max(1);
        let mut track = Track::new(0);
        track.num_frames = Some(((end - start.min(end)) / block_align) as u64);
        track.time_base = params.sample_rate.map(|r| crate::core::units::TimeBase::new(1, r));
        track.codec_params = Some(params.into());
        PcmReader {
            info,
            tracks: vec![track],
            data,
            pos: start,
            start,
            end,
            block_align,
            ts: 0,
            unit_frames: 1,
            packet_units: PACKET_FRAMES,
            tags: Vec::new(),
        }
    }

    pub(crate) fn with_tags(mut self, tags: Vec<crate::core::meta::Tag>) -> PcmReader {
        self.tags = tags;
        self
    }

    /// Switches to block codecs: every `block_align` bytes hold `frames` frames and a packet is one block.
    pub(crate) fn with_blocks(mut self, frames: u64) -> PcmReader {
        self.unit_frames = frames;
        self.packet_units = 1;
        self.tracks[0].num_frames = Some(((self.end - self.pos.min(self.end)) / self.block_align) as u64 * frames);
        self
    }
}

impl FormatReader for PcmReader {
    fn format_info(&self) -> &FormatInfo {
        &self.info
    }

    fn tracks(&self) -> &[Track] {
        &self.tracks
    }

    fn metadata(&self) -> &[crate::core::meta::Tag] {
        &self.tags
    }

    fn seek_ts(&mut self, _track_id: u32, ts: u64) -> Result<u64> {
        let units = (self.end.saturating_sub(self.start) / self.block_align) as u64;
        let unit = (ts / self.unit_frames.max(1)).min(units);
        // Packets hold `packet_units` units; land on the start of the one that holds the target.
        let first = unit / self.packet_units as u64 * self.packet_units as u64;
        self.pos = self.start + first as usize * self.block_align;
        self.ts = first * self.unit_frames;
        Ok(self.ts)
    }

    fn next_packet(&mut self) -> Result<Option<Packet>> {
        let left = (self.end.saturating_sub(self.pos)) / self.block_align;
        if left == 0 {
            return Ok(None);
        }
        let frames = left.min(self.packet_units);
        let bytes = frames * self.block_align;
        let dur = frames as u64 * self.unit_frames;
        let packet = Packet::new(0, self.ts, dur, &self.data[self.pos..self.pos + bytes]);
        self.pos += bytes;
        self.ts += dur;
        Ok(Some(packet))
    }
}

/// Fills in the PCM parameters shared by WAV and AIFF.
pub(crate) fn params(codec: AudioCodecId, rate: u32, channels: Channels, bits: u32) -> AudioCodecParameters {
    let mut p = AudioCodecParameters::new();
    p.for_codec(codec).with_sample_rate(rate).with_channels(channels).with_bits_per_sample(bits);
    p.bits_per_coded_sample = sample_bytes(codec).map(|b| b as u32 * 8);
    p.max_frames_per_packet = Some(PACKET_FRAMES as u64);
    p
}
