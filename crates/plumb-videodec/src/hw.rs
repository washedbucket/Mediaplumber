//! Cascade's video engine: one interface over the video decoders GPUs carry. A backend either connects to the one a
//! driver or the system offers, or fails so the next is tried; software decoding is what is left when all fail.
//! NVDEC and NVENC cover NVIDIA on Windows and Linux; Media Foundation (Direct3D 11) covers every GPU on Windows; Cascade's own
//! decoder on Vulkan Video covers the rest on Windows, Linux and the BSDs.
//!
//! VideoToolbox decodes H.264, HEVC, VP9 and AV1 and encodes H.264 and HEVC on Macs. NPUs and TPUs carry no video engine, and OpenGL has no video API: on those
//! machines the GPU beside them is what decodes.
//!
//! VA-API serves Intel and AMD on Linux and the BSDs: it decodes H.264, H.265, VP8, VP9 and AV1 and encodes H.264, H.265 and AV1.
//!
//! Current limit: VA-API decodes VP9 only so far, and there is no encoding on Vulkan.

use crate::core::{MediaError, Result, VideoFrame};
use crate::videodec::Codec;

/// A hardware decoder for one stream. H.264 and HEVC arrive as Annex B, parameter sets first.
pub trait Engine: Send {
    fn name(&self) -> &'static str;
    /// Feeds one coded frame; `pts` comes back with its picture.
    fn send(&mut self, data: &[u8], pts: i64) -> Result<()>;
    /// Pushes out every picture still inside (end of stream).
    fn flush(&mut self) -> Result<()>;
    /// The next picture in display order, as planar 4:2:0.
    fn receive(&mut self) -> Option<(VideoFrame, i64)>;
}

/// What a hardware encoder is asked to make.
#[derive(Debug, Clone, Copy)]
pub struct EncodeOptions {
    pub codec: Codec,
    /// Both even.
    pub width: u32,
    pub height: u32,
    /// Frames per second as a fraction.
    pub fps: (u32, u32),
    /// Bits per second.
    pub bitrate: u32,
}

/// One coded frame (Annex B for H.264 and HEVC, OBUs for AV1).
#[derive(Debug, Clone)]
pub struct Encoded {
    pub data: Vec<u8>,
    pub pts: i64,
    pub key_frame: bool,
}

/// A hardware encoder for one stream of planar 4:2:0 frames.
pub trait Encoder: Send {
    fn name(&self) -> &'static str;
    /// Feeds one frame; `pts` is in microseconds and comes back with its packet.
    fn send(&mut self, frame: &VideoFrame, pts: i64) -> Result<()>;
    /// Pushes out every packet still inside (end of stream).
    fn flush(&mut self) -> Result<()>;
    fn receive(&mut self) -> Option<Encoded>;
}

/// The GPU's encoder for these options. Asking for one is the opt-in, so `CASCADE_GPU_VIDEO` is not read.
/// NVENC, Media Foundation (Windows), VA-API (Linux, BSDs), VideoToolbox (macOS) and Vulkan Video, in that order.
pub fn open_encoder(options: &EncodeOptions) -> Result<Box<dyn Encoder>> {
    let o = options;
    if o.width < 2
        || o.height < 2
        || !o.width.is_multiple_of(2)
        || !o.height.is_multiple_of(2)
        || o.width > 8192
        || o.height > 8192
        || o.fps.0 == 0
        || o.fps.1 == 0
        || o.bitrate == 0
    {
        return Err(MediaError::Codec(
            "GPU video: the encoder needs an even size up to 8192, a frame rate and a bit rate".into(),
        ));
    }
    let mut last = MediaError::UnsupportedCodec("GPU video: no hardware encoder on this system yet".into());
    // `CASCADE_GPU_VIDEO=vulkan` (or another backend's name) puts that one first.
    let wanted = std::env::var("CASCADE_GPU_VIDEO").unwrap_or_default();
    let named = ENCODERS.iter().filter(|(name, _)| *name == wanted);
    for (_, open) in named.chain(ENCODERS.iter().filter(|(name, _)| *name != wanted)) {
        match open(options) {
            Ok(encoder) => return Ok(encoder),
            Err(e) => last = e,
        }
    }
    Err(last)
}

type OpenEncoder = fn(&EncodeOptions) -> Result<Box<dyn Encoder>>;

const ENCODERS: &[(&str, OpenEncoder)] = &[
    #[cfg(all(any(windows, target_os = "linux"), target_pointer_width = "64"))]
    ("nvenc", crate::nvenc::open_encoder),
    #[cfg(all(any(target_os = "linux", target_os = "freebsd"), target_pointer_width = "64"))]
    ("vaapi", crate::vaapi::open_encoder),
    #[cfg(all(windows, target_pointer_width = "64"))]
    ("mediafoundation", crate::mediafoundation::open_encoder),
    #[cfg(all(any(windows, target_os = "linux", target_os = "freebsd"), target_pointer_width = "64"))]
    ("vulkan", crate::vulkan::enc::open_encoder),
    #[cfg(target_os = "macos")]
    ("videotoolbox", crate::videotoolbox::open_encoder),
];

type Open = fn(Codec) -> Result<Box<dyn Engine>>;

const BACKENDS: &[(&str, Open)] = &[
    #[cfg(all(any(windows, target_os = "linux"), target_pointer_width = "64"))]
    ("nvdec", crate::nvdec::open),
    #[cfg(all(windows, target_pointer_width = "64"))]
    ("mediafoundation", crate::mediafoundation::open),
    #[cfg(all(any(windows, target_os = "linux", target_os = "freebsd"), target_pointer_width = "64"))]
    ("vulkan", crate::vulkan::open),
    #[cfg(target_os = "macos")]
    ("videotoolbox", crate::videotoolbox::open),
    #[cfg(all(any(target_os = "linux", target_os = "freebsd"), target_pointer_width = "64"))]
    ("vaapi", crate::vaapi::open),
];

/// The first backend that takes this codec. Every codec but VP8, which decodes faster in software, uses the GPU unless
/// `CASCADE_GPU_VIDEO=0`; a backend's name uses only that one.
pub fn open(codec: Codec) -> Option<Box<dyn Engine>> {
    let wanted = std::env::var("CASCADE_GPU_VIDEO").ok().or_else(|| (codec != Codec::Vp8).then(|| "1".to_string()))?;
    BACKENDS
        .iter()
        .filter(|(name, _)| wanted == "1" || wanted == *name)
        .find_map(|(_, open)| open(codec).map_err(|e| eprintln!("{e}")).ok())
}

/// Decodes a whole stream on `engine`.
pub fn decode(engine: &mut dyn Engine, packets: &[Vec<u8>]) -> Result<Vec<VideoFrame>> {
    let mut out = Vec::new();
    decode_each(engine, packets, &mut |frame| {
        out.push(frame);
        Ok(())
    })?;
    Ok(out)
}

/// Feeds the packets to the GPU and hands each frame to `out` as it comes back.
pub fn decode_each(
    engine: &mut dyn Engine,
    packets: &[Vec<u8>],
    out: &mut dyn FnMut(VideoFrame) -> Result<()>,
) -> Result<()> {
    let mut any = false;
    for (i, packet) in packets.iter().enumerate() {
        engine.send(packet, i as i64)?;
        while let Some((frame, _)) = engine.receive() {
            any = true;
            out(frame)?;
        }
    }
    engine.flush()?;
    while let Some((frame, _)) = engine.receive() {
        any = true;
        out(frame)?;
    }
    if !any {
        return Err(MediaError::Codec(format!("{}: no picture came out", engine.name())));
    }
    Ok(())
}

/// Crops a tightly packed NV12 surface to its visible rectangle and splits the chroma.
#[cfg(all(any(windows, target_os = "linux", target_os = "freebsd"), target_pointer_width = "64"))]
pub(crate) fn nv12_to_planar(
    nv12: &[u8],
    (sw, sh): (usize, usize),
    (x, y, w, h): (usize, usize, usize, usize),
) -> Result<VideoFrame> {
    let fits = w > 0 && h > 0 && x.checked_add(w).is_some_and(|r| r <= sw) && y.checked_add(h).is_some_and(|b| b <= sh);
    let luma = sw
        .checked_mul(sh)
        .filter(|&l| fits && sw % 2 == 0 && sh % 2 == 0 && l.checked_add(l / 2).is_some_and(|n| n <= nv12.len()));
    let Some(luma) = luma else {
        return Err(MediaError::Codec("GPU video: the picture does not match its size".into()));
    };
    let (cw, ch) = (w.div_ceil(2), h.div_ceil(2));
    let mut data = Vec::with_capacity(w * h + 2 * cw * ch);
    for row in nv12[..luma].chunks_exact(sw).skip(y).take(h) {
        data.extend_from_slice(&row[x..x + w]);
    }
    for plane in 0..2 {
        for row in nv12[luma..luma + luma / 2].chunks_exact(sw).skip(y / 2).take(ch) {
            data.extend((0..cw).map(|i| row[(x / 2 + i) * 2 + plane]));
        }
    }
    Ok(VideoFrame {
        width: w as u32,
        height: h as u32,
        format: crate::core::PixelFormat::Yuv420P,
        data,
        stride: w as u32,
    })
}
