//! Audio processing: decoding and encoding through codecs, gain, normalization, mixing and fades.

use crate::codec::{Decoder, Encoder};
use crate::core::{AudioFrame, CodecParameters, Frame, FrameData, Packet, Result};

pub struct AudioProcessor {
    decoder: Option<Box<dyn Decoder>>,
    encoder: Option<Box<dyn Encoder>>,
    sample_rate: u32,
    channels: u32,
}

impl AudioProcessor {
    pub fn new(sample_rate: u32, channels: u32) -> Self {
        Self { decoder: None, encoder: None, sample_rate, channels }
    }

    #[allow(clippy::field_reassign_with_default)]
    pub fn set_decoder(&mut self, decoder: Box<dyn Decoder>) -> Result<()> {
        let mut params = CodecParameters::default();
        params.sample_rate = Some(self.sample_rate);
        params.channels = Some(self.channels);

        let mut decoder = decoder;
        decoder.open(&params)?;
        self.decoder = Some(decoder);
        Ok(())
    }

    #[allow(clippy::field_reassign_with_default)]
    pub fn set_encoder(&mut self, encoder: Box<dyn Encoder>) -> Result<()> {
        let mut params = CodecParameters::default();
        params.sample_rate = Some(self.sample_rate);
        params.channels = Some(self.channels);

        let mut encoder = encoder;
        encoder.open(&params)?;
        self.encoder = Some(encoder);
        Ok(())
    }

    pub fn decode_packet(&mut self, packet: &Packet) -> Result<Frame> {
        let decoder =
            self.decoder.as_mut().ok_or_else(|| crate::core::MediaError::Codec("No decoder set".to_string()))?;
        decoder.decode(packet)
    }

    pub fn encode_frame(&mut self, frame: &Frame) -> Result<Packet> {
        let encoder =
            self.encoder.as_mut().ok_or_else(|| crate::core::MediaError::Codec("No encoder set".to_string()))?;
        encoder.encode(frame)
    }

    pub fn process_audio(&mut self, input: &[f32]) -> Result<Vec<f32>> {
        // Audio processing pipeline
        let mut processed = Vec::with_capacity(input.len());

        // Resampling if needed
        if self.sample_rate != 48000 {
            let ratio = 48000.0 / self.sample_rate as f64;
            for (i, &sample) in input.iter().enumerate() {
                let new_index = (i as f64 * ratio) as usize;
                if new_index < processed.len() {
                    processed[new_index] = sample;
                } else {
                    processed.push(sample);
                }
            }
        } else {
            processed.extend_from_slice(input);
        }

        // Channel conversion if needed
        if self.channels != 2 {
            // Simple stereo to mono conversion
            if self.channels == 1 && processed.len() >= 2 {
                let mut mono = Vec::with_capacity(processed.len() / 2);
                for chunk in processed.chunks(2) {
                    let avg = (chunk[0] + chunk[1]) / 2.0;
                    mono.push(avg);
                }
                return Ok(mono);
            }
        }

        Ok(processed)
    }

    pub fn apply_gain(&self, samples: &[f32], gain_db: f32) -> Vec<f32> {
        let gain = 10.0_f32.powf(gain_db / 20.0);
        samples.iter().map(|&s| (s * gain).clamp(-1.0, 1.0)).collect()
    }

    pub fn normalize(&self, samples: &[f32], target_level: f32) -> Vec<f32> {
        let max_amplitude = samples.iter().map(|&s| s.abs()).fold(0.0_f32, f32::max);
        if max_amplitude == 0.0 {
            return samples.to_vec();
        }

        let normalization_factor = target_level / max_amplitude;
        samples.iter().map(|&s| (s * normalization_factor).clamp(-1.0, 1.0)).collect()
    }

    pub fn mix(&self, samples_a: &[f32], samples_b: &[f32], ratio: f32) -> Vec<f32> {
        let len = samples_a.len().max(samples_b.len());
        let mut mixed = Vec::with_capacity(len);

        for i in 0..len {
            let a = samples_a.get(i).unwrap_or(&0.0);
            let b = samples_b.get(i).unwrap_or(&0.0);
            mixed.push(a * ratio + b * (1.0 - ratio));
        }

        mixed
    }

    pub fn fade_in(&self, samples: &[f32], duration_ms: u32, sample_rate: u32) -> Vec<f32> {
        let fade_samples = (duration_ms as f64 * sample_rate as f64 / 1000.0) as usize;
        let mut result = Vec::with_capacity(samples.len());

        for (i, &sample) in samples.iter().enumerate() {
            let gain = if i < fade_samples { i as f32 / fade_samples as f32 } else { 1.0 };
            result.push(sample * gain);
        }

        result
    }

    pub fn fade_out(&self, samples: &[f32], duration_ms: u32, sample_rate: u32) -> Vec<f32> {
        let fade_samples = (duration_ms as f64 * sample_rate as f64 / 1000.0) as usize;
        let start_fade = samples.len().saturating_sub(fade_samples);
        let mut result = Vec::with_capacity(samples.len());

        for (i, &sample) in samples.iter().enumerate() {
            let gain = if i >= start_fade { (samples.len() - i) as f32 / fade_samples as f32 } else { 1.0 };
            result.push(sample * gain);
        }

        result
    }
}

pub struct AudioBuffer {
    samples: Vec<f32>,
    sample_rate: u32,
    channels: u32,
}

impl AudioBuffer {
    pub fn new(sample_rate: u32, channels: u32) -> Self {
        Self { samples: Vec::new(), sample_rate, channels }
    }

    pub fn from_samples(samples: Vec<f32>, sample_rate: u32, channels: u32) -> Self {
        Self { samples, sample_rate, channels }
    }

    pub fn samples(&self) -> &[f32] {
        &self.samples
    }

    pub fn samples_mut(&mut self) -> &mut [f32] {
        &mut self.samples
    }

    pub fn push_sample(&mut self, sample: f32) {
        self.samples.push(sample);
    }

    pub fn extend(&mut self, samples: &[f32]) {
        self.samples.extend_from_slice(samples);
    }

    pub fn len(&self) -> usize {
        self.samples.len()
    }

    pub fn is_empty(&self) -> bool {
        self.samples.is_empty()
    }

    pub fn duration(&self) -> f64 {
        if self.sample_rate == 0 {
            0.0
        } else {
            self.samples.len() as f64 / (self.sample_rate as f64 * self.channels as f64)
        }
    }

    pub fn clear(&mut self) {
        self.samples.clear();
    }

    pub fn to_frame(&self, stream_index: usize) -> Frame {
        Frame {
            stream_index,
            data: FrameData::Audio(AudioFrame {
                samples: self.samples.clone(),
                sample_rate: self.sample_rate,
                channels: self.channels,
            }),
            pts: None,
            duration: None,
        }
    }
}
