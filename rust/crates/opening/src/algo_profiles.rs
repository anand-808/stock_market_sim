//! Saved algo profiles: complete settings for the algo, each with the test it came from (algo_profiles.py).
//!
//! Profile 1: the intraday trade model inside the user's limits (0R bar). Profile 2: the multi-day strategy model
//! (above 0.25R) and the BTST model (above 0R), at most 1 trade a day. Profile 3: hedged trades only, mostly
//! option buying. Profile 4: Profile 2 plus the intraday model's trades (above 0.1R, up to 3 a day). Profile 5:
//! every model on its own capital with no trade-count rules, plus naked selling and naked buying books.
//!
//! Each profile's "live" entry is what the desk's live simulators (algo_live) run. Paper only: no profile
//! places orders. The data is the Python dict, kept as JSON (algo_profiles.json, written from the Python module)
//! with its keys in the same order.

use indexmap::IndexMap;
use once_cell::sync::Lazy;
use serde_json::Value;

static PROFILES_JSON: &str = include_str!("algo_profiles.json");

/// `PROFILES`: profile number -> its settings, in number order.
pub static PROFILES: Lazy<IndexMap<i64, Value>> = Lazy::new(|| {
    let raw: serde_json::Map<String, Value> = serde_json::from_str(PROFILES_JSON).expect("algo_profiles.json");
    // every profile trades within this process's own capital (each index has its own; Rs 2.5 lakh by default)
    let cap = dcore::underlyings::algo_capital();
    raw.into_iter()
        .map(|(k, mut v)| {
            if cap != dcore::underlyings::DEFAULT_ALGO_CAPITAL {
                if let Some(o) = v.as_object_mut().filter(|o| o.contains_key("capital")) {
                    o.insert("capital".into(), serde_json::json!(cap));
                }
            }
            (k.parse::<i64>().expect("a profile number"), v)
        })
        .collect()
});

/// `profile(n)`: one profile's settings (None for an unknown number, Python's KeyError).
pub fn profile(n: i64) -> Option<&'static Value> {
    PROFILES.get(&n)
}
