//! Uncompressed 16 bit big-endian PCM in an AIFF file (FORM/AIFF with COMM and SSND chunks, the sample rate as an
//! 80 bit extended float) and in a Core Audio Format file (`caff` with a `desc` and a `data` chunk).

fn pcm_be(samples: &[f32]) -> Vec<u8> {
    let mut out = Vec::with_capacity(samples.len() * 2);
    for s in samples {
        out.extend_from_slice(&((s.clamp(-1.0, 1.0) * 32767.0).round() as i16).to_be_bytes());
    }
    out
}

/// The 10 byte IEEE 754 extended precision form of an integer rate.
fn extended(rate: u32) -> [u8; 10] {
    let mut out = [0u8; 10];
    if rate == 0 {
        return out;
    }
    let top = 31 - rate.leading_zeros();
    out[..2].copy_from_slice(&((16383 + top) as u16).to_be_bytes());
    out[2..].copy_from_slice(&(u64::from(rate) << (63 - top)).to_be_bytes());
    out
}

pub fn encode_aiff(samples: &[f32], sample_rate: u32, channels: usize) -> Vec<u8> {
    let data = pcm_be(samples);
    let frames = (samples.len() / channels.max(1)) as u32;
    let mut out = Vec::with_capacity(data.len() + 54);
    out.extend_from_slice(b"FORM");
    out.extend_from_slice(&((4 + 8 + 18 + 8 + 8 + data.len() + data.len() % 2) as u32).to_be_bytes());
    out.extend_from_slice(b"AIFFCOMM");
    out.extend_from_slice(&18u32.to_be_bytes());
    out.extend_from_slice(&(channels as u16).to_be_bytes());
    out.extend_from_slice(&frames.to_be_bytes());
    out.extend_from_slice(&16u16.to_be_bytes());
    out.extend_from_slice(&extended(sample_rate));
    out.extend_from_slice(b"SSND");
    out.extend_from_slice(&((8 + data.len()) as u32).to_be_bytes());
    out.extend_from_slice(&[0u8; 8]);
    out.extend_from_slice(&data);
    if data.len() % 2 == 1 {
        out.push(0);
    }
    out
}

pub fn encode_caf(samples: &[f32], sample_rate: u32, channels: usize) -> Vec<u8> {
    let data = pcm_be(samples);
    let mut out = Vec::with_capacity(data.len() + 64);
    out.extend_from_slice(b"caff");
    out.extend_from_slice(&1u16.to_be_bytes());
    out.extend_from_slice(&0u16.to_be_bytes());
    out.extend_from_slice(b"desc");
    out.extend_from_slice(&32i64.to_be_bytes());
    out.extend_from_slice(&f64::from(sample_rate).to_be_bytes());
    out.extend_from_slice(b"lpcm");
    out.extend_from_slice(&4u32.to_be_bytes());
    out.extend_from_slice(&((2 * channels) as u32).to_be_bytes());
    out.extend_from_slice(&1u32.to_be_bytes());
    out.extend_from_slice(&(channels as u32).to_be_bytes());
    out.extend_from_slice(&16u32.to_be_bytes());
    out.extend_from_slice(b"data");
    out.extend_from_slice(&((4 + data.len()) as i64).to_be_bytes());
    out.extend_from_slice(&0u32.to_be_bytes());
    out.extend_from_slice(&data);
    out
}

fn alaw(sample: i16) -> u8 {
    let (sign, value) = if sample >= 0 { (0xd5u8, i32::from(sample)) } else { (0x55u8, -i32::from(sample) - 1) };
    let value = value.min(32767);
    let segment = (32 - (value >> 8).leading_zeros()) as i32;
    let step = if segment < 2 { value >> 4 } else { value >> (segment + 3) };
    (((segment << 4) | (step & 0x0f)) as u8) ^ sign
}

fn mulaw(sample: i16) -> u8 {
    let (sign, value) = if sample >= 0 { (0xffu8, i32::from(sample)) } else { (0x7fu8, -i32::from(sample)) };
    let value = value.min(32635) + 0x84;
    let segment = 31 - (value >> 7).leading_zeros() as i32;
    (((segment << 4) | ((value >> (segment + 3)) & 0x0f)) as u8) ^ sign
}

/// G.711 in a WAV file: format tag 6 (A-law) or 7 (mu-law), one byte per sample.
pub fn encode_g711(samples: &[f32], sample_rate: u32, channels: u16, mu: bool) -> Vec<u8> {
    let law = if mu { mulaw } else { alaw };
    let data: Vec<u8> = samples.iter().map(|s| law((s.clamp(-1.0, 1.0) * 32767.0).round() as i16)).collect();
    let mut out = Vec::with_capacity(data.len() + 46);
    out.extend_from_slice(b"RIFF");
    out.extend_from_slice(&((38 + data.len() + data.len() % 2) as u32).to_le_bytes());
    out.extend_from_slice(b"WAVEfmt ");
    out.extend_from_slice(&18u32.to_le_bytes());
    out.extend_from_slice(&(if mu { 7u16 } else { 6 }).to_le_bytes());
    out.extend_from_slice(&channels.to_le_bytes());
    out.extend_from_slice(&sample_rate.to_le_bytes());
    out.extend_from_slice(&(sample_rate * u32::from(channels)).to_le_bytes());
    out.extend_from_slice(&channels.to_le_bytes());
    out.extend_from_slice(&8u16.to_le_bytes());
    out.extend_from_slice(&0u16.to_le_bytes());
    out.extend_from_slice(b"data");
    out.extend_from_slice(&(data.len() as u32).to_le_bytes());
    out.extend_from_slice(&data);
    if data.len() % 2 == 1 {
        out.push(0);
    }
    out
}

#[cfg(test)]
mod g711_tests {
    use super::*;

    #[test]
    fn matches_the_g711_reference_points() {
        assert_eq!([alaw(0), alaw(32767), alaw(-32768)], [0xd5, 0xaa, 0x2a]);
        assert_eq!([mulaw(0), mulaw(32767), mulaw(-32768)], [0xff, 0x80, 0x00]);
    }
}
