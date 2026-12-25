//! The day's broker token without anybody typing it: a time-based code (TOTP, RFC 6238), as an authenticator app shows
//! it, is worked out from the secret the broker gave when it was set up, and exchanged for a token.
//!
//! * **INDstocks**: `POST /generate/token` with the client id as `x-api-key` and `{mpin, totp}`. One token at a time: a
//!   new one ends the last. It is good until 07:00 the next day. One request a minute; five wrong codes in 15 minutes lock
//!   it for 15.
//! * **Groww**: `POST /v1/token/api/access` with the key made for TOTP and `{key_type: "totp", totp}`. Good until 06:00.
//!
//! Neither the secrets nor the codes are ever logged or put into an error's text.

use ring::hmac;
use serde_json::{json, Map, Value};

use crate::feeds::BrokerError;
use crate::groww::{extract_error, GrowwHttp, GROWW_API_BASE};

pub const INDSTOCKS_URL: &str = "https://api.indmoney.com/generate/token";
/// Seconds a code holds.
pub const STEP: i64 = 30;

/// Why no token came.
#[derive(Clone, Debug, PartialEq)]
pub enum Refused {
    /// The PIN, the code or the id is wrong: trying the same again only locks the account.
    Wrong(String),
    /// The broker wants a pause of this many seconds.
    Wait(String, i64),
    /// The network, or an error on the broker's side.
    Failed(String),
}

impl Refused {
    pub fn text(&self) -> &str {
        match self {
            Refused::Wrong(t) | Refused::Wait(t, _) | Refused::Failed(t) => t,
        }
    }
}

/// The secret as authenticator apps take it: letters and 2 to 7, spaces and dashes allowed, or a whole
/// `otpauth://totp/...?secret=` address from the QR code.
pub fn decode_secret(text: &str) -> Result<Vec<u8>, String> {
    let bad = || "That is not an authenticator secret: it has the letters A to Z and the digits 2 to 7.".to_string();
    let t = text.trim();
    let t = match t.to_lowercase().starts_with("otpauth://") {
        true => t.split(['?', '&']).find_map(|p| p.strip_prefix("secret=").or(p.strip_prefix("SECRET="))).ok_or_else(bad)?,
        false => t,
    };
    let (mut out, mut buf, mut bits) = (vec![], 0u32, 0u32);
    for c in t.chars().filter(|c| !c.is_whitespace() && *c != '-' && *c != '=') {
        let v = match c.to_ascii_uppercase() {
            c @ 'A'..='Z' => c as u32 - 'A' as u32,
            c @ '2'..='7' => c as u32 - '2' as u32 + 26,
            _ => return Err(bad()),
        };
        buf = (buf << 5) | v;
        bits += 5;
        if bits >= 8 {
            bits -= 8;
            out.push((buf >> bits) as u8);
            buf &= (1 << bits) - 1;
        }
    }
    if out.len() < 10 {
        return Err("The authenticator secret is too short: copy all of it.".into());
    }
    Ok(out)
}

/// The six digits an authenticator app shows at `unix` seconds.
pub fn code(secret: &[u8], unix: i64) -> String {
    let key = hmac::Key::new(hmac::HMAC_SHA1_FOR_LEGACY_USE_ONLY, secret);
    let mac = hmac::sign(&key, &(unix.div_euclid(STEP) as u64).to_be_bytes());
    let m = mac.as_ref();
    let at = (m[19] & 15) as usize;
    let n = u32::from_be_bytes([m[at] & 0x7f, m[at + 1], m[at + 2], m[at + 3]]);
    format!("{:06}", n % 1_000_000)
}

fn network(e: BrokerError) -> Refused {
    Refused::Failed(format!("no answer ({})", e.message()))
}

fn whole(data: &Map<String, Value>, k: &str) -> Option<String> {
    data.get(k).or(data.get("data").and_then(|d| d.get(k))).or(data.get("payload").and_then(|d| d.get(k))).and_then(Value::as_str).map(|t| t.trim().to_string()).filter(|t| !t.is_empty())
}

/// Today's INDstocks token.
pub fn indstocks(http: &dyn GrowwHttp, client_id: &str, mpin: &str, code: &str) -> Result<String, Refused> {
    let headers = [("x-api-key".to_string(), client_id.trim().to_string()), ("Accept".into(), "application/json".into())];
    let body = json!({"mpin": mpin.trim(), "totp": code});
    let (status, data) = http.request("POST", INDSTOCKS_URL, &headers, None, Some(&body), 20.0).map_err(network)?;
    if status < 300 {
        return whole(&data, "token").ok_or_else(|| Refused::Failed("INDstocks answered without a token".into()));
    }
    let said = extract_error(&data, &format!("HTTP {status}"));
    let low = said.to_lowercase();
    let has = |w: &str| low.contains(w);
    Err(if has("wait a minute") {
        Refused::Wait(said, 75)
    } else if has("in progress") {
        Refused::Wait(said, 30)
    } else if has("too many") || status == 429 {
        Refused::Wait(said, 16 * 60)
    } else if has("invalid") || has("locked") || has("not enabled") || matches!(status, 400 | 401 | 403) {
        Refused::Wrong(said)
    } else {
        Refused::Failed(said)
    })
}

/// Today's Groww token, with the key made for TOTP.
pub fn groww(http: &dyn GrowwHttp, api_key: &str, code: &str) -> Result<String, Refused> {
    let headers = [("Authorization".to_string(), format!("Bearer {}", api_key.trim())), ("Accept".into(), "application/json".into())];
    let body = json!({"key_type": "totp", "totp": code});
    let (status, data) = http.request("POST", &format!("{GROWW_API_BASE}/token/api/access"), &headers, None, Some(&body), 20.0).map_err(network)?;
    let failure = data.get("status").and_then(Value::as_str).is_some_and(|s| s.eq_ignore_ascii_case("failure"));
    if status < 300 && !failure {
        return whole(&data, "token").or_else(|| whole(&data, "access_token")).ok_or_else(|| Refused::Failed("Groww answered without a token".into()));
    }
    let said = extract_error(&data, &format!("HTTP {status}"));
    Err(match status {
        429 => Refused::Wait(said, 16 * 60),
        s if s >= 500 => Refused::Failed(said),
        _ => Refused::Wrong(said),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::feeds::FeedResult;
    use parking_lot::Mutex;

    #[test]
    fn codes_as_in_the_rfc() {
        // RFC 6238, appendix B (SHA-1), the last six of its eight digits
        let secret = decode_secret("GEZD GNBV GY3T QOJQ GEZD GNBV GY3T QOJQ").unwrap();
        assert_eq!(secret, b"12345678901234567890");
        for (t, want) in [(59, "287082"), (1111111109, "081804"), (1111111111, "050471"), (1234567890, "005924"), (2000000000, "279037"), (20000000000, "353130")] {
            assert_eq!(code(&secret, t), want, "{t}");
        }
        let uri = "otpauth://totp/INDstocks:me?secret=gezdgnbvgy3tqojqgezdgnbvgy3tqojq&issuer=INDstocks";
        assert_eq!(decode_secret(uri).unwrap(), secret);
        assert!(decode_secret("not a secret!").is_err() && decode_secret("ABCD").is_err() && decode_secret("").is_err());
    }

    type Asked = Mutex<Vec<(String, Vec<(String, String)>, Value)>>;

    #[test]
    fn what_the_brokers_are_asked_and_what_their_answers_mean() {
        let asked: Asked = Mutex::new(vec![]);
        let answer: Mutex<(u16, Value)> = Mutex::new((200, json!({"token": " abc ", "expires_in": 1798336800})));
        let http = |_m: &str, url: &str, h: &[(String, String)], _p: Option<&[(String, Value)]>, b: Option<&Value>, _t: f64| -> FeedResult<(u16, Map<String, Value>)> {
            asked.lock().push((url.into(), h.to_vec(), b.cloned().unwrap_or_default()));
            let a = answer.lock().clone();
            Ok((a.0, a.1.as_object().cloned().unwrap_or_default()))
        };
        assert_eq!(indstocks(&http, " CL1 ", "1234", "287082"), Ok("abc".into()));
        assert_eq!(asked.lock()[0].2, json!({"mpin": "1234", "totp": "287082"}));
        assert_eq!(asked.lock()[0].1[0], ("x-api-key".to_string(), "CL1".to_string()));
        for (status, said, want) in [
            (400, "Invalid PIN.", Refused::Wrong("Invalid PIN.".into())),
            (403, "MPIN is locked. Reset it in the app.", Refused::Wrong("MPIN is locked. Reset it in the app.".into())),
            (400, "Please wait a minute before requesting another token.", Refused::Wait("Please wait a minute before requesting another token.".into(), 75)),
            (400, "Too many failed attempts. Try again later.", Refused::Wait("Too many failed attempts. Try again later.".into(), 960)),
            (502, "bad gateway", Refused::Failed("bad gateway".into())),
        ] {
            *answer.lock() = (status, json!({"message": said}));
            assert_eq!(indstocks(&http, "CL1", "1234", "1"), Err(want));
        }
        *answer.lock() = (200, json!({"token": "g1", "tokenRefId": "x", "expiry": "2026-12-26T06:00:00", "isActive": true}));
        assert_eq!(groww(&http, "KEY", "111111"), Ok("g1".into()));
        assert_eq!(asked.lock().last().unwrap().2, json!({"key_type": "totp", "totp": "111111"}));
        *answer.lock() = (401, json!({"error": {"message": "Authentication failed"}}));
        assert_eq!(groww(&http, "KEY", "1"), Err(Refused::Wrong("Authentication failed".into())));
        // no secret of the caller is in any text
        assert!(!format!("{:?}", groww(&http, "KEY-SECRET", "424242")).contains("424242"));
    }
}
