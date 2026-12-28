//! The day's broker tokens: fetched by the desk itself where the owner has set that up in Settings
//! (`feeds::auto_token`), asked for again and again where not, and told when they work.
//!
//! One place renews: the main desk. What it gets goes into the same private broker file a typed token goes into, so
//! every index's engine and the other server read it from there as before. The login's own secrets (client id, PIN,
//! authenticator secret) stay in a private file of this desk alone: they are never sent to the other server, never shown
//! again on the page, never logged.

use std::path::PathBuf;
use std::sync::Arc;

use chrono::{Duration, NaiveTime};
use dcore::calendar;
use dcore::clock::{date_iso, dt_iso_seconds, parse_dt, session_bounds, Dt};
use dcore::private_files::{broker_file, write_private};
use dcore::tgfmt as tg;
use feeds::auto_token::{self as at, Refused};
use feeds::groww::{GrowwHttp, UreqGrowwHttp};
use serde_json::{json, Map, Value};
use server::DeskError;

use crate::state::DeskState;

/// INDstocks' token ends at 07:00 and Groww's at 06:00: from here on a new one is asked for.
const FROM: (u32, u32) = (7, 5);
/// The first warning, before the market opens, and how often it is said again.
const WARN_BEFORE_OPEN_MINUTES: i64 = 45;
const WARN_EVERY_MINUTES: i64 = 15;
const WARN_EVERY_MINUTES_IN_SESSION: i64 = 60;
/// After a failure of the network or the broker the next try waits this long, and this many tries make a day.
const AGAIN_MINUTES: i64 = 5;
const MOST_A_DAY: i64 = 12;
/// INDstocks gives one token a minute.
const LEAST_SECONDS: i64 = 65;

/// The brokers with a login the desk can do, and what each needs: (field, what the page calls it).
const BROKERS: [(&str, &str, &[(&str, &str)]); 2] = [
    ("indstocks", "INDstocks", &[("client_id", "Client id"), ("mpin", "PIN"), ("totp_secret", "Authenticator secret")]),
    ("groww", "Groww", &[("api_key", "TOTP API key"), ("totp_secret", "Authenticator secret")]),
];

fn hm((h, m): (u32, u32)) -> NaiveTime {
    NaiveTime::from_hms_opt(h, m, 0).expect("a time")
}

fn text(v: &Value, k: &str) -> String {
    v.get(k).and_then(Value::as_str).unwrap_or("").trim().to_string()
}

impl DeskState {
    fn login_file(&self, kind: &str) -> Option<PathBuf> {
        broker_file(&self.db_path, kind)
    }

    fn login_read(&self, kind: &str) -> Value {
        self.login_file(kind).and_then(|p| std::fs::read_to_string(p).ok()).and_then(|t| serde_json::from_str(&t).ok()).unwrap_or(json!({}))
    }

    fn login_write(&self, kind: &str, v: &Value) -> Result<(), DeskError> {
        let p = self.login_file(kind).ok_or_else(|| DeskError::bad("this desk keeps no files"))?;
        // whole or not at all: a half-written login would look like a wrong one
        let tmp = p.with_extension("tmp");
        write_private(&tmp, &v.to_string()).and_then(|_| std::fs::rename(&tmp, &p)).map_err(|e| DeskError::internal("OSError", e.to_string()))
    }

    /// Whether a broker's token works now, and when it was last renewed here.
    pub(crate) fn token_state(&self, broker: &str) -> String {
        let g = self.inner.lock();
        match broker {
            "indstocks" => g.live_feed.as_ref().and_then(|f| f.token_status()),
            _ => g.groww_trader.as_ref().map(|t| t.token_status(Some(&self.now())).to_string()),
        }
        .unwrap_or_else(|| "missing".into())
    }

    /// GET /data/upkeep/login: which logins are set, never what they are.
    pub(crate) fn login_view(&self) -> Value {
        let (saved, state) = (self.login_read("login"), self.login_read("login-state"));
        let rows: Vec<Value> = BROKERS
            .iter()
            .map(|(key, label, fields)| {
                let have = &saved[*key];
                let st = &state[*key];
                json!({"broker": key, "label": label, "set": fields.iter().all(|(f, _)| !text(have, f).is_empty()),
                       "fields": fields.iter().map(|(f, l)| json!({"name": f, "label": l, "set": !text(have, f).is_empty()})).collect::<Vec<_>>(),
                       "token": self.token_state(key), "state": st["state"], "message": st["message"], "renewed_at": st["renewed_at"], "tried_at": st["tried_at"], "next": st["next"]})
            })
            .collect();
        json!({"logins": rows, "renews_here": !Self::is_engine(), "from": hm(FROM).format("%H:%M").to_string()})
    }

    /// POST /data/upkeep/login: `{broker, client_id, mpin, totp_secret}` saves (an empty field keeps what is saved),
    /// `{broker, action: "remove" | "renew"}`.
    pub(crate) fn login_action(&self, body: &Value, http: &dyn GrowwHttp) -> Result<Value, DeskError> {
        if Self::is_engine() {
            return Err(DeskError::bad("Set the login on the main desk."));
        }
        let broker = text(body, "broker");
        let Some((key, label, fields)) = BROKERS.iter().find(|b| b.0 == broker) else { return Err(DeskError::bad("Pick INDstocks or Groww.")) };
        let mut saved = self.login_read("login");
        let mut state = self.login_read("login-state");
        match text(body, "action").as_str() {
            "remove" => {
                if let Some(m) = saved.as_object_mut() {
                    m.shift_remove(*key);
                }
                self.login_write("login", &saved)?;
                if let Some(m) = state.as_object_mut() {
                    m.shift_remove(*key);
                }
                self.login_write("login-state", &state)?;
            }
            "renew" => {
                if !fields.iter().all(|(f, _)| !text(&saved[*key], f).is_empty()) {
                    return Err(DeskError::bad(format!("The automatic login for {label} is not set.")));
                }
                let last = parse_dt(state[*key]["tried_at"].as_str().unwrap_or(""), &self.cfg);
                if last.is_some_and(|t| (0..LEAST_SECONDS).contains(&(self.now() - t).num_seconds())) {
                    return Err(DeskError::bad("It was tried less than a minute ago. Try again in a minute."));
                }
                self.renew(key, http);
            }
            "" | "save" => {
                let mut row = saved[*key].as_object().cloned().unwrap_or_default();
                for (f, l) in *fields {
                    let v = text(body, f);
                    if v.is_empty() {
                        if row.get(*f).and_then(Value::as_str).unwrap_or("").is_empty() {
                            return Err(DeskError::bad(format!("{l} is missing.")));
                        }
                        continue;
                    }
                    if v.len() > 4096 {
                        return Err(DeskError::bad(format!("{l} is too long.")));
                    }
                    match *f {
                        "totp_secret" => {
                            at::decode_secret(&v).map_err(DeskError::bad)?;
                        }
                        "mpin" if !v.chars().all(|c| c.is_ascii_digit()) => return Err(DeskError::bad("The PIN has digits only.")),
                        _ => {}
                    }
                    row.insert((*f).into(), json!(v));
                }
                saved[*key] = Value::Object(row);
                self.login_write("login", &saved)?;
                state[*key] = json!({});
                self.login_write("login-state", &state)?;
            }
            _ => return Err(DeskError::bad("unknown action")),
        }
        Ok(self.login_view())
    }

    /// One try at a broker's token. What came of it is kept for the page and the next try.
    fn renew(&self, broker: &str, http: &dyn GrowwHttp) {
        let now = self.now();
        let today = date_iso(now.date_naive());
        let saved = self.login_read("login")[broker].clone();
        let mut state = self.login_read("login-state");
        let before = state[broker].clone();
        let tries = if before["day"] == today.as_str() { before["tries"].as_i64().unwrap_or(0) } else { 0 } + 1;
        let mut st = json!({"day": today, "tries": tries, "tried_at": dt_iso_seconds(&now), "renewed_at": before["renewed_at"]});
        // kept before asking: a crash in between must not lead to a try a second
        st["state"] = json!("trying");
        state[broker] = st.clone();
        if self.login_write("login-state", &state).is_err() {
            return;
        }
        let got = at::decode_secret(&text(&saved, "totp_secret")).map_err(Refused::Wrong).and_then(|s| {
            let code = at::code(&s, now.timestamp());
            match broker {
                "indstocks" => at::indstocks(http, &text(&saved, "client_id"), &text(&saved, "mpin"), &code),
                _ => at::groww(http, &text(&saved, "api_key"), &code),
            }
        });
        let label = BROKERS.iter().find(|b| b.0 == broker).map_or(broker, |b| b.1);
        let taken = got.and_then(|token| self.take_token(broker, &token).map_err(|e| Refused::Failed(e.to_string())));
        match taken {
            Ok(()) => {
                st["state"] = json!("ok");
                st["message"] = json!("");
                st["wrong"] = json!(0);
                st["renewed_at"] = json!(dt_iso_seconds(&now));
                self.inner.lock().note(&now, "feed", &format!("{label}: today's token was fetched automatically."), vec![]);
            }
            Err(e) => {
                // a code can be refused because it changed on the way: one more try with the next, then no more, since
                // wrong answers lock the account
                let wrong = before["wrong"].as_i64().unwrap_or(0) + matches!(e, Refused::Wrong(_)) as i64;
                let low = e.text().to_lowercase();
                let stop = matches!(e, Refused::Wrong(_)) && (wrong >= 2 || low.contains("pin") || low.contains("not enabled"));
                let wait = match &e {
                    Refused::Wait(_, s) => Duration::seconds(*s),
                    Refused::Wrong(_) => Duration::seconds(LEAST_SECONDS),
                    Refused::Failed(_) => Duration::minutes(AGAIN_MINUTES),
                };
                st["wrong"] = json!(wrong);
                st["state"] = json!(if stop { "stopped" } else { "waiting" });
                st["message"] = json!(e.text());
                if !stop {
                    st["next"] = json!(dt_iso_seconds(&(now + wait)));
                }
                if stop {
                    let card = tg::Card::new("🔌", &tg::b(&format!("{label}: the automatic login was refused")))
                        .text(e.text())
                        .text("It isn't tried again, because wrong tries lock the account. Enter today's token by hand, and check the login in Settings.")
                        .html();
                    self.notify_text("feed", &card, Some(&format!("token-login-{broker}")), Some(3600.0));
                }
            }
        }
        state[broker] = st;
        if let Err(e) = self.login_write("login-state", &state) {
            log::error!("the login's state was not saved: {e}");
        }
        self.mark_dirty();
    }

    /// A fetched token goes the way of a typed one.
    fn take_token(&self, broker: &str, token: &str) -> Result<(), DeskError> {
        if broker == "indstocks" {
            self.configure_broker_impl(&json!({"action": "connect", "broker": "indstocks", "credentials": {"token": token}, "verify": true}))?;
        } else {
            // the key and secret typed for the other way of logging in stay saved
            let old = self.login_read("groww");
            let mut b = Map::new();
            b.insert("action".into(), json!("connect"));
            b.insert("access_token".into(), json!(token));
            b.insert("api_key".into(), json!(text(&old, "api_key")));
            b.insert("api_secret".into(), json!(text(&old, "api_secret")));
            b.insert("verify".into(), json!(false));
            self.groww_action_impl(&Value::Object(b))?;
        }
        match self.token_state(broker).as_str() {
            "active" => Ok(()),
            other => Err(DeskError::bad(format!("the new token is {other}"))),
        }
    }

    /// Renews what is due: on session days from [`FROM`] to the close, while the token does not work.
    pub fn login_round(&self, http: &dyn GrowwHttp) {
        if Self::is_engine() || self.memory_db() {
            return;
        }
        let now = self.now();
        let day = now.date_naive();
        if !calendar::is_session_day(day, &self.holidays()) || now.time() < hm(FROM) || now >= session_bounds(day, &self.cfg).1 {
            return;
        }
        let saved = self.login_read("login");
        for (key, _, fields) in &BROKERS {
            if !fields.iter().all(|(f, _)| !text(&saved[*key], f).is_empty()) || self.token_state(key) == "active" {
                continue;
            }
            let st = self.login_read("login-state")[*key].clone();
            let same_day = st["day"] == date_iso(day).as_str();
            let at = |k: &str| parse_dt(st[k].as_str().unwrap_or(""), &self.cfg);
            if st["state"] == "stopped" || (same_day && st["tries"].as_i64().unwrap_or(0) >= MOST_A_DAY) {
                continue;
            }
            if at("next").is_some_and(|t| now < t) || at("tried_at").is_some_and(|t| (0..LEAST_SECONDS).contains(&(now - t).num_seconds())) {
                continue;
            }
            // it worked and was ended by somebody else's login: taking it back at once would go on all day
            if at("renewed_at").is_some_and(|t| t.date_naive() == day && now - t < Duration::minutes(WARN_EVERY_MINUTES)) {
                continue;
            }
            self.renew(key, http);
        }
    }

    // ---- warnings ------------------------------------------------------------------------------------------------------

    /// While a token is missing on a session day: every quarter of an hour from 45 minutes before the open to the close,
    /// and once when it works again. (An index's engine says it on its own page only: the main desk tells.)
    pub(crate) fn warn_tokens(&self) {
        let now = self.now();
        let day = now.date_naive();
        if !calendar::is_session_day(day, &self.holidays()) {
            return;
        }
        let (open, close) = session_bounds(day, &self.cfg);
        let mut bad: Vec<(&str, String)> = vec![];
        for (key, label, _) in &BROKERS {
            // Groww's token matters to real orders alone
            if *key == "groww" && !self.live_orders {
                continue;
            }
            let s = self.token_state(key);
            if s != "active" {
                bad.push((label, s));
            }
        }
        let warned = self.upkeep.lock().warned;
        if bad.is_empty() {
            if warned.is_some() {
                self.upkeep.lock().warned = None;
                let card = tg::Card::new("✅", &tg::b("The broker token works")).text("Live prices are back. Trades that were open are gone through from where prices stopped.").foot(&now.format("%H:%M").to_string()).html();
                self.notify_text("feed", &card, Some("token-works"), Some(60.0));
            }
            return;
        }
        // a desk that never had a login is told once a day, not every quarter of an hour
        let used = self.login_read("broker")["credentials"].as_object().is_some_and(|m| !m.is_empty()) || !self.login_read("login")["indstocks"].is_null();
        // every 15 minutes before the open, while it can still be fixed in time; then once an hour, so a day
        // without the token is not a message every quarter of an hour all session
        let every = if !used { 20 * 60 } else if now <= open { WARN_EVERY_MINUTES } else { WARN_EVERY_MINUTES_IN_SESSION };
        if now < open - Duration::minutes(WARN_BEFORE_OPEN_MINUTES) || now > close || warned.is_some_and(|t| now - t < Duration::minutes(every) && t <= now) {
            return;
        }
        self.upkeep.lock().warned = Some(now);
        let names: Vec<&str> = bad.iter().map(|b| b.0).collect();
        let state = self.login_read("login-state");
        let mut card = tg::Card::new("🔌", &tg::b(&format!("No {} token for today", names.join(" or "))));
        card = card.text(if now < open { "Enter it on the desk before the market opens; every index uses it." } else { "Enter it on the desk. Until then no price comes in: stops are not watched and nothing opens." });
        for (key, label, _) in BROKERS.iter().filter(|b| names.contains(&b.1)) {
            let why = text(&state[*key], "message");
            if !why.is_empty() {
                card = card.text(&format!("{label}'s automatic login said: {why}"));
            }
        }
        if used {
            card = card.text(if now < open { "This comes every 15 minutes until the open, then once an hour, until it works." } else { "This comes once an hour until it works." });
        }
        let card = card.foot(&now.format("%H:%M").to_string()).html();
        self.notify_text("feed", &card, Some(&format!("token-missing-{}", now.timestamp() / 60)), None);
    }

    /// The main desk has its token: do the other servers' engines too? They read it from a copy that is sent every ten
    /// seconds. Said after three rounds in a row without it.
    pub fn check_other_servers(&self) {
        let now = self.now();
        let Some(hosted) = self.hosted.lock().clone() else { return };
        if self.token_state("indstocks") != "active" || !calendar::is_session_day(now.date_naive(), &self.holidays()) {
            self.upkeep.lock().other_misses = 0;
            return;
        }
        let without: Vec<String> = hosted
            .entries
            .iter()
            .filter(|h| h.host != "127.0.0.1" && h.host != "localhost")
            .filter(|h| {
                // one that does not answer is `indices::EngineWatch`'s business
                let Ok(up) = server::hosted::fetch(&h.host, h.port, "GET", "/data/broker", &[], b"", &hosted.internal_key) else { return false };
                let v: Value = serde_json::from_slice(&up.body).unwrap_or(Value::Null);
                up.status == 200 && v["status"]["token_status"].as_str().is_some_and(|s| s != "active")
            })
            .map(|h| h.label.clone())
            .collect();
        let n = {
            let mut u = self.upkeep.lock();
            u.other_misses = if without.is_empty() { 0 } else { u.other_misses + 1 };
            u.other_misses
        };
        if n >= 3 {
            let card = tg::Card::new("🔌", &tg::b("Server 2 has no broker token"))
                .text(&format!("The main desk's token works, but {} did not get it.", without.join(", ")))
                .text("On server 1: sudo systemctl restart optiondesk-engines-sync")
                .html();
            self.notify_text("feed", &card, Some("token-server2"), Some(1800.0));
        }
    }

    // ---- the other server ------------------------------------------------------------------------------------------------

    /// On server 2 the Bank Nifty engine watches server 1, which sends a sign of life with its settings every ten seconds
    /// (deploy/engines_server2/engines_sync.sh). Nobody else would say that the main desk is gone.
    pub(crate) fn watch_server1(&self) {
        if !Self::is_engine() || dcore::underlyings::active().key != "banknifty" {
            return;
        }
        let file = self.shared_dir().join(SERVER1_FILE);
        let seen = std::fs::metadata(&file).and_then(|m| m.modified()).ok().and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok()).map(|d| d.as_secs_f64());
        let desk_ok = std::fs::read_to_string(&file).ok().and_then(|t| serde_json::from_str::<Value>(&t).ok()).is_none_or(|v| v["desk"] != "down");
        let said = self.upkeep.lock().server1.round(seen, desk_ok, (self.wall)(), &self.now());
        if let Some((key, html)) = said {
            self.notify_text("alerts", &html, Some(&key), Some(0.0));
        }
    }
}

/// Written into the desks' shared folder on server 2 by engines-sync-recv.
pub const SERVER1_FILE: &str = "server1.json";
/// Server 1 is called silent after this long, and its desk down after this long (a restart takes a few minutes).
const SILENT_SECONDS: f64 = 180.0;
const DESK_DOWN_SECONDS: f64 = 420.0;
const REMIND_SECONDS: f64 = 3600.0;

/// What server 2 thinks of server 1.
#[derive(Debug, Default)]
pub struct Server1Watch {
    down_since: Option<f64>,
    told: Option<f64>,
}

impl Server1Watch {
    /// `seen`: when the last sign of life came (None: this server never got one). Returns a message to send.
    pub fn round(&mut self, seen: Option<f64>, desk_ok: bool, wall: f64, now: &Dt) -> Option<(String, String)> {
        let seen = seen?;
        // at night nobody needs to be woken for paper trades
        if !(hm((7, 0))..=hm((22, 0))).contains(&now.time()) {
            return None;
        }
        let silent = wall - seen > SILENT_SECONDS;
        let hhmm = |t: f64| (*now - Duration::seconds((wall - t) as i64)).format("%H:%M").to_string();
        if !silent && desk_ok {
            let was = self.told.take().and(self.down_since.take());
            self.down_since = None;
            return was.map(|t| ("server1-back".into(), tg::Card::new("✅", &tg::b("Server 1 answers again")).text(&format!("It was down from {}. The desk goes through what it missed by itself.", hhmm(t))).foot("Server 2").html()));
        }
        let since = *self.down_since.get_or_insert(if silent { seen } else { wall });
        if !silent && wall - since < DESK_DOWN_SECONDS {
            return None;
        }
        if self.told.is_some_and(|t| wall - t < REMIND_SECONDS) {
            return None;
        }
        self.told = Some(wall);
        let (head, how) = if silent {
            ("Server 1 is not answering", "Look at it in the Oracle console and start it if it is stopped.")
        } else {
            ("The desk on server 1 is down", "The server itself answers. On it: sudo systemctl restart optionselling-desk")
        };
        let card = tg::Card::new("⚠️", &tg::b(&format!("{head} since {}", hhmm(since))))
            .text("The page, the Nifty books and your simulator trades wait for it. The other indices on server 2 carry on.")
            .text(how)
            .foot("Server 2")
            .html();
        Some(("server1-down".into(), card))
    }
}

/// The real way to the brokers.
pub fn real_http() -> Arc<dyn GrowwHttp> {
    Arc::new(UreqGrowwHttp)
}
