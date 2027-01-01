//! `DeskState` (optionselling/webui.py): the synthetic market with its own clock, the live broker feed manager,
//! the paper simulator, SimLab, and SQLite replay.
//!
//! Locking. Python guards everything with one re-entrant `self.lock`. Here the mutable state is in one
//! [`Inner`] behind a plain mutex that every method takes once, for a short time, never while waiting on the
//! network and never twice (helpers take `&mut Inner`). The watchlist, the footprint book and the tick counter
//! have their own small locks so the broker's stream thread never waits on the desk. `lock` (a re-entrant mutex
//! of nothing) is the lock other crates' timers take around their own database work (Python passes them the
//! same RLock); the desk's own code never takes it while holding `inner`, so the two cannot deadlock.
//!
//! "Now" is injectable: [`DeskOptions::clock`] (the market's local time), `mono` (Python's
//! `time.monotonic`) and `wall` (`time.time`).

use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Weak};

use chrono::{Duration, NaiveDate};
use dcore::clock::{dt_iso, dt_iso_seconds, localize};
use dcore::{ChainFrame, Dt, Settings};
use feeds::feeds::{FeedResult, SyntheticFeed, SyntheticOptions};
use feeds::groww::{GrowwOptions, GrowwTrader};
use indexmap::IndexMap;
use misc::footprint::FootprintBook;
use misc::notify::Notifier;
use opening::algo_auto::AlgoAuto;
use opening::opening_auto::OpeningAuto;
use parking_lot::{Condvar, Mutex, ReentrantMutex};
use quant::util::Bar;
use rank::algo_credit::CreditShadow;
use rank::generator::{PaperTrader, TradeGenerator};
use serde_json::{json, Map, Value};
use sim::simlab::SimulationSession;
use sim::simulator::{Simulator, SimulatorOptions};
use store::chart_data::ChartBars;
use store::news::NewsSL;
use store::option_fetch::OptionMinutesAuto;
use store::telemetry::TelemetryStore;
use strat::buyer::RiskBook;
use decide::overnight::OvernightPlanner;

use crate::feed::{default_feed_factory, DeskFeed, FeedFactory};
use crate::helpers::{default_market, AWAY_LOG_LIMIT};

pub type Clock = Arc<dyn Fn() -> Dt + Send + Sync>;
pub type TimeFn = Arc<dyn Fn() -> f64 + Send + Sync>;
pub type GrowwFactory = Arc<dyn Fn(GrowwOptions) -> FeedResult<Arc<GrowwTrader>> + Send + Sync>;

/// `DeskState(cfg, db_path, seed, feed_factory=, groww_factory=, live_orders=)` and the injectable clocks.
#[derive(Clone, Default)]
pub struct DeskOptions {
    /// None: `cfg.sqlite_path`
    pub db_path: Option<String>,
    /// 7 when None
    pub seed: Option<i64>,
    pub feed_factory: Option<FeedFactory>,
    pub groww_factory: Option<GrowwFactory>,
    pub live_orders: bool,
    /// `now_local(cfg)` (the market's local time).
    pub clock: Option<Clock>,
    /// `time.monotonic()`.
    pub mono: Option<TimeFn>,
    /// `time.time()`.
    pub wall: Option<TimeFn>,
    /// Restore the broker and Groww connections from their files (Python always does).
    pub skip_broker_restore: bool,
}

/// The synthetic market's feed and the calls made to it since it was created, so a saved session can rebuild
/// it exactly (the feed's random state is not readable from outside its crate).
pub struct SynthMarket {
    pub feed: SyntheticFeed,
    /// how it was made: the reset's parameters
    pub made: Value,
    /// {"f": iso} fetches and {"a": {...}} adjustments, in order
    pub ops: Vec<Value>,
}

impl SynthMarket {
    pub fn new(params: &Map<String, Value>, seed: i64, expiry_base: NaiveDate, cfg: &Settings) -> SynthMarket {
        let f = |k: &str| params.get(k).and_then(Value::as_f64).unwrap_or(f64::NAN);
        let feed = SyntheticFeed::new(SyntheticOptions {
            spot: f("spot"),
            vix: f("vix"),
            strike_step: f("strike_step"),
            strikes_each_side: f("strikes_each_side") as i64,
            expiry_lead_days: vec![f("expiry_days") as i64, f("second_expiry_days") as i64],
            slope: f("slope"),
            curvature: f("curvature"),
            seed,
            move_spot: true,
            expiry_base: Some(expiry_base),
            cfg: cfg.clone(),
            ..Default::default()
        });
        let made = json!({"params": Value::Object(params.clone()), "seed": seed, "expiry_base": dcore::clock::date_iso(expiry_base)});
        SynthMarket { feed, made, ops: vec![] }
    }

    pub fn fetch(&mut self, now: &Dt) -> ChainFrame {
        self.ops.push(json!({"f": dt_iso(now)}));
        self.feed.frame(now)
    }

    /// The parameters `adjust` sets, logged.
    #[allow(clippy::too_many_arguments)]
    pub fn adjust(&mut self, spot: Option<f64>, vix: Option<f64>, strike_step: f64, each_side: i64, lead: (i64, i64), slope: f64, curvature: f64) {
        if let Some(s) = spot {
            self.feed.spot = s;
        }
        if let Some(v) = vix {
            self.feed.vix = v;
        }
        self.feed.strike_step = strike_step;
        self.feed.strikes_each_side = each_side;
        self.feed.expiry_lead_days = vec![lead.0, lead.1];
        self.feed.slope = slope;
        self.feed.curvature = curvature;
        self.ops.push(json!({"a": {"spot": spot, "vix": vix, "strike_step": strike_step, "strikes_each_side": each_side,
                                   "lead": [lead.0, lead.1], "slope": slope, "curvature": curvature}}));
    }

    pub fn to_json(&self) -> Value {
        json!({"made": self.made, "ops": self.ops})
    }

    /// Rebuild from [`SynthMarket::to_json`] by replaying every call.
    pub fn from_json(v: &Value, cfg: &Settings) -> Result<SynthMarket, String> {
        let made = v.get("made").ok_or("feed: no made")?;
        let params = made.get("params").and_then(Value::as_object).ok_or("feed: no params")?;
        let seed = made.get("seed").and_then(Value::as_i64).ok_or("feed: no seed")?;
        let base = made.get("expiry_base").and_then(Value::as_str).and_then(dcore::clock::parse_date).ok_or("feed: no expiry base")?;
        let mut m = SynthMarket::new(params, seed, base, cfg);
        for op in v.get("ops").and_then(Value::as_array).map(Vec::as_slice).unwrap_or(&[]) {
            if let Some(ts) = op.get("f").and_then(Value::as_str) {
                let now = dcore::clock::parse_dt(ts, cfg).ok_or("feed: bad time")?;
                m.fetch(&now);
            } else if let Some(a) = op.get("a") {
                let g = |k: &str| a.get(k).and_then(Value::as_f64);
                let lead = a.get("lead").and_then(Value::as_array).ok_or("feed: bad adjust")?;
                m.adjust(
                    g("spot"),
                    g("vix"),
                    g("strike_step").unwrap_or(dcore::underlyings::active().strike_step),
                    a.get("strikes_each_side").and_then(Value::as_i64).unwrap_or(20),
                    (lead[0].as_i64().unwrap_or(2), lead[1].as_i64().unwrap_or(9)),
                    g("slope").unwrap_or(-0.6),
                    g("curvature").unwrap_or(3.0),
                );
            }
        }
        Ok(m)
    }
}

/// The desk's mutable state (Python's DeskState attributes guarded by `self.lock`).
pub struct Inner {
    // synthetic market
    pub seed: i64,
    pub market: Map<String, Value>,
    pub clock: Dt,
    pub feed: SynthMarket,
    pub prev: Arc<ChainFrame>,
    pub frame: Arc<ChainFrame>,
    pub day_spots: BTreeMap<NaiveDate, Vec<f64>>,
    pub daily_bars: Arc<Vec<Bar>>,
    // paper trading
    pub sim: Simulator,
    pub generator: PaperTrader,
    pub sim_message: String,
    pub news: NewsSL,
    pub overnight: OvernightPlanner,
    pub simlab: SimulationSession,
    // live broker
    pub broker_name: String,
    pub live_feed: Option<Arc<dyn DeskFeed>>,
    pub live_frame: Option<Arc<ChainFrame>>,
    pub live_prev: Option<Arc<ChainFrame>>,
    pub live_last_fetch_wall: f64,
    pub index_cache: Option<(f64, Value)>,
    pub live_day_spots: BTreeMap<NaiveDate, Vec<f64>>,
    pub live_fallback_bars: Option<(NaiveDate, Arc<Vec<Bar>>)>,
    pub stored_bars_cache: Option<(String, Arc<Vec<Bar>>)>,
    pub own_bar_day: Option<NaiveDate>,
    pub own_bar_try: f64,
    pub track_day: Option<NaiveDate>,
    pub track_try: f64,
    pub track_cache: Option<(String, Value)>,
    pub groww_trader: Option<Arc<GrowwTrader>>,
    pub footprint_demo: Option<(NaiveDate, Arc<FootprintBook>)>,
    // background running
    pub autorun: Map<String, Value>,
    pub autorun_steps: i64,
    pub away_log: Vec<Value>,
    pub away_seq: i64,
    pub autorun_last_wall: f64,
    pub simlab_last_wall: f64,
    pub simlab_last_error: String,
    pub history_rotated_on: Option<NaiveDate>,
    pub history_autofetch_on: Option<NaiveDate>,
    pub history_backfill_on: Option<NaiveDate>,
    pub history_backfill_tried: HashSet<(NaiveDate, bool)>,
    pub guard_conn: Option<rusqlite::Connection>,
    pub guard_beat_wall: f64,
    pub guard_holder: Option<String>,
    pub guard_info: Value,
}

/// The desk.
pub struct DeskState {
    pub cfg: Settings,
    pub db_path: String,
    pub live_orders: bool,
    /// `self.sim.store` (one shared connection)
    pub store: Arc<TelemetryStore>,
    /// Python's `self.lock` as other crates' timers take it.
    pub lock: ReentrantMutex<()>,
    pub(crate) inner: Mutex<Inner>,
    pub(crate) watched: Mutex<IndexMap<String, Value>>,
    pub footprint: Arc<FootprintBook>,
    pub(crate) tick: Mutex<(i64, bool)>,
    pub(crate) tick_cv: Condvar,
    pub clock: Clock,
    pub mono: TimeFn,
    pub wall: TimeFn,
    pub(crate) feed_factory: FeedFactory,
    pub(crate) groww_factory: GrowwFactory,
    pub opening_auto: Arc<OpeningAuto>,
    pub algo_auto: Arc<AlgoAuto>,
    /// the Main algo: one book over every index (`crate::main_algo`)
    pub(crate) main: crate::main_algo::MainAlgo,
    pub option_minutes: Arc<OptionMinutesAuto>,
    pub credit_shadow: Arc<CreditShadow>,
    pub(crate) credit_lock: Arc<Mutex<()>>,
    pub(crate) notifier: Arc<Mutex<Option<Arc<Notifier>>>>,
    pub(crate) notify_settings_file: Mutex<Option<PathBuf>>,
    /// Telegram set up from Settings: the bot service's address (tests: a fake), the transport (None: the real
    /// one), the file a new setup is saved in, and whether the journal listener is in place.
    pub(crate) notify_base_url: Mutex<String>,
    pub(crate) notify_transport: Mutex<Option<Arc<dyn misc::notify::Transport>>>,
    pub(crate) notify_default_file: Mutex<Option<PathBuf>>,
    pub(crate) notify_listening: std::sync::atomic::AtomicBool,
    /// When the Telegram settings file was last looked at, and its modified time then (an index engine picks up
    /// the categories chosen on the Nifty desk's Settings this way).
    pub(crate) notify_file_seen: Mutex<(Option<std::time::Instant>, Option<std::time::SystemTime>)>,
    /// The other indices' engines behind this desk (the day's report reads their Algo data).
    pub hosted: Mutex<Option<Arc<server::hosted::HostedDesks>>>,
    /// Paper trades as a message each (true) or as the main desk's half-hourly digest (false, the default): the
    /// settings file's "paper" key, taken up with the categories.
    pub(crate) paper_each: std::sync::atomic::AtomicBool,
    pub(crate) track_replay: Arc<Mutex<Value>>,
    pub(crate) track_stop: Arc<AtomicBool>,
    pub(crate) background: AtomicBool,
    pub(crate) dirty: AtomicBool,
    pub(crate) history_auto: AtomicBool,
    pub(crate) history_fetching: AtomicBool,
    pub(crate) closed: AtomicBool,
    /// one order or one look at the real trades at a time (`real_trades`)
    pub(crate) real_turn: Mutex<()>,
    pub(crate) real_seq: std::sync::atomic::AtomicU64,
    /// the server's own check of trades on other instruments: when it last ran, and whether one runs now
    pub(crate) outright_last_wall: Mutex<f64>,
    pub(crate) outright_checking: AtomicBool,
    /// the calendar, the time without prices, the daily login (`upkeep`)
    pub(crate) upkeep: Mutex<crate::upkeep::Upkeep>,
    /// the shares behind the option names, from the broker's list of that day
    pub(crate) stock_equity_list: Mutex<Option<(NaiveDate, std::collections::HashMap<String, serde_json::Value>)>>,
    /// the stock pick books' last finished part of the day: (day, the morning's opening or the afternoon's closing)
    pub(crate) picker_done: Mutex<Option<(NaiveDate, bool)>>,
    /// the option expiries someone looked at lately, with when they last did (`live::want_expiries`)
    pub(crate) asked_expiries: Mutex<BTreeMap<NaiveDate, f64>>,
    /// a stock page's graphs, by code and range, with when they were read (`stock_chains`)
    pub(crate) graphs: Mutex<HashMap<(String, String), (std::time::Instant, Value)>>,
    /// the stocks that move the index, as last read (`index_map`)
    pub(crate) index_map: crate::index_map::IndexMap,
    pub(crate) picker_busy: AtomicBool,
    /// held while the live chain is fetched (`refresh_live_chain`): the last failure and when it ended
    pub(crate) chain_failed: Mutex<Option<(std::time::Instant, feeds::feeds::BrokerError)>>,
    /// the minute of the day the breakout plan's messages were last looked at
    pub(crate) plan_minute: std::sync::atomic::AtomicI64,
    /// the ban list and results dates the picks are checked against, as last read
    pub(crate) picker_dates: Mutex<Option<serde_json::Value>>,
    pub(crate) session_path: Mutex<Option<PathBuf>>,
    pub(crate) chart_bars: Mutex<Option<Arc<ChartBars>>>,
    /// Stands in for the logged-in INDstocks feed's candles (Python's `state._history_feed = ...`; tests).
    pub history_feed_override: Mutex<Option<Arc<dyn store::history_days::BrokerGet + Send + Sync>>>,
    /// The stock picker's daily candles and last picks (`stock_picks`).
    pub(crate) stock_picks_cache: Mutex<Option<crate::stock_picks::PicksCache>>,
    /// the last scan's answer, which is what a guest sees
    pub(crate) stock_picks_last: Mutex<Option<serde_json::Value>>,
    /// when a guest last had a desk without prices fetch some
    pub(crate) guest_tried: Mutex<Option<std::time::Instant>>,
    /// The broker files as this desk last read or wrote them, to pick up a token entered on the other desk.
    pub(crate) broker_stamps: Mutex<crate::live::BrokerStamps>,
    pub(crate) me: Weak<DeskState>,
}

pub fn default_groww_factory() -> GrowwFactory {
    Arc::new(|o: GrowwOptions| GrowwTrader::new(o).map(Arc::new))
}

impl DeskState {
    /// `DeskState(cfg, db_path, seed, ...)`.
    pub fn new(cfg: &Settings, o: DeskOptions) -> Result<Arc<DeskState>, String> {
        let cfg = cfg.clone();
        let db_path = o.db_path.clone().unwrap_or_else(|| cfg.sqlite_path.clone());
        let clock: Clock = o.clock.clone().unwrap_or_else(|| {
            let c = cfg.clone();
            Arc::new(move || dcore::clock::now_local(&c))
        });
        let mono: TimeFn = o.mono.clone().unwrap_or_else(|| Arc::new(dcore::clock::monotonic));
        let wall: TimeFn = o.wall.clone().unwrap_or_else(|| Arc::new(dcore::clock::wall_time));
        let store = Arc::new(TelemetryStore::open(Some(&db_path), &cfg).map_err(|e| e.to_string())?);
        let seed = o.seed.unwrap_or(7);
        let market = default_market();
        // reset(seed) runs before the simulator exists (as in Python)
        let now = clock();
        let (clk, feed, prev, frame, day_spots, daily_bars) = crate::market::fresh_market(&cfg, seed, &market, now);
        let sim_clock: sim::util::Clock = {
            let c = clock.clone();
            Arc::new(move || c())
        };
        let sim = Simulator::new(
            &cfg,
            SimulatorOptions {
                store: Some(store.clone()),
                mode: Some("manual".into()),
                risk: Some(RiskBook::new(None, &cfg, None)),
                clock: Some(sim_clock.clone()),
                ..Default::default()
            },
        )
        .map_err(|e| e.to_string())?;
        let generator = PaperTrader::new(TradeGenerator::basic(&cfg), None)?;
        let mut simlab = SimulationSession::new(&cfg);
        simlab.clock = Some(sim_clock);
        let inner = Inner {
            seed,
            market,
            clock: clk,
            feed,
            prev,
            frame,
            day_spots,
            daily_bars,
            sim,
            generator,
            sim_message: String::new(),
            news: NewsSL::new(vec![], None, &cfg),
            overnight: OvernightPlanner::new(None, &cfg, Default::default(), None),
            simlab,
            broker_name: "indstocks".into(),
            live_feed: None,
            live_frame: None,
            live_prev: None,
            live_last_fetch_wall: 0.0,
            index_cache: None,
            live_day_spots: BTreeMap::new(),
            live_fallback_bars: None,
            stored_bars_cache: None,
            own_bar_day: None,
            own_bar_try: 0.0,
            track_day: None,
            track_try: 0.0,
            track_cache: None,
            groww_trader: None,
            footprint_demo: None,
            autorun: match json!({"on": false, "pace": "fast"}) {
                Value::Object(m) => m,
                _ => unreachable!(),
            },
            autorun_steps: 0,
            away_log: vec![],
            away_seq: 0,
            autorun_last_wall: 0.0,
            simlab_last_wall: 0.0,
            simlab_last_error: String::new(),
            history_rotated_on: None,
            history_autofetch_on: None,
            history_backfill_on: None,
            history_backfill_tried: HashSet::new(),
            guard_conn: None,
            guard_beat_wall: 0.0,
            guard_holder: None,
            guard_info: json!({}),
        };
        let boxed = |c: &Clock| -> Box<dyn Fn() -> Dt + Send + Sync> {
            let c = c.clone();
            Box::new(move || c())
        };
        let state = Arc::new_cyclic(|me| DeskState {
            opening_auto: Arc::new(OpeningAuto::new(cfg.clone(), Some(boxed(&clock)))),
            algo_auto: {
                let a = AlgoAuto::new(cfg.clone(), Some(boxed(&clock)));
                a.set_rank_kit(Arc::new(crate::algo_kit::DeskRankKit));
                Arc::new(a)
            },
            main: Default::default(),
            option_minutes: Arc::new(OptionMinutesAuto::new(&cfg, Some(boxed(&clock)))),
            credit_shadow: Arc::new(CreditShadow::new(&cfg, Some(boxed(&clock)))),
            credit_lock: Arc::new(Mutex::new(())),
            cfg,
            db_path,
            live_orders: o.live_orders,
            store,
            lock: ReentrantMutex::new(()),
            inner: Mutex::new(inner),
            watched: Mutex::new(IndexMap::new()),
            footprint: Arc::new(FootprintBook::new()),
            tick: Mutex::new((0, false)),
            tick_cv: Condvar::new(),
            clock,
            mono,
            wall,
            feed_factory: o.feed_factory.clone().unwrap_or_else(default_feed_factory),
            groww_factory: o.groww_factory.clone().unwrap_or_else(default_groww_factory),
            notifier: Arc::new(Mutex::new(None)),
            notify_settings_file: Mutex::new(None),
            notify_base_url: Mutex::new(misc::notify::TELEGRAM_BASE.to_string()),
            notify_transport: Mutex::new(None),
            notify_default_file: Mutex::new(None),
            notify_listening: std::sync::atomic::AtomicBool::new(false),
            notify_file_seen: Mutex::new((None, None)),
            hosted: Mutex::new(None),
            paper_each: std::sync::atomic::AtomicBool::new(false),
            track_replay: Arc::new(Mutex::new(json!({"state": "idle", "done": 0, "total": 0, "written": 0}))),
            track_stop: Arc::new(AtomicBool::new(false)),
            background: AtomicBool::new(false),
            dirty: AtomicBool::new(false),
            history_auto: AtomicBool::new(false),
            history_fetching: AtomicBool::new(false),
            closed: AtomicBool::new(false),
            real_turn: Mutex::new(()),
            real_seq: Default::default(),
            outright_last_wall: Mutex::new(0.0),
            outright_checking: AtomicBool::new(false),
            upkeep: Mutex::new(Default::default()),
            stock_equity_list: Mutex::new(None),
            picker_done: Mutex::new(None),
            graphs: Mutex::new(HashMap::new()),
            asked_expiries: Mutex::new(BTreeMap::new()),
            index_map: Default::default(),
            picker_busy: AtomicBool::new(false),
            chain_failed: Mutex::new(None),
            plan_minute: std::sync::atomic::AtomicI64::new(-1),
            picker_dates: Mutex::new(None),
            session_path: Mutex::new(None),
            chart_bars: Mutex::new(None),
            history_feed_override: Mutex::new(None),
            stock_picks_cache: Mutex::new(None),
            stock_picks_last: Mutex::new(None),
            guest_tried: Mutex::new(None),
            broker_stamps: Mutex::new(crate::live::BrokerStamps::default()),
            me: me.clone(),
        });
        if !o.skip_broker_restore {
            state.restore_broker_state();
            state.restore_groww_state();
        }
        Ok(state)
    }

    /// `now_local(self.cfg)`
    pub fn now(&self) -> Dt {
        localize((self.clock)(), &self.cfg)
    }

    /// The practice market's clock (`state.clock`).
    pub fn market_clock(&self) -> Dt {
        self.inner.lock().clock
    }

    /// The practice market's current chain (`state.frame`).
    pub fn market_frame(&self) -> Arc<ChainFrame> {
        self.inner.lock().frame.clone()
    }

    /// Run `f` with the desk's state locked (tests and tools reach `state.simlab`, `state.away_log`... this way).
    pub fn with_inner<R>(&self, f: impl FnOnce(&mut Inner) -> R) -> R {
        f(&mut self.inner.lock())
    }

    pub fn arc(&self) -> Arc<DeskState> {
        self.me.upgrade().expect("the desk is alive")
    }

    pub fn memory_db(&self) -> bool {
        self.db_path == ":memory:"
    }

    pub fn is_background(&self) -> bool {
        self.background.load(Ordering::SeqCst)
    }

    pub fn mark_dirty(&self) {
        self.dirty.store(true, Ordering::SeqCst);
    }

    /// `TelemetryStore(self.db_path, self.cfg)`: a store of its own (a fresh connection; `:memory:` is a fresh,
    /// empty database as in Python).
    pub fn fresh_store(&self) -> Result<TelemetryStore, String> {
        TelemetryStore::open(Some(&self.db_path), &self.cfg).map_err(|e| e.to_string())
    }

    /// A store to read from: the shared one for a database file (the same data as a fresh connection), a fresh
    /// one for `:memory:`.
    pub fn read_store(&self) -> Result<Arc<TelemetryStore>, String> {
        if self.memory_db() {
            Ok(Arc::new(self.fresh_store()?))
        } else {
            Ok(self.store.clone())
        }
    }

    /// Wake the live stream's waiters (a new tick or a synthetic step).
    pub fn bump_tick(&self) {
        let mut t = self.tick.lock();
        t.0 += 1;
        self.tick_cv.notify_all();
    }

    pub fn tick_seq(&self) -> i64 {
        self.tick.lock().0
    }

    // ---- notifications ------------------------------------------------------------------------

    /// Send journal records (trades, alerts, news, generator) and desk events to Telegram.
    pub fn set_notifier(&self, notifier: Option<Arc<Notifier>>, settings_file: Option<PathBuf>) {
        if let Some(f) = &settings_file {
            self.paper_each.store(misc::notify::paper_each_in(Some(f), None), std::sync::atomic::Ordering::SeqCst);
        }
        *self.notify_settings_file.lock() = settings_file;
        if notifier.is_some() && !self.notify_listening.swap(true, std::sync::atomic::Ordering::SeqCst) {
            // One listener for the desk's life: it sends through whichever notifier is set now, so Telegram can be
            // set up, changed or removed from Settings without a restart.
            let slot = self.notifier.clone();
            self.inner.lock().sim.listeners.push(Box::new(move |r: &Value| {
                let n = slot.lock().clone();
                if let Some(n) = n {
                    misc::notify::journal_listener(n)(r);
                }
                Ok(())
            }));
        }
        *self.notifier.lock() = notifier;
    }

    /// Where Telegram set up from Settings goes: the bot service's address, the file it is saved in, and (tests)
    /// the transport that stands for Telegram.
    pub fn set_notify_setup(&self, base_url: &str, default_file: Option<PathBuf>, transport: Option<Arc<dyn misc::notify::Transport>>) {
        *self.notify_base_url.lock() = base_url.to_string();
        *self.notify_default_file.lock() = default_file;
        *self.notify_transport.lock() = transport;
    }

    /// Whether this desk is an index engine behind the Nifty desk.
    pub fn is_engine() -> bool {
        std::env::var("OPTIONSELLING_INTERNAL_KEY").is_ok_and(|k| !k.trim().is_empty())
    }

    /// Takes up a change of the categories in the Telegram settings file (at most once a minute).
    fn refresh_categories(&self, n: &Notifier) {
        let Some(file) = self.notify_settings_file.lock().clone() else { return };
        {
            let mut seen = self.notify_file_seen.lock();
            if seen.0.is_some_and(|t| t.elapsed() < std::time::Duration::from_secs(60)) {
                return;
            }
            seen.0 = Some(std::time::Instant::now());
            let modified = std::fs::metadata(&file).and_then(|m| m.modified()).ok();
            if modified.is_none() || modified == seen.1 {
                return;
            }
            let first = seen.1.is_none();
            seen.1 = modified;
            if first {
                return; // as loaded at start
            }
        }
        self.paper_each.store(misc::notify::paper_each_in(Some(&file), None), std::sync::atomic::Ordering::SeqCst);
        if let Ok(Some(tg)) = misc::notify::load_telegram(Some(&file), None) {
            let chosen: Vec<(String, bool)> =
                misc::notify::CATEGORIES.iter().map(|(c, _)| (c.to_string(), tg.categories.contains(*c))).collect();
            let _ = n.set_categories(&chosen);
        }
    }

    /// Whether paper trades go out one message each (the settings file's "paper": "each").
    pub fn paper_each(&self) -> bool {
        self.paper_each.load(std::sync::atomic::Ordering::SeqCst)
    }

    /// A message that the quieter way leaves out: a paper trade's own entry or exit (the main desk's half-hourly
    /// digest has it), and another index's opening-model messages (the Nifty desk's stay).
    pub fn quieted(category: &str, key: Option<&str>, engine: bool) -> bool {
        let k = key.unwrap_or("");
        (category == "algo" && ["algo-open-", "algo-close-", "live-open-", "live-close-"].iter().any(|p| k.starts_with(p)))
            || (category == "opening" && engine && k.starts_with("opening-"))
    }

    pub fn notify_text(&self, category: &str, text: &str, key: Option<&str>, cooldown: Option<f64>) {
        // nothing a guest looks at is news for the desk's owner
        if dcore::guest::on() {
            return;
        }
        // one broker token for every index: the Nifty desk tells about it, not each engine
        if category == "feed" && key.is_some_and(|k| k.starts_with("token-")) && Self::is_engine() {
            return;
        }
        let n = self.notifier.lock().clone();
        if let Some(n) = n {
            self.refresh_categories(&n);
            if !self.paper_each() && Self::quieted(category, key, Self::is_engine()) {
                return;
            }
            if let Err(e) = n.notify(category, text, key, cooldown) {
                log::error!("notification failed: {e}");
            }
        }
    }
}

/// Marks a line of "While you were away" as the Stocks side's own ([`Inner::note`]'s `extra`).
pub fn on_stocks() -> (&'static str, Value) {
    ("book", json!("stocks"))
}

impl Inner {
    /// Remember something that happened in the background, for the "while you were away" card.
    pub fn note(&mut self, wall_now: &Dt, kind: &str, text: &str, extra: Vec<(&str, Value)>) {
        if dcore::guest::on() {
            return;
        }
        self.away_seq += 1;
        let mut m = Map::new();
        m.insert("seq".into(), json!(self.away_seq));
        m.insert("wall".into(), json!(dt_iso_seconds(wall_now)));
        m.insert("clock".into(), json!(dt_iso(&self.clock)));
        m.insert("kind".into(), json!(kind));
        m.insert("text".into(), json!(text));
        for (k, v) in extra {
            m.insert(k.into(), v);
        }
        self.away_log.push(Value::Object(m));
        if self.away_log.len() > AWAY_LOG_LIMIT {
            let cut = self.away_log.len() - AWAY_LOG_LIMIT;
            self.away_log.drain(..cut);
        }
    }

    /// `self.today()`: the market's day so far.
    pub fn today_bar(&self) -> Bar {
        let day = self.clock.date_naive();
        let fallback = [self.frame.spot];
        let spots: &[f64] = match self.day_spots.get(&day) {
            Some(s) if !s.is_empty() => s,
            _ => &fallback,
        };
        Bar {
            day: dcore::clock::date_iso(day),
            open: spots[0],
            high: py_max_all(spots),
            low: py_min_all(spots),
            close: spots[spots.len() - 1],
            vix_close: None,
            source: String::new(),
        }
    }
}

/// `max(list)` / `min(list)` with Python's first-wins comparison.
pub fn py_max_all(xs: &[f64]) -> f64 {
    let mut best = xs[0];
    for &x in &xs[1..] {
        if x > best {
            best = x;
        }
    }
    best
}

pub fn py_min_all(xs: &[f64]) -> f64 {
    let mut best = xs[0];
    for &x in &xs[1..] {
        if x < best {
            best = x;
        }
    }
    best
}

pub fn days(n: i64) -> Duration {
    Duration::days(n)
}

#[cfg(test)]
mod quieter_tests {
    use super::DeskState;

    #[test]
    fn the_quieter_way_leaves_out_paper_trades_and_other_indices_opening_messages() {
        for k in ["algo-open-5", "algo-close-5", "live-open-3-4", "live-close-9"] {
            assert!(DeskState::quieted("algo", Some(k), false) && DeskState::quieted("algo", Some(k), true), "{k}");
        }
        // kept: the day report, the digest, warnings, and the Nifty desk's opening model
        for k in ["algo-report-2026-12-28", "algo-digest-202612281000", "algo-preopen-2026-12-28", "algo-stale-2026-12-28", "algo-fail-2026122810"] {
            assert!(!DeskState::quieted("algo", Some(k), false), "{k}");
        }
        assert!(!DeskState::quieted("opening", Some("opening-predict-2026-12-28"), false));
        assert!(DeskState::quieted("opening", Some("opening-predict-2026-12-28"), true));
        assert!(!DeskState::quieted("opening", Some("plan 2026-12-28 morning"), false));
        // safety messages are never left out
        for (c, k) in [("feed", "token-missing-1"), ("alerts", "real-1-true"), ("alerts", "gap-1"), ("generator", ""), ("login", ""), ("trades", "exit-S1")] {
            assert!(!DeskState::quieted(c, Some(k), true) && !DeskState::quieted(c, Some(k), false), "{c} {k}");
        }
    }
}
