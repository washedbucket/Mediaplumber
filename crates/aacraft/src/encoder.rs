//! AAC-LC encoder: long sine-window MDCT, a scalefactor per band following band energy with one offset found by a
//! bit budget search, the cheapest of Huffman codebooks 1 to 11 per band, per-band mid/side for channel pairs, eight
//! short windows (with start and stop windows around them) at detected transients, wrapped in ADTS headers
//! (ISO/IEC 14496-3 subpart 4). Optional long term prediction (AAC-LTP) driven by the encoder's own replay of the decoder.

use crate::tables::{
    HCOD_SF, HCOD1, HCOD2, HCOD3, HCOD4, HCOD5, HCOD6, HCOD7, HCOD8, HCOD9, HCOD10, HCOD11, SWB_LONG, SWB_LONG_960,
    SWB_SHORT, SWB_SHORT_120,
};
use crate::{Error, Result};
use std::f64::consts::PI;

/// Samples per channel in one AAC frame.
pub const FRAME_LEN: usize = 1024;
const ADTS_HEADER_BYTES: usize = 7;
const MAX_QUANT: i32 = 8191;
const SAMPLE_RATES: [u32; 12] = [96000, 88200, 64000, 48000, 44100, 32000, 24000, 22050, 16000, 12000, 11025, 8000];

/// Configuration for [`StreamEncoder`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct EncoderConfig {
    /// Sample rate in Hz; one of the ADTS rates 8000 to 96000.
    pub sample_rate: u32,
    /// Channel count: 1 to 6 or 8, interleaved in WAVE order (5.1 = L R C LFE Ls Rs).
    pub channels: u8,
    /// Target bitrate in bits per second; each frame fits its share.
    pub bitrate: u32,
}

#[derive(Clone, Copy)]
enum Element {
    Sce(usize),
    Cpe(usize, usize),
    Lfe(usize),
}

/// Bitstream elements of a default channel configuration, indexing element-order channels.
fn element_plan(config: u8) -> Vec<Element> {
    use Element::*;
    match config {
        1 => vec![Sce(0)],
        2 => vec![Cpe(0, 1)],
        3 => vec![Sce(0), Cpe(1, 2)],
        4 => vec![Sce(0), Cpe(1, 2), Sce(3)],
        5 => vec![Sce(0), Cpe(1, 2), Cpe(3, 4)],
        6 => vec![Sce(0), Cpe(1, 2), Cpe(3, 4), Lfe(5)],
        _ => vec![Sce(0), Cpe(1, 2), Cpe(3, 4), Cpe(5, 6), Lfe(7)],
    }
}

/// The WAVE-order input channel feeding each element-order slot (the centre goes first in AAC).
fn element_sources(channels: u8) -> Vec<usize> {
    match channels {
        1 => vec![0],
        2 => vec![0, 1],
        3 => vec![2, 0, 1],
        4 => vec![2, 0, 1, 3],
        5 => vec![2, 0, 1, 3, 4],
        6 => vec![2, 0, 1, 4, 5, 3],
        _ => vec![2, 0, 1, 6, 7, 4, 5, 3],
    }
}

struct BitWriter {
    bytes: Vec<u8>,
    bits: usize,
}

impl BitWriter {
    fn new() -> Self {
        BitWriter { bytes: Vec::new(), bits: 0 }
    }

    fn put(&mut self, value: u32, n: u32) {
        for i in (0..n).rev() {
            if self.bits.is_multiple_of(8) {
                self.bytes.push(0);
            }
            if (value >> i) & 1 == 1 {
                *self.bytes.last_mut().expect("pushed above") |= 0x80 >> (self.bits % 8);
            }
            self.bits += 1;
        }
    }
}

/// In-place complex FFT of any length: radix-2 for powers of two, Bluestein's chirp-z transform (three radix-2 FFTs)
/// otherwise, which the 480- and 60-point transforms of 960-line frames need.
fn fft(re: &mut [f64], im: &mut [f64]) {
    let n = re.len();
    if n.is_power_of_two() {
        return fft2(re, im);
    }
    let m = (2 * n - 1).next_power_of_two();
    // w[k] = exp(-iπk²/n); k² is reduced mod 2n to keep the angle exact
    let w: Vec<(f64, f64)> = (0..n)
        .map(|k| {
            let a = -PI * ((k * k) % (2 * n)) as f64 / n as f64;
            (a.cos(), a.sin())
        })
        .collect();
    let (mut ar, mut ai) = (vec![0.0; m], vec![0.0; m]);
    let (mut br, mut bi) = (vec![0.0; m], vec![0.0; m]);
    for k in 0..n {
        ar[k] = re[k] * w[k].0 - im[k] * w[k].1;
        ai[k] = re[k] * w[k].1 + im[k] * w[k].0;
        br[k] = w[k].0;
        bi[k] = -w[k].1;
        if k > 0 {
            br[m - k] = w[k].0;
            bi[m - k] = -w[k].1;
        }
    }
    fft2(&mut ar, &mut ai);
    fft2(&mut br, &mut bi);
    for k in 0..m {
        let (r, i) = (ar[k] * br[k] - ai[k] * bi[k], ar[k] * bi[k] + ai[k] * br[k]);
        ar[k] = r;
        // conjugate for the inverse transform
        ai[k] = -i;
    }
    fft2(&mut ar, &mut ai);
    for k in 0..n {
        let (cr, ci) = (ar[k] / m as f64, -ai[k] / m as f64);
        re[k] = cr * w[k].0 - ci * w[k].1;
        im[k] = cr * w[k].1 + ci * w[k].0;
    }
}

/// In-place radix-2 complex FFT.
fn fft2(re: &mut [f64], im: &mut [f64]) {
    let n = re.len();
    let mut j = 0;
    for i in 1..n {
        let mut bit = n >> 1;
        while j & bit != 0 {
            j ^= bit;
            bit >>= 1;
        }
        j |= bit;
        if i < j {
            re.swap(i, j);
            im.swap(i, j);
        }
    }
    TWIDDLES.with_borrow_mut(|table| {
        let mut len = 2;
        while len <= n {
            // The factors of one stage depend only on its length: they sit after those of all shorter stages.
            let first = len / 2 - 1;
            if table.len() == first {
                let ang = -2.0 * PI / len as f64;
                table.extend((0..len / 2).map(|k| ((ang * k as f64).cos(), (ang * k as f64).sin())));
            }
            let stage = &table[first..first + len / 2];
            for start in (0..n).step_by(len) {
                for (k, &(wr, wi)) in stage.iter().enumerate() {
                    let (a, b) = (start + k, start + k + len / 2);
                    let vr = re[b] * wr - im[b] * wi;
                    let vi = re[b] * wi + im[b] * wr;
                    re[b] = re[a] - vr;
                    im[b] = im[a] - vi;
                    re[a] += vr;
                    im[a] += vi;
                }
            }
            len <<= 1;
        }
    });
}

/// A transform size's rotations before and after the FFT.
type Rotations = std::rc::Rc<[Vec<(f64, f64)>; 2]>;

thread_local! {
    static TWIDDLES: std::cell::RefCell<Vec<(f64, f64)>> = const { std::cell::RefCell::new(Vec::new()) };
    static ROTATIONS: std::cell::RefCell<Vec<(usize, Rotations)>> = const { std::cell::RefCell::new(Vec::new()) };
}

fn rotations(m: usize) -> Rotations {
    ROTATIONS.with_borrow_mut(|cache| {
        if let Some((_, found)) = cache.iter().find(|(size, _)| *size == m) {
            return found.clone();
        }
        let turn = |angle: f64| (angle.cos(), angle.sin());
        let before = (0..m / 2).map(|j| turn(-PI * j as f64 / m as f64)).collect();
        let after = (0..m / 2).map(|p| turn(-PI * (p as f64 + 0.25) / m as f64)).collect();
        let made = std::rc::Rc::new([before, after]);
        cache.push((m, made.clone()));
        made
    })
}

/// Forward MDCT of `2m` windowed samples into `m` coefficients (m = 1024 long, 128 short):
/// `X[k] = 2·Σ x[n]·cos(2π/N·(n + n0)·(k + ½))`, `N = 2m`, `n0 = (N/2 + 1)/2`, the scaling whose overlap-add against
/// the decoder's IMDCT is unity. The input is folded to a DCT-IV of length m, computed with an m/2-point FFT.
fn mdct(x: &[f64], m: usize) -> Vec<f64> {
    let h = m / 2;
    let u: Vec<f64> =
        (0..m).map(|i| if i < h { -x[3 * h - 1 - i] - x[3 * h + i] } else { x[i - h] - x[3 * h - 1 - i] }).collect();
    dct4(&u)
}

/// Inverse MDCT of `m` coefficients into `2m` unwindowed samples, `(1/m)·Σ X[k]·cos(π/m·(n + n0)(k + ½))`: the
/// decoder's IMDCT, so windowing and overlap-adding its output reproduces what a decoder will play. A DCT-IV
/// followed by the unfolding the forward fold inverts.
fn imdct(x: &[f64]) -> Vec<f64> {
    let m = x.len();
    let e = dct4(x);
    (0..2 * m)
        .map(|n| {
            // the DCT-IV output extended by its symmetries: odd about 2m - ½ and antiperiodic with period 2m
            let j = n + m / 2;
            let v = if j < m {
                e[j]
            } else if j < 2 * m {
                -e[2 * m - 1 - j]
            } else {
                -e[j - 2 * m]
            };
            v / (2.0 * m as f64)
        })
        .collect()
}

/// `2·Σ u[n]·cos(π/m·(n + ½)(k + ½))` for `m = u.len()`, through an m/2-point FFT.
fn dct4(u: &[f64]) -> Vec<f64> {
    let m = u.len();
    let h = m / 2;
    let mut re = vec![0.0; h];
    let mut im = vec![0.0; h];
    let [before, after] = &*rotations(m);
    for (j, &(cos, sin)) in before.iter().enumerate() {
        let (a, b) = (u[2 * j], u[m - 1 - 2 * j]);
        re[j] = a * cos - b * sin;
        im[j] = a * sin + b * cos;
    }
    fft(&mut re, &mut im);
    let mut out = vec![0.0; m];
    for (p, &(cos, sin)) in after.iter().enumerate() {
        let yr = re[p] * cos - im[p] * sin;
        let yi = re[p] * sin + im[p] * cos;
        out[2 * p] = 2.0 * yr;
        out[m - 1 - 2 * p] = -2.0 * yi;
    }
    out
}

/// Window sequences of ISO/IEC 14496-3 table 4.11.
const LONG: u8 = 0;
const START: u8 = 1;
const SHORT: u8 = 2;
const STOP: u8 = 3;

/// The `2n`-sample window of a long, start or stop sequence (sine shape), the same shapes the decoder undoes, for
/// frames of `n` lines (1024, or 960 with short windows of 120).
fn long_window(seq: u8, n: usize) -> Vec<f64> {
    let s = n / 8;
    let edge = (n - s) / 2;
    let long = |i: usize| (PI / (2 * n) as f64 * (i as f64 + 0.5)).sin();
    let short = |i: usize| (PI / (2 * s) as f64 * (i as f64 + 0.5)).sin();
    (0..2 * n)
        .map(|i| match seq {
            START if i >= n && i < n + edge => 1.0,
            START if i >= n + edge && i < n + edge + s => short(i - (n + edge) + s),
            START if i >= n + edge + s => 0.0,
            STOP if i < edge => 0.0,
            STOP if i >= edge && i < edge + s => short(i - edge),
            STOP if i >= edge + s && i < n => 1.0,
            _ => long(i),
        })
        .collect()
}

/// Short-window spectra of the eight `n/4`-sample windows that sit in the middle of a `2n`-sample frame.
fn short_spectra(x: &[f64], n: usize) -> Vec<Vec<f64>> {
    let s = n / 8;
    let edge = (n - s) / 2;
    (0..8)
        .map(|w| {
            let seg: Vec<f64> =
                (0..2 * s).map(|i| x[edge + s * w + i] * (PI / (2 * s) as f64 * (i as f64 + 0.5)).sin()).collect();
            mdct(&seg, s)
        })
        .collect()
}

/// Whether a 2048-sample window holds an attack in the part short blocks would cover: the energy of the first
/// difference jumps well above what came before. Current limit: a fixed ratio and a floor on the energy, no pre-echo
/// estimate; upgrade if quiet attacks should switch too.
fn transient(x: &[f64], n: usize) -> bool {
    let sl = n / 8;
    let e: Vec<f64> = (0..10)
        .map(|b| {
            let s = (n - sl) / 2 - sl + sl * b;
            (s..s + sl).map(|i| (x[i] - x[i - 1]).powi(2)).sum()
        })
        .collect();
    (1..10).any(|b| e[b] > 10.0 * e[..b].iter().sum::<f64>() / b as f64 && e[b] > 2.0e6)
}

fn quantize(x: f64, sf: i32) -> i32 {
    let gain = (0.25 * f64::from(sf - 100)).exp2();
    let scaled = x.abs() / gain;
    // x^(3/4) by two square roots, much faster than `powf`; the cast floors a value that is never negative.
    let mag = ((scaled * scaled.sqrt()).sqrt() + 0.4054).min(MAX_QUANT as f64) as i32;
    if x < 0.0 { -mag } else { mag }
}

/// How far a band's step follows its energy: 0 is a flat noise floor, 1 is a constant signal-to-noise ratio.
const BETA: f64 = 0.6;

/// Largest magnitude each spectrum codebook (index 1 to 11) can carry; 11 escapes beyond 16.
const BOOK_MAX: [u32; 12] = [0, 1, 1, 2, 2, 4, 4, 7, 7, 12, 12, u32::MAX];

fn table(cb: u8) -> &'static [(u8, u16)] {
    match cb {
        1 => &HCOD1,
        2 => &HCOD2,
        3 => &HCOD3,
        4 => &HCOD4,
        5 => &HCOD5,
        6 => &HCOD6,
        7 => &HCOD7,
        8 => &HCOD8,
        9 => &HCOD9,
        10 => &HCOD10,
        _ => &HCOD11,
    }
}

/// Codebook index of one quad (books 1 to 4) or pair (5 to 11), the inverse of the decoder's unpacking.
fn tuple_index(cb: u8, v: &[i32]) -> usize {
    let a = |i: usize| v[i].unsigned_abs() as usize;
    match cb {
        1 | 2 => v.iter().fold(0, |acc, &x| acc * 3 + (x + 1) as usize),
        3 | 4 => (0..4).fold(0, |acc, i| acc * 3 + a(i)),
        5 | 6 => ((v[0] + 4) * 9 + v[1] + 4) as usize,
        7 | 8 => a(0) * 8 + a(1),
        9 | 10 => a(0) * 13 + a(1),
        _ => a(0).min(16) * 17 + a(1).min(16),
    }
}

fn unsigned_book(cb: u8) -> bool {
    matches!(cb, 3 | 4 | 7..=11)
}

/// Bits of one tuple including sign bits and escape sequences.
fn tuple_bits(cb: u8, v: &[i32]) -> u32 {
    let mut bits = table(cb)[tuple_index(cb, v)].0 as u32;
    if unsigned_book(cb) {
        bits += v.iter().filter(|&&x| x != 0).count() as u32;
    }
    if cb == 11 {
        bits += v.iter().map(|x| esc_bits(x.unsigned_abs())).sum::<u32>();
    }
    bits
}

fn write_tuple(w: &mut BitWriter, cb: u8, v: &[i32]) {
    let (len, code) = table(cb)[tuple_index(cb, v)];
    w.put(code as u32, len as u32);
    if unsigned_book(cb) {
        for &x in v.iter().filter(|&&x| x != 0) {
            w.put((x < 0) as u32, 1);
        }
    }
    if cb == 11 {
        for x in v {
            write_esc(w, x.unsigned_abs());
        }
    }
}

/// The cheapest codebook able to carry `q` (a whole number of quads), with its bit cost; (0, 0) for an all-zero band.
fn best_book(q: &[i32]) -> (u8, u32) {
    let peak = q.iter().map(|v| v.unsigned_abs()).max().unwrap_or(0);
    if peak == 0 {
        return (0, 0);
    }
    (1..=11u8)
        .filter(|&cb| peak <= BOOK_MAX[cb as usize])
        .map(|cb| (cb, q.chunks(if cb <= 4 { 4 } else { 2 }).map(|c| tuple_bits(cb, c)).sum::<u32>()))
        .min_by_key(|&(_, b)| b)
        .expect("book 11 takes any peak")
}

fn esc_bits(v: u32) -> u32 {
    if v < 16 {
        return 0;
    }
    let n = 31 - v.leading_zeros();
    (n - 3) + n
}

fn write_esc(w: &mut BitWriter, v: u32) {
    if v < 16 {
        return;
    }
    let n = 31 - v.leading_zeros();
    w.put((1 << (n - 4 + 1)) - 2, n - 3);
    w.put(v - (1 << n), n);
}

/// Single-tap long term prediction gains (ISO/IEC 14496-3 table 4.98): the eight values `ltp_coef` indexes.
const LTP_COEF: [f64; 8] = [0.570829, 0.696616, 0.813004, 0.911304, 0.984900, 1.067894, 1.194601, 1.369533];
/// Most scalefactor bands `ltp_long_used` can flag.
const LTP_MAX_SFB: usize = 40;

/// One channel's `ltp_data()`: where in the decoded past the prediction comes from, its gain, and the bands that are
/// coded as a difference against it.
#[derive(Clone, Debug)]
struct LtpData {
    lag: usize,
    coef: usize,
    used: Vec<bool>,
}

/// `ltp` is `Some(slots)` for an LTP stream: one slot per channel sharing this `ics_info` (two in a common window).
fn write_info(w: &mut BitWriter, seq: u8, max_sfb: usize, grouping: u32, ltp: Option<&[Option<&LtpData>]>) {
    // ics_info: reserved, window sequence, sine window, then max_sfb and either the window grouping or the
    // prediction data (a flag, then per channel its own flag and `ltp_data()`).
    w.put(0, 1);
    w.put(seq as u32, 2);
    w.put(0, 1);
    if seq == 2 {
        w.put(max_sfb as u32, 4);
        w.put(grouping, 7);
        return;
    }
    w.put(max_sfb as u32, 6);
    match ltp {
        Some(slots) if slots.iter().any(Option::is_some) => {
            w.put(1, 1);
            for slot in slots {
                let Some(d) = slot else {
                    w.put(0, 1);
                    continue;
                };
                w.put(1, 1);
                w.put(d.lag as u32, 11);
                w.put(d.coef as u32, 3);
                for b in 0..max_sfb.min(LTP_MAX_SFB) {
                    w.put(u32::from(d.used.get(b).copied().unwrap_or(false)), 1);
                }
            }
        }
        _ => w.put(0, 1),
    }
}

/// Masking threshold of every band as an rms per line, from the window's own spectrum: each band's energy spread
/// over the Bark scale (Schroeder's spreading function), lowered by an offset between 5.5 dB (noise-like band) and
/// 14.5 dB plus the Bark number (tonal band, judged by the band's peak against its mean), and never below the
/// threshold in quiet (Terhardt's formula). Current limit: the absolute level is tied to the 16-bit sample scale by a
/// guess (0 dB SPL is an rms of 1 in coefficient units), tonality comes from a crest factor, and temporal masking is
/// left out; calibrate the level and add a real tonality measure after listening tests.
fn psy_thresholds(spec: &[f64], offsets: &[u16], sample_rate: u32) -> Vec<f64> {
    let m = spec.len() as f64;
    let bands = offsets.len() - 1;
    let hz = |line: f64| (line + 0.5) * f64::from(sample_rate) / 2.0 / m;
    let bark = |f: f64| 13.0 * (0.00076 * f).atan() + 3.5 * (f / 7500.0).powi(2).atan();
    let (mut z, mut power, mut crest) = (vec![0.0; bands], vec![0.0; bands], vec![1.0; bands]);
    for b in 0..bands {
        let lines = &spec[offsets[b] as usize..offsets[b + 1] as usize];
        power[b] = lines.iter().map(|x| x * x).sum::<f64>() / lines.len() as f64;
        let peak = lines.iter().fold(0f64, |a, x| a.max(x.abs()));
        if power[b] > 0.0 {
            crest[b] = peak * peak / power[b];
        }
        z[b] = bark(hz(f64::from(offsets[b] + offsets[b + 1]) / 2.0));
    }
    (0..bands)
        .map(|i| {
            let spread: f64 = (0..bands)
                .map(|j| {
                    let dz = z[i] - z[j] + 0.474;
                    power[j] * 10f64.powf((15.81 + 7.5 * dz - 17.5 * (1.0 + dz * dz).sqrt()) / 10.0)
                })
                .sum();
            let tonal = ((10.0 * crest[i].log10() - 3.0) / 9.0).clamp(0.0, 1.0);
            let masked = spread * 10f64.powf(-(tonal * (14.5 + z[i]) + (1.0 - tonal) * 5.5) / 10.0);
            let khz = hz(f64::from(offsets[i] + offsets[i + 1]) / 2.0) / 1000.0;
            let quiet_db = 3.64 * khz.powf(-0.8) - 6.5 * (-0.6 * (khz - 3.3).powi(2)).exp() + 1e-3 * khz.powi(4);
            masked.sqrt().max(10f64.powf(quiet_db.min(60.0) / 20.0))
        })
        .collect()
}

/// Finds the lag and gain with which the decoded past best predicts the window about to be coded, and returns them
/// with the prediction's spectrum. `past[i]` is the decoded signal at window position `i - 2048`: 2048 finished
/// samples, then the 1024 aliased samples of the last frame's second half. A coarse search over every fourth lag on
/// a decimated copy, then the eight neighbours at full rate. Current limit: correlation over the whole window with no
/// per-band choice of lag; upgrade if polyphonic material predicts badly.
fn ltp_search(x: &[f64], past: &[f64], win: &[f64], fl: usize) -> Option<(usize, usize, Vec<f64>)> {
    let t: Vec<f64> = x.iter().zip(win).map(|(a, b)| a * b).collect();
    let dec = |v: &[f64]| -> Vec<f64> { v.chunks(4).map(|c| c.iter().sum::<f64>() / 4.0).collect() };
    let (t4, p4, w4) = (dec(&t), dec(past), dec(win));
    let mut coarse = (0.0, 0usize);
    for l in 0..fl / 2 {
        let (mut num, mut den) = (0.0, 1e-9);
        // predicted position n reads past index fl/2 + n - l (decimated), which ends at 3fl/4
        for n in 0..(fl / 4 + l).min(fl / 2) {
            let p = p4[fl / 2 + n - l] * w4[n];
            num += t4[n] * p;
            den += p * p;
        }
        if num > 0.0 && num * num / den > coarse.0 {
            coarse = (num * num / den, l);
        }
    }
    if coarse.0 <= 0.0 {
        return None;
    }
    let corr = |lag: usize| -> (usize, f64, f64) {
        let (mut num, mut den) = (0.0, 1e-9);
        for n in 0..2 * fl {
            let i = 2 * fl + n - lag;
            if i >= past.len() {
                break;
            }
            let p = past[i] * win[n];
            num += t[n] * p;
            den += p * p;
        }
        (lag, num, den)
    };
    let (lo, hi) = ((4 * coarse.1).saturating_sub(4), (4 * coarse.1 + 4).min(2 * fl - 1));
    let (lag, num, den) =
        (lo..=hi).map(corr).filter(|c| c.1 > 0.0).max_by(|a, b| (a.1 * a.1 / a.2).total_cmp(&(b.1 * b.1 / b.2)))?;
    let gain = num / den;
    let coef = (0..8).min_by(|&a, &b| (LTP_COEF[a] - gain).abs().total_cmp(&(LTP_COEF[b] - gain).abs()))?;
    let z: Vec<f64> =
        (0..2 * fl).map(|n| past.get(2 * fl + n - lag).map_or(0.0, |p| LTP_COEF[coef] * p * win[n])).collect();
    Some((lag, coef, mdct(&z, fl)))
}

/// Highest scalefactor band TNS may reach, per sampling rate index (the same limits the decoder applies).
const TNS_MAX_BANDS_LONG: [usize; 12] = [31, 31, 34, 40, 42, 51, 46, 46, 42, 42, 42, 39];
/// TNS order and prediction gain it must reach to be worth its side information.
const TNS_ORDER: usize = 12;
const TNS_MIN_GAIN: f64 = 1.4;

/// One TNS filter over the top of a long spectrum: 4-bit quantized reflection coefficients, filtered upwards.
#[derive(Clone)]
struct Tns {
    /// Scalefactor bands covered, counted from the top.
    length: usize,
    idx: Vec<i32>,
}

impl Tns {
    fn bits(&self) -> u32 {
        // n_filt (2), coef_res (1), length (6), order (5), direction (1), coef_compress (1), the coefficients
        2 + 1 + 6 + 5 + 1 + 1 + 4 * self.idx.len() as u32
    }

    /// First and last line (exclusive) the decoder filters: the filter's bands from the top, cut off at the highest
    /// band TNS may reach and at the channel's `max_sfb` (pass `usize::MAX` for the span before `max_sfb` is known).
    fn span(&self, fs_index: usize, offsets: &[u16], max_sfb: usize) -> (usize, usize) {
        let num = offsets.len() - 1;
        let cap = TNS_MAX_BANDS_LONG[fs_index].min(max_sfb);
        ((offsets[(num - self.length).min(cap)]) as usize, offsets[num.min(cap)] as usize)
    }

    fn poly(&self) -> Vec<f64> {
        tns_poly(&self.idx.iter().map(|&i| tns_coef(i)).collect::<Vec<_>>())
    }

    /// The all-zero filter (what the encoder runs over a spectrum), in place over `x`, the lines of [`Tns::span`].
    fn analysis(&self, x: &mut [f64]) {
        let (poly, src) = (self.poly(), x.to_vec());
        for i in 0..src.len() {
            x[i] = src[i] + (0..self.idx.len().min(i)).map(|j| poly[j + 1] * src[i - 1 - j]).sum::<f64>();
        }
    }

    /// The all-pole filter the decoder runs, undoing [`Tns::analysis`], in place over `x`.
    fn synthesis(&self, x: &mut [f64]) {
        let poly = self.poly();
        for i in 0..x.len() {
            let back: f64 = (0..self.idx.len().min(i)).map(|j| poly[j + 1] * x[i - 1 - j]).sum();
            x[i] -= back;
        }
    }

    fn write(&self, w: &mut BitWriter) {
        w.put(1, 2);
        w.put(1, 1);
        w.put(self.length as u32, 6);
        w.put(self.idx.len() as u32, 5);
        w.put(0, 1);
        w.put(0, 1);
        for &i in &self.idx {
            w.put(i as u32 & 0xf, 4);
        }
    }
}

/// The reflection coefficient a 4-bit index stands for (the decoder's inverse quantizer).
fn tns_coef(idx: i32) -> f64 {
    let iq = (8.0 + if idx >= 0 { -0.5 } else { 0.5 }) / (PI / 2.0);
    (f64::from(idx) / iq).sin()
}

/// Step-up from reflection coefficients to the prediction polynomial `1 + a1 z^-1 + ...`.
fn tns_poly(k: &[f64]) -> Vec<f64> {
    let mut a = vec![1.0];
    for m in 0..k.len() {
        let mut next = a.clone();
        next.push(0.0);
        for i in 1..=m {
            next[i] = a[i] + k[m] * a[m + 1 - i];
        }
        next[m + 1] = k[m];
        a = next;
    }
    a
}

/// Fits a TNS filter to the upper part of a long spectrum and, when it predicts well enough, replaces that part by
/// the prediction residual. The filter the decoder will rebuild (from the quantized coefficients) is the one applied.
fn tns_encode(spec: &mut [f64], fs_index: usize, offsets: &[u16], sample_rate: u32) -> Option<Tns> {
    let two_n = 2 * spec.len() as u64;
    let num_swb = offsets.len() - 1;
    let end_band = num_swb.min(TNS_MAX_BANDS_LONG[fs_index]);
    // Current limit: TNS starts near 1.5 kHz for every signal; upgrade to a per-frame search if tonal low bands suffer.
    let first_line = (1500u64 * two_n / u64::from(sample_rate)) as u16;
    let start_band = (0..end_band).find(|&b| offsets[b] >= first_line)?;
    let (start, end) = (offsets[start_band] as usize, offsets[end_band] as usize);
    let order = TNS_ORDER.min(end - start - 1);
    let r: Vec<f64> = (0..=order).map(|l| (start..end - l).map(|i| spec[i] * spec[i + l]).sum()).collect();
    if r[0] < 1.0 {
        return None;
    }
    let (mut a, mut err) = (vec![1.0], r[0]);
    let mut k = Vec::new();
    for m in 1..=order {
        let acc = r[m] + (1..m).map(|i| a[i] * r[m - i]).sum::<f64>();
        let km = (-acc / err).clamp(-0.999, 0.999);
        let mut next = a.clone();
        next.push(km);
        for i in 1..m {
            next[i] = a[i] + km * a[m - i];
        }
        a = next;
        err *= 1.0 - km * km;
        k.push(km);
    }
    if r[0] / err < TNS_MIN_GAIN {
        return None;
    }
    let mut idx: Vec<i32> = k
        .iter()
        .map(|&km| {
            (km.asin() * (8.0 + if km >= 0.0 { -0.5 } else { 0.5 }) / (PI / 2.0)).round().clamp(-8.0, 7.0) as i32
        })
        .collect();
    while idx.last() == Some(&0) {
        idx.pop();
    }
    if idx.is_empty() {
        return None;
    }
    let tns = Tns { length: num_swb - start_band, idx };
    tns.analysis(&mut spec[start..end]);
    Some(tns)
}

/// Bits of one band's tuples under a given book.
fn band_bits(cb: u8, q: &[i32]) -> u32 {
    q.chunks(if cb <= 4 { 4 } else { 2 }).map(|c| tuple_bits(cb, c)).sum()
}

/// Joins neighbouring coded sections under one book wherever that costs fewer bits than two section headers (a
/// larger book carries everything a smaller one does). Zero-book bands stay out: joining them would need scalefactors.
fn merge_sections(books: &mut [u8], slice: &dyn Fn(usize, usize) -> Vec<i32>, short: bool) {
    let (esc, sect_bits) = if short { (7usize, 3u32) } else { (31, 5) };
    let head = |len: usize| 4 + sect_bits * (len / esc + 1) as u32;
    // sections as (first band, band count, book)
    let mut secs: Vec<(usize, usize, u8)> = Vec::new();
    for (b, &cb) in books.iter().enumerate() {
        match secs.last_mut() {
            Some((f, n, c)) if *c == cb && *f + *n == b => *n += 1,
            _ => secs.push((b, 1, cb)),
        }
    }
    let span = |s: &(usize, usize, u8)| slice(s.0, s.0 + s.1);
    loop {
        let mut best: Option<(usize, i64, u8)> = None;
        for i in 0..secs.len().saturating_sub(1) {
            let (a, b) = (&secs[i], &secs[i + 1]);
            if a.2 == 0 || b.2 == 0 {
                continue;
            }
            let (cb, bits) = best_book(&slice(a.0, b.0 + b.1));
            let apart = band_bits(a.2, &span(a)) + band_bits(b.2, &span(b)) + head(a.1) + head(b.1);
            let gain = i64::from(apart) - i64::from(bits + head(a.1 + b.1));
            if gain > 0 && best.is_none_or(|(_, g, _)| gain > g) {
                best = Some((i, gain, cb));
            }
        }
        let Some((i, _, cb)) = best else { break };
        secs[i] = (secs[i].0, secs[i].1 + secs[i + 1].1, cb);
        secs.remove(i + 1);
    }
    for (f, n, cb) in secs {
        books[f..f + n].fill(cb);
    }
}

/// Splits the eight short windows into runs of neighbours whose band energies stay within about 4.5 dB of the run's
/// first window (in every given channel), so a run can share scalefactors and sections.
fn group_windows(rms: &[&Vec<Vec<f64>>]) -> Vec<Vec<usize>> {
    let mut out: Vec<Vec<usize>> = vec![vec![0]];
    for w in 1..rms[0].len() {
        let first = out.last().expect("one group exists")[0];
        let close =
            rms.iter().all(|r| r[w].iter().zip(&r[first]).all(|(a, b)| ((a + 1.0) / (b + 1.0)).log2().abs() < 0.75));
        match out.last_mut() {
            Some(g) if close => g.push(w),
            _ => out.push(vec![w]),
        }
    }
    out
}

/// One channel's quantized spectrum: one long window, or eight short ones (each its own group).
struct Ics {
    seq: u8,
    global_gain: i32,
    max_sfb: usize,
    /// Codebook per band per window, 0 for an all-zero band.
    books: Vec<Vec<u8>>,
    /// Scalefactor per band per window (meaningful where the band is coded).
    sf: Vec<Vec<i32>>,
    q: Vec<Vec<i32>>,
    spec_bits: u32,
    tns: Option<Tns>,
    /// Long term prediction data of this channel, when the stream is an LTP one and the window predicts well.
    ltp: Option<LtpData>,
    /// Windows sharing scalefactors and sections; `books` and `sf` hold one row per group, `q` one per window.
    groups: Vec<Vec<usize>>,
}

impl Ics {
    /// Quantizes each band of each window with a step following its `rms` (see [`BETA`]; the caller may pass a value
    /// derived from a masking threshold instead) shifted by `off`, and
    /// picks codebooks. The scalefactor chain runs over the windows in order.
    fn build(seq: u8, spec: &[Vec<f64>], rms: &[Vec<f64>], off: i32, offsets: &[u16], groups: &[Vec<usize>]) -> Ics {
        let bands = offsets.len() - 1;
        let (mut books, mut sf) = (Vec::new(), Vec::new());
        let mut q = vec![vec![0; spec[0].len()]; spec.len()];
        let (mut prev, mut first, mut spec_bits) = (None::<i32>, None::<i32>, 0);
        for g in groups {
            let (mut bw, mut sw) = (vec![0u8; bands], vec![0i32; bands]);
            for b in 0..bands {
                let (lo, hi) = (offsets[b] as usize, offsets[b + 1] as usize);
                // A group shares one step per band, following the group's mean energy.
                let grms = (g.iter().map(|&w| rms[w][b].powi(2)).sum::<f64>() / g.len() as f64).sqrt();
                let quant = |s: i32| {
                    g.iter()
                        .map(|&w| spec[w][lo..hi].iter().map(|&x| quantize(x, s)).collect::<Vec<_>>())
                        .collect::<Vec<_>>()
                };
                let mut s = (off + (4.0 * BETA * (grms + 1.0).log2()).round() as i32).clamp(0, 255);
                let mut qb = quant(s);
                if let Some(p) = prev {
                    // A scalefactor delta only reaches 60 either way.
                    let c = s.clamp(p - 60, p + 60);
                    if c != s {
                        s = c;
                        qb = quant(s);
                    }
                }
                let (cb, _) = best_book(&qb.concat());
                if cb != 0 {
                    prev = Some(s);
                    first.get_or_insert(s);
                    sw[b] = s;
                }
                bw[b] = cb;
                for (k, &w) in g.iter().enumerate() {
                    q[w][lo..hi].copy_from_slice(&qb[k]);
                }
            }
            let slice = |a: usize, z: usize| {
                g.iter()
                    .flat_map(|&w| q[w][offsets[a] as usize..offsets[z] as usize].iter().copied())
                    .collect::<Vec<i32>>()
            };
            merge_sections(&mut bw, &slice, seq == SHORT);
            spec_bits += (0..bands).filter(|&b| bw[b] != 0).map(|b| band_bits(bw[b], &slice(b, b + 1))).sum::<u32>();
            books.push(bw);
            sf.push(sw);
        }
        let max_sfb = books.iter().filter_map(|bw| bw.iter().rposition(|&b| b != 0).map(|b| b + 1)).max().unwrap_or(0);
        Ics {
            seq,
            global_gain: first.unwrap_or(0),
            max_sfb,
            books,
            sf,
            q,
            spec_bits,
            tns: None,
            ltp: None,
            groups: groups.to_vec(),
        }
    }

    /// The 7-bit `scale_factor_grouping` field: bit `i` (from the top) joins window `i + 1` to the group of window `i`.
    fn grouping(&self) -> u32 {
        let mut bits = 0;
        for g in &self.groups {
            for w in g.iter().skip(1) {
                bits |= 1 << (7 - w);
            }
        }
        bits
    }

    /// Marks long-window bands as intensity-coded (`(in_phase, position)` per band): no spectrum, the position takes
    /// the scalefactor's place.
    fn set_intensity(&mut self, bands: &[Option<(bool, i32)>]) {
        for (b, i) in bands.iter().enumerate() {
            if let Some((in_phase, pos)) = *i {
                self.books[0][b] = if in_phase { 15 } else { 14 };
                self.sf[0][b] = pos;
            }
        }
        self.max_sfb = self.books[0].iter().rposition(|&b| b != 0).map_or(0, |b| b + 1);
    }

    /// `(bit length, code)` of every scalefactor-chain symbol in stream order. Three chains run side by side: normal
    /// scalefactors from `global_gain`, intensity positions from 0, and noise energies from `global_gain - 90` whose
    /// first value is sent as 9 raw bits.
    fn sf_symbols(&self) -> Vec<(u32, u32)> {
        let (mut prev, mut is_prev, mut noise, mut first_noise) = (self.global_gain, 0, self.global_gain - 90, true);
        let mut out = Vec::new();
        for win in 0..self.books.len() {
            for b in 0..self.max_sfb {
                let (cb, v) = (self.books[win][b], self.sf[win][b]);
                let chain = match cb {
                    0 => continue,
                    13 if first_noise => {
                        first_noise = false;
                        noise = v.clamp(noise - 256, noise + 255);
                        out.push((9, (noise - (self.global_gain - 90) + 256) as u32));
                        continue;
                    }
                    13 => {
                        // a delta reaches 60 either way; the energy is nudged to the nearest reachable value
                        let v = v.clamp(noise - 60, noise + 60);
                        let (len, code) = HCOD_SF[(v - noise + 60) as usize];
                        out.push((u32::from(len), code));
                        noise = v;
                        continue;
                    }
                    14 | 15 => &mut is_prev,
                    _ => &mut prev,
                };
                let (len, code) = HCOD_SF[(v - *chain + 60) as usize];
                out.push((u32::from(len), code));
                *chain = v;
            }
        }
        out
    }

    /// Marks long-window bands as noise-substituted (`Some(energy exponent)` per band): no spectrum, the decoder
    /// fills the band with noise of energy `2^(sf/2)`.
    fn set_noise(&mut self, bands: &[Option<i32>]) {
        for (b, n) in bands.iter().enumerate() {
            if let Some(sf) = *n {
                self.books[0][b] = 13;
                self.sf[0][b] = sf;
            }
        }
        self.max_sfb = self.books[0].iter().rposition(|&b| b != 0).map_or(0, |b| b + 1);
    }

    fn short(&self) -> bool {
        self.seq == SHORT
    }

    fn sections(&self, w: usize) -> Vec<(u8, usize)> {
        let mut out: Vec<(u8, usize)> = Vec::new();
        for &b in &self.books[w][..self.max_sfb] {
            match out.last_mut() {
                Some((cb, len)) if *cb == b => *len += 1,
                _ => out.push((b, 1)),
            }
        }
        out
    }

    /// Bits of the channel stream, counting ics_info (a shared window pays it once).
    fn bits(&self) -> u32 {
        // global_gain + ics_info + pulse/tns/gain-control flags
        let (info, esc, sect_bits) = if self.short() { (15, 7, 3) } else { (11, 31, 5) };
        let mut bits = 8 + info + 3;
        for w in 0..self.books.len() {
            for (_, len) in self.sections(w) {
                bits += 4 + sect_bits * (len as u32 / esc + 1);
            }
        }
        bits += self.sf_symbols().iter().map(|&(len, _)| len).sum::<u32>();
        bits += self.ltp.as_ref().map_or(0, |_| 14 + self.max_sfb.min(LTP_MAX_SFB) as u32);
        bits + self.spec_bits + self.tns.as_ref().map_or(0, Tns::bits)
    }

    /// The coefficients a decoder rebuilds from the scalefactors and quantized values, one row per window. Noise and
    /// intensity bands come out zero here: the first is random on the decoder side, the second is copied from the
    /// left channel by the caller.
    fn dequant(&self, offsets: &[u16]) -> Vec<Vec<f64>> {
        let mut x = vec![vec![0.0; self.q[0].len()]; self.q.len()];
        for (gi, ws) in self.groups.iter().enumerate() {
            for b in 0..self.max_sfb {
                let cb = self.books[gi][b];
                if cb == 0 || cb >= 13 {
                    continue;
                }
                let gain = (0.25 * f64::from(self.sf[gi][b] - 100)).exp2();
                for &w in ws {
                    #[allow(clippy::needless_range_loop)]
                    for k in offsets[b] as usize..offsets[b + 1] as usize {
                        let v = self.q[w][k];
                        x[w][k] = f64::from(v.signum()) * f64::from(v.abs()).powf(4.0 / 3.0) * gain;
                    }
                }
            }
        }
        x
    }

    /// Writes the channel stream; `info` is false when a common window already carried ics_info, `ltp_on` says the
    /// stream is an LTP one (its ics_info then carries the prediction data).
    fn write(&self, w: &mut BitWriter, offsets: &[u16], info: bool, ltp_on: bool) {
        w.put(self.global_gain as u32, 8);
        if info {
            let slot = [self.ltp.as_ref()];
            write_info(w, self.seq, self.max_sfb, self.grouping(), ltp_on.then_some(&slot[..]));
        }
        let (esc, sect_bits) = if self.short() { (7, 3) } else { (31, 5) };
        for win in 0..self.books.len() {
            for (cb, mut len) in self.sections(win) {
                w.put(cb as u32, 4);
                while len >= esc {
                    w.put(esc as u32, sect_bits);
                    len -= esc;
                }
                w.put(len as u32, sect_bits);
            }
        }
        for (len, code) in self.sf_symbols() {
            w.put(code, len);
        }
        // no pulse data
        w.put(0, 1);
        match &self.tns {
            Some(t) => {
                w.put(1, 1);
                t.write(w);
            }
            None => w.put(0, 1),
        }
        // no gain control data
        w.put(0, 1);
        for (gi, ws) in self.groups.iter().enumerate() {
            for b in 0..self.max_sfb {
                let cb = self.books[gi][b];
                if cb == 0 || cb >= 13 {
                    continue;
                }
                let (lo, hi) = (offsets[b] as usize, offsets[b + 1] as usize);
                for &win in ws {
                    for t in self.q[win][lo..hi].chunks(if cb <= 4 { 4 } else { 2 }) {
                        write_tuple(w, cb, t);
                    }
                }
            }
        }
    }
}

/// A streaming AAC-LC encoder producing one ADTS frame per 1024-sample hop. The encoder delay is 2048 samples (one
/// hop of lookahead decides where short windows start): the first two decoded frames are silence.
#[derive(Debug, Clone)]
pub struct StreamEncoder {
    config: EncoderConfig,
    fs_index: u8,
    channel_configuration: u8,
    element_src: Vec<usize>,
    /// The two previous hops of each element-order channel: the window being encoded is `older` then `newer`.
    older: Vec<Vec<f64>>,
    newer: Vec<Vec<f64>>,
    /// Window sequence of the last frame written, and whether the window about to be encoded holds a transient.
    last_seq: u8,
    pending_transient: bool,
    /// Long term prediction on (an AAC-LTP stream), whether any frame was encoded yet, and per element-order
    /// channel what a decoder holds: its last 2048 finished samples and the 1024 aliased samples of the last frame.
    ltp: bool,
    /// Step sizes from a masking threshold instead of following band energy.
    psy: bool,
    started: bool,
    hist: Vec<Vec<f64>>,
    tail: Vec<Vec<f64>>,
    /// One fill element (an SBR payload from [`crate::sbr`]) for the next frame: payload bytes and bit count after the
    /// 4-bit extension type. It is written before the END element and its size comes off that frame's bit budget.
    fill: Option<(Vec<u8>, usize)>,
    /// Lines per frame (1024, or 960 after [`StreamEncoder::set_frame_960`]) and whether frames come without an ADTS
    /// header (raw data blocks; ADTS cannot say 960).
    n: usize,
    raw: bool,
}

/// Hops one thread of [`StreamEncoder::encode_all`] takes at least, and those it runs beforehand to reach the state
/// a single pass would have: the window sequence settles within a few frames.
const SEGMENT: usize = 64;
const WARM_UP: usize = 8;

impl StreamEncoder {
    /// Builds an encoder; fails with [`Error::EncoderInvalidConfig`] for a non-ADTS rate, a channel count without a
    /// default configuration (0, 7, 9+), or a zero bitrate.
    pub fn new(config: EncoderConfig) -> Result<Self> {
        let fs_index =
            SAMPLE_RATES.iter().position(|&r| r == config.sample_rate).ok_or(Error::EncoderInvalidConfig)? as u8;
        let channel_configuration = match config.channels {
            n @ 1..=6 => n,
            8 => 7,
            _ => return Err(Error::EncoderInvalidConfig),
        };
        if config.bitrate == 0 {
            return Err(Error::EncoderInvalidConfig);
        }
        let ch = config.channels as usize;
        let silence = vec![vec![0.0; FRAME_LEN]; ch];
        Ok(StreamEncoder {
            config,
            fs_index,
            channel_configuration,
            element_src: element_sources(config.channels),
            older: silence.clone(),
            newer: silence,
            last_seq: LONG,
            pending_transient: false,
            ltp: false,
            psy: false,
            started: false,
            hist: vec![vec![0.0; 2048]; ch],
            tail: vec![vec![0.0; FRAME_LEN]; ch],
            fill: None,
            n: FRAME_LEN,
            raw: false,
        })
    }

    /// Turns long term prediction on or off (off by default: the stream is then plain AAC-LC, which every decoder
    /// plays; on, it is AAC-LTP, object type 4). Only before the first frame, because the encoder tracks what a
    /// decoder has played from the start; fails with [`Error::EncoderInvalidConfig`] after that.
    pub fn set_ltp(&mut self, on: bool) -> Result<()> {
        if self.started {
            return Err(Error::EncoderInvalidConfig);
        }
        self.ltp = on;
        Ok(())
    }

    /// Chooses each band's step from a masking threshold ([`psy_thresholds`]) instead of from the band energy. Off by
    /// default: the model is not calibrated against listening, so it is opt-in. Can change at any frame.
    pub fn set_psy(&mut self, on: bool) {
        self.psy = on;
    }

    /// Switches to 960-line frames (AAC-LC frame length flag 1, as DAB+ and some broadcast chains use). ADTS has no field
    /// for it, so the stream becomes raw data blocks, one per [`StreamEncoder::encode_frame`], and the decoder needs
    /// [`StreamEncoder::audio_specific_config`]. Only before the first frame; fails afterwards.
    pub fn set_frame_960(&mut self, on: bool) -> Result<()> {
        if self.started {
            return Err(Error::EncoderInvalidConfig);
        }
        self.n = if on { 960 } else { FRAME_LEN };
        self.raw = on;
        let ch = self.config.channels as usize;
        self.older = vec![vec![0.0; self.n]; ch];
        self.newer = self.older.clone();
        self.hist = vec![vec![0.0; 2 * self.n]; ch];
        self.tail = vec![vec![0.0; self.n]; ch];
        Ok(())
    }

    /// Lines (samples per channel) in one frame: 1024, or 960 after [`StreamEncoder::set_frame_960`].
    pub fn frame_len(&self) -> usize {
        self.n
    }

    /// The two-byte AudioSpecificConfig for this stream: object type (AAC-LC, or LTP), sampling rate index, channel
    /// configuration, frame length flag and zero core-coder and extension flags.
    pub fn audio_specific_config(&self) -> Vec<u8> {
        let mut w = BitWriter::new();
        w.put(if self.ltp { 4 } else { 2 }, 5);
        w.put(u32::from(self.fs_index), 4);
        w.put(u32::from(self.channel_configuration), 4);
        w.put(u32::from(self.n == 960), 1);
        w.put(0, 2);
        w.bytes
    }

    /// Queues an SBR payload (`bits` bits in `bytes`, MSB first, after the extension type) as a fill element of the
    /// next frame. Used by [`crate::sbr::SbrEncoder`]; plain AAC streams never call it.
    pub(crate) fn set_fill(&mut self, bytes: Vec<u8>, bits: usize) {
        self.fill = Some((bytes, bits));
    }

    /// Bytes `cnt` of the extension payload (type nibble plus `bits`) and the whole fill element's size in bits.
    fn fill_size(bits: usize) -> (usize, usize) {
        let cnt = (4 + bits).div_ceil(8);
        (cnt, 3 + 4 + if cnt >= 15 { 8 } else { 0 } + cnt * 8)
    }

    /// The configuration this encoder was built with.
    pub fn config(&self) -> &EncoderConfig {
        &self.config
    }

    /// Encodes one hop of at most 1024 interleaved samples per channel (a short last hop is padded with silence).
    pub fn encode_frame(&mut self, interleaved: &[i16]) -> Result<Vec<u8>> {
        let ch = self.config.channels as usize;
        if interleaved.len() > self.n * ch || !interleaved.len().is_multiple_of(ch) {
            return Err(Error::EncoderInvalidConfig);
        }
        let mut cur = vec![vec![0.0; self.n]; ch];
        for (j, chan) in cur.iter_mut().enumerate() {
            let src = self.element_src[j];
            for (n, slot) in chan.iter_mut().take(interleaved.len() / ch).enumerate() {
                *slot = f64::from(interleaved[n * ch + src]);
            }
        }
        Ok(self.push_hop(cur))
    }

    /// Flushes the analysis overlap as the last two frames (concatenated).
    pub fn finish(&mut self) -> Result<Vec<u8>> {
        let zeros = vec![vec![0.0; self.n]; self.config.channels as usize];
        let mut out = self.push_hop(zeros.clone());
        out.extend_from_slice(&self.push_hop(zeros));
        Ok(out)
    }

    /// Encodes a whole interleaved buffer to an ADTS stream, including the flush frames.
    pub fn encode_all(&mut self, interleaved: &[i16]) -> Result<Vec<u8>> {
        let ch = self.config.channels as usize;
        if !interleaved.len().is_multiple_of(ch) {
            return Err(Error::EncoderInvalidConfig);
        }
        let hop = self.n * ch;
        // The input's hops and the two that flush the overlap.
        let hops = interleaved.len().div_ceil(hop).max(1) + 2;
        let threads = std::thread::available_parallelism().map_or(1, |n| n.get());
        // Long term prediction carries the decoded signal from frame to frame, so such a stream stays on one thread.
        let segment = if threads == 1 || self.started || self.ltp || self.fill.is_some() {
            hops
        } else {
            hops.div_ceil(threads).max(SEGMENT)
        };
        if segment >= hops {
            return self.encode_hops(interleaved, 0, 0, hops);
        }
        let mut workers = Vec::new();
        for from in (0..hops).step_by(segment) {
            let mut worker = Self::new(self.config)?;
            (worker.psy, worker.n, worker.raw) = (self.psy, self.n, self.raw);
            let silence = vec![vec![0.0; self.n]; ch];
            (worker.older, worker.newer) = (silence.clone(), silence);
            workers.push((from, worker));
        }
        let parts = std::thread::scope(|scope| {
            let running: Vec<_> = workers
                .into_iter()
                .map(|(from, mut worker)| {
                    scope.spawn(move || {
                        let start = from.saturating_sub(WARM_UP);
                        let part = worker.encode_hops(interleaved, start, from, (from + segment).min(hops));
                        (part, worker)
                    })
                })
                .collect();
            running.into_iter().map(|t| t.join()).collect::<Vec<_>>()
        });
        let mut out = Vec::new();
        for joined in parts {
            let (part, worker) = joined.map_err(|_| Error::EncoderInvalidConfig)?;
            out.extend_from_slice(&part?);
            *self = worker;
        }
        Ok(out)
    }

    /// Pushes hops `start..end` of the input (silence past its end) and keeps the frames from hop `keep` on: the
    /// ones before only bring the window history to what a single pass would have there.
    fn encode_hops(&mut self, interleaved: &[i16], start: usize, keep: usize, end: usize) -> Result<Vec<u8>> {
        let hop = self.n * self.config.channels as usize;
        let mut out = Vec::new();
        for at in start..end {
            let from = (at * hop).min(interleaved.len());
            let frame = self.encode_frame(&interleaved[from..(from + hop).min(interleaved.len())])?;
            if at >= keep {
                out.extend_from_slice(&frame);
            }
        }
        Ok(out)
    }

    fn is_lfe(plan: &[Element], c: usize) -> bool {
        plan.iter().any(|e| matches!(e, Element::Lfe(i) if *i == c))
    }

    /// Plays the frame just coded the way a decoder will, to keep `hist` and `tail` equal to the decoder's past:
    /// dequantize, copy intensity bands from the left channel, undo M/S, add the prediction in its bands, undo TNS,
    /// inverse MDCT, window and overlap-add. Noise bands stay zero (the decoder draws random values there, so the
    /// prediction does not use bands above the first noise band anyway). LFE channels never predict and are skipped.
    fn reconstruct(
        &mut self,
        plan: &[Element],
        ics: &[Ics],
        ms: &[Option<Vec<bool>>],
        ests: &[Option<(usize, usize, Vec<f64>)>],
    ) {
        let fs = self.fs_index as usize;
        let n = self.n;
        let wins: Vec<Vec<f64>> = (0..4).map(|q| long_window(q, n)).collect();
        let short960 = n == 960;
        let offsets = move |seq: u8| -> &'static [u16] {
            match (seq == SHORT, short960) {
                (true, false) => SWB_SHORT[fs],
                (true, true) => SWB_SHORT_120[fs],
                (false, false) => SWB_LONG[fs],
                (false, true) => SWB_LONG_960[fs],
            }
        };
        let mut spec: Vec<Option<Vec<Vec<f64>>>> =
            ics.iter().enumerate().map(|(c, i)| (!Self::is_lfe(plan, c)).then(|| i.dequant(offsets(i.seq)))).collect();
        for e in plan {
            let Element::Cpe(l, r) = *e else { continue };
            if ics[l].seq == SHORT {
                continue;
            }
            let off = offsets(ics[l].seq);
            let (mut xl, mut xr) = (
                spec[l].take().expect("pair channels are not LFE"),
                spec[r].take().expect("pair channels are not LFE"),
            );
            for b in 0..ics[l].max_sfb {
                let range = off[b] as usize..off[b + 1] as usize;
                match ics[r].books[0][b] {
                    cb @ (14 | 15) => {
                        let scale = if cb == 15 { 1.0 } else { -1.0 } * 0.5f64.powf(0.25 * f64::from(ics[r].sf[0][b]));
                        for k in range {
                            xr[0][k] = xl[0][k] * scale;
                        }
                    }
                    cr if ms[l].as_ref().is_some_and(|f| f.get(b) == Some(&true))
                        && ics[l].books[0][b] < 13
                        && cr < 13 =>
                    {
                        for k in range {
                            let (m, d) = (xl[0][k], xr[0][k]);
                            xl[0][k] = m + d;
                            xr[0][k] = m - d;
                        }
                    }
                    _ => {}
                }
            }
            spec[l] = Some(xl);
            spec[r] = Some(xr);
        }
        for c in 0..ics.len() {
            let Some(mut x) = spec[c].take() else { continue };
            let i = &ics[c];
            let off = offsets(i.seq);
            if let (Some(d), Some((_, _, est))) = (&i.ltp, &ests[c]) {
                for b in (0..i.max_sfb.min(LTP_MAX_SFB).min(d.used.len())).filter(|&b| d.used[b]) {
                    for k in off[b] as usize..off[b + 1] as usize {
                        x[0][k] += est[k];
                    }
                }
            }
            if let Some(t) = &i.tns {
                let (a, b) = t.span(fs, off, i.max_sfb);
                if a < b {
                    t.synthesis(&mut x[0][a..b]);
                }
            }
            let mut buf = vec![0.0; 2 * n];
            if i.seq == SHORT {
                let sl = n / 8;
                for (w, row) in x.iter().enumerate() {
                    for (k, y) in imdct(row).iter().enumerate() {
                        buf[(n - sl) / 2 + sl * w + k] += y * (PI / (2 * sl) as f64 * (k as f64 + 0.5)).sin();
                    }
                }
            } else {
                for (k, y) in imdct(&x[0]).iter().enumerate() {
                    buf[k] = y * wins[i.seq as usize][k];
                }
            }
            let done: Vec<f64> = (0..n).map(|k| buf[k] + self.tail[c][k]).collect();
            self.tail[c].copy_from_slice(&buf[n..]);
            self.hist[c].extend_from_slice(&done);
            let extra = self.hist[c].len() - 2 * n;
            self.hist[c].drain(..extra);
        }
    }

    /// Takes in a new hop, encodes the window before it and slides the history.
    fn push_hop(&mut self, cur: Vec<Vec<f64>>) -> Vec<u8> {
        let plan = element_plan(self.channel_configuration);
        let window = |a: &[f64], b: &[f64]| -> Vec<f64> { a.iter().chain(b).copied().collect() };
        // Does the window after the one being encoded hold an attack? (An LFE channel never switches.)
        let next_transient =
            (0..cur.len()).any(|c| !Self::is_lfe(&plan, c) && transient(&window(&self.newer[c], &cur[c]), self.n));
        // The windows around a short block must be start and stop windows, and a start window can only be followed
        // by short blocks, so the choice looks one window ahead.
        let seq = match self.last_seq {
            START => SHORT,
            SHORT if self.pending_transient || next_transient => SHORT,
            SHORT => STOP,
            _ if next_transient => START,
            _ => LONG,
        };
        let xs: Vec<Vec<f64>> = (0..cur.len()).map(|c| window(&self.older[c], &self.newer[c])).collect();
        self.started = true;
        let frame = self.encode_window(&plan, &xs, seq);
        self.last_seq = seq;
        self.pending_transient = next_transient;
        self.older = std::mem::replace(&mut self.newer, cur);
        frame
    }

    fn encode_window(&mut self, plan: &[Element], xs: &[Vec<f64>], seq: u8) -> Vec<u8> {
        let fs = self.fs_index as usize;
        let (n, short960) = (self.n, self.n == 960);
        let bands_of = move |seq: u8| -> &'static [u16] {
            match (seq == SHORT, short960) {
                (true, false) => SWB_SHORT[fs],
                (true, true) => SWB_SHORT_120[fs],
                (false, false) => SWB_LONG[fs],
                (false, true) => SWB_LONG_960[fs],
            }
        };
        let seqs: Vec<u8> = (0..xs.len()).map(|c| if Self::is_lfe(plan, c) { LONG } else { seq }).collect();
        let wins: Vec<Vec<f64>> = (0..4).map(|q| long_window(q, n)).collect();
        let mut spectra: Vec<Vec<Vec<f64>>> = (0..xs.len())
            .map(|c| {
                if seqs[c] == SHORT {
                    short_spectra(&xs[c], n)
                } else {
                    let w = &wins[seqs[c] as usize];
                    let mut spec = mdct(&xs[c].iter().zip(w).map(|(s, w)| s * w).collect::<Vec<_>>(), n);
                    if Self::is_lfe(plan, c) {
                        // Only the lowest 12 lines of an LFE channel may be coded.
                        spec[12..].fill(0.0);
                    }
                    vec![spec]
                }
            })
            .collect();
        // The unfiltered spectra: the masking model judges the signal, not what is left after TNS or prediction.
        let orig = self.psy.then(|| spectra.clone());
        // TNS on long-type windows (not LFE); the residual is what gets quantized, and M/S below works on it.
        let tns: Vec<Option<Tns>> = (0..xs.len())
            .map(|c| {
                if seqs[c] == SHORT || Self::is_lfe(plan, c) {
                    None
                } else {
                    tns_encode(&mut spectra[c][0], fs, bands_of(seqs[c]), self.config.sample_rate)
                }
            })
            .collect();
        // Long term prediction: what the decoded past predicts for this window, run through the channel's TNS filter
        // like the spectrum was.
        let mut ests: Vec<Option<(usize, usize, Vec<f64>)>> = vec![None; xs.len()];
        if self.ltp {
            for c in (0..xs.len()).filter(|&c| seqs[c] != SHORT && !Self::is_lfe(plan, c)) {
                let past: Vec<f64> = self.hist[c].iter().chain(&self.tail[c]).copied().collect();
                ests[c] = ltp_search(&xs[c], &past, &wins[seqs[c] as usize], n).map(|(lag, coef, mut est)| {
                    if let Some(t) = &tns[c] {
                        let (a, b) = t.span(fs, bands_of(seqs[c]), usize::MAX);
                        t.analysis(&mut est[a..b]);
                    }
                    (lag, coef, est)
                });
            }
        }
        let energy = |s: &[f64], offsets: &[u16], b: usize| {
            s[offsets[b] as usize..offsets[b + 1] as usize].iter().map(|x| x * x).sum::<f64>()
        };
        let mut rms: Vec<Vec<Vec<f64>>> = (0..xs.len())
            .map(|c| {
                let offsets = bands_of(seqs[c]);
                spectra[c]
                    .iter()
                    .map(|s| {
                        (0..offsets.len() - 1)
                            .map(|b| (energy(s, offsets, b) / f64::from(offsets[b + 1] - offsets[b])).sqrt())
                            .collect()
                    })
                    .collect()
            })
            .collect();
        // Intensity stereo: in the upper bands where right is (almost) a scaled copy of left, only left is coded and
        // right gets a gain from its position. Current limit: only from 6 kHz, only where the two channels correlate above
        // 0.95, and never together with TNS (the decoder filters the copied band with right's own filter).
        let mut intensity: Vec<Option<Vec<Option<(bool, i32)>>>> = vec![None; xs.len()];
        for e in plan {
            let Element::Cpe(l, r) = *e else { continue };
            if seqs[l] == SHORT || tns[l].is_some() || tns[r].is_some() {
                continue;
            }
            let offsets = bands_of(seqs[l]);
            let first = (6000u64 * 2 * n as u64 / u64::from(self.config.sample_rate)) as u16;
            let mut found = vec![None; offsets.len() - 1];
            for b in 0..offsets.len() - 1 {
                if offsets[b] < first {
                    continue;
                }
                let range = offsets[b] as usize..offsets[b + 1] as usize;
                let (el, er) = (energy(&spectra[l][0], offsets, b), energy(&spectra[r][0], offsets, b));
                let c: f64 = range.clone().map(|k| spectra[l][0][k] * spectra[r][0][k]).sum();
                if el < 1.0 || er < 1.0 || c.abs() < 0.95 * (el * er).sqrt() {
                    continue;
                }
                let pos = ((-2.0 * (er / el).log2()).round() as i32).clamp(-30, 30);
                let g = 0.5f64.powf(0.25 * f64::from(pos));
                let sign = if c > 0.0 { 1.0 } else { -1.0 };
                for k in range {
                    let (a, bb) = (spectra[l][0][k], spectra[r][0][k]);
                    spectra[l][0][k] = (a + sign * g * bb) / (1.0 + g * g);
                    spectra[r][0][k] = 0.0;
                }
                rms[l][0][b] = (energy(&spectra[l][0], offsets, b) / f64::from(offsets[b + 1] - offsets[b])).sqrt();
                rms[r][0][b] = 0.0;
                found[b] = Some((c > 0.0, pos));
            }
            if found.iter().any(Option::is_some) {
                intensity[r] = Some(found);
            }
        }
        // Noise substitution: a wide high band without a standout peak is sent as its energy only. Current limit: from
        // 10 kHz, at least 12 lines, peak below 2.8 times the rms, long windows without TNS; upgrade to a real
        // tonality measure if noisy-but-structured highs start to sound wrong.
        let mut noise: Vec<Option<Vec<Option<i32>>>> = vec![None; xs.len()];
        for c in 0..xs.len() {
            if seqs[c] == SHORT || tns[c].is_some() || Self::is_lfe(plan, c) {
                continue;
            }
            let offsets = bands_of(seqs[c]);
            let first = (10000u64 * 2 * n as u64 / u64::from(self.config.sample_rate)) as u16;
            let isb = plan.iter().find_map(|e| match *e {
                Element::Cpe(_, r) if r == c => intensity[r].as_ref(),
                _ => None,
            });
            let mut found = vec![None; offsets.len() - 1];
            for b in 0..offsets.len() - 1 {
                let range = offsets[b] as usize..offsets[b + 1] as usize;
                if offsets[b] < first || range.len() < 12 || isb.is_some_and(|i| i[b].is_some()) {
                    continue;
                }
                let e = energy(&spectra[c][0], offsets, b);
                let peak = spectra[c][0][range.clone()].iter().fold(0f64, |m, x| m.max(x.abs()));
                if e < 1.0 || peak * peak > 2.8 * 2.8 * e / range.len() as f64 {
                    continue;
                }
                found[b] = Some(((2.0 * e.log2()).round() as i32).clamp(0, 200));
                spectra[c][0][range].fill(0.0);
                rms[c][0][b] = 0.0;
            }
            if found.iter().any(Option::is_some) {
                noise[c] = Some(found);
            }
        }
        // Prediction: in every band where the residual after subtracting the prediction is clearly smaller, only the
        // residual is coded (before M/S, as the decoder adds the prediction after it). Not in bands that are
        // intensity or noise coded. Current limit: a fixed 0.6 energy ratio per band and a flat bit estimate to decide
        // whether the side information pays; upgrade to counting the real bits of both choices.
        let mut ltp: Vec<Option<LtpData>> = vec![None; xs.len()];
        for c in 0..xs.len() {
            let Some((lag, coef, est)) = &ests[c] else { continue };
            let offsets = bands_of(seqs[c]);
            let pair_r = plan.iter().find_map(|e| match *e {
                Element::Cpe(l, r) if l == c || r == c => Some(r),
                _ => None,
            });
            let mut used = vec![false; offsets.len() - 1];
            let (mut saved, mut last) = (0.0, 0);
            for b in 0..(offsets.len() - 1).min(LTP_MAX_SFB) {
                if pair_r.is_some_and(|r| intensity[r].as_ref().is_some_and(|i| i[b].is_some()))
                    || noise[c].as_ref().is_some_and(|n| n[b].is_some())
                {
                    continue;
                }
                let range = offsets[b] as usize..offsets[b + 1] as usize;
                let ex = energy(&spectra[c][0], offsets, b);
                let er: f64 = range.clone().map(|k| (spectra[c][0][k] - est[k]).powi(2)).sum();
                if ex < 1.0 || er > 0.6 * ex {
                    continue;
                }
                used[b] = true;
                last = b + 1;
                saved += 0.5 * range.len() as f64 * (ex / er.max(1e-3 * ex)).log2();
            }
            // 11 bits of lag, 3 of gain, a flag per band and the presence flags
            if saved <= 1.5 * (16 + last) as f64 {
                continue;
            }
            for b in (0..used.len()).filter(|&b| used[b]) {
                for k in offsets[b] as usize..offsets[b + 1] as usize {
                    spectra[c][0][k] -= est[k];
                }
                rms[c][0][b] = (energy(&spectra[c][0], offsets, b) / f64::from(offsets[b + 1] - offsets[b])).sqrt();
            }
            ltp[c] = Some(LtpData { lag: *lag, coef: *coef, used });
        }
        // Per channel pair, the bands coded as mid/side (L = M + S, R = M - S) because that is cheaper.
        // Current limit: not used on short windows, where every window would need its own flags.
        let mut ms: Vec<Option<Vec<bool>>> = vec![None; xs.len()];
        for e in plan {
            let Element::Cpe(l, r) = *e else { continue };
            if seqs[l] == SHORT {
                continue;
            }
            let offsets = bands_of(seqs[l]);
            let bands = offsets.len() - 1;
            let flags: Vec<bool> = (0..bands)
                .map(|b| {
                    if intensity[r].as_ref().is_some_and(|i| i[b].is_some())
                        || noise[l].as_ref().is_some_and(|n| n[b].is_some())
                        || noise[r].as_ref().is_some_and(|n| n[b].is_some())
                    {
                        return false;
                    }
                    let (el, er) = (energy(&spectra[l][0], offsets, b), energy(&spectra[r][0], offsets, b));
                    let (mut em, mut es) = (0.0, 0.0);
                    #[allow(clippy::needless_range_loop)]
                    for k in offsets[b] as usize..offsets[b + 1] as usize {
                        let (a, c) = (spectra[l][0][k], spectra[r][0][k]);
                        em += (0.5 * (a + c)).powi(2);
                        es += (0.5 * (a - c)).powi(2);
                    }
                    em * es < el * er
                })
                .collect();
            for b in 0..bands {
                if !flags[b] {
                    continue;
                }
                // M and S noise both land in L and R, so each gets the step that keeps the louder-side noise level.
                let reference = rms[l][0][b].min(rms[r][0][b]) * std::f64::consts::FRAC_1_SQRT_2;
                rms[l][0][b] = reference;
                rms[r][0][b] = reference;
                #[allow(clippy::needless_range_loop)]
                for k in offsets[b] as usize..offsets[b + 1] as usize {
                    let (a, c) = (spectra[l][0][k], spectra[r][0][k]);
                    spectra[l][0][k] = 0.5 * (a + c);
                    spectra[r][0][k] = 0.5 * (a - c);
                }
            }
            ms[l] = Some(flags);
        }
        let budget_bits = ((self.config.bitrate as u64 * n as u64 / self.config.sample_rate as u64) as usize)
            .saturating_sub(ADTS_HEADER_BYTES * 8)
            .saturating_sub(self.fill.as_ref().map_or(0, |f| Self::fill_size(f.1).1))
            .max(16 * 8)
            // ISO/IEC 14496-3 caps a frame at 6144 bits per channel; ADTS caps it at 8191 bytes.
            .min(6144 * xs.len())
            .min((8191 - ADTS_HEADER_BYTES) * 8 - 64) as u32;
        // Current limit: no psychoacoustic model (a fixed energy-following step, BETA), a coarse intensity stereo, a crude noise substitution, one TNS filter
        // at a fixed start, and short windows group by a fixed 4.5 dB rule; add them when transients or low bitrates need them.
        let mut groups: Vec<Vec<Vec<usize>>> =
            (0..xs.len()).map(|c| if seqs[c] == SHORT { group_windows(&[&rms[c]]) } else { vec![vec![0]] }).collect();
        for e in plan {
            if let Element::Cpe(l, r) = *e
                && seqs[l] == SHORT
            {
                // A common window carries one grouping for both channels.
                let common = group_windows(&[&rms[l], &rms[r]]);
                groups[l] = common.clone();
                groups[r] = common;
            }
        }
        // What each band's step follows: its rms, or (with the masking model) a value that makes the step follow the
        // threshold instead. A band that was zeroed above (intensity right channel, noise) stays zero.
        let drive: Vec<Vec<Vec<f64>>> = match &orig {
            None => rms.clone(),
            Some(orig) => {
                let mut thr: Vec<Vec<Vec<f64>>> = (0..xs.len())
                    .map(|c| {
                        orig[c].iter().map(|w| psy_thresholds(w, bands_of(seqs[c]), self.config.sample_rate)).collect()
                    })
                    .collect();
                for e in plan {
                    // in an M/S band both channels' noise lands in L and R, so both get the lower threshold
                    if let Element::Cpe(l, r) = *e {
                        for b in (0..thr[l][0].len()).filter(|&b| ms[l].as_ref().is_some_and(|f| f[b])) {
                            let t = thr[l][0][b].min(thr[r][0][b]) * std::f64::consts::FRAC_1_SQRT_2;
                            thr[l][0][b] = t;
                            thr[r][0][b] = t;
                        }
                    }
                }
                (0..xs.len())
                    .map(|c| {
                        (0..thr[c].len())
                            .map(|w| {
                                (0..thr[c][w].len())
                                    .map(|b| {
                                        if rms[c][w][b] == 0.0 {
                                            0.0
                                        } else {
                                            (thr[c][w][b] + 1.0).powf(1.0 / BETA) - 1.0
                                        }
                                    })
                                    .collect()
                            })
                            .collect()
                    })
                    .collect()
            }
        };
        let headers = plan.len() as i64 * 8 + 3 + 7;
        let build = |off: i32| -> Vec<Ics> {
            let mut ics: Vec<Ics> = (0..spectra.len())
                .map(|c| {
                    let mut i = Ics::build(seqs[c], &spectra[c], &drive[c], off, bands_of(seqs[c]), &groups[c]);
                    i.tns = tns[c].clone();
                    i.ltp = ltp[c].clone();
                    if let Some(bands) = &intensity[c] {
                        i.set_intensity(bands);
                    }
                    if let Some(bands) = &noise[c] {
                        i.set_noise(bands);
                    }
                    i
                })
                .collect();
            for e in plan {
                if let Element::Cpe(l, r) = *e {
                    // A common window shares max_sfb; the shorter channel pads with empty sections.
                    let m = ics[l].max_sfb.max(ics[r].max_sfb);
                    ics[l].max_sfb = m;
                    ics[r].max_sfb = m;
                }
            }
            ics
        };
        let ms_bits = |l: usize, m: usize| -> i64 {
            // One common ics_info instead of two (11 or 15 bits), then the 2-bit mask type and, for a mixed mask, one
            // bit per band.
            let info = if seqs[l] == SHORT { 15 } else { 11 };
            match &ms[l] {
                Some(f) if f[..m].iter().any(|&x| x) && !f[..m].iter().all(|&x| x) => 2 + m as i64 - info,
                _ => 2 - info,
            }
        };
        let fits = |off: i32| -> Option<Vec<Ics>> {
            let ics = build(off);
            let peak_ok = ics.iter().all(|i| i.q.iter().all(|w| w.iter().all(|v| v.abs() < MAX_QUANT)));
            let mut bits = headers + ics.iter().map(|i| i.bits() as i64).sum::<i64>();
            // the presence flag of each channel's prediction data (one per channel of a pair), sent when any channel predicts
            for e in plan {
                if let Element::Cpe(l, _) = *e {
                    bits += ms_bits(l, ics[l].max_sfb);
                }
            }
            if self.ltp {
                for e in plan {
                    bits += match *e {
                        Element::Sce(c) | Element::Lfe(c) => i64::from(ltp[c].is_some()),
                        Element::Cpe(l, r) => 2 * i64::from(ltp[l].is_some() || ltp[r].is_some()),
                    };
                }
            }
            (peak_ok && bits <= budget_bits as i64).then_some(ics)
        };
        // A larger offset quantizes more coarsely, so the cost falls as it rises: find the smallest that fits.
        let (mut lo, mut hi) = (0, 255);
        let mut best = None;
        while lo <= hi {
            let mid = (lo + hi) / 2;
            match fits(mid) {
                Some(ics) => {
                    best = Some(ics);
                    hi = mid - 1;
                }
                None => lo = mid + 1,
            }
        }
        let ics = best.unwrap_or_else(|| build(255 + 4 * 24));
        if self.ltp {
            self.reconstruct(plan, &ics, &ms, &ests);
        }
        let ltp_on = self.ltp;

        let mut w = BitWriter::new();
        let (mut sce_tag, mut cpe_tag, mut lfe_tag) = (0, 0, 0);
        for e in plan {
            match *e {
                Element::Sce(c) => {
                    w.put(0, 3);
                    w.put(sce_tag, 4);
                    sce_tag += 1;
                    ics[c].write(&mut w, bands_of(seqs[c]), true, ltp_on);
                }
                Element::Cpe(l, r) => {
                    w.put(1, 3);
                    w.put(cpe_tag, 4);
                    cpe_tag += 1;
                    // common window
                    w.put(1, 1);
                    let slots = [ics[l].ltp.as_ref(), ics[r].ltp.as_ref()];
                    write_info(&mut w, seqs[l], ics[l].max_sfb, ics[l].grouping(), ltp_on.then_some(&slots[..]));
                    let m = ics[l].max_sfb;
                    let flags = ms[l].as_deref().map_or(&[][..], |f| &f[..m]);
                    let set = flags.iter().filter(|&&x| x).count();
                    if set == 0 {
                        w.put(0, 2);
                    } else if set == m {
                        w.put(2, 2);
                    } else {
                        w.put(1, 2);
                        for &f in flags {
                            w.put(f as u32, 1);
                        }
                    }
                    ics[l].write(&mut w, bands_of(seqs[l]), false, ltp_on);
                    ics[r].write(&mut w, bands_of(seqs[r]), false, ltp_on);
                }
                Element::Lfe(c) => {
                    w.put(3, 3);
                    w.put(lfe_tag, 4);
                    lfe_tag += 1;
                    ics[c].write(&mut w, bands_of(seqs[c]), true, ltp_on);
                }
            }
        }
        if let Some((bytes, bits)) = self.fill.take() {
            // ID_FIL, count (with the escape byte from 15 up), EXT_SBR_DATA, the payload and zero fill to a byte count.
            let (cnt, _) = Self::fill_size(bits);
            w.put(6, 3);
            if cnt < 15 {
                w.put(cnt as u32, 4);
            } else {
                w.put(15, 4);
                w.put((cnt - 14) as u32, 8);
            }
            w.put(0xD, 4);
            for i in 0..bits {
                w.put(u32::from(bytes[i / 8] >> (7 - i % 8)) & 1, 1);
            }
            w.put(0, (cnt * 8 - 4 - bits) as u32);
        }
        // END
        w.put(7, 3);
        let payload = w.bytes;
        if self.raw {
            return payload;
        }
        let len = payload.len() + ADTS_HEADER_BYTES;
        let mut h = BitWriter::new();
        h.put(0xfff, 12);
        // MPEG-4
        h.put(0, 1);
        h.put(0, 2);
        // no CRC
        h.put(1, 1);
        // AAC LC, or LTP
        h.put(if ltp_on { 3 } else { 1 }, 2);
        h.put(self.fs_index as u32, 4);
        h.put(0, 1);
        h.put(self.channel_configuration as u32, 3);
        h.put(0, 4);
        h.put(len as u32, 13);
        h.put(0x7ff, 11);
        h.put(0, 2);
        let mut out = h.bytes;
        out.extend_from_slice(&payload);
        out
    }
}
