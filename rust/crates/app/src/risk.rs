//! The risk view across desks and the day rules' settings: GET /data/portfolio_risk, POST /data/day_rules.
//!
//! Each desk process writes a snapshot of its books (the profile books and SimLab) into the folder the desks share
//! (`misc::day_rules::shared_dir` of its database) every half minute, and the page adds up every desk's snapshot.

use std::time::{Duration, Instant};

use once_cell::sync::Lazy;
use parking_lot::Mutex;
use serde_json::{json, Value};
use server::DeskError;

use misc::day_rules::{self, BookPnl, DayRules};
use misc::portfolio_risk::{self as pr, BookRisk, DeskSnapshot, FnoTotals};

use crate::background::AlgoAdapter;
use crate::state::DeskState;

static LAST_WRITE: Lazy<Mutex<Option<Instant>>> = Lazy::new(|| Mutex::new(None));
const WRITE_EVERY: Duration = Duration::from_secs(30);
/// A desk whose snapshot is older than this does not count as known, for the totals of every index.
const FNO_MAX_AGE: i64 = 300;

fn golden_run() -> bool {
    opening::algo_live::PYTHON_SIZING.load(std::sync::atomic::Ordering::Relaxed)
}

impl DeskState {
    /// This desk's books: every profile book with open trades and SimLab (when it has open trades).
    pub fn risk_books(&self) -> Vec<BookRisk> {
        let symbol = dcore::underlyings::active().fo_symbol.to_string();
        let (frame, _) = self.active_chain_for_simlab(None);
        let now = self.now();
        let mut books = vec![];
        {
            let g = self.inner.lock();
            let e = g.simlab.risk_exposure();
            if e.positions > 0 {
                books.push(BookRisk { source: "simlab".into(), book: "SimLab".into(), underlying: symbol.clone(), spot: g.simlab.sim_spot, exposure: e });
            }
        }
        let ad = AlgoAdapter(self.arc());
        match self.algo_auto.live_risk_books(&ad, &now, frame.spot, Some(&*frame), frame.vix) {
            Ok(mut b) => books.append(&mut b),
            Err(e) => log::error!("risk view: algo books failed: {}", e.described()),
        }
        books
    }

    /// This desk's F&O books on paper added up: the algo's and the simulator's. None when one could not be read.
    fn fno_here(&self) -> Option<FnoTotals> {
        let mut t = match self.algo_auto.fno_totals(&AlgoAdapter(self.arc()), self.now().date_naive()) {
            Ok(t) => t,
            Err(e) => {
                log::error!("F&O totals: algo books failed: {}", e.described());
                return None;
            }
        };
        t.add(&self.inner.lock().simlab.fno_totals());
        t.finite()
    }

    /// The F&O totals of this desk and every index behind it, from the snapshots the desks write anyway: no desk and
    /// no broker is asked. None until each of them has written one lately.
    pub fn fno_everywhere(&self) -> Option<FnoTotals> {
        let mut desks = vec![dcore::underlyings::active().label.to_string()];
        if let Some(h) = self.hosted.lock().as_ref() {
            desks.extend(h.entries.iter().map(|e| e.label.clone()));
        }
        pr::fno_everywhere(&pr::read_snapshots(&self.shared_dir()), &desks, self.now().timestamp(), FNO_MAX_AGE)
    }

    fn risk_snapshot(&self) -> DeskSnapshot {
        let now = self.now();
        DeskSnapshot {
            desk: dcore::underlyings::active().label.to_string(),
            written_unix: now.timestamp(),
            written_at: dcore::clock::dt_iso(&now),
            books: self.risk_books(),
            fno: self.fno_here(),
        }
    }

    /// Write this desk's snapshot for the other desk to read: every half minute from the background beat, or now
    /// when `force`. Not for an in-memory desk (tests) or a golden run.
    pub fn write_risk_snapshot(&self, force: bool) {
        if self.memory_db() || golden_run() {
            return;
        }
        {
            let mut last = LAST_WRITE.lock();
            if !force && last.map(|t| t.elapsed() < WRITE_EVERY).unwrap_or(false) {
                return;
            }
            *last = Some(Instant::now());
        }
        let snap = self.risk_snapshot();
        if let Err(e) = pr::write_snapshot(&self.shared_dir(), &snap) {
            log::error!("risk view: writing this desk's snapshot failed: {e}");
        }
    }

    /// Where each of this desk's books stands against the day rules.
    fn day_rule_books(&self, rules: &DayRules) -> Vec<Value> {
        let today = self.now().date_naive();
        let mut out = vec![];
        let row = |book: &str, pnl: BookPnl| {
            let v = rules.check(pnl, 1, 0.0, false);
            json!({"book": book, "day": pnl.day.round(), "month": pnl.month.round(),
                   "state": if v.lots < 1 { "no new trades" } else { "open" }, "why": v.why})
        };
        // the simulator follows no day rules, so it has no row here
        let ad = AlgoAdapter(self.arc());
        match self.algo_auto.live_book_pnls(&ad, today) {
            Ok(list) => {
                for (id, name, pnl) in list {
                    out.push(row(&format!("{name} ({id})"), pnl));
                }
            }
            Err(e) => log::error!("day rules: algo books' P and L failed: {}", e.described()),
        }
        out
    }

    /// GET /data/portfolio_risk
    pub fn portfolio_risk_impl(&self) -> Result<Value, DeskError> {
        let dir = self.shared_dir();
        let mine = self.risk_snapshot();
        let mut snaps: Vec<DeskSnapshot> = pr::read_snapshots(&dir).into_iter().filter(|s| s.desk != mine.desk).collect();
        if !self.memory_db() && !golden_run() && !dcore::guest::on() {
            if let Err(e) = pr::write_snapshot(&dir, &mine) {
                log::error!("risk view: writing this desk's snapshot failed: {e}");
            }
        }
        let now = mine.written_unix;
        snaps.push(mine);
        snaps.sort_by(|a, b| a.desk.cmp(&b.desk));
        let view = pr::aggregate(&snaps, now);
        let rules = day_rules::load(&dir);
        Ok(json!({
            "desk": dcore::underlyings::active().label,
            "risk": view,
            "day_rules": rules,
            "day_rule_books": self.day_rule_books(&rules),
            "shared_dir": dir.display().to_string(),
        }))
    }

    /// POST /data/day_rules: save the day rules both desks follow.
    pub fn day_rules_save_impl(&self, body: &Value) -> Result<Value, DeskError> {
        if !body.is_object() {
            return Err(DeskError::bad("request body must be a JSON object"));
        }
        let dir = self.shared_dir();
        let mut rules = day_rules::load(&dir);
        let num = |k: &str| -> Result<Option<f64>, DeskError> {
            match body.get(k) {
                None | Some(Value::Null) => Ok(None),
                Some(v) => {
                    let x = match v {
                        Value::Number(n) => n.as_f64(),
                        Value::String(t) => t.trim().replace(',', "").parse::<f64>().ok(),
                        _ => None,
                    };
                    match x {
                        Some(x) if x.is_finite() && x >= 0.0 => Ok(Some(x)),
                        _ => Err(DeskError::bad(format!("{k} must be a number, 0 or more"))),
                    }
                }
            }
        };
        if let Some(x) = num("daily_loss")? {
            rules.daily_loss = x;
        }
        if let Some(x) = num("monthly_loss")? {
            rules.monthly_loss = x;
        }
        if let Some(x) = num("profit_stop")? {
            rules.profit_stop = x;
        }
        if let Some(x) = num("gap_factor")? {
            if x < 1.0 {
                return Err(DeskError::bad("gap_factor must be 1 or more"));
            }
            rules.gap_factor = x;
        }
        if let Some(v) = body.get("enabled") {
            rules.enabled = dcore::pyjson::truthy(v);
        }
        let saved = day_rules::save(&dir, &rules).map_err(|e| DeskError::bad(format!("could not save the day rules: {e}")))?;
        let now = self.now();
        let text = format!(
            "Day rules saved: daily loss limit Rs {:.0}, monthly loss limit Rs {:.0}, profit stop Rs {:.0}, overnight gap allowance {:.2}x{}.",
            saved.daily_loss,
            saved.monthly_loss,
            saved.profit_stop,
            saved.gap_factor,
            if saved.enabled { "" } else { " (switched off)" }
        );
        self.inner.lock().note(&now, "algo", &text, vec![]);
        self.mark_dirty();
        Ok(json!({"day_rules": saved}))
    }
}
