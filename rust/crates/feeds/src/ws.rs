//! A small WebSocket client (RFC 6455) for the Indstocks price stream: `ws://` and `wss://` (rustls), an optional
//! HTTP CONNECT proxy from the environment, text frames, ping/pong keep-alive.
//!
//! Python uses `websocket.WebSocketApp(...).run_forever(ping_interval=20, ping_timeout=10)`. Here the feed's
//! stream thread drives a [`WsConn`] itself: [`WsConn::recv`] waits a short while for the next message, sends a
//! ping every `ping_interval` and fails with "ping/pong timed out" when no pong arrives within `ping_timeout`.
//! Tests swap in their own [`WsConnector`].

use base64::Engine;
use std::io::{Read, Write};
use std::net::{TcpStream, ToSocketAddrs};
use std::sync::Arc;
use std::time::{Duration, Instant};

/// A stream failure; `status_code` is set when the server refused the upgrade with an HTTP status.
#[derive(Clone, Debug, PartialEq)]
pub struct WsError {
    pub message: String,
    pub status_code: Option<u16>,
}

impl WsError {
    pub fn new(message: impl Into<String>) -> Self {
        WsError { message: message.into(), status_code: None }
    }
}

impl std::fmt::Display for WsError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.message)
    }
}

impl From<std::io::Error> for WsError {
    fn from(e: std::io::Error) -> Self {
        WsError::new(e.to_string())
    }
}

#[derive(Clone, Debug, PartialEq)]
pub enum WsEvent {
    Text(String),
    /// The server closed the connection.
    Closed,
}

/// An open connection.
pub trait WsConn: Send {
    fn send_text(&mut self, text: &str) -> Result<(), WsError>;
    /// The next message, waiting up to `wait`; `Ok(None)` when nothing arrived in time.
    fn recv(&mut self, wait: Duration) -> Result<Option<WsEvent>, WsError>;
    fn close(&mut self);
}

/// Opens connections (`websocket.WebSocketApp` in Python; a fake in tests).
pub trait WsConnector: Send + Sync {
    /// `headers` are full header lines such as `"Authorization: <token>"`.
    fn connect(&self, url: &str, headers: &[String]) -> Result<Box<dyn WsConn>, WsError>;
}

// --------------------------------------------------------------------------------------------
// SHA-1 (only for checking Sec-WebSocket-Accept)
// --------------------------------------------------------------------------------------------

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

const WS_GUID: &str = "258EAFA5-E914-47DA-95CA-C5AB0DC85B11";

/// The `Sec-WebSocket-Accept` answer to a key.
pub fn accept_key(key: &str) -> String {
    base64::engine::general_purpose::STANDARD.encode(sha1(format!("{key}{WS_GUID}").as_bytes()))
}

// --------------------------------------------------------------------------------------------
// transport
// --------------------------------------------------------------------------------------------

enum Stream {
    Plain(TcpStream),
    Tls(Box<rustls::StreamOwned<rustls::ClientConnection, TcpStream>>),
}

impl Stream {
    fn tcp(&self) -> &TcpStream {
        match self {
            Stream::Plain(s) => s,
            Stream::Tls(s) => s.get_ref(),
        }
    }
}

impl Read for Stream {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        match self {
            Stream::Plain(s) => s.read(buf),
            Stream::Tls(s) => s.read(buf),
        }
    }
}

impl Write for Stream {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        match self {
            Stream::Plain(s) => s.write(buf),
            Stream::Tls(s) => s.write(buf),
        }
    }
    fn flush(&mut self) -> std::io::Result<()> {
        match self {
            Stream::Plain(s) => s.flush(),
            Stream::Tls(s) => s.flush(),
        }
    }
}

fn tls_config() -> Arc<rustls::ClientConfig> {
    static CFG: once_cell::sync::Lazy<Arc<rustls::ClientConfig>> = once_cell::sync::Lazy::new(|| {
        let mut roots = rustls::RootCertStore::empty();
        roots.extend(webpki_roots::TLS_SERVER_ROOTS.iter().cloned());
        // The same provider ureq's own TLS uses (rustls marks it deprecated only for lacking post-quantum groups).
        #[allow(deprecated)]
        let provider = Arc::new(rustls::crypto::ring::default_provider());
        let cfg = rustls::ClientConfig::builder_with_provider(provider)
            .with_safe_default_protocol_versions()
            .expect("tls versions")
            .with_root_certificates(roots)
            .with_no_client_auth();
        Arc::new(cfg)
    });
    CFG.clone()
}

fn is_timeout(e: &std::io::Error) -> bool {
    matches!(e.kind(), std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut)
}

/// The real connector: TCP (+TLS for wss), ping every `ping_interval`, pong expected within `ping_timeout`.
#[derive(Clone, Debug)]
pub struct TcpWsConnector {
    pub ping_interval: Duration,
    pub ping_timeout: Duration,
    pub connect_timeout: Duration,
}

impl Default for TcpWsConnector {
    fn default() -> Self {
        TcpWsConnector {
            ping_interval: Duration::from_secs(20),
            ping_timeout: Duration::from_secs(10),
            connect_timeout: Duration::from_secs(20),
        }
    }
}

fn read_http_head(stream: &mut Stream, buf: &mut Vec<u8>) -> Result<usize, WsError> {
    let mut chunk = [0u8; 1024];
    loop {
        if let Some(pos) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
            return Ok(pos + 4);
        }
        if buf.len() > 64 * 1024 {
            return Err(WsError::new("handshake response too large"));
        }
        let n = stream.read(&mut chunk)?;
        if n == 0 {
            return Err(WsError::new("Connection to remote host was lost."));
        }
        buf.extend_from_slice(&chunk[..n]);
    }
}

impl WsConnector for TcpWsConnector {
    fn connect(&self, url: &str, headers: &[String]) -> Result<Box<dyn WsConn>, WsError> {
        let (scheme, host, port, _) = crate::http::split_url(url).ok_or_else(|| WsError::new(format!("bad url {url}")))?;
        let rest = url.split_once("://").map(|x| x.1).unwrap_or("");
        let path_query = rest.find('/').map(|i| &rest[i..]).unwrap_or("/");
        let secure = match scheme.as_str() {
            "wss" => true,
            "ws" => false,
            _ => return Err(WsError::new(format!("scheme {scheme} is invalid"))),
        };
        // TCP, directly or through an HTTP CONNECT proxy from the environment.
        let proxy = crate::http::env_proxy(&scheme, &host, port).and_then(|p| crate::http::split_url(&p));
        let (dial_host, dial_port) = match &proxy {
            Some((_, h, p, _)) => (h.clone(), *p),
            None => (host.clone(), port),
        };
        let addr = (dial_host.as_str(), dial_port)
            .to_socket_addrs()?
            .next()
            .ok_or_else(|| WsError::new(format!("cannot resolve {dial_host}")))?;
        let mut tcp = TcpStream::connect_timeout(&addr, self.connect_timeout)?;
        tcp.set_nodelay(true)?;
        tcp.set_read_timeout(Some(self.connect_timeout))?;
        tcp.set_write_timeout(Some(self.connect_timeout))?;
        if proxy.is_some() {
            write!(tcp, "CONNECT {host}:{port} HTTP/1.1\r\nHost: {host}:{port}\r\n\r\n")?;
            let mut s = Stream::Plain(tcp);
            let mut buf = vec![];
            let end = read_http_head(&mut s, &mut buf)?;
            let head = String::from_utf8_lossy(&buf[..end]).to_string();
            let code: u16 = head.split_whitespace().nth(1).and_then(|c| c.parse().ok()).unwrap_or(0);
            if code != 200 {
                return Err(WsError { message: format!("failed CONNECT via proxy status: {code}"), status_code: None });
            }
            tcp = match s {
                Stream::Plain(t) => t,
                Stream::Tls(_) => unreachable!(),
            };
        }
        let mut stream = if secure {
            let name = rustls::pki_types::ServerName::try_from(host.clone()).map_err(|e| WsError::new(e.to_string()))?;
            let conn = rustls::ClientConnection::new(tls_config(), name).map_err(|e| WsError::new(e.to_string()))?;
            Stream::Tls(Box::new(rustls::StreamOwned::new(conn, tcp)))
        } else {
            Stream::Plain(tcp)
        };
        // Upgrade request.
        let key = base64::engine::general_purpose::STANDARD.encode(misc::util::random_bytes(16));
        let host_header = if (secure && port == 443) || (!secure && port == 80) { host.clone() } else { format!("{host}:{port}") };
        let origin = format!("{}://{}", if secure { "https" } else { "http" }, host_header);
        let mut req = format!(
            "GET {path_query} HTTP/1.1\r\nUpgrade: websocket\r\nHost: {host_header}\r\nOrigin: {origin}\r\n\
             Sec-WebSocket-Key: {key}\r\nSec-WebSocket-Version: 13\r\nConnection: Upgrade\r\n"
        );
        for h in headers {
            req.push_str(h);
            req.push_str("\r\n");
        }
        req.push_str("\r\n");
        stream.write_all(req.as_bytes())?;
        stream.flush()?;
        let mut buf = vec![];
        let end = read_http_head(&mut stream, &mut buf)?;
        let head = String::from_utf8_lossy(&buf[..end]).to_string();
        let mut lines = head.split("\r\n");
        let status_line = lines.next().unwrap_or("");
        let mut parts = status_line.splitn(3, ' ');
        let _ = parts.next();
        let code: u16 = parts.next().and_then(|c| c.parse().ok()).unwrap_or(0);
        let reason = parts.next().unwrap_or("").to_string();
        if code != 101 {
            return Err(WsError { message: format!("Handshake status {code} {reason}"), status_code: Some(code) });
        }
        let accept = lines
            .filter_map(|l| l.split_once(':'))
            .find(|(k, _)| k.trim().eq_ignore_ascii_case("sec-websocket-accept"))
            .map(|(_, v)| v.trim().to_string());
        if accept.as_deref() != Some(accept_key(&key).as_str()) {
            return Err(WsError::new("Invalid WebSocket Header"));
        }
        let leftover = buf[end..].to_vec();
        stream.tcp().set_write_timeout(Some(Duration::from_secs(10)))?;
        Ok(Box::new(TcpWsConn {
            stream,
            buf: leftover,
            frag: None,
            ping_interval: self.ping_interval,
            ping_timeout: self.ping_timeout,
            last_ping: Instant::now(),
            awaiting_pong: None,
            closed: false,
        }))
    }
}

struct TcpWsConn {
    stream: Stream,
    buf: Vec<u8>,
    /// A fragmented message being collected.
    frag: Option<Vec<u8>>,
    ping_interval: Duration,
    ping_timeout: Duration,
    last_ping: Instant,
    awaiting_pong: Option<Instant>,
    closed: bool,
}

/// One complete frame in `buf`: (fin, opcode, payload, bytes used).
fn parse_frame(buf: &[u8]) -> Result<Option<(bool, u8, Vec<u8>, usize)>, WsError> {
    if buf.len() < 2 {
        return Ok(None);
    }
    let fin = buf[0] & 0x80 != 0;
    let opcode = buf[0] & 0x0F;
    let masked = buf[1] & 0x80 != 0;
    let mut len = (buf[1] & 0x7F) as u64;
    let mut pos = 2usize;
    if len == 126 {
        if buf.len() < 4 {
            return Ok(None);
        }
        len = u16::from_be_bytes([buf[2], buf[3]]) as u64;
        pos = 4;
    } else if len == 127 {
        if buf.len() < 10 {
            return Ok(None);
        }
        len = u64::from_be_bytes(buf[2..10].try_into().unwrap());
        pos = 10;
    }
    if len > 64 * 1024 * 1024 {
        return Err(WsError::new("frame too large"));
    }
    let mask = if masked {
        if buf.len() < pos + 4 {
            return Ok(None);
        }
        let m = [buf[pos], buf[pos + 1], buf[pos + 2], buf[pos + 3]];
        pos += 4;
        Some(m)
    } else {
        None
    };
    let end = pos + len as usize;
    if buf.len() < end {
        return Ok(None);
    }
    let mut payload = buf[pos..end].to_vec();
    if let Some(m) = mask {
        for (i, b) in payload.iter_mut().enumerate() {
            *b ^= m[i % 4];
        }
    }
    Ok(Some((fin, opcode, payload, end)))
}

/// A client frame (always masked).
pub fn encode_frame(opcode: u8, payload: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(payload.len() + 14);
    out.push(0x80 | opcode);
    let n = payload.len();
    if n < 126 {
        out.push(0x80 | n as u8);
    } else if n <= 0xFFFF {
        out.push(0x80 | 126);
        out.extend_from_slice(&(n as u16).to_be_bytes());
    } else {
        out.push(0x80 | 127);
        out.extend_from_slice(&(n as u64).to_be_bytes());
    }
    let mask = misc::util::random_bytes(4);
    out.extend_from_slice(&mask);
    out.extend(payload.iter().enumerate().map(|(i, b)| b ^ mask[i % 4]));
    out
}

impl TcpWsConn {
    fn write_frame(&mut self, opcode: u8, payload: &[u8]) -> Result<(), WsError> {
        let frame = encode_frame(opcode, payload);
        self.stream.write_all(&frame)?;
        self.stream.flush()?;
        Ok(())
    }

    fn keepalive(&mut self) -> Result<(), WsError> {
        if let Some(sent) = self.awaiting_pong {
            if sent.elapsed() > self.ping_timeout {
                return Err(WsError::new("ping/pong timed out"));
            }
        }
        if !self.ping_interval.is_zero() && self.last_ping.elapsed() >= self.ping_interval {
            self.write_frame(0x9, b"")?;
            self.last_ping = Instant::now();
            if self.awaiting_pong.is_none() {
                self.awaiting_pong = Some(self.last_ping);
            }
        }
        Ok(())
    }
}

impl WsConn for TcpWsConn {
    fn send_text(&mut self, text: &str) -> Result<(), WsError> {
        if self.closed {
            return Err(WsError::new("Connection is already closed."));
        }
        self.write_frame(0x1, text.as_bytes())
    }

    fn recv(&mut self, wait: Duration) -> Result<Option<WsEvent>, WsError> {
        if self.closed {
            return Ok(Some(WsEvent::Closed));
        }
        let deadline = Instant::now() + wait;
        let mut chunk = [0u8; 16 * 1024];
        loop {
            while let Some((fin, opcode, payload, used)) = parse_frame(&self.buf)? {
                self.buf.drain(..used);
                match opcode {
                    0x0 | 0x1 | 0x2 => {
                        let mut data = if opcode == 0x0 { self.frag.take().unwrap_or_default() } else { vec![] };
                        data.extend_from_slice(&payload);
                        if fin {
                            return Ok(Some(WsEvent::Text(String::from_utf8_lossy(&data).into_owned())));
                        }
                        self.frag = Some(data);
                    }
                    0x8 => {
                        let _ = self.write_frame(0x8, &payload[..payload.len().min(2)]);
                        self.closed = true;
                        return Ok(Some(WsEvent::Closed));
                    }
                    0x9 => self.write_frame(0xA, &payload)?,
                    0xA => self.awaiting_pong = None,
                    _ => {}
                }
            }
            self.keepalive()?;
            let now = Instant::now();
            if now >= deadline {
                return Ok(None);
            }
            let left = (deadline - now).max(Duration::from_millis(1));
            self.stream.tcp().set_read_timeout(Some(left))?;
            match self.stream.read(&mut chunk) {
                Ok(0) => {
                    self.closed = true;
                    return Ok(Some(WsEvent::Closed));
                }
                Ok(n) => self.buf.extend_from_slice(&chunk[..n]),
                Err(e) if is_timeout(&e) => {}
                Err(e) if e.kind() == std::io::ErrorKind::Interrupted => {}
                Err(e) => return Err(e.into()),
            }
        }
    }

    fn close(&mut self) {
        if !self.closed {
            let _ = self.write_frame(0x8, &1000u16.to_be_bytes());
            self.closed = true;
        }
        let _ = self.stream.tcp().shutdown(std::net::Shutdown::Both);
    }
}
