"""History, models and the strategy reviewer for the desk's new indices: Sensex, Fin Nifty, Midcap Select, Next 50.

Run on the laptop (Yahoo and NSE are reachable there; they are not from Claude's cloud machine):

    python tools/build_new_indices.py                      # all four, every job
    python tools/build_new_indices.py --keys finnifty --jobs train,review
    python tools/build_new_indices.py --offline            # rebuild from the raw files already downloaded

Jobs, per index (each is logged; a failed one is written in the summary and the next one still runs):
  daily    keeps the shipped daily history (Kite candles with India VIX, committed in trained/<key>/); only when it is
           missing (or with --refresh-daily): daily OHLC from Yahoo's chart endpoint (the chart data folder's own copy
           first), India VIX joined from trained/nifty_vix_daily.csv -> trained/<key>/<key>_vix_daily.csv
  minutes  1-minute index bars into the minute store (data/minute/<key>_1m.parquet) from the data-only branch
           data/new-index-minutes (Kite candles 2019-2026) when the store has none
  chains   NSE indices: every F&O bhavcopy since the index's options started (tools/fetch_nse_fo_bhavcopy.py, the
           zips shared with Nifty's in --raw-dir) -> <data-root>/<key>/premium/<key>_fo_eod.csv, then
           trained/<key>/expiries.csv (tools/build_index_data.py). Sensex options trade on BSE: the same from BSE's
           daily files since weekly options restarted in May 2023 (tools/fetch_bse_fo_bhavcopy.py, kept in --bse-dir).
  train    OPTIONSELLING_UNDERLYING=<key>: volatility, regime, fall, gap and ranker on the daily history, and with
           chains premium, move (python -m optionselling.cli train) and the option estimator
           (tools/fit_option_estimator.py), into optionselling/trained/<key>/
  review   the strategy reviewer on the ranker's walk-forward picks (real NSE prices where the chains exist, else the
           synthetic chain priced from the close and the VIX) -> reports/reviews/<key>_ranker.{json,md}
  labs     with the option estimator and the minute bars: the model inputs, the
           starter rules (run_lab.py rules), the intraday trade lab (run_trade_lab.py simulate/fit/years), the BTST
           lab (run_btst_lab.py simulate/fit/report), the multi-day lab (run_multiday_lab.py simulate/fit) and the
           four profiles (run_profiles.py), then the strategy reviewer on each profile's book
           -> reports/reviews/<key>_profile<N>.{json,md}. Hours per index on a laptop.

At the end: reports/new_indices/summary.md with each index's data range, the models trained and the verdicts.
Nothing here deploys, pushes or touches the broker.
"""
from __future__ import annotations

import argparse
import csv
import json
import os
import subprocess
import sys
import time
import traceback
import urllib.parse
from datetime import date
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
sys.path.insert(0, str(ROOT))
sys.path.insert(0, str(ROOT / "tools"))

from optionselling import underlyings  # noqa: E402

KEYS = ("sensex", "finnifty", "midcpnifty", "niftynxt50")
JOBS = ("daily", "minutes", "chains", "train", "review", "labs")
MINUTES_BRANCH = "data/new-index-minutes"
# Yahoo tickers to try, best first (the first that returns daily bars is used and named in the summary)
YAHOO = {
    "sensex": ["^BSESN"],
    "finnifty": ["NIFTY_FIN_SERVICE.NS", "^CNXFIN"],
    "midcpnifty": ["NIFTY_MID_SELECT.NS", "^NSEMDCP50"],
    "niftynxt50": ["^NSMIDCP", "NIFTY_NEXT_50.NS"],
}
# the first day of each index's options (the exchange's file holds nothing before; Sensex: weekly options restarted)
CHAINS_FROM = {"finnifty": "2021-01-11", "midcpnifty": "2022-01-24", "niftynxt50": "2024-04-24", "sensex": "2023-05-15"}
DAILY_MODELS = ("volatility", "regime", "fall", "gap", "ranker")
CHAIN_MODELS = ("premium", "move")
CAPITAL = 250_000.0
PAUSE_SHARE = 0.10            # as tools/review_result.py: the desk's pause at a 10% fall, until losses are set
HOME_DATA = Path.home() / "Downloads" / "optionselling_training_data"


def log(msg: str) -> None:
    print(msg, flush=True)


# ---------------------------------------------------------------- daily history

def daily_from_yahoo(key: str, raw: Path, offline: bool) -> tuple[list[dict], str]:
    """(bars oldest first, the ticker used) or ([], "")."""
    import fetch_chart_data as fc
    from optionselling import market_data as md

    for sym in YAHOO[key]:
        q = urllib.parse.quote(sym, safe="")
        url = fc.YAHOO.format(sym=q, p1=fc.DAILY_FROM, p2=int(time.time()) + 86400, iv="1d")
        data = fc.get(url, raw / "yahoo" / f"{key}_{sym.replace('^', '')}_1d.json", offline, 0.5)
        if not data:
            continue
        try:
            df = md.parse_yahoo_chart(json.loads(data), "daily")
        except (KeyError, TypeError, IndexError, ValueError):
            continue
        df = df.dropna(subset=["open", "high", "low", "close"])
        if len(df) >= 250:
            return [{"day": d.date().isoformat(), "open": r.open, "high": r.high, "low": r.low, "close": r.close}
                    for d, r in df.iterrows()], f"Yahoo {sym}"
    return [], ""


def daily_from_chart_dir(key: str, chart_dir: Path) -> list[dict]:
    """The chart data folder's daily bars (tools/fetch_chart_data.py world writes sensex there)."""
    path = chart_dir / "bars" / "daily" / f"{key}.csv"
    if not path.exists():
        return []
    out = []
    with open(path, newline="", encoding="utf-8") as fh:
        for r in csv.DictReader(fh):
            try:
                o, h, lo, c = (float(r[k]) for k in ("open", "high", "low", "close"))
            except (TypeError, ValueError):
                continue
            out.append({"day": r["day"][:10], "open": o, "high": h, "low": lo, "close": c})
    return out


def india_vix(raw: Path, offline: bool) -> dict[str, float]:
    """India VIX closes: Nifty's shipped history first, Yahoo ^INDIAVIX for the days after it."""
    vix = {}
    with open(ROOT / "optionselling" / "trained" / "nifty_vix_daily.csv", newline="", encoding="utf-8") as fh:
        for r in csv.DictReader(fh):
            if r.get("vix_close"):
                vix[r["day"]] = float(r["vix_close"])
    try:
        import fetch_chart_data as fc
        from optionselling import market_data as md
        url = fc.YAHOO.format(sym=urllib.parse.quote("^INDIAVIX", safe=""), p1=fc.DAILY_FROM,
                              p2=int(time.time()) + 86400, iv="1d")
        data = fc.get(url, raw / "yahoo" / "india_vix_1d.json", offline, 0.5)
        if data:
            last = max(vix) if vix else ""
            for d, r in md.parse_yahoo_chart(json.loads(data), "daily").iterrows():
                day = d.date().isoformat()
                if day > last and r.close == r.close:
                    vix[day] = float(r.close)
    except Exception as err:   # the shipped history is enough to train; the newest days only lose their VIX
        log(f"  India VIX from Yahoo skipped: {err}")
    return vix


def history_range(path: Path) -> dict:
    with open(path, newline="", encoding="utf-8") as fh:
        days = [r["day"] for r in csv.DictReader(fh)]
    return {"days": len(days), "first": days[0], "last": days[-1]}


def job_daily(u, a) -> dict:
    if u.history_csv.exists() and not a.refresh_daily:
        info = {**history_range(u.history_csv), "source": "shipped history (Kite daily candles)"}
        log(f"  kept {u.history_csv}: {info['days']} days {info['first']} .. {info['last']}")
        return info
    bars = daily_from_chart_dir(u.key, a.chart_dir)
    source = f"chart data folder ({a.chart_dir / 'bars' / 'daily'})" if len(bars) >= 250 else ""
    if not source:
        bars, source = daily_from_yahoo(u.key, a.raw_dir / "history_raw", a.offline)
    if not bars:
        raise RuntimeError(f"no daily bars: Yahoo had none for {', '.join(YAHOO[u.key])}")
    vix = india_vix(a.raw_dir / "history_raw", a.offline)
    u.trained_dir.mkdir(parents=True, exist_ok=True)
    with open(u.history_csv, "w", newline="", encoding="utf-8") as fh:
        w = csv.writer(fh, lineterminator="\n")
        w.writerow(["day", "open", "high", "low", "close", "vix_close"])
        for b in bars:
            v = vix.get(b["day"])
            w.writerow([b["day"], f"{b['open']:.2f}", f"{b['high']:.2f}", f"{b['low']:.2f}", f"{b['close']:.2f}",
                        "" if v is None else v])
    with_vix = sum(b["day"] in vix for b in bars)
    log(f"  {len(bars)} days {bars[0]['day']} .. {bars[-1]['day']} from {source}, {with_vix} with India VIX "
        f"-> {u.history_csv}")
    return {"days": len(bars), "first": bars[0]["day"], "last": bars[-1]["day"], "source": source,
            "with_vix": with_vix}


# ---------------------------------------------------------------- minute bars

def job_minutes(u, a) -> dict:
    from optionselling.minute_store import MinuteStore
    store = MinuteStore()
    path = store.path(u.minute_series)
    if not path.exists():
        repo = ROOT.parent
        name = f"minute/{u.minute_series}.parquet"
        run(["git", "-C", str(repo), "fetch", "-q", "origin", MINUTES_BRANCH])
        path.parent.mkdir(parents=True, exist_ok=True)
        data = subprocess.run(["git", "-C", str(repo), "show", f"FETCH_HEAD:{name}"], capture_output=True)
        if data.returncode or not data.stdout:
            raise RuntimeError(f"{name} is not on branch {MINUTES_BRANCH}")
        path.write_bytes(data.stdout)
        log(f"  {name} from {MINUTES_BRANCH} -> {path}")
    cov = store.load(u.minute_series)
    ts = cov.index if "ts" not in cov else cov["ts"]
    info = {"bars": int(len(cov)), "first": str(min(ts))[:10], "last": str(max(ts))[:10]}
    log(f"  {u.minute_series}: {info['bars']:,} bars {info['first']} .. {info['last']}")
    return info


# ---------------------------------------------------------------- option chains

def chain_csv(u, a) -> Path:
    return a.data_root / u.key / "premium" / f"{u.key}_fo_eod.csv"


def job_chains(u, a) -> dict:
    out = chain_csv(u, a)
    if u.exchange == "BSE":
        run([sys.executable, str(ROOT / "tools" / "fetch_bse_fo_bhavcopy.py"), "--start", CHAINS_FROM[u.key],
             "--end", date.today().isoformat(), "--raw-dir", str(a.bse_dir), "--out", str(out), "--symbol", u.fo_symbol]
            + (["--offline"] if a.offline else []))
    elif not a.offline or not out.exists():
        cmd = [sys.executable, str(ROOT / "tools" / "fetch_nse_fo_bhavcopy.py"), "--start", CHAINS_FROM[u.key],
               "--end", date.today().isoformat(), "--raw-dir", str(a.bhavcopy_dir), "--out", str(out),
               "--symbol", u.fo_symbol]
        run(cmd)
    import build_index_data as bid
    expiries: dict[str, int] = {}
    days = set()
    with open(out, newline="", encoding="utf-8") as fh:
        for r in csv.DictReader(fh):
            days.add(r["day"])
            if r["instrument"] == "OPT":
                expiries[r["expiry"]] = expiries.get(r["expiry"], 0) + 1
    keep = bid.pick_expiries(expiries, u.weekly_until.isoformat() if u.weekly_until else None)
    if not keep:
        raise RuntimeError(f"no {u.fo_symbol} options in {out}")
    with open(u.trained_dir / "expiries.csv", "w", newline="", encoding="utf-8") as fh:
        w = csv.writer(fh, lineterminator="\n")
        w.writerow(["expiry"])
        w.writerows([e] for e in keep)
    log(f"  {len(days)} sessions {min(days)} .. {max(days)}, {len(keep)} expiries -> {u.trained_dir / 'expiries.csv'}")
    return {"sessions": len(days), "first": min(days), "last": max(days), "expiries": len(keep), "csv": str(out)}


# ---------------------------------------------------------------- training

def run(cmd: list[str], env: dict | None = None) -> None:
    log("  $ " + " ".join(cmd))
    r = subprocess.run(cmd, cwd=ROOT, env=env)
    if r.returncode:
        raise RuntimeError(f"exit {r.returncode}: {' '.join(Path(c).name if os.sep in c else c for c in cmd[:4])}")


def job_train(u, a) -> dict:
    if not u.history_csv.exists():
        raise RuntimeError(f"no daily history at {u.history_csv}: run the daily job first")
    env = {**os.environ, "OPTIONSELLING_UNDERLYING": u.key}
    chains = chain_csv(u, a)
    has_chains = chains.exists()
    done, failed = [], {}
    for name in DAILY_MODELS + (CHAIN_MODELS if has_chains else ()):
        cmd = [sys.executable, "-m", "optionselling.cli", "train", name]
        if has_chains and name in CHAIN_MODELS + ("ranker",):
            cmd += ["--chain-csv", str(chains)]
        try:
            run(cmd, env)
            done.append(name)
        except RuntimeError as err:
            failed[name] = str(err)
    if has_chains:
        try:
            run([sys.executable, str(ROOT / "tools" / "fit_option_estimator.py"), str(chains)], env)
            done.append("option_estimator")
        except RuntimeError as err:
            failed["option_estimator"] = str(err)
    return {"trained": done, "failed": failed, "chains": has_chains}


# ---------------------------------------------------------------- the strategy reviewer

def ranker_result(u, picks: dict, which: str, opens: dict) -> dict:
    """The ranker's gated walk-forward picks as a reviewer result: one trade a day the model did not stand aside,
    worth its result share of the capital tied up, on the Rs 2.5 lakh book."""
    days, rets, keys = picks["day"], picks["model_gate"], picks["pick"]
    trades = [{"day": d, "net": float(r) * CAPITAL, "reason": k} for d, r, k in zip(days, rets, keys) if k]
    years = sorted({d[:4] for d in days})
    half = years[len(years) // 2] if len(years) > 1 else years[0]
    return {
        "name": f"{u.key} ranker ({which} prices)",
        "capital": CAPITAL,
        "acceptable_fall": PAUSE_SHARE * CAPITAL,
        "acceptable_fall_note": "stand-in: the desk's pause at a fall of 10% of the Rs 2.5 lakh capital",
        # walk-forward: every year is scored by a model fitted on the years before; the later half is the test
        "periods": {"choose": [days[0], f"{int(half) - 1}-12-31"], "test": [f"{half}-01-01", days[-1]]},
        "trades": trades,
        "evidence": {"settings_tuned": 1, "tries": 1, "test_trades": sum(t["day"] >= f"{half}-01-01" for t in trades)},
        "opens": opens,
        "notes": [f"walk-forward picks of the strategy ranker on {which} prices, one new trade each day the gated "
                  "model picks one, held to expiry (sales) or the next close (buys); each trade's result is its "
                  "share of the capital tied up times Rs 2.5 lakh",
                  "no shuffled-label, nearby-setting or seed runs were made for the ranker: those checks show as "
                  "missing"],
    }


def job_review(u, a) -> dict:
    from optionselling import reviewer
    path = u.lab_dir / "ranker_picks.json"
    if not path.exists():
        raise RuntimeError(f"no ranker picks at {path}: train the ranker first")
    picks = json.loads(path.read_text(encoding="utf-8"))
    which = "real" if picks.get("real") and picks["real"].get("day") else "synthetic"
    opens = {}
    with open(u.history_csv, newline="", encoding="utf-8") as fh:
        opens = {r["day"]: float(r["open"]) for r in csv.DictReader(fh)}
    result = ranker_result(u, picks[which], which, opens)
    if not result["trades"]:
        raise RuntimeError("the ranker stood aside on every day: nothing to review")
    review = reviewer.review(result)
    stem = ROOT / "reports" / "reviews" / f"{u.key}_ranker"
    stem.parent.mkdir(parents=True, exist_ok=True)
    reviewer.write(review, stem)
    fails = [c["name"] for c in review.get("checks", []) if c.get("status") == "fail"]
    # the reviewer is the gate: a ranker it fails is not used by the desk, whatever its own walk-forward test said
    model = u.trained_dir / "ranker.json"
    if model.exists():
        raw = json.loads(model.read_text(encoding="utf-8"))
        raw["reviewer"] = {"verdict": review.get("verdict"), "prices": which, "trades": len(result["trades"]),
                           "failed_checks": fails, "report": f"reports/reviews/{u.key}_ranker.md"}
        if review.get("verdict") == "fail" and raw.get("used_by_desk"):
            raw["used_by_desk"] = False
            raw["use"] = "not used: the strategy reviewer failed it (" + ", ".join(fails) + ")"
            log("  the ranker passed its own test but the reviewer failed it: set to not used by the desk")
        model.write_text(json.dumps(raw, indent=1) + "\n", encoding="utf-8")
    log(f"  verdict {review.get('verdict')} on {len(result['trades'])} trades ({which} prices) -> {stem}.md")
    return {"verdict": review.get("verdict"), "prices": which, "trades": len(result["trades"]), "fails": fails}


# ---------------------------------------------------------------- the strategy labs

def _tuned(combos) -> int:
    """How many settings a profile search tried: run_profiles.py stores a list of them, or just their count."""
    n = combos if isinstance(combos, int) else len(combos or [])
    return n or 1


def profile_result(u, name: str, book: dict, opens: dict) -> dict | None:
    """A profile's book (data/lab/profileN.json from tools/run_profiles.py) as a reviewer result: every trade since
    2021 ("all"), with the test trades' full cards (times, costs, margin, worst point) in place of their short rows.
    None when the book holds no trades."""
    periods = book.get("periods") or {}
    sel, test = periods.get("sel"), periods.get("test")
    cards = {}
    for t in book.get("trades") or []:
        c = t.get("card") or {}
        row = {"day": str(t.get("day"))[:10], "net": float(t["net"])}
        for k_out, k_in in (("entry_ts", "entry_ts"), ("exit_ts", "exit_ts"), ("signal_ts", "signal_ts"),
                            ("reason", "reason"), ("stop", "stop"), ("spot_out", "spot_out"), ("margin", "margin"),
                            ("side", "side"), ("qty", "qty"), ("costs", "book_costs"), ("mae", "book_mae")):
            v = c.get(k_in)
            if v is not None and v == v:
                row[k_out] = v
        cards.setdefault(row["day"], []).append(row)
    rows = []
    for t in book.get("all") or []:
        day = str(t.get("day"))[:10]
        if test and test[0] <= day <= test[1] and cards.get(day):
            continue                    # the test trades come from their cards below
        row = {"day": day, "net": float(t["net"])}
        if t.get("exit"):
            row["exit_day"] = str(t["exit"])[:10]
        rows.append(row)
    rows += [r for rs in cards.values() for r in rs]
    if not rows:
        return None
    return {"name": f"{u.key} {name}", "capital": CAPITAL, "acceptable_fall": PAUSE_SHARE * CAPITAL,
            "acceptable_fall_note": "stand-in: the desk's pause at a fall of 10% of the Rs 2.5 lakh capital",
            "periods": {"choose": sel or ["2025-01-01", "2026-08-07"], "test": test or ["2026-08-10", "2026-12-31"]},
            "trades": rows, "evidence": {"settings_tuned": _tuned(book.get("combos"))},
            "opens": opens,
            "notes": [f"{name} on {u.name}: the same search rules and periods as Nifty's profiles (tools/run_profiles.py); "
                      "estimated option prices (no recorded candles for this index)"]}


def job_labs(u, a) -> dict:
    if not (u.trained_dir / "option_estimator.json").exists():
        raise RuntimeError("no option estimator for this index (it needs the option chains): labs not run")
    from optionselling.minute_store import MinuteStore
    if not MinuteStore().path(u.minute_series).exists():
        raise RuntimeError(f"no {u.minute_series} in the minute store: run the minutes job first")
    env = {**os.environ, "OPTIONSELLING_UNDERLYING": u.key, "OPTIONSELLING_CHAINS_DIR": str(chain_csv(u, a).parent)}
    py = [sys.executable]
    steps = [
        ("inputs", py + ["-c", "from optionselling.strategy_lab import load_lab; from optionselling.features import "
                               "model_inputs; from optionselling.underlyings import ACTIVE as U; "
                               "U.model_dir.mkdir(parents=True, exist_ok=True); "
                               "model_inputs(load_lab().mkt.f).to_parquet(U.model_dir / 'inputs_full.parquet')"]),
        ("starter rules", py + [str(ROOT / "tools" / "run_lab.py"), "rules"]),
        ("trade lab simulate", py + [str(ROOT / "tools" / "run_trade_lab.py"), "simulate"]),
        ("trade lab fit", py + [str(ROOT / "tools" / "run_trade_lab.py"), "fit"]),
        ("trade lab years", py + [str(ROOT / "tools" / "run_trade_lab.py"), "years"]),
        ("btst simulate", py + [str(ROOT / "tools" / "run_btst_lab.py"), "simulate"]),
        ("btst fit", py + [str(ROOT / "tools" / "run_btst_lab.py"), "fit"]),
        ("btst report", py + [str(ROOT / "tools" / "run_btst_lab.py"), "report"]),
        ("multiday simulate", py + [str(ROOT / "tools" / "run_multiday_lab.py"), "simulate"]),
        ("multiday fit", py + [str(ROOT / "tools" / "run_multiday_lab.py"), "fit"]),
        ("profiles", py + [str(ROOT / "tools" / "run_profiles.py")]),
    ]
    done, failed = [], {}
    for name, cmd in steps:
        if a.lab_steps and name.split()[0] not in a.lab_steps:
            continue
        try:
            run(cmd, env)
            done.append(name)
        except RuntimeError as err:
            failed[name] = str(err)
    from optionselling import reviewer
    with open(u.history_csv, newline="", encoding="utf-8") as fh:
        opens = {r["day"]: float(r["open"]) for r in csv.DictReader(fh)}
    verdicts = {}
    for n in (1, 2, 3, 4):
        path = u.lab_dir / ("profiles.json" if n == 2 else f"profile{n}.json")
        if not path.exists():
            continue
        book = json.loads(path.read_text(encoding="utf-8"))
        result = profile_result(u, f"profile {n}", book, opens)
        if result is None:
            verdicts[f"profile {n}"] = "no trades"
            continue
        rv = reviewer.review(result)
        reviewer.write(rv, ROOT / "reports" / "reviews" / f"{u.key}_profile{n}")
        verdicts[f"profile {n}"] = f"{rv.get('verdict')} ({len(result['trades'])} trades)"
    log(f"  labs done: {', '.join(done) or 'none'}; reviewer: {verdicts or 'no profile books'}")
    return {"done": done, "failed": failed, "verdicts": verdicts}


# ---------------------------------------------------------------- summary

def model_line(u) -> str:
    out = []
    for name in DAILY_MODELS + CHAIN_MODELS + ("option_estimator",):
        p = u.trained_dir / f"{name}.json"
        if not p.exists():
            continue
        try:
            raw = json.loads(p.read_text(encoding="utf-8"))
        except ValueError:
            continue
        extra = ""
        if name == "ranker":
            rv = (raw.get("reviewer") or {}).get("verdict")
            extra = (" (used by the desk)" if raw.get("used_by_desk") else
                     " (not used: the reviewer failed it)" if rv == "fail" else " (not used: lost to the rules)")
        out.append(name + extra)
    return ", ".join(out) or "none"


def write_summary(results: dict) -> Path:
    path = ROOT / "reports" / "new_indices" / "summary.md"
    path.parent.mkdir(parents=True, exist_ok=True)
    lines = ["# New indices: history, models and the reviewer", "", f"Run {time.strftime('%Y-%m-%d %H:%M')}", ""]
    for key, res in results.items():
        u = underlyings.get(key)
        lines.append(f"## {u.name} ({key})")
        d = res.get("daily") or {}
        lines.append(f"- Daily history: {d['first']} to {d['last']}, {d['days']} days, from {d['source']}"
                     if "days" in d else f"- Daily history: {d.get('error', 'not run')}")
        c = res.get("chains") or {}
        lines.append(f"- Option chains: {c['first']} to {c['last']}, {c['sessions']} sessions, {c['expiries']} expiries"
                     if "sessions" in c else f"- Option chains: {c.get('error', 'not run')}")
        t = res.get("train") or {}
        lines.append(f"- Models in trained/{key}/: {model_line(u)}")
        for name, err in (t.get("failed") or {}).items():
            lines.append(f"  - {name} failed: {err}")
        if t.get("error"):
            lines.append(f"  - training: {t['error']}")
        m = res.get("minutes") or {}
        lines.append(f"- Minute bars: {m['first']} to {m['last']}, {m['bars']:,} bars" if "bars" in m
                     else f"- Minute bars: {m.get('error', 'not run')}")
        r = res.get("review") or {}
        lines.append(f"- Reviewer: {r['verdict']} on {r['trades']} ranker trades ({r['prices']} prices)"
                     + (f", failed checks: {', '.join(r['fails'])}" if r.get("fails") else "")
                     if "verdict" in r else f"- Reviewer: {r.get('error', 'not run')}")
        lb = res.get("labs") or {}
        if "done" in lb:
            lines.append(f"- Strategy labs run: {', '.join(lb['done']) or 'none'}")
            for name, err in (lb.get("failed") or {}).items():
                lines.append(f"  - {name} failed: {err}")
            for name, v in (lb.get("verdicts") or {}).items():
                lines.append(f"  - reviewer on {name}: {v}")
        else:
            lines.append(f"- Strategy labs: {lb.get('error', 'not run')}")
        lines.append("")
    path.write_text("\n".join(lines), encoding="utf-8")
    return path


def main() -> None:
    ap = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    ap.add_argument("--keys", default=",".join(KEYS))
    ap.add_argument("--jobs", default=",".join(JOBS))
    ap.add_argument("--data-root", type=Path, default=HOME_DATA, help="where each index's chain CSV is written")
    ap.add_argument("--raw-dir", type=Path, default=HOME_DATA, help="where the raw Yahoo files are kept")
    ap.add_argument("--bhavcopy-dir", type=Path, default=Path.home() / "Downloads" / "nse_fo_bhavcopy",
                    help="the NSE F&O bhavcopy zips (shared with Nifty's)")
    ap.add_argument("--bse-dir", type=Path, default=Path.home() / "Downloads" / "bse_fo_bhavcopy",
                    help="BSE's daily F&O files (Sensex)")
    ap.add_argument("--chart-dir", type=Path, default=Path(os.environ.get("CHART_DIR", HOME_DATA / "chart")),
                    help="the chart data folder (its daily bars are used first when present)")
    ap.add_argument("--offline", action="store_true", help="only the files already downloaded")
    ap.add_argument("--refresh-daily", action="store_true", help="download the daily history again (Yahoo)")
    ap.add_argument("--lab-steps", default="", help="labs: only these steps (inputs,starter,trade,btst,multiday,profiles)")
    a = ap.parse_args()
    keys = [underlyings.get(k).key for k in a.keys.split(",") if k.strip()]
    jobs = [j for j in a.jobs.split(",") if j.strip()]
    bad = [k for k in keys if k not in KEYS] + [j for j in jobs if j not in JOBS]
    if bad:
        ap.error(f"unknown: {', '.join(bad)} (keys {', '.join(KEYS)}; jobs {', '.join(JOBS)})")
    results: dict = {}
    a.lab_steps = [x for x in a.lab_steps.split(",") if x]
    run_fn = {"daily": job_daily, "minutes": job_minutes, "chains": job_chains, "train": job_train,
              "review": job_review, "labs": job_labs}
    for key in keys:
        u = underlyings.get(key)
        results[key] = {}
        for job in jobs:
            if key in underlyings.NOT_TRADED and job in ("review", "labs"):
                results[key][job] = {"error": f"not run, left out of trading: {underlyings.NOT_TRADED[key]}"}
                continue
            log(f"\n== {u.name}: {job}")
            try:
                results[key][job] = run_fn[job](u, a)
            except Exception as err:   # one index or job failing never stops the others
                results[key][job] = {"error": str(err)}
                log(f"  FAILED: {err}")
                if not isinstance(err, RuntimeError):
                    traceback.print_exc()
    path = write_summary(results)
    (path.parent / "summary.json").write_text(json.dumps(results, indent=1) + "\n", encoding="utf-8")
    log(f"\nSummary: {path}")
    log(path.read_text(encoding="utf-8"))


if __name__ == "__main__":
    main()
