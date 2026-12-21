//! Audio encoders behind one call, the way FFmpeg's `-c:a` picks one: MP3 (Cascade's own Layer III encoder: MDCT, mid/side
//! stereo, bit reservoir, Xing/Info header), AAC-LC in ADTS or M4A (oxideav-aac: TNS, PNS, M/S stereo), Opus in
//! Ogg, FLAC and WAV. Samples are interleaved floats in -1..1; rates a codec cannot carry are resampled first.

use std::io::Cursor;

use crate::core::{MediaError, Result};
use crate::{adpcm, alac, dsp, flac, mp4, ogg, opus, pcmfile, wav};

fn err(s: impl std::fmt::Display) -> MediaError {
    MediaError::Codec(s.to_string())
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Format {
    Mp3,
    /// Raw AAC in ADTS frames (.aac).
    Aac,
    /// AAC in an MP4 audio file (.m4a).
    M4a,
    Opus,
    Flac,
    Wav,
    /// IMA ADPCM in a WAV file (.ima).
    AdpcmIma,
    /// Microsoft ADPCM in a WAV file (.msadpcm).
    AdpcmMs,
    /// MPEG Layer II (.mp2).
    Mp2,
    /// MPEG Layer I (.mp1).
    Mp1,
    /// Apple Lossless in an MP4 file (.alac).
    Alac,
    /// 16 bit PCM in an AIFF file (.aiff).
    Aiff,
    /// 16 bit PCM in a Core Audio Format file (.caf).
    Caf,
    /// Vorbis in Ogg (.vorbis; `.ogg` is Opus).
    Vorbis,
    /// G.711 A-law in a WAV file (.alaw).
    Alaw,
    /// G.711 mu-law in a WAV file (.ulaw).
    Mulaw,
}

impl Format {
    /// Picks the format from a file extension.
    pub fn from_extension(ext: &str) -> Option<Format> {
        Some(match ext.trim_start_matches('.').to_ascii_lowercase().as_str() {
            "mp3" => Format::Mp3,
            "aac" | "adts" => Format::Aac,
            "m4a" | "mp4" => Format::M4a,
            "opus" | "ogg" | "oga" => Format::Opus,
            "flac" => Format::Flac,
            "wav" => Format::Wav,
            "ima" | "adpcm" => Format::AdpcmIma,
            "msadpcm" => Format::AdpcmMs,
            "mp2" => Format::Mp2,
            "mp1" => Format::Mp1,
            "alac" => Format::Alac,
            "aiff" | "aif" => Format::Aiff,
            "caf" => Format::Caf,
            "vorbis" => Format::Vorbis,
            "alaw" => Format::Alaw,
            "ulaw" | "mulaw" => Format::Mulaw,
            _ => return None,
        })
    }
}

/// `bitrate` is in bits per second for the lossy formats and ignored by FLAC and WAV.
pub fn encode(format: Format, samples: &[f32], sample_rate: u32, channels: u32, bitrate: u32) -> Result<Vec<u8>> {
    if channels == 0 || sample_rate == 0 {
        return Err(err("audio needs at least one channel and a sample rate"));
    }
    match format {
        Format::Mp3 => mp3(samples, sample_rate, channels, bitrate),
        Format::Aac => aac_adts(samples, sample_rate, channels, bitrate),
        Format::M4a => m4a(samples, sample_rate, channels, bitrate),
        Format::Opus => opus::encode(samples, sample_rate, channels, bitrate),
        Format::Flac => {
            let ints: Vec<i32> = samples.iter().map(|s| (s.clamp(-1.0, 1.0) * 32767.0).round() as i32).collect();
            flac::encode(&ints, channels, sample_rate, 16)
        }
        Format::Wav => Ok(wav::write(samples, sample_rate, channels, wav::Sample::I16)),
        Format::AdpcmIma => adpcm::encode_ima(samples, sample_rate, channels),
        Format::AdpcmMs => adpcm::encode_ms(samples, sample_rate, channels),
        Format::Mp2 => mpeg_audio(2, samples, sample_rate, channels, bitrate),
        Format::Mp1 => mpeg_audio(1, samples, sample_rate, channels, bitrate),
        Format::Vorbis => vorbis(samples, sample_rate, channels, bitrate),
        Format::Aiff => Ok(pcmfile::encode_aiff(samples, sample_rate, channels as usize)),
        Format::Caf => Ok(pcmfile::encode_caf(samples, sample_rate, channels as usize)),
        Format::Alaw => Ok(pcmfile::encode_g711(samples, sample_rate, channels as u16, false)),
        Format::Mulaw => Ok(pcmfile::encode_g711(samples, sample_rate, channels as u16, true)),
        Format::Alac => {
            if channels > 2 {
                alac::encode(&to_stereo(samples, channels as usize), sample_rate, 2)
            } else {
                alac::encode(samples, sample_rate, channels as usize)
            }
        }
    }
}

/// Folds more than two channels down to stereo with the ITU-R BS.775 weights FFmpeg's default downmix uses.
fn to_stereo(samples: &[f32], channels: usize) -> Vec<f32> {
    let g = std::f32::consts::FRAC_1_SQRT_2;
    samples
        .chunks(channels)
        .flat_map(|f| {
            let at = |i: usize| f.get(i).copied().unwrap_or(0.0);
            // L R C LFE Ls Rs ... (the order WAV, FLAC and AAC use)
            let l = at(0) + g * at(2) + g * at(4);
            let r = at(1) + g * at(2) + g * at(5);
            [l / (1.0 + 2.0 * g), r / (1.0 + 2.0 * g)]
        })
        .collect()
}

fn nearest_rate(rate: u32, allowed: &[u32]) -> u32 {
    // The lowest allowed rate at or above the source keeps every frequency; otherwise take the highest.
    let mut sorted = allowed.to_vec();
    sorted.sort_unstable();
    sorted.iter().copied().find(|r| *r >= rate).unwrap_or(*sorted.last().unwrap())
}

fn mp3(samples: &[f32], rate: u32, channels: u32, bitrate: u32) -> Result<Vec<u8>> {
    let (pcm, ch) =
        if channels > 2 { (to_stereo(samples, channels as usize), 2) } else { (samples.to_vec(), channels) };
    let target = nearest_rate(rate, &[32000, 44100, 48000]);
    let pcm = if target == rate { pcm } else { dsp::resample(&pcm, ch as usize, rate, target) };
    let mut enc = symphonia::mp3::Mp3Encoder::new((bitrate / 1000).max(32), ch as usize, target)
        .map_err(|e| err(format!("MP3: {e}")))?;
    enc.push_pcm(&pcm);
    Ok(enc.finish())
}
/// MPEG Layer I or II frames at one of the three MPEG-1 rates.
fn mpeg_audio(layer: u8, samples: &[f32], rate: u32, channels: u32, bitrate: u32) -> Result<Vec<u8>> {
    let (pcm, ch) =
        if channels > 2 { (to_stereo(samples, channels as usize), 2) } else { (samples.to_vec(), channels) };
    let target = nearest_rate(rate, &[32000, 44100, 48000]);
    let pcm = if target == rate { pcm } else { dsp::resample(&pcm, ch as usize, rate, target) };
    let mut enc = symphonia::mp12::Mp12Encoder::new(layer, bitrate / 1000, ch as usize, target)
        .map_err(|e| err(format!("MPEG audio: {e}")))?;
    enc.push_pcm(&pcm);
    Ok(enc.finish())
}

/// Vorbis packets in an Ogg stream.
fn vorbis(samples: &[f32], rate: u32, channels: u32, bitrate: u32) -> Result<Vec<u8>> {
    let (pcm, ch) =
        if channels > 2 { (to_stereo(samples, channels as usize), 2) } else { (samples.to_vec(), channels) };
    let mut enc =
        symphonia::vorbis::VorbisEncoder::new(ch as usize, rate, bitrate).map_err(|e| err(format!("Vorbis: {e}")))?;
    let [id, comment, setup] = enc.headers();
    enc.push_pcm(&pcm);
    let mut w = ogg::Writer::new(0x4d50_4c42);
    w.packet(&id, 0, true);
    w.packet(&comment, 0, false);
    w.packet(&setup, 0, true);
    for (data, granule) in enc.finish() {
        w.packet(&data, granule, false);
    }
    Ok(w.finish())
}

const AAC_RATES: [u32; 12] = [96000, 88200, 64000, 48000, 44100, 32000, 24000, 22050, 16000, 12000, 11025, 8000];

/// AAC-LC frames wrapped in ADTS headers, with the rate and channel count they were coded at.
fn aac_frames(samples: &[f32], rate: u32, channels: u32, bitrate: u32) -> Result<(Vec<u8>, u32, u32)> {
    let (pcm, ch) = match channels {
        7 | 9.. => (to_stereo(samples, channels as usize), 2),
        _ => (samples.to_vec(), channels),
    };
    let target = nearest_rate(rate, &AAC_RATES);
    let pcm = if target == rate { pcm } else { dsp::resample(&pcm, ch as usize, rate, target) };
    let ints: Vec<i16> = pcm.iter().map(|s| (s.clamp(-1.0, 1.0) * 32767.0).round() as i16).collect();
    let config =
        oxideav_aac::encoder::EncoderConfig { sample_rate: target, channels: ch as u8, bitrate: bitrate.max(16_000) };
    let mut enc = oxideav_aac::encoder::StreamEncoder::new(config).map_err(|e| err(format!("AAC: {e}")))?;
    let adts = enc.encode_all(&ints).map_err(|e| err(format!("AAC: {e}")))?;
    Ok((adts, target, ch))
}

fn aac_adts(samples: &[f32], rate: u32, channels: u32, bitrate: u32) -> Result<Vec<u8>> {
    Ok(aac_frames(samples, rate, channels, bitrate)?.0)
}

/// Splits an ADTS stream into raw AAC frames.
fn adts_payloads(adts: &[u8]) -> Vec<&[u8]> {
    let mut out = Vec::new();
    let mut at = 0;
    while at + 7 <= adts.len() && adts[at] == 0xff && adts[at + 1] & 0xf0 == 0xf0 {
        let protection_absent = adts[at + 1] & 1 == 1;
        let len = ((adts[at + 3] as usize & 3) << 11) | ((adts[at + 4] as usize) << 3) | (adts[at + 5] as usize >> 5);
        let header = if protection_absent { 7 } else { 9 };
        if len < header || at + len > adts.len() {
            break;
        }
        out.push(&adts[at + header..at + len]);
        at += len;
    }
    out
}

fn m4a(samples: &[f32], rate: u32, channels: u32, bitrate: u32) -> Result<Vec<u8>> {
    let source_rate = rate;
    let (adts, rate, ch) = aac_frames(samples, rate, channels, bitrate)?;
    let index = AAC_RATES.iter().position(|r| *r == rate).unwrap_or(4) as u8;
    let channel_config = if ch == 8 { 7 } else { ch as u8 };
    // AudioSpecificConfig: object type 2 (AAC-LC), sampling frequency index, channel configuration.
    let config = vec![(2 << 3) | (index >> 1), ((index & 1) << 7) | (channel_config << 3)];
    let mut w = mp4::Writer::new(Cursor::new(Vec::new()))?;
    let track = w.add_track(mp4::TrackSetup::Aac { sample_rate: rate, channels: ch, config }, rate);
    for frame in adts_payloads(&adts) {
        w.write_sample(track, frame, 1024, 0, true)?;
    }
    let per_channel = (samples.len() / channels.max(1) as usize) as u64 * rate as u64 / source_rate.max(1) as u64;
    w.set_edit(track, 1024, per_channel);
    Ok(w.finish()?.into_inner())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tone(rate: u32, secs: f32) -> Vec<f32> {
        (0..(rate as f32 * secs) as usize)
            .flat_map(|i| {
                let v = (i as f32 * 440.0 * std::f32::consts::TAU / rate as f32).sin() * 0.4;
                [v, v * 0.5]
            })
            .collect()
    }

    #[test]
    fn every_format_decodes_back() {
        let pcm = tone(44_100, 1.0);
        for (format, ext) in [
            (Format::Mp3, "mp3"),
            (Format::Aac, "aac"),
            (Format::M4a, "m4a"),
            (Format::Opus, "opus"),
            (Format::Flac, "flac"),
            (Format::Wav, "wav"),
        ] {
            let file = encode(format, &pcm, 44_100, 2, 128_000).unwrap();
            let d = crate::audiodec::decode(file, Some(ext)).unwrap_or_else(|e| panic!("{ext}: {e}"));
            assert_eq!(d.channels, 2, "{ext}");
            let secs = d.duration();
            assert!((0.9..1.2).contains(&secs), "{ext}: {secs} s");
            let peak = d.samples.iter().fold(0f32, |m, s| m.max(s.abs()));
            assert!((0.3..0.5).contains(&peak), "{ext}: peak {peak}");
        }
    }

    #[test]
    fn surround_folds_to_stereo() {
        let six = vec![0.1, 0.2, 0.3, 0.0, 0.0, 0.0];
        let st = to_stereo(&six, 6);
        assert_eq!(st.len(), 2);
        assert!(st[0] > 0.0 && st[1] > st[0]);
    }
}
