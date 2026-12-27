//! tests/test_btst_v2.py: BTST v2's readings on made-up bars: nothing looks past the entry bar, and each
//! reading says what it should.

use chrono::{Datelike, Duration, NaiveDate, NaiveTime};
use dcore::model::Event;
use dcore::num::np_sum;
use dcore::pyrand::NpRng;
use opening::btst_v2 as v2;
use std::collections::BTreeSet;

const N_MIN: usize = 375;

fn d(y: i32, m: u32, dd: u32) -> NaiveDate {
    NaiveDate::from_ymd_opt(y, m, dd).unwrap()
}

fn t(h: u32, m: u32) -> NaiveTime {
    NaiveTime::from_hms_opt(h, m, 0).unwrap()
}

fn make_bars(closes_by_day: Option<&[f64]>, n_days: usize, seed: u64) -> v2::Bars {
    let mut rng = NpRng::new(seed);
    let (mut days, mut o, mut h, mut l, mut c, mut minute, mut day_id) = (vec![], vec![], vec![], vec![], vec![], vec![], vec![]);
    let (mut day, mut px) = (d(2026, 9, 1), 25_000.0);
    for k in 0..n_days {
        while day.weekday().num_days_from_monday() >= 5 {
            day += Duration::days(1);
        }
        days.push(day);
        let mut steps: Vec<f64> = (0..N_MIN).map(|_| rng.normal(0.0, 4.0)).collect();
        if let Some(target) = closes_by_day.map(|x| x[k]) {
            let shift = (target - px - np_sum(&steps)) / N_MIN as f64;
            for s in steps.iter_mut() {
                *s += shift;
            }
        }
        for (m, step) in steps.iter().enumerate() {
            let op = px;
            px += step;
            o.push(op);
            c.push(px);
            h.push(op.max(px) + 1.0);
            l.push(op.min(px) - 1.0);
            minute.push(m as i64);
            day_id.push(k);
        }
        day += Duration::days(1);
    }
    let starts = (0..n_days).map(|k| day_id.partition_point(|x| *x < k)).collect();
    let ends = (0..n_days).map(|k| day_id.partition_point(|x| *x <= k)).collect();
    v2::Bars::new(o, h, l, c, minute, day_id, days, starts, ends)
}

fn world(events: &[Event]) -> v2::World {
    let (mut rows, mut day, mut spx): (Vec<v2::GlobalRow>, NaiveDate, f64) = (vec![], d(2026, 7, 1), 6000.0);
    while day < d(2026, 12, 31) {
        if day.weekday().num_days_from_monday() < 5 {
            spx *= 1.001;
            rows.push((
                dcore::clock::date_iso(day),
                vec![
                    ("spx".into(), Some(spx)),
                    ("ndx".into(), Some(spx * 3.0)),
                    ("us_vix".into(), Some(15.0)),
                    ("nikkei".into(), Some(40_000.0)),
                ],
            ));
        }
        day += Duration::days(1);
    }
    v2::World::new(&rows, events)
}

fn fomc(at: NaiveTime) -> Event {
    Event { day: d(2026, 11, 19), category: "fed".into(), title: String::new(), importance: 3, at: Some(at), source: String::new() }
}

#[test]
fn test_four_hour_candles_and_atr() {
    let b = make_bars(None, 40, 3);
    assert_eq!(b.h4_o.len(), 2 * b.days.len());
    assert!(b.minute[b.h4_last[0]] == v2::H4_SPLIT - 1 && b.minute[b.h4_last[1]] == N_MIN as i64 - 1);
    assert!(b.atr_prev[0].is_nan() && b.atr_prev[1..].iter().all(|x| *x > 0.0));
}

#[test]
fn test_nothing_past_the_entry_bar() {
    let b = make_bars(None, 40, 3);
    let k = 35;
    let i = b.at(k, t(15, 15));
    let nd = b.days[k + 1];
    let w = world(&[]);
    let before = v2::features_at(&b, i, nd, &w, 14.0, None).unwrap();
    let mut b2 = make_bars(None, 40, 3);
    for arr in [&mut b2.o, &mut b2.h, &mut b2.l, &mut b2.c] {
        for x in arr[i + 1..].iter_mut() {
            *x += 500.0; // the rest of the session and the days after change wildly
        }
    }
    b2.post_init();
    let after = v2::features_at(&b2, i, nd, &w, 14.0, None).unwrap();
    assert_eq!(before.len(), after.len());
    for (k, v) in &before {
        let a = after[k];
        assert!(a == *v || (a.is_nan() && v.is_nan()), "{k}: {v} vs {a}");
    }
}

#[test]
fn test_streak_and_reversal_into_monday() {
    let mut closes: Vec<f64> = (0..30).map(|k| 25_000.0 + 10.0 * k as f64).collect();
    closes.extend([25_400.0, 25_300.0, 25_200.0, 25_100.0, 25_000.0, 25_000.0]);
    let b = make_bars(Some(&closes), closes.len(), 3);
    let k = closes.len() - 2; // the fifth falling session
    let i = b.at(k, t(15, 25));
    let f = v2::streaks(&b, i, k, 50.0, b.days[k] + Duration::days(3));
    assert!(f["streak"] <= -4.0 && f["rev_signal"] == 1.0);
    assert!(f["gap_days"] == 3.0 && (f["next_monday"] == 1.0) == (b.days[k].weekday().num_days_from_monday() == 4));
}

#[test]
fn test_fibonacci_and_zones() {
    let hh = [120.0, 110.0, 105.0, 150.0, 180.0, 200.0, 190.0, 170.0];
    let ll = [100.0, 95.0, 90.0, 120.0, 160.0, 185.0, 160.0, 140.0];
    let f = v2::fib(&hh, &ll, 145.0, 10.0, "f4"); // low 90 then high 200: an up swing, 145 is 50% back
    assert!(f["f4_dir"] == 1.0 && f["f4_near"] == 0.5 && f["f4_golden"] == 1.0 && (f["f4_retr"] - 0.5).abs() < 1e-9);
    let zs = v2::zones(&[100.0, 101.0, 102.0, 150.0], 10.0);
    assert_eq!(zs, vec![(101.0, 3), (150.0, 1)]);
}

#[test]
fn test_world_reads_only_what_is_known() {
    let w = world(&[fomc(t(0, 30))]);
    let now = d(2026, 11, 18).and_time(t(15, 25));
    let g = w.at(now, d(2026, 11, 19).and_time(t(9, 30)), 14.0);
    assert!(g["ev_overnight"] == 3.0 && g["ev_fed_overnight"] == 1.0 && g["has_global"] == 1.0);
    assert!((g["us_ret1"] - 0.001).abs() < 1e-6 && g["crisis"] == 0.0);
    assert_eq!(w.at(now, d(2026, 11, 19).and_time(t(9, 30)), 27.0)["crisis"], 1.0); // India VIX 27
}

#[test]
fn test_sided_and_rule_book() {
    let b = make_bars(None, 40, 3);
    let k = 30;
    let f = v2::features_at(&b, b.at(k, t(15, 25)), b.days[k + 1], &world(&[]), 14.0, None).unwrap();
    let (up, dn) = (v2::sided(&f, 1), v2::sided(&f, -1));
    assert!(up["lh_ret_s"] == -dn["lh_ret_s"] && up["room_dist"] == f["z_res_dist"] && dn["room_dist"] == f["z_sup_dist"]);
    let keys: BTreeSet<&str> = up.keys().map(|s| s.as_str()).collect();
    assert_eq!(keys, v2::SIDED_OUT.iter().copied().collect::<BTreeSet<&str>>());
    let with = |base: &v2::Feats, kv: &[(&str, f64)]| {
        let mut m = base.clone();
        for (k, v) in kv {
            m.insert(k.to_string(), *v);
        }
        m
    };
    assert_eq!(v2::rule_side(&with(&f, &[("crisis", 1.0)])), 0);
    let calm = with(&f, &[("crisis", 0.0), ("rev_signal", 0.0), ("lh_ret", 0.5), ("z_res_dist", 2.0), ("z_res_str", 3.0)]);
    assert_eq!(v2::rule_side(&calm), 1);
    assert_eq!(v2::rule_side(&with(&calm, &[("z_res_dist", 0.2)])), 0); // a held resistance just ahead
}

/// Python reads an event's day and time as text or as date / time; in Rust they are typed (the store and the
/// history parse them), so one case covers both.
#[test]
fn test_event_times_as_text_or_time() {
    let g = world(&[fomc(t(0, 30))]).at(d(2026, 11, 18).and_time(t(15, 25)), d(2026, 11, 19).and_time(t(9, 30)), 14.0);
    assert_eq!(g["ev_overnight"], 3.0);
}

/// The packaged closes end with the training: a week later every overnight reading was 0, a US VIX of 0 among them.
#[test]
fn the_recorders_closes_bring_the_overnight_readings_back() {
    let dir = std::env::temp_dir().join(format!("btst2-closes-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let mut csv = "day,spx,ndx,us_vix,nikkei\n".to_string();
    for (i, day) in ["2026-12-16", "2026-12-17", "2026-12-18", "2026-12-21", "2026-12-22", "2026-12-23", "2026-12-24"].iter().enumerate() {
        csv += &format!("{day},{},{},{},{}\n", 7000.0 * 1.01f64.powi(i as i32), 26000.0 * 1.02f64.powi(i as i32), 20.0 + i as f64, 60000.0);
    }
    csv += "2026-12-25,,,,60000\n2026-12-28,,,,61200\n"; // Tokyo trades on Christmas and has closed by 15:00 IST
    std::fs::write(dir.join(dcore::trained::WORLD_CLOSES), csv).unwrap();
    let (now, out) = (d(2026, 12, 28).and_time(t(15, 0)), d(2026, 12, 29).and_time(t(9, 30)));
    let old = v2::World::new(&dcore::trained::global_daily(), &[]).at(now, out, 14.0);
    let new = v2::World::new(&dcore::trained::global_daily_with(&dir), &[]).at(now, out, 14.0);
    std::fs::remove_dir_all(&dir).unwrap();
    for k in ["has_global", "us_ret1", "ndx_ret1", "us_vix", "us_vix_chg", "spx_5d", "nk_ret1"] {
        assert_eq!(old[k], 0.0, "{k}");
    }
    assert!(new["has_global"] == 1.0 && new["us_vix"] == 26.0 && new["us_vix_chg"] == 1.0);
    assert!((new["us_ret1"] - 0.01).abs() < 1e-9 && (new["ndx_ret1"] - 0.02).abs() < 1e-9 && (new["nk_ret1"] - 0.02).abs() < 1e-9);
    assert!((new["spx_5d"] - (1.01f64.powi(5) - 1.0)).abs() < 1e-9);
}
