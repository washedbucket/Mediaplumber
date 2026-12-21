//! MPEG-1/2/2.5 Layer III decoder: side info, bit reservoir, Huffman, requantization, stereo, hybrid filter bank
//! (IMDCT with window switching) and the polyphase synthesis. Written from ISO/IEC 11172-3 and 13818-3; only the
//! constant tables in `mp3tables.rs` come from elsewhere.

use std::f64::consts::PI;
use std::sync::OnceLock;

use crate::core::audio::{AudioSpec, Channels, GenericAudioBufferRef};
use crate::core::codecs::CodecInfo;
use crate::core::codecs::audio::{AudioCodecParameters, AudioDecoder, AudioDecoderOptions};
use crate::core::errors::{Error, Result};
use crate::core::formats::Packet;
use crate::impls::mp3::{Header, Version};
use crate::impls::mp3tables::*;

const SCALE_SLEN: [(u32, u32); 16] = [
    (0, 0),
    (0, 1),
    (0, 2),
    (0, 3),
    (3, 0),
    (1, 1),
    (1, 2),
    (1, 3),
    (2, 1),
    (2, 2),
    (2, 3),
    (3, 1),
    (3, 2),
    (3, 3),
    (4, 2),
    (4, 3),
];
/// MPEG-2 scale factor counts per partition, by [mode group][block kind (long, short, mixed)].
const SCALE_NSFB: [[[usize; 4]; 3]; 6] = [
    [[7, 7, 7, 0], [12, 12, 12, 0], [6, 15, 12, 0]],
    [[6, 6, 6, 3], [12, 9, 9, 6], [6, 12, 9, 6]],
    [[8, 8, 5, 0], [15, 12, 9, 0], [6, 18, 9, 0]],
    [[6, 5, 5, 5], [9, 9, 9, 9], [6, 9, 9, 9]],
    [[6, 5, 7, 3], [9, 9, 12, 6], [6, 9, 12, 6]],
    [[11, 10, 0, 0], [18, 18, 0, 0], [15, 18, 0, 0]],
];
const PRETAB: [u8; 22] = [0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 1, 1, 1, 1, 2, 2, 3, 3, 3, 2, 0];
const SWITCH: [usize; 9] = [8, 8, 8, 6, 6, 6, 6, 6, 3];
const LINBITS: [u32; 32] =
    [0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 1, 2, 3, 4, 6, 8, 10, 13, 4, 5, 6, 7, 8, 9, 11, 13];

/// Codes up to this long are found with one table look-up.
const QUICK: usize = 9;

/// A Huffman table as lists of (code, value) per code length, with the short codes also indexed by their bits.
struct Huff {
    by_len: Vec<Vec<(u32, u8)>>,
    /// (length, value) by the next `QUICK` bits; length 0 for the longer codes.
    quick: Vec<(u8, u8)>,
}

impl Huff {
    fn build(codes: &[u32], lens: &[u8], wrap: usize) -> Huff {
        let mut by_len: Vec<Vec<(u32, u8)>> = vec![Vec::new(); 20];
        for (i, (&c, &l)) in codes.iter().zip(lens).enumerate() {
            if l > 0 {
                let v = ((i / wrap) << 4 | (i % wrap)) as u8;
                by_len[l as usize].push((c, v));
            }
        }
        let mut quick = vec![(0u8, 0u8); 1 << QUICK];
        for (l, list) in by_len.iter().enumerate().take(QUICK + 1).skip(1) {
            for &(c, v) in list {
                let from = (c as usize) << (QUICK - l);
                if let Some(slots) = quick.get_mut(from..from + (1 << (QUICK - l))) {
                    slots.fill((l as u8, v));
                }
            }
        }
        Huff { by_len, quick }
    }

    fn is_empty(&self) -> bool {
        self.by_len.iter().all(Vec::is_empty)
    }
}

struct Tables {
    pairs: Vec<Huff>,
    quads: [Huff; 2],
    pow43: Vec<f32>,
    /// `cos36[k][i]`: line `k` in output `i`.
    cos36: [[f32; 36]; 18],
    cos12: [[f32; 6]; 12],
    win: [[f32; 36]; 4],
    sin12: [f32; 12],
    /// `matrix[k][i]`: the share of subband `k` in the new vector entry `i`.
    matrix: Vec<[f32; 64]>,
    is_v1: [(f32, f32); 7],
    is_v2: [[(f32, f32); 32]; 2],
}

fn tables() -> &'static Tables {
    static T: OnceLock<Tables> = OnceLock::new();
    T.get_or_init(|| {
        let pair = |c: &[u32], l: &[u8], w: usize| Huff::build(c, l, w);
        let pairs = vec![
            pair(&MPEG_CODES_0, &MPEG_BITS_0, 1),
            pair(&MPEG_CODES_1, &MPEG_BITS_1, 2),
            pair(&MPEG_CODES_2, &MPEG_BITS_2, 3),
            pair(&MPEG_CODES_3, &MPEG_BITS_3, 3),
            pair(&MPEG_CODES_0, &MPEG_BITS_0, 1),
            pair(&MPEG_CODES_5, &MPEG_BITS_5, 4),
            pair(&MPEG_CODES_6, &MPEG_BITS_6, 4),
            pair(&MPEG_CODES_7, &MPEG_BITS_7, 6),
            pair(&MPEG_CODES_8, &MPEG_BITS_8, 6),
            pair(&MPEG_CODES_9, &MPEG_BITS_9, 6),
            pair(&MPEG_CODES_10, &MPEG_BITS_10, 8),
            pair(&MPEG_CODES_11, &MPEG_BITS_11, 8),
            pair(&MPEG_CODES_12, &MPEG_BITS_12, 8),
            pair(&MPEG_CODES_13, &MPEG_BITS_13, 16),
            pair(&MPEG_CODES_0, &MPEG_BITS_0, 1),
            pair(&MPEG_CODES_15, &MPEG_BITS_15, 16),
            pair(&MPEG_CODES_16, &MPEG_BITS_16, 16),
            pair(&MPEG_CODES_24, &MPEG_BITS_24, 16),
        ];
        // The count1 quad tables hold 4-bit values: the same layout with a "wrap" of 16 puts the value in the low byte.
        let quad = |c: &[u32], l: &[u8]| Huff::build(c, l, 16);
        let quads = [quad(&MPEG_QUADS_CODES_A, &MPEG_QUADS_BITS_A), quad(&MPEG_QUADS_CODES_B, &MPEG_QUADS_BITS_B)];
        let pow43 = (0..8207).map(|i| (i as f64).powf(4.0 / 3.0) as f32).collect();
        let cos36: [[f32; 36]; 18] = std::array::from_fn(|k| {
            std::array::from_fn(|i| (PI / 72.0 * ((2 * i + 1 + 18) * (2 * k + 1)) as f64).cos() as f32)
        });
        let mut cos12 = [[0f32; 6]; 12];
        for (i, row) in cos12.iter_mut().enumerate() {
            for (k, c) in row.iter_mut().enumerate() {
                *c = (PI / 24.0 * ((2 * i + 1 + 6) * (2 * k + 1)) as f64).cos() as f32;
            }
        }
        let s36 = |i: usize| (PI / 36.0 * (i as f64 + 0.5)).sin() as f32;
        let s12 = |i: usize| (PI / 12.0 * (i as f64 + 0.5)).sin() as f32;
        let mut win = [[0f32; 36]; 4];
        #[allow(clippy::needless_range_loop)]
        for i in 0..36 {
            win[0][i] = s36(i);
        }
        #[allow(clippy::needless_range_loop)]
        for i in 0..18 {
            win[1][i] = s36(i);
        }
        #[allow(clippy::needless_range_loop)]
        for i in 18..24 {
            win[1][i] = 1.0;
        }
        #[allow(clippy::needless_range_loop)]
        for i in 24..30 {
            win[1][i] = s12(i - 18);
        }
        #[allow(clippy::needless_range_loop)]
        for i in 6..12 {
            win[3][i] = s12(i - 6);
        }
        #[allow(clippy::needless_range_loop)]
        for i in 12..18 {
            win[3][i] = 1.0;
        }
        #[allow(clippy::needless_range_loop)]
        for i in 18..36 {
            win[3][i] = s36(i);
        }
        let mut sin12 = [0f32; 12];
        for (i, s) in sin12.iter_mut().enumerate() {
            *s = s12(i);
        }
        let matrix = (0..32)
            .map(|k| std::array::from_fn(|i| (((16 + i) * (2 * k + 1)) as f64 * PI / 64.0).cos() as f32))
            .collect();
        let mut is_v1 = [(0f32, 0f32); 7];
        for (p, r) in is_v1.iter_mut().enumerate() {
            let t = (PI / 12.0 * p as f64).tan();
            *r = ((t / (1.0 + t)) as f32, (1.0 / (1.0 + t)) as f32);
        }
        is_v1[6] = (1.0, 0.0);
        let scale = [1.0 / 2f64.sqrt().sqrt(), 0.5f64.sqrt()];
        let mut is_v2 = [[(0f32, 0f32); 32]; 2];
        for (s, row) in is_v2.iter_mut().enumerate() {
            for (p, r) in row.iter_mut().enumerate() {
                *r = if p & 1 != 0 {
                    (scale[s].powf((p + 1) as f64 / 2.0) as f32, 1.0)
                } else {
                    (1.0, scale[s].powf(p as f64 / 2.0) as f32)
                };
            }
        }
        Tables { pairs, quads, pow43, cos36, cos12, win, sin12, matrix, is_v1, is_v2 }
    })
}

/// MSB-first bit reader. Reads past the end return zeros and raise `over`.
struct Bits<'a> {
    d: &'a [u8],
    pos: usize,
    over: bool,
}

impl<'a> Bits<'a> {
    fn at(d: &'a [u8], pos: usize) -> Bits<'a> {
        Bits { d, pos, over: false }
    }

    fn bit(&mut self) -> u32 {
        let byte = self.pos >> 3;
        let v = match self.d.get(byte) {
            Some(b) => (b >> (7 - (self.pos & 7))) as u32 & 1,
            None => {
                self.over = true;
                0
            }
        };
        self.pos += 1;
        v
    }

    /// The next `n` bits (at most 25) without consuming them.
    fn peek(&self, n: u32) -> u32 {
        let byte = self.pos >> 3;
        let word = match self.d.get(byte..byte + 4) {
            Some(b) => u32::from_be_bytes([b[0], b[1], b[2], b[3]]),
            None => (0..4).fold(0, |a, i| a << 8 | u32::from(self.d.get(byte + i).copied().unwrap_or(0))),
        };
        if n == 0 { 0 } else { word << (self.pos & 7) >> (32 - n) }
    }

    fn skip(&mut self, n: u32) {
        self.pos += n as usize;
        if n != 0 && self.pos > self.d.len() * 8 {
            self.over = true;
        }
    }

    fn read(&mut self, n: u32) -> u32 {
        if n <= 25 {
            let value = self.peek(n);
            self.skip(n);
            return value;
        }
        (0..n).fold(0, |a, _| a << 1 | self.bit())
    }

    fn huff(&mut self, h: &Huff) -> u8 {
        let (length, value) = h.quick[self.peek(QUICK as u32) as usize];
        if length != 0 {
            self.skip(u32::from(length));
            return value;
        }
        let mut code = self.read(QUICK as u32);
        for l in QUICK + 1..20 {
            code = code << 1 | self.bit();
            if let Some(&(_, v)) = h.by_len[l].iter().find(|(c, _)| *c == code) {
                return v;
            }
        }
        self.over = true;
        0
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
enum Block {
    #[default]
    Long,
    Start,
    Short,
    End,
}

#[derive(Clone)]
struct Gc {
    part23: usize,
    big: usize,
    gain: i32,
    sfc: usize,
    block: Block,
    mixed: bool,
    sub_gain: [i32; 3],
    table: [usize; 3],
    r1: usize,
    r2: usize,
    preflag: bool,
    sf_scale: bool,
    c1table: usize,
    sf: [u8; 39],
    rzero: usize,
}

impl Default for Gc {
    fn default() -> Gc {
        Gc {
            part23: 0,
            big: 0,
            gain: 0,
            sfc: 0,
            block: Block::Long,
            mixed: false,
            sub_gain: [0; 3],
            table: [0; 3],
            r1: 0,
            r2: 0,
            preflag: false,
            sf_scale: false,
            c1table: 0,
            sf: [0; 39],
            rzero: 0,
        }
    }
}

impl Gc {
    fn is_short(&self) -> bool {
        self.block == Block::Short
    }
}

pub struct Mp3Decoder {
    params: AudioCodecParameters,
    info: CodecInfo,
    spec: AudioSpec,
    res: Vec<u8>,
    gcs: [[Gc; 2]; 2],
    xr: [[[f32; 576]; 2]; 2],
    overlap: [[[f32; 18]; 32]; 2],
    v: [[f32; 1024]; 2],
    out: Vec<f32>,
}

fn err<T>(m: &'static str) -> Result<T> {
    Err(Error::DecodeError(m))
}

/// The windowed 36-point inverse transform of one long block.
fn imdct36(x: &[f32], cos: &[[f32; 36]; 18], window: &[f32; 36], y: &mut [f32; 36]) {
    crate::simd::run(|| {
        for (column, &line) in cos.iter().zip(x) {
            for (yi, &c) in y.iter_mut().zip(column) {
                *yi += line * c;
            }
        }
        for (yi, &w) in y.iter_mut().zip(window) {
            *yi *= w;
        }
    });
}

/// One step of the polyphase synthesis filter bank (ISO/IEC 11172-3 figure A.2): 32 subband samples in, 32 PCM
/// samples out, with `v` holding the last 1024 matrixed values.
pub(super) fn polyphase(v: &mut [f32; 1024], s: &[f32; 32], out: &mut [f32; 32]) {
    crate::simd::run(|| polyphase_any(v, s, out));
}

#[inline(always)]
fn polyphase_any(v: &mut [f32; 1024], s: &[f32; 32], out: &mut [f32; 32]) {
    let t = tables();
    v.copy_within(0..960, 64);
    let mut new = [0f32; 64];
    for (column, &sample) in t.matrix.iter().zip(s) {
        for (n, &c) in new.iter_mut().zip(column) {
            *n += c * sample;
        }
    }
    v[..64].copy_from_slice(&new);
    let mut sum = [0f32; 32];
    for (i, window) in SYNTHESIS_D.chunks_exact(32).enumerate() {
        let from = (i / 2) * 128 + if i % 2 == 0 { 0 } else { 96 };
        for ((o, &x), &d) in sum.iter_mut().zip(&v[from..from + 32]).zip(window) {
            *o += x * d;
        }
    }
    for (o, s) in out.iter_mut().zip(sum) {
        *o = s.clamp(-1.0, 1.0);
    }
}

impl Mp3Decoder {
    pub(crate) fn boxed(params: &AudioCodecParameters, _o: &AudioDecoderOptions) -> Result<Box<dyn AudioDecoder>> {
        let info = CodecInfo { short_name: "mp3", long_name: "MPEG Audio Layer III", profiles: &[] };
        let ch = params.channels.clone().unwrap_or(Channels::for_count(2));
        let spec = AudioSpec::new(params.sample_rate.unwrap_or(44_100), ch);
        Ok(Box::new(Mp3Decoder {
            params: params.clone(),
            info,
            spec,
            res: Vec::new(),
            gcs: Default::default(),
            xr: [[[0.0; 576]; 2]; 2],
            overlap: [[[0.0; 18]; 32]; 2],
            v: [[0.0; 1024]; 2],
            out: Vec::new(),
        }))
    }

    fn side_info(&mut self, h: &Header, b: &mut Bits) -> Result<(usize, [[bool; 4]; 2])> {
        let v1 = h.version == Version::V1;
        let nch = h.channels();
        let mdb = b.read(if v1 { 9 } else { 8 }) as usize;
        b.read(match (v1, nch) {
            (true, 1) => 5,
            (true, _) => 3,
            (false, 1) => 1,
            (false, _) => 2,
        });
        let mut scfsi = [[false; 4]; 2];
        if v1 {
            for s in scfsi.iter_mut().take(nch) {
                for band in s.iter_mut() {
                    *band = b.bit() != 0;
                }
            }
        }
        for gr in 0..if v1 { 2 } else { 1 } {
            for ch in 0..nch {
                let mut g = Gc {
                    part23: b.read(12) as usize,
                    big: b.read(9) as usize,
                    gain: b.read(8) as i32,
                    sfc: b.read(if v1 { 4 } else { 9 }) as usize,
                    ..Gc::default()
                };
                if g.big > 288 {
                    return err("mp3: big_values > 288");
                }
                if b.bit() != 0 {
                    let bt = b.read(2);
                    g.mixed = b.bit() != 0;
                    g.block = match bt {
                        1 => Block::Start,
                        2 => Block::Short,
                        3 => Block::End,
                        _ => return err("mp3: invalid block type"),
                    };
                    g.table[0] = b.read(5) as usize;
                    g.table[1] = b.read(5) as usize;
                    for s in g.sub_gain.iter_mut() {
                        *s = b.read(3) as i32;
                    }
                    g.r1 = if h.version == Version::V25 {
                        SFB_LONG_BANDS[h.rate_idx][if g.is_short() && !g.mixed { 6 } else { 8 }]
                    } else if v1 || g.is_short() {
                        36
                    } else {
                        54
                    };
                    g.r2 = 576;
                } else {
                    for t in g.table.iter_mut() {
                        *t = b.read(5) as usize;
                    }
                    let r0 = b.read(4) as usize + 1;
                    let r01 = b.read(3) as usize + r0 + 1;
                    g.r1 = SFB_LONG_BANDS[h.rate_idx][r0];
                    g.r2 = if r01 <= 22 { SFB_LONG_BANDS[h.rate_idx][r01] } else { 576 };
                }
                g.preflag = v1 && b.bit() != 0;
                g.sf_scale = b.bit() != 0;
                g.c1table = b.bit() as usize;
                self.gcs[gr][ch] = g;
            }
        }
        Ok((mdb, scfsi))
    }

    /// Reads one channel's scale factors and returns the bits used.
    fn scale_factors(&mut self, h: &Header, b: &mut Bits, gr: usize, ch: usize, scfsi: &[[bool; 4]; 2]) -> usize {
        let start = b.pos;
        if h.version == Version::V1 {
            let prev = self.gcs[0][ch].sf;
            let g = &mut self.gcs[gr][ch];
            let (s1, s2) = SCALE_SLEN[g.sfc.min(15)];
            if g.is_short() {
                let n = if g.mixed { 8 + 9 } else { 18 };
                for sf in g.sf[..n].iter_mut() {
                    *sf = b.read(s1) as u8;
                }
                for sf in g.sf[n..n + 18].iter_mut() {
                    *sf = b.read(s2) as u8;
                }
            } else {
                for (i, (lo, hi)) in [(0, 6), (6, 11), (11, 16), (16, 21)].into_iter().enumerate() {
                    if gr > 0 && scfsi[ch][i] {
                        g.sf[lo..hi].copy_from_slice(&prev[lo..hi]);
                    } else {
                        let n = if i < 2 { s1 } else { s2 };
                        for sf in g.sf[lo..hi].iter_mut() {
                            *sf = b.read(n) as u8;
                        }
                    }
                }
            }
        } else {
            let intensity = ch > 0 && h.mode == 1 && h.mode_ext & 1 != 0;
            let g = &mut self.gcs[gr][ch];
            let kind = if g.is_short() { if g.mixed { 2 } else { 1 } } else { 0 };
            let sfc = g.sfc;
            let (slen, nsfb): ([usize; 4], [usize; 4]) = if intensity {
                let s = sfc >> 1;
                match s {
                    0..=179 => ([s / 36, (s % 36) / 6, (s % 36) % 6, 0], SCALE_NSFB[0][kind]),
                    180..=243 => {
                        ([((s - 180) % 64) >> 4, ((s - 180) % 16) >> 2, (s - 180) % 4, 0], SCALE_NSFB[1][kind])
                    }
                    _ => ([(s - 244) / 3, (s - 244) % 3, 0, 0], SCALE_NSFB[2][kind]),
                }
            } else {
                g.preflag = sfc >= 500;
                match sfc {
                    0..=399 => ([(sfc >> 4) / 5, (sfc >> 4) % 5, (sfc % 16) >> 2, sfc % 4], SCALE_NSFB[3][kind]),
                    400..=499 => {
                        ([((sfc - 400) >> 2) / 5, ((sfc - 400) >> 2) % 5, (sfc - 400) % 4, 0], SCALE_NSFB[4][kind])
                    }
                    _ => ([(sfc - 500) / 3, (sfc - 500) % 3, 0, 0], SCALE_NSFB[5][kind]),
                }
            };
            let mut at = 0;
            for (s, n) in slen.into_iter().zip(nsfb) {
                for sf in g.sf[at..(at + n).min(39)].iter_mut() {
                    *sf = b.read(s as u32) as u8;
                }
                at += n;
            }
        }
        b.pos - start
    }

    /// Decodes the Huffman data of a channel into `xr` (signed |x|^(4/3)); returns the index after the last
    /// non-zero line.
    fn huffman(g: &Gc, b: &mut Bits, part3: usize, xr: &mut [f32; 576]) -> usize {
        let t = tables();
        let start = b.pos;
        xr.fill(0.0);
        if part3 == 0 {
            return 0;
        }
        let used = |b: &Bits| b.pos - start;
        let big = 2 * g.big;
        let ends = [g.r1.min(big), g.r2.min(big), big.min(576)];
        let mut i = 0;
        for (r, &end) in ends.iter().enumerate() {
            let ts = g.table[r].min(31);
            let h = &t.pairs[match ts {
                0..=15 => ts,
                16..=23 => 16,
                _ => 17,
            }];
            let lin = LINBITS[ts];
            if h.is_empty() {
                i = i.max(end);
                continue;
            }
            while i < end && used(b) < part3 {
                let v = b.huff(h);
                let (mut x, mut y) = ((v >> 4) as usize, (v & 15) as usize);
                if x > 0 {
                    if x == 15 && lin > 0 {
                        x += b.read(lin) as usize;
                    }
                    let m = t.pow43[x.min(8206)];
                    xr[i] = if b.bit() != 0 { -m } else { m };
                }
                i += 1;
                if y > 0 {
                    if y == 15 && lin > 0 {
                        y += b.read(lin) as usize;
                    }
                    let m = t.pow43[y.min(8206)];
                    xr[i] = if b.bit() != 0 { -m } else { m };
                }
                i += 1;
            }
        }
        while i <= 572 && used(b) < part3 {
            let v = b.huff(&t.quads[g.c1table & 1]);
            for k in 0..4 {
                if v & (8 >> k) != 0 {
                    xr[i + k] = if b.bit() != 0 { -1.0 } else { 1.0 };
                }
            }
            i += 4;
        }
        if used(b) > part3 && i > big {
            // the last quad ran past the granule
            i -= 4;
            xr[i..].fill(0.0);
        }
        i
    }

    fn requantize(h: &Header, g: &Gc, xr: &mut [f32; 576]) {
        let gain = g.gain - 210;
        let shift = if g.sf_scale { 2 } else { 1 };
        let long = |bands: &[usize], xr: &mut [f32; 576]| {
            for (i, w) in bands.windows(2).enumerate() {
                let pre = if g.preflag { PRETAB[i.min(21)] } else { 0 };
                let b = ((g.sf[i] + pre) as i32) << shift;
                let m = 2f64.powf(0.25 * (gain - b) as f64) as f32;
                xr[w[0]..w[1]].iter_mut().for_each(|x| *x *= m);
            }
        };
        let short = |bands: &[usize], first: usize, xr: &mut [f32; 576]| {
            for (i, w) in bands.windows(2).enumerate() {
                let b = (g.sf[first + i] as i32) << shift;
                let m = 2f64.powf(0.25 * (gain - 8 * g.sub_gain[i % 3] - b) as f64) as f32;
                xr[w[0]..w[1]].iter_mut().for_each(|x| *x *= m);
            }
        };
        match (g.is_short(), g.mixed) {
            (false, _) => long(&SFB_LONG_BANDS[h.rate_idx], xr),
            (true, false) => short(&SFB_SHORT_BANDS[h.rate_idx], 0, xr),
            (true, true) => {
                let sw = SWITCH[h.rate_idx];
                let bands = SFB_MIXED_BANDS[h.rate_idx];
                long(&bands[..=sw], xr);
                short(&bands[sw..], sw, xr);
            }
        }
    }

    fn stereo(&mut self, h: &Header, gr: usize) {
        if h.mode != 1 {
            return;
        }
        let ms = h.mode_ext & 2 != 0;
        let intensity = h.mode_ext & 1 != 0;
        let t = tables();
        let g1 = &self.gcs[gr][1];
        let (a, b) = self.xr[gr].split_at_mut(1);
        let (l, r) = (&mut a[0], &mut b[0]);
        let mid_side = |l: &mut [f32], r: &mut [f32]| {
            for (x, y) in l.iter_mut().zip(r.iter_mut()) {
                let (m, s) = (*x, *y);
                *x = (m + s) * std::f32::consts::FRAC_1_SQRT_2;
                *y = (m - s) * std::f32::consts::FRAC_1_SQRT_2;
            }
        };
        if !intensity {
            if ms {
                mid_side(l, r);
            }
            return;
        }
        let v1 = h.version == Version::V1;
        // Ratio for an intensity position, or `None` when the position is the "not intensity coded" marker.
        let ratio = |pos: u8| -> Option<(f32, f32)> {
            if v1 {
                (pos < 7).then(|| t.is_v1[pos as usize])
            } else {
                (pos < 31).then(|| t.is_v2[g1.sfc & 1][pos as usize])
            }
        };
        let apply = |l: &mut [f32], r: &mut [f32], pos: u8| match ratio(pos) {
            Some((a, b)) => {
                for (x, y) in l.iter_mut().zip(r.iter_mut()) {
                    let s = *x;
                    *x = a * s;
                    *y = b * s;
                }
            }
            None if ms => mid_side(l, r),
            None => {}
        };
        let nz = |r: &[f32]| r.iter().any(|&x| x != 0.0);
        if !g1.is_short() {
            let bands = &SFB_LONG_BANDS[h.rate_idx];
            let mut pos = [0u8; 22];
            pos[..21].copy_from_slice(&g1.sf[..21]);
            pos[21] = pos[20];
            let last = (0..22).rev().find(|&i| nz(&r[bands[i]..bands[i + 1]])).map_or(0, |i| i + 1);
            for i in 0..22 {
                let (s, e) = (bands[i], bands[i + 1]);
                if i < last {
                    if ms {
                        mid_side(&mut l[s..e], &mut r[s..e]);
                    }
                } else {
                    apply(&mut l[s..e], &mut r[s..e], pos[i]);
                }
            }
        } else {
            // Current limit: in mixed blocks only the short part is intensity coded, the long part is plain M/S; upgrade
            // if a real stream needs the standard's long-band handling there.
            let (bands, first_band, sf_off): (&[usize], usize, usize) = if g1.mixed {
                let sw = SWITCH[h.rate_idx];
                let bands = SFB_MIXED_BANDS[h.rate_idx];
                if ms {
                    let e = bands[sw];
                    mid_side(&mut l[..e], &mut r[..e]);
                }
                (&bands[sw..], 0, sw)
            } else {
                (&SFB_SHORT_BANDS[h.rate_idx], 0, 0)
            };
            let nb = (bands.len() - 1) / 3;
            for w in 0..3 {
                let last = (0..nb).rev().find(|&b| nz(&r[bands[3 * b + w]..bands[3 * b + w + 1]])).map_or(0, |b| b + 1);
                for b in first_band..nb {
                    let (s, e) = (bands[3 * b + w], bands[3 * b + w + 1]);
                    if b < last {
                        if ms {
                            mid_side(&mut l[s..e], &mut r[s..e]);
                        }
                    } else {
                        // The last band has no scale factor of its own: it repeats the one before.
                        let idx = sf_off + 3 * b.min(nb - 2) + w;
                        apply(&mut l[s..e], &mut r[s..e], g1.sf[idx.min(38)]);
                    }
                }
            }
        }
    }

    /// Reorders short blocks, runs the alias reduction and IMDCT, and returns 576 time-domain subband samples.
    fn hybrid(&mut self, h: &Header, gr: usize, ch: usize) -> [f32; 576] {
        let t = tables();
        let g = &self.gcs[gr][ch];
        let xr = &mut self.xr[gr][ch];
        let mut out = [0f32; 576];
        let mut win = [[0f32; 192]; 3];
        let mut split = 32;
        if g.is_short() {
            let (bands, nb): (&[usize], usize) = if g.mixed {
                split = 2;
                let sw = SWITCH[h.rate_idx];
                let b = &SFB_MIXED_BANDS[h.rate_idx][sw..];
                (b, (b.len() - 1) / 3)
            } else {
                split = 0;
                (&SFB_SHORT_BANDS[h.rate_idx][..], 13)
            };
            for b in 0..nb {
                let fs = bands[3 * b] / 3;
                let width = bands[3 * b + 1] - bands[3 * b];
                for (w, win_w) in win.iter_mut().enumerate() {
                    for k in 0..width {
                        win_w[fs + k] = xr[bands[3 * b + w] + k];
                    }
                }
            }
        }
        // Alias reduction between neighbouring subbands of long blocks.
        if !g.is_short() || g.mixed {
            const C: [f64; 8] = [-0.6, -0.535, -0.33, -0.185, -0.095, -0.041, -0.0142, -0.0037];
            let last = if g.mixed { 1 } else { 31 };
            for sb in 1..=last {
                for (i, c) in C.iter().enumerate() {
                    let (cs, ca) = (1.0 / (1.0 + c * c).sqrt(), c / (1.0 + c * c).sqrt());
                    let (lo, hi) = (sb * 18 - 1 - i, sb * 18 + i);
                    let (a, b) = (xr[lo] as f64, xr[hi] as f64);
                    xr[lo] = (a * cs - b * ca) as f32;
                    xr[hi] = (b * cs + a * ca) as f32;
                }
            }
        }
        let long_win = match g.block {
            Block::Start => &t.win[1],
            Block::End => &t.win[3],
            _ => &t.win[0],
        };
        for sb in 0..32 {
            let ov = &mut self.overlap[ch][sb];
            let mut y = [0f32; 36];
            if sb < split {
                let x = &xr[sb * 18..sb * 18 + 18];
                imdct36(x, &t.cos36, long_win, &mut y);
            } else {
                for (w, win_w) in win.iter().enumerate() {
                    let x = &win_w[sb * 6..sb * 6 + 6];
                    for i in 0..12 {
                        y[6 + 6 * w + i] += x.iter().zip(&t.cos12[i]).map(|(a, b)| a * b).sum::<f32>() * t.sin12[i];
                    }
                }
            }
            for i in 0..18 {
                out[sb * 18 + i] = y[i] + ov[i];
                ov[i] = y[18 + i];
            }
        }
        // Frequency inversion: odd samples of odd subbands change sign.
        for sb in (1..32).step_by(2) {
            for i in (1..18).step_by(2) {
                out[sb * 18 + i] = -out[sb * 18 + i];
            }
        }
        out
    }

    fn synthesis(&mut self, ch: usize, sub: &[f32; 576], out: &mut [f32], nch: usize, base: usize) {
        for slot in 0..18 {
            let s: [f32; 32] = std::array::from_fn(|k| sub[k * 18 + slot]);
            let mut pcm = [0f32; 32];
            polyphase(&mut self.v[ch], &s, &mut pcm);
            for (j, p) in pcm.iter().enumerate() {
                out[(base + slot * 32 + j) * nch + ch] = *p;
            }
        }
    }

    fn decode_frame(&mut self, f: &[u8]) -> Result<()> {
        let h = Header::parse(f).ok_or(Error::DecodeError("mp3: bad frame header"))?;
        if h.layer != 3 {
            return Err(Error::Unsupported("mp3: only layer III is supported"));
        }
        let nch = h.channels();
        let ngr = if h.version == Version::V1 { 2 } else { 1 };
        self.spec = AudioSpec::new(h.rate, Channels::for_count(nch));
        self.out.clear();
        self.out.resize(h.frames() * nch, 0.0);
        let off = 4 + if h.crc { 2 } else { 0 };
        let si = h.side_info_len();
        if f.len() < off + si {
            return err("mp3: frame shorter than its side info");
        }
        let (mdb, scfsi) = self.side_info(&h, &mut Bits::at(&f[off..off + si], 0))?;
        let main = &f[off + si..];
        let have = self.res.len();
        let mut buf = Vec::new();
        let underflow = mdb > have;
        if !underflow {
            buf.extend_from_slice(&self.res[have - mdb..]);
        }
        buf.extend_from_slice(main);
        self.res.extend_from_slice(main);
        if self.res.len() > 511 {
            self.res.drain(..self.res.len() - 511);
        }
        if underflow {
            // Current limit: a frame whose reservoir bytes are missing (stream start or a seek) is output as silence,
            // upgrade to decoding the granules that lie fully inside the available bytes.
            return Ok(());
        }
        let mut pos = 0;
        for gr in 0..ngr {
            for ch in 0..nch {
                let mut b = Bits::at(&buf, pos);
                let part2 = self.scale_factors(&h, &mut b, gr, ch, &scfsi);
                let part23 = self.gcs[gr][ch].part23;
                let Some(part3) = part23.checked_sub(part2) else { return err("mp3: part2_3_length is too small") };
                let g = self.gcs[gr][ch].clone();
                self.gcs[gr][ch].rzero = Self::huffman(&g, &mut b, part3, &mut self.xr[gr][ch]);
                if b.over {
                    return err("mp3: main data ends early");
                }
                pos += part23;
            }
        }
        let mut out = std::mem::take(&mut self.out);
        for gr in 0..ngr {
            for ch in 0..nch {
                let g = self.gcs[gr][ch].clone();
                Self::requantize(&h, &g, &mut self.xr[gr][ch]);
            }
            if nch == 2 {
                self.stereo(&h, gr);
            }
            for ch in 0..nch {
                let sub = self.hybrid(&h, gr, ch);
                self.synthesis(ch, &sub, &mut out, nch, gr * 576);
            }
        }
        self.out = out;
        Ok(())
    }
}

impl AudioDecoder for Mp3Decoder {
    fn reset(&mut self) {
        self.res.clear();
        self.overlap = [[[0.0; 18]; 32]; 2];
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
