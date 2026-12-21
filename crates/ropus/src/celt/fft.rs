//! Mixed radix complex FFT, DCT-IV through a half size FFT, and the MDCT built on it (forward and inverse).

use std::f64::consts::PI;

pub(crate) struct Fft {
    n: usize,
    factors: Vec<usize>,
    twiddle: Vec<(f64, f64)>,
}

impl Fft {
    pub(crate) fn new(n: usize) -> Self {
        let mut factors = Vec::new();
        let mut rest = n;
        for p in [4usize, 2, 3, 5] {
            while rest.is_multiple_of(p) {
                factors.push(p);
                rest /= p;
            }
        }
        while rest > 1 {
            let mut p = 7;
            while !rest.is_multiple_of(p) {
                p += 2;
            }
            factors.push(p);
            rest /= p;
        }
        let twiddle = (0..n).map(|k| (-2.0 * PI * k as f64 / n as f64).sin_cos()).map(|(s, c)| (c, s)).collect();
        Self { n, factors, twiddle }
    }

    pub(crate) fn run(&self, data: &mut [(f64, f64)]) {
        let mut scratch = vec![(0.0, 0.0); self.n];
        self.rec(data, &mut scratch, self.n, 0);
    }

    fn rec(&self, data: &mut [(f64, f64)], scratch: &mut [(f64, f64)], n: usize, depth: usize) {
        if n == 1 {
            return;
        }
        let p = self.factors[depth];
        let m = n / p;
        for r in 0..p {
            for j in 0..m {
                scratch[r * m + j] = data[j * p + r];
            }
        }
        for (sub, spare) in scratch[..n].chunks_exact_mut(m).zip(data.chunks_exact_mut(m)) {
            self.rec(sub, spare, m, depth + 1);
        }
        let step = self.n / n;
        match p {
            2 => {
                let (low, high) = data[..n].split_at_mut(m);
                for k in 0..m {
                    let a = scratch[k];
                    let b = mul(scratch[m + k], self.twiddle[step * k]);
                    low[k] = (a.0 + b.0, a.1 + b.1);
                    high[k] = (a.0 - b.0, a.1 - b.1);
                }
            }
            4 => {
                let (d0, rest) = data[..n].split_at_mut(m);
                let (d1, rest) = rest.split_at_mut(m);
                let (d2, d3) = rest.split_at_mut(m);
                for k in 0..m {
                    let a = scratch[k];
                    let b = mul(scratch[m + k], self.twiddle[step * k]);
                    let c = mul(scratch[2 * m + k], self.twiddle[2 * step * k]);
                    let d = mul(scratch[3 * m + k], self.twiddle[3 * step * k]);
                    let (ac, bd) = ((a.0 + c.0, a.1 + c.1), (b.0 + d.0, b.1 + d.1));
                    let (e, f) = ((a.0 - c.0, a.1 - c.1), (b.0 - d.0, b.1 - d.1));
                    d0[k] = (ac.0 + bd.0, ac.1 + bd.1);
                    d1[k] = (e.0 + f.1, e.1 - f.0);
                    d2[k] = (ac.0 - bd.0, ac.1 - bd.1);
                    d3[k] = (e.0 - f.1, e.1 + f.0);
                }
            }
            3 => self.butterfly::<3>(data, scratch, m, step),
            5 => self.butterfly::<5>(data, scratch, m, step),
            _ => {
                for k in 0..m {
                    for q in 0..p {
                        let out = k + q * m;
                        let mut acc = (0.0, 0.0);
                        for r in 0..p {
                            let v = mul(scratch[r * m + k], self.twiddle[(step * ((r * out) % n)) % self.n]);
                            acc = (acc.0 + v.0, acc.1 + v.1);
                        }
                        data[out] = acc;
                    }
                }
            }
        }
    }

    fn butterfly<const P: usize>(&self, data: &mut [(f64, f64)], scratch: &[(f64, f64)], m: usize, step: usize) {
        let roots: [[(f64, f64); P]; P] =
            std::array::from_fn(|q| std::array::from_fn(|r| self.twiddle[((q * r) % P) * (self.n / P)]));
        for k in 0..m {
            let t: [(f64, f64); P] = std::array::from_fn(|r| mul(scratch[r * m + k], self.twiddle[r * step * k]));
            for (q, root) in roots.iter().enumerate() {
                let mut acc = t[0];
                for r in 1..P {
                    let v = mul(t[r], root[r]);
                    acc = (acc.0 + v.0, acc.1 + v.1);
                }
                data[k + q * m] = acc;
            }
        }
    }
}

#[inline(always)]
fn mul(a: (f64, f64), w: (f64, f64)) -> (f64, f64) {
    (a.0 * w.0 - a.1 * w.1, a.0 * w.1 + a.1 * w.0)
}

pub(crate) struct Dct4 {
    n: usize,
    fft: Fft,
    twiddle: Vec<(f64, f64)>,
}

impl Dct4 {
    pub(crate) fn new(n: usize) -> Self {
        let half = n / 2;
        let twiddle = (0..half).map(|k| (-PI * (k as f64 + 0.125) / n as f64).sin_cos()).map(|(s, c)| (c, s)).collect();
        Self { n, fft: Fft::new(half), twiddle }
    }

    pub(crate) fn run(&self, x: &[f32], out: &mut [f32]) {
        let n = self.n;
        let half = n / 2;
        let mut t: Vec<(f64, f64)> = (0..half)
            .map(|k| {
                let re = f64::from(x[2 * k]);
                let im = f64::from(x[n - 1 - 2 * k]);
                let (c, s) = self.twiddle[k];
                (re * c - im * s, re * s + im * c)
            })
            .collect();
        self.fft.run(&mut t);
        for k in 0..half {
            let (c, s) = self.twiddle[k];
            let z = (t[k].0 * c - t[k].1 * s, t[k].0 * s + t[k].1 * c);
            out[2 * k] = z.0 as f32;
            out[n - 1 - 2 * k] = (-z.1) as f32;
        }
    }
}

pub(crate) struct Mdct {
    pub(crate) n2: usize,
    dct: Dct4,
}

impl Mdct {
    pub(crate) fn new(n2: usize) -> Self {
        Self { n2, dct: Dct4::new(n2) }
    }

    pub(crate) fn inverse(&self, x: &[f32], y: &mut [f32]) {
        let n2 = self.n2;
        let mut u = vec![0.0f32; n2];
        self.dct.run(x, &mut u);
        let h = n2 / 2;
        for n in 0..2 * n2 {
            y[n] = if n < h {
                u[h + n]
            } else if n < 3 * h {
                -u[3 * h - 1 - n]
            } else {
                -u[n - 3 * h]
            };
        }
    }

    pub(crate) fn forward(&self, y: &[f32], x: &mut [f32]) {
        let n2 = self.n2;
        let h = n2 / 2;
        let mut u = vec![0.0f32; n2];
        for n in 0..2 * n2 {
            if n < h {
                u[h + n] += y[n];
            } else if n < 3 * h {
                u[3 * h - 1 - n] -= y[n];
            } else {
                u[n - 3 * h] -= y[n];
            }
        }
        self.dct.run(&u, x);
    }
}
