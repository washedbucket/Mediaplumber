# Rust Media Framework

A pure-Rust multimedia processing framework (ffmpeg-like, no FFmpeg dependency):
containers, video and audio codecs, audio and video processing, a command line tool and a high-level
transcoding API.

## Features

- **Containers**
  - Matroska / WebM demux (tracks, codec private data, SimpleBlock and BlockGroup, Xiph/EBML/fixed lacing,
    unknown-size clusters) and mux (clusters at keyframes)
  - YUV4MPEG2 (.y4m) read/write
  - WAV demux/mux with full PCM packet I/O (streaming)
  - MP4 demux (ftyp/moov/mdat, Annex-B splitting) + mux (ftyp/mdat/moov)
  - AVI demux (RIFF/hdrl/movi) + mux (hdrl/movi/idx1)
- **Codecs** (what FFmpeg's common decoders and encoders cover, all in Rust; checked bit-exact against FFmpeg)
  - Video decode through `videodec::decode` (MP4/MOV, Matroska/WebM, IVF, raw Annex B / OBU):
    H.264 Baseline/Main/High with CAVLC, CABAC, B-frames and MBAFF interlacing (my own decoder), HEVC Main and Main 10
    (my own decoder), VP8 and VP9 (`framecodec`), AV1 8/10/12-bit (my own decoder)
  - Video encode: AV1 (`plumb-av1`), intra-only H.264 and key-frame-only VP8 (`framecodec`) in software, H.264, HEVC and AV1 on a GPU, to MP4,
    Matroska, WebM, IVF or a raw stream, with an Opus track if wanted
  - Audio decode through `audiodec::decode`: MP3/MP2/MP1, AAC-LC, ALAC, Vorbis, FLAC, ADPCM, PCM (`soundloom`)
    and Opus (ropus, bit-exact with libopus), from MP3/ADTS, MP4/M4A, Ogg, Matroska/WebM, WAV, AIFF, CAF
  - Audio encode through `audioenc::encode`: MP3 (my own Layer III encoder in soundloom), AAC-LC as ADTS or M4A (`aacraft`), Opus and Vorbis in Ogg,
    MP2, MP1, ALAC, FLAC, WAV, AIFF, CAF, IMA and Microsoft ADPCM; other rates are resampled and surround folds to stereo where a codec needs it
  - Ogg pages read/write with CRC checks (`src/ogg.rs`)
  - FLAC decode (every subframe type, Rice/Rice2, wasted bits, stereo decorrelation, CRC-checked) and encode
    (best fixed predictor and Rice partitioning per subframe, mid/side stereo)
  - PCM S16LE/U8/S24/S32 decode, S16LE/U8 encode
  - H.264 Annex-B decode to YUV420 frames (SPS/PPS tracking, slice parsing,
    frame reconstruction); error-resilient truncated-header handling
- **H.264 blocks**
  - NAL parsing (3/4-byte start codes, AVCC lengths, emulation prevention)
  - SPS/PPS parsing, slice headers, macroblocks, intra prediction,
    integer transform + quantization, deblocking, motion compensation,
    CAVLC (coeff_token/levels/totalZeros/runBefore tables),
    CABAC (460 contexts, rangeTabLPS/trans tables, MPS path + bypass)
- **Processing**
  - Audio: resample stub, gain, normalize, mix, fade in/out
  - Video: swscale-style scaling (nearest, bilinear, bicubic, Lanczos-3, area; anti-aliased downscaling) and
    YUV/RGB conversion with BT.601/BT.709/BT.2020 in limited or full range (`src/scale.rs`), brightness/contrast, crop
  - Audio: Kaiser-windowed sinc resampling, EBU R128 loudness and true peak, EQ, compressor, limiter, gate,
    reverb, echo, noise reduction, time stretch (`src/dsp.rs`)
- **Pipeline API** (`src/pipeline.rs`)
  - `demux_and_decode`, `encode_and_mux`, `transcode` (stream copy),
    `encode_wav_memory` / `decode_wav_memory`, `decode_h264_annexb`
- **CLI** (`src/main.rs`, dependency-free)
  - `video info`, `video convert`, `video extract-frames` (PPM output)
  - `image info`, `image convert` (PNG, JPEG, GIF, WebP, BMP)
  - `audio info`, `audio convert`, `audio flac-decode`, `audio flac-encode`
  - `video mkv-info`, `video scale` (Y4M in and out)
  - `video decode` (any supported file to Y4M), `video encode` (Y4M in, `--codec av1|h264|vp8|hevc`, `--hw`, optional `--audio`)
  - `audio decode` (any supported file to WAV), `audio encode` (to mp3, mp2, mp1, aac, m4a, alac, opus, vorbis (`.vorbis`), flac, wav, aiff, caf, ima or msadpcm by extension)

## Dependencies

No FFmpeg, no C toolchain and no outside media crates. The codecs are the crates in `../crates/`: `soundloom` (audio
demuxing and decoding, MP3 encoding), `ropus` (Opus), `aacraft` (AAC encoding), `framecodec` (VP8, VP9 decoding) and
the `plumb-*` crates.

## Building

```bash
cargo build -p rust-media-framework     # from the repository root
cargo test -p rust-media-framework
```

## Usage

### CLI

```bash
cargo run -- video info --input file.mp4
cargo run -- audio info --input file.wav
cargo run -- audio convert --input in.wav --output out.wav --format wav
cargo run -- video convert --input in.mp4 --output out.mkv
cargo run -- video encode --input in.y4m --output out.mp4 --codec h264
cargo run -- image convert --input in.png --output out.jpg
cargo run -- video extract-frames --input file.mp4 --output-dir frames/ --max-frames 5
```

Frame extraction writes PPM files (`frame0000.ppm`, ...) — YUV420 is converted
to RGB24 in pure Rust, no image crate needed.

### Library

```rust
use rust_media_framework::pipeline;

// WAV round-trip
let wav = pipeline::encode_wav_memory(&samples, 48000, 1)?;
let (decoded, sr, ch) = pipeline::decode_wav_memory(&wav)?;

// Transcode (stream copy)
let stats = pipeline::transcode(&mut input, "wav", &mut output, "wav")?;

// H.264 Annex-B -> frames
let frames = pipeline::decode_h264_annexb(&annexb, 320, 240)?;
```

```rust
use rust_media_framework::{CodecContext, FormatContext};

let mut demux = FormatContext::new_demuxer("wav")?;
demux.open_input(&mut reader)?;
loop {
    match demux.read_packet(&mut reader)? {
        Some(pkt) => { /* decode */ }
        None => break,
    }
}
```

## Architecture

- `core.rs` — errors, packets, frames, pixel formats, codec parameters
- `format.rs` — `Demuxer`/`Muxer` traits + WAV/MP4/AVI implementations
- `codec.rs` — `Codec`/`Decoder`/`Encoder` traits + H.264/PCM/AAC/MP3
- `bitstream.rs` — bit reader/writer, Annex-B + AVCC NAL parsing
- `h264.rs` / `slice.rs` / `macroblock.rs` — parameter sets, slices, MBs
- `entropy.rs` — CAVLC + CABAC, Exp-Golomb, run-length
- `transform.rs` / `motion.rs` / `reconstruction.rs` — pixel pipeline
- `audio.rs` / `video.rs` — sample/frame processors
- `error_resilience.rs` — detection, concealment, recovery, intra-refresh
- `pipeline.rs` — high-level demux/decode/encode/mux glue + tests
- `main.rs` — CLI

## Known limitations (v0.1)

- VP8 encoding writes key frames only (no inter prediction, loop filter or 4x4 modes). VP9 has no encoder and HEVC is encoded on a GPU only.
- The Vorbis encoder uses one block size and no channel coupling, so files are larger than libvorbis at the same quality.
- Some H.264 High profile B-frame streams differ from FFmpeg in a few direct-mode macroblocks until the next IDR.
- H.264 is decode-only; residual/MV application in reconstruction is
  simplified (SKIP-pattern frames); inter refinement needs stride-aware callers.
- CABAC LPS-heavy sequences on highly skewed contexts can mis-decode;
  MPS + bypass paths are tested and working.
- MP4/AVI muxers produce round-trippable output for this crate's demuxers;
  full spec compliance (sample tables, timestamps) is future work.
- WAV muxer buffers PCM and writes the header on trailer (no `Seek` needed).

## Future

- VP9/HEVC encoders, the remaining H.264 direct-mode mismatch
- Timestamps, B-frames, DPB output reordering
- MP4 sample tables (stts/stsc/stsz/stco) + AVCC extradata
- Batch processing, progress callbacks, threading/GPU hooks

## Inside this repository

The media framework is the `media-framework/` member of the Cascade workspace. Build and test it from the repository
root with `cargo build -p rust-media-framework` and `cargo test -p rust-media-framework`. Cascade Studio, the desktop
app, the harness and the inference engine (video frames for vision models) all use it.

## License

BSD 3-Clause; see [NOTICE.md](NOTICE.md). No warranty.