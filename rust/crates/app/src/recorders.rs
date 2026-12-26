//! What the recorders and the prediction log hold, as data routes (`crate recorder` writes them; see its docs).
//! Reads files only: nothing here reaches a trade.
//!
//! The jobs may run on either server. A desk answers from its own machine's files; the main desk also asks an engine
//! on the other server, and joins the two (predictions) or takes whichever has the data (the recorders).

use recorder::predlog::Filter;
use recorder::{models, views};
use serde_json::{json, Value};
use server::pystd::Query;
use server::DeskError;

use crate::state::DeskState;

fn first<'a>(q: &'a Query, k: &str) -> Option<&'a str> {
    q.get(k).and_then(|v| v.first()).map(|s| s.trim()).filter(|s| !s.is_empty())
}

/// A word of the query: letters, digits and a few signs, or a plain refusal.
fn word(q: &Query, k: &str) -> Result<Option<String>, DeskError> {
    match first(q, k) {
        None => Ok(None),
        Some(s) if s.len() <= 40 && s.chars().all(|c| c.is_ascii_alphanumeric() || "&-_.".contains(c)) => Ok(Some(s.to_string())),
        Some(_) => Err(DeskError::bad(format!("{k} may hold letters, digits, &, -, _ and . only"))),
    }
}

fn number(q: &Query, k: &str, default: i64, most: i64) -> Result<i64, DeskError> {
    match first(q, k) {
        None => Ok(default),
        Some(s) => s.parse::<i64>().map(|n| n.clamp(1, most)).map_err(|_| DeskError::bad(format!("{k} must be a whole number"))),
    }
}

fn day(q: &Query, k: &str) -> Result<Option<String>, DeskError> {
    match first(q, k) {
        None => Ok(None),
        Some(s) => views::day_arg(Some(s)).map(Some).ok_or_else(|| DeskError::bad(format!("{k} must be a date like 2026-12-29"))),
    }
}

fn ready(v: &Value) -> bool {
    v["ready"] == true
}

fn answer(r: Result<Value, String>) -> Value {
    r.unwrap_or_else(|e| views::not_ready(&e))
}

impl DeskState {
    /// The same route on the other server: one engine of each other machine answers for its machine's files.
    fn elsewhere(&self, what: &str, query: &Query) -> Vec<Value> {
        self.ask_elsewhere(&if what.is_empty() { "/data/recorder".to_string() } else { format!("/data/recorder/{what}") }, query)
    }

    fn ask_elsewhere(&self, path: &str, query: &Query) -> Vec<Value> {
        let Some(hosted) = self.hosted.lock().clone() else { return vec![] };
        let args: Vec<String> = query
            .0
            .iter()
            .flat_map(|(k, all)| all.iter().map(move |v| format!("{}={}", feeds::http::quote_plus(k), feeds::http::quote_plus(v))))
            .collect();
        let target = if args.is_empty() { path.to_string() } else { format!("{path}?{}", args.join("&")) };
        let mut asked: Vec<&str> = vec![];
        let mut out = vec![];
        for h in &hosted.entries {
            let host = h.host.trim();
            if host == "localhost" || host == "::1" || host == "[::1]" || host.starts_with("127.") || asked.contains(&host) {
                continue; // this machine's own files
            }
            match server::hosted::fetch(host, h.port, "GET", &target, &[], b"", &hosted.internal_key) {
                Ok(up) => {
                    asked.push(host);
                    if up.status == 200 {
                        out.extend(serde_json::from_slice::<Value>(&up.body).ok());
                    }
                }
                // that engine is down: another one on the same machine can answer
                Err(e) => log::debug!("recorders: {} did not answer: {e}", h.label),
            }
        }
        out
    }

    /// GET /data/recorder/...
    pub fn recorder_impl(&self, what: &str, query: &Query) -> Result<Value, DeskError> {
        let dir = recorder::db::folder(&self.db_path);
        let now = self.now();
        let symbol = word(query, "symbol")?;
        let local = match what {
            "" => views::status(&dir),
            "costs" => views::quote_costs(&dir, symbol.as_deref(), number(query, "days", 5, 250)? as usize),
            "flow" => views::flows(&dir, symbol.as_deref(), number(query, "days", 30, 400)? as usize),
            "participants" => views::participant_days(&dir, number(query, "days", 20, 400)? as usize),
            "cues" => views::overnight(&dir, &self.cfg, &now),
            "calendar" => {
                let ahead = number(query, "days", 14, 90)?;
                let holidays = self.fresh_store().ok().and_then(|s| s.holidays().ok()).unwrap_or_default();
                views::dates(&dir, &self.cfg, &holidays, &now, ahead)
            }
            "picker" => recorder::stocks::view(&dir),
            "breakout_plan" => recorder::plan::view(&dir, number(query, "days", 30, 400)? as usize),
            "movers" => recorder::movers::view(&dir, number(query, "days", 60, 400)? as usize),
            "stock_algo" => recorder::stock_algo::view(&dir, &now),
            "predictions" | "prediction_rows" => return self.predictions(what, query),
            _ => return Err(DeskError::bad("no such recorder data")),
        };
        let local = answer(local);
        if what.is_empty() {
            return Ok(json!({"here": local, "elsewhere": self.elsewhere(what, query).into_iter().map(|v| v["here"].clone()).collect::<Vec<_>>()}));
        }
        if ready(&local) {
            return Ok(local);
        }
        Ok(self.elsewhere(what, query).into_iter().find(ready).unwrap_or(local))
    }

    /// GET /data/models/... : what every model is, how good it was and is, and what it says. Both servers' checks joined.
    pub fn model_cards_impl(&self, what: &str, query: &Query) -> Result<Value, DeskError> {
        let dir = recorder::db::folder(&self.db_path);
        let key = word(query, "key")?;
        let here = || {
            let mut v = models::local(&dir);
            if let Some(k) = &key {
                v["past"] = Value::Array(models::past_checks(&dir, k));
            }
            v
        };
        if what == "here" {
            return Ok(here());
        }
        if !matches!(what, "list" | "one" | "says") {
            return Err(DeskError::bad("no such model data"));
        }
        let mut parts = vec![here()];
        parts.extend(self.ask_elsewhere("/data/models/here", query));
        match what {
            "list" => Ok(models::list(&parts)),
            "says" => Ok(models::says(&parts)),
            _ => {
                let key = key.ok_or_else(|| DeskError::bad("key is needed: a model's key from /data/models/list"))?;
                let past = parts.iter().flat_map(|p| p["past"].as_array().cloned().unwrap_or_default()).collect();
                models::one(&key, &parts, past).ok_or_else(|| DeskError::bad("no such model"))
            }
        }
    }

    fn predictions(&self, what: &str, query: &Query) -> Result<Value, DeskError> {
        let dir = recorder::db::folder(&self.db_path);
        let f = Filter {
            model: word(query, "model")?,
            instrument: word(query, "instrument")?.map(|s| s.to_uppercase()),
            target: word(query, "target")?,
            source: word(query, "source")?,
            status: word(query, "status")?,
            from: day(query, "from")?,
            to: day(query, "to")?,
        };
        let (key, local, limit) = if what == "predictions" {
            ("models", views::prediction_summary(&dir, &f), usize::MAX)
        } else {
            let limit = number(query, "limit", 200, 2000)? as usize;
            let before = match first(query, "before") {
                Some(_) => Some(number(query, "before", 1, i64::MAX)?),
                None => None,
            };
            ("rows", views::prediction_rows(&dir, &f, before, limit), limit)
        };
        let mut all = answer(local);
        let others: Vec<Value> = self.elsewhere(what, query).into_iter().filter(ready).collect();
        if others.is_empty() {
            return Ok(all);
        }
        // each index's predictions are kept where its desk runs
        let mut rows: Vec<Value> = std::iter::once(&all).filter(|v| ready(v)).chain(&others).flat_map(|v| v[key].as_array().cloned().unwrap_or_default()).collect();
        let s = |v: &Value, k: &str| v[k].as_str().unwrap_or("").to_string();
        if key == "models" {
            rows.sort_by_key(|v| (s(v, "model"), s(v, "instrument"), s(v, "target"), s(v, "source"), s(v, "first_day")));
        } else {
            rows.sort_by_key(|v| std::cmp::Reverse((s(v, "day"), s(v, "made_at"))));
            rows.truncate(limit);
        }
        if !ready(&all) {
            all = others[0].clone();
        }
        all[key] = Value::Array(rows);
        if key == "rows" {
            // ids are each machine's own, so a joined list goes back by day (`to`), not by id
            all["next_before"] = Value::Null;
        }
        Ok(all)
    }
}
