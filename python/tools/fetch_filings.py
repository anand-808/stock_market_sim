"""Download the F&O stocks' company filings (symbol, time, category, text) for the filing tags (optionselling/filings.py).

    python tools/fetch_filings.py --chart-dir ~/Downloads/optionselling_training_data/chart --from 2015

Run it on the laptop or a server in India: NSE does not answer the cloud, and may refuse scripts on some networks too.
Source: NSE's corporate-announcements list, one stock and one year at a time, with a pause between calls. Saves
<chart-dir>/filings/<symbol>.csv; a stock and year already saved is skipped, so it can be stopped and started again.
Then `python tools/train_stock_forecaster.py --steps filings` (after its panel step) tests whether the tags add anything on unseen years.
"""
from __future__ import annotations

import argparse
import csv
import http.cookiejar
import json
import sys
import time
import urllib.error
import urllib.parse
import urllib.request
from datetime import date, datetime
from pathlib import Path

HOME = "https://www.nseindia.com/"
URL = HOME + "api/corporate-announcements?index=equities&symbol={sym}&from_date={a}&to_date={b}"
UA = "Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/125.0 Safari/537.36"


def parse(payload) -> list[dict]:
    """Rows from NSE's answer: the exchange's own received time, its category line and the text."""
    out = []
    for r in payload if isinstance(payload, list) else payload.get("data", []):
        ts = r.get("exchdisstime") or r.get("an_dt")
        if not ts:
            continue
        out.append({"symbol": r["symbol"], "ts": datetime.strptime(ts, "%d-%b-%Y %H:%M:%S").isoformat(),
                    "category": (r.get("desc") or "").strip(), "text": " ".join((r.get("attchmntText") or "").split())[:600]})
    return out


def main(argv=None) -> int:
    ap = argparse.ArgumentParser(description=__doc__.split("\n")[0])
    ap.add_argument("--chart-dir", type=Path, default=Path.home() / "Downloads/optionselling_training_data/chart")
    ap.add_argument("--from", dest="first", type=int, default=2015)
    ap.add_argument("--pause", type=float, default=1.0)
    ap.add_argument("--symbols", nargs="*")
    a = ap.parse_args(argv)
    syms = a.symbols or [r["symbol"] for r in csv.DictReader(open(a.chart_dir / "fo_stocks.csv", encoding="utf-8"))
                         if r["symbol"] not in ("SYMBOL", "NIFTYFPI")]
    out = a.chart_dir / "filings"
    out.mkdir(parents=True, exist_ok=True)
    op = urllib.request.build_opener(urllib.request.HTTPCookieProcessor(http.cookiejar.CookieJar()))
    head = {"User-Agent": UA, "Accept": "application/json,text/html", "Referer": HOME}
    failed = 0
    for i, s in enumerate(syms, 1):
        path = out / f"{s}.csv"
        rows = list(csv.DictReader(open(path, encoding="utf-8"))) if path.exists() else []
        have = {r["ts"][:4] for r in rows}
        for y in range(a.first, date.today().year + 1):
            if str(y) in have and y < date.today().year:
                continue
            url = URL.format(sym=urllib.parse.quote(s), a=f"01-01-{y}", b=f"31-12-{y}")
            try:
                if failed or i == 1:
                    op.open(urllib.request.Request(HOME, headers=head), timeout=30).read()      # the cookie NSE wants
                got = parse(json.loads(op.open(urllib.request.Request(url, headers=head), timeout=60).read()))
                failed = 0
            except (urllib.error.URLError, TimeoutError, ValueError) as err:
                failed += 1
                print(f"{s} {y}: {err}", file=sys.stderr)
                if failed >= 5:
                    sys.exit("NSE refused five calls in a row; nothing more was tried. Saved files are kept.")
                time.sleep(5 * failed)
                continue
            rows = [r for r in rows if r["ts"][:4] != str(y)] + got
            time.sleep(a.pause)
        with open(path, "w", newline="", encoding="utf-8") as fh:
            w = csv.DictWriter(fh, fieldnames=["symbol", "ts", "category", "text"])
            w.writeheader()
            w.writerows(sorted(rows, key=lambda r: r["ts"]))
        print(f"[{i}/{len(syms)}] {s}: {len(rows)} filings")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
