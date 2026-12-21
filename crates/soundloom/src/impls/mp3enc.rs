//! This file is the MP3 encoder of the `soundloom` crate. It turns PCM audio into MPEG audio frames. It holds the bitrate and sample rate tables, the Huffman table pairs, a bit writer, and the logic that plans how each granule is quantised and coded within the bit budget.
//!
//!
//! - `BITRATES` and `RATES`: the allowed bitrates and sample rates.
//! - `ALIAS`, `LINBITS`, `PLAIN`: constants used by the alias reduction and Huffman coding.
//! - `MIN_GAIN`, `MAX_IX`, `CODEC_DELAY`, `DECODER_DELAY`, `RESERVOIR`: encoder limits and delays.
//! - `Tables` and `tables()`: the Huffman tables, built once and shared.
//! - `Bits`: a bit writer with `put` for writing values of a given width.
//! - `plan`, `pair_cost`, `region_best`, `quad_index`, `quad_cost`: choose the table and cost for each region of the spectrum.
//! - `put_pairs`: writes the coded pairs of a region.

use std::collections::VecDeque;
use std::f64::consts::PI;
use std::sync::OnceLock;

use crate::impls::mp3tables::*;

const BITRATES: [u32; 14] = [32, 40, 48, 56, 64, 80, 96, 112, 128, 160, 192, 224, 256, 320];
const RATES: [u32; 3] = [44_100, 48_000, 32_000];
const ALIAS: [f64; 8] = [-0.6, -0.535, -0.33, -0.185, -0.095, -0.041, -0.0142, -0.0037];
const LINBITS: [u32; 32] =
    [0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 1, 2, 3, 4, 6, 8, 10, 13, 4, 5, 6, 7, 8, 9, 11, 13];
const PLAIN: [usize; 13] = [1, 2, 3, 5, 6, 7, 8, 9, 10, 11, 12, 13, 15];
const MIN_GAIN: i32 = 140;
const MAX_IX: u32 = 8206;
const CODEC_DELAY: usize = 1057;
const DECODER_DELAY: usize = 529;
const RESERVOIR: usize = 511;

struct Tables {
    window: [f32; 512],
    matrix: Vec<[f32; 64]>,
    cos36: Vec<[f32; 36]>,
    win36: [f32; 36],
    alias: [(f32, f32); 8],
}

fn tables() -> &'static Tables {
    static T: OnceLock<Tables> = OnceLock::new();
    T.get_or_init(|| {
        let mut window = [0f32; 512];
        for (w, d) in window.iter_mut().zip(SYNTHESIS_D.iter()) {
            *w = d / 32.0;
        }
        let matrix = (0..32)
            .map(|k| {
                let mut r = [0f32; 64];
                for (i, c) in r.iter_mut().enumerate() {
                    *c = ((2 * k + 1) as f64 * (i as f64 - 16.0) * PI / 64.0).cos() as f32;
                }
                r
            })
            .collect();
        let cos36 = (0..18)
            .map(|m| {
                let mut r = [0f32; 36];
                for (i, c) in r.iter_mut().enumerate() {
                    *c = (PI / 72.0 * ((2 * i + 1 + 18) * (2 * m + 1)) as f64).cos() as f32;
                }
                r
            })
            .collect();
        let mut win36 = [0f32; 36];
        for (i, w) in win36.iter_mut().enumerate() {
            *w = (PI / 36.0 * (i as f64 + 0.5)).sin() as f32;
        }
        let mut alias = [(0f32, 0f32); 8];
        for (a, c) in alias.iter_mut().zip(ALIAS) {
            let d = (1.0 + c * c).sqrt();
            *a = ((1.0 / d) as f32, (c / d) as f32);
        }
        Tables { window, matrix, cos36, win36, alias }
    })
}

struct Pairs {
    codes: &'static [u32],
    bits: &'static [u8],
    wrap: usize,
    lin: u32,
}

fn pairs(id: usize) -> Pairs {
    let (codes, bits, wrap): (&'static [u32], &'static [u8], usize) = match id {
        1 => (&MPEG_CODES_1[..], &MPEG_BITS_1[..], 2),
        2 => (&MPEG_CODES_2[..], &MPEG_BITS_2[..], 3),
        3 => (&MPEG_CODES_3[..], &MPEG_BITS_3[..], 3),
        5 => (&MPEG_CODES_5[..], &MPEG_BITS_5[..], 4),
        6 => (&MPEG_CODES_6[..], &MPEG_BITS_6[..], 4),
        7 => (&MPEG_CODES_7[..], &MPEG_BITS_7[..], 6),
        8 => (&MPEG_CODES_8[..], &MPEG_BITS_8[..], 6),
        9 => (&MPEG_CODES_9[..], &MPEG_BITS_9[..], 6),
        10 => (&MPEG_CODES_10[..], &MPEG_BITS_10[..], 8),
        11 => (&MPEG_CODES_11[..], &MPEG_BITS_11[..], 8),
        12 => (&MPEG_CODES_12[..], &MPEG_BITS_12[..], 8),
        13 => (&MPEG_CODES_13[..], &MPEG_BITS_13[..], 16),
        15 => (&MPEG_CODES_15[..], &MPEG_BITS_15[..], 16),
        16..=23 => (&MPEG_CODES_16[..], &MPEG_BITS_16[..], 16),
        _ => (&MPEG_CODES_24[..], &MPEG_BITS_24[..], 16),
    };
    Pairs { codes, bits, wrap, lin: LINBITS[id] }
}

struct Bits {
    bytes: Vec<u8>,
    n: usize,
}

impl Bits {
    fn new() -> Bits {
        Bits { bytes: Vec::new(), n: 0 }
    }

    fn put(&mut self, v: u32, n: u32) {
        for i in (0..n).rev() {
            if self.n.is_multiple_of(8) {
                self.bytes.push(0);
            }
            if (v >> i) & 1 == 1 {
                let last = self.bytes.len() - 1;
                self.bytes[last] |= 0x80 >> (self.n % 8);
            }
            self.n += 1;
        }
    }
}

struct Plan {
    bits: usize,
    big: usize,
    count1: usize,
    table: [usize; 3],
    region0: usize,
    region1: usize,
    quad_table: usize,
    ends: [usize; 3],
}

fn pair_cost(abs: &[u32; 576], lo: usize, hi: usize, id: usize) -> usize {
    let p = pairs(id);
    let mut cost = 0;
    let mut i = lo;
    while i < hi {
        let (x, y) = (abs[i] as usize, abs[i + 1] as usize);
        cost += p.bits[x.min(15) * p.wrap + y.min(15)] as usize;
        if p.lin > 0 {
            if x >= 15 {
                cost += p.lin as usize;
            }
            if y >= 15 {
                cost += p.lin as usize;
            }
        }
        cost += (x > 0) as usize + (y > 0) as usize;
        i += 2;
    }
    cost
}

fn region_best(abs: &[u32; 576], lo: usize, hi: usize) -> (usize, usize) {
    if hi <= lo {
        return (0, 0);
    }
    let max = abs[lo..hi].iter().copied().max().unwrap_or(0) as usize;
    if max == 0 {
        return (0, 0);
    }
    let mut best = (0usize, usize::MAX);
    // Tables 16 to 23 share one code and 24 to 31 another, differing in escape width: of each, only the narrowest
    // that reaches the largest value can be the cheapest.
    let escape = |family: std::ops::Range<usize>| family.into_iter().find(|&id| max <= 14 + (1usize << LINBITS[id]));
    for id in PLAIN.iter().copied().chain(escape(16..24)).chain(escape(24..32)) {
        let lin = LINBITS[id];
        let limit = if lin == 0 { pairs(id).wrap - 1 } else { 14 + (1usize << lin) };
        if max > limit {
            continue;
        }
        let cost = pair_cost(abs, lo, hi, id);
        if cost < best.1 {
            best = (id, cost);
        }
    }
    best
}

fn quad_index(abs: &[u32; 576], at: usize) -> usize {
    (abs[at] as usize) << 3 | (abs[at + 1] as usize) << 2 | (abs[at + 2] as usize) << 1 | abs[at + 3] as usize
}

fn quad_cost(abs: &[u32; 576], start: usize, count: usize) -> [usize; 2] {
    let mut cost = [0usize; 2];
    for q in 0..count {
        let at = start + 4 * q;
        let idx = quad_index(abs, at);
        let signs = abs[at..at + 4].iter().filter(|&&v| v > 0).count();
        cost[0] += MPEG_QUADS_BITS_A[idx] as usize + signs;
        cost[1] += MPEG_QUADS_BITS_B[idx] as usize + signs;
    }
    cost
}

fn plan(abs: &[u32; 576], sfb: &[usize; 23]) -> Plan {
    let mut e = 576;
    while e > 0 && abs[e - 1] == 0 {
        e -= 1;
    }
    if e & 1 == 1 {
        e += 1;
    }
    let mut count1 = 0;
    while e >= 4 && abs[e - 4..e].iter().all(|&v| v <= 1) {
        e -= 4;
        count1 += 1;
    }
    let b1 = (1..=16).find(|&i| sfb[i] >= e / 3).unwrap_or(16);
    let top = (b1 + 8).min(22);
    let b2 = (b1 + 1..=top).find(|&i| sfb[i] >= 2 * e / 3).unwrap_or(top);
    let ends = [sfb[b1].min(e), sfb[b2].min(e), e];
    let mut table = [0usize; 3];
    let mut bits = 0;
    let mut lo = 0;
    for r in 0..3 {
        let (id, cost) = region_best(abs, lo, ends[r]);
        table[r] = id;
        bits += cost;
        lo = ends[r].max(lo);
    }
    let q = quad_cost(abs, e, count1);
    let quad_table = (q[1] < q[0]) as usize;
    bits += q[quad_table];
    Plan { bits, big: e / 2, count1, table, region0: b1 - 1, region1: b2 - b1 - 1, quad_table, ends }
}

fn put_pairs(w: &mut Bits, abs: &[u32; 576], neg: &[bool; 576], lo: usize, hi: usize, id: usize) {
    if id == 0 || hi <= lo {
        return;
    }
    let p = pairs(id);
    let mut i = lo;
    while i < hi {
        let (x, y) = (abs[i] as usize, abs[i + 1] as usize);
        let k = x.min(15) * p.wrap + y.min(15);
        w.put(p.codes[k], p.bits[k] as u32);
        if p.lin > 0 && x >= 15 {
            w.put((x - 15) as u32, p.lin);
        }
        if x > 0 {
            w.put(neg[i] as u32, 1);
        }
        if p.lin > 0 && y >= 15 {
            w.put((y - 15) as u32, p.lin);
        }
        if y > 0 {
            w.put(neg[i + 1] as u32, 1);
        }
        i += 2;
    }
}

fn put_granule(w: &mut Bits, abs: &[u32; 576], neg: &[bool; 576], plan: &Plan) {
    let mut lo = 0;
    for r in 0..3 {
        put_pairs(w, abs, neg, lo, plan.ends[r], plan.table[r]);
        lo = plan.ends[r].max(lo);
    }
    let start = plan.big * 2;
    for q in 0..plan.count1 {
        let at = start + 4 * q;
        let idx = quad_index(abs, at);
        if plan.quad_table == 0 {
            w.put(MPEG_QUADS_CODES_A[idx], MPEG_QUADS_BITS_A[idx] as u32);
        } else {
            w.put(MPEG_QUADS_CODES_B[idx], MPEG_QUADS_BITS_B[idx] as u32);
        }
        for k in 0..4 {
            if abs[at + k] > 0 {
                w.put(neg[at + k] as u32, 1);
            }
        }
    }
}

fn quantize(xr34: &[f32; 576], gain: i32, abs: &mut [u32; 576]) -> bool {
    let f = 2f64.powf(-0.1875 * (gain - 210) as f64) as f32;
    for (a, x) in abs.iter_mut().zip(xr34) {
        let v = (x * f + 0.4054) as u32;
        if v > MAX_IX {
            return false;
        }
        *a = v;
    }
    true
}

struct Coded {
    abs: [u32; 576],
    neg: [bool; 576],
    plan: Plan,
    gain: i32,
}

fn encode_granule(xr: &[f32; 576], lines: usize, sfb: &[usize; 23], budget: usize) -> Coded {
    let mut xr34 = [0f32; 576];
    let mut neg = [false; 576];
    for i in 0..lines.min(576) {
        xr34[i] = xr[i].abs().powf(0.75);
        neg[i] = xr[i] < 0.0;
    }
    let mut abs = [0u32; 576];
    let (mut lo, mut hi) = (MIN_GAIN, 255);
    while lo < hi {
        let mid = (lo + hi) / 2;
        let fits = quantize(&xr34, mid, &mut abs) && plan(&abs, sfb).bits <= budget;
        if fits {
            hi = mid;
        } else {
            lo = mid + 1;
        }
    }
    quantize(&xr34, lo, &mut abs);
    let plan = plan(&abs, sfb);
    Coded { abs, neg, plan, gain: lo }
}

struct Channel {
    x: [f32; 512],
    prev: [[f32; 18]; 32],
    pending: Vec<f32>,
}

fn analyze(t: &Tables, ch: &mut Channel, input: &[f32]) -> [f32; 576] {
    let mut sb = [[0f32; 18]; 32];
    for slot in 0..18 {
        ch.x.copy_within(0..480, 32);
        for i in 0..32 {
            ch.x[31 - i] = input[slot * 32 + i];
        }
        let mut y = [0f32; 64];
        for (i, yi) in y.iter_mut().enumerate() {
            *yi = (0..8).map(|j| t.window[i + 64 * j] * ch.x[i + 64 * j]).sum();
        }
        for (k, row) in sb.iter_mut().enumerate() {
            row[slot] = t.matrix[k].iter().zip(&y).map(|(a, b)| a * b).sum();
        }
    }
    for row in sb.iter_mut().skip(1).step_by(2) {
        for v in row.iter_mut().skip(1).step_by(2) {
            *v = -*v;
        }
    }
    let mut spec = [0f32; 576];
    for k in 0..32 {
        let mut z = [0f32; 36];
        for i in 0..18 {
            z[i] = ch.prev[k][i] * t.win36[i];
            z[18 + i] = sb[k][i] * t.win36[18 + i];
        }
        for m in 0..18 {
            spec[k * 18 + m] = z.iter().zip(&t.cos36[m]).map(|(a, b)| a * b).sum::<f32>() / 9.0;
        }
    }
    ch.prev = sb;
    for sub in 1..32 {
        for (i, &(cs, ca)) in t.alias.iter().enumerate() {
            let (lo, hi) = (sub * 18 - 1 - i, sub * 18 + i);
            let (a, b) = (spec[lo], spec[hi]);
            spec[lo] = a * cs + b * ca;
            spec[hi] = b * cs - a * ca;
        }
    }
    spec
}

fn cutoff_hz(kbps_per_channel: u32) -> f32 {
    match kbps_per_channel {
        0..=47 => 7_000.0,
        48..=63 => 9_000.0,
        64..=79 => 11_000.0,
        80..=95 => 12_500.0,
        96..=111 => 14_000.0,
        112..=127 => 15_000.0,
        128..=159 => 16_000.0,
        160..=191 => 17_500.0,
        192..=255 => 19_000.0,
        _ => 20_500.0,
    }
}

struct Pending {
    header: [u8; 4],
    side: Vec<u8>,
    start: usize,
    len: usize,
}

pub struct Mp3Encoder {
    channels: usize,
    rate: u32,
    rate_idx: usize,
    kbps: u32,
    br_idx: usize,
    side_len: usize,
    lines: usize,
    padding: u32,
    chan: Vec<Channel>,
    queue: Vec<[[f32; 576]; 2]>,
    m: Vec<u8>,
    m_base: usize,
    payload_start: usize,
    pending: VecDeque<Pending>,
    frames: Vec<u8>,
    frame_count: usize,
    granules: usize,
    samples: usize,
}

impl Mp3Encoder {
    pub fn new(bitrate_kbps: u32, channels: usize, sample_rate: u32) -> Result<Mp3Encoder, &'static str> {
        if channels == 0 || channels > 2 {
            return Err("mp3: one or two channels");
        }
        let rate_idx =
            RATES.iter().position(|&r| r == sample_rate).ok_or("mp3: the sample rate must be 32000, 44100 or 48000")?;
        let br_idx = (0..BITRATES.len()).min_by_key(|&i| BITRATES[i].abs_diff(bitrate_kbps)).unwrap_or(8);
        let kbps = BITRATES[br_idx];
        let lines = ((cutoff_hz(kbps / channels as u32) / (sample_rate as f32 / 2.0)) * 576.0) as usize;
        Ok(Mp3Encoder {
            channels,
            rate: sample_rate,
            rate_idx,
            kbps,
            br_idx,
            side_len: if channels == 1 { 17 } else { 32 },
            lines: lines.min(576),
            padding: 0,
            chan: (0..channels)
                .map(|_| Channel { x: [0.0; 512], prev: [[0.0; 18]; 32], pending: Vec::new() })
                .collect(),
            queue: Vec::new(),
            m: Vec::new(),
            m_base: 0,
            payload_start: 0,
            pending: VecDeque::new(),
            frames: Vec::new(),
            frame_count: 0,
            granules: 0,
            samples: 0,
        })
    }

    pub fn push_pcm(&mut self, interleaved: &[f32]) {
        self.samples += interleaved.len() / self.channels;
        for part in interleaved.chunks(576 * self.channels) {
            for frame in part.chunks_exact(self.channels) {
                for (c, s) in frame.iter().enumerate() {
                    self.chan[c].pending.push(s.clamp(-1.0, 1.0));
                }
            }
            while self.chan[0].pending.len() >= 576 {
                self.granule();
            }
        }
    }

    fn granule(&mut self) {
        let t = tables();
        let mut spec = [[0f32; 576]; 2];
        for (c, ch) in self.chan.iter_mut().enumerate() {
            let input: Vec<f32> = ch.pending.drain(..576).collect();
            spec[c] = analyze(t, ch, &input);
        }
        self.granules += 1;
        self.queue.push(spec);
        if self.queue.len() == 2 {
            let pair = [self.queue[0], self.queue[1]];
            self.queue.clear();
            self.frame(pair);
        }
    }

    fn frame(&mut self, mut spec: [[[f32; 576]; 2]; 2]) {
        let nch = self.channels;
        let mut ms = false;
        if nch == 2 {
            let mut e = [0f64; 4];
            for g in &spec {
                #[allow(clippy::needless_range_loop)]
                for i in 0..576 {
                    let (l, r) = (g[0][i] as f64, g[1][i] as f64);
                    let (m, s) = ((l + r) * 0.5, (l - r) * 0.5);
                    e[0] += l * l;
                    e[1] += r * r;
                    e[2] += m * m;
                    e[3] += s * s;
                }
            }
            ms = e[2] * e[3] < e[0] * e[1] * 0.9;
            if ms {
                for g in spec.iter_mut() {
                    #[allow(clippy::needless_range_loop)]
                    for i in 0..576 {
                        let (l, r) = (g[0][i], g[1][i]);
                        g[0][i] = (l + r) * std::f32::consts::FRAC_1_SQRT_2;
                        g[1][i] = (l - r) * std::f32::consts::FRAC_1_SQRT_2;
                    }
                }
            }
        }
        let base = 144_000 * self.kbps as usize / self.rate as usize;
        let rem = (144_000 * self.kbps as usize % self.rate as usize) as u32;
        self.padding += rem;
        let pad = if self.padding >= self.rate {
            self.padding -= self.rate;
            1
        } else {
            0
        };
        let frame_len = base + pad;
        let payload = frame_len - 4 - self.side_len;
        let abs_len = self.m_base + self.m.len();
        let mdb = self.payload_start - abs_len;
        let allowed = 8 * (payload + mdb);
        let target = 8 * payload / (2 * nch);
        let sfb = &SFB_LONG_BANDS[self.rate_idx];
        let mut w = Bits::new();
        let mut coded: Vec<Coded> = Vec::with_capacity(2 * nch);
        let mut used = 0usize;
        #[allow(clippy::needless_range_loop)]
        for g in 0..2 {
            #[allow(clippy::needless_range_loop)]
            for c in 0..nch {
                let left = 2 * nch - coded.len();
                let fair = (allowed - used) / left;
                let budget = fair.min(target * 3 / 2).min(4095);
                let cg = encode_granule(&spec[g][c], self.lines, sfb, budget);
                put_granule(&mut w, &cg.abs, &cg.neg, &cg.plan);
                used += cg.plan.bits;
                coded.push(cg);
            }
        }
        let mut data = w.bytes;
        let left_over = mdb + payload - data.len();
        if left_over > RESERVOIR {
            data.resize(data.len() + left_over - RESERVOIR, 0);
        }
        let mut sw = Bits::new();
        sw.put(mdb as u32, 9);
        sw.put(0, if nch == 1 { 5 } else { 3 });
        sw.put(0, 4 * nch as u32);
        for g in 0..2 {
            for c in 0..nch {
                let cg = &coded[g * nch + c];
                sw.put(cg.plan.bits as u32, 12);
                sw.put(cg.plan.big as u32, 9);
                sw.put(cg.gain as u32, 8);
                sw.put(0, 4);
                sw.put(0, 1);
                for t in cg.plan.table {
                    sw.put(t as u32, 5);
                }
                sw.put(cg.plan.region0 as u32, 4);
                sw.put(cg.plan.region1 as u32, 3);
                sw.put(0, 1);
                sw.put(0, 1);
                sw.put(cg.plan.quad_table as u32, 1);
            }
        }
        let mode = if nch == 1 { 3 } else { 1 };
        let header = [
            0xFF,
            0xFB,
            (self.br_idx as u8 + 1) << 4 | (self.rate_idx as u8) << 2 | (pad as u8) << 1,
            mode << 6 | (ms as u8) << 5,
        ];
        self.m.extend_from_slice(&data);
        self.pending.push_back(Pending { header, side: sw.bytes, start: self.payload_start, len: payload });
        self.payload_start += payload;
        self.frame_count += 1;
        self.emit(false);
    }

    fn emit(&mut self, flush: bool) {
        while let Some(f) = self.pending.front() {
            let end = f.start + f.len;
            if self.m_base + self.m.len() < end {
                if !flush {
                    break;
                }
                let need = end - self.m_base;
                self.m.resize(need, 0);
            }
            let f = self.pending.pop_front().unwrap();
            self.frames.extend_from_slice(&f.header);
            self.frames.extend_from_slice(&f.side);
            self.frames.extend_from_slice(&self.m[f.start - self.m_base..end - self.m_base]);
        }
        let keep = self.pending.front().map_or(self.m_base + self.m.len(), |f| f.start);
        if keep > self.m_base {
            self.m.drain(..keep - self.m_base);
            self.m_base = keep;
        }
    }

    pub fn finish(mut self) -> Vec<u8> {
        let mut need = (self.samples + CODEC_DELAY).div_ceil(576);
        need += need % 2;
        while self.granules < need {
            let missing = 576 - self.chan[0].pending.len() % 576;
            for ch in self.chan.iter_mut() {
                ch.pending.resize(ch.pending.len() + missing, 0.0);
            }
            self.granule();
        }
        self.emit(true);
        let total = self.frame_count * 1152;
        let pad = total.saturating_sub(CODEC_DELAY + self.samples);
        let delay_field = (CODEC_DELAY - DECODER_DELAY) as u32;
        let pad_field = (pad + DECODER_DELAY).min(4095) as u32;
        let base = 144_000 * self.kbps as usize / self.rate as usize;
        let mut info = vec![0u8; base];
        info[0] = 0xFF;
        info[1] = 0xFB;
        info[2] = (self.br_idx as u8 + 1) << 4 | (self.rate_idx as u8) << 2;
        info[3] = if self.channels == 1 { 3 << 6 } else { 1 << 6 };
        let at = 4 + self.side_len;
        info[at..at + 4].copy_from_slice(b"Info");
        info[at + 4..at + 8].copy_from_slice(&0x0000_000Bu32.to_be_bytes());
        info[at + 8..at + 12].copy_from_slice(&(self.frame_count as u32).to_be_bytes());
        info[at + 12..at + 16].copy_from_slice(&((self.frames.len() + base) as u32).to_be_bytes());
        let ext = at + 20;
        info[ext..ext + 4].copy_from_slice(b"Casc");
        info[ext + 4..ext + 9].copy_from_slice(b"1.0  ");
        info[ext + 21] = (delay_field >> 4) as u8;
        info[ext + 22] = ((delay_field & 15) << 4) as u8 | (pad_field >> 8) as u8;
        info[ext + 23] = (pad_field & 255) as u8;
        let mut out = info;
        out.extend_from_slice(&self.frames);
        out
    }
}
