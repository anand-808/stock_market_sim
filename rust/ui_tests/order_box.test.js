// The order box, end to end, the way a person uses it: search, open, change the quantity, type a price, place it in the
// simulator, see it among the open trades, change its stop, exit. Needs a stand-in broker (stand_in.js) at PAGE_URL.
"use strict";
const { open, run, sleep } = require("./page.js");
const assert = require("assert");
const URL_ = process.env.PAGE_URL || "http://127.0.0.1:8801/";
const steer = (p) => fetch(URL_ + "__test", { method: "POST", body: JSON.stringify(p) }).then((r) => r.json());
const seen = () => fetch(URL_ + "__test").then((r) => r.json());

const ready = async (o) => {
  await steer({ reset: true });
  const p = await open(URL_, o);
  await p.until("window.deskTrade && deskApp.ui.data && deskTrade.desk.lot", "the desk to load");
  p.text = (id) => p.js(`return document.getElementById("${id}").innerText`);
  p.click = (sel) => p.js(`const e=document.querySelector(${JSON.stringify(sel)}); if(!e) throw new Error("nothing at ${sel.replace(/"/g, "'")}"); if(e.disabled) throw new Error("disabled"); e.click()`);
  p.type = (sel, v) => p.js(`const e=document.querySelector(${JSON.stringify(sel)}); e.focus(); e.value=${JSON.stringify(String(v))}; e.dispatchEvent(new Event("input",{bubbles:true})); e.dispatchEvent(new Event("change",{bubbles:true})); e.blur()`);
  p.search = async (q, side) => {
    await p.js(`document.getElementById("gs-results").replaceChildren(); const i=document.getElementById("gs-input"); i.value=${JSON.stringify(q)}; i.dispatchEvent(new Event("input"))`);
    await p.until(`document.querySelector("#gs-results .gs-row")`, "search results");
    await p.click(`#gs-results .${side === "sell" ? "act-sell-btn" : "act-buy-btn"}`);
    await p.until(`!document.getElementById("gw-backdrop").hidden`, "the order box");
  };
  return p;
};
const last = async (action) => (await seen()).sent.filter((x) => x.action === action).pop();
const AREA = `return document.getElementById("app").dataset.area`;
const LOTS = "#gw-legs .gw-step input", PRICE = "#gw-legs .gw-field:nth-of-type(2) input";

run([
  ["a stock option from search: the price keeps updating", async () => {
    const p = await ready();
    await p.search("RELIANCE 2960", "buy");
    await p.until(`document.getElementById("gw-quote").innerText.includes("31.50")`, "the first price");
    let t = await p.text("gw-quote");
    assert.ok(/Live/.test(t) && /31\.20/.test(t) && /31\.80/.test(t), t);
    assert.ok((await p.text("gw-sub")).includes("1 lot is 500"));
    assert.ok((await p.text("gw-legs")).includes("500 units"));
    await steer({ step: 1 });
    await p.until(`document.getElementById("gw-quote").innerText.includes("32.50")`, "the next price", 6000);
    assert.equal(await p.js(`return document.querySelector("${PRICE}").value`), "32.5");
    assert.ok((await p.text("gw-foot-sum")).includes("16,250"));
    await p.until(`document.getElementById("gw-quote").innerText.includes("33.50")`, "the one after", 6000);
    p.close();
  }],
  ["a stock option: quantity, a typed price, stop and target, into the Stocks simulator, change the stop, exit, undo", async () => {
    const p = await ready();
    await p.search("RELIANCE 2960", "buy");
    await p.until(`document.querySelector("${PRICE}").value === "31.5"`, "the price");
    // the same box as on the F&O side: holding time, trailing stop, open it later. No basket and no Groww: practice only
    assert.deepEqual(await p.js(`return ["gw-hold-wrap","gw-trail-wrap","gw-gtt-wrap","gw-sl","gw-target","gw-basket","gw-groww"].map((id) => document.getElementById(id).getClientRects().length > 0 || (id === "gw-gtt-wrap" && !document.getElementById(id).hidden))`), [true, true, true, true, true, false, true]);
    assert.ok(/^Stock price/.test(await p.js(`return document.getElementById("gw-gtt-type").options[0].textContent`)), "the trigger names the stock");
    await p.click("#gw-legs .gw-step button:last-child");
    assert.ok((await p.text("gw-foot-sum")).includes("31,500"), "2 lots of 500 at 31.50");
    await p.type(PRICE, 30);
    await steer({ step: 1 });
    await sleep(3400);
    assert.equal(await p.js(`return document.querySelector("${PRICE}").value`), "30", "a typed price stays while the market moves");
    await p.click("#gw-sl-chips button:nth-child(1)");
    assert.equal(await p.js(`return document.getElementById("gw-sl").value`), "7500");
    assert.ok((await p.text("gw-sl-at")).includes("22.50"), await p.text("gw-sl-at"));
    await p.type("#gw-target", 10000);
    assert.ok((await p.text("gw-target-at")).includes("40"), await p.text("gw-target-at"));
    await p.until(`/Most you can lose/i.test(document.getElementById("gw-risk").innerText)`, "the risk");
    await p.click("#gw-sim");
    await p.until(`document.getElementById("gw-backdrop").hidden`, "it to close");
    const o = await last("execute"), l = o.legs[0];
    assert.deepEqual([o.book, l.side, l.qty, l.entry, l.entry_typed, o.sl_gd, o.target_gd, l.instrument.lot_size, o.legs.length], ["stocks", "buy", 1000, 30, true, -7500, 10000, 500, 1]);
    await p.until(`document.querySelector("#simlab-positions .simlab-pos.fresh")`, "the trade in the Stocks simulator");
    assert.deepEqual([await p.js(`return document.querySelector(".app").dataset.current`), await p.js(AREA)], ["simulation", "stocks"]);
    const card = (sel) => p.js(`return document.querySelector(".simlab-pos.fresh ${sel || ""}").innerText`);
    let t = await card();
    assert.ok(/RELIANCE 29 DEC 2960 CALL/.test(t) && /2 \(1,000\)/.test(t) && !/nifty/i.test(t), t);
    await p.until(`(() => { const r=document.querySelector(".simlab-pos.fresh").getBoundingClientRect(); return r.height>0 && r.top<innerHeight; })()`, "the page to scroll to it");
    await p.type('.simlab-pos.fresh [data-f="sl"]', -5000);
    await p.click('.simlab-pos.fresh [data-act="save_levels"]');
    await p.until(`document.querySelector('.simlab-pos.fresh [data-f="tag"]').innerText.includes("set by you")`, "the new stop");
    assert.equal((await last("set_levels")).sl_gd, -5000);
    await p.click('.simlab-pos.fresh [data-act="exit_position"]');
    await p.until(`document.querySelector("#simlab-positions").innerText.includes("Closed") || !document.querySelector(".simlab-pos.fresh")`, "it to close");
    await p.click("#simlab-undo");
    await p.until(`document.querySelector(".simlab-pos.fresh .is-open")`, "it to come back");
    assert.ok((await seen()).sent.filter((x) => x.action !== "preview").every((x) => x.book === "stocks"), "nothing went to the index simulator");
    p.close();
  }],
  ["a stock order that waits for the stock's price", async () => {
    const p = await ready();
    await p.search("RELIANCE 2960", "sell");
    await p.until(`document.querySelector("${PRICE}").value === "31.5"`, "the price");
    await p.js(`const g=document.getElementById("gw-use-gtt"); g.checked=true; g.dispatchEvent(new Event("change",{bubbles:true})); document.getElementById("gw-gtt-value").value="3000"; document.getElementById("gw-gtt-type").value="spot_above"`);
    assert.ok((await p.text("gw-sim")).includes("open later"));
    await p.click("#gw-sim");
    await p.until(`document.getElementById("gw-backdrop").hidden`, "it to close");
    const g = await last("place_gtt");
    assert.deepEqual([g.book, g.trigger_type, g.trigger_value, g.side, g.qty, g.instrument.ws_code], ["stocks", "spot_above", 3000, "sell", 500, "NFO:80006"]);
    await p.until(`/RELIANCE/.test(document.getElementById("simlab-gtt-table").innerText)`, "the waiting order on the page");
    p.close();
  }],
  ["shares of a stock go to the Stocks simulator, an index order from the Stocks side to F&O's", async () => {
    const p = await ready({ page: "stockchain" });
    assert.equal(await p.js(AREA), "stocks");
    await p.search("RELIANCE INDUSTRIES", "buy");
    await p.until(`document.querySelector("${PRICE}").value === "2955"`, "the price");
    await p.type(LOTS, 10);
    await p.click("#gw-sim");
    await p.until(`document.querySelector("#simlab-positions .simlab-pos.fresh")`, "the shares");
    assert.equal((await last("execute")).legs[0].qty, 10);
    await p.js(`const d=deskApp.ui.data, r=d.chain[Math.floor(d.chain.length/2)]; deskTrade.openGateway({title:"Test", source:"chain", legs:[{kind:"U",side:"inverse",strike:r.strike,expiry:d.chain_expiry||d.expiry,units:1}]})`);
    await p.until(`!document.getElementById("gw-sim").disabled && document.getElementById("gw-verdict").innerText.includes("checker would")`, "the index order");
    await p.click("#gw-sim");
    await p.until(`document.getElementById("gw-backdrop").hidden`, "it to close");
    await p.until(`document.querySelector("#simlab-positions .simlab-pos") && !/RELIANCE/.test(document.getElementById("simlab-positions").innerText)`, "the index trade alone");
    assert.equal(await p.js(AREA), "fno");
    p.close();
  }],
  ["another index's option: quantity, a typed price, stop and target, place, see it, change the stop, exit", async () => {
    const p = await ready();
    await p.search("BANKNIFTY 59500", "buy");
    await p.until(`document.querySelector("${PRICE}").value === "410.5"`, "the price");
    await p.until(`document.getElementById("gw-sub").innerText.includes("1 lot is 30")`, "Bank Nifty's lot");
    await p.click("#gw-legs .gw-step button:last-child");
    assert.ok((await p.text("gw-foot-sum")).includes("24,630"), "2 lots of 30 at 410.50");
    await p.type(PRICE, 400);
    await steer({ step: 1 });
    await sleep(3400);
    assert.equal(await p.js(`return document.querySelector("${PRICE}").value`), "400", "a typed price stays while the market moves");
    assert.ok((await p.text("gw-legs")).includes("Typed"));
    await p.click("#gw-sl-chips button:nth-child(1)");
    assert.equal(await p.js(`return document.getElementById("gw-sl").value`), "6000");
    assert.ok((await p.text("gw-sl-at")).includes("300"), await p.text("gw-sl-at"));
    await p.type("#gw-target", 6000);
    assert.ok((await p.text("gw-target-at")).includes("500"));
    await p.click("#gw-sim");
    await p.until(`document.getElementById("gw-backdrop").hidden`, "it to close");
    const o = await last("outright_execute");
    assert.deepEqual([o.side, o.qty, o.price, o.price_typed, o.sl_rs, o.target_rs, o.sl_price, o.target_price, o.instrument.lot_size], ["buy", 60, 400, true, 6000, 6000, 300, 500, 30]);
    await p.until(`document.querySelector("#ox-list .ox-trade.fresh")`, "the trade on the Simulation page");
    assert.equal(await p.js(`return document.querySelector(".app").dataset.current`), "simulation");
    assert.equal(await p.js(AREA), "fno");
    let t = await p.js(`return document.querySelector("#ox-list .ox-trade.fresh").innerText`);
    assert.ok(/BANKNIFTY 29 DEC 59500 PUT/.test(t) && /Bought 60/.test(t) && /300/.test(t) && /500/.test(t), t);
    assert.ok(await p.js(`const r=document.querySelector(".ox-trade.fresh").getBoundingClientRect(); return r.height>0`));
    // the stop: a wrong side is refused in place, a right one is saved
    await p.js(`[...document.querySelectorAll(".ox-trade.fresh .ox-acts button")][0].click()`);
    await p.type(".ox-trade.fresh .ox-edit label:nth-of-type(1) input", 700);
    await p.js(`[...document.querySelectorAll(".ox-trade.fresh .ox-edit-acts button")][1].click()`);
    assert.ok((await p.js(`return document.querySelector(".ox-trade.fresh .ox-err").innerText`)).includes("below"));
    await p.type(".ox-trade.fresh .ox-edit label:nth-of-type(1) input", 350);
    await p.js(`[...document.querySelectorAll(".ox-trade.fresh .ox-edit-acts button")][1].click()`);
    await p.until(`document.querySelector(".ox-trade.fresh .ox-levels") && document.querySelector(".ox-trade.fresh .ox-levels").innerText.includes("350")`, "the new stop");
    await p.click(".ox-trade.fresh .ox-exit");
    await p.until(`document.querySelector(".ox-trade.fresh.done")`, "it to close");
    assert.ok((await p.js(`return document.querySelector(".ox-trade.fresh.done").innerText`)).includes("You closed it"));
    p.close();
  }],
  ["an old price says so and holds the order until you choose", async () => {
    const p = await ready();
    await p.search("RELIANCE 2960", "buy");
    await p.until(`document.getElementById("gw-quote").innerText.includes("Live")`, "a live price");
    await steer({ old: 90 });
    await p.until(`document.getElementById("gw-quote").innerText.includes("Old price")`, "the old price state", 6000);
    assert.ok(await p.js(`return document.getElementById("gw-sim").disabled`));
    assert.ok((await p.text("gw-foot-sum")).includes("Waiting for a fresh price"));
    await p.click("#gw-quote .linkish");
    assert.ok(!(await p.js(`return document.getElementById("gw-sim").disabled`)), "the price you chose can be traded");
    await p.click("#gw-legs .linkish");
    assert.ok(await p.js(`return document.getElementById("gw-sim").disabled`), "following the market waits again");
    await steer({ old: 0 });
    await p.until(`document.getElementById("gw-quote").innerText.includes("Live")`, "live again", 6000);
    p.close();
  }],
  ["a failed read keeps the last price, says how old, and tries again", async () => {
    const p = await ready();
    await p.search("RELIANCE 2960", "buy");
    await p.until(`document.getElementById("gw-quote").innerText.includes("Live")`, "a live price");
    await steer({ fail: "timed out" });
    await p.until(`document.getElementById("gw-quote").innerText.includes("Old price")`, "the old price state", 6000);
    const t = await p.text("gw-quote");
    assert.ok(/31\.50/.test(t) && /Last read at \d\d:\d\d:\d\d/.test(t), t);
    await steer({ fail: "" });
    await p.until(`document.getElementById("gw-quote").innerText.includes("Live")`, "live again", 6000);
    p.close();
  }],
  ["no price at all: type one", async () => {
    const p = await ready();
    await steer({ fail: "No live broker feed connected" });
    await p.search("RELIANCE 2960", "buy");
    await p.until(`document.getElementById("gw-quote").innerText.includes("No price")`, "the no price state");
    assert.ok(await p.js(`return document.getElementById("gw-sim").disabled`));
    await p.type(PRICE, 28);
    assert.ok(!(await p.js(`return document.getElementById("gw-sim").disabled`)));
    await p.click("#gw-sim");
    await p.until(`document.getElementById("gw-backdrop").hidden`, "it to close");
    assert.equal((await last("execute")).legs[0].entry, 28);
    p.close();
  }],
  ["after 15:30 the order box says that orders ended and the price still moves", async () => {
    const p = await ready();
    await steer({ market_open: false, prices_open: true });
    await p.search("RELIANCE 2960", "buy");
    await p.until(`document.getElementById("gw-quote").innerText.includes("Orders ended")`, "orders ended");
    assert.ok(/still moving until 15:45/.test(await p.text("gw-quote")));
    p.close();
  }],
  ["market closed and yesterday's close are named", async () => {
    const p = await ready();
    await steer({ market_open: false });
    await p.search("RELIANCE 2960", "buy");
    await p.until(`document.getElementById("gw-quote").innerText.includes("Market closed")`, "closed");
    assert.ok(!(await p.js(`return document.getElementById("gw-sim").disabled`)));
    await steer({ market_open: true, stream: "close" });
    await p.until(`document.getElementById("gw-quote").innerText.includes("Last close")`, "last close", 6000);
    assert.ok(await p.js(`return document.getElementById("gw-sim").disabled`));
    p.close();
  }],
  ["shares, another index and an unknown lot size", async () => {
    const p = await ready();
    await p.search("RELIANCE INDUSTRIES", "buy");
    await p.until(`document.getElementById("gw-quote").innerText.includes("2,955")`, "the share price");
    assert.ok((await p.text("gw-legs")).includes("Shares"));
    await p.type(LOTS, 10);
    assert.ok((await p.text("gw-foot-sum")).includes("29,550"));
    await p.click("#gw-close");
    await p.search("BANKNIFTY 59500", "sell");
    await p.until(`document.getElementById("gw-sub").innerText.includes("1 lot is 30")`, "Bank Nifty's lot");
    const t = await p.text("gw-risk");
    assert.ok(/You receive/.test(t) && /Breaks even at/.test(t), t);
    await p.type("#gw-sl", 3000);
    assert.ok((await p.text("gw-sl-at")).includes("510"), await p.text("gw-sl-at"));   // sold at 410.5, 100 points a unit against it
    await p.click("#gw-close");
    await p.search("ZYDUS", "buy");
    await p.until(`document.getElementById("gw-sub").innerText.includes("Lot size not known")`, "the note");
    assert.ok((await p.text("gw-legs")).includes("Quantity"));
    p.close();
  }],
  ["an order on the desk's own index: real lot size, risk, verdict, no GTT carried over", async () => {
    const p = await ready();
    const go = `const d=deskApp.ui.data, r=d.chain[Math.floor(d.chain.length/2)]; deskTrade.openGateway({title:"Test", source:"chain", legs:[{kind:"U",side:"inverse",strike:r.strike,expiry:d.chain_expiry||d.expiry,units:1}]})`;
    await p.js(go);
    await p.until(`document.getElementById("gw-verdict").innerText.includes("checker would")`, "the verdict");
    assert.ok((await p.text("gw-sub")).includes("1 lot is 65") && (await p.text("gw-legs")).includes("65 units"));
    assert.equal((await last("preview_basket")).unit_multiple, 65);
    assert.ok(Number(await p.js(`return document.getElementById("gw-sl").value`)) > 0, "a stop is suggested");
    await p.js(`const g=document.getElementById("gw-use-gtt"); g.checked=true; g.dispatchEvent(new Event("change"))`);
    assert.ok((await p.text("gw-sim")).includes("open later"));
    await p.click("#gw-close");
    await p.js(go);
    assert.equal(await p.js(`return document.getElementById("gw-use-gtt").checked`), false);
    await p.until(`document.getElementById("gw-verdict").innerText.includes("checker would")`, "the verdict");
    await p.click("#gw-sim");
    await p.until(`document.getElementById("gw-backdrop").hidden`, "it to close");
    const o = await last("execute");
    assert.deepEqual([o.unit_multiple, o.legs.length, o.sl_gd < 0, o.target_gd > 0], [65, 1, true, true]);
    await p.until(`document.querySelector("#simlab-positions .simlab-pos")`, "the trade");
    p.close();
  }],
  ["a simulated stock option from the stock chain, on a phone: nothing runs off the side", async () => {
    const p = await ready({ w: 390, h: 844, theme: "dark" });
    const v = await fetch(URL_ + "data/stock_chain?symbol=RELIANCE&mode=sim&spot=2950&iv=30&strikes=2").then((r) => r.json());
    await p.js(`deskTrade.openOutright(${JSON.stringify(v.rows[2].ce.instrument)}, "buy")`);
    await p.until(`document.getElementById("gw-quote").innerText.includes("Simulated")`, "the simulated price");
    const wide = await p.js(`return [...document.querySelectorAll("#gw-backdrop *")].filter(e=>e.getClientRects().length && e.getBoundingClientRect().right>innerWidth+1).length`);
    assert.equal(wide, 0);
    const small = await p.js(`return [...document.querySelectorAll("#gw-backdrop button")].filter(e=>e.getClientRects().length && !e.classList.contains("linkish") && e.getBoundingClientRect().height<32).map(e=>e.innerText).join("|")`);
    assert.equal(small, "");
    // the server's levels and chances for it, from its own IV
    await p.until(`/Chance of profit/i.test(document.getElementById("gw-verdict").innerText)`, "the chances");
    assert.ok(/No model has passed the test for stocks/.test(await p.text("gw-verdict")));
    assert.ok(Number(await p.js(`return document.getElementById("gw-sl").value`)) > 0 && /The stock normally moves about/.test(await p.js(`return document.getElementById("gw-levels-note").textContent`)), "a stop is suggested, and why");
    await p.click("#gw-sl-chips button:last-child");
    assert.ok(/only you close it/.test(await p.text("gw-sl-at")), "None takes the stop off");
    await p.click("#gw-sim");
    await p.until(`document.querySelector("#simlab-positions .simlab-pos.fresh")`, "the trade");
    assert.equal((await last("execute")).sl_gd, null);
    assert.ok((await p.js(`return document.documentElement.scrollWidth`)) <= 390, "the simulator fits the phone");
    p.close();
  }],
]);
