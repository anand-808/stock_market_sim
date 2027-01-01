//! The page's static files (webui.py `STATIC_FILES` from optionselling/ui_static): embedded in the binary at
//! build time, or read from a folder on every request (as Python does) when serving from disk. Each answer
//! carries an ETag and Last-Modified so a browser revalidates with a 304, and goes out gzipped (level 9,
//! compressed at build time for embedded files, once per file version from disk) when the browser accepts it.

use parking_lot::Mutex;
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, OnceLock};

/// One file embedded by build.rs.
pub struct Embedded {
    pub name: &'static str,
    pub bytes: &'static [u8],
    /// gzip copy (level 9) made by build.rs
    pub gz: &'static [u8],
    pub mtime: u64,
    pub hash: &'static str,
}

include!(concat!(env!("OUT_DIR"), "/assets_gen.rs"));

/// URL path -> file name in ui_static (webui.py `STATIC_FILES`).
pub const STATIC_FILES: [(&str, &str); 38] = [
    ("/", "index.html"),
    ("/index.html", "index.html"),
    ("/desk.js", "desk.js"),
    ("/basket.js", "basket.js"),
    ("/payoff.js", "payoff.js"),
    ("/app.js", "app.js"),
    ("/style.css", "style.css"),
    ("/shell.js", "shell.js"),
    ("/footprint.js", "footprint.js"),
    ("/charts.js", "charts.js"),
    ("/trade.js", "trade.js"),
    ("/journal.js", "journal.js"),
    ("/guest.js", "guest.js"),
    ("/lightweight-charts.js", "lightweight-charts.js"),
    ("/algo.js", "algo.js"),
    ("/main.js", "main.js"),
    ("/main.css", "main.css"),
    ("/stockalgo.js", "stockalgo.js"),
    ("/risk.js", "risk.js"),
    ("/stocks.js", "stocks.js"),
    ("/plan.js", "plan.js"),
    ("/movers.js", "movers.js"),
    ("/indexmap.js", "indexmap.js"),
    ("/upkeep.js", "upkeep.js"),
    ("/backups.js", "backups.js"),
    ("/logins.js", "logins.js"),
    ("/areas.js", "areas.js"),
    ("/algo-report", "algo_report.html"),
    ("/login", "login.html"),
    ("/login.html", "login.html"),
    ("/login.js", "login.js"),
    ("/logo.svg", "logo.svg"),
    ("/favicon.svg", "favicon.svg"),
    ("/favicon.ico", "favicon.svg"),
    ("/apple-touch-icon.png", "apple-touch-icon.png"),
    ("/icon-192.png", "icon-192.png"),
    ("/icon-512.png", "icon-512.png"),
    ("/manifest.webmanifest", "manifest.webmanifest"),
];

/// The file name served at `path`, if any.
pub fn static_name(path: &str) -> Option<&'static str> {
    STATIC_FILES.iter().find(|(p, _)| *p == path).map(|(_, n)| *n)
}

/// `mimetypes.guess_type(name)[0]` plus "; charset=utf-8" for text and JavaScript, as webui.py sends it.
pub fn content_type(name: &str) -> &'static str {
    match name.rsplit('.').next() {
        Some("html") | Some("htm") => "text/html; charset=utf-8",
        Some("js") | Some("mjs") => "text/javascript; charset=utf-8",
        Some("css") => "text/css; charset=utf-8",
        Some("json") => "application/json",
        Some("webmanifest") => "application/manifest+json",
        Some("svg") => "image/svg+xml",
        Some("png") => "image/png",
        _ => "application/octet-stream",
    }
}

/// Where the files come from.
#[derive(Clone, Debug)]
pub enum StaticSource {
    /// Compiled into the binary (build.rs); falls back to the folder for files missing at build time.
    Embedded(PathBuf),
    /// Read from this folder on every request.
    Disk(PathBuf),
}

/// The default ui_static folder (next to the Python package), for disk serving and error texts.
pub fn default_static_dir() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../../ui_static")
}

/// A file ready to send.
#[derive(Clone)]
pub struct Asset {
    pub content_type: &'static str,
    pub bytes: Bytes,
    pub gz: Bytes,
    pub etag: String,
    pub etag_gz: String,
    pub mtime: i64,
}

/// Shared or static bytes.
#[derive(Clone)]
pub enum Bytes {
    Static(&'static [u8]),
    Shared(Arc<Vec<u8>>),
}

impl std::ops::Deref for Bytes {
    type Target = [u8];
    fn deref(&self) -> &[u8] {
        match self {
            Bytes::Static(b) => b,
            Bytes::Shared(v) => v,
        }
    }
}

pub struct Assets {
    pub source: StaticSource,
    embedded: Vec<OnceLock<Arc<Asset>>>,
    /// disk files: name -> (len, mtime nanos, asset)
    disk: Mutex<HashMap<String, DiskEntry>>,
}

/// A file read from disk: (length, mtime in nanoseconds, the answer made from it).
type DiskEntry = (u64, u128, Arc<Asset>);

fn gzip9(bytes: &[u8], mtime: i64) -> Vec<u8> {
    let mut out = Vec::new();
    crate::gz::gzip_into(bytes, 9, mtime.max(0) as u32, &mut out);
    out.shrink_to_fit();
    out
}

/// Python's FileNotFoundError text for a missing file.
fn missing(path: &Path) -> String {
    format!("FileNotFoundError: [Errno 2] No such file or directory: {}", crate::pystd::py_repr_str(&path.display().to_string()))
}

impl Assets {
    pub fn new(source: StaticSource) -> Assets {
        Assets { source, embedded: (0..EMBEDDED.len()).map(|_| OnceLock::new()).collect(), disk: Mutex::new(HashMap::new()) }
    }

    fn dir(&self) -> &Path {
        match &self.source {
            StaticSource::Embedded(d) | StaticSource::Disk(d) => d,
        }
    }

    /// The file `name` (one of the ui_static files), or the error text Python would show.
    pub fn get(&self, name: &str) -> Result<Arc<Asset>, String> {
        if let StaticSource::Embedded(_) = self.source {
            if let Some(i) = EMBEDDED.iter().position(|e| e.name == name) {
                let e = &EMBEDDED[i];
                let asset = self.embedded[i].get_or_init(|| {
                    Arc::new(Asset {
                        content_type: content_type(name),
                        bytes: Bytes::Static(e.bytes),
                        gz: Bytes::Static(e.gz),
                        etag: format!("\"{}\"", e.hash),
                        etag_gz: format!("\"{}-gz\"", e.hash),
                        mtime: e.mtime as i64,
                    })
                });
                return Ok(asset.clone());
            }
        }
        self.load_disk(name)
    }

    fn load_disk(&self, name: &str) -> Result<Arc<Asset>, String> {
        let path = self.dir().join(name);
        let meta = std::fs::metadata(&path).map_err(|_| missing(&path))?;
        let mtime = meta.modified().ok().and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok()).unwrap_or_default();
        let key = (meta.len(), mtime.as_nanos());
        if let Some((len, ns, asset)) = self.disk.lock().get(name) {
            if (*len, *ns) == key {
                return Ok(asset.clone());
            }
        }
        let bytes = std::fs::read(&path).map_err(|_| missing(&path))?;
        let secs = mtime.as_secs() as i64;
        let tag = format!("{:x}-{:x}", key.0, key.1);
        let gz = gzip9(&bytes, secs);
        let asset = Arc::new(Asset {
            content_type: content_type(name),
            bytes: Bytes::Shared(Arc::new(bytes)),
            gz: Bytes::Shared(Arc::new(gz)),
            etag: format!("\"{tag}\""),
            etag_gz: format!("\"{tag}-gz\""),
            mtime: secs,
        });
        self.disk.lock().insert(name.to_string(), (key.0, key.1, asset.clone()));
        Ok(asset)
    }

    /// Compress every file now (server start), so no page load pays for it.
    pub fn warm(&self) {
        for (_, name) in STATIC_FILES {
            let _ = self.get(name);
        }
    }
}

/// True when the request's validators match the file (If-None-Match first, else If-Modified-Since).
pub fn not_modified(if_none_match: Option<&str>, if_modified_since: Option<&str>, asset: &Asset) -> bool {
    if let Some(inm) = if_none_match {
        return inm.split(',').map(|t| t.trim()).any(|t| {
            let t = t.strip_prefix("W/").unwrap_or(t);
            t == "*" || t == asset.etag || t == asset.etag_gz
        });
    }
    if let Some(ims) = if_modified_since.and_then(crate::http1::parse_http_date) {
        return asset.mtime <= ims;
    }
    false
}
