# framecodec

Cascade's own replacement for `oximedia-codec` 0.2: the decoder trait and frame types the media framework uses,
a VP8 decoder and a VP9 decoder. Depends only on `framecore`.

License: BSD 3-Clause, see [LICENSE.md](../../LICENSE.md). Both decoders were written from the bitstream
specifications (VP8: RFC 6386).

## Mirrored API

- `VideoDecoder` (`codec`, `send_packet`, `receive_frame`, `flush`, `reset`, `output_format`, `dimensions`).
- `DecoderConfig { codec, extradata, threads, low_latency }` with `Default`.
- `VideoFrame { format, width, height, planes, timestamp, keyframe, corrupt }`, `Plane { data, stride, width, height }`.
- `CodecError`, `CodecResult`.
- `vp8::Vp8Decoder::new(DecoderConfig)`, `vp9::Vp9Decoder::new(DecoderConfig)`.
- Features `vp8`, `vp9` (both on by default).

## VP8

Complete decoding: key and inter frames, all intra and inter modes, split motion vectors, segments,
token partitions, six-tap and bilinear filters, normal and simple loop filters, golden/alt-ref handling and
probability save/restore. Output is I420, cropped to the coded size, one frame per shown packet.

Behaviour matching libvpx: non-zero colour space and clamping bits are accepted, and reference pixels outside
the macroblock-aligned picture are read with clamped coordinates.

## VP9

Profiles 0 to 3: 8, 10 and 12 bit, 4:2:0, 4:2:2, 4:4:0 and 4:4:4, key, intra-only and inter frames, superframes,
show-existing-frame, probability adaptation, segmentation, scaled references. Frames deeper than 8 bits are little
endian 16 bit words. Output matches ffmpeg bit for bit on libvpx encoded streams; scaled references and intra-only
frames have no test stream yet.

## Known gaps

- There are none of the other codecs of the original crate (encoders, image codecs, audio codecs).
- `VideoFrame::timestamp` is the `i64` passed to `send_packet`, not an `oximedia_core::Timestamp`; there is no
  `frame_type` or `color_info`.
- The VP8 horizontal/vertical scale bits are ignored (no upscaling).
- Both decoders are single-threaded.
