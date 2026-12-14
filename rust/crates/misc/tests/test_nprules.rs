//! Port of tests/test_nprules.py. The pandas rules' signals come from the Python desk via python/golden/gen_misc.py
//! (synthetic minutes for the intraday rules, the stored daily history for the daily ones).
mod common;

use chrono::NaiveDate;
use common::{bars, golden, il};
use misc::npcore::{self, Bars};
use misc::nprules::{self, Operand};
use std::collections::BTreeSet;

fn on(v: &[bool]) -> Vec<i64> {
    v.iter().enumerate().filter(|(_, &x)| x).map(|(i, _)| i as i64).collect()
}

#[test]
fn test_rule_signals_match_pandas() {
    let g = &golden()["npcore"]["A"];
    let b = bars(&g["bars"]);
    let p = npcore::feature_panel(&b, Some(&bars(&g["vix"])), &[5, 15], None);
    let mut seen = 0;
    for (name, rule) in nprules::signals() {
        let (l, s) = rule.signal(&p, &b);
        assert_eq!(on(&l), il(&g["signals"][name][0]), "{name} long");
        assert_eq!(on(&s), il(&g["signals"][name][1]), "{name} short");
        assert_eq!(nprules::signal(name, &p, &b), Some((l.clone(), s.clone())));
        seen += on(&l).len() + on(&s).len();
    }
    assert!(seen > 200);
    let names: BTreeSet<&str> = nprules::signals().iter().map(|(n, _)| *n).collect();
    let python: BTreeSet<&str> = g["signals"].as_object().unwrap().keys().map(|k| k.as_str()).collect();
    assert_eq!(names, python);
    assert_eq!(names.len(), 10);
    assert!(nprules::signal("no_such_rule", &p, &b).is_none());
}

#[test]
fn test_first_in_day_and_crosses() {
    let mut ts = vec![];
    for day in [2, 3] {
        let d = npcore::to_days(NaiveDate::from_ymd_opt(2026, 11, day).unwrap());
        ts.extend((0..375).map(|m| d * 1440 + npcore::OPEN_MIN + m));
    }
    let n = ts.len();
    let b = Bars::new(ts, vec![1.0; n], vec![1.0; n], vec![1.0; n], vec![1.0; n]);
    let mut cond = vec![false; n];
    for i in [5, 9, 380, 400] {
        cond[i] = true;
    }
    assert_eq!(on(&nprules::first_in_day(&cond, &b)), vec![5, 380]);
    let a = [1.0, 2.0, 3.0, 2.0, f64::NAN, 3.0];
    assert_eq!(nprules::cross_up(&a, Operand::Level(2.5)), vec![false, false, true, false, false, false]);
    assert_eq!(nprules::cross_down(&a, Operand::Level(2.5)), vec![false, false, false, true, false, false]);
    let line = [2.5; 6];
    assert_eq!(nprules::cross_up(&a, Operand::Series(&line)), vec![false, false, true, false, false, false]);
}
