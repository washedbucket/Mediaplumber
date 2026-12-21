//! YUV4MPEG2 (.y4m), the raw video format FFmpeg and encoders exchange: a text header and uncompressed frames.

use crate::core::{MediaError, PixelFormat, Result, VideoFrame};
use crate::scale::frame_size;

#[derive(Debug, Clone, PartialEq)]
pub struct Y4m {
    pub width: u32,
    pub height: u32,
    pub fps_num: u32,
    pub fps_den: u32,
    pub format: PixelFormat,
    pub frames: Vec<VideoFrame>,
}

fn err(s: &str) -> MediaError {
    MediaError::Format(format!("Y4M: {s}"))
}

pub fn read(data: &[u8]) -> Result<Y4m> {
    let end = data.iter().position(|b| *b == b'\n').ok_or_else(|| err("no header"))?;
    let header = std::str::from_utf8(&data[..end]).map_err(|_| err("header is not text"))?;
    let mut parts = header.split(' ');
    if parts.next() != Some("YUV4MPEG2") {
        return Err(err("not a YUV4MPEG2 file"));
    }
    let (mut width, mut height, mut fps_num, mut fps_den, mut format) = (0, 0, 25, 1, PixelFormat::Yuv420P);
    for p in parts {
        let (tag, value) = p.split_at(1.min(p.len()));
        match tag {
            "W" => width = value.parse().map_err(|_| err("bad width"))?,
            "H" => height = value.parse().map_err(|_| err("bad height"))?,
            "F" => {
                let (a, b) = value.split_once(':').ok_or_else(|| err("bad frame rate"))?;
                fps_num = a.parse().map_err(|_| err("bad frame rate"))?;
                fps_den = b.parse().map_err(|_| err("bad frame rate"))?;
            }
            "C" => {
                format = match value {
                    v if v.starts_with("420") => PixelFormat::Yuv420P,
                    "422" => PixelFormat::Yuv422P,
                    "444" => PixelFormat::Yuv444P,
                    "mono" => PixelFormat::Gray8,
                    other => return Err(err(&format!("colour space {other} is not supported"))),
                }
            }
            _ => {}
        }
    }
    if width == 0 || height == 0 {
        return Err(err("missing size"));
    }
    let size = frame_size(format, width, height);
    let mut frames = Vec::new();
    let mut at = end + 1;
    while at < data.len() {
        let line = data[at..].iter().position(|b| *b == b'\n').ok_or_else(|| err("frame header ends early"))?;
        if !data[at..].starts_with(b"FRAME") {
            return Err(err("expected FRAME"));
        }
        at += line + 1;
        let body = data.get(at..at + size).ok_or_else(|| err("frame ends early"))?;
        frames.push(VideoFrame { width, height, format, data: body.to_vec(), stride: width });
        at += size;
    }
    Ok(Y4m { width, height, fps_num, fps_den, format, frames })
}

pub fn write(video: &Y4m) -> Result<Vec<u8>> {
    let tag = match video.format {
        PixelFormat::Yuv420P => "420jpeg",
        PixelFormat::Yuv422P => "422",
        PixelFormat::Yuv444P => "444",
        PixelFormat::Gray8 => "mono",
        _ => return Err(err("Y4M holds planar YUV or grey frames")),
    };
    let size = frame_size(video.format, video.width, video.height);
    let mut out =
        format!("YUV4MPEG2 W{} H{} F{}:{} Ip A1:1 C{}\n", video.width, video.height, video.fps_num, video.fps_den, tag)
            .into_bytes();
    out.reserve_exact(video.frames.len() * (size + 6));
    for f in &video.frames {
        if f.data.len() < size || f.width != video.width || f.height != video.height || f.format != video.format {
            return Err(err("a frame does not match the stream"));
        }
        out.extend_from_slice(b"FRAME\n");
        out.extend_from_slice(&f.data[..size]);
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn frames_round_trip() {
        let size = frame_size(PixelFormat::Yuv420P, 8, 6);
        let frames = (0..3)
            .map(|i| VideoFrame {
                width: 8,
                height: 6,
                format: PixelFormat::Yuv420P,
                data: vec![i as u8 * 40; size],
                stride: 8,
            })
            .collect();
        let v = Y4m { width: 8, height: 6, fps_num: 30000, fps_den: 1001, format: PixelFormat::Yuv420P, frames };
        assert_eq!(read(&write(&v).unwrap()).unwrap(), v);
    }
}
