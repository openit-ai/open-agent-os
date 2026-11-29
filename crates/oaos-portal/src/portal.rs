//! Portal behaviour (docs/spec/project-portal.md §3–§5).

use std::collections::HashMap;

use rusqlite::params;
use serde_json::{Value, json};

use crate::outbound::Outbound;
use crate::store::{Store, audit};
use crate::util::{
    char_len, code_hash, ct_eq, is_email, is_invite_id, is_mm_id, is_six_digits, now, sha256_hex,
    sign, six_digit_code, token_urlsafe,
};
use oaos_env::env_put;

pub const CODE_TTL: i64 = 600;
pub const CODE_ATTEMPTS: i64 = 5;
pub const UNVERIFIED_PURGE: i64 = 86400;

/// Failures that end a request with an error page.
#[derive(Debug)]
pub enum PortalError {
    /// Missing or short callback secret (P-06) → 503.
    Config(String),
    Db(rusqlite::Error),
}

impl From<rusqlite::Error> for PortalError {
    fn from(error: rusqlite::Error) -> Self {
        Self::Db(error)
    }
}

impl std::fmt::Display for PortalError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Config(message) => f.write_str(message),
            Self::Db(error) => write!(f, "database: {error}"),
        }
    }
}

impl std::error::Error for PortalError {}

type Result<T> = std::result::Result<T, PortalError>;

pub struct Portal {
    pub store: Store,
    pub out: Outbound,
}

fn truthy(value: Option<&Value>) -> bool {
    match value {
        None | Some(Value::Null) => false,
        Some(Value::Bool(b)) => *b,
        Some(Value::Number(n)) => n.as_f64().is_some_and(|f| f != 0.0),
        Some(Value::String(s)) => !s.is_empty(),
        Some(Value::Array(a)) => !a.is_empty(),
        Some(Value::Object(o)) => !o.is_empty(),
    }
}

pub fn text(value: Option<&Value>) -> String {
    match value {
        Some(Value::String(s)) => s.clone(),
        Some(Value::Number(n)) => n.to_string(),
        Some(Value::Bool(b)) => if *b { "True" } else { "False" }.to_owned(),
        _ => String::new(),
    }
}

fn words(value: Option<&Value>) -> Vec<String> {
    text(value).split_whitespace().map(str::to_owned).collect()
}

fn id_list(raw: &str) -> Vec<String> {
    raw.split(|c: char| c == ',' || c.is_whitespace())
        .filter(|item| is_mm_id(item))
        .map(str::to_owned)
        .collect()
}

impl Portal {
    pub fn config(&self) -> &crate::config::Config {
        &self.out.config
    }

    pub fn secret(&self) -> Result<String> {
        let value = self.config().env_value("OAOS_PORTAL_CALLBACK_SECRET");
        if char_len(&value) < 32 {
            return Err(PortalError::Config(
                "OAOS_PORTAL_CALLBACK_SECRET is absent or too short".into(),
            ));
        }
        Ok(value)
    }

    pub fn admins(&self) -> Vec<String> {
        id_list(&self.config().env_value("OAOS_PORTAL_ADMINS"))
    }

    /// Step 1 (P-20..P-27): application → mail code. Returns (result, request id).
    pub fn apply(
        &self,
        form: &HashMap<String, String>,
        ip: &str,
    ) -> Result<(&'static str, Option<String>)> {
        let field = |key: &str| form.get(key).map_or("", String::as_str).trim().to_owned();
        let (name, email, org, purpose) = (
            field("name"),
            field("email").to_lowercase(),
            field("org"),
            field("purpose"),
        );
        if !self.config().apply_open() {
            return Ok(("closed", None));
        }
        if form.get("website").is_some_and(|v| !v.is_empty()) {
            return Ok(("ignored", None));
        }
        if form.get("consent").map(String::as_str) != Some("yes") {
            return Ok(("consent", None));
        }
        let valid = (1..=80).contains(&char_len(&name))
            && char_len(&org) <= 120
            && (1..=1000).contains(&char_len(&purpose))
            && is_email(&email);
        if !valid {
            return Ok(("invalid", None));
        }
        let ip_key = format!("ip:{}", &sha256_hex(ip)[..24]);
        let mail_key = format!("mail:{}", &sha256_hex(&email)[..24]);
        if !self.store.rate_hit(&ip_key, self.config().ip_limit)?
            || !self.store.rate_hit(&mail_key, self.config().email_limit)?
        {
            return Ok(("rate", None));
        }
        let open = self.store.ids(
            "SELECT id FROM requests WHERE email = ? AND state IN ('pending','approved')",
            params![email],
        )?;
        if !open.is_empty() {
            return Ok(("exists", None));
        }
        let request_id = token_urlsafe(12);
        let code = six_digit_code();
        let secret = self.secret()?;
        self.store.tx(|tx| -> Result<()> {
            tx.execute(
                "INSERT INTO requests(id, created_at, name, email, org, purpose, state, code_hash, code_expires)
                 VALUES (?,?,?,?,?,?, 'unverified', ?, ?)",
                params![request_id, now(), name, email, org, purpose, code_hash(&secret, &request_id, &code), now() + CODE_TTL],
            )?;
            audit(tx, "applicant", "apply", Some(&request_id), "code-sent", "")?;
            Ok(())
        })?;
        let body = format!(
            "OAOS Project 이용 신청 확인 코드: {code}\n(10분 안에 신청 화면에 입력하세요.)\n\n\
             Verification code: {code} (valid for 10 minutes).\n\n\
             신청하지 않았다면 이 메일을 무시하세요. / Ignore this mail if you did not apply.\n"
        );
        if let Err(error) = self.out.send_mail(
            &email,
            "[OAOS] 이용 신청 확인 코드 / verification code",
            &body,
        ) {
            self.store.tx(|tx| -> Result<()> {
                tx.execute(
                    "DELETE FROM requests WHERE id = ? AND state = 'unverified'",
                    params![request_id],
                )?;
                audit(
                    tx,
                    "portal",
                    "apply",
                    Some(&request_id),
                    "mail-failed",
                    error.name(),
                )?;
                Ok(())
            })?;
            return Ok(("mail", None));
        }
        Ok(("code", Some(request_id)))
    }

    /// Step 2 (P-28, P-29): code → pending → administrator DM.
    pub fn verify(&self, request_id: &str, code: &str) -> Result<&'static str> {
        let Some(row) = self
            .store
            .request(request_id)?
            .filter(|r| r.state == "unverified")
        else {
            return Ok("unknown");
        };
        if row.code_expires < now() || row.code_attempts >= CODE_ATTEMPTS {
            self.store.tx(|tx| -> Result<()> {
                tx.execute(
                    "UPDATE requests SET state = 'expired', code_hash = NULL WHERE id = ? AND state = 'unverified'",
                    params![request_id],
                )?;
                audit(tx, "applicant", "verify", Some(request_id), "expired", "")?;
                Ok(())
            })?;
            return Ok("expired");
        }
        if !is_six_digits(code)
            || !ct_eq(
                &code_hash(&self.secret()?, request_id, code),
                &row.code_hash,
            )
        {
            self.store.tx(|tx| -> Result<()> {
                tx.execute(
                    "UPDATE requests SET code_attempts = code_attempts + 1 WHERE id = ?",
                    params![request_id],
                )?;
                audit(
                    tx,
                    "applicant",
                    "verify",
                    Some(request_id),
                    "wrong-code",
                    "",
                )?;
                Ok(())
            })?;
            return Ok("wrong");
        }
        self.store.tx(|tx| -> Result<()> {
            tx.execute(
                "UPDATE requests SET state = 'pending', verified_at = ?, code_hash = NULL WHERE id = ?",
                params![now(), request_id],
            )?;
            audit(tx, "applicant", "verify", Some(request_id), "pending", "")?;
            Ok(())
        })?;
        self.notify_admins(request_id)?;
        Ok("pending")
    }

    fn decision_attachment(&self, row: &crate::store::Request, secret: &str) -> Value {
        let org = if row.org.is_empty() {
            "-"
        } else {
            row.org.as_str()
        };
        let fields = json!([
            {"title": "이름 / Name", "value": row.name, "short": true},
            {"title": "메일 / Mail", "value": row.email, "short": true},
            {"title": "소속 / Org", "value": org, "short": true},
            {"title": "목적 / Purpose", "value": row.purpose, "short": false},
        ]);
        let url = format!("{}/api/portal/decide", self.config().callback_url);
        let actions: Vec<Value> = [("approve", "승인 Approve", "primary"), ("reject", "거절 Reject", "danger")]
            .iter()
            .map(|(action, label, style)| {
                json!({"id": action, "name": label, "style": style, "integration": {
                    "url": url,
                    "context": {"request_id": row.id, "action": action, "sig": sign(secret, &row.id, action)}}})
            })
            .collect();
        json!([{"fallback": "OAOS 이용 신청", "title": "OAOS Project 이용 신청 / access request",
                "fields": fields, "actions": actions}])
    }

    /// P-30: DM every administrator; the audit records whether any DM went out.
    pub fn notify_admins(&self, request_id: &str) -> Result<usize> {
        let Some(row) = self.store.request(request_id)? else {
            return Ok(0);
        };
        let attachments = self.decision_attachment(&row, &self.secret()?);
        let sent = self
            .admins()
            .iter()
            .filter(|admin| {
                self.out.dm(
                    admin,
                    "새 이용 신청이 있습니다. 승인 또는 거절을 눌러 주세요.",
                    Some(&attachments),
                )
            })
            .count();
        self.store.tx(|tx| -> Result<()> {
            let result = if sent > 0 { "sent" } else { "failed" };
            audit(
                tx,
                "portal",
                "notify-admins",
                Some(request_id),
                result,
                &format!("{sent} admin(s)"),
            )?;
            Ok(())
        })?;
        Ok(sent)
    }

    /// P-33: re-reads the decider's role now: system_admin, or admin of the portal team.
    pub fn decider_allowed(&self, user_id: &str, team_id: &str) -> (bool, Option<Value>) {
        let (status, user) = self.out.mm("GET", &format!("/users/{user_id}"), None);
        let Some(user) = user.filter(|u| status == 200 && u.is_object()) else {
            return (false, None);
        };
        if truthy(user.get("delete_at")) {
            return (false, None);
        }
        if words(user.get("roles")).iter().any(|r| r == "system_admin") {
            return (true, Some(user));
        }
        let configured = self.config().env_value("OAOS_PORTAL_TEAM_ID");
        let team = if configured.is_empty() {
            team_id.to_owned()
        } else {
            configured
        };
        if is_mm_id(&team) {
            let (status, member) =
                self.out
                    .mm("GET", &format!("/teams/{team}/members/{user_id}"), None);
            if let Some(member) = member.filter(|m| status == 200 && m.is_object()) {
                let active = member.get("delete_at").map_or(Some(0), Value::as_i64) == Some(0);
                let admin = member.get("scheme_admin") == Some(&Value::Bool(true))
                    || words(member.get("roles")).iter().any(|r| r == "team_admin");
                if active && admin {
                    return (true, Some(user));
                }
            }
        }
        (false, Some(user))
    }

    /// Step 3 (P-32..P-37): Mattermost button callback. Returns (HTTP status, JSON).
    pub fn decide(&self, payload: &Value) -> Result<(u16, Value)> {
        let empty = json!({});
        let context = payload
            .get("context")
            .filter(|c| c.is_object())
            .unwrap_or(&empty);
        let request_id = text(context.get("request_id"));
        let action = text(context.get("action"));
        let sig = context.get("sig").and_then(Value::as_str);
        let user_id = text(payload.get("user_id"));
        let (Some(sig), true, true) = (
            sig,
            action == "approve" || action == "reject",
            is_mm_id(&user_id),
        ) else {
            return Ok((
                400,
                json!({"ephemeral_text": "잘못된 요청입니다. / Invalid request."}),
            ));
        };
        if !ct_eq(&sign(&self.secret()?, &request_id, &action), sig) {
            let short: String = request_id.chars().take(32).collect();
            self.store.tx(|tx| -> Result<()> {
                Ok(audit(
                    tx,
                    &user_id,
                    "decide",
                    Some(&short),
                    "bad-signature",
                    "",
                )?)
            })?;
            return Ok((
                403,
                json!({"ephemeral_text": "서명이 맞지 않습니다. / Signature mismatch."}),
            ));
        }
        let Some(row) = self.store.request(&request_id)? else {
            return Ok((
                404,
                json!({"ephemeral_text": "신청을 찾을 수 없습니다. / Request not found."}),
            ));
        };
        let (allowed, user) = self.decider_allowed(&user_id, &text(payload.get("team_id")));
        if !allowed {
            self.store.tx(|tx| -> Result<()> {
                Ok(audit(
                    tx,
                    &user_id,
                    "decide",
                    Some(&request_id),
                    "denied-role",
                    "",
                )?)
            })?;
            return Ok((
                200,
                json!({"ephemeral_text": "Project 관리자(시스템 관리자 또는 팀 관리자)만 결정할 수 있습니다. / Only a Project administrator can decide."}),
            ));
        }
        let user = user.unwrap_or_else(|| json!({}));
        let user_email = text(user.get("email")).trim().to_lowercase();
        if (!user_email.is_empty() && user_email == row.email) || user_id == row.mattermost_user_id
        {
            self.store.tx(|tx| -> Result<()> {
                Ok(audit(
                    tx,
                    &user_id,
                    "decide",
                    Some(&request_id),
                    "denied-self",
                    "",
                )?)
            })?;
            return Ok((
                200,
                json!({"ephemeral_text": "본인 신청은 다른 관리자가 결정해야 합니다. / You cannot decide your own request."}),
            ));
        }
        let decision = if action == "approve" {
            "approved"
        } else {
            "rejected"
        };
        let already = self.store.tx(|tx| -> Result<Option<String>> {
            let current: String = tx.query_row("SELECT state FROM requests WHERE id = ?", params![request_id], |r| r.get(0))?;
            if current != "pending" {
                audit(tx, &user_id, "decide", Some(&request_id), &format!("already-{current}"), "")?;
                return Ok(Some(current));
            }
            tx.execute("UPDATE requests SET state = ?, decided_at = ? WHERE id = ?", params![decision, now(), request_id])?;
            tx.execute(
                "INSERT INTO decisions(request_id, decider_id, decision, decided_at) VALUES (?,?,?,?)",
                params![request_id, user_id, decision, now()],
            )?;
            audit(tx, &user_id, "decide", Some(&request_id), decision, "")?;
            Ok(None)
        })?;
        if let Some(current) = already {
            return Ok((
                200,
                json!({"ephemeral_text": format!("이미 처리된 신청입니다({current}). / Already {current}.")}),
            ));
        }
        let notes = if decision == "approved" {
            self.after_approval(&request_id)?
        } else {
            Vec::new()
        };
        self.result_mail(&request_id, decision)?;
        let label = if decision == "approved" {
            "승인됨 / Approved"
        } else {
            "거절됨 / Rejected"
        };
        let username = user
            .get("username")
            .and_then(Value::as_str)
            .unwrap_or(&user_id);
        let mut message = format!("{label} — {} ({}) · @{username}", row.name, row.email);
        for note in &notes {
            message.push_str("\n- ");
            message.push_str(note);
        }
        Ok((
            200,
            json!({"update": {"message": message, "props": {"attachments": []}}}),
        ))
    }

    /// Step 4 (P-36): invites after approval. Bot and agent accounts stay non-admin.
    fn after_approval(&self, request_id: &str) -> Result<Vec<String>> {
        let Some(row) = self.store.request(request_id)? else {
            return Ok(Vec::new());
        };
        let mut notes = Vec::new();
        let mut mm_result = "manual".to_owned();
        let mut outline_result = "manual";
        let team = self.config().env_value("OAOS_PORTAL_TEAM_ID");
        if is_mm_id(&team) {
            let (status, _) = self.out.mm(
                "POST",
                &format!("/teams/{team}/invite/email"),
                Some(&json!([row.email])),
            );
            if status == 200 || status == 201 {
                mm_result = "email".to_owned();
            } else {
                let (status, body) = self.out.mm("GET", &format!("/teams/{team}"), None);
                let invite = if status == 200 {
                    text(body.as_ref().and_then(|b| b.get("invite_id")))
                } else {
                    String::new()
                };
                if is_invite_id(&invite) {
                    mm_result = format!(
                        "link:{}/signup_user_complete/?id={invite}",
                        self.config().chat_url
                    );
                }
            }
        }
        if mm_result == "manual" {
            notes.push("Mattermost 팀 초대를 직접 보내 주세요(메일 초대가 꺼져 있거나 권한이 없음). / Invite to the team manually.".to_owned());
        }
        let (status, _) = self.out.outline(
            "users.invite",
            &json!({"invites": [{"email": row.email, "name": row.name, "role": "member"}]}),
        );
        if status == 200 {
            outline_result = "invited";
        } else {
            notes.push("Outline 초대를 직접 보내 주세요(구성원 초대가 허용되지 않음). / Invite to Outline manually.".to_owned());
        }
        let kind = mm_result.split(':').next().unwrap_or("manual").to_owned();
        self.store.tx(|tx| -> Result<()> {
            tx.execute(
                "UPDATE requests SET invite_mattermost = ?, invite_outline = ? WHERE id = ?",
                params![mm_result, outline_result, request_id],
            )?;
            audit(
                tx,
                "portal",
                "invite",
                Some(request_id),
                &format!("mattermost={kind} outline={outline_result}"),
                "",
            )?;
            Ok(())
        })?;
        Ok(notes)
    }

    fn result_mail(&self, request_id: &str, decision: &str) -> Result<()> {
        let Some(row) = self.store.request(request_id)? else {
            return Ok(());
        };
        let (subject, body) = if decision == "approved" {
            let mm = if row.invite_mattermost.is_empty() {
                "manual"
            } else {
                row.invite_mattermost.as_str()
            };
            let step = if mm == "email" {
                "1. Mattermost 팀 초대 메일의 링크로 가입하세요. / Join through the Mattermost invitation mail.".to_owned()
            } else if let Some(link) = mm.strip_prefix("link:") {
                format!("1. 다음 링크로 Mattermost에 가입하세요. / Sign up here: {link}")
            } else {
                "1. 관리자가 Mattermost 팀 초대를 보낼 예정입니다. / An administrator will invite you to Mattermost.".to_owned()
            };
            let outline = if row.invite_outline == "invited" {
                "2. Outline 초대 메일로 위키에 합류하세요. / Join Outline through its invitation mail."
            } else {
                "2. 관리자가 Outline 초대를 보낼 예정입니다. / An administrator will invite you to Outline."
            };
            (
                "[OAOS] 이용 신청 승인 / request approved",
                format!(
                    "{}님, OAOS Project 이용 신청이 승인되었습니다.\nYour access request was approved.\n\n{step}\n{outline}\n\
                     3. 가입 후 몇 분 안에 에이전트 봇과 대화할 수 있게 됩니다. / The agent bot accepts your messages a few minutes after you sign up.\n\n\
                     Mattermost: {}\nOutline: {}\n",
                    row.name,
                    self.config().chat_url,
                    self.config().note_url
                ),
            )
        } else {
            (
                "[OAOS] 이용 신청 결과 / request result",
                format!(
                    "{}님, OAOS Project 이용 신청이 승인되지 않았습니다. 문의는 포털의 연락처로 해 주세요.\n\
                     Your access request was not approved. Please use the contact on the portal for questions.\n",
                    row.name
                ),
            )
        };
        let result = match self.out.send_mail(&row.email, subject, &body) {
            Ok(()) => "sent".to_owned(),
            Err(error) => format!("failed:{}", error.name()),
        };
        self.store.tx(|tx| -> Result<()> {
            Ok(audit(
                tx,
                "portal",
                "result-mail",
                Some(request_id),
                &result,
                "",
            )?)
        })
    }

    /// Background work (P-40..P-45). Returns the number of allowlist matches.
    pub fn sync(&self) -> Result<usize> {
        let cutoff = now() - self.config().retention_days * 86400;
        self.store.tx(|tx| -> Result<()> {
            let expired: Vec<String> = {
                let mut statement = tx.prepare("SELECT id FROM requests WHERE state = 'unverified' AND code_expires < ?")?;
                let rows = statement.query_map(params![now()], |r| r.get(0))?;
                rows.collect::<rusqlite::Result<_>>()?
            };
            for id in &expired {
                tx.execute("UPDATE requests SET state = 'expired', code_hash = NULL WHERE id = ?", params![id])?;
                audit(tx, "portal", "expire", Some(id), "expired", "")?;
            }
            let purge: Vec<String> = {
                let mut statement = tx.prepare(
                    "SELECT id FROM requests WHERE purged_at IS NULL AND (
                       (state IN ('rejected','expired') AND COALESCE(decided_at, verified_at, created_at) < ?)
                       OR (state = 'expired' AND verified_at IS NULL AND created_at < ?))",
                )?;
                let rows = statement.query_map(params![cutoff, now() - UNVERIFIED_PURGE], |r| r.get(0))?;
                rows.collect::<rusqlite::Result<_>>()?
            };
            for id in &purge {
                tx.execute(
                    "UPDATE requests SET name = NULL, email = NULL, org = NULL, purpose = NULL, purged_at = ? WHERE id = ?",
                    params![now(), id],
                )?;
                audit(tx, "portal", "purge", Some(id), "personal-data-removed", "")?;
            }
            tx.execute("DELETE FROM rate WHERE at < ?", params![now() - 3600])?;
            Ok(())
        })?;
        self.retry_notifications()?;
        self.sync_allowlist()
    }

    /// P-31: pending requests whose administrator DM never went out are sent again.
    fn retry_notifications(&self) -> Result<usize> {
        let ids = self.store.ids(
            "SELECT r.id FROM requests r WHERE r.state = 'pending' AND NOT EXISTS (
               SELECT 1 FROM audit a WHERE a.request_id = r.id AND a.action = 'notify-admins' AND a.result = 'sent')
             AND COALESCE((SELECT MAX(a.at) FROM audit a WHERE a.request_id = r.id AND a.action = 'notify-admins'), 0) <= ?",
            params![now() - self.config().notify_retry],
        )?;
        for id in &ids {
            self.notify_admins(id)?;
        }
        Ok(ids.len())
    }

    fn sync_allowlist(&self) -> Result<usize> {
        let waiting = self.store.pairs(
            "SELECT id, email FROM requests WHERE state = 'approved' AND allowlisted_at IS NULL AND email IS NOT NULL",
            [],
        )?;
        let mut found = Vec::new();
        for (request_id, email) in waiting {
            let encoded =
                percent_encoding::utf8_percent_encode(&email, crate::PATH_SEGMENT).to_string();
            let (status, user) = self.out.mm("GET", &format!("/users/email/{encoded}"), None);
            if let Some(user) = user.filter(|u| status == 200 && u.is_object()) {
                let id = text(user.get("id"));
                if is_mm_id(&id)
                    && text(user.get("email")).to_lowercase() == email
                    && !truthy(user.get("is_bot"))
                    && !truthy(user.get("delete_at"))
                {
                    found.push((request_id, id));
                }
            }
        }
        if found.is_empty() {
            return Ok(0);
        }
        let env = self.config().env();
        let allow_all = env
            .get("MATTERMOST_ALLOW_ALL_USERS")
            .map_or(String::new(), |v| v.trim().to_lowercase());
        if matches!(allow_all.as_str(), "true" | "1" | "yes") {
            self.store.tx(|tx| -> Result<()> {
                for (request_id, user_id) in &found {
                    tx.execute(
                        "UPDATE requests SET mattermost_user_id = ?, allowlisted_at = ? WHERE id = ?",
                        params![user_id, now(), request_id],
                    )?;
                    audit(tx, "portal", "allowlist", Some(request_id), "allow-all", &format!("user {user_id}"))?;
                }
                Ok(())
            })?;
            return Ok(found.len());
        }
        let current = id_list(
            env.get("MATTERMOST_ALLOWED_USERS")
                .map_or("", String::as_str),
        );
        let mut merged = current.clone();
        for (_, user_id) in &found {
            if !current.contains(user_id) {
                merged.push(user_id.clone());
            }
        }
        let changed = merged != current;
        if changed {
            env_put(
                &self.config().env_file,
                "MATTERMOST_ALLOWED_USERS",
                &merged.join(","),
            )
            .map_err(|e| {
                PortalError::Config(format!("cannot update the Hermes .env: {}", e.kind()))
            })?;
        }
        let restarted = !changed || self.out.restart_gateway();
        self.store.tx(|tx| -> Result<()> {
            for (request_id, user_id) in &found {
                tx.execute(
                    "UPDATE requests SET mattermost_user_id = ?, allowlisted_at = ? WHERE id = ?",
                    params![user_id, now(), request_id],
                )?;
                audit(
                    tx,
                    "portal",
                    "allowlist",
                    Some(request_id),
                    "added",
                    &format!("user {user_id}"),
                )?;
            }
            audit(
                tx,
                "portal",
                "gateway-restart",
                None,
                if restarted { "ok" } else { "failed" },
                &format!("{} user(s)", found.len()),
            )?;
            Ok(())
        })?;
        if !restarted {
            for admin in self.admins() {
                self.out.dm(
                    &admin,
                    "MATTERMOST_ALLOWED_USERS를 갱신했지만 게이트웨이 재시작에 실패했습니다. `hermes gateway restart`를 실행해 주세요.",
                    None,
                );
            }
        }
        Ok(found.len())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn json_helpers_follow_python_truthiness() {
        assert!(!truthy(Some(&json!(0))));
        assert!(truthy(Some(&json!(1700000000))));
        assert!(!truthy(Some(&json!(""))));
        assert!(!truthy(None));
        assert_eq!(text(Some(&json!(12))), "12");
        assert_eq!(
            words(Some(&json!("system_user system_admin"))),
            ["system_user", "system_admin"]
        );
        assert_eq!(
            id_list(&format!("{}, x {}", "a".repeat(26), "b".repeat(26))).len(),
            2
        );
    }
}
