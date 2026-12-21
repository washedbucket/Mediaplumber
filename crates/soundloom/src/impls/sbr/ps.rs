//! Parametric stereo: reading intensity and correlation parameters (and phase differences when present) from the extension, the hybrid filter bank that splits the lowest bands (20 or 34 band layout), the decorrelator, interpolated mixing matrices per time slot, and hybrid synthesis back to two 64 band signals.

use super::bits::{BitReader, Error, Result};
use super::qmf::Complex;
use super::tables::*;
use std::f64::consts::{FRAC_PI_4, PI, SQRT_2};

const NR_PAR: [usize; 6] = [10, 20, 34, 10, 20, 34];
const NR_IPDOPD: [usize; 6] = [5, 11, 17, 5, 11, 17];
const NUM_ENV: [[usize; 4]; 2] = [[0, 1, 2, 4], [1, 2, 3, 4]];
const SLOTS: usize = 32;
const LOOKAHEAD: usize = 6;
const DECAY_SLOPE: f64 = 0.05;
const Q_PHI: f64 = 0.39;
const PEAK_DECAY: f64 = 0.765_928_338_364_65;
const A_SMOOTH: f64 = 0.25;
const GAMMA: f64 = 1.5;
const LONG_DELAY: usize = 14;

fn mul(a: Complex, b: Complex) -> Complex {
    (a.0 * b.0 - a.1 * b.1, a.0 * b.1 + a.1 * b.0)
}

fn add(a: Complex, b: Complex) -> Complex {
    (a.0 + b.0, a.1 + b.1)
}

fn scale(a: Complex, s: f64) -> Complex {
    (a.0 * s, a.1 * s)
}

fn conj(a: Complex) -> Complex {
    (a.0, -a.1)
}

fn norm(a: Complex) -> f64 {
    a.0 * a.0 + a.1 * a.1
}

fn unit(angle: f64) -> Complex {
    (angle.cos(), angle.sin())
}

#[derive(Debug, Clone)]
pub(crate) struct PsData {
    pub raw: Vec<u8>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Config {
    iid: Option<u8>,
    icc: Option<u8>,
    ext: bool,
}

impl Config {
    fn is34(&self) -> bool {
        self.iid.is_some_and(|m| m % 3 == 2) || self.icc.is_some_and(|m| m % 3 == 2)
    }

    fn fine_iid(&self) -> bool {
        self.iid.is_some_and(|m| m >= 3)
    }
}

#[derive(Debug, Clone, Default)]
struct Track {
    dt: Vec<bool>,
    delta: Vec<Vec<i32>>,
}

struct Parsed {
    config: Config,
    num_env: usize,
    border: Vec<usize>,
    #[allow(dead_code)]
    explicit: bool,
    iid: Track,
    icc: Track,
    ipd: Track,
    opd: Track,
    ipdopd: bool,
}

fn read_track(
    r: &mut BitReader,
    envs: usize,
    count: usize,
    df: &[(u8, u32)],
    dt: &[(u8, u32)],
    offset: i32,
) -> Result<Track> {
    let mut out = Track::default();
    for _ in 0..envs {
        let time = r.bit()?;
        let table = if time { dt } else { df };
        let mut row = Vec::with_capacity(count);
        for _ in 0..count {
            row.push(r.code(table)? as i32 - offset);
        }
        out.dt.push(time);
        out.delta.push(row);
    }
    Ok(out)
}

fn parse(raw: &[u8], previous: Option<Config>) -> Result<Option<Parsed>> {
    let mut r = BitReader::new(raw);
    let config = if r.bit()? {
        let iid = if r.bit()? { Some(r.read(3)? as u8) } else { None };
        let icc = if r.bit()? { Some(r.read(3)? as u8) } else { None };
        let ext = r.bit()?;
        if iid.is_some_and(|m| m > 5) || icc.is_some_and(|m| m > 5) {
            return Err(Error::Invalid("parameter mode"));
        }
        Config { iid, icc, ext }
    } else {
        match previous {
            Some(c) => c,
            None => return Ok(None),
        }
    };
    let explicit = r.bit()?;
    let index = r.read(2)? as usize;
    let num_env = NUM_ENV[usize::from(explicit)][index];
    let mut border = Vec::new();
    if explicit {
        for _ in 0..num_env {
            border.push((r.read(5)? as usize).min(SLOTS - 1));
        }
    } else {
        for e in 0..num_env {
            border.push(SLOTS * (e + 1) / num_env - 1);
        }
    }
    let mut parsed = Parsed {
        config,
        num_env,
        border,
        explicit,
        iid: Track::default(),
        icc: Track::default(),
        ipd: Track::default(),
        opd: Track::default(),
        ipdopd: false,
    };
    if let Some(m) = config.iid {
        let (df, dt, offset): (&[(u8, u32)], &[(u8, u32)], i32) =
            if m >= 3 { (&HUFF_IID_FINE_DF, &HUFF_IID_FINE_DT, 30) } else { (&HUFF_IID_DF, &HUFF_IID_DT, 14) };
        parsed.iid = read_track(&mut r, num_env, NR_PAR[usize::from(m)], df, dt, offset)?;
    }
    if let Some(m) = config.icc {
        parsed.icc = read_track(&mut r, num_env, NR_PAR[usize::from(m)], &HUFF_ICC_DF, &HUFF_ICC_DT, 7)?;
    }
    if config.ext {
        let mut count = r.read(4)? as usize;
        if count == 15 {
            count += r.read(8)? as usize;
        }
        let end = r.position() + 8 * count;
        let nr = NR_IPDOPD[usize::from(config.iid.unwrap_or(0))];
        while end.saturating_sub(r.position()) > 7 {
            let id = r.read(2)?;
            if id != 0 {
                break;
            }
            parsed.ipdopd = r.bit()?;
            if parsed.ipdopd {
                let mut ipd = Track::default();
                let mut opd = Track::default();
                for _ in 0..num_env {
                    let t = read_track(&mut r, 1, nr, &HUFF_IPD_DF, &HUFF_IPD_DT, 0)?;
                    ipd.dt.push(t.dt[0]);
                    ipd.delta.push(t.delta[0].clone());
                    let t = read_track(&mut r, 1, nr, &HUFF_OPD_DF, &HUFF_OPD_DT, 0)?;
                    opd.dt.push(t.dt[0]);
                    opd.delta.push(t.delta[0].clone());
                }
                parsed.ipd = ipd;
                parsed.opd = opd;
            }
            r.bit()?;
        }
    }
    Ok(Some(parsed))
}

fn resolve(track: &Track, state: &mut Vec<i32>, count: usize, range: Option<(i32, i32)>) -> Vec<Vec<i32>> {
    let mut rows: Vec<Vec<i32>> = Vec::new();
    if track.delta.is_empty() {
        state.clear();
        return rows;
    }
    let step = |prev: i32, delta: i32| -> i32 {
        match range {
            Some((lo, hi)) => (prev + delta).clamp(lo, hi),
            None => (prev + delta).rem_euclid(8),
        }
    };
    for (e, deltas) in track.delta.iter().enumerate() {
        let mut row = Vec::with_capacity(count);
        if track.dt[e] {
            for (b, &d) in deltas.iter().enumerate() {
                let prev = if e > 0 { rows[e - 1].get(b).copied() } else { state.get(b).copied() }.unwrap_or(0);
                row.push(step(prev, d));
            }
        } else {
            let mut prev = 0;
            for &d in deltas {
                prev = step(prev, d);
                row.push(prev);
            }
        }
        rows.push(row);
    }
    *state = rows.last().cloned().unwrap_or_default();
    rows
}

fn remap(v: &[i32], target: usize) -> Vec<i32> {
    let apply = |table: &[(&[usize], &[i32], i32)], v: &[i32]| -> Vec<i32> {
        table.iter().map(|(src, w, den)| src.iter().zip(*w).map(|(&i, &k)| k * v[i]).sum::<i32>() / den).collect()
    };
    match (v.len(), target) {
        (n, t) if n == t => v.to_vec(),
        (10, 20) => (0..20).map(|k| v[k / 2]).collect(),
        (20, 34) => apply(&MAP_20_TO_34, v),
        (10, 34) => {
            let wide: Vec<i32> = (0..20).map(|k| v[k / 2]).collect();
            apply(&MAP_20_TO_34, &wide)
        }
        (34, 20) => apply(&MAP_34_TO_20, v),
        _ => v.to_vec(),
    }
}

struct Layout {
    is34: bool,
    split: usize,
    offset: usize,
    bands: usize,
    params: usize,
    map: &'static [u8],
    conjugate: &'static [usize],
}

fn layout(is34: bool) -> Layout {
    if is34 {
        Layout { is34, split: 5, offset: 32, bands: 91, params: 34, map: &B_K_34, conjugate: &[9, 10, 11] }
    } else {
        Layout { is34, split: 3, offset: 10, bands: 71, params: 20, map: &B_K_20, conjugate: &[0, 1] }
    }
}

fn split_info(l: &Layout, p: usize) -> (usize, &'static [f64; PROTO_LEN], bool) {
    if l.is34 {
        [(12, &G0_Q12, true), (8, &G1_Q8, true), (4, &G234_Q4, true), (4, &G234_Q4, true), (4, &G234_Q4, true)][p]
    } else {
        [(8, &G0_Q8, true), (2, &G12_Q2, false), (2, &G12_Q2, false)][p]
    }
}

fn hybrid_row(l: &Layout, p: usize, q: usize) -> Vec<usize> {
    if l.is34 {
        vec![[0usize, 12, 20, 24, 28][p] + q]
    } else {
        match p {
            0 => vec![match q {
                6 => 0,
                7 => 1,
                0 => 2,
                1 => 3,
                2 | 5 => 4,
                _ => 5,
            }],
            1 => vec![if q == 0 { 7 } else { 6 }],
            _ => vec![8 + q],
        }
    }
}

struct Hybrid {
    history: Vec<[Complex; LOOKAHEAD]>,
}

impl Hybrid {
    fn analyse(&mut self, l: &Layout, x: &[Vec<Complex>]) -> Vec<Vec<Complex>> {
        let mut out = vec![vec![(0.0, 0.0); l.bands]; SLOTS];
        for p in 0..l.split {
            let mut buf = [(0.0, 0.0); LOOKAHEAD + SLOTS + LOOKAHEAD];
            buf[..LOOKAHEAD].copy_from_slice(&self.history[p]);
            for (j, slot) in x.iter().enumerate().take(SLOTS + LOOKAHEAD) {
                buf[LOOKAHEAD + j] = slot[p];
            }
            let (count, g, complex) = split_info(l, p);
            for q in 0..count {
                let mut filter = [(0.0, 0.0); PROTO_LEN];
                for (m, f) in filter.iter_mut().enumerate() {
                    let d = m as f64 - 6.0;
                    *f = if complex {
                        let angle = 2.0 * PI / count as f64 * (q as f64 + 0.5) * d;
                        scale(unit(angle), g[m])
                    } else {
                        (g[m] * (2.0 * PI * q as f64 / count as f64 * d).cos(), 0.0)
                    };
                }
                for (n, row) in out.iter_mut().enumerate() {
                    let mut acc = (0.0, 0.0);
                    for (m, &f) in filter.iter().enumerate() {
                        acc = add(acc, mul(f, buf[n + 12 - m]));
                    }
                    for k in hybrid_row(l, p, q) {
                        row[k] = add(row[k], acc);
                    }
                }
            }
            for j in 0..LOOKAHEAD {
                self.history[p][j] = x[SLOTS - LOOKAHEAD + j][p];
            }
        }
        for (n, row) in out.iter_mut().enumerate() {
            for k in l.split..64 {
                row[l.offset + k - l.split] = x[n][k];
            }
        }
        out
    }
}

fn synthesise(l: &Layout, rows: &[Vec<Complex>]) -> Vec<Vec<Complex>> {
    let spans: &[(usize, usize)] =
        if l.is34 { &[(0, 12), (12, 20), (20, 24), (24, 28), (28, 32)] } else { &[(0, 6), (6, 8), (8, 10)] };
    rows.iter()
        .map(|row| {
            let mut slot = vec![(0.0, 0.0); 64];
            for (p, &(lo, hi)) in spans.iter().enumerate() {
                for &v in &row[lo..hi] {
                    slot[p] = add(slot[p], v);
                }
            }
            for k in l.split..64 {
                slot[k] = row[l.offset + k - l.split];
            }
            slot
        })
        .collect()
}

struct Decorrelator {
    allpass_bands: usize,
    short_delay: usize,
    decay_cutoff: usize,
    phase: Vec<Complex>,
    fraction: Vec<[Complex; 3]>,
    decay: Vec<f64>,
    input: Vec<[Complex; 2]>,
    links: Vec<[Vec<Complex>; 3]>,
    link_pos: Vec<[usize; 3]>,
    delay: Vec<Vec<Complex>>,
    delay_pos: Vec<usize>,
    peak: Vec<f64>,
    energy: Vec<f64>,
    difference: Vec<f64>,
}

fn center_frequency(is34: bool, k: usize) -> f64 {
    if is34 {
        F_CENTER_34.get(k).copied().unwrap_or(k as f64 + 0.5 - 27.0)
    } else {
        F_CENTER_20.get(k).copied().unwrap_or(k as f64 + 0.5 - 7.0)
    }
}

impl Decorrelator {
    fn new(l: &Layout) -> Self {
        let (allpass_bands, short_delay, decay_cutoff) = if l.is34 { (50, 62, 32) } else { (30, 42, 10) };
        let mut phase = Vec::new();
        let mut fraction = Vec::new();
        let mut decay = Vec::new();
        for k in 0..allpass_bands {
            let f = center_frequency(l.is34, k);
            phase.push(unit(-PI * Q_PHI * f));
            fraction.push([unit(-PI * Q_FRACT[0] * f), unit(-PI * Q_FRACT[1] * f), unit(-PI * Q_FRACT[2] * f)]);
            decay.push(if k > decay_cutoff { (1.0 - DECAY_SLOPE * (k - decay_cutoff) as f64).max(0.0) } else { 1.0 });
        }
        let delay =
            (allpass_bands..l.bands).map(|k| vec![(0.0, 0.0); if k < short_delay { LONG_DELAY } else { 1 }]).collect();
        Self {
            allpass_bands,
            short_delay,
            decay_cutoff,
            phase,
            fraction,
            decay,
            input: vec![[(0.0, 0.0); 2]; allpass_bands],
            links: (0..allpass_bands)
                .map(|_| {
                    [
                        vec![(0.0, 0.0); ALLPASS_DELAY[0]],
                        vec![(0.0, 0.0); ALLPASS_DELAY[1]],
                        vec![(0.0, 0.0); ALLPASS_DELAY[2]],
                    ]
                })
                .collect(),
            link_pos: vec![[0; 3]; allpass_bands],
            delay,
            delay_pos: vec![0; l.bands - allpass_bands],
            peak: vec![0.0; l.params],
            energy: vec![0.0; l.params],
            difference: vec![0.0; l.params],
        }
    }

    fn clear_from(&mut self, first: usize, bands: usize) {
        for k in first..self.allpass_bands.min(bands) {
            self.input[k] = [(0.0, 0.0); 2];
            for link in self.links[k].iter_mut() {
                link.iter_mut().for_each(|v| *v = (0.0, 0.0));
            }
            self.link_pos[k] = [0; 3];
        }
        for k in first.max(self.allpass_bands)..bands {
            let i = k - self.allpass_bands;
            self.delay[i].iter_mut().for_each(|v| *v = (0.0, 0.0));
            self.delay_pos[i] = 0;
        }
    }

    fn process(&mut self, l: &Layout, s: &[Vec<Complex>]) -> Vec<Vec<Complex>> {
        let _ = (self.short_delay, self.decay_cutoff);
        let mut out = vec![vec![(0.0, 0.0); l.bands]; s.len()];
        for (n, row) in s.iter().enumerate() {
            let mut power = vec![0.0f64; l.params];
            for (k, &v) in row.iter().enumerate() {
                power[usize::from(l.map[k])] += norm(v);
            }
            let mut ratio = vec![1.0f64; l.params];
            for b in 0..l.params {
                let peak = (PEAK_DECAY * self.peak[b]).max(power[b]);
                self.peak[b] = peak;
                self.energy[b] += A_SMOOTH * (power[b] - self.energy[b]);
                self.difference[b] += A_SMOOTH * (peak - power[b] - self.difference[b]);
                if GAMMA * self.difference[b] > self.energy[b] {
                    ratio[b] = self.energy[b] / (GAMMA * self.difference[b]);
                }
            }
            for k in 0..self.allpass_bands {
                let delayed = self.input[k][1];
                self.input[k][1] = self.input[k][0];
                self.input[k][0] = row[k];
                let mut u = mul(self.phase[k], delayed);
                for m in 0..3 {
                    let coef = ALLPASS_GAIN[m] * self.decay[k];
                    let q = self.fraction[k][m];
                    let pos = self.link_pos[k][m];
                    let old = self.links[k][m][pos];
                    let fresh = add(u, scale(mul(q, old), coef));
                    u = add(mul(q, old), scale(fresh, -coef));
                    self.links[k][m][pos] = fresh;
                    self.link_pos[k][m] = (pos + 1) % ALLPASS_DELAY[m];
                }
                out[n][k] = scale(u, ratio[usize::from(l.map[k])]);
            }
            for k in self.allpass_bands..l.bands {
                let i = k - self.allpass_bands;
                let pos = self.delay_pos[i];
                let v = self.delay[i][pos];
                self.delay[i][pos] = row[k];
                self.delay_pos[i] = (pos + 1) % self.delay[i].len();
                out[n][k] = scale(v, ratio[usize::from(l.map[k])]);
            }
        }
        out
    }
}

fn mix_a(c: f64, rho: f64) -> [f64; 4] {
    let denom = (1.0 + c * c).sqrt();
    let c1 = SQRT_2 / denom;
    let c2 = SQRT_2 * c / denom;
    let alpha = 0.5 * rho.clamp(-1.0, 1.0).acos();
    let beta = alpha * (c1 - c2) / SQRT_2;
    [(alpha + beta).cos() * c2, (beta - alpha).cos() * c1, (alpha + beta).sin() * c2, (beta - alpha).sin() * c1]
}

fn mix_b(c: f64, rho: f64) -> [f64; 4] {
    let rho = rho.max(0.05);
    let mut alpha = if (c - 1.0).abs() < 1e-12 { FRAC_PI_4 } else { 0.5 * (2.0 * c * rho / (c * c - 1.0)).atan() };
    alpha -= (alpha / (PI / 2.0)).floor() * (PI / 2.0);
    let mu = 1.0 + (4.0 * rho * rho - 4.0) / (c + 1.0 / c).powi(2);
    let gamma = ((1.0 - mu) / (1.0 + mu)).max(0.0).sqrt().atan();
    [
        SQRT_2 * alpha.cos() * gamma.cos(),
        SQRT_2 * alpha.sin() * gamma.cos(),
        -SQRT_2 * alpha.sin() * gamma.sin(),
        SQRT_2 * alpha.cos() * gamma.sin(),
    ]
}

type Matrix = [Complex; 4];

pub(crate) struct PsDecoder {
    config: Option<Config>,
    layout: Layout,
    hybrid: Hybrid,
    decorrelator: Decorrelator,
    h_prev: Vec<Matrix>,
    ipd_hist: [Vec<f64>; 2],
    opd_hist: [Vec<f64>; 2],
    state: [Vec<i32>; 4],
    had_data: bool,
}

impl PsDecoder {
    pub(crate) fn new() -> Self {
        let l = layout(false);
        Self {
            config: None,
            hybrid: Hybrid { history: vec![[(0.0, 0.0); LOOKAHEAD]; l.split] },
            decorrelator: Decorrelator::new(&l),
            h_prev: vec![[(0.0, 0.0); 4]; l.params],
            ipd_hist: [vec![0.0; l.params], vec![0.0; l.params]],
            opd_hist: [vec![0.0; l.params], vec![0.0; l.params]],
            layout: l,
            state: [Vec::new(), Vec::new(), Vec::new(), Vec::new()],
            had_data: false,
        }
    }

    fn switch(&mut self, is34: bool) {
        let l = layout(is34);
        self.hybrid = Hybrid { history: vec![[(0.0, 0.0); LOOKAHEAD]; l.split] };
        self.decorrelator = Decorrelator::new(&l);
        let map = |values: &[f64]| -> Vec<f64> {
            let table: &[(&[usize], &[i32], i32)] = if is34 { &MAP_20_TO_34 } else { &MAP_34_TO_20 };
            table
                .iter()
                .map(|(src, w, den)| {
                    src.iter().zip(*w).map(|(&i, &k)| f64::from(k) * values[i]).sum::<f64>() / f64::from(*den)
                })
                .collect()
        };
        let mut next = vec![[(0.0, 0.0); 4]; l.params];
        for c in 0..4 {
            let re = map(&self.h_prev.iter().map(|h| h[c].0).collect::<Vec<_>>());
            let im = map(&self.h_prev.iter().map(|h| h[c].1).collect::<Vec<_>>());
            for (b, h) in next.iter_mut().enumerate() {
                h[c] = (re[b], im[b]);
            }
        }
        self.h_prev = next;
        self.ipd_hist = [vec![0.0; l.params], vec![0.0; l.params]];
        self.opd_hist = [vec![0.0; l.params], vec![0.0; l.params]];
        self.layout = l;
    }

    fn envelope(
        &mut self,
        p: &Parsed,
        iid: &[Vec<i32>],
        icc: &[Vec<i32>],
        ipd: &[Vec<i32>],
        opd: &[Vec<i32>],
        e: usize,
    ) -> Vec<Matrix> {
        let nb = self.layout.params;
        let take = |rows: &[Vec<i32>]| rows.get(e).map_or_else(|| vec![0; nb], |v| remap(v, nb));
        let iid = take(iid);
        let icc = take(icc);
        let mut out = vec![[(0.0, 0.0); 4]; nb];
        for b in 0..nb {
            let db = if p.config.fine_iid() {
                IID_DB_FINE[(iid[b] + 15).clamp(0, 30) as usize]
            } else {
                IID_DB_COARSE[(iid[b] + 7).clamp(0, 14) as usize]
            };
            let c = 10f64.powf(db / 20.0);
            let rho = ICC_RHO[icc[b].clamp(0, 7) as usize];
            let h = if p.config.icc.is_some_and(|m| m >= 3) { mix_b(c, rho) } else { mix_a(c, rho) };
            out[b] = [(h[0], 0.0), (h[1], 0.0), (h[2], 0.0), (h[3], 0.0)];
        }
        if p.ipdopd {
            let native = [10, 20, 34][usize::from(p.config.iid.unwrap_or(0) % 3)];
            let extend = |rows: &[Vec<i32>]| -> Vec<f64> {
                let mut full = vec![0i32; native];
                if let Some(v) = rows.get(e) {
                    let n = v.len().min(native);
                    full[..n].copy_from_slice(&v[..n]);
                }
                remap(&full, nb).into_iter().map(|i| f64::from(i) * FRAC_PI_4).collect()
            };
            let ipd_now = extend(ipd);
            let opd_now = extend(opd);
            for b in 0..nb {
                let smooth = |hist: &[Vec<f64>; 2], now: f64| -> f64 {
                    let mut acc = (0.0, 0.0);
                    for (weight, angle) in [(0.25, hist[0][b]), (0.5, hist[1][b]), (1.0, now)] {
                        acc = add(acc, scale(unit(angle), weight));
                    }
                    acc.1.atan2(acc.0)
                };
                let phi_opd = smooth(&self.opd_hist, opd_now[b]);
                let phi_ipd = smooth(&self.ipd_hist, ipd_now[b]);
                let r1 = unit(phi_opd);
                let r2 = unit(phi_opd - phi_ipd);
                out[b][0] = mul(out[b][0], r1);
                out[b][2] = mul(out[b][2], r1);
                out[b][1] = mul(out[b][1], r2);
                out[b][3] = mul(out[b][3], r2);
            }
            self.ipd_hist = [std::mem::take(&mut self.ipd_hist[1]), ipd_now];
            self.opd_hist = [std::mem::take(&mut self.opd_hist[1]), opd_now];
        }
        out
    }

    pub(crate) fn process(
        &mut self,
        mono: &[Vec<Complex>],
        data: &PsData,
        upper: usize,
    ) -> (Vec<Vec<Complex>>, Vec<Vec<Complex>>) {
        let parsed = parse(&data.raw, self.config).ok().flatten();
        let Some(parsed) = parsed else {
            return (mono.to_vec(), mono.to_vec());
        };
        self.config = Some(parsed.config);
        let is34 = parsed.config.is34();
        if is34 != self.layout.is34 {
            self.switch(is34);
        }
        let offset = if is34 { 27 } else { 7 };
        let first_cleared = if self.had_data { (upper + offset).min(self.layout.bands) } else { 0 };
        self.decorrelator.clear_from(first_cleared, self.layout.bands);
        self.had_data = true;
        let [s0, s1, s2, s3] = &mut self.state;
        let n_iid = parsed.config.iid.map_or(0, |m| NR_PAR[usize::from(m)]);
        let n_icc = parsed.config.icc.map_or(0, |m| NR_PAR[usize::from(m)]);
        let n_pd = NR_IPDOPD[usize::from(parsed.config.iid.unwrap_or(0))];
        let bound = if parsed.config.fine_iid() { 15 } else { 7 };
        let iid = resolve(&parsed.iid, s0, n_iid, Some((-bound, bound)));
        let icc = resolve(&parsed.icc, s1, n_icc, Some((0, 7)));
        let (ipd, opd) = if parsed.ipdopd {
            (resolve(&parsed.ipd, s2, n_pd, None), resolve(&parsed.opd, s3, n_pd, None))
        } else {
            (Vec::new(), Vec::new())
        };
        let l = layout(self.layout.is34);
        let s = self.hybrid.analyse(&l, mono);
        let d = self.decorrelator.process(&l, &s);
        let mut slots = vec![vec![[(0.0, 0.0); 4]; l.params]; SLOTS];
        if parsed.num_env == 0 {
            for slot in slots.iter_mut() {
                slot.clone_from(&self.h_prev);
            }
        } else {
            let mut from = self.h_prev.clone();
            let mut n_from: isize = -1;
            for e in 0..parsed.num_env {
                let to = self.envelope(&parsed, &iid, &icc, &ipd, &opd, e);
                let n_e = parsed.border[e];
                let (den, base) =
                    if e == 0 { (n_e.max(1) as f64, 0isize) } else { ((n_e as isize - n_from).max(1) as f64, n_from) };
                let lo = (n_from + 1).max(0) as usize;
                let hi = n_e.min(SLOTS - 1);
                for (n, slot) in slots.iter_mut().enumerate().take(hi + 1).skip(lo) {
                    let t = (n as isize - base) as f64 / den;
                    for (b, cell) in slot.iter_mut().enumerate() {
                        for c in 0..4 {
                            cell[c] = (
                                from[b][c].0 + (to[b][c].0 - from[b][c].0) * t,
                                from[b][c].1 + (to[b][c].1 - from[b][c].1) * t,
                            );
                        }
                    }
                }
                from = to;
                n_from = n_e as isize;
            }
            for slot in slots.iter_mut().skip((n_from + 1).max(0) as usize) {
                slot.clone_from(&from);
            }
            self.h_prev = from;
        }
        let mut left = vec![vec![(0.0, 0.0); l.bands]; SLOTS];
        let mut right = vec![vec![(0.0, 0.0); l.bands]; SLOTS];
        for n in 0..SLOTS {
            for k in 0..l.bands {
                let mut h = slots[n][usize::from(l.map[k])];
                if l.conjugate.contains(&k) {
                    h.iter_mut().for_each(|c| *c = conj(*c));
                }
                left[n][k] = add(mul(h[0], s[n][k]), mul(h[2], d[n][k]));
                right[n][k] = add(mul(h[1], s[n][k]), mul(h[3], d[n][k]));
            }
        }
        (synthesise(&l, &left), synthesise(&l, &right))
    }
}
