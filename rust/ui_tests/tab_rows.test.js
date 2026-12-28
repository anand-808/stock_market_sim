// The rows of tabs that scroll sideways, on a phone and by touch, while prices redraw the page: the payoff's row of
// positions in the simulator (many positions, long names), the expiries of the option chain and of Strategies, and the
// stock algo's books. Needs a desk with an empty simulator and a stand-in at PAGE_URL (README.md). SHOTS=folder takes pictures.
"use strict";
const { open, run, sleep } = require("./page.js");
const assert = require("assert");
const URL_ = process.env.PAGE_URL || "http://127.0.0.1:8801/";
const steer = (p) => fetch(URL_ + "__test", { method: "POST", body: JSON.stringify(p) }).then((r) => r.json());
const lab = (p) => fetch(URL_ + "data/simlab", { method: "POST", headers: { "content-type": "application/json", origin: URL_.slice(0, -1) }, body: JSON.stringify(p) }).then((r) => r.json());
const LIVE = { ms: 120, base: 24004, by: 6 };
const PICK = "#simlab-curve-pick", ROW = `document.querySelector("${PICK}").parentElement`;
const SIZES = [[375, 667], [402, 874], [430, 932]];
let ids = [];

// a page that answers to fingers
const phone = async (w, h, page, theme) => {
  const p = await open(URL_, { w, h, page, theme: theme || "dark", screen: true });
  const d = p.w.webContents.debugger;
  d.attach("1.3");
  await d.sendCommand("Emulation.setTouchEmulationEnabled", { enabled: true, maxTouchPoints: 5 });
  await d.sendCommand("Emulation.setScrollbarsHidden", { hidden: true });
  const touch = (type, at) => d.sendCommand("Input.dispatchTouchEvent", { type, touchPoints: at ? [{ x: at.x, y: at.y, id: 1, force: 1, radiusX: 5, radiusY: 5 }] : [] });
  // a finger that stays down `ms` while the prices go on, on what is at that place
  p.tap = async (at, ms) => { await touch("touchStart", at); await sleep(ms || 60); await touch("touchEnd"); await sleep(150); };
  p.swipe = async (at, dx, dy) => { const n = 14; await touch("touchStart", at); for (let i = 1; i <= n; i++) { await sleep(20); await touch("touchMove", { x: at.x + (dx * i) / n, y: at.y + ((dy || 0) * i) / n }); } await sleep(120); await touch("touchEnd"); await sleep(150); };
  p.mid = (sel) => p.js(`const r=document.querySelector(${JSON.stringify(sel)}).getBoundingClientRect(); return { x: r.left+r.width/2, y: r.top+r.height/2, left: r.left, right: r.right }`);
  p.row = () => p.js(`const row=${ROW}, b=row.getBoundingClientRect(), seg=row.firstElementChild.getBoundingClientRect(), last=row.querySelector("button:last-child").getBoundingClientRect(); const all=row.querySelector('[data-curve="all"]'), a=all.getBoundingClientRect(), hit=document.elementFromPoint(a.left+a.width/2, a.top+a.height/2);
    return { at: row.scrollLeft, max: row.scrollWidth-row.clientWidth, left: b.left, right: b.right, border: seg.right-last.right, all: hit===all||all.contains(hit), allIn: a.left>=b.left-1&&a.right<=b.right+1, on: row.querySelector('[aria-selected="true"]').dataset.curve, page: document.documentElement.scrollWidth-innerWidth }`);
  p.count = (sel) => p.js(`const b=document.querySelector(${JSON.stringify(sel)}); window.__n=0; window.__o=new MutationObserver((m)=>{ window.__n+=m.filter((x)=>[...x.addedNodes,...x.removedNodes].some((n)=>n.className!=="press-ripple")).length; }); window.__o.observe(b,{childList:true,subtree:true});`);
  p.counted = () => p.js(`return window.__n`);
  return p;
};
const sim = async (w, h, theme) => {
  const p = await phone(w, h, "simulation", theme);
  await p.until("window.deskApp && deskApp.ui.data && window.deskPayoff", "the desk to load");
  await p.js(`deskSetArea("fno"); deskShowPage("simulation")`);
  await p.until(`document.querySelectorAll("${PICK} button").length > ${ids.length}`, "the row of positions");
  await p.js(`${ROW}.scrollIntoView({block:"center"})`);
  await sleep(200);
  return p;
};
const quiet = (p) => { const e = p.errors.filter((x) => !/EventSource/.test(x)); assert.ok(!e.length, e.join()); p.close(); };

run([
  ["set up: seven positions, some with long names", async () => {
    await steer({ reset: true });
    const e = (await fetch(URL_ + "data/view", { method: "POST", headers: { "content-type": "application/json", origin: URL_.slice(0, -1) }, body: "{}" }).then((r) => r.json())).expiry;
    assert.ok(!(await lab({ action: "state" })).positions.length, "start with an empty simulator");
    let s;
    for (const [i, title] of ["Double plateau", "Sell NIFTY 5 Jan 27 25,000 CE and buy 25,400 CE", "Short strangle", "Iron condor, one week out", "Buy NIFTY 5 Jan 27 24,100 CE", "Calendar", "Sell NIFTY 29 Dec 26 23,600 PE"].entries()) {
      s = await lab({ action: "execute", holding: "multiday", title, source_mode: "synthetic", live_mode: false, unit_multiple: 65, sl_gd: -90000, target_gd: 90000, trailing_sl: false,
        legs: [{ kind: "U", side: i % 2 ? "inverse" : "direct", strike: 24000 + i * 50, expiry: e, units: 1 }] });
    }
    ids = s.positions.map((p) => p.trade_id);
    assert.equal(ids.length, 7);
    await steer({ sim_live: LIVE });
  }],
  ["the row scrolls by finger to its last tab and back while prices come in, and its buttons are never replaced", async () => {
    for (const [w, h] of SIZES) {
      const p = await sim(w, h);
      await p.count(PICK);
      const a = await p.row(), y = (await p.mid(PICK)).y;
      assert.ok(a.max > 300 && a.at === 0 && a.page <= 0, JSON.stringify(a));
      assert.ok(a.border >= 0 && a.border < 6, `${w}: the frame goes round all the tabs: ${a.border}`);
      let r = a;
      for (let i = 0; i < 12 && r.at < r.max - 1; i++) { await p.swipe({ x: w - 50, y }, -(w - 100)); const n = await p.row(); assert.ok(n.at > r.at, `${w}: moved on from ${r.at}`); r = n; assert.ok(r.all && r.allIn, `${w}: all positions at hand at ${r.at}`); }
      assert.ok(r.at >= r.max - 1, `${w}: at the end ${JSON.stringify(r)}`);
      await sleep(600);
      assert.equal((await p.row()).at, r.at, "it stays there through the prices");
      for (let i = 0; i < 12 && r.at > 0; i++) { await p.swipe({ x: 130, y }, w - 150); const n = await p.row(); assert.ok(n.at < r.at, `${w}: moved back from ${r.at}`); r = n; }
      assert.equal(r.at, 0);
      assert.equal(await p.counted(), 0, `${w}: nothing in the row is replaced by a price`);
      quiet(p);
    }
  }],
  ["a slow tap picks a tab, brings it into view, and all positions can be picked from anywhere", async () => {
    for (const [w, h] of SIZES) {
      const p = await sim(w, h);
      for (const i of [1, 6, 3, 0, 5]) {
        const sel = `${PICK} [data-curve="${ids[i]}"]`;
        await p.js(`const row=${ROW}, t=document.querySelector(${JSON.stringify(sel)}), pin=row.querySelector('[data-curve="all"]').offsetWidth; row.scrollLeft = t.offsetLeft - row.clientWidth + 34;`);
        await sleep(100);
        const t = await p.mid(sel), r0 = await p.row();
        await p.tap({ x: Math.min(t.left + 12, r0.right - 8), y: t.y }, 450);
        const r = await p.row(), n = await p.mid(sel), pin = (await p.mid(`${PICK} [data-curve="all"]`)).right;
        assert.equal(r.on, ids[i], `${w}: ${ids[i]} is picked`);
        assert.ok(n.left >= pin - 1 && (n.right <= r.right + 1 || n.right - n.left > r.right - pin - 6), `${w}: ${ids[i]} is in view: ${JSON.stringify([n, pin, r.right])}`);
        assert.ok(r.all && r.allIn);
        await p.tap(await p.mid(`${PICK} [data-curve="all"]`), 450);
        assert.equal((await p.row()).on, "all", `${w}: back to all positions from ${ids[i]}`);
      }
      quiet(p);
    }
  }],
  ["prices never make the page jump under the finger, and a finger on the big chart scrolls the page or moves the marker", async () => {
    for (const [w, h] of [[390, 844], ...SIZES]) {
      const p = await sim(w, h);
      const tall = await p.js(`const s=new Set(); for (let i=0;i<40;i++) { await new Promise((r)=>setTimeout(r,60)); s.add(document.getElementById("simlab-positions").offsetHeight); } return [...s]`);
      assert.equal(tall.length, 1, `${w}: the baskets keep their height: ${tall}`);
      const st = () => p.js(`return { y: scrollY, read: document.getElementById("simlab-drag-read").textContent, back: !document.getElementById("simlab-drag-back").hidden }`);
      await p.js(`document.querySelector("#simlab-chart svg").scrollIntoView({block:"center"})`); await sleep(200);
      const c = await p.mid("#simlab-chart svg"), a = await st();
      await p.swipe(c, 0, 160); await sleep(500);
      const b = await st();
      assert.ok(b.y < a.y - 80, `${w}: the page scrolls from the chart: ${a.y} to ${b.y}`);
      assert.ok(!b.back, "and the marker stays on the price of now");
      const c2 = await p.mid("#simlab-chart svg");
      await p.swipe(c2, 90, 0);
      const d = await st();
      assert.ok(d.back && Math.abs(d.y - b.y) < 2, `${w}: sideways moves the marker: ${JSON.stringify([b, d])}`);
      await p.tap({ x: c2.x - 60, y: c2.y });
      assert.notEqual((await st()).read.split("(")[0], d.read.split("(")[0], "a tap puts it there");
      quiet(p);
    }
  }],
  ["a new position joins the row without moving it, and the chosen one leaving goes back to all", async () => {
    const p = await sim(390, 844);
    await p.js(`${ROW}.scrollLeft = 200`);
    const e = (await lab({ action: "state" })).positions[0].legs[0].expiry;
    const s = await lab({ action: "execute", holding: "multiday", title: "Eighth", source_mode: "synthetic", live_mode: false, unit_multiple: 65, sl_gd: -90000, target_gd: 90000, trailing_sl: false, legs: [{ kind: "L", side: "direct", strike: 23900, expiry: e, units: 1 }] });
    const id = s.positions.map((x) => x.trade_id).find((x) => !ids.includes(x)), sel = `${PICK} [data-curve="${id}"]`;
    await p.until(`document.querySelector('${sel}')`, "the new tab");
    assert.equal((await p.row()).at, 200);
    await p.js(`document.querySelector('${sel}').click()`);
    assert.equal((await p.row()).on, id);
    await lab({ action: "exit_position", trade_id: id });
    await p.until(`!document.querySelector('${sel}')`, "the closed one to leave");
    assert.equal((await p.row()).on, "all");
    quiet(p);
  }],
  ["the expiries of the chain and of Strategies keep their buttons and their place through a refresh", async () => {
    await steer({ reset: true });
    for (const [page, box] of [["chain", "chain-expiries"], ["strategies", "strategy-expiries"]]) {
      const p = await phone(390, 844, page);
      await p.until(`document.querySelectorAll("#${box} button").length > 1`, box);
      await p.count("#" + box);
      const at = await p.js(`const row=document.getElementById("${box}").parentElement; row.scrollLeft = 60; const at = row.scrollLeft; for (let i=0;i<3;i++) { deskApp.refresh("none"); await new Promise((r)=>setTimeout(r,500)); } return [at, row.scrollLeft]`);
      assert.equal(at[0], at[1]);
      assert.equal(await p.counted(), 0, box);
      quiet(p);
    }
  }],
  ["no row of tabs on a phone is cut off without a way to scroll to it", async () => {
    for (const w of [375, 402]) {
      const p = await phone(w, 800, "today");
      await p.until("window.deskApp && deskApp.ui.data", "the desk");
      const bad = await p.js(`const out = []; for (const area of ["fno","stocks"]) { deskSetArea(area); const pages=[...new Set([...document.querySelectorAll("[data-page]")].map((x)=>x.dataset.page))];
        for (const name of pages) { deskShowPage(name); await new Promise((r)=>setTimeout(r,250));
          for (const s of document.querySelectorAll('.seg, [role="tablist"]')) { if (!s.getClientRects().length) continue; const r=s.getBoundingClientRect(), last=s.lastElementChild; if (!last) continue; const l=last.getBoundingClientRect();
            let e=s, scrolls=false; while (e && e!==document.body) { if (/auto|scroll/.test(getComputedStyle(e).overflowX) && e.scrollWidth > e.clientWidth) scrolls=true; e=e.parentElement; }
            if (!scrolls && (l.right > innerWidth + 1 || l.right > r.right + 1)) out.push([area, name, s.id || s.className, Math.round(l.right), Math.round(r.right)].join(" ")); } } } return [...new Set(out)];`);
      assert.equal(bad.join("; "), "", `at ${w}: ${bad.join("; ")}`);
      p.close();
    }
  }],
  ["pictures", async () => {
    if (!process.env.SHOTS) return;
    await steer({ reset: true, sim_live: LIVE });
    const p = await sim(402, 874);
    await p.js(`document.querySelector('${PICK} [data-curve="${ids[1]}"]').click(); document.getElementById("simlab-chart").closest(".card").scrollIntoView({block:"center"})`);
    await sleep(300); await p.shot(process.env.SHOTS + "/1-picked.png");
    await p.swipe({ x: 360, y: (await p.mid(PICK)).y }, -260); await p.swipe({ x: 360, y: (await p.mid(PICK)).y }, -260);
    await p.shot(process.env.SHOTS + "/2-scrolled.png");
    await p.tap(await p.mid(`${PICK} [data-curve="all"]`), 300);
    await p.shot(process.env.SHOTS + "/3-all-again.png");
    p.close();
  }],
]);
