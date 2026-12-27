//! The message about each backup, and the small locked zip that goes with it.

use std::io::Read;
use std::path::Path;
use std::time::Duration;

use misc::notify::load_telegram;

use crate::{Config, Res};

/// A bot may send 50 MB; this leaves room for the form around the file.
pub const MOST: u64 = 48_000_000;

fn call(cfg: &Config, method: &str, body: Vec<u8>, file: Option<(&Path, &str)>, kind: &str) -> Res<()> {
    let tg = load_telegram(cfg.telegram.as_deref(), None).map_err(|_| "Telegram's settings can't be read.".to_string())?.ok_or("Telegram is not set up.")?;
    let mut parts: Vec<u8> = vec![];
    let line = "----optiondesk7f3a91c2";
    let r = ureq::AgentBuilder::new().timeout(Duration::from_secs(600)).build().post(&format!("{}/bot{}/{method}", cfg.urls.telegram, tg.token));
    let sent = match file {
        None => r.set("Content-Type", kind).send_bytes(&body),
        Some((p, name)) => {
            let caption = String::from_utf8_lossy(&body).to_string();
            for (k, v) in [("chat_id", tg.chat_id.as_str()), ("caption", &caption), ("parse_mode", "HTML")] {
                parts.extend(format!("--{line}\r\nContent-Disposition: form-data; name=\"{k}\"\r\n\r\n{v}\r\n").bytes());
            }
            parts.extend(format!("--{line}\r\nContent-Disposition: form-data; name=\"document\"; filename=\"{name}\"\r\nContent-Type: application/zip\r\n\r\n").bytes());
            let end = format!("\r\n--{line}--\r\n");
            let f = std::fs::File::open(p).map_err(|e| e.to_string())?;
            let size = f.metadata().map_err(|e| e.to_string())?.len();
            let all = parts.len() as u64 + size + end.len() as u64;
            r.set("Content-Type", &format!("multipart/form-data; boundary={line}")).set("Content-Length", &all.to_string()).send(std::io::Cursor::new(parts).chain(f).chain(std::io::Cursor::new(end.into_bytes())))
        }
    };
    match sent {
        Ok(_) => Ok(()),
        // the address holds the bot's token, so the error itself is never passed on
        Err(ureq::Error::Status(s, _)) => Err(format!("Telegram refused it ({s}).")),
        Err(ureq::Error::Transport(t)) => Err(format!("Telegram could not be reached ({}).", t.kind())),
    }
}

/// HTML text.
pub fn say(cfg: &Config, html: &str) -> Res<()> {
    let chat = load_telegram(cfg.telegram.as_deref(), None).ok().flatten().ok_or("Telegram is not set up.")?.chat_id;
    call(cfg, "sendMessage", serde_json::json!({"chat_id": chat, "text": html, "parse_mode": "HTML", "disable_web_page_preview": true}).to_string().into_bytes(), None, "application/json")
}

pub fn send_zip(cfg: &Config, zip: &Path, name: &str, html: &str) -> Res<()> {
    call(cfg, "sendDocument", html.as_bytes().to_vec(), Some((zip, name)), "")
}
