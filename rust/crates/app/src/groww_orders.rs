//! The order half of `DeskState.groww_action`: sync, baskets and single orders on a connected Groww client.

use feeds::groww::{BasketOptions, GrowwTrader, ModifyRequest, OrderRequest};
use serde_json::{Map, Value};
use server::DeskError;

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
    let mut snap = trader.account_snapshot(segment).map_err(broker_err)?;
    if let Some(m) = snap.as_object_mut() {
        m.insert("execution".into(), res);
    }
    Ok(snap)
}

pub fn groww_order_action(trader: &GrowwTrader, action: &str, body: &Map<String, Value>, segment: &str) -> Result<Value, DeskError> {
    let b = &Value::Object(body.clone());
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
