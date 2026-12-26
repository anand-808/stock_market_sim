//! What the desk's data routes give out. Reads only; an answer says `"ready": false` with a reason when the recorder
//! it needs has not run on this machine.

use std::collections::BTreeMap;
use std::path::Path;

use chrono::Duration;
use dcore::clock::{date_iso, is_operating_day, next_operating_day, parse_date, session_bounds, Dt};
use dcore::config::Settings;
use dcore::pyjson::fnum;
use dcore::Holidays;
use rusqlite::types::ValueRef;
use rusqlite::{params_from_iter, Connection};
use serde_json::{json, Map, Value};

use crate::predlog::{self, Filter};
use crate::{calendar, cues, db, flow, rnd, text, Res};

pub fn not_ready(why: &str) -> Value {
    json!({"ready": false, "why": why})
}

pub(crate) fn table(c: &Connection, sql: &str, args: &[String]) -> Res<Vec<Map<String, Value>>> {
    let mut st = c.prepare(sql).map_err(text)?;
    let names: Vec<String> = st.column_names().iter().map(|s| s.to_string()).collect();
    let rows = st
        .query_map(params_from_iter(args), |r| {
            let mut m = Map::new();
            for (i, n) in names.iter().enumerate() {
                let v = match r.get_ref(i)? {
                    ValueRef::Integer(x) => json!(x),
                    ValueRef::Real(x) => fnum(x),
                    ValueRef::Text(t) => json!(String::from_utf8_lossy(t)),
                    _ => Value::Null,
                };
                m.insert(n.clone(), v);
            }
            Ok(m)
        })
        .map_err(text)?;
    rows.collect::<rusqlite::Result<_>>().map_err(text)
}

fn recorder(dir: &Path) -> Res<Connection> {
    db::open_read_only(&db::path(dir)).ok_or_else(|| "no recorder has run on this machine yet".to_string())
}

/// Whether a recorder has saved anything here.
pub fn present(dir: &Path) -> bool {
    db::path(dir).is_file()
}

pub fn predictions_present(dir: &Path) -> bool {
    predlog::path(dir).is_file()
}

/// Each job's last run, what it used, and the space its files take.
pub fn status(dir: &Path) -> Res<Value> {
    let c = recorder(dir)?;
    let jobs = table(&c, "SELECT * FROM job_runs WHERE id IN (SELECT MAX(id) FROM job_runs GROUP BY job) ORDER BY job", &[])?;
    let good: BTreeMap<String, Value> = table(&c, "SELECT job, MAX(ended_at) AS at FROM job_runs WHERE status IN ('ok', 'partly') GROUP BY job", &[])?
        .into_iter()
        .map(|m| (m["job"].as_str().unwrap_or("").to_string(), m["at"].clone()))
        .collect();
    let jobs: Vec<Value> = jobs
        .into_iter()
        .map(|mut m| {
            let last = m["job"].as_str().and_then(|j| good.get(j)).cloned().unwrap_or(Value::Null);
            m.insert("last_good".into(), last);
            m.remove("id");
            Value::Object(m)
        })
        .collect();
    let size = |p: &Path| std::fs::metadata(p).map(|m| m.len()).unwrap_or(0);
    let files: u64 = std::fs::read_dir(dir.join("quotes")).map(|l| l.flatten().map(|e| size(&e.path())).sum()).unwrap_or(0);
    let mb = |b: u64| fnum(rnd(b as f64 / 1e6, 1));
    Ok(json!({"ready": true, "jobs": jobs, "quotes_mb": mb(files), "recorder_mb": mb(size(&db::path(dir))),
              "predictions_mb": mb(size(&predlog::path(dir))), "free_mb": db_free(dir)}))
}

fn db_free(dir: &Path) -> Value {
    crate::quotes::free_mb(dir).map(|x| json!(x)).unwrap_or(Value::Null)
}

/// What each stock's near-the-money options cost to trade: the median of its last `days` recorded days, tightest
/// first. One stock's own days with `symbol`.
pub fn quote_costs(dir: &Path, symbol: Option<&str>, days: usize) -> Res<Value> {
    let c = recorder(dir)?;
    let all: Vec<String> = table(&c, "SELECT DISTINCT day FROM quote_days ORDER BY day DESC LIMIT ?1 + 0", &[days.max(1).to_string()])?
        .iter()
        .filter_map(|m| m["day"].as_str().map(str::to_string))
        .collect();
    let Some(first) = all.last() else { return Ok(not_ready("no full day of stock option quotes is recorded yet")) };
    if let Some(s) = symbol {
        let rows = table(&c, "SELECT * FROM quote_days WHERE symbol = ? AND day >= ? ORDER BY day DESC, expiry", &[s.to_uppercase(), first.clone()])?;
        return Ok(json!({"ready": true, "symbol": s.to_uppercase(), "days": rows}));
    }
    // the nearest expiry of each day
    let rows = table(
        &c,
        "SELECT * FROM quote_days q WHERE day >= ? AND expiry = (SELECT MIN(expiry) FROM quote_days WHERE day = q.day AND symbol = q.symbol)",
        &[first.clone()],
    )?;
    let mut by: BTreeMap<String, Vec<Map<String, Value>>> = BTreeMap::new();
    for m in rows {
        by.entry(m["symbol"].as_str().unwrap_or("").to_string()).or_default().push(m);
    }
    let mut out: Vec<(f64, Value)> = by
        .into_iter()
        .map(|(s, rows)| {
            let mut m = Map::new();
            m.insert("symbol".into(), json!(s));
            m.insert("days".into(), json!(rows.len()));
            let mut key = f64::NAN;
            for k in ["quoted_pct", "atm_spread_pct", "atm_spread_rs", "otm_spread_pct", "p90_spread_pct", "open_spread_pct", "cost_per_lot", "bid_lots", "ask_lots", "volume", "oi", "lot"] {
                let mut v: Vec<f64> = rows.iter().filter_map(|r| r[k].as_f64()).collect();
                let x = crate::median(&mut v);
                if k == "atm_spread_pct" {
                    key = x;
                }
                m.insert(k.into(), fnum(rnd(x, 3)));
            }
            (key, Value::Object(m))
        })
        .collect();
    out.sort_by(|a, b| a.0.is_nan().cmp(&b.0.is_nan()).then(a.0.total_cmp(&b.0)));
    Ok(json!({"ready": true, "from": first, "to": all[0], "days": all.len(), "stocks": out.into_iter().map(|x| x.1).collect::<Vec<_>>()}))
}

/// Option flow: every underlying's last day with its IV rank, and who holds what; or one underlying's days.
pub fn flows(dir: &Path, symbol: Option<&str>, days: usize) -> Res<Value> {
    let c = recorder(dir)?;
    let iv_history = |s: &str, day: &str| -> Res<Vec<f64>> {
        let mut st = c.prepare_cached("SELECT atm_iv FROM flow_days WHERE symbol = ? AND day <= ? AND atm_iv IS NOT NULL ORDER BY day DESC LIMIT 252").map_err(text)?;
        let mut v: Vec<f64> = st.query_map([s, day], |r| r.get(0)).map_err(text)?.collect::<rusqlite::Result<_>>().map_err(text)?;
        v.reverse();
        Ok(v)
    };
    let finish = |m: &mut Map<String, Value>| -> Res<()> {
        let (s, d) = (m["symbol"].as_str().unwrap_or("").to_string(), m["day"].as_str().unwrap_or("").to_string());
        let r = if m["atm_iv"].is_null() { None } else { flow::iv_rank(&iv_history(&s, &d)?) };
        m.insert("iv_rank".into(), r.map(|x| fnum(x.0)).unwrap_or(Value::Null));
        m.insert("iv_percentile".into(), r.map(|x| fnum(x.1)).unwrap_or(Value::Null));
        m.insert("iv_days".into(), r.map(|x| json!(x.2)).unwrap_or(Value::Null));
        Ok(())
    };
    if let Some(s) = symbol {
        let mut rows = table(&c, "SELECT * FROM flow_days WHERE symbol = ? ORDER BY day DESC LIMIT ? + 0", &[s.to_uppercase(), days.max(1).to_string()])?;
        for m in &mut rows {
            finish(m)?;
        }
        return Ok(if rows.is_empty() { not_ready("no option flow is recorded for it") } else { json!({"ready": true, "symbol": s.to_uppercase(), "days": rows}) });
    }
    let last = table(&c, "SELECT MAX(day) AS day FROM flow_days", &[])?;
    let Some(day) = last.first().and_then(|m| m["day"].as_str()).map(str::to_string) else { return Ok(not_ready("no option flow is recorded yet")) };
    let mut rows = table(&c, "SELECT * FROM flow_days WHERE day = ? ORDER BY symbol", &[day.clone()])?;
    rows.retain(|m| !crate::models::is_search_only(m["symbol"].as_str().unwrap_or("")));
    for m in &mut rows {
        finish(m)?;
    }
    Ok(json!({"ready": true, "day": day, "underlyings": rows, "participants": participants(&c, 1)?.into_iter().next()}))
}

/// The last `days` days of NSE's participant positions, with the nets people read: index futures long less short, the
/// share of the index futures held long, and the same for options.
fn participants(c: &Connection, days: usize) -> Res<Vec<Value>> {
    let list = table(c, "SELECT DISTINCT day FROM participant_oi ORDER BY day DESC LIMIT ? + 0", &[days.to_string()])?;
    let mut out = vec![];
    for d in list {
        let day = d["day"].as_str().unwrap_or("").to_string();
        let mut who = Map::new();
        for mut m in table(c, "SELECT * FROM participant_oi WHERE day = ?", &[day.clone()])? {
            let x = |k: &str| m[k].as_f64().unwrap_or(f64::NAN);
            let (l, s) = (x("fut_index_long"), x("fut_index_short"));
            let extra = [
                ("fut_index_net", l - s),
                ("fut_index_long_pct", rnd(l / (l + s) * 100.0, 1)),
                ("fut_stock_net", x("fut_stock_long") - x("fut_stock_short")),
                ("call_index_net", x("call_index_long") - x("call_index_short")),
                ("put_index_net", x("put_index_long") - x("put_index_short")),
            ];
            for (k, v) in extra {
                m.insert(k.into(), fnum(v));
            }
            let name = m.remove("who").and_then(|w| w.as_str().map(str::to_lowercase)).unwrap_or_default();
            m.remove("day");
            who.insert(name, Value::Object(m));
        }
        out.push(json!({"day": day, "who": who}));
    }
    Ok(out)
}

pub fn participant_days(dir: &Path, days: usize) -> Res<Value> {
    let got = participants(&recorder(dir)?, days.max(1))?;
    Ok(if got.is_empty() { not_ready("no participant positions are recorded yet") } else { json!({"ready": true, "days": got}) })
}

/// The newest reading of every cue of the last day that has any, and GIFT Nifty's move since the last close.
pub fn overnight(dir: &Path, cfg: &Settings, now: &Dt) -> Res<Value> {
    let c = recorder(dir)?;
    let today = date_iso(now.date_naive());
    // what was read after a close belongs to the next morning
    let rows = table(&c, "SELECT * FROM cues WHERE day = (SELECT MAX(day) FROM cues WHERE day <= ? AND substr(at, 12, 5) < '15:00') AND substr(at, 12, 5) < '15:00' ORDER BY at", &[today.clone()])?;
    let mut last: BTreeMap<String, Map<String, Value>> = BTreeMap::new();
    for m in rows {
        last.insert(m["name"].as_str().unwrap_or("").to_string(), m);
    }
    let Some(day) = last.values().next().and_then(|m| m["day"].as_str()).map(str::to_string) else {
        return Ok(not_ready("no overnight cue is recorded yet"));
    };
    let gift = last.get(cues::GIFT).and_then(|m| m["value"].as_f64()).and_then(|v| cues::gift_overnight(&c, &day, v, cfg));
    let order: Vec<&str> = std::iter::once(cues::GIFT).chain(cues::WORLD.iter().map(|x| x.name)).collect();
    let list: Vec<Value> = order
        .iter()
        .filter_map(|n| last.remove(*n))
        .map(|mut m| {
            m.insert("label".into(), json!(cues::label(m["name"].as_str().unwrap_or(""))));
            m.remove("day");
            Value::Object(m)
        })
        .collect();
    Ok(json!({"ready": true, "day": day, "is_today": day == today, "cues": list,
              "gift_since_close": gift.map(|(pct, from, at)| json!({"pct": pct, "from": from, "from_at": at}))}))
}

/// The F&O ban list and the results dates ahead. `banned` and `results_soon` are what the stock options picker takes.
pub fn dates(dir: &Path, cfg: &Settings, holidays: &Holidays, now: &Dt, ahead: i64) -> Res<Value> {
    let c = recorder(dir)?;
    let today = now.date_naive();
    // the session being traded, or after its close the next one
    let session = if is_operating_day(today, holidays) && *now <= session_bounds(today, cfg).1 { today } else { next_operating_day(today, holidays) };
    let ban = |d| match calendar::banned(&c, d) {
        Some(v) => json!({"day": date_iso(d), "known": true, "stocks": v}),
        None => json!({"day": date_iso(d), "known": false, "stocks": []}),
    };
    let up = calendar::upcoming(&c, today, today + Duration::days(ahead.clamp(0, 90)));
    let newest = table(&c, "SELECT day, fetched_at FROM ban_days ORDER BY day DESC LIMIT 1", &[])?;
    let checked = table(&c, "SELECT source, MAX(last_seen) AS last_seen, COUNT(*) AS dates FROM results_dates GROUP BY source", &[])?;
    let soon: Vec<&String> = up.iter().filter(|x| x.1 <= session + Duration::days(7)).map(|x| &x.0).collect();
    Ok(json!({
        "ready": !newest.is_empty() || !checked.is_empty(),
        "session": date_iso(session),
        "ban": ban(session),
        "banned": calendar::banned(&c, session).unwrap_or_default(),
        "latest_ban_file": newest.first(),
        "results": up.iter().map(|(s, d, src)| json!({"symbol": s, "day": date_iso(*d), "days_away": (*d - today).num_days(), "sources": src})).collect::<Vec<_>>(),
        "results_soon": soon,
        "results_sources": checked,
    }))
}

// ---- the prediction log --------------------------------------------------------------------------------------------------

fn logdb(dir: &Path) -> Res<Connection> {
    db::open_read_only(&predlog::path(dir)).ok_or_else(|| "the prediction log has not run on this machine yet".to_string())
}

pub fn prediction_summary(dir: &Path, f: &Filter) -> Res<Value> {
    let c = logdb(dir)?;
    Ok(json!({"ready": true, "recent_days": predlog::RECENT_DAYS, "models": predlog::summary(&c, f)?}))
}

pub fn prediction_rows(dir: &Path, f: &Filter, before: Option<i64>, limit: usize) -> Res<Value> {
    let c = logdb(dir)?;
    let limit = limit.clamp(1, 2000);
    let rows = predlog::rows(&c, f, before, limit)?;
    let next = if rows.len() == limit { rows.last().map(|r| r["id"].clone()) } else { None };
    Ok(json!({"ready": true, "rows": rows, "next_before": next}))
}

/// A `YYYY-MM-DD` from a query, or nothing.
pub fn day_arg(t: Option<&str>) -> Option<String> {
    t.map(str::trim).filter(|t| t.len() == 10).and_then(parse_date).map(date_iso)
}
