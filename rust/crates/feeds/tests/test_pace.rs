//! The turns INDstocks' calls take (feeds::pace): one login's limit, kept across processes.
mod common;

use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

use common::*;
use feeds::pace::{kind_of, Kind, Pace, BROKER_LIMIT, DEFAULT_SHARE, SHARE_FILE};

/// The most calls in any one second.
fn busiest(at: &[f64]) -> usize {
    let mut v = at.to_vec();
    v.sort_by(f64::total_cmp);
    (0..v.len()).map(|i| v[i..].iter().take_while(|t| **t < v[i] + 1.0).count()).max().unwrap_or(0)
}

fn share(dir: &TempDir, n: &str) -> Pace {
    std::fs::write(dir.path().join(SHARE_FILE), n).unwrap();
    Pace::new(dir.path())
}

#[test]
fn only_the_brokers_market_data_takes_turns() {
    let u = |p: &str| kind_of(&format!("https://api.indstocks.com{p}"));
    assert_eq!(u("/market/option-chain?expiry=x"), Some(Kind::Data));
    assert_eq!(u("/market/historical/1minute"), Some(Kind::Data));
    assert_eq!(u("/market/instruments"), Some(Kind::Data));
    assert_eq!(u("/market/quotes/full"), Some(Kind::Quotes));
    assert_eq!(u("/user/profile"), None);
    assert_eq!(kind_of("https://www.nseindia.com/market/quotes"), None);
}

#[test]
fn two_servers_at_the_same_second_stay_inside_the_limit() {
    // everything asks at 9:20:04: 4 calls on server 1, 20 on server 2
    let (a, b) = (TempDir::new("pace-a"), TempDir::new("pace-b"));
    let (s1, s2) = (share(&a, "2"), share(&b, "3\n"));
    for shift in 0..20 {
        let t0 = 1_000_000.0 + 100.0 * f64::from(shift);
        let other = t0 + f64::from(shift) * 0.05;
        let mut at: Vec<f64> = (0..20).map(|_| other + s2.take("login", Kind::Data, other)).collect();
        at.extend((0..10).map(|_| t0 + s1.take("login", Kind::Data, t0)));
        assert!(busiest(&at) <= BROKER_LIMIT as usize, "{shift}: {at:?}");
        assert!(at.iter().cloned().fold(0.0, f64::max) - other < 7.5, "20 calls take about 7 seconds");
    }
}

#[test]
fn logins_and_kinds_do_not_wait_for_each_other() {
    let dir = TempDir::new("pace-kinds");
    let p = Pace::new(dir.path());
    assert_eq!(p.share(), DEFAULT_SHARE);
    let t = 5_000.0;
    assert_eq!(p.take("one", Kind::Data, t), 0.0);
    assert_eq!(p.take("one", Kind::Quotes, t), 0.0);
    assert_eq!(p.take("two", Kind::Data, t), 0.0);
    assert!(p.take("one", Kind::Data, t) > 0.5);
    // the login itself is in no file name
    for f in std::fs::read_dir(dir.path()).unwrap().flatten() {
        let n = f.file_name().to_string_lossy().to_string();
        assert!(n.starts_with("indstocks_turns_") && !n.contains("one") && !n.contains("two"), "{n}");
    }
}

#[test]
fn a_share_that_makes_no_sense_is_the_default() {
    let dir = TempDir::new("pace-share");
    for (text, n) in [("5", 5), ("1", 1), ("0", DEFAULT_SHARE), ("9", DEFAULT_SHARE), ("three", DEFAULT_SHARE), ("", DEFAULT_SHARE)] {
        assert_eq!(share(&dir, text).share(), n, "{text:?}");
    }
}

#[test]
fn a_refusal_makes_the_others_wait_too() {
    let dir = TempDir::new("pace-refused");
    let (one, other) = (share(&dir, "3"), Pace::new(dir.path())); // two processes
    let t = 9_000.0;
    one.take("login", Kind::Data, t);
    one.refused("login", Kind::Data, t + 0.1, Some(4.0));
    assert!((other.take("login", Kind::Data, t + 1.0) - 3.1).abs() < 1e-6);
    assert_eq!(other.take("login", Kind::Quotes, t + 1.0), 0.0);
    // a broker that asks for an hour is asked again after ten seconds, as before
    one.refused("login", Kind::Quotes, t, Some(3600.0));
    assert!((one.take("login", Kind::Quotes, t) - 10.0).abs() < 1e-6);
}

#[test]
fn a_call_that_was_waiting_when_another_was_refused_waits_for_the_pause() {
    let dir = TempDir::new("pace-waiting");
    let p = share(&dir, "5");
    let clock = Mutex::new(100.0);
    let slept = Mutex::new(vec![]);
    p.take("login", Kind::Data, 100.0);
    p.wait("login", Kind::Data, &|| *clock.lock().unwrap(), &|s| {
        if slept.lock().unwrap().is_empty() {
            p.refused("login", Kind::Data, 100.0, Some(5.0)); // while it slept
        }
        slept.lock().unwrap().push(s);
        *clock.lock().unwrap() += s;
    });
    assert_eq!(slept.lock().unwrap().len(), 2);
    assert!(*clock.lock().unwrap() >= 105.0 - 1e-6);
}

#[test]
fn a_broken_file_or_a_clock_set_back_stops_nothing() {
    let dir = TempDir::new("pace-broken");
    let p = share(&dir, "2");
    p.take("login", Kind::Data, 50_000.0);
    assert_eq!(p.take("login", Kind::Data, 40_000.0), 0.0); // the clock went back hours
    let file = std::fs::read_dir(dir.path()).unwrap().flatten().find(|f| f.file_name().to_string_lossy().contains("turns")).unwrap().path();
    std::fs::write(&file, "xx").unwrap();
    assert_eq!(p.take("login", Kind::Data, 60_000.0), 0.0);
    std::fs::write(&file, [0xffu8; 16]).unwrap();
    assert_eq!(p.take("login", Kind::Data, 60_000.0), 0.0);
    // a folder that cannot be made: this process still keeps its own calls apart
    std::fs::write(dir.path().join("file"), "").unwrap();
    let p = Pace::new(&dir.path().join("file").join("sub"));
    assert_eq!(p.take("login", Kind::Data, 1_000.0), 0.0);
    assert!(p.take("login", Kind::Data, 1_000.0) > 0.5);
}

#[test]
fn many_at_once_get_different_turns() {
    let dir = Arc::new(TempDir::new("pace-many"));
    share(&dir, "5");
    let (turns, n) = (Arc::new(Mutex::new(vec![])), Arc::new(AtomicUsize::new(0)));
    let all: Vec<_> = (0..8)
        .map(|_| {
            let (dir, turns, n) = (dir.clone(), turns.clone(), n.clone());
            std::thread::spawn(move || {
                let p = Pace::new(dir.path()); // its own handle on the file, as another process has
                for _ in 0..25 {
                    let s = p.take("login", Kind::Data, 2_000.0);
                    turns.lock().unwrap().push(2_000.0 + s);
                    n.fetch_add(1, Ordering::Relaxed);
                }
            })
        })
        .collect();
    all.into_iter().for_each(|t| t.join().unwrap());
    let at = turns.lock().unwrap().clone();
    assert_eq!((at.len(), n.load(Ordering::Relaxed)), (200, 200));
    assert!(busiest(&at) <= 5, "{}", busiest(&at));
}
