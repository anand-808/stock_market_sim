//! How files travel between the two servers: a line of JSON for each, then its bytes, then a line with their SHA-256.
//! The last line says how many there were, so half a stream is never taken for a whole one.

use std::io::{BufRead, Read, Write};

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use crate::{hex, say, Res};

/// One file of the desk.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Item {
    /// "desk": in the desk's folder; "system": outside it
    pub area: String,
    pub path: String,
    pub size: u64,
    pub mode: u32,
    pub owner: String,
    /// last written, seconds since 1970
    #[serde(default)]
    pub time: i64,
    /// a link: where it points
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub link: Option<String>,
    /// the receiver has this very file in its place: no bytes are sent
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub here: bool,
}
impl Item {
    fn sent(&self) -> u64 {
        if self.here { 0 } else { self.size }
    }
}

#[derive(Serialize, Deserialize)]
struct Line {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    file: Option<Item>,
    /// its SHA-256, when the sender knew it beforehand
    #[serde(default, skip_serializing_if = "Option::is_none")]
    known: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    about: Option<About>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    end: Option<usize>,
}

/// What a server says of itself, for the list in the zip.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct About {
    pub server: u8,
    pub root: String,
    pub running: Vec<String>,
    pub enabled: Vec<String>,
    /// open paper trades of each database
    pub open: std::collections::BTreeMap<String, i64>,
    /// open real trades
    pub real: i64,
    pub program: String,
    #[serde(default)]
    pub address: String,
}

pub struct Sender<W: Write> {
    to: W,
    n: usize,
}
impl<W: Write> Sender<W> {
    pub fn new(to: W) -> Self {
        Sender { to, n: 0 }
    }
    fn line(&mut self, l: &Line) -> Res<()> {
        serde_json::to_writer(&mut self.to, l).map_err(say("the other server"))?;
        self.to.write_all(b"\n").map_err(say("the other server"))
    }
    pub fn file(&mut self, item: &Item, known: Option<String>, from: &mut dyn Read) -> Res<()> {
        self.line(&Line { file: Some(item.clone()), known, about: None, end: None })?;
        let mut h = Sha256::new();
        copy_exact(from, item.sent(), &item.path, |b| {
            h.update(b);
            self.to.write_all(b).map_err(say("the other server"))
        })?;
        writeln!(self.to, "{}", hex(&h.finalize())).map_err(say("the other server"))?;
        self.n += 1;
        Ok(())
    }
    pub fn end(mut self, about: Option<About>) -> Res<()> {
        let n = self.n;
        self.line(&Line { file: None, known: None, about, end: Some(n) })?;
        self.to.flush().map_err(say("the other server"))
    }
}

pub fn copy_exact(from: &mut dyn Read, size: u64, name: &str, mut each: impl FnMut(&[u8]) -> Res<()>) -> Res<()> {
    let mut left = size;
    let mut buf = vec![0u8; 128 * 1024];
    while left > 0 {
        let want = buf.len().min(left as usize);
        let n = from.read(&mut buf[..want]).map_err(say(name))?;
        if n == 0 {
            return Err(format!("{name} ended early"));
        }
        each(&buf[..n])?;
        left -= n as u64;
    }
    Ok(())
}

/// Hands every file to `take`, which must read all of it. The answer: what the sender said of itself.
pub fn receive(from: &mut dyn BufRead, mut take: impl FnMut(&Item, Option<String>, &mut dyn Read) -> Res<()>) -> Res<Option<About>> {
    let mut n = 0;
    loop {
        let mut line = vec![];
        from.take(1 << 20).read_until(b'\n', &mut line).map_err(say("the other server"))?;
        if line.is_empty() {
            return Err("the other server stopped in the middle".into());
        }
        let l: Line = serde_json::from_slice(&line).map_err(|_| "the other server sent something else than files".to_string())?;
        if let Some(end) = l.end {
            return if end == n { Ok(l.about) } else { Err("files from the other server are missing".into()) };
        }
        let item = l.file.ok_or("the other server sent something else than files")?;
        let mut h = Hashing { from: &mut *from, left: item.sent(), h: Sha256::new() };
        take(&item, l.known, &mut h)?;
        if h.left > 0 {
            return Err(format!("{} was not read to its end", item.path));
        }
        let got = hex(&h.h.finalize());
        let mut tag = String::new();
        from.take(65).read_line(&mut tag).map_err(say("the other server"))?;
        if tag.trim_end() != got {
            return Err(format!("{} was damaged on its way between the servers", item.path));
        }
        n += 1;
    }
}

struct Hashing<'a> {
    from: &'a mut dyn BufRead,
    left: u64,
    h: Sha256,
}
impl Read for Hashing<'_> {
    fn read(&mut self, b: &mut [u8]) -> std::io::Result<usize> {
        if self.left == 0 || b.is_empty() {
            return Ok(0);
        }
        let want = b.len().min(self.left as usize);
        let n = self.from.read(&mut b[..want])?;
        if n == 0 {
            return Err(std::io::Error::new(std::io::ErrorKind::UnexpectedEof, "the other server stopped in the middle"));
        }
        self.h.update(&b[..n]);
        self.left -= n as u64;
        Ok(n)
    }
}
