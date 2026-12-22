"""The strategy reviewer on the exits, adjustments, trade filter and master manager (22 Dec 2026).

    python tools/run_manage_review.py {rules,filter,master} --lab DIR --master DIR [--out reports/manage]

Reads what run_manage_lab.py and run_master_manager.py wrote. The plan's periods: develop to 2023, choose 2024, and
2025-26 read once for what was chosen (2026 had been seen by earlier work on these books, so it can only confirm).

Each idea is reviewed twice, by the reviewer unchanged: the change on its own (what it added to or took from every
trade it touched) and the whole book managed that way. It must also pass the plan's own bar for managing trades:
no lower total than today's exits, smaller worst trades, and worse in at most one year of the six.
"""
from __future__ import annotations

import argparse
import json
import sys
from datetime import datetime
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
sys.path.insert(0, str(ROOT))

import numpy as np  # noqa: E402

from optionselling import reviewer  # noqa: E402

CHOOSE = ["2020-01-01", "2024-12-31"]
TEST = ["2025-01-01", "2026-12-11"]
CAPITAL = 250_000.0
FALL = (15_000.0, "the daily loss limit of Rs 15,000 set on 21 Dec 2026")
NAMES = ("replays", "profile_5", "profiles_2_and_4")
LABEL = {"replays": "replayed sold trades, 2 lots", "profile_5": "Profile 5's book", "profiles_2_and_4": "Profiles 2 and 4's book"}


def load(folder: Path, prefix: str = "") -> dict:
    return {n: json.loads((folder / f"{prefix}{n}.json").read_text(encoding="utf-8")) for n in NAMES}


def table(rows: list[dict], names: list[str] | None = None) -> dict:
    names = names or [k for k, v in rows[0].items() if isinstance(v, list) and k != "first"]
    return {"day": np.array([r["day"] for r in rows]), "year": np.array([int(r["day"][:4]) for r in rows]),
            "risk": np.array([r["risk"] for r in rows]), "rows": rows, "names": names,
            "net": {n: np.array([r[n][0] for r in rows], float) for n in names}}


def fall(x) -> float:
    e = np.r_[0.0, np.cumsum(x)]
    return float((e - np.maximum.accumulate(e)).min())


def stats(net, risk, at) -> dict:
    r = net[at] / risk[at]
    if not len(r):
        return {}
    k = max(1, len(r) // 20)
    return {"trades": int(len(r)), "net": round(float(net[at].sum())), "r": round(float(r.mean()), 3),
            "worst": round(float(net[at].min())), "worst_5pct_r": round(float(np.sort(r)[:k].mean()), 2),
            "deepest_fall": round(fall(net[at])), "below_2r": round(float((r <= -2).mean()), 3)}


def bar(t: dict, new, base) -> dict:
    """The plan's bar for managing trades, on the scored years 2021-26."""
    years = [y for y in range(2021, 2027) if (t["year"] == y).any()]
    ch = {y: round(float(((new - base) / t["risk"])[t["year"] == y].sum()), 1) for y in years}
    at = np.isin(t["year"], years)
    a, b = stats(new, t["risk"], at), stats(base, t["risk"], at)
    worse = sum(v < 0 for v in ch.values())
    ok = {"total not lower": a["net"] >= b["net"], "worst 5% smaller": a["worst_5pct_r"] > b["worst_5pct_r"],
          "worse in at most one year": worse <= 1}
    return {"passed": all(ok.values()), "checks": ok, "change_in_r_by_year": ch}


def block_t(change_r, day) -> float:
    """t of the mean change with a week as one observation (trades of one week share the same days)."""
    wk = np.array([f"{datetime.fromisoformat(d).isocalendar()[0]}-{datetime.fromisoformat(d).isocalendar()[1]:02d}" for d in day])
    _, i = np.unique(wk, return_inverse=True)
    s = np.bincount(i, weights=change_r)
    return float(s.mean() / (s.std(ddof=1) / np.sqrt(len(s)))) if len(s) > 2 and s.std() > 0 else 0.0


def luck(t: dict, names: list[str], at, runs: int = 2000, seed: int = 5) -> np.ndarray:
    """The best total of the same list of rules when each week's changes keep their size but lose their sign."""
    D = np.stack([(t["net"][n] - t["net"]["today"])[at] for n in names], axis=1)
    wk = np.array([datetime.fromisoformat(d).isocalendar()[:2] for d in t["day"][at]])
    _, i = np.unique(wk[:, 0] * 100 + wk[:, 1], return_inverse=True)
    W = np.zeros((i.max() + 1, D.shape[1]))
    np.add.at(W, i, D)
    s = np.random.default_rng(seed).choice([-1.0, 1.0], size=(runs, len(W)))
    return (s @ W).max(axis=1)


def trades(t: dict, name: str, change: bool) -> list[dict]:
    out = []
    for i, r in enumerate(t["rows"]):
        new, old = r[name], r["today"]
        if change and new[0] == old[0] or not change and new[3] == "skipped":
            continue
        bar_ = min(new[5], 73)
        h = 9 * 60 + 15 + 5 * bar_
        entry = "15:25" if r["slot"] >= 75 else f"{(9 * 60 + 15 + 5 * r['slot']) // 60:02d}:{(9 * 60 + 15 + 5 * r['slot']) % 60:02d}"
        x = {"day": r["day"], "exit_day": new[4], "net": new[0] - old[0] if change else new[0], "costs": new[1], "slippage": new[2],
             "reason": new[3], "entry_ts": f"{r['day']}T{entry}", "exit_ts": f"{new[4]}T{h // 60:02d}:{h % 60:02d}",
             "overnight": new[4] != r["day"]}
        if change:
            x["costs"], x["slippage"] = max(new[1] - old[1], 0.0), max(new[2] - old[2], 0.0)
        if r.get("margin") and np.isfinite(r["margin"]):
            x["margin"] = r["margin"]
        out.append(x)
    return out


def review(name: str, t: dict, rule: str, change: bool, evidence: dict, note: list[str]) -> dict:
    return reviewer.review({"name": name, "capital": CAPITAL, "acceptable_fall": FALL[0], "acceptable_fall_note": FALL[1],
                            "periods": {"choose": CHOOSE, "test": TEST}, "trades": trades(t, rule, change), "evidence": evidence,
                            "notes": note})


STAND_IN = ("Option prices are stand-ins (the estimator started at each recorded premium), so the check against measured "
            "prices cannot pass here: it needs the laptop's option minutes and the desk's fill records.")


def one(books: dict, rule: str, near: list[str], pool: list[str], delayed: dict | None = None, tried: dict | None = None) -> dict:
    """Everything about one rule on every book. `tried`: the tables that hold the rules of `pool`, when it was chosen there."""
    out = {}
    for b, t in books.items():
        base, new = t["net"]["today"], t["net"][rule]
        ch, te = t["year"] <= 2024, t["year"] >= 2025
        d = new - base
        ev = {"settings_tuned": 1 if len(pool) < 2 else 2, "tries": len(pool),
              "nearby": {"base": float(d[ch].sum()), "results": [float((t["net"][n] - base)[ch].sum()) for n in near]}}
        if b == "replays" or len(pool) > 1:
            q = (tried or books)[b]
            at = q["year"] <= 2024
            best = float(d[ch].sum()) if tried is None else max(float((q["net"][n] - q["net"]["today"])[at].sum()) for n in pool)
            ev["shuffled"] = {"base": best, "results": luck(q, pool, at).tolist()}
        if delayed and b in delayed:
            ev["shifted"] = {"base": float(d.sum()), "shifted": float(delayed[b])}
        rv = review(f"{rule}: the change alone, {LABEL[b]}", t, rule, True, ev, [STAND_IN])
        rb = review(f"{rule}: the whole book, {LABEL[b]}", t, rule, False, {"settings_tuned": 2, "tries": len(pool)}, [STAND_IN])
        out[b] = {"choose": {"today": stats(base, t["risk"], ch), "rule": stats(new, t["risk"], ch), "t": round(block_t((d / t["risk"])[ch], t["day"][ch]), 2)},
                  "hold_out": {"today": stats(base, t["risk"], te), "rule": stats(new, t["risk"], te), "t": round(block_t((d / t["risk"])[te], t["day"][te]), 2)},
                  "touched": round(float((d != 0).mean()), 3), "plan_bar": bar(t, new, base),
                  "review_change": rv, "review_book": rb}
    return out


EXITS = {"cost at +1.25R": ["cost at +1R"], "close before breaks, tail > 2R": ["close before breaks, tail > 1.5R", "close before breaks, tail > 3R"],
         "half at +1R": ["half at +0.5R", "half at +1.5R"]}
ADJUST = {"roll 4 strikes at -0.4R": ["roll 2 strikes at -0.4R", "roll 4 strikes at -0.6R"],
          "wings 4 strikes at -0.6R": ["wings 2 strikes at -0.6R", "wings 4 strikes at -0.4R"],
          "wings for nights, tail > 4R": ["wings for nights, tail > 3R"]}


def line(name: str, got: dict, b: str) -> str:
    g = got[b]
    c, h = g["choose"], g["hold_out"]
    return (f"| {name} | {c['today']['r']:+.3f} to {c['rule']['r']:+.3f} | {h['today']['r']:+.3f} to {h['rule']['r']:+.3f} | "
            f"{h['today']['net']:,} to {h['rule']['net']:,} | {h['today']['worst_5pct_r']} to {h['rule']['worst_5pct_r']} | "
            f"{'yes' if g['plan_bar']['passed'] else 'no'} | {g['review_change']['verdict']} / {g['review_book']['verdict']} |")


HEAD = ("| rule | R a trade, choosing (today to rule) | R a trade, hold-out | net, hold-out (Rs) | worst 5%, hold-out (R) | plan's bar | "
        "reviewer: change / book |\n|---|---|---|---|---|---|---|")


def failed(rv: dict) -> str:
    return ", ".join(c["name"] for c in rv["checks"] if c["status"] == "fail") or "none"


def rules(a) -> None:
    raw = load(Path(a.lab))
    books = {n: table(r) for n, r in raw.items()}
    late = {}
    for n in NAMES:
        f = Path(a.lab) / f"late_{n}.json"
        if f.exists():
            t = table(json.loads(f.read_text(encoding="utf-8")))
            for k in t["names"]:
                if k.startswith("late: "):
                    late.setdefault(k[6:], {})[n] = float((t["net"][k] - t["net"]["today"]).sum())
    pool = [n for n in books["replays"]["names"] if n != "today"]
    out, md = {}, []
    for title, group in (("New exits (17)", EXITS), ("Position adjustments (16)", ADJUST)):
        got = {r: one(books, r, near, pool, late.get(r)) for r, near in group.items()}
        out[title] = got
        md += [f"## {title}", ""]
        for b in NAMES:
            n = books[b]
            md += [f"**{LABEL[b]}** ({int((n['year'] <= 2024).sum()):,} trades to 2024, {int((n['year'] >= 2025).sum()):,} in 2025-26)", "", HEAD]
            md += [line(r, g, b) for r, g in got.items()] + [""]
        md += ["Failed checks, the change on its own:", ""]
        md += [f"* {r}: " + "; ".join(f"{LABEL[b]}: {failed(g[b]['review_change'])}" for b in NAMES) for r, g in got.items()] + [""]
    every = {b: {r: {"choose": stats(t["net"][r], t["risk"], t["year"] <= 2024), "hold_out": stats(t["net"][r], t["risk"], t["year"] >= 2025)}
                 for r in t["names"]} for b, t in books.items()}
    save(a, "rules", {"rules": out, "every_rule": every}, "# Exits and adjustments against today's\n\n" + "\n".join(md))


def save(a, stem: str, data: dict, md: str) -> None:
    o = Path(a.out)
    o.mkdir(parents=True, exist_ok=True)
    (o / f"{stem}.json").write_text(json.dumps(data, indent=1, default=float) + "\n", encoding="utf-8")
    (o / f"{stem}.md").write_text(md.rstrip() + "\n", encoding="utf-8")
    print(md)


FILTER_LINES = (3.0, 3.5, 4.0, 5.0)


def with_filters(rows: list[dict]) -> list[dict]:
    """Every filter as a rule: a trade whose worst nights (the average loss of the worst 5% of gaps, known before the
    entry) would cost more than the line is skipped, or taken at half size."""
    out = []
    for r in rows:
        t, x = r["today"], dict(r)
        for line_ in FILTER_LINES:
            hit = r["entry_tail"] > line_
            x[f"skip, night tail > {line_:g}R"] = [0.0, 0.0, 0.0, "skipped", t[4], t[5]] if hit else t
            x[f"half size, night tail > {line_:g}R"] = [t[0] / 2, t[1] / 2, t[2] / 2, *t[3:]] if hit else t
        out.append(x)
    return out


def at_random(t: dict, rule: str, at, runs: int = 2000) -> dict:
    """Against skipping (or halving) as many trades picked at random: is the filter's result a trade luck?"""
    base, new = (t["net"]["today"] / t["risk"])[at], (t["net"][rule] / t["risk"])[at]
    hit = np.array([r["entry_tail"] for r in t["rows"]])[at] > float(rule.split("> ")[1][:-1])
    size = 0.5 if rule.startswith("half") else 0.0
    if not hit.any():
        return {"hit": 0.0, "beats_random": float("nan")}
    rng = np.random.default_rng(3)
    ran = np.array([base.sum() - (1 - size) * base[rng.permutation(hit)].sum() for _ in range(runs)])
    return {"hit": round(float(hit.mean()), 3), "beats_random": round(float((new.sum() > ran).mean()), 3),
            "r_total": round(float(new.sum()), 1), "r_total_today": round(float(base.sum()), 1), "r_total_random": round(float(ran.mean()), 1)}


def trade_filter(a) -> None:
    raw = {n: json.loads((Path(a.master) / f"chosen_{n}.json").read_text(encoding="utf-8")) for n in NAMES}
    names = ["today"] + [f"{w}, night tail > {x:g}R" for x in FILTER_LINES for w in ("skip", "half size")]
    books = {n: table(with_filters(r), names) for n, r in raw.items()}
    r = books["replays"]
    # the line is chosen on entries to 2024, by how often the filter beats the same number of random skips
    score = {n: at_random(r, n, r["year"] <= 2024) for n in names[1:]}
    skips = [n for n in names[1:] if n.startswith("skip")]
    best = max(skips, key=lambda n: score[n]["beats_random"])
    i = skips.index(best)
    got, md = {}, ["# The trade filter against taking every trade", "",
                   "Skip a trade when the worst 5% of overnight gaps would cost it more than the line, in R, worked out before the entry.", "",
                   "| filter | trades hit | beats random skips, to 2024 | beats random, 2025-26 |", "|---|---|---|---|"]
    for n in names[1:]:
        h = at_random(r, n, r["year"] >= 2025) if n in (best, best.replace("skip", "half size")) else None
        md.append(f"| {n} | {score[n]['hit']:.0%} | {score[n]['beats_random']:.0%} | " + (f"{h['beats_random']:.0%} |" if h else "not read |"))
    for n in (best, best.replace("skip", "half size")):
        near = [n.replace(best.split("> ")[1], skips[j].split("> ")[1]) for j in (i - 1, i + 1) if 0 <= j < len(skips)]
        got[n] = one(books, n, near, names[1:])
        got[n]["random"] = {b: {"choose": at_random(t, n, t["year"] <= 2024), "hold_out": at_random(t, n, t["year"] >= 2025)} for b, t in books.items()}
    for b in NAMES:
        md += ["", f"**{LABEL[b]}**", "", HEAD] + [line(n, g, b) for n, g in got.items()]
    md += ["", "R a trade counts a skipped trade as 0. Failed checks, the change on its own:", ""]
    md += [f"* {n}: " + "; ".join(f"{LABEL[b]}: {failed(g[b]['review_change'])}" for b in NAMES) for n, g in got.items()]
    save(a, "trade_filter", {"chosen": best, "random": score, "rules": got}, "\n".join(md))


def master(a) -> None:
    f = Path(a.master)
    books = {n: table(json.loads((f / f"chosen_{n}.json").read_text(encoding="utf-8"))) for n in NAMES}
    tried = {n: table(json.loads((f / f"policy_{n}.json").read_text(encoding="utf-8"))) for n in NAMES}
    pool = [n for n in tried["replays"]["names"] if n != "today"]
    names = books["replays"]["names"]
    late = {n: float((t["net"]["late: master"] - t["net"]["today"]).sum()) for n, t in books.items()}
    got = one(books, "master", [n for n in names if n.startswith("near ")], pool, late, tried)
    md = ["# The master manager against today's exits", "", f"Lines in use: {(f / 'chosen.json').read_text(encoding='utf-8')}", ""]
    every = {}
    for b in NAMES:
        t = books[b]
        every[b] = {n: {"choose": stats(t["net"][n], t["risk"], t["year"] <= 2024), "hold_out": stats(t["net"][n], t["risk"], t["year"] >= 2025)} for n in names}
        md += [f"**{LABEL[b]}**, changed {got[b]['touched']:.0%} of trades", "", HEAD, line("master", got, b)]
        for n in names:
            if n.startswith("only ") or n.startswith("late"):
                c, h, q, g = every[b][n]["choose"], every[b][n]["hold_out"], every[b]["today"]["choose"], every[b]["today"]["hold_out"]
                md.append(f"| {n} | {q['r']:+.3f} to {c['r']:+.3f} | {g['r']:+.3f} to {h['r']:+.3f} | {g['net']:,} to {h['net']:,} | "
                          f"{g['worst_5pct_r']} to {h['worst_5pct_r']} | | |")
        md += ["", f"Change by year, in R: {got[b]['plan_bar']['change_in_r_by_year']}", "",
               f"Failed checks: the change {failed(got[b]['review_change'])}; the book {failed(got[b]['review_book'])}", ""]
    save(a, "master", {"master": got, "every_rule": every}, "\n".join(md))


def main() -> None:
    ap = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    ap.add_argument("job", choices=("rules", "filter", "master"))
    ap.add_argument("--lab")
    ap.add_argument("--master")
    ap.add_argument("--out", default=str(ROOT / "reports" / "manage"))
    a = ap.parse_args()
    {"rules": rules, "filter": trade_filter, "master": master}[a.job](a)


if __name__ == "__main__":
    np.seterr(all="ignore")
    main()
