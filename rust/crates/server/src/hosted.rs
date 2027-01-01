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
//! * the engines can also run on another machine ("engines on server 2", `app::indices::RemoteEngines`): each
//!   entry then names that machine's private address, and the secret is one both machines keep in a file.

use std::io::{self, BufRead, BufReader, Read, Write};
use std::net::{IpAddr, SocketAddr, TcpStream, ToSocketAddrs};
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
    /// where the engine listens: 127.0.0.1 when this desk started it, the other server's private address when the
    /// engines run there
    pub host: String,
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

/// Requests this desk answers itself whichever index is picked: the Stocks side is one place, with one simulator, one
/// picker and one option chain, so none of it depends on the index switch.
pub fn stays_here(target: &str) -> bool {
    let (path, query) = target.split_once('?').unwrap_or((target, ""));
    // the market calendar, the brokers' login and the stops at Groww are one for every index; so are the stocks behind the
    // indices, read in one call for all of them
    path.starts_with("/data/upkeep/") || matches!(path, "/data/fno_stocks" | "/data/stock_chain" | "/data/stock_chart" | "/data/stock_picks" | "/data/index_map" | "/data/main_algo") || query.split('&').any(|kv| kv == "book=stocks")
}

/// Groww's connection, orders and positions, which only this desk has: its token opens real orders, so it is kept on one
/// server and no engine gets it.
pub const GROWW_PATH: &str = "/data/groww";

/// What this desk says when an order, or a change of the connection, is asked for from another index's page.
pub const GROWW_ELSEWHERE: &str = "Groww is worked from the Nifty page: open it from the index list, then send this again. Nothing was sent to Groww.";

/// A question about Groww's state asked from another index's page: this desk answers it. A question only: what places,
/// changes or cancels an order is a POST, and none of those passes here.
pub fn asks_groww(method: &str, target: &str) -> bool {
    method == "GET" && target.split('?').next() == Some(GROWW_PATH)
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
/// The guest's mark goes on: whoever sends it can only get less.
const FORWARD_HEADERS: [&str; 6] = ["Accept", "Accept-Encoding", "Content-Type", "Last-Event-ID", "User-Agent", crate::guest::HEADER];

/// Response headers not copied back (they describe the engine's connection, not the answer).
const HOP_HEADERS: [&str; 5] = ["connection", "keep-alive", "transfer-encoding", "date", "server"];

/// An engine's answer, read whole.
pub struct Upstream {
    pub status: u16,
    pub headers: Vec<(String, String)>,
    pub body: Vec<u8>,
}

/// The engine's address: `host` is an IP address (127.0.0.1, or the other server's private address) or a name.
pub fn engine_addr(host: &str, port: u16) -> io::Result<SocketAddr> {
    let h = host.trim().trim_start_matches('[').trim_end_matches(']');
    if let Ok(ip) = h.parse::<IpAddr>() {
        return Ok(SocketAddr::new(ip, port));
    }
    (h, port).to_socket_addrs()?.next().ok_or_else(|| io::Error::new(io::ErrorKind::NotFound, format!("no address for the engine host {host}")))
}

/// Opens a connection to the engine and sends the request head (and body).
#[allow(clippy::too_many_arguments)]
pub fn open(host: &str, port: u16, method: &str, target: &str, headers: &[(String, String)], body: &[u8], key: &str, read_timeout: Duration) -> io::Result<TcpStream> {
    let addr = engine_addr(host, port)?;
    let mut s = TcpStream::connect_timeout(&addr, Duration::from_secs(2))?;
    let _ = s.set_nodelay(true);
    s.set_read_timeout(Some(read_timeout))?;
    s.set_write_timeout(Some(Duration::from_secs(30)))?;
    let mut head = format!("{method} {target} HTTP/1.1\r\nHost: {addr}\r\nConnection: close\r\n{INTERNAL_HEADER}: {key}\r\n");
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
pub fn fetch(host: &str, port: u16, method: &str, target: &str, headers: &[(String, String)], body: &[u8], key: &str) -> io::Result<Upstream> {
    fetch_within(host, port, method, target, headers, body, key, read_limit(method, target))
}

/// [`fetch`] that gives up when the engine is silent for `limit`.
#[allow(clippy::too_many_arguments)]
pub fn fetch_within(host: &str, port: u16, method: &str, target: &str, headers: &[(String, String)], body: &[u8], key: &str, limit: Duration) -> io::Result<Upstream> {
    let s = open(host, port, method, target, headers, body, key, limit)?;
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
    fn the_stocks_side_is_one_desk() {
        for t in ["/data/simlab?book=stocks", "/data/simlab?x=1&book=stocks", "/data/stock_picks", "/data/stock_picks?refresh=1", "/data/stock_chain?symbol=TCS", "/data/fno_stocks", "/data/quote?code=NFO:1&book=stocks", "/data/upkeep/days", "/data/index_map?index=banknifty", "/data/main_algo"] {
            assert!(stays_here(t), "{t}");
        }
        for t in ["/data/simlab", "/data/simlab?source_mode=live", "/data/view", "/data/algo", "/data/simlab?book=fno"] {
            assert!(!stays_here(t), "{t}");
        }
    }

    #[test]
    fn groww_is_read_here_from_every_index_and_worked_from_nifty_alone() {
        for t in ["/data/groww", "/data/groww?sync=0&segment=FNO", "/data/groww?sync=1&segment=FNO"] {
            assert!(asks_groww("GET", t), "{t}");
            assert!(!asks_groww("POST", t), "{t}: an order is never a question");
            // so a POST without book=stocks is still another index's, and is turned down (webui::do_post)
            assert!(!stays_here(t), "{t}");
        }
        for t in ["/data/growwx", "/data/groww/x", "/data/broker", "/data/view?x=/data/groww"] {
            assert!(!asks_groww("GET", t), "{t}");
        }
    }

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

    #[test]
    fn engine_addresses() {
        assert_eq!(engine_addr("127.0.0.1", 8771).unwrap(), SocketAddr::from(([127, 0, 0, 1], 8771)));
        assert_eq!(engine_addr(" 10.0.0.244 ", 8775).unwrap(), SocketAddr::from(([10, 0, 0, 244], 8775)));
        assert_eq!(engine_addr("[::1]", 9).unwrap().port(), 9);
        assert!(engine_addr("localhost", 1).unwrap().ip().is_loopback());
    }

    /// A request forwarded to an engine at a host and port: the secret goes along, the client's cookies do not.
    #[test]
    fn fetch_from_an_engine_at_a_host() {
        use std::io::Write as _;
        let l = std::net::TcpListener::bind(("127.0.0.1", 0)).unwrap();
        let port = l.local_addr().unwrap().port();
        let server = std::thread::spawn(move || {
            let (s, _) = l.accept().unwrap();
            let mut r = BufReader::new(s.try_clone().unwrap());
            let mut head = String::new();
            loop {
                let mut line = String::new();
                if r.read_line(&mut line).unwrap() == 0 || line == "\r\n" {
                    break;
                }
                head.push_str(&line);
            }
            let mut s = s;
            s.write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\nServer: x\r\n\r\nok").unwrap();
            head
        });
        let hs = vec![("Cookie".to_string(), "desk_session=abc".to_string()), ("Accept".to_string(), "*/*".to_string())];
        let up = fetch("127.0.0.1", port, "GET", "/data/algo", &hs, b"", "sekrit").unwrap();
        assert_eq!((up.status, up.body.as_slice()), (200, &b"ok"[..]));
        assert!(up.headers.iter().all(|(n, _)| !n.eq_ignore_ascii_case("server")));
        let head = server.join().unwrap();
        assert!(head.starts_with("GET /data/algo HTTP/1.1\r\n"), "{head}");
        assert!(head.contains(&format!("Host: 127.0.0.1:{port}\r\n")), "{head}");
        assert!(head.contains("X-Desk-Internal: sekrit\r\n") && head.contains("Accept: */*\r\n"), "{head}");
        assert!(!head.contains("desk_session"), "{head}");
    }
}
