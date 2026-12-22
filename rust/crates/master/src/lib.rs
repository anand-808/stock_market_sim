//! The master trade manager's model and limits (python/optionselling/master_manager.py), standard library only.
//!
//! It watches every open trade and says what it would do: hold, tighten the stop, bring the target closer, let a winner
//! run with a stop that locks profit, or close. In watch-only mode nothing it says reaches a trade: this crate has no
//! way to change one, it only returns an [`Advice`].
//!
//! Prices come from the caller ([`Price`]: the desk's option estimator), so the inputs are the ones the model was
//! trained on. Nothing here panics on bad data: a missing input is NaN, which the trees know how to read, and a model
//! file that does not parse is an error.

use std::fmt::Write as _;

pub mod watch;

pub const BARS: usize = 75;
pub const N_FEATURES: usize = 34;
pub const N_WORLD: usize = 21;
pub const WORLD_LABELS: [&str; 4] = ["next_up1", "next_dn1", "week_up2", "week_dn2"];
pub const HEADS: [&str; 3] = ["tail", "stop", "goal"];
pub const YEAR_DAYS: f64 = 252.0;
/// % change of the VIX per % of overnight gap, down and up (manage_lab.Gaps).
const IV_DOWN: f64 = -3.6;
const IV_UP: f64 = -2.5;

// ---- trees ---------------------------------------------------------------------------------------------------

#[derive(Clone, Debug, Default)]
struct Node {
    /// -1 at a leaf
    feat: i32,
    /// the split, or the leaf's value
    x: f64,
    nan_left: bool,
    left: u32,
    right: u32,
}

#[derive(Clone, Debug, Default)]
pub struct Forest {
    base: f64,
    trees: Vec<Vec<Node>>,
}

impl Forest {
    pub fn predict(&self, x: &[f64]) -> f64 {
        self.base
            + self
                .trees
                .iter()
                .map(|t| {
                    let mut i = 0usize;
                    // a tree is at most 64 levels deep: a damaged file cannot loop for ever
                    for _ in 0..64 {
                        let Some(n) = t.get(i) else { return 0.0 };
                        if n.feat < 0 {
                            return n.x;
                        }
                        let v = x.get(n.feat as usize).copied().unwrap_or(f64::NAN);
                        let left = if v.is_finite() { v <= n.x } else { n.nan_left };
                        i = if left { n.left } else { n.right } as usize;
                    }
                    0.0
                })
                .sum::<f64>()
    }

    pub fn size(&self) -> usize {
        self.trees.iter().map(|t| t.len()).sum()
    }
}

/// When each action is taken: a chance above it (below it for `goal_nearer`). None: never.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Rules {
    pub tail_exit: Option<f64>,
    pub tail_night: Option<f64>,
    pub stop_tighten: Option<f64>,
    pub goal_nearer: Option<f64>,
    pub goal_run: Option<f64>,
}

#[derive(Clone, Debug, Default)]
pub struct Model {
    pub made: String,
    pub rules: Rules,
    world: Vec<Forest>,
    heads: Vec<Forest>,
}

impl Model {
    /// The text file written by `master_manager.save_text`: one line per rule, forest and tree.
    pub fn parse(text: &str) -> Result<Model, String> {
        let mut m = Model::default();
        let mut lines = text.lines().enumerate();
        match lines.next() {
            Some((_, "master_manager 1")) => {}
            _ => return Err("not a master manager model".into()),
        }
        for (n, line) in lines {
            let bad = |what: &str| format!("line {}: {what}", n + 1);
            let (word, rest) = line.split_once(' ').unwrap_or((line, ""));
            match word {
                "made" => m.made = rest.to_string(),
                "features" if rest != N_FEATURES.to_string() => return Err(bad("another number of inputs")),
                "features" | "" | "#" => {}
                "rule" => {
                    let (k, v) = rest.split_once(' ').ok_or_else(|| bad("rule"))?;
                    let v = Some(v.parse::<f64>().map_err(|_| bad("rule"))?);
                    match k {
                        "tail_exit" => m.rules.tail_exit = v,
                        "tail_night" => m.rules.tail_night = v,
                        "stop_tighten" => m.rules.stop_tighten = v,
                        "goal_nearer" => m.rules.goal_nearer = v,
                        "goal_run" => m.rules.goal_run = v,
                        _ => return Err(bad("unknown rule")),
                    }
                }
                "world" | "head" => {
                    let base = rest.rsplit(' ').next().and_then(|v| v.parse().ok()).ok_or_else(|| bad("forest"))?;
                    let f = Forest { base, trees: vec![] };
                    if word == "world" { m.world.push(f) } else { m.heads.push(f) }
                }
                "t" => {
                    let mut tree = vec![];
                    for node in rest.split(' ') {
                        let p: Vec<&str> = node.split(',').collect();
                        let num = |i: usize| p.get(i).and_then(|v| v.parse::<f64>().ok()).ok_or_else(|| bad("node"));
                        tree.push(if p.len() == 1 {
                            Node { feat: -1, x: num(0)?, ..Node::default() }
                        } else {
                            Node { feat: num(0)? as i32, x: num(1)?, nan_left: num(2)? > 0.0, left: num(3)? as u32, right: num(4)? as u32 }
                        });
                    }
                    let to = if m.heads.is_empty() { m.world.last_mut() } else { m.heads.last_mut() };
                    to.ok_or_else(|| bad("a tree before its forest"))?.trees.push(tree);
                }
                _ => return Err(bad("unknown line")),
            }
        }
        if m.world.len() != WORLD_LABELS.len() || m.heads.len() != HEADS.len() {
            return Err(format!("{} world and {} trade forests", m.world.len(), m.heads.len()));
        }
        Ok(m)
    }

    pub fn world(&self, x: &[f64; N_WORLD]) -> [f64; 4] {
        std::array::from_fn(|i| self.world[i].predict(x))
    }

    /// (tail, stop within 30 minutes, target reached)
    pub fn chances(&self, x: &[f64; N_FEATURES]) -> [f64; 3] {
        std::array::from_fn(|i| self.heads[i].predict(x))
    }

    pub fn size(&self) -> usize {
        self.world.iter().chain(&self.heads).map(Forest::size).sum()
    }
}

// ---- stage 1: the last 60 daily bars -------------------------------------------------------------------------

fn mean(x: &[f64]) -> f64 {
    x.iter().sum::<f64>() / x.len() as f64
}

fn top(x: &[f64]) -> f64 {
    x.iter().copied().fold(f64::NEG_INFINITY, f64::max)
}

fn low(x: &[f64]) -> f64 {
    x.iter().copied().fold(f64::INFINITY, f64::min)
}

/// One finished daily bar: open, high, low, close.
pub type Day = [f64; 4];

/// The world model's inputs from daily bars, oldest first, the last one the latest finished session. None under 62 bars.
pub fn world_inputs(d: &[Day]) -> Option<[f64; N_WORLD]> {
    let n = d.len();
    if n < 62 {
        return None;
    }
    let c = |i: usize| d[i][3];
    let tr = |i: usize| (d[i][1] - d[i][2]).max((d[i][1] - c(i - 1)).abs()).max((d[i][2] - c(i - 1)).abs()) / c(i);
    let r = |i: usize| (c(i) / c(i - 1)).ln();
    let e = n - 1;
    let last = |k: usize, f: &dyn Fn(usize) -> f64| (e + 1 - k..=e).map(f).collect::<Vec<f64>>();
    let a20 = mean(&last(20, &tr));
    let ret = |k: usize| (c(e).ln() - c(e - k).ln()) / (a20 * (k as f64).sqrt());
    let sq = |i: usize| r(i) * r(i);
    let sd = |k: usize| mean(&last(k, &sq)).sqrt();
    let (o, h, l) = (d[e][0], d[e][1], d[e][2]);
    let mut streak = 0.0f64;
    let sign = |x: f64| if x > 0.0 { 1.0 } else if x < 0.0 { -1.0 } else { 0.0 };
    let s = sign(r(e));
    let mut i = e;
    while i >= 1 && sign(r(i)) == s && streak.abs() < 8.0 {
        streak += s;
        i -= 1;
    }
    let down: f64 = last(20, &|i| if r(i) < 0.0 { sq(i) } else { 0.0 }).iter().sum();
    let all: f64 = last(20, &sq).iter().sum();
    let hi = |k: usize| top(&last(k, &|i| d[i][1]));
    let lo = |k: usize| low(&last(k, &|i| d[i][2]));
    Some([
        ret(1), ret(2), ret(5), ret(10), ret(20), ret(60),
        tr(e) / a20, mean(&last(5, &tr)) / a20, a20 / mean(&last(60, &tr)),
        sd(5) / sd(20), sd(20) / sd(60), (o / c(e - 1)).ln() / a20, if h > l { (c(e) - l) / (h - l) } else { f64::NAN },
        (hi(20) - c(e)) / c(e) / a20, (c(e) - lo(20)) / c(e) / a20, (hi(60) - c(e)) / c(e) / a20, (c(e) - lo(60)) / c(e) / a20,
        down / all, low(&last(20, &r)) / a20, top(&last(20, &r)) / a20, streak,
    ])
}

// ---- stage 2: an open trade ----------------------------------------------------------------------------------

/// What the desk's option estimator gives: the premium at (Nifty, strike, trading years left, VIX, call), its IV times `scale`.
pub trait Price {
    fn price(&self, spot: f64, strike: f64, tau: f64, vix: f64, call: bool, scale: f64) -> f64;
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Leg {
    /// signed options (lots x lot size)
    pub q: f64,
    pub call: bool,
    pub strike: f64,
    /// what the estimator's IV is multiplied by so the leg started at the premium it was opened at
    pub scale: f64,
}

/// A finished five-minute bar: high, low, close.
pub type Bar = [f64; 3];

/// An open trade as it stands at the close of a five-minute bar.
#[derive(Clone, Debug)]
pub struct State<'a> {
    /// five-minute bars, oldest first, today's last: at least 75, the last one just finished
    pub bars: &'a [Bar],
    /// today's bars so far, less one (0 at 09:20, 72 at 15:20)
    pub bar: usize,
    pub day_open: f64,
    pub prev_close: f64,
    /// the average of the last 14 finished days' true ranges, in points
    pub atr: f64,
    pub vix: f64,
    pub vix_at_open: f64,
    pub vix_at_entry: f64,
    /// sessions after today to the expiry
    pub sessions_left: f64,
    /// a weekend or a holiday comes before the next session
    pub break_ahead: bool,
    /// trading years to the expiry now
    pub tau: f64,
    /// share of a trading day in the gap before its open
    pub overnight: f64,
    pub legs: &'a [Leg],
    /// rupees
    pub pnl: f64,
    pub best: f64,
    pub worst: f64,
    pub risk: f64,
    /// the stop and the target on the P and L, rupees
    pub floor: f64,
    pub goal: f64,
    /// sessions since the entry's day
    pub held: f64,
    pub sold: bool,
    /// past overnight gaps (log), already rescaled to today's VIX, of nights like the next one
    pub gaps: &'a [f64],
    /// the world model's chances from the last finished session
    pub world: [f64; 4],
}

impl State<'_> {
    fn spot(&self) -> f64 {
        self.bars.last().map_or(f64::NAN, |b| b[2])
    }

    /// Change in the value of the legs if Nifty moved by `mv` (log), the VIX by `iv` times, `later` trading years on.
    fn shock(&self, p: &dyn Price, mv: f64, iv: f64, later: f64) -> f64 {
        let u = self.spot();
        self.legs
            .iter()
            .map(|g| {
                g.q * (p.price(u * mv.exp(), g.strike, (self.tau - later).max(1e-7), self.vix * iv, g.call, g.scale)
                    - p.price(u, g.strike, self.tau, self.vix, g.call, g.scale))
            })
            .sum()
    }

    /// Average loss in the worst 5% of overnight gaps, in R (0 with too few nights, or on the last day).
    pub fn night_tail(&self, p: &dyn Price) -> f64 {
        if self.sessions_left < 1.0 || self.gaps.len() < 40 {
            return 0.0;
        }
        let mut x: Vec<f64> = self
            .gaps
            .iter()
            .map(|&g| self.shock(p, g, (if g < 0.0 { IV_DOWN } else { IV_UP } * g).exp(), self.overnight / YEAR_DAYS))
            .collect();
        x.sort_by(f64::total_cmp);
        let k = ((0.05 * x.len() as f64).round_ties_even() as usize).max(1);
        -mean(&x[..k]) / self.risk
    }

    /// The model's inputs (master_manager.inputs). None when there are too few bars or the trade has no risk.
    pub fn inputs(&self, p: &dyn Price) -> Option<[f64; N_FEATURES]> {
        let n = self.bars.len();
        if n < BARS || self.bar >= BARS || self.bar >= n || !(self.risk > 0.0) {
            return None;
        }
        let i = n - 1;
        let c = self.spot();
        let atr = if self.atr.is_finite() && self.atr > 0.0 { self.atr } else { c * 0.01 };
        let sd = self.vix / 100.0 / YEAR_DAYS.sqrt();
        let mv = [-2.0 * sd, -sd, sd, 2.0 * sd].map(|m| self.shock(p, m, 1.0, 0.0) / self.risk);
        let side = if mv[1] < mv[2] { -1.0 } else { 1.0 };
        let back = |k: usize| (c - self.bars[i.saturating_sub(k)][2]) / (atr * (k as f64 / BARS as f64).sqrt()) * side;
        let today = &self.bars[i - self.bar..];
        let hi = today.iter().map(|b| b[0]).fold(f64::NEG_INFINITY, f64::max);
        let lo = today.iter().map(|b| b[1]).fold(f64::INFINITY, f64::min);
        let in_day = if hi > lo { if side > 0.0 { (c - lo) / (hi - lo) } else { (hi - c) / (hi - lo) } } else { 0.5 };
        let range = |k: usize| {
            let b = &self.bars[n.saturating_sub(k)..];
            b.iter().map(|x| x[0] - x[1]).sum::<f64>() / b.len() as f64
        };
        let decay = self.shock(p, 0.0, 1.0, (1.0 / YEAR_DAYS).min(self.tau * 0.9)) / self.risk;
        let r = self.risk;
        let left = self.sessions_left;
        let f = |b: bool| if b { 1.0 } else { 0.0 };
        Some([
            back(3), back(6), back(12), back(24), back(60), back(12).abs(),
            (hi - lo) / atr, (self.day_open - self.prev_close) / atr * side, in_day, range(12) / range(75).max(1e-9),
            self.vix, self.vix / self.vix_at_entry - 1.0, self.vix / self.vix_at_open - 1.0, atr / c / sd,
            self.bar as f64, left, f(self.break_ahead && left > 0.0),
            self.pnl / r, self.best.max(self.pnl) / r, self.worst.min(self.pnl) / r, self.held,
            (self.pnl - self.floor) / r, (self.goal - self.pnl) / r, f(self.floor >= 0.0), f(self.sold),
            mv[1].min(mv[2]), mv[0].min(mv[3]), (mv[1] - mv[2]).abs(), decay, self.night_tail(p),
            self.world[0], self.world[1], self.world[2], self.world[3],
        ])
    }
}

// ---- the policy ----------------------------------------------------------------------------------------------

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Act {
    Hold,
    /// close at the next price
    Exit,
    /// close before the night
    ExitForTheNight,
    /// the stop up to this P and L (rupees); never down
    Stop(f64),
    /// the target down to this P and L (rupees); never up
    Target(f64),
    /// the target one risk further out, with the stop at this P and L, which locks a profit
    Run(f64),
}

#[derive(Clone, Debug, PartialEq)]
pub struct Advice {
    pub act: Act,
    /// tail, stop within 30 minutes, target
    pub chances: [f64; 3],
}

/// What to do with the chances. `night`: the 15:20 look at a trade that stays open overnight.
/// Same function as master_manager.decide; the limits (a stop only up, a target only down unless a profit is locked)
/// are checked again in [`allowed`].
pub fn decide(p: [f64; 3], rules: &Rules, pnl: f64, floor: f64, goal: f64, risk: f64, night: bool) -> Act {
    let [tail, stop, reach] = p;
    let (r, lo, hi) = (pnl / risk, floor / risk, goal / risk);
    let over = |x: f64, line: Option<f64>| line.is_some_and(|l| x > l);
    if over(tail, rules.tail_exit) {
        return Act::Exit;
    }
    if night && over(tail, rules.tail_night) {
        return Act::ExitForTheNight;
    }
    if over(reach, rules.goal_run) && r >= 1.0 && hi - r < 0.5 && r - 0.5 > lo {
        return Act::Run((r - 0.5) * risk);
    }
    if over(stop, rules.stop_tighten) {
        let new = if r > 0.25 { 0.0 } else if lo < 0.0 { lo / 2.0 } else { lo };
        if new > lo + 1e-9 && new < r - 0.05 {
            return Act::Stop(new * risk);
        }
    }
    if rules.goal_nearer.is_some_and(|l| reach < l) && r > 0.25 && hi > r + 0.25 {
        return Act::Target((r + 0.25) * risk);
    }
    Act::Hold
}

/// The limits outside the model: an action that would widen a stop, move a target out without locking a profit, or that
/// is not a number, is turned into a hold.
pub fn allowed(act: Act, floor: f64, goal: f64) -> Act {
    match act {
        Act::Stop(x) if !(x > floor) => Act::Hold,
        Act::Target(x) if !(x < goal && x > floor) => Act::Hold,
        Act::Run(x) if !(x > floor && x > 0.0) => Act::Hold,
        a => a,
    }
}

impl Model {
    /// The advice for one open trade, or None when it cannot be worked out.
    pub fn advise(&self, s: &State, p: &dyn Price, night: bool) -> Option<Advice> {
        let x = s.inputs(p)?;
        let chances = self.chances(&x);
        if chances.iter().any(|c| !c.is_finite()) {
            return None;
        }
        let act = allowed(decide(chances, &self.rules, s.pnl, s.floor, s.goal, s.risk, night), s.floor, s.goal);
        Some(Advice { act, chances })
    }
}

impl Advice {
    /// One plain sentence for the log and the page.
    pub fn text(&self) -> String {
        let [t, s, g] = self.chances.map(|x| (x.clamp(0.0, 1.0) * 100.0).round());
        let mut out = match self.act {
            Act::Hold => "Hold".to_string(),
            Act::Exit => "Close now".to_string(),
            Act::ExitForTheNight => "Close before the night".to_string(),
            Act::Stop(x) => format!("Move the stop to a P and L of Rs {x:.0}"),
            Act::Target(x) => format!("Bring the target to a P and L of Rs {x:.0}"),
            Act::Run(x) => format!("Let it run, with the stop at a profit of Rs {x:.0}"),
        };
        let _ = write!(out, ". Chance of a loss past twice the risk {t}%, of the stop within 30 minutes {s}%, of the target {g}%.");
        out
    }
}

#[cfg(test)]
mod tests;
