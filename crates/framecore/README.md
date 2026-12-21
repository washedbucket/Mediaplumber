# framecore

Cascade's own core media types, a stand-in for `oximedia-core`. No dependencies. License: BSD 3-Clause.

## Mirrored API

- `CodecId` (`Av1`, `Vp9`, `Vp8`, `Theora`, `Opus`, `Vorbis`, `Flac`, `Pcm`; `Default`, `media_type`, `name`,
  `Display`) — the workspace uses `CodecId::Vp8` and `CodecId::Vp9`.
- `MediaType`, `PixelFormat` (8-bit 4:2:0/4:2:2/4:4:4, 10 and 12-bit variants of each, gray, RGB), `SampleFormat`, `Rational`, `OxiError`, `OxiResult`.

## Known gaps

- Variant lists and helper methods were chosen for Cascade, not copied from the original; only `CodecId::Vp8/Vp9`
  are known to match what the workspace names. No timestamps, packets, frames or buffer pools.
