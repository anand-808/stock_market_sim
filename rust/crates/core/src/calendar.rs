//! The market calendar: which days are open, closed or special, and a special day's own hours.
//!
//! Without it a weekday is a session and a weekend is not (`clock::is_operating_day`), whatever the exchange says. The
//! list built in is NSE's for F&O (circulars FAOP71777 for 2026, with the holiday added by FAOP72262, and FAOP78112 for
//! 2027). What is entered on the desk is kept in [`FILE`] in the folder the desks share, and wins over the list.
//!
//! Three kinds of open day come out of it:
//!
//! - an ordinary session: `is_operating_day` is true and the hours are the settings';
//! - a **full special session** (Budget day on a Sunday): the same, it is an ordinary trading day for everything;
//! - a **short special session** (Muhurat): `is_operating_day` stays FALSE, so nothing that was made for full days runs
//!   (entries, forecasts, day counts, histories), and [`watching`] is true inside its hours: prices are shown and
//!   recorded, and stops and targets are watched.
//!
//! Nothing here is active until a program calls [`install`]: tests and tools that never do are as before.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::SystemTime;

use chrono::{Datelike, Duration, NaiveDate, NaiveTime};
use parking_lot::RwLock;
use serde_json::{json, Value};

use crate::clock::{combine, date_iso, Dt, Holidays};
use crate::config::Settings;

pub const FILE: &str = "market_calendar.json";

/// The last day the built-in list covers: later days are weekdays until a new list is entered.
pub const LISTED_TO: (i32, u32, u32) = (2027, 12, 31);

/// NSE F&O trading holidays that fall on weekdays.
const CLOSED: [(i32, u32, u32, &str); 26] = [
    (2026, 1, 15, "Maharashtra municipal elections"),
    (2026, 1, 26, "Republic Day"),
    (2026, 3, 3, "Holi"),
    (2026, 3, 26, "Ram Navami"),
    (2026, 3, 31, "Mahavir Jayanti"),
    (2026, 4, 3, "Good Friday"),
    (2026, 4, 14, "Ambedkar Jayanti"),
    (2026, 5, 1, "Maharashtra Day"),
    (2026, 5, 28, "Bakri Id"),
    (2026, 6, 26, "Muharram"),
    (2026, 9, 14, "Ganesh Chaturthi"),
    (2026, 10, 2, "Gandhi Jayanti"),
    (2026, 10, 20, "Dussehra"),
    (2026, 11, 10, "Diwali Balipratipada"),
    (2026, 11, 24, "Guru Nanak Jayanti"),
    (2026, 12, 25, "Christmas"),
    (2027, 1, 26, "Republic Day"),
    (2027, 3, 10, "Id-ul-Fitr"),
    (2027, 3, 22, "Holi"),
    (2027, 3, 26, "Good Friday"),
    (2027, 4, 14, "Ambedkar Jayanti"),
    (2027, 4, 15, "Ram Navami"),
    (2027, 4, 19, "Mahavir Jayanti"),
    (2027, 5, 17, "Bakri Id"),
    (2027, 6, 16, "Muharram"),
    (2027, 10, 29, MUHURAT_PENDING),
];
/// Closed until its hours are entered.
const MUHURAT_PENDING: &str = "Diwali: Muhurat trading, hours not announced yet";

/// Special sessions already held or announced: open and close.
const SPECIAL: [(i32, u32, u32, (u32, u32), (u32, u32), &str); 2] = [
    (2026, 2, 1, (9, 15), (15, 30), "Union Budget"),
    (2026, 11, 8, (14, 20), (15, 40), "Muhurat trading"),
];

/// A special session that opens by and closes after these is an ordinary trading day for the models.
const FULL_FROM: (u32, u32) = (9, 20);
const FULL_TO: (u32, u32) = (15, 25);

fn hm((h, m): (u32, u32)) -> NaiveTime {
    NaiveTime::from_hms_opt(h, m, 0).expect("a time")
}

#[derive(Clone, Debug, PartialEq)]
pub enum Kind {
    /// an ordinary session although it is on the list of holidays or on a weekend
    Open,
    Closed,
    Special { open: NaiveTime, close: NaiveTime },
}

#[derive(Clone, Debug, PartialEq)]
pub struct Day {
    pub kind: Kind,
    pub name: String,
    /// entered on the desk (false: from the exchange's list built in)
    pub own: bool,
}

impl Day {
    /// The whole day trades as any other does.
    pub fn full(&self) -> bool {
        match self.kind {
            Kind::Open => true,
            Kind::Closed => false,
            Kind::Special { open, close } => open <= hm(FULL_FROM) && close >= hm(FULL_TO),
        }
    }
    /// A session with hours too short for the models.
    pub fn short(&self) -> bool {
        matches!(self.kind, Kind::Special { .. }) && !self.full()
    }
    /// The day needs its hours entered.
    pub fn pending(&self) -> bool {
        !self.own && self.name == MUHURAT_PENDING
    }

    fn to_json(&self, day: NaiveDate) -> Value {
        let mut v = json!({"day": date_iso(day), "kind": match self.kind { Kind::Open => "open", Kind::Closed => "closed", Kind::Special { .. } => "special" }, "name": self.name});
        if let Kind::Special { open, close } = self.kind {
            v["open"] = json!(open.format("%H:%M").to_string());
            v["close"] = json!(close.format("%H:%M").to_string());
        }
        v
    }

    /// A row as the desk or the file has it: `{day, kind: closed|open|special, open, close, name}`.
    pub fn from_json(v: &Value) -> Result<(NaiveDate, Day), String> {
        let text = |k: &str| v.get(k).and_then(Value::as_str).unwrap_or("").trim().to_string();
        let day = NaiveDate::parse_from_str(&text("day"), "%Y-%m-%d").map_err(|_| "Pick the day.".to_string())?;
        let mut name: String = text("name").chars().filter(|c| !c.is_control()).take(80).collect();
        let kind = match text("kind").as_str() {
            "closed" => Kind::Closed,
            "open" => Kind::Open,
            "special" => {
                let at = |k: &str| NaiveTime::parse_from_str(&text(k), "%H:%M").map_err(|_| "Enter when the special session opens and closes.".to_string());
                let (open, close) = (at("open")?, at("close")?);
                if close - open < Duration::minutes(10) {
                    return Err("The session must close at least 10 minutes after it opens.".into());
                }
                Kind::Special { open, close }
            }
            _ => return Err("A day is closed, open or special.".into()),
        };
        if name.is_empty() {
            name = match kind { Kind::Closed => "Holiday", Kind::Open => "Open as usual", Kind::Special { .. } => "Special session" }.into();
        }
        Ok((day, Day { kind, name, own: true }))
    }
}

/// The list built in, with the desk's own days over it.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Calendar {
    listed: BTreeMap<NaiveDate, Day>,
    own: BTreeMap<NaiveDate, Day>,
}

impl Calendar {
    pub fn nse() -> Calendar {
        let d = |y, m, d| NaiveDate::from_ymd_opt(y, m, d).expect("a day");
        let mut listed = BTreeMap::new();
        for (y, m, x, name) in CLOSED {
            listed.insert(d(y, m, x), Day { kind: Kind::Closed, name: name.into(), own: false });
        }
        for (y, m, x, o, c, name) in SPECIAL {
            listed.insert(d(y, m, x), Day { kind: Kind::Special { open: hm(o), close: hm(c) }, name: name.into(), own: false });
        }
        Calendar { listed, own: BTreeMap::new() }
    }

    /// With the days of a saved file; rows that cannot be read are left out (and named).
    pub fn with_saved(mut self, saved: &Value) -> (Calendar, Vec<String>) {
        let mut bad = vec![];
        for r in saved.get("days").and_then(Value::as_array).into_iter().flatten() {
            match Day::from_json(r) {
                Ok((d, x)) => {
                    self.own.insert(d, x);
                }
                Err(e) => bad.push(format!("{}: {e}", r.get("day").and_then(Value::as_str).unwrap_or("a row"))),
            }
        }
        (self, bad)
    }

    pub fn day(&self, d: NaiveDate) -> Option<&Day> {
        self.own.get(&d).or_else(|| self.listed.get(&d))
    }

    /// Some(whether models and day counts treat it as a trading day) when the calendar says anything about the day.
    pub fn operating(&self, d: NaiveDate) -> Option<bool> {
        self.day(d).map(Day::full)
    }

    /// Its own hours, for a special session.
    pub fn hours(&self, d: NaiveDate) -> Option<(NaiveTime, NaiveTime)> {
        match self.day(d)?.kind {
            Kind::Special { open, close } => Some((open, close)),
            _ => None,
        }
    }

    /// The weekdays that are not trading days (as the `Holidays` of the clock's functions).
    pub fn closed(&self) -> Holidays {
        let days = self.listed.keys().chain(self.own.keys());
        days.filter(|d| d.weekday().num_days_from_monday() < 5 && self.operating(**d) == Some(false)).copied().collect()
    }

    /// The days from `from` on that are not as the week says, soonest first.
    pub fn ahead(&self, from: NaiveDate) -> Vec<(NaiveDate, Day)> {
        let mut days: Vec<NaiveDate> = self.listed.keys().chain(self.own.keys()).filter(|d| **d >= from).copied().collect();
        days.sort();
        days.dedup();
        days.into_iter().filter_map(|d| Some((d, self.day(d)?.clone()))).collect()
    }

    fn saved(&self) -> Value {
        json!({"days": self.own.iter().map(|(d, x)| x.to_json(*d)).collect::<Vec<_>>()})
    }
}

struct Live {
    file: Option<PathBuf>,
    stamp: Option<(SystemTime, u64)>,
    cal: Arc<Calendar>,
}

static LIVE: RwLock<Option<Live>> = RwLock::new(None);

fn stamp(p: &Path) -> Option<(SystemTime, u64)> {
    let m = std::fs::metadata(p).ok()?;
    Some((m.modified().ok()?, m.len()))
}

fn read(file: &Path) -> Result<Calendar, String> {
    let t = match std::fs::read_to_string(file) {
        Ok(t) => t,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(Calendar::nse()),
        Err(e) => return Err(e.to_string()),
    };
    let v = serde_json::from_str(&t).map_err(|e| e.to_string())?;
    let (cal, bad) = Calendar::nse().with_saved(&v);
    for b in bad {
        eprintln!("market calendar: left out {b}");
    }
    Ok(cal)
}

/// From here on this process keeps the exchange's calendar, with the days saved in the desks' shared folder.
pub fn install(shared: &Path) {
    let file = shared.join(FILE);
    let cal = read(&file).unwrap_or_else(|e| {
        eprintln!("market calendar: {} not read ({e}); the exchange's list is used", file.display());
        Calendar::nse()
    });
    *LIVE.write() = Some(Live { stamp: stamp(&file), file: Some(file), cal: Arc::new(cal) });
}

/// The same for a calendar made in memory (tests of whole programs).
pub fn install_fixed(cal: Calendar) {
    *LIVE.write() = Some(Live { file: None, stamp: None, cal: Arc::new(cal) });
}

/// Reads the file again when another desk, or server 1, has written it. Cheap enough for every beat.
pub fn refresh() {
    let (file, seen) = match LIVE.read().as_ref() {
        Some(Live { file: Some(f), stamp, .. }) => (f.clone(), *stamp),
        _ => return,
    };
    let now = stamp(&file);
    if now == seen {
        return;
    }
    match read(&file) {
        Ok(cal) => *LIVE.write() = Some(Live { file: Some(file), stamp: now, cal: Arc::new(cal) }),
        // half written or damaged: the calendar in use stays, and the next beat looks again
        Err(e) => eprintln!("market calendar: {} not read ({e}); the one in use stays", file.display()),
    }
}

/// The calendar in use (None: this process has none).
pub fn current() -> Option<Arc<Calendar>> {
    LIVE.read().as_ref().map(|l| l.cal.clone())
}

pub fn day(d: NaiveDate) -> Option<Day> {
    current()?.day(d).cloned()
}

/// Saves a day entered on the desk (`remove`: takes the desk's own entry away, and the exchange's list holds again).
pub fn save(entry: &Value, remove: bool) -> Result<(), String> {
    let file = match LIVE.read().as_ref() {
        Some(Live { file: Some(f), .. }) => f.clone(),
        _ => return Err("this desk keeps no market calendar".into()),
    };
    let mut cal = read(&file)?;
    if remove {
        let d = crate::clock::parse_date(entry.get("day").and_then(Value::as_str).unwrap_or("")).ok_or("Pick the day.")?;
        cal.own.remove(&d).ok_or("That day comes from NSE's list; it was not entered here.")?;
    } else {
        let (d, x) = Day::from_json(entry)?;
        cal.own.insert(d, x);
    }
    if let Some(dir) = file.parent() {
        std::fs::create_dir_all(dir).map_err(|e| e.to_string())?;
    }
    // whole, then renamed over: the other programs never read half of it
    let tmp = file.with_extension(format!("{}.tmp", std::process::id()));
    std::fs::write(&tmp, serde_json::to_string_pretty(&cal.saved()).unwrap_or_default()).and_then(|_| std::fs::rename(&tmp, &file)).map_err(|e| format!("not saved: {e}"))?;
    *LIVE.write() = Some(Live { stamp: stamp(&file), file: Some(file), cal: Arc::new(cal) });
    Ok(())
}

/// Hours of a day that has its own.
pub(crate) fn hours(d: NaiveDate) -> Option<(NaiveTime, NaiveTime)> {
    LIVE.read().as_ref()?.cal.hours(d)
}

pub(crate) fn operating(d: NaiveDate) -> Option<bool> {
    LIVE.read().as_ref()?.cal.operating(d)
}

/// A short special session is on that day (Muhurat).
pub fn short_session(d: NaiveDate) -> bool {
    LIVE.read().as_ref().is_some_and(|l| l.cal.day(d).is_some_and(Day::short))
}

/// Whether anything trades that day at all: an ordinary session or a short one.
pub fn is_session_day(d: NaiveDate, holidays: &Holidays) -> bool {
    crate::clock::is_operating_day(d, holidays) || short_session(d)
}

/// Inside the hours of a short special session: prices are shown and recorded and stops are watched, nothing opens.
pub fn watching(now: &Dt, cfg: &Settings) -> bool {
    let d = now.with_timezone(&crate::clock::market_zone(cfg)).date_naive();
    short_session(d) && crate::clock::in_session(now, cfg, &Holidays::new())
}

/// Minutes of trading between two moments, sessions only (short special ones too).
pub fn session_minutes(from: &Dt, to: &Dt, cfg: &Settings, holidays: &Holidays) -> i64 {
    let (mut d, last) = (from.date_naive(), to.date_naive());
    let mut n = 0;
    // a gap longer than this is a desk that was not used, not an outage
    let mut left = 60;
    while d <= last && left > 0 {
        if is_session_day(d, holidays) {
            let (o, c) = crate::clock::session_bounds(d, cfg);
            n += ((*to).min(c) - (*from).max(o)).num_minutes().max(0);
        }
        d += Duration::days(1);
        left -= 1;
    }
    n
}

/// The day as a page and a message say it.
pub fn view(from: NaiveDate, cfg: &Settings, days: i64) -> Value {
    let Some(cal) = current() else { return json!({"days": [], "listed_to": null}) };
    let rows: Vec<Value> = cal
        .ahead(from)
        .into_iter()
        .filter(|(d, _)| (*d - from).num_days() <= days)
        .map(|(d, x)| {
            let mut v = x.to_json(d);
            v["own"] = json!(x.own);
            v["short"] = json!(x.short());
            v["pending"] = json!(x.pending());
            v["weekday"] = json!(d.format("%a").to_string());
            v
        })
        .collect();
    let to = NaiveDate::from_ymd_opt(LISTED_TO.0, LISTED_TO.1, LISTED_TO.2).expect("a day");
    let today = cal.day(from);
    let (o, c) = crate::clock::session_bounds(from, cfg);
    let kind = match today {
        Some(x) if x.short() => "short",
        Some(x) if x.full() => "open",
        Some(_) => "closed",
        None if from.weekday().num_days_from_monday() < 5 => "open",
        None => "closed",
    };
    json!({"days": rows, "listed_to": date_iso(to), "today": {"day": date_iso(from), "kind": kind, "name": today.map(|x| x.name.clone()),
           "open": crate::clock::hhmm(&o), "close": crate::clock::hhmm(&c)}})
}

/// The opening moment of the next session after `now` (short ones too), for messages.
pub fn next_session(now: &Dt, cfg: &Settings, holidays: &Holidays) -> Dt {
    let mut d = now.date_naive();
    for _ in 0..40 {
        if is_session_day(d, holidays) {
            let open = crate::clock::session_bounds(d, cfg).0;
            if open > *now {
                return open;
            }
        }
        d += Duration::days(1);
    }
    combine(d, cfg.market_open, cfg)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn d(t: &str) -> NaiveDate {
        NaiveDate::parse_from_str(t, "%Y-%m-%d").unwrap()
    }

    #[test]
    fn nse_s_list() {
        let c = Calendar::nse();
        for (day, _) in c.listed.iter().filter(|(_, x)| x.kind == Kind::Closed) {
            assert!(day.weekday().num_days_from_monday() < 5, "{day} is on a weekend");
        }
        assert_eq!(c.listed.keys().filter(|x| x.year() == 2027).count(), 10);
        assert_eq!((c.operating(d("2027-01-26")), c.operating(d("2027-01-27"))), (Some(false), None));
        // Budget Sunday was an ordinary day; Muhurat was a session of its own
        assert_eq!((c.operating(d("2026-02-01")), c.operating(d("2026-11-08"))), (Some(true), Some(false)));
        assert!(c.day(d("2026-11-08")).unwrap().short() && !c.day(d("2026-02-01")).unwrap().short());
        assert!(c.day(d("2027-10-29")).unwrap().pending());
        assert!(c.closed().contains(&d("2026-12-25")) && !c.closed().contains(&d("2026-11-08")), "a Sunday is no holiday of the week");
    }

    #[test]
    fn the_desk_s_own_days_win() {
        let saved = json!({"days": [
            {"day": "2027-10-29", "kind": "special", "open": "18:15", "close": "19:15", "name": "Muhurat"},
            {"day": "2027-01-26", "kind": "open"},
            {"day": "2027-02-27", "kind": "special", "open": "09:15", "close": "15:30", "name": "Budget"},
            {"day": "2027-07-07", "kind": "closed", "name": "Extra holiday"},
            {"day": "2027-07-08", "kind": "special", "open": "10:00", "close": "10:05"},
            {"day": "soon", "kind": "closed"}]});
        let (c, bad) = Calendar::nse().with_saved(&saved);
        assert_eq!(bad.len(), 2, "{bad:?}");
        let m = c.day(d("2027-10-29")).unwrap();
        assert!(m.short() && m.own && !m.pending());
        assert_eq!(c.hours(d("2027-10-29")), Some((hm((18, 15)), hm((19, 15)))));
        assert_eq!((c.operating(d("2027-01-26")), c.operating(d("2027-02-27")), c.operating(d("2027-07-07"))), (Some(true), Some(true), Some(false)));
        // saved and read again it is the same
        assert_eq!(Calendar::nse().with_saved(&c.saved()).0, c);
        assert_eq!(c.ahead(d("2027-07-01")).first().map(|x| x.0), Some(d("2027-07-07")));
    }
}
