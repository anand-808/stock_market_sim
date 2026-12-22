//! Telegram message layout (HTML parse mode): the key fact on the first line, a few detail lines, and a small
//! italic footer with the time and where it came from.
//!
//! Every text that goes to Telegram is HTML. Only `<b>`, `<i>` and `<code>` are used, never across a line, so a
//! long message can be split at any line break and a message Telegram cannot parse can be sent again as plain
//! text ([`to_plain`]).

/// `&`, `<` and `>` escaped for Telegram's HTML mode.
pub fn esc(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for ch in s.chars() {
        match ch {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            c => out.push(c),
        }
    }
    out
}

/// Bold, escaped.
pub fn b(s: &str) -> String {
    format!("<b>{}</b>", esc(s))
}

/// Italic, escaped.
pub fn i(s: &str) -> String {
    format!("<i>{}</i>", esc(s))
}

/// Digits grouped the Indian way: 1234567 -> "12,34,567".
pub fn group_in(n: u64) -> String {
    let d = n.to_string();
    if d.len() <= 3 {
        return d;
    }
    let (head, last3) = d.split_at(d.len() - 3);
    let mut parts: Vec<String> = vec![];
    let mut h = head.to_string();
    while h.len() > 2 {
        let cut = h.len() - 2;
        parts.push(h[cut..].to_string());
        h.truncate(cut);
    }
    if !h.is_empty() {
        parts.push(h);
    }
    parts.reverse();
    format!("{},{last3}", parts.join(","))
}

/// Rupees, whole, Indian grouping: "₹2,340", "−₹1,200"; "₹?" when not a number.
pub fn rs(x: f64) -> String {
    if !x.is_finite() {
        return "₹?".into();
    }
    let r = x.round_ties_even();
    let body = format!("₹{}", group_in(r.abs() as u64));
    if r < 0.0 {
        format!("−{body}")
    } else {
        body
    }
}

/// Rupees with a sign: "+₹2,340", "−₹1,200", "₹0".
pub fn rs_signed(x: f64) -> String {
    if x.is_finite() && x.round_ties_even() > 0.0 {
        format!("+{}", rs(x))
    } else {
        rs(x)
    }
}

/// A price with two decimals: "₹112.50".
pub fn price(x: f64) -> String {
    if !x.is_finite() {
        return "₹?".into();
    }
    let whole = x.abs().trunc() as u64;
    let paise = ((x.abs() - x.abs().trunc()) * 100.0).round() as u64;
    let (whole, paise) = if paise >= 100 { (whole + 1, 0) } else { (whole, paise) };
    format!("{}₹{}.{paise:02}", if x < 0.0 { "−" } else { "" }, group_in(whole))
}

/// An index level, whole, Indian grouping: "24,380".
pub fn level(x: f64) -> String {
    if !x.is_finite() {
        return "?".into();
    }
    let s = group_in(x.round_ties_even().abs() as u64);
    if x.round_ties_even() < 0.0 {
        format!("−{s}")
    } else {
        s
    }
}

/// The dot for a result: green for a gain, red for a loss, white for flat or unknown.
pub fn dot(x: f64) -> &'static str {
    if !x.is_finite() || x.round_ties_even() == 0.0 {
        "⚪"
    } else if x > 0.0 {
        "🟢"
    } else {
        "🔴"
    }
}

/// A reason code in plain words, capitalised ("stop" -> "Stop hit").
pub fn reason_words(r: &str) -> String {
    let w: String = match r.trim() {
        "stop" | "sl" => "stop hit".into(),
        "target" => "target hit".into(),
        "time" | "time_exit" | "eod" | "close" => "time exit".into(),
        "breakeven" => "back to cost".into(),
        "one_rupee" => "premium down to ₹1".into(),
        "trail" | "trailing" => "trailing stop".into(),
        "manual" | "by hand" => "closed by hand".into(),
        "manager" => "closed by the trade manager".into(),
        "manager_night" => "closed by the trade manager before the night".into(),
        "" => "no reason given".into(),
        other => other.replace('_', " "),
    };
    let mut c = w.chars();
    match c.next() {
        Some(f) => f.to_uppercase().chain(c).collect(),
        None => w,
    }
}

/// One message: a headline (emoji and bold key fact), detail lines and a footer.
#[derive(Clone, Debug, Default)]
pub struct Card {
    head: String,
    lines: Vec<String>,
    foot: Vec<String>,
}

impl Card {
    /// `emoji` then the headline; `head_html` is HTML already (use [`b`] / [`esc`]).
    pub fn new(emoji: &str, head_html: &str) -> Card {
        let head = if emoji.is_empty() { head_html.to_string() } else { format!("{emoji} {head_html}") };
        Card { head, lines: vec![], foot: vec![] }
    }

    /// A detail line, HTML already.
    pub fn line(mut self, html: impl Into<String>) -> Card {
        let l = html.into();
        if !l.trim().is_empty() {
            self.lines.push(l);
        }
        self
    }

    /// A detail line from plain text.
    pub fn text(self, plain: &str) -> Card {
        let e = esc(plain);
        self.line(e)
    }

    /// An empty line (a gap between blocks).
    pub fn gap(mut self) -> Card {
        if self.lines.last().is_some_and(|l| !l.is_empty()) {
            self.lines.push(String::new());
        }
        self
    }

    /// A footer part (plain text; joined with " · " in italics).
    pub fn foot(mut self, plain: &str) -> Card {
        if !plain.trim().is_empty() {
            self.foot.push(plain.trim().to_string());
        }
        self
    }

    pub fn html(&self) -> String {
        let mut out = vec![self.head.clone()];
        let mut lines = self.lines.clone();
        while lines.last().is_some_and(|l| l.is_empty()) {
            lines.pop();
        }
        out.extend(lines);
        if !self.foot.is_empty() {
            out.push(i(&self.foot.join(" · ")));
        }
        out.join("\n")
    }
}

/// Adds the sender's name to the message's italic footer (or as a footer line of its own).
pub fn with_sender(html: &str, sender: &str) -> String {
    if sender.trim().is_empty() {
        return html.to_string();
    }
    let s = esc(sender.trim());
    let (body, last) = match html.rfind('\n') {
        Some(k) => (&html[..k + 1], &html[k + 1..]),
        None => ("", html),
    };
    if !body.is_empty() && last.starts_with("<i>") && last.ends_with("</i>") && !last[3..last.len() - 4].contains("<") {
        format!("{body}{} · {s}</i>", &last[..last.len() - 4])
    } else {
        format!("{html}\n<i>{s}</i>")
    }
}

/// The text without tags and with entities put back, for a plain-text resend.
pub fn to_plain(html: &str) -> String {
    let mut out = String::with_capacity(html.len());
    let mut in_tag = false;
    for ch in html.chars() {
        match ch {
            '<' => in_tag = true,
            '>' if in_tag => in_tag = false,
            c if !in_tag => out.push(c),
            _ => {}
        }
    }
    out.replace("&lt;", "<").replace("&gt;", ">").replace("&quot;", "\"").replace("&amp;", "&")
}

/// Pieces of at most `max` characters, cut at line breaks where possible (a single longer line is cut hard,
/// tags and all, which the plain-text resend then covers).
pub fn split_lines(html: &str, max: usize) -> Vec<String> {
    let max = max.max(1);
    if html.chars().count() <= max {
        return vec![html.to_string()];
    }
    let mut out = vec![];
    let mut cur = String::new();
    let mut cur_len = 0usize;
    for line in html.split('\n') {
        let n = line.chars().count();
        if cur_len > 0 && cur_len + 1 + n > max {
            out.push(std::mem::take(&mut cur));
            cur_len = 0;
        }
        if n > max {
            let chars: Vec<char> = line.chars().collect();
            for piece in chars.chunks(max) {
                if cur_len > 0 {
                    out.push(std::mem::take(&mut cur));
                }
                cur = piece.iter().collect();
                cur_len = piece.len();
            }
            continue;
        }
        if cur_len > 0 {
            cur.push('\n');
            cur_len += 1;
        }
        cur.push_str(line);
        cur_len += n;
    }
    if !cur.is_empty() {
        out.push(cur);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn numbers_and_cards() {
        assert_eq!(group_in(1234567), "12,34,567");
        assert_eq!(group_in(999), "999");
        assert_eq!(group_in(1000), "1,000");
        assert_eq!(group_in(100000), "1,00,000");
        assert_eq!(rs_signed(2340.4), "+₹2,340");
        assert_eq!(rs_signed(-1200.0), "−₹1,200");
        assert_eq!(rs_signed(0.2), "₹0");
        assert_eq!(rs(f64::NAN), "₹?");
        assert_eq!(price(112.5), "₹112.50");
        assert_eq!(price(1.999), "₹2.00");
        assert_eq!(level(24380.4), "24,380");
        assert_eq!(dot(-5.0), "🔴");
        assert_eq!(esc("a<b & c>"), "a&lt;b &amp; c&gt;");
        let c = Card::new("🟢", &b("+₹2,340")).text("x < y").gap().foot("10:42").foot("Algo paper");
        assert_eq!(c.html(), "🟢 <b>+₹2,340</b>\nx &lt; y\n<i>10:42 · Algo paper</i>");
        assert_eq!(with_sender(&c.html(), "Option Desk (Bank Nifty)"), "🟢 <b>+₹2,340</b>\nx &lt; y\n<i>10:42 · Algo paper · Option Desk (Bank Nifty)</i>");
        assert_eq!(with_sender("plain one", "Option Desk"), "plain one\n<i>Option Desk</i>");
        assert_eq!(to_plain("🟢 <b>a &lt; b &amp; c</b>"), "🟢 a < b & c");
        let parts = split_lines("aaaa\nbbbb\ncccc", 9);
        assert_eq!(parts, vec!["aaaa\nbbbb", "cccc"]);
        assert_eq!(split_lines("abcdefghij", 4), vec!["abcd", "efgh", "ij"]);
    }
}
