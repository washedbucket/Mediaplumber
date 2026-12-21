//! The codec registry: which decoders exist and how to make them.

use crate::core::codecs::CodecInfo;
use crate::core::codecs::audio::{AudioCodecId, AudioCodecParameters, AudioDecoder, AudioDecoderOptions};
use crate::core::errors::{Error, Result};

/// A codec a registered decoder handles.
#[derive(Clone, Copy, Debug)]
pub struct SupportedAudioCodec {
    pub id: AudioCodecId,
    pub info: CodecInfo,
}

pub type AudioDecoderFactory = fn(&AudioCodecParameters, &AudioDecoderOptions) -> Result<Box<dyn AudioDecoder>>;

/// One decoder in the registry.
#[derive(Clone, Copy)]
pub struct RegisteredAudioDecoder {
    pub codec: SupportedAudioCodec,
    pub factory: AudioDecoderFactory,
}

/// Finds decoders by codec id.
pub struct CodecRegistry {
    audio: &'static [RegisteredAudioDecoder],
}

impl CodecRegistry {
    pub(crate) const fn builtin() -> CodecRegistry {
        CodecRegistry { audio: crate::impls::AUDIO_DECODERS }
    }

    pub fn get_audio_decoder(&self, id: AudioCodecId) -> Option<&RegisteredAudioDecoder> {
        self.audio.iter().find(|d| d.codec.id == id)
    }

    pub fn make_audio_decoder(
        &self,
        params: &AudioCodecParameters,
        options: &AudioDecoderOptions,
    ) -> Result<Box<dyn AudioDecoder>> {
        match self.get_audio_decoder(params.codec) {
            Some(d) => (d.factory)(params, options),
            None => Err(Error::Unsupported("core (codec): unsupported audio codec")),
        }
    }
}
