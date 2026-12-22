"use strict";

// The Stock algo page (Stocks area): the paper books of the program that picks stocks by itself, one for each model
// (Profile 5) and one with all of them and the trade manager (Profile 6). Its capital, rules and trades are its own;
// the Algo page's books are not in here. Data: GET /data/recorder/stock_algo. Trades are drawn by algo.js.
(function () {
  const page = document.getElementById("sa-page"), A = window.deskAlgoCards;
  if (!page || !A) return;
  const { esc, has, num, rs, signed, cls, pct, when, stat } = A;
  const KEY = "desk-stock-algo-book";
  let sel = null, data = null, timer = null;
  try { sel = localStorage.getItem(KEY); } catch (e) { /* private mode */ }
  const dayOf = (x) => (Number(x.today) || 0) + (Number(x.open_pnl) || 0);
  const keep = (fn) => (window.deskKeepPlace ? window.deskKeepPlace(fn) : fn)();
  const STATE = { running: "Running", waiting: "Waiting", error: "Error", "no data": "No data" };

  // The stricter test (python/reports/stock_algo/books.json): each input stops before the order is filled, on hourly prices
  // of years the models had not seen. Rupees a trade, deepest fall, what the first test said, and the checks it failed.
  const TESTED = {
    s5_intraday: [161, -111868, 198, ["near", "later", "seeds", "few", "fall", "slip"]],
    s5_btst: [937, -148901, 1954, ["near", "fall", "timing"]],
    s5_btst2: [610, -173089, 945, ["near", "later", "fall", "timing"]],
    s5_multiday: [974, -384708, 1114, ["near", "fall", "timing"]],
    s5_sell: [-35, -799765, 28, ["later", "seeds", "few", "fall", "timing", "slip", "costs"]],
    s5_buy: [1143, -381830, 1276, ["near", "later", "fall"]],
    s6: [416, -236430, 478, ["near", "later", "fall", "timing"]],
  };
  const WHY = { near: "nearby settings change it a lot", later: "it kept less in the later years", seeds: "training it again changes the result", few: "a few trades make most of it",
    fall: "a year can fall by more than ₹25,000", timing: "filling one price later did better", slip: "it doesn't survive double slippage", costs: "costs take all of it" };
  function tested(id) {
    const t = TESTED[id];
    if (!t) return "";
    const why = t[3].map((k) => WHY[k]).join("; ");
    return `<div><b>The reviewer failed this book</b><div>Unseen test, ${id === "s5_intraday" ? "2025 and 2026" : "2024 to 2026"}, using only what was known when each order went in: <b>${signed(t[0])}</b> a trade and a deepest fall of <b>${rs(Math.abs(t[1]))}</b>. The first test said ${signed(t[2])}, with prices from the last minutes of the day. One lot, estimated option prices.</div>
      <div>${num(t[3].length)} of 16 checks failed: ${why}. 3 more could not run, because they need real option quotes: the estimates against real prices, thin prices, and order size against volume.</div></div>`;
  }

  function frame() {
    page.innerHTML = `<section class="card ah-card">
        <div class="ah-top"><div><div class="ah-label">Stock books today <span class="ah-paper">Paper</span></div>
          <div class="ah-big" id="sa-total">—</div><div class="ah-sub" id="sa-sub"></div></div>
          <span id="sa-state" class="status-pill">Loading</span></div>
        <div class="book-chips" id="sa-tabs" role="tablist" aria-label="Pick a stock book"></div>
        <div class="note" id="sa-msg"></div></section>
      <section class="card" id="sa-book" hidden>
        <div class="card-head"><div><div class="h2" role="heading" aria-level="2" id="sa-name"></div><div class="note" id="sa-rules" data-about="1"></div></div></div>
        <div class="stat-row" id="sa-tiles"></div>
        <div class="advice" id="sa-off" hidden><div><b>Profile 6 is switched off in this release</b><div>It is built, with its trade manager, and opens no trade. Profile 5's six books run.</div></div></div>
        <div class="advice" id="sa-tested"></div>
        <div class="sec-title">Open now <span id="sa-open-n" class="muted"></span></div>
        <div id="sa-open" class="apos-grid"></div>
        <div class="sec-title">Closed today</div>
        <div id="sa-closed" class="aclosed"></div>
        <details class="fold-line" id="sa-older-fold"><summary>Earlier closed trades</summary><div id="sa-older" class="aclosed"></div></details>
        <details class="fold-line"><summary>Why trades were taken or skipped</summary><ul class="algo-list" id="sa-why"></ul></details>
      </section>
      <section class="card" id="sa-all" hidden>
        <div class="card-head"><div class="h2" role="heading" aria-level="2">Compare books</div></div>
        <div class="table-wrap"><table class="num" id="sa-table"></table></div></section>`;
    page.addEventListener("click", (ev) => {
      const b = ev.target.closest("[data-sim]");
      if (!b) return;
      sel = b.dataset.sim;
      try { localStorage.setItem(KEY, sel); } catch (e) { /* private mode */ }
      draw();
      if (b.tagName === "TR") el("sa-book").scrollIntoView({ behavior: "smooth", block: "start" });
    });
  }
  const el = (id) => document.getElementById(id);

  function draw() {
    const v = data || {}, s = v.status || {}, sims = v.sims || [];
    const st = el("sa-state");
    if (!v.ready) {
      st.textContent = v.failed ? "Error" : "Not started";
      st.className = "status-pill" + (v.failed ? " bad" : "");
      el("sa-sub").textContent = v.failed ? `Could not be read: ${v.failed}` : "The stock algo has not run yet. It starts at 8:50 AM on a trading day.";
      el("sa-book").hidden = el("sa-all").hidden = true;
      return;
    }
    st.textContent = STATE[s.state] || s.state || "—";
    st.className = "status-pill " + (s.state === "running" ? "ok" : s.state === "error" || s.state === "no data" ? "bad" : "");
    if (!sims.some((x) => x.id === sel)) sel = "s5_btst";
    const x = sims.find((y) => y.id === sel) || sims[0], scan = v.scan;
    el("sa-msg").textContent = [s.message, scan && scan.ts ? `Last decision look ${when(scan.ts)}: ${num(scan.stocks)} stocks, ${num(scan.signals)} new signal${scan.signals === 1 ? "" : "s"}, ${num(scan.opened)} trade${scan.opened === 1 ? "" : "s"} opened.` : ""].filter(Boolean).join(" ");
    el("sa-tabs").innerHTML = sims.map((y) => `<button type="button" role="tab" data-sim="${esc(y.id)}" aria-selected="${y.id === x.id}"><span>${esc(y.name)}</span>
      <b class="${cls(dayOf(y))}">${y.off ? "Off" : signed(dayOf(y))}</b>${y.open ? `<i>${num(y.open)} open</i>` : ""}</button>`).join("");
    // on a phone the row of books scrolls: keep the picked one in sight
    const row = el("sa-tabs"), on = row.querySelector("[aria-selected=true]");
    if (on.offsetLeft + on.offsetWidth > row.scrollLeft + row.clientWidth || on.offsetLeft < row.scrollLeft) row.scrollLeft = on.offsetLeft - 8;
    el("sa-total").textContent = x.off ? "Off" : signed(dayOf(x));
    el("sa-total").className = "ah-big " + cls(dayOf(x));
    const open = x.positions || [], now = (r) => r.exit_ts && A.istDay(r.exit_ts) === A.today();
    const closed = (x.closed || []).filter(now), older = (x.closed || []).filter((r) => !now(r));
    el("sa-sub").textContent = x.off ? "Profile 6 opens no trade in this release" : `${x.name} · closed ${signed(x.today)} · open ${open.length ? signed(x.open_pnl) : "nothing"}`;
    el("sa-book").hidden = el("sa-all").hidden = false;
    el("sa-name").textContent = x.name;
    el("sa-rules").textContent = `${x.rules} Capital ${rs(x.capital)}, its own: nothing is shared with the F&O algo. A lot that needs more margin is still taken.`;
    el("sa-tiles").innerHTML = [stat("Total, closed", signed(x.net), cls(x.net)), stat("Won", pct(x.won)), stat("Worst fall", signed(x.dd), cls(x.dd)), stat("Margin in use", rs(x.margin)),
      ...(x.manager && x.manager.trades ? [stat("Managed trades", signed(x.manager.with), cls(x.manager.with)), stat("Same trades, no manager", signed(x.manager.without), cls(x.manager.without))] : [])].join("");
    el("sa-off").hidden = !x.off;
    el("sa-tested").innerHTML = tested(x.id);
    el("sa-open-n").textContent = open.length ? `· ${open.length}` : "";
    el("sa-open").replaceChildren(...open.map((r) => A.openCard(r, x.name)));
    if (!open.length) el("sa-open").innerHTML = "<div class=\"empty-line\">Nothing open.</div>";
    el("sa-closed").innerHTML = closed.length ? closed.map(A.closedRow).join("") + `<div class="note">${num(closed.length)} closed, ${num(closed.filter((r) => r.net > 0).length)} won</div>` : "<div class=\"empty-line\">No trade closed today.</div>";
    el("sa-older-fold").hidden = !older.length;
    el("sa-older").innerHTML = older.slice(0, 40).map(A.closedRow).join("");
    el("sa-why").innerHTML = (x.decisions || []).length ? x.decisions.map((d) => `<li><b>${when(d.ts)}</b> ${esc(A.PIECE[d.piece] || d.piece)}: ${esc(d.text)}</li>`).join("")
      : "<li class=\"note\">No decision yet. No trade is a normal outcome.</li>";
    el("sa-table").innerHTML = "<thead><tr><th class=\"left\">Book</th><th>Today</th><th>Total</th><th>Won</th><th>Worst fall</th></tr></thead><tbody>" +
      sims.map((y) => `<tr data-sim="${esc(y.id)}" class="${y.id === x.id ? "sel" : ""}"><td class="left"><b>${esc(y.name)}</b><div class="note">${y.off ? "Switched off" : `${num(y.trades)} trade${y.trades === 1 ? "" : "s"}${y.open ? ` · ${num(y.open)} open` : ""}`}</div></td>
        <td class="${cls(dayOf(y))}">${signed(dayOf(y))}</td><td class="${cls(y.net)}">${signed(y.net)}</td><td>${has(y.won) ? pct(y.won) : "—"}</td><td class="${cls(y.dd)}">${signed(y.dd)}</td></tr>`).join("") + "</tbody>";
  }

  async function load() {
    try {
      const res = await fetch("/data/recorder/stock_algo", { cache: "no-store" });
      const v = await res.json();
      if (res.status === 401 && v.login) { window.location.href = "/login"; return; }
      data = !res.ok || v.error ? { ready: false, failed: v.error || res.statusText } : v;
    } catch (e) { data = { ready: false, failed: e.message }; }
    keep(draw);
  }
  frame();
  const on = () => document.getElementById("app").dataset.current === "stockalgo";
  const show = () => { load(); clearInterval(timer); timer = setInterval(() => (on() ? !document.hidden && load() : clearInterval(timer)), 30000); };
  if (window.deskOnShow) window.deskOnShow.stockalgo = show;
  if (on()) show();
})();
