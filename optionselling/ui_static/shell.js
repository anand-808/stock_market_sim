"use strict";

// The page frame: side menu (a drawer and bottom bar on phones), pages, and the pages app.js does
// not draw: Settings extras, trade history and the opening-price model. Loaded after app.js; it
// switches app.js's data source by clicking its (partly hidden) source tabs.
(function () {
  const byId = (id) => document.getElementById(id);
  const PAGES = {
    market: "Market", strategies: "Strategies", positions: "Positions", simulation: "Simulation",
    orders: "Groww orders", opening: "Opening model", news: "News", settings: "Settings",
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
    return b ? b.dataset.mode : "synthetic";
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
    if (!PAGES[name]) name = "market";
    const o = opts || {};
    page = name;
    store(PAGE_KEY, name);
    // Pages that are app.js data sources switch the source; the others need a market source.
    if (PAGE_MODE[name]) clickMode(PAGE_MODE[name]);
    else if (!MARKET_MODES.includes(currentMode())) clickMode(store(MARKET_KEY) || "synthetic");
    document.querySelectorAll("[data-page]").forEach((el) => {
      el.classList.toggle("page-on", el.dataset.page.split(" ").includes(name));
    });
    document.querySelectorAll("[data-go]").forEach((b) => {
      if (b.dataset.go === name) b.setAttribute("aria-current", "page");
      else b.removeAttribute("aria-current");
    });
    byId("page-title").textContent = PAGES[name];
    document.title = PAGES[name] + " · Option desk";
    app.dataset.current = name;
    closeNav();
    if (!o.keepScroll) window.scrollTo(0, 0);
    if (onShow[name]) onShow[name]();
    if (window.deskRedraw) requestAnimationFrame(() => window.deskRedraw());
  }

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
    byId("inputs-details").open = true;   // app.js folds it on small screens; here it is the page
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

  onShow.opening = () => {
    if (!byId("op-date").value) {
      const d = new Date();
      if (d.getHours() >= 16) d.setDate(d.getDate() + 1);
      while (d.getDay() === 0 || d.getDay() === 6) d.setDate(d.getDate() + 1);
      byId("op-date").value = d.toISOString().slice(0, 10);
    }
    loadRuns();
  };

  function showPredictions(r, message) {
    byId("op-msg").innerHTML = message;
    const preds = r.predictions || [];
    const scored = preds.some((p) => p.truth !== null && p.truth !== undefined);
    const sm = r.summary || {};
    const sumBox = byId("op-summary");
    sumBox.hidden = !sm.scored;
    if (sm.scored) {
      sumBox.innerHTML = [
        ["Scored contracts", String(sm.scored)], ["Model error (avg)", fmt(sm.mae.model)],
        ["Last close error", fmt(sm.mae.prev_close)], ["Inside the band", `${sm.in_band}/${sm.scored}`],
      ].map(([l, v]) => `<div class="tile"><span class="label">${l}</span><span class="value">${v}</span></div>`).join("");
    }
    const head = "<thead><tr><th class='text'>Contract</th><th>Last close</th><th>Predicted open</th><th>Likely range</th>" +
      "<th>IV</th><th>Delta</th>" + (scored ? "<th>Actual</th><th>Error</th>" : "") + "</tr></thead>";
    const body = preds.map((p) => {
      const kind = p.kind === "U" ? "CE" : "PE";
      const chg = p.point - p.prev_close;
      return `<tr><td class="text"><b>${fmt(p.strike, 0)} ${kind}</b></td><td>${fmt(p.prev_close)}</td>` +
        `<td class="hl">${fmt(p.point)} <span class="${chg >= 0 ? "gd-pos" : "gd-neg"} small">${chg >= 0 ? "+" : ""}${fmt(chg)}</span></td>` +
        `<td>${fmt(p.p10)} – ${fmt(p.p90)}</td><td>${fmt(100 * p.iv, 1)}%</td><td>${fmt(p.delta)}</td>` +
        (scored ? `<td>${fmt(p.truth)}</td><td>${p.truth === null ? "—" : fmt(p.point - p.truth)}</td>` : "") + "</tr>";
    }).join("");
    byId("op-table").innerHTML = preds.length ? head + "<tbody>" + body + "</tbody>" : "";
  }

  byId("op-predict").addEventListener("click", async () => {
    const num = (id) => (byId(id).value === "" ? null : Number(byId(id).value));
    if (!byId("op-date").value || num("op-fut") === null) {
      byId("op-msg").textContent = "Enter the open date and the futures pre-open price.";
      return;
    }
    byId("op-msg").textContent = "Predicting…";
    try {
      const r = await api("/data/opening", { action: "predict", open_date: byId("op-date").value,
        fut_preopen: num("op-fut"), fut_close: num("op-close"), vix_now: num("op-vix"), strikes: num("op-strikes") || 6 });
      const i = r.inputs || {};
      showPredictions(r, `Logged as run <b>#${r.run_id}</b> for the ${esc(r.open_time.replace("T", " ").slice(0, 16))} open. ` +
        `Futures ${fmt(i.fut_close)} → ${fmt(i.fut_preopen)}, VIX ${fmt(i.vix_ref)} → ${fmt(i.vix_now ?? i.vix_ref)}.` +
        (r.late ? ' <b class="bad">Made after the open: not a fair test.</b>' : ""));
      loadRuns();
    } catch (err) {
      byId("op-msg").innerHTML = `<span class="error">${esc(err.message)}</span>`;
    }
  });

  byId("op-example").addEventListener("click", async () => {
    try {
      const r = await api("/data/opening", { action: "case" });
      showPredictions(r, `${esc(r.label)}: the model's opens next to the real first prints.`);
    } catch (err) {
      byId("op-msg").innerHTML = `<span class="error">${esc(err.message)}</span>`;
    }
  });

  async function loadRuns() {
    const table = byId("op-runs");
    try {
      const r = await api("/data/opening");
      table.innerHTML = r.runs.length
        ? "<thead><tr><th class='text'>Run</th><th class='text'>Made</th><th class='text'>For the open</th><th></th></tr></thead><tbody>" +
          r.runs.map((x) => `<tr><td class="text">#${x.run_id}</td><td class="text">${esc(String(x.made_at).replace("T", " ").slice(0, 16))}</td>` +
            `<td class="text">${esc(String(x.open_time).replace("T", " ").slice(0, 16))}</td>` +
            `<td><button type="button" class="row-btn" data-score="${x.run_id}">Score</button></td></tr>`).join("") + "</tbody>"
        : "<tbody><tr><td class='text muted'>No predictions logged yet.</td></tr></tbody>";
    } catch (err) {
      table.innerHTML = `<tbody><tr><td class="text error">${esc(err.message)}</td></tr></tbody>`;
    }
  }
  byId("op-runs-refresh").addEventListener("click", loadRuns);
  byId("op-runs").addEventListener("click", async (e) => {
    const b = e.target.closest("[data-score]");
    if (!b) return;
    try {
      const r = await api("/data/opening", { action: "score", run_id: Number(b.dataset.score) });
      showPredictions(r, `Run #${r.run_id} scored against the first prints (${esc(r.source)}).`);
      window.scrollTo({ top: 0, behavior: "smooth" });
    } catch (err) {
      byId("op-msg").innerHTML = `<span class="error">${esc(err.message)}</span>`;
    }
  });

  // ---------------------------------------------------------------- start

  const fromMode = { simlab: "simulation", groww: "orders" }[currentMode()];
  showPage(store(PAGE_KEY) || fromMode || "market", { keepScroll: true });
})();
