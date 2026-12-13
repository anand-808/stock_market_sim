//! The broker HTTP layer shared by the Indstocks feed and the Groww client.
//!
//! Python calls `requests.get` / `requests.request` at module level, which builds a new `Session` (and so a new
//! TCP + TLS connection) for every call. Here every broker host gets ONE persistent `ureq::Agent` for the life of
//! the process (keep-alive, connection reuse, gzip), kept in a registry keyed by scheme and host. Proxies come from
//! the environment like `requests` does (`HTTPS_PROXY`/`HTTP_PROXY`/`ALL_PROXY`, honouring `NO_PROXY`).
//!
//! Opt-in timing: [`set_http_timing`] turns on a bounded ring buffer of [`HttpTiming`] records (method, path
//! without query, status, total milliseconds, whether a new connection was opened, body bytes) that the server
//! can read with [`http_timings`] / [`http_timings_since`] to report broker calls per refresh and their latency.

use once_cell::sync::Lazy;
use parking_lot::Mutex;
use serde_json::{json, Map, Value};
use std::cell::Cell;
use std::collections::{HashMap, VecDeque};
use std::io::Read;
use std::net::{SocketAddr, ToSocketAddrs};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::time::{Duration, Instant};

/// One HTTP response, body fully read (so the connection goes back to the pool).
#[derive(Clone, Debug, Default, PartialEq)]
pub struct HttpResponse {
    pub status: u16,
    /// Header names in lower case, in the order received.
    pub headers: Vec<(String, String)>,
    pub body: Vec<u8>,
}

impl HttpResponse {
    pub fn new(status: u16, body: impl Into<Vec<u8>>) -> Self {
        HttpResponse { status, headers: vec![], body: body.into() }
    }

    /// A JSON response (what the Python fakes build with `json_data=`).
    pub fn json(status: u16, v: &Value) -> Self {
        HttpResponse::new(status, dcore::pyjson::py_dumps(v, None).into_bytes())
    }

    pub fn with_header(mut self, name: &str, value: &str) -> Self {
        self.headers.push((name.to_ascii_lowercase(), value.to_string()));
        self
    }

    /// `resp.headers.get(name)` (case-insensitive).
    pub fn header(&self, name: &str) -> Option<&str> {
        let n = name.to_ascii_lowercase();
        self.headers.iter().find(|(k, _)| *k == n).map(|(_, v)| v.as_str())
    }

    /// `resp.text` (UTF-8, invalid bytes replaced).
    pub fn text(&self) -> String {
        String::from_utf8_lossy(&self.body).into_owned()
    }

    /// `resp.json()`: Python's json also reads NaN/Infinity (they become null here).
    pub fn parse_json(&self) -> Result<Value, String> {
        match serde_json::from_slice(&self.body) {
            Ok(v) => Ok(v),
            Err(e) => match std::str::from_utf8(&self.body) {
                Ok(t) => store::util::py_loads(t).map_err(|_| e.to_string()),
                Err(_) => Err(e.to_string()),
            },
        }
    }
}

/// `urllib.parse.quote_plus` (what `requests` uses for query parameters).
pub fn quote_plus(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for &b in s.as_bytes() {
        match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'_' | b'.' | b'-' | b'~' => out.push(b as char),
            b' ' => out.push('+'),
            _ => out.push_str(&format!("%{b:02X}")),
        }
    }
    out
}

/// `str(value)` of a query parameter value (ints as digits, floats as repr, text as is).
pub fn param_text(v: &Value) -> String {
    misc::util::py_str(v)
}

/// The URL `requests` sends for `url` and `params` (`urlencode(params)` appended; None values dropped).
pub fn build_url(url: &str, params: &[(String, Value)]) -> String {
    let query: Vec<String> = params
        .iter()
        .filter(|(_, v)| !v.is_null())
        .map(|(k, v)| format!("{}={}", quote_plus(k), quote_plus(&param_text(v))))
        .collect();
    if query.is_empty() {
        return url.to_string();
    }
    let sep = if url.contains('?') { '&' } else { '?' };
    format!("{url}{sep}{}", query.join("&"))
}

/// Ordered query parameters, as a Python dict literal would give them.
pub fn params(pairs: &[(&str, Value)]) -> Vec<(String, Value)> {
    pairs.iter().map(|(k, v)| (k.to_string(), v.clone())).collect()
}

/// The parameters as a JSON object (for recording requests in tests).
pub fn params_json(params: &[(String, Value)]) -> Value {
    let mut m = Map::new();
    for (k, v) in params {
        m.insert(k.clone(), v.clone());
    }
    Value::Object(m)
}

// --------------------------------------------------------------------------------------------
// timing ring buffer
// --------------------------------------------------------------------------------------------

/// One timed broker call.
#[derive(Clone, Debug, PartialEq)]
pub struct HttpTiming {
    /// Increasing number of the call (1, 2, ...), for reading only the newer ones.
    pub seq: u64,
    /// Unix time the call started.
    pub started: f64,
    pub method: String,
    pub host: String,
    /// The path without the query string.
    pub path: String,
    /// HTTP status; 0 when the call failed before a response arrived.
    pub status: u16,
    pub total_ms: f64,
    /// Whether the call had to open a new connection (DNS lookup + connect + TLS); None when unknown.
    pub new_connection: Option<bool>,
    /// Body bytes received (after gzip decoding).
    pub bytes: usize,
    pub error: Option<String>,
}

impl HttpTiming {
    pub fn to_json(&self) -> Value {
        json!({
            "seq": self.seq,
            "started": self.started,
            "method": self.method,
            "host": self.host,
            "path": self.path,
            "status": self.status,
            "total_ms": self.total_ms,
            "new_connection": self.new_connection,
            "bytes": self.bytes,
            "error": self.error,
        })
    }
}

/// How many timed calls are kept.
pub const HTTP_TIMING_CAPACITY: usize = 512;

static TIMING_ON: AtomicBool = AtomicBool::new(false);
static TIMING_SEQ: AtomicU64 = AtomicU64::new(0);
static TIMINGS: Lazy<Mutex<VecDeque<HttpTiming>>> = Lazy::new(|| Mutex::new(VecDeque::with_capacity(64)));

/// Turn the timing ring buffer on or off (off by default).
pub fn set_http_timing(on: bool) {
    TIMING_ON.store(on, Ordering::Relaxed);
}

pub fn http_timing_enabled() -> bool {
    TIMING_ON.load(Ordering::Relaxed)
}

/// Every kept timing, oldest first.
pub fn http_timings() -> Vec<HttpTiming> {
    TIMINGS.lock().iter().cloned().collect()
}

/// The kept timings with `seq > after`, oldest first.
pub fn http_timings_since(after: u64) -> Vec<HttpTiming> {
    TIMINGS.lock().iter().filter(|t| t.seq > after).cloned().collect()
}

/// The sequence number of the latest timed call (0 before any).
pub fn http_timing_seq() -> u64 {
    TIMING_SEQ.load(Ordering::Relaxed)
}

pub fn clear_http_timings() {
    TIMINGS.lock().clear();
}

fn record_timing(mut t: HttpTiming) {
    t.seq = TIMING_SEQ.fetch_add(1, Ordering::Relaxed) + 1;
    let mut q = TIMINGS.lock();
    if q.len() >= HTTP_TIMING_CAPACITY {
        q.pop_front();
    }
    q.push_back(t);
}

// --------------------------------------------------------------------------------------------
// one agent per host
// --------------------------------------------------------------------------------------------

thread_local! {
    /// Set by the resolver: ureq resolves the host only when it opens a new connection (on the calling thread).
    static RESOLVED: Cell<bool> = const { Cell::new(false) };
}

struct MarkingResolver;

impl ureq::Resolver for MarkingResolver {
    fn resolve(&self, netloc: &str) -> std::io::Result<Vec<SocketAddr>> {
        RESOLVED.with(|c| c.set(true));
        netloc.to_socket_addrs().map(|it| it.collect())
    }
}

static AGENTS: Lazy<Mutex<HashMap<String, ureq::Agent>>> = Lazy::new(|| Mutex::new(HashMap::new()));

/// (scheme, host, port) of an http(s) URL.
pub fn split_url(url: &str) -> Option<(String, String, u16, String)> {
    let (scheme, rest) = url.split_once("://")?;
    let scheme = scheme.to_ascii_lowercase();
    let end = rest.find(['/', '?', '#']).unwrap_or(rest.len());
    let (authority, tail) = rest.split_at(end);
    let authority = authority.rsplit('@').next().unwrap_or(authority);
    let default_port = match scheme.as_str() {
        "https" | "wss" => 443,
        _ => 80,
    };
    let (host, port) = if let Some(stripped) = authority.strip_prefix('[') {
        let (h, p) = stripped.split_once(']')?;
        (h.to_string(), p.strip_prefix(':').and_then(|p| p.parse().ok()).unwrap_or(default_port))
    } else {
        match authority.rsplit_once(':') {
            Some((h, p)) => (h.to_string(), p.parse().ok()?),
            None => (authority.to_string(), default_port),
        }
    };
    let path = tail.split(['?', '#']).next().unwrap_or("");
    let path = if path.is_empty() { "/".to_string() } else { path.to_string() };
    Some((scheme, host.to_ascii_lowercase(), port, path))
}

fn env_any(names: &[&str]) -> Option<String> {
    names.iter().find_map(|n| std::env::var(n).ok().filter(|v| !v.trim().is_empty()))
}

/// `requests`' `should_bypass_proxies`: NO_PROXY entries match the host or a domain suffix; `*` matches all.
fn bypass_proxy(host: &str, port: u16) -> bool {
    let Some(list) = env_any(&["no_proxy", "NO_PROXY"]) else { return false };
    for raw in list.split(',') {
        let entry = raw.trim().to_ascii_lowercase();
        if entry.is_empty() {
            continue;
        }
        if entry == "*" {
            return true;
        }
        let (name, eport) = match entry.rsplit_once(':') {
            Some((n, p)) if p.chars().all(|c| c.is_ascii_digit()) && !n.contains(':') => (n.to_string(), p.parse::<u16>().ok()),
            _ => (entry.clone(), None),
        };
        if eport.is_some_and(|p| p != port) {
            continue;
        }
        let name = name.trim_start_matches('.');
        if host == name || host.ends_with(&format!(".{name}")) {
            return true;
        }
    }
    false
}

/// The environment proxy for a URL, as `requests` would pick it.
pub fn env_proxy(scheme: &str, host: &str, port: u16) -> Option<String> {
    if bypass_proxy(host, port) {
        return None;
    }
    match scheme {
        "https" | "wss" => env_any(&["https_proxy", "HTTPS_PROXY", "all_proxy", "ALL_PROXY"]),
        _ => env_any(&["http_proxy", "HTTP_PROXY", "all_proxy", "ALL_PROXY"]),
    }
}

/// The process-wide agent for this URL's host (created on first use and kept).
pub fn agent_for(url: &str) -> ureq::Agent {
    let (scheme, host, port, _) = split_url(url).unwrap_or(("https".into(), String::new(), 443, "/".into()));
    let key = format!("{scheme}://{host}:{port}");
    let mut agents = AGENTS.lock();
    if let Some(a) = agents.get(&key) {
        return a.clone();
    }
    let mut b = ureq::AgentBuilder::new()
        .resolver(MarkingResolver)
        .max_idle_connections_per_host(4)
        .no_delay(true)
        .redirects(30)
        .user_agent(concat!("optionselling-desk/", env!("CARGO_PKG_VERSION")));
    if let Some(p) = env_proxy(&scheme, &host, port) {
        if let Ok(proxy) = ureq::Proxy::new(&p) {
            b = b.proxy(proxy);
        }
    }
    let agent = b.build();
    agents.insert(key, agent.clone());
    agent
}

/// Why a request got no HTTP response (Python: a `requests` exception).
#[derive(Clone, Debug, PartialEq)]
pub struct HttpError(pub String);

impl std::fmt::Display for HttpError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

fn read_all(res: ureq::Response) -> Result<(u16, Vec<(String, String)>, Vec<u8>), HttpError> {
    let status = res.status();
    let headers = res
        .headers_names()
        .into_iter()
        .filter_map(|n| res.header(&n).map(|v| (n.to_ascii_lowercase(), v.to_string())))
        .collect();
    let mut body = vec![];
    res.into_reader().take(256 * 1024 * 1024).read_to_end(&mut body).map_err(|e| HttpError(e.to_string()))?;
    Ok((status, headers, body))
}

/// One HTTP call over the host's persistent agent. Any status is a response (Python never raises on status here);
/// a failure to connect, a timeout or a broken body is an [`HttpError`]. `timeout` is the whole call's limit in
/// seconds (Python's `timeout=` limits the connect and each read instead).
pub fn http_call(method: &str, url: &str, headers: &[(String, String)], body: Option<&[u8]>, timeout: f64) -> Result<HttpResponse, HttpError> {
    let agent = agent_for(url);
    let mut req = agent.request(method, url).timeout(Duration::from_secs_f64(timeout.max(0.001)));
    for (k, v) in headers {
        req = req.set(k, v);
    }
    let timing = http_timing_enabled();
    let started_wall = dcore::clock::wall_time();
    let t0 = Instant::now();
    RESOLVED.with(|c| c.set(false));
    let result = match body {
        Some(b) => req.send_bytes(b),
        None => req.call(),
    };
    let out = match result {
        Ok(res) | Err(ureq::Error::Status(_, res)) => read_all(res),
        Err(ureq::Error::Transport(t)) => Err(HttpError(t.to_string())),
    };
    if timing {
        let (_, host, _, path) = split_url(url).unwrap_or_default();
        let (status, bytes, error) = match &out {
            Ok((s, _, b)) => (*s, b.len(), None),
            Err(e) => (0, 0, Some(e.0.clone())),
        };
        record_timing(HttpTiming {
            seq: 0,
            started: started_wall,
            method: method.to_string(),
            host,
            path,
            status,
            total_ms: t0.elapsed().as_secs_f64() * 1000.0,
            new_connection: Some(RESOLVED.with(|c| c.get())),
            bytes,
            error,
        });
    }
    let (status, headers, body) = out?;
    Ok(HttpResponse { status, headers, body })
}

/// HTTP reason phrase for a status (`requests`' `HTTPError` text).
pub fn reason_phrase(status: u16) -> &'static str {
    match status {
        400 => "Bad Request",
        401 => "Unauthorized",
        403 => "Forbidden",
        404 => "Not Found",
        405 => "Method Not Allowed",
        408 => "Request Timeout",
        409 => "Conflict",
        429 => "Too Many Requests",
        500 => "Internal Server Error",
        502 => "Bad Gateway",
        503 => "Service Unavailable",
        504 => "Gateway Timeout",
        _ => "",
    }
}
