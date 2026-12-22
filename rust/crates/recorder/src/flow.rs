//! Option flow, once a day per underlying: open interest and its change, put/call ratios, at-the-money IV, skew and
//! where the biggest call and put positions sit; and the open positions of FIIs, DIIs, clients and brokers' own books.
//!
//! Two sources, the better one winning:
//! * `nse`: the exchange's end-of-day F&O file (every contract of every expiry, out in the evening). It also fills
//!   past days (`--backfill`), so the IV rank has a year behind it from the first day.
//! * `broker`: INDstocks' option chains after the close, two expiries of one underlying a call. Used the same
//!   afternoon, and for good when NSE does not let this machine in.
//!
//! IV is worked out here from prices (Black-76 on the forward that put/call parity gives), the same way for both.

use std::collections::{BTreeMap, HashMap};
use std::io::{BufRead, BufReader};

use chrono::NaiveDate;
use dcore::clock::{date_iso, parse_date, session_bounds, tau_years, Dt};
use dcore::config::Settings;
use dcore::model::Kind;
use dcore::num::py_median;
use quant::pricing::{black_76_greeks, solve_iv};
use rusqlite::{params, Connection};
use serde_json::Value;

use crate::net::{page, unpack, zip_members, Fetch};
use crate::{fin, rnd, text, Res};

pub const NSE_FO_URL: &str = "https://nsearchives.nseindia.com/content/fo/BhavCopy_NSE_FO_0_0_0_{ymd}_F_0000.csv.zip";
/// BSE's own file in the same layout, for Sensex.
pub const BSE_FO_URL: &str = "https://www.bseindia.com/download/Bhavcopy/Derivative/BhavCopy_BSE_FO_0_0_0_{ymd}_F_0000.CSV";
pub const PARTICIPANT_URL: &str = "https://nsearchives.nseindia.com/content/nsccl/fao_participant_oi_{dmy}.csv";
/// IV and skew are read at the first expiry at least this far away: closer ones jump about.
pub const IV_MIN_DAYS: i64 = 5;
/// A year of sessions behind the IV rank, and the fewest that give one.
pub const RANK_DAYS: usize = 252;
pub const RANK_MIN: usize = 20;

/// One option's closing line.
#[derive(Clone, Debug, PartialEq)]
pub struct Line {
    pub expiry: NaiveDate,
    pub strike: f64,
    pub kind: Kind,
    pub price: f64,
    pub volume: f64,
    pub oi: f64,
    pub oi_chg: f64,
}

/// One underlying's closing chain.
#[derive(Clone, Debug, Default)]
pub struct Chain {
    pub spot: f64,
    pub lines: Vec<Line>,
    pub fut_oi: f64,
    pub fut_oi_chg: f64,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Flow {
    pub spot: f64,
    pub call_oi: f64,
    pub put_oi: f64,
    pub call_oi_chg: f64,
    pub put_oi_chg: f64,
    pub call_vol: f64,
    pub put_vol: f64,
    pub iv_expiry: Option<NaiveDate>,
    pub atm_iv: f64,
    pub put_iv25: f64,
    pub call_iv25: f64,
    pub call_wall: f64,
    pub put_wall: f64,
    pub fut_oi: f64,
    pub fut_oi_chg: f64,
}

fn ratio(a: f64, b: f64) -> f64 {
    if b > 0.0 {
        a / b
    } else {
        f64::NAN
    }
}

impl Flow {
    pub fn pcr_oi(&self) -> f64 {
        ratio(self.put_oi, self.call_oi)
    }
    pub fn pcr_vol(&self) -> f64 {
        ratio(self.put_vol, self.call_vol)
    }
    /// The 25-delta put's IV less the 25-delta call's, in points: above 0, falls are priced dearer than rises.
    pub fn skew(&self) -> f64 {
        (self.put_iv25 - self.call_iv25) * 100.0
    }
}

/// Works out the day's figures of one underlying as of the close of `day`.
pub fn measure(day: NaiveDate, c: &Chain, cfg: &Settings) -> Flow {
    let sum = |k: Kind, f: fn(&Line) -> f64| c.lines.iter().filter(|l| l.kind == k).map(f).filter(|x| x.is_finite()).sum::<f64>();
    let wall = |k: Kind| {
        let mut at: BTreeMap<i64, (f64, f64)> = BTreeMap::new();
        for l in c.lines.iter().filter(|l| l.kind == k && l.oi > 0.0) {
            let e = at.entry(dcore::model::strike_key(l.strike)).or_insert((l.strike, 0.0));
            e.1 += l.oi;
        }
        at.values().copied().max_by(|a, b| a.1.total_cmp(&b.1)).map(|x| x.0).unwrap_or(f64::NAN)
    };
    let mut out = Flow {
        spot: c.spot,
        call_oi: sum(Kind::Upper, |l| l.oi),
        put_oi: sum(Kind::Lower, |l| l.oi),
        call_oi_chg: sum(Kind::Upper, |l| l.oi_chg),
        put_oi_chg: sum(Kind::Lower, |l| l.oi_chg),
        call_vol: sum(Kind::Upper, |l| l.volume),
        put_vol: sum(Kind::Lower, |l| l.volume),
        iv_expiry: None,
        atm_iv: f64::NAN,
        put_iv25: f64::NAN,
        call_iv25: f64::NAN,
        call_wall: wall(Kind::Upper),
        put_wall: wall(Kind::Lower),
        fut_oi: c.fut_oi,
        fut_oi_chg: c.fut_oi_chg,
    };
    let mut expiries: Vec<NaiveDate> = c.lines.iter().map(|l| l.expiry).filter(|e| (*e - day).num_days() >= IV_MIN_DAYS).collect();
    expiries.sort();
    expiries.dedup();
    if !(c.spot > 0.0) {
        return out;
    }
    // the first such expiry whose at-the-money options have prices
    for e in expiries.into_iter().take(3) {
        if let Some((atm, put, call)) = smile(day, e, c, cfg) {
            out.iv_expiry = Some(e);
            (out.atm_iv, out.put_iv25, out.call_iv25) = (atm, put, call);
            break;
        }
    }
    out
}

/// (at-the-money IV, 25-delta put IV, 25-delta call IV) of one expiry.
fn smile(day: NaiveDate, expiry: NaiveDate, c: &Chain, cfg: &Settings) -> Option<(f64, f64, f64)> {
    let tau = tau_years(&session_bounds(day, cfg).1, expiry, cfg);
    let rate = cfg.carry_rate;
    // contracts nobody traded today carry a stale or computed price
    let live: Vec<&Line> = c.lines.iter().filter(|l| l.expiry == expiry && l.price > 0.0 && l.volume > 0.0).collect();
    let mut pairs: Vec<(f64, f64, f64)> = live
        .iter()
        .filter(|l| l.kind == Kind::Upper)
        .filter_map(|u| live.iter().find(|l| l.kind == Kind::Lower && l.strike == u.strike).map(|p| (u.strike, u.price, p.price)))
        .collect();
    pairs.sort_by(|a, b| (a.0 - c.spot).abs().total_cmp(&(b.0 - c.spot).abs()));
    pairs.truncate(3);
    let growth = (rate * tau).exp();
    let fwd = match pairs.len() {
        0 => c.spot * growth,
        _ => py_median(&pairs.iter().map(|(k, u, p)| k + growth * (u - p)).collect::<Vec<_>>()),
    };
    // a forward far from the price means the prices were not taken at the same moment
    let fwd = if (fwd / c.spot - 1.0).abs() < 0.03 { fwd } else { c.spot * growth };
    let iv = |l: &Line| solve_iv(l.price, fwd, l.strike, tau, rate, l.kind);
    let nearest = |k: Kind| live.iter().filter(|l| l.kind == k).min_by(|a, b| (a.strike - fwd).abs().total_cmp(&(b.strike - fwd).abs())).map(|l| (l.strike, iv(l)));
    // two strikes' width at most from the forward, or it is not "at the money"
    let near: Vec<f64> = [nearest(Kind::Upper), nearest(Kind::Lower)]
        .into_iter()
        .flatten()
        .filter(|(k, v)| v.is_finite() && (k / fwd - 1.0).abs() < 0.04)
        .map(|x| x.1)
        .collect();
    if near.is_empty() {
        return None;
    }
    let atm = near.iter().sum::<f64>() / near.len() as f64;
    let wing = |k: Kind| {
        live.iter()
            .filter(|l| l.kind == k && if k == Kind::Upper { l.strike > fwd } else { l.strike < fwd })
            .filter_map(|l| {
                let v = iv(l);
                let d = black_76_greeks(fwd, l.strike, tau, v, rate, k, cfg.year_days).delta.abs();
                (v.is_finite() && (d - 0.25).abs() <= 0.10).then_some(((d - 0.25).abs(), v))
            })
            .min_by(|a, b| a.0.total_cmp(&b.0))
            .map(|x| x.1)
            .unwrap_or(f64::NAN)
    };
    Some((atm, wing(Kind::Lower), wing(Kind::Upper)))
}

// ---- NSE's (and BSE's) end-of-day file -----------------------------------------------------------------------------

/// Reads an end-of-day F&O file (zip or plain CSV) line by line into chains by symbol.
pub fn read_bhavcopy(raw: &[u8], day: NaiveDate) -> Res<HashMap<String, Chain>> {
    let zip;
    let input: Box<dyn std::io::Read> = if raw.starts_with(b"PK") {
        zip = zip_members(raw)?;
        let (_, method, data) = zip.first().ok_or("the zip file is empty")?;
        unpack(*method, data)?
    } else {
        Box::new(raw)
    };
    let mut r = BufReader::with_capacity(64 * 1024, input);
    let mut line = String::new();
    r.read_line(&mut line).map_err(text)?;
    let head: Vec<String> = line.trim().trim_start_matches('\u{feff}').split(',').map(|h| h.trim().to_string()).collect();
    let col = |n: &str| head.iter().position(|h| h == n).ok_or_else(|| format!("no {n} column (another file layout?)"));
    let (date, kind, sym, exp, strike, opt) = (col("TradDt")?, col("FinInstrmTp")?, col("TckrSymb")?, col("XpryDt")?, col("StrkPric")?, col("OptnTp")?);
    let (close, settle, und, oi, chg, vol) = (col("ClsPric")?, col("SttlmPric")?, col("UndrlygPric")?, col("OpnIntrst")?, col("ChngInOpnIntrst")?, col("TtlTradgVol")?);
    let want = date_iso(day);
    let mut out: HashMap<String, Chain> = HashMap::new();
    loop {
        line.clear();
        if r.read_line(&mut line).map_err(text)? == 0 {
            break;
        }
        let f: Vec<&str> = line.trim_end().split(',').map(str::trim).collect();
        if f.len() < head.len() {
            continue;
        }
        if f[date] != want {
            return Err(format!("the file is for {}, not {want}", f[date]));
        }
        let x = |i: usize| f[i].parse::<f64>().unwrap_or(f64::NAN);
        let Some(expiry) = parse_date(f[exp]) else { continue };
        if !out.contains_key(f[sym]) {
            out.insert(f[sym].to_string(), Chain { spot: f64::NAN, ..Default::default() });
        }
        let c = out.get_mut(f[sym]).expect("just put in");
        if x(und) > 0.0 {
            c.spot = x(und);
        }
        match f[kind] {
            "STF" | "IDF" => {
                c.fut_oi += x(oi).max(0.0);
                c.fut_oi_chg += if x(chg).is_finite() { x(chg) } else { 0.0 };
            }
            "STO" | "IDO" => {
                let kind = match f[opt] {
                    "CE" => Kind::Upper,
                    "PE" => Kind::Lower,
                    _ => continue,
                };
                let price = if x(close) > 0.0 { x(close) } else { x(settle) };
                c.lines.push(Line { expiry, strike: x(strike), kind, price, volume: x(vol), oi: x(oi), oi_chg: x(chg) });
            }
            _ => {}
        }
    }
    out.retain(|_, c| !c.lines.is_empty());
    if out.is_empty() {
        return Err("no option in the file".into());
    }
    Ok(out)
}

pub fn fetch_nse(f: &dyn Fetch, day: NaiveDate) -> Res<HashMap<String, Chain>> {
    let url = NSE_FO_URL.replace("{ymd}", &day.format("%Y%m%d").to_string());
    read_bhavcopy(&page(f, &url, Some("https://www.nseindia.com/"), 60.0)?, day)
}

/// Sensex from BSE's file (the other BSE underlyings are not traded by the desk).
pub fn fetch_bse_sensex(f: &dyn Fetch, day: NaiveDate) -> Res<Chain> {
    let url = BSE_FO_URL.replace("{ymd}", &day.format("%Y%m%d").to_string());
    let mut all = read_bhavcopy(&page(f, &url, Some("https://www.bseindia.com/"), 60.0)?, day)?;
    ["SENSEX", "BSX"].iter().find_map(|k| all.remove(*k)).ok_or_else(|| "no Sensex options in BSE's file".into())
}

// ---- the broker's chain --------------------------------------------------------------------------------------------

/// Adds one expiry of an INDstocks option chain answer.
pub fn add_broker_chain(c: &mut Chain, body: &[u8], expiry: NaiveDate) -> Res<usize> {
    let v: Value = serde_json::from_slice(body).map_err(|_| "the option chain answer is not JSON")?;
    let d = v.get("data").unwrap_or(&v);
    let num = |o: &Value, k: &str| match o.get(k) {
        Some(Value::Number(n)) => n.as_f64().unwrap_or(f64::NAN),
        Some(Value::String(s)) => s.trim().parse().unwrap_or(f64::NAN),
        _ => f64::NAN,
    };
    let spot = num(d, "underlying_ltp");
    if spot > 0.0 {
        c.spot = spot;
    }
    let strikes = d.get("strikes").and_then(Value::as_object).ok_or("the option chain answer has no strikes")?;
    let mut n = 0;
    for (k, legs) in strikes {
        let Ok(strike) = k.trim().parse::<f64>() else { continue };
        for (side, kind) in [("ce", Kind::Upper), ("pe", Kind::Lower)] {
            let Some(l) = legs.get(side).filter(|l| l.is_object()) else { continue };
            let (bid, ask, last) = (num(l, "top_bid_price"), num(l, "top_ask_price"), num(l, "last_price"));
            let mid = (bid + ask) / 2.0;
            let price = if bid > 0.0 && ask >= bid && (ask - bid) / mid < 0.25 { mid } else { last };
            let (oi, before) = (num(l, "oi"), num(l, "previous_oi"));
            // fields that are zero are left out of the answer
            let zero = |x: f64| if x.is_finite() { x } else { 0.0 };
            c.lines.push(Line { expiry, strike, kind, price, volume: zero(num(l, "volume")), oi: zero(oi), oi_chg: if before.is_finite() { zero(oi) - before } else { f64::NAN } });
            n += 1;
        }
    }
    Ok(n)
}

// ---- storage -------------------------------------------------------------------------------------------------------

/// Saves one underlying's day. The broker's figures never replace the exchange's.
pub fn save(db: &Connection, day: NaiveDate, symbol: &str, source: &str, x: &Flow, at: &Dt) -> Res<()> {
    let guard = if source == "nse" { "" } else { " WHERE flow_days.source != 'nse'" };
    let sql = format!(
        "INSERT INTO flow_days (day, symbol, source, spot, call_oi, put_oi, call_oi_chg, put_oi_chg, call_vol, put_vol, pcr_oi, \
         pcr_vol, iv_expiry, atm_iv, put_iv25, call_iv25, skew, call_wall, put_wall, fut_oi, fut_oi_chg, made_at) \
         VALUES (?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?) \
         ON CONFLICT (day, symbol) DO UPDATE SET source = excluded.source, spot = excluded.spot, call_oi = excluded.call_oi, \
         put_oi = excluded.put_oi, call_oi_chg = excluded.call_oi_chg, put_oi_chg = excluded.put_oi_chg, call_vol = excluded.call_vol, \
         put_vol = excluded.put_vol, pcr_oi = excluded.pcr_oi, pcr_vol = excluded.pcr_vol, iv_expiry = excluded.iv_expiry, \
         atm_iv = excluded.atm_iv, put_iv25 = excluded.put_iv25, call_iv25 = excluded.call_iv25, skew = excluded.skew, \
         call_wall = excluded.call_wall, put_wall = excluded.put_wall, fut_oi = excluded.fut_oi, fut_oi_chg = excluded.fut_oi_chg, \
         made_at = excluded.made_at{guard}"
    );
    let r = |v: f64, d: i32| fin(rnd(v, d));
    db.prepare_cached(&sql)
        .and_then(|mut st| {
            st.execute(params![
                date_iso(day),
                symbol,
                source,
                fin(x.spot),
                x.call_oi,
                x.put_oi,
                x.call_oi_chg,
                x.put_oi_chg,
                x.call_vol,
                x.put_vol,
                r(x.pcr_oi(), 4),
                r(x.pcr_vol(), 4),
                x.iv_expiry.map(date_iso),
                r(x.atm_iv, 5),
                r(x.put_iv25, 5),
                r(x.call_iv25, 5),
                r(x.skew(), 3),
                fin(x.call_wall),
                fin(x.put_wall),
                fin(x.fut_oi),
                fin(x.fut_oi_chg),
                dcore::clock::dt_iso_seconds(at)
            ])
        })
        .map_err(text)?;
    Ok(())
}

/// Where today's IV stands in the past year's, 0 to 100: (rank between the low and the high, share of days below,
/// days behind it). None with fewer than [`RANK_MIN`] days. `ivs`: oldest first, today last.
pub fn iv_rank(ivs: &[f64]) -> Option<(f64, f64, usize)> {
    let v: Vec<f64> = ivs.iter().copied().filter(|x| x.is_finite()).collect();
    let w = &v[v.len().saturating_sub(RANK_DAYS)..];
    if w.len() < RANK_MIN {
        return None;
    }
    let now = w[w.len() - 1];
    let (lo, hi) = w.iter().fold((f64::INFINITY, f64::NEG_INFINITY), |(a, b), x| (a.min(*x), b.max(*x)));
    let rank = if hi > lo { (now - lo) / (hi - lo) * 100.0 } else { 50.0 };
    let below = w.iter().filter(|x| **x < now).count() as f64 / (w.len() - 1) as f64 * 100.0;
    Some((rnd(rank, 1), rnd(below, 1), w.len()))
}

// ---- who holds what ------------------------------------------------------------------------------------------------

/// The twelve figures of a participant in the order of the `participant_oi` columns.
pub type Positions = [f64; 12];
const PART_HEAD: [&str; 12] = [
    "Future Index Long", "Future Index Short", "Future Stock Long", "Future Stock Short", "Option Index Call Long", "Option Index Put Long",
    "Option Index Call Short", "Option Index Put Short", "Option Stock Call Long", "Option Stock Put Long", "Option Stock Call Short",
    "Option Stock Put Short",
];

/// NSE's participant-wise file: (the day its title names, who -> positions).
pub fn read_participants(csv: &str) -> Res<(NaiveDate, Vec<(String, Positions)>)> {
    let mut lines = csv.lines();
    let title = lines.next().unwrap_or("");
    let day = title
        .split("as on ")
        .nth(1)
        .map(|t| t.trim_matches(|c: char| c == ',' || c == '"' || c.is_whitespace()))
        .and_then(|t| NaiveDate::parse_from_str(t, "%b %d, %Y").ok())
        .ok_or_else(|| format!("no date in the file's title: {}", crate::net::short(title)))?;
    let head: Vec<String> = lines.next().unwrap_or("").split(',').map(|h| h.trim().to_string()).collect();
    let cols: Vec<usize> = PART_HEAD
        .iter()
        .map(|n| head.iter().position(|h| h == n).ok_or_else(|| format!("no {n} column")))
        .collect::<Res<_>>()?;
    let mut out = vec![];
    for l in lines {
        let f: Vec<&str> = l.split(',').map(str::trim).collect();
        let who = f[0].to_uppercase();
        if !["CLIENT", "DII", "FII", "PRO"].contains(&who.as_str()) || f.len() < head.len() {
            continue;
        }
        let mut p = [f64::NAN; 12];
        for (slot, c) in p.iter_mut().zip(&cols) {
            *slot = f[*c].parse().map_err(|_| format!("{who}: {:?} is not a number", f[*c]))?;
        }
        out.push((who, p));
    }
    if out.len() != 4 {
        return Err(format!("{} of the 4 participants in the file", out.len()));
    }
    Ok((day, out))
}

pub fn fetch_participants(f: &dyn Fetch, day: NaiveDate, db: &Connection) -> Res<usize> {
    let url = PARTICIPANT_URL.replace("{dmy}", &day.format("%d%m%Y").to_string());
    let raw = page(f, &url, Some("https://www.nseindia.com/"), 30.0)?;
    let (in_file, rows) = read_participants(&String::from_utf8_lossy(&raw))?;
    if in_file != day {
        return Err(format!("the file is for {in_file}, not {day}"));
    }
    for (who, p) in &rows {
        db.execute(
            "INSERT OR REPLACE INTO participant_oi VALUES (?,?,?,?,?,?,?,?,?,?,?,?,?,?)",
            params![date_iso(day), who, p[0], p[1], p[2], p[3], p[4], p[5], p[6], p[7], p[8], p[9], p[10], p[11]],
        )
        .map_err(text)?;
    }
    Ok(rows.len())
}
