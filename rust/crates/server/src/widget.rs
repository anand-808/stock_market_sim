//! GET /api/widget-summary: the one data route open without a login, for a phone widget (which can hold no key).
//!
//! Everything it says is in [`WidgetStatus`]: a fixed list of fields. About trades it has four sums over every F&O
//! paper book, and no single trade, book, index, broker or thing of this machine.
//! Never build the answer from a desk payload; a new field is a new member here, and a public one.
//!
//! It is off unless [`crate::ServerOptions::widget_summary`] is set; then only GET is answered, each address gets
//! [`LIMIT`] requests a minute, and every answer comes from a copy at most [`CACHE_FOR`] old, so strangers
//! cannot make the desk work.

use std::collections::{HashMap, VecDeque};
use std::net::IpAddr;
use std::time::{Duration, Instant};

use parking_lot::Mutex;
use serde_json::json;

use crate::http1::Request;
use crate::webui::DeskError;

pub const PATH: &str = "/api/widget-summary";
pub const CACHE_FOR: Duration = Duration::from_secs(30);
pub const LIMIT: usize = 30;
pub const WINDOW: Duration = Duration::from_secs(60);
/// A copy whose refresh is still running is served this long; after that the desk counts as not answering.
const STALE_FOR: Duration = Duration::from_secs(90);
/// Addresses remembered at once (bounds memory); past it, new ones share one allowance.
const MAX_CLIENTS: usize = 4096;

/// The F&O paper books of every index together, in whole rupees. Stocks are not in it.
#[derive(Clone, Debug, PartialEq)]
pub struct FnoSummary {
    /// booked since the books began, and what the open positions stand at
    pub total_pnl: i64,
    /// booked today
    pub today_pnl: i64,
    pub open_positions: i64,
    pub closed_today: i64,
}

/// Everything the public answer says.
#[derive(Clone, Debug, PartialEq)]
pub struct WidgetStatus {
    pub market_open: bool,
    pub desk_running: bool,
    /// None (null) while an index's numbers are missing: never a sum of only some
    pub fno: Option<FnoSummary>,
    /// ISO time with its offset
    pub updated_at: String,
}

impl WidgetStatus {
    fn body(&self) -> Vec<u8> {
        json!({
            "market": if self.market_open { "open" } else { "closed" },
            "desk": if self.desk_running { "running" } else { "starting" },
            "fno": self.fno.as_ref().map(|f| json!({
                "total_pnl": f.total_pnl,
                "today_pnl": f.today_pnl,
                "open_positions": f.open_positions,
                "closed_today": f.closed_today,
            })),
            "updated_at": self.updated_at,
        })
        .to_string()
        .into_bytes()
    }
}

#[derive(Default)]
pub struct Widget {
    /// when it was built, and the answer (None: the desk could not say)
    copy: Mutex<Option<(Instant, Option<Vec<u8>>)>>,
    refreshing: Mutex<()>,
    clients: Mutex<HashMap<Option<IpAddr>, VecDeque<Instant>>>,
}

impl Widget {
    /// The answer's JSON, None when there is none to give. One request at a time asks the desk; the others get
    /// the copy, and a failure is kept as long as an answer is.
    pub fn answer(&self, now: Instant, ask: impl FnOnce() -> Result<WidgetStatus, DeskError>) -> Option<Vec<u8>> {
        let kept = |limit: Duration| self.copy.lock().as_ref().filter(|(at, _)| now.saturating_duration_since(*at) < limit).map(|(_, b)| b.clone());
        if let Some(body) = kept(CACHE_FOR) {
            return body;
        }
        let Some(_one) = self.refreshing.try_lock() else { return kept(STALE_FOR).flatten() };
        if let Some(body) = kept(CACHE_FOR) {
            return body; // refreshed while this request came here
        }
        let body = match ask() {
            Ok(s) => Some(s.body()),
            Err(e) => {
                log::error!("widget summary failed: {}", e.with_kind());
                None
            }
        };
        *self.copy.lock() = Some((now, body.clone()));
        body
    }

    /// Counts a request of this address: None when it may go on, else the seconds to wait.
    pub fn over_limit(&self, client: Option<IpAddr>, now: Instant) -> Option<u64> {
        let mut clients = self.clients.lock();
        let mut key = client.map(bucket);
        if clients.len() >= MAX_CLIENTS && !clients.contains_key(&key) {
            clients.retain(|_, seen| seen.back().is_some_and(|t| now.saturating_duration_since(*t) < WINDOW));
            if clients.len() >= MAX_CLIENTS {
                key = None;
            }
        }
        let seen = clients.entry(key).or_default();
        while seen.front().is_some_and(|t| now.saturating_duration_since(*t) >= WINDOW) {
            seen.pop_front();
        }
        if seen.len() >= LIMIT {
            let wait = WINDOW.saturating_sub(now.saturating_duration_since(seen[0]));
            return Some(wait.as_secs() + 1);
        }
        seen.push_back(now);
        None
    }
}

/// An IPv6 customer holds a whole /64, so that counts as one address.
fn bucket(ip: IpAddr) -> IpAddr {
    match ip.to_canonical() {
        IpAddr::V6(v6) => IpAddr::V6((u128::from(v6) & !(u64::MAX as u128)).into()),
        v4 => v4,
    }
}

/// Who asked. Behind Caddy (a connection from this machine) that is the last X-Forwarded-For entry, the one Caddy
/// wrote itself; anything before it is only what the client claimed. A direct connection's header is not read.
pub fn client_ip(peer: Option<&str>, req: &Request) -> Option<IpAddr> {
    let peer: Option<IpAddr> = peer.and_then(|p| p.parse().ok());
    if !peer.is_some_and(|p| p.to_canonical().is_loopback()) {
        return peer;
    }
    let forwarded = req.headers.iter().rev().find(|(n, _)| n.eq_ignore_ascii_case("X-Forwarded-For"));
    forwarded.and_then(|(_, v)| v.rsplit(',').next()).and_then(|v| v.trim().parse().ok()).or(peer)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn status() -> Result<WidgetStatus, DeskError> {
        Ok(WidgetStatus { market_open: true, desk_running: true, fno: None, updated_at: "2026-12-24T10:00:00+05:30".into() })
    }

    #[test]
    fn the_copy_lasts_thirty_seconds_and_failures_are_kept_too() {
        let (w, t) = (Widget::default(), Instant::now());
        let first = w.answer(t, status).unwrap();
        assert_eq!(w.answer(t + Duration::from_secs(29), || panic!("asked the desk")).unwrap(), first);
        assert_eq!(w.answer(t + Duration::from_secs(30), || Err(DeskError::internal("KeyError", "/opt/x"))), None);
        assert_eq!(w.answer(t + Duration::from_secs(59), || panic!("asked the desk")), None);
        assert!(w.answer(t + Duration::from_secs(60), status).is_some());
    }

    #[test]
    fn a_slow_refresh_holds_nobody_up() {
        let (w, t) = (Widget::default(), Instant::now());
        let first = w.answer(t, status);
        let _busy = w.refreshing.lock();
        assert_eq!(w.answer(t + Duration::from_secs(40), || panic!("asked twice")), first);
        assert_eq!(w.answer(t + Duration::from_secs(90), || panic!("asked twice")), None);
    }

    #[test]
    fn thirty_in_any_minute_for_each_address() {
        let (w, t) = (Widget::default(), Instant::now());
        let ip = |s: &str| Some(s.parse::<IpAddr>().unwrap());
        let s = Duration::from_secs;
        for i in 0..30 {
            assert_eq!(w.over_limit(ip("203.0.113.7"), t + s(i)), None);
        }
        assert_eq!(w.over_limit(ip("203.0.113.7"), t + s(30)), Some(31));
        assert_eq!(w.over_limit(ip("::ffff:203.0.113.7"), t + s(59)), Some(2));
        assert_eq!(w.over_limit(ip("203.0.113.8"), t + s(59)), None);
        assert_eq!(w.over_limit(ip("203.0.113.7"), t + s(60)), None); // one slot is free again, not thirty
        assert!(w.over_limit(ip("203.0.113.7"), t + s(60)).is_some());
        for i in 0..30 {
            assert_eq!(w.over_limit(ip(&format!("2001:db8::{i:x}")), t), None);
        }
        assert!(w.over_limit(ip("2001:db8::ffff"), t).is_some());
        assert_eq!(w.over_limit(ip("2001:db8:0:1::1"), t), None);
    }

    #[test]
    fn many_addresses_do_not_grow_memory() {
        let (w, t) = (Widget::default(), Instant::now());
        for i in 0..MAX_CLIENTS as u32 + 500 {
            w.over_limit(Some(IpAddr::V4(i.into())), t);
        }
        assert_eq!(w.clients.lock().len(), MAX_CLIENTS + 1);
        w.over_limit(Some(IpAddr::V4(9_999_999.into())), t + WINDOW);
        assert_eq!(w.clients.lock().len(), 1);
    }
}
