//! Day rules for the simulator (SimLab) and the algo books: a daily profit stop, a daily loss limit and a monthly
//! loss limit. Each book (every algo book, and SimLab) is its own account and is judged on its own P&L.
//!
//! * Profit stop: once the day is up `profit_stop` rupees, no new trades that day.
//! * Daily loss limit: no new trades once the day is down `daily_loss`; a new trade is sized down so that its loss
//!   at the stop (times `gap_factor` for a trade held overnight, for the gap past the stop) cannot push the day past
//!   the limit, and blocked when not even one lot fits.
//! * Monthly loss limit: the same check against the month's P&L.
//!
//! The limits are Anand's call. Until he sets them they are PLACEHOLDERS (see `DayRules::default`), marked as such
//! in the settings file and on the page, and editable there. Both desk processes read the one settings file in the
//! shared folder, so a change on either desk applies to both.

use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};

/// Placeholder limits, in rupees, until real ones are chosen: 3% (the risk book's daily loss limit), 10% (its pause
/// drawdown) and 2% of the default Rs 2.5 lakh algo capital.
pub const PLACEHOLDER_DAILY_LOSS: f64 = 7_500.0;
pub const PLACEHOLDER_MONTHLY_LOSS: f64 = 25_000.0;
pub const PLACEHOLDER_PROFIT_STOP: f64 = 5_000.0;
/// A trade held overnight can open past its stop; its loss at the stop counts this many times.
pub const PLACEHOLDER_GAP_FACTOR: f64 = 1.5;

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct DayRules {
    pub enabled: bool,
    /// rupees; 0 turns that limit off
    pub daily_loss: f64,
    pub monthly_loss: f64,
    pub profit_stop: f64,
    pub gap_factor: f64,
    /// true until someone saves real limits
    pub placeholder: bool,
}

impl Default for DayRules {
    fn default() -> Self {
        DayRules {
            enabled: true,
            daily_loss: PLACEHOLDER_DAILY_LOSS,
            monthly_loss: PLACEHOLDER_MONTHLY_LOSS,
            profit_stop: PLACEHOLDER_PROFIT_STOP,
            gap_factor: PLACEHOLDER_GAP_FACTOR,
            placeholder: true,
        }
    }
}

/// A book's P&L, in rupees: realised today plus the open P&L of today's trades plus only the open losses of trades
/// carried in from earlier days (an old trade's open gain was mostly made on earlier days). The month is the same
/// with "this month" for "today".
#[derive(Clone, Copy, Debug, Default, PartialEq, Serialize)]
pub struct BookPnl {
    pub day: f64,
    pub month: f64,
}

/// One trade of a book, for `book_pnl`.
#[derive(Clone, Copy, Debug)]
pub struct TradePnl {
    pub opened: chrono::NaiveDate,
    /// exit day of a closed trade
    pub closed: Option<chrono::NaiveDate>,
    /// net P&L of a closed trade, or the open P&L of one still open
    pub pnl: f64,
}

fn same_month(a: chrono::NaiveDate, b: chrono::NaiveDate) -> bool {
    use chrono::Datelike;
    a.year() == b.year() && a.month() == b.month()
}

pub fn book_pnl(trades: &[TradePnl], today: chrono::NaiveDate) -> BookPnl {
    let mut out = BookPnl::default();
    for t in trades {
        if !t.pnl.is_finite() {
            continue;
        }
        match t.closed {
            Some(day) => {
                if day == today {
                    out.day += t.pnl;
                }
                if same_month(day, today) {
                    out.month += t.pnl;
                }
            }
            None => {
                out.day += if t.opened == today { t.pnl } else { t.pnl.min(0.0) };
                out.month += if same_month(t.opened, today) { t.pnl } else { t.pnl.min(0.0) };
            }
        }
    }
    out
}

/// What the day rules make of a new trade.
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct Verdict {
    /// lots allowed (0 = blocked)
    pub lots: i64,
    /// why it was blocked or sized down; None when the trade goes through untouched
    pub why: Option<String>,
}

fn rupees(x: f64) -> String {
    format!("₹{:.0}", x.abs())
}

impl DayRules {
    /// Check a new trade of `lots` lots losing `loss_per_lot` rupees at its stop.
    pub fn check(&self, pnl: BookPnl, lots: i64, loss_per_lot: f64, overnight: bool) -> Verdict {
        if !self.enabled || lots <= 0 {
            return Verdict { lots: lots.max(0), why: None };
        }
        if self.profit_stop > 0.0 && pnl.day >= self.profit_stop {
            return Verdict {
                lots: 0,
                why: Some(format!("day rules: the day is up {}, at the {} profit stop, so no new trades today", rupees(pnl.day), rupees(self.profit_stop))),
            };
        }
        if self.daily_loss > 0.0 && pnl.day <= -self.daily_loss {
            return Verdict {
                lots: 0,
                why: Some(format!("day rules: the day is down {}, at the {} daily loss limit", rupees(pnl.day), rupees(self.daily_loss))),
            };
        }
        if self.monthly_loss > 0.0 && pnl.month <= -self.monthly_loss {
            return Verdict {
                lots: 0,
                why: Some(format!("day rules: the month is down {}, at the {} monthly loss limit", rupees(pnl.month), rupees(self.monthly_loss))),
            };
        }
        let per_lot = loss_per_lot.abs() * if overnight { self.gap_factor.max(1.0) } else { 1.0 };
        if !(per_lot > 0.0) || !per_lot.is_finite() {
            return Verdict { lots, why: None };
        }
        let mut room = f64::INFINITY;
        let mut which = "";
        if self.daily_loss > 0.0 {
            room = self.daily_loss + pnl.day;
            which = "daily";
        }
        if self.monthly_loss > 0.0 && self.monthly_loss + pnl.month < room {
            room = self.monthly_loss + pnl.month;
            which = "monthly";
        }
        if !room.is_finite() {
            return Verdict { lots, why: None };
        }
        let fit = (room / per_lot + 1e-9).floor() as i64;
        let gap = if overnight { format!(" (with the {:.1}x overnight gap allowance)", self.gap_factor.max(1.0)) } else { String::new() };
        if fit >= lots {
            Verdict { lots, why: None }
        } else if fit < 1 {
            Verdict {
                lots: 0,
                why: Some(format!(
                    "day rules: one lot loses {} at its stop{gap}, more than the {} left before the {which} loss limit",
                    rupees(per_lot),
                    rupees(room.max(0.0))
                )),
            }
        } else {
            Verdict {
                lots: fit,
                why: Some(format!(
                    "day rules: sized down from {lots} to {fit} lots so the loss at the stop{gap} stays inside the {} left before the {which} loss limit",
                    rupees(room)
                )),
            }
        }
    }
}

/// The folder both desk processes share (day-rule settings and each desk's risk snapshot): `OPTIONDESK_SHARED_DIR`,
/// else `shared/` beside the desk's database.
pub fn shared_dir(sqlite_path: &str) -> PathBuf {
    if let Ok(dir) = std::env::var("OPTIONDESK_SHARED_DIR") {
        if !dir.trim().is_empty() {
            return PathBuf::from(dir);
        }
    }
    Path::new(sqlite_path).parent().map(|p| p.to_path_buf()).unwrap_or_default().join("shared")
}

pub fn settings_path(dir: &Path) -> PathBuf {
    dir.join("day_rules.json")
}

/// The saved day rules, or the placeholders when nothing is saved (or the file can't be read).
pub fn load(dir: &Path) -> DayRules {
    std::fs::read_to_string(settings_path(dir)).ok().and_then(|t| serde_json::from_str(&t).ok()).unwrap_or_default()
}

/// Write a file whole: to a temporary name first, then renamed over, so the other desk never reads half of it.
pub fn write_atomic(path: &Path, text: &str) -> std::io::Result<()> {
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir)?;
    }
    let tmp = path.with_extension(format!("tmp{}", std::process::id()));
    std::fs::write(&tmp, text)?;
    std::fs::rename(&tmp, path)
}

/// Save new limits. Saving marks them as chosen (no longer placeholders).
pub fn save(dir: &Path, rules: &DayRules) -> std::io::Result<DayRules> {
    let mut r = rules.clone();
    r.placeholder = false;
    for v in [&mut r.daily_loss, &mut r.monthly_loss, &mut r.profit_stop] {
        if !v.is_finite() || *v < 0.0 {
            *v = 0.0;
        }
    }
    if !r.gap_factor.is_finite() || r.gap_factor < 1.0 {
        r.gap_factor = 1.0;
    }
    write_atomic(&settings_path(dir), &serde_json::to_string_pretty(&r).unwrap_or_default())?;
    *CACHE.lock() = Some((dir.to_path_buf(), std::time::Instant::now(), r.clone()));
    Ok(r)
}

type Cache = Option<(PathBuf, std::time::Instant, DayRules)>;
static CACHE: once_cell::sync::Lazy<parking_lot::Mutex<Cache>> = once_cell::sync::Lazy::new(|| parking_lot::Mutex::new(None));

/// Read the shared day rules from `dir`, cached for a few seconds (the algo checks them on every sizing).
pub fn cached(dir: &Path) -> DayRules {
    let mut g = CACHE.lock();
    if let Some((p, at, r)) = g.as_ref() {
        if p == dir && at.elapsed() < std::time::Duration::from_secs(5) {
            return r.clone();
        }
    }
    let r = load(dir);
    *g = Some((dir.to_path_buf(), std::time::Instant::now(), r.clone()));
    r
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::NaiveDate;

    fn d(m: u32, day: u32) -> NaiveDate {
        NaiveDate::from_ymd_opt(2026, m, day).unwrap()
    }

    /// limits of 2,500 a day, 12,500 a month, profit stop 2,500, gap 1.5
    fn rules() -> DayRules {
        DayRules { daily_loss: 2500.0, monthly_loss: 12_500.0, profit_stop: 2500.0, gap_factor: 1.5, ..DayRules::default() }
    }

    #[test]
    fn placeholders_are_marked() {
        let r = DayRules::default();
        assert!(r.placeholder && r.enabled);
        assert_eq!((r.daily_loss, r.monthly_loss, r.profit_stop, r.gap_factor), (7500.0, 25_000.0, 5000.0, 1.5));
        // on a flat day an overnight trade risking 2% of 2.5 lakh still fits one lot
        assert_eq!(r.check(BookPnl::default(), 1, 5000.0, true).lots, 1);
    }

    #[test]
    fn book_pnl_counts_today_month_and_old_open_losses() {
        let today = d(12, 16);
        let trades = [
            TradePnl { opened: today, closed: Some(today), pnl: -800.0 },
            TradePnl { opened: d(12, 15), closed: Some(d(12, 15)), pnl: 1000.0 },
            TradePnl { opened: d(11, 28), closed: Some(d(11, 28)), pnl: -5000.0 },
            TradePnl { opened: today, closed: None, pnl: 300.0 },
            TradePnl { opened: d(12, 15), closed: None, pnl: 400.0 },
            TradePnl { opened: d(12, 14), closed: None, pnl: -200.0 },
            TradePnl { opened: d(11, 30), closed: None, pnl: 900.0 },
        ];
        let p = book_pnl(&trades, today);
        assert!((p.day - (-800.0 + 300.0 - 200.0)).abs() < 1e-9, "{p:?}");
        assert!((p.month - (-800.0 + 1000.0 + 300.0 + 400.0 - 200.0)).abs() < 1e-9, "{p:?}");
    }

    #[test]
    fn profit_stop_blocks_new_trades() {
        let v = rules().check(BookPnl { day: 2600.0, month: 2600.0 }, 2, 500.0, false);
        assert_eq!(v.lots, 0);
        assert!(v.why.unwrap().contains("profit stop"));
    }

    #[test]
    fn daily_and_monthly_limits_block() {
        let r = rules();
        assert_eq!(r.check(BookPnl { day: -2500.0, month: -2500.0 }, 1, 100.0, false).lots, 0);
        let v = r.check(BookPnl { day: 0.0, month: -12_600.0 }, 1, 100.0, false);
        assert_eq!(v.lots, 0);
        assert!(v.why.unwrap().contains("monthly"));
    }

    #[test]
    fn sizes_down_to_fit_the_room_left() {
        let r = rules();
        // 2500 - 1000 = 1500 left; 400 a lot fits 3
        let v = r.check(BookPnl { day: -1000.0, month: -1000.0 }, 5, 400.0, false);
        assert_eq!(v.lots, 3);
        assert!(v.why.unwrap().contains("sized down from 5 to 3"));
        // overnight: 400 x 1.5 = 600 a lot fits 2
        assert_eq!(r.check(BookPnl { day: -1000.0, month: -1000.0 }, 5, 400.0, true).lots, 2);
        // nothing fits
        let v = r.check(BookPnl { day: -2000.0, month: -2000.0 }, 1, 600.0, false);
        assert_eq!(v.lots, 0);
        assert!(v.why.unwrap().contains("one lot loses"));
        // inside the limits: untouched
        assert_eq!(r.check(BookPnl::default(), 2, 400.0, true), Verdict { lots: 2, why: None });
    }

    #[test]
    fn monthly_room_can_be_the_tighter_one() {
        let r = rules();
        let v = r.check(BookPnl { day: 0.0, month: -11_700.0 }, 4, 300.0, false);
        assert_eq!(v.lots, 2);
        assert!(v.why.unwrap().contains("monthly"));
    }

    #[test]
    fn off_and_zero_limits_let_trades_through() {
        let mut r = DayRules::default();
        r.enabled = false;
        assert_eq!(r.check(BookPnl { day: -1e6, month: -1e6 }, 3, 1e5, true).lots, 3);
        let r = DayRules { daily_loss: 0.0, monthly_loss: 0.0, profit_stop: 0.0, ..DayRules::default() };
        assert_eq!(r.check(BookPnl { day: -1e6, month: 1e6 }, 3, 1e5, true).lots, 3);
    }

    #[test]
    fn save_and_load_round_trip() {
        let dir = std::env::temp_dir().join(format!("dayrules_test_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        assert_eq!(load(&dir), DayRules::default());
        let saved = save(&dir, &DayRules { daily_loss: 4000.0, gap_factor: 0.2, monthly_loss: -5.0, ..DayRules::default() }).unwrap();
        assert!(!saved.placeholder);
        assert_eq!(saved.gap_factor, 1.0);
        assert_eq!(saved.monthly_loss, 0.0);
        assert_eq!(load(&dir), saved);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
