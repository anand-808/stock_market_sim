//! Step 13: exit manager (exits.py).
//!
//! Changes SL and target during a trade, rules only. At each cycle it returns the actions for one position: a
//! tighter SL, a exit, a flag or an alert; the simulator applies them through its guardrails. Selling trades
//! go through time rules, profit lock, event rules, VIX and chain rules and the fall rule (with a
//! fall-response table); bought trades go through the step 20 rules (`evaluate_buyer_exits`). SL is only ever
//! tightened here.

use crate::buyer::{evaluate_buyer_exits, Action, MarkView, PositionView};
use crate::strategies::INVERSE;
use chrono::{Duration, NaiveDate};
use dcore::clock::{combine, session_bounds, total_seconds, Dt, Holidays};
use dcore::config::Settings;
use dcore::model::{finite, Event, Kind};
use dcore::num::{py_max, py_sum};
use quant::fall_response::{band_of, FallResponse, FallResponseTable, FallRules};
use quant::pricing::PricedChain;
use std::collections::BTreeMap;
use std::sync::Arc;

pub const EVENT_ACTIONS: [&str; 3] = ["tighten", "exit", "hedge"];

#[derive(Clone, Debug, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct ExitManagerRules {
    // Time rules
    /// within this many days of expiry ...
    pub tighten_days: f64,
    /// ... the SL keeps this share of its distance from cost
    pub tighten_keep: f64,
    /// exit this long before the close on expiry day
    pub exit_before_close_minutes: i64,
    /// move SL to cost once this share of the premium has decayed
    pub cost_after_decay: f64,
    // Profit lock
    pub lock_at: f64,
    pub lock_keep: f64,
    // Event rules
    pub event_window_hours: f64,
    pub min_event_importance: i64,
    pub event_action: String,
    pub event_keep: f64,
    // Volatility and chain rules
    pub vix_tighten_points: f64,
    pub vix_exit_points: f64,
    pub vix_keep: f64,
    /// "exit", "tighten" or "off"
    pub wall_break: String,
}

impl Default for ExitManagerRules {
    fn default() -> Self {
        ExitManagerRules {
            tighten_days: 1.0,
            tighten_keep: 0.5,
            exit_before_close_minutes: 45,
            cost_after_decay: 0.5,
            lock_at: 0.5,
            lock_keep: 0.5,
            event_window_hours: 24.0,
            min_event_importance: 3,
            event_action: "tighten".into(),
            event_keep: 0.5,
            vix_tighten_points: 2.0,
            vix_exit_points: 4.0,
            vix_keep: 0.5,
            wall_break: "exit".into(),
        }
    }
}

impl ExitManagerRules {
    /// `ExitManagerRules(**v)`: missing keys keep their defaults; the checks of `validated` apply.
    pub fn from_json(v: &serde_json::Value) -> Result<ExitManagerRules, String> {
        let d = ExitManagerRules::default();
        let fl = |k: &str, x: f64| v.get(k).and_then(|y| y.as_f64()).unwrap_or(x);
        let it = |k: &str, x: i64| v.get(k).and_then(|y| y.as_i64()).unwrap_or(x);
        let tx = |k: &str, x: &str| v.get(k).and_then(|y| y.as_str()).unwrap_or(x).to_string();
        ExitManagerRules {
            tighten_days: fl("tighten_days", d.tighten_days),
            tighten_keep: fl("tighten_keep", d.tighten_keep),
            exit_before_close_minutes: it("exit_before_close_minutes", d.exit_before_close_minutes),
            cost_after_decay: fl("cost_after_decay", d.cost_after_decay),
            lock_at: fl("lock_at", d.lock_at),
            lock_keep: fl("lock_keep", d.lock_keep),
            event_window_hours: fl("event_window_hours", d.event_window_hours),
            min_event_importance: it("min_event_importance", d.min_event_importance),
            event_action: tx("event_action", &d.event_action),
            event_keep: fl("event_keep", d.event_keep),
            vix_tighten_points: fl("vix_tighten_points", d.vix_tighten_points),
            vix_exit_points: fl("vix_exit_points", d.vix_exit_points),
            vix_keep: fl("vix_keep", d.vix_keep),
            wall_break: tx("wall_break", &d.wall_break),
        }
        .validated()
    }

    /// `asdict(rules)`.
    pub fn to_json(&self) -> serde_json::Value {
        serde_json::json!({"tighten_days": self.tighten_days, "tighten_keep": self.tighten_keep,
            "exit_before_close_minutes": self.exit_before_close_minutes, "cost_after_decay": self.cost_after_decay,
            "lock_at": self.lock_at, "lock_keep": self.lock_keep, "event_window_hours": self.event_window_hours,
            "min_event_importance": self.min_event_importance, "event_action": self.event_action,
            "event_keep": self.event_keep, "vix_tighten_points": self.vix_tighten_points,
            "vix_exit_points": self.vix_exit_points, "vix_keep": self.vix_keep, "wall_break": self.wall_break})
    }

    /// The `__post_init__` checks (Python raises ValueError).
    pub fn validated(self) -> Result<ExitManagerRules, String> {
        if !EVENT_ACTIONS.contains(&self.event_action.as_str()) {
            return Err("event_action must be one of ('tighten', 'exit', 'hedge')".into());
        }
        if !["exit", "tighten", "off"].contains(&self.wall_break.as_str()) {
            return Err("wall_break must be exit, tighten or off".into());
        }
        Ok(self)
    }
}

/// One cycle of exit rules for any position; bought trades use the step 20 rules.
#[derive(serde::Serialize, serde::Deserialize)]
pub struct ExitManager {
    pub rules: ExitManagerRules,
    #[serde(with = "crate::persist::SettingsDef")]
    pub cfg: Settings,
    /// step 7 FallResponseTable, optional
    #[serde(with = "crate::persist::opt_fall_table")]
    pub fall_table: Option<Arc<FallResponseTable>>,
    #[serde(with = "crate::persist::FallRulesDef")]
    pub fall_rules: FallRules,
    /// current regime for the fall lookup, set by the caller
    pub regime: Option<String>,
    last_spot: BTreeMap<NaiveDate, f64>,
}

impl ExitManager {
    pub fn new(
        rules: Option<ExitManagerRules>,
        cfg: &Settings,
        fall_table: Option<Arc<FallResponseTable>>,
        fall_rules: Option<FallRules>,
    ) -> ExitManager {
        ExitManager {
            rules: rules.unwrap_or_default(),
            cfg: cfg.clone(),
            fall_table,
            fall_rules: fall_rules.unwrap_or_default(),
            regime: None,
            last_spot: BTreeMap::new(),
        }
    }

    /// Give a previous session's close (for trades whose earlier sessions this manager did not see).
    pub fn note_close(&mut self, day: NaiveDate, close: f64) {
        if finite(close) && close > 0.0 {
            self.last_spot.insert(day, close);
        }
    }

    /// The remembered spots by day.
    pub fn last_spots(&self) -> &BTreeMap<NaiveDate, f64> {
        &self.last_spot
    }

    fn seen(&mut self, now: &Dt, spot: f64) {
        if finite(spot) && spot > 0.0 {
            self.last_spot.insert(now.date_naive(), spot);
            if self.last_spot.len() > 12 {
                let drop: Vec<NaiveDate> = self.last_spot.keys().take(self.last_spot.len() - 10).copied().collect();
                for d in drop {
                    self.last_spot.remove(&d);
                }
            }
        }
    }

    /// The table's reading for today's move from the previous close, or None when it is not a fall.
    pub fn fall_now(&self, now: &Dt, spot: f64) -> Option<FallResponse> {
        let table = self.fall_table.as_ref()?;
        let (_, prev) = self.last_spot.range(..now.date_naive()).next_back()?;
        if !finite(spot) {
            return None;
        }
        let mv = (spot / prev - 1.0) * 100.0;
        band_of(mv)?;
        Some(table.lookup(mv, self.regime.as_deref()))
    }

    pub fn evaluate<P: PositionView>(
        &mut self,
        pos: &P,
        mark: &P::Mark,
        priced: &PricedChain,
        now: Dt,
        events: &[Event],
        holidays: &Holidays,
    ) -> Vec<Action>
    where
        P::Mark: MarkView,
    {
        self.evaluate_with_vix(pos, mark, priced.frame.vix, now, events, holidays)
    }

    /// `evaluate` with the chain's VIX given directly (the only field of the chain the rules read).
    pub fn evaluate_with_vix<P: PositionView>(
        &mut self,
        pos: &P,
        mark: &P::Mark,
        vix_now: f64,
        now: Dt,
        events: &[Event],
        holidays: &Holidays,
    ) -> Vec<Action>
    where
        P::Mark: MarkView,
    {
        self.seen(&now, mark.spot());
        if pos.buyer_rules().is_some() {
            return evaluate_buyer_exits(pos, mark, now, &self.cfg, events, holidays);
        }
        self.selling(pos, mark, vix_now, now, events)
    }

    fn tighter<P: PositionView>(pos: &P, level: f64, reason: &str, acts: &mut Vec<Action>) {
        if level > pos.sl_gd() + 1e-9 && acts.iter().all(|a| !(a.kind == "sl" && a.value.unwrap_or(f64::NAN) >= level)) {
            acts.retain(|a| a.kind != "sl");
            acts.push(Action::new("sl", reason, Some(level)));
        }
    }

    fn selling<P: PositionView, M: MarkView>(&self, pos: &P, mark: &M, vix_now: f64, now: Dt, events: &[Event]) -> Vec<Action> {
        let r = &self.rules;
        let mut acts: Vec<Action> = vec![];
        let b = pos.build();
        let expiry = b.expiry().expect("a position's build has one expiry");
        let close_dt = session_bounds(expiry, &self.cfg).1;

        // Time rules.
        if now.date_naive() == expiry && now >= close_dt - Duration::minutes(r.exit_before_close_minutes) {
            return vec![Action::of("exit", "exit_time")];
        }
        let days_left = total_seconds(close_dt - now) / 86400.0;
        if days_left <= r.tighten_days && !pos.flag("near_expiry") {
            Self::tighter(pos, pos.sl_gd() * r.tighten_keep, "near_expiry", &mut acts);
            acts.push(Action::of("flag", "near_expiry"));
        }
        let received = -py_sum(
            b.legs
                .iter()
                .zip(pos.units_open().iter())
                .filter(|(_, u)| **u > 0)
                .map(|(c, u)| ((c.side * u * b.multiple) as f64) * c.entry),
        );
        if received > 0.0 && !pos.flag("decayed") {
            let decayed = 1.0 - py_max(-mark.open_value(), 0.0) / received;
            if decayed >= r.cost_after_decay {
                Self::tighter(pos, 0.0, "sl_to_cost_after_decay", &mut acts);
                acts.push(Action::of("flag", "decayed"));
            }
        }

        // Profit lock.
        let max_profit = pos.max_profit_at_entry();
        if finite(max_profit) && max_profit > 0.0 {
            let wall = py_max(pos.wall_gd(), mark.gd());
            if wall >= r.lock_at * max_profit {
                Self::tighter(pos, wall * r.lock_keep, "profit_lock", &mut acts);
            }
        }

        // Event rules.
        if let Some(ev) = self.event_ahead(events, &now) {
            if r.event_action == "exit" {
                return vec![Action::of("exit", "event")];
            }
            if r.event_action == "hedge" && !pos.flag("hedge_suggested") {
                acts.push(Action::of("alert", &format!("hedge suggested before {}: buy a wing beyond the issued strikes", ev.title)));
                acts.push(Action::of("flag", "hedge_suggested"));
            }
            if !pos.flag("event_tightened") {
                Self::tighter(pos, pos.sl_gd() * r.event_keep, &format!("event_ahead: {}", ev.title), &mut acts);
                acts.push(Action::of("flag", "event_tightened"));
            }
        }

        // Volatility and chain rules: widen nothing.
        let vix_then = pos.vix_at_entry();
        if finite(vix_now) && finite(vix_then) {
            let rise = vix_now - vix_then;
            if rise >= r.vix_exit_points {
                return vec![Action::of("exit", "vix_spike")];
            }
            if rise >= r.vix_tighten_points && !pos.flag("vix_tightened") {
                Self::tighter(pos, pos.sl_gd() * r.vix_keep, "vix_rise", &mut acts);
                acts.push(Action::of("flag", "vix_tightened"));
            }
        }
        if let Some(fall) = self.fall_now(&now, mark.spot()) {
            let pcr = &self.fall_rules;
            let (mult, vix_next) = (fall.vol_median(1), fall.vix_median());
            if finite(mult) && mult >= pcr.exit_multiple {
                return vec![Action::of("exit", "fall_response")];
            }
            let rising = (finite(mult) && mult >= pcr.tighten_multiple) || (finite(vix_next) && vix_next >= pcr.vix_warn_points);
            if rising && !pos.flag("fall_tightened") {
                Self::tighter(pos, pos.sl_gd() * pcr.keep, "fall_response", &mut acts);
                acts.push(Action::of("flag", "fall_tightened"));
            }
        }
        if r.wall_break != "off" && Self::wall_broken(pos, mark.spot()) {
            if r.wall_break == "exit" {
                return vec![Action::of("exit", "wall_break")];
            }
            if !pos.flag("wall_tightened") {
                Self::tighter(pos, pos.sl_gd() * 0.5, "wall_break", &mut acts);
                acts.push(Action::of("flag", "wall_tightened"));
            }
        }
        acts
    }

    fn event_ahead<'e>(&self, events: &'e [Event], now: &Dt) -> Option<&'e Event> {
        let window = Duration::microseconds((self.rules.event_window_hours * 3600.0 * 1e6).round() as i64);
        events.iter().find(|ev| {
            if ev.importance < self.rules.min_event_importance {
                return false;
            }
            let at = combine(ev.day, ev.at.unwrap_or(self.cfg.market_open), &self.cfg);
            *now < at && at <= *now + window
        })
    }

    /// Whether the call wall (or trough) that stood at entry has broken on the issued side.
    pub fn wall_broken<P: PositionView>(pos: &P, spot: f64) -> bool {
        let (wall, trough) = pos.levels_at_entry();
        let issued = pos.build().legs.iter().filter(|c| c.side == INVERSE);
        let (mut up, mut down) = (false, false);
        for c in issued {
            up |= c.kind == Kind::Upper;
            down |= c.kind == Kind::Lower;
        }
        let broke_up = up && wall.map(|w| finite(w) && w > pos.spot_at_entry() && spot > w).unwrap_or(false);
        let broke_down = down && trough.map(|t| finite(t) && t < pos.spot_at_entry() && spot < t).unwrap_or(false);
        broke_up || broke_down
    }
}
