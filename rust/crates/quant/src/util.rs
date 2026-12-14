//! Helpers shared by the quant modules: Python string formats (`format(x, ",.2f")`, `:g`), small dense
//! linear algebra that behaves like numpy's SVD-based `lstsq`/`pinv`, numpy-style dots and reductions.

use dcore::num::np_sum;

/// A daily bar (`{"day", "open", "high", "low", "close", "vix_close", "source"}` in Python).
pub type Bar = dcore::trained::HistoryBar;

/// An insertion-ordered map keyed by day (Python dict).
pub type DayMap<V> = indexmap::IndexMap<String, V>;

/// The first ten characters of a day string (`str(day)[:10]`).
pub fn day10(day: &str) -> &str {
    match day.char_indices().nth(10) {
        Some((i, _)) => &day[..i],
        None => day,
    }
}

/// A bar from plain numbers (no VIX, no source): handy in tests and tools.
/// Every bar's prices (FNV-1a over their bits), for caches keyed on a history: Python keys them by the list's
/// identity, which a pointer cannot stand in for (a freed history's address is reused by the next one, and two
/// practice markets started at the same spot end on the same day and close).
pub fn bars_fingerprint(bars: &[Bar]) -> u64 {
    let mut h: u64 = 0xcbf2_9ce4_8422_2325;
    for b in bars {
        for x in [b.open, b.high, b.low, b.close, b.vix_close.unwrap_or(f64::NAN)] {
            h ^= x.to_bits();
            h = h.wrapping_mul(0x0000_0100_0000_01b3);
        }
    }
    h
}

pub fn bar(day: &str, open: f64, high: f64, low: f64, close: f64, vix_close: Option<f64>) -> Bar {
    Bar { day: day.to_string(), open, high, low, close, vix_close, source: String::new() }
}

// ------------------------------------------------------------------------------------------------
// Python number formatting
// ------------------------------------------------------------------------------------------------

fn group_thousands(int_part: &str) -> String {
    let bytes = int_part.as_bytes();
    let mut out = String::with_capacity(int_part.len() + int_part.len() / 3);
    for (i, &c) in bytes.iter().enumerate() {
        if i > 0 && (bytes.len() - i) % 3 == 0 {
            out.push(',');
        }
        out.push(c as char);
    }
    out
}

/// `format(x, spec)` for the fixed-point specs the desk uses: `[+][,].Nf`.
pub fn fmt_f(x: f64, decimals: usize, plus: bool, comma: bool) -> String {
    let sign = if x.is_sign_negative() && !x.is_nan() {
        "-"
    } else if plus {
        "+"
    } else {
        ""
    };
    if x.is_nan() {
        return format!("{sign}nan");
    }
    if x.is_infinite() {
        return format!("{sign}inf");
    }
    let body = format!("{:.*}", decimals, x.abs());
    let body = if comma {
        match body.split_once('.') {
            Some((i, f)) => format!("{}.{}", group_thousands(i), f),
            None => group_thousands(&body),
        }
    } else {
        body
    };
    format!("{sign}{body}")
}

/// `format(x, ".N%")`.
pub fn fmt_pct(x: f64, decimals: usize) -> String {
    format!("{}%", fmt_f(x * 100.0, decimals, false, false))
}

/// `format(x, "g")`: six significant digits, trailing zeros dropped.
pub fn fmt_g(x: f64) -> String {
    if x.is_nan() {
        return "nan".into();
    }
    if x.is_infinite() {
        return if x > 0.0 { "inf".into() } else { "-inf".into() };
    }
    if x == 0.0 {
        return if x.is_sign_negative() { "-0".into() } else { "0".into() };
    }
    let e = format!("{:.5e}", x);
    let (mant, exp) = e.split_once('e').unwrap();
    let exp: i32 = exp.parse().unwrap();
    if (-4..6).contains(&exp) {
        let decimals = (5 - exp).max(0) as usize;
        let s = format!("{:.*}", decimals, x);
        strip_zeros(&s)
    } else {
        let m = strip_zeros(mant);
        let es = if exp < 0 { format!("-{:02}", -exp) } else { format!("+{:02}", exp) };
        format!("{m}e{es}")
    }
}

fn strip_zeros(s: &str) -> String {
    if s.contains('.') {
        s.trim_end_matches('0').trim_end_matches('.').to_string()
    } else {
        s.to_string()
    }
}

// ------------------------------------------------------------------------------------------------
// Numerics
// ------------------------------------------------------------------------------------------------

/// `np.dot`/`@` of two short float vectors: OpenBLAS adds the products one by one with fused
/// multiply-adds below its 16-element block, which is what this does.
pub fn dot_small(a: &[f64], b: &[f64]) -> f64 {
    let mut s = 0.0f64;
    for (x, y) in a.iter().zip(b) {
        s = y.mul_add(*x, s);
    }
    s
}

/// `np.max(a)` with NaN propagation (empty gives -inf here; callers never pass empty).
pub fn np_max(a: &[f64]) -> f64 {
    let mut m = f64::NEG_INFINITY;
    for &x in a {
        if x.is_nan() {
            return f64::NAN;
        }
        if x > m {
            m = x;
        }
    }
    m
}

/// `np.nansum(a)`: NaN counts as zero, pairwise summation.
pub fn np_nansum(a: &[f64]) -> f64 {
    let v: Vec<f64> = a.iter().map(|&x| if x.is_nan() { 0.0 } else { x }).collect();
    np_sum(&v)
}

/// Python `max(iterable)` of floats: the first maximal one under `>`.
pub fn py_max_iter<I: IntoIterator<Item = f64>>(it: I) -> Option<f64> {
    let mut best: Option<f64> = None;
    for x in it {
        best = Some(match best {
            None => x,
            Some(b) => dcore::num::py_max(b, x),
        });
    }
    best
}

/// Python `min(iterable)` of floats.
pub fn py_min_iter<I: IntoIterator<Item = f64>>(it: I) -> Option<f64> {
    let mut best: Option<f64> = None;
    for x in it {
        best = Some(match best {
            None => x,
            Some(b) => dcore::num::py_min(b, x),
        });
    }
    best
}

/// Indices that sort `a` the way `np.argsort` does on short arrays (stable, NaN last).
pub fn argsort(a: &[f64]) -> Vec<usize> {
    let mut idx: Vec<usize> = (0..a.len()).collect();
    idx.sort_by(|&i, &j| {
        let (x, y) = (a[i], a[j]);
        match (x.is_nan(), y.is_nan()) {
            (true, true) => std::cmp::Ordering::Equal,
            (true, false) => std::cmp::Ordering::Greater,
            (false, true) => std::cmp::Ordering::Less,
            _ => x.partial_cmp(&y).unwrap(),
        }
    });
    idx
}

/// Thin singular value decomposition of a row-major `m x n` matrix (m >= n) by one-sided Jacobi:
/// returns (U columns scaled by sigma, row-major m x n), sigma (n), V (row-major n x n).
fn jacobi_svd(a: &[f64], m: usize, n: usize) -> (Vec<f64>, Vec<f64>, Vec<f64>) {
    let mut u = a.to_vec();
    let mut v = vec![0.0; n * n];
    for i in 0..n {
        v[i * n + i] = 1.0;
    }
    for _sweep in 0..80 {
        let mut rotated = false;
        for p in 0..n {
            for q in p + 1..n {
                let (mut alpha, mut beta, mut gamma) = (0.0, 0.0, 0.0);
                for i in 0..m {
                    let up = u[i * n + p];
                    let uq = u[i * n + q];
                    alpha += up * up;
                    beta += uq * uq;
                    gamma += up * uq;
                }
                if gamma == 0.0 || gamma.abs() <= 1e-17 * (alpha * beta).sqrt() {
                    continue;
                }
                rotated = true;
                let zeta = (beta - alpha) / (2.0 * gamma);
                let t = zeta.signum() / (zeta.abs() + (1.0 + zeta * zeta).sqrt());
                let c = 1.0 / (1.0 + t * t).sqrt();
                let s = c * t;
                for i in 0..m {
                    let up = u[i * n + p];
                    let uq = u[i * n + q];
                    u[i * n + p] = c * up - s * uq;
                    u[i * n + q] = s * up + c * uq;
                }
                for i in 0..n {
                    let vp = v[i * n + p];
                    let vq = v[i * n + q];
                    v[i * n + p] = c * vp - s * vq;
                    v[i * n + q] = s * vp + c * vq;
                }
            }
        }
        if !rotated {
            break;
        }
    }
    let sigma: Vec<f64> = (0..n).map(|j| (0..m).map(|i| u[i * n + j] * u[i * n + j]).sum::<f64>().sqrt()).collect();
    (u, sigma, v)
}

/// Least squares like `np.linalg.lstsq(a, b, rcond)`: the minimum-norm solution with singular values at or
/// below `rcond * max(sigma)` treated as zero (`rcond=None` is `eps * max(m, n)`). `a` is row-major m x n.
pub fn lstsq(a: &[f64], m: usize, n: usize, b: &[f64], rcond: Option<f64>) -> Vec<f64> {
    if m < n {
        // Underdetermined: x = A^T (A A^T)^+ b via the SVD of A^T.
        let mut at = vec![0.0; n * m];
        for i in 0..m {
            for j in 0..n {
                at[j * m + i] = a[i * n + j];
            }
        }
        let (u, sigma, v) = jacobi_svd(&at, n, m);
        let rc = rcond.unwrap_or(f64::EPSILON * n.max(m) as f64);
        let smax = sigma.iter().cloned().fold(0.0, f64::max);
        let mut x = vec![0.0; n];
        for j in 0..m {
            if sigma[j] > rc * smax && sigma[j] > 0.0 {
                // A = V S U^T: x = U S^-1 V^T b
                let vb: f64 = (0..m).map(|i| v[i * m + j] * b[i]).sum();
                let coef = vb / (sigma[j] * sigma[j]);
                for i in 0..n {
                    x[i] += coef * u[i * m + j];
                }
            }
        }
        return x;
    }
    let (u, sigma, v) = jacobi_svd(a, m, n);
    let rc = rcond.unwrap_or(f64::EPSILON * m.max(n) as f64);
    let smax = sigma.iter().cloned().fold(0.0, f64::max);
    let mut x = vec![0.0; n];
    for j in 0..n {
        if sigma[j] > rc * smax && sigma[j] > 0.0 {
            let ub: f64 = (0..m).map(|i| u[i * n + j] * b[i]).sum();
            let coef = ub / (sigma[j] * sigma[j]);
            for i in 0..n {
                x[i] += coef * v[i * n + j];
            }
        }
    }
    x
}

/// `np.linalg.pinv(a)` of a square row-major n x n matrix (cutoff 1e-15 * max singular value).
pub fn pinv(a: &[f64], n: usize) -> Vec<f64> {
    let (u, sigma, v) = jacobi_svd(a, n, n);
    let smax = sigma.iter().cloned().fold(0.0, f64::max);
    let mut out = vec![0.0; n * n];
    for k in 0..n {
        if sigma[k] > 1e-15 * smax && sigma[k] > 0.0 {
            let s2 = sigma[k] * sigma[k];
            for i in 0..n {
                for j in 0..n {
                    // pinv = V S^-1 U^T, with u holding U * S.
                    out[i * n + j] += v[i * n + k] * u[j * n + k] / s2;
                }
            }
        }
    }
    out
}

/// Row-major matrix product (sequential sums).
pub fn matmul(a: &[f64], m: usize, k: usize, b: &[f64], n: usize) -> Vec<f64> {
    let mut out = vec![0.0; m * n];
    for i in 0..m {
        for j in 0..n {
            let mut s = 0.0;
            for t in 0..k {
                s += a[i * k + t] * b[t * n + j];
            }
            out[i * n + j] = s;
        }
    }
    out
}

/// `np.polyfit(x, y, deg, w=w)` (highest power first): numpy's weighting, column scaling and SVD least squares.
pub fn polyfit(x: &[f64], y: &[f64], deg: usize, w: Option<&[f64]>) -> Vec<f64> {
    let rows = x.len();
    let cols = deg + 1;
    let mut lhs = vec![0.0; rows * cols];
    for (i, &xi) in x.iter().enumerate() {
        // np.vander: x**(deg-j) by repeated multiplication.
        let mut p = 1.0;
        for j in (0..cols).rev() {
            lhs[i * cols + j] = p;
            p *= xi;
        }
    }
    let mut rhs = y.to_vec();
    if let Some(w) = w {
        for i in 0..rows {
            for j in 0..cols {
                lhs[i * cols + j] *= w[i];
            }
            rhs[i] *= w[i];
        }
    }
    let mut scale = vec![0.0; cols];
    for j in 0..cols {
        let mut s = 0.0;
        for i in 0..rows {
            s += lhs[i * cols + j] * lhs[i * cols + j];
        }
        scale[j] = s.sqrt();
    }
    for i in 0..rows {
        for j in 0..cols {
            lhs[i * cols + j] /= scale[j];
        }
    }
    let c = lstsq(&lhs, rows, cols, &rhs, Some(rows as f64 * f64::EPSILON));
    c.iter().zip(&scale).map(|(c, s)| c / s).collect()
}

/// numpy's `random_bounded_uint64(bitgen, 0, rng, 0, false)`: a value in `0..=rng` (Lemire's method on the
/// bit generator's own 32-bit stream below 2^32, which keeps the spare half of a 64-bit draw).
pub fn bounded_u64(rng: &mut dcore::pyrand::NpRng, max: u64) -> u64 {
    if max == 0 {
        return 0;
    }
    if max <= 0xFFFF_FFFF {
        if max == 0xFFFF_FFFF {
            return rng.next_u32() as u64;
        }
        let excl = max + 1;
        let mut m = rng.next_u32() as u64 * excl;
        let mut leftover = m & 0xFFFF_FFFF;
        if leftover < excl {
            let threshold = (0xFFFF_FFFFu64 - max) % excl;
            while leftover < threshold {
                m = rng.next_u32() as u64 * excl;
                leftover = m & 0xFFFF_FFFF;
            }
        }
        return m >> 32;
    }
    if max == u64::MAX {
        return rng.next_u64();
    }
    let excl = max + 1;
    let mut m = rng.next_u64() as u128 * excl as u128;
    let mut leftover = m as u64;
    if leftover < excl {
        let threshold = (u64::MAX - max) % excl;
        while leftover < threshold {
            m = rng.next_u64() as u128 * excl as u128;
            leftover = m as u64;
        }
    }
    (m >> 64) as u64
}

/// `np.random.default_rng(...).choice(pop_size, size, replace=False)`: Floyd's algorithm (a tail shuffle for
/// populations over 10000 when the sample is more than a fiftieth of them), then a shuffle of the sample.
pub fn choice_without_replacement(rng: &mut dcore::pyrand::NpRng, pop_size: usize, size: usize) -> Vec<usize> {
    assert!(size <= pop_size, "Cannot take a larger sample than population when replace=False");
    let mut out: Vec<usize>;
    if pop_size > 10000 && size > pop_size / 50 {
        let mut idx: Vec<usize> = (0..pop_size).collect();
        let first = (pop_size - size).max(1);
        for i in (first..pop_size).rev() {
            let j = bounded_u64(rng, i as u64) as usize;
            idx.swap(i, j);
        }
        out = idx[pop_size - size..].to_vec();
    } else {
        out = Vec::with_capacity(size);
        let mut seen = std::collections::HashSet::with_capacity(size * 2);
        for j in pop_size - size..pop_size {
            let val = bounded_u64(rng, j as u64) as usize;
            let pick = if seen.insert(val) { val } else { seen.insert(j); j };
            out.push(pick);
        }
    }
    for i in (1..size).rev() {
        let j = bounded_u64(rng, i as u64) as usize;
        out.swap(i, j);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn formats_like_python() {
        assert_eq!(fmt_g(24000.0), "24000");
        assert_eq!(fmt_g(24000.5), "24000.5");
        assert_eq!(fmt_g(0.5), "0.5");
        assert_eq!(fmt_g(3.0), "3");
        assert_eq!(fmt_g(1234567.0), "1.23457e+06");
        assert_eq!(fmt_g(0.0001), "0.0001");
        assert_eq!(fmt_g(0.00001), "1e-05");
        assert_eq!(fmt_f(24030.0, 2, false, true), "24,030.00");
        assert_eq!(fmt_f(-230.0, 1, true, true), "-230.0");
        assert_eq!(fmt_f(70.0, 1, true, true), "+70.0");
        assert_eq!(fmt_f(1234567.891, 0, false, true), "1,234,568");
        assert_eq!(fmt_pct(0.5, 0), "50%");
    }

    #[test]
    fn lstsq_exact_fit() {
        let a = [1.0, 0.0, 1.0, 1.0, 1.0, 2.0, 1.0, 3.0];
        let b = [1.0, 3.0, 5.0, 7.0];
        let x = lstsq(&a, 4, 2, &b, None);
        assert!((x[0] - 1.0).abs() < 1e-12 && (x[1] - 2.0).abs() < 1e-12);
        let p = pinv(&[2.0, 0.0, 0.0, 4.0], 2);
        assert!((p[0] - 0.5).abs() < 1e-15 && (p[3] - 0.25).abs() < 1e-15);
    }
}
