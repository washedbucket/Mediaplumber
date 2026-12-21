//! Vorbis I decoder: header parsing (codebooks, floor 1, residues 0-2, mappings, modes), packet decoding with
//! channel coupling, and the windowed IMDCT with overlap-add. Floors 0 and 1 are read.
//! Written from the Vorbis I specification; the floor dB table is the specification's own data.

use std::f64::consts::PI;

use crate::core::audio::{AudioSpec, Channels, GenericAudioBufferRef};
use crate::core::codecs::CodecInfo;
use crate::core::codecs::audio::{AudioCodecParameters, AudioDecoder, AudioDecoderOptions};
use crate::core::errors::{Error, Result};
use crate::core::formats::Packet;
use crate::impls::dct::Dct4;

#[allow(clippy::excessive_precision)]
#[rustfmt::skip]
pub(crate) static INVERSE_DB: [f32; 256] = [
    1.0649863e-07, 1.1341951e-07, 1.2079015e-07, 1.2863978e-07,
    1.3699951e-07, 1.4590251e-07, 1.5538408e-07, 1.6548181e-07,
    1.7623575e-07, 1.8768855e-07, 1.9988561e-07, 2.1287530e-07,
    2.2670913e-07, 2.4144197e-07, 2.5713223e-07, 2.7384213e-07,
    2.9163793e-07, 3.1059021e-07, 3.3077411e-07, 3.5226968e-07,
    3.7516214e-07, 3.9954229e-07, 4.2550680e-07, 4.5315863e-07,
    4.8260743e-07, 5.1396998e-07, 5.4737065e-07, 5.8294187e-07,
    6.2082472e-07, 6.6116941e-07, 7.0413592e-07, 7.4989464e-07,
    7.9862701e-07, 8.5052630e-07, 9.0579828e-07, 9.6466216e-07,
    1.0273513e-06, 1.0941144e-06, 1.1652161e-06, 1.2409384e-06,
    1.3215816e-06, 1.4074654e-06, 1.4989305e-06, 1.5963394e-06,
    1.7000785e-06, 1.8105592e-06, 1.9282195e-06, 2.0535261e-06,
    2.1869758e-06, 2.3290978e-06, 2.4804557e-06, 2.6416497e-06,
    2.8133190e-06, 2.9961443e-06, 3.1908506e-06, 3.3982101e-06,
    3.6190449e-06, 3.8542308e-06, 4.1047004e-06, 4.3714470e-06,
    4.6555282e-06, 4.9580707e-06, 5.2802740e-06, 5.6234160e-06,
    5.9888572e-06, 6.3780469e-06, 6.7925283e-06, 7.2339451e-06,
    7.7040476e-06, 8.2047000e-06, 8.7378876e-06, 9.3057248e-06,
    9.9104632e-06, 1.0554501e-05, 1.1240392e-05, 1.1970856e-05,
    1.2748789e-05, 1.3577278e-05, 1.4459606e-05, 1.5399272e-05,
    1.6400004e-05, 1.7465768e-05, 1.8600792e-05, 1.9809576e-05,
    2.1096914e-05, 2.2467911e-05, 2.3928002e-05, 2.5482978e-05,
    2.7139006e-05, 2.8902651e-05, 3.0780908e-05, 3.2781225e-05,
    3.4911534e-05, 3.7180282e-05, 3.9596466e-05, 4.2169667e-05,
    4.4910090e-05, 4.7828601e-05, 5.0936773e-05, 5.4246931e-05,
    5.7772202e-05, 6.1526565e-05, 6.5524908e-05, 6.9783085e-05,
    7.4317983e-05, 7.9147585e-05, 8.4291040e-05, 8.9768747e-05,
    9.5602426e-05, 0.00010181521, 0.00010843174, 0.00011547824,
    0.00012298267, 0.00013097477, 0.00013948625, 0.00014855085,
    0.00015820453, 0.00016848555, 0.00017943469, 0.00019109536,
    0.00020351382, 0.00021673929, 0.00023082423, 0.00024582449,
    0.00026179955, 0.00027881276, 0.00029693158, 0.00031622787,
    0.00033677814, 0.00035866388, 0.00038197188, 0.00040679456,
    0.00043323036, 0.00046138411, 0.00049136745, 0.00052329927,
    0.00055730621, 0.00059352311, 0.00063209358, 0.00067317058,
    0.00071691700, 0.00076350630, 0.00081312324, 0.00086596457,
    0.00092223983, 0.00098217216, 0.0010459992,  0.0011139742,
    0.0011863665,  0.0012634633,  0.0013455702,  0.0014330129,
    0.0015261382,  0.0016253153,  0.0017309374,  0.0018434235,
    0.0019632195,  0.0020908006,  0.0022266726,  0.0023713743,
    0.0025254795,  0.0026895994,  0.0028643847,  0.0030505286,
    0.0032487691,  0.0034598925,  0.0036847358,  0.0039241906,
    0.0041792066,  0.0044507950,  0.0047400328,  0.0050480668,
    0.0053761186,  0.0057254891,  0.0060975636,  0.0064938176,
    0.0069158225,  0.0073652516,  0.0078438871,  0.0083536271,
    0.0088964928,  0.009474637,   0.010090352,   0.010746080,
    0.011444421,   0.012188144,   0.012980198,   0.013823725,
    0.014722068,   0.015678791,   0.016697687,   0.017782797,
    0.018938423,   0.020169149,   0.021479854,   0.022875735,
    0.024362330,   0.025945531,   0.027631618,   0.029427276,
    0.031339626,   0.033376252,   0.035545228,   0.037855157,
    0.040315199,   0.042935108,   0.045725273,   0.048696758,
    0.051861348,   0.055231591,   0.058820850,   0.062643361,
    0.066714279,   0.071049749,   0.075666962,   0.080584227,
    0.085821044,   0.091398179,   0.097337747,   0.10366330,
    0.11039993,    0.11757434,    0.12521498,    0.13335215,
    0.14201813,    0.15124727,    0.16107617,    0.17154380,
    0.18269168,    0.19456402,    0.20720788,    0.22067342,
    0.23501402,    0.25028656,    0.26655159,    0.28387361,
    0.30232132,    0.32196786,    0.34289114,    0.36517414,
    0.38890521,    0.41417847,    0.44109412,    0.46975890,
    0.50028648,    0.53279791,    0.56742212,    0.60429640,
    0.64356699,    0.68538959,    0.72993007,    0.77736504,
    0.82788260,    0.88168307,    0.9389798,     1.0,
];

fn err<T>(m: &'static str) -> Result<T> {
    Err(Error::DecodeError(m))
}

/// Bits needed to represent `x` (the specification's `ilog`).
pub(crate) fn ilog(x: u32) -> u32 {
    32 - x.leading_zeros()
}

/// LSB-first bit reader.
struct Bits<'a> {
    d: &'a [u8],
    pos: usize,
}

impl<'a> Bits<'a> {
    fn read(&mut self, n: u32) -> Result<u32> {
        let mut v = 0u32;
        for i in 0..n {
            let b = self.d.get(self.pos >> 3).ok_or(Error::DecodeError("vorbis: packet ends early"))?;
            v |= ((b >> (self.pos & 7)) as u32 & 1) << i;
            self.pos += 1;
        }
        Ok(v)
    }

    fn flag(&mut self) -> Result<bool> {
        Ok(self.read(1)? != 0)
    }
}

const LEAF: u32 = 0x8000_0000;

struct Codebook {
    dim: usize,
    /// Binary tree of codewords: each node holds two children, 0 for none, `LEAF | entry` for a leaf.
    nodes: Vec<[u32; 2]>,
    vq: Vec<f32>,
}

impl Codebook {
    fn read(b: &mut Bits) -> Result<Codebook> {
        if b.read(24)? != 0x56_43_42 {
            return err("vorbis: bad codebook sync");
        }
        let dim = b.read(16)? as usize;
        let entries = b.read(24)? as usize;
        let mut lens = vec![0u32; entries];
        if b.flag()? {
            let mut cur = b.read(5)? + 1;
            let mut e = 0;
            while e < entries {
                let n = b.read(ilog((entries - e) as u32))? as usize;
                if e + n > entries || cur > 32 {
                    return err("vorbis: bad ordered codebook");
                }
                lens[e..e + n].fill(cur);
                e += n;
                cur += 1;
            }
        } else {
            let sparse = b.flag()?;
            for l in lens.iter_mut() {
                *l = if sparse && !b.flag()? { 0 } else { b.read(5)? + 1 };
            }
        }
        let mut cb = Codebook { dim, nodes: vec![[0, 0]], vq: Vec::new() };
        let mut full = vec![false];
        for (e, &l) in lens.iter().enumerate() {
            if l > 0 && !cb.insert(&mut full, 0, 0, l as usize, e as u32) {
                return err("vorbis: overspecified codebook");
            }
        }
        let lookup = b.read(4)?;
        if lookup == 1 || lookup == 2 {
            let float = |x: u32| {
                let mant = (x & 0x1f_ffff) as f64;
                let v = mant * 2f64.powi(((x >> 21) & 0x3ff) as i32 - 788);
                if x & 0x8000_0000 != 0 { -v } else { v }
            };
            let min = float(b.read(32)?);
            let delta = float(b.read(32)?);
            let bits = b.read(4)? + 1;
            let seq = b.flag()?;
            let values = if lookup == 1 {
                let mut r = (entries as f64).powf(1.0 / dim.max(1) as f64).floor() as usize;
                while (r + 1).pow(dim as u32) <= entries {
                    r += 1;
                }
                while r > 0 && r.pow(dim as u32) > entries {
                    r -= 1;
                }
                r
            } else {
                entries * dim
            };
            let mult: Vec<f64> = (0..values).map(|_| b.read(bits).map(|v| v as f64)).collect::<Result<_>>()?;
            if entries * dim > 1 << 24 {
                return Err(Error::LimitError("vorbis: codebook is too large"));
            }
            let mut vq = Vec::with_capacity(entries * dim);
            for e in 0..entries {
                let (mut last, mut div) = (0.0, 1usize);
                for i in 0..dim {
                    let m = if lookup == 1 { mult[(e / div) % values.max(1)] } else { mult[e * dim + i] };
                    let v = m * delta + min + last;
                    if seq {
                        last = v;
                    }
                    vq.push(v as f32);
                    div = div.saturating_mul(values.max(1));
                }
            }
            cb.vq = vq;
        } else if lookup != 0 {
            return err("vorbis: bad codebook lookup type");
        }
        Ok(cb)
    }

    /// Puts `entry` at the leftmost free codeword of length `len` below `node`.
    fn insert(&mut self, full: &mut Vec<bool>, node: usize, depth: usize, len: usize, entry: u32) -> bool {
        if full[node] {
            return false;
        }
        for bit in 0..2 {
            let c = self.nodes[node][bit];
            let placed = if depth + 1 == len {
                if c == 0 {
                    self.nodes[node][bit] = LEAF | entry;
                    true
                } else {
                    false
                }
            } else if c & LEAF != 0 {
                false
            } else {
                let child = if c == 0 {
                    self.nodes.push([0, 0]);
                    full.push(false);
                    let i = self.nodes.len() - 1;
                    self.nodes[node][bit] = i as u32;
                    i
                } else {
                    c as usize
                };
                self.insert(full, child, depth + 1, len, entry)
            };
            if placed {
                let done = |c: u32, full: &Vec<bool>| c != 0 && (c & LEAF != 0 || full[c as usize]);
                full[node] = done(self.nodes[node][0], full) && done(self.nodes[node][1], full);
                return true;
            }
        }
        false
    }

    fn scalar(&self, b: &mut Bits) -> Result<usize> {
        let mut node = 0;
        loop {
            let c = self.nodes[node][b.read(1)? as usize];
            if c == 0 {
                return err("vorbis: bad codeword");
            }
            if c & LEAF != 0 {
                return Ok((c & !LEAF) as usize);
            }
            node = c as usize;
        }
    }

    fn vector(&self, b: &mut Bits) -> Result<&[f32]> {
        let e = self.scalar(b)?;
        self.vq.get(e * self.dim..(e + 1) * self.dim).ok_or(Error::DecodeError("vorbis: codebook has no vectors"))
    }
}

struct Floor1 {
    class_of: Vec<usize>,
    dims: Vec<usize>,
    subs: Vec<u32>,
    master: Vec<usize>,
    books: Vec<Vec<i32>>,
    mult: i32,
    x: Vec<i32>,
    /// Indices of `x` in ascending order of value.
    sorted: Vec<usize>,
    /// Nearest smaller and larger earlier point for each point.
    neighbors: Vec<(usize, usize)>,
}

impl Floor1 {
    fn read(b: &mut Bits, books: usize) -> Result<Floor1> {
        let parts = b.read(5)? as usize;
        let class_of: Vec<usize> = (0..parts).map(|_| b.read(4).map(|v| v as usize)).collect::<Result<_>>()?;
        let nclasses = class_of.iter().max().map_or(0, |m| m + 1);
        let (mut dims, mut subs, mut master, mut cbooks) = (Vec::new(), Vec::new(), Vec::new(), Vec::new());
        for _ in 0..nclasses {
            dims.push(b.read(3)? as usize + 1);
            let sub = b.read(2)?;
            subs.push(sub);
            master.push(if sub > 0 { b.read(8)? as usize } else { 0 });
            let mut bk = Vec::new();
            for _ in 0..1 << sub {
                bk.push(b.read(8)? as i32 - 1);
            }
            if master[master.len() - 1] >= books || bk.iter().any(|&v| v >= books as i32) {
                return err("vorbis: floor refers to a missing codebook");
            }
            cbooks.push(bk);
        }
        let mult = b.read(2)? as i32 + 1;
        let rangebits = b.read(4)?;
        let mut x = vec![0, 1 << rangebits];
        for &c in &class_of {
            for _ in 0..dims[c] {
                x.push(b.read(rangebits)? as i32);
            }
        }
        let n = x.len();
        let mut sorted: Vec<usize> = (0..n).collect();
        sorted.sort_by_key(|&i| x[i]);
        let mut neighbors = vec![(0, 1); n];
        for i in 2..n {
            let lo = (0..i).filter(|&j| x[j] < x[i]).max_by_key(|&j| x[j]);
            let hi = (0..i).filter(|&j| x[j] > x[i]).min_by_key(|&j| x[j]);
            match (lo, hi) {
                (Some(l), Some(h)) => neighbors[i] = (l, h),
                _ => return err("vorbis: floor has repeated points"),
            }
        }
        Ok(Floor1 { class_of, dims, subs, master, books: cbooks, mult, x, sorted, neighbors })
    }

    /// Decodes a packet's floor into `half` linear amplitudes, or `None` when the channel carries no floor.
    fn decode(&self, b: &mut Bits, books: &[Codebook], half: usize) -> Result<Option<Vec<f32>>> {
        if !b.flag()? {
            return Ok(None);
        }
        let range = [256, 128, 86, 64][self.mult as usize - 1];
        let n = self.x.len();
        let mut y = vec![0i32; n];
        y[0] = b.read(ilog(range as u32 - 1))? as i32;
        y[1] = b.read(ilog(range as u32 - 1))? as i32;
        let mut at = 2;
        for &c in &self.class_of {
            let (dim, sub) = (self.dims[c], self.subs[c]);
            let mask = (1u32 << sub) - 1;
            let mut cval = if sub > 0 { books[self.master[c]].scalar(b)? as u32 } else { 0 };
            for _ in 0..dim {
                let book = self.books[c][(cval & mask) as usize];
                cval >>= sub;
                y[at] = if book >= 0 { books[book as usize].scalar(b)? as i32 } else { 0 };
                at += 1;
            }
        }
        // Reconstruct the amplitudes of the points the encoder skipped.
        let mut fin = vec![0i32; n];
        let mut used = vec![false; n];
        fin[0] = y[0];
        fin[1] = y[1];
        used[0] = true;
        used[1] = true;
        for i in 2..n {
            let (lo, hi) = self.neighbors[i];
            let pred = predict(self.x[lo], fin[lo], self.x[hi], fin[hi], self.x[i]);
            let val = y[i];
            let (high_room, low_room) = (range - pred, pred);
            let room = 2 * high_room.min(low_room);
            if val != 0 {
                used[lo] = true;
                used[hi] = true;
                used[i] = true;
                fin[i] = if val >= room {
                    if high_room > low_room { val - low_room + pred } else { pred - val + high_room - 1 }
                } else if val & 1 == 1 {
                    pred - (val + 1) / 2
                } else {
                    pred + val / 2
                };
            } else {
                fin[i] = pred;
            }
        }
        let mut floor = vec![0i32; half];
        let (mut lx, mut ly) = (0i32, fin[self.sorted[0]] * self.mult);
        let mut hx = 0;
        for &i in &self.sorted[1..] {
            if used[i] {
                hx = self.x[i];
                let hy = fin[i] * self.mult;
                line(&mut floor, lx, ly, hx, hy);
                lx = hx;
                ly = hy;
            }
        }
        if (hx as usize) < half {
            floor[hx as usize..].fill(ly);
        }
        Ok(Some(floor.into_iter().map(|v| INVERSE_DB[v.clamp(0, 255) as usize]).collect()))
    }
}

/// Floor type 0: a line spectral pair curve (the old floor, still allowed by the format).
struct Floor0 {
    order: usize,
    amplitude_bits: u32,
    amplitude_offset: f32,
    book_list: Vec<usize>,
    /// For each of the two block sizes, the Bark-scale slot of every spectrum line.
    maps: [Vec<i32>; 2],
    bark_map_size: usize,
}

fn bark(x: f64) -> f64 {
    13.1 * (0.00074 * x).atan() + 2.24 * (0.000_000_018_5 * x * x).atan() + 0.0001 * x
}

impl Floor0 {
    fn read(b: &mut Bits, books: usize, bs: [usize; 2]) -> Result<Floor0> {
        let order = b.read(8)? as usize;
        let rate = b.read(16)? as f64;
        let bark_map_size = b.read(16)? as usize;
        let amplitude_bits = b.read(6)?;
        let amplitude_offset = b.read(8)? as f32;
        let count = b.read(4)? as usize + 1;
        let book_list: Vec<usize> = (0..count).map(|_| b.read(8).map(|v| v as usize)).collect::<Result<_>>()?;
        if order == 0 || bark_map_size == 0 || book_list.iter().any(|&v| v >= books) {
            return err("vorbis: bad floor 0 setup");
        }
        let maps = bs.map(|n| {
            let half = n / 2;
            let scale = bark_map_size as f64 / bark(0.5 * rate).max(f64::MIN_POSITIVE);
            let mut m: Vec<i32> = (0..half)
                .map(|i| {
                    ((bark(rate * i as f64 / n as f64) * scale).floor() as i64).min(bark_map_size as i64 - 1) as i32
                })
                .collect();
            m.push(-1);
            m
        });
        Ok(Floor0 { order, amplitude_bits, amplitude_offset, book_list, maps, bark_map_size })
    }

    fn decode(&self, b: &mut Bits, books: &[Codebook], half: usize, long: bool) -> Result<Option<Vec<f32>>> {
        let amplitude = b.read(self.amplitude_bits)?;
        if amplitude == 0 {
            return Ok(None);
        }
        let book = *self
            .book_list
            .get(b.read(ilog(self.book_list.len() as u32))? as usize)
            .ok_or(Error::DecodeError("vorbis: floor 0 refers to a missing book"))?;
        let mut coef: Vec<f32> = Vec::with_capacity(self.order + 8);
        let mut last = 0.0f32;
        while coef.len() < self.order {
            let v = books[book].vector(b)?;
            let start = coef.len();
            coef.extend(v.iter().map(|&x| x + last));
            last = coef[coef.len() - 1];
            if coef.len() == start {
                return err("vorbis: floor 0 book has no dimensions");
            }
        }
        let map = &self.maps[long as usize];
        let amp = amplitude as f64 * self.amplitude_offset as f64 / ((1u64 << self.amplitude_bits) - 1) as f64;
        let mut out = Vec::with_capacity(half);
        let mut i = 0;
        while i < half {
            let slot = map[i];
            let omega = std::f64::consts::PI * slot as f64 / self.bark_map_size as f64;
            let cw = omega.cos();
            let (mut p, mut q);
            if self.order & 1 == 1 {
                p = 1.0 - cw * cw;
                q = 0.25;
                for j in 0..=(self.order - 3) / 2 {
                    let d = (coef[2 * j + 1] as f64).cos() - cw;
                    p *= 4.0 * d * d;
                }
                for j in 0..=(self.order - 1) / 2 {
                    let d = (coef[2 * j] as f64).cos() - cw;
                    q *= 4.0 * d * d;
                }
            } else {
                p = (1.0 - cw) / 2.0;
                q = (1.0 + cw) / 2.0;
                for j in 0..self.order / 2 {
                    let d = (coef[2 * j + 1] as f64).cos() - cw;
                    p *= 4.0 * d * d;
                    let d = (coef[2 * j] as f64).cos() - cw;
                    q *= 4.0 * d * d;
                }
            }
            let value = (0.115_129_25 * (amp / (p + q).sqrt() - self.amplitude_offset as f64)).exp() as f32;
            // Every line of the same Bark slot shares one value.
            while i < half && map[i] == slot {
                out.push(value);
                i += 1;
            }
        }
        Ok(Some(out))
    }
}

/// Either floor type of a stream.
enum Floor {
    Zero(Floor0),
    One(Floor1),
}

impl Floor {
    fn read(b: &mut Bits, books: usize, bs: [usize; 2]) -> Result<Floor> {
        match b.read(16)? {
            0 => Floor0::read(b, books, bs).map(Floor::Zero),
            1 => Floor1::read(b, books).map(Floor::One),
            _ => err("vorbis: bad floor type"),
        }
    }

    fn decode(&self, b: &mut Bits, books: &[Codebook], half: usize, long: bool) -> Result<Option<Vec<f32>>> {
        match self {
            Floor::Zero(f) => f.decode(b, books, half, long),
            Floor::One(f) => f.decode(b, books, half),
        }
    }
}

pub(crate) fn predict(x0: i32, y0: i32, x1: i32, y1: i32, x: i32) -> i32 {
    let (dy, adx) = (y1 - y0, x1 - x0);
    let off = (dy.abs() * (x - x0)) / adx;
    if dy < 0 { y0 - off } else { y0 + off }
}

pub(crate) fn line(floor: &mut [i32], x0: i32, y0: i32, x1: i32, y1: i32) {
    let (dy, adx) = (y1 - y0, x1 - x0);
    if adx <= 0 {
        return;
    }
    let base = dy / adx;
    let sy = if dy < 0 { base - 1 } else { base + 1 };
    let ady = dy.abs() - base.abs() * adx;
    let (mut y, mut err) = (y0, 0);
    if let Some(f) = floor.get_mut(x0 as usize) {
        *f = y;
    }
    for x in x0 + 1..x1 {
        err += ady;
        if err >= adx {
            err -= adx;
            y += sy;
        } else {
            y += base;
        }
        if let Some(f) = floor.get_mut(x as usize) {
            *f = y;
        }
    }
}

struct Residue {
    kind: u32,
    begin: usize,
    end: usize,
    psize: usize,
    classes: usize,
    classbook: usize,
    books: Vec<[i32; 8]>,
}

impl Residue {
    fn read(b: &mut Bits, nbooks: usize) -> Result<Residue> {
        let kind = b.read(16)?;
        if kind > 2 {
            return err("vorbis: bad residue type");
        }
        let (begin, end, psize) = (b.read(24)? as usize, b.read(24)? as usize, b.read(24)? as usize + 1);
        let classes = b.read(6)? as usize + 1;
        let classbook = b.read(8)? as usize;
        let mut cascade = Vec::new();
        for _ in 0..classes {
            let low = b.read(3)?;
            let high = if b.flag()? { b.read(5)? } else { 0 };
            cascade.push(high << 3 | low);
        }
        let mut books = Vec::new();
        for c in cascade {
            let mut row = [-1i32; 8];
            for (p, slot) in row.iter_mut().enumerate() {
                if c >> p & 1 == 1 {
                    *slot = b.read(8)? as i32;
                    if *slot as usize >= nbooks {
                        return err("vorbis: residue refers to a missing codebook");
                    }
                }
            }
            books.push(row);
        }
        if classbook >= nbooks {
            return err("vorbis: residue refers to a missing class book");
        }
        Ok(Residue { kind, begin, end, psize, classes, classbook, books })
    }

    /// Adds the decoded residue into `out` (one vector per channel handled together).
    fn decode(&self, b: &mut Bits, books: &[Codebook], out: &mut [Vec<f32>], skip: &[bool]) -> Result<()> {
        let len = out[0].len();
        let end = self.end.min(len);
        if end <= self.begin {
            return Ok(());
        }
        let nparts = (end - self.begin) / self.psize;
        let cb = &books[self.classbook];
        let cw = cb.dim.max(1);
        let mut classes = vec![vec![0usize; nparts + cw]; out.len()];
        for pass in 0..8 {
            let mut p = 0;
            while p < nparts {
                if pass == 0 {
                    for (j, cl) in classes.iter_mut().enumerate() {
                        if !skip[j] {
                            let mut t = cb.scalar(b)?;
                            for i in (0..cw).rev() {
                                cl[p + i] = t % self.classes;
                                t /= self.classes;
                            }
                        }
                    }
                }
                for _ in 0..cw {
                    if p >= nparts {
                        break;
                    }
                    for j in 0..out.len() {
                        if skip[j] {
                            continue;
                        }
                        let book = self.books[classes[j][p]][pass];
                        if book < 0 {
                            continue;
                        }
                        let book = &books[book as usize];
                        let at = self.begin + p * self.psize;
                        if self.kind == 0 {
                            let step = self.psize / book.dim.max(1);
                            for i in 0..step {
                                let v = book.vector(b)?;
                                for (k, &x) in v.iter().enumerate() {
                                    if let Some(o) = out[j].get_mut(at + i + k * step) {
                                        *o += x;
                                    }
                                }
                            }
                        } else {
                            let mut i = 0;
                            while i < self.psize {
                                let v = book.vector(b)?;
                                for (k, &x) in v.iter().enumerate() {
                                    if let Some(o) = out[j].get_mut(at + i + k) {
                                        *o += x;
                                    }
                                }
                                i += book.dim.max(1);
                            }
                        }
                    }
                    p += 1;
                }
            }
        }
        Ok(())
    }
}

struct Mapping {
    /// (magnitude, angle) channel pairs.
    coupling: Vec<(usize, usize)>,
    mux: Vec<usize>,
    floors: Vec<usize>,
    residues: Vec<usize>,
}

struct Setup {
    channels: usize,
    bs: [usize; 2],
    books: Vec<Codebook>,
    floors: Vec<Floor>,
    residues: Vec<Residue>,
    mappings: Vec<Mapping>,
    /// (blockflag, mapping) per mode.
    modes: Vec<(bool, usize)>,
}

fn read_setup(ident: &[u8], setup: &[u8]) -> Result<Setup> {
    if ident.len() < 30 || ident[0] != 1 || &ident[1..7] != b"vorbis" {
        return err("vorbis: bad identification header");
    }
    let channels = ident[11] as usize;
    let (b0, b1) = ((ident[28] & 15) as u32, (ident[28] >> 4) as u32);
    if channels == 0 || !(6..=13).contains(&b0) || !(6..=13).contains(&b1) || b0 > b1 {
        return err("vorbis: bad block sizes");
    }
    if setup.len() < 7 || setup[0] != 5 || &setup[1..7] != b"vorbis" {
        return err("vorbis: bad setup header");
    }
    let mut b = Bits { d: setup, pos: 56 };
    let nbooks = b.read(8)? as usize + 1;
    let books = (0..nbooks).map(|_| Codebook::read(&mut b)).collect::<Result<Vec<_>>>()?;
    for _ in 0..b.read(6)? + 1 {
        if b.read(16)? != 0 {
            return err("vorbis: bad time domain transform");
        }
    }
    let floors =
        (0..b.read(6)? + 1).map(|_| Floor::read(&mut b, nbooks, [1 << b0, 1 << b1])).collect::<Result<Vec<_>>>()?;
    let residues = (0..b.read(6)? + 1).map(|_| Residue::read(&mut b, nbooks)).collect::<Result<Vec<_>>>()?;
    let mut mappings = Vec::new();
    for _ in 0..b.read(6)? + 1 {
        if b.read(16)? != 0 {
            return err("vorbis: bad mapping type");
        }
        let nsub = if b.flag()? { b.read(4)? as usize + 1 } else { 1 };
        let mut coupling = Vec::new();
        if b.flag()? {
            for _ in 0..b.read(8)? + 1 {
                let bits = ilog(channels as u32 - 1);
                let (m, a) = (b.read(bits)? as usize, b.read(bits)? as usize);
                if m == a || m >= channels || a >= channels {
                    return err("vorbis: bad channel coupling");
                }
                coupling.push((m, a));
            }
        }
        if b.read(2)? != 0 {
            return err("vorbis: reserved mapping bits are set");
        }
        let mux: Vec<usize> = if nsub > 1 {
            (0..channels).map(|_| b.read(4).map(|v| v as usize)).collect::<Result<_>>()?
        } else {
            vec![0; channels]
        };
        if mux.iter().any(|&m| m >= nsub) {
            return err("vorbis: bad submap index");
        }
        let (mut fl, mut re) = (Vec::new(), Vec::new());
        for _ in 0..nsub {
            b.read(8)?;
            let (f, r) = (b.read(8)? as usize, b.read(8)? as usize);
            if f >= floors.len() || r >= residues.len() {
                return err("vorbis: mapping refers to a missing floor or residue");
            }
            fl.push(f);
            re.push(r);
        }
        mappings.push(Mapping { coupling, mux, floors: fl, residues: re });
    }
    let mut modes = Vec::new();
    for _ in 0..b.read(6)? + 1 {
        let flag = b.flag()?;
        b.read(32)?;
        let m = b.read(8)? as usize;
        if m >= mappings.len() {
            return err("vorbis: mode refers to a missing mapping");
        }
        modes.push((flag, m));
    }
    Ok(Setup { channels, bs: [1 << b0, 1 << b1], books, floors, residues, mappings, modes })
}

/// Output channel for each WAVE-order slot, from Vorbis' channel order.
fn wave_order(n: usize) -> Vec<usize> {
    match n {
        3 => vec![0, 2, 1],
        5 => vec![0, 2, 1, 3, 4],
        6 => vec![0, 2, 1, 5, 3, 4],
        7 => vec![0, 2, 1, 6, 5, 3, 4],
        8 => vec![0, 2, 1, 7, 5, 6, 3, 4],
        _ => (0..n).collect(),
    }
}

pub struct VorbisDecoder {
    params: AudioCodecParameters,
    info: CodecInfo,
    spec: AudioSpec,
    s: Setup,
    dct: [Dct4; 2],
    /// Rising window slopes for the short and long blocks.
    slopes: [Vec<f32>; 2],
    order: Vec<usize>,
    prev_n: usize,
    leftover: Vec<Vec<f32>>,
    out: Vec<f32>,
}

impl VorbisDecoder {
    pub(crate) fn boxed(params: &AudioCodecParameters, _o: &AudioDecoderOptions) -> Result<Box<dyn AudioDecoder>> {
        let extra = params.extra_data.as_deref().ok_or(Error::Unsupported("vorbis: header packets are required"))?;
        let mut heads: Vec<&[u8]> = Vec::new();
        let mut at = 0;
        while at + 4 <= extra.len() {
            let n = u32::from_be_bytes(extra[at..at + 4].try_into().unwrap()) as usize;
            heads.push(extra.get(at + 4..at + 4 + n).ok_or(Error::DecodeError("vorbis: truncated header packets"))?);
            at += 4 + n;
        }
        if heads.len() < 3 {
            return err("vorbis: expected three header packets");
        }
        let s = read_setup(heads[0], heads[2])?;
        let rate = u32::from_le_bytes(heads[0][12..16].try_into().unwrap());
        let slope = |l: usize| {
            (0..l)
                .map(|i| (PI / 2.0 * (PI / 2.0 * (i as f64 + 0.5) / l as f64).sin().powi(2)).sin() as f32)
                .collect::<Vec<_>>()
        };
        let slopes = [slope(s.bs[0] / 2), slope(s.bs[1] / 2)];
        let dct = [Dct4::new(s.bs[0] / 2), Dct4::new(s.bs[1] / 2)];
        let n = s.channels;
        Ok(Box::new(VorbisDecoder {
            params: params.clone(),
            info: CodecInfo { short_name: "vorbis", long_name: "Vorbis", profiles: &[] },
            spec: AudioSpec::new(rate, Channels::for_count(n)),
            order: wave_order(n),
            leftover: vec![Vec::new(); n],
            s,
            dct,
            slopes,
            prev_n: 0,
            out: Vec::new(),
        }))
    }

    fn decode_packet(&mut self, data: &[u8]) -> Result<()> {
        self.out.clear();
        let mut b = Bits { d: data, pos: 0 };
        if b.flag()? {
            return err("vorbis: not an audio packet");
        }
        let s = &self.s;
        let (long, mapping) = *s
            .modes
            .get(b.read(ilog(s.modes.len() as u32 - 1))? as usize)
            .ok_or(Error::DecodeError("vorbis: bad mode"))?;
        let (prev_long, next_long) = if long { (b.flag()?, b.flag()?) } else { (false, false) };
        let n = s.bs[long as usize];
        let half = n / 2;
        let m = &s.mappings[mapping];
        let nch = s.channels;
        // Floors.
        let mut floors: Vec<Option<Vec<f32>>> = Vec::new();
        for ch in 0..nch {
            let f = &s.floors[m.floors[m.mux[ch]]];
            floors.push(f.decode(&mut b, &s.books, half, long)?);
        }
        let mut skip: Vec<bool> = floors.iter().map(Option::is_none).collect();
        for &(mag, ang) in &m.coupling {
            if !skip[mag] || !skip[ang] {
                skip[mag] = false;
                skip[ang] = false;
            }
        }
        // Residues, one submap at a time.
        let mut res = vec![vec![0f32; half]; nch];
        for sub in 0..m.floors.len() {
            let chans: Vec<usize> = (0..nch).filter(|&c| m.mux[c] == sub).collect();
            if chans.is_empty() {
                continue;
            }
            let r = &s.residues[m.residues[sub]];
            let flags: Vec<bool> = chans.iter().map(|&c| skip[c]).collect();
            if r.kind == 2 {
                if flags.iter().all(|&f| f) {
                    continue;
                }
                let mut work = vec![vec![0f32; half * chans.len()]];
                r.decode(&mut b, &s.books, &mut work, &[false])?;
                for (i, &c) in chans.iter().enumerate() {
                    for k in 0..half {
                        res[c][k] = work[0][k * chans.len() + i];
                    }
                }
            } else {
                let mut work: Vec<Vec<f32>> = chans.iter().map(|_| vec![0f32; half]).collect();
                r.decode(&mut b, &s.books, &mut work, &flags)?;
                for (w, &c) in work.into_iter().zip(&chans) {
                    res[c] = w;
                }
            }
        }
        // Inverse channel coupling, last step first.
        for &(mag, ang) in m.coupling.iter().rev() {
            #[allow(clippy::needless_range_loop)]
            for k in 0..half {
                let (mv, av) = (res[mag][k], res[ang][k]);
                let (nm, na) = if mv > 0.0 {
                    if av > 0.0 { (mv, mv - av) } else { (mv + av, mv) }
                } else if av > 0.0 {
                    (mv, mv + av)
                } else {
                    (mv - av, mv)
                };
                res[mag][k] = nm;
                res[ang][k] = na;
            }
        }
        // Window for this block size and neighbours.
        let (ls, rs) =
            (if long && !prev_long { s.bs[0] / 2 } else { half }, if long && !next_long { s.bs[0] / 2 } else { half });
        let slope = |len: usize| &self.slopes[(len == s.bs[1] / 2 && s.bs[0] != s.bs[1]) as usize];
        let mut window = vec![0f32; n];
        let ls_start = n / 4 - ls / 2;
        for (i, w) in window.iter_mut().enumerate().take(half) {
            *w = if i < ls_start {
                0.0
            } else if i < ls_start + ls {
                slope(ls)[i - ls_start]
            } else {
                1.0
            };
        }
        let rs_start = 3 * n / 4 - rs / 2;
        #[allow(clippy::needless_range_loop)]
        for i in half..n {
            window[i] = if i < rs_start {
                1.0
            } else if i < rs_start + rs {
                slope(rs)[rs - 1 - (i - rs_start)]
            } else {
                0.0
            };
        }
        // Transform, window and overlap-add.
        let dct = &self.dct[long as usize];
        let produced = if self.prev_n == 0 { 0 } else { self.prev_n / 4 + n / 4 };
        let mut pcm = vec![vec![0f32; produced]; nch];
        for ch in 0..nch {
            let y: Vec<f32> = match &floors[ch] {
                Some(f) => {
                    let spec: Vec<f32> = res[ch].iter().zip(f).map(|(a, b)| a * b).collect();
                    dct.imdct(&spec, 1.0).iter().zip(&window).map(|(a, w)| a * w).collect()
                }
                None => vec![0.0; n],
            };
            if self.prev_n != 0 {
                let left = &self.leftover[ch];
                #[allow(clippy::needless_range_loop)]
                for k in 0..produced {
                    let mi = k as isize + (n / 4) as isize - (self.prev_n / 4) as isize;
                    let cur = if mi >= 0 && (mi as usize) < half { y[mi as usize] } else { 0.0 };
                    pcm[ch][k] = left.get(k).copied().unwrap_or(0.0) + cur;
                }
            }
            self.leftover[ch] = y[half..].to_vec();
        }
        self.prev_n = n;
        self.out.reserve(produced * nch);
        #[allow(clippy::needless_range_loop)]
        for k in 0..produced {
            for &c in &self.order {
                self.out.push(pcm[c][k].clamp(-1.0, 1.0));
            }
        }
        Ok(())
    }
}

impl AudioDecoder for VorbisDecoder {
    fn reset(&mut self) {
        self.prev_n = 0;
        self.leftover.iter_mut().for_each(Vec::clear);
    }

    fn codec_info(&self) -> &CodecInfo {
        &self.info
    }

    fn codec_params(&self) -> &AudioCodecParameters {
        &self.params
    }

    fn decode(&mut self, packet: &Packet) -> Result<GenericAudioBufferRef<'_>> {
        self.decode_packet(&packet.data)?;
        Ok(GenericAudioBufferRef { spec: &self.spec, samples: &self.out })
    }

    fn last_decoded(&self) -> GenericAudioBufferRef<'_> {
        GenericAudioBufferRef { spec: &self.spec, samples: &self.out }
    }
}
