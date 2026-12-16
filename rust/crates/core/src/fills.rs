//! Fill tracking: for every leg of every order a book fills, the price it expected against the price it filled at,
//! with the market's bid and ask at that moment.
//!
//! The paper books fill at the live mid plus the backtests' model slippage (`charges::DEFAULT_SLIPPAGE`), so on their
//! own they only repeat the model. What makes the record useful is the touch: the bid and ask the chain showed when
//! the order filled. A market order buys at the ask and sells at the bid, so `touch - mid` is the slippage a real
//! order would have paid at that moment, and `shortfall` says how much better the book booked than that. Real broker
//! fills (source "real") use the same table: `filled` is then the broker's average price.
//!
//! The Python strategy reviewer (`optionselling/reviewer.py`, `tools/review_result.py --fills <desk.db>`) reads this
//! table to replace the fixed model slippage with measured slippage.
//!
//! Recording never stops trading: a failed write is logged and dropped.

use rusqlite::{params, Connection};
use serde_json::{json, Map, Value};

pub const SCHEMA: &str = "
CREATE TABLE IF NOT EXISTS fills (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    ts INTEGER NOT NULL,
    underlying TEXT,
    book TEXT NOT NULL,
    source TEXT NOT NULL,
    trade TEXT,
    phase TEXT NOT NULL,
    reason TEXT,
    kind TEXT,
    strike REAL,
    expiry TEXT,
    side INTEGER NOT NULL,
    qty INTEGER NOT NULL,
    expected REAL,
    mid REAL,
    bid REAL,
    ask REAL,
    filled REAL NOT NULL,
    model_slip REAL,
    stop INTEGER NOT NULL DEFAULT 0
);
CREATE INDEX IF NOT EXISTS fills_book ON fills (book, ts);
";

/// Paper fill on a live chain (the algo books, SimLab in live mode).
pub const PAPER: &str = "paper";
/// SimLab on the practice (synthetic) market: no real market behind the price.
pub const PRACTICE: &str = "practice";
/// A broker's fill.
pub const REAL: &str = "real";

/// One leg of one order.
#[derive(Clone, Debug, PartialEq)]
pub struct Fill {
    /// epoch seconds
    pub ts: i64,
    /// "nifty" / "banknifty"
    pub underlying: String,
    /// which book filled it: an algo profile ("p2", "p5v"), "simlab"
    pub book: String,
    /// `PAPER`, `PRACTICE` or `REAL`
    pub source: String,
    /// the book's trade id
    pub trade: String,
    /// "entry", "exit" or "undo" (a SimLab exit taken back)
    pub phase: String,
    /// why: the piece on entry ("btst2", "multiday"), the exit reason on exit ("stop", "target", "time")
    pub reason: String,
    /// "CE" / "PE"
    pub kind: String,
    pub strike: f64,
    /// ISO day
    pub expiry: String,
    /// +1 bought, -1 sold
    pub side: i64,
    /// options in the order (lots x lot size)
    pub qty: i64,
    /// the price the decision used (the mid it was scored or triggered at); NaN when unknown
    pub expected: f64,
    /// the chain's mid when it filled; NaN when unknown
    pub mid: f64,
    /// the chain's bid and ask when it filled; NaN when the feed gave none
    pub bid: f64,
    pub ask: f64,
    /// the price booked
    pub filled: f64,
    /// the slippage the book's model charged, per option (points); NaN when unknown
    pub model_slip: f64,
    /// filled as a stop (stop slippage)
    pub stop: bool,
}

fn nan_none(x: f64) -> Option<f64> {
    if x.is_finite() {
        Some(x)
    } else {
        None
    }
}

impl Fill {
    /// What a market order would have got: the ask for a buy, the bid for a sale (NaN without a quote).
    pub fn touch(&self) -> f64 {
        let t = if self.side > 0 { self.ask } else { self.bid };
        if t.is_finite() && t > 0.0 {
            t
        } else {
            f64::NAN
        }
    }

    /// Slippage against the expected price, per option, positive when it cost the book.
    pub fn slip(&self) -> f64 {
        (self.filled - self.expected) * self.side as f64
    }

    /// Half the spread on the order's side: what a market order pays over the mid, per option.
    pub fn touch_slip(&self) -> f64 {
        (self.touch() - self.mid) * self.side as f64
    }

    /// How much worse the touch was than the price booked, per option: positive means the book was optimistic.
    pub fn shortfall(&self) -> f64 {
        (self.touch() - self.filled) * self.side as f64
    }

    pub fn to_json(&self) -> Value {
        let n = |x: f64| nan_none(x).map(Value::from).unwrap_or(Value::Null);
        json!({
            "ts": self.ts, "underlying": self.underlying, "book": self.book, "source": self.source, "trade": self.trade,
            "phase": self.phase, "reason": self.reason, "kind": self.kind, "strike": n(self.strike), "expiry": self.expiry,
            "side": self.side, "qty": self.qty, "expected": n(self.expected), "mid": n(self.mid), "bid": n(self.bid),
            "ask": n(self.ask), "filled": n(self.filled), "model_slip": n(self.model_slip), "stop": self.stop,
            "slip": n(self.slip()), "touch_slip": n(self.touch_slip()), "shortfall": n(self.shortfall()),
        })
    }
}

pub fn ensure_schema(conn: &Connection) -> rusqlite::Result<()> {
    conn.execute_batch(SCHEMA)
}

/// Write the fills (one transaction). Creates the table when it is missing.
pub fn record(conn: &Connection, fills: &[Fill]) -> rusqlite::Result<usize> {
    if fills.is_empty() {
        return Ok(0);
    }
    ensure_schema(conn)?;
    let mut st = conn.prepare_cached(
        "INSERT INTO fills (ts, underlying, book, source, trade, phase, reason, kind, strike, expiry, side, qty, expected, mid, \
         bid, ask, filled, model_slip, stop) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15, ?16, ?17, ?18, ?19)",
    )?;
    let mut n = 0;
    for f in fills {
        n += st.execute(params![
            f.ts,
            f.underlying,
            f.book,
            f.source,
            f.trade,
            f.phase,
            f.reason,
            f.kind,
            nan_none(f.strike),
            f.expiry,
            f.side,
            f.qty,
            nan_none(f.expected),
            nan_none(f.mid),
            nan_none(f.bid),
            nan_none(f.ask),
            f.filled,
            nan_none(f.model_slip),
            f.stop as i64,
        ])?;
    }
    Ok(n)
}

/// `record`, logging instead of failing: a fill record must never stop a book.
pub fn record_or_log(conn: &Connection, fills: &[Fill]) {
    if let Err(e) = record(conn, fills) {
        log::warn!("fill tracking: could not record {} fill(s): {e}", fills.len());
    }
}

/// The fills of a book (all books with None), oldest first, from `since` (epoch seconds) on.
pub fn load(conn: &Connection, book: Option<&str>, since: Option<i64>) -> rusqlite::Result<Vec<Fill>> {
    ensure_schema(conn)?;
    let mut st = conn.prepare(
        "SELECT ts, underlying, book, source, trade, phase, reason, kind, strike, expiry, side, qty, expected, mid, bid, ask, \
         filled, model_slip, stop FROM fills WHERE (?1 IS NULL OR book = ?1) AND ts >= ?2 ORDER BY ts, id",
    )?;
    let f = |x: Option<f64>| x.unwrap_or(f64::NAN);
    let rows = st.query_map(params![book, since.unwrap_or(i64::MIN)], |r| {
        Ok(Fill {
            ts: r.get(0)?,
            underlying: r.get::<_, Option<String>>(1)?.unwrap_or_default(),
            book: r.get(2)?,
            source: r.get(3)?,
            trade: r.get::<_, Option<String>>(4)?.unwrap_or_default(),
            phase: r.get(5)?,
            reason: r.get::<_, Option<String>>(6)?.unwrap_or_default(),
            kind: r.get::<_, Option<String>>(7)?.unwrap_or_default(),
            strike: f(r.get(8)?),
            expiry: r.get::<_, Option<String>>(9)?.unwrap_or_default(),
            side: r.get(10)?,
            qty: r.get(11)?,
            expected: f(r.get(12)?),
            mid: f(r.get(13)?),
            bid: f(r.get(14)?),
            ask: f(r.get(15)?),
            filled: r.get(16)?,
            model_slip: f(r.get(17)?),
            stop: r.get::<_, i64>(18)? != 0,
        })
    })?;
    rows.collect()
}

/// Premium bands the summary splits by (a far, cheap option has a wider spread for its price).
pub const BANDS: [(f64, &str); 4] = [(10.0, "under 10"), (50.0, "10-50"), (200.0, "50-200"), (f64::INFINITY, "200 and up")];

fn band(price: f64) -> &'static str {
    BANDS.iter().find(|(hi, _)| price < *hi).map(|(_, n)| *n).unwrap_or("200 and up")
}

#[derive(Default)]
struct Acc {
    n: usize,
    with_touch: usize,
    slip: f64,
    model: f64,
    touch: f64,
    short: f64,
    rs_short: f64,
}

impl Acc {
    fn add(&mut self, f: &Fill) {
        self.n += 1;
        if f.slip().is_finite() {
            self.slip += f.slip();
        }
        if f.model_slip.is_finite() {
            self.model += f.model_slip;
        }
        if f.touch_slip().is_finite() && f.shortfall().is_finite() {
            self.with_touch += 1;
            self.touch += f.touch_slip();
            self.short += f.shortfall();
            self.rs_short += f.shortfall() * f.qty as f64;
        }
    }

    fn json(&self) -> Value {
        let per = |s: f64, n: usize| if n > 0 { Value::from(s / n as f64) } else { Value::Null };
        json!({"n": self.n, "with_quote": self.with_touch, "slip": per(self.slip, self.n), "model_slip": per(self.model, self.n),
               "touch_slip": per(self.touch, self.with_touch), "shortfall": per(self.short, self.with_touch),
               "shortfall_rs": self.rs_short})
    }
}

/// Averages per option (points) over the fills that were not undone, by source, phase, side and premium band:
/// `slip` against the expected price, `model_slip` the book charged, `touch_slip` a market order would have paid
/// over the mid, `shortfall` (touch against the price booked, positive when the book was optimistic) and its total
/// in rupees.
pub fn summary(fills: &[Fill]) -> Value {
    let mut groups: std::collections::BTreeMap<String, Acc> = std::collections::BTreeMap::new();
    // an "undo" (a SimLab exit taken back) cancels the latest exit of the same leg
    let mut cancelled = vec![false; fills.len()];
    let mut exits: std::collections::HashMap<(&str, &str, &str), Vec<usize>> = std::collections::HashMap::new();
    for (i, f) in fills.iter().enumerate() {
        let key = (f.book.as_str(), f.source.as_str(), f.trade.as_str());
        if f.phase == "exit" {
            exits.entry(key).or_default().push(i);
        } else if f.phase == "undo" {
            cancelled[i] = true;
            if let Some(j) = exits.get_mut(&key).and_then(|v| v.pop()) {
                cancelled[j] = true;
            }
        }
    }
    let mut all = Acc::default();
    for f in fills.iter().zip(&cancelled).filter(|(_, c)| !**c).map(|(f, _)| f) {
        all.add(f);
        let price = if f.mid.is_finite() { f.mid } else { f.filled };
        let key = format!("{} | {} | {} | {}", f.source, f.phase, if f.side > 0 { "buy" } else { "sell" }, band(price));
        groups.entry(key).or_default().add(f);
    }
    let mut by = Map::new();
    for (k, a) in groups {
        by.insert(k, a.json());
    }
    json!({"all": all.json(), "by": by})
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fill(side: i64, expected: f64, bid: f64, ask: f64, filled: f64) -> Fill {
        Fill {
            ts: 1_765_000_000,
            underlying: "nifty".into(),
            book: "p2".into(),
            source: PAPER.into(),
            trade: "7".into(),
            phase: "entry".into(),
            reason: "btst2".into(),
            kind: "PE".into(),
            strike: 24550.0,
            expiry: "2026-12-16".into(),
            side,
            qty: 75,
            expected,
            mid: (bid + ask) / 2.0,
            bid,
            ask,
            filled,
            model_slip: (filled - expected) * side as f64,
            stop: false,
        }
    }

    #[test]
    fn slippage_signs() {
        // a sale at 99.7 when the decision used 100 and the bid was 99.5
        let s = fill(-1, 100.0, 99.5, 100.5, 99.7);
        assert!((s.slip() - 0.3).abs() < 1e-9);
        assert!((s.touch() - 99.5).abs() < 1e-9);
        assert!((s.touch_slip() - 0.5).abs() < 1e-9);
        assert!((s.shortfall() - 0.2).abs() < 1e-9);
        // a buy at 100.3 with the ask at 100.5
        let b = fill(1, 100.0, 99.5, 100.5, 100.3);
        assert!((b.slip() - 0.3).abs() < 1e-9);
        assert!((b.touch_slip() - 0.5).abs() < 1e-9);
        assert!((b.shortfall() - 0.2).abs() < 1e-9);
        // no quote: touch figures are unknown, not zero
        let n = fill(1, 100.0, f64::NAN, f64::NAN, 100.3);
        assert!(n.touch().is_nan() && n.shortfall().is_nan());
        assert!(n.to_json()["shortfall"].is_null());
    }

    #[test]
    fn record_load_and_summary() {
        let conn = Connection::open_in_memory().unwrap();
        let mut a = fill(-1, 100.0, 99.5, 100.5, 99.7);
        let mut b = fill(1, 8.0, 7.5, 8.5, 8.25);
        b.phase = "exit".into();
        b.reason = "time".into();
        let mut c = fill(1, 8.0, f64::NAN, f64::NAN, 8.25);
        c.book = "simlab".into();
        c.source = PRACTICE.into();
        a.ts += 1;
        assert_eq!(record(&conn, &[a.clone(), b.clone(), c.clone()]).unwrap(), 3);
        assert_eq!(record(&conn, &[]).unwrap(), 0);
        let all = load(&conn, None, None).unwrap();
        assert_eq!(all.len(), 3);
        let p2 = load(&conn, Some("p2"), None).unwrap();
        assert_eq!(p2.len(), 2);
        assert_eq!(p2[1], a); // ordered by time
        assert!(load(&conn, Some("simlab"), None).unwrap()[0].bid.is_nan());
        assert_eq!(load(&conn, None, Some(a.ts)).unwrap().len(), 1);

        let s = summary(&all);
        assert_eq!(s["all"]["n"], 3);
        assert_eq!(s["all"]["with_quote"], 2);
        assert!((s["all"]["shortfall"].as_f64().unwrap() - (0.2 + 0.25) / 2.0).abs() < 1e-9);
        assert!((s["all"]["shortfall_rs"].as_f64().unwrap() - (0.2 + 0.25) * 75.0).abs() < 1e-9);
        assert_eq!(s["by"]["paper | entry | sell | 50-200"]["n"], 1);
        assert_eq!(s["by"]["paper | exit | buy | under 10"]["n"], 1);
        assert!(s["by"]["practice | entry | buy | under 10"]["touch_slip"].is_null());
    }

    #[test]
    fn undone_exits_stay_out_of_the_summary() {
        let e = fill(1, 8.0, 7.5, 8.5, 8.25);
        let mut x = fill(-1, 9.0, 8.5, 9.5, 9.0);
        x.phase = "exit".into();
        let mut u = x.clone();
        u.phase = "undo".into();
        // entry, exit, undo, exit again: the entry and the second exit count
        let s = summary(&[e, x.clone(), u, x]);
        assert_eq!(s["all"]["n"], 2);
    }

    #[test]
    fn record_or_log_never_panics() {
        let conn = Connection::open_in_memory().unwrap();
        conn.execute_batch("CREATE TABLE fills (x INTEGER)").unwrap(); // a broken table
        record_or_log(&conn, &[fill(1, 1.0, 0.9, 1.1, 1.05)]);
    }
}
