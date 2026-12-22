//! The master trade manager: after each minute's step of the profile books, it looks at their open multi-day trades
//! (once per finished five-minute bar) and writes down what it would do, in `master_watch.tsv` in the folder the desks
//! share. On Profile 6 what it says is then done ([`LiveSims::act`], the user's choice of 22 Dec 2026); each of those
//! trades has a copy run by today's exits. Every other profile is only watched: it reads copies of their rows.
//!
//! Off unless `OPTIONDESK_MASTER_WATCH=1`, and Nifty only: the model was trained on Nifty's trades.
//! The model, its limits and the file are in the `master` crate; python/reports/manage/README.md has the tests.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicI64, Ordering::Relaxed};

use chrono::{Duration, NaiveDate};
use dcore::clock::{is_operating_day, parse_date, Dt, Holidays};
use dcore::trained::HistoryBar;
use master::watch::{Closed, Log, Minute, Now, Open, OpenLeg, Outcome, Session, Watch};
use master::{Advice, Day, Model, Price};
use misc::npcore::{from_minutes, to_days, to_minutes, Bars};
use parking_lot::Mutex;
use serde_json::{json, Value};

use crate::algo_auto::Row;
use crate::algo_live::{floor_of, manager_profile, profile_of, LiveSims, REAL};
use crate::option_estimator::{OptionEstimator, TauClock, OVERNIGHT_SHARE};

pub const MODEL_FILE: &str = "algo_models/master_manager.txt";
pub const LOG_FILE: &str = "master_watch.tsv";
/// Nifty minutes handed over: today's and the session before (75 five-minute bars are needed), with room for a short one
const MINUTES: usize = 4 * 375;

pub fn log_path(shared: &Path) -> PathBuf {
    shared.join(LOG_FILE)
}

/// Whether this process watches: switched on, and the Nifty desk.
pub fn wanted() -> bool {
    std::env::var("OPTIONDESK_MASTER_WATCH").is_ok_and(|v| v.trim() == "1") && dcore::underlyings::active().key == "nifty"
}

/// The desk's option estimator, as the model's prices.
struct Estimator<'a>(&'a OptionEstimator);

impl Price for Estimator<'_> {
    fn price(&self, spot: f64, strike: f64, tau: f64, vix: f64, call: bool, scale: f64) -> f64 {
        let (e, tau) = (self.0, tau.max(0.0));
        let iv = e.iv(spot, strike, tau.max(1e-9), vix) * scale;
        crate::option_estimator::b76(e.forward(spot, tau), strike, tau, iv, e.rate, crate::option_estimator::kind_of(call))
    }
}

pub struct MasterWatch {
    watch: Watch,
    est: OptionEstimator,
    /// the finished sessions before a day: the shipped history and the desk's own daily rows
    sessions: Option<(NaiveDate, Vec<Session>)>,
}

fn num(r: &Row, k: &str) -> Option<f64> {
    r.get(k).and_then(Value::as_f64).filter(|v| v.is_finite())
}

fn text<'a>(r: &'a Row, k: &str) -> &'a str {
    r.get(k).and_then(Value::as_str).unwrap_or("")
}

/// A book's row time (seconds) as minutes since 1970, IST.
fn ist_minute(ts: i64) -> i64 {
    (ts + 19_800).div_euclid(60)
}

fn sessions(day: NaiveDate, history: &[HistoryBar], rows: &[HistoryBar]) -> Vec<Session> {
    let mut by: BTreeMap<i64, Session> = BTreeMap::new();
    for b in history.iter().chain(rows) {
        let Some(d) = parse_date(b.day.get(..10).unwrap_or(&b.day)).filter(|d| *d < day) else { continue };
        let bar: Day = [b.open, b.high, b.low, b.close];
        if bar.iter().all(|x| x.is_finite() && *x > 0.0) {
            by.insert(to_days(d), Session { day: to_days(d), bar, vix: b.vix_close.unwrap_or(f64::NAN) });
        }
    }
    let all: Vec<Session> = by.into_values().collect();
    all[all.len().saturating_sub(1300)..].to_vec()
}

/// An open multi-day trade of a book, or None when it is another kind of trade or a number is missing.
fn open_trade(r: &Row, clock: &dyn TauClock, holidays: &Holidays, now: i64) -> Option<Open> {
    if text(r, "kind") != "strategy" {
        return None;
    }
    let expiry = parse_date(text(r, "expiry"))?;
    let stored: Vec<Value> = serde_json::from_str(text(r, "legs")).ok()?;
    let mut legs = vec![];
    for g in &stored {
        if g.get("e").and_then(Value::as_str) != Some(text(r, "expiry")) {
            return None; // legs of two expiries: the model never saw one
        }
        legs.push(OpenLeg {
            q: g.get("q")?.as_f64()?,
            call: g.get("k")?.as_str()? == "CE",
            strike: g.get("x")?.as_f64()?,
            entry: g.get("mid0")?.as_f64()?,
        });
    }
    let entry = ist_minute(r.get("entry_ts")?.as_i64()?);
    let today = from_minutes(now).date();
    let mut left = 0.0;
    let mut d = today + Duration::days(1);
    while d <= expiry {
        left += if is_operating_day(d, holidays) { 1.0 } else { 0.0 };
        d += Duration::days(1);
    }
    Some(Open {
        id: r.get("id")?.as_i64()?,
        book: text(r, "sim").to_string(),
        legs,
        entry,
        spot_in: num(r, "spot_in")?,
        vix_in: num(r, "vix_in")?,
        tau_in: clock.tau(from_minutes(entry), expiry),
        tau: clock.tau(from_minutes(now), expiry),
        sessions_left: left,
        pnl: num(r, "mark")?,
        best: num(r, "mfe").unwrap_or(0.0),
        worst: num(r, "mae").unwrap_or(0.0),
        risk: num(r, "risk")?,
        floor: Some(floor_of(r)).filter(|x| x.is_finite())?,
        goal: num(r, "pnl_target")?,
    })
}

fn minutes(b: &Bars, keep: usize) -> Vec<Minute> {
    (b.ts.len().saturating_sub(keep)..b.ts.len()).map(|i| (b.ts[i], b.o[i], b.h[i], b.l[i], b.c[i])).collect()
}

impl MasterWatch {
    /// The shipped model and estimator, writing to `path`.
    pub fn load(path: &Path) -> Result<MasterWatch, String> {
        let model = dcore::trained::read_file(MODEL_FILE).ok_or("the master manager's model file is missing")?;
        Ok(MasterWatch { watch: Watch::open(Model::parse(&model)?, path), est: OptionEstimator::load()?, sessions: None })
    }

    /// One look after a minute's step. `rows`: the desk's daily bars before today. Returns how many trades it wrote about.
    #[allow(clippy::too_many_arguments)]
    pub fn step(&mut self, live: &LiveSims, now: &Dt, m1: &Bars, vx: Option<&Bars>, rows: &[HistoryBar], clock: &dyn TauClock, holidays: &Holidays) -> Result<usize, String> {
        let minute = to_minutes(&now.naive_local());
        let bad = |e: crate::util::PyErr| e.described();
        let waiting = self.watch.waiting();
        if !waiting.is_empty() {
            let ids = waiting.iter().map(i64::to_string).collect::<Vec<_>>().join(", ");
            let closed: Vec<Closed> = live
                .rows(&format!("status != 'open' AND id IN ({ids})"), &[])
                .map_err(bad)?
                .iter()
                .filter_map(|r| {
                    Some(Closed {
                        id: r.get("id")?.as_i64()?,
                        book: text(r, "sim").to_string(),
                        minute: ist_minute(r.get("exit_ts")?.as_i64()?),
                        net: num(r, "net")?,
                        risk: num(r, "risk")?,
                        reason: text(r, "reason").to_string(),
                    })
                })
                .collect();
            self.watch.ends(&closed)?;
        }
        if !self.watch.due(minute) {
            return Ok(0);
        }
        let Some(vx) = vx else { return Ok(0) };
        let open: Vec<Open> = live
            .rows(&format!("status = 'open' AND kind = 'strategy' AND {REAL}"), &[])
            .map_err(bad)?
            .iter()
            .filter_map(|r| open_trade(r, clock, holidays, minute))
            .collect();
        let today = now.naive_local().date();
        if open.is_empty() {
            return Ok(0);
        }
        if self.sessions.as_ref().is_none_or(|(d, _)| *d != today) {
            self.sessions = Some((today, sessions(today, &dcore::trained::history_bars(), rows)));
        }
        let (nifty, vix) = (minutes(m1, MINUTES), minutes(vx, 4 * 75));
        let seen = Now {
            minute,
            nifty: &nifty,
            vix: &vix,
            sessions: self.sessions.as_ref().map_or(&[], |s| &s.1),
            break_ahead: !is_operating_day(today + Duration::days(1), holidays),
            overnight: OVERNIGHT_SHARE,
        };
        let looks = self.watch.look(&seen, &open, &Estimator(&self.est))?;
        for l in &looks {
            live.act(l, now).map_err(bad)?;
        }
        Ok(looks.len())
    }
}

/// The process's watcher. None until its first use; an Err (no model, say) is told once and tried again the next day.
static WATCH: Mutex<Option<Result<MasterWatch, NaiveDate>>> = Mutex::new(None);
/// Microseconds the last look took, for the data route.
static TOOK: AtomicI64 = AtomicI64::new(0);

/// Called after the books' own step has finished. Never fails: a problem is logged and the books go on.
#[allow(clippy::too_many_arguments)]
pub fn after_step(live: &LiveSims, now: &Dt, m1: &Bars, vx: Option<&Bars>, rows: &[HistoryBar], clock: Option<&dyn TauClock>, holidays: &Holidays, shared: Option<PathBuf>) {
    let (Some(clock), Some(shared), true) = (clock, shared, wanted()) else { return };
    let today = now.naive_local().date();
    let mut slot = WATCH.lock();
    if match slot.as_ref() {
        None => true,
        Some(Err(d)) => *d != today,
        Some(Ok(_)) => false,
    } {
        *slot = Some(MasterWatch::load(&log_path(&shared)).map_err(|e| {
            log::error!("master manager: not watching today: {e}");
            today
        }));
    }
    let Some(Ok(w)) = slot.as_mut() else { return };
    let t0 = std::time::Instant::now();
    match w.step(live, now, m1, vx, rows, clock, holidays) {
        Ok(0) => {}
        Ok(_) => TOOK.store(t0.elapsed().as_micros() as i64, Relaxed),
        Err(e) => log::error!("master manager: this look was not written: {e}"),
    }
}

fn sum(list: &[&Outcome]) -> Value {
    let total = |f: fn(&Outcome) -> f64| (list.iter().map(|o| f(o)).sum::<f64>() * 1000.0).round() / 1000.0 + 0.0;
    json!({
        "trades": list.len(),
        "today_r": total(|o| o.today_r),
        "manager_r": total(|o| o.manager_r),
        "changed": list.iter().filter(|o| !o.first.is_empty()).count(),
        "better": list.iter().filter(|o| o.manager_r > o.today_r + 1e-9).count(),
        "worse": list.iter().filter(|o| o.manager_r < o.today_r - 1e-9).count(),
    })
}

/// GET /data/master_manager: whether it watches, its last word on every open trade, and how the closed ones would have
/// ended with its advice, by book. `r` is the result over the planned risk.
pub fn view(shared: &Path) -> Value {
    let path = log_path(shared);
    let log = Log::read(&path);
    let at = |m: i64| from_minutes(m).format("%Y-%m-%d %H:%M").to_string();
    let open: Vec<Value> = log
        .looks
        .iter()
        .filter(|(id, _)| !log.ends.contains_key(id))
        .filter_map(|(id, l)| {
            let x = l.last()?;
            let acted: Vec<Value> = l
                .iter()
                .filter(|k| k.act != master::Act::Hold)
                .map(|k| json!({"at": at(k.minute), "says": Advice { act: k.act, chances: k.chances }.text(), "pnl": k.pnl}))
                .collect();
            Some(json!({
                "trade": id, "book": x.book, "at": at(x.minute), "pnl": x.pnl, "stop": x.floor, "target": x.goal, "risk": x.risk,
                "says": Advice { act: x.act, chances: x.chances }.text(),
                "chance_big_loss": x.chances[0], "chance_stop_30_min": x.chances[1], "chance_target": x.chances[2], "acted": acted,
            }))
        })
        .collect();
    // where the manager acts, its own trades can't show what it changed: those books compare with their copies instead
    let acting = wanted();
    let mut done = log.outcomes();
    done.retain(|o| !(acting && manager_profile(profile_of(&o.book))));
    let mut books: BTreeMap<&str, Vec<&Outcome>> = BTreeMap::new();
    for o in &done {
        books.entry(o.book.as_str()).or_default().push(o);
    }
    let mut recent: Vec<&Outcome> = done.iter().collect();
    recent.sort_by_key(|o| -o.minute);
    json!({
        "mode": if acting { "acts on Profile 6, watches the others" } else { "watch only" },
        "watching": acting,
        "changes_trades": acting,
        "looks": log.looks.values().map(Vec::len).sum::<usize>(),
        "last_look": log.looks.values().filter_map(|l| l.last()).map(|l| l.minute).max().map(at),
        "last_look_ms": TOOK.load(Relaxed) as f64 / 1000.0,
        "log_bytes": std::fs::metadata(&path).map(|m| m.len()).unwrap_or(0),
        "open": open,
        "closed": sum(&done.iter().collect::<Vec<_>>()),
        "books": books.iter().map(|(k, v)| (k.to_string(), sum(v))).collect::<serde_json::Map<_, _>>(),
        "recent": recent.iter().take(30).map(|o| json!({
            "trade": o.trade, "book": o.book, "closed": at(o.minute), "today_r": o.today_r, "manager_r": o.manager_r, "first_action": o.first,
        })).collect::<Vec<_>>(),
    })
}
