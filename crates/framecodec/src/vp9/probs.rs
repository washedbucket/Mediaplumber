//! `Probs` is one frame context. `read_compressed` applies the deltas of the compressed header and returns the transform and reference modes. `Counts` collects what a frame decoded; `adapt_coefficients` and `adapt_modes` merge the counts into the context the frame started from.

use super::bits::Bool;
use super::data::*;
use super::header::{SWITCHABLE, UncompressedHeader};

pub type Coefficients = [[[[[u8; 3]; 6]; 6]; 2]; 2];

#[derive(Clone)]
pub struct Probs {
    pub tx8: [[u8; 1]; 2],
    pub tx16: [[u8; 2]; 2],
    pub tx32: [[u8; 3]; 2],
    pub coef: [Coefficients; 4],
    pub skip: [u8; 3],
    pub inter_mode: [[u8; 3]; 7],
    pub interp: [[u8; 2]; 4],
    pub is_inter: [u8; 4],
    pub comp_mode: [u8; 5],
    pub single_ref: [[u8; 2]; 5],
    pub comp_ref: [u8; 5],
    pub y_mode: [[u8; 9]; 4],
    pub uv_mode: [[u8; 9]; 10],
    pub partition: [[u8; 3]; 16],
    pub mv: NmvContext,
}

impl Default for Probs {
    fn default() -> Self {
        Self {
            tx8: DEFAULT_TX_8X8_PROBS,
            tx16: DEFAULT_TX_16X16_PROBS,
            tx32: DEFAULT_TX_32X32_PROBS,
            coef: [DEFAULT_COEF_PROBS_4X4, DEFAULT_COEF_PROBS_8X8, DEFAULT_COEF_PROBS_16X16, DEFAULT_COEF_PROBS_32X32],
            skip: DEFAULT_SKIP_PROBS,
            inter_mode: DEFAULT_INTER_MODE_PROBS,
            interp: DEFAULT_SWITCHABLE_INTERP_PROBS,
            is_inter: DEFAULT_INTRA_INTER_PROBS,
            comp_mode: DEFAULT_COMP_INTER_PROBS,
            single_ref: DEFAULT_SINGLE_REF_PROBS,
            comp_ref: DEFAULT_COMP_REF_PROBS,
            y_mode: DEFAULT_Y_MODE_PROBS,
            uv_mode: DEFAULT_UV_MODE_PROBS,
            partition: DEFAULT_PARTITION_PROBS,
            mv: DEFAULT_NMV_CONTEXT,
        }
    }
}

pub const ONLY_4X4: u8 = 0;
pub const TX_MODE_SELECT: u8 = 4;
pub const SINGLE: u8 = 0;
pub const COMPOUND: u8 = 1;
pub const SELECT: u8 = 2;

pub struct FrameModes {
    pub tx_mode: u8,
    pub reference_mode: u8,
}

const REMAP: [u8; 255] = remap_table();

const fn remap_table() -> [u8; 255] {
    let mut table = [253u8; 255];
    let mut i = 0;
    while i < 20 {
        table[i] = 7 + 13 * i as u8;
        i += 1;
    }
    let mut value = 1u8;
    while value <= 253 {
        if value < 7 || !(value - 7).is_multiple_of(13) {
            table[i] = value;
            i += 1;
        }
        value += 1;
    }
    table
}

fn subexp(b: &mut Bool) -> usize {
    if !b.read(128) {
        return b.literal(4) as usize;
    }
    if !b.read(128) {
        return b.literal(4) as usize + 16;
    }
    if !b.read(128) {
        return b.literal(5) as usize + 32;
    }
    let value = b.literal(7) as usize;
    if value < 65 { value + 64 } else { (value << 1) - 1 + b.literal(1) as usize }
}

fn update(b: &mut Bool, p: &mut u8) {
    if !b.read(252) {
        return;
    }
    let delta = subexp(b).min(254);
    let v = i32::from(REMAP[delta]);
    let m = i32::from(*p) - 1;
    let recenter = |v: i32, m: i32| {
        if v > 2 * m {
            v
        } else if v & 1 != 0 {
            m - ((v + 1) >> 1)
        } else {
            m + (v >> 1)
        }
    };
    *p = if (m << 1) <= 255 { 1 + recenter(v, m) } else { 255 - recenter(v, 254 - m) } as u8;
}

fn update_all(b: &mut Bool, probabilities: &mut [u8]) {
    probabilities.iter_mut().for_each(|p| update(b, p));
}

fn update_mv(b: &mut Bool, probabilities: &mut [u8]) {
    for p in probabilities {
        if b.read(252) {
            *p = (b.literal(7) << 1 | 1) as u8;
        }
    }
}

pub fn read_compressed(b: &mut Bool, probs: &mut Probs, h: &UncompressedHeader) -> FrameModes {
    let mut tx_mode = ONLY_4X4;
    if !h.quant.lossless() {
        tx_mode = b.literal(2) as u8;
        if tx_mode == 3 {
            tx_mode += b.literal(1) as u8;
        }
    }
    if tx_mode == TX_MODE_SELECT {
        probs.tx8.iter_mut().for_each(|p| update_all(b, p));
        probs.tx16.iter_mut().for_each(|p| update_all(b, p));
        probs.tx32.iter_mut().for_each(|p| update_all(b, p));
    }
    let largest = [0, 1, 2, 3, 3][usize::from(tx_mode)];
    for coef in probs.coef.iter_mut().take(largest + 1) {
        if !b.read(128) {
            continue;
        }
        for plane in coef {
            for reference in plane {
                for (band, contexts) in reference.iter_mut().enumerate() {
                    for context in contexts.iter_mut().take(if band == 0 { 3 } else { 6 }) {
                        update_all(b, context);
                    }
                }
            }
        }
    }
    update_all(b, &mut probs.skip);
    let mut reference_mode = SINGLE;
    if !h.is_intra_only() {
        probs.inter_mode.iter_mut().for_each(|p| update_all(b, p));
        if h.interp_filter == SWITCHABLE {
            probs.interp.iter_mut().for_each(|p| update_all(b, p));
        }
        update_all(b, &mut probs.is_inter);
        let bias = &h.ref_frame_sign_bias;
        if (bias[2] != bias[1] || bias[3] != bias[1]) && b.read(128) {
            reference_mode = if b.read(128) { SELECT } else { COMPOUND };
        }
        if reference_mode == SELECT {
            update_all(b, &mut probs.comp_mode);
        }
        if reference_mode != COMPOUND {
            probs.single_ref.iter_mut().for_each(|p| update_all(b, p));
        }
        if reference_mode != SINGLE {
            update_all(b, &mut probs.comp_ref);
        }
        probs.y_mode.iter_mut().for_each(|p| update_all(b, p));
        probs.partition.iter_mut().for_each(|p| update_all(b, p));
        update_mv(b, &mut probs.mv.joints);
        for c in &mut probs.mv.comps {
            update_mv(b, std::slice::from_mut(&mut c.sign));
            update_mv(b, &mut c.classes);
            update_mv(b, &mut c.class0);
            update_mv(b, &mut c.bits);
        }
        for c in &mut probs.mv.comps {
            c.class0_fp.iter_mut().for_each(|p| update_mv(b, p));
            update_mv(b, &mut c.fp);
        }
        if h.allow_high_precision_mv {
            for c in &mut probs.mv.comps {
                update_mv(b, std::slice::from_mut(&mut c.class0_hp));
                update_mv(b, std::slice::from_mut(&mut c.hp));
            }
        }
    }
    FrameModes { tx_mode, reference_mode }
}

#[derive(Clone, Default)]
pub struct MvCounts {
    pub sign: [u32; 2],
    pub classes: [u32; 11],
    pub class0: [u32; 2],
    pub bits: [[u32; 2]; 10],
    pub class0_fp: [[u32; 4]; 2],
    pub fp: [u32; 4],
    pub class0_hp: [u32; 2],
    pub hp: [u32; 2],
}

pub type CoefficientCounts = [[[[[u32; 4]; 6]; 6]; 2]; 2];
pub type BranchCounts = [[[[u32; 6]; 6]; 2]; 2];

#[derive(Clone, Default)]
pub struct Counts {
    pub coef: [CoefficientCounts; 4],
    pub eob_branch: [BranchCounts; 4],
    pub tx: [[u32; 4]; 6],
    pub skip: [[u32; 2]; 3],
    pub inter_mode: [[u32; 4]; 7],
    pub interp: [[u32; 3]; 4],
    pub is_inter: [[u32; 2]; 4],
    pub comp_mode: [[u32; 2]; 5],
    pub single_ref: [[[u32; 2]; 2]; 5],
    pub comp_ref: [[u32; 2]; 5],
    pub y_mode: [[u32; 10]; 4],
    pub uv_mode: [[u32; 10]; 10],
    pub partition: [[u32; 4]; 16],
    pub joints: [u32; 4],
    pub mv: [MvCounts; 2],
}

fn merge(p: u8, zeros: u32, ones: u32, saturation: u32, factor: u32) -> u8 {
    let total = u64::from(zeros) + u64::from(ones);
    if total == 0 {
        return p;
    }
    let observed = ((u64::from(zeros) * 256 + total / 2) / total).clamp(1, 255) as u32;
    let factor = factor * (total.min(u64::from(saturation)) as u32) / saturation;
    ((u32::from(p) * (256 - factor) + observed * factor + 128) >> 8) as u8
}

fn binary(p: &mut u8, counts: &[u32; 2]) {
    *p = merge(*p, counts[0], counts[1], 20, 128);
}

fn tree(shape: &[i8], node: usize, counts: &[u32], probabilities: &mut [u8]) -> u32 {
    let mut side = |child: i8| {
        if child <= 0 {
            counts[(-i32::from(child)) as usize]
        } else {
            tree(shape, child as usize, counts, probabilities)
        }
    };
    let (left, right) = (side(shape[node]), side(shape[node + 1]));
    let p = &mut probabilities[node >> 1];
    *p = merge(*p, left, right, 20, 128);
    left + right
}

pub fn adapt_coefficients(probs: &mut Probs, before: &Probs, counts: &Counts, factor: u32) {
    for t in 0..4 {
        for i in 0..2 {
            for j in 0..2 {
                for band in 0..6 {
                    for c in 0..if band == 0 { 3 } else { 6 } {
                        let n = &counts.coef[t][i][j][band][c];
                        let pre = &before.coef[t][i][j][band][c];
                        let checked = counts.eob_branch[t][i][j][band][c];
                        let branches = [(n[3], checked.saturating_sub(n[3])), (n[0], n[1] + n[2]), (n[1], n[2])];
                        for (k, (zeros, ones)) in branches.into_iter().enumerate() {
                            probs.coef[t][i][j][band][c][k] = merge(pre[k], zeros, ones, 24, factor);
                        }
                    }
                }
            }
        }
    }
}

pub fn adapt_modes(probs: &mut Probs, before: &Probs, counts: &Counts, h: &UncompressedHeader, tx_mode: u8) {
    let coef = probs.coef;
    let current_tx = (probs.tx8, probs.tx16, probs.tx32);
    let current_interp = probs.interp;
    let current_mv_hp =
        [(probs.mv.comps[0].class0_hp, probs.mv.comps[0].hp), (probs.mv.comps[1].class0_hp, probs.mv.comps[1].hp)];
    *probs = before.clone();
    probs.coef = coef;
    for i in 0..4 {
        binary(&mut probs.is_inter[i], &counts.is_inter[i]);
    }
    for i in 0..5 {
        binary(&mut probs.comp_mode[i], &counts.comp_mode[i]);
        binary(&mut probs.comp_ref[i], &counts.comp_ref[i]);
        for j in 0..2 {
            binary(&mut probs.single_ref[i][j], &counts.single_ref[i][j]);
        }
    }
    for i in 0..7 {
        tree(&INTER_MODE_TREE_OFFSETS, 0, &counts.inter_mode[i], &mut probs.inter_mode[i]);
    }
    for i in 0..4 {
        tree(&INTRA_MODE_TREE, 0, &counts.y_mode[i], &mut probs.y_mode[i]);
    }
    for i in 0..10 {
        tree(&INTRA_MODE_TREE, 0, &counts.uv_mode[i], &mut probs.uv_mode[i]);
    }
    for i in 0..16 {
        tree(&PARTITION_TREE, 0, &counts.partition[i], &mut probs.partition[i]);
    }
    if h.interp_filter == SWITCHABLE {
        for i in 0..4 {
            tree(&SWITCHABLE_INTERP_TREE, 0, &counts.interp[i], &mut probs.interp[i]);
        }
    } else {
        probs.interp = current_interp;
    }
    if tx_mode == TX_MODE_SELECT {
        for i in 0..2 {
            let small = &counts.tx[i];
            binary(&mut probs.tx8[i][0], &[small[0], small[1]]);
            let middle = &counts.tx[2 + i];
            binary(&mut probs.tx16[i][0], &[middle[0], middle[1] + middle[2]]);
            binary(&mut probs.tx16[i][1], &[middle[1], middle[2]]);
            let large = &counts.tx[4 + i];
            binary(&mut probs.tx32[i][0], &[large[0], large[1] + large[2] + large[3]]);
            binary(&mut probs.tx32[i][1], &[large[1], large[2] + large[3]]);
            binary(&mut probs.tx32[i][2], &[large[2], large[3]]);
        }
    } else {
        (probs.tx8, probs.tx16, probs.tx32) = current_tx;
    }
    for i in 0..3 {
        binary(&mut probs.skip[i], &counts.skip[i]);
    }
    tree(&MV_JOINT_TREE, 0, &counts.joints, &mut probs.mv.joints);
    for (i, c) in probs.mv.comps.iter_mut().enumerate() {
        let n = &counts.mv[i];
        binary(&mut c.sign, &n.sign);
        tree(&MV_CLASS_TREE, 0, &n.classes, &mut c.classes);
        tree(&MV_CLASS0_TREE, 0, &n.class0, &mut c.class0);
        for j in 0..10 {
            binary(&mut c.bits[j], &n.bits[j]);
        }
        for j in 0..2 {
            tree(&MV_FP_TREE, 0, &n.class0_fp[j], &mut c.class0_fp[j]);
        }
        tree(&MV_FP_TREE, 0, &n.fp, &mut c.fp);
        if h.allow_high_precision_mv {
            binary(&mut c.class0_hp, &n.class0_hp);
            binary(&mut c.hp, &n.hp);
        } else {
            (c.class0_hp, c.hp) = current_mv_hp[i];
        }
    }
}

pub const INTER_MODE_TREE_OFFSETS: [i8; 6] = [-2, 2, 0, 4, -1, -3];
