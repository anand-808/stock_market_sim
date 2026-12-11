"""Command line for the first sprint.

    python -m optionselling.cli demo [--at 2026-12-01T10:30] [--seed 7]
    python -m optionselling.cli collect --feed synthetic [--once] [--db data/telemetry.db]
    python -m optionselling.cli replay --at 2026-12-01T11:07
    python -m optionselling.cli gaps --start 2026-12-01 --end 2026-12-12
    python -m optionselling.cli add-event --day 2026-12-05 --category rbi --title "Policy" --importance 3
    python -m optionselling.cli import-bars --csv history.csv [--columns '{"day": "Date"}'] [--vix-csv vix.csv [--vix-columns '{...}']]
    python -m optionselling.cli import-chain --csv eod.csv [--columns '{...}'] [--kinds '{"X": "U", "Y": "L"}']
    python -m optionselling.cli study --start 2026-12-01 --end 2026-12-31 [--lookahead 60]
    python -m optionselling.cli ui [--port 8765] [--db data/desk.db] [--fill-days 3] [--login-file f.json] [--no-login]
    python -m optionselling.cli set-login --username NAME [--login-file f.json] [--password-stdin]
    python -m optionselling.cli telegram-setup [--chat-id 123] [--categories trades alerts news]
    python -m optionselling.cli telegram-test [--text "hello"]
    python -m optionselling.cli sim-demo [--seed 7]
    python -m optionselling.cli add-cue --day 2026-12-01 --name gift_nifty --value 24120
    python -m optionselling.cli session-gap --day 2026-12-02
    python -m optionselling.cli backtest [--days 40] [--ratio 0.6] [--seed 3] [--reveal-final]
    python -m optionselling.cli buyer-test [--db data/telemetry.db --start 2025-11-20 --end 2026-11-18] [--worlds 3] [--time-stop 120]
    python -m optionselling.cli buyer-test --db data/telemetry.db --captures --start 2026-12-01 --end 2026-12-31
    python -m optionselling.cli volatility [--db data/telemetry.db] [--iv 0.14]
    python -m optionselling.cli edge [--window 1] [--sigma 0.12]
    python -m optionselling.cli move-signals [--days 420] [--gap-bias 0] [--db data/telemetry.db]
    python -m optionselling.cli carry-test [--days 150] [--gap-bias 0] [--sessions 1]
    python -m optionselling.cli regime [--days 300] [--db data/telemetry.db]
    python -m optionselling.cli evaluate --strategy short_strangle [--holding intraday] [--fall-table t.json] [--premium-model m.json]
    python -m optionselling.cli fall-study [--days 1500] [--db data/telemetry.db] [--move -2.0] [--save t.json]
    python -m optionselling.cli premium-model [--days 500] [--db data/telemetry.db --start 2026-01-01 --end 2026-12-31] [--save m.json]
    python -m optionselling.cli review-trades --db data/desk.db
    python -m optionselling.cli generate [--sides selling buying] [--sizing volatility] [--rejected]
    python -m optionselling.cli generator-test [--days 63] [--seed 7] [--db data/paper.db --start 2026-01-05 --end 2026-03-31]
    python -m optionselling.cli paper --feed synthetic --db data/paper.db [--once] [--simulate-days 20 --start 2026-01-05]
    python -m optionselling.cli overnight [--strategies short_strangle long_call] [--event Policy]
    python -m optionselling.cli overnight-test [--strategy iron_condor] [--worlds 4]
    python -m optionselling.cli add-news --headline "Shares slide as oil shock hits" [--at 2026-12-01T10:05]
    python -m optionselling.cli import-news --file headlines.csv [--lexicon words.json]
    python -m optionselling.cli news [--hours 24] [--db data/desk.db]
    python -m optionselling.cli news-test [--worlds 4]
"""
from __future__ import annotations

import argparse
import json
import math
from contextlib import closing
from datetime import date, datetime, timedelta
from pathlib import Path

from .analyzer import analyze, pairs_from_store, wall_band_study, summary_text
from .clock import localize, now_local, previous_trading_days, session_bounds
from .config import DEFAULT, Settings
from .feeds import FileFeed, SyntheticFeed, create_broker_feed
from .model import Event, EVENT_CATEGORIES, finite
from .pricing import PricedChain, price_chain
from .news import news_collector
from .strategies import LIBRARY, build, describe, payoff_at_expiry, payoff_today, exit_levels
from .telemetry import (
    TelemetryStore,
    import_nse_vix,
    import_nse_daily_bars,
    import_nse_chain,
)


def _settings(args) -> Settings:
    return Settings.from_json(args.config) if getattr(args, "config", None) else DEFAULT


def _money(value: float) -> str:
    if value == math.inf:
        return "unbounded"
    if value == -math.inf:
        return "unbounded"
    return f"{value:,.0f}"


def _pct(value: float) -> str:
    return f"{value * 100:6.2f}" if finite(value) else "   n/a"


def _print_priced(priced: PricedChain, expiry: date, width: int = 4) -> None:
    fwd = priced.futures[expiry]
    step = priced.frame.strike_step(expiry)
    center = priced.central_strike(expiry)
    print(f"\nPricing engine  expiry {expiry}  futures {fwd:,.2f}  {priced.taus[expiry] * 365:.2f} days")
    curve = priced.curves.get(expiry)
    if curve:
        print(f"IV smile: degree {curve.degree}, {curve.points} points, rmse {curve.rmse * 100:.3f} IV pts")
    print(f"{'strike':>8} {'k':>2} {'value':>9} {'IV%':>6} {'delta':>9} {'gamma':>9} "
          f"{'decay/d':>8} {'noise/pt':>9} {'curve%':>6} {'gap':>7}")
    for p in priced.rows_of(expiry):
        if abs(p.strike - center) > width * step:
            continue
        s = p.sens
        print(
            f"{p.strike:8,.0f} {p.kind.value:>2} {p.market_value:9.2f} {_pct(p.iv)} "
            f"{(s.delta if s else math.nan):9.3f} {(s.gamma if s else math.nan):9.5f} "
            f"{(s.theta if s else math.nan):8.2f} {(s.vega if s else math.nan):9.2f} "
            f"{_pct(p.curve_iv)} {p.gap:7.2f}"
        )


def _print_strategy(desc: dict) -> None:
    risk = "defined risk" if desc["defined_risk"] else "open risk"
    print(f"\n{desc['title']}  ({risk}, expiry {desc['expiry']})")
    for c in desc["legs"]:
        print(f"  {c['side']:>7} {c['units']} x {c['kind']} {c['strike']:,.0f} @ {c['entry']:,.2f}  "
              f"IV {c['entry_iv'] * 100:.2f}")
    print(f"  net premium {desc['net_premium']:,.0f}   max profit {_money(desc['max_profit'])}   "
          f"max loss {_money(desc['max_loss'])}")
    bps = ", ".join(f"{x:,.1f}" for x in desc["breakevens"]) or "none"
    print(f"  breakevens {bps}")
    hr = desc["margin"]
    print(f"  margin estimate {hr['total']:,.0f} (scan {hr['scan_loss']:,.0f} + exposure {hr['exposure']:,.0f})")
    rl = desc["exit"]
    print(f"  SL at P and L {rl['sl_gd']:,.0f}   target at {rl['target_gd']:,.0f}   time exit {rl['time_exit'][11:16]}")
    s = desc["net_greeks"]
    print(f"  net delta {s['delta']:,.1f}  gamma {s['gamma']:,.3f}  theta/day {s['theta']:,.0f}  "
          f"vega/pt {s['vega']:,.0f}")


def _cmd_demo(args) -> None:
    cfg = _settings(args)
    now = localize(datetime.fromisoformat(args.at), cfg) if args.at else now_local(cfg)
    feed = SyntheticFeed(spot=args.spot, seed=args.seed, move_spot=False, cfg=cfg)
    frame = feed.fetch_frame(now)
    priced = price_chain(frame, cfg, now)
    expiry = priced.nearest_expiry()
    print(summary_text(analyze(frame, expiry=expiry, priced=priced, cfg=cfg)))
    _print_priced(priced, expiry)

    builds = {}
    for key, template in LIBRARY.items():
        b = build(template, priced, expiry, cfg=cfg)
        builds[key] = b
        _print_strategy(describe(b, priced, cfg))

    grid = [frame.spot * (1 + x / 100) for x in (-3, -2, -1, 0, 1, 2, 3)]
    print("\nPayoff at expiry / today across spot moves")
    print(f"{'strategy':<28}" + "".join(f"{x:>+12.0f}%" for x in (-3, -2, -1, 0, 1, 2, 3)))
    for key, b in builds.items():
        at_h = payoff_at_expiry(b, grid)
        today = payoff_today(b, grid, priced.taus[expiry], priced.rate)
        print(f"{b.title:<28}" + "".join(f"{round(v) + 0.0:>13,.0f}" for v in at_h))
        print(f"{'  today':<28}" + "".join(f"{round(v) + 0.0:>13,.0f}" for v in today))

    store = TelemetryStore(":memory:", cfg)
    store.save_frame(frame)
    b = builds["short_straddle"]
    levels = exit_levels(b, cfg)
    state = {"spot": frame.spot, "vix": frame.vix}
    store.open_sim_trade("demo-1", b.key, [c.to_dict() for c in b.legs], b.net_premium(),
                       levels.sl_gd, levels.target_gd, state, ts=now)
    store.change_sim_trade("demo-1", "sl", levels.sl_gd, levels.sl_gd * 0.8, "tighten after decay", state,
                         ts=now + timedelta(minutes=45))
    store.close_sim_trade("demo-1", "target", exit_value=0.0, gd=levels.target_gd, market_state=state,
                        ts=now + timedelta(hours=2))
    journal = store.sim_trade_journal("demo-1")
    print(f"\nTrade journal demo-1: {journal['strategy']}, status {journal['status']}, "
          f"{len(journal['changes'])} change(s), exited on {journal['exit_reason']} at P and L {journal['gd']:,.0f}")
    store.close()


def _make_feed(name: str, path: str | None, cfg: Settings, token: str | None = None):
    if name == "synthetic":
        return SyntheticFeed(cfg=cfg)
    if name == "file":
        if not path:
            raise ValueError("--path is needed for the file feed")
        return FileFeed(path)
    creds = {"token": token} if token else None
    return create_broker_feed(name, credentials=creds, cfg=cfg)


def _cmd_collect(args) -> None:
    cfg = _settings(args)
    store = TelemetryStore(args.db or cfg.sqlite_path, cfg)
    feed = _make_feed(args.feed, args.path, cfg, getattr(args, "token", None))
    collector = news_collector(feed, store, cfg)   # step 15: also keeps the feed's headlines
    try:
        if args.once:
            capture_id = collector.capture(now_local(cfg), args.kind)
            print(f"snapshot id: {capture_id}")
        else:
            collector.loop(poll_seconds=args.poll)
    finally:
        feed.close()
        store.close()


def _cmd_replay(args) -> None:
    cfg = _settings(args)
    with closing(TelemetryStore(args.db or cfg.sqlite_path, cfg)) as store:
        result = store.replay_chain(datetime.fromisoformat(args.at), args.max_staleness)
        if result is None:
            print("no snapshot at or before that time")
            return
        print(f"snapshot {result.capture_id} ({result.kind}), {result.staleness_seconds / 60:.1f} min old, "
              f"flags: {','.join(result.flags) or 'none'}")
        priced = price_chain(result.frame, cfg)
        print(summary_text(analyze(result.frame, priced=priced, cfg=cfg)))


def _cmd_gaps(args) -> None:
    cfg = _settings(args)
    with closing(TelemetryStore(args.db or cfg.sqlite_path, cfg)) as store:
        start, end = date.fromisoformat(args.start), date.fromisoformat(args.end)
        for report in store.coverage(start, end):
            print(report.text())
        days = previous_trading_days(end, args.streak, store.holidays())
        print(f"clean streak of {args.streak} trading days ending {end}: {store.clean_streak(end, args.streak)} "
              f"({days[0]} .. {days[-1]})")


def _cmd_add_event(args) -> None:
    cfg = _settings(args)
    with closing(TelemetryStore(args.db or cfg.sqlite_path, cfg)) as store:
        store.add_event(Event(day=args.day, category=args.category, title=args.title, importance=args.importance,
                              at=args.time))
        print("event stored")


def _cmd_import_bars(args) -> None:
    cfg = _settings(args)
    if not args.csv and not args.vix_csv:
        print("give --csv (daily bars), --vix-csv (closing VIX per day), or both")
        return
    with closing(TelemetryStore(args.db or cfg.sqlite_path, cfg)) as store:
        if args.csv:
            count = import_nse_daily_bars(store, args.csv, json.loads(args.columns) if args.columns else None)
            print(f"imported {count} daily bars")
        if args.vix_csv:
            updated, missing = import_nse_vix(store, args.vix_csv,
                                                  json.loads(args.vix_columns) if args.vix_columns else None)
            print(f"closing VIX set on {updated} daily bars" + (f"; {missing} days had no bar" if missing else ""))


def _cmd_import_chain(args) -> None:
    cfg = _settings(args)
    with closing(TelemetryStore(args.db or cfg.sqlite_path, cfg)) as store:
        count = import_nse_chain(
            store, args.csv,
            json.loads(args.columns) if args.columns else None,
            json.loads(args.kinds) if args.kinds else None,
        )
        print(f"imported {count} end-of-day snapshots")


def _cmd_study(args) -> None:
    cfg = _settings(args)
    with closing(TelemetryStore(args.db or cfg.sqlite_path, cfg)) as store:
        start = localize(datetime.fromisoformat(args.start), cfg)
        end = localize(datetime.fromisoformat(args.end), cfg) + timedelta(days=1)
        stats = wall_band_study(pairs_from_store(store, start, end, args.lookahead, cfg))
        print(json.dumps(stats, indent=2))


def _cmd_sim_demo(args) -> None:
    """Step 5 and step 20 in one trade: place, track and exit on a synthetic market, with the journal."""
    from .feeds import SyntheticFeed
    from .buyer import LimitBreach, RiskBook
    from .simulator import Simulator
    from .strategies import BUYING_LIBRARY

    cfg = _settings(args)
    start = localize(datetime.fromisoformat(args.at), cfg) if args.at else localize(datetime(2026, 11, 30, 9, 30), cfg)
    feed = SyntheticFeed(spot=args.spot, seed=args.seed, move_spot=True, expiry_base=start.date(), cfg=cfg)
    sim = Simulator(cfg, feed=feed, mode="manual", risk=RiskBook(cfg=cfg))
    priced = sim.snapshot(start)
    for template in (LIBRARY["short_straddle"], LIBRARY["iron_condor"],
                     BUYING_LIBRARY["long_call"], BUYING_LIBRARY["long_straddle"]):
        try:
            sim.place(build(template, priced, cfg=cfg), priced, start)
        except LimitBreach as err:
            print(f"{template.title}: refused ({'; '.join(err.reasons)})")
    now = start
    while sim.open_positions() and now < start + timedelta(days=3):
        now += timedelta(minutes=cfg.capture_interval_minutes)
        open_dt, close_dt = session_bounds(now.date(), cfg)
        if not (open_dt <= now <= close_dt) or now.weekday() >= 5:
            continue
        sim.mark(sim.snapshot(now), now)
    print(f"{'trade':<6} {'strategy':<24} {'side':<10} {'exited':<17} {'reason':<16} {'P and L':>10}")
    for pos in sim.positions.values():
        when = pos.exited_at.strftime("%m-%d %H:%M") if pos.exited_at else "open"
        gd = pos.final_gd if pos.final_gd is not None else (pos.last_mark.gd if pos.last_mark else float("nan"))
        print(f"{pos.trade_id:<6} {pos.build.title:<24} {pos.family:<10} {when:<17} {pos.exit_reason or '-':<16} {gd:>10,.0f}")
    print("\nJournal")
    for a in sim.journal():
        detail = a["detail"]
        extra = detail.get("reason") or detail.get("strategy") or detail.get("milestone") or ""
        print(f"  {a['ts'][5:16]} {a['trade_id'] or '-':<6} {a['action']:<16} {extra}")
    print("\nBuyer metrics", json.dumps(sim.risk.metrics(), default=str))


def _fmt_metrics(m) -> str:
    if not isinstance(m, dict):
        return str(m)
    if not m.get("trades"):
        return "no trades"
    return (f"trades {m['trades']:>3}  win {m['win_rate'] * 100:5.1f}%  expectancy {m['expectancy']:>8,.0f}  "
            f"total {m.get('gd_total', 0):>10,.0f}  costs {m.get('costs', 0):>8,.0f}  "
            f"longest losing streak {m['longest_losing_streak']}  max drawdown {m['max_drawdown']:>9,.0f}")


def _cmd_backtest(args) -> None:
    """Step 10: backtest simple, bad and edge-tagged plans over history, with costs."""
    from .edge import edge_check
    from .harness import (Plan, bars_from_history, fixed_buyer_rules, price_history, backtest,
                          store_history, synthetic_history, walk_forward_splits)
    from .strategies import BUYING_LIBRARY, with_strike_style
    from .volatility import BaselineForecaster, rule_regime

    cfg = _settings(args)
    if args.db:
        with closing(TelemetryStore(args.db, cfg)) as store:
            start = localize(datetime.fromisoformat(args.start), cfg)
            end = localize(datetime.fromisoformat(args.end), cfg) + timedelta(days=1)
            history = store_history(store, start, end)
    else:
        start_day = date.fromisoformat(args.start) if args.start else date(2026, 1, 5)
        history = synthetic_history(start_day, args.days, cfg, interval_minutes=args.interval, seed=args.seed,
                                    realized_ratio=args.ratio)
    priced = price_history(history, cfg)
    if not priced:
        print("no history to replay")
        return
    bars = bars_from_history(priced)
    regimes = rule_regime(bars)

    def edge_tag(p, b, ctx):
        closes = ctx["closes"]
        if len(closes) < 4:
            return "unknown"
        sigma = BaselineForecaster(3).fit([{"close": c} for c in closes[-4:]]).forecast(1)
        c = b.legs[0]
        return edge_check(p, c.kind, c.strike, c.expiry, 0.25, sigma, cfg).verdict

    plans = [
        Plan("simple: short strangle", LIBRARY["short_strangle"]),
        Plan("bad: OTM long strangle daily", with_strike_style(BUYING_LIBRARY["long_strangle"], "otm")),
        Plan("long straddle, edge-tagged", BUYING_LIBRARY["long_straddle"], tag=edge_tag),
        Plan("long call, step 20 rules", BUYING_LIBRARY["long_call"]),
        Plan("long call, fixed SL and target", BUYING_LIBRARY["long_call"], buyer_rules=fixed_buyer_rules()),
    ]
    days = sorted({ts.date() for ts, _ in priced})
    splits = walk_forward_splits(days, folds=3)
    print(f"History: {len(priced)} snapshots over {len(days)} trading days "
          f"({days[0]} .. {days[-1]}); final period {splits[-1][1]} .. {splits[-1][2]} kept untouched")
    for plan in plans:
        res = backtest(plan, priced, cfg, regimes=regimes)
        print(f"\n{plan.name}")
        print(f"  all       {_fmt_metrics(res.metrics())}")
        for label, m in res.by_split(splits, reveal_final=args.reveal_final).items():
            print(f"  {label:<9} {_fmt_metrics(m)}")
        for regime, m in sorted(res.by("regime").items(), key=lambda kv: str(kv[0])):
            print(f"  regime {str(regime):<9} {_fmt_metrics(m)}")
        if plan.tag is not None:
            for tag, m in sorted(res.by("tag").items(), key=lambda kv: str(kv[0])):
                print(f"  edge {str(tag):<10} {_fmt_metrics(m)}")
        print(f"  exits  {res.reasons()}")


def _cmd_volatility(args) -> None:
    """Step 6: realized estimators, forecasts, walk-forward validation against the baseline, IV gap."""
    from .volatility import FORECASTERS, forecast_report, synthetic_daily_bars, walk_forward_validation

    cfg = _settings(args)
    if args.db:
        with closing(TelemetryStore(args.db, cfg)) as store:
            bars = store.daily_bars()
        source = "stored daily bars"
    else:
        bars = synthetic_daily_bars(date(2022, 1, 3), args.days, seed=args.seed)
        source = "synthetic daily bars"
    if len(bars) < 60:
        print(f"{len(bars)} daily bars: need at least 60")
        return
    iv = args.iv if args.iv is not None else (bars[-1].get("vix_close") or 0) / 100.0 or None
    report = forecast_report(bars, iv=iv, days_to_expiry=args.expiry_days)
    print(f"{len(bars)} {source}, last {bars[-1]['day']}")
    print("Realized (20 days): " + ", ".join(f"{k} {v * 100:.2f}%" for k, v in report["realized"].items()))
    for name, f in report["forecasts"].items():
        text = f.get("error") or f"next day {f['next_day'] * 100:.2f}%, to expiry {f['to_expiry'] * 100:.2f}%"
        print(f"  {name:<20} {text}")
    if "gap" in report:
        g = report["gap"]
        print(f"IV {g['iv'] * 100:.2f}% vs forecast {g['forecast'] * 100:.2f}%: gap {g['gap'] * 100:+.2f} pts, "
              f"{g['verdict']} (favours {g['favours']})")
    if len(bars) >= 300:
        print("Walk-forward validation (next-day whole-day variance, QLIKE; lower is better):")
        for name in ("har_rv", "gjr_garch"):
            res = walk_forward_validation(bars, FORECASTERS[name], start=max(250, len(bars) // 2), refit_every=50)
            print(f"  {name:<20} {res['qlike_model']:.4f} vs baseline {res['qlike_baseline']:.4f}: "
                  f"{'beats' if res['beats_baseline'] else 'does not beat'} the baseline ({res['improvement_pct']:+.1f}%)")


def _cmd_edge(args) -> None:
    """Step 22: cheap, fair or rich verdicts for buying candidates on a synthetic market."""
    from .edge import scan_edges
    from .feeds import SyntheticFeed

    cfg = _settings(args)
    now = localize(datetime.fromisoformat(args.at), cfg) if args.at else localize(datetime(2026, 11, 30, 10, 30), cfg)
    priced = price_chain(SyntheticFeed(spot=args.spot, seed=args.seed, move_spot=False, cfg=cfg).fetch_frame(now), cfg, now)
    print(f"Spot {priced.frame.spot:,.2f}, forecast volatility {args.sigma * 100:.2f}%, window {args.window} day(s)")
    print(f"{'style':<9} {'k':<2} {'strike':>8} {'premium':>8} {'latent':>8} {'forecast':>9} {'balance':>9} {'P(exceed)':>9} "
          f"{'EV/option':>8}  verdict")
    for e in scan_edges(priced, args.window, args.sigma, cfg, expiries=[priced.nearest_expiry()]):
        print(f"{e.style:<9} {e.kind:<2} {e.strike:>8,.0f} {e.premium:>8.2f} {e.implied_move:>8.1f} {e.forecast_move:>9.1f} "
              f"{e.balance_move:>+9.1f} {e.prob_exceed * 100:>8.1f}% {e.ev_per_option:>8.1f}  {e.verdict}"
              + (f"  ({e.suggestion})" if e.suggestion else ""))


def _history_for(args, cfg):
    from .harness import store_history, synthetic_history

    if args.db:
        with closing(TelemetryStore(args.db, cfg)) as store:
            start = localize(datetime.fromisoformat(args.start), cfg)
            end = localize(datetime.fromisoformat(args.end), cfg) + timedelta(days=1)
            return store_history(store, start, end), "stored snapshots"
    start_day = date.fromisoformat(args.start) if args.start else date(2024, 1, 8)
    return (synthetic_history(start_day, args.days, cfg, interval_minutes=60, seed=args.seed, realized_ratio=1.0,
                              strikes_each_side=8, gap_bias=args.gap_bias),
            f"synthetic history (gap bias {args.gap_bias})")


def _cmd_move_signals(args) -> None:
    """Step 21: build decision samples, validate the move model against the baseline, give the verdict."""
    from datetime import time as clock_time

    from .move import available_backend, build_samples, walk_forward_validate

    cfg = _settings(args)
    history, label = _history_for(args, cfg)
    samples = build_samples(history, decision_time=clock_time(15, 10), window_sessions=args.sessions, cfg=cfg,
                            window_end="open" if args.to_open else "same_time")
    print(f"{len(samples)} decision samples from {label}; backend {available_backend()}; "
          f"window to the {'next open' if args.to_open else f'same time {args.sessions} session(s) later'}")
    try:
        rep = walk_forward_validate(samples, folds=4, min_train=max(80, len(samples) // 3))
    except ValueError as err:
        print(f"Not enough history: {err}")
        return
    print(f"{'fold':<6} {'Brier model':>11} {'Brier ref':>10} {'calls':>6} {'hit':>6} {'after costs':>12} "
          f"{'ref hit':>8} {'ref after costs':>16}  beats")
    for f in rep["folds"]:
        m, r = f["model"], f["baseline"]
        print(f"{f['fold']:<6} {m['brier']:>11.4f} {r['brier']:>10.4f} {m['calls']:>6} {m['hit_rate']:>6.2f} "
              f"{m['avg_move_after_costs']:>12.1f} {r['hit_rate']:>8.2f} {r['avg_move_after_costs']:>16.1f}  {f['beats']}")
    for title, groups in (("regime", rep["by_regime"]), ("day type", rep["by_day_type"])):
        for name, g in groups.items():
            print(f"  {title} {name:<12} model hit {g['model']['hit_rate']:.2f} ({g['model']['calls']} calls), "
                  f"baseline hit {g['baseline']['hit_rate']:.2f}")
    if rep["verdict"] == "model":
        print("Verdict: the model beats the baseline consistently, after costs. Use it for buyer direction.")
    else:
        print("Verdict: no consistent edge over the baseline. The buyer side stays rule-based.")


def _cmd_carry_test(args) -> None:
    """Step 23: carry trades chosen by the rule against buying at every close, after costs."""
    from datetime import time as clock_time

    from .carry import CarryRules, carry_rule_builder, every_close_builder
    from .harness import Plan, price_history, backtest
    from .strategies import BUYING_LIBRARY

    cfg = _settings(args)
    history, label = _history_for(args, cfg)
    priced = price_history(history, cfg)
    holding = "btst" if args.sessions <= 1 else "swing"
    rules = CarryRules(max_sessions=args.sessions, paths=400)
    print(f"{len(priced)} snapshots from {label}; {holding} trades decided at 15:10")
    results = {}
    for name, builder in (("carry by rule", carry_rule_builder(cfg, rules)),
                          ("buy at every close", every_close_builder(cfg, holding=holding))):
        plan = Plan(name, BUYING_LIBRARY["long_call"], entry_times=(clock_time(15, 10),), holding=holding,
                    builder=builder)
        res = backtest(plan, priced, cfg)
        results[name] = res
        worst = min((r.gd + r.premium_paid + r.costs for r in res.trades), default=0.0)
        print(f"  {name:<24} {_fmt_metrics(res.metrics())}")
        print(f"  {'':<24} exits {res.reasons()}; worst loss beyond premium and costs: {min(worst, 0):,.0f}")
    better = results["carry by rule"].metrics()["expectancy"] > results["buy at every close"].metrics()["expectancy"]
    print("Carry rule has the better expectancy after costs." if better else
          "Carry rule does not beat buying at every close on this history.")


def _cmd_regime(args) -> None:
    """Step 8: fit the regime model, compare with the rules (and true regimes on synthetic history),
    and replay a same-day buying plan per regime."""
    from .harness import Plan, bars_from_history, price_history, backtest, synthetic_history, synthetic_regime_path
    from .regime import compare_with_rules, current_regime, regime_separation, regimes_for_entry, regimes_without_look_ahead
    from .strategies import BUYING_LIBRARY
    from .volatility import rule_regime

    cfg = _settings(args)
    truth = None
    if args.db:
        with closing(TelemetryStore(args.db, cfg)) as store:
            bars = store.daily_bars()
        raw = None
    else:
        regime_path = synthetic_regime_path(args.days, seed=args.seed)
        raw = synthetic_history(date(2025, 1, 6), args.days, cfg, interval_minutes=60, seed=args.seed,
                                strikes_each_side=10, regime_path=regime_path)
        bars = bars_from_history(raw)
        truth = {b["day"]: r for b, r in zip(bars, regime_path)}
    if len(bars) < 100:
        print(f"{len(bars)} daily bars: need at least 100")
        return
    now = current_regime(bars)
    print(f"Today ({now.day}): {now.regime} with probability {now.probability:.2f}; "
          + ", ".join(f"{k} {v:.2f}" for k, v in now.probabilities.items()))
    calls = regimes_without_look_ahead(bars, warmup=min(120, len(bars) // 2))
    print("Agreement:", json.dumps({k: round(v, 3) if isinstance(v, float) else v
                                    for k, v in compare_with_rules(bars, calls, truth).items()}))
    if raw is not None:
        hist = price_history(raw, cfg)
        for label, smap in (("model", regimes_for_entry(calls, bars)), ("rules", regimes_for_entry(rule_regime(bars), bars))):
            res = backtest(Plan("same-day long straddle", BUYING_LIBRARY["long_straddle"]), hist, cfg, regimes=smap)
            sep = regime_separation(res.trades, "stressed", "calm")
            print(f"  {label:<6} " + "  ".join(f"{k}: {m['trades']} trades, {m['expectancy']:,.0f}" for k, m in res.by("regime").items() if k)
                  + f"  | stressed vs calm t = {sep['t']:.2f}")


def _cmd_evaluate(args) -> None:
    """Step 11: should I take this order? On a synthetic market with synthetic daily history (with the
    step 7 fall-response table and the step 9 premium model when given)."""
    from .desk import build_for
    from .evaluator import evaluate_entry
    from .regime import regime_view

    cfg = _settings(args)
    now, priced, bars = _synthetic_market(args, cfg)
    if args.move is not None:
        prev_close = [x for x in bars if x["day"] < now.date().isoformat()][-1]["close"]
        frame = SyntheticFeed(spot=prev_close * (1 + args.move / 100.0), seed=args.seed, move_spot=False,
                              cfg=cfg).fetch_frame(now)
        priced = price_chain(frame, cfg, now)
    fall_table = premium_model = None
    if args.fall_table:
        from .fall_response import FallResponseTable

        fall_table = FallResponseTable.load(args.fall_table)
    if args.premium_model:
        from .premium_model import PremiumModel

        premium_model = PremiumModel.load(args.premium_model)
    regime = regime_view(bars)
    b = build_for(args.strategy, priced, priced.nearest_expiry(), cfg, holding=args.holding)
    v = evaluate_entry(b, priced, bars, now, args.holding if b.net_premium() < 0 else "intraday", cfg,
                        regime=regime["regime"] if regime else None, fall_table=fall_table, premium_model=premium_model)
    print(f"{b.title}: {'TAKE' if v.take else 'SKIP'} ({v.side}, {v.holding}); regime {regime['regime'] if regime else 'n/a'}")
    for k, val in v.numbers.items():
        if isinstance(val, dict):
            continue
        print(f"  {k:<30} {val:,.4f}" if isinstance(val, float) else f"  {k:<30} {val}")
    for c in v.checks:
        print(f"  [{c.status}] {c.name}: {c.detail}")
    for line in v.breaches:
        print(f"  HARD RULE: {line}")
    print("Reasons: " + "; ".join(v.reasons))


def _synthetic_market(args, cfg):
    """A synthetic snapshot with daily history ending at its level (shared by evaluate and pick)."""
    from .feeds import SyntheticFeed
    from .volatility import synthetic_daily_bars

    now = localize(datetime.fromisoformat(args.at), cfg) if args.at else localize(datetime(2026, 11, 30, 10, 30), cfg)
    priced = price_chain(SyntheticFeed(spot=args.spot, seed=args.seed, move_spot=False, cfg=cfg).fetch_frame(now), cfg, now)
    raw = synthetic_daily_bars(now.date() - timedelta(days=440), 300, seed=args.seed, long_trade_vol=0.12)
    scale = priced.frame.spot / raw[-1]["close"]
    bars = [dict(b, open=b["open"] * scale, high=b["high"] * scale, low=b["low"] * scale, close=b["close"] * scale) for b in raw]
    return now, priced, bars


def _cmd_pick(args) -> None:
    """Step 12: candidates for both sides on a synthetic market, optionally ranked by the evaluator."""
    from .picker import pick, rank_with_evaluator

    cfg = _settings(args)
    now, priced, bars = _synthetic_market(args, cfg)
    for side in (("selling", "buying") if args.side == "both" else (args.side,)):
        p = pick(priced, bars, side, now, cfg=cfg)
        if args.rank:
            p = rank_with_evaluator(p, priced, bars, now, cfg=cfg)
        s = p.situation
        if side == "selling" or args.side != "both":
            print(f"{s.day}: regime {s.regime} ({s.regime_source}), trend {s.trend:+d} (z {s.trend_z:+.2f}), "
                  f"IV {s.iv * 100:.1f} vs forecast {s.forecast * 100:.1f} ({s.iv_verdict}), "
                  f"put wall {s.put_wall:,.0f} / wall {s.call_wall:,.0f}, "
                  f"event {s.event or 'none'}, sharp fall {s.sharp_fall}, IV spiked {s.iv_spiked}")
        print(f"  {side}:")
        for c in p.candidates:
            extra = ""
            if c.evaluation:
                e = c.evaluation
                extra = f"  [{'take' if e.get('take') else 'skip'}" + (f", EV {e['expected_value']:,.0f}]" if "expected_value" in e else "]")
            print(f"    {c.score:.2f}  {c.title:<26} {c.reasons[0]}{extra}")


def _regime_worlds(args, cfg):
    from .harness import price_history, synthetic_history, synthetic_regime_path

    for seed in range(args.seed, args.seed + args.worlds):
        path = synthetic_regime_path(args.days, seed=seed)
        yield seed, price_history(synthetic_history(date(2025, 1, 6), args.days, cfg, interval_minutes=60, seed=seed,
                                                    strikes_each_side=10, regime_path=path), cfg)


def _risk_line(label: str, r: dict) -> str:
    return (f"{label:<22} trades {r['trades']:>4}  mean {r['mean']:>9,.0f}  ratio {r['ratio']:+.3f}  "
            f"tail {r['tail']:>9,.0f}  max drawdown {r['max_drawdown']:>10,.0f}")


def _cmd_pick_test(args) -> None:
    """Step 12 done-when: the regime-based choice against a fixed strategy on regime-switching worlds."""
    from .harness import Plan, backtest
    from .picker import picker_builder
    from .strategies import FULL_LIBRARY, LIBRARY

    cfg = _settings(args)
    fixed_key = args.fixed or ("short_strangle" if args.side == "selling" else "long_strangle")
    warm = lambda p, c: True if len(c["bars"]) >= 30 else "warming up"  # noqa: E731  same entry days as the picker
    pooled = {"picker": [], "fixed": []}
    for seed, world in _regime_worlds(args, cfg):
        builder = picker_builder(args.side, cfg)
        pk = backtest(Plan("regime-based choice", LIBRARY["short_strangle"], builder=builder), world, cfg)
        fx = backtest(Plan(f"fixed {fixed_key}", FULL_LIBRARY[fixed_key], entry_filter=warm), world, cfg)
        pooled["picker"] += pk.trades
        pooled["fixed"] += fx.trades
        chosen: dict = {}
        for p in builder.picks:
            chosen[p.top().key] = chosen.get(p.top().key, 0) + 1
        print(f"world {seed}: picker ratio {pk.risk_adjusted()['ratio']:+.3f} vs fixed {fx.risk_adjusted()['ratio']:+.3f}; "
              "chosen " + ", ".join(f"{k} {n}" for k, n in sorted(chosen.items(), key=lambda kv: -kv[1])))
    print(_risk_line("regime-based choice", pk.risk_adjusted(pooled["picker"])))
    print(_risk_line(f"fixed {fixed_key}", fx.risk_adjusted(pooled["fixed"])))


def _cmd_exit_test(args) -> None:
    """Step 13 done-when: the exit manager against fixed SL and target on regime-switching worlds."""
    from .harness import Plan, backtest
    from .exits import ExitManager, ExitManagerRules
    from .strategies import FULL_LIBRARY

    cfg = _settings(args)
    rules = ExitManagerRules(wall_break=args.wall_break, event_action=args.event_action)
    fall_table = None
    if args.fall_table:
        from .fall_response import FallResponseTable

        fall_table = FallResponseTable.load(args.fall_table)
    pooled = {"managed": [], "fixed": []}
    reasons: dict = {}
    for seed, world in _regime_worlds(args, cfg):
        fx = backtest(Plan("fixed", FULL_LIBRARY[args.strategy]), world, cfg)
        mg = backtest(Plan("managed", FULL_LIBRARY[args.strategy]), world, cfg,
                         exit_manager=ExitManager(rules, cfg, fall_table=fall_table))
        pooled["fixed"] += fx.trades
        pooled["managed"] += mg.trades
        for k, n in mg.reasons().items():
            reasons[k] = reasons.get(k, 0) + n
        print(f"world {seed}: managed ratio {mg.risk_adjusted()['ratio']:+.3f} vs fixed {fx.risk_adjusted()['ratio']:+.3f}")
    print(_risk_line("exit manager", mg.risk_adjusted(pooled["managed"])))
    print(_risk_line("fixed SL and target", fx.risk_adjusted(pooled["fixed"])))
    print("Exit reasons: " + ", ".join(f"{k} {n}" for k, n in sorted(reasons.items(), key=lambda kv: -kv[1])))


def _event_worlds(args, cfg, overnight_share: float, scheduled_share: float, interval: int):
    """Synthetic histories with event shocks (steps 14 and 15): (seed, history, priced history, shocks)."""
    from .harness import price_history, synthetic_history, synthetic_shocks

    for seed in range(args.seed, args.seed + args.worlds):
        shocks = synthetic_shocks(args.days, seed=seed, every=8, overnight_share=overnight_share,
                                  scheduled_share=scheduled_share)
        raw = synthetic_history(date(2025, 1, 6), args.days, cfg, interval_minutes=interval, seed=seed,
                                strikes_each_side=10, realized_ratio=0.6, shocks=shocks)
        yield seed, raw, price_history(raw, cfg), shocks


def _cmd_overnight(args) -> None:
    """Step 14: the overnight plan for trades placed on a synthetic market, shortly before the close."""
    from .overnight import OvernightPlanner
    from .simulator import Simulator
    from .strategies import FULL_LIBRARY, pick_expiry, with_holding

    cfg = _settings(args)
    now, priced, bars = _synthetic_market(args, cfg)
    sim = Simulator(cfg)
    for key in args.strategies:
        if key not in FULL_LIBRARY:
            print(f"unknown strategy {key}: choose from {', '.join(sorted(FULL_LIBRARY))}")
            return
        template, holding = FULL_LIBRARY[key], "intraday"
        if template.family == "buying":
            holding = args.holding
            template = with_holding(template, holding)
        expiry = pick_expiry(priced, template.expiry_rule) if template.expiry_rule else priced.nearest_expiry()
        sim.place(build(template, priced, expiry, units=2, cfg=cfg), priced, now, holding=holding)
    events = []
    if args.event:
        events.append(Event(day=args.event_day or (now + timedelta(days=1)).date().isoformat(), category="rbi",
                            title=args.event, importance=3, at="10:00"))
    planner = OvernightPlanner(cfg=cfg)
    for d in planner.decide(sim, priced, now, bars, None, events):
        n = d.numbers
        print(f"{d.trade_id} {sim.positions[d.trade_id].build.title} ({d.side}): {d.action.replace('_', ' ').upper()}")
        if "ev" in n:
            print(f"  mean change {n['ev']:,.0f}, theta {n['decay_night']:,.0f}, tail loss {n['tail']:,.0f}, "
                  f"through the SL {n['through_sl']:.0%}, gap sd {n['gap_sd_pct']:.2f}% "
                  f"({n['gaps']} nights: {n['basis']}), regime {n['regime']}, {n['night_hours']} h to the open")
        for r in d.reasons:
            print(f"  - {r}")


def _cmd_overnight_test(args) -> None:
    """Step 14 done-when: overnight losses with and without the plan, on worlds with event gaps."""
    from .harness import Plan, backtest, shock_events
    from .overnight import OvernightPlanner
    from .strategies import FULL_LIBRARY

    cfg = _settings(args)
    tot = {k: 0.0 for k in ("bd", "md", "bg", "mg", "bn", "mn")}
    worst = [0.0, 0.0]
    for seed, raw, world, shocks in _event_worlds(args, cfg, 0.6, 0.6, 60):
        events = shock_events(raw, shocks, cfg)
        base = backtest(Plan("hold", FULL_LIBRARY[args.strategy]), world, cfg, events=events)
        planned = backtest(Plan("plan", FULL_LIBRARY[args.strategy]), world, cfg, events=events,
                              overnight=OvernightPlanner(cfg=cfg))
        b, m = base.overnight_metrics(), planned.overnight_metrics()
        for k, src in (("d", "loss"), ("g", "profit"), ("n", "net")):
            tot["b" + k] += b[src]
            tot["m" + k] += m[src]
        worst = [min(worst[0], b["worst"]), min(worst[1], m["worst"])]
        plans: dict = {}
        for d in planned.overnight_decisions:
            plans[d["action"]] = plans.get(d["action"], 0) + 1
        print(f"world {seed}: loss {b['loss']:,.0f} -> {m['loss']:,.0f}, profit {b['profit']:,.0f} -> {m['profit']:,.0f}; "
              + ", ".join(f"{k} {v}" for k, v in sorted(plans.items())))
    if tot["bd"] and tot["bg"]:
        print(f"pooled: overnight loss {tot['md'] / tot['bd'] - 1:+.0%}, profit kept {tot['mg'] / tot['bg']:.0%}, "
              f"net {tot['bn']:,.0f} -> {tot['mn']:,.0f}, worst night {worst[0]:,.0f} -> {worst[1]:,.0f}")


def _cmd_fall_study(args) -> None:
    """Step 7: what volatility and VIX do after falls, by band and regime, and whether it holds across periods."""
    from .fall_response import ALL, BAND_LABELS, NO_FALL, REGIMES, FallResponseTable, stability_report
    from .volatility import synthetic_daily_bars

    cfg = _settings(args)
    if args.db:
        with closing(TelemetryStore(args.db, cfg)) as store:
            bars = store.daily_bars()
        source = "stored daily bars"
    else:
        bars = synthetic_daily_bars(date(2019, 1, 1), args.days, seed=args.seed)
        source = "synthetic daily bars"
    if len(bars) < 250:
        print(f"{len(bars)} daily bars: need at least 250")
        return
    regimes = None
    if args.regimes == "model":
        from .regime import regimes_without_look_ahead

        regimes = regimes_without_look_ahead(bars, warmup=min(120, len(bars) // 3))
    table = FallResponseTable.from_bars(bars, regimes)
    print(f"{len(bars)} {source} ({bars[0]['day']} to {bars[-1]['day']}), {table.meta['falls']} falls of 0.5% or more; "
          f"regimes from the {'regime model' if regimes is not None else 'rules'} (regime at the previous close)")
    print("  regime     band       falls   VIX next session (median, q10 to q90)   volatility multiple, 1 / 5 sessions")
    for regime in (ALL,) + REGIMES:
        for label in BAND_LABELS + (NO_FALL,):
            cell = table.study[regime][label]
            vix = cell["vix_change"]
            if not vix.get("count"):
                continue
            v1, v5 = cell["vol_multiple_1"], cell["vol_multiple_5"]
            print(f"  {regime:<9} {label:<9} {vix['count']:>6}   {vix['q50']:+6.2f} ({vix['q10']:+.2f} to {vix['q90']:+.2f})"
                  f"{'':>18}x{v1.get('q50', math.nan):.2f} / x{v5.get('q50', math.nan):.2f}")
    slopes = table.slopes().get(ALL, {})
    if slopes:
        print("Per percent of fall (pooled regression): " + ", ".join(
            f"{k} {v['per_pct_fall']:+.3f} (se {v['se']:.3f})" for k, v in slopes.items()
            if k in ("vix_change", "vol_multiple_1", "vol_multiple_5")) + "  [multiples on the log scale]")
    rep = stability_report(bars, periods=args.periods, regimes=regimes)
    for p in rep["periods"]:
        eff = ", ".join(f"{k} {v['per_pct_fall']:+.3f}" for k, v in p["effects"].items() if v)
        print(f"  period {p['period']}: {p['first']} to {p['last']}, {p['falls']} falls; {eff}")
    print(f"Stable across {args.periods} periods: {'yes' if rep['stable'] else 'no'}"
          + ("" if rep["stable"] else " (" + "; ".join(rep["reasons"]) + ")"))
    if args.move is not None:
        print("Lookup: " + table.lookup(args.move, args.regime).text(args.sessions))
    if args.save:
        table.save(args.save)
        print(f"Table saved to {args.save}")


def _cmd_premium_model(args) -> None:
    """Step 9: IV change model against "no change" in walk-forward validation; optionally fitted on all rows and saved."""
    from .harness import price_history
    from .premium_model import PremiumModel, StagedTrees, iv_change_rows, synthetic_iv_history, walk_forward_validation

    cfg = _settings(args)
    if args.db:
        args.days, args.gap_bias = 0, 0.0
        raw, source = _history_for(args, cfg)
    else:
        raw = synthetic_iv_history(date(2024, 1, 1), args.days, seed=args.seed, cfg=cfg, learnable=not args.control)
        source = "synthetic market" + (" with nothing to learn (control)" if args.control else "")
    hist = price_history(raw, cfg)
    try:
        data = iv_change_rows(hist, ahead=args.ahead, cfg=cfg)
    except ValueError as err:
        print(f"{source}: {err}")
        return
    make = lambda: PremiumModel(args.ahead, StagedTrees(n_trees=args.trees, seed=args.seed))  # noqa: E731
    print(f"{source}: {len(data)} rows over {len(set(data.day_index.tolist()))} sessions, aim = IV change over "
          f"{args.ahead} session{'s' if args.ahead > 1 else ''} (sd {data.y.std() * 100:.2f} pts)")
    try:
        rep = walk_forward_validation(data, make, min_train_sessions=args.min_train)
    except ValueError as err:
        print(f"Walk-forward validation: {err}")
        return
    o = rep["overall"]
    print(f"Walk-forward validation: {rep['rows']} rows in {rep['blocks']} blocks, {rep['fits']} refits")
    print(f"  squared error {o['mse_model'] * 1e4:.3f} vs no change {o['mse_baseline'] * 1e4:.3f} pts^2 "
          f"({o['improvement_pct']:+.1f}%), mean abs {o['mae_model'] * 100:.3f} vs {o['mae_baseline'] * 100:.3f} pts")
    print(f"  ahead in {rep['block_win_share']:.0%} of blocks, t over blocks {rep['t_stat']:.2f}, without the best "
          f"blocks {rep['without_best']['improvement_pct']:+.1f}%")
    print(f"  premium error once the spot move is known: {rep['premium']['mae_model']:.2f} vs "
          f"{rep['premium']['mae_baseline']:.2f} with IV unchanged ({rep['premium']['improvement_pct']:+.1f}%)")
    for title, part in (("by regime", rep["by_regime"]), ("by days to expiry", rep["by_days_to_expiry"])):
        print(f"  {title}: " + ", ".join(f"{k} {v['improvement_pct']:+.1f}% ({v['rows']})" for k, v in part.items()))
    print(f"Beats the baseline consistently: {'yes' if rep['beats_baseline'] else 'no'}"
          + ("" if rep["beats_baseline"] else " (" + "; ".join(rep["reasons"]) + ")"))
    if args.save:
        model = make().fit(data)
        model.save(args.save)
        print(f"Model fitted on all {len(data)} rows ({len(model.trees.trees)} trees) saved to {args.save}; top features: "
              + ", ".join(f"{k} {v:.0%}" for k, v in model.importance(5)))


def _cmd_train(args) -> None:
    """Train one model (or all) on the real daily history and save it in optionselling/trained/."""
    from .trained import history_bars
    from .training import CHAIN_CHECKED, CHAIN_MODELS, TRAINERS, train

    cfg = _settings(args)
    if args.db:
        with closing(TelemetryStore(args.db, cfg)) as store:
            bars = store.daily_bars()
    else:
        bars = history_bars()
    names = [n for n in TRAINERS if args.chain_csv or n not in CHAIN_MODELS] if args.model == "all" else [args.model]
    unknown = [n for n in names if n not in TRAINERS]
    if unknown:
        raise SystemExit(f"unknown model {unknown[0]!r}: choose from {', '.join(TRAINERS)} or all")
    for name in names:
        print(f"== {name}")
        train(name, bars, **({"chain_csv": args.chain_csv} if name in CHAIN_MODELS + CHAIN_CHECKED else {}))


def _cmd_training_data(args) -> None:
    """Each model's training dataset, a copy of the raw history and the trained model file, one folder per model."""
    from .trained import history_bars
    from .training import export_datasets

    cfg = _settings(args)
    if args.db:
        with closing(TelemetryStore(args.db, cfg)) as store:
            bars = store.daily_bars()
    else:
        bars = history_bars()
    print(f"Writing training datasets to {args.out}")
    export_datasets(bars, args.out, chain_csv=args.chain_csv)


def _cmd_add_news(args) -> None:
    """Step 15: score a headline and keep it in the SQLite."""
    from .news import make_item, save_news

    cfg = _settings(args)
    when = localize(datetime.fromisoformat(args.at), cfg) if args.at else now_local(cfg)
    item = make_item(when, args.headline, args.source, args.importance, args.topic, cfg=cfg)
    with closing(TelemetryStore(args.db or cfg.sqlite_path, cfg)) as store:
        new = save_news(store, item)
    print(f"{'stored' if new else 'already stored'}: topic {item.topic}, importance {item.importance}, "
          f"sentiment {item.sentiment:+.2f}" + (f" ({', '.join(item.tags)})" if item.tags else ""))


def _cmd_import_news(args) -> None:
    """Step 15: headlines from CSV (ts, headline[, source, importance, topic]) or JSON lines."""
    from .news import load_lexicon, load_news, save_news

    cfg = _settings(args)
    items = load_news(args.file, load_lexicon(args.lexicon), cfg)
    with closing(TelemetryStore(args.db or cfg.sqlite_path, cfg)) as store:
        new = sum(save_news(store, i) for i in items)
    print(f"read {len(items)} headlines, {new} new")


def _cmd_news(args) -> None:
    """Step 15: stored headlines with their scores, the news features and the calendar features."""
    from .news import NewsRules, calendar_features, is_major, news_between, news_features

    cfg = _settings(args)
    when = localize(datetime.fromisoformat(args.at), cfg) if args.at else now_local(cfg)
    rules = NewsRules(window_hours=args.hours)
    with closing(TelemetryStore(args.db or cfg.sqlite_path, cfg)) as store:
        items = news_between(store, when - timedelta(hours=args.hours), when)
        events = store.events_between(when.date(), when.date() + timedelta(days=10))
    for i in items:
        print(f"{i.ts:%Y-%m-%d %H:%M} {'MAJOR ' if is_major(i, rules) else '      '}{i.topic:<12} "
              f"{i.importance} {i.sentiment:+.2f}  {i.headline}")
    f = news_features(items, when, rules)
    print(f"last {args.hours:g} h: {f['count']} headlines, {f['major_count']} major, weighted sentiment {f['sentiment']:+.2f}")
    cal = calendar_features(events, when, cfg)
    nm = cal["next_major"]
    print("calendar: " + (f"next major event {nm['title']} ({nm['category']}) in {nm['hours']:.1f} h" if nm
                          else "no major event ahead") + f"; major next session: {cal['major_next_session']}")


def _cmd_news_test(args) -> None:
    """Step 15 done-when: losses on event days with and without the news rules (surprise shocks,
    late and noisy headlines)."""
    from datetime import time as clock_time

    from .harness import Plan, backtest
    from .news import NewsSL, NewsRules, event_day_loss, shock_times, synthetic_news
    from .strategies import FULL_LIBRARY

    cfg = _settings(args)
    base_total = news_total = 0.0
    for seed, raw, world, shocks in _event_worlds(args, cfg, 0.4, 0.0, 30):
        items, hit = synthetic_news(raw, shocks, cfg, seed=seed), shock_times(raw, shocks, cfg)
        plan = Plan(args.strategy, FULL_LIBRARY[args.strategy], entry_times=(clock_time(10, 0), clock_time(13, 30)))
        base = backtest(plan, world, cfg)
        guarded = backtest(plan, world, cfg, news=NewsSL(items, NewsRules(), cfg))
        b, n = event_day_loss(base.trades, hit), event_day_loss(guarded.trades, hit)
        base_total += b["loss"]
        news_total += n["loss"]
        paused = sum("news pause" in s["reason"] for s in guarded.skipped)
        print(f"world {seed}: event-day loss {b['loss']:,.0f} -> {n['loss']:,.0f}, {len(guarded.news_alerts)} alerts, "
              f"{paused} entries paused, all trades {base.metrics()['gd_total']:,.0f} -> {guarded.metrics()['gd_total']:,.0f}")
    if base_total:
        print(f"pooled: event-day loss {base_total:,.0f} -> {news_total:,.0f} ({news_total / base_total - 1:+.0%})")


def _generator_rules(args):
    from .generator import GeneratorRules

    return GeneratorRules(sides=tuple(args.sides), sizing=args.sizing, paths=args.paths)


def _print_proposal(p, rank: str) -> None:
    n = p.numbers
    ev = n.get("expected_value")
    print(f"  {rank:>3} {p.score:+.2f}  {p.label:<52} EV {ev:>9,.0f}  tail {n.get('tail_loss', 0):>9,.0f}  "
          f"size {p.sizing.get('method', '-')}: {p.sizing.get('per_unit', 0):,.0f} a unit of {p.sizing.get('cap', 0):,.0f}"
          if ev is not None else f"  {rank:>3}  {p.label:<52}")
    print(f"        {p.reasons[0] if p.reasons else ''}")


def _cmd_generate(args) -> None:
    """Step 16, stage A: generated candidates on a synthetic market, ranked, with the proposal and its reasons."""
    from .generator import TradeGenerator

    cfg = _settings(args)
    now, priced, bars = _synthetic_market(args, cfg)
    gen = TradeGenerator(_generator_rules(args), cfg).generate(priced, bars, now)
    s = gen.situation
    if s:
        print(f"{now:%Y-%m-%d %H:%M}: regime {s['regime']} ({s['regime_source']}), spot {s['spot']:,.0f}, VIX {s['vix']:.1f}")
        for side, top in s["picker"].items():
            print(f"  picker for {side}: {top['top']} ({top['reason']})")
    best = gen.best()
    print("Proposal: " + (best.label if best is not None else "no trade: " + "; ".join(gen.no_trade_reasons()[:2])))
    print(f"Passed ({len(gen.proposals)}):")
    for i, p in enumerate(gen.proposals[:args.show], 1):
        _print_proposal(p, str(i))
    if args.rejected:
        print(f"Rejected ({len(gen.rejected)}):")
        for p in gen.rejected[:args.show]:
            _print_proposal(p, "x")


def _print_consistency(report: dict) -> None:
    def fmt(x, spec):
        return "-" if x is None else format(x, spec)

    for side in ("paper", "replay"):
        r = report[side]
        print(f"{side:<8} trades {r['trades']:>4}  P and L {fmt(r['gd_total'], ',.0f'):>11}  expectancy "
              f"{fmt(r['expectancy'], ',.0f'):>8}  win rate {fmt(r['win_rate'], '.0%'):>4}  "
              f"max drawdown {fmt(r['max_drawdown'], ',.0f'):>9}")
    if report.get("open_at_end"):
        o = report["open_at_end"]
        print(f"Still open at the end (left out): paper {o['paper']}, replay {o['replay']}")
    for c in report["checks"]:
        print(f"  {'pass' if c['status'] == 'pass' else 'FAIL'}  {c['name']}: {c['detail']}")
    print(f"Verdict over {report['sessions']} sessions: {report['verdict']}")


def _exit_rules(args):
    """The step 20 rule set with the command's overrides (--time-stop minutes, 0 turns it off)."""
    from dataclasses import replace as _replace

    from .buyer import BuyerExitRules

    rules = BuyerExitRules()
    if args.time_stop is not None:
        rules = _replace(rules, time_stop_minutes=args.time_stop if args.time_stop > 0 else 10 ** 6)
    return rules


def _cmd_buyer_test(args) -> None:
    """Step 20 done-when: the buyer exit rules against a fixed SL and target on history."""
    from .harness import EXIT_CASES, bar_history, compare_exit_rules, price_history, store_history
    from .volatility import synthetic_daily_bars

    cfg = _settings(args)
    worlds = []
    if args.db:
        with closing(TelemetryStore(args.db, cfg)) as store:
            start = date.fromisoformat(args.start) if args.start else None
            end = date.fromisoformat(args.end) if args.end else None
            if args.captures:
                if not (start and end):
                    print("--captures needs --start and --end")
                    return
                lo = localize(datetime.combine(start, datetime.min.time()), cfg)
                hi = localize(datetime.combine(end, datetime.min.time()), cfg) + timedelta(days=1)
                worlds.append(("stored snapshots", price_history(store_history(store, lo, hi), cfg)))
                source = f"stored snapshots {start} .. {end}"
            else:
                bars = store.daily_bars(start, end)
                source = f"{len(bars)} stored daily bars" + (f" ({bars[0]['day']} .. {bars[-1]['day']})" if bars else "")
    else:
        bars = synthetic_daily_bars(date.fromisoformat(args.start) if args.start else date(2026, 1, 5), args.days,
                                    seed=args.seed)
        source = f"{len(bars)} synthetic daily bars"
    if not worlds:
        if not bars:
            print("no daily bars; import them with import-bars --csv ... --vix-csv ...")
            return
        if not any(b.get("vix_close") is not None and math.isfinite(float(b["vix_close"])) for b in bars):
            print("note: no closing VIX on these bars, so the chain is priced at a flat VIX")
        for i in range(args.worlds):
            seed = args.seed + i
            worlds.append((f"path seed {seed}",
                           price_history(bar_history(bars, cfg, interval_minutes=args.interval, seed=seed,
                                                     noise=args.noise), cfg)))
    if not any(priced for _, priced in worlds):
        print("no history to replay")
        return
    cases = tuple(c for c in EXIT_CASES if c[0] in args.holding_types)
    rules = _exit_rules(args)
    report = compare_exit_rules(worlds, cfg, rules=rules, cases=cases, reveal_final=args.reveal_final)
    stop = "off" if rules.time_stop_minutes >= 10 ** 6 else f"{rules.time_stop_minutes} minutes"
    print(f"Step 20 rules (intraday time stop {stop}) against a fixed SL and target; {source}; "
          f"{len(worlds)} world(s)" + ("" if args.captures else f", drawn paths at noise {args.noise}"))
    for holding, h in report["holding_types"].items():
        print(f"\n{holding}: {h['wins']} of {h['scored']} cases won")
        for name, label in (("rules", "step 20"), ("baseline", "fixed")):
            m = h["summary"][name]
            top = ", ".join(f"{k} {v}" for k, v in sorted(m["reasons"].items(), key=lambda kv: -kv[1])[:4])
            print(f"  {label:<8} trades {m['trades']:>5}  mean expectancy {m['expectancy']:>8,.0f}  "
                  f"mean total {m['gd_total']:>10,.0f}  win {m['win_rate'] * 100:5.1f}%  "
                  f"mean max drawdown {m['max_drawdown']:>9,.0f}  [{top}]")
        if args.detail:
            for row in h["cases"]:
                print(f"    {row['world']:<22} {row['strategy']:<14} step 20 {row['rules']['expectancy']:>8,.0f}  "
                      f"fixed {row['baseline']['expectancy']:>8,.0f}")
                for fold, m in row["rules_folds"].items():
                    ref = row["baseline_folds"][fold]
                    if isinstance(m, dict):
                        print(f"      {fold:<6} step 20 {_fmt_metrics(m)}")
                        print(f"      {'':<6} fixed   {_fmt_metrics(ref)}")
                    else:
                        print(f"      {fold:<6} {m}")
        verdict = "beats the fixed SL and target" if h["beats"] else "does not beat: " + "; ".join(h["why_not"])
        print(f"  verdict: {verdict}")
    if not args.captures:
        print("\nDrawn paths test the rules on real moves and VIX levels, not on real intraday quotes; "
              "confirm with stored snapshots (--captures) once the collector has logged them.")


def _cmd_generator_test(args) -> None:
    """Step 16 done-when: paper trades against a backtest of the same rules on the same snapshots."""
    from .generator import TradeGenerator, PaperRules, desk_paper_study, paper_report
    from .harness import price_history, store_history

    cfg = _settings(args)
    rules = PaperRules(stage="paper", max_open=args.max_open, daily_loss_limit=args.loss_limit)
    if args.db:
        if not (args.start and args.end):
            print("--db needs --start and --end")
            return
        start, end = date.fromisoformat(args.start), date.fromisoformat(args.end)
        with closing(TelemetryStore(args.db, cfg)) as store:
            history = price_history(store_history(store, localize(datetime.combine(start, datetime.min.time()), cfg),
                                                  localize(datetime.combine(end + timedelta(days=1), datetime.min.time()), cfg)), cfg)
            prior = store.daily_bars(end=start - timedelta(days=1))
            report = paper_report(store, history, TradeGenerator(_generator_rules(args), cfg), rules, prior, start, end,
                                    cfg, min_sessions=args.min_sessions)
        print(f"Stored paper trades from {start} to {end}")
    else:
        report = desk_paper_study(args.days, args.seed, cfg, generator_rules=_generator_rules(args), rules=rules,
                                    min_sessions=args.min_sessions)
        print(f"Desk paper (stage B) over {args.days} synthetic sessions, seed {args.seed}, "
              "against the backtest of the same snapshots")
    _print_consistency(report)


def _cmd_paper(args) -> None:
    """Step 16, stage B unattended: collect snapshots and let the trade generator act on each one.
    Broker credentials come from the environment or the settings file, as for collect."""
    from .clock import market_zone
    from .generator import TradeGenerator, PaperCollector, PaperRules

    cfg = _settings(args)
    rules = PaperRules(stage="paper", max_open=args.max_open, daily_loss_limit=args.loss_limit)
    with closing(TelemetryStore(args.db or cfg.sqlite_path, cfg)) as store:
        if args.simulate_days:
            if args.feed != "synthetic":
                print("--simulate-days trades the synthetic feed on its own clock")
                return
            start = date.fromisoformat(args.start) if args.start else date(2026, 1, 5)
            feed = SyntheticFeed(seed=args.seed, move_spot=True, expiry_base=start, cfg=cfg)
            if not store.daily_bars(end=start - timedelta(days=1)):
                from .volatility import synthetic_daily_bars

                # Earlier sessions for the generator's warm-up, on the feed's level (marked as synthetic).
                raw = synthetic_daily_bars(start - timedelta(days=440), 300, seed=args.seed,
                                           spot=feed.spot, long_trade_vol=feed.vix / 100.0 / 1.1)
                scale = feed.spot / raw[-1]["close"]
                for b in raw:
                    if date.fromisoformat(b["day"]) < start:
                        store.save_daily_bar(date.fromisoformat(b["day"]), b["open"] * scale, b["high"] * scale,
                                             b["low"] * scale, b["close"] * scale, feed.vix, "synthetic")
        else:
            feed = _make_feed(args.feed, args.path, cfg)
        trader = PaperCollector(feed, store, cfg, TradeGenerator(_generator_rules(args), cfg), rules)
        notifier = None
        if not args.simulate_days:      # a simulated trade on its own clock sends nothing
            from .notify import journal_listener

            notifier, _ = _load_notifier(args, label="Option selling paper")
            if notifier is not None:
                trader.sim.listeners.append(journal_listener(notifier))
        try:
            if args.simulate_days:
                now = datetime.combine(start, datetime.min.time().replace(hour=9), market_zone(cfg))
                days: set = set()
                while len(days) < args.simulate_days or now.date() in days:
                    if trader.step(now) == "captured":
                        days.add(now.date())
                    now += timedelta(minutes=cfg.capture_interval_minutes)
                print(f"Simulated {args.simulate_days} sessions from {start}: {len(trader.trader.placed)} trades placed "
                      f"(stored in {args.db or cfg.sqlite_path}); compare with generator-test --db.")
            elif args.once:
                print(trader.step())
            else:
                trader.loop(poll_seconds=args.poll)
        finally:
            feed.close()
            if notifier is not None:
                notifier.close()


def _cmd_review_trades(args) -> None:
    """Step 11 done-when on stored trades: re-evaluate each exited simulator trade at its entry."""
    from .evaluator import review_simulator_trades

    cfg = _settings(args)
    with closing(TelemetryStore(args.db, cfg)) as store:
        bars = store.daily_bars()
        report = review_simulator_trades(store, bars, cfg)
    print(json.dumps({k: v for k, v in report.items() if k != "details"}, indent=2, default=str))


def _cmd_add_cue(args) -> None:
    cfg = _settings(args)
    with closing(TelemetryStore(args.db or cfg.sqlite_path, cfg)) as store:
        store.save_global_cue(date.fromisoformat(args.day), args.name, args.value)
        print("cue stored")


def _cmd_session_gap(args) -> None:
    cfg = _settings(args)
    with closing(TelemetryStore(args.db or cfg.sqlite_path, cfg)) as store:
        print(json.dumps(store.session_gap(date.fromisoformat(args.day)), indent=2, default=str))


def _cmd_exit_guard(args) -> None:
    from .exit_guard import main as guard_main

    raise SystemExit(guard_main(args.db, beat_seconds=args.every, once=args.once))


def _cmd_ui(args) -> None:
    from .desk_login import LockoutRules, LoginConfigError, LoginSL, load_login, login_file_path
    from .webui import serve

    cfg = _settings(args)
    sl = None
    if args.no_login:
        print("warning: the desk is open without a login (--no-login)")
    else:
        try:
            login = load_login(args.login_file)
        except LoginConfigError as err:
            print(f"login not usable: {err}")
            return
        if login is None:
            print(f"no login is set. Trade:  python -m optionselling.cli set-login --username NAME\n"
                  f"(it is kept in {login_file_path(args.login_file)}, outside the project), "
                  f"or start with --no-login.")
            return
        sl = LoginSL(login, LockoutRules(max_failures=args.max_tries, lockout_seconds=args.lockout_seconds,
                                               session_hours=args.session_hours))
        print(f"login on (from {login.source}): {args.max_tries} wrong tries lock it for "
              f"{args.lockout_seconds:g} s, doubling on each repeat")
        if args.host not in ("127.0.0.1", "localhost", "::1"):
            print("note: the desk is plain HTTP; on a shared network put it behind HTTPS")
    notifier, tg = _load_notifier(args)
    settings_file = tg.source if tg is not None and tg.source != "environment" else None
    import os

    port = int(os.environ.get("PORT", args.port))  # hosting platforms hand the port in via $PORT
    if args.allow_live_orders:
        print("WARNING: real orders are ON (--allow-live-orders). The desk can place, change and cancel "
              "orders on Groww; each one still needs your confirmation on the page.")
    else:
        print("real orders are off: nothing is sent to a broker's order endpoints "
              "(start with --allow-live-orders to allow them)")
    serve(cfg, args.host, port, args.db or cfg.sqlite_path, args.seed, args.fill_days, login_sl=sl,
          notifier=notifier, notify_settings_file=settings_file, live_orders=args.allow_live_orders)


def _opening_table(preds) -> None:
    print(f"{'contract':9} {'pred open':>9} {'P10-P90':>17} {'prev close':>10} {'delta-adj':>9} {'actual':>8} {'error':>7}")
    for r in preds:
        actual = f"{r.truth:8.1f}" if r.truth is not None else " " * 8
        err = f"{r.point - r.truth:+7.1f}" if r.truth is not None else ""
        print(f"{r.contract:9} {r.point:9.1f} {r.p10:8.1f}-{r.p90:<8.1f} {r.prev_close:10.1f} {r.base_delta:9.1f} {actual} {err}")


def _opening_summary(preds) -> None:
    from .opening import summarize

    s = summarize(preds)
    if not s["scored"]:
        return
    m = s["mae"]
    print(f"\nscored {s['scored']}: mean absolute error  model {m['model']:.1f} | previous close {m['prev_close']:.1f}"
          f" | delta-adjusted {m['delta_adjusted']:.1f} | calendar-time model {m['calendar']:.1f}")
    print(f"inside P10-P90: {s['in_band']} of {s['scored']}; previous close was closer on {s['prev_close_closer']}")


def _cmd_opening(args) -> None:
    """Opening-price model: predict, log and score the 9:15 first prints."""
    import json as _json

    from .opening import (MIN_EVENTS_TO_FIT, OpeningParams, OpeningSpec, calibrate, first_prints_from_store,
                          load_run, log_run, model_version, muhurat_case, predict_open, runs, score_run,
                          spec_from_store)

    cfg = _settings(args)
    params = OpeningParams()
    if args.action == "case":
        print("built-in case: Diwali Muhurat open, 8 Nov 2026 (in-sample: the model was written after this day)")
        preds = predict_open(muhurat_case(), params)
        _opening_table(preds)
        _opening_summary(preds)
        return

    with closing(TelemetryStore(args.db or cfg.sqlite_path, cfg)) as store:
        conn = store.conn
        if args.action == "predict":
            if args.spec:
                spec = OpeningSpec.from_dict(_json.loads(Path(args.spec).read_text(encoding="utf-8")))
            else:
                if not (args.open_date and args.fut_preopen is not None):
                    raise SystemExit("give --spec FILE, or --open-date and --fut-preopen (prices come from the store)")
                spec = spec_from_store(store, date.fromisoformat(args.open_date), args.fut_preopen,
                                       vix_now=args.vix_now, fut_close=args.fut_close,
                                       expiry=date.fromisoformat(args.expiry) if args.expiry else None,
                                       strikes_each_side=args.strikes, cfg=cfg)
            if args.save_spec:
                Path(args.save_spec).write_text(_json.dumps(spec.to_dict(), indent=2), encoding="utf-8")
                print(f"inputs written to {args.save_spec}")
            made_at = now_local(cfg)
            print(f"model version {model_version()} | open {spec.open_time:%Y-%m-%d %H:%M} | expiry "
                  f"{spec.expiry or spec.segments[-1]['end'][:10]} | futures close {spec.fut_close:.1f} -> "
                  f"pre-open {spec.fut_preopen:.1f} | parity forward {spec.parity_forward() or float('nan'):.1f} | "
                  f"VIX {spec.vix_ref or '-'} -> {spec.vix_now or '-'} | daily closes {len(spec.closes)}")
            preds = predict_open(spec, params)
            _opening_table(preds)
            if made_at.replace(tzinfo=None) >= spec.open_time:
                print("\nnote: made after the open, so this run is not a real out-of-sample prediction")
            if not args.no_log:
                run_id = log_run(conn, spec, preds, params, made_at)
                print(f"\nlogged as run {run_id} at {made_at:%H:%M:%S}; after the open: "
                      f"optionselling opening score --run {run_id}")
        elif args.action == "score":
            all_runs = runs(conn)
            if not all_runs:
                raise SystemExit("no logged runs; make one with: optionselling opening predict ...")
            run_id = args.run or all_runs[-1]["run_id"]
            spec, _, meta = load_run(conn, run_id)
            if args.truth:
                prints, source = _json.loads(Path(args.truth).read_text(encoding="utf-8")), f"file {args.truth}"
            else:
                prints, source = first_prints_from_store(store, spec.open_time.date(), args.within, cfg, spec.expiry)
                if not prints:
                    raise SystemExit(f"no snapshot within {args.within:g} min of {spec.open_time:%Y-%m-%d %H:%M}; "
                                     "give the first prints with --truth FILE ({\"25000CE\": 159.0, ...})")
                print(f"first prints taken from the logger's {source} (last traded prices, close to the first print)")
            preds = score_run(conn, run_id, prints, source)
            print(f"run {run_id}, made {meta['made_at']} by model {meta['model_version']}")
            _opening_table(preds)
            _opening_summary(preds)
        elif args.action == "runs":
            for r in runs(conn):
                print(f"run {r['run_id']:4}  made {r['made_at']}  for {r['open_time']}  {r['spec_id']}  model {r['model_version']}")
        elif args.action == "errors":
            from .opening import daily_scores, write_errors_csv

            since = date.fromisoformat(args.since) if args.since else None
            if args.csv:
                n = write_errors_csv(conn, args.csv, since)
                print(f"{n} scored contracts written to {args.csv}")
            scores = daily_scores(conn)
            if not scores:
                print("no scored opens yet: the desk saves the errors after each 9:15 score")
            for r in scores:
                print(f"{r['open_date']}  expiry {r['expiry'] or '-':10}  {r['contracts']:4} contracts  "
                      f"model {r['mae_model']:7.2f}  prev close {r['mae_prev_close']:7.2f}  "
                      f"bias {r['bias_model']:+7.2f}  in band {r['in_band']}/{r['contracts']}")
        elif args.action == "calibrate":
            specs = [load_run(conn, r["run_id"])[0] for r in runs(conn)]
            specs = [s for s in specs if s.truth]
            if not specs:
                raise SystemExit("no scored runs to calibrate on")
            best, best_loss = calibrate(specs, params)
            print(f"{len(specs)} scored opens; best loss {best_loss:.5f}")
            print(_json.dumps(best.__dict__, indent=2))
            if len(specs) < MIN_EVENTS_TO_FIT:
                print(f"WARNING: fewer than {MIN_EVENTS_TO_FIT} opens, so this fit is noise. Keep the priors.")
            print("Nothing was changed: the model keeps its priors until you decide otherwise.")


def _cmd_watchdog(args) -> None:
    from .watchdog import Watchdog, WatchdogRules

    cfg = _settings(args)
    db = args.db or cfg.sqlite_path
    rules = WatchdogRules(max_silence_minutes=args.max_silence, grace_after_open_minutes=args.grace,
                          repeat_minutes=args.repeat)
    notifier, _ = _load_notifier(args, label="Data logger watchdog")
    if notifier is None:
        print("Telegram is not set up: problems are only printed here")
    dog = Watchdog(db, cfg, rules, notifier)
    try:
        if args.once:
            health = dog.tick()
            print(("OK: " if health.ok else "PROBLEM: ") + health.reason)
            if not health.ok:
                raise SystemExit(1)
            return
        print(f"watching {db}: alert after {args.max_silence:g} min without a snapshot in market hours "
              f"(checks every {args.every:g} s, Ctrl-C to stop)", flush=True)
        try:
            dog.run(args.every)
        except KeyboardInterrupt:
            pass
    finally:
        if notifier is not None:
            notifier.close(timeout=10.0)


def _load_notifier(args, label: str = "Option selling desk"):
    """(Notifier, TelegramConfig) when Telegram is set up and not switched off, else (None, None)."""
    from .notify import Notifier, TelegramConfigError, load_telegram

    if getattr(args, "no_telegram", False):
        return None, None
    try:
        tg = load_telegram(getattr(args, "telegram_file", None))
    except TelegramConfigError as err:
        print(f"Telegram not used: {err}")
        return None, None
    if tg is None:
        return None, None
    notifier = Notifier.from_config(tg, prefix=label, base_url=getattr(args, "bot_url", None) or _telegram_base())
    print(f"Telegram notifications on (chat {tg.masked_chat()}): {', '.join(sorted(tg.categories))}")
    return notifier, tg


def _telegram_base() -> str:
    from .notify import TELEGRAM_BASE

    return TELEGRAM_BASE


def _cmd_telegram_setup(args) -> None:
    """Bot token (asked hidden), your chat, and the categories, kept outside the project."""
    import getpass
    import sys

    from .notify import TelegramClient, TelegramError, find_chat, save_telegram

    token = sys.stdin.readline().strip() if args.token_stdin else getpass.getpass("Bot token from @BotFather: ").strip()
    if not token:
        print("no token given; nothing saved")
        return
    client = TelegramClient(token, args.bot_url or _telegram_base())
    try:
        me = client.get_me()
    except TelegramError as err:
        print(f"the token did not work: {err}")
        return
    chat_id = args.chat_id
    if not chat_id:
        print(f"Open Telegram, find @{me.get('username')} and send it any message "
              f"(waiting up to {args.wait:g} s)...", flush=True)
        try:
            found = find_chat(client, args.wait)
        except TelegramError as err:
            print(f"could not read the bot's messages: {err}")
            return
        if not found:
            print("no message reached the bot in time; nothing saved. Trade this again, or give --chat-id.")
            return
        chat_id = found["id"]
        print(f"found the chat with {found['name']}")
    path = save_telegram(token, chat_id, args.telegram_file, categories=args.categories)
    try:
        client.send_message(chat_id, "Option selling desk · notifications are on. You will get trades, alerts, news "
                                     "alerts and trade generator events here.")
    except TelegramError as err:
        print(f"saved in {path}, but the confirmation message failed: {err}")
        return
    print(f"saved in {path} (readable by you only, outside the project); a confirmation message was sent. "
          f"Restart the desk to use it.")


def _cmd_telegram_test(args) -> None:
    from .notify import Notifier, TelegramConfigError, TelegramError, load_telegram

    try:
        tg = load_telegram(args.telegram_file)
    except TelegramConfigError as err:
        print(f"Telegram not usable: {err}")
        return
    if tg is None:
        print("Telegram is not set up; trade: python -m optionselling.cli telegram-setup")
        return
    notifier = Notifier.from_config(tg, sync=True, base_url=args.bot_url or _telegram_base())
    try:
        notifier.send_now(args.text or "test message from the command line.")
    except TelegramError as err:
        print(f"not sent: {err}")
        return
    print(f"sent to chat {tg.masked_chat()}")


def _cmd_set_login(args) -> None:
    """Username and a salted hash of the password, in a login file outside the project."""
    import getpass
    import sys

    from .desk_login import MIN_PASSWORD_LENGTH, save_login

    if args.password_stdin:
        password = sys.stdin.readline().rstrip("\r\n")
    else:
        password = getpass.getpass("New desk password: ")
        if getpass.getpass("Again: ") != password:
            print("the two passwords differ; nothing saved")
            return
    if len(password) < MIN_PASSWORD_LENGTH:
        print(f"the password needs at least {MIN_PASSWORD_LENGTH} characters; nothing saved")
        return
    path = save_login(args.username, password, args.login_file)
    print(f"login saved for {args.username.strip()} in {path} (password stored as a salted hash only); "
          f"restart the desk to use it")


def telegram_args(parser) -> None:
    parser.add_argument("--telegram-file", help="Telegram settings (default ~/.config/optionselling/telegram.json)")
    parser.add_argument("--no-telegram", action="store_true", help="send no Telegram messages")
    parser.add_argument("--bot-url", help=argparse.SUPPRESS)


def parser() -> argparse.ArgumentParser:
    p = argparse.ArgumentParser(prog="optionselling", description="Option selling system, first sprint tools")
    p.add_argument("--config", help="JSON settings file")
    sub = p.add_subparsers(dest="command", required=True)

    d = sub.add_parser("demo", help="synthetic chain through pricing, strategies and the analyzer")
    d.add_argument("--at", help="local time, e.g. 2026-12-01T10:30")
    d.add_argument("--spot", type=float, default=24000.0)
    d.add_argument("--seed", type=int, default=7)
    d.set_defaults(fn=_cmd_demo)

    c = sub.add_parser("collect", help="data logger")
    c.add_argument("--feed", choices=("synthetic", "file", "indstocks", "kite", "groww", "alpha", "beta"), default="synthetic")
    c.add_argument("--path", help="payload JSON for the file feed")
    c.add_argument("--token", help="broker access token (or set INDSTOCKS_TOKEN)")
    c.add_argument("--db")
    c.add_argument("--once", action="store_true", help="one snapshot now")
    c.add_argument("--kind", choices=("intraday", "eod"), default="intraday")
    c.add_argument("--poll", type=float, default=15.0)
    c.set_defaults(fn=_cmd_collect)

    r = sub.add_parser("replay", help="rebuild the chain at a past minute")
    r.add_argument("--at", required=True)
    r.add_argument("--db")
    r.add_argument("--max-staleness", type=float, default=None, help="minutes")
    r.set_defaults(fn=_cmd_replay)

    g = sub.add_parser("gaps", help="snapshot coverage per operating day")
    g.add_argument("--start", required=True)
    g.add_argument("--end", required=True)
    g.add_argument("--streak", type=int, default=10)
    g.add_argument("--db")
    g.set_defaults(fn=_cmd_gaps)

    e = sub.add_parser("add-event", help="add an event to the calendar")
    e.add_argument("--day", required=True)
    e.add_argument("--category", required=True, choices=EVENT_CATEGORIES)
    e.add_argument("--title", required=True)
    e.add_argument("--importance", type=int, default=1, choices=(1, 2, 3))
    e.add_argument("--time", default=None, help="HH:MM local")
    e.add_argument("--db")
    e.set_defaults(fn=_cmd_add_event)

    b = sub.add_parser("import-bars", help="NSE daily bars from CSV")
    b.add_argument("--csv", help="daily open/high/low/close")
    b.add_argument("--columns", help="JSON map of our names to CSV headers")
    b.add_argument("--vix-csv", help="closing VIX per day, merged into the stored bars")
    b.add_argument("--vix-columns", help='JSON map for the VIX file (default {"day": "day", "vix_close": "close"})')
    b.add_argument("--db")
    b.set_defaults(fn=_cmd_import_bars)

    m = sub.add_parser("import-chain", help="NSE end-of-day chain rows from CSV")
    m.add_argument("--csv", required=True)
    m.add_argument("--columns", help="JSON map of our names to CSV headers")
    m.add_argument("--kinds", help='JSON map of the file\'s kind codes to "U" / "L"')
    m.add_argument("--db")
    m.set_defaults(fn=_cmd_import_chain)

    s = sub.add_parser("study", help="first wall-distance test against a baseline band")
    s.add_argument("--start", required=True)
    s.add_argument("--end", required=True)
    s.add_argument("--lookahead", type=float, default=60.0, help="minutes")
    s.add_argument("--db")
    s.set_defaults(fn=_cmd_study)

    sd = sub.add_parser("sim-demo", help="place, track and exit selling and buying trades on a synthetic market")
    sd.add_argument("--at", help="local start time")
    sd.add_argument("--spot", type=float, default=24000.0)
    sd.add_argument("--seed", type=int, default=7)
    sd.set_defaults(fn=_cmd_sim_demo)

    oi = sub.add_parser("add-cue", help="store a global cue (GIFT Nifty or US market close)")
    oi.add_argument("--day", required=True)
    oi.add_argument("--name", required=True, choices=("gift_nifty", "us_close"))
    oi.add_argument("--value", required=True, type=float)
    oi.add_argument("--db")
    oi.set_defaults(fn=_cmd_add_cue)

    sg = sub.add_parser("session-gap", help="gap between the previous close and this open, with the cues")
    sg.add_argument("--day", required=True)
    sg.add_argument("--db")
    sg.set_defaults(fn=_cmd_session_gap)

    rt = sub.add_parser("backtest", help="step 10: backtest plans over history, costs included")
    rt.add_argument("--days", type=int, default=40)
    rt.add_argument("--interval", type=int, default=15, help="minutes between synthetic snapshots")
    rt.add_argument("--ratio", type=float, default=0.75, help="synthetic realized volatility as a share of VIX")
    rt.add_argument("--seed", type=int, default=3)
    rt.add_argument("--start", help="first day (synthetic) or start of stored history (with --db)")
    rt.add_argument("--end", help="end of stored history (with --db)")
    rt.add_argument("--db", help="replay stored snapshots instead of synthetic history")
    rt.add_argument("--reveal-final", action="store_true", help="show the final untouched period")
    rt.set_defaults(fn=_cmd_backtest)

    va = sub.add_parser("volatility", help="step 6: volatility forecast and IV vs forecast gap")
    va.add_argument("--db", help="use stored daily bars")
    va.add_argument("--days", type=int, default=900, help="synthetic bars when no --db")
    va.add_argument("--seed", type=int, default=11)
    va.add_argument("--iv", type=float, default=None, help="IV to compare, e.g. 0.14")
    va.add_argument("--expiry-days", type=float, default=7.0)
    va.set_defaults(fn=_cmd_volatility)

    ed = sub.add_parser("edge", help="step 22: buyer edge check on a synthetic market")
    ed.add_argument("--window", type=float, default=1.0, help="holding window in days")
    ed.add_argument("--sigma", type=float, default=0.10, help="forecast volatility (annual)")
    ed.add_argument("--spot", type=float, default=24000.0)
    ed.add_argument("--seed", type=int, default=7)
    ed.add_argument("--at")
    ed.set_defaults(fn=_cmd_edge)

    for name, fn, helptext, days in (("move-signals", _cmd_move_signals, "step 21: move model against the baseline", 420),
                                     ("carry-test", _cmd_carry_test, "step 23: carry rule against buying at every close", 150)):
        cp = sub.add_parser(name, help=helptext)
        cp.add_argument("--days", type=int, default=days)
        cp.add_argument("--seed", type=int, default=6)
        cp.add_argument("--gap-bias", type=float, default=0.0, help="synthetic close-to-gap bias (0 = random walk)")
        cp.add_argument("--sessions", type=int, default=1)
        cp.add_argument("--start")
        cp.add_argument("--end")
        cp.add_argument("--db", help="use stored snapshots")
        if name == "move-signals":
            cp.add_argument("--to-open", action="store_true", default=True, help="window ends at the next open")
        cp.set_defaults(fn=fn)

    sc = sub.add_parser("regime", help="step 8: regime model against the rules and a per-regime replay")
    sc.add_argument("--days", type=int, default=300)
    sc.add_argument("--seed", type=int, default=2)
    sc.add_argument("--db", help="use stored daily bars")
    sc.set_defaults(fn=_cmd_regime)

    ev = sub.add_parser("evaluate", help="step 11: should I take this order?")
    ev.add_argument("--strategy", default="short_strangle")
    ev.add_argument("--holding", default="intraday", choices=("intraday", "btst", "swing"))
    ev.add_argument("--spot", type=float, default=24000.0)
    ev.add_argument("--seed", type=int, default=7)
    ev.add_argument("--at")
    ev.add_argument("--fall-table", help="step 7 table (JSON from fall-study --save)")
    ev.add_argument("--premium-model", help="step 9 model (JSON from premium-model --save)")
    ev.add_argument("--move", type=float, default=None, help="put the spot this many percent from the last close")
    ev.set_defaults(fn=_cmd_evaluate)

    fs = sub.add_parser("fall-study", help="step 7: volatility and VIX after falls, by band and regime")
    fs.add_argument("--db", help="use stored daily bars")
    fs.add_argument("--days", type=int, default=1500, help="synthetic bars when no --db")
    fs.add_argument("--seed", type=int, default=11)
    fs.add_argument("--regimes", default="rules", choices=("rules", "model"))
    fs.add_argument("--periods", type=int, default=3)
    fs.add_argument("--move", type=float, default=None, help="look up a move in percent, e.g. -2.0")
    fs.add_argument("--regime", default=None, choices=("calm", "trending", "stressed"))
    fs.add_argument("--sessions", type=int, default=1)
    fs.add_argument("--save", help="write the table as JSON")
    fs.set_defaults(fn=_cmd_fall_study)

    pm = sub.add_parser("premium-model", help="step 9: IV change model against no change, walk-forward validation")
    pm.add_argument("--db", help="use stored snapshots (with --start and --end)")
    pm.add_argument("--start")
    pm.add_argument("--end")
    pm.add_argument("--days", type=int, default=500, help="synthetic sessions when no --db")
    pm.add_argument("--seed", type=int, default=5)
    pm.add_argument("--control", action="store_true", help="synthetic market with nothing to learn")
    pm.add_argument("--ahead", type=int, default=1, help="sessions ahead")
    pm.add_argument("--trees", type=int, default=300)
    pm.add_argument("--min-train", type=int, default=120, help="sessions before the first test block")
    pm.add_argument("--save", help="fit on all rows and write the model as JSON")
    pm.set_defaults(fn=_cmd_premium_model)

    pk = sub.add_parser("pick", help="step 12: strategy candidates for the current situation")
    pk.add_argument("--side", default="both", choices=("selling", "buying", "both"))
    pk.add_argument("--rank", action="store_true", help="re-rank the candidates with the evaluator")
    pk.add_argument("--spot", type=float, default=24000.0)
    pk.add_argument("--seed", type=int, default=7)
    pk.add_argument("--at")
    pk.set_defaults(fn=_cmd_pick)

    pt = sub.add_parser("pick-test", help="step 12: regime-based choice against a fixed strategy")
    pt.add_argument("--side", default="selling", choices=("selling", "buying"))
    pt.add_argument("--fixed", help="fixed strategy key (default: the strangle of that side)")
    pt.add_argument("--days", type=int, default=160)
    pt.add_argument("--worlds", type=int, default=4)
    pt.add_argument("--seed", type=int, default=1)
    pt.set_defaults(fn=_cmd_pick_test)

    rl = sub.add_parser("exit-test", help="step 13: exit manager against fixed SL and target")
    rl.add_argument("--strategy", default="short_strangle")
    rl.add_argument("--wall-break", default="exit", choices=("exit", "tighten", "off"))
    rl.add_argument("--event-action", default="tighten", choices=("tighten", "exit", "hedge"))
    rl.add_argument("--days", type=int, default=120)
    rl.add_argument("--worlds", type=int, default=4)
    rl.add_argument("--seed", type=int, default=5)
    rl.add_argument("--fall-table", help="step 7 table: adds the fall rule")
    rl.set_defaults(fn=_cmd_exit_test)

    on = sub.add_parser("overnight", help="step 14: overnight plan for trades on a synthetic market")
    on.add_argument("--strategies", nargs="+", default=["short_strangle", "iron_condor", "long_call"])
    on.add_argument("--holding", default="btst", choices=("btst", "swing"))
    on.add_argument("--event", help="title of a major event in the next session")
    on.add_argument("--event-day")
    on.add_argument("--spot", type=float, default=24000.0)
    on.add_argument("--seed", type=int, default=7)
    on.add_argument("--at", default="2026-11-30T15:10")
    on.set_defaults(fn=_cmd_overnight)

    ot = sub.add_parser("overnight-test", help="step 14: overnight losses with and without the plan")
    ot.add_argument("--strategy", default="short_strangle")
    ot.add_argument("--days", type=int, default=120)
    ot.add_argument("--worlds", type=int, default=4)
    ot.add_argument("--seed", type=int, default=5)
    ot.set_defaults(fn=_cmd_overnight_test)

    an = sub.add_parser("add-news", help="step 15: score a headline and keep it")
    an.add_argument("--headline", required=True)
    an.add_argument("--at")
    an.add_argument("--importance", type=int, choices=(1, 2, 3))
    an.add_argument("--topic", choices=EVENT_CATEGORIES)
    an.add_argument("--source", default="manual")
    an.add_argument("--db")
    an.set_defaults(fn=_cmd_add_news)

    inn = sub.add_parser("import-news", help="step 15: headlines from CSV or JSON lines")
    inn.add_argument("--file", required=True)
    inn.add_argument("--lexicon", help="JSON file that extends the topic and sentiment word lists")
    inn.add_argument("--db")
    inn.set_defaults(fn=_cmd_import_news)

    nw = sub.add_parser("news", help="step 15: stored headlines, news features and calendar features")
    nw.add_argument("--at")
    nw.add_argument("--hours", type=float, default=24.0)
    nw.add_argument("--db")
    nw.set_defaults(fn=_cmd_news)

    nt = sub.add_parser("news-test", help="step 15: event-day losses with and without the news rules")
    nt.add_argument("--strategy", default="short_strangle")
    nt.add_argument("--days", type=int, default=120)
    nt.add_argument("--worlds", type=int, default=4)
    nt.add_argument("--seed", type=int, default=5)
    nt.set_defaults(fn=_cmd_news_test)

    def generator_args(parser) -> None:
        parser.add_argument("--sides", nargs="+", default=["selling", "buying"], choices=("selling", "buying"))
        parser.add_argument("--sizing", default="volatility", choices=("volatility", "fixed_fraction"))
        parser.add_argument("--paths", type=int, default=400)

    gn = sub.add_parser("generate", help="step 16: generated trades, ranked, with the proposal (stage A)")
    generator_args(gn)
    gn.add_argument("--spot", type=float, default=24000.0)
    gn.add_argument("--seed", type=int, default=7)
    gn.add_argument("--at")
    gn.add_argument("--show", type=int, default=8)
    gn.add_argument("--rejected", action="store_true", help="also list the rejected candidates and why")
    gn.set_defaults(fn=_cmd_generate)

    pt = sub.add_parser("buyer-test", help="step 20: buyer exit rules against a fixed SL and target")
    pt.add_argument("--db", help="SQLite with imported daily bars (or snapshots with --captures)")
    pt.add_argument("--start")
    pt.add_argument("--end")
    pt.add_argument("--captures", action="store_true", help="replay stored intraday snapshots, not drawn paths")
    pt.add_argument("--days", type=int, default=120, help="synthetic daily bars when no --db is given")
    pt.add_argument("--worlds", type=int, default=3, help="drawn intraday paths per daily bar history")
    pt.add_argument("--seed", type=int, default=7)
    pt.add_argument("--noise", type=float, default=1.0, help="path noise as a share of the day's range")
    pt.add_argument("--interval", type=int, default=15, help="minutes between drawn snapshots")
    pt.add_argument("--time-stop", type=int, help="intraday time stop in minutes for the step 20 set (0 = off)")
    pt.add_argument("--holding-types", nargs="+", default=["intraday", "btst"], choices=("intraday", "btst"))
    pt.add_argument("--detail", action="store_true", help="each world and strategy, with the walk-forward folds")
    pt.add_argument("--reveal-final", action="store_true")
    pt.set_defaults(fn=_cmd_buyer_test)

    gt = sub.add_parser("generator-test", help="step 16: paper trades against the backtest (done-when)")
    generator_args(gt)
    gt.add_argument("--days", type=int, default=63)
    gt.add_argument("--seed", type=int, default=7)
    gt.add_argument("--db", help="SQLite with the paper trades and snapshots")
    gt.add_argument("--start")
    gt.add_argument("--end")
    gt.add_argument("--max-open", type=int, default=2)
    gt.add_argument("--loss-limit", type=float, default=10_000.0)
    gt.add_argument("--min-sessions", type=int, default=60)
    gt.set_defaults(fn=_cmd_generator_test)

    sb = sub.add_parser("paper", help="step 16: unattended stage B on a feed, every snapshot kept")
    generator_args(sb)
    sb.add_argument("--feed", choices=("synthetic", "file", "indstocks", "kite", "groww", "alpha", "beta"),
                    default="synthetic")
    sb.add_argument("--path", help="payload JSON for the file feed")
    sb.add_argument("--db")
    sb.add_argument("--once", action="store_true", help="one collector step now")
    sb.add_argument("--poll", type=float, default=15.0)
    sb.add_argument("--simulate-days", type=int, default=0, help="synthetic feed on its own clock for this many sessions")
    sb.add_argument("--start")
    sb.add_argument("--seed", type=int, default=7)
    sb.add_argument("--max-open", type=int, default=2)
    sb.add_argument("--loss-limit", type=float, default=10_000.0)
    telegram_args(sb)
    sb.set_defaults(fn=_cmd_paper)

    rr = sub.add_parser("review-trades", help="step 11: re-evaluate stored simulator trades against how they ended")
    rr.add_argument("--db", required=True)
    rr.set_defaults(fn=_cmd_review_trades)

    u = sub.add_parser("ui", help="local desk UI in the browser")
    u.add_argument("--host", default="127.0.0.1")
    u.add_argument("--port", type=int, default=8765)
    u.add_argument("--db", help="SQLite for the stored-history view")
    u.add_argument("--seed", type=int, default=7)
    u.add_argument("--fill-days", type=int, default=0, help="write this many days of synthetic history if missing")
    u.add_argument("--login-file", help="login file (default ~/.config/optionselling/desk_login.json)")
    u.add_argument("--no-login", action="store_true", help="serve without a login (not recommended)")
    u.add_argument("--max-tries", type=int, default=5, help="wrong passwords in a row before a lockout")
    u.add_argument("--lockout-seconds", type=float, default=60.0, help="first lockout; doubles on each repeat")
    u.add_argument("--session-hours", type=float, default=12.0)
    u.add_argument("--allow-live-orders", action="store_true",
                   help="allow real Groww orders (off by default; each order still needs confirming on the page)")
    telegram_args(u)
    u.set_defaults(fn=_cmd_ui)

    from .notify import CATEGORIES

    op = sub.add_parser("opening", help="opening-price model: predict, log and score the 9:15 option first prints")
    op.add_argument("action", choices=("predict", "score", "runs", "case", "calibrate", "errors"),
                    help="predict before 9:15 | score after the open | list runs | built-in Muhurat case | "
                         "grid search over scored runs (reports only) | saved daily errors (--csv for every contract)")
    op.add_argument("--db", help="SQLite with the snapshots (and the prediction log)")
    op.add_argument("--spec", help="predict from a spec JSON (the guide's format) instead of the store")
    op.add_argument("--open-date", help="the open to predict, e.g. 2026-12-10")
    op.add_argument("--fut-preopen", type=float, help="futures pre-open equilibrium price (from about 9:08)")
    op.add_argument("--fut-close", type=float, help="futures close, when the last snapshot has none")
    op.add_argument("--vix-now", type=float, help="live VIX, if known")
    op.add_argument("--expiry", help="expiry to use (default: nearest on or after the open)")
    op.add_argument("--strikes", type=int, default=6, help="strikes each side of the money")
    op.add_argument("--save-spec", help="also write the inputs to this JSON file")
    op.add_argument("--no-log", action="store_true", help="do not log the predictions")
    op.add_argument("--run", type=int, help="run to score (default: the latest)")
    op.add_argument("--truth", help='first prints as JSON, e.g. {"25000CE": 159.0}')
    op.add_argument("--csv", help="errors: write every scored contract with its features to this CSV file")
    op.add_argument("--since", help="errors: only opens from this date, e.g. 2026-12-01")
    op.add_argument("--within", type=float, default=3.0, help="minutes after 9:15 a snapshot may be to count as the first print")
    op.set_defaults(fn=_cmd_opening)

    tr = sub.add_parser("train", help="train models on the real Nifty history and save them in optionselling/trained/")
    tr.add_argument("model", help="a model name, or all")
    tr.add_argument("--db", help="use this store's daily bars instead of the shipped history")
    tr.add_argument("--chain-csv", help="premium and move: the Nifty F&O file from tools/fetch_nse_fo_bhavcopy.py "
                    "(ranker: checked on it too)")
    tr.set_defaults(fn=_cmd_train)

    td = sub.add_parser("training-data", help="write each model's training dataset to its own folder")
    td.add_argument("--out", required=True, help="folder to write into (one subfolder per model)")
    td.add_argument("--db", help="use this store's daily bars instead of the shipped history")
    td.add_argument("--chain-csv", help="the Nifty F&O file from tools/fetch_nse_fo_bhavcopy.py (premium and move)")
    td.set_defaults(fn=_cmd_training_data)

    eg = sub.add_parser("exit-guard", help="SL and target exits for live SimLab positions, in a process of its own "
                                           "beside the desk (paper only)")
    eg.add_argument("--db", required=True, help="the desk's SQLite file (the desk publishes its positions there)")
    eg.add_argument("--every", type=float, default=15.0, help="seconds between checks in market hours")
    eg.add_argument("--once", action="store_true", help="check once, print the result and exit")
    eg.set_defaults(fn=_cmd_exit_guard)
    wd = sub.add_parser("watchdog", help="alert when the data logger writes nothing for too long in market hours")
    wd.add_argument("--db", help="the data logger's SQLite file")
    wd.add_argument("--max-silence", type=float, default=10.0, help="minutes without a snapshot before alerting")
    wd.add_argument("--grace", type=float, default=10.0, help="minutes after the open with no alert")
    wd.add_argument("--repeat", type=float, default=30.0, help="minutes between repeats of the same alert")
    wd.add_argument("--every", type=float, default=60.0, help="seconds between checks")
    wd.add_argument("--once", action="store_true", help="check once and exit (exit code 1 on a problem)")
    telegram_args(wd)
    wd.set_defaults(fn=_cmd_watchdog)

    ts = sub.add_parser("telegram-setup", help="set up Telegram notifications (token kept outside the project)")
    ts.add_argument("--chat-id", help="skip waiting for a message to the bot")
    ts.add_argument("--wait", type=float, default=120.0, help="seconds to wait for your message to the bot")
    ts.add_argument("--categories", nargs="+", choices=sorted(CATEGORIES),
                    help="what to send (default: everything except sl_moves and overnight)")
    ts.add_argument("--token-stdin", action="store_true", help="read the bot token from standard input")
    ts.add_argument("--telegram-file", help="where to keep it (default ~/.config/optionselling/telegram.json)")
    ts.add_argument("--bot-url", help=argparse.SUPPRESS)
    ts.set_defaults(fn=_cmd_telegram_setup)

    tt = sub.add_parser("telegram-test", help="send a test Telegram message")
    tt.add_argument("--text")
    tt.add_argument("--telegram-file")
    tt.add_argument("--bot-url", help=argparse.SUPPRESS)
    tt.set_defaults(fn=_cmd_telegram_test)

    lg = sub.add_parser("set-login", help="set the desk login (kept outside the project, password hashed)")
    lg.add_argument("--username", required=True)
    lg.add_argument("--login-file", help="where to keep it (default ~/.config/optionselling/desk_login.json)")
    lg.add_argument("--password-stdin", action="store_true", help="read the password from standard input")
    lg.set_defaults(fn=_cmd_set_login)
    return p


def main(argv: list[str] | None = None) -> None:
    args = parser().parse_args(argv)
    args.fn(args)


if __name__ == "__main__":
    main()
