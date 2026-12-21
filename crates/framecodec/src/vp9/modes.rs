//! `read_block` reads the mode information of one block: segment, skip, transform size, intra modes, or reference frames, inter mode, interpolation filter and motion vectors, choosing contexts from the blocks above and to the left.

use super::bits::Bool;
use super::data::*;
use super::header::SWITCHABLE;
use super::mvpred::{Candidates, candidates};
use super::probs::{COMPOUND, SELECT, TX_MODE_SELECT};
use super::state::*;

struct At {
    row: usize,
    col: usize,
    size: usize,
    wide: usize,
    high: usize,
}

pub fn read_block(f: &mut Frame, b: &mut Bool, row: usize, col: usize, size: usize) -> Info {
    let at = At {
        row,
        col,
        size,
        wide: (WIDE[size] / 2).max(1).min(f.mi_cols - col),
        high: (HIGH[size] / 2).max(1).min(f.mi_rows - row),
    };
    let mut info = Info { size: size as u8, ..Info::default() };
    if f.h.is_intra_only() {
        intra_frame(f, b, &at, &mut info);
    } else {
        inter_frame(f, b, &at, &mut info);
    }
    for y in 0..at.high {
        let start = (row + y) * f.mi_cols + col;
        f.info[start..start + at.wide].fill(info);
    }
    info
}

fn store_segment(f: &mut Frame, at: &At, id: u8) {
    for y in 0..at.high {
        let start = (at.row + y) * f.mi_cols + at.col;
        f.segments[start..start + at.wide].fill(id);
    }
}

fn old_segment(f: &Frame, at: &At) -> u8 {
    let mut id = 7;
    for y in 0..at.high {
        for x in 0..at.wide {
            id = id.min(f.old_segments[(at.row + y) * f.mi_cols + at.col + x]);
        }
    }
    id
}

fn copy_segments(f: &mut Frame, at: &At) {
    for y in 0..at.high {
        let start = (at.row + y) * f.mi_cols + at.col;
        f.segments[start..start + at.wide].copy_from_slice(&f.old_segments[start..start + at.wide]);
    }
}

fn read_skip(f: &mut Frame, b: &mut Bool, at: &At, segment: u8) -> bool {
    if f.feature(segment, Features::SKIP).is_some() {
        return true;
    }
    let context = f.above(at.row, at.col).map_or(0, |i| usize::from(i.skip))
        + f.left(at.row, at.col).map_or(0, |i| usize::from(i.skip));
    let skip = b.read(f.probs.skip[context]);
    f.counts.skip[context][usize::from(skip)] += 1;
    skip
}

fn read_tx_size(f: &mut Frame, b: &mut Bool, at: &At, select: bool) -> u8 {
    let largest = MAX_TXSIZE_LOOKUP[at.size];
    if !(select && at.size >= 3 && f.modes.tx_mode == TX_MODE_SELECT) {
        return largest.min([0, 1, 2, 3, 3][usize::from(f.modes.tx_mode)]);
    }
    let neighbour = |i: &Info| if i.skip { largest } else { i.tx };
    let above = f.above(at.row, at.col).map(neighbour);
    let left = f.left(at.row, at.col).map(neighbour);
    let a = above.or(left).unwrap_or(largest);
    let l = left.or(above).unwrap_or(largest);
    let context = usize::from(a + l > largest);
    let probabilities: &[u8] = match largest {
        1 => &f.probs.tx8[context],
        2 => &f.probs.tx16[context],
        _ => &f.probs.tx32[context],
    };
    let mut tx = u8::from(b.read(probabilities[0]));
    if tx != 0 && largest >= 2 {
        tx += u8::from(b.read(probabilities[1]));
        if tx != 1 && largest >= 3 {
            tx += u8::from(b.read(probabilities[2]));
        }
    }
    f.counts.tx[usize::from(largest - 1) * 2 + context][usize::from(tx)] += 1;
    tx
}

fn intra_frame(f: &mut Frame, b: &mut Bool, at: &At, info: &mut Info) {
    if f.h.seg.enabled {
        if f.h.seg.update_map {
            info.segment = b.tree(&SEGMENT_TREE, &f.h.seg.tree_probs) as u8;
            store_segment(f, at, info.segment);
        } else {
            copy_segments(f, at);
        }
    }
    info.skip = read_skip(f, b, at, info.segment);
    info.tx = read_tx_size(f, b, at, true);
    let above = f.above(at.row, at.col).map(|i| if i.inter() { [DC; 4] } else { i.sub_modes }).unwrap_or([DC; 4]);
    let left = f.left(at.row, at.col).map(|i| if i.inter() { [DC; 4] } else { i.sub_modes }).unwrap_or([DC; 4]);
    let mut modes = [DC; 4];
    each_sub_block(at.size, |block, covers| {
        let a = usize::from(if block < 2 { above[block + 2] } else { modes[block - 2] });
        let l = usize::from(if block & 1 == 0 { left[block + 1] } else { modes[block - 1] });
        let mode = b.tree(&INTRA_MODE_TREE, &KF_Y_MODE_PROBS[a][l]) as u8;
        covers.iter().for_each(|&i| modes[i] = mode);
    });
    info.sub_modes = modes;
    info.mode = modes[3];
    info.uv_mode = b.tree(&INTRA_MODE_TREE, &KF_UV_MODE_PROBS[usize::from(info.mode)]) as u8;
}

fn each_sub_block(size: usize, mut each: impl FnMut(usize, &[usize])) {
    match size {
        0 => (0..4).for_each(|i| each(i, &[i])),
        1 => {
            each(0, &[0, 2]);
            each(1, &[1, 3]);
        }
        2 => {
            each(0, &[0, 1]);
            each(2, &[2, 3]);
        }
        _ => each(0, &[0, 1, 2, 3]),
    }
}

fn inter_frame(f: &mut Frame, b: &mut Bool, at: &At, info: &mut Info) {
    info.segment = inter_segment(f, b, at);
    info.skip = read_skip(f, b, at, info.segment);
    let inter = match f.feature(info.segment, Features::REFERENCE) {
        Some(reference) => reference != i32::from(INTRA),
        None => {
            let above = f.above(at.row, at.col).map(|i| !i.inter());
            let left = f.left(at.row, at.col).map(|i| !i.inter());
            let context = match (above, left) {
                (Some(true), Some(true)) => 3,
                (Some(a), Some(l)) => usize::from(a || l),
                (Some(edge), None) | (None, Some(edge)) => 2 * usize::from(edge),
                (None, None) => 0,
            };
            let inter = b.read(f.probs.is_inter[context]);
            f.counts.is_inter[context][usize::from(inter)] += 1;
            inter
        }
    };
    info.tx = read_tx_size(f, b, at, !info.skip || !inter);
    if inter {
        inter_block(f, b, at, info);
    } else {
        intra_block(f, b, at, info);
    }
}

fn inter_segment(f: &mut Frame, b: &mut Bool, at: &At) -> u8 {
    if !f.h.seg.enabled {
        return 0;
    }
    if !f.h.seg.update_map {
        let id = old_segment(f, at);
        copy_segments(f, at);
        return id;
    }
    let id = if f.h.seg.temporal_update {
        let above = if at.row > 0 { f.above_predicted[at.col] } else { 0 };
        let context = usize::from(above + f.left_predicted[at.row & 7]);
        let predicted = b.read(f.h.seg.pred_probs[context]);
        let width = (WIDE[at.size] / 2).max(1);
        let height = (HIGH[at.size] / 2).max(1);
        for x in at.col..(at.col + width).min(f.above_predicted.len()) {
            f.above_predicted[x] = u8::from(predicted);
        }
        for y in (at.row & 7)..((at.row & 7) + height).min(8) {
            f.left_predicted[y] = u8::from(predicted);
        }
        if predicted { old_segment(f, at) } else { b.tree(&SEGMENT_TREE, &f.h.seg.tree_probs) as u8 }
    } else {
        b.tree(&SEGMENT_TREE, &f.h.seg.tree_probs) as u8
    };
    store_segment(f, at, id);
    id
}

fn intra_block(f: &mut Frame, b: &mut Bool, at: &At, info: &mut Info) {
    let group = if at.size < 3 { 0 } else { usize::from(SIZE_GROUP_LOOKUP[at.size]) };
    let mut modes = [DC; 4];
    each_sub_block(at.size, |_, covers| {
        let mode = b.tree(&INTRA_MODE_TREE, &f.probs.y_mode[group]);
        f.counts.y_mode[group][mode] += 1;
        covers.iter().for_each(|&i| modes[i] = mode as u8);
    });
    info.sub_modes = modes;
    info.mode = modes[3];
    let luma = usize::from(info.mode);
    let uv = b.tree(&INTRA_MODE_TREE, &f.probs.uv_mode[luma]);
    f.counts.uv_mode[luma][uv] += 1;
    info.uv_mode = uv as u8;
}

fn reference_mode_context(above: Option<&Info>, left: Option<&Info>, fixed: i8) -> usize {
    match (above, left) {
        (Some(a), Some(l)) => match (a.compound(), l.compound()) {
            (false, false) => usize::from((a.reference[0] == fixed) != (l.reference[0] == fixed)),
            (false, true) => 2 + usize::from(a.reference[0] == fixed || !a.inter()),
            (true, false) => 2 + usize::from(l.reference[0] == fixed || !l.inter()),
            (true, true) => 4,
        },
        (Some(e), None) | (None, Some(e)) => {
            if e.compound() {
                3
            } else {
                usize::from(e.reference[0] == fixed)
            }
        }
        (None, None) => 1,
    }
}

fn compound_context(above: Option<&Info>, left: Option<&Info>, fixed: i8, var: [i8; 2], index: usize) -> usize {
    let pick = |i: &Info| if i.compound() { i.reference[index] } else { i.reference[0] };
    match (above, left) {
        (Some(a), Some(l)) => match (a.inter(), l.inter()) {
            (false, false) => 2,
            (false, true) => 1 + 2 * usize::from(pick(l) != var[1]),
            (true, false) => 1 + 2 * usize::from(pick(a) != var[1]),
            (true, true) => {
                let (va, vl) = (pick(a), pick(l));
                let (a_single, l_single) = (!a.compound(), !l.compound());
                if va == vl && var[1] == va {
                    0
                } else if a_single && l_single {
                    if (va == fixed && vl == var[0]) || (vl == fixed && va == var[0]) {
                        4
                    } else if va == vl {
                        3
                    } else {
                        1
                    }
                } else if a_single || l_single {
                    let compound = if l_single { va } else { vl };
                    let single = if a_single { va } else { vl };
                    if compound == var[1] && single != var[1] {
                        1
                    } else if single == var[1] && compound != var[1] {
                        2
                    } else {
                        4
                    }
                } else if va == vl {
                    4
                } else {
                    2
                }
            }
        },
        (Some(e), None) | (None, Some(e)) => {
            if !e.inter() {
                2
            } else if e.compound() {
                4 * usize::from(e.reference[index] != var[1])
            } else {
                3 * usize::from(e.reference[0] != var[1])
            }
        }
        (None, None) => 2,
    }
}

fn has(i: &Info, frame: i8) -> bool {
    i.reference[0] == frame || i.reference[1] == frame
}

fn first_bit_context(above: Option<&Info>, left: Option<&Info>) -> usize {
    let one = |e: &Info| {
        if e.compound() { 1 + usize::from(has(e, LAST)) } else { 4 * usize::from(e.reference[0] == LAST) }
    };
    match (above, left) {
        (Some(a), Some(l)) => match (a.inter(), l.inter()) {
            (false, false) => 2,
            (false, true) => one(l),
            (true, false) => one(a),
            (true, true) => match (a.compound(), l.compound()) {
                (true, true) => 1 + usize::from(has(a, LAST) || has(l, LAST)),
                (false, false) => 2 * usize::from(a.reference[0] == LAST) + 2 * usize::from(l.reference[0] == LAST),
                (a_compound, _) => {
                    let (single, both) = if a_compound { (l, a) } else { (a, l) };
                    usize::from(has(both, LAST)) + if single.reference[0] == LAST { 3 } else { 0 }
                }
            },
        },
        (Some(e), None) | (None, Some(e)) => {
            if e.inter() {
                one(e)
            } else {
                2
            }
        }
        (None, None) => 2,
    }
}

fn second_bit_context(above: Option<&Info>, left: Option<&Info>) -> usize {
    match (above, left) {
        (Some(a), Some(l)) => match (a.inter(), l.inter()) {
            (false, false) => 2,
            (false, true) | (true, false) => {
                let e = if a.inter() { a } else { l };
                if e.compound() {
                    1 + 2 * usize::from(has(e, GOLDEN))
                } else if e.reference[0] == LAST {
                    3
                } else {
                    4 * usize::from(e.reference[0] == GOLDEN)
                }
            }
            (true, true) => match (a.compound(), l.compound()) {
                (true, true) => {
                    if a.reference == l.reference {
                        3 * usize::from(has(a, GOLDEN))
                    } else {
                        2
                    }
                }
                (false, false) => {
                    let (x, y) = (a.reference[0], l.reference[0]);
                    if x == LAST && y == LAST {
                        3
                    } else if x == LAST || y == LAST {
                        4 * usize::from((if x == LAST { y } else { x }) == GOLDEN)
                    } else {
                        2 * usize::from(x == GOLDEN) + 2 * usize::from(y == GOLDEN)
                    }
                }
                (a_compound, _) => {
                    let (single, both) = if a_compound { (l, a) } else { (a, l) };
                    let golden = usize::from(has(both, GOLDEN));
                    match single.reference[0] {
                        GOLDEN => 3 + golden,
                        ALTREF => golden,
                        _ => 1 + 2 * golden,
                    }
                }
            },
        },
        (Some(e), None) | (None, Some(e)) => {
            if !e.inter() || (e.reference[0] == LAST && !e.compound()) {
                2
            } else if !e.compound() {
                4 * usize::from(e.reference[0] == GOLDEN)
            } else {
                3 * usize::from(has(e, GOLDEN))
            }
        }
        (None, None) => 2,
    }
}

fn read_references(f: &mut Frame, b: &mut Bool, at: &At, segment: u8) -> [i8; 2] {
    if let Some(reference) = f.feature(segment, Features::REFERENCE) {
        return [reference as i8, NONE];
    }
    let above = f.above(at.row, at.col).copied();
    let left = f.left(at.row, at.col).copied();
    let (above, left) = (above.as_ref(), left.as_ref());
    let bias = f.h.ref_frame_sign_bias;
    let (fixed, var) = if bias[1] == bias[2] {
        (ALTREF, [LAST, GOLDEN])
    } else if bias[1] == bias[3] {
        (GOLDEN, [LAST, ALTREF])
    } else {
        (LAST, [GOLDEN, ALTREF])
    };
    let compound = if f.modes.reference_mode == SELECT {
        let context = reference_mode_context(above, left, fixed);
        let compound = b.read(f.probs.comp_mode[context]);
        f.counts.comp_mode[context][usize::from(compound)] += 1;
        compound
    } else {
        f.modes.reference_mode == COMPOUND
    };
    if compound {
        let index = usize::from(bias[fixed as usize]);
        let context = compound_context(above, left, fixed, var, usize::from(index == 0));
        let bit = b.read(f.probs.comp_ref[context]);
        f.counts.comp_ref[context][usize::from(bit)] += 1;
        let mut out = [NONE; 2];
        out[index] = fixed;
        out[1 - index] = var[usize::from(bit)];
        return out;
    }
    let context = first_bit_context(above, left);
    let first = b.read(f.probs.single_ref[context][0]);
    f.counts.single_ref[context][0][usize::from(first)] += 1;
    if !first {
        return [LAST, NONE];
    }
    let context = second_bit_context(above, left);
    let second = b.read(f.probs.single_ref[context][1]);
    f.counts.single_ref[context][1][usize::from(second)] += 1;
    [if second { ALTREF } else { GOLDEN }, NONE]
}

fn read_inter_mode(f: &mut Frame, b: &mut Bool, context: usize) -> u8 {
    let offset = b.tree(&INTER_MODE_TREE, &f.probs.inter_mode[context]);
    f.counts.inter_mode[context][offset] += 1;
    NEARESTMV + offset as u8
}

fn inter_block(f: &mut Frame, b: &mut Bool, at: &At, info: &mut Info) {
    info.reference = read_references(f, b, at, info.segment);
    let count = if info.compound() { 2 } else { 1 };
    let mut found = [Candidates::default(); 2];
    #[allow(clippy::needless_range_loop)]
    for i in 0..count {
        found[i] = candidates(f, at.row, at.col, at.size, info.reference[i], None);
    }
    let context = found[0].context;
    let skip_feature = f.feature(info.segment, Features::SKIP).is_some();
    let mut mode = ZEROMV;
    if !skip_feature && at.size >= 3 {
        mode = read_inter_mode(f, b, context);
    }
    if f.h.interp_filter == SWITCHABLE {
        let filter = |i: Option<&Info>| i.filter(|i| i.inter()).map_or(3, |i| i.filter);
        let (l, a) = (filter(f.left(at.row, at.col)), filter(f.above(at.row, at.col)));
        let context = usize::from(if l == a || a == 3 {
            l
        } else if l == 3 {
            a
        } else {
            3
        });
        let chosen = b.tree(&SWITCHABLE_INTERP_TREE, &f.probs.interp[context]);
        f.counts.interp[context][chosen] += 1;
        info.filter = chosen as u8;
    } else {
        info.filter = f.h.interp_filter;
    }
    let mut best = [Mv::default(); 2];
    let mut nearest = [Mv::default(); 2];
    let mut near = [Mv::default(); 2];
    for i in 0..count {
        let [first, second] = found[i].usable(f, at.row, at.col, at.size);
        (best[i], nearest[i], near[i]) = (first, first, second);
    }
    if at.size >= 3 {
        info.mode = mode;
        let pair = match mode {
            NEARESTMV => nearest,
            NEARMV => near,
            NEWMV => read_new(f, b, best, count),
            _ => [Mv::default(); 2],
        };
        info.mv = [pair; 4];
        return;
    }
    let mut mvs = [[Mv::default(); 2]; 4];
    each_sub_block(at.size, |block, covers| {
        let mode = if skip_feature { ZEROMV } else { read_inter_mode(f, b, context) };
        let mut pair = [Mv::default(); 2];
        if mode == NEARESTMV || mode == NEARMV {
            #[allow(clippy::needless_range_loop)]
            for i in 0..count {
                let [first, second] = sub_block_candidates(f, at, info.reference[i], i, block, &mvs);
                pair[i] = if mode == NEARESTMV { first } else { second };
            }
        } else if mode == NEWMV {
            pair = read_new(f, b, best, count);
        }
        covers.iter().for_each(|&i| mvs[i] = pair);
        info.mode = mode;
    });
    info.mv = mvs;
}

fn sub_block_candidates(f: &Frame, at: &At, reference: i8, list: usize, block: usize, done: &[[Mv; 2]; 4]) -> [Mv; 2] {
    let found = candidates(f, at.row, at.col, at.size, reference, Some(block));
    let [first, second] = found.list;
    let other = |skip: Mv, among: &[Mv]| among.iter().copied().find(|&v| v != skip).unwrap_or_default();
    match block {
        0 => [first, second],
        1 | 2 => {
            let nearest = done[0][list];
            [nearest, other(nearest, &[first, second])]
        }
        _ => {
            let nearest = done[2][list];
            [nearest, other(nearest, &[done[1][list], done[0][list], first, second])]
        }
    }
}

fn read_new(f: &mut Frame, b: &mut Bool, best: [Mv; 2], count: usize) -> [Mv; 2] {
    let mut out = [Mv::default(); 2];
    for i in 0..count {
        let joint = b.tree(&MV_JOINT_TREE, &f.probs.mv.joints);
        f.counts.joints[joint] += 1;
        let fine = f.h.allow_high_precision_mv && best[i].small();
        let row = if joint >= 2 { read_component(f, b, 0, fine) } else { 0 };
        let col = if joint & 1 != 0 { read_component(f, b, 1, fine) } else { 0 };
        out[i] = Mv { row: (i32::from(best[i].row) + row) as i16, col: (i32::from(best[i].col) + col) as i16 };
    }
    out
}

fn read_component(f: &mut Frame, b: &mut Bool, axis: usize, fine: bool) -> i32 {
    let p = &f.probs.mv.comps[axis];
    let n = &mut f.counts.mv[axis];
    let negative = b.read(p.sign);
    n.sign[usize::from(negative)] += 1;
    let class = b.tree(&MV_CLASS_TREE, &p.classes);
    n.classes[class] += 1;
    let mut whole = 0usize;
    if class == 0 {
        whole = usize::from(b.read(p.class0[0]));
        n.class0[whole] += 1;
    } else {
        for i in 0..class {
            let bit = usize::from(b.read(p.bits[i]));
            n.bits[i][bit] += 1;
            whole |= bit << i;
        }
    }
    let fraction = if class == 0 {
        let v = b.tree(&MV_FP_TREE, &p.class0_fp[whole]);
        n.class0_fp[whole][v] += 1;
        v
    } else {
        let v = b.tree(&MV_FP_TREE, &p.fp);
        n.fp[v] += 1;
        v
    };
    let high = if !fine { 1 } else { usize::from(b.read(if class == 0 { p.class0_hp } else { p.hp })) };
    if class == 0 {
        n.class0_hp[high] += 1;
    } else {
        n.hp[high] += 1;
    }
    let base = if class == 0 { 0 } else { 2 << (class + 2) };
    let magnitude = (base + ((whole << 3) | (fraction << 1) | high) + 1) as i32;
    if negative { -magnitude } else { magnitude }
}
