//! After a stretch without prices: the simulators' open trades are taken through the minutes nobody saw
//! (`sim::catch_up`), and the main desk tells once what every book did with the gap, its own and the other indices'
//! (`dcore::gaps`).

use std::collections::BTreeMap;

use chrono::{Duration, NaiveTime};
use dcore::clock::{combine, Dt};
use dcore::gaps::{self, Gap, Late, Report};
use dcore::model::Kind;
use dcore::tgfmt as tg;
use serde_json::{json, Value};
use server::DeskError;
use sim::catch_up::{history_code, End, Prices};
use store::history_days::IndstocksHistory;

use crate::state::DeskState;

/// The mark the simulators leave.
const KEY: &str = "simulator";
/// A trade that reached its end waits this long for a price to close at.
const WAIT_MINUTES: i64 = 10;
/// The one message goes out this long after prices are back: the other indices' desks need a minute or two.
pub const TELL_AFTER_SECONDS: i64 = 240;
/// A shorter gap with nothing to tell is not told.
const QUIET_MINUTES: i64 = 15;

/// A gap the simulators are in the middle of.
pub(crate) struct Pending {
    report: Report,
    ends: Vec<End>,
    at: Dt,
    fetched: f64,
}

impl DeskState {
    /// With prices back after a gap: takes the open trades through it, before anything looks at them at today's prices.
    pub(crate) fn lab_look_back(&self) {
        if self.upkeep.lock().lab.is_some() {
            return;
        }
        let now = self.now();
        let holidays = self.holidays();
        if !dcore::clock::in_session(&now, &self.cfg, &holidays) {
            return;
        }
        let Some(feed) = self.history_feed() else { return };
        let gap = {
            let c = self.store.conn();
            let last = gaps::marked(&c, KEY).ok().flatten();
            let Some(gap) = Gap::since(last, &now, &self.cfg, &holidays) else { return };
            gap
        };
        let mut report = Report::new(KEY, gap, gaps::was_off(&self.store.conn(), &gap));
        self.missed_picks(&gap, &mut report);
        // the exits the guard made while this desk was off come first
        let mono = (self.mono)();
        if let Err(e) = self.exit_guard_beat(mono) {
            log::error!("exit guard hand-off failed: {e}");
        }
        let (contracts, others, names, any) = {
            let g = self.inner.lock();
            let lab = &g.simlab;
            let contracts = if lab.live_mode { lab.contracts_open() } else { vec![] };
            let others = lab.codes_open();
            let any = !contracts.is_empty() || !others.is_empty();
            (contracts, others, lab.stock_underlyings(), any)
        };
        let mut ends = vec![];
        if any {
            match self.gap_prices(&*feed, &gap, &contracts, &others, &names) {
                Err(e) => report.unsure.push(format!("the simulator's trades were held to their stops and targets at the prices of now only (their minutes were not read: {e})")),
                Ok(prices) => {
                    let mut g = self.inner.lock();
                    let r = g.simlab.rehearse(&prices, gap.from.timestamp().div_euclid(60) * 60, gap.to.timestamp());
                    report.checked = r.checked;
                    report.missed.extend(r.orders.iter().map(|(t, w)| format!("{} {w} reached its price; it opened nothing then", gaps::when(*t, &now))));
                    report.unsure.extend(r.unseen.iter().map(|t| format!("{t}: held to its levels at the prices of now only (it did not trade in those minutes)")));
                    ends = r.ends;
                }
            }
            self.mark_dirty();
        }
        self.upkeep.lock().lab = Some(Pending { report, ends, at: now, fetched: mono });
    }

    /// After the checks of a beat: closes what the gap ended, once it has a price, and leaves the mark. With no gap, the
    /// mark alone, once a minute while prices come in.
    pub(crate) fn lab_looked(&self) {
        let now = self.now();
        let mut slot = self.upkeep.lock();
        let Some(p) = slot.lab.as_mut() else {
            let due = slot.lab_marked.is_none_or(|t| now - t >= Duration::seconds(60) || t > now);
            drop(slot);
            if due && self.lab_sees_prices(&now) {
                self.upkeep.lock().lab_marked = Some(now);
                if let Err(e) = gaps::mark(&self.store.conn(), KEY, now.timestamp()) {
                    log::error!("simulators: the mark was not saved: {e}");
                }
            }
            return;
        };
        if !p.ends.is_empty() && !self.outright_check_idle() {
            return;
        }
        let mut closed: Vec<(End, f64)> = vec![];
        {
            let mut g = self.inner.lock();
            let frame_after = g.live_last_fetch_wall >= p.fetched && g.live_frame.is_some();
            p.ends.retain(|e| match g.simlab.end_now(e, &p.at, frame_after) {
                None => true,
                Some(None) => {
                    // the check of this beat closed it already
                    let made = g.simlab.positions.iter().find(|x| !e.outright && x.trade_id == e.trade).map(|x| g.simlab.position_pnl(x));
                    let made = made.unwrap_or_else(|| g.simlab.outrights.iter().filter(|x| e.legs.contains(&x.trade_id)).map(|x| x.pnl()).sum());
                    closed.push((e.clone(), made));
                    false
                }
                Some(Some(made)) => {
                    closed.push((e.clone(), made));
                    false
                }
            });
            for (e, made) in &closed {
                let mut extra: Vec<(&str, Value)> = vec![("gd", dcore::pyjson::fnum(*made))];
                if e.outright {
                    extra.push(crate::state::on_stocks());
                }
                let text = format!("SimLab {} ({}) closed: its {} was reached at {}, while the desk had no prices.", e.trade, e.title, ending(&e.reason), gaps::when(e.at, &now));
                g.note(&now, "simlab", &text, extra);
            }
        }
        p.report.late.extend(closed.into_iter().map(|(e, now)| Late {
            book: if e.outright { "Stock simulator" } else { "Simulator" }.into(),
            trade: format!("{} {}", e.trade, e.title),
            reason: e.reason,
            at: e.at,
            then: Some(e.then),
            now,
        }));
        self.mark_dirty();
        if !p.ends.is_empty() {
            if now - p.at < Duration::minutes(WAIT_MINUTES) {
                return;
            }
            let left: Vec<String> = p.ends.iter().map(|e| format!("{} {}: it reached its {} at {} and has no price now; it stays open until it does again", e.trade, e.title, ending(&e.reason), gaps::when(e.at, &now))).collect();
            p.report.unsure.extend(left);
        }
        let p = slot.lab.take().expect("there above");
        slot.lab_marked = Some(now);
        drop(slot);
        let c = self.store.conn();
        // an engine or a desk with no trades in the simulator has nothing to report; the books' own reports say the rest
        let told = p.report.checked > 0 || !p.report.missed.is_empty() || !p.report.unsure.is_empty();
        if let Err(e) = (if told { gaps::save(&c, &p.report).map(|_| ()) } else { Ok(()) }).and_then(|_| gaps::mark(&c, KEY, now.timestamp())) {
            log::error!("simulators: the catch-up was not saved: {e}");
        }
    }

    /// Whether the simulators' trades are being priced: an active token in a session, and every kind of open trade seen
    /// in the last minutes.
    fn lab_sees_prices(&self, now: &Dt) -> bool {
        if self.active_feed().is_none() || self.history_feed().is_none() || !dcore::clock::in_session(now, &self.cfg, &self.holidays()) {
            return false;
        }
        let g = self.inner.lock();
        let chain = !g.simlab.live_mode || !g.simlab.positions.iter().any(|p| p.is_open()) || (self.mono)() - g.live_last_fetch_wall < 120.0;
        let mut others = g.simlab.outrights.iter().filter(|p| p.status == "open" && p.price_source == "live").peekable();
        chain && (others.peek().is_none() || others.any(|p| p.last_ts.is_some_and(|t| *now - t < Duration::minutes(3))))
    }

    /// The minutes of everything the open trades need, in a few calls.
    fn gap_prices(&self, feed: &dyn store::history_days::BrokerGet, gap: &Gap, contracts: &[(chrono::NaiveDate, f64, Kind)], others: &[String], names: &[String]) -> Result<Prices, String> {
        let und = dcore::underlyings::active();
        let index = if und.is_nifty() { store::chart_data::NIFTY_CODE.to_string() } else { und.index_code() };
        let fno = self.inner.lock().live_feed.clone().and_then(|f| f.fno_contracts());
        let own: Vec<((chrono::NaiveDate, u64, Kind), String)> = contracts
            .iter()
            .filter_map(|(e, x, k)| {
                let c = fno.as_ref()?.get(&(*e, dcore::model::strike_key(*x), *k))?.get("rest_code").map(misc::util::py_str)?;
                Some(((*e, (*x + 0.0).to_bits(), *k), c))
            })
            .collect();
        let shares: Vec<(String, String)> = self.stock_equities(names).into_iter().filter_map(|(n, i)| Some((n, history_code(&i)?))).collect();
        let mut codes: Vec<String> = if contracts.is_empty() { vec![] } else { vec![index.clone()] };
        for c in own.iter().map(|x| &x.1).chain(others).chain(shares.iter().map(|x| &x.1)) {
            if !codes.contains(c) {
                codes.push(c.clone());
            }
        }
        let mut got = IndstocksHistory::new(feed, &self.cfg).minutes(&codes, &gap.days(&self.holidays()))?;
        let mut p = Prices { index: got.get(&index).cloned().unwrap_or_default(), ..Default::default() };
        p.contracts = own.into_iter().map(|(k, c)| (k, got.get(&c).cloned().unwrap_or_default())).collect();
        p.shares = shares.into_iter().filter_map(|(n, c)| Some((n, got.get(&c)?.clone()))).collect();
        p.others = others.iter().filter_map(|c| Some((c.clone(), got.swap_remove(c)?))).collect();
        Ok(p)
    }

    /// The evening's stock picks open between 9:20 and 9:50; a gap over that half hour means they did not.
    fn missed_picks(&self, gap: &Gap, report: &mut Report) {
        if !dcore::underlyings::active().is_nifty() || self.stock_picker_settings().every_pick == 0 {
            return;
        }
        for d in gap.days(&self.holidays()) {
            let at = |m: i64| combine(d, NaiveTime::from_hms_opt((m / 60) as u32, (m % 60) as u32, 0).expect("a time"), &self.cfg);
            let (from, to) = (at(crate::stock_picks::OPEN_AT), at(crate::stock_picks::OPEN_AT + 30));
            if dcore::clock::is_operating_day(d, &self.holidays()) && gap.from < from && gap.to >= to {
                report.missed.push(format!("{} the evening's stock picks were not opened", gaps::when(from.timestamp(), &gap.to)));
            }
        }
    }

    // ---- one report for every book -------------------------------------------------------------------------------------

    /// GET /data/upkeep/gaps_here: the reports of this desk's own books, and of the stock algo when it runs beside it.
    pub(crate) fn gaps_here(&self, days: i64) -> Result<Vec<Value>, DeskError> {
        let since = (self.now() - Duration::days(days)).timestamp();
        let und = dcore::underlyings::active();
        let mut out = gaps::recent(&self.store.conn(), since).map_err(crate::helpers::db_err)?;
        let algo = recorder::stock_algo::book::path(&recorder::db::folder(&self.db_path));
        if algo.exists() {
            if let Some(c) = recorder::db::open_read_only(&algo) {
                out.extend(gaps::recent(&c, since).unwrap_or_default());
            }
        }
        for r in &mut out {
            r["index"] = json!(und.label);
            r["source"] = json!(if r["part"] == "stock_algo" { "stock_algo".to_string() } else { und.key.to_string() });
        }
        Ok(out)
    }

    /// GET /data/upkeep/gaps: every book's reports, newest first.
    pub(crate) fn gaps_everywhere(&self, days: i64) -> Result<Vec<Value>, DeskError> {
        let mut out = self.gaps_here(days)?;
        if let Some(hosted) = self.hosted.lock().clone() {
            for h in &hosted.entries {
                let Ok(up) = server::hosted::fetch(&h.host, h.port, "GET", "/data/upkeep/gaps_here", &[], b"", &hosted.internal_key) else { continue };
                if up.status != 200 {
                    continue;
                }
                let v: Value = serde_json::from_slice(&up.body).unwrap_or(Value::Null);
                for r in v["reports"].as_array().into_iter().flatten() {
                    // two engines beside one stock algo both have its report
                    if !out.iter().any(|x| x["source"] == r["source"] && x["part"] == r["part"] && x["id"] == r["id"]) {
                        out.push(r.clone());
                    }
                }
            }
        }
        out.sort_by_key(|r| std::cmp::Reverse(r["to"].as_i64()));
        Ok(out)
    }

    /// Tells about a gap once, when every desk has had the time to go through it (the main desk only).
    pub fn tell_gaps(&self) -> Result<Option<String>, DeskError> {
        let now = self.now().timestamp();
        let key = |r: &Value| format!("told-{}-{}", r["source"].as_str().unwrap_or(""), r["part"].as_str().unwrap_or(""));
        let fresh: Vec<Value> = {
            let all = self.gaps_everywhere(3)?;
            let c = self.store.conn();
            all.into_iter().filter(|r| gaps::marked(&c, &key(r)).ok().flatten().is_none_or(|t| r["id"].as_i64().unwrap_or(0) > t)).collect()
        };
        let Some(first) = fresh.iter().filter_map(|r| r["to"].as_i64()).min() else { return Ok(None) };
        if now - first < TELL_AFTER_SECONDS {
            return Ok(None);
        }
        let mut last: BTreeMap<String, i64> = BTreeMap::new();
        for r in &fresh {
            let e = last.entry(key(r)).or_default();
            *e = (*e).max(r["id"].as_i64().unwrap_or(0));
        }
        {
            let c = self.store.conn();
            for (k, id) in last {
                gaps::mark(&c, &k, id).map_err(crate::helpers::db_err)?;
            }
        }
        let Some((card, plain)) = summary(&fresh, &self.now()) else { return Ok(None) };
        let wall = self.now();
        self.inner.lock().note(&wall, "algo", &plain, vec![]);
        self.mark_dirty();
        self.notify_text("alerts", &card, Some(&format!("gap-{first}")), None);
        Ok(Some(card))
    }
}

/// The message about one gap, from the reports of every book: (for Telegram, for "While you were away"). None when a
/// short gap left nothing to say.
pub fn summary(reports: &[Value], now: &Dt) -> Option<(String, String)> {
    let num = |r: &Value, k: &str| r[k].as_i64().unwrap_or(0);
    let from = reports.iter().map(|r| num(r, "from")).min()?;
    let to = reports.iter().map(|r| num(r, "to")).max()?;
    let minutes = reports.iter().map(|r| num(r, "minutes")).max()?;
    let list = |k: &str| -> Vec<(&Value, &Value)> { reports.iter().flat_map(|r| r[k].as_array().into_iter().flatten().map(move |x| (r, x))).collect() };
    let (late, missed, again, unsure, real) = (list("late"), list("missed"), list("again"), list("unsure"), list("real"));
    if minutes < QUIET_MINUTES && late.is_empty() && again.is_empty() && real.is_empty() {
        return None;
    }
    let at = |t: i64| chrono::DateTime::from_timestamp(t, 0).unwrap_or_default().with_timezone(&now.timezone());
    let span = gaps::span(at(from), at(to));
    let off = reports.iter().filter(|r| r["cause"] == "off").count() * 2 > reports.len();
    let title = format!("{} {span}", if off { "The desk was off" } else { "No prices" });
    let checked: i64 = reports.iter().map(|r| num(r, "checked")).sum();
    let mut c = tg::Card::new("🕒", &tg::b(&title));
    let real = uniq(&real);
    if !real.is_empty() {
        c = c.text(&format!("Real trades, checked with Groww: {}.", real.join("; ")));
    }
    let head = match (checked, late.len()) {
        (0, _) => "No paper trade was open.".to_string(),
        (n, 0) => format!("{n} open paper trades gone through minute by minute: none had to close."),
        (n, k) => format!("{n} open paper trades gone through minute by minute: {k} had to close, at the prices of now."),
    };
    c = c.text(&head);
    let several = reports.iter().map(|r| r["index"].as_str().unwrap_or("")).collect::<std::collections::BTreeSet<_>>().len() > 1;
    let place = |r: &Value| if several && r["part"] != "stock_algo" { format!("{} ", r["index"].as_str().unwrap_or("")) } else { String::new() };
    for (r, l) in late.iter().take(8) {
        let made = l["now"].as_f64().unwrap_or(f64::NAN);
        let then = l["then"].as_f64().filter(|x| x.is_finite()).map(|x| format!(", {} then", tg::rs_signed(x))).unwrap_or_default();
        c = c.line(format!(
            "{} {}{} · {} · {}",
            tg::dot(made),
            tg::esc(&place(r)),
            tg::esc(&format!("{}: {}", l["book"].as_str().unwrap_or(""), l["trade"].as_str().unwrap_or(""))),
            tg::esc(&format!("{} at {}", tg::reason_words(l["reason"].as_str().unwrap_or("")), gaps::when(l["at"].as_i64().unwrap_or(0), now))),
            tg::esc(&format!("closed at {}{then}", tg::rs_signed(made)))
        ));
    }
    if late.len() > 8 {
        c = c.text(&format!("and {} more", late.len() - 8));
    }
    if !again.is_empty() {
        c = c.text(&format!("Decided again on fresh prices: {}.", uniq(&again).join("; ")));
    }
    if !missed.is_empty() {
        let v = uniq(&missed);
        c = c.text(&format!("Not taken, because their time had passed: {}{}.", v.iter().take(6).cloned().collect::<Vec<_>>().join("; "), if v.len() > 6 { format!("; and {} more", v.len() - 6) } else { String::new() }));
    }
    if !unsure.is_empty() {
        let v = uniq(&unsure);
        c = c.text(&format!("Could not be looked through: {}{}.", v.iter().take(3).cloned().collect::<Vec<_>>().join("; "), if v.len() > 3 { format!("; and {} more", v.len() - 3) } else { String::new() }));
    }
    let plain = format!("{title}. {}{head}{} The Algo page has the list.", if real.is_empty() { String::new() } else { format!("Real trades, checked with Groww: {}. ", real.join("; ")) }, if missed.is_empty() { "" } else { " Signals that came meanwhile were not taken." });
    Some((c.foot("the desk's Algo page has the list").html(), plain))
}

/// What was reached, inside a sentence.
fn ending(reason: &str) -> &str {
    match reason {
        "gtt" => "GTT exit",
        "expiry" => "expiry",
        other => other,
    }
}

fn uniq(v: &[(&Value, &Value)]) -> Vec<String> {
    let mut out: Vec<String> = vec![];
    for (_, x) in v {
        let t = x.as_str().unwrap_or("").to_string();
        if !t.is_empty() && !out.contains(&t) {
            out.push(t);
        }
    }
    out
}
