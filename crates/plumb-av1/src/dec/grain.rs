//! Film grain synthesis (specification 7.18.3), applied to the picture that is output, never to a reference.

use super::consts::round2;
use super::frame::Plane;
use super::headers::FilmGrain;
use super::spec_tables::GAUSSIAN_SEQUENCE;

const LUMA_W: usize = 82;
const LUMA_H: usize = 73;

struct Random(u16);

impl Random {
    fn next(&mut self, bits: u32) -> u32 {
        let r = self.0;
        let bit = (r ^ (r >> 1) ^ (r >> 3) ^ (r >> 12)) & 1;
        self.0 = (r >> 1) | (bit << 15);
        u32::from(self.0 >> (16 - bits))
    }
}

/// The strength of the grain at every sample value, interpolated between the points of the header.
fn scaling_table(points: &[(u8, u8)]) -> [i32; 256] {
    let mut table = [0i32; 256];
    let (Some(&first), Some(&last)) = (points.first(), points.last()) else { return table };
    table[..first.0 as usize].fill(i32::from(first.1));
    table[last.0 as usize..].fill(i32::from(last.1));
    for pair in points.windows(2) {
        let (x0, y0) = (i32::from(pair[0].0), i32::from(pair[0].1));
        let (x1, y1) = (i32::from(pair[1].0), i32::from(pair[1].1));
        let dx = x1 - x0;
        if dx <= 0 {
            continue;
        }
        let delta = i64::from(y1 - y0) * i64::from((65536 + (dx >> 1)) / dx);
        for x in 0..dx {
            table[(x0 + x) as usize] = y0 + ((i64::from(x) * delta + 32768) >> 16) as i32;
        }
    }
    table
}

fn scale(table: &[i32; 256], value: i32, depth: u32) -> i32 {
    let x = (value >> (depth - 8)) as usize;
    let rest = value - ((x as i32) << (depth - 8));
    if depth == 8 || x >= 255 {
        table[x.min(255)]
    } else {
        table[x] + round2((table[x + 1] - table[x]) * rest, depth - 8)
    }
}

/// White noise shaped by the autoregressive filter. `luma` feeds the chroma planes' last coefficient.
#[allow(clippy::too_many_arguments)]
fn template(
    grain: &FilmGrain,
    seed: u16,
    w: usize,
    h: usize,
    coefficients: &[i8],
    luma: Option<&[i32]>,
    sx: usize,
    sy: usize,
    depth: u32,
    active: bool,
) -> Vec<i32> {
    let mut out = vec![0i32; w * h];
    let shift = 12 - depth + grain.scale_shift;
    let mut random = Random(seed);
    if active {
        for v in &mut out {
            *v = round2(i32::from(GAUSSIAN_SEQUENCE[random.next(11) as usize]), shift);
        }
    } else {
        return out;
    }
    let lag = grain.ar_lag as isize;
    let ar_shift = grain.ar_shift_minus_6 + 6;
    let center = 128i32 << (depth - 8);
    let (low, high) = (-center, (256i32 << (depth - 8)) - 1 - center);
    for y in 3..h {
        for x in 3..w - 3 {
            let mut sum = 0;
            let mut at = 0;
            'taps: for dy in -lag..=0 {
                for dx in -lag..=lag {
                    if dy == 0 && dx == 0 {
                        if let Some(luma) = luma {
                            let lx = ((x - 3) << sx) + 3;
                            let ly = ((y - 3) << sy) + 3;
                            let mut average = 0;
                            for i in 0..=sy {
                                for j in 0..=sx {
                                    average += luma[(ly + i) * LUMA_W + lx + j];
                                }
                            }
                            sum += round2(average, (sx + sy) as u32) * i32::from(coefficients[at]);
                        }
                        break 'taps;
                    }
                    let c = i32::from(coefficients[at]);
                    sum += c * out[(y as isize + dy) as usize * w + (x as isize + dx) as usize];
                    at += 1;
                }
            }
            out[y * w + x] = (out[y * w + x] + round2(sum, ar_shift)).clamp(low, high);
        }
    }
    out
}

/// The noise for a whole plane, cut from the template in blocks at random places.
#[allow(clippy::too_many_arguments)]
fn noise(
    grain: &FilmGrain,
    template: &[i32],
    template_w: usize,
    width: usize,
    height: usize,
    luma_w: usize,
    luma_h: usize,
    sx: usize,
    sy: usize,
    depth: u32,
) -> Vec<i32> {
    let center = 128i32 << (depth - 8);
    let clip = |v: i32| v.clamp(-center, (256i32 << (depth - 8)) - 1 - center);
    let (block_w, block_h) = (34 >> sx, 34 >> sy);
    let stripe_w = width + block_w + 2;
    let mut stripes: Vec<Vec<i32>> = Vec::new();
    for (number, y) in (0..luma_h.div_ceil(2)).step_by(16).enumerate() {
        let mut random = Random(grain.seed);
        random.0 ^= ((((number as u32) * 37 + 178) & 255) << 8) as u16;
        random.0 ^= (((number as u32) * 173 + 105) & 255) as u16;
        let _ = y;
        let mut stripe = vec![0i32; stripe_w * block_h];
        for x in (0..luma_w.div_ceil(2)).step_by(16) {
            let value = random.next(8) as usize;
            let (ox, oy) = (value >> 4, value & 15);
            let off_x = if sx != 0 { 6 + ox } else { 9 + ox * 2 };
            let off_y = if sy != 0 { 6 + oy } else { 9 + oy * 2 };
            let column = (x * 2) >> sx;
            for i in 0..block_h {
                for j in 0..block_w {
                    let at = i * stripe_w + column + j;
                    if at >= stripe.len() || column + j >= stripe_w {
                        continue;
                    }
                    let mut g = template[(off_y + i) * template_w + off_x + j];
                    if grain.overlap && x > 0 {
                        let old = stripe[at];
                        if sx == 0 && j < 2 {
                            let (a, b) = if j == 0 { (27, 17) } else { (17, 27) };
                            g = clip(round2(old * a + g * b, 5));
                        } else if sx != 0 && j == 0 {
                            g = clip(round2(old * 23 + g * 22, 5));
                        }
                    }
                    stripe[at] = g;
                }
            }
        }
        stripes.push(stripe);
    }
    let mut out = vec![0i32; width * height];
    for y in 0..height {
        let number = y >> (5 - sy);
        let i = y - (number << (5 - sy));
        let Some(stripe) = stripes.get(number) else { break };
        for x in 0..width {
            let mut g = stripe[i * stripe_w + x];
            if grain.overlap && number > 0 {
                let old = || stripes[number - 1][(i + (32 >> sy)) * stripe_w + x];
                if sy == 0 && i < 2 {
                    let (a, b) = if i == 0 { (27, 17) } else { (17, 27) };
                    g = clip(round2(old() * a + g * b, 5));
                } else if sy != 0 && i == 0 {
                    g = clip(round2(old() * 23 + g * 22, 5));
                }
            }
            out[y * width + x] = g;
        }
    }
    out
}

pub struct Picture {
    pub bit_depth: u32,
    pub planes: usize,
    pub sx: usize,
    pub sy: usize,
    /// The luma and chroma samples are already RGB, which changes the restricted range.
    pub identity: bool,
}

/// Adds the grain the header describes to the planes.
pub fn apply(grain: &FilmGrain, p: &Picture, planes: &mut [Plane; 3]) {
    let depth = p.bit_depth;
    let (width, height) = (planes[0].width, planes[0].height);
    let luma_grain =
        template(grain, grain.seed, LUMA_W, LUMA_H, &grain.ar_y, None, 0, 0, depth, !grain.y_points.is_empty());
    let luma_scaling = scaling_table(&grain.y_points);
    let shift = grain.scaling_minus_8 + 8;
    let half = 128i32 << (depth - 8);
    let full = (256i32 << (depth - 8)) - 1;
    let (low, high_luma, high_chroma) = if grain.clip_restricted {
        let k = depth - 8;
        (16 << k, 235 << k, if p.identity { 235 << k } else { 240 << k })
    } else {
        (0, full, full)
    };

    if p.planes > 1 {
        let (sx, sy) = (p.sx, p.sy);
        let template_w = if sx != 0 { 44 } else { LUMA_W };
        let template_h = if sy != 0 { 38 } else { LUMA_H };
        let luma = (!grain.y_points.is_empty()).then_some(&luma_grain[..]);
        for plane in 1..3 {
            let (points, coefficients, mask, mult, luma_mult, offset) = if plane == 1 {
                (&grain.cb_points, &grain.ar_cb, 0xb524, grain.cb_mult, grain.cb_luma_mult, grain.cb_offset)
            } else {
                (&grain.cr_points, &grain.ar_cr, 0x49d8, grain.cr_mult, grain.cr_luma_mult, grain.cr_offset)
            };
            let active = !points.is_empty() || grain.chroma_from_luma;
            if !active {
                continue;
            }
            let shaped =
                template(grain, grain.seed ^ mask, template_w, template_h, coefficients, luma, sx, sy, depth, true);
            let w = planes[plane].width;
            let h = planes[plane].height;
            let values = noise(grain, &shaped, template_w, w, h, width, height, sx, sy, depth);
            let table = if grain.chroma_from_luma { luma_scaling } else { scaling_table(points) };
            for y in 0..h {
                let ly = (y << sy).min(height - 1);
                for x in 0..w {
                    let lx = (x << sx).min(width - 1);
                    let next = (lx + 1).min(width - 1);
                    let average = if sx != 0 {
                        round2(i32::from(planes[0].at(lx, ly)) + i32::from(planes[0].at(next, ly)), 1)
                    } else {
                        i32::from(planes[0].at(lx, ly))
                    };
                    let at = y * planes[plane].stride + x;
                    let original = i32::from(planes[plane].data[at]);
                    let merged = if grain.chroma_from_luma {
                        average
                    } else {
                        let mixed = average * (i32::from(luma_mult) - 128) + original * (i32::from(mult) - 128);
                        ((mixed >> 6) + ((i32::from(offset) - 256) << (depth - 8))).clamp(0, (half << 1) - 1)
                    };
                    let added = round2(scale(&table, merged, depth) * values[y * w + x], shift);
                    planes[plane].data[at] = (original + added).clamp(low, high_chroma) as u16;
                }
            }
        }
    }

    if !grain.y_points.is_empty() {
        let values = noise(grain, &luma_grain, LUMA_W, width, height, width, height, 0, 0, depth);
        for y in 0..height {
            let row = planes[0].row_mut(y);
            for (x, pixel) in row.iter_mut().enumerate().take(width) {
                let original = i32::from(*pixel);
                let added = round2(scale(&luma_scaling, original, depth) * values[y * width + x], shift);
                *pixel = (original + added).clamp(low, high_luma) as u16;
            }
        }
    }
}
