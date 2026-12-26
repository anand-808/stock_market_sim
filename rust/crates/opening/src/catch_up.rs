//! The profile books after a stretch without prices (`dcore::gaps`): what each open trade did in the minutes nobody
//! looked, and what was not traded meanwhile.
//!
//! The directional trades need little: every step already goes through all of the index's minutes since the last one,
//! so a stop crossed at 10:42 is found at 12:01 too. Added here are the trades whose stop and target are rupees of the
//! whole position (the contracts' own minutes are read for them), a premium stop, options that expired meanwhile, the
//! list of signals that came and went, and the multi-day decision made again when it is not too late for it.
//!
//! Whatever was reached is closed at the prices of now: nobody could have traded at the old ones. Nothing is ever
//! opened at an old price.

use std::collections::HashMap;

use chrono::{Duration, NaiveDate, NaiveTime, Timelike};
use dcore::clock::{combine, date_iso, session_bounds};
use dcore::gaps::{self, Gap, Late, Leg, Minutes, Report};
use dcore::num::{py_max, py_min};
use dcore::pyjson::fnum;
use misc::npcore::{from_minutes, to_days, Bars, OPEN_MIN};
use serde_json::{json, Map, Value};

use crate::algo_auto::{utc_of_minute, Row};
use crate::algo_live::{
    close_step, floor_of, gf, has_model, inst_name, is_twin, rf, rf0, ri, rs, rt, rule_window, Ctx, LiveSims, DEDUPE_MIN, EOD_BAR, INTRADAY_RULES, MD_BE, MD_SLOTS,
};
use crate::util::{fmt, PyErr, PyResult};

/// An option as the books name it: expiry, strike and whether it is a call.
pub type Contract = (NaiveDate, u64, bool);
/// Each contract's minutes through the gap. One that could not be read is not in it.
pub type ContractMinutes = HashMap<Contract, Minutes>;

/// A multi-day decision is made again at most this long after its time, and not after [`LATE_UNTIL`].
const LATE_MINUTES: i64 = 120;
const LATE_UNTIL: (u32, u32) = (15, 0);
/// Signals named in the report at most.
const MOST_MISSED: usize = 12;
/// A trade whose stop was reached but whose options have no price now is tried again for this long.
pub const WAIT_MINUTES: i64 = 15;

pub fn contract(e: NaiveDate, strike: f64, call: bool) -> Contract {
    (e, (strike + 0.0).to_bits(), call)
}

/// A gap the next step has to go through.
pub struct Pending {
    pub gap: Gap,
    /// the desk itself was off (otherwise it ran without prices)
    pub off: bool,
    pub minutes: ContractMinutes,
    /// why the contracts' minutes could not be read, if they could not
    pub unread: Option<String>,
}

/// What a trade reached in the gap.
struct Reached {
    reason: &'static str,
    at: i64,
    then: f64,
    why: String,
}

fn rule_words(rule: &str, side: i64) -> String {
    let name = match rule {
        "rsi_reversal_5m" => "RSI reversal",
        "ema_cross_5m" => "EMA cross",
        "vwap_pullback" => "VWAP pullback",
        "supertrend_15m" => "Supertrend",
        "orb_15m" => "opening range breakout",
        "bb_squeeze_15m" => "Bollinger squeeze",
        other => other,
    };
    format!("{name} {}", if side > 0 { "up" } else { "down" })
}

fn legs_of(r: &Row) -> Vec<Map<String, Value>> {
    LiveSims::parse_legs(r).unwrap_or_default()
}

fn contract_of(g: &Map<String, Value>) -> Option<Contract> {
    let e = dcore::clock::parse_date(g.get("e")?.as_str()?)?;
    Some(contract(e, gf(g, "x"), g.get("k")?.as_str()? == "CE"))
}

impl LiveSims {
    /// The option contracts whose minutes the catch-up needs: those of the open trades that have not expired.
    pub fn contracts_open(&self, today: NaiveDate) -> PyResult<Vec<Contract>> {
        let mut out: Vec<Contract> = vec![];
        for r in self.rows("status = 'open'", &[])? {
            for c in legs_of(&r).iter().filter_map(contract_of) {
                if c.0 >= today && !out.contains(&c) {
                    out.push(c);
                }
            }
        }
        Ok(out)
    }

    /// The first half of the catch-up, before the step looks at the trades: positions with their stop and target in
    /// rupees, and options that expired in the gap. Returns the trades closed and whether one of them still waits for a
    /// price.
    pub(crate) fn catch_up_positions(&mut self, p: &Pending, ctx: &Ctx, report: &mut Report) -> PyResult<(Vec<Row>, bool)> {
        let (mut closed, mut waits) = (vec![], false);
        let open: Vec<Row> = self.rows("status = 'open'", &[])?.into_iter().filter(|r| ri(r, "entry_ts").unwrap_or(i64::MAX) < p.gap.to.timestamp()).collect();
        report.checked = open.iter().filter(|r| !is_twin(r)).count();
        for pos in &open {
            if self.settle_expired(pos, ctx, &mut closed)? {
                continue;
            }
            if rs(pos, "kind") == "directional" {
                continue; // the step itself goes through the index's minutes
            }
            let mut legs = legs_of(pos);
            let Some(series) = self.series(pos, &legs, p, report) else { continue };
            let (got, upd) = self.reached(pos, &series, ctx);
            if !upd.is_empty() {
                self.update(&pos["id"], &upd)?;
            }
            let Some(got) = got else { continue };
            let mut pos = pos.clone();
            pos.extend(upd.into_iter().map(|(k, v)| (k.to_string(), v)));
            match self.value(&mut legs, ctx, false) {
                Some(v) => closed.push(self.close_late(&pos, legs, v, got, ctx)?),
                None => waits = true,
            }
        }
        Ok((closed, waits))
    }

    /// The second half, after the step: a single option's premium stop.
    pub(crate) fn catch_up_premium(&mut self, p: &Pending, ctx: &Ctx, report: &mut Report) -> PyResult<(Vec<Row>, bool)> {
        let (mut closed, mut waits) = (vec![], false);
        for pos in self.rows("status = 'open' AND kind = 'directional' AND prem_stop IS NOT NULL", &[])? {
            let mut legs = legs_of(&pos);
            let (Some(ps), 1) = (rf(&pos, "prem_stop"), legs.len()) else { continue };
            if ri(&pos, "entry_ts").unwrap_or(i64::MAX) >= p.gap.to.timestamp() {
                continue;
            }
            let (q, entry) = (gf(&legs[0], "q"), gf(&legs[0], "in"));
            let Some(series) = self.series(&pos, &legs, p, report) else { continue };
            // the option's price behind each P and L of the one leg
            let hit = series.iter().map(|(t, v)| (*t, *v, entry + v / q)).find(|(_, _, px)| if q > 0.0 { *px <= ps } else { *px >= ps });
            let Some((at, then, px)) = hit else { continue };
            let why = format!("The option's price {} reached the premium stop {} at {}, while the desk had no prices.", fmt(px, ".2f"), fmt(ps, ".2f"), gaps::when(at, &ctx.now));
            match self.value(&mut legs, ctx, false) {
                Some(v) => closed.push(self.close_late(&pos, legs, v, Reached { reason: "premium_stop", at, then, why }, ctx)?),
                None => waits = true,
            }
        }
        Ok((closed, waits))
    }

    fn close_late(&self, pos: &Row, legs: Vec<Map<String, Value>>, v: f64, got: Reached, ctx: &Ctx) -> PyResult<Row> {
        let mut row = self.close(pos, legs, v, got.reason, &got.why, ctx)?;
        row.insert("late_at".into(), json!(got.at));
        row.insert("late_then".into(), fnum(got.then));
        Ok(row)
    }

    /// The position's P and L minute by minute through the gap (None, and a line in the report, when its options'
    /// minutes are not there).
    fn series(&self, pos: &Row, legs: &[Map<String, Value>], p: &Pending, report: &mut Report) -> Option<Vec<(i64, f64)>> {
        let parts: Option<Vec<Leg>> = legs.iter().map(|g| Some(Leg { qty: gf(g, "q"), entry: gf(g, "in"), minutes: p.minutes.get(&contract_of(g)?)? })).collect();
        let from = p.gap.from.timestamp().max(ri(pos, "entry_ts").unwrap_or(0)).div_euclid(60) * 60;
        let got = parts.map(|parts| gaps::worth(&parts, from, p.gap.to.timestamp())).filter(|s| !s.is_empty());
        if got.is_none() && !is_twin(pos) {
            let why = p.unread.clone().unwrap_or_else(|| "its options did not trade in those minutes".into());
            report.unsure.push(format!("{}, {}: held to its stop and target at the prices of now only ({why})", self.sim_name(rs(pos, "sim")), inst_name(rs(pos, "name"))));
        }
        got
    }

    /// Goes through the minutes of a position whose stop and target are rupees, with the rules `manage` has.
    fn reached(&self, pos: &Row, series: &[(i64, f64)], ctx: &Ctx) -> (Option<Reached>, Vec<(&'static str, Value)>) {
        let mut row = pos.clone();
        let target = rf(pos, "pnl_target").unwrap_or(f64::NAN);
        let strategy = rs(pos, "kind") == "strategy";
        let entry = ri(pos, "entry_ts").unwrap_or(0);
        let (mut hi, mut lo, mut armed_now) = (rf0(pos, "mfe"), rf0(pos, "mae"), false);
        let mut got = None;
        for &(t, v) in series {
            (hi, lo) = (py_max(hi, v), py_min(lo, v));
            let floor = if strategy { floor_of(&row) } else { rf(pos, "pnl_stop").unwrap_or(f64::NAN) };
            let at = gaps::when(t, &ctx.now);
            let rupees = |x: f64| fmt(x, ",.0f");
            if v <= floor {
                let reason = if strategy && rt(&row, "armed") && floor == 0.0 { "breakeven" } else { "stop" };
                let words = if reason == "breakeven" { "its cost, where its stop was".to_string() } else { format!("its stop of Rs {}", rupees(floor)) };
                got = Some(Reached { reason, at: t, then: v, why: format!("The position's P and L, Rs {}, fell to {words} at {at}, while the desk had no prices.", rupees(v)) });
            } else if v >= target {
                got = Some(Reached { reason: "target", at: t, then: v, why: format!("The position's P and L, Rs {}, reached its target of Rs {} at {at}, while the desk had no prices.", rupees(v), rupees(target)) });
            } else if strategy && !rt(&row, "armed") {
                // the closing check of a day that was missed: at +1.5R the stop moves to cost
                let local = t + crate::algo_live::IST;
                let day_close = local.div_euclid(86_400) * 86_400 + close_step().num_seconds_from_midnight() as i64;
                if local >= day_close && entry + crate::algo_live::IST < day_close && v >= MD_BE * rf(pos, "risk").unwrap_or(f64::NAN) {
                    row.insert("armed".into(), json!(1));
                    armed_now = true;
                }
            }
            if got.is_some() {
                break;
            }
        }
        let mut upd = vec![("mfe", fnum(hi)), ("mae", fnum(lo))];
        if armed_now {
            upd.push(("armed", json!(1)));
        }
        (got, upd)
    }

    /// Options that expired before today: settled at that day's price (`clock::settled_at`). Returns whether the trade was one.
    fn settle_expired(&self, pos: &Row, ctx: &Ctx, closed: &mut Vec<Row>) -> PyResult<bool> {
        let mut legs = legs_of(pos);
        let gone: Vec<NaiveDate> = legs.iter().filter_map(contract_of).map(|c| c.0).filter(|e| *e < ctx.today).collect();
        let Some(first) = gone.iter().min().copied() else { return Ok(false) };
        let Some(m1) = ctx.m1 else { return Ok(true) };
        let mut total = 0.0;
        for g in legs.iter_mut() {
            let Some((e, _, call)) = contract_of(g) else { return Ok(true) };
            let x = gf(g, "x");
            let px = if e < ctx.today {
                let Some(close) = close_of(m1, e) else { return Ok(true) };
                py_max(if call { close - x } else { x - close }, 0.0)
            } else {
                match (ctx.quote)(e, x, call).map(|q| q.mid).filter(|m| m.is_finite()) {
                    Some(m) => m,
                    None => return Ok(true), // its later leg has no price yet: the next step tries again
                }
            };
            g.insert("now".into(), fnum(px));
            total += gf(g, "q") * (px - gf(g, "in"));
        }
        let why = format!("Its options expired on {} while the desk had no prices: settled at {}.", first.format("%-d %b"), if first >= dcore::clock::LATE_PRICES_FROM { "its average of 15:00 to 15:30" } else { "that day's close" });
        let at = session_bounds(first, ctx.cfg).1.timestamp();
        closed.push(self.close_late(pos, legs, total, Reached { reason: "expiry", at, then: total, why }, ctx)?);
        Ok(true)
    }

    /// The signals and decisions of the gap that nobody could take, and the multi-day decision to make again now.
    pub(crate) fn missed(&mut self, p: &Pending, ctx: &Ctx, report: &mut Report) -> PyResult<Option<String>> {
        let (Some(m1), Some(panel)) = (ctx.m1, ctx.p) else { return Ok(None) };
        let (from, to) = (p.gap.from.timestamp(), p.gap.to.timestamp());
        let seen: Vec<usize> = (0..m1.len()).filter(|&k| (from..to - 60).contains(&utc_of_minute(m1.ts[k]))).collect();
        let mut found: Vec<(i64, String)> = vec![];
        if self.models.as_ref().is_some_and(|m| m.intraday.is_some()) {
            for rule in INTRADAY_RULES {
                let (lo, hi) = rule_window(rule);
                let window = |t: NaiveTime| t.hour() as i64 * 60 + t.minute() as i64 - OPEN_MIN - 1;
                let (long_, short_) = misc::nprules::signal(rule, panel, m1).ok_or_else(|| PyErr::key(rule.to_string()))?;
                let mut last: HashMap<i64, i64> = HashMap::new();
                for &k in &seen {
                    if !(window(lo)..=window(hi)).contains(&m1.minute[k]) || long_[k] == short_[k] {
                        continue;
                    }
                    let side = if long_[k] { 1 } else { -1 };
                    if last.get(&side).is_some_and(|t| m1.ts[k] - t <= DEDUPE_MIN && t.div_euclid(1440) == m1.ts[k].div_euclid(1440)) {
                        continue;
                    }
                    last.insert(side, m1.ts[k]);
                    let utc = utc_of_minute(m1.ts[k]) + 60;
                    found.push((utc, format!("{} {}", gaps::when(utc, &ctx.now), rule_words(rule, side))));
                }
            }
        }
        for d in p.gap.days(&self.holidays) {
            let slot = |t: &str| NaiveTime::parse_from_str(t, "%H:%M").map(|t| combine(d, t, ctx.cfg).timestamp() + 60).unwrap_or(0);
            if has_model("btst") && (from..to).contains(&slot(EOD_BAR)) {
                found.push((slot(EOD_BAR), format!("{} the look for overnight trades", gaps::when(slot(EOD_BAR), &ctx.now))));
            }
        }
        found.sort();
        let more = found.len().saturating_sub(MOST_MISSED);
        report.missed.extend(found.into_iter().take(MOST_MISSED).map(|x| x.1));
        if more > 0 {
            report.missed.push(format!("and {more} more"));
        }
        self.late_slot(p, ctx, report)
    }

    /// The latest multi-day decision of today that fell in the gap, when it can still be made: on the prices of now, and
    /// the model takes the trade only if it still likes it.
    fn late_slot(&mut self, p: &Pending, ctx: &Ctx, report: &mut Report) -> PyResult<Option<String>> {
        if !self.models.as_ref().is_some_and(|m| m.multiday.is_some()) {
            return Ok(None);
        }
        let mut again = None;
        let until = NaiveTime::from_hms_opt(LATE_UNTIL.0, LATE_UNTIL.1, 0).expect("a time");
        for (slot, at) in MD_SLOTS.iter().rev() {
            let due = combine(ctx.today, NaiveTime::parse_from_str(at, "%H:%M").expect("a time"), ctx.cfg) + Duration::minutes(1);
            if due < p.gap.from || due >= p.gap.to - Duration::minutes(1) || self.state(&format!("md_{}_{slot}", date_iso(ctx.today)), None)?.is_some() {
                continue;
            }
            // a later decision that is about to come, or that was made again here, stands for this one too
            let next_soon = MD_SLOTS.iter().any(|(_, t)| {
                let t = combine(ctx.today, NaiveTime::parse_from_str(t, "%H:%M").expect("a time"), ctx.cfg);
                t >= ctx.now && t - ctx.now < Duration::minutes(15)
            });
            if again.is_none() && !next_soon && ctx.now.time() < until && ctx.now - due <= Duration::minutes(LATE_MINUTES) {
                again = Some(slot.to_string());
                report.again.push(format!("the {at} multi-day decision, made at {} on fresh prices", ctx.now.format("%H:%M")));
            } else {
                report.missed.push(format!("{at} multi-day decision"));
            }
        }
        Ok(again)
    }

    /// A closed row of the catch-up as the report has it (None for a manager's comparison copy).
    pub(crate) fn late_of(&self, r: &Row, now: i64) -> Option<Late> {
        (!is_twin(r)).then(|| Late {
            book: self.sim_name(rs(r, "sim")),
            trade: inst_name(rs(r, "name")),
            reason: rs(r, "reason").to_string(),
            at: ri(r, "late_at").unwrap_or(now),
            then: rf(r, "late_then"),
            now: rf(r, "net").unwrap_or(f64::NAN),
        })
    }
}

/// The index's last price on a day of the minute bars.
fn close_of(m1: &Bars, day: NaiveDate) -> Option<f64> {
    let d = to_days(day);
    // a day that stops early (the desk's own ticks) has no close
    let k = m1.day.iter().rposition(|x| *x == d)?;
    let first = m1.day.iter().position(|x| *x == d)?;
    let whole = m1.minute[k] >= 370 || from_minutes(m1.ts[k]).time() >= NaiveTime::from_hms_opt(15, 25, 0)?;
    whole.then(|| dcore::clock::settled_at(day, (first..=k).map(|i| (from_minutes(m1.ts[i]).time(), m1.c[i]))))?
}
