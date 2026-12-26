//! Desk login, Telegram notifications, the order-flow footprint, the algo risk book, the numpy rule core and
//! the algo's trained trade models, ported from optionselling/ (desk_login.py, notify.py, footprint.py,
//! algo_risk.py, npcore.py, nprules.py, live_models.py).

pub mod algo_risk;
pub mod day_rules;
pub mod desk_login;

pub mod footprint;
pub mod live_models;
pub mod login_guard;
pub mod notify;
pub mod npcore;
pub mod nprules;
pub mod portfolio_risk;
pub mod totp;
pub mod util;
