//! Option chains of F&O stocks on the Market page: the stock list, a live chain from the broker, or a simulated
//! one (Black-Scholes around a spot price) when no broker is connected or the page asks for one. Orders from it go
//! into the simulator only, as trades on other instruments (`outright_execute`).

use chrono::NaiveDate;
use feeds::feeds::BrokerError;
use feeds::stock_chain::{self as sc, SimChainArgs};
use serde_json::{json, Value};
use server::pystd::Query;
use server::DeskError;

use crate::live::broker_err;
use crate::state::DeskState;

/// Strikes each side when the page does not say.
pub const STOCK_CHAIN_EACH_SIDE: i64 = 15;
/// At-the-money volatility of a simulated chain when the page does not say.
pub const SIM_DEFAULT_IV: f64 = 0.30;

/// The code prefix of simulated stock option contracts.
pub fn is_sim_stock_code(code: &str) -> bool {
    code.trim_start().starts_with("SIMSTK:")
}

fn clean_symbol(raw: &str) -> Result<String, DeskError> {
    let s = raw.trim().to_uppercase();
    if s.is_empty() {
        return Err(DeskError::bad("symbol is required (an F&O stock such as RELIANCE)"));
    }
    if s.len() > 30 || !s.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, '&' | '-' | '_')) {
        return Err(DeskError::bad("symbol must be an NSE stock symbol (letters, digits, & or -)"));
    }
    Ok(s)
}

impl DeskState {
    /// The live feed when its token works.
    pub(crate) fn active_feed(&self) -> Option<std::sync::Arc<dyn crate::feed::DeskFeed>> {
        let feed = self.inner.lock().live_feed.clone();
        feed.filter(|f| f.token_status().as_deref() == Some("active"))
    }

    pub fn fno_stocks_impl(&self) -> Result<Value, DeskError> {
        let hint = "Connect INDstocks in Broker settings for the list of F&O stocks and their live chains. A simulated chain works for any stock: type its symbol and price.";
        let Some(feed) = self.active_feed() else {
            return Ok(json!({"live": false, "source": "none", "stocks": [], "hint": hint}));
        };
        match feed.fno_stocks() {
            None => Ok(json!({"live": false, "source": feed.name(), "stocks": [],
                              "hint": format!("{} cannot list F&O stocks here. A simulated chain works for any stock: type its symbol and price.", feed.name())})),
            Some(Ok(list)) => {
                let stocks: Vec<Value> = list.iter().map(|s| s.to_json()).collect();
                Ok(json!({"live": true, "source": feed.name(), "count": stocks.len(), "stocks": stocks}))
            }
            Some(Err(BrokerError::TokenExpired(m))) => Ok(json!({"live": false, "source": feed.name(), "stocks": [], "needs_token": true, "error": m})),
            Some(Err(e)) => Err(broker_err(e)),
        }
    }

    pub fn stock_chain_impl(&self, query: &Query) -> Result<Value, DeskError> {
        let first = |k: &str| query.get(k).and_then(|v| v.first()).map(|s| s.trim().to_string()).filter(|s| !s.is_empty());
        let symbol = clean_symbol(&first("symbol").unwrap_or_default())?;
        let expiry = match first("expiry") {
            Some(e) => Some(NaiveDate::parse_from_str(&e, "%Y-%m-%d").map_err(|_| DeskError::bad("expiry must be a date like 2026-12-29"))?),
            None => None,
        };
        let each_side = match first("strikes") {
            Some(n) => n.parse::<i64>().map_err(|_| DeskError::bad("strikes must be a whole number"))?,
            None => STOCK_CHAIN_EACH_SIDE,
        }
        .clamp(1, 50);
        let number = |k: &str| -> Result<Option<f64>, DeskError> {
            match first(k) {
                None => Ok(None),
                Some(t) => match t.parse::<f64>() {
                    Ok(x) if x.is_finite() && x > 0.0 => Ok(Some(x)),
                    _ => Err(DeskError::bad(format!("{k} must be a number above zero"))),
                },
            }
        };
        let feed = self.active_feed();
        let mode = match first("mode").as_deref() {
            Some("sim") | Some("simulated") => "sim",
            Some("live") => "live",
            Some(other) => return Err(DeskError::bad(format!("mode must be live or sim, not {other}"))),
            None if feed.as_ref().is_some_and(|f| f.fno_stocks().is_some()) => "live",
            None => "sim",
        };
        if mode == "live" {
            let Some(feed) = feed else {
                return Err(DeskError::bad("Live stock chains need INDstocks connected in Broker settings (with today's token). Switch to Simulated to draw one around a price you type."));
            };
            let Some(res) = feed.stock_chain(&symbol, expiry, each_side) else {
                return Err(DeskError::bad(format!("{} cannot fetch stock option chains. Switch to Simulated.", feed.name())));
            };
            let mut view = res.map_err(broker_err)?;
            if let Some(m) = view.as_object_mut() {
                m.insert("mode".into(), json!("live"));
            }
            return Ok(view);
        }
        // simulated: the broker's stock list and quote when there is one, else what the page typed
        let now = self.now();
        let today = dcore::clock::localize(now, &self.cfg).date_naive();
        let stock = feed.as_ref().and_then(|f| f.fno_stocks()).and_then(|r| r.ok()).and_then(|l| l.into_iter().find(|s| s.symbol == symbol || s.key == symbol));
        let mut spot = number("spot")?;
        let mut spot_from = "typed";
        if spot.is_none() {
            if let (Some(f), Some(s)) = (&feed, &stock) {
                if let Ok(q) = f.fetch_quote(&Value::Object(s.equity.to_json())) {
                    spot = ["ltp", "last_price", "close"].iter().find_map(|k| q.get(*k).and_then(Value::as_f64)).filter(|x| x.is_finite() && *x > 0.0);
                    spot_from = "live";
                }
            }
        }
        let Some(spot) = spot else {
            return Err(DeskError::bad(format!("Type {symbol}'s price to draw a simulated chain around it.")));
        };
        let iv = match number("iv")? {
            Some(x) if x > 3.0 => x / 100.0,
            Some(x) => x,
            None => SIM_DEFAULT_IV,
        }
        .clamp(0.05, 3.0);
        let expiries: Vec<NaiveDate> = match &stock {
            Some(s) => s.expiries.iter().copied().filter(|e| dcore::clock::tau_years(&now, *e, &self.cfg) > 0.0).collect(),
            None => sc::sim_monthly_expiries(today, 3).into_iter().filter(|e| dcore::clock::tau_years(&now, *e, &self.cfg) > 0.0).collect(),
        };
        let expiries = if expiries.is_empty() { sc::sim_monthly_expiries(today + chrono::Duration::days(1), 3) } else { expiries };
        let chosen = match expiry {
            Some(e) if expiries.contains(&e) => e,
            _ => expiries[0],
        };
        let name = stock.as_ref().map(|s| s.equity.name().into_owned()).unwrap_or_else(|| symbol.clone());
        let step = number("step")?.unwrap_or_else(|| sc::sim_strike_step(spot));
        let args = SimChainArgs {
            symbol: &symbol,
            name: &name,
            spot,
            iv,
            expiry: chosen,
            expiries: &expiries,
            each_side,
            step,
            lot_size: stock.as_ref().and_then(|s| s.lot_size),
        };
        let mut view = sc::simulated_chain(&args, &now, &self.cfg);
        if let Some(m) = view.as_object_mut() {
            m.insert("mode".into(), json!("sim"));
            m.insert("spot_from".into(), json!(spot_from));
            m.insert("expiries_from".into(), json!(if stock.is_some() { "broker" } else { "estimated" }));
        }
        Ok(view)
    }

    /// The quote of a simulated stock option (`SIMSTK:` code), repriced at the desk's clock.
    pub fn sim_stock_quote(&self, code: &str) -> Result<Value, DeskError> {
        sc::sim_quote(code, &self.now(), &self.cfg).ok_or_else(|| DeskError::bad(format!("not a simulated stock option code: {code}")))
    }
}
