//! `OpusEncoder`: one CELT frame per packet, constant size from the bitrate, table of contents byte in front.

use crate::celt::encoder::CeltEncoder;

const BAD_ARG: i32 = -1;
const BUFFER_TOO_SMALL: i32 = -2;

pub struct OpusEncoder {
    channels: usize,
    celt: CeltEncoder,
    bitrate: i32,
}

impl OpusEncoder {
    pub fn new(fs: i32, channels: i32, _application: i32) -> Result<Self, i32> {
        if fs != 48000 || !(1..=2).contains(&channels) {
            return Err(BAD_ARG);
        }
        Ok(Self { channels: channels as usize, celt: CeltEncoder::new(channels as usize), bitrate: 64000 * channels })
    }

    pub fn set_bitrate(&mut self, bitrate: i32) -> i32 {
        if bitrate < 500 {
            return BAD_ARG;
        }
        self.bitrate = bitrate;
        0
    }

    pub fn set_complexity(&mut self, _value: i32) -> i32 {
        0
    }

    pub fn get_lookahead(&self) -> i32 {
        120
    }

    pub fn encode(&mut self, pcm: &[i16], frame_size: i32, out: &mut [u8], max_bytes: i32) -> Result<i32, i32> {
        let float: Vec<f32> = pcm.iter().map(|&v| f32::from(v) / 32768.0).collect();
        self.encode_float(&float, frame_size, out, max_bytes)
    }

    pub fn encode_float(&mut self, pcm: &[f32], frame_size: i32, out: &mut [u8], max_bytes: i32) -> Result<i32, i32> {
        let n = frame_size as usize;
        if !matches!(n, 120 | 240 | 480 | 960) || pcm.len() < n * self.channels {
            return Err(BAD_ARG);
        }
        let total = ((i64::from(self.bitrate) * n as i64) / (48000 * 8)) as usize;
        let total = total.clamp(2, (max_bytes as usize).min(out.len()).min(1275));
        if total < 2 {
            return Err(BUFFER_TOO_SMALL);
        }
        let payload = self.celt.encode(pcm, n, total - 1);
        let config = 28 + (n / 120).trailing_zeros() as u8;
        out[0] = config << 3 | u8::from(self.channels == 2) << 2;
        out[1..total].copy_from_slice(&payload[..total - 1]);
        Ok(total as i32)
    }
}
