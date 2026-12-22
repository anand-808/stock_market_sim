// electron shoot.js jobs.json : [{url,w,h?,out,clip?}] ; full-page capture
const { app, BrowserWindow } = require("electron"); const fs = require("fs");
app.commandLine.appendSwitch("no-sandbox"); app.commandLine.appendSwitch("force-device-scale-factor", "1"); app.commandLine.appendSwitch("disable-component-update"); app.commandLine.appendSwitch("disable-background-networking"); app.disableHardwareAcceleration(); app.on("window-all-closed",()=>{});
app.whenReady().then(async () => {
  for (const j of JSON.parse(fs.readFileSync(process.argv[process.argv.length - 1]))) {
    const w = new BrowserWindow({ width: j.w, height: 900, show: false, useContentSize: true, webPreferences: { offscreen: true } });
    const errs = []; w.webContents.on("console-message", (e, l, m) => errs.push(m || (e && e.message)));
    w.setContentSize(j.w,900); await w.loadURL(j.url); await new Promise((r) => setTimeout(r, 250));
    const info = await w.webContents.executeJavaScript(`(()=>{const s=document.querySelector('.sheet');const m=document.querySelector('main');const over=[...document.querySelectorAll('main *, .sheet *')].filter(e=>e.scrollWidth>e.clientWidth+1&&getComputedStyle(e).overflowX==='hidden').length;return {h:document.documentElement.scrollHeight,sw:document.documentElement.scrollWidth,sheet:s?s.scrollHeight:0,over}})()`);
    let h = j.h || Math.min(Math.max(info.h, info.sheet, 600), j.max || 2600);
    if (info.sheet && !j.h && j.w < 960) h = info.sheet;
    w.setContentSize(j.w, h); await new Promise((r) => setTimeout(r, 350));
    const img = await w.webContents.capturePage(); fs.writeFileSync(j.out, img.toPNG());
    console.log(j.out.split("/").pop(), JSON.stringify(info), img.getSize(), errs.join("|")); w.destroy();
  }
  app.exit(0);
});
