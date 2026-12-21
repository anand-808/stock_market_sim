//! The index selector's other desks, served behind this one (one page, one address, one login).
//!
//! Each index of the selector (Sensex, Fin Nifty, Midcap Select, Next 50) runs as its own engine: the same binary
//! with `--underlying <key> ui` on a local port, started and watched by the Nifty desk (`app::indices`). This
//! module is the server half:
//!
//! * the page names its index in the `desk_index` cookie (desk.js); a request whose cookie names a hosted index
//!   passes this desk's login gate and is then forwarded, as it came, to that index's engine, and the engine's
//!   answer goes back to the page. Static files, the login and `/auth/*` stay with this desk.
//! * every forwarded request carries [`INTERNAL_HEADER`] with a secret made for this run; an engine started with
//!   `OPTIONSELLING_INTERNAL_KEY` answers nothing without it, so only this desk (not another program on the
//!   machine) reaches the engines, which run without a login of their own on 127.0.0.1.
//! * an engine that is not up (starting, or restarting after a crash) answers 503 with a short message.

use std::io::{self, BufRead, BufReader, Read, Write};
use std::net::{SocketAddr, TcpStream};
use std::time::Duration;

/// The header that carries the run's secret from this desk to an engine.
pub const INTERNAL_HEADER: &str = "X-Desk-Internal";

/// The cookie the page keeps its index in.
pub const INDEX_COOKIE: &str = "desk_index";

/// One index served by an engine of its own.
#[derive(Clone, Debug)]
pub struct HostedIndex {
    pub key: String,
    pub label: String,
    pub port: u16,
}

/// The engines behind this desk and the secret they expect.
#[derive(Clone, Debug)]
pub struct HostedDesks {
    pub entries: Vec<HostedIndex>,
    pub internal_key: String,
}

impl HostedDesks {
    pub fn get(&self, key: &str) -> Option<&HostedIndex> {
        self.entries.iter().find(|e| e.key == key)
    }
}

/// The `desk_index` value of a Cookie header (lower case), if any.
pub fn desk_index(cookie: Option<&str>) -> Option<String> {
    let cookie = cookie?;
    for part in cookie.split(';') {
        let mut kv = part.splitn(2, '=');
        let (Some(k), Some(v)) = (kv.next(), kv.next()) else { continue };
        if k.trim() == INDEX_COOKIE {
            let v = v.trim().trim_matches('"').to_ascii_lowercase();
            if !v.is_empty() && v.len() <= 32 && v.bytes().all(|b| b.is_ascii_alphanumeric()) {
                return Some(v);
            }
        }
    }
    None
}

/// Compares two secrets without stopping at the first difference.
pub fn same_secret(a: &str, b: &str) -> bool {
    let (a, b) = (a.as_bytes(), b.as_bytes());
    if a.len() != b.len() || a.is_empty() {
        return false;
    }
    a.iter().zip(b).fold(0u8, |acc, (x, y)| acc | (x ^ y)) == 0
}

/// Request headers passed on to the engine (the rest, such as the client's cookies and any copy of the
/// internal header, are dropped; the engine needs neither).
const FORWARD_HEADERS: [&str; 5] = ["Accept", "Accept-Encoding", "Content-Type", "Last-Event-ID", "User-Agent"];

/// Response headers not copied back (they describe the engine's connection, not the answer).
const HOP_HEADERS: [&str; 5] = ["connection", "keep-alive", "transfer-encoding", "date", "server"];

/// An engine's answer, read whole.
pub struct Upstream {
    pub status: u16,
    pub headers: Vec<(String, String)>,
    pub body: Vec<u8>,
}

/// Opens a connection to the engine and sends the request head (and body).
pub fn open(port: u16, method: &str, target: &str, headers: &[(String, String)], body: &[u8], key: &str, read_timeout: Duration) -> io::Result<TcpStream> {
    let addr = SocketAddr::from(([127, 0, 0, 1], port));
    let mut s = TcpStream::connect_timeout(&addr, Duration::from_secs(2))?;
    let _ = s.set_nodelay(true);
    s.set_read_timeout(Some(read_timeout))?;
    s.set_write_timeout(Some(Duration::from_secs(30)))?;
    let mut head = format!("{method} {target} HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nConnection: close\r\n{INTERNAL_HEADER}: {key}\r\n");
    for (n, v) in headers {
        if FORWARD_HEADERS.iter().any(|f| f.eq_ignore_ascii_case(n)) && !v.contains(['\r', '\n']) {
            head.push_str(&format!("{n}: {v}\r\n"));
        }
    }
    if method == "POST" || !body.is_empty() {
        head.push_str(&format!("Content-Length: {}\r\n", body.len()));
    }
    head.push_str("\r\n");
    s.write_all(head.as_bytes())?;
    if !body.is_empty() {
        s.write_all(body)?;
    }
    s.flush()?;
    Ok(s)
}

/// Reads the status line and headers of the engine's answer.
pub fn read_head(r: &mut BufReader<TcpStream>) -> io::Result<(u16, Vec<(String, String)>)> {
    let mut line = String::new();
    r.read_line(&mut line)?;
    let status: u16 = line
        .split_whitespace()
        .nth(1)
        .and_then(|c| c.parse().ok())
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidData, format!("bad status line from the engine: {line:?}")))?;
    let mut headers = vec![];
    loop {
        line.clear();
        if r.read_line(&mut line)? == 0 {
            break;
        }
        let l = line.trim_end_matches(['\r', '\n']);
        if l.is_empty() {
            break;
        }
        if let Some((n, v)) = l.split_once(':') {
            headers.push((n.trim().to_string(), v.trim().to_string()));
        }
    }
    Ok((status, headers))
}

/// How long this desk waits for an engine's answer. A desk action (history download, training: a POST) can
/// take minutes. A read (a GET, or the market view the page asks for by POST) comes back in seconds; one that has not after a minute will not, and waiting the
/// full ten minutes kept this desk's connection thread (and the page's connection behind it) busy for nothing,
/// so a stuck engine used up connections until the whole desk stopped answering.
pub fn read_limit(method: &str, target: &str) -> Duration {
    let path = target.split('?').next().unwrap_or(target);
    if method.eq_ignore_ascii_case("GET") || method.eq_ignore_ascii_case("HEAD") || path == "/data/view" {
        Duration::from_secs(60)
    } else {
        Duration::from_secs(600)
    }
}

/// Forwards one request and reads the whole answer (the engine closes the connection after it).
pub fn fetch(port: u16, method: &str, target: &str, headers: &[(String, String)], body: &[u8], key: &str) -> io::Result<Upstream> {
    let s = open(port, method, target, headers, body, key, read_limit(method, target))?;
    let mut r = BufReader::new(s);
    let (status, mut headers) = read_head(&mut r)?;
    let length = headers.iter().find(|(n, _)| n.eq_ignore_ascii_case("content-length")).and_then(|(_, v)| v.parse::<usize>().ok());
    let mut body = vec![];
    match length {
        Some(n) => {
            body.resize(n, 0);
            r.read_exact(&mut body)?;
        }
        None => {
            r.read_to_end(&mut body)?;
        }
    }
    headers.retain(|(n, _)| !HOP_HEADERS.contains(&n.to_ascii_lowercase().as_str()) && !n.eq_ignore_ascii_case("content-length"));
    Ok(Upstream { status, headers, body })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_wait_a_minute_actions_ten() {
        assert_eq!(read_limit("GET", "/data/algo"), Duration::from_secs(60));
        assert_eq!(read_limit("get", "/data/chart?days=5"), Duration::from_secs(60));
        assert_eq!(read_limit("POST", "/data/view"), Duration::from_secs(60));
        assert_eq!(read_limit("POST", "/data/history"), Duration::from_secs(600));
    }

    #[test]
    fn cookie_and_secret() {
        assert_eq!(desk_index(Some("a=1; desk_index=Sensex; b=2")), Some("sensex".into()));
        assert_eq!(desk_index(Some("desk_index=")), None);
        assert_eq!(desk_index(Some("desk_index=../x")), None);
        assert_eq!(desk_index(Some("x_desk_index=sensex")), None);
        assert_eq!(desk_index(None), None);
        assert!(same_secret("abc", "abc"));
        assert!(!same_secret("abc", "abd"));
        assert!(!same_secret("", ""));
        assert!(!same_secret("abc", "abcd"));
    }
}
