//! FLAC, the lossless audio codec: a complete decoder (STREAMINFO, every frame header form, constant, verbatim,
//! fixed and LPC subframes, Rice and Rice2 residuals, wasted bits, and the three stereo decorrelation modes, with the
//! frame CRC-16 checked) and an encoder that picks the best fixed predictor per subframe and the best Rice
//! partitioning, with mid/side stereo when it is smaller. Samples are interleaved i32 at the stream's bit depth.

use crate::core::{MediaError, Result};

const BLOCK: usize = 4096;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StreamInfo {
    pub sample_rate: u32,
    pub channels: u32,
    pub bits_per_sample: u32,
    pub total_samples: u64,
    pub min_block: u32,
    pub max_block: u32,
    pub md5: [u8; 16],
}

#[derive(Debug, Clone)]
pub struct Decoded {
    pub info: StreamInfo,
    /// Interleaved samples.
    pub samples: Vec<i32>,
    /// Vorbis comments (TITLE=…, ARTIST=…).
    pub tags: Vec<String>,
}

fn err(s: &str) -> MediaError {
    MediaError::Codec(format!("FLAC: {s}"))
}

struct Bits<'a> {
    data: &'a [u8],
    /// in bits
    pos: usize,
}

impl<'a> Bits<'a> {
    fn new(data: &'a [u8]) -> Self {
        Self { data, pos: 0 }
    }
    fn bit(&mut self) -> Result<u32> {
        let byte = *self.data.get(self.pos >> 3).ok_or_else(|| err("the frame ends early"))?;
        let b = (byte >> (7 - (self.pos & 7))) & 1;
        self.pos += 1;
        Ok(b as u32)
    }
    fn bits(&mut self, n: u32) -> Result<u32> {
        let mut v = 0u64;
        let mut left = n;
        while left > 0 {
            if self.pos & 7 == 0 && left >= 8 {
                let byte = *self.data.get(self.pos >> 3).ok_or_else(|| err("the frame ends early"))?;
                v = (v << 8) | byte as u64;
                self.pos += 8;
                left -= 8;
            } else {
                v = (v << 1) | self.bit()? as u64;
                left -= 1;
            }
        }
        Ok(v as u32)
    }
    fn signed(&mut self, n: u32) -> Result<i32> {
        if n == 0 {
            return Ok(0);
        }
        let v = self.bits(n)? as i64;
        Ok(((v << (64 - n)) >> (64 - n)) as i32)
    }
    fn unary(&mut self) -> Result<u32> {
        let mut n = 0;
        while self.bit()? == 0 {
            n += 1;
            if n > 1 << 20 {
                return Err(err("a unary code is too long"));
            }
        }
        Ok(n)
    }
    fn align(&mut self) {
        self.pos = (self.pos + 7) & !7;
    }
    fn byte_pos(&self) -> usize {
        self.pos >> 3
    }
}

fn crc8(data: &[u8]) -> u8 {
    let mut c = 0u8;
    for &b in data {
        c ^= b;
        for _ in 0..8 {
            c = if c & 0x80 != 0 { (c << 1) ^ 0x07 } else { c << 1 };
        }
    }
    c
}

const CRC16: [u16; 256] = {
    let mut table = [0u16; 256];
    let mut byte = 0;
    while byte < 256 {
        let mut c = (byte as u16) << 8;
        let mut bit = 0;
        while bit < 8 {
            c = if c & 0x8000 != 0 { (c << 1) ^ 0x8005 } else { c << 1 };
            bit += 1;
        }
        table[byte] = c;
        byte += 1;
    }
    table
};

fn crc16(data: &[u8]) -> u16 {
    data.iter().fold(0u16, |c, &b| (c << 8) ^ CRC16[usize::from((c >> 8) as u8 ^ b)])
}

fn utf8_number(r: &mut Bits) -> Result<u64> {
    let first = r.bits(8)?;
    let (mut v, extra) = match first {
        x if x & 0x80 == 0 => (x as u64, 0),
        x if x & 0xE0 == 0xC0 => ((x & 0x1F) as u64, 1),
        x if x & 0xF0 == 0xE0 => ((x & 0x0F) as u64, 2),
        x if x & 0xF8 == 0xF0 => ((x & 0x07) as u64, 3),
        x if x & 0xFC == 0xF8 => ((x & 0x03) as u64, 4),
        x if x & 0xFE == 0xFC => ((x & 0x01) as u64, 5),
        0xFE => (0, 6),
        _ => return Err(err("bad frame number")),
    };
    for _ in 0..extra {
        let b = r.bits(8)?;
        if b & 0xC0 != 0x80 {
            return Err(err("bad frame number"));
        }
        v = (v << 6) | (b & 0x3F) as u64;
    }
    Ok(v)
}

fn residual(r: &mut Bits, block: usize, order: usize, out: &mut [i64]) -> Result<()> {
    let method = r.bits(2)?;
    if method > 1 {
        return Err(err("unknown residual coding"));
    }
    let param_bits = if method == 0 { 4 } else { 5 };
    let escape = (1 << param_bits) - 1;
    let partition_order = r.bits(4)?;
    let partitions = 1usize << partition_order;
    if !block.is_multiple_of(partitions) || block / partitions < order {
        return Err(err("bad residual partitioning"));
    }
    let mut i = order;
    for p in 0..partitions {
        let count = if p == 0 { block / partitions - order } else { block / partitions };
        let k = r.bits(param_bits)?;
        if k == escape {
            let bits = r.bits(5)?;
            for _ in 0..count {
                out[i] = r.signed(bits)? as i64;
                i += 1;
            }
        } else {
            for _ in 0..count {
                let q = r.unary()? as u64;
                let v = (q << k) | r.bits(k)? as u64;
                out[i] = ((v >> 1) as i64) ^ -((v & 1) as i64);
                i += 1;
            }
        }
    }
    Ok(())
}

fn subframe(r: &mut Bits, block: usize, bps: u32) -> Result<Vec<i64>> {
    if r.bit()? != 0 {
        return Err(err("bad subframe padding"));
    }
    let kind = r.bits(6)?;
    let mut wasted = 0;
    if r.bit()? == 1 {
        wasted = r.unary()? + 1;
    }
    let bps = bps - wasted;
    let mut s = vec![0i64; block];
    match kind {
        0 => {
            let v = r.signed(bps)? as i64;
            s.iter_mut().for_each(|x| *x = v);
        }
        1 => {
            for x in s.iter_mut() {
                *x = r.signed(bps)? as i64;
            }
        }
        8..=12 => {
            let order = (kind - 8) as usize;
            for x in s.iter_mut().take(order) {
                *x = r.signed(bps)? as i64;
            }
            let mut res = vec![0i64; block];
            residual(r, block, order, &mut res)?;
            for i in order..block {
                let p = match order {
                    0 => 0,
                    1 => s[i - 1],
                    2 => 2 * s[i - 1] - s[i - 2],
                    3 => 3 * s[i - 1] - 3 * s[i - 2] + s[i - 3],
                    _ => 4 * s[i - 1] - 6 * s[i - 2] + 4 * s[i - 3] - s[i - 4],
                };
                s[i] = p + res[i];
            }
        }
        32..=63 => {
            let order = (kind - 31) as usize;
            for x in s.iter_mut().take(order) {
                *x = r.signed(bps)? as i64;
            }
            let precision = r.bits(4)? + 1;
            if precision == 16 {
                return Err(err("bad LPC precision"));
            }
            let shift = r.signed(5)?;
            if shift < 0 {
                return Err(err("negative LPC shift"));
            }
            let coefs: Vec<i64> = (0..order).map(|_| r.signed(precision).map(|c| c as i64)).collect::<Result<_>>()?;
            let mut res = vec![0i64; block];
            residual(r, block, order, &mut res)?;
            for i in order..block {
                let mut acc = 0i64;
                for (j, c) in coefs.iter().enumerate() {
                    acc += c * s[i - 1 - j];
                }
                s[i] = (acc >> shift) + res[i];
            }
        }
        _ => return Err(err("reserved subframe type")),
    }
    if wasted > 0 {
        s.iter_mut().for_each(|x| *x <<= wasted);
    }
    Ok(s)
}

/// Decodes one frame starting at `data`; returns the interleaved samples and the bytes used.
fn frame(data: &[u8], info: &StreamInfo) -> Result<(Vec<i32>, usize)> {
    let mut r = Bits::new(data);
    if r.bits(14)? != 0x3FFE {
        return Err(err("lost frame sync"));
    }
    r.bit()?;
    let _variable = r.bit()?;
    let bs_code = r.bits(4)?;
    let sr_code = r.bits(4)?;
    let ch_code = r.bits(4)?;
    let bps_code = r.bits(3)?;
    r.bit()?;
    utf8_number(&mut r)?;
    let block = match bs_code {
        1 => 192,
        2..=5 => 576 << (bs_code - 2),
        6 => r.bits(8)? as usize + 1,
        7 => r.bits(16)? as usize + 1,
        8..=15 => 256 << (bs_code - 8),
        _ => return Err(err("reserved block size")),
    };
    match sr_code {
        12 => {
            r.bits(8)?;
        }
        13 | 14 => {
            r.bits(16)?;
        }
        15 => return Err(err("bad sample rate code")),
        _ => {}
    }
    let header_len = r.byte_pos();
    if r.bits(8)? as u8 != crc8(&data[..header_len]) {
        return Err(err("frame header CRC mismatch"));
    }
    let bps = match bps_code {
        0 => info.bits_per_sample,
        1 => 8,
        2 => 12,
        4 => 16,
        5 => 20,
        6 => 24,
        7 => 32,
        _ => return Err(err("reserved sample size")),
    };
    let channels = if ch_code < 8 {
        ch_code as usize + 1
    } else if ch_code <= 10 {
        2
    } else {
        return Err(err("reserved channel layout"));
    };
    let mut chans = Vec::with_capacity(channels);
    for c in 0..channels {
        // The side channel carries one extra bit.
        let extra = match (ch_code, c) {
            (8, 1) | (9, 0) | (10, 1) => 1,
            _ => 0,
        };
        chans.push(subframe(&mut r, block, bps + extra)?);
    }
    match ch_code {
        8 =>
        {
            #[allow(clippy::needless_range_loop)]
            for i in 0..block {
                chans[1][i] = chans[0][i] - chans[1][i];
            }
        }
        9 =>
        {
            #[allow(clippy::needless_range_loop)]
            for i in 0..block {
                chans[0][i] += chans[1][i];
            }
        }
        10 =>
        {
            #[allow(clippy::needless_range_loop)]
            for i in 0..block {
                let mid = (chans[0][i] << 1) | (chans[1][i] & 1);
                let side = chans[1][i];
                chans[0][i] = (mid + side) >> 1;
                chans[1][i] = (mid - side) >> 1;
            }
        }
        _ => {}
    }
    r.align();
    let end = r.byte_pos();
    let crc = r.bits(16)? as u16;
    if crc != crc16(&data[..end]) {
        return Err(err("frame CRC mismatch"));
    }
    let mut out = Vec::with_capacity(block * channels);
    for i in 0..block {
        for ch in &chans {
            out.push(ch[i] as i32);
        }
    }
    Ok((out, end + 2))
}

/// Decodes a whole .flac file.
pub fn decode(data: &[u8]) -> Result<Decoded> {
    let mut at = 0;
    // An ID3v2 tag may precede the stream.
    if data.len() > 10 && &data[..3] == b"ID3" {
        let size = data[6..10].iter().fold(0usize, |a, b| (a << 7) | (*b as usize & 0x7F));
        at = 10 + size;
    }
    if data.get(at..at + 4) != Some(b"fLaC") {
        return Err(err("not a FLAC file"));
    }
    at += 4;
    let mut info = None;
    let mut tags = Vec::new();
    loop {
        let head = data.get(at..at + 4).ok_or_else(|| err("metadata ends early"))?;
        let last = head[0] & 0x80 != 0;
        let kind = head[0] & 0x7F;
        let len = ((head[1] as usize) << 16) | ((head[2] as usize) << 8) | head[3] as usize;
        let body = data.get(at + 4..at + 4 + len).ok_or_else(|| err("metadata ends early"))?;
        if kind == 0 {
            if body.len() < 34 {
                return Err(err("short STREAMINFO"));
            }
            let mut r = Bits::new(body);
            let min_block = r.bits(16)?;
            let max_block = r.bits(16)?;
            r.bits(24)?;
            r.bits(24)?;
            let sample_rate = r.bits(20)?;
            let channels = r.bits(3)? + 1;
            let bits_per_sample = r.bits(5)? + 1;
            let total_samples = ((r.bits(4)? as u64) << 32) | r.bits(32)? as u64;
            let mut md5 = [0u8; 16];
            md5.copy_from_slice(&body[18..34]);
            info =
                Some(StreamInfo { sample_rate, channels, bits_per_sample, total_samples, min_block, max_block, md5 });
        } else if kind == 4 && body.len() >= 8 {
            // Vorbis comment: little-endian lengths.
            let le = |b: &[u8]| u32::from_le_bytes([b[0], b[1], b[2], b[3]]) as usize;
            let vendor = le(body);
            let mut p = 4 + vendor;
            if let Some(n) = body.get(p..p + 4).map(le) {
                p += 4;
                for _ in 0..n.min(1000) {
                    let Some(l) = body.get(p..p + 4).map(le) else { break };
                    p += 4;
                    if let Some(t) = body.get(p..p + l) {
                        tags.push(String::from_utf8_lossy(t).to_string());
                    }
                    p += l;
                }
            }
        }
        at += 4 + len;
        if last {
            break;
        }
    }
    let info = info.ok_or_else(|| err("no STREAMINFO"))?;
    let mut samples = Vec::with_capacity((info.total_samples as usize).min(1 << 28) * info.channels as usize);
    while at + 2 <= data.len() {
        if data[at] != 0xFF || data[at + 1] & 0xFC != 0xF8 {
            at += 1;
            continue;
        }
        match frame(&data[at..], &info) {
            Ok((s, used)) => {
                samples.extend(s);
                at += used;
            }
            // A false sync inside audio data: move on and look again.
            Err(_) => at += 1,
        }
    }
    if info.total_samples > 0 {
        samples.truncate(info.total_samples as usize * info.channels as usize);
    }
    Ok(Decoded { info, samples, tags })
}

/// --- encoder ---------------------------------------------------------------------------------
struct Writer {
    out: Vec<u8>,
    acc: u64,
    n: u32,
}

impl Writer {
    fn new() -> Self {
        Self { out: Vec::new(), acc: 0, n: 0 }
    }
    fn put(&mut self, v: u64, bits: u32) {
        if bits > 32 {
            self.put(v >> 32, bits - 32);
            self.put(v & 0xffff_ffff, 32);
            return;
        }
        self.acc = (self.acc << bits) | (v & ((1u64 << bits) - 1));
        self.n += bits;
        while self.n >= 8 {
            self.n -= 8;
            self.out.push((self.acc >> self.n) as u8);
        }
    }
    fn signed(&mut self, v: i64, bits: u32) {
        self.put((v as u64) & ((1u64 << bits) - 1), bits);
    }
    fn unary(&mut self, mut q: u64) {
        while q >= 32 {
            self.put(0, 32);
            q -= 32;
        }
        self.put(1, q as u32 + 1);
    }
    fn align(&mut self) {
        if self.n > 0 {
            self.put(0, 8 - self.n);
        }
    }
}

fn residuals(s: &[i64], order: usize) -> Vec<i64> {
    (order..s.len())
        .map(|i| {
            s[i] - match order {
                0 => 0,
                1 => s[i - 1],
                2 => 2 * s[i - 1] - s[i - 2],
                3 => 3 * s[i - 1] - 3 * s[i - 2] + s[i - 3],
                _ => 4 * s[i - 1] - 6 * s[i - 2] + 4 * s[i - 3] - s[i - 4],
            }
        })
        .collect()
}

fn zigzag(v: i64) -> u64 {
    ((v << 1) ^ (v >> 63)) as u64
}

fn rice_cost(sum: u64, count: usize) -> (u32, u64) {
    if count == 0 {
        return (0, 0);
    }
    let guess = 64 - (sum / count as u64).leading_zeros();
    (guess.saturating_sub(2)..=(guess + 1).min(30))
        .map(|k| (k, (sum >> k) + count as u64 * u64::from(k + 1)))
        .min_by_key(|&(_, bits)| bits)
        .unwrap_or((0, 0))
}

fn plan_residual(res: &[i64], block: usize, order: usize) -> (u64, u32, Vec<u32>) {
    let mut top = 0u32;
    while top < 8 && block.is_multiple_of(2 << top) && block / (2 << top) > order {
        top += 1;
    }
    let size = block >> top;
    let mut sums = Vec::with_capacity(1 << top);
    let mut at = 0;
    for p in 0..1usize << top {
        let n = if p == 0 { size - order } else { size };
        sums.push(res[at..at + n].iter().map(|v| zigzag(*v)).sum::<u64>());
        at += n;
    }
    let mut best = (u64::MAX, 0, Vec::new());
    for po in (0..=top).rev() {
        let size = block >> po;
        let mut cost = 6u64;
        let mut ks = Vec::with_capacity(sums.len());
        for (p, &sum) in sums.iter().enumerate() {
            let (k, bits) = rice_cost(sum, if p == 0 { size - order } else { size });
            ks.push(k);
            cost += 5 + bits;
        }
        if cost < best.0 {
            best = (cost, po, ks);
        }
        if po > 0 {
            sums = sums.chunks_exact(2).map(|pair| pair[0] + pair[1]).collect();
        }
    }
    best
}

fn best_order(s: &[i64]) -> usize {
    let top = 4.min(s.len() - 1);
    let mut last = [0i64; 4];
    let mut sums = [0u64; 5];
    for (i, &sample) in s.iter().enumerate() {
        let mut difference = sample;
        for (order, previous) in last.iter_mut().enumerate() {
            if i >= top {
                sums[order] += difference.unsigned_abs();
            }
            let next = difference - *previous;
            *previous = difference;
            difference = next;
        }
        if i >= top {
            sums[4] += difference.unsigned_abs();
        }
    }
    (0..=top).min_by_key(|&order| sums[order]).unwrap_or(0)
}

fn write_subframe(w: &mut Writer, s: &[i64], bps: u32) {
    let block = s.len();
    if s.iter().all(|v| *v == s[0]) {
        w.put(0, 1);
        w.put(0, 6);
        w.put(0, 1);
        w.signed(s[0], bps);
        return;
    }
    let order = best_order(s);
    let res = residuals(s, order);
    let best = res.iter().all(|v| v.unsigned_abs() <= (1 << 30)).then(|| {
        let (cost, po, ks) = plan_residual(&res, block, order);
        (cost + order as u64 * bps as u64, order, res, po, ks)
    });
    let verbatim = block as u64 * bps as u64;
    match best {
        Some((cost, order, res, po, ks)) if cost < verbatim => {
            w.put(0, 1);
            w.put(8 + order as u64, 6);
            w.put(0, 1);
            for v in &s[..order] {
                w.signed(*v, bps);
            }
            let rice2 = ks.iter().any(|k| *k >= 15);
            w.put(if rice2 { 1 } else { 0 }, 2);
            w.put(po as u64, 4);
            let parts = 1usize << po;
            let mut at = 0;
            for (p, k) in ks.iter().enumerate() {
                let n = if p == 0 { block / parts - order } else { block / parts };
                w.put(*k as u64, if rice2 { 5 } else { 4 });
                for v in &res[at..at + n] {
                    let z = zigzag(*v);
                    w.unary(z >> k);
                    w.put(z & ((1u64 << k) - 1), *k);
                }
                at += n;
            }
        }
        _ => {
            w.put(0, 1);
            w.put(1, 6);
            w.put(0, 1);
            for v in s {
                w.signed(*v, bps);
            }
        }
    }
}

fn write_utf8(w: &mut Writer, v: u64) {
    let n = match v {
        0..=0x7F => 1,
        0x80..=0x7FF => 2,
        0x800..=0xFFFF => 3,
        0x1_0000..=0x1F_FFFF => 4,
        0x20_0000..=0x3FF_FFFF => 5,
        0x400_0000..=0x7FFF_FFFF => 6,
        _ => 7,
    };
    if n == 1 {
        w.put(v, 8);
        return;
    }
    let lead = (0xFF00u64 >> n) & 0xFF;
    w.put(lead | (v >> (6 * (n - 1))), 8);
    for i in (0..n - 1).rev() {
        w.put(0x80 | ((v >> (6 * i)) & 0x3F), 8);
    }
}

/// Encodes interleaved samples as a .flac file (bits per sample 8 to 24, 1 to 8 channels).
pub fn encode(samples: &[i32], channels: u32, sample_rate: u32, bits_per_sample: u32) -> Result<Vec<u8>> {
    if !(1..=8).contains(&channels)
        || !(8..=24).contains(&bits_per_sample)
        || sample_rate == 0
        || sample_rate >= 1 << 20
    {
        return Err(err("unsupported stream layout"));
    }
    let ch = channels as usize;
    let frames = samples.len() / ch;
    let mut out = Vec::new();
    out.extend_from_slice(b"fLaC");
    let mut info = Writer::new();
    info.put(BLOCK as u64, 16);
    info.put(BLOCK as u64, 16);
    info.put(0, 24);
    info.put(0, 24);
    info.put(sample_rate as u64, 20);
    info.put(channels as u64 - 1, 3);
    info.put(bits_per_sample as u64 - 1, 5);
    info.put(frames as u64, 36);
    info.put(0, 64);
    info.put(0, 64);
    out.extend_from_slice(&[0x80, 0, 0, 34]);
    out.extend_from_slice(&info.out);
    let bps_code = match bits_per_sample {
        8 => 1,
        12 => 2,
        16 => 4,
        20 => 5,
        24 => 6,
        _ => 0,
    };
    // Each frame stands alone, so they are coded on all cores and joined in order.
    let frame = |n: usize| -> Vec<u8> {
        let start = n * BLOCK;
        let block = (frames - start).min(BLOCK);
        let chans: Vec<Vec<i64>> =
            (0..ch).map(|c| (0..block).map(|i| samples[(start + i) * ch + c] as i64).collect()).collect();
        // Stereo: try left/right and mid/side, keep the smaller.
        let encode_with = |layout: u64| -> Vec<u8> {
            let mut w = Writer::new();
            w.put(0x3FFE, 14);
            w.put(0, 1);
            w.put(0, 1);
            let bs = if block == BLOCK { 12 } else { 7 };
            w.put(bs, 4);
            w.put(0, 4);
            w.put(layout, 4);
            w.put(bps_code, 3);
            w.put(0, 1);
            write_utf8(&mut w, n as u64);
            if bs == 7 {
                w.put(block as u64 - 1, 16);
            }
            let crc = crc8(&w.out);
            w.put(crc as u64, 8);
            if layout == 10 {
                let mid: Vec<i64> = (0..block).map(|i| (chans[0][i] + chans[1][i]) >> 1).collect();
                let side: Vec<i64> = (0..block).map(|i| chans[0][i] - chans[1][i]).collect();
                write_subframe(&mut w, &mid, bits_per_sample);
                write_subframe(&mut w, &side, bits_per_sample + 1);
            } else {
                for c in &chans {
                    write_subframe(&mut w, c, bits_per_sample);
                }
            }
            w.align();
            let crc = crc16(&w.out);
            w.put(crc as u64, 16);
            w.out
        };
        let roughness = |signal: &dyn Fn(usize) -> i64| -> u64 {
            (2..block).map(|i| (signal(i) - 2 * signal(i - 1) + signal(i - 2)).unsigned_abs()).sum()
        };
        let joint = ch == 2 && {
            let (left, right) = (&chans[0], &chans[1]);
            roughness(&|i| (left[i] + right[i]) >> 1) + roughness(&|i| left[i] - right[i])
                < roughness(&|i| left[i]) + roughness(&|i| right[i])
        };
        encode_with(if joint { 10 } else { ch as u64 - 1 })
    };
    let count = frames.div_ceil(BLOCK);
    let threads = std::thread::available_parallelism().map_or(1, |n| n.get());
    let share = count.div_ceil(threads).max(8);
    // wasm32-wasip1 has no threads, and one part needs none.
    if count <= share {
        out.extend((0..count).flat_map(&frame));
        return Ok(out);
    }
    std::thread::scope(|scope| {
        let frame = &frame;
        let parts: Vec<_> = (0..count)
            .step_by(share)
            .map(|from| scope.spawn(move || (from..(from + share).min(count)).flat_map(frame).collect::<Vec<u8>>()))
            .collect();
        for part in parts {
            match part.join() {
                Ok(bytes) => out.extend_from_slice(&bytes),
                Err(panic) => std::panic::resume_unwind(panic),
            }
        }
    });
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn encoding_then_decoding_gives_back_every_sample() {
        let rate = 44100;
        let mut samples = Vec::new();
        for i in 0..(rate as usize * 2 + 123) {
            let t = i as f64 / rate as f64;
            let l = (8000.0 * (t * 440.0 * std::f64::consts::TAU).sin()) as i32 + (i as i32 % 7) - 3;
            let r = (6000.0 * (t * 660.0 * std::f64::consts::TAU).sin()) as i32;
            samples.push(l);
            samples.push(r);
        }
        let file = encode(&samples, 2, rate, 16).unwrap();
        assert!(file.len() < samples.len() * 2, "FLAC should be smaller than 16-bit PCM");
        let back = decode(&file).unwrap();
        assert_eq!(back.info.sample_rate, rate);
        assert_eq!(back.info.channels, 2);
        assert_eq!(back.samples, samples);
    }

    #[test]
    fn silence_and_mono_round_trip() {
        let samples = vec![0i32; 10000];
        let back = decode(&encode(&samples, 1, 8000, 16).unwrap()).unwrap();
        assert_eq!(back.samples, samples);
    }
}
