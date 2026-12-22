// The opening prices page: the answer first, nothing to fill in, one retry only when the automatic run failed.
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
    assert.equal(await p.shown("op-retry"), false);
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
  ["the run failed before the open: the reason and one retry, which works", async () => {
    const p = await page("failed");
    assert.ok(/did not run/i.test(await p.text("op-auto")) && /no pre-open price/.test(await p.text("op-fail")));
    await p.js(`document.getElementById("op-retry").click()`);
    await p.until(`document.getElementById("op-auto").innerText.includes("Ran at")`, "the retry");
    assert.equal(await p.shown("op-fail"), false);
    p.close();
  }],
  ["the run failed and the market has opened: no retry, and why", async () => {
    const p = await page("late");
    assert.ok(/would not be a forecast/.test(await p.text("op-fail")));
    assert.equal(await p.shown("op-retry"), false);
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
