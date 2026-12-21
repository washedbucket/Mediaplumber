# soundloom

Cascade's own audio demuxing and decoding with the Symphonia 0.6 API the workspace uses. No dependencies.
License: BSD 3-Clause, see [LICENSE.md](../../LICENSE.md). The FLAC bit reader, CRCs and frame decoding were moved from
`media-framework/src/flac.rs` (same license).

## Mirrored API

- `default::{get_probe, get_codecs, formats, codecs}`.
- `core::io::{MediaSource, MediaSourceStream, MediaSourceStreamOptions}`.
- `core::formats::{FormatReader, FormatOptions, FormatInfo, Track, TrackType, Packet}`, `core::formats::probe::{Hint, Probe}`.
- `core::codecs::{CodecParameters, CodecInfo}`, `core::codecs::audio::{AudioCodecId, AudioCodecParameters,
  AudioDecoder, AudioDecoderOptions, well_known::CODEC_ID_*}`, `core::codecs::registry::CodecRegistry`.
- `core::audio::{Channels, Position, AudioSpec, GenericAudioBufferRef, Sample}` (`copy_to_vec_interleaved`, …).
- `core::errors::{Error, Result}`, `core::meta::MetadataOptions`, `core::units::TimeBase`.
- Seeking: `FormatReader::seek(SeekMode, SeekTo)` (and `seek_ts`) on WAV, AIFF, CAF, FLAC, Ogg, Matroska, MP4, ADTS and MP3.
- Tags: `FormatReader::metadata()` returns `core::meta::Tag { key, value }` from ID3v2 (MP3, FLAC), Vorbis comments (FLAC, Ogg, Opus), Matroska Title and SimpleTags, MP4 `ilst` and WAV `LIST INFO`.
- Formats: CAF (linear PCM, A-law, µ-law, ALAC), WAV (PCM, float, A-law, µ-law, IMA and MS ADPCM, extensible), AIFF/AIFC (incl. `sowt`), native FLAC, ISO MP4/M4A (AAC, MP3 and ALAC tracks listed), raw ADTS AAC, Ogg (Vorbis, Opus and FLAC streams), Matroska/WebM (Vorbis, Opus, AAC, MP3, FLAC, ALAC and PCM audio tracks), raw MPEG audio
  (`.mp3`: ID3v2 skipped, Xing/Info/LAME header read for frame count and delay/padding).
- Decoders: PCM (8/16/24/32-bit int, 32/64-bit float, both byte orders), A-law, µ-law, FLAC, IMA WAV ADPCM,
  Microsoft ADPCM, MPEG-1/2/2.5 Layer I, II (`mp12.rs`) and III (`mp3dec.rs`, written from the standard; tables in `mp3tables.rs` are the ISO 11172-3 values,
  taken from the public domain decoders pdmp3 and minimp3), Apple Lossless (`alac.rs`), Vorbis I (`vorbis.rs`, floors 0 and 1), AAC-LC, Main without prediction and LTP on long windows (`aac.rs`; HE-AAC SBR and PS in `sbr/`, written from the standard; tables from
  oxideav-aac under the MIT license, see NOTICE-oxideav-aac).

## Known gaps

- MP1/MP2 decode (`mp12.rs`) is written from the standard and never checked against real files; ALAC is read from MP4, Matroska and CAF only. Matroska: seeking scans the frame list instead of using cues, and all frames are read up front. Opus decodes through own `ropus` (mapping families 0, 1 and 255; multichannel comes out in the stream's Vorbis channel order); never run against real files.
- Ogg: Speex and video streams are skipped (Opus packet times are exact, from the TOC); packet timestamps are page granule positions (packet durations are
  0). Vorbis floor 0 is written from the specification and was never run on a real stream.
- AAC: LC, LTP, Main prediction, M/S, intensity and TNS match ffmpeg's decoder to about 109 dB on ffmpeg-encoded stereo clips (`examples/pcm.rs` writes the PCM, `tests/aac.rs` checks two fixtures); coupling channels (all three coupling points) are written from the standard and never ran on a real stream; the coupling channel itself gets no predictor. SSR (object type 3: gain control tool plus four-band IPQF, tables from JAADec, public domain) is written from the standard and JAADec and never ran on a real stream; the gain level code is read as `2^(code-4)`, which is unconfirmed. 960-line frames (frame length flag 1 in the AudioSpecificConfig, MP4 only; band tables derived from the 1024-line ones, 480- and 60-point transforms are plain O(n^2) DFTs, and SBR is not applied to them) decode to 84 dB against ffmpeg on a mono clip; LTP exists on long windows only, as the standard defines it; HE-AAC (SBR, and PS for mono streams) runs at twice the core rate and never ran on a real stream, low-power SBR and downsampled output are not used, and implicit SBR switches the output rate at its first SBR frame; channel layouts that need a program config element are rejected. MP4: fragmented files (`moof`/`trun`) are read; the first edit list entry sets `Packet::trim_start`/`trim_end` and `Track::delay`/`padding` (decoders do not apply the trim, the caller does); leading empty edits and multiple edits are ignored; no PCM tracks.
- MP3: free-format streams, CRC checking and the exact `Info` duration scan are missing; a frame whose bit reservoir
  bytes are missing (stream start, damaged data) is output as silence; intensity stereo in mixed blocks only codes the
  short part. Output was never run against real files (no tests by project rule): verify with a known file first.
- The whole stream is read into memory. Seeking in FLAC, ADTS, MP3 and Ogg walks packets from the start (no SEEKTABLE, no index); an MP3 seek lands without the bit reservoir, so its first granule is silence. Ogg landing points are page-accurate. ID3 unsynchronisation and pictures are not read.
- Decoded audio is held as interleaved `f32`; there are no typed planar `AudioBuffer`s.
- FLAC frames are decoded twice (once to find frame boundaries).
