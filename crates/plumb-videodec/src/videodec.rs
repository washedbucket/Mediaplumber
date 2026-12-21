//! One entry point that decodes the video track of a file, whatever it holds: H.264 (Baseline, Main, High; CAVLC
//! and CABAC; B-frames), HEVC (Main, Main 10), VP8, VP9 and AV1, from MP4/MOV, Matroska/WebM, IVF or a raw
//! Annex B / OBU stream. Frames come out in display order as planar YUV.

use std::borrow::Cow;
use std::io::Cursor;
use std::sync::atomic::{AtomicUsize, Ordering};

use crate::core::{MediaError, PixelFormat, Result, VideoFrame};
use crate::{av1, mkv, mp4};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Codec {
    H264,
    Hevc,
    Vp8,
    Vp9,
    Av1,
    /// Motion JPEG: every frame is a JPEG picture.
    Mjpeg,
}

impl Codec {
    pub fn name(self) -> &'static str {
        match self {
            Codec::H264 => "h264",
            Codec::Hevc => "hevc",
            Codec::Vp8 => "vp8",
            Codec::Vp9 => "vp9",
            Codec::Av1 => "av1",
            Codec::Mjpeg => "mjpeg",
        }
    }
}

#[derive(Debug, Clone)]
pub struct Decoded {
    pub codec: Codec,
    /// Frames per second, when the container says.
    pub fps: f64,
    pub frames: Vec<VideoFrame>,
}

/// A video track pulled out of its container: the codec, its setup bytes and the coded frames in decode order.
#[derive(Debug, Clone)]
pub struct Track {
    pub codec: Codec,
    /// avcC / hvcC for length-prefixed H.264 and HEVC; empty for Annex B and the other codecs.
    pub config: Vec<u8>,
    pub fps: f64,
    pub packets: Vec<Vec<u8>>,
}

fn unsupported(s: impl std::fmt::Display) -> MediaError {
    MediaError::UnsupportedCodec(s.to_string())
}

fn err(s: impl std::fmt::Display) -> MediaError {
    MediaError::Codec(s.to_string())
}

/// Finds the video track of a file and returns its coded frames.
pub fn demux(data: &[u8], extension: Option<&str>) -> Result<Track> {
    if data.starts_with(b"DKIF") {
        let ivf = av1::read_ivf(data)?;
        let codec = match &ivf.fourcc {
            b"AV01" => Codec::Av1,
            b"VP90" => Codec::Vp9,
            b"VP80" => Codec::Vp8,
            other => return Err(unsupported(format!("IVF holds {}", String::from_utf8_lossy(other)))),
        };
        let fps = if ivf.scale > 0 { ivf.rate as f64 / ivf.scale as f64 } else { 0.0 };
        return Ok(Track { codec, config: Vec::new(), fps, packets: ivf.frames.into_iter().map(|f| f.data).collect() });
    }
    if data.starts_with(&[0x1a, 0x45, 0xdf, 0xa3]) {
        let m = mkv::read(data)?;
        let t = m
            .tracks
            .iter()
            .find(|t| t.kind == mkv::Kind::Video)
            .ok_or_else(|| unsupported("this file has no video track"))?;
        let codec = match t.codec.as_str() {
            "V_AV1" => Codec::Av1,
            "V_MJPEG" => Codec::Mjpeg,
            "V_VP9" => Codec::Vp9,
            "V_VP8" => Codec::Vp8,
            "V_MPEG4/ISO/AVC" => Codec::H264,
            "V_MPEGH/ISO/HEVC" => Codec::Hevc,
            other => return Err(unsupported(format!("Matroska video codec {other}"))),
        };
        let fps = if t.default_duration > 0 { 1e9 / t.default_duration as f64 } else { 0.0 };
        let mut frames: Vec<&mkv::Frame> = m.frames.iter().filter(|f| f.track == t.number).collect();
        // Matroska stores blocks in decode order already; keep that order.
        frames.retain(|f| !f.data.is_empty());
        let config = if matches!(codec, Codec::H264 | Codec::Hevc) { t.private.clone() } else { Vec::new() };
        return Ok(Track { codec, config, fps, packets: frames.into_iter().map(|f| f.data.clone()).collect() });
    }
    if data.len() > 12 && &data[4..8] == b"ftyp" {
        let mut c = Cursor::new(data);
        let movie = mp4::read(&mut c)?;
        let t = movie.video().ok_or_else(|| unsupported("this file has no video track"))?;
        let codec = match t.format.as_str() {
            "avc1" | "avc3" => Codec::H264,
            "hvc1" | "hev1" => Codec::Hevc,
            "vp09" => Codec::Vp9,
            "vp08" => Codec::Vp8,
            "av01" => Codec::Av1,
            "jpeg" | "mjpa" | "mp4v" => Codec::Mjpeg,
            other => return Err(unsupported(format!("MP4 video codec {other}"))),
        };
        let mut samples = t.samples.clone();
        samples.sort_by_key(|s| s.dts);
        let packets = samples.iter().map(|s| mp4::sample_bytes(&mut c, s)).collect::<Result<Vec<_>>>()?;
        let fps = if t.duration_seconds() > 0.0 { samples.len() as f64 / t.duration_seconds() } else { 0.0 };
        let config = if matches!(codec, Codec::H264 | Codec::Hevc) { t.description.clone() } else { Vec::new() };
        return Ok(Track { codec, config, fps, packets });
    }
    let ext = extension.unwrap_or("").trim_start_matches('.').to_ascii_lowercase();
    if data.starts_with(&[0xff, 0xd8, 0xff]) {
        return Ok(Track { codec: Codec::Mjpeg, config: Vec::new(), fps: 25.0, packets: jpeg_pictures(data) });
    }
    let codec = match ext.as_str() {
        "h264" | "264" | "avc" | "jsv" => Codec::H264,
        "h265" | "265" | "hevc" => Codec::Hevc,
        "obu" | "av1" => Codec::Av1,
        _ => sniff_annex_b(data).ok_or_else(|| MediaError::UnsupportedFormat("unknown video file".into()))?,
    };
    Ok(Track { codec, config: Vec::new(), fps: 0.0, packets: vec![data.to_vec()] })
}

/// Splits a stream of JPEG pictures placed one after another.
fn jpeg_pictures(data: &[u8]) -> Vec<Vec<u8>> {
    let mut starts: Vec<usize> =
        data.windows(3).enumerate().filter(|(_, w)| *w == [0xff, 0xd8, 0xff]).map(|(i, _)| i).collect();
    starts.retain(|&i| i == 0 || data[..i].ends_with(&[0xff, 0xd9]));
    starts.push(data.len());
    starts.windows(2).map(|w| data[w[0]..w[1]].to_vec()).collect()
}

/// One JPEG picture as a 4:2:0 frame (BT.601, limited range).
fn jpeg_frame(packet: &[u8]) -> Result<VideoFrame> {
    let image = image::load_from_memory_with_format(packet, image::ImageFormat::Jpeg).map_err(err)?.to_rgb8();
    let (width, height) = (image.width() as usize, image.height() as usize);
    let (half_width, half_height) = (width.div_ceil(2), height.div_ceil(2));
    let pixels = image.as_raw();
    let mut data = vec![0u8; width * height + 2 * half_width * half_height];
    for (i, p) in pixels.chunks_exact(3).enumerate() {
        let (r, g, b) = (i32::from(p[0]), i32::from(p[1]), i32::from(p[2]));
        data[i] = (((66 * r + 129 * g + 25 * b + 128) >> 8) + 16) as u8;
    }
    for y in 0..half_height {
        for x in 0..half_width {
            let mut sum = [0i32; 3];
            for (dx, dy) in [(0, 0), (1, 0), (0, 1), (1, 1)] {
                let at = ((2 * y + dy).min(height - 1) * width + (2 * x + dx).min(width - 1)) * 3;
                for c in 0..3 {
                    sum[c] += i32::from(pixels[at + c]);
                }
            }
            let [r, g, b] = sum.map(|v| (v + 2) / 4);
            let at = width * height + y * half_width + x;
            data[at] = (((-38 * r - 74 * g + 112 * b + 128) >> 8) + 128) as u8;
            data[at + half_width * half_height] = (((112 * r - 94 * g - 18 * b + 128) >> 8) + 128) as u8;
        }
    }
    Ok(VideoFrame {
        width: width as u32,
        height: height as u32,
        format: PixelFormat::Yuv420P,
        data,
        stride: width as u32,
    })
}

/// Tells H.264 from HEVC by the first NAL header after a start code.
fn sniff_annex_b(data: &[u8]) -> Option<Codec> {
    let start = data.windows(3).position(|w| w == [0, 0, 1])? + 3;
    let b = *data.get(start)?;
    if (b >> 1) & 0x3f == 32 {
        Some(Codec::Hevc)
    } else if b & 0x1f == 7 || b & 0x1f == 9 {
        Some(Codec::H264)
    } else {
        None
    }
}

/// The parameter sets of an hvcC record as Annex B, and its NAL length size.
pub fn hvcc_parameter_sets(hvcc: &[u8]) -> Result<(Vec<u8>, usize)> {
    if hvcc.len() < 23 {
        return Err(MediaError::Format("hvcC record is too short".into()));
    }
    let length_size = (hvcc[21] & 3) as usize + 1;
    let arrays = hvcc[22] as usize;
    let mut at = 23;
    let mut out = Vec::new();
    for _ in 0..arrays {
        let count = u16::from_be_bytes([*hvcc.get(at + 1).unwrap_or(&0), *hvcc.get(at + 2).unwrap_or(&0)]) as usize;
        at += 3;
        for _ in 0..count {
            let n = u16::from_be_bytes([*hvcc.get(at).unwrap_or(&0), *hvcc.get(at + 1).unwrap_or(&0)]) as usize;
            at += 2;
            let nal = hvcc.get(at..at + n).ok_or_else(|| MediaError::Format("hvcC record is cut short".into()))?;
            out.extend_from_slice(&[0, 0, 0, 1]);
            out.extend_from_slice(nal);
            at += n;
        }
    }
    Ok((out, length_size))
}

/// Turns the track's packets into Annex B byte streams, parameter sets first.
/// The packets as the decoders take them: H.264 and H.265 from a container get start codes and their parameter sets.
fn annex_b_packets(track: &Track) -> Result<Cow<'_, [Vec<u8>]>> {
    if track.config.is_empty() {
        return Ok(Cow::Borrowed(&track.packets));
    }
    let (sets, length_size) = match track.codec {
        Codec::H264 => mp4::avcc_parameter_sets(&track.config)?,
        _ => hvcc_parameter_sets(&track.config)?,
    };
    let mut out = Vec::with_capacity(track.packets.len() + 1);
    out.push(sets);
    out.extend(track.packets.iter().map(|p| mp4::avcc_to_annexb(p, length_size)));
    Ok(Cow::Owned(out))
}

fn yuv420(width: u32, height: u32, y: &[u8], u: &[u8], v: &[u8]) -> VideoFrame {
    let mut data = Vec::with_capacity(y.len() + u.len() + v.len());
    data.extend_from_slice(y);
    data.extend_from_slice(u);
    data.extend_from_slice(v);
    VideoFrame { width, height, format: PixelFormat::Yuv420P, data, stride: width }
}

fn decode_h264<'a>(headers: &'a [u8], packets: impl Iterator<Item = &'a Vec<u8>>) -> Result<Vec<VideoFrame>> {
    let mut dec = crate::h264dec::IntraDecoder::new();
    let mut out = Vec::new();
    let mut errors = 0;
    let picture = |p: crate::h264dec::Picture| yuv420(p.width as u32, p.height as u32, &p.y, &p.u, &p.v);
    for packet in std::iter::once(headers).chain(packets.map(Vec::as_slice)) {
        for nal in crate::h264dec::split_annexb(packet) {
            match dec.decode_nal(nal) {
                Ok(p) => out.extend(p.map(picture)),
                Err(e @ MediaError::UnsupportedFormat(_)) => return Err(e),
                // A damaged slice is skipped and decoding goes on, as players do.
                Err(_) => errors += 1,
            }
            while let Ok(Some(p)) = dec.decode_nal(&[]) {
                out.push(picture(p));
            }
        }
    }
    while let Some(p) = dec.flush() {
        out.push(picture(p));
    }
    if out.is_empty() && errors > 0 {
        return Err(err("H.264: nothing could be decoded"));
    }
    Ok(out)
}

fn decode_hevc<'a>(headers: &'a [u8], packets: impl Iterator<Item = &'a Vec<u8>>) -> Result<Vec<VideoFrame>> {
    let mut dec = crate::hevc::Decoder::new();
    let mut pics = Vec::new();
    let mut errors = 0;
    for packet in std::iter::once(headers).chain(packets.map(Vec::as_slice)) {
        for nal in crate::hevc::split_annexb(packet) {
            match dec.decode_nal(nal) {
                Err(e @ MediaError::UnsupportedFormat(_)) => return Err(e),
                // A damaged slice is skipped and decoding goes on, as players do.
                Err(_) => errors += 1,
                Ok(()) => {}
            }
            while let Some(p) = dec.next_picture() {
                pics.push(p);
            }
        }
    }
    dec.flush();
    while let Some(p) = dec.next_picture() {
        pics.push(p);
    }
    if pics.is_empty() && errors > 0 {
        return Err(err("H.265: nothing could be decoded"));
    }
    // Pictures come out in decoding order; display order is (coded video sequence, POC).
    pics.sort_by_key(|p| (p.sequence, p.poc));
    let plane = |v: &[u16], shift: u32| v.iter().map(|&s| (s >> shift).min(255) as u8).collect::<Vec<u8>>();
    Ok(pics
        .into_iter()
        .map(|p| {
            let shift = p.bit_depth - 8;
            yuv420(
                p.width as u32,
                p.height as u32,
                &plane(&p.planes[0], shift),
                &plane(&p.planes[1], shift),
                &plane(&p.planes[2], shift),
            )
        })
        .collect())
}

fn decode_vpx<'a>(codec: Codec, packets: impl Iterator<Item = &'a Vec<u8>>, out: Sink) -> Result<()> {
    use oximedia_codec::VideoDecoder;
    let config = oximedia_codec::DecoderConfig {
        codec: if codec == Codec::Vp9 { oximedia_core::CodecId::Vp9 } else { oximedia_core::CodecId::Vp8 },
        ..Default::default()
    };
    let mut dec: Box<dyn VideoDecoder> = if codec == Codec::Vp9 {
        Box::new(oximedia_codec::vp9::Vp9Decoder::new(config).map_err(|e| err(format!("VP9: {e:?}")))?)
    } else {
        Box::new(oximedia_codec::vp8::Vp8Decoder::new(config).map_err(|e| err(format!("VP8: {e:?}")))?)
    };
    let mut failed = None;
    let mut take = |dec: &mut Box<dyn VideoDecoder>| {
        while let Ok(Some(f)) = dec.receive_frame() {
            if f.planes.len() < 3 {
                continue;
            }
            let (w, h) = (f.width, f.height);
            let format = if f.planes[1].width >= w && f.planes[1].height >= h {
                PixelFormat::Yuv444P
            } else if f.planes[1].height >= h {
                PixelFormat::Yuv422P
            } else {
                PixelFormat::Yuv420P
            };
            let mut data = Vec::new();
            for p in &f.planes[..3] {
                for row in 0..p.height as usize {
                    let at = row * p.stride;
                    data.extend_from_slice(&p.data[at..at + p.width as usize]);
                }
            }
            if failed.is_none() {
                failed = out(VideoFrame { width: w, height: h, format, data, stride: w }).err();
            }
        }
    };
    for (i, p) in packets.enumerate() {
        if dec.send_packet(p, i as i64).is_err() {
            continue;
        }
        take(&mut dec);
    }
    let _ = dec.flush();
    take(&mut dec);
    failed.map_or(Ok(()), Err)
}

/// Where decoded frames go, in display order.
pub type Sink<'a> = &'a mut dyn FnMut(VideoFrame) -> Result<()>;

/// Like [`decode_track`], but hands each frame on as it comes, so a long video is not held in memory. The paths
/// that must see the whole stream first (MJPEG, software H.264 and H.265, groups decoded side by side) still do.
pub fn decode_track_each(track: &Track, out: Sink) -> Result<()> {
    if track.codec != Codec::Mjpeg {
        let packets = annex_b_packets(track)?;
        if let Some(mut engine) = crate::hw::open(track.codec) {
            let mut given = false;
            let done = crate::hw::decode_each(engine.as_mut(), &packets, &mut |frame| {
                given = true;
                out(frame)
            });
            match done {
                Ok(()) => return Ok(()),
                // Once frames are out, starting over in software would repeat them.
                Err(e) if given => return Err(e),
                Err(e) => eprintln!("{e}; decoding in software"),
            }
        }
        if matches!(track.codec, Codec::Vp8 | Codec::Vp9) && groups(track.codec, &packets).len() <= 1 {
            return decode_vpx(track.codec, packets.iter(), out);
        }
        return software(track.codec, &packets)?.into_iter().try_for_each(out);
    }
    decode_track(track)?.into_iter().try_for_each(out)
}

/// Decodes the frames of a track already pulled out of its container.
pub fn decode_track(track: &Track) -> Result<Vec<VideoFrame>> {
    if track.codec == Codec::Mjpeg {
        return track.packets.iter().map(|p| jpeg_frame(p)).collect();
    }
    // Anything the GPU cannot take is decoded in software instead.
    if let Some(mut engine) = crate::hw::open(track.codec) {
        match crate::hw::decode(engine.as_mut(), &annex_b_packets(track)?) {
            Ok(frames) => return Ok(frames),
            Err(e) => eprintln!("{e}; decoding in software"),
        }
    }
    software(track.codec, &annex_b_packets(track)?)
}

/// Decodes without the GPU. Groups of pictures that do not refer to each other run on their own threads.
fn software(codec: Codec, packets: &[Vec<u8>]) -> Result<Vec<VideoFrame>> {
    let groups = groups(codec, packets);
    let threads = std::thread::available_parallelism().map_or(1, |n| n.get()).min(groups.len());
    if threads <= 1 {
        return decode_group(codec, &[], packets);
    }
    let next = AtomicUsize::new(0);
    let mut done: Vec<(usize, Result<Vec<VideoFrame>>)> = std::thread::scope(|scope| {
        let work = || {
            let mut mine = Vec::new();
            while let Some(group) = groups.get(next.fetch_add(1, Ordering::Relaxed)) {
                mine.push((group.start, group.decode(codec, packets)));
            }
            mine
        };
        let workers: Vec<_> = (0..threads).map(|_| scope.spawn(work)).collect();
        workers.into_iter().flat_map(|w| w.join().unwrap_or_else(|e| std::panic::resume_unwind(e))).collect()
    });
    done.sort_by_key(|(start, _)| *start);
    let (mut out, mut damaged) = (Vec::new(), None);
    for (_, result) in done {
        match result {
            Ok(frames) => out.extend(frames),
            // As in one pass, a damaged stretch of H.264 or H.265 is skipped if anything else decodes.
            Err(e @ MediaError::Codec(_)) if matches!(codec, Codec::H264 | Codec::Hevc) => damaged = Some(e),
            Err(e) => return Err(e),
        }
    }
    match damaged {
        Some(e) if out.is_empty() => Err(e),
        _ => Ok(out),
    }
}

/// The NAL units of an Annex B packet as (type, whole unit).
fn units(codec: Codec, packet: &[u8]) -> impl Iterator<Item = (u8, &[u8])> {
    let split = match codec {
        Codec::H264 => crate::h264dec::split_annexb(packet),
        _ => crate::hevc::split_annexb(packet),
    };
    split.into_iter().filter_map(move |nal| {
        let &first = nal.first()?;
        Some((if codec == Codec::H264 { first & 0x1f } else { first >> 1 & 0x3f }, nal))
    })
}

/// Whether decoding can start afresh at `packets[at]` with nothing later referring to what came before.
fn starts_group(codec: Codec, packets: &[Vec<u8>], at: usize) -> bool {
    let packet = packets[at].as_slice();
    match codec {
        Codec::H264 => units(codec, packet).any(|(kind, _)| kind == 5),
        // An IDR or CRA picture.
        Codec::Hevc => units(codec, packet).any(|(kind, _)| matches!(kind, 19..=21)),
        // A shown key frame: no frame-to-show flag, type zero.
        Codec::Vp8 => packet.first().is_some_and(|b| b & 0x11 == 0x10),
        Codec::Vp9 => packet.first().is_some_and(|b| b >> 6 == 2 && b >> 4 & 3 != 3 && b & 0x0e == 0x02),
        Codec::Av1 | Codec::Mjpeg => av1_starts_group(packet),
    }
}

/// How many H.265 leading pictures follow the CRA picture at `packets[at]`. They come before it on screen and may
/// refer to the group before, so that group decodes them.
fn leading_pictures(codec: Codec, packets: &[Vec<u8>], at: usize) -> usize {
    if codec != Codec::Hevc || !units(codec, &packets[at]).any(|(kind, _)| kind == 21) {
        return 0;
    }
    packets[at + 1..].iter().take_while(|p| units(codec, p).any(|(kind, _)| matches!(kind, 6..=9))).count()
}

/// A stretch of the stream that decodes on its own.
struct Group {
    /// Parameter sets sent before the group, in Annex B form.
    headers: Vec<u8>,
    start: usize,
    end: usize,
    /// Leading pictures after the first one, which the group before decodes.
    skip: usize,
    /// The group runs on into the next one's CRA picture for the sake of its leading pictures; that picture, the last
    /// on screen, is the next group's to hand out.
    overlaps: bool,
}

impl Group {
    fn decode(&self, codec: Codec, packets: &[Vec<u8>]) -> Result<Vec<VideoFrame>> {
        let first = &packets[self.start..self.start + 1];
        let rest = &packets[self.start + 1 + self.skip..self.end];
        let mut frames = decode_group(codec, &self.headers, first.iter().chain(rest))?;
        if self.overlaps {
            frames.pop();
        }
        Ok(frames)
    }
}

/// An AV1 temporal unit that carries a sequence header and then a shown key frame.
fn av1_starts_group(mut data: &[u8]) -> bool {
    let mut sequence = false;
    while let Some(&header) = data.first() {
        let (mut at, mut size) = (1 + usize::from(header & 4 != 0), 0u64);
        if header & 2 == 0 {
            return false;
        }
        for i in 0..8 {
            let Some(&byte) = data.get(at) else { return false };
            at += 1;
            size |= u64::from(byte & 0x7f) << (7 * i);
            if byte & 0x80 == 0 {
                break;
            }
        }
        match header >> 3 & 15 {
            1 => sequence = true,
            3 | 6 => return sequence && data.get(at).is_some_and(|b| b & 0xf0 == 0x10),
            _ => {}
        }
        let Some(rest) = usize::try_from(size).ok().and_then(|size| data.get(at.checked_add(size)?..)) else {
            return false;
        };
        data = rest;
    }
    false
}

/// Splits a stream into independent groups, each with the parameter sets that came before it.
fn groups(codec: Codec, packets: &[Vec<u8>]) -> Vec<Group> {
    let mut sets: Vec<&[u8]> = Vec::new();
    let mut groups: Vec<Group> = Vec::new();
    for (at, packet) in packets.iter().enumerate() {
        if at == 0 || starts_group(codec, packets, at) {
            let skip = leading_pictures(codec, packets, at);
            if let Some(before) = groups.last_mut() {
                before.overlaps = skip > 0;
                before.end = if skip > 0 { at + 1 + skip } else { at };
            }
            let headers = sets.iter().flat_map(|set| [0, 0, 0, 1].iter().chain(*set)).copied().collect();
            groups.push(Group { headers, start: at, end: packets.len(), skip, overlaps: false });
        }
        if matches!(codec, Codec::H264 | Codec::Hevc) {
            let wanted = |kind| if codec == Codec::H264 { matches!(kind, 7 | 8) } else { matches!(kind, 32..=34) };
            for (_, nal) in units(codec, packet).filter(|&(kind, _)| wanted(kind)) {
                if !sets.contains(&nal) {
                    sets.push(nal);
                }
            }
        }
    }
    groups
}

fn decode_group<'a>(
    codec: Codec,
    headers: &'a [u8],
    packets: impl IntoIterator<Item = &'a Vec<u8>>,
) -> Result<Vec<VideoFrame>> {
    match codec {
        Codec::H264 => decode_h264(headers, packets.into_iter()),
        Codec::Hevc => decode_hevc(headers, packets.into_iter()),
        Codec::Vp8 | Codec::Vp9 => {
            let mut frames = Vec::new();
            decode_vpx(codec, packets.into_iter(), &mut |frame| {
                frames.push(frame);
                Ok(())
            })?;
            Ok(frames)
        }
        Codec::Av1 | Codec::Mjpeg => {
            let mut dec = av1::Decoder::new(0)?;
            let mut out = Vec::new();
            for p in packets {
                dec.decode(p, &mut out)?;
            }
            dec.flush(&mut out)?;
            Ok(out)
        }
    }
}

/// Decodes the video track of a file. `extension` helps with raw streams (".h264", ".hevc", ".obu").
pub fn decode(data: &[u8], extension: Option<&str>) -> Result<Decoded> {
    let track = demux(data, extension)?;
    let frames = decode_track(&track)?;
    Ok(Decoded { codec: track.codec, fps: track.fps, frames })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sniffs_annex_b() {
        assert_eq!(sniff_annex_b(&[0, 0, 0, 1, 0x67, 0x64]), Some(Codec::H264));
        assert_eq!(sniff_annex_b(&[0, 0, 0, 1, 0x40, 0x01]), Some(Codec::Hevc));
    }

    #[test]
    fn decodes_av1_through_webm() {
        let frames: Vec<VideoFrame> = (0..3u8)
            .map(|i| {
                let mut data = vec![60 + i * 30; 32 * 32];
                data.extend(std::iter::repeat_n(128, 32 * 32 / 2));
                VideoFrame { width: 32, height: 32, format: PixelFormat::Yuv420P, data, stride: 32 }
            })
            .collect();
        let e = av1::encode(&frames, 24, 1, av1::EncodeOptions { speed: 10, ..Default::default() }).unwrap();
        let d = decode(&e.to_webm(None).unwrap(), None).unwrap();
        assert_eq!(d.codec, Codec::Av1);
        assert_eq!(d.frames.len(), 3);
        assert!((d.fps - 24.0).abs() < 0.01);
    }
}
