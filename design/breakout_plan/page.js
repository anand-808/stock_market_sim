"use strict";
// The desk's own Breakouts page (rust/ui_static/plan.js and areas.js) without a browser: it runs them against a desk at
// `base`, at the hour `at`, on a tab, and gives back the HTML they wrote.
const fs = require("fs"), path = require("path"), vm = require("vm");
const ui = path.join(__dirname, "../../rust/ui_static");

async function draw({ base, at, phone, tab, change }) {
  const boxes = new Map();
  const el = (id) => {
    if (!boxes.has(id)) boxes.set(id, { id, innerHTML: "", textContent: "", hidden: false, dataset: {}, style: {}, on: {}, classList: { add() {}, remove() {}, toggle() {} }, addEventListener(k, f) { this.on[k] = f; }, querySelector: () => el(id + ">"), querySelectorAll: () => [], contains: () => false, setAttribute() {}, appendChild() {} });
    return boxes.get(id);
  };
  el("app").dataset.current = "breakouts";
  const errors = [], pages = {};
  const window = { matchMedia: () => ({ matches: phone, addEventListener() {} }), deskOnShow: pages, deskStocks: { open: (...a) => errors.push(["open", ...a]) } };
  const D = class extends Date { constructor(...a) { super(...(a.length ? a : [at])); } static now() { return at; } };
  const box = { window, document: { getElementById: el, addEventListener() {}, hidden: false, querySelectorAll: () => [], querySelector: () => null, body: el("body") }, setInterval() {}, setTimeout, clearTimeout, console, URLSearchParams, Date: D,
    MutationObserver: class { observe() {} }, Map, Set, fetch: async (u) => { const r = await fetch(base + u); const v = await r.json(); return { ok: r.ok, status: r.status, statusText: r.statusText, json: async () => (change ? change(u, v) : v) }; } };
  vm.createContext(box);
  for (const f of ["plan.js", "areas.js"]) vm.runInContext(fs.readFileSync(path.join(ui, f), "utf8"), box, { filename: f });
  const page = el("brk-page"), done = async (word) => { for (let i = 0; i < 400; i++) { if (page.innerHTML && !/Loading…/.test(page.innerHTML) && (!word || page.innerHTML.includes(word))) return; await new Promise((r) => setTimeout(r, 20)); } throw new Error("the page did not draw"); };
  await done();
  const press = async (dataset) => { await page.on.click({ target: { closest: () => ({ dataset }) } }); await done(); };
  if (tab && tab !== "plan") await press({ tab });
  return { html: page.innerHTML, press, page, opened: errors };
}
module.exports = { draw, ui };
