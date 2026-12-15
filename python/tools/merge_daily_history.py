"""Build the training history (Nifty 50 daily bars with the India VIX close) from broker candle files.

    python tools/merge_daily_history.py --nifty a.json b.json --vix c.json d.json [--out optionselling/trained/nifty_vix_daily.csv]

Each input is a JSON response of daily candles, {"data": [{"date", "open", "high", "low", "close"}, ...]}
(the shape Kite's historical endpoint returns). Rows already in --out are kept; new days are added and a
day present in both is taken from the new files. A day without a VIX close keeps an empty vix_close.
"""
from __future__ import annotations

import argparse
import csv
import json
from pathlib import Path

DEFAULT_OUT = Path(__file__).resolve().parent.parent / "optionselling" / "trained" / "nifty_vix_daily.csv"
FIELDS = ("day", "open", "high", "low", "close", "vix_close")


def _candles(paths) -> dict[str, dict]:
    out = {}
    for p in paths:
        for c in json.loads(Path(p).read_text(encoding="utf-8"))["data"]:
            out[c["date"][:10]] = c
    return out


def main() -> None:
    ap = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    ap.add_argument("--nifty", nargs="+", required=True)
    ap.add_argument("--vix", nargs="*", default=())
    ap.add_argument("--out", default=str(DEFAULT_OUT))
    args = ap.parse_args()
    out = Path(args.out)
    rows: dict[str, dict] = {}
    if out.exists():
        with open(out, newline="", encoding="utf-8") as fh:
            rows = {r["day"]: r for r in csv.DictReader(fh)}
    nifty, vix = _candles(args.nifty), _candles(args.vix)
    for day, c in nifty.items():
        if min(c["open"], c["high"], c["low"], c["close"]) <= 0:
            continue
        old = rows.get(day, {})
        v = vix.get(day)
        rows[day] = {"day": day, "open": c["open"], "high": c["high"], "low": c["low"], "close": c["close"],
                     "vix_close": v["close"] if v and v["close"] > 0 else old.get("vix_close", "")}
    out.parent.mkdir(parents=True, exist_ok=True)
    with open(out, "w", newline="", encoding="utf-8") as fh:
        w = csv.DictWriter(fh, FIELDS, lineterminator="\n")
        w.writeheader()
        for day in sorted(rows):
            w.writerow({k: rows[day].get(k, "") for k in FIELDS})
    with_vix = sum(1 for r in rows.values() if str(r.get("vix_close", "")) != "")
    print(f"{len(rows)} days ({min(rows)} to {max(rows)}), {with_vix} with a VIX close -> {out}")


if __name__ == "__main__":
    main()
