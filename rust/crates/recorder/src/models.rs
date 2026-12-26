//! Every model's card: what it is, what it was trained on, how good it was, how good it is now, and whether it has
//! drifted. The weekly `benchmarks` job works the scores out of the prediction log; the desk's `/data/models/...`
//! routes give them out. **A mark changes no trade.**
//!
//! `trained/models.json` holds one entry a model, written by hand. `trained/model_facts.json` is built from it and the
//! model files (python/tools/build_model_benchmarks.py): training set, training scores, what is usual, and the last
//! check on past data, which stands in until the log has enough scored days. MODELS.md explains both.
//!
//! The checks are kept in `<recorder folder>/benchmarks.db`, one row a check. Each server checks the models whose
//! predictions it holds, and the main desk joins the two.

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

use chrono::{Datelike, Duration, NaiveDate};
use dcore::clock::{date_iso, dt_iso_seconds, parse_date, Dt};
use quant::util::fmt_f;
use rusqlite::{params, params_from_iter, Connection};
use serde_json::{json, Map, Value};

use crate::bench::{self, Bench, Check, Metric, Row, Usual};
use crate::{db, predlog, text, Res};

const ENTRIES: &str = include_str!(concat!(env!("CARGO_MANIFEST_DIR"), "/../../../python/optionselling/trained/models.json"));
const FACTS: &str = include_str!(concat!(env!("CARGO_MANIFEST_DIR"), "/../../../python/optionselling/trained/model_facts.json"));

pub const SCHEMA: &str = "
CREATE TABLE IF NOT EXISTS checks (
    day TEXT NOT NULL,          -- the day of the check
    at TEXT NOT NULL,
    model TEXT NOT NULL, instrument TEXT NOT NULL, bench TEXT NOT NULL,
    version TEXT NOT NULL,
    value REAL, n INTEGER, results INTEGER, live INTEGER, from_day TEXT, to_day TEXT,
    middle REAL, line REAL, floor REAL,   -- what is usual, the watch line, the worst past stretch
    under_floor INTEGER NOT NULL,
    state TEXT NOT NULL,        -- steady, watch, drifted, few, no_reference
    PRIMARY KEY (day, model, instrument, bench)
);
";

/// Calendar days of the log a check reads: a year of trading days and some, for the longest stretch.
const READ_DAYS: i64 = 400;
/// A check this many days old counts as last week's: a second run on the same weekend does not, nor does one of last month.
const WEEK_BEFORE: std::ops::RangeInclusive<i64> = 5..=16;
/// The name that the instruments of a pooled model (one that speaks about hundreds of stocks) are kept under.
pub const POOL: &str = "STOCKS";

// ---- the entries ------------------------------------------------------------------------------------------------------

/// A shipped file: from the trained folder on disk when it is there, as the model files are, else the built-in copy.
fn shipped(name: &str, built_in: &str) -> Value {
    let disk = dcore::trained::trained_dir().and_then(|d| std::fs::read_to_string(d.join(name)).ok()).and_then(|t| serde_json::from_str(&t).ok());
    disk.or_else(|| serde_json::from_str(built_in).ok()).unwrap_or(Value::Null)
}

pub fn entries() -> Vec<Value> {
    shipped("models.json", ENTRIES)["models"].as_array().cloned().unwrap_or_default()
}

/// {model: {instrument: what its file says}}
pub fn facts() -> Value {
    shipped("model_facts.json", FACTS)["models"].take()
}

/// The day a model in use was last trained on, as its file says ("2026-12-11").
pub fn trained_day(model: &str, instrument: &str) -> Option<String> {
    facts()[model][instrument]["at"].as_str().map(str::to_string)
}

fn s<'a>(v: &'a Value, k: &str) -> &'a str {
    v[k].as_str().unwrap_or("")
}

fn list_of(v: &Value) -> Vec<String> {
    v.as_array().map(|a| a.iter().filter_map(Value::as_str).map(str::to_string).collect()).unwrap_or_default()
}

/// A benchmark of an entry; None when this build does not know its kind.
pub fn bench_of(b: &Value) -> Option<Bench> {
    Some(Bench {
        metric: Metric::parse(s(b, "metric"))?,
        group: s(b, "group").to_string(),
        window: b["window"].as_u64().filter(|w| *w > 0)? as usize,
        results: b["count"] == "results",
        least: b["least"].as_u64().unwrap_or(1).max(1) as usize,
        own: b["reference"]["kind"] == "own",
    })
}

pub fn usual_of(r: &Value) -> Option<Usual> {
    let x = |k: &str| r[k].as_f64();
    match s(r, "kind") {
        "trades" => Some(Usual::Trades { mean: x("middle")?, sd: x("sd")?, n: r["n"].as_u64()? as usize }),
        "stretches" => Some(Usual::Stretches { middle: x("middle")?, line: x("line")?, floor: x("floor")? }),
        _ => None,
    }
}

fn is_index(symbol: &str) -> bool {
    dcore::underlyings::all().iter().any(|u| u.fo_symbol == symbol)
}

pub(crate) fn is_search_only(symbol: &str) -> bool {
    dcore::underlyings::all().iter().any(|u| u.fo_symbol == symbol && dcore::underlyings::search_only(u.key))
}

fn label_of(symbol: &str) -> String {
    match dcore::underlyings::all().iter().find(|u| u.fo_symbol == symbol) {
        Some(u) => u.label.to_string(),
        None if symbol == POOL => "Stocks".into(),
        None => symbol.to_string(),
    }
}

// ---- the weekly check ---------------------------------------------------------------------------------------------------

pub fn path(dir: &Path) -> PathBuf {
    dir.join("benchmarks.db")
}

pub fn open(dir: &Path) -> Res<Connection> {
    std::fs::create_dir_all(dir).map_err(text)?;
    let c = dcore::backends::open_sqlite(&path(dir).to_string_lossy()).map_err(text)?;
    c.execute_batch(SCHEMA).map_err(text)?;
    Ok(c)
}

fn read_rows(log: &Connection, model: &str, instruments: &[String], targets: &[String], since: &str) -> Res<Vec<Row>> {
    let marks = |n: usize| vec!["?"; n].join(",");
    let sql = format!(
        "SELECT id, day, made_at, source, version, target, label, value, actual, baseline, inside FROM predictions \
         WHERE model = ? AND day >= ? AND status = 'scored' AND instrument IN ({}) AND target IN ({})",
        marks(instruments.len()),
        marks(targets.len())
    );
    let args: Vec<&str> = [model, since].into_iter().chain(instruments.iter().map(String::as_str)).chain(targets.iter().map(String::as_str)).collect();
    let mut st = log.prepare(&sql).map_err(text)?;
    let rows = st
        .query_map(params_from_iter(args), |r| {
            let x = |i: usize| -> rusqlite::Result<f64> { Ok(r.get::<_, Option<f64>>(i)?.unwrap_or(f64::NAN)) };
            Ok(Row {
                id: r.get(0)?,
                day: r.get(1)?,
                made_at: r.get(2)?,
                live: r.get::<_, String>(3)? == "live",
                version: r.get(4)?,
                target: r.get(5)?,
                label: r.get::<_, Option<String>>(6)?.unwrap_or_default(),
                value: x(7)?,
                actual: x(8)?,
                baseline: x(9)?,
                inside: r.get::<_, Option<i64>>(10)?.map(|x| x != 0),
            })
        })
        .map_err(text)?;
    rows.collect::<rusqlite::Result<_>>().map_err(text)
}

/// Whether last week's check of the same version was under the floor.
fn under_floor_before(c: &Connection, model: &str, instrument: &str, bench: &str, version: &str, today: NaiveDate) -> bool {
    let (from, to) = (today - Duration::days(*WEEK_BEFORE.end()), today - Duration::days(*WEEK_BEFORE.start()));
    c.query_row(
        "SELECT under_floor FROM checks WHERE model = ? AND instrument = ? AND bench = ? AND version = ? AND day BETWEEN ? AND ? ORDER BY day DESC LIMIT 1",
        params![model, instrument, bench, version, date_iso(from), date_iso(to)],
        |r| r.get::<_, i64>(0),
    )
    .map(|x| x != 0)
    .unwrap_or(false)
}

fn save(c: &Connection, day: NaiveDate, at: &str, model: &str, instrument: &str, bench: &str, k: &Check) -> Res<()> {
    let some = |t: &str| if t.is_empty() { None } else { Some(t.to_string()) };
    c.execute(
        "INSERT OR REPLACE INTO checks (day, at, model, instrument, bench, version, value, n, results, live, from_day, to_day, middle, line, floor, \
         under_floor, state) VALUES (?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?)",
        params![
            date_iso(day),
            at,
            model,
            instrument,
            bench,
            k.version,
            k.value,
            k.n as i64,
            k.results as i64,
            k.live as i64,
            some(&k.from),
            some(&k.to),
            k.middle,
            k.line,
            k.floor,
            k.under_floor as i64,
            k.state
        ],
    )
    .map_err(text)?;
    Ok(())
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Done {
    pub models: usize,
    pub checks: usize,
    /// "Chart model on Nifty 50"
    pub drifted: Vec<String>,
    pub watch: Vec<String>,
}

/// Checks every model whose predictions this machine holds. `now` gives the day the checks are kept under.
pub fn check_all(dir: &Path, now: &Dt) -> Res<Option<Done>> {
    let Some(log) = db::open_read_only(&predlog::path(dir)) else { return Ok(None) };
    let mut c = open(dir)?;
    let (today, at) = (now.date_naive(), dt_iso_seconds(now));
    let since = date_iso(today - Duration::days(READ_DAYS));
    let facts = facts();
    let mut done = Done::default();
    let tx = c.transaction().map_err(text)?;
    for e in entries() {
        let key = s(&e, "key");
        let benches: Vec<(&Value, Bench)> = e["benchmarks"].as_array().into_iter().flatten().filter_map(|b| Some((b, bench_of(b)?))).collect();
        if benches.is_empty() {
            continue;
        }
        let there: Vec<String> = {
            let mut st = log.prepare("SELECT DISTINCT instrument FROM predictions WHERE model = ? AND day >= ? ORDER BY instrument").map_err(text)?;
            let v = st.query_map([key, &since], |r| r.get(0)).map_err(text)?.collect::<rusqlite::Result<Vec<String>>>().map_err(text)?;
            v
        };
        let groups: Vec<(String, Vec<String>)> = if e["pool"] == true {
            let stocks: Vec<String> = there.into_iter().filter(|x| !is_index(x)).collect();
            if stocks.is_empty() { vec![] } else { vec![(POOL.to_string(), stocks)] }
        } else {
            there.into_iter().map(|x| (x.clone(), vec![x])).collect()
        };
        done.models += !groups.is_empty() as usize;
        for (name, members) in &groups {
            let mut states = vec![];
            for (raw, b) in &benches {
                let id = s(raw, "id");
                // SQLite takes 32,766 values at most; a pooled model has a few hundred stocks
                let rows = bench::usable(read_rows(&log, key, members, &list_of(&raw["targets"]), &since)?);
                let Some(version) = rows.last().map(|r| r.version.clone()) else { continue };
                let usual = usual_of(&facts[key][name]["benchmarks"][id]["reference"]);
                let k = bench::check(&rows, b, usual, under_floor_before(&tx, key, name, id, &version, today));
                save(&tx, today, &at, key, name, id, &k)?;
                done.checks += 1;
                if raw["main"] != false {
                    states.push(k.state);
                }
            }
            let what = format!("{} on {}", s(&e, "name"), label_of(name));
            match bench::overall(states) {
                "drifted" => done.drifted.push(what),
                "watch" => done.watch.push(what),
                _ => {}
            }
        }
    }
    tx.commit().map_err(text)?;
    Ok(Some(done))
}

// ---- what the models say now, in words ------------------------------------------------------------------------------------

struct Said {
    value: f64,
    lo: f64,
    hi: f64,
    label: String,
    confidence: f64,
    sessions: i64,
}

fn latest(log: &Connection, model: &str, instrument: &str) -> Option<(String, BTreeMap<String, Said>)> {
    let day: String = log
        .query_row("SELECT MAX(day) FROM predictions WHERE model = ? AND instrument = ? AND target != 'filter'", [model, instrument], |r| r.get::<_, Option<String>>(0))
        .ok()
        .flatten()?;
    let mut st = log
        .prepare("SELECT target, value, lo, hi, label, confidence, sessions FROM predictions WHERE model = ? AND instrument = ? AND day = ? ORDER BY source = 'live', id")
        .ok()?;
    let rows = st
        .query_map([model, instrument, &day], |r| {
            let x = |i: usize| -> rusqlite::Result<f64> { Ok(r.get::<_, Option<f64>>(i)?.unwrap_or(f64::NAN)) };
            Ok((
                r.get::<_, String>(0)?,
                Said { value: x(1)?, lo: x(2)?, hi: x(3)?, label: r.get::<_, Option<String>>(4)?.unwrap_or_default(), confidence: x(5)?, sessions: r.get::<_, Option<i64>>(6)?.unwrap_or(1) },
            ))
        })
        .ok()?;
    // the last one of a target stands: a live one over a replayed one, then the newest
    Some((day, rows.flatten().collect()))
}

/// One line a person can use, from a model's last predictions; None when there is nothing to tell.
fn sentence(kind: &str, p: &BTreeMap<String, Said>) -> Option<String> {
    let signed = |x: f64| format!("{}%", fmt_f(x, 1, true, false));
    let whole = |x: f64| fmt_f(x * 100.0, 0, false, false);
    let ok = |x: f64| x.is_finite();
    match kind {
        "volatility" => {
            let v = p.get("vol_to_expiry").filter(|v| ok(v.value))?;
            let k = v.sessions.max(1);
            let move_pct = v.value * (k as f64 / quant::volatility::TRADING_DAYS_PER_YEAR).sqrt();
            Some(format!("A usual move by the expiry is {}% either way ({k} trading day{}).", fmt_f(move_pct, 1, false, false), if k == 1 { "" } else { "s" }))
        }
        "regime" => {
            let v = p.get("regime").filter(|v| !v.label.is_empty())?;
            let mut name = v.label.clone();
            name[..1].make_ascii_uppercase();
            Some(if ok(v.confidence) { format!("{name}, {}% sure.", whole(v.confidence)) } else { format!("{name}.") })
        }
        "gap" => {
            let v = p.get("gap_pct").filter(|v| ok(v.lo) && ok(v.hi))?;
            let big = p.get("gap_half_chance").filter(|v| ok(v.value));
            let more = big.map(|b| format!(" A gap over 0.5% has a {}% chance.", whole(b.value))).unwrap_or_default();
            Some(format!("The next open should land between {} and {}, nine times in ten.{more}", signed(v.lo), signed(v.hi)))
        }
        "fall" => {
            let v = p.get("fall_vol").filter(|v| ok(v.value))?;
            let how = if v.value >= 1.1 {
                "a rougher day than before the fall"
            } else if v.value <= 0.9 {
                "a quieter day than before the fall"
            } else {
                "a day about as rough as before the fall"
            };
            let vix = p.get("fall_vix").filter(|x| ok(x.value)).map(|x| format!(", with VIX {} points", fmt_f(x.value, 1, true, false))).unwrap_or_default();
            Some(format!("After falls like this one, usually {how}{vix}."))
        }
        "chart" => {
            let (lo, hi) = (p.get("dn5_pct").filter(|v| ok(v.lo))?, p.get("up5_pct").filter(|v| ok(v.hi))?);
            Some(format!("Over the next 5 days, closes below {} or above {} would each be a 1-in-20 surprise.", signed(lo.lo), signed(hi.hi)))
        }
        _ => None,
    }
}

// ---- what the routes give -------------------------------------------------------------------------------------------------

/// This machine's part: the last check of each benchmark, and what the models say now. The main desk joins both servers'.
pub fn local(dir: &Path) -> Value {
    let mut checks = vec![];
    if let Some(c) = db::open_read_only(&path(dir)) {
        let sql = "SELECT * FROM checks k WHERE day = (SELECT MAX(day) FROM checks WHERE model = k.model AND instrument = k.instrument AND bench = k.bench) \
                   ORDER BY model, instrument, bench";
        checks = crate::views::table(&c, sql, &[]).unwrap_or_default();
    }
    let mut says = vec![];
    if let Some(log) = db::open_read_only(&predlog::path(dir)) {
        for e in entries() {
            let Some(kind) = e["says"].as_str() else { continue };
            for u in dcore::underlyings::offered() {
                let Some((day, p)) = latest(&log, s(&e, "key"), u.fo_symbol) else { continue };
                if let Some(t) = sentence(kind, &p) {
                    says.push(json!({"model": e["key"], "instrument": u.fo_symbol, "day": day, "text": t}));
                }
            }
        }
        // a fall is only news on the day it happened
        let last: String = log.query_row("SELECT COALESCE(MAX(day), '') FROM predictions WHERE model = 'regime'", [], |r| r.get(0)).unwrap_or_default();
        says.retain(|x: &Value| x["model"] != "fall" || x["day"].as_str() == Some(&last));
    }
    json!({"ready": !checks.is_empty() || !says.is_empty(), "checks": checks, "says": says})
}

/// Every check of one benchmark, oldest first: (day, value, state).
pub fn past_checks(dir: &Path, model: &str) -> Vec<Value> {
    let Some(c) = db::open_read_only(&path(dir)) else { return vec![] };
    crate::views::table(&c, "SELECT day, instrument, bench, value, state, to_day FROM checks WHERE model = ? ORDER BY day", &[model.to_string()])
        .unwrap_or_default()
        .into_iter()
        .map(Value::Object)
        .collect()
}

/// "85%", "1.7x", "+0.07R", "+0.31%"
pub fn shown(value: &Value, unit: &str) -> Value {
    let Some(x) = value.as_f64() else { return Value::Null };
    json!(match unit {
        "%" => format!("{}%", fmt_f(x * 100.0, 0, false, false)),
        "x" => format!("{}x", fmt_f(x, 1, false, false)),
        "R" => format!("{}R", fmt_f(x, 2, true, false)),
        // already in percent, not a share
        "pct" => format!("{}%", fmt_f(x, 2, true, false)),
        _ => fmt_f(x, 2, false, false),
    })
}

/// A state in a few words, for a page.
pub fn state_text(state: &str) -> &'static str {
    match state {
        "steady" => "As good as usual",
        "watch" => "Weaker than usual",
        "drifted" => "Drifted: worse than any past stretch, two weeks running",
        "few" => "Too few results yet",
        "no_reference" => "Nothing to compare with yet",
        "off" => "Switched off",
        _ => "Not scored",
    }
}

fn day_text(d: &str) -> String {
    parse_date(d).map(|d| format!("{} {}", d.day(), d.format("%b %Y"))).unwrap_or_else(|| d.to_string())
}

/// "4,648 trading days, 3 Mar 2008 to 10 Dec 2026"
fn trained_on(entry: &Value, f: &Value) -> Value {
    if let Some(t) = entry["training"]["none"].as_str() {
        return json!(t);
    }
    if f["trained"] == false {
        return f["why"].clone();
    }
    let Some(n) = f["rows"].as_f64() else { return Value::Null };
    let mut t = format!("{} {}", fmt_f(n, 0, false, true), s(&entry["training"], "row_word"));
    match (f["from"].as_str(), f["to"].as_str()) {
        (Some(a), Some(b)) => t += &format!(", {} to {}", day_text(a), day_text(b)),
        (None, Some(b)) => t += &format!(", up to {}", day_text(b)),
        _ => {}
    }
    json!(t)
}

fn review_of<'a>(e: &'a Value, symbol: &str) -> &'a Value {
    match &e["review"]["by_index"] {
        Value::Object(m) => m.get(symbol).unwrap_or(&Value::Null),
        _ => &e["review"],
    }
}

/// One benchmark of one instrument: this week's check, or the one on past data while the log is too young.
fn benchmark_card(b: &Value, shipped: &Value, live: Option<&Value>) -> Value {
    let unit = s(b, "unit");
    let past = &shipped["last"];
    let young = live.is_none_or(|c| c["value"].is_null());
    let (c, basis) = match live {
        Some(c) if !young || past["value"].is_null() => (c, "live"),
        _ => (past, "past"),
    };
    let day = |k: &str, other: &str| c[k].as_str().or(c[other].as_str()).map(|x| json!(x)).unwrap_or(Value::Null);
    let state = c["state"].as_str().unwrap_or("few");
    let mut m = Map::new();
    for k in ["id", "label", "help", "unit", "aim", "main"] {
        m.insert(k.into(), b[k].clone());
    }
    for k in ["value", "middle", "line", "floor", "n", "results"] {
        m.insert(k.into(), c[k].clone());
    }
    m.insert("text".into(), shown(&c["value"], unit));
    m.insert("usual_text".into(), shown(&c["middle"], unit));
    m.insert("from".into(), day("from_day", "from"));
    m.insert("to".into(), day("to_day", "to"));
    m.insert("state".into(), json!(state));
    m.insert("state_text".into(), json!(state_text(state)));
    // "live": from the prediction log. "past": the same sum on the shipped history or the backtest's trades.
    m.insert("basis".into(), json!(basis));
    let so_far = live.map(|c| c["n"].clone()).unwrap_or(json!(0));
    if basis == "past" {
        m.insert("log_has".into(), so_far);
        m.insert("log_needs".into(), b["least"].clone());
    } else {
        m.insert("live_results".into(), c["live"].clone());
        m.insert("checked".into(), c["day"].clone());
    }
    m.insert("path".into(), if past["path"].is_array() { past["path"].clone() } else { json!([]) });
    Value::Object(m)
}

/// One model on one instrument.
fn instrument_card(e: &Value, symbol: &str, f: &Value, checks: &[Value], says: &[Value]) -> Value {
    let key = s(e, "key");
    let used = f["used"] != false;
    let benches: Vec<Value> = e["benchmarks"]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|_| used)
        .map(|b| {
            let live = checks.iter().find(|c| c["model"] == key && c["instrument"] == symbol && c["bench"] == b["id"]);
            benchmark_card(b, &f["benchmarks"][s(b, "id")], live)
        })
        .collect();
    let state = if !used { "off" } else { bench::overall(benches.iter().filter(|b| b["main"] != false).filter_map(|b| b["state"].as_str())) };
    let version = checks.iter().find(|c| c["model"] == key && c["instrument"] == symbol).and_then(|c| c["version"].as_str()).unwrap_or("");
    // the reference was measured with the version trained on `at`; a retrained model needs a new one
    let stale = matches!((f["at"].as_str(), version.get(..10)), (Some(a), Some(v)) if parse_date(v).is_some() && parse_date(a).is_some() && a != v);
    json!({
        "instrument": symbol,
        "label": label_of(symbol),
        "used": used,
        "state": state,
        "state_text": state_text(state),
        "trained_on": trained_on(e, f),
        "trained_at": f["at"],
        "scores": f["scores"],
        "review": review_of(e, symbol),
        "benchmarks": benches,
        "usual_is_older": stale,
        "says": says.iter().find(|x| x["model"] == key && x["instrument"] == symbol).cloned().unwrap_or(Value::Null),
    })
}

fn all_cards(e: &Value, facts: &Value, parts: &[Value]) -> Vec<Value> {
    let gather = |k: &str| -> Vec<Value> { parts.iter().flat_map(|p| p[k].as_array().cloned().unwrap_or_default()).collect() };
    let (checks, says) = (gather("checks"), gather("says"));
    let key = s(e, "key");
    let known = facts[key].as_object();
    // the shipped order, then anything only the log has met (a pool of stocks, a model added since the last build)
    let mut names: Vec<String> = known.map(|m| m.keys().cloned().collect()).unwrap_or_default();
    let more: BTreeSet<String> = checks.iter().filter(|c| c["model"] == key).filter_map(|c| c["instrument"].as_str().map(str::to_string)).collect();
    names.extend(more.into_iter().filter(|x| !known.is_some_and(|m| m.contains_key(x))));
    // an index without a page of its own has no model cards either; what was logged about it stays in the log
    names.retain(|n| !is_search_only(n));
    names.iter().map(|n| instrument_card(e, n, &facts[key][n.as_str()], &checks, &says)).collect()
}

/// The list: one short card a model. Its state is the worst among the indices that use it.
pub fn list(parts: &[Value]) -> Value {
    let facts = facts();
    let mut count: BTreeMap<&str, usize> = BTreeMap::new();
    let mut out = vec![];
    for e in entries() {
        let cards = all_cards(&e, &facts, parts);
        let on: Vec<&Value> = cards.iter().filter(|c| c["used"] == true).collect();
        let state = if on.is_empty() { "off" } else { bench::overall(on.iter().filter_map(|c| c["state"].as_str())) };
        *count.entry(state).or_default() += 1;
        let first = on.first().copied().or(cards.first()).unwrap_or(&Value::Null);
        let main = first["benchmarks"].as_array().and_then(|b| b.iter().find(|b| b["main"] != false)).cloned().unwrap_or(Value::Null);
        let why = match state {
            "off" => e["off_why"].clone(),
            "none" => e["no_benchmark"].clone(),
            _ => Value::Null,
        };
        out.push(json!({
            "key": e["key"], "name": e["name"], "group": e["group"], "question": e["question"], "plain": e["plain"],
            "used": !on.is_empty(), "used_in": e["used_in"], "mark": e["mark"],
            "state": state, "state_text": state_text(state), "why": why,
            "score": if main.is_null() { Value::Null } else {
                json!({"label": main["label"], "text": main["text"], "usual_text": main["usual_text"], "of": first["label"], "basis": main["basis"], "to": main["to"],
                       "value": main["value"], "middle": main["middle"], "line": main["line"], "floor": main["floor"], "unit": main["unit"]})
            },
            "training_score": first["scores"][0],
            "review": first["review"]["verdict"],
            "indices": cards.iter().map(|c| json!({"instrument": c["instrument"], "label": c["label"], "used": c["used"], "state": c["state"],
                "text": c["benchmarks"][0]["text"]})).collect::<Vec<_>>(),
            "says": cards.iter().map(|c| &c["says"]).filter(|x| !x.is_null()).collect::<Vec<_>>(),
            "says_where": e["says_where"],
        }));
    }
    let checked = parts.iter().flat_map(|p| p["checks"].as_array().into_iter().flatten()).filter_map(|c| c["at"].as_str()).max().map(str::to_string);
    json!({"ready": true, "checked_at": checked, "every": "week", "counts": count, "models": out})
}

/// One model with everything: the details a person opens. `past`: its checks so far on every machine.
pub fn one(key: &str, parts: &[Value], past: Vec<Value>) -> Option<Value> {
    let e = entries().into_iter().find(|e| e["key"] == key)?;
    let cards = all_cards(&e, &facts(), parts);
    let mut m = Map::new();
    m.insert("ready".into(), json!(true));
    for k in ["key", "name", "group", "question", "plain", "architecture", "inputs", "built", "used_in", "mark", "says_where", "off_why", "no_benchmark"] {
        m.insert(k.into(), e[k].clone());
    }
    m.insert("how_scored".into(), e["training"]["how"].clone());
    m.insert("indices".into(), Value::Array(cards));
    m.insert("checks".into(), Value::Array(past));
    Some(Value::Object(m))
}

/// What the models say now, for people: one line a model and index, newest day first.
pub fn says(parts: &[Value]) -> Value {
    let names: BTreeMap<String, Value> = entries().into_iter().map(|e| (s(&e, "key").to_string(), e["name"].clone())).collect();
    let rows: Vec<Value> = parts
        .iter()
        .flat_map(|p| p["says"].as_array().cloned().unwrap_or_default())
        .map(|mut x| {
            x["name"] = names.get(s(&x, "model")).cloned().unwrap_or(Value::Null);
            x["label"] = json!(label_of(s(&x, "instrument")));
            x
        })
        .collect();
    json!({"ready": !rows.is_empty(), "says": rows})
}

/// For the job's row and the journal.
pub fn done_text(d: &Done) -> String {
    let mut t = format!("{} models, {} checks", d.models, d.checks);
    if !d.drifted.is_empty() {
        t += &format!("; drifted: {}", d.drifted.join(", "));
    }
    if !d.watch.is_empty() {
        t += &format!("; weaker than usual: {}", d.watch.join(", "));
    }
    t
}
