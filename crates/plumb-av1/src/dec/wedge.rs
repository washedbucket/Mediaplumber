//! The wedge shaped compound masks, cut out of six 64x64 master masks (specification 7.11.3.11).

use std::sync::OnceLock;

const HORIZONTAL: usize = 0;
const VERTICAL: usize = 1;
const OBLIQUE27: usize = 2;
const OBLIQUE63: usize = 3;
const OBLIQUE117: usize = 4;
const OBLIQUE153: usize = 5;

type Masters = [[[u8; 64]; 64]; 6];

/// Direction and position (in eighths of the block) of the sixteen wedges, for blocks taller than wide, wider than
/// tall and square.
const CODEBOOKS: [[[u8; 3]; 16]; 3] = [
    [
        [2, 4, 4],
        [3, 4, 4],
        [4, 4, 4],
        [5, 4, 4],
        [0, 4, 2],
        [0, 4, 4],
        [0, 4, 6],
        [1, 4, 4],
        [2, 4, 2],
        [2, 4, 6],
        [5, 4, 2],
        [5, 4, 6],
        [3, 2, 4],
        [3, 6, 4],
        [4, 2, 4],
        [4, 6, 4],
    ],
    [
        [2, 4, 4],
        [3, 4, 4],
        [4, 4, 4],
        [5, 4, 4],
        [1, 2, 4],
        [1, 4, 4],
        [1, 6, 4],
        [0, 4, 4],
        [2, 4, 2],
        [2, 4, 6],
        [5, 4, 2],
        [5, 4, 6],
        [3, 2, 4],
        [3, 6, 4],
        [4, 2, 4],
        [4, 6, 4],
    ],
    [
        [2, 4, 4],
        [3, 4, 4],
        [4, 4, 4],
        [5, 4, 4],
        [0, 4, 2],
        [0, 4, 6],
        [1, 2, 4],
        [1, 6, 4],
        [2, 4, 2],
        [2, 4, 6],
        [5, 4, 2],
        [5, 4, 6],
        [3, 2, 4],
        [3, 6, 4],
        [4, 2, 4],
        [4, 6, 4],
    ],
];

fn masters() -> &'static Masters {
    static MASTERS: OnceLock<Box<Masters>> = OnceLock::new();
    MASTERS.get_or_init(|| {
        let border = |inner: [u8; 8]| -> [u8; 64] {
            std::array::from_fn(|i| match i {
                0..=27 => 0,
                28..=35 => inner[i - 28],
                _ => 64,
            })
        };
        let odd = border([1, 2, 6, 18, 37, 53, 60, 63]);
        let even = border([1, 4, 11, 27, 46, 58, 62, 63]);
        let vertical = border([0, 2, 7, 21, 43, 57, 62, 64]);
        let mut m = Box::new([[[0u8; 64]; 64]; 6]);
        for j in 0..64i32 {
            let mut shift = 16;
            for i in (0..64).step_by(2) {
                m[OBLIQUE63][i][j as usize] = even[(j - shift).clamp(0, 63) as usize];
                shift -= 1;
                m[OBLIQUE63][i + 1][j as usize] = odd[(j - shift).clamp(0, 63) as usize];
                m[VERTICAL][i][j as usize] = vertical[j as usize];
                m[VERTICAL][i + 1][j as usize] = vertical[j as usize];
            }
        }
        for i in 0..64 {
            for j in 0..64 {
                let v = m[OBLIQUE63][i][j];
                m[OBLIQUE27][j][i] = v;
                m[OBLIQUE117][i][63 - j] = 64 - v;
                m[OBLIQUE153][63 - j][i] = 64 - v;
                m[HORIZONTAL][j][i] = m[VERTICAL][i][j];
            }
        }
        m
    })
}

/// Fills `out`, rows of `w`, with wedge `index` of a `w` by `h` block.
pub fn wedge_mask(w: usize, h: usize, index: usize, sign: u8, out: &mut [u8]) {
    let shape = match h.cmp(&w) {
        std::cmp::Ordering::Greater => 0,
        std::cmp::Ordering::Less => 1,
        std::cmp::Ordering::Equal => 2,
    };
    let [direction, x, y] = CODEBOOKS[shape][index];
    let master = &masters()[direction as usize];
    let left = 32 - ((x as usize * w) >> 3);
    let top = 32 - ((y as usize * h) >> 3);
    let mut sum: usize = master[top][left..left + w].iter().map(|&v| v as usize).sum();
    sum += (1..h).map(|i| master[top + i][left] as usize).sum::<usize>();
    let count = w + h - 1;
    let flip = ((sum + count / 2) / count < 32) as u8;
    for i in 0..h {
        for j in 0..w {
            let v = master[top + i][left + j];
            out[i * w + j] = if sign == flip { v } else { 64 - v };
        }
    }
}
