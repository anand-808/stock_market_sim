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
  ["quantity, a typed price, stop and target, place, see it, change the stop, exit", async () => {
    const p = await ready();
    await p.search("RELIANCE 2960", "buy");
    await p.until(`document.querySelector("${PRICE}").value === "31.5"`, "the price");
    await p.click("#gw-legs .gw-step button:last-child");
    assert.ok((await p.text("gw-foot-sum")).includes("31,500"), "2 lots of 500 at 31.50");
    await p.type(PRICE, 30);
    await steer({ step: 1 });
    await sleep(3400);
    assert.equal(await p.js(`return document.querySelector("${PRICE}").value`), "30", "a typed price stays while the market moves");
    assert.ok((await p.text("gw-legs")).includes("Typed"));
    await p.click("#gw-sl-chips button:nth-child(1)");
    assert.equal(await p.js(`return document.getElementById("gw-sl").value`), "7500");
    assert.ok((await p.text("gw-sl-at")).includes("22.50"), await p.text("gw-sl-at"));
    await p.type("#gw-target", 10000);
    assert.ok((await p.text("gw-target-at")).includes("40"));
    await p.click("#gw-sim");
    await p.until(`document.getElementById("gw-backdrop").hidden`, "it to close");
    const o = await last("outright_execute");
    assert.deepEqual([o.side, o.qty, o.price, o.price_typed, o.sl_rs, o.target_rs, o.sl_price, o.target_price, o.instrument.lot_size], ["buy", 1000, 30, true, 7500, 10000, 22.5, 40, 500]);
    await p.until(`document.querySelector("#ox-list .ox-trade.fresh")`, "the trade on the Simulation page");
    assert.equal(await p.js(`return document.querySelector(".app").dataset.current`), "simulation");
    let t = await p.js(`return document.querySelector("#ox-list .ox-trade.fresh").innerText`);
    assert.ok(/RELIANCE 29 DEC 2960 CALL/.test(t) && /Bought 1,000/.test(t) && /22\.50/.test(t) && /40/.test(t), t);
    assert.ok(await p.js(`const r=document.querySelector(".ox-trade.fresh").getBoundingClientRect(); return r.height>0`));
    // the stop: a wrong side is refused in place, a right one is saved
    await p.js(`[...document.querySelectorAll(".ox-trade.fresh .ox-acts button")][0].click()`);
    await p.type(".ox-trade.fresh .ox-edit label:nth-of-type(1) input", 99);
    await p.js(`[...document.querySelectorAll(".ox-trade.fresh .ox-edit-acts button")][1].click()`);
    assert.ok((await p.js(`return document.querySelector(".ox-trade.fresh .ox-err").innerText`)).includes("below"));
    await p.type(".ox-trade.fresh .ox-edit label:nth-of-type(1) input", 25);
    await p.js(`[...document.querySelectorAll(".ox-trade.fresh .ox-edit-acts button")][1].click()`);
    await p.until(`document.querySelector(".ox-trade.fresh .ox-levels") && document.querySelector(".ox-trade.fresh .ox-levels").innerText.includes("25")`, "the new stop");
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
    assert.equal((await last("outright_execute")).price, 28);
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
    await p.click("#gw-sim");
    await p.until(`document.querySelector("#ox-list .ox-trade.fresh")`, "the trade");
    p.close();
  }],
]);
