//! Codec parameters, descriptions and the registry that makes decoders.

pub mod audio;
pub mod registry;

use self::audio::AudioCodecParameters;

/// A short and a long name for a codec.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct CodecInfo {
    pub short_name: &'static str,
    pub long_name: &'static str,
    pub profiles: &'static [CodecProfileInfo],
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct CodecProfileInfo {
    pub profile: u16,
    pub short_name: &'static str,
    pub long_name: &'static str,
}

/// What a track's decoder needs to know.
#[derive(Clone, Debug)]
#[non_exhaustive]
pub enum CodecParameters {
    Audio(AudioCodecParameters),
}

impl CodecParameters {
    pub fn audio(&self) -> Option<&AudioCodecParameters> {
        match self {
            CodecParameters::Audio(p) => Some(p),
        }
    }

    pub fn audio_mut(&mut self) -> Option<&mut AudioCodecParameters> {
        match self {
            CodecParameters::Audio(p) => Some(p),
        }
    }
}

impl From<AudioCodecParameters> for CodecParameters {
    fn from(p: AudioCodecParameters) -> Self {
        CodecParameters::Audio(p)
    }
}
