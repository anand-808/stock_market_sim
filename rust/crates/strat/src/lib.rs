//! Strategy definitions, the buyer rules and risk book, the buyer edge check, the carry (BTST / swing)
//! decision and the exit manager, ported from optionselling/ (strategies.py, buyer.py, edge.py, carry.py,
//! exits.py), one module each.

pub mod strategies;
pub mod buyer;
pub mod edge;
pub mod carry;
pub mod exits;
pub mod persist;
