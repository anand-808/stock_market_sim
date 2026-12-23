"use strict";
// node build.js OUT SHOTS.json: one HTML file a picture of the real page, read from desks with recorded data, with the desk's own frame (rust/ui_static) around the page. shoot.py draws them.
const fs = require("fs"), path = require("path");
const here = __dirname, ui = path.join(here, "../../rust/ui_static"), out = process.argv[2];
const { draw } = require("./page.js");
const index = fs.readFileSync(path.join(ui, "index.html"), "utf8");
// the frame's own CSS for one width: the drawing program reads no width rules, so they are settled here
function css(w) {
  const t = (fs.readFileSync(path.join(ui, "style.css"), "utf8")).replace(/\/\*[\s\S]*?\*\//g, "");
  let o = "", i = 0;
  while (i < t.length) {
    const a = t.indexOf("@media", i);
    if (a < 0) { o += t.slice(i); break; }
    o += t.slice(i, a);
    const b = t.indexOf("{", a), q = t.slice(a + 6, b);
    let d = 1, j = b + 1;
    for (; d; j++) d += t[j] === "{" ? 1 : t[j] === "}" ? -1 : 0;
    const max = /max-width:\s*(\d+)px/.exec(q), min = /min-width:\s*(\d+)px/.exec(q);
    if ((max || min) && !/pointer|hover|prefers/.test(q) && (!max || w <= +max[1]) && (!min || w >= +min[1])) o += t.slice(b + 1, j - 1);
    i = j;
  }
  return o.replace(/(^|[\s,>}])button(?=[\s.,:{\[])/g, "$1.bt").replace(/repeat\(auto-fit, minmax\(120px, 1fr\)\)/g, "repeat(4, 1fr)");
}
const cut = (a, b) => index.slice(index.indexOf(a), index.indexOf(b) + b.length);
const nav = cut('<nav id="side-nav"', "</nav>").replace(/<div data-area-nav="fno">[\s\S]*?<\/div>\s*(?=<div class="nav-group"><span)/, "").replace(/<div data-area-nav="stocks" hidden>/, '<div data-area-nav="stocks">')
  .replace(/<span data-side="fno">[\s\S]*?<\/span>/g, "").replace(/<span id="[^"]*badge" class="badge-count" hidden>0<\/span>/g, "").replace(/aria-selected="false">Stocks/, 'aria-selected="true">Stocks').replace(/aria-selected="true">F&amp;O/, 'aria-selected="false">F&amp;O')
  .replace('class="nav-item" data-go="breakouts"', 'class="nav-item on" data-go="breakouts"').replace(/src="\/logo\.svg"/, `src="file://${ui}/logo.svg"`);
const fix = `html, body { margin: 0; padding: 0; background: var(--page); } .top { position: static; background: var(--page); } .nav-item.on { background: var(--accent-wash); color: var(--accent-text); font-weight: 650; }
  .side-nav { position: static !important; transform: none !important; } .seg span { border-radius: 9px; font-weight: 550; padding: 7px 14px; color: var(--text-secondary); text-align: center; font-size: 14px; } .seg span.on { background: var(--accent-wash); color: var(--accent-text); }
  p { margin: 0; } .tag { display: inline-block !important; line-height: 1.45; } .area { display: flex; } .area .bt { flex: 1 1 0; width: 50%; text-align: center; line-height: 38px; } .dock .area .bt { line-height: 46px; } .find { flex: none; }
  .app, .viz-root, main, #brk-page, .pl-col, .card, .card.flat, .brand { display: block; } .viz-root { padding-top: 0; width: auto; }
  main > * + *, #brk-page > * + *, .pl-col > * + * { margin-top: 14px; } .card > * + * { margin-top: 10px; } .card.dday > * + *, .card.flat > * + * { margin-top: 6px; } .card.dday > .dr { margin-top: 0; } .top + main { margin-top: 12px; }`;
// nested flex and grid boxes take the drawing program minutes, so the outer ones are plain blocks here
const wide = `.app { position: relative; } .side-nav { position: absolute !important; left: 0; top: 0; width: 236px; height: 2600px; box-sizing: border-box; display: block; } .nav-foot { display: none; } .viz-root { margin-left: 236px; }
  .pl-cols { display: block; } .pl-cols:after { content: ""; display: block; clear: both; } .pl-col { float: left; width: 578px; } .pl-col + .pl-col { float: right; width: 362px; margin: 0; } .side-nav .nav-item { display: block; width: 211px; box-sizing: border-box; height: 42px; min-height: 0; padding: 0 12px; line-height: 40px; margin: 0 0 2px; } .nav-item > svg { display: inline-block; vertical-align: -5px; margin-right: 12px; } .nav-item > span { display: inline; } [data-area-nav] { display: block; }`;
const icon = (d) => `<svg class="ico" viewBox="0 0 24 24">${d}</svg>`;
function page({ w, theme, body }) {
  const phone = w < 960, ex = '<span class="tag warn">Replay of November</span>';
  const top = phone ? `<header class="top"><span class="find" style="padding:0 8px 0 4px">${icon('<path d="M4 6h16M4 12h16M4 18h16"/>')}</span><div class="brand"><div class="h1">Breakouts</div></div>${ex}<span class="find" style="padding:0 4px 0 8px">${icon('<circle cx="11" cy="11" r="6.5"/><path d="M16 16l4.5 4.5"/>')}</span></header>`
    : `<header class="top"><div class="brand"><div class="h1">Breakouts</div></div><div style="flex:0 1 470px;border:1px solid var(--border);border-radius:999px;background:var(--surface-1);padding:9px 16px;color:var(--text-muted)">Search a stock, index or option (e.g. NIFTY 25000 CE)</div>${ex}</header>`;
  const main = `<div class="viz-root" ${phone ? 'style="padding-bottom:12px"' : ""}>${top}<main><section id="brk-page">${body}</section></main></div>`;
  return `<!doctype html><html data-theme="${theme}"><head><meta charset="utf-8"><style>@page { size: ${w}px 6000px; margin: 0; background: ${theme === "dark" ? "#0f0f10" : "#f5f6f8"}; }${css(w)}${fix}${phone ? "" : wide}</style></head><body><div class="app" data-area="stocks" data-current="breakouts">${phone ? "" : nav}${main}</div></body></html>`;
}
const dock = (theme) => `<!doctype html><html data-theme="${theme}"><head><meta charset="utf-8"><style>@page { size: 390px 63px; margin: 0; }${css(390)}${fix}.dock{position:static}</style></head><body><div class="dock"><div class="area"><button aria-selected="true">Stocks</button><button aria-selected="false">F&amp;O</button></div></div></body></html>`;
// a chat message as a phone shows it; not Telegram's own look
const chat = (theme, texts) => `<!doctype html><html data-theme="${theme}"><head><meta charset="utf-8"><style>@page { size: 390px 6000px; margin: 0; background: ${theme === "dark" ? "#0f0f10" : "#f5f6f8"}; }${css(390)}${fix}
  .msg { margin: 12px 44px 0 14px; padding: 12px 14px; background: var(--surface-1); border: 1px solid var(--border); border-radius: 16px 16px 16px 4px; white-space: pre-wrap; font-size: 14px; line-height: 1.42; } .msg b { display: block; } .at { margin: 4px 0 0 18px; font-size: 11px; color: var(--text-muted); }</style></head><body>
  <div style="padding:16px 14px;border-bottom:1px solid var(--border);font-weight:700;font-size:18px">Option Desk <span class="tag warn">Replay of November</span></div>${texts.map(([t, when]) => `<div class="msg">${t.replace(/^(.*)\n/, "<b>$1</b>")}</div><div class="at">${when}</div>`).join("")}</body></html>`;
const ink = (html, theme) => html.replace(/<svg class="ico"/g, `<svg class="ico" width="20" height="20" fill="none" stroke="${theme === "dark" ? "#c4c6d0" : "#44475b"}" stroke-width="1.8" stroke-linecap="round" stroke-linejoin="round"`);
fs.mkdirSync(out, { recursive: true });
// the drawing program gives a button no height, so in the pictures a button is a span with the button's rules
const flat = (html) => html.replace(/<button([^>]*?)class="/g, '<span$1class="bt ').replace(/<button(?![^>]*class=)/g, '<span class="bt"').replace(/<\/button>/g, "</span>");
const put = (name, html) => fs.writeFileSync(path.join(out, name + ".html"), flat(ink(html, name.split("-").pop())));
// one desk each for a morning before the open, a day in the session, and a morning without a plan
const SHOTS = JSON.parse(fs.readFileSync(process.argv[3], "utf8"));
(async () => {
  const body = async (s, phone, tab) => (await draw({ base: s.base, at: Date.parse(s.at), phone, tab })).html;
  for (const theme of ["light", "dark"]) {
    put(`desk-live-${theme}`, page({ w: 1240, theme, body: await body(SHOTS.live, false) }));
    put(`desk-days-${theme}`, page({ w: 1240, theme, body: await body(SHOTS.live, false, "days") }));
    for (const k of ["morning", "live", "none"]) put(`phone-${k}-${theme}`, page({ w: 390, theme, body: await body(SHOTS[k], true) }));
    put(`phone-days-${theme}`, page({ w: 390, theme, body: await body(SHOTS.live, true, "days") }));
    put(`dock-${theme}`, dock(theme));
    put(`chat-${theme}`, chat(theme, SHOTS.messages));
  }
})();
