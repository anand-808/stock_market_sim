//! The desk (`DeskState` from optionselling/webui.py) behind the HTTP server's [`server::Desk`] trait, and the
//! pieces of the `optionselling-rs` binary.

#[cfg(unix)]
pub mod backup_page;
pub mod feed;
pub mod helpers;
pub mod market;
pub mod state;
pub mod live;
pub mod groww_orders;
pub mod simlab;
pub mod journal;
pub mod auto_login;
pub mod background;
pub mod breakout_plan;
pub mod catch_up;
pub mod pages;
pub mod session;
pub mod merge;
pub mod desk_impl;
pub mod algo_kit;
pub mod risk;
pub mod indices;
pub mod main_algo;
pub mod main_book;
pub mod stock_chains;
pub mod stock_picks;
pub mod stock_book;
pub mod index_map;
pub mod real_trades;
pub mod recorders;
pub mod upkeep;
