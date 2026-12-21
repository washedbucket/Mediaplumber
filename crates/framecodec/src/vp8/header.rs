//! Frame tag and compressed frame header (RFC 6386 sections 9, 13.4 and 17.2).
//!
//! FrameHeader:
//!
//! Everything a software or hardware decoder needs for one frame.
//!
//! - `filter_levels` and `quantizers` are already resolved per segment. `quantizers[s]` holds clamped table indices in the order y1 AC, y1 DC, y2 DC, y2 AC, chroma DC, chroma AC.
//! - `segment_tree_probs` keeps the values of the last segment map update since the key frame (zero before any).
//! - `range`, `value`, `count`, `macroblock_offset` give the boolean decoder state after the header; the offset is in bits from the start of the first partition.
//!
//! Headers:
//!
//! Holds what persists between frames: size, probabilities, the saved probabilities for frames that do not keep their updates, segment values, loop filter deltas and sign biases. A key frame resets all of it.
//!
//! `parse` works on a copy of the state and commits only on success, so a rejected packet changes nothing. Errors: packet shorter than the tag, version above 3, partition sizes outside the packet, bad key frame start code, zero size, inter frame before any key frame. A truncated last partition is accepted, an empty partition is not. `prob_skip_false` keeps its last value while skipping is off.
//!
//! Saved probabilities are restored at the start of the next frame, not at the end of the current one.

use super::bool::BoolDecoder;
use super::tables::*;
use crate::{CodecError, CodecResult};

pub type CoeffProbs = [[[[u8; 11]; 3]; 8]; 4];

#[derive(Clone, Debug)]
pub struct FrameHeader {
    pub key_frame: bool,
    pub version: u32,
    pub show: bool,
    pub width: usize,
    pub height: usize,
    pub first_partition_offset: usize,
    pub first_partition_size: usize,
    pub partition_sizes: Vec<usize>,
    pub segmentation_enabled: bool,
    pub update_segment_map: bool,
    pub update_segment_data: bool,
    pub segment_tree_probs: [u8; 3],
    pub filter_levels: [u8; 4],
    pub quantizers: [[u16; 6]; 4],
    pub simple_filter: bool,
    pub filter_level: u8,
    pub sharpness: u8,
    pub delta_enabled: bool,
    pub delta_update: bool,
    pub ref_deltas: [i8; 4],
    pub mode_deltas: [i8; 4],
    pub refresh_last: bool,
    pub refresh_golden: bool,
    pub refresh_altref: bool,
    pub copy_golden: u32,
    pub copy_altref: u32,
    pub sign_bias_golden: bool,
    pub sign_bias_altref: bool,
    pub skip_enabled: bool,
    pub prob_skip_false: u8,
    pub prob_intra: u8,
    pub prob_last: u8,
    pub prob_golden: u8,
    pub y_mode_probs: [u8; 4],
    pub uv_mode_probs: [u8; 3],
    pub mv_probs: [[u8; 19]; 2],
    pub coeff_probs: CoeffProbs,
    pub range: u8,
    pub value: u8,
    pub count: u8,
    pub macroblock_offset: usize,
}

#[derive(Clone)]
struct Probabilities {
    coeff: CoeffProbs,
    mv: [[u8; 19]; 2],
    y_mode: [u8; 4],
    uv_mode: [u8; 3],
}

impl Probabilities {
    fn defaults() -> Self {
        Probabilities { coeff: DEFAULT_COEFF_PROBS, mv: DEFAULT_MV_PROBS, y_mode: Y_MODE_PROBS, uv_mode: UV_MODE_PROBS }
    }
}

#[derive(Clone)]
struct State {
    size: Option<(usize, usize)>,
    probs: Probabilities,
    saved: Option<Probabilities>,
    segment_absolute: bool,
    segment_quant: [i32; 4],
    segment_filter: [i32; 4],
    segment_tree_probs: [u8; 3],
    prob_skip_false: u8,
    ref_deltas: [i8; 4],
    mode_deltas: [i8; 4],
    sign_bias: [bool; 2],
}

impl State {
    fn fresh() -> Self {
        State {
            size: None,
            probs: Probabilities::defaults(),
            saved: None,
            segment_absolute: false,
            segment_quant: [0; 4],
            segment_filter: [0; 4],
            segment_tree_probs: [0; 3],
            prob_skip_false: 0,
            ref_deltas: [0; 4],
            mode_deltas: [0; 4],
            sign_bias: [false; 2],
        }
    }
}

pub struct Headers {
    state: State,
}

impl Default for Headers {
    fn default() -> Self {
        Headers::new()
    }
}

fn invalid(message: &str) -> CodecError {
    CodecError::InvalidBitstream(message.to_string())
}

fn read_u24(data: &[u8]) -> usize {
    usize::from(data[0]) | usize::from(data[1]) << 8 | usize::from(data[2]) << 16
}

impl Headers {
    pub fn new() -> Headers {
        Headers { state: State::fresh() }
    }

    pub fn parse(&mut self, frame: &[u8]) -> CodecResult<FrameHeader> {
        self.parse_with_decoder(frame).map(|(header, _)| header)
    }

    pub(super) fn parse_with_decoder<'a>(&mut self, frame: &'a [u8]) -> CodecResult<(FrameHeader, BoolDecoder<'a>)> {
        if frame.len() < 3 {
            return Err(invalid("frame shorter than its tag"));
        }
        let tag = read_u24(frame);
        let key_frame = tag & 1 == 0;
        let first_partition_size = tag >> 5;
        let version = tag >> 1 & 7;
        if version > 3 {
            return Err(CodecError::UnsupportedFeature("VP8: experimental bitstream".to_string()));
        }
        let mut state = self.state.clone();
        let first_partition_offset;
        if key_frame {
            if frame.len() < 10 || frame[3..6] != [0x9d, 0x01, 0x2a] {
                return Err(invalid("bad key frame start code"));
            }
            let width = usize::from(u16::from_le_bytes([frame[6], frame[7]]) & 0x3fff);
            let height = usize::from(u16::from_le_bytes([frame[8], frame[9]]) & 0x3fff);
            if width == 0 || height == 0 {
                return Err(invalid("zero frame size"));
            }
            state = State::fresh();
            state.size = Some((width, height));
            first_partition_offset = 10;
        } else {
            first_partition_offset = 3;
            if let Some(saved) = state.saved.take() {
                state.probs = saved;
            }
        }
        let (width, height) = state.size.ok_or_else(|| invalid("inter frame before any key frame"))?;
        let partitions_at = first_partition_offset + first_partition_size;
        if partitions_at > frame.len() {
            return Err(invalid("first partition out of range"));
        }
        let mut bits = BoolDecoder::new(&frame[first_partition_offset..partitions_at]);
        if key_frame {
            bits.literal(2);
        }

        let segmentation_enabled = bits.flag();
        let (mut update_segment_map, mut update_segment_data) = (false, false);
        if segmentation_enabled {
            update_segment_map = bits.flag();
            update_segment_data = bits.flag();
            if update_segment_data {
                state.segment_absolute = bits.flag();
                for value in &mut state.segment_quant {
                    *value = bits.optional_signed(7);
                }
                for value in &mut state.segment_filter {
                    *value = bits.optional_signed(6);
                }
            }
            if update_segment_map {
                for probability in &mut state.segment_tree_probs {
                    *probability = if bits.flag() { bits.literal(8) as u8 } else { 255 };
                }
            }
        }

        let simple_filter = bits.flag();
        let filter_level = bits.literal(6) as u8;
        let sharpness = bits.literal(3) as u8;
        let delta_enabled = bits.flag();
        let mut delta_update = false;
        if delta_enabled {
            delta_update = bits.flag();
            if delta_update {
                for delta in state.ref_deltas.iter_mut().chain(&mut state.mode_deltas) {
                    if bits.flag() {
                        *delta = bits.signed(6) as i8;
                    }
                }
            }
        }

        let partition_count = 1usize << bits.literal(2);
        let base_quant = bits.literal(7) as i32;
        let mut quant_deltas = [0; 6];
        for delta in &mut quant_deltas[1..] {
            *delta = bits.optional_signed(4);
        }

        let (mut refresh_golden, mut refresh_altref, mut refresh_last) = (true, true, true);
        let (mut copy_golden, mut copy_altref) = (0, 0);
        let refresh_probs;
        if key_frame {
            refresh_probs = bits.flag();
        } else {
            refresh_golden = bits.flag();
            refresh_altref = bits.flag();
            if !refresh_golden {
                copy_golden = bits.literal(2);
            }
            if !refresh_altref {
                copy_altref = bits.literal(2);
            }
            state.sign_bias = [bits.flag(), bits.flag()];
            refresh_probs = bits.flag();
            refresh_last = bits.flag();
        }
        if !refresh_probs {
            state.saved = Some(state.probs.clone());
        }

        let coeff = state.probs.coeff.as_flattened_mut().as_flattened_mut().as_flattened_mut();
        for (probability, &update) in
            coeff.iter_mut().zip(COEFF_UPDATE_PROBS.as_flattened().as_flattened().as_flattened())
        {
            if bits.read(update) {
                *probability = bits.literal(8) as u8;
            }
        }
        let skip_enabled = bits.flag();
        if skip_enabled {
            state.prob_skip_false = bits.literal(8) as u8;
        }
        let (mut prob_intra, mut prob_last, mut prob_golden) = (0, 0, 0);
        if !key_frame {
            prob_intra = bits.literal(8) as u8;
            prob_last = bits.literal(8) as u8;
            prob_golden = bits.literal(8) as u8;
            if bits.flag() {
                for probability in &mut state.probs.y_mode {
                    *probability = bits.literal(8) as u8;
                }
            }
            if bits.flag() {
                for probability in &mut state.probs.uv_mode {
                    *probability = bits.literal(8) as u8;
                }
            }
            for (probability, &update) in
                state.probs.mv.as_flattened_mut().iter_mut().zip(MV_UPDATE_PROBS.as_flattened())
            {
                if bits.read(update) {
                    let value = bits.literal(7) as u8;
                    *probability = if value == 0 { 1 } else { value << 1 };
                }
            }
        }

        let table = partitions_at + 3 * (partition_count - 1);
        if table > frame.len() {
            return Err(invalid("partition sizes out of range"));
        }
        let mut partition_sizes = Vec::with_capacity(partition_count);
        let mut remaining = frame.len() - table;
        for index in 0..partition_count {
            let size =
                if index + 1 < partition_count { read_u24(&frame[partitions_at + 3 * index..]) } else { remaining };
            if size == 0 || size > remaining {
                return Err(invalid("partition out of range"));
            }
            remaining -= size;
            partition_sizes.push(size);
        }

        let adjusted = |base: i32, value: i32, max: i32| {
            if !segmentation_enabled {
                base
            } else if state.segment_absolute {
                value.clamp(0, max)
            } else {
                (base + value).clamp(0, max)
            }
        };
        let filter_levels = state.segment_filter.map(|v| adjusted(i32::from(filter_level), v, 63) as u8);
        let quantizers = state.segment_quant.map(|v| {
            let base = adjusted(base_quant, v, 127);
            quant_deltas.map(|delta| (base + delta).clamp(0, 127) as u16)
        });

        let consumed = bits.consumed_bits();
        let header = FrameHeader {
            key_frame,
            version: version as u32,
            show: tag >> 4 & 1 != 0,
            width,
            height,
            first_partition_offset,
            first_partition_size,
            partition_sizes,
            segmentation_enabled,
            update_segment_map,
            update_segment_data,
            segment_tree_probs: state.segment_tree_probs,
            filter_levels,
            quantizers,
            simple_filter,
            filter_level,
            sharpness,
            delta_enabled,
            delta_update,
            ref_deltas: state.ref_deltas,
            mode_deltas: state.mode_deltas,
            refresh_last,
            refresh_golden,
            refresh_altref,
            copy_golden,
            copy_altref,
            sign_bias_golden: state.sign_bias[0],
            sign_bias_altref: state.sign_bias[1],
            skip_enabled,
            prob_skip_false: state.prob_skip_false,
            prob_intra,
            prob_last,
            prob_golden,
            y_mode_probs: state.probs.y_mode,
            uv_mode_probs: state.probs.uv_mode,
            mv_probs: state.probs.mv,
            coeff_probs: state.probs.coeff,
            range: bits.range(),
            value: bits.window_top(),
            count: ((8 - consumed % 8) % 8) as u8,
            macroblock_offset: consumed,
        };
        self.state = state;
        Ok((header, bits))
    }
}
