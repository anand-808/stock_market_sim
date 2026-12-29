//! The Stocks side's simulator on the desk (`/data/simlab?book=stocks`, and POST /data/simlab with `"book": "stocks"`):
//! its actions, the levels and chances the order gateway shows for a stock order, and one book whichever index is picked.
//!
//! The main (Nifty) desk holds the book. Until Dec 23 2026 a stock trade went to the engine of the index that was picked,
//! so an engine may still hold some: the main desk asks each engine for them and takes them over ([`start_gathering`]).
//! The engine keeps its copy, out of the book, once the main desk has saved its own.

use std::collections::HashMap;
use std::sync::atomic::Ordering;
use std::sync::Arc;
use std::time::Duration;

use dcore::clock::localize;
use dcore::costs::CostModel;
use dcore::pyjson::{fnum, onum, truthy};
use decide::levels::HoldPlan;
use quant::pricing::{black_76_value, norm_cdf, norm_pdf};
use serde_json::{json, Value};
use server::hosted::HostedDesks;
use server::DeskError;
use sim::simlab::outright_kind;
use sim::stocklab::{order_risk, underlying_of, StockGtt, StockLeg};
use strat::strategies::Leg;

use crate::helpers::{float_of, opt_float, str_get, str_or};
use crate::simlab::{clean_advice, lab_err, outright_source};
use crate::state::DeskState;

/// The IV of an order that has none of its own (shares, a price with no IV), a year.
const USUAL_IV: f64 = 0.30;

fn flag(v: Option<&Value>, default: bool) -> bool {
    v.map(truthy).unwrap_or(default)
}

fn wrong(text: &str) -> DeskError {
    DeskError::bad(text)
}

/// `Some(None)`: the box was emptied, so the level goes; None: it was not sent.
fn level(body: &Value, key: &str) -> Result<Option<Option<f64>>, DeskError> {
    match body.get(key) {
        None => Ok(None),
        Some(Value::String(s)) if s.trim().is_empty() => Ok(Some(None)),
        v => Ok(Some(opt_float(v)?)),
    }
}

impl DeskState {
    /// The legs of an order at the price typed, else the price now, else the price sent.
    fn stock_legs_of(&self, body: &Value) -> Result<Vec<StockLeg>, DeskError> {
        let raw = body.get("legs").and_then(Value::as_array).filter(|a| !a.is_empty()).ok_or_else(|| wrong("The order is empty: add a leg first."))?;
        raw.iter()
            .map(|l| {
                let inst = l.get("instrument").filter(|v| v.is_object()).ok_or_else(|| wrong("Each leg needs its instrument."))?;
                let sent = opt_float(l.get("entry"))?.filter(|x| x.is_finite() && *x > 0.0);
                let now = if flag(l.get("entry_typed"), false) || flag(body.get("as_shown"), false) { None } else { self.outright_quote(inst).map(|q| q.0) };
                let source = if now.is_some() || (sent.is_some() && self.active_feed().is_some()) || outright_source(inst) == "sim" { outright_source(inst) } else { "manual" };
                Ok(StockLeg {
                    instrument: inst.clone(),
                    side: str_or(l, "side", "buy"),
                    qty: opt_float(l.get("qty"))?.unwrap_or(0.0),
                    price: now.or(sent).unwrap_or(0.0),
                    source: source.into(),
                })
            })
            .collect()
    }

    /// Reads the prices of the stocks an order is on, where they are not known yet.
    fn read_order_spots(&self, legs: &[StockLeg]) {
        let missing: Vec<String> = {
            let g = self.inner.lock();
            let mut v: Vec<String> = legs.iter().filter(|l| outright_kind(&l.instrument) == "option" && sim::stocklab::sim_spot(&l.instrument).is_none()).map(|l| underlying_of(&l.instrument)).collect();
            v.dedup();
            let now = dcore::clock::timestamp(&self.now());
            v.retain(|u| g.simlab.stocks.spots.get(u).is_none_or(|s| now - dcore::clock::timestamp(&s.ts) > 20.0));
            v
        };
        for (u, inst) in self.stock_equities(&missing) {
            if let Some((px, _)) = self.outright_quote(&inst) {
                self.inner.lock().simlab.set_stock_spot(&u, px);
            }
        }
    }

    /// The shares behind these option names, from the broker's list (read once a day).
    pub(crate) fn stock_equities(&self, names: &[String]) -> Vec<(String, Value)> {
        if names.is_empty() {
            return vec![];
        }
        let today = localize(self.now(), &self.cfg).date_naive();
        let mut kept = self.stock_equity_list.lock();
        if kept.as_ref().is_none_or(|(d, _)| *d != today) {
            let Some(Some(Ok(list))) = self.active_feed().map(|f| f.fno_stocks()) else { return vec![] };
            let mut m = HashMap::new();
            for s in list {
                let inst = Value::Object(s.equity.to_json());
                m.entry(s.key.to_uppercase()).or_insert_with(|| inst.clone());
                m.insert(s.symbol.to_uppercase(), inst);
            }
            if m.is_empty() {
                return vec![];
            }
            *kept = Some((today, m));
        }
        let m = &kept.as_ref().expect("set above").1;
        names.iter().filter_map(|n| Some((n.clone(), m.get(n)?.clone()))).collect()
    }

    /// The Stocks simulator's state and actions.
    pub(crate) fn stock_action(&self, action: &str, body: &Value) -> Result<Value, DeskError> {
        let id = str_get(body, "trade_id", "");
        let leg = body.get("leg_id").and_then(Value::as_str).filter(|s| !s.is_empty()).map(str::to_string);
        let leg = leg.as_deref();
        let now = self.now();
        let mut opened = Value::Null;
        match action {
            // a guest looks at it as it stands, and that is nothing to save
            "state" if dcore::guest::on() => {}
            "state" | "seed" => self.inner.lock().simlab.stocks_ready(),
            "refresh" => {
                self.refresh_outrights(usize::MAX);
            }
            "preview" => return self.preview_stock_order(body),
            "execute" => {
                let legs = self.stock_legs_of(body)?;
                self.read_order_spots(&legs);
                let advice = body.get("advice").filter(|v| v.is_object()).map(clean_advice).unwrap_or(Value::Null);
                opened = json!(self
                    .inner
                    .lock()
                    .simlab
                    .execute_stock(&str_or(body, "title", ""), &legs, opt_float(body.get("sl_gd"))?, opt_float(body.get("target_gd"))?, flag(body.get("trailing_sl"), false), advice)
                    .map_err(lab_err)?);
            }
            // a close is made at the price now: read it first (with no feed the last one stands)
            "exit_leg" | "exit_position" | "exit_all" => {
                if !self.inner.lock().simlab.stocks.whatif {
                    self.refresh_outrights(usize::MAX);
                }
                let mut g = self.inner.lock();
                let already = |r: Result<usize, sim::simlab::LabError>| r.map_err(lab_err);
                match action {
                    "exit_leg" => already(g.simlab.exit_stock(&id, Some(leg.ok_or_else(|| wrong("leg_id is required"))?)))?,
                    "exit_position" => already(g.simlab.exit_stock(&id, None))?,
                    _ => g.simlab.exit_all_stocks(),
                };
            }
            "place_gtt" => {
                let inst = body.get("instrument").filter(|v| v.is_object()).ok_or_else(|| wrong("Pick the stock or the option first."))?;
                self.inner
                    .lock()
                    .simlab
                    .place_stock_gtt(StockGtt {
                        gtt_id: String::new(),
                        title: str_or(body, "title", "GTT order"),
                        trigger_type: str_or(body, "trigger_type", "spot_above"),
                        trigger_value: float_of(body.get("trigger_value").unwrap_or(&Value::Null))?,
                        instrument: inst.clone(),
                        side: if ["sell", "inverse"].contains(&str_or(body, "side", "buy").to_lowercase().as_str()) { "sell" } else { "buy" }.into(),
                        qty: opt_float(body.get("qty"))?.unwrap_or(0.0),
                        sl_rs: opt_float(body.get("sl_gd"))?.map(f64::abs).filter(|x| *x > 0.0),
                        target_rs: opt_float(body.get("target_gd"))?.map(f64::abs).filter(|x| *x > 0.0),
                        trailing_sl: flag(body.get("trailing_sl"), false),
                        status: String::new(),
                        created_at: None,
                        triggered_at: None,
                        triggered_spot: None,
                        trade_id: None,
                        note: None,
                        advice: body.get("advice").filter(|v| v.is_object()).map(clean_advice).unwrap_or(Value::Null),
                    })
                    .map_err(lab_err)?;
            }
            "place_exit_gtt" => {
                let mut triggers = vec![];
                for t in body.get("triggers").and_then(Value::as_array).into_iter().flatten() {
                    triggers.push((str_get(t, "trigger_type", ""), opt_float(t.get("trigger_value"))?.ok_or_else(|| wrong("Each trigger needs a price."))?));
                }
                self.inner.lock().simlab.place_stock_exit_gtt(&id, leg, &triggers).map_err(lab_err)?;
            }
            // the main desk takes over what an index's engine still holds
            "handover" => {
                let done: Vec<String> = body.get("done").and_then(Value::as_array).into_iter().flatten().filter_map(Value::as_str).map(str::to_string).collect();
                let mut g = self.inner.lock();
                let n = g.simlab.stock_handed_over(&done);
                let trades = g.simlab.stock_handover();
                drop(g);
                if n > 0 {
                    self.mark_dirty();
                }
                return Ok(json!({"book": "stocks", "trades": trades, "moved": n}));
            }
            _ => {
                let mut g = self.inner.lock();
                let lab = &mut g.simlab;
                match action {
                    "set_live_mode" => lab.set_stock_whatif(!flag(body.get("live_mode"), true)),
                    "set_market" => lab.set_stock_market(opt_float(body.get("move_pct"))?, opt_float(body.get("iv_points"))?, opt_float(body.get("days_forward"))?).map_err(lab_err)?,
                    "reset_market" => lab.reset_stock_market(),
                    "set_auto_exit" => {
                        lab.stocks_ready();
                        let on = flag(body.get("auto_exit"), true);
                        lab.stocks.auto_exit = on;
                        if on {
                            for b in lab.stocks.baskets.values_mut() {
                                b.armed = true;
                            }
                        }
                        lab.check_stocks();
                    }
                    "set_levels" => lab
                        .set_stock_levels(&id, level(body, "sl_gd")?, level(body, "target_gd")?, body.get("trailing_sl").filter(|v| !v.is_null()).map(truthy))
                        .map_err(lab_err)?,
                    "set_price" => lab.set_stock_price(&id, leg.unwrap_or(&id), opt_float(body.get("price"))?.ok_or_else(|| wrong("Type a price first."))?).map_err(lab_err)?,
                    "reopen_leg" => {
                        lab.reopen_stock(&id, Some(leg.ok_or_else(|| wrong("leg_id is required"))?)).map_err(lab_err)?;
                    }
                    "reopen_position" => {
                        lab.reopen_stock(&id, None).map_err(lab_err)?;
                    }
                    "undo_exit" => {
                        lab.undo_stock_exit();
                    }
                    "undo_all_exits" => {
                        lab.undo_all_stock_exits();
                    }
                    "cancel_gtt" => lab.switch_stock_gtt(&str_get(body, "gtt_id", ""), false).map_err(lab_err)?,
                    "rearm_gtt" => lab.switch_stock_gtt(&str_get(body, "gtt_id", ""), true).map_err(lab_err)?,
                    "cancel_exit_gtt" => lab.cancel_stock_exit_gtt(&str_get(body, "gtt_id", "")).map_err(lab_err)?,
                    "journal_note" => {
                        let note: String = str_get(body, "note", "").chars().take(500).collect();
                        lab.set_stock_note(&id, note.trim()).map_err(lab_err)?
                    }
                    "remove_position" => {
                        let title = lab.remove_stock(&id).map_err(lab_err)?;
                        g.note(&now, "simlab", &format!("Stock trade {id} ({title}) removed."), vec![crate::state::on_stocks()]);
                    }
                    "clear" => {
                        lab.clear_stocks();
                    }
                    "clear_archive" => {
                        let n = lab.clear_stock_archive();
                        g.note(&now, "simlab", &format!("The stock simulator's archive was cleared ({n} baskets)."), vec![crate::state::on_stocks()]);
                    }
                    other => return Err(wrong(&format!("unknown stock simulator action {other:?}"))),
                }
            }
        }
        if !dcore::guest::on() {
            self.mark_dirty();
        }
        let mut v = self.inner.lock().simlab.stock_state();
        v["market_open"] = json!(self.market_open_at(&now));
        v["prices_open"] = json!(self.prices_open_at(&now));
        if !opened.is_null() {
            v["trade_id"] = opened;
        }
        Ok(v)
    }

    /// The order gateway's figures for a stock order: what it can make and lose, its margin, a stop and a target from
    /// the stock's normal move over the hold, and the chances its own prices give it. The chances are not a forecast:
    /// they say what the option's IV says, and no model is asked which way the stock goes.
    fn preview_stock_order(&self, body: &Value) -> Result<Value, DeskError> {
        let mut b = body.clone();
        b["as_shown"] = json!(true);
        let legs = self.stock_legs_of(&b)?;
        if legs.iter().any(|l| !(l.price > 0.0 && l.qty > 0.0)) {
            return Err(wrong("There is no price yet."));
        }
        self.read_order_spots(&legs);
        let now = self.now();
        let seen = self.inner.lock().simlab.preview_stock(&legs);
        let signs: Vec<f64> = legs.iter().map(|l| if ["sell", "inverse", "short"].contains(&l.side.to_lowercase().as_str()) { -1.0 } else { 1.0 }).collect();
        let risk = order_risk(&seen.iter().zip(&signs).map(|((p, _, spot), s)| (&p.instrument, p.kind.as_str(), *s, p.qty, p.entry, *spot)).collect::<Vec<_>>());
        let net: f64 = legs.iter().zip(&signs).map(|(l, s)| -s * l.qty * l.price).sum();
        let mut out = json!({"book": "stocks", "max_profit": onum(risk.max_profit), "max_loss": onum(risk.max_loss), "margin_required": fnum(risk.margin), "net_premium": fnum(net.round()),
                             "sl_gd": null, "target_gd": null});
        let Some(spot) = seen.iter().find_map(|x| x.2).filter(|x| *x > 0.0) else {
            out["why"] = json!(format!("The broker gave no price for {} itself, so there are no suggested levels.", underlying_of(&legs[0].instrument)));
            return Ok(out);
        };
        let holding = str_or(body, "holding", "intraday");
        let far = localize(now, &self.cfg).date_naive() + chrono::Duration::days(30);
        let day = |v: &Value| v.get("expiry").and_then(Value::as_str).and_then(|e| dcore::clock::parse_date(e.get(..10)?));
        let first = legs.iter().filter_map(|l| day(&l.instrument)).min().unwrap_or(far);
        let plan = HoldPlan::new(&now, &holding, first, &self.cfg).map_err(DeskError::bad)?;
        let rate = self.cfg.carry_rate;
        struct Known {
            q: f64,
            entry: f64,
            option: Option<(f64, dcore::model::Kind, f64, f64)>,
        }
        let known: Vec<Known> = seen
            .iter()
            .zip(&signs)
            .map(|((p, iv, _), s)| {
                let kind = match p.instrument.get("option_type").and_then(Value::as_str) {
                    Some(t) if t.eq_ignore_ascii_case("CE") => Some(dcore::model::Kind::Upper),
                    Some(t) if t.eq_ignore_ascii_case("PE") => Some(dcore::model::Kind::Lower),
                    _ => None,
                };
                let strike = p.instrument.get("strike").and_then(|v| v.as_f64().or_else(|| v.as_str()?.parse().ok()));
                let tau = day(&p.instrument).map(|e| dcore::clock::tau_years(&now, e, &self.cfg));
                let option = kind.zip(strike).zip(tau).map(|((k, x), t)| (x, k, t.max(1e-6), iv.filter(|v| *v > 0.0).unwrap_or(USUAL_IV)));
                Known { q: s * p.qty, entry: p.entry, option }
            })
            .collect();
        let ivs: Vec<f64> = known.iter().filter_map(|k| k.option.map(|o| o.3)).collect();
        let iv = if ivs.is_empty() { USUAL_IV } else { ivs.iter().sum::<f64>() / ivs.len() as f64 };
        // the order's result with the stock at `s` after `years`; each leg starts from its own price, not the model's
        let result = |s: f64, years: f64| -> f64 {
            known
                .iter()
                .map(|k| match k.option {
                    None => k.q * (s - spot),
                    Some((x, kind, tau, v)) => {
                        let at = |s: f64, t: f64| black_76_value(s * (rate * t).exp(), x, t, v, rate, kind);
                        k.q * ((k.entry + at(s, (tau - years).max(1e-6)) - at(spot, tau)).max(0.0) - k.entry)
                    }
                })
                .sum()
        };
        let (sd, years) = (iv * (plan.variance_days() / 252.0).sqrt(), plan.years());
        let swing = spot * sd;
        let ends = [result(spot + swing, 0.0), result(spot - swing, 0.0), result(spot + swing, years), result(spot - swing, years), result(spot, years)];
        let mut sl = 0.5 * ends.iter().fold(1.0f64, |a, x| a.max(-x));
        let mut target = ends.iter().fold(1.0f64, |a, x| a.max(*x));
        if let Some(m) = risk.max_loss.filter(|m| *m < 0.0) {
            sl = sl.min(-m);
        }
        if let Some(m) = risk.max_profit.filter(|m| *m > 0.0) {
            target = target.min(0.9 * m);
        }
        let (sl, target) = (sl.round().max(1.0), target.round().max(1.0));
        let one_way = (ends[0] > 0.0) != (ends[1] > 0.0);
        // where the stock is when the order is worth a level
        let at = |level: f64, way: f64| -> Option<f64> {
            let reached = |p: f64| if level < 0.0 { result(spot + way * p, 0.0) <= level } else { result(spot + way * p, 0.0) >= level };
            let (mut lo, mut hi) = (0.0, (4.0 * swing).min(0.9 * spot));
            if !reached(hi) {
                return None;
            }
            for _ in 0..40 {
                let mid = 0.5 * (lo + hi);
                if reached(mid) { hi = mid } else { lo = mid }
            }
            Some(spot + way * hi)
        };
        let gain = if ends[0] > ends[1] { 1.0 } else { -1.0 };
        let costs = CostModel::from_settings(&self.cfg).round_trip(&seen.iter().zip(&signs).map(|((p, _, _), s)| Leg::new(dcore::model::Kind::Upper, 1.0, far, *s as i64, p.qty as i64, p.entry, 0.0)).collect::<Vec<_>>(), 1);
        out["sl_gd"] = fnum(-sl);
        out["target_gd"] = fnum(target);
        out["levels"] = json!({"holding": holding, "sl_gd": fnum(-sl), "target_gd": fnum(target), "swing_points": fnum((swing * 10.0).round() / 10.0),
            "nifty_sl": onum(if one_way { at(-sl, -gain) } else { None }), "nifty_target": onum(if one_way { at(target, gain) } else { None }), "costs": fnum(costs.round()),
            "next_session": plan.next_session, "to_expiry": plan.to_expiry, "iv": fnum(iv), "usual_iv": ivs.is_empty(), "spot": fnum(spot)});
        // the chances at the end of the hold on the stop and target shown, over the stock's moves its IV implies
        let shown = |key: &str, d: f64| opt_float(body.get(key)).ok().flatten().filter(|x| x.is_finite() && *x != 0.0).map(f64::abs).unwrap_or(d);
        let (stop, want) = (shown("sl_gd", sl), shown("target_gd", target));
        let (mut win, mut mean, mut mass, mut tail, mut worst) = (0.0, 0.0, 0.0, 0.0, None);
        // the options lose the time the move is given, so an order at a fair price comes to its charges on average
        let spent = known.iter().filter_map(|k| k.option.map(|o| o.2)).fold(plan.variance_days() / 252.0, f64::min);
        let sd = iv * spent.sqrt();
        const N: i32 = 400;
        let mut rows: Vec<(f64, f64)> = (-N..=N)
            .map(|i| {
                let z = 4.0 * i as f64 / N as f64;
                (result(spot * (sd * z - 0.5 * sd * sd).exp(), spent), norm_pdf(z))
            })
            .collect();
        for (v, w) in &rows {
            mass += w;
            mean += w * v;
            if *v > costs {
                win += w;
            }
        }
        rows.sort_by(|a, b| a.0.total_cmp(&b.0));
        for (v, w) in &rows {
            tail += w;
            if worst.is_none() && tail >= 0.01 * mass {
                worst = Some(*v);
            }
        }
        // the stock touches the stop's price on the way: twice the chance of ending beyond it
        let touch = |level: f64| -> f64 {
            [1.0, -1.0].iter().filter_map(|w| at(level, *w)).map(|s| 2.0 * norm_cdf(-((s / spot).ln() / sd.max(1e-9)).abs())).sum::<f64>().min(1.0)
        };
        out["odds"] = json!({"prob_profit": fnum(win / mass), "prob_sl": fnum(touch(-stop)), "prob_target": fnum(touch(want)), "expected_value": fnum((mean / mass - costs).round()), "worst_case": onum(worst.map(|x: f64| x.round()))});
        Ok(out)
    }

    /// Takes over the stock trades another index's engine still holds. Returns how many came.
    pub fn gather_stock_trades(&self, hosted: &HostedDesks) -> usize {
        let mut came = 0;
        for h in &hosted.entries {
            let ask = |done: &[String]| -> Option<Value> {
                let body = serde_json::to_vec(&json!({"action": "handover", "book": "stocks", "done": done})).ok()?;
                let head = [("Content-Type".to_string(), "application/json".to_string())];
                let up = server::hosted::fetch(&h.host, h.port, "POST", "/data/simlab?book=stocks", &head, &body, &hosted.internal_key).ok().filter(|u| u.status == 200)?;
                serde_json::from_slice::<Value>(&up.body).ok().filter(|v| v["book"] == "stocks")
            };
            let Some(v) = ask(&[]) else { continue };
            let Some(trades) = v["trades"].as_array().filter(|t| !t.is_empty()) else { continue };
            let (before, ids) = {
                let mut g = self.inner.lock();
                let before = g.simlab.outrights.len();
                let ids = g.simlab.take_over_stocks(&h.key, trades);
                (g.simlab.outrights.len() - before, ids)
            };
            came += before;
            // the engine lets go only of what is saved here
            let path = self.session_path.lock().clone();
            if !path.is_some_and(|p| server::Desk::save_session(self, &p)) {
                log::error!("the stock trades of the {} desk are here but not saved yet; they stay there too", h.label);
                continue;
            }
            ask(&ids);
            if before > 0 {
                let text = format!("{before} stock trade{} opened while {} was picked moved into the Stocks simulator, unchanged.", if before == 1 { "" } else { "s" }, h.label);
                let now = self.now();
                self.inner.lock().note(&now, "simlab", &text, vec![crate::state::on_stocks()]);
            }
        }
        came
    }
}

/// Looks for stock trades in the other indices' engines, a few seconds after the start and then once a minute (an engine
/// can take minutes to come up).
pub fn start_gathering(desk: &Arc<DeskState>, hosted: Arc<HostedDesks>) {
    let me = Arc::downgrade(desk);
    let run = move || {
        let mut wait = 15;
        loop {
            for _ in 0..wait {
                std::thread::sleep(Duration::from_secs(1));
                if me.upgrade().is_none_or(|d| d.closed.load(Ordering::SeqCst)) {
                    return;
                }
            }
            wait = 60;
            if let Some(d) = me.upgrade() {
                d.gather_stock_trades(&hosted);
            }
        }
    };
    if let Err(e) = std::thread::Builder::new().name("stock-gather".into()).spawn(run) {
        log::error!("stock trades of the other indices: {e}");
    }
}
