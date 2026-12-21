//! AV1 sequence and frame headers, read for a hardware decoder that decodes the tiles itself. The reference frames'
//! state that headers inherit (order hints, sizes, segmentation, loop filter deltas, global motion, film grain) is
//! kept here, and updated as each frame's header is read, since none of it depends on the pixels.
//!
//! Current limit: a global motion's `invalid` (shear) flag is left to the driver; large-scale tile streams are not read.

use super::bits::{Bits, bad};
use crate::core::Result;

pub const KEY: u32 = 0;
pub const INTER: u32 = 1;
pub const INTRA_ONLY: u32 = 2;
pub const SWITCH: u32 = 3;
const NONE: u32 = 7;
const SELECT: u32 = 2;
/// Index into the per-reference arrays: ALTREF is 7.
const GOLDEN: usize = 4;
const ALTREF: usize = 7;
const WARP_ONE: i32 = 1 << 16;

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Sequence {
    pub profile: u32,
    pub still: bool,
    pub reduced: bool,
    pub operating_idc: Vec<u32>,
    pub decoder_model_present: Vec<bool>,
    pub decoder_model_info: bool,
    pub equal_picture_interval: bool,
    pub frame_presentation_bits: u32,
    pub removal_time_bits: u32,
    pub width_bits: u32,
    pub height_bits: u32,
    pub max_width: u32,
    pub max_height: u32,
    pub frame_ids: bool,
    pub delta_id_bits: u32,
    pub id_bits: u32,
    pub use_128: bool,
    pub filter_intra: bool,
    pub intra_edge: bool,
    pub interintra: bool,
    pub masked: bool,
    pub warped: bool,
    pub dual_filter: bool,
    pub order_hint: bool,
    pub jnt_comp: bool,
    pub ref_frame_mvs: bool,
    pub force_screen_content: u32,
    pub force_integer_mv: u32,
    pub order_hint_bits: u32,
    pub superres: bool,
    pub cdef: bool,
    pub restoration: bool,
    pub bit_depth: u32,
    pub mono: bool,
    pub color_range: bool,
    pub sx: u32,
    pub sy: u32,
    pub matrix: u32,
    pub chroma_position: u32,
    pub separate_uv_delta_q: bool,
    pub film_grain_present: bool,
}

impl Sequence {
    fn planes(&self) -> usize {
        if self.mono { 1 } else { 3 }
    }

    pub fn parse(payload: &[u8]) -> Result<Sequence> {
        let mut b = Bits::new(payload);
        let mut s = Sequence { profile: b.get(3)?, still: b.flag()?, reduced: b.flag()?, ..Sequence::default() };
        if s.reduced {
            b.get(5)?;
            s.operating_idc = vec![0];
            s.decoder_model_present = vec![false];
        } else {
            let mut delay_bits = 0;
            if b.flag()? {
                b.get(32)?;
                b.get(32)?;
                s.equal_picture_interval = b.flag()?;
                if s.equal_picture_interval {
                    b.uvlc()?;
                }
                s.decoder_model_info = b.flag()?;
                if s.decoder_model_info {
                    delay_bits = b.get(5)? + 1;
                    b.get(32)?;
                    s.removal_time_bits = b.get(5)? + 1;
                    s.frame_presentation_bits = b.get(5)? + 1;
                }
            }
            let display_delay = b.flag()?;
            for _ in 0..=b.get(5)? {
                s.operating_idc.push(b.get(12)?);
                if b.get(5)? > 7 {
                    b.get(1)?;
                }
                let present = s.decoder_model_info && b.flag()?;
                if present {
                    b.get(delay_bits)?;
                    b.get(delay_bits)?;
                    b.get(1)?;
                }
                s.decoder_model_present.push(present);
                if display_delay && b.flag()? {
                    b.get(4)?;
                }
            }
        }
        s.width_bits = b.get(4)? + 1;
        s.height_bits = b.get(4)? + 1;
        s.max_width = b.get(s.width_bits)? + 1;
        s.max_height = b.get(s.height_bits)? + 1;
        if !s.reduced {
            s.frame_ids = b.flag()?;
        }
        if s.frame_ids {
            s.delta_id_bits = b.get(4)? + 2;
            s.id_bits = b.get(3)? + 1 + s.delta_id_bits;
        }
        s.use_128 = b.flag()?;
        s.filter_intra = b.flag()?;
        s.intra_edge = b.flag()?;
        s.force_screen_content = SELECT;
        s.force_integer_mv = SELECT;
        if !s.reduced {
            s.interintra = b.flag()?;
            s.masked = b.flag()?;
            s.warped = b.flag()?;
            s.dual_filter = b.flag()?;
            s.order_hint = b.flag()?;
            if s.order_hint {
                s.jnt_comp = b.flag()?;
                s.ref_frame_mvs = b.flag()?;
            }
            if !b.flag()? {
                s.force_screen_content = b.get(1)?;
            }
            if s.force_screen_content > 0 && !b.flag()? {
                s.force_integer_mv = b.get(1)?;
            }
            if s.order_hint {
                s.order_hint_bits = b.get(3)? + 1;
            }
        }
        s.superres = b.flag()?;
        s.cdef = b.flag()?;
        s.restoration = b.flag()?;
        // color_config
        let high = b.flag()?;
        s.bit_depth = if s.profile == 2 && high {
            if b.flag()? { 12 } else { 10 }
        } else if high {
            10
        } else {
            8
        };
        s.mono = s.profile != 1 && b.flag()?;
        let (mut cp, mut tc) = (2, 2);
        s.matrix = 2;
        if b.flag()? {
            (cp, tc, s.matrix) = (b.get(8)?, b.get(8)?, b.get(8)?);
        }
        (s.sx, s.sy) = (1, 1);
        if s.mono {
            s.color_range = b.flag()?;
        } else if (cp, tc, s.matrix) == (1, 13, 0) {
            (s.color_range, s.sx, s.sy) = (true, 0, 0);
        } else {
            s.color_range = b.flag()?;
            match s.profile {
                0 => {}
                1 => (s.sx, s.sy) = (0, 0),
                _ if s.bit_depth == 12 => {
                    s.sx = b.get(1)?;
                    s.sy = if s.sx == 1 { b.get(1)? } else { 0 };
                }
                _ => s.sy = 0,
            }
            if s.sx == 1 && s.sy == 1 {
                s.chroma_position = b.get(2)?;
            }
        }
        if !s.mono {
            s.separate_uv_delta_q = b.flag()?;
        }
        s.film_grain_present = b.flag()?;
        Ok(s)
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Warp {
    pub kind: u32,
    pub matrix: [i32; 6],
}

impl Warp {
    const IDENTITY: Warp = Warp { kind: 0, matrix: [0, 0, WARP_ONE, 0, 0, WARP_ONE] };
}

#[derive(Clone, Copy, Debug)]
pub struct Segmentation {
    pub enabled: bool,
    pub update_map: bool,
    pub temporal_update: bool,
    pub update_data: bool,
    pub mask: [u8; 8],
    pub data: [[i16; 8]; 8],
}

#[derive(Clone, Debug, Default)]
pub struct FilmGrain {
    pub apply: bool,
    pub seed: u16,
    pub chroma_from_luma: bool,
    pub scaling_minus_8: u32,
    pub ar_lag: u32,
    pub ar_shift_minus_6: u32,
    pub scale_shift: u32,
    pub overlap: bool,
    pub clip_restricted: bool,
    pub y_points: Vec<(u8, u8)>,
    pub cb_points: Vec<(u8, u8)>,
    pub cr_points: Vec<(u8, u8)>,
    pub ar_y: [i8; 24],
    pub ar_cb: [i8; 25],
    pub ar_cr: [i8; 25],
    pub cb_mult: u8,
    pub cb_luma_mult: u8,
    pub cb_offset: u16,
    pub cr_mult: u8,
    pub cr_luma_mult: u8,
    pub cr_offset: u16,
}

/// What one frame header says, with the decisions that came from earlier frames made.
#[derive(Clone, Debug)]
pub struct Frame {
    /// A frame already decoded is shown again: the slot it is in.
    pub show_existing: Option<usize>,
    pub frame_type: u32,
    pub show: bool,
    pub showable: bool,
    pub error_resilient: bool,
    pub disable_cdf_update: bool,
    pub allow_screen_content: bool,
    pub force_integer_mv: bool,
    pub allow_intrabc: bool,
    pub use_superres: bool,
    pub superres_denominator: u32,
    pub allow_high_precision_mv: bool,
    pub motion_mode_switchable: bool,
    pub use_ref_frame_mvs: bool,
    pub disable_frame_end_update_cdf: bool,
    pub uniform_tiles: bool,
    pub allow_warped_motion: bool,
    pub interp_filter: u32,
    pub order_hint: u32,
    pub primary_ref_frame: u32,
    pub refresh: u32,
    pub ref_idx: [u32; 7],
    /// Width before the superres downscale, the size the picture is output at.
    pub upscaled_width: u32,
    pub width: u32,
    pub height: u32,
    pub tile_cols: u32,
    pub tile_rows: u32,
    pub tile_cols_log2: u32,
    pub tile_rows_log2: u32,
    /// Superblocks across each tile column and down each tile row.
    pub col_sbs: Vec<u32>,
    pub row_sbs: Vec<u32>,
    pub context_update_tile: u32,
    pub tile_size_bytes: u32,
    pub base_q_idx: u32,
    pub delta_q: [i32; 5],
    pub qm: Option<[u32; 3]>,
    pub segmentation: Segmentation,
    pub delta_q_present: bool,
    pub delta_q_res: u32,
    pub delta_lf_present: bool,
    pub delta_lf_res: u32,
    pub delta_lf_multi: bool,
    pub filter_level: [u32; 4],
    pub sharpness: u32,
    pub lf_delta_enabled: bool,
    pub lf_delta_update: bool,
    pub ref_deltas: [i8; 8],
    pub mode_deltas: [i8; 2],
    pub cdef_damping_minus_3: u32,
    pub cdef_bits: u32,
    pub cdef_y: [u8; 8],
    pub cdef_uv: [u8; 8],
    /// Remapped to VA-API's: 0 none, 1 Wiener, 2 self-guided, 3 switchable.
    pub restoration: [u32; 3],
    pub lr_unit_shift: u32,
    pub lr_uv_shift: u32,
    pub tx_mode: u32,
    pub reference_select: bool,
    pub skip_mode_present: bool,
    pub reduced_tx_set: bool,
    /// Global motion of LAST to ALTREF.
    pub warps: [Warp; 7],
    pub grain: FilmGrain,
    /// Whole bytes the header took, which byte alignment ends.
    pub header_bytes: usize,
    /// The order hint of each reference name (index 1 is LAST, 7 ALTREF).
    pub order_hints: [u8; 8],
    /// The two frames skip mode averages, as reference names.
    pub skip_mode_frames: [u8; 2],
    pub size_override: bool,
    pub short_signaling: bool,
    pub render_different: bool,
    pub uses_lr: bool,
    pub uses_chroma_lr: bool,
    pub coded_denom: u32,
    /// The eight slots as they were when this frame began.
    pub slots: Vec<SlotInfo>,
}

/// What a reference slot holds.
#[derive(Clone, Debug, Default)]
pub struct SlotInfo {
    pub valid: bool,
    pub frame_type: u32,
    pub order_hint: u32,
    pub saved_order_hints: [u8; 8],
    pub disable_end_cdf: bool,
    pub segmentation: bool,
}

#[derive(Clone)]
struct Slot {
    valid: bool,
    frame_type: u32,
    upscaled_width: u32,
    width: u32,
    height: u32,
    render: (u32, u32),
    order_hint: u32,
    warps: [Warp; 7],
    ref_deltas: [i8; 8],
    mode_deltas: [i8; 2],
    mask: [u8; 8],
    data: [[i16; 8]; 8],
    grain: FilmGrain,
    saved_order_hints: [u8; 8],
    disable_end_cdf: bool,
    segmentation: bool,
}

const DEFAULT_DELTAS: [i8; 8] = [1, 0, 0, 0, -1, 0, -1, -1];

impl Slot {
    fn empty() -> Slot {
        Slot {
            valid: false,
            frame_type: KEY,
            upscaled_width: 0,
            width: 0,
            height: 0,
            render: (0, 0),
            order_hint: 0,
            warps: [Warp::IDENTITY; 7],
            ref_deltas: DEFAULT_DELTAS,
            mode_deltas: [0; 2],
            mask: [0; 8],
            data: [[0; 8]; 8],
            grain: FilmGrain::default(),
            saved_order_hints: [0; 8],
            disable_end_cdf: false,
            segmentation: false,
        }
    }
}

/// Reads the headers of a stream's frames, keeping what they carry over.
pub struct Headers {
    pub sequence: Option<Sequence>,
    slots: Vec<Slot>,
}

impl Default for Headers {
    fn default() -> Self {
        Headers::new()
    }
}

fn tile_log2(block: u32, target: u32) -> u32 {
    let mut k = 0;
    while (block << k) < target {
        k += 1;
    }
    k
}

fn ns(b: &mut Bits, n: u32) -> Result<u32> {
    let w = 32 - n.leading_zeros();
    let m = (1u32 << w) - n;
    let v = b.get(w - 1)?;
    if v < m {
        return Ok(v);
    }
    Ok((v << 1) - m + b.get(1)?)
}

fn su(b: &mut Bits, n: u32) -> Result<i32> {
    let v = b.get(n)? as i32;
    let sign = 1i32 << (n - 1);
    Ok(if v & sign != 0 { v - 2 * sign } else { v })
}

fn inverse_recenter(r: i32, v: i32) -> i32 {
    if v > 2 * r {
        v
    } else if v & 1 != 0 {
        r - ((v + 1) >> 1)
    } else {
        r + (v >> 1)
    }
}

fn subexp(b: &mut Bits, symbols: i32) -> Result<i32> {
    let (mut i, mut mk, k) = (0, 0, 3);
    loop {
        let bits = if i > 0 { k + i - 1 } else { k };
        let a = 1 << bits;
        if symbols <= mk + 3 * a {
            return Ok(ns(b, (symbols - mk) as u32)? as i32 + mk);
        }
        if b.flag()? {
            i += 1;
            mk += a;
        } else {
            return Ok(b.get(bits as u32)? as i32 + mk);
        }
    }
}

fn signed_subexp_with_ref(b: &mut Bits, low: i32, high: i32, r: i32) -> Result<i32> {
    let (mx, r) = (high - low, r - low);
    let v = subexp(b, mx)?;
    let x = if (r << 1) <= mx { inverse_recenter(r, v) } else { mx - 1 - inverse_recenter(mx - 1 - r, v) };
    Ok(x + low)
}

impl Headers {
    pub fn new() -> Headers {
        Headers { sequence: None, slots: vec![Slot::empty(); 8] }
    }

    /// Distance from `b` to `a` in order hints, wrapped.
    fn dist(&self, a: u32, b: u32) -> i32 {
        let Some(s) = self.sequence.as_ref().filter(|s| s.order_hint) else { return 0 };
        let diff = a as i32 - b as i32;
        let m = 1i32 << (s.order_hint_bits - 1);
        (diff & (m - 1)) - (diff & m)
    }

    /// 7.8: the references a frame names by two of them only.
    fn short_refs(&self, order_hint: u32, last: usize, gold: usize) -> [u32; 7] {
        let cur = 1i32 << (self.sequence.as_ref().map_or(1, |s| s.order_hint_bits.max(1)) - 1);
        let hints: Vec<i32> = self.slots.iter().map(|s| cur + self.dist(s.order_hint, order_hint)).collect();
        let mut idx = [-1i32; 7];
        let mut used = [false; 8];
        idx[0] = last as i32;
        idx[GOLDEN - 1] = gold as i32;
        used[last] = true;
        used[gold] = true;
        let pick = |used: &[bool; 8], backward: bool, latest: bool| {
            let mut found: Option<usize> = None;
            for i in 0..8 {
                if used[i] || (hints[i] >= cur) != backward {
                    continue;
                }
                let better = match found {
                    None => true,
                    Some(f) if latest => hints[i] >= hints[f],
                    Some(f) => hints[i] < hints[f],
                };
                if better {
                    found = Some(i);
                }
            }
            found
        };
        for (reference, latest) in [(ALTREF, true), (5, false), (6, false)] {
            if let Some(i) = pick(&used, true, latest) {
                idx[reference - 1] = i as i32;
                used[i] = true;
            }
        }
        for reference in [2, 3, 5, 6, 7] {
            if idx[reference - 1] < 0 {
                if let Some(i) = pick(&used, false, true) {
                    idx[reference - 1] = i as i32;
                    used[i] = true;
                }
            }
        }
        let mut earliest = 0;
        for i in 1..8 {
            if hints[i] < hints[earliest] {
                earliest = i;
            }
        }
        idx.map(|i| if i < 0 { earliest as u32 } else { i as u32 })
    }

    /// Reads one frame header. `temporal` and `spatial` are the OBU's layer ids.
    pub fn parse(&mut self, payload: &[u8], temporal: u32, spatial: u32) -> Result<Frame> {
        let s = self.sequence.clone().ok_or_else(|| bad("a frame before the sequence header"))?;
        let mut b = Bits::new(payload);
        let mut f = Frame {
            show_existing: None,
            frame_type: KEY,
            show: true,
            showable: false,
            error_resilient: true,
            disable_cdf_update: false,
            allow_screen_content: false,
            force_integer_mv: false,
            allow_intrabc: false,
            use_superres: false,
            superres_denominator: 8,
            allow_high_precision_mv: false,
            motion_mode_switchable: false,
            use_ref_frame_mvs: false,
            disable_frame_end_update_cdf: true,
            uniform_tiles: true,
            allow_warped_motion: false,
            interp_filter: 0,
            order_hint: 0,
            primary_ref_frame: NONE,
            refresh: 0xff,
            ref_idx: [0; 7],
            upscaled_width: 0,
            width: 0,
            height: 0,
            tile_cols: 1,
            tile_rows: 1,
            tile_cols_log2: 0,
            tile_rows_log2: 0,
            col_sbs: Vec::new(),
            row_sbs: Vec::new(),
            context_update_tile: 0,
            tile_size_bytes: 4,
            base_q_idx: 0,
            delta_q: [0; 5],
            qm: None,
            segmentation: Segmentation {
                enabled: false,
                update_map: false,
                temporal_update: false,
                update_data: false,
                mask: [0; 8],
                data: [[0; 8]; 8],
            },
            delta_q_present: false,
            delta_q_res: 0,
            delta_lf_present: false,
            delta_lf_res: 0,
            delta_lf_multi: false,
            filter_level: [0; 4],
            sharpness: 0,
            lf_delta_enabled: false,
            lf_delta_update: false,
            ref_deltas: DEFAULT_DELTAS,
            mode_deltas: [0; 2],
            cdef_damping_minus_3: 0,
            cdef_bits: 0,
            cdef_y: [0; 8],
            cdef_uv: [0; 8],
            restoration: [0; 3],
            lr_unit_shift: 0,
            lr_uv_shift: 0,
            tx_mode: 0,
            reference_select: false,
            skip_mode_present: false,
            reduced_tx_set: false,
            warps: [Warp::IDENTITY; 7],
            grain: FilmGrain::default(),
            header_bytes: 0,
            order_hints: [0; 8],
            skip_mode_frames: [0; 2],
            size_override: false,
            short_signaling: false,
            render_different: false,
            uses_lr: false,
            uses_chroma_lr: false,
            coded_denom: 0,
            slots: Vec::new(),
        };
        let mut intra = true;
        if !s.reduced {
            if b.flag()? {
                let slot = b.get(3)? as usize;
                if s.decoder_model_info && !s.equal_picture_interval {
                    b.get(s.frame_presentation_bits)?;
                }
                if s.frame_ids {
                    b.get(s.id_bits)?;
                }
                let held = self.slots[slot].clone();
                if !held.valid {
                    return Err(bad("a missing frame is shown"));
                }
                f.show_existing = Some(slot);
                f.frame_type = held.frame_type;
                f.refresh = if held.frame_type == KEY { 0xff } else { 0 };
                (f.upscaled_width, f.width, f.height, f.order_hint, f.grain) =
                    (held.upscaled_width, held.width, held.height, held.order_hint, held.grain.clone());
                f.header_bytes = b.position().div_ceil(8);
                if held.frame_type == KEY {
                    // A shown key frame refreshes every slot (7.21).
                    self.slots = vec![held; 8];
                }
                return Ok(f);
            }
            f.frame_type = b.get(2)?;
            intra = f.frame_type == KEY || f.frame_type == INTRA_ONLY;
            f.show = b.flag()?;
            if f.show && s.decoder_model_info && !s.equal_picture_interval {
                b.get(s.frame_presentation_bits)?;
            }
            f.showable = if f.show { f.frame_type != KEY } else { b.flag()? };
            f.error_resilient =
                if f.frame_type == SWITCH || (f.frame_type == KEY && f.show) { true } else { b.flag()? };
        }
        if f.frame_type == KEY && f.show {
            for slot in &mut self.slots {
                slot.valid = false;
                slot.order_hint = 0;
            }
        }
        f.disable_cdf_update = b.flag()?;
        f.allow_screen_content = if s.force_screen_content == SELECT { b.flag()? } else { s.force_screen_content != 0 };
        f.force_integer_mv = if f.allow_screen_content {
            if s.force_integer_mv == SELECT { b.flag()? } else { s.force_integer_mv != 0 }
        } else {
            false
        };
        if intra {
            f.force_integer_mv = true;
        }
        if s.frame_ids {
            b.get(s.id_bits)?;
        }
        let size_override = if f.frame_type == SWITCH {
            true
        } else if s.reduced {
            false
        } else {
            b.flag()?
        };
        f.size_override = size_override;
        if s.order_hint {
            f.order_hint = b.get(s.order_hint_bits)?;
        }
        f.primary_ref_frame = if intra || f.error_resilient { NONE } else { b.get(3)? };
        if s.decoder_model_info && b.flag()? {
            for (i, present) in s.decoder_model_present.iter().enumerate() {
                if *present {
                    let idc = s.operating_idc[i];
                    if idc == 0 || ((idc >> temporal) & 1 == 1 && (idc >> (spatial + 8)) & 1 == 1) {
                        b.get(s.removal_time_bits)?;
                    }
                }
            }
        }
        f.refresh = if f.frame_type == SWITCH || (f.frame_type == KEY && f.show) { 0xff } else { b.get(8)? };
        if (!intra || f.refresh != 0xff) && f.error_resilient && s.order_hint {
            for i in 0..8 {
                let hint = b.get(s.order_hint_bits)?;
                if hint != self.slots[i].order_hint || !self.slots[i].valid {
                    self.slots[i] = Slot { order_hint: hint, ..Slot::empty() };
                }
            }
        }
        let mut render = (0, 0);
        if intra {
            self.frame_size(&mut b, &s, &mut f, size_override)?;
            render = self.render_size(&mut b, &mut f)?;
            if f.allow_screen_content && f.upscaled_width == f.width {
                f.allow_intrabc = b.flag()?;
            }
        } else {
            let short = s.order_hint && b.flag()?;
            f.short_signaling = short;
            let mut idx = [0u32; 7];
            if short {
                let (last, gold) = (b.get(3)? as usize, b.get(3)? as usize);
                idx = self.short_refs(f.order_hint, last, gold);
            }
            #[allow(clippy::needless_range_loop)]
            for i in 0..7 {
                if !short {
                    idx[i] = b.get(3)?;
                }
                if s.frame_ids {
                    b.get(s.delta_id_bits)?;
                }
            }
            f.ref_idx = idx;
            #[allow(clippy::needless_range_loop)]
            for i in 0..7 {
                f.order_hints[i + 1] = self.slots[idx[i] as usize].order_hint as u8;
            }
            if size_override && !f.error_resilient {
                let mut found = false;
                #[allow(clippy::needless_range_loop)]
                for i in 0..7 {
                    if b.flag()? {
                        let r = &self.slots[idx[i] as usize];
                        (f.upscaled_width, f.height, render) = (r.upscaled_width, r.height, r.render);
                        f.width = f.upscaled_width;
                        self.superres(&mut b, &s, &mut f)?;
                        found = true;
                        break;
                    }
                }
                if !found {
                    self.frame_size(&mut b, &s, &mut f, true)?;
                    render = self.render_size(&mut b, &mut f)?;
                }
            } else {
                self.frame_size(&mut b, &s, &mut f, size_override)?;
                render = self.render_size(&mut b, &mut f)?;
            }
            f.allow_high_precision_mv = if f.force_integer_mv { false } else { b.flag()? };
            f.interp_filter = if b.flag()? { 4 } else { b.get(2)? };
            f.motion_mode_switchable = b.flag()?;
            f.use_ref_frame_mvs = if f.error_resilient || !s.ref_frame_mvs { false } else { b.flag()? };
        }
        f.disable_frame_end_update_cdf = if s.reduced || f.disable_cdf_update { true } else { b.flag()? };

        // What the primary reference frame carries over.
        let prev =
            (f.primary_ref_frame != NONE).then(|| self.slots[f.ref_idx[f.primary_ref_frame as usize] as usize].clone());
        let (prev_warps, mut ref_deltas, mut mode_deltas) = match &prev {
            Some(p) => (p.warps, p.ref_deltas, p.mode_deltas),
            None => ([Warp::IDENTITY; 7], DEFAULT_DELTAS, [0; 2]),
        };
        self.tile_info(&mut b, &s, &mut f)?;

        // quantization_params
        f.base_q_idx = b.get(8)?;
        let delta = |b: &mut Bits| -> Result<i32> { if b.flag()? { su(b, 7) } else { Ok(0) } };
        f.delta_q[0] = delta(&mut b)?;
        if s.mono {
            f.delta_q = [f.delta_q[0], 0, 0, 0, 0];
        } else {
            let diff = s.separate_uv_delta_q && b.flag()?;
            f.delta_q[1] = delta(&mut b)?;
            f.delta_q[2] = delta(&mut b)?;
            (f.delta_q[3], f.delta_q[4]) =
                if diff { (delta(&mut b)?, delta(&mut b)?) } else { (f.delta_q[1], f.delta_q[2]) };
        }
        if b.flag()? {
            let (y, u) = (b.get(4)?, b.get(4)?);
            f.qm = Some([y, u, if s.separate_uv_delta_q { b.get(4)? } else { u }]);
        }

        // segmentation_params
        let seg = &mut f.segmentation;
        if let Some(p) = &prev {
            (seg.mask, seg.data) = (p.mask, p.data);
        }
        seg.enabled = b.flag()?;
        if seg.enabled {
            if f.primary_ref_frame == NONE {
                (seg.update_map, seg.temporal_update, seg.update_data) = (true, false, true);
            } else {
                seg.update_map = b.flag()?;
                seg.temporal_update = seg.update_map && b.flag()?;
                seg.update_data = b.flag()?;
            }
            if seg.update_data {
                const BITS: [u32; 8] = [8, 6, 6, 6, 6, 3, 0, 0];
                const SIGNED: [bool; 8] = [true, true, true, true, true, false, false, false];
                const MAX: [i32; 8] = [255, 63, 63, 63, 63, 7, 0, 0];
                seg.mask = [0; 8];
                seg.data = [[0; 8]; 8];
                for i in 0..8 {
                    for j in 0..8 {
                        if b.flag()? {
                            seg.mask[i] |= 1 << j;
                            let v = if SIGNED[j] {
                                su(&mut b, 1 + BITS[j])?.clamp(-MAX[j], MAX[j])
                            } else {
                                (b.get(BITS[j])? as i32).min(MAX[j])
                            };
                            seg.data[i][j] = v as i16;
                        }
                    }
                }
            }
        } else {
            seg.mask = [0; 8];
            seg.data = [[0; 8]; 8];
        }
        if f.base_q_idx > 0 {
            f.delta_q_present = b.flag()?;
        }
        if f.delta_q_present {
            f.delta_q_res = b.get(2)?;
            if !f.allow_intrabc {
                f.delta_lf_present = b.flag()?;
            }
            if f.delta_lf_present {
                f.delta_lf_res = b.get(2)?;
                f.delta_lf_multi = b.flag()?;
            }
        }
        let lossless = |segment: usize| {
            let seg = &f.segmentation;
            let q = if seg.mask[segment] & 1 != 0 {
                (f.base_q_idx as i32 + i32::from(seg.data[segment][0])).clamp(0, 255)
            } else {
                f.base_q_idx as i32
            };
            q == 0 && f.delta_q.iter().all(|d| *d == 0)
        };
        let coded_lossless = (0..8).all(lossless);
        let all_lossless = coded_lossless && f.width == f.upscaled_width;

        // loop_filter_params
        if coded_lossless || f.allow_intrabc {
            (ref_deltas, mode_deltas) = (DEFAULT_DELTAS, [0; 2]);
        } else {
            f.filter_level[0] = b.get(6)?;
            f.filter_level[1] = b.get(6)?;
            if !s.mono && (f.filter_level[0] != 0 || f.filter_level[1] != 0) {
                f.filter_level[2] = b.get(6)?;
                f.filter_level[3] = b.get(6)?;
            }
            f.sharpness = b.get(3)?;
            f.lf_delta_enabled = b.flag()?;
            if f.lf_delta_enabled {
                f.lf_delta_update = b.flag()?;
                if f.lf_delta_update {
                    for d in ref_deltas.iter_mut() {
                        if b.flag()? {
                            *d = su(&mut b, 7)? as i8;
                        }
                    }
                    for d in mode_deltas.iter_mut() {
                        if b.flag()? {
                            *d = su(&mut b, 7)? as i8;
                        }
                    }
                }
            }
        }
        (f.ref_deltas, f.mode_deltas) = (ref_deltas, mode_deltas);

        // cdef_params
        f.cdef_damping_minus_3 = 0;
        if !(coded_lossless || f.allow_intrabc || !s.cdef) {
            f.cdef_damping_minus_3 = b.get(2)?;
            f.cdef_bits = b.get(2)?;
            for i in 0..1usize << f.cdef_bits {
                f.cdef_y[i] = (b.get(4)? << 2 | b.get(2)?) as u8;
                if !s.mono {
                    f.cdef_uv[i] = (b.get(4)? << 2 | b.get(2)?) as u8;
                }
            }
        }

        // lr_params
        if !(all_lossless || f.allow_intrabc || !s.restoration) {
            const REMAP: [u32; 4] = [0, 3, 1, 2];
            let (mut uses, mut chroma) = (false, false);
            for i in 0..s.planes() {
                f.restoration[i] = REMAP[b.get(2)? as usize];
                uses |= f.restoration[i] != 0;
                chroma |= i > 0 && f.restoration[i] != 0;
            }
            f.uses_lr = uses;
            f.uses_chroma_lr = chroma;
            if uses {
                if s.use_128 {
                    f.lr_unit_shift = b.get(1)? + 1;
                } else {
                    f.lr_unit_shift = b.get(1)?;
                    if f.lr_unit_shift != 0 {
                        f.lr_unit_shift += b.get(1)?;
                    }
                }
                if s.sx == 1 && s.sy == 1 && chroma {
                    f.lr_uv_shift = b.get(1)?;
                }
            }
        }
        f.tx_mode = if coded_lossless {
            0
        } else if b.flag()? {
            2
        } else {
            1
        };
        f.reference_select = !intra && b.flag()?;

        // skip_mode_params
        let mut skip_frames = None;
        // global_motion_params
        if !intra && f.reference_select && s.order_hint {
            let hint = |i: usize| self.slots[f.ref_idx[i] as usize].order_hint;
            let (mut forward, mut backward): (Option<(usize, u32)>, Option<(usize, u32)>) = (None, None);
            for i in 0..7 {
                let h = hint(i);
                if self.dist(h, f.order_hint) < 0 {
                    if forward.is_none_or(|(_, fh)| self.dist(h, fh) > 0) {
                        forward = Some((i, h));
                    }
                } else if self.dist(h, f.order_hint) > 0 && backward.is_none_or(|(_, bh)| self.dist(h, bh) < 0) {
                    backward = Some((i, h));
                }
            }
            skip_frames = match (forward, backward) {
                (None, _) => None,
                (Some((fi, _)), Some((bi, _))) => Some((fi.min(bi), fi.max(bi))),
                (Some((fi, fh)), None) => {
                    let mut second: Option<(usize, u32)> = None;
                    for i in 0..7 {
                        let h = hint(i);
                        if self.dist(h, fh) < 0 && second.is_none_or(|(_, sh)| self.dist(h, sh) > 0) {
                            second = Some((i, h));
                        }
                    }
                    second.map(|(si, _)| (fi.min(si), fi.max(si)))
                }
            };
        }
        let skip_allowed = skip_frames.is_some();
        if let Some((a, b)) = skip_frames {
            f.skip_mode_frames = [a as u8 + 1, b as u8 + 1];
        }
        f.skip_mode_present = skip_allowed && b.flag()?;
        f.allow_warped_motion = !(intra || f.error_resilient || !s.warped) && b.flag()?;
        f.reduced_tx_set = b.flag()?;

        if !intra {
            #[allow(clippy::needless_range_loop)]
            for r in 0..7 {
                let kind = if b.flag()? {
                    if b.flag()? {
                        2
                    } else if b.flag()? {
                        1
                    } else {
                        3
                    }
                } else {
                    0
                };
                let mut w = Warp::IDENTITY;
                w.kind = kind;
                let param = |b: &mut Bits, idx: usize, w: &mut Warp| -> Result<()> {
                    let (mut abs, mut prec) = (12, 15);
                    if idx < 2 {
                        if kind == 1 {
                            let adjust = u32::from(!f.allow_high_precision_mv);
                            (abs, prec) = (9 - adjust, 3 - adjust);
                        } else {
                            (abs, prec) = (12, 6);
                        }
                    }
                    let diff = 16 - prec;
                    let (round, sub) = if idx % 3 == 2 { (WARP_ONE, 1i32 << prec) } else { (0, 0) };
                    let mx = 1i32 << abs;
                    let reference = (prev_warps[r].matrix[idx] >> diff) - sub;
                    w.matrix[idx] = (signed_subexp_with_ref(b, -mx, mx + 1, reference)? << diff) + round;
                    Ok(())
                };
                if kind >= 2 {
                    param(&mut b, 2, &mut w)?;
                    param(&mut b, 3, &mut w)?;
                    if kind == 3 {
                        param(&mut b, 4, &mut w)?;
                        param(&mut b, 5, &mut w)?;
                    } else {
                        w.matrix[4] = -w.matrix[3];
                        w.matrix[5] = w.matrix[2];
                    }
                }
                if kind >= 1 {
                    param(&mut b, 0, &mut w)?;
                    param(&mut b, 1, &mut w)?;
                }
                f.warps[r] = w;
            }
        }
        self.film_grain(&mut b, &s, &mut f)?;
        f.header_bytes = b.position().div_ceil(8);

        f.slots = self
            .slots
            .iter()
            .map(|x| SlotInfo {
                valid: x.valid,
                frame_type: x.frame_type,
                order_hint: x.order_hint,
                saved_order_hints: x.saved_order_hints,
                disable_end_cdf: x.disable_end_cdf,
                segmentation: x.segmentation,
            })
            .collect();
        // The reference frame update process (7.20): every slot the frame refreshes now holds it.
        let held = Slot {
            valid: true,
            frame_type: f.frame_type,
            upscaled_width: f.upscaled_width,
            width: f.width,
            height: f.height,
            render,
            order_hint: f.order_hint,
            warps: f.warps,
            ref_deltas: f.ref_deltas,
            mode_deltas: f.mode_deltas,
            mask: f.segmentation.mask,
            data: f.segmentation.data,
            grain: f.grain.clone(),
            saved_order_hints: f.order_hints,
            disable_end_cdf: f.disable_frame_end_update_cdf,
            segmentation: f.segmentation.enabled,
        };
        for (i, slot) in self.slots.iter_mut().enumerate() {
            if f.refresh >> i & 1 == 1 {
                *slot = held.clone();
            }
        }
        Ok(f)
    }

    fn superres(&self, b: &mut Bits, s: &Sequence, f: &mut Frame) -> Result<()> {
        f.use_superres = s.superres && b.flag()?;
        f.superres_denominator = if f.use_superres { b.get(3)? + 9 } else { 8 };
        f.coded_denom = f.superres_denominator.saturating_sub(9);
        f.upscaled_width = f.width;
        f.width = (f.upscaled_width * 8 + f.superres_denominator / 2) / f.superres_denominator;
        Ok(())
    }

    fn frame_size(&self, b: &mut Bits, s: &Sequence, f: &mut Frame, over: bool) -> Result<()> {
        (f.width, f.height) =
            if over { (b.get(s.width_bits)? + 1, b.get(s.height_bits)? + 1) } else { (s.max_width, s.max_height) };
        self.superres(b, s, f)
    }

    fn render_size(&self, b: &mut Bits, f: &mut Frame) -> Result<(u32, u32)> {
        f.render_different = b.flag()?;
        Ok(if f.render_different { (b.get(16)? + 1, b.get(16)? + 1) } else { (f.upscaled_width, f.height) })
    }

    fn tile_info(&self, b: &mut Bits, s: &Sequence, f: &mut Frame) -> Result<()> {
        if f.width == 0 || f.height == 0 {
            return Err(bad("an empty frame"));
        }
        let (mi_cols, mi_rows) = (2 * ((f.width + 7) >> 3), 2 * ((f.height + 7) >> 3));
        let shift = if s.use_128 { 5 } else { 4 };
        let (sb_cols, sb_rows) = ((mi_cols + (1 << shift) - 1) >> shift, (mi_rows + (1 << shift) - 1) >> shift);
        let sb_size = shift + 2;
        let max_width_sb = 4096 >> sb_size;
        let max_area_sb = (4096 * 2304) >> (2 * sb_size);
        let min_cols = tile_log2(max_width_sb, sb_cols);
        let max_cols = tile_log2(1, sb_cols.min(64));
        let max_rows = tile_log2(1, sb_rows.min(64));
        let min_tiles = min_cols.max(tile_log2(max_area_sb, sb_rows * sb_cols));
        f.uniform_tiles = b.flag()?;
        let split = |total: u32, size: u32| -> Vec<u32> {
            (0..total.div_ceil(size)).map(|i| size.min(total - i * size)).collect()
        };
        if f.uniform_tiles {
            f.tile_cols_log2 = min_cols;
            while f.tile_cols_log2 < max_cols && b.flag()? {
                f.tile_cols_log2 += 1;
            }
            f.col_sbs = split(sb_cols, (sb_cols + (1 << f.tile_cols_log2) - 1) >> f.tile_cols_log2);
            f.tile_rows_log2 = min_tiles.saturating_sub(f.tile_cols_log2);
            while f.tile_rows_log2 < max_rows && b.flag()? {
                f.tile_rows_log2 += 1;
            }
            f.row_sbs = split(sb_rows, (sb_rows + (1 << f.tile_rows_log2) - 1) >> f.tile_rows_log2);
        } else {
            let (mut start, mut widest) = (0, 0);
            while start < sb_cols {
                let size = ns(b, max_width_sb.min(sb_cols - start))? + 1;
                f.col_sbs.push(size);
                widest = widest.max(size);
                start += size;
            }
            f.tile_cols_log2 = tile_log2(1, f.col_sbs.len() as u32);
            let area = if min_tiles > 0 { (sb_rows * sb_cols) >> (min_tiles + 1) } else { sb_rows * sb_cols };
            let max_height = (area / widest).max(1);
            start = 0;
            while start < sb_rows {
                let size = ns(b, max_height.min(sb_rows - start))? + 1;
                f.row_sbs.push(size);
                start += size;
            }
            f.tile_rows_log2 = tile_log2(1, f.row_sbs.len() as u32);
        }
        (f.tile_cols, f.tile_rows) = (f.col_sbs.len() as u32, f.row_sbs.len() as u32);
        if f.tile_cols > 64 || f.tile_rows > 64 {
            return Err(bad("too many tiles"));
        }
        if f.tile_cols_log2 > 0 || f.tile_rows_log2 > 0 {
            f.context_update_tile = b.get(f.tile_rows_log2 + f.tile_cols_log2)?;
            f.tile_size_bytes = b.get(2)? + 1;
        }
        Ok(())
    }

    fn film_grain(&self, b: &mut Bits, s: &Sequence, f: &mut Frame) -> Result<()> {
        f.grain = FilmGrain::default();
        if !s.film_grain_present || (!f.show && !f.showable) || !b.flag()? {
            return Ok(());
        }
        let seed = b.get(16)? as u16;
        if f.frame_type == INTER && !b.flag()? {
            let slot = b.get(3)? as usize;
            f.grain = self.slots[slot].grain.clone();
            f.grain.seed = seed;
            return Ok(());
        }
        let g = &mut f.grain;
        g.apply = true;
        g.seed = seed;
        let points = |b: &mut Bits, max: u32| -> Result<Vec<(u8, u8)>> {
            let n = b.get(4)?;
            if n > max {
                return Err(bad("film grain points"));
            }
            (0..n).map(|_| Ok((b.get(8)? as u8, b.get(8)? as u8))).collect()
        };
        g.y_points = points(b, 14)?;
        g.chroma_from_luma = !s.mono && b.flag()?;
        if !(s.mono || g.chroma_from_luma || (s.sx == 1 && s.sy == 1 && g.y_points.is_empty())) {
            g.cb_points = points(b, 10)?;
            g.cr_points = points(b, 10)?;
        }
        g.scaling_minus_8 = b.get(2)?;
        g.ar_lag = b.get(2)?;
        let luma = (2 * g.ar_lag * (g.ar_lag + 1)) as usize;
        let chroma = if g.y_points.is_empty() { luma } else { luma + 1 };
        if !g.y_points.is_empty() {
            for i in 0..luma {
                g.ar_y[i] = (b.get(8)? as i32 - 128) as i8;
            }
        }
        if g.chroma_from_luma || !g.cb_points.is_empty() {
            for i in 0..chroma {
                g.ar_cb[i] = (b.get(8)? as i32 - 128) as i8;
            }
        }
        if g.chroma_from_luma || !g.cr_points.is_empty() {
            for i in 0..chroma {
                g.ar_cr[i] = (b.get(8)? as i32 - 128) as i8;
            }
        }
        g.ar_shift_minus_6 = b.get(2)?;
        g.scale_shift = b.get(2)?;
        if !g.cb_points.is_empty() {
            (g.cb_mult, g.cb_luma_mult, g.cb_offset) = (b.get(8)? as u8, b.get(8)? as u8, b.get(9)? as u16);
        }
        if !g.cr_points.is_empty() {
            (g.cr_mult, g.cr_luma_mult, g.cr_offset) = (b.get(8)? as u8, b.get(8)? as u8, b.get(9)? as u16);
        }
        g.overlap = b.flag()?;
        g.clip_restricted = b.flag()?;
        Ok(())
    }
}

/// One tile of a tile group: where its bytes are in the group's data, and which tile it is.
#[derive(Clone, Copy, Debug)]
pub struct Tile {
    pub offset: usize,
    pub size: usize,
    pub number: u32,
}

/// A tile group OBU's payload: the bytes the tiles are in, and the tiles.
pub fn tile_group(payload: &[u8], f: &Frame) -> Result<(usize, Vec<Tile>, bool)> {
    let count = f.tile_cols * f.tile_rows;
    let mut b = Bits::new(payload);
    let (mut first, mut last) = (0, count - 1);
    if count > 1 && b.flag()? {
        let bits = f.tile_cols_log2 + f.tile_rows_log2;
        (first, last) = (b.get(bits)?, b.get(bits)?);
    }
    if first > last || last >= count {
        return Err(bad("tile group range"));
    }
    let start = b.position().div_ceil(8);
    let mut at = start;
    let mut tiles = Vec::new();
    for number in first..=last {
        let size = if number == last {
            payload.len().checked_sub(at).ok_or_else(|| bad("a cut tile"))?
        } else {
            let n = f.tile_size_bytes as usize;
            let bytes = payload.get(at..at + n).ok_or_else(|| bad("a cut tile"))?;
            at += n;
            bytes.iter().rev().fold(0usize, |v, &x| v << 8 | x as usize) + 1
        };
        if at + size > payload.len() {
            return Err(bad("a cut tile"));
        }
        tiles.push(Tile { offset: at - start, size, number });
        at += size;
    }
    Ok((start, tiles, last == count - 1))
}
