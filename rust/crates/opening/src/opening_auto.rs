//! The opening-price model on its own: inputs fetched, the whole chain predicted at 9:10, scored at 9:15
//! (opening_auto.py).
//!
//! Every trading day the desk server does this by itself (`OpeningAuto`, called from its background beat):
//! at 09:10 the inputs are fetched and every strike of every expiry the broker gives (up to AUTO_EXPIRIES) is
//! predicted, one logged run per expiry, all in one batch; from 09:15:20 the first trades are read and the
//! batch is scored.
//!
//! Rust shape: the Python functions that take both `conn` and `store` take the store alone here (its
//! connection is behind a lock that the store's own methods take too), and the duck-typed feed and desk are
//! the traits `LiveFeed` and `OpeningDesk`.

use crate::opening::{
    contract_tag, ensure_log_schema, log_run, naive_dt, parse_tag, predict_open, regular_open_spec, score_run,
    summarize, Book, OpeningParams,
};
use crate::util::{fmt, PyErr, PyResult};
use chrono::{Duration, NaiveDate, NaiveDateTime, NaiveTime};
use dcore::clock::{date_iso, dt_iso_seconds, is_operating_day, localize, naive_iso, now_local, previous_operating_day, Dt};
use dcore::model::{ChainFrame, Kind};
use dcore::pyjson::py_dumps;
use dcore::Settings;
use indexmap::IndexMap;
use parking_lot::{Mutex, ReentrantMutex};
use rusqlite::{params, Connection, OptionalExtension};
use serde_json::{json, Map, Value};
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::sync::Arc;
use store::history_days::{BrokerGet, IndstocksHistory};
use store::telemetry::{TelemetryStore, CAPTURE_KINDS};

fn hms(h: u32, m: u32, s: u32) -> NaiveTime {
    NaiveTime::from_hms_opt(h, m, s).unwrap()
}

/// Predict from here ...
pub fn auto_at() -> NaiveTime {
    hms(9, 10, 0)
}
/// ... until here (after that it would not be a prediction).
pub fn auto_last() -> NaiveTime {
    hms(9, 14, 30)
}
/// "Fetch again" on the page works from here, when the exchange starts to match pre-open orders ...
pub fn fetch_from() -> NaiveTime {
    hms(9, 0, 0)
}
/// The first trades are in the live chain from about here.
pub fn score_at() -> NaiveTime {
    hms(9, 15, 20)
}
/// The 09:15 one-minute candles are whole from here. Reading them all takes minutes at the login's pace of calls
/// (`feeds::pace`): begun earlier, the first ones asked for, the nearest expiry's, are not there yet while the later
/// ones are, and the day would be saved without the nearest expiry.
pub fn candles_from() -> NaiveTime {
    hms(9, 16, 5)
}
/// Give up scoring from the live chain after this.
pub fn score_last() -> NaiveTime {
    hms(9, 45, 0)
}
/// Until then a missing 09:15 candle means "not in yet", not "no trades".
pub fn candle_wait() -> NaiveTime {
    hms(9, 20, 0)
}
/// How many expiries to fetch from the broker.
pub const AUTO_EXPIRIES: i64 = 6;
/// Monte-Carlo paths per contract for the band (whole chains).
pub const AUTO_MC: usize = 1500;
pub const RETRY_SECONDS: f64 = 60.0;
pub const CANDLE_SOURCE: &str = "first trades: 09:15 one-minute candles (broker)";
/// Unscored (or chain-scored) batches this recent are scored from candles.
pub const CATCH_UP_DAYS: i64 = 7;
pub const GIVE_UP_TRIES: i64 = 3;
/// `opening_batches.source` of a forecast made by "Fetch again". The day's score is for the newest forecast made before
/// the open, whichever of the two made it; the ones it replaced are kept but never scored.
pub const AGAIN: &str = "again";
/// SQL: batch `b` was replaced by a later forecast made before the same open.
pub const REPLACED: &str = "(b.source IN ('auto', 'again') AND EXISTS (SELECT 1 FROM opening_batches n WHERE n.open_time = b.open_time \
    AND n.batch_id > b.batch_id AND n.source IN ('auto', 'again') AND n.made_at < n.open_time))";

/// First prints by expiry: "25000CE" -> price.
pub type Prints = IndexMap<NaiveDate, IndexMap<String, f64>>;

/// The live broker feed as this module uses it (the Python feed is duck-typed).
pub trait LiveFeed: Send + Sync {
    /// The broker's chain now.
    fn fetch_frame(&self, now: &Dt) -> PyResult<ChainFrame>;
    /// `feed.expiries` when it is an int (how many expiries a fetch asks for), else None.
    fn expiries(&self) -> Option<i64> {
        None
    }
    fn set_expiries(&self, _n: i64) {}
    /// `feed._fut_id`: the futures contract's id.
    fn fut_id(&self) -> Option<String> {
        None
    }
    /// `feed.fetch_quote(code)`; None when the feed has no such method.
    fn fetch_quote(&self, _code: &str) -> Option<PyResult<Value>> {
        None
    }
    /// The INDstocks history endpoints (`feed._get`), when the feed has them.
    fn broker(&self) -> Option<&dyn BrokerGet> {
        None
    }
}

/// Everything the model needs for the next open, and where each part came from.
#[derive(Clone, Debug, PartialEq)]
pub struct OpenInputs {
    pub open_date: NaiveDate,
    pub ref_time: NaiveDateTime,
    pub fut_close: f64,
    pub fut_preopen: f64,
    pub vix_ref: Option<f64>,
    pub vix_now: Option<f64>,
    /// expiry -> (calls, puts) previous closes
    pub books: BTreeMap<NaiveDate, (Book, Book)>,
    pub sources: IndexMap<String, String>,
    pub warnings: Vec<String>,
}

fn opt(x: Option<f64>) -> Value {
    x.map(|v| json!(v)).unwrap_or(Value::Null)
}

impl OpenInputs {
    pub fn describe(&self) -> Value {
        let mut sources = Map::new();
        for (k, v) in &self.sources {
            sources.insert(k.clone(), json!(v));
        }
        json!({
            "open_date": date_iso(self.open_date), "ref_time": naive_iso(&self.ref_time),
            "fut_close": self.fut_close, "fut_preopen": self.fut_preopen, "vix_ref": opt(self.vix_ref),
            "vix_now": opt(self.vix_now), "expiries": self.books.keys().map(|e| date_iso(*e)).collect::<Vec<_>>(),
            "contracts": self.books.values().map(|(c, p)| c.len() + p.len()).sum::<usize>(),
            "sources": sources, "warnings": self.warnings,
        })
    }
}

fn fin(x: f64) -> Option<f64> {
    if x.is_finite() && x > 0.0 {
        Some(x)
    } else {
        None
    }
}

fn fin_value(v: Option<&Value>) -> Option<f64> {
    let x = match v? {
        Value::Bool(b) => *b as i64 as f64,
        other => misc::util::py_float(other)?,
    };
    fin(x)
}

/// The last snapshot stored before the day of the open (the previous session's close). With real_only,
/// demo (synthetic) history is skipped: its prices must never meet a real pre-open price.
pub fn previous_close_frame(store: &TelemetryStore, open_date: NaiveDate, cfg: &Settings, real_only: bool) -> PyResult<Option<ChainFrame>> {
    let start = dcore::clock::localize_naive((open_date - Duration::days(10)).and_time(NaiveTime::MIN), cfg);
    let end = dcore::clock::localize_naive(open_date.and_time(NaiveTime::MIN), cfg);
    let mut caps = store.captures_between(&start, &end, &CAPTURE_KINDS)?;
    if real_only && !caps.is_empty() {
        let ids: Vec<i64> = caps.iter().map(|c| c.capture_id).collect();
        let real: BTreeSet<i64> = {
            let conn = store.conn();
            let marks = vec!["?"; ids.len()].join(",");
            let mut st = conn.prepare(&format!(
                "SELECT capture_id FROM snapshots WHERE capture_id IN ({marks}) AND COALESCE(source, '') != 'synthetic'"
            ))?;
            let rows = st.query_map(rusqlite::params_from_iter(ids.iter()), |r| r.get::<_, i64>(0))?;
            rows.collect::<rusqlite::Result<_>>()?
        };
        caps.retain(|c| real.contains(&c.capture_id));
    }
    match caps.last() {
        Some(c) => Ok(Some(store.load_frame(c.capture_id)?)),
        None => Ok(None),
    }
}

/// The broker's chain, asking for more expiries than the desk usually shows.
pub fn fetch_live(feed: &dyn LiveFeed, now: &Dt, expiries: i64) -> PyResult<ChainFrame> {
    let before = feed.expiries();
    if let Some(b) = before {
        if b < expiries {
            feed.set_expiries(expiries);
        }
    }
    let out = feed.fetch_frame(now);
    if let Some(b) = before {
        feed.set_expiries(b);
    }
    out
}

fn book(frame: &ChainFrame, expiry: NaiveDate, kind: Kind) -> Book {
    let mut out = Book::new();
    for r in frame.rows_for(expiry, Some(kind)) {
        let px = if r.ltp.is_finite() && r.ltp > 0.0 { r.ltp } else { r.mid() };
        if px.is_finite() && px >= 0.05 {
            out.insert(r.strike, px);
        }
    }
    out
}

/// The broker's code of a futures contract of `u`: NFO_<id>, or BFO_<id> for an index whose options trade on BSE.
pub fn futures_code(u: &dcore::underlyings::Underlying, fut_id: &str) -> String {
    format!("{}_{fut_id}", u.fo_prefix())
}

fn futures_prev_close(feed: &dyn LiveFeed) -> Option<f64> {
    let fut_id = feed.fut_id().filter(|s| !s.is_empty())?;
    // BFO_ for Sensex (BSE): with NFO_ Sensex never had a previous close ("no futures close" at 9:10)
    match feed.fetch_quote(&futures_code(dcore::underlyings::active(), &fut_id))? {
        Ok(q) => fin_value(q.get("prev_close")),
        Err(_) => None,
    }
}

/// Typed-in values for `gather_inputs`: they win over fetched ones.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Typed {
    pub fut_preopen: Option<f64>,
    pub fut_close: Option<f64>,
    pub vix_now: Option<f64>,
}

/// Everything the model needs for the next open, fetched; typed values win (expiries default AUTO_EXPIRIES).
#[allow(clippy::too_many_arguments)]
pub fn gather_inputs(
    store: &TelemetryStore,
    feed: Option<&dyn LiveFeed>,
    now: &Dt,
    open_date: Option<NaiveDate>,
    cfg: &Settings,
    typed: Typed,
    expiries: i64,
    live: Option<ChainFrame>,
) -> PyResult<OpenInputs> {
    let now = localize(*now, cfg);
    let wall = now.naive_local();
    let holidays = store.holidays()?;
    let open_date = match open_date {
        Some(d) => d,
        None => {
            let mut d = wall.date();
            if wall.time() >= cfg.market_open || !is_operating_day(d, &holidays) {
                d += Duration::days(1);
                while !is_operating_day(d, &holidays) {
                    d += Duration::days(1);
                }
            }
            d
        }
    };
    let mut sources: IndexMap<String, String> = IndexMap::new();
    let mut warnings: Vec<String> = vec![];

    let mut live = live;
    if live.is_none() {
        if let Some(f) = feed {
            match fetch_live(f, &now, expiries) {
                Ok(fr) => live = Some(fr),
                Err(err) => warnings.push(format!("live chain not fetched: {}", err.described())),
            }
        }
    }
    let real_live = matches!(&live, Some(l) if l.source != "synthetic");
    let close = previous_close_frame(store, open_date, cfg, real_live)?;
    if real_live && close.is_none() && previous_close_frame(store, open_date, cfg, false)?.is_some() {
        warnings.push(
            "the stored history before this open is demo (synthetic) data, so it is not used: \
             previous closes come from the live chain"
                .into(),
        );
    }

    // Futures. On the morning of the open the broker's live price is the pre-open price and its "previous
    // close" is the last session's close. Any earlier (the evening before), the live price IS the last close.
    let preopen_phase = wall.date() == open_date && wall.time() < cfg.market_open;
    let live_fut = live.as_ref().and_then(|l| fin(l.futures));
    let fut_close: f64 = if let Some(f) = typed.fut_close {
        sources.insert("fut_close".into(), "typed in".into());
        f
    } else if let Some((f, c)) = close.as_ref().and_then(|c| fin(c.futures).map(|f| (f, c))) {
        sources.insert("fut_close".into(), format!("stored snapshot {}", c.ts.format("%d %b %H:%M")));
        f
    } else if let (false, Some(f), Some(l)) = (preopen_phase, live_fut, live.as_ref()) {
        sources.insert("fut_close".into(), format!("live futures at {} (the last close)", l.ts.format("%d %b %H:%M")));
        f
    } else {
        match feed.and_then(futures_prev_close) {
            Some(f) => {
                sources.insert("fut_close".into(), "broker's previous close".into());
                f
            }
            None => {
                return Err(PyErr::value(
                    "no futures close: the desk has no snapshot of the previous session; type it in",
                ))
            }
        }
    };
    let fut_preopen: f64 = if let Some(f) = typed.fut_preopen {
        sources.insert("fut_preopen".into(), "typed in".into());
        f
    } else if let (true, Some(f), Some(l)) = (preopen_phase, live_fut, live.as_ref()) {
        sources.insert("fut_preopen".into(), format!("live futures at {}", l.ts.format("%H:%M:%S")));
        if wall.time() < hms(9, 8, 0) {
            warnings.push("before 9:08 the pre-open price is not settled yet: the 9:10 run will use the settled one".into());
        }
        f
    } else if !preopen_phase {
        return Err(PyErr::value(format!(
            "no futures pre-open price yet: it is known from about 9:08 on {}. \
             The desk predicts by itself at 9:10, or type a price to try the model now",
            open_date.format("%d %b")
        )));
    } else {
        return Err(PyErr::value("no futures pre-open price: connect the live broker (Settings) or type it in"));
    };
    if (fut_preopen - fut_close).abs() < 1e-9
        && sources.get("fut_preopen").map(String::as_str) != Some("typed in")
        && wall.time() >= hms(9, 8, 0)
    {
        warnings.push(
            "the futures price has not moved from the close: the broker may not show the \
             pre-open price yet, so the model assumes no gap"
                .into(),
        );
    }

    // Previous closes of every contract, expiry by expiry.
    let mut books: BTreeMap<NaiveDate, (Book, Book)> = BTreeMap::new();
    for (frame, label) in [(close.as_ref(), "stored snapshot"), (live.as_ref(), "live chain (previous session's prices)")] {
        let frame = match frame {
            Some(f) => f,
            None => continue,
        };
        for expiry in frame.expiries() {
            if expiry < open_date || books.contains_key(&expiry) {
                continue;
            }
            let (ce, pe) = (book(frame, expiry, Kind::Upper), book(frame, expiry, Kind::Lower));
            if ce.keys().any(|k| pe.contains(k)) {
                books.insert(expiry, (ce, pe));
                sources.insert(format!("closes {}", date_iso(expiry)), label.into());
            }
        }
    }
    let keep = expiries.max(1) as usize;
    let books: BTreeMap<NaiveDate, (Book, Book)> = books.into_iter().take(keep).collect();
    if books.is_empty() {
        return Err(PyErr::value(
            "no previous option prices for any expiry: run the data logger, or connect the live broker",
        ));
    }

    let ref_time = match &close {
        Some(c) => c.ts.naive_local(),
        None => {
            let prev = previous_operating_day(open_date, &holidays);
            warnings.push("no stored close snapshot: the previous session's close time is assumed".into());
            prev.and_time(cfg.market_close)
        }
    };
    let mut vix_ref = close.as_ref().and_then(|c| fin(c.vix));
    if vix_ref.is_none() {
        if let Some(l) = &live {
            vix_ref = fin(l.vix);
        }
    }
    sources.insert(
        "vix".into(),
        format!("previous close{}", if typed.vix_now.is_some() { "; live VIX typed in" } else { " (VIX starts at 9:15)" }),
    );
    Ok(OpenInputs {
        open_date,
        ref_time,
        fut_close,
        fut_preopen,
        vix_ref,
        vix_now: typed.vix_now,
        books,
        sources,
        warnings,
    })
}

/// Predict every contract of every expiry; one logged run per expiry, in one batch (source "auto" or
/// "manual"; n_mc default AUTO_MC).
pub fn predict_batch(
    store: &TelemetryStore,
    inputs: &mut OpenInputs,
    made_at: &Dt,
    source: &str,
    params: &OpeningParams,
    cfg: &Settings,
    n_mc: usize,
) -> PyResult<Value> {
    {
        let conn = store.conn();
        ensure_log_schema(&conn)?;
    }
    let holidays = store.holidays()?;
    let closes = crate::opening::recent_closes(store, inputs.open_date)?;
    let made_wall = made_at.naive_local();
    let made = made_wall.format("%Y-%m-%dT%H:%M:%S").to_string();
    let open_time = inputs.open_date.and_time(cfg.market_open);
    let batch_id = {
        let conn = store.conn();
        conn.execute(
            "INSERT INTO opening_batches (made_at, open_time, source, inputs) VALUES (?, ?, ?, ?)",
            params![made, naive_iso(&open_time), source, py_dumps(&inputs.describe(), None)],
        )?;
        conn.last_insert_rowid()
    };
    let mut out = vec![];
    let books: Vec<(NaiveDate, Book, Book)> = inputs.books.iter().map(|(e, (c, p))| (*e, c.clone(), p.clone())).collect();
    for (expiry, ce, pe) in books {
        let made_spec = regular_open_spec(
            inputs.open_date,
            expiry,
            inputs.ref_time,
            inputs.fut_close,
            inputs.fut_preopen,
            ce,
            pe,
            inputs.vix_ref,
            inputs.vix_now,
            &holidays,
            closes.clone(),
            cfg,
            Some(format!("{}-open-{}", date_iso(inputs.open_date), date_iso(expiry))),
        )
        .and_then(|spec| predict_open(&spec, params, n_mc).map(|p| (spec, p)));
        let (spec, preds) = match made_spec {
            Ok(x) => x,
            Err(err) => {
                inputs.warnings.push(format!("{}: not predicted ({})", date_iso(expiry), err.described()));
                continue;
            }
        };
        let run_id = log_run(&store.conn(), &spec, &preds, params, naive_dt(made_at), Some(batch_id))?;
        out.push(json!({"run_id": run_id, "expiry": date_iso(expiry), "contracts": preds.len()}));
    }
    store.conn().execute(
        "UPDATE opening_batches SET inputs = ? WHERE batch_id = ?",
        params![py_dumps(&inputs.describe(), None), batch_id],
    )?;
    Ok(json!({"batch_id": batch_id, "made_at": made, "open_time": naive_iso(&open_time), "runs": out,
              "late": made_wall >= open_time, "inputs": inputs.describe()}))
}

/// Last traded prices by expiry. When the broker reports volume, only contracts that have traded today count:
/// an untraded contract still shows the previous close, which is not a first print.
pub fn prints_from_frame(frame: &ChainFrame) -> Prints {
    let traded_only = frame.rows.iter().any(|r| r.volume > 0.0);
    let mut out = Prints::new();
    for r in &frame.rows {
        if r.ltp.is_finite() && r.ltp > 0.0 && (r.volume > 0.0 || !traded_only) {
            out.entry(r.expiry).or_default().insert(contract_tag(r.strike, r.kind), r.ltp);
        }
    }
    out
}

/// First trades from the logger's first snapshot within `within_minutes` of the open (default 3).
pub fn first_prints_by_expiry(store: &TelemetryStore, open_date: NaiveDate, cfg: &Settings, within_minutes: f64) -> PyResult<(Prints, String)> {
    let open_dt = dcore::clock::combine(open_date, cfg.market_open, cfg);
    let end = open_dt + Duration::microseconds((within_minutes * 60e6).round() as i64);
    let caps = store.captures_between(&open_dt, &end, &CAPTURE_KINDS)?;
    let first = match caps.first() {
        Some(c) => c,
        None => return Ok((Prints::new(), String::new())),
    };
    let frame = store.load_frame(first.capture_id)?;
    Ok((prints_from_frame(&frame), format!("stored snapshot {}", frame.ts.format("%H:%M:%S"))))
}

/// The contracts a batch predicted, by expiry.
pub fn wanted_contracts(conn: &Connection, batch_id: i64) -> PyResult<BTreeMap<NaiveDate, BTreeSet<String>>> {
    let mut out: BTreeMap<NaiveDate, BTreeSet<String>> = BTreeMap::new();
    let mut st = conn.prepare(
        "SELECT r.expiry, p.contract FROM opening_runs r JOIN opening_predictions p USING (run_id) WHERE r.batch_id = ?",
    )?;
    let rows = st.query_map([batch_id], |r| Ok((r.get::<_, Option<String>>(0)?, r.get::<_, String>(1)?)))?;
    for row in rows {
        let (expiry, tag) = row?;
        if let Some(e) = expiry.filter(|e| !e.is_empty()) {
            let d = dcore::clock::parse_date(&e).ok_or_else(|| PyErr::value(format!("Invalid isoformat string: '{e}'")))?;
            out.entry(d).or_default().insert(tag);
        }
    }
    Ok(out)
}

fn hist_err(e: String) -> PyErr {
    PyErr::new("RuntimeError", e)
}

fn value_f(v: Option<&Value>) -> f64 {
    match v {
        Some(x) if dcore::pyjson::truthy(x) => misc::util::py_float(x).unwrap_or(f64::NAN),
        _ => 0.0,
    }
}

/// Each contract's first trade: the open of its 09:15 one-minute candle, from the broker's history (works any
/// time after the open, unlike the live chain, which shows later prices). A contract without a 09:15 candle
/// with volume did not trade in the first minute and is left out.
pub fn prints_from_candles(
    feed: &dyn BrokerGet,
    open_date: NaiveDate,
    wanted: &BTreeMap<NaiveDate, BTreeSet<String>>,
    cfg: &Settings,
    today: Option<NaiveDate>,
) -> PyResult<Prints> {
    let hist = IndstocksHistory::new(feed, cfg);
    let today = today.unwrap_or_else(|| now_local(cfg).date_naive());
    let first = dcore::clock::combine(open_date, cfg.market_open, cfg).timestamp();
    let mut out = Prints::new();
    for (expiry, tags) in wanted {
        let codes = hist.contracts_for(*expiry, today, dcore::underlyings::active().fo_symbol).map_err(hist_err)?;
        let mut need: BTreeMap<String, String> = BTreeMap::new();
        for tag in tags {
            let (strike, kind) = parse_tag(tag)?;
            if let Some((_, code)) = codes.get(&(store::telemetry::skey(strike), kind)) {
                if !code.is_empty() {
                    need.insert(code.clone(), tag.clone());
                }
            }
        }
        if need.is_empty() {
            continue;
        }
        let list: Vec<String> = need.keys().cloned().collect();
        let got = if *expiry < today {
            hist.expired_candles(&list, open_date, 1)
        } else {
            hist.candles(&list, open_date, 1)
        }
        .map_err(hist_err)?;
        for (code, rows) in got {
            let bar = rows.iter().find(|r| {
                let ts = match r.get("ts") {
                    Some(v) if dcore::pyjson::truthy(v) => v.as_i64().or_else(|| v.as_f64().map(|x| x as i64)).unwrap_or(0),
                    _ => 0,
                };
                ts == first
            });
            if let Some(bar) = bar {
                if value_f(bar.get("v")) > 0.0 && value_f(bar.get("o")) > 0.0 {
                    if let Some(tag) = need.get(&code) {
                        out.entry(*expiry).or_default().insert(tag.clone(), value_f(bar.get("o")));
                    }
                }
            }
        }
    }
    Ok(out)
}

/// Whether the broker feed has the INDstocks history endpoints (the 09:15 candles).
pub fn has_candles(feed: Option<&dyn LiveFeed>) -> bool {
    matches!(feed, Some(f) if f.broker().is_some())
}

/// A batch to score from candles.
#[derive(Clone, Debug, PartialEq)]
pub struct PendingScore {
    pub batch_id: i64,
    pub open_time: NaiveDateTime,
    pub source: String,
    pub scored: bool,
}

impl PendingScore {
    pub fn to_json(&self) -> Value {
        json!({"batch_id": self.batch_id, "open_time": naive_iso(&self.open_time), "source": self.source, "scored": self.scored})
    }
}

/// Whether a batch's nearest expiry has no first trade saved. It trades in the first minute of every open, so a scored
/// batch without them was read too early.
pub fn nearest_missing(conn: &Connection, batch_id: i64) -> PyResult<bool> {
    let run: Option<i64> = conn
        .query_row("SELECT run_id FROM opening_runs WHERE batch_id = ? AND expiry IS NOT NULL ORDER BY expiry LIMIT 1", [batch_id], |r| r.get(0))
        .optional()?;
    let Some(run) = run else { return Ok(false) };
    Ok(conn.query_row("SELECT NOT EXISTS (SELECT 1 FROM opening_predictions WHERE run_id = ? AND actual IS NOT NULL)", [run], |r| r.get(0))?)
}

/// Batches to score from candles: opens of the last `days` days (today's from SCORE_AT on) that were never
/// scored, were scored from a chain rather than the 09:15 candles, or miss their nearest expiry. Automatic runs first,
/// oldest first.
pub fn pending_scores(conn: &Connection, now: &Dt, days: i64) -> PyResult<Vec<PendingScore>> {
    let wall = now.naive_local();
    let since = naive_iso(&(wall.date() - Duration::days(days)).and_time(NaiveTime::MIN));
    let mut st = conn.prepare(&format!(
        "SELECT batch_id, open_time, source, scored_at, score_source FROM opening_batches b \
         WHERE open_time >= ? AND NOT {REPLACED} ORDER BY open_time, source != 'auto', batch_id"
    ))?;
    let rows = st.query_map([since], |r| {
        Ok((r.get::<_, i64>(0)?, r.get::<_, String>(1)?, r.get::<_, String>(2)?, r.get::<_, Option<String>>(3)?, r.get::<_, Option<String>>(4)?))
    })?;
    let mut out = vec![];
    for row in rows {
        let (batch_id, open_time, source, scored_at, score_source) = row?;
        let ot = crate::opening::naive_text(&open_time)?;
        if (ot.date() == wall.date() && wall.time() < score_at()) || ot.date() > wall.date() {
            continue;
        }
        if scored_at.is_none() || score_source.as_deref() != Some(CANDLE_SOURCE) || nearest_missing(conn, batch_id)? {
            out.push(PendingScore { batch_id, open_time: ot, source, scored: scored_at.is_some() });
        }
    }
    Ok(out)
}

/// The runs of a batch, by expiry: {"run_id", "expiry"}.
pub fn batch_runs(conn: &Connection, batch_id: i64) -> PyResult<Vec<Value>> {
    let mut st = conn.prepare("SELECT run_id, expiry FROM opening_runs WHERE batch_id = ? ORDER BY expiry")?;
    let rows = st.query_map([batch_id], |r| Ok((r.get::<_, i64>(0)?, r.get::<_, Option<String>>(1)?)))?;
    let mut out = vec![];
    for row in rows {
        let (run_id, expiry) = row?;
        out.push(json!({"run_id": run_id, "expiry": expiry}));
    }
    Ok(out)
}

/// Store the first prints for every run of a batch; per-expiry and overall summaries (scored_at None: now).
pub fn score_batch(conn: &Connection, batch_id: i64, prints: &Prints, source: &str, scored_at: Option<NaiveDateTime>) -> PyResult<Value> {
    let mut per = vec![];
    let mut allp = vec![];
    let empty = IndexMap::new();
    for run in batch_runs(conn, batch_id)? {
        let expiry = match run["expiry"].as_str().filter(|s| !s.is_empty()) {
            Some(e) => Some(dcore::clock::parse_date(e).ok_or_else(|| PyErr::value(format!("Invalid isoformat string: '{e}'")))?),
            None => None,
        };
        let got = expiry.and_then(|e| prints.get(&e)).unwrap_or(&empty);
        let run_id = run["run_id"].as_i64().unwrap_or(0);
        if got.is_empty() {
            per.push(json!({"expiry": run["expiry"], "run_id": run_id, "summary": {"scored": 0}}));
            continue;
        }
        let preds = score_run(conn, run_id, got, source)?;
        let summary = summarize(&preds);
        allp.extend(preds);
        per.push(json!({"expiry": run["expiry"], "run_id": run_id, "summary": summary}));
    }
    let at = scored_at.unwrap_or_else(|| chrono::Local::now().naive_local());
    conn.execute(
        "UPDATE opening_batches SET scored_at = ?, score_source = ? WHERE batch_id = ?",
        params![at.format("%Y-%m-%dT%H:%M:%S").to_string(), source, batch_id],
    )?;
    Ok(json!({"batch_id": batch_id, "source": source, "expiries": per, "summary": summarize(&allp)}))
}

/// Where a batch's first trades can come from at `now`: "live" (the broker's chain, on the open day between
/// SCORE_AT and SCORE_LAST) or "stored" (the logger's snapshot of the open, any time later). Before SCORE_AT
/// the chain still shows yesterday's closes, so scoring then is refused.
pub fn score_timing(open_time: NaiveDateTime, now: &Dt) -> PyResult<&'static str> {
    let wall = now.naive_local();
    let (open_day, t) = (open_time.date(), wall.time());
    if wall.date() < open_day || (wall.date() == open_day && t < score_at()) {
        return Err(PyErr::value(format!(
            "too early to score: the market opens at {} on {} and the first trades are in from {}; \
             before that the chain shows yesterday's closes",
            open_time.format("%H:%M"),
            open_day.format("%d %b"),
            score_at().format("%H:%M:%S")
        )));
    }
    Ok(if wall.date() == open_day && t <= score_last() { "live" } else { "stored" })
}

/// Forget a batch's first prints and daily errors (a score made from bad data). Returns rows removed.
pub fn clear_score(conn: &Connection, batch_id: i64) -> PyResult<usize> {
    ensure_log_schema(conn)?;
    let runs: Vec<i64> = batch_runs(conn, batch_id)?.iter().filter_map(|r| r["run_id"].as_i64()).collect();
    let tx = conn.unchecked_transaction()?;
    let mut removed = 0;
    for run_id in runs {
        tx.execute("UPDATE opening_predictions SET actual = NULL, actual_source = NULL WHERE run_id = ?", [run_id])?;
        removed += tx.execute("DELETE FROM opening_scores WHERE run_id = ?", [run_id])?;
    }
    tx.execute("UPDATE opening_batches SET scored_at = NULL, score_source = NULL WHERE batch_id = ?", [batch_id])?;
    tx.commit()?;
    Ok(removed)
}

/// The newest batches (default limit 30), with their inputs and runs.
pub fn batches(conn: &Connection, limit: i64) -> PyResult<Vec<Value>> {
    ensure_log_schema(conn)?;
    let names: Vec<String> =
        ["batch_id", "made_at", "open_time", "source", "inputs", "scored_at", "score_source"].iter().map(|s| s.to_string()).collect();
    let rows: Vec<Map<String, Value>> = {
        let mut st = conn.prepare(
            "SELECT batch_id, made_at, open_time, source, inputs, scored_at, score_source FROM opening_batches \
             ORDER BY batch_id DESC LIMIT ?",
        )?;
        let rows = st.query_map([limit], |r| crate::util::row_map(r, &names))?;
        rows.collect::<rusqlite::Result<_>>()?
    };
    let mut out = vec![];
    for mut item in rows {
        let text = match item.get("inputs") {
            Some(Value::String(s)) if !s.is_empty() => s.clone(),
            _ => "{}".into(),
        };
        item.insert("inputs".into(), store::util::py_loads(&text).map_err(PyErr::value)?);
        let bid = item["batch_id"].as_i64().unwrap_or(0);
        item.insert("runs".into(), Value::Array(batch_runs(conn, bid)?));
        out.push(Value::Object(item));
    }
    Ok(out)
}

/// One line on a scored batch.
pub fn fmt_summary(sm: &Value) -> String {
    if !sm.get("scored").map(dcore::pyjson::truthy).unwrap_or(false) {
        return "no contract traded yet".into();
    }
    let mae = &sm["mae"];
    let f = |v: &Value| v.as_f64().unwrap_or(f64::NAN);
    format!(
        "{} contracts: model off by {} on average vs {} for the previous close; {}/{} inside the band",
        sm["scored"],
        fmt(f(&mae["model"]), ".2f"),
        fmt(f(&mae["prev_close"]), ".2f"),
        sm["in_band"],
        sm["scored"]
    )
}

/// The desk server's state as `OpeningAuto` uses it (Python's DeskState, duck-typed).
pub trait OpeningDesk: Send + Sync {
    /// `state.sim.store`, None without a simulator.
    fn store(&self) -> Option<&TelemetryStore>;
    /// `state.live_feed`.
    fn live_feed(&self) -> Option<Arc<dyn LiveFeed>>;
    /// `state.lock` (re-entrant, as Python's RLock).
    fn desk_lock(&self) -> &ReentrantMutex<()>;
    /// `state._note(kind, text)`: a line in the desk's notes.
    fn note(&self, kind: &str, text: &str);
    /// `state.notifier.notify(category, text, key=key, cooldown=...)`; no notifier: nothing.
    fn notify(&self, _category: &str, _text: &str, _key: &str, _cooldown: f64) -> Result<(), String> {
        Ok(())
    }
}

/// The daily 9:10 prediction and 9:15 score, run from the desk server's background beat. Work that talks to
/// the broker runs on its own thread, so the beat never waits for it.
pub struct OpeningAuto {
    pub cfg: Settings,
    pub clock: Box<dyn Fn() -> Dt + Send + Sync>,
    pub enabled: Mutex<bool>,
    pub status: Mutex<Value>,
    busy: Mutex<()>,
    last_try: Mutex<HashMap<String, Dt>>,
    /// failed candle scores per batch (given up after GIVE_UP_TRIES)
    tries: Mutex<HashMap<i64, i64>>,
}

impl OpeningAuto {
    pub fn new(cfg: Settings, clock: Option<Box<dyn Fn() -> Dt + Send + Sync>>) -> Self {
        let c = cfg.clone();
        OpeningAuto {
            clock: clock.unwrap_or_else(|| Box::new(move || now_local(&c))),
            cfg,
            enabled: Mutex::new(true),
            status: Mutex::new(json!({"state": "waiting", "message": "next run at 09:10 on a trading day"})),
            busy: Mutex::new(()),
            last_try: Mutex::new(HashMap::new()),
            tries: Mutex::new(HashMap::new()),
        }
    }

    pub fn status(&self) -> Value {
        self.status.lock().clone()
    }

    fn tries_of(&self, batch_id: i64) -> i64 {
        self.tries.lock().get(&batch_id).copied().unwrap_or(0)
    }

    /// "predict", "score", "catch_up" (only with a broker that has candle history) or None.
    pub fn due(&self, store: &TelemetryStore, now: &Dt, candles: bool) -> PyResult<Option<&'static str>> {
        let wall = now.naive_local();
        if !*self.enabled.lock() || !is_operating_day(wall.date(), &store.holidays()?) {
            return Ok(None);
        }
        let conn = store.conn();
        ensure_log_schema(&conn)?;
        let today = naive_iso(&wall.date().and_time(self.cfg.market_open));
        let row: Option<(i64, Option<String>)> = conn
            .query_row(
                "SELECT batch_id, scored_at FROM opening_batches WHERE open_time = ? AND source IN ('auto', 'again') \
                 ORDER BY batch_id DESC LIMIT 1",
                [&today],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .optional()?;
        let t = wall.time();
        // one fetched before 9:10 may hold a price that was not settled yet: the daily run still follows it
        let ten_past = naive_iso(&wall.date().and_time(auto_at()));
        let made: bool = conn.query_row(
            "SELECT EXISTS (SELECT 1 FROM opening_batches WHERE open_time = ? AND (source = 'auto' OR (source = 'again' AND made_at >= ?)))",
            [&today, &ten_past],
            |r| r.get(0),
        )?;
        if !made && auto_at() <= t && t <= auto_last() {
            return Ok(Some("predict"));
        }
        if let Some((_, None)) = row {
            let from = if candles { candles_from() } else { score_at() };
            if from <= t && t <= score_last() {
                return Ok(Some("score"));
            }
        }
        // not in the first minute: its candles are not whole yet
        let whole = t < score_at() || t >= candles_from();
        if candles && whole && pending_scores(&conn, now, CATCH_UP_DAYS)?.iter().any(|b| self.tries_of(b.batch_id) < GIVE_UP_TRIES) {
            return Ok(Some("catch_up"));
        }
        Ok(None)
    }

    /// Called every beat; starts a job when one is due and none is running.
    pub fn tick(self: &Arc<Self>, state: &Arc<dyn OpeningDesk>) -> PyResult<()> {
        let store = match state.store() {
            Some(s) => s,
            None => return Ok(()),
        };
        if self.busy.is_locked() {
            return Ok(());
        }
        let now = localize((self.clock)(), &self.cfg);
        let job = {
            let _g = state.desk_lock().lock();
            let feed = state.live_feed();
            self.due(store, &now, has_candles(feed.as_deref()))?
        };
        let job = match job {
            Some(j) => j,
            None => return Ok(()),
        };
        {
            let mut last = self.last_try.lock();
            if let Some(prev) = last.get(job) {
                if dcore::clock::seconds_between(&now, prev) < RETRY_SECONDS {
                    return Ok(());
                }
            }
            last.insert(job.to_string(), now);
        }
        let me = Arc::clone(self);
        let st = Arc::clone(state);
        std::thread::Builder::new()
            .name(format!("opening-{job}"))
            .spawn(move || me.run(&*st, job, &now))
            .map_err(|e| PyErr::new("RuntimeError", e.to_string()))?;
        Ok(())
    }

    /// `_run`: one job, its failure kept in the status and told (unless the first trades are just not in yet).
    pub fn run(&self, state: &dyn OpeningDesk, job: &str, now: &Dt) {
        let _busy = self.busy.lock();
        let result = match job {
            "predict" => self.predict(state, now, "auto").map(|_| ()),
            "score" => self.score(state, now),
            "catch_up" => self.catch_up(state, now),
            other => Err(PyErr::key(format!("'{other}'"))),
        };
        if let Err(err) = result {
            *self.status.lock() = json!({"state": "error", "job": job, "at": dt_iso_seconds(now), "message": err.described()});
            log::warn!("opening model {job} failed: {err}");
            let text = err.to_string();
            if text.contains("not traded yet") || text.contains("has traded yet") {
                return; // normal in the first seconds after 9:15: try again in a minute
            }
            Self::tell(
                state,
                &dcore::tgfmt::Card::new("⚠️", &dcore::tgfmt::b(&format!("Opening model: {job} failed")))
                    .text(&err.to_string())
                    .text("Retrying every minute.")
                    .foot("Opening model")
                    .html(),
                &format!("opening-{job}-fail-{}", date_iso(now.date_naive())),
            );
        }
    }

    fn store_of(state: &dyn OpeningDesk) -> PyResult<&TelemetryStore> {
        state.store().ok_or_else(|| PyErr::new("AttributeError", "'NoneType' object has no attribute 'store'"))
    }

    /// Why "Fetch again" cannot run at `now` (None: it can). A forecast made after the open would not be one.
    pub fn no_fetch(&self, now: &Dt, trading_day: bool, live: bool) -> Option<&'static str> {
        let t = now.naive_local().time();
        if !trading_day {
            Some("Works on trading days, from 9:00 to 9:15.")
        } else if t >= self.cfg.market_close {
            Some("Closed at 9:15. It opens again at 9:00 on the next trading day.")
        } else if t >= self.cfg.market_open {
            Some("Closed at 9:15. The market is open, so a new run would not be a forecast.")
        } else if t < fetch_from() {
            Some("Works from 9:00, when pre-open prices start, to 9:15.")
        } else if !live {
            Some("Needs the live broker connected in Settings.")
        } else {
            None
        }
    }

    /// The page's "Fetch again": the pre-open prices now and a new forecast, which replaces the one before it. Refused
    /// from 9:15 on, also when the broker's answer only comes in then. Returns the new batch.
    pub fn fetch_again(&self, state: &dyn OpeningDesk, now: &Dt) -> PyResult<i64> {
        let trading = is_operating_day(now.date_naive(), &Self::store_of(state)?.holidays()?);
        if let Some(why) = self.no_fetch(now, trading, state.live_feed().is_some()) {
            return Err(PyErr::value(why));
        }
        let _busy = self.busy.lock();
        self.predict(state, now, AGAIN)
    }

    fn predict(&self, state: &dyn OpeningDesk, now: &Dt, by: &str) -> PyResult<i64> {
        let store = Self::store_of(state)?;
        let feed = state
            .live_feed()
            .ok_or_else(|| PyErr::value("no live broker connected, so there is no futures pre-open price"))?;
        let live = fetch_live(&*feed, now, AUTO_EXPIRIES)?; // the network call, outside the desk lock
        let (inputs, result) = {
            let _g = state.desk_lock().lock();
            let mut inputs =
                gather_inputs(store, Some(&*feed), now, Some(now.date_naive()), &self.cfg, Typed::default(), AUTO_EXPIRIES, Some(live))?;
            if by == AGAIN && localize((self.clock)(), &self.cfg).naive_local() >= now.date_naive().and_time(self.cfg.market_open) {
                return Err(PyErr::value("The prices came in after 9:15, so this run was not kept. The earlier forecast stands."));
            }
            let result = predict_batch(store, &mut inputs, now, by, &OpeningParams::default(), &self.cfg, AUTO_MC)?;
            if by == AGAIN && result["runs"].as_array().is_none_or(|r| r.is_empty()) {
                // an empty run must not replace the forecast that is there
                store.conn().execute("DELETE FROM opening_batches WHERE batch_id = ?", [result["batch_id"].as_i64()])?;
                return Err(PyErr::value("The broker's prices were not enough for a forecast. The earlier one stands."));
            }
            (inputs, result)
        };
        let runs = result["runs"].as_array().cloned().unwrap_or_default();
        let n: i64 = runs.iter().map(|r| r["contracts"].as_i64().unwrap_or(0)).sum();
        *self.status.lock() = json!({"state": "predicted", "at": dt_iso_seconds(now), "batch_id": result["batch_id"],
                                     "message": format!("{n} contracts over {} expiries", runs.len())});
        let i = &inputs;
        let id = result["batch_id"].as_i64().unwrap_or(0);
        if by == AGAIN {
            let _g = state.desk_lock().lock();
            state.note("opening", &format!("Opening model fetched again: futures {} → {}, {n} contracts.", fmt(i.fut_close, ".1f"), fmt(i.fut_preopen, ".1f")));
            return Ok(id);
        }
        Self::tell(
            state,
            &dcore::tgfmt::Card::new(
                "🌅",
                &format!(
                    "{} · futures {} → {}",
                    dcore::tgfmt::b(&format!("Opening gap {}", fmt(i.fut_preopen - i.fut_close, "+.1f"))),
                    fmt(i.fut_close, ".1f"),
                    fmt(i.fut_preopen, ".1f")
                ),
            )
            .text(&format!("Predicted {n} contracts over {} expiries for the 9:15 open.", runs.len()))
            .foot("Opening model")
            .html(),
            &format!("opening-predict-{}", date_iso(now.date_naive())),
        );
        Ok(id)
    }

    fn today_batch(&self, store: &TelemetryStore, now: &Dt) -> PyResult<i64> {
        let today = naive_iso(&now.date_naive().and_time(self.cfg.market_open));
        let conn = store.conn();
        let row: Option<i64> = conn
            .query_row(
                "SELECT batch_id FROM opening_batches WHERE open_time = ? AND source IN ('auto', 'again') ORDER BY batch_id DESC LIMIT 1",
                [today],
                |r| r.get(0),
            )
            .optional()?;
        row.ok_or_else(|| PyErr::new("TypeError", "'NoneType' object is not subscriptable"))
    }

    fn score(&self, state: &dyn OpeningDesk, now: &Dt) -> PyResult<()> {
        let store = Self::store_of(state)?;
        let feed = state.live_feed();
        let batch_id = {
            let _g = state.desk_lock().lock();
            self.today_batch(store, now)?
        };
        let feed = feed.ok_or_else(|| PyErr::value("no live broker connected to read the first trades"))?;
        let mut prints = Prints::new();
        let mut source = String::new();
        let wanted = {
            let _g = state.desk_lock().lock();
            wanted_contracts(&store.conn(), batch_id)?
        };
        let got = (|| -> PyResult<Prints> {
            let broker = feed
                .broker()
                .ok_or_else(|| PyErr::new("AttributeError", "the feed has no candle history"))?;
            prints_from_candles(broker, now.date_naive(), &wanted, &self.cfg, Some(now.date_naive()))
        })();
        match got {
            Ok(p) => {
                prints = p;
                source = CANDLE_SOURCE.to_string();
            }
            Err(err) => log::info!("opening model: no candles ({err}); using the live chain"),
        }
        // the nearest expiry trades from the first second: without it the candles are not all in yet
        let nearest = wanted.keys().next().and_then(|e| prints.get(e)).is_some_and(|p| !p.is_empty());
        if source == CANDLE_SOURCE && !nearest && now.time() < candle_wait() {
            return Err(PyErr::value("no contract of the nearest expiry has traded yet"));
        }
        if !prints.values().any(|p| !p.is_empty()) {
            if now.time() < candle_wait() && has_candles(Some(&*feed)) {
                return Err(PyErr::value("no contract has traded yet")); // the 09:15 candles are not in yet
            }
            let frame = fetch_live(&*feed, now, AUTO_EXPIRIES)?;
            prints = prints_from_frame(&frame);
            source = format!("live chain at {}", frame.ts.format("%H:%M:%S"));
        }
        if !prints.values().any(|p| !p.is_empty()) {
            return Err(PyErr::value("no contract has traded yet"));
        }
        let result = {
            let _g = state.desk_lock().lock();
            score_batch(&store.conn(), batch_id, &prints, &source, Some(now.naive_local()))?
        };
        let line = fmt_summary(&result["summary"]);
        *self.status.lock() = json!({"state": "scored", "at": dt_iso_seconds(now), "batch_id": batch_id, "message": line});
        Self::tell(
            state,
            &dcore::tgfmt::Card::new("🎯", &dcore::tgfmt::b("Opening model scored")).text(&line).foot("Opening model").html(),
            &format!("opening-score-{}", date_iso(now.date_naive())),
        );
        Ok(())
    }

    /// Score (or re-score) one recent batch from the 09:15 candles: one that was never scored, or was scored
    /// from a chain taken after the open had moved on.
    fn catch_up(&self, state: &dyn OpeningDesk, now: &Dt) -> PyResult<()> {
        let store = Self::store_of(state)?;
        let feed = state
            .live_feed()
            .ok_or_else(|| PyErr::value("no live broker connected to read the 09:15 candles"))?;
        let (b, wanted) = {
            let _g = state.desk_lock().lock();
            let conn = store.conn();
            let todo: Vec<PendingScore> = pending_scores(&conn, now, CATCH_UP_DAYS)?
                .into_iter()
                .filter(|b| self.tries_of(b.batch_id) < GIVE_UP_TRIES)
                .collect();
            let b = match todo.into_iter().next() {
                Some(b) => b,
                None => return Ok(()),
            };
            let wanted = wanted_contracts(&conn, b.batch_id)?;
            (b, wanted)
        };
        let got = (|| -> PyResult<Prints> {
            let broker = feed
                .broker()
                .ok_or_else(|| PyErr::new("AttributeError", "the feed has no candle history"))?;
            let prints = prints_from_candles(broker, b.open_time.date(), &wanted, &self.cfg, Some(now.date_naive()))?;
            if !prints.values().any(|p| !p.is_empty()) {
                return Err(PyErr::value(format!("no 09:15 candles for the {} open", b.open_time.format("%d %b"))));
            }
            Ok(prints)
        })();
        let prints = match got {
            Ok(p) => p,
            Err(err) => {
                *self.tries.lock().entry(b.batch_id).or_insert(0) += 1;
                return Err(err);
            }
        };
        let result = {
            let _g = state.desk_lock().lock();
            let conn = store.conn();
            let out = score_batch(&conn, b.batch_id, &prints, CANDLE_SOURCE, Some(now.naive_local()))?;
            if nearest_missing(&conn, b.batch_id)? {
                // read again a few times, not for ever
                *self.tries.lock().entry(b.batch_id).or_insert(0) += 1;
            }
            out
        };
        let what = if b.scored { "re-scored" } else { "scored" };
        let line = fmt_summary(&result["summary"]);
        *self.status.lock() = json!({"state": "scored", "at": dt_iso_seconds(now), "batch_id": b.batch_id,
            "message": format!("{what} the {} open from the 09:15 candles: {line}", b.open_time.format("%d %b"))});
        let _g = state.desk_lock().lock();
        state.note(
            "opening",
            &format!(
                "Opening model {what} the {} open ({}) from the 09:15 candles: {line}.",
                b.open_time.format("%d %b"),
                match b.source.as_str() { "auto" => "automatic", AGAIN => "fetched again", _ => "by hand" }
            ),
        );
        Ok(())
    }

    fn tell(state: &dyn OpeningDesk, text: &str, key: &str) {
        {
            let _g = state.desk_lock().lock();
            // the desk's own card shows plain text: the Telegram layout's lines joined
            let plain = dcore::tgfmt::to_plain(text);
            state.note("opening", &plain.lines().filter(|l| !l.trim().is_empty()).collect::<Vec<_>>().join(" · "));
        }
        let _ = state.notify("opening", text, key, 6.0 * 3600.0);
    }
}

#[cfg(test)]
mod futures_code_tests {
    use super::futures_code;
    use dcore::underlyings::{BANKNIFTY, NIFTY, SENSEX};

    #[test]
    fn sensex_futures_are_quoted_on_bse() {
        assert_eq!(futures_code(&SENSEX, "1145756"), "BFO_1145756");
        assert_eq!(futures_code(&NIFTY, "58871"), "NFO_58871");
        assert_eq!(futures_code(&BANKNIFTY, "58872"), "NFO_58872");
    }
}
