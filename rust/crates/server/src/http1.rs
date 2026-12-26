//! A small blocking HTTP/1.1 wire layer over `std::net::TcpStream`: request line and header parsing with the
//! checks and error answers of Python's `BaseHTTPRequestHandler.parse_request` (400/414/431/505 pages in
//! its HTML format), request bodies (Content-Length or chunked), and responses written with one vectored write.

use std::io::{self, BufRead, BufReader, IoSlice, Read, Write};
use std::net::TcpStream;

use crate::pystd::{html_escape, py_isspace, py_repr_str};

pub const SERVER_VERSION: &str = "OptionSellingDesk/0.2";
const MAXLINE: usize = 65536;
const MAXHEADERS: usize = 100;

/// One parsed request head.
#[derive(Clone, Debug)]
pub struct Request {
    /// The request line as Python keeps it (latin-1 text without the line end).
    pub requestline: String,
    pub command: String,
    /// The request target, a leading run of slashes reduced to one (as Python does).
    pub path: String,
    /// "HTTP/1.1", "HTTP/1.0" or "HTTP/0.9" (two-word request lines).
    pub request_version: String,
    /// (name, value) in arrival order, names as sent.
    pub headers: Vec<(String, String)>,
    /// The client is willing to send another request on this connection.
    pub keep_alive: bool,
}

impl Request {
    /// `self.headers.get(name)`: the first header of that name, any case.
    pub fn header(&self, name: &str) -> Option<&str> {
        self.headers.iter().find(|(n, _)| n.eq_ignore_ascii_case(name)).map(|(_, v)| v.as_str())
    }

    pub fn is_http09(&self) -> bool {
        self.request_version == "HTTP/0.9"
    }

    /// Whether a body follows the head, and how it is framed.
    pub fn body_framing(&self) -> BodyFraming {
        if self.header("Transfer-Encoding").map(|v| v.to_ascii_lowercase().contains("chunked")).unwrap_or(false) {
            return BodyFraming::Chunked;
        }
        match self.header("Content-Length").map(|v| v.trim().parse::<u64>()) {
            Some(Ok(0)) | None => BodyFraming::None,
            Some(Ok(n)) => BodyFraming::Length(n),
            Some(Err(_)) => BodyFraming::Unknown,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum BodyFraming {
    None,
    Length(u64),
    Chunked,
    Unknown,
}

/// A request the server answers with `send_error` before any routing.
#[derive(Clone, Debug)]
pub struct HeadError {
    pub code: u16,
    pub message: String,
    pub explain: Option<String>,
}

pub enum ReadHead {
    Request(Request),
    /// Connection closed, or an empty request line: nothing to answer.
    Nothing,
    Error(HeadError),
}

fn latin1(bytes: &[u8]) -> String {
    bytes.iter().map(|&b| b as char).collect()
}

fn read_line_limited(r: &mut BufReader<TcpStream>, limit: usize, line: &mut Vec<u8>) -> io::Result<usize> {
    line.clear();
    loop {
        let (done, used) = {
            let buf = match r.fill_buf() {
                Ok(b) => b,
                Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
                Err(e) => return Err(e),
            };
            if buf.is_empty() {
                return Ok(line.len());
            }
            let room = limit - line.len();
            match buf.iter().take(room).position(|&b| b == b'\n') {
                Some(i) => {
                    line.extend_from_slice(&buf[..=i]);
                    (true, i + 1)
                }
                None => {
                    let n = buf.len().min(room);
                    line.extend_from_slice(&buf[..n]);
                    (line.len() >= limit, n)
                }
            }
        };
        r.consume(used);
        if done {
            return Ok(line.len());
        }
    }
}

/// Python 3.13 sets request_version to '' before each of these send_error calls, so all have a status line.
fn bad(code: u16, message: String, explain: Option<String>) -> ReadHead {
    ReadHead::Error(HeadError { code, message, explain })
}

/// Read and check one request head (Python's `handle_one_request` + `parse_request`).
pub fn read_head(r: &mut BufReader<TcpStream>, line: &mut Vec<u8>) -> io::Result<ReadHead> {
    let n = read_line_limited(r, MAXLINE + 1, line)?;
    if n == 0 {
        return Ok(ReadHead::Nothing);
    }
    if n > MAXLINE {
        return Ok(bad(414, "URI Too Long".into(), None));
    }
    let mut requestline = latin1(line);
    while requestline.ends_with('\n') || requestline.ends_with('\r') {
        requestline.pop();
    }
    let words: Vec<&str> = requestline.split(py_isspace).filter(|w| !w.is_empty()).collect();
    if words.is_empty() {
        return Ok(ReadHead::Nothing);
    }
    let mut request_version = "HTTP/0.9".to_string();
    let mut keep_alive = false;
    if words.len() >= 3 {
        let version = words[words.len() - 1];
        let parsed = (|| {
            let base = version.strip_prefix("HTTP/")?;
            let nums: Vec<&str> = base.split('.').collect();
            if nums.len() != 2 || nums.iter().any(|c| c.is_empty() || !c.chars().all(|ch| ch.is_numeric())) {
                return None;
            }
            if nums.iter().any(|c| c.chars().count() > 10) {
                return None;
            }
            let major: u64 = nums[0].parse().ok()?;
            let minor: u64 = nums[1].parse().ok()?;
            Some((major, minor, base.to_string()))
        })();
        let Some((major, minor, base)) = parsed else {
            return Ok(bad(400, format!("Bad request version ({})", py_repr_str(version)), None));
        };
        if major >= 2 {
            return Ok(bad(505, format!("Invalid HTTP version ({base})"), None));
        }
        keep_alive = (major, minor) >= (1, 1);
        request_version = version.to_string();
    }
    if !(2..=3).contains(&words.len()) {
        return Ok(bad(400, format!("Bad request syntax ({})", py_repr_str(&requestline)), None));
    }
    let command = words[0].to_string();
    let mut path = words[1].to_string();
    if words.len() == 2 && command != "GET" {
        return Ok(bad(400, format!("Bad HTTP/0.9 request type ({})", py_repr_str(&command)), None));
    }
    if path.starts_with("//") {
        path = format!("/{}", path.trim_start_matches('/'));
    }
    // headers
    let mut headers: Vec<(String, String)> = Vec::new();
    let mut count = 0;
    loop {
        let n = read_line_limited(r, MAXLINE + 1, line)?;
        if n > MAXLINE {
            return Ok(bad(
                431,
                "Line too long".into(),
                Some("got more than 65536 bytes when reading header line".into()),
            ));
        }
        if n == 0 || line.as_slice() == b"\r\n" || line.as_slice() == b"\n" {
            break;
        }
        count += 1;
        if count > MAXHEADERS {
            return Ok(bad(
                431,
                "Too many headers".into(),
                Some(format!("got more than {MAXHEADERS} headers")),
            ));
        }
        let text = latin1(line);
        if text.starts_with(' ') || text.starts_with('\t') {
            if let Some(last) = headers.last_mut() {
                last.1.push_str("\r\n");
                last.1.push_str(text.trim_end_matches(['\r', '\n']));
            }
            continue;
        }
        if let Some((name, value)) = text.split_once(':') {
            let value = value.trim_start_matches([' ', '\t']).trim_end_matches(['\r', '\n']);
            headers.push((name.to_string(), value.to_string()));
        }
    }
    let mut req = Request { requestline, command, path, request_version, headers, keep_alive };
    if let Some(conn) = req.header("Connection") {
        let c = conn.to_ascii_lowercase();
        if c.split(',').any(|t| t.trim() == "close") {
            req.keep_alive = false;
        } else if c.split(',').any(|t| t.trim() == "keep-alive") && req.request_version == "HTTP/1.0" {
            // Python's server never keeps an HTTP/1.0 connection open; neither do we
            req.keep_alive = false;
        }
    }
    if req.is_http09() {
        req.keep_alive = false;
    }
    Ok(ReadHead::Request(req))
}

/// Read a body of `len` bytes.
pub fn read_body(r: &mut BufReader<TcpStream>, len: usize) -> io::Result<Vec<u8>> {
    let mut body = vec![0u8; len];
    r.read_exact(&mut body)?;
    Ok(body)
}

/// Read a chunked body, at most `limit` bytes (None when larger).
pub fn read_chunked(r: &mut BufReader<TcpStream>, limit: usize) -> io::Result<Option<Vec<u8>>> {
    let mut body = Vec::new();
    let mut line = Vec::new();
    loop {
        read_line_limited(r, 4096, &mut line)?;
        let text = String::from_utf8_lossy(&line);
        let size_text = text.split(';').next().unwrap_or("").trim();
        let size = usize::from_str_radix(size_text, 16).map_err(|_| io::Error::new(io::ErrorKind::InvalidData, "bad chunk"))?;
        if size == 0 {
            // trailers up to the blank line
            loop {
                let n = read_line_limited(r, 4096, &mut line)?;
                if n == 0 || line.as_slice() == b"\r\n" || line.as_slice() == b"\n" {
                    return Ok(Some(body));
                }
            }
        }
        if body.len() + size > limit {
            return Ok(None);
        }
        let start = body.len();
        body.resize(start + size, 0);
        r.read_exact(&mut body[start..])?;
        read_line_limited(r, 4096, &mut line)?;
    }
}

/// Throw away a body of `len` bytes.
pub fn discard(r: &mut BufReader<TcpStream>, len: u64) -> io::Result<()> {
    let copied = io::copy(&mut r.by_ref().take(len), &mut io::sink())?;
    if copied < len {
        return Err(io::ErrorKind::UnexpectedEof.into());
    }
    Ok(())
}

/// `email.utils.formatdate(t, usegmt=True)`: "Sun, 13 Dec 2026 10:00:00 GMT".
pub fn http_date(secs: i64) -> String {
    const DAYS: [&str; 7] = ["Thu", "Fri", "Sat", "Sun", "Mon", "Tue", "Wed"];
    const MONTHS: [&str; 12] = ["Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec"];
    let days = secs.div_euclid(86400);
    let rem = secs.rem_euclid(86400);
    let (y, m, d) = civil_from_days(days);
    format!(
        "{}, {:02} {} {:04} {:02}:{:02}:{:02} GMT",
        DAYS[days.rem_euclid(7) as usize],
        d,
        MONTHS[(m - 1) as usize],
        y,
        rem / 3600,
        (rem % 3600) / 60,
        rem % 60
    )
}

/// Parse an IMF-fixdate ("Sun, 13 Dec 2026 10:00:00 GMT") to epoch seconds.
pub fn parse_http_date(text: &str) -> Option<i64> {
    const MONTHS: [&str; 12] = ["Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec"];
    let parts: Vec<&str> = text.split_whitespace().collect();
    if parts.len() != 6 || parts[5] != "GMT" {
        return None;
    }
    let d: i64 = parts[1].parse().ok()?;
    let m = MONTHS.iter().position(|&x| x == parts[2])? as i64 + 1;
    let y: i64 = parts[3].parse().ok()?;
    let hms: Vec<i64> = parts[4].split(':').map(|x| x.parse().ok()).collect::<Option<_>>()?;
    if hms.len() != 3 {
        return None;
    }
    Some(days_from_civil(y, m, d) * 86400 + hms[0] * 3600 + hms[1] * 60 + hms[2])
}

fn civil_from_days(z: i64) -> (i64, i64, i64) {
    let z = z + 719468;
    let era = z.div_euclid(146097);
    let doe = z - era * 146097;
    let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    (if m <= 2 { y + 1 } else { y }, m, d)
}

fn days_from_civil(y: i64, m: i64, d: i64) -> i64 {
    let y = if m <= 2 { y - 1 } else { y };
    let era = y.div_euclid(400);
    let yoe = y - era * 400;
    let mp = if m > 2 { m - 3 } else { m + 9 };
    let doy = (153 * mp + 2) / 5 + d - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146097 + doe - 719468
}

pub fn now_secs() -> i64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs() as i64).unwrap_or(0)
}

/// HTTPStatus phrase and description (`BaseHTTPRequestHandler.responses`).
pub fn status_text(code: u16) -> (&'static str, &'static str) {
    match code {
        100 => ("Continue", "Request received, please continue"),
        200 => ("OK", "Request fulfilled, document follows"),
        303 => ("See Other", "Object moved -- see Method and URL list"),
        304 => ("Not Modified", "Document has not changed since given time"),
        400 => ("Bad Request", "Bad request syntax or unsupported method"),
        401 => ("Unauthorized", "No permission -- see authorization schemes"),
        404 => ("Not Found", "Nothing matches the given URI"),
        414 => ("URI Too Long", "URI is too long"),
        405 => ("Method Not Allowed", "Specified method is invalid for this resource"),
        428 => ("Precondition Required", "The origin server requires the request to be conditional"),
        429 => ("Too Many Requests", "The user has sent too many requests in a given amount of time (\"rate limiting\")"),
        431 => (
            "Request Header Fields Too Large",
            "The server is unwilling to process the request because its header fields are too large",
        ),
        500 => ("Internal Server Error", "Server got itself in trouble"),
        501 => ("Not Implemented", "Server does not support this operation"),
        503 => ("Service Unavailable", "The server cannot process the request due to a high load"),
        505 => ("HTTP Version Not Supported", "Cannot fulfill request"),
        _ => ("???", "???"),
    }
}

/// Writes answers on one connection.
pub struct Responder<'a> {
    /// Leave the Server header (the program's name and version) out.
    pub hide_version: bool,
    pub stream: &'a mut TcpStream,
    /// HTTP/0.9 request: body only, no status line or headers.
    pub bare: bool,
    /// Add "Connection: close" (the client asked to keep the connection, but it will close).
    pub announce_close: bool,
    pub head: Vec<u8>,
    /// Status code of the last answer.
    pub last_code: u16,
    /// The request line, for the access log.
    pub requestline: &'a str,
}

impl Responder<'_> {
    /// Status line, Server and Date, the given headers, then the body, in one vectored write.
    pub fn send(&mut self, code: u16, reason: &str, headers: &[(&str, &str)], body: &[u8]) -> io::Result<()> {
        self.last_code = code;
        if log::log_enabled!(log::Level::Debug) {
            log::debug!("desk: \"{}\" {} -", self.requestline, code);
        }
        self.head.clear();
        if !self.bare {
            let h = &mut self.head;
            let _ = write!(h, "HTTP/1.1 {code} {reason}\r\n");
            if !self.hide_version {
                let _ = write!(h, "Server: {SERVER_VERSION}\r\n");
            }
            let _ = write!(h, "Date: {}\r\n", http_date(now_secs()));
            for (n, v) in headers {
                h.extend_from_slice(n.as_bytes());
                h.extend_from_slice(b": ");
                // header values are latin-1 text, as Python writes them
                h.extend(v.chars().map(|c| if (c as u32) < 256 { c as u8 } else { b'?' }));
                h.extend_from_slice(b"\r\n");
            }
            if self.announce_close && !headers.iter().any(|(n, _)| n.eq_ignore_ascii_case("Connection")) {
                h.extend_from_slice(b"Connection: close\r\n");
            }
            h.extend_from_slice(b"\r\n");
        }
        write_all_vectored(self.stream, &self.head, body)
    }

    /// `send_error(code, message, explain)`: the HTML error page with "Connection: close".
    pub fn send_error(&mut self, code: u16, message: Option<&str>, explain: Option<&str>, head_only: bool) -> io::Result<()> {
        let (short, long) = status_text(code);
        let message = message.unwrap_or(short);
        let explain = explain.unwrap_or(long);
        log::debug!("desk: code {code}, message {message}");
        let page = format!(
            "<!DOCTYPE HTML>\n<html lang=\"en\">\n    <head>\n        <meta charset=\"utf-8\">\n        <title>Error response</title>\n    </head>\n    <body>\n        <h1>Error response</h1>\n        <p>Error code: {code}</p>\n        <p>Message: {}.</p>\n        <p>Error code explanation: {code} - {}.</p>\n    </body>\n</html>\n",
            html_escape(message),
            html_escape(explain)
        );
        let len = page.len().to_string();
        let headers = [("Connection", "close"), ("Content-Type", "text/html;charset=utf-8"), ("Content-Length", len.as_str())];
        self.send(code, message, &headers, if head_only { b"" } else { page.as_bytes() })
    }
}

/// Write `head` then `body` with as few system calls as possible.
pub fn write_all_vectored(w: &mut TcpStream, head: &[u8], body: &[u8]) -> io::Result<()> {
    let mut bufs = [IoSlice::new(head), IoSlice::new(body)];
    let mut slices: &mut [IoSlice] = &mut bufs;
    IoSlice::advance_slices(&mut slices, 0);
    while !slices.is_empty() {
        match w.write_vectored(slices) {
            Ok(0) => return Err(io::ErrorKind::WriteZero.into()),
            Ok(n) => IoSlice::advance_slices(&mut slices, n),
            Err(e) if e.kind() == io::ErrorKind::Interrupted => {}
            Err(e) => return Err(e),
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dates() {
        assert_eq!(http_date(0), "Thu, 01 Jan 1970 00:00:00 GMT");
        assert_eq!(http_date(1_797_152_400), "Sun, 13 Dec 2026 09:00:00 GMT");
        assert_eq!(parse_http_date("Sun, 13 Dec 2026 09:00:00 GMT"), Some(1_797_152_400));
    }
}
