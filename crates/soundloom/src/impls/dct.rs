//! The DCT-IV (by an M/2-point complex FFT) and the IMDCT built on it, shared by the AAC and Vorbis decoders.

use std::f64::consts::PI;

pub(crate) struct Dct4 {
    m: usize,
    pre: Vec<(f64, f64)>,
    post: Vec<(f64, f64)>,
    tw: Vec<(f64, f64)>,
    /// All M/2 twiddles, kept only when M/2 is not a power of two (960-line AAC frames) and the DFT is a plain sum.
    full: Vec<(f64, f64)>,
}

impl Dct4 {
    pub(crate) fn new(m: usize) -> Dct4 {
        let h = m / 2;
        let pre = (0..h).map(|j| ((-PI * j as f64 / m as f64).cos(), (-PI * j as f64 / m as f64).sin())).collect();
        let post = (0..h)
            .map(|p| ((-PI * (p as f64 + 0.25) / m as f64).cos(), (-PI * (p as f64 + 0.25) / m as f64).sin()))
            .collect();
        let tw = (0..h / 2)
            .map(|k| ((-2.0 * PI * k as f64 / h as f64).cos(), (-2.0 * PI * k as f64 / h as f64).sin()))
            .collect();
        let full = if h.is_power_of_two() {
            Vec::new()
        } else {
            (0..h).map(|k| ((-2.0 * PI * k as f64 / h as f64).cos(), (-2.0 * PI * k as f64 / h as f64).sin())).collect()
        };
        Dct4 { m, pre, post, tw, full }
    }

    fn fft(&self, re: &mut [f64], im: &mut [f64]) {
        let n = re.len();
        if !self.full.is_empty() {
            // Current limit: O(n^2) DFT for lengths that are not powers of two (480 and 60 points), fine for a frame of
            // 960 lines per channel; upgrade to Bluestein if that becomes a measurable cost.
            let (xr, xi) = (re.to_vec(), im.to_vec());
            for k in 0..n {
                let (mut sr, mut si) = (0.0, 0.0);
                for j in 0..n {
                    let (wr, wi) = self.full[j * k % n];
                    sr += xr[j] * wr - xi[j] * wi;
                    si += xr[j] * wi + xi[j] * wr;
                }
                re[k] = sr;
                im[k] = si;
            }
            return;
        }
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
            let stride = n / len;
            for start in (0..n).step_by(len) {
                for k in 0..len / 2 {
                    let (wr, wi) = self.tw[k * stride];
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
    }

    /// `D[k] = sum x[n] cos(pi/M (n + 1/2)(k + 1/2))`, by an M/2-point complex FFT.
    fn run(&self, x: &[f64]) -> Vec<f64> {
        let (m, h) = (self.m, self.m / 2);
        let mut re = vec![0.0; h];
        let mut im = vec![0.0; h];
        for j in 0..h {
            let (a, b) = (x[2 * j], x[m - 1 - 2 * j]);
            let (c, s) = self.pre[j];
            re[j] = a * c - b * s;
            im[j] = a * s + b * c;
        }
        self.fft(&mut re, &mut im);
        let mut out = vec![0.0; m];
        for p in 0..h {
            let (c, s) = self.post[p];
            out[2 * p] = re[p] * c - im[p] * s;
            out[m - 1 - 2 * p] = -(re[p] * s + im[p] * c);
        }
        out
    }

    /// The forward MDCT of 2M windowed samples, `scale * sum z[n] cos(pi/M (n + n0)(k + 1/2))`, `n0 = (M + 1)/2`.
    /// Folds the input into M samples, then takes a DCT-IV (the MDCT of (a, b, c, d) is the DCT-IV of (-c_r - d,
    /// a - b_r)). AAC's forward transform has `scale = 2`.
    pub(crate) fn mdct(&self, z: &[f32], scale: f64) -> Vec<f32> {
        let (m, h) = (self.m, self.m / 2);
        let mut u = vec![0.0f64; m];
        for n in 0..h {
            u[n] = -(z[m + h - 1 - n] as f64) - z[m + h + n] as f64;
            u[h + n] = z[n] as f64 - z[m - 1 - n] as f64;
        }
        self.run(&u).into_iter().map(|v| (v * scale) as f32).collect()
    }

    /// The 2M windowless IMDCT samples `scale * sum X[k] cos(pi/M (n + n0)(k + 1/2))`, `n0 = (M + 1)/2`. AAC uses
    /// `scale = 1/M`, Vorbis `1`.
    pub(crate) fn imdct(&self, x: &[f32], scale: f64) -> Vec<f32> {
        let m = self.m;
        let d = self.run(&x.iter().map(|&v| v as f64).collect::<Vec<_>>());
        (0..2 * m)
            .map(|n| {
                let j = n + m / 2;
                let v = if j < m {
                    d[j]
                } else if j < 2 * m {
                    -d[2 * m - 1 - j]
                } else {
                    -d[j - 2 * m]
                };
                (v * scale) as f32
            })
            .collect()
    }
}
