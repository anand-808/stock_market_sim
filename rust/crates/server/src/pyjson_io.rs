//! `json.dumps(payload, allow_nan=False)` and `json.loads(body)` as CPython does them, byte for byte:
//! the encoder writes Python's default separators (", ", ": "), ASCII-only escapes and `repr(float)` digits
//! straight into a reusable buffer; the decoder takes the request bytes (with Python's encoding detection)
//! and fails with Python's error text (`JSONDecodeError`, `UnicodeDecodeError`, `RecursionError`).

use serde_json::{Map, Number, Value};
use std::fmt::Write as _;

// ---- encoder -----------------------------------------------------------------------------------------------

/// `json.dumps(v)` appended to `out`.
pub fn dumps_into(v: &Value, out: &mut Vec<u8>) {
    match v {
        Value::Null => out.extend_from_slice(b"null"),
        Value::Bool(true) => out.extend_from_slice(b"true"),
        Value::Bool(false) => out.extend_from_slice(b"false"),
        Value::Number(n) => write_number(n, out),
        Value::String(s) => write_str(s, out),
        Value::Array(a) => {
            if a.is_empty() {
                out.extend_from_slice(b"[]");
                return;
            }
            out.push(b'[');
            for (i, x) in a.iter().enumerate() {
                if i > 0 {
                    out.extend_from_slice(b", ");
                }
                dumps_into(x, out);
            }
            out.push(b']');
        }
        Value::Object(m) => {
            if m.is_empty() {
                out.extend_from_slice(b"{}");
                return;
            }
            out.push(b'{');
            for (i, (k, x)) in m.iter().enumerate() {
                if i > 0 {
                    out.extend_from_slice(b", ");
                }
                write_str(k, out);
                out.extend_from_slice(b": ");
                dumps_into(x, out);
            }
            out.push(b'}');
        }
    }
}

/// `json.dumps(v).encode()`.
pub fn dumps(v: &Value) -> Vec<u8> {
    let mut out = Vec::new();
    dumps_into(v, &mut out);
    out
}

struct StackBuf {
    buf: [u8; 48],
    len: usize,
}

impl std::fmt::Write for StackBuf {
    fn write_str(&mut self, s: &str) -> std::fmt::Result {
        let b = s.as_bytes();
        if self.len + b.len() > self.buf.len() {
            return Err(std::fmt::Error);
        }
        self.buf[self.len..self.len + b.len()].copy_from_slice(b);
        self.len += b.len();
        Ok(())
    }
}

fn write_number(n: &Number, out: &mut Vec<u8>) {
    let mut sb = StackBuf { buf: [0; 48], len: 0 };
    if let Some(i) = n.as_i64() {
        let _ = write!(sb, "{i}");
        out.extend_from_slice(&sb.buf[..sb.len]);
    } else if let Some(u) = n.as_u64() {
        let _ = write!(sb, "{u}");
        out.extend_from_slice(&sb.buf[..sb.len]);
    } else {
        float_repr_into(n.as_f64().unwrap_or(0.0), out);
    }
}

/// `repr(x)` of a finite float: shortest round-trip digits, positional between 1e-4 and 1e16.
pub fn float_repr_into(x: f64, out: &mut Vec<u8>) {
    if x == 0.0 {
        out.extend_from_slice(if x.is_sign_negative() { b"-0.0" } else { b"0.0" });
        return;
    }
    if !x.is_finite() {
        // never reached through a serde_json Value; kept for completeness (Python would refuse)
        out.extend_from_slice(if x.is_nan() { b"NaN" } else if x > 0.0 { b"Infinity" } else { b"-Infinity" });
        return;
    }
    let mut sb = StackBuf { buf: [0; 48], len: 0 };
    let _ = write!(sb, "{:e}", x.abs()); // "d.ddde±x"
    let text = &sb.buf[..sb.len];
    let epos = text.iter().position(|&c| c == b'e').unwrap_or(text.len());
    let mant = &text[..epos];
    let exp: i32 = std::str::from_utf8(&text[epos + 1..]).ok().and_then(|s| s.parse().ok()).unwrap_or(0);
    let mut digits = [0u8; 24];
    let mut nd = 0;
    for &c in mant {
        if c.is_ascii_digit() {
            digits[nd] = c;
            nd += 1;
        }
    }
    half_even_tie(x.abs(), exp, &mut digits[..nd]);
    let digits = &digits[..nd];
    if x < 0.0 {
        out.push(b'-');
    }
    if (-4..16).contains(&exp) {
        let point = exp + 1;
        let n = nd as i32;
        if point <= 0 {
            out.extend_from_slice(b"0.");
            for _ in 0..(-point) {
                out.push(b'0');
            }
            out.extend_from_slice(digits);
        } else if point >= n {
            out.extend_from_slice(digits);
            for _ in 0..(point - n) {
                out.push(b'0');
            }
            out.extend_from_slice(b".0");
        } else {
            out.extend_from_slice(&digits[..point as usize]);
            out.push(b'.');
            out.extend_from_slice(&digits[point as usize..]);
        }
    } else {
        out.push(digits[0]);
        if nd > 1 {
            out.push(b'.');
            out.extend_from_slice(&digits[1..]);
        }
        out.push(b'e');
        out.push(if exp < 0 { b'-' } else { b'+' });
        let a = exp.unsigned_abs();
        if a < 10 {
            out.push(b'0');
        }
        let mut sb = StackBuf { buf: [0; 48], len: 0 };
        let _ = write!(sb, "{a}");
        out.extend_from_slice(&sb.buf[..sb.len]);
    }
}

/// Python's dtoa breaks an exact tie between two shortest candidates to the even last digit; Rust's
/// formatter rounds it up (584158728725928.25 prints as ...928.2 in Python, ...928.3 in Rust).
fn half_even_tie(x: f64, exp: i32, digits: &mut [u8]) {
    let nd = digits.len();
    let last = digits[nd - 1];
    if (last - b'0') % 2 == 0 {
        return; // Rust's pick is already even
    }
    // one more digit, correctly rounded: a tie shows as a trailing 5 with nothing after it
    let mut sb = StackBuf { buf: [0; 48], len: 0 };
    if write!(sb, "{:.*e}", nd, x).is_err() {
        return;
    }
    let text = &sb.buf[..sb.len];
    let epos = text.iter().position(|&c| c == b'e').unwrap_or(text.len());
    let more: Vec<u8> = text[..epos].iter().copied().filter(u8::is_ascii_digit).collect();
    if more.len() != nd + 1 || more[nd] != b'5' {
        return;
    }
    let exact = format!("{:.*e}", nd + 800, x); // a double has at most 767 significant digits
    let tail = &exact.as_bytes()[nd + 2..exact.find('e').unwrap_or(exact.len())];
    if tail.iter().any(|&c| c != b'0') {
        return;
    }
    let base = &more[..nd];
    if (base[nd - 1] - b'0') % 2 != 0 {
        return;
    }
    // the even candidate must read back as the same float
    let candidate = format!("{}.{}e{}", base[0] as char, std::str::from_utf8(&base[1..]).unwrap_or(""), exp);
    if candidate.parse::<f64>().ok() == Some(x) && digits[..nd - 1] == base[..nd - 1] {
        digits.copy_from_slice(base);
    }
}

const HEX: &[u8; 16] = b"0123456789abcdef";

fn push_u16_escape(u: u16, out: &mut Vec<u8>) {
    out.extend_from_slice(&[
        b'\\',
        b'u',
        HEX[(u >> 12) as usize & 15],
        HEX[(u >> 8) as usize & 15],
        HEX[(u >> 4) as usize & 15],
        HEX[u as usize & 15],
    ]);
}

/// A JSON string with `ensure_ascii=True` escapes.
pub fn write_str(s: &str, out: &mut Vec<u8>) {
    out.push(b'"');
    let bytes = s.as_bytes();
    let mut start = 0;
    let mut i = 0;
    while i < bytes.len() {
        let b = bytes[i];
        if (0x20..0x7f).contains(&b) && b != b'"' && b != b'\\' {
            i += 1;
            continue;
        }
        out.extend_from_slice(&bytes[start..i]);
        if b < 0x80 {
            match b {
                b'"' => out.extend_from_slice(b"\\\""),
                b'\\' => out.extend_from_slice(b"\\\\"),
                b'\n' => out.extend_from_slice(b"\\n"),
                b'\r' => out.extend_from_slice(b"\\r"),
                b'\t' => out.extend_from_slice(b"\\t"),
                0x08 => out.extend_from_slice(b"\\b"),
                0x0c => out.extend_from_slice(b"\\f"),
                other => push_u16_escape(u16::from(other), out),
            }
            i += 1;
        } else {
            let ch = s[i..].chars().next().expect("char boundary");
            let mut buf = [0u16; 2];
            for u in ch.encode_utf16(&mut buf) {
                push_u16_escape(*u, out);
            }
            i += ch.len_utf8();
        }
        start = i;
    }
    out.extend_from_slice(&bytes[start..]);
    out.push(b'"');
}

// ---- decoder -----------------------------------------------------------------------------------------------

/// Why `json.loads` failed, as Python reports it.
#[derive(Clone, Debug, PartialEq)]
pub struct LoadError {
    /// Python exception class: "JSONDecodeError", "UnicodeDecodeError" (both ValueError) or "RecursionError".
    pub kind: &'static str,
    pub message: String,
}

impl LoadError {
    /// A ValueError (caught by the desk's `except ValueError`) rather than a RecursionError.
    pub fn is_value_error(&self) -> bool {
        self.kind != "RecursionError"
    }
}

/// Containers nested deeper than this fail like CPython's C scanner (RecursionError).
pub const MAX_DEPTH: usize = 9998;

/// `json.loads(body)` for request bytes: encoding detection (UTF-8/-sig, UTF-16, UTF-32), then the scanner.
/// NaN/Infinity (which Python accepts) and numbers beyond f64 become null; integers beyond 64 bits become floats.
pub fn loads(body: &[u8]) -> Result<Value, LoadError> {
    let text = decode(body)?;
    loads_str(&text)
}

fn unicode_error(msg: String) -> LoadError {
    LoadError { kind: "UnicodeDecodeError", message: msg }
}

fn decode(b: &[u8]) -> Result<std::borrow::Cow<'_, str>, LoadError> {
    let enc = if b.starts_with(&[0, 0, 0xfe, 0xff]) || b.starts_with(&[0xff, 0xfe, 0, 0]) {
        "utf-32"
    } else if b.starts_with(&[0xfe, 0xff]) || b.starts_with(&[0xff, 0xfe]) {
        "utf-16"
    } else if b.starts_with(&[0xef, 0xbb, 0xbf]) {
        "utf-8-sig"
    } else if b.len() >= 4 {
        if b[0] == 0 {
            if b[1] != 0 {
                "utf-16-be"
            } else {
                "utf-32-be"
            }
        } else if b[1] == 0 {
            if b[2] != 0 || b[3] != 0 {
                "utf-16-le"
            } else {
                "utf-32-le"
            }
        } else {
            "utf-8"
        }
    } else if b.len() == 2 && b[0] == 0 {
        "utf-16-be"
    } else if b.len() == 2 && b[1] == 0 {
        "utf-16-le"
    } else {
        "utf-8"
    };
    match enc {
        "utf-8" | "utf-8-sig" => {
            let body = if enc == "utf-8-sig" { &b[3..] } else { b };
            let off = b.len() - body.len();
            match std::str::from_utf8(body) {
                Ok(s) => Ok(std::borrow::Cow::Borrowed(s)),
                Err(e) => {
                    let start = e.valid_up_to();
                    let (end, reason) = match e.error_len() {
                        None => (body.len(), "unexpected end of data"),
                        Some(n) => {
                            let first = body[start];
                            let reason = if (0x80..0xc2).contains(&first) || first >= 0xf5 {
                                "invalid start byte"
                            } else {
                                "invalid continuation byte"
                            };
                            (start + n, reason)
                        }
                    };
                    let codec = if enc == "utf-8" { "utf-8" } else { "utf-8-sig" };
                    let (s0, e0) = (start + off, end + off);
                    let msg = if e0 - s0 <= 1 {
                        format!("'{codec}' codec can't decode byte 0x{:02x} in position {s0}: {reason}", b[s0])
                    } else {
                        format!("'{codec}' codec can't decode bytes in position {s0}-{}: {reason}", e0 - 1)
                    };
                    Err(unicode_error(msg))
                }
            }
        }
        "utf-16" | "utf-16-be" | "utf-16-le" => {
            let (body, be) = match enc {
                "utf-16" => (&b[2..], b[0] == 0xfe),
                "utf-16-be" => (b, true),
                _ => (b, false),
            };
            if body.len() % 2 != 0 {
                return Err(unicode_error(format!(
                    "'{}' codec can't decode byte 0x{:02x} in position {}: truncated data",
                    enc,
                    body[body.len() - 1],
                    b.len() - 1
                )));
            }
            let units: Vec<u16> = body
                .chunks_exact(2)
                .map(|c| if be { u16::from_be_bytes([c[0], c[1]]) } else { u16::from_le_bytes([c[0], c[1]]) })
                .collect();
            String::from_utf16(&units)
                .map(std::borrow::Cow::Owned)
                .map_err(|_| unicode_error(format!("'{enc}' codec can't decode bytes: illegal UTF-16 surrogate")))
        }
        _ => {
            let (body, be) = match enc {
                "utf-32" => (&b[4..], b[0] == 0),
                "utf-32-be" => (b, true),
                _ => (b, false),
            };
            if body.len() % 4 != 0 {
                return Err(unicode_error(format!("'{enc}' codec can't decode bytes: truncated data")));
            }
            let mut s = String::with_capacity(body.len() / 4);
            for c in body.chunks_exact(4) {
                let u = if be { u32::from_be_bytes([c[0], c[1], c[2], c[3]]) } else { u32::from_le_bytes([c[0], c[1], c[2], c[3]]) };
                match char::from_u32(u) {
                    Some(ch) => s.push(ch),
                    None => return Err(unicode_error(format!("'{enc}' codec can't decode bytes: code point not in range(0x110000)"))),
                }
            }
            Ok(std::borrow::Cow::Owned(s))
        }
    }
}

/// `json.loads(text)` for a str.
pub fn loads_str(s: &str) -> Result<Value, LoadError> {
    let p = Parser { s, b: s.as_bytes() };
    if s.starts_with('\u{feff}') {
        return Err(p.err("Unexpected UTF-8 BOM (decode using utf-8-sig)", 0));
    }
    let start = p.skip_ws(0);
    let (v, end) = p.parse(start)?;
    let end = p.skip_ws(end);
    if end != p.b.len() {
        return Err(p.err("Extra data", end));
    }
    Ok(v)
}

struct Parser<'a> {
    s: &'a str,
    b: &'a [u8],
}

enum Frame {
    Array(Vec<Value>),
    Object(Map<String, Value>, String),
}

/// Scanner failure: a hard error, or "no value here" (StopIteration) at a byte position.
enum Fail {
    Err(LoadError),
    Stop(usize),
}

impl Parser<'_> {
    fn err(&self, msg: &str, byte_pos: usize) -> LoadError {
        // positions, lines and columns count characters, not bytes
        let before = &self.s[..byte_pos.min(self.s.len())];
        let pos = before.chars().count();
        let lineno = before.matches('\n').count() + 1;
        let colno = match before.rfind('\n') {
            Some(nl) => pos - self.s[..nl].chars().count(),
            None => pos + 1,
        };
        LoadError { kind: "JSONDecodeError", message: format!("{msg}: line {lineno} column {colno} (char {pos})") }
    }

    fn at(&self, i: usize) -> u8 {
        self.b.get(i).copied().unwrap_or(0)
    }

    fn skip_ws(&self, mut i: usize) -> usize {
        while i < self.b.len() && matches!(self.b[i], b' ' | b'\t' | b'\n' | b'\r') {
            i += 1;
        }
        i
    }

    fn parse(&self, start: usize) -> Result<(Value, usize), LoadError> {
        match self.parse_iter(start) {
            Ok(r) => Ok(r),
            Err(Fail::Err(e)) => Err(e),
            Err(Fail::Stop(at)) => Err(self.err("Expecting value", at)),
        }
    }

    /// One scalar value at `i`, or the opening of a container.
    fn scalar(&self, i: usize) -> Result<Scalar, Fail> {
        let len = self.b.len();
        if i >= len {
            return Err(Fail::Stop(i));
        }
        let rest = &self.b[i..];
        match self.b[i] {
            b'"' => {
                let (s, end) = self.string(i + 1).map_err(Fail::Err)?;
                Ok(Scalar::Value(Value::String(s), end))
            }
            b'{' => Ok(Scalar::OpenObject),
            b'[' => Ok(Scalar::OpenArray),
            b'n' if rest.starts_with(b"null") => Ok(Scalar::Value(Value::Null, i + 4)),
            b't' if rest.starts_with(b"true") => Ok(Scalar::Value(Value::Bool(true), i + 4)),
            b'f' if rest.starts_with(b"false") => Ok(Scalar::Value(Value::Bool(false), i + 5)),
            b'N' if rest.starts_with(b"NaN") => Ok(Scalar::Value(Value::Null, i + 3)),
            b'I' if rest.starts_with(b"Infinity") => Ok(Scalar::Value(Value::Null, i + 8)),
            b'-' if rest.starts_with(b"-Infinity") => Ok(Scalar::Value(Value::Null, i + 9)),
            _ => self.number(i),
        }
    }

    fn number(&self, start: usize) -> Result<Scalar, Fail> {
        let end_idx = self.b.len() as isize - 1;
        let mut idx = start as isize;
        let at = |k: isize| self.at(k as usize);
        if at(idx) == b'-' {
            idx += 1;
            if idx > end_idx {
                return Err(Fail::Stop(start));
            }
        }
        if (b'1'..=b'9').contains(&at(idx)) {
            idx += 1;
            while idx <= end_idx && at(idx).is_ascii_digit() {
                idx += 1;
            }
        } else if at(idx) == b'0' {
            idx += 1;
        } else {
            return Err(Fail::Stop(start));
        }
        let mut is_float = false;
        if idx < end_idx && at(idx) == b'.' && at(idx + 1).is_ascii_digit() {
            is_float = true;
            idx += 2;
            while idx <= end_idx && at(idx).is_ascii_digit() {
                idx += 1;
            }
        }
        if idx < end_idx && (at(idx) == b'e' || at(idx) == b'E') {
            let e_start = idx;
            idx += 1;
            if idx < end_idx && (at(idx) == b'-' || at(idx) == b'+') {
                idx += 1;
            }
            while idx <= end_idx && at(idx).is_ascii_digit() {
                idx += 1;
            }
            if at(idx - 1).is_ascii_digit() {
                is_float = true;
            } else {
                idx = e_start;
            }
        }
        let text = &self.s[start..idx as usize];
        let v = if is_float {
            let x: f64 = text.parse().unwrap_or(f64::NAN);
            Number::from_f64(x).map(Value::Number).unwrap_or(Value::Null)
        } else if let Ok(i) = text.parse::<i64>() {
            Value::from(i)
        } else if let Ok(u) = text.parse::<u64>() {
            Value::from(u)
        } else {
            let x: f64 = text.parse().unwrap_or(f64::NAN);
            Number::from_f64(x).map(Value::Number).unwrap_or(Value::Null)
        };
        Ok(Scalar::Value(v, idx as usize))
    }

    /// A string body starting after the opening quote at `begin - 1`; returns the text and the index after
    /// the closing quote.
    fn string(&self, begin: usize) -> Result<(String, usize), LoadError> {
        let len = self.b.len();
        let mut out = String::new();
        let mut end = begin;
        loop {
            let mut next = end;
            let mut c = 0u8;
            while next < len {
                c = self.b[next];
                if c == b'"' || c == b'\\' {
                    break;
                }
                if c <= 0x1f {
                    return Err(self.err("Invalid control character at", next));
                }
                next += 1;
            }
            if !(next < len && (c == b'"' || c == b'\\')) {
                return Err(self.err("Unterminated string starting at", begin - 1));
            }
            out.push_str(&self.s[end..next]);
            next += 1;
            if c == b'"' {
                return Ok((out, next));
            }
            if next == len {
                return Err(self.err("Unterminated string starting at", begin - 1));
            }
            let e = self.b[next];
            if e != b'u' {
                end = next + 1;
                let ch = match e {
                    b'"' => '"',
                    b'\\' => '\\',
                    b'/' => '/',
                    b'b' => '\u{8}',
                    b'f' => '\u{c}',
                    b'n' => '\n',
                    b'r' => '\r',
                    b't' => '\t',
                    _ => return Err(self.err("Invalid \\escape", end - 2)),
                };
                out.push(ch);
                continue;
            }
            // \uXXXX, possibly a surrogate pair (positions here count bytes; all of them are ASCII)
            next += 1;
            let mut end4 = next + 4;
            if end4 >= len {
                return Err(self.err("Invalid \\uXXXX escape", next - 1));
            }
            let mut code: u32 = 0;
            for k in next..end4 {
                match (self.b[k] as char).to_digit(16) {
                    Some(d) => code = (code << 4) | d,
                    None => return Err(self.err("Invalid \\uXXXX escape", end4 - 5)),
                }
            }
            let mut n2 = end4;
            if (0xd800..0xdc00).contains(&code) && end4 + 6 < len && self.b[n2] == b'\\' && self.b[n2 + 1] == b'u' {
                n2 += 2;
                let e2 = end4 + 6;
                let mut c2: u32 = 0;
                for k in n2..e2 {
                    match (self.b[k] as char).to_digit(16) {
                        Some(d) => c2 = (c2 << 4) | d,
                        None => return Err(self.err("Invalid \\uXXXX escape", e2 - 5)),
                    }
                }
                if (0xdc00..0xe000).contains(&c2) {
                    code = 0x10000 + (((code - 0xd800) << 10) | (c2 - 0xdc00));
                    end4 = e2;
                }
            }
            // a lone surrogate cannot live in a Rust string
            out.push(char::from_u32(code).unwrap_or('\u{fffd}'));
            end = end4;
        }
    }

    fn parse_iter(&self, start: usize) -> Result<(Value, usize), Fail> {
        let mut stack: Vec<Frame> = Vec::new();
        let mut idx = start;
        loop {
            // read a value at idx (after whitespace has been skipped by the caller)
            let (mut value, mut after) = match self.scalar(idx)? {
                Scalar::Value(v, e) => (v, e),
                Scalar::OpenArray => {
                    if stack.len() >= MAX_DEPTH {
                        return Err(Fail::Err(recursion("array")));
                    }
                    let i = self.skip_ws(idx + 1);
                    if self.at(i) == b']' && i < self.b.len() {
                        (Value::Array(Vec::new()), i + 1)
                    } else {
                        stack.push(Frame::Array(Vec::new()));
                        idx = i;
                        continue;
                    }
                }
                Scalar::OpenObject => {
                    if stack.len() >= MAX_DEPTH {
                        return Err(Fail::Err(recursion("object")));
                    }
                    let i = self.skip_ws(idx + 1);
                    if i < self.b.len() && self.b[i] == b'}' {
                        (Value::Object(Map::new()), i + 1)
                    } else {
                        let (key, j) = self.key(i)?;
                        stack.push(Frame::Object(Map::new(), key));
                        idx = j;
                        continue;
                    }
                }
            };
            // hand the value to the enclosing containers, closing those that end here
            loop {
                let Some(top) = stack.last_mut() else { return Ok((value, after)) };
                let i = self.skip_ws(after);
                let len = self.b.len();
                match top {
                    Frame::Array(items) => {
                        items.push(value);
                        if i < len && self.b[i] == b']' {
                            let Some(Frame::Array(items)) = stack.pop() else { unreachable!() };
                            value = Value::Array(items);
                            after = i + 1;
                            continue;
                        }
                        if i >= len || self.b[i] != b',' {
                            return Err(Fail::Err(self.err("Expecting ',' delimiter", i)));
                        }
                        let j = self.skip_ws(i + 1);
                        if j < len && self.b[j] == b']' {
                            return Err(Fail::Err(self.err("Illegal trailing comma before end of array", i)));
                        }
                        idx = j;
                        break;
                    }
                    Frame::Object(map, key) => {
                        map.insert(std::mem::take(key), value);
                        if i < len && self.b[i] == b'}' {
                            let Some(Frame::Object(map, _)) = stack.pop() else { unreachable!() };
                            value = Value::Object(map);
                            after = i + 1;
                            continue;
                        }
                        if i >= len || self.b[i] != b',' {
                            return Err(Fail::Err(self.err("Expecting ',' delimiter", i)));
                        }
                        let j = self.skip_ws(i + 1);
                        if j < len && self.b[j] == b'}' {
                            return Err(Fail::Err(self.err("Illegal trailing comma before end of object", i)));
                        }
                        let (k, next) = self.key(j)?;
                        *key = k;
                        idx = next;
                        break;
                    }
                }
            }
        }
    }

    /// A property name at `i`, the ':' and the whitespace after it; returns the key and the value's index.
    fn key(&self, i: usize) -> Result<(String, usize), Fail> {
        if i >= self.b.len() || self.b[i] != b'"' {
            return Err(Fail::Err(self.err("Expecting property name enclosed in double quotes", i)));
        }
        let (key, j) = self.string(i + 1).map_err(Fail::Err)?;
        let j = self.skip_ws(j);
        if j >= self.b.len() || self.b[j] != b':' {
            return Err(Fail::Err(self.err("Expecting ':' delimiter", j)));
        }
        Ok((key, self.skip_ws(j + 1)))
    }
}

enum Scalar {
    Value(Value, usize),
    OpenArray,
    OpenObject,
}

fn recursion(what: &str) -> LoadError {
    LoadError {
        kind: "RecursionError",
        message: format!("maximum recursion depth exceeded while decoding a JSON {what} from a unicode string"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn msg(s: &str) -> String {
        loads(s.as_bytes()).unwrap_err().message
    }

    #[test]
    fn dumps_like_python() {
        let v = json!({"a": [1, 2.0, -0.0, 1e-5, 1e16, 123.456, "é\u{1F600}\"\n\u{7f}"], "b": null, "c": {}});
        assert_eq!(
            String::from_utf8(dumps(&v)).unwrap(),
            r#"{"a": [1, 2.0, -0.0, 1e-05, 1e+16, 123.456, "\u00e9\ud83d\ude00\"\n\u007f"], "b": null, "c": {}}"#
        );
        // exact ties between two shortest digit strings go to the even digit, as in Python's repr
        let ties = json!([584158728725928.25, -1465184862826889.25, 0.5, 2.5e-300]);
        assert_eq!(String::from_utf8(dumps(&ties)).unwrap(), "[584158728725928.2, -1465184862826889.2, 0.5, 2.5e-300]");
    }

    #[test]
    fn loads_errors_like_python() {
        assert_eq!(msg(""), "Expecting value: line 1 column 1 (char 0)");
        assert_eq!(msg("[1,]"), "Illegal trailing comma before end of array: line 1 column 3 (char 2)");
        assert_eq!(msg("{\"a\":1,}"), "Illegal trailing comma before end of object: line 1 column 7 (char 6)");
        assert_eq!(msg("{\"a\" 1}"), "Expecting ':' delimiter: line 1 column 6 (char 5)");
        assert_eq!(msg("{1:2}"), "Expecting property name enclosed in double quotes: line 1 column 2 (char 1)");
        assert_eq!(msg("[1 2]"), "Expecting ',' delimiter: line 1 column 4 (char 3)");
        assert_eq!(msg("\"abc"), "Unterminated string starting at: line 1 column 1 (char 0)");
        assert_eq!(msg("\"a\\x\""), "Invalid \\escape: line 1 column 3 (char 2)");
        assert_eq!(msg("\"\\u12x4\""), "Invalid \\uXXXX escape: line 1 column 3 (char 2)");
        assert_eq!(msg("01"), "Extra data: line 1 column 2 (char 1)");
        assert_eq!(msg("1."), "Extra data: line 1 column 2 (char 1)");
        assert_eq!(msg("\"a\nb\""), "Invalid control character at: line 1 column 3 (char 2)");
        assert_eq!(msg("["), "Expecting value: line 1 column 2 (char 1)");
        assert_eq!(msg("{"), "Expecting property name enclosed in double quotes: line 1 column 2 (char 1)");
        assert_eq!(msg("{\"a\":"), "Expecting value: line 1 column 6 (char 5)");
        assert_eq!(msg(" \n [1,\n x]"), "Expecting value: line 3 column 2 (char 8)");
        assert_eq!(msg("[\"é\",x]"), "Expecting value: line 1 column 6 (char 5)");
        assert_eq!(loads(b"\xff").unwrap_err().message, "'utf-8' codec can't decode byte 0xff in position 0: invalid start byte");
        assert_eq!(
            loads(b"a\xe2\x82").unwrap_err().message,
            "'utf-8' codec can't decode bytes in position 1-2: unexpected end of data"
        );
        assert_eq!(
            loads(b"\xe2(\xa1").unwrap_err().message,
            "'utf-8' codec can't decode byte 0xe2 in position 0: invalid continuation byte"
        );
        assert_eq!(loads(b"\xef\xbb\xbf{}").unwrap(), json!({}));
        assert_eq!(loads(b"\x00{\x00}").unwrap(), json!({}));
        let deep = "[".repeat(9998) + &"]".repeat(9998);
        assert!(loads(deep.as_bytes()).is_ok());
        let deeper = "[".repeat(9999) + &"]".repeat(9999);
        assert_eq!(loads(deeper.as_bytes()).unwrap_err().kind, "RecursionError");
        assert_eq!(loads(b"{\"a\": 1, \"a\": [2, {\"b\": -0}]}").unwrap(), json!({"a": [2, {"b": 0}]}));
    }
}
