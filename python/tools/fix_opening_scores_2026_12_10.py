"""One-off repair of the opening-model scores of 10 Dec 2026 (run once on each copy of the desk database).

Batches 2 and 3 were scored at 09:11, before the open, from yesterday's closes: their scores are removed.
Batch 4 was scored at 09:15:17, when about half the chain had not traded yet: it is scored again from its
own stored prints, now skipping the ones that equal the previous close.

    python tools/fix_opening_scores_2026_12_10.py path/to/desk.db
"""
from __future__ import annotations

import sqlite3
import sys
from datetime import date, datetime

from optionselling.opening_auto import AUTO_MC, batch_runs, clear_score, score_batch

OPEN = "2026-12-10T09:15:00"
EARLY = (2, 3)
LATE = 4


def main(db: str) -> None:
    conn = sqlite3.connect(db)
    found = {r[0]: r[1:] for r in conn.execute(
        "SELECT batch_id, open_time, scored_at, score_source FROM opening_batches WHERE open_time = ?", (OPEN,))}
    for batch_id in EARLY:
        if batch_id in found and found[batch_id][1] is not None and found[batch_id][1] < "2026-12-10T09:15:00":
            print(f"batch {batch_id}: scored at {found[batch_id][1]}, before the open -> removed "
                  f"{clear_score(conn, batch_id)} daily error rows")
        else:
            print(f"batch {batch_id}: nothing to remove ({found.get(batch_id)})")
    if LATE in found and found[LATE][1] is not None:
        prints: dict[date, dict[str, float]] = {}
        source = found[LATE][2]
        for run in batch_runs(conn, LATE):
            got = dict(conn.execute("SELECT contract, actual FROM opening_predictions WHERE run_id = ? AND actual IS NOT NULL",
                                    (run["run_id"],)))
            prints[date.fromisoformat(run["expiry"])] = got
        before = sum(len(v) for v in prints.values())
        result = score_batch(conn, LATE, prints, source, datetime.fromisoformat(found[LATE][1]), n_mc=AUTO_MC)
        print(f"batch {LATE}: {before} stored prints -> {result['summary'].get('scored', 0)} that really traded; "
              f"daily errors rewritten")
    for row in conn.execute("SELECT batch_id, expiry, contracts, ROUND(mae_model, 2), ROUND(mae_prev_close, 2), in_band "
                            "FROM opening_scores WHERE open_date = '2026-12-10' ORDER BY expiry"):
        print("  ", row)
    conn.close()


if __name__ == "__main__":
    main(sys.argv[1])
