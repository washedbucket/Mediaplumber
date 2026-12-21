//! Inverse transforms with the exact integer rounding the format requires: DCT of 4 to 32 points, ADST of 4 to 16 points, and the Walsh transform of lossless frames. The DCTs are built recursively from the half size transform plus their own odd half.

const C: [i64; 32] = [
    16384, 16364, 16305, 16207, 16069, 15893, 15679, 15426, 15137, 14811, 14449, 14053, 13623, 13160, 12665, 12140,
    11585, 11003, 10394, 9760, 9102, 8423, 7723, 7005, 6270, 5520, 4756, 3981, 3196, 2404, 1606, 804,
];
const S: [i64; 4] = [5283, 9929, 13377, 15212];

#[inline]
fn r(v: i64) -> i64 {
    (v + (1 << 13)) >> 14
}

#[inline]
fn turn(a: i64, ca: usize, b: i64, cb: usize) -> (i64, i64) {
    (r(a * C[ca] - b * C[cb]), r(a * C[cb] + b * C[ca]))
}

fn combine(even: &[i64], odd: &[i64], out: &mut [i64]) {
    let n = out.len();
    for i in 0..n / 2 {
        out[i] = even[i] + odd[n / 2 - 1 - i];
        out[n - 1 - i] = even[i] - odd[n / 2 - 1 - i];
    }
}

fn halve<const N: usize>(input: &[i64]) -> [i64; N] {
    std::array::from_fn(|i| input[2 * i])
}

fn dct4(x: &[i64], out: &mut [i64]) {
    let a = r((x[0] + x[2]) * C[16]);
    let b = r((x[0] - x[2]) * C[16]);
    let (c, d) = turn(x[1], 24, x[3], 8);
    out.copy_from_slice(&[a + d, b + c, b - c, a - d]);
}

fn dct8(x: &[i64], out: &mut [i64]) {
    let mut even = [0; 4];
    dct4(&halve::<4>(x), &mut even);
    let (a4, a7) = turn(x[1], 28, x[7], 4);
    let (a5, a6) = turn(x[5], 12, x[3], 20);
    let (b4, b5, b6, b7) = (a4 + a5, a4 - a5, a7 - a6, a6 + a7);
    let odd = [b4, r((b6 - b5) * C[16]), r((b5 + b6) * C[16]), b7];
    combine(&even, &odd, out);
}

fn dct16(x: &[i64], out: &mut [i64]) {
    let mut even = [0; 8];
    dct8(&halve::<8>(x), &mut even);
    let (a8, a15) = turn(x[1], 30, x[15], 2);
    let (a9, a14) = turn(x[9], 14, x[7], 18);
    let (a10, a13) = turn(x[5], 22, x[11], 10);
    let (a11, a12) = turn(x[13], 6, x[3], 26);
    let (b8, b9, b10, b11) = (a8 + a9, a8 - a9, a11 - a10, a10 + a11);
    let (b12, b13, b14, b15) = (a12 + a13, a12 - a13, a15 - a14, a14 + a15);
    let c9 = r(-b9 * C[8] + b14 * C[24]);
    let c14 = r(b9 * C[24] + b14 * C[8]);
    let c10 = r(-b10 * C[24] - b13 * C[8]);
    let c13 = r(-b10 * C[8] + b13 * C[24]);
    let (d8, d9, d10, d11) = (b8 + b11, c9 + c10, c9 - c10, b8 - b11);
    let (d12, d13, d14, d15) = (b15 - b12, c14 - c13, c13 + c14, b12 + b15);
    let odd = [
        d8,
        d9,
        r((d13 - d10) * C[16]),
        r((d12 - d11) * C[16]),
        r((d11 + d12) * C[16]),
        r((d10 + d13) * C[16]),
        d14,
        d15,
    ];
    combine(&even, &odd, out);
}

fn dct32(x: &[i64], out: &mut [i64]) {
    let mut even = [0; 16];
    dct16(&halve::<16>(x), &mut even);
    let mut s = [0i64; 32];
    for (low, a, ca, b, cb) in [
        (16, 1, 31, 31, 1),
        (17, 17, 15, 15, 17),
        (18, 9, 23, 23, 9),
        (19, 25, 7, 7, 25),
        (20, 5, 27, 27, 5),
        (21, 21, 11, 11, 21),
        (22, 13, 19, 19, 13),
        (23, 29, 3, 3, 29),
    ] {
        (s[low], s[47 - low]) = turn(x[a], ca, x[b], cb);
    }
    let mut t = s;
    for i in (16..32).step_by(4) {
        t[i] = s[i] + s[i + 1];
        t[i + 1] = s[i] - s[i + 1];
        t[i + 2] = s[i + 3] - s[i + 2];
        t[i + 3] = s[i + 2] + s[i + 3];
    }
    let m = |a: i64, ca: i64, b: i64, cb: i64| r(a * ca + b * cb);
    let mut u = t;
    u[17] = m(t[17], -C[4], t[30], C[28]);
    u[30] = m(t[17], C[28], t[30], C[4]);
    u[18] = m(t[18], -C[28], t[29], -C[4]);
    u[29] = m(t[18], -C[4], t[29], C[28]);
    u[21] = m(t[21], -C[20], t[26], C[12]);
    u[26] = m(t[21], C[12], t[26], C[20]);
    u[22] = m(t[22], -C[12], t[25], -C[20]);
    u[25] = m(t[22], -C[20], t[25], C[12]);
    let mut v = u;
    for base in [16, 24] {
        v[base] = u[base] + u[base + 3];
        v[base + 1] = u[base + 1] + u[base + 2];
        v[base + 2] = u[base + 1] - u[base + 2];
        v[base + 3] = u[base] - u[base + 3];
    }
    for base in [20, 28] {
        v[base] = u[base + 3] - u[base];
        v[base + 1] = u[base + 2] - u[base + 1];
        v[base + 2] = u[base + 1] + u[base + 2];
        v[base + 3] = u[base] + u[base + 3];
    }
    let mut w = v;
    for (a, b) in [(18, 29), (19, 28)] {
        w[a] = m(v[a], -C[8], v[b], C[24]);
        w[b] = m(v[a], C[24], v[b], C[8]);
    }
    for (a, b) in [(20, 27), (21, 26)] {
        w[a] = m(v[a], -C[24], v[b], -C[8]);
        w[b] = m(v[a], -C[8], v[b], C[24]);
    }
    let mut y = w;
    for i in 0..4 {
        y[16 + i] = w[16 + i] + w[23 - i];
        y[23 - i] = w[16 + i] - w[23 - i];
        y[24 + i] = w[31 - i] - w[24 + i];
        y[31 - i] = w[31 - i] + w[24 + i];
    }
    let mut z = y;
    for a in 20..24 {
        let b = 47 - a;
        z[a] = r((y[b] - y[a]) * C[16]);
        z[b] = r((y[a] + y[b]) * C[16]);
    }
    combine(&even, &z[16..], out);
}

fn adst4(x: &[i64], out: &mut [i64]) {
    let (a, b, c, d) = (x[0], x[1], x[2], x[3]);
    let s0 = S[0] * a + S[3] * c + S[1] * d;
    let s1 = S[1] * a - S[0] * c - S[3] * d;
    let s3 = S[2] * b;
    let s2 = S[2] * (a - c + d);
    out.copy_from_slice(&[r(s0 + s3), r(s1 + s3), r(s2), r(s0 + s1 - s3)]);
}

fn adst8(x: &[i64], out: &mut [i64]) {
    let order = [x[7], x[0], x[5], x[2], x[3], x[4], x[1], x[6]];
    let mut s = [0i64; 8];
    for i in 0..4 {
        let (a, b) = (order[2 * i], order[2 * i + 1]);
        let c = 2 + 8 * i;
        s[2 * i] = C[c] * a + C[32 - c] * b;
        s[2 * i + 1] = C[32 - c] * a - C[c] * b;
    }
    let mut v = [0i64; 8];
    for i in 0..4 {
        v[i] = r(s[i] + s[i + 4]);
        v[i + 4] = r(s[i] - s[i + 4]);
    }
    let s4 = C[8] * v[4] + C[24] * v[5];
    let s5 = C[24] * v[4] - C[8] * v[5];
    let s6 = -C[24] * v[6] + C[8] * v[7];
    let s7 = C[8] * v[6] + C[24] * v[7];
    let (x0, x1, x2, x3) = (v[0] + v[2], v[1] + v[3], v[0] - v[2], v[1] - v[3]);
    let (x4, x5, x6, x7) = (r(s4 + s6), r(s5 + s7), r(s4 - s6), r(s5 - s7));
    let y2 = r(C[16] * (x2 + x3));
    let y3 = r(C[16] * (x2 - x3));
    let y6 = r(C[16] * (x6 + x7));
    let y7 = r(C[16] * (x6 - x7));
    out.copy_from_slice(&[x0, -x4, y6, -y2, y3, -y7, x5, -x1]);
}

fn adst16(input: &[i64], out: &mut [i64]) {
    let mut s = [0i64; 16];
    for i in 0..8 {
        let (a, b) = (input[15 - 2 * i], input[2 * i]);
        let c = 1 + 4 * i;
        s[2 * i] = a * C[c] + b * C[32 - c];
        s[2 * i + 1] = a * C[32 - c] - b * C[c];
    }
    let mut x = [0i64; 16];
    for i in 0..8 {
        x[i] = r(s[i] + s[i + 8]);
        x[i + 8] = r(s[i] - s[i + 8]);
    }
    let mut s = x;
    s[8] = x[8] * C[4] + x[9] * C[28];
    s[9] = x[8] * C[28] - x[9] * C[4];
    s[10] = x[10] * C[20] + x[11] * C[12];
    s[11] = x[10] * C[12] - x[11] * C[20];
    s[12] = -x[12] * C[28] + x[13] * C[4];
    s[13] = x[12] * C[4] + x[13] * C[28];
    s[14] = -x[14] * C[12] + x[15] * C[20];
    s[15] = x[14] * C[20] + x[15] * C[12];
    for i in 0..4 {
        x[i] = s[i] + s[i + 4];
        x[i + 4] = s[i] - s[i + 4];
        x[i + 8] = r(s[i + 8] + s[i + 12]);
        x[i + 12] = r(s[i + 8] - s[i + 12]);
    }
    let mut s = x;
    for base in [4, 12] {
        s[base] = x[base] * C[8] + x[base + 1] * C[24];
        s[base + 1] = x[base] * C[24] - x[base + 1] * C[8];
        s[base + 2] = -x[base + 2] * C[24] + x[base + 3] * C[8];
        s[base + 3] = x[base + 2] * C[8] + x[base + 3] * C[24];
    }
    for base in [0, 8] {
        x[base] = s[base] + s[base + 2];
        x[base + 1] = s[base + 1] + s[base + 3];
        x[base + 2] = s[base] - s[base + 2];
        x[base + 3] = s[base + 1] - s[base + 3];
        x[base + 4] = r(s[base + 4] + s[base + 6]);
        x[base + 5] = r(s[base + 5] + s[base + 7]);
        x[base + 6] = r(s[base + 4] - s[base + 6]);
        x[base + 7] = r(s[base + 5] - s[base + 7]);
    }
    let y2 = r(-C[16] * (x[2] + x[3]));
    let y3 = r(C[16] * (x[2] - x[3]));
    let y6 = r(C[16] * (x[6] + x[7]));
    let y7 = r(C[16] * (x[7] - x[6]));
    let y10 = r(C[16] * (x[10] + x[11]));
    let y11 = r(C[16] * (x[11] - x[10]));
    let y14 = r(-C[16] * (x[14] + x[15]));
    let y15 = r(C[16] * (x[14] - x[15]));
    out.copy_from_slice(&[x[0], -x[8], x[12], -x[4], y6, y14, y10, y2, y3, y11, y15, y7, x[5], -x[13], x[9], -x[1]]);
}

fn walsh(v: [i64; 4]) -> [i64; 4] {
    let [mut a, mut c, mut d, mut b] = v;
    a += c;
    d -= b;
    let e = (a - d) >> 1;
    b = e - b;
    c = e - c;
    a -= b;
    d += c;
    [a, b, c, d]
}

fn store(target: &mut [u16], at: usize, delta: i64, top: i64) {
    target[at] = (i64::from(target[at]) + delta).clamp(0, top) as u16;
}

#[allow(clippy::too_many_arguments)]
pub fn add(
    coefficients: &mut [i32; 1024],
    target: &mut [u16],
    stride: usize,
    tx: usize,
    kind: usize,
    lossless: bool,
    depth: u8,
) {
    let n = 4usize << tx;
    let top = (1i64 << depth) - 1;
    if lossless {
        let mut rows = [[0i64; 4]; 4];
        for (i, row) in rows.iter_mut().enumerate() {
            *row = walsh(std::array::from_fn(|j| i64::from(coefficients[i * 4 + j]) >> 2));
        }
        #[allow(clippy::needless_range_loop)]
        for j in 0..4 {
            let column = walsh(std::array::from_fn(|i| rows[i][j]));
            for (i, &v) in column.iter().enumerate() {
                store(target, i * stride + j, v, top);
            }
        }
        coefficients[..16].fill(0);
        return;
    }
    let pick = |adst: bool| -> fn(&[i64], &mut [i64]) {
        match (tx, adst) {
            (0, false) => dct4,
            (1, false) => dct8,
            (2, false) => dct16,
            (0, true) => adst4,
            (1, true) => adst8,
            (2, true) => adst16,
            _ => dct32,
        }
    };
    let (columns, rows) = (pick(kind == 1 || kind == 3), pick(kind == 2 || kind == 3));
    let mut middle = [0i64; 1024];
    let mut line = [0i64; 32];
    for i in 0..n {
        let source = &coefficients[i * n..(i + 1) * n];
        if source.iter().all(|&v| v == 0) {
            continue;
        }
        for (to, &from) in line.iter_mut().zip(source) {
            *to = i64::from(from);
        }
        rows(&line[..n], &mut middle[i * n..(i + 1) * n]);
    }
    let shift = [4, 5, 6, 6][tx];
    let mut result = [0i64; 32];
    for j in 0..n {
        for i in 0..n {
            line[i] = middle[i * n + j];
        }
        columns(&line[..n], &mut result[..n]);
        #[allow(clippy::needless_range_loop)]
        for i in 0..n {
            store(target, i * stride + j, (result[i] + (1 << (shift - 1))) >> shift, top);
        }
    }
    coefficients[..n * n].fill(0);
}
