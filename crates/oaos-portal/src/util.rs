//! Small helpers: time, randomness, HMAC, escaping and input validators.

use base64::Engine as _;
use hmac::{Hmac, KeyInit as _, Mac as _};
use sha2::{Digest as _, Sha256};

pub fn now() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| i64::try_from(d.as_secs()).unwrap_or(i64::MAX))
}

fn random_bytes(n: usize) -> Vec<u8> {
    let mut buf = vec![0u8; n];
    getrandom::fill(&mut buf).expect("the operating system random source is available");
    buf
}

/// Same shape as Python `secrets.token_urlsafe(n)`: base64url of n random bytes, no padding.
pub fn token_urlsafe(n: usize) -> String {
    base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(random_bytes(n))
}

/// Uniform 6-digit code (rejection sampling, no modulo bias).
pub fn six_digit_code() -> String {
    const LIMIT: u32 = u32::MAX - (u32::MAX % 1_000_000);
    loop {
        let bytes = random_bytes(4);
        let value = u32::from_le_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]);
        if value < LIMIT {
            return format!("{:06}", value % 1_000_000);
        }
    }
}

fn hex(bytes: &[u8]) -> String {
    use std::fmt::Write as _;
    bytes
        .iter()
        .fold(String::with_capacity(bytes.len() * 2), |mut out, b| {
            let _ = write!(out, "{b:02x}");
            out
        })
}

pub fn hmac_hex(secret: &str, message: &str) -> String {
    let mut mac =
        Hmac::<Sha256>::new_from_slice(secret.as_bytes()).expect("HMAC accepts keys of any length");
    mac.update(message.as_bytes());
    hex(&mac.finalize().into_bytes())
}

pub fn sha256_hex(value: &str) -> String {
    hex(&Sha256::digest(value.as_bytes()))
}

/// Constant-time comparison for equal-length inputs; different lengths compare unequal.
pub fn ct_eq(a: &str, b: &str) -> bool {
    let (a, b) = (a.as_bytes(), b.as_bytes());
    if a.len() != b.len() {
        return false;
    }
    a.iter().zip(b).fold(0u8, |acc, (x, y)| acc | (x ^ y)) == 0
}

pub fn sign(secret: &str, request_id: &str, action: &str) -> String {
    hmac_hex(secret, &format!("decide:{request_id}:{action}"))
}

pub fn code_hash(secret: &str, request_id: &str, code: &str) -> String {
    hmac_hex(secret, &format!("code:{request_id}:{code}"))
}

/// Python `html.escape(value, quote=True)`.
pub fn escape(value: &str) -> String {
    let mut out = String::with_capacity(value.len());
    for c in value.chars() {
        match c {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&#x27;"),
            c => out.push(c),
        }
    }
    out
}

/// Mattermost IDs: exactly 26 of `[a-z0-9]`.
pub fn is_mm_id(value: &str) -> bool {
    value.len() == 26
        && value
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit())
}

pub fn is_six_digits(value: &str) -> bool {
    value.len() == 6 && value.bytes().all(|b| b.is_ascii_digit())
}

pub fn is_invite_id(value: &str) -> bool {
    (8..=64).contains(&value.len()) && value.bytes().all(|b| b.is_ascii_alphanumeric())
}

/// `^[A-Za-z0-9._%+-]{1,64}@[A-Za-z0-9.-]{1,253}\.[A-Za-z]{2,63}$`
pub fn is_email(value: &str) -> bool {
    let Some((local, domain)) = value.split_once('@') else {
        return false;
    };
    let local_ok = (1..=64).contains(&local.len())
        && local
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"._%+-".contains(&b));
    if !local_ok
        || !domain
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b".-".contains(&b))
    {
        return false;
    }
    let Some((host, tld)) = domain.rsplit_once('.') else {
        return false;
    };
    (1..=253).contains(&host.len())
        && (2..=63).contains(&tld.len())
        && tld.bytes().all(|b| b.is_ascii_alphabetic())
}

/// Truncates to at most `max` characters (not bytes).
pub fn clip(value: &str, max: usize) -> String {
    value.chars().take(max).collect()
}

/// Python `len(str)`: number of characters.
pub fn char_len(value: &str) -> usize {
    value.chars().count()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn email_shapes() {
        assert!(is_email("a.b+c@example.co.kr"));
        assert!(!is_email("not-an-address"));
        assert!(!is_email("a@b"));
        assert!(!is_email("a@b.c1"));
        assert!(!is_email("a@@example.com"));
        assert!(!is_email("a b@example.com"));
    }

    #[test]
    fn ids_and_codes() {
        assert!(is_mm_id(&"a".repeat(26)));
        assert!(!is_mm_id(&"A".repeat(26)));
        assert!(!is_mm_id(&"a".repeat(25)));
        assert!(is_six_digits("012345"));
        assert!(!is_six_digits("12345a"));
        let code = six_digit_code();
        assert!(is_six_digits(&code));
        assert_eq!(token_urlsafe(12).len(), 16);
        assert_eq!(token_urlsafe(24).len(), 32);
    }

    #[test]
    fn hmac_matches_python() {
        // Vectors from Python hmac/hashlib with the same messages.
        assert_eq!(
            sign("k", "r", "approve"),
            "eaf3328249505003e1c2cbbff6bc07d4036b1509e3b8ea12423e44449d0e8f1c"
        );
        assert_eq!(
            code_hash("secret", "req", "123456"),
            "190018e23eef389d74a5188568f4e14949474d291d837f28183d82cf1b1ccc01"
        );
        assert_eq!(
            sha256_hex("203.0.113.7"),
            "fec52565aa0cf18f57d7cf5b3ac728503b8992d2d6f7d46da1d1201090902b02"
        );
        assert!(ct_eq("abc", "abc"));
        assert!(!ct_eq("abc", "abd"));
        assert!(!ct_eq("abc", "ab"));
    }

    #[test]
    fn escaping() {
        assert_eq!(
            escape("<a href=\"x\">'&'</a>"),
            "&lt;a href=&quot;x&quot;&gt;&#x27;&amp;&#x27;&lt;/a&gt;"
        );
        assert_eq!(clip("가나다라", 2), "가나");
    }
}
