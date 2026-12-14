//! `serde` forms of types from crates that do not derive it (dcore, quant), for saving the desk's session.
//! Use with `#[serde(with = "...")]`.

use std::sync::Arc;

use dcore::costs::CostModel;
use dcore::model::Kind;
use indexmap::IndexMap;
use quant::fall_response::{FallResponseTable, FallRules, LocationScale};
use quant::pricing::Greeks;
use quant::regime::HiddenMarkovModel;
use quant::volatility::{AsymmetricParams, GJRGARCHForecaster};
use serde::{Deserialize, Deserializer, Serialize, Serializer};
use serde_json::Value;

pub use store::persist::{from_value, to_value, SettingsDef};

#[derive(Serialize, Deserialize)]
#[serde(remote = "Kind")]
pub enum KindDef {
    Upper,
    Lower,
}

#[derive(Serialize, Deserialize)]
#[serde(remote = "Greeks")]
pub struct GreeksDef {
    pub delta: f64,
    pub gamma: f64,
    pub theta: f64,
    pub vega: f64,
}

#[derive(Serialize, Deserialize)]
#[serde(remote = "CostModel")]
pub struct CostModelDef {
    pub fee_per_order: f64,
    pub levy_pct: f64,
    pub slippage_points: f64,
}

#[derive(Serialize, Deserialize)]
#[serde(remote = "FallRules")]
pub struct FallRulesDef {
    pub vix_warn_points: f64,
    pub warn_multiple: f64,
    pub fail_multiple: f64,
    pub scale_paths: bool,
    pub tighten_multiple: f64,
    pub exit_multiple: f64,
    pub keep: f64,
}

#[derive(Serialize, Deserialize)]
#[serde(remote = "LocationScale")]
pub struct LocationScaleDef {
    pub loc: [f64; 3],
    pub scale: [f64; 3],
    pub z: [f64; 5],
    pub n: i64,
    pub falls: i64,
    pub se_fall: f64,
    pub log: bool,
    pub scale_floor: f64,
}

#[derive(Serialize, Deserialize)]
struct LocationScaleW(#[serde(with = "LocationScaleDef")] LocationScale);

#[derive(Serialize, Deserialize)]
struct FallTableS {
    study: Value,
    regressions: IndexMap<String, IndexMap<String, LocationScaleW>>,
    meta: Value,
    min_count: i64,
}

impl FallTableS {
    fn of(t: &FallResponseTable) -> FallTableS {
        FallTableS {
            study: t.study.clone(),
            regressions: t
                .regressions
                .iter()
                .map(|(k, m)| (k.clone(), m.iter().map(|(k2, ls)| (k2.clone(), LocationScaleW(ls.clone()))).collect()))
                .collect(),
            meta: t.meta.clone(),
            min_count: t.min_count,
        }
    }

    fn table(self) -> FallResponseTable {
        FallResponseTable {
            study: self.study,
            regressions: self.regressions.into_iter().map(|(k, m)| (k, m.into_iter().map(|(k2, w)| (k2, w.0)).collect())).collect(),
            meta: self.meta,
            min_count: self.min_count,
        }
    }
}

/// `Option<Arc<FallResponseTable>>`.
pub mod opt_fall_table {
    use super::*;

    pub fn serialize<S: Serializer>(t: &Option<Arc<FallResponseTable>>, s: S) -> Result<S::Ok, S::Error> {
        t.as_deref().map(FallTableS::of).serialize(s)
    }

    pub fn deserialize<'de, D: Deserializer<'de>>(d: D) -> Result<Option<Arc<FallResponseTable>>, D::Error> {
        Ok(Option::<FallTableS>::deserialize(d)?.map(|t| Arc::new(t.table())))
    }
}

#[derive(Serialize, Deserialize)]
struct HmmS {
    k: usize,
    n_init: usize,
    max_iter: usize,
    tol: f64,
    seed: u64,
    vol_floor: f64,
    center: [f64; 3],
    scale: [f64; 3],
    means: Vec<[f64; 3]>,
    vols: Vec<[f64; 3]>,
    trans: Vec<f64>,
    start: Vec<f64>,
    loglik: f64,
    names: Vec<(usize, String)>,
    trend_split: Option<f64>,
}

/// `Option<HiddenMarkovModel>`.
pub mod opt_hmm {
    use super::*;

    pub fn serialize<S: Serializer>(m: &Option<HiddenMarkovModel>, s: S) -> Result<S::Ok, S::Error> {
        m.as_ref()
            .map(|m| HmmS {
                k: m.k,
                n_init: m.n_init,
                max_iter: m.max_iter,
                tol: m.tol,
                seed: m.seed,
                vol_floor: m.vol_floor,
                center: m.center,
                scale: m.scale,
                means: m.means.clone(),
                vols: m.vols.clone(),
                trans: m.trans.clone(),
                start: m.start.clone(),
                loglik: m.loglik,
                names: m.names.clone(),
                trend_split: m.trend_split,
            })
            .serialize(s)
    }

    pub fn deserialize<'de, D: Deserializer<'de>>(d: D) -> Result<Option<HiddenMarkovModel>, D::Error> {
        Ok(Option::<HmmS>::deserialize(d)?.map(|m| HiddenMarkovModel {
            k: m.k,
            n_init: m.n_init,
            max_iter: m.max_iter,
            tol: m.tol,
            seed: m.seed,
            vol_floor: m.vol_floor,
            center: m.center,
            scale: m.scale,
            means: m.means,
            vols: m.vols,
            trans: m.trans,
            start: m.start,
            loglik: m.loglik,
            names: m.names,
            trend_split: m.trend_split,
        }))
    }
}

#[derive(Serialize, Deserialize)]
struct GjrS {
    /// (omega, alpha, lean, beta)
    params: Option<(f64, f64, f64, f64)>,
    next_vol: f64,
}

/// `Option<GJRGARCHForecaster>`.
pub mod opt_gjr {
    use super::*;

    pub fn serialize<S: Serializer>(m: &Option<GJRGARCHForecaster>, s: S) -> Result<S::Ok, S::Error> {
        m.as_ref()
            .map(|m| GjrS { params: m.params.map(|p| (p.omega, p.alpha, p.lean, p.beta)), next_vol: m.next_vol })
            .serialize(s)
    }

    pub fn deserialize<'de, D: Deserializer<'de>>(d: D) -> Result<Option<GJRGARCHForecaster>, D::Error> {
        Ok(Option::<GjrS>::deserialize(d)?.map(|m| GJRGARCHForecaster {
            params: m.params.map(|(omega, alpha, lean, beta)| AsymmetricParams { omega, alpha, lean, beta }),
            next_vol: m.next_vol,
        }))
    }
}

/// A `&'static str` field that holds one of a fixed set of names (`StrikeRule.mode` and the like).
pub fn static_name<'de, D: Deserializer<'de>>(d: D, names: &[&'static str]) -> Result<&'static str, D::Error> {
    let s = String::deserialize(d)?;
    names.iter().find(|n| **n == s).copied().ok_or_else(|| serde::de::Error::custom(format!("unknown name {s:?}")))
}

#[derive(Serialize, Deserialize)]
#[serde(remote = "dcore::ChainRow")]
pub struct ChainRowDef {
    pub expiry: chrono::NaiveDate,
    pub strike: f64,
    #[serde(with = "KindDef")]
    pub kind: Kind,
    pub ltp: f64,
    pub bid: f64,
    pub ask: f64,
    pub bid_qty: f64,
    pub ask_qty: f64,
    pub volume: f64,
    pub oi: f64,
    pub iv: f64,
}

#[derive(Serialize, Deserialize)]
struct ChainRowW(#[serde(with = "ChainRowDef")] dcore::ChainRow);

#[derive(Serialize)]
struct FrameRef<'a> {
    ts: &'a dcore::Dt,
    spot: f64,
    rows: Vec<RowRef<'a>>,
    futures: f64,
    vix: f64,
    source: &'a str,
}

struct RowRef<'a>(&'a dcore::ChainRow);

impl Serialize for RowRef<'_> {
    fn serialize<S: Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        ChainRowDef::serialize(self.0, s)
    }
}

#[derive(Deserialize)]
struct FrameS {
    ts: dcore::Dt,
    spot: f64,
    rows: Vec<ChainRowW>,
    futures: f64,
    vix: f64,
    source: String,
}

/// `Option<Arc<ChainFrame>>`.
pub mod opt_arc_frame {
    use super::*;
    use dcore::ChainFrame;

    pub fn serialize<S: Serializer>(f: &Option<Arc<ChainFrame>>, s: S) -> Result<S::Ok, S::Error> {
        f.as_deref()
            .map(|f| FrameRef {
                ts: &f.ts,
                spot: f.spot,
                rows: f.rows.iter().map(RowRef).collect(),
                futures: f.futures,
                vix: f.vix,
                source: &f.source,
            })
            .serialize(s)
    }

    pub fn deserialize<'de, D: Deserializer<'de>>(d: D) -> Result<Option<Arc<ChainFrame>>, D::Error> {
        Ok(Option::<FrameS>::deserialize(d)?.map(|f| {
            Arc::new(ChainFrame {
                ts: f.ts,
                spot: f.spot,
                rows: f.rows.into_iter().map(|r| r.0).collect(),
                futures: f.futures,
                vix: f.vix,
                source: f.source,
            })
        }))
    }
}
