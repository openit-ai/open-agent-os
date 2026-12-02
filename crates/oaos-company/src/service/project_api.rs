// SPDX-License-Identifier: BUSL-1.1
// Company edition: see LICENSE-COMPANY at the repository root.
//! Project API client for the G10 administrator check and DM delivery
//! (`editions/company/app/project_api.py`, docs/spec/company-service.md §5).
//!
//! The token never leaves this module except in the `Authorization` header, and errors carry
//! no response text.

use std::collections::{HashMap, HashSet};
use std::fmt;
use std::sync::{Arc, OnceLock};
use std::time::Duration;

use percent_encoding::{AsciiSet, NON_ALPHANUMERIC, utf8_percent_encode};

use super::pyjson::{self, Value};

const TIMEOUT: Duration = Duration::from_secs(8);
const MAX_RESPONSE: u64 = 1024 * 1024;

/// `urllib.parse.quote(value, safe="")`.
const PATH_SEGMENT: &AsciiSet = &NON_ALPHANUMERIC
    .remove(b'-')
    .remove(b'.')
    .remove(b'_')
    .remove(b'~');

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ProjectError {
    /// `ProjectAPIError`: not configured, unreachable, HTTP error, bad response.
    Api,
    /// `ProjectUserUnknown` (HTTP 404, id mismatch, deleted account).
    Unknown,
    /// `ProjectUserNotAdmin`.
    NotAdmin,
}

struct Token(String);

impl fmt::Debug for Token {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("Token(***)")
    }
}

pub struct ProjectApi {
    base_url: String,
    token: Token,
    bot_user_id: String,
    admin_roles: HashSet<String>,
}

/// `_validate_base_url`: HTTPS with a host, or plain HTTP to 127.0.0.1/localhost.
fn validate_base_url(value: &str) -> Result<String, ProjectError> {
    let split = super::util::urlsplit(value);
    let scheme = split.scheme.to_ascii_lowercase();
    let host = super::util::hostname(value);
    if (scheme == "https" && !split.netloc.is_empty())
        || (scheme == "http" && matches!(host.as_str(), "127.0.0.1" | "localhost"))
    {
        return Ok(value.trim_end_matches('/').to_owned());
    }
    Err(ProjectError::Api)
}

fn agent() -> &'static ureq::Agent {
    static AGENT: OnceLock<ureq::Agent> = OnceLock::new();
    AGENT.get_or_init(|| {
        // The system CA store (Python urllib uses OpenSSL's default paths; SSL_CERT_FILE and
        // SSL_CERT_DIR apply to both).
        let loaded = rustls_native_certs::load_native_certs();
        let certs: Vec<ureq::tls::Certificate<'static>> = loaded
            .certs
            .iter()
            .map(|c| ureq::tls::Certificate::from_der(c.as_ref()).to_owned())
            .collect();
        let tls = ureq::tls::TlsConfig::builder()
            .provider(ureq::tls::TlsProvider::Rustls)
            .root_certs(ureq::tls::RootCerts::Specific(Arc::new(certs)))
            .unversioned_rustls_crypto_provider(Arc::new(rustls::crypto::ring::default_provider()))
            .build();
        ureq::Agent::config_builder()
            .timeout_global(Some(TIMEOUT))
            .http_status_as_error(false)
            // A redirect would carry the bearer token elsewhere; it is an error instead
            // (Python urllib follows redirects with the header, docs/spec D-S7).
            .max_redirects(0)
            .tls_config(tls)
            .build()
            .into()
    })
}

impl ProjectApi {
    /// `ProjectAPI.from_environment()`.
    pub fn from_env(env: &HashMap<String, String>) -> Result<ProjectApi, ProjectError> {
        let get = |name: &str| env.get(name).cloned().unwrap_or_default();
        let base_url = get("OAOS_COMPANY_PROJECT_API_URL");
        let token = get("OAOS_COMPANY_PROJECT_API_TOKEN");
        let bot_user_id = get("OAOS_COMPANY_PROJECT_BOT_USER_ID");
        if base_url.is_empty() || token.is_empty() || bot_user_id.is_empty() {
            return Err(ProjectError::Api);
        }
        let base_url = validate_base_url(&base_url)?;
        if token.contains(['\r', '\n']) {
            return Err(ProjectError::Api);
        }
        if bot_user_id.contains(['\r', '\n', ' ', '/']) {
            return Err(ProjectError::Api);
        }
        let roles = env
            .get("OAOS_COMPANY_PROJECT_ADMIN_ROLES")
            .filter(|r| !r.is_empty())
            .map_or("system_admin", String::as_str);
        Ok(ProjectApi {
            base_url,
            token: Token(token),
            bot_user_id,
            admin_roles: roles.split_whitespace().map(str::to_owned).collect(),
        })
    }

    fn request(
        &self,
        method: &str,
        path: &str,
        payload: Option<&Value>,
    ) -> Result<Value, ProjectError> {
        let url = format!("{}{}", self.base_url, path);
        let authorization = format!("Bearer {}", self.token.0);
        let response = match payload {
            None => agent()
                .get(&url)
                .header("Authorization", &authorization)
                .header("Accept", "application/json")
                .call(),
            Some(value) => {
                let body = pyjson::dumps(value, true, false);
                let request = match method {
                    "POST" => agent().post(&url),
                    _ => agent().put(&url),
                };
                request
                    .header("Authorization", &authorization)
                    .header("Accept", "application/json")
                    .header("Content-Type", "application/json")
                    .send(body.as_bytes())
            }
        };
        let mut response = response.map_err(|_| ProjectError::Api)?;
        let status = response.status().as_u16();
        if status == 404 {
            return Err(ProjectError::Unknown);
        }
        if !(200..300).contains(&status) {
            return Err(ProjectError::Api);
        }
        let raw = response
            .body_mut()
            .with_config()
            .limit(MAX_RESPONSE)
            .read_to_vec()
            .map_err(|_| ProjectError::Api)?;
        if raw.is_empty() {
            return Ok(Value::Dict(Vec::new()));
        }
        let text = std::str::from_utf8(&raw).map_err(|_| ProjectError::Api)?;
        pyjson::loads(text).ok_or(ProjectError::Api)
    }

    fn get_user(&self, project_user_id: &str) -> Result<Value, ProjectError> {
        if project_user_id.is_empty() || project_user_id.contains(['\r', '\n', '/']) {
            return Err(ProjectError::Unknown);
        }
        let path = format!(
            "/users/{}",
            utf8_percent_encode(project_user_id, PATH_SEGMENT)
        );
        let user = self.request("GET", &path, None)?;
        if !matches!(user, Value::Dict(_))
            || user.get("id").and_then(Value::as_str) != Some(project_user_id)
        {
            return Err(ProjectError::Unknown);
        }
        if user.get("delete_at").is_some_and(Value::truthy) {
            return Err(ProjectError::Unknown);
        }
        Ok(user)
    }

    fn is_admin(&self, user: &Value) -> bool {
        // A non-string `roles` makes Python raise AttributeError (no response); here it is
        // simply not an administrator.
        let roles = user.get("roles").and_then(Value::as_str).unwrap_or("");
        roles
            .split_whitespace()
            .any(|r| self.admin_roles.contains(r))
    }

    pub fn require_admin(&self, project_user_id: &str) -> Result<(), ProjectError> {
        let user = self.get_user(project_user_id)?;
        if !self.is_admin(&user) {
            return Err(ProjectError::NotAdmin);
        }
        Ok(())
    }

    pub fn require_member(&self, project_user_id: &str) -> Result<(), ProjectError> {
        self.get_user(project_user_id).map(|_| ())
    }

    pub fn send_direct_message(
        &self,
        project_user_id: &str,
        message: &str,
    ) -> Result<(), ProjectError> {
        if message.is_empty() || message.contains(['\r', '\n', '\0']) {
            return Err(ProjectError::Api);
        }
        let members = Value::List(vec![
            Value::Str(self.bot_user_id.clone()),
            Value::Str(project_user_id.to_owned()),
        ]);
        let channel = self.request("POST", "/channels/direct", Some(&members))?;
        let channel_id = channel
            .get("id")
            .cloned()
            .unwrap_or(Value::Str(String::new()));
        if !channel_id.truthy() {
            return Err(ProjectError::Api);
        }
        let post = Value::Dict(vec![
            ("channel_id".to_owned(), channel_id),
            ("message".to_owned(), Value::Str(message.to_owned())),
        ]);
        self.request("POST", "/posts", Some(&post))?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn env(pairs: &[(&str, &str)]) -> HashMap<String, String> {
        pairs
            .iter()
            .map(|(k, v)| ((*k).to_owned(), (*v).to_owned()))
            .collect()
    }

    #[test]
    fn base_url_rules() {
        assert_eq!(
            validate_base_url("https://chat.example/api/v4/").as_deref(),
            Ok("https://chat.example/api/v4")
        );
        assert!(validate_base_url("http://127.0.0.1:8065").is_ok());
        assert!(validate_base_url("http://LOCALHOST").is_ok());
        assert!(validate_base_url("http://chat.example").is_err());
        assert!(validate_base_url("https://").is_err());
        assert!(validate_base_url("ftp://x").is_err());
    }

    #[test]
    fn configuration_is_required() {
        let ok = [
            ("OAOS_COMPANY_PROJECT_API_URL", "http://127.0.0.1:1"),
            ("OAOS_COMPANY_PROJECT_API_TOKEN", "token-123456"),
            ("OAOS_COMPANY_PROJECT_BOT_USER_ID", "bot"),
        ];
        assert!(ProjectApi::from_env(&env(&ok)).is_ok());
        assert_eq!(
            ProjectApi::from_env(&env(&ok[..2])).err(),
            Some(ProjectError::Api)
        );
        let mut bad = ok.to_vec();
        bad[2] = ("OAOS_COMPANY_PROJECT_BOT_USER_ID", "a b");
        assert_eq!(
            ProjectApi::from_env(&env(&bad)).err(),
            Some(ProjectError::Api)
        );
        let api = ProjectApi::from_env(&env(&ok)).expect("api");
        assert!(api.admin_roles.contains("system_admin"));
        assert!(!format!("{:?}", api.token).contains("token-123456"));
    }

    #[test]
    fn unreachable_api_is_an_api_error() {
        let api = ProjectApi::from_env(&env(&[
            ("OAOS_COMPANY_PROJECT_API_URL", "http://127.0.0.1:1"),
            ("OAOS_COMPANY_PROJECT_API_TOKEN", "token-123456"),
            ("OAOS_COMPANY_PROJECT_BOT_USER_ID", "bot"),
        ]))
        .expect("api");
        assert_eq!(api.require_admin("someone"), Err(ProjectError::Api));
        assert_eq!(api.require_member("a/b"), Err(ProjectError::Unknown));
        assert_eq!(api.send_direct_message("x", "a\nb"), Err(ProjectError::Api));
    }
}
