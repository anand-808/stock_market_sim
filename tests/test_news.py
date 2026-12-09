"""Step 15: news and sentiment signal."""
import json
from datetime import date, time, timedelta

import pytest

from conftest import priced_at
from optionselling.evaluator import evaluate_entry
from optionselling.feeds import SyntheticFeed
from optionselling.harness import Plan, price_history, backtest, synthetic_history, synthetic_shocks
from optionselling.model import Event
from optionselling.news import (
    NewsSL,
    NewsItem,
    NewsRules,
    calendar_features,
    collect_feed_news,
    event_day_loss,
    holidays_from_calendar,
    is_major,
    load_lexicon,
    load_news,
    make_item,
    news_between,
    news_collector,
    news_features,
    save_news,
    score_headline,
    shock_times,
    synthetic_news,
)
from optionselling.picker import NO_TRADE, pick
from optionselling.simulator import Simulator
from optionselling.strategies import LIBRARY, build
from optionselling.telemetry import TelemetryStore
from optionselling.volatility import synthetic_daily_bars

# ---- stage 2: tags and sentiment ----------------------------------------------------------------


def test_headline_scoring():
    bad = score_headline("Shares plunge as oil shock hits, panic selloff")
    assert bad["topic"] == "global" and bad["importance"] == 3 and bad["sentiment"] < -0.5
    good = score_headline("Stocks surge after policy rate cut")
    assert good["topic"] == "rbi" and good["sentiment"] > 0.3 and good["importance"] == 3
    dull = score_headline("Traders await data")
    assert dull == {"topic": "other", "importance": 1, "sentiment": 0.0, "tags": []}
    flipped = score_headline("Quarterly results do not miss estimates")
    assert flipped["topic"] == "results" and flipped["sentiment"] > 0


def test_make_item_validates_and_overrides(now):
    item = make_item(now, "Traders await data", importance=3, topic="budget")
    assert item.importance == 3 and item.topic == "budget"
    for bad in ({"headline": " "}, {"headline": "x", "importance": 4}, {"headline": "x", "topic": "weather"}):
        with pytest.raises(ValueError):
            make_item(now, bad.pop("headline"), **bad)
    back = NewsItem.from_dict(item.to_dict())
    assert back == item


def test_lexicon_extends_from_json(tmp_path):
    path = tmp_path / "words.json"
    path.write_text(json.dumps({"topics": {"results": ["dividend"]}, "negative": ["writedown"]}))
    lex = load_lexicon(path)
    s = score_headline("Big writedown hits dividend outlook", lex)
    assert s["topic"] == "results" and s["sentiment"] < 0
    path.write_text(json.dumps({"topics": {"weather": ["rain"]}}))
    with pytest.raises(ValueError):
        load_lexicon(path)


def test_load_news_from_csv_and_json_lines(tmp_path):
    csv_path = tmp_path / "news.csv"
    csv_path.write_text("ts,headline,importance\n2026-11-30T10:05:00,Shares plunge on war fears,\n"
                        "2026-11-30T09:40:00,Traders await data,2\n")
    items = load_news(csv_path)
    assert [i.headline for i in items] == ["Traders await data", "Shares plunge on war fears"]
    assert items[0].importance == 2 and items[1].importance == 3 and items[1].source == "news"
    jl = tmp_path / "feed.jsonl"
    jl.write_text(json.dumps({"ts": "2026-11-30T11:00:00", "headline": "Stocks surge", "source": "wire"}) + "\n")
    assert load_news(jl)[0].source == "wire"
    (tmp_path / "bad.csv").write_text("ts,headline\n,Missing time\n")
    with pytest.raises(ValueError):
        load_news(tmp_path / "bad.csv")


def test_news_features_window_and_major(now):
    items = [make_item(now - timedelta(hours=8), "Shares plunge as oil shock hits"),
             make_item(now - timedelta(hours=1), "Shares plunge as oil shock hits"),
             make_item(now - timedelta(minutes=30), "Traders await data")]
    f = news_features(items, now)
    assert f["count"] == 2 and f["major_count"] == 1 and f["latest_major"]["headline"].startswith("Shares plunge")
    assert f["sentiment"] < 0 and f["topics"] == {"global": 1, "other": 1}
    assert not is_major(items[2])
    assert news_features([], now)["latest_major"] is None


# ---- stage 1: the calendar ---------------------------------------------------------------------


def test_calendar_features(cfg, now):
    nxt = date(2026, 12, 1)
    events = [Event(day=nxt, category="rbi", title="Policy", importance=3, at="10:00"),
              Event(day=now.date(), category="results", title="Minor results", importance=1, at="14:00"),
              Event(day=date(2026, 12, 2), category="holiday", title="Closed", importance=1)]
    f = calendar_features(events, now, cfg)
    assert f["next_major"]["title"] == "Policy" and f["next_major"]["hours"] == pytest.approx(23.5)
    assert f["major_next_session"] and not f["major_today"]
    assert f["events_within"] == 2 and f["max_importance_within"] == 3
    assert f["holiday_within_3_days"] and holidays_from_calendar(events) == frozenset({date(2026, 12, 2)})


# ---- stage 3: live alerts ----------------------------------------------------------------------


def test_news_sl_tightens_pauses_and_restores(cfg, t0, p0):
    sim = Simulator(cfg)
    pos = sim.place(build(LIBRARY["short_strangle"], p0), p0, t0)
    t1 = t0 + timedelta(minutes=30)
    sim.mark(priced_at(t1, 24020), t1)
    sl_before, gd = pos.sl_gd, pos.last_mark.gd
    alert = make_item(t1 - timedelta(minutes=5), "Shares plunge as oil shock hits, panic selloff")
    noise = make_item(t1 - timedelta(minutes=10), "Traders await data")
    sl = NewsSL([alert, noise], NewsRules(), cfg)
    raised = sl.on_capture(sim, priced_at(t1, 24020), t1)
    assert len(raised) == 1 and raised[0]["lag_minutes"] == 5.0
    assert pos.sl_gd == pytest.approx(gd - 0.5 * (gd - sl_before)) and pos.status == "open"
    assert sl.paused(t1 + timedelta(minutes=90)) and not sl.paused(t1 + timedelta(hours=2, minutes=1))
    assert sl.alert_today(t1) == alert.headline
    assert [a["action"] for a in sim.journal()][-2:] == ["sl", "news_alert"]
    sl.add(make_item(t1 + timedelta(minutes=20), "Shares plunge as oil shock hits again"))
    t2 = t1 + timedelta(minutes=30)
    tight = pos.sl_gd
    sl.on_capture(sim, priced_at(t2, 24020), t2)
    assert pos.sl_gd == tight                          # tightened once a session
    t3 = t2 + timedelta(hours=3)
    sim.mark(priced_at(t3, 24020), t3)
    sl.on_capture(sim, priced_at(t3, 24020), t3)
    assert pos.sl_gd == pytest.approx(sl_before)     # window over: back to the SL before the alert
    assert sim.journal()[-1]["detail"]["widen_rule"].startswith("news alert window over")


def test_news_sl_can_exit_open_risk_only(cfg, t0, p0):
    sim = Simulator(cfg)
    open_risk = sim.place(build(LIBRARY["short_strangle"], p0), p0, t0)
    defined = sim.place(build(LIBRARY["iron_condor"], p0), p0, t0)
    sl = NewsSL([make_item(t0, "Shares plunge as oil shock hits")], NewsRules(exit_open_risk=True), cfg)
    sl.on_capture(sim, p0, t0 + timedelta(minutes=1))
    assert open_risk.exit_reason == "news" and defined.status == "open"


def test_rules_validate():
    with pytest.raises(ValueError):
        NewsRules(min_importance=5)
    with pytest.raises(ValueError):
        NewsRules(sl_keep=0)


# ---- feeding the evaluator, picker, store and collector -------------------------------------


@pytest.fixture(scope="module")
def daily_bars():
    return synthetic_daily_bars(date(2025, 1, 1), 160, seed=5)


def test_news_only_turns_takes_into_skips(priced, daily_bars, now):
    b = build(LIBRARY["iron_condor"], priced)
    plain = evaluate_entry(b, priced, daily_bars, now, regime="calm")
    assert len(plain.checks) == 5                          # no news given: the checks are unchanged
    quiet = evaluate_entry(b, priced, daily_bars, now, regime="calm", news=[make_item(now, "Traders await data")])
    assert quiet.checks[-1].name == "News" and quiet.checks[-1].status == "pass" and quiet.take == plain.take
    loud = evaluate_entry(b, priced, daily_bars, now, regime="calm",
                           news=[make_item(now - timedelta(minutes=20), "Shares plunge as oil shock hits")])
    assert loud.checks[-1].status == "fail" and not loud.take
    for side in ("selling", "buying"):
        p = pick(priced, daily_bars, side, now, regime="calm", forecast=0.1,
                 news=[make_item(now - timedelta(minutes=20), "Stocks surge after unexpected policy rate cut")])
        assert p.top().key == NO_TRADE and p.situation.headline.startswith("Stocks surge")
        before = {c.key for c in pick(priced, daily_bars, side, now, regime="calm", forecast=0.1).candidates}
        assert {c.key for c in p.candidates} <= before | {NO_TRADE}   # news never adds a trade


def test_store_and_collector_keep_headlines(tmp_path, cfg, now):
    store = TelemetryStore(tmp_path / "news.db", cfg)
    item = make_item(now, "Shares plunge as oil shock hits")
    assert save_news(store, item) and not save_news(store, item)
    kept = news_between(store, now - timedelta(hours=1), now + timedelta(hours=1))
    assert kept == [item]

    class Wire(SyntheticFeed):
        name = "wire"

        def fetch_news(self, when):
            return [{"ts": when.isoformat(), "headline": "Stocks surge after policy rate cut"}, {"headline": ""}]

    assert collect_feed_news(Wire(cfg=cfg), store, now + timedelta(minutes=5), cfg) == 1
    assert collect_feed_news(SyntheticFeed(cfg=cfg), store, now, cfg) == 0          # a feed without headlines
    assert [i.headline for i in news_between(store, now, now + timedelta(hours=1))] == [
        "Shares plunge as oil shock hits", "Stocks surge after policy rate cut"]
    collector = news_collector(Wire(cfg=cfg, seed=4), store, cfg, pause=lambda s: None)
    open_at = now.replace(hour=11, minute=0)
    assert collector.step(open_at) == "captured"
    assert len(news_between(store, open_at - timedelta(minutes=1), open_at + timedelta(minutes=1))) == 1
    store.close()


def test_synthetic_news_is_late_and_noisy(cfg):
    shocks = synthetic_shocks(40, seed=3, every=5)
    raw = synthetic_history(date(2025, 1, 6), 40, cfg, interval_minutes=60, seed=3, strikes_each_side=8, shocks=shocks)
    items = synthetic_news(raw, shocks, cfg, seed=3)
    hits = shock_times(raw, shocks, cfg)
    days = sorted({ts.date() for ts, _ in raw})
    majors = [i for i in items if is_major(i)]
    assert len(majors) >= len(shocks) and len(items) > 2 * len(shocks)
    for day, when in hits.items():
        reports = [i for i in majors if i.ts.date() == day]
        assert reports
        if shocks[days.index(day)].at is not None:
            assert all(i.ts >= when for i in reports)            # intraday shocks are reported after the move


def test_news_rules_reduce_losses_on_event_days(cfg):
    """Done when: in backtest mode, news-triggered rules reduce losses on event days (surprise shocks
    the calendar cannot know about, headlines up to 40 minutes late, false alarms, a share with the wrong
    sign; worlds the defaults were not tuned on)."""
    base_loss = news_loss = 0.0
    lower = alerts = paused = 0
    for seed in (5, 6, 7, 8):
        shocks = synthetic_shocks(120, seed=seed, every=8, overnight_share=0.4, scheduled_share=0.0)
        raw = synthetic_history(date(2025, 1, 6), 120, cfg, interval_minutes=30, seed=seed, strikes_each_side=10,
                                realized_ratio=0.6, shocks=shocks)
        world, items, hit = price_history(raw, cfg), synthetic_news(raw, shocks, cfg, seed=seed), shock_times(raw, shocks, cfg)
        for key in ("short_strangle", "iron_condor"):
            plan = Plan(key, LIBRARY[key], entry_times=(time(10, 0), time(13, 30)))
            base = backtest(plan, world, cfg)
            with_news = backtest(plan, world, cfg, news=NewsSL(items, NewsRules(), cfg))
            b, n = event_day_loss(base.trades, hit), event_day_loss(with_news.trades, hit)
            base_loss += b["loss"]
            news_loss += n["loss"]
            lower += n["loss"] < b["loss"]
            alerts += len(with_news.news_alerts)
            paused += sum("news pause" in s["reason"] for s in with_news.skipped)
    assert news_loss < 0.95 * base_loss
    assert lower >= 6
    assert alerts > 0 and paused > 0
