"""run_chart_filter_check: the desk's chart weights split per seed, and the 5-day block bootstrap."""
import sys
from pathlib import Path

import numpy as np

sys.path.insert(0, str(Path(__file__).resolve().parents[1] / "tools"))
import run_chart_filter_check as cfc  # noqa: E402


def test_npz_seeds_splits_every_seed():
    seeds = cfc.npz_seeds(cfc.NPZ["nifty"])
    assert len(seeds) == 5
    assert all("gru__weight_ih_l0" in s and "head__bias" in s for s in seeds)


def test_block_bootstrap_flat_and_losing():
    days = [str(np.datetime64("2025-01-01") + i) for i in range(250)]
    flat = cfc.block_bootstrap([{"day": d, "net": 10.0} for d in days], runs=200)
    assert flat["fall_5"] == 0 and flat["lose_share"] == 0
    bad = cfc.block_bootstrap([{"day": d, "net": -10.0} for d in days], runs=200)
    assert bad["fall_5"] < 0 and bad["lose_share"] == 1
