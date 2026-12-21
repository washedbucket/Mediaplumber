//! The H.265 side of VA-API encoding: the VPS, SPS, PPS and slice headers Cascade writes (as packed headers, or in front
//! of the picture for drivers that leave them out) and the parameter buffers that agree with them. Main profile, 8-bit
//! 4:2:0, one slice per picture, 32x32 coding trees, an IDR then P pictures that refer to the one before.

use std::ffi::c_int;

use super::{
    Block, COUNTER, INVALID, MISC_BUFFER, MISC_FRAME_RATE, MISC_RATE_CONTROL, PICTURE_BUFFER, SEQUENCE_BUFFER,
    SLICE_BUFFER, Vaapi, Writer,
};

const PACKED_PARAMETER: c_int = 25;
const PACKED_DATA: c_int = 26;
const PACKED_SEQUENCE: u32 = 1;
const PACKED_PICTURE: u32 = 2;
const PACKED_SLICE: u32 = 3;
/// The levels' numbers are thirty times the level: 5.1.
const LEVEL: u8 = 153;
const QP: u8 = 26;
const IDR_W_RADL: u8 = 19;
const TRAIL_R: u8 = 1;
const INVALID_PICTURE: u32 = 1;
const RPS_ST_CURR_BEFORE: u32 = 0x10;
/// 2^(this+3) is the smallest coding block, and the coding tree is 2^(this+3+DIFF).
const LOG2_MIN_CB_MINUS3: u32 = 0;
const LOG2_CTB: u32 = 5;

impl Writer {
    fn se(&mut self, value: i32) {
        self.ue(if value > 0 { 2 * value as u32 - 1 } else { (-2 * value) as u32 });
    }

    /// Ends a NAL unit with a two-byte header.
    fn nal2(self, kind: u8) -> Vec<u8> {
        let mut out = self.nal(kind << 1);
        // `nal` wrote the first header byte after the start code; the second goes behind it.
        out.insert(5, 1);
        out
    }
}

fn profile_tier_level(w: &mut Writer) {
    // Main profile, in the main tier; compatible with Main and Main 10.
    w.bits(8, 1);
    w.bits(32, 0x6000_0000);
    // Progressive, not interlaced, no non-packed constraint, frames only; 43 reserved bits and one more.
    w.bits(4, 0b1001);
    w.bits(32, 0);
    w.bits(12, 0);
    w.bits(8, u32::from(LEVEL));
}

fn video_parameter_set() -> Vec<u8> {
    let mut w = Writer::default();
    w.bits(4, 0);
    // The base layer is in the stream and available; one layer, one sub-layer, which nests in time.
    w.bits(2, 3);
    // vps_max_layer_id, num_layer_sets_minus1, no timing, no extension.
    w.bits(6, 0);
    w.bits(3, 0);
    w.bits(1, 1);
    w.bits(16, 0xffff);
    profile_tier_level(&mut w);
    w.bits(1, 1);
    for value in [1, 0, 0] {
        w.ue(value);
    }
    w.bits(6, 0);
    w.ue(0);
    w.bits(2, 0);
    w.nal2(32)
}

fn sequence_parameter_set(size: (u32, u32), shown: (u32, u32)) -> Vec<u8> {
    let mut w = Writer::default();
    w.bits(4, 0);
    w.bits(3, 0);
    w.bits(1, 1);
    profile_tier_level(&mut w);
    // sps_id, 4:2:0, the coded size.
    for value in [0, 1, size.0, size.1] {
        w.ue(value);
    }
    let crop = ((size.0 - shown.0) / 2, (size.1 - shown.1) / 2);
    w.bits(1, u32::from(crop != (0, 0)));
    if crop != (0, 0) {
        for value in [0, crop.0, 0, crop.1] {
            w.ue(value);
        }
    }
    // Eight-bit samples; POC counters of eight bits.
    for value in [0, 0, 4] {
        w.ue(value);
    }
    w.bits(1, 1);
    // One picture is kept for reference, none waits to be reordered.
    for value in [1, 0, 0] {
        w.ue(value);
    }
    // Coding blocks of 8 to 32, transform blocks of 4 to 32, hierarchies of depth 2.
    for value in [LOG2_MIN_CB_MINUS3, LOG2_CTB - 3 - LOG2_MIN_CB_MINUS3, 0, 3, 2, 2] {
        w.ue(value);
    }
    // No scaling lists, no AMP, no SAO, no PCM.
    w.bits(4, 0);
    // One short-term reference picture set: the picture before.
    w.ue(1);
    w.ue(1);
    w.ue(0);
    w.ue(0);
    w.bits(1, 1);
    // No long-term pictures, no temporal MV prediction, strong intra smoothing, no VUI, no extension.
    w.bits(5, 0b0010_0);
    w.nal2(33)
}

fn picture_parameter_set() -> Vec<u8> {
    let mut w = Writer::default();
    w.ue(0);
    w.ue(0);
    // No dependent slices, output flag, extra slice header bits, sign hiding or CABAC init flag.
    w.bits(7, 0);
    w.ue(0);
    w.ue(0);
    w.se(i32::from(QP) - 26);
    // Constrained intra and transform skip off; cu_qp_delta on, at the coding tree's depth.
    w.bits(2, 0);
    w.bits(1, 1);
    w.ue(0);
    w.se(0);
    w.se(0);
    // No chroma offsets in slices, weighted prediction, transquant bypass, tiles or wavefronts.
    w.bits(6, 0);
    // No loop filtering across slices, no deblocking control, no scaling list, no list modification.
    w.bits(4, 0);
    w.ue(0);
    w.bits(2, 0);
    w.nal2(34)
}

/// The three parameter sets, behind start codes.
pub(super) fn parameter_sets(size: (u32, u32), shown: (u32, u32)) -> [Vec<u8>; 3] {
    [video_parameter_set(), sequence_parameter_set(size, shown), picture_parameter_set()]
}

fn slice_header(key: bool, poc: u32) -> Vec<u8> {
    let mut w = Writer::default();
    // The set in the SPS.
    w.bits(1, 1);
    if key {
        // No override of the reference count.
        w.bits(1, 0);
    }
    // Five merge candidates, no QP delta.
    w.ue(0);
    w.ue(if key { 2 } else { 1 });
    if !key {
        w.bits(8, poc & 0xff);
        w.bits(1, 1);
        w.bits(1, 0);
    }
    w.ue(0);
    w.se(0);
    w.nal2(if key { IDR_W_RADL } else { TRAIL_R })
}

fn packed(buffers: &mut Vec<(c_int, Block)>, kind: u32, bytes: &[u8]) {
    let mut header = Block::new(28);
    header.word(0, kind);
    header.word(4, bytes.len() as u32 * 8);
    // The emulation prevention bytes are in already.
    header.byte(8, 1);
    buffers.push((PACKED_PARAMETER, header));
    let mut data = Block::new(bytes.len());
    data.set(0, bytes);
    buffers.push((PACKED_DATA, data));
}

fn picture(block: &mut Block, at: usize, picture: Option<(u32, u32, u32)>) {
    let (surface, poc, flags) = picture.unwrap_or((INVALID, 0, INVALID_PICTURE));
    block.word(at, surface);
    block.word(at + 4, poc);
    block.word(at + 8, flags);
}

/// The parameter buffers of one frame.
pub(super) fn parameters(va: &Vaapi, key: bool, number: u32) -> Vec<(c_int, Block)> {
    let o = &va.options;
    let (cw, ch) = (va.mbs.0 * 16, va.mbs.1 * 16);
    let poc = number % COUNTER;
    let recon = va.surfaces[1 + (va.count % 2) as usize];
    let reference =
        (!key).then(|| (va.surfaces[1 + ((va.count + 1) % 2) as usize], (number - 1) % COUNTER, RPS_ST_CURR_BEFORE));
    let mut buffers = Vec::new();
    if key {
        let mut s = Block::new(116);
        s.byte(0, 1);
        s.byte(1, LEVEL);
        s.word(4, va.gop);
        s.word(8, va.gop);
        s.word(12, 1);
        s.word(16, o.bitrate);
        s.half(20, cw as u16);
        s.half(22, ch as u16);
        // 4:2:0 with strong intra smoothing, and low delay.
        s.word(24, 1 | 1 << 10 | 1 << 16);
        s.byte(28, LOG2_MIN_CB_MINUS3 as u8);
        s.byte(29, (LOG2_CTB - 3 - LOG2_MIN_CB_MINUS3) as u8);
        s.byte(31, 3);
        s.byte(32, 2);
        s.byte(33, 2);
        buffers.push((SEQUENCE_BUFFER, s));

        let mut rate = Block::new(4 + 60);
        rate.word(0, MISC_RATE_CONTROL);
        for (at, value) in [(0, o.bitrate), (4, 100), (8, 1000), (12, u32::from(QP))] {
            rate.word(4 + at, value);
        }
        buffers.push((MISC_BUFFER, rate));
        if o.fps.0 <= 0xffff && o.fps.1 <= 0xffff {
            let mut speed = Block::new(4 + 24);
            speed.word(0, MISC_FRAME_RATE);
            speed.word(4, o.fps.0 | o.fps.1 << 16);
            buffers.push((MISC_BUFFER, speed));
        }
        if va.packed & PACKED_SEQUENCE != 0 {
            let [vps, sps, pps] = parameter_sets((cw, ch), (o.width, o.height));
            packed(&mut buffers, PACKED_SEQUENCE, &vps);
            packed(&mut buffers, PACKED_SEQUENCE, &sps);
            packed(&mut buffers, PACKED_PICTURE, &pps);
        }
    }

    let mut p = Block::new(576);
    picture(&mut p, 0, Some((recon, poc, 0)));
    for i in 0..15 {
        picture(&mut p, 28 + 28 * i, if i == 0 { reference } else { None });
    }
    p.word(448, va.coded);
    p.byte(452, if key { 0xff } else { 0 });
    p.byte(454, QP);
    p.byte(505, if key { IDR_W_RADL } else { TRAIL_R });
    // An IDR or not, I or P, a reference, with cu_qp_delta for rate control.
    let coding = if key { 1 } else { 2 };
    p.word(508, u32::from(key) | coding << 1 | 1 << 4 | 1 << 9);
    buffers.push((PICTURE_BUFFER, p));

    let mut s = Block::new(1076);
    s.word(4, cw.div_ceil(1 << LOG2_CTB) * ch.div_ceil(1 << LOG2_CTB));
    s.byte(8, if key { 2 } else { 1 });
    for i in 0..15 {
        picture(&mut s, 12 + 28 * i, if i == 0 { reference } else { None });
        picture(&mut s, 432 + 28 * i, None);
    }
    s.byte(1034, 5);
    // The last slice of the picture; the first list's picture is the collocated one.
    s.word(1040, 1 | 1 << 13);
    buffers.push((SLICE_BUFFER, s));
    if va.packed & PACKED_SLICE != 0 {
        packed(&mut buffers, PACKED_SLICE, &slice_header(key, poc));
    }
    buffers
}
