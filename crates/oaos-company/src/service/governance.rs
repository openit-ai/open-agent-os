// SPDX-License-Identifier: BUSL-1.1
// Company edition: see LICENSE-COMPANY at the repository root.
//! ADR 0001 governance API (R1): `/company/api/v1/*` on the 0600 unix socket
//! `~/.config/oaos-company/governance.sock` (docs/spec/company-service.md §11).
//!
//! The loopback HTTP listener (behind nginx) never serves these routes. Every request carries
//! a per-profile service token (`Authorization: Bearer`, issued by `oaos-company governance
//! issue`, stored as SHA-256 in `company.governance_tokens`) and the caller envelope
//! `actor_id`, `profile`, `session_key`, `request_id`. `request_id` becomes the
//! `company.request_id` GUC of both database calls, so audit rows join the Hermes call.
//!
//! Decisions are the existing SQL functions: `governance_authenticate` (definer: token and
//! actor), then, as the runtime role under the authenticated member, `governance_authorize`
//! (`authorize_action`, `request_approval`, `identity_isolation_decision`),
//! `governance_request_approval`, `llm_route_decision` (checked again with
//! [`crate::llm_router::Model::usable`]) and `c07_record_audit`. Any error is a deny: a
//! database failure answers 503 `{"decision":"deny","reason":"unavailable"}`.

use std::collections::HashMap;

use serde_json::{Map, Value, json};
use tiny_http::Request;

use super::db::{Db, Row};
use super::http::{Incoming, Reply, read_body};
use super::util::sha256_hex;

pub const API_PREFIX: &str = "/company/api/v1/";
pub const SOCKET_FILE: &str = "governance.sock";
pub const SERVER_NAME: &str = "OAOSCompanyGovernance/1.0";
const MAX_BODY: i64 = 64 * 1024;
const MAX_AUDIT_METADATA: usize = 4096;
const MAX_AUDIT_STRING: usize = 512;
const CONTEXT_VERSION: &str = "oaos-governance/v1";

/// Migration 020/026: the decision functions run under the authenticated member.
const SESSION_CONTEXT: &str = "SELECT set_config('company.org_id', :'org', false), \
     set_config('company.member_id', :'member', false);";

pub struct Governance {
    pub db: Db,
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum Fail {
    /// 400: malformed request (the reason names the field class, never the value).
    Bad(&'static str),
    /// 401: missing, unknown, revoked or profile-mismatched token.
    Token,
    /// 403: the actor is not an active member, or not the member a personal token is bound to.
    Actor(&'static str),
    NotFound,
    Method,
    /// 503: the database (or the request ID source) failed; the decision is deny.
    Unavailable,
}

impl Fail {
    fn reply(&self, request_id: &str) -> Reply {
        let (status, reason) = match self {
            Fail::Bad(reason) => (400, *reason),
            Fail::Token => (401, "invalid_token"),
            Fail::Actor(reason) => (403, *reason),
            Fail::NotFound => (404, "not_found"),
            Fail::Method => (405, "method_not_allowed"),
            Fail::Unavailable => (503, "unavailable"),
        };
        let mut body = json!({"decision": "deny", "reason": reason});
        if !request_id.is_empty() {
            body["request_id"] = Value::String(request_id.to_owned());
        }
        json_reply(status, &body)
    }
}

type Outcome<T> = Result<T, Fail>;

fn json_reply(status: u16, value: &Value) -> Reply {
    let mut body = serde_json::to_vec(value).unwrap_or_else(|_| b"{}".to_vec());
    body.push(b'\n');
    Reply::new(
        status,
        vec![
            (
                "Content-Type".into(),
                "application/json; charset=utf-8".into(),
            ),
            ("Cache-Control".into(), "no-store".into()),
        ],
        body,
    )
}

// --- validation (values are never echoed) -------------------------------------------------

fn chars_ok(value: &str, max: usize, ok: impl Fn(usize, char) -> bool) -> bool {
    !value.is_empty()
        && value.chars().count() <= max
        && value.chars().enumerate().all(|(i, c)| ok(i, c))
}

/// Canonical lowercase UUID text.
pub fn uuid_ok(value: &str) -> bool {
    value.len() == 36
        && value.char_indices().all(|(i, c)| match i {
            8 | 13 | 18 | 23 => c == '-',
            _ => c.is_ascii_digit() || ('a'..='f').contains(&c),
        })
}

/// `^[a-z0-9][a-z0-9_-]{0,63}$` (Hermes profile names; migration 026 checks the same).
pub fn profile_ok(value: &str) -> bool {
    chars_ok(value, 64, |i, c| {
        c.is_ascii_lowercase() || c.is_ascii_digit() || (i > 0 && (c == '_' || c == '-'))
    })
}

/// The Hermes ACTOR is the Project (Mattermost) user ID: `^[A-Za-z0-9][A-Za-z0-9._-]{0,127}$`.
pub fn actor_ok(value: &str) -> bool {
    chars_ok(value, 128, |i, c| {
        c.is_ascii_alphanumeric() || (i > 0 && matches!(c, '.' | '_' | '-'))
    })
}

fn printable_ok(value: &str, max: usize) -> bool {
    chars_ok(value, max, |_, c| !c.is_control())
}

/// `tool.<toolset>.<tool>`, `mcp.<server>.<tool>` or another C07 action: a lowercase head and
/// one to four `[A-Za-z0-9_-]` segments, at most 200 characters.
pub fn action_ok(value: &str) -> bool {
    if value.len() > 200 {
        return false;
    }
    let mut parts = value.split('.');
    let head_ok = parts.next().is_some_and(|head| {
        chars_ok(head, 32, |i, c| {
            c.is_ascii_lowercase() || (i > 0 && (c.is_ascii_digit() || c == '_'))
        })
    });
    let rest: Vec<&str> = parts.collect();
    head_ok
        && (1..=4).contains(&rest.len())
        && rest.iter().all(|segment| {
            chars_ok(segment, 64, |_, c| {
                c.is_ascii_alphanumeric() || c == '_' || c == '-'
            })
        })
}

pub fn digest_ok(value: &str) -> bool {
    value.len() == 64
        && value
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

pub(crate) fn token_ok(value: &str) -> bool {
    (32..=128).contains(&value.len())
        && value
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
}

/// Migration 015 `c07_sensitive_name`: the audit metadata keys PostgreSQL refuses, checked
/// here first so a refused summary is a 400 instead of a failed call.
pub fn sensitive_name(name: &str) -> bool {
    let n: String = name
        .to_lowercase()
        .chars()
        .filter(|c| c.is_ascii_lowercase() || c.is_ascii_digit())
        .collect();
    matches!(
        n.as_str(),
        "ciphertext"
            | "nonce"
            | "token"
            | "secret"
            | "password"
            | "passwd"
            | "key"
            | "body"
            | "snippet"
            | "prompt"
            | "apikey"
            | "authorization"
            | "cookie"
            | "csrf"
            | "privatekey"
    ) || ["token", "secret", "password", "apikey", "privatekey"]
        .iter()
        .any(|suffix| n.ends_with(suffix))
}

/// Audit metadata is a summary: an object of at most 4 levels, no sensitive key at any depth,
/// strings of at most 512 characters, at most 4 KiB serialised.
pub fn audit_metadata_ok(value: &Value) -> Result<(), &'static str> {
    fn walk(value: &Value, depth: usize) -> Result<(), &'static str> {
        if depth > 4 {
            return Err("metadata_depth");
        }
        match value {
            Value::Object(map) => {
                for (key, item) in map {
                    if sensitive_name(key) {
                        return Err("sensitive_metadata");
                    }
                    walk(item, depth + 1)?;
                }
                Ok(())
            }
            Value::Array(items) => items.iter().try_for_each(|item| walk(item, depth + 1)),
            Value::String(text) if text.chars().count() > MAX_AUDIT_STRING => {
                Err("metadata_not_summary")
            }
            _ => Ok(()),
        }
    }
    if !value.is_object() {
        return Err("metadata");
    }
    walk(value, 0)?;
    if serde_json::to_string(value).map_or(usize::MAX, |s| s.len()) > MAX_AUDIT_METADATA {
        return Err("metadata_size");
    }
    Ok(())
}

/// The approval context: the profile and target the plugin asked for (not the session, so a
/// retry in a new session finds its approved request).
pub fn context_digest(profile: &str, target: &str) -> String {
    sha256_hex(&format!("{CONTEXT_VERSION}\n{profile}\n{target}"))
}

// --- request envelope ---------------------------------------------------------------------

struct Envelope {
    fields: Map<String, Value>,
    token: String,
    actor: String,
    profile: String,
    session_key: String,
    request_id: String,
}

impl Envelope {
    fn text(&self, name: &str) -> Option<&str> {
        self.fields.get(name).and_then(Value::as_str)
    }

    /// An optional string field: absent or `null` is `None`, any other non-string is invalid.
    fn optional(&self, name: &str) -> Result<Option<&str>, Fail> {
        match self.fields.get(name) {
            None | Some(Value::Null) => Ok(None),
            Some(Value::String(text)) => Ok(Some(text.as_str())),
            Some(_) => Err(Fail::Bad("field_type")),
        }
    }
}

struct Caller {
    org: String,
    member: String,
}

fn first_row(results: Vec<Vec<Row>>) -> Option<Row> {
    results.into_iter().last()?.into_iter().next()
}

fn cell(row: &Row, index: usize) -> String {
    row.get(index).cloned().flatten().unwrap_or_default()
}

fn opt_cell(row: &Row, index: usize) -> Value {
    match row.get(index).cloned().flatten() {
        Some(text) if !text.is_empty() => Value::String(text),
        _ => Value::Null,
    }
}

/// `expires_at` as ISO-8601 UTC, the same text for every client.
const EXPIRES: &str = "to_char(expires_at AT TIME ZONE 'UTC', 'YYYY-MM-DD\"T\"HH24:MI:SS\"Z\"')";

/// ADR 0001 §3.4: the block message the plugin returns for a pending approval.
pub fn pending_message(approval_id: &str) -> String {
    let short: String = approval_id.chars().take(8).collect();
    format!("관리자 승인 대기(요청 #{short}, 10분) — 승인 후 다시 요청하세요")
}

impl Governance {
    pub fn handle(&self, request: &mut Request) -> Reply {
        let incoming = Incoming::from_request(request);
        let url = request.url().to_owned();
        let mut request_id = String::new();
        match self.dispatch(&incoming, &url, request, &mut request_id) {
            Ok(reply) => reply,
            Err(fail) => fail.reply(&request_id),
        }
    }

    fn dispatch(
        &self,
        incoming: &Incoming,
        url: &str,
        request: &mut Request,
        request_id: &mut String,
    ) -> Outcome<Reply> {
        let Some(route) = incoming.path.strip_prefix(API_PREFIX) else {
            return Err(Fail::NotFound);
        };
        let method = incoming.method.as_str();
        let approval = route
            .strip_prefix("approvals/")
            .filter(|id| !id.is_empty() && !id.contains('/'));
        match (method, route, approval) {
            ("GET", "health", _) => return Ok(json_reply(200, &json!({"status": "ok"}))),
            ("POST", "authorize" | "approvals" | "route" | "audit", _) | ("GET", _, Some(_)) => {}
            (_, "health" | "authorize" | "approvals" | "route" | "audit", _) | (_, _, Some(_)) => {
                return Err(Fail::Method);
            }
            _ => return Err(Fail::NotFound),
        }
        let envelope = self.envelope(incoming, url, request, method == "POST")?;
        request_id.clone_from(&envelope.request_id);
        let caller = self.authenticate(&envelope)?;
        match (route, approval) {
            ("authorize", _) => self.authorize(&envelope, &caller),
            ("approvals", _) => self.request_approval(&envelope, &caller),
            ("route", _) => self.route(&envelope, &caller),
            ("audit", _) => self.audit(&envelope, &caller),
            (_, Some(id)) => self.approval_status(&envelope, &caller, id),
            _ => Err(Fail::NotFound),
        }
    }

    /// POST: a JSON object body (`application/json`, 1 B–64 KiB). GET: the query string.
    fn envelope(
        &self,
        incoming: &Incoming,
        url: &str,
        request: &mut Request,
        post: bool,
    ) -> Outcome<Envelope> {
        let fields: Map<String, Value> = if post {
            let length = incoming
                .content_length("0")
                .ok_or(Fail::Bad("content_length"))?;
            if length <= 0 || length > MAX_BODY {
                return Err(Fail::Bad("content_length"));
            }
            let content_type = incoming.header("Content-Type").unwrap_or("");
            if content_type.split(';').next().map(str::trim) != Some("application/json") {
                return Err(Fail::Bad("content_type"));
            }
            let body = read_body(
                request,
                usize::try_from(length).map_err(|_| Fail::Bad("body"))?,
            );
            match serde_json::from_slice::<Value>(&body) {
                Ok(Value::Object(map)) => map,
                _ => return Err(Fail::Bad("json")),
            }
        } else {
            let query = url.split_once('?').map_or("", |(_, q)| q);
            let mut map = Map::new();
            for (key, value) in form_urlencoded::parse(query.as_bytes()) {
                map.insert(key.into_owned(), Value::String(value.into_owned()));
            }
            map
        };
        let token = incoming
            .header("Authorization")
            .and_then(|h| h.strip_prefix("Bearer "))
            .unwrap_or("")
            .to_owned();
        let get = |name: &str| -> String {
            fields
                .get(name)
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_owned()
        };
        let envelope = Envelope {
            token,
            actor: get("actor_id"),
            profile: get("profile"),
            session_key: get("session_key"),
            request_id: get("request_id"),
            fields,
        };
        if !uuid_ok(&envelope.request_id) {
            return Err(Fail::Bad("request_id"));
        }
        if !token_ok(&envelope.token) {
            return Err(Fail::Token);
        }
        if !actor_ok(&envelope.actor) {
            return Err(Fail::Bad("actor_id"));
        }
        if !profile_ok(&envelope.profile) {
            return Err(Fail::Bad("profile"));
        }
        if !printable_ok(&envelope.session_key, 512) {
            return Err(Fail::Bad("session_key"));
        }
        Ok(envelope)
    }

    fn authenticate(&self, envelope: &Envelope) -> Outcome<Caller> {
        let results = self
            .db
            .run(
                Some(&envelope.request_id),
                &["SELECT decision, org_id, member_id, role FROM \
                   company.governance_authenticate(:'token', :'profile', :'actor')"],
                &[
                    ("token", &sha256_hex(&envelope.token)),
                    ("profile", &envelope.profile),
                    ("actor", &envelope.actor),
                ],
            )
            .map_err(|_| Fail::Unavailable)?;
        let row = first_row(results).ok_or(Fail::Unavailable)?;
        match cell(&row, 0).as_str() {
            "allow" => {
                let (org, member) = (cell(&row, 1), cell(&row, 2));
                if !uuid_ok(&org) || !uuid_ok(&member) {
                    return Err(Fail::Unavailable);
                }
                Ok(Caller { org, member })
            }
            "unregistered_actor" => Err(Fail::Actor("unregistered_actor")),
            "actor_mismatch" => Err(Fail::Actor("actor_mismatch")),
            _ => Err(Fail::Token),
        }
    }

    /// Run `statements` after the session context of `caller`.
    fn as_caller(
        &self,
        envelope: &Envelope,
        caller: &Caller,
        statements: &[&str],
        vars: &[(&str, &str)],
    ) -> Outcome<Vec<Vec<Row>>> {
        let mut all = vec![SESSION_CONTEXT];
        all.extend_from_slice(statements);
        let mut variables = vec![
            ("org", caller.org.as_str()),
            ("member", caller.member.as_str()),
        ];
        variables.extend_from_slice(vars);
        let mut results = self
            .db
            .run(Some(&envelope.request_id), &all, &variables)
            .map_err(|_| Fail::Unavailable)?;
        results.remove(0);
        Ok(results)
    }

    fn action_and_digest<'a>(&self, envelope: &'a Envelope) -> Outcome<(&'a str, &'a str, String)> {
        let action = envelope.text("action").unwrap_or("");
        if !action_ok(action) {
            return Err(Fail::Bad("action"));
        }
        let digest = envelope.text("digest").unwrap_or("");
        if !digest_ok(digest) {
            return Err(Fail::Bad("digest"));
        }
        let target = envelope.optional("target")?.unwrap_or(action);
        if !printable_ok(target, 256) {
            return Err(Fail::Bad("target"));
        }
        Ok((action, digest, context_digest(&envelope.profile, target)))
    }

    fn authorize(&self, envelope: &Envelope, caller: &Caller) -> Outcome<Reply> {
        let (action, digest, context) = self.action_and_digest(envelope)?;
        let approval = envelope.optional("approval_id")?.unwrap_or("");
        if !approval.is_empty() && !uuid_ok(approval) {
            return Err(Fail::Bad("approval_id"));
        }
        // C06 identity binding: all four or none.
        let identity = match envelope.fields.get("identity") {
            None | Some(Value::Null) => None,
            Some(Value::Object(map)) => {
                let field = |name: &str| map.get(name).and_then(Value::as_str).unwrap_or("");
                let (assistant, secret, provider, output) = (
                    field("assistant_id"),
                    field("secret_id"),
                    field("provider"),
                    field("output_id"),
                );
                if !uuid_ok(assistant)
                    || !uuid_ok(secret)
                    || !uuid_ok(output)
                    || !printable_ok(provider, 64)
                {
                    return Err(Fail::Bad("identity"));
                }
                Some([assistant, secret, provider, output])
            }
            Some(_) => return Err(Fail::Bad("identity")),
        };
        let [assistant, secret, provider, output] = identity.unwrap_or(["", "", "", ""]);
        let sql = format!(
            "SELECT decision, reason_code, policy_version, approval_id, {EXPIRES} FROM \
             company.governance_authorize(:'action', :'digest', :'context', \
             NULLIF(:'approval', '')::uuid, NULLIF(:'assistant', '')::uuid, \
             NULLIF(:'secret', '')::uuid, NULLIF(:'provider', ''), NULLIF(:'output', '')::uuid)"
        );
        let results = self.as_caller(
            envelope,
            caller,
            &[&sql],
            &[
                ("action", action),
                ("digest", digest),
                ("context", &context),
                ("approval", approval),
                ("assistant", assistant),
                ("secret", secret),
                ("provider", provider),
                ("output", output),
            ],
        )?;
        let row = first_row(results).ok_or(Fail::Unavailable)?;
        let decision = cell(&row, 0);
        let mut body = json!({
            "decision": match decision.as_str() {
                "allow" => "allow",
                "pending" => "pending",
                _ => "deny",
            },
            "reason": cell(&row, 1),
            "policy_version": cell(&row, 2).parse::<i64>().unwrap_or(0),
            "approval_id": opt_cell(&row, 3),
            "expires_at": opt_cell(&row, 4),
            "request_id": envelope.request_id,
        });
        if decision == "pending" {
            let id = cell(&row, 3);
            if !uuid_ok(&id) {
                return Err(Fail::Unavailable);
            }
            body["message"] = Value::String(pending_message(&id));
        }
        Ok(json_reply(200, &body))
    }

    fn request_approval(&self, envelope: &Envelope, caller: &Caller) -> Outcome<Reply> {
        let (action, digest, context) = self.action_and_digest(envelope)?;
        let sql = format!(
            "SELECT decision, approval_id, state, {EXPIRES} FROM \
             company.governance_request_approval(:'action', :'digest', :'context')"
        );
        let results = self.as_caller(
            envelope,
            caller,
            &[&sql],
            &[
                ("action", action),
                ("digest", digest),
                ("context", &context),
            ],
        )?;
        let row = first_row(results).ok_or(Fail::Unavailable)?;
        let decision = cell(&row, 0);
        let body = if matches!(decision.as_str(), "created" | "existing") {
            let id = cell(&row, 1);
            json!({
                "decision": "pending",
                "reason": decision,
                "approval_id": id,
                "state": cell(&row, 2),
                "expires_at": opt_cell(&row, 3),
                "message": pending_message(&id),
                "request_id": envelope.request_id,
            })
        } else {
            json!({"decision": "deny", "reason": decision, "request_id": envelope.request_id})
        };
        Ok(json_reply(200, &body))
    }

    fn approval_status(&self, envelope: &Envelope, caller: &Caller, id: &str) -> Outcome<Reply> {
        if !uuid_ok(id) {
            return Err(Fail::NotFound);
        }
        let sql = format!(
            "SELECT id, CASE WHEN state IN ('pending', 'approved') AND expires_at <= now() \
             THEN 'expired' ELSE state END, action, {EXPIRES} FROM company.approvals \
             WHERE id = :'approval'::uuid AND requester_id = :'member'::uuid"
        );
        let results = self.as_caller(envelope, caller, &[&sql], &[("approval", id)])?;
        let row = first_row(results).ok_or(Fail::NotFound)?;
        Ok(json_reply(
            200,
            &json!({
                "approval_id": cell(&row, 0),
                "state": cell(&row, 1),
                "action": cell(&row, 2),
                "expires_at": opt_cell(&row, 3),
                "request_id": envelope.request_id,
            }),
        ))
    }

    fn route(&self, envelope: &Envelope, caller: &Caller) -> Outcome<Reply> {
        let task = envelope.text("task_class").unwrap_or("");
        if !chars_ok(task, 64, |i, c| {
            c.is_ascii_lowercase() || (i > 0 && (c.is_ascii_digit() || c == '_' || c == '-'))
        }) {
            return Err(Fail::Bad("task_class"));
        }
        let sensitivity = envelope.optional("sensitivity")?.unwrap_or("normal");
        if !matches!(sensitivity, "normal" | "sensitive") {
            return Err(Fail::Bad("sensitivity"));
        }
        // The decision row, the selected model's billing facts for the second check, and the
        // audit row (sensitive work never goes to a premium tier).
        let results = self.as_caller(
            envelope,
            caller,
            &[
                "SELECT decision, reason_code, selected_provider, selected_model, selected_tier, \
                 fallback_provider, fallback_model FROM company.llm_route_decision(:'task')",
                "SELECT m.id, m.provider, m.model_name, m.tier, m.billing_mode, \
                 m.monthly_cap_usd::float8, COALESCE(c.spend_usd, 0)::float8, \
                 (m.billing_approved_at IS NOT NULL AND m.billing_approved_by IS NOT NULL) \
                 FROM company.llm_models m LEFT JOIN company.llm_budget_counters c \
                 ON c.org_id = m.org_id AND c.model_id = m.id \
                 AND c.month_key = to_char(now() AT TIME ZONE 'utc', 'YYYY-MM') \
                 WHERE m.state = 'active' AND m.id = \
                 (SELECT d.selected_model_id FROM company.llm_route_decision(:'task') d)",
                "SELECT company.c07_record_audit('routing', 'llm_route', :'task', \
                 CASE WHEN d.decision NOT IN ('allow', 'fallback') THEN 'deny' \
                 WHEN :'sensitivity' = 'sensitive' AND d.selected_tier = 'premium' THEN 'deny' \
                 ELSE 'allow' END, \
                 CASE WHEN d.decision IN ('allow', 'fallback') AND :'sensitivity' = 'sensitive' \
                 AND d.selected_tier = 'premium' THEN 'sensitivity_tier' ELSE d.reason_code END, \
                 NULL, jsonb_build_object('tier', d.selected_tier, 'sensitivity', :'sensitivity')) \
                 FROM company.llm_route_decision(:'task') d",
            ],
            &[("task", task), ("sensitivity", sensitivity)],
        )?;
        let mut results = results.into_iter();
        let decision_row = results
            .next()
            .and_then(|rows| rows.into_iter().next())
            .ok_or(Fail::Unavailable)?;
        let model_row = results.next().and_then(|rows| rows.into_iter().next());
        let decision = cell(&decision_row, 0);
        let deny = |reason: &str| json!({"decision": "deny", "reason": reason, "request_id": envelope.request_id});
        if !matches!(decision.as_str(), "allow" | "fallback") {
            return Ok(json_reply(200, &deny(&cell(&decision_row, 1))));
        }
        let Some(model_row) = model_row else {
            return Ok(json_reply(200, &deny("model_unavailable")));
        };
        let model = crate::llm_router::Model {
            id: cell(&model_row, 0),
            provider: cell(&model_row, 1),
            name: cell(&model_row, 2),
            tier: cell(&model_row, 3),
            billing_mode: cell(&model_row, 4),
            monthly_cap: cell(&model_row, 5).parse().unwrap_or(0.0),
            month_spend: cell(&model_row, 6).parse().unwrap_or(f64::INFINITY),
            approved: cell(&model_row, 7) == "t",
        };
        let (usable, why) = model.usable();
        if !usable {
            return Ok(json_reply(200, &deny(why)));
        }
        if sensitivity == "sensitive" && model.tier == "premium" {
            return Ok(json_reply(200, &deny("sensitivity_tier")));
        }
        Ok(json_reply(
            200,
            &json!({
                "decision": decision,
                "reason": cell(&decision_row, 1),
                "provider": model.provider,
                "model": model.name,
                "tier": model.tier,
                "fallback": {
                    "provider": opt_cell(&decision_row, 5),
                    "model": opt_cell(&decision_row, 6),
                },
                "request_id": envelope.request_id,
            }),
        ))
    }

    fn audit(&self, envelope: &Envelope, caller: &Caller) -> Outcome<Reply> {
        let event = envelope.text("event").unwrap_or("");
        if !chars_ok(event, 64, |i, c| {
            c.is_ascii_lowercase() || (i > 0 && (c.is_ascii_digit() || c == '_' || c == '.'))
        }) {
            return Err(Fail::Bad("event"));
        }
        let outcome = envelope.text("outcome").unwrap_or("");
        if !matches!(outcome, "allow" | "deny" | "error" | "ok" | "info") {
            return Err(Fail::Bad("outcome"));
        }
        let resource = envelope.optional("action")?.unwrap_or("");
        if !resource.is_empty() && !action_ok(resource) {
            return Err(Fail::Bad("action"));
        }
        let reason = envelope.optional("reason")?.unwrap_or("");
        if !reason.is_empty()
            && !chars_ok(reason, 64, |_, c| {
                c.is_ascii_alphanumeric() || c == '_' || c == '-' || c == '.'
            })
        {
            return Err(Fail::Bad("reason"));
        }
        let mut metadata = match envelope.fields.get("metadata") {
            None | Some(Value::Null) => Map::new(),
            Some(Value::Object(map)) => map.clone(),
            Some(_) => return Err(Fail::Bad("metadata")),
        };
        metadata.insert("profile".into(), Value::String(envelope.profile.clone()));
        metadata.insert(
            "session".into(),
            Value::String(sha256_hex(&envelope.session_key)[..16].to_owned()),
        );
        metadata.insert("source".into(), Value::String("oaos-governance".into()));
        let metadata = Value::Object(metadata);
        audit_metadata_ok(&metadata).map_err(Fail::Bad)?;
        let text = serde_json::to_string(&metadata).map_err(|_| Fail::Bad("metadata"))?;
        self.as_caller(
            envelope,
            caller,
            &[
                "SELECT company.c07_record_audit('runtime', :'event', NULLIF(:'resource', ''), \
               :'outcome', NULLIF(:'reason', ''), NULL, :'metadata'::jsonb)",
            ],
            &[
                ("event", event),
                ("resource", resource),
                ("outcome", outcome),
                ("reason", reason),
                ("metadata", &text),
            ],
        )?;
        Ok(json_reply(
            200,
            &json!({"decision": "recorded", "request_id": envelope.request_id}),
        ))
    }
}

// --- unix socket ------------------------------------------------------------------------------

/// `$OAOS_COMPANY_GOVERNANCE_SOCKET` (absolute) or `$HOME/.config/oaos-company/governance.sock`.
pub fn socket_path(env: &HashMap<String, String>) -> Option<std::path::PathBuf> {
    if let Some(path) = env
        .get("OAOS_COMPANY_GOVERNANCE_SOCKET")
        .filter(|p| !p.is_empty())
    {
        let path = std::path::PathBuf::from(path);
        return path.is_absolute().then_some(path);
    }
    let home = env.get("HOME").filter(|h| !h.is_empty())?;
    Some(
        std::path::Path::new(home)
            .join(".config/oaos-company")
            .join(SOCKET_FILE),
    )
}

#[derive(Debug, PartialEq, Eq)]
pub enum SocketError {
    /// The directory does not exist: this host has no Company config directory (not E).
    NoDirectory,
    /// Unsafe directory, a non-socket file in the way, or bind/permission failure.
    Unsafe(&'static str),
}

/// Bind the 0600 socket in a 0700 directory owned by this account. A stale socket of this
/// account is replaced; any other file at the path is refused.
pub fn bind_socket(
    path: &std::path::Path,
) -> Result<std::os::unix::net::UnixListener, SocketError> {
    use std::os::unix::fs::{FileTypeExt as _, MetadataExt as _, PermissionsExt as _};
    let uid = rustix::process::getuid().as_raw();
    let dir = path.parent().ok_or(SocketError::Unsafe("socket path"))?;
    let meta = match std::fs::symlink_metadata(dir) {
        Ok(meta) => meta,
        Err(_) => return Err(SocketError::NoDirectory),
    };
    if !meta.is_dir() || meta.uid() != uid || meta.mode() & 0o077 != 0 {
        return Err(SocketError::Unsafe(
            "socket directory must be a 0700 directory of this account",
        ));
    }
    if let Ok(existing) = std::fs::symlink_metadata(path) {
        if !existing.file_type().is_socket() || existing.uid() != uid {
            return Err(SocketError::Unsafe(
                "a non-socket file is at the socket path",
            ));
        }
        std::fs::remove_file(path).map_err(|_| SocketError::Unsafe("stale socket"))?;
    }
    let previous = rustix::process::umask(rustix::fs::Mode::from_raw_mode(0o177));
    let bound = std::os::unix::net::UnixListener::bind(path);
    rustix::process::umask(previous);
    let listener = bound.map_err(|_| SocketError::Unsafe("cannot bind the socket"))?;
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600))
        .map_err(|_| SocketError::Unsafe("cannot set socket mode"))?;
    let mode = std::fs::symlink_metadata(path)
        .map(|m| m.mode() & 0o777)
        .unwrap_or(0);
    if mode != 0o600 {
        return Err(SocketError::Unsafe("socket mode is not 0600"));
    }
    Ok(listener)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn validators() {
        assert!(uuid_ok("0f8fad5b-d9cb-469f-a165-70867728950e"));
        assert!(!uuid_ok("0F8FAD5B-D9CB-469F-A165-70867728950E"));
        assert!(!uuid_ok("0f8fad5bd9cb469fa16570867728950e"));
        assert!(profile_ok("alice") && profile_ok("team_a-1"));
        assert!(!profile_ok("-x") && !profile_ok("Alice") && !profile_ok(""));
        assert!(!profile_ok(&"a".repeat(65)));
        assert!(actor_ok("project-member-1") && actor_ok("u9x.k_2"));
        assert!(!actor_ok(".x") && !actor_ok("a b") && !actor_ok("a/b"));
        assert!(action_ok("tool.file.read_file"));
        assert!(action_ok("tool.browser-cdp.browser_cdp"));
        assert!(action_ok("mcp.github.create_issue"));
        assert!(action_ok("mail.send"));
        assert!(!action_ok("tool"));
        assert!(!action_ok("Tool.file.read"));
        assert!(!action_ok("tool..x"));
        assert!(!action_ok("tool.a.b.c.d.e"));
        assert!(!action_ok("tool.file.read file"));
        assert!(digest_ok(&"a".repeat(64)) && !digest_ok(&"A".repeat(64)));
        assert!(token_ok(&"x".repeat(43)) && !token_ok("short") && !token_ok(&"x+".repeat(20)));
        assert!(printable_ok("agent:main:mattermost:dm:abc", 512));
        assert!(!printable_ok("a\nb", 512) && !printable_ok("", 512));
    }

    #[test]
    fn sensitive_names_match_migration_015() {
        for name in [
            "token",
            "Secret",
            "PASSWORD",
            "api_key",
            "api-key",
            "Authorization",
            "cookie",
            "csrf",
            "private_key",
            "refresh_token",
            "client_secret",
            "db_password",
            "body",
            "prompt",
            "nonce",
            "key",
        ] {
            assert!(sensitive_name(name), "{name}");
        }
        for name in [
            "tool",
            "duration_ms",
            "status",
            "session",
            "keyboard",
            "monkey_count",
        ] {
            assert!(!sensitive_name(name), "{name}");
        }
    }

    #[test]
    fn audit_metadata_is_a_summary() {
        assert!(audit_metadata_ok(&json!({"duration_ms": 12, "status": "ok"})).is_ok());
        assert_eq!(
            audit_metadata_ok(&json!({"nested": {"deeper": {"api_key": "x"}}})),
            Err("sensitive_metadata")
        );
        assert_eq!(
            audit_metadata_ok(&json!({"list": [{"Token": 1}]})),
            Err("sensitive_metadata")
        );
        assert_eq!(
            audit_metadata_ok(&json!({"summary": "x".repeat(513)})),
            Err("metadata_not_summary")
        );
        assert_eq!(
            audit_metadata_ok(&json!({"a": {"b": {"c": {"d": {"e": 1}}}}})),
            Err("metadata_depth")
        );
        let many: Map<String, Value> = (0..100)
            .map(|i| (format!("field_{i}"), Value::String("y".repeat(60))))
            .collect();
        assert_eq!(
            audit_metadata_ok(&Value::Object(many)),
            Err("metadata_size")
        );
        assert_eq!(audit_metadata_ok(&json!([1])), Err("metadata"));
    }

    #[test]
    fn context_digest_binds_profile_and_target() {
        let a = context_digest("alice", "tool.file.write_file");
        assert_eq!(a.len(), 64);
        assert_ne!(a, context_digest("bob", "tool.file.write_file"));
        assert_ne!(a, context_digest("alice", "tool.file.patch"));
        assert_eq!(a, context_digest("alice", "tool.file.write_file"));
    }

    #[test]
    fn pending_message_matches_adr() {
        assert_eq!(
            pending_message("0f8fad5b-d9cb-469f-a165-70867728950e"),
            "관리자 승인 대기(요청 #0f8fad5b, 10분) — 승인 후 다시 요청하세요"
        );
    }

    #[test]
    fn failures_are_denials() {
        for (fail, status) in [
            (Fail::Bad("x"), 400),
            (Fail::Token, 401),
            (Fail::Actor("actor_mismatch"), 403),
            (Fail::NotFound, 404),
            (Fail::Method, 405),
            (Fail::Unavailable, 503),
        ] {
            let reply = fail.reply("r");
            assert_eq!(reply.status, status);
            let body: Value = serde_json::from_slice(&reply.body).expect("json");
            assert_eq!(body["decision"], "deny");
        }
    }

    #[test]
    fn socket_path_and_permissions() {
        let env: HashMap<String, String> = [("HOME".to_owned(), "/home/x".to_owned())].into();
        assert_eq!(
            socket_path(&env),
            Some(std::path::PathBuf::from(
                "/home/x/.config/oaos-company/governance.sock"
            ))
        );
        let relative: HashMap<String, String> = [(
            "OAOS_COMPANY_GOVERNANCE_SOCKET".to_owned(),
            "rel.sock".to_owned(),
        )]
        .into();
        assert_eq!(socket_path(&relative), None);

        use std::os::unix::fs::{MetadataExt as _, PermissionsExt as _};
        let base = std::env::temp_dir().join(format!(
            "oaos-gov-{}-{}",
            std::process::id(),
            super::super::util::uuid4().expect("uuid")
        ));
        assert_eq!(
            bind_socket(&base.join("missing/governance.sock")).err(),
            Some(SocketError::NoDirectory)
        );
        std::fs::create_dir(&base).expect("dir");
        std::fs::set_permissions(&base, std::fs::Permissions::from_mode(0o755)).expect("chmod");
        let path = base.join(SOCKET_FILE);
        assert!(matches!(bind_socket(&path), Err(SocketError::Unsafe(_))));
        std::fs::set_permissions(&base, std::fs::Permissions::from_mode(0o700)).expect("chmod");
        std::fs::write(&path, b"x").expect("file");
        assert!(matches!(bind_socket(&path), Err(SocketError::Unsafe(_))));
        std::fs::remove_file(&path).expect("rm");
        let listener = bind_socket(&path).expect("bind");
        assert_eq!(
            std::fs::metadata(&path).expect("meta").mode() & 0o777,
            0o600
        );
        drop(listener);
        // A stale socket of this account is replaced.
        let again = bind_socket(&path).expect("rebind");
        drop(again);
        let _ = std::fs::remove_dir_all(&base);
    }
}
