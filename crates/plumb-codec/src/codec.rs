//! Codecs: the decoder and encoder interfaces, the codec context, and the built-in H.264, AAC, MP3 and PCM codecs.

use crate::core::{CodecParameters, Frame, MediaError, Packet, Result};
use std::any::Any;

pub trait Codec: Any {
    fn name(&self) -> &str;
    fn codec_id(&self) -> &str;
    fn media_type(&self) -> crate::core::MediaType;

    fn open(&mut self, params: &CodecParameters) -> Result<()>;
    fn close(&mut self) -> Result<()>;

    fn decode(&mut self, packet: &Packet) -> Result<Frame>;
    fn encode(&mut self, frame: &Frame) -> Result<Packet>;

    fn flush(&mut self) -> Result<Vec<Packet>>;

    fn as_any(&self) -> &dyn Any;
    fn as_any_mut(&mut self) -> &mut dyn Any;
}

pub trait Decoder: Codec {
    fn supports_codec(&self, codec_id: &str) -> bool;
    fn get_frame(&mut self) -> Result<Option<Frame>>;
}

pub trait Encoder: Codec {
    fn set_bitrate(&mut self, bitrate: u64);
    fn set_frame_rate(&mut self, frame_rate: crate::core::Rational);
    fn set_dimensions(&mut self, width: u32, height: u32);
    fn send_frame(&mut self, frame: Option<&Frame>) -> Result<()>;
    fn receive_packet(&mut self) -> Result<Option<Packet>>;
}

pub struct CodecContext {
    decoder: Option<Box<dyn Decoder>>,
    encoder: Option<Box<dyn Encoder>>,
    parameters: CodecParameters,
}

impl CodecContext {
    pub fn new_decoder(codec_id: &str) -> Result<Self> {
        let decoder = create_decoder(codec_id)?;
        Ok(Self { decoder: Some(decoder), encoder: None, parameters: CodecParameters::default() })
    }

    pub fn new_encoder(codec_id: &str) -> Result<Self> {
        let encoder = create_encoder(codec_id)?;
        Ok(Self { decoder: None, encoder: Some(encoder), parameters: CodecParameters::default() })
    }

    pub fn open(&mut self, params: &CodecParameters) -> Result<()> {
        self.parameters = params.clone();

        if let Some(ref mut decoder) = self.decoder {
            decoder.open(params)?;
        }

        if let Some(ref mut encoder) = self.encoder {
            encoder.open(params)?;
        }

        Ok(())
    }

    pub fn decode(&mut self, packet: &Packet) -> Result<Frame> {
        let decoder = self.decoder.as_mut().ok_or_else(|| MediaError::Codec("No decoder available".to_string()))?;
        decoder.decode(packet)
    }

    pub fn encode(&mut self, frame: &Frame) -> Result<Packet> {
        let encoder = self.encoder.as_mut().ok_or_else(|| MediaError::Codec("No encoder available".to_string()))?;
        encoder.encode(frame)
    }

    pub fn flush(&mut self) -> Result<Vec<Packet>> {
        if let Some(ref mut decoder) = self.decoder {
            return decoder.flush();
        }

        if let Some(ref mut encoder) = self.encoder {
            return encoder.flush();
        }

        Ok(Vec::new())
    }

    pub fn parameters(&self) -> &CodecParameters {
        &self.parameters
    }
}

fn create_decoder(codec_id: &str) -> Result<Box<dyn Decoder>> {
    match codec_id.to_lowercase().as_str() {
        "h264" => Ok(Box::new(H264Decoder::new())),
        "aac" => Ok(Box::new(AACDecoder::new())),
        "mp3" => Ok(Box::new(MP3Decoder::new())),
        "pcm" => Ok(Box::new(PCMDecoder::new())),
        _ => Err(MediaError::UnsupportedCodec(codec_id.to_string())),
    }
}

fn create_encoder(codec_id: &str) -> Result<Box<dyn Encoder>> {
    match codec_id.to_lowercase().as_str() {
        "h264" => Ok(Box::new(H264Encoder::new())),
        "aac" => Ok(Box::new(AACEncoder::new())),
        "pcm" => Ok(Box::new(PCMEncoder::new())),
        _ => Err(MediaError::UnsupportedCodec(codec_id.to_string())),
    }
}

/// H.264 decoder: parameter-set tracking + slice-header parsing +
/// frame reconstruction via FrameReconstructor.
struct H264Decoder {
    h264_state: crate::h264::H264DecoderState,
    reconstructor: crate::reconstruction::FrameReconstructor,
    width: u32,
    height: u32,
    frame_num: u32,
    /// Conforming intra decoder; the legacy path only runs for streams it
    /// rejects.
    intra: crate::h264dec::IntraDecoder,
}
/// Baseline intra-only H.264 encoder. The first `encode()` emits
/// SPS + PPS + IDR (Annex-B concatenated) so muxers can sniff parameter
/// sets for containers like MP4/avcC; later frames emit IDR only.
struct H264Encoder {
    width: u32,
    height: u32,
    enc: Option<(u32, u32, crate::h264enc::IntraEncoder)>,
    bitrate: u64,
    fps: (u32, u32),
    /// The GPU's encoder and the size it was made for; used only when `CASCADE_GPU_VIDEO` asks for it.
    gpu: Option<((u32, u32), Box<dyn plumb_videodec::hw::Encoder>)>,
    /// No GPU encoder took the stream, so it stays in software.
    software: bool,
    /// The caller's timestamps of the frames the GPU still holds, and how many went in. The GPU is fed microseconds
    /// counted from the frame rate; without B frames packets come back in the order frames went in.
    times: std::collections::VecDeque<Option<i64>>,
    sent: i64,
}

impl H264Encoder {
    fn new() -> Self {
        Self {
            width: 320,
            height: 240,
            enc: None,
            bitrate: 0,
            fps: (30, 1),
            gpu: None,
            times: std::collections::VecDeque::new(),
            sent: 0,
            software: !std::env::var("CASCADE_GPU_VIDEO").is_ok_and(|v| !v.is_empty() && v != "0"),
        }
    }

    /// Encodes on the GPU; `None` leaves the frame to the software encoder.
    fn encode_gpu(&mut self, frame: &crate::core::VideoFrame, pts: Option<i64>) -> Result<Option<Option<Packet>>> {
        let size = (frame.width, frame.height);
        if self.software {
            return Ok(None);
        }
        if self.gpu.as_ref().is_none_or(|(made_for, _)| *made_for != size) {
            let pixels = u64::from(size.0) * u64::from(size.1);
            // Without a bit rate asked for, about 0.1 bits per pixel.
            let bitrate = if self.bitrate > 0 {
                self.bitrate
            } else {
                pixels * u64::from(self.fps.0) / u64::from(self.fps.1) / 10
            };
            let options = plumb_videodec::hw::EncodeOptions {
                codec: plumb_videodec::videodec::Codec::H264,
                width: size.0,
                height: size.1,
                fps: self.fps,
                bitrate: u32::try_from(bitrate.max(100_000)).unwrap_or(u32::MAX),
            };
            match plumb_videodec::hw::open_encoder(&options) {
                Ok(encoder) => self.gpu = Some((size, encoder)),
                Err(_) => {
                    self.software = true;
                    return Ok(None);
                }
            }
        }
        let Some((_, encoder)) = &mut self.gpu else { return Ok(None) };
        encoder.send(frame, self.sent.saturating_mul(1_000_000 * i64::from(self.fps.1)) / i64::from(self.fps.0))?;
        self.sent += 1;
        self.times.push_back(pts);
        let made = encoder.receive();
        Ok(Some(made.map(|m| self.packet(m))))
    }

    fn packet(&mut self, made: plumb_videodec::hw::Encoded) -> Packet {
        let pts = self.times.pop_front().flatten();
        Packet {
            stream_index: 0,
            data: made.data,
            pts,
            dts: pts,
            duration: None,
            flags: crate::core::PacketFlags { key_frame: made.key_frame, corrupt: false, discard: false },
        }
    }

    fn ensure_enc(&mut self) {
        let mb_w = self.width.div_ceil(16);
        let mb_h = self.height.div_ceil(16);
        let stale = match &self.enc {
            Some((w, h, _)) => *w != mb_w || *h != mb_h,
            None => true,
        };
        if stale {
            self.enc = Some((mb_w, mb_h, crate::h264enc::IntraEncoder::new(mb_w, mb_h, 26)));
        }
    }
}
struct AACDecoder;
struct AACEncoder;
struct MP3Decoder;
struct PCMDecoder {
    sample_rate: u32,
    channels: u32,
    bits_per_sample: u16,
}
struct PCMEncoder {
    sample_rate: u32,
    channels: u32,
    bits_per_sample: u16,
}

impl AACDecoder {
    fn new() -> Self {
        Self
    }
}

impl AACEncoder {
    fn new() -> Self {
        Self
    }
}

impl MP3Decoder {
    fn new() -> Self {
        Self
    }
}

impl PCMDecoder {
    fn new() -> Self {
        Self { sample_rate: 48000, channels: 2, bits_per_sample: 16 }
    }
}

impl PCMEncoder {
    fn new() -> Self {
        Self { sample_rate: 48000, channels: 2, bits_per_sample: 16 }
    }
}

impl H264Decoder {
    fn new() -> Self {
        Self {
            h264_state: crate::h264::H264DecoderState::new(),
            reconstructor: crate::reconstruction::FrameReconstructor::new(),
            width: 320,
            height: 240,
            frame_num: 0,
            intra: crate::h264dec::IntraDecoder::new(),
        }
    }

    /// Try the conforming intra decoder on one access unit.
    fn decode_intra(&mut self, data: &[u8]) -> Option<crate::h264dec::Picture> {
        let mut nals = crate::h264dec::split_annexb(data);
        if nals.is_empty() {
            nals.push(data);
        }
        let mut pic = None;
        for nal in nals {
            match self.intra.decode_nal(nal) {
                Ok(Some(p)) => pic = Some(p),
                Ok(None) => {}
                Err(_) => {
                    self.intra.flush();
                    return None;
                }
            }
        }
        pic.or_else(|| self.intra.flush())
    }

    fn dimensions(&self) -> (u32, u32) {
        if let Some(ref sps) = self.h264_state.sps { (sps.width(), sps.height()) } else { (self.width, self.height) }
    }
}

impl Codec for H264Decoder {
    fn name(&self) -> &str {
        "H.264"
    }
    fn codec_id(&self) -> &str {
        "h264"
    }
    fn media_type(&self) -> crate::core::MediaType {
        crate::core::MediaType::Video
    }

    fn open(&mut self, params: &CodecParameters) -> Result<()> {
        self.h264_state = crate::h264::H264DecoderState::new();
        self.reconstructor = crate::reconstruction::FrameReconstructor::new();
        if let Some(w) = params.width {
            self.width = w;
        }
        if let Some(h) = params.height {
            self.height = h;
        }
        self.intra = crate::h264dec::IntraDecoder::new();
        if let Some(ref extra) = params.extra_data {
            let _ = self.intra.decode_annexb(extra);
            // extra_data is typically SPS/PPS Annex-B; ingest best-effort.
            let mut parser = crate::bitstream::NalParser::new(extra.clone());
            if let Ok(units) = parser.parse_nal_units() {
                for u in units {
                    let _ = self.h264_state.process_nal_unit(&u.data);
                }
            } else {
                let _ = self.h264_state.process_nal_unit(extra);
            }
        }
        Ok(())
    }

    fn close(&mut self) -> Result<()> {
        Ok(())
    }

    fn decode(&mut self, packet: &Packet) -> Result<Frame> {
        use crate::core::{FrameData, VideoFrame};

        if packet.data.is_empty() {
            return Err(MediaError::Codec("Empty H.264 packet".to_string()));
        }
        if let Some(pic) = self.decode_intra(&packet.data) {
            return Ok(Frame {
                stream_index: packet.stream_index,
                data: FrameData::Video(VideoFrame {
                    width: pic.width as u32,
                    height: pic.height as u32,
                    format: crate::core::PixelFormat::Yuv420P,
                    data: pic.to_i420(),
                    stride: pic.width as u32,
                }),
                pts: packet.pts,
                duration: packet.duration,
            });
        }
        // Split Annex-B into NAL units; fall back to single raw NAL.
        let mut parser = crate::bitstream::NalParser::new(packet.data.clone());
        let units = parser.parse_nal_units().unwrap_or_default();
        let mut slices: Vec<Vec<u8>> = Vec::new();
        let mut saw_idr = false;

        if units.is_empty() {
            let header = self.h264_state.process_nal_unit(&packet.data)?;
            saw_idr = header.is_key_frame();
            if header.is_slice() {
                slices.push(packet.data.clone());
            }
        } else {
            for u in &units {
                // u.data already starts with the NAL header byte.
                match self.h264_state.process_nal_unit(&u.data) {
                    Ok(h) => {
                        saw_idr |= h.is_key_frame();
                        if h.is_slice() {
                            slices.push(u.data.clone());
                        }
                    }
                    Err(e) => {
                        if units.len() == 1 {
                            return Err(e);
                        }
                    }
                }
            }
        }
        // Sync reconstructor with latest parameter sets.
        if let Some(ref sps) = self.h264_state.sps.clone() {
            self.reconstructor.set_sps(sps.clone());
        }
        if let Some(ref pps) = self.h264_state.pps.clone() {
            self.reconstructor.set_pps(pps.clone());
        }
        let (w, h) = self.dimensions();
        if slices.is_empty() {
            return Err(MediaError::Codec("H.264: parameter sets only, need coded slice".to_string()));
        }
        self.reconstructor.start_frame(w, h)?;
        let mb_w = w.div_ceil(16);
        let mb_h = h.div_ceil(16);

        // Real slice parsing when parameter sets are known; otherwise the
        // legacy SKIP-pattern fallback (keeps header-only/dummy slices alive).
        let mut parsed_any = false;
        if let (Some(sps), Some(pps)) = (self.h264_state.sps.clone(), self.h264_state.pps.clone()) {
            let mut done = vec![false; (mb_w * mb_h) as usize];
            for slice in &slices {
                if slice.len() < 2 {
                    continue;
                }
                let is_idr = (slice[0] & 0x1F) == 5;
                let mut reader = crate::bitstream::BitStreamReader::new(&slice[1..]);
                let header = match crate::slice::parse_slice_header(&mut reader, &sps, &pps, is_idr) {
                    Ok(h) => h,
                    Err(_) => continue,
                };
                self.frame_num = header.frame_num;
                let mbs = crate::slice::parse_slice_mbs(&mut reader, &header, &sps, &pps);
                if mbs.is_empty() {
                    continue;
                }
                parsed_any = true;
                for (idx, mb) in mbs {
                    if idx >= mb_w * mb_h {
                        continue;
                    }
                    done[idx as usize] = true;
                    let mx = idx % mb_w;
                    let my = idx / mb_w;
                    // Per-MB fallback already applied by the parser; any
                    // residual error here SKIP-fills that MB only.
                    if self.reconstructor.reconstruct_macroblock(mx, my, &mb).is_err() {
                        // Fallback: whole frame as SKIP (reference copy / mid-grey).
                        let skip = crate::macroblock::Macroblock::new();
                        let _ = self.reconstructor.reconstruct_macroblock(mx, my, &skip);
                        done[idx as usize] = true;
                    }
                }
            }
            if parsed_any {
                let skip = crate::macroblock::Macroblock::new();
                for (i, d) in done.iter().enumerate() {
                    if !d {
                        let _ = self.reconstructor.reconstruct_macroblock(i as u32 % mb_w, i as u32 / mb_w, &skip);
                    }
                }
            }
        }
        if !parsed_any {
            let skip = crate::macroblock::Macroblock::new();
            for my in 0..mb_h {
                for mx in 0..mb_w {
                    self.reconstructor.reconstruct_macroblock(mx, my, &skip)?;
                }
            }
        }
        self.reconstructor.apply_deblocking()?;
        let frame: VideoFrame = self.reconstructor.finish_frame(saw_idr, self.frame_num)?;
        self.frame_num = self.frame_num.wrapping_add(1);
        Ok(Frame {
            stream_index: packet.stream_index,
            data: FrameData::Video(frame),
            pts: packet.pts,
            duration: packet.duration,
        })
    }

    fn encode(&mut self, _frame: &Frame) -> Result<Packet> {
        Err(MediaError::Codec("Decoder cannot encode".to_string()))
    }

    fn flush(&mut self) -> Result<Vec<Packet>> {
        Ok(Vec::new())
    }

    fn as_any(&self) -> &dyn Any {
        self
    }
    fn as_any_mut(&mut self) -> &mut dyn Any {
        self
    }
}

impl Decoder for H264Decoder {
    fn supports_codec(&self, codec_id: &str) -> bool {
        codec_id.to_lowercase() == "h264"
    }

    fn get_frame(&mut self) -> Result<Option<Frame>> {
        Ok(None)
    }
}

impl Codec for H264Encoder {
    fn name(&self) -> &str {
        "H.264"
    }
    fn codec_id(&self) -> &str {
        "h264"
    }
    fn media_type(&self) -> crate::core::MediaType {
        crate::core::MediaType::Video
    }

    fn open(&mut self, params: &CodecParameters) -> Result<()> {
        if let Some(w) = params.width {
            self.width = w;
        }
        if let Some(h) = params.height {
            self.height = h;
        }
        if self.width % 2 == 1 || self.height % 2 == 1 {
            return Err(MediaError::InvalidData("H.264 encoder needs even dimensions (4:2:0)".to_string()));
        }
        self.ensure_enc();
        Ok(())
    }

    fn close(&mut self) -> Result<()> {
        Ok(())
    }

    fn decode(&mut self, _packet: &Packet) -> Result<Frame> {
        Err(MediaError::Codec("Encoder cannot decode".to_string()))
    }

    fn encode(&mut self, frame: &Frame) -> Result<Packet> {
        use crate::core::{FrameData, PixelFormat};
        self.ensure_enc();
        let video = match &frame.data {
            FrameData::Video(v) => v,
            _ => return Err(MediaError::Codec("H.264 encoder needs video frame".to_string())),
        };
        // To YUV420.
        let proc = crate::video::VideoProcessor::new(video.width, video.height, PixelFormat::Yuv420P);
        let yuv = if video.format == PixelFormat::Yuv420P {
            video.clone()
        } else {
            proc.convert_pixel_format(video, PixelFormat::Yuv420P)?
        };
        if yuv.width % 2 == 1 || yuv.height % 2 == 1 {
            return Err(MediaError::InvalidData("H.264 encoder needs even dimensions (4:2:0)".to_string()));
        }
        // Pad to MB alignment with edge replication.
        if let Some(made) = self.encode_gpu(&yuv, frame.pts)? {
            // An encoder that holds frames back gives nothing yet: an empty packet marked to be dropped.
            let mut packet = made.unwrap_or_else(|| Packet {
                stream_index: 0,
                data: Vec::new(),
                pts: None,
                dts: None,
                duration: None,
                flags: crate::core::PacketFlags { key_frame: false, corrupt: false, discard: true },
            });
            packet.stream_index = frame.stream_index;
            packet.duration = frame.duration;
            return Ok(packet);
        }
        let mb_w = yuv.width.div_ceil(16);
        let mb_h = yuv.height.div_ceil(16);
        let cw = mb_w * 16;
        let ch = mb_h * 16;
        let (y_pad, u_pad, v_pad) = pad_yuv420(&yuv, cw, ch);
        let (_, _, ref mut enc) =
            self.enc.as_mut().ok_or_else(|| MediaError::Codec("H.264 encoder not opened".to_string()))?;
        let idr = enc.encode_idr(&y_pad, &u_pad, &v_pad, cw, ch)?;

        // Every access unit is an IDR: repeat SPS/PPS so each packet decodes
        // on its own (random access in raw Annex-B streams).
        let mut data = Vec::new();
        {
            let coded_w = cw;
            let coded_h = ch;
            let crop_right = (coded_w - yuv.width) / 2;
            let crop_bottom = (coded_h - yuv.height) / 2;
            let sps = crate::h264enc::encode_sps(mb_w, mb_h, crop_right, crop_bottom);
            let pps = crate::h264enc::encode_pps();
            data.extend_from_slice(&[0, 0, 0, 1, 0x67]);
            data.extend_from_slice(&crate::h264enc::escape_rbsp(&sps));
            data.extend_from_slice(&[0, 0, 0, 1, 0x68]);
            data.extend_from_slice(&crate::h264enc::escape_rbsp(&pps));
        }
        data.extend_from_slice(&idr);
        Ok(Packet {
            stream_index: frame.stream_index,
            data,
            pts: frame.pts,
            dts: frame.pts,
            duration: frame.duration,
            flags: crate::core::PacketFlags { key_frame: true, corrupt: false, discard: false },
        })
    }

    fn flush(&mut self) -> Result<Vec<Packet>> {
        let mut packets = Vec::new();
        if let Some((_, mut encoder)) = self.gpu.take() {
            encoder.flush()?;
            while let Some(made) = encoder.receive() {
                packets.push(self.packet(made));
            }
        }
        Ok(packets)
    }

    fn as_any(&self) -> &dyn Any {
        self
    }
    fn as_any_mut(&mut self) -> &mut dyn Any {
        self
    }
}

impl Encoder for H264Encoder {
    fn set_bitrate(&mut self, bitrate: u64) {
        self.bitrate = bitrate;
        self.gpu = None;
    }
    fn set_frame_rate(&mut self, frame_rate: crate::core::Rational) {
        if frame_rate.numerator > 0 && frame_rate.denominator > 0 {
            self.fps = (frame_rate.numerator as u32, frame_rate.denominator as u32);
            self.gpu = None;
        }
    }
    fn set_dimensions(&mut self, width: u32, height: u32) {
        self.width = width;
        self.height = height;
        self.enc = None;
    }
    fn send_frame(&mut self, _frame: Option<&Frame>) -> Result<()> {
        Ok(())
    }
    fn receive_packet(&mut self) -> Result<Option<Packet>> {
        Ok(None)
    }
}

/// Pad YUV420 frame to `cw` x `ch` with edge replication.
fn pad_yuv420(frame: &crate::core::VideoFrame, cw: u32, ch: u32) -> (Vec<u8>, Vec<u8>, Vec<u8>) {
    let w = frame.width as usize;
    let h = frame.height as usize;
    let y_size = w * h;
    let uv_size = y_size / 4;
    let y_src = &frame.data[0..y_size.min(frame.data.len())];
    let u_src = &frame.data[y_size.min(frame.data.len())..(y_size + uv_size).min(frame.data.len())];
    let v_base = (y_size + uv_size).min(frame.data.len());
    let v_src = &frame.data[v_base..(v_base + uv_size).min(frame.data.len())];

    let mut y_pad = vec![0u8; cw as usize * ch as usize];
    for yy in 0..ch as usize {
        let sy = yy.min(h - 1);
        for xx in 0..cw as usize {
            let sx = xx.min(w - 1);
            y_pad[yy * cw as usize + xx] = y_src[sy * w + sx];
        }
    }
    let mut u_pad = vec![0u8; cw as usize * ch as usize / 4];
    let mut v_pad = vec![0u8; cw as usize * ch as usize / 4];
    let cw2 = cw as usize / 2;
    let ch2 = ch as usize / 2;
    let w2 = w / 2;
    let h2 = h / 2;
    for yy in 0..ch2 {
        let sy = yy.min(h2 - 1);
        for xx in 0..cw2 {
            let sx = xx.min(w2 - 1);
            u_pad[yy * cw2 + xx] = *u_src.get(sy * w2 + sx).unwrap_or(&128);
            v_pad[yy * cw2 + xx] = *v_src.get(sy * w2 + sx).unwrap_or(&128);
        }
    }
    (y_pad, u_pad, v_pad)
}

impl Codec for AACDecoder {
    fn name(&self) -> &str {
        "AAC"
    }
    fn codec_id(&self) -> &str {
        "aac"
    }
    fn media_type(&self) -> crate::core::MediaType {
        crate::core::MediaType::Audio
    }

    fn open(&mut self, _params: &CodecParameters) -> Result<()> {
        Ok(())
    }
    fn close(&mut self) -> Result<()> {
        Ok(())
    }
    fn decode(&mut self, _packet: &Packet) -> Result<Frame> {
        Err(MediaError::Codec("AAC decoding not implemented yet".to_string()))
    }
    fn encode(&mut self, _frame: &Frame) -> Result<Packet> {
        Err(MediaError::Codec("Decoder cannot encode".to_string()))
    }
    fn flush(&mut self) -> Result<Vec<Packet>> {
        Ok(Vec::new())
    }
    fn as_any(&self) -> &dyn Any {
        self
    }
    fn as_any_mut(&mut self) -> &mut dyn Any {
        self
    }
}

impl Decoder for AACDecoder {
    fn supports_codec(&self, codec_id: &str) -> bool {
        codec_id.to_lowercase() == "aac"
    }
    fn get_frame(&mut self) -> Result<Option<Frame>> {
        Ok(None)
    }
}

impl Codec for AACEncoder {
    fn name(&self) -> &str {
        "AAC"
    }
    fn codec_id(&self) -> &str {
        "aac"
    }
    fn media_type(&self) -> crate::core::MediaType {
        crate::core::MediaType::Audio
    }

    fn open(&mut self, _params: &CodecParameters) -> Result<()> {
        Ok(())
    }
    fn close(&mut self) -> Result<()> {
        Ok(())
    }
    fn decode(&mut self, _packet: &Packet) -> Result<Frame> {
        Err(MediaError::Codec("Encoder cannot decode".to_string()))
    }
    fn encode(&mut self, _frame: &Frame) -> Result<Packet> {
        Err(MediaError::Codec("AAC encoding not implemented yet".to_string()))
    }
    fn flush(&mut self) -> Result<Vec<Packet>> {
        Ok(Vec::new())
    }
    fn as_any(&self) -> &dyn Any {
        self
    }
    fn as_any_mut(&mut self) -> &mut dyn Any {
        self
    }
}

impl Encoder for AACEncoder {
    fn set_bitrate(&mut self, _bitrate: u64) {}
    fn set_frame_rate(&mut self, _frame_rate: crate::core::Rational) {}
    fn set_dimensions(&mut self, _width: u32, _height: u32) {}
    fn send_frame(&mut self, _frame: Option<&Frame>) -> Result<()> {
        Ok(())
    }
    fn receive_packet(&mut self) -> Result<Option<Packet>> {
        Ok(None)
    }
}

impl Codec for MP3Decoder {
    fn name(&self) -> &str {
        "MP3"
    }
    fn codec_id(&self) -> &str {
        "mp3"
    }
    fn media_type(&self) -> crate::core::MediaType {
        crate::core::MediaType::Audio
    }

    fn open(&mut self, _params: &CodecParameters) -> Result<()> {
        Ok(())
    }
    fn close(&mut self) -> Result<()> {
        Ok(())
    }
    fn decode(&mut self, _packet: &Packet) -> Result<Frame> {
        Err(MediaError::Codec("MP3 decoding not implemented yet".to_string()))
    }
    fn encode(&mut self, _frame: &Frame) -> Result<Packet> {
        Err(MediaError::Codec("Decoder cannot encode".to_string()))
    }
    fn flush(&mut self) -> Result<Vec<Packet>> {
        Ok(Vec::new())
    }
    fn as_any(&self) -> &dyn Any {
        self
    }
    fn as_any_mut(&mut self) -> &mut dyn Any {
        self
    }
}

impl Decoder for MP3Decoder {
    fn supports_codec(&self, codec_id: &str) -> bool {
        codec_id.to_lowercase() == "mp3"
    }
    fn get_frame(&mut self) -> Result<Option<Frame>> {
        Ok(None)
    }
}

impl Codec for PCMDecoder {
    fn name(&self) -> &str {
        "PCM"
    }
    fn codec_id(&self) -> &str {
        "pcm"
    }
    fn media_type(&self) -> crate::core::MediaType {
        crate::core::MediaType::Audio
    }

    fn open(&mut self, params: &CodecParameters) -> Result<()> {
        if let Some(sr) = params.sample_rate {
            self.sample_rate = sr;
        }
        if let Some(ch) = params.channels {
            self.channels = ch;
        }
        if params.codec_type != crate::core::MediaType::Audio && params.codec_type != crate::core::MediaType::Unknown {
            return Err(MediaError::Codec("PCM decoder requires audio params".to_string()));
        }
        Ok(())
    }
    fn close(&mut self) -> Result<()> {
        Ok(())
    }
    fn decode(&mut self, packet: &Packet) -> Result<Frame> {
        use crate::core::{AudioFrame, FrameData};
        if packet.data.is_empty() {
            return Err(MediaError::Codec("Empty PCM packet".to_string()));
        }
        let ch = self.channels.max(1) as usize;
        let bps = self.bits_per_sample;
        let samples: Vec<f32> = match bps {
            16 => {
                if !packet.data.len().is_multiple_of(2) {
                    return Err(MediaError::InvalidData("Odd PCM16 length".to_string()));
                }
                packet
                    .data
                    .as_chunks::<2>()
                    .0
                    .iter()
                    .map(|c| i16::from_le_bytes([c[0], c[1]]) as f32 / 32768.0)
                    .collect()
            }
            8 => packet.data.iter().map(|&b| (b as f32 - 128.0) / 128.0).collect(),
            24 => {
                if !packet.data.len().is_multiple_of(3) {
                    return Err(MediaError::InvalidData("Bad PCM24 length".to_string()));
                }
                packet
                    .data
                    .as_chunks::<3>()
                    .0
                    .iter()
                    .map(|c| {
                        let v = (c[0] as i32) | ((c[1] as i32) << 8) | ((c[2] as i32) << 16);
                        let v = if v & 0x800000 != 0 { v | !0xFFFFFF } else { v };
                        v as f32 / 8388608.0
                    })
                    .collect()
            }
            32 => {
                if !packet.data.len().is_multiple_of(4) {
                    return Err(MediaError::InvalidData("Bad PCM32 length".to_string()));
                }
                packet
                    .data
                    .as_chunks::<4>()
                    .0
                    .iter()
                    .map(|c| i32::from_le_bytes([c[0], c[1], c[2], c[3]]) as f32 / 2147483648.0)
                    .collect()
            }
            _ => return Err(MediaError::UnsupportedCodec(format!("PCM{} unsupported", bps))),
        };
        let _ = ch;
        Ok(Frame {
            stream_index: packet.stream_index,
            data: FrameData::Audio(AudioFrame { samples, sample_rate: self.sample_rate, channels: self.channels }),
            pts: packet.pts,
            duration: packet.duration,
        })
    }
    fn encode(&mut self, _frame: &Frame) -> Result<Packet> {
        Err(MediaError::Codec("Decoder cannot encode".to_string()))
    }
    fn flush(&mut self) -> Result<Vec<Packet>> {
        Ok(Vec::new())
    }
    fn as_any(&self) -> &dyn Any {
        self
    }
    fn as_any_mut(&mut self) -> &mut dyn Any {
        self
    }
}

impl Decoder for PCMDecoder {
    fn supports_codec(&self, codec_id: &str) -> bool {
        matches!(codec_id.to_lowercase().as_str(), "pcm" | "pcm_s16le" | "pcm_u8" | "pcm_s24le" | "pcm_s32le")
    }
    fn get_frame(&mut self) -> Result<Option<Frame>> {
        Ok(None)
    }
}

impl Codec for PCMEncoder {
    fn name(&self) -> &str {
        "PCM"
    }
    fn codec_id(&self) -> &str {
        "pcm"
    }
    fn media_type(&self) -> crate::core::MediaType {
        crate::core::MediaType::Audio
    }

    fn open(&mut self, params: &CodecParameters) -> Result<()> {
        if let Some(sr) = params.sample_rate {
            self.sample_rate = sr;
        }
        if let Some(ch) = params.channels {
            self.channels = ch;
        }
        // Honour codec_id hints like pcm_u8 / pcm_s16le.
        if params.codec_id.eq_ignore_ascii_case("pcm_u8") {
            self.bits_per_sample = 8;
        } else if params.codec_id.eq_ignore_ascii_case("pcm_s24le") {
            self.bits_per_sample = 24;
        } else if params.codec_id.eq_ignore_ascii_case("pcm_s32le") {
            self.bits_per_sample = 32;
        }
        Ok(())
    }
    fn close(&mut self) -> Result<()> {
        Ok(())
    }
    fn decode(&mut self, _packet: &Packet) -> Result<Frame> {
        Err(MediaError::Codec("Encoder cannot decode".to_string()))
    }
    fn encode(&mut self, frame: &Frame) -> Result<Packet> {
        use crate::core::FrameData;
        let audio = match &frame.data {
            FrameData::Audio(a) => a,
            _ => return Err(MediaError::Codec("PCM encoder needs audio frame".to_string())),
        };
        let mut data = Vec::with_capacity(audio.samples.len() * 2);
        match self.bits_per_sample {
            8 => {
                // Default to 16-bit for other widths in v0.1 encoder path.
                for &s in &audio.samples {
                    data.push(((s.clamp(-1.0, 1.0) * 127.0) as i8) as u8 ^ 0x80);
                }
            }
            16 => {
                for &s in &audio.samples {
                    let v = (s.clamp(-1.0, 1.0) * 32767.0) as i16;
                    data.extend_from_slice(&v.to_le_bytes());
                }
            }
            _ => {
                for &s in &audio.samples {
                    let v = (s.clamp(-1.0, 1.0) * 32767.0) as i16;
                    data.extend_from_slice(&v.to_le_bytes());
                }
            }
        }
        Ok(Packet {
            stream_index: frame.stream_index,
            data,
            pts: frame.pts,
            dts: frame.pts,
            duration: frame.duration,
            flags: Default::default(),
        })
    }
    fn flush(&mut self) -> Result<Vec<Packet>> {
        Ok(Vec::new())
    }
    fn as_any(&self) -> &dyn Any {
        self
    }
    fn as_any_mut(&mut self) -> &mut dyn Any {
        self
    }
}

impl Encoder for PCMEncoder {
    fn set_bitrate(&mut self, _bitrate: u64) {}
    fn set_frame_rate(&mut self, _frame_rate: crate::core::Rational) {}
    fn set_dimensions(&mut self, _width: u32, _height: u32) {}
    fn send_frame(&mut self, _frame: Option<&Frame>) -> Result<()> {
        Ok(())
    }
    fn receive_packet(&mut self) -> Result<Option<Packet>> {
        Ok(None)
    }
}
