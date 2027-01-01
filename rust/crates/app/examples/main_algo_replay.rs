//! Goes through recorded index answers again with the Main algo's rules and prints the book it makes, one JSON line a trade
//! or a look. `cargo run --example main_algo_replay -- <file.jsonl> [<YYYY-MM-DD> to end on]`
//!
//! Each line of the file is one look at one index: `{"t": epoch, "ix": "nifty", "rows": [live_trades rows]}`, in order of
//! time. Entries are at the price the model's book recorded; open trades are valued at the prices it last saw.

use std::collections::BTreeMap;
use std::io::BufRead;

use app::main_book::{ist, Book, Feed, Signal};
use chrono::{NaiveDate, NaiveTime};
use serde_json::{json, Value};

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let file = std::fs::File::open(&args[0]).expect("the file");
    let holidays: Vec<NaiveDate> = std::env::var("HOLIDAYS").unwrap_or_default().split(',').filter_map(|d| d.parse().ok()).collect();
    let sessions = |a: NaiveDate, b: NaiveDate| {
        use chrono::Datelike;
        a.iter_days().take_while(|d| *d <= b).filter(|d| d.weekday().num_days_from_monday() < 5 && !holidays.contains(d)).count() as i64
    };
    let mut book = Book::default();
    book.replay = true;
    let mut told = vec![];
    let mut feeds: BTreeMap<String, Feed> = BTreeMap::new();
    let mut at = 0;
    let mut round = |book: &mut Book, feeds: &BTreeMap<String, Feed>, at: i64| {
        let t = ist(at).time();
        let hm = |h, m| NaiveTime::from_hms_opt(h, m, 0).unwrap();
        told.extend(book.beat(feeds, at, t >= hm(9, 15) && t < hm(15, 30), &sessions));
    };
    for line in std::io::BufReader::new(file).lines() {
        let Ok(v) = serde_json::from_str::<Value>(&line.expect("a line")) else { continue };
        let Some(rows) = v["rows"].as_array() else { continue };
        let (t, ix) = (v["t"].as_f64().expect("a time") as i64, v["ix"].as_str().expect("an index"));
        // one round for the looks of the same few seconds
        if t > at + 8 && !feeds.is_empty() {
            round(&mut book, &feeds, at);
        }
        at = t;
        let signals = rows
            .iter()
            .filter_map(|r| {
                let mut r = r.clone();
                if let Some(l) = r["legs"].as_str().and_then(|l| serde_json::from_str::<Value>(l).ok()) {
                    r["legs"] = l;
                }
                Signal::from(ix, &r)
            })
            .collect();
        feeds.insert(ix.to_string(), Feed { signals, step_at: t, ..Default::default() });
    }
    round(&mut book, &feeds, at);
    for t in &book.trades {
        println!("{}", json!({"trade": t.json()}));
    }
    for l in &book.looks {
        println!("{}", json!({"look": l.json()}));
    }
    for (k, t) in &told {
        eprintln!("{k}: {}", dcore::tgfmt::to_plain(t).replace('\n', " | "));
    }
}
