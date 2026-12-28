//! The option chain's far strikes on a live desk: shown on the page with the change on the day, kept out of everything
//! the models read, and used to mark the simulator's own trades.

mod common;

use std::sync::Arc;

use app::feed::DeskFeed;
use common::*;
use dcore::clock::Dt;
use dcore::model::{strike_key, ChainFrame, ChainRow, Kind};
use feeds::feeds::{ChainExtra, FeedResult, SyntheticFeed, SyntheticOptions};
use serde_json::{json, Value};

/// A practice market's frame, and far strikes every 50 points for 30 more steps each side of it.
struct FarFeed {
    frame: ChainFrame,
    extra: Arc<ChainExtra>,
    /// strikes the broker sends no chain for, only quotes
    beyond: bool,
}

impl FarFeed {
    fn new(now: &Dt) -> FarFeed {
        let frame = SyntheticFeed::new(SyntheticOptions { spot: 24000.0, seed: 7, ..Default::default() }).frame(now);
        let e = frame.expiries()[0];
        let strikes = frame.strikes(e);
        let mut x = ChainExtra::default();
        for i in 1..=30 {
            for (strike, kind) in [(strikes[strikes.len() - 1] + 50.0 * i as f64, Kind::Upper), (strikes[0] - 50.0 * i as f64, Kind::Lower)] {
                x.far.push(ChainRow { ltp: 3.0, bid: 2.9, ask: 3.1, oi: 900.0, volume: 40.0, ..ChainRow::new(e, strike, kind) });
                x.prev_close.insert((strike_key(strike), kind), 4.0);
                x.prev_oi.insert((strike_key(strike), kind), 600.0);
            }
        }
        FarFeed { frame, extra: Arc::new(x), beyond: false }
    }
}

impl DeskFeed for FarFeed {
    fn name(&self) -> String {
        "indstocks".into()
    }
    fn fetch_frame(&self, now: &Dt) -> FeedResult<ChainFrame> {
        Ok(ChainFrame { ts: *now, ..self.frame.clone() })
    }
    fn status(&self) -> Value {
        json!({})
    }
    fn chain_extra(&self, expiry: chrono::NaiveDate) -> Option<Arc<ChainExtra>> {
        (expiry == self.frame.expiries()[0]).then(|| self.extra.clone())
    }
    fn fno_contracts(&self) -> Option<Arc<app::feed::FnoMap>> {
        let e = self.frame.expiries()[0];
        self.beyond.then(|| Arc::new([30_000.0, 31_000.0].iter().map(|k| ((e, strike_key(*k), Kind::Upper), json!({"id": format!("{k}")}))).collect()))
    }
    fn fetch_quotes(&self, instruments: &[Value]) -> FeedResult<Option<Vec<Option<Value>>>> {
        // the second one has only yesterday's close
        Ok(Some(instruments.iter().map(|i| Some(json!({"ltp": 0.6, "bid": 0.5, "ask": 0.6, "stream": if i["id"] == "30000" { "rest" } else { "close" }}))).collect()))
    }
}

#[test]
fn far_strikes_show_and_mark_but_stay_out_of_the_models() {
    let dir = TmpDir::new("far-chain");
    let d = desk(&dir, 7);
    let feed = Arc::new(FarFeed::new(&d.now()));
    let live = json!({"source": {"mode": "live", "action": "none"}});
    d.with_inner(|g| g.live_feed = Some(Arc::new(FarFeed { frame: feed.frame.clone(), extra: Arc::default(), beyond: false })));
    let plain = post_view(&d, live.clone());
    assert_eq!(plain["mode"], "live", "{}", plain["error"]);
    d.with_inner(|g| g.live_feed = Some(feed.clone()));
    let v = post_view(&d, live);

    // the usual strikes and what is worked out from the chain are the same with and without the far strikes
    assert_eq!(v["chain"], plain["chain"]);
    assert_eq!(v["features"], plain["features"]);
    let far = v["chain_far"].as_array().unwrap();
    assert_eq!(far.len(), plain["chain_far"].as_array().unwrap().len() + 60);
    let top = feed.extra.far.iter().map(|r| r.strike).fold(0.0, f64::max);
    let row = far.iter().find(|r| f(&r["strike"]) == top).unwrap();
    let cell = &row["upper"];
    assert!(approx(f(&cell["ltp"]), 3.0) && approx(f(&cell["day_change_pct"]), -25.0) && approx(f(&cell["day_oi_change_pct"]), 50.0), "{cell}");
    assert!(row["lower"].is_null());

    // a trade on that strike is marked at its own price, not the model's
    let e = feed.frame.expiries()[0].to_string();
    let leg = json!({"kind": "U", "side": "direct", "strike": top, "expiry": e, "units": 1, "entry": 3.0});
    let s = post(&d, "/data/simlab", &json!({"action": "execute", "title": "Far", "legs": [leg], "source_mode": "live", "live_mode": true}));
    // (its first price too: a model price before the live one would have hit the SL at once)
    assert_eq!((s["positions"][0]["status"].as_str(), f(&s["positions"][0]["legs"][0]["mark"])), (Some("open"), 3.0), "{}", s["positions"]);
    let mark = d.with_inner(|g| g.simlab.positions[0].legs[0].live_mark);
    assert_eq!(mark, Some(3.0));

    // a second one while the first is open, as the page sends it (with the option's IV)
    let bottom = feed.extra.far.iter().map(|r| r.strike).fold(f64::INFINITY, f64::min);
    let cell = &far.iter().find(|r| f(&r["strike"]) == bottom).unwrap()["lower"];
    let leg = json!({"kind": "L", "side": "direct", "strike": bottom, "expiry": e, "units": 1, "entry": 3.0, "entry_iv": cell["iv"]});
    let s = post(&d, "/data/simlab", &json!({"action": "execute", "title": "Far 2", "legs": [leg], "source_mode": "live", "live_mode": true}));
    assert_eq!((s["positions"][1]["status"].as_str(), f(&s["positions"][1]["legs"][0]["mark"])), (Some("open"), 3.0), "{}", s["positions"]);
}

/// The algo's open trades get a price for any strike they hold; the chain they choose from stays as it was.
#[test]
fn the_algos_open_trades_are_priced_beyond_the_chain() {
    use opening::algo_auto::AlgoDesk;
    use opening::catch_up::contract;
    let dir = TmpDir::new("far-algo");
    let d = desk(&dir, 7);
    let mut feed = FarFeed::new(&d.now());
    feed.beyond = true;
    let (e, frame) = (feed.frame.expiries()[0], feed.frame.clone());
    let top = feed.extra.far.iter().map(|r| r.strike).fold(0.0, f64::max);
    d.with_inner(|g| g.live_feed = Some(Arc::new(feed)));
    let algo = app::background::AlgoAdapter(d.clone());
    let seen = algo.live_frame().unwrap().unwrap();
    assert_eq!(seen.rows.len(), frame.rows.len());
    let far = contract(e, top, true);
    let (quoted, closed, unknown) = (contract(e, 30_000.0, true), contract(e, 31_000.0, true), contract(e, 32_000.0, true));
    let got = algo.held_quotes(&[far, quoted, closed, unknown]);
    assert_eq!(got.len(), 2, "{got:?}");
    assert!(approx(got[&far].mid, 3.0) && approx(got[&quoted].mid, 0.55), "{got:?}");
}
