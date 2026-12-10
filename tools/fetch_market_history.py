"""Fetch overseas index history and the market event calendar into optionselling/trained/.

    python tools/fetch_market_history.py --raw-dir C:/Users/anand/Downloads/optionselling_training_data/history_raw

Writes, next to nifty_vix_daily.csv:
* global_daily.csv: day (the exchange's own date), spx, ndx, us_vix, nikkei closes, from Yahoo Finance's chart
  endpoint (2008 on). A session still trading today is left out.
* events_history.csv: day, at (IST, HH:MM), category, title, importance, source. Scheduled events only:
  - fed: FOMC policy decisions, from federalreserve.gov (fomccalendars.htm and fomchistoricalYYYY.htm); the
    statement time is 14:00 New York time, converted to IST (after the Indian close: it moves the next open).
    Unscheduled meetings, cancelled meetings and notation votes are left out.
  - rbi: RBI monetary policy decisions, from rbi.org.in press releases (one page per year); the RBI announces each
    policy days ahead, so a notice that names a date gives that date, and within 20 days the last release is the
    decision. The three off-cycle decisions (27 Mar 2020, 22 May 2020, 4 May 2022) are left out: not known ahead.
    Time: 11:00 to Sep 2016, 14:30 for the MPC to 2019, 10:00 from 2020 (all inside the session).
  - budget: Union Budget days (interim ones too), from Wikipedia's table (Union_budget_of_India); 11:00 IST. The next
    Budget is added as expected on 1 February (the day of every regular Budget since 2017) until it is listed.
  - rbi also gets the meetings still to come from the RBI's yearly "Meeting Schedule of the Monetary Policy Committee"
    release (decision on the last meeting day).
  - other: Lok Sabha election results, counting from 08:00 IST (before the open), per Wikipedia's election pages.
All importance 3. Raw pages are kept in --raw-dir; with --offline nothing is downloaded again.
"""
from __future__ import annotations

import argparse
import csv
import datetime as dt
import html
import json
import re
import time
import urllib.error
import urllib.parse
import urllib.request
from http.cookiejar import CookieJar
from pathlib import Path
from zoneinfo import ZoneInfo

UA = "Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/131.0 Safari/537.36"
WIKI_UA = "optionselling-research/1.0 (historical data download)"
OUT = Path(__file__).resolve().parent.parent / "optionselling" / "trained"
IST, NY = ZoneInfo("Asia/Kolkata"), ZoneInfo("America/New_York")
START_YEAR = 2011
INDEXES = {"spx": "^GSPC", "ndx": "^NDX", "us_vix": "^VIX", "nikkei": "^N225"}
RBI_OFF_CYCLE = {"2020-03-27", "2020-05-22", "2022-05-04"}
ELECTIONS = (("2014-05-16", "2014_Indian_general_election"), ("2019-05-23", "2019_Indian_general_election"),
             ("2024-06-04", "2024_Indian_general_election"))
MONTHS = "January|February|March|April|May|June|July|August|September|October|November|December"


def fetch(url, path: Path, offline: bool, ua: str = UA, data: bytes | None = None, opener=None) -> str:
    if offline or (path.exists() and data is None and "fomccalendars" not in path.name and "yahoo" not in path.name):
        return path.read_text(encoding="utf-8", errors="replace")
    req = urllib.request.Request(url, data=data, headers={"User-Agent": ua, "Referer": url})
    with (opener or urllib.request.build_opener()).open(req, timeout=60) as r:
        text = r.read().decode("utf-8", errors="replace")
    path.write_text(text, encoding="utf-8")
    time.sleep(0.7)
    return text


# ---- overseas indexes ---------------------------------------------------------------------------


def global_daily(raw: Path, offline: bool) -> list[dict]:
    end = int(time.time()) + 86400
    by_day: dict[str, dict] = {}
    for name, symbol in INDEXES.items():
        url = (f"https://query1.finance.yahoo.com/v8/finance/chart/{urllib.parse.quote(symbol)}"
               f"?period1=1199145600&period2={end}&interval=1d")
        r = json.loads(fetch(url, raw / f"yahoo_{name}.json", offline))["chart"]["result"][0]
        tz = ZoneInfo(r["meta"]["exchangeTimezoneName"])
        today = dt.datetime.now(tz).date()
        for t, c in zip(r["timestamp"], r["indicators"]["quote"][0]["close"]):
            day = dt.datetime.fromtimestamp(t, tz).date()
            if c is None or day >= today:
                continue
            by_day.setdefault(day.isoformat(), {"day": day.isoformat()})[name] = round(float(c), 4)
    return [by_day[d] for d in sorted(by_day)]


# ---- events -------------------------------------------------------------------------------------


def _fomc_at(day: dt.date) -> tuple[str, str]:
    """The IST day and time of a 14:00 New York statement."""
    local = dt.datetime.combine(day, dt.time(14, 0), NY).astimezone(IST)
    return local.date().isoformat(), local.strftime("%H:%M")


def fomc_days(raw: Path, offline: bool) -> list[dt.date]:
    days: set[dt.date] = set()
    this_year = dt.date.today().year
    for year in range(START_YEAR, this_year - 4):
        try:   # a year moves to its historical page about five years later; until then the current page has it
            s = fetch(f"https://www.federalreserve.gov/monetarypolicy/fomchistorical{year}.htm",
                      raw / f"fed_fomchistorical{year}.htm", offline)
        except (urllib.error.HTTPError, FileNotFoundError):
            continue
        for head in re.findall(r"<h5[^>]*>([^<]*)</h5>", s):
            head = " ".join(head.split())
            if re.search(r"unscheduled|cancel|notation|conference call", head, re.I) or "Meeting" not in head:
                continue
            days.add(_last_day(head.split(" Meeting")[0], year))
    s = fetch("https://www.federalreserve.gov/monetarypolicy/fomccalendars.htm", raw / "fed_fomccalendars.htm", offline)
    for block in re.split(r'panel-heading"><h4><a id="\d+">', s)[1:]:
        year = int(block[:4])
        for mon, rng in re.findall(r'fomc-meeting__month[^>]*><strong>([^<]+)</strong>.*?'
                                   r'fomc-meeting__date[^>]*>([^<]+)<', block, flags=re.S):
            if re.search(r"unscheduled|cancel|notation", rng, re.I):
                continue
            days.add(_last_day(f"{mon} {rng}", year))
    return sorted(d for d in days if d.year >= START_YEAR)


def _last_day(text: str, year: int) -> dt.date:
    """The decision (last) day of 'January 24-25', 'March 13', 'July 31-August 1', 'Jan/Feb 31-1', 'Apr/May 30-1*'."""
    text = text.replace("*", "").strip()
    m = re.fullmatch(rf"({MONTHS}) \d{{1,2}}\s*-\s*({MONTHS}) (\d{{1,2}})", text)
    if m:
        return dt.datetime.strptime(f"{m.group(2)} {m.group(3)} {year}", "%B %d %Y").date()
    m = re.fullmatch(r"([A-Za-z]+)(?:/([A-Za-z]+))? (\d{1,2})(?:\s*-\s*(\d{1,2}))?", text)
    if not m:
        raise ValueError(f"unexpected FOMC heading: {text!r}")
    month = (m.group(2) or m.group(1))[:3]
    return dt.datetime.strptime(f"{month} {m.group(4) or m.group(3)} {year}", "%b %d %Y").date()


def rbi_days(raw: Path, offline: bool) -> list[tuple[dt.date, str]]:
    url = "https://www.rbi.org.in/Scripts/BS_PressReleaseDisplay.aspx"
    opener = urllib.request.build_opener(urllib.request.HTTPCookieProcessor(CookieJar()))
    page = None if offline else fetch(url, raw / "rbi_press_releases.htm", False, opener=opener)
    policy = re.compile(r"(monetary policy (statement|review)|policy review|mid-quarter|mid quarter|resolution of the "
                        r"monetary policy committee|quarter review of monetary policy)", re.I)
    skip = re.compile(r"(minutes|report|governor'?s statement on|statement on developmental|press conference|survey|"
                      r"corrigendum|draft|laf|telecast|meeting of the monetary policy committee)", re.I)
    dated = re.compile(rf"({MONTHS}) (\d{{1,2}}), (\d{{4}})")
    notice = re.compile(r"\b(on|at)\b.*\d{4}\s*$|to be released", re.I)
    cands = []
    for year in range(START_YEAR, dt.date.today().year + 1):
        path = raw / f"rbi_press_releases_{year}.htm"
        if not offline and not (path.exists() and year < dt.date.today().year):
            fields = {k: html.unescape(v) for k, v in
                      re.findall(r'<input type="hidden" name="([^"]+)" id="[^"]*" value="([^"]*)"', page)}
            fields.update({"hdnYear": str(year), "hdnMonth": "0", "__EVENTTARGET": "", "__EVENTARGUMENT": ""})
            btn = re.search(r'<input type="submit" name="([^"]+)" value="([^"]*)" id="btn"', page)
            if btn:
                fields[btn.group(1)] = btn.group(2)
            page = fetch(url, path, False, data=urllib.parse.urlencode(fields).encode(), opener=opener)
        flat = re.sub(r"\s+", " ", path.read_text(encoding="utf-8", errors="replace"))
        day = None
        for m in re.finditer(r"tableheader\"[^>]*><b>([A-Z][a-z]{2} \d{1,2}, \d{4})<|"
                             r"href=['\"]?BS_PressReleaseDisplay\.aspx\?prid=\d+['\"]?>([^<]*)<", flat):
            if m.group(1):
                day = dt.datetime.strptime(m.group(1), "%b %d, %Y").date()
                continue
            title = html.unescape(m.group(2)).strip()
            if not (day and policy.search(title)) or skip.search(title):
                continue
            hit = dated.search(title)
            if hit and notice.search(title):
                when = dt.datetime.strptime(" ".join(hit.groups()), "%B %d %Y").date()
                if when >= day:
                    cands.append((when, title))
                    continue
            cands.append((day, title))
    decisions: list[tuple[dt.date, str]] = []
    for d, t in sorted(cands):
        if decisions and (d - decisions[-1][0]).days <= 20:
            decisions[-1] = (d, t)
        else:
            decisions.append((d, t))
    return [(d, t) for d, t in decisions if d.isoformat() not in RBI_OFF_CYCLE]


def rbi_scheduled(raw: Path, offline: bool) -> list[tuple[dt.date, str]]:
    """MPC meetings the RBI has announced ahead: its yearly "Meeting Schedule of the Monetary Policy Committee"
    release (found in the yearly press release pages), read meeting by meeting; the decision is the last day."""
    out = []
    for path in sorted(raw.glob("rbi_press_releases_*.htm")):
        flat = re.sub(r"\s+", " ", path.read_text(encoding="utf-8", errors="replace"))
        for prid in re.findall(r"prid=['\"]?(\d+)['\"]?>\s*Meeting Schedule of the Monetary Policy Committee", flat):
            page = fetch(f"https://www.rbi.org.in/Scripts/BS_PressReleaseDisplay.aspx?prid={prid}",
                         raw / f"rbi_pr_{prid}.htm", offline)
            text = re.sub(r"\s+", " ", html.unescape(re.sub(r"<[^>]+>", " ", page)))
            i = text.find("Dates of meetings")
            if i < 0:
                continue
            body = text[i:i + 600]
            for m in re.finditer(rf"({MONTHS}) ([\d, and]+?)(?:({MONTHS}) (\d{{1,2}}))?, (\d{{4}})", body):
                month, last = (m.group(3), m.group(4)) if m.group(3) else (m.group(1), re.findall(r"\d+", m.group(2))[-1])
                day = dt.datetime.strptime(f"{month} {last} {m.group(5)}", "%B %d %Y").date()
                out.append((day, f"MPC meeting {m.group(0)} (scheduled)"))
    return sorted(set(out))


def _rbi_time(day: dt.date) -> str:
    return "11:00" if day < dt.date(2016, 10, 1) else "14:30" if day < dt.date(2020, 1, 1) else "10:00"


def budget_days(raw: Path, offline: bool) -> list[tuple[dt.date, str]]:
    s = fetch("https://en.wikipedia.org/w/index.php?title=Union_budget_of_India&action=raw",
              raw / "wiki_Union_budget_of_India.txt", offline, ua=WIKI_UA)
    out = []
    for link, label, day in re.findall(rf"\|\[\[(\d{{4}}[^|\]]*budget of India)\|([^\]]+)\]\][^\n]*\n\|\s*(\d{{1,2}} "
                                       rf"(?:{MONTHS}) \d{{4}})", s):
        d = dt.datetime.strptime(day, "%d %B %Y").date()
        if d.year >= START_YEAR:
            kind = "Interim Union Budget" if "Interim" in link else "Union Budget"
            out.append((d, f"{kind} {label.strip()}"))
    return out


def election_days(raw: Path, offline: bool) -> list[tuple[dt.date, str]]:
    out = []
    for day, page in ELECTIONS:
        s = fetch(f"https://en.wikipedia.org/w/index.php?title={page}&action=raw", raw / f"wiki_{page}.txt", offline,
                  ua=WIKI_UA)
        d = dt.date.fromisoformat(day)
        if f"{d.day} {d:%B}" not in s and f"{d:%B} {d.day}" not in s:
            raise ValueError(f"{page}: the result day {day} is not on the page any more; check it")
        out.append((d, f"Lok Sabha election results ({d.year})"))
    return out


def events(raw: Path, offline: bool) -> list[dict]:
    rows = []
    for d in fomc_days(raw, offline):
        day, at = _fomc_at(d)
        rows.append({"day": day, "at": at, "category": "fed", "title": f"FOMC decision ({d:%d %b %Y} New York)",
                     "importance": 3, "source": "federalreserve.gov"})
    decided = rbi_days(raw, offline)
    for d, t in decided:
        rows.append({"day": d.isoformat(), "at": _rbi_time(d), "category": "rbi", "title": f"RBI policy: {t[:90]}",
                     "importance": 3, "source": "rbi.org.in press releases"})
    last_decided = max(d for d, _ in decided)
    for d, t in rbi_scheduled(raw, offline):          # meetings still to come, as the RBI scheduled them
        if d > last_decided:
            rows.append({"day": d.isoformat(), "at": _rbi_time(d), "category": "rbi", "title": f"RBI policy: {t}",
                         "importance": 3, "source": "rbi.org.in MPC meeting schedule"})
    budgets = budget_days(raw, offline)
    for d, t in budgets:
        rows.append({"day": d.isoformat(), "at": "11:00", "category": "budget", "title": t, "importance": 3,
                     "source": "wikipedia Union_budget_of_India"})
    # The next Budget before its date is notified: every regular Budget since 2017 came on 1 February.
    nxt = dt.date(dt.date.today().year + (dt.date.today() >= dt.date(dt.date.today().year, 2, 1)), 2, 1)
    if all(d != nxt for d, _ in budgets):
        rows.append({"day": nxt.isoformat(), "at": "11:00", "category": "budget",
                     "title": f"Union Budget {nxt.year}-{(nxt.year + 1) % 100:02d} (expected: 1 February, not yet notified)",
                     "importance": 3, "source": "convention: every regular Budget on 1 February since 2017"})
    for d, t in election_days(raw, offline):
        rows.append({"day": d.isoformat(), "at": "08:00", "category": "other", "title": t, "importance": 3,
                     "source": "wikipedia general election pages"})
    return sorted(rows, key=lambda r: (r["day"], r["category"]))


def write(path: Path, rows: list[dict], fields) -> None:
    with open(path, "w", newline="", encoding="utf-8") as fh:
        w = csv.DictWriter(fh, fields, lineterminator="\n")
        w.writeheader()
        w.writerows(rows)


def main() -> None:
    ap = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    ap.add_argument("--raw-dir", required=True, help="where the downloaded pages are kept")
    ap.add_argument("--out-dir", default=str(OUT))
    ap.add_argument("--offline", action="store_true", help="use the pages already in --raw-dir")
    args = ap.parse_args()
    raw, out = Path(args.raw_dir), Path(args.out_dir)
    raw.mkdir(parents=True, exist_ok=True)
    g = global_daily(raw, args.offline)
    write(out / "global_daily.csv", g, ("day", "spx", "ndx", "us_vix", "nikkei"))
    print(f"global_daily.csv: {len(g)} days, {g[0]['day']} to {g[-1]['day']}")
    ev = events(raw, args.offline)
    write(out / "events_history.csv", ev, ("day", "at", "category", "title", "importance", "source"))
    by = {}
    for e in ev:
        by.setdefault(e["category"], []).append(e["day"])
    for cat, days in by.items():
        print(f"events_history.csv: {cat:<7} {len(days):>4} events, {min(days)} to {max(days)}")


if __name__ == "__main__":
    main()
