//! Groww's smart orders: they wait at Groww, so they work with the desk off. `GTT`: one order sent when a price is reached.
//! `OCO`: a stop and a target on a position that is held; the one that comes first cancels the other.
//! (https://groww.in/trade-api/docs/curl/smart-orders)

use serde_json::{json, Map, Value};

use crate::feeds::{BrokerError, FeedResult};
use crate::groww::GrowwTrader;
use crate::http;

/// An order to wait at Groww. Every price is a price of the contract itself.
#[derive(Clone, Debug, PartialEq)]
pub struct SmartOrder {
    /// 8 to 20 letters and digits, two hyphens at most: the same one twice is one order at Groww
    pub reference_id: String,
    pub segment: String,
    pub exchange: String,
    pub trading_symbol: String,
    pub product: String,
    pub quantity: i64,
    /// all that is held of it now, below zero when sold (an OCO is checked against it)
    pub net: i64,
    /// it buys (it closes something sold)
    pub buy: bool,
    pub trigger: f64,
    /// the worst price it may fill at
    pub limit: f64,
    /// a target makes it an OCO: (trigger, limit)
    pub target: Option<(f64, f64)>,
}

fn px(x: f64) -> String {
    format!("{x:.2}")
}

fn text<'a>(v: &'a Value, k: &str) -> &'a str {
    v.get(k).and_then(Value::as_str).unwrap_or("")
}

impl SmartOrder {
    pub fn kind(&self) -> &'static str {
        if self.target.is_some() { "OCO" } else { "GTT" }
    }

    pub fn body(&self) -> Value {
        let side = if self.buy { "BUY" } else { "SELL" };
        let mut m = Map::new();
        m.insert("reference_id".into(), json!(self.reference_id));
        m.insert("smart_order_type".into(), json!(self.kind()));
        m.insert("segment".into(), json!(self.segment));
        m.insert("trading_symbol".into(), json!(self.trading_symbol));
        m.insert("quantity".into(), json!(self.quantity));
        match self.target {
            Some((t, l)) => {
                m.insert("net_position_quantity".into(), json!(self.net));
                m.insert("transaction_type".into(), json!(side));
                m.insert("target".into(), json!({"trigger_price": px(t), "order_type": "LIMIT", "price": px(l)}));
                m.insert("stop_loss".into(), json!({"trigger_price": px(self.trigger), "order_type": "SL", "price": px(self.limit)}));
            }
            None => {
                m.insert("trigger_price".into(), json!(px(self.trigger)));
                m.insert("trigger_direction".into(), json!(if self.buy { "UP" } else { "DOWN" }));
                m.insert("order".into(), json!({"order_type": "LIMIT", "price": px(self.limit), "transaction_type": side}));
            }
        }
        m.insert("product_type".into(), json!(self.product));
        m.insert("exchange".into(), json!(self.exchange));
        m.insert("duration".into(), json!("DAY"));
        Value::Object(m)
    }
}

impl GrowwTrader {
    /// Leaves the order at Groww; its id there. When the answer got lost, the list says whether it arrived.
    pub fn create_smart(&self, o: &SmartOrder) -> FeedResult<String> {
        if o.quantity <= 0 || !(o.trigger > 0.0 && o.limit > 0.0) {
            return Err(BrokerError::Value("a waiting order needs a quantity and prices above zero".into()));
        }
        match self.api("POST", "/order-advance/create", None, Some(&o.body())) {
            Ok(v) if !text(&v, "smart_order_id").is_empty() => Ok(text(&v, "smart_order_id").to_string()),
            Ok(_) => self.find_smart(o)?.ok_or_else(|| BrokerError::Broker("Groww answered without the waiting order's id".into())),
            Err(e) if e.is_token_expired() => Err(e),
            Err(e) => match self.find_smart(o) {
                Ok(Some(id)) => Ok(id),
                _ => Err(e),
            },
        }
    }

    /// The waiting order with this one's reference, when Groww lists it.
    fn find_smart(&self, o: &SmartOrder) -> FeedResult<Option<String>> {
        Ok(self.list_smart(&o.segment, o.kind())?.iter().find(|v| text(v, "reference_id") == o.reference_id).map(|v| text(v, "smart_order_id").to_string()).filter(|t| !t.is_empty()))
    }

    /// The orders waiting at Groww (made in the last month).
    pub fn list_smart(&self, segment: &str, kind: &str) -> FeedResult<Vec<Value>> {
        let (from, to) = {
            let now = self.clock_now();
            ((now - chrono::Duration::days(29)).format("%Y-%m-%dT00:00:00").to_string(), (now + chrono::Duration::days(1)).format("%Y-%m-%dT00:00:00").to_string())
        };
        let params = http::params(&[("segment", json!(segment)), ("smart_order_type", json!(kind)), ("status", json!("ACTIVE")), ("page", json!(0)), ("page_size", json!(50)), ("start_date_time", json!(from)), ("end_date_time", json!(to))]);
        let v = self.api("GET", "/order-advance/list", Some(&params), None)?;
        Ok(match v {
            Value::Array(a) => a,
            mut v => match v["orders"].take() {
                Value::Array(a) => a,
                _ => vec![],
            },
        })
    }

    /// "ACTIVE", "TRIGGERED", "COMPLETED", "CANCELLED", "EXPIRED" or "FAILED".
    pub fn smart_status(&self, segment: &str, kind: &str, id: &str) -> FeedResult<String> {
        let v = self.api("GET", &format!("/order-advance/status/{segment}/{kind}/internal/{id}"), None, None)?;
        match text(&v, "status") {
            "" => Err(BrokerError::Broker("Groww answered without the waiting order's state".into())),
            s => Ok(s.to_uppercase()),
        }
    }

    /// Changes how many a waiting GTT is for.
    pub fn resize_gtt(&self, id: &str, o: &SmartOrder) -> FeedResult<()> {
        let side = if o.buy { "BUY" } else { "SELL" };
        let body = json!({"smart_order_type": "GTT", "segment": o.segment, "quantity": o.quantity, "trigger_price": px(o.trigger), "trigger_direction": if o.buy { "UP" } else { "DOWN" },
                          "order": {"order_type": "LIMIT", "price": px(o.limit), "transaction_type": side}});
        self.api("PUT", &format!("/order-advance/modify/{id}"), None, Some(&body)).map(|_| ())
    }

    pub fn cancel_smart(&self, segment: &str, kind: &str, id: &str) -> FeedResult<()> {
        self.api("POST", &format!("/order-advance/cancel/{segment}/{kind}/{id}"), None, Some(&json!({}))).map(|_| ())
    }
}
