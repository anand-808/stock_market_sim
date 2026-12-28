// The same trade taken again while the first is open: one row on the Algo page and in the full report, every entry a tap
// away, and the result with and without the repeats. PAGE_URL: a stand-in before a desk with no broker.
"use strict";
const { open, run, sleep } = require("./page.js");
const URL = process.env.PAGE_URL || "http://127.0.0.1:8801/";
const ok = (c, m) => { if (!c) throw new Error(m || "not so"); };
const set = (b) => fetch(URL + "__test", { method: "POST", body: JSON.stringify(b) });
const PHONE = { w: 390, h: 844 }, PC = { w: 1240, h: 900 };
const now = Math.floor(Date.now() / 1000), SAME = "short_straddle -1CE,-1PE 2026-12-29 held";
const trade = (id, nth, first, o) => Object.assign({ id, piece: "multiday", style: "multiday", name: "short straddle", side: 0, lots: 2, entry_ts: now - 9000 + id, legs: [], risk: 2500, margin: 1e5,
  pred: 0.4, pnl_stop: -2500, pnl_target: 5000, expiry: "2026-12-29", last_ts: now + 9000, mark: 100 * id, status: "open", same: SAME, first, nth }, o);
const other = trade(9, 1, 9, { name: "short strangle", same: "short_strangle -1CE,-1PE 2026-12-29 held", mark: -40 });
const shut = (id, nth, net, o) => trade(id, nth, 4, Object.assign({ status: "closed", exit_ts: now, net, r: 1, reason: "target", same: SAME + "x" }, o));
const book = { id: "p5m", profile: 5, name: "Profile 5 · Multi-day model", rules: "", capital: 250000, net: 1200, open_pnl: 560, today: 1200, trades: 3, open: 4, won: 66.7, dd: -300,
  positions: [trade(1, 1, 1), trade(2, 2, 1), trade(3, 3, 1), other], closed: [shut(6, 3, 700), shut(5, 2, -300), shut(4, 1, 800)], decisions: [],
  repeats: { first: { trades: 3, closed: 1, won: 1, lots: 2, net: 800, open: 2, open_pnl: 60 }, again: { trades: 4, closed: 2, won: 1, lots: 4, net: 400, open: 2, open_pnl: 500 } } };
const plain = { ...book, id: "p1", name: "Profile 1", positions: [trade(1, 1, 1)], closed: [], repeats: undefined };

async function algo(o) {
  const real = await (await fetch(URL + "data/algo")).json();
  await set({ reset: true, routes: { "/data/algo": { ...real, live: { sims: [plain, book], status: { state: "running" }, models: {} } } } });
  const p = await open(URL, Object.assign({ page: "algo" }, o));
  await p.until("window.deskShowPage && window.deskAlgo", "scripts"); await p.js(`deskSetArea("fno"); deskShowPage("algo")`);
  await p.until(`document.querySelector("#algo-live-tabs [data-sim=p5m]")`, "the books"); await p.js(`document.querySelector("#algo-live-tabs [data-sim=p5m]").click()`);
  return p;
}
const text = (p, sel) => p.js(`return document.querySelector(${JSON.stringify(sel)}).innerText`);

run([PC, PHONE].flatMap((size) => [
  [`${size.w}: repeats are one row, every entry is in it, and it stays open on new prices`, async () => {
    const p = await algo(size);
    ok((await p.js(`return document.querySelectorAll("#algo-basket > .apos").length`)) === 2, "two rows for four open trades");
    const g = await text(p, "#algo-basket > .apos-group");
    ok(/3 entries/.test(g) && /\+₹600/.test(g) && /from \+₹100 to \+₹300/.test(g) && /6 lots in all/.test(g), g);
    ok((await text(p, "#ab-open-n")) === "· 4", "the count is of trades");
    await p.js(`document.querySelector("#algo-basket .apos-group > details > summary").click(); document.querySelector("#algo-live-closed .aclosed-group > summary").click()`); await sleep(100);
    const all = await text(p, "#algo-basket > .apos-group");
    ok((await p.js(`return document.querySelectorAll("#algo-basket .apos-group .apos").length`)) === 3 && /first entry/.test(all) && /repeat, entry 3/.test(all), all);
    await p.js("deskAlgo.redraw()"); await sleep(100);
    ok(await p.js(`return document.querySelector("#algo-basket .apos-group > details").open && document.querySelector("#algo-live-closed .aclosed-group").open`), "still open after a redraw");
    const c = await text(p, "#algo-live-closed");
    ok(/3 entries/.test(c) && /2 of 3 won/.test(c) && /\+₹1,200/.test(c) && /3 closed, 2 won/.test(c) && /Repeat, entry 2/.test(c), c);
    const wide = await p.js("return [document.documentElement.scrollWidth, innerWidth]"); ok(wide[0] <= wide[1], "nothing runs off the side: " + wide);
    const t = await p.js(`const e=document.querySelector("#ab-repeats .table-wrap"); return [e.scrollWidth, e.clientWidth]`); ok(t[0] <= t[1], "the table fits: " + t);
    ok(!p.errors.length, p.errors.join()); p.close();
  }],
  [`${size.w}: the result with and without repeats, and none for a book without them`, async () => {
    const p = await algo(size), t = await text(p, "#ab-repeats");
    ok(/All[\s\S]*7 trades, 4 open at \+₹560[\s\S]*\+₹1,200[\s\S]*\+₹200[\s\S]*67%/.test(t), t);
    ok(/First entries[\s\S]*3 trades[\s\S]*\+₹800[\s\S]*\+₹400[\s\S]*100%[\s\S]*Repeats[\s\S]*4 trades[\s\S]*\+₹400[\s\S]*\+₹100[\s\S]*50%/.test(t) && /takes them all/.test(t), t);
    await p.js(`document.querySelector("#algo-live-tabs [data-sim=p1]").click()`); await sleep(100);
    ok(await p.js(`return document.getElementById("ab-repeats").hidden && !document.querySelector("#algo-basket .apos-group")`), "nothing about repeats on a book without them");
    p.close();
  }],
  [`${size.w}: the full report groups them too, and shows first entries or repeats alone`, async () => {
    const p = await open(URL, size);
    const d = (id, nth, o) => Object.assign({ id, piece: "multiday", style: "multiday", kind: "strategy", name: "short straddle", side: 0, status: "closed", day: "2026-12-22", entry: `2026-12-22 1${id}:00`, exit: `2026-12-23 1${id}:00`,
      out_by: "2026-12-29 15:27", expiry: "2026-12-29", lots: 2, legs: [], net: 100 * id, mark: 100 * id, r: 1, reason: "target", same: SAME, first: 1, nth }, o);
    const rep = { id: "p5m", name: "Profile 5 · Multi-day model", profile: 5, summary: "", rules: "", pieces: ["multiday"], capital: 250000, today: "2026-12-28", sessions: ["2026-12-22"], events: {}, decisions: {},
      trades: [d(1, 1), d(2, 2), d(3, 3, { status: "open", exit: null }), d(4, 1, { same: "other", first: 4 })], books: [{ id: "p5m", name: "Profile 5" }] };
    await set({ reset: true, routes: { "/data/algo/report?sim=p5m": rep, "/data/algo/report": rep } });
    await p.w.loadURL(URL + "algo_report.html?sim=p5m"); await p.until(`typeof reportDraw === "function"`, "the page"); await p.js(`reportDraw(${JSON.stringify(rep)})`);
    ok((await p.js(`return document.querySelectorAll("#trades > details").length`)) === 2, "two rows for four trades");
    const g = await text(p, "#trades > .tgroup > summary"); ok(/3 entries/.test(g) && /1 open/.test(g) && /\+₹600/.test(g) && /2 of 2 won/.test(g), g);
    const t = await text(p, "#repeats"); ok(/4 trades, 1 open at \+₹300[\s\S]*\+₹700[\s\S]*First entries[\s\S]*2 trades[\s\S]*\+₹500[\s\S]*Repeats[\s\S]*2 trades[\s\S]*\+₹200/.test(t), t);
    const only = async (f) => { await p.js(`document.querySelector("#filt [data-f=${f}]").click()`); return text(p, "#tradeshead"); };
    ok(/\+₹500 · 2/.test(await only("first")), "first entries"); ok(/\+₹500 · 2/.test(await only("again")), "repeats");
    ok((await p.js(`return document.querySelectorAll("#eqsvg path[stroke='var(--mut)']").length`)) === 1 && !(await p.js(`return document.getElementById("eqkey").hidden`)), "a second line for the first entries");
    const off = await p.js(`document.querySelector("#filt [data-f=all]").click(); const e=document.querySelector("#trades > .tgroup"); e.open=true; const r=e.getBoundingClientRect().right; return [...e.querySelectorAll(".tnet")].filter((x)=>x.getBoundingClientRect().right>r+1).length`);
    ok(off === 0, "the figures stay inside"); const wide = await p.js("return [document.documentElement.scrollWidth, innerWidth]"); ok(wide[0] <= wide[1], "" + wide);
    p.close();
  }],
]));
