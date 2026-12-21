//! AV1: decoding through the crate's own decoder (`dec`) and encoding through its own encoder (`encoder.rs`), plus the IVF
//! container and WebM/Matroska muxing of the result. 8, 10 and 12-bit streams decode; deeper samples are brought
//! down to 8 bits for the framework's frame types.

use crate::core::{MediaError, PixelFormat, Result, VideoFrame};
use crate::dec;
use crate::encoder::{self, Layout};
use crate::mkv;
use crate::scale::{self, Matrix, Range};

fn err(s: impl std::fmt::Display) -> MediaError {
    MediaError::Codec(format!("AV1: {s}"))
}

/// ---------------------------------------------------------------- IVF
#[derive(Debug, Clone, PartialEq)]
pub struct IvfFrame {
    pub pts: u64,
    pub data: Vec<u8>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Ivf {
    /// "AV01", "VP90", "VP80" and so on.
    pub fourcc: [u8; 4],
    pub width: u16,
    pub height: u16,
    /// Frame rate as rate / scale; pts count in 1 / rate * scale steps.
    pub rate: u32,
    pub scale: u32,
    pub frames: Vec<IvfFrame>,
}

pub fn read_ivf(data: &[u8]) -> Result<Ivf> {
    if data.len() < 32 || &data[..4] != b"DKIF" {
        return Err(MediaError::Format("IVF: missing DKIF signature".into()));
    }
    let u16_at = |i: usize| u16::from_le_bytes([data[i], data[i + 1]]);
    let u32_at = |i: usize| u32::from_le_bytes(data[i..i + 4].try_into().unwrap());
    let header = (u16_at(6) as usize).max(32);
    let mut ivf = Ivf {
        fourcc: data[8..12].try_into().unwrap(),
        width: u16_at(12),
        height: u16_at(14),
        rate: u32_at(16),
        scale: u32_at(20),
        frames: Vec::new(),
    };
    let mut at = header;
    while at + 12 <= data.len() {
        let size = u32_at(at) as usize;
        let pts = u64::from_le_bytes(data[at + 4..at + 12].try_into().unwrap());
        let body =
            data.get(at + 12..at + 12 + size).ok_or_else(|| MediaError::Format("IVF: frame ends early".into()))?;
        ivf.frames.push(IvfFrame { pts, data: body.to_vec() });
        at += 12 + size;
    }
    Ok(ivf)
}

pub fn write_ivf(ivf: &Ivf) -> Vec<u8> {
    let mut out = Vec::with_capacity(32 + ivf.frames.iter().map(|f| f.data.len() + 12).sum::<usize>());
    out.extend_from_slice(b"DKIF");
    out.extend_from_slice(&0u16.to_le_bytes());
    out.extend_from_slice(&32u16.to_le_bytes());
    out.extend_from_slice(&ivf.fourcc);
    out.extend_from_slice(&ivf.width.to_le_bytes());
    out.extend_from_slice(&ivf.height.to_le_bytes());
    out.extend_from_slice(&ivf.rate.to_le_bytes());
    out.extend_from_slice(&ivf.scale.to_le_bytes());
    out.extend_from_slice(&(ivf.frames.len() as u32).to_le_bytes());
    out.extend_from_slice(&0u32.to_le_bytes());
    for f in &ivf.frames {
        out.extend_from_slice(&(f.data.len() as u32).to_le_bytes());
        out.extend_from_slice(&f.pts.to_le_bytes());
        out.extend_from_slice(&f.data);
    }
    out
}

/// Decodes AV1 temporal units into 8-bit frames with the crate's own decoder (`dec`).
pub struct Decoder {
    inner: dec::Decoder,
}

impl Decoder {
    /// The decoder runs on the calling thread; `_threads` is kept for the signature the other codecs share.
    pub fn new(_threads: u32) -> Result<Self> {
        Ok(Self { inner: dec::Decoder::new() })
    }

    /// Feeds one temporal unit (an IVF frame, a Matroska block or an MP4 sample) and appends any finished pictures.
    pub fn decode(&mut self, packet: &[u8], out: &mut Vec<VideoFrame>) -> Result<()> {
        let mut pictures = Vec::new();
        let result = self.inner.decode(packet, &mut pictures);
        out.extend(pictures.iter().map(picture_to_frame));
        result
    }

    /// Every picture is handed out as soon as it is decoded, so nothing is left when the stream ends.
    pub fn flush(&mut self, _out: &mut Vec<VideoFrame>) -> Result<()> {
        Ok(())
    }
}

fn picture_to_frame(pic: &dec::Picture) -> VideoFrame {
    let format = match (pic.num_planes, pic.sx, pic.sy) {
        (1, ..) => PixelFormat::Gray8,
        (_, 1, 1) => PixelFormat::Yuv420P,
        (_, 1, _) => PixelFormat::Yuv422P,
        _ => PixelFormat::Yuv444P,
    };
    let (w, h) = (pic.width, pic.height);
    let shift = pic.bit_depth.saturating_sub(8);
    let mut data = Vec::with_capacity(scale::frame_size(format, w as u32, h as u32));
    for (plane, p) in pic.planes.iter().enumerate().take(pic.num_planes) {
        let (pw, ph) = if plane == 0 { (w, h) } else { (w.div_ceil(1 << pic.sx), h.div_ceil(1 << pic.sy)) };
        for y in 0..ph {
            data.extend(p.row(y)[..pw].iter().map(|v| (v >> shift).min(255) as u8));
        }
    }
    VideoFrame { width: w as u32, height: h as u32, format, data, stride: w as u32 }
}

/// Decodes every frame of an AV1 stream held in IVF, WebM/Matroska or a raw OBU (Annex B-free) file.
pub fn decode_file(data: &[u8]) -> Result<Vec<VideoFrame>> {
    let packets: Vec<Vec<u8>> = if data.starts_with(b"DKIF") {
        let ivf = read_ivf(data)?;
        if &ivf.fourcc != b"AV01" {
            return Err(MediaError::UnsupportedCodec(format!("IVF holds {}", String::from_utf8_lossy(&ivf.fourcc))));
        }
        ivf.frames.into_iter().map(|f| f.data).collect()
    } else if data.starts_with(&[0x1a, 0x45, 0xdf, 0xa3]) {
        let m = mkv::read(data)?;
        let track = m
            .tracks
            .iter()
            .find(|t| t.codec == "V_AV1")
            .ok_or_else(|| MediaError::UnsupportedCodec("this file has no AV1 track".into()))?;
        m.frames.into_iter().filter(|f| f.track == track.number).map(|f| f.data).collect()
    } else {
        vec![data.to_vec()]
    };
    let mut dec = Decoder::new(0)?;
    let mut out = Vec::new();
    for p in &packets {
        dec.decode(p, &mut out)?;
    }
    dec.flush(&mut out)?;
    Ok(out)
}

/// ---------------------------------------------------------------- encoding
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct EncodeOptions {
    /// 0 (slowest, smallest) to 10 (fastest).
    pub speed: u8,
    /// Constant quality 0..=255 when no bitrate is set; lower is better. 80 to 120 suits most video.
    pub quantizer: u8,
    /// Target bitrate in kbit/s; 0 uses constant quality.
    pub bitrate_kbps: u32,
    /// Longest gap between keyframes, in frames.
    pub keyframe_interval: u64,
    /// 0 lets the encoder pick.
    pub threads: usize,
}

impl Default for EncodeOptions {
    fn default() -> Self {
        Self { speed: 6, quantizer: 100, bitrate_kbps: 0, keyframe_interval: 240, threads: 0 }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct EncodedPacket {
    /// Frame number in display order.
    pub pts: u64,
    pub keyframe: bool,
    pub data: Vec<u8>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Encoded {
    pub width: u32,
    pub height: u32,
    pub fps_num: u32,
    pub fps_den: u32,
    /// The av1C record that Matroska CodecPrivate and MP4 sample entries carry.
    pub config: Vec<u8>,
    pub packets: Vec<EncodedPacket>,
}

/// `quantizer` is the AV1 quantiser index (1 is finest). A key frame starts every `keyframe_interval` frames and at a
/// scene change (more than half the brightness histogram moves). Groups between key frames are encoded on separate
/// threads. With `bitrate_kbps` set, the quantiser index is steered frame by frame towards that rate, starting from
/// `quantizer`; on short clips the result can be well above the target.
pub fn encode(frames: &[VideoFrame], fps_num: u32, fps_den: u32, options: EncodeOptions) -> Result<Encoded> {
    let first = frames.first().ok_or_else(|| err("there are no frames to encode"))?;
    let (width, height) = (first.width, first.height);
    let format = match first.format {
        f @ (PixelFormat::Yuv420P | PixelFormat::Yuv422P | PixelFormat::Yuv444P) => f,
        _ => PixelFormat::Yuv420P,
    };
    let (sub_x, sub_y) = match format {
        PixelFormat::Yuv420P => (1, 1),
        PixelFormat::Yuv422P => (1, 0),
        _ => (0, 0),
    };
    let layout = Layout { width: width as usize, height: height as usize, sub_x, sub_y, speed: options.speed.min(10) };
    if !Layout::supports(layout.width, layout.height) {
        return Err(err("the AV1 encoder takes pictures up to 4096x2304"));
    }
    if frames.iter().any(|f| f.width != width || f.height != height) {
        return Err(err("every frame must share the first frame's size"));
    }
    let convert = |index: usize| -> Result<std::borrow::Cow<'_, VideoFrame>> {
        let src = &frames[index];
        let yuv = if src.format == format {
            std::borrow::Cow::Borrowed(src)
        } else {
            std::borrow::Cow::Owned(scale::convert(src, format, Matrix::Bt709, Range::Limited)?)
        };
        let (cw, ch) = layout.plane_size(1);
        if yuv.data.len() < layout.width * layout.height + 2 * cw * ch {
            return Err(err("a frame holds fewer bytes than its size needs"));
        }
        Ok(yuv)
    };
    let interval = options.keyframe_interval.max(1).min(frames.len() as u64) as usize;
    let group = |start: usize, end: usize| -> Result<Vec<EncodedPacket>> {
        let target = f64::from(options.bitrate_kbps) * 125.0 * f64::from(fps_den.max(1)) / f64::from(fps_num.max(1));
        let mut qindex = f64::from(options.quantizer.max(1));
        let mut packets = Vec::with_capacity(end - start);
        let mut reference: Option<[Vec<u8>; 3]> = None;
        let mut last_histogram = [0u64; 64];
        let y_len = layout.width * layout.height;
        let c_len = layout.plane_size(1).0 * layout.plane_size(1).1;
        for index in start..end {
            let yuv = convert(index)?;
            let planes =
                [&yuv.data[..y_len], &yuv.data[y_len..y_len + c_len], &yuv.data[y_len + c_len..y_len + 2 * c_len]];
            let mut histogram = [0u64; 64];
            planes[0].iter().for_each(|&p| histogram[usize::from(p >> 2)] += 1);
            let cut = reference.is_some()
                && histogram.iter().zip(&last_histogram).map(|(a, b)| a.abs_diff(*b)).sum::<u64>() > y_len as u64;
            if cut {
                reference = None;
            }
            let keyframe = reference.is_none();
            let picture = encoder::encode_picture(&layout, planes, qindex.round() as u8, reference.as_ref());
            if options.bitrate_kbps > 0 {
                let goal = if keyframe { target * 4.0 } else { target };
                let miss = (picture.data.len() as f64 / goal.max(1.0)).log2();
                qindex = (qindex + (miss * 12.0).clamp(-16.0, 16.0)).clamp(1.0, 255.0);
            }
            last_histogram = histogram;
            reference = Some(picture.reconstruction);
            packets.push(EncodedPacket { pts: index as u64, keyframe, data: picture.data });
        }
        Ok(packets)
    };
    let starts: Vec<usize> = (0..frames.len()).step_by(interval).collect();
    let workers = match options.threads {
        0 => std::thread::available_parallelism().map_or(1, |n| n.get()),
        n => n,
    }
    .min(starts.len());
    let packets = if workers > 1 {
        let next = std::sync::atomic::AtomicUsize::new(0);
        let mut groups = std::thread::scope(|scope| {
            let jobs: Vec<_> = (0..workers)
                .map(|_| {
                    scope.spawn(|| {
                        let mut done = Vec::new();
                        while let Some(&start) = starts.get(next.fetch_add(1, std::sync::atomic::Ordering::Relaxed)) {
                            done.push((start, group(start, (start + interval).min(frames.len()))?));
                        }
                        Ok::<_, MediaError>(done)
                    })
                })
                .collect();
            let mut groups = Vec::new();
            for job in jobs {
                groups.extend(job.join().map_err(|_| err("an encoder thread stopped"))??);
            }
            Ok::<_, MediaError>(groups)
        })?;
        groups.sort_by_key(|(start, _)| *start);
        groups.into_iter().flat_map(|(_, packets)| packets).collect()
    } else {
        let mut packets = Vec::with_capacity(frames.len());
        for &start in &starts {
            packets.extend(group(start, (start + interval).min(frames.len()))?);
        }
        packets
    };
    Ok(Encoded { width, height, fps_num, fps_den, config: encoder::codec_config(&layout), packets })
}

impl Encoded {
    pub fn to_ivf(&self) -> Vec<u8> {
        write_ivf(&Ivf {
            fourcc: *b"AV01",
            width: self.width as u16,
            height: self.height as u16,
            rate: self.fps_num,
            scale: self.fps_den,
            frames: self.packets.iter().map(|p| IvfFrame { pts: p.pts, data: p.data.clone() }).collect(),
        })
    }

    /// A WebM file with this video track, plus an Opus track when `audio` is given.
    pub fn to_webm(&self, audio: Option<&crate::opus::Encoded>) -> Result<Vec<u8>> {
        let frame_ns = |n: u64| (n as f64 * 1e9 * self.fps_den as f64 / self.fps_num.max(1) as f64) as i64;
        let mut tracks = vec![mkv::Track {
            number: 1,
            kind: mkv::Kind::Video,
            codec: "V_AV1".into(),
            private: self.config.clone(),
            width: self.width,
            height: self.height,
            default_duration: frame_ns(1) as u64,
            ..Default::default()
        }];
        let mut frames: Vec<mkv::Frame> = self
            .packets
            .iter()
            .map(|p| mkv::Frame { track: 1, time: frame_ns(p.pts), keyframe: p.keyframe, data: p.data.clone() })
            .collect();
        let mut duration = frame_ns(self.packets.len() as u64) as f64 / 1e9;
        if let Some(a) = audio {
            tracks.push(mkv::Track {
                number: 2,
                kind: mkv::Kind::Audio,
                codec: "A_OPUS".into(),
                private: a.head.bytes(),
                sample_rate: crate::opus::RATE as f64,
                channels: a.head.channels as u32,
                bit_depth: 0,
                default_duration: 20_000_000,
                ..Default::default()
            });
            let pre = a.head.pre_skip as i64;
            let mut start = 0i64;
            for (data, end) in &a.packets {
                let t = ((start - pre).max(0) as f64 * 1e9 / crate::opus::RATE as f64) as i64;
                frames.push(mkv::Frame { track: 2, time: t, keyframe: true, data: data.clone() });
                start = *end;
            }
            duration = duration.max((start - pre).max(0) as f64 / crate::opus::RATE as f64);
        }
        mkv::write(&mkv::Matroska { doc_type: "webm".into(), timescale: 1_000_000, duration, tracks, frames })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn gradient(i: u32) -> VideoFrame {
        let (w, h) = (64u32, 48u32);
        let mut data = Vec::new();
        for y in 0..h {
            for x in 0..w {
                data.push(((x * 3 + y * 2 + i * 4) % 220 + 16) as u8);
            }
        }
        data.extend(std::iter::repeat_n(128u8, (w * h / 2) as usize));
        VideoFrame { width: w, height: h, format: PixelFormat::Yuv420P, data, stride: w }
    }

    #[test]
    #[cfg(not(any(target_arch = "riscv32", target_arch = "riscv64")))]
    fn encode_then_decode() {
        let frames: Vec<VideoFrame> = (0..6).map(gradient).collect();
        let e = encode(&frames, 30, 1, EncodeOptions { speed: 10, quantizer: 60, ..Default::default() }).unwrap();
        assert_eq!(e.packets.len(), 6);
        assert!(e.packets[0].keyframe);
        let ivf = e.to_ivf();
        assert_eq!(read_ivf(&ivf).unwrap().frames.len(), 6);
        let back = decode_file(&ivf).unwrap();
        assert_eq!(back.len(), 6);
        assert_eq!((back[0].width, back[0].height, back[0].format), (64, 48, PixelFormat::Yuv420P));
        let diff: f64 = back[3].data[..64 * 48]
            .iter()
            .zip(&frames[3].data)
            .map(|(a, b)| (*a as f64 - *b as f64).abs())
            .sum::<f64>()
            / (64.0 * 48.0);
        assert!(diff < 6.0, "mean error {diff}");
        let webm = e.to_webm(None).unwrap();
        assert_eq!(decode_file(&webm).unwrap().len(), 6);
    }
}
