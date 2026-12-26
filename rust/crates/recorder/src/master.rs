//! The F&O stocks and their near options, from INDstocks' instrument list. The desk downloads that list once a day
//! into `<database folder>/instruments/`; the recorders read the desk's copy when it is there and fetch their own
//! otherwise. Unlike the desk, which keeps every instrument in memory, only the contracts to record are kept.

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::io::{BufRead, BufReader};
use std::path::{Path, PathBuf};

use chrono::{Duration, NaiveDate};
use dcore::clock::date_iso;
use dcore::model::Kind;
use feeds::feeds::{parse_instrument_row, DictRec, DictRecords, IndstocksFeed, Interner};

use crate::net::{Fetch, BROWSER};
use crate::{text, Res};

#[derive(Clone, Debug, PartialEq)]
pub struct Contract {
    /// the broker's code for quotes: "NFO_51011"
    pub code: String,
    pub expiry: NaiveDate,
    pub strike: f64,
    pub kind: Kind,
}

/// One stock with running options.
#[derive(Clone, Debug)]
pub struct Stock {
    /// NSE symbol ("BAJAJ-AUTO")
    pub symbol: String,
    /// the stock's own quote code ("NSE_2885") and its id, which the option chain call wants
    pub code: String,
    pub id: String,
    pub lot: f64,
    /// contracts of its two nearest expiries, by expiry, strike, call before put
    pub contracts: Vec<Contract>,
}

impl Stock {
    pub fn expiries(&self) -> Vec<NaiveDate> {
        self.contracts.iter().map(|c| c.expiry).collect::<BTreeSet<_>>().into_iter().collect()
    }
}

#[derive(Clone, Debug, Default)]
pub struct Master {
    pub stocks: BTreeMap<String, Stock>,
    /// BSE scrip code -> NSE symbol, for the stocks above (BSE's results calendar goes by scrip code)
    pub bse: HashMap<String, String>,
    /// the desk's indices: F&O symbol -> running expiries
    pub indices: BTreeMap<String, Vec<NaiveDate>>,
}

fn list_name(source: &str, day: NaiveDate) -> String {
    format!("indstocks_{source}_{}.csv", date_iso(day))
}

/// Whether a list file is whole: not written to in the last half minute, and ending with a line.
fn settled(p: &Path) -> bool {
    use std::io::{Read, Seek, SeekFrom};
    let quiet = std::fs::metadata(p)
        .and_then(|m| m.modified())
        .ok()
        .and_then(|t| t.elapsed().ok())
        .is_some_and(|age| age.as_secs() >= 30);
    let whole = std::fs::File::open(p).and_then(|mut f| {
        f.seek(SeekFrom::End(-1))?;
        let mut b = [0u8; 1];
        f.read_exact(&mut b)?;
        Ok(b[0] == b'\n')
    });
    quiet && whole.unwrap_or(false)
}

/// The day's list file: the desk's (`desk_dir`), else the recorders' own (`own_dir`), else downloaded there.
pub fn list_file(f: &dyn Fetch, token: &str, source: &str, day: NaiveDate, desk_dir: &Path, own_dir: &Path) -> Res<PathBuf> {
    let name = list_name(source, day);
    let desk = desk_dir.join(&name);
    if settled(&desk) {
        return Ok(desk);
    }
    let own = own_dir.join(&name);
    if own.is_file() {
        return Ok(own);
    }
    let url = format!("{}/market/instruments?source={source}", IndstocksFeed::BASE_URL);
    let r = f.get(&url, &[("Authorization", token), ("User-Agent", BROWSER)], 90.0)?;
    if r.status != 200 || r.body.len() < 1000 {
        return Err(format!("instrument list {source}: HTTP {} ({} bytes)", r.status, r.body.len()));
    }
    std::fs::create_dir_all(own_dir).map_err(text)?;
    // older days' lists are not needed again
    for e in std::fs::read_dir(own_dir).map_err(text)?.flatten() {
        let n = e.file_name().to_string_lossy().into_owned();
        if n.starts_with(&format!("indstocks_{source}_")) && n != name {
            let _ = std::fs::remove_file(e.path());
        }
    }
    let tmp = own_dir.join(format!("{name}.{}.part", std::process::id()));
    std::fs::write(&tmp, &r.body).map_err(text)?;
    std::fs::rename(&tmp, &own).map_err(text)?;
    Ok(own)
}

/// Calls `each` with every row of a CSV file, a slice of the file at a time.
fn rows(p: &Path, each: &mut dyn FnMut(&DictRec<'_>)) -> Res<()> {
    let mut r = BufReader::with_capacity(64 * 1024, std::fs::File::open(p).map_err(text)?);
    let mut header = String::new();
    r.read_line(&mut header).map_err(text)?;
    let mut chunk = header.clone();
    let mut buf = vec![];
    loop {
        buf.clear();
        let n = r.read_until(b'\n', &mut buf).map_err(text)?;
        if n > 0 {
            chunk.push_str(&String::from_utf8_lossy(&buf));
        }
        if chunk.len() > 128 * 1024 || n == 0 {
            let mut recs = DictRecords::new(&chunk);
            while let Some(rec) = recs.next_rec() {
                each(&rec);
            }
            chunk.clear();
            chunk.push_str(&header);
        }
        if n == 0 {
            return Ok(());
        }
    }
}

/// The master's key of an instrument: its symbol up to the first '-', space or digit, or, where the symbol starts
/// with a digit (360ONE), up to the first '-' or space.
fn key_of(symbol: &str, key: &str) -> String {
    if !key.is_empty() {
        return key.to_string();
    }
    symbol.split(|c: char| c == '-' || c.is_whitespace()).next().unwrap_or("").to_string()
}

/// How far ahead contracts are kept (two monthly expiries).
const AHEAD_DAYS: i64 = 70;

/// Reads the F&O and equity lists.
pub fn read(fno: &Path, equity: &Path, today: NaiveDate) -> Res<Master> {
    let indices: Vec<(&'static str, &'static str, String)> = [&dcore::underlyings::NIFTY]
        .into_iter()
        .chain([&*dcore::underlyings::BANKNIFTY, &*dcore::underlyings::FINNIFTY, &*dcore::underlyings::MIDCPNIFTY, &*dcore::underlyings::NIFTYNXT50, &*dcore::underlyings::SENSEX])
        .map(|u| (u.fo_symbol, u.fo_prefix(), feeds::feeds::underlying_prefix(u.fo_symbol)))
        .collect();
    let mut intern = Interner::default();
    let mut opts: HashMap<String, (Vec<Contract>, BTreeMap<NaiveDate, f64>)> = HashMap::new();
    let mut idx: BTreeMap<String, BTreeSet<NaiveDate>> = BTreeMap::new();
    rows(fno, &mut |rec| {
        let Some(m) = parse_instrument_row(rec, "fno", &mut intern) else { return };
        let (Some(expiry), Some(strike)) = (m.expiry, m.strike) else { return };
        let kind = match m.option_type.as_deref() {
            Some("CE") => Kind::Upper,
            Some("PE") => Kind::Lower,
            _ => return,
        };
        if expiry < today || expiry > today + Duration::days(AHEAD_DAYS) {
            return;
        }
        let key = key_of(&m.symbol, &m.underlying);
        if let Some((sym, _, _)) = indices.iter().find(|(_, prefix, k)| *k == key && *prefix == m.prefix) {
            idx.entry(sym.to_string()).or_default().insert(expiry);
            return;
        }
        if m.prefix != "NFO" || indices.iter().any(|(_, _, k)| *k == key) {
            return;
        }
        let e = opts.entry(key).or_default();
        if let Some(lot) = m.lot_size {
            e.1.insert(expiry, lot);
        }
        e.0.push(Contract { code: format!("NFO_{}", m.id), expiry, strike, kind });
    })?;
    // the stocks themselves: the NSE row whose symbol fits the key best, and the BSE row with the same ISIN
    let mut best: HashMap<String, ((u8, usize), String, String, String)> = HashMap::new();
    let mut bse_isin: Vec<(String, String)> = vec![];
    rows(equity, &mut |rec| {
        let Some(m) = parse_instrument_row(rec, "equity", &mut intern) else { return };
        let isin = rec.get("ISIN").unwrap_or("").trim().to_string();
        if m.prefix == "BSE" {
            if !isin.is_empty() {
                bse_isin.push((isin, m.id.to_string()));
            }
            return;
        }
        let key = key_of(&m.symbol, &m.underlying);
        if !opts.contains_key(&key) {
            return;
        }
        let sym = m.symbol.strip_suffix("-EQ").unwrap_or(&m.symbol).to_string();
        let rank = (if sym == key { 0 } else { 1 }, m.symbol.len());
        if best.get(&key).is_none_or(|b| rank < b.0) {
            best.insert(key, (rank, sym, m.id.to_string(), isin));
        }
    })?;
    let mut out = Master { indices: idx.into_iter().map(|(k, v)| (k, v.into_iter().collect())).collect(), ..Default::default() };
    let mut by_isin: HashMap<String, String> = HashMap::new();
    for (key, (mut contracts, lots)) in opts {
        let Some((_, symbol, id, isin)) = best.remove(&key) else { continue };
        let near: Vec<NaiveDate> = contracts.iter().map(|c| c.expiry).collect::<BTreeSet<_>>().into_iter().take(2).collect();
        contracts.retain(|c| near.contains(&c.expiry));
        contracts.shrink_to_fit();
        contracts.sort_by(|a, b| a.expiry.cmp(&b.expiry).then(a.strike.total_cmp(&b.strike)).then((a.kind == Kind::Lower).cmp(&(b.kind == Kind::Lower))));
        let lot = near.first().and_then(|e| lots.get(e)).copied().unwrap_or(f64::NAN);
        if !isin.is_empty() {
            by_isin.insert(isin, symbol.clone());
        }
        out.stocks.insert(symbol.clone(), Stock { code: format!("NSE_{id}"), id, symbol, lot, contracts });
    }
    out.bse = bse_isin.into_iter().filter_map(|(isin, code)| by_isin.get(&isin).map(|s| (code, s.clone()))).collect();
    if out.stocks.is_empty() {
        return Err("the instrument lists hold no stock with running options".into());
    }
    Ok(out)
}

/// The day's master, fetched when neither copy is there.
pub fn load(f: &dyn Fetch, token: &str, day: NaiveDate, desk_dir: &Path, own_dir: &Path) -> Res<Master> {
    let fno = list_file(f, token, "fno", day, desk_dir, own_dir)?;
    let equity = list_file(f, token, "equity", day, desk_dir, own_dir)?;
    read(&fno, &equity, day)
}

/// One share listed on NSE.
#[derive(Clone, Debug, PartialEq)]
pub struct Equity {
    pub symbol: String,
    pub code: String,
    pub name: String,
}

/// Every NSE share in the normal segment (series EQ), funds left out, from the equity list.
pub fn equities(equity: &Path) -> Res<Vec<Equity>> {
    let mut intern = Interner::default();
    let mut out: BTreeMap<String, Equity> = BTreeMap::new();
    rows(equity, &mut |rec| {
        let series = rec.pick(&["SEM_SERIES", "SERIES"]).unwrap_or("").trim();
        if !(series.is_empty() || series == "EQ") || rec.get("ISIN").unwrap_or("").trim().starts_with("INF") {
            return;
        }
        let Some(m) = parse_instrument_row(rec, "equity", &mut intern) else { return };
        if m.prefix != "NSE" {
            return;
        }
        let plain = m.symbol.strip_suffix("-EQ");
        let symbol = plain.unwrap_or(&m.symbol).to_string();
        // without the series in the list or the symbol, "ABC-BE" and "ABC-SM" are the other segments
        let other = symbol.rsplit_once('-').is_some_and(|(_, x)| x.len() == 2 && x.bytes().all(|b| b.is_ascii_uppercase() || b.is_ascii_digit()));
        if symbol.is_empty() || (plain.is_none() && series.is_empty() && other) {
            return;
        }
        out.entry(symbol.clone()).or_insert_with(|| Equity { symbol, code: format!("NSE_{}", m.id), name: m.name.as_deref().unwrap_or("").to_string() });
    })?;
    if out.is_empty() {
        return Err("the instrument list holds no NSE share".into());
    }
    Ok(out.into_values().collect())
}
