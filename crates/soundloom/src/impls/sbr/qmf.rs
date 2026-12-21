//! The 32 band complex analysis bank and the 64 band synthesis bank. Analysis takes 32 samples per slot, synthesis returns 64.

use super::tables::QMF_WINDOW;
use std::f64::consts::PI;

pub(crate) type Complex = (f64, f64);

const ANALYSIS_SCALE: f64 = 2.0;
const SYNTHESIS_SCALE: f64 = std::f64::consts::SQRT_2 / 64.0;

pub(crate) struct Analysis {
    history: [f64; 320],
    cos: Vec<f64>,
    sin: Vec<f64>,
}

impl Analysis {
    pub(crate) fn new() -> Self {
        let mut cos = Vec::with_capacity(32 * 64);
        let mut sin = Vec::with_capacity(32 * 64);
        for k in 0..32 {
            for n in 0..64 {
                let angle = PI / 64.0 * (k as f64 + 0.5) * (2.0 * n as f64 - 0.5);
                cos.push(angle.cos());
                sin.push(angle.sin());
            }
        }
        Self { history: [0.0; 320], cos, sin }
    }

    pub(crate) fn slot(&mut self, input: &[f64]) -> [Complex; 32] {
        for &sample in input.iter().take(32) {
            self.history.copy_within(0..319, 1);
            self.history[0] = sample;
        }
        let mut u = [0.0f64; 64];
        for (n, value) in u.iter_mut().enumerate() {
            *value = (0..5).map(|j| self.history[n + 64 * j] * QMF_WINDOW[2 * (n + 64 * j)]).sum();
        }
        let mut out = [(0.0, 0.0); 32];
        for (k, slot) in out.iter_mut().enumerate() {
            let (mut re, mut im) = (0.0, 0.0);
            for (n, &value) in u.iter().enumerate() {
                re += value * self.cos[k * 64 + n];
                im += value * self.sin[k * 64 + n];
            }
            *slot = (re * ANALYSIS_SCALE, im * ANALYSIS_SCALE);
        }
        out
    }
}

pub(crate) struct Synthesis {
    v: Vec<f64>,
    cos: Vec<f64>,
    sin: Vec<f64>,
}

impl Synthesis {
    pub(crate) fn new() -> Self {
        let mut cos = Vec::with_capacity(64 * 128);
        let mut sin = Vec::with_capacity(64 * 128);
        for n in 0..128 {
            for k in 0..64 {
                let angle = PI / 128.0 * (k as f64 + 0.5) * (2.0 * n as f64 - 255.0);
                cos.push(angle.cos());
                sin.push(angle.sin());
            }
        }
        Self { v: vec![0.0; 1280], cos, sin }
    }

    pub(crate) fn slot(&mut self, x: &[Complex; 64], out: &mut [f64]) {
        self.v.copy_within(0..1152, 128);
        for n in 0..128 {
            let mut sum = 0.0;
            for (k, &(re, im)) in x.iter().enumerate() {
                sum += re * self.cos[n * 64 + k] - im * self.sin[n * 64 + k];
            }
            self.v[n] = sum;
        }
        for (k, sample) in out.iter_mut().take(64).enumerate() {
            let mut sum = 0.0;
            for n in 0..10 {
                let g = if n % 2 == 0 { self.v[128 * (n / 2) * 2 + k] } else { self.v[128 * (n / 2) * 2 + 192 + k] };
                sum += g * QMF_WINDOW[64 * n + k];
            }
            *sample = sum * SYNTHESIS_SCALE;
        }
    }
}
