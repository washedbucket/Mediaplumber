//! Upsampling from 8, 12 and 16 kHz to 48 kHz: 2x all-pass stage plus fractional FIR interpolation, with the input delay of the reference.

use super::math::*;
use super::tables::*;

const UP2_HQ_0: [i32; 3] = [1746, 14986, -26453];
const UP2_HQ_1: [i32; 3] = [6854, 25769, -9994];
const DELAY_MATRIX_DEC: [[i32; 6]; 3] = [[4, 0, 2, 0, 0, 0], [0, 9, 4, 7, 4, 4], [0, 3, 12, 7, 7, 7]];

fn up2_hq(state: &mut [i32; 6], out: &mut [i16], input: &[i16]) {
    for (k, &sample) in input.iter().enumerate() {
        let in32 = i32::from(sample) << 10;
        let mut y = in32.wrapping_sub(state[0]);
        let mut x = smulwb(y, UP2_HQ_0[0]);
        let mut out1 = state[0].wrapping_add(x);
        state[0] = in32.wrapping_add(x);
        y = out1.wrapping_sub(state[1]);
        x = smulwb(y, UP2_HQ_0[1]);
        let mut out2 = state[1].wrapping_add(x);
        state[1] = out1.wrapping_add(x);
        y = out2.wrapping_sub(state[2]);
        x = smlawb(y, y, UP2_HQ_0[2]);
        out1 = state[2].wrapping_add(x);
        state[2] = out2.wrapping_add(x);
        out[2 * k] = sat16(rshift_round(out1, 10)) as i16;
        y = in32.wrapping_sub(state[3]);
        x = smulwb(y, UP2_HQ_1[0]);
        out1 = state[3].wrapping_add(x);
        state[3] = in32.wrapping_add(x);
        y = out1.wrapping_sub(state[4]);
        x = smulwb(y, UP2_HQ_1[1]);
        out2 = state[4].wrapping_add(x);
        state[4] = out1.wrapping_add(x);
        y = out2.wrapping_sub(state[5]);
        x = smlawb(y, y, UP2_HQ_1[2]);
        out1 = state[5].wrapping_add(x);
        state[5] = out2.wrapping_add(x);
        out[2 * k + 1] = sat16(rshift_round(out1, 10)) as i16;
    }
}

pub(crate) struct Resampler {
    fs_in_khz: usize,
    fs_out_khz: usize,
    input_delay: usize,
    inv_ratio_q16: i32,
    batch: usize,
    iir: [i32; 6],
    fir: [i16; 8],
    delay_buf: [i16; 96],
}

impl Resampler {
    pub(crate) fn new(fs_in_hz: i32, fs_out_hz: i32) -> Self {
        let id = |r: i32| match r {
            8000 => 0usize,
            12000 => 1,
            16000 => 2,
            24000 => 3,
            32000 => 4,
            _ => 5,
        };
        let input_delay = DELAY_MATRIX_DEC[id(fs_in_hz)][id(fs_out_hz)] as usize;
        let mut inv = ((fs_in_hz << 15) / fs_out_hz) << 2;
        while smulww(inv, fs_out_hz) < fs_in_hz << 1 {
            inv += 1;
        }
        Self {
            fs_in_khz: (fs_in_hz / 1000) as usize,
            fs_out_khz: (fs_out_hz / 1000) as usize,
            input_delay,
            inv_ratio_q16: inv,
            batch: (fs_in_hz / 1000) as usize * 10,
            iir: [0; 6],
            fir: [0; 8],
            delay_buf: [0; 96],
        }
    }

    fn iir_fir(&mut self, out: &mut [i16], input: &[i16]) -> usize {
        let mut buf = vec![0i16; 2 * self.batch + RESAMPLER_ORDER_FIR_12];
        buf[..8].copy_from_slice(&self.fir);
        let mut produced = 0;
        let mut at = 0;
        let mut remaining = input.len();
        let n = loop {
            let n = remaining.min(self.batch);
            up2_hq(&mut self.iir, &mut buf[RESAMPLER_ORDER_FIR_12..], &input[at..at + n]);
            let max_index = (n as i32) << 17;
            let mut index = 0i32;
            while index < max_index {
                let table = smulwb(index & 0xFFFF, 12) as usize;
                let p = (index >> 16) as usize;
                let t = |i: usize, j: usize| i32::from(SILK_RESAMPLER_FRAC_FIR_12[i][j]);
                let mut r = smulbb(i32::from(buf[p]), t(table, 0));
                for j in 1..4 {
                    r = smlabb(r, i32::from(buf[p + j]), t(table, j));
                }
                for j in 0..4 {
                    r = smlabb(r, i32::from(buf[p + 4 + j]), t(11 - table, 3 - j));
                }
                out[produced] = sat16(rshift_round(r, 15)) as i16;
                produced += 1;
                index += self.inv_ratio_q16;
            }
            at += n;
            remaining -= n;
            if remaining > 0 {
                buf.copy_within(2 * n..2 * n + RESAMPLER_ORDER_FIR_12, 0);
            } else {
                break n;
            }
        };
        self.fir.copy_from_slice(&buf[2 * n..2 * n + 8]);
        produced
    }

    pub(crate) fn process(&mut self, out: &mut [i16], input: &[i16]) -> usize {
        let first = self.fs_in_khz - self.input_delay;
        let mut delay = self.delay_buf;
        delay[self.input_delay..self.fs_in_khz].copy_from_slice(&input[..first]);
        let mut n = self.iir_fir(out, &delay[..self.fs_in_khz]);
        n += self.iir_fir(&mut out[self.fs_out_khz..], &input[first..first + input.len() - self.fs_in_khz]);
        self.delay_buf[..self.input_delay].copy_from_slice(&input[input.len() - self.input_delay..]);
        n
    }
}
