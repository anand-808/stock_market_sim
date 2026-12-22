//! The evening job of the stock models (`record stocks`): after the close it reads every F&O stock's daily candles,
//! runs the stock forecaster (`opening::stock_forecaster`), and writes down
//!
//! * every stock's forecast, listed or not: the chance of a big move up and down within 5 sessions, and how far the
//!   best and worst close are likely to be (models `stock_forecaster`);
//! * the top picks of the desk's rule (`picker_rule`) and of the learned ranking (`picker_learned`), side by side.
//!
//! Five sessions later it scores them: the forecasts against the closes that followed, each pick by the standard trade
//! on the stock (in at the next open, stop 1 ATR, target 2 ATRs, out after 5 sessions, 0.1% costs), in units of the
//! risk at the stop. That is on the stock's own price, not on its option.
//!
//! The desk shows the learned ranking's picks from here (`view`), so what is on the page is what was logged. Nothing
//! in this job opens a trade.

use std::collections::{BTreeMap, HashMap};
use std::path::Path;

use chrono::{Duration, NaiveDate};
use dcore::clock::{date_iso, market_zone, parse_date, Dt};
use dcore::pyjson::fnum;
use dcore::Settings;
use opening::stock_forecaster::{self as sf, Forecast, Market, Models};
use quant::stock_picker::{self as sp, DailyBar, PickerSettings};
use rusqlite::Connection;
use serde_json::{json, Map, Value};

use crate::master::Master;
use crate::net::Fetch;
use crate::predlog::{self, Is, Prediction};
use crate::quotes::{self, Refused, PACE};
use crate::{rnd, text, Res};

/// The most codes INDstocks takes in one call for candles; more is refused.
pub const CODES_PER_CALL: usize = 5;
/// The most calendar days of daily candles in one answer; a longer range comes back without its start.
pub const DAYS_PER_CALL: i64 = 365;
/// Calendar days read: about 440 sessions. The forecaster's longest inputs look back 370.
pub const HISTORY_DAYS: i64 = 645;
/// Sessions of history most stocks must have, or nothing is logged: a forecast made without them would be another
/// model's, and the first one logged stands.
pub const ENOUGH: usize = 390;
/// Picks of each ranking kept a day.
pub const TOP: usize = 10;
pub const SESSIONS: usize = sf::HORIZON;
pub const VIX: &str = "NIDX_40000107";

pub const FORECASTER: &str = "stock_forecaster";
pub const RULE: &str = "picker_rule";
pub const LEARNED: &str = "picker_learned";
pub const PICK: &str = "pick_r";

/// Daily candles by the broker's code, oldest first.
pub type ByCode = BTreeMap<String, Vec<DailyBar>>;

/// Daily candles from an INDstocks `/market/historical/1day` answer: {code: bars}, oldest first.
pub fn parse_candles(body: &Value, codes: &[String], cfg: &Settings) -> ByCode {
    let tz = market_zone(cfg);
    let mut out = BTreeMap::new();
    for code in codes {
        let Some(Value::Array(candles)) = body.get("data").and_then(|d| d.get(code)).and_then(|c| c.get("candles")) else { continue };
        let f = |c: &Value, k: &[&str]| k.iter().find_map(|k| c.get(*k).and_then(Value::as_f64)).unwrap_or(f64::NAN);
        let mut bars: Vec<DailyBar> = candles
            .iter()
            .filter_map(|c| {
                let ts = c.get("ts").and_then(Value::as_f64)?;
                let secs = if ts > 1e11 { (ts / 1000.0) as i64 } else { ts as i64 };
                let day = chrono::DateTime::from_timestamp(secs, 0)?.with_timezone(&tz).date_naive();
                let b = DailyBar { day, open: f(c, &["o", "open"]), high: f(c, &["h", "high"]), low: f(c, &["l", "low"]), close: f(c, &["c", "close"]), volume: f(c, &["v", "volume"]) };
                [b.open, b.high, b.low, b.close].iter().all(|x| x.is_finite() && *x > 0.0).then_some(b)
            })
            .collect();
        bars.sort_by_key(|b| b.day);
        bars.dedup_by_key(|b| b.day);
        out.insert(code.clone(), bars);
    }
    out
}

/// Daily candles of `codes` up to `now`, a year at a time. A group that fails twice is left out and named.
pub fn fetch(f: &dyn Fetch, token: &str, codes: &[String], now: &Dt, cfg: &Settings, sleep: &dyn Fn(f64)) -> Res<(ByCode, Vec<String>)> {
    let mut out = ByCode::new();
    let (mut bad, mut in_a_row) = (vec![], 0);
    for group in codes.chunks(CODES_PER_CALL) {
        let mut end = *now;
        let first = *now - Duration::days(HISTORY_DAYS);
        while end > first {
            let start = (end - Duration::days(DAYS_PER_CALL - 1)).max(first);
            let path = format!("/market/historical/1day?scrip-codes={}&start_time={}&end_time={}", group.join(","), start.timestamp_millis(), end.timestamp_millis());
            sleep(PACE);
            let got = match quotes::broker(f, token, &path, 20.0) {
                Err(Refused::Busy(s)) => {
                    sleep(s);
                    quotes::broker(f, token, &path, 20.0)
                }
                Err(Refused::Other(_)) => {
                    sleep(PACE);
                    quotes::broker(f, token, &path, 20.0)
                }
                r => r,
            };
            match got.map_err(|e| (matches!(e, Refused::Token), e.to_string())).and_then(|b| serde_json::from_slice::<Value>(&b).map_err(|e| (false, e.to_string()))) {
                Ok(body) => {
                    in_a_row = 0;
                    for (code, bars) in parse_candles(&body, group, cfg) {
                        out.entry(code).or_default().extend(bars);
                    }
                }
                Err((true, e)) => return Err(e),
                Err((_, e)) => {
                    in_a_row += 1;
                    bad.push(format!("{}: {e}", group.join(",")));
                    if in_a_row >= 4 {
                        return Err(format!("four calls for candles failed in a row, last {e}"));
                    }
                }
            }
            end = start - Duration::seconds(1);
        }
    }
    for bars in out.values_mut() {
        bars.sort_by_key(|b| b.day);
        bars.dedup_by_key(|b| b.day);
    }
    out.retain(|_, b| !b.is_empty());
    Ok((out, bad))
}

/// One day's work of the models on the candles.
pub struct Evening {
    pub day: NaiveDate,
    pub all: Vec<Forecast>,
    pub rule: Vec<Picked>,
    pub learned: Vec<Picked>,
}

#[derive(Clone, Debug)]
pub struct Picked {
    pub symbol: String,
    pub side: i32,
    pub score: f64,
    /// the rule's own confidence; the learned ranking gives none
    pub confidence: f64,
    pub close: f64,
    pub atr: f64,
}

/// The forecasts and both rankings on the close of `day`. Err when the history is too short to trust them.
pub fn evening(stocks: &BTreeMap<String, Vec<DailyBar>>, nifty: &[DailyBar], vix: &[DailyBar], day: NaiveDate, m: &Models) -> Res<Evening> {
    let on = |b: &[DailyBar]| b.last().is_some_and(|x| x.day == day);
    let there = stocks.values().filter(|b| on(b)).count();
    if there == 0 || there * 10 < stocks.len() * 9 {
        return Err(format!("only {there} of {} stocks have their candle of {day} yet", stocks.len()));
    }
    let long = stocks.values().filter(|b| b.len() >= ENOUGH).count();
    if long * 10 < stocks.len() * 8 {
        return Err(format!("only {long} of {} stocks have {ENOUGH} sessions of candles", stocks.len()));
    }
    if !on(nifty) || !on(vix) || nifty.len() < ENOUGH {
        return Err(format!("Nifty's or the VIX's candles do not reach {day}"));
    }
    let line = |b: &[DailyBar]| b.iter().map(|x| (x.day, x.close)).collect::<Vec<_>>();
    let all = sf::forecast(stocks, &Market::new(&line(nifty), &line(vix)), &sf::sectors(), m);
    let by: HashMap<&str, &Forecast> = all.iter().map(|x| (x.row.symbol.as_str(), x)).collect();
    let learned = sf::rank(&all, m)
        .into_iter()
        .take(TOP)
        .map(|r| {
            let row = &by[r.symbol.as_str()].row;
            Picked { symbol: r.symbol.clone(), side: r.side, score: r.score, confidence: f64::NAN, close: row.close, atr: row.atr }
        })
        .collect();
    // the rule scans the same stocks on the same day
    let today: BTreeMap<String, Vec<DailyBar>> = stocks.iter().filter(|(_, b)| on(b)).map(|(s, b)| (s.clone(), sf::join_breaks(b))).collect();
    let rule = sp::scan(&today, &PickerSettings { top_n: TOP, ..Default::default() }, &[], &[])
        .picks
        .into_iter()
        .filter_map(|r| {
            let s = r.signal?;
            Some(Picked { symbol: r.symbol, side: s.direction, score: s.score, confidence: s.confidence, close: r.measures.close, atr: r.measures.atr })
        })
        .collect();
    Ok(Evening { day, all, rule, learned })
}

fn pct(log_move: f64) -> f64 {
    (log_move.exp() - 1.0) * 100.0
}

/// Whether the day's forecasts are in the log already.
pub fn logged(c: &Connection, day: NaiveDate) -> bool {
    c.query_row("SELECT 1 FROM predictions WHERE model = ? AND day = ? LIMIT 1", [FORECASTER, &date_iso(day)], |_| Ok(())).is_ok()
}

/// Writes the evening down; returns how many predictions were new.
pub fn log(c: &Connection, e: &Evening, m: &Models, at: &str) -> Res<usize> {
    let day = date_iso(e.day);
    let mut n = 0;
    let mut put = |mut p: Prediction, version: &str| -> Res<()> {
        p.made_at = at.into();
        p.version = version.into();
        p.sessions = Some(SESSIONS as i64);
        p.reference = format!("{day} +{SESSIONS}");
        p.horizon = predlog::days_text(SESSIONS);
        n += predlog::log(c, &p)? as usize;
        Ok(())
    };
    let (up, down) = sf::lists(&e.all, m, |_| true);
    // its place on the up or down list, when it is on it, with what the page shows beside it
    let place = |l: &[sf::Listed]| -> HashMap<String, Value> {
        l.iter()
            .map(|x| {
                let level = json!({"rank": x.rank, "sector": x.sector, "close": fnum(rnd(x.close, 2)), "atr": fnum(rnd(x.atr, 4)),
                                   "breakout": fnum(rnd(x.breakout_level, 2)), "broken": x.already_broken, "volume_x": fnum(rnd(x.volume_x, 2)),
                                   "move_pct": fnum(rnd(x.expected_move_pct, 2)), "against": fnum(rnd(x.against, 4))});
                (x.symbol.clone(), level)
            })
            .collect()
    };
    let (up, down) = (place(&up), place(&down));
    for x in &e.all {
        let (sym, nd) = (x.row.symbol.as_str(), x.row.normal_day);
        for (target, value, base, level, place) in [
            ("close_up_chance", x.p_up, m.base_up, pct(sf::BIG * nd), up.get(sym)),
            ("close_down_chance", x.p_dn, m.base_dn, pct(-sf::BIG * nd), down.get(sym)),
        ] {
            let mut p = Prediction::new(&day, FORECASTER, sym, target, Is::Chance, value);
            (p.baseline, p.level) = (base, level);
            p.extra = place.cloned().unwrap_or(Value::Null);
            put(p, &m.version)?;
        }
        for (target, value) in [("up5_pct", pct(x.up5 * nd)), ("dn5_pct", pct(x.dn5 * nd))] {
            let mut p = Prediction::new(&day, FORECASTER, sym, target, Is::Number, value);
            p.unit = "%".into();
            put(p, &m.version)?;
        }
    }
    for (model, version, picks) in [(RULE, "v0", &e.rule), (LEARNED, m.version.as_str(), &e.learned)] {
        for (i, k) in picks.iter().enumerate() {
            let mut p = Prediction::new(&day, model, &k.symbol, PICK, Is::Class, f64::NAN);
            p.label = Some(if i < 5 { "top 5" } else { "6 to 10" }.into());
            p.confidence = k.confidence;
            p.unit = "R".into();
            p.extra = json!({"rank": i + 1, "side": k.side, "score": fnum(rnd(k.score, 6)), "close": fnum(k.close), "atr": fnum(rnd(k.atr, 6))});
            put(p, version)?;
        }
    }
    Ok(n)
}

/// Scores the open predictions whose five sessions are over; `stocks` holds finished sessions only. Returns
/// (scored, given up).
pub fn score(c: &Connection, stocks: &BTreeMap<String, Vec<DailyBar>>, today: NaiveDate, at: &str) -> Res<(usize, usize)> {
    let (mut scored, mut lost) = (0, 0);
    let names: Vec<String> = {
        let mut st = c.prepare("SELECT DISTINCT instrument FROM predictions WHERE status = 'open' AND model IN (?, ?, ?)").map_err(text)?;
        let v = st.query_map([FORECASTER, RULE, LEARNED], |r| r.get(0)).map_err(text)?.collect::<rusqlite::Result<_>>().map_err(text)?;
        v
    };
    let s = PickerSettings::default();
    for name in names {
        let bars = stocks.get(&name).map(|b| sf::join_breaks(b)).unwrap_or_default();
        for o in predlog::open_ones(c, "instrument = ? AND model IN (?, ?, ?)", &[&name, &FORECASTER, &RULE, &LEARNED])? {
            let Some(day) = parse_date(&o.day) else { continue };
            let Ok(t) = bars.binary_search_by_key(&day, |b| b.day) else {
                // left the F&O list, or its candle of that day is gone
                if (today - day).num_days() > 30 {
                    predlog::lose(c, o.id, "the stock's prices are not given any more", at)?;
                    lost += 1;
                }
                continue;
            };
            let next = &bars[t + 1..];
            if next.len() < SESSIONS {
                if (today - day).num_days() > 30 {
                    predlog::lose(c, o.id, "the stock stopped trading", at)?;
                    lost += 1;
                }
                continue;
            }
            let moves = || next[..SESSIONS].iter().map(|b| (b.close / bars[t].close - 1.0) * 100.0);
            let (best, worst) = (moves().fold(f64::NEG_INFINITY, f64::max), moves().fold(f64::INFINITY, f64::min));
            let yes = |b: bool| Some(b as i64 as f64);
            let actual = match o.target.as_str() {
                "close_up_chance" => yes(best >= o.level),
                "close_down_chance" => yes(worst <= o.level),
                "up5_pct" => Some(best),
                "dn5_pct" => Some(worst),
                // the ATR again from the candles: a split since then changed the scale
                PICK => sp::measures_at(&bars, t).and_then(|m| sp::standard_trade_r(&bars, t, o.extra["side"].as_i64().unwrap_or(0) as i32, m.atr, &s)),
                _ => None,
            };
            match actual {
                Some(x) => {
                    predlog::score(c, &o, x, None, at)?;
                    scored += 1;
                }
                None => {
                    predlog::lose(c, o.id, "it cannot be scored from the candles", at)?;
                    lost += 1;
                }
            }
        }
    }
    Ok((scored, lost))
}

/// The broker's codes to ask for: every F&O stock's, then Nifty's and the VIX's.
pub fn codes(m: &Master) -> (BTreeMap<String, String>, String) {
    let nifty = dcore::underlyings::all().iter().find(|u| u.key == "nifty").map(|u| u.index_code()).unwrap_or_default();
    (m.stocks.values().map(|s| (s.symbol.clone(), s.code.clone())).collect(), nifty)
}

// ---- for the desk ------------------------------------------------------------------------------------------------------

fn picks_of(c: &Connection, model: &str, day: &str) -> Res<Vec<Value>> {
    let mut st = c.prepare("SELECT instrument, extra, status, actual, confidence FROM predictions WHERE model = ? AND day = ? ORDER BY id").map_err(text)?;
    let rows = st
        .query_map([model, day], |r| {
            let extra: Value = r.get::<_, Option<String>>(1)?.and_then(|t| serde_json::from_str(&t).ok()).unwrap_or(Value::Null);
            Ok(json!({"symbol": r.get::<_, String>(0)?, "rank": extra["rank"], "side": extra["side"], "score": extra["score"], "close": extra["close"],
                      "atr": extra["atr"], "confidence": r.get::<_, Option<f64>>(4)?, "status": r.get::<_, String>(2)?, "result_r": r.get::<_, Option<f64>>(3)?}))
        })
        .map_err(text)?;
    rows.collect::<rusqlite::Result<_>>().map_err(text)
}

/// The last evening's picks of both rankings, how each has done so far, and how the two lists of the forecaster have.
pub fn view(dir: &Path) -> Res<Value> {
    let c = crate::db::open_read_only(&predlog::path(dir)).ok_or("the stock models have not run on this machine yet")?;
    let day: Option<String> = c.query_row("SELECT MAX(day) FROM predictions WHERE model = ?", [FORECASTER], |r| r.get(0)).map_err(text)?;
    let day = day.ok_or("the stock models have not run on this machine yet")?;
    let mut so_far = Map::new();
    for model in [RULE, LEARNED] {
        let mut st = c
            .prepare(
                "SELECT label, COUNT(*), COUNT(DISTINCT day), AVG(actual), AVG(actual > 0), MIN(day) FROM predictions \
                 WHERE model = ? AND status = 'scored' GROUP BY label ORDER BY label DESC",
            )
            .map_err(text)?;
        let rows = st
            .query_map([model], |r| {
                Ok(json!({"picks": r.get::<_, String>(0)?, "n": r.get::<_, i64>(1)?, "days": r.get::<_, i64>(2)?, "mean_r": fnum(rnd(r.get(3)?, 4)),
                          "won": fnum(rnd(r.get(4)?, 4)), "since": r.get::<_, String>(5)?}))
            })
            .map_err(text)?;
        so_far.insert(model.into(), Value::Array(rows.collect::<rusqlite::Result<_>>().map_err(text)?));
    }
    let mut lists = Map::new();
    for (name, target) in [("up", "close_up_chance"), ("down", "close_down_chance")] {
        let v = c
            .query_row(
                "SELECT COUNT(*), COUNT(DISTINCT day), AVG(value), AVG(actual), AVG(error * error), AVG(baseline_error * baseline_error), \
                 AVG(CASE WHEN json_extract(extra, '$.rank') <= 10 THEN actual END) FROM predictions WHERE model = ? AND target = ? AND status = 'scored'",
                [FORECASTER, target],
                |r| {
                    let x = |i: usize| -> rusqlite::Result<Value> { Ok(r.get::<_, Option<f64>>(i)?.map_or(Value::Null, |x| fnum(rnd(x, 4)))) };
                    Ok(json!({"n": r.get::<_, i64>(0)?, "days": r.get::<_, i64>(1)?, "said": x(2)?, "happened": x(3)?, "brier": x(4)?, "baseline_brier": x(5)?, "top10_happened": x(6)?}))
                },
            )
            .map_err(text)?;
        lists.insert(name.into(), v);
    }
    Ok(json!({"ready": true, "day": day, "rule": picks_of(&c, RULE, &day)?, "learned": picks_of(&c, LEARNED, &day)?, "so_far": so_far, "lists": lists,
              "how": "Each pick is followed by the standard trade on the stock: in at the next open, stop 1 ATR, target 2 ATRs, out after 5 sessions, after costs. \
                      R is the loss at the stop. Option prices are not in it."}))
}
