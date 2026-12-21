//! Writes packets into every container that takes them and reads them back.

use rust_media_framework::{CodecParameters, FormatContext, MediaType, Packet, PacketFlags, Rational};

fn packet(data: &[u8], pts: i64) -> Packet {
    Packet {
        stream_index: 0,
        data: data.to_vec(),
        pts: Some(pts),
        dts: Some(pts),
        duration: None,
        flags: PacketFlags { key_frame: true, corrupt: false, discard: false },
    }
}

fn round_trip(format: &str, stream: &CodecParameters, packets: &[Packet]) -> (CodecParameters, Vec<Packet>) {
    let mut file = Vec::new();
    let mut muxer = FormatContext::new_muxer(format).unwrap();
    muxer.add_stream(stream).unwrap();
    muxer.write_header(&mut file).unwrap();
    for p in packets {
        muxer.write_packet(&mut file, p).unwrap();
    }
    muxer.write_trailer(&mut file).unwrap();
    let mut input = std::io::Cursor::new(&file);
    let mut demuxer = FormatContext::new_demuxer(format).unwrap();
    demuxer.open_input(&mut input).unwrap();
    let params = demuxer.streams()[0].parameters.clone();
    let mut out = Vec::new();
    while let Some(p) = demuxer.read_packet(&mut input).unwrap() {
        out.push(p);
    }
    (params, out)
}

#[test]
fn annex_b_h264_is_stored_with_its_avcc_record() {
    let unit = [0, 0, 0, 1, 0x67, 0x42, 0, 0x1e, 0xaa, 0, 0, 0, 1, 0x68, 0xce, 0x38, 0, 0, 0, 1, 0x65, 0x88, 0x84];
    let stream = CodecParameters {
        codec_type: MediaType::Video,
        codec_id: "h264".into(),
        width: Some(16),
        height: Some(16),
        time_base: Some(Rational::new(1, 25)),
        ..Default::default()
    };
    for format in ["mp4", "mkv"] {
        let (params, out) = round_trip(format, &stream, &[packet(&unit, 0), packet(&unit, 1)]);
        assert_eq!(params.codec_id, "h264", "{format}");
        assert_eq!(&params.extra_data.unwrap()[..4], &[1, 0x42, 0, 0x1e], "{format}");
        assert_eq!(out.len(), 2, "{format}");
        assert_eq!(&out[0].data[..5], &[0, 0, 0, 5, 0x67], "{format}");
    }
}

#[test]
fn opus_packets_survive_every_audio_container() {
    let stream = CodecParameters {
        codec_type: MediaType::Audio,
        codec_id: "opus".into(),
        sample_rate: Some(48_000),
        channels: Some(2),
        time_base: Some(Rational::new(1, 48_000)),
        ..Default::default()
    };
    let packets = [packet(&[0xfc, 1, 2], 0), packet(&[0xfc, 3, 4], 960)];
    for format in ["mp4", "mkv", "webm", "ogg"] {
        let (params, out) = round_trip(format, &stream, &packets);
        assert_eq!(params.codec_id, "opus", "{format}");
        let data: Vec<&[u8]> = out.iter().map(|p| p.data.as_slice()).collect();
        assert_eq!(data, [&[0xfc, 1, 2][..], &[0xfc, 3, 4]], "{format}");
    }
}
