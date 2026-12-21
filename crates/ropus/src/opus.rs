//! Packet layer: table of contents, frame packing codes 0 to 3 (also self-delimited, for multistream), frame decoding in SILK, hybrid and CELT mode, redundancy frames with the 2.5 ms cross fades, and mode switching.

use crate::celt::decoder::CeltDecoder;
use crate::rc::RangeDecoder;
use crate::silk::decoder::SilkDecoder;

pub const OPUS_OK: i32 = 0;
pub const OPUS_APPLICATION_AUDIO: i32 = 2049;
const BAD_ARG: i32 = -1;
const INVALID_PACKET: i32 = -4;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Mode {
    Silk,
    Hybrid,
    Celt,
}

#[derive(Debug, Clone, Copy)]
pub(crate) struct Toc {
    pub mode: Mode,
    pub bandwidth: usize,
    pub frame_samples: usize,
    pub stereo: bool,
    pub code: u8,
}

pub(crate) fn parse_toc(b: u8) -> Toc {
    let config = usize::from(b >> 3);
    let stereo = b & 4 != 0;
    let code = b & 3;
    let (mode, bandwidth, frame_samples) = match config {
        0..=11 => (Mode::Silk, config / 4, [480, 960, 1920, 2880][config & 3]),
        12..=15 => (Mode::Hybrid, 3 + (config - 12) / 2, if config & 1 == 0 { 480 } else { 960 }),
        _ => (Mode::Celt, [0, 2, 3, 4][(config - 16) / 4], [120, 240, 480, 960][config & 3]),
    };
    Toc { mode, bandwidth, frame_samples, stereo, code }
}

pub(crate) fn parse_packet(data: &[u8], self_delimited: bool) -> Result<(Toc, Vec<&[u8]>, usize), i32> {
    if data.is_empty() {
        return Err(INVALID_PACKET);
    }
    let toc = parse_toc(data[0]);
    let mut at = 1usize;
    let size_at = |at: &mut usize| -> Result<usize, i32> {
        let b0 = *data.get(*at).ok_or(INVALID_PACKET)? as usize;
        *at += 1;
        if b0 < 252 {
            Ok(b0)
        } else {
            let b1 = *data.get(*at).ok_or(INVALID_PACKET)? as usize;
            *at += 1;
            Ok(4 * b1 + b0)
        }
    };
    let mut sizes: Vec<usize> = Vec::new();
    let mut end = data.len();
    let mut pad_total = 0usize;
    match toc.code {
        0 => {
            if self_delimited {
                sizes.push(size_at(&mut at)?);
            } else {
                sizes.push(data.len() - 1);
            }
        }
        1 => {
            if self_delimited {
                let s = size_at(&mut at)?;
                sizes = vec![s, s];
            } else {
                let rest = data.len() - 1;
                if !rest.is_multiple_of(2) {
                    return Err(INVALID_PACKET);
                }
                sizes = vec![rest / 2, rest / 2];
            }
        }
        2 => {
            let first = size_at(&mut at)?;
            sizes.push(first);
            if self_delimited {
                sizes.push(size_at(&mut at)?);
            } else {
                let used = at + first;
                if used > data.len() {
                    return Err(INVALID_PACKET);
                }
                sizes.push(data.len() - used);
            }
        }
        _ => {
            let header = *data.get(at).ok_or(INVALID_PACKET)?;
            at += 1;
            let count = usize::from(header & 0x3F);
            let vbr = header & 0x80 != 0;
            let padded = header & 0x40 != 0;
            if count == 0 || count > 48 {
                return Err(INVALID_PACKET);
            }
            let mut pad = 0usize;
            if padded {
                loop {
                    let p = *data.get(at).ok_or(INVALID_PACKET)? as usize;
                    at += 1;
                    if p == 255 {
                        pad += 254;
                    } else {
                        pad += p;
                        break;
                    }
                }
            }
            end = data.len().checked_sub(pad).ok_or(INVALID_PACKET)?;
            pad_total = pad;
            if vbr {
                for _ in 0..count - 1 {
                    sizes.push(size_at(&mut at)?);
                }
                if self_delimited {
                    sizes.push(size_at(&mut at)?);
                } else {
                    let used: usize = sizes.iter().sum();
                    if at + used > end {
                        return Err(INVALID_PACKET);
                    }
                    sizes.push(end - at - used);
                }
            } else if self_delimited {
                let s = size_at(&mut at)?;
                sizes = vec![s; count];
            } else {
                let total = end.saturating_sub(at);
                if !total.is_multiple_of(count) {
                    return Err(INVALID_PACKET);
                }
                sizes = vec![total / count; count];
            }
        }
    }
    let mut frames = Vec::with_capacity(sizes.len());
    for sz in &sizes {
        if at + sz > data.len() {
            return Err(INVALID_PACKET);
        }
        frames.push(&data[at..at + sz]);
        at += sz;
    }
    let consumed = if self_delimited { at + pad_total } else { data.len() };
    let _ = end;
    Ok((toc, frames, consumed))
}

const CELT_END: [usize; 5] = [13, 13, 17, 19, 21];

pub struct OpusDecoder {
    channels: usize,
    celt: CeltDecoder,
    silk: SilkDecoder,
    last_frame: usize,
    prev_mode: Option<Mode>,
    prev_redundancy: bool,
}

impl OpusDecoder {
    pub fn new(fs: i32, channels: i32) -> Result<Self, i32> {
        if fs != 48000 || !(1..=2).contains(&channels) {
            return Err(BAD_ARG);
        }
        Ok(Self {
            channels: channels as usize,
            celt: CeltDecoder::new(channels as usize),
            silk: SilkDecoder::new(),
            last_frame: 960,
            prev_mode: None,
            prev_redundancy: false,
        })
    }

    pub fn reset(&mut self) {
        self.celt.reset();
        self.silk.reset();
        self.prev_mode = None;
        self.prev_redundancy = false;
        self.last_frame = 960;
    }

    pub fn decode(&mut self, data: Option<&[u8]>, pcm: &mut [i16], frame_size: usize) -> Result<usize, i32> {
        let mut out = vec![0.0f32; frame_size * self.channels];
        let n = self.decode_float(data, &mut out, frame_size)?;
        for (d, s) in pcm.iter_mut().zip(&out[..n * self.channels]) {
            *d = (s * 32768.0).round().clamp(-32768.0, 32767.0) as i16;
        }
        Ok(n)
    }

    pub fn decode_float(&mut self, data: Option<&[u8]>, pcm: &mut [f32], frame_size: usize) -> Result<usize, i32> {
        let cc = self.channels;
        let Some(data) = data.filter(|d| !d.is_empty()) else {
            return Ok(self.conceal(pcm, frame_size));
        };
        let (toc, frames, _) = parse_packet(data, false)?;
        self.decode_parsed(&toc, &frames, pcm, frame_size).inspect(|_n| {
            let _ = cc;
        })
    }

    pub(crate) fn conceal(&mut self, pcm: &mut [f32], frame_size: usize) -> usize {
        let cc = self.channels;
        let n = self.last_frame.min(frame_size);
        let mut done = 0;
        while done < n {
            let step = (n - done).min(960);
            self.celt.conceal(step, cc, &mut pcm[done * cc..(done + step) * cc]);
            done += step;
        }
        n
    }

    pub(crate) fn decode_parsed(
        &mut self,
        toc: &Toc,
        frames: &[&[u8]],
        pcm: &mut [f32],
        frame_size: usize,
    ) -> Result<usize, i32> {
        let cc = self.channels;
        let mut done = 0usize;
        for f in frames {
            if done + toc.frame_samples > frame_size {
                return Err(BAD_ARG);
            }
            let out = &mut pcm[done * cc..(done + toc.frame_samples) * cc];
            self.decode_frame(toc, f, out);
            done += toc.frame_samples;
        }
        self.last_frame = toc.frame_samples;
        Ok(done)
    }
}

impl OpusDecoder {
    fn smooth_fade(&self, in1: &[f32], in2: &[f32], out: &mut [f32], overlap: usize) {
        let cc = self.channels;
        for i in 0..overlap {
            let w = self.celt.window_at(i);
            let w = w * w;
            for c in 0..cc {
                out[i * cc + c] = w * in2[i * cc + c] + (1.0 - w) * in1[i * cc + c];
            }
        }
    }

    fn decode_frame(&mut self, toc: &Toc, f: &[u8], out: &mut [f32]) {
        let cc = self.channels;
        let n = toc.frame_samples;
        let end_band = CELT_END[toc.bandwidth];
        if toc.mode == Mode::Celt {
            if f.len() <= 1 {
                self.celt.conceal(n, cc, out);
            } else {
                let mut dec = RangeDecoder::new(f);
                self.celt.decode_stream(&mut dec, n, 0, end_band, cc, toc.stereo, out);
            }
            self.prev_mode = Some(Mode::Celt);
            self.prev_redundancy = false;
            return;
        }
        if self.prev_mode == Some(Mode::Celt) {
            self.silk.reset();
        }
        let mut dec = RangeDecoder::new(f);
        let fs_khz = if toc.mode == Mode::Hybrid { 16 } else { [8, 12, 16][toc.bandwidth.min(2)] };
        let internal = if toc.stereo { 2 } else { 1 };
        let payload_ms = n / 48;
        let mut pcm = vec![0i16; n * cc];
        let mut done = 0;
        let mut first = true;
        while done < n {
            let got = self.silk.decode(&mut dec, fs_khz, payload_ms, internal, cc, first, &mut pcm[done * cc..]);
            done += got;
            first = false;
        }
        let hybrid = toc.mode == Mode::Hybrid;
        let mut len = f.len() as i32;
        let mut redundancy = false;
        let mut celt_to_silk = false;
        let mut red_bytes = 0i32;
        if dec.tell() + 17 + 20 * i32::from(hybrid) <= 8 * len {
            redundancy = if hybrid { dec.bit_logp(12) } else { true };
            if redundancy {
                celt_to_silk = dec.bit_logp(1);
                red_bytes = if hybrid { dec.uint(256) as i32 + 2 } else { len - ((dec.tell() + 7) >> 3) };
                len -= red_bytes;
                if len * 8 < dec.tell() || red_bytes < 0 || len < 0 {
                    len = f.len() as i32;
                    red_bytes = 0;
                    redundancy = false;
                } else {
                    dec.shrink(red_bytes as usize);
                }
            }
        }
        for (o, &v) in out.iter_mut().zip(&pcm) {
            *o = f32::from(v) / 32768.0;
        }
        let f5 = 240usize;
        let f2_5 = 120usize;
        let mut redundant = vec![0.0f32; f5 * cc];
        let red_data = &f[len as usize..(len + red_bytes) as usize];
        if redundancy && celt_to_silk {
            let mut rd = RangeDecoder::new(red_data);
            self.celt.decode_stream(&mut rd, f5, 0, end_band, cc, toc.stereo, &mut redundant);
        }
        if hybrid {
            let mut extra = vec![0.0f32; n * cc];
            self.celt.decode_stream(&mut dec, n, 17, end_band, cc, toc.stereo, &mut extra);
            for (o, e) in out.iter_mut().zip(&extra) {
                *o += e;
            }
        } else if self.prev_mode == Some(Mode::Hybrid) && !(redundancy && celt_to_silk && self.prev_redundancy) {
            let mut quiet = vec![0.0f32; f2_5 * cc];
            let mut sd = RangeDecoder::new(&[0xFF, 0xFF]);
            self.celt.decode_stream(&mut sd, f2_5, 0, 21, cc, toc.stereo, &mut quiet);
            for (o, q) in out.iter_mut().zip(&quiet) {
                *o += q;
            }
        }
        if redundancy && !celt_to_silk {
            self.celt.reset();
            let mut rd = RangeDecoder::new(red_data);
            self.celt.decode_stream(&mut rd, f5, 0, end_band, cc, toc.stereo, &mut redundant);
            let at = (n - f2_5) * cc;
            let tail: Vec<f32> = out[at..at + f2_5 * cc].to_vec();
            self.smooth_fade(&tail, &redundant[f2_5 * cc..], &mut out[at..at + f2_5 * cc], f2_5);
        }
        if redundancy && celt_to_silk {
            out[..f2_5 * cc].copy_from_slice(&redundant[..f2_5 * cc]);
            let main: Vec<f32> = out[f2_5 * cc..2 * f2_5 * cc].to_vec();
            self.smooth_fade(&redundant[f2_5 * cc..], &main, &mut out[f2_5 * cc..2 * f2_5 * cc], f2_5);
        }
        self.prev_mode = Some(toc.mode);
        self.prev_redundancy = redundancy && !celt_to_silk;
    }
}
