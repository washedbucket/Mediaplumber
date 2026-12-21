//! WAV (RIFF, RF64 and Wave64-free) reading and writing for every PCM layout editors meet: 8, 16, 24 and 32-bit
//! integers, 32 and 64-bit floats, plain or WAVE_FORMAT_EXTENSIBLE headers, odd chunk padding and RF64 sizes.

use crate::core::{MediaError, Result};

fn bad(m: &str) -> MediaError {
    MediaError::Format(m.to_string())
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Sample {
    U8,
    I16,
    I24,
    I32,
    F32,
    F64,
}

#[derive(Debug, Clone)]
pub struct Wav {
    pub sample_rate: u32,
    pub channels: u32,
    pub format: Sample,
    /// Interleaved samples scaled to -1..1.
    pub samples: Vec<f32>,
}

pub fn read(data: &[u8]) -> Result<Wav> {
    if data.len() < 12 || !(&data[..4] == b"RIFF" || &data[..4] == b"RF64") || &data[8..12] != b"WAVE" {
        return Err(bad("not a WAV file"));
    }
    let rf64 = &data[..4] == b"RF64";
    let mut pos = 12usize;
    let mut fmt: Option<(u16, u32, u32, u16)> = None;
    let mut big_data: Option<u64> = None;
    let mut payload: Option<&[u8]> = None;
    while pos + 8 <= data.len() {
        let id = &data[pos..pos + 4];
        let mut size = u32::from_le_bytes(data[pos + 4..pos + 8].try_into().unwrap()) as u64;
        let body = pos + 8;
        if id == b"ds64" && data.len() >= body + 16 {
            big_data = Some(u64::from_le_bytes(data[body + 8..body + 16].try_into().unwrap()));
        }
        if id == b"data" && rf64 && size == 0xffff_ffff {
            size = big_data.unwrap_or((data.len() - body) as u64);
        }
        let end = (body as u64 + size).min(data.len() as u64) as usize;
        match id {
            b"fmt " => {
                let f = &data[body..end];
                if f.len() < 16 {
                    return Err(bad("the format chunk is too short"));
                }
                let mut tag = u16::from_le_bytes([f[0], f[1]]);
                let channels = u16::from_le_bytes([f[2], f[3]]) as u32;
                let rate = u32::from_le_bytes([f[4], f[5], f[6], f[7]]);
                let bits = u16::from_le_bytes([f[14], f[15]]);
                if tag == 0xfffe && f.len() >= 26 {
                    tag = u16::from_le_bytes([f[24], f[25]]);
                }
                fmt = Some((tag, channels, rate, bits));
            }
            b"data" => payload = Some(&data[body..end]),
            _ => {}
        }
        pos = body + size as usize + (size as usize & 1);
    }
    let (tag, channels, sample_rate, bits) = fmt.ok_or_else(|| bad("the file has no format chunk"))?;
    let raw = payload.ok_or_else(|| bad("the file has no data chunk"))?;
    if channels == 0 || channels > 64 || sample_rate == 0 {
        return Err(bad("the format chunk is invalid"));
    }
    let format = match (tag, bits) {
        (1, 8) => Sample::U8,
        (1, 16) => Sample::I16,
        (1, 24) => Sample::I24,
        (1, 32) => Sample::I32,
        (3, 32) => Sample::F32,
        (3, 64) => Sample::F64,
        _ => return Err(MediaError::UnsupportedCodec(format!("WAV format {tag} with {bits} bits"))),
    };
    let samples: Vec<f32> = match format {
        Sample::U8 => raw.iter().map(|b| (*b as f32 - 128.0) / 128.0).collect(),
        Sample::I16 => {
            raw.as_chunks::<2>().0.iter().map(|b| i16::from_le_bytes([b[0], b[1]]) as f32 / 32768.0).collect()
        }
        Sample::I24 => raw
            .as_chunks::<3>()
            .0
            .iter()
            .map(|b| (i32::from_le_bytes([0, b[0], b[1], b[2]]) >> 8) as f32 / 8_388_608.0)
            .collect(),
        Sample::I32 => raw.as_chunks::<4>().0.iter().map(|b| i32::from_le_bytes(*b) as f32 / 2_147_483_648.0).collect(),
        Sample::F32 => raw.as_chunks::<4>().0.iter().map(|b| f32::from_le_bytes(*b)).collect(),
        Sample::F64 => raw.as_chunks::<8>().0.iter().map(|b| f64::from_le_bytes(*b) as f32).collect(),
    };
    let whole = samples.len() / channels as usize * channels as usize;
    let mut samples = samples;
    samples.truncate(whole);
    Ok(Wav { sample_rate, channels, format, samples })
}

/// Writes interleaved samples; integers are dithered with triangular noise when reduced below 24 bits.
pub fn write(samples: &[f32], sample_rate: u32, channels: u32, format: Sample) -> Vec<u8> {
    let (tag, bits) = match format {
        Sample::U8 => (1u16, 8u16),
        Sample::I16 => (1, 16),
        Sample::I24 => (1, 24),
        Sample::I32 => (1, 32),
        Sample::F32 => (3, 32),
        Sample::F64 => (3, 64),
    };
    let block = channels as u16 * bits / 8;
    let size = samples.len() * bits as usize / 8;
    let mut out = Vec::with_capacity(size + 45);
    out.extend_from_slice(b"RIFF");
    out.extend_from_slice(&(36 + size as u32 + (size as u32 & 1)).to_le_bytes());
    out.extend_from_slice(b"WAVEfmt ");
    out.extend_from_slice(&16u32.to_le_bytes());
    out.extend_from_slice(&tag.to_le_bytes());
    out.extend_from_slice(&(channels as u16).to_le_bytes());
    out.extend_from_slice(&sample_rate.to_le_bytes());
    out.extend_from_slice(&(sample_rate * block as u32).to_le_bytes());
    out.extend_from_slice(&block.to_le_bytes());
    out.extend_from_slice(&bits.to_le_bytes());
    out.extend_from_slice(b"data");
    out.extend_from_slice(&(size as u32).to_le_bytes());
    let mut seed = 0x1234_5678u32;
    let mut tpdf = || {
        let mut r = || {
            seed ^= seed << 13;
            seed ^= seed >> 17;
            seed ^= seed << 5;
            seed as f32 / u32::MAX as f32
        };
        r() - r()
    };
    let samples_in = samples.iter().map(|v| v.clamp(-1.0, 1.0));
    match format {
        Sample::U8 => out.extend(samples_in.map(|v| ((v * 127.0 + tpdf()).round() + 128.0).clamp(0.0, 255.0) as u8)),
        Sample::I16 => {
            let start = out.len();
            out.resize(start + size, 0);
            for (slot, v) in out[start..].chunks_exact_mut(2).zip(samples_in) {
                let scaled = v * 32768.0;
                let exact = scaled as i32 as f32 == scaled;
                let level = if exact { scaled } else { (scaled + tpdf()).round() };
                slot.copy_from_slice(&(level.clamp(-32768.0, 32767.0) as i16).to_le_bytes());
            }
        }
        Sample::I24 => samples_in.for_each(|v| {
            out.extend_from_slice(&((v as f64 * 8_388_608.0).round().min(8_388_607.0) as i32).to_le_bytes()[..3])
        }),
        Sample::I32 => {
            samples_in.for_each(|v| out.extend_from_slice(&((v as f64 * 2_147_483_648.0).round() as i32).to_le_bytes()))
        }
        Sample::F32 => samples_in.for_each(|v| out.extend_from_slice(&v.to_le_bytes())),
        Sample::F64 => samples_in.for_each(|v| out.extend_from_slice(&(v as f64).to_le_bytes())),
    }
    if size & 1 == 1 {
        out.push(0);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_layout_round_trips() {
        let x: Vec<f32> = (0..1000).map(|i| ((i as f32) * 0.01).sin() * 0.8).collect();
        for (format, tolerance) in [
            (Sample::U8, 0.02),
            (Sample::I16, 1e-4),
            (Sample::I24, 1e-6),
            (Sample::I32, 1e-6),
            (Sample::F32, 0.0),
            (Sample::F64, 1e-7),
        ] {
            let back = read(&write(&x, 44100, 2, format)).unwrap();
            assert_eq!((back.sample_rate, back.channels, back.format), (44100, 2, format));
            assert_eq!(back.samples.len(), x.len());
            let worst = back.samples.iter().zip(&x).map(|(a, b)| (a - b).abs()).fold(0.0f32, f32::max);
            assert!(worst <= tolerance, "{format:?} error {worst}");
        }
    }
}
