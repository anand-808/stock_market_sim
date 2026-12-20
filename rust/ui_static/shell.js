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
    models: "Models", charts: "Charts", algo: "Algo",
    orders: "Groww orders", footprint: "Footprint", opening: "Opening model", news: "News", settings: "Settings",
  };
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
  const onShow = {};

  function showPage(name, opts) {
    if (!PAGES[name]) name = "today";
    if (typeof placeModelCard === "function") placeModelCard(name);
    const o = opts || {};
    page = name;
    store(PAGE_KEY, name);
    // Pages that are app.js data sources switch the source; the others need a market source.
    if (PAGE_MODE[name]) clickMode(PAGE_MODE[name]);
    else if (!MARKET_MODES.includes(currentMode())) clickMode(store(MARKET_KEY) || "live");   // Live market is the first source
    document.querySelectorAll("[data-page]").forEach((el) => {
      el.classList.toggle("page-on", el.dataset.page.split(" ").includes(name));
    });
    document.querySelectorAll("[data-go]").forEach((b) => {
      if (b.dataset.go === name) b.setAttribute("aria-current", "page");
      else b.removeAttribute("aria-current");
    });
    byId("page-title").textContent = PAGES[name];
    document.title = PAGES[name] + " · Option Desk";
    app.dataset.current = name;
    closeNav();
    if (!o.keepScroll) window.scrollTo(0, 0);
    if (onShow[name]) onShow[name]();
    if (window.deskRedraw) requestAnimationFrame(() => window.deskRedraw());
  }

  window.deskShowPage = (name) => showPage(name);   // trade.js and charts.js move to a page

  function openNav() {
    app.classList.add("nav-open");
    byId("nav-scrim").hidden = false;
    byId("nav-toggle").setAttribute("aria-expanded", "true");
  }
  function closeNav() {
    app.classList.remove("nav-open");
    byId("nav-scrim").hidden = true;
    byId("nav-toggle").setAttribute("aria-expanded", "false");
  }
  byId("nav-toggle").addEventListener("click", () => (app.classList.contains("nav-open") ? closeNav() : openNav()));
  byId("bottom-more").addEventListener("click", openNav);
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
      const h = await api("/data/health");
      const lg = h.logger;
      byId("live-orders-state").innerHTML = h.live_orders
        ? '<b class="bad">Real orders are ON.</b> Every order still asks you to confirm it.'
        : "Real orders are <b>off</b>: the desk only previews them. Start the desk with <code>--allow-live-orders</code> to place them.";
      box.innerHTML = [
        healthRow("Data broker", h.broker ? `${h.broker}${h.broker_connected ? " · connected" : " · not connected"}` : "none",
          h.broker_connected ? "ok" : ""),
        healthRow("Groww", h.groww_connected ? "connected" : "not connected", h.groww_connected ? "ok" : ""),
        healthRow("Real orders", h.live_orders ? "ON" : "off (preview only)", h.live_orders ? "bad" : "ok"),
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

  const op = { batch: null, expiry: null, fetched: false };
  const num = (id) => (byId(id).value === "" ? null : Number(byId(id).value));
  const opMsg = (html) => { byId("op-msg").innerHTML = html; };
  const opErr = (err) => opMsg(`<span class="error">${esc(err.message || err)}</span>`);
  const hhmm = (iso) => String(iso || "").replace("T", " ").slice(0, 16);
  const dayLabel = (iso) => new Date(iso + "T00:00:00").toLocaleDateString("en-IN", { day: "numeric", month: "short" });

  onShow.opening = () => {
    if (!op.fetched) fetchInputs();
    loadRuns();
  };

  function overrides() {
    return { open_date: byId("op-date").value || null, fut_preopen: num("op-fut"), fut_close: num("op-close"),
      vix_now: num("op-vix") };
  }

  async function fetchInputs() {
    op.fetched = true;
    byId("op-inputs").innerHTML = '<span class="muted">Fetching inputs…</span>';
    try {
      const r = await api("/data/opening", Object.assign({ action: "inputs" }, overrides()));
      const i = r.inputs;
      byId("op-date").value = i.open_date;
      const fill = (id, v) => { if (byId(id).value === "" && v !== null && v !== undefined) byId(id).placeholder = fmt(v); };
      fill("op-fut", i.fut_preopen);
      fill("op-close", i.fut_close);
      const src = i.sources || {};
      const chips = [
        ["Futures close", i.fut_close === null ? "—" : fmt(i.fut_close), src.fut_close],
        ["Futures pre-open", i.fut_preopen === null ? "from 9:08" : fmt(i.fut_preopen), src.fut_preopen],
        ["Gap", i.fut_preopen === null ? "—" : (i.fut_preopen - i.fut_close >= 0 ? "+" : "") + fmt(i.fut_preopen - i.fut_close), ""],
        ["VIX (prev close)", i.vix_ref === null ? "—" : fmt(i.vix_ref), src.vix],
        ["Expiries", i.expiries.map(dayLabel).join(", "), ""],
        ["Contracts", String(i.contracts), "every strike, calls and puts"],
      ];
      byId("op-inputs").innerHTML = '<div class="op-chips">' + chips.map(([l, v, t]) =>
        `<div class="op-chip" title="${esc(t || "")}"><span>${esc(l)}</span><b>${esc(v)}</b></div>`).join("") + "</div>" +
        (i.warnings.length ? `<div class="note bad">${i.warnings.map(esc).join("<br>")}</div>` : "") +
        (r.missing ? `<div class="note">${i.warnings.some((w) => w.startsWith("live chain not fetched"))
          ? "The live chain could not be fetched just now (above): try Fetch again, or type the futures pre-open price."
          : esc(r.missing)}</div>` : "");
    } catch (err) {
      byId("op-inputs").innerHTML = `<div class="note error">${esc(err.message)}</div>`;
    }
  }
  byId("op-fetch").addEventListener("click", fetchInputs);

  function setAuto(a) {
    const pill = byId("op-auto");
    const on = a.enabled && a.live;
    pill.textContent = !a.enabled ? "Automatic: needs the desk server" : on ? `Automatic at ${a.at}: on` : `Automatic at ${a.at}: waiting for broker`;
    pill.className = "status-pill " + (on ? "ok" : "");
    const last = a.state && a.state !== "waiting" ? ` Last run: ${esc(a.state)}, ${esc(a.message || "")}.` : "";
    byId("op-auto-note").innerHTML = (a.enabled
      ? (a.live ? "The live broker is connected: tomorrow's run will fetch the pre-open price by itself."
        : "Connect the live broker in Settings before 9:10, or the automatic run cannot get the pre-open price.")
      : "The automatic run happens on the laptop desk server (it is not available in the offline phone app).") + last;
  }

  const pct1 = (x) => (x == null || !isFinite(x) ? "—" : (100 * x).toFixed(1) + "%");

  function showBatch(b) {
    op.batch = b;
    const card = byId("op-result-card");
    card.hidden = false;
    const runs = b.runs || [];
    if (!runs.some((r) => r.expiry === op.expiry)) op.expiry = runs.length ? runs[0].expiry : null;
    byId("op-result-title").textContent = `Predicted opening prices · ${dayLabel(b.open_time.slice(0, 10))} open`;
    const inp = b.inputs || {};
    byId("op-result-note").innerHTML = `Made ${esc(hhmm(b.made_at))} (${b.source === "auto" ? "automatic" : "by hand"}). ` +
      `Futures ${fmt(inp.fut_close)} → ${fmt(inp.fut_preopen)}.` +
      (b.scored_at ? ` Scored ${esc(hhmm(b.scored_at))} from ${esc(b.score_source || "")}.` : "") +
      (b.made_at >= b.open_time ? ' <b class="bad">Made after the open: not a fair test.</b>' : "");
    byId("op-score").hidden = !!b.scored_at;
    byId("op-expiries").innerHTML = runs.map((r) =>
      `<button type="button" role="tab" data-exp="${esc(r.expiry)}" aria-selected="${r.expiry === op.expiry}">${esc(dayLabel(r.expiry))}</button>`).join("");
    drawExpiry();
  }

  function drawExpiry() {
    const run = (op.batch.runs || []).find((r) => r.expiry === op.expiry);
    const rows = run ? run.rows : [];
    const sm = run ? run.summary : { scored: 0 };
    const sumBox = byId("op-summary");
    sumBox.hidden = !sm.scored;
    if (sm.scored) {
      const better = sm.mae.model < sm.mae.prev_close;
      const pc = sm.pct || {};
      sumBox.innerHTML = [
        ["Contracts traded", String(sm.scored)],
        ["Model error", pc.model != null ? `${pct1(pc.model)} <small>₹${fmt(sm.mae.model)}</small>` : `₹${fmt(sm.mae.model)}`, better ? "tile-pos" : "tile-neg"],
        ["Previous close error", pc.prev_close != null ? `${pct1(pc.prev_close)} <small>₹${fmt(sm.mae.prev_close)}</small>` : `₹${fmt(sm.mae.prev_close)}`],
        ["Typical contract off by", pc.median != null ? pct1(pc.median) : "—"],
        ["Inside the range", `${sm.in_band}/${sm.scored}`],
      ].map(([l, v, c]) => `<div class="tile ${c || ""}"><span class="label">${l}</span><span class="value">${v}</span></div>`).join("");
    }
    const by = {};
    for (const r of rows) (by[r.strike] = by[r.strike] || {})[r.kind] = r;
    const strikes = Object.keys(by).map(Number).sort((a, b) => a - b);
    const fwd = (op.batch.inputs || {}).fut_preopen;
    const atm = strikes.reduce((best, k) => (best === null || Math.abs(k - fwd) < Math.abs(best - fwd) ? k : best), null);
    const scored = rows.some((r) => r.actual !== null);
    const cell = (r, side) => {
      if (!r) return side === "CE" ? "<td></td><td></td><td></td>" + (scored ? "<td></td>" : "") : (scored ? "<td></td>" : "") + "<td></td><td></td><td></td>";
      const chg = r.point - r.prev_close;
      const pred = `<td class="hl">${fmt(r.point)}<small class="${chg >= 0 ? "gd-pos" : "gd-neg"}"> ${chg >= 0 ? "+" : ""}${fmt(chg)}</small></td>`;
      const range = `<td class="muted">${fmt(r.p10)}–${fmt(r.p90)}</td>`;
      const prev = `<td>${fmt(r.prev_close)}</td>`;
      let act = "";
      if (scored) {
        const hit = r.actual !== null && r.p10 <= r.actual && r.actual <= r.p90;
        const off = r.actual ? (r.point - r.actual) / r.actual : null;
        act = `<td class="${r.actual === null ? "muted" : hit ? "gd-pos" : "gd-neg"}">${r.actual === null ? "—" : fmt(r.actual) +
          `<small class="muted"> ${off >= 0 ? "+" : ""}${pct1(off)}</small>`}</td>`;
      }
      return side === "CE" ? prev + range + pred + act : act + pred + range + prev;
    };
    const head = "<thead><tr>" + "<th class='side' colspan='" + (scored ? 4 : 3) + "'>CALLS</th><th></th><th class='side' colspan='" + (scored ? 4 : 3) + "'>PUTS</th></tr><tr>" +
      "<th>Prev close</th><th>Likely range</th><th>Predicted open</th>" + (scored ? "<th>Actual</th>" : "") +
      "<th class='side'>Strike</th>" + (scored ? "<th>Actual</th>" : "") + "<th>Predicted open</th><th>Likely range</th><th>Prev close</th></tr></thead>";
    byId("op-table").innerHTML = rows.length ? head + "<tbody>" + strikes.map((k) =>
      `<tr class="${k === atm ? "center" : ""}">${cell(by[k].CE, "CE")}<td class="strike-cell">${fmt(k, 0)}</td>${cell(by[k].PE, "PE")}</tr>`).join("") + "</tbody>" : "";
    // Centre the at-the-money strike sideways inside the table's own box; scrollIntoView also scrolled the page.
    const strikeCell = byId("op-table").querySelector("tr.center .strike-cell");
    const wrap = byId("op-table").parentElement;
    if (strikeCell && wrap) {
      const b = wrap.getBoundingClientRect(), r = strikeCell.getBoundingClientRect();
      wrap.scrollLeft += (r.left + r.width / 2) - (b.left + b.width / 2);
    }
  }
  byId("op-expiries").addEventListener("click", (e) => {
    const b = e.target.closest("[data-exp]");
    if (!b) return;
    op.expiry = b.dataset.exp;
    byId("op-expiries").querySelectorAll("[data-exp]").forEach((x) => x.setAttribute("aria-selected", String(x === b)));
    drawExpiry();
  });

  byId("op-predict").addEventListener("click", async () => {
    opMsg("Predicting every strike of every expiry…");
    byId("op-predict").disabled = true;
    try {
      const b = await api("/data/opening", Object.assign({ action: "predict" }, overrides()));
      showBatch(b);
      opMsg(`Saved as batch #${b.batch_id}: ${b.runs.reduce((n, r) => n + r.rows.length, 0)} contracts over ${b.runs.length} expiries.`);
      loadRuns();
      byId("op-result-card").scrollIntoView({ behavior: "smooth", block: "start" });
    } catch (err) {
      opErr(err);
    } finally {
      byId("op-predict").disabled = false;
    }
  });

  byId("op-score").addEventListener("click", async () => {
    try {
      showBatch(await api("/data/opening", { action: "score", batch_id: op.batch.batch_id }));
      loadRuns();
    } catch (err) {
      byId("op-result-note").innerHTML += ` <span class="error">${esc(err.message)}</span>`;
    }
  });

  byId("op-example").addEventListener("click", async () => {
    try {
      const r = await api("/data/opening", { action: "case" });
      // The worked example is one expiry, shown in the same chain layout.
      const rows = r.predictions.map((p) => ({ strike: p.strike, kind: p.kind === "U" ? "CE" : "PE", point: p.point,
        p10: p.p10, p90: p.p90, prev_close: p.prev_close, actual: p.truth }));
      const sm = r.summary;
      showBatch({ batch_id: 0, made_at: "2026-11-08T14:00", open_time: "2026-11-08T14:20", source: "example",
        inputs: { fut_close: 25032.4, fut_preopen: 25055.0 }, scored_at: "2026-11-08T14:20", score_source: "real first prints",
        runs: [{ expiry: "2026-11-09", rows, summary: sm.scored ? { scored: sm.scored, mae: sm.mae, in_band: sm.in_band } : { scored: 0 } }] });
      byId("op-result-title").textContent = "Worked example · Diwali Muhurat open, 8 Nov 2026";
      byId("op-score").hidden = true;
      byId("op-result-card").scrollIntoView({ behavior: "smooth", block: "start" });
    } catch (err) {
      opErr(err);
    }
  });

  async function loadRuns() {
    const table = byId("op-runs");
    try {
      const r = await api("/data/opening");
      setAuto(r.auto || {});
      showScores(r.scores || []);
      const list = r.batches || [];
      table.innerHTML = list.length
        ? "<thead><tr><th class='text'>For the open</th><th class='text'>Made</th><th class='text'>How</th><th>Expiries</th>" +
          "<th class='text'>Score</th><th></th></tr></thead><tbody>" +
          list.map((b) => `<tr><td class="text">${esc(dayLabel(b.open_time.slice(0, 10)))}</td><td class="text">${esc(hhmm(b.made_at))}</td>` +
            `<td class="text">${b.source === "auto" ? '<span class="chip">auto</span>' : "by hand"}</td><td>${b.runs.length}</td>` +
            `<td class="text">${b.scored_at ? "scored" : '<span class="muted">not yet</span>'}</td>` +
            `<td><button type="button" class="row-btn" data-batch="${b.batch_id}">View</button></td></tr>`).join("") + "</tbody>"
        : "<tbody><tr><td class='text muted'>No predictions yet. The first automatic one runs at 09:10 on the next trading day.</td></tr></tbody>";
      if (!op.batch && list.length) showBatch(await api("/data/opening", { action: "batch", batch_id: list[0].batch_id }));
    } catch (err) {
      table.innerHTML = `<tbody><tr><td class="text error">${esc(err.message)}</td></tr></tbody>`;
    }
  }
  byId("op-runs-refresh").addEventListener("click", loadRuns);

  function showScores(scores) {
    const table = byId("op-scores");
    const tiles = byId("op-score-tiles");
    tiles.hidden = !scores.length;
    if (!scores.length) {
      table.innerHTML = "<tbody><tr><td class='text muted'>No errors saved yet. They are saved after the first scored open.</td></tr></tbody>";
      return;
    }
    const n = scores.reduce((a, r) => a + r.contracts, 0);
    const w = (k) => scores.reduce((a, r) => a + (r[k] == null ? 0 : r[k]) * r.contracts, 0) / n;
    const days = new Set(scores.map((r) => r.open_date)).size;
    const beat = scores.filter((r) => r.mae_model < r.mae_prev_close).length;
    tiles.innerHTML = [
      ["Opens scored", String(days)], ["Contracts", n.toLocaleString("en-IN")],
      ["Model error", `${pct1(w("pct_model"))} <small>₹${fmt(w("mae_model"))}</small>`, w("mae_model") < w("mae_prev_close") ? "tile-pos" : "tile-neg"],
      ["Previous close error", `${pct1(w("pct_prev_close"))} <small>₹${fmt(w("mae_prev_close"))}</small>`],
      ["Beat the previous close", `${beat}/${scores.length} expiries`],
      ["Inside the range", Math.round(100 * scores.reduce((a, r) => a + r.in_band, 0) / n) + "%"],
    ].map(([l, v, c]) => `<div class="tile ${c || ""}"><span class="label">${l}</span><span class="value">${v}</span></div>`).join("");
    table.innerHTML = "<thead><tr><th class='text'>Open</th><th class='text'>Expiry</th><th>Gap</th><th>Contracts</th>" +
      "<th>Model error</th><th>Prev close error</th><th>Typical contract</th><th>Model ₹</th><th>Bias ₹</th><th>In range</th><th class='text'>Scored from</th></tr></thead><tbody>" +
      scores.map((r) => `<tr><td class="text">${esc(dayLabel(r.open_date))}</td><td class="text">${esc(r.expiry ? dayLabel(r.expiry) : "—")}</td>` +
        `<td>${r.gap >= 0 ? "+" : ""}${fmt(r.gap)}</td><td>${r.contracts}</td>` +
        `<td class="${r.mae_model < r.mae_prev_close ? "gd-pos" : "gd-neg"}">${pct1(r.pct_model)}</td><td>${pct1(r.pct_prev_close)}</td>` +
        `<td>${pct1(r.pct_median)}</td><td class="muted">${fmt(r.mae_model)}</td><td class="muted">${r.bias_model >= 0 ? "+" : ""}${fmt(r.bias_model)}</td>` +
        `<td>${r.in_band}/${r.contracts}</td><td class="text muted">${esc(scoreFrom(r.source))}</td></tr>`).join("") + "</tbody>";
  }

  function scoreFrom(src) {
    src = String(src || "");
    if (src.includes("candles")) return "09:15 candles";
    const m = src.match(/(\d\d:\d\d):\d\d/);
    return m ? `chain at ${m[1]}${m[1] > "09:17" ? " (late)" : ""}` : src;
  }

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
  byId("op-runs").addEventListener("click", async (e) => {
    const b = e.target.closest("[data-batch]");
    if (!b) return;
    try {
      showBatch(await api("/data/opening", { action: "batch", batch_id: Number(b.dataset.batch) }));
      byId("op-result-card").scrollIntoView({ behavior: "smooth", block: "start" });
    } catch (err) {
      opErr(err);
    }
  });

  // ---------------------------------------------------------------- today (home)

  const tdWhen = (iso) => (iso ? String(iso).slice(11, 16) : "");
  const cls = (v) => (v > 0 ? "pos" : v < 0 ? "neg" : "");
  const tdRow = (label, value, sub) =>
    `<div class="td-row"><div>${esc(label)}${sub ? `<span>${esc(sub)}</span>` : ""}</div><b>${value}</b></div>`;
  let awaySince = 0;
  let awayItems = [];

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
    byId("td-pos-note").textContent = open.length
      ? `${open.length} open SimLab position${open.length > 1 ? "s" : ""}. Total P and L ${rupees(open.reduce((a, p) => a + (p.total_pnl || 0), 0))}.`
      : "Open SimLab positions with their SL, target and what the models see for them.";
    if (!open.length) {
      box.innerHTML = `<div class="td-empty">No open position. Pick one on Strategies and execute it in Simulation.</div>`;
      return;
    }
    box.innerHTML = open.map((p) => {
      const i = insight[p.trade_id] || {};
      const o = i.overnight || {};
      const e = i.expiry_odds || {};
      const legs = (p.legs || []).filter((l) => l.status === "open")
        .map((l) => `${l.action} ${fmt(l.strike, 0)} ${l.option_type} ×${l.units}`).join(" · ");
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

  function drawTodayRead(m, track) {
    if (m.error) { byId("td-read").innerHTML = `<div class="td-empty">${esc(m.error)}</div>`; return; }
    const rows = [];
    const r = m.regime;
    if (r) rows.push(tdRow("Regime", `${esc(r.regime)} ${fmt(r.probability * 100, 0)}%`, `simple rules: ${r.rules || "—"}`));
    const v = m.volatility;
    if (v) {
      rows.push(tdRow("Volatility forecast", pct(v.to_expiry), `realized 20 days ${pct(v.realized_20)}`));
      if (v.iv !== null && v.iv !== undefined) {
        const rich = v.iv > v.to_expiry;
        rows.push(tdRow("Options vs forecast", `<span class="${rich ? "td-up" : ""}">${rich ? "priced above" : "at or below"}</span>`,
          rich ? "sellers have the edge" : "no edge for sellers"));
      }
    }
    const f = m.fall;
    if (f) rows.push(tdRow("Today's move", signedPct(f.move_pct), f.is_fall ? f.text : "not a fall"));
    const g = m.gap;
    if (g) rows.push(tdRow("Gap beyond 0.5% / 1%", `${pct(g.beyond_half_pct, 0)} / ${pct(g.beyond_one_pct, 0)}`,
      `${g.nights} past nights like tonight`));
    const groups = (track && track.groups) || [];
    const best = groups.find((x) => x.key === "live" && (x.summary.gap || {}).n >= 20) || groups.find((x) => x.key === "test" && (x.summary.gap || {}).n >= 20) || groups[groups.length - 1];
    if (best && best.summary.gap) {
      const s = best.summary.gap;
      rows.push(tdRow("Gap model's track record", `${fmt(s.in90 * 100, 0)}% held`, `90% range, ${s.n} nights (${best.label.toLowerCase()})`));
    }
    byId("td-read").innerHTML = rows.join("") || `<div class="td-empty">No model reading yet.</div>`;
  }

  function drawTodayEvents(m) {
    const ev = m.events_ahead || [];
    byId("td-events").innerHTML = ev.length
      ? ev.map((e) => tdRow(e.title, esc(e.day.slice(5)) + (e.at ? " " + esc(e.at) : ""), e.category.toUpperCase())).join("")
      : `<div class="td-empty">No scheduled FOMC, RBI, Budget or election event in the next three weeks.</div>`;
  }

  function drawTodayDesk(models, broker, auto) {
    const rows = [];
    if (broker) rows.push(tdRow("Data broker", esc(broker.connected ? (broker.stream_active ? "live stream" : "connected") : "not connected"),
      broker.label + (broker.token_status && broker.token_status !== "active" ? ` · token ${broker.token_status}` : "")));
    const g = models.exit_guard || {};
    rows.push(tdRow("Exit guard", esc(g.running ? "running" : "not running"), g.running ? g.status : "the desk checks SL and target itself"));
    if (auto) rows.push(tdRow("Paper trader", `${auto.open_trades} open`, `closed P and L ${rupees(auto.realized_total)}`));
    const h = models.history || {};
    rows.push(tdRow("Model history", `${fmt(h.days, 0)} days`, h.source === "stored" ? `real ${IXL} ${h.first} to ${h.last}` : "practice history only"));
    byId("td-desk").innerHTML = rows.join("");
  }

  function drawTodayAway() {
    const items = awayItems.slice(-8).reverse();
    byId("td-away").innerHTML = items.length
      ? items.map((e) => `<div class="td-away-item"><time>${esc(String(e.wall || "").slice(5, 16).replace("T", " "))}</time>${esc(e.text)}</div>`).join("")
      : `<div class="td-empty">Nothing new.</div>`;
  }

  let todayBusy = false;
  async function loadToday() {
    if (todayBusy) return;
    todayBusy = true;
    try {
      const [models, lab, auto, broker, track] = await Promise.all([
        api("/data/models"), api("/data/simlab").catch(() => ({ positions: [] })),
        api("/data/autorun?since=" + awaySince).catch(() => null), api("/data/broker").catch(() => null),
        api("/data/track_record").catch(() => null)]);
      placeKept(() => drawToday(models, lab, auto, broker, track));
    } catch (err) {
      byId("td-positions").innerHTML = `<div class="note error">${esc(err.message)}</div>`;
    } finally {
      todayBusy = false;
    }
  }
  function drawToday(models, lab, auto, broker, track) {
    const m = models.market || {};
    drawTodayHero(m, lab);
    drawTodayPositions(lab, models, models.exit_guard);
    drawTodayRead(m, track);
    drawTodayEvents(m);
    if (auto && auto.events) {
      awayItems = awayItems.concat(auto.events).slice(-50);
      awaySince = auto.seq || awaySince;
    }
    drawTodayDesk(models, broker, auto);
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
