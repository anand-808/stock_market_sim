//! Breakouts by Telegram, in the "opening" category, so Settings switches them off with the other messages of the morning:
//!
//! * 10:20 on **every** trading day: the stocks that are breaking out today (`recorder::movers`), or that there are none,
//!   or that the list could not be read. A day never passes without it: until 28 Dec 2026 a list that was missing meant
//!   no message at all.
//! * 8:45, only when there is something to do before the open: the plan's stocks (`recorder::plan`) with their prices,
//!   or a last session. A morning without either is told in the 10:20 message.
//! * a line when one of the plan's prices is reached.
//!
//! It reads the desk's own routes and sends text. Nothing here opens a trade or asks the broker for anything.

use chrono::Timelike;
use dcore::clock::{date_iso, localize, parse_date};
use dcore::tgfmt::{b, esc};
use serde_json::{json, Value};

use crate::state::DeskState;

/// Minutes of the day: the morning's message, tried until just before the open.
const MORNING: std::ops::Range<i64> = 525..554;
/// When reached prices are told. The quotes are read every five minutes from 9:15:40.
const SESSION: std::ops::Range<i64> = 556..940;
/// The day's breakouts: from here on, once. The list's round of 10:19 has the prices of 10:15 and later.
const LIST: std::ops::Range<i64> = 620..915;
/// Until here a list that is missing or old is tried again each minute; after it, the message says what is wrong.
const LIST_TRIES: i64 = 640;
/// Prices older than this many minutes are not "now".
const FRESH: i64 = 10;
/// Stocks named in the message, with options and without.
const NAMED: (usize, usize) = (8, 7);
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

fn minute_of(iso: &Value) -> Option<i64> {
    let (h, m) = iso.as_str()?.split_once('T')?.1.split_once(':')?;
    Some(h.parse::<i64>().ok()? * 60 + m.get(..2)?.parse::<i64>().ok()?)
}

fn clock(minute: i64) -> String {
    format!("{}:{:02} {}", (minute / 60 + 11) % 12 + 1, minute % 60, if minute < 720 { "AM" } else { "PM" })
}

/// Whether the live movers list is today's and was read in the last few minutes.
pub fn fresh(movers: &Value, today: &str, minute: i64) -> bool {
    movers["ready"] == true && movers["day"] == today && minute_of(&movers["read_at"]).is_some_and(|m| (0..=FRESH).contains(&(minute - m)))
}

/// What the evening before had planned for today, in a line.
fn plan_line(plan: &Value, today: &str) -> String {
    if plan["ready"] != true || plan["day"] != today {
        return "No plan was made last evening, so there is none for today.".into();
    }
    let names: Vec<&str> = list(plan, "plans").filter_map(|p| p["symbol"].as_str()).collect();
    match names.len() {
        0 => "Last evening's plan: no stock was strong enough.".into(),
        _ => format!("Last evening's plan: {}.", esc(&names.join(", "))),
    }
}

/// The day's message: the stocks breaking out now, or that there are none, or that the list could not be read. Always a
/// text. `plan` and `cal` may be missing.
pub fn breakouts(movers: &Value, plan: &Value, cal: &Value, today: &str, minute: i64) -> String {
    let title = b(&format!("Breakouts today, {}", day(&json!(today))));
    if !fresh(movers, today, minute) {
        let last = minute_of(&movers["read_at"]).filter(|_| movers["day"] == today).map(|m| format!(" Its last prices are from {}.", clock(m))).unwrap_or_default();
        return format!("⚠️ {title}\nNo list at {}: its prices could not be read, so I can't say if a stock is breaking out.{last}\n\n{}", clock(minute), plan_line(plan, today));
    }
    let at = clock(minute_of(&movers["read_at"]).unwrap_or(minute));
    // the list is sorted, the biggest rise first; one that gave back half of its rise is no breakout any more
    let (with, without): (Vec<&Value>, Vec<&Value>) = list(movers, "moves").filter(|m| m["state"] != "faded").partition(|m| m["fno"] == true);
    let n = with.len() + without.len();
    if n == 0 {
        return format!("🚀 {title}\nNo breakout stocks. At {at} no stock is up 4% or more.\n\n{}", plan_line(plan, today));
    }
    let mut out = vec![format!("🚀 {title}"), format!("{n} {} up 4% or more at {at}", if n == 1 { "stock is" } else { "stocks are" })];
    let row = |m: &Value| {
        let word = match m["state"].as_str() {
            Some("locked") => ", at its day limit",
            Some("high") => ", at its high",
            _ => "",
        };
        let ban = if m["fno"] == true && list(cal, "banned").any(|s| *s == m["symbol"]) { ", in the F&amp;O ban" } else { "" };
        format!("{} +{:.1}% at {}{word}{ban}", b(m["symbol"].as_str().unwrap_or("")), m["pct"].as_f64().unwrap_or(0.0), px(&m["last"]))
    };
    for (head, rows, most) in [("With options", &with, NAMED.0), ("Shares only", &without, NAMED.1)] {
        if rows.is_empty() {
            if head == "With options" {
                out.push("\nNone of them has options.".into());
            }
            continue;
        }
        out.push(format!("\n{}", b(head)));
        out.extend(rows.iter().take(most).map(|m| row(m)));
        if rows.len() > most {
            out.push(format!("and {} more on the Breakouts page", rows.len() - most));
        }
    }
    out.push(format!("\n{}", plan_line(plan, today)));
    out.push("Not a buy signal: in tests, buying at this time made about nothing after costs.".into());
    out.join("\n")
}

/// The message before the open, or None when there is nothing to do before it: no stock with a price to buy at and no
/// last session, or no plan for `today`. `cal`: the ban list and results dates.
pub fn morning(v: &Value, cal: &Value, today: &str) -> Option<String> {
    if v["ready"] != true || v["day"] != today {
        return None;
    }
    let mut out = vec![format!("🌅 {}", b(&format!("Breakout plan for {}", day(&v["day"]))))];
    let plans: Vec<&Value> = list(v, "plans").filter(|p| p["state"] == "waiting").collect();
    let ends = |p: &&Value| p["state"] == "bought" && p["sell_by"] == today;
    if plans.is_empty() && !list(v, "running").any(|p| ends(&p)) {
        return None;
    }
    if !plans.is_empty() {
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
        let (morning_now, changes_now, list_now) = (MORNING.contains(&minute), SESSION.contains(&minute) && minute % 5 == 2, LIST.contains(&minute));
        if !(morning_now || changes_now || list_now) || self.plan_minute.swap(minute, Ordering::SeqCst) == minute {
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
        let _ = std::thread::Builder::new().name("breakout-plan".into()).spawn(move || {
            let today = date_iso(today);
            if list_now {
                me.tell_breakouts(&today, minute);
            }
            if morning_now || changes_now {
                me.tell_plan(&today, morning_now);
            }
        });
    }

    fn told(&self) -> Vec<String> {
        std::fs::read_to_string(self.shared_dir().join(FILE)).ok().and_then(|t| serde_json::from_str(&t).ok()).unwrap_or_default()
    }

    /// Sends each text not sent yet; what was sent is kept in a file, so that a restart does not repeat it.
    fn tell_once(&self, news: Vec<(String, String)>) {
        let mut told = self.told();
        let new: Vec<(String, String)> = news.into_iter().filter(|x| !told.contains(&x.0)).collect();
        if new.is_empty() {
            return;
        }
        for (k, t) in new {
            self.notify_text("opening", &t, Some(&format!("plan {k}")), Some(6.0 * 3600.0));
            told.push(k);
        }
        let keep = told.len().saturating_sub(300);
        if let Err(e) = std::fs::write(self.shared_dir().join(FILE), json!(told[keep..]).to_string()) {
            log::warn!("breakout messages: could not note what was sent: {e}");
        }
    }

    /// The day's breakouts, once a day: as soon as the list has fresh prices, or what is wrong with it after 20 minutes.
    pub fn tell_breakouts(&self, today: &str, minute: i64) {
        let key = format!("{today} breakouts");
        if self.told().contains(&key) {
            return;
        }
        let get = |what: &str| self.recorder_impl(what, &Default::default()).unwrap_or(Value::Null);
        let movers = get("movers");
        if minute < LIST_TRIES && !fresh(&movers, today, minute) {
            return;
        }
        let text = breakouts(&movers, &get("breakout_plan"), &get("calendar"), today, minute);
        log::info!("the day's breakout message: {}", text.lines().nth(1).unwrap_or(""));
        self.tell_once(vec![(key, text)]);
    }

    pub fn tell_plan(&self, today: &str, morning_now: bool) {
        let key = format!("{today} morning");
        if morning_now && self.told().contains(&key) {
            return;
        }
        let Ok(v) = self.recorder_impl("breakout_plan", &Default::default()) else { return };
        self.tell_once(if morning_now {
            let cal = self.recorder_impl("calendar", &Default::default()).unwrap_or(Value::Null);
            morning(&v, &cal, today).map(|t| (key, t)).into_iter().collect()
        } else {
            changes(&v, today)
        });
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
        assert!(t.contains("Breakout plan for Thu 24 Dec") && t.contains("1 stock to buy if it crosses its price"), "{t}");
        assert!(t.contains("M&amp;M") && !t.contains("M&M") && t.contains("in the F&amp;O ban, results Mon 28 Dec"), "{t}");
        assert!(t.contains("Buy above 10,310, not above 10,448\nStop 9,896, target 11,138") && t.contains("until Tue 29 Dec"), "{t}");
        assert!(t.contains("Last session for BSE: sell before the close.") && t.contains("1 from earlier mornings still held") && t.contains("failed the reviewer"), "{t}");
        assert_eq!(morning(&v, &cal, "2026-12-28"), None);
        // nothing to do before the open: the day's message has it
        let mut none = json!({"ready": true, "day": "2026-12-24", "plans": [], "running": [{"symbol": "TCS", "state": "bought", "sell_by": "2026-12-30"}]});
        assert_eq!(morning(&none, &Value::Null, "2026-12-24"), None);
        none["running"][0]["sell_by"] = json!("2026-12-24");
        let last = morning(&none, &Value::Null, "2026-12-24").unwrap();
        assert!(last.contains("Last session for TCS") && !last.contains("reviewer"), "{last}");
    }

    fn mover(symbol: &str, fno: bool, pct: f64, last: f64, state: &str) -> Value {
        json!({"symbol": symbol, "fno": fno, "pct": pct, "last": last, "state": state})
    }

    #[test]
    fn the_days_message_always_says_something() {
        let today = "2026-12-28";
        let plan = json!({"ready": true, "day": today, "plans": []});
        let mut v = json!({"ready": true, "day": today, "read_at": "2026-12-28T10:19:03+05:30", "moves": [
            mover("SHALPAINTS", false, 9.9, 115.5, "locked"), mover("M&M", true, 6.3, 3210.0, "high"), mover("YESBANK", true, 5.2, 20.71, "holding"), mover("OLECTRA", false, 4.1, 1009.0, "faded")]});
        let cal = json!({"banned": ["YESBANK"]});
        assert_eq!(
            breakouts(&v, &plan, &cal, today, 620),
            "🚀 <b>Breakouts today, Mon 28 Dec</b>\n3 stocks are up 4% or more at 10:19 AM\n\n<b>With options</b>\n<b>M&amp;M</b> +6.3% at 3,210, at its high\n<b>YESBANK</b> +5.2% at 20.71, in the F&amp;O ban\n\n<b>Shares only</b>\n<b>SHALPAINTS</b> +9.9% at 115.50, at its day limit\n\nLast evening's plan: no stock was strong enough.\nNot a buy signal: in tests, buying at this time made about nothing after costs."
        );
        // no stock, no plan for the day: said, not silent
        let old = json!({"ready": true, "day": "2026-12-25", "plans": []});
        v["moves"] = json!([mover("OLECTRA", false, 4.1, 1009.0, "faded")]);
        assert_eq!(breakouts(&v, &old, &Value::Null, today, 621), "🚀 <b>Breakouts today, Mon 28 Dec</b>\nNo breakout stocks. At 10:19 AM no stock is up 4% or more.\n\nNo plan was made last evening, so there is none for today.");
        // a long list is cut, and says so
        v["moves"] = (0..20).map(|i| mover(&format!("S{i}"), false, 9.0, 100.0, "high")).collect();
        let t = breakouts(&v, &plan, &cal, today, 620);
        assert!(t.contains("20 stocks are") && t.contains("None of them has options.") && t.contains("S6<") && !t.contains("S7<") && t.contains("and 13 more on the Breakouts page"), "{t}");
        // old prices, another day's list, no list at all
        assert!(fresh(&v, today, 629) && !fresh(&v, today, 630) && !fresh(&v, "2026-12-29", 620) && !fresh(&Value::Null, today, 620));
        let t = breakouts(&v, &plan, &cal, today, 640);
        assert!(t.contains("No list at 10:40 AM") && t.contains("last prices are from 10:19 AM") && !t.contains("S0"), "{t}");
        assert!(!breakouts(&v, &plan, &cal, "2026-12-29", 640).contains("last prices"));
        assert!(breakouts(&Value::Null, &Value::Null, &Value::Null, today, 640).contains("could not be read"));
        assert_eq!((clock(620), clock(720), clock(785), clock(5)), ("10:20 AM".into(), "12:00 PM".into(), "1:05 PM".into(), "12:05 AM".into()));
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
