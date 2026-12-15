//! Option selling desk: premium model, strategy ranker, suggestions, credit shadow, desk view and the trade
//! generator (ports of optionselling/{premium_model,ranker,suggest,algo_credit,desk,generator}.py and
//! training.chain_history).

pub mod premium_model;
pub mod ranker;
pub mod suggest;
pub mod training;
pub mod algo_credit;
pub mod desk;
pub mod generator;
