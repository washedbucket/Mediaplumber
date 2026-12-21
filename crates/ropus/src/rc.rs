//! The range coder of RFC 6716 section 4.1: `RangeDecoder` and `RangeEncoder` with bit, inverse-CDF, uniform and raw-bit symbols, and `tell`/`tell_frac` bit counters. `Coder` lets the band coder run in either direction.

const CODE_TOP: u32 = 1 << 31;
const CODE_BOT: u32 = CODE_TOP >> 8;
const CODE_EXTRA: u32 = 7;
const WINDOW_BITS: u32 = 32;

pub(crate) fn ilog(x: u32) -> i32 {
    (32 - x.leading_zeros()) as i32
}

const CORRECTION: [u32; 8] = [35733, 38967, 42495, 46340, 50535, 55109, 60097, 65535];

pub(crate) struct RangeDecoder<'a> {
    buf: &'a [u8],
    end_offs: usize,
    end_window: u32,
    end_bits: u32,
    pub(crate) total_bits: i32,
    offs: usize,
    pub(crate) rng: u32,
    val: u32,
    ext: u32,
    rem: i32,
    pub(crate) error: bool,
}

impl<'a> RangeDecoder<'a> {
    pub(crate) fn new(buf: &'a [u8]) -> Self {
        let mut d = Self {
            buf,
            end_offs: 0,
            end_window: 0,
            end_bits: 0,
            total_bits: 9,
            offs: 0,
            rng: 1 << CODE_EXTRA,
            val: 0,
            ext: 0,
            rem: 0,
            error: false,
        };
        d.rem = d.read_byte();
        d.val = d.rng - 1 - (d.rem as u32 >> 1);
        d.normalize();
        d
    }

    pub(crate) fn shrink(&mut self, bytes: usize) {
        self.buf = &self.buf[..self.buf.len().saturating_sub(bytes)];
    }

    pub(crate) fn storage(&self) -> usize {
        self.buf.len()
    }

    fn read_byte(&mut self) -> i32 {
        if self.offs < self.buf.len() {
            self.offs += 1;
            i32::from(self.buf[self.offs - 1])
        } else {
            0
        }
    }

    fn read_byte_end(&mut self) -> u32 {
        if self.end_offs < self.buf.len() {
            self.end_offs += 1;
            u32::from(self.buf[self.buf.len() - self.end_offs])
        } else {
            0
        }
    }

    fn normalize(&mut self) {
        while self.rng <= CODE_BOT {
            self.total_bits += 8;
            self.rng <<= 8;
            let sym = self.rem;
            self.rem = self.read_byte();
            let sym = ((sym << 8 | self.rem) >> 1) as u32 & 0xFF;
            self.val = ((self.val << 8).wrapping_add(255 & !sym)) & (CODE_TOP - 1);
        }
    }

    pub(crate) fn decode(&mut self, ft: u32) -> u32 {
        self.ext = self.rng / ft;
        let s = self.val / self.ext;
        ft - (s + 1).min(ft)
    }

    pub(crate) fn decode_bin(&mut self, bits: u32) -> u32 {
        self.ext = self.rng >> bits;
        let s = self.val / self.ext;
        (1 << bits) - (s + 1).min(1 << bits)
    }

    pub(crate) fn update(&mut self, fl: u32, fh: u32, ft: u32) {
        let s = self.ext * (ft - fh);
        self.val -= s;
        self.rng = if fl > 0 { self.ext * (fh - fl) } else { self.rng - s };
        self.normalize();
    }

    pub(crate) fn bit_logp(&mut self, logp: u32) -> bool {
        let r = self.rng;
        let d = self.val;
        let s = r >> logp;
        let ret = d < s;
        if !ret {
            self.val = d - s;
        }
        self.rng = if ret { s } else { r - s };
        self.normalize();
        ret
    }

    pub(crate) fn icdf(&mut self, icdf: &[u8], ftb: u32) -> usize {
        let mut s = self.rng;
        let d = self.val;
        let r = s >> ftb;
        let mut ret = 0usize;
        let mut t;
        loop {
            t = s;
            s = r * u32::from(icdf[ret]);
            if d >= s {
                break;
            }
            ret += 1;
        }
        self.val = d - s;
        self.rng = t - s;
        self.normalize();
        ret
    }

    pub(crate) fn uint(&mut self, ft: u32) -> u32 {
        let mut ft = ft - 1;
        let mut ftb = ilog(ft);
        if ftb > 8 {
            ftb -= 8;
            let top = (ft >> ftb) + 1;
            let s = self.decode(top);
            self.update(s, s + 1, top);
            let t = s << ftb | self.bits(ftb as u32);
            if t <= ft {
                return t;
            }
            self.error = true;
            ft
        } else {
            ft += 1;
            let s = self.decode(ft);
            self.update(s, s + 1, ft);
            s
        }
    }

    pub(crate) fn bits(&mut self, bits: u32) -> u32 {
        let mut window = self.end_window;
        let mut available = self.end_bits;
        if available < bits {
            loop {
                window |= self.read_byte_end() << available;
                available += 8;
                if available > WINDOW_BITS - 8 {
                    break;
                }
            }
        }
        let ret = window & ((1u32 << bits) - 1);
        window >>= bits;
        available -= bits;
        self.end_window = window;
        self.end_bits = available;
        self.total_bits += bits as i32;
        ret
    }

    pub(crate) fn tell(&self) -> i32 {
        self.total_bits - ilog(self.rng)
    }

    pub(crate) fn tell_frac(&self) -> i32 {
        let bits = self.total_bits << 3;
        let mut l = ilog(self.rng);
        let r = self.rng >> (l - 16);
        let mut b = ((r >> 12) - 8) as usize;
        if r > CORRECTION[b] {
            b += 1;
        }
        l = (l << 3) + b as i32;
        bits - l
    }
}

pub(crate) struct RangeEncoder {
    buf: Vec<u8>,
    storage: usize,
    end_offs: usize,
    end_window: u32,
    end_bits: u32,
    pub(crate) total_bits: i32,
    offs: usize,
    pub(crate) rng: u32,
    val: u32,
    ext: u32,
    rem: i32,
    pub(crate) error: bool,
}

impl RangeEncoder {
    pub(crate) fn new(storage: usize) -> Self {
        Self {
            buf: vec![0; storage],
            storage,
            end_offs: 0,
            end_window: 0,
            end_bits: 0,
            total_bits: 33,
            offs: 0,
            rng: 1 << 31,
            val: 0,
            ext: 0,
            rem: -1,
            error: false,
        }
    }

    fn write_byte(&mut self, value: u32) -> bool {
        if self.offs + self.end_offs >= self.storage {
            return true;
        }
        self.buf[self.offs] = value as u8;
        self.offs += 1;
        false
    }

    fn write_byte_end(&mut self, value: u32) -> bool {
        if self.offs + self.end_offs >= self.storage {
            return true;
        }
        self.end_offs += 1;
        let at = self.storage - self.end_offs;
        self.buf[at] = value as u8;
        false
    }

    fn carry_out(&mut self, c: i32) {
        if c != 0xFF {
            let carry = c >> 8;
            if self.rem >= 0 {
                let e = self.write_byte((self.rem + carry) as u32);
                self.error |= e;
            }
            if self.ext > 0 {
                let sym = ((0xFF + carry) & 0xFF) as u32;
                while self.ext > 0 {
                    let e = self.write_byte(sym);
                    self.error |= e;
                    self.ext -= 1;
                }
            }
            self.rem = c & 0xFF;
        } else {
            self.ext += 1;
        }
    }

    fn normalize(&mut self) {
        while self.rng <= CODE_BOT {
            self.carry_out((self.val >> 23) as i32);
            self.val = (self.val << 8) & (CODE_TOP - 1);
            self.rng <<= 8;
            self.total_bits += 8;
        }
    }

    pub(crate) fn encode(&mut self, fl: u32, fh: u32, ft: u32) {
        let r = self.rng / ft;
        if fl > 0 {
            self.val = self.val.wrapping_add(self.rng - r * (ft - fl));
            self.rng = r * (fh - fl);
        } else {
            self.rng -= r * (ft - fh);
        }
        self.normalize();
    }

    pub(crate) fn encode_bin(&mut self, fl: u32, fh: u32, bits: u32) {
        let r = self.rng >> bits;
        if fl > 0 {
            self.val = self.val.wrapping_add(self.rng - r * ((1 << bits) - fl));
            self.rng = r * (fh - fl);
        } else {
            self.rng -= r * ((1 << bits) - fh);
        }
        self.normalize();
    }

    pub(crate) fn bit_logp(&mut self, value: bool, logp: u32) {
        let mut r = self.rng;
        let l = self.val;
        let s = r >> logp;
        r -= s;
        if value {
            self.val = l.wrapping_add(r);
        }
        self.rng = if value { s } else { r };
        self.normalize();
    }

    pub(crate) fn icdf(&mut self, s: usize, icdf: &[u8], ftb: u32) {
        let r = self.rng >> ftb;
        if s > 0 {
            self.val = self.val.wrapping_add(self.rng - r * u32::from(icdf[s - 1]));
            self.rng = r * u32::from(icdf[s - 1] - icdf[s]);
        } else {
            self.rng -= r * u32::from(icdf[s]);
        }
        self.normalize();
    }

    pub(crate) fn uint(&mut self, fi: u32, ft: u32) {
        let ft = ft - 1;
        let mut ftb = ilog(ft);
        if ftb > 8 {
            ftb -= 8;
            let top = (ft >> ftb) + 1;
            let s = fi >> ftb;
            self.encode(s, s + 1, top);
            self.bits(fi & ((1 << ftb) - 1), ftb as u32);
        } else {
            self.encode(fi, fi + 1, ft + 1);
        }
    }

    pub(crate) fn bits(&mut self, fl: u32, bits: u32) {
        let mut window = self.end_window;
        let mut used = self.end_bits;
        if used + bits > WINDOW_BITS {
            loop {
                let e = self.write_byte_end(window & 0xFF);
                self.error |= e;
                window >>= 8;
                used -= 8;
                if used < 8 {
                    break;
                }
            }
        }
        window |= fl << used;
        used += bits;
        self.end_window = window;
        self.end_bits = used;
        self.total_bits += bits as i32;
    }

    pub(crate) fn tell(&self) -> i32 {
        self.total_bits - ilog(self.rng)
    }

    pub(crate) fn tell_frac(&self) -> i32 {
        let bits = self.total_bits << 3;
        let mut l = ilog(self.rng);
        let r = self.rng >> (l - 16);
        let mut b = ((r >> 12) - 8) as usize;
        if r > CORRECTION[b] {
            b += 1;
        }
        l = (l << 3) + b as i32;
        bits - l
    }

    pub(crate) fn finish(mut self) -> (Vec<u8>, bool) {
        let mut l = 32 - ilog(self.rng);
        let mut msk = (CODE_TOP - 1) >> l;
        let mut end = (self.val.wrapping_add(msk)) & !msk;
        if (end | msk) >= self.val.wrapping_add(self.rng) {
            l += 1;
            msk >>= 1;
            end = (self.val.wrapping_add(msk)) & !msk;
        }
        while l > 0 {
            self.carry_out((end >> 23) as i32);
            end = (end << 8) & (CODE_TOP - 1);
            l -= 8;
        }
        if self.rem >= 0 || self.ext > 0 {
            self.carry_out(0);
        }
        let mut window = self.end_window;
        let mut used = self.end_bits;
        while used >= 8 {
            let e = self.write_byte_end(window & 0xFF);
            self.error |= e;
            window >>= 8;
            used -= 8;
        }
        if !self.error {
            for b in &mut self.buf[self.offs..self.storage - self.end_offs] {
                *b = 0;
            }
            if used > 0 {
                if self.end_offs >= self.storage {
                    self.error = true;
                } else {
                    let l = -l;
                    if self.offs + self.end_offs >= self.storage && l < used as i32 {
                        window &= (1u32 << l) - 1;
                        self.error = true;
                    }
                    let at = self.storage - self.end_offs - 1;
                    self.buf[at] |= window as u8;
                }
            }
        }
        (self.buf, self.error)
    }
}

pub(crate) enum Coder<'a, 'b> {
    Dec(&'b mut RangeDecoder<'a>),
    Enc(&'b mut RangeEncoder),
}

impl Coder<'_, '_> {
    pub(crate) fn tell_frac(&self) -> i32 {
        match self {
            Coder::Dec(d) => d.tell_frac(),
            Coder::Enc(e) => e.tell_frac(),
        }
    }
}
