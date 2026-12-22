//! The numbers behind the weekly check of the models: how good a model is over its last days, what is usual for it,
//! and whether it has drifted (python/optionselling/benchmarks.py; rust/golden/data/bench.json holds both to the same
//! figures). Plain arithmetic on rows already read: no database, no files, no clock.
//!
//! Two lines come out of a reference. Under `line` (worse than 19 in 20 past stretches) a benchmark is "watch"; under
//! `floor` (worse than every past stretch) at two weekly checks in a row it has "drifted".

use std::collections::{BTreeSet, HashSet};

/// Days between the stretches a reference is made of.
pub const STEP: usize = 5;
/// Fewer stretches say nothing about what is usual.
pub const LEAST_STRETCHES: usize = 30;
/// One in 20 and one in 100, for an average of trades against its backtest.
pub const Z_LINE: f64 = 1.645;
pub const Z_FLOOR: f64 = 2.326;

/// One scored prediction. Unknown numbers are NaN.
#[derive(Clone, Debug, Default)]
pub struct Row {
    pub id: i64,
    pub day: String,
    pub made_at: String,
    pub live: bool,
    pub version: String,
    pub target: String,
    pub label: String,
    pub value: f64,
    pub actual: f64,
    pub baseline: f64,
    pub inside: Option<bool>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Metric {
    /// 1 less the model's average miss over the simple rule's
    Closer,
    /// the same for chances, on squared misses
    ChanceCloser,
    /// the same for volatility, in QLIKE: too low is punished more than too high
    VolCloser,
    /// share of outcomes inside the range
    Held,
    /// how much more than what came it says, on average
    Lean,
    /// the average outcome after one label over the average after the others
    Apart,
    /// the average outcome
    MeanR,
    /// the chance that a winner was scored above a loser
    Ranking,
}

impl Metric {
    pub fn parse(t: &str) -> Option<Metric> {
        Some(match t {
            "closer" => Metric::Closer,
            "chance_closer" => Metric::ChanceCloser,
            "vol_closer" => Metric::VolCloser,
            "held" => Metric::Held,
            "lean" => Metric::Lean,
            "apart" => Metric::Apart,
            "mean_r" => Metric::MeanR,
            "ranking" => Metric::Ranking,
            _ => return None,
        })
    }
}

#[derive(Clone, Debug)]
pub struct Bench {
    pub metric: Metric,
    /// the label `Apart` sets against the others
    pub group: String,
    pub window: usize,
    /// the window counts results, not days
    pub results: bool,
    pub least: usize,
    /// held against the model's own earlier stretches when no reference is given
    pub own: bool,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Usual {
    Stretches { middle: f64, line: f64, floor: f64 },
    Trades { mean: f64, sd: f64, n: usize },
}

impl Usual {
    pub fn middle(&self) -> f64 {
        match *self {
            Usual::Stretches { middle, .. } => middle,
            Usual::Trades { mean, .. } => mean,
        }
    }
    /// (watch line, floor). For an average of trades they widen when it covers few days.
    pub fn lines(&self, days: usize) -> (f64, f64) {
        match *self {
            Usual::Stretches { line, floor, .. } => (line, floor),
            Usual::Trades { mean, sd, n } => {
                let se = sd * (1.0 / days.max(1) as f64 + 1.0 / n.max(1) as f64).sqrt();
                (r6(mean - Z_LINE * se), r6(mean - Z_FLOOR * se))
            }
        }
    }
}

/// Six decimals, half away from zero.
fn r6(x: f64) -> f64 {
    let y = (x.abs() * 1e6 + 0.5).floor() / 1e6;
    if x < 0.0 { -y } else { y }
}

/// A benchmark's rows, oldest first, each prediction once. Only the model's current version counts (the one logged
/// last); a day's live rows stand in place of its replayed ones; a trade that several books took counts once.
pub fn usable(mut rows: Vec<Row>) -> Vec<Row> {
    rows.retain(|r| r.actual.is_finite());
    rows.sort_by(|a, b| a.day.cmp(&b.day).then(a.id.cmp(&b.id)));
    let Some(version) = rows.iter().enumerate().max_by_key(|(i, r)| (r.id, *i)).map(|(_, r)| r.version.clone()) else { return rows };
    rows.retain(|r| r.version == version);
    let lived: HashSet<(String, String)> = rows.iter().filter(|r| r.live).map(|r| (r.day.clone(), r.target.clone())).collect();
    let mut seen: HashSet<(String, String, u64)> = HashSet::new();
    rows.retain(|r| {
        if !r.live && lived.contains(&(r.day.clone(), r.target.clone())) {
            return false;
        }
        let minute = r.made_at.get(..16).unwrap_or(&r.made_at).to_string();
        r.target != "trade_r" || r.made_at.is_empty() || seen.insert((minute, r.label.clone(), r.value.to_bits()))
    });
    rows
}

/// The newest whole days that hold `size` days, or `size` results.
pub fn stretch(rows: &[Row], size: usize, results: bool) -> &[Row] {
    let (mut i, mut days) = (rows.len(), 0);
    while i > 0 {
        let d = &rows[i - 1].day;
        while i > 0 && rows[i - 1].day == *d {
            i -= 1;
        }
        days += 1;
        if (if results { rows.len() - i } else { days }) >= size {
            break;
        }
    }
    &rows[i..]
}

pub fn days_of(rows: &[Row]) -> usize {
    rows.iter().map(|r| r.day.as_str()).collect::<BTreeSet<_>>().len()
}

fn held_by(rows: &[Row], results: bool) -> usize {
    if results { rows.len() } else { days_of(rows) }
}

fn qlike(said: f64, came: f64) -> f64 {
    let x = (came.max(0.1) / said.max(0.1)).powi(2);
    x - x.ln() - 1.0
}

/// One benchmark over `rows`; None when it cannot be told. Higher is better, but for `Lean` (0 is best).
pub fn measure(rows: &[Row], b: &Bench) -> Option<f64> {
    if rows.is_empty() {
        return None;
    }
    let n = rows.len() as f64;
    match b.metric {
        Metric::Closer | Metric::ChanceCloser | Metric::VolCloser => {
            let miss = |said: f64, came: f64| match b.metric {
                Metric::VolCloser => qlike(said, came),
                Metric::ChanceCloser => (said - came).powi(2),
                _ => (said - came).abs(),
            };
            let (mut own, mut base) = (0.0, 0.0);
            for r in rows.iter().filter(|r| r.baseline.is_finite()) {
                own += miss(r.value, r.actual);
                base += miss(r.baseline, r.actual);
            }
            (base > 0.0).then(|| 1.0 - own / base)
        }
        Metric::Held => {
            let known: Vec<bool> = rows.iter().filter_map(|r| r.inside).collect();
            (!known.is_empty()).then(|| known.iter().filter(|x| **x).count() as f64 / known.len() as f64)
        }
        Metric::Lean => {
            let came: f64 = rows.iter().map(|r| r.actual).sum();
            (came > 0.0).then(|| rows.iter().map(|r| r.value).sum::<f64>() / came - 1.0)
        }
        Metric::Apart => {
            let (mut a, mut na, mut o, mut no) = (0.0, 0usize, 0.0, 0usize);
            for r in rows {
                if r.label == b.group {
                    (a, na) = (a + r.actual, na + 1);
                } else {
                    (o, no) = (o + r.actual, no + 1);
                }
            }
            (na.min(no) >= 15 && o > 0.0).then(|| (a / na as f64) / (o / no as f64))
        }
        Metric::MeanR => Some(rows.iter().map(|r| r.actual).sum::<f64>() / n),
        Metric::Ranking => {
            let mut order: Vec<&Row> = rows.iter().collect();
            order.sort_by(|x, y| x.value.total_cmp(&y.value));
            let won = rows.iter().filter(|r| r.actual > 0.0).count();
            let lost = rows.len() - won;
            if won.min(lost) < 10 {
                return None;
            }
            let (mut ranks, mut i) = (0.0, 0);
            while i < order.len() {
                let mut j = i;
                while j < order.len() && order[j].value == order[i].value {
                    j += 1;
                }
                ranks += order[i..j].iter().filter(|r| r.actual > 0.0).count() as f64 * (i + 1 + j) as f64 / 2.0;
                i = j;
            }
            let (w, l) = (won as f64, lost as f64);
            Some((ranks - w * (w + 1.0) / 2.0) / (w * l))
        }
    }
}

fn quantile(sorted: &[f64], q: f64) -> f64 {
    let pos = q * (sorted.len() - 1) as f64;
    let (lo, hi) = (pos.floor() as usize, pos.ceil() as usize);
    sorted[lo] + (sorted[hi] - sorted[lo]) * (pos - lo as f64)
}

/// The value of every full stretch of the benchmark's length, one every `step` days, oldest first, with its last day.
pub fn stretches(rows: &[Row], b: &Bench, step: usize) -> Vec<(String, f64)> {
    let ends: Vec<usize> = (1..=rows.len()).filter(|&i| i == rows.len() || rows[i].day != rows[i - 1].day).collect();
    let mut out = vec![];
    for &end in ends.iter().rev().step_by(step.max(1)) {
        let part = stretch(&rows[..end], b.window, b.results);
        if held_by(part, b.results) < b.window {
            break;
        }
        if let Some(v) = measure(part, b) {
            out.push((part[part.len() - 1].day.clone(), v));
        }
    }
    out.reverse();
    out
}

/// What past rows show to be usual.
pub fn usual(rows: &[Row], b: &Bench) -> Option<Usual> {
    let mut v: Vec<f64> = stretches(rows, b, STEP).into_iter().map(|x| x.1).collect();
    if v.len() < LEAST_STRETCHES {
        return None;
    }
    v.sort_by(f64::total_cmp);
    Some(Usual::Stretches { middle: r6(quantile(&v, 0.5)), line: r6(quantile(&v, 0.05)), floor: r6(v[0]) })
}

#[derive(Clone, Debug, PartialEq)]
pub struct Check {
    pub value: Option<f64>,
    /// days, or results when the window counts those
    pub n: usize,
    pub results: usize,
    pub live: usize,
    pub from: String,
    pub to: String,
    pub version: String,
    pub middle: Option<f64>,
    pub line: Option<f64>,
    pub floor: Option<f64>,
    pub under_floor: bool,
    /// steady, watch, drifted, few or no_reference
    pub state: &'static str,
}

/// One benchmark now. `rows`: from [`usable`]. `before`: the last week's check of the same version was under the floor.
pub fn check(rows: &[Row], b: &Bench, reference: Option<Usual>, before: bool) -> Check {
    let part = stretch(rows, b.window, b.results);
    let last = part.last();
    let mut out = Check {
        value: None,
        n: held_by(part, b.results),
        results: part.len(),
        live: part.iter().filter(|r| r.live).count(),
        from: part.first().map(|r| r.day.clone()).unwrap_or_default(),
        to: last.map(|r| r.day.clone()).unwrap_or_default(),
        version: last.map(|r| r.version.clone()).unwrap_or_default(),
        middle: reference.map(|u| u.middle()),
        line: None,
        floor: None,
        under_floor: false,
        state: "few",
    };
    if out.n < b.least {
        return out;
    }
    let Some(v) = measure(part, b).filter(|v| v.is_finite()).map(r6) else { return out };
    out.value = Some(v);
    let reference = reference.or_else(|| {
        let earlier = &rows[..rows.len() - part.len()];
        if b.own { usual(earlier, b) } else { None }
    });
    out.middle = reference.map(|u| u.middle());
    let Some(u) = reference else {
        out.state = "no_reference";
        return out;
    };
    let (line, floor) = u.lines(days_of(part));
    (out.line, out.floor) = (Some(line), Some(floor));
    out.under_floor = v < floor;
    out.state = if out.under_floor && before {
        "drifted"
    } else if v < line {
        "watch"
    } else {
        "steady"
    };
    out
}

/// A model's state from those of its main benchmarks: the worst that can be told.
pub fn overall<'a>(states: impl IntoIterator<Item = &'a str>) -> &'static str {
    let have: Vec<&str> = states.into_iter().collect();
    ["drifted", "watch", "steady", "no_reference", "few"].into_iter().find(|s| have.contains(s)).unwrap_or("none")
}

#[cfg(test)]
mod unit {
    use super::*;

    fn row(day: usize, value: f64, actual: f64) -> Row {
        Row { id: day as i64, day: format!("2026-{:02}-{:02}", 1 + day / 28, 1 + day % 28), value, actual, baseline: 0.0, target: "x".into(), ..Default::default() }
    }
    fn bench(metric: Metric) -> Bench {
        Bench { metric, group: String::new(), window: 10, results: false, least: 5, own: false }
    }

    #[test]
    fn it_drifts_only_at_the_second_check_under_the_floor() {
        let rows: Vec<Row> = (0..40).map(|i| row(i, 1.0, -0.5)).collect();
        let u = Some(Usual::Stretches { middle: 0.4, line: 0.1, floor: 0.0 });
        let b = bench(Metric::MeanR);
        assert_eq!(check(&rows, &b, u, false).state, "watch");
        assert_eq!(check(&rows, &b, u, true).state, "drifted");
        let good: Vec<Row> = (0..40).map(|i| row(i, 1.0, 0.5)).collect();
        assert_eq!(check(&good, &b, u, true).state, "steady");
        assert_eq!(check(&rows[..3], &b, u, true).state, "few");
        assert_eq!(check(&rows, &b, None, true).state, "no_reference");
    }

    #[test]
    fn live_rows_and_the_current_version_come_first() {
        let mut a = row(1, 1.0, 1.0);
        a.version = "old".into();
        let mut b = row(1, 2.0, 1.0);
        (b.id, b.version) = (5, "new".into());
        let mut c = b.clone();
        (c.id, c.live, c.value) = (6, true, 3.0);
        let got = usable(vec![a, b, c]);
        assert_eq!(got.iter().map(|r| r.value).collect::<Vec<_>>(), [3.0]);
    }

    #[test]
    fn one_trade_in_many_books_counts_once() {
        let mut a = row(1, 0.3, 1.0);
        (a.target, a.made_at, a.label) = ("trade_r".into(), "2026-01-02T15:20:10+05:30".into(), "Sell option".into());
        let mut b = a.clone();
        (b.id, b.made_at) = (2, "2026-01-02T15:20:40+05:30".into());
        assert_eq!(usable(vec![a, b]).len(), 1);
    }

    #[test]
    fn the_worst_state_that_can_be_told_stands() {
        assert_eq!(overall(["steady", "watch", "few"]), "watch");
        assert_eq!(overall(["few", "steady"]), "steady");
        assert_eq!(overall([]), "none");
    }
}
