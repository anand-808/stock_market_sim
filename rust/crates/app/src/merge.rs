//! Export and import of paper trades (`feeds::desk_merge`) on the desk.

use std::path::PathBuf;

use dcore::Dt;
use feeds::desk_merge::MergeDesk;
use serde_json::Value;
use sim::simulator::Position;
use store::persist::{from_value, to_value};
use store::telemetry::TelemetryStore;

use crate::state::DeskState;

/// The desk as export/import see it. Python pickles the simulator; here the running simulator travels the way
/// the saved session holds it (`store::persist`: every field, floats exact), so an export from this desk, and
/// the session files it carries, bring their positions back on import. Python pickles cannot be read and are
/// reported as unreadable.
pub struct MergeView<'a>(pub &'a DeskState);

impl MergeDesk for MergeView<'_> {
    fn has_sim(&self) -> bool {
        true
    }
    fn sim_json(&self) -> Option<Value> {
        let g = self.0.inner.lock();
        match to_value(&g.sim) {
            Ok(v) => Some(v),
            Err(e) => {
                log::error!("could not write the simulator for the export: {e}");
                None
            }
        }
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
        let pos: Position = from_value(&position).map_err(|e| format!("position {id}: {e}"))?;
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
