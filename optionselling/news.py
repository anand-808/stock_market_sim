"""Step 15: news and sentiment signal.

Brings news in safely, in three stages:

1. Event calendar (RBI, budget, Fed, results, holidays) as rules and features, with no
   news search: calendar_features() for the evaluator, picker and timing rules; holidays from the calendar.
2. News ingestion and sentiment scoring: headlines from a file, the SQLite or a broker feed are tagged by
   topic and importance and scored for sentiment (-1 to +1) with a small, transparent word list that a JSON
   file can extend. They feed the timing rules (overnight decision) and the evaluator (a News check) as
   extra features and alerts.
3. Live alerts: a major headline tightens risk at once. SLs of open trades are tightened (once a session),
   open-risk selling trades can be exited, and new trades pause for a while.

News is noisy and often late, so here it only ever reduces risk: it can turn a take into a skip, tighten a
SL or pause entry, and it never opens or widens anything.
"""
from __future__ import annotations

import csv
import json
import math
import re
from dataclasses import asdict, dataclass, field
from datetime import date, datetime, time, timedelta
from pathlib import Path

from .clock import market_zone, localize, next_operating_day
from .config import DEFAULT, Settings
from .model import EVENT_CATEGORIES

# --------------------------------------------------------------------------------------------
# Word lists (extendable from JSON: {"topics": {...}, "positive": [...], "negative": [...], ...})
# --------------------------------------------------------------------------------------------

DEFAULT_LEXICON = {
    "topics": {
        "rbi": ["policy rate", "rate decision", "monetary policy", "central bank", "inflation",
                        "rate hike", "rate cut", "policy meeting"],
        "fed": ["overseas central bank", "foreign rates", "treasury yields", "dollar", "overseas policy"],
        "budget": ["fiscal", "spending plan", "tax", "deficit", "budget", "borrowing plan"],
        "results": ["earnings", "quarterly results", "revenue", "guidance", "results"],
        "global": ["war", "conflict", "oil", "crude", "tariff", "tariffs", "sanctions", "recession", "pandemic",
                   "crisis", "default", "geopolitical", "attack"],
        "holiday": ["holiday", "closed for", "market closed"],
    },
    "positive": ["surge", "surges", "rally", "rallies", "profit", "profits", "rise", "rises", "rebound", "beat", "beats",
                 "upgrade", "upgrades", "eases", "easing", "boost", "boosts", "strong", "stronger", "recovery",
                 "optimism", "approves", "deal", "stimulus", "cools", "ceasefire", "relief", "record high", "jump",
                 "jumps", "soar", "soars", "calm"],
    "negative": ["fall", "falls", "drop", "drops", "plunge", "plunges", "crash", "slump", "slumps", "miss", "misses",
                 "downgrade", "downgrades", "war", "attack", "sanctions", "tariff", "tariffs", "hike", "default",
                 "crisis", "fear", "fears", "weak", "weaker", "recession", "selloff", "collapse", "probe",
                 "ban", "halt", "escalates", "tension", "tensions", "slides", "tumble", "tumbles", "panic", "shock"],
    "negators": ["not", "no", "fails to", "without", "denies"],
    "intensifiers": ["sharply", "record", "massive", "unexpected", "emergency", "biggest", "surprise", "shock",
                     "crash", "plunge", "plunges", "panic", "war"],
}

BASE_IMPORTANCE = {"rbi": 3, "fed": 2, "budget": 3, "results": 2, "global": 2, "holiday": 1,
                   "other": 1}


def load_lexicon(path: str | Path | None = None) -> dict:
    """The default word lists, extended (not replaced) by a JSON file when given."""
    lex = json.loads(json.dumps(DEFAULT_LEXICON))
    if path:
        extra = json.loads(Path(path).read_text())
        for topic, words in (extra.get("topics") or {}).items():
            if topic not in EVENT_CATEGORIES:
                raise ValueError(f"topic must be one of {EVENT_CATEGORIES}")
            lex["topics"].setdefault(topic, []).extend(words)
        for key in ("positive", "negative", "negators", "intensifiers"):
            lex[key].extend(extra.get(key) or [])
    return lex


# --------------------------------------------------------------------------------------------
# Stage 2: headlines, tags and sentiment
# --------------------------------------------------------------------------------------------


@dataclass
class NewsItem:
    ts: datetime                 # when the headline reached us (often after the move itself)
    headline: str
    source: str = "manual"
    topic: str = "other"
    importance: int = 1          # 1 low, 2 medium, 3 high
    sentiment: float = 0.0          # -1 (adverse) to +1 (favourable for the market)
    tags: list = field(default_factory=list)

    def to_dict(self) -> dict:
        out = asdict(self)
        out["ts"] = self.ts.isoformat()
        return out

    @classmethod
    def from_dict(cls, d: dict, cfg: Settings = DEFAULT) -> "NewsItem":
        ts = d["ts"] if isinstance(d["ts"], datetime) else datetime.fromisoformat(str(d["ts"]))
        tags = d.get("tags") or []
        if isinstance(tags, str):
            tags = json.loads(tags) if tags.startswith("[") else [t for t in tags.split(",") if t]
        return cls(localize(ts, cfg), str(d["headline"]), d.get("source") or "manual", d.get("topic") or "other",
                   int(d.get("importance") or 1), float(d.get("sentiment") or 0.0), list(tags))


def _has(text: str, phrase: str) -> bool:
    return re.search(r"(?<![a-z0-9])" + re.escape(phrase) + r"(?![a-z0-9])", text) is not None


def score_headline(headline: str, lexicon: dict | None = None) -> dict:
    """Topic, importance (1 to 3), sentiment (-1 to +1) and the words that decided them."""
    lex = lexicon or DEFAULT_LEXICON
    text = " " + headline.lower() + " "
    best, hits = "other", 0
    tags = []
    for topic, words in lex["topics"].items():
        found = [w for w in words if _has(text, w)]
        if len(found) > hits:
            best, hits = topic, len(found)
        tags += found
    pos = [w for w in lex["positive"] if _has(text, w)]
    neg = [w for w in lex["negative"] if _has(text, w)]
    negated = any(_has(text, n) for n in lex["negators"])
    intense = [w for w in lex["intensifiers"] if _has(text, w)]
    raw = len(pos) - len(neg)
    if negated:
        raw = -raw
    sentiment = math.tanh(raw * (0.6 + 0.3 * len(intense))) if raw else 0.0
    importance = min(3, BASE_IMPORTANCE.get(best, 1) + (1 if intense else 0))
    return {"topic": best, "importance": importance, "sentiment": round(sentiment, 3),
            "tags": sorted(set(tags + pos + neg + intense))}


def make_item(ts: datetime, headline: str, source: str = "manual", importance: int | None = None,
              topic: str | None = None, lexicon: dict | None = None, cfg: Settings = DEFAULT) -> NewsItem:
    """Score a headline; a given importance or topic overrides the scored one."""
    headline = (headline or "").strip()
    if not headline:
        raise ValueError("headline is empty")
    if len(headline) > 400:
        raise ValueError("headline is longer than 400 characters")
    if importance is not None and importance not in (1, 2, 3):
        raise ValueError("importance must be 1, 2 or 3")
    if topic is not None and topic not in EVENT_CATEGORIES:
        raise ValueError(f"topic must be one of {EVENT_CATEGORIES}")
    s = score_headline(headline, lexicon)
    return NewsItem(localize(ts, cfg), headline, source, topic or s["topic"], importance or s["importance"],
                    s["sentiment"], s["tags"])


def load_news(path: str | Path, lexicon: dict | None = None, cfg: Settings = DEFAULT) -> list[NewsItem]:
    """Headlines from CSV (columns ts, headline and optionally source, importance, topic) or JSON lines."""
    path = Path(path)
    rows = []
    if path.suffix.lower() in (".jsonl", ".json"):
        for line in path.read_text().splitlines():
            if line.strip():
                rows.append(json.loads(line))
    else:
        with path.open(newline="") as fh:
            rows = list(csv.DictReader(fh))
    out = []
    for r in rows:
        if not r.get("ts") or not r.get("headline"):
            raise ValueError("every row needs ts and headline")
        imp = r.get("importance")
        out.append(make_item(datetime.fromisoformat(str(r["ts"])), r["headline"], r.get("source") or path.stem,
                             int(imp) if imp not in (None, "") else None, r.get("topic") or None, lexicon, cfg))
    return sorted(out, key=lambda i: i.ts)


@dataclass(frozen=True)
class NewsRules:
    min_importance: int = 3           # a headline is major at this importance ...
    min_sentiment: float = 0.3           # ... with at least this much sentiment either way
    window_hours: float = 6.0         # features and the evaluator look back this far
    sl_keep: float = 0.5           # live alert: SL moves to this share of the way from P and L now to
                                      # the old SL (once a session), so further loss is capped from here
    exit_open_risk: bool = False   # live alert: exit open-risk selling trades at once
    pause_hours: float = 2.0          # live alert: no new trades for this long
    restore_after: bool = True        # when the pause ends the SL returns to its level before the alert
                                      # (an explicit widening rule, never beyond that level or the plan)

    def __post_init__(self) -> None:
        if self.min_importance not in (1, 2, 3):
            raise ValueError("min_importance must be 1, 2 or 3")
        if not 0 < self.sl_keep <= 1:
            raise ValueError("sl_keep must be in (0, 1]")


def is_major(item: NewsItem, rules: NewsRules | None = None) -> bool:
    rules = rules or NewsRules()
    return item.importance >= rules.min_importance and abs(item.sentiment) >= rules.min_sentiment


def news_features(items, now: datetime, rules: NewsRules | None = None) -> dict:
    """Headline count, major alerts, importance-weighted sentiment and the latest major headline in the window."""
    rules = rules or NewsRules()
    start = now - timedelta(hours=rules.window_hours)
    recent = [i for i in items or () if start < i.ts <= now]
    majors = [i for i in recent if is_major(i, rules)]
    weight = sum(i.importance for i in recent)
    topics: dict = {}
    for i in recent:
        topics[i.topic] = topics.get(i.topic, 0) + 1
    latest = max(majors, key=lambda i: i.ts) if majors else None
    return {
        "window_hours": rules.window_hours, "count": len(recent), "major_count": len(majors),
        "sentiment": sum(i.sentiment * i.importance for i in recent) / weight if weight else 0.0,
        "min_sentiment": min((i.sentiment for i in recent), default=0.0),
        "max_sentiment": max((i.sentiment for i in recent), default=0.0),
        "latest_major": latest.to_dict() if latest else None, "topics": topics,
    }


# --------------------------------------------------------------------------------------------
# Keeping headlines in the SQLite, and collecting them from a feed
# --------------------------------------------------------------------------------------------

NEWS_SCHEMA = """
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
"""


def _news_table(store) -> None:
    store.conn.executescript(NEWS_SCHEMA)


def save_news(store, item: NewsItem) -> bool:
    """Keep a scored headline in the SQLite. Returns False when it is already there."""
    _news_table(store)
    ts = localize(item.ts, store.cfg)
    with store.conn:
        cur = store.conn.execute(
            "INSERT OR IGNORE INTO news_items (ts, ts_local, headline, source, topic, importance, sentiment, tags) "
            "VALUES (?, ?, ?, ?, ?, ?, ?, ?)",
            (int(ts.timestamp()), ts.isoformat(), item.headline, item.source, item.topic, item.importance,
             item.sentiment, json.dumps(list(item.tags))),
        )
    return cur.rowcount > 0


def news_between(store, start: datetime, end: datetime) -> list[NewsItem]:
    """Headlines kept in the SQLite from `start` to `end`, oldest first."""
    _news_table(store)
    lo, hi = int(localize(start, store.cfg).timestamp()), int(localize(end, store.cfg).timestamp())
    rows = store.conn.execute(
        "SELECT ts_local AS ts, headline, source, topic, importance, sentiment, tags FROM news_items "
        "WHERE ts >= ? AND ts <= ?", (lo, hi)).fetchall()
    return sorted((NewsItem.from_dict(dict(r), store.cfg) for r in rows), key=lambda i: i.ts)


def collect_feed_news(feed, store, now: datetime, cfg: Settings = DEFAULT, lexicon: dict | None = None) -> int:
    """Score and keep the headlines a feed offers (`fetch_news(now)` returning [{"ts", "headline",
    "source"?, "importance"?, "topic"?}]); a feed without it is skipped. Returns how many were new."""
    fetch = getattr(feed, "fetch_news", None)
    headlines = fetch(now) if fetch else None
    kept = 0
    for h in headlines or ():
        try:
            ts = h.get("ts") or now
            item = make_item(datetime.fromisoformat(ts) if isinstance(ts, str) else ts, h["headline"],
                             h.get("source") or getattr(feed, "name", "feed"), h.get("importance"), h.get("topic"),
                             lexicon, cfg)
        except (KeyError, ValueError) as err:
            store.log_collector("error", f"headline skipped: {err}", now)
            continue
        kept += save_news(store, item)
    return kept


def news_collector(feed, store, cfg: Settings | None = None, **kw):
    """The data logger, also keeping the feed's headlines after every intraday snapshot."""
    from .telemetry import Collector

    class NewsCollector(Collector):
        def step(self, now: datetime | None = None) -> str:
            now = localize(now or self.clock(), self.cfg)
            status = super().step(now)
            if status == "captured":
                collect_feed_news(self.feed, self.store, now, self.cfg)
            return status

    return NewsCollector(feed, store, cfg, **kw)


# --------------------------------------------------------------------------------------------
# Stage 1: the event calendar as rules and features
# --------------------------------------------------------------------------------------------


def holidays_from_calendar(events) -> frozenset:
    return frozenset(e.day for e in events or () if e.category == "holiday")


def calendar_features(events, now: datetime, cfg: Settings = DEFAULT, holidays=frozenset(), hours: float = 24.0,
                      min_importance: int = 3) -> dict:
    """Where the calendar stands: the next major event and how far away, what falls in the next `hours`,
    today and in the next session, and holidays coming up."""
    zone = market_zone(cfg)
    holidays = frozenset(holidays) | holidays_from_calendar(events)
    timed = sorted(((datetime.combine(e.day, e.at or cfg.market_open, zone), e) for e in events or ()
                    if e.category != "holiday"), key=lambda p: p[0])
    upcoming = [(at, e) for at, e in timed if at > now]
    major = [(at, e) for at, e in upcoming if e.importance >= min_importance]
    nxt_day = next_operating_day(now.date(), holidays)
    within = [e for at, e in upcoming if at <= now + timedelta(hours=hours)]
    first = major[0] if major else None
    return {
        "next_major": None if first is None else {
            "title": first[1].title, "category": first[1].category, "day": first[1].day.isoformat(),
            "hours": round((first[0] - now).total_seconds() / 3600.0, 2)},
        "events_within": len(within), "max_importance_within": max((e.importance for e in within), default=0),
        "major_today": any(e.day == now.date() and e.importance >= min_importance for _, e in timed),
        "major_next_session": any(e.day == nxt_day and e.importance >= min_importance for _, e in timed),
        "next_session": nxt_day.isoformat(),
        "holiday_within_3_days": any(now.date() < d <= now.date() + timedelta(days=3) for d in holidays),
        "categories_within": sorted({e.category for e in within}),
    }


# --------------------------------------------------------------------------------------------
# Stage 3: live alerts that tighten risk
# --------------------------------------------------------------------------------------------


class NewsSL:
    """Watches arriving headlines and tightens risk on major ones. Works the same in the backtester
    (pass it to backtest as `news`) and in the paper."""

    def __init__(self, items=(), rules: NewsRules | None = None, cfg: Settings = DEFAULT):
        self.rules = rules or NewsRules()
        self.cfg = cfg
        self.items: list[NewsItem] = sorted(items, key=lambda i: i.ts)
        self._next = 0
        self.paused_until: datetime | None = None
        self.alerts: list[dict] = []
        self._tightened: set = set()
        self._restore: dict = {}      # trade_id -> (SL before the alert, when to restore it)

    def add(self, item: NewsItem) -> None:
        """A new headline (paper or live feed); it is acted on at the next capture."""
        self.items.append(item)
        done, rest = self.items[: self._next], sorted(self.items[self._next:], key=lambda i: i.ts)
        self.items = done + rest

    def paused(self, now: datetime) -> bool:
        return self.paused_until is not None and now < self.paused_until

    def alert_today(self, now: datetime) -> str | None:
        today = [a for a in self.alerts if a["day"] == now.date().isoformat()]
        return today[-1]["headline"] if today else None

    def recent(self, now: datetime, hours: float | None = None) -> list[NewsItem]:
        start = now - timedelta(hours=hours or self.rules.window_hours)
        return [i for i in self.items if start < i.ts <= now]

    def on_capture(self, sim, priced, now: datetime) -> list[dict]:
        """Act on every headline that has arrived by `now`. Returns the alerts raised."""
        raised = []
        if sim is not None and self.rules.restore_after:
            for trade_id, (old, when) in list(self._restore.items()):
                pos = sim.positions.get(trade_id)
                if pos is None or pos.status != "open":
                    self._restore.pop(trade_id)
                elif now >= when:
                    self._restore.pop(trade_id)
                    gd = pos.last_mark.gd if pos.last_mark is not None else 0.0
                    if old < pos.sl_gd and gd > pos.sl_gd:
                        sim.set_sl(trade_id, max(old, pos.original_sl_gd), "news alert passed", now,
                                      widen_rule="news alert window over: back to the SL before the alert")
        while self._next < len(self.items) and self.items[self._next].ts <= now:
            item = self.items[self._next]
            self._next += 1
            if not is_major(item, self.rules):
                continue
            until = now + timedelta(hours=self.rules.pause_hours)
            self.paused_until = max(self.paused_until or until, until)
            actions = []
            if sim is not None:
                for pos in list(sim.open_positions()):
                    key = (pos.trade_id, now.date())
                    if (self.rules.exit_open_risk and pos.family == "selling" and not pos.build.defined_risk):
                        sim.exit(pos.trade_id, "news", priced, now)
                        actions.append({"trade_id": pos.trade_id, "action": "exit"})
                        continue
                    if key in self._tightened:
                        continue
                    gd = pos.last_mark.gd if pos.last_mark is not None else 0.0
                    new_sl = gd - self.rules.sl_keep * (gd - pos.sl_gd)
                    if pos.sl_gd < new_sl < gd:
                        if pos.trade_id not in self._restore:
                            self._restore[pos.trade_id] = (pos.sl_gd, until)
                        sim.set_sl(pos.trade_id, new_sl, f"news: {item.headline[:60]}", now)
                        self._tightened.add(key)
                        actions.append({"trade_id": pos.trade_id, "action": "sl", "sl": new_sl})
                sim.note("news_alert", None, now, headline=item.headline, topic=item.topic,
                         importance=item.importance, sentiment=item.sentiment, paused_until=self.paused_until.isoformat(),
                         actions=actions)
            alert = {"ts": now.isoformat(), "day": now.date().isoformat(), "headline": item.headline,
                     "topic": item.topic, "importance": item.importance, "sentiment": item.sentiment,
                     "lag_minutes": round((now - item.ts).total_seconds() / 60.0, 1),
                     "paused_until": self.paused_until.isoformat(), "actions": actions}
            self.alerts.append(alert)
            raised.append(alert)
        return raised


# --------------------------------------------------------------------------------------------
# Synthetic headlines for backtests
# --------------------------------------------------------------------------------------------

_TOPIC_WORDS = {"rbi": "policy rate", "fed": "treasury yields", "budget": "fiscal plan",
                "global": "oil", "results": "quarterly results"}


def synthetic_news(history, shocks: dict, cfg: Settings = DEFAULT, seed: int = 1, lag_minutes: tuple = (0, 40),
                   noise_per_day: float = 1.5, false_alarms: float = 0.03, wrong_sign: float = 0.15) -> list[NewsItem]:
    """Headlines for a synthetic history: one per shock, arriving up to `lag_minutes` after it (overnight
    shocks are reported before the open), minor noise every day, a few major-looking false alarms, and
    a share of shock headlines whose sentiment has the wrong sign. News is noisy and often late."""
    import random

    rng = random.Random(seed + 907)
    days = sorted({ts.date() for ts, _ in history})
    out = []
    for i, day in enumerate(days):
        sh = shocks.get(i)
        if sh is not None:
            sign = 1 if sh.size > 0 else -1
            if rng.random() < wrong_sign:
                sign = -sign
            word = _TOPIC_WORDS.get(sh.category, "oil")
            text = (f"Stocks surge sharply after unexpected {word} relief" if sign > 0
                    else f"Shares plunge as {word} shock hits, panic selloff")
            at = sh.at or (cfg.market_open.replace(hour=max(cfg.market_open.hour - 1, 0)))
            ts = datetime.combine(day, at, market_zone(cfg)) + timedelta(minutes=rng.uniform(*lag_minutes))
            out.append(make_item(ts, text, "synthetic", 3, sh.category, cfg=cfg))
        for _ in range(int(noise_per_day) + (1 if rng.random() < noise_per_day % 1 else 0)):
            minute = rng.randint(0, 6 * 60 + 15)
            ts = datetime.combine(day, time(9, 15), market_zone(cfg)) + timedelta(minutes=minute)
            text = rng.choice(["Company quarterly results in line with estimates", "Analysts see steady trading",
                               "Small profits in early hours", "Mild drop in metal names", "Traders await data"])
            out.append(make_item(ts, text, "synthetic", cfg=cfg))
        if rng.random() < false_alarms:
            ts = datetime.combine(day, time(11, 0), market_zone(cfg)) + timedelta(minutes=rng.randint(0, 180))
            out.append(make_item(ts, "Shares tumble on war fears, rumours later denied", "synthetic", 3, "global", cfg=cfg))
    return sorted(out, key=lambda x: x.ts)


def shock_times(history, shocks: dict, cfg: Settings = DEFAULT) -> dict[date, datetime]:
    """When each shock hit: its time, or the open for an overnight gap."""
    days = sorted({ts.date() for ts, _ in history})
    zone = market_zone(cfg)
    return {days[i]: datetime.combine(days[i], sh.at or cfg.market_open, zone) for i, sh in shocks.items() if i < len(days)}


def event_day_loss(trades, hit_days) -> dict:
    """Trades open on any shock day (or placed that day): their count, total loss and total P and L."""
    hit_days = set(hit_days)
    exposed = []
    for r in trades:
        start = r.opened_at.date()
        end = (r.exited_at or r.opened_at).date()
        if any(start <= d <= end for d in hit_days):
            exposed.append(r)
    return {"trades": len(exposed), "loss": float(-sum(min(r.gd, 0.0) for r in exposed)),
            "gd": float(sum(r.gd for r in exposed))}
