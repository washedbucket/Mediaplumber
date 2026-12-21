//! Motion compensation: reference frames, sub-pixel interpolation and block matching.

use crate::macroblock::MotionVector;

/// Motion compensation reference frame
#[derive(Debug, Clone)]
pub struct ReferenceFrame {
    pub width: u32,
    pub height: u32,
    pub luma: Vec<u8>,
    pub chroma_u: Vec<u8>,
    pub chroma_v: Vec<u8>,
    pub frame_num: u32,
    pub is_long_term: bool,
}

impl ReferenceFrame {
    pub fn new(width: u32, height: u32) -> Self {
        let luma_size = (width * height) as usize;
        let chroma_size = (width * height / 4) as usize;

        Self {
            width,
            height,
            luma: vec![0u8; luma_size],
            chroma_u: vec![0u8; chroma_size],
            chroma_v: vec![0u8; chroma_size],
            frame_num: 0,
            is_long_term: false,
        }
    }

    pub fn get_luma_pixel(&self, x: i32, y: i32) -> u8 {
        if x < 0 || y < 0 || x >= self.width as i32 || y >= self.height as i32 {
            // Edge extension
            return 128;
        }
        self.luma[y as usize * self.width as usize + x as usize]
    }

    pub fn get_chroma_pixel(&self, chroma: &[u8], x: i32, y: i32) -> u8 {
        let chroma_width = self.width / 2;
        let chroma_height = self.height / 2;

        if x < 0 || y < 0 || x >= chroma_width as i32 || y >= chroma_height as i32 {
            // Edge extension
            return 128;
        }
        chroma[y as usize * chroma_width as usize + x as usize]
    }
}

/// Motion compensation interpolation
pub fn interpolate_half_pel_luma(ref_frame: &ReferenceFrame, x: i32, y: i32, mv: MotionVector) -> u8 {
    let target_x = x + mv.x as i32;
    let target_y = y + mv.y as i32;

    // Sub-pixel interpolation
    let x_frac = mv.x & 1;
    let y_frac = mv.y & 1;

    let int_x = target_x >> 1;
    let int_y = target_y >> 1;

    let p00 = ref_frame.get_luma_pixel(int_x, int_y);
    let p01 = ref_frame.get_luma_pixel(int_x + 1, int_y);
    let p10 = ref_frame.get_luma_pixel(int_x, int_y + 1);
    let p11 = ref_frame.get_luma_pixel(int_x + 1, int_y + 1);

    if x_frac == 0 && y_frac == 0 {
        p00
    } else if x_frac == 1 && y_frac == 0 {
        ((p00 as u16 + p01 as u16 + 1) >> 1) as u8
    } else if x_frac == 0 && y_frac == 1 {
        ((p00 as u16 + p10 as u16 + 1) >> 1) as u8
    } else {
        ((p00 as u16 + p01 as u16 + p10 as u16 + p11 as u16 + 2) >> 2) as u8
    }
}

pub fn interpolate_quarter_pel_luma(ref_frame: &ReferenceFrame, x: i32, y: i32, mv: MotionVector) -> u8 {
    let target_x = x * 2 + mv.x as i32;
    let target_y = y * 2 + mv.y as i32;

    let x_frac = target_x & 3;
    let y_frac = target_y & 3;

    let int_x = target_x >> 2;
    let int_y = target_y >> 2;

    // Get 4x4 neighborhood
    let pixels = [
        ref_frame.get_luma_pixel(int_x, int_y),
        ref_frame.get_luma_pixel(int_x + 1, int_y),
        ref_frame.get_luma_pixel(int_x + 2, int_y),
        ref_frame.get_luma_pixel(int_x + 3, int_y),
        ref_frame.get_luma_pixel(int_x, int_y + 1),
        ref_frame.get_luma_pixel(int_x + 1, int_y + 1),
        ref_frame.get_luma_pixel(int_x + 2, int_y + 1),
        ref_frame.get_luma_pixel(int_x + 3, int_y + 1),
        ref_frame.get_luma_pixel(int_x, int_y + 2),
        ref_frame.get_luma_pixel(int_x + 1, int_y + 2),
        ref_frame.get_luma_pixel(int_x + 2, int_y + 2),
        ref_frame.get_luma_pixel(int_x + 3, int_y + 2),
        ref_frame.get_luma_pixel(int_x, int_y + 3),
        ref_frame.get_luma_pixel(int_x + 1, int_y + 3),
        ref_frame.get_luma_pixel(int_x + 2, int_y + 3),
        ref_frame.get_luma_pixel(int_x + 3, int_y + 3),
    ];

    // Bilinear interpolation for quarter-pel
    let x_ratio = x_frac as f32 / 4.0;
    let y_ratio = y_frac as f32 / 4.0;

    let top = (pixels[0] as f32 * (1.0 - x_ratio) + pixels[1] as f32 * x_ratio) as u8;
    let bottom = (pixels[4] as f32 * (1.0 - x_ratio) + pixels[5] as f32 * x_ratio) as u8;

    (top as f32 * (1.0 - y_ratio) + bottom as f32 * y_ratio) as u8
}

pub fn interpolate_half_pel_chroma(ref_frame: &ReferenceFrame, chroma: &[u8], x: i32, y: i32, mv: MotionVector) -> u8 {
    let target_x = x + (mv.x as i32 / 2);
    let target_y = y + (mv.y as i32 / 2);

    let x_frac = (mv.x >> 1) & 1;
    let y_frac = (mv.y >> 1) & 1;

    let int_x = target_x >> 1;
    let int_y = target_y >> 1;

    let p00 = ref_frame.get_chroma_pixel(chroma, int_x, int_y);
    let p01 = ref_frame.get_chroma_pixel(chroma, int_x + 1, int_y);
    let p10 = ref_frame.get_chroma_pixel(chroma, int_x, int_y + 1);
    let p11 = ref_frame.get_chroma_pixel(chroma, int_x + 1, int_y + 1);

    if x_frac == 0 && y_frac == 0 {
        p00
    } else if x_frac == 1 && y_frac == 0 {
        ((p00 as u16 + p01 as u16 + 1) >> 1) as u8
    } else if x_frac == 0 && y_frac == 1 {
        ((p00 as u16 + p10 as u16 + 1) >> 1) as u8
    } else {
        ((p00 as u16 + p01 as u16 + p10 as u16 + p11 as u16 + 2) >> 2) as u8
    }
}

/// Motion compensation for a block
pub fn motion_compensate_8x8(
    ref_frame: &ReferenceFrame,
    mb_x: u32,
    mb_y: u32,
    mv: MotionVector,
    quarter_pel: bool,
) -> [u8; 64] {
    let mut result = [0u8; 64];
    let base_x = (mb_x * 8) as i32;
    let base_y = (mb_y * 8) as i32;

    for y in 0..8 {
        for x in 0..8 {
            let pixel = if quarter_pel {
                interpolate_quarter_pel_luma(ref_frame, base_x + x as i32, base_y + y as i32, mv)
            } else {
                interpolate_half_pel_luma(ref_frame, base_x + x as i32, base_y + y as i32, mv)
            };
            result[y * 8 + x] = pixel;
        }
    }

    result
}

pub fn motion_compensate_16x16(
    ref_frame: &ReferenceFrame,
    mb_x: u32,
    mb_y: u32,
    mv: MotionVector,
    quarter_pel: bool,
) -> [u8; 256] {
    let mut result = [0u8; 256];
    let base_x = (mb_x * 16) as i32;
    let base_y = (mb_y * 16) as i32;

    for y in 0..16 {
        for x in 0..16 {
            let pixel = if quarter_pel {
                interpolate_quarter_pel_luma(ref_frame, base_x + x as i32, base_y + y as i32, mv)
            } else {
                interpolate_half_pel_luma(ref_frame, base_x + x as i32, base_y + y as i32, mv)
            };
            result[y * 16 + x] = pixel;
        }
    }

    result
}

/// Birectional motion compensation
pub fn bidirectional_motion_compensate_8x8(
    ref_frame_l0: &ReferenceFrame,
    ref_frame_l1: &ReferenceFrame,
    mb_x: u32,
    mb_y: u32,
    mv_l0: MotionVector,
    mv_l1: MotionVector,
    quarter_pel: bool,
) -> [u8; 64] {
    let pred_l0 = motion_compensate_8x8(ref_frame_l0, mb_x, mb_y, mv_l0, quarter_pel);
    let pred_l1 = motion_compensate_8x8(ref_frame_l1, mb_x, mb_y, mv_l1, quarter_pel);

    let mut result = [0u8; 64];
    for i in 0..64 {
        result[i] = ((pred_l0[i] as u16 + pred_l1[i] as u16 + 1) >> 1) as u8;
    }

    result
}

#[allow(clippy::too_many_arguments)]
/// Motion vector refinement.
/// `stride` is the luma stride (width) of `current_frame`; out-of-bounds
/// pixels are skipped (edge extension would bias SAD).
pub fn refine_motion_vector(
    current_frame: &[u8],
    stride: usize,
    frame_height: usize,
    ref_frame: &ReferenceFrame,
    mb_x: u32,
    mb_y: u32,
    initial_mv: MotionVector,
    search_range: i32,
) -> MotionVector {
    let mut best_mv = initial_mv;
    let mut best_sad = i32::MAX;

    let base_x = (mb_x * 16) as i32;
    let base_y = (mb_y * 16) as i32;

    for dy in -search_range..=search_range {
        for dx in -search_range..=search_range {
            let test_mv = MotionVector { x: (initial_mv.x as i32 + dx) as i16, y: (initial_mv.y as i32 + dy) as i16 };

            let sad = calculate_sad_16x16(current_frame, stride, frame_height, ref_frame, base_x, base_y, test_mv);

            if sad < best_sad {
                best_sad = sad;
                best_mv = test_mv;
            }
        }
    }

    best_mv
}

/// Backwards-compatible overload assuming a tightly packed 16-wide block.
/// Prefer [`calculate_sad_16x16`] with explicit stride for real frames.
pub fn refine_motion_vector_packed(
    current_block_16x16: &[u8],
    ref_frame: &ReferenceFrame,
    mb_x: u32,
    mb_y: u32,
    initial_mv: MotionVector,
    search_range: i32,
) -> MotionVector {
    refine_motion_vector(current_block_16x16, 16, 16, ref_frame, mb_x, mb_y, initial_mv, search_range)
}

/// Sum of Absolute Differences (SAD) calculation
pub fn calculate_sad_16x16(
    current_frame: &[u8],
    stride: usize,
    frame_height: usize,
    ref_frame: &ReferenceFrame,
    base_x: i32,
    base_y: i32,
    mv: MotionVector,
) -> i32 {
    let mut sad = 0i32;
    let mut valid = 0u32;

    for y in 0..16 {
        for x in 0..16 {
            let cx = base_x + x;
            let cy = base_y + y;
            if cx < 0 || cy < 0 {
                continue;
            }
            let idx = cy as usize * stride + cx as usize;
            if cy as usize >= frame_height || idx >= current_frame.len() {
                continue;
            }
            let current_pixel = current_frame[idx];
            let ref_pixel = interpolate_half_pel_luma(ref_frame, base_x + x, base_y + y, mv);
            sad += (current_pixel as i32 - ref_pixel as i32).abs();
            valid += 1;
        }
    }

    if valid == 0 {
        return i32::MAX;
    }
    sad
}

/// Reference frame management
pub struct ReferenceFrameManager {
    pub short_term: Vec<ReferenceFrame>,
    pub long_term: Vec<ReferenceFrame>,
    pub max_short_term: usize,
    pub max_long_term: usize,
}

impl ReferenceFrameManager {
    pub fn new(max_short_term: usize, max_long_term: usize) -> Self {
        Self { short_term: Vec::new(), long_term: Vec::new(), max_short_term, max_long_term }
    }

    pub fn add_short_term(&mut self, frame: ReferenceFrame) {
        self.short_term.push(frame);
        if self.short_term.len() > self.max_short_term {
            self.short_term.remove(0);
        }
    }

    pub fn add_long_term(&mut self, frame: ReferenceFrame) {
        self.long_term.push(frame);
        if self.long_term.len() > self.max_long_term {
            self.long_term.remove(0);
        }
    }

    pub fn get_reference(&self, frame_num: u32, is_long_term: bool) -> Option<&ReferenceFrame> {
        if is_long_term {
            self.long_term.iter().find(|f| f.frame_num == frame_num)
        } else {
            self.short_term.iter().find(|f| f.frame_num == frame_num)
        }
    }

    pub fn get_latest_short_term(&self) -> Option<&ReferenceFrame> {
        self.short_term.last()
    }

    pub fn mark_unused(&mut self, frame_num: u32) {
        self.short_term.retain(|f| f.frame_num != frame_num);
    }

    pub fn clear_all(&mut self) {
        self.short_term.clear();
        self.long_term.clear();
    }
}

/// Motion vector field
#[derive(Debug, Clone)]
pub struct MotionVectorField {
    pub vectors: Vec<MotionVector>,
    pub width: u32,
    pub height: u32,
}

impl MotionVectorField {
    pub fn new(width: u32, height: u32) -> Self {
        let mb_width = width.div_ceil(16);
        let mb_height = height.div_ceil(16);

        Self {
            vectors: vec![MotionVector { x: 0, y: 0 }; (mb_width * mb_height) as usize],
            width: mb_width,
            height: mb_height,
        }
    }

    pub fn get_mv(&self, mb_x: u32, mb_y: u32) -> MotionVector {
        let index = (mb_y * self.width + mb_x) as usize;
        self.vectors[index]
    }

    pub fn set_mv(&mut self, mb_x: u32, mb_y: u32, mv: MotionVector) {
        let index = (mb_y * self.width + mb_x) as usize;
        self.vectors[index] = mv;
    }

    pub fn clear(&mut self) {
        for mv in &mut self.vectors {
            mv.x = 0;
            mv.y = 0;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::macroblock::MotionVector;

    #[test]
    fn sad_zero_for_identical() {
        let frame = vec![128u8; 32 * 32];
        let rf = ReferenceFrame {
            width: 32,
            height: 32,
            luma: vec![128u8; 32 * 32],
            chroma_u: vec![128u8; 16 * 16],
            chroma_v: vec![128u8; 16 * 16],
            frame_num: 0,
            is_long_term: false,
        };
        let sad = calculate_sad_16x16(&frame, 32, 32, &rf, 0, 0, MotionVector { x: 0, y: 0 });
        assert_eq!(sad, 0);
    }

    #[test]
    fn sad_out_of_bounds_does_not_panic() {
        let frame = vec![0u8; 16 * 16];
        let rf = ReferenceFrame::new(16, 16);
        // Base far outside frame: no valid pixels -> i32::MAX sentinel.
        let sad = calculate_sad_16x16(&frame, 16, 16, &rf, 1000, 1000, MotionVector { x: 0, y: 0 });
        assert_eq!(sad, i32::MAX);
    }

    #[test]
    fn refine_finds_zero_mv_on_flat() {
        let frame = vec![100u8; 32 * 32];
        let rf = ReferenceFrame {
            width: 32,
            height: 32,
            luma: vec![100u8; 32 * 32],
            chroma_u: vec![128u8; 16 * 16],
            chroma_v: vec![128u8; 16 * 16],
            frame_num: 0,
            is_long_term: false,
        };
        let mv = refine_motion_vector(&frame, 32, 32, &rf, 0, 0, MotionVector { x: 0, y: 0 }, 2);
        assert_eq!((mv.x, mv.y), (0, 0));
    }
}
