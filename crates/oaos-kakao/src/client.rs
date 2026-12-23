//! Client of the relay. Strict loopback only, bounded I/O, no redirects, proxies or automatic retries.

use serde_json::{Map, Value, json};
use std::time::Duration;

const MAX_RESPONSE: u64 = 2_000_000;

/// A failure reported to the caller as `{"ok": false, "error": {"code": ..., ...}}`.
#[derive(Debug, Clone)]
pub struct RelayError {
    pub details: Map<String, Value>,
}

impl RelayError {
    pub fn new(code: &str) -> Self {
        let mut details = Map::new();
        details.insert("code".to_string(), json!(code));
        RelayError { details }
    }

    #[must_use]
    pub fn with(mut self, name: &str, value: Value) -> Self {
        self.details.insert(name.to_string(), value);
        self
    }

    pub fn code(&self) -> &str {
        self.details
            .get("code")
            .and_then(Value::as_str)
            .unwrap_or("")
    }

    pub fn failure(&self) -> Value {
        json!({"ok": false, "error": self.details})
    }
}

impl std::fmt::Display for RelayError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.code())
    }
}

impl std::error::Error for RelayError {}

pub struct RelayClient {
    base: String,
    key: String,
    agent: ureq::Agent,
}

impl RelayClient {
    /// `base_url` must be `http://127.0.0.1:PORT` with nothing else.
    pub fn new(base_url: &str, key: &str, timeout: Duration) -> Result<Self, String> {
        let port = base_url
            .strip_prefix("http://127.0.0.1")
            .map(|rest| rest.strip_suffix('/').unwrap_or(rest))
            .and_then(|rest| match rest {
                "" => Some(80),
                _ => rest.strip_prefix(':')?.parse::<u16>().ok(),
            })
            .ok_or("relay URL must be http://127.0.0.1:PORT")?;
        let agent = ureq::Agent::config_builder()
            .timeout_global(Some(timeout))
            .max_redirects(0)
            .proxy(None)
            .http_status_as_error(false)
            .build()
            .new_agent();
        Ok(RelayClient {
            base: format!("http://127.0.0.1:{port}"),
            key: key.to_string(),
            agent,
        })
    }

    pub fn get(&self, path: &str) -> Result<Map<String, Value>, RelayError> {
        self.request("GET", path, None)
    }

    pub fn post(&self, path: &str, payload: &Value) -> Result<Map<String, Value>, RelayError> {
        self.request("POST", path, Some(payload))
    }

    fn request(
        &self,
        method: &str,
        path: &str,
        payload: Option<&Value>,
    ) -> Result<Map<String, Value>, RelayError> {
        if self.key.is_empty() {
            return Err(RelayError::new("relay_key_missing"));
        }
        let unavailable = || {
            RelayError::new("relay_unavailable").with(
                "outcome",
                json!(if method == "POST" {
                    "unknown"
                } else {
                    "read_failed"
                }),
            )
        };
        let url = format!("{}{path}", self.base);
        let auth = format!("Bearer {}", self.key);
        let sent = match payload {
            Some(body) => self
                .agent
                .post(&url)
                .header("Authorization", &auth)
                .header("Accept", "application/json")
                .header("Content-Type", "application/json")
                .send(body.to_string().as_bytes()),
            None => self
                .agent
                .get(&url)
                .header("Authorization", &auth)
                .header("Accept", "application/json")
                .call(),
        };
        let mut response = sent.map_err(|_| unavailable())?;
        let status = response.status().as_u16();
        if !(200..300).contains(&status) {
            return Err(RelayError::new("relay_http_error")
                .with("http_status", json!(status))
                .with("path", json!(path.split('?').next().unwrap_or(path))));
        }
        let raw = response
            .body_mut()
            .with_config()
            .limit(MAX_RESPONSE + 1)
            .read_to_vec()
            .map_err(|e| match e {
                ureq::Error::BodyExceedsLimit(_) => RelayError::new("relay_response_too_large"),
                _ => unavailable(),
            })?;
        if raw.len() as u64 > MAX_RESPONSE {
            return Err(RelayError::new("relay_response_too_large"));
        }
        match serde_json::from_slice(&raw) {
            Ok(Value::Object(map)) => Ok(map),
            Ok(_) => Err(RelayError::new("relay_schema_error")),
            Err(_) => Err(RelayError::new("relay_invalid_json")),
        }
    }
}

/// `application/x-www-form-urlencoded` query from pairs (like `urllib.parse.urlencode`).
pub fn query(pairs: &[(&str, String)]) -> String {
    let mut out = form_urlencoded::Serializer::new(String::new());
    for (name, value) in pairs {
        out.append_pair(name, value);
    }
    out.finish()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_plain_loopback_urls_are_accepted() {
        let t = Duration::from_secs(1);
        for ok in [
            "http://127.0.0.1:18773",
            "http://127.0.0.1:18773/",
            "http://127.0.0.1",
        ] {
            assert!(RelayClient::new(ok, "k", t).is_ok(), "{ok}");
        }
        for bad in [
            "https://127.0.0.1:18773",
            "http://localhost:18773",
            "http://127.0.0.1:18773/api",
            "http://user@127.0.0.1:18773",
            "http://127.0.0.1.evil.example:80",
            "http://127.0.0.1:18773?x=1",
            "http://127.0.0.1:99999",
            "http://10.0.0.1:18773",
        ] {
            assert!(RelayClient::new(bad, "k", t).is_err(), "{bad}");
        }
    }

    #[test]
    fn missing_key_fails_before_any_request() {
        let client =
            RelayClient::new("http://127.0.0.1:1", "", Duration::from_secs(1)).expect("valid url");
        assert_eq!(
            client.get("/api/kakao/status").expect_err("no key").code(),
            "relay_key_missing"
        );
    }

    #[test]
    fn unreachable_relay_reports_the_outcome() {
        let client = RelayClient::new("http://127.0.0.1:1", "k", Duration::from_millis(300))
            .expect("valid url");
        let read = client.get("/api/kakao/status").expect_err("unreachable");
        assert_eq!(
            read.failure(),
            json!({"ok": false, "error": {"code": "relay_unavailable", "outcome": "read_failed"}})
        );
        let write = client
            .post("/api/kakao/reply", &json!({}))
            .expect_err("unreachable");
        assert_eq!(write.details.get("outcome"), Some(&json!("unknown")));
    }

    #[test]
    fn query_encoding() {
        assert_eq!(
            query(&[("q", "회의 3시".to_string()), ("limit", "5".to_string())]),
            "q=%ED%9A%8C%EC%9D%98+3%EC%8B%9C&limit=5"
        );
    }
}
