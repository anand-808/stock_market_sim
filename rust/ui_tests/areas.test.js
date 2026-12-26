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
const NONE = { "/data/recorder/movers": { ready: false }, "/data/recorder/picker": { ready: false }, "/data/recorder/calendar": { ready: false }, "/data/recorder/costs": { ready: false }, "/data/recorder/cues": { ready: false }, "/data/recorder/flow": { ready: false }, "/data/recorder/prediction_rows": { ready: false } };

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
  ["breakouts open on the stocks moving now, during the session and after it", async () => {
    const p = await page(PC); await go(p, "breakouts"); await p.until(`document.querySelectorAll(".mv").length>10`, "the live list");
    ok((await p.js(`return document.querySelector("[data-tab=now]").getAttribute("aria-selected")`)) === "true", "first tab");
    const done = await text(p, "#brk-page");
    ok(/closed up 5% or more/.test(done) && /Kept their rise/.test(done) && /Gave it back/.test(done) && /Not a buy signal/.test(done) && /This list so far/.test(done), done.slice(0, 700));
    const up = await p.js(`return [...document.querySelectorAll("[data-list=go] .mv-pct b")].map((e)=>parseFloat(e.textContent.slice(1)))`);
    ok(up.length >= 5 && up.every((v, i) => !i || v <= up[i - 1]), `sorted: ${up}`);
    const all = await p.js(`return document.querySelectorAll(".mv").length`);
    await click(p, "[data-show=fno]");
    ok((await p.js(`return document.querySelectorAll(".mv").length`)) === 4 && (await p.js(`return [...document.querySelectorAll(".mv .nm")].every((e)=>/F&O/.test(e.innerText))`)), "F&O stocks only");
    await click(p, "[data-show=big]"); ok(await p.js(`return [...document.querySelectorAll(".mv-pct b")].every((e)=>parseFloat(e.textContent.slice(1))>=10)`), "10% or more");
    await click(p, "[data-show=all]"); ok((await p.js(`return document.querySelectorAll(".mv").length`)) === all, "all again");
    // a share with options has the chain, one without says so
    const pick = (f) => p.js(`const e=[...document.querySelectorAll(".mv")].find((e)=>/F&O/.test(e.innerText)===${f}); e.click(); await new Promise((r)=>setTimeout(r,50)); return document.querySelector(".brk-more").innerText`);
    ok(/Option chain/.test(await pick(true)), "options"); const no = await pick(false); ok(/no options/.test(no) && !/Option chain/.test(no) && /First seen/i.test(no), no);
    ok(!/undefined|NaN|null/.test(await text(p, "#brk-page")), "no hole");
    await click(p, ".brk-more [data-act=chart]"); await p.until(`document.getElementById("app").dataset.current==="stock"`, "its page");
    ok(!p.errors.length, p.errors.join()); p.close();

    // in the session: the words, a refresh that keeps the open row, old prices
    const v = await fetch(URL + "data/recorder/movers").then((r) => r.json());
    const day = "2026-12-28", live = Object.assign({}, v, { day, closed: false, read_at: `${day}T10:44:02+05:30` });
    const q = await page(PHONE, { routes: { "/data/recorder/movers": live } });
    await q.js(`deskAreas.clock = () => Date.parse("2026-12-28T10:45:30+05:30")`); await go(q, "breakouts"); await q.until(`document.querySelectorAll(".mv").length>10`, "the live list");
    let s = await text(q, "#brk-page"); ok(/up 4% or more right now/.test(s) && /Moving now/.test(s) && /Prices from 10:44 AM/.test(s) && !/Prices are old/.test(s), s.slice(0, 500));
    await click(q, ".mv"); const name = await text(q, ".mv .nm");
    await set({ routes: { "/data/recorder/movers": Object.assign({}, live, { read_at: `${day}T10:30:00+05:30` }) } }); await go(q, "today"); await go(q, "breakouts"); await q.until(`/Prices are old/.test(document.querySelector("#brk-page").innerText)`, "old prices are said");
    ok(!!(await text(q, ".brk-more")) && (await text(q, "[aria-expanded=true] .nm")) === name, "the open row stays open"); q.close();

    // a quiet morning, and a desk whose list has not run
    const z = await page(PC, { routes: { "/data/recorder/movers": Object.assign({}, live, { moves: [], days: [], totals: { days: 0, all: { early: 0 }, fno: { early: 0 } } }) } });
    await z.js(`deskAreas.clock = () => Date.parse("2026-12-28T10:45:30+05:30")`); await go(z, "breakouts"); await z.until(`/No stock is up 4% yet/.test(document.querySelector("#brk-page").innerText)`, "none yet"); z.close();
    const w = await page(PC, { routes: { "/data/recorder/movers": { ready: false } } }); await go(w, "breakouts"); await w.until(`document.querySelectorAll(".brk-row").length>5`, "the plan where there is no live list");
    await click(w, "[data-tab=now]"); await w.until(`/starts with the next session/.test(document.querySelector("#brk-page").innerText)`, "it says when it starts"); ok(!w.errors.length, w.errors.join()); w.close();
  }],
  ["breakouts: two lists by confidence, a row opens, past calls are scored", async () => {
    const p = await page(PC); await go(p, "breakouts"); await p.until(`document.querySelector("[data-tab=plan]")`, "the tabs"); await click(p, "[data-tab=plan]"); await p.until(`document.querySelectorAll(".brk-row").length>5`, "rows");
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
    // Trade opens the order gateway with the pick's own legs, and the trade stays in that ranking's book
    await p.js(`document.querySelector('[data-trade=PERSISTENT]').click()`);
    await p.until(`!document.getElementById("gw-backdrop").hidden && !document.getElementById("gw-sim").disabled && /Most you can lose/i.test(document.getElementById("gw-risk").innerText)`, "the gateway with a price and its risk");
    ok(/PERSISTENT/.test(await text(p, "#gw-title")) && (await p.js(`return document.querySelectorAll("#gw-legs .gw-leg").length`)) === 2, await text(p, "#gw-legs"));
    await click(p, "#gw-sim"); await p.until(`document.getElementById("gw-backdrop").hidden && document.querySelector("#simlab-positions .simlab-pos.fresh")`, "the trade in the Stocks simulator");
    const sent = (await state()).sent.filter((x) => x.action === "execute").pop();
    ok(sent.book === "stocks" && sent.title === "Learned picker · PERSISTENT · IT · call debit spread" && sent.advice.via === "learned picker" && sent.legs.map((l) => l.side + l.qty).join() === "buy500,sell500", JSON.stringify(sent));
    await go(p, "optiontrades"); await p.until(`document.querySelector("[data-every='0']")`, "the lists again");
    await click(p, "[data-every='0']"); await sleep(400);
    ok((await state()).sent.pop().every_pick === 0, "the choice is saved");
    p.close();
    const q = await page(PHONE, { picks: "live" }); await go(q, "optiontrades"); await q.until(`document.querySelectorAll(".pk").length===4`, "one list on a phone");
    await click(q, "[data-book=learned]"); ok(/PERSISTENT/.test(await text(q, ".pk")), "the other list"); q.close();
  }],
  ["option trades: the open trades do not wait for the scan of every stock", async () => {
    const p = await page(PC, { picks: "live", books: true, picks_ms: 3000 }); await go(p, "optiontrades");
    await p.until(`document.querySelectorAll("#trd-page .apos").length`, "the open trades before the scan", 2000);
    const early = await text(p, "#trd-page"); ok(/Reading the option trade for each pick/.test(early) && !/No picks yet|undefined|NaN/.test(early), early.slice(0, 600));
    ok(!(await p.js(`return document.querySelectorAll("[data-trade]").length`)), "nothing to trade yet");
    await p.until(`document.querySelectorAll(".pk").length===8 && document.querySelector("[data-trade=PERSISTENT]")`, "both lists after it");
    ok(!/Reading the option trade/.test(await text(p, "#trd-page")), "the scan is in"); ok(!p.errors.length, p.errors.join()); p.close();
  }],
  ["models: every model with its health, and one opened", async () => {
    const p = await page(PC); await go(p, "models"); await p.until(`document.querySelectorAll(".mrow").length>=12`, "the models");
    ok((await p.js(`return document.querySelectorAll(".mrow .strip").length`)) >= 9, "strips");
    ok(/Usual range, losing/.test(await text(p, "#models-page")), "a losing model is not painted green");
    await click(p, "[data-model=intraday]"); await p.until(`document.querySelector(".sheet .path svg")`, "its chart");
    const s = await text(p, ".sheet");
    ok(["Now", "Usual", "Where the desk uses it", "How it's built", "What it learned from", "Score when it was trained"].every((x) => s.includes(x)), s.slice(0, 300));
    await p.js(`document.dispatchEvent(new KeyboardEvent("keydown",{key:"Escape"}))`); ok(!(await p.js(`return !!document.querySelector(".sheet")`)), "Escape closes it");
    await click(p, "[data-model=btst]"); await go(p, "today"); ok(!(await p.js(`return !!document.querySelector(".sheet")`)), "another page closes it"); await go(p, "models"); await sleep(300);
    ok(!(await p.js(`return document.querySelectorAll("[data-model=stock_forecaster]").length`)), "the stock models are on the Stocks side");
    for (const k of ["master_manager", "stock_forecaster", "picker_learned"]) { if (k === "stock_forecaster") { await p.js(`deskSetArea("stocks")`); await p.until(`document.querySelector("[data-model=stock_forecaster]") && !document.querySelector("[data-model=intraday]")`, "the stock models"); } await click(p, `[data-model=${k}]`); await p.until(`/What it learned from/.test(document.querySelector(".sheet").innerText)`, k); ok(/Did not pass the strategy reviewer/.test(await text(p, ".sheet")), k); await click(p, ".sheet [data-close]"); }
    ok(!p.errors.length, p.errors.join()); p.close();
  }],
  ["models: every card says how the model was built, and fits a phone", async () => {
    const p = await page(PHONE); await go(p, "models"); await p.until(`document.querySelectorAll("#models-page [data-model]").length>=14`, "the models");
    const list = () => p.js(`return [...new Set([...document.querySelectorAll("#models-page [data-model]")].map((x) => x.dataset.model))]`);
    const fno = await list(); await p.js(`deskSetArea("stocks")`); await p.until(`!document.querySelector("[data-model=intraday]") && document.querySelector("[data-model=stock_algo]")`, "the stock models"); const keys = await list();
    ok(fno.length + keys.length >= 18 && !fno.some((k) => keys.includes(k)), `every model on one side: ${fno} / ${keys}`);
    await p.js(`deskSetArea("fno")`); await p.until(`document.querySelector("[data-model=intraday]")`, "the index models"); keys.unshift(...fno);
    for (const k of keys) {
      if (k === keys[fno.length]) { await p.js(`deskSetArea("stocks")`); await p.until(`document.querySelector("[data-model=${k}]")`, k); }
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
  ["today: a failed read of the world markets says so, and keeps the ones it had", async () => {
    const CUES = "/data/recorder/cues", day = new Date(Date.now() + 330 * 60000); while ([0, 6].includes(day.getUTCDay())) day.setUTCDate(day.getUTCDate() - 1);
    const at = (p, t) => p.js(`deskAreas.clock=()=>Date.parse("${day.toISOString().slice(0, 10)}T${t}:00+05:30")`), again = async (p) => { await go(p, "market"); await go(p, "today"); await sleep(900); };
    const p = await page(PC); await at(p, "08:40"); await again(p); ok(/World markets/i.test(await text(p, "#open-card")), "the readings");
    await set({ fail: [CUES] }); await at(p, "08:45"); await again(p); ok(/World markets,/i.test(await text(p, "#open-card")), "one failed read keeps them");
    await at(p, "08:55"); await again(p); ok(/could not read the world markets/.test(await text(p, "#open-card")) && !/data recorders go live/.test(await text(p, "#open-card")), await text(p, "#open-card"));
    await set({ fail: [] }); await again(p); ok(/World markets,/i.test(await text(p, "#open-card")), "back again"); p.close();
  }],
  ["the first day, before any recorder has run", async () => {
    const p = await page(PHONE, { routes: NONE }); await p.js(`deskAreas.clock=()=>Date.parse("2026-12-22T08:46:00+05:30")`);
    for (const [name, sel, want] of [["breakouts", "#brk-page", /No lists yet/], ["optiontrades", "#trd-page", /No picks yet/], ["models", "#models-page", /Stock models: \d/], ["market", "#flow-card", /Nothing recorded yet/], ["algo", "#mm-card", /Nothing to compare yet/], ["today", "#open-card", /No overnight readings yet/]]) {
      await go(p, name); await p.until(`${want}.test(document.querySelector(${JSON.stringify(sel)}).innerText)`, `${name}: ${want}`, 6000);
      ok(!/undefined|NaN|null/.test(await text(p, sel)), `${name} shows a hole`);
    }
    ok(!p.errors.length, p.errors.join()); p.close();
  }],
  ["no page on the Stocks side has the index dropdown, and F&O gets it back", async () => {
    for (const size of [PC, PHONE]) {
      const p = await page(size); await go(p, "market"); ok(await p.js(`return ${visible(".desk-switch")}.length === 1`), "F&O has it");
      const flip = async (a) => { await p.js(`deskSetArea(${JSON.stringify(a)})`); };
      await flip("stocks");
      for (const name of ["breakouts", "optiontrades", "stockalgo", "stockchain", "today", "simulation", "positions", "charts", "models", "news", "orders", "settings"]) {
        await go(p, name); await sleep(60);
        ok(await p.js(`return document.getElementById("app").dataset.area === "stocks" && !${visible(".desk-switch")}.length`), `${name}: a dropdown on the Stocks side, ${size.w} wide`);
      }
      await flip("fno"); await go(p, "simulation"); ok(await p.js(`return ${visible(".desk-switch")}.length === 1`), "back on F&O"); ok(!p.errors.length, p.errors.join()); p.close();
    }
  }],
  ["the Stocks simulator has the F&O simulator's parts, on stock trades alone", async () => {
    const c = await fetch(URL + "data/stock_chain?symbol=RELIANCE&mode=sim&spot=2950&iv=30&strikes=3").then((r) => r.json());
    const post = (b) => fetch(URL + "data/simlab", { method: "POST", headers: { "Content-Type": "application/json", Origin: URL.slice(0, -1) }, body: JSON.stringify(b) }).then((r) => r.json());
    const both = `const t=(s)=>[...document.querySelectorAll("#simlab-price-mode "+s), ...document.querySelectorAll("#simlab-book-tabs "+s)].filter((e)=>e.getClientRects().length).map((e)=>e.innerText.trim()); return { tabs: t("[role=tab]") }`;
    for (const size of [PC, PHONE]) {
      const p = await page(size); await post({ book: "stocks", action: "clear" }); await post({ book: "stocks", action: "set_live_mode", live_mode: true });
      await p.js(`deskSetArea("fno")`); await go(p, "simulation"); await p.until(`document.querySelector("#simlab-positions").children.length`, "the F&O book");
      const fno = await p.js(both);
      await post({ book: "stocks", action: "execute", title: "RELIANCE call spread", legs: [{ instrument: c.rows[3].ce.instrument, side: "buy", qty: 500 }, { instrument: c.rows[5].ce.instrument, side: "sell", qty: 500 }], sl_gd: -5000, target_gd: 6000 });
      await p.js(`deskSetArea("stocks")`); await p.until(`/RELIANCE call spread/.test(document.getElementById("simlab-positions").innerText)`, "the spread");
      ok((await text(p, "#page-title")) === "Simulation", "the switch stays on the simulator");
      const stk = await p.js(both);
      ok(fno.tabs.length >= 3 && fno.tabs.map((x) => x.replace(/[\d()\s]/g, "")).join() === stk.tabs.map((x) => x.replace(/[\d()\s]/g, "")).join(), `the same tabs: ${fno.tabs} / ${stk.tabs}`);
      const all = await p.js(`return document.getElementById("simlab-panel").innerText`);
      ok(!/nifty|sensex/i.test(all), `an index in the Stocks simulator: ${(all.match(/.{0,60}(nifty|sensex).{0,60}/i) || [])[0]}`);
      ok(!/undefined|NaN|null/.test(all), "a hole");
      ok(await p.js(`return document.documentElement.scrollWidth`) <= size.w, "no wider than the screen");
      const out = await p.js(`const c=document.querySelector(".sl-baskets"), r=c.getBoundingClientRect().right; return [...c.querySelectorAll(".card-head button")].filter((e)=>e.getClientRects().length && e.getBoundingClientRect().right > r).map((e)=>e.innerText)`);
      ok(!out.length, `buttons past the card's edge: ${out}`);
      // what-if, then live again
      await p.js(`document.querySelector('#simlab-price-mode [data-price=whatif]').click()`); await p.until(`document.getElementById("stk-move").getClientRects().length`, "the what-if boxes");
      const pnl = () => p.js(`return document.querySelector('#simlab-positions [data-f="pnl"]').innerText`), was = await pnl();
      await p.js(`const e=document.getElementById("stk-move"); e.value="5"; e.dispatchEvent(new Event("input",{bubbles:true})); e.dispatchEvent(new Event("change",{bubbles:true}))`);
      await p.until(`document.querySelector('#simlab-positions [data-f="pnl"]').innerText !== ${JSON.stringify(was)}`, "the P and L to move"); ok(/^\+/.test(await pnl()), await pnl());
      ok(!p.errors.length, p.errors.join()); p.close();
      await post({ book: "stocks", action: "set_live_mode", live_mode: true });
    }
  }],
  ["a waiting stock order is made from the stock's own strikes", async () => {
    const chain = await fetch(URL + "data/stock_chain?symbol=RELIANCE&mode=sim&spot=2950&iv=30&strikes=25").then((r) => r.json());
    const p = await page(PC, { routes: { "/data/stock_chain": chain } }); await p.js(`deskSetArea("stocks")`); await go(p, "simulation");
    const fill = (id, v) => p.js(`const e=document.getElementById(${JSON.stringify(id)}); e.value=${JSON.stringify(v)}; e.dispatchEvent(new Event("change",{bubbles:true}))`);
    await p.js(`const c=document.getElementById("simlab-gtt-card"); if (!document.getElementById("sg-builder").getClientRects().length) c.querySelector(".fold-head").click()`); await sleep(100);
    ok(await p.js(`return document.getElementById("sg-builder").getClientRects().length && !document.getElementById("gtt-builder").getClientRects().length`), "the stock builder in place of the index one");
    await click(p, "#sg-place"); ok(/Type a stock/.test(await text(p, "#sg-note")), await text(p, "#sg-note"));
    await fill("sg-symbol", "reliance"); await p.until(`document.getElementById("sg-strike").options.length > 20`, "its strikes");
    ok((await p.js(`return document.getElementById("sg-strike").value`)) === "2960" || Math.abs(Number(await p.js(`return document.getElementById("sg-strike").value`)) - 2950) <= 20, "the strike nearest the price");
    await click(p, "#sg-place"); ok(/Type the price/.test(await text(p, "#sg-note")), await text(p, "#sg-note"));
    await fill("sg-side", "sell"); await fill("sg-lots", "2"); await fill("sg-trigger", "3050"); await fill("sg-sl", "4000");
    await click(p, "#sg-place"); await p.until(`/Placed/.test(document.getElementById("sg-note").innerText)`, "placed");
    const g = (await state()).sent.filter((x) => x.action === "place_gtt").pop();
    ok(g.book === "stocks" && g.side === "sell" && g.qty === 2 * g.instrument.lot_size && g.trigger_value === 3050 && g.sl_gd === 4000 && g.target_gd === null, JSON.stringify(g));
    ok(/RELIANCE/.test(await text(p, "#simlab-gtt-table")), "it waits in the list"); ok(!p.errors.length, p.errors.join()); p.close();
  }],
]);
