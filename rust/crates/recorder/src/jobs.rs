//! The jobs behind `optionselling-rs record <job>`. Each opens a row in `job_runs`, does its work, and closes the row
//! with how it went and what it used.

use std::collections::BTreeSet;
use std::io::BufRead;
use std::path::{Path, PathBuf};

use chrono::{Duration, NaiveDate, NaiveTime};
use dcore::clock::{date_iso, dt_iso_seconds, is_operating_day, now_local, parse_date, previous_operating_day, previous_trading_days, session_bounds, Dt};
use dcore::config::Settings;
use dcore::Holidays;
use feeds::feeds::{create_broker_feed, IndstocksOptions};
use rusqlite::Connection;
use serde_json::Value;

use crate::flow::{self, Chain};
use crate::harvest::{self, Desk};
use crate::net::{Fetch, Http};
use crate::quotes::{self, Refused, PACE};
use crate::{calendar, closes, cues, db, master, models, movers, plan, predlog, stock_algo, stocks, text, Res};

pub const JOBS: [&str; 13] = ["quotes", "movers", "flow", "cues", "closes", "calendar", "predictions", "stocks", "stock_algo", "plan", "benchmarks", "check", "log"];

/// The recorders stop adding to the disk below this: the desk needs the room more.
pub const MIN_FREE_MB: u64 = 700;

#[derive(Clone, Debug)]
pub struct Options {
    pub desk_db: String,
    /// strikes each side of the price
    pub strikes: usize,
    /// seconds between rounds of quotes
    pub every: i64,
    /// past trading days to fetch (flow), or to run the chart model over (predictions)
    pub backfill: usize,
    /// one round or one source now, whatever the hour
    pub now: bool,
    /// `log`: the file to read, "-" for the standard input
    pub file: Option<String>,
}

impl Default for Options {
    fn default() -> Self {
        Options { desk_db: String::new(), strikes: 5, every: 300, backfill: 0, now: false, file: None }
    }
}

/// What a job works with; tests give their own clock, sleep and transport.
pub struct Ctx<'a> {
    pub cfg: &'a Settings,
    pub o: Options,
    pub f: &'a dyn Fetch,
    pub clock: &'a dyn Fn() -> Dt,
    pub sleep: &'a dyn Fn(f64),
}

pub enum End {
    Ok(String),
    /// some of it worked
    Partly(String),
    /// nothing to do today
    Idle(String),
}

/// What a job of the session says when it starts after its last look.
const OVER: &str = "the session is over";

fn sleep(s: f64) {
    std::thread::sleep(std::time::Duration::from_secs_f64(s.max(0.0)));
}

/// Runs a job and returns the process's exit code.
pub fn main(job: &str, cfg: &Settings, o: Options) -> i32 {
    let http = Http::default();
    let clock = || now_local(cfg);
    let c = Ctx { cfg, o, f: &http, clock: &clock, sleep: &sleep };
    if job == "check" {
        return check(&c);
    }
    match run(job, &c) {
        Ok(text) => {
            println!("{text}");
            0
        }
        Err(e) => {
            eprintln!("{job}: {e}");
            1
        }
    }
}

/// Runs a job with its row in `job_runs`.
pub fn run(job: &str, c: &Ctx) -> Res<String> {
    let dir = c.dir();
    let mut d = db::open(&dir)?;
    let name = if job == "predictions" { format!("predictions {}", dcore::underlyings::active().key) } else { job.to_string() };
    let row = db::start_run(&d, &name, &c.at())?;
    let r = match job {
        "quotes" => quotes_job(c, &mut d, &row),
        "movers" => movers_job(c, &d, &row),
        "flow" => flow_job(c, &mut d, &row),
        "cues" => cues_job(c, &d),
        "closes" => closes_job(c),
        "calendar" => calendar_job(c, &mut d),
        "predictions" => predictions_job(c, &d),
        "stocks" => stocks_job(c, &row, &d),
        "stock_algo" => stock_algo_job(c, &row, &d),
        "plan" => plan_job(c),
        "benchmarks" => benchmarks_job(c),
        "log" => log_job(c),
        _ => Err(format!("no job called {job:?}; there are {}", JOBS.join(", "))),
    };
    let (status, detail) = match &r {
        Ok(End::Ok(t)) => ("ok", t.clone()),
        Ok(End::Idle(t)) => ("idle", t.clone()),
        Ok(End::Partly(t)) => ("partly", t.clone()),
        Err(e) => ("failed", e.clone()),
    };
    row.end(&d, &c.at(), status, &detail, c.f.used())?;
    r.map(|_| format!("{name}: {status}. {detail}"))
}

impl Ctx<'_> {
    pub fn dir(&self) -> PathBuf {
        db::folder(&self.o.desk_db)
    }
    fn now(&self) -> Dt {
        (self.clock)()
    }
    fn at(&self) -> String {
        dt_iso_seconds(&self.now())
    }
    fn desk_dir(&self) -> PathBuf {
        Path::new(&self.o.desk_db).parent().map(Path::to_path_buf).unwrap_or_default()
    }

    /// The desk's holiday list and the market calendar's (without either, weekends are still known).
    pub fn holidays(&self) -> Holidays {
        let mut h = dcore::calendar::current().map(|c| c.closed()).unwrap_or_default();
        if let Some(c) = db::open_read_only(Path::new(&self.o.desk_db)) {
            if let Ok(mut st) = c.prepare("SELECT day FROM events WHERE category = 'holiday'") {
                if let Ok(rows) = st.query_map([], |r| r.get::<_, String>(0)) {
                    h.extend(rows.flatten().filter_map(|d| parse_date(&d)));
                }
            }
        }
        h
    }

    /// Today's INDstocks token as the desk saved it, or why there is none.
    pub fn token(&self) -> Res<String> {
        let path = dcore::private_files::broker_file(&self.o.desk_db, "broker").ok_or("the desk has no broker file")?;
        let saved: Value = std::fs::read(&path)
            .map_err(|_| "no broker login is saved on this machine".to_string())
            .and_then(|b| serde_json::from_slice(&b).map_err(|_| "the broker file is not readable".to_string()))?;
        if saved["broker"] != "indstocks" {
            return Err("the desk is not connected to INDstocks".into());
        }
        let opts = IndstocksOptions {
            token_set_at: saved["token_set_at"].as_str().and_then(|t| dcore::clock::parse_dt(t, self.cfg)),
            auto_stream: false,
            ..Default::default()
        };
        let feed = create_broker_feed("indstocks", saved["credentials"].as_object(), self.cfg, opts).map_err(|e| e.to_string())?;
        let ind = feed.as_indstocks().ok_or("not an INDstocks login")?;
        match ind.token_status(Some(&self.now())) {
            "active" => Ok(ind.token()),
            s => Err(format!("today's INDstocks token is {s}")),
        }
    }

    fn room(&self) -> Res<()> {
        match quotes::free_mb(&self.dir()) {
            Some(mb) if mb < MIN_FREE_MB => Err(format!("only {mb} MB free on the disk, {MIN_FREE_MB} MB is kept for the desk")),
            _ => Ok(()),
        }
    }

    fn until(&self, t: Dt) {
        let s = (t - self.now()).num_milliseconds() as f64 / 1000.0;
        if s > 0.0 {
            (self.sleep)(s);
        }
    }
}

fn hm(h: u32, m: u32) -> NaiveTime {
    NaiveTime::from_hms_opt(h, m, 0).expect("a time")
}

/// Seconds after the five-minute mark each round starts, clear of the desk's own chain capture at the mark.
pub const OFFSET: i64 = 40;

/// The next morning's breakout plan from what is saved here, when no evening has written it. A fault in it is said and
/// leaves the job that asked for it alone.
fn plan_if_missing(c: &Ctx) -> Option<String> {
    match plan::ensure(&c.dir(), &c.holidays(), &c.now(), c.cfg) {
        Ok(said) => said,
        Err(e) => {
            log::warn!("{e}");
            Some(e)
        }
    }
}

fn plan_job(c: &Ctx) -> Res<End> {
    Ok(match plan::ensure(&c.dir(), &c.holidays(), &c.now(), c.cfg)? {
        Some(said) => End::Ok(said),
        None => End::Idle("the next morning has its breakout plan already, or no forecast is logged for it".into()),
    })
}

/// Why a job of the session has nothing to do now: a closed day, a session that is over, or a special one that opens
/// later (a later start of the timer takes it). Muhurat and other short sessions are recorded too.
fn no_session(c: &Ctx, today: NaiveDate) -> Option<String> {
    if !dcore::calendar::is_session_day(today, &c.holidays()) {
        return Some("no session today".into());
    }
    let (open, close) = session_bounds(today, c.cfg);
    if c.now() >= close + Duration::minutes(10) {
        Some(OVER.into())
    } else if open - c.now() > Duration::minutes(65) {
        Some(format!("the session opens at {}", open.format("%H:%M")))
    } else {
        None
    }
}

fn quotes_job(c: &Ctx, d: &mut Connection, row: &db::Run) -> Res<End> {
    let today = c.now().date_naive();
    if !c.o.now {
        if let Some(why) = no_session(c, today) {
            return Ok(End::Idle(why));
        }
    }
    c.room()?;
    plan_if_missing(c);
    let (dir, h) = (c.dir(), c.holidays());
    quotes::pack(&dir, Some(today))?;
    let (open, close) = session_bounds(today, c.cfg);
    if !c.o.now {
        c.until(open);
    }
    let mut m: Option<master::Master> = None;
    let (mut rounds, mut written, mut stocks, mut missed) = (0usize, 0usize, 0usize, 0usize);
    let mut last_error = String::new();
    loop {
        if !c.o.now {
            let now = c.now();
            let next = now + Duration::seconds(quotes::next_round(&(now - Duration::seconds(OFFSET)), c.o.every));
            if next >= close {
                break;
            }
            c.until(next);
        }
        let mut one = || -> Res<quotes::Round> {
            let token = c.token()?;
            if m.is_none() {
                m = Some(master::load(c.f, &token, today, &c.desk_dir(), &dir)?);
                (c.sleep)(PACE);
            }
            c.room()?;
            let mut out = quotes::open_day(&dir, today)?;
            let (now, mut own) = (c.now(), std::collections::HashMap::new());
            let got = quotes::round(c.f, &token, m.as_ref().expect("just loaded"), &now, c.o.strikes, &mut out, &mut own, c.sleep);
            // also when the options after them were refused: the stocks' own prices were read
            if let Err(e) = plan::follow(&dir, today, &now.format("%H:%M").to_string(), &own, &h) {
                log::warn!("breakout plan: {e}");
            }
            match got {
                Ok(r) => Ok(r),
                Err(e) => {
                    if let Refused::Busy(s) = &e {
                        (c.sleep)(*s);
                    }
                    Err(e.to_string())
                }
            }
        };
        match one() {
            Ok(r) => {
                (rounds, written, stocks) = (rounds + 1, written + r.written, stocks.max(r.stocks));
            }
            Err(e) => {
                missed += 1;
                if e != last_error {
                    log::warn!("quotes: {e}");
                }
                last_error = e;
            }
        }
        row.note(d, &format!("{rounds} rounds, {written} quotes of {stocks} stocks{}", if missed > 0 { format!("; {missed} rounds missed: {last_error}") } else { String::new() }));
        if c.o.now {
            break;
        }
    }
    let mut problems = vec![];
    if let (Some(m), false) = (&m, c.o.now) {
        // the day's prices, once the closing prices are in
        c.until(close + Duration::seconds(75));
        match c.token().map_err(Refused::Other).and_then(|t| quotes::save_stock_days(c.f, &t, m, today, d, c.sleep)) {
            Ok(_) => {}
            Err(e) => problems.push(format!("the stocks' day was not saved: {e}")),
        }
    }
    if rounds > 0 {
        let lots = m.iter().flat_map(|m| m.stocks.values()).map(|s| (s.symbol.clone(), s.lot)).collect();
        quotes::summarize(&dir, today, &lots, d)?;
        if !c.o.now {
            quotes::pack(&dir, None)?;
        }
    }
    if missed > 0 {
        problems.push(format!("{missed} rounds missed: {last_error}"));
    }
    let t = format!("{rounds} rounds, {written} quotes of {stocks} stocks");
    match (rounds, problems.is_empty()) {
        // the timer starts the job once more for a start that came while the day's run was still on
        (0, true) => Ok(End::Idle(OVER.into())),
        (0, _) => Err(problems.join("; ")),
        (_, true) => Ok(End::Ok(t)),
        _ => Ok(End::Partly(format!("{t}; {}", problems.join("; ")))),
    }
}

/// The live movers list: a round every two and a half minutes of the session, and the closing prices after it.
fn movers_job(c: &Ctx, d: &Connection, row: &db::Run) -> Res<End> {
    let today = c.now().date_naive();
    if !c.o.now {
        if let Some(why) = no_session(c, today) {
            return Ok(End::Idle(why));
        }
    }
    c.room()?;
    let dir = c.dir();
    let own = movers::open(&dir)?;
    let (open, close) = session_bounds(today, c.cfg);
    if !c.o.now {
        c.until(open);
    }
    let mut lists: Option<(Vec<master::Equity>, Vec<movers::Watch>)> = None;
    let load = |token: &str| -> Res<(Vec<master::Equity>, Vec<movers::Watch>)> {
        let listed = master::equities(&master::list_file(c.f, token, "equity", today, &c.desk_dir(), &dir)?)?;
        let fno = movers::fno_stocks(d);
        let w = movers::liquid(&own, &listed, &|s| fno.contains(s))?;
        if w.is_empty() {
            return Err("none of the liquid stocks is in the broker's list".into());
        }
        (c.sleep)(PACE);
        Ok((listed, w))
    };
    let wait = |e: Refused| {
        if let Refused::Busy(s) = &e {
            (c.sleep)(*s);
        }
        e.to_string()
    };
    let (mut rounds, mut stocks, mut rows, mut missed, mut last_error) = (0usize, 0usize, 0usize, 0usize, String::new());
    loop {
        if !c.o.now {
            let now = c.now();
            let next = now + Duration::seconds(quotes::next_round(&(now - Duration::seconds(movers::OFFSET)), movers::EVERY));
            if next >= close {
                break;
            }
            c.until(next);
        }
        let mut one = || -> Res<(usize, usize)> {
            let token = c.token()?;
            if lists.is_none() {
                lists = Some(load(&token)?);
            }
            let (_, w) = lists.as_ref().expect("just loaded");
            movers::round(c.f, &token, &own, w, &c.now(), c.sleep).map_err(wait)
        };
        match one() {
            Ok((s, n)) => (rounds, stocks, rows) = (rounds + 1, stocks.max(s), n),
            Err(e) => {
                missed += 1;
                if e != last_error {
                    log::warn!("movers: {e}");
                }
                last_error = e;
            }
        }
        row.note(d, &format!("{rounds} rounds of {stocks} stocks, {rows} up {:.0}% or more{}", movers::FLAG, if missed > 0 { format!("; {missed} rounds missed: {last_error}") } else { String::new() }));
        if c.o.now {
            break;
        }
    }
    let mut problems = vec![];
    // the closing prices, after the option quotes' own last read
    if !c.o.now && movers::began(&own, today) && !movers::closed(&own, today) {
        let mut why = String::new();
        for k in 0..3 {
            c.until(close + Duration::seconds(120 + 60 * k));
            let got = c.token().and_then(|token| {
                if lists.is_none() {
                    lists = Some(load(&token)?);
                }
                let (listed, w) = lists.as_ref().expect("just loaded");
                movers::close(c.f, &token, &own, listed, w, today, c.sleep).map_err(wait)
            });
            why = match got {
                Ok(_) => String::new(),
                Err(e) => e,
            };
            if why.is_empty() {
                break;
            }
        }
        if !why.is_empty() {
            problems.push(format!("the closing prices were not saved: {why}"));
        } else if rounds == 0 {
            return Ok(End::Ok("the closing prices, after a run that was cut short".into()));
        }
    }
    if missed > 0 {
        problems.push(format!("{missed} rounds missed: {last_error}"));
    }
    let t = format!("{rounds} rounds of {stocks} stocks, {rows} were up {:.0}% or more", movers::FLAG);
    match (rounds, problems.is_empty()) {
        (0, true) => Ok(End::Idle(OVER.into())),
        (0, _) => Err(problems.join("; ")),
        (_, true) => Ok(End::Ok(t)),
        _ => Ok(End::Partly(format!("{t}; {}", problems.join("; ")))),
    }
}

/// Saves a day from the exchanges' files. Err when NSE's is not there; Sensex failing is only reported.
fn nse_day(c: &Ctx, d: &mut Connection, day: NaiveDate) -> Res<(usize, Option<String>)> {
    let mut all = flow::fetch_nse(c.f, day)?;
    let mut why = None;
    match flow::fetch_bse_sensex(c.f, day) {
        Ok(x) => {
            all.insert("SENSEX".into(), x);
        }
        Err(e) => why = Some(format!("Sensex: {e}")),
    }
    let at = c.now();
    let tx = d.transaction().map_err(text)?;
    for (sym, chain) in &all {
        flow::save(&tx, day, sym, "nse", &flow::measure(day, chain, c.cfg), &at)?;
    }
    tx.commit().map_err(text)?;
    Ok((all.len(), why))
}

fn has_nse(d: &Connection, day: NaiveDate) -> bool {
    d.query_row("SELECT 1 FROM flow_days WHERE day = ? AND source = 'nse' LIMIT 1", [date_iso(day)], |_| Ok(())).is_ok()
}

fn has_participants(d: &Connection, day: NaiveDate) -> bool {
    d.query_row("SELECT 1 FROM participant_oi WHERE day = ? LIMIT 1", [date_iso(day)], |_| Ok(())).is_ok()
}

/// The indices' own names and ids for the broker's chain: (symbol, exchange, id).
fn index_chains() -> Vec<(&'static str, &'static str, String)> {
    dcore::underlyings::offered()
        .map(|u| (u.fo_symbol, if u.is_bse() { "BSE" } else { "NSE" }, u.index_code().rsplit('_').next().unwrap_or("").to_string()))
        .collect()
}

/// The day's flow from the broker's chains: the expiry the open interest sits in, and the next when it is close.
fn broker_day(c: &Ctx, d: &mut Connection, row: &db::Run, day: NaiveDate) -> Res<(usize, usize, String)> {
    let token = c.token()?;
    let m = master::load(c.f, &token, day, &c.desk_dir(), &c.dir())?;
    let mut list: Vec<(String, String)> = vec![]; // symbol, the query without the expiry
    let mut expiries: Vec<Vec<NaiveDate>> = vec![];
    for (sym, ex, id) in index_chains() {
        let e: Vec<NaiveDate> = m.indices.get(sym).cloned().unwrap_or_default();
        list.push((sym.into(), format!("exchange={ex}&segment=INDEX&underlying-scrip={id}")));
        expiries.push(e);
    }
    for s in m.stocks.values() {
        list.push((s.symbol.clone(), format!("exchange=NSE&segment=EQUITY&underlying-scrip={}", s.id)));
        expiries.push(s.expiries());
    }
    let (mut saved, mut failed, mut why, mut in_a_row) = (0, 0, String::new(), 0);
    let total = list.len();
    for ((sym, query), ex) in list.into_iter().zip(expiries) {
        // every expiry up to the first far enough for IV
        let far = ex.iter().position(|e| (*e - day).num_days() >= flow::IV_MIN_DAYS).unwrap_or(0);
        let mut chain = Chain { spot: f64::NAN, fut_oi: f64::NAN, fut_oi_chg: f64::NAN, ..Default::default() };
        let mut got = Ok(());
        for e in ex.iter().take(far + 1) {
            let path = format!("/market/option-chain?{query}&expiry={}&strike_count=50", date_iso(*e));
            (c.sleep)(PACE);
            got = match quotes::broker(c.f, &token, &path, 20.0) {
                Ok(b) => flow::add_broker_chain(&mut chain, &b, *e).map(|_| ()),
                Err(Refused::Busy(s)) => {
                    (c.sleep)(s);
                    quotes::broker(c.f, &token, &path, 20.0).map_err(|e| e.to_string()).and_then(|b| flow::add_broker_chain(&mut chain, &b, *e).map(|_| ()))
                }
                Err(Refused::Token) => return Err(Refused::Token.to_string()),
                Err(e) => Err(e.to_string()),
            };
            if got.is_err() {
                break;
            }
        }
        if ex.is_empty() {
            got = Err("no expiry in the instrument list".into());
        }
        match got {
            Ok(()) if !chain.lines.is_empty() => {
                flow::save(d, day, &sym, "broker", &flow::measure(day, &chain, c.cfg), &c.now())?;
                (saved, in_a_row) = (saved + 1, 0);
            }
            r => {
                (failed, in_a_row) = (failed + 1, in_a_row + 1);
                why = format!("{sym}: {}", r.err().unwrap_or_else(|| "an empty chain".into()));
                if in_a_row >= 10 {
                    return if saved > 0 { Ok((saved, failed, format!("stopped after 10 failures in a row, last {why}"))) } else { Err(why) };
                }
            }
        }
        if saved % 25 == 0 {
            row.note(d, &format!("{saved} of {total} underlyings from the broker"));
        }
    }
    Ok((saved, failed, why))
}

fn flow_job(c: &Ctx, d: &mut Connection, row: &db::Run) -> Res<End> {
    let (now, h) = (c.now(), c.holidays());
    let today = now.date_naive();
    c.room()?;
    let (mut said, mut bad) = (vec![], vec![]);
    let closed = now >= session_bounds(today, c.cfg).1;
    let has_session = is_operating_day(today, &h);
    // the last finished sessions still without the exchange's file: tonight's, and any this machine missed
    let last = if has_session && closed { today } else { previous_operating_day(today, &h) };
    let days = previous_trading_days(last, c.o.backfill.max(5), &h);
    let (mut filled, mut failures) = (0, 0);
    for day in days.into_iter().rev() {
        let mut asked = false;
        if !has_nse(d, day) {
            asked = true;
            match nse_day(c, d, day) {
                Ok((n, w)) => {
                    (filled, failures) = (filled + 1, 0);
                    if day == last {
                        said.push(format!("{day}: {n} underlyings from NSE"));
                    }
                    if let (Some(w), true) = (w, day == last) {
                        bad.push(w);
                    }
                }
                Err(e) => {
                    failures += 1;
                    // before evening tonight's file is simply not out yet
                    if day != today || now.time() >= hm(19, 0) {
                        bad.push(format!("NSE's F&O file of {day}: {e}"));
                    }
                }
            }
        }
        if !has_participants(d, day) {
            asked = true;
            if let Err(e) = flow::fetch_participants(c.f, day, d) {
                if day == last && (day != today || now.time() >= hm(19, 0)) {
                    bad.push(format!("participant positions of {day}: {e}"));
                }
            }
        }
        if failures >= 4 {
            bad.truncate(2);
            bad.push("gave up on NSE for now".into());
            break;
        }
        if asked {
            row.note(d, &format!("{filled} days from NSE, at {day}"));
            (c.sleep)(PACE);
        }
    }
    if filled > 1 {
        said.push(format!("{} earlier days filled in", filled - (!said.is_empty()) as usize));
    }
    // this afternoon's figures from the broker while the exchange's file is not out
    if has_session && closed && !has_nse(d, today) {
        match broker_day(c, d, row, today) {
            Ok((n, 0, _)) => said.push(format!("{n} underlyings from the broker")),
            Ok((n, k, w)) => {
                said.push(format!("{n} underlyings from the broker"));
                bad.push(format!("{k} without a chain, last {w}"));
            }
            Err(e) => bad.push(format!("the broker's chains: {e}")),
        }
    }
    finish(said, bad, "nothing new")
}

fn finish(said: Vec<String>, bad: Vec<String>, nothing: &str) -> Res<End> {
    match (said.is_empty(), bad.is_empty()) {
        (true, true) => Ok(End::Idle(nothing.into())),
        (true, false) => Err(bad.join("; ")),
        (false, true) => Ok(End::Ok(said.join("; "))),
        (false, false) => Ok(End::Partly(format!("{}. Missing: {}", said.join("; "), bad.join("; ")))),
    }
}

fn cues_job(c: &Ctx, d: &Connection) -> Res<End> {
    let now = c.now();
    if !c.o.now && !is_operating_day(now.date_naive(), &c.holidays()) {
        return Ok(End::Idle("no session today".into()));
    }
    let (got, bad) = cues::fetch_all(c.f);
    cues::save(d, &now, &got)?;
    let said = if got.is_empty() { vec![] } else { vec![format!("{} of {} cues", got.len(), cues::WORLD.len() + 1)] };
    finish(said, bad, "")
}

/// The other markets keep their own calendar, so this runs on India's holidays too.
fn closes_job(c: &Ctx) -> Res<End> {
    let (said, bad) = closes::update(c.f, &misc::day_rules::shared_dir(&c.o.desk_db), c.now().timestamp())?;
    finish(said, bad, "")
}

/// The F&O stocks' NSE symbols and BSE codes: from the instrument list when there is a token, else the symbols seen.
fn universe(c: &Ctx, d: &Connection) -> (Option<master::Master>, BTreeSet<String>) {
    let today = c.now().date_naive();
    let m = c.token().and_then(|t| master::load(c.f, &t, today, &c.desk_dir(), &c.dir())).ok();
    let mut known: BTreeSet<String> = m.iter().flat_map(|m| m.stocks.keys().cloned()).collect();
    if let Ok(mut st) = d.prepare("SELECT DISTINCT symbol FROM flow_days WHERE day >= date('now', '-40 days') UNION SELECT DISTINCT symbol FROM stock_days WHERE day >= date('now', '-40 days')") {
        if let Ok(rows) = st.query_map([], |r| r.get::<_, String>(0)) {
            known.extend(rows.flatten());
        }
    }
    for u in dcore::underlyings::all() {
        known.remove(u.fo_symbol);
    }
    (m, known)
}

fn calendar_job(c: &Ctx, d: &mut Connection) -> Res<End> {
    let (now, h) = (c.now(), c.holidays());
    let (mut said, mut bad) = (vec![], vec![]);
    said.extend(plan_if_missing(c));
    match calendar::fetch_ban(c.f, d, &now) {
        Ok((day, n)) => said.push(format!("{n} stocks banned on {day}")),
        Err(e) => bad.push(format!("ban list: {e}")),
    }
    let (m, known) = universe(c, d);
    if known.is_empty() {
        bad.push("results dates: the F&O stocks are not known yet (no token today and no earlier run)".into());
        return finish(said, bad, "");
    }
    let last = previous_operating_day(now.date_naive(), &h);
    let (got, why) = calendar::fetch_results(c.f, m.as_ref(), &known, last);
    bad.extend(why);
    for (source, list) in &got {
        let kept: Vec<calendar::Meeting> = list.iter().filter(|x| x.day >= now.date_naive() && known.contains(&x.symbol)).cloned().collect();
        calendar::save_results(d, source, &kept, &now, *source != "nse archive")?;
        said.push(format!("{} results dates from {source}", kept.len()));
    }
    // one source of dates is enough
    if !got.is_empty() && !said.is_empty() && bad.iter().all(|b| b.starts_with("results dates")) {
        said.append(&mut bad);
        return Ok(End::Ok(said.join("; ")));
    }
    finish(said, bad, "")
}

/// Logs and scores the predictions of the process's index, whose desk database is `--db`.
fn predictions_job(c: &Ctx, recorder: &Connection) -> Res<End> {
    let desk = db::open_read_only(Path::new(&c.o.desk_db)).ok_or_else(|| format!("no desk database at {}", c.o.desk_db))?;
    let u = dcore::underlyings::active();
    let mut l = predlog::open(&c.dir())?;
    let dk = Desk::read(&desk, c.cfg, u.fo_symbol, c.now())?;
    let chart = opening::chart_live::cached();
    let (mut t, mut bad) = harvest::all(&dk, &mut l, chart.as_deref(), c.o.backfill);
    // any index's run scores the stocks as well: whichever comes first after their day is saved
    let last: Option<NaiveDate> = recorder.query_row("SELECT MAX(day) FROM stock_days", [], |r| r.get::<_, Option<String>>(0)).ok().flatten().and_then(|d| parse_date(&d));
    if let Some(last) = last {
        match l.transaction().map_err(text).and_then(|tx| {
            let got = harvest::stock_moves(recorder, &tx, last, &dk.holidays, &c.at())?;
            tx.commit().map_err(text)?;
            Ok(got)
        }) {
            Ok(x) => t.add(x),
            Err(e) => bad.push(format!("stocks: {e}")),
        }
    }
    let said = format!("{} predictions logged, {} scored{}", t.logged, t.scored, if t.lost > 0 { format!(", {} without an outcome", t.lost) } else { String::new() });
    finish(vec![said], bad, "")
}

/// Runs the stock models on the last finished session, logs what they say and scores what they said before.
fn stocks_job(c: &Ctx, row: &db::Run, d: &Connection) -> Res<End> {
    let (now, h) = (c.now(), c.holidays());
    let today = now.date_naive();
    let closed = is_operating_day(today, &h) && now >= session_bounds(today, c.cfg).1;
    let day = if closed { today } else { previous_operating_day(today, &h) };
    let mut l = predlog::open(&c.dir())?;
    if stocks::logged(&l, day) && !c.o.now {
        let plan = plan_if_missing(c).map(|t| format!("; {t}")).unwrap_or_default();
        return Ok(End::Idle(format!("{day} is logged already{plan}")));
    }
    if !closed && is_operating_day(today, &h) && now >= session_bounds(today, c.cfg).0 {
        // the next session has begun: a forecast for it now would not be one
        return Ok(End::Idle("the session is on; it runs after the close".into()));
    }
    let token = c.token()?;
    let m = master::load(c.f, &token, today, &c.desk_dir(), &c.dir())?;
    let (names, nifty) = stocks::codes(&m);
    let mut codes: Vec<String> = vec![nifty.clone(), stocks::VIX.into()];
    codes.extend(names.values().cloned());
    row.note(d, &format!("reading {} stocks' candles", names.len()));
    let (mut got, bad) = stocks::fetch(c.f, &token, &codes, &now, c.cfg, c.sleep)?;
    for b in got.values_mut() {
        b.retain(|x| x.day <= day);
    }
    let (nifty, vix) = (got.remove(&nifty).unwrap_or_default(), got.remove(stocks::VIX).unwrap_or_default());
    let bars: std::collections::BTreeMap<String, Vec<_>> = names.iter().filter_map(|(s, code)| Some((s.clone(), got.remove(code)?))).collect();
    let at = c.at();
    let tx = l.transaction().map_err(text)?;
    let (scored, lost) = stocks::score(&tx, &bars, day, &at)?;
    let models = opening::stock_forecaster::Models::built_in()?;
    let made = stocks::evening(&bars, &nifty, &vix, day, &models).and_then(|e| Ok((stocks::log(&tx, &e, &models, &at)?, e)));
    tx.commit().map_err(text)?;
    let planned = breakout_plan(c, &bars, &nifty, day, made.as_ref().ok().map(|m| &m.1), &models);
    let mut said = vec![format!("{scored} earlier predictions scored{}", if lost > 0 { format!(", {lost} without an outcome") } else { String::new() })];
    let mut missing: Vec<String> = bad.into_iter().take(3).collect();
    match made {
        Ok((n, e)) => said.push(format!("{day}: {n} predictions for {} stocks, {} picks by the rule and {} by the learned ranking", e.all.len(), e.rule.len(), e.learned.len())),
        Err(e) => missing.push(e),
    }
    match planned {
        Ok(t) => said.push(t),
        Err(e) => missing.push(format!("breakout plan: {e}")),
    }
    finish(said, missing, "")
}

/// The day's end for the plans that run, and the next morning's.
fn breakout_plan(c: &Ctx, bars: &stocks::ByCode, nifty: &[quant::stock_picker::DailyBar], day: NaiveDate, e: Option<&stocks::Evening>, m: &opening::stock_forecaster::Models) -> Res<String> {
    let h = c.holidays();
    let mut d = plan::open(&c.dir())?;
    let tx = d.transaction().map_err(text)?;
    let ended = plan::settle(&tx, bars, day, &h)?;
    let n = match e {
        Some(e) if c.now() < session_bounds(dcore::clock::next_operating_day(day, &h), c.cfg).0 => plan::write(&tx, day, &plan::facts(e, bars, nifty, m), &h, &c.at())?,
        _ => None,
    };
    tx.commit().map_err(text)?;
    Ok(format!("breakout plan: {ended} moved on, {}", n.map_or("nothing new to write".into(), |n| format!("{n} stocks for the next morning"))))
}

/// The stock algo's day: candles before the open, then a look every minute or five until the close.
fn stock_algo_job(c: &Ctx, row: &db::Run, d: &Connection) -> Res<End> {
    let today = c.now().date_naive();
    let h = c.holidays();
    if let Some(why) = no_session(c, today) {
        return Ok(End::Idle(why));
    }
    let dir = c.dir();
    let mut own = stock_algo::book::open(&dir)?;
    let (_, close) = session_bounds(today, c.cfg);
    let models = stock_algo::maths::Models::built_in()?;
    let status = |own: &Connection, state: &str, message: &str| {
        stock_algo::book::set(own, "status", &serde_json::json!({"state": state, "message": message, "ts": c.now().timestamp(), "models": models.made()}))
    };
    status(&own, "waiting", "Reading the stocks' candles.")?;
    let mut morning: Option<stock_algo::Morning> = None;
    let (mut looks, mut missed, mut last_error) = (0usize, 0usize, String::new());
    loop {
        if c.now() >= close {
            break;
        }
        dcore::calendar::refresh();
        dcore::gaps::alive(&own, c.now().timestamp()).map_err(text)?;
        if morning.is_none() {
            let made = (|| {
                let token = c.token()?;
                let m = master::load(c.f, &token, today, &c.desk_dir(), &dir)?;
                let (codes, nifty) = stock_algo::candle_codes(&m);
                row.note(d, &format!("reading {} stocks' candles", m.stocks.len()));
                let (bars, _) = stocks::fetch(c.f, &token, &codes, &c.now(), c.cfg, c.sleep)?;
                let mut m = stock_algo::Morning::new(today, m, nifty, bars, stock_algo::last_evening(&dir, today), h.clone())?;
                m.banned = calendar::banned(d, today).unwrap_or_default().into_iter().collect();
                Ok::<_, String>(m)
            })();
            match made {
                Ok(m) => {
                    let without = if m.evening.is_empty() { " Last evening's forecasts are missing, so it decides nothing today." } else { "" };
                    status(&own, "running", &format!("Watching {} stocks.{without}", m.before.len()))?;
                    morning = Some(m);
                }
                Err(e) => {
                    status(&own, "no data", &e)?;
                    if c.o.now || c.now() + Duration::minutes(10) >= close {
                        return Err(e);
                    }
                    (c.sleep)(300.0);
                    continue;
                }
            }
        }
        let open = !stock_algo::book::trades(&own, "status = 'open'")?.is_empty();
        let mut decides = true;
        if !c.o.now {
            let Some((t, dec)) = stock_algo::next_look(&c.now(), open, c.cfg) else { break };
            decides = dec;
            c.until(t);
        }
        let m = morning.as_ref().expect("made above");
        let made = c.token().and_then(|token| {
            let calls = std::cell::Cell::new(0);
            let ask = |codes: &[&str]| {
                if calls.replace(calls.get() + 1) > 0 {
                    (c.sleep)(PACE);
                }
                quotes::fetch(c.f, &token, "full", codes)
            };
            let get = |path: &str| {
                (c.sleep)(PACE);
                quotes::broker(c.f, &token, path, 45.0).map_err(|e| e.to_string())
            };
            let read = |codes: &[String], days: &[NaiveDate]| stock_algo::gap::minutes(&get, codes, days, c.cfg);
            stock_algo::Algo { m, models: &models, db: &mut own, ask: &ask, minutes: Some((&read, c.cfg)) }.step(&c.now(), decides).map_err(|e| {
                if let Refused::Busy(s) = &e {
                    (c.sleep)(*s);
                }
                e.to_string()
            })
        });
        match made {
            Ok(t) => {
                looks += 1;
                status(&own, "running", "")?;
                if decides {
                    row.note(d, &format!("{looks} looks; last: {t}"));
                }
            }
            Err(e) => {
                missed += 1;
                if e != last_error {
                    log::warn!("stock_algo: {e}");
                    status(&own, "error", &e)?;
                }
                last_error = e;
            }
        }
        if c.o.now {
            break;
        }
    }
    status(&own, "waiting", "")?;
    let t = format!("{looks} looks at the stocks");
    match (looks, missed) {
        (0, _) if last_error.is_empty() => Ok(End::Idle(OVER.into())),
        (0, _) => Err(last_error),
        (_, 0) => Ok(End::Ok(t)),
        _ => Ok(End::Partly(format!("{t}, {missed} missed: {last_error}"))),
    }
}

/// The weekly check of the models whose predictions this machine holds.
fn benchmarks_job(c: &Ctx) -> Res<End> {
    match models::check_all(&c.dir(), &c.now())? {
        None => Ok(End::Idle("no prediction log on this machine yet".into())),
        Some(d) if d.checks == 0 => Ok(End::Idle("no scored predictions yet".into())),
        Some(d) => Ok(End::Ok(models::done_text(&d))),
    }
}

/// Adds predictions made outside the desk: one JSON object a line (see `Prediction::from_json`).
fn log_job(c: &Ctx) -> Res<End> {
    let file = c.o.file.clone().ok_or("--file is needed (- reads the standard input)")?;
    let input: Box<dyn BufRead> = if file == "-" {
        Box::new(std::io::BufReader::new(std::io::stdin()))
    } else {
        Box::new(std::io::BufReader::new(std::fs::File::open(&file).map_err(|e| format!("{file}: {e}"))?))
    };
    let mut l = predlog::open(&c.dir())?;
    let tx = l.transaction().map_err(text)?;
    let (mut n, mut there) = (0, 0);
    for (i, line) in input.lines().enumerate() {
        let line = line.map_err(text)?;
        if line.trim().is_empty() {
            continue;
        }
        // all of the file or none of it
        let p = serde_json::from_str(&line).map_err(text).and_then(|v| predlog::Prediction::from_json(&v)).map_err(|e| format!("line {}: {e}", i + 1))?;
        if predlog::log(&tx, &p)? { n += 1 } else { there += 1 }
    }
    tx.commit().map_err(text)?;
    Ok(End::Ok(format!("{n} predictions logged, {there} were there already")))
}

/// Asks every source once from this machine and says which answer. Saves nothing.
fn check(c: &Ctx) -> i32 {
    let (now, h) = (c.now(), c.holidays());
    let day = previous_operating_day(now.date_naive(), &h);
    let mut bad = 0;
    let mut say = |name: &str, r: Res<String>| match r {
        Ok(t) => println!("ok    {name}: {t}"),
        Err(e) => {
            bad += 1;
            println!("FAIL  {name}: {e}");
        }
    };
    println!("Sources asked from this machine on {}", c.at());
    let nse = Some("https://www.nseindia.com/");
    say("NSE F&O end-of-day file", flow::fetch_nse(c.f, day).map(|m| format!("{} underlyings on {day}", m.len())));
    say("BSE F&O end-of-day file (Sensex)", flow::fetch_bse_sensex(c.f, day).map(|m| format!("{} options on {day}", m.lines.len())));
    let url = flow::PARTICIPANT_URL.replace("{dmy}", &day.format("%d%m%Y").to_string());
    say(
        "NSE participant positions (FII, DII)",
        crate::net::page(c.f, &url, nse, 20.0).and_then(|b| flow::read_participants(&String::from_utf8_lossy(&b))).map(|(d, _)| format!("for {d}")),
    );
    say("NSE F&O ban list", crate::net::page(c.f, calendar::BAN_URL, nse, 20.0).and_then(|b| calendar::parse_ban(&String::from_utf8_lossy(&b))).map(|(d, v)| format!("{} stocks for {d}", v.len())));
    let (m, known) = (|| {
        let m = c.token().and_then(|t| master::load(c.f, &t, now.date_naive(), &c.desk_dir(), &std::env::temp_dir())).ok();
        let k = m.iter().flat_map(|m| m.stocks.keys().cloned()).collect::<BTreeSet<_>>();
        (m, k)
    })();
    let (got, why) = calendar::fetch_results(c.f, m.as_ref(), &known, day);
    for (s, v) in got {
        say(&format!("results dates from {s}"), Ok(if known.is_empty() { "answers".into() } else { format!("{} of F&O stocks", v.len()) }));
    }
    for w in why {
        let (name, e) = w.split_once(": ").unwrap_or(("results dates", &w));
        say(name, Err(e.into()));
    }
    let (got, why) = cues::fetch_all(c.f);
    for x in got {
        say(cues::label(&x.name), Ok(format!("{} from {}", x.value, x.source)));
    }
    for w in why {
        let (name, e) = w.split_once(": ").unwrap_or(("cue", &w));
        say(name, Err(e.into()));
    }
    match (c.token(), &m) {
        (Err(e), _) => say("INDstocks", Err(e)),
        (Ok(_), None) => say("INDstocks", Err("the instrument list did not load".into())),
        (Ok(t), Some(m)) => {
            say("INDstocks instrument list", Ok(format!("{} F&O stocks", m.stocks.len())));
            let codes: Vec<&str> = m.stocks.values().take(5).map(|s| s.code.as_str()).collect();
            say("INDstocks quotes", quotes::fetch(c.f, &t, "full", &codes).map(|q| format!("{} of {} asked", q.len(), codes.len())).map_err(|e| e.to_string()));
        }
    }
    let used = c.f.used();
    let (mb, cpu) = db::usage();
    println!("{} calls, {:.1} MB read, {mb} MB of memory at most, {cpu} s of processor", used.0, used.1 as f64 / 1e6);
    if let Some(free) = quotes::free_mb(&c.dir().parent().map(Path::to_path_buf).unwrap_or_default()) {
        println!("{free} MB free on the disk");
    }
    (bad > 0) as i32
}
