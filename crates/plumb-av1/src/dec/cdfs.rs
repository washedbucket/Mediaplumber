//! All the adaptive probabilities a tile decodes with, how a frame starts them and how they are saved for the frames
//! that refer to it.

use super::cdf_defaults::{MODES, MV_COMPONENT, MV_JOINT, ModeCdfs, MvComponentCdfs};
use crate::cdf::CoeffCdfs;

#[derive(Clone)]
pub struct MvCdfs {
    pub joint: [u16; 4],
    pub comp: [MvComponentCdfs; 2],
}

#[derive(Clone)]
pub struct Cdfs {
    pub m: ModeCdfs,
    /// Motion vectors of inter blocks, and of intra block copy.
    pub mv: [MvCdfs; 2],
    pub coeff: CoeffCdfs,
}

impl Cdfs {
    pub fn new(base_q_idx: u8) -> Cdfs {
        let mv = MvCdfs { joint: MV_JOINT, comp: [MV_COMPONENT.clone(), MV_COMPONENT.clone()] };
        Cdfs { m: MODES.clone(), mv: [mv.clone(), mv], coeff: CoeffCdfs::new(base_q_idx) }
    }

    /// Zeroes every adaptation count, as saved probabilities have them.
    pub fn reset_counts(&mut self) {
        let m = &mut self.m;
        macro_rules! reset {
            ($($t:expr),* $(,)?) => { $( $t.reset(); )* };
        }
        reset!(
            m.cfl_alpha,
            m.txtp_inter1,
            m.txtp_inter2,
            m.txtp_intra1,
            m.txtp_intra2,
            m.cfl_sign,
            m.angle_delta,
            m.filter_intra_mode,
            m.segment_id,
            m.delta_q,
            m.delta_lf,
            m.restore_switchable,
            m.use_wiener,
            m.use_sgrproj,
            m.txtp_inter3,
            m.use_filter_intra,
            m.txfm_split,
            m.skip,
            m.palette_y,
            m.palette_uv,
            m.intrabc,
            m.y_mode,
            m.wedge_index,
            m.compound_mode,
            m.interp_filter,
            m.motion_mode,
            m.interintra_mode,
            m.interintra,
            m.interintra_wedge,
            m.new_mv,
            m.global_mv,
            m.ref_mv,
            m.drl,
            m.is_inter,
            m.comp_mode,
            m.comp_ref_type,
            m.compound_idx,
            m.comp_group,
            m.compound_type,
            m.single_ref,
            m.comp_ref,
            m.comp_bwd_ref,
            m.uni_comp_ref,
            m.skip_mode,
            m.seg_pred,
            m.use_obmc,
            m.kf_y_mode,
        );
        // Tables whose entries have fewer symbols than their storage keep the count right after the last symbol.
        for (cfl, by_mode) in m.uv_mode.iter_mut().enumerate() {
            by_mode.iter_mut().for_each(|c| c[12 + cfl] = 0);
        }
        for (level, by_ctx) in m.partition.iter_mut().enumerate() {
            let symbols = [8, 10, 10, 10, 4][level];
            by_ctx.iter_mut().for_each(|c| c[symbols - 1] = 0);
        }
        for by_size in m.palette_size.iter_mut() {
            by_size.reset();
        }
        for plane in m.color_map.iter_mut() {
            for (n, by_ctx) in plane.iter_mut().enumerate() {
                by_ctx.iter_mut().for_each(|c| c[n + 1] = 0);
            }
        }
        for (category, by_ctx) in m.tx_depth.iter_mut().enumerate() {
            by_ctx.iter_mut().for_each(|c| c[if category == 0 { 1 } else { 2 }] = 0);
        }
        for mv in &mut self.mv {
            mv.joint.reset();
            for c in &mut mv.comp {
                reset!(
                    c.mv_classes,
                    c.mv_class0_fr,
                    c.mv_fr,
                    c.mv_class0_hp,
                    c.mv_hp,
                    c.mv_class0,
                    c.mv_bit,
                    c.mv_sign,
                );
            }
        }
        let c = &mut self.coeff;
        reset!(
            c.txb_skip,
            c.eob16,
            c.eob32,
            c.eob64,
            c.eob128,
            c.eob256,
            c.eob512,
            c.eob1024,
            c.eob_extra,
            c.base_eob,
            c.base,
            c.br,
            c.dc_sign,
        );
    }
}

trait Reset {
    fn reset(&mut self);
}

impl<const N: usize> Reset for [u16; N] {
    fn reset(&mut self) {
        self[N - 1] = 0;
    }
}

impl<T: Reset, const N: usize> Reset for [T; N] {
    fn reset(&mut self) {
        self.iter_mut().for_each(Reset::reset);
    }
}
