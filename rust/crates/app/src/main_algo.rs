//! The Main algo on the desk: one paper book over every index ([`crate::main_book`] has its rules).
//!
//! * Every index's desk answers `GET /data/main_feed`: the day's trades of the model books the Main algo follows, and the
//!   market (bid, ask, quantities, volume) of the options asked for. It takes no lock the models' minute holds.
//! * The Nifty desk runs the book ([`start`]): it asks the four indices every three seconds while the market is open, goes
//!   through the rules, saves the book in its own database (`main_trades`, `main_looks`, `main_state`, `main_told`) and sends
//!   each entry and exit to Telegram at once.
//! * `OPTIONSELLING_MAIN_ALGO=1` switches it on, on the main desk alone. With it on, the profiles' half-hourly digest and day
//!   report stop and the phone widget shows this book (`desk_impl::widget_status`).
//!
//! Paper only: nothing here can reach a broker's order.

use std::collections::{BTreeMap, HashMap};
use std::sync::atomic::Ordering;
use std::sync::Arc;
use std::time::{Duration, Instant};

use chrono::{NaiveDate, NaiveTime};
use dcore::model::{strike_key, Kind};
use parking_lot::Mutex;
use rusqlite::{params, Connection, OptionalExtension};
use serde_json::{json, Map, Value};
use server::hosted::HostedDesks;
use server::pystd::Query;
use server::DeskError;

use crate::helpers::db_err;
use crate::live::TickSnap;
use crate::main_book::{self as mb, Book, Contract, Feed, Look, Quote, Signal, Trade};
use crate::state::DeskState;

pub const SWITCH: &str = "OPTIONSELLING_MAIN_ALGO";
/// Seconds between two rounds: with the market open, with a signal waiting, and outside market hours.
const OPEN_EVERY: f64 = 3.0;
const HURRY_EVERY: f64 = 1.0;
const SHUT_EVERY: f64 = 30.0;
/// How long the book waits for an index's answer.
const ANSWER: Duration = Duration::from_secs(5);
/// Prices of open trades older than this are asked for on their own, at most once in [`ASK_EVERY`].
const PRICE_AGE: i64 = 12;
const ASK_EVERY: Duration = Duration::from_secs(8);
/// What the book is worth is saved this often between its trades.
const SAVE_EVERY: i64 = 30;
/// An index that has not answered for this long is shown as silent.
const SILENT: i64 = 60;

const SCHEMA: &str = "
CREATE TABLE IF NOT EXISTS main_trades (id INTEGER PRIMARY KEY, body TEXT NOT NULL);
CREATE TABLE IF NOT EXISTS main_looks (ix TEXT NOT NULL, src INTEGER NOT NULL, ts INTEGER NOT NULL, body TEXT NOT NULL, PRIMARY KEY (ix, src));
CREATE TABLE IF NOT EXISTS main_state (key TEXT PRIMARY KEY, value TEXT);
CREATE TABLE IF NOT EXISTS main_told (at INTEGER NOT NULL, key TEXT NOT NULL, seconds REAL NOT NULL);
";

/// What the last round got from an index.
#[derive(Clone, Debug, Default)]
struct Heard {
    at: i64,
    spot: f64,
    why: String,
}

#[derive(Default)]
struct Run {
    on: bool,
    book: Book,
    since: String,
    reported: Option<NaiveDate>,
    heard: BTreeMap<String, Heard>,
    saved: i64,
    beat: i64,
}

/// The Main algo's part of a desk.
#[derive(Default)]
pub struct MainAlgo {
    run: Mutex<Run>,
    /// prices asked for on their own, and when that was last tried
    asked: Mutex<(Option<Instant>, HashMap<Contract, Quote>)>,
}

fn kind_of(k: &str) -> Kind {
    if k == "CE" {
        Kind::Upper
    } else {
        Kind::Lower
    }
}

/// "2027-01-25|14300|CE" taken apart.
fn parse_contract(c: &str) -> Option<(NaiveDate, f64, Kind)> {
    let mut p = c.split('|');
    let (e, x, k) = (p.next()?, p.next()?, p.next()?);
    if p.next().is_some() || !matches!(k, "CE" | "PE") {
        return None;
    }
    Some((dcore::clock::parse_date(e)?, x.parse::<f64>().ok().filter(|x| x.is_finite())?, kind_of(k)))
}

/// Unix time of an ISO time text.
fn unix(t: &str) -> i64 {
    chrono::DateTime::parse_from_rfc3339(t).map(|d| d.timestamp()).unwrap_or(0)
}

fn load(c: &Connection, now: i64) -> rusqlite::Result<(Book, String, Option<NaiveDate>)> {
    c.execute_batch(SCHEMA)?;
    let bodies = |sql: &str| -> rusqlite::Result<Vec<Value>> {
        let mut st = c.prepare(sql)?;
        let got = st.query_map([], |r| r.get::<_, String>(0))?.collect::<rusqlite::Result<Vec<_>>>()?;
        Ok(got.iter().filter_map(|t| serde_json::from_str(t).ok()).collect())
    };
    let state = |k: &str| c.query_row("SELECT value FROM main_state WHERE key = ?", [k], |r| r.get::<_, String>(0)).optional();
    let trades = bodies("SELECT body FROM main_trades ORDER BY id")?.iter().filter_map(Trade::from).collect();
    // signals are only ever taken on their own day
    let looks = bodies(&format!("SELECT body FROM main_looks WHERE ts >= {} ORDER BY ts, src", now - 3 * 86_400))?.iter().filter_map(Look::from).collect();
    let since = match state("since")? {
        Some(s) => s,
        None => {
            let s = mb::ist(now).date().to_string();
            c.execute("INSERT INTO main_state (key, value) VALUES ('since', ?)", [&s])?;
            s
        }
    };
    let paused = state("paused")?.as_deref() == Some("1");
    let reported = state("reported")?.and_then(|d| dcore::clock::parse_date(&d));
    Ok((Book::load(trades, looks, paused), since, reported))
}

fn put_state(c: &Connection, key: &str, value: &str) -> rusqlite::Result<()> {
    c.execute("INSERT INTO main_state (key, value) VALUES (?, ?) ON CONFLICT (key) DO UPDATE SET value = excluded.value", params![key, value]).map(|_| ())
}

fn save(c: &mut Connection, book: &Book) -> rusqlite::Result<()> {
    let tx = c.transaction()?;
    for t in book.trades.iter().filter(|t| book.changed.contains(&t.id)) {
        tx.execute("INSERT OR REPLACE INTO main_trades (id, body) VALUES (?, ?)", params![t.id, t.json().to_string()])?;
    }
    for l in &book.new_looks {
        tx.execute("INSERT OR REPLACE INTO main_looks (ix, src, ts, body) VALUES (?, ?, ?, ?)", params![l.ix, l.src, l.ts, l.json().to_string()])?;
    }
    tx.commit()
}

impl Feed {
    /// From an index's answer to `/data/main_feed`.
    pub fn from(ix: &str, v: &Value) -> Feed {
        Feed {
            signals: v["rows"].as_array().into_iter().flatten().filter_map(|r| Signal::from(ix, r)).collect(),
            quotes: v["quotes"].as_object().into_iter().flatten().filter_map(|(k, q)| Some((k.clone(), Quote::from(q)?))).collect(),
            step_at: v["step_at"].as_i64().unwrap_or(0),
            spot: v["spot"].as_f64().unwrap_or(f64::NAN),
        }
    }
}

impl DeskState {
    // ---- every index's side ------------------------------------------------------------------------------------

    /// `GET /data/main_feed?c=<contracts>&follow=<ids>`: the model trades of today (and the ones named), and the market of
    /// their options and of the contracts named.
    pub fn main_feed_impl(&self, query: &Query) -> Result<Value, DeskError> {
        let follow: Vec<i64> = query.first("follow").unwrap_or("").split(',').filter_map(|x| x.parse().ok()).take(200).collect();
        let held: Vec<Contract> = query.first("c").unwrap_or("").split(',').filter(|c| parse_contract(c).is_some()).take(40).map(String::from).collect();
        self.main_feed_for(&held, &follow)
    }

    fn main_feed_for(&self, held: &[Contract], follow: &[i64]) -> Result<Value, DeskError> {
        let now = self.now();
        let (feed, frame) = {
            let g = self.inner.lock();
            (g.live_feed.clone(), g.live_frame.clone())
        };
        let ix = dcore::underlyings::active().key;
        let mut lots: HashMap<String, Option<f64>> = HashMap::new();
        // over the lot this very trade was opened with: 1 for a trade already on the exchange's own
        let mut real_lot = |r: &Value| -> f64 {
            let expiry = r["expiry"].as_str().unwrap_or("");
            let lot = *lots.entry(expiry.to_string()).or_insert_with(|| dcore::clock::parse_date(expiry).and_then(|e| feed.as_ref()?.lot_of(e)));
            lot.zip(mb::lot_of_row(r)).map(|(l, own)| l / own as f64).unwrap_or(1.0)
        };
        let from = now.timestamp() - (now.timestamp() + 19_800).rem_euclid(86_400);
        let mut rows = self.main_rows(from, follow).map_err(db_err)?;
        let mut wanted = held.to_vec();
        for r in &mut rows {
            r["real_lot"] = json!(real_lot(r));
            if let Some(s) = Signal::from(ix, r).filter(|s| s.open && s.ts >= from) {
                wanted.extend(s.own_legs().iter().map(|l| l.key()));
            }
        }
        wanted.sort();
        wanted.dedup();
        let quotes: Map<String, Value> = self.main_quotes(&wanted, held, &now).into_iter().map(|(k, q)| (k, q.json())).collect();
        let snap = feed.as_ref().map(|f| f.live_ticks().get(&f.underlying_id()).and_then(|t| t["ltp"].as_f64()));
        let spot = snap.flatten().or(frame.map(|f| f.spot)).filter(|x| x.is_finite());
        let step = self.algo_auto.live_status();
        Ok(json!({"ix": ix, "step_at": unix(step["at"].as_str().unwrap_or("")), "spot": spot, "rows": rows, "quotes": quotes}))
    }

    fn main_rows(&self, from: i64, follow: &[i64]) -> rusqlite::Result<Vec<Value>> {
        let c = self.store.conn();
        let there: bool = c.query_row("SELECT EXISTS (SELECT 1 FROM sqlite_master WHERE type = 'table' AND name = 'live_trades')", [], |r| r.get(0))?;
        if !there {
            return Ok(vec![]);
        }
        let ids: Vec<String> = follow.iter().map(i64::to_string).collect();
        let mut st = c.prepare(&format!(
            "SELECT id, sim, piece, style, name, lots, entry_ts, pred, risk, margin, pnl_target, status, reason, exit_ts, last_ts, COALESCE(priced_ts, checked_ts), expiry, legs, spot_in, spot_out, stop, target, prem_stop, trail, moved
             FROM live_trades WHERE sim IN ('p5m', 'p5s', 'p5b', 'p5v', 'p5i') AND (entry_ts >= ?1 OR id IN ({})) ORDER BY id",
            ids.join(",")
        ))?;
        let text = |r: &rusqlite::Row, i: usize| r.get::<_, Option<String>>(i);
        let int = |r: &rusqlite::Row, i: usize| r.get::<_, Option<i64>>(i);
        let real = |r: &rusqlite::Row, i: usize| r.get::<_, Option<f64>>(i);
        let got = st.query_map([from], |r| {
            let legs: Value = text(r, 17)?.and_then(|t| serde_json::from_str(&t).ok()).unwrap_or(json!([]));
            Ok(json!({"id": int(r, 0)?, "sim": text(r, 1)?, "piece": text(r, 2)?, "style": text(r, 3)?, "name": text(r, 4)?, "lots": int(r, 5)?,
                      "entry_ts": int(r, 6)?, "pred": real(r, 7)?, "risk": real(r, 8)?, "margin": real(r, 9)?, "pnl_target": real(r, 10)?,
                      "status": text(r, 11)?, "reason": text(r, 12)?, "exit_ts": int(r, 13)?, "last_ts": int(r, 14)?, "checked_ts": int(r, 15)?,
                      "expiry": text(r, 16)?, "legs": legs, "spot_in": real(r, 18)?, "spot_out": real(r, 19)?, "stop": real(r, 20)?, "target": real(r, 21)?,
                      "prem_stop": real(r, 22)?, "trail": int(r, 23)?, "moved": int(r, 24)?}))
        })?;
        got.collect()
    }

    /// The market of each contract from the chain the desk fetched last; those of open trades (`held`) asked for again on
    /// their own when that chain is some seconds old.
    fn main_quotes(&self, wanted: &[Contract], held: &[Contract], now: &dcore::clock::Dt) -> HashMap<Contract, Quote> {
        let mut out: HashMap<Contract, Quote> = HashMap::new();
        let Some(feed) = self.inner.lock().live_feed.clone().filter(|_| !wanted.is_empty()) else { return out };
        let snap = TickSnap::of(&*feed);
        let at = now.timestamp();
        let inst = |c: &Contract| {
            let (e, x, k) = parse_contract(c)?;
            snap.fno.as_ref()?.get(&(e, strike_key(x), k)).cloned()
        };
        for c in wanted {
            let Some((e, x, k)) = parse_contract(c) else { continue };
            let Some(extra) = feed.chain_extra(e) else { continue };
            let Some(m) = extra.market.get(&(strike_key(x), k)) else { continue };
            // the stream's last trade is newer than the chain's
            let tick = inst(c).and_then(|i| snap.ticks.get(&misc::util::py_str(&i["id"])).and_then(|t| t["ltp"].as_f64()));
            out.insert(c.clone(), Quote { bid: m.bid, ask: m.ask, bid_qty: m.bid_qty, ask_qty: m.ask_qty, volume: m.volume, ltp: tick.unwrap_or(m.ltp), at: extra.at });
        }
        let old = held.iter().any(|c| out.get(c).is_none_or(|q| at - q.at > PRICE_AGE));
        if !old || !dcore::clock::in_session(now, &self.cfg, &self.store.holidays().unwrap_or_default()) {
            return out;
        }
        let mut asked = self.main.asked.lock();
        if asked.0.is_none_or(|t| t.elapsed() >= ASK_EVERY) {
            asked.0 = Some(Instant::now());
            asked.1.clear();
            let list: Vec<(Contract, Value)> = held.iter().filter_map(|c| Some((c.clone(), inst(c)?))).collect();
            let insts: Vec<Value> = list.iter().map(|x| x.1.clone()).collect();
            match feed.fetch_quotes(&insts) {
                Ok(got) => {
                    for ((c, _), q) in list.iter().zip(got.unwrap_or_default()) {
                        // yesterday's close is not a price of now
                        let Some(q) = q.filter(|q| q["stream"] != "close") else { continue };
                        let n = |k: &str| q[k].as_f64().unwrap_or(f64::NAN);
                        let was = out.get(c).copied();
                        asked.1.insert(
                            c.clone(),
                            Quote { bid: n("bid"), ask: n("ask"), bid_qty: was.map_or(f64::NAN, |w| w.bid_qty), ask_qty: was.map_or(f64::NAN, |w| w.ask_qty), volume: n("volume"), ltp: n("ltp"), at },
                        );
                    }
                }
                Err(e) => log::debug!("main algo: prices of {} options: {e}", list.len()),
            }
        }
        for (c, q) in &asked.1 {
            if out.get(c).is_none_or(|have| have.at < q.at) {
                out.insert(c.clone(), *q);
            }
        }
        out
    }

    // ---- the book's side ---------------------------------------------------------------------------------------

    /// Whether this desk runs the Main algo.
    pub fn main_on(&self) -> bool {
        self.main.run.lock().on
    }

    /// Takes the saved book up. The rounds are [`start`]'s, or a test's own.
    pub fn main_load(&self) -> Result<(), DeskError> {
        let (book, since, reported) = load(&self.store.conn(), self.now().timestamp()).map_err(db_err)?;
        let mut r = self.main.run.lock();
        *r = Run { on: true, book, since, reported, ..Run::default() };
        Ok(())
    }

    /// One round: every index asked, the rules gone through, the book saved, the messages sent. Returns the seconds to wait
    /// for the next one.
    fn main_round(&self, hosted: &HostedDesks) -> f64 {
        let (wanted, follow) = {
            let r = self.main.run.lock();
            let follow: BTreeMap<&str, Vec<i64>> = mb::INDICES.iter().map(|ix| (*ix, r.book.followed(ix))).collect();
            (r.book.wanted(), follow)
        };
        let none = vec![];
        let got: Vec<(&str, Result<Value, String>)> = std::thread::scope(|s| {
            let asks: Vec<_> = mb::INDICES
                .iter()
                .map(|ix| {
                    let (held, ids) = (wanted.get(*ix).unwrap_or(&none), &follow[ix]);
                    let one = move || {
                        if *ix == dcore::underlyings::active().key {
                            return self.main_feed_for(held, ids).map_err(|e| e.to_string());
                        }
                        let h = hosted.get(ix).ok_or("its desk is not connected")?;
                        let ids: Vec<String> = ids.iter().map(i64::to_string).collect();
                        let path = format!("/data/main_feed?c={}&follow={}", held.join(",").replace('|', "%7C"), ids.join(","));
                        let up = server::hosted::fetch_within(&h.host, h.port, "GET", &path, &[], b"", &hosted.internal_key, ANSWER).map_err(|e| e.to_string())?;
                        if up.status != 200 {
                            return Err(format!("its desk answered {}", up.status));
                        }
                        serde_json::from_slice(&up.body).map_err(|e| e.to_string())
                    };
                    (*ix, s.spawn(one))
                })
                .collect();
            asks.into_iter().map(|(ix, t)| (ix, t.join().unwrap_or_else(|_| Err("its answer could not be read".into())))).collect()
        });
        self.main_take(got)
    }

    /// The rest of a round, from what the indices answered.
    pub fn main_take(&self, got: Vec<(&str, Result<Value, String>)>) -> f64 {
        let now = self.now();
        let at = now.timestamp();
        let holidays = self.store.holidays().unwrap_or_default();
        let today = now.date_naive();
        let trading = dcore::clock::in_session(&now, &self.cfg, &holidays) && now < dcore::clock::session_bounds(today, &self.cfg).1;
        let sessions = |a: NaiveDate, b: NaiveDate| a.iter_days().take_while(|d| *d <= b).filter(|d| dcore::calendar::is_session_day(*d, &holidays)).count() as i64;
        let (told, wait) = {
            let mut r = self.main.run.lock();
            r.beat = at;
            let mut feeds: BTreeMap<String, Feed> = BTreeMap::new();
            for (ix, answer) in got {
                let h = r.heard.entry(ix.to_string()).or_default();
                match answer {
                    Ok(v) => {
                        let f = Feed::from(ix, &v);
                        *h = Heard { at, spot: f.spot, why: String::new() };
                        feeds.insert(ix.to_string(), f);
                    }
                    Err(e) => h.why = e,
                }
            }
            let mut told = r.book.beat(&feeds, at, trading, &sessions);
            if let Some(t) = self.main_day_report(&mut r, &now, trading, &holidays) {
                told.push(t);
            }
            if !told.is_empty() || !r.book.new_looks.is_empty() || (at - r.saved >= SAVE_EVERY && !r.book.changed.is_empty()) {
                match save(&mut self.store.conn(), &r.book) {
                    Ok(()) => {
                        r.saved = at;
                        r.book.changed.clear();
                        r.book.new_looks.clear();
                    }
                    Err(e) => log::error!("main algo: the book was not saved, trying again: {e}"),
                }
            }
            // the models decide in the first seconds of a minute: then it looks every second
            (told, if r.book.in_a_hurry() || (trading && at.rem_euclid(60) < 30) { HURRY_EVERY } else if trading { OPEN_EVERY } else { SHUT_EVERY })
        };
        for (key, text) in &told {
            self.notify_text("algo", text, Some(key), None);
        }
        self.main_note_delays();
        wait
    }

    /// The day in one message, once, after the close.
    fn main_day_report(&self, r: &mut Run, now: &dcore::clock::Dt, trading: bool, holidays: &dcore::clock::Holidays) -> Option<mb::Told> {
        let (today, t) = (now.date_naive(), now.time());
        let hm = |h, m| NaiveTime::from_hms_opt(h, m, 0).expect("a time");
        if trading || r.reported == Some(today) || t < hm(15, 31) || t > hm(20, 0) || !dcore::calendar::is_session_day(today, holidays) {
            return None;
        }
        r.reported = Some(today);
        if let Err(e) = put_state(&self.store.conn(), "reported", &today.to_string()) {
            log::error!("main algo: {e}");
        }
        Some((format!("main-day-{today}"), r.book.day_text(today)))
    }

    /// Keeps how long Telegram took with each of this book's messages.
    fn main_note_delays(&self) {
        let Some(n) = self.notifier.lock().clone() else { return };
        for d in n.take_delays("main-") {
            log::info!("telegram had {} after {:.2} s", d.key, d.seconds);
            if let Err(e) = self.store.conn().execute("INSERT INTO main_told (at, key, seconds) VALUES (?, ?, ?)", params![d.at, d.key, d.seconds]) {
                log::error!("main algo: {e}");
            }
        }
    }

    /// (all in all, today, open trades, closed today) for the phone widget; None when this desk runs no Main algo.
    pub fn main_totals(&self) -> Option<(f64, f64, i64, i64)> {
        let r = self.main.run.lock();
        if !r.on {
            return None;
        }
        let (all, today, open, n_open, n_closed) = r.book.totals(self.now().date_naive());
        Some((all + open, today + open, n_open, n_closed))
    }

    pub fn main_algo_action_impl(&self, body: &Value) -> Result<Value, DeskError> {
        let pause = match body.get("action").and_then(Value::as_str) {
            Some("pause") => true,
            Some("resume") => false,
            _ => return Err(DeskError::bad("action must be pause or resume")),
        };
        if !self.main_on() {
            return Err(DeskError::bad("the main algo does not run on this desk"));
        }
        put_state(&self.store.conn(), "paused", if pause { "1" } else { "0" }).map_err(db_err)?;
        self.main.run.lock().book.paused = pause;
        self.main_algo_impl()
    }

    /// What the Main algo page shows.
    pub fn main_algo_impl(&self) -> Result<Value, DeskError> {
        let now = self.now();
        let today = now.date_naive();
        let holidays = self.store.holidays().map_err(|e| DeskError::internal("StoreError", e.to_string()))?;
        let told: Vec<Value> = {
            let c = self.store.conn();
            let rows = c.prepare("SELECT at, key, seconds FROM main_told ORDER BY at DESC, rowid DESC LIMIT 20").and_then(|mut st| {
                st.query_map([], |r| Ok(json!({"at": r.get::<_, i64>(0)?, "key": r.get::<_, String>(1)?, "seconds": r.get::<_, f64>(2)?})))?.collect::<rusqlite::Result<Vec<_>>>()
            });
            rows.unwrap_or_default()
        };
        let r = self.main.run.lock();
        if !r.on {
            return Ok(json!({"on": false}));
        }
        let b = &r.book;
        let (all, booked, open, n_open, n_closed) = b.totals(today);
        let (closed, won, fall) = b.record();
        let day_no = |t: &Trade| mb::ist(t.entry_ts).date().iter_days().take_while(|d| *d <= today).filter(|d| dcore::calendar::is_session_day(*d, &holidays)).count();
        let shown = |t: &Trade| {
            let mut v = t.json();
            v["words"] = json!(mb::trade_words(&t.name, &t.legs));
            v["index"] = json!(mb::label(&t.ix));
            v["model_words"] = json!(mb::model_words(&t.model));
            v["floor"] = json!(t.floor());
            v["trailing"] = json!(t.trailing());
            if t.model == "multiday" {
                v["trail_from"] = json!(mb::TRAIL_FROM * t.risk);
                v["trail_behind"] = json!(mb::TRAIL_BEHIND * t.risk);
            }
            if t.open {
                v["day"] = json!(day_no(t));
                v["ticket"] = json!(mb::tickets(t));
                v["costs_now"] = json!(Some(t.costs_now()).filter(|x| x.is_finite()));
            } else {
                v["reason_words"] = json!(mb::reason_words(&t.reason));
            }
            v
        };
        let mut done: Vec<&Trade> = b.trades.iter().filter(|t| !t.open).collect();
        done.sort_by_key(|t| std::cmp::Reverse((t.exit_ts, t.id)));
        let looks: Vec<Value> = b
            .looks
            .iter()
            .rev()
            .filter(|l| mb::ist(l.ts).date() == today)
            .map(|l| {
                let mut v = l.json();
                v["index"] = json!(mb::label(&l.ix));
                v["model_words"] = json!(mb::model_words(&l.model));
                v
            })
            .collect();
        let indices: Vec<Value> = mb::INDICES
            .iter()
            .map(|ix| {
                let h = r.heard.get(*ix).cloned().unwrap_or_default();
                json!({"key": ix, "label": mb::label(ix), "spot": Some(h.spot).filter(|x| x.is_finite()), "open": b.trades.iter().filter(|t| t.open && t.ix == *ix).count(),
                       "silent": now.timestamp() - h.at > SILENT, "margin": b.trades.iter().filter(|t| t.open && t.ix == *ix).map(|t| t.margin).sum::<f64>()})
            })
            .collect();
        Ok(json!({
            "on": true, "paper": true, "paused": b.paused, "since": r.since, "now": now.timestamp(), "beat": r.beat,
            "market_open": dcore::clock::in_session(&now, &self.cfg, &holidays),
            "capital": mb::CAPITAL, "used": b.used(), "free": mb::CAPITAL - b.used(),
            "btst_open": b.trades.iter().any(|t| t.open && matches!(t.model.as_str(), "btst" | "btst2")),
            "booked_today": booked, "open_pnl": open, "booked": all, "n_open": n_open, "closed_today": n_closed,
            "closed": closed, "won": won, "worst_fall": fall, "indices": indices,
            "open": b.trades.iter().filter(|t| t.open).map(shown).collect::<Vec<_>>(),
            "done": done.iter().take(500).map(|t| shown(t)).collect::<Vec<_>>(),
            "looks": looks, "told": told,
        }))
    }
}

/// Runs the Main algo on the main desk, when `OPTIONSELLING_MAIN_ALGO=1` says so.
pub fn start(desk: &Arc<DeskState>, hosted: Arc<HostedDesks>) {
    if !std::env::var(SWITCH).is_ok_and(|v| v.trim() == "1") {
        return;
    }
    if let Err(e) = desk.main_load() {
        log::error!("the main algo's book could not be read, it stays off: {e}");
        desk.notify_text("alerts", "⚠️ The Main algo did not start: its book could not be read. No trades are taken until this is fixed.", Some("main-off"), None);
        return;
    }
    println!("the main algo runs here, on paper");
    let me = Arc::downgrade(desk);
    let run = move || {
        let mut wait = 5.0;
        loop {
            let until = Instant::now() + Duration::from_secs_f64(wait);
            loop {
                let left = until.saturating_duration_since(Instant::now());
                if left.is_zero() {
                    break;
                }
                std::thread::sleep(left.min(Duration::from_millis(500)));
                if me.upgrade().is_none_or(|d| d.closed.load(Ordering::SeqCst)) {
                    return;
                }
            }
            let Some(d) = me.upgrade() else { return };
            wait = match std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| d.main_round(&hosted))) {
                Ok(w) => w,
                Err(_) => {
                    log::error!("the main algo's round failed");
                    d.notify_text("alerts", "⚠️ The Main algo's last round failed. It tries again every half minute.", Some("main-failed"), Some(3600.0));
                    SHUT_EVERY
                }
            };
        }
    };
    if let Err(e) = std::thread::Builder::new().name("main-algo".into()).spawn(run) {
        log::error!("the main algo did not start: {e}");
    }
}
