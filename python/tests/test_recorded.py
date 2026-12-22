"""The Python side of the recorders' files (optionselling/recorded.py), on files of the layout the Rust jobs write."""
import gzip
import re
import sqlite3
from pathlib import Path

import pytest

from optionselling import recorded

SRC = Path(__file__).resolve().parents[2] / "rust" / "crates" / "recorder" / "src"


def schema(name):
    return re.search(r'pub const SCHEMA: &str = "(.*?)";', (SRC / name).read_text(), re.S)[1]


@pytest.fixture
def folder(tmp_path):
    c = sqlite3.connect(tmp_path / "predictions.db")
    c.executescript(schema("predlog.rs"))
    for day, status, err in (("2026-12-21", "scored", -0.7), ("2026-12-22", "open", None)):
        c.execute("INSERT INTO predictions (day, made_at, model, instrument, ref, target, kind, value, error, extra, status) "
                  "VALUES (?, ?, 'gap', 'NIFTY', ?, 'gap_pct', 'number', 0.3, ?, '{\"vix\": 13.5}', ?)", (day, day, day, err, status))
    c.commit()
    c = sqlite3.connect(tmp_path / "recorder.db")
    c.executescript(schema("db.rs"))
    c.execute("INSERT INTO flow_days (day, symbol, source, atm_iv, made_at) VALUES ('2026-12-21', 'TCS', 'nse', 0.21, 'x')")
    c.commit()
    (tmp_path / "quotes").mkdir()
    head = re.search(r'pub const HEADER: &str = "(.*?)";', (SRC / "quotes.rs").read_text())[1]
    with gzip.open(tmp_path / "quotes" / "quotes-2026-12-21.csv.gz", "wt") as f:
        f.write(f"{head}\n09:15,M&M,2026-12-29,3000,CE,3001.5,20,19.6,20.4,1000,500,1000,2000\n09:15,M&M,2026-12-29,3000,PE,3001.5,20,,,,,,\n")
    return tmp_path


def test_reads_the_log_and_its_inputs(folder):
    p = recorded.predictions(folder, model="gap")
    assert list(p["error"]) == [-0.7] and recorded.inputs(p)["vix"].tolist() == [13.5]
    assert len(recorded.predictions(folder, scored=False)) == 2
    with pytest.raises(ValueError):
        recorded.predictions(folder, colour="red")


def test_reads_the_recorders_files(folder):
    assert recorded.table(folder, "flow_days", "TCS")["atm_iv"].tolist() == [0.21]
    q = recorded.quotes(folder, "2026-12-21")
    assert str(q["time"][0]) == "2026-12-21 09:15:00" and q["bid"].isna().tolist() == [False, True]
    with pytest.raises(FileNotFoundError):
        recorded.table(folder / "elsewhere", "flow_days")


def test_writes_only_predictions_the_desk_will_take(tmp_path):
    good = {"day": "2026-12-21", "made_at": "2026-12-21T16:30:00+05:30", "model": "stock_day", "instrument": "TCS", "target": "up_chance",
            "kind": "chance", "value": 0.6, "level": 1.0, "sessions": 1, "lo": float("nan")}
    assert recorded.log(tmp_path / "p.jsonl", [good]) == 1 and '"lo": null' in (tmp_path / "p.jsonl").read_text()
    for bad in ({**good, "value": 60}, {**good, "model": ""}, {**good, "kind": "class"}):
        with pytest.raises(ValueError):
            recorded.log(tmp_path / "p.jsonl", [bad])
