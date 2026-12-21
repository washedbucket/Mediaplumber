//! Audio processing for editing: equalizer filters, dynamics (compressor, limiter, gate), delay, reverb, high-quality
//! resampling, loudness measurement (ITU-R BS.1770 / EBU R128 with true peak), noise reduction from a noise print,
//! tempo change without pitch change, fades and mixing. Audio is interleaved `f32`, `channels` samples per frame.

use std::f64::consts::PI;

/// ----------------------------------------------------------------------------------------------------------------
/// Filters.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum FilterKind {
    LowPass,
    HighPass,
    BandPass,
    Notch,
    /// A bell that boosts or cuts around the frequency.
    Peak,
    LowShelf,
    HighShelf,
}

/// One second-order filter (the RBJ audio EQ cookbook), transposed direct form II in double precision.
#[derive(Debug, Clone)]
pub struct Biquad {
    b: [f64; 3],
    a: [f64; 2],
    state: Vec<[f64; 2]>,
}

impl Biquad {
    pub fn new(kind: FilterKind, sample_rate: f64, frequency: f64, q: f64, gain_db: f64, channels: usize) -> Self {
        let f = frequency.clamp(1.0, sample_rate * 0.499);
        let w = 2.0 * PI * f / sample_rate;
        let (sin, cos) = w.sin_cos();
        let q = q.max(0.01);
        let alpha = sin / (2.0 * q);
        let a_gain = 10f64.powf(gain_db / 40.0);
        let (b0, b1, b2, a0, a1, a2) = match kind {
            FilterKind::LowPass => {
                ((1.0 - cos) / 2.0, 1.0 - cos, (1.0 - cos) / 2.0, 1.0 + alpha, -2.0 * cos, 1.0 - alpha)
            }
            FilterKind::HighPass => {
                ((1.0 + cos) / 2.0, -(1.0 + cos), (1.0 + cos) / 2.0, 1.0 + alpha, -2.0 * cos, 1.0 - alpha)
            }
            FilterKind::BandPass => (alpha, 0.0, -alpha, 1.0 + alpha, -2.0 * cos, 1.0 - alpha),
            FilterKind::Notch => (1.0, -2.0 * cos, 1.0, 1.0 + alpha, -2.0 * cos, 1.0 - alpha),
            FilterKind::Peak => (
                1.0 + alpha * a_gain,
                -2.0 * cos,
                1.0 - alpha * a_gain,
                1.0 + alpha / a_gain,
                -2.0 * cos,
                1.0 - alpha / a_gain,
            ),
            FilterKind::LowShelf | FilterKind::HighShelf => {
                let s = 2.0 * a_gain.sqrt() * alpha;
                let (ap, am) = (a_gain + 1.0, a_gain - 1.0);
                if kind == FilterKind::LowShelf {
                    (
                        a_gain * (ap - am * cos + s),
                        2.0 * a_gain * (am - ap * cos),
                        a_gain * (ap - am * cos - s),
                        ap + am * cos + s,
                        -2.0 * (am + ap * cos),
                        ap + am * cos - s,
                    )
                } else {
                    (
                        a_gain * (ap + am * cos + s),
                        -2.0 * a_gain * (am + ap * cos),
                        a_gain * (ap + am * cos - s),
                        ap - am * cos + s,
                        2.0 * (am - ap * cos),
                        ap - am * cos - s,
                    )
                }
            }
        };
        Self { b: [b0 / a0, b1 / a0, b2 / a0], a: [a1 / a0, a2 / a0], state: vec![[0.0; 2]; channels.max(1)] }
    }

    fn raw(b: [f64; 3], a: [f64; 2], channels: usize) -> Self {
        Self { b, a, state: vec![[0.0; 2]; channels.max(1)] }
    }

    #[inline]
    pub fn tick(&mut self, channel: usize, x: f64) -> f64 {
        let s = &mut self.state[channel];
        let y = self.b[0] * x + s[0];
        s[0] = self.b[1] * x - self.a[0] * y + s[1];
        s[1] = self.b[2] * x - self.a[1] * y;
        y
    }

    pub fn process(&mut self, audio: &mut [f32]) {
        let channels = self.state.len();
        for frame in audio.chunks_mut(channels) {
            for (c, v) in frame.iter_mut().enumerate() {
                *v = self.tick(c, *v as f64) as f32;
            }
        }
    }

    pub fn reset(&mut self) {
        self.state.iter_mut().for_each(|s| *s = [0.0; 2]);
    }

    /// The magnitude response in decibels at `frequency`.
    pub fn response_db(&self, sample_rate: f64, frequency: f64) -> f64 {
        let w = 2.0 * PI * frequency / sample_rate;
        let z1 = (w.cos(), -w.sin());
        let z2 = ((2.0 * w).cos(), -(2.0 * w).sin());
        let num = (self.b[0] + self.b[1] * z1.0 + self.b[2] * z2.0, self.b[1] * z1.1 + self.b[2] * z2.1);
        let den = (1.0 + self.a[0] * z1.0 + self.a[1] * z2.0, self.a[0] * z1.1 + self.a[1] * z2.1);
        let mag = (num.0 * num.0 + num.1 * num.1).sqrt() / (den.0 * den.0 + den.1 * den.1).sqrt().max(1e-300);
        20.0 * mag.max(1e-300).log10()
    }
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Band {
    pub kind: FilterKind,
    pub frequency: f64,
    pub q: f64,
    pub gain_db: f64,
}

/// A parametric equalizer: bands in series.
pub struct Equalizer {
    filters: Vec<Biquad>,
}

impl Equalizer {
    pub fn new(bands: &[Band], sample_rate: f64, channels: usize) -> Self {
        Self {
            filters: bands
                .iter()
                .map(|b| Biquad::new(b.kind, sample_rate, b.frequency, b.q, b.gain_db, channels))
                .collect(),
        }
    }

    pub fn process(&mut self, audio: &mut [f32]) {
        for f in &mut self.filters {
            f.process(audio);
        }
    }

    pub fn response_db(&self, sample_rate: f64, frequency: f64) -> f64 {
        self.filters.iter().map(|f| f.response_db(sample_rate, frequency)).sum()
    }
}

/// ----------------------------------------------------------------------------------------------------------------
/// Dynamics.
fn db_to_gain(db: f64) -> f64 {
    10f64.powf(db / 20.0)
}

fn gain_to_db(g: f64) -> f64 {
    20.0 * g.max(1e-12).log10()
}

fn coefficient(ms: f64, sample_rate: f64) -> f64 {
    if ms <= 0.0 { 0.0 } else { (-1.0 / (ms * 0.001 * sample_rate)).exp() }
}

#[derive(Debug, Clone, Copy)]
pub struct CompressorSettings {
    pub threshold_db: f64,
    pub ratio: f64,
    pub knee_db: f64,
    pub attack_ms: f64,
    pub release_ms: f64,
    pub makeup_db: f64,
    /// Detect on the RMS level over about 10 ms instead of the peak.
    pub rms: bool,
}

impl Default for CompressorSettings {
    fn default() -> Self {
        Self {
            threshold_db: -18.0,
            ratio: 3.0,
            knee_db: 6.0,
            attack_ms: 10.0,
            release_ms: 120.0,
            makeup_db: 0.0,
            rms: true,
        }
    }
}

/// The static curve: output level for an input level, with a soft knee.
pub fn compressor_curve(level_db: f64, s: &CompressorSettings) -> f64 {
    let over = level_db - s.threshold_db;
    if s.knee_db > 0.0 && over.abs() <= s.knee_db / 2.0 {
        level_db + (1.0 / s.ratio - 1.0) * (over + s.knee_db / 2.0).powi(2) / (2.0 * s.knee_db)
    } else if over > 0.0 {
        s.threshold_db + over / s.ratio
    } else {
        level_db
    }
}

/// A stereo-linked feed-forward compressor. Returns the largest gain reduction in dB.
pub fn compress(audio: &mut [f32], channels: usize, sample_rate: f64, s: &CompressorSettings) -> f64 {
    let channels = channels.max(1);
    let attack = coefficient(s.attack_ms, sample_rate);
    let release = coefficient(s.release_ms, sample_rate);
    let rms_coef = coefficient(10.0, sample_rate);
    let mut power = 0.0f64;
    let mut reduction = 0.0f64;
    let mut most = 0.0f64;
    let makeup = db_to_gain(s.makeup_db);
    for frame in audio.chunks_mut(channels) {
        let peak = frame.iter().fold(0.0f64, |m, v| m.max((*v as f64).abs()));
        let level = if s.rms {
            let sq = frame.iter().map(|v| (*v as f64).powi(2)).fold(0.0, f64::max);
            power = rms_coef * power + (1.0 - rms_coef) * sq;
            power.sqrt()
        } else {
            peak
        };
        let level_db = gain_to_db(level);
        let target = level_db - compressor_curve(level_db, s);
        let coef = if target > reduction { attack } else { release };
        reduction = coef * reduction + (1.0 - coef) * target;
        most = most.max(reduction);
        let g = db_to_gain(-reduction) * makeup;
        for v in frame.iter_mut() {
            *v = (*v as f64 * g) as f32;
        }
    }
    most
}

/// A look-ahead brick-wall limiter: no sample leaves above `ceiling_db`. Returns the largest gain reduction in dB.
pub fn limit(audio: &mut [f32], channels: usize, sample_rate: f64, ceiling_db: f64, release_ms: f64) -> f64 {
    let channels = channels.max(1);
    let frames = audio.len() / channels;
    let ceiling = db_to_gain(ceiling_db);
    let look = ((sample_rate * 0.005) as usize).max(1);
    // The gain each frame needs, then the running minimum over the look-ahead window so the gain is already down
    // when the peak arrives, then a release that only lets gain rise slowly.
    let need: Vec<f64> = (0..frames)
        .map(|i| {
            let peak = audio[i * channels..(i + 1) * channels].iter().fold(0.0f64, |m, v| m.max((*v as f64).abs()));
            if peak > ceiling { ceiling / peak } else { 1.0 }
        })
        .collect();
    let mut window = std::collections::VecDeque::<(usize, f64)>::new();
    let release = coefficient(release_ms, sample_rate);
    let mut gain = 1.0f64;
    let mut most = 1.0f64;
    let mut out = vec![1.0f64; frames];
    for i in 0..frames + look {
        if i < frames {
            while window.back().is_some_and(|(_, g)| *g >= need[i]) {
                window.pop_back();
            }
            window.push_back((i, need[i]));
        }
        let at = i as isize - look as isize;
        while window.front().is_some_and(|(j, _)| (*j as isize) < at) {
            window.pop_front();
        }
        if at >= 0 {
            let target = window.front().map_or(1.0, |(_, g)| *g);
            gain = if target < gain { target } else { release * gain + (1.0 - release) * target };
            out[at as usize] = gain.min(need[at as usize]);
            most = most.min(out[at as usize]);
        }
    }
    for (i, frame) in audio.chunks_mut(channels).enumerate() {
        for v in frame.iter_mut() {
            *v = (*v as f64 * out[i]) as f32;
        }
    }
    -gain_to_db(most)
}

#[allow(clippy::too_many_arguments)]
/// A noise gate: below `threshold_db` the signal falls by `range_db`, opening in `attack_ms` and closing after `hold_ms`.
pub fn gate(
    audio: &mut [f32],
    channels: usize,
    sample_rate: f64,
    threshold_db: f64,
    range_db: f64,
    attack_ms: f64,
    hold_ms: f64,
    release_ms: f64,
) {
    let channels = channels.max(1);
    let threshold = db_to_gain(threshold_db);
    let floor = db_to_gain(-range_db.abs());
    let attack = coefficient(attack_ms, sample_rate);
    let release = coefficient(release_ms, sample_rate);
    let hold = (hold_ms * 0.001 * sample_rate) as usize;
    let mut gain = floor;
    let mut held = 0usize;
    for frame in audio.chunks_mut(channels) {
        let peak = frame.iter().fold(0.0f64, |m, v| m.max((*v as f64).abs()));
        let open = if peak >= threshold {
            held = hold;
            true
        } else if held > 0 {
            held -= 1;
            true
        } else {
            false
        };
        gain = if open { attack * gain + (1.0 - attack) } else { release * gain + (1.0 - release) * floor };
        for v in frame.iter_mut() {
            *v = (*v as f64 * gain) as f32;
        }
    }
}

/// ----------------------------------------------------------------------------------------------------------------
/// Time effects.
/// A feedback echo mixed with the dry signal.
pub fn echo(audio: &mut [f32], channels: usize, sample_rate: f64, delay_ms: f64, feedback: f64, mix: f64) {
    let channels = channels.max(1);
    let delay = ((delay_ms * 0.001 * sample_rate) as usize).max(1) * channels;
    let feedback = feedback.clamp(0.0, 0.95);
    let mut line = vec![0.0f64; delay];
    let mut at = 0;
    for v in audio.iter_mut() {
        let delayed = line[at];
        line[at] = *v as f64 + delayed * feedback;
        *v = ((1.0 - mix) * *v as f64 + mix * delayed) as f32;
        at = (at + 1) % delay;
    }
}

/// Freeverb: eight parallel damped combs and four series all-passes per channel, offset for stereo width.
pub fn reverb(audio: &mut [f32], channels: usize, sample_rate: f64, room: f64, damping: f64, wet: f64, width: f64) {
    const COMBS: [usize; 8] = [1116, 1188, 1277, 1356, 1422, 1491, 1557, 1617];
    const PASSES: [usize; 4] = [556, 441, 341, 225];
    let channels = channels.max(1);
    let scale = sample_rate / 44100.0;
    let feedback = 0.7 + 0.28 * room.clamp(0.0, 1.0);
    let damp = 0.4 * damping.clamp(0.0, 1.0);
    struct Line {
        buf: Vec<f64>,
        at: usize,
        store: f64,
    }
    let make = |n: usize, spread: usize| Line {
        buf: vec![0.0; (((n + spread) as f64) * scale) as usize + 1],
        at: 0,
        store: 0.0,
    };
    let mut combs: Vec<Vec<Line>> = (0..channels).map(|c| COMBS.iter().map(|n| make(*n, c * 23)).collect()).collect();
    let mut passes: Vec<Vec<Line>> = (0..channels).map(|c| PASSES.iter().map(|n| make(*n, c * 23)).collect()).collect();
    let wet1 = wet * (width / 2.0 + 0.5);
    let wet2 = wet * ((1.0 - width) / 2.0);
    let mut outs = vec![0.0f64; channels];
    for frame in audio.chunks_mut(channels) {
        let input = frame.iter().map(|v| *v as f64).sum::<f64>() / channels as f64 * 0.015;
        for c in 0..channels {
            let mut sum = 0.0;
            for comb in combs[c].iter_mut() {
                let y = comb.buf[comb.at];
                comb.store = y * (1.0 - damp) + comb.store * damp;
                comb.buf[comb.at] = input + comb.store * feedback;
                comb.at = (comb.at + 1) % comb.buf.len();
                sum += y;
            }
            for pass in passes[c].iter_mut() {
                let b = pass.buf[pass.at];
                let y = -sum + b;
                pass.buf[pass.at] = sum + b * 0.5;
                pass.at = (pass.at + 1) % pass.buf.len();
                sum = y;
            }
            outs[c] = sum;
        }
        for c in 0..channels {
            let other = if channels > 1 { outs[(c + 1) % channels] } else { outs[c] };
            frame[c] = (frame[c] as f64 * (1.0 - wet * 0.5) + outs[c] * wet1 + other * wet2) as f32;
        }
    }
}

/// ----------------------------------------------------------------------------------------------------------------
/// Resampling.
fn bessel_i0(x: f64) -> f64 {
    let mut sum = 1.0;
    let mut term = 1.0;
    let half = x / 2.0;
    for k in 1..50 {
        term *= (half / k as f64).powi(2);
        sum += term;
        if term < sum * 1e-17 {
            break;
        }
    }
    sum
}

const PHASES: usize = 512;

/// A windowed-sinc kernel sampled at `PHASES` points per input sample, read with linear interpolation.
struct Kernel {
    half: f64,
    table: Vec<f64>,
}

impl Kernel {
    fn new(half_taps: f64, cutoff: f64, beta: f64) -> Self {
        let norm = bessel_i0(beta);
        let points = (half_taps * PHASES as f64).ceil() as usize + 2;
        let table = (0..points)
            .map(|i| {
                let x = i as f64 / PHASES as f64;
                if x >= half_taps {
                    return 0.0;
                }
                let t = x / half_taps;
                let window = bessel_i0(beta * (1.0 - t * t).max(0.0).sqrt()) / norm;
                let arg = PI * x * cutoff;
                let sinc = if arg.abs() < 1e-12 { 1.0 } else { arg.sin() / arg };
                cutoff * sinc * window
            })
            .collect();
        Self { half: half_taps, table }
    }

    #[inline]
    fn at(&self, x: f64) -> f64 {
        let p = x.abs() * PHASES as f64;
        let i = p as usize;
        if i + 1 >= self.table.len() {
            return 0.0;
        }
        let f = p - i as f64;
        self.table[i] * (1.0 - f) + self.table[i + 1] * f
    }
}

#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "avx2,fma")]
unsafe fn weighted(window: &[f32], row: &[f64], frame: &mut [f32]) {
    use std::arch::x86_64::*;
    let channels = frame.len();
    assert!(window.len() == row.len() * channels && (channels == 1 || channels == 2));
    let whole = row.len() & !(4 / channels - 1);
    let mut sum = [0.0f64; 4];
    unsafe {
        let mut acc = _mm256_setzero_pd();
        let mut at = 0;
        while at < whole {
            let samples = _mm256_cvtps_pd(_mm_loadu_ps(window.as_ptr().add(at * channels)));
            let weights = if channels == 1 {
                _mm256_loadu_pd(row.as_ptr().add(at))
            } else {
                _mm256_permute4x64_pd(_mm256_castpd128_pd256(_mm_loadu_pd(row.as_ptr().add(at))), 0x50)
            };
            acc = _mm256_fmadd_pd(samples, weights, acc);
            at += 4 / channels;
        }
        _mm256_storeu_pd(sum.as_mut_ptr(), acc);
    }
    for (channel, slot) in frame.iter_mut().enumerate() {
        let mut total = if channels == 1 { sum.iter().sum() } else { sum[channel] + sum[channel + 2] };
        for at in whole..row.len() {
            total += f64::from(window[at * channels + channel]) * row[at];
        }
        *slot = total as f32;
    }
}

/// Band-limited resampling with a Kaiser-windowed sinc (64 taps on each side, beta 9): the passband reaches 0.95 of
/// the lower Nyquist frequency with stopband rejection beyond 90 dB.
pub fn resample(audio: &[f32], channels: usize, from: u32, to: u32) -> Vec<f32> {
    let channels = channels.max(1);
    if from == to || audio.is_empty() {
        return audio.to_vec();
    }
    let frames = audio.len() / channels;
    let ratio = to as f64 / from as f64;
    let out_frames = ((frames as f64) * ratio).round() as usize;
    let cutoff = 0.95 * ratio.min(1.0);
    let kernel = Kernel::new(64.0 / ratio.min(1.0), cutoff, 9.0);
    let taps = kernel.half.ceil() as isize;
    let mut out = vec![0.0f32; out_frames * channels];
    let (mut a, mut b) = (from, to);
    while b != 0 {
        (a, b) = (b, a % b);
    }
    let (step, period) = (u64::from(from / a), u64::from(to / a));
    let weights = |fraction: f64| -> Vec<f64> {
        let mut row: Vec<f64> = (1 - taps..=taps).map(|k| kernel.at(fraction - k as f64)).collect();
        let sum: f64 = row.iter().sum();
        if sum.abs() > 1e-9 {
            row.iter_mut().for_each(|w| *w /= sum);
        }
        row
    };
    let table: Vec<Vec<f64>> =
        if period <= 4096 { (0..period).map(|n| weights(n as f64 / period as f64)).collect() } else { Vec::new() };
    let fill = |first: usize, part: &mut [f32]| {
        let mut acc = vec![0.0f64; channels];
        for (o, frame) in (first..).zip(part.chunks_exact_mut(channels)) {
            let position = o as u64 * step;
            let (base, rest) = ((position / period) as isize, position % period);
            let fresh;
            let row = match table.get(rest as usize) {
                Some(row) => row,
                None => {
                    fresh = weights(rest as f64 / period as f64);
                    &fresh
                }
            };
            #[cfg(target_arch = "x86_64")]
            if channels <= 2
                && base + 1 >= taps
                && ((base + taps) as usize) < frames
                && std::arch::is_x86_feature_detected!("avx2")
                && std::arch::is_x86_feature_detected!("fma")
            {
                let window = &audio[(base + 1 - taps) as usize * channels..(base + taps + 1) as usize * channels];
                unsafe { weighted(window, row, frame) };
                continue;
            }
            acc.iter_mut().for_each(|a| *a = 0.0);
            for (k, &w) in (base + 1 - taps..).zip(row) {
                if k >= 0 && (k as usize) < frames {
                    for (sum, &sample) in acc.iter_mut().zip(&audio[k as usize * channels..]) {
                        *sum += f64::from(sample) * w;
                    }
                }
            }
            for (slot, &sum) in frame.iter_mut().zip(&acc) {
                *slot = sum as f32;
            }
        }
    };
    let threads = std::thread::available_parallelism().map_or(1, |n| n.get());
    if threads == 1 || out_frames < 1 << 14 {
        fill(0, &mut out);
        return out;
    }
    let share = out_frames.div_ceil(threads);
    std::thread::scope(|scope| {
        for (index, part) in out.chunks_mut(share * channels).enumerate() {
            let fill = &fill;
            scope.spawn(move || fill(index * share, part));
        }
    });
    out
}

/// The true peak: the largest magnitude after 4x oversampling with a 48-tap interpolation filter (BS.1770-4 Annex 2).
pub fn true_peak(audio: &[f32], channels: usize) -> f64 {
    let channels = channels.max(1);
    let frames = audio.len() / channels;
    const TAPS: usize = 12;
    let kernel = Kernel::new(TAPS as f64, 1.0, 6.0);
    let phases: Vec<Vec<f64>> = (0..4)
        .map(|p| {
            let frac = p as f64 / 4.0;
            let w: Vec<f64> = (0..2 * TAPS).map(|k| kernel.at(frac - (k as f64 - TAPS as f64 + 1.0))).collect();
            let sum: f64 = w.iter().sum();
            w.into_iter().map(|v| v / sum).collect()
        })
        .collect();
    let mut peak = 0.0f64;
    for c in 0..channels {
        for i in 0..frames {
            for phase in &phases {
                let mut acc = 0.0;
                for (k, w) in phase.iter().enumerate() {
                    let at = i as isize + k as isize - TAPS as isize + 1;
                    if at >= 0 && (at as usize) < frames {
                        acc += audio[at as usize * channels + c] as f64 * w;
                    }
                }
                peak = peak.max(acc.abs());
            }
        }
    }
    peak
}

/// ----------------------------------------------------------------------------------------------------------------
/// Loudness (ITU-R BS.1770-4, EBU R128).
/// The K-weighting pre-filter (a high shelf) and RLB high-pass for any sample rate, from the standard's analog poles.
fn k_weighting(sample_rate: f64, channels: usize) -> (Biquad, Biquad) {
    let (f0, g, q) = (1681.974450955533, 3.999843853973347, 0.7071752369554196);
    let k = (PI * f0 / sample_rate).tan();
    let vh = 10f64.powf(g / 20.0);
    let vb = vh.powf(0.4996667741545416);
    let a0 = 1.0 + k / q + k * k;
    let shelf = Biquad::raw(
        [(vh + vb * k / q + k * k) / a0, 2.0 * (k * k - vh) / a0, (vh - vb * k / q + k * k) / a0],
        [2.0 * (k * k - 1.0) / a0, (1.0 - k / q + k * k) / a0],
        channels,
    );
    let (f0, q) = (38.13547087602444, 0.5003270373238773);
    let k = (PI * f0 / sample_rate).tan();
    let a0 = 1.0 + k / q + k * k;
    let high = Biquad::raw([1.0, -2.0, 1.0], [2.0 * (k * k - 1.0) / a0, (1.0 - k / q + k * k) / a0], channels);
    (shelf, high)
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Loudness {
    /// Integrated loudness in LUFS (gated); -inf for silence.
    pub integrated: f64,
    /// The loudest 3-second short-term loudness.
    pub short_term_max: f64,
    /// The loudest 400 ms momentary loudness.
    pub momentary_max: f64,
    /// Loudness range in LU (EBU Tech 3342).
    pub range: f64,
    /// True peak in dBTP, from 4x oversampling.
    pub true_peak: f64,
    /// Sample peak in dBFS.
    pub sample_peak: f64,
}

/// Measures loudness the way broadcast and streaming platforms do. Channels 4 and 5 (surrounds) get +1.5 dB weight.
pub fn loudness(audio: &[f32], channels: usize, sample_rate: f64) -> Loudness {
    let channels = channels.max(1);
    let (mut shelf, mut high) = k_weighting(sample_rate, channels);
    let frames = audio.len() / channels;
    let step = (sample_rate * 0.1).round() as usize;
    // Mean square of the K-weighted signal per 100 ms step, summed over channels with their weights.
    let mut steps: Vec<f64> = Vec::with_capacity(frames / step.max(1) + 1);
    let mut acc = 0.0f64;
    let mut count = 0usize;
    for frame in audio.chunks(channels) {
        let mut sum = 0.0;
        for (c, v) in frame.iter().enumerate() {
            let y = high.tick(c, shelf.tick(c, *v as f64));
            let w = if channels > 4 && (c == 3 || c == 4) {
                1.41
            } else if channels > 3 && c == 3 {
                0.0
            } else {
                1.0
            };
            sum += w * y * y;
        }
        acc += sum;
        count += 1;
        if count == step {
            steps.push(acc / step as f64);
            acc = 0.0;
            count = 0;
        }
    }
    let lufs = |ms: f64| if ms > 0.0 { -0.691 + 10.0 * ms.log10() } else { f64::NEG_INFINITY };
    let window = |n: usize| -> Vec<f64> {
        if steps.len() < n {
            Vec::new()
        } else {
            (0..=steps.len() - n).map(|i| steps[i..i + n].iter().sum::<f64>() / n as f64).collect()
        }
    };
    let momentary = window(4);
    let short = window(30);
    let absolute: Vec<f64> = momentary.iter().copied().filter(|m| lufs(*m) > -70.0).collect();
    let integrated = if absolute.is_empty() {
        f64::NEG_INFINITY
    } else {
        let relative = lufs(absolute.iter().sum::<f64>() / absolute.len() as f64) - 10.0;
        let gated: Vec<f64> = absolute.iter().copied().filter(|m| lufs(*m) > relative).collect();
        if gated.is_empty() { f64::NEG_INFINITY } else { lufs(gated.iter().sum::<f64>() / gated.len() as f64) }
    };
    let range = {
        let mut st: Vec<f64> = short.iter().map(|m| lufs(*m)).filter(|l| *l > -70.0).collect();
        if st.is_empty() {
            0.0
        } else {
            let mean = lufs(short.iter().copied().filter(|m| lufs(*m) > -70.0).sum::<f64>() / st.len() as f64);
            st.retain(|l| *l > mean - 20.0);
            st.sort_by(|a, b| a.total_cmp(b));
            if st.len() < 2 {
                0.0
            } else {
                st[((st.len() - 1) as f64 * 0.95) as usize] - st[((st.len() - 1) as f64 * 0.10) as usize]
            }
        }
    };
    let sample_peak = audio.iter().fold(0.0f64, |m, v| m.max((*v as f64).abs()));
    let true_peak = true_peak(audio, channels).max(sample_peak);
    Loudness {
        integrated,
        short_term_max: short.iter().map(|m| lufs(*m)).fold(f64::NEG_INFINITY, f64::max),
        momentary_max: momentary.iter().map(|m| lufs(*m)).fold(f64::NEG_INFINITY, f64::max),
        range,
        true_peak: gain_to_db(true_peak),
        sample_peak: gain_to_db(sample_peak),
    }
}

/// Scales audio to an integrated loudness target, then limits so the true peak stays under `peak_db`.
pub fn normalize_loudness(
    audio: &mut [f32],
    channels: usize,
    sample_rate: f64,
    target_lufs: f64,
    peak_db: f64,
) -> Loudness {
    let before = loudness(audio, channels, sample_rate);
    if before.integrated.is_finite() {
        let g = db_to_gain(target_lufs - before.integrated) as f32;
        audio.iter_mut().for_each(|v| *v *= g);
        limit(audio, channels, sample_rate, peak_db - 0.3, 50.0);
    }
    loudness(audio, channels, sample_rate)
}

/// ----------------------------------------------------------------------------------------------------------------
/// Spectral tools.
/// An in-place radix-2 complex FFT; `inverse` scales by 1/n.
pub fn fft(re: &mut [f64], im: &mut [f64], inverse: bool) {
    let n = re.len();
    debug_assert!(n.is_power_of_two() && im.len() == n);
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
    let mut len = 2;
    while len <= n {
        let angle = 2.0 * PI / len as f64 * if inverse { 1.0 } else { -1.0 };
        let (wr, wi) = (angle.cos(), angle.sin());
        for start in (0..n).step_by(len) {
            let (mut cr, mut ci) = (1.0, 0.0);
            for k in 0..len / 2 {
                let (a, b) = (start + k, start + k + len / 2);
                let tr = re[b] * cr - im[b] * ci;
                let ti = re[b] * ci + im[b] * cr;
                re[b] = re[a] - tr;
                im[b] = im[a] - ti;
                re[a] += tr;
                im[a] += ti;
                let next = cr * wr - ci * wi;
                ci = cr * wi + ci * wr;
                cr = next;
            }
        }
        len <<= 1;
    }
    if inverse {
        re.iter_mut().for_each(|v| *v /= n as f64);
        im.iter_mut().for_each(|v| *v /= n as f64);
    }
}

const FRAME: usize = 2048;
const HOP: usize = 512;

fn hann() -> Vec<f64> {
    (0..FRAME).map(|i| 0.5 - 0.5 * (2.0 * PI * i as f64 / FRAME as f64).cos()).collect()
}

/// The average magnitude spectrum of a stretch of noise (a "noise print"), per channel.
pub fn noise_profile(noise: &[f32], channels: usize) -> Vec<Vec<f64>> {
    let channels = channels.max(1);
    let window = hann();
    let frames = noise.len() / channels;
    (0..channels)
        .map(|c| {
            let mut sum = vec![0.0f64; FRAME / 2 + 1];
            let mut n = 0;
            let mut start = 0;
            while start + FRAME <= frames {
                let mut re: Vec<f64> =
                    (0..FRAME).map(|i| noise[(start + i) * channels + c] as f64 * window[i]).collect();
                let mut im = vec![0.0; FRAME];
                fft(&mut re, &mut im, false);
                for (k, s) in sum.iter_mut().enumerate() {
                    *s += (re[k] * re[k] + im[k] * im[k]).sqrt();
                }
                n += 1;
                start += HOP;
            }
            sum.iter_mut().for_each(|s| *s /= n.max(1) as f64);
            sum
        })
        .collect()
}

/// Spectral noise reduction from a noise print: each bin is turned down by up to `reduction_db` where it is not
/// clearly above the noise (`sensitivity` times the print), with smoothing over time to avoid musical noise.
pub fn reduce_noise(audio: &mut [f32], channels: usize, profile: &[Vec<f64>], reduction_db: f64, sensitivity: f64) {
    let channels = channels.max(1);
    let window = hann();
    let frames = audio.len() / channels;
    let floor = db_to_gain(-reduction_db.abs());
    for c in 0..channels.min(profile.len()) {
        let input: Vec<f64> = (0..frames).map(|i| audio[i * channels + c] as f64).collect();
        let mut out = vec![0.0f64; frames + FRAME];
        let mut norm = vec![0.0f64; frames + FRAME];
        let mut previous = vec![1.0f64; FRAME / 2 + 1];
        let mut start: isize = -(FRAME as isize) + HOP as isize;
        while start < frames as isize {
            let mut re: Vec<f64> = (0..FRAME)
                .map(|i| {
                    let at = start + i as isize;
                    if at >= 0 && (at as usize) < frames { input[at as usize] * window[i] } else { 0.0 }
                })
                .collect();
            let mut im = vec![0.0; FRAME];
            fft(&mut re, &mut im, false);
            for k in 0..=FRAME / 2 {
                let mag = (re[k] * re[k] + im[k] * im[k]).sqrt();
                let noise = profile[c][k] * sensitivity;
                let target = if mag > noise { 1.0 - (noise / mag.max(1e-12)).powi(2) } else { 0.0 };
                let g = (0.6 * previous[k] + 0.4 * target.max(floor)).clamp(floor, 1.0);
                previous[k] = g;
                re[k] *= g;
                im[k] *= g;
                if k > 0 && k < FRAME / 2 {
                    re[FRAME - k] *= g;
                    im[FRAME - k] *= g;
                }
            }
            fft(&mut re, &mut im, true);
            for i in 0..FRAME {
                let at = start + i as isize;
                if at >= 0 && (at as usize) < frames {
                    out[at as usize] += re[i] * window[i];
                    norm[at as usize] += window[i] * window[i];
                }
            }
            start += HOP as isize;
        }
        for i in 0..frames {
            audio[i * channels + c] = if norm[i] > 1e-9 { (out[i] / norm[i]) as f32 } else { 0.0 };
        }
    }
}

/// Changes tempo by `factor` (2.0 is twice as fast) without changing pitch, by waveform-similarity overlap-add.
pub fn time_stretch(audio: &[f32], channels: usize, sample_rate: f64, factor: f64) -> Vec<f32> {
    let channels = channels.max(1);
    let factor = factor.clamp(0.25, 4.0);
    let frames = audio.len() / channels;
    if (factor - 1.0).abs() < 1e-6 || frames == 0 {
        return audio.to_vec();
    }
    let window = ((sample_rate * 0.04) as usize).max(64);
    let overlap = window / 2;
    let seek = ((sample_rate * 0.012) as usize).max(8);
    let out_frames = (frames as f64 / factor) as usize;
    let mut out = vec![0.0f32; (out_frames + window) * channels];
    let fade: Vec<f32> = (0..overlap).map(|i| (0.5 - 0.5 * (PI * i as f64 / overlap as f64).cos()) as f32).collect();
    let mono = |i: usize| -> f32 {
        if i < frames { audio[i * channels..(i + 1) * channels].iter().sum::<f32>() } else { 0.0 }
    };
    let mut written = 0usize;
    let mut previous = 0usize;
    while written + window < out_frames + window && written < out_frames {
        let nominal = (written as f64 * factor) as usize;
        // Find the input position near the nominal one whose start best continues what was written last.
        let mut best = nominal;
        if written > 0 {
            let mut score = f32::MIN;
            let lo = nominal.saturating_sub(seek);
            for candidate in lo..=(nominal + seek).min(frames.saturating_sub(1)) {
                let mut s = 0.0f32;
                for i in (0..overlap).step_by(4) {
                    s += mono(previous + window - overlap + i) * mono(candidate + i);
                }
                if s > score {
                    score = s;
                    best = candidate;
                }
            }
        }
        for i in 0..window {
            let src = best + i;
            if src >= frames {
                break;
            }
            let w = if written > 0 && i < overlap {
                fade[i]
            } else if i >= window - overlap {
                1.0 - fade[i - (window - overlap)]
            } else {
                1.0
            };
            for c in 0..channels {
                out[(written + i) * channels + c] += audio[src * channels + c] * w;
            }
        }
        previous = best;
        written += window - overlap;
    }
    out.truncate(out_frames * channels);
    out
}

/// ----------------------------------------------------------------------------------------------------------------
/// Editing helpers.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Curve {
    Linear,
    /// Equal power: a crossfade keeps constant loudness.
    EqualPower,
    /// Exponential, for natural-sounding fade outs.
    Exponential,
    /// An S curve.
    Smooth,
}

pub fn curve(kind: Curve, t: f64) -> f64 {
    let t = t.clamp(0.0, 1.0);
    match kind {
        Curve::Linear => t,
        Curve::EqualPower => (t * PI / 2.0).sin(),
        Curve::Exponential => t * t * t,
        Curve::Smooth => t * t * (3.0 - 2.0 * t),
    }
}

/// Fades the first `frames` frames in (or the last ones out).
pub fn fade(audio: &mut [f32], channels: usize, frames: usize, out: bool, kind: Curve) {
    let channels = channels.max(1);
    let total = audio.len() / channels;
    let n = frames.min(total);
    for i in 0..n {
        let index = if out { total - n + i } else { i };
        let t = if out { 1.0 - (i as f64 + 1.0) / n as f64 } else { i as f64 / n as f64 };
        let g = curve(kind, t) as f32;
        for c in 0..channels {
            audio[index * channels + c] *= g;
        }
    }
}

/// Mixes `source` into `target` starting at frame `at` with `gain` and stereo `pan` (-1 left .. 1 right, constant power).
pub fn mix_into(target: &mut [f32], source: &[f32], channels: usize, at: usize, gain: f32, pan: f32) {
    let channels = channels.max(1);
    let angle = (pan.clamp(-1.0, 1.0) + 1.0) * std::f32::consts::FRAC_PI_4;
    let (left, right) = (angle.cos() * std::f32::consts::SQRT_2, angle.sin() * std::f32::consts::SQRT_2);
    for (i, frame) in source.chunks(channels).enumerate() {
        let base = (at + i) * channels;
        if base + channels > target.len() {
            break;
        }
        for (c, v) in frame.iter().enumerate() {
            let p = if channels == 2 { if c == 0 { left } else { right } } else { 1.0 };
            target[base + c] += v * gain * p;
        }
    }
}

/// Peak envelope for drawing a waveform: `buckets` (min, max) pairs per channel.
pub fn peaks(audio: &[f32], channels: usize, buckets: usize) -> Vec<Vec<(f32, f32)>> {
    let channels = channels.max(1);
    let frames = audio.len() / channels;
    let buckets = buckets.max(1);
    (0..channels)
        .map(|c| {
            (0..buckets)
                .map(|b| {
                    let (lo, hi) =
                        (b * frames / buckets, ((b + 1) * frames / buckets).max(b * frames / buckets + 1).min(frames));
                    let mut mn = 0.0f32;
                    let mut mx = 0.0f32;
                    for i in lo..hi {
                        let v = audio[i * channels + c];
                        mn = mn.min(v);
                        mx = mx.max(v);
                    }
                    (mn, mx)
                })
                .collect()
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sine(freq: f64, rate: f64, seconds: f64, amplitude: f64, channels: usize) -> Vec<f32> {
        let n = (rate * seconds) as usize;
        (0..n)
            .flat_map(|i| std::iter::repeat_n((amplitude * (2.0 * PI * freq * i as f64 / rate).sin()) as f32, channels))
            .collect()
    }

    fn rms(a: &[f32]) -> f64 {
        (a.iter().map(|v| (*v as f64).powi(2)).sum::<f64>() / a.len().max(1) as f64).sqrt()
    }

    #[test]
    fn filters_shape_the_spectrum_as_designed() {
        let peak = Biquad::new(FilterKind::Peak, 48000.0, 1000.0, 1.0, 6.0, 1);
        assert!((peak.response_db(48000.0, 1000.0) - 6.0).abs() < 0.01);
        assert!(peak.response_db(48000.0, 100.0).abs() < 0.5);
        let low = Biquad::new(FilterKind::LowPass, 48000.0, 1000.0, std::f64::consts::FRAC_1_SQRT_2, 0.0, 1);
        assert!((low.response_db(48000.0, 1000.0) + 3.01).abs() < 0.05);
        assert!(low.response_db(48000.0, 10000.0) < -35.0);
        let shelf = Biquad::new(FilterKind::HighShelf, 48000.0, 3000.0, 0.707, -9.0, 1);
        assert!((shelf.response_db(48000.0, 20000.0) + 9.0).abs() < 0.5);
        // The processed signal agrees with the analytic response.
        let mut f = Biquad::new(FilterKind::Peak, 48000.0, 1000.0, 1.0, 6.0, 1);
        let mut x = sine(1000.0, 48000.0, 1.0, 0.1, 1);
        f.process(&mut x);
        let gain = 20.0 * (rms(&x[24000..]) / (0.1 / 2f64.sqrt())).log10();
        assert!((gain - 6.0).abs() < 0.05, "{gain}");
    }

    #[test]
    fn the_compressor_follows_its_curve_and_the_limiter_holds_the_ceiling() {
        let s = CompressorSettings {
            threshold_db: -20.0,
            ratio: 4.0,
            knee_db: 0.0,
            attack_ms: 1.0,
            release_ms: 50.0,
            makeup_db: 0.0,
            rms: false,
        };
        let mut x = sine(100.0, 48000.0, 1.0, 1.0, 2);
        compress(&mut x, 2, 48000.0, &s);
        let tail = &x[48000..];
        let peak = tail.iter().fold(0.0f32, |m, v| m.max(v.abs()));
        // A 0 dBFS peak 20 dB over a 4:1 threshold leaves at -20 + 5 = -15 dBFS.
        assert!((20.0 * (peak as f64).log10() + 15.0).abs() < 1.0, "{}", 20.0 * (peak as f64).log10());
        let mut y = sine(440.0, 48000.0, 0.5, 2.0, 2);
        limit(&mut y, 2, 48000.0, -1.0, 50.0);
        assert!(y.iter().all(|v| (*v as f64).abs() <= db_to_gain(-1.0) + 1e-6));
    }

    #[test]
    fn resampling_keeps_a_tone_clean() {
        let x = sine(1000.0, 44100.0, 0.5, 0.5, 1);
        let y = resample(&x, 1, 44100, 48000);
        assert_eq!(y.len(), 24000);
        let reference = sine(1000.0, 48000.0, 0.5, 0.5, 1);
        let mid = &y[4000..20000];
        let error: f64 = mid.iter().zip(&reference[4000..20000]).map(|(a, b)| ((*a - *b) as f64).powi(2)).sum::<f64>()
            / mid.len() as f64;
        let snr = 10.0 * ((0.125f64) / error).log10();
        assert!(snr > 80.0, "signal to noise {snr} dB");
    }

    #[test]
    fn loudness_matches_the_ebu_reference_tones() {
        // EBU Tech 3341: a 1 kHz stereo sine at -23 dBFS (peak) per channel reads -23 LUFS.
        let a = db_to_gain(-23.0);
        let x = sine(1000.0, 48000.0, 20.0, a, 2);
        let l = loudness(&x, 2, 48000.0);
        assert!((l.integrated + 23.0).abs() < 0.1, "{l:?}");
        assert!((l.sample_peak + 23.0).abs() < 0.01);
        let mut y = x.clone();
        let after = normalize_loudness(&mut y, 2, 48000.0, -14.0, -1.0);
        assert!((after.integrated + 14.0).abs() < 0.2, "{after:?}");
        assert!(after.true_peak <= -1.0 + 0.05, "{after:?}");
        assert!(loudness(&vec![0.0; 96000], 2, 48000.0).integrated.is_infinite());
    }

    #[test]
    fn noise_reduction_removes_hiss_and_keeps_the_tone() {
        let mut seed = 7u32;
        let mut noise = || {
            seed = seed.wrapping_mul(1664525).wrapping_add(1013904223);
            ((seed >> 8) as f32 / (1u32 << 24) as f32 - 0.5) * 0.1
        };
        let hiss: Vec<f32> = (0..48000).map(|_| noise()).collect();
        let tone = sine(440.0, 48000.0, 1.0, 0.3, 1);
        let mut noisy: Vec<f32> = tone.iter().map(|t| t + noise()).collect();
        let profile = noise_profile(&hiss, 1);
        reduce_noise(&mut noisy, 1, &profile, 24.0, 1.5);
        let residual: Vec<f32> = noisy.iter().zip(&tone).map(|(a, b)| a - b).collect();
        let before = 0.1 / 12f64.sqrt();
        let after = rms(&residual[4800..43200]);
        assert!(after < before * 0.5, "noise {before} -> {after}");
        assert!((rms(&noisy[4800..43200]) / rms(&tone[4800..43200]) - 1.0).abs() < 0.1);
    }

    #[test]
    fn time_stretch_changes_length_but_not_pitch() {
        let x = sine(440.0, 48000.0, 2.0, 0.5, 1);
        let y = time_stretch(&x, 1, 48000.0, 2.0);
        assert!((y.len() as f64 / 48000.0 - 1.0).abs() < 0.02);
        // Count zero crossings in the middle: the pitch stays at 440 Hz.
        let mid = &y[4800..43200];
        let crossings = mid.windows(2).filter(|w| w[0] <= 0.0 && w[1] > 0.0).count() as f64;
        let hz = crossings / (mid.len() as f64 / 48000.0);
        assert!((hz - 440.0).abs() < 8.0, "{hz}");
    }

    #[test]
    fn fft_round_trips() {
        let mut re: Vec<f64> = (0..64).map(|i| (i as f64 * 0.3).sin()).collect();
        let original = re.clone();
        let mut im = vec![0.0; 64];
        fft(&mut re, &mut im, false);
        fft(&mut re, &mut im, true);
        assert!(re.iter().zip(&original).all(|(a, b)| (a - b).abs() < 1e-12));
    }
}
