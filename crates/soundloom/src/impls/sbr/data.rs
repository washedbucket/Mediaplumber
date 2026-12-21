//! The SBR payload: time grid (four frame classes), delta coding flags, inverse filtering modes, envelope and noise Huffman values, additional sinusoids and the parametric stereo extension, which is kept as raw bits because its modes may come from an earlier frame. Values stay as coded deltas; `decoder.rs` accumulates them.

use super::bands::{self, Bands};
use super::bits::{BitReader, Error, Result};
use super::header::SbrHeader;
use super::ps::PsData;
use super::tables::*;

pub(crate) const MAX_ENV: usize = 5;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum FrameClass {
    FixFix,
    FixVar,
    VarFix,
    VarVar,
}

#[derive(Debug, Clone)]
pub(crate) struct Grid {
    #[allow(dead_code)]
    pub class: FrameClass,
    pub num_env: usize,
    pub t_env: [usize; MAX_ENV + 1],
    pub freq_res: [bool; MAX_ENV],
    pub num_noise: usize,
    pub t_noise: [usize; 3],
    pub l_a: i32,
}

#[derive(Debug, Clone)]
pub(crate) struct ChannelData {
    pub grid: Grid,
    pub amp_res: bool,
    pub df_env: [bool; MAX_ENV],
    pub df_noise: [bool; 2],
    pub invf: Vec<u8>,
    pub env: Vec<Vec<i32>>,
    pub noise: Vec<Vec<i32>>,
    pub harmonic: Vec<bool>,
}

#[derive(Debug, Clone)]
pub(crate) struct SbrExtensionData {
    pub header: SbrHeader,
    pub reset: bool,
    pub crc: Option<u16>,
    pub bands: Bands,
    pub coupling: bool,
    pub channels: Vec<ChannelData>,
    pub ps: Option<PsData>,
    crc_range: (usize, usize),
}

const NUM_TIME_SLOTS: usize = 16;

fn ptr_bits(num_env: usize) -> u32 {
    let mut bits = 0;
    while (1usize << bits) < num_env + 2 {
        bits += 1;
    }
    bits
}

fn grid(r: &mut BitReader, amp_res_header: bool) -> Result<(Grid, bool)> {
    let class = match r.read(2)? {
        0 => FrameClass::FixFix,
        1 => FrameClass::FixVar,
        2 => FrameClass::VarFix,
        _ => FrameClass::VarVar,
    };
    let mut g = Grid {
        class,
        num_env: 1,
        t_env: [0; MAX_ENV + 1],
        freq_res: [false; MAX_ENV],
        num_noise: 1,
        t_noise: [0; 3],
        l_a: -1,
    };
    let mut amp_res = amp_res_header;
    let mut pointer = 0u32;
    match class {
        FrameClass::FixFix => {
            let n = 1usize << r.read(2)?;
            if n > 4 {
                return Err(Error::Invalid("envelope count"));
            }
            g.num_env = n;
            let res = r.bit()?;
            for i in 0..n {
                g.freq_res[i] = res;
                g.t_env[i] = i * (NUM_TIME_SLOTS / n);
            }
            g.t_env[n] = NUM_TIME_SLOTS;
            if n == 1 {
                amp_res = false;
            }
        }
        FrameClass::FixVar | FrameClass::VarFix | FrameClass::VarVar => {
            let lead = if class == FrameClass::FixVar { 0 } else { r.read(2)? as usize };
            let trail = if class == FrameClass::VarFix { NUM_TIME_SLOTS } else { NUM_TIME_SLOTS + r.read(2)? as usize };
            let rel0 = if class == FrameClass::FixVar { 0 } else { r.read(2)? as usize };
            let rel1 = if class == FrameClass::VarFix { 0 } else { r.read(2)? as usize };
            let (n_lead, n_trail) = match class {
                FrameClass::FixVar => (0, rel1),
                FrameClass::VarFix => (rel0, 0),
                _ => (rel0, rel1),
            };
            let mut lead_rel = Vec::new();
            let mut trail_rel = Vec::new();
            for _ in 0..n_lead {
                lead_rel.push(2 * r.read(2)? as usize + 2);
            }
            for _ in 0..n_trail {
                trail_rel.push(2 * r.read(2)? as usize + 2);
            }
            let num_env = lead_rel.len() + trail_rel.len() + 1;
            if num_env > MAX_ENV {
                return Err(Error::Invalid("envelope count"));
            }
            g.num_env = num_env;
            pointer = r.read(ptr_bits(num_env))?;
            if pointer as usize > num_env + 1 {
                return Err(Error::Invalid("pointer"));
            }
            let mut res = [false; MAX_ENV];
            if class == FrameClass::FixVar {
                for i in 0..num_env {
                    res[num_env - 1 - i] = r.bit()?;
                }
            } else {
                for v in res.iter_mut().take(num_env) {
                    *v = r.bit()?;
                }
            }
            g.freq_res = res;
            g.t_env[0] = lead;
            g.t_env[num_env] = trail;
            for (i, &rel) in lead_rel.iter().enumerate() {
                g.t_env[i + 1] = g.t_env[i] + rel;
            }
            for (i, &rel) in trail_rel.iter().enumerate() {
                let at = num_env - i;
                if g.t_env[at] < rel {
                    return Err(Error::Invalid("border"));
                }
                g.t_env[at - 1] = g.t_env[at] - rel;
            }
            for i in 0..num_env {
                if g.t_env[i + 1] <= g.t_env[i] || g.t_env[i + 1] > NUM_TIME_SLOTS + 3 {
                    return Err(Error::Invalid("border order"));
                }
            }
        }
    }
    let n = g.num_env;
    g.num_noise = if n > 1 { 2 } else { 1 };
    g.t_noise[0] = g.t_env[0];
    g.t_noise[g.num_noise] = g.t_env[n];
    if g.num_noise > 1 {
        let mid = match class {
            FrameClass::FixFix => n / 2,
            FrameClass::FixVar | FrameClass::VarVar => n - (pointer as usize).saturating_sub(1).max(1),
            FrameClass::VarFix => match pointer {
                0 => 1,
                1 => n - 1,
                p => p as usize - 1,
            },
        };
        g.t_noise[1] = g.t_env[mid];
    }
    g.l_a = match class {
        FrameClass::FixFix => -1,
        FrameClass::FixVar | FrameClass::VarVar => {
            if pointer > 0 {
                n as i32 + 1 - pointer as i32
            } else {
                -1
            }
        }
        FrameClass::VarFix => {
            if pointer == 0 {
                -1
            } else {
                pointer as i32 - 1
            }
        }
    };
    Ok((g, amp_res))
}

struct Huff {
    time: &'static [(u8, u32)],
    freq: &'static [(u8, u32)],
}

fn envelope_tables(amp_res: bool, balance: bool) -> Huff {
    match (amp_res, balance) {
        (false, false) => Huff { time: &T_HUFFMAN_ENV_1_5DB, freq: &F_HUFFMAN_ENV_1_5DB },
        (false, true) => Huff { time: &T_HUFFMAN_ENV_BAL_1_5DB, freq: &F_HUFFMAN_ENV_BAL_1_5DB },
        (true, false) => Huff { time: &T_HUFFMAN_ENV_3_0DB, freq: &F_HUFFMAN_ENV_3_0DB },
        (true, true) => Huff { time: &T_HUFFMAN_ENV_BAL_3_0DB, freq: &F_HUFFMAN_ENV_BAL_3_0DB },
    }
}

fn noise_tables(balance: bool) -> Huff {
    if balance {
        Huff { time: &T_HUFFMAN_NOISE_BAL_3_0DB, freq: &F_HUFFMAN_ENV_BAL_3_0DB }
    } else {
        Huff { time: &T_HUFFMAN_NOISE_3_0DB, freq: &F_HUFFMAN_ENV_3_0DB }
    }
}

fn delta(r: &mut BitReader, table: &[(u8, u32)]) -> Result<i32> {
    Ok(r.code(table)? as i32 - (table.len() as i32 - 1) / 2)
}

fn dtdf(r: &mut BitReader, g: &Grid) -> Result<([bool; MAX_ENV], [bool; 2])> {
    let mut df_env = [false; MAX_ENV];
    for v in df_env.iter_mut().take(g.num_env) {
        *v = r.bit()?;
    }
    let mut df_noise = [false; 2];
    for v in df_noise.iter_mut().take(g.num_noise) {
        *v = r.bit()?;
    }
    Ok((df_env, df_noise))
}

fn invf(r: &mut BitReader, b: &Bands) -> Result<Vec<u8>> {
    (0..b.n_noise()).map(|_| r.read(2).map(|v| v as u8)).collect()
}

fn new_channel(g: Grid, amp_res: bool, df: ([bool; MAX_ENV], [bool; 2]), invf: Vec<u8>) -> ChannelData {
    ChannelData {
        grid: g,
        amp_res,
        df_env: df.0,
        df_noise: df.1,
        invf,
        env: Vec::new(),
        noise: Vec::new(),
        harmonic: Vec::new(),
    }
}

fn envelope(r: &mut BitReader, b: &Bands, c: &mut ChannelData, balance: bool) -> Result<()> {
    let t = envelope_tables(c.amp_res, balance);
    let start_bits = match (c.amp_res, balance) {
        (false, false) => 7,
        (true, false) => 6,
        (false, true) => 6,
        (true, true) => 5,
    };
    c.env.clear();
    for e in 0..c.grid.num_env {
        let n = if c.grid.freq_res[e] { b.n_high() } else { b.n_low() };
        let mut row = Vec::with_capacity(n);
        if c.df_env[e] {
            for _ in 0..n {
                row.push(delta(r, t.time)?);
            }
        } else {
            row.push(r.read(start_bits)? as i32);
            for _ in 1..n {
                row.push(delta(r, t.freq)?);
            }
        }
        c.env.push(row);
    }
    Ok(())
}

fn noise(r: &mut BitReader, b: &Bands, c: &mut ChannelData, balance: bool) -> Result<()> {
    let t = noise_tables(balance);
    c.noise.clear();
    for i in 0..c.grid.num_noise {
        let n = b.n_noise();
        let mut row = Vec::with_capacity(n);
        if c.df_noise[i] {
            for _ in 0..n {
                row.push(delta(r, t.time)?);
            }
        } else {
            row.push(r.read(5)? as i32);
            for _ in 1..n {
                row.push(delta(r, t.freq)?);
            }
        }
        c.noise.push(row);
    }
    Ok(())
}

fn harmonic(r: &mut BitReader, b: &Bands, c: &mut ChannelData) -> Result<()> {
    c.harmonic = vec![false; b.n_high()];
    if r.bit()? {
        for v in c.harmonic.iter_mut() {
            *v = r.bit()?;
        }
    }
    Ok(())
}

impl SbrExtensionData {
    pub(crate) fn parse(
        r: &mut BitReader,
        id: super::IdSynEle,
        crc_flag: bool,
        fs_sbr: u32,
        size_bytes: Option<u32>,
        prev: Option<SbrHeader>,
    ) -> Result<Self> {
        let crc = if crc_flag { Some(r.read(10)? as u16) } else { None };
        let crc_start = r.position();
        let header = if r.bit()? { Some(SbrHeader::parse(r)?) } else { None };
        let (header, reset) = match (header, prev) {
            (Some(h), Some(p)) => (h, !h.same_tables(&p)),
            (Some(h), None) => (h, true),
            (None, Some(p)) => (p, false),
            (None, None) => return Err(Error::Invalid("no header")),
        };
        let bands = bands::build(&header, fs_sbr)?;
        let cpe = id == super::IdSynEle::Cpe;
        if r.bit()? {
            r.skip(if cpe { 8 } else { 4 })?;
        }
        let mut coupling = false;
        let mut channels = Vec::new();
        if cpe {
            coupling = r.bit()?;
            if coupling {
                let (g, amp) = grid(r, header.amp_res)?;
                let d0 = dtdf(r, &g)?;
                let d1 = dtdf(r, &g)?;
                let inv = invf(r, &bands)?;
                let mut c0 = new_channel(g.clone(), amp, d0, inv.clone());
                let mut c1 = new_channel(g, amp, d1, inv);
                envelope(r, &bands, &mut c0, false)?;
                noise(r, &bands, &mut c0, false)?;
                envelope(r, &bands, &mut c1, true)?;
                noise(r, &bands, &mut c1, true)?;
                channels.push(c0);
                channels.push(c1);
            } else {
                let (g0, a0) = grid(r, header.amp_res)?;
                let (g1, a1) = grid(r, header.amp_res)?;
                let d0 = dtdf(r, &g0)?;
                let d1 = dtdf(r, &g1)?;
                let i0 = invf(r, &bands)?;
                let i1 = invf(r, &bands)?;
                let mut c0 = new_channel(g0, a0, d0, i0);
                let mut c1 = new_channel(g1, a1, d1, i1);
                envelope(r, &bands, &mut c0, false)?;
                envelope(r, &bands, &mut c1, false)?;
                noise(r, &bands, &mut c0, false)?;
                noise(r, &bands, &mut c1, false)?;
                channels.push(c0);
                channels.push(c1);
            }
            for c in channels.iter_mut() {
                harmonic(r, &bands, c)?;
            }
        } else {
            let (g, a) = grid(r, header.amp_res)?;
            let d = dtdf(r, &g)?;
            let inv = invf(r, &bands)?;
            let mut c0 = new_channel(g, a, d, inv);
            envelope(r, &bands, &mut c0, false)?;
            noise(r, &bands, &mut c0, false)?;
            harmonic(r, &bands, &mut c0)?;
            channels.push(c0);
        }
        let mut ps = None;
        if r.bit()? {
            let mut count = r.read(4)? as usize;
            if count == 15 {
                count += r.read(8)? as usize;
            }
            let end = r.position() + count * 8;
            if count > 0 && !cpe && r.read(2)? == 2 {
                let len = end.saturating_sub(r.position()).min(r.bits_left());
                ps = Some(PsData { raw: r.copy_bits(len)? });
            }
            if r.position() < end {
                r.skip((end - r.position()).min(r.bits_left()))?;
            }
        }
        let _ = size_bytes;
        let crc_end = r.position();
        Ok(Self { header, reset, crc, bands, coupling, channels, ps, crc_range: (crc_start, crc_end) })
    }

    pub(crate) fn verify_crc(&self, payload: &[u8]) -> std::result::Result<(), ()> {
        match self.crc {
            Some(expected) if super::crc(payload, self.crc_range.0 as u64, self.crc_range.1 as u64) != expected => {
                Err(())
            }
            _ => Ok(()),
        }
    }
}
