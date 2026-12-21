//! Minimal dependency-free CLI for rust-media-framework.
//!
//! Usage:
//!   rust-media-framework video info --input <file>
//!   rust-media-framework video convert --input <in> --output <out> --format <mp4|mkv|webm|avi|ivf|y4m|wav|ogg>
//!   rust-media-framework video encode --input <in.y4m> --output <out> [--codec av1|h264|hevc|vp8|vp9] [--hw]
//!   rust-media-framework image info|convert --input <in> [--output <out>]
//!   rust-media-framework video extract-frames --input <file> --output-dir <dir> [--max-frames N]
//!   rust-media-framework audio info --input <file>
//!   rust-media-framework audio convert --input <in> --output <out> --format <wav|mp4|avi>

use std::collections::HashMap;
use std::fs::File;
use std::io::{Read, Write};
use std::path::Path;

use rust_media_framework::{FormatContext, PixelFormat, VideoProcessor};

fn main() {
    if let Err(e) = run() {
        eprintln!("error: {}", e);
        std::process::exit(1);
    }
}

fn run() -> Result<(), Box<dyn std::error::Error>> {
    let args: Vec<String> = std::env::args().collect();
    if args.len() < 3 {
        print_usage(&args.first().cloned().unwrap_or_else(|| "rust-media-framework".into()));
        std::process::exit(2);
    }
    match (args[1].as_str(), args[2].as_str()) {
        ("video", "info") => {
            let kv = parse_kv(&args[3..]);
            let input = require(&kv, "input")?;
            video_info(input)
        }
        ("video", "convert") => {
            let kv = parse_kv(&args[3..]);
            let input = require(&kv, "input")?;
            let output = require(&kv, "output")?;
            let format = kv.get("format").cloned().unwrap_or_else(|| guess_format(output));
            convert(input, output, &format)
        }
        ("video", "extract-frames") => {
            let kv = parse_kv(&args[3..]);
            let input = require(&kv, "input")?;
            let out_dir = require(&kv, "output-dir")?;
            let max_frames: usize = kv.get("max-frames").and_then(|s| s.parse().ok()).unwrap_or(5);
            extract_frames(input, out_dir, max_frames)
        }
        ("audio", "info") => {
            let kv = parse_kv(&args[3..]);
            let input = require(&kv, "input")?;
            audio_info(input)
        }
        ("audio", "convert") => {
            let kv = parse_kv(&args[3..]);
            let input = require(&kv, "input")?;
            let output = require(&kv, "output")?;
            let format = kv.get("format").cloned().unwrap_or_else(|| guess_format(output));
            convert(input, output, &format)
        }
        ("audio", "flac-decode") => {
            let kv = parse_kv(&args[3..]);
            let data = std::fs::read(require(&kv, "input")?)?;
            let flac = rust_media_framework::flac::decode(&data)?;
            let scale = (1u64 << (flac.info.bits_per_sample - 1)) as f32;
            let samples: Vec<f32> = flac.samples.iter().map(|s| *s as f32 / scale).collect();
            let sample = if flac.info.bits_per_sample > 16 {
                rust_media_framework::wav::Sample::I24
            } else {
                rust_media_framework::wav::Sample::I16
            };
            std::fs::write(
                require(&kv, "output")?,
                rust_media_framework::wav::write(&samples, flac.info.sample_rate, flac.info.channels, sample),
            )?;
            println!(
                "{} Hz, {} channels, {} bits, {:.2} s",
                flac.info.sample_rate,
                flac.info.channels,
                flac.info.bits_per_sample,
                flac.samples.len() as f64 / flac.info.channels as f64 / flac.info.sample_rate as f64
            );
            Ok(())
        }
        ("audio", "flac-encode") => {
            let kv = parse_kv(&args[3..]);
            let wav = rust_media_framework::wav::read(&std::fs::read(require(&kv, "input")?)?)?;
            let samples: Vec<i32> = wav.samples.iter().map(|s| (s.clamp(-1.0, 1.0) * 32767.0).round() as i32).collect();
            let out = rust_media_framework::flac::encode(&samples, wav.channels, wav.sample_rate, 16)?;
            std::fs::write(require(&kv, "output")?, &out)?;
            println!("{} bytes", out.len());
            Ok(())
        }
        ("audio", "decode") => {
            let kv = parse_kv(&args[3..]);
            let input = require(&kv, "input")?;
            let ext = Path::new(input).extension().and_then(|e| e.to_str()).map(str::to_string);
            let d = rust_media_framework::audiodec::decode(std::fs::read(input)?, ext.as_deref())?;
            std::fs::write(
                require(&kv, "output")?,
                rust_media_framework::wav::write(
                    &d.samples,
                    d.sample_rate,
                    d.channels,
                    rust_media_framework::wav::Sample::I16,
                ),
            )?;
            println!("{}: {} Hz, {} channels, {:.2} s", d.codec, d.sample_rate, d.channels, d.duration());
            Ok(())
        }
        ("audio", "encode") => {
            let kv = parse_kv(&args[3..]);
            let input = require(&kv, "input")?;
            let output = require(&kv, "output")?;
            let ext = Path::new(input).extension().and_then(|e| e.to_str()).map(str::to_string);
            let d = rust_media_framework::audiodec::decode(std::fs::read(input)?, ext.as_deref())?;
            let out_ext = Path::new(output).extension().and_then(|e| e.to_str()).unwrap_or("");
            let format = rust_media_framework::audioenc::Format::from_extension(out_ext)
                .ok_or("the output extension names no audio format (mp3, aac, m4a, opus, flac, wav)")?;
            let bitrate: u32 = kv
                .get("bitrate")
                .and_then(|b| b.trim_end_matches('k').parse::<u32>().ok())
                .map(|k| if k < 1000 { k * 1000 } else { k })
                .unwrap_or(128_000);
            let bytes = rust_media_framework::audioenc::encode(format, &d.samples, d.sample_rate, d.channels, bitrate)?;
            std::fs::write(output, &bytes)?;
            println!("{:?}: {} bytes", format, bytes.len());
            Ok(())
        }
        ("video", "decode") => {
            let kv = parse_kv(&args[3..]);
            let input = require(&kv, "input")?;
            let ext = Path::new(input).extension().and_then(|e| e.to_str()).map(str::to_string);
            let track = rust_media_framework::videodec::demux(&std::fs::read(input)?, ext.as_deref())?;
            let fps = if track.fps > 0.0 { track.fps } else { 25.0 };
            let (num, den) = ((fps * 1000.0).round() as u32, 1000);
            let mut out = std::io::BufWriter::new(std::fs::File::create(require(&kv, "output")?)?);
            let (mut size, mut count) = (None, 0usize);
            rust_media_framework::videodec::decode_track_each(&track, &mut |frame| {
                if size.is_none() {
                    size = Some((frame.width, frame.height));
                    let y4m = rust_media_framework::y4m::Y4m {
                        width: frame.width,
                        height: frame.height,
                        fps_num: num,
                        fps_den: den,
                        format: frame.format,
                        frames: Vec::new(),
                    };
                    std::io::Write::write_all(&mut out, &rust_media_framework::y4m::write(&y4m)?)?;
                }
                count += 1;
                std::io::Write::write_all(&mut out, b"FRAME\n")?;
                std::io::Write::write_all(&mut out, &frame.data)?;
                Ok(())
            })?;
            std::io::Write::flush(&mut out)?;
            let (width, height) = size.ok_or("no frames decoded")?;
            println!("{}: {}x{}, {} frames, {:.3} fps", track.codec.name(), width, height, count, track.fps);
            Ok(())
        }
        ("image", "info") => {
            let kv = parse_kv(&args[3..]);
            let input = require(&kv, "input")?;
            image_info(input)
        }
        ("image", "convert") => {
            let kv = parse_kv(&args[3..]);
            let input = require(&kv, "input")?;
            let output = require(&kv, "output")?;
            image_convert(input, output)
        }
        ("video", "encode") => {
            let kv = parse_kv(&args[3..]);
            let video = rust_media_framework::y4m::read(&std::fs::read(require(&kv, "input")?)?)?;
            let output = require(&kv, "output")?;
            let codec = kv.get("codec").map(|s| s.to_lowercase()).unwrap_or_else(|| "av1".into());
            let bitrate_kbps: u32 = kv.get("bitrate").and_then(|v| v.trim_end_matches('k').parse().ok()).unwrap_or(0);
            let tuned = kv.contains_key("speed") || kv.contains_key("quantizer");
            let encoded = if kv.contains_key("hw")
                || matches!(codec.as_str(), "hevc" | "h265" | "vp9")
                || (codec == "av1" && !tuned)
            {
                match encode_video_hw(&video, &codec, bitrate_kbps) {
                    Ok(e) => {
                        eprintln!("encoded with hardware {}", codec);
                        e
                    }
                    Err(e) => {
                        eprintln!("hardware encoder unavailable ({e}); falling back to software");
                        encode_video_software(&video, &codec, &kv)?
                    }
                }
            } else {
                encode_video_software(&video, &codec, &kv)?
            };
            let ext = guess_format(output);
            let bytes = if matches!(ext.as_str(), "h264" | "264" | "h265" | "265" | "hevc") {
                encoded.packets.iter().flat_map(|p| p.data.clone()).collect()
            } else {
                let audio = match kv.get("audio") {
                    Some(path) => {
                        let ext = Path::new(path).extension().and_then(|e| e.to_str()).map(str::to_string);
                        let a = rust_media_framework::audiodec::decode(std::fs::read(path)?, ext.as_deref())?;
                        Some(rust_media_framework::opus::encode_packets(
                            &a.samples,
                            a.sample_rate,
                            a.channels,
                            128_000,
                        )?)
                    }
                    None => None,
                };
                mux_encoded(&ext, &codec, &video, &encoded, audio.as_ref())?
            };
            std::fs::write(output, &bytes)?;
            println!("{}: {} frames, {} bytes", codec, encoded.packets.len(), bytes.len());
            Ok(())
        }
        ("video", "mkv-info") => {
            let kv = parse_kv(&args[3..]);
            let m = rust_media_framework::mkv::read(&std::fs::read(require(&kv, "input")?)?)?;
            println!("{} · {:.2} s · {} frames", m.doc_type, m.duration, m.frames.len());
            for t in &m.tracks {
                println!(
                    "track {}: {:?} {} {}x{} {} Hz {} ch {}",
                    t.number, t.kind, t.codec, t.width, t.height, t.sample_rate, t.channels, t.language
                );
            }
            Ok(())
        }
        ("video", "scale") => {
            let kv = parse_kv(&args[3..]);
            let mut video = rust_media_framework::y4m::read(&std::fs::read(require(&kv, "input")?)?)?;
            let width: u32 = require(&kv, "width")?.parse()?;
            let height: u32 = require(&kv, "height")?.parse()?;
            let filter = match kv.get("filter").map(String::as_str).unwrap_or("lanczos") {
                "nearest" => rust_media_framework::scale::Filter::Nearest,
                "bilinear" => rust_media_framework::scale::Filter::Bilinear,
                "bicubic" => rust_media_framework::scale::Filter::Bicubic,
                "area" => rust_media_framework::scale::Filter::Area,
                _ => rust_media_framework::scale::Filter::Lanczos,
            };
            video.frames = video
                .frames
                .iter()
                .map(|f| rust_media_framework::scale::scale(f, width, height, filter))
                .collect::<Result<_, _>>()?;
            video.width = width;
            video.height = height;
            std::fs::write(require(&kv, "output")?, rust_media_framework::y4m::write(&video)?)?;
            Ok(())
        }
        _ => {
            print_usage(&args[0]);
            std::process::exit(2);
        }
    }
}

fn print_usage(prog: &str) {
    eprintln!("Usage:");
    eprintln!("  {} video info --input <file>", prog);
    eprintln!("  {} video convert --input <in> --output <out> [--format mp4|mkv|webm|avi|ivf|y4m|wav|ogg]", prog);
    eprintln!("  {} video extract-frames --input <file> --output-dir <dir> [--max-frames N]", prog);
    eprintln!("  {} audio info --input <file>", prog);
    eprintln!("  {} audio convert --input <in> --output <out> [--format wav|ogg|mkv|mp4|avi]", prog);
    eprintln!("  {} audio flac-decode --input <in.flac> --output <out.wav>", prog);
    eprintln!("  {} audio flac-encode --input <in.wav> --output <out.flac>", prog);
    eprintln!("  {} audio decode --input <mp3|aac|m4a|ogg|opus|flac|wav|mkv|webm> --output <out.wav>", prog);
    eprintln!("  {} audio encode --input <any audio> --output <out.mp3|aac|m4a|opus|flac|wav> [--bitrate 128k]", prog);
    eprintln!("  {} video decode --input <mp4|mkv|webm|ivf|h264|hevc|obu> --output <out.y4m>", prog);
    eprintln!(
        "  {} video encode --input <in.y4m> --output <out.mp4|webm|mkv|ivf|h264|hevc> [--codec av1|h264|hevc|vp8|vp9] [--hw] [--audio <file>] [--speed 6] [--quantizer 100] [--bitrate 2000k]",
        prog
    );
    eprintln!("  {} image info --input <file>", prog);
    eprintln!("  {} image convert --input <in> --output <out.png|jpg|gif|webp|bmp>", prog);
    eprintln!("  {} video mkv-info --input <file.mkv|file.webm>", prog);
    eprintln!(
        "  {} video scale --input <in.y4m> --output <out.y4m> --width W --height H [--filter lanczos|bicubic|bilinear|area|nearest]",
        prog
    );
}

fn parse_kv(args: &[String]) -> HashMap<String, String> {
    let mut map = HashMap::new();
    let mut i = 0;
    while i < args.len() {
        let a = args[i].trim_start_matches('-').to_string();
        if i + 1 < args.len() && !args[i + 1].starts_with('-') {
            map.insert(a, args[i + 1].clone());
            i += 2;
        } else {
            map.insert(a, String::new());
            i += 1;
        }
    }
    map
}

fn require<'a>(kv: &'a HashMap<String, String>, key: &str) -> Result<&'a str, Box<dyn std::error::Error>> {
    kv.get(key).map(|s| s.as_str()).filter(|s| !s.is_empty()).ok_or_else(|| format!("missing --{}", key).into())
}

fn guess_format(path: &str) -> String {
    Path::new(path).extension().and_then(|e| e.to_str()).unwrap_or("mp4").to_lowercase()
}

fn detect_format(path: &str, bytes: &[u8]) -> String {
    if bytes.len() >= 12 && &bytes[0..4] == b"RIFF" && &bytes[8..12] == b"WAVE" {
        return "wav".into();
    }
    if bytes.len() >= 12 && &bytes[0..4] == b"RIFF" && &bytes[8..12] == b"AVI " {
        return "avi".into();
    }
    for (magic, format) in
        [(&b"\x1a\x45\xdf\xa3"[..], "mkv"), (b"OggS", "ogg"), (b"DKIF", "ivf"), (b"YUV4MPEG2", "y4m")]
    {
        if bytes.starts_with(magic) {
            return format.into();
        }
    }
    if bytes.len() >= 8 && &bytes[4..8] == b"ftyp" {
        return "mp4".into();
    }
    if bytes.starts_with(&[0x1a, 0x45, 0xdf, 0xa3]) {
        let head = &bytes[..bytes.len().min(128)];
        if head.windows(4).any(|w| w == b"webm") {
            return "webm".into();
        }
        return "mkv".into();
    }
    if bytes.starts_with(b"OggS") {
        return "ogg".into();
    }
    if bytes.starts_with(b"DKIF") {
        return "ivf".into();
    }
    if bytes.starts_with(b"YUV4MPEG2") {
        return "y4m".into();
    }
    guess_format(path)
}

struct EncodedVideoPacket {
    pts: u64,
    key: bool,
    data: Vec<u8>,
}

struct VideoEncoded {
    packets: Vec<EncodedVideoPacket>,
    config: Vec<u8>,
}

fn encode_video_software(
    video: &rust_media_framework::y4m::Y4m,
    codec: &str,
    kv: &HashMap<String, String>,
) -> Result<VideoEncoded, Box<dyn std::error::Error>> {
    match codec {
        "av1" => {
            let mut opts = rust_media_framework::av1::EncodeOptions::default();
            if let Some(v) = kv.get("speed").and_then(|v| v.parse().ok()) {
                opts.speed = v;
            }
            if let Some(v) = kv.get("quantizer").and_then(|v| v.parse().ok()) {
                opts.quantizer = v;
            }
            if let Some(v) = kv.get("bitrate").and_then(|v| v.trim_end_matches('k').parse().ok()) {
                opts.bitrate_kbps = v;
            }
            let e = rust_media_framework::av1::encode(&video.frames, video.fps_num, video.fps_den, opts)?;
            Ok(VideoEncoded {
                packets: e
                    .packets
                    .iter()
                    .map(|p| EncodedVideoPacket { pts: p.pts, key: p.keyframe, data: p.data.clone() })
                    .collect(),
                config: e.config,
            })
        }
        "h264" | "avc" => {
            use rust_media_framework::{CodecContext, CodecParameters, Frame, FrameData, MediaType, Rational};
            let mut enc = CodecContext::new_encoder("h264")?;
            enc.open(&CodecParameters {
                codec_type: MediaType::Video,
                codec_id: "h264".into(),
                width: Some(video.width),
                height: Some(video.height),
                frame_rate: Some(Rational::new(video.fps_num as i64, video.fps_den as i64)),
                ..Default::default()
            })?;
            let mut packets = Vec::with_capacity(video.frames.len());
            for (i, frame) in video.frames.iter().enumerate() {
                let f = Frame {
                    stream_index: 0,
                    data: FrameData::Video(frame.clone()),
                    pts: Some(i as i64),
                    duration: Some(1),
                };
                let pkt = enc.encode(&f)?;
                if pkt.data.is_empty() {
                    continue;
                }
                packets.push(EncodedVideoPacket {
                    pts: pkt.pts.unwrap_or(i as i64).max(0) as u64,
                    key: pkt.flags.key_frame,
                    data: pkt.data,
                });
            }
            Ok(VideoEncoded { packets, config: Vec::new() })
        }
        "vp8" => {
            use rust_media_framework::PixelFormat;
            let quality = kv.get("quality").and_then(|v| v.parse().ok()).unwrap_or(75);
            let enc = oximedia_codec::vp8::Vp8Encoder::new(video.width as usize, video.height as usize, quality)?;
            let (w, h) = (video.width as usize, video.height as usize);
            let (cw, ch) = (w.div_ceil(2), h.div_ceil(2));
            let mut packets = Vec::with_capacity(video.frames.len());
            for (i, f) in video.frames.iter().enumerate() {
                if f.format != PixelFormat::Yuv420P || f.data.len() < w * h + 2 * cw * ch {
                    return Err("vp8 needs 4:2:0 input".into());
                }
                let (y, rest) = f.data.split_at(w * h);
                let (u, v) = rest.split_at(cw * ch);
                packets.push(EncodedVideoPacket { pts: i as u64, key: true, data: enc.encode(y, u, &v[..cw * ch]) });
            }
            Ok(VideoEncoded { packets, config: Vec::new() })
        }
        other => Err(format!(
            "software encoder for {other} is not available in this build (try --hw or --codec av1/h264/vp8)"
        )
        .into()),
    }
}

fn frame_index(microseconds: i64, fps: (u32, u32)) -> u64 {
    let unit = 1_000_000 * u64::from(fps.1.max(1));
    (microseconds.max(0) as u64 * u64::from(fps.0.max(1)) + unit / 2) / unit
}

fn encode_video_hw(
    video: &rust_media_framework::y4m::Y4m,
    codec: &str,
    bitrate_kbps: u32,
) -> Result<VideoEncoded, Box<dyn std::error::Error>> {
    use rust_media_framework::hw::EncodeOptions;
    use rust_media_framework::scale::{self, Matrix, Range};
    use rust_media_framework::{PixelFormat, VideoFrame};
    let c = match codec {
        "h264" | "avc" => rust_media_framework::videodec::Codec::H264,
        "hevc" | "h265" => rust_media_framework::videodec::Codec::Hevc,
        "vp8" => rust_media_framework::videodec::Codec::Vp8,
        "vp9" => rust_media_framework::videodec::Codec::Vp9,
        "av1" => rust_media_framework::videodec::Codec::Av1,
        other => return Err(format!("unknown codec {other}").into()),
    };
    let (width, height) = (video.width, video.height);
    let fps = (video.fps_num, video.fps_den);
    let pixels = u64::from(width) * u64::from(height);
    let bitrate = if bitrate_kbps > 0 {
        bitrate_kbps.saturating_mul(1000)
    } else {
        (pixels * u64::from(fps.0.max(1)) / u64::from(fps.1.max(1)) / 10).max(100_000).min(u64::from(u32::MAX)) as u32
    };
    let opts = EncodeOptions { codec: c, width, height, fps, bitrate };
    let mut enc = rust_media_framework::hw::open_encoder(&opts)?;
    let mut packets = Vec::new();
    for (i, frame) in video.frames.iter().enumerate() {
        let yuv: VideoFrame = if frame.format == PixelFormat::Yuv420P {
            frame.clone()
        } else {
            scale::convert(frame, PixelFormat::Yuv420P, Matrix::Bt709, Range::Limited)?
        };
        let pts = (i as i64) * 1_000_000 * i64::from(fps.1.max(1)) / i64::from(fps.0.max(1));
        enc.send(&yuv, pts)?;
        while let Some(made) = enc.receive() {
            packets.push(EncodedVideoPacket { pts: frame_index(made.pts, fps), key: made.key_frame, data: made.data });
        }
    }
    enc.flush()?;
    while let Some(made) = enc.receive() {
        packets.push(EncodedVideoPacket { pts: frame_index(made.pts, fps), key: made.key_frame, data: made.data });
    }
    Ok(VideoEncoded { packets, config: Vec::new() })
}

fn mux_encoded(
    container: &str,
    codec: &str,
    video: &rust_media_framework::y4m::Y4m,
    encoded: &VideoEncoded,
    audio: Option<&rust_media_framework::opus::Encoded>,
) -> Result<Vec<u8>, Box<dyn std::error::Error>> {
    use rust_media_framework::{CodecParameters, MediaType, Packet, PacketFlags, Rational};
    let codec = match codec {
        "avc" => "h264",
        "h265" => "hevc",
        other => other,
    };
    let mut streams = vec![CodecParameters {
        codec_type: MediaType::Video,
        codec_id: codec.into(),
        width: Some(video.width),
        height: Some(video.height),
        time_base: Some(Rational::new(i64::from(video.fps_den), i64::from(video.fps_num.max(1)))),
        frame_rate: Some(Rational::new(i64::from(video.fps_num), i64::from(video.fps_den))),
        extra_data: (!encoded.config.is_empty()).then(|| encoded.config.clone()),
        ..Default::default()
    }];
    let packet = |stream_index, data, pts, key_frame| Packet {
        stream_index,
        data,
        pts: Some(pts),
        dts: Some(pts),
        duration: None,
        flags: PacketFlags { key_frame, corrupt: false, discard: false },
    };
    let mut packets: Vec<Packet> =
        encoded.packets.iter().map(|p| packet(0, p.data.clone(), p.pts as i64, p.key)).collect();
    if let Some(a) = audio {
        streams.push(CodecParameters {
            codec_type: MediaType::Audio,
            codec_id: "opus".into(),
            sample_rate: Some(rust_media_framework::opus::RATE),
            channels: Some(u32::from(a.head.channels)),
            time_base: Some(Rational::new(1, i64::from(rust_media_framework::opus::RATE))),
            extra_data: Some(a.head.bytes()),
            ..Default::default()
        });
        let mut start = 0i64;
        for (data, end) in &a.packets {
            packets.push(packet(1, data.clone(), start, true));
            start = *end;
        }
    }
    let mut out = Vec::new();
    let mut ctx = FormatContext::new_muxer(container)?;
    for s in &streams {
        ctx.add_stream(s)?;
    }
    ctx.write_header(&mut out)?;
    for p in &packets {
        ctx.write_packet(&mut out, p)?;
    }
    ctx.write_trailer(&mut out)?;
    Ok(out)
}

fn image_info(path: &str) -> Result<(), Box<dyn std::error::Error>> {
    let bytes = std::fs::read(path)?;
    let format = rust_media_framework::image::guess_format(&bytes)?;
    let img = rust_media_framework::image::load_from_memory(&bytes)?;
    println!("format: {:?}", format);
    println!("width: {}", img.width());
    println!("height: {}", img.height());
    println!("color: {:?}", img.color());
    Ok(())
}

fn image_convert(input: &str, output: &str) -> Result<(), Box<dyn std::error::Error>> {
    let img = rust_media_framework::image::open(input)?;
    img.save(output)?;
    println!("{}x{} -> {}", img.width(), img.height(), output);
    Ok(())
}

fn video_info(path: &str) -> Result<(), Box<dyn std::error::Error>> {
    let mut f = File::open(path)?;
    let mut buf = Vec::new();
    f.read_to_end(&mut buf)?;
    let fmt = detect_format(path, &buf);
    let mut cursor = std::io::Cursor::new(&buf);
    let mut ctx = FormatContext::new_demuxer(&fmt)?;
    ctx.open_input(&mut cursor)?;
    println!("format: {}", fmt);
    if let Some(d) = ctx.duration() {
        println!("duration: {:.3}s", d);
    }
    for s in ctx.streams() {
        println!(
            "stream {}: {:?} codec={} {}x{} sr={:?} ch={:?}",
            s.index,
            s.parameters.codec_type,
            s.parameters.codec_id,
            s.parameters.width.unwrap_or(0),
            s.parameters.height.unwrap_or(0),
            s.parameters.sample_rate,
            s.parameters.channels,
        );
    }
    Ok(())
}

fn audio_info(path: &str) -> Result<(), Box<dyn std::error::Error>> {
    video_info(path)
}

fn convert(input: &str, output: &str, out_format: &str) -> Result<(), Box<dyn std::error::Error>> {
    let buf = std::fs::read(input)?;
    let in_format = detect_format(input, &buf);
    if out_format == "y4m" && in_format != "y4m" {
        let d = rust_media_framework::videodec::decode(&buf, Some(&in_format))?;
        std::fs::write(output, y4m_bytes(&d)?)?;
        println!("decoded {} frames {} -> {}", d.frames.len(), in_format, output);
        return Ok(());
    }
    if matches!(out_format, "wav" | "ogg" | "oga") && in_format != out_format {
        let d = rust_media_framework::audiodec::decode(buf, Some(&in_format))?;
        let format =
            rust_media_framework::audioenc::Format::from_extension(out_format).ok_or("no such audio format")?;
        let bytes = rust_media_framework::audioenc::encode(format, &d.samples, d.sample_rate, d.channels, 128_000)?;
        std::fs::write(output, &bytes)?;
        println!("re-encoded {} audio {} -> {} ({} bytes)", d.codec, in_format, output, bytes.len());
        return Ok(());
    }
    let mut cursor = std::io::Cursor::new(&buf);
    let mut out = Vec::new();
    let stats = rust_media_framework::pipeline::transcode(&mut cursor, &in_format, &mut out, out_format)?;
    std::fs::write(output, &out)?;
    println!(
        "transcoded {} packets ({} bytes) {} -> {} ({})",
        stats.packets, stats.bytes, in_format, output, out_format
    );
    Ok(())
}

fn y4m_bytes(d: &rust_media_framework::videodec::Decoded) -> Result<Vec<u8>, Box<dyn std::error::Error>> {
    let first = d.frames.first().ok_or("no frames decoded")?;
    let fps = if d.fps > 0.0 { d.fps } else { 25.0 };
    Ok(rust_media_framework::y4m::write(&rust_media_framework::y4m::Y4m {
        width: first.width,
        height: first.height,
        fps_num: (fps * 1000.0).round() as u32,
        fps_den: 1000,
        format: first.format,
        frames: d.frames.clone(),
    })?)
}

fn extract_frames(input: &str, out_dir: &str, max_frames: usize) -> Result<(), Box<dyn std::error::Error>> {
    std::fs::create_dir_all(out_dir)?;
    let buf = std::fs::read(input)?;
    let in_format = detect_format(input, &buf);
    let decoded = rust_media_framework::videodec::decode(&buf, Some(&in_format))?;
    let proc = VideoProcessor::new(0, 0, PixelFormat::Rgb24);
    for (i, frame) in decoded.frames.iter().take(max_frames).enumerate() {
        let rgb = proc.convert_pixel_format(frame, PixelFormat::Rgb24)?;
        let path = format!("{}/frame{:04}.ppm", out_dir.trim_end_matches('/'), i);
        write_ppm(&path, &rgb.width, &rgb.height, &rgb.data)?;
        println!("wrote {}", path);
    }
    Ok(())
}

fn write_ppm(path: &str, width: &u32, height: &u32, rgb: &[u8]) -> Result<(), Box<dyn std::error::Error>> {
    let mut f = File::create(path)?;
    write!(f, "P6\n{} {}\n255\n", width, height)?;
    f.write_all(rgb)?;
    Ok(())
}

#[cfg(test)]
mod tests {
    #[test]
    fn every_frame_keeps_its_own_time_stamp() {
        for fps in [(30, 1), (30000, 1001), (24000, 1001), (60, 1), (25, 1)] {
            for i in 0..5000i64 {
                let microseconds = i * 1_000_000 * i64::from(fps.1) / i64::from(fps.0);
                assert_eq!(super::frame_index(microseconds, fps), i as u64, "{fps:?}");
            }
        }
    }
}
