//! Non-secret settings from the unit environment; secrets are read from the Hermes `.env`
//! on every use (P-05).

use std::collections::HashMap;
use std::path::PathBuf;

use crate::env::read_env;

pub const NOTIFY_RETRY: i64 = 600;

#[derive(Debug, Clone)]
pub struct Config {
    pub env_file: PathBuf,
    pub db_path: PathBuf,
    pub port: u16,
    pub callback_url: String,
    pub chat_url: String,
    pub note_url: String,
    pub mm_api: String,
    pub outline_api: String,
    pub sync_seconds: u64,
    pub retention_days: i64,
    pub ip_limit: i64,
    pub email_limit: i64,
    pub notify_retry: i64,
    pub smtp_port: u16,
    pub smtp_plain: bool,
    pub restart_cmd: Vec<String>,
}

#[derive(Debug)]
pub struct ConfigError(pub String);

fn number<T: std::str::FromStr>(
    environ: &HashMap<String, String>,
    key: &str,
    default: T,
) -> Result<T, ConfigError> {
    match environ.get(key).map(String::as_str) {
        None | Some("") => Ok(default),
        Some(raw) => raw
            .trim()
            .parse()
            .map_err(|_| ConfigError(format!("{key} is not a number"))),
    }
}

fn trimmed_url(environ: &HashMap<String, String>, key: &str, default: &str) -> String {
    let value = environ.get(key).map_or("", String::as_str);
    let value = if value.is_empty() { default } else { value };
    value.trim_end_matches('/').to_owned()
}

impl Config {
    pub fn from_environ(environ: &HashMap<String, String>) -> Result<Self, ConfigError> {
        let get = |key: &str| environ.get(key).filter(|v| !v.is_empty()).cloned();
        let home = environ.get("HOME").cloned().unwrap_or_default();
        let portal_home =
            PathBuf::from(get("OAOS_PORTAL_HOME").unwrap_or_else(|| format!("{home}/oaos/portal")));
        let hermes_home =
            PathBuf::from(get("HERMES_HOME").unwrap_or_else(|| format!("{home}/.hermes")));
        let test_mode = environ.get("OAOS_TEST_MODE").map(String::as_str) == Some("1");
        let public_url = trimmed_url(environ, "OAOS_PORTAL_PUBLIC_URL", "");
        let callback_url = trimmed_url(environ, "OAOS_PORTAL_CALLBACK_URL", &public_url);
        let restart_cmd = match get("OAOS_PORTAL_RESTART_CMD") {
            Some(cmd) if test_mode => cmd.split_whitespace().map(str::to_owned).collect(),
            _ => ["hermes", "gateway", "restart"].map(str::to_owned).to_vec(),
        };
        Ok(Self {
            db_path: portal_home.join("portal.db"),
            env_file: hermes_home.join(".env"),
            port: number(environ, "OAOS_PORTAL_PORT", 8790)?,
            callback_url,
            chat_url: trimmed_url(environ, "OAOS_PORTAL_CHAT_URL", ""),
            note_url: trimmed_url(environ, "OAOS_PORTAL_NOTE_URL", ""),
            mm_api: trimmed_url(environ, "OAOS_MATTERMOST_API", "http://127.0.0.1:8065"),
            outline_api: trimmed_url(environ, "OAOS_OUTLINE_API", "http://127.0.0.1:3000"),
            sync_seconds: number(environ, "OAOS_PORTAL_SYNC_SECONDS", 60u64)?.max(5),
            retention_days: number(environ, "OAOS_PORTAL_RETENTION_DAYS", 30i64)?.max(1),
            ip_limit: number(environ, "OAOS_PORTAL_IP_LIMIT", 5)?,
            email_limit: number(environ, "OAOS_PORTAL_EMAIL_LIMIT", 3)?,
            notify_retry: number(environ, "OAOS_PORTAL_NOTIFY_RETRY_SECONDS", NOTIFY_RETRY)?.max(0),
            smtp_port: if test_mode {
                number(environ, "OAOS_PORTAL_SMTP_PORT", 587)?
            } else {
                587
            },
            smtp_plain: test_mode
                && environ.get("OAOS_PORTAL_SMTP_PLAIN").map(String::as_str) == Some("1"),
            restart_cmd,
        })
    }

    /// Current Hermes `.env` values (read on every call).
    pub fn env(&self) -> HashMap<String, String> {
        read_env(&self.env_file)
    }

    pub fn env_value(&self, key: &str) -> String {
        self.env().remove(key).unwrap_or_default()
    }

    /// P-20: `OAOS_PORTAL_APPLY=off|0|false|no` in the Hermes `.env` (or the unit
    /// environment) closes applications.
    pub fn apply_open(&self) -> bool {
        let value = self
            .env()
            .remove("OAOS_PORTAL_APPLY")
            .or_else(|| std::env::var("OAOS_PORTAL_APPLY").ok())
            .unwrap_or_else(|| "on".to_owned());
        !matches!(
            value.trim().to_lowercase().as_str(),
            "off" | "0" | "false" | "no"
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn environ(pairs: &[(&str, &str)]) -> HashMap<String, String> {
        pairs
            .iter()
            .map(|(k, v)| ((*k).to_owned(), (*v).to_owned()))
            .collect()
    }

    #[test]
    fn defaults() {
        let config = Config::from_environ(&environ(&[("HOME", "/h")])).expect("config");
        assert_eq!(config.port, 8790);
        assert_eq!(config.db_path, PathBuf::from("/h/oaos/portal/portal.db"));
        assert_eq!(config.env_file, PathBuf::from("/h/.hermes/.env"));
        assert_eq!(config.mm_api, "http://127.0.0.1:8065");
        assert_eq!(config.sync_seconds, 60);
        assert_eq!(config.smtp_port, 587);
        assert!(!config.smtp_plain);
        assert_eq!(config.restart_cmd, ["hermes", "gateway", "restart"]);
    }

    #[test]
    fn test_overrides_need_test_mode() {
        let pairs = [
            ("HOME", "/h"),
            ("OAOS_PORTAL_SMTP_PORT", "2525"),
            ("OAOS_PORTAL_SMTP_PLAIN", "1"),
            ("OAOS_PORTAL_RESTART_CMD", "touch /tmp/x"),
            ("OAOS_PORTAL_SYNC_SECONDS", "1"),
            ("OAOS_PORTAL_PUBLIC_URL", "https://p.example/"),
        ];
        let config = Config::from_environ(&environ(&pairs)).expect("config");
        assert_eq!(config.smtp_port, 587);
        assert!(!config.smtp_plain);
        assert_eq!(config.restart_cmd[0], "hermes");
        assert_eq!(config.sync_seconds, 5);
        assert_eq!(config.callback_url, "https://p.example");
        let mut with_test = pairs.to_vec();
        with_test.push(("OAOS_TEST_MODE", "1"));
        let config = Config::from_environ(&environ(&with_test)).expect("config");
        assert_eq!(config.smtp_port, 2525);
        assert!(config.smtp_plain);
        assert_eq!(config.restart_cmd, ["touch", "/tmp/x"]);
    }

    #[test]
    fn bad_number_is_an_error() {
        assert!(Config::from_environ(&environ(&[("OAOS_PORTAL_PORT", "x")])).is_err());
    }
}
