//! Fixed point helpers with the exact rounding of the SILK reference arithmetic.

pub(crate) fn smulwb(a: i32, b: i32) -> i32 {
    ((i64::from(a) * i64::from(b as i16)) >> 16) as i32
}

pub(crate) fn smlawb(a: i32, b: i32, c: i32) -> i32 {
    a.wrapping_add(smulwb(b, c))
}

pub(crate) fn smulww(a: i32, b: i32) -> i32 {
    ((i64::from(a) * i64::from(b)) >> 16) as i32
}

pub(crate) fn smlaww(a: i32, b: i32, c: i32) -> i32 {
    a.wrapping_add(smulww(b, c))
}

pub(crate) fn smulbb(a: i32, b: i32) -> i32 {
    i32::from(a as i16) * i32::from(b as i16)
}

pub(crate) fn smlabb(a: i32, b: i32, c: i32) -> i32 {
    a.wrapping_add(smulbb(b, c))
}

pub(crate) fn smmul(a: i32, b: i32) -> i32 {
    ((i64::from(a) * i64::from(b)) >> 32) as i32
}

pub(crate) fn rshift_round(a: i32, s: u32) -> i32 {
    if s == 1 { (a >> 1) + (a & 1) } else { ((a >> (s - 1)) + 1) >> 1 }
}

pub(crate) fn rshift_round64(a: i64, s: u32) -> i64 {
    if s == 1 { (a >> 1) + (a & 1) } else { ((a >> (s - 1)) + 1) >> 1 }
}

pub(crate) fn sat16(a: i32) -> i32 {
    a.clamp(-32768, 32767)
}

pub(crate) fn add_sat32(a: i32, b: i32) -> i32 {
    a.saturating_add(b)
}

pub(crate) fn lshift_sat32(a: i32, s: u32) -> i32 {
    let v = i64::from(a) << s;
    v.clamp(i64::from(i32::MIN), i64::from(i32::MAX)) as i32
}

pub(crate) fn clz32(a: i32) -> i32 {
    (a as u32).leading_zeros() as i32
}

pub(crate) fn div32_16(a: i32, b: i32) -> i32 {
    a / i32::from(b as i16)
}

pub(crate) fn inverse32_var_q(b32: i32, q_res: i32) -> i32 {
    let b_headrm = clz32(b32.abs()) - 1;
    let b32_nrm = b32 << b_headrm;
    let b32_inv = div32_16(i32::MAX >> 2, b32_nrm >> 16);
    let mut result = b32_inv << 16;
    let err_q32 = ((1 << 29) - smulwb(b32_nrm, b32_inv)) << 3;
    result = smlaww(result, err_q32, b32_inv);
    let lshift = 61 - b_headrm - q_res;
    if lshift <= 0 {
        lshift_sat32(result, (-lshift) as u32)
    } else if lshift < 32 {
        result >> lshift
    } else {
        0
    }
}

pub(crate) fn div32_var_q(a32: i32, b32: i32, q_res: i32) -> i32 {
    let a_headrm = clz32(a32.abs()) - 1;
    let a32_nrm = a32 << a_headrm;
    let b_headrm = clz32(b32.abs()) - 1;
    let b32_nrm = b32 << b_headrm;
    let b32_inv = div32_16(i32::MAX >> 2, b32_nrm >> 16);
    let mut result = smulwb(a32_nrm, b32_inv);
    let a32_nrm = a32_nrm.wrapping_sub(smmul(b32_nrm, result).wrapping_shl(3));
    result = smlawb(result, a32_nrm, b32_inv);
    let lshift = 29 + a_headrm - b_headrm - q_res;
    if lshift < 0 {
        lshift_sat32(result, (-lshift) as u32)
    } else if lshift < 32 {
        result >> lshift
    } else {
        0
    }
}

pub(crate) fn log2lin(in_log_q7: i32) -> i32 {
    if in_log_q7 < 0 {
        return 0;
    }
    if in_log_q7 >= 3967 {
        return i32::MAX;
    }
    let mut out = 1i32 << (in_log_q7 >> 7);
    let frac = in_log_q7 & 0x7F;
    let poly = smlawb(frac, smulbb(frac, 128 - frac), -174);
    if in_log_q7 < 2048 {
        out = out.wrapping_add(out.wrapping_mul(poly) >> 7);
    } else {
        out = out.wrapping_add((out >> 7).wrapping_mul(poly));
    }
    out
}
