"""Makes model_data.js for the design pages from the model facts on feature/model-benchmarks.

    git show origin/feature/model-benchmarks:python/optionselling/trained/models.json > /tmp/models.json
    git show origin/feature/model-benchmarks:python/optionselling/trained/model_facts.json > /tmp/facts.json
    python design/phase4/build_model_data.py /tmp/models.json /tmp/facts.json
"""
import json
import pathlib
import sys

models = json.load(open(sys.argv[1]))["models"]
facts = json.load(open(sys.argv[2]))["models"]
INDICES = ["NIFTY", "BANKNIFTY", "SENSEX", "FINNIFTY", "MIDCPNIFTY", "NIFTYNXT50"]
out = []
for m in models:
    f = facts[m["key"]]
    n = f.get("NIFTY", {})
    bench = next((b for b in m.get("benchmarks", []) if b.get("main")), None)
    checks = {}
    for ix in INDICES:
        last = (f.get(ix, {}).get("benchmarks", {}).get(bench["id"], {}) or {}).get("last") if bench else None
        if last:
            checks[ix] = {k: last.get(k) for k in ("value", "middle", "line", "floor", "state", "from", "to", "results", "path")}
    out.append({
        "key": m["key"], "name": m["name"], "group": m["group"], "question": m["question"], "plain": m["plain"],
        "built": m["architecture"], "used_in": m["used_in"], "off_why": m.get("off_why"), "used": n.get("used"),
        "says_where": m.get("says_where"),
        "learned": {k: n.get(k) for k in ("at", "from", "to", "rows")} | {
            "word": m["training"].get("row_word"), "how": m["training"].get("how"), "none": m["training"].get("none")},
        "scores": n.get("scores", []),
        "bench": {k: bench.get(k) for k in ("label", "help", "unit")} if bench else None, "checks": checks,
    })
path = pathlib.Path(__file__).with_name("model_data.js")
path.write_text("// made by build_model_data.py from feature/model-benchmarks; real figures, checked on past data\n"
                "window.MODELS = " + json.dumps(out, ensure_ascii=False) + ";\n", encoding="utf-8")
print(path, len(out))
