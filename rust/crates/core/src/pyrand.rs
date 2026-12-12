//! Random numbers that match Python bit for bit, so a seeded synthetic market in Rust is the same market
//! the Python desk made with the same seed.
//!
//! * [`PyRandom`] is CPython's `random.Random` (MT19937): `random`, `uniform`, `gauss`, `normalvariate`,
//!   `choice`/`randbelow`, `randint`, `randrange`, `shuffle`.
//! * [`NpRng`] is numpy's `np.random.default_rng(seed)` (SeedSequence + PCG64): `random`, `uniform`,
//!   `standard_normal`, `normal`, `integers`, `choice` (with replacement).

use std::f64::consts::PI;

// ---------------------------------------------------------------------------------------------
// CPython random.Random
// ---------------------------------------------------------------------------------------------

const N: usize = 624;
const M: usize = 397;

#[derive(Clone)]
pub struct PyRandom {
    mt: [u32; N],
    mti: usize,
    gauss_next: Option<f64>,
}

impl std::fmt::Debug for PyRandom {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "PyRandom(mti={})", self.mti)
    }
}

impl PyRandom {
    /// `random.Random(seed)` for an integer seed (Python uses the absolute value).
    pub fn new(seed: i64) -> Self {
        let mut n = seed.unsigned_abs() as u128;
        let mut key = Vec::new();
        if n == 0 {
            key.push(0u32);
        }
        while n > 0 {
            key.push((n & 0xffff_ffff) as u32);
            n >>= 32;
        }
        let mut r = PyRandom { mt: [0; N], mti: N + 1, gauss_next: None };
        r.init_by_array(&key);
        r
    }

    fn init_genrand(&mut self, s: u32) {
        self.mt[0] = s;
        for i in 1..N {
            let prev = self.mt[i - 1];
            self.mt[i] = 1812433253u32.wrapping_mul(prev ^ (prev >> 30)).wrapping_add(i as u32);
        }
        self.mti = N;
    }

    fn init_by_array(&mut self, key: &[u32]) {
        self.init_genrand(19650218);
        let mut i = 1usize;
        let mut j = 0usize;
        let klen = key.len();
        let mut k = if N > klen { N } else { klen };
        while k > 0 {
            let prev = self.mt[i - 1];
            self.mt[i] = (self.mt[i] ^ ((prev ^ (prev >> 30)).wrapping_mul(1664525)))
                .wrapping_add(key[j])
                .wrapping_add(j as u32);
            i += 1;
            j += 1;
            if i >= N {
                self.mt[0] = self.mt[N - 1];
                i = 1;
            }
            if j >= klen {
                j = 0;
            }
            k -= 1;
        }
        k = N - 1;
        while k > 0 {
            let prev = self.mt[i - 1];
            self.mt[i] = (self.mt[i] ^ ((prev ^ (prev >> 30)).wrapping_mul(1566083941))).wrapping_sub(i as u32);
            i += 1;
            if i >= N {
                self.mt[0] = self.mt[N - 1];
                i = 1;
            }
            k -= 1;
        }
        self.mt[0] = 0x8000_0000;
        self.gauss_next = None;
    }

    pub fn genrand_u32(&mut self) -> u32 {
        const MATRIX_A: u32 = 0x9908_b0df;
        const UPPER: u32 = 0x8000_0000;
        const LOWER: u32 = 0x7fff_ffff;
        if self.mti >= N {
            for kk in 0..N {
                let y = (self.mt[kk] & UPPER) | (self.mt[(kk + 1) % N] & LOWER);
                let mag = if y & 1 == 1 { MATRIX_A } else { 0 };
                self.mt[kk] = self.mt[(kk + M) % N] ^ (y >> 1) ^ mag;
            }
            self.mti = 0;
        }
        let mut y = self.mt[self.mti];
        self.mti += 1;
        y ^= y >> 11;
        y ^= (y << 7) & 0x9d2c_5680;
        y ^= (y << 15) & 0xefc6_0000;
        y ^= y >> 18;
        y
    }

    /// `random.random()`: a double in [0, 1) with 53 random bits.
    pub fn random(&mut self) -> f64 {
        let a = (self.genrand_u32() >> 5) as f64;
        let b = (self.genrand_u32() >> 6) as f64;
        (a * 67108864.0 + b) * (1.0 / 9007199254740992.0)
    }

    /// `random.getrandbits(k)` for 0 <= k <= 64.
    pub fn getrandbits(&mut self, k: u32) -> u64 {
        if k == 0 {
            return 0;
        }
        if k <= 32 {
            return (self.genrand_u32() >> (32 - k)) as u64;
        }
        // CPython fills 32-bit words from the least significant end; the last word is shifted.
        let lo = self.genrand_u32() as u64;
        let hi = (self.genrand_u32() >> (64 - k)) as u64;
        lo | (hi << 32)
    }

    /// `random._randbelow(n)` (getrandbits rejection), n >= 1. Returns 0 for n == 0 like CPython.
    pub fn randbelow(&mut self, n: u64) -> u64 {
        if n == 0 {
            return 0;
        }
        let k = 64 - n.leading_zeros();
        let mut r = self.getrandbits(k);
        while r >= n {
            r = self.getrandbits(k);
        }
        r
    }

    pub fn uniform(&mut self, a: f64, b: f64) -> f64 {
        a + (b - a) * self.random()
    }

    /// `random.gauss(mu, sigma)` with its cached second value.
    pub fn gauss(&mut self, mu: f64, sigma: f64) -> f64 {
        let z = match self.gauss_next.take() {
            Some(z) => z,
            None => {
                let x2pi = self.random() * 2.0 * PI;
                let g2rad = (-2.0 * (1.0 - self.random()).ln()).sqrt();
                self.gauss_next = Some(x2pi.sin() * g2rad);
                x2pi.cos() * g2rad
            }
        };
        mu + z * sigma
    }

    /// `random.normalvariate(mu, sigma)` (Kinderman and Monahan).
    pub fn normalvariate(&mut self, mu: f64, sigma: f64) -> f64 {
        let nv_magicconst = 4.0 * (-0.5f64).exp() / 2.0f64.sqrt();
        loop {
            let u1 = self.random();
            let u2 = 1.0 - self.random();
            let z = nv_magicconst * (u1 - 0.5) / u2;
            let zz = z * z / 4.0;
            if zz <= -(u2.ln()) {
                return mu + z * sigma;
            }
        }
    }

    /// `random.randrange(start, stop)` (step 1).
    pub fn randrange(&mut self, start: i64, stop: i64) -> i64 {
        let width = stop - start;
        assert!(width > 0, "empty range for randrange");
        start + self.randbelow(width as u64) as i64
    }

    /// `random.randint(a, b)`, both ends included.
    pub fn randint(&mut self, a: i64, b: i64) -> i64 {
        self.randrange(a, b + 1)
    }

    /// Index used by `random.choice(seq)` for a sequence of length `len`.
    pub fn choice_index(&mut self, len: usize) -> usize {
        assert!(len > 0, "Cannot choose from an empty sequence");
        self.randbelow(len as u64) as usize
    }

    pub fn choice<'a, T>(&mut self, seq: &'a [T]) -> &'a T {
        let i = self.choice_index(seq.len());
        &seq[i]
    }

    /// `random.shuffle(x)`.
    pub fn shuffle<T>(&mut self, x: &mut [T]) {
        for i in (1..x.len()).rev() {
            let j = self.randbelow((i + 1) as u64) as usize;
            x.swap(i, j);
        }
    }
}

// ---------------------------------------------------------------------------------------------
// numpy default_rng: SeedSequence + PCG64
// ---------------------------------------------------------------------------------------------

const INIT_A: u32 = 0x43b0_d7e5;
const MULT_A: u32 = 0x931e_8875;
const INIT_B: u32 = 0x8b51_f9dd;
const MULT_B: u32 = 0x58f3_8ded;
const MIX_MULT_L: u32 = 0xca01_f9dd;
const MIX_MULT_R: u32 = 0x4973_f715;
const XSHIFT: u32 = 16;

fn hashmix(mut value: u32, hash_const: &mut u32) -> u32 {
    value ^= *hash_const;
    *hash_const = hash_const.wrapping_mul(MULT_A);
    value = value.wrapping_mul(*hash_const);
    value ^= value >> XSHIFT;
    value
}

fn mix(x: u32, y: u32) -> u32 {
    let mut r = MIX_MULT_L.wrapping_mul(x).wrapping_sub(MIX_MULT_R.wrapping_mul(y));
    r ^= r >> XSHIFT;
    r
}

/// numpy's `SeedSequence(entropy)` for a non-negative integer entropy, pool size 4, no spawn key.
fn seed_sequence_state(entropy: u128, n_words32: usize) -> Vec<u32> {
    let mut words = Vec::new();
    let mut e = entropy;
    if e == 0 {
        words.push(0u32);
    }
    while e > 0 {
        words.push((e & 0xffff_ffff) as u32);
        e >>= 32;
    }
    let mut pool = [0u32; 4];
    let mut hc = INIT_A;
    for (i, p) in pool.iter_mut().enumerate() {
        *p = hashmix(if i < words.len() { words[i] } else { 0 }, &mut hc);
    }
    for i_src in 0..4 {
        for i_dst in 0..4 {
            if i_src != i_dst {
                let h = hashmix(pool[i_src], &mut hc);
                pool[i_dst] = mix(pool[i_dst], h);
            }
        }
    }
    for &w in words.iter().skip(4) {
        for p in pool.iter_mut() {
            let h = hashmix(w, &mut hc);
            *p = mix(*p, h);
        }
    }
    let mut out = Vec::with_capacity(n_words32);
    let mut hb = INIT_B;
    for i in 0..n_words32 {
        let mut v = pool[i % 4];
        v ^= hb;
        hb = hb.wrapping_mul(MULT_B);
        v = v.wrapping_mul(hb);
        v ^= v >> XSHIFT;
        out.push(v);
    }
    out
}

const PCG_MULT: u128 = (2549297995355413924u128 << 64) | 4865540595714422341u128;

#[derive(Clone, Debug)]
pub struct NpRng {
    state: u128,
    inc: u128,
    has_u32: bool,
    uinteger: u32,
}

impl NpRng {
    /// `np.random.default_rng(seed)` for a non-negative integer seed.
    pub fn new(seed: u64) -> Self {
        Self::from_entropy(seed as u128)
    }

    pub fn from_entropy(entropy: u128) -> Self {
        let w = seed_sequence_state(entropy, 8);
        let v: Vec<u64> = (0..4).map(|i| (w[2 * i] as u64) | ((w[2 * i + 1] as u64) << 32)).collect();
        let s = ((v[0] as u128) << 64) | v[1] as u128;
        let i = ((v[2] as u128) << 64) | v[3] as u128;
        let mut r = NpRng { state: 0, inc: (i << 1) | 1, has_u32: false, uinteger: 0 };
        r.step();
        r.state = r.state.wrapping_add(s);
        r.step();
        r
    }

    #[inline]
    fn step(&mut self) {
        self.state = self.state.wrapping_mul(PCG_MULT).wrapping_add(self.inc);
    }

    #[inline]
    pub fn next_u64(&mut self) -> u64 {
        self.step();
        let hi = (self.state >> 64) as u64;
        let lo = self.state as u64;
        let rot = (self.state >> 122) as u32;
        (hi ^ lo).rotate_right(rot)
    }

    #[inline]
    pub fn next_u32(&mut self) -> u32 {
        if self.has_u32 {
            self.has_u32 = false;
            return self.uinteger;
        }
        let next = self.next_u64();
        self.has_u32 = true;
        self.uinteger = (next >> 32) as u32;
        next as u32
    }

    /// `rng.random()`.
    #[inline]
    pub fn random(&mut self) -> f64 {
        (self.next_u64() >> 11) as f64 * (1.0 / 9007199254740992.0)
    }

    pub fn random_vec(&mut self, n: usize) -> Vec<f64> {
        (0..n).map(|_| self.random()).collect()
    }

    /// `rng.uniform(low, high)`.
    pub fn uniform(&mut self, low: f64, high: f64) -> f64 {
        low + (high - low) * self.random()
    }

    /// `rng.standard_normal()` (numpy's 256-layer ziggurat).
    pub fn standard_normal(&mut self) -> f64 {
        use crate::ziggurat::{FI_DOUBLE, KI_DOUBLE, WI_DOUBLE, ZIGGURAT_NOR_INV_R, ZIGGURAT_NOR_R};
        loop {
            let mut r = self.next_u64();
            let idx = (r & 0xff) as usize;
            r >>= 8;
            let sign = r & 1;
            let rabs = (r >> 1) & 0x000f_ffff_ffff_ffff;
            let mut x = rabs as f64 * WI_DOUBLE[idx];
            if sign & 1 == 1 {
                x = -x;
            }
            if rabs < KI_DOUBLE[idx] {
                return x;
            }
            if idx == 0 {
                loop {
                    let xx = -ZIGGURAT_NOR_INV_R * (-self.random()).ln_1p();
                    let yy = -(-self.random()).ln_1p();
                    if yy + yy > xx * xx {
                        return if (rabs >> 8) & 1 == 1 { -(ZIGGURAT_NOR_R + xx) } else { ZIGGURAT_NOR_R + xx };
                    }
                }
            } else if (FI_DOUBLE[idx - 1] - FI_DOUBLE[idx]) * self.random() + FI_DOUBLE[idx] < (-0.5 * x * x).exp() {
                return x;
            }
        }
    }

    pub fn standard_normal_vec(&mut self, n: usize) -> Vec<f64> {
        (0..n).map(|_| self.standard_normal()).collect()
    }

    /// `rng.normal(loc, scale)`.
    pub fn normal(&mut self, loc: f64, scale: f64) -> f64 {
        loc + scale * self.standard_normal()
    }

    fn bounded_lemire_u32(&mut self, rng: u32) -> u32 {
        let rng_excl = rng.wrapping_add(1);
        let mut m = (self.next_u32() as u64) * rng_excl as u64;
        let mut leftover = m as u32;
        if leftover < rng_excl {
            let threshold = (u32::MAX - rng) % rng_excl;
            while leftover < threshold {
                m = (self.next_u32() as u64) * rng_excl as u64;
                leftover = m as u32;
            }
        }
        (m >> 32) as u32
    }

    fn bounded_lemire_u64(&mut self, rng: u64) -> u64 {
        let rng_excl = rng.wrapping_add(1);
        let mut m = (self.next_u64() as u128) * rng_excl as u128;
        let mut leftover = m as u64;
        if leftover < rng_excl {
            let threshold = (u64::MAX - rng) % rng_excl;
            while leftover < threshold {
                m = (self.next_u64() as u128) * rng_excl as u128;
                leftover = m as u64;
            }
        }
        (m >> 64) as u64
    }

    /// `rng.integers(low, high)`: an int64 in [low, high).
    pub fn integers(&mut self, low: i64, high: i64) -> i64 {
        assert!(high > low, "high <= low");
        let rng = (high - 1 - low) as u64;
        let off = low;
        if rng == 0 {
            return off;
        }
        if rng <= 0xffff_ffff {
            if rng == 0xffff_ffff {
                return off.wrapping_add(self.next_u32() as i64);
            }
            return off.wrapping_add(self.bounded_lemire_u32(rng as u32) as i64);
        }
        if rng == u64::MAX {
            return off.wrapping_add(self.next_u64() as i64);
        }
        off.wrapping_add(self.bounded_lemire_u64(rng) as i64)
    }

    /// Indices drawn by `rng.choice(a, size=n)` with replacement and no weights.
    pub fn choice_indices(&mut self, pop_size: usize, n: usize) -> Vec<usize> {
        (0..n).map(|_| self.integers(0, pop_size as i64) as usize).collect()
    }

    /// Indices drawn by `rng.choice(a, size=n, p=p)` with replacement and weights.
    pub fn choice_weighted(&mut self, p: &[f64], n: usize) -> Vec<usize> {
        let mut cdf = Vec::with_capacity(p.len());
        let mut acc = 0.0;
        for &x in p {
            acc += x;
            cdf.push(acc);
        }
        let last = *cdf.last().unwrap_or(&1.0);
        for c in cdf.iter_mut() {
            *c /= last;
        }
        (0..n)
            .map(|_| {
                let u = self.random();
                cdf.partition_point(|&c| c <= u)
            })
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn python_random_matches_cpython() {
        // python3 -c "import random; r=random.Random(42); print([r.random() for _ in range(3)])"
        let mut r = PyRandom::new(42);
        assert_eq!(r.random(), 0.6394267984578837);
        assert_eq!(r.random(), 0.025010755222666936);
        assert_eq!(r.random(), 0.27502931836911926);
    }
}
