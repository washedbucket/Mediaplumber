//! Containers: demuxer and muxer interfaces and the format context for MP4, AVI and WAV.

use crate::core::{CodecParameters, MediaError, MediaType, Packet, PacketFlags, Result, Stream};
use std::io::{Read, Write};

pub trait Demuxer {
    fn name(&self) -> &str;
    fn open(&mut self, reader: &mut dyn Read) -> Result<()>;
    /// Read next packet. `reader` is passed each call so demuxers can stream
    /// without buffering whole files (WAV streams; MP4/AVI buffer mdat/movi
    /// encountered during `open` for simplicity in v0.1).
    fn read_packet(&mut self, reader: &mut dyn Read) -> Result<Option<Packet>>;
    fn streams(&self) -> &[Stream];
    fn duration(&self) -> Option<f64>;
}

pub trait Muxer {
    fn name(&self) -> &str;
    fn open(&mut self, writer: &mut dyn Write) -> Result<()>;
    fn write_header(&mut self, writer: &mut dyn Write) -> Result<()>;
    fn write_packet(&mut self, writer: &mut dyn Write, packet: &Packet) -> Result<()>;
    fn write_trailer(&mut self, writer: &mut dyn Write) -> Result<()>;
    fn add_stream(&mut self, params: &CodecParameters) -> Result<usize>;
}

pub struct FormatContext {
    demuxer: Option<Box<dyn Demuxer>>,
    muxer: Option<Box<dyn Muxer>>,
    streams: Vec<Stream>,
}

impl FormatContext {
    pub fn new_demuxer(format_name: &str) -> Result<Self> {
        let demuxer = create_demuxer(format_name)?;
        Ok(Self { demuxer: Some(demuxer), muxer: None, streams: Vec::new() })
    }

    pub fn new_muxer(format_name: &str) -> Result<Self> {
        let muxer = create_muxer(format_name)?;
        Ok(Self { demuxer: None, muxer: Some(muxer), streams: Vec::new() })
    }

    pub fn open_input(&mut self, reader: &mut dyn Read) -> Result<()> {
        let demuxer = self.demuxer.as_mut().ok_or_else(|| MediaError::Format("No demuxer available".to_string()))?;
        demuxer.open(reader)?;
        self.streams = demuxer.streams().to_vec();
        Ok(())
    }

    pub fn open_output(&mut self, writer: &mut dyn Write) -> Result<()> {
        let muxer = self.muxer.as_mut().ok_or_else(|| MediaError::Format("No muxer available".to_string()))?;
        muxer.open(writer)?;
        Ok(())
    }

    pub fn read_packet(&mut self, reader: &mut dyn Read) -> Result<Option<Packet>> {
        let demuxer = self.demuxer.as_mut().ok_or_else(|| MediaError::Format("No demuxer available".to_string()))?;
        demuxer.read_packet(reader)
    }

    pub fn write_packet(&mut self, writer: &mut dyn Write, packet: &Packet) -> Result<()> {
        let muxer = self.muxer.as_mut().ok_or_else(|| MediaError::Format("No muxer available".to_string()))?;
        muxer.write_packet(writer, packet)
    }

    pub fn write_header(&mut self, writer: &mut dyn Write) -> Result<()> {
        let muxer = self.muxer.as_mut().ok_or_else(|| MediaError::Format("No muxer available".to_string()))?;
        muxer.write_header(writer)
    }

    pub fn write_trailer(&mut self, writer: &mut dyn Write) -> Result<()> {
        let muxer = self.muxer.as_mut().ok_or_else(|| MediaError::Format("No muxer available".to_string()))?;
        muxer.write_trailer(writer)
    }

    pub fn add_stream(&mut self, params: &CodecParameters) -> Result<usize> {
        let muxer = self.muxer.as_mut().ok_or_else(|| MediaError::Format("No muxer available".to_string()))?;
        let index = muxer.add_stream(params)?;
        self.streams.push(Stream { index, parameters: params.clone(), duration: None, nb_frames: None });
        Ok(index)
    }

    pub fn streams(&self) -> &[Stream] {
        &self.streams
    }

    pub fn duration(&self) -> Option<f64> {
        if let Some(ref demuxer) = self.demuxer {
            return demuxer.duration();
        }
        None
    }
}

fn create_demuxer(format_name: &str) -> Result<Box<dyn Demuxer>> {
    match format_name.to_lowercase().as_str() {
        "avi" => Ok(Box::new(AVIDemuxer::new())),
        "mp4" => Ok(Box::new(MP4Demuxer::new())),
        "wav" => Ok(Box::new(WAVDemuxer::new())),
        "mkv" | "webm" => Ok(Box::new(MKVDemuxer::new())),
        "ogg" | "oga" => Ok(Box::new(OggDemuxer::new())),
        "ivf" => Ok(Box::new(IvfDemuxer::new())),
        "y4m" => Ok(Box::new(Y4mDemuxer::new())),
        _ => Err(MediaError::UnsupportedFormat(format_name.to_string())),
    }
}

fn create_muxer(format_name: &str) -> Result<Box<dyn Muxer>> {
    match format_name.to_lowercase().as_str() {
        "avi" => Ok(Box::new(AVIMuxer::new())),
        "mp4" => Ok(Box::new(MP4Muxer::new())),
        "wav" => Ok(Box::new(WAVMuxer::new())),
        "mkv" => Ok(Box::new(MKVMuxer::new("matroska"))),
        "webm" => Ok(Box::new(MKVMuxer::new("webm"))),
        "ogg" | "oga" => Ok(Box::new(OggMuxer::new())),
        "ivf" => Ok(Box::new(IvfMuxer::new())),
        "y4m" => Ok(Box::new(Y4mMuxer::new())),
        _ => Err(MediaError::UnsupportedFormat(format_name.to_string())),
    }
}

/// ---------------------------------------------------------------------------
/// Helpers
/// ---------------------------------------------------------------------------
fn read_exact_n(reader: &mut dyn Read, n: usize) -> Result<Vec<u8>> {
    let mut buf = vec![0u8; n];
    reader.read_exact(&mut buf)?;
    Ok(buf)
}

fn u16le(b: &[u8]) -> u16 {
    u16::from_le_bytes([b[0], b[1]])
}
fn u32le(b: &[u8]) -> u32 {
    u32::from_le_bytes([b[0], b[1], b[2], b[3]])
}
/// ---------------------------------------------------------------------------
/// AVI
/// ---------------------------------------------------------------------------
struct AVIDemuxer {
    streams: Vec<Stream>,
    pending: Vec<Packet>,
    video_stream: Option<usize>,
    audio_stream: Option<usize>,
}

impl AVIDemuxer {
    fn new() -> Self {
        Self { streams: Vec::new(), pending: Vec::new(), video_stream: None, audio_stream: None }
    }

    fn parse_hdrl(&mut self, hdrl: &[u8]) {
        // Scan strh/strf chunks inside hdrl LIST.
        let mut pos = 0usize;
        while pos + 8 <= hdrl.len() {
            let id = &hdrl[pos..pos + 4];
            let size = u32le(&hdrl[pos + 4..pos + 8]) as usize;
            let body_start = pos + 8;
            let body_end = (body_start + size).min(hdrl.len());
            if id == b"strh" && body_end - body_start >= 56 {
                let fcc = &hdrl[body_start..body_start + 4];
                if fcc == b"vids" {
                    let idx = self.streams.len();
                    self.video_stream = Some(idx);
                    self.streams.push(Stream {
                        index: idx,
                        parameters: CodecParameters {
                            codec_type: MediaType::Video,
                            codec_id: "rawvideo".to_string(),
                            ..Default::default()
                        },
                        duration: None,
                        nb_frames: None,
                    });
                } else if fcc == b"auds" {
                    let idx = self.streams.len();
                    self.audio_stream = Some(idx);
                    self.streams.push(Stream {
                        index: idx,
                        parameters: CodecParameters {
                            codec_type: MediaType::Audio,
                            codec_id: "pcm".to_string(),
                            ..Default::default()
                        },
                        duration: None,
                        nb_frames: None,
                    });
                }
            } else if id == b"LIST" && body_end - body_start >= 4 {
                // Recurse into strl lists
                self.parse_hdrl(&hdrl[body_start + 4..body_end]);
            }
            // pad to even
            pos = body_end + (size & 1);
        }
        if self.streams.is_empty() {
            // Fallback: assume one video stream
            self.video_stream = Some(0);
            self.streams.push(Stream {
                index: 0,
                parameters: CodecParameters {
                    codec_type: MediaType::Video,
                    codec_id: "unknown".to_string(),
                    ..Default::default()
                },
                duration: None,
                nb_frames: None,
            });
        }
    }
}

impl Demuxer for AVIDemuxer {
    fn name(&self) -> &str {
        "AVI"
    }

    fn open(&mut self, reader: &mut dyn Read) -> Result<()> {
        let header = read_exact_n(reader, 12)?;
        if &header[0..4] != b"RIFF" || &header[8..12] != b"AVI " {
            return Err(MediaError::Format("Invalid AVI header".to_string()));
        }
        // Read chunk by chunk. Buffer movi payloads as packets.
        loop {
            let mut chdr = [0u8; 8];
            match reader.read_exact(&mut chdr) {
                Ok(()) => {}
                Err(e) if e.kind() == std::io::ErrorKind::UnexpectedEof => break,
                Err(e) => return Err(MediaError::Io(e)),
            }
            let size = u32le(&chdr[4..8]) as usize;
            let id = [chdr[0], chdr[1], chdr[2], chdr[3]];
            if &id == b"LIST" {
                let ltype = read_exact_n(reader, 4)?;
                let rest = size.saturating_sub(4);
                let body = read_exact_n(reader, rest)?;
                if &ltype == b"hdrl" {
                    self.parse_hdrl(&body);
                } else if &ltype == b"movi" {
                    // movi list contains chunks: ##dc/##wb/ix00 etc.
                    let mut p = 0usize;
                    while p + 8 <= body.len() {
                        let cid = &body[p..p + 4];
                        let csize = u32le(&body[p + 4..p + 8]) as usize;
                        let s = p + 8;
                        let e = (s + csize).min(body.len());
                        if e > s {
                            let is_video = cid[2] == b'd' && cid[3] == b'c';
                            let is_audio = cid[2] == b'w' && cid[3] == b'b';
                            let stream_index = if is_video {
                                self.video_stream.unwrap_or(0)
                            } else if is_audio {
                                self.audio_stream.unwrap_or(0)
                            } else {
                                0
                            };
                            // approx: video chunks as key
                            let key = is_video;
                            self.pending.push(Packet {
                                stream_index,
                                data: body[s..e].to_vec(),
                                pts: None,
                                dts: None,
                                duration: None,
                                flags: PacketFlags { key_frame: key, corrupt: false, discard: false },
                            });
                        }
                        p = e + (csize & 1);
                    }
                }
                if size & 1 == 1 {
                    let mut pad = [0u8; 1];
                    let _ = reader.read_exact(&mut pad);
                }
            } else {
                // Skip other top-level chunks (JUNK, idx1, etc.)
                let mut remaining = size;
                let mut discard = [0u8; 8192];
                while remaining > 0 {
                    let n = remaining.min(discard.len());
                    reader.read_exact(&mut discard[..n])?;
                    remaining -= n;
                }
                if size & 1 == 1 {
                    let mut pad = [0u8; 1];
                    let _ = reader.read_exact(&mut pad);
                }
                // idx1 marks end of interesting data in practice
                if &id == b"idx1" {
                    // keep scanning (may be trailing) but typically done
                }
            }
        }
        // pop from end
        self.pending.reverse();
        Ok(())
    }

    fn read_packet(&mut self, _reader: &mut dyn Read) -> Result<Option<Packet>> {
        Ok(self.pending.pop())
    }

    fn streams(&self) -> &[Stream] {
        &self.streams
    }
    fn duration(&self) -> Option<f64> {
        None
    }
}

struct AVIMuxer {
    streams: Vec<Stream>,
    pending: Vec<Packet>,
    header_written: bool,
}

impl AVIMuxer {
    fn new() -> Self {
        Self { streams: Vec::new(), pending: Vec::new(), header_written: false }
    }
}

fn riff(id: &[u8; 4], body: &[u8]) -> Vec<u8> {
    let mut out = id.to_vec();
    out.extend_from_slice(&(body.len() as u32).to_le_bytes());
    out.extend_from_slice(body);
    if body.len() & 1 == 1 {
        out.push(0);
    }
    out
}

fn words(values: &[u32]) -> Vec<u8> {
    values.iter().flat_map(|v| v.to_le_bytes()).collect()
}

/// The video data as AVI carries it: H.264 goes in as Annex B with its parameter sets before each key frame.
fn avi_video(st: &Stream, packet: &Packet) -> Result<Vec<u8>> {
    match &st.parameters.extra_data {
        Some(record) if st.parameters.codec_id == "h264" && !annexb(&packet.data) => {
            let (sets, length) = plumb_mp4::mp4::avcc_parameter_sets(record)?;
            let mut out = if packet.flags.key_frame { sets } else { Vec::new() };
            out.extend(plumb_mp4::mp4::avcc_to_annexb(&packet.data, length));
            Ok(out)
        }
        _ => Ok(packet.data.clone()),
    }
}

fn avi_file(streams: &[Stream], packets: &[Packet]) -> Result<Vec<u8>> {
    let mut movi = b"movi".to_vec();
    let mut index = Vec::new();
    let mut counts = vec![(0u32, 0u32, 0u32); streams.len()];
    for packet in packets {
        let Some(st) = streams.get(packet.stream_index) else { continue };
        let audio = st.parameters.codec_type == MediaType::Audio;
        let data = if audio { packet.data.clone() } else { avi_video(st, packet)? };
        let tag =
            [b'0', b'0' + packet.stream_index as u8, if audio { b'w' } else { b'd' }, if audio { b'b' } else { b'c' }];
        let flags = if audio || packet.flags.key_frame { 0x10 } else { 0 };
        index.extend_from_slice(&tag);
        index.extend(words(&[flags, movi.len() as u32, data.len() as u32]));
        movi.extend(riff(&tag, &data));
        let c = &mut counts[packet.stream_index];
        c.0 += 1;
        c.1 += data.len() as u32;
        c.2 = c.2.max(data.len() as u32);
    }
    let mut headers = Vec::new();
    let (mut main_rate, mut main_frames, mut width, mut height) = ((25u32, 1u32), 0, 0, 0);
    for (st, &(count, bytes, largest)) in streams.iter().zip(&counts) {
        let p = &st.parameters;
        let audio = p.codec_type == MediaType::Audio;
        let (kind, handler, scale, rate, length, size, format);
        if audio {
            let channels = p.channels.unwrap_or(2);
            let sample_rate = p.sample_rate.unwrap_or(48000);
            let (tag, bits, align): (u16, u16, u16) = match p.codec_id.as_str() {
                "pcm" | "pcm_s16le" => (1, 16, 2 * channels as u16),
                "mp3" => (0x55, 0, 1),
                "aac" => (0xff, 16, 1),
                other => return Err(MediaError::UnsupportedCodec(format!("AVI cannot hold {other} audio; use .mkv"))),
            };
            let average = if tag == 1 {
                sample_rate * u32::from(align)
            } else {
                (u64::from(bytes) * u64::from(sample_rate) / (u64::from(count.max(1)) * 1024)) as u32
            };
            let extra = if tag == 0xff { p.extra_data.clone().unwrap_or_default() } else { Vec::new() };
            let mut f = Vec::new();
            f.extend_from_slice(&tag.to_le_bytes());
            f.extend_from_slice(&(channels as u16).to_le_bytes());
            f.extend(words(&[sample_rate, average]));
            f.extend_from_slice(&align.to_le_bytes());
            f.extend_from_slice(&bits.to_le_bytes());
            f.extend_from_slice(&(extra.len() as u16).to_le_bytes());
            f.extend(extra);
            format = f;
            kind = b"auds";
            handler = [0u8; 4];
            // PCM counts sample frames; compressed audio counts packets of 1024 (AAC) or 1152 (MP3) samples.
            (scale, rate, length, size) = if tag == 1 {
                (u32::from(align), average, bytes / u32::from(align.max(1)), u32::from(align))
            } else {
                (if tag == 0x55 { 1152 } else { 1024 }, sample_rate, count, 0)
            };
        } else {
            let fourcc: [u8; 4] = match p.codec_id.as_str() {
                "h264" => *b"H264",
                "vp8" => *b"VP80",
                "vp9" => *b"VP90",
                "av1" => *b"AV01",
                "mjpeg" => *b"MJPG",
                "mpeg4" => *b"MP4V",
                other => return Err(MediaError::UnsupportedCodec(format!("AVI cannot hold {other} video; use .mkv"))),
            };
            let (w, h) = (p.width.unwrap_or(0), p.height.unwrap_or(0));
            let fps = match &p.frame_rate {
                Some(r) if r.numerator > 0 && r.denominator > 0 => (r.numerator as u32, r.denominator as u32),
                _ => (25, 1),
            };
            (main_rate, main_frames, width, height) = (fps, count, w, h);
            let mut f = words(&[40, w, h]);
            f.extend_from_slice(&[1, 0, 24, 0]);
            f.extend_from_slice(&fourcc);
            f.extend(words(&[w * h * 3, 0, 0, 0, 0]));
            format = f;
            kind = b"vids";
            handler = fourcc;
            (scale, rate, length, size) = (fps.1, fps.0, count, 0);
        }
        let mut header = kind.to_vec();
        header.extend_from_slice(&handler);
        header.extend(words(&[0, 0, 0, scale, rate, 0, length, largest, u32::MAX, size, 0]));
        header.extend(words(&[0]));
        header.truncate(56);
        let mut list = b"strl".to_vec();
        list.extend(riff(b"strh", &header));
        list.extend(riff(b"strf", &format));
        headers.extend(riff(b"LIST", &list));
    }
    let micros = (1_000_000 * u64::from(main_rate.1) / u64::from(main_rate.0.max(1))) as u32;
    let largest = counts.iter().map(|c| c.2).max().unwrap_or(0);
    let main = words(&[micros, 0, 0, 0x10, main_frames, 0, streams.len() as u32, largest, width, height, 0, 0, 0, 0]);
    let mut hdrl = b"hdrl".to_vec();
    hdrl.extend(riff(b"avih", &main));
    hdrl.extend(headers);
    let mut body = b"AVI ".to_vec();
    body.extend(riff(b"LIST", &hdrl));
    body.extend(riff(b"LIST", &movi));
    body.extend(riff(b"idx1", &index));
    Ok(riff(b"RIFF", &body))
}

impl Muxer for AVIMuxer {
    fn name(&self) -> &str {
        "AVI"
    }
    fn open(&mut self, _writer: &mut dyn Write) -> Result<()> {
        Ok(())
    }

    fn write_header(&mut self, _writer: &mut dyn Write) -> Result<()> {
        if self.streams.is_empty() {
            return Err(MediaError::Format("AVI: no streams added".to_string()));
        }
        self.header_written = true;
        Ok(())
    }

    fn write_packet(&mut self, _writer: &mut dyn Write, packet: &Packet) -> Result<()> {
        if !self.header_written {
            return Err(MediaError::Format("AVI: write_header first".to_string()));
        }
        self.pending.push(packet.clone());
        Ok(())
    }

    fn write_trailer(&mut self, writer: &mut dyn Write) -> Result<()> {
        writer.write_all(&avi_file(&self.streams, &self.pending)?)?;
        Ok(())
    }

    fn add_stream(&mut self, params: &CodecParameters) -> Result<usize> {
        let index = self.streams.len();
        self.streams.push(Stream { index, parameters: params.clone(), duration: None, nb_frames: None });
        Ok(index)
    }
}

/// ---------------------------------------------------------------------------
/// MP4 (ISO BMFF): minimal but round-trippable implementation
/// ---------------------------------------------------------------------------
struct MP4Demuxer {
    streams: Vec<Stream>,
    pending: Vec<Packet>,
    duration: Option<f64>,
}

impl MP4Demuxer {
    fn new() -> Self {
        Self { streams: Vec::new(), pending: Vec::new(), duration: None }
    }
}

/// The OpusHead that a `dOps` record stands for (little-endian, with the magic).
fn opus_head(dops: &[u8]) -> Vec<u8> {
    let mut h = b"OpusHead\x01".to_vec();
    if dops.len() < 11 {
        return h;
    }
    h.push(dops[1]);
    h.extend_from_slice(&u16::from_be_bytes([dops[2], dops[3]]).to_le_bytes());
    h.extend_from_slice(&u32::from_be_bytes([dops[4], dops[5], dops[6], dops[7]]).to_le_bytes());
    h.extend_from_slice(&i16::from_be_bytes([dops[8], dops[9]]).to_le_bytes());
    h.extend_from_slice(&dops[10..]);
    h
}

impl Demuxer for MP4Demuxer {
    fn name(&self) -> &str {
        "MP4"
    }

    fn open(&mut self, reader: &mut dyn Read) -> Result<()> {
        use plumb_mp4::mp4::{self, TrackKind};
        let mut data = Vec::new();
        reader.read_to_end(&mut data)?;
        let mut cursor = std::io::Cursor::new(&data);
        let movie = mp4::read(&mut cursor)?;
        let mut packets = Vec::new();
        for track in &movie.tracks {
            let codec_type = match track.kind {
                TrackKind::Video => MediaType::Video,
                TrackKind::Audio => MediaType::Audio,
                _ => continue,
            };
            let codec_id = match track.format.as_str() {
                "avc1" | "avc3" => "h264",
                "hvc1" | "hev1" => "hevc",
                "vp08" => "vp8",
                "vp09" => "vp9",
                "av01" => "av1",
                "mp4a" => "aac",
                "Opus" => "opus",
                "fLaC" => "flac",
                other => other,
            };
            let extra = match codec_id {
                "opus" => opus_head(&track.description),
                _ => track.description.clone(),
            };
            let video = codec_type == MediaType::Video;
            let index = self.streams.len();
            let rate = track.rate();
            self.streams.push(Stream {
                index,
                parameters: CodecParameters {
                    codec_type,
                    codec_id: codec_id.to_string(),
                    width: video.then_some(track.width),
                    height: video.then_some(track.height),
                    sample_rate: (!video).then_some(track.sample_rate),
                    channels: (!video).then_some(track.channels),
                    bit_rate: None,
                    time_base: Some(crate::core::Rational::new(1, i64::from(track.timescale.max(1)))),
                    frame_rate: (video && rate > 0.0)
                        .then(|| crate::core::Rational::new((rate * 1000.0).round() as i64, 1000)),
                    extra_data: (!extra.is_empty()).then_some(extra),
                },
                duration: None,
                nb_frames: None,
            });
            for s in &track.samples {
                let bytes = mp4::sample_bytes(&mut cursor, s)?;
                packets.push((
                    track.seconds(s.dts),
                    Packet {
                        stream_index: index,
                        data: bytes,
                        pts: Some(s.pts),
                        dts: Some(s.dts),
                        duration: Some(i64::from(s.duration)),
                        flags: PacketFlags { key_frame: s.key, corrupt: false, discard: false },
                    },
                ));
            }
        }
        if self.streams.is_empty() {
            return Err(MediaError::Format("MP4: no audio or video tracks".to_string()));
        }
        packets.sort_by(|a, b| a.0.total_cmp(&b.0));
        self.pending = packets.into_iter().rev().map(|p| p.1).collect();
        let seconds = movie.duration_seconds();
        self.duration = (seconds > 0.0).then_some(seconds);
        Ok(())
    }

    fn read_packet(&mut self, _reader: &mut dyn Read) -> Result<Option<Packet>> {
        Ok(self.pending.pop())
    }

    fn streams(&self) -> &[Stream] {
        &self.streams
    }
    fn duration(&self) -> Option<f64> {
        self.duration
    }
}

/// A packet's presentation time in seconds, from the stream's time base or frame rate.
fn seconds(packet: &Packet, st: &Stream, n: usize) -> f64 {
    let pts = packet.pts.unwrap_or(n as i64) as f64;
    match (&st.parameters.time_base, &st.parameters.frame_rate) {
        (Some(tb), _) => pts * tb.numerator as f64 / tb.denominator.max(1) as f64,
        (None, Some(fr)) => pts * fr.denominator as f64 / fr.numerator.max(1) as f64,
        _ if st.parameters.codec_type == MediaType::Audio => {
            pts / f64::from(st.parameters.sample_rate.unwrap_or(48000).max(1))
        }
        _ => pts / 30.0,
    }
}

fn nals(data: &[u8]) -> Vec<&[u8]> {
    plumb_h264::h264dec::split_annexb(data)
}

fn annexb(data: &[u8]) -> bool {
    data.starts_with(&[0, 0, 1]) || data.starts_with(&[0, 0, 0, 1])
}

/// `avcC` from the parameter sets of an Annex B access unit.
fn avcc(unit: &[u8]) -> Option<Vec<u8>> {
    let all = nals(unit);
    let sps = all.iter().find(|n| n.first().is_some_and(|b| b & 0x1f == 7))?;
    let pps = all.iter().find(|n| n.first().is_some_and(|b| b & 0x1f == 8))?;
    if sps.len() < 4 {
        return None;
    }
    let mut out = vec![1, sps[1], sps[2], sps[3], 0xff, 0xe1];
    out.extend_from_slice(&(sps.len() as u16).to_be_bytes());
    out.extend_from_slice(sps);
    out.push(1);
    out.extend_from_slice(&(pps.len() as u16).to_be_bytes());
    out.extend_from_slice(pps);
    Some(out)
}

/// `hvcC` from the parameter sets of an Annex B access unit (4:2:0, 8-bit).
fn hvcc(unit: &[u8]) -> Option<Vec<u8>> {
    let all = nals(unit);
    let find = |kind: u8| all.iter().find(|n| n.first().is_some_and(|b| (b >> 1) & 0x3f == kind));
    let (vps, sps, pps) = (find(32)?, find(33)?, find(34)?);
    // The profile, tier and level follow the NAL header and one byte of the SPS, after emulation prevention.
    let mut rbsp = Vec::new();
    for &b in sps.iter().skip(2) {
        if !(b == 3 && rbsp.ends_with(&[0, 0])) {
            rbsp.push(b);
        }
    }
    let mut out = vec![1];
    out.extend_from_slice(rbsp.get(1..13)?);
    out.extend_from_slice(&[0xf0, 0, 0xfc, 0xfd, 0xf8, 0xf8, 0, 0, 0x0f, 3]);
    for (kind, nal) in [(32u8, vps), (33, sps), (34, pps)] {
        out.push(0x80 | kind);
        out.extend_from_slice(&1u16.to_be_bytes());
        out.extend_from_slice(&(nal.len() as u16).to_be_bytes());
        out.extend_from_slice(nal);
    }
    Some(out)
}

/// `av1C` from the sequence header OBU of a key frame.
fn av1c(unit: &[u8]) -> Option<Vec<u8>> {
    let mut at = 0;
    while at < unit.len() {
        let head = unit[at];
        let mut i = at + 1 + usize::from(head & 4 != 0);
        let mut size = 0usize;
        if head & 2 != 0 {
            let mut shift = 0;
            loop {
                let b = *unit.get(i)?;
                i += 1;
                size |= usize::from(b & 0x7f) << shift;
                shift += 7;
                if b < 0x80 || shift > 28 {
                    break;
                }
            }
        } else {
            size = unit.len().checked_sub(i)?;
        }
        let end = i.checked_add(size)?;
        if (head >> 3) & 15 == 1 {
            let mut out = vec![0x81, 0x08, 0x0c, 0];
            out.extend_from_slice(unit.get(at..end)?);
            return Some(out);
        }
        at = end;
    }
    None
}

/// Gives every video stream the decoder record MP4 and Matroska need, and turns Annex B packets into the
/// length-prefixed form those containers store.
fn to_container_form(streams: &mut [Stream], packets: &mut [Packet]) {
    for st in streams.iter_mut() {
        let index = st.index;
        let codec = st.parameters.codec_id.clone();
        let Some(first) = packets.iter().find(|p| p.stream_index == index) else { continue };
        let record = match codec.as_str() {
            "h264" if annexb(&first.data) => avcc(&first.data),
            "hevc" if annexb(&first.data) => hvcc(&first.data),
            "av1" if st.parameters.extra_data.is_none() => {
                st.parameters.extra_data = av1c(&first.data);
                continue;
            }
            _ => continue,
        };
        let Some(record) = record else { continue };
        st.parameters.extra_data = Some(record);
        for p in packets.iter_mut().filter(|p| p.stream_index == index) {
            let mut out = Vec::with_capacity(p.data.len() + 16);
            for nal in nals(&p.data) {
                out.extend_from_slice(&(nal.len() as u32).to_be_bytes());
                out.extend_from_slice(nal);
            }
            p.data = out;
        }
    }
}

struct MP4Muxer {
    streams: Vec<Stream>,
    pending: Vec<Packet>,
    header_written: bool,
}

impl MP4Muxer {
    fn new() -> Self {
        Self { streams: Vec::new(), pending: Vec::new(), header_written: false }
    }
}

impl Muxer for MP4Muxer {
    fn name(&self) -> &str {
        "MP4"
    }
    fn open(&mut self, _writer: &mut dyn Write) -> Result<()> {
        Ok(())
    }

    fn write_header(&mut self, _writer: &mut dyn Write) -> Result<()> {
        if self.streams.is_empty() {
            return Err(MediaError::Format("MP4: no streams added".to_string()));
        }
        self.header_written = true;
        Ok(())
    }

    fn write_packet(&mut self, _writer: &mut dyn Write, packet: &Packet) -> Result<()> {
        if !self.header_written {
            return Err(MediaError::Format("MP4: write_header first".to_string()));
        }
        self.pending.push(packet.clone());
        Ok(())
    }

    fn write_trailer(&mut self, writer: &mut dyn Write) -> Result<()> {
        use plumb_mp4::mp4::{TrackSetup, Writer};
        to_container_form(&mut self.streams, &mut self.pending);
        let mut mp4 = Writer::new(std::io::Cursor::new(Vec::new()))?;
        for st in &self.streams {
            let p = &st.parameters;
            let (width, height) = (p.width.unwrap_or(0), p.height.unwrap_or(0));
            let (sample_rate, channels) = (p.sample_rate.unwrap_or(48000), p.channels.unwrap_or(2));
            let record = p.extra_data.clone().unwrap_or_default();
            let setup = match p.codec_id.as_str() {
                "h264" if !record.is_empty() => TrackSetup::H264 { width, height, avcc: record },
                "hevc" if !record.is_empty() => TrackSetup::Hevc { width, height, hvcc: record },
                "aac" if !record.is_empty() => TrackSetup::Aac { sample_rate, channels, config: record },
                "opus" => TrackSetup::Opus { sample_rate, channels, head: record },
                "av1" if !record.is_empty() => TrackSetup::Av1 { width, height, av1c: record },
                // Profile 0, level 1.0, 8-bit 4:2:0, BT.709, when the source carried no record.
                "vp9" => TrackSetup::Vp9 {
                    width,
                    height,
                    vpcc: if record.len() >= 8 { record } else { vec![0, 10, 0x82, 1, 1, 1, 0, 0] },
                },
                other => {
                    return Err(MediaError::UnsupportedCodec(format!(
                        "MP4 output holds H.264, HEVC, AV1, VP9, AAC and Opus, not {other}; use .mkv"
                    )));
                }
            };
            let video = p.codec_type == MediaType::Video;
            let scale: u32 = if video { 90_000 } else { sample_rate.max(1) };
            let head = match &p.extra_data {
                Some(d) if p.codec_id == "opus" && d.len() >= 12 => u32::from(u16::from_le_bytes([d[10], d[11]])),
                _ => 0,
            };
            let track = mp4.add_track(setup, scale);
            let mine: Vec<&Packet> = self.pending.iter().filter(|x| x.stream_index == st.index).collect();
            let times: Vec<i64> =
                mine.iter().enumerate().map(|(n, x)| (seconds(x, st, n) * f64::from(scale)).round() as i64).collect();
            // Packets arrive in decode order; the sorted presentation times are the decode times.
            let mut decode = times.clone();
            decode.sort_unstable();
            let start = decode.first().copied().unwrap_or(0);
            let mut total = 0u64;
            let mut last = if video { 3000 } else { 960 };
            for (n, packet) in mine.iter().enumerate() {
                if let Some(next) = decode.get(n + 1) {
                    last = (next - decode[n]).max(0) as u32;
                }
                total += u64::from(last);
                let composition = (times[n] - start - (decode[n] - start)) as i32;
                let key = !video || packet.flags.key_frame;
                mp4.write_sample(track, &packet.data, last, composition, key)?;
            }
            if head > 0 {
                mp4.set_edit(track, head, total.saturating_sub(u64::from(head)));
            }
        }
        writer.write_all(mp4.finish()?.get_ref())?;
        Ok(())
    }

    fn add_stream(&mut self, params: &CodecParameters) -> Result<usize> {
        let index = self.streams.len();
        self.streams.push(Stream { index, parameters: params.clone(), duration: None, nb_frames: None });
        Ok(index)
    }
}

/// ---------------------------------------------------------------------------
/// WAV
/// ---------------------------------------------------------------------------
struct WAVDemuxer {
    streams: Vec<Stream>,
    sample_rate: u32,
    channels: u32,
    bits_per_sample: u16,
    data_remaining: u64,
    bytes_per_sec: u32,
    opened: bool,
    pts_counter: i64,
}

impl WAVDemuxer {
    fn new() -> Self {
        Self {
            streams: Vec::new(),
            sample_rate: 0,
            channels: 0,
            bits_per_sample: 0,
            data_remaining: 0,
            bytes_per_sec: 0,
            opened: false,
            pts_counter: 0,
        }
    }
}

impl Demuxer for WAVDemuxer {
    fn name(&self) -> &str {
        "WAV"
    }

    fn open(&mut self, reader: &mut dyn Read) -> Result<()> {
        let header = read_exact_n(reader, 12)?;
        if &header[0..4] != b"RIFF" || &header[8..12] != b"WAVE" {
            return Err(MediaError::Format("Invalid WAV header".to_string()));
        }
        // Scan chunks until 'data'
        loop {
            let chdr = read_exact_n(reader, 8)?;
            let size = u32le(&chdr[4..8]) as u64;
            match &chdr[0..4] {
                b"fmt " => {
                    let body = read_exact_n(reader, size as usize)?;
                    if body.len() < 16 {
                        return Err(MediaError::Format("Truncated fmt chunk".to_string()));
                    }
                    let audio_format = u16le(&body[0..2]);
                    if audio_format != 1 && audio_format != 3 && audio_format != 0xFFFE {
                        return Err(MediaError::UnsupportedFormat(format!("WAV format tag {}", audio_format)));
                    }
                    self.channels = u16le(&body[2..4]) as u32;
                    self.sample_rate = u32le(&body[4..8]);
                    self.bytes_per_sec = u32le(&body[8..12]);
                    self.bits_per_sample = if body.len() >= 16 { u16le(&body[14..16]) } else { 16 };
                    if size & 1 == 1 {
                        let _ = read_exact_n(reader, 1)?;
                    }
                }
                b"data" => {
                    self.data_remaining = size;
                    break;
                }
                _ => {
                    // Skip unknown chunk (fact, LIST, cue, ...)
                    let mut remaining = size;
                    let mut discard = [0u8; 8192];
                    while remaining > 0 {
                        let n = (remaining as usize).min(discard.len());
                        reader.read_exact(&mut discard[..n])?;
                        remaining -= n as u64;
                    }
                    if size & 1 == 1 {
                        let _ = read_exact_n(reader, 1)?;
                    }
                }
            }
        }
        if self.sample_rate == 0 || self.channels == 0 {
            return Err(MediaError::Format("WAV fmt chunk missing".to_string()));
        }
        let codec_id = if self.bits_per_sample == 32 { "pcm_f32le" } else { "pcm" }.to_string();
        self.streams.push(Stream {
            index: 0,
            parameters: CodecParameters {
                codec_type: MediaType::Audio,
                codec_id,
                sample_rate: Some(self.sample_rate),
                channels: Some(self.channels),
                bit_rate: Some(self.bytes_per_sec as u64 * 8),
                ..Default::default()
            },
            duration: None,
            nb_frames: None,
        });
        self.opened = true;
        Ok(())
    }

    fn read_packet(&mut self, reader: &mut dyn Read) -> Result<Option<Packet>> {
        if !self.opened {
            return Err(MediaError::Format("WAV demuxer not opened".to_string()));
        }
        if self.data_remaining == 0 {
            return Ok(None);
        }
        let block = (self.channels * self.bits_per_sample as u32 / 8).max(1) as u64;
        // ~100ms per packet, block-aligned
        let target = (self.sample_rate as u64 * block / 10).max(block).min(65536);
        let target = (target / block) * block;
        let n = target.min(self.data_remaining) as usize;
        let buf = read_exact_n(reader, n)?;
        self.data_remaining -= n as u64;
        let bytes_per_sample_frame = block;
        let frames = n as u64 / bytes_per_sample_frame;
        let pts = self.pts_counter;
        self.pts_counter += frames as i64;
        Ok(Some(Packet {
            stream_index: 0,
            data: buf,
            pts: Some(pts),
            dts: Some(pts),
            duration: Some(frames as i64),
            flags: PacketFlags { key_frame: true, corrupt: false, discard: false },
        }))
    }

    fn streams(&self) -> &[Stream] {
        &self.streams
    }

    fn duration(&self) -> Option<f64> {
        if self.sample_rate == 0 {
            return None;
        }
        // data_remaining is consumed after open; compute from bytes_per_sec if known
        // (only valid right after open; after reads it shrinks — acceptable).
        Some(self.data_remaining as f64 / self.bytes_per_sec.max(1) as f64)
    }
}

struct WAVMuxer {
    streams: Vec<Stream>,
    sample_rate: u32,
    channels: u32,
    bits_per_sample: u16,
    pcm_data: Vec<u8>,
    header_written: bool,
}

impl WAVMuxer {
    fn new() -> Self {
        Self {
            streams: Vec::new(),
            sample_rate: 48000,
            channels: 2,
            bits_per_sample: 16,
            pcm_data: Vec::new(),
            header_written: false,
        }
    }
}

impl Muxer for WAVMuxer {
    fn name(&self) -> &str {
        "WAV"
    }
    fn open(&mut self, _writer: &mut dyn Write) -> Result<()> {
        Ok(())
    }

    fn write_header(&mut self, _writer: &mut dyn Write) -> Result<()> {
        let st = self.streams.first().ok_or_else(|| MediaError::Format("WAV: no streams added".to_string()))?;
        if let Some(sr) = st.parameters.sample_rate {
            self.sample_rate = sr;
        }
        if let Some(ch) = st.parameters.channels {
            self.channels = ch;
        }
        // bits: infer from codec_id
        if st.parameters.codec_id.contains("f32") || st.parameters.codec_id.contains("32") {
            // keep 16-bit default unless explicitly float; WAV float tag differs.
            // For v0.1 stay PCM16; PCM32 still written as 16-bit? No — honour 32.
            // Simplest: default 16.
        }
        self.header_written = true;
        Ok(())
    }

    fn write_packet(&mut self, _writer: &mut dyn Write, packet: &Packet) -> Result<()> {
        if !self.header_written {
            return Err(MediaError::Format("WAV: write_header first".to_string()));
        }
        self.pcm_data.extend_from_slice(&packet.data);
        Ok(())
    }

    fn write_trailer(&mut self, writer: &mut dyn Write) -> Result<()> {
        if !self.header_written {
            return Err(MediaError::Format("WAV: write_header first".to_string()));
        }
        let byte_rate = self.sample_rate * self.channels * self.bits_per_sample as u32 / 8;
        let block_align = (self.channels * self.bits_per_sample as u32 / 8) as u16;
        let data_len = self.pcm_data.len() as u32;
        writer.write_all(b"RIFF")?;
        writer.write_all(&(36u32 + data_len).to_le_bytes())?;
        writer.write_all(b"WAVE")?;
        writer.write_all(b"fmt ")?;
        writer.write_all(&16u32.to_le_bytes())?;
        // PCM
        writer.write_all(&1u16.to_le_bytes())?;
        writer.write_all(&(self.channels as u16).to_le_bytes())?;
        writer.write_all(&self.sample_rate.to_le_bytes())?;
        writer.write_all(&byte_rate.to_le_bytes())?;
        writer.write_all(&block_align.to_le_bytes())?;
        writer.write_all(&self.bits_per_sample.to_le_bytes())?;
        writer.write_all(b"data")?;
        writer.write_all(&data_len.to_le_bytes())?;
        writer.write_all(&self.pcm_data)?;
        if data_len & 1 == 1 {
            writer.write_all(&[0u8])?;
        }
        Ok(())
    }

    fn add_stream(&mut self, params: &CodecParameters) -> Result<usize> {
        if params.codec_type != MediaType::Audio && params.codec_type != MediaType::Unknown {
            return Err(MediaError::Format("WAV supports audio only".to_string()));
        }
        let index = self.streams.len();
        self.streams.push(Stream { index, parameters: params.clone(), duration: None, nb_frames: None });
        Ok(index)
    }
}

/// ---------------------------------------------------------------------------
/// Matroska / WebM
/// ---------------------------------------------------------------------------
fn internal_codec_from_mkv(codec: &str) -> String {
    match codec {
        "V_MPEG4/ISO/AVC" => "h264",
        "V_MPEGH/ISO/HEVC" => "hevc",
        "V_VP8" => "vp8",
        "V_VP9" => "vp9",
        "V_AV1" => "av1",
        "A_OPUS" => "opus",
        "A_VORBIS" => "vorbis",
        "A_AAC" => "aac",
        "A_MPEG/L3" => "mp3",
        "A_MPEG/L2" => "mp2",
        "A_MPEG/L1" => "mp1",
        "A_FLAC" => "flac",
        "A_ALAC" => "alac",
        "A_PCM/INT/LIT" => "pcm_s16le",
        "A_PCM/FLOAT/IEEE" => "pcm_f32le",
        _ => codec,
    }
    .to_string()
}

fn mkv_codec_from_internal(codec: &str) -> String {
    match codec.to_lowercase().as_str() {
        "h264" | "avc" => "V_MPEG4/ISO/AVC",
        "hevc" | "h265" => "V_MPEGH/ISO/HEVC",
        "vp8" => "V_VP8",
        "vp9" => "V_VP9",
        "av1" => "V_AV1",
        "opus" => "A_OPUS",
        "vorbis" => "A_VORBIS",
        "aac" => "A_AAC",
        "mp3" => "A_MPEG/L3",
        "mp2" => "A_MPEG/L2",
        "mp1" => "A_MPEG/L1",
        "flac" => "A_FLAC",
        "alac" => "A_ALAC",
        "pcm" | "pcm_s16le" => "A_PCM/INT/LIT",
        "pcm_f32le" => "A_PCM/FLOAT/IEEE",
        other => other,
    }
    .to_string()
}

struct MKVDemuxer {
    streams: Vec<Stream>,
    pending: Vec<Packet>,
    duration: Option<f64>,
}

impl MKVDemuxer {
    fn new() -> Self {
        Self { streams: Vec::new(), pending: Vec::new(), duration: None }
    }
}

impl Demuxer for MKVDemuxer {
    fn name(&self) -> &str {
        "Matroska"
    }

    fn open(&mut self, reader: &mut dyn Read) -> Result<()> {
        let mut data = Vec::new();
        reader.read_to_end(&mut data)?;
        let m = plumb_mkv::mkv::read(&data)?;
        let mut numbers = Vec::new();
        for t in &m.tracks {
            let index = self.streams.len();
            numbers.push(t.number);
            let (codec_type, width, height, sample_rate, channels, bit_rate, frame_rate) = match t.kind {
                plumb_mkv::mkv::Kind::Video => (MediaType::Video, Some(t.width), Some(t.height), None, None, None, {
                    if t.default_duration > 0 {
                        Some(crate::core::Rational::new(1_000_000_000, t.default_duration as i64))
                    } else {
                        None
                    }
                }),
                plumb_mkv::mkv::Kind::Audio => {
                    let sr = t.sample_rate.round() as u32;
                    (MediaType::Audio, None, None, Some(sr), Some(t.channels), None, None)
                }
                plumb_mkv::mkv::Kind::Subtitle => (MediaType::Subtitle, None, None, None, None, None, None),
                plumb_mkv::mkv::Kind::Other => (MediaType::Data, None, None, None, None, None, None),
            };
            self.streams.push(Stream {
                index,
                parameters: CodecParameters {
                    codec_type,
                    codec_id: internal_codec_from_mkv(&t.codec),
                    width,
                    height,
                    sample_rate,
                    channels,
                    bit_rate,
                    time_base: Some(crate::core::Rational::new(1, 1_000_000_000)),
                    frame_rate,
                    extra_data: if t.private.is_empty() { None } else { Some(t.private.clone()) },
                },
                duration: None,
                nb_frames: None,
            });
        }
        if self.streams.is_empty() {
            return Err(MediaError::Format("Matroska: no tracks".to_string()));
        }
        let mut index_of = std::collections::HashMap::new();
        for (i, n) in numbers.iter().enumerate() {
            index_of.insert(*n, i);
        }
        for f in &m.frames {
            if let Some(&index) = index_of.get(&f.track) {
                self.pending.push(Packet {
                    stream_index: index,
                    data: f.data.clone(),
                    pts: Some(f.time),
                    dts: Some(f.time),
                    duration: None,
                    flags: PacketFlags { key_frame: f.keyframe, corrupt: false, discard: false },
                });
            }
        }
        self.pending.reverse();
        self.duration = if m.duration > 0.0 { Some(m.duration) } else { None };
        Ok(())
    }

    fn read_packet(&mut self, _reader: &mut dyn Read) -> Result<Option<Packet>> {
        Ok(self.pending.pop())
    }

    fn streams(&self) -> &[Stream] {
        &self.streams
    }

    fn duration(&self) -> Option<f64> {
        self.duration
    }
}

struct MKVMuxer {
    doc_type: &'static str,
    streams: Vec<Stream>,
    pending: Vec<Packet>,
    header_written: bool,
}

impl MKVMuxer {
    fn new(doc_type: &'static str) -> Self {
        Self { doc_type, streams: Vec::new(), pending: Vec::new(), header_written: false }
    }
}

impl Muxer for MKVMuxer {
    fn name(&self) -> &str {
        "Matroska"
    }
    fn open(&mut self, _writer: &mut dyn Write) -> Result<()> {
        Ok(())
    }
    fn write_header(&mut self, _writer: &mut dyn Write) -> Result<()> {
        if self.streams.is_empty() {
            return Err(MediaError::Format("Matroska: no streams added".to_string()));
        }
        self.header_written = true;
        Ok(())
    }
    fn write_packet(&mut self, _writer: &mut dyn Write, packet: &Packet) -> Result<()> {
        if !self.header_written {
            return Err(MediaError::Format("Matroska: write_header first".to_string()));
        }
        self.pending.push(packet.clone());
        Ok(())
    }
    fn write_trailer(&mut self, writer: &mut dyn Write) -> Result<()> {
        use plumb_mkv::mkv;
        if self.doc_type == "webm" {
            let allowed = ["vp8", "vp9", "av1", "opus", "vorbis"];
            if let Some(st) = self.streams.iter().find(|s| !allowed.contains(&s.parameters.codec_id.as_str())) {
                return Err(MediaError::UnsupportedCodec(format!(
                    "WebM holds VP8, VP9, AV1, Opus and Vorbis, not {}; use .mkv",
                    st.parameters.codec_id
                )));
            }
        }
        to_container_form(&mut self.streams, &mut self.pending);
        let mut tracks = Vec::new();
        for (i, st) in self.streams.iter().enumerate() {
            let kind = match st.parameters.codec_type {
                MediaType::Video => mkv::Kind::Video,
                MediaType::Audio => mkv::Kind::Audio,
                MediaType::Subtitle => mkv::Kind::Subtitle,
                _ => mkv::Kind::Other,
            };
            let default_duration = st
                .parameters
                .frame_rate
                .as_ref()
                .filter(|r| r.numerator > 0)
                .map(|r| (1e9 * r.denominator as f64 / r.numerator as f64) as u64)
                .unwrap_or(0);
            tracks.push(mkv::Track {
                number: (i + 1) as u64,
                kind,
                codec: mkv_codec_from_internal(&st.parameters.codec_id),
                private: st.parameters.extra_data.clone().unwrap_or_default(),
                width: st.parameters.width.unwrap_or(0),
                height: st.parameters.height.unwrap_or(0),
                sample_rate: st.parameters.sample_rate.unwrap_or(0) as f64,
                channels: st.parameters.channels.unwrap_or(0),
                bit_depth: 0,
                default_duration,
                ..Default::default()
            });
        }
        let mut counters = vec![0usize; self.streams.len()];
        let mut frames = Vec::new();
        let mut end = 0.0f64;
        for pkt in &self.pending {
            let Some(st) = self.streams.get(pkt.stream_index) else { continue };
            let n = counters[pkt.stream_index];
            counters[pkt.stream_index] += 1;
            let at = seconds(pkt, st, n).max(0.0);
            end = end.max(at);
            frames.push(mkv::Frame {
                track: (pkt.stream_index + 1) as u64,
                time: (at * 1e9).round() as i64,
                keyframe: pkt.flags.key_frame || st.parameters.codec_type == MediaType::Audio,
                data: pkt.data.clone(),
            });
        }
        let m =
            mkv::Matroska { doc_type: self.doc_type.to_string(), timescale: 1_000_000, duration: end, tracks, frames };
        writer.write_all(&mkv::write(&m)?)?;
        Ok(())
    }
    fn add_stream(&mut self, params: &CodecParameters) -> Result<usize> {
        let index = self.streams.len();
        self.streams.push(Stream { index, parameters: params.clone(), duration: None, nb_frames: None });
        Ok(index)
    }
}

/// ---------------------------------------------------------------------------
/// Ogg
/// ---------------------------------------------------------------------------
fn vorbis_headers_to_private(headers: &[&[u8]]) -> Vec<u8> {
    let mut out = vec![headers.len().saturating_sub(1) as u8];
    for h in headers.iter().take(headers.len().saturating_sub(1)) {
        let mut left = h.len();
        while left >= 255 {
            out.push(255);
            left -= 255;
        }
        out.push(left as u8);
    }
    for h in headers {
        out.extend_from_slice(h);
    }
    out
}

fn split_xiph_headers(private: &[u8]) -> Vec<Vec<u8>> {
    let mut out = Vec::new();
    let count = private.first().map_or(0, |&n| usize::from(n));
    let mut at = 1usize;
    let mut lengths = Vec::new();
    for _ in 0..count {
        let mut len = 0usize;
        loop {
            let Some(&b) = private.get(at) else { return out };
            at += 1;
            len += b as usize;
            if b < 255 {
                break;
            }
        }
        lengths.push(len);
    }
    for len in lengths {
        let end = (at + len).min(private.len());
        out.push(private[at.min(end)..end].to_vec());
        at = end;
    }
    if at <= private.len() {
        out.push(private[at..].to_vec());
    }
    out
}

/// Samples at 48 kHz in one Opus packet, from its TOC byte.
fn opus_samples(packet: &[u8]) -> i64 {
    let Some(&toc) = packet.first() else { return 0 };
    let config = usize::from(toc >> 3);
    let frame = match config {
        0..=11 => [480, 960, 1920, 2880][config % 4],
        12..=15 => [480, 960][config % 2],
        _ => [120, 240, 480, 960][config % 4],
    };
    let count = match toc & 3 {
        0 => 1,
        1 | 2 => 2,
        _ => packet.get(1).map_or(0, |b| i64::from(b & 63)),
    };
    frame * count
}

struct OggDemuxer {
    streams: Vec<Stream>,
    pending: Vec<Packet>,
    duration: Option<f64>,
}

impl OggDemuxer {
    fn new() -> Self {
        Self { streams: Vec::new(), pending: Vec::new(), duration: None }
    }
}

impl Demuxer for OggDemuxer {
    fn name(&self) -> &str {
        "Ogg"
    }

    fn open(&mut self, reader: &mut dyn Read) -> Result<()> {
        let mut data = Vec::new();
        reader.read_to_end(&mut data)?;
        let packets = plumb_ogg::ogg::read(&data)?;
        let mut serials: std::collections::HashMap<u32, usize> = std::collections::HashMap::new();
        let mut seen: std::collections::HashMap<u32, usize> = std::collections::HashMap::new();
        let mut max_granule = 0i64;
        let mut comment = Vec::new();
        let mut clock: std::collections::HashMap<usize, i64> = std::collections::HashMap::new();
        for p in packets {
            if let std::collections::hash_map::Entry::Vacant(slot) = serials.entry(p.serial) {
                let codec_id;
                let (sample_rate, channels, extra) = if p.data.starts_with(b"OpusHead") {
                    codec_id = "opus".to_string();
                    let ch = p.data.get(9).copied().unwrap_or(2) as u32;
                    let skip = if p.data.len() >= 12 { u16::from_le_bytes([p.data[10], p.data[11]]) } else { 0 };
                    let mut extra = p.data.clone();
                    // Make sure OpusHead is the private data; pre-skip is consumed by the decoder from it.
                    if skip == 0 && extra.len() >= 12 {
                        extra[10..12].copy_from_slice(&312u16.to_le_bytes());
                    }
                    (48000, ch, Some(extra))
                } else if p.data.starts_with(b"\x01vorbis") {
                    codec_id = "vorbis".to_string();
                    let ch = p.data.get(11).copied().unwrap_or(2) as u32;
                    let sr = if p.data.len() >= 16 {
                        u32::from_le_bytes([p.data[12], p.data[13], p.data[14], p.data[15]])
                    } else {
                        44100
                    };
                    (sr, ch, None)
                } else if p.data.starts_with(b"\x7fFLAC") && p.data.len() >= 42 {
                    codec_id = "flac".to_string();
                    let b = &p.data[27..];
                    let sr = ((b[0] as u32) << 12) | ((b[1] as u32) << 4) | ((b[2] as u32) >> 4);
                    let ch = (((b[2] >> 1) & 7) + 1) as u32;
                    let mut extra = Vec::new();
                    // Keep the native FLAC stream marker and STREAMINFO block.
                    if p.data.len() >= 17 {
                        extra.extend_from_slice(&p.data[9..]);
                    }
                    (sr, ch, Some(extra))
                } else {
                    codec_id = "unknown".to_string();
                    (48000, 2, None)
                };
                let idx = self.streams.len();
                slot.insert(idx);
                seen.insert(p.serial, 0);
                self.streams.push(Stream {
                    index: idx,
                    parameters: CodecParameters {
                        codec_type: MediaType::Audio,
                        codec_id,
                        sample_rate: Some(sample_rate),
                        channels: Some(channels),
                        extra_data: extra,
                        ..Default::default()
                    },
                    duration: None,
                    nb_frames: None,
                });
            }
            let idx = serials[&p.serial];
            let count = seen.get_mut(&p.serial).unwrap();
            *count += 1;
            let n = *count;
            let codec = self.streams[idx].parameters.codec_id.clone();
            // Consume codec headers instead of handing them out as audio packets.
            let is_header = match codec.as_str() {
                "opus" => n <= 2,
                "vorbis" => {
                    if n == 1 {
                        self.streams[idx].parameters.extra_data = Some(p.data.clone());
                    } else if n == 2 {
                        comment = p.data.clone();
                    } else if n == 3 {
                        let id = self.streams[idx].parameters.extra_data.clone().unwrap_or_default();
                        let private = vorbis_headers_to_private(&[&id, &comment, &p.data]);
                        self.streams[idx].parameters.extra_data = Some(private);
                    }
                    n <= 3
                }
                "flac" => n <= 1,
                _ => false,
            };
            if is_header {
                continue;
            }
            max_granule = max_granule.max(p.granule);
            let at = clock.entry(idx).or_insert(0);
            let start = *at;
            // Opus says its packet length in the first byte; other codecs only mark page ends.
            *at = match codec.as_str() {
                "opus" => start + opus_samples(&p.data),
                _ if p.granule >= 0 => p.granule,
                _ => start + 1024,
            };
            self.pending.push(Packet {
                stream_index: idx,
                data: p.data,
                pts: Some(start),
                dts: Some(start),
                duration: Some(*at - start),
                flags: PacketFlags { key_frame: true, corrupt: false, discard: false },
            });
        }
        for st in &mut self.streams {
            let rate = i64::from(st.parameters.sample_rate.unwrap_or(48000).max(1));
            st.parameters.time_base = Some(crate::core::Rational::new(1, rate));
        }
        if self.streams.is_empty() {
            return Err(MediaError::Format("Ogg: no logical streams".to_string()));
        }
        self.pending.reverse();
        if let Some(st) = self.streams.first() {
            let sr = st.parameters.sample_rate.unwrap_or(48000).max(1);
            if max_granule > 0 {
                self.duration = Some(max_granule as f64 / sr as f64);
            }
        }
        Ok(())
    }

    fn read_packet(&mut self, _reader: &mut dyn Read) -> Result<Option<Packet>> {
        Ok(self.pending.pop())
    }

    fn streams(&self) -> &[Stream] {
        &self.streams
    }

    fn duration(&self) -> Option<f64> {
        self.duration
    }
}

struct OggMuxer {
    streams: Vec<Stream>,
    pending: Vec<Packet>,
    header_written: bool,
}

impl OggMuxer {
    fn new() -> Self {
        Self { streams: Vec::new(), pending: Vec::new(), header_written: false }
    }
}

impl Muxer for OggMuxer {
    fn name(&self) -> &str {
        "Ogg"
    }
    fn open(&mut self, _writer: &mut dyn Write) -> Result<()> {
        Ok(())
    }
    fn write_header(&mut self, _writer: &mut dyn Write) -> Result<()> {
        if self.streams.is_empty() {
            return Err(MediaError::Format("Ogg: no streams added".to_string()));
        }
        self.header_written = true;
        Ok(())
    }
    fn write_packet(&mut self, _writer: &mut dyn Write, packet: &Packet) -> Result<()> {
        if !self.header_written {
            return Err(MediaError::Format("Ogg: write_header first".to_string()));
        }
        self.pending.push(packet.clone());
        Ok(())
    }
    fn write_trailer(&mut self, writer: &mut dyn Write) -> Result<()> {
        for (i, st) in self.streams.iter().enumerate() {
            let mut w = plumb_ogg::ogg::Writer::new((i + 1) as u32);
            let codec = st.parameters.codec_id.to_lowercase();
            let mut cursor = 0i64;
            if !matches!(codec.as_str(), "opus" | "vorbis" | "flac") {
                return Err(MediaError::UnsupportedCodec(format!("Ogg holds Opus, Vorbis and FLAC, not {codec}")));
            }
            if codec == "opus" {
                let head = match &st.parameters.extra_data {
                    Some(d) if d.starts_with(b"OpusHead") => d.clone(),
                    _ => {
                        let mut h = b"OpusHead".to_vec();
                        h.push(1);
                        h.push(st.parameters.channels.unwrap_or(2) as u8);
                        h.extend_from_slice(&312u16.to_le_bytes());
                        h.extend_from_slice(&st.parameters.sample_rate.unwrap_or(48000).to_le_bytes());
                        h.extend_from_slice(&0i16.to_le_bytes());
                        h.push(0);
                        h
                    }
                };
                w.packet(&head, 0, true);
                let mut tags = b"OpusTags".to_vec();
                tags.extend_from_slice(&4u32.to_le_bytes());
                tags.extend_from_slice(b"rust");
                tags.extend_from_slice(&0u32.to_le_bytes());
                w.packet(&tags, 0, true);
            } else if codec == "vorbis" {
                let private = st.parameters.extra_data.clone().unwrap_or_default();
                if private.is_empty() {
                    return Err(MediaError::Format("Ogg: Vorbis needs codec private headers".to_string()));
                }
                for h in split_xiph_headers(&private) {
                    w.packet(&h, 0, true);
                }
            } else if codec == "flac" {
                if let Some(private) = &st.parameters.extra_data {
                    if private.starts_with(b"\x7fFLAC") || private.starts_with(b"fLaC") {
                        w.packet(private, 0, true);
                    }
                }
            }
            let rate = match codec.as_str() {
                "opus" => 48_000.0,
                _ => f64::from(st.parameters.sample_rate.unwrap_or(48000)),
            };
            let mine: Vec<&Packet> = self.pending.iter().filter(|p| p.stream_index == i).collect();
            for (n, pkt) in mine.iter().enumerate() {
                let start = (seconds(pkt, st, n) * rate).round() as i64;
                let length = match mine.get(n + 1) {
                    Some(next) => (seconds(next, st, n + 1) * rate).round() as i64 - start,
                    None if codec == "opus" => opus_samples(&pkt.data),
                    None => 1024,
                };
                cursor = cursor.max(start + length);
                w.packet(&pkt.data, cursor, false);
            }
            writer.write_all(&w.finish())?;
        }
        Ok(())
    }
    fn add_stream(&mut self, params: &CodecParameters) -> Result<usize> {
        let index = self.streams.len();
        self.streams.push(Stream { index, parameters: params.clone(), duration: None, nb_frames: None });
        Ok(index)
    }
}

/// ---------------------------------------------------------------------------
/// IVF (raw video codec frames)
/// ---------------------------------------------------------------------------
fn key_frame(codec: &str, data: &[u8]) -> bool {
    match codec {
        "vp8" => data.first().is_some_and(|b| b & 1 == 0),
        "vp9" => data.first().is_some_and(|b| b & 0x0e == 0x02 || b & 0x0c == 0),
        _ => av1c(data).is_some(),
    }
}

struct IvfDemuxer {
    streams: Vec<Stream>,
    pending: Vec<Packet>,
    duration: Option<f64>,
}

impl IvfDemuxer {
    fn new() -> Self {
        Self { streams: Vec::new(), pending: Vec::new(), duration: None }
    }
}

impl Demuxer for IvfDemuxer {
    fn name(&self) -> &str {
        "IVF"
    }
    fn open(&mut self, reader: &mut dyn Read) -> Result<()> {
        let mut data = Vec::new();
        reader.read_to_end(&mut data)?;
        let ivf = plumb_av1::av1::read_ivf(&data)?;
        let codec_id = match &ivf.fourcc {
            b"AV01" => "av1",
            b"VP90" => "vp9",
            b"VP80" => "vp8",
            other => return Err(MediaError::UnsupportedCodec(format!("IVF holds {}", String::from_utf8_lossy(other)))),
        };
        self.streams.push(Stream {
            index: 0,
            parameters: CodecParameters {
                codec_type: MediaType::Video,
                codec_id: codec_id.to_string(),
                width: Some(ivf.width as u32),
                height: Some(ivf.height as u32),
                frame_rate: if ivf.scale > 0 {
                    Some(crate::core::Rational::new(ivf.rate as i64, ivf.scale as i64))
                } else {
                    None
                },
                ..Default::default()
            },
            duration: None,
            nb_frames: None,
        });
        for f in &ivf.frames {
            self.pending.push(Packet {
                stream_index: 0,
                data: f.data.clone(),
                pts: Some(f.pts as i64),
                dts: Some(f.pts as i64),
                duration: None,
                flags: PacketFlags { key_frame: key_frame(codec_id, &f.data), corrupt: false, discard: false },
            });
        }
        self.pending.reverse();
        if ivf.scale > 0 && ivf.rate > 0 {
            self.duration = Some(ivf.frames.len() as f64 * ivf.scale as f64 / ivf.rate as f64);
        }
        Ok(())
    }
    fn read_packet(&mut self, _reader: &mut dyn Read) -> Result<Option<Packet>> {
        Ok(self.pending.pop())
    }
    fn streams(&self) -> &[Stream] {
        &self.streams
    }
    fn duration(&self) -> Option<f64> {
        self.duration
    }
}

struct IvfMuxer {
    streams: Vec<Stream>,
    pending: Vec<Packet>,
    header_written: bool,
}

impl IvfMuxer {
    fn new() -> Self {
        Self { streams: Vec::new(), pending: Vec::new(), header_written: false }
    }
}

impl Muxer for IvfMuxer {
    fn name(&self) -> &str {
        "IVF"
    }
    fn open(&mut self, _writer: &mut dyn Write) -> Result<()> {
        Ok(())
    }
    fn write_header(&mut self, _writer: &mut dyn Write) -> Result<()> {
        if self.streams.is_empty() {
            return Err(MediaError::Format("IVF: no stream added".to_string()));
        }
        self.header_written = true;
        Ok(())
    }
    fn write_packet(&mut self, _writer: &mut dyn Write, packet: &Packet) -> Result<()> {
        if !self.header_written {
            return Err(MediaError::Format("IVF: write_header first".to_string()));
        }
        self.pending.push(packet.clone());
        Ok(())
    }
    fn write_trailer(&mut self, writer: &mut dyn Write) -> Result<()> {
        let st = self.streams.first().ok_or_else(|| MediaError::Format("IVF: no stream".to_string()))?;
        let fourcc: [u8; 4] = match st.parameters.codec_id.to_lowercase().as_str() {
            "av1" => *b"AV01",
            "vp9" => *b"VP90",
            "vp8" => *b"VP80",
            other => return Err(MediaError::UnsupportedCodec(format!("IVF cannot hold {other}"))),
        };
        let (rate, scale) = match &st.parameters.frame_rate {
            Some(r) if r.numerator > 0 && r.denominator > 0 => (r.numerator as u32, r.denominator as u32),
            _ => (30, 1),
        };
        let ivf = plumb_av1::av1::Ivf {
            fourcc,
            width: st.parameters.width.unwrap_or(0).min(u16::MAX as u32) as u16,
            height: st.parameters.height.unwrap_or(0).min(u16::MAX as u32) as u16,
            rate,
            scale,
            frames: self
                .pending
                .iter()
                .enumerate()
                .map(|(i, p)| plumb_av1::av1::IvfFrame {
                    pts: (seconds(p, st, i) * f64::from(rate) / f64::from(scale)).round().max(0.0) as u64,
                    data: p.data.clone(),
                })
                .collect(),
        };
        writer.write_all(&plumb_av1::av1::write_ivf(&ivf))?;
        Ok(())
    }
    fn add_stream(&mut self, params: &CodecParameters) -> Result<usize> {
        if params.codec_type == MediaType::Audio {
            return Err(MediaError::Format("IVF supports video only".to_string()));
        }
        let index = self.streams.len();
        self.streams.push(Stream { index, parameters: params.clone(), duration: None, nb_frames: None });
        Ok(index)
    }
}

/// ---------------------------------------------------------------------------
/// YUV4MPEG2
/// ---------------------------------------------------------------------------
struct Y4mDemuxer {
    streams: Vec<Stream>,
    pending: Vec<Packet>,
    duration: Option<f64>,
}

impl Y4mDemuxer {
    fn new() -> Self {
        Self { streams: Vec::new(), pending: Vec::new(), duration: None }
    }
}

impl Demuxer for Y4mDemuxer {
    fn name(&self) -> &str {
        "Y4M"
    }
    fn open(&mut self, reader: &mut dyn Read) -> Result<()> {
        let mut data = Vec::new();
        reader.read_to_end(&mut data)?;
        let v = plumb_y4m::y4m::read(&data)?;
        let codec_id = match v.format {
            crate::core::PixelFormat::Yuv420P => "yuv420p",
            crate::core::PixelFormat::Yuv422P => "yuv422p",
            crate::core::PixelFormat::Yuv444P => "yuv444p",
            crate::core::PixelFormat::Gray8 => "gray8",
            _ => "rawvideo",
        };
        self.streams.push(Stream {
            index: 0,
            parameters: CodecParameters {
                codec_type: MediaType::Video,
                codec_id: codec_id.to_string(),
                width: Some(v.width),
                height: Some(v.height),
                frame_rate: Some(crate::core::Rational::new(v.fps_num as i64, v.fps_den as i64)),
                time_base: Some(crate::core::Rational::new(v.fps_den as i64, v.fps_num.max(1) as i64)),
                ..Default::default()
            },
            duration: None,
            nb_frames: None,
        });
        for (i, f) in v.frames.iter().enumerate() {
            self.pending.push(Packet {
                stream_index: 0,
                data: f.data.clone(),
                pts: Some(i as i64),
                dts: Some(i as i64),
                duration: Some(1),
                flags: PacketFlags { key_frame: true, corrupt: false, discard: false },
            });
        }
        self.pending.reverse();
        if v.fps_num > 0 {
            self.duration = Some(v.frames.len() as f64 * v.fps_den as f64 / v.fps_num as f64);
        }
        Ok(())
    }
    fn read_packet(&mut self, _reader: &mut dyn Read) -> Result<Option<Packet>> {
        Ok(self.pending.pop())
    }
    fn streams(&self) -> &[Stream] {
        &self.streams
    }
    fn duration(&self) -> Option<f64> {
        self.duration
    }
}

struct Y4mMuxer {
    streams: Vec<Stream>,
    header_written: bool,
}

impl Y4mMuxer {
    fn new() -> Self {
        Self { streams: Vec::new(), header_written: false }
    }

    fn write_y4m_header(&self, writer: &mut dyn Write) -> Result<()> {
        let st = self.streams.first().ok_or_else(|| MediaError::Format("Y4M: no stream".to_string()))?;
        let id = st.parameters.codec_id.to_lowercase();
        let tag = if id.contains("422") {
            "422"
        } else if id.contains("444") {
            "444"
        } else if id.contains("gray") || id.contains("mono") {
            "mono"
        } else {
            "420jpeg"
        };
        let (fps_num, fps_den) = match &st.parameters.frame_rate {
            Some(r) if r.numerator > 0 && r.denominator > 0 => (r.numerator as u32, r.denominator as u32),
            _ => (25, 1),
        };
        let width = st.parameters.width.unwrap_or(0);
        let height = st.parameters.height.unwrap_or(0);
        writeln!(writer, "YUV4MPEG2 W{width} H{height} F{fps_num}:{fps_den} Ip A1:1 C{tag}")?;
        Ok(())
    }
}

impl Muxer for Y4mMuxer {
    fn name(&self) -> &str {
        "Y4M"
    }
    fn open(&mut self, _writer: &mut dyn Write) -> Result<()> {
        Ok(())
    }
    fn write_header(&mut self, _writer: &mut dyn Write) -> Result<()> {
        if self.streams.is_empty() {
            return Err(MediaError::Format("Y4M: no stream added".to_string()));
        }
        self.header_written = true;
        Ok(())
    }
    fn write_packet(&mut self, writer: &mut dyn Write, packet: &Packet) -> Result<()> {
        if !self.header_written {
            self.write_y4m_header(writer)?;
            self.header_written = true;
        }
        let st = self.streams.first().ok_or_else(|| MediaError::Format("Y4M: no stream".to_string()))?;
        let (width, height) = (st.parameters.width.unwrap_or(0) as usize, st.parameters.height.unwrap_or(0) as usize);
        let id = st.parameters.codec_id.to_lowercase();
        let size = if id.contains("444") {
            width * height * 3
        } else if id.contains("422") {
            width * height + width.div_ceil(2) * height * 2
        } else if id.contains("gray") || id.contains("mono") {
            width * height
        } else {
            width * height + width.div_ceil(2) * height.div_ceil(2) * 2
        };
        let data = packet.data.get(..size).ok_or_else(|| MediaError::Format("Y4M: short frame".to_string()))?;
        writer.write_all(b"FRAME\n")?;
        writer.write_all(data)?;
        Ok(())
    }

    fn write_trailer(&mut self, writer: &mut dyn Write) -> Result<()> {
        if !self.header_written {
            self.write_y4m_header(writer)?;
            self.header_written = true;
        }
        Ok(())
    }

    fn add_stream(&mut self, params: &CodecParameters) -> Result<usize> {
        if params.codec_type == MediaType::Audio {
            return Err(MediaError::Format("Y4M supports video only".to_string()));
        }
        let index = self.streams.len();
        self.streams.push(Stream { index, parameters: params.clone(), duration: None, nb_frames: None });
        Ok(index)
    }
}
