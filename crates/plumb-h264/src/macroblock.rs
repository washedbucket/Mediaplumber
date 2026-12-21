//! H.264 macroblocks: types, prediction modes, motion vectors, residuals and the neighbour counts CAVLC needs.

use crate::bitstream::BitStreamReader;
use crate::core::Result;

/// Macroblock types for H.264
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MbType {
    Skip = 0,
    P16x16 = 1,
    P16x8 = 2,
    P8x16 = 3,
    P8x8 = 4,
    I16x16 = 5,
    I4x4 = 6,
    I8x8 = 7,
}

/// Sub-macroblock prediction modes
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SubMbType {
    P8x8 = 0,
    P8x4 = 1,
    P4x8 = 2,
    P4x4 = 3,
}

/// Intra prediction modes for 4x4 blocks
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Intra4x4PredMode {
    Vertical = 0,
    Horizontal = 1,
    DC = 2,
    DiagonalDownLeft = 3,
    DiagonalDownRight = 4,
    VerticalRight = 5,
    HorizontalDown = 6,
    VerticalLeft = 7,
    HorizontalUp = 8,
}

/// Intra prediction modes for 8x8 blocks
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Intra8x8PredMode {
    Vertical = 0,
    Horizontal = 1,
    DC = 2,
    DiagonalDownLeft = 3,
    DiagonalDownRight = 4,
    VerticalRight = 5,
    HorizontalDown = 6,
    VerticalLeft = 7,
    HorizontalUp = 8,
}

/// Intra prediction modes for 16x16 blocks
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Intra16x16PredMode {
    Vertical = 0,
    Horizontal = 1,
    DC = 2,
    Plane = 3,
}

/// Macroblock structure
#[derive(Debug, Clone)]
pub struct Macroblock {
    pub mb_type: MbType,
    pub mb_pred: MbPrediction,
    /// Coded block pattern
    pub cbp: u32,
    pub mb_qp_delta: i32,
    pub residual: Option<ResidualData>,
}

#[derive(Debug, Clone)]
pub enum MbPrediction {
    None,
    Intra4x4 { pred_modes: [[Intra4x4PredMode; 4]; 4] },
    Intra8x8 { pred_modes: [[Intra8x8PredMode; 2]; 2] },
    Intra16x16 { pred_mode: Intra16x16PredMode, cbp_chroma: u32 },
    Pred16x16 { ref_idx_l0: u8, motion_vector_l0: MotionVector },
    Pred16x8 { ref_idx_l0: [u8; 2], motion_vector_l0: [MotionVector; 2] },
    Pred8x16 { ref_idx_l0: [u8; 2], motion_vector_l0: [MotionVector; 2] },
    Pred8x8 { sub_mb_types: [[SubMbType; 2]; 2], ref_idx_l0: [[u8; 2]; 2], motion_vector_l0: [[MotionVector; 2]; 2] },
}

#[derive(Debug, Clone, Copy)]
pub struct MotionVector {
    pub x: i16,
    pub y: i16,
}

#[derive(Debug, Clone)]
pub struct ResidualData {
    pub luma_residual: Vec<i16>,
    pub chroma_residual: [Vec<i16>; 2],
}

impl Default for Macroblock {
    fn default() -> Self {
        Self::new()
    }
}

impl Macroblock {
    pub fn new() -> Self {
        Self { mb_type: MbType::Skip, mb_pred: MbPrediction::None, cbp: 0, mb_qp_delta: 0, residual: None }
    }

    pub fn parse_skip(&self, _data: &[u8]) -> Result<Self> {
        // Skip macroblock parsing
        Ok(Self { mb_type: MbType::Skip, mb_pred: MbPrediction::None, cbp: 0, mb_qp_delta: 0, residual: None })
    }

    pub fn parse_intra4x4(&self, reader: &mut BitStreamReader<&[u8]>) -> Result<Self> {
        let mut pred_modes = [[Intra4x4PredMode::DC; 4]; 4];

        for y in 0..4 {
            for x in 0..4 {
                let prev_mode = if x > 0 {
                    pred_modes[y][x - 1]
                } else if y > 0 {
                    pred_modes[y - 1][x]
                } else {
                    Intra4x4PredMode::DC
                };

                let mode = self.parse_intra_pred_mode(reader, prev_mode)?;
                pred_modes[y][x] = mode;
            }
        }

        Ok(Self {
            mb_type: MbType::I4x4,
            mb_pred: MbPrediction::Intra4x4 { pred_modes },
            cbp: 0,
            mb_qp_delta: 0,
            residual: None,
        })
    }

    pub fn parse_intra16x16(&self, reader: &mut BitStreamReader<&[u8]>) -> Result<Self> {
        let pred_mode_code = reader.read_bits(4)? as u8;
        let pred_mode = match pred_mode_code {
            0 => Intra16x16PredMode::Vertical,
            1 => Intra16x16PredMode::Horizontal,
            2 => Intra16x16PredMode::DC,
            3 => Intra16x16PredMode::Plane,
            _ => return Err(crate::core::MediaError::Codec("Invalid intra 16x16 prediction mode".to_string())),
        };

        let cbp_chroma = reader.read_bits(2)? as u32;

        Ok(Self {
            mb_type: MbType::I16x16,
            mb_pred: MbPrediction::Intra16x16 { pred_mode, cbp_chroma },
            cbp: 0,
            mb_qp_delta: 0,
            residual: None,
        })
    }

    fn parse_intra_pred_mode(
        &self,
        reader: &mut BitStreamReader<&[u8]>,
        prev_mode: Intra4x4PredMode,
    ) -> Result<Intra4x4PredMode> {
        let mode = if reader.read_bit()? {
            reader.read_bits(3)? as u8
        } else {
            // DC mode when most probable
            8
        };

        let mode = if mode == 8 {
            prev_mode
        } else {
            match mode {
                0 => Intra4x4PredMode::Vertical,
                1 => Intra4x4PredMode::Horizontal,
                2 => Intra4x4PredMode::DC,
                3 => Intra4x4PredMode::DiagonalDownLeft,
                4 => Intra4x4PredMode::DiagonalDownRight,
                5 => Intra4x4PredMode::VerticalRight,
                6 => Intra4x4PredMode::HorizontalDown,
                7 => Intra4x4PredMode::VerticalLeft,
                _ => Intra4x4PredMode::HorizontalUp,
            }
        };

        Ok(mode)
    }
}

/// Intra prediction functions
pub fn intra_4x4_predict_vertical(top_row: &[i16; 4]) -> [i16; 16] {
    let mut result = [0i16; 16];
    for y in 0..4 {
        for x in 0..4 {
            result[y * 4 + x] = top_row[x];
        }
    }
    result
}

pub fn intra_4x4_predict_horizontal(left_col: &[i16; 4]) -> [i16; 16] {
    let mut result = [0i16; 16];
    for y in 0..4 {
        for x in 0..4 {
            result[y * 4 + x] = left_col[y];
        }
    }
    result
}

pub fn intra_4x4_predict_dc(top_row: &[i16; 4], left_col: &[i16; 4]) -> [i16; 16] {
    let sum: i16 = top_row.iter().chain(left_col.iter()).sum();
    let dc = (sum + 4) / 8;
    [dc; 16]
}

pub fn intra_16x16_predict_vertical(top_row: &[i16; 16]) -> [i16; 256] {
    let mut result = [0i16; 256];
    for y in 0..16 {
        for x in 0..16 {
            result[y * 16 + x] = top_row[x];
        }
    }
    result
}

pub fn intra_16x16_predict_horizontal(left_col: &[i16; 16]) -> [i16; 256] {
    let mut result = [0i16; 256];
    for y in 0..16 {
        for x in 0..16 {
            result[y * 16 + x] = left_col[y];
        }
    }
    result
}

pub fn intra_16x16_predict_dc(top_row: &[i16; 16], left_col: &[i16; 16]) -> [i16; 256] {
    let sum: i16 = top_row.iter().chain(left_col.iter()).sum();
    let dc = (sum + 16) / 32;
    [dc; 256]
}

pub fn intra_16x16_predict_plane(top_row: &[i16; 16], left_col: &[i16; 16]) -> [i16; 256] {
    let mut result = [0i16; 256];

    let h = (16 * (top_row[15] - top_row[0])
        + (top_row[14] - top_row[1])
        + (top_row[13] - top_row[2])
        + (top_row[12] - top_row[3])
        + (top_row[11] - top_row[4])
        + (top_row[10] - top_row[5])
        + (top_row[9] - top_row[6])
        + (top_row[8] - top_row[7])) as i32;

    let v = (16 * (left_col[15] - left_col[0])
        + (left_col[14] - left_col[1])
        + (left_col[13] - left_col[2])
        + (left_col[12] - left_col[3])
        + (left_col[11] - left_col[4])
        + (left_col[10] - left_col[5])
        + (left_col[9] - left_col[6])
        + (left_col[8] - left_col[7])) as i32;

    let a = 16 * (top_row[15] + left_col[15]) as i32;
    let b = (5 * h + 32) >> 6;
    let c = (5 * v + 32) >> 6;

    for y in 0..16 {
        for x in 0..16 {
            let pred = (a + b * (x as i32 - 7) + c * (y as i32 - 7) + 16) >> 5;
            result[y * 16 + x] = pred.clamp(0, 255) as i16;
        }
    }

    result
}

/// Motion vector prediction
pub fn predict_motion_vector(mvs: &[MotionVector], _ref_idx: u8) -> MotionVector {
    if mvs.is_empty() {
        return MotionVector { x: 0, y: 0 };
    }

    let filtered: Vec<&MotionVector> = mvs.iter().filter(|mv| is_valid_mv(mv)).collect();

    if filtered.is_empty() {
        return MotionVector { x: 0, y: 0 };
    }

    let sum_x: i16 = filtered.iter().map(|mv| mv.x).sum();
    let sum_y: i16 = filtered.iter().map(|mv| mv.y).sum();
    let count = filtered.len() as i16;

    MotionVector { x: sum_x / count, y: sum_y / count }
}

fn is_valid_mv(mv: &MotionVector) -> bool {
    mv.x.abs() < 2048 && mv.y.abs() < 2048
}

/// Neighbor TotalCoeff grid for CAVLC nC derivation (spec 9.2.1).
/// Shared by the encoder and the slice parser so both derive identical nC.
/// Units are 4x4 blocks; luma grids are (mb_w*4, mb_h*4), chroma (mb_w*2, mb_h*2).
#[derive(Debug, Clone)]
pub struct NcGrid {
    w: u32,
    h: u32,
    cells: Vec<Option<u8>>,
}

impl NcGrid {
    pub fn new(w_blocks: u32, h_blocks: u32) -> Self {
        Self { w: w_blocks, h: h_blocks, cells: vec![None; (w_blocks * h_blocks) as usize] }
    }

    pub fn set(&mut self, bx: u32, by: u32, total: u8) {
        if bx < self.w && by < self.h {
            self.cells[(by * self.w + bx) as usize] = Some(total);
        }
    }

    fn get(&self, bx: i32, by: i32) -> Option<u8> {
        if bx < 0 || by < 0 || bx >= self.w as i32 || by >= self.h as i32 {
            return None;
        }
        self.cells[(by as u32 * self.w + bx as u32) as usize]
    }

    /// nC from left (nA) and above (nB) neighbours; unavailable counts as
    /// absent (average of available, 0 when neither is available).
    pub fn nc(&self, bx: u32, by: u32) -> u8 {
        let a = self.get(bx as i32 - 1, by as i32);
        let b = self.get(bx as i32, by as i32 - 1);
        match (a, b) {
            (Some(x), Some(y)) => ((x as u16 + y as u16 + 1) >> 1) as u8,
            (Some(x), None) | (None, Some(x)) => x,
            (None, None) => 0,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn nc_grid_averaging() {
        let mut g = NcGrid::new(4, 4);
        assert_eq!(g.nc(0, 0), 0);
        g.set(0, 0, 4);
        // only left
        assert_eq!(g.nc(1, 0), 4);
        // only above
        assert_eq!(g.nc(0, 1), 4);
        g.set(1, 0, 2);
        g.set(0, 1, 6);
        assert_eq!(g.nc(1, 1), ((2 + 6 + 1) >> 1) as u8);
    }
}
