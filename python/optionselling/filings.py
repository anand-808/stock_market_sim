"""Company filings turned into tags by plain rules (no language model): results, order wins, management changes,
regulator actions, block deals and a few more.

Two uses, and neither opens or enlarges a trade:
  * inputs for the stock forecaster (`features`), kept only if they add on unseen years;
  * a risk-only flag (`risk`): a regulator action, a default or an auditor or top management exit on a heavyweight
    tightens stops or skips entries, the way news.py treats a bad headline.

A filing counts from the moment it reached the exchange: one that came after 15:30 belongs to the next session.
tools/fetch_filings.py downloads the history (symbol, ts, category, text) into filings/<symbol>.csv.
"""
from __future__ import annotations

import re
from pathlib import Path

import numpy as np
import pandas as pd

# first match wins, so the more specific tags come first
RULES: tuple[tuple[str, str], ...] = (
    ("default", r"\bdefault(s|ed)?\b(?! risk)|insolvency|\bcirp\b|\bnclt\b.*(admit|petition)|debt restructuring"),
    ("regulator", r"\bsebi\b.*(order|notice|penalt|show cause)|show[- ]cause|penalt(y|ies)|\busfda\b.*(warning|form 483|observation|import alert)"
                  r"|warning letter|form 483|enforcement directorate|\braid\b|search and seizure|\bcbi\b|tax demand|demand (order|notice)"
                  r"|(gst|income tax|customs).*(order|notice|demand)|action(s)? (initiated|taken) or orders? passed|fraud"),
    ("auditor", r"(resignation|cessation|change).*(statutory )?auditor|auditor.*resign"),
    ("rating", r"credit rating|rating (action|rationale|reaffirm|upgrad|downgrad)|\b(crisil|icra|care ratings|india ratings)\b"),
    ("results", r"(financial|quarterly|audited|unaudited|un-audited).*results?|results? for the (quarter|year|period)|limited review report"),
    ("results_date", r"board meeting.*(intimation|results|consider)|intimation of board meeting|prior intimation"),
    ("order_win", r"(bag(s|ged)?|secur(es|ed)|receiv(es|ed|ing|ipt)( of)?|win(s)?|won|award(s|ed)?( of)?).{0,60}\b(order|orders|contract|contracts|project|letter of (award|intent|acceptance)|loa|loi)\b"
                  r"|\b(order|contract)s? (win|received|bagged|awarded)"),
    ("management", r"(resignation|resigned|appointment|cessation|retirement|re-appointment|change)\b.{0,80}"
                   r"(director|\bceo\b|\bcfo\b|\bmd\b|chief|chairman|key managerial|\bkmp\b|company secretary|management)|change in (management|directorate)"),
    ("block_deal", r"block deal|bulk deal|(sale|sell|purchase|acquisition|offload).{0,60}(stake|shares).{0,60}(promoter|open market)|offer for sale|\bofs\b"
                   r"|regulation (7|10|29|31)\b.*(sast|takeover|insider)|substantial acquisition"),
    ("pledge", r"pledge|encumbrance"),
    ("deal", r"merger|amalgamation|demerger|scheme of arrangement|acqui(re|res|red|sition)|joint venture|divest|slump sale"),
    ("fund_raise", r"\bqip\b|qualified institution|preferential (issue|allotment)|rights issue|fund rais|raising of funds|issue of (ncd|debentures|bonds|securities)"),
    ("payout", r"dividend|buy ?back|bonus (issue|shares)|stock split|sub-?division"),
)
TAGS = tuple(t for t, _ in RULES)
_RX = [(t, re.compile(rx, re.I | re.S)) for t, rx in RULES]
BAD = ("default", "regulator", "auditor")          # tags that alone cut risk
TOP_EXIT = re.compile(r"(resign|cessation|step(s|ped)? down).{0,120}(\bceo\b|\bcfo\b|managing director|chief (executive|financial)|chairman)", re.I | re.S)
CLOSE = pd.Timedelta(hours=15, minutes=30)


def tag(text: str, category: str = "") -> str:
    """The filing's tag, or 'other'. The exchange's own category line is read together with the text."""
    s = f"{category} | {text}"
    for t, rx in _RX:
        if rx.search(s):
            return t
    return "other"


def risk(text: str, category: str = "") -> bool:
    """True when the filing alone should cut risk on the stock."""
    s = f"{category} | {text}"
    return tag(text, category) in BAD or bool(TOP_EXIT.search(s))


def session_of(ts: pd.Series, sessions: pd.DatetimeIndex) -> np.ndarray:
    """The first session whose close can know each filing (NaT after the last one)."""
    ts = pd.to_datetime(ts)
    due = np.where(ts - ts.dt.normalize() <= CLOSE, ts.dt.normalize(), ts.dt.normalize() + pd.Timedelta(days=1))
    at = sessions.searchsorted(pd.DatetimeIndex(due), side="left")
    out = np.full(len(ts), np.datetime64("NaT", "ns"), dtype="datetime64[ns]")
    ok = at < len(sessions)
    out[ok] = sessions.to_numpy().astype("datetime64[ns]")[at[ok]]
    return out


def load(folder: Path) -> pd.DataFrame:
    frames = [pd.read_csv(f, parse_dates=["ts"]).assign(symbol=lambda d: d["symbol"].astype(str)) for f in sorted(Path(folder).glob("*.csv"))]
    if not frames:
        return pd.DataFrame(columns=["symbol", "ts", "category", "text", "tag"])
    d = pd.concat(frames, ignore_index=True).drop_duplicates(["symbol", "ts", "text"])
    d["tag"] = [tag(str(t), str(c)) for t, c in zip(d["text"], d["category"].fillna(""))]
    return d


def features(p: pd.DataFrame, filed: pd.DataFrame) -> pd.DataFrame:
    """Per row of the stock panel (day, symbol): how many filings of each tag were known in the last 5 sessions, and
    whether one that cuts risk was. Columns f_fil_<tag> and f_fil_risk, aligned with `p`."""
    sessions = pd.DatetimeIndex(np.sort(p["day"].unique()))
    d = filed.copy()
    d["day"] = session_of(d["ts"], sessions)
    d = d[d["day"].notna()]
    if "tag" not in d:
        d["tag"] = [tag(str(t), str(c)) for t, c in zip(d["text"], d["category"].fillna(""))]
    d["risk"] = [risk(str(t), str(c)) for t, c in zip(d["text"], d["category"].fillna(""))]
    out = pd.DataFrame(0.0, index=p.index, columns=[f"f_fil_{t}" for t in TAGS] + ["f_fil_risk"], dtype=np.float32)
    n = d.groupby(["symbol", "day", "tag"]).size().unstack(fill_value=0).reindex(columns=list(TAGS), fill_value=0)
    n["risk"] = d.groupby(["symbol", "day"])["risk"].any().astype(int)
    for sym, g in p.groupby("symbol"):
        if sym not in n.index.get_level_values(0):
            continue
        x = n.loc[sym].reindex(sessions, fill_value=0).rolling(5, min_periods=1).sum()
        x["risk"] = x["risk"].clip(upper=1)
        out.loc[g.index] = x.reindex(g["day"]).to_numpy(np.float32)
    return out
