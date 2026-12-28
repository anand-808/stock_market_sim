//! The trade journal: every closed trade of the last days, from the simulator (with what the order gateway
//! advised and why you took it) and from the algo's profile books (with the model's own reason), and what it
//! adds up to: by day, by whether the gateway's advice was followed, and by strategy or signal.

use std::collections::BTreeMap;

use chrono::{Duration, NaiveDate};
use dcore::clock::{date_iso, market_zone};
use dcore::num::py_round;
use dcore::Kind;
use serde_json::{json, Map, Value};
use server::DeskError;

use crate::background::AlgoAdapter;
use crate::state::DeskState;

/// "followed" (took it when the gateway said take it), "against" (took it when it said avoid it), "none" (no
/// verdict: an older trade, a GTT entry or the evaluator had no history), "algo" (a profile book's own trade).
pub fn advice_group(advice: Option<&Value>) -> &'static str {
    match advice.and_then(|a| a.get("take")).and_then(Value::as_bool) {
        Some(true) => "followed",
        Some(false) => "against",
        None => "none",
    }
}

const GROUP_LABELS: [(&str, &str); 4] = [
    ("followed", "Took it when the gateway said take it"),
    ("against", "Took it when the gateway said avoid it"),
    ("none", "No gateway verdict"),
    ("algo", "Algo books (the models' own trades)"),
];

const STOCK_GROUPS: [(&str, &str); 3] =
    [("own", "Your own trades"), ("pick", "Trades from the daily picks"), ("algo", "Stock algo books (its own trades)")];

#[derive(Default)]
struct Tally {
    trades: i64,
    won: i64,
    net: f64,
    best: f64,
    worst: f64,
}

impl Tally {
    fn add(&mut self, net: f64) {
        if self.trades == 0 {
            self.best = net;
            self.worst = net;
        }
        self.trades += 1;
        if net > 0.0 {
            self.won += 1;
        }
        self.net += net;
        self.best = self.best.max(net);
        self.worst = self.worst.min(net);
    }

    fn view(&self) -> Map<String, Value> {
        let mut m = Map::new();
        m.insert("trades".into(), json!(self.trades));
        m.insert("won".into(), json!(self.won));
        m.insert("win_rate".into(), if self.trades > 0 { json!(py_round(self.won as f64 / self.trades as f64, 4)) } else { Value::Null });
        m.insert("net".into(), json!(py_round(self.net, 0)));
        m.insert("avg".into(), if self.trades > 0 { json!(py_round(self.net / self.trades as f64, 0)) } else { Value::Null });
        m.insert("best".into(), json!(py_round(self.best, 0)));
        m.insert("worst".into(), json!(py_round(self.worst, 0)));
        m
    }
}

fn kind_text(k: Kind) -> &'static str {
    if k == Kind::Upper {
        "CE"
    } else {
        "PE"
    }
}

impl DeskState {
    /// GET /data/journal?days=30, and with book=stocks the Stocks side's: its simulator and the stock algo's books.
    pub fn journal_impl(&self, days: i64, stocks: bool) -> Result<Value, DeskError> {
        if !(1..=366).contains(&days) {
            return Err(DeskError::bad("days must be 1 to 366"));
        }
        let zone = market_zone(&self.cfg);
        let today = self.now().with_timezone(&zone).date_naive();
        let since = today - Duration::days(days - 1);
        let (entries, note) = if stocks { self.stock_entries(since, today) } else { self.fno_entries(since, today) };
        Ok(summed(days, since, today, entries, note, if stocks { &STOCK_GROUPS } else { &GROUP_LABELS }))
    }

    /// The closed stock trades: the Stocks simulator's, and the stock algo's from the server it runs on.
    fn stock_entries(&self, since: NaiveDate, today: NaiveDate) -> (Vec<Value>, Value) {
        let zone = market_zone(&self.cfg);
        let on = |closed: &str| NaiveDate::parse_from_str(closed.get(..10).unwrap_or(""), "%Y-%m-%d").ok().filter(|d| (since..=today).contains(d));
        let mut out = vec![];
        for mut t in self.inner.lock().simlab.closed_stock_trades() {
            let Some(day) = t["closed"].as_str().and_then(on) else { continue };
            let text = |k: &str| t["advice"].get(k).cloned().unwrap_or(json!(""));
            let (why, note, title) = (text("why"), text("note"), t["title"].clone());
            // a pick's title says which list it came from: that is its signal, the rest is the stock
            let signal = title.as_str().and_then(|x| x.split_once(" · ")).map(|x| json!(x.0)).unwrap_or(json!("Your own trades"));
            let more = json!({"source": "simulator", "book": "Stocks simulator", "signal": signal, "day": date_iso(day), "net": py_round(t["net"].as_f64().unwrap_or(0.0), 0),
                "why": why, "note": note, "group": if signal == "Your own trades" { "own" } else { "pick" }, "editable": true});
            for (k, v) in more.as_object().into_iter().flatten() {
                t[k] = v.clone();
            }
            out.push(t);
        }
        let v = self.recorder_impl("stock_algo", &Default::default()).unwrap_or_else(|e| json!({"error": e.to_string()}));
        let at = |s: Option<i64>| s.and_then(|s| chrono::DateTime::from_timestamp(s, 0)).map(|t| t.with_timezone(&zone).format("%Y-%m-%d %H:%M").to_string());
        let mut cut = false;
        for b in v["sims"].as_array().into_iter().flatten() {
            let book = format!("Stock algo {}", b["name"].as_str().unwrap_or(""));
            let list = b["closed"].as_array().cloned().unwrap_or_default();
            // a book gives its newest trades only: say so when the period reaches further back than they do
            cut |= b["trades"].as_u64().unwrap_or(0) as usize > list.len() && list.last().and_then(|t| at(t["exit_ts"].as_i64())).is_some_and(|t| on(&t).is_some());
            for t in list {
                let Some(closed) = at(t["exit_ts"].as_i64()) else { continue };
                let Some(day) = on(&closed) else { continue };
                let legs: Vec<Value> = t["legs"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .map(|g| {
                        let px = |k: &str| g[k].as_f64().map(|x| format!("{x:.2}")).unwrap_or_else(|| "—".into());
                        json!(format!("{} {} {} {} @ {} → {}", if g["side"].as_i64() == Some(1) { "BUY" } else { "SELL" }, g["qty"].as_i64().unwrap_or(0), misc::util::format_g(g["strike"].as_f64().unwrap_or(0.0)), g["kind"].as_str().unwrap_or(""), px("in"), px("out")))
                    })
                    .collect();
                out.push(json!({"id": format!("{}-{}", b["id"].as_str().unwrap_or(""), t["id"]), "source": "algo", "book": book, "title": t["name"], "signal": book, "legs": legs,
                    "opened": at(t["entry_ts"].as_i64()), "closed": closed, "day": date_iso(day), "net": py_round(t["net"].as_f64().unwrap_or(0.0), 0),
                    "exit_why": t["reason"], "why": t["signal"], "note": "", "advice": Value::Null, "group": "algo", "editable": false}));
            }
        }
        let note = match v["error"].as_str() {
            Some(e) => json!(format!("The stock algo's books could not be read: {}", e.chars().take(160).collect::<String>())),
            None if cut => json!("The stock algo's older trades in this period are not listed: each book gives its last 60"),
            None => Value::Null,
        };
        (out, note)
    }

    /// The index side's closed trades: the simulator's and the algo books'.
    fn fno_entries(&self, since: NaiveDate, today: NaiveDate) -> (Vec<Value>, Value) {
        let zone = market_zone(&self.cfg);
        let mut entries: Vec<Value> = vec![];

        // the simulator's closed trades
        {
            let g = self.inner.lock();
            let lab = &g.simlab;
            for pos in &lab.positions {
                let Some(closed) = lab.closed_at(pos) else { continue };
                let day = closed.with_timezone(&zone).date_naive();
                if day < since || day > today {
                    continue;
                }
                let net = lab.position_pnl(pos);
                let legs: Vec<Value> = pos
                    .legs
                    .iter()
                    .map(|l| {
                        json!(format!(
                            "{} {} × {:.0} {} {} @ {:.2} → {}",
                            if l.side > 0 { "BUY" } else { "SELL" },
                            l.units,
                            l.strike,
                            kind_text(l.kind),
                            date_iso(l.expiry).get(5..).unwrap_or(""),
                            l.entry,
                            l.exit_price.map(|x| format!("{x:.2}")).unwrap_or_else(|| "—".into())
                        ))
                    })
                    .collect();
                let advice = pos.advice.clone();
                let note = advice.as_ref().and_then(|a| a.get("note")).cloned().unwrap_or(json!(""));
                let why = advice.as_ref().and_then(|a| a.get("why")).cloned().unwrap_or(json!(""));
                entries.push(json!({
                    "id": pos.trade_id, "source": "simulator", "book": "Simulator", "title": pos.title,
                    "signal": pos.title, "legs": legs,
                    "opened": pos.opened_at.with_timezone(&zone).format("%Y-%m-%d %H:%M").to_string(),
                    "closed": closed.with_timezone(&zone).format("%Y-%m-%d %H:%M").to_string(),
                    "day": date_iso(day), "net": py_round(net, 0), "exit_why": pos.sl_note, "why": why, "note": note,
                    "advice": advice.clone().unwrap_or(Value::Null), "group": advice_group(advice.as_ref()),
                    "sl_gd": py_round(pos.original_sl_gd, 0), "target_gd": py_round(pos.target_gd, 0),
                    "editable": true,
                }));
            }
        }

        // the algo's profile books
        let mut algo_note = Value::Null;
        let ad = AlgoAdapter(self.arc());
        match self.algo_auto.live_view(&ad) {
            Ok(view) => {
                let ids: Vec<String> = view
                    .get("sims")
                    .and_then(Value::as_array)
                    .map(|a| a.iter().filter_map(|s| s.get("id").and_then(Value::as_str).map(str::to_string)).collect())
                    .unwrap_or_default();
                for id in ids {
                    let rep = match self.algo_auto.live_report(&ad, &id, &Map::new()) {
                        Ok(r) => r,
                        Err(err) => {
                            algo_note = json!(format!("algo book {id} not read: {}", err.msg.chars().take(160).collect::<String>()));
                            continue;
                        }
                    };
                    let book = rep.get("name").and_then(Value::as_str).unwrap_or(&id).to_string();
                    for t in rep.get("trades").and_then(Value::as_array).into_iter().flatten() {
                        if t.get("status").and_then(Value::as_str) != Some("closed") {
                            continue;
                        }
                        let Some(closed) = t.get("exit").and_then(Value::as_str) else { continue };
                        let Ok(day) = NaiveDate::parse_from_str(closed.get(..10).unwrap_or(""), "%Y-%m-%d") else { continue };
                        if day < since || day > today {
                            continue;
                        }
                        let legs: Vec<Value> = t
                            .get("legs")
                            .and_then(Value::as_array)
                            .into_iter()
                            .flatten()
                            .map(|g| {
                                let f = |k: &str| g.get(k).and_then(Value::as_f64);
                                json!(format!(
                                    "{} {} {:.0} {} {} @ {:.2} → {}",
                                    if g.get("side").and_then(Value::as_i64) == Some(1) { "BUY" } else { "SELL" },
                                    g.get("qty").and_then(Value::as_i64).unwrap_or(0),
                                    f("strike").unwrap_or(0.0),
                                    g.get("kind").and_then(Value::as_str).unwrap_or(""),
                                    g.get("expiry").and_then(Value::as_str).and_then(|e| e.get(5..)).unwrap_or(""),
                                    f("in").unwrap_or(0.0),
                                    f("out").map(|x| format!("{x:.2}")).unwrap_or_else(|| "—".into())
                                ))
                            })
                            .collect();
                        let piece = t.get("piece").and_then(Value::as_str).unwrap_or("");
                        // what the intraday model holds past the day is no intraday trade
                        let held = piece == "intraday" && t.get("style").and_then(Value::as_str).is_some_and(opening::algo_live::held_style);
                        let piece = if held { "daily signal" } else { piece };
                        let signal = t.get("signal").and_then(Value::as_str).unwrap_or("");
                        let name = t.get("name").and_then(Value::as_str).unwrap_or("");
                        let net = t.get("net").and_then(Value::as_f64).unwrap_or(0.0);
                        entries.push(json!({
                            "id": t.get("id"), "source": "algo", "book": book, "title": name,
                            "signal": format!("{} · {} · {}", book, piece, if signal.is_empty() { name } else { signal }),
                            "legs": legs, "opened": t.get("entry"), "closed": closed, "day": date_iso(day), "net": py_round(net, 0),
                            "exit_why": t.get("why_out").filter(|v| v.as_str().is_some_and(|s| !s.is_empty())).or(t.get("reason")),
                            "why": t.get("why_in"), "note": "", "advice": Value::Null, "group": "algo",
                            "editable": false,
                        }));
                    }
                }
            }
            Err(err) => algo_note = json!(format!("algo books not read: {}", err.msg.chars().take(160).collect::<String>())),
        }
        (entries, algo_note)
    }
}

/// The entries, newest first, and what they add up to: by day, by group and by signal.
fn summed(days: i64, since: NaiveDate, today: NaiveDate, mut entries: Vec<Value>, note: Value, labels: &[(&str, &str)]) -> Value {
    entries.sort_by(|a, b| {
        let k = |v: &Value| v.get("closed").and_then(Value::as_str).unwrap_or("").to_string();
        k(b).cmp(&k(a))
    });

    let mut total = Tally::default();
    let mut by_day: BTreeMap<String, Tally> = BTreeMap::new();
    let mut by_group: BTreeMap<String, Tally> = BTreeMap::new();
    let mut by_signal: BTreeMap<String, Tally> = BTreeMap::new();
    let mut signal_source: BTreeMap<String, String> = BTreeMap::new();
    for e in &entries {
        let net = e["net"].as_f64().unwrap_or(0.0);
        total.add(net);
        by_day.entry(e["day"].as_str().unwrap_or("").to_string()).or_default().add(net);
        by_group.entry(e["group"].as_str().unwrap_or("none").to_string()).or_default().add(net);
        let sig = e["signal"].as_str().unwrap_or("").to_string();
        signal_source.insert(sig.clone(), e["source"].as_str().unwrap_or("").to_string());
        by_signal.entry(sig).or_default().add(net);
    }
    let days_view: Vec<Value> = by_day
        .iter()
        .rev()
        .map(|(d, t)| {
            let mut m = t.view();
            m.insert("day".into(), json!(d));
            Value::Object(m)
        })
        .collect();
    let groups: Vec<Value> = labels
        .iter()
        .filter_map(|(k, label)| {
            by_group.get(*k).map(|t| {
                let mut m = t.view();
                m.insert("group".into(), json!(k));
                m.insert("label".into(), json!(label));
                Value::Object(m)
            })
        })
        .collect();
    let mut signals: Vec<(String, &Tally)> = by_signal.iter().map(|(k, t)| (k.clone(), t)).collect();
    signals.sort_by(|a, b| b.1.net.partial_cmp(&a.1.net).unwrap_or(std::cmp::Ordering::Equal));
    let signals: Vec<Value> = signals
        .into_iter()
        .map(|(k, t)| {
            let mut m = t.view();
            m.insert("source".into(), json!(signal_source.get(&k).cloned().unwrap_or_default()));
            m.insert("name".into(), json!(k));
            Value::Object(m)
        })
        .collect();
    json!({
        "days": days, "from": date_iso(since), "to": date_iso(today),
        "total": Value::Object(total.view()), "by_day": days_view, "advice": groups, "by_signal": signals,
        "entries": entries, "note": note,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn advice_groups() {
        assert_eq!(advice_group(Some(&json!({"take": true}))), "followed");
        assert_eq!(advice_group(Some(&json!({"take": false}))), "against");
        assert_eq!(advice_group(Some(&json!({"why": "x"}))), "none");
        assert_eq!(advice_group(None), "none");
    }

    #[test]
    fn tally_counts() {
        let mut t = Tally::default();
        for x in [100.0, -50.0, 30.0] {
            t.add(x);
        }
        let v = Value::Object(t.view());
        assert_eq!(v["trades"], 3);
        assert_eq!(v["won"], 2);
        assert_eq!(v["net"], 80.0);
        assert_eq!(v["best"], 100.0);
        assert_eq!(v["worst"], -50.0);
    }
}
