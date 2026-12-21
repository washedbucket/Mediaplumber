//! Audio codec ids, parameters and the decoder trait.
//! Ids of the codecs Symphonia knows by name.

use std::fmt;

use crate::core::audio::{Channels, GenericAudioBufferRef};
use crate::core::codecs::CodecInfo;
use crate::core::errors::Result;
use crate::core::formats::Packet;

/// Identifies an audio codec.
#[derive(Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Default)]
pub struct AudioCodecId(u32);

impl AudioCodecId {
    pub const fn new(id: u32) -> AudioCodecId {
        AudioCodecId(id)
    }

    pub const fn get(&self) -> u32 {
        self.0
    }
}

impl fmt::Debug for AudioCodecId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "AudioCodecId({:#x})", self.0)
    }
}

impl fmt::Display for AudioCodecId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{:#x}", self.0)
    }
}

pub mod well_known {
    use super::AudioCodecId as Id;

    pub const CODEC_ID_NULL_AUDIO: Id = Id(0);
    pub const CODEC_ID_PCM_S8: Id = Id(0x100);
    pub const CODEC_ID_PCM_S16LE: Id = Id(0x101);
    pub const CODEC_ID_PCM_S24LE: Id = Id(0x102);
    pub const CODEC_ID_PCM_S32LE: Id = Id(0x103);
    pub const CODEC_ID_PCM_U8: Id = Id(0x104);
    pub const CODEC_ID_PCM_S16BE: Id = Id(0x105);
    pub const CODEC_ID_PCM_S24BE: Id = Id(0x106);
    pub const CODEC_ID_PCM_S32BE: Id = Id(0x107);
    pub const CODEC_ID_PCM_F32LE: Id = Id(0x108);
    pub const CODEC_ID_PCM_F64LE: Id = Id(0x109);
    pub const CODEC_ID_PCM_F32BE: Id = Id(0x10a);
    pub const CODEC_ID_PCM_F64BE: Id = Id(0x10b);
    pub const CODEC_ID_PCM_ALAW: Id = Id(0x10c);
    pub const CODEC_ID_PCM_MULAW: Id = Id(0x10d);
    pub const CODEC_ID_FLAC: Id = Id(0x200);
    pub const CODEC_ID_MP1: Id = Id(0x300);
    pub const CODEC_ID_MP2: Id = Id(0x301);
    pub const CODEC_ID_MP3: Id = Id(0x302);
    pub const CODEC_ID_AAC: Id = Id(0x400);
    pub const CODEC_ID_ALAC: Id = Id(0x500);
    pub const CODEC_ID_VORBIS: Id = Id(0x600);
    pub const CODEC_ID_OPUS: Id = Id(0x601);
    pub const CODEC_ID_ADPCM_IMA_WAV: Id = Id(0x700);
    pub const CODEC_ID_ADPCM_MS: Id = Id(0x701);
}

/// What an audio decoder needs to know about its stream.
#[derive(Clone, Debug, Default)]
pub struct AudioCodecParameters {
    pub codec: AudioCodecId,
    pub profile: Option<u16>,
    pub sample_rate: Option<u32>,
    pub channels: Option<Channels>,
    pub bits_per_sample: Option<u32>,
    pub bits_per_coded_sample: Option<u32>,
    pub max_frames_per_packet: Option<u64>,
    pub frames_per_block: Option<u64>,
    /// Codec-specific setup data, such as FLAC's STREAMINFO.
    pub extra_data: Option<Box<[u8]>>,
}

impl AudioCodecParameters {
    pub fn new() -> AudioCodecParameters {
        AudioCodecParameters::default()
    }

    pub fn for_codec(&mut self, codec: AudioCodecId) -> &mut Self {
        self.codec = codec;
        self
    }

    pub fn with_sample_rate(&mut self, rate: u32) -> &mut Self {
        self.sample_rate = Some(rate);
        self
    }

    pub fn with_channels(&mut self, channels: Channels) -> &mut Self {
        self.channels = Some(channels);
        self
    }

    pub fn with_bits_per_sample(&mut self, bits: u32) -> &mut Self {
        self.bits_per_sample = Some(bits);
        self
    }

    pub fn with_extra_data(&mut self, data: Box<[u8]>) -> &mut Self {
        self.extra_data = Some(data);
        self
    }
}

#[derive(Clone, Copy, Debug, Default)]
pub struct AudioDecoderOptions {
    pub verify: bool,
}

/// Turns packets of one codec into audio.
pub trait AudioDecoder: Send + Sync {
    /// Forgets state after a seek or a stream reset.
    fn reset(&mut self);

    fn codec_info(&self) -> &CodecInfo;

    fn codec_params(&self) -> &AudioCodecParameters;

    fn decode(&mut self, packet: &Packet) -> Result<GenericAudioBufferRef<'_>>;

    fn finalize(&mut self) -> FinalizeResult {
        FinalizeResult::default()
    }

    fn last_decoded(&self) -> GenericAudioBufferRef<'_>;
}

#[derive(Clone, Copy, Debug, Default)]
pub struct FinalizeResult {
    pub verify_ok: Option<bool>,
}
