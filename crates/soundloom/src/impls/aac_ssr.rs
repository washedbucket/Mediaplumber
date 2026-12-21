//! AAC SSR profile synthesis: the gain control tool (ISO/IEC 14496-3 4.6.12) plus the four-band inverse polyphase
//! quadrature filter. The 1024 spectral lines are split in four bands of 256 (odd bands are mirrored), every band
//! runs through its own short IMDCT, the gain control function undoes the encoder's pre-echo attenuation, and the
//! IPQF joins the bands. The IPQF coefficients and the layout follow JAADec (public domain); the self-check at the
//! bottom confirms the filter has unit gain.

use std::sync::OnceLock;

use super::dct::Dct4;

/// Gain control data of one channel: per band (0 to 3), per window, the `(alevcode, aloccode)` pairs.
pub(super) type GainData = Vec<Vec<Vec<(u8, u8)>>>;

const Q0: [[f32; 4]; 2] =
    [[1.6629392, -0.39018065, -1.9615706, -1.11114], [1.9615705, 1.6629392, 1.1111404, 0.39018047]];
const Q1: [[f32; 4]; 2] =
    [[1.1111404, -1.9615706, 0.39018083, 1.6629387], [0.39018047, -1.11114, 1.6629387, -1.9615704]];
const T0: [[f32; 12]; 4] = [
    [
        4.8827646E-5,
        0.0012493944,
        0.0049385256,
        0.011328429,
        0.016656829,
        0.0071886852,
        0.53689575,
        0.060488265,
        0.032807745,
        0.015498166,
        0.0054078833,
        0.0011266669,
    ],
    [
        6.904795E-5,
        0.0010695409,
        0.0030781284,
        0.0034015556,
        -0.0073457817,
        -0.067613654,
        0.50341606,
        0.090366654,
        0.03998417,
        0.01601142,
        0.004779772,
        8.386075E-4,
    ],
    [
        4.9200375E-5,
        4.7797698E-4,
        -2.0896974E-4,
        -0.0075427005,
        -0.036153946,
        -0.15868926,
        0.44045317,
        0.09813272,
        0.038811162,
        0.013613249,
        0.003481785,
        5.1059073E-4,
    ],
    [
        -4.333577E-5,
        -5.586056E-4,
        -0.004606437,
        -0.019875497,
        -0.06496611,
        -0.2579501,
        0.35540012,
        0.087758206,
        0.031222682,
        0.009415388,
        0.0019545655,
        2.3109E-4,
    ],
];
const T1: [[f32; 12]; 4] = [
    [
        -2.3109E-4,
        -0.0019545655,
        -0.009415388,
        -0.031222682,
        -0.087758206,
        -0.35540012,
        0.2579501,
        0.06496611,
        0.019875497,
        0.004606437,
        5.586056E-4,
        4.333577E-5,
    ],
    [
        -5.1059073E-4,
        -0.003481785,
        -0.013613249,
        -0.038811162,
        -0.09813272,
        -0.44045317,
        0.15868926,
        0.036153946,
        0.0075427005,
        2.0896974E-4,
        -4.7797698E-4,
        -4.9200375E-5,
    ],
    [
        -8.386075E-4,
        -0.004779772,
        -0.01601142,
        -0.03998417,
        -0.090366654,
        -0.50341606,
        0.067613654,
        0.0073457817,
        -0.0034015556,
        -0.0030781284,
        -0.0010695409,
        -6.904795E-5,
    ],
    [
        -0.0011266669,
        -0.0054078833,
        -0.015498166,
        -0.032807745,
        -0.060488265,
        -0.53689575,
        -0.0071886852,
        -0.016656829,
        -0.011328429,
        -0.0049385256,
        -0.0012493944,
        -4.8827646E-5,
    ],
];

struct Tables {
    /// Rising window halves per shape (sine, KBD): 256 long and 32 short.
    long: [Vec<f32>; 2],
    short: [Vec<f32>; 2],
    dct_long: Dct4,
    dct_short: Dct4,
}

fn tables() -> &'static Tables {
    static T: OnceLock<Tables> = OnceLock::new();
    T.get_or_init(|| {
        let sine = |m: usize| {
            (0..m).map(|n| (std::f64::consts::PI / (2 * m) as f64 * (n as f64 + 0.5)).sin() as f32).collect::<Vec<_>>()
        };
        Tables {
            long: [sine(256), super::aac::kbd(256, 4.0)],
            short: [sine(32), super::aac::kbd(32, 6.0)],
            dct_long: Dct4::new(256),
            dct_short: Dct4::new(32),
        }
    })
}

/// Per-channel SSR state.
#[derive(Clone)]
pub(super) struct Ssr {
    overlap: [[f32; 256]; 4],
    /// Gain data of the last window of the previous frame, per band.
    prev: [Vec<(u8, u8)>; 4],
    t1: [[f32; 24]; 2],
    t2: [[f32; 24]; 2],
}

impl Ssr {
    pub(super) fn new() -> Ssr {
        Ssr { overlap: [[0.0; 256]; 4], prev: Default::default(), t1: [[0.0; 24]; 2], t2: [[0.0; 24]; 2] }
    }

    /// Turns 1024 spectral lines into 1024 samples. `seq` is the window sequence (0 long, 1 start, 2 eight short,
    /// 3 stop).
    pub(super) fn synth(
        &mut self,
        x: &[f32],
        seq: u8,
        shape: usize,
        prev_shape: usize,
        gc: &GainData,
        out: &mut [f32],
    ) {
        let t = tables();
        let short = seq == 2;
        let mut bands = [[0f32; 256]; 4];
        for b in 0..4 {
            let none: Vec<Vec<(u8, u8)>> = Vec::new();
            let data = gc.get(b).unwrap_or(&none);
            let wd = |k: usize| -> &[(u8, u8)] { data.get(k).map_or(&[], |v| v.as_slice()) };
            // Mirror the odd bands (the PQF inverts their spectrum).
            let line = |w: usize, i: usize| -> f32 {
                let i = if b % 2 == 1 { (if short { 31 } else { 255 }) - i } else { i };
                if short { x[128 * w + 32 * b + i] } else { x[256 * b + i] }
            };
            if short {
                let mut buf = [0f32; 512];
                buf[..256].copy_from_slice(&self.overlap[b]);
                for k in 0..8 {
                    let lines: Vec<f32> = (0..32).map(|i| line(k, i)).collect();
                    let mut y = t.dct_short.imdct(&lines, 1.0 / 32.0);
                    let left = if k == 0 { prev_shape } else { shape };
                    #[allow(clippy::needless_range_loop)]
                    for n in 0..64 {
                        y[n] *= if n < 32 { t.short[left][n] } else { t.short[shape][63 - n] };
                    }
                    let f = gain_function(64, 2, &self.prev[b], wd(k), &[]);
                    for n in 0..64 {
                        buf[112 + 32 * k + n] += y[n] * f[n];
                    }
                    self.prev[b] = wd(k).to_vec();
                }
                bands[b].copy_from_slice(&buf[..256]);
                self.overlap[b].copy_from_slice(&buf[256..]);
            } else {
                let lines: Vec<f32> = (0..256).map(|i| line(0, i)).collect();
                let mut y = t.dct_long.imdct(&lines, 1.0 / 256.0);
                #[allow(clippy::needless_range_loop)]
                for n in 0..512 {
                    y[n] *= match seq {
                        0 => {
                            if n < 256 {
                                t.long[prev_shape][n]
                            } else {
                                t.long[shape][511 - n]
                            }
                        }
                        1 => match n {
                            0..=255 => t.long[prev_shape][n],
                            256..=367 => 1.0,
                            368..=399 => t.short[shape][31 - (n - 368)],
                            _ => 0.0,
                        },
                        _ => match n {
                            0..=111 => 0.0,
                            112..=143 => t.short[prev_shape][n - 112],
                            144..=255 => 1.0,
                            _ => t.long[shape][511 - n],
                        },
                    };
                }
                let f = gain_function(512, seq, &self.prev[b], wd(0), wd(1));
                for n in 0..256 {
                    bands[b][n] = self.overlap[b][n] + y[n] * f[n];
                    self.overlap[b][n] = y[256 + n] * f[256 + n];
                }
                self.prev[b] = wd(if seq == 0 { 0 } else { 1 }).to_vec();
            }
        }
        for i in 0..256 {
            self.ipqf([bands[0][i], bands[1][i], bands[2][i], bands[3][i]], &mut out[4 * i..4 * i + 4]);
        }
    }

    fn ipqf(&mut self, v: [f32; 4], out: &mut [f32]) {
        for n in 0..2 {
            self.t1[n].copy_within(1.., 0);
            self.t2[n].copy_within(1.., 0);
            self.t1[n][23] = (0..4).map(|i| Q0[n][i] * v[i]).sum();
            self.t2[n][23] = (0..4).map(|i| Q1[n][i] * v[i]).sum();
        }
        for n in 0..2 {
            let a: f32 = (0..12).map(|k| T0[n][k] * self.t1[n][23 - 2 * k]).sum::<f32>()
                + (0..12).map(|k| T1[n][k] * self.t2[n][22 - 2 * k]).sum::<f32>();
            out[n] = a;
            let b: f32 = (0..12).map(|k| T0[3 - n][k] * self.t1[n][23 - 2 * k]).sum::<f32>()
                - (0..12).map(|k| T1[3 - n][k] * self.t2[n][22 - 2 * k]).sum::<f32>();
            out[3 - n] = b;
        }
    }
}

/// Fragment modification function of one region: the gain steps interpolated over 8 samples. Returns it and the
/// level the region starts at.
fn fmd(data: &[(u8, u8)], max_loc: usize) -> (Vec<f32>, f32) {
    let n = data.len();
    let mut loc = vec![0usize; n + 2];
    let mut lev = vec![1f32; n + 2];
    for (i, &(code, l)) in data.iter().enumerate() {
        loc[i + 1] = 8 * l as usize;
        // ln_gain[alevcode] = alevcode - 4 (Table 4.?)
        lev[i + 1] = 2f32.powi(code as i32 - 4);
    }
    lev[0] = if n == 0 { 1.0 } else { lev[1] };
    loc[n + 1] = max_loc;
    let start = lev[0];
    let f = (0..max_loc)
        .map(|i| {
            let m = (0..=n + 1).rfind(|&j| loc[j] <= i).unwrap_or(0).min(n);
            if i >= loc[m] && i <= loc[m] + 7 {
                let j = (i - loc[m]) as f32;
                2f32.powf(((8.0 - j) * lev[m].log2() + j * lev[m + 1].log2()) / 8.0)
            } else {
                lev[m + 1]
            }
        })
        .collect();
    (f, start)
}

/// The gain control function over a window of `samples` (512 long, 64 short): one over the modification function
/// built from the previous window's last gain data and this window's.
fn gain_function(samples: usize, seq: u8, prev: &[(u8, u8)], cur0: &[(u8, u8)], cur1: &[(u8, u8)]) -> Vec<f32> {
    let h = samples / 2;
    let (g0, g1, g2) = match seq {
        0 | 2 => (h, h, 0),
        1 => (h, samples * 7 / 32, samples / 16),
        _ => (samples / 16, samples * 7 / 32, h),
    };
    let (buf1, _) = fmd(prev, g0);
    let (buf2, sec) = fmd(cur0, g1);
    let (buf3, third) = if seq == 1 || seq == 3 { fmd(cur1, g2) } else { (Vec::new(), 1.0) };
    let a0 = if seq == 1 || seq == 3 { third } else { 1.0 };
    let mut m = vec![1f32; samples];
    let flat = if seq == 3 { h - g0 - g1 } else { 0 };
    for i in 0..g0 {
        m[flat + i] = a0 * sec * buf1[i];
    }
    for i in 0..g1 {
        m[flat + g0 + i] = a0 * buf2[i];
    }
    for i in 0..g2 {
        m[flat + g0 + g1 + i] = buf3[i];
    }
    m.iter().map(|v| 1.0 / v).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A constant in band 0 comes out of the IPQF as the same constant: the filter bank has unit gain.
    #[test]
    fn ipqf_unit_gain() {
        let mut s = Ssr::new();
        let mut o = [0f32; 4];
        for _ in 0..100 {
            s.ipqf([1.0, 0.0, 0.0, 0.0], &mut o);
        }
        assert!(o.iter().all(|v| (v - 1.0).abs() < 1e-3), "{o:?}");
    }

    /// No gain data means a function of one everywhere.
    #[test]
    fn empty_gain_is_flat() {
        for (n, seq) in [(512, 0), (512, 1), (512, 3), (64, 2)] {
            assert!(gain_function(n, seq, &[], &[], &[]).iter().all(|&v| v == 1.0));
        }
    }
}
