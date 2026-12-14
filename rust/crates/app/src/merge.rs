//! Export and import of paper trades (`feeds::desk_merge`) on the desk.

use std::path::PathBuf;

use dcore::Dt;
use feeds::desk_merge::MergeDesk;
use serde_json::Value;
use store::telemetry::TelemetryStore;

use crate::state::DeskState;

/// The desk as export/import see it. The simulator's positions have no JSON form in the Rust simulator yet, so
/// the running desk exports its trade store only, and positions in an import are refused (the trade history
/// rows still come in).
pub struct MergeView<'a>(pub &'a DeskState);

impl MergeDesk for MergeView<'_> {
    fn has_sim(&self) -> bool {
        true
    }
    fn sim_json(&self) -> Option<Value> {
        None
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
    fn add_position(&mut self, id: &str, _position: Value) -> Result<(), String> {
        Err(format!("position {id}: importing open positions is not supported by this desk yet"))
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
