// The Stocks and F&O areas on a real desk (through stand_in.js, which plays the broker): the switch and the menus, the
// breakout lists, both rankings side by side, the models, and Today before the open. The desk needs the sample
// recorder files of seed_recorder.py. See README.md.
"use strict";
const { open, run, sleep } = require("./page.js");
const URL = process.env.PAGE_URL || "http://127.0.0.1:8801/";
const set = (p) => fetch(URL + "__test", { method: "POST", body: JSON.stringify(p) });
const state = () => fetch(URL + "__test").then((r) => r.json());
const ok = (x, what) => { if (!x) throw new Error(what); };
const EVERY = ["today", "breakouts", "optiontrades", "stockalgo", "stockchain", "market", "strategies", "algo", "opening", "footprint", "simulation", "positions", "charts", "models", "news", "orders", "settings"];

async function page(o, s) {
  await set(Object.assign({ reset: true }, s));
  const p = await open(URL, o);
  await p.until("window.deskAreas && window.deskApp && deskApp.ui.data", "the page's scripts");
  return p;
}
const text = (p, sel) => p.js(`const e=document.querySelector(${JSON.stringify(sel)}); return e ? e.innerText : ""`);
const go = (p, name) => p.js(`deskShowPage(${JSON.stringify(name)})`);
const click = (p, sel) => p.js(`const e=document.querySelector(${JSON.stringify(sel)}); if(!e) throw new Error("no ${sel.replace(/"/g, "'")}"); e.click()`);
const visible = (sel) => `[...document.querySelectorAll(${JSON.stringify(sel)})].filter((e)=>e.getClientRects().length)`;
const PHONE = { w: 390, h: 844 }, PC = { w: 1240, h: 900 };
const NONE = { "/data/recorder/picker": { ready: false }, "/data/recorder/calendar": { ready: false }, "/data/recorder/costs": { ready: false }, "/data/recorder/cues": { ready: false }, "/data/recorder/flow": { ready: false }, "/data/recorder/prediction_rows": { ready: false } };

run([
  ["the computer's switch changes the menu and the page", async () => {
    const p = await page(PC); await go(p, "market");
    await click(p, ".side-nav [data-area=stocks]");
    ok((await text(p, "#page-title")) === "Breakouts", "Stocks opens Breakouts");
    ok(await p.js(`return !document.querySelector('[data-area-nav=stocks]').hidden && document.querySelector('[data-area-nav=fno]').hidden`), "one menu at a time");
    await go(p, "optiontrades"); await click(p, ".side-nav [data-area=fno]");
    ok((await text(p, "#page-title")) === "Market", "F&O opens Market");
    await click(p, ".side-nav [data-area=stocks]");
    ok((await text(p, "#page-title")) === "Option trades", "back to the page left open");
    await go(p, "today"); ok(await p.js(`return document.querySelector('.side-nav [data-area=stocks]').getAttribute('aria-selected')==='true'`), "a shared page keeps the area");
    ok(!(await p.js(`return ${visible(".dock")}.length`)), "no bottom bar on a computer");
    ok(!p.errors.length, p.errors.join()); p.close();
  }],
  ["the phone has the switch at the bottom, all pages in the left menu and the menu button always there", async () => {
    const p = await page(PHONE);
    for (const name of ["market", "models", "breakouts"]) {
      await go(p, name); await p.js("window.scrollTo(0, 900)"); await sleep(150);
      const r = await p.js(`const b=(s)=>{const e=document.querySelector(s).getBoundingClientRect(); return [Math.round(e.top),Math.round(e.bottom)]}; return {menu:b("#nav-toggle"),dock:b(".dock"),h:innerHeight}`);
      ok(r.menu[0] >= 0 && r.menu[1] < 90, `${name}: menu button on top: ${r.menu}`);
      ok(r.dock[1] === r.h && r.dock[0] > r.h - 90, `${name}: switch at the bottom: ${r.dock}`);
    }
    await click(p, "#nav-toggle"); await sleep(300);
    const items = await p.js(`return ${visible(".side-nav [data-go]")}.map((e)=>e.innerText.trim())`);
    ok(["Breakouts", "Option trades", "Option chain", "Today", "Models", "Settings"].every((x) => items.some((i) => i.startsWith(x))), items.join());
    await click(p, ".dock [data-area=fno]"); await sleep(100);
    ok(await p.js(`return document.getElementById("app").classList.contains("nav-open") && document.getElementById("page-title").textContent==="Breakouts"`), "with the menu open the switch only changes the menu");
    await click(p, "[data-area-nav=fno] [data-go=algo]"); await sleep(300);
    ok(await p.js(`return !document.getElementById("app").classList.contains("nav-open") && document.getElementById("page-title").textContent==="Algo"`), "a page closes the menu");
    await click(p, "#find-toggle"); await sleep(100);
    ok(await p.js(`return document.activeElement.id==="gs-input" && document.activeElement.getClientRects().length>0`), "the search opens from its button");
    p.close();
  }],
  ["the stock algo has its own books, the trade manager and its test results", async () => {
    const p = await page(PC); await go(p, "stockalgo");
    await p.until(`/Profile 6/.test(document.querySelector("#sa-name").innerText)`, "Profile 6 first");
    ok(await p.js(`return ${visible("#sa-tabs [data-sim]")}.length===7`), "seven books");
    const all = await text(p, "#sa-page");
    ok(/Trade manager, in charge[\s\S]*Kept at the 15:20 look/i.test(all) && /3:20 PM each day/.test(all), "the manager's last look");
    ok(/Without the trade manager/.test(all) && /Same trades, no manager/i.test(all), "what it is worth");
    ok(/nothing is shared with the F&O algo/.test(all) && /reviewer failed this book/.test(all) && /3 more could not run/.test(all), all.slice(0, 900));
    ok(!/undefined|NaN|null|order gateway|switched off/.test(all), "no hole, no gateway, nothing off");
    await click(p, "#sa-tabs [data-sim=s5_btst]");
    ok(/P5 BTST/.test(await text(p, "#sa-name")) && /₹[\d.,]+ to stop/.test(await text(p, "#sa-open")) && /reviewer failed this book/.test(await text(p, "#sa-tested")), await text(p, "#sa-open"));
    await go(p, "algo"); await sleep(400);
    ok(!/PERSISTENT|TRENT/.test(await text(p, "#ab-card")), "the F&O books do not show stock trades"); ok(!p.errors.length, p.errors.join()); p.close();
    await set({ reset: true, routes: { "/data/recorder/stock_algo": { ready: false } } });
    const q = await open(URL, PHONE); await q.until("window.deskAreas", "scripts"); await go(q, "stockalgo");
    await q.until(`/has not run yet/.test(document.querySelector("#sa-page").innerText)`, "not yet"); q.close();
  }],
  ["no page is wider than the phone", async () => {
    const p = await page(PHONE, { picks: "live", books: true });
    for (const name of EVERY) {
      await go(p, name); await sleep(350);
      const w = await p.js("return document.documentElement.scrollWidth");
      ok(w <= 390, `${name} is ${w} wide`);
    }
    ok(!p.errors.length, p.errors.join()); p.close();
  }],
  ["breakouts: two lists by confidence, a row opens, past calls are scored", async () => {
    const p = await page(PC); await go(p, "breakouts"); await p.until(`document.querySelectorAll(".brk-row").length>5`, "rows");
    ok(/could jump in the next 5 sessions/.test(await text(p, "#brk-page")), "the lead");
    const up = await p.js(`return [...document.querySelectorAll(".up .conf b")].map((e)=>parseInt(e.textContent))`);
    ok(up.length >= 5 && up.every((v, i) => !i || v <= up[i - 1]), `sorted: ${up}`);
    const n = await p.js(`return document.querySelectorAll(".up .brk-row").length`);
    await click(p, "[data-all=up]"); ok((await p.js(`return document.querySelectorAll(".up .brk-row").length`)) > n, "show all, no limit");
    await click(p, ".down .brk-row"); ok(/Chance of the opposite/.test(await text(p, ".down .brk-more")), "the row's details");
    await click(p, "[data-tab=calls]"); await p.until(`document.querySelectorAll(".plist tbody tr").length>5`, "scored calls");
    ok(/It said/.test(await text(p, ".plist")) && /Miss on size/.test(await text(p, ".plist")), "the miss of every call");
    p.close();
  }],
  ["option trades: today's rule and the learned ranking side by side, each with its book", async () => {
    const p = await page(PC, { picks: "live", books: true }); await go(p, "optiontrades"); await p.until(`document.querySelectorAll(".pk").length===8`, "both lists");
    const heads = await p.js(`return [...document.querySelectorAll("#trd-page .cols > .card .h2")].map((e)=>e.innerText)`);
    ok(/Today's rule/.test(heads[0]) && /Learned ranking/.test(heads[1]), heads.join());
    const tiles = await p.js(`return [...document.querySelectorAll(".bk > div")].map((e)=>e.innerText)`);
    ok(/2 open, 1 closed/.test(tiles[0]) && /2 open, 0 closed/.test(tiles[1]), `a spread counts once: ${tiles}`);
    ok((await p.js(`return [...document.querySelectorAll(".pk .tag")].filter((e)=>e.textContent==="In both").length`)) === 2, "a stock on both lists is marked on both");
    await p.js(`window.confirm=()=>true; document.querySelector('[data-trade=PERSISTENT]').click()`); await sleep(400);
    const sent = (await state()).sent.pop();
    ok(sent.action === "trade" && sent.symbol === "PERSISTENT" && sent.ranking === "learned", JSON.stringify(sent));
    await click(p, "[data-every='0']"); await sleep(400);
    ok((await state()).sent.pop().every_pick === 0, "the choice is saved");
    p.close();
    const q = await page(PHONE, { picks: "live" }); await go(q, "optiontrades"); await q.until(`document.querySelectorAll(".pk").length===4`, "one list on a phone");
    await click(q, "[data-book=learned]"); ok(/PERSISTENT/.test(await text(q, ".pk")), "the other list"); q.close();
  }],
  ["models: every model with its health, and one opened", async () => {
    const p = await page(PC); await go(p, "models"); await p.until(`document.querySelectorAll(".mrow").length>=15`, "the models");
    ok((await p.js(`return document.querySelectorAll(".mrow .strip").length`)) >= 9, "strips");
    ok(/Usual range, losing/.test(await text(p, "#models-page")), "a losing model is not painted green");
    await click(p, "[data-model=intraday]"); await p.until(`document.querySelector(".sheet .path svg")`, "its chart");
    const s = await text(p, ".sheet");
    ok(["Now", "Usual", "Where the desk uses it", "How it's built", "What it learned from", "Score when it was trained"].every((x) => s.includes(x)), s.slice(0, 300));
    await p.js(`document.dispatchEvent(new KeyboardEvent("keydown",{key:"Escape"}))`); ok(!(await p.js(`return !!document.querySelector(".sheet")`)), "Escape closes it");
    await click(p, "[data-model=btst]"); await go(p, "today"); ok(!(await p.js(`return !!document.querySelector(".sheet")`)), "another page closes it"); await go(p, "models"); await sleep(300);
    for (const k of ["stock_forecaster", "picker_learned", "master_manager"]) { await click(p, `[data-model=${k}]`); await p.until(`/What it learned from/.test(document.querySelector(".sheet").innerText)`, k); ok(/Did not pass the strategy reviewer/.test(await text(p, ".sheet")), k); await click(p, ".sheet [data-close]"); }
    ok(!p.errors.length, p.errors.join()); p.close();
  }],
  ["models: every card says how the model was built, and fits a phone", async () => {
    const p = await page(PHONE); await go(p, "models"); await p.until(`document.querySelectorAll("#models-page [data-model]").length>=18`, "the models");
    const keys = await p.js(`return [...new Set([...document.querySelectorAll("#models-page [data-model]")].map((x) => x.dataset.model))]`);
    ok(keys.length >= 18, keys.join());
    for (const k of keys) {
      await p.js(`document.querySelector('#models-page [data-model="${k}"]').click()`);
      await p.until(`document.querySelectorAll(".sheet .built > div").length===8`, k);
      const r = await p.js(`const s = document.querySelector(".sheet"); return { parts: [...s.querySelectorAll(".built dt")].map((x) => x.textContent).join(), empty: [...s.querySelectorAll(".built dd")].some((x) => !x.textContent.trim()), open: s.querySelector(".built").closest("details").open, wide: s.scrollWidth - s.clientWidth }`);
      ok(r.parts === "Type,Inputs,Target and loss,Data,Unseen test,Settings,Score to trade,Live" && !r.empty && r.open && r.wide <= 0, k + JSON.stringify(r));
      await click(p, ".sheet [data-close]");
    }
    ok(!p.errors.length, p.errors.join()); p.close();
  }],
  ["algo: an index without trade models says so, and one that has them doesn't", async () => {
    const real = await (await fetch(URL + "data/algo")).json();
    ok(real.live.no_model === null && !real.live.missing.length, "Nifty has every model: " + JSON.stringify([real.live.no_model, real.live.missing]));
    const none = JSON.parse(JSON.stringify(real));
    Object.assign(none.live, { missing: ["intraday", "btst", "multiday", "btst2"], models: { intraday: false, btst: false, multiday: false, btst2: false }, no_model: { title: "Sensex has no trade model", text: "The profiles can't decide or trade here, so their books stay empty. None of the models tried on it has passed the strategy reviewer." } });
    none.live.sims.forEach((s) => { s.decisions = []; s.gap = { stuck: true, text: "Sensex has no intraday model, so this book can't decide or trade here." }; });
    none.decisions = []; none.playbook = { sources: 0, passed: 0 };
    const p = await page(PHONE, { routes: { "/data/algo": none } }); await go(p, "algo");
    await p.until(`!document.getElementById("algo-no-model").hidden`, "the notice");
    ok(/Sensex has no trade model[\s\S]*can't decide or trade here/.test(await text(p, "#algo-no-model")), await text(p, "#algo-no-model"));
    const says = await p.js(`return document.getElementById("algo-live-decisions").textContent + "|" + document.getElementById("algo-live-msg").textContent + "|" + document.getElementById("algo-decisions").textContent`);
    ok(/can't decide or trade here/.test(says) && !/normal outcome|not loaded/.test(says) && /no rules in the older rule book/.test(says), says);
    ok(!p.errors.length, p.errors.join()); p.close();
    const some = JSON.parse(JSON.stringify(real)); some.live.missing = ["btst2"]; some.live.sims[0].decisions = []; some.live.sims[0].gap = { stuck: false, text: "Bank Nifty has no BTST v2 model, so this book trades with its other models." };
    const q = await page(PC, { routes: { "/data/algo": some } }); await go(q, "algo"); await q.until(`!document.getElementById("ab-gap").hidden`, "the book's note");
    ok(await q.js(`return document.getElementById("algo-no-model").hidden`), "the page does not say that nothing trades"); q.close();
  }],
  ["no page asks the desk for something it refuses, with no broker connected", async () => {
    const p = await page(PC);
    for (const name of EVERY) { await go(p, name); await sleep(700); }
    ok(!p.errors.length, p.errors.join());
    await go(p, "orders"); await p.js(`document.getElementById("groww-refresh-top").click()`); await sleep(500);
    ok(/Connect Groww in Settings first/.test(await p.js(`return document.body.innerText`)), "the button says what to do");
    ok(!p.errors.length, p.errors.join()); p.close();
  }],
  ["today: the open before 9:15, the market after it", async () => {
    const p = await page(PC); const day = new Date(Date.now() + 330 * 60000); while ([0, 6].includes(day.getUTCDay())) day.setUTCDate(day.getUTCDate() - 1);
    const at = async (t) => { await p.js(`deskAreas.clock=()=>Date.parse("${day.toISOString().slice(0, 10)}T${t}:00+05:30")`); await go(p, "market"); await go(p, "today"); await sleep(900); };
    await at("08:46"); ok(/GIFT Nifty/.test(await text(p, "#open-card")) && /9 in 10 nights/.test(await text(p, "#open-card")), await text(p, "#open-card"));
    ok(await p.js(`return document.getElementById("td-hero").hidden`), "one lead at a time");
    await at("11:00"); ok(await p.js(`return document.getElementById("open-card").hidden && !document.getElementById("td-hero").hidden`), "the market while it is open");
    await at("18:00"); ok(/usually opens within/.test(await text(p, "#open-card .lead")), "this morning's cue does not speak of tomorrow's open");
    ok(/Could jump/.test(await text(p, "#td-watch")) && !/&amp;/.test(await text(p, "#td-events")), "stocks to watch, and dates"); p.close();
  }],
  ["market: option flow, price gaps and index cards", async () => {
    const p = await page(PC); await go(p, "market"); await p.until(`document.querySelector(".gc-gap")`, "gaps");
    await p.until(`document.querySelector(".flow")`, "flow"); const f = await text(p, "#flow-card");
    ok(["Puts to calls", "Most calls at", "Most puts at", "Foreign funds"].every((x) => f.includes(x)), f);
    ok(/costs about ₹\\d/.test(await text(p, "#chain-note")) || /costs about/.test(await text(p, "#chain-note")), "what a round trip costs");
    ok((await p.js(`return document.querySelectorAll("#index-strip button.idx").length`)) >= 2, "index cards open their desk"); p.close();
  }],
  ["the first day, before any recorder has run", async () => {
    const p = await page(PHONE, { routes: NONE }); await p.js(`deskAreas.clock=()=>Date.parse("2026-12-22T08:46:00+05:30")`);
    for (const [name, sel, want] of [["breakouts", "#brk-page", /No lists yet/], ["optiontrades", "#trd-page", /No picks yet/], ["models", "#models-page", /All models/], ["market", "#flow-card", /Nothing recorded yet/], ["algo", "#mm-card", /Nothing to compare yet/], ["today", "#open-card", /No overnight readings yet/]]) {
      await go(p, name); await p.until(`${want}.test(document.querySelector(${JSON.stringify(sel)}).innerText)`, `${name}: ${want}`, 6000);
      ok(!/undefined|NaN|null/.test(await text(p, sel)), `${name} shows a hole`);
    }
    ok(!p.errors.length, p.errors.join()); p.close();
  }],
]);
