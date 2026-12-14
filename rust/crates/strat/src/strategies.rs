//! Steps 3 and 19: strategy library and payoffs, for selling and for buying (strategies.py).
//!
//! Each strategy is data: leg specs (kind, side, strike rule, ratio) plus default exit rules, so the
//! simulator, the evaluator and the backtester all use the same definitions. For a built strategy this
//! module gives the payoff at expiry, the payoff curve today, maximum profit and loss, breakevens, a margin
//! estimate, net Greeks and the SL / target / time exit levels.
//!
//! Side convention: DIRECT = leg bought, INVERSE = leg sold. Net premium is positive when the structure takes
//! in premium (a selling trade) and negative when it pays premium (a buying trade).

use chrono::{Duration, NaiveDate};
use dcore::clock::{date_iso, dt_iso, parse_date, parse_dt, session_bounds, Dt};
use dcore::config::Settings;
use dcore::costs::{CostLeg, CostModel};
use dcore::model::{finite, ChainRow, Kind};
use dcore::num::{np_maximum, py_max, py_round, py_sum};
use dcore::pyjson::fnum;
use indexmap::IndexMap;
use once_cell::sync::Lazy;
use quant::analyzer::density_levels;
use quant::pricing::{black_76_greeks, black_76_value, Greeks, PricedChain};
use quant::util::fmt_g;
use serde_json::{json, Map, Value};

pub const DIRECT: i64 = 1;
pub const INVERSE: i64 = -1;

/// `SIDE_NAMES[side]`.
pub fn side_name(side: i64) -> &'static str {
    if side == DIRECT {
        "direct"
    } else {
        "inverse"
    }
}

pub const FAMILIES: [&str; 2] = ["selling", "buying"];
pub const HOLDINGS: [&str; 3] = ["intraday", "btst", "swing"];

/// Strike styles by delta magnitude (step 19): ATM near 0.5, slightly ITM for carry trades, OTM for cheap bets.
pub const STRIKE_STYLES: [(&str, f64); 3] = [("atm", 0.5), ("itm", 0.65), ("otm", 0.25)];

/// `STRIKE_STYLES[style]`.
pub fn strike_style(style: &str) -> Option<f64> {
    STRIKE_STYLES.iter().find(|(k, _)| *k == style).map(|(_, v)| *v)
}

pub const RULE_MODES: [&str; 7] = ["central", "delta", "distance_points", "distance_pct", "steps", "steps_from", "chain_level"];
pub const CHAIN_LEVELS: [&str; 2] = ["call_wall", "put_wall"];
pub const FILLS: [&str; 3] = ["mid", "ltp", "touch"];

/// Python's repr of a tuple of strings: `('a', 'b')`.
pub fn tuple_repr(items: &[&str]) -> String {
    let inner: Vec<String> = items.iter().map(|s| format!("'{s}'")).collect();
    if inner.len() == 1 {
        format!("({},)", inner[0])
    } else {
        format!("({})", inner.join(", "))
    }
}

// ------------------------------------------------------------------------------------------------
// Definitions (data)
// ------------------------------------------------------------------------------------------------

/// How a leg picks its strike.
///
/// central: strike nearest the futures; delta: strike whose delta is nearest `value` (signed);
/// distance_points / distance_pct: `value` points / fraction away from the futures (above for upper, below
/// for lower); steps: `value` strike steps from the central strike (same direction rule); steps_from: `value`
/// strike steps (signed) from the strike of earlier leg `base`; chain_level: the call wall or trough, shifted by
/// `value` strike steps (signed).
#[derive(Clone, Debug, PartialEq)]
pub struct StrikeRule {
    pub mode: &'static str,
    pub value: f64,
    pub base: Option<i64>,
    pub level: Option<String>,
}

impl StrikeRule {
    pub fn new(mode: &str, value: f64, base: Option<i64>, level: Option<&str>) -> Result<StrikeRule, String> {
        let Some(m) = RULE_MODES.iter().find(|m| **m == mode) else {
            return Err(format!("mode must be one of {}", tuple_repr(&RULE_MODES)));
        };
        if *m == "steps_from" && base.is_none() {
            return Err("steps_from needs a base leg index".into());
        }
        if *m == "chain_level" && !level.map(|l| CHAIN_LEVELS.contains(&l)).unwrap_or(false) {
            return Err(format!("level must be one of {}", tuple_repr(&CHAIN_LEVELS)));
        }
        Ok(StrikeRule { mode: m, value, base, level: level.map(|s| s.to_string()) })
    }

    fn plain(mode: &'static str, value: f64) -> StrikeRule {
        StrikeRule { mode, value, base: None, level: None }
    }

    pub fn central() -> StrikeRule {
        StrikeRule::plain("central", 0.0)
    }
    pub fn by_delta(value: f64) -> StrikeRule {
        StrikeRule::plain("delta", value)
    }
    pub fn by_distance_points(points: f64) -> StrikeRule {
        StrikeRule::plain("distance_points", points)
    }
    pub fn by_distance_pct(fraction: f64) -> StrikeRule {
        StrikeRule::plain("distance_pct", fraction)
    }
    pub fn by_steps(steps: f64) -> StrikeRule {
        StrikeRule::plain("steps", steps)
    }
    pub fn steps_from(base: i64, steps: f64) -> StrikeRule {
        StrikeRule { mode: "steps_from", value: steps, base: Some(base), level: None }
    }
    pub fn at_chain_level(level: &str, steps: f64) -> Result<StrikeRule, String> {
        StrikeRule::new("chain_level", steps, None, Some(level))
    }

    pub fn to_json(&self) -> Value {
        json!({"mode": self.mode, "value": self.value, "base": self.base, "level": self.level})
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct LegSpec {
    pub kind: Kind,
    pub side: i64,
    pub rule: StrikeRule,
    pub ratio: i64,
}

impl LegSpec {
    pub fn new(kind: Kind, side: i64, rule: StrikeRule, ratio: i64) -> Result<LegSpec, String> {
        if side != DIRECT && side != INVERSE {
            return Err("side must be DIRECT or INVERSE".into());
        }
        if ratio < 1 {
            return Err("ratio must be at least 1".into());
        }
        Ok(LegSpec { kind, side, rule, ratio })
    }
}

/// Default exit rules attached to a strategy: SL at a multiple of the net premium, target at a fraction of the
/// maximum profit, time exit this many minutes before the close on expiry day.
#[derive(Clone, Copy, Debug, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct ExitRules {
    pub sl_multiple: f64,
    pub target_fraction: f64,
    pub time_exit_minutes: i64,
}

impl ExitRules {
    pub fn new(sl_multiple: f64, target_fraction: f64, time_exit_minutes: i64) -> ExitRules {
        ExitRules { sl_multiple, target_fraction, time_exit_minutes }
    }
    pub fn to_json(&self) -> Value {
        json!({"sl_multiple": fnum(self.sl_multiple), "target_fraction": fnum(self.target_fraction),
               "time_exit_minutes": self.time_exit_minutes})
    }
    pub fn from_json(v: &Value) -> Result<ExitRules, String> {
        Ok(ExitRules {
            sl_multiple: num(v, "sl_multiple")?,
            target_fraction: num(v, "target_fraction")?,
            time_exit_minutes: v.get("time_exit_minutes").map(int_of).transpose()?.unwrap_or(30),
        })
    }
}

/// Which expiry a strategy uses for a holding type (step 19): intraday the nearest live expiry; btst / swing
/// the nearest that leaves at least `avoid_last_days` days after the planned hold.
#[derive(Clone, Debug, PartialEq)]
pub struct ExpiryRule {
    pub holding: &'static str,
    pub hold_sessions: i64,
    pub avoid_last_days: i64,
}

impl Default for ExpiryRule {
    fn default() -> Self {
        ExpiryRule { holding: "intraday", hold_sessions: 0, avoid_last_days: 2 }
    }
}

impl ExpiryRule {
    pub fn new(holding: &str, hold_sessions: i64, avoid_last_days: i64) -> Result<ExpiryRule, String> {
        let Some(h) = HOLDINGS.iter().find(|h| **h == holding) else {
            return Err(format!("holding must be one of {}", tuple_repr(&HOLDINGS)));
        };
        Ok(ExpiryRule { holding: h, hold_sessions, avoid_last_days })
    }
    /// `ExpiryRule(holding)` with the default sessions and days.
    pub fn of(holding: &str) -> Result<ExpiryRule, String> {
        ExpiryRule::new(holding, 0, 2)
    }
    pub fn to_json(&self) -> Value {
        json!({"holding": self.holding, "hold_sessions": self.hold_sessions, "avoid_last_days": self.avoid_last_days})
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct StrategyTemplate {
    pub key: String,
    pub title: String,
    pub specs: Vec<LegSpec>,
    pub exit: ExitRules,
    pub defined_risk: bool,
    pub family: String,
    pub expiry_rule: Option<ExpiryRule>,
}

pub fn template_to_dict(t: &StrategyTemplate) -> Value {
    let specs: Vec<Value> = t
        .specs
        .iter()
        .map(|s| {
            json!({"kind": s.kind.value(), "side": side_name(s.side), "ratio": s.ratio, "rule": s.rule.to_json()})
        })
        .collect();
    let mut m = Map::new();
    m.insert("key".into(), json!(t.key));
    m.insert("title".into(), json!(t.title));
    m.insert("defined_risk".into(), json!(t.defined_risk));
    m.insert("family".into(), json!(t.family));
    m.insert("expiry_rule".into(), t.expiry_rule.as_ref().map(|r| r.to_json()).unwrap_or(Value::Null));
    m.insert("exit".into(), t.exit.to_json());
    m.insert("specs".into(), Value::Array(specs));
    Value::Object(m)
}

fn num(v: &Value, key: &str) -> Result<f64, String> {
    v.get(key).and_then(|x| x.as_f64()).ok_or_else(|| format!("missing number {key}"))
}

fn int_of(v: &Value) -> Result<i64, String> {
    v.as_i64()
        .or_else(|| v.as_f64().map(|x| x.trunc() as i64))
        .or_else(|| v.as_str().and_then(|s| s.trim().parse().ok()))
        .ok_or_else(|| format!("not an integer: {v}"))
}

fn text<'a>(v: &'a Value, key: &str) -> Result<&'a str, String> {
    v.get(key).and_then(|x| x.as_str()).ok_or_else(|| format!("missing text {key}"))
}

fn rule_from(v: &Value) -> Result<StrikeRule, String> {
    let base = match v.get("base") {
        None | Some(Value::Null) => None,
        Some(b) => Some(int_of(b)?),
    };
    StrikeRule::new(
        text(v, "mode")?,
        v.get("value").and_then(|x| x.as_f64()).unwrap_or(0.0),
        base,
        v.get("level").and_then(|x| x.as_str()),
    )
}

pub fn template_from_dict(d: &Value) -> Result<StrategyTemplate, String> {
    let mut specs = vec![];
    for s in d.get("specs").and_then(|x| x.as_array()).ok_or("missing specs")? {
        let side = match &s["side"] {
            Value::String(name) => match name.as_str() {
                "direct" => DIRECT,
                "inverse" => INVERSE,
                other => return Err(format!("'{other}'")),
            },
            other => int_of(other)?,
        };
        let ratio = match s.get("ratio") {
            None => 1,
            Some(r) => int_of(r)?,
        };
        specs.push(LegSpec::new(Kind::parse(text(s, "kind")?)?, side, rule_from(&s["rule"])?, ratio)?);
    }
    let expiry_rule = match d.get("expiry_rule") {
        None | Some(Value::Null) => None,
        Some(r) if r.as_object().map(|m| m.is_empty()).unwrap_or(false) => None,
        Some(r) => Some(ExpiryRule::new(
            r.get("holding").and_then(|x| x.as_str()).unwrap_or("intraday"),
            r.get("hold_sessions").map(int_of).transpose()?.unwrap_or(0),
            r.get("avoid_last_days").map(int_of).transpose()?.unwrap_or(2),
        )?),
    };
    Ok(StrategyTemplate {
        key: text(d, "key")?.to_string(),
        title: text(d, "title")?.to_string(),
        specs,
        exit: ExitRules::from_json(&d["exit"])?,
        defined_risk: dcore::pyjson::truthy(&d["defined_risk"]),
        family: d.get("family").and_then(|x| x.as_str()).unwrap_or("selling").to_string(),
        expiry_rule,
    })
}

const U: Kind = Kind::Upper;
const L: Kind = Kind::Lower;
pub const OPEN_RISK_EXIT: ExitRules = ExitRules { sl_multiple: 0.5, target_fraction: 0.5, time_exit_minutes: 30 };
pub const DEFINED_RISK_EXIT: ExitRules = ExitRules { sl_multiple: 1.0, target_fraction: 0.5, time_exit_minutes: 30 };
pub const SINGLE_EXIT: ExitRules = ExitRules { sl_multiple: 1.0, target_fraction: 0.6, time_exit_minutes: 30 };
/// Buyer defaults of step 20: SL at 35 percent of the premium paid, target at 1R.
pub const BUYING_EXIT: ExitRules = ExitRules { sl_multiple: 0.35, target_fraction: 0.35, time_exit_minutes: 30 };
pub const ATM: f64 = 0.5;

pub fn carry_rule() -> ExpiryRule {
    ExpiryRule { holding: "btst", hold_sessions: 1, avoid_last_days: 2 }
}

fn intraday() -> Option<ExpiryRule> {
    Some(ExpiryRule::default())
}

fn sp(kind: Kind, side: i64, rule: StrikeRule) -> LegSpec {
    LegSpec { kind, side, rule, ratio: 1 }
}

fn spr(kind: Kind, side: i64, rule: StrikeRule, ratio: i64) -> LegSpec {
    LegSpec { kind, side, rule, ratio }
}

fn template(
    key: &str,
    title: &str,
    specs: Vec<LegSpec>,
    exit: ExitRules,
    defined: bool,
    family: &str,
    expiry_rule: Option<ExpiryRule>,
) -> StrategyTemplate {
    StrategyTemplate {
        key: key.into(),
        title: title.into(),
        specs,
        exit,
        defined_risk: defined,
        family: family.into(),
        expiry_rule,
    }
}

/// Single-leg sell on either kind; `delta` is given as a magnitude.
pub fn make_single_leg(kind: Kind, delta: f64) -> StrategyTemplate {
    let signed = if kind == U { delta.abs() } else { -delta.abs() };
    let key = if kind == L { "single_leg_sell" } else { "single_leg_sell_upper" };
    template(
        key,
        if kind == L { "Short put" } else { "Short call" },
        vec![sp(kind, INVERSE, StrikeRule::by_delta(signed))],
        SINGLE_EXIT,
        false,
        "selling",
        None,
    )
}

fn library_of(items: Vec<StrategyTemplate>) -> IndexMap<String, StrategyTemplate> {
    items.into_iter().map(|t| (t.key.clone(), t)).collect()
}

use StrikeRule as R;

pub static LIBRARY: Lazy<IndexMap<String, StrategyTemplate>> = Lazy::new(|| {
    let s = |k, t, specs, exit, d| template(k, t, specs, exit, d, "selling", None);
    library_of(vec![
        s("short_straddle", "Short straddle", vec![sp(U, INVERSE, R::central()), sp(L, INVERSE, R::central())], OPEN_RISK_EXIT, false),
        s(
            "short_strangle",
            "Short strangle",
            vec![sp(U, INVERSE, R::by_delta(0.20)), sp(L, INVERSE, R::by_delta(-0.20))],
            OPEN_RISK_EXIT,
            false,
        ),
        s(
            "iron_condor",
            "Iron condor",
            vec![
                sp(U, INVERSE, R::by_delta(0.20)),
                sp(U, DIRECT, R::steps_from(0, 4.0)),
                sp(L, INVERSE, R::by_delta(-0.20)),
                sp(L, DIRECT, R::steps_from(2, -4.0)),
            ],
            DEFINED_RISK_EXIT,
            true,
        ),
        s(
            "iron_butterfly",
            "Iron butterfly",
            vec![
                sp(U, INVERSE, R::central()),
                sp(L, INVERSE, R::central()),
                sp(U, DIRECT, R::steps_from(0, 6.0)),
                sp(L, DIRECT, R::steps_from(1, -6.0)),
            ],
            DEFINED_RISK_EXIT,
            true,
        ),
        s(
            "bull_put_spread",
            "Bull put spread",
            vec![sp(L, INVERSE, R::by_delta(-0.30)), sp(L, DIRECT, R::steps_from(0, -4.0))],
            DEFINED_RISK_EXIT,
            true,
        ),
        s(
            "bear_call_spread",
            "Bear call spread",
            vec![sp(U, INVERSE, R::by_delta(0.30)), sp(U, DIRECT, R::steps_from(0, 4.0))],
            DEFINED_RISK_EXIT,
            true,
        ),
        make_single_leg(L, 0.15),
    ])
});

pub static BUYING_LIBRARY: Lazy<IndexMap<String, StrategyTemplate>> = Lazy::new(|| {
    let b = |k, t, specs| template(k, t, specs, BUYING_EXIT, true, "buying", intraday());
    library_of(vec![
        b("long_call", "Long call", vec![sp(U, DIRECT, R::by_delta(ATM))]),
        b("long_put", "Long put", vec![sp(L, DIRECT, R::by_delta(-ATM))]),
        b("long_straddle", "Long straddle", vec![sp(U, DIRECT, R::central()), sp(L, DIRECT, R::central())]),
        b("long_strangle", "Long strangle", vec![sp(U, DIRECT, R::by_delta(0.30)), sp(L, DIRECT, R::by_delta(-0.30))]),
    ])
});

/// The automatic trade generator and the backtests keep to these (the desk's original set).
pub static CORE_KEYS: Lazy<Vec<String>> =
    Lazy::new(|| LIBRARY.keys().chain(BUYING_LIBRARY.keys()).cloned().collect());

fn more(key: &str, title: &str, specs: Vec<LegSpec>, defined: bool, family: &str) -> StrategyTemplate {
    if family == "buying" {
        return template(key, title, specs, BUYING_EXIT, defined, "buying", intraday());
    }
    template(key, title, specs, if defined { DEFINED_RISK_EXIT } else { OPEN_RISK_EXIT }, defined, "selling", None)
}

/// More strategies from the Options Industry Council's list: index options on one expiry.
pub static MORE_LIBRARY: Lazy<IndexMap<String, StrategyTemplate>> = Lazy::new(|| {
    let (c, fr, st) = (R::central, R::steps_from, R::by_steps);
    library_of(vec![
        more("short_call", "Short call", vec![sp(U, INVERSE, R::by_delta(0.15))], false, "selling"),
        more(
            "short_call_butterfly",
            "Short call butterfly",
            vec![spr(U, DIRECT, c(), 2), sp(U, INVERSE, fr(0, -4.0)), sp(U, INVERSE, fr(0, 4.0))],
            true,
            "selling",
        ),
        more(
            "short_put_butterfly",
            "Short put butterfly",
            vec![spr(L, DIRECT, c(), 2), sp(L, INVERSE, fr(0, 4.0)), sp(L, INVERSE, fr(0, -4.0))],
            true,
            "selling",
        ),
        more(
            "short_ratio_call_spread",
            "Short ratio call spread",
            vec![sp(U, DIRECT, c()), spr(U, INVERSE, fr(0, 2.0), 2)],
            false,
            "selling",
        ),
        more(
            "short_ratio_put_spread",
            "Short ratio put spread",
            vec![sp(L, DIRECT, c()), spr(L, INVERSE, fr(0, -2.0), 2)],
            false,
            "selling",
        ),
        more("synthetic_short", "Synthetic short futures", vec![sp(U, INVERSE, c()), sp(L, DIRECT, c())], false, "selling"),
        more("bull_call_spread", "Bull call spread", vec![sp(U, DIRECT, c()), sp(U, INVERSE, fr(0, 4.0))], true, "buying"),
        more("bear_put_spread", "Bear put spread", vec![sp(L, DIRECT, c()), sp(L, INVERSE, fr(0, -4.0))], true, "buying"),
        more(
            "double_bull_spread",
            "Double bull spread",
            vec![sp(U, DIRECT, c()), sp(U, INVERSE, fr(0, 4.0)), sp(L, INVERSE, c()), sp(L, DIRECT, fr(2, -4.0))],
            true,
            "buying",
        ),
        more(
            "double_bear_spread",
            "Double bear spread",
            vec![sp(L, DIRECT, c()), sp(L, INVERSE, fr(0, -4.0)), sp(U, INVERSE, c()), sp(U, DIRECT, fr(2, 4.0))],
            true,
            "buying",
        ),
        more(
            "call_ratio_backspread",
            "Long ratio call spread",
            vec![sp(U, INVERSE, c()), spr(U, DIRECT, fr(0, 2.0), 2)],
            true,
            "buying",
        ),
        more(
            "put_ratio_backspread",
            "Long ratio put spread",
            vec![sp(L, INVERSE, c()), spr(L, DIRECT, fr(0, -2.0), 2)],
            true,
            "buying",
        ),
        more("synthetic_long", "Synthetic long futures", vec![sp(U, DIRECT, c()), sp(L, INVERSE, c())], false, "buying"),
        more(
            "long_call_butterfly",
            "Long call butterfly",
            vec![spr(U, INVERSE, c(), 2), sp(U, DIRECT, fr(0, -4.0)), sp(U, DIRECT, fr(0, 4.0))],
            true,
            "buying",
        ),
        more(
            "long_put_butterfly",
            "Long put butterfly",
            vec![spr(L, INVERSE, c(), 2), sp(L, DIRECT, fr(0, 4.0)), sp(L, DIRECT, fr(0, -4.0))],
            true,
            "buying",
        ),
        more(
            "long_call_condor",
            "Long call condor",
            vec![sp(U, INVERSE, st(2.0)), sp(U, INVERSE, fr(0, -4.0)), sp(U, DIRECT, fr(1, -4.0)), sp(U, DIRECT, fr(0, 4.0))],
            true,
            "buying",
        ),
        more(
            "long_put_condor",
            "Long put condor",
            vec![sp(L, INVERSE, st(2.0)), sp(L, INVERSE, fr(0, 4.0)), sp(L, DIRECT, fr(1, 4.0)), sp(L, DIRECT, fr(0, -4.0))],
            true,
            "buying",
        ),
        more(
            "long_iron_butterfly",
            "Long iron butterfly",
            vec![sp(U, DIRECT, c()), sp(L, DIRECT, c()), sp(U, INVERSE, fr(0, 6.0)), sp(L, INVERSE, fr(1, -6.0))],
            true,
            "buying",
        ),
        more(
            "long_iron_condor",
            "Long iron condor",
            vec![
                sp(U, DIRECT, R::by_delta(0.20)),
                sp(U, INVERSE, fr(0, 4.0)),
                sp(L, DIRECT, R::by_delta(-0.20)),
                sp(L, INVERSE, fr(2, -4.0)),
            ],
            true,
            "buying",
        ),
    ])
});

fn flip(specs: &[LegSpec]) -> Vec<LegSpec> {
    specs.iter().map(|x| LegSpec { kind: x.kind, side: -x.side, rule: x.rule.clone(), ratio: x.ratio }).collect()
}

/// Still more, from Macroption's index of option strategies and Sensibull's ready-made strategies.
pub static EXTRA_LIBRARY: Lazy<IndexMap<String, StrategyTemplate>> = Lazy::new(|| {
    let (c, st, fr) = (R::central, R::by_steps, R::steps_from);
    let bull_condor = vec![sp(U, DIRECT, st(5.0)), sp(U, INVERSE, fr(0, 4.0)), sp(U, INVERSE, fr(0, 8.0)), sp(U, DIRECT, fr(0, 12.0))];
    let bear_condor =
        vec![sp(L, DIRECT, st(5.0)), sp(L, INVERSE, fr(0, -4.0)), sp(L, INVERSE, fr(0, -8.0)), sp(L, DIRECT, fr(0, -12.0))];
    let long_call_condor = MORE_LIBRARY["long_call_condor"].specs.clone();
    let long_put_condor = MORE_LIBRARY["long_put_condor"].specs.clone();
    let long_box = vec![sp(U, DIRECT, st(-2.0)), sp(U, INVERSE, fr(0, 4.0)), sp(L, DIRECT, fr(1, 0.0)), sp(L, INVERSE, fr(0, 0.0))];
    let long_guts = vec![sp(U, DIRECT, st(-4.0)), sp(L, DIRECT, st(-4.0))];
    let mut plateau = bull_condor.clone();
    plateau.extend([sp(L, DIRECT, st(5.0)), sp(L, INVERSE, fr(4, -4.0)), sp(L, INVERSE, fr(4, -8.0)), sp(L, DIRECT, fr(4, -12.0))]);
    library_of(vec![
        more("bull_call_ladder", "Bull call ladder", vec![sp(U, DIRECT, c()), sp(U, INVERSE, fr(0, 4.0)), sp(U, INVERSE, fr(0, 8.0))], false, "buying"),
        more("bear_call_ladder", "Bear call ladder", vec![sp(U, INVERSE, c()), sp(U, DIRECT, fr(0, 4.0)), sp(U, DIRECT, fr(0, 8.0))], true, "selling"),
        more("bear_put_ladder", "Bear put ladder", vec![sp(L, DIRECT, c()), sp(L, INVERSE, fr(0, -4.0)), sp(L, INVERSE, fr(0, -8.0))], false, "buying"),
        more("bull_put_ladder", "Bull put ladder", vec![sp(L, INVERSE, c()), sp(L, DIRECT, fr(0, -4.0)), sp(L, DIRECT, fr(0, -8.0))], true, "selling"),
        more("long_box", "Long box spread", long_box.clone(), true, "buying"),
        more("short_box", "Short box spread", flip(&long_box), true, "selling"),
        more("short_call_condor", "Short call condor", flip(&long_call_condor), true, "selling"),
        more("short_put_condor", "Short put condor", flip(&long_put_condor), true, "selling"),
        more("long_guts", "Long guts", long_guts.clone(), true, "buying"),
        more("short_guts", "Short guts", flip(&long_guts), false, "selling"),
        more("range_forward", "Range forward (long combo)", vec![sp(U, DIRECT, st(5.0)), sp(L, INVERSE, st(5.0))], false, "buying"),
        more("risk_reversal", "Risk reversal (short combo)", vec![sp(U, INVERSE, st(5.0)), sp(L, DIRECT, st(5.0))], false, "selling"),
        more("strap", "Strap", vec![spr(U, DIRECT, c(), 2), sp(L, DIRECT, c())], true, "buying"),
        more("strip", "Strip", vec![spr(L, DIRECT, c(), 2), sp(U, DIRECT, c())], true, "buying"),
        more("bull_condor", "Bull condor", bull_condor, true, "buying"),
        more("bear_condor", "Bear condor", bear_condor, true, "buying"),
        more(
            "bull_butterfly",
            "Bull butterfly",
            vec![sp(U, DIRECT, st(5.0)), spr(U, INVERSE, fr(0, 4.0), 2), sp(U, DIRECT, fr(0, 8.0))],
            true,
            "buying",
        ),
        more(
            "bear_butterfly",
            "Bear butterfly",
            vec![sp(L, DIRECT, st(5.0)), spr(L, INVERSE, fr(0, -4.0), 2), sp(L, DIRECT, fr(0, -8.0))],
            true,
            "buying",
        ),
        more("double_plateau", "Double plateau", plateau, true, "buying"),
        more(
            "batman",
            "Batman",
            vec![sp(U, DIRECT, st(5.0)), spr(U, INVERSE, fr(0, 1.0), 2), sp(L, DIRECT, st(5.0)), spr(L, INVERSE, fr(2, -1.0), 2)],
            false,
            "selling",
        ),
        more(
            "jade_lizard",
            "Jade lizard",
            vec![sp(L, INVERSE, st(5.0)), sp(U, INVERSE, st(10.0)), sp(U, DIRECT, fr(1, 4.0))],
            false,
            "selling",
        ),
        more(
            "reverse_jade_lizard",
            "Reverse jade lizard",
            vec![sp(U, INVERSE, st(5.0)), sp(L, INVERSE, st(10.0)), sp(L, DIRECT, fr(1, -4.0))],
            false,
            "selling",
        ),
        more("big_lizard", "Big lizard", vec![sp(U, INVERSE, c()), sp(L, INVERSE, c()), sp(U, DIRECT, fr(0, 8.0))], false, "selling"),
        more(
            "call_broken_wing_butterfly",
            "Broken-wing call butterfly",
            vec![sp(U, DIRECT, c()), spr(U, INVERSE, fr(0, 4.0), 2), sp(U, DIRECT, fr(0, 12.0))],
            true,
            "buying",
        ),
        more(
            "put_broken_wing_butterfly",
            "Broken-wing put butterfly",
            vec![sp(L, DIRECT, c()), spr(L, INVERSE, fr(0, -4.0), 2), sp(L, DIRECT, fr(0, -12.0))],
            true,
            "buying",
        ),
        more(
            "call_christmas_tree",
            "Call Christmas tree",
            vec![sp(U, DIRECT, c()), spr(U, INVERSE, fr(0, 4.0), 3), spr(U, DIRECT, fr(0, 6.0), 2)],
            true,
            "buying",
        ),
        more(
            "put_christmas_tree",
            "Put Christmas tree",
            vec![sp(L, DIRECT, c()), spr(L, INVERSE, fr(0, -4.0), 3), spr(L, DIRECT, fr(0, -6.0), 2)],
            true,
            "buying",
        ),
        more(
            "bull_seagull",
            "Seagull (bullish)",
            vec![sp(U, DIRECT, c()), sp(U, INVERSE, fr(0, 4.0)), sp(L, INVERSE, st(4.0))],
            false,
            "buying",
        ),
        more(
            "bear_seagull",
            "Seagull (bearish)",
            vec![sp(L, DIRECT, c()), sp(L, INVERSE, fr(0, -4.0)), sp(U, INVERSE, st(4.0))],
            false,
            "buying",
        ),
        more("call_zebra", "Call ZEBRA", vec![spr(U, DIRECT, st(-5.0), 2), sp(U, INVERSE, c())], true, "buying"),
        more("put_zebra", "Put ZEBRA", vec![spr(L, DIRECT, st(-5.0), 2), sp(L, INVERSE, c())], true, "buying"),
    ])
});

pub static FULL_LIBRARY: Lazy<IndexMap<String, StrategyTemplate>> = Lazy::new(|| {
    let mut out = IndexMap::new();
    for lib in [&*LIBRARY, &*BUYING_LIBRARY, &*MORE_LIBRARY, &*EXTRA_LIBRARY] {
        for (k, t) in lib {
            out.insert(k.clone(), t.clone());
        }
    }
    out
});

pub const OUTLOOKS: [&str; 4] = ["neutral", "bullish", "bearish", "volatile"];

/// What each strategy is for, for the strategy picker on the page: the outlook it suits and one line on it.
pub const STRATEGY_INFO: [(&str, &str, &str); 61] = [
    ("short_straddle", "neutral", "Sell the at-the-money call and put: the most premium, profits if Nifty stays put."),
    ("short_strangle", "neutral", "Sell an out-of-the-money call and put: a wider range than the straddle."),
    ("iron_condor", "neutral", "A short strangle with bought wings: the range trade with the risk capped."),
    ("iron_butterfly", "neutral", "A short straddle with bought wings: the most premium with the risk capped."),
    ("bull_put_spread", "bullish", "Sell a put and buy a lower one: paid if Nifty holds above the short put."),
    ("bear_call_spread", "bearish", "Sell a call and buy a higher one: paid if Nifty stays below the short call."),
    ("single_leg_sell", "bullish", "Sell one out-of-the-money put (a naked put): paid if Nifty does not fall far."),
    ("short_call", "bearish", "Sell one out-of-the-money call (a naked call): paid if Nifty does not rise far."),
    ("short_call_butterfly", "volatile", "Sell the outer calls, buy two at the money: paid for a move out of the wings."),
    ("short_put_butterfly", "volatile", "Sell the outer puts, buy two at the money: paid for a move out of the wings."),
    (
        "short_ratio_call_spread",
        "neutral",
        "Buy one call, sell two higher: paid if Nifty stays steady or IV falls; a sharp rise is the risk.",
    ),
    (
        "short_ratio_put_spread",
        "neutral",
        "Buy one put, sell two lower: paid if Nifty stays steady or IV falls; a sharp fall is the risk.",
    ),
    ("synthetic_short", "bearish", "Sell the call, buy the put at one strike: moves like a short future."),
    ("long_call", "bullish", "Buy a call: gains as Nifty rises, the most you lose is what you paid."),
    ("long_put", "bearish", "Buy a put: gains as Nifty falls, the most you lose is what you paid."),
    ("long_straddle", "volatile", "Buy the at-the-money call and put: gains from a big move either way."),
    ("long_strangle", "volatile", "Buy an out-of-the-money call and put: cheaper, needs a bigger move."),
    ("bull_call_spread", "bullish", "Buy a call, sell a higher one: a cheaper bet on a rise, gain capped."),
    ("bear_put_spread", "bearish", "Buy a put, sell a lower one: a cheaper bet on a fall, gain capped."),
    ("double_bull_spread", "bullish", "A bull call spread and a bull put spread together: a stronger bet on a rise."),
    ("double_bear_spread", "bearish", "A bear put spread and a bear call spread together: a stronger bet on a fall."),
    ("call_ratio_backspread", "bullish", "Sell one call, buy two higher: low cost, unlimited gain on a sharp rise."),
    ("put_ratio_backspread", "bearish", "Sell one put, buy two lower: low cost, large gain on a sharp fall."),
    ("synthetic_long", "bullish", "Buy the call, sell the put at one strike: moves like a long future."),
    ("long_call_butterfly", "neutral", "Buy the outer calls, sell two at the money: a cheap bet that Nifty ends near the middle."),
    ("long_put_butterfly", "neutral", "Buy the outer puts, sell two at the money: a cheap bet that Nifty ends near the middle."),
    ("long_call_condor", "neutral", "Calls bought outside, sold inside: paid if Nifty ends between the short strikes."),
    ("long_put_condor", "neutral", "Puts bought outside, sold inside: paid if Nifty ends between the short strikes."),
    (
        "long_iron_butterfly",
        "volatile",
        "Buy the at-the-money call and put, sell wings: a move either way, risk and gain capped.",
    ),
    ("long_iron_condor", "volatile", "Buy an out-of-the-money strangle, sell wings: a move out of the range, capped."),
    (
        "bull_call_ladder",
        "bullish",
        "A bull call spread with one more call sold above: cheaper, but a big rally loses without limit.",
    ),
    ("bear_call_ladder", "volatile", "Sell the at-the-money call, buy two above: a credit that also pays on a big rally."),
    ("bear_put_ladder", "bearish", "A bear put spread with one more put sold below: cheaper, but a crash loses heavily."),
    ("bull_put_ladder", "volatile", "Sell the at-the-money put, buy two below: a credit that also pays on a big fall."),
    (
        "long_box",
        "neutral",
        "A bull call spread plus a bear put spread on the same strikes: worth the strike gap at expiry, whatever Nifty does.",
    ),
    ("short_box", "neutral", "The box sold: cash now, the strike gap paid back at expiry. A rate trade, not a view."),
    ("short_call_condor", "volatile", "Calls sold outside, bought inside: paid if Nifty leaves the range either way."),
    ("short_put_condor", "volatile", "Puts sold outside, bought inside: paid if Nifty leaves the range either way."),
    ("long_guts", "volatile", "Buy an in-the-money call and put: a straddle's shape, bought with in-the-money options."),
    (
        "short_guts",
        "neutral",
        "Sell an in-the-money call and put: a big credit that keeps a little if Nifty stays between the strikes.",
    ),
    (
        "range_forward",
        "bullish",
        "Buy an out-of-the-money call, sell an out-of-the-money put: like long futures outside the range, almost free.",
    ),
    (
        "risk_reversal",
        "bearish",
        "Buy an out-of-the-money put, sell an out-of-the-money call: like short futures outside the range, almost free.",
    ),
    ("strap", "volatile", "Two calls and a put at the money: a big move either way, a rally pays double."),
    ("strip", "volatile", "Two puts and a call at the money: a big move either way, a fall pays double."),
    ("bull_condor", "bullish", "A call condor set above the market: a cheap bet that Nifty rises into a range."),
    ("bear_condor", "bearish", "A put condor set below the market: a cheap bet that Nifty falls into a range."),
    ("bull_butterfly", "bullish", "A call butterfly set above the market: a cheap bet that Nifty rises to the middle strike."),
    ("bear_butterfly", "bearish", "A put butterfly set below the market: a cheap bet that Nifty falls to the middle strike."),
    ("double_plateau", "volatile", "A bull condor and a bear condor together: paid if Nifty moves into either range."),
    (
        "batman",
        "neutral",
        "Two call ratio spreads and two put ratio spreads: two peaks either side of the market; open risk far out.",
    ),
    ("jade_lizard", "bullish", "A short put plus a short call spread: no risk above when the credit covers the call spread."),
    (
        "reverse_jade_lizard",
        "bearish",
        "A short call plus a short put spread: no risk below when the credit covers the put spread.",
    ),
    ("big_lizard", "neutral", "A short straddle with a call bought above: a big credit with the rally risk capped."),
    (
        "call_broken_wing_butterfly",
        "bullish",
        "A call butterfly with the upper wing twice as wide: little or no cost, risk only above.",
    ),
    (
        "put_broken_wing_butterfly",
        "bearish",
        "A put butterfly with the lower wing twice as wide: little or no cost, risk only below.",
    ),
    ("call_christmas_tree", "bullish", "Buy one call, sell three higher, buy two higher still: a cheap bet on a moderate rise."),
    ("put_christmas_tree", "bearish", "Buy one put, sell three lower, buy two lower still: a cheap bet on a moderate fall."),
    ("bull_seagull", "bullish", "A bull call spread paid for by selling a put: little cost, risk if Nifty falls."),
    ("bear_seagull", "bearish", "A bear put spread paid for by selling a call: little cost, risk if Nifty rises."),
    (
        "call_zebra",
        "bullish",
        "Buy two in-the-money calls, sell one at the money: moves like long futures above, the loss capped below.",
    ),
    (
        "put_zebra",
        "bearish",
        "Buy two in-the-money puts, sell one at the money: moves like short futures below, the loss capped above.",
    ),
];

/// `STRATEGY_INFO[key]` as (outlook, line).
pub fn strategy_info(key: &str) -> Option<(&'static str, &'static str)> {
    STRATEGY_INFO.iter().find(|(k, _, _)| *k == key).map(|(_, o, t)| (*o, *t))
}

/// Same template with every delta rule set to the ATM, ITM or OTM magnitude.
pub fn with_strike_style(template: &StrategyTemplate, style: &str) -> Result<StrategyTemplate, String> {
    let Some(aim) = strike_style(style) else {
        let names: Vec<&str> = STRIKE_STYLES.iter().map(|(k, _)| *k).collect();
        return Err(format!("style must be one of {}", tuple_repr(&names)));
    };
    let specs = template
        .specs
        .iter()
        .map(|s| {
            if s.rule.mode == "delta" {
                LegSpec {
                    kind: s.kind,
                    side: s.side,
                    rule: StrikeRule::plain("delta", if s.rule.value >= 0.0 { aim } else { -aim }),
                    ratio: s.ratio,
                }
            } else {
                s.clone()
            }
        })
        .collect();
    Ok(StrategyTemplate { specs, ..template.clone() })
}

/// Same template with an expiry rule for intraday, BTST or swing holding.
pub fn with_holding(template: &StrategyTemplate, holding: &str, hold_sessions: Option<i64>) -> Result<StrategyTemplate, String> {
    let sessions = match hold_sessions {
        Some(s) => s,
        None => match holding {
            "intraday" => 0,
            "btst" => 1,
            "swing" => 3,
            other => return Err(format!("'{other}'")),
        },
    };
    let rule = ExpiryRule::new(holding, sessions, 2)?;
    Ok(StrategyTemplate { expiry_rule: Some(rule), ..template.clone() })
}

/// Expiry for a holding type: nearest live for intraday; for carry trades the nearest that leaves
/// `avoid_last_days` after the planned hold (falls back to the furthest available).
pub fn pick_expiry(priced: &PricedChain, rule: Option<&ExpiryRule>) -> Option<NaiveDate> {
    let live: Vec<NaiveDate> = priced.expiries().into_iter().filter(|h| priced.taus[h] > 0.0).collect();
    if live.is_empty() {
        return None;
    }
    let rule = match rule {
        None => return Some(live[0]),
        Some(r) if r.holding == "intraday" => return Some(live[0]),
        Some(r) => r,
    };
    let need_days = (rule.hold_sessions + rule.avoid_last_days) as f64;
    for h in &live {
        if priced.taus[h] * 365.0 >= need_days {
            return Some(*h);
        }
    }
    live.last().copied()
}

// ------------------------------------------------------------------------------------------------
// Built strategies
// ------------------------------------------------------------------------------------------------

#[derive(Clone, Debug, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct Leg {
    #[serde(with = "crate::persist::KindDef")]
    pub kind: Kind,
    pub strike: f64,
    pub expiry: NaiveDate,
    pub side: i64,
    pub units: i64,
    /// value per option at entry
    pub entry: f64,
    pub entry_iv: f64,
}

impl Leg {
    pub fn new(kind: Kind, strike: f64, expiry: NaiveDate, side: i64, units: i64, entry: f64, entry_iv: f64) -> Leg {
        Leg { kind, strike, expiry, side, units, entry, entry_iv }
    }

    pub fn to_dict(&self) -> Value {
        json!({"kind": self.kind.value(), "strike": fnum(self.strike), "expiry": date_iso(self.expiry),
               "side": side_name(self.side), "units": self.units, "entry": fnum(self.entry), "entry_iv": fnum(self.entry_iv)})
    }

    /// The inverse of `to_dict` (missing entry IV is NaN).
    pub fn from_dict(v: &Value) -> Result<Leg, String> {
        let side = match &v["side"] {
            Value::String(s) if s == "direct" => DIRECT,
            Value::String(s) if s == "inverse" => INVERSE,
            other => int_of(other)?,
        };
        Ok(Leg {
            kind: Kind::parse(text(v, "kind")?)?,
            strike: num(v, "strike")?,
            expiry: parse_date(text(v, "expiry")?).ok_or("bad expiry")?,
            side,
            units: v.get("units").map(int_of).transpose()?.unwrap_or(1),
            entry: num(v, "entry")?,
            entry_iv: v.get("entry_iv").and_then(|x| x.as_f64()).unwrap_or(f64::NAN),
        })
    }
}

impl CostLeg for Leg {
    fn units(&self) -> f64 {
        self.units as f64
    }
    fn entry(&self) -> f64 {
        self.entry
    }
}

#[derive(Clone, Debug, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct StrategyBuild {
    pub key: String,
    pub title: String,
    pub legs: Vec<Leg>,
    pub multiple: i64,
    pub exit: ExitRules,
    pub defined_risk: bool,
    pub spot_at_build: f64,
    pub futures_at_build: f64,
    pub built_at: Option<Dt>,
}

impl StrategyBuild {
    /// The one expiry of all legs (an error when the legs span several).
    pub fn expiry(&self) -> Result<NaiveDate, String> {
        let mut out: Option<NaiveDate> = None;
        for c in &self.legs {
            match out {
                None => out = Some(c.expiry),
                Some(h) if h != c.expiry => return Err("this needs all legs on one expiry".into()),
                _ => {}
            }
        }
        out.ok_or_else(|| "this needs all legs on one expiry".into())
    }

    /// Premium taken in (positive) or paid (negative) at entry, in currency.
    pub fn net_premium(&self) -> f64 {
        py_sum(self.legs.iter().map(|c| ((-c.side * c.units * self.multiple) as f64) * c.entry))
    }

    pub fn to_dict(&self) -> Value {
        let mut m = Map::new();
        m.insert("key".into(), json!(self.key));
        m.insert("title".into(), json!(self.title));
        m.insert("multiple".into(), json!(self.multiple));
        m.insert("defined_risk".into(), json!(self.defined_risk));
        m.insert("spot_at_build".into(), fnum(self.spot_at_build));
        m.insert("futures_at_build".into(), fnum(self.futures_at_build));
        m.insert("built_at".into(), self.built_at.map(|t| json!(dt_iso(&t))).unwrap_or(Value::Null));
        m.insert("exit".into(), self.exit.to_json());
        m.insert("legs".into(), Value::Array(self.legs.iter().map(|c| c.to_dict()).collect()));
        Value::Object(m)
    }

    /// The inverse of `to_dict`.
    pub fn from_dict(v: &Value, cfg: &Settings) -> Result<StrategyBuild, String> {
        let legs = v.get("legs").and_then(|x| x.as_array()).ok_or("missing legs")?.iter().map(Leg::from_dict).collect::<Result<_, _>>()?;
        Ok(StrategyBuild {
            key: text(v, "key")?.to_string(),
            title: text(v, "title")?.to_string(),
            legs,
            multiple: v.get("multiple").map(int_of).transpose()?.unwrap_or(cfg.unit_multiple),
            exit: ExitRules::from_json(&v["exit"])?,
            defined_risk: dcore::pyjson::truthy(&v["defined_risk"]),
            spot_at_build: num(v, "spot_at_build")?,
            futures_at_build: num(v, "futures_at_build")?,
            built_at: v.get("built_at").and_then(|x| x.as_str()).and_then(|s| parse_dt(s, cfg)),
        })
    }
}

fn snap(strikes: &[f64], value: f64) -> Result<f64, String> {
    let mut best: Option<(f64, f64)> = None;
    for &n in strikes {
        let d = (n - value).abs();
        match best {
            None => best = Some((n, d)),
            Some((bn, bd)) => {
                if d < bd || (d == bd && n < bn) {
                    best = Some((n, d));
                }
            }
        }
    }
    best.map(|b| b.0).ok_or_else(|| "no quoted strikes for this kind and expiry".into())
}

/// Strike for one leg spec (`resolved`: strikes of the earlier legs; `levels`: call wall and trough).
pub fn resolve_strike(
    spec: &LegSpec,
    priced: &PricedChain,
    expiry: NaiveDate,
    resolved: &[f64],
    cfg: &Settings,
    levels: Option<(f64, f64)>,
) -> Result<f64, String> {
    let rule = &spec.rule;
    let kind = spec.kind;
    let strikes: Vec<f64> = priced
        .rows_of(expiry, Some(kind))
        .iter()
        .filter(|p| finite(p.market_value) && p.market_value > 0.0)
        .map(|p| p.strike())
        .collect();
    let fwd = *priced.futures.get(&expiry).ok_or_else(|| date_iso(expiry))?;
    let step = priced.frame.strike_step(expiry, cfg.strike_step);
    let direction = if kind == Kind::Upper { 1.0 } else { -1.0 };
    match rule.mode {
        "central" => snap(&strikes, fwd),
        "delta" => match priced.nearest_delta(expiry, kind, rule.value) {
            None => Err("no Greeks available to place a strike by delta".into()),
            Some(row) => Ok(row.strike()),
        },
        "distance_points" => snap(&strikes, fwd + direction * rule.value),
        "distance_pct" => snap(&strikes, fwd * (1.0 + direction * rule.value)),
        "steps" => snap(&strikes, snap(&strikes, fwd)? + direction * rule.value * step),
        "steps_from" => match rule.base {
            Some(b) if b >= 0 && (b as usize) < resolved.len() => snap(&strikes, resolved[b as usize] + rule.value * step),
            _ => Err("steps_from must point at an earlier leg".into()),
        },
        _ => {
            let (call_wall, put_wall) = levels.unwrap_or_else(|| density_levels(&priced.frame, Some(expiry)));
            let level = rule.level.as_deref().unwrap_or("");
            let level_strike = match level {
                "call_wall" => call_wall,
                "put_wall" => put_wall,
                _ => f64::NAN,
            };
            if !finite(level_strike) {
                return Err(format!("chain level {level} not available"));
            }
            snap(&strikes, level_strike + rule.value * step)
        }
    }
}

fn fill_price(row: &ChainRow, side: i64, fill: &str) -> Result<f64, String> {
    let value = match fill {
        "mid" => row.mid(),
        "ltp" => row.ltp,
        "touch" => {
            let v = if side == INVERSE { row.bid } else { row.ask };
            if finite(v) && v > 0.0 {
                v
            } else {
                row.mid()
            }
        }
        _ => return Err(format!("fill must be one of {}", tuple_repr(&FILLS))),
    };
    if !(finite(value) && value > 0.0) {
        return Err(format!("no usable price at strike {}", fmt_g(row.strike)));
    }
    Ok(value)
}

fn check_distinct(legs: &[Leg]) -> Result<(), String> {
    let mut seen: Vec<((Kind, f64), i64)> = vec![];
    for c in legs {
        let key = (c.kind, c.strike);
        if let Some(slot) = seen.iter_mut().find(|(k, _)| *k == key) {
            if slot.1 != c.side {
                return Err(format!("legs collapse onto strike {}; widen the steps", fmt_g(c.strike)));
            }
            slot.1 = c.side;
        } else {
            seen.push((key, c.side));
        }
    }
    Ok(())
}

/// Place a template on a priced chain: resolve strikes, take entry prices and units (Python defaults:
/// expiry None, units 1, multiple None, fill "mid").
pub fn build(
    template: &StrategyTemplate,
    priced: &PricedChain,
    expiry: Option<NaiveDate>,
    units: i64,
    multiple: Option<i64>,
    fill: &str,
    cfg: &Settings,
) -> Result<StrategyBuild, String> {
    if units < 1 {
        return Err("units must be at least 1".into());
    }
    let expiry = expiry.or_else(|| priced.nearest_expiry());
    let expiry = match expiry {
        Some(h) if priced.rows.contains_key(&h) => h,
        _ => return Err("no live expiry in the priced chain".into()),
    };
    let levels = if template.specs.iter().any(|s| s.rule.mode == "chain_level") {
        Some(density_levels(&priced.frame, Some(expiry)))
    } else {
        None
    };
    let mut resolved: Vec<f64> = Vec::with_capacity(template.specs.len());
    let mut legs: Vec<Leg> = Vec::with_capacity(template.specs.len());
    for spec in &template.specs {
        let strike = resolve_strike(spec, priced, expiry, &resolved, cfg, levels)?;
        let p = priced.row(expiry, strike, spec.kind).ok_or("'NoneType' object has no attribute 'row'")?;
        let price = fill_price(&p.row, spec.side, fill)?;
        let iv = if finite(p.iv) { p.iv } else { p.curve_iv };
        legs.push(Leg::new(spec.kind, strike, expiry, spec.side, units * spec.ratio, price, iv));
        resolved.push(strike);
    }
    check_distinct(&legs)?;
    Ok(StrategyBuild {
        key: template.key.clone(),
        title: template.title.clone(),
        legs,
        multiple: match multiple {
            Some(m) if m != 0 => m,
            _ => cfg.unit_multiple,
        },
        exit: template.exit,
        defined_risk: template.defined_risk,
        spot_at_build: priced.frame.spot,
        futures_at_build: priced.futures[&expiry],
        built_at: Some(priced.now),
    })
}

/// `build(template, priced, cfg=cfg)` with every other argument at its default.
pub fn build_default(template: &StrategyTemplate, priced: &PricedChain, cfg: &Settings) -> Result<StrategyBuild, String> {
    build(template, priced, None, 1, None, "mid", cfg)
}

// ------------------------------------------------------------------------------------------------
// Payoffs
// ------------------------------------------------------------------------------------------------

/// P and L at expiry for each spot price in `prices`.
pub fn payoff_at_expiry(b: &StrategyBuild, prices: &[f64]) -> Vec<f64> {
    let mut total = vec![0.0; prices.len()];
    for c in &b.legs {
        let q = (c.side * c.units * b.multiple) as f64;
        for (t, &s) in total.iter_mut().zip(prices) {
            let value = if c.kind == Kind::Upper { np_maximum(s - c.strike, 0.0) } else { np_maximum(c.strike - s, 0.0) };
            *t += q * (value - c.entry);
        }
    }
    total
}

/// An optional function(leg) -> IV (each leg's entry IV when absent).
pub type IvFor<'a> = Option<&'a dyn Fn(&Leg) -> f64>;

fn leg_iv(c: &Leg, iv_for: IvFor, iv_shift: f64, floor: f64) -> f64 {
    let mut base = match iv_for {
        Some(f) => f(c),
        None => c.entry_iv,
    };
    if !finite(base) {
        base = c.entry_iv;
    }
    py_max(base + iv_shift, floor)
}

/// Keyword arguments of `payoff_today` (Python defaults).
#[derive(Clone, Copy)]
pub struct PayoffOpts<'a> {
    pub iv_for: IvFor<'a>,
    pub iv_shift: f64,
    /// futures / spot; defaults to the ratio at build time
    pub futures_ratio: Option<f64>,
    pub iv_floor: f64,
    pub days_ahead: f64,
    pub year_days: f64,
}

impl Default for PayoffOpts<'_> {
    fn default() -> Self {
        PayoffOpts { iv_for: None, iv_shift: 0.0, futures_ratio: None, iv_floor: 1e-4, days_ahead: 0.0, year_days: 365.0 }
    }
}

/// P and L as the spot moves, revalued with the Black-76 model, now or `days_ahead` later.
pub fn payoff_today(b: &StrategyBuild, prices: &[f64], tau: f64, rate: f64, o: &PayoffOpts) -> Vec<f64> {
    let ratio = match o.futures_ratio {
        Some(r) if r != 0.0 => r,
        _ => b.futures_at_build / b.spot_at_build,
    };
    let tau = py_max(tau - o.days_ahead / o.year_days, 0.0);
    let mut total = vec![0.0; prices.len()];
    for c in &b.legs {
        let iv = leg_iv(c, o.iv_for, o.iv_shift, o.iv_floor);
        let qty = (c.side * c.units * b.multiple) as f64;
        for (t, &x) in total.iter_mut().zip(prices) {
            let v = black_76_value(x * ratio, c.strike, tau, iv, rate, c.kind);
            *t += qty * (v - c.entry);
        }
    }
    total
}

/// Payoff curve after holding `days` calendar days (spot moves, IV unchanged).
#[allow(clippy::too_many_arguments)]
pub fn payoff_after(
    b: &StrategyBuild,
    prices: &[f64],
    days: f64,
    tau: f64,
    rate: f64,
    iv_for: IvFor,
    futures_ratio: Option<f64>,
    year_days: f64,
) -> Vec<f64> {
    payoff_today(b, prices, tau, rate, &PayoffOpts { iv_for, futures_ratio, days_ahead: days, year_days, ..Default::default() })
}

/// "selling" when the structure takes in premium, "buying" when it pays premium.
pub fn side_of(b: &StrategyBuild) -> &'static str {
    if b.net_premium() > 0.0 {
        "selling"
    } else {
        "buying"
    }
}

pub fn is_plain_buy(b: &StrategyBuild) -> bool {
    b.legs.iter().all(|c| c.side == DIRECT)
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct CostEstimate {
    pub premium_paid: f64,
    pub round_trip_costs: f64,
    pub total: f64,
}

impl CostEstimate {
    pub fn to_json(&self) -> Value {
        json!({"premium_paid": fnum(self.premium_paid), "round_trip_costs": fnum(self.round_trip_costs), "total": fnum(self.total)})
    }
}

/// Premium paid plus round-trip brokerage, taxes and slippage (`CostModel()` when no model is given).
pub fn cost_estimate(b: &StrategyBuild, costs: Option<&CostModel>) -> CostEstimate {
    let default = CostModel::default();
    let costs = costs.unwrap_or(&default);
    let paid = py_max(-b.net_premium(), 0.0);
    let trip = costs.round_trip(&b.legs, b.multiple);
    CostEstimate { premium_paid: paid, round_trip_costs: trip, total: paid + trip }
}

fn right_slope(b: &StrategyBuild) -> f64 {
    b.legs.iter().filter(|c| c.kind == Kind::Upper).map(|c| c.side * c.units * b.multiple).sum::<i64>() as f64
}

fn sorted_strikes(b: &StrategyBuild) -> Vec<f64> {
    let mut s: Vec<f64> = b.legs.iter().map(|c| c.strike).collect();
    s.sort_by(|a, b| a.total_cmp(b));
    s.dedup();
    s
}

/// (maximum profit, maximum loss) at expiry; +inf / -inf when unbounded.
pub fn extremes(b: &StrategyBuild) -> Result<(f64, f64), String> {
    b.expiry()?;
    let mut points = vec![0.0];
    points.extend(sorted_strikes(b));
    let values = payoff_at_expiry(b, &points);
    let slope = right_slope(b);
    let max_profit = if slope > 0.0 { f64::INFINITY } else { quant::util::np_max(&values) };
    let max_loss = if slope < 0.0 { f64::NEG_INFINITY } else { np_min(&values) };
    Ok((max_profit, max_loss))
}

fn np_min(a: &[f64]) -> f64 {
    let mut m = f64::INFINITY;
    for &x in a {
        if x.is_nan() {
            return f64::NAN;
        }
        if x < m {
            m = x;
        }
    }
    m
}

/// Spot prices where the payoff at expiry crosses zero.
pub fn breakevens(b: &StrategyBuild) -> Result<Vec<f64>, String> {
    b.expiry()?;
    let mut points = vec![0.0];
    points.extend(sorted_strikes(b));
    let values = payoff_at_expiry(b, &points);
    let mut roots: Vec<f64> = vec![];
    for i in 0..points.len().saturating_sub(1) {
        let (x0, v0, x1, v1) = (points[i], values[i], points[i + 1], values[i + 1]);
        if v0 == 0.0 && x0 > 0.0 {
            roots.push(x0);
        } else if v0 * v1 < 0.0 {
            roots.push(x0 + (x1 - x0) * (-v0) / (v1 - v0));
        }
    }
    let (last_x, last_v) = (points[points.len() - 1], values[values.len() - 1]);
    let slope = right_slope(b);
    if last_v == 0.0 {
        roots.push(last_x);
    } else if slope != 0.0 && last_v * slope < 0.0 {
        roots.push(last_x - last_v / slope);
    }
    let mut out: Vec<f64> = vec![];
    for r in roots {
        if out.last().map(|l| (r - l).abs() > 1e-9).unwrap_or(true) {
            out.push(py_round(r, 6));
        }
    }
    Ok(out)
}

/// Position Greeks in currency (delta against the futures).
pub fn net_greeks(b: &StrategyBuild, futures: f64, tau: f64, rate: f64, iv_for: IvFor, year_days: f64) -> Greeks {
    let mut total = Greeks::default();
    for c in &b.legs {
        let iv = leg_iv(c, iv_for, 0.0, 1e-4);
        let one = black_76_greeks(futures, c.strike, tau, iv, rate, c.kind, year_days);
        total = total + one.scaled((c.side * c.units * b.multiple) as f64);
    }
    total
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct ExitLevels {
    /// exit when P and L falls to this level
    pub sl_gd: f64,
    /// exit when P and L rises to this level
    pub target_gd: f64,
    pub time_exit: Dt,
}

pub fn exit_levels(b: &StrategyBuild, cfg: &Settings) -> Result<ExitLevels, String> {
    let premium = b.net_premium().abs();
    let (max_profit, max_loss) = extremes(b)?;
    let mut sl = -b.exit.sl_multiple * premium;
    if finite(max_loss) {
        sl = py_max(sl, max_loss); // never beyond the structure's own maximum loss
    }
    let target = b.exit.target_fraction * if finite(max_profit) { max_profit } else { premium };
    let when = session_bounds(b.expiry()?, cfg).1 - Duration::minutes(b.exit.time_exit_minutes);
    Ok(ExitLevels { sl_gd: sl, target_gd: target, time_exit: when })
}

#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct MarginEstimate {
    pub scan_loss: f64,
    pub exposure: f64,
    pub total: f64,
    pub worst_move_pct: f64,
    pub worst_iv_shift: f64,
    pub gross_exposure: f64,
    pub buy_premium: f64,
    pub broker_total: f64,
}

impl MarginEstimate {
    pub fn to_json(&self) -> Value {
        json!({"scan_loss": fnum(self.scan_loss), "exposure": fnum(self.exposure), "total": fnum(self.total),
               "worst_move_pct": fnum(self.worst_move_pct), "worst_iv_shift": fnum(self.worst_iv_shift),
               "gross_exposure": fnum(self.gross_exposure), "buy_premium": fnum(self.buy_premium),
               "broker_total": fnum(self.broker_total)})
    }
}

/// Scenario-scan estimate of the margin a strategy ties up: the position revalued one day ahead over spot
/// moves of 0, 1/3, 2/3 and 3/3 of cfg.scan_move_pct both ways (IV up and down by cfg.scan_iv_shift), plus two
/// extreme moves at a reduced weight. `total` adds the net-issued exposure; `broker_total` the gross short
/// exposure and the long premium outlay (NSE peak margin).
pub fn margin_estimate(b: &StrategyBuild, spot: f64, tau: f64, rate: f64, cfg: &Settings, iv_for: IvFor) -> MarginEstimate {
    if is_plain_buy(b) {
        return MarginEstimate::default();
    }
    let base = payoff_today(b, &[spot], tau, rate, &PayoffOpts { iv_for, iv_floor: cfg.iv_floor, ..Default::default() })[0];
    let later = py_max(tau - 1.0 / cfg.year_days, 0.0);
    let mut scenarios: Vec<(f64, f64, f64)> = Vec::with_capacity(16);
    for frac in [0.0, 1.0 / 3.0, -1.0 / 3.0, 2.0 / 3.0, -2.0 / 3.0, 1.0, -1.0] {
        for shift in [cfg.scan_iv_shift, -cfg.scan_iv_shift] {
            scenarios.push((frac * cfg.scan_move_pct, shift, 1.0));
        }
    }
    for frac in [cfg.extreme_move_multiple, -cfg.extreme_move_multiple] {
        scenarios.push((frac * cfg.scan_move_pct, 0.0, cfg.extreme_weight));
    }
    let (mut worst, mut worst_move, mut worst_shift) = (0.0, 0.0, 0.0);
    for (mv, shift, weight) in scenarios {
        let value = payoff_today(
            b,
            &[spot * (1.0 + mv)],
            later,
            rate,
            &PayoffOpts { iv_for, iv_shift: shift, iv_floor: cfg.iv_floor, ..Default::default() },
        )[0];
        let loss = (base - value) * weight;
        if loss > worst {
            worst = loss;
            worst_move = mv;
            worst_shift = shift;
        }
    }
    let mut net_issued: i64 = 0;
    let mut total_issued: i64 = 0;
    for kind in [Kind::Upper, Kind::Lower] {
        let issued: i64 = b.legs.iter().filter(|c| c.kind == kind && c.side == INVERSE).map(|c| c.units).sum();
        let held: i64 = b.legs.iter().filter(|c| c.kind == kind && c.side == DIRECT).map(|c| c.units).sum();
        net_issued += (issued - held).max(0);
        total_issued += issued;
    }
    let mult = b.multiple as f64;
    let exposure = cfg.exposure_pct * spot * mult * net_issued as f64;
    let gross_exposure = cfg.exposure_pct * spot * mult * total_issued as f64;
    let buy_premium = py_sum(b.legs.iter().filter(|c| c.side == DIRECT).map(|c| ((c.units * b.multiple) as f64) * c.entry));
    let broker_total = worst + gross_exposure + buy_premium;
    MarginEstimate {
        scan_loss: worst,
        exposure,
        total: worst + exposure,
        worst_move_pct: worst_move * 100.0,
        worst_iv_shift: worst_shift,
        gross_exposure,
        buy_premium,
        broker_total,
    }
}

/// Everything the simulator and evaluator need about one built strategy, at current market state.
pub fn describe(b: &StrategyBuild, priced: &PricedChain, cfg: &Settings) -> Result<Value, String> {
    let expiry = b.expiry()?;
    let tau = *priced.taus.get(&expiry).ok_or_else(|| date_iso(expiry))?;
    let fwd = priced.futures[&expiry];
    let spot = priced.frame.spot;
    let iv_now = |c: &Leg| -> f64 {
        let current = priced.current_iv(c.expiry, c.strike, c.kind);
        if finite(current) {
            current
        } else {
            c.entry_iv
        }
    };
    let (max_profit, max_loss) = extremes(b)?;
    let levels = exit_levels(b, cfg)?;
    let margin = margin_estimate(b, spot, tau, priced.rate, cfg, Some(&iv_now));
    let costs = CostModel::from_settings(cfg);
    let estimate = cost_estimate(b, Some(&costs));
    let gd_now = payoff_today(
        b,
        &[spot],
        tau,
        priced.rate,
        &PayoffOpts { iv_for: Some(&iv_now), futures_ratio: Some(fwd / spot), ..Default::default() },
    )[0];
    let greeks = net_greeks(b, fwd, tau, priced.rate, Some(&iv_now), cfg.year_days);
    let mut m = Map::new();
    m.insert("key".into(), json!(b.key));
    m.insert("title".into(), json!(b.title));
    m.insert("expiry".into(), json!(date_iso(expiry)));
    m.insert("defined_risk".into(), json!(b.defined_risk));
    m.insert("legs".into(), Value::Array(b.legs.iter().map(|c| c.to_dict()).collect()));
    m.insert("net_premium".into(), fnum(b.net_premium()));
    m.insert("max_profit".into(), fnum(max_profit));
    m.insert("max_loss".into(), fnum(max_loss));
    m.insert("breakevens".into(), Value::Array(breakevens(b)?.into_iter().map(fnum).collect()));
    m.insert("margin".into(), margin.to_json());
    m.insert(
        "exit".into(),
        json!({"sl_gd": fnum(levels.sl_gd), "target_gd": fnum(levels.target_gd), "time_exit": dt_iso(&levels.time_exit)}),
    );
    m.insert("net_greeks".into(), json!({"delta": fnum(greeks.delta), "gamma": fnum(greeks.gamma),
                                          "theta": fnum(greeks.theta), "vega": fnum(greeks.vega)}));
    m.insert("gd_now".into(), fnum(gd_now));
    m.insert("side".into(), json!(side_of(b)));
    m.insert("cost_estimate".into(), estimate.to_json());
    m.insert(
        "max_loss_with_costs".into(),
        fnum(if finite(max_loss) { max_loss - estimate.round_trip_costs } else { max_loss }),
    );
    Ok(Value::Object(m))
}
