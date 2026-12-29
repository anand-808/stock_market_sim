//! Shared core of the Rust desk. Each module mirrors the Python module of the same name in
//! `optionselling/`; `num` and `pyrand` give Python- and numpy-identical numerics and random numbers.

pub mod backends;
pub mod calendar;
pub mod calibration;
pub mod charges;
pub mod clock;
pub mod config;
pub mod costs;
pub mod fills;
pub mod gaps;
pub mod guest;
pub mod model;
pub mod num;
pub mod private_files;
pub mod pyjson;
pub mod pyrand;
pub mod tgfmt;
pub mod trained;
pub mod underlyings;
mod ziggurat;

pub use chrono;
pub use clock::{Dt, Holidays};
pub use config::{default_settings, Settings};
pub use model::{ChainFrame, ChainRow, Event, Kind};
pub use serde_json;
