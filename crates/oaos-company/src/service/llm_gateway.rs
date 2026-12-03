// SPDX-License-Identifier: BUSL-1.1
// Company edition: see LICENSE-COMPANY at the repository root.
//! `oaos-company llm-gateway`: the OpenAI-compatible LLM gateway of ADR 0001 §3.6 (R4,
//! docs/spec/company-service.md §13). Member profiles use it as their Hermes provider
//! (`model.provider: custom`, `model.base_url`), so no provider is called without a Company
//! routing decision:
//!
//! * Listens on loopback only (`127.0.0.1:$OAOS_COMPANY_LLM_GATEWAY_PORT`, default 8766).
//! * Every request carries the profile's governance token (`Authorization: Bearer`) and the
//!   envelope headers the `oaos-governance` plugin adds in its `llm_request` middleware
//!   (`X-OAOS-Profile`, `X-OAOS-Actor`, optional `X-OAOS-Task-Class`, `X-OAOS-Sensitivity`,
//!   `X-OAOS-Request-Id`). Authentication is `governance_authenticate` (token + actor), so a
//!   member-bound profile token cannot be used for another member.
//! * The gateway decides again: `llm_route_decision` as the authenticated member, the chosen
//!   model re-checked with [`crate::llm_router::Model::usable`] (a usage-billed model needs the
//!   C16/C07 approval by a different administrator and a positive cap with room left). The
//!   request's `model` must be the routed model; anything else (the plugin's
//!   `oaos-route-denied`, a model the client picked itself) is refused.
//! * The provider call uses the Company EnvironmentFile: `OAOS_COMPANY_LLM_<PROVIDER>_BASE_URL`
//!   and the existing G1/G13 key `<PROVIDER>_API_KEY` (C16). Client credentials and envelope
//!   headers are never forwarded. A connection failure, timeout, 429 or 5xx of the primary
//!   model before any byte reached the client is retried once with the route's usable fallback
//!   (the `llm_router` rule).
//! * Usage: `record_llm_usage` with the provider's `usage.total_tokens` (streams: the last
//!   `usage` chunk; `stream_options.include_usage` is set for usage-billed models) and the
//!   configured price; an audit row `routing/llm_gateway` per request (no prompt, no key).
//!
//! Every failure is a deny in the OpenAI error shape. Nothing is logged per request.

use std::collections::HashMap;
use std::io::Read;
use std::sync::{Arc, OnceLock};
use std::time::Duration;

use serde_json::{Value, json};
use tiny_http::{Header, Request, Response, StatusCode};

use super::db::{Db, Row};
use super::governance::{actor_ok, profile_ok, token_ok, uuid_ok};
use super::util::{sha256_hex, uuid4};
use crate::llm_router::Model;

pub const USAGE: &str = "Usage: oaos-company llm-gateway\n";
pub const SERVER_NAME: &str = "OAOSCompanyLLMGateway/1.0";
pub const DEFAULT_PORT: u16 = 8766;
const WORKERS: usize = 16;
const MAX_BODY: usize = 8 * 1024 * 1024;
const MAX_RESPONSE: u64 = 32 * 1024 * 1024;
const DEFAULT_TIMEOUT: u64 = 300;
/// The plugin's sentinel when it could not get a route (no provider serves it).
pub const DENIED_MODEL: &str = "oaos-route-denied";

const SESSION_CONTEXT: &str = "SELECT set_config('company.org_id', :'org', false), \
     set_config('company.member_id', :'member', false)";

/// Route decision plus the billing facts of the selected and fallback models.
const ROUTE_SQL: &str = "SELECT d.decision, d.reason_code, d.selected_model_id, \
     d.fallback_model_id, d.selected_tier FROM company.llm_route_decision(:'task') d";
const MODEL_SQL: &str = "SELECT m.id, m.provider, m.model_name, m.tier, m.billing_mode, \
     m.monthly_cap_usd::float8, COALESCE(c.spend_usd, 0)::float8, \
     (m.billing_approved_at IS NOT NULL AND m.billing_approved_by IS NOT NULL) \
     FROM company.llm_models m LEFT JOIN company.llm_budget_counters c \
     ON c.org_id = m.org_id AND c.model_id = m.id \
     AND c.month_key = to_char(now() AT TIME ZONE 'utc', 'YYYY-MM') \
     WHERE m.state = 'active' AND m.id IN (NULLIF(:'primary', '')::uuid, NULLIF(:'fallback', '')::uuid)";

pub struct Gateway {
    pub db: Db,
    pub env: HashMap<String, String>,
}

/// A denial: HTTP status, OpenAI error `type` and the reason code (never a value).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Deny {
    pub status: u16,
    pub kind: &'static str,
    pub reason: String,
}

impl Deny {
    fn new(status: u16, kind: &'static str, reason: &str) -> Deny {
        Deny {
            status,
            kind,
            reason: reason.to_owned(),
        }
    }
}

struct Caller {
    org: String,
    member: String,
    profile: String,
    task: String,
    sensitivity: String,
    request_id: String,
}

fn header(value: &str, name: &str) -> Option<Header> {
    Header::from_bytes(name.as_bytes(), value.as_bytes()).ok()
}

type GatewayAnswer = Response<Box<dyn Read + Send>>;

fn json_response(status: u16, body: &Value) -> GatewayAnswer {
    let mut bytes = serde_json::to_vec(body).unwrap_or_else(|_| b"{}".to_vec());
    bytes.push(b'\n');
    let length = bytes.len();
    let headers = [
        ("Content-Type", "application/json; charset=utf-8"),
        ("Cache-Control", "no-store"),
        ("Server", SERVER_NAME),
    ]
    .iter()
    .filter_map(|(name, value)| header(value, name))
    .collect();
    Response::new(
        StatusCode(status),
        headers,
        Box::new(std::io::Cursor::new(bytes)) as Box<dyn Read + Send>,
        Some(length),
        None,
    )
}

fn error_body(deny: &Deny, request_id: &str) -> Value {
    json!({
        "error": {
            "message": format!("Company LLM gateway denied the request ({})", deny.reason),
            "type": deny.kind,
            "code": deny.reason,
        },
        "request_id": request_id,
    })
}

fn cell(row: &Row, index: usize) -> String {
    row.get(index).cloned().flatten().unwrap_or_default()
}

fn model_from(row: &Row) -> Model {
    Model {
        id: cell(row, 0),
        provider: cell(row, 1),
        name: cell(row, 2),
        tier: cell(row, 3),
        billing_mode: cell(row, 4),
        monthly_cap: cell(row, 5).parse().unwrap_or(0.0),
        month_spend: cell(row, 6).parse().unwrap_or(f64::INFINITY),
        approved: cell(row, 7) == "t",
    }
}

/// `google_workspace` → `GOOGLE_WORKSPACE`; the provider name of `company.llm_models`.
pub fn env_part(provider: &str) -> Option<String> {
    let part: String = provider
        .chars()
        .map(|c| match c {
            'a'..='z' => c.to_ascii_uppercase(),
            'A'..='Z' | '0'..='9' => c,
            _ => '_',
        })
        .collect();
    (!part.is_empty() && part.len() <= 48 && part.starts_with(|c: char| c.is_ascii_uppercase()))
        .then_some(part)
}

/// The provider's base URL: `https://…`, or `http://` only to loopback (a local model server).
pub fn upstream_base(env: &HashMap<String, String>, provider: &str) -> Option<String> {
    let part = env_part(provider)?;
    let url = env
        .get(&format!("OAOS_COMPANY_LLM_{part}_BASE_URL"))
        .map(|v| v.trim().trim_end_matches('/').to_owned())
        .filter(|v| !v.is_empty() && !v.contains(['\r', '\n', ' ']))?;
    let split = super::util::urlsplit(&url);
    let host = super::util::hostname(&url);
    let ok = match split.scheme {
        "https" => !host.is_empty(),
        "http" => matches!(host.as_str(), "127.0.0.1" | "localhost" | "::1"),
        _ => false,
    };
    ok.then_some(url)
}

/// Price per 1000 tokens of a usage-billed provider (`OAOS_COMPANY_LLM_<P>_USD_PER_1K_TOKENS`).
fn price_per_1k(env: &HashMap<String, String>, provider: &str) -> f64 {
    env_part(provider)
        .and_then(|p| env.get(&format!("OAOS_COMPANY_LLM_{p}_USD_PER_1K_TOKENS")))
        .and_then(|v| v.trim().parse::<f64>().ok())
        .filter(|v| v.is_finite() && *v >= 0.0)
        .unwrap_or(0.0)
}

fn timeout(env: &HashMap<String, String>) -> Duration {
    let seconds = env
        .get("OAOS_COMPANY_LLM_TIMEOUT")
        .and_then(|v| v.trim().parse::<u64>().ok())
        .filter(|v| (5..=1800).contains(v))
        .unwrap_or(DEFAULT_TIMEOUT);
    Duration::from_secs(seconds)
}

fn agent(env: &HashMap<String, String>) -> &'static ureq::Agent {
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
            .timeout_global(Some(timeout(env)))
            .timeout_connect(Some(Duration::from_secs(10)))
            .http_status_as_error(false)
            // The provider key must never follow a redirect to another host.
            .max_redirects(0)
            .tls_config(tls)
            .build()
            .into()
    })
}

/// Usage from a provider JSON answer or one stream chunk.
pub fn usage_units(value: &Value) -> Option<u64> {
    let usage = value.get("usage")?;
    usage
        .get("total_tokens")
        .and_then(Value::as_u64)
        .or_else(|| {
            let p = usage.get("prompt_tokens").and_then(Value::as_u64)?;
            let c = usage.get("completion_tokens").and_then(Value::as_u64)?;
            Some(p + c)
        })
}

/// Called once at the end of a relayed stream with the usage units and whether it completed.
pub type UsageDone = Box<dyn FnOnce(Option<u64>, bool) + Send>;

/// Pass-through reader that watches `data: {...}` lines of a server-sent event stream for the
/// last `usage` object and calls `done(units, complete)` once, at the end of the stream.
pub struct UsageTap<R: Read> {
    inner: R,
    line: Vec<u8>,
    units: Option<u64>,
    done: Option<UsageDone>,
}

impl<R: Read> UsageTap<R> {
    pub fn new(inner: R, done: UsageDone) -> Self {
        UsageTap {
            inner,
            line: Vec::new(),
            units: None,
            done: Some(done),
        }
    }

    fn scan(&mut self, bytes: &[u8]) {
        for &b in bytes {
            if b == b'\n' {
                if let Some(data) = self.line.strip_prefix(b"data:") {
                    let data = data.trim_ascii();
                    if data != b"[DONE]"
                        && data.windows(7).any(|w| w == b"\"usage\"")
                        && let Ok(value) = serde_json::from_slice::<Value>(data)
                        && let Some(units) = usage_units(&value)
                    {
                        self.units = Some(units);
                    }
                }
                self.line.clear();
            } else if self.line.len() < 1024 * 1024 {
                self.line.push(b);
            }
        }
    }

    fn finish(&mut self, complete: bool) {
        if let Some(done) = self.done.take() {
            done(self.units, complete);
        }
    }
}

impl<R: Read> Read for UsageTap<R> {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        match self.inner.read(buf) {
            Ok(0) => {
                self.finish(true);
                Ok(0)
            }
            Ok(n) => {
                self.scan(&buf[..n]);
                Ok(n)
            }
            Err(e) => {
                self.finish(false);
                Err(e)
            }
        }
    }
}

impl<R: Read> Drop for UsageTap<R> {
    fn drop(&mut self) {
        self.finish(false);
    }
}

/// The routing decision for one request: the model to call first and the usable fallback.
#[derive(Debug, Clone)]
pub struct Plan {
    pub decision: String,
    pub reason: String,
    pub primary: Model,
    pub fallback: Option<Model>,
}

/// Choose the models from the SQL decision and the model rows (pure; unit tested).
pub fn plan(
    decision_row: &Row,
    models: &[Model],
    sensitivity: &str,
    requested: &str,
) -> Result<Plan, Deny> {
    let decision = cell(decision_row, 0);
    let reason = cell(decision_row, 1);
    if !matches!(decision.as_str(), "allow" | "fallback") {
        return Err(Deny::new(403, "oaos_route_denied", &reason));
    }
    let find = |id: &str| {
        models
            .iter()
            .find(|m| !id.is_empty() && m.id == id)
            .cloned()
    };
    let Some(primary) = find(&cell(decision_row, 2)) else {
        return Err(Deny::new(403, "oaos_route_denied", "model_unavailable"));
    };
    let (usable, why) = primary.usable();
    if !usable {
        return Err(Deny::new(403, "oaos_billing_denied", why));
    }
    if sensitivity == "sensitive" && primary.tier == "premium" {
        return Err(Deny::new(403, "oaos_route_denied", "sensitivity_tier"));
    }
    if requested != primary.name {
        return Err(Deny::new(403, "oaos_route_denied", "model_not_routed"));
    }
    let fallback = find(&cell(decision_row, 3)).filter(|m| {
        m.usable().0 && !(sensitivity == "sensitive" && m.tier == "premium") && m.id != primary.id
    });
    Ok(Plan {
        decision,
        reason,
        primary,
        fallback,
    })
}

/// A primary failure that may go to the fallback: no answer, a timeout, 429 or 5xx.
pub fn retryable(status: Option<u16>) -> bool {
    match status {
        None => true,
        Some(code) => code == 429 || code >= 500,
    }
}

enum Upstream {
    Answer(ureq::http::Response<ureq::Body>),
    Failed(Option<u16>),
}

impl Gateway {
    pub fn handle(&self, mut request: Request) {
        let path = super::util::request_path(request.url());
        let method = request.method().as_str().to_owned();
        let request_id = request
            .headers()
            .iter()
            .find(|h| h.field.equiv("X-OAOS-Request-Id"))
            .map(|h| h.value.as_str().to_owned())
            .filter(|v| uuid_ok(v))
            .or_else(uuid4)
            .unwrap_or_default();
        let result = match (method.as_str(), path.as_str()) {
            ("GET", "/health") => {
                let _ = request.respond(json_response(200, &json!({"status": "ok"})));
                return;
            }
            ("POST", "/v1/chat/completions") => self.chat(&mut request, &request_id),
            ("GET", "/v1/models") => self.models(&request, &request_id),
            (_, "/health" | "/v1/chat/completions" | "/v1/models") => Err(Deny::new(
                405,
                "invalid_request_error",
                "method_not_allowed",
            )),
            _ => Err(Deny::new(404, "invalid_request_error", "not_found")),
        };
        match result {
            Ok(Some(answer)) => {
                let _ = request.respond(answer);
            }
            Ok(None) => {}
            Err(deny) => {
                let _ =
                    request.respond(json_response(deny.status, &error_body(&deny, &request_id)));
            }
        }
    }

    fn head<'a>(request: &'a Request, name: &'static str) -> &'a str {
        request
            .headers()
            .iter()
            .find(|h| h.field.equiv(name))
            .map_or("", |h| h.value.as_str())
    }

    /// Token + envelope headers → `governance_authenticate` (definer).
    fn authenticate(&self, request: &Request, request_id: &str) -> Result<Caller, Deny> {
        let token = Self::head(request, "Authorization")
            .strip_prefix("Bearer ")
            .unwrap_or("");
        if !token_ok(token) {
            return Err(Deny::new(401, "authentication_error", "invalid_token"));
        }
        let profile = Self::head(request, "X-OAOS-Profile");
        let actor = Self::head(request, "X-OAOS-Actor");
        if !profile_ok(profile) || !actor_ok(actor) {
            return Err(Deny::new(401, "authentication_error", "envelope"));
        }
        let task = match Self::head(request, "X-OAOS-Task-Class") {
            "" => "default",
            task => task,
        };
        if !task.chars().enumerate().all(|(i, c)| {
            c.is_ascii_lowercase() || (i > 0 && (c.is_ascii_digit() || c == '_' || c == '-'))
        }) || task.len() > 64
        {
            return Err(Deny::new(400, "invalid_request_error", "task_class"));
        }
        let sensitivity = match Self::head(request, "X-OAOS-Sensitivity") {
            "" | "normal" => "normal",
            "sensitive" => "sensitive",
            _ => return Err(Deny::new(400, "invalid_request_error", "sensitivity")),
        };
        let results = self
            .db
            .run(
                Some(request_id),
                &["SELECT decision, org_id, member_id FROM \
                   company.governance_authenticate(:'token', :'profile', :'actor')"],
                &[
                    ("token", &sha256_hex(token)),
                    ("profile", profile),
                    ("actor", actor),
                ],
            )
            .map_err(|_| Deny::new(503, "api_error", "unavailable"))?;
        let row = results
            .into_iter()
            .last()
            .and_then(|rows| rows.into_iter().next())
            .ok_or(Deny::new(503, "api_error", "unavailable"))?;
        match cell(&row, 0).as_str() {
            "allow" if uuid_ok(&cell(&row, 1)) && uuid_ok(&cell(&row, 2)) => Ok(Caller {
                org: cell(&row, 1),
                member: cell(&row, 2),
                profile: profile.to_owned(),
                task: task.to_owned(),
                sensitivity: sensitivity.to_owned(),
                request_id: request_id.to_owned(),
            }),
            "unregistered_actor" => Err(Deny::new(403, "permission_error", "unregistered_actor")),
            "actor_mismatch" => Err(Deny::new(403, "permission_error", "actor_mismatch")),
            "allow" => Err(Deny::new(503, "api_error", "unavailable")),
            _ => Err(Deny::new(401, "authentication_error", "invalid_token")),
        }
    }

    fn as_caller(
        &self,
        caller: &Caller,
        statements: &[&str],
        vars: &[(&str, &str)],
    ) -> Result<Vec<Vec<Row>>, Deny> {
        let mut all = vec![SESSION_CONTEXT];
        all.extend_from_slice(statements);
        let mut variables = vec![
            ("org", caller.org.as_str()),
            ("member", caller.member.as_str()),
        ];
        variables.extend_from_slice(vars);
        let mut results = self
            .db
            .run(Some(&caller.request_id), &all, &variables)
            .map_err(|_| Deny::new(503, "api_error", "unavailable"))?;
        results.remove(0);
        Ok(results)
    }

    fn route(&self, caller: &Caller) -> Result<(Row, Vec<Model>), Deny> {
        let decision = self
            .as_caller(caller, &[ROUTE_SQL], &[("task", &caller.task)])?
            .into_iter()
            .next()
            .and_then(|rows| rows.into_iter().next())
            .ok_or(Deny::new(503, "api_error", "unavailable"))?;
        let models = self
            .as_caller(
                caller,
                &[MODEL_SQL],
                &[
                    ("primary", &cell(&decision, 2)),
                    ("fallback", &cell(&decision, 3)),
                ],
            )?
            .into_iter()
            .next()
            .unwrap_or_default()
            .iter()
            .map(model_from)
            .collect();
        Ok((decision, models))
    }

    fn audit(&self, caller: &Caller, outcome: &str, reason: &str, metadata: &Value) {
        let text = serde_json::to_string(metadata).unwrap_or_else(|_| "{}".into());
        let _ = self.as_caller(
            caller,
            &[
                "SELECT company.c07_record_audit('routing', 'llm_gateway', :'task', :'outcome', \
               NULLIF(:'reason', ''), NULL, :'metadata'::jsonb)",
            ],
            &[
                ("task", &caller.task),
                ("outcome", outcome),
                ("reason", reason),
                ("metadata", &text),
            ],
        );
    }

    fn models(&self, request: &Request, request_id: &str) -> Result<Option<GatewayAnswer>, Deny> {
        let caller = self.authenticate(request, request_id)?;
        let (decision, models) = self.route(&caller)?;
        let mut data = Vec::new();
        if matches!(cell(&decision, 0).as_str(), "allow" | "fallback") {
            for model in models.iter().filter(|m| m.usable().0) {
                data.push(json!({"id": model.name, "object": "model", "owned_by": model.provider}));
            }
        }
        Ok(Some(json_response(
            200,
            &json!({"object": "list", "data": data}),
        )))
    }

    fn chat(&self, request: &mut Request, request_id: &str) -> Result<Option<GatewayAnswer>, Deny> {
        let caller = self.authenticate(request, request_id)?;
        let length = request.body_length().unwrap_or(0);
        if length == 0 || length > MAX_BODY {
            return Err(Deny::new(400, "invalid_request_error", "content_length"));
        }
        let content_type = Self::head(request, "Content-Type");
        if content_type.split(';').next().map(str::trim) != Some("application/json") {
            return Err(Deny::new(400, "invalid_request_error", "content_type"));
        }
        let mut body = Vec::with_capacity(length);
        request
            .as_reader()
            .take(MAX_BODY as u64)
            .read_to_end(&mut body)
            .map_err(|_| Deny::new(400, "invalid_request_error", "body"))?;
        let Ok(Value::Object(mut payload)) = serde_json::from_slice::<Value>(&body) else {
            return Err(Deny::new(400, "invalid_request_error", "json"));
        };
        let requested = payload
            .get("model")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_owned();
        let (decision, models) = self.route(&caller)?;
        let plan = match plan(&decision, &models, &caller.sensitivity, &requested) {
            Ok(plan) => plan,
            Err(deny) => {
                self.audit(
                    &caller,
                    "deny",
                    &deny.reason,
                    &json!({"profile": caller.profile, "requested_routed": requested == DENIED_MODEL}),
                );
                return Err(deny);
            }
        };
        let stream = payload.get("stream").and_then(Value::as_bool) == Some(true);
        let mut attempts = vec![plan.primary.clone()];
        if let Some(fallback) = plan.fallback.clone() {
            attempts.push(fallback);
        }
        // An unavailable answer (no answer, 429, 5xx) is never relayed: the next attempt runs,
        // or the client gets 502 `provider_unavailable` (the provider's body is not passed on).
        // Other answers, 4xx included, are relayed as they are.
        let mut last_status = None;
        for (index, model) in attempts.iter().enumerate() {
            let fallback_used = index > 0;
            payload.insert("model".into(), Value::String(model.name.clone()));
            if stream && model.billing_mode == "usage" {
                let options = payload.entry("stream_options").or_insert_with(|| json!({}));
                if let Value::Object(map) = options {
                    map.insert("include_usage".into(), Value::Bool(true));
                }
            }
            match self.call(model, &Value::Object(payload.clone())) {
                Upstream::Answer(response) if !retryable(Some(response.status().as_u16())) => {
                    return Ok(Some(self.answer(
                        &caller,
                        &plan,
                        model,
                        fallback_used,
                        response,
                    )));
                }
                Upstream::Answer(response) => {
                    last_status = Some(response.status().as_u16());
                    self.record(&caller, model, "failure", 0, false);
                }
                Upstream::Failed(status) => {
                    last_status = status;
                    self.record(&caller, model, "failure", 0, false);
                }
            }
        }
        let deny = Deny::new(502, "api_error", "provider_unavailable");
        self.audit(
            &caller,
            "error",
            &deny.reason,
            &json!({"profile": caller.profile, "provider": plan.primary.provider,
                    "status": last_status.unwrap_or(0)}),
        );
        Err(deny)
    }

    fn call(&self, model: &Model, payload: &Value) -> Upstream {
        let Some(base) = upstream_base(&self.env, &model.provider) else {
            return Upstream::Failed(None);
        };
        let key = env_part(&model.provider)
            .and_then(|p| self.env.get(&format!("{p}_API_KEY")))
            .filter(|k| !k.is_empty() && !k.contains(['\r', '\n']));
        let body = serde_json::to_vec(payload).unwrap_or_default();
        let mut call = agent(&self.env)
            .post(&format!("{base}/chat/completions"))
            .header("Content-Type", "application/json")
            .header("Accept", "application/json, text/event-stream");
        if let Some(key) = key {
            call = call.header("Authorization", &format!("Bearer {key}"));
        }
        match call.send(&body[..]) {
            Ok(response) => Upstream::Answer(response),
            Err(_) => Upstream::Failed(None),
        }
    }

    fn record(&self, caller: &Caller, model: &Model, outcome: &str, units: u64, priced: bool) {
        let cost = if priced && model.billing_mode == "usage" {
            price_per_1k(&self.env, &model.provider) * (units as f64) / 1000.0
        } else {
            0.0
        };
        let units = units.min(i32::MAX as u64).to_string();
        let _ = self.as_caller(
            caller,
            &[
                "SELECT decision FROM company.record_llm_usage(:'model'::uuid, :'task', \
               :'outcome', :'units'::integer, :'cost'::numeric, :'rid')",
            ],
            &[
                ("model", &model.id),
                ("task", &caller.task),
                ("outcome", outcome),
                ("units", &units),
                ("cost", &format!("{cost:.4}")),
                ("rid", &caller.request_id),
            ],
        );
    }

    /// Relay the provider answer; usage and audit are recorded when the body is complete.
    fn answer(
        &self,
        caller: &Caller,
        plan: &Plan,
        model: &Model,
        fallback_used: bool,
        response: ureq::http::Response<ureq::Body>,
    ) -> GatewayAnswer {
        let status = response.status().as_u16();
        let content_type = response
            .headers()
            .get("content-type")
            .and_then(|v| v.to_str().ok())
            .unwrap_or("application/json")
            .to_owned();
        let outcome = if !(200..300).contains(&status) {
            "failure"
        } else if fallback_used {
            "fallback"
        } else {
            "success"
        };
        let metadata = json!({
            "profile": caller.profile,
            "provider": model.provider,
            "model": model.name,
            "tier": model.tier,
            "decision": plan.decision,
            "fallback_used": fallback_used,
            "status": status,
        });
        self.audit(
            caller,
            if outcome == "failure" {
                "error"
            } else {
                "allow"
            },
            if fallback_used {
                "fallback_used"
            } else {
                &plan.reason
            },
            &metadata,
        );
        let recorder = Recorder {
            db: self.db.clone(),
            caller: Caller {
                org: caller.org.clone(),
                member: caller.member.clone(),
                profile: caller.profile.clone(),
                task: caller.task.clone(),
                sensitivity: caller.sensitivity.clone(),
                request_id: caller.request_id.clone(),
            },
            model: model.clone(),
            outcome: outcome.to_owned(),
            price: price_per_1k(&self.env, &model.provider),
        };
        let json_body = !content_type.starts_with("text/event-stream");
        let reader = response
            .into_body()
            .into_with_config()
            .limit(MAX_RESPONSE)
            .reader();
        let reader: Box<dyn Read + Send> = if json_body {
            Box::new(JsonUsage::new(reader, recorder))
        } else {
            Box::new(UsageTap::new(
                reader,
                Box::new(move |units, _complete| recorder.finish(units)),
            ))
        };
        let mut headers = Vec::new();
        for (name, value) in [
            ("Content-Type", content_type.as_str()),
            ("Cache-Control", "no-store"),
            ("Server", SERVER_NAME),
            ("X-OAOS-Model", model.name.as_str()),
        ] {
            if let Some(h) = header(value, name) {
                headers.push(h);
            }
        }
        Response::new(StatusCode(status), headers, reader, None, None)
    }
}

/// Records usage once the relayed body ended (or the client went away).
struct Recorder {
    db: Db,
    caller: Caller,
    model: Model,
    outcome: String,
    price: f64,
}

impl Recorder {
    fn finish(self, units: Option<u64>) {
        let units = units.unwrap_or(0);
        let cost = if self.model.billing_mode == "usage" {
            self.price * (units as f64) / 1000.0
        } else {
            0.0
        };
        let units_text = units.min(i32::MAX as u64).to_string();
        let _ = self.db.run(
            Some(&self.caller.request_id),
            &[
                SESSION_CONTEXT,
                "SELECT decision FROM company.record_llm_usage(:'model'::uuid, :'task', \
                 :'outcome', :'units'::integer, :'cost'::numeric, :'rid')",
            ],
            &[
                ("org", &self.caller.org),
                ("member", &self.caller.member),
                ("model", &self.model.id),
                ("task", &self.caller.task),
                ("outcome", &self.outcome),
                ("units", &units_text),
                ("cost", &format!("{cost:.4}")),
                ("rid", &self.caller.request_id),
            ],
        );
    }
}

/// A JSON answer: buffered usage scan at the end (the bytes are relayed unchanged).
struct JsonUsage<R: Read> {
    inner: R,
    seen: Vec<u8>,
    recorder: Option<Recorder>,
}

impl<R: Read> JsonUsage<R> {
    fn new(inner: R, recorder: Recorder) -> Self {
        JsonUsage {
            inner,
            seen: Vec::new(),
            recorder: Some(recorder),
        }
    }
    fn finish(&mut self) {
        if let Some(recorder) = self.recorder.take() {
            let units = serde_json::from_slice::<Value>(&self.seen)
                .ok()
                .as_ref()
                .and_then(usage_units);
            recorder.finish(units);
        }
    }
}

impl<R: Read> Read for JsonUsage<R> {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        let n = self.inner.read(buf)?;
        if n == 0 {
            self.finish();
        } else if self.seen.len() < 4 * 1024 * 1024 {
            self.seen.extend_from_slice(&buf[..n]);
        }
        Ok(n)
    }
}

impl<R: Read> Drop for JsonUsage<R> {
    fn drop(&mut self) {
        self.finish();
    }
}

pub fn port(env: &HashMap<String, String>) -> Option<u16> {
    match env.get("OAOS_COMPANY_LLM_GATEWAY_PORT").map(|v| v.trim()) {
        None | Some("") => Some(DEFAULT_PORT),
        Some(text) => text.parse::<u16>().ok().filter(|p| *p >= 1024),
    }
}

pub fn main(args: &[OsStringArg]) -> i32 {
    if !args.is_empty() {
        if matches!(args.first().and_then(|a| a.to_str()), Some("--help" | "-h")) && args.len() == 1
        {
            print!("{USAGE}");
            return 0;
        }
        eprint!("{USAGE}");
        return 1;
    }
    let env: HashMap<String, String> = std::env::vars_os()
        .filter_map(|(k, v)| Some((k.into_string().ok()?, v.into_string().ok()?)))
        .collect();
    let unsupported = super::db::unsupported(&env);
    if !unsupported.is_empty() {
        eprintln!(
            "BLOCKED: oaos-company llm-gateway does not implement these libpq settings: {}.",
            unsupported.join(", ")
        );
        return 3;
    }
    let Some(port) = port(&env) else {
        eprintln!("OAOS_COMPANY_LLM_GATEWAY_PORT is not a TCP port (1024-65535).");
        return 1;
    };
    let server = match tiny_http::Server::http(("127.0.0.1", port)) {
        Ok(server) => Arc::new(server),
        Err(_) => {
            eprintln!("Company LLM gateway could not listen on 127.0.0.1:{port}.");
            return 1;
        }
    };
    let gateway = Arc::new(Gateway {
        db: Db::from_env(&env),
        env,
    });
    let workers: Vec<_> = (0..WORKERS)
        .map(|_| {
            let (server, gateway) = (Arc::clone(&server), Arc::clone(&gateway));
            std::thread::spawn(move || {
                for request in server.incoming_requests() {
                    gateway.handle(request);
                }
            })
        })
        .collect();
    for worker in workers {
        let _ = worker.join();
    }
    0
}

type OsStringArg = std::ffi::OsString;

#[cfg(test)]
mod tests {
    use super::*;

    fn model(id: &str, name: &str, tier: &str, billing: &str, approved: bool, spend: f64) -> Model {
        Model {
            id: id.into(),
            provider: "local".into(),
            name: name.into(),
            tier: tier.into(),
            billing_mode: billing.into(),
            monthly_cap: if billing == "usage" { 10.0 } else { 0.0 },
            month_spend: spend,
            approved,
        }
    }
    fn row(values: &[&str]) -> Row {
        values
            .iter()
            .map(|v| (!v.is_empty()).then(|| (*v).to_owned()))
            .collect()
    }

    #[test]
    fn plan_follows_the_database_and_rechecks_billing() {
        let std_m = model("s", "company-standard", "standard", "flat", false, 0.0);
        let premium = model("p", "company-premium", "premium", "usage", true, 1.0);
        let unapproved = model("u", "company-premium", "premium", "usage", false, 0.0);
        let capped = model("c", "company-premium", "premium", "usage", true, 10.0);
        // default route: standard
        let ok = plan(
            &row(&["allow", "primary_available", "s", "", "standard"]),
            std::slice::from_ref(&std_m),
            "normal",
            "company-standard",
        );
        assert!(
            ok.as_ref()
                .is_ok_and(|p| p.primary.id == "s" && p.fallback.is_none())
        );
        // premium with fallback
        let ok = plan(
            &row(&["allow", "primary_available", "p", "s", "premium"]),
            &[premium.clone(), std_m.clone()],
            "normal",
            "company-premium",
        );
        assert!(
            ok.as_ref()
                .is_ok_and(|p| p.fallback.as_ref().is_some_and(|f| f.id == "s"))
        );
        // the database already fell back
        let ok = plan(
            &row(&["fallback", "approval_required", "s", "", "standard"]),
            std::slice::from_ref(&std_m),
            "normal",
            "company-standard",
        );
        assert!(ok.is_ok_and(|p| p.decision == "fallback"));
        // usage billing without the approval, or over the cap: denied even if SQL said allow
        assert_eq!(
            plan(
                &row(&["allow", "x", "u", "", "premium"]),
                &[unapproved],
                "normal",
                "company-premium"
            )
            .err()
            .map(|d| d.reason),
            Some("billing_not_approved".into())
        );
        assert_eq!(
            plan(
                &row(&["allow", "x", "c", "", "premium"]),
                &[capped],
                "normal",
                "company-premium"
            )
            .err()
            .map(|d| d.reason),
            Some("cap_exceeded".into())
        );
        // sensitive work never goes to premium
        assert_eq!(
            plan(
                &row(&["allow", "x", "p", "s", "premium"]),
                &[premium.clone(), std_m.clone()],
                "sensitive",
                "company-premium"
            )
            .err()
            .map(|d| d.reason),
            Some("sensitivity_tier".into())
        );
        // the request must carry the routed model
        for requested in [DENIED_MODEL, "gpt-anything", ""] {
            assert_eq!(
                plan(
                    &row(&["allow", "x", "s", "", "standard"]),
                    std::slice::from_ref(&std_m),
                    "normal",
                    requested
                )
                .err()
                .map(|d| d.reason),
                Some("model_not_routed".into())
            );
        }
        // denied route
        let deny = plan(
            &row(&["denied", "route_missing", "", "", ""]),
            &[],
            "normal",
            "company-standard",
        );
        assert_eq!(
            deny.err(),
            Some(Deny::new(403, "oaos_route_denied", "route_missing"))
        );
    }

    #[test]
    fn retry_only_on_unavailable_answers() {
        assert!(
            retryable(None) && retryable(Some(429)) && retryable(Some(500)) && retryable(Some(503))
        );
        assert!(
            !retryable(Some(200))
                && !retryable(Some(400))
                && !retryable(Some(401))
                && !retryable(Some(404))
        );
    }

    #[test]
    fn upstream_urls_are_https_or_loopback() {
        let env =
            |v: &str| HashMap::from([("OAOS_COMPANY_LLM_LOCAL_BASE_URL".to_owned(), v.to_owned())]);
        assert_eq!(
            upstream_base(&env("http://127.0.0.1:11434/v1/"), "local").as_deref(),
            Some("http://127.0.0.1:11434/v1")
        );
        assert_eq!(
            upstream_base(&env("https://api.example.com/v1"), "local").as_deref(),
            Some("https://api.example.com/v1")
        );
        assert_eq!(upstream_base(&env("http://10.0.0.5/v1"), "local"), None);
        assert_eq!(upstream_base(&env("ftp://x/v1"), "local"), None);
        assert_eq!(upstream_base(&HashMap::new(), "local"), None);
        assert_eq!(env_part("open-ai").as_deref(), Some("OPEN_AI"));
    }

    #[test]
    fn usage_is_read_from_json_and_streams() {
        assert_eq!(
            usage_units(&json!({"usage": {"total_tokens": 42}})),
            Some(42)
        );
        assert_eq!(
            usage_units(&json!({"usage": {"prompt_tokens": 2, "completion_tokens": 3}})),
            Some(5)
        );
        assert_eq!(usage_units(&json!({"choices": []})), None);
        let stream = b"data: {\"choices\":[{\"delta\":{\"content\":\"hi\"}}]}\n\ndata: {\"choices\":[],\"usage\":{\"total_tokens\":17}}\n\ndata: [DONE]\n\n".to_vec();
        let seen = Arc::new(std::sync::Mutex::new(None));
        let sink = Arc::clone(&seen);
        let mut tap = UsageTap::new(
            std::io::Cursor::new(stream.clone()),
            Box::new(move |units, complete| {
                if let Ok(mut s) = sink.lock() {
                    *s = Some((units, complete));
                }
            }),
        );
        let mut out = Vec::new();
        assert!(tap.read_to_end(&mut out).is_ok());
        assert_eq!(out, stream);
        drop(tap);
        assert_eq!(seen.lock().ok().and_then(|s| *s), Some((Some(17), true)));
    }
}
