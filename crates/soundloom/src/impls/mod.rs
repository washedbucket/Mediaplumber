//! The built-in format readers and decoders.

pub(crate) mod aac;
mod aac_ssr;
mod aactables;
pub(crate) mod adpcm;
pub(crate) mod adts;
pub(crate) mod aiff;
pub(crate) mod alac;
pub(crate) mod caf;
mod dct;
pub(crate) mod flac;
pub(crate) mod mkv;
pub(crate) mod mp12;
pub(crate) mod mp12enc;
pub(crate) mod mp3;
pub(crate) mod mp3dec;
pub(crate) mod mp3enc;
mod mp3tables;
pub(crate) mod mp4;
pub(crate) mod ogg;
pub(crate) mod opus;
pub(crate) mod pcm;
mod sbr;
pub(crate) mod tags;
pub(crate) mod vorbis;
pub(crate) mod vorbisenc;
pub(crate) mod wav;

use crate::core::codecs::CodecInfo;
use crate::core::codecs::audio::well_known::*;
use crate::core::codecs::registry::{RegisteredAudioDecoder, SupportedAudioCodec};

const fn pcm(
    id: crate::core::codecs::audio::AudioCodecId,
    short_name: &'static str,
    long_name: &'static str,
) -> RegisteredAudioDecoder {
    RegisteredAudioDecoder {
        codec: SupportedAudioCodec { id, info: CodecInfo { short_name, long_name, profiles: &[] } },
        factory: pcm::PcmDecoder::boxed,
    }
}

pub(crate) static AUDIO_DECODERS: &[RegisteredAudioDecoder] = &[
    pcm(CODEC_ID_PCM_S8, "pcm_s8", "PCM Signed 8-bit"),
    pcm(CODEC_ID_PCM_U8, "pcm_u8", "PCM Unsigned 8-bit"),
    pcm(CODEC_ID_PCM_S16LE, "pcm_s16le", "PCM Signed 16-bit Little-Endian"),
    pcm(CODEC_ID_PCM_S16BE, "pcm_s16be", "PCM Signed 16-bit Big-Endian"),
    pcm(CODEC_ID_PCM_S24LE, "pcm_s24le", "PCM Signed 24-bit Little-Endian"),
    pcm(CODEC_ID_PCM_S24BE, "pcm_s24be", "PCM Signed 24-bit Big-Endian"),
    pcm(CODEC_ID_PCM_S32LE, "pcm_s32le", "PCM Signed 32-bit Little-Endian"),
    pcm(CODEC_ID_PCM_S32BE, "pcm_s32be", "PCM Signed 32-bit Big-Endian"),
    pcm(CODEC_ID_PCM_F32LE, "pcm_f32le", "PCM 32-bit Little-Endian Floating Point"),
    pcm(CODEC_ID_PCM_F32BE, "pcm_f32be", "PCM 32-bit Big-Endian Floating Point"),
    pcm(CODEC_ID_PCM_F64LE, "pcm_f64le", "PCM 64-bit Little-Endian Floating Point"),
    pcm(CODEC_ID_PCM_F64BE, "pcm_f64be", "PCM 64-bit Big-Endian Floating Point"),
    pcm(CODEC_ID_PCM_ALAW, "pcm_alaw", "PCM A-law (G.711)"),
    pcm(CODEC_ID_PCM_MULAW, "pcm_mulaw", "PCM Mu-law (G.711)"),
    RegisteredAudioDecoder {
        codec: SupportedAudioCodec {
            id: CODEC_ID_ADPCM_IMA_WAV,
            info: CodecInfo { short_name: "adpcm_ima_wav", long_name: "ADPCM IMA WAV", profiles: &[] },
        },
        factory: adpcm::AdpcmDecoder::boxed,
    },
    RegisteredAudioDecoder {
        codec: SupportedAudioCodec {
            id: CODEC_ID_ADPCM_MS,
            info: CodecInfo { short_name: "adpcm_ms", long_name: "ADPCM Microsoft", profiles: &[] },
        },
        factory: adpcm::AdpcmDecoder::boxed,
    },
    RegisteredAudioDecoder {
        codec: SupportedAudioCodec {
            id: CODEC_ID_MP1,
            info: CodecInfo { short_name: "mp1", long_name: "MPEG Audio Layer I", profiles: &[] },
        },
        factory: mp12::Mp12Decoder::boxed,
    },
    RegisteredAudioDecoder {
        codec: SupportedAudioCodec {
            id: CODEC_ID_MP2,
            info: CodecInfo { short_name: "mp2", long_name: "MPEG Audio Layer II", profiles: &[] },
        },
        factory: mp12::Mp12Decoder::boxed,
    },
    RegisteredAudioDecoder {
        codec: SupportedAudioCodec {
            id: CODEC_ID_MP3,
            info: CodecInfo { short_name: "mp3", long_name: "MPEG Audio Layer III", profiles: &[] },
        },
        factory: mp3dec::Mp3Decoder::boxed,
    },
    RegisteredAudioDecoder {
        codec: SupportedAudioCodec {
            id: CODEC_ID_AAC,
            info: CodecInfo { short_name: "aac", long_name: "Advanced Audio Coding", profiles: &[] },
        },
        factory: aac::AacDecoder::boxed,
    },
    RegisteredAudioDecoder {
        codec: SupportedAudioCodec {
            id: CODEC_ID_VORBIS,
            info: CodecInfo { short_name: "vorbis", long_name: "Vorbis", profiles: &[] },
        },
        factory: vorbis::VorbisDecoder::boxed,
    },
    RegisteredAudioDecoder {
        codec: SupportedAudioCodec {
            id: CODEC_ID_OPUS,
            info: CodecInfo { short_name: "opus", long_name: "Opus", profiles: &[] },
        },
        factory: opus::OpusDecoder::boxed,
    },
    RegisteredAudioDecoder {
        codec: SupportedAudioCodec {
            id: CODEC_ID_ALAC,
            info: CodecInfo { short_name: "alac", long_name: "Apple Lossless Audio Codec", profiles: &[] },
        },
        factory: alac::AlacDecoder::boxed,
    },
    RegisteredAudioDecoder {
        codec: SupportedAudioCodec {
            id: CODEC_ID_FLAC,
            info: CodecInfo { short_name: "flac", long_name: "Free Lossless Audio Codec", profiles: &[] },
        },
        factory: flac::FlacDecoder::boxed,
    },
];
