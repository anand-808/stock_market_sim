//! The order half of `DeskState.groww_action`: sync, baskets and single orders on a connected Groww client.

use feeds::groww::{BasketOptions, GrowwTrader, ModifyRequest, OrderRequest, StockOrderLeg};
use serde_json::{json, Map, Value};
use server::DeskError;
use sim::simlab::outright_kind;
use sim::stocklab::{is_stock, sim_spot, underlying_of};

use crate::helpers::{float_of, int_of, opt_float, opt_int, str_or};
use crate::live::broker_err;

fn basket_options(b: &Value) -> Result<BasketOptions, DeskError> {
    let buf = match b.get("limit_buffer_pct") {
        Some(v) if dcore::pyjson::truthy(v) => float_of(v)?,
        _ => 0.0,
    };
    Ok(BasketOptions {
        product: str_or(b, "product", "NRML"),
        order_type: str_or(b, "order_type", "MARKET"),
        unit_multiple: opt_int(b.get("unit_multiple"))?,
        underlying: str_or(b, "underlying", dcore::underlyings::active().fo_symbol),
        limit_buffer_pct: buf,
    })
}

fn legs(b: &Value) -> Result<Vec<Map<String, Value>>, DeskError> {
    match b.get("legs") {
        Some(Value::Array(a)) => a
            .iter()
            .map(|l| l.as_object().cloned().ok_or_else(|| DeskError::bad("each leg must be an object")))
            .collect(),
        Some(v) if dcore::pyjson::truthy(v) => Err(DeskError::bad("legs must be a list")),
        _ => Ok(vec![]),
    }
}

fn int_or_zero(b: &Value, name: &str) -> Result<i64, DeskError> {
    match b.get(name) {
        Some(v) if dcore::pyjson::truthy(v) => int_of(v),
        _ => Ok(0),
    }
}

fn with_execution(trader: &GrowwTrader, segment: &str, res: Value) -> Result<Value, DeskError> {
    // the orders went in: a failed read of the account after them must not read as a failed order
    let mut snap = trader.account_snapshot(segment).unwrap_or_else(|e| json!({"status": trader.status(), "snapshot_error": e.to_string()}));
    if let Some(m) = snap.as_object_mut() {
        m.insert("execution".into(), res);
    }
    Ok(snap)
}

/// The legs of a stock order from the order gateway: `[{instrument, side, qty, entry}]`. Only shares and options on
/// stocks at a real price: an index goes through the F&O side, and a simulated contract doesn't exist on Groww.
fn stock_legs(b: &Value) -> Result<Vec<StockOrderLeg>, DeskError> {
    let raw = b.get("legs").and_then(Value::as_array).filter(|a| !a.is_empty()).ok_or_else(|| DeskError::bad("The order has no legs."))?;
    raw.iter()
        .map(|l| {
            let inst = l.get("instrument").filter(|v| v.is_object()).ok_or_else(|| DeskError::bad("Each leg needs its instrument."))?;
            let kind = outright_kind(inst);
            let name = underlying_of(inst);
            if !is_stock(inst, &kind) {
                return Err(DeskError::bad(format!("{name} is not a stock: send it from the F&O side.")));
            }
            let code = inst.get("ws_code").and_then(Value::as_str).unwrap_or("");
            if sim_spot(inst).is_some() || code.to_uppercase().starts_with("SIM") {
                return Err(DeskError::bad(format!("{name}: this is a simulated price, so it can't go to Groww. Open the live option chain.")));
            }
            let contract = match kind.as_str() {
                "stock" => None,
                "option" => {
                    let expiry = inst.get("expiry").and_then(Value::as_str).and_then(|e| dcore::clock::parse_date(e.get(..10)?));
                    let strike = opt_float(inst.get("strike"))?;
                    let call = match str_or(inst, "option_type", "").to_uppercase().as_str() {
                        "CE" => Some(true),
                        "PE" => Some(false),
                        _ => None,
                    };
                    Some(expiry.zip(strike).zip(call).map(|((e, k), c)| (e, k, c)).ok_or_else(|| DeskError::bad(format!("{name}: the option's strike or expiry is missing.")))?)
                }
                _ => return Err(DeskError::bad("Only shares and options on stocks can go to Groww from here.")),
            };
            let qty = opt_float(l.get("qty"))?.filter(|q| q.is_finite() && *q > 0.0 && q.fract() == 0.0).ok_or_else(|| DeskError::bad("The quantity must be a whole number above zero."))?;
            let buy = match str_or(l, "side", "").to_lowercase().as_str() {
                "buy" => true,
                "sell" => false,
                _ => return Err(DeskError::bad("Each leg must say buy or sell.")),
            };
            Ok(StockOrderLeg { underlying: name, contract, buy, quantity: qty as i64, price: opt_float(l.get("entry"))? })
        })
        .collect()
}

/// A stock order (`"book": "stocks"`): its margin check, or the order itself. `groww_action` has already refused to
/// place anything with real orders off or without the confirmation.
fn stock_order(trader: &GrowwTrader, place: bool, b: &Value) -> Result<Value, DeskError> {
    let legs = stock_legs(b)?;
    let product = str_or(b, "product", if legs[0].contract.is_none() { "CNC" } else { "NRML" });
    let orders = trader.prepare_stock_orders(&legs, &product, &str_or(b, "order_type", "LIMIT")).map_err(broker_err)?;
    if !place {
        return trader.preview_stock_orders(&orders).map_err(broker_err);
    }
    let segment = orders[0].req.segment.clone();
    let res = trader.place_stock_orders(&orders).map_err(broker_err)?;
    with_execution(trader, &segment, res)
}

/// The orders an order of the page comes to, as Groww would get them. Nothing is sent.
pub fn orders_of(trader: &GrowwTrader, b: &Value) -> Result<Vec<Value>, DeskError> {
    if b.get("book").and_then(Value::as_str) == Some("stocks") {
        let legs = stock_legs(b)?;
        let product = str_or(b, "product", if legs[0].contract.is_none() { "CNC" } else { "NRML" });
        let orders = trader.prepare_stock_orders(&legs, &product, &str_or(b, "order_type", "LIMIT")).map_err(broker_err)?;
        return Ok(orders.into_iter().map(|o| o.view).collect());
    }
    Ok(trader.prepare_basket_orders(&legs(b)?, &basket_options(b)?).map_err(broker_err)?.iter().map(|o| o.to_json()).collect())
}

pub fn groww_order_action(trader: &GrowwTrader, action: &str, body: &Map<String, Value>, segment: &str) -> Result<Value, DeskError> {
    let b = &Value::Object(body.clone());
    if b.get("book").and_then(Value::as_str) == Some("stocks") && matches!(action, "preview_basket" | "place_basket") {
        return stock_order(trader, action == "place_basket", b);
    }
    match action {
        "sync" => trader.account_snapshot(segment).map_err(broker_err),
        "preview_basket" => trader.preview_basket(&legs(b)?, &basket_options(b)?).map_err(broker_err),
        "place_basket" => {
            let res = trader.place_basket(&legs(b)?, &basket_options(b)?).map_err(broker_err)?;
            with_execution(trader, segment, res)
        }
        "place_order" => {
            let mut o = OrderRequest::new(&str_or(b, "trading_symbol", ""), int_or_zero(b, "quantity")?, &str_or(b, "transaction_type", "BUY"));
            o.order_type = str_or(b, "order_type", "MARKET");
            o.product = str_or(b, "product", "NRML");
            o.exchange = str_or(b, "exchange", "NSE");
            o.segment = segment.to_string();
            o.price = opt_float(b.get("price"))?;
            o.trigger_price = opt_float(b.get("trigger_price"))?;
            let res = trader.place_order(&o).map_err(broker_err)?;
            with_execution(trader, segment, res)
        }
        "modify_order" => {
            let m = ModifyRequest {
                segment: Some(segment.to_string()),
                quantity: opt_int(b.get("quantity"))?,
                price: opt_float(b.get("price"))?,
                trigger_price: opt_float(b.get("trigger_price"))?,
                order_type: b.get("order_type").filter(|v| !v.is_null()).map(misc::util::py_str),
                validity: None,
            };
            let res = trader.modify_order(&str_or(b, "groww_order_id", ""), &m).map_err(broker_err)?;
            with_execution(trader, segment, res)
        }
        "cancel_order" => {
            let res = trader.cancel_order(&str_or(b, "groww_order_id", ""), segment).map_err(broker_err)?;
            with_execution(trader, segment, res)
        }
        "square_off" => {
            let res = trader
                .square_off_position(
                    &str_or(b, "trading_symbol", ""),
                    int_or_zero(b, "quantity")?,
                    &str_or(b, "exchange", "NSE"),
                    segment,
                    &str_or(b, "product", "NRML"),
                )
                .map_err(broker_err)?;
            with_execution(trader, segment, res)
        }
        other => Err(DeskError::bad(format!("unknown groww action {}", misc::util::py_repr_str(other)))),
    }
}
