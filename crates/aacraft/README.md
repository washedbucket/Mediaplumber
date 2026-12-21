# aacraft

Cascade's own AAC-LC encoder with the `oxideav-aac` 0.1 encoder API the media framework uses. No dependencies.
License: BSD 3-Clause, see [LICENSE.md](../../LICENSE.md). The Huffman and scalefactor-band tables in `src/tables.rs` were copied from
oxideav-aac 0.1.7 (MIT); its license is kept in [NOTICE-oxideav-aac](NOTICE-oxideav-aac).

## Mirrored API

- `encoder::{EncoderConfig { sample_rate, channels, bitrate }, StreamEncoder, FRAME_LEN}`.
- `StreamEncoder::{new, config, encode_frame, finish, encode_all}`: interleaved `i16` in, ADTS frames out, two
  frames of encoder delay (2048 samples; `finish` returns the last two frames), channels 1–6 and 8 in WAVE order.
- `Error` (`EncoderInvalidConfig`, `Display`), `Result`.

## Known gaps

- Quality: sine-window MDCT, eight short windows with start and stop windows at transients found by a simple energy test (neighbouring short windows whose band energies stay within about 4.5 dB share scalefactors and sections; no M/S inside short frames), per-band scalefactors that follow band energy with one
  offset found by a bit-budget search (no psychoacoustic model unless `set_psy` is on), cheapest of codebooks 1 to 11 per band, per-band M/S
  for channel pairs. One TNS filter (order 12, 4-bit coefficients) is fitted per long window from about 1.5 kHz up when it gains at least 1.4; it is applied before M/S and is not used in short windows or LFE. Intensity stereo is coarse: only from 6 kHz, only in bands where right is a scaled copy of left (correlation above 0.95), one position per band, never together with TNS, long windows only. Noise substitution is crude: from 10 kHz, bands of at least 12 lines without a peak above 2.8 times the rms, long windows without TNS. Neighbouring sections join under one codebook when that saves bits (never across all-zero bands).
  Expect more audible noise than the original at the same bitrate.
- Long term prediction is opt-in: `StreamEncoder::set_ltp(true)` before the first frame makes the stream AAC-LTP
  (ADTS profile 3, object type 4); the default stays plain AAC-LC. The encoder replays each coded frame the way a decoder
  does (dequantize, intensity, M/S, prediction, TNS, IMDCT, overlap-add) to keep the decoder's past, finds one lag and
  gain per channel and window by a decimated correlation search plus a full-rate refinement, and codes the residual in the
  bands where it is clearly smaller (energy ratio 0.6; long, start and stop windows, not LFE, not in intensity or noise
  bands). Noise bands replay as zero because the decoder fills them with random values. One lag per window, no per-band lag.
- Psychoacoustic model is opt-in: `StreamEncoder::set_psy(true)` picks each band's step from a masking threshold
  (Bark-scale spreading, tonal and noise offsets by band crest factor, Terhardt's threshold in quiet) instead of the
  energy-following rule; M/S bands take the lower of the two channels' thresholds. The absolute level is a guess tied to
  the 16-bit scale, tonality is a crest factor and there is no temporal masking: not calibrated by listening, so off by default.
- 960-line frames: `StreamEncoder::set_frame_960(true)` before the first frame (then `frame_len()` is 960, short windows
  are 120 lines). ADTS has no field for it, so frames come out as raw data blocks and the decoder needs
  `audio_specific_config()` (two bytes, frame length flag 1). The 960/120-line scalefactor band tables in `src/tables.rs`
  are derived in code from the long and short window tables, cut at 960 and 120 lines. Non-power-of-two MDCT sizes (480- and 60-point FFTs) use Bluestein.
  Not combined with `SbrEncoder`, which stays at 1024.
- HE-AAC is a separate encoder, `sbr::SbrEncoder` (same `new`/`config`/`encode_frame`/`finish`/`encode_all` calls, mono or
  stereo, 2048 input samples per frame, input rates whose half is an ADTS rate). The input is low-passed (91-tap Blackman
  sinc) and halved for an AAC-LC core; a 64-band QMF with the standard window measures the full-rate signal. Per frame it
  sends one FIXFIX grid with one or two envelopes (two when the top band's energy jumps 6 dB between halves), high
  frequency resolution, delta coding in the cheaper of time or frequency direction with the standard Huffman codebooks,
  and a noise floor per noise band from the band's spectral flatness. The crossover sits near 45% of the core band and the
  SBR range ends at QMF band 43 (ffmpeg's decoder rejects 37 or more replicated bands; default header, freq scale 2, 3 dB steps). The header repeats every 16 frames.
  Signalling is implicit (ADTS says AAC-LC at the core rate; the fill element carries the SBR data). The SBR tables
  (`sbr_bands.rs`, `sbr_huff.rs`, `sbr_window.rs`) are copied from `own/symphonia/src/impls/sbr` (same license).
  Gaps: no coupled stereo, no variable grids or more than two envelopes, no inverse filtering, no added harmonics, no
  parametric stereo, no explicit signalling, no CRC; the noise floor is a flatness guess and the envelope delay (core delay
  of two frames plus the decimation filter's 45 samples) is reasoned from the standard. Measured against ffmpeg's decoder
  with amplitude-modulated noise: the replicated band's envelope follows the input within 3 dB from the crossover to band 43,
  and its centre of mass is about 4 ms earlier than the core band (the envelope has one value per 2048 samples, so a finer
  alignment cannot be told apart).
- No decoder and none of the original crate's other modules (LATM, ASC writer, `set_pns`/`set_tns`, PS).
- Checked against ffmpeg's AAC decoder: a 2 s synthetic signal at 96 kbit/s decodes
  with 37 dB SNR in 1024-line frames and 37 dB in 960-line frames (wrapped in LOAS/LATM to carry the AudioSpecificConfig).
  Stereo, LTP, TNS, PNS, intensity and multichannel layouts were not run through a decoder.
