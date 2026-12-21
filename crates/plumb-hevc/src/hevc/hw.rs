//! What a hardware H.265 decoder needs of the headers: the pictures held for reference, each slice segment's header
//! and its reference picture lists. Pictures are named by an `id`, to which the caller attaches the surface it decodes
//! them into. A decoder is used either for this or for `decode_nal`, not both.
//!
//! Current limit: a P or B slice whose reference pictures the stream does not hold is an error (the software decoder
//! replaces them with grey ones).

use std::rc::Rc;

use super::{Decoder, Place, Pps, Result, SliceHeader, Sps, bad, is_idr, is_irap};
use crate::h264dec::Rbsp;

/// What a held picture is to the picture being decoded.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Role {
    /// RefPicSetStCurrBefore.
    Before,
    /// RefPicSetStCurrAfter.
    After,
    /// RefPicSetLtCurr.
    Long,
    /// Kept for later pictures only.
    Unused,
}

/// A picture of the decoded picture buffer.
#[derive(Clone, Copy, Debug)]
pub struct Held {
    pub id: u32,
    pub poc: i32,
    pub long: bool,
    pub role: Role,
}

/// A picture that begins.
pub struct Start {
    pub place: Place,
    /// Names the picture, from now on as a reference too.
    pub id: u32,
    /// Pictures no longer held: their surfaces are free.
    pub freed: Vec<u32>,
    /// The pictures held for this one, which are all it may refer to.
    pub held: Vec<Held>,
    pub sps: Rc<Sps>,
    pub pps: Rc<Pps>,
}

/// One slice segment.
pub struct Described {
    /// The header, with what a dependent slice segment inherits filled in.
    pub header: SliceHeader,
    /// RefPicList0 and 1 as picture ids.
    pub lists: [Vec<u32>; 2],
    /// Set on the first slice segment of a picture.
    pub start: Option<Start>,
}

#[derive(Default)]
pub(super) struct State {
    dpb: Vec<Held>,
    /// The current picture's references in the order lists take them: before, after, long-term.
    sets: [Vec<u32>; 3],
    missing: bool,
    lists: [Vec<u32>; 2],
}

/// How many emulation prevention bytes the first `offset` bytes of `nal`, as parsed without them, held.
pub fn emulation_bytes(nal: &[u8], offset: usize) -> usize {
    let (mut zeros, mut kept, mut count) = (0, 0, 0);
    for &b in nal {
        if kept >= offset {
            break;
        }
        if zeros >= 2 && b == 3 {
            zeros = 0;
            count += 1;
            continue;
        }
        zeros = if b == 0 { zeros + 1 } else { 0 };
        kept += 1;
    }
    count
}

impl Decoder {
    /// Reads one NAL unit (without start code). Parameter sets are kept; a slice segment is described.
    pub fn describe(&mut self, nal: &[u8]) -> Result<Option<Described>> {
        if nal.len() < 3 {
            return Ok(None);
        }
        let t = (nal[0] >> 1) & 63;
        let layer = ((nal[0] & 1) << 5) | (nal[1] >> 3);
        let tid = (nal[1] & 7) as i32 - 1;
        if layer != 0 || tid < 0 {
            return Ok(None);
        }
        if !matches!(t, 0..=9 | 16..=21) {
            self.decode_nal(nal)?;
            return Ok(None);
        }
        let mut r = Rbsp::new(&nal[2..]);
        let first = r.flag()?;
        if first {
            self.skipping = false;
        } else if self.skipping || !self.started {
            return Ok(None);
        }
        let sh = match self.header(&mut r, t, first) {
            Ok(sh) => sh,
            Err(e) => {
                if first {
                    self.skipping = true;
                }
                return Err(e);
            }
        };
        let pps = self.pps[sh.pps_id].clone().ok_or_else(|| bad("missing PPS"))?;
        let sps = self.sps[pps.sps_id].clone().ok_or_else(|| bad("missing SPS"))?;
        let mut start = None;
        if first {
            // Decoding begins at a random access point; its leading pictures that need earlier ones are skipped.
            if (!self.started && !is_irap(t)) || self.begin(t) {
                self.skipping = true;
                return Ok(None);
            }
            start = Some(self.hw_start(&sh, &sps, &pps, t, tid)?);
            self.new_sequence = false;
        }
        if !sh.dependent {
            self.hw_lists(&sh)?;
            self.last = Some(sh.clone());
        }
        let base = self.last.as_ref().ok_or_else(|| bad("dependent slice without a slice"))?;
        if sh.dependent && base.pps_id != sh.pps_id {
            return Err(bad("dependent slice PPS"));
        }
        let mut header = base.clone();
        header.address = sh.address;
        header.dependent = sh.dependent;
        header.first = sh.first;
        header.data_offset = sh.data_offset;
        header.entry_points = sh.entry_points;
        Ok(Some(Described { header, lists: self.hw.lists.clone(), start }))
    }

    /// POC (8.3.1) and the reference picture set (8.3.2) of a picture that begins.
    fn hw_start(&mut self, sh: &SliceHeader, sps: &Rc<Sps>, pps: &Rc<Pps>, t: u8, tid: i32) -> Result<Start> {
        let poc = self.count(sh, sps, t, tid);
        let max_lsb = 1i32 << sps.log2_max_lsb;
        let dpb = std::mem::take(&mut self.hw.dpb);
        let mut roles = vec![None::<(bool, Role)>; dpb.len()];
        let mut sets: [Vec<u32>; 3] = Default::default();
        let mut missing = false;
        if !is_idr(t) {
            for (set, entries) in [(0, &sh.rps.s0), (1, &sh.rps.s1)] {
                for &(delta, used) in entries {
                    match dpb.iter().position(|p| !p.long && p.poc == poc + delta) {
                        Some(i) => {
                            let role = match (used, set) {
                                (false, _) => Role::Unused,
                                (true, 0) => Role::Before,
                                (true, _) => Role::After,
                            };
                            roles[i] = Some((false, role));
                            if used {
                                sets[set].push(dpb[i].id);
                            }
                        }
                        None => missing |= used,
                    }
                }
            }
            for &(value, present, used) in &sh.lt {
                let (target, full) = if present { (value + poc, true) } else { (value, false) };
                match dpb.iter().position(|p| if full { p.poc == target } else { p.poc & (max_lsb - 1) == target }) {
                    Some(i) => {
                        roles[i] = Some((true, if used { Role::Long } else { Role::Unused }));
                        if used {
                            sets[2].push(dpb[i].id);
                        }
                    }
                    None => missing |= used,
                }
            }
        }
        let (mut freed, mut held) = (Vec::new(), Vec::new());
        for (picture, role) in dpb.into_iter().zip(roles) {
            match role {
                Some((long, role)) => {
                    let picture = Held { long: picture.long | long, role, ..picture };
                    held.push(picture);
                    self.hw.dpb.push(Held { role: Role::Unused, ..picture });
                }
                None => freed.push(picture.id),
            }
        }
        let id = self.next_id;
        self.next_id += 1;
        self.hw.dpb.push(Held { id, poc, long: false, role: Role::Unused });
        self.hw.sets = sets;
        self.hw.missing = missing;
        self.started = true;
        let place = Place { sequence: self.sequence, poc, output: sh.output, reorder: sps.reorder, skip: false };
        Ok(Start { place, id, freed, held, sps: sps.clone(), pps: pps.clone() })
    }

    /// RefPicList0/1 of a slice (8.3.4), as picture ids.
    fn hw_lists(&mut self, sh: &SliceHeader) -> Result<()> {
        self.hw.lists = [Vec::new(), Vec::new()];
        if sh.slice_type == 2 {
            return Ok(());
        }
        if self.hw.missing {
            return Err(bad("missing reference picture"));
        }
        let [before, after, long] = &self.hw.sets;
        for list in 0..(2 - sh.slice_type as usize) {
            let order: Vec<u32> = if list == 0 {
                before.iter().chain(after).chain(long).copied().collect()
            } else {
                after.iter().chain(before).chain(long).copied().collect()
            };
            let n = sh.num_ref[list].max(order.len());
            let temp: Vec<u32> = order.iter().cycle().take(n).copied().collect();
            self.hw.lists[list] = (0..sh.num_ref[list])
                .map(|i| temp[sh.list_entry[list].as_ref().map_or(i, |e| e[i] as usize)])
                .collect();
        }
        Ok(())
    }
}
