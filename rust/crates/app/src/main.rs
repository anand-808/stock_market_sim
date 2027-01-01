//! `optionselling-rs`: the desk server and its companion processes, a drop-in for
//! `python -m optionselling.cli {ui, exit-guard, watchdog, set-login, telegram-setup, telegram-test}`.
//! Other subcommands point to the Python CLI.

use std::collections::HashMap;
use std::io::{BufRead, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;

use app::state::{DeskOptions, DeskState};
use dcore::Settings;
use misc::desk_login::{load_login, login_file_path, save_login, LockoutRules, LoginSL, DEFAULT_ITERATIONS, MIN_PASSWORD_LENGTH};
use misc::login_guard;
use misc::notify::{find_chat, load_telegram, save_telegram, Notifier, NotifierOptions, TelegramClient, TelegramConfig, CATEGORIES, TELEGRAM_BASE};
use server::{serve, ServeOptions, ServerOptions};

const PYTHON_ONLY: [&str; 37] = [
    "demo", "collect", "replay", "gaps", "add-event", "import-bars", "import-chain", "study", "sim-demo", "add-cue",
    "session-gap", "backtest", "volatility", "edge", "move-signals", "carry-test", "regime", "evaluate", "pick",
    "pick-test", "exit-test", "overnight", "overnight-test", "fall-study", "premium-model", "train", "training-data",
    "add-news", "import-news", "news", "news-test", "generate", "buyer-test", "generator-test", "paper", "review-trades",
    "opening",
];

struct Args {
    values: HashMap<String, String>,
    switches: HashMap<String, bool>,
    lists: HashMap<String, Vec<String>>,
}

impl Args {
    fn get(&self, name: &str) -> Option<&str> {
        self.values.get(name).map(String::as_str)
    }
    fn on(&self, name: &str) -> bool {
        self.switches.get(name).copied().unwrap_or(false)
    }
    fn float(&self, name: &str, default: f64) -> f64 {
        match self.get(name) {
            Some(v) => v.trim().parse().unwrap_or_else(|_| usage_error(&format!("argument --{name}: invalid float value: '{v}'"))),
            None => default,
        }
    }
    fn int(&self, name: &str, default: i64) -> i64 {
        match self.get(name) {
            Some(v) => v.trim().parse().unwrap_or_else(|_| usage_error(&format!("argument --{name}: invalid int value: '{v}'"))),
            None => default,
        }
    }
}

fn usage_error(msg: &str) -> ! {
    eprintln!("usage: optionselling-rs [--config CONFIG] [--underlying {{nifty,banknifty}}] [--algo-capital RUPEES] <command> ...");
    eprintln!("optionselling-rs: error: {msg}");
    std::process::exit(2);
}

/// argparse-style `--flag value`, `--flag=value` and switches; `flags` is (name, takes a value).
fn parse(flags: &[(&str, bool)], argv: &[String], multi: &[&str]) -> Args {
    let mut a = Args { values: HashMap::new(), switches: HashMap::new(), lists: HashMap::new() };
    let mut i = 0;
    while i < argv.len() {
        let raw = &argv[i];
        let Some(stripped) = raw.strip_prefix("--") else { usage_error(&format!("unrecognized arguments: {raw}")) };
        let (name, inline) = match stripped.split_once('=') {
            Some((n, v)) => (n.to_string(), Some(v.to_string())),
            None => (stripped.to_string(), None),
        };
        let Some((_, takes)) = flags.iter().find(|(n, _)| *n == name) else { usage_error(&format!("unrecognized arguments: {raw}")) };
        i += 1;
        if !takes {
            a.switches.insert(name, true);
            continue;
        }
        if multi.contains(&name.as_str()) {
            let mut items: Vec<String> = inline.into_iter().collect();
            while i < argv.len() && !argv[i].starts_with("--") {
                items.push(argv[i].clone());
                i += 1;
            }
            if items.is_empty() {
                usage_error(&format!("argument --{name}: expected at least one argument"));
            }
            a.lists.insert(name, items);
            continue;
        }
        let value = match inline {
            Some(v) => v,
            None => {
                let v = argv.get(i).cloned().unwrap_or_else(|| usage_error(&format!("argument --{name}: expected one argument")));
                i += 1;
                v
            }
        };
        a.values.insert(name, value);
    }
    a
}

fn settings(config: Option<&str>) -> Settings {
    match config {
        Some(path) => Settings::from_json(path).unwrap_or_else(|e| {
            eprintln!("{e}");
            std::process::exit(1)
        }),
        None => Settings::default(),
    }
}

/// (Notifier, TelegramConfig) when Telegram is set up and not switched off.
fn load_notifier(args: &Args, label: &str) -> Option<(Arc<Notifier>, TelegramConfig)> {
    if args.on("no-telegram") {
        return None;
    }
    let tg = match load_telegram(args.get("telegram-file").map(Path::new), None) {
        Ok(Some(tg)) => tg,
        Ok(None) => return None,
        Err(err) => {
            println!("Telegram not used: {err}");
            return None;
        }
    };
    let opts = NotifierOptions { prefix: label.into(), ..Default::default() };
    match Notifier::from_config(&tg, Some(args.get("bot-url").unwrap_or(TELEGRAM_BASE)), opts) {
        Ok(n) => {
            let cats: Vec<&str> = tg.categories.iter().map(String::as_str).collect();
            println!("Telegram notifications on (chat {}): {}", tg.masked_chat(), cats.join(", "));
            Some((Arc::new(n), tg))
        }
        Err(err) => {
            println!("Telegram not used: {err}");
            None
        }
    }
}

/// Windows (laptop preview only): no signal wait; Ctrl-C ends the process.
#[cfg(not(unix))]
fn on_stop_signal(_on_signal: impl FnOnce() + Send + 'static) {}

/// Run `on_signal` once on SIGINT or SIGTERM (blocked in every thread; waited for on a thread of its own).
#[cfg(unix)]
fn on_stop_signal(on_signal: impl FnOnce() + Send + 'static) {
    // SAFETY: plain libc signal-mask calls on a zeroed sigset_t.
    let set = unsafe {
        let mut set: libc::sigset_t = std::mem::zeroed();
        libc::sigemptyset(&mut set);
        libc::sigaddset(&mut set, libc::SIGINT);
        libc::sigaddset(&mut set, libc::SIGTERM);
        libc::pthread_sigmask(libc::SIG_BLOCK, &set, std::ptr::null_mut());
        set
    };
    let _ = std::thread::Builder::new().name("signals".into()).spawn(move || {
        let mut sig: libc::c_int = 0;
        // SAFETY: waits on the set blocked above.
        unsafe {
            libc::sigwait(&set, &mut sig);
        }
        on_signal();
    });
}

fn read_line() -> String {
    let mut line = String::new();
    let _ = std::io::stdin().lock().read_line(&mut line);
    line
}

/// Windows (laptop preview only): the line is read as typed.
#[cfg(not(unix))]
fn read_hidden(prompt: &str) -> String {
    print!("{prompt}");
    let _ = std::io::stdout().flush();
    read_line().trim_end_matches(['\r', '\n']).to_string()
}

/// `getpass.getpass(prompt)`: no echo on a terminal.
#[cfg(unix)]
fn read_hidden(prompt: &str) -> String {
    print!("{prompt}");
    let _ = std::io::stdout().flush();
    // SAFETY: termios calls on stdin; the old settings are put back below.
    let old = unsafe {
        let mut t: libc::termios = std::mem::zeroed();
        if libc::tcgetattr(0, &mut t) == 0 {
            let old = t;
            t.c_lflag &= !libc::ECHO;
            libc::tcsetattr(0, libc::TCSANOW, &t);
            Some(old)
        } else {
            None
        }
    };
    let line = read_line();
    if let Some(o) = old {
        // SAFETY: restoring the settings read above.
        unsafe {
            libc::tcsetattr(0, libc::TCSANOW, &o);
        }
        println!();
    }
    line.trim_end_matches(['\r', '\n']).to_string()
}

const LOCAL_HOSTS: [&str; 3] = ["127.0.0.1", "localhost", "::1"];

/// This process takes turns at the broker with the machine's other desks, engines, guards and recorders on one login.
/// It also takes up the market calendar kept in the same folder (`dcore::calendar`).
fn share_requests(db: &str) {
    if db != ":memory:" {
        let shared = misc::day_rules::shared_dir(db);
        feeds::pace::share_in(&shared, DeskState::is_engine());
        dcore::calendar::install(&shared);
    }
}

fn cmd_ui(config: Option<&str>, argv: &[String]) {
    let flags = [
        ("host", true), ("port", true), ("db", true), ("seed", true), ("fill-days", true), ("login-file", true),
        ("no-login", false), ("max-tries", true), ("lockout-seconds", true), ("session-hours", true),
        ("allow-live-orders", false), ("telegram-file", true), ("no-telegram", false), ("bot-url", true), ("footprint-dir", true),
        ("indices", true),
    ];
    let args = parse(&flags, argv, &[]);
    if let Some(list) = args.get("indices") {
        if let Err(e) = dcore::underlyings::set_selector_indices(list) {
            usage_error(&format!("argument --indices: {e}"));
        }
    }
    // an engine of the index selector: answers only the desk in front of it (app::indices)
    let internal_key = std::env::var("OPTIONSELLING_INTERNAL_KEY").ok().filter(|k| !k.trim().is_empty());
    let cfg = settings(config);
    let host = args.get("host").unwrap_or("127.0.0.1").to_string();
    let mut sl = None;
    if args.on("no-login") {
        println!("warning: the desk is open without a login (--no-login)");
    } else {
        let login_file = args.get("login-file").map(Path::new);
        if let Some(p) = login_file {
            // the pages that ask for the password again read the same file
            std::env::set_var(misc::desk_login::LOGIN_FILE_ENV, p);
        }
        let login = match load_login(login_file, None) {
            Ok(l) => l,
            Err(err) => {
                println!("login not usable: {err}");
                return;
            }
        };
        let Some(login) = login else {
            println!(
                "no login is set. Trade:  python -m optionselling.cli set-login --username NAME\n(it is kept in {}, outside the project), or start with --no-login.",
                login_file_path(login_file, None).display()
            );
            return;
        };
        let max_tries = args.int("max-tries", 5);
        let lockout = args.float("lockout-seconds", 60.0);
        let rules = LockoutRules { max_failures: max_tries, lockout_seconds: lockout, session_hours: args.float("session-hours", 12.0), ..Default::default() };
        let rules = match rules.validate() {
            Ok(r) => r,
            Err(e) => {
                eprintln!("{e}");
                std::process::exit(1);
            }
        };
        println!("login on (from {}): {max_tries} wrong tries lock it for {} s, doubling on each repeat", login.source, misc::util::format_g(lockout));
        if !LOCAL_HOSTS.contains(&host.as_str()) {
            println!("note: the desk is plain HTTP; on a shared network put it behind HTTPS");
        }
        let mut made = LoginSL::new(login, rules);
        // Anand's desk alone runs with this: a desk started without it (Bharat's) logs in as before
        if std::env::var(login_guard::GUARD_ENV).is_ok_and(|v| v.trim() == "1") {
            let db = args.get("db").map(str::to_string).unwrap_or_else(|| cfg.sqlite_path.clone());
            made.guard = Some(login_guard::LoginGuard::open(&db));
            println!("guarded login: every login is saved and told on Telegram, and needs the browser's location");
        }
        sl = Some(made);
    }
    let desk_label = match dcore::underlyings::active() {
        u if u.is_nifty() => "Option Desk".to_string(),
        u => format!("Option Desk ({})", u.label),
    };
    let notifier = load_notifier(&args, &desk_label);
    let settings_file = notifier.as_ref().map(|(_, tg)| tg.source.clone()).filter(|s| s != "environment").map(PathBuf::from);
    let port: i64 = match std::env::var("PORT") {
        Ok(p) => p.trim().parse().unwrap_or_else(|_| {
            eprintln!("ValueError: invalid literal for int() with base 10: '{p}'");
            std::process::exit(1)
        }),
        Err(_) => args.int("port", 8765),
    };
    let live_orders = args.on("allow-live-orders");
    if live_orders {
        println!("WARNING: real orders are ON (--allow-live-orders). The desk can place, change and cancel orders on Groww; each one still needs your confirmation on the page.");
    } else {
        println!("real orders are off: nothing is sent to a broker's order endpoints (start with --allow-live-orders to allow them)");
    }
    // an engine on server 2 listens on that server's private address without a login of its own: it answers
    // nothing without the engines' secret (OPTIONSELLING_INTERNAL_KEY), which only the desk in front of it holds
    if sl.is_none() && internal_key.is_some() && !LOCAL_HOSTS.contains(&host.as_str()) {
        println!("index engine on {host}: answers only requests that carry the engines' secret");
    } else if sl.is_none() && !LOCAL_HOSTS.contains(&host.as_str()) {
        eprintln!("Refusing to listen on {host} without a login: this desk can place real broker orders.\nSet one with: python -m optionselling.cli set-login --username NAME, or use --host 127.0.0.1.");
        std::process::exit(1);
    }
    let db = args.get("db").map(str::to_string).unwrap_or_else(|| cfg.sqlite_path.clone());
    share_requests(&db);
    let o = DeskOptions { db_path: Some(db.clone()), seed: Some(args.int("seed", 7)), live_orders, ..Default::default() };
    let desk = DeskState::new(&cfg, o).unwrap_or_else(|e| {
        eprintln!("{e}");
        std::process::exit(1)
    });
    desk.set_notifier(notifier.map(|(n, _)| n), settings_file);
    // Telegram set up later from Settings is saved where telegram-setup would save it.
    desk.set_notify_setup(
        args.get("bot-url").unwrap_or(TELEGRAM_BASE),
        Some(misc::notify::settings_path(args.get("telegram-file").map(Path::new), None)),
        None,
    );
    // Closed one-minute footprint bars go to disk, one file a day next to the database, and today's come back.
    let fp_dir = args
        .get("footprint-dir")
        .map(PathBuf::from)
        .unwrap_or_else(|| {
            // each index's desk keeps its own folder, so two desks side by side never share a day file
            let u = dcore::underlyings::active();
            let name = if u.is_nifty() { "footprint".to_string() } else { format!("footprint_{}", u.key) };
            Path::new(&db).parent().unwrap_or(Path::new(".")).join(name)
        });
    let loaded = desk.footprint.record_to(&fp_dir, desk.now().date_naive());
    println!("footprint bars recorded to {} ({loaded} of today's loaded back)", fp_dir.display());
    let port = u16::try_from(port).unwrap_or_else(|_| {
        eprintln!("OverflowError: port must be 0-65535.");
        std::process::exit(1)
    });
    let mut server_opts = ServerOptions { internal_key: internal_key.clone(), ..ServerOptions::default() };
    // the public status for a phone widget: only when asked for, and never on an index engine
    server_opts.widget_summary = internal_key.is_none() && std::env::var("OPTIONSELLING_WIDGET_SUMMARY").is_ok_and(|v| v.trim() == "1");
    if server_opts.widget_summary {
        println!("{} is open to anyone, without a login", server::widget::PATH);
    }
    // One desk: the Nifty desk serves the selector's other indices behind it (Bank Nifty always, then --indices),
    // each in an engine of its own, and an engine never starts engines.
    let extra = dcore::underlyings::selector_extra();
    let engines = if dcore::underlyings::active().is_nifty() && internal_key.is_none() && !extra.is_empty() {
        // each engine sends its own index's Telegram alerts, from the same bot and settings file as this desk
        let telegram: Vec<String> = if args.on("no-telegram") {
            vec!["--no-telegram".into()]
        } else {
            let mut t = vec![];
            for flag in ["telegram-file", "bot-url"] {
                if let Some(v) = args.get(flag).filter(|v| !v.is_empty()) {
                    t.push(format!("--{flag}"));
                    t.push(v.to_string());
                }
            }
            t
        };
        // engines on server 2 (OPTIONSELLING_ENGINES_HOST): nothing starts here, the desk forwards to them there
        let remote = match app::indices::RemoteEngines::from_env() {
            Ok(r) => r,
            Err(e) => {
                eprintln!("engines on server 2: {e}");
                std::process::exit(1);
            }
        };
        let started = match &remote {
            Some(r) => Ok(app::indices::Engines::remote(extra, r)),
            None => app::indices::Engines::start(extra, &db, config, &telegram),
        };
        match started {
            Ok(e) => {
                server_opts.hosted = Some(e.hosted.clone());
                *desk.hosted.lock() = Some(e.hosted.clone());
                // an engine that stops answering (crash loop, hang, server 2 down) is reported on Telegram
                let d = desk.clone();
                e.watch(move |key, text| d.notify_text("alerts", text, Some(key), None));
                app::stock_book::start_gathering(&desk, e.hosted.clone());
                app::main_algo::start(&desk, e.hosted.clone());
                Some(e)
            }
            Err(e) => {
                eprintln!("index selector: could not start the other indices' desks: {e}");
                None
            }
        }
    } else {
        None
    };
    if internal_key.is_none() {
        app::upkeep::start_rounds(&desk);
    }
    let opts = ServeOptions { host, port, fill_days: args.int("fill-days", 0), login_sl: sl, server: server_opts, handle_signals: true };
    let served = serve(desk, opts);
    if let Some(e) = &engines {
        e.stop();
    }
    if let Err(e) = served {
        eprintln!("{e}");
        std::process::exit(1);
    }
}

fn cmd_exit_guard(argv: &[String]) {
    let args = parse(&[("db", true), ("every", true), ("once", false)], argv, &[]);
    let Some(db) = args.get("db") else { usage_error("the following arguments are required: --db") };
    share_requests(db);
    // Python's exit guard runs on the default settings (`ExitGuard(db_path)`), whatever --config says.
    let cfg = Settings::default();
    let notifier: Option<Box<dyn sim::exit_guard::GuardNotifier>> = match load_telegram(None, None) {
        Ok(Some(tg)) => match Notifier::from_config(&tg, None, NotifierOptions::default()) {
            Ok(n) => Some(Box::new(n)),
            Err(e) => {
                log::info!("exit guard: no Telegram alerts ({e})");
                None
            }
        },
        Ok(None) => None,
        Err(e) => {
            log::info!("exit guard: no Telegram alerts ({e})");
            None
        }
    };
    let stop = Arc::new(AtomicBool::new(false));
    let s2 = stop.clone();
    on_stop_signal(move || s2.store(true, Ordering::SeqCst));
    let o = sim::exit_guard::GuardOptions { notifier, ..Default::default() };
    let every = args.float("every", sim::exit_guard::GUARD_BEAT_SECONDS);
    match sim::exit_guard::run_main(db, &cfg, every, args.on("once"), o, &|| stop.load(Ordering::SeqCst)) {
        Ok(code) => std::process::exit(code),
        Err(e) => {
            eprintln!("{e}");
            std::process::exit(1);
        }
    }
}

/// `record JOB --db DATABASE`: a recorder's job (`crate recorder`), started by a systemd timer (deploy/recorders).
fn cmd_record(config: Option<&str>, argv: &[String]) {
    let Some(job) = argv.first().filter(|j| recorder::jobs::JOBS.contains(&j.as_str())) else {
        usage_error(&format!("record: choose a job from {}", recorder::jobs::JOBS.join(", ")))
    };
    let flags = [("db", true), ("strikes", true), ("every", true), ("backfill", true), ("now", false), ("file", true)];
    let args = parse(&flags, &argv[1..], &[]);
    let Some(db) = args.get("db") else { usage_error("the following arguments are required: --db (the desk's database)") };
    share_requests(db);
    let cfg = settings(config);
    let base = recorder::jobs::Options::default();
    let o = recorder::jobs::Options {
        desk_db: db.to_string(),
        strikes: args.int("strikes", base.strikes as i64).clamp(1, 25) as usize,
        every: args.int("every", base.every).clamp(60, 3600),
        backfill: args.int("backfill", 0).clamp(0, 800) as usize,
        now: args.on("now"),
        file: args.get("file").map(str::to_string),
    };
    std::process::exit(recorder::jobs::main(job, &cfg, o));
}

struct WatchdogNotifier(Arc<Notifier>);

impl store::watchdog::Notifier for WatchdogNotifier {
    fn notify(&mut self, category: &str, text: &str, key: Option<&str>, cooldown: Option<f64>) -> bool {
        self.0.notify(category, text, key, cooldown).unwrap_or(false)
    }
}

fn cmd_watchdog(config: Option<&str>, argv: &[String]) {
    let flags = [
        ("db", true), ("max-silence", true), ("grace", true), ("repeat", true), ("every", true), ("once", false),
        ("telegram-file", true), ("no-telegram", false), ("bot-url", true),
    ];
    let args = parse(&flags, argv, &[]);
    let cfg = settings(config);
    let db = args.get("db").map(str::to_string).unwrap_or_else(|| cfg.sqlite_path.clone());
    let rules = store::watchdog::WatchdogRules {
        max_silence_minutes: args.float("max-silence", 10.0),
        grace_after_open_minutes: args.float("grace", 10.0),
        repeat_minutes: args.float("repeat", 30.0),
    };
    let notifier = load_notifier(&args, "Data logger watchdog").map(|(n, _)| n);
    if notifier.is_none() {
        println!("Telegram is not set up: problems are only printed here");
    }
    dcore::calendar::install(&misc::day_rules::shared_dir(&db));
    let mut dog = store::watchdog::Watchdog::new(PathBuf::from(&db), &cfg, rules, notifier.clone().map(WatchdogNotifier));
    let code = if args.on("once") {
        let health = dog.tick(None);
        println!("{}{}", if health.ok { "OK: " } else { "PROBLEM: " }, health.reason);
        i32::from(!health.ok)
    } else {
        let every = args.float("every", 60.0);
        println!(
            "watching {db}: alert after {} min without a snapshot in market hours (checks every {} s, Ctrl-C to stop)",
            misc::util::format_g(args.float("max-silence", 10.0)),
            misc::util::format_g(every)
        );
        let _ = std::io::stdout().flush();
        let stop = Arc::new(store::util::StopEvent::new());
        let s2 = stop.clone();
        on_stop_signal(move || s2.set());
        dog.run(every, &stop);
        0
    };
    if let Some(n) = notifier {
        n.close(10.0);
    }
    std::process::exit(code);
}

fn cmd_set_login(argv: &[String]) {
    let args = parse(&[("username", true), ("login-file", true), ("password-stdin", false)], argv, &[]);
    let Some(username) = args.get("username") else { usage_error("the following arguments are required: --username") };
    let password = if args.on("password-stdin") {
        read_line().trim_end_matches(['\r', '\n']).to_string()
    } else {
        let p = read_hidden("New desk password: ");
        if read_hidden("Again: ") != p {
            println!("the two passwords differ; nothing saved");
            return;
        }
        p
    };
    if password.chars().count() < MIN_PASSWORD_LENGTH {
        println!("the password needs at least {MIN_PASSWORD_LENGTH} characters; nothing saved");
        return;
    }
    match save_login(username, &password, args.get("login-file").map(Path::new), None, DEFAULT_ITERATIONS) {
        Ok(path) => println!(
            "login saved for {} in {} (password stored as a salted hash only); restart the desk to use it",
            username.trim(),
            path.display()
        ),
        Err(e) => {
            eprintln!("{e}");
            std::process::exit(1);
        }
    }
}

/// The way back in when the location, the phone with the codes or a block stands in the way (misc::login_guard).
fn cmd_login_pass(argv: &[String]) {
    let args = parse(&[("db", true), ("minutes", true), ("codes-off", false)], argv, &[]);
    let Some(db) = args.get("db") else { usage_error("the following arguments are required: --db (the desk's database)") };
    let minutes = args.int("minutes", 15).clamp(1, 120);
    match login_guard::write_pass(db, minutes, args.on("codes-off"), login_guard::wall()) {
        Ok(_) => println!(
            "one login within {minutes} min needs only the password{}. The desk needs no restart.",
            if args.on("codes-off") { ", and switches the authenticator codes off" } else { "" }
        ),
        Err(e) => {
            eprintln!("{e}");
            std::process::exit(1);
        }
    }
}

fn cmd_telegram_setup(argv: &[String]) {
    let flags = [("chat-id", true), ("wait", true), ("categories", true), ("token-stdin", false), ("telegram-file", true), ("bot-url", true)];
    let args = parse(&flags, argv, &["categories"]);
    if let Some(cats) = args.lists.get("categories") {
        for c in cats {
            if !CATEGORIES.iter().any(|(k, _)| k == c) {
                usage_error(&format!("argument --categories: invalid choice: '{c}'"));
            }
        }
    }
    let token = if args.on("token-stdin") { read_line().trim().to_string() } else { read_hidden("Bot token from @BotFather: ").trim().to_string() };
    if token.is_empty() {
        println!("no token given; nothing saved");
        return;
    }
    let client = match TelegramClient::new(&token, args.get("bot-url").unwrap_or(TELEGRAM_BASE), 10.0) {
        Ok(c) => c,
        Err(e) => {
            println!("the token did not work: {e}");
            return;
        }
    };
    let me = match client.get_me() {
        Ok(m) => m,
        Err(err) => {
            println!("the token did not work: {err}");
            return;
        }
    };
    let wait = args.float("wait", 120.0);
    let chat_id = match args.get("chat-id").filter(|c| !c.is_empty()) {
        Some(c) => c.to_string(),
        None => {
            println!(
                "Open Telegram, find @{} and send it any message (waiting up to {} s)...",
                misc::util::py_str(me.get("username").unwrap_or(&serde_json::Value::Null)),
                misc::util::format_g(wait)
            );
            let _ = std::io::stdout().flush();
            match find_chat(&client, wait, &dcore::clock::monotonic) {
                Err(err) => {
                    println!("could not read the bot's messages: {err}");
                    return;
                }
                Ok(None) => {
                    println!("no message reached the bot in time; nothing saved. Trade this again, or give --chat-id.");
                    return;
                }
                Ok(Some(found)) => {
                    println!("found the chat with {}", found.name);
                    found.id
                }
            }
        }
    };
    let cats = args.lists.get("categories").map(Vec::as_slice);
    let path = save_telegram(&token, &chat_id, args.get("telegram-file").map(Path::new), None, cats).unwrap_or_else(|e| {
        eprintln!("{e}");
        std::process::exit(1)
    });
    if let Err(err) = client.send_message(
        &chat_id,
        "Option Desk \u{b7} notifications are on. You will get trades, alerts, news alerts and trade generator events here.",
    ) {
        println!("saved in {}, but the confirmation message failed: {err}", path.display());
        return;
    }
    println!("saved in {} (readable by you only, outside the project); a confirmation message was sent. Restart the desk to use it.", path.display());
}

fn cmd_telegram_test(argv: &[String]) {
    let args = parse(&[("text", true), ("telegram-file", true), ("bot-url", true)], argv, &[]);
    let tg = match load_telegram(args.get("telegram-file").map(Path::new), None) {
        Ok(Some(tg)) => tg,
        Ok(None) => {
            println!("Telegram is not set up; trade: python -m optionselling.cli telegram-setup");
            return;
        }
        Err(err) => {
            println!("Telegram not usable: {err}");
            return;
        }
    };
    let opts = NotifierOptions { sync: true, ..Default::default() };
    let n = match Notifier::from_config(&tg, Some(args.get("bot-url").unwrap_or(TELEGRAM_BASE)), opts) {
        Ok(n) => n,
        Err(e) => {
            println!("not sent: {e}");
            return;
        }
    };
    match n.send_now(args.get("text").filter(|t| !t.is_empty()).unwrap_or("test message from the command line.")) {
        Ok(()) => println!("sent to chat {}", tg.masked_chat()),
        Err(err) => println!("not sent: {err}"),
    }
}

fn main() {
    let argv: Vec<String> = std::env::args().skip(1).collect();
    let mut config = None;
    let mut underlying_flag = false;
    let mut i = 0;
    while i < argv.len() && argv[i].starts_with('-') {
        let a = argv[i].as_str();
        if a == "--config" {
            config = Some(argv.get(i + 1).cloned().unwrap_or_else(|| usage_error("argument --config: expected one argument")));
            i += 2;
        } else if let Some(v) = a.strip_prefix("--config=") {
            config = Some(v.to_string());
            i += 1;
        } else if a == "--underlying" || a.starts_with("--underlying=") {
            let v = match a.strip_prefix("--underlying=") {
                Some(v) => {
                    i += 1;
                    v.to_string()
                }
                None => {
                    let v = argv.get(i + 1).cloned().unwrap_or_else(|| usage_error("argument --underlying: expected one argument"));
                    i += 2;
                    v
                }
            };
            if let Err(e) = dcore::underlyings::set_active(&v) {
                usage_error(&format!("argument --underlying: {e}"));
            }
            underlying_flag = true;
        } else if a == "--algo-capital" || a.starts_with("--algo-capital=") {
            let v = match a.strip_prefix("--algo-capital=") {
                Some(v) => {
                    i += 1;
                    v.to_string()
                }
                None => {
                    let v = argv.get(i + 1).cloned().unwrap_or_else(|| usage_error("argument --algo-capital: expected one argument"));
                    i += 2;
                    v
                }
            };
            let n = v.trim().replace(',', "").parse::<f64>().unwrap_or(f64::NAN);
            if let Err(e) = dcore::underlyings::set_algo_capital(n) {
                usage_error(&format!("argument --algo-capital: {e}"));
            }
        } else if a == "--help" || a == "-h" {
            println!("usage: optionselling-rs [--config CONFIG] [--underlying {{nifty,banknifty,sensex,finnifty,midcpnifty,niftynxt50}}] [--algo-capital RUPEES] {{ui,exit-guard,watchdog,record,set-login,login-pass,telegram-setup,telegram-test}} ...");
            println!("  ui --indices sensex,finnifty,...: the page's index selector lists these too, and the Nifty desk runs");
            println!("     a paper-trading desk for each behind it (default: $OPTIONSELLING_INDICES, else none)");
            println!("     engines on server 2: with $OPTIONSELLING_ENGINES_HOST (that server's private address) and");
            println!("     $OPTIONSELLING_ENGINES_KEY_FILE set, the desk starts none and forwards to them there (fixed ports 8771-8775)");
            println!("  record JOB --db DATABASE: one recorder's job ({})", recorder::jobs::JOBS.join(", "));
            println!("  backup WORD: the daily backup and the import, as root on the servers (optionselling-rs backup --help)");
            println!("  login-pass --db DATABASE [--minutes 15] [--codes-off]: the guarded login's way back in, run on the server: one login with");
            println!("     the password alone (no location, no code, no block); --codes-off also switches the authenticator codes off");
            println!("  --underlying: the index this process trades (default: $OPTIONSELLING_UNDERLYING, else nifty)");
            println!("  --algo-capital: the capital the algo books of this index trade within (default: $OPTIONSELLING_ALGO_CAPITAL, else 250000)");
            return;
        } else {
            usage_error(&format!("unrecognized arguments: {a}"));
        }
    }
    // One process, one index: fixed here, before anything reads a lot, a strike step or a model file.
    let und = match underlying_flag {
        true => dcore::underlyings::active(),
        false => match dcore::underlyings::from_env() {
            Ok(_) => dcore::underlyings::active(),
            Err(e) => usage_error(&format!("OPTIONSELLING_UNDERLYING: {e}")),
        },
    };
    let Some(cmd) = argv.get(i) else { usage_error("the following arguments are required: command") };
    let rest = &argv[i + 1..];
    let config = config.as_deref();
    match cmd.as_str() {
        "ui" => {
            if !und.is_nifty() {
                println!(
                    "underlying: {} (lot {}, strike step {}, models from trained/{}/)",
                    und.label,
                    und.lot,
                    misc::util::format_g(und.strike_step),
                    und.trained_subdir.unwrap_or("")
                );
            }
            cmd_ui(config, rest)
        }
        "exit-guard" => cmd_exit_guard(rest),
        "watchdog" => cmd_watchdog(config, rest),
        "record" => cmd_record(config, rest),
        "set-login" => cmd_set_login(rest),
        "login-pass" => cmd_login_pass(rest),
        // the servers' daily backup and the import (root's own jobs, deploy/backup/)
        #[cfg(unix)]
        "backup" => {
            struct Stderr;
            impl log::Log for Stderr {
                fn enabled(&self, m: &log::Metadata) -> bool {
                    m.level() <= log::Level::Warn
                }
                fn log(&self, r: &log::Record) {
                    if self.enabled(r.metadata()) {
                        eprintln!("backup: {}", r.args());
                    }
                }
                fn flush(&self) {}
            }
            static LOG: Stderr = Stderr;
            let _ = log::set_logger(&LOG).map(|()| log::set_max_level(log::LevelFilter::Warn));
            backup::cli::main(rest, &|| read_hidden("Recovery key: "))
        }
        "telegram-setup" => cmd_telegram_setup(rest),
        "telegram-test" => cmd_telegram_test(rest),
        other if PYTHON_ONLY.contains(&other) => {
            println!("optionselling-rs does not run `{other}`; use: python -m optionselling.cli {other} ...");
            std::process::exit(2);
        }
        other => usage_error(&format!("argument command: invalid choice: '{other}'")),
    }
}
