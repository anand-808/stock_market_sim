//! The synthetic market and the paper simulator on it (DeskState.reset, adjust, advance, the trade generator,
//! headlines, overnight plans, sim_action and synthetic_view).

use std::collections::BTreeMap;
use std::sync::Arc;

use chrono::{Duration, NaiveDate};
use dcore::clock::{date_iso, session_bounds};
use dcore::{ChainFrame, Dt, Event, Settings};
use decide::evaluator::{evaluate_entry, Book, EvalInputs, EvaluatorSettings};
use decide::overnight::{NightPositionState, NightSim, OvernightPlanner};
use quant::pricing::{price_chain_arc, PricedChain};
use quant::regime::regime_view;
use quant::util::Bar;
use quant::volatility::synthetic_daily_bars;
use rank::desk::{custom_build, desk_view, news_view, CarryContext, DeskOptions, EvaluationContext, PickContext, Templates, CUSTOM_KEY};
use rank::generator::{SIZINGS, STAGES};
use rank::ranker::TodayBar;
use serde_json::{json, Map, Value};
use server::DeskError;
use sim::simulator::{SimError, Simulator};
use store::news::{make_item, save_news, NewsSL};
use strat::carry::{carry_decision, gap_model_cached, CarryInputs, CarryRules};
use strat::exits::{ExitManager, ExitManagerRules};
use strat::buyer::PositionView as _;
use strat::strategies::{build, pick_expiry, with_holding, Leg, FULL_LIBRARY, HOLDINGS};

use crate::live::{add_chain_extras, order_levels};
use crate::helpers::{bad, default_market, market_params, session_start};
use crate::state::{py_max_all, py_min_all, DeskState, Inner, SynthMarket};

pub type FreshMarket = (Dt, SynthMarket, Arc<ChainFrame>, Arc<ChainFrame>, BTreeMap<NaiveDate, Vec<f64>>, Arc<Vec<Bar>>);

/// The parts of `reset` that build a new market: clock, feed, two frames, today's spots and the daily history.
pub fn fresh_market(cfg: &Settings, seed: i64, params: &Map<String, Value>, now: Dt) -> FreshMarket {
    let clock = session_start(cfg, now);
    let mut feed = SynthMarket::new(params, seed, clock.date_naive(), cfg);
    let prev = feed.fetch(&(clock - Duration::minutes(cfg.capture_interval_minutes)));
    let frame = feed.fetch(&clock);
    let mut day_spots = BTreeMap::new();
    day_spots.insert(clock.date_naive(), vec![prev.spot, frame.spot]);
    let f = |k: &str| params.get(k).and_then(Value::as_f64).unwrap_or(f64::NAN);
    let bars = synthetic_daily_bars(clock.date_naive() - Duration::days(440), 300, seed, f("spot"), f("vix") / 100.0 / 1.1, None, 1.1, 0.2);
    let scale = prev.spot / bars[bars.len() - 1].close;
    let daily: Vec<Bar> = bars
        .into_iter()
        .map(|b| Bar { open: b.open * scale, high: b.high * scale, low: b.low * scale, close: b.close * scale, ..b })
        .collect();
    (clock, feed, Arc::new(prev), Arc::new(frame), day_spots, Arc::new(daily))
}

pub fn sim_err(e: SimError) -> DeskError {
    match e {
        SimError::Value(m) => DeskError::BadRequest(m),
        SimError::Key(m) => DeskError::internal("KeyError", misc::util::py_repr_str(&m)),
        SimError::Guardrail(g) => DeskError::internal("GuardrailError", g.to_string()),
        SimError::Limit(l) => DeskError::internal("LimitBreach", l.to_string()),
        SimError::Store(m) => DeskError::internal("OperationalError", m),
        SimError::Feed(m) => DeskError::internal("BrokerError", m),
    }
}

pub fn priced_at(frame: &Arc<ChainFrame>, cfg: &Settings, now: Dt) -> Result<PricedChain, DeskError> {
    price_chain_arc(frame.clone(), cfg, Some(now), "black-76").map_err(bad)
}

/// What `today()` gives the ranker.
pub fn today_of(b: &Bar) -> TodayBar {
    TodayBar { open: Some(b.open), high: Some(b.high), low: Some(b.low) }
}

/// The simulator as the overnight planner sees it.
pub struct NightAdapter<'a> {
    pub sim: &'a mut Simulator,
    states: Vec<NightPositionState>,
}

impl<'a> NightAdapter<'a> {
    pub fn new(sim: &'a mut Simulator) -> Self {
        let mut a = NightAdapter { sim, states: vec![] };
        a.refresh();
        a
    }
    fn refresh(&mut self) {
        self.states = self
            .sim
            .positions
            .values()
            .map(|p| NightPositionState {
                trade_id: p.trade_id.clone(),
                family: p.family.clone(),
                holding: p.holding.clone(),
                build: p.build.clone(),
                units_open: p.units_open.clone(),
                last_gd: p.last_mark.as_ref().map(|m| m.gd),
                direction: p.direction,
                sl_gd: p.sl_gd,
                original_sl_gd: p.original_sl_gd,
                status: p.status.clone(),
            })
            .collect();
    }
}

impl NightSim for NightAdapter<'_> {
    type Pos = NightPositionState;
    fn open_positions(&self) -> Vec<&NightPositionState> {
        self.states.iter().filter(|p| p.status == "open").collect()
    }
    fn position(&self, trade_id: &str) -> Option<&NightPositionState> {
        self.states.iter().find(|p| p.trade_id == trade_id)
    }
    fn costs(&self) -> &dcore::costs::CostModel {
        &self.sim.costs
    }
    fn note(&mut self, kind: &str, trade_id: &str, now: &Dt, fields: Value) {
        let detail = match fields {
            Value::Object(m) => m,
            _ => Map::new(),
        };
        if let Err(e) = self.sim.note(kind, Some(trade_id), Some(*now), detail) {
            log::error!("overnight note failed: {e}");
        }
    }
    fn exit(&mut self, trade_id: &str, reason: &str, priced: &PricedChain, now: &Dt) {
        if let Err(e) = self.sim.exit(trade_id, reason, Some(priced), Some(*now)) {
            log::error!("overnight exit failed: {e}");
        }
        self.refresh();
    }
    fn book(&mut self, trade_id: &str, fraction: f64, reason: &str, priced: &PricedChain, now: &Dt) {
        if let Err(e) = self.sim.book(trade_id, fraction, reason, priced, *now) {
            log::error!("overnight booking failed: {e}");
        }
        self.refresh();
    }
    fn add_legs(&mut self, trade_id: &str, legs: &[Leg], reason: &str, priced: &PricedChain, now: &Dt) {
        if let Err(e) = self.sim.add_legs(trade_id, legs, reason, priced, *now) {
            log::error!("overnight hedge failed: {e}");
        }
        self.refresh();
    }
}

fn generator_text(made: &Value) -> String {
    let payoff = made.get("payoff").cloned().unwrap_or(Value::Null);
    let s = |k: &str| made.get(k).map(misc::util::py_str).unwrap_or_else(|| "None".into());
    let reasons = || -> String {
        made.get("reasons").and_then(Value::as_array).map(|a| a.iter().map(misc::util::py_str).collect::<Vec<_>>().join("; ")).unwrap_or_default()
    };
    match payoff.as_str() {
        Some("placed") => {
            let label = made.get("proposal").and_then(|p| p.get("label")).map(misc::util::py_str).unwrap_or_default();
            format!("Trade generator placed {}: {} ({}).", s("trade_id"), label, s("how"))
        }
        Some("skip") => format!("Trade generator: no new trade ({}).", s("reason")),
        Some("no_trade") => format!("Trade generator proposes no trade: {}", reasons()),
        Some("refused") | Some("not_placed") => format!("Trade generator: not placed: {}", reasons()),
        Some("proposed") => {
            let top = made.get("top").and_then(Value::as_array).and_then(|a| a.first()).cloned().unwrap_or(json!({}));
            format!("Trade generator proposes {} (waiting for you).", top.get("label").map(misc::util::py_str).unwrap_or_else(|| "None".into()))
        }
        _ => format!("Trade generator: {}.", misc::util::py_str(&payoff)),
    }
}

impl Inner {
    /// `self.events()`: calendar items around the market's clock.
    pub fn events(&self) -> Vec<Event> {
        let Some(store) = self.sim.store.as_ref() else { return vec![] };
        let day = self.clock.date_naive();
        store.events_between(day - Duration::days(1), day + Duration::days(10), None).unwrap_or_default()
    }

    /// What the hard rules need from the paper: today's realized P and L, open loss and margin.
    pub fn book(&self) -> Book {
        let today = self.clock.date_naive();
        let realized = dcore::num::py_sum(
            self.sim
                .closed_positions()
                .iter()
                .filter(|p| p.exited_at.map(|e| e.date_naive() == today).unwrap_or(false))
                .map(|p| p.final_gd.unwrap_or(f64::NAN)),
        );
        let (mut open_loss, mut open_margin) = (0.0, 0.0);
        for p in self.sim.open_positions() {
            if let Some(m) = &p.last_mark {
                open_loss += dcore::num::py_max(-m.gd, 0.0);
                open_margin += if p.family == "selling" { m.margin_used } else { p.open_premium_paid() };
            }
        }
        Book { realized_today: realized, open_loss, open_margin }
    }

    fn news_pause(&self, now: &Dt) -> Option<String> {
        if self.news.paused(now) {
            self.news.paused_until.map(|t| format!("news pause until {}", t.format("%H:%M")))
        } else {
            None
        }
    }

    /// The exit manager's fall rule needs the fall-response model and today's regime.
    fn feed_exit_manager_models(&mut self) {
        let bars = self.daily_bars.clone();
        let Some(em) = self.sim.exit_manager.as_mut() else { return };
        if em.fall_table.is_none() {
            em.fall_table = quant::fall_response::fall_table_cached(&bars, 250);
        }
        em.regime = regime_view(&bars).ok().flatten().map(|v| v.regime.to_string());
    }

    pub fn overnight_plans(&mut self, cfg: &Settings) -> Result<Vec<Value>, DeskError> {
        if self.sim.open_positions().is_empty() {
            return Ok(vec![]);
        }
        let priced = priced_at(&self.frame, cfg, self.clock)?;
        let today = self.today_bar();
        let events = self.events();
        let book = self.book();
        let alert = self.news.alert_today(&self.clock);
        let bars = self.daily_bars.clone();
        let adapter = NightAdapter::new(&mut self.sim);
        let made = self
            .overnight
            .decide(&adapter, &priced, &self.clock, &bars, Some(&today), &events, None, Some(&book), alert.as_deref())
            .map_err(bad)?;
        Ok(made.iter().map(|d| d.summary()).collect())
    }
}

impl DeskState {
    /// Fresh synthetic market. Two frames are taken so OI change is available from the start.
    pub fn reset_market(&self, seed: i64, start: Option<Dt>, market: Option<&Value>) -> Result<(), DeskError> {
        let params = match market {
            Some(m) => Some(market_params(Some(m))?),
            None => None,
        };
        let now = start.unwrap_or_else(|| self.now());
        let mut g = self.inner.lock();
        let st = &mut *g;
        let params = params.unwrap_or_else(|| st.market.clone());
        st.seed = seed;
        st.market = params.clone();
        let clock = session_start(&self.cfg, now);
        st.clock = clock;
        if !st.sim.open_positions().is_empty() {
            st.sim.abandon_all("market_reset", Some(clock)).map_err(crate::market::sim_err)?;
        }
        st.news = NewsSL::new(vec![], Some(st.news.rules.clone()), &self.cfg);
        st.overnight = OvernightPlanner::new(Some(st.overnight.rules.clone()), &self.cfg, Default::default(), None);
        st.generator.generator.reset();
        let (c, feed, prev, frame, spots, bars) = fresh_market(&self.cfg, seed, &params, now);
        st.clock = c;
        st.feed = feed;
        st.prev = prev;
        st.frame = frame;
        st.day_spots = spots;
        st.daily_bars = bars;
        Ok(())
    }

    /// Change the running synthetic market in place (a new seed still goes through reset).
    pub fn adjust(&self, market: Option<&Value>) -> Result<(), DeskError> {
        let mut changes = Map::new();
        if let Some(Value::Object(m)) = market {
            for (k, v) in m {
                if k != "seed" && !crate::helpers::blank(v) {
                    changes.insert(k.clone(), v.clone());
                }
            }
        } else if let Some(m) = market {
            if dcore::pyjson::truthy(m) {
                return Err(DeskError::internal("AttributeError", format!("'{}' object has no attribute 'items'", crate::helpers::py_type(m))));
            }
        }
        let mut g = self.inner.lock();
        let st = &mut *g;
        let mut current = st.market.clone();
        current.insert("spot".into(), json!(st.feed.feed.spot));
        current.insert("vix".into(), json!(st.feed.feed.vix));
        for (k, v) in &changes {
            current.insert(k.clone(), v.clone());
        }
        let params = market_params(Some(&Value::Object(current)))?;
        let f = |k: &str| params.get(k).and_then(Value::as_f64).unwrap_or(f64::NAN);
        st.feed.adjust(
            changes.contains_key("spot").then(|| f("spot")),
            changes.contains_key("vix").then(|| f("vix")),
            f("strike_step"),
            f("strikes_each_side") as i64,
            (f("expiry_days") as i64, f("second_expiry_days") as i64),
            f("slope"),
            f("curvature"),
        );
        st.market = params;
        let clock = st.clock;
        st.frame = Arc::new(st.feed.fetch(&clock));
        let spot = st.frame.spot;
        let spots = st.day_spots.entry(clock.date_naive()).or_default();
        match spots.last_mut() {
            Some(last) => *last = spot,
            None => spots.push(spot),
        }
        if !st.sim.open_positions().is_empty() {
            let priced = priced_at(&st.frame, &self.cfg, clock)?;
            let events = st.events();
            st.sim.mark(Some(&priced), Some(clock), &events).map_err(sim_err)?;
        }
        self.mark_dirty();
        Ok(())
    }

    /// One capture interval forward (or `minutes`).
    pub fn advance_market(&self, minutes: Option<i64>) -> Result<(), DeskError> {
        let mut g = self.inner.lock();
        self.advance_locked(&mut g, minutes)
    }

    pub fn advance_locked(&self, st: &mut Inner, minutes: Option<i64>) -> Result<(), DeskError> {
        let step = Duration::minutes(minutes.filter(|m| *m != 0).unwrap_or(self.cfg.capture_interval_minutes));
        let mut nxt = st.clock + step;
        let close_dt = session_bounds(nxt.date_naive(), &self.cfg).1;
        if nxt > close_dt {
            nxt = session_start(&self.cfg, close_dt + Duration::minutes(1));
        }
        let done_day = st.clock.date_naive();
        st.clock = nxt;
        st.prev = st.frame.clone();
        st.frame = Arc::new(st.feed.fetch(&nxt));
        if nxt.date_naive() != done_day {
            if let Some(a) = st.day_spots.get(&done_day).filter(|a| !a.is_empty()) {
                let bar = Bar {
                    day: date_iso(done_day),
                    open: a[0],
                    high: py_max_all(a),
                    low: py_min_all(a),
                    close: a[a.len() - 1],
                    vix_close: Some(st.frame.vix),
                    source: String::new(),
                };
                let mut bars: Vec<Bar> = (*st.daily_bars).clone();
                bars.push(bar);
                st.daily_bars = Arc::new(bars);
            }
        }
        let spot = st.frame.spot;
        st.day_spots.entry(nxt.date_naive()).or_default().push(spot);
        let priced = priced_at(&st.frame, &self.cfg, nxt)?;
        // headlines first, then the trades are marked
        st.news.on_capture(Some(&mut st.sim), &priced, &nxt);
        if !st.sim.open_positions().is_empty() {
            st.feed_exit_manager_models();
            let events = st.events();
            st.sim.mark(Some(&priced), Some(nxt), &events).map_err(sim_err)?;
        }
        // step 16: loss check, then stage B entries
        let events = st.events();
        let news = st.news.items.clone();
        let pause = st.news_pause(&nxt);
        let bars = st.daily_bars.clone();
        let made = st.generator.on_capture(&mut st.sim, &priced, nxt, &bars, &events, &news, pause.as_deref()).map_err(bad)?;
        if let Some(made) = made {
            st.sim_message = generator_text(&made);
        }
        Ok(())
    }

    /// Step 16 settings from the page: sizing for selling, maximum open trades, daily loss limit.
    pub fn set_generator(&self, spec: &Value, cfg: &Settings) -> Result<(), DeskError> {
        let Value::Object(spec) = spec else { return Err(DeskError::bad("generator must be an object")) };
        let mut g = self.inner.lock();
        let st = &mut *g;
        st.generator.generator.cfg = cfg.clone();
        if let Some(sizing) = spec.get("sizing").filter(|v| !v.is_null()) {
            let ok = sizing.as_str().filter(|s| SIZINGS.contains(s));
            let Some(sizing) = ok else {
                return Err(DeskError::bad(format!("sizing must be one of ('{}', '{}')", SIZINGS[0], SIZINGS[1])));
            };
            if sizing != st.generator.generator.rules.sizing {
                let mut rules = st.generator.generator.rules.clone();
                rules.sizing = sizing.to_string();
                st.generator.generator.rules = rules;
            }
        }
        let max_open = match spec.get("max_open").filter(|v| !v.is_null()) {
            Some(v) => {
                let m = crate::helpers::int_of(v)?;
                if !(1..=20).contains(&m) {
                    return Err(DeskError::bad("max_open must be between 1 and 20"));
                }
                Some(m)
            }
            None => None,
        };
        let loss = match spec.get("daily_loss_limit").filter(|v| !v.is_null()) {
            Some(v) => {
                let l = crate::helpers::float_of(v)?;
                if !(0.0 < l && l <= 1e9) {
                    return Err(DeskError::bad("daily_loss_limit must be above zero"));
                }
                Some(l)
            }
            None => None,
        };
        let clock = st.clock;
        st.generator.set_limits(&mut st.sim, clock, max_open, loss).map_err(bad)
    }

    /// Trader status and, when asked, the proposals at this minute (not journaled).
    pub fn generator_view(&self, cfg: &Settings, show: bool) -> Result<Value, DeskError> {
        let mut g = self.inner.lock();
        let st = &mut *g;
        let mut out = Map::new();
        out.insert("status".into(), st.generator.status(&st.sim, st.clock));
        out.insert("generation".into(), Value::Null);
        if show {
            let priced = priced_at(&st.frame, cfg, st.clock)?;
            let events = st.events();
            let book = st.book();
            let news = st.news.items.clone();
            let bars = st.daily_bars.clone();
            let open = st.sim.open_positions();
            let gen = st.generator.generator.generate(&priced, &bars, Some(st.clock), &events, &news, st.sim.risk.as_ref(), &open, Some(&book));
            let v = match gen {
                Ok(gen) => gen.summary(8),
                Err(err) => json!({"error": err}),
            };
            out.insert("generation".into(), v);
        }
        Ok(Value::Object(out))
    }

    /// A headline typed into the desk: scored, kept in the SQLite and acted on at once.
    pub fn add_headline(&self, spec: &Value) -> Result<(), DeskError> {
        let Value::Object(spec) = spec else { return Err(DeskError::bad("news must be an object")) };
        let mut g = self.inner.lock();
        let st = &mut *g;
        let importance = match spec.get("importance") {
            None | Some(Value::Null) => None,
            Some(Value::String(s)) if s.is_empty() || s == "auto" => None,
            Some(v) => Some(crate::helpers::int_of(v)?),
        };
        let headline = spec.get("headline").map(misc::util::py_str).unwrap_or_default();
        let topic = spec.get("topic").filter(|t| dcore::pyjson::truthy(t)).map(misc::util::py_str);
        let item = make_item(&st.clock, &headline, "desk", importance, topic.as_deref(), None, &self.cfg).map_err(bad)?;
        if let Some(store) = st.sim.store.clone() {
            save_news(&store, &item).map_err(crate::helpers::db_err)?;
        }
        st.news.add(item.clone());
        let clock = st.clock;
        let priced = priced_at(&st.frame, &self.cfg, clock)?;
        let raised = st.news.on_capture(Some(&mut st.sim), &priced, &clock);
        st.sim_message = if !raised.is_empty() {
            let n: usize = raised.iter().map(|a| a.get("actions").and_then(Value::as_array).map(Vec::len).unwrap_or(0)).sum();
            format!(
                "Major headline: tightened {n} trade(s), new trades paused until {}.",
                st.news.paused_until.map(|t| t.format("%H:%M").to_string()).unwrap_or_default()
            )
        } else {
            format!(
                "Headline added ({}, importance {}, sentiment {}).",
                item.topic,
                item.importance,
                quant::util::fmt_f(item.sentiment, 2, true, false)
            )
        };
        Ok(())
    }

    /// Switch the step 13 exit manager on or off for every paper trade, with its rule choices.
    pub fn set_exit_manager(&self, spec: &Value, cfg: &Settings) -> Result<(), DeskError> {
        let Value::Object(spec) = spec else { return Err(DeskError::bad("exit_manager must be an object")) };
        let mut g = self.inner.lock();
        let st = &mut *g;
        if !spec.get("on").map(dcore::pyjson::truthy).unwrap_or(false) {
            st.sim.exit_manager = None;
            return Ok(());
        }
        let wall = spec.get("wall_break").map(misc::util::py_str).unwrap_or_else(|| "exit".into());
        let event = spec.get("event_action").map(misc::util::py_str).unwrap_or_else(|| "tighten".into());
        let rules = ExitManagerRules { wall_break: wall, event_action: event, ..Default::default() }.validated().map_err(bad)?;
        let same = st.sim.exit_manager.as_ref().map(|em| em.rules == rules).unwrap_or(false);
        if !same {
            st.sim.exit_manager = Some(ExitManager::new(Some(rules), cfg, None, None));
        }
        st.feed_exit_manager_models();
        Ok(())
    }

    /// Place or exit a paper position on the synthetic market (manual price entry).
    pub fn sim_action(&self, spec: &Value, cfg: &Settings, templates: &Templates, custom: Option<&Value>) -> Result<(), DeskError> {
        let mut g = self.inner.lock();
        let st = &mut *g;
        let action = spec.get("action").cloned().unwrap_or(Value::Null);
        let action_s = action.as_str().unwrap_or("");
        let clock = st.clock;
        let priced = priced_at(&st.frame, cfg, clock)?;
        if action_s == "exit" {
            let trade_id = spec.get("trade_id").map(misc::util::py_str).unwrap_or_default();
            st.sim.exit(&trade_id, "manual", Some(&priced), Some(clock)).map_err(sim_err)?;
            st.sim_message = format!("Exited {trade_id}.");
            return Ok(());
        }
        if action_s == "exit_all" {
            let ids: Vec<String> = st.sim.open_positions().iter().map(|p| p.trade_id.clone()).collect();
            for id in ids {
                st.sim.exit(&id, "manual", Some(&priced), Some(clock)).map_err(sim_err)?;
            }
            st.sim_message = "Exited every open position.".into();
            return Ok(());
        }
        if action_s.starts_with("generator_") {
            return self.generator_action(st, spec, &priced);
        }
        if action_s == "apply_overnight" {
            let today = st.today_bar();
            let events = st.events();
            let book = st.book();
            let alert = st.news.alert_today(&clock);
            let bars = st.daily_bars.clone();
            let mut adapter = NightAdapter::new(&mut st.sim);
            let made = st
                .overnight
                .decide_and_apply(&mut adapter, &priced, &clock, &bars, Some(&today), &events, None, Some(&book), alert.as_deref())
                .map_err(bad)?;
            let done: Vec<String> = made.iter().filter(|d| d.action != "none").map(|d| format!("{} {}", d.trade_id, d.action.replace('_', " "))).collect();
            st.sim_message = if done.is_empty() { "No trade to plan for tonight.".into() } else { format!("Overnight plan applied: {}.", done.join(", ")) };
            return Ok(());
        }
        if (action_s == "place" || action_s == "place_carry") && st.news.paused(&clock) {
            let last = st
                .news
                .alerts
                .last()
                .and_then(|a| a.get("headline"))
                .map(misc::util::py_str)
                .unwrap_or_else(|| "a major headline".into());
            let short: String = last.chars().take(80).collect();
            st.sim_message = format!(
                "Paused by news until {}: no new trades after \"{short}\".",
                st.news.paused_until.map(|t| t.format("%H:%M").to_string()).unwrap_or_default()
            );
            let key = spec.get("key").map(misc::util::py_str).unwrap_or_else(|| "carry".into());
            st.sim.log_refusal(&key, &["news pause".to_string()], Some(clock)).map_err(sim_err)?;
            return Ok(());
        }
        if action_s == "place_carry" {
            let sessions = match spec.get("sessions") {
                None => 1,
                Some(v) => crate::helpers::int_of(v)?,
            };
            if !(1..=5).contains(&sessions) {
                return Err(DeskError::bad("carry sessions must be between 1 and 5"));
            }
            let rules = CarryRules { max_sessions: sessions, paths: 400, ..Default::default() };
            let bars = st.daily_bars.clone();
            let gap = gap_model_cached(&bars, None);
            let today = st.today_bar();
            let inputs = CarryInputs { signal: None, gap_model: Some(&gap), regimes: None, events: &[], holidays: None, risk: st.sim.risk.as_ref(), costs: None };
            let decision = carry_decision(&priced, &bars, &today, clock, cfg, &rules, &inputs);
            if !decision.carry {
                st.sim_message = format!("Carry decision says skip: {}", decision.reasons.last().cloned().unwrap_or_default());
                return Ok(());
            }
            let b = decision.build.clone().ok_or_else(|| DeskError::internal("AttributeError", "'NoneType' object has no attribute 'title'"))?;
            match st.sim.place(&b, &priced, Some(clock), &decision.holding, None, decision.buyer_rules.clone(), None) {
                Ok(tid) => st.sim_message = format!("Placed {tid}: {}, {} unit(s).", b.title, decision.units),
                Err(SimError::Limit(err)) => st.sim_message = format!("Refused by risk limits: {}", err.reasons.join("; ")),
                Err(e) => return Err(sim_err(e)),
            }
            return Ok(());
        }
        if action_s != "place" {
            return Err(DeskError::bad(
                "simulator action must be place, place_carry, exit, exit_all, apply_overnight, generator_stage, generator_place, generator_shutdown or generator_resume",
            ));
        }
        let key = spec.get("key").cloned().unwrap_or(Value::Null);
        let holding = spec.get("holding").map(misc::util::py_str).unwrap_or_else(|| "intraday".into());
        if !HOLDINGS.contains(&holding.as_str()) {
            return Err(DeskError::bad("holding must be one of ('intraday', 'btst', 'swing')"));
        }
        let key_s = key.as_str().unwrap_or("");
        // the expiry the page built the strategy on: that one or none
        let picked = match spec.get("expiry").filter(|v| dcore::pyjson::truthy(v)).map(misc::util::py_str) {
            Some(s) => Some(
                dcore::clock::parse_date(&s)
                    .filter(|e| priced.taus.get(e).is_some_and(|t| *t > 0.0))
                    .ok_or_else(|| DeskError::bad(format!("The practice market has no {s} expiry now, so nothing was placed.")))?,
            ),
            None => None,
        };
        let b = if key_s == CUSTOM_KEY {
            let Some(c) = custom.filter(|c| dcore::pyjson::truthy(c)) else { return Err(DeskError::bad("the custom strategy has no legs yet")) };
            let expiry = picked.or_else(|| priced.nearest_expiry()).ok_or_else(|| DeskError::bad("frame has no live expiry"))?;
            custom_build(c, &priced, expiry, cfg).map_err(bad)?
        } else if let Some(default) = FULL_LIBRARY.get(key_s) {
            let (mut template, mut units) = match templates.get(key_s) {
                Some((t, u)) => (t.clone(), *u),
                None => (default.clone(), 1),
            };
            if let Some(u) = spec.get("units") {
                units = crate::helpers::int_of(u)?;
            }
            if template.family == "buying" {
                template = with_holding(&template, &holding, None).map_err(bad)?;
            }
            let expiry = match &template.expiry_rule {
                _ if picked.is_some() => picked,
                Some(rule) => pick_expiry(&priced, Some(rule)),
                None => priced.nearest_expiry(),
            };
            build(&template, &priced, expiry, units, None, "mid", cfg).map_err(bad)?
        } else {
            return Err(DeskError::bad(format!("unknown strategy {}", misc::util::py_str(&key))));
        };
        let bars = st.daily_bars.clone();
        let regime = regime_view(&bars).map_err(bad)?;
        let book = st.book();
        let settings = EvaluatorSettings::with_paths(1000);
        let verdict = evaluate_entry(
            &b,
            &priced,
            &bars,
            cfg,
            &EvalInputs {
                now: Some(clock),
                holding: Some(&holding),
                settings: Some(&settings),
                regime: regime.as_ref().map(|r| r.regime),
                book: Some(&book),
                ..Default::default()
            },
        )
        .map_err(bad)?;
        if !verdict.breaches.is_empty() {
            st.sim_message = format!("Refused by hard rules: {}", verdict.breaches.join("; "));
            st.sim.log_refusal(&b.key, &verdict.breaches, Some(clock)).map_err(sim_err)?;
            return Ok(());
        }
        match st.sim.place(&b, &priced, Some(clock), &holding, None, None, None) {
            Ok(tid) => {
                let family = st.sim.positions.get(&tid).map(|p| p.family.clone()).unwrap_or_default();
                let note = if verdict.take { String::new() } else { format!(" The evaluator said skip: {}", verdict.reasons.first().cloned().unwrap_or_default()) };
                st.sim_message = format!("Placed {tid}: {} ({family}).{note}", b.title);
            }
            Err(SimError::Limit(err)) => st.sim_message = format!("Refused by risk limits: {}", err.reasons.join("; ")),
            Err(e) => return Err(sim_err(e)),
        }
        Ok(())
    }

    /// Step 16 actions on the paper: stage, place a proposal (stage A), kill switch, resume.
    fn generator_action(&self, st: &mut Inner, spec: &Value, priced: &PricedChain) -> Result<(), DeskError> {
        let action = spec.get("action").and_then(Value::as_str).unwrap_or("");
        let clock = st.clock;
        match action {
            "generator_stage" => {
                let stage = spec.get("stage").and_then(Value::as_str).filter(|s| STAGES.contains(s));
                let Some(stage) = stage else {
                    return Err(DeskError::bad(format!("stage must be one of ('{}', '{}') (the live stage is not built)", STAGES[0], STAGES[1])));
                };
                st.generator.set_stage(&mut st.sim, stage, clock).map_err(bad)?;
                st.sim_message = if stage == "paper" {
                    let times: Vec<String> = st.generator.rules.entry_times.iter().map(|t| t.format("%H:%M").to_string()).collect();
                    format!("Trade generator: stage B, it places the top proposal itself at {}.", times.join(", "))
                } else {
                    "Trade generator: stage A, proposals only; you decide.".into()
                };
            }
            "generator_place" => {
                let events = st.events();
                let news = st.news.items.clone();
                let bars = st.daily_bars.clone();
                let (key, style, holding) = match spec.get("key").filter(|k| !k.is_null()) {
                    None => {
                        let gen = st.generator.propose(&st.sim, priced, &bars, clock, &events, &news).map_err(bad)?;
                        match gen.best() {
                            None => {
                                let reasons = gen.no_trade_reasons();
                                st.sim_message = format!("Trade generator proposes no trade: {}", reasons.iter().take(2).cloned().collect::<Vec<_>>().join("; "));
                                return Ok(());
                            }
                            Some(best) => (best.key.clone(), best.style.clone(), best.holding.clone()),
                        }
                    }
                    Some(k) => (
                        misc::util::py_str(k),
                        spec.get("style").map(misc::util::py_str).unwrap_or_else(|| "as built".into()),
                        spec.get("holding").map(misc::util::py_str).unwrap_or_else(|| "intraday".into()),
                    ),
                };
                let pause = st.news_pause(&clock);
                let made = st
                    .generator
                    .approve(&mut st.sim, priced, clock, &bars, &key, &style, &holding, &events, &news, pause.as_deref())
                    .map_err(bad)?;
                st.sim_message = generator_text(&made);
            }
            "generator_shutdown" => {
                let reason = spec.get("reason").filter(|r| dcore::pyjson::truthy(r)).map(misc::util::py_str).unwrap_or_else(|| "by hand".into());
                let n = st.generator.shutdown(&mut st.sim, &reason, priced, clock).map_err(bad)?;
                st.sim_message = format!("Kill switch: exited {n} trade(s); no new trades until you resume.");
            }
            "generator_resume" => {
                st.generator.resume(&mut st.sim, clock).map_err(bad)?;
                st.sim_message = "Trade generator resumed.".into();
            }
            _ => {
                return Err(DeskError::bad(
                    "generator action must be generator_stage, generator_place, generator_shutdown or generator_resume",
                ))
            }
        }
        Ok(())
    }

    /// The synthetic market's view with the page's inputs.
    #[allow(clippy::too_many_arguments)]
    pub fn synthetic_view_with(
        &self,
        cfg: Option<&Settings>,
        templates: Option<&Templates>,
        custom: Option<&Value>,
        after_days: Value,
        edge_window_days: Value,
        carry_sessions: Value,
        evaluate: Option<&Value>,
        picker: Option<&Value>,
        chain_expiry: Option<NaiveDate>,
        strategy_expiry: Option<NaiveDate>,
    ) -> Result<Value, DeskError> {
        let use_cfg = cfg.unwrap_or(&self.cfg);
        let (frame, prev, clock, seed, mut market, bars, today, book, events, news_items, plans, news_panel, sim_state, message, decide_at);
        {
            let mut g = self.inner.lock();
            let st = &mut *g;
            frame = st.frame.clone();
            prev = st.prev.clone();
            clock = st.clock;
            seed = st.seed;
            market = st.market.clone();
            bars = st.daily_bars.clone();
            today = st.today_bar();
            book = st.book();
            events = st.events();
            news_items = st.news.items.clone();
            plans = st.overnight_plans(use_cfg)?;
            news_panel = news_view(&news_items, &events, &clock, use_cfg, Some(&st.news), 20);
            sim_state = st.sim.state(Some(clock), 40);
            // the message shows once, on the owner's page
            message = if dcore::guest::on() { String::new() } else { std::mem::take(&mut st.sim_message) };
            decide_at = st.overnight.rules.decide_at.format("%H:%M").to_string();
        }
        let carry = CarryContext { bars: &bars, today: Some(&today), sessions: carry_sessions, holidays: None };
        let eval_key = evaluate.and_then(|e| e.get("key")).filter(|k| dcore::pyjson::truthy(k)).map(misc::util::py_str);
        let eval_holding = evaluate.and_then(|e| e.get("holding")).map(misc::util::py_str).unwrap_or_else(|| "intraday".into());
        let eval_ctx = eval_key.as_deref().map(|k| EvaluationContext {
            key: Some(k),
            bars: &bars,
            holding: Some(&eval_holding),
            book: Some(&book),
            news: &news_items,
            levels: order_levels(evaluate),
            ..Default::default()
        });
        let flag = |k: &str| picker.and_then(|p| p.get(k)).map(dcore::pyjson::truthy).unwrap_or(false);
        let today_rank = today_of(&today);
        let pick_ctx = PickContext { bars: &bars, today: Some(&today_rank), rank: flag("rank"), suggest: flag("suggest"), book: Some(&book), news: &news_items };
        let o = DeskOptions {
            prev: Some(&prev),
            now: Some(clock),
            templates,
            custom,
            after_days,
            volatility_bars: Some(&bars),
            edge_window_days,
            events: &events,
            carry_context: Some(&carry),
            evaluation_context: eval_ctx.as_ref(),
            pick_context: Some(&pick_ctx),
            chain_expiry,
            strategy_expiry,
            ..Default::default()
        };
        let mut view = desk_view(&frame, use_cfg, &o).map_err(bad)?;
        add_chain_extras(&mut view, &frame, None, use_cfg);
        let m = view.as_object_mut().expect("the view is an object");
        m.insert("news".into(), news_panel);
        // Spot and VIX as the market stands now (they move with every step), so editing starts from there.
        market.insert("spot".into(), json!(dcore::num::py_round(frame.spot, 2)));
        market.insert("vix".into(), json!(dcore::num::py_round(frame.vix, 2)));
        m.insert("mode".into(), json!("synthetic"));
        m.insert("seed".into(), json!(seed));
        m.insert("market".into(), Value::Object(market));
        m.insert("market_defaults".into(), Value::Object(default_market()));
        let mut sim_state = sim_state;
        if let Some(s) = sim_state.as_object_mut() {
            s.insert("available".into(), json!(true));
            s.insert("message".into(), json!(message));
            s.insert("overnight".into(), Value::Array(plans));
            s.insert("overnight_decide_at".into(), json!(decide_at));
        }
        m.insert("simulator".into(), sim_state);
        Ok(view)
    }
}

#[allow(dead_code)]
fn _unused(_: &Book) {}
