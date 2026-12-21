//! Every audio encoder against our own decoder: the decoded signal has to match the input.
#![allow(clippy::needless_range_loop)]

use plumb_audiodec::audiodec;
use plumb_audioenc::audioenc::{Format, encode};

fn tone(rate: u32, secs: f32, channels: usize) -> Vec<f32> {
    (0..(rate as f32 * secs) as usize)
        .flat_map(|i| {
            let t = i as f32 / rate as f32;
            let v = (t * 440.0 * std::f32::consts::TAU).sin() * 0.4 + (t * 1250.0 * std::f32::consts::TAU).sin() * 0.2;
            (0..channels).map(move |c| v * (1.0 - 0.3 * c as f32))
        })
        .collect()
}

/// Signal to noise ratio in dB after lining the decoded signal up with the input at `delay` samples.
fn snr(input: &[f32], output: &[f32], channels: usize, delay: usize) -> f64 {
    let skip = 4096 * channels;
    let (mut signal, mut noise) = (0.0f64, 0.0f64);
    for i in skip..input.len().saturating_sub(skip) {
        let Some(&o) = output.get(i + delay * channels) else { break };
        signal += f64::from(input[i]).powi(2);
        noise += f64::from(input[i] - o).powi(2);
    }
    10.0 * (signal / noise.max(1e-12)).log10()
}

fn check(format: Format, ext: &str, rate: u32, channels: usize, delay: usize, min_db: f64) {
    let input = tone(rate, 1.5, channels);
    let bytes = encode(format, &input, rate, channels as u32, 128_000).unwrap();
    let out = audiodec::decode(bytes, Some(ext)).unwrap();
    assert_eq!((out.sample_rate, out.channels as usize), (rate, channels), "{format:?}");
    let db = snr(&input, &out.samples, channels, delay);
    assert!(db > min_db, "{format:?} {channels}ch: {db:.1} dB");
}

#[test]
fn adpcm_round_trips() {
    for ch in [1, 2] {
        check(Format::AdpcmIma, "wav", 44_100, ch, 0, 25.0);
        check(Format::AdpcmMs, "wav", 44_100, ch, 0, 25.0);
    }
}

#[test]
fn pcm_files_round_trip() {
    for ch in [1, 2] {
        check(Format::Aiff, "aiff", 44_100, ch, 0, 70.0);
        check(Format::Caf, "caf", 48_000, ch, 0, 70.0);
    }
}

#[test]
fn vorbis_round_trips() {
    for ch in [1, 2] {
        check(Format::Vorbis, "ogg", 44_100, ch, 0, 12.0);
    }
}

#[test]
fn alac_round_trips() {
    for ch in [1, 2] {
        check(Format::Alac, "m4a", 44_100, ch, 0, 60.0);
    }
}

#[test]
fn mpeg_layers_round_trip() {
    for ch in [1, 2] {
        check(Format::Mp2, "mp2", 44_100, ch, 481, 25.0);
        check(Format::Mp2, "mp2", 48_000, ch, 481, 25.0);
        check(Format::Mp1, "mp1", 44_100, ch, 481, 25.0);
    }
}
