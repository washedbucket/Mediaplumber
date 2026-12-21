//! Constant tables of the H.265 decoder: CABAC context initialisation values (Table 9-5 to 9-37, in the order of
//! the context index constants below), scans, transform matrices, default scaling lists and filter tables.

/// Context indices; each syntax element owns a run of contexts.
pub(super) const SAO_MERGE: usize = 0;
pub(super) const SAO_TYPE: usize = 1;
pub(super) const SPLIT_CU: usize = 2;
pub(super) const BYPASS: usize = 5;
pub(super) const CU_SKIP: usize = 6;
pub(super) const QP_DELTA: usize = 9;
pub(super) const PRED_MODE: usize = 12;
pub(super) const PART_MODE: usize = 13;
pub(super) const PREV_INTRA: usize = 17;
pub(super) const CHROMA_MODE: usize = 18;
pub(super) const MERGE_FLAG: usize = 20;
pub(super) const MERGE_IDX: usize = 21;
pub(super) const INTER_PRED: usize = 22;
pub(super) const REF_IDX: usize = 27;
pub(super) const MVD_GT0: usize = 31;
pub(super) const MVD_GT1: usize = 32;
pub(super) const MVP: usize = 35;
pub(super) const ROOT_CBF: usize = 36;
pub(super) const SPLIT_TU: usize = 37;
pub(super) const CBF_LUMA: usize = 40;
pub(super) const CBF_CHROMA: usize = 42;
pub(super) const TSKIP: usize = 47;
pub(super) const LAST_X: usize = 53;
pub(super) const LAST_Y: usize = 71;
pub(super) const CSBF: usize = 89;
pub(super) const SIG: usize = 93;
pub(super) const GT1: usize = 137;
pub(super) const GT2: usize = 161;

pub(super) static INIT: [[u8; 179]; 3] = [
    [
        153, 200, 139, 141, 157, 154, 154, 154, 154, 154, 154, 154, 154, 184, 154, 154, 154, 184, 63, 139, 154, 154,
        154, 154, 154, 154, 154, 154, 154, 154, 154, 154, 154, 154, 154, 154, 154, 153, 138, 138, 111, 141, 94, 138,
        182, 154, 154, 139, 139, 139, 139, 139, 139, 110, 110, 124, 125, 140, 153, 125, 127, 140, 109, 111, 143, 127,
        111, 79, 108, 123, 63, 110, 110, 124, 125, 140, 153, 125, 127, 140, 109, 111, 143, 127, 111, 79, 108, 123, 63,
        91, 171, 134, 141, 111, 111, 125, 110, 110, 94, 124, 108, 124, 107, 125, 141, 179, 153, 125, 107, 125, 141,
        179, 153, 125, 107, 125, 141, 179, 153, 125, 140, 139, 182, 182, 152, 136, 152, 136, 153, 136, 139, 111, 136,
        139, 111, 141, 111, 140, 92, 137, 138, 140, 152, 138, 139, 153, 74, 149, 92, 139, 107, 122, 152, 140, 179, 166,
        182, 140, 227, 122, 197, 138, 153, 136, 167, 152, 152, 154, 154, 154, 154, 154, 154, 154, 154, 154, 154, 154,
        154,
    ],
    [
        153, 185, 107, 139, 126, 154, 197, 185, 201, 154, 154, 154, 149, 154, 139, 154, 154, 154, 152, 139, 110, 122,
        95, 79, 63, 31, 31, 153, 153, 153, 153, 140, 198, 140, 198, 168, 79, 124, 138, 94, 153, 111, 149, 107, 167,
        154, 154, 139, 139, 139, 139, 139, 139, 125, 110, 94, 110, 95, 79, 125, 111, 110, 78, 110, 111, 111, 95, 94,
        108, 123, 108, 125, 110, 94, 110, 95, 79, 125, 111, 110, 78, 110, 111, 111, 95, 94, 108, 123, 108, 121, 140,
        61, 154, 155, 154, 139, 153, 139, 123, 123, 63, 153, 166, 183, 140, 136, 153, 154, 166, 183, 140, 136, 153,
        154, 166, 183, 140, 136, 153, 154, 170, 153, 123, 123, 107, 121, 107, 121, 167, 151, 183, 140, 151, 183, 140,
        140, 140, 154, 196, 196, 167, 154, 152, 167, 182, 182, 134, 149, 136, 153, 121, 136, 137, 169, 194, 166, 167,
        154, 167, 137, 182, 107, 167, 91, 122, 107, 167, 154, 154, 154, 154, 154, 154, 154, 154, 154, 154, 154, 154,
    ],
    [
        153, 160, 107, 139, 126, 154, 197, 185, 201, 154, 154, 154, 134, 154, 139, 154, 154, 183, 152, 139, 154, 137,
        95, 79, 63, 31, 31, 153, 153, 153, 153, 169, 198, 169, 198, 168, 79, 224, 167, 122, 153, 111, 149, 92, 167,
        154, 154, 139, 139, 139, 139, 139, 139, 125, 110, 124, 110, 95, 94, 125, 111, 111, 79, 125, 126, 111, 111, 79,
        108, 123, 93, 125, 110, 124, 110, 95, 94, 125, 111, 111, 79, 125, 126, 111, 111, 79, 108, 123, 93, 121, 140,
        61, 154, 170, 154, 139, 153, 139, 123, 123, 63, 124, 166, 183, 140, 136, 153, 154, 166, 183, 140, 136, 153,
        154, 166, 183, 140, 136, 153, 154, 170, 153, 138, 138, 122, 121, 122, 121, 167, 151, 183, 140, 151, 183, 140,
        140, 140, 154, 196, 167, 167, 154, 152, 167, 182, 182, 134, 149, 136, 153, 121, 136, 122, 169, 208, 166, 167,
        154, 152, 167, 182, 107, 167, 91, 107, 107, 167, 154, 154, 154, 154, 154, 154, 154, 154, 154, 154, 154, 154,
    ],
];

/// Up-right diagonal scan of a 4x4 block (6.5.3): (x, y) per scan position.
pub const DIAG4: [(u8, u8); 16] = diag::<16>(4);
/// Up-right diagonal scan of the 2x2, 4x4 and 8x8 sub-block grids.
pub(super) const DIAG2: [(u8, u8); 4] = diag::<4>(2);
pub const DIAG8: [(u8, u8); 64] = diag::<64>(8);

const fn diag<const N: usize>(size: u8) -> [(u8, u8); N] {
    let mut out = [(0u8, 0u8); N];
    let (mut i, mut x, mut y) = (0usize, 0i32, 0i32);
    let s = size as i32;
    while i < N {
        while y >= 0 {
            if x < s && y < s {
                out[i] = (x as u8, y as u8);
                i += 1;
            }
            y -= 1;
            x += 1;
        }
        y = x;
        x = 0;
    }
    out
}

/// Significance context index of each position of a 4x4 transform block (9.3.4.2.5).
pub(super) const CTX_IDX_MAP: [u8; 16] = [0, 1, 4, 5, 2, 3, 4, 5, 6, 6, 8, 8, 7, 7, 8, 8];

/// 4x4 DST (8.6.4.2), rows are basis functions.
pub(super) const DST: [[i32; 4]; 4] = [[29, 55, 74, 84], [74, 74, 0, -74], [84, -29, -74, 55], [55, -84, 74, -29]];

/// 32x32 DCT matrix transMatrix (8.6.4.2); the NxN matrices are its rows 0, 32/N, 2*32/N, ... cut to N columns.
pub(super) static DCT: [[i8; 32]; 32] = dct();

const fn dct() -> [[i8; 32]; 32] {
    /// Cosine magnitudes: C[m] ~ 64 * sqrt(2) * cos(m * pi / 64), with C[0] = C[16]... as fixed by the standard.
    const C: [i32; 33] = [
        64, 90, 90, 90, 89, 88, 87, 85, 83, 82, 80, 78, 75, 73, 70, 67, 64, 61, 57, 54, 50, 46, 43, 38, 36, 31, 25, 22,
        18, 13, 9, 4, 0,
    ];
    let mut out = [[0i8; 32]; 32];
    let mut k = 0;
    while k < 32 {
        let mut n = 0;
        while n < 32 {
            // Angle (2n+1)k * pi / 64 folded into the first quadrant with the cosine's sign.
            let m = ((2 * n + 1) * k) % 128;
            let (idx, neg) = if m <= 32 {
                (m, false)
            } else if m <= 64 {
                (64 - m, true)
            } else if m <= 96 {
                (m - 64, true)
            } else {
                (128 - m, false)
            };
            let v = if k == 0 { 64 } else { C[idx] };
            out[k][n] = if neg { -v } else { v } as i8;
            n += 1;
        }
        k += 1;
    }
    out
}

/// Default 8x8 (and larger) scaling lists in up-right diagonal order (Table 7-6): intra, inter.
pub(super) const DEFAULT_8X8: [[u8; 64]; 2] = [
    [
        16, 16, 16, 16, 16, 16, 16, 16, 16, 16, 17, 16, 17, 16, 17, 18, 17, 18, 18, 17, 18, 21, 19, 20, 21, 20, 19, 21,
        24, 22, 22, 24, 24, 22, 22, 24, 25, 25, 27, 30, 27, 25, 25, 29, 31, 35, 35, 31, 29, 36, 41, 44, 41, 36, 47, 54,
        54, 47, 65, 70, 65, 88, 88, 115,
    ],
    [
        16, 16, 16, 16, 16, 16, 16, 16, 16, 16, 17, 17, 17, 17, 17, 18, 18, 18, 18, 18, 18, 20, 20, 20, 20, 20, 20, 20,
        24, 24, 24, 24, 24, 24, 24, 24, 25, 25, 25, 25, 25, 25, 25, 28, 28, 28, 28, 28, 28, 33, 33, 33, 33, 33, 41, 41,
        41, 41, 54, 54, 54, 71, 71, 91,
    ],
];

pub(super) const LEVEL_SCALE: [i32; 6] = [40, 45, 51, 57, 64, 72];

/// intraPredAngle of modes 2..=34 (Table 8-5), indexed by mode - 2.
pub(super) const INTRA_ANGLE: [i32; 33] = [
    32, 26, 21, 17, 13, 9, 5, 2, 0, -2, -5, -9, -13, -17, -21, -26, -32, -26, -21, -17, -13, -9, -5, -2, 0, 2, 5, 9,
    13, 17, 21, 26, 32,
];

/// invAngle of modes 11..=25 (Table 8-6), indexed by mode - 11.
pub(super) const INV_ANGLE: [i32; 15] =
    [-4096, -1638, -910, -630, -482, -390, -315, -256, -315, -390, -482, -630, -910, -1638, -4096];

/// Luma interpolation filters for quarter positions 1..3 (Table 8-12 of 8.5.3.3.3.1).
pub(super) const LUMA_FILTER: [[i32; 8]; 3] =
    [[-1, 4, -10, 58, 17, -5, 1, 0], [-1, 4, -11, 40, 40, -11, 4, -1], [0, 1, -5, 17, 58, -10, 4, -1]];

/// Chroma interpolation filters for eighth positions 1..7.
pub(super) const CHROMA_FILTER: [[i32; 4]; 7] = [
    [-2, 58, 10, -2],
    [-4, 54, 16, -2],
    [-6, 46, 28, -4],
    [-4, 36, 36, -4],
    [-4, 28, 46, -6],
    [-2, 16, 54, -4],
    [-2, 10, 58, -2],
];

/// QpC of 4:2:0 chroma for qPi (Table 8-10).
pub(super) fn chroma_qp(qpi: i32) -> i32 {
    const T: [i32; 13] = [29, 30, 31, 32, 33, 33, 34, 34, 35, 35, 36, 36, 37];
    match qpi {
        ..30 => qpi,
        30..=42 => T[(qpi - 30) as usize],
        _ => qpi - 6,
    }
}

/// β′ for Q = 0..=51 and tC′ for Q = 0..=53 (Table 8-12).
pub(super) const BETA: [u8; 52] = [
    0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 6, 7, 8, 9, 10, 11, 12, 13, 14, 15, 16, 17, 18, 20, 22, 24, 26, 28,
    30, 32, 34, 36, 38, 40, 42, 44, 46, 48, 50, 52, 54, 56, 58, 60, 62, 64,
];
pub(super) const TC: [u8; 54] = [
    0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 1, 1, 1, 1, 1, 1, 1, 1, 1, 2, 2, 2, 2, 3, 3, 3, 3, 4, 4, 4,
    5, 5, 6, 6, 7, 8, 9, 10, 11, 13, 14, 16, 18, 20, 22, 24,
];
