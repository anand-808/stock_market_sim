//! Once, and only when asked for: the open trades of the profile books are taken through the minutes in which their option
//! had no price, and what reached its stop, its target or its last day then is closed at that minute and its price.
//!
//! Until 28 Dec 2026 the books priced their open trades from the chain the models read, [`SEEN_EACH_SIDE`] strikes each
//! side of the money. An option further away than that had no price: its trade kept an old P and L and passed its stop
//! and target unseen. `AlgoAuto::hold` ended that. This goes back over what was missed, on the contracts' own 1-minute
//! prices. It runs when the file [`ASK`] is in the desks' shared folder, on the first step with live prices, once for a
//! database. Without the file such a trade closes at the price of the first step that sees it, like any late one.
//!
//! Only minutes the books could not see decide anything: in the others they looked for themselves.

use chrono::{Duration, NaiveTime};
use dcore::clock::{combine, date_iso, market_zone, Dt};
use dcore::gaps::{self, Candle, Leg, Minutes, CARRY_MINUTES};
use dcore::num::{py_max, py_min};
use dcore::pyjson::fnum;
use serde_json::{json, Map, Value};
use store::history_days::IndstocksHistory;

use crate::algo_auto::{AlgoDesk, Row};
use crate::algo_live::{close_step, floor_of, gf, inst_name, is_twin, rf, rf0, ri, rs, rt, Ctx, LiveSims, MD_BE};
use crate::catch_up::{contract, Contract, ContractMinutes};
use crate::util::{fmt, PyErr, PyResult};

/// The file that asks for it, in the folder the desks share.
pub const ASK: &str = "replay_unseen";
/// The mark that this database has been gone through.
pub const DONE: &str = "unseen_replayed";
/// The strikes each side of the money the books saw (`IndstocksOptions::strikes_each_side`).
pub const SEEN_EACH_SIDE: f64 = 20.0;
/// The broker's history is asked for this many times, a minute apart; then the books go on without the replay.
const TRIES: i64 = 10;

/// Whether the replay is asked for and has not run on this database.
pub fn due(state: &dyn AlgoDesk) -> PyResult<bool> {
    if !state.shared_dir().is_some_and(|d| d.join(ASK).exists()) {
        return Ok(false);
    }
    let Some(store) = state.store() else { return Ok(false) };
    let done = gaps::marked(&store.conn(), DONE)?;
    Ok(done.is_none())
}

/// Where a trade ended while nobody saw it.
struct End {
    reason: &'static str,
    /// the end of the minute that did it
    at: i64,
    why: String,
}

fn legs_of(r: &Row) -> Vec<Map<String, Value>> {
    LiveSims::parse_legs(r).unwrap_or_default()
}

fn contract_of(g: &Map<String, Value>) -> Option<Contract> {
    Some(contract(dcore::clock::parse_date(g.get("e")?.as_str()?)?, gf(g, "x"), g.get("k")?.as_str()? == "CE"))
}

/// The candle of the minute beginning at `t`, or the last one before it that may still stand for the price.
fn candle(m: &Minutes, t: i64) -> Option<Candle> {
    m.range(t - CARRY_MINUTES * 60..=t).next_back().map(|x| *x.1)
}

/// Whether the books had no price for one of these options with the index at `spot`.
fn out_of_sight(legs: &[Map<String, Value>], spot: f64) -> bool {
    let u = dcore::underlyings::active();
    let money = u.round_strike(spot);
    legs.iter().any(|g| (gf(g, "x") - money).abs() > SEEN_EACH_SIDE * u.strike_step + 1e-6)
}

impl LiveSims {
    /// The open trades that were out of sight at some minute since they opened.
    fn once_out_of_sight(&self, index: &Minutes) -> PyResult<Vec<Row>> {
        let rows = self.rows("status = 'open'", &[])?;
        Ok(rows.into_iter().filter(|r| {
            let legs = legs_of(r);
            index.range(ri(r, "entry_ts").unwrap_or(i64::MAX)..).any(|(_, c)| out_of_sight(&legs, c.close))
        }).collect())
    }

    /// Goes through the trades up to `until`, closes what had ended and returns the rows as they were with the rows closed.
    pub fn replay_unseen(&self, index: &Minutes, minutes: &ContractMinutes, until: i64) -> PyResult<Vec<(Row, Row)>> {
        let mut out = vec![];
        for pos in self.once_out_of_sight(index)? {
            let mut legs = legs_of(&pos);
            let from = ri(&pos, "entry_ts").unwrap_or(0).div_euclid(60) * 60 + 60;
            let series: Option<Vec<Leg>> = legs.iter().map(|g| Some(Leg { qty: gf(g, "q"), entry: gf(g, "in"), minutes: minutes.get(&contract_of(g)?)? })).collect();
            let Some(series) = series.map(|p| gaps::worth(&p, from, until)).filter(|s| !s.is_empty()) else {
                log::warn!("unseen minutes: no 1-minute prices for trade {}: it stays as it is", pos["id"]);
                continue;
            };
            // (end of the minute, P and L, the index's candle, unseen)
            let looks: Vec<(i64, f64, Candle, bool)> = series.iter().filter_map(|&(t, v)| {
                let c = candle(index, t - 60)?;
                Some((t, v, c, out_of_sight(&legs, c.close)))
            }).collect();
            let (end, hi, lo) = if rs(&pos, "kind") == "directional" { self.ended_on_index(&pos, &legs, index, &looks) } else { self.ended_on_result(&pos, &looks) };
            let mut pos = pos;
            let was = pos.clone();
            pos.insert("mfe".into(), fnum(hi));
            pos.insert("mae".into(), fnum(lo));
            let Some(end) = end else {
                self.update(&pos["id"], &[("mfe", fnum(hi)), ("mae", fnum(lo))])?;
                continue;
            };
            let mut v = 0.0;
            for g in legs.iter_mut() {
                let px = contract_of(g).and_then(|c| candle(minutes.get(&c)?, end.at - 60)).map(|c| c.close).ok_or_else(|| PyErr::value("a minute lost its price"))?;
                g.insert("now".into(), fnum(px));
                v += gf(g, "q") * (px - gf(g, "in"));
            }
            let now = chrono::DateTime::from_timestamp(end.at, 0).unwrap_or_default().with_timezone(&market_zone(&self.cfg));
            let spot = candle(index, end.at - 60).map(|c| c.close).unwrap_or(f64::NAN);
            let nothing = |_, _, _| None;
            let ctx = Ctx::new(now, None, None, 0, spot, &nothing, None, None, None, None, None, &[], &[], &self.holidays, &self.cfg, &[]);
            let mut closed = self.close(&pos, legs, v, end.reason, &end.why, &ctx)?;
            closed.insert("exit_ts".into(), json!(end.at));
            out.push((was, closed));
        }
        Ok(out)
    }

    /// A position whose stop and target are rupees: (its end, best, worst). The stop moves to cost after a close at +1.5R
    /// here as it does live, whether or not the books saw that close.
    fn ended_on_result(&self, pos: &Row, looks: &[(i64, f64, Candle, bool)]) -> (Option<End>, f64, f64) {
        let mut row = pos.clone();
        let strategy = rs(pos, "kind") == "strategy";
        let target = rf(pos, "pnl_target").unwrap_or(f64::NAN);
        let (entry, last) = (ri(pos, "entry_ts").unwrap_or(0), ri(pos, "last_ts").unwrap_or(i64::MAX));
        // a stop the trade manager moved is not the one the trade began with: only what came after the last look counts
        let first = if rt(pos, "moved") { looks.iter().rposition(|l| !l.3).map_or(0, |k| k + 1) } else { 0 };
        if first == 0 && strategy {
            row.insert("armed".into(), json!(0));
        }
        let (mut hi, mut lo) = (rf0(pos, "mfe"), rf0(pos, "mae"));
        let rupees = |x: f64| fmt(x, ",.0f");
        for &(t, v, _, unseen) in &looks[first..] {
            let local = self.local(t);
            let day_close = combine(local.date_naive(), close_step(), &self.cfg).timestamp();
            if unseen && !last_minutes(&local) {
                (hi, lo) = (py_max(hi, v), py_min(lo, v));
                let floor = if strategy { floor_of(&row) } else { rf(pos, "pnl_stop").unwrap_or(f64::NAN) };
                let when = self.when(t);
                let end = |reason, what: String| End { reason, at: t, why: format!("The position's P and L on the option's 1-minute prices, Rs {}, {what} at {when}. The desk had no price for the option then: its strike was too far from the index.", rupees(v)) };
                if v <= floor {
                    let cost = strategy && rt(&row, "armed") && floor == 0.0;
                    return (Some(end(if cost { "breakeven" } else { "stop" }, format!("fell to its stop of Rs {}", rupees(floor)))), hi, lo);
                }
                if v >= target {
                    return (Some(end("target", format!("reached its target of Rs {}", rupees(target)))), hi, lo);
                }
                if t >= last {
                    return (Some(end(if strategy { "expiry" } else { "time" }, "was taken as its planned time ended".into())), hi, lo);
                }
            }
            if strategy && t >= day_close && entry < day_close && v >= MD_BE * rf(pos, "risk").unwrap_or(f64::NAN) {
                row.insert("armed".into(), json!(1));
            }
        }
        (None, hi, lo)
    }

    /// A trade whose stop and target are levels of the index. A level crossed while its option had no price was noticed but
    /// could not be acted on, so the books' own look at the index still stands before that minute (`checked_ts`).
    fn ended_on_index(&self, pos: &Row, legs: &[Map<String, Value>], index: &Minutes, looks: &[(i64, f64, Candle, bool)]) -> (Option<End>, f64, f64) {
        let up = ri(pos, "side").unwrap_or(0) > 0;
        let (stop, target) = (rf(pos, "stop").unwrap_or(f64::NAN), rf(pos, "target").unwrap_or(f64::NAN));
        let (checked, last) = (ri(pos, "checked_ts").unwrap_or(0), ri(pos, "last_ts").unwrap_or(i64::MAX));
        let u = dcore::underlyings::active().spoken();
        let crossed = index.range(checked + 1..).filter(|(t, _)| !last_minutes(&self.local(**t + 60))).find_map(|(t, c)| {
            let (reason, level) = if *t >= last {
                ("time", f64::NAN)
            } else if if up { c.low <= stop } else { c.high >= stop } {
                (if rt(pos, "moved") { "trail" } else { "stop" }, stop)
            } else if if up { c.high >= target } else { c.low <= target } {
                ("target", target)
            } else {
                return None;
            };
            Some((*t + 60, reason, level))
        });
        // the first minute from there on in which the option traded
        let crossed = crossed.and_then(|(t, reason, level)| {
            let l = looks.iter().find(|l| l.0 >= t).filter(|l| l.3)?;
            let what = if reason == "time" { "The planned holding time ended".to_string() } else { format!("{u} reached the {reason} level {}", fmt(level, ",.1f")) };
            Some(End { reason, at: l.0, why: format!("{what} at {}. The desk had no price for the option then: its strike was too far from the index.", self.when(t)) })
        });
        let halved = rf(pos, "prem_stop").filter(|_| legs.len() == 1).and_then(|ps| {
            let (q, paid) = (gf(&legs[0], "q"), gf(&legs[0], "in"));
            let l = looks.iter().filter(|l| l.3 && !last_minutes(&self.local(l.0))).find(|l| if q > 0.0 { paid + l.1 / q <= ps } else { paid + l.1 / q >= ps })?;
            Some(End { reason: "premium_stop", at: l.0, why: format!("The option's 1-minute price {} reached the premium stop {} at {}. The desk had no price for it then: its strike was too far from the index.", fmt(paid + l.1 / q, ".2f"), fmt(ps, ".2f"), self.when(l.0)) })
        });
        let end = [crossed, halved].into_iter().flatten().min_by_key(|e| e.at);
        let upto = end.as_ref().map_or(i64::MAX, |e| e.at);
        let seen = looks.iter().filter(|l| l.3 && l.0 <= upto);
        let (hi, lo) = seen.fold((rf0(pos, "mfe"), rf0(pos, "mae")), |(h, l), x| (py_max(h, x.1), py_min(l, x.1)));
        (end, hi, lo)
    }

    fn local(&self, t: i64) -> Dt {
        chrono::DateTime::from_timestamp(t, 0).unwrap_or_default().with_timezone(&market_zone(&self.cfg))
    }

    fn when(&self, t: i64) -> String {
        self.local(t).format("%-d %b %H:%M").to_string()
    }
}

/// The books close nothing on the last two minutes of a day.
fn last_minutes(end: &Dt) -> bool {
    end.time() > NaiveTime::from_hms_opt(15, 28, 0).expect("a time")
}

/// Runs the replay for one desk. `Err`: the broker's history did not come, to be tried again.
pub fn run(state: &dyn AlgoDesk, live: &LiveSims, now: &Dt) -> PyResult<Vec<(Row, Row)>> {
    let feed = state.history_feed().ok_or_else(|| PyErr::value("no broker history"))?;
    let today = now.date_naive();
    let until = now.timestamp().div_euclid(60) * 60;
    let open = live.rows("status = 'open'", &[])?;
    let Some(first) = open.iter().filter_map(|r| ri(r, "entry_ts")).min() else { return Ok(vec![]) };
    let days: Vec<_> = {
        let (mut d, mut out) = (live.local(first).date_naive(), vec![]);
        while d <= today {
            if dcore::calendar::is_session_day(d, &live.holidays) {
                out.push(d);
            }
            d += Duration::days(1);
        }
        out
    };
    let hist = IndstocksHistory::new(&*feed, &live.cfg);
    let und = dcore::underlyings::active();
    let code = if und.is_nifty() { store::chart_data::NIFTY_CODE.to_string() } else { und.index_code() };
    let index = hist.minutes(std::slice::from_ref(&code), &days).map_err(PyErr::value)?.swap_remove(&code).unwrap_or_default();
    if index.is_empty() {
        return Err(PyErr::value("the index's minutes did not come"));
    }
    let mut want: Vec<(Contract, String)> = vec![];
    for c in live.once_out_of_sight(&index)?.iter().flat_map(legs_of).filter_map(|g| contract_of(&g)) {
        if c.0 >= today && !want.iter().any(|w| w.0 == c) {
            let kind = if c.2 { dcore::model::Kind::Upper } else { dcore::model::Kind::Lower };
            if let Some(code) = state.fno_code(c.0, f64::from_bits(c.1), kind).filter(|x| !x.is_empty()) {
                want.push((c, code));
            }
        }
    }
    let codes: Vec<String> = want.iter().map(|w| w.1.clone()).collect();
    let mut got = if codes.is_empty() { Default::default() } else { hist.minutes(&codes, &days).map_err(PyErr::value)? };
    let minutes: ContractMinutes = want.into_iter().filter_map(|(c, code)| Some((c, got.swap_remove(&code)?))).collect();
    let done = live.replay_unseen(&index, &minutes, until)?;
    for (was, closed) in &done {
        log::warn!("unseen minutes: trade {} closed at {}: {}, net Rs {} (it stood at Rs {})", was["id"], live.when(ri(closed, "exit_ts").unwrap_or(0)),
            rs(closed, "reason"), fmt(rf0(closed, "net"), ",.0f"), fmt(rf0(was, "mark"), ",.0f"));
    }
    if let Some(dir) = state.shared_dir() {
        let list: Vec<Value> = done.iter().map(|(w, c)| json!({"id": w["id"], "book": w["sim"], "copy": is_twin(w), "trade": inst_name(rs(w, "name")), "day": date_iso(live.local(ri(w, "entry_ts").unwrap_or(0)).date_naive()),
            "legs": legs_of(w), "stood_at": w["mark"], "closed_at": live.when(ri(c, "exit_ts").unwrap_or(0)), "reason": c["reason"], "net": c["net"]})).collect();
        let _ = std::fs::write(dir.join(format!("{ASK}_{}.json", und.key)), serde_json::to_string_pretty(&list).unwrap_or_default());
    }
    Ok(done)
}

/// Whether the replay should be given up: it has failed [`TRIES`] times.
pub fn give_up(live: &LiveSims) -> PyResult<bool> {
    let n = live.state("unseen_tries", None)?.and_then(|t| t.parse::<i64>().ok()).unwrap_or(0) + 1;
    live.state("unseen_tries", Some(&n.to_string()))?;
    Ok(n >= TRIES)
}
