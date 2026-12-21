//! One entry point that decodes any common audio file: MP3 (and MP1/MP2), AAC-LC, ALAC, Vorbis, FLAC, ADPCM and PCM
//! from MP3/ADTS, MP4/M4A, Ogg, Matroska/WebM, WAV, AIFF and CAF through Symphonia, plus Opus in Ogg, WebM and
//! Matroska through the Opus module.

use std::io::Cursor;

use symphonia::core::codecs::audio::AudioDecoderOptions;
use symphonia::core::errors::Error as SymError;
use symphonia::core::formats::probe::Hint;
use symphonia::core::formats::{FormatOptions, FormatReader, TrackType};
use symphonia::core::io::MediaSourceStream;
use symphonia::core::meta::MetadataOptions;

use crate::core::{MediaError, Result};
use crate::{flac, mkv, opus};

fn err(s: impl std::fmt::Display) -> MediaError {
    MediaError::Codec(format!("audio: {s}"))
}

#[derive(Debug, Clone, PartialEq)]
pub struct TrackInfo {
    pub id: u32,
    pub codec: String,
    pub sample_rate: u32,
    pub channels: u32,
    /// Length in sample frames, when the container says.
    pub frames: Option<u64>,
    pub language: Option<String>,
}

#[derive(Debug, Clone)]
pub struct Probe {
    pub format: String,
    pub tracks: Vec<TrackInfo>,
}

#[derive(Debug, Clone)]
pub struct Decoded {
    pub codec: String,
    pub sample_rate: u32,
    pub channels: u32,
    /// Interleaved samples scaled to -1..1.
    pub samples: Vec<f32>,
}

impl Decoded {
    pub fn duration(&self) -> f64 {
        self.samples.len() as f64 / self.channels.max(1) as f64 / self.sample_rate.max(1) as f64
    }
}

fn open(data: Vec<u8>, extension: Option<&str>) -> Result<Box<dyn FormatReader>> {
    let mut hint = Hint::new();
    if let Some(ext) = extension {
        hint.with_extension(ext.trim_start_matches('.'));
    }
    let mss = MediaSourceStream::new(Box::new(Cursor::new(data)), Default::default());
    symphonia::default::get_probe()
        .probe(&hint, mss, FormatOptions::default(), MetadataOptions::default())
        .map_err(|e| MediaError::UnsupportedFormat(e.to_string()))
}

fn codec_name(id: symphonia::core::codecs::audio::AudioCodecId) -> String {
    symphonia::default::get_codecs()
        .get_audio_decoder(id)
        .map(|r| r.codec.info.short_name.to_string())
        .unwrap_or_else(|| format!("{id:?}"))
}

fn is_ogg_opus(data: &[u8]) -> bool {
    data.starts_with(b"OggS") && data.windows(8).take(512).any(|w| w == b"OpusHead")
}

fn is_matroska(data: &[u8]) -> bool {
    data.starts_with(&[0x1a, 0x45, 0xdf, 0xa3])
}

/// Lists the audio tracks a file holds without decoding them.
pub fn probe(data: Vec<u8>, extension: Option<&str>) -> Result<Probe> {
    if is_ogg_opus(&data) {
        let packets = crate::ogg::read(&data)?;
        let head = packets
            .iter()
            .find(|p| p.data.starts_with(b"OpusHead"))
            .map(|p| opus::Head::parse(&p.data))
            .transpose()?
            .ok_or_else(|| err("no Opus header"))?;
        let end =
            packets.iter().rev().find(|p| p.granule >= 0).map(|p| (p.granule - head.pre_skip as i64).max(0) as u64);
        return Ok(Probe {
            format: "ogg".into(),
            tracks: vec![TrackInfo {
                id: 0,
                codec: "opus".into(),
                sample_rate: opus::RATE,
                channels: head.channels as u32,
                frames: end,
                language: None,
            }],
        });
    }
    if is_matroska(&data) {
        if let Ok(m) = mkv::read(&data) {
            if m.tracks.iter().any(|t| t.codec == "A_OPUS") {
                let tracks = m
                    .tracks
                    .iter()
                    .filter(|t| t.kind == mkv::Kind::Audio)
                    .map(|t| TrackInfo {
                        id: t.number as u32,
                        codec: t.codec.trim_start_matches("A_").to_lowercase(),
                        sample_rate: t.sample_rate as u32,
                        channels: t.channels,
                        frames: Some((m.duration * t.sample_rate) as u64),
                        language: Some(t.language.clone()),
                    })
                    .collect();
                return Ok(Probe { format: m.doc_type, tracks });
            }
        }
    }
    let reader = open(data, extension)?;
    let tracks = reader
        .tracks()
        .iter()
        .filter_map(|t| {
            let p = t.codec_params.as_ref()?.audio()?;
            Some(TrackInfo {
                id: t.id,
                codec: codec_name(p.codec),
                sample_rate: p.sample_rate.unwrap_or(0),
                channels: p.channels.as_ref().map(|c| c.count() as u32).unwrap_or(0),
                frames: t.num_frames,
                language: t.language.clone(),
            })
        })
        .collect();
    Ok(Probe { format: reader.format_info().short_name.to_string(), tracks })
}

fn decode_matroska_opus(data: &[u8]) -> Result<Option<Decoded>> {
    let m = match mkv::read(data) {
        Ok(m) => m,
        Err(_) => return Ok(None),
    };
    let Some(track) = m.tracks.iter().find(|t| t.kind == mkv::Kind::Audio) else { return Ok(None) };
    if track.codec != "A_OPUS" {
        return Ok(None);
    }
    let head = opus::Head::parse(&track.private)?;
    let mut dec = opus::PacketDecoder::new(head.clone())?;
    let mut samples = Vec::new();
    for f in m.frames.iter().filter(|f| f.track == track.number) {
        dec.decode(&f.data, &mut samples)?;
    }
    let ch = head.channels as usize;
    samples.drain(..(head.pre_skip as usize * ch).min(samples.len()));
    if m.duration > 0.0 {
        samples.truncate(((m.duration * opus::RATE as f64).round() as usize * ch).min(samples.len()));
    }
    Ok(Some(Decoded { codec: "opus".into(), sample_rate: opus::RATE, channels: ch as u32, samples }))
}

/// Decodes the default audio track of a file into interleaved floats. `extension` (like "mp3" or "m4a") helps
/// formats that have no magic number, such as raw ADTS AAC.
pub fn decode(data: Vec<u8>, extension: Option<&str>) -> Result<Decoded> {
    if is_ogg_opus(&data) {
        let d = opus::decode(&data)?;
        return Ok(Decoded {
            codec: "opus".into(),
            sample_rate: d.sample_rate,
            channels: d.channels,
            samples: d.samples,
        });
    }
    if is_matroska(&data) {
        if let Some(d) = decode_matroska_opus(&data)? {
            return Ok(d);
        }
    }
    if data.starts_with(b"fLaC") {
        if let Ok(d) = flac::decode(&data) {
            let step = 1.0 / (1u64 << (d.info.bits_per_sample.clamp(1, 32) - 1)) as f32;
            return Ok(Decoded {
                codec: "flac".into(),
                sample_rate: d.info.sample_rate,
                channels: d.info.channels,
                samples: d.samples.iter().map(|&s| s as f32 * step).collect(),
            });
        }
    }
    let mut reader = open(data, extension)?;
    let track = reader.default_track(TrackType::Audio).ok_or_else(|| err("no audio track"))?;
    let params = track.codec_params.as_ref().and_then(|p| p.audio()).ok_or_else(|| err("no audio parameters"))?.clone();
    let track_id = track.id;
    let frames = track.num_frames.unwrap_or(0).min(1 << 26) as usize;
    let codec = codec_name(params.codec);
    let mut decoder = symphonia::default::get_codecs()
        .make_audio_decoder(&params, &AudioDecoderOptions::default())
        .map_err(|e| MediaError::UnsupportedCodec(format!("{codec}: {e}")))?;
    let mut samples = Vec::with_capacity(frames * params.channels.as_ref().map_or(2, |c| c.count().min(8)));
    let mut chunk: Vec<f32> = Vec::new();
    let mut rate = params.sample_rate.unwrap_or(0);
    let mut channels = params.channels.as_ref().map(|c| c.count() as u32).unwrap_or(0);
    loop {
        let packet = match reader.next_packet() {
            Ok(Some(p)) => p,
            Ok(None) => break,
            Err(SymError::IoError(e)) if e.kind() == std::io::ErrorKind::UnexpectedEof => break,
            Err(SymError::ResetRequired) => {
                decoder.reset();
                continue;
            }
            Err(e) => return Err(err(e)),
        };
        if packet.track_id != track_id {
            continue;
        }
        match decoder.decode(&packet) {
            Ok(buf) => {
                rate = buf.spec().rate();
                channels = buf.spec().channels().count() as u32;
                chunk.clear();
                buf.copy_to_vec_interleaved(&mut chunk);
                let cut = |n: u32| (n as usize * channels as usize).min(chunk.len());
                let (head, tail) = (cut(packet.trim_start), cut(packet.trim_end));
                samples.extend_from_slice(&chunk[head..chunk.len() - tail.min(chunk.len() - head)]);
            }
            // A damaged frame is skipped the way players do.
            Err(SymError::DecodeError(_)) => continue,
            Err(e) => return Err(err(e)),
        }
    }
    if channels == 0 || rate == 0 {
        return Err(err("the stream decoded to nothing"));
    }
    Ok(Decoded { codec, sample_rate: rate, channels, samples })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn decodes_wav_and_opus() {
        let tone: Vec<f32> = (0..4800).map(|i| (i as f32 * 0.05).sin() * 0.3).collect();
        let wav = crate::wav::write(&tone, 48_000, 1, crate::wav::Sample::I16);
        let d = decode(wav, Some("wav")).unwrap();
        assert_eq!((d.sample_rate, d.channels, d.samples.len()), (48_000, 1, 4800));
        let o = crate::opus::encode(&tone, 48_000, 1, 64_000).unwrap();
        let p = probe(o.clone(), None).unwrap();
        assert_eq!(p.tracks[0].codec, "opus");
        assert_eq!(decode(o, None).unwrap().samples.len(), 4800);
    }
}
