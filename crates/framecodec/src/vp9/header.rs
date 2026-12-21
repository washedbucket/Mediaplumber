//! The uncompressed frame header. Parsing needs no decoder state except the sizes of the eight reference slots, for frames that copy their size from a reference. Values that persist between frames (loop filter deltas, segment features, bit depth of inter frames) are applied by the decoder, not here.

use super::bits::{Raw, invalid};
use crate::error::CodecResult;

pub const SWITCHABLE: u8 = 4;

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum Vp9FrameType {
    #[default]
    Key = 0,
    Inter = 1,
}

impl Vp9FrameType {
    #[must_use]
    pub fn is_keyframe(&self) -> bool {
        matches!(self, Self::Key)
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum ColorSpace {
    #[default]
    Unknown = 0,
    Bt601 = 1,
    Bt709 = 2,
    Smpte170 = 3,
    Smpte240 = 4,
    Bt2020 = 5,
    Reserved = 6,
    Srgb = 7,
}

#[derive(Debug, Clone, Default)]
pub struct LoopFilterHeader {
    pub filter_level: u8,
    pub sharpness: u8,
    pub delta_enabled: bool,
    pub delta_update: bool,
    pub ref_deltas: [i8; 4],
    pub mode_deltas: [i8; 2],
    pub ref_delta_updated: [bool; 4],
    pub mode_delta_updated: [bool; 2],
}

#[derive(Debug, Clone, Default)]
pub struct QuantHeader {
    pub base_q_idx: u8,
    pub y_dc_delta: i32,
    pub uv_dc_delta: i32,
    pub uv_ac_delta: i32,
}

impl QuantHeader {
    #[must_use]
    pub fn lossless(&self) -> bool {
        self.base_q_idx == 0 && self.y_dc_delta == 0 && self.uv_dc_delta == 0 && self.uv_ac_delta == 0
    }
}

#[derive(Debug, Clone, Default)]
pub struct SegmentationHeader {
    pub enabled: bool,
    pub update_map: bool,
    pub update_data: bool,
    pub tree_probs: [u8; 7],
    pub temporal_update: bool,
    pub pred_probs: [u8; 3],
    pub abs_delta: bool,
    pub feature_enabled: [[bool; 4]; 8],
    pub feature_data: [[i16; 4]; 8],
}

#[derive(Debug, Clone, Default)]
pub struct UncompressedHeader {
    pub frame_marker: u8,
    pub profile: u8,
    pub show_existing_frame: bool,
    pub frame_to_show: u8,
    pub frame_type: Vp9FrameType,
    pub show_frame: bool,
    pub error_resilient: bool,
    pub width: u32,
    pub height: u32,
    pub render_width: u32,
    pub render_height: u32,
    pub intra_only: bool,
    pub reset_frame_context: u8,
    pub refresh_frame_flags: u8,
    pub ref_frame_idx: [u8; 3],
    pub ref_frame_sign_bias: [bool; 4],
    pub allow_high_precision_mv: bool,
    pub interp_filter: u8,
    pub color_space: ColorSpace,
    pub color_range: bool,
    pub subsampling_x: bool,
    pub subsampling_y: bool,
    pub bit_depth: u8,
    pub refresh_frame_context: bool,
    pub frame_parallel_decoding: bool,
    pub frame_context_idx: u8,
    pub loop_filter: LoopFilterHeader,
    pub quant: QuantHeader,
    pub seg: SegmentationHeader,
    pub tile_cols_log2: u8,
    pub tile_rows_log2: u8,
    pub size_from_ref: Option<usize>,
    pub compressed_header_size: u16,
    pub uncompressed_header_bytes: usize,
}

impl UncompressedHeader {
    #[must_use]
    pub fn is_keyframe(&self) -> bool {
        self.frame_type == Vp9FrameType::Key
    }

    #[must_use]
    pub fn is_intra_only(&self) -> bool {
        self.is_keyframe() || self.intra_only
    }

    pub fn parse(data: &[u8]) -> CodecResult<Self> {
        Self::parse_with_ref_sizes(data, &[None; 8])
    }

    pub fn parse_with_ref_sizes(data: &[u8], ref_sizes: &[Option<(u32, u32)>; 8]) -> CodecResult<Self> {
        let mut r = Raw::new(data);
        let mut h = Self { bit_depth: 8, subsampling_x: true, subsampling_y: true, ..Self::default() };
        h.frame_marker = r.f(2)? as u8;
        if h.frame_marker != 2 {
            return Err(invalid("bad frame marker"));
        }
        let low = r.f(1)?;
        h.profile = (r.f(1)? << 1 | low) as u8;
        if h.profile == 3 && r.flag()? {
            return Err(invalid("reserved profile bit is set"));
        }
        h.show_existing_frame = r.flag()?;
        if h.show_existing_frame {
            h.frame_to_show = r.f(3)? as u8;
            h.uncompressed_header_bytes = r.bytes_used();
            return Ok(h);
        }
        h.frame_type = if r.flag()? { Vp9FrameType::Inter } else { Vp9FrameType::Key };
        h.show_frame = r.flag()?;
        h.error_resilient = r.flag()?;
        if h.is_keyframe() {
            sync_code(&mut r)?;
            color_config(&mut r, &mut h)?;
            frame_size(&mut r, &mut h)?;
            render_size(&mut r, &mut h)?;
            h.refresh_frame_flags = 0xFF;
        } else {
            h.intra_only = !h.show_frame && r.flag()?;
            h.reset_frame_context = if h.error_resilient { 0 } else { r.f(2)? as u8 };
            if h.intra_only {
                sync_code(&mut r)?;
                if h.profile > 0 {
                    color_config(&mut r, &mut h)?;
                } else {
                    h.color_space = ColorSpace::Bt601;
                }
                h.refresh_frame_flags = r.f(8)? as u8;
                frame_size(&mut r, &mut h)?;
                render_size(&mut r, &mut h)?;
            } else {
                h.refresh_frame_flags = r.f(8)? as u8;
                for i in 0..3 {
                    h.ref_frame_idx[i] = r.f(3)? as u8;
                    h.ref_frame_sign_bias[1 + i] = r.flag()?;
                }
                for i in 0..3 {
                    if r.flag()? {
                        let size = ref_sizes[usize::from(h.ref_frame_idx[i])]
                            .ok_or_else(|| invalid("frame size refers to an empty reference"))?;
                        (h.width, h.height) = size;
                        h.size_from_ref = Some(i);
                        break;
                    }
                }
                if h.size_from_ref.is_none() {
                    frame_size(&mut r, &mut h)?;
                }
                render_size(&mut r, &mut h)?;
                h.allow_high_precision_mv = r.flag()?;
                h.interp_filter = if r.flag()? { SWITCHABLE } else { [1, 0, 2, 3][r.f(2)? as usize] };
            }
        }
        if h.error_resilient {
            h.frame_parallel_decoding = true;
        } else {
            h.refresh_frame_context = r.flag()?;
            h.frame_parallel_decoding = r.flag()?;
        }
        h.frame_context_idx = r.f(2)? as u8;
        loop_filter(&mut r, &mut h.loop_filter)?;
        h.quant.base_q_idx = r.f(8)? as u8;
        h.quant.y_dc_delta = quant_delta(&mut r)?;
        h.quant.uv_dc_delta = quant_delta(&mut r)?;
        h.quant.uv_ac_delta = quant_delta(&mut r)?;
        segmentation(&mut r, &mut h.seg)?;
        let columns = h.width.div_ceil(64);
        let mut low = 0;
        while (64u32 << low) < columns {
            low += 1;
        }
        let mut high = 1;
        while (columns >> high) >= 4 {
            high += 1;
        }
        h.tile_cols_log2 = low;
        while h.tile_cols_log2 < high - 1 && r.flag()? {
            h.tile_cols_log2 += 1;
        }
        h.tile_rows_log2 = r.f(1)? as u8;
        if h.tile_rows_log2 != 0 {
            h.tile_rows_log2 += r.f(1)? as u8;
        }
        h.compressed_header_size = r.f(16)? as u16;
        h.uncompressed_header_bytes = r.bytes_used();
        if h.compressed_header_size == 0 {
            return Err(invalid("empty compressed header"));
        }
        Ok(h)
    }
}

fn sync_code(r: &mut Raw) -> CodecResult<()> {
    if r.f(24)? != 0x49_8342 {
        return Err(invalid("bad sync code"));
    }
    Ok(())
}

fn color_config(r: &mut Raw, h: &mut UncompressedHeader) -> CodecResult<()> {
    if h.profile >= 2 {
        h.bit_depth = if r.flag()? { 12 } else { 10 };
    }
    const SPACES: [ColorSpace; 8] = [
        ColorSpace::Unknown,
        ColorSpace::Bt601,
        ColorSpace::Bt709,
        ColorSpace::Smpte170,
        ColorSpace::Smpte240,
        ColorSpace::Bt2020,
        ColorSpace::Reserved,
        ColorSpace::Srgb,
    ];
    h.color_space = SPACES[r.f(3)? as usize];
    let odd = h.profile & 1 != 0;
    if h.color_space == ColorSpace::Srgb {
        h.color_range = true;
        if !odd {
            return Err(invalid("RGB needs profile 1 or 3"));
        }
        h.subsampling_x = false;
        h.subsampling_y = false;
        r.f(1)?;
    } else {
        h.color_range = r.flag()?;
        if odd {
            h.subsampling_x = r.flag()?;
            h.subsampling_y = r.flag()?;
            r.f(1)?;
        }
    }
    Ok(())
}

fn frame_size(r: &mut Raw, h: &mut UncompressedHeader) -> CodecResult<()> {
    h.width = r.f(16)? + 1;
    h.height = r.f(16)? + 1;
    Ok(())
}

fn render_size(r: &mut Raw, h: &mut UncompressedHeader) -> CodecResult<()> {
    if r.flag()? {
        h.render_width = r.f(16)? + 1;
        h.render_height = r.f(16)? + 1;
    } else {
        h.render_width = h.width;
        h.render_height = h.height;
    }
    Ok(())
}

fn loop_filter(r: &mut Raw, lf: &mut LoopFilterHeader) -> CodecResult<()> {
    lf.filter_level = r.f(6)? as u8;
    lf.sharpness = r.f(3)? as u8;
    lf.delta_enabled = r.flag()?;
    if lf.delta_enabled {
        lf.delta_update = r.flag()?;
        if lf.delta_update {
            for i in 0..4 {
                lf.ref_delta_updated[i] = r.flag()?;
                if lf.ref_delta_updated[i] {
                    lf.ref_deltas[i] = r.signed(6)? as i8;
                }
            }
            for i in 0..2 {
                lf.mode_delta_updated[i] = r.flag()?;
                if lf.mode_delta_updated[i] {
                    lf.mode_deltas[i] = r.signed(6)? as i8;
                }
            }
        }
    }
    Ok(())
}

fn quant_delta(r: &mut Raw) -> CodecResult<i32> {
    if r.flag()? { r.signed(4) } else { Ok(0) }
}

fn segmentation(r: &mut Raw, seg: &mut SegmentationHeader) -> CodecResult<()> {
    seg.tree_probs = [255; 7];
    seg.pred_probs = [255; 3];
    seg.enabled = r.flag()?;
    if !seg.enabled {
        return Ok(());
    }
    seg.update_map = r.flag()?;
    if seg.update_map {
        for p in &mut seg.tree_probs {
            if r.flag()? {
                *p = r.f(8)? as u8;
            }
        }
        seg.temporal_update = r.flag()?;
        if seg.temporal_update {
            for p in &mut seg.pred_probs {
                if r.flag()? {
                    *p = r.f(8)? as u8;
                }
            }
        }
    }
    seg.update_data = r.flag()?;
    if seg.update_data {
        seg.abs_delta = r.flag()?;
        for segment in 0..8 {
            for (feature, (bits, signed)) in [(8, true), (6, true), (2, false), (0, false)].into_iter().enumerate() {
                if r.flag()? {
                    seg.feature_enabled[segment][feature] = true;
                    let mut value = r.f(bits)? as i16;
                    if signed && r.flag()? {
                        value = -value;
                    }
                    seg.feature_data[segment][feature] = value;
                }
            }
        }
    }
    Ok(())
}
