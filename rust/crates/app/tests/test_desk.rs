//! Port of the desk (`make_server` / `post_view`) tests of tests/test_desk.py, on the real `DeskState` through the
//! HTTP handler (and one real server for the page and its files). The `desk_view` / `jsonable` / IndstocksFeed
//! tests of that file are ported with their crates (rank, feeds).

mod common;

use std::io::{Read, Write};
use std::net::TcpStream;
use std::sync::Arc;

use common::*;
use serde_json::{json, Value};
use strat::strategies::{template_to_dict, FULL_LIBRARY, LIBRARY};

fn http_get(port: u16, path: &str) -> (u16, String, Vec<u8>) {
    let mut s = TcpStream::connect(("127.0.0.1", port)).unwrap();
    write!(s, "GET {path} HTTP/1.1\r\nHost: x\r\nConnection: close\r\n\r\n").unwrap();
    let mut raw = vec![];
    s.read_to_end(&mut raw).unwrap();
    let split = raw.windows(4).position(|w| w == b"\r\n\r\n").unwrap();
    let head = String::from_utf8_lossy(&raw[..split]).to_string();
    let status: u16 = head.split(' ').nth(1).unwrap().parse().unwrap();
    let ctype = head
        .lines()
        .find(|l| l.to_lowercase().starts_with("content-type:"))
        .map(|l| l[13..].trim().to_string())
        .unwrap_or_default();
    (status, ctype, raw[split + 4..].to_vec())
}

#[test]
fn server_serves_page_and_assets() {
    let dir = TmpDir::new("page");
    let d = desk(&dir, 5);
    let server = Arc::new(server::make_server(d, "127.0.0.1", 0, None, server::ServerOptions::default()).expect("bind"));
    let port = server.server_address().port();
    let s2 = server.clone();
    let t = std::thread::spawn(move || s2.serve_forever());
    let (status, ctype, body) = http_get(port, "/");
    assert!(status == 200 && ctype.starts_with("text/html"), "{status} {ctype}");
    assert!(String::from_utf8_lossy(&body).contains("Option selling desk"));
    assert_eq!(http_get(port, "/app.js").0, 200);
    assert_eq!(http_get(port, "/style.css").0, 200);
    assert_eq!(http_get(port, "/nope").0, 404);
    let (status, _, body) = http_get(port, "/data/synthetic");
    assert_eq!(status, 200);
    let v: Value = serde_json::from_slice(&body).unwrap();
    assert_eq!(v["mode"], "synthetic");
    server.shutdown();
    server.server_close();
    t.join().unwrap();
}

#[test]
fn server_synthetic_steps() {
    let dir = TmpDir::new("synth");
    let d = desk(&dir, 5);
    let first = get(&d, "/data/synthetic");
    assert!(first["mode"] == "synthetic" && first["has_prev"] == true); // a fresh market starts with two frames
    let counts: f64 = first["buildup_counts"].as_object().unwrap().values().map(f).sum();
    assert!(counts > 0.0);
    let second = get(&d, "/data/synthetic?advance=1");
    assert!(second["has_prev"] == true && s(&second["ts"]) > s(&first["ts"]));
    let reseeded = get(&d, "/data/synthetic?seed=9");
    assert!(eqn(&reseeded["seed"], 9.0) && reseeded["has_prev"] == true);
}

#[test]
fn view_applies_market_settings_and_strategy_inputs() {
    let dir = TmpDir::new("inputs");
    let d = desk(&dir, 5);
    let mut template = template_to_dict(&LIBRARY["iron_condor"]);
    template["specs"][1]["rule"]["value"] = json!(6); // wider upper wing
    template["exit"]["sl_multiple"] = json!(0.8);
    template["units"] = json!(2);
    let view = post_view(
        &d,
        json!({
            "source": {"mode": "synthetic", "action": "reset", "seed": 4,
                       "market": {"spot": 51000, "vix": 18, "strike_step": 100, "strikes_each_side": 15}},
            "settings": {"unit_multiple": 30, "carry_rate": 0.06, "exposure_pct": 0.03},
            "templates": {"iron_condor": template},
        }),
    );
    assert!((f(&view["spot"]) - 51000.0).abs() < 500.0 && eqn(&view["strike_step"], 100.0));
    assert!(eqn(&view["market"]["vix"], 18.0) && eqn(&view["seed"], 4.0));
    assert!(eqn(&view["settings"]["unit_multiple"], 30.0), "{}", view["settings"]["unit_multiple"]);
    let strat = |v: &Value, key: &str| v["strategies"].as_array().unwrap().iter().find(|x| x["key"] == key).cloned().unwrap();
    let st = strat(&view, "iron_condor");
    assert!(st["edited"] == true && eqn(&st["units"], 2.0));
    assert_eq!(f(&st["legs"][1]["strike"]) - f(&st["legs"][0]["strike"]), 600.0);
    assert!(st["legs"].as_array().unwrap().iter().all(|c| eqn(&c["units"], 2.0)));
    let want = dcore::num::py_max(-0.8 * f(&st["net_premium"]), f(&st["max_loss"]));
    assert!(approx(f(&st["exit"]["sl_gd"]), want));
    assert_eq!(strat(&view, "short_straddle")["edited"], false);
    let stepped = post_view(&d, json!({"source": {"mode": "synthetic", "action": "step"}, "settings": {"unit_multiple": 30}}));
    // The Spot input follows the market as it moves; the other market inputs stay as they were set.
    assert!(s(&stepped["ts"]) > s(&view["ts"]) && stepped["market"]["spot"] == stepped["spot"]);
    assert!(eqn(&stepped["market"]["strike_step"], 100.0), "{}", stepped["market"]["strike_step"]);
}

#[test]
fn view_custom_strategy() {
    let dir = TmpDir::new("custom");
    let d = desk(&dir, 5);
    let base = post_view(&d, json!({}));
    let c = f(&base["central_strike"]);
    let step = f(&base["strike_step"]);
    let custom = json!({"legs": [
        {"kind": "L", "side": "inverse", "strike": c - 2.0 * step, "units": 1, "entry": ""},
        {"kind": "L", "side": "direct", "strike": c - 6.0 * step, "units": 1, "entry": 5.5},
    ], "exit": {"sl_multiple": 1.0, "target_fraction": 0.6, "time_exit_minutes": 45}});
    let view = post_view(&d, json!({"custom": custom}));
    let st = view["strategies"].as_array().unwrap().last().unwrap().clone();
    assert!(st["key"] == "custom" && st.get("error").is_none(), "{st}");
    assert_eq!(st["defined_risk"], true);
    assert_eq!(st["legs"][1]["entry"], 5.5);
    assert!(approx(f(&st["max_loss"]), f(&st["net_premium"]) - 4.0 * step * f(&view["unit_multiple"])));
    assert!(s(&st["exit"]["time_exit"]).ends_with("14:45:00+05:30"));
    let broken = post_view(&d, json!({"custom": {"legs": []}}));
    assert_eq!(broken["strategies"].as_array().unwrap().last().unwrap()["error"], "add at least one leg");
}

#[test]
fn view_rejects_bad_inputs() {
    let dir = TmpDir::new("bad");
    let d = desk(&dir, 5);
    for (body, message) in [
        (json!({"settings": {"unit_multiple": 0}}), "unit_multiple"),
        (json!({"settings": {"spare": 1}}), "unknown setting"),
        (json!({"source": {"mode": "synthetic", "action": "reset", "market": {"vix": 900}}}), "vix"),
        (json!({"source": {"mode": "synthetic", "action": "reset", "market": {"expiry_days": 9, "second_expiry_days": 3}}}), "second expiry"),
        (json!({"templates": {"nonexistent": {}}}), "unknown strategy"),
        (json!({"source": {"mode": "sideways"}}), "source mode"),
    ] {
        let (status, err) = view_error(&d, body.clone());
        assert_eq!(status, 400, "{body}");
        assert!(err.contains(message), "{body}: {err}");
    }
}

#[test]
fn server_stored_history() {
    let dir = TmpDir::new("stored");
    let d = desk(&dir, 5);
    assert_eq!(get(&d, "/data/stored")["empty"], true);
    let filled = post(&d, "/data/fill-demo?days=1", &json!(null));
    assert_eq!(filled["written_days"].as_array().unwrap().len(), 1);
    let caps = get(&d, "/data/captures");
    assert_eq!(caps["captures"].as_array().unwrap().len(), 127);
    assert_eq!(caps["days"], filled["written_days"]);
    let pick = s(&caps["captures"][40]["ts"]).to_string();
    let quoted = pick.replace('+', "%2B").replace(':', "%3A");
    let view = get(&d, &format!("/data/stored?at={quoted}"));
    assert!(view["mode"] == "stored" && view["ts"] == pick.as_str() && view["has_prev"] == true);
    assert_eq!(get(&d, "/data/coverage")["reports"][0]["ok"], true);
    let again = post(&d, "/data/fill-demo?days=1", &json!(null));
    assert_eq!(again["written_days"], json!([]));
}

#[test]
fn server_reports_bad_input() {
    let dir = TmpDir::new("badat");
    let d = desk(&dir, 5);
    assert_eq!(refused(&d, "GET", "/data/stored?at=not-a-time", None).0, 400);
}

#[test]
fn view_sides_after_days_and_implied_move() {
    let dir = TmpDir::new("sides");
    let d = desk(&dir, 5);
    let view = post_view(&d, json!({"after_days": 2}));
    let fam = |k: &str| view["strategies"].as_array().unwrap().iter().find(|x| x["key"] == k).unwrap()["family"].clone();
    assert!(fam("long_call") == "buying" && fam("short_straddle") == "selling");
    let st = view["strategies"].as_array().unwrap().iter().find(|x| x["key"] == "long_straddle").unwrap();
    assert!(eqn(&st["curve"]["after_days"], 2.0), "{}", st["curve"]["after_days"]);
    assert_eq!(st["curve"]["after"].as_array().unwrap().len(), st["curve"]["prices"].as_array().unwrap().len());
    let (a, b) = (f(&view["implied_move"]["points"]), f(&view["implied_move_day"]["points"]));
    assert!(a > b && b > 0.0);
}

#[test]
fn view_paper_simulator() {
    let dir = TmpDir::new("paper");
    let d = desk(&dir, 5);
    // defined risk: an open-risk straddle can be refused by the step 11 hard rules (tail loss per trade)
    let view = post_view(&d, json!({"simulator": {"action": "place", "key": "iron_condor"}}));
    let sim = &view["simulator"];
    assert!(sim["available"] == true && s(&sim["message"]).contains("Placed"), "{}", sim["message"]);
    let trade = &sim["positions"][0];
    assert!(trade["status"] == "open" && trade["family"] == "selling");
    let view = post_view(&d, json!({"simulator": {"action": "place", "key": "long_call", "holding": "intraday"}}));
    assert!(view["simulator"]["positions"].as_array().unwrap().iter().any(|p| p["family"] == "buying"));
    let mut view = view;
    for _ in 0..3 {
        view = post_view(&d, step());
    }
    for p in view["simulator"]["positions"].as_array().unwrap() {
        if !p["mark"].is_null() && p["status"] == "open" {
            assert!(f(&p["mark"]["days_held"]) > 0.0);
        }
    }
    let view = post_view(&d, json!({"simulator": {"action": "exit_all"}}));
    assert!(view["simulator"]["positions"].as_array().unwrap().iter().all(|p| p["status"] != "open"));
    assert_eq!(view["simulator"]["journal"][0]["action"], "exit");
    let view = post_view(&d, json!({"risk_limits": {"capital": 50_000}, "simulator": {"action": "place", "key": "long_straddle", "holding": "btst"}}));
    let msg = s(&view["simulator"]["message"]);
    assert!(msg.starts_with("Refused by risk limits") || msg.starts_with("Refused by hard rules"), "{msg}");
    let stored = post_view(&d, json!({"source": {"mode": "stored"}}));
    assert!(stored.get("simulator").map(|x| x["available"] == false).unwrap_or(false) || stored.get("empty").is_some_and(|e| e == true));
}

#[test]
fn view_volatility_and_edges() {
    let dir = TmpDir::new("vol");
    let d = desk(&dir, 5);
    let view = post_view(&d, json!({"edge_window_days": 2}));
    let v = &view["volatility"];
    assert!(v["model"] == "gjr_garch" && eqn(&v["bars"], 300.0));
    assert!(eqn(&v["window_days"], 2.0) && f(&v["window_sigma"]) > 0.0 && f(&v["window_sigma"]) < 1.0);
    assert!(["rich", "fair", "cheap"].contains(&s(&v["gap"]["verdict"])));
    let edges = v["edges"].as_array().unwrap();
    assert_eq!(edges.len(), 6);
    assert!(edges.iter().all(|e| ["rich", "fair", "cheap"].contains(&s(&e["verdict"]))));
    view_error(&d, json!({"edge_window_days": 0}));
}

#[test]
fn view_carry_decision_and_place() {
    let dir = TmpDir::new("carry");
    let d = desk(&dir, 5);
    let view = post_view(&d, json!({"carry_sessions": 3}));
    let c = &view["carry"];
    assert!(!c.is_null() && eqn(&c["sessions"], 3.0) && c["holding"] == "swing");
    assert!(!c["reasons"].as_array().unwrap().is_empty());
    let placed = post_view(&d, json!({"simulator": {"action": "place_carry", "sessions": 1}}));
    let msg = s(&placed["simulator"]["message"]);
    assert!(["Carry decision says skip", "Placed", "Refused by risk limits"].iter().any(|p| msg.starts_with(p)), "{msg}");
    view_error(&d, json!({"carry_sessions": 9}));
}

#[test]
fn view_regime_and_evaluation() {
    let dir = TmpDir::new("regime");
    let d = desk(&dir, 5);
    let view = post_view(&d, json!({"evaluate": {"key": "iron_condor"}}));
    assert!(["calm", "trending", "stressed"].contains(&s(&view["regime"]["regime"])));
    let p = f(&view["regime"]["probability"]);
    assert!(p > 0.0 && p <= 1.0);
    let e = &view["evaluation"];
    assert!(e["key"] == "iron_condor" && e["take"].is_boolean());
    for k in ["prob_profit", "prob_sl", "expected_value", "tail_loss", "margin_used"] {
        assert!(e["numbers"].get(k).is_some(), "{k}");
    }
    assert_eq!(e["checks"].as_array().unwrap().len(), 5);
    let proc = post_view(&d, json!({"evaluate": {"key": "long_call", "holding": "btst"}}))["evaluation"].clone();
    assert!(proc["side"] == "buying" && proc["holding"] == "btst");
    let placed = post_view(&d, json!({"simulator": {"action": "place", "key": "short_straddle"}}));
    let msg = s(&placed["simulator"]["message"]);
    assert!(msg.starts_with("Placed") || msg.starts_with("Refused by hard rules"), "{msg}");
}

#[test]
fn view_strategy_picker_both_sides() {
    let dir = TmpDir::new("picker");
    let d = desk(&dir, 5);
    let view = post_view(&d, json!({}));
    let picks = &view["picks"];
    assert_eq!(picks["rank"], false);
    for side in ["selling", "buying"] {
        let p = &picks[side];
        assert!(p["side"] == side && ["calm", "trending", "stressed"].contains(&s(&p["situation"]["regime"])));
        assert!(["rich", "fair", "cheap"].contains(&s(&p["situation"]["iv_verdict"])));
        let cands = p["candidates"].as_array().unwrap();
        assert!(!cands.is_empty());
        for c in cands {
            let k = s(&c["key"]);
            assert!(k == "no_trade" || FULL_LIBRARY[k].family == side);
            assert!(c["evaluation"].is_null());
        }
    }
    let ranked = post_view(&d, json!({"picker": {"rank": true}}))["picks"].clone();
    assert_eq!(ranked["rank"], true);
    let all: Vec<&Value> = ranked["selling"]["candidates"].as_array().unwrap().iter().chain(ranked["buying"]["candidates"].as_array().unwrap()).collect();
    assert!(all.iter().any(|c| dcore::pyjson::truthy(&c["evaluation"])));
    view_error(&d, json!({"picker": "yes"}));
}

#[test]
fn view_suggests_the_best_three_when_asked() {
    let dir = TmpDir::new("suggest");
    let d = desk(&dir, 5);
    assert!(post_view(&d, json!({}))["picks"].get("suggest").is_none());
    let sg = post_view(&d, json!({"picker": {"suggest": true}}))["picks"]["suggest"].clone();
    assert_eq!(sg["top"].as_array().unwrap().len(), 3);
    assert_eq!(sg["considered"], FULL_LIBRARY.len());
    for x in sg["top"].as_array().unwrap() {
        assert!(FULL_LIBRARY.contains_key(s(&x["key"])) && ["selling", "buying"].contains(&s(&x["family"])));
        assert!(!x["reasons"].as_array().unwrap().is_empty());
    }
    assert!(["calm", "trending", "stressed"].contains(&s(&sg["situation"]["regime"])));
    assert!(sg["time"].get("minutes_left").is_some());
}

#[test]
fn view_paper_exit_manager() {
    let dir = TmpDir::new("exitmgr");
    let d = desk(&dir, 5);
    let view = post_view(&d, json!({"exit_manager": {"on": true, "wall_break": "tighten", "event_action": "hedge"}}));
    let rm = &view["simulator"]["exit_manager"];
    assert!(rm["wall_break"] == "tighten" && rm["event_action"] == "hedge");
    let placed = post_view(&d, json!({"simulator": {"action": "place", "key": "iron_condor"}}));
    assert!(!placed["simulator"]["exit_manager"].is_null());
    let mut view = placed;
    for _ in 0..4 {
        view = post_view(&d, step());
    }
    let journal = view["simulator"]["journal"].as_array().unwrap();
    for p in view["simulator"]["positions"].as_array().unwrap() {
        let placed_sl: Vec<f64> = journal
            .iter()
            .filter(|j| j["trade_id"] == p["trade_id"] && j["action"] == "place")
            .map(|j| j["detail"].get("sl").map(f).unwrap_or(f(&p["sl_gd"])))
            .collect();
        let lowest = placed_sl.iter().cloned().fold(f64::INFINITY, f64::min);
        assert!(f(&p["sl_gd"]) >= lowest); // never widened
    }
    assert!(post_view(&d, json!({"exit_manager": {"on": false}}))["simulator"]["exit_manager"].is_null());
    view_error(&d, json!({"exit_manager": {"on": true, "wall_break": "sometimes"}}));
}

#[test]
fn view_news_alert_pauses_paper_and_feeds_the_evaluator() {
    let dir = TmpDir::new("news");
    let d = desk(&dir, 5);
    let view = post_view(&d, json!({"simulator": {"action": "place", "key": "iron_condor"}}));
    let trade = view["simulator"]["positions"][0].clone();
    let news = &view["news"];
    assert!(news["items"] == json!([]) && news["paused_until"].is_null() && news["calendar"].get("next_major").is_some());
    let view = post_view(&d, json!({"news": {"headline": "Shares plunge as oil shock hits, panic selloff"}, "evaluate": {"key": "iron_condor"}}));
    let news = &view["news"];
    assert!(news["items"][0]["major"] == true && news["items"][0]["topic"] == "global" && dcore::pyjson::truthy(&news["paused_until"]));
    assert!(s(&view["simulator"]["message"]).starts_with("Major headline"));
    let tightened = view["simulator"]["positions"].as_array().unwrap().iter().find(|p| p["trade_id"] == trade["trade_id"]).unwrap();
    assert!(f(&tightened["sl_gd"]) > f(&trade["sl_gd"]));
    let news_check = view["evaluation"]["checks"].as_array().unwrap().iter().find(|c| c["name"] == "News").unwrap();
    assert_eq!(news_check["status"], "fail");
    assert_eq!(view["evaluation"]["take"], false);
    assert_eq!(view["picks"]["selling"]["candidates"][0]["key"], "no_trade");
    let refused_place = post_view(&d, json!({"simulator": {"action": "place", "key": "iron_condor"}}));
    assert!(s(&refused_place["simulator"]["message"]).starts_with("Paused by news"));
    let quiet = post_view(&d, json!({"news": {"headline": "Traders await data", "importance": "auto"}}));
    let majors: Vec<Value> = quiet["news"]["items"].as_array().unwrap().iter().filter(|i| i["headline"] == "Traders await data").map(|i| i["major"].clone()).collect();
    assert_eq!(majors, vec![json!(false)]);
    for bad in [json!({"headline": ""}), json!({"headline": "x", "importance": 7}), json!("text")] {
        view_error(&d, json!({"news": bad}));
    }
}

#[test]
fn view_overnight_plan_shown_and_applied() {
    let dir = TmpDir::new("overnight");
    let d = desk(&dir, 5);
    assert_eq!(post_view(&d, json!({}))["simulator"]["overnight"], json!([]));
    post_view(&d, json!({"simulator": {"action": "place", "key": "iron_condor"}}));
    let view = post_view(&d, json!({}));
    let plans = view["simulator"]["overnight"].as_array().unwrap().clone();
    assert!(plans.len() == 1 && plans[0]["side"] == "selling");
    assert!(["hold", "hedge", "exit", "none"].contains(&s(&plans[0]["action"])));
    assert_eq!(view["simulator"]["overnight_decide_at"], "15:10");
    let applied = post_view(&d, json!({"simulator": {"action": "apply_overnight"}}));
    let msg = s(&applied["simulator"]["message"]);
    assert!(msg.starts_with("Overnight plan applied") || msg.starts_with("No trade to plan"), "{msg}");
    if plans[0]["action"] != "none" {
        assert!(applied["simulator"]["journal"].as_array().unwrap().iter().any(|j| j["action"] == "overnight_plan"));
    }
}

#[test]
fn view_trade_generator_stages_proposals_and_shutdown() {
    let dir = TmpDir::new("generator");
    let d = desk(&dir, 5);
    let view = post_view(&d, json!({}));
    let status = &view["generator"]["status"];
    assert!(status["stage"] == "proposals" && status["halted"].is_null() && view["generator"]["generation"].is_null());
    let shown = post_view(&d, json!({"generator": {"show": true, "sizing": "fixed_fraction", "max_open": 3, "daily_loss_limit": 8000}}));
    let gen = &shown["generator"]["generation"];
    for k in ["best", "no_trade", "proposals", "rejected", "counts", "situation"] {
        assert!(gen.get(k).is_some(), "{k}");
    }
    assert_eq!(gen["best"].is_null(), dcore::pyjson::truthy(&gen["no_trade"]));
    let st = &shown["generator"]["status"];
    assert!(st["sizing"] == "fixed_fraction" && eqn(&st["max_open"], 3.0) && eqn(&st["daily_loss_limit"], 8000.0));
    let placed = post_view(&d, json!({"simulator": {"action": "generator_place"}}));
    assert!(s(&placed["simulator"]["message"]).starts_with("Trade generator"));
    let staged = post_view(&d, json!({"simulator": {"action": "generator_stage", "stage": "paper"}}));
    assert_eq!(staged["generator"]["status"]["stage"], "paper");
    assert!(s(&staged["simulator"]["message"]).starts_with("Trade generator: stage B"));
    let stopped = post_view(&d, json!({"simulator": {"action": "generator_shutdown"}}));
    assert_eq!(stopped["generator"]["status"]["halted"], "by hand");
    assert!(s(&stopped["simulator"]["message"]).starts_with("Kill switch"));
    assert!(stopped["simulator"]["positions"].as_array().unwrap().iter().all(|p| p["status"] != "open"));
    assert!(stopped["simulator"]["journal"].as_array().unwrap().iter().any(|j| j["action"] == "generator"));
    let resumed = post_view(&d, json!({"simulator": {"action": "generator_resume"}}));
    assert!(resumed["generator"]["status"]["halted"].is_null());
    for bad in [
        json!({"simulator": {"action": "generator_stage", "stage": "live"}}),
        json!({"generator": {"sizing": "by feel"}}),
        json!({"generator": {"max_open": 0}}),
        json!({"generator": "on"}),
    ] {
        view_error(&d, bad);
    }
}

#[test]
fn chain_for_a_later_expiry_and_the_index_strip() {
    let dir = TmpDir::new("chain");
    let d = desk(&dir, 5);
    let view = post_view(&d, json!({"source": {"mode": "synthetic"}}));
    assert!(view["chain_expiry"] == view["expiry"] && view["chain_expiries"].as_array().unwrap().len() >= 2);
    let later = view["chain_expiries"][1].clone();
    let other = post_view(&d, json!({"source": {"mode": "synthetic"}, "chain_expiry": later}));
    assert!(other["chain_expiry"] == later && other["expiry"] == view["expiry"]);
    assert!(!other["chain"].as_array().unwrap().is_empty() && !other["chain_central_strike"].is_null() && f(&other["chain_futures"]) > 0.0);
    assert_ne!(other["chain"], view["chain"]);
    // An expiry the market does not have falls back to the nearest.
    assert_eq!(post_view(&d, json!({"source": {"mode": "synthetic"}, "chain_expiry": "2001-01-01"}))["chain_expiry"], view["expiry"]);
    let strip = &view["indices"];
    assert_eq!(strip["live"], false);
    let keys: Vec<&str> = strip["items"].as_array().unwrap().iter().map(|i| s(&i["key"])).collect();
    assert_eq!(keys, ["NIFTY", "BANKNIFTY", "SENSEX"]);
    assert!(strip["items"][0]["ltp"] == view["spot"] && strip["items"][1]["ltp"].is_null());
}
