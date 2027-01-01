//! Embeds optionselling/ui_static (the files webui.py serves) into the binary, each with its modification
//! time, a content hash for ETag answers and a gzip copy (level 9, compressed here once, so the server
//! neither spends CPU on it at start nor keeps the copy on its heap).

use std::env;
use std::fmt::Write as _;
use std::fs;
use std::io::Write as _;
use std::path::PathBuf;

const FILES: [&str; 35] = [
    "index.html",
    "desk.js",
    "guest.js",
    "basket.js",
    "payoff.js",
    "app.js",
    "style.css",
    "shell.js",
    "footprint.js",
    "charts.js",
    "trade.js",
    "journal.js",
    "lightweight-charts.js",
    "algo.js",
    "stockalgo.js",
    "main.js",
    "main.css",
    "risk.js",
    "stocks.js",
    "plan.js",
    "movers.js",
    "indexmap.js",
    "upkeep.js",
    "backups.js",
    "logins.js",
    "areas.js",
    "algo_report.html",
    "login.html",
    "login.js",
    "logo.svg",
    "favicon.svg",
    "apple-touch-icon.png",
    "icon-192.png",
    "icon-512.png",
    "manifest.webmanifest",
];

fn fnv1a64(data: &[u8]) -> u64 {
    let mut h: u64 = 0xcbf29ce484222325;
    for &b in data {
        h ^= u64::from(b);
        h = h.wrapping_mul(0x100000001b3);
    }
    h
}

/// gzip framing as Python's `gzip.compress(data, 9, mtime=mtime)` writes it (XFL 2, OS 255).
fn gzip9(data: &[u8], mtime: u32) -> Vec<u8> {
    let mut out = Vec::with_capacity(data.len() / 3 + 64);
    let m = mtime.to_le_bytes();
    out.extend_from_slice(&[0x1f, 0x8b, 8, 0, m[0], m[1], m[2], m[3], 2, 255]);
    let mut enc = flate2::write::DeflateEncoder::new(out, flate2::Compression::new(9));
    enc.write_all(data).unwrap();
    let mut out = enc.finish().unwrap();
    let mut crc = flate2::Crc::new();
    crc.update(data);
    out.extend_from_slice(&crc.sum().to_le_bytes());
    out.extend_from_slice(&(data.len() as u32).to_le_bytes());
    out
}

fn main() {
    let out_dir = PathBuf::from(env::var("OUT_DIR").unwrap());
    let manifest = PathBuf::from(env::var("CARGO_MANIFEST_DIR").unwrap());
    let dir = env::var("OPTIONSELLING_UI_STATIC")
        .map(PathBuf::from)
        .unwrap_or_else(|_| manifest.join("../../ui_static"));
    println!("cargo:rerun-if-env-changed=OPTIONSELLING_UI_STATIC");
    println!("cargo:rerun-if-changed={}", dir.display());
    let mut code = String::from("/// Files of ui_static embedded at build time.\npub static EMBEDDED: &[Embedded] = &[\n");
    for name in FILES {
        let path = dir.join(name);
        println!("cargo:rerun-if-changed={}", path.display());
        let Ok(bytes) = fs::read(&path) else { continue };
        let mtime = fs::metadata(&path)
            .and_then(|m| m.modified())
            .ok()
            .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
            .map(|d| d.as_secs())
            .unwrap_or(0);
        let abs = fs::canonicalize(&path).unwrap();
        let gz_path = out_dir.join(format!("{name}.gz"));
        fs::write(&gz_path, gzip9(&bytes, mtime as u32)).unwrap();
        let _ = writeln!(
            code,
            "    Embedded {{ name: {name:?}, bytes: include_bytes!({:?}), gz: include_bytes!({:?}), mtime: {mtime}, hash: \"{:016x}\" }},",
            abs.display().to_string(),
            gz_path.display().to_string(),
            fnv1a64(&bytes)
        );
    }
    code.push_str("];\n");
    let out = out_dir.join("assets_gen.rs");
    fs::write(out, code).unwrap();
}
