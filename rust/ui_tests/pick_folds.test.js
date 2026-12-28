// The daily picks in the Stocks simulator and on Option trades: one fold for each list, your own trades in sight.
// Needs a desk with an empty Stocks simulator. PAGE_URL: a stand-in in front of it, or the desk itself.
"use strict";
const { open, run } = require("./page");
const URL = process.env.PAGE_URL || "http://127.0.0.1:8801/";
const ok = (c, m) => { if (!c) throw new Error(m || "not so"); };
const post = (p, b) => p.js(`const r=await fetch("/data/simlab",{method:"POST",headers:{"Content-Type":"application/json"},body:JSON.stringify(${JSON.stringify(b)})}); const v=await r.json(); if(!r.ok) throw new Error(JSON.stringify(v)); return v;`);
const option = (sym, strike, opt) => ({ symbol: `${sym}-Jan2027-${strike}-${opt}`, underlying: sym, exchange: "NFO", instrument_type: "OPTION", strike, option_type: opt, expiry: "2027-01-25", ws_code: `NFO:${sym}${strike}${opt}`, lot_size: 100 });
async function trade(p, title, sym, strike, opt, entry, now) {
  const v = await post(p, { action: "outright_execute", title, side: "buy", qty: 100, price: entry, price_typed: true, instrument: option(sym, strike, opt), advice: { side: "up" } });
  await post(p, { action: "outright_price", trade_id: v.trade_id, price: now });
  return v.trade_id;
}
const box = "#simlab-positions", sum = (k) => `document.querySelector('${box} details[data-picks="${k}"] summary').innerText`;

run([
  ["each list of picks is one row with its count and result, and your own trade stays in sight", async () => {
    const p = await open(URL, { page: "simulation" });
    try {
      await p.until(`window.deskSetArea`);
      const mine = await trade(p, "Buy ABB", "ABB", 5000, "CE", 50, 60);
      const a = await trade(p, "Picker · INFY · IT · long call", "INFY", 1500, "CE", 40, 30);
      await trade(p, "Picker · TCS · IT · long call", "TCS", 3000, "CE", 40, 45);
      await trade(p, "Learned picker · INFY · IT · long call", "INFY", 1500, "CE", 41, 30);
      await p.js(`deskSetArea("stocks"); deskShowPage("simulation");`);
      await p.until(`document.querySelectorAll("${box} details[data-picks]").length === 2`, "two folds");
      ok(await p.js(`return document.getElementById("simlab-pos-${mine}").parentElement.id === "simlab-positions"`), "your own trade is outside the folds");
      ok(!(await p.js(`return [...document.querySelectorAll("${box} details[data-picks]")].some((d) => d.open)`)), "the folds start closed");
      const rule = await p.js(`return ${sum("rule")}`), learned = await p.js(`return ${sum("learned")}`);
      ok(/Today's rule/.test(rule) && /2 daily picks/.test(rule) && /1 at a loss/.test(rule) && /1 also in the other list/.test(rule) && /500/.test(rule), rule);
      ok(/2 with no stop/.test(rule), "trades with no stop are counted: " + rule);
      ok(/Learned ranking/.test(learned) && /1 daily pick,/.test(learned) && /1,100/.test(learned), learned);

      await post(p, { action: "outright_levels", trade_id: a, sl_price: 20 });
      await p.js(`deskApp.loadStockLab()`);
      await p.until(`/1 with no stop/.test(${sum("rule")})`, "one of them has a stop now");

      // open it, move a price: the row follows, the fold stays open, the trade's buttons work
      await p.js(`document.querySelector('${box} details[data-picks="rule"] summary').click()`);
      await p.until(`document.getElementById("simlab-pos-${a}").offsetParent`, "the pick in its fold");
      await post(p, { action: "outright_price", trade_id: a, price: 70 });
      await p.js(`deskApp.loadStockLab()`);
      await p.until(`/3,500/.test(${sum("rule")}) && /0 at a loss/.test(${sum("rule")})`, "the row to follow the price");
      ok(await p.js(`return document.querySelector('${box} details[data-picks="rule"]').open`), "it stays open");
      await p.js(`document.querySelector('#simlab-pos-${a} button[data-act="exit_position"]').click()`);
      await p.until(`/1 daily pick,/.test(${sum("rule")})`, "one left after the exit");
      ok(await p.js(`return document.querySelector('${box} details[data-picks="rule"]').open`), "still open after the list is drawn again");

      // Option trades: the same folds
      await p.js(`deskShowPage("optiontrades")`);
      await p.until(`document.querySelectorAll("#trd-page details[data-open-book]").length === 2`, "two folds on Option trades");   // the same option as the one just marked up, so it gains too
      ok(/Learned ranking 1 open, 0 at a loss/.test(await p.js(`return document.querySelector('#trd-page details[data-open-book="learned"] summary').innerText.replace(/\\s+/g, " ")`)), "the row's words");
      ok(!p.errors.length, p.errors.join("\n"));
    } finally { p.close(); }
  }],
]);
