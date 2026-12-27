// The map of what moves the index, on Today: the sums on the page, a tap, the full list, other indices, the market closed,
// old prices, a phone and a computer. The prices are closes: NSE's of 9 and 10 Dec 2026, and for Sensex BSE's of 23 and 24 Dec. See README.md.
"use strict";
const fs = require("fs"), path = require("path");
const { open, run, sleep } = require("./page.js");
const URL = process.env.PAGE_URL || "http://127.0.0.1:8801/", SHOTS = process.env.SHOTS;
const set = (p) => fetch(URL + "__test", { method: "POST", body: JSON.stringify(p) });
const ok = (x, what) => { if (!x) throw new Error(what); };
const PHONE = { w: 390, h: 844, page: "today" }, PC = { w: 1440, h: 1000, page: "today" };

// the server's answer (rust/crates/app/src/index_map.rs) for one day's closes
const csv = (f) => fs.readFileSync(path.join(__dirname, f), "utf8").trim().split("\n").slice(1).map((l) => l.split(","));
const px = {};
for (const [d, s, c] of [...csv("../crates/app/tests/index_map_closes.csv"), ...csv("../crates/app/tests/index_map_bse_closes.csv")]) (px[d] = px[d] || {})[s] = Number(c);
const SECTOR = Object.fromEntries(csv("../../python/optionselling/trained/stocks/sectors.csv"));
const tenth = (x) => Math.round(x * 10) / 10 || 0;
function answer(key, label, extra) {
  const bse = key === "sensex", day = bse ? "2026-12-24" : "2026-12-10", list_day = bse ? "2026-12-24" : "2026-11-30";
  const [a, b] = [px[bse ? "2026-12-23" : "2026-12-09"], px[day]], then = Object.fromEntries(csv("../../python/optionselling/trained/stocks/index_weight_closes.csv").filter((r) => r[0] === list_day).map((r) => [r[1], Number(r[2])]));
  const raw = csv("../../python/optionselling/trained/stocks/index_weights.csv").filter((r) => r[0] === list_day && r[1] === key).map((r) => [r[2], (Number(r[3]) * a[r[2]]) / then[r[2]]]), all = raw.reduce((t, r) => t + r[1], 0);
  const stocks = raw.map(([s, w]) => ({ symbol: s, sector: SECTOR[s] || null, weight: (w / all) * 100, pct: (b[s] / a[s] - 1) * 100, points: tenth(a[key] * (w / all) * (b[s] / a[s] - 1)), last: b[s] })).sort((x, y) => y.weight - x.weight);
  const side = (f) => tenth(stocks.filter(f).reduce((t, s) => t + s.points, 0)), up = side((s) => s.points > 0), down = side((s) => s.points < 0), change = b[key] - a[key];
  return Object.assign({ ready: true, index: key, label, at: `${day}T11:42:03+05:30`, open: true, every: 5, list_day, exchange: bse ? "BSE" : "NSE", from_nse: [], last: b[key], change, pct: (change / a[key]) * 100, up, down, rest: tenth(change - up - down), missing: [], stocks }, extra);
}
const NIFTY = answer("nifty", "Nifty"), BANK = answer("banknifty", "Bank Nifty"), SENSEX = answer("sensex", "Sensex"), FIN = answer("finnifty", "Fin Nifty"), MID = answer("midcpnifty", "Midcap Select");

async function page(o, v) {
  await set({ reset: true, routes: { "/data/index_map": v } });
  const p = await open(URL, o);
  await p.js(`window.deskSetArea("fno"); window.deskShowPage("today")`);
  await p.until(`document.querySelector("#ix-card .h2")`, "the card");
  await sleep(300);
  return p;
}
const text = (p, sel) => p.js(`const e=document.querySelector(${JSON.stringify(sel)}); return e ? e.innerText : ""`);
const num = (s) => Number(String(s).replace("−", "-").replace(/[^\d.-]/g, ""));
const shot = async (p, name) => { if (SHOTS) await p.shot(path.join(SHOTS, name + ".png")); };
const clean = async (p) => { const t = await text(p, "#ix-card"); ok(!/undefined|NaN|null|Infinity/.test(t), t); return t; };

// nothing of the card is cut, no box leaves the map and no two boxes lie on each other
const layout = (p) => p.js(`const c=document.getElementById("ix-card"),bad=[],R=(e)=>e.getBoundingClientRect(),k=R(c);
  for(const e of c.querySelectorAll(".ix-l>*,.ix-row>*,.note,.link,.h2")){const r=R(e);if(r.width&&(r.left<k.left-1||r.right>k.right+1||e.scrollWidth>e.clientWidth+1&&getComputedStyle(e).display!=="inline"))bad.push(e.className+":"+e.innerText.slice(0,30));}
  const m=c.querySelector(".ix-map");if(m){const f=R(m),b=[...m.children].map(R);b.forEach((r,i)=>{if(r.left<f.left-1||r.right>f.right+1||r.top<f.top-1||r.bottom>f.bottom+1)bad.push("box out "+i);b.slice(i+1).forEach((q,j)=>{if(Math.min(r.right,q.right)-Math.max(r.left,q.left)>1&&Math.min(r.bottom,q.bottom)-Math.max(r.top,q.top)>1)bad.push("boxes "+i+" "+j)})});
    for(const e of m.querySelectorAll("span")){const s=R(e),r=R(e.parentNode);if(s.width>r.width||s.height>r.height)bad.push("name out: "+e.innerText)}
    const area=b.reduce((t,r)=>t+r.width*r.height,0)/(f.width*f.height);if(Math.abs(area-1)>0.02)bad.push("area "+area)}
  if(document.documentElement.scrollWidth>innerWidth)bad.push("page too wide");return bad`);
const tidy = async (p, what) => { const bad = await layout(p); ok(!bad.length, `${what}: ${bad.join(" | ")}`); };

run([
  ["the computer shows all 50 and every sum is right", async () => {
    const p = await page(PC, NIFTY); await clean(p); await tidy(p, "computer"); await shot(p, "pc-nifty");
    const r = await p.js(`const q=(s)=>[...document.querySelectorAll("#ix-card "+s)].map((e)=>e.innerText); return {boxes:document.querySelectorAll(".ix-map [data-sym]").length, tug:q(".ix-tug b"), rows:q(".ix-side .ix-row > :last-child"), more:q(".ix-side .ix-more b"), foot:q(".ix-foot")[0], blank:[...document.querySelectorAll(".ix-map button")].filter((e)=>!e.innerText.trim()).map((e)=>e.dataset.sym+" "+e.offsetWidth+"x"+e.offsetHeight)}`);
    ok(r.boxes === 50 && !r.blank.length, `${r.boxes} boxes, no name on ${r.blank}`);
    const [dn, up] = r.tug.map(num);
    ok(Math.abs(r.rows.slice(0, 4).map(num).reduce((a, b) => a + b, num(r.more[0])) - dn) < 0.05 && Math.abs(r.rows.slice(4).map(num).reduce((a, b) => a + b, num(r.more[1])) - up) < 0.05, JSON.stringify(r));
    ok(r.foot.includes("Nifty is −243.9 points") && r.foot.includes(`add up to −${Math.abs(tenth(dn + up)).toFixed(1)}`), r.foot);
    ok(!p.errors.length, p.errors.join()); p.close();
  }],
  ["the phone shows the 14 biggest and one box for the rest; a tap tells a stock's numbers", async () => {
    const p = await page(PHONE, NIFTY); await clean(p); await tidy(p, "phone"); await shot(p, "ph-nifty");
    const pts = await p.js(`return [...document.querySelectorAll(".ix-map button")].map((e)=>[e.dataset.sym||"others", e.innerText])`);
    ok(pts.length === 15 && /^36 others/.test(pts[14][1]), JSON.stringify(pts));
    ok(Math.abs(NIFTY.stocks.slice(14).reduce((t, s) => t + s.points, 0) - num(pts[14][1].split("\n")[1])) < 0.05, pts[14][1]);
    await p.js(`document.querySelector('.ix-map [data-sym=HDFCBANK]').click()`); await sleep(100);
    const h = NIFTY.stocks.find((s) => s.symbol === "HDFCBANK"), t = await text(p, ".ix-one");
    ok(t.includes(h.weight.toFixed(2)) && t.includes(Math.abs(h.points).toFixed(1)) && t.includes("Banks"), t); await tidy(p, "phone, open"); await shot(p, "ph-tap");
    // a new reading keeps it open
    await set({ routes: { "/data/index_map": Object.assign({}, NIFTY, { at: "2026-12-10T11:42:08+05:30", every: 1 }) } }); await sleep(5600);
    ok(/HDFCBANK/.test(await text(p, ".ix-one")), "still open after the next reading");
    await p.js(`document.querySelector('.ix-one [data-act=chain]').click()`); await sleep(300);
    ok((await p.js(`return document.getElementById("app").dataset.current`)) === "stock", "its option chain opens"); p.close();
  }],
  ["the full list adds up to the index, on a phone and a computer", async () => {
    for (const o of [PHONE, PC]) {
      const p = await page(o, NIFTY); await p.js(`document.querySelector("#ix-card .link").click()`); await sleep(100); await clean(p); await tidy(p, "list");
      const rows = (await p.js(`return [...document.querySelectorAll(".ix-list .ix-row:not(.ix-top) > :last-child")].map((e)=>e.innerText)`)).map(num);
      ok(rows.length === 50 && Math.abs(rows.reduce((a, b) => a + b, 0) - num(await text(p, ".ix-sum b:last-child"))) < 0.05, "the list's sum"); if (o === PHONE) await shot(p, "ph-list");
      await p.js(`document.querySelector(".ix-list [data-sym=INFY]").click()`); ok(/INFY/.test(await text(p, ".ix-one")), "a row opens it on the map"); p.close();
    }
  }],
  ["Bank Nifty in dark, a tablet, and an index with no weights", async () => {
    for (const [o, name] of [[PHONE, "ph-bank"], [PC, "pc-bank"], [{ w: 820, h: 1100, page: "today" }, "tablet-bank"]]) {
      const p = await page(Object.assign({}, o, { theme: "dark" }), BANK); ok(/Bank Nifty/.test(await clean(p)), "its name"); await tidy(p, name); await shot(p, name);
      ok((await p.js(`return document.querySelectorAll(".ix-map [data-sym]").length`)) === 14, "14 banks"); p.close();
    }
    const q = await page(PHONE, { ready: false, no_weights: true }); ok(/no stock weights for/.test(await text(q, "#ix-card")) && !(await p0(q)), "says why"); await tidy(q, "no weights"); q.close();
  }],
  ["Sensex, Fin Nifty and Midcap Select: every stock on the map and the sums right, on a phone and a computer", async () => {
    for (const [v, n, moved] of [[SENSEX, 30, "Sensex is −786.1 points"], [FIN, 20, "Fin Nifty is −252.2 points"], [MID, 25, "Midcap Select is −112.2 points"]]) {
      for (const o of [PC, PHONE]) {
        const p = await page(o, v), t = await clean(p); await tidy(p, v.label); await shot(p, `${o === PC ? "pc" : "ph"}-${v.index}`);
        const b = await p.js(`return [...document.querySelectorAll(".ix-map button")].map((e)=>e.innerText)`), foot = await text(p, ".ix-foot");
        ok(b.length === (o === PC ? n : 15) && b.every((x) => x.trim()) && (o === PC || b[14].startsWith(`${n - 14} others`)), `${v.label}: ${b.length} boxes, ${b[14]}`);
        ok(foot.includes(moved) && foot.includes(`its ${n} stocks`) && /BSE prices from/.test(foot) === (v === SENSEX) && Math.abs(v.rest) < 3, foot + v.rest); ok(t.includes(`What moves ${v.label}`), t); p.close();
      }
    }
    const q = await page(PHONE, Object.assign({}, SENSEX, { from_nse: ["ITC", "INFY"] })); ok(/BSE gave no price for ITC, INFY, so NSE's is used/.test(await text(q, ".ix-foot")), "NSE stands in"); await tidy(q, "NSE stands in"); q.close();
  }],
  ["the market closed, old prices, a missing stock, a flat start and no broker", async () => {
    let p = await page(PHONE, Object.assign({}, NIFTY, { open: false })); ok(/Market closed/i.test(await text(p, "#ix-card")) && /last session/.test(await text(p, ".ix-foot")), "closed"); await tidy(p, "closed"); p.close();
    p = await page(PHONE, Object.assign({}, NIFTY, { missing: ["INFY"], every: 1 })); ok(/No price for INFY/.test(await text(p, ".ix-foot")), "missing");
    await p.js(`const n=Date.now; Date.now=()=>n()+60000`); await sleep(1600); ok(/Prices are old/.test(await text(p, "#ix-card")), "old"); await tidy(p, "old"); p.close();
    const flat = Object.assign({}, NIFTY, { change: 0, up: 0, down: 0, stocks: NIFTY.stocks.map((s) => Object.assign({}, s, { pct: 0, points: 0 })) });
    p = await page(PC, flat); ok(/No stock has moved yet/.test(await clean(p)), "flat"); await tidy(p, "flat"); p.close();
    p = await page(PHONE, { ready: false, why: "Connect INDstocks in Settings to see which stocks move the index." }); ok(/Connect INDstocks/.test(await text(p, "#ix-card")), "no broker"); p.close();
  }],
  ["it asks only while Today's F&O side is on the screen", async () => {
    const p = await page(PHONE, Object.assign({}, NIFTY, { every: 1 }));
    await p.js(`window.asks=0; const f=window.fetch; window.fetch=(u,...a)=>{ if(String(u).startsWith("/data/index_map")) window.asks++; return f(u,...a); }`);
    await sleep(2500); ok((await p.js("return asks")) >= 2, "asks on Today"); await p.js(`deskShowPage("market")`); await sleep(1200); await p.js("window.asks=0"); await sleep(2200); ok((await p.js("return asks")) === 0, "not on Market");
    await p.js(`deskShowPage("today"); deskSetArea("stocks")`); await sleep(1200); await p.js("window.asks=0"); await sleep(2200); ok((await p.js("return asks")) === 0 && !(await p.js(`return document.getElementById("ix-card").getClientRects().length`)), "not on the Stocks side");
    await p.js(`deskSetArea("fno")`); await sleep(500); ok((await p.js("return asks")) >= 1, "again on F&O"); p.close();
  }],
]);
async function p0(q) { return q.js(`return !!document.querySelector(".ix-map")`); }
