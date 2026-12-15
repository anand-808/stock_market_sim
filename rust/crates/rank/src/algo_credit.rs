//! Phase 3.1: the desk's ranked credit trades as a shadow challenger, on real NSE closes (algo_credit.py).
//!
//! Each operating day, once NSE's closing chain is stored: every open shadow trade is valued at that close and
//! closed at its stop, target or expiry; then the six core credit trades are built on the closing chain for the
//! next weekly expiry, the trained ranker gives each its expected result, all six are recorded and the ranker's
//! pick is marked. Nothing is placed.

use std::sync::Arc;

use chrono::{Duration, NaiveDate, NaiveTime};
use dcore::clock::{combine, date_iso, dt_iso_seconds, is_operating_day, localize, now_local, parse_date, Dt, Holidays};
use dcore::config::Settings;
use dcore::costs::CostModel;
use dcore::model::{ChainFrame, Event, Kind};
use dcore::num::{py_max, py_round, py_sum};
use dcore::pyjson::{fnum, py_dumps};
use parking_lot::Mutex;
use quant::pricing::price_chain;
use quant::util::{day10, fmt_f, Bar};
use rusqlite::{params, Connection, OptionalExtension};
use serde_json::{json, Map, Value};
use store::telemetry::TelemetryStore;
use strat::strategies::{build, exit_levels, FULL_LIBRARY};

use crate::ranker::{capital_of, live_features, strategy_features, FeatureRow, RankModel, Ranker, TodayBar, CORE};
use crate::suggest::{holding_view, profile};

pub fn run_after() -> NaiveTime {
    NaiveTime::from_hms_opt(15, 45, 0).expect("time")
}
pub const CATCH_UP_DAYS: i64 = 10;
pub const BASELINE: &str = "short_straddle";

pub const SCHEMA: &str = "
CREATE TABLE IF NOT EXISTS algo_credit (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    day TEXT NOT NULL,
    key TEXT NOT NULL,
    pick INTEGER NOT NULL DEFAULT 0,
    expected REAL,
    min_edge REAL,
    expiry TEXT NOT NULL,
    legs TEXT NOT NULL,
    multiple INTEGER NOT NULL,
    capital REAL NOT NULL,
    costs REAL NOT NULL,
    sl_gd REAL NOT NULL,
    target_gd REAL NOT NULL,
    status TEXT NOT NULL DEFAULT 'open',
    last_day TEXT,
    last_gd REAL,
    exit_day TEXT,
    pnl REAL,
    reason TEXT,
    UNIQUE (day, key)
);
CREATE TABLE IF NOT EXISTS algo_credit_days (
    day TEXT PRIMARY KEY,
    pick TEXT,
    note TEXT
);
";

type DbResult<T> = Result<T, String>;

fn db<E: std::fmt::Display>(e: E) -> String {
    e.to_string()
}

pub fn ensure_tables(conn: &Connection) -> DbResult<()> {
    conn.execute_batch(SCHEMA).map_err(db)
}

/// One stored leg (`{"kind", "strike", "expiry", "side", "units", "entry"}`).
#[derive(Clone, Debug, PartialEq)]
pub struct StoredLeg {
    pub kind: Kind,
    pub strike: f64,
    pub expiry: NaiveDate,
    pub side: i64,
    pub units: i64,
    pub entry: f64,
}

fn legs_from_json(text: &str) -> DbResult<Vec<StoredLeg>> {
    let raw: Value = serde_json::from_str(text).map_err(db)?;
    let mut out = vec![];
    for l in raw.as_array().ok_or("legs are not a list")? {
        out.push(StoredLeg {
            kind: Kind::parse(l["kind"].as_str().ok_or("leg without kind")?)?,
            strike: l["strike"].as_f64().ok_or("leg without strike")?,
            expiry: parse_date(l["expiry"].as_str().ok_or("leg without expiry")?).ok_or("bad expiry")?,
            side: l["side"].as_i64().ok_or("leg without side")?,
            units: l["units"].as_i64().ok_or("leg without units")?,
            entry: l["entry"].as_f64().ok_or("leg without entry")?,
        });
    }
    Ok(out)
}

/// P and L before costs of the legs at the close in `frame`; None when a leg has no price that day.
pub fn legs_value(legs: &[StoredLeg], multiple: i64, frame: &ChainFrame, day: NaiveDate) -> Option<f64> {
    let mut total = 0.0;
    let spot = frame.spot;
    for leg in legs {
        let px = if day >= leg.expiry {
            if !spot.is_finite() {
                return None;
            }
            if leg.kind == Kind::Upper {
                py_max(spot - leg.strike, 0.0)
            } else {
                py_max(leg.strike - spot, 0.0)
            }
        } else {
            let row = frame.lookup(leg.expiry, leg.strike, leg.kind);
            let px = match row {
                Some(r) if r.ltp.is_finite() && r.ltp > 0.0 => r.ltp,
                Some(r) => r.mid(),
                None => f64::NAN,
            };
            if !px.is_finite() || px <= 0.0 {
                return None;
            }
            px
        };
        total += (leg.side * leg.units * multiple) as f64 * (px - leg.entry);
    }
    Some(total)
}

/// Value the open shadow trades at this close; close those at their stop, target or expiry. Returns how many
/// closed.
pub fn score_open(conn: &Connection, day: NaiveDate, frame: &ChainFrame) -> DbResult<usize> {
    let iso = date_iso(day);
    #[allow(clippy::type_complexity)]
    let rows: Vec<(i64, Option<String>, String, i64, f64, String, f64, f64)> = {
        let mut st = conn
            .prepare("SELECT id, last_day, legs, multiple, costs, expiry, sl_gd, target_gd FROM algo_credit WHERE status = 'open' AND day < ?")
            .map_err(db)?;
        let it = st
            .query_map([&iso], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?, r.get(5)?, r.get(6)?, r.get(7)?)))
            .map_err(db)?;
        it.collect::<Result<_, _>>().map_err(db)?
    };
    let mut closed = 0;
    for (id, last_day, legs, multiple, costs, expiry, sl_gd, target_gd) in rows {
        if let Some(ld) = last_day.as_deref().filter(|s| !s.is_empty()) {
            if ld >= iso.as_str() {
                continue;
            }
        }
        let Some(v) = legs_value(&legs_from_json(&legs)?, multiple, frame, day) else { continue };
        let gd = v - costs;
        let expiry = parse_date(&expiry).ok_or("bad expiry")?;
        let reason = if day >= expiry {
            Some("expiry")
        } else if gd <= sl_gd {
            Some("stop")
        } else if gd >= target_gd {
            Some("target")
        } else {
            None
        };
        if let Some(reason) = reason {
            conn.execute(
                "UPDATE algo_credit SET status = 'closed', last_day = ?, last_gd = ?, exit_day = ?, pnl = ?, reason = ? WHERE id = ?",
                params![iso, gd, iso, gd, reason, id],
            )
            .map_err(db)?;
            closed += 1;
        } else {
            conn.execute("UPDATE algo_credit SET last_day = ?, last_gd = ? WHERE id = ?", params![iso, gd, id]).map_err(db)?;
        }
    }
    Ok(closed)
}

pub fn sessions_until(day: NaiveDate, expiry: NaiveDate, holidays: &Holidays) -> i64 {
    let (mut n, mut d) = (0i64, day);
    while d < expiry {
        d += Duration::days(1);
        n += is_operating_day(d, holidays) as i64;
    }
    n.max(1)
}

/// What `decide` recorded: the pick (None for no trade) and its note.
#[derive(Clone, Debug, PartialEq)]
pub struct Decision {
    pub pick: Option<String>,
    pub note: String,
}

/// The day's bar from the store as the session so far (a missing value as None).
fn today_of(b: &Bar) -> TodayBar {
    let some = |x: f64| if x.is_nan() { None } else { Some(x) };
    TodayBar { open: some(b.open), high: some(b.high), low: some(b.low) }
}

/// Build the core credit trades on the closing chain, rank them and record them.
#[allow(clippy::too_many_arguments)]
pub fn decide(
    conn: &Connection,
    day: NaiveDate,
    frame: &ChainFrame,
    bars: &[Bar],
    events: &[Event],
    holidays: &Holidays,
    ranker: Option<&dyn RankModel>,
    cfg: &Settings,
) -> DbResult<Decision> {
    let done = |pick: Option<String>, note: String| -> DbResult<Decision> {
        conn.execute(
            "INSERT OR REPLACE INTO algo_credit_days (day, pick, note) VALUES (?, ?, ?)",
            params![date_iso(day), pick, note],
        )
        .map_err(db)?;
        Ok(Decision { pick, note })
    };
    let Some(ranker) = ranker else { return done(None, "no trained ranker".into()) };
    let priced = price_chain(frame, cfg, Some(frame.ts), "black-76")?;
    let mut ahead: Vec<NaiveDate> = priced.expiries().into_iter().filter(|e| *e > day).collect();
    ahead.sort();
    let Some(&expiry) = ahead.first() else {
        return done(None, "expiry day: the stored closing chain holds only today's expiry".into());
    };
    let sessions = sessions_until(day, expiry, holidays);
    let iso = date_iso(day);
    let today = bars.iter().find(|b| day10(&b.day) == iso.as_str()).map(today_of);
    let when = localize(combine(day, cfg.market_close, cfg), cfg);
    let Some(feats) = live_features(bars, frame.spot, frame.vix, &when, expiry, sessions, events, today.as_ref()) else {
        return done(None, "features could not be formed (history, spot or VIX missing)".into());
    };
    let costs = CostModel::from_settings(cfg);
    let (mut built, mut rows) = (vec![], vec![]);
    for key in CORE {
        let template = &FULL_LIBRARY[key];
        let Ok(b) = build(template, &priced, Some(expiry), 1, None, "mid", cfg) else { continue };
        let (mv, days) = holding_view(&template.family, sessions, feats.get("rv20"));
        let p = profile(&b, &priced, mv, days)?;
        let capital = capital_of(&b, priced.frame.spot, priced.taus[&expiry], priced.rate, cfg);
        let mut row = FeatureRow::new(key);
        row.day_from(&feats);
        row.strategy_from(&strategy_features(&b, &p, capital, &template.family, priced.frame.spot)?);
        built.push((key, b, capital));
        rows.push(row);
    }
    if built.is_empty() {
        return done(None, "no core trade could be built on the chain".into());
    }
    let pred = ranker.predict(&rows);
    let mut best = 0;
    for i in 1..pred.len() {
        if pred[i] > pred[best] {
            best = i;
        }
    }
    let pick = if pred[best] > ranker.min_edge() { Some(built[best].0.to_string()) } else { None };
    for ((key, b, capital), exp) in built.iter().zip(&pred) {
        let lv = exit_levels(b, cfg)?;
        let legs: Vec<Value> = b
            .legs
            .iter()
            .map(|c| {
                json!({"kind": c.kind.value(), "strike": c.strike, "expiry": date_iso(c.expiry), "side": c.side,
                       "units": c.units, "entry": c.entry})
            })
            .collect();
        conn.execute(
            "INSERT OR IGNORE INTO algo_credit (day, key, pick, expected, min_edge, expiry, legs, multiple, capital, \
             costs, sl_gd, target_gd) VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?)",
            params![
                iso,
                key,
                (pick.as_deref() == Some(*key)) as i64,
                exp,
                ranker.min_edge(),
                date_iso(expiry),
                py_dumps(&Value::Array(legs), None),
                b.multiple,
                capital,
                costs.round_trip(&b.legs, b.multiple),
                lv.sl_gd,
                lv.target_gd
            ],
        )
        .map_err(db)?;
    }
    let note = match &pick {
        Some(p) => format!("{p} expected {}% of capital", fmt_f(pred[best] * 100.0, 2, true, false)),
        None => format!("no trade: best {} expected {}%", built[best].0, fmt_f(pred[best] * 100.0, 2, true, false)),
    };
    done(pick, note)
}

/// One algo_credit row as the scoreboard reads it.
#[derive(Clone, Debug, PartialEq)]
struct ShadowRow {
    day: String,
    key: String,
    pick: i64,
    expected: Option<f64>,
    expiry: String,
    status: String,
    last_gd: Option<f64>,
    pnl: Option<f64>,
    reason: Option<String>,
    capital: f64,
}

fn onum(x: Option<f64>) -> Value {
    x.map(fnum).unwrap_or(Value::Null)
}

fn shadow_stats(sel: &[&ShadowRow], label: &str) -> Value {
    let done: Vec<&&ShadowRow> = sel.iter().filter(|r| r.status == "closed").collect();
    let pnl = |r: &ShadowRow| r.pnl.unwrap_or(f64::NAN);
    let net = py_sum(done.iter().map(|r| pnl(r)));
    let avg = if done.is_empty() {
        Value::Null
    } else {
        fnum(py_round(100.0 * py_sum(done.iter().map(|r| pnl(r) / r.capital)) / done.len() as f64, 3))
    };
    json!({"name": label, "closed": done.len(), "open": sel.iter().filter(|r| r.status == "open").count(),
           "net": fnum(py_round(net, 2)), "wins": done.iter().filter(|r| pnl(r) > 0.0).count(),
           "avg_return_pct": avg,
           "open_gd": fnum(py_round(py_sum(sel.iter().filter(|r| r.status == "open").map(|r| r.last_gd.unwrap_or(0.0))), 2))})
}

/// Closed shadow trades: the ranker's pick, the plain short straddle, each core trade, and no trade.
pub fn scoreboard(conn: &Connection) -> DbResult<Value> {
    let rows: Vec<ShadowRow> = {
        let mut st = conn
            .prepare(
                "SELECT day, key, pick, expected, expiry, status, last_gd, pnl, reason, capital FROM algo_credit ORDER BY day, key",
            )
            .map_err(db)?;
        let it = st
            .query_map([], |r| {
                Ok(ShadowRow {
                    day: r.get(0)?,
                    key: r.get(1)?,
                    pick: r.get(2)?,
                    expected: r.get(3)?,
                    expiry: r.get(4)?,
                    status: r.get(5)?,
                    last_gd: r.get(6)?,
                    pnl: r.get(7)?,
                    reason: r.get(8)?,
                    capital: r.get(9)?,
                })
            })
            .map_err(db)?;
        it.collect::<Result<_, _>>().map_err(db)?
    };
    let days: Vec<(String, Option<String>, Option<String>)> = {
        let mut st = conn.prepare("SELECT day, pick, note FROM algo_credit_days ORDER BY day").map_err(db)?;
        let it = st.query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?))).map_err(db)?;
        it.collect::<Result<_, _>>().map_err(db)?
    };
    let mut keys: Vec<&str> = rows.iter().map(|r| r.key.as_str()).collect();
    keys.sort();
    keys.dedup();
    let sel = |f: &dyn Fn(&ShadowRow) -> bool| rows.iter().filter(|r| f(r)).collect::<Vec<_>>();
    let mut table = vec![
        shadow_stats(&sel(&|r| r.pick != 0), "ranker pick"),
        shadow_stats(&sel(&|r| r.key == BASELINE), "short straddle (baseline)"),
    ];
    for k in keys.iter().filter(|k| **k != BASELINE) {
        table.push(shadow_stats(&sel(&|r| r.key == *k), k));
    }
    let decided_none = days
        .iter()
        .filter(|d| d.1.as_deref().unwrap_or("").is_empty() && d.2.as_deref().unwrap_or("").starts_with("no trade"))
        .count();
    table.push(json!({"name": "no trade", "closed": decided_none, "open": 0, "net": 0.0, "wins": 0,
                      "avg_return_pct": 0.0, "open_gd": 0.0}));
    let recent: Vec<Value> = rows[rows.len().saturating_sub(36)..]
        .iter()
        .map(|r| {
            json!({"day": r.day, "key": r.key, "pick": r.pick, "expected": onum(r.expected), "expiry": r.expiry,
                   "status": r.status, "last_gd": onum(r.last_gd), "pnl": onum(r.pnl), "reason": r.reason,
                   "capital": fnum(r.capital)})
        })
        .collect();
    let days_json: Vec<Value> =
        days[days.len().saturating_sub(15)..].iter().map(|(d, p, n)| json!({"day": d, "pick": p, "note": n})).collect();
    Ok(json!({"table": table, "days": days_json, "recent": recent}))
}

/// After the close, in the desk server's background beat: score and add the credit-trade shadows.
pub struct CreditShadow {
    pub cfg: Settings,
    clock: Box<dyn Fn() -> Dt + Send + Sync>,
    pub status: Mutex<Value>,
    done: Mutex<Option<NaiveDate>>,
    busy: Mutex<()>,
    ranker: once_cell::sync::OnceCell<Option<Arc<Ranker>>>,
}

impl CreditShadow {
    /// `CreditShadow(cfg, clock)`; `clock` None reads the wall clock.
    pub fn new(cfg: &Settings, clock: Option<Box<dyn Fn() -> Dt + Send + Sync>>) -> CreditShadow {
        let c2 = cfg.clone();
        CreditShadow {
            cfg: cfg.clone(),
            clock: clock.unwrap_or_else(|| Box::new(move || now_local(&c2))),
            status: Mutex::new(json!({})),
            done: Mutex::new(None),
            busy: Mutex::new(()),
            ranker: once_cell::sync::OnceCell::new(),
        }
    }

    /// The trained ranker; when the desk does not use it, the stored model all the same (the shadow scores it).
    pub fn ranker(&self) -> Option<Arc<Ranker>> {
        self.ranker
            .get_or_init(|| {
                crate::ranker::trained_ranker().or_else(|| {
                    let raw = dcore::trained::load_model_json("ranker")?;
                    let model = raw.get("model").filter(|m| dcore::pyjson::truthy(m))?;
                    Ranker::from_dict(model).ok().map(Arc::new)
                })
            })
            .clone()
    }

    /// Whether a background beat at `now` starts a run (Python's `tick` checks before its thread).
    pub fn due(&self, now: &Dt, has_sim: bool, background: bool) -> bool {
        if !has_sim || !background || self.busy.is_locked() {
            return false;
        }
        let now = localize(*now, &self.cfg);
        !(now.time() < run_after() || *self.done.lock() == Some(now.date_naive()))
    }

    /// Python's `tick(state)`: when due, run in a background thread. `lock` is the desk state's lock.
    pub fn tick(self: &Arc<Self>, store: Arc<TelemetryStore>, lock: Arc<Mutex<()>>, has_sim: bool, background: bool) {
        let now = localize((self.clock)(), &self.cfg);
        if !self.due(&now, has_sim, background) {
            return;
        }
        let me = Arc::clone(self);
        let _ = std::thread::Builder::new().name("algo-credit".into()).spawn(move || {
            me.run(&store, now, Some(&lock));
        });
    }

    /// One run: catch up under the desk lock and keep the status.
    pub fn run(&self, store: &TelemetryStore, now: Dt, lock: Option<&Mutex<()>>) -> Value {
        let _busy = self.busy.lock();
        let out = {
            let _g = lock.map(|l| l.lock());
            self.catch_up(store, &now)
        };
        let status = match out {
            Ok(Value::Object(mut m)) => {
                if m.get("complete") == Some(&Value::Bool(true)) {
                    *self.done.lock() = Some(now.date_naive());
                }
                m.insert("at".into(), json!(dt_iso_seconds(&now)));
                Value::Object(m)
            }
            Ok(other) => other,
            Err(err) => {
                log::error!("credit shadow failed: {err}");
                json!({"error": err.chars().take(200).collect::<String>(), "at": dt_iso_seconds(&now)})
            }
        };
        *self.status.lock() = status.clone();
        status
    }

    /// Every day with a closing chain since the last one done (at most CATCH_UP_DAYS back), in order.
    pub fn catch_up(&self, store: &TelemetryStore, now: &Dt) -> DbResult<Value> {
        let today = now.date_naive();
        let last: Option<String> = {
            let conn = store.conn();
            ensure_tables(&conn)?;
            conn.query_row("SELECT MAX(day) AS d FROM algo_credit_days", [], |r| r.get(0)).map_err(db)?
        };
        let holidays = store.holidays().map_err(db)?;
        let first = today - Duration::days(CATCH_UP_DAYS);
        let start = match last.as_deref().and_then(parse_date) {
            Some(l) => (l + Duration::days(1)).max(first),
            None => first,
        };
        let bars: Vec<Bar> = store.daily_bars(None, None).map_err(db)?.iter().map(decide::evaluator::bar_of).collect();
        let events = store
            .events_between(today - Duration::days(CATCH_UP_DAYS + 1), today + Duration::days(12), None)
            .map_err(db)?;
        let ranker = self.ranker();
        let (mut done, mut closed, mut picks) = (vec![], 0usize, vec![]);
        let mut d = start;
        while d <= today {
            if is_operating_day(d, &holidays) {
                match Self::eod_capture(store, d)? {
                    None => {
                        if d == today {
                            return Ok(json!({"complete": false, "days": done, "closed": closed, "picks": picks,
                                             "waiting": "today's closing chain"}));
                        }
                    }
                    Some(cap) => {
                        let frame = store.load_frame(cap).map_err(db)?;
                        let iso = date_iso(d);
                        let upto: Vec<Bar> = bars.iter().filter(|b| day10(&b.day) <= iso.as_str()).cloned().collect();
                        let conn = store.conn();
                        closed += score_open(&conn, d, &frame)?;
                        let res = decide(&conn, d, &frame, &upto, &events, &holidays, ranker.as_deref().map(|r| r as &dyn RankModel), &self.cfg)?;
                        done.push(iso);
                        picks.push(res.pick.clone());
                        log::info!("credit shadow {d}: {}", res.note);
                    }
                }
            }
            d += Duration::days(1);
        }
        Ok(json!({"complete": true, "days": done, "closed": closed, "picks": picks}))
    }

    fn eod_capture(store: &TelemetryStore, day: NaiveDate) -> DbResult<Option<i64>> {
        let conn = store.conn();
        conn.query_row(
            "SELECT MAX(capture_id) AS c FROM snapshots WHERE kind = 'eod' AND substr(ts_local, 1, 10) = ?",
            [date_iso(day)],
            |r| r.get::<_, Option<i64>>(0),
        )
        .optional()
        .map(|x| x.flatten())
        .map_err(db)
    }

    /// The scoreboard with the last run's status.
    pub fn view(&self, store: &TelemetryStore, lock: Option<&Mutex<()>>) -> DbResult<Value> {
        let board = {
            let _g = lock.map(|l| l.lock());
            let conn = store.conn();
            ensure_tables(&conn)?;
            scoreboard(&conn)?
        };
        let mut m: Map<String, Value> = board.as_object().cloned().unwrap_or_default();
        m.insert("status".into(), self.status.lock().clone());
        Ok(Value::Object(m))
    }
}
