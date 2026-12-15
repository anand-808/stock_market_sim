//! The bits of Python's standard library the HTTP layer of webui.py leans on, with the same results and the
//! same error texts: `int(text)`, `urllib.parse.urlparse(...).path/.query`, `parse_qs`, `date.fromisoformat`,
//! `datetime.fromisoformat` (CPython's C implementation), `html.escape(quote=False)` and `repr(str)`.

use chrono::{Datelike, FixedOffset, NaiveDate, NaiveDateTime, NaiveTime};
use dcore::{Dt, Settings};

pub use misc::util::py_repr_str;

/// Python `str.isspace()` for one character.
pub fn py_isspace(c: char) -> bool {
    misc::util::py_isspace(c)
}

/// `int(text)` in base 10. Values beyond the i64 range saturate (Python keeps the exact big integer).
pub fn py_int(text: &str) -> Result<i64, String> {
    let bad = || format!("invalid literal for int() with base 10: {}", py_repr_str(text));
    let t = text.trim_matches(py_isspace);
    let (neg, digits) = match t.as_bytes().first() {
        Some(b'-') => (true, &t[1..]),
        Some(b'+') => (false, &t[1..]),
        _ => (false, t),
    };
    if digits.is_empty() {
        return Err(bad());
    }
    let mut value: i128 = 0;
    let mut prev_digit = false;
    for c in digits.chars() {
        if c == '_' {
            if !prev_digit {
                return Err(bad());
            }
            prev_digit = false;
            continue;
        }
        let d = c.to_digit(10).filter(|_| c.is_ascii_digit()).or_else(|| unicode_decimal(c));
        let Some(d) = d else { return Err(bad()) };
        prev_digit = true;
        if value < i128::from(i64::MAX) + 2 {
            value = value * 10 + i128::from(d);
        }
    }
    if !prev_digit {
        return Err(bad());
    }
    let v = if neg { -value } else { value };
    Ok(v.clamp(i128::from(i64::MIN), i128::from(i64::MAX)) as i64)
}

/// Decimal digits of other scripts that `int()` accepts (the common Unicode `Nd` blocks).
fn unicode_decimal(c: char) -> Option<u32> {
    const ZEROS: [u32; 24] = [
        0x0660, 0x06F0, 0x07C0, 0x0966, 0x09E6, 0x0A66, 0x0AE6, 0x0B66, 0x0BE6, 0x0C66, 0x0CE6, 0x0D66, 0x0DE6,
        0x0E50, 0x0ED0, 0x0F20, 0x1040, 0x1090, 0x17E0, 0x1810, 0xFF10, 0x1946, 0x19D0, 0x1A80,
    ];
    let u = c as u32;
    ZEROS.iter().find(|&&z| u >= z && u < z + 10).map(|&z| u - z)
}

/// `html.escape(text, quote=False)`.
pub fn html_escape(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for c in text.chars() {
        match c {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            c => out.push(c),
        }
    }
    out
}

// ---- urllib.parse ------------------------------------------------------------------------------------------

/// The parts of `urlparse(raw)` the desk reads.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct UrlParts {
    pub scheme: String,
    pub netloc: String,
    pub path: String,
    pub params: String,
    pub query: String,
    pub fragment: String,
}

/// `urllib.parse.urlparse(url)`. `Err` where Python raises (an unbalanced IPv6 bracket in the host).
pub fn urlparse(url: &str) -> Result<UrlParts, String> {
    // lstrip C0 controls and space; drop tab/CR/LF anywhere
    let mut u: String = url.trim_start_matches(|c: char| c <= ' ').chars().filter(|c| !matches!(c, '\t' | '\r' | '\n')).collect();
    let mut parts = UrlParts::default();
    if let Some(i) = u.find(':') {
        let first = u.chars().next().unwrap_or(' ');
        if i > 0 && first.is_ascii_alphabetic() && u[..i].chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, '+' | '-' | '.')) {
            parts.scheme = u[..i].to_ascii_lowercase();
            u = u[i + 1..].to_string();
        }
    }
    if u.starts_with("//") {
        let rest = &u[2..];
        let delim = rest.find(['/', '?', '#']).unwrap_or(rest.len());
        parts.netloc = rest[..delim].to_string();
        u = rest[delim..].to_string();
        let (o, c) = (parts.netloc.contains('['), parts.netloc.contains(']'));
        if o != c {
            return Err("Invalid IPv6 URL".into());
        }
    }
    if let Some(i) = u.find('#') {
        parts.fragment = u[i + 1..].to_string();
        u.truncate(i);
    }
    if let Some(i) = u.find('?') {
        parts.query = u[i + 1..].to_string();
        u.truncate(i);
    }
    const USES_PARAMS: [&str; 16] =
        ["", "ftp", "hdl", "prospero", "http", "imap", "https", "shttp", "rtsp", "rtsps", "rtspu", "sip", "sips", "mms", "sftp", "tel"];
    if USES_PARAMS.contains(&parts.scheme.as_str()) && u.contains(';') {
        let i = match u.rfind('/') {
            Some(slash) => u[slash..].find(';').map(|j| slash + j),
            None => u.find(';'),
        };
        if let Some(i) = i {
            parts.params = u[i + 1..].to_string();
            u.truncate(i);
        }
    }
    parts.path = u;
    Ok(parts)
}

/// `parse_qs(query)`: names in first-seen order, each with its values; blank values are dropped.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Query(pub Vec<(String, Vec<String>)>);

impl Query {
    pub fn parse(query: &str) -> Query {
        let mut out: Vec<(String, Vec<String>)> = Vec::new();
        for pair in query.split('&') {
            if pair.is_empty() {
                continue;
            }
            let Some((name, value)) = pair.split_once('=') else { continue };
            if value.is_empty() {
                continue;
            }
            let name = unquote(&name.replace('+', " "));
            let value = unquote(&value.replace('+', " "));
            match out.iter_mut().find(|(n, _)| *n == name) {
                Some((_, values)) => values.push(value),
                None => out.push((name, vec![value])),
            }
        }
        Query(out)
    }

    /// All values of `name`.
    pub fn get(&self, name: &str) -> Option<&[String]> {
        self.0.iter().find(|(n, _)| n == name).map(|(_, v)| v.as_slice())
    }

    /// `_first(query, name)`: the first value of `name`.
    pub fn first(&self, name: &str) -> Option<&str> {
        self.get(name).and_then(|v| v.first()).map(|s| s.as_str())
    }

    /// The query as Python's dict of lists, for echoing (JSON object of string arrays).
    pub fn to_json(&self) -> serde_json::Value {
        let mut m = serde_json::Map::new();
        for (k, v) in &self.0 {
            m.insert(k.clone(), serde_json::Value::from(v.clone()));
        }
        serde_json::Value::Object(m)
    }
}

fn hexval(b: u8) -> Option<u8> {
    match b {
        b'0'..=b'9' => Some(b - b'0'),
        b'a'..=b'f' => Some(b - b'a' + 10),
        b'A'..=b'F' => Some(b - b'A' + 10),
        _ => None,
    }
}

/// `urllib.parse.unquote(text)` (UTF-8, errors="replace"); ASCII runs are decoded one by one, other
/// characters pass through as they are.
pub fn unquote(text: &str) -> String {
    if !text.contains('%') {
        return text.to_string();
    }
    let mut out = String::with_capacity(text.len());
    let mut run: Vec<u8> = Vec::new();
    let flush = |run: &mut Vec<u8>, out: &mut String| {
        if !run.is_empty() {
            out.push_str(&String::from_utf8_lossy(&unquote_bytes(run)));
            run.clear();
        }
    };
    for c in text.chars() {
        if c.is_ascii() {
            run.push(c as u8);
        } else {
            flush(&mut run, &mut out);
            out.push(c);
        }
    }
    flush(&mut run, &mut out);
    out
}

fn unquote_bytes(b: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(b.len());
    let mut i = 0;
    while i < b.len() {
        if b[i] == b'%' && i + 2 < b.len() {
            if let (Some(h), Some(l)) = (hexval(b[i + 1]), hexval(b[i + 2])) {
                out.push(h * 16 + l);
                i += 3;
                continue;
            }
        }
        out.push(b[i]);
        i += 1;
    }
    out
}

// ---- datetime.fromisoformat (CPython's C parser) -------------------------------------------------------------

/// A `datetime` from `fromisoformat`: wall time and, when the text had one, its UTC offset in seconds
/// (Python keeps microseconds of an offset; they are dropped here).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct PyDateTime {
    pub naive: NaiveDateTime,
    pub offset: Option<i32>,
}

impl PyDateTime {
    /// `clock.localize(dt, cfg)`: attach the market zone to a naive time, convert an aware one.
    pub fn localize(&self, cfg: &Settings) -> Dt {
        match self.offset {
            None => dcore::clock::localize_naive(self.naive, cfg),
            Some(secs) => {
                let tz = FixedOffset::east_opt(secs).unwrap_or_else(|| FixedOffset::east_opt(0).unwrap());
                let aware = self.naive.and_local_timezone(tz).single().expect("fixed offset");
                dcore::clock::localize(aware, cfg)
            }
        }
    }

    /// `isoformat()`.
    pub fn isoformat(&self) -> String {
        let mut s = dcore::clock::naive_iso(&self.naive);
        if let Some(off) = self.offset {
            let sign = if off < 0 { '-' } else { '+' };
            let a = off.abs();
            s.push_str(&format!("{sign}{:02}:{:02}", a / 3600, (a % 3600) / 60));
            if a % 60 != 0 {
                s.push_str(&format!(":{:02}", a % 60));
            }
        }
        s
    }
}

struct CStr<'a>(&'a [u8]);

impl CStr<'_> {
    /// The byte at `i`, NUL past the end (C strings).
    fn at(&self, i: usize) -> u8 {
        self.0.get(i).copied().unwrap_or(0)
    }
    fn digits(&self, p: usize, n: usize, var: &mut i64) -> Option<usize> {
        for k in 0..n {
            let c = self.at(p + k);
            if !c.is_ascii_digit() {
                return None;
            }
            *var = *var * 10 + i64::from(c - b'0');
        }
        Some(p + n)
    }
}

fn days_in_month(year: i64, month: i64) -> i64 {
    const DIM: [i64; 13] = [0, 31, 28, 31, 30, 31, 30, 31, 31, 30, 31, 30, 31];
    let leap = year % 4 == 0 && (year % 100 != 0 || year % 400 == 0);
    if month == 2 && leap {
        29
    } else {
        DIM[month as usize]
    }
}

fn ymd_to_ord(y: i64, m: i64, d: i64) -> i64 {
    let y1 = y - 1;
    let before_year = y1 * 365 + y1 / 4 - y1 / 100 + y1 / 400;
    let mut before_month = 0;
    for mm in 1..m {
        before_month += days_in_month(y, mm);
    }
    before_year + before_month + d
}

/// `parse_isoformat_date`: 0 ok, negative on failure (the exact code does not matter to callers).
fn parse_isoformat_date(s: &CStr, start: usize, len: usize, ymd: &mut [i64; 3]) -> i32 {
    let mut p = start;
    let Some(np) = s.digits(p, 4, &mut ymd[0]) else { return -1 };
    p = np;
    let sep = s.at(p) == b'-';
    if sep {
        p += 1;
    }
    if s.at(p) == b'W' {
        p += 1;
        let (mut week, mut day) = (0i64, 0i64);
        let Some(np) = s.digits(p, 2, &mut week) else { return -3 };
        p = np;
        if p - start < len {
            if sep {
                let c = s.at(p);
                p += 1;
                if c != b'-' {
                    return -2;
                }
            }
            let Some(np) = s.digits(p, 1, &mut day) else { return -4 };
            let _ = np;
        } else {
            day = 1;
        }
        let year = ymd[0];
        if !(1..=9999).contains(&year) {
            return -7;
        }
        if week <= 0 || week >= 53 {
            let mut out = true;
            if week == 53 {
                let first_weekday = ymd_to_ord(year, 1, 1) % 7;
                let leap = year % 4 == 0 && (year % 100 != 0 || year % 400 == 0);
                if first_weekday == 4 || (first_weekday == 3 && leap) {
                    out = false;
                }
            }
            if out {
                return -5;
            }
        }
        if day <= 0 || day >= 8 {
            return -6;
        }
        let first_day = ymd_to_ord(year, 1, 1);
        let first_weekday = (first_day + 6) % 7;
        let mut monday = first_day - first_weekday;
        if first_weekday > 3 {
            monday += 7;
        }
        let ord = monday + (week - 1) * 7 + day - 1;
        match NaiveDate::from_num_days_from_ce_opt(ord as i32) {
            Some(d) => {
                *ymd = [i64::from(d.year()), i64::from(d.month()), i64::from(d.day())];
                return 0;
            }
            None => return -7,
        }
    }
    let Some(np) = s.digits(p, 2, &mut ymd[1]) else { return -1 };
    p = np;
    if sep {
        let c = s.at(p);
        p += 1;
        if c != b'-' {
            return -2;
        }
    }
    if s.digits(p, 2, &mut ymd[2]).is_none() {
        return -1;
    }
    0
}

fn check_date(y: i64, m: i64, d: i64) -> Result<NaiveDate, String> {
    if !(1..=9999).contains(&y) {
        return Err(format!("year {y} is out of range"));
    }
    if !(1..=12).contains(&m) {
        return Err("month must be in 1..12".into());
    }
    if d < 1 || d > days_in_month(y, m) {
        return Err("day is out of range for month".into());
    }
    Ok(NaiveDate::from_ymd_opt(y as i32, m as u32, d as u32).expect("checked"))
}

/// `date.fromisoformat(text)`.
pub fn date_fromisoformat(text: &str) -> Result<NaiveDate, String> {
    let invalid = || format!("Invalid isoformat string: {}", py_repr_str(text));
    let bytes = text.as_bytes();
    let len = bytes.len();
    if !(len == 7 || len == 8 || len == 10) {
        return Err(invalid());
    }
    let mut ymd = [0i64; 3];
    if parse_isoformat_date(&CStr(bytes), 0, len, &mut ymd) < 0 {
        return Err(invalid());
    }
    check_date(ymd[0], ymd[1], ymd[2])
}

fn find_separator(s: &CStr, len: usize) -> isize {
    if len == 7 {
        return 7;
    }
    if s.at(4) == b'-' {
        if s.at(5) == b'W' {
            if len < 8 {
                return -1;
            }
            if len > 8 && s.at(8) == b'-' {
                if len == 9 {
                    return -1;
                }
                if len > 10 && s.at(10).is_ascii_digit() {
                    return 8;
                }
                return 10;
            }
            8
        } else {
            10
        }
    } else if s.at(4) == b'W' {
        let mut idx = 7;
        while idx < len {
            if !s.at(idx).is_ascii_digit() {
                break;
            }
            idx += 1;
        }
        if idx < 9 {
            return idx as isize;
        }
        if idx % 2 == 0 {
            7
        } else {
            8
        }
    } else {
        8
    }
}

/// `parse_hh_mm_ss_ff` over [p, end): returns (rv, [h, m, s, us]).
fn parse_hh_mm_ss_ff(s: &CStr, p0: usize, end: usize) -> (i32, [i64; 4]) {
    let mut v = [0i64; 4];
    let mut p = p0;
    let mut has_sep = true;
    let mut i = 0;
    let mut frac = false;
    while i < 3 {
        match s.digits(p, 2, &mut v[i]) {
            Some(np) => p = np,
            None => return (-3, v),
        }
        let c = s.at(p);
        p += 1;
        if i == 0 {
            has_sep = c == b':';
        }
        if p >= end {
            return (i32::from(c != 0), v);
        } else if has_sep && c == b':' {
            i += 1;
            continue;
        } else if c == b'.' || c == b',' {
            frac = true;
            break;
        } else if !has_sep {
            p -= 1;
        } else {
            return (-4, v);
        }
        i += 1;
    }
    let _ = frac;
    let remains = end - p;
    let to_parse = remains.min(6);
    match s.digits(p, to_parse, &mut v[3]) {
        Some(np) => p = np,
        None => return (-3, v),
    }
    const CORRECTION: [i64; 5] = [100000, 10000, 1000, 100, 10];
    if to_parse < 6 {
        if to_parse == 0 {
            return (-3, v);
        }
        v[3] *= CORRECTION[to_parse - 1];
    }
    while s.at(p).is_ascii_digit() {
        p += 1;
    }
    (i32::from(s.at(p) != 0), v)
}

/// `parse_isoformat_time`: (rv, [h, m, s, us], tz offset seconds, tz microseconds).
fn parse_isoformat_time(s: &CStr, p: usize, len: usize) -> (i32, [i64; 4], i64, i64) {
    let end = p + len;
    let mut tz = p;
    loop {
        let c = s.at(tz);
        if c == b'Z' || c == b'+' || c == b'-' {
            break;
        }
        tz += 1;
        if tz >= end {
            break;
        }
    }
    let (rv, t) = parse_hh_mm_ss_ff(s, p, tz);
    if rv < 0 {
        return (rv, t, 0, 0);
    } else if tz == end {
        return (if rv == 1 { -5 } else { 0 }, t, 0, 0);
    }
    if s.at(tz) == b'Z' {
        return (if s.at(tz + 1) != 0 { -5 } else { 1 }, t, 0, 0);
    }
    let sign = if s.at(tz) == b'-' { -1 } else { 1 };
    let (rv2, z) = parse_hh_mm_ss_ff(s, tz + 1, end);
    let off = sign * (z[0] * 3600 + z[1] * 60 + z[2]);
    (if rv2 != 0 { -5 } else { 1 }, t, off, sign * z[3])
}

/// `repr(timedelta(seconds=secs, microseconds=us))`.
fn timedelta_repr(secs: i64, us: i64) -> String {
    let total = secs * 1_000_000 + us;
    let days = total.div_euclid(86_400_000_000);
    let rem = total.rem_euclid(86_400_000_000);
    let (s, u) = (rem / 1_000_000, rem % 1_000_000);
    let mut parts = Vec::new();
    if days != 0 {
        parts.push(format!("days={days}"));
    }
    if s != 0 {
        parts.push(format!("seconds={s}"));
    }
    if u != 0 {
        parts.push(format!("microseconds={u}"));
    }
    if parts.is_empty() {
        "datetime.timedelta(0)".into()
    } else {
        format!("datetime.timedelta({})", parts.join(", "))
    }
}

/// `datetime.fromisoformat(text)`.
pub fn datetime_fromisoformat(text: &str) -> Result<PyDateTime, String> {
    let invalid = || format!("Invalid isoformat string: {}", py_repr_str(text));
    let bytes = text.as_bytes();
    let s = CStr(bytes);
    let len = bytes.len();
    let sep = find_separator(&s, len);
    let date_len = if sep < 0 { usize::MAX } else { sep as usize };
    let mut ymd = [0i64; 3];
    let mut rv = parse_isoformat_date(&s, 0, date_len, &mut ymd);
    let mut t = [0i64; 4];
    let (mut off, mut off_us) = (0i64, 0i64);
    if rv == 0 && (len as isize) > sep {
        let start = (sep + 1) as usize;
        let (r, tt, o, ou) = parse_isoformat_time(&s, start, len - start);
        rv = r;
        t = tt;
        off = o;
        off_us = ou;
    }
    if rv < 0 {
        return Err(invalid());
    }
    let offset = if rv == 1 {
        if off == 0 && off_us == 0 {
            Some(0)
        } else {
            let total_us = off * 1_000_000 + off_us;
            if total_us.abs() >= 86_400_000_000 {
                return Err(format!(
                    "offset must be a timedelta strictly between -timedelta(hours=24) and timedelta(hours=24), not {}.",
                    timedelta_repr(off, off_us)
                ));
            }
            Some(off as i32)
        }
    } else {
        None
    };
    let date = check_date(ymd[0], ymd[1], ymd[2])?;
    if !(0..=23).contains(&t[0]) {
        return Err("hour must be in 0..23".into());
    }
    if !(0..=59).contains(&t[1]) {
        return Err("minute must be in 0..59".into());
    }
    if !(0..=59).contains(&t[2]) {
        return Err("second must be in 0..59".into());
    }
    let time = NaiveTime::from_hms_micro_opt(t[0] as u32, t[1] as u32, t[2] as u32, t[3] as u32).expect("checked");
    Ok(PyDateTime { naive: date.and_time(time), offset })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ints_and_urls() {
        assert_eq!(py_int(" 12 "), Ok(12));
        assert_eq!(py_int("1_0"), Ok(10));
        assert_eq!(py_int("1.5").unwrap_err(), "invalid literal for int() with base 10: '1.5'");
        assert_eq!(py_int("it's").unwrap_err(), "invalid literal for int() with base 10: \"it's\"");
        assert_eq!(py_int("\u{663}"), Ok(3));
        let u = urlparse("/data/x;a=b?q=1&r=%41+b#frag").unwrap();
        assert_eq!((u.path.as_str(), u.params.as_str(), u.query.as_str()), ("/data/x", "a=b", "q=1&r=%41+b"));
        let q = Query::parse(&u.query);
        assert_eq!(q.first("r"), Some("A b"));
        assert_eq!(Query::parse("a=&b=1&b=2&c").0, vec![("b".to_string(), vec!["1".to_string(), "2".to_string()])]);
    }
}
