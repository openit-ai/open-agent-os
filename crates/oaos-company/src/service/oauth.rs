// SPDX-License-Identifier: BUSL-1.1
// Company edition: see LICENSE-COMPANY at the repository root.
//! Member OAuth delegation for G11 (ADR 0001 §3.7, R5; docs/spec/company-service.md §14.1):
//! `GET /company/oauth/start?provider=` and `GET /company/oauth/callback` on the console.
//!
//! * Only a logged-in console member starts a consent, for themselves, for the organization's
//!   selected suite (`google_workspace` or `microsoft_365`) with an active app.
//! * The state is `<nonce>.<expiry>.<provider>.<HMAC>`: HMAC-SHA256 with the console secret over
//!   the nonce, expiry (at most 10 minutes), provider and the SHA-256 of the session token.
//!   PostgreSQL keeps the SHA-256 of the nonce bound to the session and consumes it once
//!   (`runtime_oauth_begin|consume`, migration 028). PKCE S256 with a verifier derived from the
//!   nonce (HMAC), so nothing else is stored.
//! * The callback exchanges the code at the provider, calls the provider's user info with the
//!   new access token (the real round trip), checks the Google Workspace domain (`hd`), seals
//!   `{access_token, refresh_token, expires_at, scope, token_type}` with the current Vault key
//!   bound to (organization, member, provider, `oauth_delegation`), stores it as the member's own
//!   C05 row, binds the C13/C14 delegation and writes `integration/external_roundtrip`.
//! * Provider endpoints default to the public Google and Microsoft endpoints; an override must
//!   be `https://` or loopback `http://` (local fake providers in the smoke).
//!
//! No token, code or client secret is logged, printed or put in a page.

use std::collections::HashMap;
use std::sync::{Arc, OnceLock};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use base64::Engine as _;
use serde_json::{Value, json};

use super::db::{Db, Row};
use super::util::{ct_eq, hex, hmac_hex, sha256_hex, token_urlsafe};

pub const START_PATH: &str = "/company/oauth/start";
pub const CALLBACK_PATH: &str = "/company/oauth/callback";
pub const STATE_TTL: i64 = 600;
const TIMEOUT: Duration = Duration::from_secs(15);
const MAX_RESPONSE: u64 = 256 * 1024;
pub const PURPOSE: &str = "oauth_delegation";

/// One suite's OAuth endpoints and client.
#[derive(Debug, Clone)]
pub struct ProviderConf {
    pub id: &'static str,
    pub code: &'static str,
    pub client_id: String,
    pub client_secret: String,
    pub authorize_url: String,
    pub token_url: String,
    pub userinfo_url: String,
}

/// An endpoint URL: `https://host/…` or loopback `http://` only.
pub fn endpoint_ok(url: &str) -> bool {
    if url.is_empty() || url.contains(['\r', '\n', ' ', '#']) {
        return false;
    }
    let split = super::util::urlsplit(url);
    let host = super::util::hostname(url);
    match split.scheme {
        "https" => !host.is_empty(),
        "http" => matches!(host.as_str(), "127.0.0.1" | "localhost" | "::1"),
        _ => false,
    }
}

fn env_or(env: &HashMap<String, String>, name: &str, default: String) -> String {
    env.get(name)
        .map(|v| v.trim().to_owned())
        .filter(|v| !v.is_empty())
        .unwrap_or(default)
}

/// The suite configuration from the Company EnvironmentFile (C13/C14 keys).
pub fn provider_conf(
    env: &HashMap<String, String>,
    provider: &str,
    tenant: &str,
) -> Option<ProviderConf> {
    let (id, code, key, defaults) = match provider {
        "google_workspace" => (
            "google_workspace",
            "g",
            "GOOGLE_WORKSPACE",
            [
                "https://accounts.google.com/o/oauth2/v2/auth".to_owned(),
                "https://oauth2.googleapis.com/token".to_owned(),
                "https://openidconnect.googleapis.com/v1/userinfo".to_owned(),
            ],
        ),
        "microsoft_365" => {
            if tenant.is_empty()
                || !tenant
                    .chars()
                    .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '.')
            {
                return None;
            }
            (
                "microsoft_365",
                "m",
                "MICROSOFT_365",
                [
                    format!("https://login.microsoftonline.com/{tenant}/oauth2/v2.0/authorize"),
                    format!("https://login.microsoftonline.com/{tenant}/oauth2/v2.0/token"),
                    "https://graph.microsoft.com/v1.0/me".to_owned(),
                ],
            )
        }
        _ => return None,
    };
    let [authorize, token, userinfo] = defaults;
    let conf = ProviderConf {
        id,
        code,
        client_id: env_or(env, &format!("{key}_CLIENT_ID"), String::new()),
        client_secret: env_or(env, &format!("{key}_CLIENT_SECRET"), String::new()),
        authorize_url: env_or(
            env,
            &format!("OAOS_COMPANY_OAUTH_{key}_AUTHORIZE_URL"),
            authorize,
        ),
        token_url: env_or(env, &format!("OAOS_COMPANY_OAUTH_{key}_TOKEN_URL"), token),
        userinfo_url: env_or(
            env,
            &format!("OAOS_COMPANY_OAUTH_{key}_USERINFO_URL"),
            userinfo,
        ),
    };
    let ok = !conf.client_id.is_empty()
        && !conf.client_secret.is_empty()
        && !conf.client_id.contains(['\r', '\n'])
        && !conf.client_secret.contains(['\r', '\n'])
        && endpoint_ok(&conf.authorize_url)
        && endpoint_ok(&conf.token_url)
        && endpoint_ok(&conf.userinfo_url);
    ok.then_some(conf)
}

pub fn provider_of_code(code: &str) -> Option<&'static str> {
    match code {
        "g" => Some("google_workspace"),
        "m" => Some("microsoft_365"),
        _ => None,
    }
}

/// Scopes requested at consent: the app's read-only scopes plus what the round trip needs.
pub fn consent_scopes(provider: &str, app_scopes: &[String]) -> Vec<String> {
    let extra: &[&str] = match provider {
        "google_workspace" => &["openid", "email"],
        _ => &["offline_access", "User.Read"],
    };
    let mut scopes: Vec<String> = app_scopes.to_vec();
    for scope in extra {
        if !scopes.iter().any(|s| s == scope) {
            scopes.push((*scope).to_owned());
        }
    }
    scopes
}

pub fn now() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| i64::try_from(d.as_secs()).unwrap_or(i64::MAX))
        .unwrap_or(0)
}

fn mac(secret: &[u8], nonce: &str, expiry: i64, provider_code: &str, session_hash: &str) -> String {
    hmac_hex(
        secret,
        format!("oauth-state|{nonce}|{expiry}|{provider_code}|{session_hash}").as_bytes(),
    )
}

/// `<nonce>.<expiry>.<provider>.<mac>`
pub fn make_state(
    secret: &[u8],
    nonce: &str,
    expiry: i64,
    provider_code: &str,
    session_hash: &str,
) -> String {
    format!(
        "{nonce}.{expiry}.{provider_code}.{}",
        mac(secret, nonce, expiry, provider_code, session_hash)
    )
}

/// The nonce and provider of a state signed for this session and still within its 10 minutes.
pub fn check_state(
    secret: &[u8],
    state: &str,
    session_hash: &str,
    now: i64,
) -> Result<(String, &'static str), &'static str> {
    let parts: Vec<&str> = state.split('.').collect();
    let [nonce, expiry, code, given] = parts.as_slice() else {
        return Err("state_format");
    };
    if nonce.len() != 43
        || !nonce
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
    {
        return Err("state_format");
    }
    let provider = provider_of_code(code).ok_or("state_format")?;
    let expiry: i64 = expiry.parse().map_err(|_| "state_format")?;
    if !ct_eq(&mac(secret, nonce, expiry, code, session_hash), given) {
        return Err("state_signature");
    }
    if expiry <= now || expiry > now + STATE_TTL {
        return Err("state_expired");
    }
    Ok(((*nonce).to_owned(), provider))
}

/// PKCE verifier (43 characters) derived from the nonce, and its S256 challenge.
pub fn pkce(secret: &[u8], nonce: &str) -> (String, String) {
    use sha2::Digest as _;
    let raw = hmac_raw(secret, format!("oauth-pkce|{nonce}").as_bytes());
    let engine = base64::engine::general_purpose::URL_SAFE_NO_PAD;
    let verifier = engine.encode(raw);
    let challenge = engine.encode(sha2::Sha256::digest(verifier.as_bytes()));
    (verifier, challenge)
}

fn hmac_raw(key: &[u8], message: &[u8]) -> Vec<u8> {
    use hmac::{KeyInit as _, Mac as _};
    let Ok(mut mac) = <hmac::Hmac<sha2::Sha256>>::new_from_slice(key) else {
        return Vec::new();
    };
    mac.update(message);
    mac.finalize().into_bytes().to_vec()
}

fn agent() -> &'static ureq::Agent {
    static AGENT: OnceLock<ureq::Agent> = OnceLock::new();
    AGENT.get_or_init(|| {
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
            .max_redirects(0)
            .tls_config(tls)
            .build()
            .into()
    })
}

fn read_json(response: Result<ureq::http::Response<ureq::Body>, ureq::Error>) -> Option<Value> {
    let mut response = response.ok()?;
    if !(200..300).contains(&response.status().as_u16()) {
        return None;
    }
    let raw = response
        .body_mut()
        .with_config()
        .limit(MAX_RESPONSE)
        .read_to_vec()
        .ok()?;
    serde_json::from_slice(&raw).ok()
}

/// A token answer reduced to what the Vault keeps.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TokenSet {
    pub access_token: String,
    pub refresh_token: Option<String>,
    pub expires_at: i64,
    pub scope: String,
    pub token_type: String,
}

impl TokenSet {
    pub fn from_answer(answer: &Value, now: i64, previous_refresh: Option<&str>) -> Option<Self> {
        let access_token = answer.get("access_token")?.as_str()?.to_owned();
        if access_token.is_empty() || access_token.len() > 8192 {
            return None;
        }
        let expires_in = answer
            .get("expires_in")
            .and_then(|v| v.as_i64().or_else(|| v.as_str()?.parse().ok()))
            .filter(|v| *v > 0)
            .unwrap_or(3600);
        Some(TokenSet {
            access_token,
            refresh_token: answer
                .get("refresh_token")
                .and_then(Value::as_str)
                .map(str::to_owned)
                .or_else(|| previous_refresh.map(str::to_owned)),
            expires_at: now + expires_in.min(86_400),
            scope: answer
                .get("scope")
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_owned(),
            token_type: answer
                .get("token_type")
                .and_then(Value::as_str)
                .unwrap_or("Bearer")
                .to_owned(),
        })
    }

    pub fn plaintext(&self) -> Vec<u8> {
        serde_json::to_vec(&json!({
            "access_token": self.access_token,
            "refresh_token": self.refresh_token,
            "expires_at": self.expires_at,
            "scope": self.scope,
            "token_type": self.token_type,
        }))
        .unwrap_or_default()
    }
}

/// `grant_type=authorization_code` (with the PKCE verifier).
pub fn exchange(
    conf: &ProviderConf,
    code: &str,
    redirect_uri: &str,
    verifier: &str,
) -> Option<TokenSet> {
    let answer = read_json(agent().post(&conf.token_url).send_form([
        ("grant_type", "authorization_code"),
        ("code", code),
        ("redirect_uri", redirect_uri),
        ("client_id", conf.client_id.as_str()),
        ("client_secret", conf.client_secret.as_str()),
        ("code_verifier", verifier),
    ]))?;
    TokenSet::from_answer(&answer, now(), None)
}

/// `grant_type=refresh_token`: a new short-lived access token for the profile sync.
pub fn refresh(conf: &ProviderConf, refresh_token: &str) -> Option<TokenSet> {
    let answer = read_json(agent().post(&conf.token_url).send_form([
        ("grant_type", "refresh_token"),
        ("refresh_token", refresh_token),
        ("client_id", conf.client_id.as_str()),
        ("client_secret", conf.client_secret.as_str()),
    ]))?;
    TokenSet::from_answer(&answer, now(), Some(refresh_token))
}

/// The provider's user info with the new access token: (subject, Google `hd`).
pub fn userinfo(conf: &ProviderConf, access_token: &str) -> Option<(String, Option<String>)> {
    let answer = read_json(
        agent()
            .get(&conf.userinfo_url)
            .header("Authorization", &format!("Bearer {access_token}"))
            .header("Accept", "application/json")
            .call(),
    )?;
    let field = if conf.id == "google_workspace" {
        "sub"
    } else {
        "id"
    };
    let subject = answer.get(field)?.as_str()?.to_owned();
    if subject.is_empty()
        || subject.len() > 128
        || !subject
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.' | b'@'))
    {
        return None;
    }
    let hd = answer.get("hd").and_then(Value::as_str).map(str::to_owned);
    Some((subject, hd))
}

/// The current Vault key and version from the service environment (the EnvironmentFile lines
/// `OAOS_COMPANY_VAULT_KEY_V<n>` / `_CURRENT`).
pub fn vault_key(env: &HashMap<String, String>) -> Option<(i64, crate::vault::Key)> {
    let lines: Vec<String> = env
        .iter()
        .filter(|(k, _)| {
            k.starts_with(crate::vault::KEY_PREFIX) || *k == crate::vault::CURRENT_NAME
        })
        .map(|(k, v)| format!("{k}={v}"))
        .collect();
    let (current, mut keys) = crate::vault::parse_store(&lines).ok()?;
    let current = current.unwrap_or(1);
    keys.remove(&current).map(|key| (current, key))
}

/// Seal a token set for (org, member, provider): (ciphertext hex, nonce hex, key version).
pub fn seal(
    env: &HashMap<String, String>,
    tokens: &TokenSet,
    org: &str,
    member: &str,
    provider: &str,
) -> Option<(String, String, i64)> {
    let (version, key) = vault_key(env)?;
    let (ciphertext, nonce) = crate::vault::seal(
        &tokens.plaintext(),
        &key,
        [org, member, provider, PURPOSE],
        version,
    )
    .ok()?;
    Some((hex(&ciphertext), hex(&nonce), version))
}

fn first(results: Vec<Vec<Row>>) -> Option<Row> {
    results.into_iter().last()?.into_iter().next()
}

fn cell(row: &Row, index: usize) -> String {
    row.get(index).cloned().flatten().unwrap_or_default()
}

/// The member-session statements of the console (migration 020): organization and member.
pub const SESSION_CONTEXT: &str = "SELECT set_config('company.org_id', :'org', false), \
     set_config('company.member_id', :'member', false)";

/// The organization's active app for the provider, read in the member's session:
/// (workspace, tenant, redirect URI, scopes).
pub fn app(
    db: &Db,
    rid: &str,
    org: &str,
    member: &str,
    provider: &str,
) -> Option<(String, String, String, Vec<String>)> {
    let row = first(
        db.run(
            Some(rid),
            &[
                SESSION_CONTEXT,
                "SELECT a.workspace_id, COALESCE(a.tenant_id, ''), COALESCE(a.redirect_uri, ''), \
                 array_to_string(a.scopes, ' ') FROM company.integration_apps a \
                 JOIN company.integration_settings s ON s.org_id = a.org_id AND s.provider = a.provider \
                 WHERE a.org_id = :'org'::uuid AND a.provider = :'provider' AND a.state = 'active' \
                 AND s.state = 'selected' ORDER BY a.configured_at DESC LIMIT 1",
            ],
            &[("org", org), ("member", member), ("provider", provider)],
        )
        .ok()?,
    )?;
    let scopes = cell(&row, 3)
        .split_whitespace()
        .map(str::to_owned)
        .collect();
    Some((cell(&row, 0), cell(&row, 1), cell(&row, 2), scopes))
}

/// Store the sealed token set as the member's own Vault row and bind the delegation, replacing
/// the member's earlier delegation for this provider. Returns the delegation decision.
#[allow(clippy::too_many_arguments)]
pub fn store(
    db: &Db,
    rid: &str,
    org: &str,
    member: &str,
    provider: &str,
    sealed: &(String, String, i64),
    subject: &str,
    workspace: &str,
    scopes: &[String],
) -> Result<String, &'static str> {
    let vars_base = [("org", org), ("member", member), ("provider", provider)];
    db.run(
        Some(rid),
        &[
            SESSION_CONTEXT,
            "SELECT company.revoke_delegation(d.id) FROM company.integration_delegations d \
             WHERE d.org_id = :'org'::uuid AND d.member_id = :'member'::uuid \
             AND d.provider = :'provider' AND d.state = 'active'",
            "SELECT company.revoke_personal_secret(s.id) FROM company.secrets s \
             WHERE s.org_id = :'org'::uuid AND s.owner_id = :'member'::uuid \
             AND s.provider = :'provider' AND s.purpose = 'oauth_delegation' AND s.state = 'active'",
        ],
        &vars_base,
    )
    .map_err(|_| "database")?;
    let version = sealed.2.to_string();
    let row = first(
        db.run(
            Some(rid),
            &[
                SESSION_CONTEXT,
                "SELECT decision, secret_id FROM company.store_personal_secret(:'provider', \
                 'oauth_delegation', decode(:'ct', 'hex'), decode(:'nonce', 'hex'), :'version'::integer)",
            ],
            &[
                ("org", org),
                ("member", member),
                ("provider", provider),
                ("ct", &sealed.0),
                ("nonce", &sealed.1),
                ("version", &version),
            ],
        )
        .map_err(|_| "database")?,
    )
    .ok_or("database")?;
    if cell(&row, 0) != "stored" {
        return Err("vault_refused");
    }
    let secret_id = cell(&row, 1);
    let scope_literal = format!(
        "{{{}}}",
        scopes
            .iter()
            .map(|s| format!("\"{}\"", s.replace(['"', '\\'], "")))
            .collect::<Vec<_>>()
            .join(",")
    );
    let row = first(
        db.run(
            Some(rid),
            &[
                SESSION_CONTEXT,
                "SELECT decision FROM company.bind_delegation(:'provider', :'subject', \
                 :'workspace', :'scopes'::text[], :'secret'::uuid)",
            ],
            &[
                ("org", org),
                ("member", member),
                ("provider", provider),
                ("subject", subject),
                ("workspace", workspace),
                ("scopes", &scope_literal),
                ("secret", &secret_id),
            ],
        )
        .map_err(|_| "database")?,
    )
    .ok_or("database")?;
    let decision = cell(&row, 0);
    if decision != "created" {
        let _ = db.run(
            Some(rid),
            &[
                SESSION_CONTEXT,
                "SELECT company.revoke_personal_secret(:'secret'::uuid)",
            ],
            &[("org", org), ("member", member), ("secret", &secret_id)],
        );
    }
    Ok(decision)
}

/// `integration/<action>` audit in the member's session (no token, subject only as a hash).
#[allow(clippy::too_many_arguments)]
pub fn audit(
    db: &Db,
    rid: &str,
    org: &str,
    member: &str,
    action: &str,
    provider: &str,
    decision: &str,
    reason: &str,
    metadata: &Value,
) {
    let text = serde_json::to_string(metadata).unwrap_or_else(|_| "{}".into());
    let _ = db.run(
        Some(rid),
        &[
            SESSION_CONTEXT,
            "SELECT company.c07_record_audit('integration', :'action', :'provider', :'decision', \
             NULLIF(:'reason', ''), NULL, :'metadata'::jsonb)",
        ],
        &[
            ("org", org),
            ("member", member),
            ("action", action),
            ("provider", provider),
            ("decision", decision),
            ("reason", reason),
            ("metadata", &text),
        ],
    );
}

pub fn subject_hash(subject: &str) -> String {
    sha256_hex(subject)[..16].to_owned()
}

pub fn new_nonce() -> Option<String> {
    token_urlsafe()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn state_is_signed_bound_and_short_lived() {
        let secret = [7u8; 32];
        let session = sha256_hex("session-token");
        let nonce = "a".repeat(43);
        let now = 1_000_000;
        let state = make_state(&secret, &nonce, now + 600, "g", &session);
        assert_eq!(
            check_state(&secret, &state, &session, now),
            Ok((nonce.clone(), "google_workspace"))
        );
        assert_eq!(
            check_state(&secret, &state, &sha256_hex("other"), now),
            Err("state_signature")
        );
        assert_eq!(
            check_state(&[8u8; 32], &state, &session, now),
            Err("state_signature")
        );
        assert_eq!(
            check_state(&secret, &state, &session, now + 600),
            Err("state_expired")
        );
        let long = make_state(&secret, &nonce, now + 601, "g", &session);
        assert_eq!(
            check_state(&secret, &long, &session, now),
            Err("state_expired")
        );
        let swapped = state.replacen(".g.", ".m.", 1);
        assert_eq!(
            check_state(&secret, &swapped, &session, now),
            Err("state_signature")
        );
        for bad in [
            "",
            "a.b.c",
            "x.1.g.y",
            &format!("{nonce}.x.g.y"),
            &format!("{nonce}.1.z.y"),
        ] {
            assert_eq!(
                check_state(&secret, bad, &session, now),
                Err("state_format"),
                "{bad}"
            );
        }
    }

    #[test]
    fn pkce_is_rfc7636_s256() {
        let (verifier, challenge) = pkce(&[1u8; 32], &"n".repeat(43));
        assert_eq!(verifier.len(), 43);
        assert_eq!(challenge.len(), 43);
        assert_ne!(verifier, challenge);
        assert_eq!(pkce(&[1u8; 32], &"n".repeat(43)).0, verifier);
    }

    #[test]
    fn endpoints_and_conf() {
        assert!(endpoint_ok("https://oauth2.googleapis.com/token"));
        assert!(endpoint_ok("http://127.0.0.1:9000/token"));
        assert!(!endpoint_ok("http://evil.example/token"));
        assert!(!endpoint_ok("ftp://x/y"));
        let env = HashMap::from([
            ("GOOGLE_WORKSPACE_CLIENT_ID".to_owned(), "id".to_owned()),
            (
                "GOOGLE_WORKSPACE_CLIENT_SECRET".to_owned(),
                "secret".to_owned(),
            ),
        ]);
        let conf = provider_conf(&env, "google_workspace", "");
        assert!(conf.is_some_and(|c| c.token_url == "https://oauth2.googleapis.com/token"));
        assert!(provider_conf(&env, "microsoft_365", "contoso").is_none());
        assert!(provider_conf(&HashMap::new(), "google_workspace", "").is_none());
        let mut env = env;
        env.insert(
            "OAOS_COMPANY_OAUTH_GOOGLE_WORKSPACE_TOKEN_URL".into(),
            "http://10.1.1.1/t".into(),
        );
        assert!(provider_conf(&env, "google_workspace", "").is_none());
        assert_eq!(
            consent_scopes(
                "google_workspace",
                &["https://www.googleapis.com/auth/gmail.readonly".into()]
            ),
            vec![
                "https://www.googleapis.com/auth/gmail.readonly",
                "openid",
                "email"
            ]
        );
    }

    #[test]
    fn token_sets_keep_refresh_and_bound_expiry() {
        let set = TokenSet::from_answer(
            &json!({"access_token": "a", "expires_in": 3599, "refresh_token": "r", "scope": "s"}),
            100,
            None,
        );
        assert_eq!(
            set.as_ref()
                .map(|s| (s.expires_at, s.refresh_token.clone())),
            Some((3699, Some("r".into())))
        );
        let renewed = TokenSet::from_answer(
            &json!({"access_token": "b", "expires_in": "60"}),
            100,
            Some("r"),
        );
        assert_eq!(
            renewed.map(|s| (s.expires_at, s.refresh_token)),
            Some((160, Some("r".into())))
        );
        assert!(TokenSet::from_answer(&json!({"expires_in": 5}), 0, None).is_none());
    }
}
