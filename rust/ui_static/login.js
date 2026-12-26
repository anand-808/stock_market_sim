// Login page for the desk: posts to /auth/login and shows the lockout countdown.
// One page serves every desk on the server. Only a desk with the guarded login answers "need_location" or "need_code",
// so only its logins ask the browser for the location or show the code box.
(() => {
  "use strict";

  const byId = (id) => document.getElementById(id);
  const form = byId("login-form");
  const user = byId("login-user");
  const pass = byId("login-pass");
  const show = byId("login-show");
  const submit = byId("login-submit");
  const msg = byId("login-msg");
  const codeStep = byId("login-code-step");
  const code = byId("login-code");
  const fields = [user, pass].map((el) => el.closest(".login-field"));
  let timer = null;
  let lockedUntil = 0;
  let wantsPlace = "";      // the username whose desk asked for the location
  let place = null;         // the last location found here, and when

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
    code.disabled = busy;
  }

  // ---- the location, for a desk that opens only with one

  const WHY = { 1: "not allowed", 2: "not found", 3: "took too long" };
  function ask(options) {
    return new Promise((done) => navigator.geolocation.getCurrentPosition(
      (p) => done({ lat: p.coords.latitude, lon: p.coords.longitude, accuracy: p.coords.accuracy }),
      (e) => done({ error: WHY[e.code] || "not found" }), options));
  }
  async function locate() {
    if (place && Date.now() - place.at < 300000) return place.fix;
    if (!window.isSecureContext) return { error: "the address is not https" };
    if (!navigator.geolocation) return { error: "not supported" };
    let fix = await ask({ enableHighAccuracy: true, timeout: 15000, maximumAge: 60000 });
    // no exact fix indoors: a rough one, from the Wi-Fi or the network, will do
    if (fix.error && fix.error !== WHY[1]) fix = await ask({ enableHighAccuracy: false, timeout: 15000, maximumAge: 300000 });
    if (!fix.error) place = { fix, at: Date.now() };
    return fix;
  }

  // What to change when there is no location. The browser asks once; after a no it has to be allowed by hand.
  function placeHelp(why) {
    if (why === "the address is not https") return "This desk opens only with your location, and browsers give it only to an https address. Open the desk's https address.";
    const ua = navigator.userAgent, apple = /iPhone|iPad/.test(ua) || (/Macintosh/.test(ua) && navigator.maxTouchPoints > 1);
    const no = why === "not allowed" ? "This desk opens only with your location, and it isn't allowed here." : "This desk opens only with your location, and this device could not find it.";
    if (apple) {
      const app = /CriOS/.test(ua) ? "Chrome" : /FxiOS/.test(ua) ? "Firefox" : "Safari Websites";
      return no + "\n1. Open Settings > Privacy & Security > Location Services, and turn it on.\n2. Tap " + app + " there and choose While Using the App.\n3. Reload this page, log in, and tap Allow.";
    }
    if (/Android/.test(ua)) return no + "\n1. Turn on Location in the phone's quick settings.\n2. Tap the icon left of the address, then Permissions, and allow Location.\n3. Reload this page and log in.";
    return no + "\n1. Click the icon left of the address and allow Location.\n2. Check that location is on in the computer's privacy settings.\n3. Reload this page and log in.";
  }

  // ---- the code, when the desk asks for one

  function showCode(on) {
    codeStep.hidden = !on;
    fields.forEach((f) => { f.hidden = on; });
    byId("login-sub").textContent = on ? "One more step" : "Log in to continue";
    code.value = "";
    if (on) code.focus();
  }
  byId("login-backup").addEventListener("click", (ev) => {
    const backup = code.inputMode === "numeric";
    code.inputMode = backup ? "text" : "numeric";
    byId("login-code-label").textContent = backup ? "One of your backup codes" : "Code from your authenticator app";
    ev.target.textContent = backup ? "Use the app's code" : "Use a backup code";
    code.value = "";
    code.focus();
  });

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
        showCode(false);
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
    if (!codeStep.hidden && !code.value.trim()) {
      say("Enter the code.", "bad");
      code.focus();
      return;
    }
    setBusy(true);
    submit.textContent = "Checking…";
    say("");
    try {
      // The name in the address lets a server with several desks (one per person) pick the right one.
      const name = user.value.trim();
      const send = (extra) => post("/auth/login?user=" + encodeURIComponent(name.toLowerCase()),
        Object.assign({ username: name, password: pass.value }, codeStep.hidden ? {} : { code: code.value, remember: byId("login-remember").checked }, extra));
      const placed = async () => {
        submit.textContent = "Getting your location…";
        if (!place) say("Allow your location when the browser asks. This desk opens only with it.", "info");
        const location = await locate();
        say("");
        submit.textContent = "Checking…";
        const s = window.screen || {};
        return Object.assign({ location }, await send({ location, screen: `${s.width}x${s.height}`, touch: navigator.maxTouchPoints > 1,
          time_zone: Intl.DateTimeFormat().resolvedOptions().timeZone || "" }));
      };
      let answer = wantsPlace === name ? await placed() : await send();
      if (answer.data.need_location) {
        wantsPlace = name;
        answer = await placed();
      }
      const { status, data, location } = answer;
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
      if (data.no_location) {
        say(placeHelp(location && location.error), "bad");
        return;
      }
      const left = Number(data.attempts_left);
      if (data.need_code) {
        const again = !codeStep.hidden;
        showCode(true);
        if (again) say("That code is wrong or was used already. " + left + (left === 1 ? " try" : " tries") + " left before a lockout.", "bad");
        return;
      }
      showCode(false);
      pass.value = "";
      pass.focus();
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
