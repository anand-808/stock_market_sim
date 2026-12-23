//! The breakout plan (`recorder::plan`) by Telegram: the morning's plan at 8:45, and a line when one of its prices is
//! reached. In the "opening" category, so Settings switches it off with the other messages before the open.
//!
//! It reads the desk's own route and sends text. Nothing here opens a trade or asks the broker for anything.

use chrono::Timelike;
use dcore::clock::{date_iso, localize, parse_date};
use dcore::tgfmt::{b, esc};
use serde_json::{json, Value};

use crate::state::DeskState;

/// Minutes of the day: the morning's message, tried until just before the open.
const MORNING: std::ops::Range<i64> = 525..554;
/// When reached prices are told. The quotes are read every five minutes from 9:15:40.
const SESSION: std::ops::Range<i64> = 556..940;
const FILE: &str = "breakout_plan_told.json";

fn px(v: &Value) -> String {
    let x = v.as_f64().unwrap_or(f64::NAN);
    let t = if x >= 1000.0 { format!("{x:.0}") } else { format!("{x:.2}") };
    let (whole, part) = t.split_once('.').unwrap_or((&t, "00"));
    let n = whole.len();
    let mut out = String::new();
    for (i, c) in whole.chars().enumerate() {
        let left = n - i;
        // 1,23,456: threes at the end, twos before
        if i > 0 && (left == 3 || (left > 3 && left % 2 == 1)) {
            out.push(',');
        }
        out.push(c);
    }
    if part == "00" {
        out
    } else {
        format!("{out}.{part}")
    }
}

fn day(v: &Value) -> String {
    v.as_str().and_then(parse_date).map(|d| d.format("%a %-d %b").to_string()).unwrap_or_default()
}

fn kind(v: &Value) -> &'static str {
    match v["kind"].as_str() {
        Some("breakout") => "breakout",
        Some("near") => "near its high",
        _ => "bounce after a fall",
    }
}

fn list<'a>(v: &'a Value, k: &str) -> impl Iterator<Item = &'a Value> {
    v[k].as_array().into_iter().flatten()
}

/// The morning's message, or None when the newest plan is not for `today`. `cal`: the ban list and results dates.
pub fn morning(v: &Value, cal: &Value, today: &str) -> Option<String> {
    if v["ready"] != true || v["day"] != today {
        return None;
    }
    let mut out = vec![format!("🌅 {}", b(&format!("Breakouts for {}", day(&v["day"]))))];
    let plans: Vec<&Value> = list(v, "plans").filter(|p| p["state"] == "waiting").collect();
    if plans.is_empty() {
        out.push("No stock is strong enough today. The ones to watch are on the Breakouts page.".into());
    } else {
        out.push(if plans.len() == 1 { "1 stock to buy if it crosses its price".into() } else { format!("{} stocks to buy if they cross their price", plans.len()) });
    }
    for (i, p) in plans.iter().enumerate() {
        let mut tags = vec![];
        if list(cal, "banned").any(|s| *s == p["symbol"]) {
            tags.push("in the F&O ban".to_string());
        }
        if let Some(r) = list(cal, "results").find(|r| r["symbol"] == p["symbol"] && r["days_away"].as_i64().is_some_and(|d| (0..=14).contains(&d))) {
            tags.push(format!("results {}", day(&r["day"])));
        }
        let tags = if tags.is_empty() { String::new() } else { format!(" ({})", esc(&tags.join(", "))) };
        out.push(format!(
            "\n{}. {}, {}{tags}\nBuy above {}, not above {}\nStop {}, target {}",
            i + 1,
            b(p["symbol"].as_str().unwrap_or("")),
            kind(p),
            px(&p["buy"]),
            px(&p["late"]),
            px(&p["stop"]),
            px(&p["target"])
        ));
    }
    if let Some(p) = plans.first() {
        out.push(format!("\nPrices stand until {}. Sell after 10 sessions if neither is hit.", day(&p["buy_by"])));
    }
    let held: Vec<&Value> = list(v, "running").filter(|p| p["state"] == "bought").collect();
    let last: Vec<String> = held.iter().filter(|p| p["sell_by"] == today).map(|p| esc(p["symbol"].as_str().unwrap_or(""))).collect();
    if !last.is_empty() {
        out.push(format!("\nLast session for {}: sell before the close.", last.join(", ")));
    }
    if held.len() > last.len() {
        out.push(format!("\n{} from earlier mornings still held.", held.len() - last.len()));
    }
    if !plans.is_empty() {
        out.push("\nPaper only. The plan failed the reviewer: 46 of 100 won in tests, and it can fall further than your limit.".into());
    }
    Some(out.join("\n"))
}

/// What became of the plans today, one line each with a key to tell it once.
pub fn changes(v: &Value, today: &str) -> Vec<(String, String)> {
    let mut out = vec![];
    let mut seen = std::collections::HashSet::new();
    for p in list(v, "days").flat_map(|d| list(d, "plans")).chain(list(v, "running")) {
        let (s, state) = (p["symbol"].as_str().unwrap_or(""), p["state"].as_str().unwrap_or(""));
        let mut put = |what: &str, t: String| {
            let key = format!("{} {s} {what}", p["day"].as_str().unwrap_or(""));
            if seen.insert(key.clone()) {
                out.push((key, t));
            }
        };
        if p["entry_day"] == today {
            put("bought", format!("📈 {} crossed {}\nBought on paper at {}. Stop {}, target {}. Sell by {}.", b(s), px(&p["buy"]), px(&p["entry"]), px(&p["stop"]), px(&p["target"]), day(&p["sell_by"])));
        }
        if p["exit_day"] == today {
            let pct = p["result_pct"].as_f64().map(|x| format!(" ({}{:.1}%)", if x < 0.0 { "−" } else { "+" }, x.abs())).unwrap_or_default();
            match state {
                "target" => put("target", format!("🎯 {} reached its target\nSold on paper at {}{pct}.", b(s), px(&p["exit"]))),
                "stop" => put("stop", format!("🛑 {} hit its stop\nSold on paper at {}{pct}.", b(s), px(&p["exit"]))),
                _ => {}
            }
        }
        if state == "late" && p["seen_day"] == today {
            put("late", format!("⏭ {} opened at {}, past {}\nToo late to buy. No trade.", b(s), px(&p["opened"]), px(&p["late"])));
        }
    }
    out
}

impl DeskState {
    /// Called on every beat of the desk; works at most once a minute, on the Nifty desk, when Telegram is set up.
    pub(crate) fn plan_beat(&self) {
        use std::sync::atomic::Ordering;
        let local = localize(self.now(), &self.cfg);
        let (today, minute) = (local.date_naive(), i64::from(local.hour() * 60 + local.minute()));
        let morning_now = MORNING.contains(&minute);
        if !(morning_now || (SESSION.contains(&minute) && minute % 5 == 2)) || self.plan_minute.swap(minute, Ordering::SeqCst) == minute {
            return;
        }
        if Self::is_engine() || !dcore::underlyings::active().is_nifty() || !dcore::clock::is_operating_day(today, &self.holidays()) {
            return;
        }
        if !self.notifier.lock().as_ref().is_some_and(|n| n.wants("opening")) {
            return;
        }
        let me = self.arc();
        // the other server may be slow to answer, and the beat also watches stops
        let _ = std::thread::Builder::new().name("breakout-plan".into()).spawn(move || me.tell_plan(&date_iso(today), morning_now));
    }

    /// Sends what has not been sent yet; what was sent is kept in a file, so that a restart does not repeat it.
    pub fn tell_plan(&self, today: &str, morning_now: bool) {
        let file = self.shared_dir().join(FILE);
        let mut told: Vec<String> = std::fs::read_to_string(&file).ok().and_then(|t| serde_json::from_str(&t).ok()).unwrap_or_default();
        let key = format!("{today} morning");
        if morning_now && told.contains(&key) {
            return;
        }
        let Ok(v) = self.recorder_impl("breakout_plan", &Default::default()) else { return };
        let news = if morning_now {
            let cal = self.recorder_impl("calendar", &Default::default()).unwrap_or(Value::Null);
            morning(&v, &cal, today).map(|t| (key, t)).into_iter().collect()
        } else {
            changes(&v, today)
        };
        let new: Vec<(String, String)> = news.into_iter().filter(|x| !told.contains(&x.0)).collect();
        if new.is_empty() {
            return;
        }
        for (k, t) in new {
            self.notify_text("opening", &t, Some(&format!("plan {k}")), Some(6.0 * 3600.0));
            told.push(k);
        }
        let keep = told.len().saturating_sub(300);
        if let Err(e) = std::fs::write(&file, json!(told[keep..]).to_string()) {
            log::warn!("breakout plan: could not note what was sent: {e}");
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn plan() -> Value {
        json!({"symbol": "M&M", "kind": "near", "state": "waiting", "day": "2026-12-24", "buy": 10310.0, "late": 10448.0, "stop": 9896.0, "target": 11138.0, "buy_by": "2026-12-29", "sell_by": null})
    }

    #[test]
    fn the_mornings_message() {
        let v = json!({"ready": true, "day": "2026-12-24", "plans": [plan()], "running": [{"symbol": "BSE", "state": "bought", "sell_by": "2026-12-24"}, {"symbol": "TCS", "state": "bought", "sell_by": "2026-12-30"}]});
        let cal = json!({"banned": ["M&M"], "results": [{"symbol": "M&M", "day": "2026-12-28", "days_away": 4}]});
        let t = morning(&v, &cal, "2026-12-24").unwrap();
        assert!(t.contains("Breakouts for Thu 24 Dec") && t.contains("1 stock to buy if it crosses its price"), "{t}");
        assert!(t.contains("M&amp;M") && !t.contains("M&M") && t.contains("in the F&amp;O ban, results Mon 28 Dec"), "{t}");
        assert!(t.contains("Buy above 10,310, not above 10,448\nStop 9,896, target 11,138") && t.contains("until Tue 29 Dec"), "{t}");
        assert!(t.contains("Last session for BSE: sell before the close.") && t.contains("1 from earlier mornings still held") && t.contains("failed the reviewer"), "{t}");
        assert_eq!(morning(&v, &cal, "2026-12-28"), None);
        let none = morning(&json!({"ready": true, "day": "2026-12-24", "plans": []}), &Value::Null, "2026-12-24").unwrap();
        assert!(none.contains("No stock is strong enough today") && !none.contains("reviewer"));
    }

    #[test]
    fn each_change_is_told_once() {
        let mut p = plan();
        for (k, x) in [("state", json!("target")), ("entry", json!(10310.0)), ("entry_day", json!("2026-12-24")), ("sell_by", json!("2027-01-07")), ("exit", json!(11138.0)), ("exit_day", json!("2026-12-24")), ("result_pct", json!(7.93))] {
            p[k] = x;
        }
        let v = json!({"days": [{"plans": [p.clone()]}], "running": [p]});
        let c = changes(&v, "2026-12-24");
        assert_eq!(c.iter().map(|x| x.0.as_str()).collect::<Vec<_>>(), ["2026-12-24 M&M bought", "2026-12-24 M&M target"]);
        assert!(c[1].1.contains("Sold on paper at 11,138 (+7.9%)"), "{}", c[1].1);
        assert!(changes(&v, "2026-12-28").is_empty());
        assert_eq!((px(&json!(851.4)), px(&json!(123456.0)), px(&json!(75.0)), px(&json!(1311.65))), ("851.40".into(), "1,23,456".into(), "75".into(), "1,312".into()));
    }
}
