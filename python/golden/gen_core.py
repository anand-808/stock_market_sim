"""Golden data for the core crate: Python random and numpy default_rng sequences, rounding and sums."""
import json
import random
import sys
from pathlib import Path
import numpy as np

out = {}
for seed in (0, 1, 7, 42, 12345, 2**40 + 3):
    r = random.Random(seed)
    seq = {"random": [r.random() for _ in range(5)], "gauss": [r.gauss(0.5, 2.0) for _ in range(5)],
           "uniform": [r.uniform(-1, 3) for _ in range(3)], "randint": [r.randint(0, 375) for _ in range(6)],
           "choice": [r.choice([1, 2, 3, 5, 8, 13, 21]) for _ in range(6)], "normalvariate": [r.normalvariate(1, 2) for _ in range(3)],
           "big_randint": [r.randint(0, 2**40) for _ in range(3)]}
    out[f"py_{seed}"] = seq
    g = np.random.default_rng(seed)
    nseq = {"random": [float(x) for x in g.random(5)], "standard_normal": [float(x) for x in g.standard_normal(2000)],
            "uniform": [float(g.uniform(-1, 1)) for _ in range(4)], "integers": [int(g.integers(1, 40)) for _ in range(9)],
            "choice": [int(x) for x in g.choice(np.arange(17), size=11)], "normal": [float(g.normal(3.0, 0.5)) for _ in range(3)],
            "big_integers": [int(g.integers(0, 2**40)) for _ in range(3)]}
    out[f"np_{seed}"] = nseq
rng = np.random.default_rng(3)
arrs = []
for n in [1, 3, 7, 8, 9, 15, 16, 17, 127, 128, 129, 300, 1001, 5000]:
    a = rng.standard_normal(n) * 10.0 ** rng.integers(-3, 6, n)
    arrs.append({"a": [float(x) for x in a], "np_sum": float(np.sum(a)), "py_sum": sum(float(x) for x in a),
                 "mean": float(np.mean(a)), "median": float(np.median(a)), "std": float(np.std(a)), "std1": float(np.std(a, ddof=1)) if n > 1 else None,
                 "q": [float(np.quantile(a, q)) for q in (0.05, 0.1, 0.5, 0.9, 0.95, 1/3)]})
out["arrays"] = arrs
rounds = []
for _ in range(3000):
    x = float(rng.standard_normal() * 10.0 ** rng.integers(-3, 6))
    nd = int(rng.integers(0, 5))
    rounds.append([x, nd, round(x, nd)])
for x in [0.125, 0.375, 2.675, 1.005, 2.5, -0.125, 0.5, 1.5, 2.345, 1e15 + 0.5]:
    for nd in range(4):
        rounds.append([x, nd, round(x, nd)])
out["rounds"] = rounds
Path(sys.argv[1]).write_text(json.dumps(out))
