//! AAC-LC decoder (ISO/IEC 14496-3 raw data blocks, 1024- or 960-line frames): Huffman spectral data, scale factors,
//! pulse data, PNS, M/S and intensity stereo, Main profile prediction, LTP, coupling channels, TNS and the windowed IMDCT filter bank. Written from the standard; the
//! Huffman and band tables in `aactables.rs` come from oxideav-aac (MIT).
//!
//! SSR streams (object type 3) run through `aac_ssr.rs`. Not supported: channel layouts that need a program config element. SBR/PS data is skipped, so HE-AAC plays at the core rate.

use std::f64::consts::PI;
use std::sync::OnceLock;

use super::aac_ssr::{GainData, Ssr};

use crate::core::audio::{AudioSpec, Channels, GenericAudioBufferRef};
use crate::core::codecs::CodecInfo;
use crate::core::codecs::audio::{AudioCodecParameters, AudioDecoder, AudioDecoderOptions};
use crate::core::errors::{Error, Result};
use crate::core::formats::Packet;
use crate::impls::aactables::*;
use crate::impls::dct::Dct4;
use crate::impls::mp4::parse_asc;
use crate::impls::sbr::{self, IdSynEle};

/// Scalefactor bands the Main profile predictor covers, per sampling rate index.
const PRED_SFB_MAX: [usize; 12] = [33, 33, 38, 40, 40, 40, 41, 41, 37, 37, 37, 34];

const TNS_MAX_BANDS_LONG: [usize; 12] = [31, 31, 34, 40, 42, 51, 46, 46, 42, 42, 42, 39];
const TNS_MAX_BANDS_SHORT: [usize; 12] = [9, 9, 10, 14, 14, 14, 14, 14, 14, 14, 14, 14];

struct Huff {
    by_len: Vec<Vec<(u32, u16)>>,
}

impl Huff {
    fn build(table: impl Iterator<Item = (u8, u32)>) -> Huff {
        let mut by_len: Vec<Vec<(u32, u16)>> = vec![Vec::new(); 20];
        for (i, (len, code)) in table.enumerate() {
            if len > 0 {
                by_len[len as usize].push((code, i as u16));
            }
        }
        Huff { by_len }
    }
}

struct Tables {
    sf: Huff,
    spec: Vec<Huff>,
    pow43: Vec<f32>,
    /// Rising window halves: [shape][i], long (1024) and short (128).
    long: [Vec<f32>; 2],
    short: [Vec<f32>; 2],
    dct_long: Dct4,
    dct_short: Dct4,
}

fn bessel_i0(x: f64) -> f64 {
    let (mut sum, mut term) = (1.0, 1.0);
    for k in 1..60 {
        term *= (x / 2.0 / k as f64).powi(2);
        sum += term;
        if term < sum * 1e-18 {
            break;
        }
    }
    sum
}

pub(super) fn kbd(m: usize, alpha: f64) -> Vec<f32> {
    let k: Vec<f64> = (0..=m)
        .map(|j| bessel_i0(PI * alpha * (1.0 - (2.0 * j as f64 / m as f64 - 1.0).powi(2)).max(0.0).sqrt()))
        .collect();
    let total: f64 = k.iter().sum();
    let mut acc = 0.0;
    (0..m)
        .map(|n| {
            acc += k[n];
            (acc / total).sqrt() as f32
        })
        .collect()
}

fn tables() -> &'static Tables {
    static T: OnceLock<Tables> = OnceLock::new();
    T.get_or_init(|| build_tables(1024))
}

/// The filter bank tables of 960-line frames.
fn tables960() -> &'static Tables {
    static T: OnceLock<Tables> = OnceLock::new();
    T.get_or_init(|| build_tables(960))
}

fn build_tables(n: usize) -> Tables {
    {
        let cb: [&[(u8, u16)]; 11] =
            [&HCOD1, &HCOD2, &HCOD3, &HCOD4, &HCOD5, &HCOD6, &HCOD7, &HCOD8, &HCOD9, &HCOD10, &HCOD11];
        let sine = |m: usize| (0..m).map(|n| (PI / (2 * m) as f64 * (n as f64 + 0.5)).sin() as f32).collect::<Vec<_>>();
        Tables {
            sf: Huff::build(HCOD_SF.iter().copied()),
            spec: cb.iter().map(|t| Huff::build(t.iter().map(|&(l, c)| (l, c as u32)))).collect(),
            pow43: (0..8192).map(|i| (i as f64).powf(4.0 / 3.0) as f32).collect(),
            long: [sine(n), kbd(n, 4.0)],
            short: [sine(n / 8), kbd(n / 8, 6.0)],
            dct_long: Dct4::new(n),
            dct_short: Dct4::new(n / 8),
        }
    }
}

struct Bits<'a> {
    d: &'a [u8],
    pos: usize,
}

impl<'a> Bits<'a> {
    fn bit(&mut self) -> Result<u32> {
        let b = self.d.get(self.pos >> 3).ok_or(Error::DecodeError("aac: data ends early"))?;
        let v = (b >> (7 - (self.pos & 7))) as u32 & 1;
        self.pos += 1;
        Ok(v)
    }

    fn read(&mut self, n: u32) -> Result<u32> {
        let mut v = 0;
        for _ in 0..n {
            v = v << 1 | self.bit()?;
        }
        Ok(v)
    }

    fn huff(&mut self, h: &Huff) -> Result<usize> {
        let mut code = 0u32;
        for l in 1..20 {
            code = code << 1 | self.bit()?;
            if let Some(&(_, v)) = h.by_len[l].iter().find(|(c, _)| *c == code) {
                return Ok(v as usize);
            }
        }
        Err(Error::DecodeError("aac: bad Huffman code"))
    }

    fn align(&mut self) {
        self.pos = (self.pos + 7) & !7;
    }
}

/// Long term prediction side information of one channel (`ltp_data()`).
#[derive(Clone, Default)]
struct Ltp {
    lag: usize,
    coef: usize,
    /// `ltp_long_used` per scalefactor band.
    used: Vec<bool>,
}

/// The single-tap gains of Table 4.98.
const LTP_COEF: [f32; 8] = [0.570829, 0.696616, 0.813004, 0.911304, 0.984900, 1.067894, 1.194601, 1.369533];

#[derive(Clone, Default)]
struct Ics {
    /// LTP data for the channel, and for the second channel of a common-window pair.
    ltp: [Option<Ltp>; 2],
    /// 0 only long, 1 long start, 2 eight short, 3 long stop.
    seq: u8,
    shape: u8,
    max_sfb: usize,
    groups: Vec<usize>,
    /// Main profile: `prediction_used` per band (empty when the frame carries no predictor data) and the reset group
    /// (1 to 30, 0 for none).
    pred_used: Vec<bool>,
    pred_reset: usize,
}

impl Ics {
    fn short(&self) -> bool {
        self.seq == 2
    }
}

struct Filter {
    length: usize,
    order: usize,
    down: bool,
    lpc: Vec<f64>,
}

struct Chan {
    ics: Ics,
    x: Vec<f32>,
    cb: Vec<Vec<u8>>,
    /// Intensity positions (for cb 14/15 bands) are kept in `sf`.
    sf: Vec<Vec<i32>>,
    tns: Vec<Vec<Filter>>,
    ltp: Option<Ltp>,
    /// SSR gain control data, when the channel carries any.
    gc: Option<GainData>,
    /// Set once the Main profile predictor has already run on this channel.
    predicted: bool,
}

/// Extra per-channel filter bank slots, one per coupling channel instance tag.
const CCE_SLOTS: usize = 16;

/// `gain_element_scale` factors of Table 4.52.
const CCE_SCALE: [f32; 4] = [1.090_507_7, 1.189_207_1, std::f32::consts::SQRT_2, 2.0];

/// One coupling channel element: a spectrum that is mixed into other channels with per-band gains.
struct Cce {
    /// 0 before TNS, 1 after TNS, 3 independently switched (added after the inverse transform).
    point: u8,
    /// Per gain list: the target (channel element is a pair, instance tag, 0 left / 1 right / 2 none).
    targets: Vec<(bool, usize, u8)>,
    /// Gain per list, one value per (group, band) or a single value after the transform.
    gains: Vec<Vec<f32>>,
    chan: Chan,
    /// The spectrum before and after the coupling channel's own TNS, and its time signal for point 3.
    pre: Vec<f32>,
    post: Vec<f32>,
    time: Vec<f32>,
    slot: usize,
}

/// Gain of a cumulative gain-element value `t` (4.6.8.2).
fn cce_gain(sign: bool, t: i32, scale: f32) -> f32 {
    let (s, e) = if sign { (1 - 2 * (t & 1), t >> 1) } else { (1, t) };
    s as f32 * scale.powi(-e)
}

/// Backward-adaptive second-order lattice predictor of one spectral line (4.6.6): r0, r1, cor0, cor1, var0, var1.
type Pred = [f32; 6];
const PRED_INIT: Pred = [0.0, 0.0, 0.0, 0.0, 1.0, 1.0];

/// The predictor keeps only the upper 16 bits of each float, as the standard's reference arithmetic does.
fn f16_trunc(x: f32) -> f32 {
    f32::from_bits(x.to_bits() & 0xffff_0000)
}

fn f16_round(x: f32) -> f32 {
    f32::from_bits(x.to_bits().wrapping_add(0x8000) & 0xffff_0000)
}

fn f16_even(x: f32) -> f32 {
    let b = x.to_bits();
    f32::from_bits(b.wrapping_add(0x7fff + (b >> 16 & 1)) & 0xffff_0000)
}

/// One predictor step: returns the prediction and updates the state with the decoded value `x` (prediction added
/// when `enable` is set).
fn predict(p: &mut Pred, x: &mut f32, enable: bool) {
    const A: f32 = 0.953125;
    const ALPHA: f32 = 0.90625;
    let [r0, r1, cor0, cor1, var0, var1] = *p;
    let k1 = if var0 > 1.0 { cor0 * f16_even(A / var0) } else { 0.0 };
    let k2 = if var1 > 1.0 { cor1 * f16_even(A / var1) } else { 0.0 };
    if enable {
        *x += f16_round(k1 * r0 + k2 * r1);
    }
    let e0 = *x;
    let e1 = e0 - k1 * r0;
    p[3] = f16_trunc(ALPHA * cor1 + r1 * e1);
    p[5] = f16_trunc(ALPHA * var1 + 0.5 * (r1 * r1 + e1 * e1));
    p[2] = f16_trunc(ALPHA * cor0 + r0 * e0);
    p[4] = f16_trunc(ALPHA * var0 + 0.5 * (r0 * r0 + e0 * e0));
    p[1] = f16_trunc(A * (r0 - k1 * e0));
    p[0] = f16_trunc(A * e0);
}

pub struct AacDecoder {
    /// Main profile predictor state per channel and spectral line.
    pred: Vec<Vec<Pred>>,
    object: u32,
    /// Lines per frame: 1024, or 960 when the AudioSpecificConfig says so.
    n: usize,
    /// SSR synthesis state per channel slot (empty for the other profiles).
    ssr: Vec<Ssr>,
    /// Last 2048 decoded samples per channel, the history LTP predicts from.
    ltp_hist: Vec<Vec<f32>>,
    params: AudioCodecParameters,
    info: CodecInfo,
    spec: AudioSpec,
    rate_idx: usize,
    nch: usize,
    order: Vec<usize>,
    overlap: Vec<Vec<f32>>,
    prev_shape: Vec<u8>,
    rng: u32,
    out: Vec<f32>,
    /// One SBR decoder and last header per channel element (by order in the block), created when SBR data first
    /// shows up for it.
    sbr: Vec<Option<sbr::SbrDecoder>>,
    sbr_header: Vec<Option<sbr::SbrHeader>>,
    /// Set once the stream is known to carry SBR (explicit in the config, or implicit from a fill element): the
    /// output is then at twice the core rate.
    sbr_on: bool,
}

fn err<T>(m: &'static str) -> Result<T> {
    Err(Error::DecodeError(m))
}

impl AacDecoder {
    pub(crate) fn boxed(params: &AudioCodecParameters, _o: &AudioDecoderOptions) -> Result<Box<dyn AudioDecoder>> {
        let asc_bytes =
            params.extra_data.as_deref().ok_or(Error::Unsupported("aac: AudioSpecificConfig is required"))?;
        let asc = parse_asc(asc_bytes).ok_or(Error::Unsupported("aac: unsupported AudioSpecificConfig"))?;
        if !matches!(asc.object, 1 | 2 | 3 | 4 | 5 | 29) {
            return Err(Error::Unsupported("aac: only AAC Main/LC/SSR/LTP streams are supported"));
        }
        let rate_idx = crate::impls::mp4::AAC_RATES
            .iter()
            .position(|&r| r == asc.rate)
            .ok_or(Error::Unsupported("aac: unusual sample rate"))?;
        if rate_idx > 11 {
            return Err(Error::Unsupported("aac: 7350 Hz has no band table"));
        }
        let (order, nch) = channel_order(asc.channels);
        let info = CodecInfo { short_name: "aac", long_name: "Advanced Audio Coding", profiles: &[] };
        // Explicit signalling (object type 5 or 29) says up front that the output is at twice the core rate.
        let sbr_on = matches!(asc.object, 5 | 29);
        let spec = AudioSpec::new(if sbr_on { asc.rate * 2 } else { asc.rate }, Channels::for_count(nch));
        Ok(Box::new(AacDecoder {
            pred: vec![vec![PRED_INIT; 1024]; nch.max(1) + CCE_SLOTS],
            object: asc.object,
            n: if asc.frame960 { 960 } else { 1024 },
            ssr: if asc.object == 3 { vec![Ssr::new(); nch.max(1) + CCE_SLOTS] } else { Vec::new() },
            ltp_hist: vec![Vec::new(); nch.max(1) + CCE_SLOTS],
            params: params.clone(),
            info,
            spec,
            rate_idx,
            nch,
            order,
            overlap: vec![vec![0.0; if asc.frame960 { 960 } else { 1024 }]; nch.max(1) + CCE_SLOTS],
            prev_shape: vec![0; nch.max(1) + CCE_SLOTS],
            rng: 0x1234_5678,
            out: Vec::new(),
            sbr: Vec::new(),
            sbr_header: Vec::new(),
            sbr_on,
        }))
    }

    fn tables(&self) -> &'static Tables {
        if self.n == 960 { tables960() } else { tables() }
    }

    fn swb(&self, short: bool) -> &'static [u16] {
        match (short, self.n == 960) {
            (true, false) => SWB_OFFSET_SHORT_WINDOW[self.rate_idx],
            (false, false) => SWB_OFFSET_LONG_WINDOW[self.rate_idx],
            (true, true) => SWB_OFFSET_SHORT_120[self.rate_idx],
            (false, true) => SWB_OFFSET_LONG_960[self.rate_idx],
        }
    }

    fn read_ics_info(&self, b: &mut Bits, common: bool) -> Result<Ics> {
        b.read(1)?;
        let seq = b.read(2)? as u8;
        let shape = b.read(1)? as u8;
        let mut ics = Ics { seq, shape, ..Ics::default() };
        if seq == 2 {
            ics.max_sfb = b.read(4)? as usize;
            let grouping = b.read(7)?;
            let mut len = 1;
            for i in 0..7 {
                if grouping >> (6 - i) & 1 == 1 {
                    len += 1;
                } else {
                    ics.groups.push(len);
                    len = 1;
                }
            }
            ics.groups.push(len);
        } else {
            ics.max_sfb = b.read(6)? as usize;
            if b.read(1)? != 0 {
                if self.object == 1 {
                    if b.read(1)? != 0 {
                        ics.pred_reset = b.read(5)? as usize;
                    }
                    let n = ics.max_sfb.min(PRED_SFB_MAX[self.rate_idx]);
                    ics.pred_used = (0..n).map(|_| b.read(1).map(|v| v != 0)).collect::<Result<Vec<_>>>()?;
                } else if self.object != 4 {
                    return err("aac: predictor data in a profile without prediction");
                } else {
                    // ltp_data_present, then ltp_data(); a common window carries a second set for the other channel.
                    for slot in 0..1 + common as usize {
                        if b.read(1)? != 0 {
                            let lag = b.read(11)? as usize;
                            let coef = b.read(3)? as usize;
                            let used = (0..ics.max_sfb.min(40))
                                .map(|_| b.read(1).map(|v| v != 0))
                                .collect::<Result<Vec<_>>>()?;
                            ics.ltp[slot] = Some(Ltp { lag, coef, used });
                        }
                    }
                }
            }
            ics.groups.push(1);
        }
        if ics.max_sfb >= self.swb(ics.short()).len() {
            return err("aac: max_sfb is out of range");
        }
        Ok(ics)
    }

    fn read_channel(&mut self, b: &mut Bits, common: Option<&Ics>, which: usize) -> Result<Chan> {
        let t = tables();
        let global_gain = b.read(8)? as i32;
        let ics = match common {
            Some(i) => i.clone(),
            None => self.read_ics_info(b, false)?,
        };
        let short = ics.short();
        let swb = self.swb(short);
        let sect_bits = if short { 3 } else { 5 };
        let esc = (1 << sect_bits) - 1;
        let ng = ics.groups.len();
        // Sections.
        let mut cb = vec![vec![0u8; ics.max_sfb]; ng];
        for row in cb.iter_mut() {
            let mut k = 0;
            while k < ics.max_sfb {
                let c = b.read(4)? as u8;
                if c == 12 {
                    return err("aac: reserved codebook");
                }
                let mut len = 0;
                loop {
                    let inc = b.read(sect_bits)? as usize;
                    len += inc;
                    if inc != esc {
                        break;
                    }
                }
                if len == 0 || k + len > ics.max_sfb {
                    return err("aac: bad section length");
                }
                row[k..k + len].fill(c);
                k += len;
            }
        }
        // Scale factors.
        let mut sf = vec![vec![0i32; ics.max_sfb]; ng];
        let (mut cur, mut is_pos, mut noise, mut first_noise) = (global_gain, 0i32, global_gain - 90, true);
        for g in 0..ng {
            for s in 0..ics.max_sfb {
                sf[g][s] = match cb[g][s] {
                    0 => 0,
                    14 | 15 => {
                        is_pos += b.huff(&t.sf)? as i32 - 60;
                        is_pos
                    }
                    13 => {
                        let d = if first_noise {
                            first_noise = false;
                            b.read(9)? as i32 - 256
                        } else {
                            b.huff(&t.sf)? as i32 - 60
                        };
                        noise += d;
                        noise
                    }
                    _ => {
                        cur += b.huff(&t.sf)? as i32 - 60;
                        cur
                    }
                };
            }
        }
        // Pulse data.
        let mut pulses = Vec::new();
        if b.read(1)? != 0 {
            if short {
                return err("aac: pulse data in a short window");
            }
            let n = b.read(2)? as usize + 1;
            let start = b.read(6)? as usize;
            if start >= swb.len() {
                return err("aac: pulse start band is out of range");
            }
            let mut k = swb[start] as usize;
            for _ in 0..n {
                k += b.read(5)? as usize;
                pulses.push((k, b.read(4)? as i32));
            }
        }
        // TNS.
        let mut tns: Vec<Vec<Filter>> = Vec::new();
        if b.read(1)? != 0 {
            for _ in 0..if short { 8 } else { 1 } {
                let n_filt = b.read(if short { 1 } else { 2 })? as usize;
                let mut filters = Vec::new();
                if n_filt > 0 {
                    let res_bits = 3 + b.read(1)?;
                    for _ in 0..n_filt {
                        let length = b.read(if short { 4 } else { 6 })? as usize;
                        let order = b.read(if short { 3 } else { 5 })? as usize;
                        let (mut down, mut coefs) = (false, Vec::new());
                        if order > 0 {
                            down = b.read(1)? != 0;
                            let compress = b.read(1)?;
                            let n = res_bits - compress;
                            for _ in 0..order {
                                let raw = b.read(n)? as i32;
                                let v = if raw >= 1 << (n - 1) { raw - (1 << n) } else { raw };
                                let iq =
                                    (((1 << (res_bits - 1)) as f64) + if v >= 0 { -0.5 } else { 0.5 }) / (PI / 2.0);
                                coefs.push((v as f64 / iq).sin());
                            }
                        }
                        filters.push(Filter { length, order, down, lpc: lpc_from_par(&coefs) });
                    }
                }
                tns.push(filters);
            }
        }
        let gc = if b.read(1)? != 0 {
            if self.object != 3 {
                return Err(Error::Unsupported("aac: gain control outside the SSR profile"));
            }
            Some(read_gain(b, ics.seq)?)
        } else {
            None
        };
        // Spectral data.
        let mut q = vec![0i32; self.n];
        let mut first_win = 0;
        #[allow(clippy::needless_range_loop)]
        for g in 0..ng {
            for s in 0..ics.max_sfb {
                let c = cb[g][s] as usize;
                if c == 0 || c >= 13 {
                    continue;
                }
                let (lo, hi) = (swb[s] as usize, swb[s + 1] as usize);
                for w in 0..ics.groups[g] {
                    let base = (first_win + w) * if short { self.n / 8 } else { 0 };
                    read_spectrum(b, &t.spec[c - 1], c, &mut q[base + lo..base + hi])?;
                }
            }
            first_win += ics.groups[g];
        }
        for (k, amp) in pulses {
            if k < self.n {
                q[k] += if q[k] > 0 { amp } else { -amp };
            }
        }
        // Inverse quantization and noise substitution.
        let mut x = vec![0f32; self.n];
        let mut first_win = 0;
        for g in 0..ng {
            for s in 0..ics.max_sfb {
                let c = cb[g][s];
                let (lo, hi) = (swb[s] as usize, swb[s + 1] as usize);
                for w in 0..ics.groups[g] {
                    let base = (first_win + w) * if short { self.n / 8 } else { 0 };
                    let band = &mut x[base + lo..base + hi];
                    match c {
                        0 | 14 | 15 => {}
                        13 => {
                            let mut e = 0f64;
                            let len = band.len() as f64;
                            for v in band.iter_mut() {
                                self.rng = self.rng.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
                                let r = (self.rng as i32) as f64 / (len * 2_147_483_648.0);
                                *v = r as f32;
                                e += r * r;
                            }
                            let scale = (1.0 / e.max(1e-30).sqrt() * 2f64.powf(0.25 * sf[g][s] as f64)) as f32;
                            band.iter_mut().for_each(|v| *v *= scale);
                        }
                        _ => {
                            let gain = 2f64.powf(0.25 * (sf[g][s] - 100) as f64) as f32;
                            for (v, &qv) in band.iter_mut().zip(&q[base + lo..base + hi]) {
                                let m = qv.unsigned_abs() as usize;
                                let p = if m < t.pow43.len() { t.pow43[m] } else { (m as f64).powf(4.0 / 3.0) as f32 };
                                *v = if qv < 0 { -p } else { p } * gain;
                            }
                        }
                    }
                }
            }
            first_win += ics.groups[g];
        }
        let ltp = ics.ltp[which.min(1)].clone();
        Ok(Chan { ics, x, cb, sf, tns, ltp, gc, predicted: false })
    }

    /// Main profile prediction (4.6.6) of one channel; long windows predict the coded lines and adapt on all lines of
    /// the covered bands, a short window frame resets every predictor.
    fn predict(&mut self, ch: usize, c: &mut Chan) {
        c.predicted = true;
        let (swb, max) = (self.swb(false), PRED_SFB_MAX[self.rate_idx]);
        let st = &mut self.pred[ch];
        if c.ics.short() {
            st.fill(PRED_INIT);
            return;
        }
        let on = !c.ics.pred_used.is_empty();
        for sfb in 0..max.min(swb.len() - 1) {
            let enable = on && c.ics.pred_used.get(sfb).copied().unwrap_or(false);
            #[allow(clippy::needless_range_loop)]
            for k in swb[sfb] as usize..(swb[sfb + 1] as usize).min(self.n) {
                predict(&mut st[k], &mut c.x[k], enable);
            }
        }
        if c.ics.pred_reset > 0 {
            for k in (c.ics.pred_reset - 1..self.n).step_by(30) {
                st[k] = PRED_INIT;
            }
        }
    }

    /// M/S (`intensity` false) or intensity (true) stereo for a channel pair sharing one window layout; the
    /// predictor runs between the two.
    fn stereo(&self, l: &mut Chan, r: &mut Chan, ms: &[Vec<bool>], intensity: bool) {
        let swb = self.swb(l.ics.short());
        let short = l.ics.short();
        let mut first_win = 0;
        for g in 0..l.ics.groups.len() {
            for s in 0..l.ics.max_sfb {
                let (lo, hi) = (swb[s] as usize, swb[s + 1] as usize);
                let c1 = r.cb[g][s];
                let used = ms.get(g).and_then(|row| row.get(s)).copied().unwrap_or(false);
                for w in 0..l.ics.groups[g] {
                    let base = (first_win + w) * if short { self.n / 8 } else { 0 };
                    if intensity {
                        if c1 != 14 && c1 != 15 {
                            continue;
                        }
                        let sign = if (c1 == 15) != used { 1.0 } else { -1.0 };
                        let scale = sign * 0.5f64.powf(0.25 * r.sf[g][s] as f64) as f32;
                        for i in base + lo..base + hi {
                            r.x[i] = l.x[i] * scale;
                        }
                    } else if used && l.cb[g][s] < 13 && c1 < 13 {
                        for i in base + lo..base + hi {
                            let (m, sd) = (l.x[i], r.x[i]);
                            l.x[i] = m + sd;
                            r.x[i] = m - sd;
                        }
                    }
                }
            }
            first_win += l.ics.groups[g];
        }
    }

    /// Long-term prediction (ISO/IEC 14496-3 4.6.7): predicts the frame from the decoded past, transforms the
    /// prediction like the encoder did and adds it to the bands that were coded against it.
    fn apply_ltp(&self, ch: usize, c: &mut Chan) {
        let Some(ltp) = c.ltp.as_ref().filter(|l| l.used.iter().any(|&u| u) && !c.ics.short()) else { return };
        let t = self.tables();
        let n = self.n;
        let (cur, prev) = (c.ics.shape as usize, self.prev_shape[ch] as usize);
        let hist = &self.ltp_hist[ch];
        let tail = &self.overlap[ch];
        let gain = LTP_COEF[ltp.coef & 7];
        // x_rec(j): the decoded past for j < 0, the aliased half window of the last frame for 0 <= j < 1024, else 0.
        let rec = |j: isize| -> f32 {
            if j < 0 {
                hist.len().checked_add_signed(j).map_or(0.0, |i| hist[i])
            } else if j < n as isize {
                tail[j as usize]
            } else {
                0.0
            }
        };
        let z: Vec<f32> = (0..2 * n)
            .map(|i| gain * rec(i as isize - ltp.lag as isize) * long_window(t, n, c.ics.seq, prev, cur, i))
            .collect();
        let mut est = t.dct_long.mdct(&z, 2.0);
        self.tns_analysis(c, &mut est);
        let swb = self.swb(false);
        for sfb in (0..ltp.used.len()).filter(|&i| ltp.used[i]) {
            let (a, b) = (swb[sfb] as usize, swb[sfb + 1] as usize);
            #[allow(clippy::needless_range_loop)]
            for k in a..b.min(n) {
                c.x[k] += est[k];
            }
        }
    }

    /// The TNS filters run forward (all-zero) over a predicted spectrum, as the encoder filtered it.
    fn tns_analysis(&self, c: &Chan, x: &mut [f32]) {
        let Some(filters) = c.tns.first() else { return };
        let swb = self.swb(false);
        let max_bands = TNS_MAX_BANDS_LONG[self.rate_idx];
        let num_swb = swb.len() - 1;
        let mut bottom = num_swb;
        for f in filters {
            let top = bottom;
            bottom = top.saturating_sub(f.length);
            let start = swb[bottom.min(max_bands).min(c.ics.max_sfb)] as usize;
            let end = swb[top.min(max_bands).min(c.ics.max_sfb)] as usize;
            let order = f.order.min(12);
            if end <= start || order == 0 {
                continue;
            }
            let src: Vec<f32> = x[start..end].to_vec();
            let n = end - start;
            for i in 0..n {
                let at = |p: usize| if f.down { src[n - 1 - p] } else { src[p] };
                let mut y = at(i) as f64;
                for j in 0..order.min(i) {
                    y += at(i - 1 - j) as f64 * f.lpc[j + 1];
                }
                let idx = if f.down { end - 1 - i } else { start + i };
                x[idx] = y as f32;
            }
        }
    }

    fn apply_tns(&self, c: &mut Chan) {
        if c.tns.is_empty() {
            return;
        }
        let short = c.ics.short();
        let swb = self.swb(short);
        let max_bands = if short { TNS_MAX_BANDS_SHORT[self.rate_idx] } else { TNS_MAX_BANDS_LONG[self.rate_idx] };
        let max_order = if short { 7 } else { 12 };
        let num_swb = swb.len() - 1;
        for (w, filters) in c.tns.iter().enumerate() {
            let base = if short { w * (self.n / 8) } else { 0 };
            let mut bottom = num_swb;
            for f in filters {
                let top = bottom;
                bottom = top.saturating_sub(f.length);
                let start = swb[bottom.min(max_bands).min(c.ics.max_sfb)] as usize;
                let end = swb[top.min(max_bands).min(c.ics.max_sfb)] as usize;
                let order = f.order.min(max_order);
                if end <= start || order == 0 {
                    continue;
                }
                let mut state = vec![0f64; order];
                let n = end - start;
                for i in 0..n {
                    let idx = if f.down { base + end - 1 - i } else { base + start + i };
                    let mut y = c.x[idx] as f64;
                    #[allow(clippy::needless_range_loop)]
                    for j in 0..order.min(i) {
                        y -= state[j] * f.lpc[j + 1];
                    }
                    state.rotate_right(1);
                    state[0] = y;
                    c.x[idx] = y as f32;
                }
            }
        }
    }

    /// Windowing, IMDCT and overlap-add for one channel; returns 1024 PCM samples.
    fn filterbank(&mut self, ch: usize, c: &Chan) -> Vec<f32> {
        let t = self.tables();
        let (n, sn) = (self.n, self.n / 8);
        let mid = (n - sn) / 2;
        let cur = c.ics.shape as usize;
        let prev = self.prev_shape[ch] as usize;
        let sw = |shape: usize, i: usize| t.short[shape][i];
        if self.object == 3 {
            let mut out = vec![0f32; 1024];
            self.ssr[ch].synth(&c.x, c.ics.seq, cur, prev, c.gc.as_ref().unwrap_or(&Vec::new()), &mut out);
            self.prev_shape[ch] = c.ics.shape;
            return out;
        }
        let mut buf = vec![0f32; 2 * n];
        match c.ics.seq {
            2 => {
                for w in 0..8 {
                    let y = t.dct_short.imdct(&c.x[w * sn..w * sn + sn], 1.0 / sn as f64);
                    let left = if w == 0 { prev } else { cur };
                    for k in 0..2 * sn {
                        let win = if k < sn { sw(left, k) } else { sw(cur, 2 * sn - 1 - k) };
                        buf[mid + sn * w + k] += y[k] * win;
                    }
                }
            }
            seq => {
                let y = t.dct_long.imdct(&c.x, 1.0 / n as f64);
                for k in 0..2 * n {
                    buf[k] = y[k] * long_window(t, n, seq, prev, cur, k);
                }
            }
        }
        self.prev_shape[ch] = c.ics.shape;
        let ov = &mut self.overlap[ch];
        let out: Vec<f32> = (0..n).map(|i| buf[i] + ov[i]).collect();
        ov.copy_from_slice(&buf[n..]);
        if self.object == 4 {
            let h = &mut self.ltp_hist[ch];
            h.extend_from_slice(&out);
            if h.len() > 2 * n {
                h.drain(..h.len() - 2 * n);
            }
        }
        out
    }

    fn decode_block(&mut self, data: &[u8]) -> Result<()> {
        let mut b = Bits { d: data, pos: 0 };
        let mut pcm: Vec<Vec<f32>> = Vec::new();
        // Decoded spectra wait here until the whole block is read, because a coupling channel may follow its targets.
        let mut chs: Vec<Chan> = Vec::new();
        // (is a pair, instance tag, first channel) per single or pair element, to route coupling channels.
        let mut meta: Vec<(bool, usize, usize)> = Vec::new();
        let mut cces: Vec<Cce> = Vec::new();
        // Channel elements in the order they came: (kind, first channel, channel count), and the SBR data that
        // followed each one in a fill element.
        let mut elems: Vec<(IdSynEle, usize, usize)> = Vec::new();
        let mut sbr_data: Vec<(usize, sbr::SbrExtensionData)> = Vec::new();
        loop {
            let id = b.read(3)?;
            match id {
                0 | 3 => {
                    let tag = b.read(4)? as usize;
                    elems.push((IdSynEle::from_bits(id as u8), chs.len(), 1));
                    if id == 0 {
                        meta.push((false, tag, chs.len()));
                    }
                    let c = self.read_channel(&mut b, None, 0)?;
                    chs.push(c);
                }
                1 => {
                    let tag = b.read(4)? as usize;
                    elems.push((IdSynEle::Cpe, chs.len(), 2));
                    meta.push((true, tag, chs.len()));
                    let common = b.read(1)? != 0;
                    let (mut l, mut r);
                    if common {
                        let ics = self.read_ics_info(&mut b, true)?;
                        let mode = b.read(2)?;
                        let mut ms: Vec<Vec<bool>> = vec![vec![mode == 2; ics.max_sfb]; ics.groups.len()];
                        if mode == 1 {
                            for row in ms.iter_mut() {
                                for v in row.iter_mut() {
                                    *v = b.read(1)? != 0;
                                }
                            }
                        } else if mode == 3 {
                            return err("aac: reserved ms_mask_present");
                        }
                        l = self.read_channel(&mut b, Some(&ics), 0)?;
                        r = self.read_channel(&mut b, Some(&ics), 1)?;
                        if mode != 0 {
                            self.stereo(&mut l, &mut r, &ms, false);
                        }
                        if self.object == 1 {
                            // Prediction sits between M/S and intensity stereo.
                            let at = chs.len();
                            self.predict(at, &mut l);
                            self.predict(at + 1, &mut r);
                        }
                        if r.cb.iter().flatten().any(|&c| c == 14 || c == 15) {
                            self.stereo(&mut l, &mut r, &ms, true);
                        }
                    } else {
                        l = self.read_channel(&mut b, None, 0)?;
                        r = self.read_channel(&mut b, None, 0)?;
                    }
                    chs.push(l);
                    chs.push(r);
                }
                2 => {
                    let tag = b.read(4)? as usize;
                    let ind_sw = b.read(1)? != 0;
                    let n = b.read(3)? as usize;
                    let mut targets = Vec::new();
                    for _ in 0..=n {
                        let cpe = b.read(1)? != 0;
                        let t = b.read(4)? as usize;
                        if cpe {
                            let (l, r) = (b.read(1)? != 0, b.read(1)? != 0);
                            if l {
                                targets.push((true, t, 0));
                            }
                            if r {
                                targets.push((true, t, 1));
                            }
                            if !l && !r {
                                targets.push((true, t, 2));
                            }
                        } else {
                            targets.push((false, t, 0));
                        }
                    }
                    let domain = b.read(1)? as u8;
                    let sign = b.read(1)? != 0;
                    let scale = CCE_SCALE[b.read(2)? as usize];
                    let point = if ind_sw { 3 } else { domain };
                    let chan = self.read_channel(&mut b, None, 0)?;
                    let sf = &tables().sf;
                    let mut gains = Vec::new();
                    for i in 0..targets.len() {
                        let bands = chan.cb.iter().map(Vec::len).sum::<usize>();
                        let mut cache = 1.0;
                        let mut list = vec![1.0; if point == 3 { 1 } else { bands }];
                        if i > 0 {
                            let cge = point == 3 || b.read(1)? != 0;
                            let mut acc = 0;
                            if cge {
                                acc = b.huff(sf)? as i32 - 60;
                                cache = cce_gain(sign, acc, scale);
                            }
                            if point == 3 {
                                list[0] = cache;
                            } else {
                                let mut at = 0;
                                for row in &chan.cb {
                                    for &cb in row {
                                        if !cge && cb != 0 {
                                            let t = b.huff(sf)? as i32 - 60;
                                            if t != 0 {
                                                acc += t;
                                                cache = cce_gain(sign, acc, scale);
                                            }
                                        }
                                        list[at] = cache;
                                        at += 1;
                                    }
                                }
                            }
                        }
                        gains.push(list);
                    }
                    cces.push(Cce {
                        point,
                        targets,
                        gains,
                        chan,
                        pre: Vec::new(),
                        post: Vec::new(),
                        time: Vec::new(),
                        slot: self.nch.max(1) + tag,
                    });
                }
                4 => {
                    b.read(4)?;
                    let align = b.read(1)?;
                    let mut n = b.read(8)? as usize;
                    if n == 255 {
                        n += b.read(8)? as usize;
                    }
                    if align != 0 {
                        b.align();
                    }
                    b.pos += n * 8;
                }
                5 => skip_pce(&mut b)?,
                6 => {
                    let mut n = b.read(4)? as usize;
                    if n == 15 {
                        n += b.read(8)? as usize - 1;
                    }
                    let start = b.pos;
                    // extension_type 13 and 14 carry SBR data for the channel element just before.
                    if n > 0 && start + n * 8 <= data.len() * 8 {
                        let kind = b.read(4)?;
                        if let (13 | 14, Some(&(id, ..))) = (kind, elems.last())
                            && matches!(id, IdSynEle::Sce | IdSynEle::Cpe)
                        {
                            let payload = bit_slice(data, start + 4, n * 8 - 4);
                            let at = elems.len() - 1;
                            let prev = self.sbr_header.get(at).copied().flatten();
                            let mut r = sbr::BitReader::new(&payload);
                            let fs_sbr = crate::impls::mp4::AAC_RATES[self.rate_idx] * 2;
                            // Damaged SBR data is dropped: the core still plays, at the SBR rate.
                            if let Ok(ext) =
                                sbr::SbrExtensionData::parse(&mut r, id, kind == 14, fs_sbr, Some(n as u32), prev)
                                && (ext.crc.is_none() || ext.verify_crc(&payload).is_ok())
                            {
                                sbr_data.push((at, ext));
                            }
                        }
                    }
                    b.pos = start + n * 8;
                }
                _ => break,
            }
            if b.pos > data.len() * 8 {
                return err("aac: element runs past the data");
            }
        }
        self.finish_all(chs, &meta, cces, &mut pcm)?;
        if pcm.len() != self.nch {
            return err("aac: channel count differs from the stream configuration");
        }
        if self.n == 1024 && (self.sbr_on || !sbr_data.is_empty()) {
            return self.finish_sbr(pcm, &elems, sbr_data);
        }
        self.out.clear();
        self.out.reserve(self.n * self.nch);
        #[allow(clippy::needless_range_loop)]
        for i in 0..self.n {
            for &src in &self.order {
                self.out.push((pcm[src][i] / 32768.0).clamp(-1.0, 1.0));
            }
        }
        Ok(())
    }

    /// Runs the SBR stage over the core output of each channel element and writes 2048 frames per channel.
    /// Current limit: low-power and downsampled SBR modes are not used and a stream that starts without SBR switches to
    /// the doubled output rate at its first SBR frame; upgrade if a player needs a fixed rate from the start.
    fn finish_sbr(
        &mut self,
        pcm: Vec<Vec<f32>>,
        elems: &[(IdSynEle, usize, usize)],
        data: Vec<(usize, sbr::SbrExtensionData)>,
    ) -> Result<()> {
        let core_rate = crate::impls::mp4::AAC_RATES[self.rate_idx];
        self.sbr_on = true;
        if self.sbr.len() < elems.len() {
            self.sbr.resize_with(elems.len(), || None);
            self.sbr_header.resize(elems.len(), None);
        }
        let mut chans: Vec<Vec<f32>> = Vec::new();
        for (e, &(kind, first, count)) in elems.iter().enumerate() {
            if kind == IdSynEle::Lfe {
                // The LFE channel has no SBR: repeat each sample to reach the doubled rate.
                chans.push(pcm[first].iter().flat_map(|&s| [s, s]).collect());
                continue;
            }
            if self.sbr[e].is_none() {
                self.sbr[e] = Some(
                    sbr::SbrDecoder::new(core_rate * 2, count)
                        .map_err(|_| Error::DecodeError("aac: SBR setup failed"))?,
                );
            }
            let core: Vec<Vec<f64>> =
                (first..first + count).map(|c| pcm[c].iter().map(|&v| v as f64).collect()).collect();
            let refs: Vec<&[f64]> = core.iter().map(Vec::as_slice).collect();
            let dec = self.sbr[e].as_mut().unwrap();
            let ext = data.iter().find(|d| d.0 == e).map(|d| &d.1);
            let out = match ext {
                Some(x) => dec.process_frame(x, &refs),
                None => dec.upsample_frame(&refs),
            }
            .map_err(|_| Error::DecodeError("aac: SBR decoding failed"))?;
            if let Some(x) = ext {
                self.sbr_header[e] = Some(x.header);
            }
            chans.extend(out.into_iter().map(|c| c.into_iter().map(|v| v as f32).collect()));
        }
        // A mono stream with parametric stereo comes out as two channels.
        let order: Vec<usize> = if chans.len() == self.nch { self.order.clone() } else { (0..chans.len()).collect() };
        if self.spec.channels().count() != order.len() || self.spec.rate() != core_rate * 2 {
            self.spec = AudioSpec::new(core_rate * 2, Channels::for_count(order.len()));
        }
        let frames = chans.first().map_or(0, Vec::len);
        self.out.clear();
        self.out.reserve(frames * order.len());
        #[allow(clippy::needless_range_loop)]
        for i in 0..frames {
            for &src in &order {
                self.out.push((chans[src][i] / 32768.0).clamp(-1.0, 1.0));
            }
        }
        Ok(())
    }

    /// Runs every decoded channel through prediction, coupling, LTP, TNS and the filter bank, in channel order.
    fn finish_all(
        &mut self,
        chs: Vec<Chan>,
        meta: &[(bool, usize, usize)],
        mut cces: Vec<Cce>,
        pcm: &mut Vec<Vec<f32>>,
    ) -> Result<()> {
        if chs.len() > self.nch.max(1) {
            return err("aac: more channels than configured");
        }
        // The coupling channels' own spectra: before TNS, after TNS and, for independent coupling, in time.
        for cc in &mut cces {
            cc.pre = cc.chan.x.clone();
            self.apply_tns(&mut cc.chan);
            cc.post = cc.chan.x.clone();
            if cc.point == 3 {
                let chan = std::mem::replace(
                    &mut cc.chan,
                    Chan {
                        ics: Ics::default(),
                        x: Vec::new(),
                        cb: Vec::new(),
                        sf: Vec::new(),
                        tns: Vec::new(),
                        ltp: None,
                        gc: None,
                        predicted: true,
                    },
                );
                cc.time = self.filterbank(cc.slot, &chan);
                cc.chan = chan;
            }
        }
        // Which gain list of which coupling channel feeds each channel.
        let mut route: Vec<Vec<(usize, usize)>> = vec![Vec::new(); chs.len()];
        for (ci, cc) in cces.iter().enumerate() {
            for (li, &(cpe, tag, which)) in cc.targets.iter().enumerate() {
                if which > 1 && cpe {
                    continue;
                }
                if let Some(&(_, _, first)) = meta.iter().find(|m| m.0 == cpe && m.1 == tag)
                    && first + (which as usize) < chs.len()
                {
                    route[first + which as usize].push((ci, li));
                }
            }
        }
        for (ch, mut c) in chs.into_iter().enumerate() {
            if self.object == 1 && !c.predicted {
                self.predict(ch, &mut c);
            }
            for &(ci, li) in route[ch].iter().filter(|&&(ci, _)| cces[ci].point == 0) {
                self.couple(&mut c, &cces[ci], li, true);
            }
            self.apply_ltp(ch, &mut c);
            self.apply_tns(&mut c);
            for &(ci, li) in route[ch].iter().filter(|&&(ci, _)| cces[ci].point == 1) {
                self.couple(&mut c, &cces[ci], li, false);
            }
            let mut out = self.filterbank(ch, &c);
            for &(ci, li) in route[ch].iter().filter(|&&(ci, _)| cces[ci].point == 3) {
                let g = cces[ci].gains[li][0];
                for (o, t) in out.iter_mut().zip(&cces[ci].time) {
                    *o += g * t;
                }
            }
            pcm.push(out);
        }
        Ok(())
    }

    /// Adds a coupling channel's spectrum, scaled per band, into a target channel.
    fn couple(&self, target: &mut Chan, cc: &Cce, list: usize, before_tns: bool) {
        let src = if before_tns { &cc.pre } else { &cc.post };
        let swb = self.swb(cc.chan.ics.short());
        let short = cc.chan.ics.short();
        let (mut first_win, mut at) = (0, 0);
        for g in 0..cc.chan.ics.groups.len() {
            for s in 0..cc.chan.ics.max_sfb {
                let gain = cc.gains[list][at];
                at += 1;
                let (lo, hi) = (swb[s] as usize, swb[s + 1] as usize);
                for w in 0..cc.chan.ics.groups[g] {
                    let base = (first_win + w) * if short { self.n / 8 } else { 0 };
                    #[allow(clippy::needless_range_loop)]
                    for i in base + lo..(base + hi).min(target.x.len()).min(src.len()) {
                        target.x[i] += gain * src[i];
                    }
                }
            }
            first_win += cc.chan.ics.groups[g];
        }
    }
}

/// Element-order channel index for each output channel in WAVE order, and the channel count.
fn channel_order(config: usize) -> (Vec<usize>, usize) {
    // Elements arrive as C, L/R, ... : see ISO/IEC 14496-3 table 1.19.
    let order: Vec<usize> = match config {
        1 => vec![0],
        2 => vec![0, 1],
        3 => vec![1, 2, 0],
        4 => vec![1, 2, 0, 3],
        5 => vec![1, 2, 0, 3, 4],
        6 => vec![1, 2, 0, 5, 3, 4],
        _ => vec![1, 2, 0, 7, 5, 6, 3, 4],
    };
    let n = order.len();
    (order, n)
}

/// The window value at sample `n` of a 2048-sample block for the long, start and stop sequences (0, 1, 3).
fn long_window(t: &Tables, frame: usize, seq: u8, prev: usize, cur: usize, n: usize) -> f32 {
    let lw = |shape: usize, i: usize| t.long[shape][i];
    let sw = |shape: usize, i: usize| t.short[shape][i];
    let (sn, mid) = (frame / 8, (frame - frame / 8) / 2);
    match seq {
        0 => {
            if n < frame {
                lw(prev, n)
            } else {
                lw(cur, 2 * frame - 1 - n)
            }
        }
        1 => match n {
            _ if n < frame => lw(prev, n),
            _ if n < frame + mid => 1.0,
            _ if n < frame + mid + sn => sw(cur, sn - 1 - (n - frame - mid)),
            _ => 0.0,
        },
        _ => match n {
            _ if n < mid => 0.0,
            _ if n < mid + sn => sw(prev, n - mid),
            _ if n < frame => 1.0,
            _ => lw(cur, 2 * frame - 1 - n),
        },
    }
}

/// `bits` bits of `data` starting at bit `from`, packed from the top of a new byte buffer.
/// `gain_control_data()` (Table 4.12): per band 1 to `max_band`, per window, the gain change points.
fn read_gain(b: &mut Bits, seq: u8) -> Result<GainData> {
    let max_band = b.read(2)? as usize;
    let (windows, loc_bits): (usize, [u32; 2]) = match seq {
        0 => (1, [5, 5]),
        2 => (8, [2, 2]),
        1 => (2, [4, 2]),
        _ => (2, [4, 5]),
    };
    let mut g: GainData = vec![vec![Vec::new(); windows]; 4];
    for band in g.iter_mut().skip(1).take(max_band) {
        for (wd, points) in band.iter_mut().enumerate() {
            for _ in 0..b.read(3)? {
                let level = b.read(4)? as u8;
                points.push((level, b.read(loc_bits[wd.min(1)])? as u8));
            }
        }
    }
    Ok(g)
}

fn bit_slice(data: &[u8], from: usize, bits: usize) -> Vec<u8> {
    let mut out = vec![0u8; bits.div_ceil(8)];
    for i in 0..bits {
        let at = from + i;
        if data.get(at / 8).is_some_and(|&v| v & (0x80 >> (at % 8)) != 0) {
            out[i / 8] |= 0x80 >> (i % 8);
        }
    }
    out
}

fn lpc_from_par(k: &[f64]) -> Vec<f64> {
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

/// Reads the Huffman coded values of one band into `out` (a whole number of quads or pairs).
fn read_spectrum(b: &mut Bits, h: &Huff, cb: usize, out: &mut [i32]) -> Result<()> {
    let quad = cb <= 4;
    let unsigned = matches!(cb, 3 | 4 | 7..=11);
    let step = if quad { 4 } else { 2 };
    for chunk in out.chunks_mut(step) {
        let idx = b.huff(h)?;
        let mut v = [0i32; 4];
        match cb {
            1 | 2 => {
                for (i, d) in [27, 9, 3, 1].into_iter().enumerate() {
                    v[i] = (idx / d % 3) as i32 - 1;
                }
            }
            3 | 4 => {
                for (i, d) in [27, 9, 3, 1].into_iter().enumerate() {
                    v[i] = (idx / d % 3) as i32;
                }
            }
            5 | 6 => {
                v[0] = (idx / 9) as i32 - 4;
                v[1] = (idx % 9) as i32 - 4;
            }
            7 | 8 => {
                v[0] = (idx / 8) as i32;
                v[1] = (idx % 8) as i32;
            }
            9 | 10 => {
                v[0] = (idx / 13) as i32;
                v[1] = (idx % 13) as i32;
            }
            _ => {
                v[0] = (idx / 17) as i32;
                v[1] = (idx % 17) as i32;
            }
        }
        if unsigned {
            for x in v.iter_mut().take(step) {
                if *x != 0 && b.bit()? != 0 {
                    *x = -*x;
                }
            }
        }
        if cb == 11 {
            for x in v.iter_mut().take(2) {
                if x.abs() == 16 {
                    let mut n = 4;
                    while b.bit()? == 1 {
                        n += 1;
                        if n > 15 {
                            return err("aac: bad escape sequence");
                        }
                    }
                    let mag = (1i32 << n) + b.read(n)? as i32;
                    *x = if *x < 0 { -mag } else { mag };
                }
            }
        }
        chunk.copy_from_slice(&v[..chunk.len()]);
    }
    Ok(())
}

fn skip_pce(b: &mut Bits) -> Result<()> {
    b.read(4 + 2 + 4)?;
    let (front, side, back) = (b.read(4)?, b.read(4)?, b.read(4)?);
    let (lfe, assoc, cc) = (b.read(2)?, b.read(3)?, b.read(4)?);
    if b.read(1)? != 0 {
        b.read(4)?;
    }
    if b.read(1)? != 0 {
        b.read(4)?;
    }
    if b.read(1)? != 0 {
        b.read(3)?;
    }
    b.pos += ((front + side + back) * 5 + lfe * 4 + assoc * 4 + cc * 5) as usize;
    b.align();
    let n = b.read(8)? as usize;
    b.pos += n * 8;
    Ok(())
}

impl AudioDecoder for AacDecoder {
    fn reset(&mut self) {
        self.overlap.iter_mut().for_each(|o| o.fill(0.0));
        self.prev_shape.fill(0);
        self.ssr.iter_mut().for_each(|s| *s = Ssr::new());
        self.sbr.clear();
        self.sbr_header.clear();
        self.ltp_hist.iter_mut().for_each(Vec::clear);
        self.pred.iter_mut().for_each(|p| p.fill(PRED_INIT));
    }

    fn codec_info(&self) -> &CodecInfo {
        &self.info
    }

    fn codec_params(&self) -> &AudioCodecParameters {
        &self.params
    }

    fn decode(&mut self, packet: &Packet) -> Result<GenericAudioBufferRef<'_>> {
        self.decode_block(&packet.data)?;
        Ok(GenericAudioBufferRef { spec: &self.spec, samples: &self.out })
    }

    fn last_decoded(&self) -> GenericAudioBufferRef<'_> {
        GenericAudioBufferRef { spec: &self.spec, samples: &self.out }
    }
}
