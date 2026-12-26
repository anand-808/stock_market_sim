// Two things every page has: the index drop-down in the top bar, and light or dark from Settings.
"use strict";
const { open, run, sleep } = require("./page.js");
const assert = require("assert");
const URL_ = process.env.PAGE_URL || "http://127.0.0.1:8801/";
const steer = (p) => fetch(URL_ + "__test", { method: "POST", body: JSON.stringify(Object.assign({ reset: true }, p)) });
const ALL = ["Nifty", "Bank Nifty", "Sensex", "Fin Nifty", "Midcap Select"];
const labels = (p) => p.js(`return [...document.querySelectorAll(".top select.desk-select option")].map((o)=>o.textContent)`);
const ready = (p) => p.until("window.deskShowPage && window.deskAreas && document.querySelector('.desk-switch')", "the page");
const pick = (p, t) => p.js(`document.querySelector('[data-theme-pick=${t}]').click()`);
const bg = (p) => p.js(`return getComputedStyle(document.body).backgroundColor`);
const SIZES = [["computer", { w: 1240, h: 900 }], ["phone", { w: 390, h: 844 }]];

run([
  ...SIZES.map(([name, size]) => [`${name}: the index switch is a drop-down of all five, and picking one opens it`, async () => {
    await steer();
    const p = await open(URL_, size); await ready(p);
    assert.deepEqual(await labels(p), ALL);
    for (const page of ["market", "strategies", "algo", "opening", "charts", "models", "today", "settings"]) {
      await p.js(`deskShowPage("${page}")`); await sleep(120);
      const r = await p.js(`const e=document.querySelector(".desk-select").getBoundingClientRect(); return [e.left, e.right, e.height, innerWidth]`);
      assert.ok(r[2] >= 38 && r[0] >= 0 && r[1] <= r[3], `${page}: ${r}`);
    }
    await p.js(`const s=document.querySelector(".desk-select"); s.value="midcpnifty"; s.dispatchEvent(new Event("change"))`).catch(() => {});
    await sleep(600); await ready(p);
    await p.until(`window.DESK.key==="midcpnifty" && document.querySelector(".desk-select").value==="midcpnifty"`, "Midcap Select");
    assert.deepEqual(await labels(p), ALL);
    p.close();
  }]),
  ["the first load, before the server has listed the indices, already shows all five in the drop-down", async () => {
    await steer({ routes: { "/data/underlying": {} } });
    const p = await open(URL_, SIZES[1][1]); await ready(p);
    await p.js(`localStorage.removeItem("desk-indices"); location.reload()`).catch(() => {});
    await sleep(500); await ready(p);
    assert.deepEqual(await labels(p), ALL);
    assert.equal(await p.js(`return document.querySelectorAll(".top .desk-switch button").length`), 0);
    p.close();
  }],
  ["Next 50 is off the desk: an old cookie and an old list open Nifty, with no Next 50 in the drop-down", async () => {
    await steer();
    const p = await open(URL_, SIZES[0][1]); await ready(p);
    await p.js(`localStorage.setItem("desk-indices", JSON.stringify(["nifty","banknifty","niftynxt50"])); document.cookie="desk_index=niftynxt50; path=/"; location.reload()`).catch(() => {});
    await sleep(500); await ready(p);
    assert.equal(await p.js(`return window.DESK.key`), "nifty");
    assert.ok(!(await labels(p)).includes("Next 50"));
    const u = await p.js(`return (await (await fetch("/data/underlying")).json())`);
    assert.ok(!u.desks.some((d) => d.key === "niftynxt50") && u.search_only[0].symbol === "NIFTYNXT50" && u.search_only[0].lot === 25);
    p.close();
  }],
  ["light, dark and same as device: one tap, every page, and kept after a reload", async () => {
    await steer();
    const p = await open(URL_, SIZES[0][1]); await ready(p);
    await p.js(`deskShowPage("settings")`);
    const on = () => p.js(`return [...document.querySelectorAll('#theme [aria-pressed=true]')].map((b)=>b.innerText.trim()).join()`);
    const top = await p.js(`return document.getElementById("theme").getBoundingClientRect().bottom`);
    assert.ok(top < 400, `the choice is at the top of Settings: ${top}`);
    assert.equal(await on(), "Light");
    const light = await bg(p);
    await pick(p, "dark");
    assert.equal(await on(), "Dark");
    const dark = await bg(p);
    assert.ok(light === "rgb(245, 246, 248)" && dark === "rgb(15, 15, 16)", light + dark);
    assert.equal(await p.js(`return document.querySelector('meta[name="theme-color"]').content`), "#0f0f10");
    await p.js(`location.reload()`).catch(() => {}); await sleep(500); await ready(p);
    assert.deepEqual([await bg(p), await on()], [dark, "Dark"]);
    // set before anything is drawn, not by the page's scripts at the end
    assert.ok(await p.js(`const h=await (await fetch("/")).text(); return h.indexOf('getItem("desk-theme")') > 0 && h.indexOf('getItem("desk-theme")') < h.indexOf("<body")`));
    await pick(p, "auto");
    assert.equal(await on(), "Same as device");
    assert.ok(/Follows this device/.test(await p.js(`return document.getElementById("theme-note").innerText`)));
    assert.equal(await p.js(`return document.documentElement.dataset.theme || ""`), "");
    p.close();
  }],
  ["the price chart changes its colours with the page", async () => {
    await steer();
    const p = await open(URL_, SIZES[0][1]); await ready(p);
    await p.js(`deskShowPage("charts")`); await p.until(`document.querySelectorAll("#chart-main canvas").length`, "the chart"); await sleep(1500);
    // how many of the chart's own pixels (text, lines) are bright: few on white, most on black
    const bright = () => p.js(`let n=0, all=0; for (const c of document.querySelectorAll("#chart-main canvas")) { if (!c.width||!c.height) continue; const d=c.getContext("2d").getImageData(0,0,c.width,c.height).data;
      for (let i=0;i<d.length;i+=4) if (d[i+3]>150) { all++; if (d[i]>225&&d[i+1]>225&&d[i+2]>225) n++; } } return [n, all]`);
    const a = await bright(); await pick(p, "dark"); await sleep(400); const b = await bright();
    assert.ok(a[1] > 100 && b[1] > 100, `something is drawn: ${a} ${b}`);
    assert.ok(a[0] / a[1] > 0.3 && b[0] / b[1] < 0.1, `light grid on white, dark grid on black: ${a} ${b}`);
    p.close();
  }],
]);
