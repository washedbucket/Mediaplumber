//! The AV1 side of VA-API encoding: the sequence header and frame header OBUs Cascade writes (the driver cannot) and the
//! parameter buffers that agree with them. Profile 0, 8-bit 4:2:0, one tile, 64x64 superblocks, a key frame then
//! inter frames that refer to the one before; the driver's rate control rewrites the quantizer, loop filter and CDEF
//! bits at the offsets given.

use std::ffi::c_int;

use super::{Block, INVALID, PICTURE_BUFFER, SEQUENCE_BUFFER, SLICE_BUFFER, Vaapi, Writer};

const PACKED_PARAMETER: c_int = 25;
const PACKED_DATA: c_int = 26;
const PACKED_SEQUENCE: u32 = 1;
const PACKED_PICTURE: u32 = 2;
/// Level 5.1.
const LEVEL: u8 = 13;
const ORDER_HINT_BITS: u32 = 7;
const QINDEX: u8 = 128;
const FILTER_LEVEL: u32 = 10;
/// What the frame header's CDEF carries, which the driver may replace: (primary, secondary) for luma and chroma.
const CDEF_Y: (u32, u32) = (4, 1);
const CDEF_UV: (u32, u32) = (2, 1);

impl Writer {
    fn position(&self) -> u32 {
        (self.bytes.len() * 8 + usize::from(self.count)) as u32
    }

    /// Ends an OBU: its payload gets the trailing bits, and the header and a size field of `size_bytes` come before.
    fn obu(mut self, kind: u8, size_bytes: usize) -> Vec<u8> {
        self.bits(1, 1);
        while self.count != 0 {
            self.bits(1, 0);
        }
        let size = self.bytes.len();
        let mut out = vec![kind << 3 | 2];
        for i in 0..size_bytes {
            let more = if i + 1 < size_bytes { 0x80 } else { 0 };
            out.push((size >> (7 * i) & 0x7f) as u8 | more);
        }
        out.extend(self.bytes);
        out
    }
}

/// The bit offsets the driver needs into a frame header OBU.
#[derive(Default)]
struct Offsets {
    qindex: u32,
    loop_filter: u32,
    cdef: u32,
    cdef_bits: u32,
    total_bits: u32,
}

fn tile_log2(block: u32, target: u32) -> u32 {
    let mut k = 0;
    while (block << k) < target {
        k += 1;
    }
    k
}

/// The superblocks across and down.
fn superblocks(size: (u32, u32)) -> (u32, u32) {
    let mi = |n: u32| 2 * ((n + 7) >> 3);
    ((mi(size.0) + 15) >> 4, (mi(size.1) + 15) >> 4)
}

fn sequence_header(size: (u32, u32)) -> Vec<u8> {
    let mut w = Writer::default();
    // Profile 0; not a still picture; the full header; no timing, no display delay; one operating point for all layers.
    w.bits(3, 0);
    w.bits(4, 0);
    w.bits(5, 0);
    w.bits(12, 0);
    w.bits(5, u32::from(LEVEL));
    w.bits(1, 0);
    let bits = |n: u32| 32 - n.leading_zeros();
    let (wb, hb) = (bits(size.0 - 1).max(1), bits(size.1 - 1).max(1));
    w.bits(4, wb - 1);
    w.bits(4, hb - 1);
    w.bits(wb, size.0 - 1);
    w.bits(hb, size.1 - 1);
    // No frame ids, 64x64 superblocks, none of the filter-intra, edge, compound, warp or dual-filter tools.
    w.bits(8, 0);
    // Order hints, but no joint compound or reference MVs; screen content tools off; the hint's width.
    w.bits(1, 1);
    w.bits(2, 0);
    w.bits(2, 0);
    w.bits(3, ORDER_HINT_BITS - 1);
    // No superres, CDEF, no restoration.
    w.bits(3, 0b010);
    // 8-bit, colour, no colour description, limited range, unknown chroma position, no separate U and V deltas, no grain.
    w.bits(3, 0);
    w.bits(1, 0);
    w.bits(2, 0);
    w.bits(2, 0);
    w.obu(1, 1)
}

fn frame_header(key: bool, order: u32, size: (u32, u32)) -> (Vec<u8>, Offsets) {
    let mut w = Writer::default();
    let mut o = Offsets::default();
    // The OBU header and its four-byte size come before the payload.
    let base = 5 * 8;
    // error_resilient_mode
    w.bits(1, 0);
    w.bits(2, u32::from(!key));
    w.bits(1, 1);
    if !key {
        w.bits(1, 0);
    }
    // disable_cdf_update, frame_size_override_flag.
    w.bits(2, 0);
    w.bits(ORDER_HINT_BITS, order);
    if !key {
        // primary_ref_frame: none; refresh slot 0 only.
        w.bits(3, 7);
        w.bits(8, 1);
        // No short signaling, every reference is slot 0.
        w.bits(1, 0);
        w.bits(21, 0);
    }
    // render_and_frame_size_different.
    w.bits(1, 0);
    if !key {
        // allow_high_precision_mv, is_filter_switchable and the filter, is_motion_mode_switchable.
        w.bits(1, 0);
        w.bits(3, 0);
        w.bits(1, 0);
    }
    // disable_frame_end_update_cdf.
    w.bits(1, 1);
    // tile_info: uniform spacing, one tile.
    w.bits(1, 1);
    let (cols, rows) = superblocks(size);
    if tile_log2(1, cols.min(64)) > 0 {
        w.bits(1, 0);
    }
    if tile_log2(1, rows.min(64)) > 0 {
        w.bits(1, 0);
    }
    o.qindex = base + w.position();
    w.bits(8, u32::from(QINDEX));
    // No luma DC, chroma DC or chroma AC deltas, no quantizer matrices; no segmentation; no delta q.
    w.bits(3, 0);
    w.bits(1, 0);
    w.bits(1, 0);
    w.bits(1, 0);
    o.loop_filter = base + w.position();
    for _ in 0..4 {
        w.bits(6, FILTER_LEVEL);
    }
    // Sharpness, and no deltas.
    w.bits(3, 0);
    w.bits(1, 0);
    o.cdef = base + w.position();
    w.bits(2, 0);
    w.bits(2, 0);
    for (primary, secondary) in [CDEF_Y, CDEF_UV] {
        w.bits(4, primary);
        w.bits(2, secondary);
    }
    o.cdef_bits = base + w.position() - o.cdef;
    // tx_mode_select.
    w.bits(1, 1);
    if !key {
        // reference_select
        w.bits(1, 0);
    }
    // reduced_tx_set.
    w.bits(1, 0);
    if !key {
        // No global motion for any of the seven references.
        w.bits(7, 0);
    }
    o.total_bits = base + w.position() + 1;
    (w.obu(3, 4), o)
}

fn packed(buffers: &mut Vec<(c_int, Block)>, kind: u32, bytes: &[u8]) {
    let mut header = Block::new(28);
    header.word(0, kind);
    header.word(4, bytes.len() as u32 * 8);
    buffers.push((PACKED_PARAMETER, header));
    let mut data = Block::new(bytes.len());
    data.set(0, bytes);
    buffers.push((PACKED_DATA, data));
}

/// The parameter buffers of one frame.
pub(super) fn parameters(va: &Vaapi, key: bool, number: u32) -> Vec<(c_int, Block)> {
    let o = &va.options;
    let size = (o.width, o.height);
    let order = number % (1 << ORDER_HINT_BITS);
    let recon = va.surfaces[1 + (va.count % 2) as usize];
    let previous = va.surfaces[1 + ((va.count + 1) % 2) as usize];
    let mut buffers = Vec::new();
    if key {
        let mut s = Block::new(88);
        s.byte(1, LEVEL);
        s.word(4, va.gop);
        s.word(8, 1);
        s.word(12, o.bitrate);
        // Order hints, CDEF, 4:2:0.
        s.word(16, 1 << 8 | 1 << 12 | 1 << 17 | 1 << 18);
        s.byte(20, (ORDER_HINT_BITS - 1) as u8);
        buffers.push((SEQUENCE_BUFFER, s));
        buffers.extend(va.rate_buffers(0));
        packed(&mut buffers, PACKED_SEQUENCE, &sequence_header(size));
    }

    let (header, offsets) = frame_header(key, order, size);
    let (cols, rows) = superblocks(size);
    let mut p = Block::new(1032);
    p.half(0, (o.width - 1) as u16);
    p.half(2, (o.height - 1) as u16);
    p.word(4, recon);
    p.word(8, va.coded);
    for i in 0..8 {
        p.word(12 + 4 * i, if i == 0 && !key { previous } else { INVALID });
    }
    p.byte(52, 7);
    p.byte(53, order as u8);
    p.byte(54, if key { 0xff } else { 1 });
    if !key {
        // The first list searches its first slot, the last frame.
        p.word(56, 1);
    }
    // A key frame is error resilient; every frame leaves the end-of-frame CDF update off.
    p.word(64, u32::from(!key) | u32::from(key) << 2 | 1 << 7);
    p.byte(71, FILTER_LEVEL as u8);
    p.byte(72, FILTER_LEVEL as u8);
    p.byte(73, FILTER_LEVEL as u8);
    p.byte(74, FILTER_LEVEL as u8);
    p.byte(76, 8);
    p.set(78, &[1, 0, 0, 0, 0xff, 0, 0xff, 0xff]);
    p.byte(88, QINDEX);
    p.byte(94, 1);
    p.byte(95, 255);
    // Transform mode select, single reference.
    p.word(100, 2 << 7);
    p.byte(260, 1);
    p.byte(261, 1);
    p.half(264, (cols - 1) as u16);
    p.half(390, (rows - 1) as u16);
    p.byte(519, 0);
    p.byte(520, (CDEF_Y.0 << 2 | CDEF_Y.1) as u8);
    p.byte(528, (CDEF_UV.0 << 2 | CDEF_UV.1) as u8);
    for i in 0..7 {
        let at = 540 + 56 * i;
        p.word(at + 4 + 8, 1 << 16);
        p.word(at + 4 + 20, 1 << 16);
    }
    p.word(932, offsets.qindex);
    p.word(940, offsets.loop_filter);
    p.word(944, offsets.cdef);
    p.word(948, offsets.cdef_bits);
    p.word(952, 1);
    p.word(956, offsets.total_bits);
    p.byte(960, 2);
    buffers.push((PICTURE_BUFFER, p));
    packed(&mut buffers, PACKED_PICTURE, &header);

    // One tile group, the only tile.
    buffers.push((SLICE_BUFFER, Block::new(20)));
    buffers
}
