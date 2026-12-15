//! gzip bodies the way `gzip.compress(body, compresslevel=N)` frames them (10-byte header with the current
//! time, OS byte 255, raw deflate, CRC-32 and length trailer), with deflate states kept in a small pool so a
//! response does not allocate and zero a fresh compressor (a few hundred KB) every time.

use flate2::{Compress, Compression, Crc, FlushCompress, Status};
use parking_lot::Mutex;

/// Compressors kept between responses, per level (5 for JSON answers, 9 for static files).
static POOL: Mutex<Vec<(u32, Compress)>> = Mutex::new(Vec::new());
const POOL_KEEP: usize = 2;

fn take(level: u32) -> Compress {
    let mut pool = POOL.lock();
    if let Some(i) = pool.iter().position(|(l, _)| *l == level) {
        let (_, mut c) = pool.swap_remove(i);
        c.reset();
        return c;
    }
    drop(pool);
    Compress::new(Compression::new(level), false)
}

fn give(level: u32, c: Compress) {
    let mut pool = POOL.lock();
    if pool.len() < POOL_KEEP {
        pool.push((level, c));
    }
}

/// `gzip.compress(data, compresslevel=level)` written into `out` (cleared first).
pub fn gzip_into(data: &[u8], level: u32, mtime: u32, out: &mut Vec<u8>) {
    out.clear();
    out.reserve(data.len() / 3 + 64);
    let xfl = if level == 9 {
        2
    } else if level == 1 {
        4
    } else {
        0
    };
    let m = mtime.to_le_bytes();
    out.extend_from_slice(&[0x1f, 0x8b, 8, 0, m[0], m[1], m[2], m[3], xfl, 255]);
    let mut c = take(level);
    let mut input = data;
    loop {
        if out.capacity() - out.len() < 4096 {
            out.reserve(out.capacity().max(8192) / 2);
        }
        let before_in = c.total_in();
        let status = c.compress_vec(input, out, FlushCompress::Finish).expect("deflate");
        input = &input[(c.total_in() - before_in) as usize..];
        if status == Status::StreamEnd {
            break;
        }
    }
    give(level, c);
    let mut crc = Crc::new();
    crc.update(data);
    out.extend_from_slice(&crc.sum().to_le_bytes());
    out.extend_from_slice(&(data.len() as u32).to_le_bytes());
}

/// Seconds since the epoch, for the gzip header (as Python's `gzip.compress` writes it).
pub fn now_mtime() -> u32 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs() as u32).unwrap_or(0)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Read;

    #[test]
    fn round_trip() {
        let data: Vec<u8> = (0..100_000u32).flat_map(|i| format!("{i},").into_bytes()).collect();
        let mut out = Vec::new();
        for level in [5, 9, 5] {
            gzip_into(&data, level, 7, &mut out);
            let mut back = Vec::new();
            flate2::read::GzDecoder::new(&out[..]).read_to_end(&mut back).unwrap();
            assert_eq!(back, data);
            assert!(out.len() < data.len() / 2);
        }
    }
}
