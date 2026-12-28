//! The same trade taken again while the first one is still open (Anand, 28 Dec 2026). The algo keeps taking every trade it
//! picks, so that paper trading shows its mistakes: nothing here is asked before a trade is opened, sized or closed. It
//! only reads the saved trades, so that the pages can put repeats in one row and add up the result with and without them.

use std::collections::HashMap;

use serde_json::{json, Value};

use crate::algo_auto::Row;
use crate::algo_live::{rf0, ri, rs, LiveSims};

/// What a trade is a repeat of.
#[derive(Clone, Debug, PartialEq)]
pub struct Repeat {
    /// the trade in words that two repeats share: strategy, bought and sold options, expiry, held overnight or not
    pub same: String,
    /// the id of the first of them (its own when it is the first)
    pub first: i64,
    /// 1 for the first, 2 for the next one opened while the first was open, and so on
    pub nth: i64,
}

/// The same strategy with the same options bought and sold on the same expiry, whatever its strikes and lots. A trade
/// that is out the same day is not the same as one that is held.
fn same(r: &Row) -> String {
    let legs = LiveSims::parse_legs(r).unwrap_or_default();
    let q = |g: &serde_json::Map<String, Value>| g.get("q").and_then(Value::as_f64).unwrap_or(0.0);
    let one = legs.iter().map(|g| q(g).abs()).filter(|x| *x > 0.0).fold(f64::INFINITY, f64::min);
    let mut shape: Vec<String> = legs.iter().map(|g| format!("{:+.0}{}", q(g) / one, g.get("k").and_then(Value::as_str).unwrap_or(""))).collect();
    shape.sort();
    format!("{} {} {} {}", rs(r, "name"), shape.join(","), rs(r, "expiry"), if rs(r, "style") == "intraday" { "day" } else { "held" })
}

/// Every trade by its id. A repeat was opened in the same book while the first of its kind was still open, so the first
/// ones alone are what the book would hold had it taken one at a time. The same trade in another book is not a repeat.
pub fn mark<'a>(rows: impl Iterator<Item = &'a Row>) -> HashMap<i64, Repeat> {
    let mut rows: Vec<&Row> = rows.collect();
    rows.sort_by_key(|r| (ri(r, "entry_ts"), ri(r, "id")));
    let mut now: HashMap<(String, String), (i64, Option<i64>, i64)> = HashMap::new();
    let mut out = HashMap::new();
    for r in rows {
        let (Some(id), Some(entry)) = (ri(r, "id"), ri(r, "entry_ts")) else { continue };
        let words = same(r);
        let key = (rs(r, "sim").to_string(), words.clone());
        let at = match now.get_mut(&key).filter(|f| f.1.is_none_or(|out| out > entry)) {
            Some(f) => {
                f.2 += 1;
                (f.0, f.2)
            }
            None => {
                now.insert(key, (id, ri(r, "exit_ts").filter(|t| *t != 0 && rs(r, "status") == "closed"), 1));
                (id, 1)
            }
        };
        out.insert(id, Repeat { same: words, first: at.0, nth: at.1 });
    }
    out
}

/// Puts what [`mark`] found on a trade as a page gets it.
pub fn put(v: &mut Value, r: Option<&Repeat>) {
    if let Some(r) = r {
        v["same"] = json!(r.same);
        v["first"] = json!(r.first);
        v["nth"] = json!(r.nth);
    }
}

/// A book's result split in two: the first ones and the repeats. None for a book with no repeat.
pub fn split(rows: &[&Row], marks: &HashMap<i64, Repeat>) -> Option<Value> {
    let nth = |r: &Row| ri(r, "id").and_then(|id| marks.get(&id)).map_or(1, |m| m.nth);
    let sum = |again: bool| {
        let mine: Vec<&&Row> = rows.iter().filter(|r| (nth(r) > 1) == again).collect();
        let (closed, open): (Vec<&&Row>, Vec<&&Row>) = mine.iter().partition(|r| rs(r, "status") == "closed");
        json!({"trades": mine.len(), "closed": closed.len(), "won": closed.iter().filter(|r| rf0(r, "net") > 0.0).count(),
               "lots": closed.iter().filter_map(|r| ri(r, "lots")).sum::<i64>(), "net": closed.iter().map(|r| rf0(r, "net")).sum::<f64>().round() as i64,
               "open": open.len(), "open_pnl": open.iter().map(|r| rf0(r, "mark")).sum::<f64>().round() as i64})
    };
    let again = sum(true);
    (again["trades"] != json!(0)).then(|| json!({"first": sum(false), "again": again}))
}
