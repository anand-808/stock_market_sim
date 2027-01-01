//! The server's background beat: autorun steps, the "while you were away" notes, SimLab's live paper check, the
//! exit guard hand-off, the model timers, the day's own bar and the track record.

use std::collections::{HashMap, HashSet};
use std::sync::atomic::Ordering;
use std::sync::Arc;

use chrono::{Duration, NaiveDate};
use dcore::clock::{date_iso, is_operating_day, session_bounds};
use dcore::model::{finite, strike_key};
use dcore::{ChainFrame, Holidays, Kind};
use decide::models_view::{market_now, model_cards, position_insights, runtime_map, LabLeg, LabPosition, LabView};
use decide::track_record as tr;
use opening::algo_auto::{AlgoDesk, Quote};
use opening::catch_up::Contract;
use opening::opening_auto::{LiveFeed, OpeningDesk};
use opening::util::{PyErr, PyResult};
use parking_lot::ReentrantMutex;
use quant::util::Bar;
use serde_json::{json, Map, Value};
use server::DeskError;
use sim::exit_guard as eg;
use sim::simlab::{LegStatus, SimulationSession};
use store::history_days::BrokerGet;
use store::telemetry::{OfficialBar, TelemetryStore};

use crate::feed::OpeningFeed;
use crate::helpers::{autorun_interval, db_err, describe_sim_action, AUTORUN_PACES, LIVE_CHAIN_TTL_SECONDS, QUIET_GENERATOR};
use crate::live::watch_simlab_open_legs;
use crate::state::DeskState;

/// SimLab as the models page reads it.
pub struct LabAdapter<'a>(pub &'a SimulationSession);

fn lab_position(p: &sim::simlab::SimPosition) -> LabPosition {
    LabPosition {
        trade_id: p.trade_id.clone(),
        title: p.title.clone(),
        status: p.status().to_string(),
        multiple: p.multiple,
        sl_gd: p.sl_gd,
        target_gd: p.target_gd,
        legs: p
            .legs
            .iter()
            .map(|l| LabLeg {
                kind: l.kind,
                strike: l.strike,
                expiry: l.expiry,
                side: l.side,
                units: l.units,
                entry: l.entry,
                entry_iv: l.entry_iv,
                status: l.status.as_str().to_string(),
                exit_price: l.exit_price,
            })
            .collect(),
    }
}

impl LabView for LabAdapter<'_> {
    fn sim_spot(&self) -> f64 {
        self.0.sim_spot
    }
    fn positions(&self) -> Vec<LabPosition> {
        self.0.positions.iter().map(lab_position).collect()
    }
    fn position_pnl(&self, pos: &LabPosition) -> f64 {
        match self.0.positions.iter().find(|p| p.trade_id == pos.trade_id) {
            Some(p) => self.0.position_pnl(p),
            None => f64::NAN,
        }
    }
}

/// The desk as the opening-model timer sees it.
pub struct OpeningAdapter(pub Arc<DeskState>);

impl OpeningDesk for OpeningAdapter {
    fn store(&self) -> Option<&TelemetryStore> {
        Some(&self.0.store)
    }
    fn live_feed(&self) -> Option<Arc<dyn LiveFeed>> {
        let feed = self.0.inner.lock().live_feed.clone()?;
        Some(Arc::new(OpeningFeed::new(feed)))
    }
    fn desk_lock(&self) -> &ReentrantMutex<()> {
        &self.0.lock
    }
    fn note(&self, kind: &str, text: &str) {
        let now = self.0.now();
        self.0.inner.lock().note(&now, kind, text, vec![]);
    }
    fn notify(&self, category: &str, text: &str, key: &str, cooldown: f64) -> Result<(), String> {
        self.0.notify_text(category, text, Some(key), Some(cooldown));
        Ok(())
    }
}

/// The desk as the algo paper loop sees it.
pub struct AlgoAdapter(pub Arc<DeskState>);

impl AlgoDesk for AlgoAdapter {
    fn store(&self) -> Option<&TelemetryStore> {
        Some(&self.0.store)
    }
    fn background(&self) -> bool {
        self.0.is_background()
    }
    fn history_feed(&self) -> Option<Arc<dyn BrokerGet + Send + Sync>> {
        self.0.history_feed()
    }
    fn has_fno_contracts(&self) -> bool {
        let feed = self.0.inner.lock().live_feed.clone();
        feed.and_then(|f| f.fno_contracts()).map(|m| !m.is_empty()).unwrap_or(false)
    }
    fn fno_code(&self, expiry: NaiveDate, strike: f64, kind: Kind) -> Option<String> {
        let feed = self.0.inner.lock().live_feed.clone()?;
        let m = feed.fno_contracts()?;
        m.get(&(expiry, strike_key(strike), kind)).and_then(|c| c.get("rest_code")).map(misc::util::py_str)
    }
    fn lot_of(&self, expiry: NaiveDate) -> Option<i64> {
        let feed = self.0.inner.lock().live_feed.clone()?;
        feed.lot_of(expiry).map(|l| l.round() as i64)
    }
    fn live_frame(&self) -> PyResult<Option<ChainFrame>> {
        if self.0.inner.lock().live_feed.is_none() {
            return Err(PyErr::new("BrokerConfigError", "No live broker connected. Connect your data broker in Settings first."));
        }
        match self.0.ensure_live_frame_for_simlab() {
            Ok(f) => Ok(Some((*f).clone())),
            Err(e) => Err(PyErr::new(&desk_kind(&e), e.to_string())),
        }
    }
    fn held_quotes(&self, wanted: &[Contract]) -> HashMap<Contract, Quote> {
        self.0.held_quotes(wanted)
    }
    fn notify(&self, kind: &str, text: &str, key: &str) -> Result<(), String> {
        self.0.notify_text(kind, text, Some(key), None);
        Ok(())
    }
    fn sends_day_report(&self) -> bool {
        // the Main algo sends its own
        !DeskState::is_engine() && !self.0.main_on()
    }
    fn paper_digest(&self) -> bool {
        !DeskState::is_engine() && !self.0.main_on() && !self.0.paper_each() && self.0.notifier.lock().as_ref().is_some_and(|n| n.wants("algo"))
    }
    fn other_indices_algo(&self) -> Vec<(String, Result<Value, String>)> {
        let Some(hosted) = self.0.hosted.lock().clone() else { return vec![] };
        hosted
            .entries
            .iter()
            .map(|h| {
                let got = server::hosted::fetch(&h.host, h.port, "GET", "/data/algo", &[], b"", &hosted.internal_key)
                    .map_err(|e| format!("its desk did not answer ({e})"))
                    .and_then(|up| {
                        if up.status != 200 {
                            return Err(format!("its desk answered {}", up.status));
                        }
                        let body = match up.headers.iter().find(|(n, _)| n.eq_ignore_ascii_case("content-encoding")) {
                            Some((_, v)) if v.contains("gzip") => {
                                return Err("its desk sent a compressed answer".into());
                            }
                            _ => up.body,
                        };
                        serde_json::from_slice::<Value>(&body).map_err(|e| format!("its answer was not readable ({e})"))
                    });
                (h.label.clone(), got)
            })
            .collect()
    }
    fn db_path(&self) -> Option<String> {
        Some(self.0.db_path.clone())
    }
    fn shared_dir(&self) -> Option<std::path::PathBuf> {
        Some(self.0.shared_dir())
    }
}

fn desk_kind(e: &DeskError) -> String {
    match e {
        DeskError::TokenExpired(_) => "TokenExpiredError".into(),
        DeskError::BadRequest(_) => "ValueError".into(),
        DeskError::Internal { kind, .. } => kind.clone(),
        DeskError::NonFinite(_) => "ValueError".into(),
    }
}

fn sum_py(xs: impl Iterator<Item = f64>) -> f64 {
    // Python's sum() starts at int 0 and adds left to right
    xs.fold(0.0, |a, b| a + b)
}

impl DeskState {
    pub fn autorun_status_impl(&self, since: Option<i64>) -> Value {
        let g = self.inner.lock();
        let sim = &g.sim;
        let paces: Map<String, Value> = AUTORUN_PACES.iter().map(|(k, v)| (k.to_string(), json!(v))).collect();
        let open = sim.open_positions();
        let mut out = json!({
            "available": self.is_background(),
            "on": g.autorun.get("on").map(dcore::pyjson::truthy).unwrap_or(false),
            "pace": g.autorun.get("pace").cloned().unwrap_or(json!("fast")),
            "paces": paces,
            "steps": g.autorun_steps,
            "clock": dcore::clock::dt_iso(&g.clock),
            "seq": g.away_seq,
            "simlab_watching": g.simlab.live_mode && g.live_feed.is_some(),
            "exit_guard": g.guard_info.clone(),
            "open_trades": open.len(),
            "realized_total": sum_py(sim.closed_positions().iter().map(|p| p.final_gd.unwrap_or(0.0))),
            "open_gd": sum_py(open.iter().filter_map(|p| p.last_mark.as_ref().map(|m| m.gd))),
        });
        if let Some(since) = since {
            // the notes are to the owner, the desk's own faults among them
            if dcore::guest::on() {
                out["events"] = json!([]);
                out["events_total"] = json!(0);
                return out;
            }
            let events: Vec<&Value> = g.away_log.iter().filter(|e| e["seq"].as_i64().unwrap_or(0) > since).collect();
            let first_kept = g.away_log.first().and_then(|e| e["seq"].as_i64()).unwrap_or(g.away_seq + 1);
            let tail = &events[events.len().saturating_sub(100)..];
            let m = out.as_object_mut().expect("object");
            m.insert("events".into(), json!(tail));
            m.insert("events_total".into(), json!(events.len() as i64 + 0.max(first_kept - 1 - since)));
        }
        out
    }

    pub fn autorun_action_impl(&self, body: &Value) -> Result<Value, DeskError> {
        let Value::Object(b) = body else { return Err(DeskError::bad("request body must be a JSON object")) };
        if !self.is_background() {
            return Err(DeskError::bad("Background running needs the desk server; this copy only runs while the page is open."));
        }
        {
            let now = self.now();
            let mut g = self.inner.lock();
            if let Some(pace) = b.get("pace").filter(|p| !p.is_null()) {
                let ok = pace.as_str().map(|p| autorun_interval(p).is_some()).unwrap_or(false);
                if !ok {
                    let names: Vec<&str> = AUTORUN_PACES.iter().map(|(k, _)| *k).collect();
                    return Err(DeskError::bad(format!("pace must be one of {}", names.join(", "))));
                }
                g.autorun.insert("pace".into(), pace.clone());
            }
            if let Some(on) = b.get("on") {
                let on = dcore::pyjson::truthy(on);
                if on != g.autorun.get("on").map(dcore::pyjson::truthy).unwrap_or(false) {
                    g.autorun.insert("on".into(), json!(on));
                    g.autorun_last_wall = (self.mono)();
                    let text = format!("Server auto step turned {}", if on { "on." } else { "off." });
                    g.note(&now, "autorun", &text, vec![]);
                }
            }
        }
        self.mark_dirty();
        Ok(self.autorun_status_impl(None))
    }

    /// One beat of the server's runner. Returns the number of synthetic steps taken (0 or 1).
    pub fn background_tick_at(&self, now_wall: Option<f64>) -> Result<i64, DeskError> {
        let now_wall = now_wall.unwrap_or_else(|| (self.mono)());
        let mut stepped = 0;
        {
            let mut g = self.inner.lock();
            let pace = g.autorun.get("pace").and_then(Value::as_str).unwrap_or("fast").to_string();
            let interval = autorun_interval(&pace).unwrap_or(4.0);
            let on = g.autorun.get("on").map(dcore::pyjson::truthy).unwrap_or(false);
            if on && now_wall - g.autorun_last_wall >= interval {
                let before = g.sim.actions.len();
                if let Err(err) = self.advance_locked(&mut g, None) {
                    g.autorun.insert("on".into(), json!(false));
                    let now = self.now();
                    g.note(&now, "error", &format!("Server auto step stopped: {}", err.with_kind()), vec![]);
                    drop(g);
                    self.mark_dirty();
                    return Err(err);
                }
                g.autorun_steps += 1;
                g.autorun_last_wall = now_wall;
                let records: Vec<Value> = g.sim.actions[before.min(g.sim.actions.len())..].to_vec();
                let now = self.now();
                for record in records {
                    if record.get("action").and_then(Value::as_str) == Some("generator") {
                        let payoff = record.get("detail").and_then(|d| d.get("payoff")).and_then(Value::as_str);
                        if payoff.map(|p| QUIET_GENERATOR.contains(&p)).unwrap_or(false) {
                            continue;
                        }
                    }
                    let at = record.get("ts").cloned().unwrap_or(Value::Null);
                    g.note(&now, "trade", &describe_sim_action(&record), vec![("at", at)]);
                }
                stepped = 1;
            }
        }
        if stepped == 1 {
            self.mark_dirty();
            self.bump_tick();
        }
        self.upkeep_early();
        self.simlab_background_check(now_wall);
        self.outright_background_check(now_wall);
        self.upkeep_late();
        self.picker_beat();
        self.plan_beat();
        // a token entered on the other desk reaches this one; a day with no token is said once, not silently
        self.sync_shared_broker_files();
        self.warn_if_no_token();
        if let Err(e) = self.exit_guard_beat(now_wall) {
            log::error!("exit guard hand-off failed: {e}");
        }
        // fill tracking: SimLab's fills since the last beat go to the desk's database
        let fills = self.inner.lock().simlab.take_fills();
        if !fills.is_empty() {
            dcore::fills::record_or_log(&self.store.conn(), &fills);
        }
        // the risk view across desks: this desk's books for the other desk to read
        self.write_risk_snapshot(false);
        // a quiet instrument's last footprint bar is saved once its minute is over
        self.footprint.flush_closed(&misc::footprint::Stamp::aware(&self.now()), 5);
        let me = self.arc();
        let od: Arc<dyn OpeningDesk> = Arc::new(OpeningAdapter(me.clone()));
        if let Err(e) = self.opening_auto.tick(&od) {
            log::error!("opening model timer failed: {e}");
        }
        let ad: Arc<dyn AlgoDesk> = Arc::new(AlgoAdapter(me.clone()));
        if let Err(e) = self.algo_auto.tick(&ad) {
            log::error!("algo paper loop timer failed: {e}");
        }
        let getter_me = me.clone();
        self.option_minutes.tick(self.is_background(), &self.db_path, self.store.clone(), move || getter_me.history_feed());
        self.credit_shadow.tick(self.store.clone(), self.credit_lock.clone(), true, self.is_background());
        if self.history_auto.load(Ordering::SeqCst) {
            if let Err(e) = self.history_housekeeping(None) {
                log::error!("history housekeeping failed: {e}");
            }
        }
        if let Err(e) = self.own_daily_bar() {
            log::error!("daily bar after the close failed: {e}");
        }
        if let Err(e) = self.record_track_forecast() {
            log::error!("track record: saving today's forecasts failed: {e}");
        }
        Ok(stepped)
    }

    /// After the close, add today's Nifty bar to the stored history (the broker's figures, else the desk's own
    /// full-session ticks). Retried every 5 minutes until one is saved; never replaces an imported bar.
    pub fn own_daily_bar(&self) -> Result<(), String> {
        if self.memory_db() {
            return Ok(());
        }
        let now = self.now();
        let today = now.date_naive();
        {
            let g = self.inner.lock();
            if g.own_bar_day == Some(today) || !is_operating_day(today, &Holidays::new()) {
                return Ok(());
            }
        }
        let (_, close_dt) = session_bounds(today, &self.cfg);
        if now < close_dt + Duration::minutes(self.cfg.eod_capture_delay_minutes) {
            return Ok(());
        }
        let wall = (self.wall)();
        let feed = {
            let mut g = self.inner.lock();
            if wall - g.own_bar_try < 300.0 {
                return Ok(());
            }
            g.own_bar_try = wall;
            g.live_feed.clone()
        };
        let mut bar = None;
        if let Some(feed) = feed {
            match feed.fetch_day_bar() {
                Ok(b) => bar = b,
                Err(err) => log::warn!("daily bar: the broker's day figures failed: {}", err.message()),
            }
        }
        let store = self.fresh_store()?;
        let existing: Option<Option<String>> = store
            .conn()
            .query_row("SELECT source FROM daily_bars WHERE day = ?", [date_iso(today)], |r| r.get(0))
            .map(Some)
            .or_else(|e| if matches!(e, rusqlite::Error::QueryReturnedNoRows) { Ok(None) } else { Err(e.to_string()) })?;
        let mut done = false;
        if let Some(src) = existing.filter(|s| !matches!(s.as_deref(), Some("own") | Some("broker"))) {
            let _ = src;
            done = true;
        } else if let Some(b) = bar {
            let ob = OfficialBar { open: b.open, high: b.high, low: b.low, close: b.close, vix_close: if b.vix_close.is_finite() { Some(b.vix_close) } else { None } };
            if store.save_official_bar(today, &ob, "broker").map_err(|e| e.to_string())? {
                done = true;
                log::info!("daily bar for {} from the broker: close {:.2}", date_iso(today), b.close);
            }
        } else if store.build_daily_bar(today, "own", Some(20.0)).map_err(|e| e.to_string())?.is_some() {
            done = true;
        }
        if done {
            self.inner.lock().own_bar_day = Some(today);
        }
        Ok(())
    }

    /// After the close, save what the models say for the track record, once a day.
    pub fn record_track_forecast(&self) -> Result<(), String> {
        if self.memory_db() {
            return Ok(());
        }
        let now = self.now();
        let today = now.date_naive();
        if self.inner.lock().track_day == Some(today) || !is_operating_day(today, &Holidays::new()) {
            return Ok(());
        }
        let (_, close_dt) = session_bounds(today, &self.cfg);
        if now < close_dt + Duration::minutes(self.cfg.eod_capture_delay_minutes + 1) {
            return Ok(());
        }
        let wall = (self.wall)();
        {
            let mut g = self.inner.lock();
            if wall - g.track_try < 120.0 {
                return Ok(());
            }
            g.track_try = wall;
        }
        let store = self.fresh_store()?;
        tr::ensure_schema(&store.conn()).map_err(|e| e.to_string())?;
        let bars = self.stored_bars_before(&store, today + Duration::days(1)).map_err(|e| e.to_string())?;
        let iso = date_iso(today);
        if bars.len() < 300 || bars[bars.len() - 1].day.get(..10) != Some(iso.as_str()) {
            return Ok(());
        }
        let saved: Option<String> = store
            .conn()
            .query_row("SELECT payload FROM model_forecasts WHERE day = ? AND source = 'live'", [&iso], |r| r.get(0))
            .map(Some)
            .or_else(|e| if matches!(e, rusqlite::Error::QueryReturnedNoRows) { Ok(None) } else { Err(e.to_string()) })?;
        let close = bars[bars.len() - 1].close;
        if let Some(s) = &saved {
            let v: Value = serde_json::from_str(s).map_err(|e| e.to_string())?;
            let prev = v.get("close").filter(|c| dcore::pyjson::truthy(c)).and_then(Value::as_f64).unwrap_or(0.0);
            if (prev - close).abs() < 0.01 {
                self.inner.lock().track_day = Some(today);
                return Ok(());
            }
        }
        let events = store.events_between(today - Duration::days(1), today + Duration::days(30), None).map_err(|e| e.to_string())?;
        let holidays = store.holidays().map_err(|e| e.to_string())?;
        let (payload, made_at) = tr::forecast_after_close(&bars, &self.cfg, &events, &holidays);
        if let Some(p) = payload.filter(dcore::pyjson::truthy) {
            tr::record(&store.conn(), &iso, "live", &made_at, &p, &tr::models_signature()).map_err(|e| e.to_string())?;
            let text = format!(
                "Track record: saved the models' forecasts for {}{}.",
                today.format("%d %b"),
                if saved.is_some() { " (again, the day bar changed)" } else { "" }
            );
            let mut g = self.inner.lock();
            g.track_day = Some(today);
            g.note(&now, "models", &text, vec![]);
        }
        self.refresh_calibration(&store)
    }

    /// Set the gap and fall range widening from the scored track record.
    pub(crate) fn refresh_calibration(&self, store: &TelemetryStore) -> Result<(), String> {
        let rows = tr::load(&store.conn()).map_err(|e| e.to_string())?;
        if rows.is_empty() {
            return Ok(());
        }
        let bars = daily_bars_of(store)?;
        let mut scored = tr::score_rows(&rows, &bars);
        let cal = tr::walk_forward(&mut scored);
        let (g, f) = (&cal["gap"], &cal["fall"]);
        let mut gd = Map::new();
        gd.insert("nights".into(), g["nights"].clone());
        gd.insert("through".into(), g["through"].clone());
        dcore::calibration::set_scale("gap", g["scale"].as_f64(), gd);
        let mut fd = Map::new();
        fd.insert("falls".into(), f["falls"].clone());
        dcore::calibration::set_scale("fall", f["scale"].as_f64(), fd);
        self.inner.lock().track_cache = None;
        Ok(())
    }

    /// Replay the past year for the track record in a low-priority background thread.
    pub fn start_track_replay_impl(&self) -> Option<std::thread::JoinHandle<()>> {
        if self.memory_db() {
            return None;
        }
        let me = self.arc();
        std::thread::Builder::new()
            .name("track-replay".into())
            .spawn(move || {
                // SAFETY: setpriority on this thread only (Linux: the tid names one thread).
                #[cfg(target_os = "linux")]
                unsafe {
                    let tid = libc::syscall(libc::SYS_gettid) as libc::id_t;
                    libc::setpriority(libc::PRIO_PROCESS, tid, 10);
                }
                {
                    let mut r = me.track_replay.lock();
                    if let Some(m) = r.as_object_mut() {
                        m.insert("state".into(), json!("running"));
                        m.insert("done".into(), json!(0));
                        m.insert("total".into(), json!(0));
                    }
                }
                let store = match me.fresh_store() {
                    Ok(s) => s,
                    Err(e) => {
                        log::error!("track record: replay failed: {e}");
                        set_obj(&me.track_replay, &[("state", json!("failed"))]);
                        return;
                    }
                };
                let stop_flag = me.track_stop.clone();
                let stop = move || stop_flag.load(Ordering::SeqCst);
                let rep = me.track_replay.clone();
                let progress = move |done: usize, total: usize| set_obj(&rep, &[("done", json!(done)), ("total", json!(total))]);
                match tr::replay(&store, &me.cfg, tr::REPLAY_DAYS, 0.05, Some(&stop), Some(&progress)) {
                    Ok(written) => {
                        if let Err(e) = me.refresh_calibration(&store) {
                            log::error!("track record: replay failed: {e}");
                            set_obj(&me.track_replay, &[("state", json!("failed"))]);
                            return;
                        }
                        set_obj(&me.track_replay, &[("state", json!("done")), ("written", json!(written))]);
                        if written > 0 {
                            log::info!("track record: replayed {written} past days");
                        }
                    }
                    Err(e) => {
                        log::error!("track record: replay failed: {e}");
                        set_obj(&me.track_replay, &[("state", json!("failed"))]);
                    }
                }
            })
            .ok()
    }

    pub fn track_record_page_impl(&self) -> Result<Value, DeskError> {
        let replay = self.track_replay.lock().clone();
        if self.memory_db() {
            return Ok(json!({"groups": [], "recent": [], "replay": replay, "note": "no database"}));
        }
        let store = self.fresh_store().map_err(db_err)?;
        tr::ensure_schema(&store.conn()).map_err(db_err)?;
        let key = {
            let conn = store.conn();
            let (n, last): (i64, Option<String>) =
                conn.query_row("SELECT COUNT(*), MAX(made_at) FROM model_forecasts", [], |r| Ok((r.get(0)?, r.get(1)?))).map_err(db_err)?;
            let (bn, bl): (i64, Option<String>) =
                conn.query_row("SELECT COUNT(*), MAX(day) FROM daily_bars", [], |r| Ok((r.get(0)?, r.get(1)?))).map_err(db_err)?;
            format!("{n}|{last:?}|{bn}|{bl:?}")
        };
        let cached = self.inner.lock().track_cache.clone();
        let card = match cached {
            Some((k, c)) if k == key => c,
            _ => {
                let rows = tr::load(&store.conn()).map_err(db_err)?;
                let bars = daily_bars_of(&store).map_err(db_err)?;
                let c = tr::scorecard(&rows, &bars, tr::training_cutoff().as_deref());
                self.inner.lock().track_cache = Some((key, c.clone()));
                c
            }
        };
        let mut out = match card {
            Value::Object(m) => m,
            _ => Map::new(),
        };
        out.insert("replay".into(), replay);
        out.insert("applied".into(), Value::Object(dcore::calibration::info()));
        Ok(Value::Object(out))
    }

    /// The desk's side of the exit guard: publish the open live positions, beat, take the watched list, and
    /// apply the exits the guard recorded.
    pub fn exit_guard_beat(&self, now_wall: f64) -> Result<(), String> {
        if self.memory_db() {
            return Ok(());
        }
        let now = self.now();
        let wall = (self.wall)();
        let mut g = self.inner.lock();
        if g.guard_conn.is_none() {
            g.guard_conn = Some(eg::connect(&self.db_path)?);
        }
        let book = g.simlab.guard_book();
        let mut conn = g.guard_conn.take().expect("connected above");
        let res = (|| -> Result<Vec<String>, String> {
            eg::publish_book(&mut conn, &book, &now)?;
            if now_wall - g.guard_beat_wall >= 5.0 || g.guard_beat_wall == 0.0 {
                eg::beat(&conn, eg::DESK, "running", None, &now, wall)?;
                g.guard_beat_wall = now_wall;
            }
            let watching = eg::guard_watching(&conn, eg::GUARD_FRESH_SECONDS, wall)?;
            let events = eg::pending_exits(&conn)?;
            let hb = eg::heartbeat(&conn, eg::GUARD, wall)?;
            let mut keys: Vec<&String> = watching.keys().collect();
            keys.sort();
            let status = hb.as_ref().and_then(|h| h.status.clone()).filter(|s| !s.is_empty()).unwrap_or_else(|| "not running".into());
            g.guard_info = json!({"running": hb.as_ref().map(|h| h.age <= eg::GUARD_FRESH_SECONDS).unwrap_or(false),
                                  "status": status, "watching": keys});
            g.simlab.guarded = watching.clone();
            let mut holder = None;
            if !book.is_empty() {
                let all = book.iter().all(|p| {
                    let tid = p["trade_id"].as_str().unwrap_or("");
                    watching.get(tid).copied() == p["version"].as_i64()
                });
                holder = Some(if all { "guard" } else { "desk" }.to_string());
            }
            let mut dirty = false;
            if holder.is_some() && holder != g.guard_holder {
                let text = if holder.as_deref() == Some("guard") {
                    format!("Exit guard is watching SL and target for {} live SimLab position(s), in its own process.", book.len())
                } else {
                    format!("Exit guard not watching every live position ({status}): the desk checks SL and target itself.")
                };
                g.note(&now, "simlab", &text, vec![]);
                dirty = true;
            }
            g.guard_holder = holder;
            let mut notices = vec![];
            for e in &events {
                let outcome = g.simlab.apply_guard_exit(e);
                eg::mark_applied(&conn, e["event_id"].as_i64().unwrap_or(0), &outcome, &now)?;
                let tid = e["trade_id"].as_str().unwrap_or("");
                let pos = g.simlab.positions.iter().find(|p| p.trade_id == tid);
                if let (true, Some(p)) = (outcome == "applied", pos) {
                    let at = e.get("at").and_then(Value::as_str).unwrap_or("");
                    let hhmm: String = at.chars().skip(11).take(5).collect();
                    let text = format!("SimLab {} ({}) closed by the exit guard: {} at {hhmm}.", p.trade_id, p.title, misc::util::py_str(e.get("note").unwrap_or(&Value::Null)));
                    let gd = g.simlab.position_pnl(p);
                    let (ptid, ptitle) = (p.trade_id.clone(), p.title.clone());
                    g.note(&now, "simlab", &text, vec![("gd", dcore::pyjson::fnum(gd))]);
                    notices.push(
                        dcore::tgfmt::Card::new(
                            dcore::tgfmt::dot(gd),
                            &format!("{} · SimLab {} closed", dcore::tgfmt::b(&dcore::tgfmt::rs_signed(gd)), dcore::tgfmt::esc(&ptid)),
                        )
                        .text(&format!("{} · {}", ptitle, misc::util::py_str(e.get("note").unwrap_or(&Value::Null))))
                        .foot(&hhmm)
                        .foot("Exit guard")
                        .html(),
                    );
                } else {
                    let text = format!("Exit guard's exit of {} not applied: {outcome}.", misc::util::py_str(&e["trade_id"]));
                    g.note(&now, "simlab", &text, vec![]);
                }
                dirty = true;
            }
            if dirty {
                self.dirty.store(true, Ordering::SeqCst);
            }
            Ok(notices)
        })();
        g.guard_conn = Some(conn);
        drop(g);
        for text in res? {
            self.notify_text("trades", &text, None, None);
        }
        Ok(())
    }

    /// SimLab in live paper mode: keep checking GTT triggers and SL/target against live prices in market hours.
    fn simlab_background_check(&self, now_wall: f64) {
        let (open_before, pending_before): (HashSet<String>, HashSet<String>);
        {
            let g = self.inner.lock();
            let lab = &g.simlab;
            let busy = lab.positions.iter().any(|p| p.status() == "open") || lab.gtts.iter().any(|t| t.status == "pending");
            if !(lab.live_mode && g.live_feed.is_some() && busy) {
                return;
            }
            if now_wall - g.simlab_last_wall < LIVE_CHAIN_TTL_SECONDS {
                return;
            }
        }
        let now = self.now();
        // to 15:45: after the close of orders the trades only take over the prices
        if !dcore::clock::prices_moving(&now, &self.cfg, &Holidays::new()) {
            return;
        }
        self.take_hours();
        {
            let mut g = self.inner.lock();
            g.simlab_last_wall = now_wall;
            open_before = g.simlab.positions.iter().filter(|p| p.status() == "open").map(|p| p.trade_id.clone()).collect();
            pending_before = g.simlab.gtts.iter().filter(|t| t.status == "pending").map(|t| t.gtt_id.clone()).collect();
        }
        let frame = match self.ensure_live_frame_for_simlab() {
            Ok(f) => f,
            Err(err) => {
                let mut g = self.inner.lock();
                let msg = format!("SimLab live check failed: {err}");
                if msg != g.simlab_last_error {
                    g.simlab_last_error = msg.clone();
                    g.note(&now, "error", &msg, vec![]);
                    drop(g);
                    self.mark_dirty();
                }
                return;
            }
        };
        let mut g = self.inner.lock();
        g.simlab_last_error.clear();
        if let Some(f) = g.live_feed.clone() {
            watch_simlab_open_legs(&g, &*f);
        }
        if let Err(e) = g.simlab.sync_live_frame(frame, Some(&self.cfg)) {
            log::error!("SimLab live check: {e}");
            return;
        }
        let mut notes: Vec<(String, Option<f64>)> = vec![];
        for t in &g.simlab.gtts {
            if pending_before.contains(&t.gtt_id) && t.status == "triggered" {
                let spot = quant::util::fmt_f(t.triggered_spot.unwrap_or(f64::NAN), 0, false, true);
                notes.push((format!("SimLab GTT triggered: {} at spot {spot}, opened {}.", t.title, t.trade_id.as_deref().unwrap_or("None")), None));
            }
            if pending_before.contains(&t.gtt_id) && t.status == "cancelled" {
                if let Some(why) = &t.note {
                    notes.push((format!("SimLab GTT {} triggered but did not trade: {why}.", t.title), None));
                }
            }
        }
        for p in &g.simlab.positions {
            if open_before.contains(&p.trade_id) && p.status() == "exited" {
                notes.push((format!("SimLab {} ({}) closed: {}.", p.trade_id, p.title, p.sl_note), Some(g.simlab.position_pnl(p))));
            }
        }
        for (text, gd) in notes {
            let extra = match gd {
                Some(x) => vec![("gd", dcore::pyjson::fnum(x))],
                None => vec![],
            };
            g.note(&now, "simlab", &text, extra);
        }
        drop(g);
        self.mark_dirty();
    }

    pub fn models_page_impl(&self) -> Result<Value, DeskError> {
        let now = self.now();
        let (frame, practice_bars, guard, mut spot, mut vix) = {
            let g = self.inner.lock();
            let lab = &g.simlab;
            let frame = if lab.live_mode && lab.last_live_frame.is_some() { lab.last_live_frame.clone() } else { g.live_frame.clone() };
            let spot = if lab.live_mode { lab.sim_spot } else { frame.as_ref().map(|f| f.spot).unwrap_or(f64::NAN) };
            let vix = if lab.live_mode { lab.sim_vix } else { frame.as_ref().map(|f| f.vix).unwrap_or(f64::NAN) };
            (frame, g.daily_bars.clone(), g.guard_info.clone(), spot, vix)
        };
        let (mut iv, mut expiry) = (None, None);
        if let Some(f) = &frame {
            match quant::pricing::price_chain_arc(f.clone(), &self.cfg, Some(now), "black-76") {
                Ok(priced) => {
                    if let Some(e) = priced.expiries().into_iter().find(|e| priced.taus.get(e).copied().unwrap_or(0.0) > 0.0) {
                        expiry = Some(e);
                        iv = Some(quant::pricing::atm_iv(&priced, e));
                    }
                }
                Err(e) => log::error!("models page: pricing the live chain failed: {e}"),
            }
        }
        let (mut events, mut holidays, mut bars): (Vec<dcore::Event>, Holidays, Arc<Vec<Bar>>) = (vec![], Holidays::new(), Arc::new(vec![]));
        let mut source = "practice";
        if !self.memory_db() {
            let store = self.fresh_store().map_err(db_err)?;
            let d = now.date_naive();
            events = store.events_between(d - Duration::days(1), d + Duration::days(30), None).map_err(db_err)?;
            holidays = store.holidays().map_err(db_err)?;
            let after_close = now >= session_bounds(d, &self.cfg).1;
            bars = self.stored_bars_before(&store, d + Duration::days(if after_close { 1 } else { 0 }))?;
        }
        if bars.len() >= 60 {
            source = "stored";
        } else {
            bars = practice_bars;
        }
        if !finite(spot) && !bars.is_empty() {
            let last = &bars[bars.len() - 1];
            spot = last.close;
            vix = last.vix_close.filter(|v| *v != 0.0).unwrap_or(f64::NAN);
        }
        let market = market_now(&bars, spot, vix, &now, &events, iv, expiry, &self.cfg, &holidays, true);
        let (positions, live) = {
            let g = self.inner.lock();
            (position_insights(&LabAdapter(&g.simlab), &market, &now, &self.cfg), g.simlab.live_mode)
        };
        let market: Map<String, Value> = market.as_object().map(|m| m.iter().filter(|(k, _)| !k.starts_with('_')).map(|(k, v)| (k.clone(), v.clone())).collect()).unwrap_or_default();
        Ok(json!({"models": model_cards(), "market": market, "positions": positions, "simlab_live": live,
                  "runtime": runtime_map(guard.get("status").and_then(Value::as_str)), "exit_guard": guard,
                  "history": {"days": bars.len(), "source": source,
                              "first": bars.first().map(|b| json!(b.day)).unwrap_or(Value::Null),
                              "last": bars.last().map(|b| json!(b.day)).unwrap_or(Value::Null)}}))
    }

    /// The logged-in INDstocks feed for 5-minute candles, or None.
    pub fn history_feed(&self) -> Option<Arc<dyn BrokerGet + Send + Sync>> {
        if let Some(f) = self.history_feed_override.lock().clone() {
            return Some(f);
        }
        let feed = self.inner.lock().live_feed.clone()?;
        if feed.name() != "indstocks" {
            return None;
        }
        let get = feed.broker_get()?;
        match feed.is_token_expired() {
            Some(false) => Some(get),
            _ => None,
        }
    }
}

fn set_obj(m: &parking_lot::Mutex<Value>, kv: &[(&str, Value)]) {
    let mut g = m.lock();
    if let Some(o) = g.as_object_mut() {
        for (k, v) in kv {
            o.insert((*k).into(), v.clone());
        }
    }
}

/// `store.daily_bars()` as the models read them.
pub fn daily_bars_of(store: &TelemetryStore) -> Result<Vec<Bar>, String> {
    Ok(store
        .daily_bars(None, None)
        .map_err(|e| e.to_string())?
        .into_iter()
        .map(|b| Bar {
            day: b.day,
            open: b.open.unwrap_or(f64::NAN),
            high: b.high.unwrap_or(f64::NAN),
            low: b.low.unwrap_or(f64::NAN),
            close: b.close.unwrap_or(f64::NAN),
            vix_close: b.vix_close,
            source: b.source.unwrap_or_default(),
        })
        .collect())
}

#[allow(dead_code)]
fn _leg_open(s: LegStatus) -> bool {
    s == LegStatus::Open
}
