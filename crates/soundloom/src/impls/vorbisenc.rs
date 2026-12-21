//! Vorbis I encoder, the counterpart of `vorbis.rs`. One block size (2048) is used for every packet, so each block is a
//! full-overlap window; the spectrum of each channel is split into a floor type 1 curve (31 posts, bisection order, fit to
//! the band RMS) and a residue type 1 that holds `spectrum / floor` as scalar quantized values in partitions of 16 (an
//! all-zero partition costs one bit). Huffman codebooks are built when the encoder is created, so the quantizer step
//! (which follows the requested bitrate) is baked into the setup header. There is no channel coupling, no short blocks
//! and no psychoacoustic model: the output is valid but larger than libvorbis at the same quality.

use std::cmp::Reverse;
use std::collections::BinaryHeap;
use std::f64::consts::PI;

use crate::impls::dct::Dct4;
use crate::impls::vorbis::{INVERSE_DB, ilog, line, predict};

const BLOCK: usize = 2048;
const HALF: usize = BLOCK / 2;
const MULT: i32 = 2;
const RANGE: i32 = 128;
const RANGE_BITS: u32 = 10;
const PART: usize = 16;
const QMAX: i32 = 32;
const POSTS: [i32; 31] = [
    2, 4, 6, 8, 10, 12, 14, 16, 20, 24, 28, 32, 40, 48, 56, 64, 80, 96, 112, 128, 160, 192, 224, 256, 320, 384, 448,
    512, 640, 768, 896,
];

/// Least significant bit first, the way Vorbis packs bits.
#[derive(Default)]
struct Bits {
    out: Vec<u8>,
    acc: u64,
    n: u32,
}

impl Bits {
    fn put(&mut self, v: u32, n: u32) {
        if n == 0 {
            return;
        }
        self.acc |= (u64::from(v) & ((1u64 << n) - 1)) << self.n;
        self.n += n;
        while self.n >= 8 {
            self.out.push(self.acc as u8);
            self.acc >>= 8;
            self.n -= 8;
        }
    }

    fn finish(mut self) -> Vec<u8> {
        if self.n > 0 {
            self.out.push(self.acc as u8);
        }
        self.out
    }
}

/// Vorbis' 32 bit float: 21 bit mantissa, 10 bit exponent biased by 788, sign on top.
fn pack_float(x: f64) -> u32 {
    if x == 0.0 {
        return 0;
    }
    let a = x.abs();
    let mut e = a.log2().floor() as i32;
    let mut mant = (a / 2f64.powi(e - 20)).round() as u32;
    if mant >= 1 << 21 {
        mant >>= 1;
        e += 1;
    }
    ((e + 768) as u32) << 21 | mant | if x < 0.0 { 1 << 31 } else { 0 }
}

fn unpack_float(x: u32) -> f64 {
    let v = f64::from(x & 0x1f_ffff) * 2f64.powi(((x >> 21) & 0x3ff) as i32 - 788);
    if x & 0x8000_0000 != 0 { -v } else { v }
}

/// Huffman code lengths for the given weights.
fn huffman(weights: &[u64]) -> Vec<u32> {
    let n = weights.len();
    let mut heap = BinaryHeap::new();
    let mut parent = vec![usize::MAX; 2 * n];
    for (i, &w) in weights.iter().enumerate() {
        heap.push(Reverse((w.max(1), i)));
    }
    let mut next = n;
    while heap.len() > 1 {
        let Reverse((wa, a)) = heap.pop().unwrap();
        let Reverse((wb, b)) = heap.pop().unwrap();
        parent[a] = next;
        parent[b] = next;
        heap.push(Reverse((wa + wb, next)));
        next += 1;
    }
    (0..n)
        .map(|i| {
            let (mut d, mut x) = (0, i);
            while parent[x] != usize::MAX {
                x = parent[x];
                d += 1;
            }
            d
        })
        .collect()
}

/// Gives every entry, in order, the lowest free codeword of its length, as the format defines; `None` when a length
/// cannot be placed.
fn assign(lens: &[u32]) -> Option<Vec<u32>> {
    const LEAF: i64 = -1;
    fn place(
        nodes: &mut Vec<[i64; 2]>,
        full: &mut Vec<bool>,
        node: usize,
        depth: u32,
        len: u32,
        code: u32,
    ) -> Option<u32> {
        if full[node] {
            return None;
        }
        for bit in 0..2usize {
            let c = nodes[node][bit];
            let found = if depth + 1 == len {
                if c == 0 {
                    nodes[node][bit] = LEAF;
                    Some(code << 1 | bit as u32)
                } else {
                    None
                }
            } else if c == LEAF {
                None
            } else {
                let child = if c == 0 {
                    nodes.push([0, 0]);
                    full.push(false);
                    nodes[node][bit] = nodes.len() as i64 - 1;
                    nodes.len() - 1
                } else {
                    c as usize
                };
                place(nodes, full, child, depth + 1, len, code << 1 | bit as u32)
            };
            if found.is_some() {
                let done = |c: i64, full: &Vec<bool>| c != 0 && (c == LEAF || full[c as usize]);
                full[node] = done(nodes[node][0], full) && done(nodes[node][1], full);
                return found;
            }
        }
        None
    }
    let (mut nodes, mut full) = (vec![[0i64, 0]], vec![false]);
    lens.iter().map(|&l| place(&mut nodes, &mut full, 0, 0, l, 0)).collect()
}

struct Book {
    lens: Vec<u32>,
    codes: Vec<u32>,
    /// Lookup type 1 with one dimension: entry `e` decodes to `e * delta + min`.
    lookup: Option<(f64, f64, u32)>,
}

impl Book {
    fn new(lens: Vec<u32>, lookup: Option<(f64, f64, u32)>) -> Option<Book> {
        let codes = assign(&lens)?;
        Some(Book { lens, codes, lookup })
    }

    fn write(&self, w: &mut Bits) {
        w.put(0x56_43_42, 24);
        w.put(1, 16);
        w.put(self.lens.len() as u32, 24);
        w.put(0, 1);
        w.put(0, 1);
        for &l in &self.lens {
            w.put(l - 1, 5);
        }
        match self.lookup {
            None => w.put(0, 4),
            Some((min, delta, bits)) => {
                w.put(1, 4);
                w.put(pack_float(min), 32);
                w.put(pack_float(delta), 32);
                w.put(bits - 1, 4);
                w.put(0, 1);
                for e in 0..self.lens.len() as u32 {
                    w.put(e, bits);
                }
            }
        }
    }

    /// Writes entry `e`'s codeword, root bit first.
    fn emit(&self, w: &mut Bits, e: usize) {
        let l = self.lens[e];
        for i in (0..l).rev() {
            w.put(self.codes[e] >> i & 1, 1);
        }
    }
}

struct Floor {
    x: Vec<i32>,
    sorted: Vec<usize>,
    neighbors: Vec<(usize, usize)>,
}

impl Floor {
    fn new() -> Floor {
        let mut order = Vec::new();
        let mut spans = std::collections::VecDeque::from([(0usize, POSTS.len())]);
        while let Some((lo, hi)) = spans.pop_front() {
            if lo < hi {
                let mid = (lo + hi) / 2;
                order.push(POSTS[mid]);
                spans.push_back((lo, mid));
                spans.push_back((mid + 1, hi));
            }
        }
        let mut x = vec![0, HALF as i32];
        x.extend(order);
        let n = x.len();
        let mut sorted: Vec<usize> = (0..n).collect();
        sorted.sort_by_key(|&i| x[i]);
        let mut neighbors = vec![(0, 1); n];
        for i in 2..n {
            let lo = (0..i).filter(|&j| x[j] < x[i]).max_by_key(|&j| x[j]).unwrap();
            let hi = (0..i).filter(|&j| x[j] > x[i]).min_by_key(|&j| x[j]).unwrap();
            neighbors[i] = (lo, hi);
        }
        Floor { x, sorted, neighbors }
    }

    /// The floor index (0..RANGE) of each post whose amplitude is nearest the band RMS around it.
    fn targets(&self, spec: &[f32]) -> Vec<i32> {
        let n = self.x.len();
        let mut at = vec![0i32; n];
        for (k, &i) in self.sorted.iter().enumerate() {
            let prev = if k == 0 { self.x[i] } else { self.x[self.sorted[k - 1]] };
            let next = if k + 1 == n { self.x[i] } else { self.x[self.sorted[k + 1]] };
            let lo = ((prev + self.x[i]) / 2) as usize;
            let hi = (((self.x[i] + next) / 2) as usize).clamp(lo + 1, HALF);
            let lo = lo.min(hi - 1);
            let rms = (spec[lo..hi].iter().map(|v| f64::from(*v).powi(2)).sum::<f64>() / (hi - lo) as f64).sqrt() * 1.2;
            let ln = rms.max(1e-9).ln();
            let best = (0..RANGE)
                .min_by(|&a, &b| {
                    let da = (f64::from(INVERSE_DB[(a * MULT) as usize]).ln() - ln).abs();
                    let db = (f64::from(INVERSE_DB[(b * MULT) as usize]).ln() - ln).abs();
                    da.total_cmp(&db)
                })
                .unwrap();
            at[i] = best;
        }
        at
    }

    /// The values to transmit for each post and the amplitude curve the decoder will rebuild from them.
    fn encode(&self, target: &[i32]) -> (Vec<i32>, Vec<f32>) {
        let n = self.x.len();
        let mut vals = vec![0i32; n];
        let mut fin = vec![0i32; n];
        let mut used = vec![false; n];
        (vals[0], vals[1], fin[0], fin[1]) = (target[0], target[1], target[0], target[1]);
        used[0] = true;
        used[1] = true;
        for i in 2..n {
            let (lo, hi) = self.neighbors[i];
            let pred = predict(self.x[lo], fin[lo], self.x[hi], fin[hi], self.x[i]);
            let (high_room, low_room) = (RANGE - pred, pred);
            let room = 2 * high_room.min(low_room);
            let unwrap = |val: i32| {
                if val >= room {
                    if high_room > low_room { val - low_room + pred } else { pred - val + high_room - 1 }
                } else if val & 1 == 1 {
                    pred - (val + 1) / 2
                } else {
                    pred + val / 2
                }
            };
            let val = if target[i] == pred { 0 } else { (1..RANGE).find(|&v| unwrap(v) == target[i]).unwrap_or(0) };
            vals[i] = val;
            if val != 0 {
                used[lo] = true;
                used[hi] = true;
                used[i] = true;
                fin[i] = unwrap(val);
            } else {
                fin[i] = pred;
            }
        }
        let mut floor = vec![0i32; HALF];
        let (mut lx, mut ly) = (0i32, fin[self.sorted[0]] * MULT);
        let mut hx = 0;
        for &i in &self.sorted[1..] {
            if used[i] {
                hx = self.x[i];
                let hy = fin[i] * MULT;
                line(&mut floor, lx, ly, hx, hy);
                lx = hx;
                ly = hy;
            }
        }
        if (hx as usize) < HALF {
            floor[hx as usize..].fill(ly);
        }
        (vals, floor.into_iter().map(|v| INVERSE_DB[v.clamp(0, 255) as usize]).collect())
    }
}

pub struct VorbisEncoder {
    channels: usize,
    rate: u32,
    bitrate: u32,
    delta: f64,
    /// Bins at or above this index are not coded.
    lines: usize,
    floor: Floor,
    floor_book: Book,
    class_book: Book,
    value_book: Book,
    dct: Dct4,
    window: Vec<f32>,
    buf: Vec<Vec<f32>>,
    samples: u64,
    blocks: u64,
    packets: Vec<(Vec<u8>, i64)>,
}

impl VorbisEncoder {
    pub fn new(channels: usize, sample_rate: u32, bitrate: u32) -> Result<VorbisEncoder, &'static str> {
        if channels == 0 || channels > 2 {
            return Err("vorbis: one or two channels");
        }
        if sample_rate == 0 {
            return Err("vorbis: the sample rate is zero");
        }
        let per_channel = (f64::from(bitrate) / 1000.0 / channels as f64).max(8.0);
        let delta = unpack_float(pack_float((0.7 * (64.0 / per_channel).powf(0.9)).clamp(0.2, 3.0)));
        let floor_weights: Vec<u64> = (0..RANGE).map(|v| (1e6 / (1.0 + f64::from(v)).powf(1.5)) as u64 + 1).collect();
        let mut floor_lens = huffman(&floor_weights);
        floor_lens.sort_unstable();
        let floor_book = Book::new(floor_lens, None).ok_or("vorbis: floor codebook")?;
        let class_book = Book::new(vec![1, 1], None).ok_or("vorbis: class codebook")?;
        let lookup = Some((-f64::from(QMAX) * delta, delta, 7));
        let value_book = (0..8)
            .find_map(|flat| {
                let skew = 1.4 * delta / f64::from(1 << flat);
                let weights: Vec<u64> =
                    (-QMAX..=QMAX).map(|q| (1e7 * (-skew * f64::from(q.abs())).exp()) as u64 + 100).collect();
                Book::new(huffman(&weights), lookup)
            })
            .ok_or("vorbis: value codebook")?;
        let slope = |i: usize| (PI / 2.0 * (PI / 2.0 * (i as f64 + 0.5) / HALF as f64).sin().powi(2)).sin() as f32;
        let window = (0..BLOCK).map(|i| if i < HALF { slope(i) } else { slope(BLOCK - 1 - i) }).collect();
        let cutoff = (per_channel * 280.0).clamp(4000.0, 20000.0);
        let lines = ((cutoff / (f64::from(sample_rate) / 2.0)) * HALF as f64).ceil().min(HALF as f64) as usize;
        Ok(VorbisEncoder {
            lines,
            channels,
            rate: sample_rate,
            bitrate,
            delta,
            floor: Floor::new(),
            floor_book,
            class_book,
            value_book,
            dct: Dct4::new(HALF),
            window,
            buf: vec![vec![0.0; HALF]; channels],
            samples: 0,
            blocks: 0,
            packets: Vec::new(),
        })
    }

    /// The identification, comment and setup packets.
    pub fn headers(&self) -> [Vec<u8>; 3] {
        let mut id = vec![1];
        id.extend_from_slice(b"vorbis");
        id.extend_from_slice(&0u32.to_le_bytes());
        id.push(self.channels as u8);
        id.extend_from_slice(&self.rate.to_le_bytes());
        id.extend_from_slice(&0i32.to_le_bytes());
        id.extend_from_slice(&(self.bitrate as i32).to_le_bytes());
        id.extend_from_slice(&0i32.to_le_bytes());
        id.push(11 | 11 << 4);
        id.push(1);
        let vendor = b"Mediaplumber";
        let mut comment = vec![3];
        comment.extend_from_slice(b"vorbis");
        comment.extend_from_slice(&(vendor.len() as u32).to_le_bytes());
        comment.extend_from_slice(vendor);
        comment.extend_from_slice(&0u32.to_le_bytes());
        comment.push(1);
        [id, comment, self.setup()]
    }

    fn setup(&self) -> Vec<u8> {
        let mut w = Bits::default();
        w.put(5, 8);
        for c in b"vorbis" {
            w.put(u32::from(*c), 8);
        }
        w.put(2, 8);
        self.floor_book.write(&mut w);
        self.class_book.write(&mut w);
        self.value_book.write(&mut w);
        w.put(0, 6);
        w.put(0, 16);
        w.put(0, 6);
        w.put(1, 16);
        w.put(POSTS.len() as u32, 5);
        for _ in POSTS {
            w.put(0, 4);
        }
        w.put(0, 3);
        w.put(0, 2);
        w.put(1, 8);
        w.put(MULT as u32 - 1, 2);
        w.put(RANGE_BITS, 4);
        for &x in &self.floor.x[2..] {
            w.put(x as u32, RANGE_BITS);
        }
        w.put(0, 6);
        w.put(1, 16);
        w.put(0, 24);
        w.put(HALF as u32, 24);
        w.put(PART as u32 - 1, 24);
        w.put(1, 6);
        w.put(1, 8);
        w.put(0, 3);
        w.put(0, 1);
        w.put(1, 3);
        w.put(0, 1);
        w.put(2, 8);
        w.put(0, 6);
        w.put(0, 16);
        w.put(0, 1);
        w.put(0, 1);
        w.put(0, 2);
        w.put(0, 8);
        w.put(0, 8);
        w.put(0, 8);
        w.put(0, 6);
        w.put(0, 1);
        w.put(0, 16);
        w.put(0, 16);
        w.put(0, 8);
        w.put(1, 1);
        w.finish()
    }

    pub fn push_pcm(&mut self, interleaved: &[f32]) {
        for part in interleaved.chunks(HALF * self.channels) {
            for frame in part.chunks_exact(self.channels) {
                for (c, s) in frame.iter().enumerate() {
                    self.buf[c].push(s.clamp(-1.0, 1.0));
                }
            }
            self.samples += (part.len() / self.channels) as u64;
            while self.buf[0].len() >= BLOCK {
                self.block();
            }
        }
    }

    /// Audio packets with the granule position at their end.
    pub fn finish(mut self) -> Vec<(Vec<u8>, i64)> {
        if self.samples == 0 {
            return Vec::new();
        }
        let need = self.samples.div_ceil(HALF as u64) + 1;
        while self.blocks < need {
            for b in &mut self.buf {
                if b.len() < BLOCK {
                    b.resize(BLOCK, 0.0);
                }
            }
            self.block();
        }
        self.packets
    }

    fn block(&mut self) {
        let m = 2.0 / HALF as f64;
        let mut spectra: Vec<Vec<f32>> = Vec::new();
        for c in 0..self.channels {
            let z: Vec<f32> = self.buf[c][..BLOCK].iter().zip(&self.window).map(|(a, w)| a * w).collect();
            spectra.push(self.dct.mdct(&z, m));
            self.buf[c].drain(..HALF);
        }
        let active: Vec<bool> = spectra.iter().map(|s| s.iter().any(|v| v.abs() > 1e-9)).collect();
        let mut w = Bits::default();
        w.put(0, 1);
        let mut quant: Vec<Vec<i32>> = vec![Vec::new(); self.channels];
        for c in 0..self.channels {
            if !active[c] {
                w.put(0, 1);
                continue;
            }
            let (vals, curve) = self.floor.encode(&self.floor.targets(&spectra[c]));
            w.put(1, 1);
            w.put(vals[0] as u32, ilog(RANGE as u32 - 1));
            w.put(vals[1] as u32, ilog(RANGE as u32 - 1));
            for &v in &vals[2..] {
                self.floor_book.emit(&mut w, v as usize);
            }
            quant[c] = spectra[c]
                .iter()
                .zip(&curve)
                .enumerate()
                .map(|(k, (s, f))| {
                    if k >= self.lines {
                        return 0;
                    }
                    ((f64::from(*s) / f64::from(*f) / self.delta).round() as i32).clamp(-QMAX, QMAX)
                })
                .collect();
        }
        if active.iter().any(|&a| a) {
            for p in 0..HALF / PART {
                let coded: Vec<bool> = (0..self.channels)
                    .map(|c| active[c] && quant[c][p * PART..(p + 1) * PART].iter().any(|&q| q != 0))
                    .collect();
                for c in (0..self.channels).filter(|&c| active[c]) {
                    self.class_book.emit(&mut w, coded[c] as usize);
                }
                for c in (0..self.channels).filter(|&c| coded[c]) {
                    for &q in &quant[c][p * PART..(p + 1) * PART] {
                        self.value_book.emit(&mut w, (q + QMAX) as usize);
                    }
                }
            }
        }
        let granule = if self.blocks == 0 { 0 } else { ((self.blocks * HALF as u64).min(self.samples)) as i64 };
        self.blocks += 1;
        self.packets.push((w.finish(), granule));
    }
}
