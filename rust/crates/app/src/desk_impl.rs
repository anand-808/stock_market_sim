//! `impl server::Desk for DeskState`: the HTTP server's view of the desk.

use std::path::{Path, PathBuf};
use std::sync::atomic::Ordering;
use std::time::Duration;

use chrono::NaiveDate;
use dcore::{Dt, Settings};
use feeds::session_store::{restore_session, save_session, SESSION_ATTRS};
use serde_json::{json, Value};
use server::pystd::Query;
use server::{Desk, DeskError, DeskResult};

use crate::helpers::db_err;
use crate::session::SessionView;
use crate::state::DeskState;

/// SESSION_ATTRS without "watched" (the server's list).
pub fn server_session_attrs() -> Vec<&'static str> {
    SESSION_ATTRS.iter().copied().filter(|a| *a != "watched").collect()
}

impl Desk for DeskState {
    fn broker_status(&self) -> DeskResult {
        Ok(self.broker_status_view())
    }
    fn groww_status(&self) -> DeskResult {
        Ok(self.groww_status_view())
    }
    fn simlab_state(&self, source_mode: Option<&str>) -> DeskResult {
        self.simlab_state_impl(source_mode)
    }
    fn autorun_status(&self, since: Option<i64>) -> DeskResult {
        Ok(self.autorun_status_impl(since))
    }
    fn search(&self, q: &str, limit: i64) -> DeskResult {
        self.search_impl(q, limit)
    }
    fn simlab_index_strip(&self) -> DeskResult {
        self.simlab_index_strip_impl()
    }
    fn lookup_quote(&self, code: &str) -> DeskResult {
        self.order_quote(code)
    }
    fn seed(&self) -> i64 {
        self.inner.lock().seed
    }
    fn reset(&self, seed: i64) -> Result<(), DeskError> {
        self.reset_market(seed, None, None)
    }
    fn advance(&self) -> Result<(), DeskError> {
        self.advance_market(None)
    }
    fn synthetic_view(&self) -> DeskResult {
        self.synthetic_view_with(None, None, None, json!(1.0), json!(1.0), json!(1), None, None, None, None)
    }
    fn models_page(&self) -> DeskResult {
        self.models_page_impl()
    }
    fn track_record_page(&self) -> DeskResult {
        self.track_record_page_impl()
    }
    fn cfg(&self) -> &Settings {
        &self.cfg
    }
    fn stored_view(&self, at: Option<Dt>) -> DeskResult {
        self.stored_view_with(at, None, None, None, json!(1.0), json!(1.0), None, None, None)
    }
    fn notify_status(&self) -> DeskResult {
        Ok(self.notify_status_impl())
    }
    fn captures(&self, day: Option<NaiveDate>) -> DeskResult {
        self.captures_impl(day)
    }
    fn opening_runs(&self) -> DeskResult {
        self.opening_runs_impl()
    }
    fn chart_data(&self, days: i64, rule: Option<&str>) -> DeskResult {
        self.chart_data_impl(days, rule)
    }
    fn instrument_chart(&self, query: &Query) -> DeskResult {
        self.instrument_chart_impl(query)
    }
    fn fno_stocks(&self) -> DeskResult {
        self.fno_stocks_impl()
    }
    fn stock_chart(&self, query: &Query) -> DeskResult {
        self.stock_chart_impl(query)
    }
    fn stock_chain(&self, query: &Query) -> DeskResult {
        self.stock_chain_impl(query)
    }
    fn index_map(&self, query: &Query) -> DeskResult {
        self.index_map_impl(query)
    }
    fn recorder(&self, what: &str, query: &Query) -> DeskResult {
        self.recorder_impl(what, query)
    }
    fn model_cards(&self, what: &str, query: &Query) -> DeskResult {
        self.model_cards_impl(what, query)
    }
    fn main_algo(&self) -> DeskResult {
        self.main_algo_impl()
    }
    fn main_algo_action(&self, req: &Value) -> DeskResult {
        self.main_algo_action_impl(req)
    }
    fn main_feed(&self, query: &Query) -> DeskResult {
        self.main_feed_impl(query)
    }
    fn algo_view(&self) -> DeskResult {
        self.algo_view_impl()
    }
    fn stock_picks(&self, refresh: bool) -> DeskResult {
        self.stock_picks_impl(refresh)
    }
    fn stock_picks_action(&self, req: &Value) -> DeskResult {
        self.stock_picks_action_impl(req)
    }
    fn portfolio_risk(&self) -> DeskResult {
        self.portfolio_risk_impl()
    }
    fn master_manager(&self) -> DeskResult {
        Ok(opening::master_watch::view(&self.shared_dir()))
    }
    fn day_rules_save(&self, req: &Value) -> DeskResult {
        self.day_rules_save_impl(req)
    }
    fn upkeep(&self, what: &str, body: Option<&Value>) -> DeskResult {
        self.upkeep_impl(what, body)
    }
    fn journal(&self, days: i64, stocks: bool) -> DeskResult {
        self.journal_impl(days, stocks)
    }
    fn algo_report(&self, sim_id: &str) -> DeskResult {
        self.algo_report_impl(sim_id)
    }
    fn footprint_view(&self, query: &Query) -> DeskResult {
        self.footprint_view_impl(query)
    }
    fn health(&self) -> DeskResult {
        Ok(self.health_impl())
    }
    fn widget_status(&self) -> Result<server::widget::WidgetStatus, DeskError> {
        let now = self.now();
        let holidays = self.store.holidays().map_err(|e| DeskError::internal("StoreError", e.to_string()))?;
        Ok(server::widget::WidgetStatus {
            market_open: dcore::clock::in_session(&now, &self.cfg, &holidays),
            desk_running: self.is_background(),
            // the Main algo's book where it runs, else every book of every index added up
            fno: match self.main_totals() {
                Some((total, today, open_positions, closed_today)) => {
                    Some(server::widget::FnoSummary { total_pnl: total.round() as i64, today_pnl: today.round() as i64, open_positions, closed_today })
                }
                None => self.fno_everywhere().map(|t| server::widget::FnoSummary {
                    total_pnl: (t.booked_pnl + t.open_pnl).round() as i64,
                    today_pnl: t.today_pnl.round() as i64,
                    open_positions: t.open,
                    closed_today: t.closed_today,
                }),
            },
            updated_at: dcore::clock::dt_iso_seconds(&now),
        })
    }
    fn export_bundle(&self, source: &str) -> DeskResult {
        let view = crate::merge::MergeView(self);
        feeds::desk_merge::export_bundle(&view, source).map_err(DeskError::bad)
    }
    fn trade_history(&self, limit: i64) -> DeskResult {
        self.trade_history_impl(limit)
    }
    fn coverage(&self, start: Option<NaiveDate>, end: Option<NaiveDate>) -> DeskResult {
        self.coverage_impl(start, end)
    }
    fn view(&self, req: &Value) -> DeskResult {
        self.view_impl(req)
    }
    fn configure_broker(&self, req: &Value) -> DeskResult {
        self.configure_broker_impl(req)
    }
    fn groww_action(&self, req: &Value) -> DeskResult {
        self.groww_action_impl(req)
    }
    fn simlab_action(&self, req: &Value) -> DeskResult {
        self.simlab_action_impl(req)
    }
    fn autorun_action(&self, req: &Value) -> DeskResult {
        self.autorun_action_impl(req)
    }
    fn watch_action(&self, req: &Value) -> DeskResult {
        self.watch_action_impl(req)
    }
    fn notify_action(&self, req: &Value) -> DeskResult {
        self.notify_action_impl(req)
    }
    fn opening_action(&self, req: &Value) -> DeskResult {
        self.opening_action_impl(req)
    }
    fn algo_action(&self, req: &Value) -> DeskResult {
        self.algo_action_impl(req)
    }
    fn import_bundle(&self, bundle: &Value, prefix: &Value) -> DeskResult {
        let prefix = match prefix {
            Value::String(s) if !s.is_empty() => s.clone(),
            v if dcore::pyjson::truthy(v) => misc::util::py_str(v),
            _ => "P-".to_string(),
        };
        let mut view = crate::merge::MergeView(self);
        feeds::desk_merge::import_bundle(&mut view, bundle, &prefix).map_err(DeskError::bad)
    }
    fn history_action(&self, req: &Value, offline: bool) -> DeskResult {
        self.history_action_impl(req, offline)
    }
    fn fill_demo(&self, days: i64) -> DeskResult {
        self.fill_demo_impl(days, None)
    }
    fn stream_snapshot(&self) -> DeskResult {
        self.stream_snapshot_impl()
    }
    fn wait_tick(&self, timeout: Duration) {
        let mut t = self.tick.lock();
        if t.1 {
            return;
        }
        let _ = self.tick_cv.wait_for(&mut t, timeout);
    }
    fn is_closed(&self) -> bool {
        self.closed.load(Ordering::SeqCst)
    }
    fn is_dirty(&self) -> bool {
        self.dirty.load(Ordering::SeqCst)
    }
    fn set_dirty(&self, dirty: bool) {
        self.dirty.store(dirty, Ordering::SeqCst);
    }
    fn set_background(&self, on: bool) {
        self.background.store(on, Ordering::SeqCst);
    }
    fn background_tick(&self) -> Result<i64, DeskError> {
        self.background_tick_at(None)
    }
    fn save_session(&self, path: &Path) -> bool {
        save_session(&SessionView(self), path, &server_session_attrs(), &[])
    }
    fn close(&self) {
        self.close_impl()
    }
    fn has_notifier(&self) -> bool {
        self.notifier.lock().is_some()
    }
    fn notify(&self, category: &str, text: &str, key: Option<&str>, cooldown: Option<f64>) {
        self.notify_text(category, text, key, cooldown)
    }
    fn login_alert(&self, text: &str) {
        if let Some(n) = self.notifier.lock().clone() {
            n.notify_always(text);
        }
    }
    fn db_path(&self) -> Option<PathBuf> {
        if self.memory_db() {
            None
        } else {
            Some(PathBuf::from(&self.db_path))
        }
    }
    fn set_history_auto(&self, on: bool) {
        self.history_auto.store(on, Ordering::SeqCst);
    }
    fn seed_trained(&self) -> Result<(i64, i64, i64), DeskError> {
        let store = self.fresh_store().map_err(db_err)?;
        let added = store::trained_seed::seed_daily_bars(&store).map_err(db_err)?;
        let (events, cues) = store::trained_seed::seed_events_and_cues(&store).map_err(db_err)?;
        Ok((added as i64, events, cues as i64))
    }
    fn start_track_replay(&self) {
        let _ = self.start_track_replay_impl();
    }
    fn set_session_path(&self, path: Option<PathBuf>) {
        *self.session_path.lock() = path;
    }
    fn restore_session(&self, path: &Path, check: &dyn Fn(&Self) -> Result<(), String>) -> bool {
        let mut view = SessionView(self);
        let wrapped = |v: &mut SessionView| check(v.0);
        restore_session(&mut view, path, &server_session_attrs(), &[], Some(&wrapped))
    }
    fn simlab_check(&self) -> Result<(), DeskError> {
        let _ = self.inner.lock().simlab.state();
        Ok(())
    }
    fn restore_summary(&self) -> String {
        let g = self.inner.lock();
        let on = g.autorun.get("on").map(dcore::pyjson::truthy).unwrap_or(false);
        format!("market clock {}, server auto step {}", g.clock.format("%Y-%m-%d %H:%M"), if on { "on" } else { "off" })
    }
}
