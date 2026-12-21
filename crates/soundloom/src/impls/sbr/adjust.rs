//! High band generation and adjustment: inverse filtering by covariance of each low band, chirp smoothing, copying the patched bands, per envelope gain, noise and sinusoid levels with the limiter and gain boost, gain smoothing over four slots, and noise and sinusoid insertion. Works on 38 slots, the frame and six slots that belong to the next one.

use super::bands::Bands;
use super::data::{ChannelData, FrameClass};
use super::qmf::Complex;
use super::tables::NOISE_TABLE;

pub(crate) const SLOTS: usize = 38;
const EPS: f64 = 1.192_092_9e-7;
const LIMITER_GAIN: [f64; 4] = [0.70795, 1.0, 1.41254, 1.0e10];
const SMOOTH: [f64; 5] =
    [0.333_333_333_333_33, 0.301_502_832_395_82, 0.218_169_499_062_49, 0.115_163_834_270_84, 0.031_830_500_937_51];
const BW_TABLE: [f64; 4] = [0.0, 0.6, 0.9, 0.98];

fn mul(a: Complex, b: Complex) -> Complex {
    (a.0 * b.0 - a.1 * b.1, a.0 * b.1 + a.1 * b.0)
}

fn mul_conj(a: Complex, b: Complex) -> Complex {
    (a.0 * b.0 + a.1 * b.1, a.1 * b.0 - a.0 * b.1)
}

fn add(a: Complex, b: Complex) -> Complex {
    (a.0 + b.0, a.1 + b.1)
}

fn scale(a: Complex, s: f64) -> Complex {
    (a.0 * s, a.1 * s)
}

fn inverse_filter(x: &[Complex]) -> (Complex, Complex) {
    let (mut c01, mut c02, mut c12) = ((0.0, 0.0), (0.0, 0.0), (0.0, 0.0));
    let (mut c11, mut c22) = (0.0, 0.0);
    for m in 2..40 {
        c01 = add(c01, mul_conj(x[m], x[m - 1]));
        c02 = add(c02, mul_conj(x[m], x[m - 2]));
        c12 = add(c12, mul_conj(x[m - 1], x[m - 2]));
        c11 += x[m - 1].0 * x[m - 1].0 + x[m - 1].1 * x[m - 1].1;
        c22 += x[m - 2].0 * x[m - 2].0 + x[m - 2].1 * x[m - 2].1;
    }
    let det = c11 * c22 - (c12.0 * c12.0 + c12.1 * c12.1) / (1.0 + 1.0e-6);
    let a1 = if det == 0.0 {
        (0.0, 0.0)
    } else {
        let n = add(mul(c01, c12), scale(c02, -c11));
        scale(n, 1.0 / det)
    };
    let a0 = if c11 == 0.0 {
        (0.0, 0.0)
    } else {
        let n = add(c01, mul(a1, (c12.0, -c12.1)));
        scale(n, -1.0 / c11)
    };
    let big = |a: Complex| a.0 * a.0 + a.1 * a.1 >= 16.0;
    if big(a0) || big(a1) { ((0.0, 0.0), (0.0, 0.0)) } else { (a0, a1) }
}

pub(crate) fn chirp(bw: &mut [f64], invf: &[u8]) {
    for (b, &mode) in bw.iter_mut().zip(invf) {
        let new = BW_TABLE[usize::from(mode & 3)];
        let mixed = if new < *b { 0.75 * new + 0.25 * *b } else { 0.90625 * new + 0.09375 * *b };
        *b = if mixed < 0.015625 { 0.0 } else { mixed };
    }
}

pub(crate) fn generate(
    x_low: &[Vec<Complex>],
    b: &Bands,
    bw: &[f64],
    from: usize,
    to: usize,
    out: &mut [Vec<Complex>],
) {
    let mut alpha: Vec<Option<(Complex, Complex)>> = vec![None; 32];
    for (&p, &target) in b.patch_sources.iter().zip(&b.patch_targets) {
        let a = *alpha[p].get_or_insert_with(|| inverse_filter(&x_low[p]));
        let g = (0..b.n_noise()).rev().find(|&i| b.noise[i] <= target).unwrap_or(0);
        let bw1 = bw[g];
        let bw2 = bw1 * bw1;
        let c0 = scale(a.0, bw1);
        let c1 = scale(a.1, bw2);
        for l in from..to {
            let value = add(add(x_low[p][l + 2], mul(c0, x_low[p][l + 1])), mul(c1, x_low[p][l]));
            out[l][target] = value;
        }
    }
}

pub(crate) struct Levels {
    pub env: Vec<Vec<f64>>,
    pub noise: Vec<Vec<f64>>,
}

pub(crate) struct Smoothing {
    pub gains: Vec<Vec<f64>>,
    pub noise: Vec<Vec<f64>>,
}

pub(crate) struct State {
    pub index_noise: usize,
    pub index_sine: usize,
    pub prev_sine: Vec<bool>,
    pub history: Smoothing,
    pub history_valid: bool,
}

impl State {
    pub(crate) fn new() -> Self {
        Self {
            index_noise: 0,
            index_sine: 0,
            prev_sine: vec![false; 64],
            history: Smoothing { gains: vec![vec![0.0; 64]; 4], noise: vec![vec![0.0; 64]; 4] },
            history_valid: false,
        }
    }
}

pub(crate) struct Params {
    pub l_ap: i32,
    pub reset: bool,
    pub interpol_freq: bool,
    pub smoothing: bool,
    pub limiter_gains: usize,
}

pub(crate) fn adjust(x: &mut [Vec<Complex>], b: &Bands, d: &ChannelData, levels: &Levels, p: &Params, st: &mut State) {
    let g = &d.grid;
    let kx = b.kx;
    let m_max = b.m;
    let mut gain = vec![vec![0.0f64; m_max]; g.num_env];
    let mut noise_level = vec![vec![0.0f64; m_max]; g.num_env];
    let mut sine = vec![vec![0.0f64; m_max]; g.num_env];
    let mut last_sine = vec![false; m_max];
    let mut transient = vec![false; g.num_env];
    for e in 0..g.num_env {
        transient[e] = e as i32 == g.l_a || e as i32 == p.l_ap;
        let table = b.resolution(g.freq_res[e]);
        let bands = table.len() - 1;
        let mut e_orig = vec![0.0; m_max];
        let mut s_band = vec![false; m_max];
        let mut s_mid = vec![false; m_max];
        for i in 0..bands {
            for m in table[i]..table[i + 1] {
                e_orig[m - kx] = levels.env[e][i];
            }
        }
        for (k, &flag) in d.harmonic.iter().enumerate() {
            let lo = b.high[k];
            let hi = b.high[k + 1];
            let mid = (lo + hi) >> 1;
            let active = flag && (e as i32 >= g.l_a || (st.prev_sine[mid - kx] && p.l_ap == -1));
            if active {
                s_mid[mid - kx] = true;
            }
        }
        for i in 0..bands {
            let any = (table[i]..table[i + 1]).any(|m| s_mid[m - kx]);
            for m in table[i]..table[i + 1] {
                s_band[m - kx] = any;
            }
        }
        let q_row = if g.num_noise > 1 && g.t_env[e] >= g.t_noise[1] { 1 } else { 0 };
        let mut q_orig = vec![0.0; m_max];
        for i in 0..b.n_noise() {
            for m in b.noise[i]..b.noise[i + 1] {
                q_orig[m - kx] = levels.noise[q_row][i];
            }
        }
        let t0 = 2 * g.t_env[e];
        let t1 = 2 * g.t_env[e + 1];
        let count = (t1 - t0) as f64;
        let mut e_curr = vec![0.0; m_max];
        if p.interpol_freq {
            for m in 0..m_max {
                let sum: f64 =
                    (t0..t1).map(|l| x[l][kx + m].0 * x[l][kx + m].0 + x[l][kx + m].1 * x[l][kx + m].1).sum();
                e_curr[m] = sum / count;
            }
        } else {
            for i in 0..bands {
                let width = (table[i + 1] - table[i]) as f64;
                let mut sum = 0.0;
                #[allow(clippy::needless_range_loop)]
                for m in table[i]..table[i + 1] {
                    sum += (t0..t1).map(|l| x[l][m].0 * x[l][m].0 + x[l][m].1 * x[l][m].1).sum::<f64>();
                }
                let v = sum / (count * width);
                for m in table[i]..table[i + 1] {
                    e_curr[m - kx] = v;
                }
            }
        }
        let delta = if transient[e] { 0.0 } else { 1.0 };
        let mut q_m = vec![0.0; m_max];
        let mut s_m = vec![0.0; m_max];
        let mut gn = vec![0.0; m_max];
        for m in 0..m_max {
            let temp = e_orig[m] / (1.0 + q_orig[m]);
            q_m[m] = (temp * q_orig[m]).sqrt();
            s_m[m] = if s_mid[m] { temp.sqrt() } else { 0.0 };
            gn[m] = if !s_band[m] {
                (e_orig[m] / ((1.0 + e_curr[m]) * (1.0 + q_orig[m] * delta))).sqrt()
            } else {
                (e_orig[m] * q_orig[m] / ((1.0 + e_curr[m]) * (1.0 + q_orig[m]))).sqrt()
            };
        }
        for k in 0..b.limiter.len() - 1 {
            let lo = b.limiter[k] - kx;
            let hi = b.limiter[k + 1] - kx;
            let (mut sum_o, mut sum_c) = (0.0, 0.0);
            for m in lo..hi {
                sum_o += e_orig[m];
                sum_c += e_curr[m];
            }
            let gain_max = (LIMITER_GAIN[p.limiter_gains] * ((EPS + sum_o) / (EPS + sum_c)).sqrt()).min(100_000.0);
            for m in lo..hi {
                let q_max = q_m[m] * gain_max / gn[m];
                q_m[m] = q_m[m].min(q_max);
                gn[m] = gn[m].min(gain_max);
            }
            let (mut sum_o, mut sum_n) = (0.0, 0.0);
            for m in lo..hi {
                sum_o += e_orig[m];
                sum_n += e_curr[m] * gn[m] * gn[m]
                    + s_m[m] * s_m[m]
                    + if delta > 0.0 && s_m[m] == 0.0 { q_m[m] * q_m[m] } else { 0.0 };
            }
            let boost = ((EPS + sum_o) / (EPS + sum_n)).sqrt().min(1.584_893_192);
            for m in lo..hi {
                gn[m] *= boost;
                q_m[m] *= boost;
                s_m[m] *= boost;
            }
        }
        gain[e] = gn;
        noise_level[e] = q_m;
        sine[e] = s_m;
        if e + 1 == g.num_env {
            last_sine = s_mid;
        }
    }
    let smooth_len = if p.smoothing { 4 } else { 0 };
    let first = 2 * g.t_env[0];
    let last = 2 * g.t_env[g.num_env];
    let mut gains = vec![vec![0.0; m_max]; first + smooth_len + last - first + 1];
    let mut noises = gains.clone();
    let offset = smooth_len;
    if smooth_len > 0 {
        for i in 0..4 {
            let at = first + i;
            if p.reset || !st.history_valid {
                gains[at] = gain[0].clone();
                noises[at] = noise_level[0].clone();
            } else {
                gains[at] = st.history.gains[i][..m_max].to_vec();
                noises[at] = st.history.noise[i][..m_max].to_vec();
            }
        }
    }
    for e in 0..g.num_env {
        for l in 2 * g.t_env[e]..2 * g.t_env[e + 1] {
            gains[offset + l] = gain[e].clone();
            noises[offset + l] = noise_level[e].clone();
        }
    }
    let mut index_noise = st.index_noise;
    let mut index_sine = st.index_sine;
    for e in 0..g.num_env {
        for l in 2 * g.t_env[e]..2 * g.t_env[e + 1] {
            let filtered = smooth_len > 0 && !transient[e];
            let mut gf = vec![0.0; m_max];
            let mut qf = vec![0.0; m_max];
            if filtered {
                for m in 0..m_max {
                    for j in 0..=smooth_len {
                        gf[m] += gains[offset + l - j][m] * SMOOTH[j];
                        qf[m] += noises[offset + l - j][m] * SMOOTH[j];
                    }
                }
            } else {
                gf.clone_from(&gains[offset + l]);
                qf.clone_from(&noises[offset + l]);
            }
            for m in 0..m_max {
                x[l][kx + m] = scale(x[l][kx + m], gf[m]);
            }
            let sign = if (kx & 1) == 0 { 1.0 } else { -1.0 };
            for m in 0..m_max {
                let s = sine[e][m];
                let alt = if m & 1 == 0 { sign } else { -sign };
                let mut add_sine = |re: f64, im: f64| {
                    x[l][kx + m].0 += re;
                    x[l][kx + m].1 += im;
                };
                if s != 0.0 {
                    match index_sine {
                        0 => add_sine(s, 0.0),
                        1 => add_sine(0.0, s * alt),
                        2 => add_sine(-s, 0.0),
                        _ => add_sine(0.0, -s * alt),
                    }
                } else if !transient[e] {
                    let n = NOISE_TABLE[(index_noise + m + 1) & 0x1ff];
                    x[l][kx + m].0 += qf[m] * n.0;
                    x[l][kx + m].1 += qf[m] * n.1;
                }
            }
            index_noise = (index_noise + m_max) & 0x1ff;
            index_sine = (index_sine + 1) & 3;
        }
    }
    st.index_noise = index_noise;
    st.index_sine = index_sine;
    for i in 0..4 {
        let at = (offset + last).saturating_sub(4 - i);
        st.history.gains[i][..m_max].copy_from_slice(&gains[at.min(gains.len() - 1)]);
        st.history.noise[i][..m_max].copy_from_slice(&noises[at.min(gains.len() - 1)]);
    }
    st.history_valid = true;
    st.prev_sine = vec![false; 64];
    st.prev_sine[..m_max].copy_from_slice(&last_sine);
    let _ = FrameClass::FixFix;
}
