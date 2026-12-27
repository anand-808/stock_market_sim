//! What keeps the desk going by itself: the market calendar, the time without prices, the daily login and the warnings
//! about it. One beat of it runs with the desk's own ([`DeskState::upkeep_early`], [`DeskState::upkeep_late`]); the page
//! reads and changes it under `/data/upkeep/`.

use std::sync::atomic::Ordering;

use chrono::{Duration, NaiveDate};
use dcore::clock::{date_iso, Dt};
use dcore::{calendar, gaps};
use serde_json::{json, Value};
use server::DeskError;

use crate::state::DeskState;

#[derive(Default)]
pub(crate) struct Upkeep {
    pub lab: Option<crate::catch_up::Pending>,
    pub lab_marked: Option<Dt>,
    alive: Option<Dt>,
    recorded: Option<Dt>,
    asked_hours: Option<NaiveDate>,
    /// when a missing token was last told, until it works
    pub warned: Option<Dt>,
    /// the index's first price of the day, and whether it has moved since
    pub moved: Option<(NaiveDate, f64, bool)>,
    pub other_misses: u32,
    pub server1: crate::auto_login::Server1Watch,
}

/// The page lists this many days ahead.
const DAYS_AHEAD: i64 = 400;
/// Days before a special session without hours at which the desk asks for them.
const ASK_BEFORE: [i64; 3] = [7, 2, 1];

fn sleeping() -> bool {
    // the golden sessions were recorded from the Python desk, which had none of this
    opening::algo_live::PYTHON_SIZING.load(Ordering::Relaxed)
}

impl DeskState {
    /// Before the beat's checks: the calendar as it is now, the sign of life, and the time that was missed.
    pub(crate) fn upkeep_early(&self) {
        calendar::refresh();
        if sleeping() || self.memory_db() {
            return;
        }
        let now = self.now();
        let due = {
            let mut u = self.upkeep.lock();
            let due = u.alive.is_none_or(|t| now - t >= Duration::seconds(60) || t > now);
            if due {
                u.alive = Some(now);
            }
            due
        };
        if due {
            if let Err(e) = gaps::alive(&self.store.conn(), now.timestamp()) {
                log::error!("the sign of life was not saved: {e}");
            }
        }
        self.lab_look_back();
    }

    /// After the beat's checks.
    pub(crate) fn upkeep_late(&self) {
        if sleeping() || self.memory_db() {
            return;
        }
        self.lab_looked();
        self.record_special();
        self.ask_for_hours();
        self.watch_server1();
        self.note_moves();
    }

    /// A short special session is recorded like any other day, though no page may be open and no algo step runs.
    fn record_special(&self) {
        let now = self.now();
        if !calendar::watching(&now, &self.cfg) || self.active_feed().is_none() {
            return;
        }
        {
            let mut u = self.upkeep.lock();
            if u.recorded.is_some_and(|t| now - t < Duration::seconds(60) && t <= now) {
                return;
            }
            u.recorded = Some(now);
        }
        match (self.ensure_live_frame_for_simlab(), self.fresh_store()) {
            (Ok(f), Ok(store)) => {
                self.record_live(&f, &store);
            }
            (Err(e), _) => log::warn!("special session: no chain to record: {e}"),
            (_, Err(e)) => log::warn!("special session: {e}"),
        }
    }

    /// A Muhurat day whose hours nobody entered would be a closed day for the desk: it asks for them in time.
    fn ask_for_hours(&self) {
        let now = self.now();
        let today = now.date_naive();
        if Self::is_engine() || now.time() < chrono::NaiveTime::from_hms_opt(9, 0, 0).expect("a time") {
            return;
        }
        if std::mem::replace(&mut self.upkeep.lock().asked_hours, Some(today)) == Some(today) {
            return;
        }
        let Some(cal) = calendar::current() else { return };
        for (d, x) in cal.ahead(today) {
            let left = (d - today).num_days();
            if !(x.pending() && ASK_BEFORE.contains(&left)) {
                continue;
            }
            let key = format!("hours-{}-{left}", date_iso(d));
            {
                let c = self.store.conn();
                if gaps::marked(&c, &key).ok().flatten().is_some() || gaps::mark(&c, &key, now.timestamp()).is_err() {
                    continue;
                }
            }
            let when = d.format("%a %-d %b").to_string();
            let text = format!("Muhurat trading on {when}: the desk doesn't know its hours yet. Enter them in Settings, Market days, once NSE has said them. Without them the desk treats the day as closed.");
            self.inner.lock().note(&now, "algo", &text, vec![]);
            let card = dcore::tgfmt::Card::new("🗓", &dcore::tgfmt::b(&format!("Muhurat trading on {when}"))).text("The desk doesn't know its hours yet. Enter them in Settings, Market days, once NSE has said them.").text("Without them the desk treats the day as closed.").html();
            self.notify_text("alerts", &card, Some(&key), None);
        }
    }

    /// GET (`body` None) and POST /data/upkeep/...
    pub fn upkeep_impl(&self, what: &str, body: Option<&Value>) -> Result<Value, DeskError> {
        match (what, body) {
            ("days", None) => Ok(self.days_view()),
            ("days", Some(b)) => {
                let remove = b.get("remove").is_some_and(dcore::pyjson::truthy);
                calendar::save(b, remove).map_err(DeskError::bad)?;
                Ok(self.days_view())
            }
            ("login", None) => Ok(self.login_view()),
            ("login", Some(b)) => self.login_action(b, &*crate::auto_login::real_http()),
            ("real", None) => self.real_view(),
            #[cfg(unix)]
            ("backup", None) => Ok(self.backup_view()),
            #[cfg(unix)]
            ("backup", Some(b)) => self.backup_action(b),
            #[cfg(not(unix))]
            ("backup", _) => Ok(json!({"on": false})),
            ("gaps", None) => Ok(json!({"reports": self.gaps_everywhere(30)?})),
            ("gaps_here", None) => Ok(json!({"reports": self.gaps_here(30)?})),
            _ => Err(DeskError::bad("no such page")),
        }
    }

    fn days_view(&self) -> Value {
        let now = self.now();
        let mut v = calendar::view(now.date_naive(), &self.cfg, DAYS_AHEAD);
        v["next_open"] = json!(dcore::clock::dt_iso_seconds(&calendar::next_session(&now, &self.cfg, &self.holidays())));
        v
    }
}

/// The main desk's round, once a minute on a thread of its own (it asks the other desks, which may be slow).
pub fn start_rounds(desk: &std::sync::Arc<DeskState>) {
    let me = std::sync::Arc::downgrade(desk);
    let run = move || loop {
        for _ in 0..60 {
            std::thread::sleep(std::time::Duration::from_secs(1));
            if me.upgrade().is_none_or(|d| d.closed.load(Ordering::SeqCst)) {
                return;
            }
        }
        if let Some(d) = me.upgrade() {
            d.login_round(&*crate::auto_login::real_http());
            // twice when a position is not there any more: its stop is taken back once that is certain
            for _ in 0..2 {
                if let Err(e) = d.real_round() {
                    log::warn!("real trades: {e}");
                    break;
                }
                if !d.real_doubt() {
                    break;
                }
                std::thread::sleep(std::time::Duration::from_secs(5));
            }
            d.check_other_servers();
            if let Err(e) = d.tell_gaps() {
                log::error!("the time without prices was not told: {e}");
            }
        }
    };
    if let Err(e) = std::thread::Builder::new().name("upkeep".into()).spawn(run) {
        log::error!("upkeep: {e}");
    }
}
