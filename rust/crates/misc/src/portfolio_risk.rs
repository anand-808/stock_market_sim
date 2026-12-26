//! Risk across desks: margin, delta, gamma, theta and vega of every book on every desk, added up in one place.
//!
//! The Nifty and Bank Nifty desks run as two processes with their own databases, so each desk writes a snapshot of
//! its books (`risk_<desk>.json`) into the shared folder (`day_rules::shared_dir`) on every beat, and the page reads
//! all the snapshots there. A snapshot older than `STALE_SECS` is shown as stale (that desk is probably not
//! running) but still counted, so the page says what it last knew.
//!
//! Delta is turned into rupees (delta units x spot) and then into index terms with a beta, so that positions on
//! things that move together count as one bet: a short Bank Nifty strangle and a short HDFC Bank option add up in
//! the "Banks" group (Bank Nifty terms), and every position adds up in Nifty terms. The betas are PLACEHOLDERS until
//! they are measured; any underlying not in the table counts at beta 1 to Nifty and in no group.

use crate::day_rules::write_atomic;
use serde::{Deserialize, Serialize};
use std::path::Path;

pub const STALE_SECS: i64 = 600;

/// Greeks and margin of a set of positions. delta and gamma are in units of the underlying (delta x quantity),
/// theta in rupees a day, vega in rupees for one point of IV.
#[derive(Clone, Copy, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Exposure {
    pub positions: i64,
    pub margin: f64,
    pub delta: f64,
    pub gamma: f64,
    pub theta: f64,
    pub vega: f64,
}

impl Exposure {
    pub fn add(&mut self, o: &Exposure) {
        self.positions += o.positions;
        self.margin += o.margin;
        self.delta += o.delta;
        self.gamma += o.gamma;
        self.theta += o.theta;
        self.vega += o.vega;
    }
}

/// One book of one desk.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct BookRisk {
    /// "algo" (an algo book) or "simlab"
    pub source: String,
    pub book: String,
    /// symbol of what it trades: "NIFTY", "BANKNIFTY", "HDFCBANK", ...
    pub underlying: String,
    pub spot: f64,
    pub exposure: Exposure,
}

/// A desk's F&O books on paper added up, in rupees: the algo's own book, every profile book and the simulator. The
/// Stocks side is not in it.
#[derive(Clone, Copy, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct FnoTotals {
    /// positions open now
    pub open: i64,
    /// positions closed today, and what they made
    pub closed_today: i64,
    pub today_pnl: f64,
    /// everything booked since each book began, today's too
    pub booked_pnl: f64,
    /// what the open positions stand at
    pub open_pnl: f64,
}

impl FnoTotals {
    pub fn add(&mut self, o: &FnoTotals) {
        self.open += o.open;
        self.closed_today += o.closed_today;
        self.today_pnl += o.today_pnl;
        self.booked_pnl += o.booked_pnl;
        self.open_pnl += o.open_pnl;
    }

    pub fn close(&mut self, pnl: f64, today: bool) {
        self.booked_pnl += pnl;
        if today {
            self.closed_today += 1;
            self.today_pnl += pnl;
        }
    }

    /// None when a sum is not a number: JSON has no such number, and the snapshot could not be read back.
    pub fn finite(self) -> Option<FnoTotals> {
        [self.today_pnl, self.booked_pnl, self.open_pnl].iter().all(|x| x.is_finite()).then_some(self)
    }
}

/// The F&O totals of every desk in `desks` together. None unless each has a snapshot with totals from the last
/// `max_age` seconds: a sum with an index missing would look like a loss or a gain that never was.
pub fn fno_everywhere(snaps: &[DeskSnapshot], desks: &[String], now_unix: i64, max_age: i64) -> Option<FnoTotals> {
    let mut sum = FnoTotals::default();
    for d in desks {
        let snap = snaps.iter().find(|s| s.desk == *d && now_unix - s.written_unix <= max_age)?;
        sum.add(snap.fno.as_ref()?);
    }
    sum.finite()
}

/// What one desk process writes.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct DeskSnapshot {
    pub desk: String,
    pub written_unix: i64,
    pub written_at: String,
    pub books: Vec<BookRisk>,
    /// None from an older program, or when a book could not be read
    pub fno: Option<FnoTotals>,
}

fn file_name(desk: &str) -> String {
    let clean: String = desk.chars().map(|c| if c.is_ascii_alphanumeric() { c.to_ascii_lowercase() } else { '_' }).collect();
    format!("risk_{clean}.json")
}

pub fn write_snapshot(dir: &Path, snap: &DeskSnapshot) -> std::io::Result<()> {
    write_atomic(&dir.join(file_name(&snap.desk)), &serde_json::to_string(snap).unwrap_or_default())
}

/// Every desk snapshot in the shared folder, sorted by desk name.
pub fn read_snapshots(dir: &Path) -> Vec<DeskSnapshot> {
    let mut out = vec![];
    if let Ok(rd) = std::fs::read_dir(dir) {
        for e in rd.flatten() {
            let name = e.file_name().to_string_lossy().to_string();
            if !(name.starts_with("risk_") && name.ends_with(".json")) {
                continue;
            }
            if let Some(s) = std::fs::read_to_string(e.path()).ok().and_then(|t| serde_json::from_str::<DeskSnapshot>(&t).ok()) {
                // the last file of an index that has no desk any more
                if dcore::underlyings::all().iter().any(|u| dcore::underlyings::search_only(u.key) && s.desk == u.label) {
                    continue;
                }
                out.push(s);
            }
        }
    }
    out.sort_by(|a, b| a.desk.cmp(&b.desk));
    out
}

/// How an underlying moves with the indices: `nifty` is its beta to Nifty 50; `group` names the overlap group it
/// belongs to and `group_beta` is its beta to that group's index.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Beta {
    pub nifty: f64,
    pub group: Option<&'static str>,
    pub group_beta: f64,
}

/// The "Banks" group: Bank Nifty and the bank stocks in it, all in Bank Nifty terms.
pub const BANKS: &str = "Banks (Bank Nifty and bank stocks)";

/// PLACEHOLDER betas, rough figures until they are measured from history.
pub fn beta(symbol: &str) -> Beta {
    let s = symbol.trim().to_ascii_uppercase().replace([' ', '_', '-'], "");
    let bank = |group_beta: f64| Beta { nifty: group_beta * 1.15, group: Some(BANKS), group_beta };
    match s.as_str() {
        "NIFTY" | "NIFTY50" => Beta { nifty: 1.0, group: None, group_beta: 1.0 },
        "BANKNIFTY" | "NIFTYBANK" => bank(1.0),
        "SENSEX" | "BSESENSEX" => Beta { nifty: 0.98, group: None, group_beta: 1.0 },
        "FINNIFTY" | "NIFTYFINSERVICE" => bank(0.9),
        "MIDCPNIFTY" | "NIFTYMIDSELECT" => Beta { nifty: 1.25, group: None, group_beta: 1.0 },
        "NIFTYNXT50" | "NIFTYNEXT50" => Beta { nifty: 1.1, group: None, group_beta: 1.0 },
        "HDFCBANK" => bank(0.95),
        "ICICIBANK" => bank(1.0),
        "SBIN" => bank(1.1),
        "KOTAKBANK" => bank(0.85),
        "AXISBANK" => bank(1.05),
        "INDUSINDBK" => bank(1.2),
        "BANKBARODA" | "PNB" | "FEDERALBNK" | "IDFCFIRSTB" | "AUBANK" => bank(1.25),
        _ => Beta { nifty: 1.0, group: None, group_beta: 1.0 },
    }
}

/// One row of the page: a book with its rupee and index-term deltas.
#[derive(Clone, Debug, Serialize)]
pub struct Row {
    pub desk: String,
    pub stale: bool,
    pub source: String,
    pub book: String,
    pub underlying: String,
    pub spot: f64,
    #[serde(flatten)]
    pub exposure: Exposure,
    /// delta x spot
    pub delta_rupees: f64,
    /// delta in rupees of Nifty
    pub delta_nifty_rupees: f64,
}

#[derive(Clone, Debug, Default, Serialize)]
pub struct Total {
    pub label: String,
    #[serde(flatten)]
    pub exposure: Exposure,
    pub delta_rupees: f64,
    pub delta_nifty_rupees: f64,
}

impl Total {
    fn add(&mut self, r: &Row) {
        self.exposure.add(&r.exposure);
        self.delta_rupees += r.delta_rupees;
        self.delta_nifty_rupees += r.delta_nifty_rupees;
    }
}

/// An overlap group counted as one bet: rupee deltas in the group index's terms, side by side with the gross (the
/// sum of each book's size without netting) so the page shows how much of it is the same bet.
#[derive(Clone, Debug, Default, Serialize)]
pub struct Group {
    pub name: String,
    pub members: Vec<String>,
    pub delta_rupees: f64,
    pub gross_delta_rupees: f64,
    pub vega: f64,
    pub margin: f64,
}

#[derive(Clone, Debug, Default, Serialize)]
pub struct View {
    pub desks: Vec<DeskStatus>,
    pub rows: Vec<Row>,
    pub by_desk: Vec<Total>,
    pub by_source: Vec<Total>,
    pub total: Total,
    pub groups: Vec<Group>,
    pub betas_placeholder: bool,
    pub note: String,
}

#[derive(Clone, Debug, Default, Serialize)]
pub struct DeskStatus {
    pub desk: String,
    pub written_at: String,
    pub age_secs: i64,
    pub stale: bool,
    pub books: usize,
}

fn total_for<'a>(list: &'a mut Vec<Total>, label: &str) -> &'a mut Total {
    if let Some(i) = list.iter().position(|t| t.label == label) {
        return &mut list[i];
    }
    list.push(Total { label: label.to_string(), ..Total::default() });
    list.last_mut().unwrap()
}

/// Add every desk's books up. `now_unix` decides which snapshots are stale.
pub fn aggregate(snaps: &[DeskSnapshot], now_unix: i64) -> View {
    let mut v = View { betas_placeholder: true, ..View::default() };
    v.total.label = "All desks".into();
    for s in snaps {
        let age = (now_unix - s.written_unix).max(0);
        let stale = age > STALE_SECS;
        v.desks.push(DeskStatus { desk: s.desk.clone(), written_at: s.written_at.clone(), age_secs: age, stale, books: s.books.len() });
        for b in &s.books {
            let spot = if b.spot.is_finite() { b.spot } else { 0.0 };
            let be = beta(&b.underlying);
            let delta_rupees = b.exposure.delta * spot;
            let row = Row {
                desk: s.desk.clone(),
                stale,
                source: b.source.clone(),
                book: b.book.clone(),
                underlying: b.underlying.clone(),
                spot,
                exposure: b.exposure,
                delta_rupees,
                delta_nifty_rupees: delta_rupees * be.nifty,
            };
            v.total.add(&row);
            total_for(&mut v.by_desk, &s.desk).add(&row);
            total_for(&mut v.by_source, if row.source == "simlab" { "Simulator" } else { "Algo books" }).add(&row);
            if let Some(g) = be.group {
                let i = match v.groups.iter().position(|x| x.name == g) {
                    Some(i) => i,
                    None => {
                        v.groups.push(Group { name: g.to_string(), ..Group::default() });
                        v.groups.len() - 1
                    }
                };
                let grp = &mut v.groups[i];
                let d = delta_rupees * be.group_beta;
                grp.delta_rupees += d;
                grp.gross_delta_rupees += d.abs();
                grp.vega += b.exposure.vega;
                grp.margin += b.exposure.margin;
                let label = format!("{} {}", s.desk, b.book);
                if !grp.members.contains(&label) {
                    grp.members.push(label);
                }
            }
            v.rows.push(row);
        }
    }
    v.note = "The algo books are separate paper experiments, so their total is what it would be if every book traded \
              for real at once. Betas are placeholders until measured."
        .into();
    v
}

#[cfg(test)]
mod tests {
    use super::*;

    fn book(source: &str, name: &str, und: &str, spot: f64, delta: f64, vega: f64, margin: f64) -> BookRisk {
        BookRisk {
            source: source.into(),
            book: name.into(),
            underlying: und.into(),
            spot,
            exposure: Exposure { positions: 1, margin, delta, gamma: 0.0, theta: -10.0, vega },
        }
    }

    #[test]
    fn adds_up_two_desks_and_sources() {
        let snaps = vec![
            DeskSnapshot {
                desk: "Nifty 50".into(),
                written_unix: 1000,
                written_at: "t".into(),
                books: vec![book("algo", "p2", "NIFTY", 25_000.0, -10.0, -500.0, 100_000.0), book("simlab", "SimLab", "NIFTY", 25_000.0, 5.0, -100.0, 50_000.0)],
                fno: None,
            },
            DeskSnapshot {
                desk: "Bank Nifty".into(),
                written_unix: 1000,
                written_at: "t".into(),
                books: vec![book("algo", "p5i", "BANKNIFTY", 55_000.0, -3.0, -300.0, 120_000.0)],
                fno: None,
            },
        ];
        let v = aggregate(&snaps, 1100);
        assert_eq!(v.rows.len(), 3);
        assert_eq!(v.total.exposure.positions, 3);
        assert!((v.total.exposure.margin - 270_000.0).abs() < 1e-6);
        assert!((v.total.exposure.vega - -900.0).abs() < 1e-6);
        assert!((v.total.delta_rupees - (-250_000.0 + 125_000.0 - 165_000.0)).abs() < 1e-6);
        // Bank Nifty delta counts at 1.15 in Nifty terms
        assert!((v.total.delta_nifty_rupees - (-250_000.0 + 125_000.0 - 165_000.0 * 1.15)).abs() < 1e-6);
        assert_eq!(v.by_desk.len(), 2);
        let algo = v.by_source.iter().find(|t| t.label == "Algo books").unwrap();
        assert!((algo.exposure.margin - 220_000.0).abs() < 1e-6);
        assert!(v.desks.iter().all(|d| !d.stale));
        assert_eq!(v.groups.len(), 1);
    }

    #[test]
    fn bank_stock_and_bank_nifty_count_as_one_bet() {
        // short Bank Nifty (delta -2 at 55,000) and short HDFC Bank (delta -500 at 1,900): same direction, one group
        let snaps = vec![DeskSnapshot {
            desk: "Bank Nifty".into(),
            written_unix: 0,
            books: vec![book("algo", "p5i", "BANKNIFTY", 55_000.0, -2.0, -200.0, 1.0), book("simlab", "stocks", "HDFCBANK", 1_900.0, -500.0, -50.0, 1.0)],
            ..DeskSnapshot::default()
        }];
        let v = aggregate(&snaps, 0);
        let g = v.groups.iter().find(|g| g.name == BANKS).unwrap();
        let expected = -110_000.0 + -950_000.0 * 0.95;
        assert!((g.delta_rupees - expected).abs() < 1e-6);
        assert!((g.gross_delta_rupees - expected.abs()).abs() < 1e-6);
        assert_eq!(g.members.len(), 2);
        // a long bank stock against a short Bank Nifty nets down
        let snaps = vec![DeskSnapshot {
            desk: "x".into(),
            books: vec![book("algo", "a", "BANKNIFTY", 50_000.0, -1.0, 0.0, 0.0), book("algo", "b", "ICICIBANK", 1_000.0, 50.0, 0.0, 0.0)],
            ..DeskSnapshot::default()
        }];
        let g = aggregate(&snaps, 0).groups.remove(0);
        assert!((g.delta_rupees - 0.0).abs() < 1e-6);
        assert!((g.gross_delta_rupees - 100_000.0).abs() < 1e-6);
    }

    #[test]
    fn the_fno_total_needs_every_desk_and_a_fresh_one() {
        let desk = |name: &str, at: i64, pnl: f64| {
            let mut f = FnoTotals { open: 3, open_pnl: 100.0, ..Default::default() };
            f.close(pnl, true);
            f.close(1000.0, false);
            DeskSnapshot { desk: name.into(), written_unix: at, fno: Some(f), ..DeskSnapshot::default() }
        };
        let names = ["Nifty 50".to_string(), "Bank Nifty".to_string()];
        let mut snaps = vec![desk("Nifty 50", 1000, 50.0), desk("Bank Nifty", 990, -70.0), desk("An index no longer run", 1000, 9e9)];
        let t = fno_everywhere(&snaps, &names, 1000, 300).unwrap();
        assert_eq!(t, FnoTotals { open: 6, closed_today: 2, today_pnl: -20.0, booked_pnl: 1980.0, open_pnl: 200.0 });
        assert_eq!(fno_everywhere(&snaps, &names, 1291, 300), None); // Bank Nifty stopped writing
        snaps[1].fno = None;
        assert_eq!(fno_everywhere(&snaps, &names, 1000, 300), None); // an older program, or a book not read
        snaps.remove(1);
        assert_eq!(fno_everywhere(&snaps, &names, 1000, 300), None);
        assert_eq!(FnoTotals { open_pnl: f64::NAN, ..Default::default() }.finite(), None);
        // a snapshot of the program before this field
        let old: DeskSnapshot = serde_json::from_str(r#"{"desk":"Sensex","written_unix":5,"written_at":"x","books":[]}"#).unwrap();
        assert_eq!(old.fno, None);
    }

    #[test]
    fn old_snapshots_are_stale_and_files_round_trip() {
        let dir = std::env::temp_dir().join(format!("riskview_test_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let a = DeskSnapshot { desk: "Nifty 50".into(), written_unix: 100, written_at: "a".into(), books: vec![book("algo", "p2", "NIFTY", 1.0, 1.0, 1.0, 1.0)], fno: Some(FnoTotals { open: 2, closed_today: 1, today_pnl: -0.5, booked_pnl: 10.0, open_pnl: 3.25 }) };
        let b = DeskSnapshot { desk: "Bank Nifty".into(), written_unix: 100 + STALE_SECS + 50, ..DeskSnapshot::default() };
        write_snapshot(&dir, &a).unwrap();
        write_snapshot(&dir, &b).unwrap();
        std::fs::write(dir.join("risk_broken.json"), "{not json").unwrap();
        std::fs::write(dir.join("day_rules.json"), "{}").unwrap();
        let snaps = read_snapshots(&dir);
        assert_eq!(snaps.len(), 2);
        assert_eq!(snaps[0].desk, "Bank Nifty");
        assert_eq!(snaps[1], a);
        let v = aggregate(&snaps, 100 + STALE_SECS + 60);
        assert!(!v.desks[0].stale && v.desks[1].stale);
        assert!(v.rows[0].stale);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn unknown_symbols_count_at_beta_one() {
        assert_eq!(beta("TCS"), Beta { nifty: 1.0, group: None, group_beta: 1.0 });
        assert_eq!(beta("Nifty 50").group, None);
        assert_eq!(beta("nifty bank").group, Some(BANKS));
    }
}
