//! BTST v2: the rules and the market reading behind the second BTST model (btst_v2.py; the parts the live
//! simulators use at run time).
//!
//! The trade: entry between 15:00 and 15:30 (candidates at 15:00, 15:15 and 15:25, both directions); exit the
//! next session between 09:15 and 09:30 (stop, target and trail watched from entry, whatever is still open is
//! closed at 09:30).
//!
//! What the model reads at entry: the last hour (rolling 60 minutes and the last completed hourly candle),
//! critical zones on 4-hour candles, Fibonacci retracements (4-hour and daily swings), global closes, events and a
//! crisis flag, direction streaks. Nothing looks past the entry bar.

use chrono::{Datelike, Duration, NaiveDate, NaiveDateTime, NaiveTime, Timelike};
use dcore::model::Event;
use dcore::num::{np_maximum, np_mean, np_minimum, py_max, py_min};
use indexmap::IndexMap;

pub fn slots() -> [NaiveTime; 3] {
    [hm(15, 0), hm(15, 15), hm(15, 25)]
}
pub fn exit_by() -> NaiveTime {
    hm(9, 30)
}
/// the stop, in daily ATRs (as the first BTST model)
pub const STOP_ATR: f64 = 0.5;
/// minutes after 09:15 where the second 4-hour candle starts (13:15)
pub const H4_SPLIT: i64 = 240;
/// 4-hour candles of this many sessions make the zones
pub const ZONE_SESSIONS: usize = 25;
/// swing points this close (in ATRs) are one zone
pub const ZONE_TOL_ATR: f64 = 0.25;
/// a zone this close, held twice or more, puts the market in a critical zone
pub const CRITICAL_ATR: f64 = 0.3;
/// a swing point needs this many candles on each side
pub const PIVOT_W: usize = 2;
pub const FIB_H4: usize = 30;
pub const FIB_DAYS: usize = 20;
pub const FIB_LEVELS: [f64; 7] = [0.0, 0.236, 0.382, 0.5, 0.618, 0.786, 1.0];
pub const STREAK_MIN: i64 = 3;
pub const CRISIS_US_VIX: f64 = 30.0;
pub const CRISIS_INDIA_VIX: f64 = 25.0;
pub const CRISIS_SPX_5D: f64 = -0.05;
pub const CRISIS_DAY_DROP: f64 = -0.03;
/// distances beyond this (or no zone at all) read as this
pub const CAP_ATR: f64 = 5.0;

pub const FEATURES: [&str; 47] = [
    "lh_ret", "lh_body", "lh_loc", "lh_range", "lh_last15", "hc_ret", "hc_body", "hc_dir", "lh_with_day",
    "z_res_dist", "z_res_str", "z_sup_dist", "z_sup_str", "z_pos", "z_critical",
    "f4_dir", "f4_retr", "f4_near", "f4_dist", "f4_golden", "f4_range",
    "fd_dir", "fd_retr", "fd_near", "fd_dist", "fd_golden", "fd_range",
    "us_ret1", "ndx_ret1", "us_vix", "us_vix_chg", "spx_5d", "nk_ret1", "has_global",
    "ev_overnight", "ev_fed_overnight", "ev_next_day", "ev_today", "crisis", "crisis_score",
    "streak", "day_ret", "ret5", "weekday", "gap_days", "next_monday", "rev_signal",
];
/// features with a direction: the model also gets them times the trade's side (+1 up, -1 down)
pub const SIDED: [&str; 14] = [
    "lh_ret", "lh_body", "lh_last15", "hc_ret", "hc_dir", "f4_dir", "fd_dir", "us_ret1", "ndx_ret1", "nk_ret1",
    "streak", "day_ret", "ret5", "rev_signal",
];
pub const SIDED_OUT: [&str; 20] = [
    "lh_ret_s", "lh_body_s", "lh_last15_s", "hc_ret_s", "hc_dir_s", "f4_dir_s", "fd_dir_s", "us_ret1_s", "ndx_ret1_s",
    "nk_ret1_s", "streak_s", "day_ret_s", "ret5_s", "rev_signal_s", "room_dist", "room_str", "wall_dist", "wall_str",
    "follows_hour", "follows_reversal",
];

fn hm(h: u32, m: u32) -> NaiveTime {
    NaiveTime::from_hms_opt(h, m, 0).expect("time")
}

/// Readings by name, in the Python dict's order.
pub type Feats = IndexMap<String, f64>;

fn put(out: &mut Feats, k: &str, v: f64) {
    out.insert(k.to_string(), v);
}

/// `np.sign`
fn sign(x: f64) -> f64 {
    if x > 0.0 {
        1.0
    } else if x < 0.0 {
        -1.0
    } else if x == 0.0 {
        0.0
    } else {
        f64::NAN
    }
}

fn b2f(b: bool) -> f64 {
    if b {
        1.0
    } else {
        0.0
    }
}

fn max_of(v: &[f64]) -> Result<f64, String> {
    v.iter().copied().reduce(np_maximum).ok_or_else(|| "zero-size array to reduction operation maximum which has no identity".to_string())
}

fn min_of(v: &[f64]) -> Result<f64, String> {
    v.iter().copied().reduce(np_minimum).ok_or_else(|| "zero-size array to reduction operation minimum which has no identity".to_string())
}

/// `np.searchsorted(a, v, side="left")` on integers.
fn ss_left(a: &[i64], v: i64) -> usize {
    a.partition_point(|x| *x < v)
}

/// 1-minute Nifty bars with each session's positions, plus 4-hour candles and daily bars built from them.
#[derive(Clone, Debug, PartialEq)]
pub struct Bars {
    pub o: Vec<f64>,
    pub h: Vec<f64>,
    pub l: Vec<f64>,
    pub c: Vec<f64>,
    /// minutes after 09:15
    pub minute: Vec<i64>,
    pub day_id: Vec<usize>,
    pub days: Vec<NaiveDate>,
    pub starts: Vec<usize>,
    pub ends: Vec<usize>,
    pub h4_o: Vec<f64>,
    pub h4_c: Vec<f64>,
    pub h4_h: Vec<f64>,
    pub h4_l: Vec<f64>,
    pub h4_last: Vec<usize>,
    pub d_h: Vec<f64>,
    pub d_l: Vec<f64>,
    pub d_c: Vec<f64>,
    /// yesterday's ATR (Wilder, 14): known before session k opens
    pub atr_prev: Vec<f64>,
}

impl Bars {
    #[allow(clippy::too_many_arguments)]
    pub fn new(
        o: Vec<f64>,
        h: Vec<f64>,
        l: Vec<f64>,
        c: Vec<f64>,
        minute: Vec<i64>,
        day_id: Vec<usize>,
        days: Vec<NaiveDate>,
        starts: Vec<usize>,
        ends: Vec<usize>,
    ) -> Bars {
        let mut b = Bars {
            o,
            h,
            l,
            c,
            minute,
            day_id,
            days,
            starts,
            ends,
            h4_o: vec![],
            h4_c: vec![],
            h4_h: vec![],
            h4_l: vec![],
            h4_last: vec![],
            d_h: vec![],
            d_l: vec![],
            d_c: vec![],
            atr_prev: vec![],
        };
        b.post_init();
        b
    }

    /// `__post_init__`: the 4-hour candles (two a session), the daily bars and yesterday's ATR.
    pub fn post_init(&mut self) {
        let n = self.c.len();
        let key: Vec<i64> = (0..n).map(|i| self.day_id[i] as i64 * 2 + (self.minute[i] >= H4_SPLIT) as i64).collect();
        let st: Vec<usize> = (0..n).filter(|&i| i == 0 || key[i] != key[i - 1]).collect();
        let en: Vec<usize> = (0..st.len()).map(|k| if k + 1 < st.len() { st[k + 1] } else { n }).collect();
        let seg = |v: &[f64], f: fn(f64, f64) -> f64, s: &[usize], e: &[usize]| -> Vec<f64> {
            s.iter().zip(e).map(|(&a, &z)| v[a..z.max(a + 1)].iter().copied().reduce(f).unwrap_or(v[a])).collect()
        };
        self.h4_o = st.iter().map(|&i| self.o[i]).collect();
        self.h4_c = en.iter().map(|&e| self.c[e - 1]).collect();
        self.h4_h = seg(&self.h, np_maximum, &st, &en);
        self.h4_l = seg(&self.l, np_minimum, &st, &en);
        self.h4_last = en.iter().map(|&e| e - 1).collect();
        // np.maximum.reduceat(h, starts): each start to the next start (the last to the end)
        let s = self.starts.clone();
        let reduce_end: Vec<usize> = (0..s.len()).map(|k| if k + 1 < s.len() { s[k + 1] } else { n }).collect();
        self.d_h = seg(&self.h, np_maximum, &s, &reduce_end);
        self.d_l = seg(&self.l, np_minimum, &s, &reduce_end);
        self.d_c = self.ends.iter().map(|&e| self.c[e - 1]).collect();
        let nd = self.d_c.len();
        let mut atr = Vec::with_capacity(nd);
        let mut a = 0.0;
        for k in 0..nd {
            let pc = if k == 0 { f64::NAN } else { self.d_c[k - 1] };
            let tr = fmax(self.d_h[k] - self.d_l[k], fmax((self.d_h[k] - pc).abs(), (self.d_l[k] - pc).abs()));
            a = if k == 0 { tr } else { a + (tr - a) / 14.0 };
            atr.push(a);
        }
        self.atr_prev = std::iter::once(f64::NAN).chain(atr.iter().copied().take(nd.saturating_sub(1))).collect();
    }

    /// Position of the first bar of session k at or after t (the session's last bar if none).
    pub fn at(&self, k: usize, t: NaiveTime) -> usize {
        let (a, b) = (self.starts[k], self.ends[k]);
        let want = t.hour() as i64 * 60 + t.minute() as i64 - (9 * 60 + 15);
        let j = a + ss_left(&self.minute[a..b], want);
        j.min(b - 1)
    }
}

/// `np.fmax` (NaN ignored when the other is a number).
pub fn fmax(a: f64, b: f64) -> f64 {
    if a.is_nan() || (!b.is_nan() && b > a) {
        b
    } else {
        a
    }
}

// ---- the five readings ------------------------------------------------------------------------------

pub fn last_hour(b: &Bars, i: usize, k: usize, atr: f64) -> Result<Feats, String> {
    let s = b.starts[k];
    let j0 = s.max(i.saturating_sub(59));
    let (hi, lo) = (max_of(&b.h[j0..=i])?, min_of(&b.l[j0..=i])?);
    let rng = py_max(hi - lo, 1e-9);
    let mv = b.c[i] - b.o[j0];
    let mut out = Feats::new();
    put(&mut out, "lh_ret", mv / atr);
    put(&mut out, "lh_body", mv / rng);
    put(&mut out, "lh_loc", (b.c[i] - lo) / rng);
    put(&mut out, "lh_range", rng / atr);
    put(&mut out, "lh_last15", (b.c[i] - b.c[s.max(i.saturating_sub(15))]) / atr);
    let m = b.minute[i];
    let last_done = (m + 1).div_euclid(60) - 1;
    if last_done >= 0 {
        let a = s + ss_left(&b.minute[s..=i], 60 * last_done);
        let z = s + ss_left(&b.minute[s..=i], 60 * last_done + 60);
        let (hh, ll) = (max_of(&b.h[a..z])?, min_of(&b.l[a..z])?);
        let mv2 = b.c[z - 1] - b.o[a];
        put(&mut out, "hc_ret", mv2 / atr);
        put(&mut out, "hc_body", mv2 / py_max(hh - ll, 1e-9));
        put(&mut out, "hc_dir", sign(mv2));
    } else {
        put(&mut out, "hc_ret", 0.0);
        put(&mut out, "hc_body", 0.0);
        put(&mut out, "hc_dir", 0.0);
    }
    let day_move = b.c[i] - if k > 0 { b.d_c[k - 1] } else { b.o[s] };
    put(&mut out, "lh_with_day", b2f(sign(mv) == sign(day_move) && mv != 0.0));
    Ok(out)
}

/// Swing highs and lows confirmed by w candles on each side.
pub fn pivots(hh: &[f64], ll: &[f64], w: usize) -> Vec<f64> {
    let mut lv = vec![];
    if hh.len() < 2 * w + 1 {
        return lv;
    }
    let mx = |v: &[f64]| v.iter().copied().reduce(np_maximum).unwrap_or(f64::NAN);
    let mn = |v: &[f64]| v.iter().copied().reduce(np_minimum).unwrap_or(f64::NAN);
    for j in w..hh.len() - w {
        if hh[j] > mx(&hh[j - w..j]) && hh[j] >= mx(&hh[j + 1..j + w + 1]) {
            lv.push(hh[j]);
        }
        if ll[j] < mn(&ll[j - w..j]) && ll[j] <= mn(&ll[j + 1..j + w + 1]) {
            lv.push(ll[j]);
        }
    }
    lv
}

/// Swing points within ZONE_TOL_ATR of each other grouped into (zone level, times it held).
pub fn zones(levels: &[f64], atr: f64) -> Vec<(f64, i64)> {
    let mut sorted = levels.to_vec();
    sorted.sort_by(|a, b| a.total_cmp(b));
    let mut out: Vec<Vec<f64>> = vec![];
    for x in sorted {
        match out.last_mut() {
            Some(g) if x - g[g.len() - 1] <= ZONE_TOL_ATR * atr => g.push(x),
            _ => out.push(vec![x]),
        }
    }
    out.iter().map(|g| (np_mean(g), g.len() as i64)).collect()
}

/// Python's `min` of (distance, strength) tuples: the first smallest.
fn tuple_min(v: &[(f64, i64)]) -> Option<(f64, i64)> {
    let mut best: Option<(f64, i64)> = None;
    for &t in v {
        best = match best {
            None => Some(t),
            Some(b) => {
                if t.0 < b.0 || (t.0 == b.0 && t.1 < b.1) {
                    Some(t)
                } else {
                    Some(b)
                }
            }
        };
    }
    best
}

pub fn critical_zones(b: &Bars, i: usize, _k: usize, atr: f64) -> Feats {
    let n = b.h4_last.partition_point(|x| *x < i);
    let lo = n.saturating_sub(2 * ZONE_SESSIONS);
    let zs = zones(&pivots(&b.h4_h[lo..n], &b.h4_l[lo..n], PIVOT_W), atr);
    let px = b.c[i];
    let res: Vec<(f64, i64)> = zs.iter().filter(|(z, _)| *z > px).map(|&(z, s)| (z - px, s)).collect();
    let sup: Vec<(f64, i64)> = zs.iter().filter(|(z, _)| *z <= px).map(|&(z, s)| (px - z, s)).collect();
    let (rd, rs) = tuple_min(&res).unwrap_or((CAP_ATR * atr, 0));
    let (sd, ss) = tuple_min(&sup).unwrap_or((CAP_ATR * atr, 0));
    let (rd, sd) = (py_min(rd / atr, CAP_ATR), py_min(sd / atr, CAP_ATR));
    let near = tuple_min(&[(rd, rs), (sd, ss)]).expect("two");
    let mut out = Feats::new();
    put(&mut out, "z_res_dist", rd);
    put(&mut out, "z_res_str", rs as f64);
    put(&mut out, "z_sup_dist", sd);
    put(&mut out, "z_sup_str", ss as f64);
    put(&mut out, "z_pos", sd / py_max(sd + rd, 1e-9));
    put(&mut out, "z_critical", b2f(near.0 <= CRITICAL_ATR && near.1 >= 2));
    out
}

pub fn fib(hh: &[f64], ll: &[f64], px: f64, atr: f64, p: &str) -> Feats {
    let mut out = Feats::new();
    if hh.len() < 3 {
        for k in ["dir", "retr", "near", "dist", "golden", "range"] {
            put(&mut out, &format!("{p}_{k}"), 0.0);
        }
        return out;
    }
    // np.argmax / np.argmin: the first extreme
    let mut ihi = 0;
    for (j, v) in hh.iter().enumerate() {
        if *v > hh[ihi] {
            ihi = j;
        }
    }
    let mut ilo = 0;
    for (j, v) in ll.iter().enumerate() {
        if *v < ll[ilo] {
            ilo = j;
        }
    }
    let (hi, lo) = (hh[ihi], ll[ilo]);
    let rng = py_max(hi - lo, 1e-9);
    let up = ilo < ihi;
    let retr = if up { (hi - px) / rng } else { (px - lo) / rng };
    let mut near = FIB_LEVELS[0];
    for &v in &FIB_LEVELS[1..] {
        if (retr - v).abs() < (retr - near).abs() {
            near = v;
        }
    }
    put(&mut out, &format!("{p}_dir"), if up { 1.0 } else { -1.0 });
    put(&mut out, &format!("{p}_retr"), retr);
    put(&mut out, &format!("{p}_near"), near);
    put(&mut out, &format!("{p}_dist"), py_min((retr - near).abs() * rng / atr, CAP_ATR));
    put(&mut out, &format!("{p}_golden"), b2f((0.5..=0.618).contains(&retr)));
    put(&mut out, &format!("{p}_range"), rng / atr);
    out
}

pub fn fibs(b: &Bars, i: usize, k: usize, atr: f64) -> Feats {
    let n = b.h4_last.partition_point(|x| *x < i);
    let px = b.c[i];
    let a = n.saturating_sub(FIB_H4);
    let mut out = fib(&b.h4_h[a..n], &b.h4_l[a..n], px, atr, "f4");
    let d = k.saturating_sub(FIB_DAYS);
    out.extend(fib(&b.d_h[d..k], &b.d_l[d..k], px, atr, "fd"));
    out
}

pub fn streaks(b: &Bars, i: usize, k: usize, atr: f64, next_day: NaiveDate) -> Feats {
    let mut closes: Vec<f64> = b.d_c[k.saturating_sub(30)..k].to_vec();
    closes.push(b.c[i]);
    let ch: Vec<f64> = closes.windows(2).map(|w| sign(w[1] - w[0])).collect();
    let mut st: i64 = 0;
    for &x in ch.iter().rev() {
        if x == 0.0 || (st != 0 && sign(st as f64) != x) {
            break;
        }
        st += x as i64;
    }
    let today = b.days[k];
    let gap = (next_day - today).num_days();
    let mut out = Feats::new();
    put(&mut out, "streak", st as f64);
    put(&mut out, "day_ret", if k > 0 { (b.c[i] - b.d_c[k - 1]) / atr } else { 0.0 });
    put(&mut out, "ret5", if k >= 5 { (b.c[i] - b.d_c[k - 5]) / atr } else { 0.0 });
    put(&mut out, "weekday", today.weekday().num_days_from_monday() as f64);
    put(&mut out, "gap_days", gap as f64);
    put(&mut out, "next_monday", b2f(next_day.weekday().num_days_from_monday() == 0));
    put(&mut out, "rev_signal", if st.abs() >= STREAK_MIN { -sign(st as f64) } else { 0.0 });
    out
}

/// Overseas closes and the event calendar, read as they stood at a given moment.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct World {
    pub spx_d: Vec<String>,
    pub spx: Vec<f64>,
    pub ndx_d: Vec<String>,
    pub ndx: Vec<f64>,
    pub vix_d: Vec<String>,
    pub vix: Vec<f64>,
    pub nk_d: Vec<String>,
    pub nk: Vec<f64>,
    /// (moment, category, importance), sorted
    pub ev: Vec<(NaiveDateTime, String, i64)>,
}

/// One row of the overseas closes: its day and column values (None where missing).
pub type GlobalRow = (String, Vec<(String, Option<f64>)>);

impl World {
    pub fn new(global_rows: &[GlobalRow], events: &[Event]) -> World {
        let mut rows: Vec<&GlobalRow> = global_rows.iter().collect();
        rows.sort_by(|a, b| a.0.cmp(&b.0));
        let series = |key: &str| -> (Vec<String>, Vec<f64>) {
            let mut d = vec![];
            let mut v = vec![];
            for (day, vals) in &rows {
                if let Some(x) = vals.iter().find(|(k, _)| k == key).and_then(|(_, x)| *x) {
                    if x.is_finite() {
                        d.push(day.clone());
                        v.push(x);
                    }
                }
            }
            (d, v)
        };
        let (spx_d, spx) = series("spx");
        let (ndx_d, ndx) = series("ndx");
        let (vix_d, vix) = series("us_vix");
        let (nk_d, nk) = series("nikkei");
        let mut ev: Vec<(NaiveDateTime, String, i64)> = events
            .iter()
            .map(|e| {
                let at = e.at.map(|t| hm(t.hour(), t.minute())).unwrap_or_else(|| hm(9, 0));
                (e.day.and_time(at), e.category.clone(), e.importance)
            })
            .collect();
        ev.sort();
        World { spx_d, spx, ndx_d, ndx, vix_d, vix, nk_d, nk, ev }
    }

    /// Index of the last value dated before (strict) or on the day, -1 if none.
    fn last(days: &[String], day: &str, strict: bool) -> i64 {
        let p = if strict { days.partition_point(|d| d.as_str() < day) } else { days.partition_point(|d| d.as_str() <= day) };
        p as i64 - 1
    }

    pub fn at(&self, now: NaiveDateTime, exit_at: NaiveDateTime, india_vix: f64) -> Feats {
        let day = dcore::clock::date_iso(now.date());
        let mut out = Feats::new();
        for k in ["us_ret1", "ndx_ret1", "us_vix", "us_vix_chg", "spx_5d", "nk_ret1"] {
            put(&mut out, k, 0.0);
        }
        let days_since = |d: &str| (now.date() - dcore::clock::parse_date(d).expect("a day")).num_days();
        let j = Self::last(&self.spx_d, &day, true);
        let has = j >= 5 && days_since(&self.spx_d[j as usize]) <= 5;
        if has {
            let j = j as usize;
            put(&mut out, "us_ret1", self.spx[j] / self.spx[j - 1] - 1.0);
            put(&mut out, "spx_5d", self.spx[j] / self.spx[j - 5] - 1.0);
            let q = Self::last(&self.ndx_d, &day, true);
            if q >= 1 {
                let q = q as usize;
                put(&mut out, "ndx_ret1", self.ndx[q] / self.ndx[q - 1] - 1.0);
            }
            let v = Self::last(&self.vix_d, &day, true);
            if v >= 1 {
                let v = v as usize;
                put(&mut out, "us_vix", self.vix[v]);
                put(&mut out, "us_vix_chg", self.vix[v] - self.vix[v - 1]);
            }
        }
        let n = Self::last(&self.nk_d, &day, false);
        if n >= 1 && days_since(&self.nk_d[n as usize]) <= 5 {
            let n = n as usize;
            put(&mut out, "nk_ret1", self.nk[n] / self.nk[n - 1] - 1.0);
        }
        put(&mut out, "has_global", b2f(has));
        let after = |t: NaiveDateTime| self.ev.partition_point(|x| x.0 <= t);
        let before = |t: NaiveDateTime| self.ev.partition_point(|x| x.0 < t);
        let (a, z) = (after(now), after(exit_at).max(after(now)));
        let over = &self.ev[a..z];
        let nd = exit_at.date();
        put(&mut out, "ev_overnight", over.iter().map(|x| x.2).max().unwrap_or(0) as f64);
        put(&mut out, "ev_fed_overnight", b2f(over.iter().any(|x| x.1 == "fed")));
        let lo = before(nd.and_time(NaiveTime::MIN));
        let hi = before((nd + Duration::days(1)).and_time(NaiveTime::MIN));
        put(&mut out, "ev_next_day", self.ev[lo..hi.max(lo)].iter().map(|x| x.2).max().unwrap_or(0) as f64);
        let t0 = before(now.date().and_time(NaiveTime::MIN));
        put(&mut out, "ev_today", self.ev[t0.min(a)..a].iter().map(|x| x.2).max().unwrap_or(0) as f64);
        let flags = [
            out["us_vix"] >= CRISIS_US_VIX,
            india_vix >= CRISIS_INDIA_VIX,
            has && out["spx_5d"] <= CRISIS_SPX_5D,
            out["nk_ret1"] <= CRISIS_DAY_DROP,
            has && out["us_ret1"] <= CRISIS_DAY_DROP,
        ];
        let score = flags.iter().filter(|f| **f).count() as f64;
        put(&mut out, "crisis_score", score);
        put(&mut out, "crisis", b2f(score > 0.0));
        out
    }
}

/// Every v2 reading at entry bar i (session k); next_day is the session the trade exits in. Err: Python's
/// ValueError ("no ATR yet", or an empty hourly candle).
pub fn features_at(
    b: &Bars,
    i: usize,
    next_day: NaiveDate,
    world: &World,
    india_vix: f64,
    now: Option<NaiveDateTime>,
) -> Result<Feats, String> {
    let k = b.day_id[i];
    let atr = b.atr_prev[k];
    if !(atr.is_finite() && atr > 0.0) {
        return Err("no ATR yet".into());
    }
    let now = now.unwrap_or_else(|| {
        let m = b.minute[i] + 9 * 60 + 15;
        b.days[k].and_time(hm(m.div_euclid(60) as u32, m.rem_euclid(60) as u32))
    });
    let mut out = Feats::new();
    out.extend(last_hour(b, i, k, atr)?);
    out.extend(critical_zones(b, i, k, atr));
    out.extend(fibs(b, i, k, atr));
    out.extend(world.at(now, next_day.and_time(exit_by()), india_vix));
    out.extend(streaks(b, i, k, atr, next_day));
    put(&mut out, "atr", atr);
    Ok(out)
}

/// The readings as they bear on one direction: the directional ones times the side, plus the room to the
/// nearest zone in the trade's way and the cushion behind it.
pub fn sided(feats: &Feats, side: i64) -> Feats {
    let s = side as f64;
    let mut out = Feats::new();
    for k in SIDED {
        put(&mut out, &format!("{k}_s"), feats[k] * s);
    }
    let (room, wall) = if side > 0 { ("z_res", "z_sup") } else { ("z_sup", "z_res") };
    put(&mut out, "room_dist", feats[&format!("{room}_dist")]);
    put(&mut out, "room_str", feats[&format!("{room}_str")]);
    put(&mut out, "wall_dist", feats[&format!("{wall}_dist")]);
    put(&mut out, "wall_str", feats[&format!("{wall}_str")]);
    put(&mut out, "follows_hour", b2f(sign(feats["lh_ret"]) == s));
    put(&mut out, "follows_reversal", b2f(feats["rev_signal"] == s));
    out
}

/// The plain rule book (a baseline for the model): the last hour's direction, turned by a streak of 3 or more
/// sessions the other way; no trade in a crisis, when the two disagree, or with a held zone within 0.5 ATR ahead.
pub fn rule_side(feats: &Feats) -> i64 {
    let score = sign(feats["lh_ret"]) + feats["rev_signal"];
    if feats["crisis"] != 0.0 || score == 0.0 {
        return 0;
    }
    let side = sign(score) as i64;
    let s = sided(feats, side);
    if s["room_dist"] < 0.5 && s["room_str"] >= 2.0 {
        return 0;
    }
    side
}
