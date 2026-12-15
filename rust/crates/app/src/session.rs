//! Session save/restore (`feeds::session_store`) for the desk.
//!
//! Saved: every attribute of Python's SESSION_ATTRS: the practice market (seed, inputs, clock, the synthetic feed
//! as a replayable log of its calls, both chains, the day's spots and the made-up daily history), the paper
//! simulator (positions, journal, risk book, exit manager), its message, SimLab (positions with their levels,
//! GTT orders, undo history, scenario), the watchlist, the trade generator (with its fitted models), headlines
//! and alerts, the overnight planner (with its fitted models), server auto step and the "while you were away"
//! log. Objects are written with `store::persist` (floats exact, NaN included); connections (the store, broker
//! feeds, journal listeners, clocks, the premium model) are taken over from the running desk on restore.

use std::collections::BTreeMap;
use std::sync::Arc;

use dcore::clock::{date_iso, dt_iso};
use dcore::{ChainFrame, ChainRow, Kind};
use feeds::session_store::SessionState;
use quant::util::Bar;
use serde_json::{json, Map, Value};
use sim::simlab::SimulationSession;
use sim::simulator::Simulator;
use store::persist::{from_value, to_value};
use rank::generator::PaperTrader;
use store::news::NewsSL;
use decide::overnight::OvernightPlanner;
use indexmap::IndexMap;

use crate::state::{DeskState, SynthMarket};

fn num(x: f64) -> Value {
    dcore::pyjson::fnum(x)
}

fn named(k: &'static str) -> impl Fn(String) -> String {
    move |e| format!("{k}: {e}")
}

fn f(v: &Value) -> f64 {
    v.as_f64().unwrap_or(f64::NAN)
}

pub fn frame_to_json(fr: &ChainFrame) -> Value {
    let rows: Vec<Value> = fr
        .rows
        .iter()
        .map(|r| {
            json!([date_iso(r.expiry), r.strike, if r.kind == Kind::Upper { "CE" } else { "PE" }, num(r.ltp), num(r.bid), num(r.ask),
                   num(r.bid_qty), num(r.ask_qty), num(r.volume), num(r.oi), num(r.iv)])
        })
        .collect();
    json!({"ts": dt_iso(&fr.ts), "spot": num(fr.spot), "futures": num(fr.futures), "vix": num(fr.vix), "source": fr.source, "rows": rows})
}

pub fn frame_from_json(v: &Value, cfg: &dcore::Settings) -> Result<ChainFrame, String> {
    let ts = v["ts"].as_str().and_then(|s| dcore::clock::parse_dt(s, cfg)).ok_or("frame: bad ts")?;
    let mut rows = vec![];
    for r in v["rows"].as_array().ok_or("frame: no rows")? {
        let a = r.as_array().ok_or("frame: bad row")?;
        if a.len() != 11 {
            return Err("frame: bad row".into());
        }
        rows.push(ChainRow {
            expiry: a[0].as_str().and_then(dcore::clock::parse_date).ok_or("frame: bad expiry")?,
            strike: f(&a[1]),
            kind: if a[2] == json!("CE") { Kind::Upper } else { Kind::Lower },
            ltp: f(&a[3]),
            bid: f(&a[4]),
            ask: f(&a[5]),
            bid_qty: f(&a[6]),
            ask_qty: f(&a[7]),
            volume: f(&a[8]),
            oi: f(&a[9]),
            iv: f(&a[10]),
        });
    }
    Ok(ChainFrame { ts, spot: f(&v["spot"]), rows, futures: f(&v["futures"]), vix: f(&v["vix"]), source: v["source"].as_str().unwrap_or("").to_string() })
}

fn bars_to_json(bars: &[Bar]) -> Value {
    json!(bars
        .iter()
        .map(|b| json!([b.day, num(b.open), num(b.high), num(b.low), num(b.close), b.vix_close.map(num).unwrap_or(Value::Null), b.source]))
        .collect::<Vec<_>>())
}

fn bars_from_json(v: &Value) -> Result<Vec<Bar>, String> {
    v.as_array()
        .ok_or("daily_bars: not a list")?
        .iter()
        .map(|b| {
            let a = b.as_array().filter(|a| a.len() == 7).ok_or("daily_bars: bad bar")?;
            Ok(Bar {
                day: a[0].as_str().unwrap_or("").to_string(),
                open: f(&a[1]),
                high: f(&a[2]),
                low: f(&a[3]),
                close: f(&a[4]),
                vix_close: a[5].as_f64(),
                source: a[6].as_str().unwrap_or("").to_string(),
            })
        })
        .collect()
}

/// The desk as the session store sees it.
pub struct SessionView<'a>(pub &'a DeskState);

impl SessionState for SessionView<'_> {
    fn session_values(&self, attrs: &[&str]) -> Result<Map<String, Value>, String> {
        // the watchlist first: its lock is taken before the desk's elsewhere, never inside it
        let watched = if attrs.contains(&"watched") { Some(to_value(&*self.0.watched.lock())?) } else { None };
        let g = self.0.inner.lock();
        let mut out = Map::new();
        for a in attrs {
            let v = match *a {
                "seed" => json!(g.seed),
                "market" => Value::Object(g.market.clone()),
                "clock" => json!(dt_iso(&g.clock)),
                "feed" => g.feed.to_json(),
                "prev" => frame_to_json(&g.prev),
                "frame" => frame_to_json(&g.frame),
                "day_spots" => {
                    let m: Map<String, Value> = g.day_spots.iter().map(|(d, s)| (date_iso(*d), json!(s.iter().map(|x| num(*x)).collect::<Vec<_>>()))).collect();
                    Value::Object(m)
                }
                "daily_bars" => bars_to_json(&g.daily_bars),
                "sim_message" => json!(g.sim_message),
                "autorun" => Value::Object(g.autorun.clone()),
                "autorun_steps" => json!(g.autorun_steps),
                "away_log" => json!(g.away_log),
                "away_seq" => json!(g.away_seq),
                "sim" => to_value(&g.sim)?,
                "simlab" => to_value(&g.simlab)?,
                "generator" => to_value(&g.generator)?,
                "news" => to_value(&g.news)?,
                "overnight" => to_value(&g.overnight)?,
                "watched" => watched.clone().unwrap_or(Value::Null),
                _ => continue,
            };
            out.insert((*a).to_string(), v);
        }
        Ok(out)
    }

    fn apply_session_values(&mut self, values: Map<String, Value>) -> Result<(), String> {
        let cfg = &self.0.cfg;
        // parse everything first: all or nothing
        let mut feed = None;
        let mut prev = None;
        let mut frame = None;
        let mut day_spots = None;
        let mut bars = None;
        let mut clock = None;
        let mut sim: Option<Simulator> = None;
        let mut simlab: Option<SimulationSession> = None;
        let mut generator: Option<PaperTrader> = None;
        let mut news: Option<NewsSL> = None;
        let mut overnight: Option<OvernightPlanner> = None;
        let mut watched: Option<IndexMap<String, Value>> = None;
        for (k, v) in &values {
            match k.as_str() {
                "sim" => sim = Some(from_value(v).map_err(named("sim"))?),
                "simlab" => {
                    let mut lab: SimulationSession = from_value(v).map_err(named("simlab"))?;
                    lab.reprice_base().map_err(|e| format!("simlab: {e:?}"))?;
                    simlab = Some(lab);
                }
                "generator" => generator = Some(from_value(v).map_err(named("generator"))?),
                "news" => news = Some(from_value(v).map_err(named("news"))?),
                "overnight" => overnight = Some(from_value(v).map_err(named("overnight"))?),
                "watched" => watched = Some(from_value(v).map_err(named("watched"))?),
                "feed" => feed = Some(SynthMarket::from_json(v, cfg)?),
                "prev" => prev = Some(Arc::new(frame_from_json(v, cfg)?)),
                "frame" => frame = Some(Arc::new(frame_from_json(v, cfg)?)),
                "clock" => clock = Some(v.as_str().and_then(|s| dcore::clock::parse_dt(s, cfg)).ok_or("clock: bad time")?),
                "day_spots" => {
                    let mut m = BTreeMap::new();
                    for (d, s) in v.as_object().ok_or("day_spots: not a dict")? {
                        let day = dcore::clock::parse_date(d).ok_or("day_spots: bad day")?;
                        m.insert(day, s.as_array().ok_or("day_spots: bad list")?.iter().map(f).collect());
                    }
                    day_spots = Some(m);
                }
                "daily_bars" => bars = Some(Arc::new(bars_from_json(v)?)),
                _ => {}
            }
        }
        let mut g = self.0.inner.lock();
        for (k, v) in values {
            match k.as_str() {
                "seed" => g.seed = v.as_i64().ok_or("seed: not an int")?,
                "market" => g.market = v.as_object().cloned().ok_or("market: not a dict")?,
                "sim_message" => g.sim_message = v.as_str().unwrap_or("").to_string(),
                "autorun" => g.autorun = v.as_object().cloned().ok_or("autorun: not a dict")?,
                "autorun_steps" => g.autorun_steps = v.as_i64().unwrap_or(0),
                "away_log" => g.away_log = v.as_array().cloned().unwrap_or_default(),
                "away_seq" => g.away_seq = v.as_i64().unwrap_or(0),
                _ => {}
            }
        }
        if let Some(x) = feed {
            g.feed = x;
        }
        if let Some(x) = prev {
            g.prev = x;
        }
        if let Some(x) = frame {
            g.frame = x;
        }
        if let Some(x) = clock {
            g.clock = x;
        }
        if let Some(x) = day_spots {
            g.day_spots = x;
        }
        if let Some(x) = bars {
            g.daily_bars = x;
        }
        if let Some(mut x) = sim {
            // the running desk's connections: its store, broker feed, journal listeners (notifications) and clock
            x.store = g.sim.store.take();
            x.feed = g.sim.feed.take();
            x.listeners = std::mem::take(&mut g.sim.listeners);
            x.clock = g.sim.clock.take();
            g.sim = x;
        }
        if let Some(mut x) = simlab {
            x.clock = g.simlab.clock.take();
            g.simlab = x;
        }
        if let Some(mut x) = generator {
            x.generator.premium_model = g.generator.generator.premium_model.take();
            g.generator = x;
        }
        if let Some(x) = news {
            g.news = x;
        }
        if let Some(x) = overnight {
            g.overnight = x;
        }
        drop(g);
        if let Some(x) = watched {
            *self.0.watched.lock() = x;
        }
        Ok(())
    }
}
