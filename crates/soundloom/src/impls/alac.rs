//! Apple Lossless (ALAC) decoder: adaptive Rice residuals, the sign-LMS predictor, stereo decorrelation and the
//! shifted low bits, for the configuration carried in the MP4 `alac` cookie.

use crate::core::audio::{AudioSpec, Channels, GenericAudioBufferRef};
use crate::core::codecs::CodecInfo;
use crate::core::codecs::audio::{AudioCodecParameters, AudioDecoder, AudioDecoderOptions};
use crate::core::errors::{Error, Result};
use crate::core::formats::Packet;

struct Bits<'a> {
    d: &'a [u8],
    pos: usize,
}

impl<'a> Bits<'a> {
    fn bit(&mut self) -> Result<u32> {
        let b = self.d.get(self.pos >> 3).ok_or(Error::DecodeError("alac: data ends early"))?;
        let v = (b >> (7 - (self.pos & 7))) as u32 & 1;
        self.pos += 1;
        Ok(v)
    }

    fn read(&mut self, n: u32) -> Result<u32> {
        let mut v = 0u32;
        for _ in 0..n {
            v = v << 1 | self.bit()?;
        }
        Ok(v)
    }

    fn read_signed(&mut self, n: u32) -> Result<i32> {
        if n == 0 {
            return Ok(0);
        }
        Ok(((self.read(n)? << (32 - n)) as i32) >> (32 - n))
    }

    /// Counts one bits up to `cap`; the terminating zero is consumed only when the cap was not reached.
    fn unary(&mut self, cap: u32) -> Result<u32> {
        let mut n = 0;
        while n < cap {
            if self.bit()? == 0 {
                return Ok(n);
            }
            n += 1;
        }
        Ok(n)
    }

    fn rice(&mut self, k: u32, bps: u32) -> Result<u32> {
        let prefix = self.unary(9)?;
        Ok(if prefix > 8 {
            self.read(bps)?
        } else if k > 1 {
            let value = (prefix << k) - prefix;
            let suffix = self.read(k - 1)?;
            if suffix > 0 { value + (suffix << 1) + self.bit()? - 1 } else { value }
        } else if k == 1 {
            prefix
        } else {
            0
        })
    }
}

struct Cookie {
    frame_length: usize,
    bit_depth: u32,
    pb: u32,
    mb: u32,
    kb: u32,
    channels: usize,
    rate: u32,
}

/// Predictor settings of one channel of an element.
struct Lane {
    bps: u32,
    mode: u32,
    shift: u32,
    pb_factor: u32,
    order: usize,
    coefs: [i32; 32],
}

impl Lane {
    fn read(b: &mut Bits, c: &Cookie, bps: u32) -> Result<Lane> {
        let mode = b.read(4)?;
        let shift = b.read(4)?;
        let pb_factor = (b.read(3)? * c.pb) >> 2;
        let order = b.read(5)? as usize;
        let mut coefs = [0i32; 32];
        for v in coefs.iter_mut().take(order) {
            *v = b.read_signed(16)?;
        }
        Ok(Lane { bps, mode, shift, pb_factor, order, coefs })
    }

    fn residuals(&self, b: &mut Bits, c: &Cookie, out: &mut [i32]) -> Result<()> {
        let mut mb = c.mb;
        let (mut sign_toggle, mut zero_end) = (0u32, 0usize);
        for i in 0..out.len() {
            if i < zero_end {
                continue;
            }
            let k = 31 - ((mb >> 9) + 3).leading_zeros();
            let val = b.rice(k.min(c.kb), self.bps)?.wrapping_add(sign_toggle);
            out[i] = (val >> 1) as i32 ^ -((val & 1) as i32);
            mb = if val > 0xffff {
                0xffff
            } else {
                mb.wrapping_add(self.pb_factor * val).wrapping_sub(self.pb_factor.wrapping_mul(mb) >> 9)
            };
            sign_toggle = 0;
            if mb < 128 && i + 1 < out.len() {
                let k = mb.leading_zeros() - 24 + ((mb + 16) >> 6);
                let zeros = b.rice(k.min(c.kb), 16)?;
                if zeros < 0xffff {
                    sign_toggle = 1;
                }
                mb = 0;
                zero_end = i + 1 + zeros as usize;
            }
        }
        Ok(())
    }

    fn predict(&mut self, out: &mut [i32]) -> Result<()> {
        if self.mode > 0 && self.mode < 15 {
            return Err(Error::DecodeError("alac: invalid predictor mode"));
        }
        if self.order == 0 || out.is_empty() {
            return Ok(());
        }
        let clip = 32 - self.bps;
        let clip_msbs = |v: i32| (v << clip) >> clip;
        if self.order == 31 || self.mode == 15 {
            for i in 1..out.len() {
                out[i] = clip_msbs(out[i].wrapping_add(out[i - 1]));
            }
        }
        let order = self.order;
        for i in 1..(1 + order).min(out.len()) {
            out[i] = clip_msbs(out[i].wrapping_add(out[i - 1]));
        }
        for i in 1 + order..out.len() {
            let mut res = out[i];
            let past0 = out[i - order - 1];
            let sum = self.coefs[..order]
                .iter()
                .rev()
                .zip(&out[i - order..i])
                .fold(0i32, |a, (&c, &s)| a.wrapping_add(c.wrapping_mul(s - past0)));
            let val = sum.wrapping_add((1 << self.shift) >> 1) >> self.shift;
            out[i] = clip_msbs(out[i].wrapping_add(past0).wrapping_add(val));
            if res != 0 {
                let pairs = self.coefs[..order].iter_mut().rev().zip(&out[i - order..i]).enumerate();
                if res > 0 {
                    for (j, (coef, &s)) in pairs {
                        let d = past0 - s;
                        let sign = d.signum();
                        *coef -= sign;
                        res -= (1 + j as i32) * ((sign * d) >> self.shift);
                        if res <= 0 {
                            break;
                        }
                    }
                } else {
                    for (j, (coef, &s)) in pairs {
                        let d = past0 - s;
                        let sign = d.signum();
                        *coef += sign;
                        res -= (1 + j as i32) * ((-sign * d) >> self.shift);
                        if res >= 0 {
                            break;
                        }
                    }
                }
            }
        }
        Ok(())
    }
}

pub struct AlacDecoder {
    params: AudioCodecParameters,
    info: CodecInfo,
    spec: AudioSpec,
    c: Cookie,
    map: Vec<usize>,
    planes: Vec<Vec<i32>>,
    out: Vec<f32>,
}

/// Output plane (WAVE order) of each channel in element order.
fn channel_map(n: usize) -> Option<Vec<usize>> {
    Some(match n {
        1 => vec![0],
        2 => vec![0, 1],
        3 => vec![2, 0, 1],
        4 => vec![2, 0, 1, 3],
        5 => vec![2, 0, 1, 3, 4],
        6 => vec![2, 0, 1, 4, 5, 3],
        7 => vec![2, 0, 1, 5, 6, 4, 3],
        8 => vec![2, 4, 5, 0, 1, 6, 7, 3],
        _ => return None,
    })
}

impl AlacDecoder {
    pub(crate) fn boxed(params: &AudioCodecParameters, _o: &AudioDecoderOptions) -> Result<Box<dyn AudioDecoder>> {
        let d = params.extra_data.as_deref().ok_or(Error::Unsupported("alac: the magic cookie is required"))?;
        if d.len() < 24 {
            return Err(Error::Unsupported("alac: magic cookie is too short"));
        }
        let be32 = |at: usize| u32::from_be_bytes(d[at..at + 4].try_into().unwrap());
        let c = Cookie {
            frame_length: be32(0) as usize,
            bit_depth: d[5] as u32,
            pb: d[6] as u32,
            mb: d[7] as u32,
            kb: d[8] as u32,
            channels: d[9] as usize,
            rate: be32(20),
        };
        if c.frame_length == 0 || c.frame_length > 4096 * 16 || !matches!(c.bit_depth, 16 | 20 | 24 | 32) {
            return Err(Error::Unsupported("alac: unsupported cookie values"));
        }
        let map = channel_map(c.channels).ok_or(Error::Unsupported("alac: unsupported channel count"))?;
        let spec = AudioSpec::new(c.rate, Channels::for_count(c.channels));
        let info = CodecInfo { short_name: "alac", long_name: "Apple Lossless Audio Codec", profiles: &[] };
        let planes = vec![vec![0; c.frame_length]; c.channels];
        Ok(Box::new(AlacDecoder { params: params.clone(), info, spec, c, map, planes, out: Vec::new() }))
    }

    /// Decodes one SCE/LFE (`pair == false`) or CPE element into the planes `p0` (and `p1`); returns the sample count.
    fn element(&mut self, b: &mut Bits, p0: usize, p1: Option<usize>) -> Result<usize> {
        let c = &self.c;
        let cpe = p1.is_some();
        b.read(4)?;
        if b.read(12)? != 0 {
            return Err(Error::DecodeError("alac: unused header bits are set"));
        }
        let partial = b.bit()? != 0;
        let shift = 8 * b.read(2)?;
        let raw = b.bit()? != 0;
        if shift >= 24 || shift >= c.bit_depth {
            return Err(Error::DecodeError("alac: invalid shift"));
        }
        let n = if partial { b.read(32)? as usize } else { c.frame_length };
        if n > c.frame_length {
            return Err(Error::DecodeError("alac: frame is longer than the maximum"));
        }
        let mut s0 = vec![0i32; n];
        let mut s1 = vec![0i32; if cpe { n } else { 0 }];
        if raw {
            for i in 0..n {
                s0[i] = b.read_signed(c.bit_depth)?;
                if cpe {
                    s1[i] = b.read_signed(c.bit_depth)?;
                }
            }
        } else {
            let bps = c.bit_depth - shift + cpe as u32;
            if bps > 32 {
                return Err(Error::DecodeError("alac: sample size is too large"));
            }
            let (ms_shift, ms_weight) = (b.read(8)?, b.read_signed(8)?);
            let mut l0 = Lane::read(b, c, bps)?;
            let mut l1 = if cpe { Some(Lane::read(b, c, bps)?) } else { None };
            let mut tails = Vec::new();
            if shift > 0 {
                for _ in 0..n * if cpe { 2 } else { 1 } {
                    tails.push(b.read(shift)? as i32);
                }
            }
            l0.residuals(b, c, &mut s0)?;
            l0.predict(&mut s0)?;
            if let Some(l1) = l1.as_mut() {
                l1.residuals(b, c, &mut s1)?;
                l1.predict(&mut s1)?;
                if ms_weight != 0 {
                    if ms_shift > 31 {
                        return Err(Error::DecodeError("alac: mid/side shift is too large"));
                    }
                    for (x, y) in s0.iter_mut().zip(s1.iter_mut()) {
                        *x = *x + *y - ((*y * ms_weight) >> ms_shift);
                        *y = *x - *y;
                    }
                }
            }
            if shift > 0 {
                for i in 0..n {
                    if cpe {
                        s0[i] = (s0[i] << shift) | tails[2 * i];
                        s1[i] = (s1[i] << shift) | tails[2 * i + 1];
                    } else {
                        s0[i] = (s0[i] << shift) | tails[i];
                    }
                }
            }
        }
        self.planes[p0][..n].copy_from_slice(&s0);
        if let Some(p1) = p1 {
            self.planes[p1][..n].copy_from_slice(&s1);
        }
        Ok(n)
    }

    fn decode_packet(&mut self, data: &[u8]) -> Result<()> {
        let mut b = Bits { d: data, pos: 0 };
        let (nch, mut next, mut frames) = (self.c.channels, 0, 0);
        self.planes.iter_mut().for_each(|p| p.fill(0));
        while next < nch {
            match b.read(3)? {
                0 | 3 => {
                    frames = self.element(&mut b, self.map[next], None)?;
                    next += 1;
                }
                1 => {
                    if next + 2 > nch {
                        break;
                    }
                    frames = self.element(&mut b, self.map[next], Some(self.map[next + 1]))?;
                    next += 2;
                }
                4 => {
                    b.read(4)?;
                    let align = b.bit()? != 0;
                    let mut n = b.read(8)? as usize;
                    if n == 255 {
                        n += b.read(8)? as usize;
                    }
                    if align {
                        b.pos = (b.pos + 7) & !7;
                    }
                    b.pos += 8 * n;
                }
                6 => {
                    let mut n = b.read(4)? as usize;
                    if n == 15 {
                        n += b.read(8)? as usize - 1;
                    }
                    b.pos += 8 * n;
                }
                7 => break,
                _ => return Err(Error::DecodeError("alac: unsupported element")),
            }
        }
        let scale = 1.0 / 2147483648.0f64;
        let up = 32 - self.c.bit_depth;
        self.out.clear();
        self.out.reserve(frames * nch);
        for i in 0..frames {
            for p in &self.planes {
                self.out.push(((p[i] << up) as f64 * scale) as f32);
            }
        }
        Ok(())
    }
}

impl AudioDecoder for AlacDecoder {
    fn reset(&mut self) {}

    fn codec_info(&self) -> &CodecInfo {
        &self.info
    }

    fn codec_params(&self) -> &AudioCodecParameters {
        &self.params
    }

    fn decode(&mut self, packet: &Packet) -> Result<GenericAudioBufferRef<'_>> {
        if let Err(e) = self.decode_packet(&packet.data) {
            self.out.clear();
            return Err(e);
        }
        Ok(GenericAudioBufferRef { spec: &self.spec, samples: &self.out })
    }

    fn last_decoded(&self) -> GenericAudioBufferRef<'_> {
        GenericAudioBufferRef { spec: &self.spec, samples: &self.out }
    }
}
