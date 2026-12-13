//! Embeds optionselling/ui_static (the files webui.py serves) into the binary, with each file's
//! modification time and a content hash for ETag answers.

use std::env;
use std::fmt::Write as _;
use std::fs;
use std::path::PathBuf;

const FILES: [&str; 10] = [
    "index.html",
    "app.js",
    "style.css",
    "shell.js",
    "footprint.js",
    "charts.js",
    "lightweight-charts.js",
    "algo.js",
    "login.html",
    "login.js",
];

fn fnv1a64(data: &[u8]) -> u64 {
    let mut h: u64 = 0xcbf29ce484222325;
    for &b in data {
        h ^= u64::from(b);
        h = h.wrapping_mul(0x100000001b3);
    }
    h
}

fn main() {
    let manifest = PathBuf::from(env::var("CARGO_MANIFEST_DIR").unwrap());
    let dir = env::var("OPTIONSELLING_UI_STATIC")
        .map(PathBuf::from)
        .unwrap_or_else(|_| manifest.join("../../../optionselling/ui_static"));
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
        let _ = writeln!(
            code,
            "    Embedded {{ name: {name:?}, bytes: include_bytes!({:?}), mtime: {mtime}, hash: \"{:016x}\" }},",
            abs.display().to_string(),
            fnv1a64(&bytes)
        );
    }
    code.push_str("];\n");
    let out = PathBuf::from(env::var("OUT_DIR").unwrap()).join("assets_gen.rs");
    fs::write(out, code).unwrap();
}
