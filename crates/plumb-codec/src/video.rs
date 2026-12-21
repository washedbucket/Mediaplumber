//! Video processing: decoding and encoding through codecs, scaling, pixel format conversion and adjustments.

use crate::codec::{Decoder, Encoder};
use crate::core::{CodecParameters, Frame, FrameData, Packet, PixelFormat, Result, VideoFrame};

pub struct VideoProcessor {
    decoder: Option<Box<dyn Decoder>>,
    encoder: Option<Box<dyn Encoder>>,
    width: u32,
    height: u32,
    pixel_format: PixelFormat,
}

impl VideoProcessor {
    pub fn new(width: u32, height: u32, pixel_format: PixelFormat) -> Self {
        Self { decoder: None, encoder: None, width, height, pixel_format }
    }

    pub fn width(&self) -> u32 {
        self.width
    }
    pub fn height(&self) -> u32 {
        self.height
    }
    pub fn pixel_format(&self) -> PixelFormat {
        self.pixel_format
    }

    #[allow(clippy::field_reassign_with_default)]
    pub fn set_decoder(&mut self, decoder: Box<dyn Decoder>) -> Result<()> {
        let mut params = CodecParameters::default();
        params.width = Some(self.width);
        params.height = Some(self.height);

        let mut decoder = decoder;
        decoder.open(&params)?;
        self.decoder = Some(decoder);
        Ok(())
    }

    #[allow(clippy::field_reassign_with_default)]
    pub fn set_encoder(&mut self, encoder: Box<dyn Encoder>) -> Result<()> {
        let mut params = CodecParameters::default();
        params.width = Some(self.width);
        params.height = Some(self.height);

        let mut encoder = encoder;
        encoder.open(&params)?;
        self.encoder = Some(encoder);
        Ok(())
    }

    pub fn decode_packet(&mut self, packet: &Packet) -> Result<Frame> {
        let decoder =
            self.decoder.as_mut().ok_or_else(|| crate::core::MediaError::Codec("No decoder set".to_string()))?;
        decoder.decode(packet)
    }

    pub fn encode_frame(&mut self, frame: &Frame) -> Result<Packet> {
        let encoder =
            self.encoder.as_mut().ok_or_else(|| crate::core::MediaError::Codec("No encoder set".to_string()))?;
        encoder.encode(frame)
    }

    /// Scales with a Lanczos-3 filter (anti-aliased when shrinking); see `scale::scale` for the other filters.
    pub fn resize_frame(&self, frame: &VideoFrame, new_width: u32, new_height: u32) -> Result<VideoFrame> {
        crate::scale::scale(frame, new_width, new_height, crate::scale::Filter::Lanczos)
    }

    pub fn convert_pixel_format(&self, frame: &VideoFrame, target_format: PixelFormat) -> Result<VideoFrame> {
        if frame.format == target_format {
            return Ok(frame.clone());
        }

        let pixels = (frame.width * frame.height) as usize;
        let size = if target_format == PixelFormat::Yuv420P {
            pixels + 2 * (frame.width.div_ceil(2) * frame.height.div_ceil(2)) as usize
        } else {
            pixels * target_format.bytes_per_pixel() as usize
        };
        let mut new_data = vec![0u8; size];

        match (frame.format, target_format) {
            (PixelFormat::Rgb24, PixelFormat::Bgr24) => {
                for i in (0..frame.data.len()).step_by(3) {
                    new_data[i] = frame.data[i + 2];
                    new_data[i + 1] = frame.data[i + 1];
                    new_data[i + 2] = frame.data[i];
                }
            }
            (PixelFormat::Bgr24, PixelFormat::Rgb24) => {
                for i in (0..frame.data.len()).step_by(3) {
                    new_data[i] = frame.data[i + 2];
                    new_data[i + 1] = frame.data[i + 1];
                    new_data[i + 2] = frame.data[i];
                }
            }
            (PixelFormat::Yuv420P, PixelFormat::Rgb24) => {
                self.yuv420p_to_rgb24(frame, &mut new_data)?;
            }
            (PixelFormat::Rgb24, PixelFormat::Yuv420P) => {
                self.rgb24_to_yuv420p(frame, &mut new_data)?;
            }
            _ => {
                return Err(crate::core::MediaError::Format(format!(
                    "Unsupported pixel format conversion: {:?} to {:?}",
                    frame.format, target_format
                )));
            }
        }

        Ok(VideoFrame {
            width: frame.width,
            height: frame.height,
            format: target_format,
            data: new_data,
            stride: frame.width * target_format.bytes_per_pixel(),
        })
    }

    fn yuv420p_to_rgb24(&self, frame: &VideoFrame, output: &mut [u8]) -> Result<()> {
        let rgb =
            plumb_scale::scale::to_rgb(frame, plumb_scale::scale::Matrix::Bt601, plumb_scale::scale::Range::Full)?;
        output.copy_from_slice(&rgb);
        Ok(())
    }

    fn rgb24_to_yuv420p(&self, frame: &VideoFrame, output: &mut [u8]) -> Result<()> {
        let width = frame.width as usize;
        let height = frame.height as usize;

        let (y_plane, rest) = output.split_at_mut(width * height);
        let (u_plane, v_plane) = rest.split_at_mut(width * height / 4);

        for y in 0..height {
            for x in 0..width {
                let idx = y * width + x;
                let rgb_idx = idx * 3;

                let r = frame.data[rgb_idx] as f32;
                let g = frame.data[rgb_idx + 1] as f32;
                let b = frame.data[rgb_idx + 2] as f32;

                let y_val = (0.299 * r + 0.587 * g + 0.114 * b) as u8;
                y_plane[idx] = y_val;

                if y % 2 == 0 && x % 2 == 0 {
                    let uv_idx = (y / 2) * (width / 2) + (x / 2);
                    let u_val = ((-0.169 * r - 0.331 * g + 0.500 * b) + 128.0) as u8;
                    let v_val = ((0.500 * r - 0.419 * g - 0.081 * b) + 128.0) as u8;
                    u_plane[uv_idx] = u_val;
                    v_plane[uv_idx] = v_val;
                }
            }
        }

        Ok(())
    }

    pub fn apply_brightness(&self, frame: &VideoFrame, brightness: i16) -> VideoFrame {
        let mut new_data = frame.data.clone();

        for byte in &mut new_data {
            let value = (*byte as i16 + brightness).clamp(0, 255);
            *byte = value as u8;
        }

        VideoFrame { data: new_data, ..frame.clone() }
    }

    pub fn apply_contrast(&self, frame: &VideoFrame, contrast: f32) -> VideoFrame {
        let mut new_data = frame.data.clone();
        let factor = (259.0 * (contrast + 255.0)) / (255.0 * (259.0 - contrast));

        for byte in &mut new_data {
            let value = (factor * (*byte as f32 - 128.0) + 128.0).clamp(0.0, 255.0) as u8;
            *byte = value;
        }

        VideoFrame { data: new_data, ..frame.clone() }
    }

    pub fn crop_frame(&self, frame: &VideoFrame, x: u32, y: u32, width: u32, height: u32) -> Result<VideoFrame> {
        if x + width > frame.width || y + height > frame.height {
            return Err(crate::core::MediaError::InvalidData("Crop region out of bounds".to_string()));
        }

        let bytes_per_pixel = frame.format.bytes_per_pixel();
        let mut new_data = vec![0u8; (width * height * bytes_per_pixel) as usize];

        for row in 0..height {
            let src_start = ((y + row) * frame.width + x) as usize * bytes_per_pixel as usize;
            let dst_start = (row * width) as usize * bytes_per_pixel as usize;
            let copy_len = (width * bytes_per_pixel) as usize;

            if src_start + copy_len <= frame.data.len() && dst_start + copy_len <= new_data.len() {
                new_data[dst_start..dst_start + copy_len].copy_from_slice(&frame.data[src_start..src_start + copy_len]);
            }
        }

        Ok(VideoFrame { width, height, format: frame.format, data: new_data, stride: width * bytes_per_pixel })
    }
}

pub struct VideoBuffer {
    frames: Vec<VideoFrame>,
    width: u32,
    height: u32,
    pixel_format: PixelFormat,
}

impl VideoBuffer {
    pub fn new(width: u32, height: u32, pixel_format: PixelFormat) -> Self {
        Self { frames: Vec::new(), width, height, pixel_format }
    }

    pub fn width(&self) -> u32 {
        self.width
    }
    pub fn height(&self) -> u32 {
        self.height
    }
    pub fn pixel_format(&self) -> PixelFormat {
        self.pixel_format
    }

    pub fn push_frame(&mut self, frame: VideoFrame) {
        self.frames.push(frame);
    }

    pub fn get_frame(&self, index: usize) -> Option<&VideoFrame> {
        self.frames.get(index)
    }

    pub fn len(&self) -> usize {
        self.frames.len()
    }

    pub fn is_empty(&self) -> bool {
        self.frames.is_empty()
    }

    pub fn clear(&mut self) {
        self.frames.clear();
    }

    pub fn to_frame(&self, stream_index: usize, index: usize) -> Option<Frame> {
        self.frames.get(index).map(|frame| Frame {
            stream_index,
            data: FrameData::Video(frame.clone()),
            pts: None,
            duration: None,
        })
    }
}
