// The trade journal page: every closed trade from the simulator and the algo books, with why it was taken,
// what the order gateway advised and whether that advice was followed, and what it all adds up to.
(function () {
  "use strict";
  const byId = (id) => document.getElementById(id);
  const card = byId("journal-card");
  if (!card) return;

  const isNum = (v) => typeof v === "number" && Number.isFinite(v);
  const inr = (v) => (isNum(v) ? (v < 0 ? "−₹" : "₹") + Math.abs(Math.round(v)).toLocaleString("en-IN") : "–");
  const pct = (v) => (isNum(v) ? Math.round(v * 100) + "%" : "–");
  const tone = (v) => (isNum(v) ? (v > 0 ? "gd-pos" : v < 0 ? "gd-neg" : "") : "");
  const el = (tag, cls, text) => {
    const n = document.createElement(tag);
    if (cls) n.className = cls;
    if (text !== undefined && text !== null) n.textContent = String(text);
    return n;
  };

  const state = { days: 30, show: "all", data: null, busy: false, open: new Set() };

  function tile(k, v, cls) {
    const t = el("div", "algo-tile");
    t.append(el("div", "k", k), el("div", "v " + (cls || ""), v));
    return t;
  }

  const onStocks = () => document.getElementById("app").dataset.area === "stocks";

  function drawTiles(d) {
    const box = byId("journal-tiles");
    box.replaceChildren();
    const t = d.total || {};
    const followed = (d.advice || []).find((g) => g.group === "followed");
    const against = (d.advice || []).find((g) => g.group === "against");
    box.append(
      tile("Closed trades", String(t.trades || 0)),
      tile("Net", inr(t.net), tone(t.net)),
      tile("Win rate", pct(t.win_rate)),
      tile("Average trade", inr(t.avg), tone(t.avg)),
      tile("Best · worst", `${inr(t.best)} · ${inr(t.worst)}`),
      onStocks() ? tile("Yours · picks · algo", ["own", "pick", "algo"].map((g) => ((d.advice || []).find((x) => x.group === g) || {}).net).map(inr).join(" · "))
        : tile("Followed vs against", `${followed ? inr(followed.net) : "–"} · ${against ? inr(against.net) : "–"}`),
    );
  }

  function table(id, head, rows) {
    const t = byId(id);
    t.replaceChildren();
    const hr = t.createTHead().insertRow();
    head.forEach((h, i) => hr.append(el("th", i === 0 ? "text" : "", h)));
    const tb = t.createTBody();
    if (!rows.length) {
      const r = tb.insertRow();
      const c = r.insertCell();
      c.colSpan = head.length;
      c.className = "text note";
      c.textContent = "No closed trades in this period yet.";
      return;
    }
    for (const cells of rows) {
      const r = tb.insertRow();
      cells.forEach((c, i) => {
        const td = r.insertCell();
        if (i === 0) td.className = "text";
        if (c && typeof c === "object") { td.textContent = c.text; if (c.cls) td.className += " " + c.cls; }
        else td.textContent = c;
      });
    }
  }

  function drawAdvice(d) {
    table("journal-advice", ["Group", "Trades", "Won", "Win rate", "Net", "Average"],
      (d.advice || []).map((g) => [g.label, g.trades, g.won, pct(g.win_rate), { text: inr(g.net), cls: tone(g.net) },
        { text: inr(g.avg), cls: tone(g.avg) }]));
  }

  function drawSignals(d) {
    table("journal-signals", ["Strategy or signal", "Where", "Trades", "Win rate", "Net", "Worst"],
      (d.by_signal || []).slice(0, 25).map((s) => [s.name, s.source === "algo" ? "Algo" : "Simulator", s.trades, pct(s.win_rate),
        { text: inr(s.net), cls: tone(s.net) }, { text: inr(s.worst), cls: tone(s.worst) }]));
  }

  const GROUP_BADGE = {
    followed: ["Followed the gateway", "ok"],
    against: ["Against the gateway", "warn"],
    none: ["No verdict", ""],
    algo: ["Algo", ""],
    own: ["Your own", "ok"],
    pick: ["Daily pick", ""],
  };

  function shown(e) {
    if (state.show === "all") return true;
    if (state.show === "against") return e.group === "against";
    return e.source === state.show;
  }

  function adviceLine(a) {
    if (!a) return "";
    const bits = [];
    if (typeof a.take === "boolean") bits.push(a.take ? "Gateway said take it" : "Gateway said avoid it");
    else if (a.verdict_error) bits.push("No verdict: " + a.verdict_error);
    if (isNum(a.prob_profit)) bits.push("chance of profit " + pct(a.prob_profit));
    if (isNum(a.expected_value)) bits.push("expected " + inr(a.expected_value));
    if (isNum(a.suggested_sl) && isNum(a.sl_gd) && Math.round(a.suggested_sl) !== Math.round(a.sl_gd)) {
      bits.push(`SL ${inr(a.sl_gd)} (suggested ${inr(a.suggested_sl)})`);
    }
    if (isNum(a.suggested_target) && isNum(a.target_gd) && Math.round(a.suggested_target) !== Math.round(a.target_gd)) {
      bits.push(`target ${inr(a.target_gd)} (suggested ${inr(a.suggested_target)})`);
    }
    return bits.join(" · ");
  }

  function entryRow(e) {
    const row = el("div", "journal-entry");
    const head = el("div", "journal-entry-head");
    const left = el("div", "journal-entry-title");
    left.append(el("b", "", e.title || e.signal || "Trade"));
    const g = GROUP_BADGE[e.group] || GROUP_BADGE.none;
    left.append(el("span", "jbadge " + g[1], e.source === "algo" ? e.book : g[0]));
    const right = el("div", "journal-entry-net " + tone(e.net), inr(e.net));
    head.append(left, right);
    row.append(head);
    // a trade held over nights says the day it opened
    const from = String(e.opened || ""), same = from.slice(0, 10) === String(e.day);
    const day = onStocks() && !same && !isNaN(new Date(from.slice(0, 10))) ? new Date(from.slice(0, 10) + "T00:00:00").toLocaleDateString("en-IN", { day: "numeric", month: "short" }) + " " : "";
    const why = ((window.deskAlgoCards || {}).EXIT || {})[e.exit_why] || e.exit_why;
    const times = el("div", "note", `${day}${from.slice(11, 16) || e.opened || ""} to ${String(e.closed || "").slice(11, 16)}` + (why ? " · closed: " + why : ""));
    row.append(times);
    if (e.legs && e.legs.length) row.append(el("div", "journal-legs", e.legs.join("   ·   ")));
    if (e.why) row.append(el("div", "journal-why", (e.source === "algo" ? "Model's reason: " : "Your reason: ") + e.why));
    const adv = adviceLine(e.advice);
    if (adv) row.append(el("div", "note", adv));
    if (e.editable && !window.DESK_GUEST) {
      const noteRow = el("div", "journal-note-row");
      const inp = el("input");
      inp.type = "text";
      inp.maxLength = 500;
      inp.placeholder = "What did you learn from this trade?";
      inp.value = e.note || "";
      const save = el("button", "quiet row-btn", "Save note");
      save.type = "button";
      save.addEventListener("click", async () => {
        save.disabled = true;
        try {
          const book = e.book === "Stocks simulator" ? { book: "stocks" } : {};
          await window.deskApp.getJson("/data/simlab" + (book.book ? "?book=stocks" : ""), { method: "POST", headers: { "Content-Type": "application/json" },
            body: JSON.stringify(Object.assign({ action: "journal_note", trade_id: e.id, note: inp.value }, book)) });
          e.note = inp.value.trim();
          save.textContent = "Saved";
          setTimeout(() => { save.textContent = "Save note"; }, 1500);
        } catch (err) {
          save.textContent = "Not saved";
          byId("journal-note").textContent = "Note not saved: " + err.message;
        } finally {
          save.disabled = false;
        }
      });
      inp.addEventListener("keydown", (ev) => { if (ev.key === "Enter") save.click(); });
      noteRow.append(inp, save);
      row.append(noteRow);
    } else if (e.note) {
      row.append(el("div", "note", e.note));
    }
    return row;
  }

  function drawDays(d) {
    const box = byId("journal-days-list");
    box.replaceChildren();
    const entries = (d.entries || []).filter(shown);
    if (!entries.length) {
      box.append(el("div", "note", state.show === "all" ? (onStocks() ? "No closed stock trade in this period yet. Trades you close in the Stocks simulator and the stock algo's show up here."
        : "No closed trades in this period yet. Trades you close in the simulator and the algo books' trades show up here.")
        : "Nothing matches this filter in this period."));
      return;
    }
    const byDay = new Map();
    for (const e of entries) {
      if (!byDay.has(e.day)) byDay.set(e.day, []);
      byDay.get(e.day).push(e);
    }
    const dayTotals = new Map((d.by_day || []).map((x) => [x.day, x]));
    let first = true;
    for (const [day, list] of byDay) {
      const det = el("details", "journal-day");
      if (first && !state.open.size) state.open.add(day);
      det.open = state.open.has(day);
      det.addEventListener("toggle", () => { if (det.open) state.open.add(day); else state.open.delete(day); });
      const sum = el("summary");
      const tot = dayTotals.get(day) || {};
      const net = state.show === "all" ? tot.net : list.reduce((s, e) => s + (e.net || 0), 0);
      const dt = new Date(day + "T00:00:00");
      const label = isNaN(dt) ? day : dt.toLocaleDateString("en-IN", { weekday: "short", day: "numeric", month: "short" });
      sum.append(el("span", "", label), el("span", "note", ` ${list.length} trade${list.length === 1 ? "" : "s"} `), el("b", tone(net), inr(net)));
      det.append(sum);
      for (const e of list) det.append(entryRow(e));
      box.append(det);
      first = false;
    }
  }

  function draw() {
    const d = state.data;
    if (!d) return;
    drawTiles(d);
    drawAdvice(d);
    drawSignals(d);
    drawDays(d);
    byId("journal-note").textContent = (d.note ? d.note + ". " : "") + `From ${d.from} to ${d.to}. Groww orders are not in the journal; the ${onStocks() ? "Stocks simulator and the stock algo's books" : "simulator and algo books"} are.`;
  }

  async function load() {
    if (state.busy || !window.deskApp) return;
    state.busy = true;
    const stocks = onStocks();
    try {
      const got = await window.deskApp.getJson(`/data/journal?days=${state.days}${stocks ? "&book=stocks" : ""}`);
      if (stocks === onStocks()) { state.data = got; draw(); }
    } catch (err) {
      byId("journal-note").textContent = "Could not load the journal: " + err.message;
    } finally {
      state.busy = false;
      if (stocks !== onStocks()) load();   // the side changed while it was reading
    }
  }

  function segment(id, attr, onPick) {
    byId(id).addEventListener("click", (ev) => {
      const b = ev.target.closest("button[" + attr + "]");
      if (!b) return;
      byId(id).querySelectorAll("button").forEach((x) => x.setAttribute("aria-selected", String(x === b)));
      onPick(b.getAttribute(attr));
    });
  }
  segment("journal-days", "data-days", (v) => { state.days = Number(v); state.open.clear(); load(); });
  segment("journal-filter", "data-show", (v) => { state.show = v; draw(); });

  // The older paper trader stays reachable, folded away.
  const fold = byId("paper-fold-toggle");
  const old = byId("sim-card");
  if (fold && old) {
    const setFold = (open) => {
      document.body.classList.toggle("paper-old-open", open);
      fold.setAttribute("aria-expanded", String(open));
      fold.textContent = open ? "Hide it" : "Show it";
      try { localStorage.setItem("desk.paperOld", open ? "1" : "0"); } catch (e) { /* private mode */ }
    };
    let open = false;
    try { open = localStorage.getItem("desk.paperOld") === "1"; } catch (e) { /* private mode */ }
    setFold(open);
    fold.addEventListener("click", () => setFold(fold.getAttribute("aria-expanded") !== "true"));
  }

  // Load when the page is shown, and every minute while it stays on screen.
  const visible = () => card.classList.contains("page-on");
  new MutationObserver(() => { if (visible()) load(); }).observe(card, { attributes: true, attributeFilter: ["class"] });
  let side = onStocks();
  document.addEventListener("desk-area", () => {
    if (side === onStocks()) return;
    side = onStocks();
    state.open.clear();
    if (state.show === "against") byId("journal-filter").querySelector("[data-show=all]").click();
    if (visible()) load();
  });
  setInterval(() => { if (visible() && !document.hidden) load(); }, 60000);
  if (visible()) load();
})();
