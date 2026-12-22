//! Against the Python that trained it: tests/golden/master_golden.txt (tools/run_master_manager.py export --golden).

use super::*;

struct Est {
    carry: f64,
    rate: f64,
    overnight: f64,
    edges: Vec<f64>,
    a: Vec<f64>,
    b: Vec<f64>,
    groups: Vec<f64>,
    grid: Vec<f64>,
    smile: Vec<Vec<f64>>,
}

fn ndtr(x: f64) -> f64 {
    // the same rational form as manage_lab.ndtr
    const N: [f64; 7] = [3.52624965998911e-02, 0.700383064443688, 6.37396220353165, 33.912866078383, 112.079291497871, 221.213596169931, 220.206867912376];
    const D: [f64; 8] = [8.83883476483184e-02, 1.75566716318264, 16.064177579207, 86.7807322029461, 296.564248779674, 637.333633378831, 793.826512519948, 440.413735824752];
    let a = x.abs().min(37.0);
    let e = (-0.5 * a * a).exp();
    let p = if a < 7.07106781186547 {
        e * N.iter().fold(0.0, |s, c| s * a + c) / D.iter().fold(0.0, |s, c| s * a + c)
    } else {
        e / [4.0, 3.0, 2.0, 1.0].iter().fold(a + 0.65, |f, j| a + j / f) / 2.506628274631
    };
    if x > 0.0 { 1.0 - p } else { p }
}

impl Price for Est {
    fn price(&self, spot: f64, strike: f64, tau: f64, vix: f64, call: bool, scale: f64) -> f64 {
        let t = tau.max(1.0 / (252.0 * 24.0 * 60.0));
        let dte = (t * 252.0).max(1.0) - 1e-9;
        let i = self.edges.partition_point(|x| *x < dte).min(self.a.len() - 1);
        let atm = (self.a[i] + self.b[i] * (vix.max(1.0) / 100.0).ln()).exp();
        let x = (strike / (spot * (self.carry * t).exp())).ln() / (atm * t.sqrt());
        let g = self.groups.partition_point(|x| *x < dte).min(self.smile.len() - 1);
        let xc = x.clamp(self.grid[0], self.grid[self.grid.len() - 1]);
        let j = self.grid.partition_point(|v| *v <= xc).clamp(1, self.grid.len() - 1);
        let (x0, x1, y0, y1) = (self.grid[j - 1], self.grid[j], self.smile[g][j - 1], self.smile[g][j]);
        let iv = atm * (y0 + (y1 - y0) * (xc - x0) / (x1 - x0)) * scale;
        let f = spot * (self.carry * tau).exp();
        let root = (iv * tau.max(1e-300).sqrt()).max(1e-12);
        let d1 = ((f / strike).ln() + 0.5 * root * root) / root;
        let disc = (-self.rate * tau.max(0.0)).exp();
        if call { disc * (f * ndtr(d1) - strike * ndtr(d1 - root)) } else { disc * (strike * ndtr(root - d1) - f * ndtr(-d1)) }
    }
}

fn nums(s: &str) -> Vec<f64> {
    s.split(' ').map(|v| v.parse().unwrap()).collect()
}

const GOLDEN: &str = include_str!("../tests/golden/master_golden.txt");
const MODEL: &str = include_str!("../../../../python/optionselling/trained/algo_models/master_manager.txt");

fn close(a: f64, b: f64, tol: f64) -> bool {
    (a.is_nan() && b.is_nan()) || (a - b).abs() <= tol * (1.0 + b.abs())
}

#[test]
fn inputs_chances_and_actions_match_python() {
    let m = Model::parse(MODEL).unwrap();
    let mut lines = GOLDEN.lines().peekable();
    let mut take = |want: &str| -> Vec<f64> {
        let l = lines.next().unwrap();
        let (w, rest) = l.split_once(' ').unwrap();
        assert_eq!(w, want);
        nums(rest)
    };
    let e = take("est");
    let (edges, a, b, groups, grid) = (take("edges"), take("a"), take("b"), take("groups"), take("grid"));
    let smile = (0..groups.len()).map(|_| take("smile")).collect();
    let t = take("try");
    let rules = Rules { tail_exit: Some(t[0]), tail_night: Some(t[1]), stop_tighten: Some(t[2]), goal_nearer: Some(t[3]), goal_run: Some(t[4]) };
    let est = Est { carry: e[0], rate: e[1], overnight: e[2], edges, a, b, groups, grid, smile };
    let (mut n, mut acts) = (0, 0);
    while lines.peek().is_some() {
        let case = lines.next().unwrap();
        let mut get = |want: &str| -> String {
            let l = lines.next().unwrap();
            let (w, rest) = l.split_once(' ').unwrap();
            assert_eq!(w, want, "{case}");
            rest.to_string()
        };
        let days: Vec<Day> = nums(&get("days")).chunks(4).map(|c| [c[0], c[1], c[2], c[3]]).collect();
        let bars: Vec<Bar> = nums(&get("bars")).chunks(3).map(|c| [c[0], c[1], c[2]]).collect();
        let s = nums(&get("state"));
        let legs: Vec<Leg> = nums(&get("legs")).chunks(4).map(|g| Leg { q: g[0], call: g[1] > 0.0, strike: g[2], scale: g[3] }).collect();
        let gaps = nums(&get("gaps"));
        let (wx, w, x, p) = (nums(&get("world_x")), nums(&get("world")), nums(&get("x")), nums(&get("p")));
        let act = get("act");
        let got_wx = world_inputs(&days).unwrap();
        for (i, (g, y)) in got_wx.iter().zip(&wx).enumerate() {
            assert!(close(*g, *y, 1e-9), "{case}: world input {i}: {g} against {y}");
        }
        let world = m.world(&got_wx);
        for (g, y) in world.iter().zip(&w) {
            assert!(close(*g, *y, 1e-6), "{case}: world {g} against {y}");
        }
        let st = State {
            bars: &bars, bar: s[0] as usize, day_open: s[1], prev_close: s[2], atr: s[3], vix: s[4], vix_at_open: s[5],
            vix_at_entry: s[6], sessions_left: s[7], break_ahead: s[8] > 0.0, tau: s[9], overnight: est.overnight, legs: &legs,
            pnl: s[10], best: s[11], worst: s[12], risk: s[13], floor: s[14], goal: s[15], held: s[16], sold: s[17] > 0.0,
            gaps: &gaps, world,
        };
        let got = st.inputs(&est).unwrap();
        for (i, (g, y)) in got.iter().zip(&x).enumerate() {
            assert!(close(*g, *y, 1e-7), "{case}: input {i}: {g} against {y}");
        }
        let full: [f64; N_FEATURES] = x.clone().try_into().unwrap();
        let chances = m.chances(&full);
        for (g, y) in chances.iter().zip(&p) {
            assert!(close(*g, *y, 1e-6), "{case}: chance {g} against {y}");
        }
        let advice = allowed(decide(chances, &rules, st.pnl, st.floor, st.goal, st.risk, s[18] > 0.0), st.floor, st.goal);
        let (kind, level) = act.split_once(' ').unwrap();
        let level: f64 = level.parse().unwrap();
        let (k, v) = match advice {
            Act::Hold => ("hold", 0.0),
            Act::Exit | Act::ExitForTheNight => ("exit", 0.0),
            Act::Stop(x) => ("stop", x),
            Act::Target(x) => ("target", x),
            Act::Run(x) => ("run", x),
        };
        assert_eq!(k, kind, "{case}");
        assert!(close(v, level, 1e-7), "{case}: {v} against {level}");
        acts += (k != "hold") as usize;
        n += 1;
    }
    assert!(n >= 40, "{n} cases");
    println!("{n} cases, {acts} with an action, {} nodes", m.size());
}

#[test]
fn a_damaged_model_file_is_an_error_not_a_crash() {
    assert!(Model::parse("").is_err());
    assert!(Model::parse("master_manager 2\n").is_err());
    assert!(Model::parse("master_manager 1\nfeatures 12\n").is_err());
    assert!(Model::parse(&MODEL[..MODEL.len() / 3]).is_err());
    assert!(Model::parse(&MODEL.replacen("t ", "t x,", 1)).is_err());
    // a loop in a tree ends
    let f = Forest { base: 0.5, trees: vec![vec![Node { feat: 0, x: 1.0, nan_left: true, left: 0, right: 0 }]] };
    assert_eq!(f.predict(&[0.0]), 0.5);
}

#[test]
fn the_limits_hold_whatever_the_model_says() {
    let all = Rules { tail_exit: None, tail_night: None, stop_tighten: Some(0.0), goal_nearer: Some(1.0), goal_run: Some(0.0) };
    let mut x = 0.37f64;
    let mut next = || {
        x = (x * 3.9 * (1.0 - x)).clamp(1e-6, 1.0 - 1e-6);
        x
    };
    for _ in 0..20_000 {
        let p = [next(), next(), next()];
        let (risk, r) = (1000.0 + 5000.0 * next(), 5.0 * next() - 1.5);
        let floor = (if next() > 0.5 { -1.0 } else { (r - 0.2).min(1.0) }) * risk;
        let goal = (r + 3.0 * next()).max(floor / risk + 0.1) * risk;
        match allowed(decide(p, &all, r * risk, floor, goal, risk, next() > 0.9), floor, goal) {
            Act::Stop(v) => assert!(v > floor),
            Act::Target(v) => assert!(v < goal && v > floor),
            Act::Run(v) => assert!(v > floor && v > 0.0 && v < r * risk),
            _ => {}
        }
    }
    assert_eq!(allowed(Act::Stop(f64::NAN), -1.0, 1.0), Act::Hold);
    assert_eq!(allowed(Act::Stop(-2.0), -1.0, 1.0), Act::Hold);
    assert_eq!(allowed(Act::Target(2.0), -1.0, 1.0), Act::Hold);
}

#[test]
fn missing_data_gives_no_advice() {
    let m = Model::parse(MODEL).unwrap();
    struct Zero;
    impl Price for Zero {
        fn price(&self, _: f64, _: f64, _: f64, _: f64, _: bool, _: f64) -> f64 {
            f64::NAN
        }
    }
    let bars = vec![[101.0, 99.0, 100.0]; 80];
    let mut s = State {
        bars: &bars[..20], bar: 5, day_open: 100.0, prev_close: 100.0, atr: f64::NAN, vix: f64::NAN, vix_at_open: 0.0, vix_at_entry: 0.0,
        sessions_left: 1.0, break_ahead: false, tau: 0.0, overnight: 0.37, legs: &[], pnl: 0.0, best: 0.0, worst: 0.0, risk: 1000.0,
        floor: -1000.0, goal: 2000.0, held: 0.0, sold: true, gaps: &[], world: [f64::NAN; 4],
    };
    assert!(m.advise(&s, &Zero, false).is_none());
    s.bars = &bars;
    assert!(m.advise(&s, &Zero, true).is_some()); // NaN inputs are read as missing, never a crash
    s.risk = 0.0;
    assert!(m.advise(&s, &Zero, false).is_none());
}

// ---- watch-only mode -----------------------------------------------------------------------------------------

use super::watch::*;

/// A price that is simple and sane: intrinsic value plus something for time.
struct Toy;
impl Price for Toy {
    fn price(&self, spot: f64, strike: f64, tau: f64, vix: f64, call: bool, scale: f64) -> f64 {
        let v = vix / 100.0 * scale * tau.max(0.0).sqrt() * spot;
        let d = if call { spot - strike } else { strike - spot };
        0.5 * (d + (d * d + 0.64 * v * v).sqrt())
    }
}

const D0: i64 = 20_800; // a Monday or not, it does not matter here

fn feed(days: i64, last_bar_minutes: i64) -> Vec<Minute> {
    let mut out = vec![];
    for d in 0..days {
        for m in 0..if d == days - 1 { last_bar_minutes } else { 375 } {
            let c = 25_000.0 + 30.0 * ((d * 375 + m) as f64 / 40.0).sin();
            out.push(((D0 + d) * 1440 + 555 + m, c - 1.0, c + 4.0, c - 4.0, c));
        }
    }
    out
}

fn sessions() -> Vec<Session> {
    (0..400)
        .map(|i| {
            let c = 25_000.0 + 200.0 * (i as f64 / 9.0).sin();
            Session { day: D0 - 400 + i + 1, bar: [c - 20.0, c + 90.0, c - 110.0, c], vix: 13.0 }
        })
        .collect()
}

fn a_trade(id: i64) -> Open {
    let leg = |call, strike| OpenLeg { q: -130.0, call, strike, entry: 120.0 };
    Open {
        id, book: "Profile 5".into(), legs: vec![leg(true, 25_300.0), leg(false, 24_700.0)], entry: D0 * 1440 + 600, spot_in: 25_000.0,
        vix_in: 13.0, tau_in: 5.0 / 252.0, tau: 3.4 / 252.0, sessions_left: 3.0, pnl: 900.0, best: 1500.0, worst: -300.0, risk: 4000.0,
        floor: -4000.0, goal: 8000.0,
    }
}

fn temp(name: &str) -> std::path::PathBuf {
    let p = std::env::temp_dir().join(format!("master-{}-{name}.txt", std::process::id()));
    let _ = std::fs::remove_file(&p);
    p
}

#[test]
fn one_look_a_bar_and_a_restart_repeats_nothing() {
    let (path, s, vix) = (temp("restart"), sessions(), 13.0);
    let m = Model::parse(MODEL).unwrap();
    let mut w = Watch::open(m.clone(), &path);
    let at = |mins: i64| -> (Vec<Minute>, Vec<Minute>, i64) {
        let n = feed(3, mins);
        let v = n.iter().map(|x| (x.0, vix, vix, vix, vix)).collect();
        (n, v, (D0 + 2) * 1440 + 555 + mins)
    };
    let look = |w: &mut Watch, mins: i64, trades: &[Open]| {
        let (n, v, minute) = at(mins);
        let now = Now { minute, nifty: &n, vix: &v, sessions: &s, break_ahead: false, overnight: 0.4 };
        w.look(&now, trades, &Toy).unwrap()
    };
    assert_eq!(look(&mut w, 61, &[a_trade(7)]).len(), 1);
    assert_eq!(look(&mut w, 62, &[a_trade(7)]).len(), 0, "the same bar");
    assert!(!w.due((D0 + 2) * 1440 + 555 + 64) && w.due((D0 + 2) * 1440 + 555 + 65));
    let mut w = Watch::open(m.clone(), &path);
    assert_eq!(look(&mut w, 63, &[a_trade(7)]).len(), 0, "a restart in the same bar");
    let got = look(&mut w, 66, &[a_trade(7), a_trade(8)]);
    assert_eq!(got.len(), 2);
    assert!(got.iter().all(|l| l.chances.iter().all(|c| c.is_finite())));
    assert_eq!(look(&mut w, 372, &[a_trade(7)]).len(), 1, "after the 15:25 bar");
    // a feed that is behind, no trades, and before the first bar: nothing, and no error
    let (n, v, _) = at(100);
    let late = Now { minute: (D0 + 3) * 1440 + 555 + 120, nifty: &n, vix: &v, sessions: &s, break_ahead: false, overnight: 0.4 };
    assert!(w.look(&late, &[a_trade(7)], &Toy).unwrap().is_empty());
    assert!(!w.due((D0 + 3) * 1440 + 555 + 3) && !w.due((D0 + 3) * 1440 + 1200));
    let mut wait = w.waiting();
    wait.sort();
    assert_eq!(wait, [7, 8]);
    let end = |id| Closed { id, book: "Profile 5".into(), minute: 1, net: -8500.0, risk: 4000.0, reason: "stop".into() };
    w.ends(&[end(7), end(99)]).unwrap();
    assert_eq!(w.waiting(), [8]);
    let log = Log::read(&path);
    assert_eq!((log.looks[&7].len(), log.ends.len()), (3, 1));
    assert_eq!(Watch::open(m, &path).waiting(), [8]);
    std::fs::remove_file(&path).unwrap();
}

#[test]
fn the_record_works_out_what_its_actions_would_have_done() {
    let l = |t: i64, minute: i64, pnl: f64, act: &str, x: f64| {
        format!("look\t{t}\tProfile 5\t{minute}\t{pnl}\t-1000\t2000\t1000\t0.1\t0.1\t0.5\t{act}\t{x}\n")
    };
    let e = |t: i64, net: f64| format!("end\t{t}\tProfile 5\t99\t{net}\t1000\tstop\n");
    let text = [
        l(1, 5, 100.0, "hold", 0.0), l(1, 10, -200.0, "exit", 0.0), l(1, 15, -300.0, "hold", 0.0), l(1, 20, -2400.0, "hold", 0.0), e(1, -2500.0),
        l(2, 5, 100.0, "hold", 0.0), l(2, 10, 1900.0, "hold", 0.0), e(2, 1900.0),
        l(3, 5, 1200.0, "stop", 0.0), l(3, 10, -50.0, "hold", 0.0), l(3, 15, 1950.0, "hold", 0.0), e(3, 1950.0),
        l(4, 5, 10.0, "hold", 0.0),
        "look\t5\tcut off he".to_string(), "\nrubbish\n".to_string(),
    ]
    .concat();
    let got = Log::parse(&text).outcomes();
    assert_eq!(got.len(), 3);
    // closed at the next look, with the Rs 100 the real exit cost beyond its last mark
    assert_eq!((got[0].today_r, got[0].manager_r, got[0].first), (-2.5, -0.4, "exit"));
    assert_eq!((got[1].today_r, got[1].manager_r, got[1].first), (1.9, 1.9, ""));
    // an early stop to cost can lose a winner: that is counted against it
    assert_eq!((got[2].today_r, got[2].manager_r, got[2].first), (1.95, -0.05, "stop"));
}

#[test]
fn the_opening_premium_sets_each_legs_scale() {
    let g = OpenLeg { q: -65.0, call: true, strike: 25_200.0, entry: Toy.price(25_000.0, 25_200.0, 0.02, 13.0, true, 1.3) };
    assert!((scale_for(&Toy, &g, 25_000.0, 0.02, 13.0) - 1.3).abs() < 1e-6);
    let deep = OpenLeg { q: 65.0, call: true, strike: 20_000.0, entry: 100.0 };
    assert_eq!(scale_for(&Toy, &deep, 25_000.0, 0.02, 13.0), 1.0);
}

/// What a look costs: `/tmp/t --ignored --nocapture cost` (run in release).
#[test]
#[ignore]
fn cost() {
    let kb = || {
        let s = std::fs::read_to_string("/proc/self/status").unwrap_or_default();
        s.lines().find_map(|l| l.strip_prefix("VmRSS:")).and_then(|v| v.trim().split(' ').next()?.parse::<i64>().ok()).unwrap_or(0)
    };
    let (a, t0) = (kb(), std::time::Instant::now());
    let m = Model::parse(MODEL).unwrap();
    println!("model read in {:?}, {} KB more memory", t0.elapsed(), kb() - a);
    let path = temp("cost");
    let mut w = Watch::open(m, &path);
    let mut s = sessions();
    let old: Vec<Session> = (0..900).map(|i| Session { day: D0 - 401 - i, ..s[i as usize % 400] }).collect();
    s.extend(old);
    s.sort_by_key(|x| x.day);
    let trades: Vec<Open> = (0..12).map(a_trade).collect();
    let mut spent = std::time::Duration::ZERO;
    for k in 1..=74 {
        let n = feed(3, 5 * k);
        let v: Vec<Minute> = n.iter().map(|x| (x.0, 13.0, 13.0, 13.0, 13.0)).collect();
        let now = Now { minute: (D0 + 2) * 1440 + 555 + 5 * k, nifty: &n, vix: &v, sessions: &s, break_ahead: false, overnight: 0.4 };
        let t = std::time::Instant::now();
        w.look(&now, &trades, &Toy).unwrap();
        spent += t.elapsed();
    }
    println!("a day of 12 trades: {:?} of CPU, {} bytes written, {} KB of memory in all", spent, std::fs::metadata(&path).unwrap().len(), kb() - a);
    std::fs::remove_file(&path).unwrap();
}
