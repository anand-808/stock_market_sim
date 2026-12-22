// The opening prices page: the answer first, nothing to fill in, and two buttons: Fetch again (until 9:15) and Score
// again (which saves nothing).
"use strict";
const { open, run } = require("./page.js");
const assert = require("assert");
const URL_ = process.env.PAGE_URL || "http://127.0.0.1:8801/";
const steer = (p) => fetch(URL_ + "__test", { method: "POST", body: JSON.stringify(p) }).then((r) => r.json());

const page = async (mode, o) => {
  await steer({ reset: true, opening: mode });
  const p = await open(URL_, o);
  await p.until("window.deskShowPage");
  await p.js(`deskShowPage("opening")`);
  await p.until(`!document.getElementById("op-auto").hidden`, "the answer");
  p.text = (id) => p.js(`return document.getElementById("${id}").innerText`);
  p.off = (id) => p.js(`return document.getElementById("${id}").disabled`);
  p.shown = (id) => p.js(`return document.getElementById("${id}").getClientRects().length > 0`);
  return p;
};

run([
  ["before the open: the answer, both prices, and nothing to type", async () => {
    const p = await page("ran");
    assert.equal(await p.text("op-say"), "Nifty is set to open 45 points higher");
    assert.ok((await p.text("op-auto")).includes("Ran at 9:10"));
    assert.ok(/25,200 call/.test(await p.text("op-key")) && /likely/.test(await p.text("op-key")));
    assert.equal(await p.js(`return document.querySelectorAll('[data-page="opening"] input').length`), 0);
    p.close();
  }],
  ["before 9:15: Fetch again takes the new price, Score again waits", async () => {
    const p = await page("ran");
    assert.deepEqual([await p.off("op-fetch"), await p.off("op-again")], [false, true]);
    assert.ok(/after 9:15/.test(await p.text("op-again-why")));
    await p.js(`document.getElementById("op-fetch").click()`);
    await p.until(`!document.getElementById("op-act-say").hidden`, "the fetch");
    assert.equal(await p.text("op-act-say"), "Fetched at 9:13. The pre-open price is 24.0 points higher than before, and this is today's forecast now.");
    assert.equal(await p.text("op-say"), "Nifty is set to open 69 points higher");
    assert.ok((await p.text("op-auto")).includes("Fetched at 9:13"));
    p.close();
  }],
  ["at 9:15 Fetch again goes off by itself, and says why", async () => {
    const p = await page("closing");
    assert.equal(await p.off("op-fetch"), false);
    await p.until(`document.getElementById("op-fetch").disabled`, "the cutoff", 6000);
    assert.ok(/Closed at 9:15/.test(await p.text("op-fetch-why")));
    p.close();
  }],
  ["after the open: Score again shows a new score and saves nothing", async () => {
    const p = await page("scored");
    assert.deepEqual([await p.off("op-fetch"), await p.off("op-again")], [true, false]);
    const past = [await p.text("op-past-say"), await p.js(`return document.getElementById("op-scores").innerHTML`)];
    for (let i = 0; i < 3; i++) {
      await p.js(`document.getElementById("op-again").click()`);
      await p.until(`!document.getElementById("op-act-say").hidden && !document.getElementById("op-again").disabled`, "the score");
    }
    assert.ok(/^Scored again: [\d.]+% off\. The saved score stays [\d.]+% off\.$/.test(await p.text("op-act-say")), await p.text("op-act-say"));
    assert.ok(/Scored again at 10:32/.test(await p.text("op-key")), await p.text("op-key"));
    assert.deepEqual([await p.text("op-past-say"), await p.js(`return document.getElementById("op-scores").innerHTML`)], past);
    const sent = (await fetch(URL_ + "__test").then((r) => r.json())).sent.map((x) => x.action);
    assert.ok(sent.filter((x) => x === "rescore").length === 3 && !sent.includes("score") && !sent.includes("predict"), sent.join());
    p.close();
  }],
  ["after the open: how close it was, and the next run", async () => {
    const p = await page("scored");
    assert.ok(/How close it was/.test(await p.text("op-key")) && /opened at/.test(await p.text("op-key")));
    assert.ok(/next at 9:10 on/.test(await p.text("op-why")), await p.text("op-why"));
    assert.ok(/Over 8 opens/.test(await p.text("op-past-say")));
    assert.equal(await p.js(`return document.querySelectorAll("#op-table .op-row").length`), 12);
    await p.js(`document.getElementById("op-more").click()`);
    assert.equal(await p.js(`return document.querySelectorAll("#op-table .op-row").length`), 34);
    await p.js(`document.querySelectorAll("#op-expiries button")[1].click()`);
    assert.equal(await p.js(`return document.querySelector("#op-expiries [aria-selected=true]").innerText`), "5 Jan");
    await p.js(`document.querySelectorAll("#op-runs .op-run")[2].click()`);
    await p.until(`document.getElementById("op-for").innerText.includes("earlier run")`, "an earlier run");
    p.close();
  }],
  ["the run failed before the open: the reason, and Fetch again works", async () => {
    const p = await page("failed");
    assert.ok(/did not run/i.test(await p.text("op-auto")) && /no pre-open price/.test(await p.text("op-fail")));
    await p.js(`document.getElementById("op-fetch").click()`);
    await p.until(`document.getElementById("op-auto").innerText.includes("Fetched at")`, "the fetch");
    assert.equal(await p.shown("op-fail"), false);
    p.close();
  }],
  ["the run failed and the market has opened: no fetch, and why", async () => {
    const p = await page("late");
    assert.ok(/would not be a forecast/.test(await p.text("op-fetch-why")));
    assert.equal(await p.off("op-fetch"), true);
    p.close();
  }],
  ["the first day, and a phone where nothing runs off the side", async () => {
    let p = await page("first");
    assert.equal(await p.text("op-say"), "No forecast yet");
    assert.ok(/needs the live broker/.test(await p.text("op-why")));
    p.close();
    p = await page("scored", { w: 360, h: 780, theme: "dark" });
    assert.equal(await p.js(`return [...document.querySelectorAll('.page-on *')].filter(e=>e.getClientRects().length && !e.closest(".table-wrap") && e.getBoundingClientRect().right>innerWidth+1).length`), 0);
    p.close();
  }],
]);
