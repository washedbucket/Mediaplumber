//! The adaptive probability tables of one tile, copied from the specification defaults in `tables.rs`. Coefficient
//! tables depend on the quantiser index range.

use crate::inter::VectorCdfs;
use crate::tables as t;

#[derive(Clone)]
pub struct CoeffCdfs {
    pub txb_skip: [[[u16; 2]; 13]; 5],
    pub eob16: [[[u16; 5]; 2]; 2],
    pub eob32: [[[u16; 6]; 2]; 2],
    pub eob64: [[[u16; 7]; 2]; 2],
    pub eob128: [[[u16; 8]; 2]; 2],
    pub eob256: [[[u16; 9]; 2]; 2],
    pub eob512: [[[u16; 10]; 2]; 2],
    pub eob1024: [[[u16; 11]; 2]; 2],
    pub eob_extra: [[[[u16; 2]; 9]; 2]; 5],
    pub base_eob: [[[[u16; 3]; 4]; 2]; 5],
    pub base: [[[[u16; 4]; 42]; 2]; 5],
    pub br: [[[[u16; 4]; 21]; 2]; 5],
    pub dc_sign: [[[u16; 2]; 3]; 2],
}

impl CoeffCdfs {
    pub fn new(qindex: u8) -> Self {
        let q = match qindex {
            0..=20 => 0,
            21..=60 => 1,
            61..=120 => 2,
            _ => 3,
        };
        Self {
            txb_skip: t::TXB_SKIP[q],
            eob16: t::EOB16[q],
            eob32: t::EOB32[q],
            eob64: t::EOB64[q],
            eob128: t::EOB128[q],
            eob256: t::EOB256[q],
            eob512: t::EOB512[q],
            eob1024: t::EOB1024[q],
            eob_extra: t::EOB_EXTRA[q],
            base_eob: t::COEFF_BASE_EOB[q],
            base: t::COEFF_BASE[q],
            br: t::COEFF_LPS[q],
            dc_sign: t::DC_SIGN[q],
        }
    }
}

#[derive(Clone)]
pub struct ModeCdfs {
    pub kf_y_mode: [[[u16; 13]; 5]; 5],
    pub angle_delta: [[u16; 7]; 8],
    pub uv_mode: [[u16; 13]; 13],
    pub uv_mode_cfl: [[u16; 14]; 13],
    pub partition8: [[u16; 4]; 4],
    pub partition: [[u16; 10]; 12],
    pub skip: [[u16; 2]; 3],
    pub intra_tx2: [[[u16; 5]; 13]; 4],
    pub inter_tx3: [[u16; 2]; 4],
    pub intra_inter: [[u16; 2]; 4],
    pub single_ref: [[[u16; 2]; 6]; 3],
    pub new_vector: [[u16; 2]; 6],
    pub zero_vector: [[u16; 2]; 2],
    pub drl: [[u16; 2]; 3],
    pub vectors: VectorCdfs,
}

impl ModeCdfs {
    pub fn new() -> Self {
        Self {
            kf_y_mode: t::KF_Y_MODE,
            angle_delta: t::ANGLE_DELTA,
            uv_mode: t::UV_MODE,
            uv_mode_cfl: t::UV_MODE_CFL,
            partition8: t::PARTITION_W8,
            partition: t::PARTITION,
            skip: t::SKIP,
            intra_tx2: t::INTRA_TX_2,
            inter_tx3: t::INTER_TX_3,
            intra_inter: t::INTRA_INTER,
            single_ref: t::SINGLE_REF,
            new_vector: [24035, 16630, 15339, 8386, 12222, 4676].map(|p| [32768 - p, 0]),
            zero_vector: t::ZEROMV,
            drl: t::DRL,
            vectors: VectorCdfs::new(),
        }
    }
}
