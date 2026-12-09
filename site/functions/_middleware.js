// Login in front of the phone app (Cloudflare Pages Function: runs before every file is served).
//
// Without a valid session nothing of the site is sent, not even the app's code: a stranger with
// the link only ever sees the login page. Set up by ./deploy_phone.sh:
//   DESK_LOGIN      secret: {"user": "...", "hash": "pbkdf2_sha256$<iterations>$<salt b64>$<hash b64>"}
//                   (a salted hash: the password itself is never stored)
//   SESSION_SECRET  secret: signs the session cookie; changing it logs every device out
//   LOGIN_KV        KV namespace: the lockout counter (5 wrong tries lock it, doubling each time)
// Without DESK_LOGIN or SESSION_SECRET the site refuses everything (it never falls back to open).

const COOKIE = "desk_session";
const SESSION_DAYS = 30;
const MAX_TRIES = 5;
const LOCK_FIRST_S = 60;
const LOCK_MAX_S = 3600;
// Served without a login. The icons reveal nothing. sw.js (the offline helper: a list of file
// names and a version, no data) must be reachable so phones that saved an older copy of the app
// get the new helper, which drops that copy and asks for the login.
const OPEN = new Set(["/favicon.ico", "/icon-180.png", "/icon-192.png", "/icon-512.png", "/sw.js"]);

const enc = new TextEncoder();
const b64 = (buf) => btoa(String.fromCharCode(...new Uint8Array(buf)));
const b64url = (buf) => b64(buf).replace(/\+/g, "-").replace(/\//g, "_").replace(/=+$/, "");
const unb64 = (s) => Uint8Array.from(atob(s), (c) => c.charCodeAt(0));

function sameBytes(a, b) {  // constant time for equal lengths
  if (a.length !== b.length) return false;
  let diff = 0;
  for (let i = 0; i < a.length; i++) diff |= a[i] ^ b[i];
  return diff === 0;
}

async function hmac(secret, text) {
  const key = await crypto.subtle.importKey("raw", enc.encode(secret), { name: "HMAC", hash: "SHA-256" }, false, ["sign"]);
  return new Uint8Array(await crypto.subtle.sign("HMAC", key, enc.encode(text)));
}

function loginConfig(env) {
  try {
    const cfg = JSON.parse(env.DESK_LOGIN || "");
    const [scheme, iterations, salt, hash] = String(cfg.hash || "").split("$");
    if (scheme !== "pbkdf2_sha256" || !cfg.user || !(Number(iterations) > 0)) return null;
    return { user: String(cfg.user), iterations: Number(iterations), salt: unb64(salt), hash: unb64(hash) };
  } catch (e) {
    return null;
  }
}

async function passwordMatches(cfg, user, password) {
  const key = await crypto.subtle.importKey("raw", enc.encode(password), "PBKDF2", false, ["deriveBits"]);
  const bits = new Uint8Array(await crypto.subtle.deriveBits(
    { name: "PBKDF2", hash: "SHA-256", salt: cfg.salt, iterations: cfg.iterations }, key, cfg.hash.length * 8));
  const okPass = sameBytes(bits, cfg.hash);
  const okUser = sameBytes(await hmac("u", user), await hmac("u", cfg.user));
  return okPass && okUser;  // both always checked: a wrong username looks like a wrong password
}

// ---- session cookie: "<expiry>.<signature>", signed with SESSION_SECRET ----------------------

async function newSession(env) {
  const exp = Math.floor(Date.now() / 1000) + SESSION_DAYS * 86400;
  return `${exp}.${b64url(await hmac(env.SESSION_SECRET, `session:${exp}`))}`;
}

async function validSession(request, env) {
  const raw = (request.headers.get("Cookie") || "").split(/;\s*/).find((c) => c.startsWith(COOKIE + "="));
  if (!raw) return false;
  const [exp, sig] = raw.slice(COOKIE.length + 1).split(".");
  if (!exp || !sig || !(Number(exp) > Date.now() / 1000)) return false;
  const want = b64url(await hmac(env.SESSION_SECRET, `session:${exp}`));
  return sameBytes(enc.encode(sig), enc.encode(want));
}

const cookie = (value, maxAge) =>
  `${COOKIE}=${value}; Path=/; Max-Age=${maxAge}; HttpOnly; Secure; SameSite=Lax`;

// ---- lockout (in KV; without the binding there is no lockout, but the login still holds) ------

async function lockState(env) {
  if (!env.LOGIN_KV) return { fails: 0, lockouts: 0, until: 0 };
  try {
    return Object.assign({ fails: 0, lockouts: 0, until: 0 }, JSON.parse((await env.LOGIN_KV.get("lock")) || "{}"));
  } catch (e) {
    return { fails: 0, lockouts: 0, until: 0 };
  }
}

async function saveLock(env, state) {
  if (env.LOGIN_KV) await env.LOGIN_KV.put("lock", JSON.stringify(state));
}

function lockSeconds(env) {  // tests shorten the first lockout with LOGIN_LOCK_SECONDS
  const v = Number(env.LOGIN_LOCK_SECONDS);
  return v > 0 ? v : LOCK_FIRST_S;
}

const json = (body, status = 200, headers = {}) =>
  new Response(JSON.stringify(body), { status, headers: { "Content-Type": "application/json", "Cache-Control": "no-store", ...headers } });

async function login(request, env, cfg) {
  let body = {};
  try { body = await request.json(); } catch (e) { /* empty form */ }
  const now = Date.now() / 1000;
  const state = await lockState(env);
  if (state.until > now) {
    const wait = Math.ceil(state.until - now);
    return json({ error: `Too many wrong tries. Try again in ${wait} s.`, locked: true, retry_after: wait }, 429,
      { "Retry-After": String(wait) });
  }
  if (await passwordMatches(cfg, String(body.username || ""), String(body.password || ""))) {
    if (state.fails || state.lockouts) await saveLock(env, { fails: 0, lockouts: 0, until: 0 });
    return json({ ok: true }, 200, { "Set-Cookie": cookie(await newSession(env), SESSION_DAYS * 86400) });
  }
  state.fails += 1;
  if (state.fails >= MAX_TRIES) {
    const wait = Math.min(lockSeconds(env) * 2 ** state.lockouts, LOCK_MAX_S);
    await saveLock(env, { fails: 0, lockouts: state.lockouts + 1, until: now + wait });
    return json({ error: `Too many wrong tries. Locked for ${wait} s.`, locked: true, retry_after: wait }, 429,
      { "Retry-After": String(wait) });
  }
  await saveLock(env, state);
  return json({ error: "Wrong username or password.", locked: false, attempts_left: MAX_TRIES - state.fails }, 401);
}

export async function onRequest(context) {
  const { request, env, next } = context;
  const url = new URL(request.url);
  const path = url.pathname;
  const cfg = loginConfig(env);
  if (!cfg || !env.SESSION_SECRET) {
    return new Response("This site's login is not set up yet. Run ./deploy_phone.sh on the laptop.", {
      status: 503, headers: { "Content-Type": "text/plain; charset=utf-8", "Cache-Control": "no-store" } });
  }
  if (path === "/auth/login" && request.method === "POST") return login(request, env, cfg);
  if (path === "/auth/logout") return json({ ok: true }, 200, { "Set-Cookie": cookie("", 0) });
  const loggedIn = await validSession(request, env);
  if (path === "/auth/status") {
    const state = await lockState(env);
    const wait = Math.max(0, Math.ceil(state.until - Date.now() / 1000));
    return json({ login_required: true, logged_in: loggedIn, locked: wait > 0, retry_after: wait,
      attempts_left: MAX_TRIES - state.fails });
  }
  if (path === "/login" || path === "/login.html") {
    return loggedIn ? Response.redirect(new URL("/", url), 303) : loginPage(200);
  }
  if (loggedIn || OPEN.has(path)) {
    const res = await next();
    return res;
  }
  const page = request.method === "GET" && (path === "/" || path.endsWith(".html") ||
    (request.headers.get("Accept") || "").includes("text/html"));
  return page ? loginPage(401) : json({ error: "login needed", login: true }, 401);
}

function loginPage(status) {
  return new Response(LOGIN_HTML, { status, headers: {
    "Content-Type": "text/html; charset=utf-8", "Cache-Control": "no-store",
    "Content-Security-Policy": "default-src 'none'; style-src 'unsafe-inline'; script-src 'unsafe-inline'; connect-src 'self'; img-src 'self'",
    "X-Frame-Options": "DENY", "Referrer-Policy": "no-referrer" } });
}

const LOGIN_HTML = `<!DOCTYPE html>
<html lang="en">
<head>
<meta charset="utf-8">
<meta name="viewport" content="width=device-width, initial-scale=1, viewport-fit=cover">
<meta name="robots" content="noindex">
<meta name="apple-mobile-web-app-capable" content="yes">
<link rel="apple-touch-icon" href="/icon-180.png">
<title>Option selling desk · log in</title>
<style>
  :root { color-scheme: light dark; --bg: #f7f7f5; --card: #fff; --text: #1a1a1a; --muted: #666; --border: #ddd; --accent: #2a6fdb; --bad: #c0392b; }
  @media (prefers-color-scheme: dark) { :root { --bg: #121212; --card: #1c1c1c; --text: #eee; --muted: #aaa; --border: #333; --accent: #6ea0ff; --bad: #ff7b6b; } }
  * { box-sizing: border-box; }
  body { margin: 0; min-height: 100vh; display: grid; place-items: center; background: var(--bg); color: var(--text);
         font: 15px/1.4 -apple-system, BlinkMacSystemFont, "Segoe UI", sans-serif; padding: 16px; }
  form { width: 100%; max-width: 340px; background: var(--card); border: 1px solid var(--border); border-radius: 14px;
         padding: 22px; display: flex; flex-direction: column; gap: 12px; }
  h1 { font-size: 19px; margin: 0 0 4px; }
  label { display: flex; flex-direction: column; gap: 4px; font-size: 13px; color: var(--muted); }
  input { font: inherit; font-size: 16px; color: var(--text); background: var(--bg); border: 1px solid var(--border);
          border-radius: 8px; padding: 10px; }
  .row { display: flex; gap: 8px; }
  .row input { flex: 1; min-width: 0; }
  button { font: inherit; border-radius: 8px; padding: 10px 12px; border: 1px solid var(--border); background: var(--bg); color: var(--text); }
  button[type=submit] { background: var(--accent); border-color: var(--accent); color: #fff; font-weight: 600; }
  button:disabled { opacity: 0.55; }
  #msg { min-height: 1.4em; font-size: 13px; color: var(--bad); margin: 0; }
</style>
</head>
<body>
<form id="f" autocomplete="on">
  <h1>Option selling desk</h1>
  <label>Username <input id="u" name="username" autocomplete="username" autocapitalize="none" spellcheck="false" required></label>
  <label>Password
    <span class="row"><input id="p" name="password" type="password" autocomplete="current-password" required>
    <button id="show" type="button" aria-label="Show password">Show</button></span>
  </label>
  <button id="go" type="submit">Log in</button>
  <p id="msg" role="status"></p>
</form>
<script>
  const $ = (id) => document.getElementById(id);
  let timer = null;
  function locked(seconds) {
    clearInterval(timer);
    let left = Math.ceil(seconds);
    const tick = () => {
      if (left <= 0) { clearInterval(timer); $("go").disabled = false; $("msg").textContent = ""; return; }
      $("go").disabled = true;
      $("msg").textContent = "Too many wrong tries. Try again in " + left + " s.";
      left -= 1;
    };
    tick();
    timer = setInterval(tick, 1000);
  }
  $("show").addEventListener("click", () => {
    const hidden = $("p").type === "password";
    $("p").type = hidden ? "text" : "password";
    $("show").textContent = hidden ? "Hide" : "Show";
  });
  $("f").addEventListener("submit", async (e) => {
    e.preventDefault();
    $("go").disabled = true;
    $("msg").textContent = "";
    try {
      const res = await fetch("/auth/login", { method: "POST", headers: { "Content-Type": "application/json" },
        body: JSON.stringify({ username: $("u").value.trim(), password: $("p").value }) });
      const body = await res.json().catch(() => ({}));
      if (res.ok) {
        // Open the app, keeping the address's #key=... (the relay setup link). Same address: reload,
        // since going to it again would only move within this page.
        if (location.pathname.startsWith("/login")) location.replace("/" + location.hash);
        else location.reload();
        return;
      }
      $("p").value = "";
      if (body.locked) return locked(body.retry_after || 60);
      $("msg").textContent = (body.error || "Could not log in.") +
        (body.attempts_left ? " " + body.attempts_left + (body.attempts_left === 1 ? " try" : " tries") + " left before a lockout." : "");
    } catch (err) {
      $("msg").textContent = "No connection. Try again.";
    }
    $("go").disabled = false;
  });
  fetch("/auth/status", { cache: "no-store" }).then((r) => r.json()).then((s) => { if (s.locked) locked(s.retry_after); }).catch(() => {});
</script>
</body>
</html>`;
