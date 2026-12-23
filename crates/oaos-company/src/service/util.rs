// SPDX-License-Identifier: BUSL-1.1
// Company edition: see LICENSE-COMPANY at the repository root.
//! Small Python-compatible helpers shared by the console services.

use std::fmt::Write as _;

use base64::Engine as _;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use hmac::{Hmac, KeyInit as _, Mac as _};
use sha2::{Digest as _, Sha256};
use subtle::ConstantTimeEq as _;

/// `html.escape(value, quote=True)`.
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

pub fn hex(bytes: &[u8]) -> String {
    let mut out = String::with_capacity(bytes.len() * 2);
    for b in bytes {
        let _ = write!(out, "{b:02x}");
    }
    out
}

/// `hashlib.sha256(value.encode("utf-8")).hexdigest()`.
pub fn sha256_hex(value: &str) -> String {
    hex(&Sha256::digest(value.as_bytes()))
}

/// `hmac.new(key, message, hashlib.sha256).hexdigest()`.
pub fn hmac_hex(key: &[u8], message: &[u8]) -> String {
    // HMAC accepts keys of any length, so the error branch cannot happen.
    let Ok(mut mac) = <Hmac<Sha256>>::new_from_slice(key) else {
        return String::new();
    };
    mac.update(message);
    hex(&mac.finalize().into_bytes())
}

/// `hmac.compare_digest(a, b)` for ASCII strings (constant time in the content).
pub fn ct_eq(a: &str, b: &str) -> bool {
    a.len() == b.len() && bool::from(a.as_bytes().ct_eq(b.as_bytes()))
}

pub fn random_bytes<const N: usize>() -> Option<[u8; N]> {
    let mut bytes = [0u8; N];
    getrandom::fill(&mut bytes).ok()?;
    Some(bytes)
}

/// `secrets.token_urlsafe(32)`: 43 URL-safe base64 characters.
pub fn token_urlsafe() -> Option<String> {
    Some(URL_SAFE_NO_PAD.encode(random_bytes::<32>()?))
}

/// `str(uuid.uuid4())`.
pub fn uuid4() -> Option<String> {
    let mut b = random_bytes::<16>()?;
    b[6] = (b[6] & 0x0f) | 0x40;
    b[8] = (b[8] & 0x3f) | 0x80;
    let h = hex(&b);
    Some(format!(
        "{}-{}-{}-{}-{}",
        &h[..8],
        &h[8..12],
        &h[12..16],
        &h[16..20],
        &h[20..]
    ))
}

/// `urllib.parse.urlsplit(target)` reduced to what the services need.
pub struct Split<'a> {
    pub scheme: &'a str,
    pub netloc: &'a str,
    pub path: &'a str,
}

pub fn urlsplit(url: &str) -> Split<'_> {
    let mut rest = url;
    let mut scheme = "";
    if let Some(colon) = rest.find(':') {
        let candidate = &rest[..colon];
        if candidate
            .as_bytes()
            .first()
            .is_some_and(u8::is_ascii_alphabetic)
            && candidate
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'+' | b'-' | b'.'))
        {
            scheme = candidate;
            rest = &rest[colon + 1..];
        }
    }
    let mut netloc = "";
    if let Some(after) = rest.strip_prefix("//") {
        let end = after.find(['/', '?', '#']).unwrap_or(after.len());
        netloc = &after[..end];
        rest = &after[end..];
    }
    let end = rest.find(['?', '#']).unwrap_or(rest.len());
    Split {
        scheme,
        netloc,
        path: &rest[..end],
    }
}

/// `urlsplit(url).hostname or ""`: lower-case host without user info, port or brackets.
pub fn hostname(url: &str) -> String {
    let netloc = urlsplit(url).netloc;
    let host = netloc.rsplit_once('@').map_or(netloc, |(_, h)| h);
    let host = if let Some(bracketed) = host.strip_prefix('[') {
        bracketed.split(']').next().unwrap_or("")
    } else {
        host.split(':').next().unwrap_or("")
    };
    host.to_lowercase()
}

/// The request path the Python handlers compare: BaseHTTPRequestHandler reduces a leading
/// `//` to `/`, then `urlsplit(self.path).path`.
pub fn request_path(target: &str) -> String {
    let collapsed;
    let target = if target.starts_with("//") {
        collapsed = format!("/{}", target.trim_start_matches('/'));
        collapsed.as_str()
    } else {
        target
    };
    urlsplit(target).path.to_owned()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn escape_matches_html_escape() {
        assert_eq!(
            escape(r#"<a href="x">'&'</a>"#),
            "&lt;a href=&quot;x&quot;&gt;&#x27;&amp;&#x27;&lt;/a&gt;"
        );
    }

    #[test]
    fn request_path_follows_python() {
        assert_eq!(request_path("/company/health?x=1#y"), "/company/health");
        assert_eq!(request_path("//company/health"), "/company/health");
        assert_eq!(request_path("http://h:1/company/setup?a"), "/company/setup");
        assert_eq!(request_path("/company:x/health"), "/company:x/health");
    }

    #[test]
    fn hostname_matches_urlsplit() {
        assert_eq!(hostname("https://E.Example.Test"), "e.example.test");
        assert_eq!(hostname("http://u:p@127.0.0.1:8080/x"), "127.0.0.1");
        assert_eq!(hostname("http://[::1]:80"), "::1");
        assert_eq!(hostname("e.example.test"), "");
    }

    #[test]
    fn hashes() {
        assert_eq!(
            sha256_hex("abc"),
            "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
        );
        assert_eq!(
            hmac_hex(b"key", b"The quick brown fox jumps over the lazy dog"),
            "f7bc83f430538424b13298e6aa6fb143ef4d59a14946175997479dbc2d1a3cd8"
        );
        assert!(ct_eq("abc", "abc") && !ct_eq("abc", "abd") && !ct_eq("abc", "ab"));
        let token = token_urlsafe().expect("random");
        assert_eq!(token.len(), 43);
        let id = uuid4().expect("random");
        assert_eq!(id.len(), 36);
        assert_eq!(&id[14..15], "4");
    }
}
