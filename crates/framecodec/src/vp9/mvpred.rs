//! Motion vector prediction: `candidates` collects up to two vectors from neighbouring blocks and the previous frame; `usable` rounds them to the allowed precision and clamps them.

use super::data::{COUNTER_TO_CONTEXT, MODE_2_COUNTER, MV_REF_BLOCKS};
use super::state::*;

impl Mv {
    pub fn small(self) -> bool {
        (self.row.unsigned_abs() >> 3) < 8 && (self.col.unsigned_abs() >> 3) < 8
    }

    fn negated(self) -> Self {
        Self { row: -self.row, col: -self.col }
    }

    fn clamped(self, row: usize, col: usize, size: usize, f: &Frame, margin: i32) -> Self {
        let high = (HIGH[size] / 2).max(1) as i32;
        let wide = (WIDE[size] / 2).max(1) as i32;
        let top = -(row as i32) * 64;
        let bottom = (f.mi_rows as i32 - high - row as i32) * 64;
        let left = -(col as i32) * 64;
        let right = (f.mi_cols as i32 - wide - col as i32) * 64;
        Self {
            row: i32::from(self.row).clamp(top - margin, bottom + margin) as i16,
            col: i32::from(self.col).clamp(left - margin, right + margin) as i16,
        }
    }
}

#[derive(Clone, Copy, Default)]
pub struct Candidates {
    pub list: [Mv; 2],
    pub context: usize,
}

impl Candidates {
    pub fn usable(&self, f: &Frame, row: usize, col: usize, size: usize) -> [Mv; 2] {
        self.list.map(|mut mv| {
            if !(f.h.allow_high_precision_mv && mv.small()) {
                if mv.row & 1 != 0 {
                    mv.row -= mv.row.signum();
                }
                if mv.col & 1 != 0 {
                    mv.col -= mv.col.signum();
                }
            }
            mv.clamped(row, col, size, f, (160 - 4) << 3)
        })
    }
}

#[derive(Default)]
struct List {
    items: [Mv; 2],
    count: usize,
}

impl List {
    fn add(&mut self, mv: Mv) -> bool {
        if self.count == 0 {
            self.items[0] = mv;
            self.count = 1;
        } else if mv != self.items[0] {
            self.items[1] = mv;
            self.count = 2;
        }
        self.count == 2
    }
}

pub fn candidates(f: &Frame, row: usize, col: usize, size: usize, reference: i8, block: Option<usize>) -> Candidates {
    let inside = |offset: [i8; 2]| {
        let r = row as i32 + i32::from(offset[0]);
        let c = col as i32 + i32::from(offset[1]);
        (r >= 0 && r < f.mi_rows as i32 && c >= f.tile_start as i32 && c < f.tile_end as i32)
            .then(|| &f.info[r as usize * f.mi_cols + c as usize])
    };
    let offsets = &MV_REF_BLOCKS[size];
    let counter: usize =
        offsets[..2].iter().filter_map(|&o| inside(o)).map(|i| usize::from(MODE_2_COUNTER[usize::from(i.mode)])).sum();
    let mut list = List::default();
    fill(f, row * f.mi_cols + col, offsets, &inside, reference, block, &mut list);
    Candidates {
        list: list.items.map(|mv| mv.clamped(row, col, size, f, 16 << 3)),
        context: usize::from(COUNTER_TO_CONTEXT[counter]),
    }
}

fn fill<'a>(
    f: &'a Frame,
    position: usize,
    offsets: &[[i8; 2]; 8],
    inside: &impl Fn([i8; 2]) -> Option<&'a Info>,
    reference: i8,
    block: Option<usize>,
    list: &mut List,
) -> Option<()> {
    let done = |full: bool| (!full).then_some(());
    let mut any = false;
    for (n, &offset) in offsets.iter().enumerate() {
        let Some(info) = inside(offset) else { continue };
        any = true;
        for which in 0..2 {
            if info.reference[which] != reference {
                continue;
            }
            let mv = match block {
                Some(block) if n < 2 && info.size < 3 => {
                    let above = usize::from(offset[1] == 0);
                    info.mv[[[1, 2], [1, 3], [3, 2], [3, 3]][block][above]][which]
                }
                _ => info.mv[3][which],
            };
            done(list.add(mv))?;
            break;
        }
    }
    let old = f.old_motion.map(|m| m[position]);
    if let Some(old) = old
        && let Some(which) = (0..2).find(|&i| old.reference[i] == reference)
    {
        done(list.add(old.mv[which]))?;
    }
    let bias = &f.h.ref_frame_sign_bias;
    let turned = |other: i8, mv: Mv| if bias[other as usize] == bias[reference as usize] { mv } else { mv.negated() };
    if any {
        for &offset in offsets {
            let Some(info) = inside(offset) else { continue };
            if !info.inter() {
                continue;
            }
            let mv = info.mv[3];
            if info.reference[0] != reference {
                done(list.add(turned(info.reference[0], mv[0])))?;
            }
            if info.compound() && info.reference[1] != reference && mv[1] != mv[0] {
                done(list.add(turned(info.reference[1], mv[1])))?;
            }
        }
    }
    if let Some(old) = old {
        if old.reference[0] != reference && old.reference[0] > INTRA {
            done(list.add(turned(old.reference[0], old.mv[0])))?;
        }
        if old.reference[0] > INTRA
            && old.reference[1] > INTRA
            && old.reference[1] != reference
            && old.mv[1] != old.mv[0]
        {
            done(list.add(turned(old.reference[1], old.mv[1])))?;
        }
    }
    Some(())
}
