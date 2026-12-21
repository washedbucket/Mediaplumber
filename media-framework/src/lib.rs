//! The Rust media framework: containers, codecs, H.264, audio and video processing in pure Rust, with no FFmpeg.

pub use plumb_codec::audio;
pub use plumb_codec::codec;
pub use plumb_codec::video;
pub use plumb_core::bitstream;
pub use plumb_core::core;
pub use plumb_format::format;
pub use plumb_h264::entropy;
pub use plumb_h264::error_resilience;
pub use plumb_h264::h264;
pub use plumb_h264::h264enc;
pub use plumb_h264::macroblock;
pub use plumb_h264::motion;
pub use plumb_h264::reconstruction;
pub use plumb_h264::slice;
pub use plumb_h264::transform;

pub use image;
pub use plumb_audiodec::audiodec;
pub use plumb_audioenc::audioenc;
pub use plumb_av1::av1;
pub use plumb_dsp::dsp;
pub use plumb_flac::flac;
pub use plumb_h264::h264dec;
pub use plumb_hevc::hevc;
pub use plumb_mkv::mkv;
pub use plumb_mp4::mp4;
pub use plumb_ogg::ogg;
pub use plumb_opus::opus;
pub use plumb_pipeline::pipeline;
pub use plumb_scale::scale;
pub use plumb_stream::stream;
pub use plumb_videodec::hw;
pub use plumb_videodec::videodec;
pub use plumb_wav::wav;
pub use plumb_y4m::y4m;

pub use audio::{AudioBuffer, AudioProcessor};
pub use bitstream::{
    BitStreamReader, BitStreamWriter, NalParser, NalUnit, add_emulation_prevention, remove_emulation_prevention,
};
pub use codec::{Codec, CodecContext, Decoder, Encoder};
pub use core::*;
pub use entropy::{
    CABAC_CONTEXTS, CabacDecoder, CabacEncoder, CavlcDecoder, CavlcEncoder, ContextModel, StatisticsModel, ZIGZAG_4X4,
    decode_exp_golomb, decode_run_length, decode_se, encode_exp_golomb, encode_run_length, init_context_models,
};
pub use error_resilience::{
    ConcealmentStrategy, DataPartitioner, ErrorConcealment, ErrorDetector, ErrorSeverity, ErrorType, IntraRefresh,
    PartitionType, RecoveryMechanism, ResilientDecoderState,
};
pub use format::{Demuxer, FormatContext, Muxer};
pub use h264::{FrameBuffer, H264DecoderState, NalHeader, NalUnitType, PictureParameterSet, SequenceParameterSet};
pub use macroblock::{
    Intra4x4PredMode, Intra8x8PredMode, Intra16x16PredMode, Macroblock, MbPrediction, MbType, MotionVector, NcGrid,
    ResidualData, SubMbType, intra_4x4_predict_dc, intra_4x4_predict_horizontal, intra_4x4_predict_vertical,
    intra_16x16_predict_dc, intra_16x16_predict_horizontal, intra_16x16_predict_plane, intra_16x16_predict_vertical,
    predict_motion_vector,
};
pub use motion::{
    MotionVectorField, ReferenceFrame, ReferenceFrameManager, bidirectional_motion_compensate_8x8,
    motion_compensate_8x8, motion_compensate_16x16, refine_motion_vector,
};
pub use reconstruction::FrameReconstructor;
pub use slice::{DecodedPictureBuffer, RefPicEntry, ReferencePictureList, SliceData, SliceDataParser, SliceHeader};
pub use transform::{
    deblocking_filter_edge, dequantize_4x4, dequantize_dc_scalar, dequantize_scalar, get_deblocking_params,
    get_quantization_matrix_qp26, hadamard_transform_2x2, hadamard_transform_4x4, hadamard_transform_4x4_dc,
    hadamard_transform_8x8, inverse_hadamard_transform_2x2, inverse_hadamard_transform_4x4,
    inverse_hadamard_transform_4x4_dc, inverse_hadamard_transform_8x8, quantize_4x4, quantize_dc_scalar,
    quantize_scalar,
};
pub use video::{VideoBuffer, VideoProcessor};
