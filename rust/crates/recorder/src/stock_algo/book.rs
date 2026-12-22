//! The stock algo's books: their own file (`<recorder folder>/stock_algo.db`), their own capital and rules. Nothing is
//! shared with the F&O algo, and nothing here can reach a broker: a trade is a row.

use std::path::{Path, PathBuf};

use rusqlite::{params, Connection, Row};
use serde_json::{json, Map, Value};

use super::maths::{Style, HOLD};
use crate::{rnd, text, Res};

/// What each book starts with; the 2% it risks on a trade is of this. Margin above it is shown, never a reason to skip.
pub const CAPITAL: f64 = 250_000.0;
pub const RISK_SHARE: f64 = 0.02;
pub const MOST_LOTS: f64 = 5.0;

pub struct Sim {
    pub id: &'static str,
    pub profile: i64,
    pub name: &'static str,
    pub styles: &'static [Style],
    /// only these instruments (all when empty)
    pub only: &'static [&'static str],
    /// a trade must be expected to make this much, in R
    pub bar: f64,
    pub per_day: usize,
    /// multi-day trades open at once (0: no limit but one a stock)
    pub most_open: usize,
    /// the trade manager acts on its multi-day trades
    pub manager: bool,
    /// opens trades; a book that is off is built and shown, and does nothing
    pub on: bool,
}

const fn five(id: &'static str, name: &'static str, styles: &'static [Style], only: &'static [&'static str]) -> Sim {
    Sim { id, profile: 5, name, styles, only, bar: 0.10, per_day: 3, most_open: 0, manager: false, on: true }
}

/// Profile 5: every model by itself. Profile 6: all of them in one book, with the trade manager; it is off in the release
/// of Dec 2026 (`Options::stock_p6` or OPTIONDESK_STOCK_P6=1 runs it).
pub static SIMS: [Sim; 7] = [
    five("s5_intraday", "Intraday", &[Style::Intraday], &[]),
    five("s5_btst", "BTST", &[Style::Btst], &[]),
    five("s5_btst2", "BTST v2", &[Style::BtstAm], &[]),
    five("s5_multiday", "Multi-day", &[Style::Multiday, Style::Neutral], &[]),
    five("s5_sell", "Naked selling", &[Style::Multiday, Style::Neutral], &["sell", "short_strangle", "short_straddle"]),
    five("s5_buy", "Naked buying", &[Style::Multiday], &["buy"]),
    Sim { id: "s6", profile: 6, name: "Profile 6", styles: &Style::ALL, only: &[], bar: 0.10, per_day: 3, most_open: 3, manager: true, on: false },
];

/// The copy of a managed trade that keeps today's exits.
pub const PLAIN: &str = "~plain";

pub fn sim(id: &str) -> Option<&'static Sim> {
    SIMS.iter().find(|s| s.id == id.trim_end_matches(PLAIN))
}

pub fn rules(s: &Sim) -> String {
    let mut t = format!("Best {} a day the model expects to make at least {:.2}R, one a stock. 2% of the book at risk, at least one lot", s.per_day, s.bar);
    if s.most_open > 0 {
        t.push_str(&format!(", {} multi-day trades open at most", s.most_open));
    }
    t.push_str(if s.manager { ". The trade manager looks at 15:20 and can close a multi-day trade early." } else { "." });
    t
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Leg {
    pub q: f64,
    pub strike: f64,
    pub call: bool,
    pub expiry: String,
    pub code: String,
    pub entry: f64,
    /// the middle of bid and ask, last seen
    pub now: f64,
    pub out: Option<f64>,
}

#[derive(Clone, Debug, Default)]
pub struct Trade {
    pub id: i64,
    pub sim: String,
    pub style: String,
    pub inst: String,
    pub symbol: String,
    pub code: String,
    pub side: f64,
    pub lots: f64,
    pub lot: f64,
    pub legs: Vec<Leg>,
    pub entry_ts: i64,
    pub entry_day: String,
    /// sessions already gone of the entry's own day (1 when it was opened at the close)
    pub slot: f64,
    pub spot_in: f64,
    pub spot: f64,
    pub atr: f64,
    pub nd: f64,
    pub vix_in: f64,
    /// on the stock (intraday, BTST)
    pub stop: Option<f64>,
    pub target: Option<f64>,
    /// on the trade's own result, rupees (multi-day)
    pub pnl_stop: Option<f64>,
    pub pnl_target: Option<f64>,
    /// 1R for all lots, rupees
    pub risk: f64,
    pub margin: f64,
    pub pred: f64,
    pub target_r: f64,
    pub risk_pct: f64,
    pub signal: String,
    pub expiry: String,
    /// the last session it may be held in
    pub last_day: String,
    pub mark: f64,
    pub best: f64,
    pub worst: f64,
    pub looked: Option<String>,
    /// what the manager said at its last look, when it kept the trade
    pub says: Option<String>,
    pub status: String,
    pub exit_ts: Option<i64>,
    pub reason: Option<String>,
    pub gross: Option<f64>,
    pub costs: Option<f64>,
    pub net: Option<f64>,
    pub r: Option<f64>,
    pub twin: Option<i64>,
    /// what the manager did: [{ts, act, text}]
    pub manager: Value,
}

impl Trade {
    pub fn qty(&self) -> f64 {
        self.lots * self.lot
    }
    pub fn style(&self) -> Style {
        Style::of(&self.style).unwrap_or(Style::Multiday)
    }
    /// The result at these middle prices, rupees, before costs.
    pub fn gross_at(&self) -> f64 {
        self.legs.iter().map(|g| g.q * (g.now - g.entry)).sum::<f64>() * self.qty()
    }
}

const SCHEMA: &str = "
CREATE TABLE IF NOT EXISTS trades (
    id INTEGER PRIMARY KEY, sim TEXT NOT NULL, symbol TEXT NOT NULL, status TEXT NOT NULL, entry_ts INTEGER NOT NULL, exit_ts INTEGER,
    net REAL, twin INTEGER, body TEXT NOT NULL);
CREATE INDEX IF NOT EXISTS trades_sim ON trades (sim, status);
CREATE TABLE IF NOT EXISTS decisions (id INTEGER PRIMARY KEY, ts INTEGER NOT NULL, sim TEXT NOT NULL, piece TEXT NOT NULL, text TEXT NOT NULL);
-- each signal is decided on once: when it is first seen
CREATE TABLE IF NOT EXISTS seen (day TEXT NOT NULL, symbol TEXT NOT NULL, signal TEXT NOT NULL, side INTEGER NOT NULL, ts INTEGER NOT NULL, price REAL,
    PRIMARY KEY (day, symbol, signal));
CREATE TABLE IF NOT EXISTS state (key TEXT PRIMARY KEY, value TEXT NOT NULL);
";

pub fn path(dir: &Path) -> PathBuf {
    dir.join("stock_algo.db")
}

pub fn open(dir: &Path) -> Res<Connection> {
    std::fs::create_dir_all(dir).map_err(text)?;
    let c = Connection::open(path(dir)).map_err(text)?;
    c.busy_timeout(std::time::Duration::from_secs(10)).map_err(text)?;
    c.pragma_update(None, "journal_mode", "WAL").map_err(text)?;
    c.execute_batch(SCHEMA).map_err(text)?;
    Ok(c)
}

// ---- rows ------------------------------------------------------------------------------------------------------------

fn body(t: &Trade) -> Value {
    let legs: Vec<Value> = t
        .legs
        .iter()
        .map(|g| json!({"q": g.q, "x": g.strike, "k": if g.call { "CE" } else { "PE" }, "e": g.expiry, "code": g.code, "in": g.entry, "now": g.now, "out": g.out}))
        .collect();
    json!({"style": t.style, "inst": t.inst, "code": t.code, "side": t.side, "lots": t.lots, "lot": t.lot, "legs": legs, "entry_day": t.entry_day, "slot": t.slot,
           "spot_in": t.spot_in, "spot": t.spot, "atr": t.atr, "nd": t.nd, "vix_in": t.vix_in, "stop": t.stop, "target": t.target, "pnl_stop": t.pnl_stop,
           "pnl_target": t.pnl_target, "risk": t.risk, "margin": t.margin, "pred": t.pred, "target_r": t.target_r, "risk_pct": t.risk_pct, "signal": t.signal,
           "expiry": t.expiry, "last_day": t.last_day, "mark": t.mark, "best": t.best, "worst": t.worst, "looked": t.looked, "says": t.says, "reason": t.reason, "gross": t.gross,
           "costs": t.costs, "r": t.r, "manager": t.manager})
}

fn read(r: &Row) -> rusqlite::Result<Trade> {
    let b: Value = serde_json::from_str(&r.get::<_, String>("body")?).unwrap_or(Value::Null);
    let f = |k: &str| b[k].as_f64().unwrap_or(0.0);
    let s = |k: &str| b[k].as_str().unwrap_or("").to_string();
    let legs = b["legs"].as_array().into_iter().flatten().map(|g| {
        let f = |k: &str| g[k].as_f64().unwrap_or(0.0);
        let s = |k: &str| g[k].as_str().unwrap_or("").to_string();
        Leg { q: f("q"), strike: f("x"), call: g["k"] == "CE", expiry: s("e"), code: s("code"), entry: f("in"), now: f("now"), out: g["out"].as_f64() }
    });
    Ok(Trade {
        id: r.get("id")?, sim: r.get("sim")?, symbol: r.get("symbol")?, status: r.get("status")?, entry_ts: r.get("entry_ts")?, exit_ts: r.get("exit_ts")?,
        net: r.get("net")?, twin: r.get("twin")?, legs: legs.collect(), style: s("style"), inst: s("inst"), code: s("code"), side: f("side"), lots: f("lots"),
        lot: f("lot"), entry_day: s("entry_day"), slot: f("slot"), spot_in: f("spot_in"), spot: f("spot"), atr: f("atr"), nd: f("nd"), vix_in: f("vix_in"),
        stop: b["stop"].as_f64(), target: b["target"].as_f64(), pnl_stop: b["pnl_stop"].as_f64(), pnl_target: b["pnl_target"].as_f64(), risk: f("risk"),
        margin: f("margin"), pred: f("pred"), target_r: f("target_r"), risk_pct: f("risk_pct"), signal: s("signal"), expiry: s("expiry"), last_day: s("last_day"),
        mark: f("mark"), best: f("best"), worst: f("worst"), looked: b["looked"].as_str().map(str::to_string), says: b["says"].as_str().map(str::to_string), reason: b["reason"].as_str().map(str::to_string),
        gross: b["gross"].as_f64(), costs: b["costs"].as_f64(), r: b["r"].as_f64(), manager: b["manager"].clone(),
    })
}

pub fn trades(c: &Connection, filter: &str) -> Res<Vec<Trade>> {
    let mut st = c.prepare(&format!("SELECT * FROM trades WHERE {filter} ORDER BY COALESCE(exit_ts, entry_ts), id")).map_err(text)?;
    let v = st.query_map([], read).map_err(text)?.collect::<rusqlite::Result<_>>().map_err(text);
    v
}

pub fn insert(c: &Connection, t: &Trade) -> Res<i64> {
    c.execute(
        "INSERT INTO trades (sim, symbol, status, entry_ts, exit_ts, net, twin, body) VALUES (?,?,?,?,?,?,?,?)",
        params![t.sim, t.symbol, t.status, t.entry_ts, t.exit_ts, t.net, t.twin, body(t).to_string()],
    )
    .map_err(text)?;
    Ok(c.last_insert_rowid())
}

pub fn save(c: &Connection, t: &Trade) -> Res<()> {
    c.execute("UPDATE trades SET status = ?, exit_ts = ?, net = ?, body = ? WHERE id = ?", params![t.status, t.exit_ts, t.net, body(t).to_string(), t.id]).map_err(text)?;
    Ok(())
}

pub fn decide(c: &Connection, ts: i64, sim: &str, piece: &str, what: &str) -> Res<()> {
    c.execute("INSERT INTO decisions (ts, sim, piece, text) VALUES (?,?,?,?)", params![ts, sim, piece, what]).map_err(text)?;
    Ok(())
}

pub fn set(c: &Connection, key: &str, v: &Value) -> Res<()> {
    c.execute("INSERT OR REPLACE INTO state (key, value) VALUES (?,?)", params![key, v.to_string()]).map_err(text)?;
    Ok(())
}

pub fn get(c: &Connection, key: &str) -> Value {
    c.query_row("SELECT value FROM state WHERE key = ?", [key], |r| r.get::<_, String>(0)).ok().and_then(|t| serde_json::from_str(&t).ok()).unwrap_or(Value::Null)
}

/// Marks a signal as seen; true the first time that day.
pub fn first_seen(c: &Connection, day: &str, symbol: &str, signal: &str, side: f64, ts: i64, price: f64) -> Res<bool> {
    let n = c.execute("INSERT OR IGNORE INTO seen (day, symbol, signal, side, ts, price) VALUES (?,?,?,?,?,?)", params![day, symbol, signal, side as i64, ts, price]).map_err(text)?;
    Ok(n > 0)
}

// ---- for the page ------------------------------------------------------------------------------------------------------

pub fn inst_name(k: &str) -> &'static str {
    match k {
        "buy" => "Bought option",
        "sell" => "Sold option",
        "debit_spread" => "Debit spread",
        "credit_spread" => "Credit spread",
        "short_strangle" => "Sold strangle",
        "short_straddle" => "Sold straddle",
        "iron_condor" => "Iron condor",
        "iron_butterfly" => "Iron butterfly",
        _ => "Trade",
    }
}

fn whole(x: f64) -> Value {
    if x.is_finite() { json!(x.round() as i64) } else { Value::Null }
}

fn two(x: f64) -> Value {
    if x.is_finite() { json!(rnd(x, 2)) } else { Value::Null }
}

fn plain(t: &Trade) -> Value {
    json!({"status": t.status, "net": whole(t.net.unwrap_or(t.mark)), "reason": t.reason, "exit_ts": t.exit_ts})
}

fn strike(x: f64) -> String {
    if x.fract().abs() < 1e-9 { format!("{x:.0}") } else { format!("{x:.1}") }
}

/// When its time is up, India time.
fn last_ts(t: &Trade) -> Option<i64> {
    let (h, m) = match t.style() {
        Style::BtstAm => super::MORNING,
        Style::Intraday | Style::Btst => super::DAY_END,
        _ => super::EVENING,
    };
    Some(dcore::clock::parse_date(&t.last_day)?.and_hms_opt(h, m, 0)?.and_utc().timestamp() - 19_800)
}

fn card(t: &Trade, copy: Option<&Trade>) -> Value {
    let legs: Vec<Value> = t
        .legs
        .iter()
        .map(|g| {
            let kind = if g.call { "CE" } else { "PE" };
            json!({"leg": format!("{}{:.0} {}{kind} {}", if g.q > 0.0 { "+" } else { "-" }, t.qty(), strike(g.strike), g.expiry.get(5..).unwrap_or("")),
                   "in": two(g.entry), "now": two(g.out.unwrap_or(g.now)),
                   "leg_spec": {"kind": if g.call { "U" } else { "L" }, "side": if g.q > 0.0 { "direct" } else { "inverse" }, "strike": g.strike, "expiry": g.expiry, "qty": t.qty()}})
        })
        .collect();
    let mut v = json!({"id": t.id, "piece": t.style, "style": t.style, "symbol": t.symbol, "name": format!("{}: {}", t.symbol, inst_name(&t.inst).to_lowercase()),
        "signal": t.signal, "side": if t.style() == Style::Neutral { 0 } else { t.side as i64 }, "lots": t.lots, "entry_ts": t.entry_ts, "spot_in": two(t.spot_in),
        "spot_now": two(t.spot), "legs": legs, "risk": whole(t.risk), "margin": whole(t.margin), "pred": two(t.pred), "stop": t.stop.map(two), "target": t.target.map(two),
        "pnl_stop": t.pnl_stop.map(whole), "pnl_target": t.pnl_target.map(whole), "target_r": t.target_r, "expiry": t.expiry, "last_day": t.last_day, "last_ts": last_ts(t),
        "mark": whole(t.mark), "status": t.status, "exit_ts": t.exit_ts, "spot_out": two(t.spot), "reason": t.reason, "costs": t.costs.map(whole),
        "net": t.net.map(whole), "r": t.r.map(two)});
    if let Some(c) = copy {
        v["plain"] = plain(c);
        v["says"] = json!(t.says);
    }
    if t.manager.is_array() {
        v["manager"] = t.manager.clone();
    }
    v
}

/// The books as the Algo page draws them. `today`: the first second of the day.
pub fn view(dir: &Path, today: i64) -> Res<Value> {
    let c = crate::db::open_read_only(&path(dir)).ok_or("the stock algo has not run on this machine yet")?;
    let all = trades(&c, "1=1")?;
    let copies: std::collections::HashMap<i64, &Trade> = all.iter().filter_map(|t| Some((t.twin?, t))).collect();
    let mut st = c.prepare("SELECT ts, piece, text FROM decisions WHERE sim = ? ORDER BY id DESC LIMIT 40").map_err(text)?;
    let mut out = vec![];
    for s in &SIMS {
        let mine: Vec<&Trade> = all.iter().filter(|t| t.sim == s.id).collect();
        let (open, closed): (Vec<&Trade>, Vec<&Trade>) = mine.into_iter().partition(|t| t.status == "open");
        let nets: Vec<f64> = closed.iter().map(|t| t.net.unwrap_or(0.0)).collect();
        let (mut eq, mut peak, mut fall) = (0.0f64, 0.0f64, 0.0f64);
        for n in &nets {
            eq += n;
            peak = peak.max(eq);
            fall = fall.min(eq - peak);
        }
        let decisions: Vec<Value> = st
            .query_map([s.id], |r| Ok(json!({"ts": r.get::<_, i64>(0)?, "piece": r.get::<_, String>(1)?, "text": r.get::<_, String>(2)?})))
            .map_err(text)?
            .collect::<rusqlite::Result<_>>()
            .map_err(text)?;
        let show = |t: &&Trade| card(t, copies.get(&t.id).copied());
        let sum = |f: &dyn Fn(&&Trade) -> f64, v: &[&Trade]| v.iter().map(f).sum::<f64>();
        let mut b = json!({"id": s.id, "profile": s.profile, "name": if s.profile == 6 { "Profile 6".to_string() } else { format!("P5 {}", s.name) }, "rules": rules(s),
            "off": !s.on && closed.is_empty() && open.is_empty(), "capital": CAPITAL, "net": whole(eq), "open_pnl": whole(sum(&|t| t.mark, &open)), "margin": whole(sum(&|t| t.margin, &open)),
            "today": whole(closed.iter().filter(|t| t.exit_ts.is_some_and(|x| x >= today)).map(|t| t.net.unwrap_or(0.0)).sum()),
            "trades": closed.len(), "open": open.len(), "dd": whole(fall),
            "won": if nets.is_empty() { Value::Null } else { json!(rnd(100.0 * nets.iter().filter(|n| **n > 0.0).count() as f64 / nets.len() as f64, 1)) },
            "positions": open.iter().map(show).collect::<Vec<_>>(), "closed": closed.iter().rev().take(60).map(show).collect::<Vec<_>>(), "decisions": decisions});
        if s.manager {
            let both: Vec<(&&Trade, &Trade)> = closed.iter().filter_map(|t| Some((t, *copies.get(&t.id).filter(|x| x.status == "closed")?))).collect();
            b["manager"] = json!({"trades": both.len(), "changed": both.iter().filter(|(t, _)| t.manager.is_array()).count(),
                "with": whole(both.iter().map(|(t, _)| t.net.unwrap_or(0.0)).sum()), "without": whole(both.iter().map(|(_, x)| x.net.unwrap_or(0.0)).sum())});
        }
        out.push(b);
    }
    let status = get(&c, "status");
    let scan = get(&c, "scan");
    Ok(json!({"ready": true, "sims": out, "status": if status.is_null() { json!({"state": "waiting"}) } else { status }, "scan": scan, "models": Map::<String, Value>::new()}))
}

/// Closes a trade: `fills` are the prices each leg was closed at.
pub fn close(t: &mut Trade, fills: &[f64], costs: f64, ts: i64, reason: &str) {
    for (g, x) in t.legs.iter_mut().zip(fills) {
        (g.out, g.now) = (Some(*x), *x);
    }
    let gross = t.gross_at();
    let net = gross - costs;
    (t.gross, t.costs, t.net, t.r) = (Some(rnd(gross, 2)), Some(rnd(costs, 2)), Some(rnd(net, 2)), Some(rnd(net / t.risk.max(1.0), 4)));
    (t.mark, t.exit_ts, t.reason, t.status) = (rnd(net, 2), Some(ts), Some(reason.into()), "closed".into());
}

/// The last session a trade may be open in: 0 the entry's own, 1 the next.
pub fn sessions_ahead(s: Style, at_close: bool) -> usize {
    match s {
        Style::Intraday => 0,
        Style::Btst | Style::BtstAm => 1,
        _ if at_close => HOLD,
        _ => HOLD - 1,
    }
}
