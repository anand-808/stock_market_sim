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

/// A stock page's graph ranges: the name, the candles' length, the days asked for (weekends and holidays in), the most
/// days INDstocks gives in one call at that length, and how many trading days of them are kept.
const RANGES: [(&str, &str, i64, i64, Option<usize>); 7] = [
    ("1D", "1minute", 7, 7, Some(1)),
    ("1W", "15minute", 12, 7, Some(5)),
    ("1M", "60minute", 31, 15, None),
    ("3M", "1day", 92, 365, None),
    ("6M", "1day", 183, 365, None),
    ("1Y", "1day", 365, 365, None),
    ("ALL", "1week", 3650, 365, None),
];

/// The candles of a code back over `days`, newest window first, `[ts, open, high, low, close]` oldest first. A window
/// with no candle ends the walk once some are in: that is where the broker's history starts.
pub(crate) fn walk_candles(feed: &dyn store::history_days::BrokerGet, code: &str, interval: &str, now: &dcore::clock::Dt, days: i64, window: i64) -> Result<Vec<Value>, String> {
    let (mut end, oldest) = (now.timestamp(), now.timestamp() - days * 86400);
    let mut bars: Vec<(i64, Value)> = vec![];
    let mut asked = 0;
    while end > oldest {
        let start = (end - window * 86400).max(oldest);
        let params = [("scrip-codes", code.to_string()), ("start_time", (start * 1000).to_string()), ("end_time", (end * 1000).to_string())];
        let body = match feed.get_json(&format!("/market/historical/{interval}"), &params, 20.0) {
            Ok(b) => b,
            Err(e) if bars.is_empty() => return Err(e),
            Err(e) => {
                log::warn!("the older candles of {code}: {e}");
                break;
            }
        };
        let had = bars.len();
        for c in body["data"][code]["candles"].as_array().into_iter().flatten() {
            let Some(ts) = c["ts"].as_f64() else { continue };
            // seconds, or milliseconds
            let ts = if ts > 1e11 { (ts / 1000.0) as i64 } else { ts as i64 };
            let px = |k: &str| c[k].as_f64().filter(|x| x.is_finite() && *x > 0.0);
            if let (Some(o), Some(h), Some(l), Some(x)) = (px("o"), px("h"), px("l"), px("c")) {
                bars.push((ts, json!([ts, o, h, l, x])));
            }
        }
        asked += 1;
        if bars.len() == had && (had > 0 || asked >= 3) {
            break;
        }
        end = start;
    }
    bars.sort_by_key(|b| b.0);
    bars.dedup_by_key(|b| b.0);
    Ok(bars.into_iter().map(|b| b.1).collect())
}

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

    /// A stock page's graph: the candles of one range of a stock, or of an option when its code is sent, oldest first.
    /// "1D" is the last trading day, with the close before it to measure the day from. INDstocks is asked window by
    /// window ([`RANGES`]); "All" goes back until a year has no candle.
    pub fn stock_chart_impl(&self, query: &Query) -> Result<Value, DeskError> {
        let first = |k: &str| query.get(k).and_then(|v| v.first()).map(|s| s.trim().to_string()).filter(|s| !s.is_empty());
        let range = first("range").unwrap_or_else(|| "1D".into()).to_uppercase();
        let Some(&(_, interval, days, window, keep_days)) = RANGES.iter().find(|r| r.0 == range) else {
            return Err(DeskError::bad(format!("range must be one of {}", RANGES.map(|r| r.0).join(", "))));
        };
        let mut code = first("code").unwrap_or_default().replace(':', "_");
        if code.len() > 40 || !code.chars().all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-') {
            return Err(DeskError::bad("code has characters a broker code never has"));
        }
        let symbol = first("symbol").map(|s| clean_symbol(&s)).transpose()?.unwrap_or_default();
        let feed = self.active_feed();
        let stock = if symbol.is_empty() { None } else { feed.as_ref().and_then(|f| f.fno_stocks()).and_then(|r| r.ok()).and_then(|l| l.into_iter().find(|s| s.symbol == symbol || s.key == symbol)) };
        if let (true, Some(s)) = (code.is_empty(), &stock) {
            code = s.equity.rest_code().into_owned();
        }
        let zone = dcore::clock::market_zone(&self.cfg);
        let mut out = json!({
            "symbol": symbol, "code": code, "range": range, "interval": interval, "bars": [], "prev_close": null, "from": null, "note": "", "tz_offset_seconds": zone.local_minus_utc(),
            "name": stock.as_ref().map(|s| s.equity.name().into_owned()).or(first("name").map(|n| n.chars().take(80).collect())).unwrap_or(symbol.clone()),
            "instrument": stock.as_ref().map(|s| Value::Object(s.equity.to_json())), "lot_size": stock.as_ref().and_then(|s| s.lot_size), "has_options": stock.is_some(), "connected": feed.is_some(),
        });
        let Some(broker) = self.history_feed() else {
            out["note"] = json!("The graph needs INDstocks: save today's token in Settings.");
            return Ok(out);
        };
        if code.is_empty() {
            out["note"] = json!(format!("INDstocks' list has no stock called {symbol}."));
            return Ok(out);
        }
        let key = (code.clone(), range.clone());
        let fresh = if range == "1D" { 20 } else { 600 };
        let kept = self.graphs.lock().get(&key).filter(|(at, _)| at.elapsed().as_secs() < fresh).map(|x| x.1.clone());
        let got = match kept {
            Some(v) => v,
            None => {
                let v = match walk_candles(broker.as_ref(), &code, interval, &self.now(), days, window) {
                    Ok(bars) => bars,
                    Err(e) => {
                        out["note"] = json!(format!("INDstocks did not send this graph: {}", e.chars().take(200).collect::<String>()));
                        return Ok(out);
                    }
                };
                // a guest's may be cut short by the guests' allowance at the broker
                if !dcore::guest::on() {
                    let mut g = self.graphs.lock();
                    g.retain(|_, (at, _)| at.elapsed().as_secs() < 600);
                    g.insert(key, (std::time::Instant::now(), json!(v)));
                }
                json!(v)
            }
        };
        let mut bars = got.as_array().cloned().unwrap_or_default();
        let day_of = |b: &Value| b[0].as_i64().and_then(|t| chrono::DateTime::from_timestamp(t, 0)).map(|t| t.with_timezone(&zone).date_naive());
        if let Some(keep) = keep_days {
            let mut seen: Vec<NaiveDate> = bars.iter().filter_map(day_of).collect();
            seen.dedup();
            if seen.len() > keep {
                let from = seen[seen.len() - keep];
                let cut = bars.iter().position(|b| day_of(b).is_some_and(|d| d >= from)).unwrap_or(0);
                out["prev_close"] = if cut > 0 { bars[cut - 1][4].clone() } else { Value::Null };
                bars.drain(..cut);
            }
        }
        out["from"] = bars.first().and_then(day_of).map(|d| json!(dcore::clock::date_iso(d))).unwrap_or(Value::Null);
        out["day"] = bars.last().and_then(day_of).map(|d| json!(dcore::clock::date_iso(d))).unwrap_or(Value::Null);
        if bars.is_empty() {
            out["note"] = json!("INDstocks has no prices for this in that time.");
        }
        out["bars"] = Value::Array(bars);
        Ok(out)
    }

    /// The quote of a simulated stock option (`SIMSTK:` code), repriced at the desk's clock.
    pub fn sim_stock_quote(&self, code: &str) -> Result<Value, DeskError> {
        sc::sim_quote(code, &self.now(), &self.cfg).ok_or_else(|| DeskError::bad(format!("not a simulated stock option code: {code}")))
    }
}
