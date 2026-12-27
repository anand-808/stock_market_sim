//! `optionselling-rs backup WORD`: what the servers' timers, the page's requests and deploy/backup/ call. Always as root.

use std::path::Path;

use crate::job::{Jobs, Turnstile};
use crate::pack::Zip;
use crate::swap::Swap;
use crate::system::Services;
use crate::{key, server2, Config, Res};

const HELP: &str = "optionselling-rs backup nightly | serve | watch | boot   (the timers, the page's requests, the server's start)
                         run                          make a backup now
                         look                         what a backup would hold here and on server 2 (copies nothing)
                         status                       what the page shows
                         check FILE                   read a zip from beginning to end (asks for the recovery key)
                         new-server FILE SERVER [OLD=NEW ...]   put server 1's or 2's half on a new server, with --recordings FOLDER for the old recordings; OLD=NEW changes an address, 1=NEW server 1's own
                         key                          show the recovery key";

pub fn main(argv: &[String], ask_key: &dyn Fn() -> String) {
    if let Err(e) = go(argv, ask_key) {
        eprintln!("backup: {e}");
        std::process::exit(1);
    }
}

fn go(argv: &[String], ask_key: &dyn Fn() -> String) -> Res<()> {
    let word = argv.first().map(String::as_str).unwrap_or("");
    let file = argv.get(1).map(Path::new);
    if word.is_empty() || word == "--help" {
        println!("{HELP}");
        return Ok(());
    }
    if word == "check" {
        // on any computer, with nothing set up
        let k = key::read(&ask_key())?;
        let mut z = Zip::open(file.ok_or("name the zip")?, &k, None)?;
        let tmp = std::env::temp_dir().join(format!("optiondesk-check-{}.db", std::process::id()));
        z.check(&tmp)?;
        let boxes = crate::keepsake::needed(&z.list);
        if !boxes.is_empty() {
            println!("its old recordings are in: {}", boxes.into_iter().collect::<Vec<_>>().join(", "));
        }
        println!("whole: {} files, {} open paper trades, made {}", z.list.files.len(), z.list.open_trades(), crate::ist(z.list.made).format("%Y-%m-%d %H:%M IST"));
        return Ok(());
    }
    let cfg = Config::load()?;
    if server2::WORDS.contains(&word) {
        // a job whose line to server 1 was cut may still be at work
        let _one = Turnstile::wait(&cfg, 300)?.ok_or("server 2 is busy with another backup job")?;
        return server2::answer(&cfg, word, &mut std::io::stdin().lock(), &mut std::io::stdout().lock());
    }
    if word == "boot" {
        let _one = Turnstile::wait(&cfg, 300)?.ok_or("another backup job is running")?;
        return if cfg.server == 2 { server2::boot(&cfg) } else { Jobs::new(&cfg).serve() };
    }
    if word == "new-server" {
        return new_server(&cfg, file.ok_or("name the zip")?, &argv[2..], ask_key);
    }
    if cfg.server != 1 {
        return Err("this runs on server 1".into());
    }
    match word {
        "look" => {
            for l in Jobs::new(&cfg).look()? {
                println!("{l}");
            }
            Ok(())
        }
        "status" => {
            println!("{}", serde_json::to_string_pretty(&crate::status::read(&cfg)).unwrap_or_default());
            Ok(())
        }
        "key" => {
            println!("{}", key::recovery(&cfg)?);
            Ok(())
        }
        "nightly" | "run" | "serve" | "watch" => {
            // a request that comes while a job runs waits for it
            let Some(_one) = Turnstile::wait(&cfg, 3600)? else {
                return Err("another backup job is running".into());
            };
            let mut j = Jobs::new(&cfg);
            match word {
                "nightly" => {
                    j.recover();
                    let r = j.nightly();
                    let s = j.serve();
                    r.and(s)
                }
                "run" => j.backup(),
                "watch" => {
                    j.watch();
                    Ok(())
                }
                _ => j.serve(),
            }
        }
        _ => Err(format!("no such word: {word}\n{HELP}")),
    }
}

/// Puts one half of a zip on a server that has no desk yet. The key is the owner's yes here: there is no seal to compare.
fn new_server(cfg: &Config, zip: &Path, rest: &[String], ask_key: &dyn Fn() -> String) -> Res<()> {
    let after = |f: &str| rest.iter().position(|x| x == f).and_then(|i| rest.get(i + 1)).map(std::path::PathBuf::from);
    let (boxes, without) = (after("--recordings"), rest.iter().any(|x| x == "--without-recordings"));
    let half: u8 = rest.first().and_then(|s| s.parse().ok()).filter(|n| *n == cfg.server).ok_or("say which server this is: 1 or 2, as in its config")?;
    if cfg.root.join(crate::pack::PROGRAM).exists() || cfg.root.join("data").read_dir().is_ok_and(|mut d| d.any(|e| e.is_ok_and(|e| e.file_name() != crate::plan::INBOX))) {
        return Err(format!("{} already holds a desk; on a running desk use Settings, Backups", cfg.root.display()));
    }
    let k = key::read(&ask_key())?;
    let mut z = Zip::open(zip, &k, None)?;
    let mut swaps: Vec<(String, String)> = vec![];
    for (old, new) in rest[1..].iter().filter_map(|s| s.split_once('=')) {
        // 1=ADDRESS: the private address server 1 has now, in place of the one it had
        let old = match old {
            "1" | "2" => z.list.of(old.parse().unwrap_or(0)).map(|a| a.address.clone()).filter(|a| !a.is_empty()).ok_or("the zip doesn't say that server's old address")?,
            o => o.to_string(),
        };
        swaps.push((old, new.to_string()));
    }
    if z.list.kind != "full" {
        return Err("a new server needs the whole zip, not the small one from Telegram".into());
    }
    // old recordings are in zips of their own beside the copy
    if let Some(d) = &boxes {
        for e in std::fs::read_dir(d).map_err(|e| format!("{}: {e}", d.display()))?.flatten() {
            if e.file_name().to_string_lossy().starts_with("OptionDesk-recordings-") {
                z.boxes.push(Zip::open(&e.path(), &k, None)?);
            }
        }
    }
    let lost: std::collections::BTreeSet<String> = crate::keepsake::kept(&z.list, half).filter(|e| !z.boxes.iter().any(|b| b.has(&e.sha256))).filter_map(|e| e.kept.clone()).collect();
    if !lost.is_empty() && !without {
        return Err(format!("old recordings of this copy are in {}; put them into one folder and name it with --recordings FOLDER, or go on with --without-recordings", lost.into_iter().collect::<Vec<_>>().join(", ")));
    }
    println!("reading the whole zip first");
    crate::private_dir(&cfg.work)?;
    z.check(&cfg.work.join("check.db"))?;
    let about = z.list.of(half).cloned().ok_or("the zip has no such server")?;
    let swap = Swap::new(cfg);
    swap.clear_stage()?;
    for e in z.list.files.clone().iter().filter(|e| e.server == half) {
        if e.kept.is_some() && !z.boxes.iter().any(|b| b.has(&e.sha256)) {
            continue;
        }
        z.read(e, |r| {
            // the servers' private addresses stand in units, scripts and the firewall
            if e.item.area == "system" && e.item.link.is_none() && !swaps.is_empty() && !e.item.path.starts_with("/var/lib/caddy/") && !e.item.path.starts_with("/root/.ssh/engines_sync") {
                let mut t = String::new();
                r.read_to_string(&mut t).map_err(|x| format!("{}: {x}", e.item.path))?;
                for (old, new) in &swaps {
                    t = t.replace(old.as_str(), new);
                }
                let mut i = e.item.clone();
                i.size = t.len() as u64;
                return swap.stage(&i, &mut t.as_bytes(), None, true);
            }
            swap.stage(&e.item, r, e.item.link.is_none().then_some(e.sha256.as_str()), true)
        })?;
    }
    swap.swap(&about, vec![], false, crate::now())?;
    if half == 1 {
        // from here on the zips of the old server are this one's own
        crate::write_private(&cfg.secrets.join("recovery.key"), &format!("{k}\n"))?;
    }
    let svc = Services::new(cfg);
    svc.reload()?;
    svc.enable(&about.enabled)?;
    println!("server {half}: {} files are in place, {} open paper trades", z.list.files.iter().filter(|e| e.server == half).count(), about.open.values().sum::<i64>());
    println!("to start: {}", about.running.iter().filter(|u| u.ends_with(".service") || u.ends_with(".timer")).cloned().collect::<Vec<_>>().join(" "));
    Ok(())
}
