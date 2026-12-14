//! Export and import of paper trades (`feeds::desk_merge`) on the desk.

use std::collections::VecDeque;
use std::path::PathBuf;

use chrono::SecondsFormat;
use dcore::{Dt, Kind};
use feeds::desk_merge::MergeDesk;
use indexmap::IndexMap;
use quant::pricing::Greeks;
use serde_json::{json, Map, Value};
use sim::simulator::{Position, SafeExitRule};
use store::telemetry::TelemetryStore;
use strat::buyer::{BuyerExitRules, Mark};
use strat::strategies::{ExitRules, Leg, StrategyBuild};

use crate::state::DeskState;

/// The desk as export/import see it. Python pickles the simulator; here the running simulator travels as
/// `{"positions": {id: position}, "actions": [...]}` with every position written out in full (see
/// [`position_to_json`]), so an export from this desk brings its positions back on import. Python pickles
/// cannot be read and are reported as unreadable.
pub struct MergeView<'a>(pub &'a DeskState);

/// A float that survives the round trip exactly, NaN and infinities included.
fn fx(x: f64) -> Value {
    if x.is_finite() {
        json!(x)
    } else {
        json!(x.to_string())
    }
}

fn ofx(x: Option<f64>) -> Value {
    x.map(fx).unwrap_or(Value::Null)
}

fn dtx(dt: &Dt) -> Value {
    json!(dt.to_rfc3339_opts(SecondsFormat::AutoSi, false))
}

fn get<'v>(v: &'v Value, key: &str) -> Result<&'v Value, String> {
    v.get(key).ok_or_else(|| format!("missing {key}"))
}

/// A float written by [`fx`].
fn num(x: &Value) -> Option<f64> {
    match x {
        Value::Number(n) => n.as_f64(),
        Value::String(t) => t.parse::<f64>().ok(),
        _ => None,
    }
}

fn rf(v: &Value, key: &str) -> Result<f64, String> {
    num(get(v, key)?).ok_or_else(|| format!("{key} is not a number"))
}

fn rof(v: &Value, key: &str) -> Result<Option<f64>, String> {
    match v.get(key) {
        None | Some(Value::Null) => Ok(None),
        Some(_) => rf(v, key).map(Some),
    }
}

fn ri(v: &Value, key: &str) -> Result<i64, String> {
    get(v, key)?.as_i64().ok_or_else(|| format!("{key} is not a whole number"))
}

fn rb(v: &Value, key: &str) -> Result<bool, String> {
    get(v, key)?.as_bool().ok_or_else(|| format!("{key} is not true or false"))
}

fn rs(v: &Value, key: &str) -> Result<String, String> {
    get(v, key)?.as_str().map(String::from).ok_or_else(|| format!("{key} is not text"))
}

fn rdt(v: &Value, key: &str) -> Result<Dt, String> {
    let text = rs(v, key)?;
    chrono::DateTime::parse_from_rfc3339(&text).map_err(|_| format!("{key} is not a time"))
}

fn rodt(v: &Value, key: &str) -> Result<Option<Dt>, String> {
    match v.get(key) {
        None | Some(Value::Null) => Ok(None),
        Some(_) => rdt(v, key).map(Some),
    }
}

fn mark_to_json(m: &Mark) -> Value {
    let g = &m.net_greeks;
    json!({"trade_id": m.trade_id, "ts": dtx(&m.ts), "spot": fx(m.spot), "gd": fx(m.gd), "open_value": fx(m.open_value),
           "premium_paid": fx(m.premium_paid), "premium_left_pct": fx(m.premium_left_pct),
           "margin_used": fx(m.margin_used),
           "net_greeks": {"delta": fx(g.delta), "gamma": fx(g.gamma), "theta": fx(g.theta), "vega": fx(g.vega)},
           "decay_per_day": fx(m.decay_per_day), "distance_to_sl": fx(m.distance_to_sl),
           "distance_to_target": fx(m.distance_to_target), "breakeven_distance": fx(m.breakeven_distance),
           "days_held": fx(m.days_held), "sessions_held": m.sessions_held})
}

fn mark_from_json(v: &Value) -> Result<Mark, String> {
    let g = get(v, "net_greeks")?;
    Ok(Mark {
        trade_id: rs(v, "trade_id")?,
        ts: rdt(v, "ts")?,
        spot: rf(v, "spot")?,
        gd: rf(v, "gd")?,
        open_value: rf(v, "open_value")?,
        premium_paid: rf(v, "premium_paid")?,
        premium_left_pct: rf(v, "premium_left_pct")?,
        margin_used: rf(v, "margin_used")?,
        net_greeks: Greeks::new(rf(g, "delta")?, rf(g, "gamma")?, rf(g, "theta")?, rf(g, "vega")?),
        decay_per_day: rf(v, "decay_per_day")?,
        distance_to_sl: rf(v, "distance_to_sl")?,
        distance_to_target: rf(v, "distance_to_target")?,
        breakeven_distance: rf(v, "breakeven_distance")?,
        days_held: rf(v, "days_held")?,
        sessions_held: ri(v, "sessions_held")?,
    })
}

fn build_to_json(b: &StrategyBuild) -> Value {
    let legs: Vec<Value> = b
        .legs
        .iter()
        .map(|l| {
            json!({"kind": l.kind.value(), "strike": fx(l.strike), "expiry": dcore::clock::date_iso(l.expiry),
                   "side": l.side, "units": l.units, "entry": fx(l.entry), "entry_iv": fx(l.entry_iv)})
        })
        .collect();
    json!({"key": b.key, "title": b.title, "legs": legs, "multiple": b.multiple,
           "exit": {"sl_multiple": fx(b.exit.sl_multiple), "target_fraction": fx(b.exit.target_fraction),
                    "time_exit_minutes": b.exit.time_exit_minutes},
           "defined_risk": b.defined_risk, "spot_at_build": fx(b.spot_at_build),
           "futures_at_build": fx(b.futures_at_build), "built_at": b.built_at.as_ref().map(dtx)})
}

fn build_from_json(v: &Value) -> Result<StrategyBuild, String> {
    let mut legs = vec![];
    for l in get(v, "legs")?.as_array().ok_or("legs is not a list")? {
        let expiry = dcore::clock::parse_date(&rs(l, "expiry")?).ok_or("expiry is not a date")?;
        legs.push(Leg::new(
            Kind::parse(&rs(l, "kind")?)?,
            rf(l, "strike")?,
            expiry,
            ri(l, "side")?,
            ri(l, "units")?,
            rf(l, "entry")?,
            rf(l, "entry_iv")?,
        ));
    }
    let e = get(v, "exit")?;
    Ok(StrategyBuild {
        key: rs(v, "key")?,
        title: rs(v, "title")?,
        legs,
        multiple: ri(v, "multiple")?,
        exit: ExitRules::new(rf(e, "sl_multiple")?, rf(e, "target_fraction")?, ri(e, "time_exit_minutes")?),
        defined_risk: rb(v, "defined_risk")?,
        spot_at_build: rf(v, "spot_at_build")?,
        futures_at_build: rf(v, "futures_at_build")?,
        built_at: rodt(v, "built_at")?,
    })
}

/// One simulator position in full, for export (read back by [`position_from_json`]).
pub fn position_to_json(p: &Position) -> Value {
    let flags: Map<String, Value> = p.flags.iter().map(|(k, v)| (k.clone(), json!(v))).collect();
    json!({
        "trade_id": p.trade_id, "build": build_to_json(&p.build), "family": p.family, "holding": p.holding,
        "opened_at": dtx(&p.opened_at), "spot_at_entry": fx(p.spot_at_entry), "direction": p.direction,
        "sl_gd": fx(p.sl_gd), "original_sl_gd": fx(p.original_sl_gd), "target_gd": fx(p.target_gd),
        "time_exit": dtx(&p.time_exit),
        "safe_exit": p.safe_exit.map(|r| json!({"arm_fraction": fx(r.arm_fraction), "floor_gd": fx(r.floor_gd)})),
        "buyer_rules": p.buyer_rules.as_ref().map(BuyerExitRules::to_json),
        "units_open": p.units_open, "costs_paid": fx(p.costs_paid), "premium_paid": fx(p.premium_paid),
        "underlying_sl": ofx(p.underlying_sl), "realized_gross": fx(p.realized_gross), "status": p.status,
        "wall_gd": fx(p.wall_gd), "safe_exit_armed": p.safe_exit_armed, "first_target_hit": p.first_target_hit,
        "event_reduced": p.event_reduced, "decay_accrued": fx(p.decay_accrued),
        "last_mark": p.last_mark.as_ref().map(mark_to_json),
        "spot_marks": p.spot_marks.iter().map(|x| fx(*x)).collect::<Vec<_>>(),
        "levels_at_entry": p.levels_at_entry.map(|(a, b)| json!([fx(a), fx(b)])),
        "vix_at_entry": fx(p.vix_at_entry), "max_profit_at_entry": fx(p.max_profit_at_entry), "flags": flags,
        "exited_at": p.exited_at.as_ref().map(dtx), "exit_reason": p.exit_reason, "final_gd": ofx(p.final_gd),
    })
}

/// A position written by [`position_to_json`].
pub fn position_from_json(v: &Value) -> Result<Position, String> {
    let opt = |key: &str| v.get(key).filter(|x| !x.is_null());
    let safe_exit = match opt("safe_exit") {
        Some(r) => Some(SafeExitRule { arm_fraction: rf(r, "arm_fraction")?, floor_gd: rf(r, "floor_gd")? }),
        None => None,
    };
    let buyer_rules = opt("buyer_rules").map(BuyerExitRules::from_json).transpose()?;
    let last_mark = opt("last_mark").map(mark_from_json).transpose()?;
    let units_open = get(v, "units_open")?
        .as_array()
        .ok_or("units_open is not a list")?
        .iter()
        .map(|x| x.as_i64().ok_or_else(|| "units_open holds a non-integer".to_string()))
        .collect::<Result<Vec<i64>, String>>()?;
    let spot_marks = get(v, "spot_marks")?
        .as_array()
        .ok_or("spot_marks is not a list")?
        .iter()
        .map(|x| num(x).ok_or_else(|| "spot_marks holds a non-number".to_string()))
        .collect::<Result<VecDeque<f64>, String>>()?;
    let levels_at_entry = match opt("levels_at_entry") {
        Some(Value::Array(a)) if a.len() == 2 => match (num(&a[0]), num(&a[1])) {
            (Some(x), Some(y)) => Some((x, y)),
            _ => return Err("levels_at_entry is not a pair of numbers".into()),
        },
        Some(_) => return Err("levels_at_entry is not a pair".into()),
        None => None,
    };
    let mut flags = IndexMap::new();
    if let Some(Value::Object(m)) = opt("flags") {
        for (k, x) in m {
            flags.insert(k.clone(), x.as_bool().unwrap_or(false));
        }
    }
    Ok(Position {
        trade_id: rs(v, "trade_id")?,
        build: build_from_json(get(v, "build")?)?,
        family: rs(v, "family")?,
        holding: rs(v, "holding")?,
        opened_at: rdt(v, "opened_at")?,
        spot_at_entry: rf(v, "spot_at_entry")?,
        direction: ri(v, "direction")?,
        sl_gd: rf(v, "sl_gd")?,
        original_sl_gd: rf(v, "original_sl_gd")?,
        target_gd: rf(v, "target_gd")?,
        time_exit: rdt(v, "time_exit")?,
        safe_exit,
        buyer_rules,
        units_open,
        costs_paid: rf(v, "costs_paid")?,
        premium_paid: rf(v, "premium_paid")?,
        underlying_sl: rof(v, "underlying_sl")?,
        realized_gross: rf(v, "realized_gross")?,
        status: rs(v, "status")?,
        wall_gd: rf(v, "wall_gd")?,
        safe_exit_armed: rb(v, "safe_exit_armed")?,
        first_target_hit: rb(v, "first_target_hit")?,
        event_reduced: rb(v, "event_reduced")?,
        decay_accrued: rf(v, "decay_accrued")?,
        last_mark,
        spot_marks,
        levels_at_entry,
        vix_at_entry: rf(v, "vix_at_entry")?,
        max_profit_at_entry: rf(v, "max_profit_at_entry")?,
        flags,
        exited_at: rodt(v, "exited_at")?,
        exit_reason: opt("exit_reason").and_then(Value::as_str).map(String::from),
        final_gd: rof(v, "final_gd")?,
    })
}

impl MergeDesk for MergeView<'_> {
    fn has_sim(&self) -> bool {
        true
    }
    fn sim_json(&self) -> Option<Value> {
        let g = self.0.inner.lock();
        let positions: Map<String, Value> =
            g.sim.positions.iter().map(|(id, p)| (id.clone(), position_to_json(p))).collect();
        Some(json!({"positions": positions, "actions": g.sim.actions}))
    }
    fn sim_store(&self) -> Option<&TelemetryStore> {
        Some(&self.0.store)
    }
    fn session_path(&self) -> Option<PathBuf> {
        self.0.session_path.lock().clone()
    }
    fn db_path(&self) -> String {
        self.0.db_path.clone()
    }
    fn position_counts(&self) -> (usize, usize) {
        let g = self.0.inner.lock();
        (g.sim.positions.len(), g.sim.open_positions().len())
    }
    fn position_opened_at(&self, id: &str) -> Option<Dt> {
        self.0.inner.lock().sim.positions.get(id).map(|p| p.opened_at)
    }
    fn add_position(&mut self, id: &str, position: Value) -> Result<(), String> {
        let pos = position_from_json(&position).map_err(|e| format!("position {id}: {e}"))?;
        self.0.inner.lock().sim.positions.insert(id.to_string(), pos);
        Ok(())
    }
    fn finish_import(&mut self, mut new_actions: Vec<Value>) {
        {
            let mut g = self.0.inner.lock();
            g.sim.actions.append(&mut new_actions);
            feeds::desk_merge::sort_actions(&mut g.sim.actions);
        }
        self.0.mark_dirty();
    }
}
