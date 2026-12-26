//! The six-digit codes of an authenticator app (RFC 6238: HMAC-SHA1, 30 seconds), for the desk's own login.

/// Seconds one code lasts.
pub const STEP: i64 = 30;

pub fn sha1(data: &[u8]) -> [u8; 20] {
    let mut h: [u32; 5] = [0x67452301, 0xEFCDAB89, 0x98BADCFE, 0x10325476, 0xC3D2E1F0];
    let mut msg = data.to_vec();
    let bit_len = (data.len() as u64).wrapping_mul(8);
    msg.push(0x80);
    while msg.len() % 64 != 56 {
        msg.push(0);
    }
    msg.extend_from_slice(&bit_len.to_be_bytes());
    for chunk in msg.chunks(64) {
        let mut w = [0u32; 80];
        for i in 0..16 {
            w[i] = u32::from_be_bytes([chunk[4 * i], chunk[4 * i + 1], chunk[4 * i + 2], chunk[4 * i + 3]]);
        }
        for i in 16..80 {
            w[i] = (w[i - 3] ^ w[i - 8] ^ w[i - 14] ^ w[i - 16]).rotate_left(1);
        }
        let (mut a, mut b, mut c, mut d, mut e) = (h[0], h[1], h[2], h[3], h[4]);
        for (i, wi) in w.iter().enumerate() {
            let (f, k) = match i {
                0..=19 => ((b & c) | ((!b) & d), 0x5A827999),
                20..=39 => (b ^ c ^ d, 0x6ED9EBA1),
                40..=59 => ((b & c) | (b & d) | (c & d), 0x8F1BBCDC),
                _ => (b ^ c ^ d, 0xCA62C1D6),
            };
            let t = a.rotate_left(5).wrapping_add(f).wrapping_add(e).wrapping_add(k).wrapping_add(*wi);
            e = d;
            d = c;
            c = b.rotate_left(30);
            b = a;
            a = t;
        }
        h[0] = h[0].wrapping_add(a);
        h[1] = h[1].wrapping_add(b);
        h[2] = h[2].wrapping_add(c);
        h[3] = h[3].wrapping_add(d);
        h[4] = h[4].wrapping_add(e);
    }
    let mut out = [0u8; 20];
    for (i, v) in h.iter().enumerate() {
        out[4 * i..4 * i + 4].copy_from_slice(&v.to_be_bytes());
    }
    out
}

fn hmac_sha1(key: &[u8], msg: &[u8]) -> [u8; 20] {
    let mut k = [0u8; 64];
    if key.len() > 64 {
        k[..20].copy_from_slice(&sha1(key));
    } else {
        k[..key.len()].copy_from_slice(key);
    }
    let pad = |x: u8, rest: &[u8]| sha1(&k.iter().map(|b| b ^ x).chain(rest.iter().copied()).collect::<Vec<u8>>());
    pad(0x5c, &pad(0x36, msg))
}

/// The code of one 30-second step.
pub fn code_at(secret: &[u8], step: i64) -> String {
    let m = hmac_sha1(secret, &(step as u64).to_be_bytes());
    let at = (m[19] & 15) as usize;
    let n = u32::from_be_bytes([m[at] & 0x7f, m[at + 1], m[at + 2], m[at + 3]]);
    format!("{:06}", n % 1_000_000)
}

/// The step whose code `typed` is, one step early or late allowed (a phone's clock is rarely exact). A step up to
/// `after` was used already and is not taken again.
pub fn matching_step(secret: &[u8], typed: &str, unix: i64, after: i64) -> Option<i64> {
    let now = unix.div_euclid(STEP);
    let mut found = None;
    for step in now - 1..=now + 1 {
        if crate::util::compare_digest(code_at(secret, step).as_bytes(), typed.as_bytes()) && step > after {
            found = Some(step);
        }
    }
    found
}

const B32: &[u8; 32] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZ234567";

/// Base32 without padding, as authenticator apps take a secret.
pub fn base32(data: &[u8]) -> String {
    let (mut out, mut buf, mut bits) = (String::new(), 0u32, 0u32);
    for &b in data {
        buf = (buf << 8) | u32::from(b);
        bits += 8;
        while bits >= 5 {
            bits -= 5;
            out.push(B32[((buf >> bits) & 31) as usize] as char);
        }
        buf &= (1 << bits) - 1;
    }
    if bits > 0 {
        out.push(B32[((buf << (5 - bits)) & 31) as usize] as char);
    }
    out
}

pub fn from_base32(text: &str) -> Option<Vec<u8>> {
    let (mut out, mut buf, mut bits) = (vec![], 0u32, 0u32);
    for c in text.bytes() {
        buf = (buf << 5) | B32.iter().position(|b| *b == c.to_ascii_uppercase())? as u32;
        bits += 5;
        if bits >= 8 {
            bits -= 8;
            out.push((buf >> bits) as u8);
            buf &= (1 << bits) - 1;
        }
    }
    Some(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rfc_6238_codes() {
        let s = b"12345678901234567890";
        // the RFC's eight-digit values, last six digits
        for (t, c) in [(59, "287082"), (1111111109, "081804"), (1111111111, "050471"), (1234567890, "005924"), (2000000000, "279037"), (20000000000, "353130")] {
            assert_eq!(code_at(s, t / STEP), c);
        }
        assert_eq!(hmac_sha1(&[0xaa; 80], b"Test Using Larger Than Block-Size Key - Hash Key First")[..4], [0xaa, 0x4a, 0xe5, 0xe1]);
    }

    #[test]
    fn a_step_early_or_late_and_never_twice() {
        let s = b"12345678901234567890";
        let t = 1_800_000_000;
        let n = t / STEP;
        assert_eq!(matching_step(s, &code_at(s, n), t, 0), Some(n));
        assert_eq!(matching_step(s, &code_at(s, n - 1), t, 0), Some(n - 1));
        assert_eq!(matching_step(s, &code_at(s, n + 1), t, 0), Some(n + 1));
        assert_eq!(matching_step(s, &code_at(s, n - 2), t, 0), None);
        assert_eq!(matching_step(s, &code_at(s, n), t, n), None);
        assert_eq!(matching_step(s, "", t, 0), None);
    }

    #[test]
    fn base32_both_ways() {
        assert_eq!(base32(b"12345678901234567890"), "GEZDGNBVGY3TQOJQGEZDGNBVGY3TQOJQ");
        assert_eq!(base32(b"fooba"), "MZXW6YTB");
        assert_eq!(base32(b"foob"), "MZXW6YQ");
        assert_eq!(from_base32("mzxw6yq").unwrap(), b"foob");
        assert_eq!(from_base32("MZ1"), None);
    }
}
