//! Picture scaling and colour conversion in the manner of FFmpeg's swscale: separable filters (nearest, bilinear,
//! bicubic, Lanczos-3 and area averaging) with precomputed per-pixel taps, applied per plane, and YUV <-> RGB with
//! BT.601, BT.709 or BT.2020 coefficients in limited (TV) or full (PC) range. Planar YUV frames keep their planes
//! one after another (Y, then U, then V) with no padding, as the rest of the framework does.

use crate::core::{MediaError, PixelFormat, Result, VideoFrame};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Filter {
    Nearest,
    Bilinear,
    Bicubic,
    Lanczos,
    Area,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Matrix {
    Bt601,
    Bt709,
    Bt2020,
}

impl Matrix {
    /// The luma weights (Kr, Kb).
    fn k(self) -> (f32, f32) {
        match self {
            Matrix::Bt601 => (0.299, 0.114),
            Matrix::Bt709 => (0.2126, 0.0722),
            Matrix::Bt2020 => (0.2627, 0.0593),
        }
    }

    /// FFmpeg's choice when nothing says otherwise: BT.709 for HD and larger, BT.601 below.
    pub fn for_size(width: u32, height: u32) -> Matrix {
        if width >= 1280 || height > 576 { Matrix::Bt709 } else { Matrix::Bt601 }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Range {
    /// Y in 16..=235, chroma in 16..=240.
    Limited,
    /// Every channel in 0..=255.
    Full,
}

/// Taps for one output position: the first source index and the weights from there on.
struct Taps {
    start: Vec<i32>,
    weights: Vec<f32>,
    width: usize,
}

fn kernel(filter: Filter, x: f32) -> f32 {
    let x = x.abs();
    match filter {
        Filter::Nearest => {
            if x < 0.5 {
                1.0
            } else {
                0.0
            }
        }
        Filter::Bilinear | Filter::Area => {
            if x < 1.0 {
                1.0 - x
            } else {
                0.0
            }
        }
        Filter::Bicubic => {
            // Catmull-Rom (a = -0.5), as swscale's default bicubic.
            let a = -0.5;
            if x < 1.0 {
                (a + 2.0) * x * x * x - (a + 3.0) * x * x + 1.0
            } else if x < 2.0 {
                a * x * x * x - 5.0 * a * x * x + 8.0 * a * x - 4.0 * a
            } else {
                0.0
            }
        }
        Filter::Lanczos => {
            if x < 1e-6 {
                1.0
            } else if x < 3.0 {
                let p = std::f32::consts::PI * x;
                3.0 * p.sin() * (p / 3.0).sin() / (p * p)
            } else {
                0.0
            }
        }
    }
}

fn support(filter: Filter) -> f32 {
    match filter {
        Filter::Nearest => 0.5,
        Filter::Bilinear | Filter::Area => 1.0,
        Filter::Bicubic => 2.0,
        Filter::Lanczos => 3.0,
    }
}

fn taps(src: usize, dst: usize, filter: Filter) -> Taps {
    let scale = src as f32 / dst as f32;
    // When shrinking, widen the kernel so every source pixel contributes (anti-aliasing); area does this exactly.
    let stretch = if scale > 1.0 && filter != Filter::Nearest { scale } else { 1.0 };
    let radius = support(filter) * stretch;
    let width = (radius * 2.0).ceil() as usize + 1;
    let mut start = Vec::with_capacity(dst);
    let mut weights = vec![0f32; dst * width];
    for o in 0..dst {
        let center = (o as f32 + 0.5) * scale - 0.5;
        let first = (center - radius).floor() as i32 + 1;
        let mut sum = 0.0;
        for k in 0..width {
            let i = first + k as i32;
            let w = if filter == Filter::Nearest {
                if i == (center + 0.5).floor() as i32 { 1.0 } else { 0.0 }
            } else if filter == Filter::Area && scale > 1.0 {
                // The overlap of the source pixel with the output pixel's footprint.
                let lo = (o as f32) * scale;
                let hi = lo + scale;
                ((hi.min(i as f32 + 1.0)) - lo.max(i as f32)).max(0.0)
            } else {
                kernel(filter, (i as f32 - center) / stretch)
            };
            weights[o * width + k] = w;
            sum += w;
        }
        if sum.abs() > 1e-6 {
            for k in 0..width {
                weights[o * width + k] /= sum;
            }
        }
        start.push(first);
    }
    Taps { start, weights, width }
}

/// Scales one 8-bit plane (`channels` interleaved values per pixel).
pub fn scale_plane(src: &[u8], sw: usize, sh: usize, channels: usize, dw: usize, dh: usize, filter: Filter) -> Vec<u8> {
    if sw == dw && sh == dh {
        return src[..sw * sh * channels].to_vec();
    }
    let hx = taps(sw, dw, filter);
    let hy = taps(sh, dh, filter);
    // Opt in: for one picture the trip to the GPU and back can cost more than it saves.
    #[cfg(not(target_family = "wasm"))]
    if let Some(gpu) = std::env::var("MEDIAPLUMBER_GPU").is_ok_and(|v| v == "1").then(plumb_gpu::shared).flatten() {
        let across = plumb_gpu::Taps { start: &hx.start, weights: &hx.weights, width: hx.width };
        let down = plumb_gpu::Taps { start: &hy.start, weights: &hy.weights, width: hy.width };
        match gpu.scale(src, [sw, sh, channels], [dw, dh], &across, &down) {
            Ok(out) => return out,
            Err(e) => eprintln!("GPU: {e}; scaling on the processor"),
        }
    }
    // Horizontal pass into floats, then vertical pass into bytes.
    let mut mid = vec![0f32; dw * sh * channels];
    par_rows(&mut mid, dw * channels, |y, line| {
        plumb_simd::run(|| {
            let row = &src[y * sw * channels..(y + 1) * sw * channels];
            for (x, pixel) in line.chunks_exact_mut(channels).enumerate() {
                let first = hx.start[x];
                for (k, &w) in hx.weights[x * hx.width..(x + 1) * hx.width].iter().enumerate() {
                    if w != 0.0 {
                        let i = (first + k as i32).clamp(0, sw as i32 - 1) as usize;
                        for (acc, &value) in pixel.iter_mut().zip(&row[i * channels..(i + 1) * channels]) {
                            *acc += f32::from(value) * w;
                        }
                    }
                }
            }
        })
    });
    let mut out = vec![0u8; dw * dh * channels];
    par_rows(&mut out, dw * channels, |y, line| {
        plumb_simd::run(|| {
            let first = hy.start[y];
            let mut sum = vec![0f32; line.len()];
            for (k, &w) in hy.weights[y * hy.width..(y + 1) * hy.width].iter().enumerate() {
                if w != 0.0 {
                    let j = (first + k as i32).clamp(0, sh as i32 - 1) as usize;
                    for (acc, &value) in sum.iter_mut().zip(&mid[j * line.len()..(j + 1) * line.len()]) {
                        *acc += value * w;
                    }
                }
            }
            for (byte, acc) in line.iter_mut().zip(sum) {
                *byte = (acc + 0.5).clamp(0.0, 255.0) as u8;
            }
        })
    });
    out
}

/// Calls `f(row, its slice)` for every `width`-long row of `out`, spread over the processor's cores when there is
/// enough work to pay for starting threads.
fn par_rows<T: Send>(out: &mut [T], width: usize, f: impl Fn(usize, &mut [T]) + Sync) {
    let threads = std::thread::available_parallelism().map_or(1, |n| n.get());
    let rows = out.len() / width.max(1);
    if threads == 1 || out.len() < 1 << 17 {
        out.chunks_mut(width.max(1)).enumerate().for_each(|(y, row)| f(y, row));
        return;
    }
    let band = rows.div_ceil(threads).max(1);
    std::thread::scope(|scope| {
        for (index, part) in out.chunks_mut(band * width).enumerate() {
            let f = &f;
            scope.spawn(move || part.chunks_mut(width).enumerate().for_each(|(y, row)| f(index * band + y, row)));
        }
    });
}

/// The chroma subsampling of a planar format, as (horizontal, vertical) shifts.
fn chroma_shift(format: PixelFormat) -> Option<(u32, u32)> {
    match format {
        PixelFormat::Yuv420P => Some((1, 1)),
        PixelFormat::Yuv422P => Some((1, 0)),
        PixelFormat::Yuv444P => Some((0, 0)),
        _ => None,
    }
}

fn packed_channels(format: PixelFormat) -> Option<usize> {
    match format {
        PixelFormat::Rgb24 | PixelFormat::Bgr24 => Some(3),
        PixelFormat::Rgba | PixelFormat::Argb => Some(4),
        PixelFormat::Gray8 => Some(1),
        _ => None,
    }
}

/// The byte size of a frame in a format, planes included.
pub fn frame_size(format: PixelFormat, width: u32, height: u32) -> usize {
    let (w, h) = (width as usize, height as usize);
    if let Some((sx, sy)) = chroma_shift(format) {
        let (cw, ch) = (w.div_ceil(1 << sx), h.div_ceil(1 << sy));
        w * h + 2 * cw * ch
    } else if format == PixelFormat::Gray16 {
        w * h * 2
    } else {
        w * h * packed_channels(format).unwrap_or(3)
    }
}

/// Scales a frame to a new size in the same format.
pub fn scale(frame: &VideoFrame, width: u32, height: u32, filter: Filter) -> Result<VideoFrame> {
    if width == 0 || height == 0 {
        return Err(MediaError::Codec("the target size must not be zero".into()));
    }
    let (sw, sh, dw, dh) = (frame.width as usize, frame.height as usize, width as usize, height as usize);
    if frame.data.len() < frame_size(frame.format, frame.width, frame.height) {
        return Err(MediaError::Codec("the frame is smaller than its size says".into()));
    }
    let data = if let Some((sx, sy)) = chroma_shift(frame.format) {
        let (scw, sch) = (sw.div_ceil(1 << sx), sh.div_ceil(1 << sy));
        let (dcw, dch) = (dw.div_ceil(1 << sx), dh.div_ceil(1 << sy));
        let y = &frame.data[..sw * sh];
        let u = &frame.data[sw * sh..sw * sh + scw * sch];
        let v = &frame.data[sw * sh + scw * sch..sw * sh + 2 * scw * sch];
        let mut out = scale_plane(y, sw, sh, 1, dw, dh, filter);
        out.extend(scale_plane(u, scw, sch, 1, dcw, dch, filter));
        out.extend(scale_plane(v, scw, sch, 1, dcw, dch, filter));
        out
    } else if let Some(c) = packed_channels(frame.format) {
        scale_plane(&frame.data, sw, sh, c, dw, dh, filter)
    } else {
        return Err(MediaError::Codec(format!("scaling {:?} is not supported", frame.format)));
    };
    let stride = if chroma_shift(frame.format).is_some() {
        width
    } else {
        width * packed_channels(frame.format).unwrap_or(1) as u32
    };
    Ok(VideoFrame { width, height, format: frame.format, data, stride })
}

fn coefficients(matrix: Matrix, range: Range) -> ([f32; 9], f32, f32, f32) {
    let (kr, kb) = matrix.k();
    let kg = 1.0 - kr - kb;
    // RGB -> Y'CbCr (Y in 0..1, Cb/Cr in -0.5..0.5).
    let m = [
        kr,
        kg,
        kb,
        -0.5 * kr / (1.0 - kb),
        -0.5 * kg / (1.0 - kb),
        0.5,
        0.5,
        -0.5 * kg / (1.0 - kr),
        -0.5 * kb / (1.0 - kr),
    ];
    match range {
        Range::Limited => (m, 16.0, 219.0, 224.0),
        Range::Full => (m, 0.0, 255.0, 255.0),
    }
}

/// Converts between pixel formats. Chroma is averaged when subsampling and interpolated when upsampling.
pub fn convert(frame: &VideoFrame, target: PixelFormat, matrix: Matrix, range: Range) -> Result<VideoFrame> {
    if frame.format == target {
        return Ok(frame.clone());
    }
    let rgb = to_rgb(frame, matrix, range)?;
    let (w, h) = (frame.width as usize, frame.height as usize);
    let data = match target {
        PixelFormat::Rgb24 => rgb,
        PixelFormat::Bgr24 => rgb.as_chunks::<3>().0.iter().flat_map(|p| [p[2], p[1], p[0]]).collect(),
        PixelFormat::Rgba => rgb.as_chunks::<3>().0.iter().flat_map(|p| [p[0], p[1], p[2], 255]).collect(),
        PixelFormat::Argb => rgb.as_chunks::<3>().0.iter().flat_map(|p| [255, p[0], p[1], p[2]]).collect(),
        PixelFormat::Gray8 => {
            let (kr, kb) = matrix.k();
            rgb.as_chunks::<3>()
                .0
                .iter()
                .map(|p| {
                    (kr * p[0] as f32 + (1.0 - kr - kb) * p[1] as f32 + kb * p[2] as f32).round().clamp(0.0, 255.0)
                        as u8
                })
                .collect()
        }
        PixelFormat::Yuv420P | PixelFormat::Yuv422P | PixelFormat::Yuv444P => {
            let (m, off, ys, cs) = coefficients(matrix, range);
            let (sx, sy) = chroma_shift(target).unwrap_or((0, 0));
            let (cw, ch) = (w.div_ceil(1 << sx), h.div_ceil(1 << sy));
            let mut out = vec![0u8; w * h + 2 * cw * ch];
            let (luma, chroma) = out.split_at_mut(w * h);
            let value = |at: usize, row: usize| {
                let [r, g, b] = [rgb[at * 3], rgb[at * 3 + 1], rgb[at * 3 + 2]].map(|c| f32::from(c) / 255.0);
                m[row] * r + m[row + 1] * g + m[row + 2] * b
            };
            par_rows(luma, w, |y, line| {
                for (x, byte) in line.iter_mut().enumerate() {
                    *byte = (off + ys * value(y * w + x, 0) + 0.5).clamp(0.0, 255.0) as u8;
                }
            });
            // The U plane's rows, then the V plane's.
            par_rows(chroma, cw, |row, line| {
                let (cy, first) = (row % ch, if row < ch { 3 } else { 6 });
                for (cx, byte) in line.iter_mut().enumerate() {
                    let (mut sum, mut n) = (0.0, 0.0);
                    for dy in 0..(1 << sy) {
                        for dx in 0..(1 << sx) {
                            let (x, y) = ((cx << sx) + dx, (cy << sy) + dy);
                            if x < w && y < h {
                                sum += value(y * w + x, first);
                                n += 1.0;
                            }
                        }
                    }
                    *byte = (128.0 + cs * sum / n + 0.5).clamp(0.0, 255.0) as u8;
                }
            });
            out
        }
        PixelFormat::Gray16 => rgb
            .as_chunks::<3>()
            .0
            .iter()
            .flat_map(|p| {
                let v = ((p[0] as u32 * 299 + p[1] as u32 * 587 + p[2] as u32 * 114) / 1000) as u16 * 257;
                v.to_le_bytes()
            })
            .collect(),
    };
    let stride = match target {
        PixelFormat::Yuv420P | PixelFormat::Yuv422P | PixelFormat::Yuv444P | PixelFormat::Gray8 => frame.width,
        PixelFormat::Gray16 => frame.width * 2,
        _ => frame.width * packed_channels(target).unwrap_or(3) as u32,
    };
    Ok(VideoFrame { width: frame.width, height: frame.height, format: target, data, stride })
}

/// Any supported frame as packed RGB24.
pub fn to_rgb(frame: &VideoFrame, matrix: Matrix, range: Range) -> Result<Vec<u8>> {
    let (w, h) = (frame.width as usize, frame.height as usize);
    if frame.data.len() < frame_size(frame.format, frame.width, frame.height) {
        return Err(MediaError::Codec("the frame is smaller than its size says".into()));
    }
    Ok(match frame.format {
        PixelFormat::Rgb24 => frame.data[..w * h * 3].to_vec(),
        PixelFormat::Bgr24 => {
            frame.data[..w * h * 3].as_chunks::<3>().0.iter().flat_map(|p| [p[2], p[1], p[0]]).collect()
        }
        PixelFormat::Rgba => {
            frame.data[..w * h * 4].as_chunks::<4>().0.iter().flat_map(|p| [p[0], p[1], p[2]]).collect()
        }
        PixelFormat::Argb => {
            frame.data[..w * h * 4].as_chunks::<4>().0.iter().flat_map(|p| [p[1], p[2], p[3]]).collect()
        }
        PixelFormat::Gray8 => frame.data[..w * h].iter().flat_map(|&v| [v, v, v]).collect(),
        PixelFormat::Gray16 => frame.data[..w * h * 2]
            .as_chunks::<2>()
            .0
            .iter()
            .flat_map(|p| {
                let v = (u16::from_le_bytes([p[0], p[1]]) >> 8) as u8;
                [v, v, v]
            })
            .collect(),
        PixelFormat::Yuv420P | PixelFormat::Yuv422P | PixelFormat::Yuv444P => {
            let (sx, sy) = chroma_shift(frame.format).unwrap_or((0, 0));
            let (cw, ch) = (w.div_ceil(1 << sx), h.div_ceil(1 << sy));
            let (kr, kb) = matrix.k();
            let kg = 1.0 - kr - kb;
            let (off, ys, cs) = match range {
                Range::Limited => (16.0, 219.0, 224.0),
                Range::Full => (0.0, 255.0, 255.0),
            };
            #[cfg(not(target_family = "wasm"))]
            if let Some(gpu) =
                std::env::var("MEDIAPLUMBER_GPU").is_ok_and(|v| v == "1").then(plumb_gpu::shared).flatten()
            {
                let (luma, chroma) = frame.data[..w * h + 2 * cw * ch].split_at(w * h);
                let (u, v) = chroma.split_at(cw * ch);
                match gpu.planes_to_rgb([luma, u, v], [w, h], [sx, sy], [off, ys, cs, kr, kb]) {
                    Ok(rgb) => return Ok(rgb),
                    Err(e) => eprintln!("GPU: {e}; converting on the processor"),
                }
            }
            // Upsample chroma with bilinear filtering so edges do not step.
            let u = scale_plane(&frame.data[w * h..w * h + cw * ch], cw, ch, 1, w, h, Filter::Bilinear);
            let v = scale_plane(&frame.data[w * h + cw * ch..w * h + 2 * cw * ch], cw, ch, 1, w, h, Filter::Bilinear);
            let mut out = vec![0u8; w * h * 3];
            par_rows(&mut out, w * 3, |row, line| {
                for (x, pixel) in line.as_chunks_mut::<3>().0.iter_mut().enumerate() {
                    let i = row * w + x;
                    let y = (frame.data[i] as f32 - off) / ys;
                    let pb = (u[i] as f32 - 128.0) / cs;
                    let pr = (v[i] as f32 - 128.0) / cs;
                    let r = y + 2.0 * (1.0 - kr) * pr;
                    let b = y + 2.0 * (1.0 - kb) * pb;
                    let g = (y - kr * r - kb * b) / kg;
                    // Truncating a clamped value plus a half rounds it, without the call `round` costs.
                    pixel.copy_from_slice(&[r, g, b].map(|c| (c * 255.0 + 0.5).clamp(0.0, 255.0) as u8));
                }
            });
            out
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rgb_frame(w: u32, h: u32, f: impl Fn(u32, u32) -> [u8; 3]) -> VideoFrame {
        let mut data = Vec::new();
        for y in 0..h {
            for x in 0..w {
                data.extend(f(x, y));
            }
        }
        VideoFrame { width: w, height: h, format: PixelFormat::Rgb24, data, stride: w * 3 }
    }

    #[test]
    fn a_flat_picture_stays_flat_at_every_size_and_filter() {
        let f = rgb_frame(17, 9, |_, _| [200, 100, 50]);
        for filter in [Filter::Nearest, Filter::Bilinear, Filter::Bicubic, Filter::Lanczos, Filter::Area] {
            for (w, h) in [(5, 3), (40, 21), (17, 9)] {
                let out = scale(&f, w, h, filter).unwrap();
                assert!(out.data.as_chunks::<3>().0.iter().all(|p| *p == [200, 100, 50]), "{filter:?} {w}x{h}");
            }
        }
    }

    #[test]
    fn rgb_survives_a_trip_through_yuv444_in_both_ranges() {
        let f = rgb_frame(16, 16, |x, y| [(x * 15) as u8, (y * 15) as u8, ((x + y) * 7) as u8]);
        for range in [Range::Limited, Range::Full] {
            for matrix in [Matrix::Bt601, Matrix::Bt709, Matrix::Bt2020] {
                let yuv = convert(&f, PixelFormat::Yuv444P, matrix, range).unwrap();
                let back = convert(&yuv, PixelFormat::Rgb24, matrix, range).unwrap();
                let worst = f.data.iter().zip(&back.data).map(|(a, b)| (*a as i32 - *b as i32).abs()).max().unwrap();
                assert!(worst <= 3, "{matrix:?} {range:?}: off by {worst}");
            }
        }
    }

    #[test]
    fn yuv420_scales_every_plane() {
        let f = rgb_frame(32, 18, |x, _| [(x * 8) as u8, 80, 160]);
        let yuv = convert(&f, PixelFormat::Yuv420P, Matrix::Bt709, Range::Limited).unwrap();
        let small = scale(&yuv, 16, 9, Filter::Lanczos).unwrap();
        assert_eq!(small.data.len(), frame_size(PixelFormat::Yuv420P, 16, 9));
    }
}
