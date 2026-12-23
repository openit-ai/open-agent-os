//! Expiring download links. Files are not sent through KakaoTalk; a link is. Only files under the
//! shareable folders can be published, so a chat message asking to "share that server file"
//! cannot leak secrets.

use crate::client::RelayError;
use crate::util;
use serde_json::{Map, Value, json};
use std::os::unix::fs::PermissionsExt;
use std::path::{Component, Path, PathBuf};

const MAX_BYTES: u64 = 100 * 1024 * 1024;

pub struct Shares {
    /// Folders whose files may be published.
    pub roots: Vec<PathBuf>,
    /// Web-served folder the copies go to (`KAKAO_SHARE_ROOT`).
    pub share_root: PathBuf,
    /// Public URL of `share_root` (`KAKAO_SHARE_URL`); without it nothing can be shared.
    pub share_url: Option<String>,
    pub index: PathBuf,
    pub home: PathBuf,
}

impl Shares {
    pub fn from_env() -> Shares {
        let state = util::state_dir();
        Shares {
            roots: vec![
                state.join("kakao-minutes"),
                state.join("kakao-outbox"),
                state.join("kakao-media"),
                state.join("kakao-archive").join("media"),
            ],
            share_root: util::env_path("KAKAO_SHARE_ROOT", util::home().join("deliver").join("k")),
            share_url: util::env_nonempty("KAKAO_SHARE_URL")
                .map(|u| u.trim_end_matches('/').to_string()),
            index: state.join("kakao-shares.json"),
            home: util::home(),
        }
    }

    fn read_index(&self) -> Map<String, Value> {
        std::fs::read_to_string(&self.index)
            .ok()
            .and_then(|text| serde_json::from_str::<Value>(&text).ok())
            .and_then(|v| v.as_object().cloned())
            .unwrap_or_default()
    }

    fn write_index(&self, index: &Map<String, Value>) -> std::io::Result<()> {
        if let Some(parent) = self.index.parent() {
            std::fs::create_dir_all(parent)?;
        }
        let text = serde_json::to_string_pretty(index).unwrap_or_else(|_| "{}".to_string());
        util::write_private(&self.index, text.as_bytes(), false)
    }

    /// Publishes a file under a shareable folder as an expiring link: `{ok, url, expires_at, days}`.
    pub fn share_file(&self, path: &str, days: i64) -> Result<Value, RelayError> {
        if !(1..=90).contains(&days) {
            return Err(RelayError::new("invalid_argument")
                .with("field", json!("days"))
                .with("minimum", json!(1))
                .with("maximum", json!(90)));
        }
        let Some(base) = &self.share_url else {
            return Err(RelayError::new("share_url_not_configured").with(
                "detail",
                json!("set KAKAO_SHARE_URL to the public URL of the share folder"),
            ));
        };
        let source = match path.strip_prefix("~/") {
            Some(rest) => self.home.join(rest),
            None => PathBuf::from(path),
        };
        let real = std::fs::canonicalize(&source).map_err(|_| RelayError::new("file_not_found"))?;
        let allowed: Vec<PathBuf> = self
            .roots
            .iter()
            .filter_map(|r| std::fs::canonicalize(r).ok())
            .collect();
        if !real.is_file() || !allowed.iter().any(|root| real.starts_with(root)) {
            let roots: Vec<String> = self.roots.iter().map(|r| r.display().to_string()).collect();
            return Err(RelayError::new("not_shareable").with("allowed_roots", json!(roots)));
        }
        let home = std::fs::canonicalize(&self.home).unwrap_or_else(|_| self.home.clone());
        let hidden =
            real.strip_prefix(&home)
                .unwrap_or(&real)
                .components()
                .any(|part| match part {
                    Component::Normal(name) => name
                        .to_str()
                        .is_none_or(|n| n.starts_with('.') && n != ".hermes"),
                    _ => false,
                });
        if hidden {
            return Err(RelayError::new("not_shareable").with("reason", json!("hidden path")));
        }
        let size = std::fs::metadata(&real)
            .map(|m| m.len())
            .map_err(|_| RelayError::new("file_not_found"))?;
        if size > MAX_BYTES {
            return Err(RelayError::new("file_too_large").with("maximum_bytes", json!(MAX_BYTES)));
        }
        let io = |_| RelayError::new("share_storage_error");
        let name = safe_name(&real);
        let token = util::random_hex32().map_err(|_| RelayError::new("share_storage_error"))?;
        let folder = self.share_root.join(&token);
        std::fs::create_dir_all(&folder).map_err(io)?;
        for directory in [&self.share_root, &folder] {
            std::fs::set_permissions(directory, std::fs::Permissions::from_mode(0o755))
                .map_err(io)?;
        }
        let target = folder.join(&name);
        std::fs::copy(&real, &target).map_err(io)?;
        std::fs::set_permissions(&target, std::fs::Permissions::from_mode(0o644)).map_err(io)?;
        let expires = util::now_s() + days * 86400;
        let mut index = self.read_index();
        index.insert(
            token.clone(),
            json!({"name": name, "source": real.display().to_string(), "expires_at": expires}),
        );
        self.write_index(&index).map_err(io)?;
        Ok(
            json!({"ok": true, "url": format!("{base}/{token}/{}", quote(&name)), "expires_at": expires, "days": days}),
        )
    }

    /// Removes shares past their expiry; returns how many were removed.
    pub fn purge_expired(&self, now_s: i64) -> std::io::Result<usize> {
        let mut index = self.read_index();
        let expired: Vec<String> = index
            .iter()
            .filter(|(_, meta)| {
                meta.get("expires_at").and_then(Value::as_i64).unwrap_or(0) <= now_s
            })
            .map(|(token, _)| token.clone())
            .collect();
        for token in &expired {
            if token.len() == 32
                && token
                    .bytes()
                    .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
            {
                let _ = std::fs::remove_dir_all(self.share_root.join(token));
            }
            index.shift_remove(token);
        }
        if !expired.is_empty() {
            self.write_index(&index)?;
        }
        Ok(expired.len())
    }
}

/// The file name without path separators, control characters or leading dots.
fn safe_name(path: &Path) -> String {
    let raw = path
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_default();
    let cleaned: String = raw
        .chars()
        .map(|c| {
            if c == '\\' || c == '/' || u32::from(c) < 0x20 {
                '_'
            } else {
                c
            }
        })
        .collect();
    let trimmed = cleaned.trim_start_matches('.');
    if trimmed.is_empty() {
        "file".to_string()
    } else {
        trimmed.to_string()
    }
}

/// Percent-encoding of a path segment (like `urllib.parse.quote`): unreserved characters and `/` stay.
fn quote(text: &str) -> String {
    let mut out = String::with_capacity(text.len() * 3);
    for byte in text.bytes() {
        if byte.is_ascii_alphanumeric() || b"_.-~/".contains(&byte) {
            out.push(byte as char);
        } else {
            out.push_str(&format!("%{byte:02X}"));
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fixture(tag: &str) -> (PathBuf, Shares) {
        let base = std::env::temp_dir().join(format!("kakao-share-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        std::fs::create_dir_all(base.join("outbox")).expect("create fixture");
        let shares = Shares {
            roots: vec![base.join("outbox"), base.join("missing-root")],
            share_root: base.join("share"),
            share_url: Some("https://example.test/dl/k".to_string()),
            index: base.join("index.json"),
            home: base.clone(),
        };
        (base, shares)
    }

    #[test]
    fn only_files_under_allowed_roots_and_they_expire() {
        let (base, shares) = fixture("roots");
        let ok_file = base.join("outbox").join("회의록 11월.md");
        std::fs::write(&ok_file, "x").expect("write");
        let secret = base.join("secret.env");
        std::fs::write(&secret, "KEY=1").expect("write");
        let result = shares
            .share_file(ok_file.to_str().expect("utf8"), 3)
            .expect("shareable");
        let url = result["url"].as_str().expect("url");
        assert!(url.starts_with("https://example.test/dl/k/"));
        assert!(
            url.ends_with("/%ED%9A%8C%EC%9D%98%EB%A1%9D%2011%EC%9B%94.md"),
            "{url}"
        );
        let token = url.split('/').rev().nth(1).expect("token");
        let copy = base.join("share").join(token).join("회의록 11월.md");
        assert!(copy.is_file());
        assert_eq!(
            std::fs::metadata(&copy).expect("meta").permissions().mode() & 0o777,
            0o644
        );
        assert_eq!(
            std::fs::metadata(&shares.index)
                .expect("meta")
                .permissions()
                .mode()
                & 0o777,
            0o600
        );
        assert_eq!(result["days"], 3);

        let code = |path: &Path, days| {
            shares
                .share_file(path.to_str().expect("utf8"), days)
                .expect_err("refused")
                .code()
                .to_string()
        };
        assert_eq!(code(&secret, 3), "not_shareable");
        let link = base.join("outbox").join("link.md");
        std::os::unix::fs::symlink(&secret, &link).expect("symlink");
        assert_eq!(code(&link, 3), "not_shareable");
        assert_eq!(code(&base.join("outbox"), 3), "not_shareable");
        assert_eq!(code(&ok_file, 0), "invalid_argument");
        assert_eq!(code(&ok_file, 91), "invalid_argument");
        assert_eq!(
            code(&base.join("outbox").join("none.md"), 3),
            "file_not_found"
        );

        let expires = result["expires_at"].as_i64().expect("expiry");
        assert_eq!(shares.purge_expired(expires - 1).expect("purge"), 0);
        assert_eq!(shares.purge_expired(expires + 1).expect("purge"), 1);
        assert!(!base.join("share").join(token).exists());
        assert_eq!(shares.purge_expired(expires + 1).expect("purge"), 0);
        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn hidden_paths_and_missing_url_are_refused() {
        let (base, mut shares) = fixture("hidden");
        std::fs::create_dir_all(base.join("outbox").join(".cache")).expect("mkdir");
        let hidden = base.join("outbox").join(".cache").join("a.md");
        std::fs::write(&hidden, "x").expect("write");
        let error = shares
            .share_file(hidden.to_str().expect("utf8"), 1)
            .expect_err("hidden");
        assert_eq!(error.details.get("reason"), Some(&json!("hidden path")));
        let visible = base.join("outbox").join("a.md");
        std::fs::write(&visible, "x").expect("write");
        shares.share_url = None;
        assert_eq!(
            shares
                .share_file(visible.to_str().expect("utf8"), 1)
                .expect_err("no url")
                .code(),
            "share_url_not_configured"
        );
        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn names_are_sanitised() {
        assert_eq!(safe_name(Path::new("/a/..hidden")), "hidden");
        assert_eq!(safe_name(Path::new("/a/b\\c\u{1}.md")), "b_c_.md");
        assert_eq!(quote("a b/한.md"), "a%20b/%ED%95%9C.md");
    }
}
