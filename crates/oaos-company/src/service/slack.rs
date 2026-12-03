// SPDX-License-Identifier: BUSL-1.1
// Company edition: see LICENSE-COMPANY at the repository root.
//! `POST /company/slack/events` (ADR 0001 §3.7, R5; docs/spec/company-service.md §14.2): the
//! Slack Events API receiver of C11.
//!
//! * Signature `v0=HMAC-SHA256(SLACK_SIGNING_SECRET, "v0:<timestamp>:<body>")` on the raw body,
//!   timestamp within 300 seconds (the `adapters` rule), before anything is parsed or stored.
//! * `url_verification` answers the challenge. `event_callback` goes to
//!   `runtime_slack_event` (migration 028): dedup per event_id, the organization's selected
//!   Slack app for that team, the sender's active Slack account, an active member with an
//!   active assistant. A routed event writes `integration/external_roundtrip` (the C11
//!   round-trip evidence); a denied one `integration/slack_event_denied`. Both are acknowledged
//!   with 200 so Slack does not retry.
//! * Forward (optional, `OAOS_COMPANY_SLACK_FORWARD_URL`, loopback `http://` only, `{profile}`
//!   replaced by the member's live profile): the Hermes webhook platform's generic V2 signature
//!   (`X-Webhook-Timestamp`, `X-Webhook-Signature-V2` = HMAC-SHA256 of `<ts>.<body>` with
//!   `OAOS_COMPANY_SLACK_FORWARD_SECRET`, `X-Request-ID` = event_id). A failed forward answers
//!   503 so Slack retries; the retry is processed again (state `forward_failed`).
//!
//! Nothing of the event body is logged or audited (event type only).

use std::collections::HashMap;
use std::sync::OnceLock;
use std::time::Duration;

use serde_json::{Value, json};
use tiny_http::Request;

use super::db::{Db, Row};
use super::http::{Incoming, Reply, read_body};
use super::util::{ct_eq, hmac_hex};
use crate::adapters::SlackAdapter;

pub const EVENTS_PATH: &str = "/company/slack/events";
const MAX_BODY: i64 = 1024 * 1024;
pub const MAX_SKEW: i64 = 300;

fn json_reply(status: u16, value: &Value) -> Reply {
    let mut body = serde_json::to_vec(value).unwrap_or_default();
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

fn deny(status: u16, reason: &str) -> Reply {
    json_reply(status, &json!({"ok": false, "reason": reason}))
}

/// Signature and replay window on the raw body.
pub fn verify(
    secret: &str,
    timestamp: &str,
    signature: &str,
    body: &[u8],
    now: i64,
) -> Result<(), &'static str> {
    if secret.is_empty() {
        return Err("not_configured");
    }
    if signature.is_empty() {
        return Err("signature_missing");
    }
    let stamp: i64 = timestamp.trim().parse().map_err(|_| "stale_timestamp")?;
    if now
        .checked_sub(stamp)
        .is_none_or(|skew| skew.abs() > MAX_SKEW)
    {
        return Err("stale_timestamp");
    }
    if !ct_eq(&SlackAdapter::signature(secret, timestamp, body), signature) {
        return Err("signature_mismatch");
    }
    Ok(())
}

/// The forward URL for this member: loopback `http://` only; `{profile}` needs a live profile.
pub fn forward_url(template: &str, profile: Option<&str>) -> Option<String> {
    let url = if template.contains("{profile}") {
        template.replace(
            "{profile}",
            profile.filter(|p| super::governance::profile_ok(p))?,
        )
    } else {
        template.to_owned()
    };
    let split = super::util::urlsplit(&url);
    let host = super::util::hostname(&url);
    (split.scheme == "http" && matches!(host.as_str(), "127.0.0.1" | "localhost" | "::1"))
        .then_some(url)
}

/// Hermes webhook generic V2: hex HMAC-SHA256 of `<timestamp>.<body>`.
pub fn hermes_signature(secret: &str, timestamp: &str, body: &[u8]) -> String {
    let mut message = timestamp.as_bytes().to_vec();
    message.push(b'.');
    message.extend_from_slice(body);
    hmac_hex(secret.as_bytes(), &message)
}

fn agent() -> &'static ureq::Agent {
    static AGENT: OnceLock<ureq::Agent> = OnceLock::new();
    AGENT.get_or_init(|| {
        ureq::Agent::config_builder()
            .timeout_global(Some(Duration::from_secs(10)))
            .http_status_as_error(false)
            .max_redirects(0)
            .build()
            .into()
    })
}

fn first(results: Vec<Vec<Row>>) -> Option<Row> {
    results.into_iter().last()?.into_iter().next()
}

fn cell(row: &Row, index: usize) -> String {
    row.get(index).cloned().flatten().unwrap_or_default()
}

fn text<'a>(value: &'a Value, pointer: &str) -> &'a str {
    value.pointer(pointer).and_then(Value::as_str).unwrap_or("")
}

pub fn handle(env: &HashMap<String, String>, db: &Db, rid: &str, request: &mut Request) -> Reply {
    let incoming = Incoming::from_request(request);
    let Some(length) = incoming.content_length("0") else {
        return deny(400, "content_length");
    };
    if length <= 0 || length > MAX_BODY {
        return deny(400, "content_length");
    }
    let body = read_body(request, usize::try_from(length).unwrap_or(0));
    let secret = env.get("SLACK_SIGNING_SECRET").map_or("", |s| s.trim());
    if let Err(reason) = verify(
        secret,
        incoming.header("X-Slack-Request-Timestamp").unwrap_or(""),
        incoming.header("X-Slack-Signature").unwrap_or(""),
        &body,
        super::oauth::now(),
    ) {
        return deny(if reason == "not_configured" { 503 } else { 401 }, reason);
    }
    let Ok(payload) = serde_json::from_slice::<Value>(&body) else {
        return deny(400, "json");
    };
    match text(&payload, "/type") {
        "url_verification" => {
            let challenge = text(&payload, "/challenge");
            if challenge.is_empty() || challenge.len() > 256 {
                return deny(400, "challenge");
            }
            json_reply(200, &json!({"challenge": challenge}))
        }
        "event_callback" => event(env, db, rid, &payload),
        _ => json_reply(200, &json!({"ok": true, "ignored": true})),
    }
}

fn event(env: &HashMap<String, String>, db: &Db, rid: &str, payload: &Value) -> Reply {
    let org = env
        .get("OAOS_COMPANY_ORG_SLUG")
        .filter(|s| !s.is_empty())
        .map_or("company", String::as_str);
    let event_id = text(payload, "/event_id");
    let team = text(payload, "/team_id");
    let subject = text(payload, "/event/user");
    let kind = text(payload, "/event/type");
    let Ok(results) = db.run(
        Some(rid),
        &["SELECT decision, reason, project_user_id, profile FROM \
           company.runtime_slack_event(:'org', :'team', :'event', NULLIF(:'subject', ''), :'kind')"],
        &[
            ("org", org),
            ("team", team),
            ("event", event_id),
            ("subject", subject),
            ("kind", kind),
        ],
    ) else {
        // Slack retries on 5xx; nothing was recorded.
        return deny(503, "unavailable");
    };
    let Some(row) = first(results) else {
        return deny(503, "unavailable");
    };
    match cell(&row, 0).as_str() {
        "routed" => {}
        "duplicate" => return json_reply(200, &json!({"ok": true, "duplicate": true})),
        "denied" => {
            return json_reply(
                200,
                &json!({"ok": true, "routed": false, "reason": cell(&row, 1)}),
            );
        }
        _ => return deny(400, "event"),
    }
    let Some(template) = env
        .get("OAOS_COMPANY_SLACK_FORWARD_URL")
        .filter(|v| !v.trim().is_empty())
    else {
        return json_reply(
            200,
            &json!({"ok": true, "routed": true, "forwarded": false}),
        );
    };
    let profile = Some(cell(&row, 3)).filter(|p| !p.is_empty());
    if template.contains("{profile}") && profile.is_none() {
        // The member has no live profile (C19): a retry cannot help, so Slack is not asked to.
        let _ = db.run(
            Some(rid),
            &["SELECT company.runtime_slack_forwarded(:'org', :'event', false)"],
            &[("org", org), ("event", event_id)],
        );
        return json_reply(
            200,
            &json!({"ok": true, "routed": true, "forwarded": false, "reason": "no_profile"}),
        );
    }
    let forward_secret = env
        .get("OAOS_COMPANY_SLACK_FORWARD_SECRET")
        .map_or("", |s| s.trim());
    let ok = match forward_url(template.trim(), profile.as_deref()) {
        Some(url) if !forward_secret.is_empty() => {
            let body = serde_json::to_vec(&json!({
                "oaos": {
                    "actor": cell(&row, 2),
                    "profile": profile,
                    "event_id": event_id,
                    "team_id": team,
                },
                "slack": payload.get("event").cloned().unwrap_or(Value::Null),
            }))
            .unwrap_or_default();
            let stamp = super::oauth::now().to_string();
            agent()
                .post(&url)
                .header("Content-Type", "application/json")
                .header("X-Webhook-Timestamp", &stamp)
                .header(
                    "X-Webhook-Signature-V2",
                    &hermes_signature(forward_secret, &stamp, &body),
                )
                .header("X-Request-ID", event_id)
                .send(&body[..])
                .is_ok_and(|r| r.status().is_success())
        }
        _ => false,
    };
    let _ = db.run(
        Some(rid),
        &["SELECT company.runtime_slack_forwarded(:'org', :'event', :'ok'::boolean)"],
        &[
            ("org", org),
            ("event", event_id),
            ("ok", if ok { "true" } else { "false" }),
        ],
    );
    if ok {
        json_reply(200, &json!({"ok": true, "routed": true, "forwarded": true}))
    } else {
        // Slack retries; the retry is processed again (state forward_failed).
        deny(503, "forward_failed")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn signature_and_replay_window() {
        let body = br#"{"type":"event_callback"}"#;
        let sig = SlackAdapter::signature("topsecret", "1000", body);
        assert_eq!(verify("topsecret", "1000", &sig, body, 1000), Ok(()));
        assert_eq!(verify("topsecret", "1000", &sig, body, 1300), Ok(()));
        assert_eq!(
            verify("topsecret", "1000", &sig, body, 1301),
            Err("stale_timestamp")
        );
        assert_eq!(
            verify("topsecret", "1000", &sig, body, 699),
            Err("stale_timestamp")
        );
        assert_eq!(
            verify("other", "1000", &sig, body, 1000),
            Err("signature_mismatch")
        );
        assert_eq!(
            verify("topsecret", "1000", &sig, b"{}", 1000),
            Err("signature_mismatch")
        );
        assert_eq!(
            verify("topsecret", "1000", "", body, 1000),
            Err("signature_missing")
        );
        assert_eq!(verify("", "1000", &sig, body, 1000), Err("not_configured"));
        assert_eq!(
            verify("topsecret", "x", &sig, body, 1000),
            Err("stale_timestamp")
        );
    }

    #[test]
    fn forward_urls_are_loopback_and_profile_bound() {
        assert_eq!(
            forward_url(
                "http://127.0.0.1:8644/p/{profile}/webhooks/oaos-slack",
                Some("oaos-u1")
            )
            .as_deref(),
            Some("http://127.0.0.1:8644/p/oaos-u1/webhooks/oaos-slack")
        );
        assert_eq!(
            forward_url("http://127.0.0.1:8644/p/{profile}/webhooks/x", None),
            None
        );
        assert_eq!(
            forward_url("http://127.0.0.1:8644/p/{profile}/webhooks/x", Some("../x")),
            None
        );
        assert_eq!(forward_url("https://hooks.example/x", None), None);
        assert_eq!(forward_url("http://10.0.0.1/x", None), None);
        assert_eq!(
            forward_url("http://localhost:8644/webhooks/oaos-slack", None).as_deref(),
            Some("http://localhost:8644/webhooks/oaos-slack")
        );
    }

    #[test]
    fn hermes_v2_signature() {
        // hmac-sha256("k", "1.{}")
        assert_eq!(hermes_signature("k", "1", b"{}").len(), 64);
        assert_ne!(
            hermes_signature("k", "1", b"{}"),
            hermes_signature("k", "2", b"{}")
        );
    }
}
