//! ADPCM decoders for WAV: IMA (type 0x11) and Microsoft (type 0x02). One packet holds whole blocks.

use crate::core::audio::{AudioSpec, GenericAudioBufferRef};
use crate::core::codecs::CodecInfo;
use crate::core::codecs::audio::well_known::*;
use crate::core::codecs::audio::{AudioCodecParameters, AudioDecoder, AudioDecoderOptions};
use crate::core::errors::{Error, Result};
use crate::core::formats::Packet;

const IMA_STEPS: [i32; 89] = [
    7, 8, 9, 10, 11, 12, 13, 14, 16, 17, 19, 21, 23, 25, 28, 31, 34, 37, 41, 45, 50, 55, 60, 66, 73, 80, 88, 97, 107,
    118, 130, 143, 157, 173, 190, 209, 230, 253, 279, 307, 337, 371, 408, 449, 494, 544, 598, 658, 724, 796, 876, 963,
    1060, 1166, 1282, 1411, 1552, 1707, 1878, 2066, 2272, 2499, 2749, 3024, 3327, 3660, 4026, 4428, 4871, 5358, 5894,
    6484, 7132, 7845, 8630, 9493, 10442, 11487, 12635, 13899, 15289, 16818, 18500, 20350, 22385, 24623, 27086, 29794,
    32767,
];
const IMA_INDEX: [i32; 8] = [-1, -1, -1, -1, 2, 4, 6, 8];
const MS_ADAPT: [i32; 16] = [230, 230, 230, 230, 307, 409, 512, 614, 768, 614, 512, 409, 307, 230, 230, 230];
const MS_COEF: [(i32, i32); 7] = [(256, 0), (512, -256), (0, 0), (192, 64), (240, 0), (460, -208), (392, -232)];

/// Bytes in one block for a codec, from the frames it holds.
pub(crate) fn block_bytes(ms: bool, channels: usize, frames: u64) -> usize {
    let f = frames as usize;
    if ms {
        channels * 7 + (f.saturating_sub(2) * channels).div_ceil(2)
    } else {
        channels * (4 + f.saturating_sub(1).div_ceil(2))
    }
}

/// Frames in a block of `align` bytes.
pub(crate) fn block_frames(ms: bool, channels: usize, align: usize) -> u64 {
    if ms {
        (align.saturating_sub(7 * channels) * 2 / channels + 2) as u64
    } else {
        (align.saturating_sub(4 * channels) * 2 / channels + 1) as u64
    }
}

pub struct AdpcmDecoder {
    params: AudioCodecParameters,
    info: CodecInfo,
    spec: AudioSpec,
    ms: bool,
    channels: usize,
    block: usize,
    coefs: Vec<(i32, i32)>,
    buf: Vec<f32>,
}

impl AdpcmDecoder {
    pub(crate) fn boxed(
        params: &AudioCodecParameters,
        _options: &AudioDecoderOptions,
    ) -> Result<Box<dyn AudioDecoder>> {
        let ms = params.codec == CODEC_ID_ADPCM_MS;
        let channels = params.channels.clone().ok_or(Error::Unsupported("adpcm: channels are required"))?;
        let rate = params.sample_rate.ok_or(Error::Unsupported("adpcm: sample rate is required"))?;
        let n = channels.count();
        let fpb = params.frames_per_block.ok_or(Error::Unsupported("adpcm: frames per block is required"))?;
        if n == 0 || n > 2 && ms || fpb < 2 {
            return Err(Error::Unsupported("adpcm: unsupported layout"));
        }
        let mut coefs = MS_COEF.to_vec();
        if ms && let Some(x) = params.extra_data.as_deref().filter(|x| x.len() >= 4) {
            let count = u16::from_le_bytes([x[2], x[3]]) as usize;
            if count > 0 && x.len() >= 4 + count * 4 {
                coefs = (0..count)
                    .map(|i| {
                        (
                            i16::from_le_bytes([x[4 + i * 4], x[5 + i * 4]]) as i32,
                            i16::from_le_bytes([x[6 + i * 4], x[7 + i * 4]]) as i32,
                        )
                    })
                    .collect();
            }
        }
        let info = crate::default::get_codecs()
            .get_audio_decoder(params.codec)
            .map(|d| d.codec.info)
            .unwrap_or(CodecInfo { short_name: "adpcm", long_name: "ADPCM", profiles: &[] });
        Ok(Box::new(AdpcmDecoder {
            params: params.clone(),
            info,
            spec: AudioSpec::new(rate, channels),
            ms,
            channels: n,
            block: block_bytes(ms, n, fpb),
            coefs,
            buf: Vec::new(),
        }))
    }

    fn ima_block(&mut self, b: &[u8]) {
        let n = self.channels;
        let mut out = vec![Vec::new(); n];
        let mut state = Vec::new();
        for (c, o) in out.iter_mut().enumerate() {
            let p = i16::from_le_bytes([b[c * 4], b[c * 4 + 1]]) as i32;
            let idx = (b[c * 4 + 2] as i32).min(88);
            o.push(p);
            state.push((p, idx));
        }
        let mut at = 4 * n;
        while at + 4 * n <= b.len() {
            for c in 0..n {
                let (mut p, mut idx) = state[c];
                for k in 0..4 {
                    let byte = b[at + c * 4 + k];
                    for nib in [byte & 15, byte >> 4] {
                        let step = IMA_STEPS[idx as usize];
                        let mut diff = step >> 3;
                        if nib & 1 != 0 {
                            diff += step >> 2;
                        }
                        if nib & 2 != 0 {
                            diff += step >> 1;
                        }
                        if nib & 4 != 0 {
                            diff += step;
                        }
                        p = (if nib & 8 != 0 { p - diff } else { p + diff }).clamp(-32768, 32767);
                        idx = (idx + IMA_INDEX[(nib & 7) as usize]).clamp(0, 88);
                        out[c].push(p);
                    }
                }
                state[c] = (p, idx);
            }
            at += 4 * n;
        }
        self.interleave(&out);
    }

    fn ms_block(&mut self, b: &[u8]) {
        let n = self.channels;
        let rd = |at: usize| i16::from_le_bytes([b[at], b[at + 1]]) as i32;
        let mut pred = [0usize; 2];
        let mut delta = [0i32; 2];
        let mut s1 = [0i32; 2];
        let mut s2 = [0i32; 2];
        for c in 0..n {
            pred[c] = (b[c] as usize).min(self.coefs.len() - 1);
            delta[c] = rd(n + c * 2);
            s1[c] = rd(3 * n + c * 2);
            s2[c] = rd(5 * n + c * 2);
        }
        let mut out = vec![Vec::new(); n];
        for c in 0..n {
            out[c].push(s2[c]);
            out[c].push(s1[c]);
        }
        let mut step = |c: usize, nib: u8, out: &mut Vec<Vec<i32>>, coefs: &[(i32, i32)]| {
            let (c1, c2) = coefs[pred[c]];
            let signed = if nib >= 8 { nib as i32 - 16 } else { nib as i32 };
            let p = ((s1[c] * c1 + s2[c] * c2) >> 8) + signed * delta[c];
            let p = p.clamp(-32768, 32767);
            s2[c] = s1[c];
            s1[c] = p;
            delta[c] = ((MS_ADAPT[nib as usize] * delta[c]) >> 8).max(16);
            out[c].push(p);
        };
        let mut turn = 0;
        for &byte in &b[7 * n..] {
            for nib in [byte >> 4, byte & 15] {
                step(if n == 1 { 0 } else { turn }, nib, &mut out, &self.coefs);
                turn ^= 1;
            }
        }
        self.interleave(&out);
    }

    fn interleave(&mut self, out: &[Vec<i32>]) {
        let len = out.iter().map(Vec::len).min().unwrap_or(0);
        for i in 0..len {
            for c in out {
                self.buf.push(c[i] as f32 / 32768.0);
            }
        }
    }
}

impl AudioDecoder for AdpcmDecoder {
    fn reset(&mut self) {}

    fn codec_info(&self) -> &CodecInfo {
        &self.info
    }

    fn codec_params(&self) -> &AudioCodecParameters {
        &self.params
    }

    fn decode(&mut self, packet: &Packet) -> Result<GenericAudioBufferRef<'_>> {
        self.buf.clear();
        for b in packet.data.chunks(self.block) {
            // A short last block is dropped: its predictor header may be cut off.
            if b.len() == self.block {
                if self.ms { self.ms_block(b) } else { self.ima_block(b) }
            }
        }
        Ok(GenericAudioBufferRef { spec: &self.spec, samples: &self.buf })
    }

    fn last_decoded(&self) -> GenericAudioBufferRef<'_> {
        GenericAudioBufferRef { spec: &self.spec, samples: &self.buf }
    }
}
