// Phase 4 design pages: every new screen of the desk on sample data. Nothing here talks to the desk.
// desk.html#PAGE?theme=dark&state=empty&open=KEY   pages: today breakouts calls trades market algo models
(function () {
  const S = window.SAMPLE, M = window.MODELS;
  const [page0, qs] = location.hash.slice(1).split("?");
  const q = new URLSearchParams(qs || "");
  const st = { page: page0 || "today", area: q.get("area"), open: q.get("open"), empty: q.get("state") === "empty", dir: q.get("dir") || "up", ix: "NIFTY", menu: q.get("menu") === "open" };
  if (q.get("shot")) document.documentElement.classList.add("shot");
  if (q.get("theme")) document.documentElement.dataset.theme = q.get("theme");
  const phone = () => innerWidth < 960;
  const ico = (k) => `<svg class="ico" viewBox="0 0 24 24" aria-hidden="true">${window.ICONS[k] || ""}</svg>`;
  const n = (v, d = 0) => v.toLocaleString("en-IN", { minimumFractionDigits: d, maximumFractionDigits: d });
  const sg = (v, d = 1, u = "%") => `${v > 0 ? "+" : v < 0 ? "−" : ""}${n(Math.abs(v), d)}${u}`;
  const cls = (v) => (v > 0 ? "pos" : v < 0 ? "neg" : "");
  const rs = (v) => `${v < 0 ? "−" : "+"}₹${n(Math.abs(v))}`;
  const STOCKS = [["breakouts", "Breakouts"], ["trades", "Option trades"], ["chain", "Option chain"]];
  const FNO = [["market", "Market"], ["strategies", "Strategies"], ["algo", "Algo"], ["opening", "Opening prices"], ["footprint", "Footprint"]];
  const BOTH = [["today", "Today"], ["simulation", "Simulation"], ["positions", "Journal"], ["charts", "Charts"], ["models", "Models"], ["news", "News"]];
  const ACC = [["orders", "Groww orders"], ["settings", "Settings"]];
  const TITLES = { today: "Today", breakouts: "Breakouts", calls: "Breakouts", trades: "Option trades", market: "Market", algo: "Algo", models: "Models" };
  const area = () => st.area || (["market", "algo", "strategies"].includes(st.page) ? "fno" : "stocks");
  const cur = () => (st.page === "calls" ? "breakouts" : st.page);

  const sw = (c) => `<div class="area ${c}" role="tablist" aria-label="Section">
    <button role="tab" data-area="stocks" aria-selected="${area() === "stocks"}">Stocks</button>
    <button role="tab" data-area="fno" aria-selected="${area() === "fno"}">F&amp;O</button></div>`;
  const nav = (list) => list.map(([k, t]) => `<button class="nav-item" data-go="${k}" ${k === cur() ? 'aria-current="page"' : ""}>${ico(k)}<span>${t}</span></button>`).join("");
  const fold = (t, body, open) => `<details class="fold-line" ${open ? "open" : ""}><summary>${t}</summary>${body}</details>`;
  const tag = (t, c = "") => `<span class="tag ${c}">${t}</span>`;

  // ------------------------------------------------------------------ Today
  function today() {
    const g = S.gap, lo = -220, hi = 220, x = (v) => ((v - lo) / (hi - lo)) * 100, gp = S.gift.value - S.spot;
    const cues = S.cues.map(([a, b, c]) => `<div class="cue"><span>${a}</span><b>${b}<i class="${["US VIX","Brent crude","USD/INR"].includes(a) ? "muted" : cls(c)}">${sg(c, 2)}</i></b></div>`).join("");
    const none = `<div class="empty"><b>No overnight readings yet</b><span>They start with the first morning after the data recorders go live. Until then this card shows only the usual range for the open.</span></div>`;
    const list = (a, d) => a.slice(0, 3).map((r) => `<div class="ln2"><b>${r[0]}</b><b class="${d}">${r[3]}%</b></div>`).join("");
    return `<section class="card"><div class="open-card">
      <div class="open-main"><div class="eyebrow">Before the open, 8:45 AM</div>
        <p class="lead">${st.empty ? "Nifty usually opens within 130 points of its close" : `Nifty looks set to open about ${gp} points up`}</p>
        <p class="sub">${st.empty ? "" : "That is well inside a usual night, so nothing here asks for a change of plan."}</p>
        <div class="range ${st.empty ? "short" : ""}"><div class="axis"></div><div class="band" style="left:${x(g.lo)}%;width:${x(g.hi) - x(g.lo)}%"></div>
          <div class="pin" style="left:${x(0)}%"></div>${st.empty ? "" : `<div class="dot" style="left:${x(gp)}%"></div><span class="t up" style="left:${x(gp)}%"><b>GIFT Nifty ${n(S.gift.value)}</b></span>`}
          <span class="t dn" style="left:${x(0)}%">Close ${n(S.spot)}</span><span class="t dn" style="left:${x(g.lo)}%">${n(S.spot + g.lo)}</span><span class="t dn" style="left:${x(g.hi)}%">${n(S.spot + g.hi)}</span></div>
        <div class="note">Green is where 8 in 10 nights like this one have opened.</div></div>
      <div>${st.empty ? none : `<div class="cues">${cues}</div>`}</div></div>
      ${fold("How the desk uses this", `<p class="note">The green range comes from the overnight gap model. The world markets on the right are for you to read. They are saved every morning, and join the model only if tests show they make it better.</p>`)}</section>
    <div class="cols three">
      <section class="card"><div class="card-head"><div class="h2">Stocks to watch</div>${st.empty ? "" : `<button class="link" data-go="breakouts">All 23</button>`}</div>${st.empty ? `<div class="empty"><b>The first lists come tonight</b><span>The model reads the day after the market closes.</span></div>` : ""}
        <div class="cols" ${st.empty ? "hidden" : ""} style="grid-template-columns:1fr 1fr;gap:18px"><div><div class="eyebrow">Could jump</div>${list(S.up, "pos")}</div><div><div class="eyebrow">Could drop</div>${list(S.down, "neg")}</div></div></section>
      <section class="card"><div class="card-head"><div class="h2">Your trades</div><button class="link" data-go="algo">Algo</button></div>
        <div><div class="ln2"><span>Held overnight</span><b>4 trades</b></div><div class="ln2"><span>Index books, Monday</span><b class="pos">+₹4,140</b></div><div class="ln2"><span>Stock options, Monday</span>${st.empty ? "<b>None yet</b>" : `<b class="neg">−₹1,260</b>`}</div></div></section>
      <section class="card"><div class="card-head"><div class="h2">Dates that matter</div><button class="link" data-go="news">News</button></div>
        <div><div class="ln2"><span>Today</span><b>Nifty weekly expiry</b></div><div class="ln2"><span>24 Dec</span><b>COFORGE results</b></div><div class="ln2"><span>25 Dec</span><b>Market closed</b></div></div></section>
    </div>`;
  }

  // ------------------------------------------------------------------ Stocks: breakouts
  const px = (v) => n(v, v < 100 ? 2 : 0);
  function more(r, up) {
    const [s, , c, p, ag, lv, , vol, mv, atr, cost, tags] = r;
    const d = up ? 1 : -1, stop = c - d * atr, goal = c + d * 2 * atr, x = (v) => ((v - stop) / (goal - stop)) * 100;
    return `<div class="brk-more"><div class="ladder"><div class="ln"></div><div class="mk" style="left:${x(c)}%"></div><div class="mk" style="left:${x(lv)}%;background:var(--series-1)"></div>
      <span class="t" style="left:0;top:40px">Stop ${px(stop)}</span><span class="t" style="left:${x(c)}%;top:40px">Now ${px(c)}</span><span class="t" style="left:${x(lv)}%;top:2px">Breakout ${px(lv)}</span><span class="t" style="left:100%;top:40px">Target ${px(goal)}</span></div>
      <div class="facts4"><div><span>Expected move</span><b>${sg(d * mv)}</b></div><div><span>Volume</span><b>${vol}x usual</b></div><div><span>Chance of the opposite</span><b>${ag}%</b></div><div><span>Option trading cost</span><b>${cost == null ? "No options" : st.empty ? "Not recorded" : cost + "%"}</b></div></div>
      <div class="btns">${tags.includes("Watch only") ? "" : `<button class="main" data-go="trades">See its option trade</button>`}<button>Chart</button><button>Open in Groww</button></div></div>`;
  }
  function rows(list, up) {
    const top = phone() ? 7 : 9;
    return `<div class="${up ? "up" : "down"}">` + list.slice(0, top).map((r, i) => {
      const [s, sec, c, p, , lv, broke, , , , , tags] = r, away = Math.abs(lv / c - 1) * 100;
      return `<div class="brk"><button class="brk-row" data-row="${s}"><span class="no">${i + 1}</span><span><span class="nm">${s}${tags.map((t) => tag(t, t === "Watch only" ? "" : "warn")).join("")}</span><span class="se">${sec}, ${px(c)}</span></span>
        <span class="conf"><span class="tr"><span class="fi" style="width:${p * 2.5}%"></span><span class="us" style="left:${12 * 2.5}%"></span></span><b>${p}%</b></span>
        <span class="lv"><b>${px(lv)}</b>${broke ? "broke out" : away.toFixed(1) + "% away"}</span></button>${st.open === s ? more(r, up) : ""}</div>`;
    }).join("") + (list.length > top ? `<div class="brk" style="padding:10px 0 0"><button class="link">Show all ${list.length}</button></div>` : "") + `</div>`;
  }
  const tabs = () => `<div class="seg" role="tablist"><button role="tab" data-go="breakouts" aria-selected="${st.page === "breakouts"}">Today's lists</button><button role="tab" data-go="calls" aria-selected="${st.page === "calls"}">How past calls did</button></div>`;
  function breakouts() {
    const h = (t, k, note) => `<div class="brk-head"><div class="h2">${t} <span class="muted">${k}</span></div><span class="key"><i></i>${note}</span></div>`;
    const U = `<section class="card">${h("Could jump", S.up.length, "any stock: 12%")}${rows(S.up, true)}</section>`;
    const D = `<section class="card">${h("Could drop", S.down.length, "any stock: 12%")}${rows(S.down, false)}<div class="note">Trust the order here, not the percent. In tests the top of this list said 27% and 15% happened.</div></section>`;
    const pick = `<div class="seg" style="display:grid;grid-template-columns:1fr 1fr" role="tablist"><button role="tab" data-dir="up" aria-selected="${st.dir === "up"}">Could jump ${S.up.length}</button><button role="tab" data-dir="down" aria-selected="${st.dir === "down"}">Could drop ${S.down.length}</button></div>`;
    return `<section class="card flat"><p class="lead">14 stocks could jump in the next 5 sessions, 9 could drop</p><p class="sub">Ranked by the model's confidence, from Monday's close. These are forecasts, not trades.</p></section>
      ${tabs()}${phone() ? pick + (st.dir === "up" ? U : D) : `<div class="cols">${U}${D}</div>`}`;
  }
  function calls() {
    const yr = { Up: [[2024, 20.7, 13.4], [2025, 15.7, 10.2], [2026, 18.8, 12.0]], Down: [[2024, 13.5, 11.0], [2025, 13.0, 8.6], [2026, 14.7, 11.9]] };
    const bars = (a) => a.map(([y, l, b]) => `<div class="pair"><span class="yr">${y}</span><div class="pbar a"><i style="width:${l * 3.4}%"></i><b>${n(l, 1)}%</b></div><div class="pbar b"><i style="width:${b * 3.4}%"></i><span>${n(b, 1)}%</span></div></div>`).join("");
    const lg = `<div><span class="lg"><i style="background:var(--series-1)"></i>Its top 10 each day</span><span class="lg"><i style="background:var(--axis)"></i>Any stock</span></div>`;
    const log = st.empty ? `<div class="empty"><b>No live calls scored yet</b><span>Every call is saved from the first evening the model runs. The first results come 5 sessions later.</span></div>`
      : `<div class="table-wrap"><table class="plist"><thead><tr><th class="text">Stock</th><th class="text">Call</th><th class="text">Said</th><th class="text">What happened</th><th class="text hide-p">Miss on size</th></tr></thead><tbody>${S.scored.map(([d, s, k, p, got, hit, exp]) =>
        `<tr><td>${s}<div class="note">${d}</div></td><td>${k}</td><td>${p}%, ${sg(exp)}</td><td><b class="${cls(got)}">${sg(got)}</b> ${hit ? tag("Big move", "good") : tag("No big move")}</td><td class="hide-p">${n(Math.abs(got - exp), 1)} points</td></tr>`).join("")}</tbody></table></div>`;
    return `<section class="card flat"><p class="lead">The lists beat picking any stock, but most calls still don't come true</p><p class="sub">In 2026, about 19 in 100 of its top calls up went big, against 12 in 100 for any stock.</p></section>${tabs()}
      <div class="cols"><section class="card"><div class="h2">Went big up</div>${lg}<div>${bars(yr.Up)}</div></section><section class="card"><div class="h2">Went big down</div>${lg}<div>${bars(yr.Down)}</div></section></div>
      <div class="note">The bars are real test results, on years the model had not seen.${st.empty ? "" : " The calls below are samples."}</div>
      <section class="card"><div class="card-head"><div class="h2">Latest calls, scored</div>${st.empty ? "" : `<span class="note">182 scored, 115 waiting</span>`}</div>${log}${fold("What the misses are used for", `<p class="note">Every miss is kept with the inputs the model saw that day, so the next retrain learns from it.</p>`)}</section>`;
  }

  // ------------------------------------------------------------------ Stocks: option trades
  function trades() {
    if (st.empty) return `<section class="card flat"><p class="lead">No stock option trades yet</p><p class="sub">The first ones open in the simulator the morning after the first forecast.</p></section>
      <div class="empty"><b>Real trading costs are not known yet</b><span>The desk guesses them until it has recorded a stock's option prices. Trades on a guessed cost say so.</span></div>
      <section class="card"><div class="h2">Two ways of picking, side by side</div><p class="sub">Today's rule and the learned ranking each take their own picks, one lot each, with no limit on how many. You compare them here.</p></section>`;
    const pos = S.trades.map((t) => `<div class="apos"><div class="apos-top"><div class="apos-name"><b>${t.n}</b> <span class="apos-dir ${t.d.toLowerCase()}">${t.d}</span><div class="note">${t.t}, ${t.lots}</div></div><div class="apos-pnl ${cls(t.pl)}">${rs(t.pl)}</div></div>
      <div class="apos-meter"><div class="apos-track"><span class="apos-mark" style="left:${t.at * 100}%"></span></div><div class="apos-ends"><span class="neg">Stop ${t.stop}</span><span class="pos">Target ${t.goal}</span></div></div>
      <div class="costline"><span class="grow">Cost to trade: ${t.cost}</span></div><div class="note">Picked by: ${t.book === "Both" ? "both" : t.book.toLowerCase()}</div></div>`).join("");
    return `<section class="card flat"><p class="lead">Stock options are up ₹6,680 today</p><p class="sub">Simulator only. One lot of every pick, no limits, so each pick can be compared.</p></section>
      <div class="bk"><div><span class="eyebrow">Today's rule</span><span class="v pos">+₹4,550</span><span class="note">2 open, all time −₹8,240</span></div><div><span class="eyebrow">Learned ranking</span><span class="v pos">+₹8,550</span><span class="note">2 open, all time +₹3,110</span></div></div>
      <div class="note">BSE is in both, so it counts once in the total. Neither has passed the strategy reviewer, so neither can place real orders.</div>
      <section class="card"><div class="h2">Open now <span class="muted">3</span></div><div class="apos-grid">${pos}</div></section>
      <section class="card"><div class="h2">Picked for tomorrow</div><div class="table-wrap"><table class="plist"><thead><tr><th class="text">Stock</th><th class="text">Option trade</th><th class="text hide-p">Trading cost</th><th class="text">What happens</th></tr></thead><tbody>${S.picks.map(([s, d, t, c, w, ok]) =>
        `<tr><td>${s} <span class="apos-dir ${d.toLowerCase()}">${d}</span></td><td>${t === "None" ? '<span class="muted">No trade</span>' : t}</td><td class="hide-p">${c}</td><td>${ok ? w : `<span class="muted">${w}</span>`}</td></tr>`).join("")}</tbody></table></div></section>`;
  }

  // ------------------------------------------------------------------ F&O: market and algo
  function market() {
    const ix = S.indices.map((i) => `<button class="ix" role="tab" data-ix="${i.k}" aria-selected="${i.k === st.ix}"><span class="n">${i.n}</span><span class="p">${i.p}</span><span class="${cls(i.c)}" style="font-size:12px">${sg(i.c, 2)}</span>${i.cost ? tag(i.cost, "warn") : `<span class="e">${i.e}</span>`}</button>`).join("");
    const f = S.flow, e = st.empty;
    const flow = `<div class="flow"><div><span>Puts to calls</span><b>${f.pcr}</b><em>more puts open</em></div><div><span>Option prices</span><b>${e ? "1 of 20 days" : f.ivrank + " of 100"}</b><em>${e ? "still collecting" : "cheap for this year"}</em></div>
      <div><span>Most calls at</span><b>${f.call}</b><em>1.4% above</em></div><div><span>Most puts at</span><b>${f.put}</b><em>0.5% below</em></div><div><span>Foreign funds</span><b>${e ? "Not received" : f.fii + " short"}</b><em>${e ? "NSE gave no file today" : "index futures, net"}</em></div></div>`;
    const mx = Math.max(...S.chain.flatMap((r) => [r[3], r[7]]));
    const gapc = (v) => `<span class="gapc ${v > 1.2 ? "wide" : ""}">${v > 1.2 ? "wide gap " : "gap "}${v}%</span>`;
    const body = S.chain.map((r) => {
      const [k, cp, cc, co, cg, pp, pc, po, pg] = r;
      const row = `<tr><td class="hide-p">${n(co, 1)}L</td><td><b>${n(cp, 1)}</b> <small class="${cc > 0 ? "up" : "down"}">${sg(cc)}</small><br>${gapc(cg)}</td>
        <td class="st">${n(k)}<div class="gc-bars"><span><i class="call" style="width:${(co / mx) * 100}%"></i></span><span><i class="put" style="width:${(po / mx) * 100}%"></i></span></div></td>
        <td><b>${n(pp, 1)}</b> <small class="${pc > 0 ? "up" : "down"}">${sg(pc)}</small><br>${gapc(pg)}</td><td class="hide-p">${n(po, 1)}L</td></tr>`;
      return row + (k === 26100 ? `<tr class="sp"><td colspan="5"><span>Nifty ${n(S.spot)}</span></td></tr>` : "");
    }).join("");
    return `<div class="ixs" role="tablist" aria-label="Index">${ix}</div>
      <section class="card"><div class="card-head"><div class="h2">Option chain</div><div class="seg small"><button aria-selected="true">29 Dec</button><button aria-selected="false">5 Jan</button><button aria-selected="false">27 Jan</button></div></div>
      ${flow}<div class="note">Gap is the difference between the buying and selling price. Getting in and out of one lot of the 26,150 call and put costs about ₹62. The five figures above are from yesterday's close.</div>
      <div class="table-wrap"><table class="ch"><thead><tr><th class="hide-p">Call OI</th><th>Call price</th><th>Strike</th><th>Put price</th><th class="hide-p">Put OI</th></tr></thead><tbody>${body}</tbody></table></div></section>`;
  }
  function algo() {
    const ad = st.empty ? `<b>No advice yet.</b> It starts with the next multi-day trade.` : `<b>It would close this before the weekend.</b> It sees an 11% chance of a loss past twice the risk.`;
    return `<section class="card ah-card"><div class="ah-top"><div><div class="ah-label">Algo books today <span class="ah-paper">Paper</span></div><div class="ah-big pos">+₹4,140</div><div class="ah-sub">Profile 5, closed +₹2,300, open +₹1,840</div></div>${tag("Running", "good")}</div>
      <div class="book-chips"><button aria-selected="true"><span>Profile 5</span><b class="pos">+₹4,140</b><i>1 open</i></button><button><span>Profile 1</span><b class="neg">−₹1,020</b><i>1 open</i></button><button><span>Profile 2</span><b>₹0</b><i></i></button><button><span>Profile 6</span><b class="pos">+₹900</b><i></i></button></div></section>
      <section class="card"><div class="h2">Open now</div><div class="apos-grid" style="grid-template-columns:repeat(auto-fill,minmax(min(100%,420px),1fr))"><div class="apos"><div class="apos-top"><div class="apos-name"><b>Short strangle</b><div class="note">25,700 put and 26,600 call, 1 lot</div></div><div class="apos-pnl pos">+₹1,840</div></div>
      <div class="apos-meter"><div class="apos-track"><span class="apos-mark" style="left:79%"></span></div><div class="apos-ends"><span class="neg">Stop −₹4,900</span><span class="pos">Target +₹3,600</span></div></div>
      <div class="advice">${ico("models")}<div class="grow"><div class="eyebrow">Trade manager, watching only</div>${ad}</div></div><div class="apos-when">The book's own rules decide. Closes by 29 Dec.</div></div></div></section>
      <section class="card"><div class="h2">Would the manager have helped?</div>${st.empty ? `<div class="empty"><b>Nothing to compare yet</b><span>Each closed trade adds one line here. It stays on watch for its first 4 to 6 weeks.</span></div>`
      : `<div class="stat-row"><div class="stat"><div class="k">As traded</div><div class="v neg">−₹2,310</div></div><div class="stat"><div class="k">With advice</div><div class="v neg">−₹1,480</div></div><div class="stat"><div class="k">Closed trades</div><div class="v">9</div></div></div><div class="note">Nine trades are too few to judge. It stays on watch for its first 4 to 6 weeks.</div>`}</section>`;
  }

  // ------------------------------------------------------------------ Models
  const fmt = (v, u) => (v == null ? "–" : u === "%" ? `${Math.round(v * 100)}%`.replace("-", "−") : u === "x" ? `${v.toFixed(2)}x` : `${v > 0 ? "+" : v < 0 ? "−" : ""}${Math.abs(v).toFixed(2)}R`);
  const chk = (m, ix = "NIFTY") => (m.checks || {})[ix];
  const losing = (m) => { const c = chk(m); return m.bench && m.bench.unit === "R" && c && c.value < 0; };
  function mark(m) {
    if (m.mark) return { new: tag("Starts at release"), trial: tag("On trial"), watching: tag("Watching only") }[m.mark];
    const c = chk(m);
    if (!c) return tag("No score yet");
    if (c.state === "drifted") return tag("Drifted", "crit");
    if (c.state === "watch") return tag("Weaker than usual", "warn");
    return losing(m) ? tag("Usual range, losing", "warn") : tag("As good as usual", "good");
  }
  function strip(v, mid, line, floor) {
    const a = Math.min(floor, v), b = Math.max(mid, v), sp = b - a || 1, lo = a - sp * 0.14, hi = b + sp * 0.18, x = (t) => ((t - lo) / (hi - lo)) * 100;
    return `<div class="strip"><span class="z" style="left:0;width:${x(floor)}%;background:var(--zone-crit)"></span><span class="z" style="left:${x(floor)}%;width:${x(line) - x(floor)}%;background:var(--zone-warn)"></span><span class="z g" style="left:${x(line)}%;right:0;background:var(--zone-good)"></span><span class="us" style="left:${x(mid)}%"></span><span class="nw" style="left:${x(v)}%"></span></div>`;
  }
  function mrow(m) {
    const c = chk(m), none = { opening: "Learns its usual score from its first live weeks", ranker: "Not saving its picks yet", option_estimator: "Not saving its prices yet" }[m.key];
    return `<button class="mrow" data-model="${m.key}"><span><span class="nm">${m.name}</span><br><span class="q">${m.question}</span></span>
      ${c ? strip(c.value, c.middle, c.line, c.floor) : `<span class="nostrip">${m.says || none}</span>`}
      <span class="rt">${mark(m)}${c ? `<span class="nw">now ${fmt(c.value, m.bench.unit)}, usual ${fmt(c.middle, m.bench.unit)}</span>` : m.where ? "" : ""}</span><span class="chev"></span></button>`;
  }
  function models() {
    const says = [["Options look dearer than the move we expect", "The model sees Nifty moving 1.5% by 29 Dec. Option prices allow for 1.9%.", "Volatility forecast", "market", "Market"],
      ["The market is calm", "Strategies that sell options suit days like this. It has been calm for 6 sessions.", "Market regime", "strategies", "Strategies"],
      ["14 stocks could jump and 9 could drop", "BSE and PERSISTENT are on top of the list.", "Stock forecaster", "breakouts", "Breakouts"]];
    const run = M.filter((m) => m.used), gs = ["Market", "Trades", "Prices"];
    const grp = (g) => { const l = run.filter((m) => m.group === g).sort((a, b) => losing(b) - losing(a)); return `<section class="card" style="gap:4px"><div class="card-head" style="padding-bottom:6px"><div class="h2">${{ Market: "Reading the market", Trades: "Picking trades", Prices: "Pricing options" }[g]}</div>${g === "Trades" ? `<span class="note">Average result of a trade. 1R is what it risks at its stop.</span>` : ""}</div>${l.map(mrow).join("")}</section>`; };
    return `<section class="card flat"><p class="lead">What the models say now</p></section>
      <div class="says">${says.map(([a, b, c, go, t]) => `<div class="say"><p>${a}</p><span class="so">${b}</span><div class="ft"><span>${c}</span><button class="link" data-go="${go}">${t}</button></div></div>`).join("")}</div>
      <div class="note">The gap model is on Today. The fall model speaks only after a fall of 0.5% or more. The rest work inside trades.</div>
      <section class="card flat" style="padding-top:14px"><p class="lead">All models: 12 running, none drifted</p><p class="sub">Checked every Saturday against how each one usually does. These figures are for Nifty.</p></section>
      <div class="legend3"><div>${strip(0.9, 0.7, 0.3, 0.1)}<p><b>Green:</b> as good as usual. The line is its usual score.</p></div><div>${strip(0.2, 0.7, 0.3, 0.1)}<p><b>Yellow:</b> weaker than 19 in 20 past stretches.</p></div><div>${strip(0.02, 0.7, 0.3, 0.1)}<p><b>Red:</b> worse than ever, two weeks running. That is drift.</p></div></div>
      ${gs.map(grp).join("")}
      <section class="card" style="gap:4px"><div class="card-head" style="padding-bottom:6px"><div class="h2">New, waiting for the release</div></div>${window.NEW_MODELS.map(mrow).join("")}</section>
      <section class="card leftout"><div class="h2">Tried and left out <span class="muted">6</span></div>${fold("See why", window.LEFT_OUT.map(([a, b]) => `<div class="ln2"><b>${a}</b><span>${b}</span></div>`).join(""), q.get("left"))}</section>${st.open ? sheet(M.find((m) => m.key === st.open)) : ""}`;
  }
  function pathChart(m) {
    const c = chk(m), P = c.path, W = phone() ? 358 : 560, H = 190, L = 4, R = 74, T = 12, B = 24, u = m.bench.unit;
    const vs = P.map((p) => p[1]).concat([c.floor, c.middle, c.value]), a = Math.min(...vs), b = Math.max(...vs), pad = (b - a) * 0.1, y = (v) => T + ((b + pad - v) / (b - a + 2 * pad)) * (H - T - B), x = (i) => L + (i / (P.length - 1)) * (W - L - R);
    const mon = (d) => new Date(d).toLocaleDateString("en-GB", { month: "short", year: "numeric" });
    const e = P.length - 1, last = P[e][1]; let ly = y(last), uy = y(c.middle); if (Math.abs(ly - uy) < 16) uy = ly < uy ? ly + 16 : ly - 16;
    return `<div class="path"><svg viewBox="0 0 ${W} ${H}" role="img" aria-label="Its score over two years"><rect x="${L}" y="${y(c.line)}" width="${W - L - R}" height="${y(c.floor) - y(c.line)}" fill="var(--zone-warn)"/><rect x="${L}" y="${y(c.floor)}" width="${W - L - R}" height="${H - B - y(c.floor)}" fill="var(--zone-crit)"/>
      <line x1="${L}" x2="${W - R}" y1="${y(c.middle)}" y2="${y(c.middle)}" stroke="var(--text-muted)" stroke-dasharray="4 4"/><path d="${P.map((p, i) => `${i ? "L" : "M"}${x(i).toFixed(1)} ${y(p[1]).toFixed(1)}`).join("")}" fill="none" stroke="var(--series-1)" stroke-width="2" stroke-linejoin="round"/>
      <circle cx="${x(e)}" cy="${y(last)}" r="5" fill="var(--series-1)" stroke="var(--surface-1)" stroke-width="2"/><text x="${W - R + 10}" y="${ly + 4}" class="label-strong" style="font-weight:700">now ${fmt(last, u)}</text><text x="${W - R + 10}" y="${uy + 4}">usual ${fmt(c.middle, u)}</text>
      <text x="${L}" y="${H - 6}">${mon(P[0][0])}</text><text x="${W - R}" y="${H - 6}" text-anchor="end">${mon(P[e][0])}</text></svg></div>`;
  }
  function sheet(m) {
    const c = chk(m), u = m.bench.unit, d = (t) => new Date(t).toLocaleDateString("en-GB", { day: "numeric", month: "short", year: "numeric" });
    const IX = { NIFTY: "Nifty", BANKNIFTY: "Bank Nifty", SENSEX: "Sensex", FINNIFTY: "Fin Nifty", MIDCPNIFTY: "Midcap Select", NIFTYNXT50: "Next 50" };
    const by = Object.entries(m.checks).map(([k, v]) => `<div class="ln2"><span>${IX[k]}</span><b>${v.value == null ? "Too few results" : `now ${fmt(v.value, u)}, usual ${fmt(v.middle, u)}`}</b></div>`).join("");
    const l = m.learned;
    return `<div class="veil"></div><aside class="sheet" role="dialog" aria-label="${m.name}"><button class="x" data-close aria-label="Close">×</button>
      <div><div class="eyebrow">${m.name}</div><p class="lead" style="font-size:22px;margin:4px 44px 0 0">${m.question}</p></div><p class="sub">${m.plain}</p>
      <div class="nums3"><div><span>Now</span><b>${fmt(c.value, u)}</b></div><div><span>Usual, 2015 to 2025</span><b>${fmt(c.middle, u)}</b></div><div><span>Below this is weak</span><b>${fmt(c.line, u)}</b></div></div>
      <div>${mark(m)} <span class="note">${m.bench.label}. ${m.bench.help}</span></div>${pathChart(m)}
      <div><div class="sec-title" style="margin-bottom:8px">Where the desk uses it</div><div class="pills">${m.used_in.map((t) => `<span>${t}</span>`).join("")}</div></div>
      <div>${fold("How it is built", `<p>${m.built}</p>`)}${fold("What it learned from", `<p>${l.rows ? `${n(l.rows)} ${l.word}${l.from ? `, ${d(l.from)} to ${d(l.to)}` : ""}. ` : ""}${l.how || l.none}.</p>`, true)}
      ${fold("Score when it was trained", m.scores.map((s) => `<div class="ln2"><span>${s.label}${s.note ? `<br><small>${s.note}</small>` : ""}</span><b>${s.value.toFixed(s.digits)}${s.unit === "%" ? "%" : ""}</b></div>`).join(""), true)}${fold(`All ${Object.keys(m.checks).length} indices`, by)}${fold("Every weekly check", `<p>The first live check runs on the Saturday after the release. Until then the score is from past data.</p>`)}</div></aside>`;
  }

  const PAGES = { today, breakouts, calls, trades, market, algo, models };
  function draw() {
    const a = area(), left = a === "stocks" ? STOCKS : FNO;
    document.getElementById("root").innerHTML = `<div class="app ${st.menu ? "nav-open" : ""}"><nav class="side-nav" aria-label="Main menu"><div class="nav-brand"><img class="nav-logo" src="../../rust/ui_static/logo.svg" alt="" width="36" height="36"><div><div class="nav-title">Option Desk</div><div class="muted">Paper and live</div></div></div>
      ${sw("wide")}<div class="nav-group only-phone">${a === "stocks" ? "Stocks" : "F&amp;O"}</div>${nav(left)}<div class="nav-group">Both</div>${nav(BOTH)}<div class="nav-group">Account</div>${nav(ACC)}</nav>
      ${st.menu ? `<div class="nav-scrim" data-menu="close"></div>` : ""}
      <div class="viz-root"><header class="top"><button class="menu-btn" data-menu="${st.menu ? "close" : "open"}" aria-label="${st.menu ? "Close menu" : "Open menu"}" aria-expanded="${st.menu}"><svg class="ico" viewBox="0 0 24 24">${st.menu ? '<path d="M6 6l12 12M18 6L6 18"/>' : window.ICONS.more}</svg></button><div class="brand"><div class="h1">${TITLES[st.page] || st.page}</div><div class="muted">Tuesday 22 December</div></div><form class="global-search" onsubmit="return false"><input type="search" placeholder="Search a stock, index or option" aria-label="Search"></form><button class="find" aria-label="Search"><svg class="ico" viewBox="0 0 24 24"><circle cx="11" cy="11" r="6.5"/><path d="M16 16l4.5 4.5"/></svg></button><span class="sample">${st.empty ? "First day" : st.page === "models" ? (phone() ? "Real checks" : "Real checks, sample market") : "Sample data"}</span></header>
      <main>${(PAGES[st.page] || (() => `<div class="empty"><b>Stays as it is today</b><span>This page moves into the new menu unchanged.</span></div>`))()}</main></div>
      <div class="dock">${sw("phone")}</div></div>`;
  }
  document.addEventListener("click", (e) => {
    const b = e.target.closest("[data-menu],[data-go],[data-area],[data-row],[data-model],[data-close],[data-dir],[data-ix],.veil");
    if (!b) return;
    const d = b.dataset;
    if (d.menu) st.menu = d.menu === "open";
    else if (d.area) { st.area = d.area; if (st.menu) { /* the open menu only swaps its first group */ } else if (!BOTH.concat(ACC).some(([k]) => k === st.page)) st.page = d.area === "stocks" ? "breakouts" : "market"; st.open = null; }
    else if (d.go) { st.page = d.go; st.open = null; st.menu = false; if (STOCKS.some(([k]) => k === d.go)) st.area = "stocks"; else if (FNO.some(([k]) => k === d.go)) st.area = "fno"; scrollTo(0, 0); }
    else if (d.row) st.open = st.open === d.row ? null : d.row;
    else if (d.model) { const m = M.find((x) => x.key === d.model); st.open = m && chk(m) ? d.model : null; }
    else if (d.dir) { st.dir = d.dir; st.open = null; }
    else if (d.ix) st.ix = d.ix;
    else st.open = null;
    draw();
  });
  let was = phone();
  addEventListener("resize", () => { if (phone() !== was) { was = phone(); draw(); } });
  draw();
})();
