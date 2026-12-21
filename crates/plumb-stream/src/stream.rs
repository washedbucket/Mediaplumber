//! Streaming playback: a demuxer that reads its source on demand and hands out one packet at a time, and video and
//! audio decoders that take one packet at a time. A player (the webview's media pipeline) drives them; the whole-file
//! helpers in `videodec` and `audiodec` stay for tools that want everything at once.

use crate::core::{MediaError, PixelFormat, Result, VideoFrame};
use crate::{av1, h264dec, hevc, hw, mkv, mp4, opus, videodec};
use std::cmp::Reverse;
use std::collections::{BinaryHeap, VecDeque};
use std::io::{Cursor, Read, Seek, SeekFrom};
use symphonia::core::audio::{Channels, Position};
use symphonia::core::codecs::audio::well_known::*;
use symphonia::core::codecs::audio::{AudioCodecParameters, AudioDecoder, AudioDecoderOptions};
use symphonia::core::errors::Error as SymError;
use symphonia::core::formats::probe::Hint;
use symphonia::core::formats::{FormatOptions, FormatReader, SeekMode, SeekTo};
use symphonia::core::io::{MediaSource, MediaSourceStream};
use symphonia::core::meta::MetadataOptions;
use symphonia::core::units::Time;

fn err(s: impl std::fmt::Display) -> MediaError {
    MediaError::Codec(s.to_string())
}

fn unsupported(s: impl std::fmt::Display) -> MediaError {
    MediaError::UnsupportedCodec(s.to_string())
}

/// Codecs the stream types know. The numbers are shared with the webview's C ABI.
#[repr(u32)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StreamCodec {
    H264 = 1,
    Hevc = 2,
    Vp8 = 3,
    Vp9 = 4,
    Av1 = 5,
    Aac = 100,
    Mp3 = 101,
    Opus = 102,
    Vorbis = 103,
    Flac = 104,
    Alac = 105,
    // Little-endian signed integer PCM; `bits` says the width (8 means unsigned).
    PcmInt = 106,
    // Little-endian 32-bit float PCM.
    PcmFloat = 107,
}

impl StreamCodec {
    pub fn from_u32(v: u32) -> Option<Self> {
        use StreamCodec::*;
        Some(match v {
            1 => H264,
            2 => Hevc,
            3 => Vp8,
            4 => Vp9,
            5 => Av1,
            100 => Aac,
            101 => Mp3,
            102 => Opus,
            103 => Vorbis,
            104 => Flac,
            105 => Alac,
            106 => PcmInt,
            107 => PcmFloat,
            _ => return None,
        })
    }

    pub fn is_video(self) -> bool {
        (self as u32) < 100
    }
}

#[allow(clippy::len_without_is_empty)]
/// A source the demuxer reads from: a file, or the player's data source behind a blocking adapter.
pub trait StreamSource: Read + Seek + Send + Sync {
    /// Total length, if known.
    fn len(&self) -> Option<u64>;
}

impl<T: AsRef<[u8]> + Send + Sync> StreamSource for Cursor<T> {
    fn len(&self) -> Option<u64> {
        Some(self.get_ref().as_ref().len() as u64)
    }
}

/// Lets symphonia read a boxed `StreamSource`.
struct SymSource(Box<dyn StreamSource>);

impl Read for SymSource {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        self.0.read(buf)
    }
}

impl Seek for SymSource {
    fn seek(&mut self, pos: SeekFrom) -> std::io::Result<u64> {
        self.0.seek(pos)
    }
}

impl MediaSource for SymSource {
    fn is_seekable(&self) -> bool {
        true
    }
    fn byte_len(&self) -> Option<u64> {
        self.0.len()
    }
}

#[derive(Debug, Clone)]
pub struct StreamTrack {
    /// Unique within the demuxer.
    pub id: u32,
    pub codec: StreamCodec,
    pub width: u32,
    pub height: u32,
    pub sample_rate: u32,
    pub channels: u32,
    pub bits: u32,
    /// avcC / hvcC for length-prefixed H.264 and HEVC, AudioSpecificConfig for AAC, OpusHead for Opus, Xiph-laced
    /// headers for Vorbis, the 34-byte STREAMINFO for FLAC, the magic cookie for ALAC; empty otherwise.
    pub extra: Vec<u8>,
    /// Encoder delay in samples at the decoded rate (Opus pre-skip).
    pub codec_delay: u32,
    pub language: String,
}

#[derive(Debug, Clone)]
pub struct StreamPacket {
    pub track: u32,
    pub pts_us: i64,
    pub dts_us: i64,
    /// Negative when the container does not say.
    pub duration_us: i64,
    pub key: bool,
    pub data: Vec<u8>,
}

fn us(seconds: f64) -> i64 {
    (seconds * 1e6).round() as i64
}

/// OpusHead from an MP4 `dOps` payload (big-endian fields) or as it is when it already is one.
fn opus_head(extra: &[u8], channels: u32) -> Vec<u8> {
    if extra.starts_with(b"OpusHead") {
        return extra.to_vec();
    }
    if extra.len() >= 11 {
        let mut h = b"OpusHead".to_vec();
        h.push(1);
        h.push(extra[1]);
        h.extend_from_slice(&u16::from_be_bytes([extra[2], extra[3]]).to_le_bytes());
        h.extend_from_slice(&u32::from_be_bytes([extra[4], extra[5], extra[6], extra[7]]).to_le_bytes());
        h.extend_from_slice(&i16::from_be_bytes([extra[8], extra[9]]).to_le_bytes());
        h.push(extra[10]);
        h.extend_from_slice(extra.get(11..).unwrap_or_default());
        return h;
    }
    opus::Head {
        channels: channels.clamp(1, 2) as u8,
        pre_skip: 0,
        input_rate: 48_000,
        gain: 0,
        family: 0,
        streams: 1,
        coupled: (channels.clamp(1, 2) - 1) as u8,
        mapping: (0..channels.clamp(1, 2) as u8).collect(),
    }
    .bytes()
}

fn opus_pre_skip(head: &[u8]) -> u32 {
    head.get(10..12).map_or(0, |b| u16::from_le_bytes([b[0], b[1]]) as u32)
}

/// The STREAMINFO body from metadata blocks that may start with "fLaC" and carry 4-byte block headers.
fn flac_streaminfo(extra: &[u8]) -> Vec<u8> {
    let blocks = extra.strip_prefix(b"fLaC").unwrap_or(extra);
    if blocks.len() >= 38 && blocks[0] & 0x7f == 0 {
        return blocks[4..38].to_vec();
    }
    blocks.to_vec()
}

enum Inner {
    /// MP4 read on demand: samples of every track merged in decode-time order.
    Mp4 { source: Box<dyn StreamSource>, movie: mp4::Movie, order: Vec<(usize, usize)>, next: usize },
    /// Containers read whole (Matroska / WebM): packets in file order.
    Frames { packets: Vec<StreamPacket>, video: Option<u32>, next: usize },
    /// Audio-only containers symphonia reads (MP3, FLAC, WAV, Ogg, ADTS, CAF).
    Sym { reader: Box<dyn FormatReader>, time_bases: Vec<(u32, Option<symphonia::core::units::TimeBase>)> },
}

/// Pulls packets out of a container one at a time.
pub struct StreamDemuxer {
    inner: Inner,
    tracks: Vec<StreamTrack>,
    duration_us: i64,
}

impl StreamDemuxer {
    pub fn open(mut source: Box<dyn StreamSource>) -> Result<Self> {
        let mut head = [0u8; 12];
        let n = read_up_to(&mut *source, &mut head)?;
        source.seek(SeekFrom::Start(0)).map_err(MediaError::Io)?;
        let head = &head[..n];
        if n >= 8 && &head[4..8] == b"ftyp" {
            return Self::open_mp4(source);
        }
        if head.starts_with(&[0x1a, 0x45, 0xdf, 0xa3]) {
            // Current limit: Matroska is read whole into memory; stream it cluster by cluster if long files need it.
            let mut data = Vec::new();
            source.read_to_end(&mut data).map_err(MediaError::Io)?;
            return Self::open_mkv(&data);
        }
        Self::open_sym(source)
    }

    fn open_mp4(mut source: Box<dyn StreamSource>) -> Result<Self> {
        let movie = mp4::read(&mut source)?;
        let mut tracks = Vec::new();
        let mut used = Vec::new();
        for (i, t) in movie.tracks.iter().enumerate() {
            let codec = match (t.kind, t.format.as_str()) {
                (mp4::TrackKind::Video, "avc1" | "avc3") => StreamCodec::H264,
                (mp4::TrackKind::Video, "hvc1" | "hev1") => StreamCodec::Hevc,
                (mp4::TrackKind::Video, "vp08") => StreamCodec::Vp8,
                (mp4::TrackKind::Video, "vp09") => StreamCodec::Vp9,
                (mp4::TrackKind::Video, "av01") => StreamCodec::Av1,
                (mp4::TrackKind::Audio, "mp4a") if t.codec == "mp3" => StreamCodec::Mp3,
                (mp4::TrackKind::Audio, "mp4a") if t.codec.starts_with("mp4a.40") => StreamCodec::Aac,
                (mp4::TrackKind::Audio, "Opus") => StreamCodec::Opus,
                (mp4::TrackKind::Audio, "fLaC") => StreamCodec::Flac,
                (mp4::TrackKind::Audio, "alac") => StreamCodec::Alac,
                _ => continue,
            };
            let mut extra = match codec {
                StreamCodec::H264 | StreamCodec::Hevc | StreamCodec::Aac | StreamCodec::Alac => t.description.clone(),
                StreamCodec::Flac => flac_streaminfo(&t.description),
                StreamCodec::Opus => opus_head(&t.description, t.channels),
                _ => Vec::new(),
            };
            if codec == StreamCodec::Opus && extra.is_empty() {
                extra = opus_head(&[], t.channels);
            }
            let codec_delay = if codec == StreamCodec::Opus { opus_pre_skip(&extra) } else { 0 };
            tracks.push(StreamTrack {
                id: t.id,
                codec,
                width: t.width,
                height: t.height,
                sample_rate: t.sample_rate,
                channels: t.channels,
                bits: 16,
                extra,
                codec_delay,
                language: t.language.clone(),
            });
            used.push(i);
        }
        if tracks.is_empty() {
            return Err(unsupported("no playable track in this MP4 file"));
        }
        let mut order: Vec<(usize, usize)> =
            used.iter().flat_map(|&t| (0..movie.tracks[t].samples.len()).map(move |s| (t, s))).collect();
        let dts = |&(t, s): &(usize, usize)| movie.tracks[t].seconds(movie.tracks[t].samples[s].dts);
        order.sort_by(|a, b| dts(a).total_cmp(&dts(b)));
        let duration_us = us(movie.duration_seconds());
        Ok(Self { inner: Inner::Mp4 { source, movie, order, next: 0 }, tracks, duration_us })
    }

    fn open_mkv(data: &[u8]) -> Result<Self> {
        let m = mkv::read(data)?;
        let mut tracks = Vec::new();
        for t in &m.tracks {
            let codec = match t.codec.as_str() {
                "V_MPEG4/ISO/AVC" => StreamCodec::H264,
                "V_MPEGH/ISO/HEVC" => StreamCodec::Hevc,
                "V_VP8" => StreamCodec::Vp8,
                "V_VP9" => StreamCodec::Vp9,
                "V_AV1" => StreamCodec::Av1,
                "A_AAC" => StreamCodec::Aac,
                "A_MPEG/L3" => StreamCodec::Mp3,
                "A_OPUS" => StreamCodec::Opus,
                "A_VORBIS" => StreamCodec::Vorbis,
                "A_FLAC" => StreamCodec::Flac,
                "A_PCM/INT/LIT" => StreamCodec::PcmInt,
                "A_PCM/FLOAT/IEEE" if t.bit_depth == 32 => StreamCodec::PcmFloat,
                _ => continue,
            };
            let extra = match codec {
                StreamCodec::H264 | StreamCodec::Hevc | StreamCodec::Aac | StreamCodec::Vorbis => t.private.clone(),
                StreamCodec::Opus => opus_head(&t.private, t.channels),
                StreamCodec::Flac => flac_streaminfo(&t.private),
                _ => Vec::new(),
            };
            let codec_delay = if codec == StreamCodec::Opus { opus_pre_skip(&extra) } else { 0 };
            tracks.push(StreamTrack {
                id: t.number as u32,
                codec,
                width: t.width,
                height: t.height,
                sample_rate: t.sample_rate as u32,
                channels: t.channels,
                bits: if t.bit_depth > 0 { t.bit_depth } else { 16 },
                extra,
                codec_delay,
                language: t.language.clone(),
            });
        }
        if tracks.is_empty() {
            return Err(unsupported("no playable track in this Matroska file"));
        }
        let video = tracks.iter().find(|t| t.codec.is_video()).map(|t| t.id);
        let packets = m
            .frames
            .into_iter()
            .filter(|f| !f.data.is_empty() && tracks.iter().any(|t| t.id as u64 == f.track))
            .map(|f| {
                let t = f.time / 1000;
                StreamPacket {
                    track: f.track as u32,
                    pts_us: t,
                    dts_us: t,
                    duration_us: -1,
                    key: f.keyframe,
                    data: f.data,
                }
            })
            .collect();
        Ok(Self { inner: Inner::Frames { packets, video, next: 0 }, tracks, duration_us: us(m.duration) })
    }

    fn open_sym(source: Box<dyn StreamSource>) -> Result<Self> {
        let mss = MediaSourceStream::new(Box::new(SymSource(source)), Default::default());
        let reader = symphonia::default::get_probe()
            .probe(&Hint::new(), mss, FormatOptions::default(), MetadataOptions::default())
            .map_err(|e| MediaError::UnsupportedFormat(e.to_string()))?;
        let mut tracks = Vec::new();
        let mut time_bases = Vec::new();
        let mut duration_us = 0;
        for t in reader.tracks() {
            let Some(p) = t.codec_params.as_ref().and_then(|p| p.audio()) else { continue };
            let (codec, bits) = match p.codec {
                CODEC_ID_AAC => (StreamCodec::Aac, 16),
                CODEC_ID_MP3 => (StreamCodec::Mp3, 16),
                CODEC_ID_OPUS => (StreamCodec::Opus, 16),
                CODEC_ID_VORBIS => (StreamCodec::Vorbis, 16),
                CODEC_ID_FLAC => (StreamCodec::Flac, 16),
                CODEC_ID_ALAC => (StreamCodec::Alac, 16),
                CODEC_ID_PCM_U8 => (StreamCodec::PcmInt, 8),
                CODEC_ID_PCM_S16LE => (StreamCodec::PcmInt, 16),
                CODEC_ID_PCM_S24LE => (StreamCodec::PcmInt, 24),
                CODEC_ID_PCM_S32LE => (StreamCodec::PcmInt, 32),
                CODEC_ID_PCM_F32LE => (StreamCodec::PcmFloat, 32),
                _ => continue,
            };
            let channels = p.channels.as_ref().map_or(0, |c| c.count() as u32);
            let raw = p.extra_data.as_deref().unwrap_or_default();
            let extra = match codec {
                StreamCodec::Opus => opus_head(raw, channels),
                StreamCodec::Flac => flac_streaminfo(raw),
                _ => raw.to_vec(),
            };
            let codec_delay = if codec == StreamCodec::Opus { opus_pre_skip(&extra) } else { 0 };
            if let (Some(tb), Some(d)) = (t.time_base, t.num_frames) {
                duration_us = duration_us.max(us(tb.calc_time(d)));
            }
            tracks.push(StreamTrack {
                id: t.id,
                codec,
                width: 0,
                height: 0,
                sample_rate: p.sample_rate.unwrap_or(0),
                channels,
                bits: p.bits_per_sample.unwrap_or(bits),
                extra,
                codec_delay,
                language: t.language.clone().unwrap_or_default(),
            });
            time_bases.push((t.id, t.time_base));
        }
        if tracks.is_empty() {
            return Err(unsupported("no playable audio track"));
        }
        Ok(Self { inner: Inner::Sym { reader, time_bases }, tracks, duration_us })
    }

    pub fn tracks(&self) -> &[StreamTrack] {
        &self.tracks
    }

    /// Zero when unknown.
    pub fn duration_us(&self) -> i64 {
        self.duration_us
    }

    /// The next packet, or `None` at the end.
    pub fn read(&mut self) -> Result<Option<StreamPacket>> {
        match &mut self.inner {
            Inner::Mp4 { source, movie, order, next } => {
                let Some(&(t, s)) = order.get(*next) else { return Ok(None) };
                *next += 1;
                let track = &movie.tracks[t];
                let sample = track.samples[s];
                let data = mp4::sample_bytes(source, &sample)?;
                Ok(Some(StreamPacket {
                    track: track.id,
                    pts_us: us(track.seconds(sample.pts)),
                    dts_us: us(track.seconds(sample.dts)),
                    duration_us: us(track.seconds(sample.duration as i64)),
                    key: sample.key,
                    data,
                }))
            }
            Inner::Frames { packets, next, .. } => {
                let p = packets.get(*next).cloned();
                *next += 1;
                Ok(p)
            }
            Inner::Sym { reader, time_bases } => loop {
                let packet = match reader.next_packet() {
                    Ok(Some(p)) => p,
                    Ok(None) => return Ok(None),
                    Err(SymError::IoError(e)) if e.kind() == std::io::ErrorKind::UnexpectedEof => return Ok(None),
                    Err(SymError::ResetRequired) => continue,
                    Err(e) => return Err(err(e)),
                };
                let Some((_, tb)) = time_bases.iter().find(|(id, _)| *id == packet.track_id) else { continue };
                let time = |ts: u64| tb.map_or(0, |tb| us(tb.calc_time(ts)));
                let pts = time(packet.pts);
                let duration = time(packet.dur);
                return Ok(Some(StreamPacket {
                    track: packet.track_id,
                    pts_us: pts,
                    dts_us: pts,
                    duration_us: duration,
                    key: true,
                    data: packet.data.to_vec(),
                }));
            },
        }
    }

    /// Moves to the last key frame at or before `time_us` (of the video track when there is one).
    pub fn seek(&mut self, time_us: i64) -> Result<()> {
        match &mut self.inner {
            Inner::Mp4 { movie, order, next, .. } => {
                let target = time_us as f64 / 1e6;
                // Start where the video track's key frame before the target is; audio-only files start at the target.
                let start = match movie.tracks.iter().position(|t| {
                    t.kind == mp4::TrackKind::Video && order.iter().any(|&(i, _)| movie.tracks[i].id == t.id)
                }) {
                    Some(v) => {
                        let t = &movie.tracks[v];
                        let pts = (target * t.timescale.max(1) as f64) as i64;
                        let k = t.key_before(pts);
                        t.samples.get(k).map_or(0.0, |s| t.seconds(s.dts))
                    }
                    None => target,
                };
                *next = order
                    .iter()
                    .position(|&(t, s)| movie.tracks[t].seconds(movie.tracks[t].samples[s].dts) >= start - 1e-6)
                    .unwrap_or(order.len());
                Ok(())
            }
            Inner::Frames { packets, video, next } => {
                *next = packets
                    .iter()
                    .rposition(|p| p.pts_us <= time_us && p.key && video.is_none_or(|v| p.track == v))
                    .unwrap_or(0);
                Ok(())
            }
            Inner::Sym { reader, .. } => {
                let time = Time::from_secs_f64(time_us.max(0) as f64 / 1e6);
                reader.seek(SeekMode::Accurate, SeekTo::Time { time, track_id: None }).map_err(err)?;
                Ok(())
            }
        }
    }
}

fn read_up_to(r: &mut dyn Read, buf: &mut [u8]) -> Result<usize> {
    let mut n = 0;
    while n < buf.len() {
        match r.read(&mut buf[n..]) {
            Ok(0) => break,
            Ok(k) => n += k,
            Err(e) if e.kind() == std::io::ErrorKind::Interrupted => {}
            Err(e) => return Err(MediaError::Io(e)),
        }
    }
    Ok(n)
}

/// A decoded picture in display order: 8-bit planes, each `plane_width(i)` bytes per row.
#[derive(Debug, Clone)]
pub struct StreamPicture {
    pub width: u32,
    pub height: u32,
    pub format: PixelFormat,
    pub planes: [Vec<u8>; 3],
    pub pts_us: i64,
}

impl StreamPicture {
    /// Bytes per row of plane `i`.
    pub fn plane_width(&self, i: usize) -> u32 {
        match (i, self.format) {
            (0, _) | (_, PixelFormat::Yuv444P) => self.width,
            _ => self.width.div_ceil(2),
        }
    }
}

fn picture_from_frame(f: VideoFrame) -> Option<StreamPicture> {
    let (w, h) = (f.width as usize, f.height as usize);
    let (cw, ch) = match f.format {
        PixelFormat::Yuv420P => (w.div_ceil(2), h.div_ceil(2)),
        PixelFormat::Yuv422P => (w.div_ceil(2), h),
        PixelFormat::Yuv444P => (w, h),
        _ => return None,
    };
    // Frames from the decoders here are tightly packed: Y, then U, then V.
    let (ys, cs) = (w * h, cw * ch);
    if f.data.len() < ys + 2 * cs {
        return None;
    }
    let planes = [f.data[..ys].to_vec(), f.data[ys..ys + cs].to_vec(), f.data[ys + cs..ys + 2 * cs].to_vec()];
    Some(StreamPicture { width: f.width, height: f.height, format: f.format, planes, pts_us: 0 })
}

/// HEVC pictures leave the decoder in decoding order; they wait here to be put in display order.
/// Current limit: a fixed reorder depth instead of sps_max_num_reorder_pics; raise it if a stream reorders deeper.
const HEVC_REORDER: usize = 8;

enum VideoKind {
    H264(h264dec::IntraDecoder),
    Hevc(hevc::Decoder, Vec<hevc::Picture>),
    Vpx(Box<dyn oximedia_codec::VideoDecoder>),
    Av1(av1::Decoder),
}

/// Decodes one coded frame at a time and returns pictures in display order with the right timestamps.
pub struct VideoStreamDecoder {
    kind: VideoKind,
    /// NAL length size of length-prefixed H.264 / HEVC input; `None` for Annex B.
    length_size: Option<usize>,
    /// Timestamps of frames sent but not out yet; pictures leave in display order, so each takes the smallest.
    pending: BinaryHeap<Reverse<i64>>,
    last_pts: i64,
    out: VecDeque<StreamPicture>,
    /// A GPU decoder that takes over from `kind` while it works.
    gpu: Option<Box<dyn hw::Engine>>,
}

impl VideoStreamDecoder {
    /// `extra` is the avcC / hvcC record for length-prefixed input, empty for Annex B and the other codecs.
    pub fn new(codec: StreamCodec, extra: &[u8]) -> Result<Self> {
        let kind = match codec {
            StreamCodec::H264 => VideoKind::H264(h264dec::IntraDecoder::new()),
            StreamCodec::Hevc => VideoKind::Hevc(hevc::Decoder::new(), Vec::new()),
            StreamCodec::Vp8 | StreamCodec::Vp9 => {
                let vp9 = codec == StreamCodec::Vp9;
                let config = oximedia_codec::DecoderConfig {
                    codec: if vp9 { oximedia_core::CodecId::Vp9 } else { oximedia_core::CodecId::Vp8 },
                    ..Default::default()
                };
                let dec: Box<dyn oximedia_codec::VideoDecoder> = if vp9 {
                    Box::new(oximedia_codec::vp9::Vp9Decoder::new(config).map_err(|e| err(format!("VP9: {e:?}")))?)
                } else {
                    Box::new(oximedia_codec::vp8::Vp8Decoder::new(config).map_err(|e| err(format!("VP8: {e:?}")))?)
                };
                VideoKind::Vpx(dec)
            }
            StreamCodec::Av1 => VideoKind::Av1(av1::Decoder::new(0)?),
            other => return Err(unsupported(format!("{other:?} is not a video codec"))),
        };
        let engine = match codec {
            StreamCodec::H264 => Some(videodec::Codec::H264),
            StreamCodec::Hevc => Some(videodec::Codec::Hevc),
            StreamCodec::Vp8 => Some(videodec::Codec::Vp8),
            StreamCodec::Vp9 => Some(videodec::Codec::Vp9),
            StreamCodec::Av1 => Some(videodec::Codec::Av1),
            _ => None,
        };
        let mut dec = Self {
            kind,
            length_size: None,
            pending: BinaryHeap::new(),
            last_pts: 0,
            out: VecDeque::new(),
            gpu: engine.and_then(hw::open),
        };
        // A configuration record (version 1) means length-prefixed samples; its parameter sets go in first.
        if extra.first() == Some(&1) && matches!(codec, StreamCodec::H264 | StreamCodec::Hevc) {
            let (sets, length_size) = if codec == StreamCodec::H264 {
                mp4::avcc_parameter_sets(extra)?
            } else {
                videodec::hvcc_parameter_sets(extra)?
            };
            dec.length_size = Some(length_size);
            dec.feed_gpu(&sets, 0);
            dec.feed_annex_b(&sets)?;
        }
        Ok(dec)
    }

    /// Gives a frame to the GPU decoder. False when there is none, or it just failed: software then takes this frame
    /// on and recovers at the next key frame at the latest.
    fn feed_gpu(&mut self, data: &[u8], pts_us: i64) -> bool {
        let Some(gpu) = &mut self.gpu else { return false };
        let result = gpu.send(data, pts_us);
        self.take_gpu();
        match result {
            Ok(()) => true,
            Err(e) => {
                eprintln!("{e}; decoding in software");
                self.gpu = None;
                false
            }
        }
    }

    /// Moves finished GPU pictures out; they carry their own timestamps.
    fn take_gpu(&mut self) {
        while let Some((frame, pts_us)) = self.gpu.as_mut().and_then(|g| g.receive()) {
            if let Some(mut p) = picture_from_frame(frame) {
                p.pts_us = pts_us;
                self.last_pts = pts_us;
                self.out.push_back(p);
            }
        }
    }

    fn feed_annex_b(&mut self, data: &[u8]) -> Result<()> {
        let mut decoded = Vec::new();
        match &mut self.kind {
            VideoKind::H264(d) => {
                for nal in h264dec::split_annexb(data) {
                    match d.decode_nal(nal) {
                        Ok(p) => decoded.extend(p),
                        Err(e @ MediaError::UnsupportedFormat(_)) => return Err(e),
                        // A damaged slice is skipped and decoding goes on, as players do.
                        Err(_) => {}
                    }
                    while let Ok(Some(p)) = d.decode_nal(&[]) {
                        decoded.push(p);
                    }
                }
            }
            VideoKind::Hevc(d, held) => {
                for nal in hevc::split_annexb(data) {
                    if let Err(e @ MediaError::UnsupportedFormat(_)) = d.decode_nal(nal) {
                        return Err(e);
                    }
                    while let Some(p) = d.next_picture() {
                        held.push(p);
                    }
                }
            }
            _ => unreachable!("only H.264 and HEVC take Annex B"),
        }
        for p in decoded {
            self.push_h264(p);
        }
        self.release_hevc(false);
        Ok(())
    }

    fn push_h264(&mut self, p: h264dec::Picture) {
        let (w, h) = (p.width as u32, p.height as u32);
        self.push(StreamPicture {
            width: w,
            height: h,
            format: PixelFormat::Yuv420P,
            planes: [p.y, p.u, p.v],
            pts_us: 0,
        });
    }

    /// Moves HEVC pictures out in display order once more than the reorder depth wait (all of them at the end).
    fn release_hevc(&mut self, all: bool) {
        let VideoKind::Hevc(_, held) = &mut self.kind else { return };
        let mut ready = Vec::new();
        while held.len() > if all { 0 } else { HEVC_REORDER } {
            let i = (0..held.len()).min_by_key(|&i| (held[i].sequence, held[i].poc)).unwrap();
            ready.push(held.swap_remove(i));
        }
        for p in ready {
            let shift = p.bit_depth.saturating_sub(8);
            let plane = |v: &[u16]| v.iter().map(|&s| (s >> shift).min(255) as u8).collect::<Vec<u8>>();
            let planes = [plane(&p.planes[0]), plane(&p.planes[1]), plane(&p.planes[2])];
            self.push(StreamPicture {
                width: p.width as u32,
                height: p.height as u32,
                format: PixelFormat::Yuv420P,
                planes,
                pts_us: 0,
            });
        }
    }

    fn push(&mut self, mut p: StreamPicture) {
        p.pts_us = match self.pending.pop() {
            Some(Reverse(t)) => t,
            None => self.last_pts + 1,
        };
        self.last_pts = p.pts_us;
        self.out.push_back(p);
    }

    /// Feeds one coded frame (an MP4 sample, a Matroska block, an MSE buffer).
    pub fn send(&mut self, data: &[u8], pts_us: i64) -> Result<()> {
        if self.gpu.is_some() {
            let annex_b = data.starts_with(&[0, 0, 1]) || data.starts_with(&[0, 0, 0, 1]);
            let converted = self.length_size.filter(|_| !annex_b).map(|n| mp4::avcc_to_annexb(data, n));
            if self.feed_gpu(converted.as_deref().unwrap_or(data), pts_us) {
                return Ok(());
            }
        }
        self.pending.push(Reverse(pts_us));
        // A frame that never shows (a damaged one, a hidden VP9 frame) would leave its time behind for good.
        while self.pending.len() > 32 {
            self.pending.pop();
        }
        match &mut self.kind {
            VideoKind::H264(_) | VideoKind::Hevc(..) => {
                // Annex B input is detected even with a configuration record (MSE hands out Annex B).
                let annex_b = data.starts_with(&[0, 0, 1]) || data.starts_with(&[0, 0, 0, 1]);
                match self.length_size {
                    Some(n) if !annex_b => {
                        let converted = mp4::avcc_to_annexb(data, n);
                        self.feed_annex_b(&converted)
                    }
                    _ => self.feed_annex_b(data),
                }
            }
            VideoKind::Vpx(d) => {
                // A damaged frame is dropped and the next key frame recovers.
                let _ = d.send_packet(data, pts_us);
                let mut frames = Vec::new();
                while let Ok(Some(f)) = d.receive_frame() {
                    frames.extend(vpx_picture(&f));
                }
                for f in frames {
                    self.push(f);
                }
                Ok(())
            }
            VideoKind::Av1(d) => {
                let mut frames = Vec::new();
                d.decode(data, &mut frames)?;
                for f in frames.into_iter().filter_map(picture_from_frame) {
                    self.push(f);
                }
                Ok(())
            }
        }
    }

    /// The next picture in display order, if one is ready.
    pub fn receive(&mut self) -> Option<StreamPicture> {
        self.out.pop_front()
    }

    /// Pushes out every picture still inside (end of stream).
    pub fn flush(&mut self) -> Result<()> {
        if let Some(gpu) = &mut self.gpu {
            let result = gpu.flush();
            self.take_gpu();
            return result;
        }
        let mut pics = Vec::new();
        let mut frames = Vec::new();
        match &mut self.kind {
            VideoKind::H264(d) => {
                while let Some(p) = d.flush() {
                    pics.push(p);
                }
            }
            VideoKind::Hevc(d, held) => {
                d.flush();
                while let Some(p) = d.next_picture() {
                    held.push(p);
                }
            }
            VideoKind::Vpx(d) => {
                let _ = d.flush();
                while let Ok(Some(f)) = d.receive_frame() {
                    frames.extend(vpx_picture(&f));
                }
            }
            VideoKind::Av1(d) => {
                let mut out = Vec::new();
                d.flush(&mut out)?;
                frames.extend(out.into_iter().filter_map(picture_from_frame));
            }
        }
        for p in pics {
            self.push_h264(p);
        }
        self.release_hevc(true);
        for f in frames {
            self.push(f);
        }
        Ok(())
    }
}

fn vpx_picture(f: &oximedia_codec::VideoFrame) -> Option<StreamPicture> {
    if f.planes.len() < 3 {
        return None;
    }
    let (w, h) = (f.width, f.height);
    let format = if f.planes[1].width >= w && f.planes[1].height >= h {
        PixelFormat::Yuv444P
    } else if f.planes[1].height >= h {
        PixelFormat::Yuv422P
    } else {
        PixelFormat::Yuv420P
    };
    let plane = |p: &oximedia_codec::Plane| {
        let mut out = Vec::with_capacity(p.width as usize * p.height as usize);
        for row in 0..p.height as usize {
            let at = row * p.stride;
            out.extend_from_slice(&p.data[at..at + p.width as usize]);
        }
        out
    };
    Some(StreamPicture {
        width: w,
        height: h,
        format,
        planes: [plane(&f.planes[0]), plane(&f.planes[1]), plane(&f.planes[2])],
        pts_us: 0,
    })
}

enum AudioKind {
    Opus(opus::PacketDecoder),
    Sym(Box<dyn AudioDecoder>),
    Pcm { bits: u32, float: bool },
}

/// Decodes one coded audio packet at a time into interleaved float samples.
pub struct AudioStreamDecoder {
    kind: AudioKind,
    samples: Vec<f32>,
    sample_rate: u32,
    channels: u32,
}

impl AudioStreamDecoder {
    /// `extra` as `StreamTrack::extra` describes it.
    pub fn new(codec: StreamCodec, sample_rate: u32, channels: u32, bits: u32, extra: &[u8]) -> Result<Self> {
        let id = match codec {
            StreamCodec::Opus => {
                let head = opus::Head::parse(&opus_head(extra, channels))?;
                let ch = head.channels as u32;
                return Ok(Self {
                    kind: AudioKind::Opus(opus::PacketDecoder::new(head)?),
                    samples: Vec::new(),
                    sample_rate: opus::RATE,
                    channels: ch,
                });
            }
            StreamCodec::PcmInt | StreamCodec::PcmFloat => {
                if channels == 0 || !matches!(bits, 8 | 16 | 24 | 32) {
                    return Err(unsupported(format!("PCM with {bits} bits and {channels} channels")));
                }
                return Ok(Self {
                    kind: AudioKind::Pcm { bits, float: codec == StreamCodec::PcmFloat },
                    samples: Vec::new(),
                    sample_rate,
                    channels,
                });
            }
            StreamCodec::Aac => CODEC_ID_AAC,
            StreamCodec::Mp3 => CODEC_ID_MP3,
            StreamCodec::Vorbis => CODEC_ID_VORBIS,
            StreamCodec::Flac => CODEC_ID_FLAC,
            StreamCodec::Alac => CODEC_ID_ALAC,
            other => return Err(unsupported(format!("{other:?} is not an audio codec"))),
        };
        let mut params = AudioCodecParameters::new();
        params.for_codec(id);
        if sample_rate > 0 {
            params.with_sample_rate(sample_rate);
        }
        if let Some(pos) = Position::from_count(channels) {
            if channels > 0 {
                params.with_channels(Channels::Positioned(pos));
            }
        }
        if !extra.is_empty() {
            params.with_extra_data(extra.to_vec().into_boxed_slice());
        }
        let dec = symphonia::default::get_codecs()
            .make_audio_decoder(&params, &AudioDecoderOptions::default())
            .map_err(|e| unsupported(format!("{codec:?}: {e}")))?;
        Ok(Self { kind: AudioKind::Sym(dec), samples: Vec::new(), sample_rate, channels })
    }

    /// Decodes one packet. The samples stay valid until the next call; an empty slice means the packet was damaged
    /// and skipped.
    pub fn decode(&mut self, packet: &[u8]) -> Result<&[f32]> {
        self.samples.clear();
        match &mut self.kind {
            AudioKind::Opus(d) => {
                if d.decode(packet, &mut self.samples).is_err() {
                    self.samples.clear();
                }
            }
            AudioKind::Pcm { bits, float, .. } => {
                let width = (*bits / 8) as usize;
                for s in packet.chunks_exact(width) {
                    self.samples.push(match (width, *float) {
                        (1, _) => (s[0] as f32 - 128.0) / 128.0,
                        (2, _) => i16::from_le_bytes([s[0], s[1]]) as f32 / 32768.0,
                        (3, _) => (i32::from_le_bytes([0, s[0], s[1], s[2]]) >> 8) as f32 / 8_388_608.0,
                        (4, true) => f32::from_le_bytes([s[0], s[1], s[2], s[3]]),
                        _ => i32::from_le_bytes([s[0], s[1], s[2], s[3]]) as f32 / 2_147_483_648.0,
                    });
                }
            }
            AudioKind::Sym(d) => {
                let p = symphonia::core::formats::Packet::new(0, 0, 0, packet.to_vec());
                match d.decode(&p) {
                    Ok(buf) => {
                        self.sample_rate = buf.spec().rate();
                        self.channels = buf.spec().channels().count() as u32;
                        buf.copy_to_vec_interleaved(&mut self.samples);
                    }
                    // A damaged frame is skipped the way players do.
                    Err(SymError::DecodeError(_)) => self.samples.clear(),
                    Err(e) => return Err(err(e)),
                }
            }
        }
        Ok(&self.samples)
    }

    /// Drops what the decoder holds from earlier packets (after a seek).
    pub fn reset(&mut self) {
        match &mut self.kind {
            AudioKind::Sym(d) => d.reset(),
            AudioKind::Opus(d) => {
                // A fresh decoder: Opus keeps prediction state across packets.
                let head = d.head().clone();
                if let Ok(fresh) = opus::PacketDecoder::new(head) {
                    *d = fresh;
                }
            }
            AudioKind::Pcm { .. } => {}
        }
    }

    /// The samples of the last `decode`.
    pub fn samples(&self) -> &[f32] {
        &self.samples
    }

    pub fn sample_rate(&self) -> u32 {
        self.sample_rate
    }

    pub fn channels(&self) -> u32 {
        self.channels
    }
}
