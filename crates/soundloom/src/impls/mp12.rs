//! MPEG-1/2 Layer I and Layer II audio decoder (ISO/IEC 11172-3 and 13818-3). Both layers reduce to 32 subbands of
//! 12 (layer I) or 36 (layer II) samples per frame and then share the polyphase filter bank with layer III. Written
//! from the standard; the quantization class tables follow its tables 3-B.2 and 3-B.4.

use crate::core::audio::{AudioSpec, Channels, GenericAudioBufferRef};
use crate::core::codecs::CodecInfo;
use crate::core::codecs::audio::well_known::CODEC_ID_MP1;
use crate::core::codecs::audio::{AudioCodecParameters, AudioDecoder, AudioDecoderOptions};
use crate::core::errors::{Error, Result};
use crate::core::formats::Packet;
use crate::impls::mp3::{Header, Version};
use crate::impls::mp3dec::polyphase;

/// (C, D, grouped, bits per codeword or sample, levels) for layer II quantization classes, table 3-B.4.
pub(crate) const QUANT: [(f32, f32, bool, u32, u32); 17] = [
    (1.333_333_3, 0.5, true, 5, 3),
    (1.6, 0.5, true, 7, 5),
    (1.142_857_2, 0.25, false, 3, 7),
    (1.777_777_8, 0.5, true, 10, 9),
    (1.066_666_7, 0.125, false, 4, 15),
    (1.032_258_1, 0.0625, false, 5, 31),
    (1.015_873, 0.031_25, false, 6, 63),
    (1.007_874, 0.015_625, false, 7, 127),
    (1.003_921_6, 0.007_812_5, false, 8, 255),
    (1.001_956_9, 0.003_906_25, false, 9, 511),
    (1.000_977_5, 0.001_953_125, false, 10, 1023),
    (1.000_488_5, 0.000_976_562_5, false, 11, 2047),
    (1.000_244_2, 0.000_488_281_25, false, 12, 4095),
    (1.000_122_1, 0.000_244_140_63, false, 13, 8191),
    (1.000_061, 0.000_122_070_31, false, 14, 16383),
    (1.000_030_5, 0.000_061_035_16, false, 15, 32767),
    (1.000_015_3, 0.000_030_517_58, false, 16, 65535),
];
/// Per subband: (allocation bits, class for each allocation code), tables 3-B.2a to 3-B.2d.
pub(crate) const SBQ: [(u32, [u8; 16]); 8] = [
    (2, [0, 0, 1, 16, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0]),
    (2, [0, 0, 1, 3, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0]),
    (3, [0, 0, 1, 3, 4, 5, 6, 7, 0, 0, 0, 0, 0, 0, 0, 0]),
    (3, [0, 0, 1, 2, 3, 4, 5, 16, 0, 0, 0, 0, 0, 0, 0, 0]),
    (4, [0, 0, 1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13, 14]),
    (4, [0, 0, 1, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13, 14, 15]),
    (4, [0, 0, 1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13, 16]),
    (4, [0, 0, 2, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13, 14, 15, 16]),
];
/// (subband limit, quantization table index per subband) for the five allocation tables.
pub(crate) const SBI: [(usize, [u8; 32]); 5] = [
    (27, [7, 7, 7, 6, 6, 6, 6, 6, 6, 6, 6, 3, 3, 3, 3, 3, 3, 3, 3, 3, 3, 3, 3, 0, 0, 0, 0, 0, 0, 0, 0, 0]),
    (30, [7, 7, 7, 6, 6, 6, 6, 6, 6, 6, 6, 3, 3, 3, 3, 3, 3, 3, 3, 3, 3, 3, 3, 0, 0, 0, 0, 0, 0, 0, 0, 0]),
    (8, [5, 5, 2, 2, 2, 2, 2, 2, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0]),
    (12, [5, 5, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0]),
    (30, [4, 4, 4, 4, 2, 2, 2, 2, 2, 2, 2, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 0, 0]),
];

struct Bits<'a> {
    d: &'a [u8],
    pos: usize,
    over: bool,
}

impl Bits<'_> {
    fn read(&mut self, n: u32) -> u32 {
        let mut v = 0;
        for _ in 0..n {
            let bit = match self.d.get(self.pos >> 3) {
                Some(b) => (b >> (7 - (self.pos & 7))) as u32 & 1,
                None => {
                    self.over = true;
                    0
                }
            };
            self.pos += 1;
            v = v << 1 | bit;
        }
        v
    }
}

/// Scale factor for index `i`: 2 * 2^(-i/3); index 63 is not allowed by the standard and decodes to silence.
pub(crate) fn scalefactor(i: u32) -> f32 {
    if i >= 63 { 0.0 } else { 2.0 * 2f32.powf(-(i as f32) / 3.0) }
}

/// Turns a raw `bits`-wide code into a sample: flip the sign bit, scale to [-1, 1), then `c * (s + d)`.
fn dequant(raw: u32, bits: u32, c: f32, d: f32) -> f32 {
    let half = 1u32 << (bits - 1);
    // The code with its top bit flipped, read as a two's complement number of `bits` bits.
    let flipped = (raw ^ half) as i64;
    let signed = if flipped >= half as i64 { flipped - 2 * half as i64 } else { flipped };
    c * (signed as f32 / half as f32 + d)
}

pub(crate) struct Mp12Decoder {
    params: AudioCodecParameters,
    info: CodecInfo,
    spec: AudioSpec,
    v: [[f32; 1024]; 2],
    out: Vec<f32>,
}

impl Mp12Decoder {
    pub(crate) fn boxed(params: &AudioCodecParameters, _o: &AudioDecoderOptions) -> Result<Box<dyn AudioDecoder>> {
        let info = if params.codec == CODEC_ID_MP1 {
            CodecInfo { short_name: "mp1", long_name: "MPEG Audio Layer I", profiles: &[] }
        } else {
            CodecInfo { short_name: "mp2", long_name: "MPEG Audio Layer II", profiles: &[] }
        };
        let ch = params.channels.clone().unwrap_or(Channels::for_count(2));
        let spec = AudioSpec::new(params.sample_rate.unwrap_or(44_100), ch);
        Ok(Box::new(Mp12Decoder { params: params.clone(), info, spec, v: [[0.0; 1024]; 2], out: Vec::new() }))
    }

    /// Runs the filter bank over `sub[sb * n + t]` and writes interleaved PCM.
    fn synth(&mut self, ch: usize, nch: usize, sub: &[f32], n: usize) {
        for t in 0..n {
            let s: [f32; 32] = std::array::from_fn(|k| sub[k * n + t]);
            let mut pcm = [0f32; 32];
            polyphase(&mut self.v[ch], &s, &mut pcm);
            for (j, p) in pcm.iter().enumerate() {
                self.out[(t * 32 + j) * nch + ch] = *p;
            }
        }
    }

    fn decode_frame(&mut self, f: &[u8]) -> Result<()> {
        let h = Header::parse(f).ok_or(Error::DecodeError("mp1/mp2: bad frame header"))?;
        if h.layer == 3 {
            return Err(Error::Unsupported("mp1/mp2: layer III frame"));
        }
        let nch = h.channels();
        self.spec = AudioSpec::new(h.rate, Channels::for_count(nch));
        let off = 4 + if h.crc { 2 } else { 0 };
        let mut b = Bits { d: f.get(off..).unwrap_or(&[]), pos: 0, over: false };
        let bound_cfg = if h.mode == 1 { 4 + 4 * h.mode_ext as usize } else { 32 };
        let n = if h.layer == 1 { 12 } else { 36 };
        let mut sub = [[0f32; 32 * 36]; 2];
        if h.layer == 1 {
            self.layer1(&mut b, nch, bound_cfg, &mut sub)?;
        } else {
            self.layer2(&mut b, &h, nch, bound_cfg, &mut sub)?;
        }
        if b.over {
            return Err(Error::DecodeError("mp1/mp2: frame data truncated"));
        }
        self.out.clear();
        self.out.resize(n * 32 * nch, 0.0);
        for (ch, s) in sub.iter().enumerate().take(nch) {
            self.synth(ch, nch, s, n);
        }
        Ok(())
    }

    fn layer1(&self, b: &mut Bits, nch: usize, bound_cfg: usize, sub: &mut [[f32; 32 * 36]; 2]) -> Result<()> {
        let bound = bound_cfg.min(32);
        let mut alloc = [[0u32; 32]; 2];
        for sb in 0..32 {
            if sb < bound {
                for a in alloc.iter_mut().take(nch) {
                    a[sb] = b.read(4);
                }
            } else {
                let v = b.read(4);
                alloc[0][sb] = v;
                alloc[1][sb] = v;
            }
        }
        if alloc.iter().take(nch).any(|a| a.contains(&15)) {
            return Err(Error::DecodeError("mp1: invalid bit allocation"));
        }
        let mut scale = [[0f32; 32]; 2];
        for sb in 0..32 {
            for ch in 0..nch {
                if alloc[ch][sb] != 0 {
                    scale[ch][sb] = scalefactor(b.read(6));
                }
            }
        }
        for t in 0..12 {
            for sb in 0..32 {
                if sb < bound {
                    for ch in 0..nch {
                        if alloc[ch][sb] != 0 {
                            let bits = alloc[ch][sb] + 1;
                            let c = (1u64 << bits) as f32 / ((1u64 << bits) - 1) as f32;
                            let d = 1.0 / (1u64 << (bits - 1)) as f32;
                            sub[ch][sb * 12 + t] = scale[ch][sb] * dequant(b.read(bits), bits, c, d);
                        }
                    }
                } else if alloc[0][sb] != 0 {
                    let bits = alloc[0][sb] + 1;
                    let c = (1u64 << bits) as f32 / ((1u64 << bits) - 1) as f32;
                    let d = 1.0 / (1u64 << (bits - 1)) as f32;
                    let x = dequant(b.read(bits), bits, c, d);
                    for ch in 0..nch {
                        sub[ch][sb * 12 + t] = scale[ch][sb] * x;
                    }
                }
            }
        }
        Ok(())
    }

    fn layer2(
        &self,
        b: &mut Bits,
        h: &Header,
        nch: usize,
        bound_cfg: usize,
        sub: &mut [[f32; 32 * 36]; 2],
    ) -> Result<()> {
        let table = if h.version == Version::V1 {
            let per_ch = h.bitrate / nch as u32;
            if per_ch <= 48_000 {
                if h.rate == 32_000 { 3 } else { 2 }
            } else if per_ch <= 80_000 {
                0
            } else {
                (h.rate != 48_000) as usize
            }
        } else {
            4
        };
        let (limit, bands) = SBI[table];
        let bound = bound_cfg.min(limit);
        let mut alloc = [[0usize; 32]; 2];
        for sb in 0..limit {
            let nbal = SBQ[bands[sb] as usize].0;
            if sb < bound {
                for a in alloc.iter_mut().take(nch) {
                    a[sb] = b.read(nbal) as usize;
                }
            } else {
                let v = b.read(nbal) as usize;
                alloc[0][sb] = v;
                alloc[1][sb] = v;
            }
        }
        let mut scfsi = [[0u32; 32]; 2];
        for sb in 0..limit {
            for ch in 0..nch {
                if alloc[ch][sb] != 0 {
                    scfsi[ch][sb] = b.read(2);
                }
            }
        }
        let mut sf = [[[0f32; 32]; 3]; 2];
        for sb in 0..limit {
            for ch in 0..nch {
                if alloc[ch][sb] == 0 {
                    continue;
                }
                let mut i = [b.read(6); 3];
                match scfsi[ch][sb] {
                    0 => {
                        i[1] = b.read(6);
                        i[2] = b.read(6);
                    }
                    1 => i[2] = b.read(6),
                    2 => {}
                    _ => {
                        i[1] = b.read(6);
                        i[2] = i[1];
                    }
                }
                for p in 0..3 {
                    sf[ch][p][sb] = scalefactor(i[p]);
                }
            }
        }
        for gr in 0..12 {
            for sb in 0..limit {
                let q = &SBQ[bands[sb] as usize];
                let chans = if sb < bound { nch } else { 1 };
                #[allow(clippy::needless_range_loop)]
                for ch in 0..chans {
                    let code = alloc[ch][sb];
                    if code == 0 {
                        continue;
                    }
                    let (c, d, grouped, bits, levels) = QUANT[q.1[code] as usize];
                    let mut raw = [0u32; 3];
                    let width = if grouped {
                        let mut v = b.read(bits);
                        for r in raw.iter_mut() {
                            *r = v % levels;
                            v /= levels;
                        }
                        levels.next_power_of_two().trailing_zeros()
                    } else {
                        for r in raw.iter_mut() {
                            *r = b.read(bits);
                        }
                        bits
                    };
                    let targets = if sb < bound { ch..ch + 1 } else { 0..nch };
                    for tc in targets {
                        for (k, r) in raw.iter().enumerate() {
                            sub[tc][sb * 36 + gr * 3 + k] = sf[tc][gr / 4][sb] * dequant(*r, width, c, d);
                        }
                    }
                }
            }
        }
        Ok(())
    }
}

impl AudioDecoder for Mp12Decoder {
    fn reset(&mut self) {
        self.v = [[0.0; 1024]; 2];
    }

    fn codec_info(&self) -> &CodecInfo {
        &self.info
    }

    fn codec_params(&self) -> &AudioCodecParameters {
        &self.params
    }

    fn decode(&mut self, packet: &Packet) -> Result<GenericAudioBufferRef<'_>> {
        self.decode_frame(&packet.data)?;
        Ok(GenericAudioBufferRef { spec: &self.spec, samples: &self.out })
    }

    fn last_decoded(&self) -> GenericAudioBufferRef<'_> {
        GenericAudioBufferRef { spec: &self.spec, samples: &self.out }
    }
}
