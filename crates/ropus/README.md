# ropus (own)

Cascade's own Opus codec, written from RFC 6716 and checked against libopus through ffmpeg. BSD-3-Clause (the root
[LICENSE.md](../../LICENSE.md) lists the folder).

## API

- `OpusDecoder::new(48000, channels)`, `decode(Some(packet), &mut [i16], frame_size)`, `decode_float`.
- `OpusMSDecoder::new(rate, channels, streams, coupled, mapping)`, `decode(Some(packet), len, &mut [i16], frame_size, fec)`.
- `OpusEncoder`, `OpusMSEncoder::new_surround(rate, channels, family, application)` (families 0, 1 and 255),
  `set_bitrate`, `set_complexity`, `encode`, `get_encoder(n).get_lookahead()`.

## Decoder

All three modes (SILK 8, 12 and 16 kHz, hybrid, CELT), 2.5 to 60 ms frames, mono and stereo, frame packing codes 0 to 3,
multistream with self-delimited packets, redundancy frames and mode switches. Output is at 48 kHz. Checked against
libopus on 40 ffmpeg-encoded streams (CELT 2.5 to 60 ms, SILK narrow, medium and wide band, hybrid, stereo, mode
switching): all within rounding of the 16-bit output, most bit for bit.

## Encoder

CELT only, 2.5 to 20 ms frames, long blocks, constant packet size from the bitrate, left and right coded separately for
stereo (dual stereo). Packets decode in libopus identically to this crate's decoder. Lookahead is 120 samples.

## Known gaps

- SILK and CELT loss concealment is a simple fade (CELT noise substitution, SILK silence); libopus's pitch based
  concealment is not written.
- The encoder has no SILK or hybrid mode, no transient detection, no pitch pre-filter and no bandwidth adaptation.
- Only 48 kHz output and input.
- The SILK stability check and the 5 ms click case in `clicks5` (three frames of a 3 kHz burst test) differ from libopus.
