// Profile 5's two books of the intraday model on the Algo page and in the report: same-day trades in "Intraday model",
// what it holds past the day in "Multi-day (daily signals)", each trade named by its hold. Needs a desk whose database
// has trades in p5i, p5d and p5s, and a stand-in at PAGE_URL (README.md). SHOTS=folder takes pictures.
"use strict";
const { open, run } = require("./page.js");
const assert = require("assert");
const URL_ = process.env.PAGE_URL || "http://127.0.0.1:8801/";
const SHOTS = process.env.SHOTS;
const NAME = "Profile 5 · Multi-day (daily signals)";
const algo = async (w, h) => {
  const p = await open(URL_, { w, h, page: "algo" });
  await p.until("window.deskApp && window.deskShowPage", "the desk to load");
  await p.js(`deskSetArea("fno"); deskShowPage("algo")`);
  await p.until(`document.querySelector('#algo-live-tabs [data-sim="p5d"]')`, "the books");
  return p;
};
const pick = (p, id) => p.js(`document.querySelector('#algo-live-tabs [data-sim="${id}"]').click(); await new Promise((r)=>setTimeout(r,300));
  return { name: document.querySelector("#ab-name").textContent, rules: document.querySelector("#ab-rules").textContent, open: [...document.querySelectorAll("#algo-basket .apos-name")].map((x)=>x.innerText.replace(/\\s+/g," ")),
    closed: [...document.querySelectorAll("#algo-live-closed .aclosed-row, #algo-live-older .aclosed-row")].map((x)=>x.textContent.replace(/\\s+/g," ")), said: [...document.querySelectorAll("#algo-live-decisions li")].map((x)=>x.textContent), wide: document.documentElement.scrollWidth-innerWidth }`);
const report = async (id, w, h) => {
  const p = await open(`${URL_}algo-report?sim=${id}`, { w, h, market: "live" });
  await p.until(`document.querySelectorAll("#trades .trow").length`, "the trades");
  return p;
};
const rows = (p) => p.js(`return [...document.querySelectorAll("#trades .trow:not(.tgroup) .tmain .s")].map((x)=>x.textContent)`);
// each trade, also those that share a row with a repeat (its words start with which entry it is)
const holds = async (p) => (await rows(p)).map((x) => x.split(" · ").find((w) => /hold|Intraday|Condor/.test(w)));
const quiet = (p) => { const e = p.errors.filter((x) => !/EventSource/.test(x)); assert.ok(!e.length, e.join()); p.close(); };

run([
  ["the Algo page: Intraday holds same-day trades only, the others are in their own book", async () => {
    for (const [w, h] of [[1280, 900], [390, 844]]) {
      const p = await algo(w, h);
      const day = await pick(p, "p5i");
      assert.equal(day.name, "Profile 5 · Intraday model");
      assert.ok(!day.open.length && day.closed.length && day.closed.every((x) => / Intraday ·|Intraday ·/.test(x)), JSON.stringify(day));
      assert.match(day.rules, /out the same day/);
      const held = await pick(p, "p5d");
      assert.equal(held.name, NAME);
      assert.ok(held.open.length === 2 && held.open.every((x) => /Multi-day hold/.test(x)), JSON.stringify(held));
      assert.ok(held.closed.length === 1 && /Next-day hold/.test(held.closed[0]), JSON.stringify(held.closed));
      assert.ok(held.said.length && held.said.every((x) => /Daily signal: /.test(x)), held.said.join());
      const naked = await pick(p, "p5s");
      assert.ok(naked.open.some((x) => /Multi-day hold/.test(x)) && !naked.open.some((x) => /Intraday/.test(x)), naked.open.join());
      assert.ok(held.wide <= 0, `${held.wide} px too wide`);
      await pick(p, "p5d");
      if (SHOTS) await p.shot(`${SHOTS}/algo-${w}.png`, w < 500 ? 1500 : 1300);
      quiet(p);
    }
  }],
  ["the report: each trade by its hold, and the filters go by it", async () => {
    const p = await report("p5d", 390, 844);
    assert.deepEqual((await holds(p)).sort(), ["Multi-day hold", "Multi-day hold", "Next-day hold"]);
    const only = (f) => p.js(`document.querySelector('[data-f="${f}"]').click(); return document.querySelectorAll("#trades .trow:not(.tgroup)").length`);
    assert.deepEqual([await only("intraday"), await only("btst"), await only("multiday"), await only("all")], [0, 1, 2, 3]);
    assert.match(await p.js(`return document.querySelector("#setup").textContent`), /At 15:20 the daily rules/);
    if (SHOTS) await p.shot(`${SHOTS}/report-390.png`, 1800);
    quiet(p);
    const d = await report("p5i", 1280, 900);
    assert.ok((await holds(d)).every((x) => x === "Intraday"));
    assert.match(await d.js(`return document.querySelector("#setup").textContent`), /15:15 the same day/);
    quiet(d);
  }],
]);
