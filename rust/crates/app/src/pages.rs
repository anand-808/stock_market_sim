//! The remaining request handlers: notifications, the opening model, health, trade history, the footprint,
//! POST /data/view, stored history, the algo and charts pages, and History's real-day fetches.

use std::sync::atomic::Ordering;
use std::sync::Arc;

use chrono::{Datelike, Duration, NaiveDate};
use dcore::clock::{capture_grid, date_iso, day_bounds, dt_iso, is_operating_day, localize, previous_trading_days, session_bounds};
use dcore::{Dt, Holidays, Settings};
use feeds::feeds::{SyntheticFeed, SyntheticOptions};
use misc::footprint::{demo_book, DEMO_CODE};
use misc::notify::CATEGORIES;
use opening::opening_auto as oa;
use opening::util::PyErr;
use rank::desk::{desk_view, news_view, parse_template_overrides, settings_with, DeskOptions, PickContext, Templates};
use serde_json::{json, Map, Value};
use server::pystd::Query;
use server::DeskError;
use store::history_days as hist;
use store::news::news_between;
use store::telemetry::{TelemetryStore, CAPTURE_KINDS};

use crate::background::AlgoAdapter;
use crate::feed::OpeningFeed;
use crate::live::add_chain_extras;
use crate::helpers::{bad, db_err, float_of, int_of, risk_limits_with};
use crate::state::DeskState;

pub fn py_err(e: PyErr) -> DeskError {
    match e.kind.as_str() {
        "ValueError" | "BrokerConfigError" => DeskError::BadRequest(e.msg),
        "TokenExpiredError" => DeskError::TokenExpired(e.msg),
        _ => DeskError::Internal { kind: e.kind, message: e.msg },
    }
}

fn str_err(e: String) -> DeskError {
    DeskError::bad(e)
}

impl DeskState {
    // ---- notifications ---------------------------------------------------------------------

    pub fn notify_status_impl(&self) -> Value {
        let mut v = match self.notifier.lock().clone() {
            None => {
                let labels: Map<String, Value> = CATEGORIES.iter().map(|(k, v)| (k.to_string(), json!(v))).collect();
                json!({"configured": false, "labels": labels,
                       "setup": "python -m optionselling.cli telegram-setup, then restart the desk",
                       "setup_steps": "Make a bot with @BotFather in Telegram, send it any message, then paste its token here"})
            }
            Some(n) => n.status(),
        };
        if let Some(m) = v.as_object_mut() {
            let file = self.notify_settings_file.lock().clone();
            m.insert("saved_in_file".into(), json!(file.is_some()));
            if m.get("configured") == Some(&json!(true)) {
                m.insert("paper".into(), json!(if self.paper_each() { "each" } else { "digest" }));
            }
        }
        v
    }

    /// A Telegram client for a setup from Settings (the fake in tests).
    fn telegram_client(&self, token: &str) -> Result<misc::notify::TelegramClient, DeskError> {
        let base = self.notify_base_url.lock().clone();
        let made = match self.notify_transport.lock().clone() {
            Some(t) => misc::notify::TelegramClient::with_transport(token, &base, 10.0, t),
            None => misc::notify::TelegramClient::new(token, &base, 10.0),
        };
        made.map_err(|e| DeskError::bad(format!("the token did not work: {e}")))
    }

    /// Set Telegram up from Settings: check the token with Telegram, find the chat (the newest message sent to
    /// the bot) unless one is given, save both in the owner-only settings file, send a confirmation and use it.
    fn notify_setup(&self, body: &Value) -> Result<Value, DeskError> {
        let token = body.get("token").and_then(Value::as_str).unwrap_or("").trim().to_string();
        if token.is_empty() || token.len() > 200 || token.chars().any(char::is_whitespace) {
            return Err(DeskError::bad("paste the bot token from @BotFather (it looks like 123456:ABC...)"));
        }
        let chat_given = body.get("chat_id").map(misc::util::py_str).unwrap_or_default().trim().to_string();
        let chat_given = if chat_given == "None" { String::new() } else { chat_given };
        if chat_given.len() > 40 || chat_given.chars().any(|c| !(c.is_ascii_alphanumeric() || c == '-' || c == '_' || c == '@')) {
            return Err(DeskError::bad("the chat id is a number like 123456789 (or -100... for a group)"));
        }
        let wait = body.get("wait").and_then(Value::as_f64).unwrap_or(20.0).clamp(0.0, 45.0);
        let client = self.telegram_client(&token)?;
        let me = client.get_me().map_err(|e| DeskError::bad(format!("the token did not work: {e}")))?;
        let bot = me.get("username").and_then(Value::as_str).unwrap_or("your bot").to_string();
        let (chat, chat_name) = if !chat_given.is_empty() {
            (chat_given, String::new())
        } else {
            match misc::notify::find_chat(&client, wait, &dcore::clock::monotonic) {
                Ok(Some(found)) => (found.id, found.name),
                Ok(None) => {
                    return Err(DeskError::bad(format!(
                        "no message reached @{bot} yet: open Telegram, send @{bot} any message, then press Connect again"
                    )))
                }
                Err(e) => return Err(DeskError::bad(format!("could not read @{bot}'s messages: {e}"))),
            }
        };
        let current: Vec<String> = match self.notifier.lock().clone() {
            Some(n) => n.categories().into_iter().collect(),
            None => misc::notify::default_on().into_iter().collect(),
        };
        let file = self.notify_settings_file.lock().clone().or_else(|| self.notify_default_file.lock().clone());
        let path = misc::notify::save_telegram(&token, &chat, file.as_deref(), None, Some(&current))
            .map_err(|e| DeskError::bad(e.to_string()))?;
        let opts = misc::notify::NotifierOptions { prefix: "Option Desk".into(), ..Default::default() };
        let n = misc::notify::Notifier::new(client, &chat, Some(&current), opts).map_err(|e| DeskError::bad(e.to_string()))?;
        let n = Arc::new(n);
        n.send_now("✅ <b>Telegram alerts are on</b>\nYou'll get the kinds of alerts you pick in the desk's Settings here.")
            .map_err(|e| DeskError::bad(format!("saved, but the confirmation message failed: {e}")))?;
        self.set_notifier(Some(n), Some(path));
        let mut v = self.notify_status_impl();
        if let Some(m) = v.as_object_mut() {
            m.insert("bot".into(), json!(bot));
            if !chat_name.is_empty() {
                m.insert("chat_name".into(), json!(chat_name));
            }
        }
        Ok(v)
    }

    pub fn notify_action_impl(&self, body: &Value) -> Result<Value, DeskError> {
        match body.get("action").and_then(Value::as_str) {
            Some("setup") => return self.notify_setup(body),
            Some("remove") => {
                // stop sending and forget the bot: the settings file the desk uses is deleted
                let file = self.notify_settings_file.lock().take();
                self.set_notifier(None, None);
                if let Some(f) = file {
                    if f.exists() {
                        std::fs::remove_file(&f).map_err(|e| DeskError::bad(format!("Telegram is off, but its settings file was not deleted: {e}")))?;
                    }
                }
                return Ok(self.notify_status_impl());
            }
            _ => {}
        }
        let Some(n) = self.notifier.lock().clone() else {
            return Err(DeskError::bad("Telegram is not set up: trade python -m optionselling.cli telegram-setup, then restart the desk"));
        };
        match body.get("action").and_then(Value::as_str) {
            Some("test") => n.send_now("✅ <b>Test message: alerts are working</b>").map_err(|e| DeskError::bad(e.to_string()))?,
            Some("categories") => {
                let Some(Value::Object(chosen)) = body.get("categories") else {
                    return Err(DeskError::bad("categories must be an object of name: true/false"));
                };
                let pairs: Vec<(String, bool)> = chosen.iter().map(|(k, v)| (k.clone(), dcore::pyjson::truthy(v))).collect();
                n.set_categories(&pairs).map_err(DeskError::bad)?;
                if let Some(file) = self.notify_settings_file.lock().clone() {
                    let cats: Vec<String> = n.categories().into_iter().collect();
                    misc::notify::save_categories(&cats, Some(&file), None).map_err(|e| DeskError::bad(e.to_string()))?;
                }
            }
            Some("paper") => {
                let mode = body.get("mode").and_then(Value::as_str).unwrap_or("");
                if !misc::notify::PAPER_MODES.contains(&mode) {
                    return Err(DeskError::bad("mode must be digest or each"));
                }
                if let Some(file) = self.notify_settings_file.lock().clone() {
                    misc::notify::save_paper_mode(mode, Some(&file), None).map_err(|e| DeskError::bad(e.to_string()))?;
                }
                self.paper_each.store(mode == "each", std::sync::atomic::Ordering::SeqCst);
            }
            _ => return Err(DeskError::bad("action must be setup, remove, test, categories or paper")),
        }
        Ok(self.notify_status_impl())
    }

    // ---- opening-price model ------------------------------------------------------------------

    pub fn opening_runs_impl(&self) -> Result<Value, DeskError> {
        let (listed, grouped, scores) = {
            let _l = self.lock.lock();
            let conn = self.store.conn();
            (
                opening::opening::runs(&conn).map_err(py_err)?,
                oa::batches(&conn, 20).map_err(py_err)?,
                opening::opening::daily_scores(&conn, 90).map_err(py_err)?,
            )
        };
        let runs: Vec<Value> = listed.into_iter().rev().filter(|r| !r.get("batch_id").map(dcore::pyjson::truthy).unwrap_or(false)).take(30).collect();
        let mut auto = match self.opening_auto.status() {
            Value::Object(m) => m,
            _ => Map::new(),
        };
        // when the last job ran: "at" below is the daily run's own time
        if let Some(t) = auto.get("at").cloned() {
            auto.insert("at_time".into(), t);
        }
        // the page has nothing to fill in, so it says when the next run is and whether trying again still makes sense
        let now = self.now();
        let wall = now.naive_local();
        let holidays = self.store.holidays().map_err(db_err)?;
        let today = dcore::clock::date_iso(wall.date());
        let ran = grouped.iter().any(|b| (b["source"] == "auto" || b["source"] == oa::AGAIN) && b["open_time"].as_str().is_some_and(|t| t.starts_with(&today)));
        let trading = dcore::clock::is_operating_day(wall.date(), &holidays);
        let day = if trading && !ran && wall.time() <= oa::auto_last() { wall.date() } else { dcore::clock::next_operating_day(wall.date(), &holidays) };
        auto.insert("next_run".into(), json!(day.and_time(oa::auto_at()).format("%Y-%m-%dT%H:%M:%S").to_string()));
        // the page's two buttons: until when the first works or why it does not, and from when the second does
        let live = self.inner.lock().live_feed.is_some();
        auto.insert("no_fetch".into(), json!(self.opening_auto.no_fetch(&now, trading, live)));
        auto.insert("fetch_left".into(), json!((wall.date().and_time(self.cfg.market_open) - wall).num_seconds().max(0)));
        auto.insert("score_from".into(), json!(wall.date().and_time(oa::score_at()).format("%Y-%m-%dT%H:%M:%S").to_string()));
        auto.insert("now".into(), json!(wall.format("%Y-%m-%dT%H:%M:%S").to_string()));
        auto.insert("enabled".into(), json!(*self.opening_auto.enabled.lock() && self.is_background()));
        auto.insert("at".into(), json!(oa::auto_at().format("%H:%M").to_string()));
        auto.insert("live".into(), json!(live));
        Ok(json!({"batches": grouped, "scores": scores, "runs": runs, "model_version": opening::opening::model_version(), "auto": auto}))
    }

    /// The day's first trades for a batch: the 09:15 candles, else the live chain (just after the open), else the
    /// logger's snapshot of the open; with where they came from. Reads only.
    fn opening_prints(&self, id: i64, now: &Dt, lfeed: &Option<Arc<dyn oa::LiveFeed>>) -> Result<(oa::Prints, String), DeskError> {
        let open_text = {
            let _l = self.lock.lock();
            self.opening_batch(id)?["open_time"].as_str().unwrap_or("").to_string()
        };
        let open_time = chrono::NaiveDateTime::parse_from_str(&open_text, "%Y-%m-%dT%H:%M:%S")
            .or_else(|_| chrono::NaiveDateTime::parse_from_str(&open_text, "%Y-%m-%dT%H:%M"))
            .map_err(|_| DeskError::bad(format!("Invalid isoformat string: {}", misc::util::py_repr_str(&open_text))))?;
        let where_ = oa::score_timing(open_time, now).map_err(py_err)?;
        let mut prints = oa::Prints::new();
        let mut source = String::new();
        if oa::has_candles(lfeed.as_deref()) {
            let wanted = {
                let _l = self.lock.lock();
                oa::wanted_contracts(&self.store.conn(), id).map_err(py_err)?
            };
            let get = lfeed.as_ref().and_then(|f| f.broker());
            match get.map(|g| oa::prints_from_candles(g, open_time.date(), &wanted, &self.cfg, Some(now.date_naive()))) {
                Some(Ok(p)) => {
                    prints = p;
                    source = oa::CANDLE_SOURCE.to_string();
                }
                Some(Err(err)) => log::info!("opening score: no candles ({err})"),
                None => {}
            }
        }
        let any = |p: &oa::Prints| p.values().any(|m| !m.is_empty());
        if !any(&prints) && where_ == "live" {
            if let Some(f) = &lfeed {
                let frame = oa::fetch_live(&**f, now, oa::AUTO_EXPIRIES).map_err(py_err)?;
                prints = oa::prints_from_frame(&frame);
                source = format!("live chain at {}", localize(frame.ts, &self.cfg).format("%H:%M:%S"));
            }
        }
        let _l = self.lock.lock();
        if !any(&prints) {
            let (p, s) = oa::first_prints_by_expiry(&self.store, open_time.date(), &self.cfg, 3.0).map_err(py_err)?;
            prints = p;
            source = s;
        }
        if !any(&prints) {
            return Err(DeskError::bad("no first trades found: connect the live broker between 9:15 and 9:45 on the open day, or let the logger store a snapshot within 3 minutes of the open"));
        }
        Ok((prints, source))
    }

    /// "Score again": the forecast against the first trades as they read now. Nothing is saved: the error history keeps
    /// the one score of the daily run.
    fn opening_rescore(&self, id: i64, now: &Dt, lfeed: &Option<Arc<dyn oa::LiveFeed>>) -> Result<Value, DeskError> {
        let (prints, source) = self.opening_prints(id, now, lfeed)?;
        let _l = self.lock.lock();
        let mut item = self.opening_batch(id)?;
        for run in item.get_mut("runs").and_then(Value::as_array_mut).into_iter().flatten() {
            let got = run["expiry"].as_str().and_then(dcore::clock::parse_date).and_then(|e| prints.get(&e)).cloned().unwrap_or_default();
            let Some(rows) = run.get_mut("rows").and_then(Value::as_array_mut) else { continue };
            let closes = rows.iter().map(|r| (r["contract"].as_str().unwrap_or("").to_string(), r["prev_close"].as_f64())).collect();
            let used = opening::opening::usable_prints(&got, &closes).map_err(py_err)?;
            for r in rows.iter_mut() {
                r["actual"] = json!(r["contract"].as_str().and_then(|c| used.get(c)));
            }
            let summary = opening_summary(rows);
            run["summary"] = summary;
        }
        item["rescored"] = json!({"at": dcore::clock::dt_iso_seconds(now), "source": source});
        Ok(item)
    }

    fn opening_rows(&self, run_id: i64) -> Result<Vec<Value>, DeskError> {
        let conn = self.store.conn();
        let mut st = conn
            .prepare("SELECT contract, point, p10, p50, p90, prev_close, base_delta, iv, actual FROM opening_predictions WHERE run_id = ?")
            .map_err(db_err)?;
        let names = ["contract", "point", "p10", "p50", "p90", "prev_close", "base_delta", "iv", "actual"];
        let rows = st
            .query_map([run_id], |r| {
                let mut m = Map::new();
                for (i, n) in names.iter().enumerate() {
                    let v: rusqlite::types::Value = r.get(i)?;
                    m.insert((*n).into(), match v {
                        rusqlite::types::Value::Null => Value::Null,
                        rusqlite::types::Value::Integer(x) => json!(x),
                        rusqlite::types::Value::Real(x) => dcore::pyjson::fnum(x),
                        rusqlite::types::Value::Text(s) => json!(s),
                        rusqlite::types::Value::Blob(_) => Value::Null,
                    });
                }
                Ok(m)
            })
            .map_err(db_err)?;
        let mut out: Vec<(f64, String, Map<String, Value>)> = vec![];
        for r in rows {
            let mut d = r.map_err(db_err)?;
            let c = d["contract"].as_str().unwrap_or("").to_string();
            let cut = c.len().saturating_sub(2);
            let strike = misc::util::py_float_str(&c[..cut]).ok_or_else(|| DeskError::bad(format!("could not convert string to float: {}", misc::util::py_repr_str(&c[..cut]))))?;
            let kind = c[cut..].to_string();
            d.insert("strike".into(), json!(strike));
            d.insert("kind".into(), json!(kind));
            out.push((strike, kind, d));
        }
        out.sort_by(|a, b| a.0.total_cmp(&b.0).then(a.1.cmp(&b.1)));
        Ok(out.into_iter().map(|(_, _, d)| Value::Object(d)).collect())
    }

    fn opening_batch(&self, batch_id: i64) -> Result<Value, DeskError> {
        let all = oa::batches(&self.store.conn(), 500).map_err(py_err)?;
        let mut item = all.into_iter().find(|b| b["batch_id"].as_i64() == Some(batch_id)).ok_or_else(|| DeskError::bad(format!("no opening batch {batch_id}")))?;
        if let Some(runs) = item.get_mut("runs").and_then(Value::as_array_mut) {
            for run in runs.iter_mut() {
                let rows = self.opening_rows(run["run_id"].as_i64().unwrap_or(0))?;
                let summary = opening_summary(&rows);
                if let Some(m) = run.as_object_mut() {
                    m.insert("rows".into(), json!(rows));
                    m.insert("summary".into(), summary);
                }
            }
        }
        Ok(item)
    }

    pub fn opening_action_impl(&self, body: &Value) -> Result<Value, DeskError> {
        let action = crate::helpers::str_or(body, "action", "");
        if action == "case" {
            let preds = opening::opening::predict_open(&opening::opening::muhurat_case(), &opening::opening::OpeningParams::default(), 4000).map_err(py_err)?;
            return Ok(json!({"label": "Diwali Muhurat open, 8 Nov 2026 (in-sample)",
                             "predictions": preds.iter().map(|p| p.to_dict()).collect::<Vec<_>>(),
                             "summary": opening::opening::summarize(&preds)}));
        }
        let num = |name: &str| -> Result<Option<f64>, DeskError> {
            match body.get(name) {
                None | Some(Value::Null) => Ok(None),
                Some(Value::String(s)) if s.is_empty() => Ok(None),
                Some(v) => float_of(v).map(Some),
            }
        };
        let now = self.now();
        let feed = self.inner.lock().live_feed.clone();
        let lfeed: Option<Arc<dyn oa::LiveFeed>> = feed.clone().map(|f| Arc::new(OpeningFeed::new(f)) as Arc<dyn oa::LiveFeed>);
        let store = &self.store;
        if action == "inputs" || action == "predict" {
            let open_date = match body.get("open_date").filter(|v| dcore::pyjson::truthy(v)) {
                Some(v) => {
                    let s = misc::util::py_str(v);
                    Some(dcore::clock::parse_date(&s).ok_or_else(|| DeskError::bad(format!("Invalid isoformat string: {}", misc::util::py_repr_str(&s))))?)
                }
                None => None,
            };
            let (mut live, mut fetch_error) = (None, None);
            if let Some(f) = &lfeed {
                match oa::fetch_live(&**f, &now, oa::AUTO_EXPIRIES) {
                    Ok(fr) => live = Some(fr),
                    Err(e) => fetch_error = Some(e.described()),
                }
            }
            let typed = oa::Typed { fut_preopen: num("fut_preopen")?, fut_close: num("fut_close")?, vix_now: num("vix_now")? };
            let _l = self.lock.lock();
            let use_feed = if live.is_some() { lfeed.as_deref() } else { None };
            let (mut inputs, missing) = match oa::gather_inputs(store, use_feed, &now, open_date, &self.cfg, typed.clone(), oa::AUTO_EXPIRIES, live.clone()) {
                Ok(i) => (i, None),
                Err(err) => {
                    if err.kind != "ValueError" || action == "predict" || !err.msg.contains("pre-open") {
                        return Err(py_err(err));
                    }
                    let t2 = oa::Typed { fut_preopen: Some(0.0), ..typed };
                    let mut i = oa::gather_inputs(store, use_feed, &now, open_date, &self.cfg, t2, oa::AUTO_EXPIRIES, live).map_err(py_err)?;
                    i.fut_preopen = f64::NAN;
                    i.sources.insert("fut_preopen".into(), err.msg.clone());
                    (i, Some(err.msg))
                }
            };
            if let Some(fe) = fetch_error {
                inputs.warnings.push(format!("live chain not fetched: {fe}"));
            }
            if action == "inputs" {
                return Ok(json!({"inputs": inputs.describe(), "missing": missing}));
            }
            let result = oa::predict_batch(store, &mut inputs, &now, "manual", &opening::opening::OpeningParams::default(), &self.cfg, oa::AUTO_MC).map_err(py_err)?;
            let mut out = match self.opening_batch(result["batch_id"].as_i64().unwrap_or(0))? {
                Value::Object(m) => m,
                _ => Map::new(),
            };
            out.insert("late".into(), result.get("late").cloned().unwrap_or(Value::Null));
            return Ok(Value::Object(out));
        }
        let batch_id = || -> Result<i64, DeskError> {
            match body.get("batch_id") {
                Some(v) if dcore::pyjson::truthy(v) => int_of(v),
                _ => Ok(0),
            }
        };
        match action.as_str() {
            "fetch" => {
                let id = self.opening_auto.fetch_again(&crate::background::OpeningAdapter(self.arc()), &now).map_err(py_err)?;
                let _l = self.lock.lock();
                self.opening_batch(id)
            }
            "rescore" => self.opening_rescore(batch_id()?, &now, &lfeed),
            "errors" => {
                let since = match body.get("since").filter(|v| dcore::pyjson::truthy(v)) {
                    Some(v) => Some(dcore::clock::parse_date(&misc::util::py_str(v)).ok_or_else(|| DeskError::bad("Invalid isoformat string"))?),
                    None => None,
                };
                let _l = self.lock.lock();
                let (columns, rows) = opening::opening::error_rows(&store.conn(), since).map_err(py_err)?;
                Ok(json!({"columns": columns, "rows": rows}))
            }
            "batch" => {
                let id = batch_id()?;
                let _l = self.lock.lock();
                self.opening_batch(id)
            }
            "score" => {
                let id = batch_id()?;
                let (prints, source) = self.opening_prints(id, &now, &lfeed)?;
                let _l = self.lock.lock();
                oa::score_batch(&store.conn(), id, &prints, &source, Some(now.naive_local())).map_err(py_err)?;
                self.opening_batch(id)
            }
            _ => Err(DeskError::bad("action must be fetch, rescore, inputs, predict, batch, score, errors or case")),
        }
    }

    // ---- desk health and trade history ----------------------------------------------------

    pub fn health_impl(&self) -> Value {
        let db_ok = !self.memory_db();
        let logger = if db_ok {
            let h = store::watchdog::check(std::path::Path::new(&self.db_path), Some(&self.now()), &self.cfg, &Default::default());
            json!({"ok": h.ok, "in_session": h.in_session, "reason": h.reason, "last": h.last_capture.map(|t| dt_iso(&t))})
        } else {
            Value::Null
        };
        let g = self.inner.lock();
        let open_n = g.sim.positions.values().filter(|p| p.status == "open").count();
        json!({
            "live_orders": self.live_orders,
            "telegram": self.notifier.lock().is_some(),
            "background": self.is_background(),
            "broker": g.broker_name,
            "broker_connected": g.live_feed.is_some(),
            "groww_connected": g.groww_trader.is_some(),
            "open_positions": open_n,
            "db": self.db_path,
            "logger": logger,
        })
    }

    pub fn trade_history_impl(&self, limit: i64) -> Result<Value, DeskError> {
        let conn = self.store.conn();
        let mut st = conn
            .prepare("SELECT trade_id, opened_local, strategy, entry_premium, status, closed_local, exit_reason, gd FROM sim_trades ORDER BY opened_ts DESC LIMIT ?")
            .map_err(db_err)?;
        let names = ["trade_id", "opened_local", "strategy", "entry_premium", "status", "closed_local", "exit_reason", "gd"];
        let rows = st
            .query_map([limit.clamp(1, 2000)], |r| {
                let mut m = Map::new();
                for (i, n) in names.iter().enumerate() {
                    let v: rusqlite::types::Value = r.get(i)?;
                    m.insert((*n).into(), sql_json(v));
                }
                Ok(Value::Object(m))
            })
            .map_err(db_err)?;
        let trades: Vec<Value> = rows.collect::<rusqlite::Result<_>>().map_err(db_err)?;
        let closed: Vec<&Value> = trades.iter().filter(|t| t["status"] != json!("open") && !t["gd"].is_null()).collect();
        let net = closed.iter().fold(0.0, |a, t| a + t["gd"].as_f64().unwrap_or(0.0));
        Ok(json!({"trades": trades, "closed": closed.len(), "open": trades.iter().filter(|t| t["status"] == json!("open")).count(),
                  "net": if closed.is_empty() { json!(0) } else { json!(net) },
                  "wins": closed.iter().filter(|t| t["gd"].as_f64().unwrap_or(0.0) > 0.0).count()}))
    }

    pub fn close_impl(&self) {
        self.track_stop.store(true, Ordering::SeqCst);
        if let Some(n) = self.notifier.lock().clone() {
            n.close(3.0);
        }
        {
            let mut t = self.tick.lock();
            t.1 = true;
            self.closed.store(true, Ordering::SeqCst);
            self.tick_cv.notify_all();
        }
        let feed = {
            let mut g = self.inner.lock();
            g.guard_conn = None;
            g.live_feed.take()
        };
        if let Some(f) = feed {
            f.close();
        }
    }

    // ---- footprint -----------------------------------------------------------------------------

    pub fn footprint_view_impl(&self, query: &Query) -> Result<Value, DeskError> {
        let arg = |name: &str| -> Option<String> { query.get(name).and_then(|v| v.first()).filter(|s| !s.is_empty()).cloned() };
        let listed = self.footprint.instruments();
        let code = arg("code").unwrap_or_else(|| listed.first().map(|i| i.code.clone()).unwrap_or_else(|| DEMO_CODE.to_string()));
        let row = match arg("row").as_deref().unwrap_or("auto") {
            "auto" => None,
            s => Some(misc::util::py_float_str(s).ok_or_else(|| DeskError::bad(format!("could not convert string to float: {}", misc::util::py_repr_str(s))))?),
        };
        let int_arg = |name: &str, d: i64| -> Result<i64, DeskError> {
            match arg(name) {
                None => Ok(d),
                Some(s) => misc::util::py_int_str(&s).ok_or_else(|| DeskError::bad(format!("invalid literal for int() with base 10: {}", misc::util::py_repr_str(&s)))),
            }
        };
        let tf = int_arg("tf", 5)?;
        let count = int_arg("count", 12)?;
        let ratio = match arg("ratio") {
            None => 3.0,
            Some(s) => misc::util::py_float_str(&s).ok_or_else(|| DeskError::bad(format!("could not convert string to float: {}", misc::util::py_repr_str(&s))))?,
        };
        let mut view = if code == DEMO_CODE {
            let now = self.now();
            let today = now.date_naive();
            let book = {
                let mut g = self.inner.lock();
                match &g.footprint_demo {
                    Some((d, b)) if *d == today => b.clone(),
                    _ => {
                        let b = Arc::new(demo_book(today, Some(*now.offset()), 7, 118, 24000.0));
                        g.footprint_demo = Some((today, b.clone()));
                        b
                    }
                }
            };
            book.view(DEMO_CODE, tf, row, count, ratio, 3).to_value()
        } else {
            self.footprint.view(&code, tf, row, count, ratio, 3).to_value()
        };
        if let Some(m) = view.as_object_mut() {
            m.insert("instruments".into(), json!(listed.iter().map(|i| i.to_value()).collect::<Vec<_>>()));
            m.insert("live".into(), json!(code != DEMO_CODE));
        }
        Ok(view)
    }

    // ---- POST /data/view -------------------------------------------------------------------------

    pub fn view_impl(&self, body: &Value) -> Result<Value, DeskError> {
        if !body.is_object() {
            return Err(DeskError::bad("request body must be a JSON object"));
        }
        let cfg = settings_with(&self.cfg, body.get("settings")).map_err(bad)?;
        if let Some(rl) = body.get("risk_limits").filter(|v| dcore::pyjson::truthy(v)) {
            let mut g = self.inner.lock();
            if let Some(risk) = g.sim.risk.as_mut() {
                risk.limits = risk_limits_with(&risk.limits, rl)?;
            }
        }
        let templates = parse_template_overrides(body.get("templates")).map_err(bad)?;
        let custom = body.get("custom").filter(|v| dcore::pyjson::truthy(v));
        if let Some(c) = custom {
            if !c.is_object() {
                return Err(DeskError::bad("custom must be an object"));
            }
        }
        let after_days = body.get("after_days").cloned().unwrap_or(json!(1.0));
        let edge_window = body.get("edge_window_days").cloned().unwrap_or(json!(1.0));
        let carry_sessions = body.get("carry_sessions").cloned().unwrap_or(json!(1));
        let evaluate = body.get("evaluate").filter(|v| !v.is_null());
        if evaluate.map(|e| !e.is_object()).unwrap_or(false) {
            return Err(DeskError::bad("evaluate must be an object"));
        }
        let picker = body.get("picker").filter(|v| !v.is_null());
        if picker.map(|e| !e.is_object()).unwrap_or(false) {
            return Err(DeskError::bad("picker must be an object"));
        }
        if let Some(em) = body.get("exit_manager").filter(|v| !v.is_null()) {
            self.set_exit_manager(em, &cfg)?;
        }
        let generator = body.get("generator").filter(|v| !v.is_null());
        if let Some(gspec) = generator {
            self.set_generator(gspec, &cfg)?;
        }
        if let Some(news) = body.get("news").filter(|v| !v.is_null()) {
            let src_mode = body.get("source").filter(|v| dcore::pyjson::truthy(v)).and_then(|s| s.get("mode")).cloned().unwrap_or(json!("synthetic"));
            if src_mode != json!("synthetic") {
                return Err(DeskError::bad("headlines are added on the synthetic market (use add-news for stored history)"));
            }
            self.add_headline(news)?;
        }
        let chain_expiry = match body.get("chain_expiry").filter(|v| dcore::pyjson::truthy(v)) {
            Some(v) => {
                let s = misc::util::py_str(v);
                Some(dcore::clock::parse_date(&s).ok_or_else(|| DeskError::bad(format!("Invalid isoformat string: {}", misc::util::py_repr_str(&s))))?)
            }
            None => None,
        };
        // the expiry the strategies are built on (the page's expiry picker on the Strategies page)
        let strategy_expiry = match body.get("strategy_expiry").filter(|v| dcore::pyjson::truthy(v)) {
            Some(v) => {
                let s = misc::util::py_str(v);
                Some(dcore::clock::parse_date(&s).ok_or_else(|| DeskError::bad(format!("Invalid isoformat string: {}", misc::util::py_repr_str(&s))))?)
            }
            None => None,
        };
        let default_source = json!({"mode": "synthetic"});
        let source = body.get("source").filter(|v| dcore::pyjson::truthy(v)).unwrap_or(&default_source);
        let mode = source.get("mode").cloned().unwrap_or(json!("synthetic"));
        let mut view = self.view_for(&mode, source, body, &cfg, &templates, custom, after_days, edge_window, carry_sessions, evaluate, picker, generator, chain_expiry, strategy_expiry)?;
        if view.is_object() {
            let exp = match view.get("expiries") {
                Some(v) if dcore::pyjson::truthy(v) => v.clone(),
                _ => json!([]),
            };
            let indices = self.index_strip(&view)?;
            let m = view.as_object_mut().expect("object");
            if !m.contains_key("chain_expiries") {
                m.insert("chain_expiries".into(), exp);
            }
            m.insert("indices".into(), indices);
        }
        Ok(view)
    }

    #[allow(clippy::too_many_arguments)]
    fn view_for(
        &self,
        mode: &Value,
        source: &Value,
        body: &Value,
        cfg: &Settings,
        templates: &Templates,
        custom: Option<&Value>,
        after_days: Value,
        edge_window: Value,
        carry_sessions: Value,
        evaluate: Option<&Value>,
        picker: Option<&Value>,
        generator: Option<&Value>,
        chain_expiry: Option<NaiveDate>,
        strategy_expiry: Option<NaiveDate>,
    ) -> Result<Value, DeskError> {
        let action = source.get("action").cloned().unwrap_or(json!("none"));
        match mode.as_str() {
            Some("synthetic") => {
                match action.as_str() {
                    Some("reset") => {
                        let seed = match source.get("seed") {
                            Some(v) => int_of(v)?,
                            None => self.inner.lock().seed,
                        };
                        let empty = json!({});
                        let market = source.get("market").filter(|v| dcore::pyjson::truthy(v)).unwrap_or(&empty);
                        self.reset_market(seed, None, Some(market))?;
                    }
                    Some("adjust") => {
                        let empty = json!({});
                        self.adjust(Some(source.get("market").filter(|v| dcore::pyjson::truthy(v)).unwrap_or(&empty)))?;
                    }
                    Some("step") => self.advance_market(None)?,
                    Some("none") => {}
                    _ => return Err(DeskError::bad("action must be none, step, adjust or reset")),
                }
                if let Some(spec) = body.get("simulator").filter(|v| dcore::pyjson::truthy(v)) {
                    match self.sim_action(spec, cfg, templates, custom) {
                        Ok(()) => {}
                        Err(DeskError::Internal { kind, message }) if kind == "KeyError" || kind == "GuardrailError" => {
                            self.inner.lock().sim_message = format!("Not done: {message}");
                        }
                        Err(e) => return Err(e),
                    }
                }
                let mut view = self.synthetic_view_with(Some(cfg), Some(templates), custom, after_days, edge_window, carry_sessions, evaluate, picker, chain_expiry, strategy_expiry)?;
                let show = generator.and_then(|g| g.get("show")).map(dcore::pyjson::truthy).unwrap_or(false);
                let gv = self.generator_view(cfg, show)?;
                view.as_object_mut().expect("object").insert("generator".into(), gv);
                Ok(view)
            }
            Some("live") => {
                let a = action.as_str().unwrap_or("");
                if a != "none" && a != "refresh" {
                    return Err(DeskError::bad("action must be none or refresh"));
                }
                self.live_view(Some(cfg), Some(templates), custom, after_days, edge_window, picker, evaluate, a == "refresh", chain_expiry, strategy_expiry)
            }
            Some("stored") => {
                let when = match source.get("at").filter(|v| dcore::pyjson::truthy(v)) {
                    Some(v) => {
                        let s = misc::util::py_str(v);
                        Some(localize(server::pystd::datetime_fromisoformat(&s).map_err(DeskError::BadRequest)?.localize(&self.cfg), &self.cfg))
                    }
                    None => None,
                };
                let mut view = self.stored_view_with(when, Some(cfg), Some(templates), custom, after_days, edge_window, picker, chain_expiry, strategy_expiry)?;
                view.as_object_mut().expect("object").insert("simulator".into(), json!({"available": false}));
                Ok(view)
            }
            _ => Err(DeskError::bad("source mode must be synthetic, live or stored")),
        }
    }

    // ---- stored history -------------------------------------------------------------------------

    #[allow(clippy::too_many_arguments)]
    pub fn stored_view_with(
        &self,
        at: Option<Dt>,
        cfg: Option<&Settings>,
        templates: Option<&Templates>,
        custom: Option<&Value>,
        after_days: Value,
        edge_window_days: Value,
        picker: Option<&Value>,
        chain_expiry: Option<NaiveDate>,
        strategy_expiry: Option<NaiveDate>,
    ) -> Result<Value, DeskError> {
        let store = self.read_store().map_err(db_err)?;
        let at = match at {
            Some(a) => a,
            None => match store.latest_capture_time().map_err(db_err)? {
                Some(a) => a,
                None => return Ok(json!({"mode": "stored", "empty": true})),
            },
        };
        let Some(hit) = store.replay_chain(&at, None, &CAPTURE_KINDS).map_err(db_err)? else {
            return Ok(json!({"mode": "stored", "empty": true, "at": dt_iso(&localize(at, &self.cfg))}));
        };
        let before = store.replay_chain(&(hit.frame.ts - Duration::seconds(1)), None, &["intraday"]).map_err(db_err)?;
        let prev = before.filter(|b| b.frame.ts.date_naive() == hit.frame.ts.date_naive()).map(|b| b.frame);
        let day = hit.frame.ts.date_naive();
        let bars = self.stored_bars_before(&store, day)?;
        let events = store.events_between(day, day + Duration::days(10), None).map_err(db_err)?;
        let news_items = news_between(&store, &(hit.frame.ts - Duration::days(1)), &hit.frame.ts).map_err(db_err)?;
        let use_cfg = cfg.unwrap_or(&self.cfg);
        let enough = bars.len() >= 60;
        let flag = |k: &str| picker.and_then(|p| p.get(k)).map(dcore::pyjson::truthy).unwrap_or(false);
        let pick = PickContext { bars: &bars, rank: flag("rank"), suggest: flag("suggest"), news: &news_items, ..Default::default() };
        let o = DeskOptions {
            prev: prev.as_ref(),
            now: Some(hit.frame.ts),
            templates,
            custom,
            after_days,
            volatility_bars: if enough { Some(&bars) } else { None },
            edge_window_days,
            events: &events,
            pick_context: if enough { Some(&pick) } else { None },
            chain_expiry,
            strategy_expiry,
            ..Default::default()
        };
        let mut view = desk_view(&hit.frame, use_cfg, &o).map_err(bad)?;
        add_chain_extras(&mut view, &hit.frame, None, use_cfg);
        let m = view.as_object_mut().expect("object");
        m.insert("news".into(), news_view(&news_items, &events, &hit.frame.ts, use_cfg, None, 20));
        m.insert("mode".into(), json!("stored"));
        m.insert("capture_id".into(), json!(hit.capture_id));
        m.insert("capture_kind".into(), json!(hit.kind));
        m.insert("staleness_minutes".into(), json!(dcore::num::py_round(hit.staleness_seconds / 60.0, 2)));
        m.insert("flags".into(), json!(hit.flags));
        Ok(view)
    }

    pub fn captures_impl(&self, day: Option<NaiveDate>) -> Result<Value, DeskError> {
        let store = self.read_store().map_err(db_err)?;
        let day_info = hist::day_list(&store, &self.now(), &self.cfg).map_err(db_err)?;
        let days = store.capture_days().map_err(db_err)?;
        let day = day.or_else(|| days.last().copied());
        let rows = match day {
            Some(d) => {
                let (a, b) = day_bounds(d, &self.cfg);
                store.captures_between(&a, &b, &CAPTURE_KINDS).map_err(db_err)?
            }
            None => vec![],
        };
        Ok(json!({
            "days": days.iter().map(|d| date_iso(*d)).collect::<Vec<_>>(),
            "day_info": day_info,
            "recent_days": self.cfg.history_recent_days,
            "can_fetch": true,
            "fetching": self.history_fetching.load(Ordering::SeqCst),
            "day": day.map(date_iso),
            "captures": rows.iter().map(|r| json!({"capture_id": r.capture_id, "ts": r.ts_local, "kind": r.kind, "flags": r.flags})).collect::<Vec<_>>(),
        }))
    }

    pub fn coverage_impl(&self, start: Option<NaiveDate>, end: Option<NaiveDate>) -> Result<Value, DeskError> {
        let store = self.read_store().map_err(db_err)?;
        let days = store.capture_days().map_err(db_err)?;
        if days.is_empty() && (start.is_none() || end.is_none()) {
            return Ok(json!({"reports": []}));
        }
        let start = start.unwrap_or(days[0]);
        let end = end.unwrap_or(days[days.len() - 1]);
        let reports = store.coverage(start, end).map_err(db_err)?;
        Ok(json!({"reports": reports.iter().map(|r| json!({
            "day": date_iso(r.day), "ok": r.ok(), "expected": r.expected, "captured": r.captured, "eod_present": r.eod_present,
            "flagged": r.flagged, "gaps": r.gaps.iter().map(|(a, b)| json!({"from": dt_iso(a), "to": dt_iso(b)})).collect::<Vec<_>>(),
        })).collect::<Vec<_>>()}))
    }

    /// Write full synthetic sessions (intraday grid plus end-of-day) for recent trading days.
    pub fn fill_demo_impl(&self, days: i64, seed: Option<i64>) -> Result<Value, DeskError> {
        let store = self.fresh_store().map_err(db_err)?;
        let mut written = vec![];
        let today = self.now().date_naive();
        let base_seed = seed.unwrap_or_else(|| self.inner.lock().seed);
        let mut feed = SyntheticFeed::new(SyntheticOptions { seed: base_seed, move_spot: true, cfg: self.cfg.clone(), ..Default::default() });
        let holidays = store.holidays().map_err(db_err)?;
        for day in previous_trading_days(today - Duration::days(1), days.max(0) as usize, &holidays) {
            let (a, b) = day_bounds(day, &self.cfg);
            if !store.captures_between(&a, &b, &CAPTURE_KINDS).map_err(db_err)?.is_empty() {
                continue;
            }
            let bars = store.daily_bars(Some(day - Duration::days(10)), Some(day)).map_err(db_err)?;
            let iso = date_iso(day);
            if let Some(bar) = bars.iter().rev().find(|b| b.day == iso) {
                if let Some(open) = bar.open.filter(|o| *o != 0.0) {
                    let vix = bar
                        .vix_close
                        .filter(|v| *v != 0.0)
                        .or_else(|| bars.iter().rev().filter_map(|b| b.vix_close.filter(|v| *v != 0.0)).next())
                        .unwrap_or(feed.vix);
                    feed = SyntheticFeed::new(SyntheticOptions {
                        spot: open,
                        vix,
                        move_spot: true,
                        cfg: self.cfg.clone(),
                        seed: base_seed + day.num_days_from_ce() as i64,
                        ..Default::default()
                    });
                }
            }
            for slot in capture_grid(day, &self.cfg) {
                store.save_frame(&feed.frame(&slot), "intraday").map_err(db_err)?;
            }
            let close_dt = session_bounds(day, &self.cfg).1;
            store.save_frame(&feed.frame(&(close_dt + Duration::minutes(self.cfg.eod_capture_delay_minutes))), "eod").map_err(db_err)?;
            hist::register_day(&store, day, "demo", &self.now(), None, true).map_err(db_err)?;
            written.push(iso);
        }
        Ok(json!({"written_days": written}))
    }

    // ---- algo and charts --------------------------------------------------------------------------

    pub fn algo_view_impl(&self) -> Result<Value, DeskError> {
        let ad = AlgoAdapter(self.arc());
        let mut view = self.algo_auto.view(&ad).map_err(py_err)?;
        let credit = match self.credit_shadow.view(&self.store, Some(&self.credit_lock)) {
            Ok(v) => v,
            Err(err) => {
                let s: String = err.to_string().chars().take(200).collect();
                json!({"error": s})
            }
        };
        let live = match self.algo_auto.live_view(&ad) {
            Ok(v) => v,
            Err(err) => {
                let s: String = err.msg.chars().take(200).collect();
                json!({"error": s})
            }
        };
        if let Some(m) = view.as_object_mut() {
            m.insert("credit".into(), credit);
            m.insert("live".into(), live);
        }
        Ok(view)
    }

    /// GET /data/algo/report?sim=p5m: one profile book's full report (calendar, every trade, decisions).
    pub fn algo_report_impl(&self, sim_id: &str) -> Result<Value, DeskError> {
        let mut events = Map::new();
        let start = chrono::NaiveDate::from_ymd_opt(2026, 12, 1).unwrap();
        let end = chrono::Local::now().date_naive() + Duration::days(7);
        let got = {
            let _l = self.lock.lock();
            self.store.events_between(start, end, None)
        };
        match got {
            Ok(evs) => {
                for e in evs.iter().filter(|e| e.importance >= 3) {
                    let day = dcore::clock::date_iso(e.day);
                    if let Value::Array(list) = events.entry(day).or_insert_with(|| json!([])) {
                        list.push(json!(e.title));
                    }
                }
            }
            Err(err) => log::error!("algo report: events not read: {err}"),
        }
        let sim: String = sim_id.chars().take(16).collect();
        let ad = AlgoAdapter(self.arc());
        self.algo_auto.live_report(&ad, &sim, &events).map_err(py_err)
    }

    pub fn algo_action_impl(&self, body: &Value) -> Result<Value, DeskError> {
        let action = crate::helpers::str_or(body, "action", "");
        let on = body.get("on").map(dcore::pyjson::truthy).unwrap_or(true);
        {
            let _l = self.lock.lock();
            let conn = self.store.shared_conn();
            match action.as_str() {
                "enable" => self.algo_auto.save_settings(&conn, Some(on), None, None),
                "limits" => {
                    let limits = match body.get("limits") {
                        Some(Value::Object(m)) => m.clone(),
                        Some(v) if dcore::pyjson::truthy(v) => return Err(DeskError::bad("limits must be an object")),
                        _ => Map::new(),
                    };
                    self.algo_auto.save_settings(&conn, None, Some(&limits), None)
                }
                "approve" => self.algo_auto.save_settings(&conn, None, None, Some(on)),
                other => return Err(DeskError::bad(format!("unknown action {}", misc::util::py_repr_str(other)))),
            }
            .map_err(py_err)?;
        }
        self.algo_view_impl()
    }

    pub fn chart_data_impl(&self, days: i64, rule: Option<&str>) -> Result<Value, DeskError> {
        let bars = {
            let mut slot = self.chart_bars.lock();
            match &*slot {
                Some(b) => b.clone(),
                None => {
                    let me = self.me.clone();
                    let getter: store::chart_data::FeedGetter = Box::new(move || me.upgrade().and_then(|d| d.history_feed()));
                    let holidays = self.store.holidays().unwrap_or_default();
                    let b = Arc::new(store::chart_data::ChartBars::nifty(self.store.shared_conn(), getter, &self.cfg, holidays).map_err(db_err)?);
                    *slot = Some(b.clone());
                    b
                }
            }
        };
        bars.bars(days, Some(&self.now()), rule).map_err(db_err)
    }

    /// Candles of any instrument for the Charts page: `code` is the broker's REST code (as the search gives it,
    /// e.g. `NSE_2885`), or for a Nifty option `expiry`, `strike` and `option_type` (CE or PE) look the contract
    /// up in the live feed's list. `days` (1 to 365) picks the span and, unless `interval` says otherwise, the bar
    /// size: 5-minute bars up to 5 days, hourly up to 30, daily beyond. Needs the live broker (INDstocks) with a
    /// valid token; without it the answer has no bars and says so.
    pub fn instrument_chart_impl(&self, query: &Query) -> Result<Value, DeskError> {
        let first = |k: &str| query.get(k).and_then(|v| v.first()).map(|s| s.trim().to_string()).filter(|s| !s.is_empty());
        let days = match first("days") {
            Some(d) => d.parse::<i64>().map_err(|_| DeskError::bad("days must be a whole number"))?,
            None => 5,
        }
        .clamp(1, 365);
        let interval = match first("interval") {
            Some(i) => {
                const OK: [&str; 8] = ["1minute", "5minute", "15minute", "30minute", "60minute", "1day", "1week", "1month"];
                if !OK.contains(&i.as_str()) {
                    return Err(DeskError::bad(format!("interval must be one of {}", OK.join(", "))));
                }
                i
            }
            None if days <= 5 => "5minute".to_string(),
            None if days <= 30 => "60minute".to_string(),
            None => "1day".to_string(),
        };
        let mut code = first("code").unwrap_or_default().chars().take(40).collect::<String>();
        if !code.chars().all(|c| c.is_ascii_alphanumeric() || c == '_' || c == ':' || c == '-') {
            return Err(DeskError::bad("code has characters a broker code never has"));
        }
        code = code.replace(':', "_");
        if code.is_empty() {
            if let (Some(e), Some(k), Some(t)) = (first("expiry"), first("strike"), first("option_type")) {
                let expiry = dcore::clock::parse_date(&e).ok_or_else(|| DeskError::bad("expiry must be YYYY-MM-DD"))?;
                let strike: f64 = k.parse().map_err(|_| DeskError::bad("strike must be a number"))?;
                let kind = match t.to_uppercase().as_str() {
                    "CE" | "U" => dcore::Kind::Upper,
                    "PE" | "L" => dcore::Kind::Lower,
                    _ => return Err(DeskError::bad("option_type must be CE or PE")),
                };
                let feed = self.inner.lock().live_feed.clone();
                if let Some(m) = feed.and_then(|f| f.fno_contracts()) {
                    if let Some(c) = m.get(&(expiry, dcore::model::strike_key(strike), kind)) {
                        code = c.get("rest_code").map(misc::util::py_str).unwrap_or_default();
                    }
                }
            }
        }
        let name = first("name").unwrap_or_else(|| code.clone()).chars().take(80).collect::<String>();
        let tz = dcore::clock::market_zone(&self.cfg).local_minus_utc();
        let empty = |note: &str| json!({"symbol": name, "code": code, "interval": interval, "days": days, "bars": [], "source": "none",
                                        "tz_offset_seconds": tz, "note": note});
        if code.is_empty() {
            return Ok(empty("This contract is not in the live broker's list, so its history can't be fetched. Connect the live broker (INDstocks) or open the option from search."));
        }
        let Some(feed) = self.history_feed() else {
            return Ok(empty("Charts of other instruments come from INDstocks history: set a valid INDstocks token in Settings. The Groww link still opens the chart there."));
        };
        let now = self.now();
        // the broker's most in one call: 7 days of short candles, 15 of hourly ones, a year of daily ones
        let window = if interval == "60minute" { 15 } else if interval.ends_with("minute") { 7 } else { 365 };
        let back = if interval.ends_with("minute") { days + 4 } else { days + days / 2 + 7 };
        let mut bars: Vec<(i64, Value)> = match crate::stock_chains::walk_candles(feed.as_ref(), &code, &interval, &now, back, window) {
            Ok(b) => b.into_iter().map(|b| (b[0].as_i64().unwrap_or(0), b)).collect(),
            Err(e) => return Ok(empty(&format!("The broker did not return history for this instrument: {e}"))),
        };
        // keep the last `days` trading days of intraday bars
        if interval.ends_with("minute") {
            let mut seen: Vec<NaiveDate> = bars
                .iter()
                .filter_map(|(t, _)| chrono::DateTime::from_timestamp(*t + tz as i64, 0).map(|d| d.date_naive()))
                .collect();
            seen.dedup();
            if seen.len() as i64 > days {
                let keep_from = seen[seen.len() - days as usize];
                bars.retain(|(t, _)| chrono::DateTime::from_timestamp(*t + tz as i64, 0).map(|d| d.date_naive() >= keep_from).unwrap_or(true));
            }
        }
        let note = if bars.is_empty() { "The broker has no bars for this instrument in that span." } else { "" };
        Ok(json!({"symbol": name, "code": code, "interval": interval, "days": days,
                  "bars": bars.into_iter().map(|b| b.1).collect::<Vec<_>>(), "source": "indstocks", "tz_offset_seconds": tz, "note": note}))
    }

    // ---- History: real past days -----------------------------------------------------------------

    pub fn history_fetch(&self, day: NaiveDate, http_get: Option<hist::HttpGet>) -> Result<Value, DeskError> {
        if self.history_fetching.swap(true, Ordering::SeqCst) {
            return Err(DeskError::bad("a fetch is already running; wait for it to finish"));
        }
        let res = (|| -> Result<(hist::FetchedDay, usize), DeskError> {
            let feed = self.history_feed();
            let fetched = hist::fetch_day(
                day,
                feed.as_deref().map(|f| f as &dyn hist::BrokerGet),
                &self.cfg,
                http_get.unwrap_or(&hist::nse_get),
                Some(self.now().date_naive()),
                None,
                None,
            )
            .map_err(str_err)?;
            let store = self.fresh_store().map_err(db_err)?;
            let saved = hist::save_fetched(&store, &fetched, &self.now()).map_err(db_err)?;
            Ok((fetched, saved))
        })();
        self.history_fetching.store(false, Ordering::SeqCst);
        let (fetched, saved) = res?;
        let describe = hist::describe(&fetched.available);
        let mut summary = match fetched.summary() {
            Value::Object(m) => m,
            _ => Map::new(),
        };
        summary.insert("saved".into(), json!(saved));
        summary.insert("describe".into(), json!(describe));
        if saved > 0 {
            let now = self.now();
            self.inner.lock().note(&now, "info", &format!("History: fetched {} ({saved} snapshots). {describe}", date_iso(day)), vec![]);
        }
        Ok(Value::Object(summary))
    }

    pub fn history_action_impl(&self, req: &Value, offline: bool) -> Result<Value, DeskError> {
        let action = crate::helpers::str_or(req, "action", "");
        let day = match req.get("day").filter(|v| dcore::pyjson::truthy(v)) {
            Some(v) => {
                let s: String = misc::util::py_str(v).chars().take(10).collect();
                Some(dcore::clock::parse_date(&s).ok_or_else(|| DeskError::bad(format!("Invalid isoformat string: {}", misc::util::py_repr_str(&s))))?)
            }
            None => None,
        };
        let Some(day) = day else { return Err(DeskError::bad("day is required (YYYY-MM-DD)")) };
        if action == "fetch" {
            if offline {
                return Err(DeskError::bad("Fetching a real day needs the desk server (the phone-only version has no internet access to NSE or INDstocks). Fetch it on the desk; the phone shows it."));
            }
            return self.history_fetch(day, None);
        }
        let store = self.fresh_store().map_err(db_err)?;
        match action.as_str() {
            "keep" | "unkeep" => hist::set_keep(&store, day, action == "keep").map_err(db_err)?,
            "delete" => {
                hist::delete_day(&store, day).map_err(db_err)?;
            }
            _ => return Err(DeskError::bad("action must be fetch, keep, unkeep or delete")),
        }
        drop(store);
        self.captures_impl(None)
    }

    /// Once a day: rotate History; after the evening time on a trading day fetch the day just ended; otherwise
    /// backfill the past week one day per call.
    pub fn history_housekeeping(&self, now: Option<Dt>) -> Result<Value, DeskError> {
        self.history_housekeeping_with(now, None)
    }

    /// `history_housekeeping(now, http_get=...)`: `http_get` stands in for NSE's web site (tests).
    pub fn history_housekeeping_with(&self, now: Option<Dt>, http_get: Option<hist::HttpGet>) -> Result<Value, DeskError> {
        let now = localize(now.unwrap_or_else(|| self.now()), &self.cfg);
        let today = now.date_naive();
        let mut done = Map::new();
        let rotate = {
            let mut g = self.inner.lock();
            let due = g.history_rotated_on != Some(today);
            if due {
                g.history_rotated_on = Some(today);
            }
            due
        };
        if rotate {
            let store = self.fresh_store().map_err(db_err)?;
            let removed = hist::rotate(&store, &now, &self.cfg).map_err(db_err)?;
            if !removed.is_empty() {
                let wall = self.now();
                self.inner.lock().note(&wall, "info", &format!("History: removed {} day(s): {}", removed.len(), removed.join(", ")), vec![]);
            }
            done.insert("removed".into(), json!(removed));
        }
        let evening = {
            let g = self.inner.lock();
            g.history_autofetch_on != Some(today) && now.time() >= self.cfg.history_autofetch_at && is_operating_day(today, &Holidays::new())
        };
        if evening {
            self.inner.lock().history_autofetch_on = Some(today);
            let stored = {
                let store = self.fresh_store().map_err(db_err)?;
                let (a, b) = day_bounds(today, &self.cfg);
                store.captures_between(&a, &b, &CAPTURE_KINDS).map_err(db_err)?
            };
            let r = (|| -> Result<(), DeskError> {
                if stored.is_empty() || self.history_source(today)?.as_deref() == Some("demo") {
                    done.insert("fetched".into(), self.history_fetch(today, http_get)?);
                } else if !stored.iter().any(|c| c.kind == "eod") {
                    done.insert("eod".into(), json!(self.history_add_close(today, http_get)?));
                }
                Ok(())
            })();
            if let Err(err) = r {
                let wall = self.now();
                self.inner.lock().note(&wall, "error", &format!("History: evening fetch failed: {}", err.with_kind()), vec![]);
            }
        } else if let Some(b) = self.history_backfill(&now, http_get)? {
            done.insert("backfill".into(), b);
        }
        Ok(Value::Object(done))
    }

    fn history_source(&self, day: NaiveDate) -> Result<Option<String>, DeskError> {
        let store = self.fresh_store().map_err(db_err)?;
        hist::day_list(&store, &self.now(), &self.cfg).map_err(db_err)?;
        let conn = store.conn();
        let row: Option<Option<String>> = conn
            .query_row("SELECT source FROM history_days WHERE day = ?", [date_iso(day)], |r| r.get(0))
            .map(Some)
            .or_else(|e| if matches!(e, rusqlite::Error::QueryReturnedNoRows) { Ok(None) } else { Err(e) })
            .map_err(db_err)?;
        Ok(row.flatten())
    }

    fn history_backfill(&self, now: &Dt, http_get: Option<hist::HttpGet>) -> Result<Option<Value>, DeskError> {
        let today = now.date_naive();
        {
            let mut g = self.inner.lock();
            if g.history_backfill_on != Some(today) {
                g.history_backfill_on = Some(today);
                g.history_backfill_tried.clear();
            }
        }
        if self.history_fetching.load(Ordering::SeqCst) {
            return Ok(None);
        }
        let with_feed = self.history_feed().is_some();
        let (days, info, stored_eod) = {
            let store = self.fresh_store().map_err(db_err)?;
            let recent = hist::recent_days(today, &self.cfg, &store.holidays().map_err(db_err)?);
            let tried = self.inner.lock().history_backfill_tried.clone();
            let days: Vec<NaiveDate> = recent.iter().rev().copied().filter(|d| *d < today && !tried.contains(&(*d, with_feed))).collect();
            if days.is_empty() {
                return Ok(None);
            }
            let info: Map<String, Value> = hist::day_list(&store, now, &self.cfg)
                .map_err(db_err)?
                .into_iter()
                .map(|d| (misc::util::py_str(&d["day"]), d))
                .collect();
            let mut eod = std::collections::HashMap::new();
            for d in &days {
                let (a, b) = day_bounds(*d, &self.cfg);
                eod.insert(*d, store.captures_between(&a, &b, &CAPTURE_KINDS).map_err(db_err)?.iter().any(|c| c.kind == "eod"));
            }
            (days, info, eod)
        };
        for day in days {
            let entry = info.get(&date_iso(day));
            let source = entry.and_then(|e| e.get("source")).and_then(Value::as_str);
            let intraday = entry.and_then(|e| e.get("available")).and_then(|a| a.get("options_intraday")).map(dcore::pyjson::truthy).unwrap_or(false);
            let action = if entry.is_none() || source == Some("demo") {
                "fetch"
            } else if source == Some("fetched") && !intraday && with_feed {
                "fetch"
            } else if source == Some("recorded") && !stored_eod[&day] {
                "close"
            } else {
                continue;
            };
            self.inner.lock().history_backfill_tried.insert((day, with_feed));
            let r = if action == "fetch" {
                self.history_fetch(day, http_get).map(|out| json!({"day": date_iso(day), "action": action, "saved": out.get("saved").cloned().unwrap_or(json!(0))}))
            } else {
                self.history_add_close(day, http_get).map(|n| json!({"day": date_iso(day), "action": action, "saved": n}))
            };
            return Ok(Some(match r {
                Ok(v) => v,
                Err(err) => {
                    let wall = self.now();
                    self.inner.lock().note(&wall, "error", &format!("History: could not fetch {}: {}", date_iso(day), err.with_kind()), vec![]);
                    json!({"day": date_iso(day), "action": action, "error": err.to_string()})
                }
            }));
        }
        Ok(None)
    }

    fn history_add_close(&self, day: NaiveDate, http_get: Option<hist::HttpGet>) -> Result<usize, DeskError> {
        let fetched = hist::fetch_day(day, None, &self.cfg, http_get.unwrap_or(&hist::nse_get), Some(self.now().date_naive()), None, None).map_err(str_err)?;
        let eods: Vec<_> = fetched.frames.iter().filter(|(_, k)| k == "eod").collect();
        if eods.is_empty() {
            return Ok(0);
        }
        let store = self.fresh_store().map_err(db_err)?;
        for (frame, kind) in &eods {
            store.save_frame(frame, kind).map_err(db_err)?;
        }
        Ok(eods.len())
    }
}

pub fn sql_json(v: rusqlite::types::Value) -> Value {
    match v {
        rusqlite::types::Value::Null => Value::Null,
        rusqlite::types::Value::Integer(x) => json!(x),
        rusqlite::types::Value::Real(x) => dcore::pyjson::fnum(x),
        rusqlite::types::Value::Text(s) => json!(s),
        rusqlite::types::Value::Blob(_) => Value::Null,
    }
}

#[allow(dead_code)]
fn _store_type(_: &TelemetryStore) {}

/// How far a run's forecasts were off, over the contracts that traded.
fn opening_summary(rows: &[Value]) -> Value {
    let f = |r: &Value, k: &str| r[k].as_f64().unwrap_or(f64::NAN);
    let scored: Vec<&Value> = rows.iter().filter(|r| !r["actual"].is_null()).collect();
    if scored.is_empty() {
        return json!({"scored": 0});
    }
    let n = scored.len() as f64;
    let tot: f64 = scored.iter().map(|r| f(r, "actual")).sum();
    let total = if tot == 0.0 { 1.0 } else { tot };
    let mut pcts: Vec<f64> = scored.iter().filter(|r| f(r, "actual") > 0.0).map(|r| (f(r, "point") - f(r, "actual")).abs() / f(r, "actual")).collect();
    pcts.sort_by(f64::total_cmp);
    let ae_model: f64 = scored.iter().map(|r| (f(r, "point") - f(r, "actual")).abs()).sum();
    let ae_prev: f64 = scored.iter().map(|r| (f(r, "prev_close") - f(r, "actual")).abs()).sum();
    json!({"scored": scored.len(),
           "mae": {"model": ae_model / n, "prev_close": ae_prev / n},
           "pct": {"model": ae_model / total, "prev_close": ae_prev / total,
                   "median": if pcts.is_empty() { Value::Null } else { json!(pcts[pcts.len() / 2]) }},
           "in_band": scored.iter().filter(|r| f(r, "p10") <= f(r, "actual") && f(r, "actual") <= f(r, "p90")).count()})
}
