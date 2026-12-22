//! Watch-only mode: looks at every open multi-day trade once per finished five-minute bar and appends what the manager
//! would do to its own text file. Nothing here can reach a trade: it is given copies and returns nothing to the trader.
//!
//! The file is one line per look, tab separated, so a crash loses at most the last line:
//! `look  trade  book  minute  pnl  floor  goal  risk  tail  stop  target  action  level` and, once a trade has closed,
//! `end  trade  book  minute  net  risk  reason`. About 90 bytes a look.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::fmt::Write as _;
use std::io::Write as _;
use std::path::{Path, PathBuf};

use crate::{world_inputs, Act, Bar, Day, Leg, Model, Price, State, BARS};

/// 09:15, minutes after midnight
const OPEN: i64 = 9 * 60 + 15;
/// the bar that ends at 15:20: the look before a night
const NIGHT: usize = 72;
/// the last bar anything can be done after (nothing after 15:25)
const LAST: usize = 73;
/// nights the overnight-gap history goes back
const NIGHTS: usize = 1250;

/// One minute: its start (minutes since 1970, IST), open, high, low, close.
pub type Minute = (i64, f64, f64, f64, f64);

/// A finished session from the daily bars.
#[derive(Clone, Copy, Debug)]
pub struct Session {
    /// days since 1970
    pub day: i64,
    pub bar: Day,
    /// India VIX at the close; NaN when not known
    pub vix: f64,
}

#[derive(Clone, Copy, Debug)]
pub struct OpenLeg {
    /// signed options (lots x lot size)
    pub q: f64,
    pub call: bool,
    pub strike: f64,
    /// the premium it was opened at
    pub entry: f64,
}

/// An open trade, copied from the desk's own row.
#[derive(Clone, Debug)]
pub struct Open {
    pub id: i64,
    pub book: String,
    pub legs: Vec<OpenLeg>,
    /// minutes since 1970, IST
    pub entry: i64,
    pub spot_in: f64,
    pub vix_in: f64,
    /// trading years to the expiry at the entry, and now
    pub tau_in: f64,
    pub tau: f64,
    /// sessions after today up to the expiry
    pub sessions_left: f64,
    /// rupees: P and L now, best, worst, planned risk, the stop and the target on the P and L
    pub pnl: f64,
    pub best: f64,
    pub worst: f64,
    pub risk: f64,
    pub floor: f64,
    pub goal: f64,
}

/// A trade that has closed.
#[derive(Clone, Debug)]
pub struct Closed {
    pub id: i64,
    pub book: String,
    pub minute: i64,
    pub net: f64,
    pub risk: f64,
    pub reason: String,
}

/// What the desk knows at this minute.
pub struct Now<'a> {
    /// minutes since 1970, IST
    pub minute: i64,
    /// Nifty and India VIX minutes, oldest first, at least the last two sessions
    pub nifty: &'a [Minute],
    pub vix: &'a [Minute],
    /// finished sessions, oldest first (not today)
    pub sessions: &'a [Session],
    /// a weekend or a holiday follows today
    pub break_ahead: bool,
    /// share of a trading day in the gap before its open (the estimator's clock)
    pub overnight: f64,
}

/// Five-minute bars of the regular session, finished by `now`: (day, bar 0 to 74, open, high, low, close).
fn five(m: &[Minute], now: i64) -> Vec<(i64, usize, [f64; 4])> {
    let mut out: Vec<(i64, usize, [f64; 4])> = vec![];
    for &(ts, o, h, l, c) in m {
        let (day, at) = (ts.div_euclid(1440), ts.rem_euclid(1440) - OPEN);
        if !(0..BARS as i64 * 5).contains(&at) || !(o > 0.0 && h > 0.0 && l > 0.0 && c > 0.0) {
            continue;
        }
        let b = (at / 5) as usize;
        if day * 1440 + OPEN + (b as i64 + 1) * 5 > now {
            break;
        }
        match out.last_mut() {
            Some((d, k, x)) if *d == day && *k == b => {
                x[1] = x[1].max(h);
                x[2] = x[2].min(l);
                x[3] = c;
            }
            _ => out.push((day, b, [o, h, l, c])),
        }
    }
    out
}

/// What the estimator's IV must be multiplied by for the leg to be worth the premium it was opened at, between 0.4 and
/// 2.5; 1 when no IV fits (manage_lab.Pricer.scale_for).
pub fn scale_for(p: &dyn Price, g: &OpenLeg, spot: f64, tau: f64, vix: f64) -> f64 {
    let at = |s: f64| p.price(spot, g.strike, tau, vix, g.call, s);
    let (mut lo, mut hi) = (0.01, 25.0);
    if !(g.entry > at(lo) && g.entry < at(hi)) {
        return 1.0;
    }
    for _ in 0..50 {
        let mid = 0.5 * (lo + hi);
        if at(mid) < g.entry { lo = mid } else { hi = mid }
    }
    (0.5 * (lo + hi)).clamp(0.4, 2.5)
}

/// The overnight gaps before today, rescaled to `vix`, of nights with (or without) a break like the next one.
fn gaps(s: &[Session], vix: f64, long: bool) -> Vec<f64> {
    let s = &s[s.len().saturating_sub(NIGHTS + 1)..];
    s.windows(2)
        .filter(|w| (w[1].day - w[0].day > 1) == long && w[0].vix > 0.0 && w[0].bar[3] > 0.0 && w[1].bar[0] > 0.0)
        .map(|w| (w[1].bar[0] / w[0].bar[3]).ln() * vix / w[0].vix)
        .collect()
}

/// The average true range of the last 14 finished sessions, in points.
fn atr(s: &[Session]) -> f64 {
    let n = s.len();
    if n < 15 {
        return f64::NAN;
    }
    let tr = |i: usize| {
        let (b, c) = (s[i].bar, s[i - 1].bar[3]);
        (b[1] - b[2]).max((b[1] - c).abs()).max((b[2] - c).abs())
    };
    (n - 14..n).map(tr).sum::<f64>() / 14.0
}

/// One look at one trade.
#[derive(Clone, Debug, PartialEq)]
pub struct Look {
    pub trade: i64,
    pub book: String,
    pub minute: i64,
    pub pnl: f64,
    pub floor: f64,
    pub goal: f64,
    pub risk: f64,
    pub chances: [f64; 3],
    pub act: Act,
}

fn act_text(a: Act) -> (&'static str, f64) {
    match a {
        Act::Hold => ("hold", 0.0),
        Act::Exit => ("exit", 0.0),
        Act::ExitForTheNight => ("night", 0.0),
        Act::Stop(x) => ("stop", x),
        Act::Target(x) => ("target", x),
        Act::Run(x) => ("run", x),
    }
}

fn act_of(k: &str, x: f64) -> Option<Act> {
    Some(match k {
        "hold" => Act::Hold,
        "exit" => Act::Exit,
        "night" => Act::ExitForTheNight,
        "stop" => Act::Stop(x),
        "target" => Act::Target(x),
        "run" => Act::Run(x),
        _ => return None,
    })
}

/// Text that cannot break a line of the file.
fn clean(s: &str) -> String {
    s.chars().map(|c| if c.is_control() { ' ' } else { c }).take(60).collect()
}

/// The manager in watch-only mode.
pub struct Watch {
    model: Model,
    path: PathBuf,
    /// the last finished bar looked at
    seen: i64,
    /// trades with a look and no end yet
    pending: HashSet<i64>,
    /// the opening IV scales, by trade
    scales: HashMap<i64, Vec<f64>>,
    world: Option<(i64, [f64; 4])>,
}

impl Watch {
    /// Reads the file (when there is one) so a restart neither repeats a look nor forgets an open trade.
    pub fn open(model: Model, path: &Path) -> Watch {
        let log = Log::read(path);
        Watch {
            model,
            path: path.to_path_buf(),
            seen: log.looks.values().flatten().map(|l| l.minute).max().unwrap_or(i64::MIN),
            pending: log.looks.keys().filter(|k| !log.ends.contains_key(k)).copied().collect(),
            scales: HashMap::new(),
            world: None,
        }
    }

    /// True when a five-minute bar has finished that no look was taken at: the caller can skip the rest otherwise.
    pub fn due(&self, minute: i64) -> bool {
        bar_end(minute).is_some_and(|e| e > self.seen)
    }

    /// Trades that have looks and have not been marked closed: the caller passes the ones that did close to [`Watch::ends`].
    pub fn waiting(&self) -> Vec<i64> {
        self.pending.iter().copied().collect()
    }

    /// Looks at every open trade once per finished five-minute bar. Returns what it wrote.
    pub fn look(&mut self, now: &Now, open: &[Open], p: &dyn Price) -> Result<Vec<Look>, String> {
        let Some(end) = bar_end(now.minute).filter(|e| *e > self.seen) else { return Ok(vec![]) };
        let (nifty, vix) = (five(now.nifty, end), five(now.vix, end));
        let (Some(&(day, bar, _)), Some(&(vday, _, v))) = (nifty.last(), vix.last()) else { return Ok(vec![]) };
        // the newest bar must be the one that just finished; a feed that is behind gives no advice
        if day * 1440 + OPEN + (bar as i64 + 1) * 5 != end || vday != day || bar > LAST {
            return Ok(vec![]);
        }
        // its last minute may still be on its way: wait one more minute for it
        if now.nifty.last().is_some_and(|m| m.0 < end - 1) && now.minute < end + 1 {
            return Ok(vec![]);
        }
        let first = nifty.iter().rposition(|b| b.0 != day).map_or(0, |i| i + 1);
        let vix_open = vix.iter().find(|b| b.0 == day).map_or(f64::NAN, |b| b.2[0]);
        let bars: Vec<Bar> = nifty.iter().map(|b| [b.2[1], b.2[2], b.2[3]]).collect();
        let sessions = &now.sessions[..now.sessions.partition_point(|s| s.day < day)];
        let Some(last) = sessions.last() else { return Ok(vec![]) };
        let world = match self.world {
            Some((d, w)) if d == last.day => w,
            _ => {
                let days: Vec<Day> = sessions[sessions.len().saturating_sub(80)..].iter().map(|s| s.bar).collect();
                let w = world_inputs(&days).map_or([f64::NAN; 4], |x| self.model.world(&x));
                self.world = Some((last.day, w));
                w
            }
        };
        let g = gaps(sessions, v[3], now.break_ahead);
        let mut out = vec![];
        for t in open.iter().filter(|t| t.entry < end && !t.legs.is_empty()) {
            let scales = self
                .scales
                .entry(t.id)
                .or_insert_with(|| t.legs.iter().map(|l| scale_for(p, l, t.spot_in, t.tau_in, t.vix_in)).collect());
            let legs: Vec<Leg> =
                t.legs.iter().zip(scales.iter()).map(|(l, s)| Leg { q: l.q, call: l.call, strike: l.strike, scale: *s }).collect();
            let entry_day = t.entry.div_euclid(1440);
            let state = State {
                bars: &bars,
                bar,
                day_open: nifty[first].2[0],
                prev_close: last.bar[3],
                atr: atr(sessions),
                vix: v[3],
                vix_at_open: vix_open,
                vix_at_entry: t.vix_in,
                sessions_left: t.sessions_left,
                break_ahead: now.break_ahead,
                tau: t.tau,
                overnight: now.overnight,
                legs: &legs,
                pnl: t.pnl,
                best: t.best,
                worst: t.worst,
                risk: t.risk,
                floor: t.floor,
                goal: t.goal,
                held: sessions.iter().filter(|s| s.day > entry_day).count() as f64 + if entry_day < day { 1.0 } else { 0.0 },
                sold: t.legs.iter().map(|l| l.q * l.entry).sum::<f64>() < 0.0,
                gaps: &g,
                world,
            };
            let night = bar == NIGHT && t.sessions_left > 0.0;
            if let Some(a) = self.model.advise(&state, p, night) {
                // every bar is written down (the P and L path is what the actions are judged on), but it acts only when it
                // was tested to act: each half hour from 09:45 and at 15:20
                let act = if (bar + 1) % 6 == 0 || bar == NIGHT { a.act } else { Act::Hold };
                out.push(Look {
                    trade: t.id, book: clean(&t.book), minute: end, pnl: t.pnl, floor: t.floor, goal: t.goal, risk: t.risk,
                    chances: a.chances, act,
                });
            }
        }
        self.seen = end;
        let mut text = String::new();
        for l in &out {
            let (k, x) = act_text(l.act);
            let [a, b, c] = l.chances;
            let _ = writeln!(
                text,
                "look\t{}\t{}\t{}\t{:.0}\t{:.0}\t{:.0}\t{:.0}\t{a:.4}\t{b:.4}\t{c:.4}\t{k}\t{x:.0}",
                l.trade, l.book, l.minute, l.pnl, l.floor, l.goal, l.risk
            );
            self.pending.insert(l.trade);
        }
        self.append(&text)?;
        Ok(out)
    }

    /// Marks trades as closed (only the ones it had looked at).
    pub fn ends(&mut self, closed: &[Closed]) -> Result<(), String> {
        let mut text = String::new();
        for c in closed {
            if self.pending.remove(&c.id) {
                self.scales.remove(&c.id);
                let _ = writeln!(text, "end\t{}\t{}\t{}\t{:.0}\t{:.0}\t{}", c.id, clean(&c.book), c.minute, c.net, c.risk, clean(&c.reason));
            }
        }
        self.append(&text)
    }

    fn append(&self, text: &str) -> Result<(), String> {
        if text.is_empty() {
            return Ok(());
        }
        let go = || -> std::io::Result<()> {
            if let Some(d) = self.path.parent() {
                std::fs::create_dir_all(d)?;
            }
            std::fs::OpenOptions::new().create(true).append(true).open(&self.path)?.write_all(text.as_bytes())
        };
        go().map_err(|e| format!("{}: {e}", self.path.display()))
    }
}

/// The end of the last five-minute bar finished by `minute` in the same session, or None before the first and after hours.
fn bar_end(minute: i64) -> Option<i64> {
    let at = minute.rem_euclid(1440) - OPEN;
    (5..=BARS as i64 * 5 + 5).contains(&at).then(|| minute.div_euclid(1440) * 1440 + OPEN + (at / 5).min(BARS as i64) * 5)
}

// ---- the record ----------------------------------------------------------------------------------------------

#[derive(Clone, Debug, Default)]
pub struct Log {
    pub looks: BTreeMap<i64, Vec<Look>>,
    pub ends: BTreeMap<i64, Closed>,
}

/// How a closed trade went, and how it would have gone with the manager's actions.
#[derive(Clone, Debug, PartialEq)]
pub struct Outcome {
    pub trade: i64,
    pub book: String,
    pub minute: i64,
    pub today_r: f64,
    pub manager_r: f64,
    /// the first action it would have taken, "" when it held to the end
    pub first: &'static str,
}

impl Log {
    /// Lines that do not parse (a line cut by a power loss) are skipped.
    pub fn read(path: &Path) -> Log {
        std::fs::read(path).map_or_else(|_| Log::default(), |b| Log::parse(&String::from_utf8_lossy(&b)))
    }

    pub fn parse(text: &str) -> Log {
        let mut log = Log::default();
        for line in text.lines() {
            let p: Vec<&str> = line.split('\t').collect();
            let f = |i: usize| p.get(i).and_then(|v| v.parse::<f64>().ok());
            let n = |i: usize| p.get(i).and_then(|v| v.parse::<i64>().ok());
            let look = || -> Option<Look> {
                Some(Look {
                    trade: n(1)?, book: p[2].into(), minute: n(3)?, pnl: f(4)?, floor: f(5)?, goal: f(6)?, risk: f(7)?,
                    chances: [f(8)?, f(9)?, f(10)?], act: act_of(p.get(11)?, f(12)?)?,
                })
            };
            let end = || -> Option<Closed> {
                Some(Closed { id: n(1)?, book: p[2].into(), minute: n(3)?, net: f(4)?, risk: f(5)?, reason: p.get(6)?.to_string() })
            };
            match p[0] {
                "look" if p.len() == 13 => {
                    if let Some(l) = look() {
                        log.looks.entry(l.trade).or_default().push(l);
                    }
                }
                "end" if p.len() == 7 => {
                    if let Some(e) = end() {
                        log.ends.insert(e.id, e);
                    }
                }
                _ => {}
            }
        }
        log
    }

    /// Every closed trade with looks: its own result against the same trade with the manager's actions, worked out on the
    /// P and L seen at each look. An action takes effect at the next look, so its price is not the one it was decided on.
    pub fn outcomes(&self) -> Vec<Outcome> {
        self.ends
            .values()
            .filter_map(|e| {
                let looks = self.looks.get(&e.id)?;
                let risk = if e.risk > 0.0 { e.risk } else { return None };
                let mut looks: Vec<&Look> = looks.iter().collect();
                looks.sort_by_key(|l| l.minute);
                // what the trade cost beyond its P and L marks: charged to both sides alike
                let cost = looks.last().map_or(0.0, |l| (l.pnl - e.net).clamp(0.0, 0.5 * risk));
                let (mut stop, mut target) = (f64::NEG_INFINITY, f64::INFINITY);
                let (mut out, mut leave, mut first) = (None, false, "");
                for l in looks {
                    if leave || l.pnl <= stop || l.pnl >= target {
                        out = Some(l.pnl - cost);
                        break;
                    }
                    if l.act != Act::Hold && first.is_empty() {
                        first = act_text(l.act).0;
                    }
                    match l.act {
                        Act::Exit | Act::ExitForTheNight => leave = true,
                        // a run can only be judged by its stop here: the trade itself still leaves at its own target
                        Act::Stop(x) | Act::Run(x) => stop = stop.max(x),
                        Act::Target(x) => target = target.min(x),
                        Act::Hold => {}
                    }
                }
                Some(Outcome {
                    trade: e.id, book: e.book.clone(), minute: e.minute, today_r: e.net / risk,
                    manager_r: out.unwrap_or(e.net) / risk, first,
                })
            })
            .collect()
    }
}
