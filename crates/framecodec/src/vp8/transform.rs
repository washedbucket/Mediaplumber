//! Inverse transforms of RFC 6386 section 14.
//!
//! - `idct_add`: 4x4 inverse DCT added onto the prediction with clamping, columns first. DC-only blocks take a shortcut with the same result.
//! - `walsh_hadamard`: inverse WHT giving the sixteen luma DC values from the Y2 block.

const COS_MINUS_ONE: i32 = 20091;
const SIN: i32 = 35468;

fn butterfly(i0: i32, i1: i32, i2: i32, i3: i32) -> [i32; 4] {
    let a = i0 + i2;
    let b = i0 - i2;
    let c = ((i1 * SIN) >> 16) - (i3 + ((i3 * COS_MINUS_ONE) >> 16));
    let d = (i1 + ((i1 * COS_MINUS_ONE) >> 16)) + ((i3 * SIN) >> 16);
    [a + d, b + c, b - c, a - d]
}

#[inline]
pub fn idct_add(coefficients: &[i16; 16], plane: &mut [u8], at: usize, stride: usize) {
    if coefficients[1..].iter().all(|&c| c == 0) {
        let dc = (i32::from(coefficients[0]) + 4) >> 3;
        if dc != 0 {
            for row in 0..4 {
                for pixel in &mut plane[at + row * stride..][..4] {
                    *pixel = (i32::from(*pixel) + dc).clamp(0, 255) as u8;
                }
            }
        }
        return;
    }
    let mut temp = [0i32; 16];
    for x in 0..4 {
        let get = |row: usize| i32::from(coefficients[row * 4 + x]);
        for (row, value) in butterfly(get(0), get(1), get(2), get(3)).into_iter().enumerate() {
            temp[row * 4 + x] = i32::from(value as i16);
        }
    }
    for row in 0..4 {
        let line = butterfly(temp[row * 4], temp[row * 4 + 1], temp[row * 4 + 2], temp[row * 4 + 3]);
        for (pixel, value) in plane[at + row * stride..][..4].iter_mut().zip(line) {
            *pixel = (i32::from(*pixel) + i32::from(((value + 4) >> 3) as i16)).clamp(0, 255) as u8;
        }
    }
}

pub fn walsh_hadamard(input: &[i16; 16]) -> [i16; 16] {
    let step = |i0: i32, i1: i32, i2: i32, i3: i32| {
        let (a, b, c, d) = (i0 + i3, i1 + i2, i1 - i2, i0 - i3);
        [a + b, c + d, a - b, d - c]
    };
    let mut temp = [0i32; 16];
    for x in 0..4 {
        let get = |row: usize| i32::from(input[row * 4 + x]);
        for (row, value) in step(get(0), get(1), get(2), get(3)).into_iter().enumerate() {
            temp[row * 4 + x] = i32::from(value as i16);
        }
    }
    let mut output = [0i16; 16];
    for row in 0..4 {
        let line = step(temp[row * 4], temp[row * 4 + 1], temp[row * 4 + 2], temp[row * 4 + 3]);
        for (x, value) in line.into_iter().enumerate() {
            output[row * 4 + x] = ((value + 3) >> 3) as i16;
        }
    }
    output
}
