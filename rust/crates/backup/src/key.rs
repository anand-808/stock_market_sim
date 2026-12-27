//! The recovery key, which locks every zip, and the seal, which tells this desk's own zips from others.
//!
//! The key is 24 letters and digits, 120 random bits; it is the zip's password as it stands, dashes included, so 7-Zip opens
//! a copy with it on any computer. The seal is a second secret nobody is shown: a running desk imports only a zip whose
//! list carries it, so somebody who learnt the key still can't have a zip of their own making imported.

use crate::{hex, say, Config, Res};
use hmac::{Hmac, Mac};
use sha2::Sha256;

const LETTERS: &[u8; 32] = b"ABCDEFGHJKLMNPQRSTUVWXYZ23456789";
const GROUPS: usize = 6;

fn random<const N: usize>() -> Res<[u8; N]> {
    let mut b = [0u8; N];
    getrandom::getrandom(&mut b).map_err(say("no random numbers from this server"))?;
    Ok(b)
}

pub fn make() -> Res<String> {
    let b = random::<{ GROUPS * 4 }>()?;
    let s: Vec<u8> = b.iter().map(|x| LETTERS[(x & 31) as usize]).collect();
    Ok(s.chunks(4).map(|c| String::from_utf8_lossy(c).to_string()).collect::<Vec<_>>().join("-"))
}

/// The key as somebody typed it: spaces, small letters and missing dashes are fine.
pub fn read(typed: &str) -> Res<String> {
    let s: String = typed.chars().filter(|c| c.is_ascii_alphanumeric()).collect::<String>().to_uppercase();
    if s.len() != GROUPS * 4 || !s.bytes().all(|c| LETTERS.contains(&c)) {
        return Err("That is not a recovery key. It has six groups of four letters and digits.".into());
    }
    Ok(s.as_bytes().chunks(4).map(|c| String::from_utf8_lossy(c).to_string()).collect::<Vec<_>>().join("-"))
}

fn kept(cfg: &Config, name: &str, new: impl FnOnce() -> Res<String>) -> Res<String> {
    let p = cfg.secrets.join(name);
    match std::fs::read_to_string(&p) {
        Ok(t) if !t.trim().is_empty() => Ok(t.trim().to_string()),
        Ok(_) => Err(format!("{} is empty", p.display())),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            let v = new()?;
            crate::write_private(&p, &format!("{v}\n"))?;
            Ok(v)
        }
        Err(e) => Err(format!("{}: {e}", p.display())),
    }
}

/// The key of this desk, made the first time.
pub fn recovery(cfg: &Config) -> Res<String> {
    kept(cfg, "recovery.key", make).and_then(|k| read(&k))
}

pub fn seal(cfg: &Config) -> Res<String> {
    kept(cfg, "seal", || Ok(hex(&random::<32>()?)))
}

pub fn sign(seal: &str, text: &[u8]) -> String {
    let mut m = Hmac::<Sha256>::new_from_slice(seal.as_bytes()).expect("any length");
    m.update(text);
    hex(&m.finalize().into_bytes())
}

pub fn signed(seal: &str, text: &[u8], tag: &str) -> bool {
    let want = sign(seal, text);
    want.len() == tag.len() && want.bytes().zip(tag.bytes()).fold(0, |a, (x, y)| a | (x ^ y)) == 0
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_key_reads_as_people_type_it() {
        let k = make().unwrap();
        assert_eq!((k.len(), k.matches('-').count()), (29, 5));
        assert_ne!(k, make().unwrap());
        assert_eq!(read(&k.to_lowercase().replace('-', " ")).unwrap(), k);
        assert!(read("ABCD").is_err() && read(&k.replace(|c: char| c.is_alphanumeric(), "0")).is_err());
        let s = sign("s", b"text");
        assert!(signed("s", b"text", &s) && !signed("s", b"texT", &s) && !signed("t", b"text", &s) && !signed("s", b"text", ""));
    }
}
