//! Step 15: news and sentiment signal (news.py).
//!
//! 1. Event calendar as rules and features ([`calendar_features`]), holidays from the calendar.
//! 2. Headlines tagged by topic and importance and scored for sentiment (-1 to +1) with a small, transparent
//!    word list that a JSON file can extend; kept in the SQLite and collected from a feed.
//! 3. Live alerts ([`NewsSL`]): a major headline tightens risk at once (SLs tightened once a session, open-risk
//!    selling trades optionally exited, new trades paused). News only ever reduces risk.

use crate::telemetry::{Collector, Feed, TelemetryStore};
use crate::util::{py_str, Result, StoreError};
use chrono::{Duration, NaiveDate, NaiveTime, Timelike};
use dcore::clock::{combine, date_iso, dt_iso, localize, next_operating_day, seconds_between, Dt, Holidays};
use dcore::model::{Event, EVENT_CATEGORIES};
use dcore::num::{py_mod, py_round, py_sum};
use dcore::pyrand::PyRandom;
use dcore::Settings;
use indexmap::IndexMap;
use once_cell::sync::Lazy;
use rusqlite::params;
use serde_json::{json, Map, Value};
use std::collections::{BTreeSet, HashSet};
use std::path::Path;
use std::sync::Arc;

// --------------------------------------------------------------------------------------------
// Word lists
// --------------------------------------------------------------------------------------------

/// Word lists: topics (in order), positive, negative, negators and intensifiers.
#[derive(Clone, Debug, PartialEq)]
pub struct Lexicon {
    pub topics: Vec<(String, Vec<String>)>,
    pub positive: Vec<String>,
    pub negative: Vec<String>,
    pub negators: Vec<String>,
    pub intensifiers: Vec<String>,
}

fn words(list: &[&str]) -> Vec<String> {
    list.iter().map(|w| w.to_string()).collect()
}

static DEFAULT_LEXICON: Lazy<Lexicon> = Lazy::new(|| Lexicon {
    topics: vec![
        (
            "rbi".into(),
            words(&["policy rate", "rate decision", "monetary policy", "central bank", "inflation", "rate hike", "rate cut", "policy meeting"]),
        ),
        ("fed".into(), words(&["overseas central bank", "foreign rates", "treasury yields", "dollar", "overseas policy"])),
        ("budget".into(), words(&["fiscal", "spending plan", "tax", "deficit", "budget", "borrowing plan"])),
        ("results".into(), words(&["earnings", "quarterly results", "revenue", "guidance", "results"])),
        (
            "global".into(),
            words(&[
                "war", "conflict", "oil", "crude", "tariff", "tariffs", "sanctions", "recession", "pandemic", "crisis", "default",
                "geopolitical", "attack",
            ]),
        ),
        ("holiday".into(), words(&["holiday", "closed for", "market closed"])),
    ],
    positive: words(&[
        "surge", "surges", "rally", "rallies", "profit", "profits", "rise", "rises", "rebound", "beat", "beats", "upgrade", "upgrades",
        "eases", "easing", "boost", "boosts", "strong", "stronger", "recovery", "optimism", "approves", "deal", "stimulus", "cools",
        "ceasefire", "relief", "record high", "jump", "jumps", "soar", "soars", "calm",
    ]),
    negative: words(&[
        "fall", "falls", "drop", "drops", "plunge", "plunges", "crash", "slump", "slumps", "miss", "misses", "downgrade", "downgrades",
        "war", "attack", "sanctions", "tariff", "tariffs", "hike", "default", "crisis", "fear", "fears", "weak", "weaker", "recession",
        "selloff", "collapse", "probe", "ban", "halt", "escalates", "tension", "tensions", "slides", "tumble", "tumbles", "panic", "shock",
    ]),
    negators: words(&["not", "no", "fails to", "without", "denies"]),
    intensifiers: words(&[
        "sharply", "record", "massive", "unexpected", "emergency", "biggest", "surprise", "shock", "crash", "plunge", "plunges", "panic", "war",
    ]),
});

/// `DEFAULT_LEXICON`.
pub fn default_lexicon() -> &'static Lexicon {
    &DEFAULT_LEXICON
}

/// `BASE_IMPORTANCE`.
pub fn base_importance(topic: &str) -> i64 {
    match topic {
        "rbi" | "budget" => 3,
        "fed" | "results" | "global" => 2,
        _ => 1,
    }
}

fn string_list(v: Option<&Value>) -> Vec<String> {
    match v {
        Some(Value::Array(a)) => a.iter().map(py_str).collect(),
        _ => vec![],
    }
}

/// The default word lists, extended (not replaced) by a JSON file when given.
pub fn load_lexicon(path: Option<&Path>) -> Result<Lexicon> {
    let mut lex = DEFAULT_LEXICON.clone();
    if let Some(path) = path {
        let text = std::fs::read_to_string(path)?;
        let extra: Value = crate::util::py_loads(&text).map_err(StoreError::Value)?;
        if let Some(Value::Object(topics)) = extra.get("topics") {
            for (topic, ws) in topics {
                if !EVENT_CATEGORIES.contains(&topic.as_str()) {
                    return Err(StoreError::Value(format!("topic must be one of {EVENT_CATEGORIES:?}")));
                }
                let ws = string_list(Some(ws));
                match lex.topics.iter_mut().find(|(t, _)| t == topic) {
                    Some((_, list)) => list.extend(ws),
                    None => lex.topics.push((topic.clone(), ws)),
                }
            }
        }
        lex.positive.extend(string_list(extra.get("positive")));
        lex.negative.extend(string_list(extra.get("negative")));
        lex.negators.extend(string_list(extra.get("negators")));
        lex.intensifiers.extend(string_list(extra.get("intensifiers")));
    }
    Ok(lex)
}

// --------------------------------------------------------------------------------------------
// Stage 2: headlines, tags and sentiment
// --------------------------------------------------------------------------------------------

#[derive(Clone, Debug, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct NewsItem {
    /// When the headline reached us (often after the move itself).
    pub ts: Dt,
    pub headline: String,
    pub source: String,
    pub topic: String,
    /// 1 low, 2 medium, 3 high.
    pub importance: i64,
    /// -1 (adverse) to +1 (favourable for the market).
    pub sentiment: f64,
    pub tags: Vec<String>,
}

impl NewsItem {
    pub fn new(ts: Dt, headline: &str) -> NewsItem {
        NewsItem {
            ts,
            headline: headline.into(),
            source: "manual".into(),
            topic: "other".into(),
            importance: 1,
            sentiment: 0.0,
            tags: vec![],
        }
    }

    pub fn to_dict(&self) -> Value {
        json!({"ts": dt_iso(&self.ts), "headline": self.headline, "source": self.source, "topic": self.topic,
               "importance": self.importance, "sentiment": self.sentiment, "tags": self.tags})
    }

    pub fn from_dict(d: &Value, cfg: &Settings) -> Result<NewsItem> {
        let ts_text = py_str(d.get("ts").ok_or_else(|| StoreError::Key("ts".into()))?);
        let ts = dcore::clock::parse_dt(&ts_text, cfg)
            .ok_or_else(|| StoreError::Value(format!("Invalid isoformat string: '{ts_text}'")))?;
        let headline = py_str(d.get("headline").ok_or_else(|| StoreError::Key("headline".into()))?);
        let truthy = |k: &str| d.get(k).filter(|v| dcore::pyjson::truthy(v));
        let tags = match d.get("tags") {
            Some(Value::String(t)) if t.starts_with('[') => string_list(Some(&crate::util::py_loads(t).map_err(StoreError::Value)?)),
            Some(Value::String(t)) => t.split(',').filter(|x| !x.is_empty()).map(str::to_string).collect(),
            Some(Value::Array(_)) => string_list(d.get("tags")),
            _ => vec![],
        };
        let importance = match truthy("importance") {
            None => 1,
            Some(v) => v.as_i64().or_else(|| py_str(v).trim().parse().ok()).ok_or_else(|| StoreError::Value("bad importance".into()))?,
        };
        let sentiment = match truthy("sentiment") {
            None => 0.0,
            Some(v) => v.as_f64().or_else(|| crate::util::py_float(&py_str(v))).ok_or_else(|| StoreError::Value("bad sentiment".into()))?,
        };
        Ok(NewsItem {
            ts: localize(ts, cfg),
            headline,
            source: truthy("source").map(py_str).unwrap_or_else(|| "manual".into()),
            topic: truthy("topic").map(py_str).unwrap_or_else(|| "other".into()),
            importance,
            sentiment,
            tags,
        })
    }
}

fn is_word_char(c: char) -> bool {
    c.is_ascii_lowercase() || c.is_ascii_digit()
}

/// `_has(text, phrase)`: the phrase with no letter or digit (a-z, 0-9) right before or after it.
pub fn has_phrase(text: &str, phrase: &str) -> bool {
    if phrase.is_empty() {
        return true;
    }
    let mut from = 0;
    while let Some(pos) = text[from..].find(phrase) {
        let start = from + pos;
        let end = start + phrase.len();
        let before_ok = text[..start].chars().next_back().map(|c| !is_word_char(c)).unwrap_or(true);
        let after_ok = text[end..].chars().next().map(|c| !is_word_char(c)).unwrap_or(true);
        if before_ok && after_ok {
            return true;
        }
        from = start + text[start..].chars().next().map(char::len_utf8).unwrap_or(1);
        if from > text.len() {
            break;
        }
    }
    false
}

/// What `score_headline` decided.
#[derive(Clone, Debug, PartialEq)]
pub struct Score {
    pub topic: String,
    pub importance: i64,
    pub sentiment: f64,
    pub tags: Vec<String>,
}

impl Score {
    pub fn to_json(&self) -> Value {
        json!({"topic": self.topic, "importance": self.importance, "sentiment": self.sentiment, "tags": self.tags})
    }
}

/// Topic, importance (1 to 3), sentiment (-1 to +1) and the words that decided them.
pub fn score_headline(headline: &str, lexicon: Option<&Lexicon>) -> Score {
    let lex = lexicon.unwrap_or(&DEFAULT_LEXICON);
    let text = format!(" {} ", headline.to_lowercase());
    let (mut best, mut hits) = ("other".to_string(), 0usize);
    let mut tags: Vec<String> = vec![];
    for (topic, ws) in &lex.topics {
        let found: Vec<&String> = ws.iter().filter(|w| has_phrase(&text, w)).collect();
        if found.len() > hits {
            best = topic.clone();
            hits = found.len();
        }
        tags.extend(found.into_iter().cloned());
    }
    let pos: Vec<&String> = lex.positive.iter().filter(|w| has_phrase(&text, w)).collect();
    let neg: Vec<&String> = lex.negative.iter().filter(|w| has_phrase(&text, w)).collect();
    let negated = lex.negators.iter().any(|n| has_phrase(&text, n));
    let intense: Vec<&String> = lex.intensifiers.iter().filter(|w| has_phrase(&text, w)).collect();
    let mut raw = pos.len() as i64 - neg.len() as i64;
    if negated {
        raw = -raw;
    }
    let sentiment = if raw != 0 { (raw as f64 * (0.6 + 0.3 * intense.len() as f64)).tanh() } else { 0.0 };
    let importance = 3.min(base_importance(&best) + if intense.is_empty() { 0 } else { 1 });
    let all: BTreeSet<String> = tags.into_iter().chain(pos.into_iter().cloned()).chain(neg.into_iter().cloned()).chain(intense.into_iter().cloned()).collect();
    Score { topic: best, importance, sentiment: py_round(sentiment, 3), tags: all.into_iter().collect() }
}

/// Score a headline; a given importance or topic overrides the scored one.
#[allow(clippy::too_many_arguments)]
pub fn make_item(
    ts: &Dt,
    headline: &str,
    source: &str,
    importance: Option<i64>,
    topic: Option<&str>,
    lexicon: Option<&Lexicon>,
    cfg: &Settings,
) -> Result<NewsItem> {
    let headline = headline.trim();
    if headline.is_empty() {
        return Err(StoreError::Value("headline is empty".into()));
    }
    if headline.chars().count() > 400 {
        return Err(StoreError::Value("headline is longer than 400 characters".into()));
    }
    if let Some(i) = importance {
        if !(1..=3).contains(&i) {
            return Err(StoreError::Value("importance must be 1, 2 or 3".into()));
        }
    }
    if let Some(t) = topic {
        if !EVENT_CATEGORIES.contains(&t) {
            return Err(StoreError::Value(format!("topic must be one of {EVENT_CATEGORIES:?}")));
        }
    }
    let s = score_headline(headline, lexicon);
    Ok(NewsItem {
        ts: localize(*ts, cfg),
        headline: headline.to_string(),
        source: source.to_string(),
        topic: topic.filter(|t| !t.is_empty()).map(str::to_string).unwrap_or(s.topic),
        importance: importance.filter(|i| *i != 0).unwrap_or(s.importance),
        sentiment: s.sentiment,
        tags: s.tags,
    })
}

/// Headlines from CSV (columns ts, headline and optionally source, importance, topic) or JSON lines.
pub fn load_news(path: &Path, lexicon: Option<&Lexicon>, cfg: &Settings) -> Result<Vec<NewsItem>> {
    let text = std::fs::read_to_string(path)?;
    let ext = path.extension().and_then(|e| e.to_str()).unwrap_or("").to_lowercase();
    let mut rows: Vec<Map<String, Value>> = vec![];
    if ext == "jsonl" || ext == "json" {
        for line in text.lines() {
            if !line.trim().is_empty() {
                match crate::util::py_loads(line).map_err(StoreError::Value)? {
                    Value::Object(m) => rows.push(m),
                    _ => return Err(StoreError::Value("every row needs ts and headline".into())),
                }
            }
        }
    } else {
        for rec in crate::util::dict_reader(&text).1 {
            rows.push(rec.into_iter().map(|(k, v)| (k, v.map(Value::String).unwrap_or(Value::Null))).collect());
        }
    }
    let stem = path.file_stem().and_then(|s| s.to_str()).unwrap_or("").to_string();
    let mut out = vec![];
    for r in rows {
        let ok = |k: &str| r.get(k).filter(|v| dcore::pyjson::truthy(v));
        let (Some(ts), Some(headline)) = (ok("ts"), ok("headline")) else {
            return Err(StoreError::Value("every row needs ts and headline".into()));
        };
        let ts_text = py_str(ts);
        let ts = dcore::clock::parse_dt(&ts_text, cfg)
            .ok_or_else(|| StoreError::Value(format!("Invalid isoformat string: '{ts_text}'")))?;
        let importance = match r.get("importance") {
            None | Some(Value::Null) => None,
            Some(Value::String(s)) if s.is_empty() => None,
            Some(v) => Some(
                v.as_i64()
                    .or_else(|| py_str(v).trim().parse().ok())
                    .ok_or_else(|| StoreError::Value(format!("invalid literal for int() with base 10: '{}'", py_str(v))))?,
            ),
        };
        let source = ok("source").map(py_str).unwrap_or_else(|| stem.clone());
        let topic = ok("topic").map(py_str);
        out.push(make_item(&ts, &py_str(headline), &source, importance, topic.as_deref(), lexicon, cfg)?);
    }
    out.sort_by_key(|i| i.ts);
    Ok(out)
}

#[derive(Clone, Debug, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct NewsRules {
    /// A headline is major at this importance ...
    pub min_importance: i64,
    /// ... with at least this much sentiment either way.
    pub min_sentiment: f64,
    /// Features and the evaluator look back this far.
    pub window_hours: f64,
    /// Live alert: SL moves to this share of the way from P and L now to the old SL (once a session).
    pub sl_keep: f64,
    /// Live alert: exit open-risk selling trades at once.
    pub exit_open_risk: bool,
    /// Live alert: no new trades for this long.
    pub pause_hours: f64,
    /// When the pause ends the SL returns to its level before the alert.
    pub restore_after: bool,
}

impl Default for NewsRules {
    fn default() -> Self {
        NewsRules {
            min_importance: 3,
            min_sentiment: 0.3,
            window_hours: 6.0,
            sl_keep: 0.5,
            exit_open_risk: false,
            pause_hours: 2.0,
            restore_after: true,
        }
    }
}

impl NewsRules {
    /// `__post_init__`'s checks.
    pub fn validated(self) -> Result<NewsRules> {
        if !(1..=3).contains(&self.min_importance) {
            return Err(StoreError::Value("min_importance must be 1, 2 or 3".into()));
        }
        if !(0.0 < self.sl_keep && self.sl_keep <= 1.0) {
            return Err(StoreError::Value("sl_keep must be in (0, 1]".into()));
        }
        Ok(self)
    }
}

pub fn is_major(item: &NewsItem, rules: Option<&NewsRules>) -> bool {
    let d = NewsRules::default();
    let rules = rules.unwrap_or(&d);
    item.importance >= rules.min_importance && item.sentiment.abs() >= rules.min_sentiment
}

/// Headline count, major alerts, importance-weighted sentiment and the latest major headline in the window.
pub fn news_features(items: &[NewsItem], now: &Dt, rules: Option<&NewsRules>) -> Value {
    let d = NewsRules::default();
    let rules = rules.unwrap_or(&d);
    let start = *now - Duration::microseconds((rules.window_hours * 3600.0 * 1e6).round() as i64);
    let recent: Vec<&NewsItem> = items.iter().filter(|i| start < i.ts && i.ts <= *now).collect();
    let majors: Vec<&&NewsItem> = recent.iter().filter(|i| is_major(i, Some(rules))).collect();
    let weight: i64 = recent.iter().map(|i| i.importance).sum();
    let mut topics = Map::new();
    for i in &recent {
        let n = topics.get(&i.topic).and_then(Value::as_i64).unwrap_or(0) + 1;
        topics.insert(i.topic.clone(), json!(n));
    }
    let mut latest: Option<&NewsItem> = None;
    for m in &majors {
        if latest.map(|l| m.ts > l.ts).unwrap_or(true) {
            latest = Some(m);
        }
    }
    let sentiment = if weight != 0 { py_sum(recent.iter().map(|i| i.sentiment * i.importance as f64)) / weight as f64 } else { 0.0 };
    let min_s = recent.iter().map(|i| i.sentiment).fold(None, |m: Option<f64>, x| Some(m.map_or(x, |m| dcore::num::py_min(m, x))));
    let max_s = recent.iter().map(|i| i.sentiment).fold(None, |m: Option<f64>, x| Some(m.map_or(x, |m| dcore::num::py_max(m, x))));
    json!({
        "window_hours": rules.window_hours, "count": recent.len(), "major_count": majors.len(),
        "sentiment": sentiment,
        "min_sentiment": min_s.unwrap_or(0.0),
        "max_sentiment": max_s.unwrap_or(0.0),
        "latest_major": latest.map(|l| l.to_dict()).unwrap_or(Value::Null),
        "topics": topics,
    })
}

// --------------------------------------------------------------------------------------------
// Keeping headlines in the SQLite, and collecting them from a feed
// --------------------------------------------------------------------------------------------

pub const NEWS_SCHEMA: &str = "
CREATE TABLE IF NOT EXISTS news_items (
    news_id INTEGER PRIMARY KEY AUTOINCREMENT,
    ts INTEGER NOT NULL,
    ts_local TEXT NOT NULL,
    headline TEXT NOT NULL,
    source TEXT,
    topic TEXT,
    importance INTEGER,
    sentiment REAL,
    tags TEXT,
    UNIQUE (ts, headline)
);
";

fn news_table(conn: &rusqlite::Connection) -> Result<()> {
    conn.execute_batch(NEWS_SCHEMA)?;
    Ok(())
}

/// Keep a scored headline in the SQLite. Returns false when it is already there.
pub fn save_news(store: &TelemetryStore, item: &NewsItem) -> Result<bool> {
    let conn = store.conn();
    news_table(&conn)?;
    let ts = localize(item.ts, &store.cfg);
    let tags = dcore::pyjson::py_dumps(&json!(item.tags), None);
    let n = conn
        .prepare_cached(
            "INSERT OR IGNORE INTO news_items (ts, ts_local, headline, source, topic, importance, sentiment, tags) \
             VALUES (?, ?, ?, ?, ?, ?, ?, ?)",
        )?
        .execute(params![ts.timestamp(), dt_iso(&ts), item.headline, item.source, item.topic, item.importance, item.sentiment, tags])?;
    Ok(n > 0)
}

/// Headlines kept in the SQLite from `start` to `end`, oldest first.
pub fn news_between(store: &TelemetryStore, start: &Dt, end: &Dt) -> Result<Vec<NewsItem>> {
    let rows: Vec<Map<String, Value>> = {
        let conn = store.conn();
        news_table(&conn)?;
        let lo = localize(*start, &store.cfg).timestamp();
        let hi = localize(*end, &store.cfg).timestamp();
        let mut st = conn.prepare_cached(
            "SELECT ts_local AS ts, headline, source, topic, importance, sentiment, tags FROM news_items \
             WHERE ts >= ? AND ts <= ?",
        )?;
        let x = st.query_map([lo, hi], crate::util::row_to_map)?.collect::<rusqlite::Result<_>>()?;
        x
    };
    let mut out = rows.into_iter().map(|r| NewsItem::from_dict(&Value::Object(r), &store.cfg)).collect::<Result<Vec<_>>>()?;
    out.sort_by_key(|i| i.ts);
    Ok(out)
}

/// Score and keep the headlines a feed offers (`fetch_news(now)`); a feed without it is skipped. Returns how
/// many were new.
pub fn collect_feed_news<F: Feed + ?Sized>(
    feed: &mut F,
    store: &TelemetryStore,
    now: &Dt,
    cfg: &Settings,
    lexicon: Option<&Lexicon>,
) -> Result<usize> {
    let headlines = feed.fetch_news(now);
    let mut kept = 0;
    for h in headlines.unwrap_or_default() {
        match feed_item(&h, feed.name(), now, cfg, lexicon) {
            Ok(item) => kept += save_news(store, &item)? as usize,
            Err(err) => store.log_collector("error", &format!("headline skipped: {err}"), Some(now))?,
        }
    }
    Ok(kept)
}

fn feed_item(h: &Value, feed_name: String, now: &Dt, cfg: &Settings, lexicon: Option<&Lexicon>) -> Result<NewsItem> {
    let ts = match h.get("ts").filter(|v| dcore::pyjson::truthy(v)) {
        None => *now,
        Some(Value::String(t)) => {
            dcore::clock::parse_dt(t, cfg).ok_or_else(|| StoreError::Value(format!("Invalid isoformat string: '{t}'")))?
        }
        Some(other) => {
            let t = py_str(other);
            dcore::clock::parse_dt(&t, cfg).ok_or_else(|| StoreError::Value(format!("Invalid isoformat string: '{t}'")))?
        }
    };
    let headline = h.get("headline").ok_or_else(|| StoreError::Key("headline".into()))?;
    let source = h.get("source").filter(|v| dcore::pyjson::truthy(v)).map(py_str).unwrap_or(feed_name);
    let importance = match h.get("importance") {
        None | Some(Value::Null) => None,
        Some(v) => Some(v.as_i64().filter(|i| (1..=3).contains(i)).ok_or_else(|| StoreError::Value("importance must be 1, 2 or 3".into()))?),
    };
    let topic = match h.get("topic") {
        None | Some(Value::Null) => None,
        Some(Value::String(t)) => Some(t.clone()),
        Some(_) => return Err(StoreError::Value(format!("topic must be one of {EVENT_CATEGORIES:?}"))),
    };
    let headline = match headline {
        Value::String(s) => s.clone(),
        Value::Null => String::new(),
        other => py_str(other),
    };
    make_item(&ts, &headline, &source, importance, topic.as_deref(), lexicon, cfg)
}

/// The data logger, also keeping the feed's headlines after every intraday snapshot.
pub fn news_collector<F: Feed>(
    feed: F,
    store: Arc<TelemetryStore>,
    cfg: Option<&Settings>,
    clock: Option<Box<dyn Fn() -> Dt + Send + Sync>>,
    pause: Option<Box<dyn FnMut(f64) + Send>>,
) -> Result<Collector<F>> {
    let mut c = Collector::new(feed, store, cfg, clock, pause)?;
    c.collect_news = true;
    Ok(c)
}

// --------------------------------------------------------------------------------------------
// Stage 1: the event calendar as rules and features
// --------------------------------------------------------------------------------------------

pub fn holidays_from_calendar(events: &[Event]) -> Holidays {
    events.iter().filter(|e| e.category == "holiday").map(|e| e.day).collect()
}

/// Where the calendar stands: the next major event and how far away, what falls in the next `hours`, today and
/// in the next session, and holidays coming up.
pub fn calendar_features(events: &[Event], now: &Dt, cfg: &Settings, holidays: &Holidays, hours: f64, min_importance: i64) -> Value {
    let mut all: Holidays = holidays.clone();
    all.extend(holidays_from_calendar(events));
    let mut timed: Vec<(Dt, &Event)> = events
        .iter()
        .filter(|e| e.category != "holiday")
        .map(|e| (combine(e.day, e.at.unwrap_or(cfg.market_open), cfg), e))
        .collect();
    timed.sort_by_key(|p| p.0);
    let upcoming: Vec<&(Dt, &Event)> = timed.iter().filter(|(at, _)| at > now).collect();
    let major: Vec<&&(Dt, &Event)> = upcoming.iter().filter(|(_, e)| e.importance >= min_importance).collect();
    let today = now.date_naive();
    let nxt_day = next_operating_day(today, &all);
    let horizon = *now + Duration::microseconds((hours * 3600.0 * 1e6).round() as i64);
    let within: Vec<&Event> = upcoming.iter().filter(|(at, _)| *at <= horizon).map(|(_, e)| *e).collect();
    let next_major = match major.first() {
        None => Value::Null,
        Some((at, e)) => json!({"title": e.title, "category": e.category, "day": date_iso(e.day),
                                "hours": py_round(seconds_between(at, now) / 3600.0, 2)}),
    };
    let cats: BTreeSet<&str> = within.iter().map(|e| e.category.as_str()).collect();
    json!({
        "next_major": next_major,
        "events_within": within.len(),
        "max_importance_within": within.iter().map(|e| e.importance).max().unwrap_or(0),
        "major_today": timed.iter().any(|(_, e)| e.day == today && e.importance >= min_importance),
        "major_next_session": timed.iter().any(|(_, e)| e.day == nxt_day && e.importance >= min_importance),
        "next_session": date_iso(nxt_day),
        "holiday_within_3_days": all.iter().any(|d| today < *d && *d <= today + Duration::days(3)),
        "categories_within": cats.into_iter().collect::<Vec<_>>(),
    })
}

// --------------------------------------------------------------------------------------------
// Stage 3: live alerts that tighten risk
// --------------------------------------------------------------------------------------------

/// What `NewsSL` reads of one simulator position.
#[derive(Clone, Debug, PartialEq)]
pub struct PositionView {
    pub trade_id: String,
    pub status: String,
    pub sl_gd: f64,
    pub original_sl_gd: f64,
    /// `pos.last_mark.gd` (None before the first mark).
    pub mark_gd: Option<f64>,
    pub family: String,
    /// `pos.build.defined_risk`.
    pub defined_risk: bool,
}

/// The simulator calls `NewsSL` makes (implemented by the simulator crate).
pub trait NewsSim {
    type Priced: ?Sized;
    /// `sim.positions.get(trade_id)`.
    fn position(&self, trade_id: &str) -> Option<PositionView>;
    /// `sim.open_positions()`.
    fn open_positions(&self) -> Vec<PositionView>;
    /// `sim.set_sl(trade_id, sl, reason, now, widen_rule=...)`.
    fn set_sl(&mut self, trade_id: &str, sl: f64, reason: &str, now: &Dt, widen_rule: Option<&str>);
    /// `sim.exit(trade_id, reason, priced, now)`.
    fn exit(&mut self, trade_id: &str, reason: &str, priced: &Self::Priced, now: &Dt);
    /// `sim.note(action, trade_id, now, **detail)`.
    fn note(&mut self, action: &str, trade_id: Option<&str>, now: &Dt, detail: Map<String, Value>);
}

/// Watches arriving headlines and tightens risk on major ones. Works the same in the backtester and the paper.
#[derive(Clone, Debug, serde::Serialize, serde::Deserialize)]
pub struct NewsSL {
    pub rules: NewsRules,
    #[serde(with = "crate::persist::SettingsDef")]
    pub cfg: Settings,
    pub items: Vec<NewsItem>,
    next: usize,
    pub paused_until: Option<Dt>,
    pub alerts: Vec<Value>,
    tightened: HashSet<(String, NaiveDate)>,
    /// trade_id -> (SL before the alert, when to restore it).
    restore: IndexMap<String, (f64, Dt)>,
}

impl NewsSL {
    pub fn new(items: Vec<NewsItem>, rules: Option<NewsRules>, cfg: &Settings) -> NewsSL {
        let mut items = items;
        items.sort_by_key(|i| i.ts);
        NewsSL {
            rules: rules.unwrap_or_default(),
            cfg: cfg.clone(),
            items,
            next: 0,
            paused_until: None,
            alerts: vec![],
            tightened: HashSet::new(),
            restore: IndexMap::new(),
        }
    }

    /// A new headline (paper or live feed); it is acted on at the next capture.
    pub fn add(&mut self, item: NewsItem) {
        self.items.push(item);
        self.items[self.next..].sort_by_key(|i| i.ts);
    }

    pub fn paused(&self, now: &Dt) -> bool {
        self.paused_until.map(|p| *now < p).unwrap_or(false)
    }

    pub fn alert_today(&self, now: &Dt) -> Option<String> {
        let day = date_iso(now.date_naive());
        self.alerts.iter().rev().find(|a| a["day"] == day.as_str()).and_then(|a| a["headline"].as_str().map(str::to_string))
    }

    pub fn recent(&self, now: &Dt, hours: Option<f64>) -> Vec<&NewsItem> {
        let h = hours.filter(|h| *h != 0.0).unwrap_or(self.rules.window_hours);
        let start = *now - Duration::microseconds((h * 3600.0 * 1e6).round() as i64);
        self.items.iter().filter(|i| start < i.ts && i.ts <= *now).collect()
    }

    /// Act on every headline that has arrived by `now`. Returns the alerts raised.
    pub fn on_capture<S: NewsSim>(&mut self, mut sim: Option<&mut S>, priced: &S::Priced, now: &Dt) -> Vec<Value> {
        let mut raised = vec![];
        if let Some(sim) = sim.as_deref_mut() {
            if self.rules.restore_after {
                let keys: Vec<String> = self.restore.keys().cloned().collect();
                for trade_id in keys {
                    let (old, when) = self.restore[&trade_id];
                    match sim.position(&trade_id) {
                        Some(pos) if pos.status == "open" => {
                            if *now >= when {
                                self.restore.shift_remove(&trade_id);
                                let gd = pos.mark_gd.unwrap_or(0.0);
                                if old < pos.sl_gd && gd > pos.sl_gd {
                                    sim.set_sl(
                                        &trade_id,
                                        dcore::num::py_max(old, pos.original_sl_gd),
                                        "news alert passed",
                                        now,
                                        Some("news alert window over: back to the SL before the alert"),
                                    );
                                }
                            }
                        }
                        _ => {
                            self.restore.shift_remove(&trade_id);
                        }
                    }
                }
            }
        }
        while self.next < self.items.len() && self.items[self.next].ts <= *now {
            let item = self.items[self.next].clone();
            self.next += 1;
            if !is_major(&item, Some(&self.rules)) {
                continue;
            }
            let until = *now + Duration::microseconds((self.rules.pause_hours * 3600.0 * 1e6).round() as i64);
            self.paused_until = Some(match self.paused_until {
                Some(p) => p.max(until),
                None => until,
            });
            let paused_until = self.paused_until.unwrap();
            let mut actions: Vec<Value> = vec![];
            if let Some(sim) = sim.as_deref_mut() {
                for pos in sim.open_positions() {
                    let key = (pos.trade_id.clone(), now.date_naive());
                    if self.rules.exit_open_risk && pos.family == "selling" && !pos.defined_risk {
                        sim.exit(&pos.trade_id, "news", priced, now);
                        actions.push(json!({"trade_id": pos.trade_id, "action": "exit"}));
                        continue;
                    }
                    if self.tightened.contains(&key) {
                        continue;
                    }
                    let gd = pos.mark_gd.unwrap_or(0.0);
                    let new_sl = gd - self.rules.sl_keep * (gd - pos.sl_gd);
                    if pos.sl_gd < new_sl && new_sl < gd {
                        if !self.restore.contains_key(&pos.trade_id) {
                            self.restore.insert(pos.trade_id.clone(), (pos.sl_gd, until));
                        }
                        let head: String = item.headline.chars().take(60).collect();
                        sim.set_sl(&pos.trade_id, new_sl, &format!("news: {head}"), now, None);
                        self.tightened.insert(key);
                        actions.push(json!({"trade_id": pos.trade_id, "action": "sl", "sl": new_sl}));
                    }
                }
                let mut detail = Map::new();
                detail.insert("headline".into(), json!(item.headline));
                detail.insert("topic".into(), json!(item.topic));
                detail.insert("importance".into(), json!(item.importance));
                detail.insert("sentiment".into(), json!(item.sentiment));
                detail.insert("paused_until".into(), json!(dt_iso(&paused_until)));
                detail.insert("actions".into(), Value::Array(actions.clone()));
                sim.note("news_alert", None, now, detail);
            }
            let alert = json!({
                "ts": dt_iso(now), "day": date_iso(now.date_naive()), "headline": item.headline,
                "topic": item.topic, "importance": item.importance, "sentiment": item.sentiment,
                "lag_minutes": py_round(seconds_between(now, &item.ts) / 60.0, 1),
                "paused_until": dt_iso(&paused_until), "actions": actions,
            });
            self.alerts.push(alert.clone());
            raised.push(alert);
        }
        raised
    }
}

// --------------------------------------------------------------------------------------------
// Synthetic headlines for backtests
// --------------------------------------------------------------------------------------------

fn topic_word(category: &str) -> &'static str {
    match category {
        "rbi" => "policy rate",
        "fed" => "treasury yields",
        "budget" => "fiscal plan",
        "global" => "oil",
        "results" => "quarterly results",
        _ => "oil",
    }
}

/// One shock of a synthetic history (harness.py's shock: its size, category and intraday time).
#[derive(Clone, Debug, PartialEq)]
pub struct Shock {
    pub size: f64,
    pub category: String,
    /// None for an overnight gap.
    pub at: Option<NaiveTime>,
}

fn history_days(history: &[Dt]) -> Vec<NaiveDate> {
    let set: BTreeSet<NaiveDate> = history.iter().map(|t| t.date_naive()).collect();
    set.into_iter().collect()
}

/// Headlines for a synthetic history (the frames' timestamps): one per shock (keyed by day index), arriving up
/// to `lag_minutes` after it (overnight shocks are reported before the open), minor noise every day, a few
/// major-looking false alarms, and a share of shock headlines whose sentiment has the wrong sign.
#[allow(clippy::too_many_arguments)]
pub fn synthetic_news(
    history: &[Dt],
    shocks: &[(usize, Shock)],
    cfg: &Settings,
    seed: i64,
    lag_minutes: (f64, f64),
    noise_per_day: f64,
    false_alarms: f64,
    wrong_sign: f64,
) -> Result<Vec<NewsItem>> {
    let mut rng = PyRandom::new(seed + 907);
    let days = history_days(history);
    let noise_texts = [
        "Company quarterly results in line with estimates",
        "Analysts see steady trading",
        "Small profits in early hours",
        "Mild drop in metal names",
        "Traders await data",
    ];
    let mut out = vec![];
    for (i, day) in days.iter().enumerate() {
        if let Some((_, sh)) = shocks.iter().rev().find(|(k, _)| *k == i) {
            let mut sign = if sh.size > 0.0 { 1 } else { -1 };
            if rng.random() < wrong_sign {
                sign = -sign;
            }
            let word = topic_word(&sh.category);
            let text = if sign > 0 {
                format!("Stocks surge sharply after unexpected {word} relief")
            } else {
                format!("Shares plunge as {word} shock hits, panic selloff")
            };
            let at = sh.at.unwrap_or_else(|| {
                let h = cfg.market_open.hour().max(1) - 1;
                cfg.market_open.with_hour(h).unwrap()
            });
            let lag = rng.uniform(lag_minutes.0, lag_minutes.1);
            let ts = combine(*day, at, cfg) + Duration::microseconds((lag * 60.0 * 1e6).round() as i64);
            out.push(make_item(&ts, &text, "synthetic", Some(3), Some(&sh.category), None, cfg)?);
        }
        let extra = if rng.random() < py_mod(noise_per_day, 1.0) { 1 } else { 0 };
        for _ in 0..(noise_per_day as i64 + extra) {
            let minute = rng.randint(0, 6 * 60 + 15);
            let ts = combine(*day, NaiveTime::from_hms_opt(9, 15, 0).unwrap(), cfg) + Duration::minutes(minute);
            let text = *rng.choice(&noise_texts);
            out.push(make_item(&ts, text, "synthetic", None, None, None, cfg)?);
        }
        if rng.random() < false_alarms {
            let ts = combine(*day, NaiveTime::from_hms_opt(11, 0, 0).unwrap(), cfg) + Duration::minutes(rng.randint(0, 180));
            out.push(make_item(&ts, "Shares tumble on war fears, rumours later denied", "synthetic", Some(3), Some("global"), None, cfg)?);
        }
    }
    out.sort_by_key(|x| x.ts);
    Ok(out)
}

/// When each shock hit: its time, or the open for an overnight gap.
pub fn shock_times(history: &[Dt], shocks: &[(usize, Shock)], cfg: &Settings) -> IndexMap<NaiveDate, Dt> {
    let days = history_days(history);
    let mut out = IndexMap::new();
    for (i, sh) in shocks {
        if *i < days.len() {
            out.insert(days[*i], combine(days[*i], sh.at.unwrap_or(cfg.market_open), cfg));
        }
    }
    out
}

/// What `event_day_loss` reads of a closed trade.
pub trait TradeSpan {
    fn opened_at(&self) -> Dt;
    fn exited_at(&self) -> Option<Dt>;
    fn gd(&self) -> f64;
}

/// Trades open on any shock day (or placed that day): their count, total loss and total P and L.
pub fn event_day_loss<T: TradeSpan>(trades: &[T], hit_days: &[NaiveDate]) -> Value {
    let hit: BTreeSet<NaiveDate> = hit_days.iter().copied().collect();
    let exposed: Vec<&T> = trades
        .iter()
        .filter(|r| {
            let start = r.opened_at().date_naive();
            let end = r.exited_at().unwrap_or_else(|| r.opened_at()).date_naive();
            hit.iter().any(|d| start <= *d && *d <= end)
        })
        .collect();
    json!({
        "trades": exposed.len(),
        "loss": -py_sum(exposed.iter().map(|r| dcore::num::py_min(r.gd(), 0.0))),
        "gd": py_sum(exposed.iter().map(|r| r.gd())),
    })
}
