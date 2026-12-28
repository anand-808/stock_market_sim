// Drives the desk's pages in Electron for the page tests: open a page at a size, run code in it, wait, take a picture.
"use strict";
const { app, BrowserWindow, session } = require("electron");
const fs = require("fs");
for (const f of ["no-sandbox", "disable-component-update", "disable-background-networking"]) app.commandLine.appendSwitch(f);
app.commandLine.appendSwitch("force-device-scale-factor", process.env.SCALE || "1");
app.disableHardwareAcceleration();
app.on("window-all-closed", () => {});

const sleep = (ms) => new Promise((r) => setTimeout(r, ms));

async function open(url, opts) {
  const o = Object.assign({ w: 1280, h: 900, theme: "light", page: null }, opts);
  // screen: a real window, for what needs real scrolling by touch
  const w = new BrowserWindow({ width: o.w, height: o.h, show: !!o.screen, frame: !o.screen, useContentSize: true, webPreferences: { offscreen: !o.screen, partition: "p" + Math.random() } });
  const errors = [];
  w.webContents.on("console-message", (e, level, message) => { const m = message || (e && e.message); const l = level === undefined ? e.level : level; if (l === 3 || l === "error") errors.push(m); });
  w.setContentSize(o.w, o.h);
  const js = (code) => w.webContents.executeJavaScript(`(async()=>{${code}})()`, true).catch((e) => { throw new Error(`${e.message} in: ${code.slice(0, 200)}`); });
  await w.loadURL(url);
  await js(`localStorage.setItem("desk-theme", ${JSON.stringify(o.theme)}); localStorage.setItem("desk-market-mode", "synthetic"); if (${JSON.stringify(o.page)}) localStorage.setItem("desk-page", ${JSON.stringify(o.page)});`); await w.loadURL(url); await js(`document.documentElement.dataset.theme=${JSON.stringify(o.theme)};`);
  // no broker here: the practice market is the source
  if (o.market !== "live") await js(`for (let i=0;i<60 && !window.deskShowPage;i++) await new Promise((r)=>setTimeout(r,50)); const b=document.querySelector('button[data-mode="synthetic"]'); if (b) b.click();`);
  const until = async (cond, what, ms) => {
    const end = Date.now() + (ms || 12000);
    while (Date.now() < end) { if (await js(`return !!(${cond})`)) return; await sleep(100); }
    throw new Error("timed out: " + (what || cond));
  };
  const shot = async (file, h) => { if (h) { w.setContentSize(o.w, h); await sleep(350); } await sleep(150); const img = await w.webContents.capturePage(); fs.writeFileSync(file, img.toPNG()); };
  return { w, js, until, shot, errors, close: () => w.destroy() };
}

// tests: [name, async fn]; prints one line each and exits non-zero when one fails
async function run(tests) {
  await app.whenReady();
  let bad = 0;
  const only = process.env.ONLY;
  for (const [name, fn] of tests) {
    if (only && !name.includes(only)) continue;
    const t = Date.now();
    try { await fn(); console.log(`ok    ${name} (${Date.now() - t} ms)`); } catch (e) { bad += 1; console.log(`FAIL  ${name}: ${e.message}${(String(e.stack).match(/\w+\.test\.js:\d+/) || [""]).map((x) => ` (${x})`)[0]}`); }
  }
  console.log(bad ? `${bad} failed` : "all passed");
  app.exit(bad ? 1 : 0);
}
module.exports = { open, run, sleep, app };
