// Login page for the desk: posts to /auth/login and shows the lockout countdown.
(() => {
  "use strict";

  const byId = (id) => document.getElementById(id);
  const form = byId("login-form");
  const user = byId("login-user");
  const pass = byId("login-pass");
  const show = byId("login-show");
  const submit = byId("login-submit");
  const msg = byId("login-msg");
  let timer = null;
  let lockedUntil = 0;

  try {
    const theme = localStorage.getItem("desk-theme");
    if (theme === "light" || theme === "dark") document.documentElement.dataset.theme = theme;
  } catch (e) { /* theme is a per-viewer convenience only */ }

  function say(text, kind) {
    msg.textContent = text || "";
    msg.hidden = !text;
    msg.className = "login-msg" + (kind ? " " + kind : "");
  }

  function clock(seconds) {
    const s = Math.max(0, Math.ceil(seconds));
    const m = Math.floor(s / 60);
    return m + ":" + String(s % 60).padStart(2, "0");
  }

  function setBusy(busy) {
    submit.disabled = busy;
    user.disabled = busy;
    pass.disabled = busy;
  }

  function startLockout(seconds) {
    lockedUntil = Date.now() + seconds * 1000;
    setBusy(true);
    submit.textContent = "Locked";
    if (timer) clearInterval(timer);
    const tick = () => {
      const left = (lockedUntil - Date.now()) / 1000;
      if (left <= 0) {
        clearInterval(timer);
        timer = null;
        setBusy(false);
        submit.textContent = "Log in";
        say("You can try again now.", "info");
        pass.value = "";
        pass.focus();
        return;
      }
      say("Too many wrong tries. Locked for " + clock(left) + ".", "bad");
    };
    tick();
    timer = setInterval(tick, 250);
  }

  // A login always opens on Today with Nifty, whatever page, side or index this browser had before. A refresh while
  // logged in does not come through here, so it stays on the page it was on.
  function startOnToday() {
    if (window.DESK) window.DESK.setNext("nifty");
    try {
      localStorage.setItem("desk-page", "today");   // shell.js PAGE_KEY
      localStorage.setItem("desk-area", "fno");     // shell.js AREA_KEY: Nifty is on the F&O side
    } catch (e) { /* private mode: the desk opens on Today by itself */ }
  }

  async function post(url, body) {
    const res = await fetch(url, {
      method: "POST",
      cache: "no-store",
      credentials: "same-origin",
      headers: { "Content-Type": "application/json" },
      body: JSON.stringify(body || {}),
    });
    let data = {};
    try { data = await res.json(); } catch (e) { data = {}; }
    return { status: res.status, data };
  }

  show.addEventListener("click", () => {
    const visible = pass.type === "text";
    pass.type = visible ? "password" : "text";
    show.textContent = visible ? "Show" : "Hide";
    show.setAttribute("aria-pressed", String(!visible));
    pass.focus();
  });

  form.addEventListener("submit", async (ev) => {
    ev.preventDefault();
    if (Date.now() < lockedUntil) return;
    if (!user.value.trim() || !pass.value) {
      say("Enter your username and password.", "bad");
      (user.value.trim() ? pass : user).focus();
      return;
    }
    setBusy(true);
    submit.textContent = "Checking…";
    say("");
    try {
      // The name in the address lets a server with several desks (one per person) pick the right one.
      const name = user.value.trim();
      const { status, data } = await post("/auth/login?user=" + encodeURIComponent(name.toLowerCase()),
                                          { username: name, password: pass.value });
      if (status === 200 && data.ok) {
        submit.textContent = "Opening the desk…";
        startOnToday();
        window.location.replace("/");
        return;
      }
      if (status === 429 || data.locked) {
        startLockout(Number(data.retry_after) || 60);
        return;
      }
      setBusy(false);
      submit.textContent = "Log in";
      pass.value = "";
      pass.focus();
      const left = Number(data.attempts_left);
      say(Number.isFinite(left)
        ? "Wrong username or password. " + left + (left === 1 ? " try" : " tries") + " left before a lockout."
        : (data.error || "Could not log in."), "bad");
    } catch (e) {
      setBusy(false);
      submit.textContent = "Log in";
      say("The desk did not answer. Is it still running?", "bad");
    }
  });

  // A lockout still running (for example after a reload) shows straight away.
  fetch("/auth/status", { cache: "no-store", credentials: "same-origin" })
    .then((r) => r.json())
    .then((s) => {
      if (s.logged_in) window.location.replace("/");
      else if (s.locked && s.retry_after > 0) startLockout(s.retry_after);
    })
    .catch(() => { /* the form still works without it */ });
})();
