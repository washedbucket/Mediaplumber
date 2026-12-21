//! MP4 reading on files made by ffmpeg: the tables match the known contents.

use rust_media_framework::mp4;
use std::fs::File;

fn open(name: &str) -> (File, mp4::Movie) {
    let mut f = File::open(format!("{}/tests/data/{name}", env!("CARGO_MANIFEST_DIR"))).unwrap();
    let movie = mp4::read(&mut f).unwrap();
    (f, movie)
}

/// Files made by ffmpeg (libx264 High with B-frames and AAC): the tables match the known contents.
#[test]
fn reads_ffmpeg_h264_and_aac() {
    let (mut f, movie) = open("h264_aac.mp4");
    let v = movie.video().unwrap();
    assert_eq!((v.width, v.height, v.samples.len()), (320, 240, 50));
    assert!(v.codec.starts_with("avc1.64"), "{}", v.codec);
    assert_eq!(v.samples.iter().filter(|s| s.key).count(), 2);
    // With B-frames presentation order differs from decode order, and the edit list puts the first frame at 0.
    assert!(v.samples.iter().any(|s| s.pts != s.dts));
    assert_eq!(v.samples.iter().map(|s| s.pts).min(), Some(0));
    let mut pts: Vec<i64> = v.samples.iter().map(|s| s.pts).collect();
    pts.sort();
    let step = pts[1] - pts[0];
    assert!(pts.windows(2).all(|w| w[1] - w[0] == step), "frames are evenly spaced");
    let (sets, length) = mp4::avcc_parameter_sets(&v.description).unwrap();
    assert_eq!(length, 4);
    assert_eq!(sets[4] & 0x1f, 7, "the first parameter set is the SPS");
    let first = mp4::sample_bytes(&mut f, &v.samples[0]).unwrap();
    let nals = mp4::length_prefixed_nals(&first, length);
    assert!(nals.iter().any(|n| n[0] & 0x1f == 5), "the first sample holds an IDR slice");
    let a = movie.audio().unwrap();
    assert_eq!((a.codec.as_str(), a.sample_rate, a.channels), ("mp4a.40.2", 48000, 1));
    assert!(a.description.len() >= 2 && a.description[0] >> 3 == 2, "an AAC-LC AudioSpecificConfig");
    assert!((movie.duration_seconds() - 2.0).abs() < 0.1);
}

#[test]
fn reads_faststart_files_and_rewrites_them() {
    let (mut f, movie) = open("faststart.mp4");
    let v = movie.video().unwrap().clone();
    assert_eq!(v.samples.len(), 30);
    let mut w = mp4::Writer::new(std::io::Cursor::new(Vec::new())).unwrap();
    let t = w.add_track(
        mp4::TrackSetup::H264 { width: v.width, height: v.height, avcc: v.description.clone() },
        v.timescale,
    );
    for s in &v.samples {
        let data = mp4::sample_bytes(&mut f, s).unwrap();
        w.write_sample(t, &data, s.duration, (s.pts - s.dts) as i32, s.key).unwrap();
    }
    let bytes = w.finish().unwrap().into_inner();
    let back = mp4::read(&mut std::io::Cursor::new(&bytes)).unwrap();
    let b = back.video().unwrap();
    assert_eq!(b.samples.len(), 30);
    assert_eq!(b.codec, v.codec);
}
