"use strict";

// The page frame: side menu (a drawer and bottom bar on phones), pages, and the pages app.js does
// not draw: Settings extras, trade history and the opening-price model. Loaded after app.js; it
// switches app.js's data source by clicking its (partly hidden) source tabs.
(function () {
  const byId = (id) => document.getElementById(id);
  // Redraw without moving what you are looking at (keepPlace in app.js, loaded first).
  const placeKept = (fn) => (window.deskKeepPlace ? window.deskKeepPlace(fn) : fn)();
  const PAGES = {
    today: "Today", market: "Market", strategies: "Strategies", positions: "Journal", simulation: "Simulation",
    models: "Models", charts: "Charts", main: "Main algo", algo: "Algo",
    orders: "Groww orders", footprint: "Footprint", opening: "Opening prices", news: "News", settings: "Settings",
    breakouts: "Breakouts", optiontrades: "Option trades", stockalgo: "Stock algo", stockchain: "Option chain", stock: "Stock",
  };
  // The two areas of the desk. Every other page has a version for each side: the switch stays on it and shows the other.
  const AREAS = { stocks: ["breakouts", "optiontrades", "stockalgo", "stockchain", "stock"], fno: ["market", "strategies", "algo", "opening", "footprint", "main"] };
  window.deskPages = PAGES;   // main.js names the profiles' page
  const AREA_KEY = "desk-area";
  const PAGE_MODE = { simulation: "simlab", orders: "groww" };
  const MARKET_MODES = ["synthetic", "live", "stored"];
  const PAGE_KEY = "desk-page";
  const MARKET_KEY = "desk-market-mode";
  const app = byId("app");
  const fmt = (v, d = 2) => (v === null || v === undefined || Number.isNaN(Number(v)) ? "—"
    : Number(v).toLocaleString("en-IN", { minimumFractionDigits: d, maximumFractionDigits: d }));
  const rupees = (v) => (v === null || v === undefined ? "—" : (v < 0 ? "−₹" : "₹") + fmt(Math.abs(v), 0));
  const esc = (s) => String(s === null || s === undefined ? "" : s).replace(/[&<>"]/g,
    (c) => ({ "&": "&amp;", "<": "&lt;", ">": "&gt;", '"': "&quot;" }[c]));

  function store(key, value) {
    try {
      if (value === undefined) return localStorage.getItem(key);
      localStorage.setItem(key, value);
    } catch (e) { /* private mode: the page still works */ }
    return null;
  }

  async function api(url, body) {
    const opts = { cache: "no-store" };
    if (body !== undefined) {
      opts.method = "POST";
      opts.headers = { "Content-Type": "application/json" };
      opts.body = JSON.stringify(body);
    }
    const res = await fetch(url, opts);
    let data = {};
    try { data = await res.json(); } catch (e) { data = { error: res.statusText }; }
    if (res.status === 401 && data.login) { window.location.href = "/login"; throw new Error("login needed"); }
    if (!res.ok || data.error) throw new Error(data.error || res.statusText);
    return data;
  }

  // ---------------------------------------------------------------- navigation

  function currentMode() {
    const b = document.querySelector("[data-mode][aria-selected='true']");
    return b ? b.dataset.mode : "live";
  }
  function clickMode(mode) {
    const b = document.querySelector(`[data-mode="${mode}"]`);
    if (b && currentMode() !== mode) b.click();
  }
  document.querySelectorAll("[data-mode]").forEach((b) => b.addEventListener("click", () => {
    if (MARKET_MODES.includes(b.dataset.mode)) store(MARKET_KEY, b.dataset.mode);
  }));

  let page = null;
  const onShow = window.deskOnShow = {};   // areas.js adds its pages here
  const phone = () => window.matchMedia("(max-width: 959px)").matches;

  let area = store(AREA_KEY) === "stocks" ? "stocks" : "fno";
  function setArea(a) {
    const turned = area !== a && page;
    area = a;
    store(AREA_KEY, a);
    app.dataset.area = a;
    document.querySelectorAll("[data-area]").forEach((b) => { if (b !== app) b.setAttribute("aria-selected", String(b.dataset.area === a)); });
    document.querySelectorAll("[data-area-nav]").forEach((g) => { g.hidden = g.dataset.areaNav !== a; });
    document.dispatchEvent(new CustomEvent("desk-area", { detail: a }));   // app.js: the simulator shows that side's book
    if (turned && !AREAS.stocks.concat(AREAS.fno).includes(page) && onShow[page]) onShow[page]();
  }
  window.deskSetArea = setArea;
  setArea(area);
  document.querySelectorAll("button[data-area]").forEach((b) => b.addEventListener("click", () => {
    const a = b.dataset.area;
    // with the phone's menu open the switch only changes the menu's first group
    const onlyMenu = phone() && app.classList.contains("nav-open");
    setArea(a);
    if (onlyMenu || AREAS[a].includes(page) || !AREAS.stocks.concat(AREAS.fno).includes(page)) return;
    const last = store(`desk-area-${a}`);
    showPage(AREAS[a].includes(last) ? last : AREAS[a][0]);
  }));

  function showPage(name, opts) {
    if (!PAGES[name] || (window.DESK_GUEST && name === "orders")) name = "today";
    if (typeof placeModelCard === "function") placeModelCard(name);
    const o = opts || {};
    // a stock's page is opened from another one, which stays the menu's own and the one to come back to
    const place = name === "stock" ? o.from || "stockchain" : name;
    page = name;
    if (name !== "stock") store(PAGE_KEY, name);
    for (const a of Object.keys(AREAS)) if (AREAS[a].includes(name)) { setArea(a); if (name !== "stock") store(`desk-area-${a}`, name); }
    // Pages that are app.js data sources switch the source; the others need a market source.
    if (PAGE_MODE[name]) clickMode(PAGE_MODE[name]);
    else if (!MARKET_MODES.includes(currentMode())) clickMode(store(MARKET_KEY) || "live");   // Live market is the first source
    document.querySelectorAll("[data-page]").forEach((el) => {
      el.classList.toggle("page-on", el.dataset.page.split(" ").includes(name));
    });
    document.querySelectorAll("[data-go]").forEach((b) => {
      if (b.dataset.go === place) b.setAttribute("aria-current", "page");
      else b.removeAttribute("aria-current");
    });
    byId("page-title").textContent = PAGES[name];
    document.title = PAGES[name] + " · Option Desk";
    app.dataset.current = name;
    closeNav();
    closeFind();
    if (!o.keepScroll) window.scrollTo(0, 0);
    if (onShow[name]) onShow[name]();
    if (window.deskRedraw) requestAnimationFrame(() => window.deskRedraw());
  }

  window.deskShowPage = (name, opts) => showPage(name, opts);   // trade.js and charts.js move to a page

  function openNav() {
    app.classList.add("nav-open");
    byId("nav-scrim").hidden = false;
    byId("nav-toggle").setAttribute("aria-expanded", "true");
    byId("nav-toggle").setAttribute("aria-label", "Close menu");
  }
  function closeNav() {
    app.classList.remove("nav-open");
    byId("nav-scrim").hidden = true;
    byId("nav-toggle").setAttribute("aria-expanded", "false");
    byId("nav-toggle").setAttribute("aria-label", "Open menu");
  }
  byId("nav-toggle").addEventListener("click", () => (app.classList.contains("nav-open") ? closeNav() : openNav()));
  // on a phone the search opens from its button, on a row of its own under the title
  function closeFind() { app.classList.remove("find-open"); byId("find-toggle").setAttribute("aria-expanded", "false"); }
  byId("find-toggle").addEventListener("click", () => {
    const on = app.classList.toggle("find-open");
    byId("find-toggle").setAttribute("aria-expanded", String(on));
    if (on) byId("gs-input").focus();
  });
  byId("nav-scrim").addEventListener("click", closeNav);
  document.addEventListener("keydown", (e) => { if (e.key === "Escape") closeNav(); });
  document.addEventListener("click", (e) => {
    const go = e.target.closest("[data-go]");
    if (!go) return;
    e.preventDefault();
    showPage(go.dataset.go);
  });
  byId("groww-badge").addEventListener("click", () => showPage("orders"));
  byId("open-broker-settings").addEventListener("click", () => {
    showPage("settings");
    byId("broker-fieldset").scrollIntoView({ behavior: "smooth", block: "start" });
  });
  // app.js switches source on its own too (Execute in Simulation, the Groww badge): follow it.
  const modeWatch = new MutationObserver(() => {
    const mode = currentMode();
    const want = { simlab: "simulation", groww: "orders" }[mode];
    if (want && page !== want) showPage(want);
    else if (!want && PAGE_MODE[page]) showPage("market");
  });
  document.querySelectorAll("[data-mode]").forEach((b) => modeWatch.observe(b, { attributes: true, attributeFilter: ["aria-selected"] }));

  // Placing from the strategy page or the basket shows up on Positions / Simulation: say where.
  byId("sim-place").addEventListener("click", () => { if (page !== "positions") flash("Placed: see Positions"); });

  function flash(text) {
    const s = byId("status");
    s.textContent = text;
    s.hidden = false;
    clearTimeout(flash.t);
    flash.t = setTimeout(() => { if (s.textContent === text) s.hidden = true; }, 3000);
  }

  // The news page says so when app.js has nothing to show.
  const newsCard = byId("news-card");
  const syncNews = () => { byId("news-empty").hidden = !newsCard.hidden; };
  new MutationObserver(syncNews).observe(newsCard, { attributes: true, attributeFilter: ["hidden"] });
  syncNews();

  // ---------------------------------------------------------------- settings

  onShow.settings = () => {
    // the inputs stay folded until you open them: most visits to Settings are for the broker
    loadHealth();
  };

  function healthRow(label, value, state) {
    return `<div class="health-row"><span>${esc(label)}</span><b class="${state || ""}">${esc(value)}</b></div>`;
  }

  async function loadHealth() {
    const box = byId("health");
    try {
      // the brokers' own words: "connected" is a token that works today. Groww's come from the Nifty desk on every index
      const [h, ind, gr] = await Promise.all([api("/data/health"), ...["/data/broker", "/data/groww"].map((u) => api(u).then((v) => v.status || {}).catch(() => null))]);
      const linked = (s) => (!s ? "no answer" : { active: "connected", expired: "token expired", missing: "not connected" }[s.token_status] || "not connected");
      const okay = (s) => (s && s.token_status === "active" ? "ok" : "");
      const mine = !window.DESK || window.DESK.isNifty(), live = h.live_orders || !!(gr && gr.live_orders);
      const lg = h.logger;
      byId("live-orders-state").innerHTML = live
        ? `<b class="bad">Real orders are ON${mine ? "" : " on the Nifty page"}.</b> ${mine ? "Every order still asks you to confirm it." : "No index order can go from this page."}`
        : "Real orders are <b>off</b>: the desk only previews them. Start the desk with <code>--allow-live-orders</code> to place them.";
      box.innerHTML = [
        healthRow("Data broker", h.broker ? `${h.broker} · ${linked(ind)}` : "none", okay(ind)),
        healthRow("Groww", linked(gr), okay(gr)),
        healthRow("Real orders", live ? (mine ? "ON" : "ON, from the Nifty page only") : "off (preview only)", live ? "bad" : "ok"),
        healthRow("Telegram", h.telegram ? "on" : "off", h.telegram ? "ok" : ""),
        healthRow("Runs in the background", h.background ? "yes (server)" : "no", ""),
        healthRow("Open paper positions", String(h.open_positions), ""),
        lg ? healthRow("Data logger", lg.ok ? (lg.in_session ? "recording" : "market closed") : "problem", lg.ok ? "ok" : "bad") : "",
        lg && lg.reason ? `<div class="note">${esc(lg.reason)}</div>` : "",
        `<div class="note">Database: ${esc(h.db)}</div>`,
      ].join("");
    } catch (err) {
      box.innerHTML = `<div class="note error">${esc(err.message)}</div>`;
    }
  }
  byId("health-refresh").addEventListener("click", loadHealth);

  byId("export-trades").addEventListener("click", async () => {
    const out = byId("import-result");
    out.textContent = "Exporting…";
    try {
      const bundle = await api("/data/export?source=" + (window.DESK_RELAY_URL !== undefined ? "phone" : "desk"));
      const blob = new Blob([JSON.stringify(bundle)], { type: "application/json" });
      const a = document.createElement("a");
      a.href = URL.createObjectURL(blob);
      a.download = `desk-trades-${bundle.exported_at.replace(/[:T]/g, "-").slice(0, 16)}.json`;
      document.body.appendChild(a);
      a.click();
      a.remove();
      setTimeout(() => URL.revokeObjectURL(a.href), 5000);
      const s = bundle.summary || {};
      out.textContent = `Exported ${s.positions || 0} position(s), ${s.open || 0} open. Send the file to the laptop and import it there.`;
    } catch (err) {
      out.textContent = "Export failed: " + err.message;
    }
  });

  byId("import-btn").addEventListener("click", () => byId("import-file").click());
  byId("import-file").addEventListener("change", async (e) => {
    const file = e.target.files && e.target.files[0];
    const out = byId("import-result");
    if (!file) return;
    out.textContent = "Importing " + file.name + "…";
    try {
      const bundle = JSON.parse(await file.text());
      const r = await api("/data/import", { bundle, prefix: "P-" });
      out.innerHTML = `Added <b>${r.trades_added}</b> trade(s) to the history and <b>${r.positions_added}</b> position(s)` +
        ` (${r.open_added} open, now managed here). Skipped ${r.trades_skipped + r.positions_skipped} already imported.` +
        (r.unreadable.length ? `<br>Could not read: ${esc(r.unreadable.join("; "))}` : "");
      flash("Trades imported");
    } catch (err) {
      out.textContent = "Import failed: " + err.message;
    } finally {
      e.target.value = "";
    }
  });

  // ---------------------------------------------------------------- trade history

  onShow.positions = loadHistory;
  async function loadHistory() {
    try {
      const h = await api("/data/trades?limit=300");
      const closed = h.closed || 0;
      byId("history-tiles").innerHTML = [
        ["Trades", String(h.trades.length)], ["Open", String(h.open || 0)],
        ["Closed P&L", rupees(h.net || 0), (h.net || 0) >= 0 ? "tile-pos" : "tile-neg"],
        ["Win rate", closed ? Math.round(100 * (h.wins || 0) / closed) + "%" : "—"],
      ].map(([l, v, c]) => `<div class="tile ${c || ""}"><span class="label">${l}</span><span class="value">${v}</span></div>`).join("");
      const rows = h.trades.map((t) => {
        const gd = t.gd;
        return `<tr><td class="text">${esc(t.trade_id)}${t.trade_id.startsWith("P-") ? ' <span class="chip">phone</span>' : ""}</td>` +
          `<td class="text">${esc(t.strategy)}</td><td class="text">${esc((t.opened_local || "").replace("T", " ").slice(0, 16))}</td>` +
          `<td>${fmt(t.entry_premium)}</td><td class="text ${t.status === "open" ? "status-open" : ""}">${esc(t.status)}</td>` +
          `<td class="text">${esc(t.exit_reason || "")}</td>` +
          `<td class="${gd > 0 ? "gd-pos" : gd < 0 ? "gd-neg" : ""}">${gd === null || gd === undefined ? "—" : rupees(gd)}</td></tr>`;
      }).join("");
      byId("history-table").innerHTML = h.trades.length
        ? "<thead><tr><th class='text'>Trade</th><th class='text'>Strategy</th><th class='text'>Opened</th><th>Premium</th>" +
          "<th class='text'>Status</th><th class='text'>Exit</th><th>P&amp;L</th></tr></thead><tbody>" + rows + "</tbody>"
        : "<tbody><tr><td class='text muted'>No paper trades yet.</td></tr></tbody>";
    } catch (err) {
      byId("history-table").innerHTML = `<tbody><tr><td class="text error">${esc(err.message)}</td></tr></tbody>`;
    }
  }
  byId("history-refresh").addEventListener("click", loadHistory);

  // ---------------------------------------------------------------- opening-price model

  // The server runs the model by itself at 9:10 and reads the first trades after the open, so the page asks for nothing:
  // it shows the predicted price, the actual one and the difference, and how far off the model has been.
  const op = { batch: null, again: null, expiry: null, all: false, side: "CE", openRow: null, auto: {}, timer: null, close: null, busy: "" };
  const hhmm = (iso) => String(iso || "").replace("T", " ").slice(0, 16);
  const clockOf = (iso) => String(iso || "").slice(11, 16).replace(/^0/, "");
  const dayLabel = (iso) => new Date(iso + "T00:00:00").toLocaleDateString("en-IN", { day: "numeric", month: "short" });
  const longDay = (iso) => new Date(iso + "T00:00:00").toLocaleDateString("en-IN", { weekday: "long", day: "numeric", month: "long" });
  const pct1 = (x) => (x == null || !isFinite(x) ? "–" : (100 * x).toFixed(1) + "%");
  const istToday = () => new Date().toLocaleDateString("en-CA", { timeZone: "Asia/Kolkata" });
  const ixName = () => (window.DESK && window.DESK.label) || "Nifty";

  onShow.opening = () => { loadOpening(); };

  async function loadOpening(pick) {
    clearInterval(op.timer);
    // the answer comes in at 9:10 and its score after 9:15: a page left open picks both up
    op.timer = setInterval(() => { if (page === "opening" && !document.hidden) loadOpening(op.picked); }, 60000);
    try {
      const r = await api("/data/opening");
      op.auto = r.auto || {};
      const list = r.batches || [];
      // the server refuses a fetch from 9:15 on; the button goes off at that moment too, not at the next reading
      clearTimeout(op.close);
      op.at = Date.now();
      if (!op.auto.no_fetch && op.auto.fetch_left > 0) op.close = setTimeout(() => { if (page === "opening") loadOpening(op.picked); }, Math.min(op.auto.fetch_left * 1000 + 300, 2e9));
      op.picked = pick && list.some((b) => b.batch_id === pick) ? pick : null;
      const id = op.picked || (list[0] && list[0].batch_id);
      const listed = list.find((b) => b.batch_id === id);
      // read again until it is scored, and when a later reading of the first trades filled in what was missing
      if (id && (!op.batch || op.batch.batch_id !== id || !op.batch.scored_at || (listed && listed.scored_at !== op.batch.scored_at))) op.batch = await api("/data/opening", { action: "batch", batch_id: id });
      if (!id) op.batch = null;
      if (op.again && op.again.batch_id !== id) { op.again = null; actSay(""); }
      drawAnswer();
      drawActs();
      drawStrikes();
      drawPast(r.scores || [], list);
    } catch (err) {
      byId("op-say").textContent = "The desk could not read the last run";
      byId("op-why").textContent = err.message;
    }
  }

  function nextRunText(a) {
    if (!a.enabled) return "The automatic run needs the desk server, and this page is not connected to one.";
    if (!a.next_run) return `It runs by itself at ${a.at || "09:10"} on trading days.`;
    const day = a.next_run.slice(0, 10);
    return `It runs by itself next at ${clockOf(a.next_run)} ${day === istToday() ? "today" : `on ${longDay(day)}`}.`;
  }

  // The at-the-money pair of the nearest expiry, the two prices most people look at first.
  function atmPair(b) {
    const run = (b.runs || [])[0];
    if (!run) return null;
    const fwd = (b.inputs || {}).fut_preopen;
    const strikes = [...new Set(run.rows.map((r) => r.strike))];
    if (!strikes.length) return null;
    const k = strikes.reduce((best, x) => (Math.abs(x - fwd) < Math.abs(best - fwd) ? x : best));
    const of = (kind) => run.rows.find((r) => r.strike === k && r.kind === kind);
    return { expiry: run.expiry, strike: k, CE: of("CE"), PE: of("PE") };
  }

  // How far off a run was over every option that traded, as a share of the price (null: not scored).
  function offBy(b, k) {
    const runs = ((b && b.runs) || []).filter((r) => r.summary && r.summary.scored);
    const n = runs.reduce((s, r) => s + r.summary.scored, 0);
    return n ? runs.reduce((s, r) => s + (r.summary.pct ? r.summary.pct[k] : 0) * r.summary.scored, 0) / n : null;
  }

  function actSay(text, bad) {
    const e = byId("op-act-say");
    e.hidden = !text;
    e.textContent = text;
    e.classList.toggle("bad", !!bad);
  }

  // The two buttons: what each does, or why it cannot now.
  function drawActs() {
    const a = op.auto, b = op.batch;
    const deskNow = a.now ? new Date(Date.parse(a.now + "Z") + (Date.now() - op.at)).toISOString().slice(0, 19) : "";
    byId("op-fetch").disabled = !!op.busy || !!a.no_fetch;
    byId("op-fetch").textContent = op.busy === "fetch" ? "Fetching…" : "Fetch again";
    byId("op-fetch-why").textContent = a.no_fetch || "Takes the pre-open price now and forecasts again, until 9:15.";
    const early = b && b.open_time.slice(0, 10) >= deskNow.slice(0, 10) && deskNow < String(a.score_from || "");
    byId("op-again").disabled = !!op.busy || !b || early;
    byId("op-again").textContent = op.busy === "score" ? "Scoring…" : "Score again";
    byId("op-again-why").textContent = !b ? "There is no forecast to score yet." : early ? "Works after 9:15, once options have traded." : "Reads the actual prices once more to show you. The saved score stays.";
  }

  function drawAnswer() {
    const a = op.auto;
    const b = op.again || op.batch;
    const pill = byId("op-auto");
    const today = istToday();
    const openDay = b && b.open_time.slice(0, 10);
    const isToday = openDay === today;
    const failed = a.state === "error" && a.job === "predict" && !isToday && String(a.at_time || a.failed_at || "").slice(0, 10) === today;
    pill.hidden = false;
    pill.className = "gw-state " + (failed ? "old" : !a.enabled || !a.live ? "" : "live");
    pill.textContent = failed ? "Did not run" : !a.enabled ? "Needs the desk server" : !a.live ? "Waiting for the broker" : isToday ? `${b.source === "again" ? "Fetched" : "Ran"} at ${clockOf(b.made_at)}` : `Runs at ${(a.at || "09:10").replace(/^0/, "")}`;
    byId("op-fail").hidden = !failed;
    if (failed) {
      byId("op-fail-text").innerHTML = `<b>This morning's run failed.</b> ${esc(a.message || "")} ` +
        (a.no_fetch ? "" : "The desk tries again every minute until 9:14. You can fetch now too.");
    }
    const key = byId("op-key");
    if (!b) {
      byId("op-for").textContent = "";
      byId("op-say").textContent = "No forecast yet";
      byId("op-why").textContent = nextRunText(a) + (a.enabled && !a.live ? " It needs the live broker connected in Settings before then." : "");
      key.hidden = true;
      return;
    }
    const inp = b.inputs || {};
    const gap = inp.fut_preopen - inp.fut_close;
    const flat = Math.abs(gap) < inp.fut_close * 0.0005;
    const off = offBy(b, "model"), offPrev = offBy(b, "prev_close");
    const opened = String(a.now || "") >= b.open_time;
    const dir = flat ? "about flat" : `${fmt(Math.abs(gap), 0)} points ${gap > 0 ? "higher" : "lower"}`;
    byId("op-for").textContent = `${isToday ? "Today" : longDay(openDay)}${op.picked && !isToday ? ", an earlier run" : ""}${op.again ? `, scored again at ${clockOf(op.again.rescored.at)}` : ""}`;
    byId("op-say").textContent = off === null ? `${ixName()} ${opened ? "was" : "is"} set to open ${dir}` : `The predictions were ${pct1(off)} off on average`;
    byId("op-why").textContent = (off === null
      ? `Futures settled at ${fmt(inp.fut_preopen, 0)} before the open, against ${fmt(inp.fut_close, 0)} at the last close. ` + (!opened ? "The actual prices follow a few minutes after 9:15." : isToday ? "The actual prices are not in yet." : nextRunText(a))
      : `${offPrev > off ? "Better" : "Worse"} than using the last close, which was ${pct1(offPrev)} off. ${ixName()} was set to open ${dir}. ` + nextRunText(a)) +
      (b.made_at >= b.open_time ? " This run was made after the open, so it is not a fair test." : "");
    const p = atmPair(b);
    const tile = (name, r) => {
      if (!r) return "";
      const chg = r.point - r.prev_close;
      return `<div class="op-tile"><span>${esc(name)}</span><dl><div><dt>Predicted</dt><dd>₹${fmt(r.point, 1)}</dd></div><div><dt>Actual</dt><dd>${has(r) ? "₹" + fmt(r.actual, 1) : "–"}</dd></div><div><dt>Difference</dt><dd class="${gapTone(r)}">${gapText(r)}</dd></div></dl>` +
        `<small>Last close ₹${fmt(r.prev_close, 1)}${has(r) ? "" : `, so ${fmt(Math.abs(chg), 1)} ${chg >= 0 ? "higher" : "lower"} is expected`}. Likely ${fmt(r.p10, 1)} to ${fmt(r.p90, 1)}.</small></div>`;
    };
    key.hidden = !p;
    if (p) key.innerHTML = tile(`${fmt(p.strike, 0)} call, ${dayLabel(p.expiry)}`, p.CE) + tile(`${fmt(p.strike, 0)} put, ${dayLabel(p.expiry)}`, p.PE);
  }

  // The actual price is the option's first trade of the day. The difference is how far it lies from the predicted one:
  // green above it, red below it.
  const has = (r) => r.actual !== null && r.actual !== undefined;
  const gapPct = (r) => (100 * (r.actual - r.point)) / r.point;
  const gapText = (r) => { if (!has(r)) return "–"; const d = gapPct(r); return Math.abs(d) < 0.05 ? "0.0%" : `${d > 0 ? "+" : "−"}${fmt(Math.abs(d), 1)}%`; };
  const gapTone = (r) => (!has(r) || Math.abs(gapPct(r)) < 0.05 ? "" : gapPct(r) > 0 ? "gd-pos" : "gd-neg");

  // Why the actual prices are not there, or how these rows did.
  function strikesNote(b, rows) {
    const a = op.auto, got = rows.filter(has);
    if (got.length) {
      const inside = got.filter((r) => r.p10 <= r.actual && r.actual <= r.p90).length;
      return `${fmt(inside, 0)} of the ${fmt(got.length, 0)} options that traded opened inside their likely range.`;
    }
    const now = String(a.now || ""), isToday = b.open_time.slice(0, 10) === now.slice(0, 10);
    if (isToday && now < b.open_time) return "The actual prices come in a few minutes after 9:15.";
    if (b.scored_at) return "The actual prices of this expiry are missing. Score again reads them now.";
    if (isToday && now.slice(11, 16) < "09:25") return "The desk is reading the actual prices now.";
    return "The actual prices are not in yet." + (a.state === "error" && a.job !== "predict" && a.message ? ` The last try said: ${a.message}` : "") + " Score again reads them now.";
  }

  function drawStrikes() {
    const b = op.again || op.batch;
    const card = byId("op-result-card");
    const runs = (b && b.runs) || [];
    card.hidden = !runs.length;
    if (!runs.length) return;
    if (!runs.some((r) => r.expiry === op.expiry)) op.expiry = runs[0].expiry;
    window.deskApp.tabRow(byId("op-expiries"), "exp", runs.map((r) => [r.expiry, esc(dayLabel(r.expiry))]), op.expiry);
    const rows = runs.find((r) => r.expiry === op.expiry).rows;
    const by = {};
    for (const r of rows) (by[r.strike] = by[r.strike] || {})[r.kind] = r;
    const strikes = Object.keys(by).map(Number).sort((x, y) => x - y);
    const fwd = (b.inputs || {}).fut_preopen;
    const at = strikes.reduce((best, k, i) => (Math.abs(k - fwd) < Math.abs(strikes[best] - fwd) ? i : best), 0);
    const show = op.all ? strikes : strikes.slice(Math.max(0, at - 5), at + 6);
    byId("op-result-note").textContent = strikesNote(b, rows);
    byId("op-side").innerHTML = [["CE", "Calls"], ["PE", "Puts"]].map(([k, name]) => `<button type="button" role="tab" data-side="${k}" aria-selected="${op.side === k}">${name}</button>`).join("");
    byId("op-legend").hidden = !rows.some(has);
    const table = byId("op-table");
    table.dataset.side = op.side;
    const cells = (r, k) => (!r ? `<td class="${k}"></td>`.repeat(3)
      : `<td class="${k}">${fmt(r.point, 1)}</td><td class="${k} op-act">${has(r) ? fmt(r.actual, 1) : rows.some(has) ? "no trade" : "–"}</td><td class="${k} op-gap ${gapTone(r)}">${gapText(r)}</td>`);
    const about = (r, name) => (r ? `<span><b>${name}</b> last close ${fmt(r.prev_close, 1)}, likely ${fmt(r.p10, 1)} to ${fmt(r.p90, 1)}</span>` : "");
    const heads = (k) => `<th class="${k}">Predicted</th><th class="${k}">Actual</th><th class="${k}">Difference</th>`;
    table.innerHTML = `<thead><tr class="op-sides"><th class="CE" colspan="3">Calls</th><td></td><th class="PE" colspan="3">Puts</th></tr><tr>${heads("CE")}<th class="op-k">Strike</th>${heads("PE")}</tr></thead><tbody>` + show.map((k) => {
      const on = op.openRow === k;
      return `<tr class="op-row${k === strikes[at] ? " atm" : ""}" data-strike="${k}">${cells(by[k].CE, "CE")}<th scope="row" class="op-k"><button type="button" aria-expanded="${on}" aria-label="${fmt(k, 0)}, last close and likely range">${fmt(k, 0)}</button></th>${cells(by[k].PE, "PE")}</tr>` +
        (on ? `<tr class="op-about"><td colspan="7">${about(by[k].CE, "Call")}${about(by[k].PE, "Put")}</td></tr>` : "");
    }).join("") + "</tbody>";
    const more = byId("op-more");
    more.hidden = strikes.length <= 11;
    more.textContent = op.all ? "Show only the nearest strikes" : `Show all ${strikes.length} strikes`;
  }
  byId("op-expiries").addEventListener("click", (e) => {
    const b = e.target.closest("[data-exp]");
    if (!b) return;
    op.expiry = b.dataset.exp;
    drawStrikes();
  });
  byId("op-side").addEventListener("click", (e) => {
    const b = e.target.closest("[data-side]");
    if (!b) return;
    op.side = b.dataset.side;
    drawStrikes();
  });
  byId("op-table").addEventListener("click", (e) => {
    const row = e.target.closest("[data-strike]");
    if (!row) return;
    const k = Number(row.dataset.strike), typed = document.activeElement && document.activeElement.closest("#op-table");
    op.openRow = op.openRow === k ? null : k;
    drawStrikes();
    if (typed) byId("op-table").querySelector(`[data-strike="${k}"] button`).focus();
  });
  byId("op-more").addEventListener("click", () => { op.all = !op.all; drawStrikes(); });

  // One press at a time; the message under the buttons says what came of it.
  async function act(kind, run) {
    if (op.busy) return;
    op.busy = kind;
    actSay("");
    drawActs();
    try {
      await run();
    } catch (err) {
      actSay(err.message, true);
    } finally {
      op.busy = "";
      drawActs();
    }
  }
  byId("op-fetch").addEventListener("click", () => act("fetch", async () => {
    const was = op.batch && op.batch.open_time.slice(0, 10) === istToday() ? op.batch.inputs.fut_preopen : null;
    op.again = null;
    op.batch = await api("/data/opening", { action: "fetch" });
    const now = op.batch.inputs.fut_preopen, by = was === null ? 0 : now - was;
    await loadOpening();
    actSay(`Fetched at ${clockOf(op.batch.made_at)}. ` + (was === null ? "This is today's forecast now." : Math.abs(by) < 0.05 ? "The pre-open price has not changed." : `The pre-open price is ${fmt(Math.abs(by), 1)} points ${by > 0 ? "higher" : "lower"} than before, and this is today's forecast now.`));
  }));
  byId("op-again").addEventListener("click", () => act("score", async () => {
    op.again = await api("/data/opening", { action: "rescore", batch_id: op.batch.batch_id });
    drawAnswer();
    drawStrikes();
    const again = offBy(op.again, "model"), saved = offBy(op.batch, "model");
    actSay(again === null ? "None of these options has a first trade yet." : `Scored again: ${pct1(again)} off. ` +
      (saved === null ? "The daily score is not in yet; it is saved by itself." : pct1(saved) === pct1(again) ? "The same as the saved score." : `The saved score stays ${pct1(saved)} off.`));
  }));

  // One bar pair per open: the model's miss against simply using yesterday's close.
  function drawPast(scores, batches) {
    const days = new Map();
    for (const r of scores) {
      const d = days.get(r.open_date) || { n: 0, model: 0, prev: 0 };
      d.n += r.contracts;
      d.model += (r.pct_model || 0) * r.contracts;
      d.prev += (r.pct_prev_close || 0) * r.contracts;
      days.set(r.open_date, d);
    }
    const list = [...days].map(([day, d]) => ({ day, model: d.model / d.n, prev: d.prev / d.n })).sort((x, y) => (x.day < y.day ? 1 : -1));
    if (list.length) {
      const mean = (k) => list.reduce((s, d) => s + d[k], 0) / list.length;
      const beat = list.filter((d) => d.model < d.prev).length;
      byId("op-past-say").textContent = `Over ${list.length} open${list.length === 1 ? "" : "s"} it was ${pct1(mean("model"))} off on average. Using the last close would have been ${pct1(mean("prev"))} off. It was closer on ${beat} of ${list.length}.`;
    }
    const top = list.slice(0, 10);
    const most = Math.max(0.0001, ...top.map((d) => Math.max(d.model, d.prev)));
    byId("op-days").innerHTML = top.length ? `<div class="op-key-line"><span class="k model">The model</span><span class="k prev">The last close</span></div>` + top.map((d) =>
      `<div class="op-day"><span>${esc(dayLabel(d.day))}</span><div><i class="model" style="width:${(100 * d.model / most).toFixed(1)}%"></i><em>${pct1(d.model)}</em></div><div><i class="prev" style="width:${(100 * d.prev / most).toFixed(1)}%"></i><em>${pct1(d.prev)}</em></div></div>`).join("") : "";
    // a later forecast before the same open took its place, so it is never scored
    const replaced = (b) => b.source !== "manual" && batches.some((n) => n.open_time === b.open_time && n.batch_id > b.batch_id && n.source !== "manual" && n.made_at < n.open_time);
    byId("op-runs").innerHTML = batches.length ? batches.map((b) =>
      `<button type="button" class="op-run" data-batch="${b.batch_id}"${op.batch && op.batch.batch_id === b.batch_id ? ' aria-current="true"' : ""}><b>${esc(dayLabel(b.open_time.slice(0, 10)))}</b><span>${{ auto: "by itself", again: "fetched again" }[b.source] || "by hand"} at ${esc(clockOf(b.made_at))}</span><span>${b.scored_at ? "scored" : replaced(b) ? "replaced" : "not scored"}</span></button>`).join("")
      : '<div class="note">No runs yet.</div>';
    byId("op-scores-wrap").hidden = !scores.length;
    byId("op-errors-csv").hidden = !scores.length;
    byId("op-scores").innerHTML = scores.length ? "<thead><tr><th class='text'>Open</th><th class='text'>Expiry</th><th>Gap, points</th><th>Options</th><th>Model off by</th><th>Last close off by</th><th>In the likely range</th></tr></thead><tbody>" +
      scores.map((r) => `<tr><td class="text">${esc(dayLabel(r.open_date))}</td><td class="text">${esc(r.expiry ? dayLabel(r.expiry) : "–")}</td><td>${r.gap >= 0 ? "+" : ""}${fmt(r.gap, 0)}</td><td>${r.contracts}</td>` +
        `<td class="${r.mae_model < r.mae_prev_close ? "gd-pos" : "gd-neg"}">${pct1(r.pct_model)}</td><td>${pct1(r.pct_prev_close)}</td><td>${r.in_band} of ${r.contracts}</td></tr>`).join("") + "</tbody>" : "";
  }
  byId("op-runs").addEventListener("click", async (e) => {
    const b = e.target.closest("[data-batch]");
    if (!b) return;
    await loadOpening(Number(b.dataset.batch));
    byId("op-answer").scrollIntoView({ behavior: "smooth", block: "start" });
  });

  byId("op-errors-csv").addEventListener("click", async () => {
    const btn = byId("op-errors-csv");
    btn.disabled = true;
    try {
      const r = await api("/data/opening", { action: "errors" });
      if (!r.rows.length) { flash("No errors saved yet"); return; }
      const cell = (v) => (v === null || v === undefined ? "" : /[",\n]/.test(String(v)) ? `"${String(v).replace(/"/g, '""')}"` : String(v));
      const csv = [r.columns.join(","), ...r.rows.map((row) => row.map(cell).join(","))].join("\n");
      const a = document.createElement("a");
      a.href = URL.createObjectURL(new Blob([csv], { type: "text/csv" }));
      a.download = `opening-errors-${new Date().toISOString().slice(0, 10)}.csv`;
      document.body.appendChild(a);
      a.click();
      a.remove();
      setTimeout(() => URL.revokeObjectURL(a.href), 5000);
    } catch (err) {
      flash("Download failed: " + err.message);
    } finally {
      btn.disabled = false;
    }
  });
  // ---------------------------------------------------------------- today (home)

  const tdWhen = (iso) => (iso ? String(iso).slice(11, 16) : "");
  const cls = (v) => (v > 0 ? "pos" : v < 0 ? "neg" : "");
  const tdRow = (label, value, sub) =>
    `<div class="td-row"><div>${esc(label)}${sub ? `<span>${esc(sub)}</span>` : ""}</div><b>${value}</b></div>`;
  let awaySince = 0;
  let awayItems = [];
  const onStocks = () => area === "stocks";
  const dayOf = (x) => (Number(x.today) || 0) + (Number(x.open_pnl) || 0);

  // the Stocks side: its own trades and the stock algo's in place of the index and its models
  function drawStocksHero(lab, algo) {
    const a = lab.archive || {}, v = a.active_total_pnl || 0, any = (a.open_count || 0) + (a.closed_today_count || 0);
    byId("ts-pnl").textContent = any ? rupees(v) : "No trade today";
    byId("ts-pnl").className = "today-hero-spot " + (any ? cls(v) : "");
    byId("ts-sub").textContent = any ? `${a.open_count || 0} open, ${a.closed_today_count || 0} closed today, in the simulator` : "Trades you open on stocks and their options show here.";
    const s6 = ((algo || {}).sims || []).find((s) => s.id === "s6"), mood = window.deskAreas ? window.deskAreas.stockMood() : {};
    const facts = [["Stock algo today", s6 ? rupees(dayOf(s6)) : "Not started"], ["Could jump", mood.up === undefined ? "—" : String(mood.up)], ["Could drop", mood.down === undefined ? "—" : String(mood.down)],
      ["In F&O ban", mood.banned === undefined ? "—" : String(mood.banned)]];
    byId("ts-facts").innerHTML = facts.map(([k, x]) => `<div class="td-fact"><span>${esc(k)}</span><b>${esc(x)}</b></div>`).join("");
  }

  function drawTodayHero(m, lab) {
    byId("td-spot").textContent = m.spot === undefined ? "—" : fmt(m.spot, 2);
    const r = m.regime || {};
    byId("td-spot-sub").textContent = [`VIX ${fmt(m.vix, 2)}`, r.regime ? `${r.regime} market` : "",
      lab && lab.live_mode ? "SimLab on the live market" : "SimLab on manual prices",
      m.at ? `as of ${tdWhen(m.at)}` : ""].filter(Boolean).join(" · ");
    const facts = [];
    const v = m.volatility;
    if (v) facts.push(["Expected move" + (v.expiry ? ` to ${v.expiry.slice(5)}` : ""), `±${fmt(v.move_1sd_points, 0)} pts`]);
    if (v && v.iv !== null && v.iv !== undefined) facts.push(["IV vs forecast", `${pct(v.iv)} / ${pct(v.to_expiry)}`]);
    const g = m.gap;
    if (g) facts.push([`Next open (${g.next_open.slice(5)}), 90%`, `${signedPct(g.quantiles_pct.q05)} … ${signedPct(g.quantiles_pct.q95)}`]);
    const f = m.fall;
    if (f) facts.push(["Today", signedPct(f.move_pct)]);
    byId("td-facts").innerHTML = facts.map(([a, b]) => `<div class="td-fact"><span>${esc(a)}</span><b>${esc(b)}</b></div>`).join("");
  }

  function drawTodayPositions(lab, models, guard) {
    const box = byId("td-positions");
    const open = (lab.positions || []).filter((p) => p.status === "open");
    const insight = Object.fromEntries((models.positions || []).map((p) => [p.trade_id, p]));
    const watching = new Set((guard && guard.watching) || []);
    const stocks = lab.book === "stocks";
    byId("td-pos-note").textContent = stocks ? (open.length ? `${open.length} open stock trade${open.length > 1 ? "s" : ""}, ${rupees(open.reduce((a, p) => a + (p.total_pnl || 0), 0))} in all.` : "Your open trades on stocks and stock options, with their stop and target.")
      : open.length
      ? `${open.length} open SimLab position${open.length > 1 ? "s" : ""}. Total P and L ${rupees(open.reduce((a, p) => a + (p.total_pnl || 0), 0))}.`
      : "Open SimLab positions with their SL, target and what the models see for them.";
    if (!open.length) {
      box.innerHTML = `<div class="td-empty">${stocks ? "No open stock trade. Tap a stock on Option trades or Breakouts to see its option chain." : "No open position. Pick one on Strategies and execute it in Simulation."}</div>`;
      return;
    }
    box.innerHTML = open.map((p) => {
      const i = insight[p.trade_id] || {};
      const o = i.overnight || {};
      const e = i.expiry_odds || {};
      const legs = (p.legs || []).filter((l) => l.status === "open")
        .map((l) => (stocks ? `${l.action} ${fmt(l.qty, 0)} ${l.name} at ₹${fmt(l.entry)}, now ₹${fmt(l.mark)}` : `${l.action} ${fmt(l.strike, 0)} ${l.option_type} ×${l.units}`)).join(" · ");
      const badges = [
        watching.has(p.trade_id) ? `<span class="chip">exit guard watching</span>` : "",
        p.trailing_sl ? `<span class="chip">trailing SL</span>` : "",
        p.auto_exit_armed ? "" : `<span class="chip">auto-exit paused</span>`,
      ].join("");
      const model = i.overnight || i.expiry_odds
        ? `<div class="td-model">Next open, bad 5%: <b>${rupees(o.pnl_q05)}</b> · beyond SL ${pct(o.chance_below_sl, 0)}` +
          (e.chance_profit !== undefined ? ` · profit at expiry ${pct(e.chance_profit, 0)}` : "") +
          (e.breakevens && e.breakevens.length ? ` · breakevens ${e.breakevens.map((b) => fmt(b, 0)).join(" / ")}` : "") + "</div>"
        : "";
      const notes = (i.notes || []).map((n) => `<div class="td-warn">${esc(n)}</div>`).join("");
      return `<div class="td-pos"><div class="td-pos-head"><div><div class="td-pos-title">${esc(p.title)}</div>` +
        `<div class="muted">${esc(p.trade_id)} · opened ${esc(String(p.opened_at).slice(5, 16).replace("T", " "))}</div></div>` +
        `<div class="td-pos-pnl ${cls(p.total_pnl)}">${rupees(p.total_pnl)}</div></div>` +
        `<div class="td-levels"><div><span>SL</span>${rupees(p.sl_gd)}</div><div><span>Target</span>${rupees(p.target_gd)}</div>` +
        `<div><span>Best so far</span>${rupees(p.peak_gd)}</div></div>` +
        `<div class="td-legs">${esc(legs)}</div><div class="muted">${esc(p.sl_note || "")}</div>` +
        (badges.trim() ? `<div class="td-badges">${badges}</div>` : "") + model + notes + "</div>";
    }).join("");
  }

  function drawTodayEvents(m) {
    const more = window.deskAreas ? window.deskAreas.dates(onStocks()) : [];
    const ev = (onStocks() ? [] : m.events_ahead || []).concat(more).sort((a, b) => (a.day < b.day ? -1 : a.day > b.day ? 1 : 0)).slice(0, 8);
    byId("td-events").innerHTML = ev.length
      ? ev.map((e) => tdRow(e.title, esc(dayLabel(e.day)) + (e.at ? " " + esc(e.at) : ""), e.category)).join("")
      : `<div class="td-empty">${onStocks() ? "No results or bans in the coming week." : "Nothing scheduled in the next three weeks."}</div>`;
  }

  function drawTodayDesk(models, broker, auto, lab, algo) {
    const rows = [];
    if (broker) rows.push(tdRow("Data broker", esc(broker.connected ? (broker.stream_active ? "live stream" : "connected") : "not connected"),
      broker.label + (broker.token_status && broker.token_status !== "active" ? ` · token ${broker.token_status}` : "")));
    if (onStocks()) {
      const s = (algo && algo.status) || {}, sims = (algo && algo.sims) || [];
      rows.push(tdRow("Stops and targets", lab.auto_exit_on_levels === false ? "off" : "watched", "the desk checks your stock trades itself"));
      rows.push(tdRow("Stock algo", esc(algo && algo.ready ? s.state || "waiting" : "not started"), algo && algo.ready ? `${sims.reduce((a, x) => a + (x.open || 0), 0)} open in its books` : "it starts at 8:50 AM on a trading day"));
      byId("td-desk").innerHTML = rows.join("");
      return;
    }
    const g = models.exit_guard || {};
    rows.push(tdRow("Exit guard", esc(g.running ? "running" : "not running"), g.running ? g.status : "the desk checks SL and target itself"));
    if (auto) rows.push(tdRow("Paper trader", `${auto.open_trades} open`, `closed P and L ${rupees(auto.realized_total)}`));
    const h = models.history || {};
    rows.push(tdRow("Model history", `${fmt(h.days, 0)} days`, h.source === "stored" ? `real ${IXL} ${h.first} to ${h.last}` : "practice history only"));
    byId("td-desk").innerHTML = rows.join("");
  }

  function drawTodayAway() {
    // each side's own news; what went wrong with the desk itself shows on both
    const items = awayItems.filter((e) => e.kind === "error" || (e.book === "stocks") === onStocks()).slice(-8).reverse();
    byId("td-away").innerHTML = items.length
      ? items.map((e) => `<div class="td-away-item"><time>${esc(String(e.wall || "").slice(5, 16).replace("T", " "))}</time>${esc(e.text)}</div>`).join("")
      : `<div class="td-empty">Nothing new.</div>`;
  }

  let todayBusy = false;
  async function loadToday() {
    if (todayBusy) return;
    todayBusy = true;
    const stocks = onStocks(), early = !window.deskAreas;
    try {
      const [models, algo, lab, auto, broker] = await Promise.all([
        stocks ? {} : api("/data/models"), stocks ? api("/data/recorder/stock_algo").catch(() => null) : null, api(stocks ? "/data/simlab?book=stocks" : "/data/simlab").catch(() => ({ positions: [] })),
        api("/data/autorun?since=" + awaySince).catch(() => null), api("/data/broker").catch(() => null),
        window.deskAreas ? window.deskAreas.loadToday().catch(() => null) : null]);
      // on the first load this can start before areas.js is in: its readings are read now, not at the next refresh
      if (early && window.deskAreas) await window.deskAreas.loadToday().catch(() => null);
      if (stocks === onStocks()) placeKept(() => drawToday(models, lab, auto, broker, algo));
    } catch (err) {
      byId("td-positions").innerHTML = `<div class="note error">${esc(err.message)}</div>`;
    } finally {
      todayBusy = false;
      if (stocks !== onStocks() && page === "today") loadToday();   // the side changed while it was reading
    }
  }
  function drawToday(models, lab, auto, broker, algo) {
    const m = models.market || {};
    if (onStocks()) drawStocksHero(lab, algo);
    else drawTodayHero(m, lab);
    drawTodayPositions(lab, models, models.exit_guard);
    if (window.deskAreas && !onStocks()) window.deskAreas.drawOpen(m);
    drawTodayEvents(m);
    if (auto && auto.events) {
      awayItems = awayItems.concat(auto.events).slice(-50);
      awaySince = auto.seq || awaySince;
    }
    drawTodayDesk(models, broker, auto, lab, algo);
    drawTodayAway();
  }
  onShow.today = loadToday;
  setInterval(() => { if (page === "today" && document.visibilityState === "visible") loadToday(); }, 20000);

  // ---------------------------------------------------------------- strategies: the checks card

  // Step 3 shows only when one of its checks has something to say.
  const checksCard = byId("checks-card");
  const checkBoxes = ["eval-box", "edge-box", "carry-box"].map(byId);
  const syncChecks = () => { checksCard.hidden = checkBoxes.every((b) => b.hidden); };
  checkBoxes.forEach((b) => new MutationObserver(syncChecks).observe(b, { attributes: true, attributeFilter: ["hidden"] }));
  syncChecks();

  // The models' reading of the positions sits right under them on Simulation, and on the Models page otherwise.
  const mdlCard = byId("mdl-pos-card");
  const mdlHome = mdlCard.nextElementSibling;
  function placeModelCard(name) {
    if (name === "simulation") {
      const posCard = byId("simlab-positions").closest("section");
      if (posCard && posCard.nextElementSibling !== mdlCard) posCard.after(mdlCard);
    } else if (mdlCard.nextElementSibling !== mdlHome) {
      mdlHome.before(mdlCard);
    }
  }

  // ---------------------------------------------------------------- track record

  let trackData = null;
  let trackGroup = null;
  const pp = (v, d = 0) => (v === null || v === undefined ? "—" : fmt(v * 100, d) + "%");
  const tline = (label, value) => `<div class="track-line"><span>${esc(label)}</span><b>${value}</b></div>`;
  const mark = (ok) => (ok === undefined || ok === null ? "" : ok ? `<span class="track-hit">✓</span>` : `<span class="track-miss">✗</span>`);

  function verdictPill(text) {
    const cls = text === "about right" || /bigger moves than calm/.test(text) ? "on" : /too few|not enough/.test(text) ? "" : "warn";
    return `<span class="mdl-state ${cls}">${esc(text)}</span>`;
  }

  const signedShare = (v) => (v === null || v === undefined ? "—" : `${fmt(Math.abs(v) * 100, 0)}% ${v >= 0 ? "lower" : "higher"}`);

  function drawTrackCards(sum, applied) {
    const cards = [];
    const g = sum.gap;
    const ag = (applied || {}).gap;
    const af = (applied || {}).fall;
    if (g) cards.push(`<div class="mdl-card"><div class="mdl-q">Overnight gap</div>${verdictPill(g.verdict)}` +
      tline(`90% range held (should be about 90%)`, `${pp(g.in90)} of ${g.n} nights`) +
      tline("Middle 50% range held (about 50%)", pp(g.in50)) +
      tline("Gap beyond 0.5%: said / happened", `${pp(g.p_half)} / ${pp(g.half)}`) +
      tline("Gap beyond 1%: said / happened", `${pp(g.p_one, 1)} / ${pp(g.one, 1)}`) +
      (g.calibrated ? `<div class="group-title">With the widening</div>${verdictPill(g.calibrated.verdict)}` +
        tline("90% range held, widened only from earlier nights", `${pp(g.calibrated.in90)} of ${g.calibrated.n} nights (raw ${pp(g.calibrated.in90_raw_same_nights)})`) +
        tline("Middle 50% range held", pp(g.calibrated.in50)) : "") +
      tline("Widening in use now", ag ? `×${fmt(ag.scale, 2)} (last ${ag.nights} nights)` : "none yet") + "</div>");
    const v = sum.volatility;
    if (v) cards.push(`<div class="mdl-card"><div class="mdl-q">Volatility forecast</div>${verdictPill(v.verdict)}` +
      tline(`${IXL} inside ±1 sd over ${v.sessions} sessions (about 68%)`, `${pp(v.inside)} of ${v.n} days`) +
      tline("Average forecast / what happened", `${pp(v.forecast_avg, 1)} / ${pp(v.realized_rms, 1)}`) +
      tline("Error against the 20-day average (QLIKE)", signedShare(v.better_than_20d)) +
      tline("Error against VIX as the forecast", signedShare(v.better_than_vix)) +
      tline("VIX above what happened", pp(v.vix_above)) +
      tline(`…on the ${v.priced_above_n} days VIX was above the forecast`, pp(v.priced_above_held)) + "</div>");
    const r = sum.regime;
    if (r) cards.push(`<div class="mdl-card"><div class="mdl-q">Market regime</div>${verdictPill(r.verdict)}` +
      r.rows.map((x) => tline(`${x.regime} (${x.n} days): volatility after · next day over 1%`,
        `${pp(x.realized, 1)} · ${pp(x.big_next)}`)).join("") + "</div>");
    const f = sum.fall;
    if (f) cards.push(`<div class="mdl-card"><div class="mdl-q">Fall response</div>${verdictPill(f.verdict)}` +
      tline("Next session inside its 10–90% range (about 80%)", `${pp(f.inside)} of ${f.n} falls`) +
      tline("Volatility after the fall: said / happened (median)", `×${fmt(f.median_said, 2)} / ×${fmt(f.median_actual, 2)}`) +
      (f.calibrated ? `<div class="group-title">With the widening</div>${verdictPill(f.calibrated.verdict)}` +
        tline("10–90% range held, widened only from earlier falls", `${pp(f.calibrated.inside)} of ${f.calibrated.n} falls (raw ${pp(f.calibrated.inside_raw_same_falls)})`) : "") +
      tline("Widening in use now", af ? `×${fmt(af.scale, 2)} (last ${af.falls} falls)` : "none yet") + "</div>");
    byId("track-cards").innerHTML = cards.join("") || `<div class="td-empty">Nothing scored yet.</div>`;
  }

  function drawTrackRecent(rows) {
    const head = "<thead><tr><th class=\"text\">Close of</th><th class=\"text\">Regime</th><th>Gap said (90%)</th>" +
      "<th>Gap was</th><th>Move said (±1 sd)</th><th>Move was</th><th class=\"text\">Fall: volatility after</th></tr></thead>";
    byId("track-recent").innerHTML = head + "<tbody>" + rows.map((s) => {
      const g = s.gap || {};
      const v = s.volatility || {};
      const f = s.fall;
      const gapWas = g.actual === null || g.actual === undefined ? "pending" : `${signedPct(g.actual)} ${mark(g.in90)}`;
      const moveWas = v.realized === null || v.realized === undefined ? "pending" : `${signedPct(v.move_pct)} ${mark(v.inside)}`;
      const fall = f ? `${signedPct(f.move_pct, 1)} day: said ×${fmt(f.lo, 2)}–${fmt(f.hi, 2)}, was ` +
        (f.actual === null || f.actual === undefined ? "pending" : `×${fmt(f.actual, 2)} ${mark(f.inside)}`) : "—";
      return `<tr><td class="text">${esc(s.day.slice(5))}${s.source === "live" ? " <span class=\"chip\">live</span>" : ""}</td>` +
        `<td class="text">${esc(s.regime || "—")}</td>` +
        `<td>${g.lo === undefined ? "—" : `${signedPct(g.lo)} … ${signedPct(g.hi)}`}</td><td>${gapWas}</td>` +
        `<td>${v.band_pct === undefined ? "—" : `±${fmt(v.band_pct, 2)}% in ${v.sessions}`}</td><td>${moveWas}</td>` +
        `<td class="text">${fall}</td></tr>`;
    }).join("") + "</tbody>";
  }

  function drawTrack() {
    const d = trackData;
    if (!d) return;
    const groups = d.groups || [];
    if (!groups.some((g) => g.key === trackGroup)) {
      const live = groups.find((g) => g.key === "live" && (g.summary.gap || {}).n >= 20);
      trackGroup = (live || groups.find((g) => g.key === "test" && (g.summary.gap || {}).n >= 20) || groups[groups.length - 1] || {}).key;
    }
    byId("track-groups").innerHTML = groups.map((g) =>
      `<button type="button" data-track="${g.key}" aria-pressed="${g.key === trackGroup}">${esc(g.label)} (${g.days})</button>`).join("");
    const cur = groups.find((g) => g.key === trackGroup);
    byId("track-group-note").textContent = cur ? `${cur.first} to ${cur.last}: ${cur.note}.` : "No forecasts saved yet.";
    drawTrackCards(cur ? cur.summary : {}, d.applied);
    drawTrackRecent(d.recent || []);
    const rp = d.replay || {};
    byId("track-status").textContent = rp.state === "running"
      ? `Replaying past days in the background: ${rp.done} of ${rp.total || "…"}.`
      : `${fmt(d.forecasts, 0)} forecasts saved. Overlapping windows make the volatility and regime shares less exact than their day counts suggest.`;
  }

  byId("track-groups").addEventListener("click", (e) => {
    const b = e.target.closest("[data-track]");
    if (!b) return;
    trackGroup = b.dataset.track;
    drawTrack();
  });

  async function loadTrack() {
    try {
      trackData = await api("/data/track_record");
      drawTrack();
    } catch (err) {
      byId("track-status").innerHTML = `<span class="error">${esc(err.message)}</span>`;
    }
  }

  // ---------------------------------------------------------------- models

  const pct = (v, d = 1) => (v === null || v === undefined ? "—" : fmt(v * 100, d) + "%");
  const signedPct = (v, d = 2) => (v === null || v === undefined ? "—" : (v >= 0 ? "+" : "") + fmt(v, d) + "%");
  const mtile = (label, value, sub, cls) =>
    `<div class="tile ${cls || ""}"><span class="label">${esc(label)}</span><span class="value">${esc(value)}</span>` +
    `<span class="sub">${esc(sub || "")}</span></div>`;

  function drawModelsNow(m, hist) {
    if (m.error) { byId("mdl-now").innerHTML = `<div class="note">${esc(m.error)}</div>`; return; }
    const t = [];
    const r = m.regime;
    if (r) t.push(mtile("Regime", `${r.regime} ${fmt(r.probability * 100, 0)}%`,
      `simple rules say ${r.rules || "—"}; as of ${r.day}`, r.regime === "stressed" ? "tile-neg" : ""));
    const v = m.volatility;
    if (v) {
      t.push(mtile("Volatility forecast", pct(v.to_expiry), `${v.model.replace("_", " ")}, ${v.sessions} session(s)` +
        (v.expiry ? ` to ${v.expiry}` : "")));
      t.push(mtile("Expected range (1 sd)", `±${fmt(v.move_1sd_points, 0)}`,
        `${fmt(v.range_1sd[0], 0)} – ${fmt(v.range_1sd[1], 0)}`));
      if (v.iv !== null && v.iv !== undefined) {
        const rich = v.iv > v.to_expiry;
        t.push(mtile("ATM IV vs forecast", `${pct(v.iv)} / ${pct(v.to_expiry)}`,
          rich ? "options priced above the forecast: selling has the edge" : "options priced at or below the forecast",
          rich ? "tile-pos" : ""));
      }
      t.push(mtile("Realized (20 days)", pct(v.realized_20), `what ${IXL} actually moved`));
    }
    const f = m.fall;
    if (f) t.push(mtile("Today's move", signedPct(f.move_pct), f.is_fall ? f.text : "not a fall: no fall warning",
      f.is_fall && f.vol_next_session >= 1.25 ? "tile-neg" : ""));
    const g = m.gap;
    if (g) {
      const q = g.quantiles_pct;
      t.push(mtile(`Gap at the ${g.next_open} open`, `${signedPct(q.q05)} … ${signedPct(q.q95)}`,
        `90% of ${g.nights} past nights like tonight; ±${fmt(Math.max(Math.abs(g.points_q05_q95[0]), Math.abs(g.points_q05_q95[1])), 0)} pts`));
      t.push(mtile("Gap beyond 0.5% / 1%", `${pct(g.beyond_half_pct, 0)} / ${pct(g.beyond_one_pct, 0)}`,
        "chance of nights like tonight", g.beyond_one_pct >= 0.1 ? "tile-neg" : ""));
      const c = g.conditions;
      byId("mdl-gap").textContent = `Gap model conditions: regime ${c.regime}, close ${c.strength}` +
        `${g.close_strength_known ? "" : " (today's close not in yet: mid assumed)"}, ` +
        `${c.event ? "an event moves this open" : "no event before the open"}, ` +
        `${c.long_break ? "weekend or holiday ahead" : "one night"} — ${g.basis}.` +
        (g.events_tonight.length ? " Tonight: " + g.events_tonight.join("; ") + "." : "");
    }
    byId("mdl-now").innerHTML = t.join("");
    byId("mdl-now-note").textContent = `${IXL} ${fmt(m.spot, 2)}, VIX ${fmt(m.vix, 2)} at ${String(m.at).slice(11, 16)}, ` +
      (hist && hist.source === "stored" ? `from the real daily history ${hist.first} to ${hist.last} (${fmt(m.bars, 0)} days).`
        : `from the practice market's made-up history (${fmt(m.bars, 0)} days): no real history stored yet.`);
    const ev = m.events_ahead || [];
    byId("mdl-events").textContent = ev.length ? "Scheduled events ahead: " +
      ev.map((e) => `${e.title} (${e.day}${e.at ? " " + e.at : ""})`).join(" · ") : "No scheduled event in the next three weeks.";
  }

  function drawModelPositions(d) {
    const table = byId("mdl-pos-table");
    const rows = d.positions || [];
    if (!rows.length) {
      table.innerHTML = "";
      byId("mdl-pos-notes").textContent = "No open SimLab position.";
      return;
    }
    const head = ["Position", "P and L now", "SL / target", "Next open: bad 5%", "Next open: median",
      "Chance open beyond SL", "Chance of profit at expiry", "Breakevens"];
    const body = rows.map((p) => {
      const o = p.overnight || {};
      const e = p.expiry_odds || {};
      const beyond = o.chance_below_sl;
      return `<tr><td class="text">${esc(p.trade_id)} ${esc(p.title)}<br><span class="muted">${esc(p.side)}</span></td>` +
        `<td>${rupees(p.pnl)}</td><td>${rupees(p.sl_gd)} / ${rupees(p.target_gd)}</td>` +
        `<td>${rupees(o.pnl_q05)}</td><td>${rupees(o.pnl_median)}</td>` +
        `<td class="${beyond >= 0.05 ? "mdl-warn" : ""}">${pct(beyond, 0)}</td>` +
        `<td>${e.chance_profit === undefined ? "—" : pct(e.chance_profit, 0)}` +
        `${e.expiry ? `<br><span class="muted">${esc(e.expiry)}</span>` : ""}</td>` +
        `<td>${(e.breakevens || []).map((b) => fmt(b, 0)).join(" / ") || "—"}</td></tr>`;
    });
    table.innerHTML = `<thead><tr>${head.map((h, i) => `<th class="${i ? "" : "text"}">${esc(h)}</th>`).join("")}</tr></thead>` +
      `<tbody>${body.join("")}</tbody>`;
    const notes = rows.flatMap((p) => (p.notes || []).map((n) => `${p.trade_id}: ${n}`));
    byId("mdl-pos-notes").innerHTML = (d.simlab_live ? "" : `SimLab is not on the live market: positions are valued at the lab's own ${IXL} price.<br>`) +
      (notes.length ? notes.map(esc).join("<br>") : "No warnings from the models.");
  }

  function drawModelCards(models) {
    byId("mdl-cards").innerHTML = models.map((m) => `<div class="mdl-card">` +
      `<span class="mdl-state ${m.used ? "on" : "off"}">${m.used ? "In use" : m.trained ? "Trained, not used" : "Not trained"}</span>` +
      `<div class="mdl-q">${esc(m.name)}</div><div class="muted">${esc(m.question)}</div>` +
      `<div>${esc(m.score)}</div>` +
      (m.trained ? `<div class="muted">Trained ${esc(String(m.trained_at || "").slice(0, 10))} on ${esc(m.data_from)} – ${esc(m.data_to)} (${fmt(m.days, 0)} days)</div>` : "") +
      (m.uses && m.uses.length ? `<ul>${m.uses.map((u) => `<li>${esc(u)}</li>`).join("")}</ul>` : "") +
      `</div>`).join("");
  }

  function drawRuntime(d) {
    byId("mdl-runtime").innerHTML = "<thead><tr><th class=\"text\">Part</th><th class=\"text\">Runs as</th>" +
      "<th class=\"text\">Keeps its state in</th><th class=\"text\">What</th></tr></thead><tbody>" +
      d.runtime.map((r) => `<tr><td class="text">${esc(r.part)}</td><td class="text">${esc(r.runs)}</td>` +
        `<td class="text">${esc(r.keeps)}</td><td class="text">${esc(r.what)}</td></tr>`).join("") + "</tbody>";
    const g = d.exit_guard || {};
    const pill = byId("mdl-guard");
    pill.textContent = "Exit guard: " + (g.running ? g.status : "not running (the desk checks exits itself)");
    pill.className = "status-pill " + (g.running ? "ok" : "");
  }

  let modelsBusy = false;
  async function loadModels() {
    if (modelsBusy) return;
    modelsBusy = true;
    try {
      const d = await api("/data/models");
      placeKept(() => {
        drawModelPositions(d);
        if (page === "models") {
          drawModelsNow(d.market || {}, d.history);
          drawModelCards(d.models || []);
          drawRuntime(d);
        }
      });
      if (page === "models") loadTrack();
    } catch (err) {
      byId("mdl-pos-notes").innerHTML = `<span class="error">${esc(err.message)}</span>`;
      if (page === "models") byId("mdl-now").innerHTML = `<div class="note error">${esc(err.message)}</div>`;
    } finally {
      modelsBusy = false;
    }
  }
  onShow.models = loadModels;
  onShow.simulation = loadModels;
  byId("mdl-refresh").addEventListener("click", loadModels);
  setInterval(() => {
    if ((page === "models" || page === "simulation") && document.visibilityState === "visible") loadModels();
  }, 30000);

  // ---------------------------------------------------------------- start

  const fromMode = { simlab: "simulation", groww: "orders" }[currentMode()];
  showPage(store(PAGE_KEY) || fromMode || "today", { keepScroll: true });
})();

// ---------------------------------------------------------------- clean desk: less on screen at once
// Long explanations under a card's title move behind a small "i" button, and cards marked data-fold open and
// close from their title (the choice is kept per card). Nothing is removed: every control stays one tap away.
(function () {
  const get = (k) => { try { return localStorage.getItem(k); } catch (e) { return null; } };
  const put = (k, v) => { try { localStorage.setItem(k, v); } catch (e) { /* private mode */ } };

  function aboutButton(note, heading) {
    if (!heading || note.dataset.aboutDone) return;
    note.dataset.aboutDone = "1";
    note.classList.add("about-text");
    note.hidden = true;
    const b = document.createElement("button");
    b.type = "button";
    b.className = "about-btn";
    b.textContent = "i";
    b.setAttribute("aria-label", "About this card");
    b.setAttribute("aria-expanded", "false");
    b.addEventListener("click", (e) => {
      e.stopPropagation();
      note.hidden = !note.hidden;
      b.setAttribute("aria-expanded", String(!note.hidden));
    });
    heading.append(b);
  }

  function aboutNotes() {
    document.querySelectorAll(".card").forEach((card) => {
      const heading = card.querySelector(":scope > .card-head .h2, :scope > .h2, :scope > .card-head > .h2");
      if (!heading) return;
      // a static explanation under the title (status lines have an id and stay in view)
      card.querySelectorAll(":scope > .card-head .note, :scope > .note").forEach((n) => {
        const fixed = !n.id || n.dataset.about;
        const long = (n.textContent || "").trim().length > (n.parentElement === card ? 110 : 50);
        if (fixed && (long || n.dataset.about)) aboutButton(n, heading);
      });
    });
  }

  function folds() {
    document.querySelectorAll(".card[data-fold]").forEach((card) => {
      if (card.classList.contains("foldable")) return;
      const key = "desk-fold-" + card.dataset.fold;
      const head = card.querySelector(":scope > .card-head") || card.firstElementChild;
      if (!head) return;
      head.classList.add("fold-head");
      const btn = document.createElement("button");
      btn.type = "button";
      btn.className = "fold-btn";
      const set = (open) => {
        card.classList.toggle("open", open);
        btn.setAttribute("aria-expanded", String(open));
        btn.setAttribute("aria-label", open ? "Fold this card" : "Open this card");
      };
      card.classList.add("foldable");
      set(get(key) === "1");
      head.append(btn);
      head.addEventListener("click", (e) => {
        const hit = e.target.closest("a, input, select, label, textarea, button");
        if (hit && hit !== btn) return;
        const open = !card.classList.contains("open");
        set(open);
        put(key, open ? "1" : "0");
        if (open && window.deskRedraw) requestAnimationFrame(() => window.deskRedraw());
      });
    });
  }

  aboutNotes();
  folds();
  window.deskCleanDesk = () => { aboutNotes(); folds(); };
})();
