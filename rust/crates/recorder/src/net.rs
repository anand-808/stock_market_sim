//! The recorders' HTTP: one small interface ([`Fetch`]) that the jobs use and the tests replace.

use std::cell::Cell;
use std::io::Read;
use std::time::Duration;

use crate::Res;

/// A browser's name: NSE, BSE and Yahoo refuse or stall on unusual ones.
pub const BROWSER: &str = "Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/131.0 Safari/537.36";

/// An answer of any status, its body read whole.
#[derive(Clone, Debug, Default)]
pub struct Reply {
    pub status: u16,
    pub body: Vec<u8>,
    /// `name=value` of each cookie set
    pub cookies: Vec<String>,
    /// the seconds of a `Retry-After` header
    pub retry_after: Option<f64>,
}

impl Reply {
    pub fn ok(body: impl Into<Vec<u8>>) -> Reply {
        Reply { status: 200, body: body.into(), ..Default::default() }
    }
    pub fn text(&self) -> String {
        String::from_utf8_lossy(&self.body).into_owned()
    }
}

/// `Err` only when no answer came (no connection, a timeout, a cut-off body).
pub trait Fetch {
    fn get(&self, url: &str, headers: &[(&str, &str)], timeout: f64) -> Res<Reply>;
    /// (calls made, body bytes received) so far
    fn used(&self) -> (u64, u64) {
        (0, 0)
    }
}

/// The real transport. `RECORDER_HOST_MAP` ("api.indstocks.com=http://127.0.0.1:9900,...") sends a host's calls
/// somewhere else: only for trying the jobs against a stand-in server.
pub struct Http {
    agent: ureq::Agent,
    map: Vec<(String, String)>,
    calls: Cell<u64>,
    bytes: Cell<u64>,
}

impl Default for Http {
    fn default() -> Self {
        let map: Vec<(String, String)> = std::env::var("RECORDER_HOST_MAP")
            .unwrap_or_default()
            .split(',')
            .filter_map(|p| p.split_once('=').map(|(a, b)| (a.trim().to_string(), b.trim().trim_end_matches('/').to_string())))
            .collect();
        let mut b = ureq::AgentBuilder::new().max_idle_connections_per_host(1).redirects(5);
        if map.is_empty() {
            if let Some(p) = feeds::http::env_proxy("https", "api.indstocks.com", 443).and_then(|p| ureq::Proxy::new(&p).ok()) {
                b = b.proxy(p);
            }
        }
        Http { agent: b.build(), map, calls: Cell::new(0), bytes: Cell::new(0) }
    }
}

/// The most a source may send (the largest expected is NSE's F&O file, about 2 MB zipped, and the broker's
/// instrument list, tens of MB).
const MAX_BODY: u64 = 80 * 1024 * 1024;

impl Fetch for Http {
    fn get(&self, url: &str, headers: &[(&str, &str)], timeout: f64) -> Res<Reply> {
        let mut target = url.to_string();
        for (host, to) in &self.map {
            if let Some(rest) = url.strip_prefix(&format!("https://{host}")) {
                target = format!("{to}{rest}");
            }
        }
        let token = headers.iter().find(|(k, _)| *k == "Authorization").map_or("", |(_, v)| *v);
        feeds::pace::before(url, token).map_err(|e| short(&e))?;
        let mut req = self.agent.get(&target).timeout(Duration::from_secs_f64(timeout));
        for (k, v) in headers {
            req = req.set(k, v);
        }
        self.calls.set(self.calls.get() + 1);
        let res = match req.call() {
            Ok(r) | Err(ureq::Error::Status(_, r)) => r,
            Err(ureq::Error::Transport(t)) => return Err(short(&t.to_string())),
        };
        let status = res.status();
        let cookies = res.all("set-cookie").iter().filter_map(|c| c.split(';').next()).map(|c| c.trim().to_string()).collect();
        let retry_after = res.header("retry-after").and_then(|v| v.trim().parse().ok());
        feeds::pace::after(url, token, status, retry_after);
        let mut body = vec![];
        res.into_reader().take(MAX_BODY).read_to_end(&mut body).map_err(|e| short(&e.to_string()))?;
        self.bytes.set(self.bytes.get() + body.len() as u64);
        Ok(Reply { status, body, cookies, retry_after })
    }
    fn used(&self) -> (u64, u64) {
        (self.calls.get(), self.bytes.get())
    }
}

/// The first line of an error, short enough for a table cell.
pub fn short(t: &str) -> String {
    t.lines().next().unwrap_or("").chars().take(200).collect()
}

/// A page any browser could open: 200 or an error that says what came instead.
pub fn page(f: &dyn Fetch, url: &str, referer: Option<&str>, timeout: f64) -> Res<Vec<u8>> {
    let mut h = vec![("User-Agent", BROWSER), ("Accept", "*/*"), ("Accept-Language", "en-US,en;q=0.9")];
    if let Some(r) = referer {
        h.push(("Referer", r));
    }
    let r = f.get(url, &h, timeout)?;
    match r.status {
        200 if !r.body.is_empty() => Ok(r.body),
        200 => Err("empty answer".into()),
        404 => Err("404: no such file (not published yet, or a holiday)".into()),
        s => Err(format!("HTTP {s}")),
    }
}

/// NSE's website has two addresses; its data pages want the cookies its home page sets.
pub const NSE_SITES: [&str; 2] = ["https://www.nseindia.com", "https://www.nseindia.in"];

/// A JSON page of NSE's website (`path` such as "/api/marketStatus"), from the first of its addresses that answers.
pub fn nse_json(f: &dyn Fetch, path: &str) -> Res<serde_json::Value> {
    let mut why = vec![];
    for site in NSE_SITES {
        let got = (|| -> Res<serde_json::Value> {
            let base = [("User-Agent", BROWSER), ("Accept", "*/*"), ("Accept-Language", "en-US,en;q=0.9")];
            // the home page may refuse and still set the cookies
            let cookies = f.get(&format!("{site}/"), &base, 12.0)?.cookies.join("; ");
            let referer = format!("{site}/");
            let mut h = base.to_vec();
            h.push(("Referer", &referer));
            if !cookies.is_empty() {
                h.push(("Cookie", &cookies));
            }
            let r = f.get(&format!("{site}{path}"), &h, 15.0)?;
            if r.status != 200 {
                return Err(format!("HTTP {}", r.status));
            }
            serde_json::from_slice(&r.body).map_err(|_| "not JSON (a block page?)".to_string())
        })();
        match got {
            Ok(v) => return Ok(v),
            Err(e) => why.push(format!("{}: {e}", site.trim_start_matches("https://"))),
        }
    }
    Err(why.join("; "))
}

/// (name, compression method, packed bytes) of each file in a zip archive.
pub fn zip_members(raw: &[u8]) -> Res<Vec<(String, u16, &[u8])>> {
    let bad = || "not a zip file".to_string();
    let u16_at = |p: usize| raw.get(p..p + 2).map(|b| u16::from_le_bytes([b[0], b[1]]) as usize).ok_or_else(bad);
    let u32_at = |p: usize| raw.get(p..p + 4).map(|b| u32::from_le_bytes([b[0], b[1], b[2], b[3]]) as usize).ok_or_else(bad);
    let lo = raw.len().saturating_sub(65_557);
    let end = (lo..raw.len().saturating_sub(21)).rev().find(|&i| raw[i..].starts_with(b"PK\x05\x06")).ok_or_else(bad)?;
    let (n, mut p) = (u16_at(end + 10)?, u32_at(end + 16)?);
    let mut out = vec![];
    for _ in 0..n {
        if !raw.get(p..).is_some_and(|x| x.starts_with(b"PK\x01\x02")) {
            return Err(bad());
        }
        let (method, csize) = (u16_at(p + 10)?, u32_at(p + 20)?);
        let (nl, xl, cl, local) = (u16_at(p + 28)?, u16_at(p + 30)?, u16_at(p + 32)?, u32_at(p + 42)?);
        let name = String::from_utf8_lossy(raw.get(p + 46..p + 46 + nl).ok_or_else(bad)?).into_owned();
        let start = local + 30 + u16_at(local + 26)? + u16_at(local + 28)?;
        out.push((name, method as u16, raw.get(start..start + csize).ok_or_else(bad)?));
        p += 46 + nl + xl + cl;
    }
    Ok(out)
}

/// A zip member's bytes as they unpack (so a 10 MB file is read line by line, never held whole).
pub fn unpack<'a>(method: u16, data: &'a [u8]) -> Res<Box<dyn Read + 'a>> {
    match method {
        0 => Ok(Box::new(data)),
        8 => Ok(Box::new(flate2::read::DeflateDecoder::new(data))),
        m => Err(format!("zip method {m} is not supported")),
    }
}
