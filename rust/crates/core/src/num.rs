//! Numeric helpers that give the same answers as the Python desk: CPython's `round` and `sum`, and the numpy
//! reductions the desk uses (`np.sum`/`np.mean` pairwise summation, `median`, `quantile`, `std`, `interp`,
//! `linspace`, `polyfit`, `searchsorted`).
//!
//! Rule of thumb when porting: Python's built-in `sum(...)` of floats -> [`py_sum`]; `np.sum`/`np.mean`/
//! `arr.mean()` -> [`np_sum`]/[`np_mean`]; `round(x, n)` -> [`py_round`]; `round(x)` -> [`py_round0`].

/// CPython's `round(x, ndigits)` for floats: correctly rounded, ties to even on the exact binary value.
pub fn py_round(x: f64, ndigits: i32) -> f64 {
    if !x.is_finite() {
        return x;
    }
    if ndigits > 22 {
        return x;
    }
    if ndigits >= 0 {
        let p = POW10[ndigits as usize];
        let y = x * p;
        if y.abs() < 4.0e15 {
            let frac = (y - y.trunc()).abs();
            // Far enough from a tie that the inexact multiply cannot change the rounding.
            if (frac - 0.5).abs() > 1e-6 {
                let k = y.round();
                let r = k / p;
                return if r == 0.0 { 0.0f64.copysign(x) } else { r };
            }
        } else {
            return x;
        }
        let s = format!("{:.*}", ndigits as usize, x);
        return s.parse::<f64>().unwrap_or(x);
    }
    // Negative ndigits: round to tens, hundreds, ... (ties to even on the exact value).
    let p = POW10[(-ndigits) as usize];
    let y = x / p;
    let k = y.round_ties_even();
    let r = k * p;
    if r == 0.0 {
        0.0f64.copysign(x)
    } else {
        r
    }
}

/// CPython's `round(x)` (no digits): nearest integer, ties to even.
pub fn py_round0(x: f64) -> f64 {
    x.round_ties_even()
}

/// `int(round(x))` as an integer.
pub fn py_round_int(x: f64) -> i64 {
    x.round_ties_even() as i64
}

const POW10: [f64; 23] = [
    1e0, 1e1, 1e2, 1e3, 1e4, 1e5, 1e6, 1e7, 1e8, 1e9, 1e10, 1e11, 1e12, 1e13, 1e14, 1e15, 1e16, 1e17, 1e18, 1e19,
    1e20, 1e21, 1e22,
];

/// CPython 3.12+ built-in `sum()` of floats (Neumaier compensated summation), starting from 0.
pub fn py_sum<I: IntoIterator<Item = f64>>(items: I) -> f64 {
    let mut f = 0.0f64;
    let mut c = 0.0f64;
    for x in items {
        let t = f + x;
        if f.abs() >= x.abs() {
            c += (f - t) + x;
        } else {
            c += (x - t) + f;
        }
        f = t;
    }
    if c != 0.0 && c.is_finite() {
        f += c;
    }
    f
}

/// numpy's pairwise summation (`np.sum` of a contiguous float64 array).
pub fn np_sum(a: &[f64]) -> f64 {
    let n = a.len();
    if n < 8 {
        let mut res = -0.0f64;
        for &x in a {
            res += x;
        }
        return res;
    }
    if n <= 128 {
        let mut r = [a[0], a[1], a[2], a[3], a[4], a[5], a[6], a[7]];
        let mut i = 8;
        while i < n - (n % 8) {
            for j in 0..8 {
                r[j] += a[i + j];
            }
            i += 8;
        }
        let mut res = ((r[0] + r[1]) + (r[2] + r[3])) + ((r[4] + r[5]) + (r[6] + r[7]));
        while i < n {
            res += a[i];
            i += 1;
        }
        return res;
    }
    let mut n2 = n / 2;
    n2 -= n2 % 8;
    np_sum(&a[..n2]) + np_sum(&a[n2..])
}

/// `np.mean(a)` (NaN for an empty array, like numpy with its warning).
pub fn np_mean(a: &[f64]) -> f64 {
    if a.is_empty() {
        return f64::NAN;
    }
    np_sum(a) / a.len() as f64
}

/// `np.var(a, ddof=ddof)`.
pub fn np_var(a: &[f64], ddof: usize) -> f64 {
    let n = a.len();
    if n <= ddof {
        return f64::NAN;
    }
    let m = np_mean(a);
    let sq: Vec<f64> = a.iter().map(|&x| (x - m) * (x - m)).collect();
    np_sum(&sq) / (n - ddof) as f64
}

/// `np.std(a, ddof=ddof)`.
pub fn np_std(a: &[f64], ddof: usize) -> f64 {
    np_var(a, ddof).sqrt()
}

/// `np.nanmean`: mean of the finite-or-infinite non-NaN values.
pub fn np_nanmean(a: &[f64]) -> f64 {
    let v: Vec<f64> = a.iter().copied().filter(|x| !x.is_nan()).collect();
    np_mean(&v)
}

fn sorted(a: &[f64]) -> Vec<f64> {
    let mut v = a.to_vec();
    v.sort_by(|x, y| x.total_cmp(y));
    v
}

/// `np.median(a)` (NaN if any value is NaN, like numpy).
pub fn np_median(a: &[f64]) -> f64 {
    if a.is_empty() || a.iter().any(|x| x.is_nan()) {
        return f64::NAN;
    }
    let v = sorted(a);
    let n = v.len();
    if n % 2 == 1 {
        v[n / 2]
    } else {
        (v[n / 2 - 1] + v[n / 2]) / 2.0
    }
}

/// Python's `statistics.median`.
pub fn py_median(a: &[f64]) -> f64 {
    let v = sorted(a);
    let n = v.len();
    if n == 0 {
        return f64::NAN;
    }
    if n % 2 == 1 {
        v[n / 2]
    } else {
        (v[n / 2 - 1] + v[n / 2]) / 2.0
    }
}

fn lerp(a: f64, b: f64, t: f64) -> f64 {
    let diff = b - a;
    if t >= 0.5 {
        b - diff * (1.0 - t)
    } else {
        a + diff * t
    }
}

/// `np.quantile(a, q)` with the default linear method, on already sorted data.
pub fn quantile_sorted(v: &[f64], q: f64) -> f64 {
    let n = v.len();
    if n == 0 {
        return f64::NAN;
    }
    if v[n - 1].is_nan() {
        return f64::NAN;
    }
    let idx = (n - 1) as f64 * q;
    let lo = idx.floor();
    let gamma = idx - lo;
    let i = (lo as isize).clamp(0, n as isize - 1) as usize;
    let j = (i + 1).min(n - 1);
    lerp(v[i], v[j], gamma)
}

/// `np.quantile(a, q)` (linear method).
pub fn np_quantile(a: &[f64], q: f64) -> f64 {
    quantile_sorted(&sorted(a), q)
}

/// `np.quantile(a, [q...])`.
pub fn np_quantiles(a: &[f64], qs: &[f64]) -> Vec<f64> {
    let v = sorted(a);
    qs.iter().map(|&q| quantile_sorted(&v, q)).collect()
}

/// `np.percentile(a, p)`.
pub fn np_percentile(a: &[f64], p: f64) -> f64 {
    np_quantile(a, p / 100.0)
}

/// `np.nanquantile`.
pub fn np_nanquantile(a: &[f64], q: f64) -> f64 {
    let v: Vec<f64> = a.iter().copied().filter(|x| !x.is_nan()).collect();
    np_quantile(&v, q)
}

/// `np.interp(x, xp, fp)` (xp increasing; clamps to the end values).
pub fn np_interp(x: f64, xp: &[f64], fp: &[f64]) -> f64 {
    let n = xp.len();
    if n == 0 {
        return f64::NAN;
    }
    if x.is_nan() {
        return x;
    }
    if x <= xp[0] {
        return fp[0];
    }
    if x >= xp[n - 1] {
        return fp[n - 1];
    }
    let j = xp.partition_point(|&v| v <= x) - 1;
    if xp[j] == x {
        return fp[j];
    }
    let slope = (fp[j + 1] - fp[j]) / (xp[j + 1] - xp[j]);
    let mut r = slope * (x - xp[j]) + fp[j];
    if r.is_nan() {
        r = slope * (x - xp[j + 1]) + fp[j + 1];
        if r.is_nan() && fp[j] == fp[j + 1] {
            r = fp[j];
        }
    }
    r
}

/// `np.linspace(start, stop, num)` (endpoint included).
pub fn np_linspace(start: f64, stop: f64, num: usize) -> Vec<f64> {
    if num == 0 {
        return vec![];
    }
    if num == 1 {
        return vec![start];
    }
    let div = (num - 1) as f64;
    let delta = stop - start;
    let step = delta / div;
    let mut out: Vec<f64> = if step == 0.0 {
        (0..num).map(|i| start + (i as f64 / div) * delta).collect()
    } else {
        (0..num).map(|i| start + i as f64 * step).collect()
    };
    out[num - 1] = stop;
    out
}

/// `np.arange(start, stop, step)` for floats.
pub fn np_arange(start: f64, stop: f64, step: f64) -> Vec<f64> {
    let n = ((stop - start) / step).ceil();
    if !(n > 0.0) {
        return vec![];
    }
    (0..n as usize).map(|i| start + i as f64 * step).collect()
}

/// `np.searchsorted(a, v, side)`: `right=false` is side="left".
pub fn searchsorted(a: &[f64], v: f64, right: bool) -> usize {
    if right {
        a.partition_point(|&x| x <= v)
    } else {
        a.partition_point(|&x| x < v)
    }
}

/// `np.cumsum`.
pub fn np_cumsum(a: &[f64]) -> Vec<f64> {
    let mut acc = 0.0;
    a.iter()
        .map(|&x| {
            acc += x;
            acc
        })
        .collect()
}

/// `np.diff`.
pub fn np_diff(a: &[f64]) -> Vec<f64> {
    a.windows(2).map(|w| w[1] - w[0]).collect()
}

/// `np.polyval(p, x)` (highest power first, Horner like numpy).
pub fn np_polyval(p: &[f64], x: f64) -> f64 {
    let mut y = 0.0;
    for &c in p {
        y = y * x + c;
    }
    y
}

/// Least squares `min |A c - b|` by Householder QR (A is rows x cols, row-major). Returns None if rank-deficient.
pub fn lstsq(a: &[f64], rows: usize, cols: usize, b: &[f64]) -> Option<Vec<f64>> {
    if rows < cols || cols == 0 {
        return None;
    }
    let mut r = a.to_vec();
    let mut y = b.to_vec();
    for k in 0..cols {
        let mut norm = 0.0;
        for i in k..rows {
            norm += r[i * cols + k] * r[i * cols + k];
        }
        let norm = norm.sqrt();
        if norm == 0.0 {
            return None;
        }
        let alpha = if r[k * cols + k] > 0.0 { -norm } else { norm };
        let mut v: Vec<f64> = (k..rows).map(|i| r[i * cols + k]).collect();
        v[0] -= alpha;
        let vnorm2: f64 = v.iter().map(|x| x * x).sum();
        if vnorm2 == 0.0 {
            continue;
        }
        for j in k..cols {
            let mut dot = 0.0;
            for (t, i) in (k..rows).enumerate() {
                dot += v[t] * r[i * cols + j];
            }
            let f = 2.0 * dot / vnorm2;
            for (t, i) in (k..rows).enumerate() {
                r[i * cols + j] -= f * v[t];
            }
        }
        let mut dot = 0.0;
        for (t, i) in (k..rows).enumerate() {
            dot += v[t] * y[i];
        }
        let f = 2.0 * dot / vnorm2;
        for (t, i) in (k..rows).enumerate() {
            y[i] -= f * v[t];
        }
    }
    let mut c = vec![0.0; cols];
    for k in (0..cols).rev() {
        let mut s = y[k];
        for j in k + 1..cols {
            s -= r[k * cols + j] * c[j];
        }
        let d = r[k * cols + k];
        if d.abs() < 1e-300 {
            return None;
        }
        c[k] = s / d;
    }
    Some(c)
}

/// `np.polyfit(x, y, deg)` (highest power first), with numpy's column scaling.
pub fn np_polyfit(x: &[f64], y: &[f64], deg: usize) -> Option<Vec<f64>> {
    let rows = x.len();
    let cols = deg + 1;
    let mut a = vec![0.0; rows * cols];
    for (i, &xi) in x.iter().enumerate() {
        for j in 0..cols {
            a[i * cols + j] = xi.powi((deg - j) as i32);
        }
    }
    let mut scale = vec![0.0; cols];
    for j in 0..cols {
        let mut s = 0.0;
        for i in 0..rows {
            s += a[i * cols + j] * a[i * cols + j];
        }
        scale[j] = s.sqrt();
        if scale[j] == 0.0 {
            scale[j] = 1.0;
        }
        for i in 0..rows {
            a[i * cols + j] /= scale[j];
        }
    }
    let c = lstsq(&a, rows, cols, y)?;
    Some(c.iter().zip(&scale).map(|(c, s)| c / s).collect())
}

/// Clip like `np.clip` / `min(max(x, lo), hi)`.
pub fn clip(x: f64, lo: f64, hi: f64) -> f64 {
    if x < lo {
        lo
    } else if x > hi {
        hi
    } else {
        x
    }
}

/// Python's `max(a, b)` for floats: returns the first when equal, and keeps NaN behaviour of Python
/// (`max(nan, 1)` is nan, `max(1, nan)` is 1).
pub fn py_max(a: f64, b: f64) -> f64 {
    if b > a {
        b
    } else {
        a
    }
}

/// Python's `min(a, b)` for floats (`min(nan, 1)` is nan, `min(1, nan)` is 1).
pub fn py_min(a: f64, b: f64) -> f64 {
    if b < a {
        b
    } else {
        a
    }
}

/// `np.maximum(a, b)` (NaN propagates).
pub fn np_maximum(a: f64, b: f64) -> f64 {
    if a.is_nan() || b.is_nan() {
        f64::NAN
    } else if a >= b {
        a
    } else {
        b
    }
}

/// `np.minimum(a, b)` (NaN propagates).
pub fn np_minimum(a: f64, b: f64) -> f64 {
    if a.is_nan() || b.is_nan() {
        f64::NAN
    } else if a <= b {
        a
    } else {
        b
    }
}

/// Python's `x % y` for floats (sign of the divisor).
pub fn py_mod(x: f64, y: f64) -> f64 {
    let m = x % y;
    if m != 0.0 && ((m < 0.0) != (y < 0.0)) {
        m + y
    } else {
        m
    }
}

/// Python's `x // y` for floats.
pub fn py_floordiv(x: f64, y: f64) -> f64 {
    ((x - py_mod(x, y)) / y).round()
}

/// Normal CDF, like `scipy.special.ndtr` (cephes).
pub fn ndtr(a: f64) -> f64 {
    const SQRTH: f64 = std::f64::consts::FRAC_1_SQRT_2;
    if a.is_nan() {
        return f64::NAN;
    }
    let x = a * SQRTH;
    let z = x.abs();
    if z < SQRTH {
        0.5 + 0.5 * erf(x)
    } else {
        let y = 0.5 * erfc(z);
        if x > 0.0 {
            1.0 - y
        } else {
            y
        }
    }
}

extern "C" {
    #[link_name = "erf"]
    fn c_erf(x: f64) -> f64;
    #[link_name = "erfc"]
    fn c_erfc(x: f64) -> f64;
    #[link_name = "lgamma"]
    fn c_lgamma(x: f64) -> f64;
}

/// `math.erf` (C library, same as CPython on glibc).
pub fn erf(x: f64) -> f64 {
    unsafe { c_erf(x) }
}

/// `math.erfc`.
pub fn erfc(x: f64) -> f64 {
    unsafe { c_erfc(x) }
}

/// `math.lgamma`.
pub fn lgamma(x: f64) -> f64 {
    unsafe { c_lgamma(x) }
}

/// The pure-Python fallback the desk uses when scipy is missing: `0.5 * erfc(-x / sqrt(2))`.
pub fn norm_cdf(x: f64) -> f64 {
    0.5 * erfc(-x / std::f64::consts::SQRT_2)
}

/// scipy's `brentq(f, a, b, xtol, rtol, maxiter)` (same iteration as scipy's C implementation).
/// Returns Err if the signs at the ends do not differ.
pub fn brentq<F: FnMut(f64) -> f64>(mut f: F, xa: f64, xb: f64, xtol: f64, rtol: f64, iter: usize) -> Result<f64, String> {
    let mut xpre = xa;
    let mut xcur = xb;
    let mut xblk = 0.0;
    let mut fblk = 0.0;
    let mut spre = 0.0;
    let mut scur = 0.0;
    let mut fpre = f(xpre);
    let mut fcur = f(xcur);
    if fpre == 0.0 {
        return Ok(xpre);
    }
    if fcur == 0.0 {
        return Ok(xcur);
    }
    if fpre.is_sign_negative() == fcur.is_sign_negative() {
        return Err("f(a) and f(b) must have different signs".into());
    }
    for _ in 0..iter {
        if fpre != 0.0 && fcur != 0.0 && (fpre.is_sign_negative() != fcur.is_sign_negative()) {
            xblk = xpre;
            fblk = fpre;
            spre = xcur - xpre;
            scur = spre;
        }
        if fblk.abs() < fcur.abs() {
            xpre = xcur;
            xcur = xblk;
            xblk = xpre;
            fpre = fcur;
            fcur = fblk;
            fblk = fpre;
        }
        let delta = (xtol + rtol * xcur.abs()) / 2.0;
        let sbis = (xblk - xcur) / 2.0;
        if fcur == 0.0 || sbis.abs() < delta {
            return Ok(xcur);
        }
        if spre.abs() > delta && fcur.abs() < fpre.abs() {
            let stry = if xpre == xblk {
                -fcur * (xcur - xpre) / (fcur - fpre)
            } else {
                let dpre = (fpre - fcur) / (xpre - xcur);
                let dblk = (fblk - fcur) / (xblk - xcur);
                -fcur * (fblk * dblk - fpre * dpre) / (dblk * dpre * (fblk - fpre))
            };
            if 2.0 * stry.abs() < spre.abs().min(3.0 * sbis.abs() - delta) {
                spre = scur;
                scur = stry;
            } else {
                spre = sbis;
                scur = sbis;
            }
        } else {
            spre = sbis;
            scur = sbis;
        }
        xpre = xcur;
        fpre = fcur;
        if scur.abs() > delta {
            xcur += scur;
        } else {
            xcur += if sbis > 0.0 { delta } else { -delta };
        }
        fcur = f(xcur);
    }
    Err(format!("brentq failed to converge after {iter} iterations, value is {xcur}"))
}

/// scipy's default `rtol` for brentq: 4 * machine epsilon.
pub const BRENTQ_RTOL: f64 = 4.0 * f64::EPSILON;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rounding_like_python() {
        assert_eq!(py_round(2.675, 2), 2.67);
        assert_eq!(py_round(0.125, 2), 0.12);
        assert_eq!(py_round(0.375, 2), 0.38);
        assert_eq!(py_round(1234.5675, 2), 1234.57);
        assert_eq!(py_round(2.5, 0), 2.0);
        assert_eq!(py_round(1251.0, -2), 1300.0);
        assert_eq!(py_round(1250.0, -2), 1200.0);
    }

    #[test]
    fn sums() {
        assert_eq!(py_sum([0.1, 0.2, 0.3]), 0.6);
        assert_eq!(py_sum([1e100, 1.0, -1e100]), 1.0);
    }
}
