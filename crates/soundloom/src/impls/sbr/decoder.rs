//! Per frame flow: analysis of the core samples, delta accumulation and dequantization of envelope and noise levels (balance coding for coupled pairs), high band generation and adjustment, assembly with the delayed low band, optional parametric stereo, synthesis. The first slots of a frame take the high band the previous frame already produced for them.

use super::adjust::{self, Levels, Params, SLOTS, State};
use super::bands::Bands;
use super::bits::{Error, Result};
use super::data::{ChannelData, SbrExtensionData};
use super::header::SbrHeader;
use super::ps::PsDecoder;
use super::qmf::{Analysis, Complex, Synthesis};

const FRAME_SLOTS: usize = 32;
const OVERLAP: usize = SLOTS - FRAME_SLOTS;

struct Channel {
    analysis: Analysis,
    x_low: Vec<Vec<Complex>>,
    prev_env: Vec<i32>,
    prev_high: bool,
    prev_noise: Vec<i32>,
    bw: Vec<f64>,
    pending: Vec<Vec<Complex>>,
    state: State,
    l_ap: i32,
}

impl Channel {
    fn new() -> Self {
        Self {
            analysis: Analysis::new(),
            x_low: vec![vec![(0.0, 0.0); 40]; 32],
            prev_env: Vec::new(),
            prev_high: false,
            prev_noise: Vec::new(),
            bw: Vec::new(),
            pending: vec![vec![(0.0, 0.0); 64]; OVERLAP],
            state: State::new(),
            l_ap: -1,
        }
    }

    fn reset_frame_state(&mut self, b: &Bands) {
        self.prev_env = vec![0; b.n_high().max(b.n_low())];
        self.prev_high = false;
        self.prev_noise = vec![0; b.n_noise()];
        self.bw = vec![0.0; b.n_noise()];
        self.pending.iter_mut().for_each(|s| s.iter_mut().for_each(|v| *v = (0.0, 0.0)));
        self.state = State::new();
        self.l_ap = -1;
    }
}

pub(crate) struct SbrDecoder {
    channels: Vec<Channel>,
    bands: Option<Bands>,
    header: Option<SbrHeader>,
    ps: Option<PsDecoder>,
    synthesis: Vec<Synthesis>,
    fs: u32,
}

fn decode_envelope(c: &mut Channel, b: &Bands, d: &ChannelData, balance: bool) -> Vec<Vec<i32>> {
    let mult = if balance { 2 } else { 1 };
    let odd = b.n_high() & 1;
    let mut out: Vec<Vec<i32>> = Vec::with_capacity(d.grid.num_env);
    let mut prev = c.prev_env.clone();
    let mut prev_high = c.prev_high;
    for e in 0..d.grid.num_env {
        let high = d.grid.freq_res[e];
        let n = if high { b.n_high() } else { b.n_low() };
        let raw = &d.env[e];
        let mut row = vec![0i32; n];
        if d.df_env[e] {
            for j in 0..n {
                let from = if prev_high == high {
                    j
                } else if high {
                    (j + odd) >> 1
                } else if j > 0 {
                    2 * j - odd
                } else {
                    0
                };
                row[j] = prev.get(from).copied().unwrap_or(0) + mult * raw[j];
            }
        } else {
            row[0] = mult * raw[0];
            for j in 1..n {
                row[j] = row[j - 1] + mult * raw[j];
            }
        }
        prev = row.clone();
        prev_high = high;
        out.push(row);
    }
    c.prev_env = prev;
    c.prev_high = prev_high;
    out
}

fn decode_noise(c: &mut Channel, d: &ChannelData, balance: bool) -> Vec<Vec<i32>> {
    let mult = if balance { 2 } else { 1 };
    let mut out: Vec<Vec<i32>> = Vec::new();
    let mut prev = c.prev_noise.clone();
    for i in 0..d.grid.num_noise {
        let raw = &d.noise[i];
        let n = raw.len();
        let mut row = vec![0i32; n];
        if d.df_noise[i] {
            for j in 0..n {
                row[j] = prev.get(j).copied().unwrap_or(0) + mult * raw[j];
            }
        } else {
            row[0] = mult * raw[0];
            for j in 1..n {
                row[j] = row[j - 1] + mult * raw[j];
            }
        }
        prev = row.clone();
        out.push(row);
    }
    c.prev_noise = prev;
    out
}

fn dequantize(ext: &SbrExtensionData, q: &[(Vec<Vec<i32>>, Vec<Vec<i32>>)]) -> Vec<Levels> {
    let alpha = |amp: bool| if amp { 1.0 } else { 0.5 };
    if ext.coupling {
        let a = alpha(ext.channels[0].amp_res);
        let pan = if ext.channels[0].amp_res { 12.0 } else { 24.0 };
        let mut left = Levels { env: Vec::new(), noise: Vec::new() };
        let mut right = Levels { env: Vec::new(), noise: Vec::new() };
        for (l, r) in q[0].0.iter().zip(&q[1].0) {
            let mut row_l = Vec::new();
            let mut row_r = Vec::new();
            for (&x, &y) in l.iter().zip(r) {
                let t1 = (f64::from(x) * a + 7.0).exp2();
                let t2 = ((pan - f64::from(y)) * a).exp2();
                row_l.push(t1 / (1.0 + t2));
                row_r.push(t1 * t2 / (1.0 + t2));
            }
            left.env.push(row_l);
            right.env.push(row_r);
        }
        for (l, r) in q[0].1.iter().zip(&q[1].1) {
            let mut row_l = Vec::new();
            let mut row_r = Vec::new();
            for (&x, &y) in l.iter().zip(r) {
                let t1 = (6.0 - f64::from(x) + 1.0).exp2();
                let t2 = (12.0 - f64::from(y)).exp2();
                row_l.push(t1 / (1.0 + t2));
                row_r.push(t1 * t2 / (1.0 + t2));
            }
            left.noise.push(row_l);
            right.noise.push(row_r);
        }
        vec![left, right]
    } else {
        ext.channels
            .iter()
            .zip(q)
            .map(|(c, (env, noise))| {
                let a = alpha(c.amp_res);
                Levels {
                    env: env.iter().map(|r| r.iter().map(|&v| (f64::from(v) * a + 6.0).exp2()).collect()).collect(),
                    noise: noise.iter().map(|r| r.iter().map(|&v| (6.0 - f64::from(v)).exp2()).collect()).collect(),
                }
            })
            .collect()
    }
}

impl SbrDecoder {
    pub(crate) fn new(fs: u32, channels: usize) -> Result<Self> {
        if channels == 0 || channels > 2 {
            return Err(Error::Invalid("channel count"));
        }
        Ok(Self {
            channels: (0..channels).map(|_| Channel::new()).collect(),
            bands: None,
            header: None,
            ps: None,
            synthesis: (0..channels).map(|_| Synthesis::new()).collect(),
            fs,
        })
    }

    fn analyse(&mut self, pcm: &[&[f64]]) -> Result<()> {
        for (c, input) in self.channels.iter_mut().zip(pcm) {
            if input.len() != FRAME_SLOTS * 32 {
                return Err(Error::Invalid("frame length"));
            }
            for j in 0..8 {
                for k in 0..32 {
                    c.x_low[k][j] = c.x_low[k][j + FRAME_SLOTS];
                }
            }
            for l in 0..FRAME_SLOTS {
                let slot = c.analysis.slot(&input[32 * l..32 * l + 32]);
                #[allow(clippy::needless_range_loop)]
                for k in 0..32 {
                    c.x_low[k][8 + l] = slot[k];
                }
            }
        }
        Ok(())
    }

    fn synthesise(&mut self, x: &[Vec<Vec<Complex>>]) -> Vec<Vec<f64>> {
        while self.synthesis.len() < x.len() {
            self.synthesis.push(Synthesis::new());
        }
        let mut out = Vec::new();
        for (synth, slots) in self.synthesis.iter_mut().zip(x) {
            let mut pcm = vec![0.0; FRAME_SLOTS * 64];
            for (l, slot) in slots.iter().take(FRAME_SLOTS).enumerate() {
                let mut v = [(0.0, 0.0); 64];
                v.copy_from_slice(&slot[..64]);
                synth.slot(&v, &mut pcm[64 * l..64 * l + 64]);
            }
            out.push(pcm);
        }
        out
    }

    fn low_band(c: &Channel, kx: usize) -> Vec<Vec<Complex>> {
        (0..SLOTS)
            .map(|l| {
                let mut slot = vec![(0.0, 0.0); 64];
                #[allow(clippy::needless_range_loop)]
                for k in 0..kx.min(32) {
                    slot[k] = c.x_low[k][l + 2];
                }
                slot
            })
            .collect()
    }

    pub(crate) fn upsample_frame(&mut self, pcm: &[&[f64]]) -> Result<Vec<Vec<f64>>> {
        self.analyse(pcm)?;
        let kx = self.bands.as_ref().map_or(32, |b| b.kx);
        let x: Vec<Vec<Vec<Complex>>> = self.channels.iter().map(|c| Self::low_band(c, kx)).collect();
        Ok(self.synthesise(&x))
    }

    pub(crate) fn process_frame(&mut self, ext: &SbrExtensionData, pcm: &[&[f64]]) -> Result<Vec<Vec<f64>>> {
        if ext.channels.len() != self.channels.len() {
            return Err(Error::Invalid("element layout"));
        }
        if ext.reset || self.bands.is_none() {
            self.bands = Some(ext.bands.clone());
            for c in self.channels.iter_mut() {
                c.reset_frame_state(&ext.bands);
            }
        }
        self.header = Some(ext.header);
        self.analyse(pcm)?;
        let b = self.bands.clone().unwrap();
        let mut quantized = Vec::new();
        for (c, d) in self.channels.iter_mut().zip(&ext.channels) {
            let balance = ext.coupling && quantized.len() == 1;
            let env = decode_envelope(c, &b, d, balance);
            let noise = decode_noise(c, d, balance);
            quantized.push((env, noise));
        }
        let levels = dequantize(ext, &quantized);
        let mut x_all: Vec<Vec<Vec<Complex>>> = Vec::new();
        for ((c, d), lv) in self.channels.iter_mut().zip(&ext.channels).zip(&levels) {
            let g = &d.grid;
            let from = 2 * g.t_env[0];
            let to = 2 * g.t_env[g.num_env];
            adjust::chirp(&mut c.bw, &d.invf);
            let mut hf = vec![vec![(0.0, 0.0); 64]; SLOTS];
            #[allow(clippy::needless_range_loop)]
            for l in 0..from.min(OVERLAP) {
                hf[l].clone_from(&c.pending[l]);
            }
            adjust::generate(&c.x_low, &b, &c.bw, from, to, &mut hf);
            let params = Params {
                l_ap: c.l_ap,
                reset: ext.reset,
                interpol_freq: ext.header.interpol_freq,
                smoothing: !ext.header.smoothing_mode,
                limiter_gains: usize::from(ext.header.limiter_gains),
            };
            adjust::adjust(&mut hf, &b, d, lv, &params, &mut c.state);
            let mut x = Self::low_band(c, b.kx);
            for l in 0..SLOTS {
                for k in b.kx..b.kx + b.m {
                    x[l][k] = hf[l][k];
                }
            }
            for l in 0..OVERLAP {
                c.pending[l].clone_from(&hf[FRAME_SLOTS + l]);
            }
            c.l_ap = if g.l_a == g.num_env as i32 { 0 } else { -1 };
            x_all.push(x);
        }
        if let Some(ps) = ext.ps.as_ref() {
            if self.ps.is_none() {
                self.ps = Some(PsDecoder::new());
            }
            if let Some(dec) = self.ps.as_mut() {
                let mono = x_all.remove(0);
                let (l, r) = dec.process(&mono, ps, b.kx + b.m);
                x_all = vec![l, r];
            }
        }
        let _ = self.fs;
        Ok(self.synthesise(&x_all))
    }
}
