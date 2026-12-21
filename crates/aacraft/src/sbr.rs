//! HE-AAC encoder: an AAC-LC core at half the input rate plus spectral band replication (SBR) side information in a
//! fill element, so a decoder rebuilds the top of the spectrum from the core's low band.
//!
//! The input is low-passed and decimated by two for the core, while a 64-band QMF (the same bank a decoder analyses
//! with) measures the full-rate signal. Every 2048 input samples one SBR frame carries a spectral envelope per
//! band and a noise floor per noise band. Signalling is implicit (plain AAC-LC ADTS at the core rate), which every
//! HE-AAC decoder detects from the fill element.

use std::collections::VecDeque;

use crate::encoder::{EncoderConfig, FRAME_LEN, StreamEncoder};
use crate::sbr_bands::{HiLoTables, k0, k2, master_table};
use crate::sbr_huff::{SbrHuffContext, env_tables, noise_tables};
use crate::sbr_window::QMF_WINDOW;
use crate::{Error, Result};

/// Input samples per channel behind one ADTS frame (the core runs at half the rate).
const HOP: usize = 2 * FRAME_LEN;
/// 64-sample QMF slots per frame.
const SLOTS: usize = HOP / 64;
/// Taps of the decimation filter; odd so the delay is a whole number of samples.
const FIR_LEN: usize = 91;
const FIR_DELAY: usize = FIR_LEN / 2;
/// The SBR header repeats this often (in frames) so a decoder can join mid-stream.
const HEADER_EVERY: u64 = 16;

/// Packs bits MSB first.
struct Bits {
    bytes: Vec<u8>,
    n: usize,
}

impl Bits {
    fn put(&mut self, value: u32, count: u32) {
        for i in (0..count).rev() {
            if self.n.is_multiple_of(8) {
                self.bytes.push(0);
            }
            if (value >> i) & 1 == 1 {
                *self.bytes.last_mut().expect("pushed above") |= 0x80 >> (self.n % 8);
            }
            self.n += 1;
        }
    }
}

/// Cosine and sine of the QMF modulation `exp(i·π/128·(k+0.5)(2n+1))`, row-major `[k][n]`, shared by all channels.
struct Modulation {
    cos: Vec<f64>,
    sin: Vec<f64>,
}

impl Modulation {
    fn new() -> Self {
        let (mut cos, mut sin) = (Vec::with_capacity(64 * 128), Vec::with_capacity(64 * 128));
        for k in 0..64 {
            for n in 0..128 {
                let arg = std::f64::consts::PI / 128.0 * (k as f64 + 0.5) * (2.0 * n as f64 + 1.0);
                cos.push(arg.cos());
                sin.push(arg.sin());
            }
        }
        Modulation { cos, sin }
    }
}

/// The 64-band analysis bank of one channel: the last 640 input samples, newest first.
struct Qmf {
    x: Vec<f64>,
}

impl Qmf {
    /// Takes the next 64 samples (oldest first) and returns the squared magnitude of each band's complex sample.
    fn push_slot(&mut self, m: &Modulation, samples: &[f64]) -> [f64; 64] {
        self.x.copy_within(0..576, 64);
        for (n, s) in samples.iter().enumerate() {
            self.x[63 - n] = *s;
        }
        let mut u = [0.0f64; 128];
        for (n, un) in u.iter_mut().enumerate() {
            *un = (0..5).map(|j| self.x[n + 128 * j] * QMF_WINDOW[n + 128 * j]).sum();
        }
        let mut out = [0.0f64; 64];
        for (k, o) in out.iter_mut().enumerate() {
            let (c, s) = (&m.cos[k * 128..(k + 1) * 128], &m.sin[k * 128..(k + 1) * 128]);
            let (re, im) = u.iter().enumerate().fold((0.0, 0.0), |(re, im), (n, v)| (re + v * c[n], im + v * s[n]));
            *o = re * re + im * im;
        }
        out
    }
}

/// One channel's coded SBR side info for a frame: bit strings ready to write, in coding order.
struct Chan {
    /// Envelopes in the frame (1 or 2, equal length, high resolution).
    le: usize,
    df_env: Vec<bool>,
    df_noise: Vec<bool>,
    env: Vec<Vec<(u32, u32)>>,
    noise: Vec<Vec<(u32, u32)>>,
}

/// What a decoder holds of the previous frame, needed to code in the time direction.
#[derive(Default, Clone)]
struct Past {
    /// Last envelope as decoded and whether it used the 3 dB step.
    env: Option<(Vec<i32>, bool)>,
    noise: Option<Vec<i32>>,
}

/// Streaming HE-AAC encoder: one ADTS frame per 2048 input samples per channel (mono or stereo).
pub struct SbrEncoder {
    config: EncoderConfig,
    core: StreamEncoder,
    bands: HiLoTables,
    start_freq: u8,
    stop_freq: u8,
    fir: Vec<f64>,
    modu: Modulation,
    /// Per channel: the last `FIR_LEN - 1` input samples, the `FIR_DELAY` samples of the delay line, the delayed hops
    /// waiting for their core frame, the QMF and what the decoder remembers.
    hist: Vec<Vec<f64>>,
    delay: Vec<Vec<f64>>,
    queue: Vec<VecDeque<Vec<f64>>>,
    qmf: Vec<Qmf>,
    past: Vec<Past>,
    frame: u64,
}

impl SbrEncoder {
    /// Builds an encoder for one or two channels at a rate whose half is an ADTS rate (16000, 22050, 24000, 32000,
    /// 44100, 48000, 64000, 88200 or 96000 Hz). `bitrate` is the whole stream; the SBR payload comes off the core's share.
    pub fn new(config: EncoderConfig) -> Result<Self> {
        if !(1..=2).contains(&config.channels) || !config.sample_rate.is_multiple_of(2) {
            return Err(Error::EncoderInvalidConfig);
        }
        let fs_sbr = config.sample_rate;
        // Cross over near 45% of the core band and replicate up to QMF band 43 (about 67% of the range): ffmpeg's decoder rejects 37 or more replicated bands.
        let start = (0..16u8).find(|&i| k0(fs_sbr, i).is_ok_and(|k| k >= 14)).ok_or(Error::EncoderInvalidConfig)?;
        let k0v = k0(fs_sbr, start).map_err(|_| Error::EncoderInvalidConfig)?;
        let stop = (0..14u8).find(|&i| k2(fs_sbr, i, k0v).is_ok_and(|k| k >= 43)).unwrap_or(13);
        let k2v = k2(fs_sbr, stop, k0v).map_err(|_| Error::EncoderInvalidConfig)?;
        let master = master_table(k0v, k2v, 2, true).map_err(|_| Error::EncoderInvalidConfig)?;
        let bands = HiLoTables::derive(&master, 0, 2).map_err(|_| Error::EncoderInvalidConfig)?;
        let core = StreamEncoder::new(EncoderConfig { sample_rate: config.sample_rate / 2, ..config })?;
        // Blackman-windowed sinc, -6 dB at 0.2 of the input rate so the core band stays alias-free below 0.25.
        let mut fir: Vec<f64> = (0..FIR_LEN)
            .map(|i| {
                let t = i as f64 - FIR_DELAY as f64;
                let sinc = if t == 0.0 {
                    0.4
                } else {
                    (2.0 * std::f64::consts::PI * 0.2 * t).sin() / (std::f64::consts::PI * t)
                };
                let a = 2.0 * std::f64::consts::PI * i as f64 / (FIR_LEN - 1) as f64;
                sinc * (0.42 - 0.5 * a.cos() + 0.08 * (2.0 * a).cos())
            })
            .collect();
        let sum: f64 = fir.iter().sum();
        fir.iter_mut().for_each(|h| *h /= sum);
        let ch = config.channels as usize;
        Ok(SbrEncoder {
            config,
            core,
            bands,
            start_freq: start,
            stop_freq: stop,
            fir,
            modu: Modulation::new(),
            hist: vec![vec![0.0; FIR_LEN - 1]; ch],
            delay: vec![vec![0.0; FIR_DELAY]; ch],
            queue: vec![VecDeque::new(); ch],
            qmf: (0..ch).map(|_| Qmf { x: vec![0.0; 640] }).collect(),
            past: vec![Past::default(); ch],
            frame: 0,
        })
    }

    /// The configuration this encoder was built with (the full input rate).
    pub fn config(&self) -> &EncoderConfig {
        &self.config
    }

    /// Encodes one hop of at most 2048 interleaved samples per channel (a short last hop is padded with silence).
    pub fn encode_frame(&mut self, interleaved: &[i16]) -> Result<Vec<u8>> {
        let ch = self.config.channels as usize;
        if interleaved.len() > HOP * ch || !interleaved.len().is_multiple_of(ch) {
            return Err(Error::EncoderInvalidConfig);
        }
        let n = interleaved.len() / ch;
        let mut core_pcm = vec![0i16; FRAME_LEN * ch];
        let mut powers: Vec<Vec<[f64; 64]>> = Vec::with_capacity(ch);
        for c in 0..ch {
            let mut hop = vec![0.0; HOP];
            for (i, h) in hop.iter_mut().take(n).enumerate() {
                *h = f64::from(interleaved[i * ch + c]);
            }
            // Low-pass and keep every second sample for the core; y[2m] is the input delayed by FIR_DELAY.
            let mut ext = std::mem::take(&mut self.hist[c]);
            ext.extend_from_slice(&hop);
            for m in 0..FRAME_LEN {
                let at = 2 * m + FIR_LEN - 1;
                let y: f64 = self.fir.iter().enumerate().map(|(i, h)| h * ext[at - i]).sum();
                core_pcm[m * ch + c] = y.round().clamp(-32768.0, 32767.0) as i16;
            }
            self.hist[c] = ext[HOP..].to_vec();
            // The QMF sees the input delayed the same way, and two hops later: the core's own delay is two frames, so
            // frame k decodes hop k-2 and its SBR data must describe that hop.
            let mut d = std::mem::take(&mut self.delay[c]);
            d.extend_from_slice(&hop);
            self.queue[c].push_back(d[..HOP].to_vec());
            self.delay[c] = d[HOP..].to_vec();
            let mut pw = vec![[0.0; 64]; SLOTS];
            if self.queue[c].len() == 3 {
                let h = self.queue[c].pop_front().expect("length checked");
                for (s, p) in pw.iter_mut().enumerate() {
                    *p = self.qmf[c].push_slot(&self.modu, &h[s * 64..(s + 1) * 64]);
                }
            }
            powers.push(pw);
        }
        let header = self.frame.is_multiple_of(HEADER_EVERY);
        let chans: Vec<Chan> = (0..ch).map(|c| self.analyse(c, &powers[c], header)).collect();
        let bits = self.payload(&chans, header);
        self.core.set_fill(bits.bytes, bits.n);
        self.frame += 1;
        self.core.encode_frame(&core_pcm)
    }

    /// Flushes the delay as two more frames (concatenated).
    pub fn finish(&mut self) -> Result<Vec<u8>> {
        let mut out = self.encode_frame(&[])?;
        out.extend_from_slice(&self.encode_frame(&[])?);
        Ok(out)
    }

    /// Encodes a whole interleaved buffer to an ADTS stream, including the flush frames.
    pub fn encode_all(&mut self, interleaved: &[i16]) -> Result<Vec<u8>> {
        let ch = self.config.channels as usize;
        if !interleaved.len().is_multiple_of(ch) {
            return Err(Error::EncoderInvalidConfig);
        }
        let mut out = Vec::new();
        let mut chunks = interleaved.chunks(HOP * ch);
        out.extend_from_slice(&self.encode_frame(chunks.next().unwrap_or(&[]))?);
        for chunk in chunks {
            out.extend_from_slice(&self.encode_frame(chunk)?);
        }
        out.extend_from_slice(&self.finish()?);
        Ok(out)
    }

    /// Measures one channel's frame and codes its envelopes and noise floors (FIXFIX grid with one or two envelopes).
    fn analyse(&mut self, c: usize, pw: &[[f64; 64]], force_freq: bool) -> Chan {
        let hi = &self.bands.f_table_high;
        let noise_edges = &self.bands.f_table_noise;
        let (kx, ke) = (hi[0] as usize, hi[hi.len() - 1] as usize);
        let cells = (16 * (ke - kx)) as f64;
        let sum = |a: usize, b: usize| -> f64 { pw[a..b].iter().map(|row| row[kx..ke].iter().sum::<f64>()).sum() };
        let (e0, e1) = (sum(0, 16), sum(16, 32));
        // A jump of 6 dB or more between the halves earns a second envelope (and with it the 3 dB step).
        let le = if e0.max(e1) > 4.0 * e0.min(e1).max(64.0 * cells) { 2 } else { 1 };
        let eff_amp = le > 1;
        let (a, max_e, start_bits) = if eff_amp { (1.0, 63, 6) } else { (2.0, 127, 7) };
        let ranges: Vec<(usize, usize)> = if le == 1 { vec![(0, 32)] } else { vec![(0, 16), (16, 32)] };

        let ctx = SbrHuffContext { coupling: false, ch: false, amp_res: eff_amp };
        let (env_t, env_f) = env_tables(ctx);
        let (noise_t, noise_f) = noise_tables(ctx);

        let prev_env =
            self.past[c].env.as_ref().filter(|(_, amp)| *amp == eff_amp && !force_freq).map(|(v, _)| v.as_slice());
        let prev_noise = self.past[c].noise.as_deref().filter(|_| !force_freq);

        let (mut df_env, mut env, mut last_env) = (Vec::new(), Vec::new(), prev_env.map(<[i32]>::to_vec));
        for &(s0, s1) in &ranges {
            let target: Vec<i32> = hi
                .windows(2)
                .map(|b| {
                    let (lo, up) = (b[0] as usize, b[1] as usize);
                    let mean = pw[s0..s1].iter().map(|row| row[lo..up].iter().sum::<f64>()).sum::<f64>()
                        / ((s1 - s0) * (up - lo)) as f64;
                    (a * (mean / 64.0).log2()).round().clamp(0.0, f64::from(max_e)) as i32
                })
                .collect();
            let (time, parts, decoded) = code_sequence(&target, last_env.as_deref(), start_bits, env_t, env_f, max_e);
            df_env.push(time);
            env.push(parts);
            last_env = Some(decoded);
        }
        let (mut df_noise, mut noise, mut last_noise) = (Vec::new(), Vec::new(), prev_noise.map(<[i32]>::to_vec));
        for &(s0, s1) in &ranges {
            let target: Vec<i32> = noise_edges
                .windows(2)
                .map(|b| {
                    let (lo, up) = (b[0] as usize, b[1] as usize);
                    noise_level(&pw[s0..s1], lo, up)
                })
                .collect();
            let (time, parts, decoded) = code_sequence(&target, last_noise.as_deref(), 5, noise_t, noise_f, 31);
            df_noise.push(time);
            noise.push(parts);
            last_noise = Some(decoded);
        }
        self.past[c] = Past { env: last_env.map(|v| (v, eff_amp)), noise: last_noise };
        Chan { le, df_env, df_noise, env, noise }
    }

    /// `sbr_extension_data()` for the frame: optional header, then a single channel or a channel pair element.
    fn payload(&self, chans: &[Chan], header: bool) -> Bits {
        let mut w = Bits { bytes: Vec::new(), n: 0 };
        w.put(u32::from(header), 1);
        if header {
            // bs_amp_res: 3 dB steps (a single envelope overrides it to 1.5 dB)
            w.put(1, 1);
            w.put(u32::from(self.start_freq), 4);
            w.put(u32::from(self.stop_freq), 4);
            // bs_xover_band
            w.put(0, 3);
            // reserved
            w.put(0, 2);
            // no extra header parts: default scale, noise bands, limiter and smoothing
            w.put(0, 2);
        }
        // bs_data_extra
        w.put(0, 1);
        if chans.len() == 2 {
            // bs_coupling
            w.put(0, 1);
        }
        for ch in chans {
            // FIXFIX
            w.put(0, 2);
            w.put(ch.le.trailing_zeros(), 2);
            // high frequency resolution
            w.put(1, 1);
        }
        for ch in chans {
            ch.df_env.iter().chain(&ch.df_noise).for_each(|&t| w.put(u32::from(t), 1));
        }
        for _ in chans {
            // No inverse filtering: the noise floor and envelope carry the rest.
            (0..self.bands.n_q()).for_each(|_| w.put(0, 2));
        }
        for ch in chans {
            ch.env.iter().flatten().for_each(|&(v, n)| w.put(v, n));
        }
        for ch in chans {
            ch.noise.iter().flatten().for_each(|&(v, n)| w.put(v, n));
        }
        for _ in chans {
            // bs_add_harmonic_flag
            w.put(0, 1);
        }
        // bs_extended_data
        w.put(0, 1);
        w
    }
}

/// Noise-floor value of one band over a run of QMF slots: the flatter the band's power across cells, the more of it is
/// noise and the larger the noise-to-tone ratio the decoder is told to add. Flatness 0.56 is complex Gaussian noise.
fn noise_level(pw: &[[f64; 64]], lo: usize, up: usize) -> i32 {
    let cells: Vec<f64> = pw.iter().flat_map(|row| row[lo..up].iter().map(|p| p + 1.0)).collect();
    let mean = cells.iter().sum::<f64>() / cells.len() as f64;
    let geo = (cells.iter().map(|p| p.ln()).sum::<f64>() / cells.len() as f64).exp();
    let noisy = (geo / mean / 0.56).clamp(0.0, 1.0);
    let ratio = noisy / (1.0 - noisy + 0.02);
    (6.0 - ratio.log2()).round().clamp(0.0, 30.0) as i32
}

/// Codes `target` in the cheaper of frequency or time direction (time only with a `prev` to difference against) and
/// returns the direction (true = time), the `(code, length)` parts to write and the values a decoder will rebuild.
/// A delta beyond the codebook's range is clamped, and later deltas follow the rebuilt value, not the target.
fn code_sequence(
    target: &[i32],
    prev: Option<&[i32]>,
    start_bits: u32,
    t: (&[(u8, u32)], i32),
    f: (&[(u8, u32)], i32),
    max_start: i32,
) -> (bool, Vec<(u32, u32)>, Vec<i32>) {
    let delta = |tab: &(&[(u8, u32)], i32), from: i32, to: i32| -> (i32, (u32, u32)) {
        let d = (to - from).clamp(-tab.1, tab.1);
        let (len, code) = tab.0[(d + tab.1) as usize];
        (d, (code, u32::from(len)))
    };
    let mut by_freq = vec![(target[0].clamp(0, max_start) as u32, start_bits)];
    let mut rebuilt_f = vec![target[0].clamp(0, max_start)];
    for &v in &target[1..] {
        let (d, part) = delta(&f, *rebuilt_f.last().expect("started above"), v);
        rebuilt_f.push(rebuilt_f[rebuilt_f.len() - 1] + d);
        by_freq.push(part);
    }
    let Some(prev) = prev else { return (false, by_freq, rebuilt_f) };
    let (mut by_time, mut rebuilt_t) = (Vec::new(), Vec::new());
    for (&v, &p) in target.iter().zip(prev) {
        let (d, part) = delta(&t, p, v);
        rebuilt_t.push(p + d);
        by_time.push(part);
    }
    let cost = |parts: &[(u32, u32)]| parts.iter().map(|p| p.1).sum::<u32>();
    if cost(&by_time) < cost(&by_freq) { (true, by_time, rebuilt_t) } else { (false, by_freq, rebuilt_f) }
}
