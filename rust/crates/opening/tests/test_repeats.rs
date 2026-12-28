//! The same trade taken again while the first is open: found from the saved trades, shown together, never held back.

use opening::algo_auto::{digest_text, Row};
use opening::repeats::{mark, split};
use serde_json::{json, Value};

/// (id, book, strategy, legs as (quantity, kind, strike), expiry, style, in, out, result)
#[allow(clippy::too_many_arguments)]
fn trade(id: i64, sim: &str, name: &str, legs: &[(i64, &str, f64)], expiry: &str, style: &str, entry: i64, exit: Option<i64>, net: f64) -> Row {
    let legs: Vec<Value> = legs.iter().map(|(q, k, x)| json!({"q": q, "k": k, "x": x, "e": expiry, "in": 40.0})).collect();
    let v = json!({"id": id, "sim": sim, "name": name, "legs": serde_json::to_string(&legs).unwrap(), "expiry": expiry, "style": style, "entry_ts": entry, "exit_ts": exit,
        "lots": 2, "status": if exit.is_some() { "closed" } else { "open" }, "net": exit.map(|_| net), "mark": net});
    v.as_object().unwrap().clone()
}

fn straddle(id: i64, sim: &str, strike: f64, entry: i64, exit: Option<i64>, net: f64) -> Row {
    trade(id, sim, "short_straddle", &[(-130, "CE", strike), (-130, "PE", strike)], "2026-12-29", "multiday", entry, exit, net)
}

fn found(rows: &[Row]) -> Vec<(i64, i64, i64)> {
    let m = mark(rows.iter());
    let mut out: Vec<_> = m.iter().map(|(id, r)| (*id, r.first, r.nth)).collect();
    out.sort();
    out
}

#[test]
fn a_repeat_is_the_same_trade_opened_while_the_first_is_open() {
    let rows = [
        straddle(1, "p5m", 25400.0, 100, Some(500), 900.0),
        straddle(2, "p5m", 25350.0, 200, None, 50.0),       // other strikes: a repeat
        straddle(3, "p5m", 25350.0, 300, Some(400), -70.0), // still the first one's
        straddle(4, "p5m", 25300.0, 500, None, 10.0),       // the first went out that second, only a repeat is left: a new first
        straddle(5, "p5m", 25300.0, 600, None, 10.0),
        straddle(6, "p2", 25400.0, 200, None, 10.0), // another book
    ];
    assert_eq!(found(&rows), [(1, 1, 1), (2, 1, 2), (3, 1, 3), (4, 4, 1), (5, 4, 2), (6, 6, 1)]);
    // the order they are read in does not matter
    let mut back = rows.to_vec();
    back.reverse();
    assert_eq!(found(&back), found(&rows));
    assert_eq!(mark(rows.iter())[&2].same, mark(rows.iter())[&6].same);
}

#[test]
fn another_expiry_side_or_hold_is_another_trade() {
    let one = |id, legs: &[(i64, &str, f64)], expiry: &str, style: &str| trade(id, "p5m", "single_leg_sell", legs, expiry, style, 100 + id, None, 1.0);
    let rows = [
        one(1, &[(-180, "PE", 27250.0)], "2026-12-29", "multiday"),
        one(2, &[(-180, "CE", 28900.0)], "2026-12-29", "multiday"), // the same name, but a call
        one(3, &[(-180, "PE", 27250.0)], "2027-01-25", "multiday"),
        one(4, &[(-180, "PE", 27250.0)], "2026-12-29", "intraday"), // out the same day
        one(5, &[(-60, "PE", 27000.0)], "2026-12-29", "swing"),     // fewer lots, held like the first: a repeat
        // the same legs one way round and with twice as many sold are two shapes
        trade(6, "p5m", "ratio", &[(20, "CE", 82900.0), (-40, "CE", 83100.0)], "2026-12-31", "multiday", 200, None, 1.0),
        trade(7, "p5m", "ratio", &[(-60, "CE", 83100.0), (60, "CE", 82900.0)], "2026-12-31", "multiday", 201, None, 1.0),
        trade(8, "p5m", "ratio", &[(-120, "CE", 83100.0), (60, "CE", 82900.0)], "2026-12-31", "multiday", 202, None, 1.0),
    ];
    let nth: Vec<i64> = found(&rows).iter().map(|x| x.2).collect();
    assert_eq!(nth, [1, 1, 1, 1, 2, 1, 1, 2]);
}

#[test]
fn a_book_s_result_with_and_without_its_repeats() {
    let rows = [
        straddle(1, "p5m", 25400.0, 100, Some(500), 900.0),
        straddle(2, "p5m", 25350.0, 200, Some(450), -400.0),
        straddle(3, "p5m", 25350.0, 300, None, 70.0),
    ];
    let marks = mark(rows.iter());
    let all: Vec<&Row> = rows.iter().collect();
    let v = split(&all, &marks).unwrap();
    assert_eq!(v["first"], json!({"trades": 1, "closed": 1, "won": 1, "lots": 2, "net": 900, "open": 0, "open_pnl": 0}));
    assert_eq!(v["again"], json!({"trades": 2, "closed": 1, "won": 0, "lots": 2, "net": -400, "open": 1, "open_pnl": 70}));
    assert!(split(&all[..1], &marks).is_none(), "no repeat, nothing to show");
}

#[test]
fn the_half_hour_s_message_says_how_many_were_repeats() {
    let live = |opened: &[(i64, i64)]| json!({"live": {"sims": [{"positions": opened.iter().map(|(t, n)| json!({"entry_ts": t, "nth": n, "mark": 0})).collect::<Vec<_>>(), "closed": []}]}});
    let parts = vec![("Nifty 50".to_string(), live(&[(1500, 1), (1500, 2), (1600, 3), (900, 4)])), ("Sensex".to_string(), live(&[(1500, 2)])), ("Bank Nifty".to_string(), live(&[(1500, 1)]))];
    let text = digest_text(&parts, 1000, 2800, "11:00–11:30").unwrap();
    assert!(text.starts_with("📥 <b>Paper 11:00–11:30: 5 opened (3 repeats)</b>\n📥 Nifty 50 · 3 opened (2 repeats)\n📥 Sensex · 1 opened (1 repeat)\n📥 Bank Nifty · 1 opened\n"), "{text}");
}
