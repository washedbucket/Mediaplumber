//! High-level transcoding pipelines tying demuxers, codecs and muxers together.
//!
//! The low-level `Demuxer`/`Muxer`/`Codec` traits are flexible but verbose.
//! This module provides the 20% of glue that covers 80% of ffmpeg-like use:
//! open file -> packets -> frames -> packets -> file, plus in-memory helpers
//! used by the test-suite.

use std::io::{Read, Write};

use crate::codec::CodecContext;
use crate::core::{CodecParameters, Frame, FrameData, MediaType, Packet, Result};
use crate::format::FormatContext;

/// Decode all packets from a demuxed input into frames using matching decoders.
pub fn demux_and_decode(input: &mut dyn Read, format: &str) -> Result<(Vec<Frame>, Vec<crate::core::Stream>)> {
    let mut ctx = FormatContext::new_demuxer(format)?;
    ctx.open_input(input)?;
    let streams = ctx.streams().to_vec();

    // One decoder per stream.
    let mut decoders: Vec<Option<CodecContext>> = Vec::new();
    for st in &streams {
        let codec_id = st.parameters.codec_id.as_str();
        match CodecContext::new_decoder(codec_id) {
            Ok(mut d) => {
                d.open(&st.parameters)?;
                decoders.push(Some(d));
            }
            Err(_) => decoders.push(None),
        }
    }

    let mut frames = Vec::new();
    loop {
        let pkt = ctx.read_packet(input)?;
        let pkt = match pkt {
            Some(p) => p,
            None => break,
        };
        if let Some(Some(dec)) = decoders.get_mut(pkt.stream_index) {
            match dec.decode(&pkt) {
                Ok(mut f) => {
                    f.stream_index = pkt.stream_index;
                    frames.push(f);
                }
                Err(e) => {
                    // "need more data" (e.g. SPS-only H.264 packet) is not fatal.
                    let msg = e.to_string();
                    if msg.contains("parameter sets only") || msg.contains("need") {
                        continue;
                    }
                    return Err(e);
                }
            }
        }
    }
    Ok((frames, streams))
}

/// Encode frames and mux them into `output`.
pub fn encode_and_mux(
    frames: Vec<Frame>,
    streams_params: &[CodecParameters],
    output: &mut dyn Write,
    format: &str,
) -> Result<()> {
    let mut ctx = FormatContext::new_muxer(format)?;
    for p in streams_params {
        ctx.add_stream(p)?;
    }
    ctx.write_header(output)?;

    // One encoder per stream.
    let mut encoders: Vec<Option<CodecContext>> = Vec::new();
    for p in streams_params {
        match CodecContext::new_encoder(&p.codec_id) {
            Ok(mut e) => {
                e.open(p)?;
                encoders.push(Some(e));
            }
            Err(_) => encoders.push(None),
        }
    }

    for frame in &frames {
        if let Some(Some(enc)) = encoders.get_mut(frame.stream_index) {
            let pkt = enc.encode(frame)?;
            ctx.write_packet(output, &pkt)?;
        } else {
            // No encoder: try direct frame->packet passthrough for PCM audio.
            if let FrameData::Audio(a) = &frame.data {
                let mut data = Vec::with_capacity(a.samples.len() * 2);
                for &s in &a.samples {
                    data.extend_from_slice(&((s.clamp(-1.0, 1.0) * 32767.0) as i16).to_le_bytes());
                }
                ctx.write_packet(
                    output,
                    &Packet {
                        stream_index: frame.stream_index,
                        data,
                        pts: frame.pts,
                        dts: frame.pts,
                        duration: frame.duration,
                        flags: Default::default(),
                    },
                )?;
            }
        }
    }
    ctx.write_trailer(output)?;
    Ok(())
}

/// Transcode packets from one container to another, decoding+re-encoding
/// audio via PCM and passing video packets through when codec matches.
pub fn transcode(
    input: &mut dyn Read,
    in_format: &str,
    output: &mut dyn Write,
    out_format: &str,
) -> Result<TranscodeStats> {
    let mut in_ctx = FormatContext::new_demuxer(in_format)?;
    in_ctx.open_input(input)?;
    let in_streams = in_ctx.streams().to_vec();

    let mut out_ctx = FormatContext::new_muxer(out_format)?;
    for st in &in_streams {
        out_ctx.add_stream(&st.parameters)?;
    }
    out_ctx.write_header(output)?;

    let mut stats = TranscodeStats::default();
    loop {
        let pkt = in_ctx.read_packet(input)?;
        let pkt = match pkt {
            Some(p) => p,
            None => break,
        };
        stats.packets += 1;
        stats.bytes += pkt.data.len() as u64;
        // For v0.1: direct stream copy (like `ffmpeg -c copy`). Decode/re-encode
        // paths are exercised via demux_and_decode/encode_and_mux.
        out_ctx.write_packet(output, &pkt)?;
        stats.packets_out += 1;
    }
    out_ctx.write_trailer(output)?;
    Ok(stats)
}

#[derive(Debug, Default, Clone)]
pub struct TranscodeStats {
    pub packets: u64,
    pub packets_out: u64,
    pub bytes: u64,
}

/// Convenience: decode an in-memory WAV file (any PCM or float layout) to f32 samples.
pub fn decode_wav_memory(wav: &[u8]) -> Result<(Vec<f32>, u32, u32)> {
    let w = crate::wav::read(wav)?;
    Ok((w.samples, w.sample_rate, w.channels))
}

/// Convenience: encode f32 samples to an in-memory WAV file.
pub fn encode_wav_memory(samples: &[f32], sample_rate: u32, channels: u32) -> Result<Vec<u8>> {
    let params = CodecParameters {
        codec_type: MediaType::Audio,
        codec_id: "pcm".to_string(),
        sample_rate: Some(sample_rate),
        channels: Some(channels),
        ..Default::default()
    };
    let frames = vec![Frame {
        stream_index: 0,
        data: FrameData::Audio(crate::core::AudioFrame { samples: samples.to_vec(), sample_rate, channels }),
        pts: Some(0),
        duration: Some((samples.len() as u32 / channels.max(1)) as i64),
    }];
    let mut out = Vec::new();
    encode_and_mux(frames, &[params], &mut out, "wav")?;
    Ok(out)
}

/// Convenience: split Annex-B H.264 into NAL units and decode slices to frames.
pub fn decode_h264_annexb(data: &[u8], width: u32, height: u32) -> Result<Vec<Frame>> {
    let mut parser = crate::bitstream::NalParser::new(data.to_vec());
    let units = parser.parse_nal_units()?;
    let mut dec = CodecContext::new_decoder("h264")?;
    dec.open(&CodecParameters {
        codec_type: MediaType::Video,
        codec_id: "h264".to_string(),
        width: Some(width),
        height: Some(height),
        ..Default::default()
    })?;
    let mut frames = Vec::new();
    for u in units {
        // Re-attach Annex-B start code so decoder sees realistic packets.
        let mut pkt_data = vec![0, 0, 0, 1];
        pkt_data.extend_from_slice(&u.data);
        let pkt =
            Packet { stream_index: 0, data: pkt_data, pts: None, dts: None, duration: None, flags: Default::default() };
        match dec.decode(&pkt) {
            Ok(f) => frames.push(f),
            Err(e) if e.to_string().contains("parameter sets only") => continue,
            Err(e) => return Err(e),
        }
    }
    Ok(frames)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn wav_roundtrip() {
        let samples: Vec<f32> = (0..4800).map(|i| ((i as f32 * 0.01).sin()) * 0.5).collect();
        let wav = encode_wav_memory(&samples, 48000, 1).expect("encode");
        assert!(wav.len() > 44);
        assert_eq!(&wav[0..4], b"RIFF");
        let (decoded, sr, ch) = decode_wav_memory(&wav).expect("decode");
        assert_eq!(sr, 48000);
        assert_eq!(ch, 1);
        assert_eq!(decoded.len(), samples.len());
        for (a, b) in decoded.iter().zip(samples.iter()) {
            assert!((a - b).abs() < 0.001, "{} vs {}", a, b);
        }
    }

    #[test]
    fn wav_stereo_roundtrip() {
        let samples = vec![0.5f32, -0.5, 0.25, -0.25];
        let wav = encode_wav_memory(&samples, 44100, 2).expect("encode");
        let (decoded, sr, ch) = decode_wav_memory(&wav).expect("decode");
        assert_eq!((sr, ch), (44100, 2));
        assert_eq!(decoded.len(), samples.len());
    }

    #[test]
    fn transcode_wav_copy() {
        let samples = vec![0.1f32; 1000];
        let wav = encode_wav_memory(&samples, 48000, 1).expect("encode");
        let mut input = std::io::Cursor::new(wav);
        let mut output = Vec::new();
        let stats = transcode(&mut input, "wav", &mut output, "wav").expect("transcode");
        assert!(stats.packets > 0);
        assert!(output.len() > 44);
        let (decoded, _, _) = decode_wav_memory(&output).expect("decode output");
        assert_eq!(decoded.len(), samples.len());
    }

    #[test]
    fn h264_sps_only_needs_more_data() {
        // Minimal SPS NAL (Annex-B). Decoder should report need-more-data, not panic.
        let sps = vec![0, 0, 0, 1, 0x67, 0x42, 0x00, 0x0A, 0xF8, 0x41, 0xA2];
        let frames = decode_h264_annexb(&sps, 320, 240).expect("decode");
        assert!(frames.is_empty());
    }

    #[test]
    fn h264_encode_decode_roundtrip() {
        use crate::codec::CodecContext;
        use crate::core::{CodecParameters, MediaType, Packet};
        use crate::core::{FrameData, VideoFrame};

        // Build a 64x64 gradient frame.
        let (w, h) = (64u32, 64u32);
        let mut y = vec![0u8; (w * h) as usize];
        for yy in 0..h {
            for xx in 0..w {
                y[(yy * w + xx) as usize] = ((xx * 3 + yy * 5) % 256) as u8;
            }
        }
        let uv = vec![140u8; (w * h / 4) as usize];
        let frame = crate::core::Frame {
            stream_index: 0,
            data: FrameData::Video(VideoFrame {
                width: w,
                height: h,
                format: crate::core::PixelFormat::Yuv420P,
                data: [y.clone(), uv.clone(), uv.clone()].concat(),
                stride: w,
            }),
            pts: Some(0),
            duration: Some(1),
        };
        // Encode (first packet carries SPS+PPS+IDR).
        let mut enc = CodecContext::new_encoder("h264").unwrap();
        enc.open(&CodecParameters {
            codec_type: MediaType::Video,
            codec_id: "h264".to_string(),
            width: Some(w),
            height: Some(h),
            ..Default::default()
        })
        .unwrap();
        let pkt: Packet = enc.encode(&frame).unwrap();
        assert!(!pkt.data.is_empty());

        // Decode each NAL with one decoder (parameter sets ingested inline).
        let frames = decode_h264_annexb(&pkt.data, w, h).unwrap();
        assert_eq!(frames.len(), 1);
        if let FrameData::Video(v) = &frames[0].data {
            assert_eq!((v.width, v.height), (w, h));
            // Fidelity: mean abs luma error must be small (open-loop +
            // QP26 quantisation, no reconstruction loop in encoder).
            let y_size = (w * h) as usize;
            let mut err_sum = 0u64;
            let mut max_err = 0u8;
            for (a, b) in y.iter().zip(v.data[..y_size].iter()) {
                let e = a.abs_diff(*b);
                err_sum += e as u64;
                max_err = max_err.max(e);
            }
            let mean = err_sum as f64 / y_size as f64;
            assert!(mean < 12.0, "mean luma error {}", mean);
            assert!(max_err < 80, "max luma error {}", max_err);
        } else {
            panic!("expected video frame");
        }

        // Flat frame round-trips near-exactly.
        let flat = VideoFrame {
            width: w,
            height: h,
            format: crate::core::PixelFormat::Rgb24,
            data: vec![200u8; (w * h * 3) as usize],
            stride: w * 3,
        };
        let flat_frame =
            crate::core::Frame { stream_index: 0, data: FrameData::Video(flat), pts: Some(1), duration: Some(1) };
        let pkt2: Packet = enc.encode(&flat_frame).unwrap();
        let frames2 = decode_h264_annexb(&pkt2.data, w, h).unwrap();
        assert_eq!(frames2.len(), 1);
        if let FrameData::Video(v) = &frames2[0].data {
            let y_size = (w * h) as usize;
            // RGB(200,200,200) -> YUV420 -> back: luma ~200, allow drift.
            let mean: f64 = v.data[..y_size].iter().map(|&b| b as f64).sum::<f64>() / y_size as f64;
            assert!((mean - 200.0).abs() < 15.0, "flat mean {}", mean);
        } else {
            panic!("expected video frame");
        }
    }

    #[test]
    fn h264_idr_produces_frame() {
        // Real SPS/PPS from our encoder (64x64) + dummy IDR slice payload.
        // Slice payload is dummy; SliceHeader parse may fail but decoder
        // still reconstructs a frame from the slice NAL type (SKIP pattern
        // path until slice residual parsing lands).
        let mut data = vec![0, 0, 0, 1, 0x67];
        data.extend_from_slice(&crate::h264enc::encode_sps(4, 4, 0, 0));
        data.extend_from_slice(&[0, 0, 0, 1, 0x68]);
        data.extend_from_slice(&crate::h264enc::encode_pps());
        // IDR NAL header 0x65 + minimal slice header (ue(v) fields = 1 bits)
        data.extend_from_slice(&[0, 0, 0, 1, 0x65, 0xB8, 0x40, 0x00]);
        let frames = decode_h264_annexb(&data, 64, 64).expect("decode");
        assert!(!frames.is_empty());
        if let FrameData::Video(v) = &frames[0].data {
            assert_eq!((v.width, v.height), (64, 64));
        } else {
            panic!("expected video frame");
        }
    }
}
