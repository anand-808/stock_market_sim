#![recursion_limit = "256"]
//! The opening-price model and its 9:10 auto run, the option price estimator and the algo paper trader:
//! ports of `opening.py`, `opening_auto.py`, `option_estimator.py` and `algo_auto.py`.

pub mod algo_auto;
pub mod algo_live;
pub mod algo_profiles;
pub mod btst_v2;
pub mod catch_up;
pub mod chart_live;
pub mod master_watch;
pub mod opening;
pub mod opening_auto;
pub mod option_estimator;
pub mod repeats;
pub mod stock_forecaster;
pub mod unseen;
pub mod util;
