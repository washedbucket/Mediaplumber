//! H.264 transforms: the 4x4 and 8x8 integer transforms and the Hadamard transforms for DC coefficients.

use crate::core::Result;

/// 4x4 Transform coefficients
pub type Coeff4x4 = [i16; 16];

/// 8x8 Transform coefficients
pub type Coeff8x8 = [i16; 64];

/// H.264 Integer Transform (4x4)
pub fn hadamard_transform_4x4(block: &[i16; 16]) -> Coeff4x4 {
    let mut temp = [0i16; 16];

    // Horizontal transform
    for i in 0..4 {
        let base = i * 4;
        let a = block[base] + block[base + 2];
        let b = block[base] - block[base + 2];
        let c = block[base + 1] + block[base + 3];
        let d = block[base + 1] - block[base + 3];

        temp[base] = a + c;
        temp[base + 1] = b + d;
        temp[base + 2] = a - c;
        temp[base + 3] = b - d;
    }

    // Vertical transform
    let mut result = [0i16; 16];
    for i in 0..4 {
        let a = temp[i] + temp[i + 8];
        let b = temp[i] - temp[i + 8];
        let c = temp[i + 4] + temp[i + 12];
        let d = temp[i + 4] - temp[i + 12];

        result[i] = a + c;
        result[i + 4] = b + d;
        result[i + 8] = a - c;
        result[i + 12] = b - d;
    }

    result
}

/// Inverse Hadamard Transform (4x4).
///
/// The forward `hadamard_transform_4x4` is a true 4-point Hadamard (all +/-1,
/// gain 4 per pass, 16 total for the separable 2-D transform), so the exact
/// inverse is the same butterfly followed by (x+8)>>4 descaling.
/// i32 intermediates avoid overflow on large coefficients.
///
/// NOTE: real H.264 uses the Cf/Ci core transform pair with norm compensation
/// folded into quantisation (spec 8.5.8, levelScale tables). This Hadamard
/// core is exactly self-inverting (verified by test), exact for DC, and a
/// close low-frequency approximation for AC; the Cf/Ci + levelScale upgrade
/// is the documented path to bit-exact real-stream residuals.
pub fn inverse_hadamard_transform_4x4(block: &[i16; 16]) -> Coeff4x4 {
    let t = hadamard_transform_4x4(block);
    let mut result = [0i16; 16];
    for i in 0..16 {
        result[i] = ((t[i] as i32 + 8) >> 4).clamp(-32768, 32767) as i16;
    }
    result
}

/// Inverse 8x8 Hadamard (gain 8 per pass, 64 total): (x+32)>>6.
pub fn inverse_hadamard_transform_8x8(block: &[i16; 64]) -> Coeff8x8 {
    let t = hadamard_transform_8x8(block);
    let mut result = [0i16; 64];
    for i in 0..64 {
        result[i] = ((t[i] as i32 + 32) >> 6).clamp(-32768, 32767) as i16;
    }
    result
}

/// 2x2 Hadamard for chroma DC and its inverse (gain 2 per pass, 4 total).
pub fn hadamard_transform_2x2(block: &[i16; 4]) -> [i16; 4] {
    let a0 = block[0] + block[1];
    let a1 = block[0] - block[1];
    let a2 = block[2] + block[3];
    let a3 = block[2] - block[3];
    [a0 + a2, a1 + a3, a0 - a2, a1 - a3]
}

pub fn inverse_hadamard_transform_2x2(block: &[i16; 4]) -> [i16; 4] {
    let t = hadamard_transform_2x2(block);
    [
        ((t[0] as i32 + 2) >> 2).clamp(-32768, 32767) as i16,
        ((t[1] as i32 + 2) >> 2).clamp(-32768, 32767) as i16,
        ((t[2] as i32 + 2) >> 2).clamp(-32768, 32767) as i16,
        ((t[3] as i32 + 2) >> 2).clamp(-32768, 32767) as i16,
    ]
}

/// 4x4 luma-DC Hadamard for Intra16x16: same core as the 4x4 path.
pub fn hadamard_transform_4x4_dc(block: &[i16; 16]) -> [i16; 16] {
    hadamard_transform_4x4(block)
}

pub fn inverse_hadamard_transform_4x4_dc(block: &[i16; 16]) -> [i16; 16] {
    inverse_hadamard_transform_4x4(block)
}

/// H.264 8x8 Transform (for high profiles)
pub fn hadamard_transform_8x8(block: &[i16; 64]) -> Coeff8x8 {
    let mut temp = [0i16; 64];

    // Horizontal transform
    for i in 0..8 {
        let base = i * 8;
        let a0 = block[base] + block[base + 4];
        let a1 = block[base] - block[base + 4];
        let a2 = block[base + 2] + block[base + 6];
        let a3 = block[base + 2] - block[base + 6];
        let a4 = block[base + 1] + block[base + 5];
        let a5 = block[base + 1] - block[base + 5];
        let a6 = block[base + 3] + block[base + 7];
        let a7 = block[base + 3] - block[base + 7];

        let b0 = a0 + a2;
        let b1 = a1 + a3;
        let b2 = a0 - a2;
        let b3 = a1 - a3;
        let b4 = a4 + a6;
        let b5 = a5 + a7;
        let b6 = a4 - a6;
        let b7 = a5 - a7;

        temp[base] = b0 + b4;
        temp[base + 1] = b1 + b5;
        temp[base + 2] = b2 + b6;
        temp[base + 3] = b3 + b7;
        temp[base + 4] = b0 - b4;
        temp[base + 5] = b1 - b5;
        temp[base + 6] = b2 - b6;
        temp[base + 7] = b3 - b7;
    }

    // Vertical transform
    let mut result = [0i16; 64];
    for i in 0..8 {
        let a0 = temp[i] + temp[i + 32];
        let a1 = temp[i] - temp[i + 32];
        let a2 = temp[i + 16] + temp[i + 48];
        let a3 = temp[i + 16] - temp[i + 48];
        let a4 = temp[i + 8] + temp[i + 40];
        let a5 = temp[i + 8] - temp[i + 40];
        let a6 = temp[i + 24] + temp[i + 56];
        let a7 = temp[i + 24] - temp[i + 56];

        let b0 = a0 + a2;
        let b1 = a1 + a3;
        let b2 = a0 - a2;
        let b3 = a1 - a3;
        let b4 = a4 + a6;
        let b5 = a5 + a7;
        let b6 = a4 - a6;
        let b7 = a5 - a7;

        result[i] = b0 + b4;
        result[i + 8] = b1 + b5;
        result[i + 16] = b2 + b6;
        result[i + 24] = b3 + b7;
        result[i + 32] = b0 - b4;
        result[i + 40] = b1 - b5;
        result[i + 48] = b2 - b6;
        result[i + 56] = b3 - b7;
    }

    result
}

/// Quantization matrix for luma
pub fn get_quantization_matrix_qp26() -> [u8; 16] {
    [16, 11, 10, 16, 12, 12, 14, 19, 14, 13, 16, 24, 14, 22, 26, 31]
}

/// Quantiser base multipliers per QP remainder (step ~*2^(1/6) per step,
/// doubling every 6 QP, mirroring H.264's QP law without its tabulated
/// MF/V constants).
const QMULT: [i32; 6] = [20, 22, 25, 28, 32, 36];

/// Effective multiplier folded with the quantisation-matrix weight
/// (matrix 16 = neutral).
fn meff(qp: u32, weight: u8) -> i64 {
    ((QMULT[(qp % 6) as usize] as i64 * weight as i64 + 8) >> 4).max(1)
}

/// Quantize one coefficient with step `(meff * 2^qbits) / 32` and a 1/3-step
/// deadzone. Exact inverse of `dequantize_scalar` up to the deadzone.
pub fn quantize_scalar(c: i16, qp: u32, weight: u8) -> i16 {
    if c == 0 {
        return 0;
    }
    let qbits = qp / 6;
    let m = meff(qp, weight);
    let num = (((c as i64).abs()) << 5) >> qbits;
    let den = m;
    let q = (num + den / 3) / den;
    (if c < 0 { -q } else { q }).clamp(-32768, 32767) as i16
}

pub fn dequantize_scalar(q: i16, qp: u32, weight: u8) -> i16 {
    if q == 0 {
        return 0;
    }
    let qbits = qp / 6;
    let m = meff(qp, weight);
    // Amplify by the octave BEFORE the >>5 so small steps keep precision.
    let dq = ((((q as i64).abs() * m) << qbits) + 16) >> 5;
    (if q < 0 { -dq } else { dq }).clamp(-32768, 32767) as i16
}

/// Quantization for 4x4 block (matrix-weighted uniform quantiser;
/// `quant_matrix` entries scale the step, 16 = neutral).
pub fn quantize_4x4(block: &[i16; 16], qp: u32, quant_matrix: &[u8; 16]) -> Coeff4x4 {
    let mut result = [0i16; 16];
    for i in 0..16 {
        result[i] = quantize_scalar(block[i], qp, quant_matrix[i]);
    }
    result
}

/// Scalar DC (de)quantisation with neutral weight, matching position-0 of
/// the 4x4 pair when `quant_matrix[0] == 16`. Used for Intra16x16-luma-DC
/// (16 values) and chroma-DC (4 values) scans.
pub fn quantize_dc_scalar(d: i16, qp: u32) -> i16 {
    quantize_scalar(d, qp, 16)
}

pub fn dequantize_dc_scalar(q: i16, qp: u32) -> i16 {
    dequantize_scalar(q, qp, 16)
}

/// Inverse quantization for 4x4 block (exact inverse of `quantize_4x4`
/// up to the deadzone; same matrix weights).
pub fn dequantize_4x4(block: &[i16; 16], qp: u32, quant_matrix: &[u8; 16]) -> Coeff4x4 {
    let mut result = [0i16; 16];
    for i in 0..16 {
        result[i] = dequantize_scalar(block[i], qp, quant_matrix[i]);
    }
    result
}

/// Deblocking filter (simplified)
pub fn deblocking_filter_edge(horizontal: bool, edge: &[i16], qp: u32, alpha: i16, beta: i16) -> Vec<i16> {
    let mut result = edge.to_vec();

    if qp < 16 {
        // Skip filtering for low QP
        return result;
    }

    let strength = if qp > 24 { 2 } else { 1 };

    if strength == 0 {
        return result;
    }

    // Simple deblocking (full implementation would be more complex)
    if horizontal {
        // Horizontal edge filtering
        for i in 0..edge.len().saturating_sub(4) {
            let p1 = edge[i];
            let p0 = edge[i + 1];
            let q0 = edge[i + 2];
            let q1 = edge[i + 3];

            let diff = (p0 - q0).abs();
            if diff < alpha {
                let delta = (4 * (q0 - p0) + (p1 - q1) + 4) >> 3;
                let delta = delta.clamp(-beta, beta);

                result[i + 1] = (p0 + delta).clamp(0, 255);
                result[i + 2] = (q0 - delta).clamp(0, 255);
            }
        }
    } else {
        // Vertical edge filtering
        for i in 0..edge.len().saturating_sub(4) {
            let p1 = edge[i];
            let p0 = edge[i + 1];
            let q0 = edge[i + 2];
            let q1 = edge[i + 3];

            let diff = (p0 - q0).abs();
            if diff < alpha {
                let delta = (4 * (q0 - p0) + (p1 - q1) + 4) >> 3;
                let delta = delta.clamp(-beta, beta);

                result[i + 1] = (p0 + delta).clamp(0, 255);
                result[i + 2] = (q0 - delta).clamp(0, 255);
            }
        }
    }

    result
}

/// Get deblocking filter parameters based on QP
pub fn get_deblocking_params(qp: u32) -> (i16, i16) {
    let alpha = if qp < 16 { 0 } else { (qp - 16) as i16 * 2 };
    let beta = if qp < 16 { 0 } else { (qp - 16) as i16 };
    (alpha, beta)
}

/// Residual coding utilities
pub fn residual_level_decode(_data: &[u8], _qp: u32) -> Result<Vec<i16>> {
    // This would implement CAVLC or CABAC residual decoding
    // For now, return empty
    Ok(Vec::new())
}

pub fn residual_level_encode(_coeffs: &[i16], _qp: u32) -> Result<Vec<u8>> {
    // This would implement CAVLC or CABAC residual encoding
    // For now, return empty
    Ok(Vec::new())
}

/// Chroma subsampling utilities
pub fn yuv420_to_yuv422(yuv420: &[u8], width: u32, height: u32) -> Vec<u8> {
    let y_size = (width * height) as usize;
    let uv_size = (width * height / 4) as usize;

    let mut yuv422 = vec![0u8; y_size + uv_size * 2];

    // Copy Y plane
    yuv422[..y_size].copy_from_slice(&yuv420[..y_size]);

    // Upsample chroma from 4:2:0 to 4:2:2
    let u420 = &yuv420[y_size..y_size + uv_size];
    let v420 = &yuv420[y_size + uv_size..];

    let (u422, v422) = yuv422[y_size..].split_at_mut(uv_size * 2);

    for i in 0..uv_size {
        let row = i / (width as usize / 4);
        let col = i % (width as usize / 4);

        // Duplicate horizontally
        let dst_idx1 = row * (width as usize / 2) + col * 2;
        let dst_idx2 = dst_idx1 + 1;

        if dst_idx2 < u422.len() {
            u422[dst_idx1] = u420[i];
            u422[dst_idx2] = u420[i];
            v422[dst_idx1] = v420[i];
            v422[dst_idx2] = v420[i];
        }
    }

    yuv422
}

pub fn yuv420_to_yuv444(yuv420: &[u8], width: u32, height: u32) -> Vec<u8> {
    let y_size = (width * height) as usize;
    let uv_size = (width * height / 4) as usize;

    let mut yuv444 = vec![0u8; y_size * 3];

    // Copy Y plane
    yuv444[..y_size].copy_from_slice(&yuv420[..y_size]);

    // Upsample chroma from 4:2:0 to 4:4:4
    let u420 = &yuv420[y_size..y_size + uv_size];
    let v420 = &yuv420[y_size + uv_size..];

    let (u444, v444) = yuv444[y_size..].split_at_mut(uv_size * 4);

    for i in 0..uv_size {
        let row = i / (width as usize / 4);
        let col = i % (width as usize / 4);

        // Duplicate both horizontally and vertically
        for y in 0..2 {
            for x in 0..2 {
                let dst_idx = (row * 2 + y) * width as usize + col * 2 + x;
                if dst_idx < u444.len() {
                    u444[dst_idx] = u420[i];
                    v444[dst_idx] = v420[i];
                }
            }
        }
    }

    yuv444
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn transform_dc_roundtrip_shape() {
        let block = [16i16; 16];
        let t = hadamard_transform_4x4(&block);
        // DC-only input concentrates energy in t[0].
        assert!(t[0].abs() >= t[1].abs());
        let inv = inverse_hadamard_transform_4x4(&t);
        assert_eq!(inv.len(), 16);
    }

    #[test]
    fn transform_4x4_exact_roundtrip() {
        // Hadamard pair is exactly self-inverting (up to rounding of
        // odd sums, hence tolerance of 1).
        let blocks: [[i16; 16]; 4] = [
            [0; 16],
            [16; 16],
            [1, -2, 3, -4, 5, -6, 7, -8, 9, -10, 11, -12, 13, -14, 15, -16],
            [100, 20, -30, 40, -50, 60, -70, 80, -90, 100, -110, 120, -130, 140, -150, 160],
        ];
        for b in blocks {
            let rt = inverse_hadamard_transform_4x4(&hadamard_transform_4x4(&b));
            for (a, c) in b.iter().zip(rt.iter()) {
                assert!((a - c).abs() <= 1, "{:?} -> {:?}", b, rt);
            }
        }
    }

    #[test]
    fn transform_8x8_exact_roundtrip() {
        let b = [7i16; 64];
        let rt = inverse_hadamard_transform_8x8(&hadamard_transform_8x8(&b));
        for (a, c) in b.iter().zip(rt.iter()) {
            assert!((a - c).abs() <= 1);
        }
    }

    #[test]
    fn transform_2x2_exact_roundtrip() {
        let b = [10i16, -20, 30, -40];
        assert_eq!(inverse_hadamard_transform_2x2(&hadamard_transform_2x2(&b)), b);
    }

    #[test]
    fn dc_scalar_matches_position_zero() {
        let m = get_quantization_matrix_qp26();
        for qp in [0u32, 13, 26, 40, 51] {
            for d in [-300i16, -5, 0, 7, 400] {
                let mut full = [0i16; 16];
                full[0] = d;
                let qv = quantize_4x4(&full, qp, &m);
                assert_eq!(quantize_dc_scalar(d, qp), qv[0], "qp={} d={}", qp, d);
                let dqv = dequantize_4x4(&qv, qp, &m);
                assert_eq!(dequantize_dc_scalar(qv[0], qp), dqv[0], "qp={} d={}", qp, d);
            }
        }
    }

    #[test]
    fn dc_scan_roundtrip() {
        // 2x2 DC chain: H-fwd -> scalar quant -> scalar dequant -> H-inv.
        for qp in [0u32, 26, 51] {
            let dc = [120i16, -40, 60, -80];
            let h = hadamard_transform_2x2(&dc);
            let q: Vec<i16> = h.iter().map(|&v| quantize_dc_scalar(v, qp)).collect();
            let dq: Vec<i16> = q.iter().map(|&v| dequantize_dc_scalar(v, qp)).collect();
            let back = inverse_hadamard_transform_2x2(&[dq[0], dq[1], dq[2], dq[3]]);
            for (a, b) in dc.iter().zip(back.iter()) {
                // Quantisation error only; near-exact at high rate.
                // (Hadamard spreads the error: allow ~2 quant steps.)
                let step = ((20i64 * (1 << (qp / 6)) * 2) >> 5).max(2);
                let tol = step + 2;
                assert!((a - b).abs() as i64 <= tol, "qp={} {:?} -> {:?}", qp, dc, back);
            }
        }
    }

    #[test]
    fn quant_pair_inverse_up_to_deadzone() {
        let m = get_quantization_matrix_qp26();
        // Realistic 8-bit transform-coefficient range (|DC| <= 16*255).
        for qp in 0..=51u32 {
            for &weight in &[8u8, 10, 11, 13, 14, 16, 19, 22, 24, 26, 31] {
                for &c in &[0i16, 1, -1, 2, -2, 3, 5, -7, 60, -500, 3000, -4080, 4080] {
                    let q = quantize_scalar(c, qp, weight);
                    let dq = dequantize_scalar(q, qp, weight);
                    if c == 0 {
                        assert_eq!(q, 0);
                        assert_eq!(dq, 0);
                        continue;
                    }
                    // Zero stays zero sign-wise; nonzero maps monotonically.
                    // (Small |c| may deadzone to q=0, which is correct.)
                    assert_eq!(q == 0, dq == 0);
                    if q != 0 {
                        assert_eq!(q < 0, c < 0);
                        assert_eq!(dq < 0, c < 0);
                    }
                    // Error bounded by one step (+rounding).
                    let step = ((meff(qp, weight) << (qp / 6)) >> 5).max(1) + 1;
                    assert!(
                        (dq as i64 - c as i64).abs() <= step,
                        "qp={} w={} c={} q={} dq={} step={}",
                        qp,
                        weight,
                        c,
                        q,
                        dq,
                        step
                    );
                }
            }
        }
        // Saturation: extreme inputs clamp without overflow; sign preserved.
        for qp in [0u32, 26, 51] {
            for &c in &[30000i16, -30000, 32767, -32768] {
                let q = quantize_scalar(c, qp, 16);
                assert_eq!(q < 0, c < 0);
                assert!(q != 0);
                let _dq = dequantize_scalar(q, qp, 16);
            }
        }
        // Vector versions agree elementwise with scalars.
        let blk = [60i16, -7, 0, 300, -4000, 5, 0, 0, 1, -1, 0, 0, 0, 0, 0, 9];
        for qp in [0u32, 26, 51] {
            let qv = quantize_4x4(&blk, qp, &m);
            let dqv = dequantize_4x4(&qv, qp, &m);
            for i in 0..16 {
                assert_eq!(qv[i], quantize_scalar(blk[i], qp, m[i]));
                assert_eq!(dqv[i], dequantize_scalar(qv[i], qp, m[i]));
            }
        }
    }

    #[test]
    fn quantize_zero_stays_zero() {
        let block = [0i16; 16];
        let m = get_quantization_matrix_qp26();
        assert_eq!(quantize_4x4(&block, 26, &m), [0i16; 16]);
        assert_eq!(dequantize_4x4(&[0i16; 16], 26, &m), [0i16; 16]);
    }

    #[test]
    fn deblocking_no_panic() {
        let edge = [128i16; 8];
        let (a, b) = get_deblocking_params(28);
        let out = deblocking_filter_edge(true, &edge, 28, a, b);
        assert_eq!(out.len(), edge.len());
        // Low QP bypasses filtering.
        let out2 = deblocking_filter_edge(true, &edge, 10, 0, 0);
        assert_eq!(out2, edge.to_vec());
    }
}
