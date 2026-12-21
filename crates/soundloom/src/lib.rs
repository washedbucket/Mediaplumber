//! Cascade's own audio demuxing and decoding, mirroring the part of Symphonia 0.6's API the workspace uses:
//! probe a byte source, read packets from a `FormatReader`, and decode them with an `AudioDecoder` into
//! interleaved samples.
//!
//! Formats: WAV (PCM, IEEE float, A-law, µ-law, ADPCM, extensible), AIFF/AIFC, native FLAC, Ogg, Matroska/WebM, MP4/M4A,
//! ADTS and raw MP3. Codecs: PCM in every common width and byte order, A-law, µ-law, ADPCM, FLAC, Vorbis, ALAC,
//! MPEG Layer I, II, III and AAC-LC. Other codecs are reported as unsupported.
//! The registries with every built-in format reader and decoder.
//! Built-in format readers.
//! Built-in decoders.
#![allow(clippy::type_complexity)]

pub mod core;
mod impls;
use plumb_simd as simd;
pub mod mp3 {
    pub use crate::impls::mp3enc::Mp3Encoder;
}
pub mod vorbis {
    pub use crate::impls::vorbisenc::VorbisEncoder;
}
pub mod mp12 {
    pub use crate::impls::mp12enc::Mp12Encoder;
}

pub mod default {
    use crate::core::codecs::registry::CodecRegistry;
    use crate::core::formats::probe::Probe;

    pub fn get_probe() -> &'static Probe {
        static PROBE: Probe = Probe::builtin();
        &PROBE
    }

    pub fn get_codecs() -> &'static CodecRegistry {
        static CODECS: CodecRegistry = CodecRegistry::builtin();
        &CODECS
    }

    pub mod formats {
        pub use crate::impls::aiff::AiffReader;
        pub use crate::impls::flac::FlacReader;
        pub use crate::impls::wav::WavReader;
    }

    pub mod codecs {
        pub use crate::impls::flac::FlacDecoder;
        pub use crate::impls::pcm::PcmDecoder;
    }
}
