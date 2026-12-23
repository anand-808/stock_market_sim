"use strict";
// node check.js SHOTS.json: the real page against running desks: every state of the plan, and what the buttons do.
const fs = require("fs"), assert = require("assert"), { draw } = require("./page.js");
const S = JSON.parse(fs.readFileSync(process.argv[2], "utf8")), at = (s) => Date.parse(s);
const only = (part, f) => (u, v) => (u.includes(part) ? f(v) : v);
(async () => {
  const page = async (s, o = {}) => draw(Object.assign({ base: s.base, at: at(s.at), phone: false }, o));
  let r = await page(S.morning);
  assert(/3 stocks to buy today if they cross their price/.test(r.html) && /has not passed the reviewer/.test(r.html) && /₹51,000/.test(r.html));
  assert(!/undefined|NaN|\[object/.test(r.html), "a hole in the page");
  // the evening before: the plan is for the next session
  r = await page(S.morning, { at: at("2026-11-20T19:30:00+05:30") });
  assert(/3 stocks to buy on Mon 23 Nov/.test(r.html));
  r = await page(S.live);
  assert(/1 bought, 2 waiting/.test(r.html) && /Prices read at 11:15 AM, again every 5 minutes/.test(r.html) && /From earlier mornings/.test(r.html));
  const watch = r.html.slice(r.html.indexOf("Watch only"));
  assert(!/>CIPLA</.test(watch) && !/>PERSISTENT</.test(watch), "a stock with a plan is on the watch list too");
  // a row opens and closes, the buttons lead to the stock
  const id = /data-row="([^"]+)"/.exec(r.html)[1];
  await r.press({ row: id }); assert(/brk-more/.test(r.page.innerHTML)); await r.press({ row: id }); assert(!/brk-more/.test(r.page.innerHTML));
  await r.press({ act: "chain", sym: "TCS" }); await r.press({ act: "chart", sym: "TCS" });
  assert.deepStrictEqual(r.opened, [["open", "TCS"], ["open", "TCS", "graph"]]);
  await r.press({ tab: "days" }); assert(/6 of 9 plans bought/.test(r.page.innerHTML) && /Too late/.test(r.page.innerHTML));
  await r.press({ tab: "calls" }); assert(/The lists beat picking any stock/.test(r.page.innerHTML));
  await r.press({ tab: "plan" }); assert(/1 bought, 2 waiting/.test(r.page.innerHTML));
  r = await page(S.none, { phone: true }); assert(/No stock to buy today/.test(r.html) && /No stock is strong enough/.test(r.html));
  // no plan yet, or the other server away: the lists as before
  r = await page(S.live, { change: only("breakout_plan", () => ({ ready: false, why: "no breakout plan has been written on this machine yet" })) });
  assert(/could jump in the next 5 sessions/.test(r.html)); await r.press({ tab: "days" }); assert(/No morning plan yet/.test(r.page.innerHTML));
  // the states no replayed day shows, and a name with an ampersand
  for (const [state, more, want] of [["late", { opened: 4010 }, /It opened at 4,010, past the 3,997 limit/], ["void", {}, /adjusted/], ["missed", {}, /did not cross/], ["stop", { entry: 3939, entry_day: "2026-11-23", entry_at: "09:20", exit: 3764, exit_day: "2026-11-23", exit_at: "10:20", result_pct: -4.5 }, /Sold at the stop, 3,764, 10:20 AM today/], ["time", { entry: 3939, entry_day: "2026-11-23", exit: 3900, exit_day: "2026-12-07", result_pct: -1.1 }, /Sold after 10 sessions/], ["target", { entry: 3939, entry_day: "2026-11-23", exit: 4289, exit_day: "2026-11-24", result_pct: 8.8 }, /Sold at the target, 4,289/]]) {
    r = await page(S.live, { change: only("breakout_plan", (v) => { Object.assign(v.plans[0], { symbol: "M&M" }, more, { state }); return v; }) });
    assert(want.test(r.html), state); assert(r.html.includes("M&amp;M") && !r.html.includes("M&M<") && !/undefined|NaN/.test(r.html), state);
  }
  console.log("page: all checks passed");
})().catch((e) => { console.error(e); process.exit(1); });
