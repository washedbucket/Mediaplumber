//! The SBR header: amplitude resolution, start, stop and crossover bands, and the optional frequency scale, noise band, limiter, interpolation and smoothing fields with the standard's defaults.

use super::bits::{BitReader, Result};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct SbrHeader {
    pub amp_res: bool,
    pub start_freq: u8,
    pub stop_freq: u8,
    pub xover_band: u8,
    pub freq_scale: u8,
    pub alter_scale: bool,
    pub noise_bands: u8,
    pub limiter_bands: u8,
    pub limiter_gains: u8,
    pub interpol_freq: bool,
    pub smoothing_mode: bool,
}

impl SbrHeader {
    pub(crate) fn parse(r: &mut BitReader) -> Result<Self> {
        let amp_res = r.bit()?;
        let start_freq = r.read(4)? as u8;
        let stop_freq = r.read(4)? as u8;
        let xover_band = r.read(3)? as u8;
        r.skip(2)?;
        let extra_1 = r.bit()?;
        let extra_2 = r.bit()?;
        let mut h = Self {
            amp_res,
            start_freq,
            stop_freq,
            xover_band,
            freq_scale: 2,
            alter_scale: true,
            noise_bands: 2,
            limiter_bands: 2,
            limiter_gains: 2,
            interpol_freq: true,
            smoothing_mode: true,
        };
        if extra_1 {
            h.freq_scale = r.read(2)? as u8;
            h.alter_scale = r.bit()?;
            h.noise_bands = r.read(2)? as u8;
        }
        if extra_2 {
            h.limiter_bands = r.read(2)? as u8;
            h.limiter_gains = r.read(2)? as u8;
            h.interpol_freq = r.bit()?;
            h.smoothing_mode = r.bit()?;
        }
        Ok(h)
    }

    pub(crate) fn same_tables(&self, other: &Self) -> bool {
        self.start_freq == other.start_freq
            && self.stop_freq == other.stop_freq
            && self.xover_band == other.xover_band
            && self.freq_scale == other.freq_scale
            && self.alter_scale == other.alter_scale
            && self.noise_bands == other.noise_bands
    }
}
