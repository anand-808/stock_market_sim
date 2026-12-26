//! The stock algo (`optionselling-rs record stock_algo`): it picks stocks by itself and trades their options on paper.
//!
//! Every five minutes from 10:15 it reads every F&O stock's price in one call. A stock doing something new today (through
//! its 20-day high or low, a move of one average day, a gap, or on last evening's list) is a signal; each signal gets one
//! decision when it is first seen, and those standing at 15:20 one more for the trades that stay overnight. For a decision
//! the stock's real option quotes are read, and the trained models say what each trade should make, in R (the loss at its
//! stop): intraday, BTST, BTST v2 and multi-day, up and down, bought or sold, naked or as a spread. The best above the
//! book's bar is opened at the real bid or ask.
//!
//! * Its books, capital, limits and file are its own ([`book`]): the F&O algo and it share nothing.
//! * A trade is never refused for its margin: at least one lot is taken, and the margin it needs is shown.
//! * Paper only. This program reads quotes and writes one file; it has no way to place an order.
//! * On Profile 6 the trade manager looks at every multi-day trade at 15:20 and closes one it expects to lose from there;
//!   a copy of the trade keeps today's exits, to see what the manager is worth.

use std::collections::{BTreeMap, HashMap};

use chrono::{Datelike, Duration, NaiveDate, NaiveTime, Timelike};
use dcore::clock::{date_iso, is_operating_day, parse_date, session_bounds, Dt};
use dcore::model::Kind;
use dcore::Holidays;
use rusqlite::Connection;
use serde_json::{json, Value};

use crate::master::{Contract, Master, Stock};
use crate::quotes::{Quote, Refused, BATCH};
use crate::stocks::{ByCode, VIX};
use crate::{predlog, rnd, Res};

pub mod book;
pub mod gap;
pub mod maths;

use book::{Sim, Trade, CAPITAL, MOST_LOTS, PLAIN, RISK_SHARE, SIMS};
use maths::{Before, Models, State, Style, Today, NAN};

/// Decisions inside the session: the tests' first and last hour marks.
pub const FIRST: (u32, u32) = (10, 15);
pub const LAST: (u32, u32) = (14, 20);
/// The decision for the night, the manager's look and the last session's exits.
pub const EVENING: (u32, u32) = (15, 20);
/// Intraday trades are closed, and BTST trades on their second day.
pub const DAY_END: (u32, u32) = (15, 15);
/// BTST v2 sells the next morning, once the first quotes have settled.
pub const MORNING: (u32, u32) = (9, 20);
/// Quotes wider than this share of the price are not traded (a tick or two on a cheap option is let through).
pub const WIDEST: f64 = 0.08;
pub const EVERY: i64 = 300;

fn hm((h, m): (u32, u32)) -> NaiveTime {
    NaiveTime::from_hms_opt(h, m, 0).expect("a time")
}

/// What is known before the session.
pub struct Morning {
    pub day: NaiveDate,
    pub master: Master,
    pub nifty_code: String,
    pub before: BTreeMap<String, Before>,
    pub nifty: Before,
    /// VIX closes, the last finished session last
    pub vix: Vec<f64>,
    /// symbol -> (chance up, chance down, place up, place down) from last evening
    pub evening: HashMap<String, (f64, f64, f64, f64)>,
    pub banned: std::collections::BTreeSet<String>,
    pub holidays: Holidays,
    /// code -> open, high and low of the last finished session: a quote that still shows them has not moved on
    pub last: HashMap<String, (f64, f64, f64)>,
    /// a price of today has been seen
    pub moving: std::cell::Cell<bool>,
    /// a short special session (Muhurat): stops and targets are watched, nothing opens and no time runs out
    pub short: bool,
}

impl Morning {
    pub fn new(day: NaiveDate, master: Master, nifty_code: String, mut bars: ByCode, evening: HashMap<String, (f64, f64)>, holidays: Holidays) -> Res<Morning> {
        for b in bars.values_mut() {
            b.retain(|x| x.day < day);
        }
        let nifty = bars.get(&nifty_code).and_then(|b| maths::before(b)).ok_or("Nifty's candles are missing")?;
        let vix: Vec<f64> = bars.get(VIX).map(|b| b.iter().map(|x| x.close).collect()).unwrap_or_default();
        if vix.len() < 6 {
            return Err("the VIX's candles are missing".into());
        }
        let last = bars.get(&nifty_code).and_then(|b| b.last()).map(|b| b.day);
        // a stock whose last candle is older than Nifty's would be read with the wrong yesterday
        let before = master
            .stocks
            .values()
            .filter_map(|s| {
                let b = bars.get(&s.code)?;
                if b.last().map(|x| x.day) != last {
                    return None;
                }
                Some((s.symbol.clone(), maths::before(b).filter(Before::usable)?))
            })
            .collect::<BTreeMap<_, _>>();
        if before.len() * 2 < master.stocks.len() {
            return Err(format!("only {} of {} stocks have their candles", before.len(), master.stocks.len()));
        }
        let last = bars.iter().filter_map(|(code, b)| b.last().map(|x| (code.clone(), (x.open, x.high, x.low)))).collect();
        let place = |up: bool| -> HashMap<String, f64> {
            let mut v: Vec<(&String, f64)> = evening.iter().map(|(s, x)| (s, if up { x.0 } else { x.1 })).collect();
            v.sort_by(|a, b| b.1.total_cmp(&a.1).then(a.0.cmp(b.0)));
            v.into_iter().enumerate().map(|(i, (s, _))| (s.clone(), i as f64 + 1.0)).collect()
        };
        let (up, dn) = (place(true), place(false));
        let evening = evening.into_iter().map(|(s, (a, b))| (s.clone(), (a, b, up[&s], dn[&s]))).collect();
        Ok(Morning { day, master, nifty_code, before, nifty, vix, evening, banned: Default::default(), holidays, last, moving: std::cell::Cell::new(false), short: dcore::calendar::short_session(day) })
    }

    /// Sessions after today up to and with `to`.
    fn sessions_to(&self, to: NaiveDate) -> i64 {
        let mut d = self.day;
        let mut n = 0;
        while d < to {
            d += Duration::days(1);
            n += is_operating_day(d, &self.holidays) as i64;
        }
        n
    }

    fn session_after(&self, n: usize) -> NaiveDate {
        let (mut d, mut left) = (self.day, n);
        while left > 0 {
            d += Duration::days(1);
            left -= is_operating_day(d, &self.holidays) as usize;
        }
        d
    }
}

/// Last evening's chances of a big rise and fall, by symbol.
pub fn last_evening(dir: &std::path::Path, before: NaiveDate) -> HashMap<String, (f64, f64)> {
    let mut out: HashMap<String, (f64, f64)> = HashMap::new();
    let Some(c) = crate::db::open_read_only(&predlog::path(dir)) else { return out };
    let sql = "SELECT instrument, target, value FROM predictions WHERE model = 'stock_forecaster' AND target IN ('close_up_chance', 'close_down_chance') \
               AND day = (SELECT MAX(day) FROM predictions WHERE model = 'stock_forecaster' AND day < ? AND day >= ?)";
    let from = date_iso(before - Duration::days(7));
    if let Ok(mut st) = c.prepare(sql) {
        if let Ok(rows) = st.query_map([date_iso(before), from], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?, r.get::<_, f64>(2)?))) {
            for (s, t, v) in rows.flatten() {
                let e = out.entry(s).or_insert((NAN, NAN));
                if t == "close_up_chance" { e.0 = v } else { e.1 = v }
            }
        }
    }
    out.retain(|_, v| v.0.is_finite() && v.1.is_finite());
    out
}

/// A trade the models like, priced on real quotes.
#[derive(Clone, Debug)]
struct Offer {
    style: Style,
    inst: &'static str,
    side: f64,
    legs: Vec<book::Leg>,
    pred: f64,
    target_r: f64,
    /// 1R, the target and the margin of one lot, rupees
    risk: f64,
    goal: f64,
    margin: f64,
    risk_pct: f64,
    expiry: NaiveDate,
}

/// The gap between the strikes listed around `p`.
fn step_near(strikes: &[f64], p: f64) -> f64 {
    let at = strikes.partition_point(|x| *x < p);
    let near = &strikes[at.saturating_sub(4)..(at + 4).min(strikes.len())];
    near.windows(2).map(|w| w[1] - w[0]).filter(|d| *d > 0.0).fold(f64::INFINITY, f64::min)
}

fn contract<'a>(s: &'a Stock, e: NaiveDate, strike: f64, call: bool) -> Option<&'a Contract> {
    let kind = if call { Kind::Upper } else { Kind::Lower };
    s.contracts.iter().find(|c| c.expiry == e && c.kind == kind && (c.strike - strike).abs() < 1e-6)
}

/// (bid, ask) that can be traded on.
fn two_sided(q: Option<&Quote>) -> Option<(f64, f64)> {
    let (b, a, _, _) = q?.best();
    (b > 0.0 && a >= b && (a - b <= WIDEST * (a + b) / 2.0 || a - b <= 0.1 + 1e-9)).then_some((b, a))
}

/// What a look says when prices stand still.
pub const FROZEN: &str = "prices have not moved since the last session: nothing opened or closed";
/// How many stocks are asked to tell.
const FROZEN_SAMPLE: usize = 40;

pub struct Algo<'a> {
    pub m: &'a Morning,
    pub models: &'a Models,
    pub db: &'a mut Connection,
    /// codes, "full" quotes back
    pub ask: &'a dyn Fn(&[&str]) -> Result<HashMap<String, Quote>, Refused>,
    /// one-minute candles, for the time after a stretch without prices
    pub minutes: Option<(gap::Read<'a>, &'a dcore::Settings)>,
}

/// How a signal reads in a sentence.
fn words(sig: &[f64; 4], side_of: &str) -> String {
    let name = |i: usize, up: bool| match (i, up) {
        (0, true) => "through its 20-day high",
        (0, false) => "through its 20-day low",
        (1, true) => "up more than an average day",
        (1, false) => "down more than an average day",
        (2, true) => "opened far higher",
        (2, false) => "opened far lower",
        (_, true) => "on last evening's up list",
        (_, false) => "on last evening's down list",
    };
    let v: Vec<&str> = (0..4).filter(|i| sig[*i] != 0.0).map(|i| name(i, sig[i] > 0.0)).collect();
    format!("{side_of}{}", v.join(", "))
}

struct Seen<'a> {
    stock: &'a Stock,
    b: &'a Before,
    t: Today,
    sig: [f64; 4],
}

impl Algo<'_> {
    fn quotes(&self, codes: &[&str]) -> Result<HashMap<String, Quote>, Refused> {
        let mut out = HashMap::new();
        for part in codes.chunks(BATCH) {
            out.extend((self.ask)(part)?);
        }
        Ok(out)
    }

    /// One look: closes what must be closed, then (`decide`) reads every stock and opens what the models like.
    /// Returns what it did in a few words.
    pub fn step(&mut self, now: &Dt, decide: bool) -> Result<String, Refused> {
        if self.frozen()? {
            return Ok(FROZEN.into());
        }
        let decide = decide && !self.m.short;
        let mut found = match self.minutes {
            Some((read, cfg)) => gap::look_back(self.db, self.m, now, cfg, read).map_err(Refused::Other)?,
            None => None,
        };
        let closed = self.exits(now, &mut found)?;
        gap::done(self.db, found, now).map_err(Refused::Other)?;
        let mut said = if closed > 0 { format!("{closed} closed") } else { String::new() };
        if decide {
            let (signals, opened) = self.look(now)?;
            said = format!("{signals} new signals, {opened} trades opened{}{said}", if said.is_empty() { "" } else { ", " });
        }
        Ok(said)
    }

    /// Whether the broker still shows the last session's prices: on a holiday the calendar does not know, every quote
    /// has that session's open, high and low. Nothing is opened or closed on those. Asked until prices have moved once.
    fn frozen(&self) -> Result<bool, Refused> {
        if self.m.moving.get() {
            return Ok(false);
        }
        let mut codes: Vec<&str> = vec![self.m.nifty_code.as_str()];
        codes.extend(self.m.before.keys().take(FROZEN_SAMPLE).map(|s| self.m.master.stocks[s].code.as_str()));
        let got = self.quotes(&codes)?;
        let same: Vec<bool> = codes.iter().filter_map(|c| {
            let (q, (o, h, l)) = (got.get(*c)?, *self.m.last.get(*c)?);
            let now = [q.day_open.0, q.day_high.0, q.day_low.0];
            now.iter().all(|x| x.is_finite() && *x > 0.0).then(|| now.iter().zip([o, h, l]).all(|(a, b)| (a / b - 1.0).abs() < 1e-6))
        }).collect();
        let frozen = !same.is_empty() && same.iter().filter(|x| **x).count() * 2 > same.len();
        self.m.moving.set(!frozen);
        Ok(frozen)
    }

    fn slot(&self, now: &Dt) -> f64 {
        let s = now.time().num_seconds_from_midnight() as f64;
        ((s - 33_300.0) / 22_500.0).clamp(0.0, 1.0)
    }

    // ---- entries ------------------------------------------------------------------------------------------------------

    fn look(&mut self, now: &Dt) -> Result<(usize, usize), Refused> {
        let text = |e: rusqlite::Error| Refused::Other(e.to_string());
        let evening = now.time() >= hm(EVENING);
        let (m, day, ts) = (self.m, date_iso(self.m.day), now.timestamp());
        let mut codes: Vec<&str> = vec![m.nifty_code.as_str(), VIX];
        codes.extend(m.before.keys().map(|s| m.master.stocks[s].code.as_str()));
        let got = self.quotes(&codes)?;
        let px = |c: &str| got.get(c).map(|q| q.live_price.0).filter(|x| x.is_finite() && *x > 0.0);
        let nifty = px(&m.nifty_code).ok_or_else(|| Refused::Other("no price for Nifty".into()))?;
        let n = m.vix.len();
        // inside the session the models know the VIX of the close before; at the close today's
        let (vix, vix5) = if evening { (px(VIX).unwrap_or(m.vix[n - 1]), m.vix[n - 5]) } else { (m.vix[n - 1], m.vix[n - 6]) };
        let slot = if evening { 1.0 } else { self.slot(now) };
        let mut seen: Vec<Seen> = vec![];
        let mut fresh = 0;
        for (sym, b) in &m.before {
            let stock = &m.master.stocks[sym];
            let Some(q) = got.get(&stock.code) else { continue };
            let (o, h, l, p) = (q.day_open.0, q.day_high.0, q.day_low.0, q.live_price.0);
            if ![o, h, l, p].iter().all(|x| x.is_finite() && *x > 0.0) {
                continue;
            }
            // a price 30% away is a split or a wrong quote, not a signal
            if (p / b.pc).ln().abs() > 0.3 {
                continue;
            }
            let Some(&(p_up, p_dn, rank_up, rank_dn)) = m.evening.get(sym) else { continue };
            let t = Today { open: o, high: h.max(p), low: l.min(p), price: p, nifty, vix, vix5, p_up, p_dn, rank_up, rank_dn, weekday: m.day.weekday().num_days_from_monday() as f64,
                            slot, volume: if evening { q.volume.0 } else { NAN } };
            let sig = maths::signals(b, &t);
            let mut new = false;
            for (i, name) in maths::SIGNALS.iter().enumerate() {
                if sig[i] != 0.0 {
                    new |= book::first_seen(self.db, &day, sym, name, sig[i], ts, p).map_err(Refused::Other)?;
                }
            }
            fresh += new as usize;
            // at the close every breakout, move and gap that still stands is decided on, as in the tests
            if (if evening { sig[..3].iter().any(|x| *x != 0.0) } else { new }) && !m.banned.contains(sym) {
                seen.push(Seen { stock, b, t, sig });
            }
        }
        let offers = self.offers(&seen, evening)?;
        let mut opened = 0;
        for s in SIMS.iter().filter(|s| s.on) {
            opened += self.fill_book(s, &seen, &offers, now, evening, fresh).map_err(Refused::Other)?;
        }
        book::set(self.db, "scan", &json!({"ts": ts, "stocks": m.before.len(), "signals": fresh, "decided": seen.len(), "opened": opened})).map_err(Refused::Other)?;
        self.db.execute("DELETE FROM seen WHERE day < ?", [date_iso(m.day - Duration::days(400))]).map_err(text)?;
        Ok((fresh, opened))
    }

    /// Every trade of every signal the models can price on today's quotes: the best of each instrument, by signal.
    fn offers(&self, seen: &[Seen], evening: bool) -> Result<Vec<Vec<Offer>>, Refused> {
        let styles: &[Style] = if evening { &[Style::Btst, Style::BtstAm, Style::Multiday, Style::Neutral] } else { &[Style::Intraday, Style::Multiday, Style::Neutral] };
        struct Want {
            n: usize,
            style: Style,
            inst: &'static str,
            side: f64,
            e: NaiveDate,
            left: f64,
            t: f64,
            legs: Vec<maths::Leg>,
            codes: Vec<String>,
        }
        let mut wants: Vec<Want> = vec![];
        for (n, x) in seen.iter().enumerate() {
            for &style in styles {
                let ex = x.stock.expiries();
                let Some((e, left)) = ex.iter().map(|e| (*e, self.m.sessions_to(*e))).find(|(_, l)| *l >= style.min_left()) else { continue };
                let mut strikes: Vec<f64> = x.stock.contracts.iter().filter(|c| c.expiry == e).map(|c| c.strike).collect();
                strikes.sort_by(f64::total_cmp);
                strikes.dedup();
                let step = step_near(&strikes, x.t.price);
                if !step.is_finite() {
                    continue;
                }
                let (left, t) = (left as f64, left as f64 + 1.0 - x.t.slot);
                let iv = maths::estimated_iv(x.b.nd, x.t.vix);
                for &inst in style.instruments() {
                    for side in if style == Style::Neutral { vec![1.0] } else { vec![1.0, -1.0] } {
                        let mut legs = maths::legs_of(inst, side, x.t.price, x.b.atr, iv, t, step);
                        for g in &mut legs {
                            // strikes are wider apart away from the price
                            g.strike = strikes.iter().copied().min_by(|a, b| (a - g.strike).abs().total_cmp(&(b - g.strike).abs())).unwrap_or(g.strike);
                        }
                        let codes: Option<Vec<String>> = legs.iter().map(|g| contract(x.stock, e, g.strike, g.call).map(|c| c.code.clone())).collect();
                        let flat = legs.len() > 1 && (1..legs.len()).any(|i| legs[..i].iter().any(|a| a.strike == legs[i].strike && a.call == legs[i].call));
                        if let (Some(codes), false) = (codes, flat) {
                            wants.push(Want { n, style, inst, side, e, left, t, legs, codes });
                        }
                    }
                }
            }
        }
        let mut codes: Vec<&str> = wants.iter().flat_map(|w| w.codes.iter().map(String::as_str)).collect();
        codes.sort_unstable();
        codes.dedup();
        let got = if codes.is_empty() { HashMap::new() } else { self.quotes(&codes)? };
        let mut out: Vec<Vec<Offer>> = seen.iter().map(|_| vec![]).collect();
        for w in wants {
            let x = &seen[w.n];
            let Some(px) = w.codes.iter().map(|c| two_sided(got.get(c))).collect::<Option<Vec<_>>>() else { continue };
            let mid: Vec<f64> = px.iter().map(|(b, a)| (b + a) / 2.0).collect();
            let p = x.t.price;
            let Some(iv) = maths::implied(mid[0], p, w.legs[0].strike, w.t, w.legs[0].call) else { continue };
            let prem: f64 = w.legs.iter().zip(&mid).map(|(g, m)| g.q * m).sum();
            let (dist, qty) = (w.style.stop_atr() * x.b.atr, x.stock.lot);
            let (risk, most) = maths::risk_and_best(w.inst, &w.legs, prem, w.side, p, dist, w.t, iv, qty);
            if !(risk.is_finite() && risk > 0.0 && most > 0.0) {
                continue;
            }
            let f = maths::features(x.b, &self.m.nifty, &x.t, w.side, w.left, &x.sig);
            let (prem_pct, risk_pct) = (100.0 * prem.abs() / p, 100.0 * risk / p);
            let neutral = w.style == Style::Neutral;
            let mut best: Option<Offer> = None;
            for &target_r in w.style.targets() {
                let goal = if w.style.by_pnl() {
                    (target_r * risk).min(if neutral { 0.5 } else { 0.8 } * most)
                } else {
                    // what the trade makes with the stock at its target now
                    let s = p + w.side * target_r * dist;
                    maths::value(&w.legs, s, w.t, iv) - maths::value(&w.legs, p, w.t, iv) - maths::costs(&w.legs, p, w.t, iv, s, w.t, iv, qty, false)
                };
                let rr = goal / risk;
                if rr < if neutral { 0.5 } else { 1.0 } {
                    continue;
                }
                let pred = self.models.expects(w.style, &f, w.inst, target_r, rr, prem_pct, risk_pct);
                if best.as_ref().is_none_or(|b| pred > b.pred) {
                    let legs = w.legs.iter().zip(&w.codes).zip(&px).map(|((g, c), (b, a))| book::Leg {
                        q: g.q, strike: g.strike, call: g.call, expiry: date_iso(w.e), code: c.clone(), entry: if g.q > 0.0 { *a } else { *b }, now: (a + b) / 2.0, out: None,
                    });
                    best = Some(Offer { style: w.style, inst: w.inst, side: w.side, legs: legs.collect(), pred, target_r, risk: risk * qty, goal: goal * qty,
                                        margin: maths::margin(w.inst, &w.legs, prem, p) * qty, risk_pct, expiry: w.e });
                }
            }
            out[w.n].extend(best);
        }
        Ok(out)
    }

    fn fill_book(&mut self, s: &Sim, seen: &[Seen], offers: &[Vec<Offer>], now: &Dt, evening: bool, fresh: usize) -> Res<usize> {
        let ts = now.timestamp();
        let day = date_iso(self.m.day);
        let mine = |o: &&Offer| s.styles.contains(&o.style) && (s.only.is_empty() || s.only.contains(&o.inst));
        let mut best: Vec<(&Seen, &Offer)> = seen.iter().zip(offers).filter_map(|(x, v)| Some((x, v.iter().filter(mine).max_by(|a, b| a.pred.total_cmp(&b.pred))?))).collect();
        best.sort_by(|a, b| b.1.pred.total_cmp(&a.1.pred));
        let piece = if s.styles.len() == 1 { s.styles[0].key() } else { "multiday" };
        let when = if evening { "for the night" } else { "now" };
        let Some(top) = best.first() else {
            if fresh > 0 && (s.styles.iter().any(|x| if evening { *x != Style::Intraday } else { !matches!(x, Style::Btst | Style::BtstAm) })) {
                book::decide(self.db, ts, s.id, piece, &format!("{fresh} new signals, none with option quotes tight enough {when}."))?;
            }
            return Ok(0);
        };
        let said = |x: &Seen, o: &Offer| format!("{} {}{}", x.stock.symbol, book::inst_name(o.inst).to_lowercase(), if o.style == Style::Neutral { "" } else if o.side > 0.0 { " (up)" } else { " (down)" });
        if top.1.pred < s.bar {
            let t = format!("{} signals looked at, no trade: the best, {}, is expected to make {:+.2}R and the bar is {:.2}R.", best.len(), said(top.0, top.1), top.1.pred, s.bar);
            book::decide(self.db, ts, s.id, top.1.style.key(), &t)?;
            return Ok(0);
        }
        let open = book::trades(self.db, &format!("sim = '{}' AND status = 'open'", s.id))?;
        let today = book::trades(self.db, &format!("sim = '{}'", s.id))?.iter().filter(|t| t.entry_day == day).count();
        let mut held: Vec<String> = open.iter().map(|t| t.symbol.clone()).collect();
        let mut multi = open.iter().filter(|t| t.style().by_pnl()).count();
        let mut n = 0;
        for (x, o) in best.iter().filter(|(_, o)| o.pred >= s.bar) {
            let why = if today + n >= s.per_day {
                Some(format!("{} trades are taken today already", s.per_day))
            } else if held.contains(&x.stock.symbol) {
                Some("the book holds this stock".to_string())
            } else if s.most_open > 0 && o.style.by_pnl() && multi >= s.most_open {
                Some(format!("{} multi-day trades are open already", s.most_open))
            } else {
                None
            };
            if let Some(w) = why {
                book::decide(self.db, ts, s.id, o.style.key(), &format!("{} was worth {:+.2}R but {w}.", said(x, o), o.pred))?;
                continue;
            }
            let t = self.open(s, x, o, ts, evening);
            let id = book::insert(self.db, &t)?;
            if s.manager && o.style == Style::Multiday {
                book::insert(self.db, &Trade { sim: format!("{}{PLAIN}", s.id), twin: Some(id), ..t.clone() })?;
            }
            book::decide(self.db, ts, s.id, o.style.key(), &format!("Opened {}: expected {:+.2}R, risk Rs {:.0}, margin Rs {:.0}. {}.", said(x, o), o.pred, t.risk, t.margin, words(&x.sig, "It is ")))?;
            held.push(x.stock.symbol.clone());
            multi += o.style.by_pnl() as usize;
            n += 1;
        }
        Ok(n)
    }

    fn open(&self, s: &Sim, x: &Seen, o: &Offer, ts: i64, evening: bool) -> Trade {
        // 2% of the book, and never less than one lot: a stock is not skipped because its lot is large
        let lots = (RISK_SHARE * CAPITAL / o.risk).floor().clamp(1.0, MOST_LOTS);
        let dist = o.style.stop_atr() * x.b.atr;
        let (p, pnl) = (x.t.price, o.style.by_pnl());
        let on_stock = |v: f64| (!pnl && o.style != Style::BtstAm).then(|| rnd(v, 2));
        let mut t = Trade {
            sim: s.id.into(), style: o.style.key().into(), inst: o.inst.into(), symbol: x.stock.symbol.clone(), code: x.stock.code.clone(), side: o.side, lots, lot: x.stock.lot,
            legs: o.legs.clone(), entry_ts: ts, entry_day: date_iso(self.m.day), slot: x.t.slot, spot_in: p, spot: p, atr: x.b.atr, nd: x.b.nd, vix_in: x.t.vix,
            stop: on_stock(p - o.side * dist), target: on_stock(p + o.side * o.target_r * dist), pnl_stop: pnl.then_some(-o.risk * lots), pnl_target: pnl.then_some(o.goal * lots),
            risk: o.risk * lots, margin: o.margin * lots, pred: rnd(o.pred, 4), target_r: o.target_r, risk_pct: o.risk_pct, signal: words(&x.sig, ""), expiry: date_iso(o.expiry),
            last_day: date_iso(self.m.session_after(book::sessions_ahead(o.style, evening))), status: "open".into(), ..Default::default()
        };
        t.mark = rnd(t.gross_at(), 2);
        t
    }

    // ---- exits -----------------------------------------------------------------------------------------------------------

    fn exits(&mut self, now: &Dt, found: &mut Option<gap::Found>) -> Result<usize, Refused> {
        let mut open = book::trades(self.db, "status = 'open'").map_err(Refused::Other)?;
        if open.is_empty() {
            return Ok(0);
        }
        let mut codes: Vec<&str> = open.iter().flat_map(|t| t.legs.iter().map(|g| g.code.as_str()).chain([t.code.as_str()])).collect();
        codes.extend([self.m.nifty_code.as_str(), VIX]);
        codes.sort_unstable();
        codes.dedup();
        let got = self.quotes(&codes)?;
        let (day, time, ts) = (date_iso(self.m.day), now.time(), now.timestamp());
        let mut n = 0;
        for t in &mut open {
            let reached = found.as_ref().and_then(|f| {
                f.apply(t);
                f.reached.get(&t.id).cloned()
            });
            let q = got.get(&t.code);
            let spot = q.map(|q| q.live_price.0).filter(|x| x.is_finite() && *x > 0.0);
            let sides: Vec<Option<(f64, f64)>> = t.legs.iter().map(|g| got.get(&g.code).and_then(|q| { let (b, a, _, _) = q.best(); (b > 0.0 && a >= b).then_some((b, a)) })).collect();
            let fresh = sides.iter().all(Option::is_some);
            for (g, s) in t.legs.iter_mut().zip(&sides) {
                if let Some((b, a)) = s {
                    g.now = (a + b) / 2.0;
                }
            }
            t.spot = spot.unwrap_or(t.spot);
            t.mark = rnd(t.gross_at(), 2);
            if fresh {
                (t.best, t.worst) = (t.best.max(t.mark), t.worst.min(t.mark));
            }
            let mut why = reached.as_ref().map(|r| r.why).or_else(|| self.leave(t, spot, fresh, &day, time));
            if why.is_none() && t.style().by_pnl() && fresh && !self.m.short && time >= hm(EVENING) && t.looked.as_deref() != Some(day.as_str()) {
                why = self.evening_look(t, q, &got, &day, ts);
            }
            if let Some(w) = why {
                // out at the bid and ask; a leg nobody quotes goes at its last price with the wide spread of a stop
                let fills: Vec<f64> = t.legs.iter().zip(&sides).map(|(g, s)| match s {
                    Some((b, a)) => if g.q > 0.0 { *b } else { *a },
                    None => (g.now - g.q * (maths::STOP_SPREAD * g.now).max(maths::TICK)).max(maths::TICK),
                }).collect();
                let fills = reached.and_then(|r| r.fills).unwrap_or(fills);
                let qty = t.qty();
                let costs: f64 = t.legs.iter().zip(&fills).map(|(g, x)| maths::order_cost(g.entry, qty, g.q > 0.0) + maths::order_cost(*x, qty, g.q < 0.0)).sum();
                book::close(t, &fills, costs, ts, w);
                if let Some(f) = found.as_mut() {
                    f.closed(t, ts);
                }
                n += 1;
            }
            book::save(self.db, t).map_err(Refused::Other)?;
        }
        Ok(n)
    }

    /// Whether a trade has to go now, and why.
    fn leave(&self, t: &Trade, spot: Option<f64>, fresh: bool, day: &str, time: NaiveTime) -> Option<&'static str> {
        let last = day >= t.last_day.as_str() && !self.m.short;
        if day > t.last_day.as_str() && !self.m.short {
            return (time >= hm(MORNING)).then_some("time");      // the program was off on its last day
        }
        match t.style() {
            Style::BtstAm => (last && time >= hm(MORNING)).then_some("morning"),
            Style::Intraday | Style::Btst => {
                if let Some(s) = spot {
                    if t.stop.is_some_and(|x| t.side * (s - x) <= 0.0) {
                        return Some("stop");
                    }
                    if t.target.is_some_and(|x| t.side * (s - x) >= 0.0) {
                        return Some("target");
                    }
                }
                (last && time >= hm(DAY_END)).then_some("time")
            }
            _ => {
                // on its own result, and only when every leg has a price
                if fresh {
                    if t.pnl_stop.is_some_and(|x| t.mark <= x) {
                        return Some(if t.pnl_stop.is_some_and(|x| x >= 0.0) { "breakeven" } else { "stop" });
                    }
                    if t.pnl_target.is_some_and(|x| t.mark >= x) {
                        return Some("target");
                    }
                }
                (last && time >= hm(EVENING)).then_some("time")
            }
        }
    }

    /// The 15:20 look at a trade that stays open: the stop goes to cost once it closed 1.5R ahead, and on Profile 6 the
    /// manager may close it.
    fn evening_look(&self, t: &mut Trade, q: Option<&Quote>, got: &HashMap<String, Quote>, day: &str, ts: i64) -> Option<&'static str> {
        t.looked = Some(day.to_string());
        if t.mark >= 1.5 * t.risk && t.pnl_stop.is_some_and(|x| x < 0.0) {
            t.pnl_stop = Some(0.0);
        }
        let managed = book::sim(&t.sim).is_some_and(|s| s.manager) && !t.sim.ends_with(PLAIN) && t.style() == Style::Multiday;
        let (b, q) = (self.m.before.get(&t.symbol)?, q?);
        let px = |c: &str| got.get(c).map(|q| q.live_price.0).filter(|x| x.is_finite() && *x > 0.0);
        if !managed {
            return None;
        }
        let entry = parse_date(&t.entry_day)?;
        let gone = {
            let (mut d, mut n) = (entry, 0.0);
            while d < self.m.day {
                d += Duration::days(1);
                n += is_operating_day(d, &self.m.holidays) as i64 as f64;
            }
            n
        };
        let r = t.mark / t.risk;
        let s = State {
            r, best: t.best / t.risk, worst: t.worst / t.risk, held: gone + 1.0 - t.slot, left: self.m.sessions_to(parse_date(&t.expiry)?) as f64, side: t.side, price: t.spot, entry: t.spot_in,
            atr: t.atr, pc: b.pc, high: q.day_high.0.max(t.spot), low: q.day_low.0.min(t.spot), h20: b.h20, l20: b.l20, nd: t.nd,
            nifty: (px(&self.m.nifty_code)? / self.m.nifty.pc).ln() / self.m.nifty.nd, vix: px(VIX)?, vix0: t.vix_in, risk_pct: t.risk_pct, pred: t.pred,
        };
        let more = self.models.manager.predict_one(&maths::manager_inputs(&s, &t.inst).iter().map(|x| *x as f32 as f64).collect::<Vec<_>>());
        if more < -self.models.leave {
            t.manager = json!([{"ts": ts, "act": "exit", "text": format!("Closed at the 15:20 look: it stood at {r:+.2}R and was expected to make {more:+.2}R from here.")}]);
            return Some("manager");
        }
        t.says = Some(format!("Kept at the 15:20 look: it stood at {r:+.2}R and was expected to make {more:+.2}R from here."));
        None
    }
}

/// Codes of the candles to read: every F&O stock's, Nifty's and the VIX's.
pub fn candle_codes(m: &Master) -> (Vec<String>, String) {
    let (names, nifty) = crate::stocks::codes(m);
    let mut v = vec![nifty.clone(), VIX.into()];
    v.extend(names.into_values());
    (v, nifty)
}

/// When the program looks next: every minute while a trade is open, every five otherwise, and whether that look decides.
pub fn next_look(now: &Dt, open: bool, cfg: &dcore::Settings) -> Option<(Dt, bool)> {
    let (start, end) = session_bounds(now.date_naive(), cfg);
    let short = dcore::calendar::short_session(now.date_naive());
    let mut t = (*now + Duration::seconds(1)).with_second(20)?.with_nanosecond(0)?;
    if t <= *now {
        t += Duration::minutes(1);
    }
    t = t.max(start + Duration::seconds(80));
    while t < end {
        let five = (t.time().minute() as i64 * 60) % EVERY == 0;
        let clock = t.time();
        let decides = five && !short && ((clock >= hm(FIRST) && clock <= hm(LAST)) || (clock >= hm(EVENING) && clock < hm((15, 25))));
        if decides || open || five {
            return Some((t, decides));
        }
        t += Duration::minutes(1);
    }
    None
}

/// GET /data/recorder/stock_algo
pub fn view(dir: &std::path::Path, now: &Dt) -> Res<Value> {
    let midnight = now.timestamp() - now.time().num_seconds_from_midnight() as i64;
    book::view(dir, midnight)
}
