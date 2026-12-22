"""The list of screens shoot.sh takes, split over three runs."""
import json
import os
import sys

page, out, work = sys.argv[1:4]
base = f"file://{page}#"
os.makedirs(out, exist_ok=True)
PAGES = {"today": "today?area=fno", "breakouts": "breakouts?open=PERSISTENT", "calls": "calls?x=1", "trades": "trades?x=1",
         "market": "market?x=1", "algo": "algo?x=1", "models": "models?left=1&area=fno", "model": "models?open=volatility&area=fno"}
jobs = []
for theme in ("light", "dark"):
    for size, w in (("desktop", 1360), ("phone", 390)):
        for k, v in PAGES.items():
            job = {"url": f"{base}{v}&shot=1&theme={theme}", "w": w, "out": f"{out}/{k}-{size}-{theme}.png", "max": 4000}
            if k == "model" and size == "desktop":
                job["h"] = 1180
            jobs.append(job)
for k in ("today", "calls", "trades", "market", "algo"):
    jobs.append({"url": f"{base}{PAGES[k]}&shot=1&theme=light&state=empty", "w": 390, "out": f"{out}/{k}-phone-first-day.png", "max": 4000})
for i in range(3):
    json.dump(jobs[i::3], open(f"{work}/jobs{i}.json", "w"))
