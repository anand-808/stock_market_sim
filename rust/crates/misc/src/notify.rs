//! Telegram notifications for the desk and the unattended paper (notify.py).
//!
//! Token and chat come from `~/.config/optionselling/telegram.json` (owner-only; or `OPTIONSELLING_TELEGRAM_FILE`)
//! or the environment pair `OPTIONSELLING_TELEGRAM_TOKEN` / `OPTIONSELLING_TELEGRAM_CHAT_ID`. The token is never
//! logged, shown or included in an error message. Messages go out from a background thread; repeats inside a
//! cooldown are dropped, sending stays under a per-minute cap, and Telegram's "retry after" is honoured.
//! HTTP goes through a [`Transport`] (ureq by default) so tests can use a fake.

use crate::util::{self, Env};
use dcore::tgfmt as tg;
use parking_lot::{Condvar, Mutex};
use serde_json::{json, Map, Value};
use std::collections::{BTreeSet, HashMap, VecDeque};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};

pub const TELEGRAM_BASE: &str = "https://api.telegram.org";
pub const TOKEN_ENV: &str = "OPTIONSELLING_TELEGRAM_TOKEN";
pub const CHAT_ENV: &str = "OPTIONSELLING_TELEGRAM_CHAT_ID";
pub const FILE_ENV: &str = "OPTIONSELLING_TELEGRAM_FILE";
pub const DEFAULT_FILE: &str = "~/.config/optionselling/telegram.json";
/// Telegram allows 4096 characters per message.
pub const MAX_TEXT: usize = 3500;

/// Notification categories and their labels, in the Python order.
pub const CATEGORIES: &[(&str, &str)] = &[
    ("trades", "trades placed and exited"),
    ("alerts", "exit-manager alerts, safe Exit and underlying SL"),
    ("news", "news alerts and the pause they start"),
    ("generator", "trade generator: proposals, shutdown, resume, daily loss limit"),
    ("limits", "orders refused by the hard rules or the risk limits"),
    ("login", "desk login lockouts"),
    ("feed", "broker token expired or the feed failing"),
    ("sl_moves", "every SL, target and booking change (busy)"),
    ("overnight", "overnight plans before the close"),
    ("opening", "opening-price model: the 9:10 prediction and its score after the open"),
    ("algo", "algo paper trader: book entries and exits, the daily report, failures"),
];

pub fn is_category(name: &str) -> bool {
    CATEGORIES.iter().any(|(n, _)| *n == name)
}

/// All categories but the busy ones (`sl_moves`, `overnight`).
pub fn default_on() -> BTreeSet<String> {
    CATEGORIES.iter().map(|(n, _)| n.to_string()).filter(|n| n != "sl_moves" && n != "overnight").collect()
}

/// A Telegram call that failed: HTTP status and Telegram's "retry after" seconds when known.
#[derive(Clone, Debug, PartialEq)]
pub struct TelegramError {
    pub message: String,
    pub status: Option<u16>,
    pub retry_after: Option<f64>,
}

impl std::fmt::Display for TelegramError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.message)
    }
}
impl std::error::Error for TelegramError {}

/// The Telegram settings file or environment is missing a part or holds something unreadable (or a value is
/// wrong; Python raises ValueError, of which this is a subclass).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TelegramConfigError(pub String);

impl std::fmt::Display for TelegramConfigError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}
impl std::error::Error for TelegramConfigError {}

// ---------------------------------------------------------------------------------------------
// Settings, kept outside the project
// ---------------------------------------------------------------------------------------------

/// Bot token (never shown by Debug), chat and the categories switched on.
#[derive(Clone, PartialEq, Eq)]
pub struct TelegramConfig {
    pub token: String,
    pub chat_id: String,
    pub categories: BTreeSet<String>,
    pub source: String,
}

impl std::fmt::Debug for TelegramConfig {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("TelegramConfig")
            .field("chat_id", &self.chat_id)
            .field("categories", &self.categories)
            .field("source", &self.source)
            .finish()
    }
}

impl TelegramConfig {
    pub fn masked_chat(&self) -> String {
        mask_chat(&self.chat_id)
    }
}

fn mask_chat(c: &str) -> String {
    let n = c.chars().count();
    if n <= 4 {
        c.to_string()
    } else {
        format!("…{}", c.chars().skip(n - 4).collect::<String>())
    }
}

pub fn settings_path(path: Option<&Path>, env: Env) -> PathBuf {
    let chosen = match path {
        Some(p) if !p.as_os_str().is_empty() => p.to_path_buf(),
        _ => {
            let e = util::env_get(env, FILE_ENV);
            PathBuf::from(if e.is_empty() { DEFAULT_FILE.to_string() } else { e })
        }
    };
    util::expand_user(&chosen)
}

/// `_categories`: None gives the defaults; unknown names are an error.
pub fn categories_from<S: AsRef<str>>(value: Option<&[S]>) -> Result<BTreeSet<String>, TelegramConfigError> {
    let Some(value) = value else { return Ok(default_on()) };
    let chosen: BTreeSet<String> = value.iter().map(|v| v.as_ref().to_string()).collect();
    let unknown: Vec<&str> = chosen.iter().map(|s| s.as_str()).filter(|s| !is_category(s)).collect();
    if !unknown.is_empty() {
        return Err(TelegramConfigError(format!("unknown notification categories: {}", unknown.join(", "))));
    }
    Ok(chosen)
}

/// `_categories` of a stored JSON value (a list; a string iterates its characters, an object its keys).
fn categories_value(value: Option<&Value>) -> Result<BTreeSet<String>, TelegramConfigError> {
    let items: Vec<String> = match value {
        None | Some(Value::Null) => return Ok(default_on()),
        Some(Value::Array(a)) => a.iter().map(util::py_str).collect(),
        Some(Value::String(s)) => s.chars().map(|c| c.to_string()).collect(),
        Some(Value::Object(m)) => m.keys().cloned().collect(),
        Some(other) => {
            return Err(TelegramConfigError(format!("'{}' object is not iterable", py_type(other))));
        }
    };
    categories_from(Some(&items))
}

fn py_type(v: &Value) -> &'static str {
    match v {
        Value::Bool(_) => "bool",
        Value::Number(n) if n.is_f64() => "float",
        Value::Number(_) => "int",
        _ => "object",
    }
}

/// Token and chat from the environment pair, else from the settings file; None when neither is set.
pub fn load_telegram(path: Option<&Path>, env: Env) -> Result<Option<TelegramConfig>, TelegramConfigError> {
    let token_raw = util::env_get(env, TOKEN_ENV);
    let chat_raw = util::env_get(env, CHAT_ENV);
    let (token, chat) = (util::py_strip(&token_raw), util::py_strip(&chat_raw));
    let file = settings_path(path, env);
    let shown = file.display().to_string();
    let mut stored = Map::new();
    if file.exists() {
        let read = || -> Result<Map<String, Value>, String> {
            let text = std::fs::read_to_string(&file).map_err(|e| e.to_string())?;
            match serde_json::from_str::<Value>(&text).map_err(|e| e.to_string())? {
                Value::Object(m) => Ok(m),
                _ => Err("not a JSON object".into()),
            }
        };
        stored = read().map_err(|err| TelegramConfigError(format!("cannot read the Telegram settings file {shown}: {err}")))?;
    }
    if !token.is_empty() || !chat.is_empty() {
        if token.is_empty() || chat.is_empty() {
            return Err(TelegramConfigError(format!("set both {TOKEN_ENV} and {CHAT_ENV}, or neither")));
        }
        return Ok(Some(TelegramConfig {
            token: token.into(),
            chat_id: chat.into(),
            categories: categories_value(stored.get("categories"))?,
            source: "environment".into(),
        }));
    }
    if stored.is_empty() {
        return Ok(None);
    }
    let field = |k: &str| util::py_strip(&stored.get(k).map(util::py_str).unwrap_or_default()).to_string();
    let (token, chat) = (field("token"), field("chat_id"));
    if token.is_empty() || chat.is_empty() {
        return Err(TelegramConfigError(format!("the Telegram settings file {shown} needs a token and a chat_id")));
    }
    Ok(Some(TelegramConfig { token, chat_id: chat, categories: categories_value(stored.get("categories"))?, source: shown }))
}

fn sorted_list(cats: &BTreeSet<String>) -> Value {
    Value::Array(cats.iter().map(|c| Value::String(c.clone())).collect())
}

/// Write token, chat and categories to the settings file, readable by the owner only.
pub fn save_telegram<S: AsRef<str>>(
    token: &str,
    chat_id: &str,
    path: Option<&Path>,
    env: Env,
    categories: Option<&[S]>,
) -> Result<PathBuf, TelegramConfigError> {
    let (token, chat_id) = (util::py_strip(token), util::py_strip(chat_id));
    if token.is_empty() || chat_id.is_empty() {
        return Err(TelegramConfigError("a token and a chat id are both needed".into()));
    }
    let file = settings_path(path, env);
    if let Some(parent) = file.parent() {
        std::fs::create_dir_all(parent).map_err(|e| TelegramConfigError(e.to_string()))?;
    }
    let cats = categories_from(categories)?;
    let body = json!({"token": token, "chat_id": chat_id, "categories": sorted_list(&cats)});
    write_settings(&file, &body)?;
    Ok(file)
}

fn write_settings(file: &Path, body: &Value) -> Result<(), TelegramConfigError> {
    let text = format!("{}\n", dcore::pyjson::py_dumps(body, Some(2)));
    dcore::private_files::write_private(file, &text).map_err(|e| TelegramConfigError(e.to_string()))?;
    Ok(())
}

/// How paper trades (the algo book and the profiles) go to Telegram: "digest" (one message every half hour from the
/// main desk, the default) or "each" (a message per trade, as before Dec 28 2026). Read from the settings file's
/// "paper" key; anything else, or no file, is the default.
pub const PAPER_MODES: [&str; 2] = ["digest", "each"];

pub fn paper_each_in(path: Option<&Path>, env: Env) -> bool {
    let file = settings_path(path, env);
    let Ok(text) = std::fs::read_to_string(&file) else { return false };
    serde_json::from_str::<Value>(&text).ok().and_then(|v| v.get("paper").and_then(Value::as_str).map(|m| m == "each")).unwrap_or(false)
}

/// Keep how paper trades go out in the settings file; everything else in it stays as it is. None without a file.
pub fn save_paper_mode(mode: &str, path: Option<&Path>, env: Env) -> Result<Option<PathBuf>, TelegramConfigError> {
    if !PAPER_MODES.contains(&mode) {
        return Err(TelegramConfigError(format!("paper must be one of {}", PAPER_MODES.join(", "))));
    }
    let file = settings_path(path, env);
    if !file.exists() {
        return Ok(None);
    }
    let text = std::fs::read_to_string(&file).map_err(|e| TelegramConfigError(e.to_string()))?;
    let mut data: Value = serde_json::from_str(&text).map_err(|e| TelegramConfigError(e.to_string()))?;
    match data.as_object_mut() {
        Some(m) => {
            m.insert("paper".into(), Value::String(mode.into()));
        }
        None => return Err(TelegramConfigError("the Telegram settings file does not hold a JSON object".into())),
    }
    write_settings(&file, &data)?;
    Ok(Some(file))
}

/// Keep the chosen categories in the settings file; the token and chat in it stay as they are.
/// None when there is no settings file (settings from the environment).
pub fn save_categories<S: AsRef<str>>(categories: &[S], path: Option<&Path>, env: Env) -> Result<Option<PathBuf>, TelegramConfigError> {
    let file = settings_path(path, env);
    if !file.exists() {
        return Ok(None);
    }
    let text = std::fs::read_to_string(&file).map_err(|e| TelegramConfigError(e.to_string()))?;
    let mut data: Value = serde_json::from_str(&text).map_err(|e| TelegramConfigError(e.to_string()))?;
    let cats = categories_from(Some(categories))?;
    match data.as_object_mut() {
        Some(m) => {
            m.insert("categories".into(), sorted_list(&cats));
        }
        None => return Err(TelegramConfigError("the Telegram settings file does not hold a JSON object".into())),
    }
    write_settings(&file, &data)?;
    Ok(Some(file))
}

// ---------------------------------------------------------------------------------------------
// HTTP transport
// ---------------------------------------------------------------------------------------------

/// Why an HTTP POST got no answer.
#[derive(Clone, Debug, PartialEq)]
pub enum TransportError {
    /// The host could not be reached (urllib's URLError); the text is the reason.
    Unreachable(String),
    /// Any other I/O failure, e.g. a read timeout (Python's OSError: type name and text).
    Io { kind: String, message: String },
}

/// POSTs a JSON body; answers (HTTP status, body) for any status, error statuses included.
pub trait Transport: Send + Sync {
    fn post_json(&self, url: &str, body: &[u8], timeout: f64) -> Result<(u16, Vec<u8>), TransportError>;
}

/// The real transport: one ureq agent (connection reuse to api.telegram.org).
pub struct UreqTransport {
    agent: ureq::Agent,
}

impl Default for UreqTransport {
    fn default() -> Self {
        UreqTransport { agent: ureq::AgentBuilder::new().build() }
    }
}

fn read_body(res: ureq::Response) -> Result<Vec<u8>, TransportError> {
    use std::io::Read;
    let mut buf = vec![];
    res.into_reader()
        .take(16 * 1024 * 1024)
        .read_to_end(&mut buf)
        .map_err(|e| TransportError::Io { kind: io_kind_name(&e), message: e.to_string() })?;
    Ok(buf)
}

fn io_kind_name(e: &std::io::Error) -> String {
    match e.kind() {
        std::io::ErrorKind::TimedOut | std::io::ErrorKind::WouldBlock => "TimeoutError".into(),
        std::io::ErrorKind::ConnectionReset => "ConnectionResetError".into(),
        _ => "OSError".into(),
    }
}

impl Transport for UreqTransport {
    fn post_json(&self, url: &str, body: &[u8], timeout: f64) -> Result<(u16, Vec<u8>), TransportError> {
        let req = self
            .agent
            .post(url)
            .set("Content-Type", "application/json")
            .timeout(Duration::from_secs_f64(timeout.max(0.001)));
        match req.send_bytes(body) {
            Ok(res) => {
                let status = res.status();
                Ok((status, read_body(res)?))
            }
            Err(ureq::Error::Status(code, res)) => Ok((code, read_body(res).unwrap_or_default())),
            Err(ureq::Error::Transport(t)) => {
                let text = t.to_string();
                match t.kind() {
                    ureq::ErrorKind::Dns | ureq::ErrorKind::ConnectionFailed | ureq::ErrorKind::InvalidUrl
                    | ureq::ErrorKind::UnknownScheme | ureq::ErrorKind::ProxyConnect => {
                        Err(TransportError::Unreachable(text))
                    }
                    _ => {
                        let timed_out = text.contains("timed out") || text.contains("Timeout");
                        Err(TransportError::Io {
                            kind: if timed_out { "TimeoutError".into() } else { "OSError".into() },
                            message: if timed_out { "timed out".into() } else { text },
                        })
                    }
                }
            }
        }
    }
}

// ---------------------------------------------------------------------------------------------
// Telegram bot client
// ---------------------------------------------------------------------------------------------

/// The few Telegram bot methods the desk needs.
#[derive(Clone)]
pub struct TelegramClient {
    token: String,
    pub base_url: String,
    pub timeout: f64,
    transport: Arc<dyn Transport>,
}

impl std::fmt::Debug for TelegramClient {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "TelegramClient(base_url={})", util::py_repr_str(&self.base_url))
    }
}

impl TelegramClient {
    /// Over HTTPS with ureq.
    pub fn new(token: &str, base_url: &str, timeout: f64) -> Result<Self, String> {
        Self::with_transport(token, base_url, timeout, Arc::new(UreqTransport::default()))
    }

    pub fn with_transport(token: &str, base_url: &str, timeout: f64, transport: Arc<dyn Transport>) -> Result<Self, String> {
        if token.is_empty() {
            return Err("empty bot token".into());
        }
        Ok(TelegramClient { token: token.into(), base_url: base_url.trim_end_matches('/').into(), timeout, transport })
    }

    fn clean(&self, text: &str) -> String {
        text.replace(&self.token, "<token>")
    }

    fn err(&self, text: String, status: Option<u16>, retry_after: Option<f64>) -> TelegramError {
        TelegramError { message: self.clean(&text), status, retry_after }
    }

    /// One bot method; returns its `result`.
    pub fn call(&self, method: &str, payload: Option<&Value>, timeout: Option<f64>) -> Result<Value, TelegramError> {
        let url = format!("{}/bot{}/{}", self.base_url, self.token, method);
        let empty = Value::Object(Map::new());
        let data = dcore::pyjson::py_dumps(payload.unwrap_or(&empty), None);
        let timeout = match timeout {
            Some(t) if t != 0.0 => t,
            _ => self.timeout,
        };
        let (status, raw) = match self.transport.post_json(&url, data.as_bytes(), timeout) {
            Ok(x) => x,
            Err(TransportError::Unreachable(reason)) => {
                return Err(self.err(format!("cannot reach Telegram: {reason}"), None, None));
            }
            Err(TransportError::Io { kind, message }) => {
                return Err(self.err(format!("Telegram call {method} failed: {kind}: {message}"), None, None));
            }
        };
        let parse = |raw: &[u8]| -> Result<Value, String> {
            if raw.is_empty() {
                return Ok(Value::Object(Map::new()));
            }
            serde_json::from_slice::<Value>(raw).map_err(|e| e.to_string())
        };
        if !(200..300).contains(&status) {
            let body = parse(&raw).ok().filter(|v| v.is_object()).unwrap_or(Value::Object(Map::new()));
            let params = body.get("parameters").filter(|p| dcore::pyjson::truthy(p)).and_then(Value::as_object);
            let wait = params.and_then(|p| p.get("retry_after")).and_then(util::py_float);
            let text = match body.get("description") {
                Some(d) if dcore::pyjson::truthy(d) => util::py_str(d),
                _ => format!("HTTP {status}"),
            };
            return Err(self.err(format!("Telegram refused {method}: {text}"), Some(status), wait));
        }
        let body = parse(&raw)
            .map_err(|e| self.err(format!("Telegram call {method} failed: JSONDecodeError: {e}"), None, None))?;
        if !body.get("ok").map(dcore::pyjson::truthy).unwrap_or(false) {
            let why = body.get("description").map(util::py_str).unwrap_or_else(|| "no reason given".into());
            return Err(self.err(format!("Telegram refused {method}: {why}"), None, None));
        }
        Ok(body.get("result").cloned().unwrap_or(Value::Null))
    }

    pub fn get_me(&self) -> Result<Value, TelegramError> {
        self.call("getMe", None, None)
    }

    /// One message in Telegram's HTML mode (see `dcore::tgfmt`); cut at [`MAX_TEXT`] characters.
    pub fn send_message(&self, chat_id: &str, text: &str) -> Result<Value, TelegramError> {
        let cut: String = text.chars().take(MAX_TEXT).collect();
        self.call(
            "sendMessage",
            Some(&json!({"chat_id": chat_id, "text": cut, "parse_mode": "HTML", "disable_web_page_preview": true})),
            None,
        )
    }

    /// One message as plain text (no parse mode): the resend of a message Telegram could not parse.
    pub fn send_plain(&self, chat_id: &str, text: &str) -> Result<Value, TelegramError> {
        let cut: String = text.chars().take(MAX_TEXT).collect();
        self.call("sendMessage", Some(&json!({"chat_id": chat_id, "text": cut, "disable_web_page_preview": true})), None)
    }

    pub fn get_updates(&self, offset: Option<i64>, wait_seconds: i64) -> Result<Vec<Value>, TelegramError> {
        let mut payload = json!({"timeout": wait_seconds, "allowed_updates": ["message"]});
        if let Some(o) = offset {
            payload["offset"] = json!(o);
        }
        let res = self.call("getUpdates", Some(&payload), Some(self.timeout + wait_seconds as f64))?;
        Ok(match res {
            Value::Array(a) => a,
            _ => vec![],
        })
    }
}

/// The chat found by [`find_chat`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FoundChat {
    pub id: String,
    pub name: String,
}

impl FoundChat {
    pub fn to_value(&self) -> Value {
        json!({"id": self.id, "name": self.name})
    }
}

/// The chat of the newest message sent to the bot, waiting up to `wait_seconds` for one.
pub fn find_chat(client: &TelegramClient, wait_seconds: f64, clock: &dyn Fn() -> f64) -> Result<Option<FoundChat>, TelegramError> {
    let deadline = clock() + wait_seconds;
    let mut offset: Option<i64> = None;
    let mut found = None;
    loop {
        let left = (deadline - clock()).trunc().max(0.0) as i64;
        let updates = client.get_updates(offset, left.min(25))?;
        for up in &updates {
            offset = Some(up.get("update_id").and_then(Value::as_i64).unwrap_or(0) + 1);
            let chat = up.get("message").filter(|m| dcore::pyjson::truthy(m)).and_then(|m| m.get("chat")).filter(|c| dcore::pyjson::truthy(c));
            if let Some(chat) = chat.and_then(Value::as_object) {
                if let Some(id) = chat.get("id") {
                    let truthy_str = |k: &str| chat.get(k).filter(|v| dcore::pyjson::truthy(v)).map(util::py_str);
                    let name = truthy_str("title").or_else(|| {
                        let joined = ["first_name", "last_name"].iter().filter_map(|k| truthy_str(k)).collect::<Vec<_>>().join(" ");
                        (!joined.is_empty()).then_some(joined)
                    });
                    let name = name.or_else(|| truthy_str("username")).unwrap_or_else(|| util::py_str(id));
                    found = Some(FoundChat { id: util::py_str(id), name });
                }
            }
        }
        if found.is_some() || clock() >= deadline {
            if offset.is_some() {
                client.get_updates(offset, 0)?; // mark them read so they are not seen again
            }
            return Ok(found);
        }
    }
}

// ---------------------------------------------------------------------------------------------
// Notifier
// ---------------------------------------------------------------------------------------------

pub type ClockFn = Arc<dyn Fn() -> f64 + Send + Sync>;
pub type SleepFn = Arc<dyn Fn(f64) + Send + Sync>;

/// The keyword arguments of `Notifier(...)`, with the Python defaults.
#[derive(Clone)]
pub struct NotifierOptions {
    pub prefix: String,
    pub cooldown_seconds: f64,
    pub per_minute: usize,
    pub queue_size: usize,
    pub retries: u32,
    pub sync: bool,
    pub clock: ClockFn,
    pub sleep: SleepFn,
}

impl Default for NotifierOptions {
    fn default() -> Self {
        NotifierOptions {
            prefix: "Option selling desk".into(),
            cooldown_seconds: 60.0,
            per_minute: 20,
            queue_size: 200,
            // a Telegram or network outage of up to about two and a half minutes is ridden out (1, 2, 4, 8, 16,
            // then 30 s between tries); a "retry after" from Telegram is waited out as asked
            retries: 8,
            sync: false,
            clock: Arc::new(dcore::clock::monotonic),
            sleep: Arc::new(|s: f64| std::thread::sleep(Duration::from_secs_f64(s.max(0.0)))),
        }
    }
}

struct Counters {
    categories: BTreeSet<String>,
    sent: u64,
    failed: u64,
    dropped: u64,
    last_error: Option<String>,
    last_sent_at: Option<String>,
    /// key -> (time, insertion order)
    recent: HashMap<String, (f64, u64)>,
    seq: u64,
    delays: VecDeque<Delay>,
}

/// How long one message took from being made to being accepted by Telegram.
#[derive(Clone, Debug)]
pub struct Delay {
    pub key: String,
    /// when it was accepted (epoch seconds)
    pub at: i64,
    pub seconds: f64,
}

/// A message on its way, with its key and when it was made.
struct Item {
    text: String,
    key: String,
    made: Instant,
}

struct Queue {
    items: VecDeque<Item>,
    unfinished: usize,
    stop: bool,
    finished: bool,
}

struct Inner {
    client: TelegramClient,
    chat_id: String,
    opts: NotifierOptions,
    state: Mutex<Counters>,
    times: Mutex<VecDeque<f64>>,
    queue: Mutex<Queue>,
    cond: Condvar,
}

/// Queues messages per category and sends them from a background thread (or at once with `sync`).
pub struct Notifier {
    inner: Arc<Inner>,
    thread: Mutex<Option<std::thread::JoinHandle<()>>>,
}

fn now_iso_seconds() -> String {
    chrono::Local::now().naive_local().format("%Y-%m-%dT%H:%M:%S").to_string()
}

impl Notifier {
    pub fn new<S: AsRef<str>>(client: TelegramClient, chat_id: &str, categories: Option<&[S]>, opts: NotifierOptions) -> Result<Self, TelegramConfigError> {
        let cats = categories_from(categories)?;
        Ok(Self::with_categories(client, chat_id, cats, opts))
    }

    pub fn with_categories(client: TelegramClient, chat_id: &str, categories: BTreeSet<String>, opts: NotifierOptions) -> Self {
        let sync = opts.sync;
        let inner = Arc::new(Inner {
            client,
            chat_id: chat_id.to_string(),
            opts,
            state: Mutex::new(Counters {
                categories,
                sent: 0,
                failed: 0,
                dropped: 0,
                last_error: None,
                last_sent_at: None,
                recent: HashMap::new(),
                seq: 0,
                delays: VecDeque::new(),
            }),
            times: Mutex::new(VecDeque::new()),
            queue: Mutex::new(Queue { items: VecDeque::new(), unfinished: 0, stop: false, finished: sync }),
            cond: Condvar::new(),
        });
        let thread = if sync {
            None
        } else {
            let worker = inner.clone();
            Some(
                std::thread::Builder::new()
                    .name("telegram-notifier".into())
                    .spawn(move || worker.run())
                    .expect("cannot start the telegram notifier thread"),
            )
        };
        Notifier { inner, thread: Mutex::new(thread) }
    }

    /// From the settings (token, chat, categories); `base_url` None is Telegram's.
    pub fn from_config(cfg: &TelegramConfig, base_url: Option<&str>, opts: NotifierOptions) -> Result<Self, String> {
        let client = TelegramClient::new(&cfg.token, base_url.unwrap_or(TELEGRAM_BASE), 10.0)?;
        Ok(Self::with_categories(client, &cfg.chat_id, cfg.categories.clone(), opts))
    }

    pub fn client(&self) -> &TelegramClient {
        &self.inner.client
    }

    pub fn chat_id(&self) -> &str {
        &self.inner.chat_id
    }

    pub fn sent(&self) -> u64 {
        self.inner.state.lock().sent
    }

    pub fn failed(&self) -> u64 {
        self.inner.state.lock().failed
    }

    pub fn dropped(&self) -> u64 {
        self.inner.state.lock().dropped
    }

    pub fn last_error(&self) -> Option<String> {
        self.inner.state.lock().last_error.clone()
    }

    pub fn categories(&self) -> BTreeSet<String> {
        self.inner.state.lock().categories.clone()
    }

    pub fn wants(&self, category: &str) -> bool {
        self.inner.state.lock().categories.contains(category)
    }

    /// `{"trades": true, "sl_moves": false, ...}`; unknown names are an error.
    pub fn set_categories(&self, chosen: &[(String, bool)]) -> Result<(), String> {
        let mut unknown: Vec<&str> = chosen.iter().map(|(n, _)| n.as_str()).filter(|n| !is_category(n)).collect();
        if !unknown.is_empty() {
            unknown.sort();
            unknown.dedup();
            return Err(format!("unknown notification categories: {}", unknown.join(", ")));
        }
        let mut st = self.inner.state.lock();
        for (name, on) in chosen {
            if *on {
                st.categories.insert(name.clone());
            } else {
                st.categories.remove(name);
            }
        }
        Ok(())
    }

    /// Queue a message; Ok(false) when its category is off, it repeats within the cooldown, or the queue is
    /// full. Err for an unknown category.
    pub fn notify(&self, category: &str, text: &str, key: Option<&str>, cooldown: Option<f64>) -> Result<bool, String> {
        if !is_category(category) {
            return Err(format!("unknown notification category {}", util::py_repr_str(category)));
        }
        if !self.wants(category) {
            return Ok(false);
        }
        Ok(self.queue(category, text, key, cooldown))
    }

    /// A message that goes out whatever categories are ticked (the guarded login's alerts).
    pub fn notify_always(&self, text: &str) -> bool {
        self.queue("login", text, None, Some(0.0))
    }

    fn queue(&self, category: &str, text: &str, key: Option<&str>, cooldown: Option<f64>) -> bool {
        let key = match key {
            Some(k) if !k.is_empty() => k,
            _ => text,
        };
        let inner = &self.inner;
        let now = (inner.opts.clock)();
        {
            let mut st = inner.state.lock();
            if let Some(&(last, _)) = st.recent.get(key) {
                if now - last < cooldown.unwrap_or(inner.opts.cooldown_seconds) {
                    return false;
                }
            }
            // a full queue drops this message, so it is not remembered as sent (the next try is not a repeat)
            if !inner.opts.sync && inner.opts.queue_size > 0 && inner.queue.lock().items.len() >= inner.opts.queue_size {
                st.dropped += 1;
                log::warn!("telegram queue full: message dropped ({category})");
                return false;
            }
            st.seq += 1;
            let seq = st.seq;
            match st.recent.get_mut(key) {
                Some(e) => e.0 = now,
                None => {
                    st.recent.insert(key.to_string(), (now, seq));
                }
            }
            if st.recent.len() > 1000 {
                let mut items: Vec<(String, f64, u64)> = st.recent.iter().map(|(k, &(t, s))| (k.clone(), t, s)).collect();
                items.sort_by(|a, b| a.1.total_cmp(&b.1).then(a.2.cmp(&b.2)));
                for (k, _, _) in items.into_iter().take(500) {
                    st.recent.remove(&k);
                }
            }
        }
        let item = Item { text: inner.prefixed(text), key: key.to_string(), made: Instant::now() };
        if inner.opts.sync {
            inner.send(&item);
            return true;
        }
        let mut q = inner.queue.lock();
        if inner.opts.queue_size > 0 && q.items.len() >= inner.opts.queue_size {
            drop(q);
            inner.state.lock().dropped += 1;
            return false;
        }
        q.items.push_back(item);
        q.unfinished += 1;
        inner.cond.notify_all();
        true
    }

    /// How long the messages whose key starts with `prefix` took, each told once.
    pub fn take_delays(&self, prefix: &str) -> Vec<Delay> {
        let mut st = self.inner.state.lock();
        let (taken, kept): (Vec<Delay>, Vec<Delay>) = std::mem::take(&mut st.delays).into_iter().partition(|d| d.key.starts_with(prefix));
        st.delays = kept.into();
        taken
    }

    /// Send at once and fail with the error (the test message).
    pub fn send_now(&self, text: &str) -> Result<(), TelegramError> {
        let inner = &self.inner;
        inner.client.send_message(&inner.chat_id, &inner.prefixed(text))?;
        let mut st = inner.state.lock();
        st.sent += 1;
        st.last_sent_at = Some(now_iso_seconds());
        st.last_error = None;
        Ok(())
    }

    /// The page's view of the notifier (the token is never in it).
    pub fn status(&self) -> Value {
        let waiting = self.inner.queue.lock().items.len();
        let st = self.inner.state.lock();
        let mut cats = Map::new();
        let mut labels = Map::new();
        for (name, label) in CATEGORIES {
            cats.insert(name.to_string(), Value::Bool(st.categories.contains(*name)));
            labels.insert(name.to_string(), Value::String(label.to_string()));
        }
        json!({
            "configured": true,
            "chat": mask_chat(&self.inner.chat_id),
            "categories": cats,
            "labels": labels,
            "sent": st.sent,
            "failed": st.failed,
            "dropped": st.dropped,
            "waiting": waiting,
            "last_error": st.last_error,
            "last_sent_at": st.last_sent_at,
        })
    }

    /// Wait until the queue is empty (or the timeout passes).
    pub fn flush(&self, timeout: f64) -> bool {
        let end = Instant::now() + Duration::from_secs_f64(timeout.max(0.0));
        let mut q = self.inner.queue.lock();
        while q.unfinished > 0 {
            if self.inner.cond.wait_until(&mut q, end).timed_out() {
                return q.unfinished == 0;
            }
        }
        true
    }

    /// Flush, stop the thread and wait for it (up to `timeout` seconds).
    pub fn close(&self, timeout: f64) {
        let Some(handle) = self.thread.lock().take() else { return };
        self.flush(timeout);
        let end = Instant::now() + Duration::from_secs_f64(timeout.max(0.0));
        let mut q = self.inner.queue.lock();
        q.stop = true;
        self.inner.cond.notify_all();
        while !q.finished {
            if self.inner.cond.wait_until(&mut q, end).timed_out() {
                return; // still sending: leave it (a daemon thread in Python)
            }
        }
        drop(q);
        let _ = handle.join();
    }
}

impl Drop for Notifier {
    fn drop(&mut self) {
        let mut q = self.inner.queue.lock();
        q.stop = true;
        self.inner.cond.notify_all();
    }
}

impl Inner {
    /// The sender's name (the desk and its index) in the message's footer.
    fn prefixed(&self, text: &str) -> String {
        dcore::tgfmt::with_sender(text, &self.opts.prefix)
    }

    fn pace(&self) {
        loop {
            let now = (self.opts.clock)();
            let wait = {
                let mut times = self.times.lock();
                while times.front().is_some_and(|&t| now - t >= 60.0) {
                    times.pop_front();
                }
                if times.len() < self.opts.per_minute {
                    times.push_back(now);
                    return;
                }
                dcore::num::py_max(0.05, 60.0 - (now - times[0]))
            };
            (self.opts.sleep)(wait);
        }
    }

    /// Sends a message (in pieces of at most [`MAX_TEXT`] characters, cut at line breaks); true when every piece
    /// went out.
    fn deliver(&self, message: &str) -> bool {
        let mut all = true;
        for piece in dcore::tgfmt::split_lines(message, MAX_TEXT) {
            all &= self.deliver_one(&piece);
        }
        all
    }

    /// Whether Telegram refused the message's HTML (a formatting fault, not a delivery one).
    fn is_parse_error(err: &TelegramError) -> bool {
        err.status == Some(400) && {
            let m = err.message.to_ascii_lowercase();
            m.contains("parse") || m.contains("entit") || m.contains("tag")
        }
    }

    /// [`Inner::deliver`], noting how long it took.
    fn send(&self, item: &Item) {
        if !self.deliver(&item.text) {
            return;
        }
        let mut st = self.state.lock();
        st.delays.push_back(Delay { key: item.key.clone(), at: chrono::Utc::now().timestamp(), seconds: item.made.elapsed().as_secs_f64() });
        if st.delays.len() > 100 {
            st.delays.pop_front();
        }
    }

    fn deliver_one(&self, message: &str) -> bool {
        let retries = self.opts.retries;
        let mut plain = false;
        let mut attempt = 0u32;
        loop {
            self.pace();
            let sent = if plain {
                self.client.send_plain(&self.chat_id, &dcore::tgfmt::to_plain(message))
            } else {
                self.client.send_message(&self.chat_id, message)
            };
            match sent {
                Err(err) => {
                    self.state.lock().last_error = Some(err.message.clone());
                    if !plain && Self::is_parse_error(&err) {
                        // never lose an alert to a formatting fault: send it again as plain text, at once
                        log::warn!("telegram could not read a message's formatting ({}); sending it as plain text", err.message);
                        plain = true;
                        continue;
                    }
                    let retryable = err.retry_after.is_some() || err.status.is_none_or(|s| s >= 500);
                    if attempt >= retries || !retryable {
                        break;
                    }
                    let wait = match err.retry_after {
                        Some(r) => dcore::num::py_min(r + 0.5, 60.0),
                        None => dcore::num::py_min(2.0f64.powi(attempt as i32), 30.0),
                    };
                    attempt += 1;
                    (self.opts.sleep)(wait);
                    continue;
                }
                Ok(_) => {
                    let mut st = self.state.lock();
                    st.sent += 1;
                    st.last_sent_at = Some(now_iso_seconds());
                    st.last_error = None;
                    return true;
                }
            }
        }
        let mut st = self.state.lock();
        st.failed += 1;
        let head: String = dcore::tgfmt::to_plain(message).lines().next().unwrap_or("").chars().take(80).collect();
        log::warn!("telegram message not sent ({head}): {}", st.last_error.as_deref().unwrap_or("None"));
        false
    }

    fn run(&self) {
        loop {
            let message = {
                let mut q = self.queue.lock();
                loop {
                    if let Some(m) = q.items.pop_front() {
                        break Some(m);
                    }
                    if q.stop {
                        break None;
                    }
                    self.cond.wait_for(&mut q, Duration::from_millis(250));
                }
            };
            let Some(message) = message else { break };
            if std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| self.send(&message))).is_err() {
                log::error!("telegram notifier failed");
            }
            let mut q = self.queue.lock();
            q.unfinished -= 1;
            self.cond.notify_all();
        }
        let mut q = self.queue.lock();
        q.finished = true;
        self.cond.notify_all();
    }
}

// ---------------------------------------------------------------------------------------------
// Journal records to messages
// ---------------------------------------------------------------------------------------------

/// `_n`: a number with a format spec; "-" when not a number or NaN, "none" when infinite.
pub fn fmt_n(value: Option<&Value>, spec: &str) -> String {
    let Some(x) = value.and_then(util::py_float) else { return "-".into() };
    if x.is_infinite() {
        return "none".into();
    }
    if x.is_nan() {
        "-".into()
    } else {
        util::format_fixed(x, spec)
    }
}

/// `_hhmm`: "HH:MM" of an ISO time, "?" when it is not one.
pub fn hhmm(iso: Option<&Value>) -> String {
    match iso.and_then(Value::as_str).and_then(util::parse_iso_wall) {
        Some((wall, _)) => wall.format("%H:%M").to_string(),
        None => "?".into(),
    }
}

fn s(d: &Value, k: &str) -> String {
    util::py_str(d.get(k).unwrap_or(&Value::Null))
}

fn len_or_empty(d: &Value, k: &str) -> usize {
    d.get(k).filter(|v| dcore::pyjson::truthy(v)).map(util::py_len).unwrap_or(0)
}

/// A number of a record, None when it is not one (or NaN).
fn num(d: &Value, k: &str) -> Option<f64> {
    d.get(k).and_then(util::py_float).filter(|x| !x.is_nan())
}

fn rs_of(d: &Value, k: &str) -> String {
    match num(d, k) {
        Some(x) if x.is_infinite() => "none".into(),
        Some(x) => tg::rs(x),
        None => "–".into(),
    }
}

/// The record's reasons as a bullet list (HTML).
fn reason_lines(d: &Value) -> Vec<String> {
    let items: Vec<String> = match d.get("reasons").filter(|v| dcore::pyjson::truthy(v)) {
        Some(Value::Array(a)) => a.iter().map(util::py_str).collect(),
        Some(Value::String(t)) => vec![t.clone()],
        Some(Value::Object(m)) => m.keys().cloned().collect(),
        _ => vec![],
    };
    if items.is_empty() {
        return vec!["• no reason given".into()];
    }
    items.iter().take(6).map(|r| format!("• {}", tg::esc(r))).collect()
}

fn trade_name(id: &str) -> String {
    if id.is_empty() || id == "None" {
        "Trade".into()
    } else {
        format!("Trade {id}")
    }
}

/// The index the desk trades (Nifty desks leave it out: the footer names the desk).
fn index_label() -> &'static str {
    dcore::underlyings::active().label
}

/// `GENERATOR_TEXT[payoff](d)` as an HTML card; None for a payoff that is not sent.
pub fn generator_text(payoff: &str, d: &Value) -> Option<String> {
    let exited = len_or_empty(d, "exited");
    Some(match payoff {
        "shutdown" => tg::Card::new("🛑", &tg::b("Kill switch: trading stopped"))
            .text(&format!(
                "{exited} open trade(s) exited · {}",
                d.get("reason").filter(|v| dcore::pyjson::truthy(v)).map(util::py_str).unwrap_or_else(|| "by hand".into())
            ))
            .text("No new trades until you resume.")
            .html(),
        "resume" => tg::Card::new("▶️", &tg::b("Trade generator resumed")).text("New trades are allowed again.").html(),
        "daily_loss_limit" => tg::Card::new("🛑", &tg::b(&format!("Daily loss limit hit: {}", num(d, "day_gd").map(tg::rs_signed).unwrap_or_else(|| "–".into()))))
            .text(&format!("Limit {} · {exited} open trade(s) exited", rs_of(d, "limit")))
            .text("No new trades today.")
            .html(),
        "proposed" => {
            let top = d.get("top").filter(|v| dcore::pyjson::truthy(v)).and_then(|t| t.get(0));
            let mut c = tg::Card::new("💡", &tg::b("New trade proposals ready"));
            if let Some(t) = top {
                c = c.text(&format!("Top pick: {} · score {}", s(t, "label"), fmt_n(t.get("score"), ".2f")));
            }
            c.text("Open the desk to review them.").html()
        }
        _ => return None,
    })
}

/// One message to send: category, text (HTML) and the dedupe key.
pub type Described = (String, String, Option<String>);

/// (category, HTML text, dedupe key) for a simulator journal record, or None when it is not sent.
pub fn describe(record: &Value) -> Option<Described> {
    let action = record.get("action").and_then(Value::as_str).unwrap_or("");
    let trade_id = s(record, "trade_id");
    let empty = Value::Object(Map::new());
    let d = match record.get("detail") {
        Some(v @ Value::Object(m)) if !m.is_empty() => v,
        _ => &empty,
    };
    let at = hhmm(record.get("ts"));
    let at = if at == "?" { String::new() } else { at };
    let tname = trade_name(&trade_id);
    let out = |cat: &str, card: tg::Card, key: Option<String>| Some((cat.to_string(), card.foot(&at).html(), key));
    let move_line = |unit_rs: bool| {
        let f = |k: &str| match num(d, k) {
            Some(x) if unit_rs => tg::rs(x),
            Some(x) => tg::level(x),
            None => "–".into(),
        };
        format!("{} → {}", f("old"), f("new"))
    };
    match action {
        "place" => out(
            "trades",
            tg::Card::new("📥", &format!("{} · {}", tg::b(&format!("{tname} placed")), tg::esc(&s(d, "strategy"))))
                .text(&format!("{} · {} · {}", s(d, "family"), s(d, "holding"), index_label()))
                .text(&format!("Premium {} · SL {} · Target {}", rs_of(d, "net_premium"), rs_of(d, "sl"), rs_of(d, "target"))),
            Some(format!("place-{trade_id}")),
        ),
        "exit" => {
            let gd = num(d, "gd").unwrap_or(f64::NAN);
            out(
                "trades",
                tg::Card::new(tg::dot(gd), &format!("{} · {tname} closed", tg::b(&tg::rs_signed(gd))))
                    .text(&tg::reason_words(&s(d, "reason")))
                    .text(index_label()),
                Some(format!("exit-{trade_id}")),
            )
        }
        // the exit manager can raise the same alert on every check: once a trade and reason (the cooldown is the
        // notifier's, an hour for these)
        "alert" => out(
            "alerts",
            tg::Card::new("⚠️", &tg::b(&format!("{tname} needs a look"))).text(&s(d, "reason")),
            Some(format!("alert-{trade_id}-{}", s(d, "reason"))),
        ),
        "safe_exit_armed" => out(
            "alerts",
            tg::Card::new("🛡️", &format!("{} · {tname}", tg::b("Safe Exit armed")))
                .text(&format!("It exits if the P&L falls back; armed at {}", num(d, "gd").map(tg::rs_signed).unwrap_or_else(|| "–".into()))),
            None,
        ),
        "underlying_sl" => out(
            "alerts",
            tg::Card::new("✏️", &format!("{} · {tname}", tg::b("Underlying SL moved")))
                .text(&format!("{} · {}", move_line(false), s(d, "reason"))),
            None,
        ),
        "sl" | "target" => {
            let name = if action == "sl" { "SL moved" } else { "Target moved" };
            out(
                "sl_moves",
                tg::Card::new("✏️", &format!("{} · {tname}", tg::b(name))).text(&format!("{} · {}", move_line(true), s(d, "reason"))),
                None,
            )
        }
        "book" | "milestone" | "hedge" | "abandon" => {
            let why = ["reason", "milestone"]
                .iter()
                .find_map(|k| d.get(*k).filter(|v| dcore::pyjson::truthy(v)).map(util::py_str))
                .unwrap_or_default();
            let what = match action {
                "book" => "Profit booked",
                "milestone" => "Milestone reached",
                "hedge" => "Hedge added",
                _ => "Trade abandoned",
            };
            out("sl_moves", tg::Card::new("✏️", &format!("{} · {tname}", tg::b(what))).text(&why), None)
        }
        "refused" => {
            let mut c = tg::Card::new("🚫", &format!("{} · {}", tg::b("Order refused"), tg::esc(&s(d, "strategy"))));
            for l in reason_lines(d) {
                c = c.line(l);
            }
            out("limits", c, None)
        }
        "news_alert" => out(
            "news",
            tg::Card::new("📰", &tg::b(&format!("New trades paused until {}", hhmm(d.get("paused_until")))))
                .text(&s(d, "headline"))
                .text(&format!("{} · importance {} · {} trade(s) acted on", s(d, "topic"), s(d, "importance"), len_or_empty(d, "actions"))),
            Some(format!("news-{}", s(d, "headline"))),
        ),
        "overnight_plan" => out(
            "overnight",
            tg::Card::new("🌙", &format!("{} · {tname}", tg::b("Overnight plan"))).text(&format!("{} · {}", s(d, "plan"), s(d, "reason"))),
            None,
        ),
        "generator" => {
            let payoff = d.get("payoff").and_then(Value::as_str).unwrap_or("");
            if payoff == "refused" {
                let mut c = tg::Card::new("🚫", &tg::b("Trade generator blocked by the risk limits"));
                for l in reason_lines(d) {
                    c = c.line(l);
                }
                return out("limits", c, None);
            }
            let text = generator_text(payoff, d)?;
            Some(("generator".to_string(), if at.is_empty() { text } else { tg::with_sender(&text, &at) }, None))
        }
        _ => None,
    }
}

/// A callable for the simulator's listeners that sends each wanted journal record.
pub fn journal_listener(notifier: Arc<Notifier>) -> impl Fn(&Value) + Send + Sync {
    move |record: &Value| {
        if let Some((category, text, key)) = describe(record) {
            let cooldown = key.as_deref().filter(|k| k.starts_with("alert-")).map(|_| 3600.0);
            let _ = notifier.notify(&category, &text, key.as_deref(), cooldown);
        }
    }
}
