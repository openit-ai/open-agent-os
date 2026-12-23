// SPDX-License-Identifier: BUSL-1.1
// Company edition: see LICENSE-COMPANY at the repository root.
//! C10 console: G10 setup, one-time login, sessions and the console page
//! (`editions/company/app/console_app.py`, docs/spec/company-service.md §2).
//!
//! The process binds only to 127.0.0.1:8765 behind the existing nginx HTTPS path. It never
//! stores or prints a plaintext code or session token; the browser holds an HttpOnly cookie
//! and CSRF tokens are HMACs of that cookie with the console secret.

use std::collections::HashMap;

use tiny_http::Request;

use super::db::{Db, DbError, Row};
use super::http::{Incoming, Reply, form_get, parse_form, read_body};
use super::project_api::{ProjectApi, ProjectError};
use super::util::{ct_eq, escape, hmac_hex, sha256_hex, token_urlsafe};

pub const HEALTH_PATH: &str = "/company/health";
pub const SETUP_PATH: &str = "/company/setup";
pub const LOGIN_PATH: &str = "/company/login";
pub const CONSOLE_PATH: &str = "/company/console";
/// ADR 0001 §3.4: pending JIT approvals of the organization; another administrator decides.
/// Only the Rust service has these two routes (the Python console answers 404).
pub const APPROVALS_PATH: &str = "/company/console/approvals";
pub const APPROVALS_DECIDE_PATH: &str = "/company/console/approvals/decide";
/// ADR 0001 governance API: served only on the unix socket (`governance.rs`). On this TCP
/// listener (behind nginx) it answers like any unknown path.
pub const API_V1_PREFIX: &str = "/company/api/v1/";
const COOKIE_NAME: &str = "oaos_company_session";
const MAX_FORM_BYTES: i64 = 64 * 1024;
const CODE_ALPHABET: &[u8] = b"ABCDEFGHJKLMNPQRSTUVWXYZ23456789";
const CODE_LENGTH: usize = 12;
pub const SERVER_NAME: &str = "OAOSCompany/1.0";

/// The two failure classes the Python handler turns into a 503 page.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Failure {
    /// `ConsoleError` (database, secret, invalid input to a database call).
    Console,
    /// `ProjectAPIError` and its subclasses.
    Project,
}

impl From<DbError> for Failure {
    fn from(_: DbError) -> Failure {
        Failure::Console
    }
}

impl From<ProjectError> for Failure {
    fn from(_: ProjectError) -> Failure {
        Failure::Project
    }
}

type Outcome<T> = Result<T, Failure>;

pub struct Console {
    pub env: HashMap<String, String>,
    pub db: Db,
}

/// `insecure_cookie_allowed()`: both test switches and a reserved test or loopback origin.
pub fn insecure_cookie_allowed(env: &HashMap<String, String>) -> bool {
    if env.get("OAOS_COMPANY_CONSOLE_TEST").map(String::as_str) != Some("1") {
        return false;
    }
    if env
        .get("OAOS_COMPANY_COOKIE_SECURE")
        .map_or("1", String::as_str)
        != "0"
    {
        return false;
    }
    let host = super::util::hostname(
        env.get("OAOS_COMPANY_HTTPS_ORIGIN")
            .map_or("", String::as_str),
    );
    host == "localhost" || host == "127.0.0.1" || host.ends_with(".test")
}

/// `_console_secret()`: strict base64 of exactly 32 bytes.
pub fn console_secret(env: &HashMap<String, String>) -> Option<Vec<u8>> {
    use base64::Engine as _;
    let raw = env
        .get("OAOS_COMPANY_CONSOLE_SECRET")
        .map_or("", String::as_str);
    let key = crate::vault::strict_engine().decode(raw.as_bytes()).ok()?;
    (key.len() == 32).then_some(key)
}

fn new_login_code() -> Outcome<String> {
    let mut code = String::with_capacity(CODE_LENGTH);
    while code.len() < CODE_LENGTH {
        let bytes = super::util::random_bytes::<16>().ok_or(Failure::Console)?;
        for b in bytes {
            if code.len() < CODE_LENGTH {
                // 256 is a multiple of 32: the low five bits are uniform.
                code.push(char::from(CODE_ALPHABET[usize::from(b & 31)]));
            }
        }
    }
    Ok(code)
}

/// `normalize_code`: drop Unicode whitespace and `-`, upper-case, 12 alphabet symbols.
fn normalize_code(value: &str) -> Option<String> {
    let code: String = value
        .chars()
        .filter(|c| !crate::pystr::is_space(*c) && *c != '-')
        .flat_map(char::to_uppercase)
        .collect();
    (code.chars().count() == CODE_LENGTH && code.bytes().all(|b| CODE_ALPHABET.contains(&b)))
        .then_some(code)
}

fn code_hash(secret: &[u8], project_user_id: &str, code: &str) -> String {
    let mut message = b"login-code:".to_vec();
    message.extend_from_slice(project_user_id.as_bytes());
    message.push(b':');
    message.extend_from_slice(code.as_bytes());
    hmac_hex(secret, &message)
}

/// `csrf_for(secret, token)`; `None` where Python's `token.encode("ascii")` raises.
fn csrf_for(secret: &[u8], token: &str) -> Option<String> {
    if !token.is_ascii() {
        return None;
    }
    let mut message = b"csrf:".to_vec();
    message.extend_from_slice(token.as_bytes());
    Some(hmac_hex(secret, &message))
}

fn check_hash(value: &str) -> bool {
    value.len() == 64
        && value
            .bytes()
            .all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
}

fn check_uuid(value: &str) -> bool {
    let b = value.as_bytes();
    b.len() == 36
        && b.iter().enumerate().all(|(i, c)| match i {
            8 | 13 | 18 | 23 => *c == b'-',
            _ => matches!(c, b'0'..=b'9' | b'a'..=b'f'),
        })
}

/// `^[A-Za-z0-9][A-Za-z0-9._-]{0,127}$`
fn check_project_id(value: &str) -> bool {
    let b = value.as_bytes();
    !b.is_empty()
        && b.len() <= 128
        && b[0].is_ascii_alphanumeric()
        && b.iter()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, b'.' | b'_' | b'-'))
}

fn text(value: &Option<String>) -> Option<String> {
    value.clone().filter(|v| !v.is_empty())
}

fn field(row: &Row, index: usize) -> String {
    row.get(index).cloned().flatten().unwrap_or_default()
}

/// psql drops empty output lines: a single-column NULL or empty row is not a row.
fn printed(rows: Vec<Row>) -> Vec<Row> {
    rows.into_iter()
        .filter(|row| !(row.len() == 1 && row[0].as_deref().unwrap_or("").is_empty()))
        .collect()
}

/// Rows of the last statement (the call's visible output).
fn output(mut results: Vec<Vec<Row>>) -> Vec<Row> {
    printed(results.pop().unwrap_or_default())
}

/// `_fields(rows[0])[:n]` unpacked: the first row must have at least `n` columns.
fn first(rows: &[Row], n: usize) -> Outcome<&Row> {
    let row = rows.first().ok_or(Failure::Console)?;
    if row.len() < n {
        return Err(Failure::Console);
    }
    Ok(row)
}

/// `int(x or 0)`.
fn int_or_zero(value: &str) -> Outcome<i64> {
    if value.is_empty() {
        return Ok(0);
    }
    crate::pystr::int(value).map_err(|_| Failure::Console)
}

pub struct SetupStatus {
    org_id: Option<String>,
    state: String,
    active_admins: i64,
    active_members: i64,
    complete: bool,
    next_step: String,
}

struct Session {
    org_id: String,
    member_id: String,
    role: String,
}

#[derive(Default)]
struct Dashboard {
    members: Vec<[String; 3]>,
    integrations: Vec<[String; 3]>,
    policies: Vec<[String; 4]>,
    audit: Vec<[String; 4]>,
}

/// Migration 020 binds the admin console functions to the validated session.
const SESSION_CONTEXT: &str = "SELECT set_config('company.org_id', :'org', false), \
     set_config('company.member_id', :'actor', false);";

impl Console {
    fn psql(
        &self,
        request_id: &str,
        statements: &[&str],
        vars: &[(&str, &str)],
    ) -> Outcome<Vec<Vec<Row>>> {
        Ok(self.db.run(Some(request_id), statements, vars)?)
    }

    fn secret(&self) -> Outcome<Vec<u8>> {
        console_secret(&self.env).ok_or(Failure::Console)
    }

    fn setup_status(&self, rid: &str) -> Outcome<SetupStatus> {
        let rows = output(self.psql(
            rid,
            &[
                "SELECT org_id, slug, state, admin_member_id, active_admins, \
               active_members, complete, next_step \
               FROM company.console_setup_status()",
            ],
            &[],
        )?);
        let row = rows.first().ok_or(Failure::Console)?;
        // Python unpacks exactly eight fields.
        if row.len() != 8 {
            return Err(Failure::Console);
        }
        Ok(SetupStatus {
            org_id: text(&row[0]),
            state: field(row, 2),
            active_admins: int_or_zero(&field(row, 4))?,
            active_members: int_or_zero(&field(row, 5))?,
            complete: field(row, 6) == "t",
            next_step: field(row, 7),
        })
    }

    fn start_setup(
        &self,
        rid: &str,
        slug: &str,
        project: &str,
        hash: &str,
    ) -> Outcome<(String, Option<String>)> {
        if !check_hash(hash) || !check_project_id(project) {
            return Err(Failure::Console);
        }
        let rows = output(self.psql(
            rid,
            &[
                "SELECT decision, org_id, expires_at FROM company.console_start_setup(\
               :'slug', :'project', :'hash', interval '10 minutes')",
            ],
            &[("slug", slug), ("project", project), ("hash", hash)],
        )?);
        let row = first(&rows, 3)?;
        Ok((field(row, 0), text(&row[1])))
    }

    fn confirm_admin(
        &self,
        rid: &str,
        org: &str,
        project: &str,
        hash: &str,
    ) -> Outcome<(String, Option<String>)> {
        if !check_uuid(org) || !check_hash(hash) {
            return Err(Failure::Console);
        }
        let rows = output(self.psql(
            rid,
            &[
                "SELECT decision, member_id FROM company.console_confirm_admin(\
               :'org'::uuid, :'project', :'hash')",
            ],
            &[("org", org), ("project", project), ("hash", hash)],
        )?);
        let row = first(&rows, 2)?;
        Ok((field(row, 0), text(&row[1])))
    }

    fn add_member(&self, rid: &str, org: &str, actor: &str, project: &str) -> Outcome<String> {
        if !check_uuid(org) || !check_uuid(actor) {
            return Err(Failure::Console);
        }
        let rows = output(self.psql(
            rid,
            &[
                SESSION_CONTEXT,
                "SELECT decision, member_id FROM company.console_add_member(\
                 :'org'::uuid, :'actor'::uuid, :'project')",
            ],
            &[("org", org), ("actor", actor), ("project", project)],
        )?);
        Ok(field(first(&rows, 2)?, 0))
    }

    fn complete_setup(&self, rid: &str, org: &str, actor: &str) -> Outcome<String> {
        if !check_uuid(org) || !check_uuid(actor) {
            return Err(Failure::Console);
        }
        let rows = output(self.psql(
            rid,
            &[
                SESSION_CONTEXT,
                "SELECT decision, mapped_members FROM company.console_complete_setup(\
                 :'org'::uuid, :'actor'::uuid)",
            ],
            &[("org", org), ("actor", actor)],
        )?);
        let row = first(&rows, 2)?;
        int_or_zero(&field(row, 1))?;
        Ok(field(row, 0))
    }

    fn begin_login(&self, rid: &str, project: &str, hash: &str) -> Outcome<String> {
        if !check_project_id(project) || !check_hash(hash) {
            return Err(Failure::Console);
        }
        let rows = output(self.psql(
            rid,
            &["SELECT decision, org_id, member_id, expires_at FROM \
               company.console_begin_login(:'project', :'hash', interval '10 minutes')"],
            &[("project", project), ("hash", hash)],
        )?);
        Ok(field(first(&rows, 4)?, 0))
    }

    fn open_session(
        &self,
        rid: &str,
        org: &str,
        member: &str,
        token: &str,
        csrf: &str,
    ) -> Outcome<String> {
        let rows = output(self.psql(
            rid,
            &[
                "SELECT decision, session_id, expires_at FROM company.console_open_session(\
               :'org'::uuid, :'member'::uuid, :'token', :'csrf', interval '8 hours')",
            ],
            &[
                ("org", org),
                ("member", member),
                ("token", token),
                ("csrf", csrf),
            ],
        )?);
        Ok(field(first(&rows, 3)?, 0))
    }

    fn consume_login(
        &self,
        rid: &str,
        project: &str,
        hash: &str,
        token: &str,
        csrf: &str,
    ) -> Outcome<String> {
        let rows = output(self.psql(
            rid,
            &["SELECT decision, org_id, member_id, role, expires_at FROM \
               company.console_consume_login_code(:'project', :'hash', :'token', \
               :'csrf', interval '8 hours')"],
            &[
                ("project", project),
                ("hash", hash),
                ("token", token),
                ("csrf", csrf),
            ],
        )?);
        Ok(field(first(&rows, 5)?, 0))
    }

    fn validate_session(
        &self,
        rid: &str,
        token_hash: &str,
        csrf_hash: &str,
        require: bool,
    ) -> Option<Session> {
        if !check_hash(token_hash) {
            return None;
        }
        let results = self
            .psql(
                rid,
                &[
                    "SELECT decision, org_id, member_id, role, session_id, expires_at FROM \
                   company.console_validate_session(:'token', :'csrf', :'require'::boolean)",
                ],
                &[
                    ("token", token_hash),
                    ("csrf", csrf_hash),
                    ("require", if require { "true" } else { "false" }),
                ],
            )
            .ok()?;
        let rows = output(results);
        let row = rows.first().filter(|r| r.len() >= 6)?;
        let (decision, org, member) = (field(row, 0), field(row, 1), field(row, 2));
        if decision != "active" || !check_uuid(&org) || !check_uuid(&member) {
            return None;
        }
        Some(Session {
            org_id: org,
            member_id: member,
            role: field(row, 3),
        })
    }

    fn revoke_session(&self, rid: &str, token_hash: &str) -> Outcome<()> {
        if !check_hash(token_hash) {
            return Ok(());
        }
        self.psql(
            rid,
            &["SELECT company.console_revoke_session(:'token')"],
            &[("token", token_hash)],
        )?;
        Ok(())
    }

    fn dashboard(&self, rid: &str, session: &Session) -> Outcome<Dashboard> {
        let (member_sql, audit_sql) = if session.role == "admin" {
            (
                "SELECT id, project_user_id, role, state FROM company.members ORDER BY created_at, id",
                "SELECT event_type, action, decision, at::text \
                 FROM company.audit_events ORDER BY at DESC LIMIT 10",
            )
        } else {
            (
                "SELECT id, project_user_id, role, state FROM company.members \
                 WHERE id = :'the_member'::uuid",
                "SELECT event_type, action, decision, at::text \
                 FROM company.audit_events \
                 WHERE actor_id = :'the_member'::uuid \
                 OR owner_id = :'the_member'::uuid \
                 ORDER BY at DESC LIMIT 10",
            )
        };
        let members = format!(
            "SELECT 'M|' || coalesce(id::text, '') || '|' || project_user_id || '|' || \
             role || '|' || state FROM ({member_sql}) AS members;"
        );
        let audit = format!(
            "SELECT 'A|' || event_type || '|' || action || '|' || decision || '|' || at \
             FROM ({audit_sql}) AS audit;"
        );
        let results = self.psql(
            rid,
            &[
                "BEGIN;",
                "SELECT set_config('company.org_id', :'the_org', true);",
                "SELECT set_config('company.member_id', :'the_member', true);",
                &members,
                "SELECT 'I|' || provider || '|' || state || '|' || coalesce(reason, '') \
                 FROM company.integration_settings ORDER BY provider;",
                "SELECT 'P|' || action || '|' || risk || '|' || decision || '|' || version \
                 FROM company.policies ORDER BY action;",
                &audit,
                "COMMIT;",
            ],
            &[
                ("the_org", &session.org_id),
                ("the_member", &session.member_id),
            ],
        )?;
        let mut data = Dashboard::default();
        for row in results.into_iter().flat_map(printed) {
            let Some(Some(line)) = row.into_iter().next() else {
                continue;
            };
            // The last field keeps any `|` or line break of its value (Python splits the
            // psql output on both; docs/spec D-S6).
            let kind = line.split('|').next().unwrap_or("");
            let n = match kind {
                "M" | "P" | "A" => 5,
                "I" => 4,
                _ => continue,
            };
            let parts: Vec<String> = line.splitn(n, '|').map(str::to_owned).collect();
            if parts.len() < n {
                continue;
            }
            match kind {
                "M" => data
                    .members
                    .push([parts[2].clone(), parts[3].clone(), parts[4].clone()]),
                "I" => {
                    data.integrations
                        .push([parts[1].clone(), parts[2].clone(), parts[3].clone()])
                }
                "P" => data.policies.push([
                    parts[1].clone(),
                    parts[2].clone(),
                    parts[3].clone(),
                    parts[4].clone(),
                ]),
                _ => data.audit.push([
                    parts[1].clone(),
                    parts[2].clone(),
                    parts[3].clone(),
                    parts[4].clone(),
                ]),
            }
        }
        Ok(data)
    }
}

fn page(title: &str, body: &str, csrf: Option<&str>) -> Vec<u8> {
    let meta = csrf
        .filter(|c| !c.is_empty())
        .map(|c| format!("<meta name=\"csrf-token\" content=\"{}\">", escape(c)))
        .unwrap_or_default();
    format!(
        "<!doctype html><html lang=\"ko\"><head><meta charset=\"utf-8\">\
         <meta name=\"viewport\" content=\"width=device-width,initial-scale=1\">\
         {meta}<title>{}</title>\
         <style>body{{font-family:system-ui,sans-serif;max-width:60rem;margin:2rem auto;\
         padding:0 1rem;line-height:1.5}}table{{border-collapse:collapse;width:100%}}\
         th,td{{border:1px solid #ccc;padding:.35rem .5rem;text-align:left}}\
         nav a{{margin-right:1rem}}label{{display:block;margin:.75rem 0 .2rem}}\
         input,textarea,button{{font:inherit;padding:.35rem}}\
         .notice{{border:1px solid #888;padding:.5rem;margin:1rem 0}}</style></head>\
         <body>{body}</body></html>",
        escape(title)
    )
    .into_bytes()
}

fn notice(message: &str) -> String {
    if message.is_empty() {
        String::new()
    } else {
        format!("<p class=\"notice\">{}</p>", escape(message))
    }
}

fn setup_body(status: &SetupStatus, message: &str, csrf: Option<&str>) -> String {
    let notice = notice(message);
    let csrf_field = csrf
        .filter(|c| !c.is_empty())
        .map(|c| {
            format!(
                "<input type=\"hidden\" name=\"csrf_token\" value=\"{}\">",
                escape(c)
            )
        })
        .unwrap_or_default();
    if status.complete {
        return format!(
            "{notice}<h1>Company 관리 콘솔</h1><p>G10 초기 설정이 완료되었습니다.</p>\
             <p><a href=\"{LOGIN_PATH}\">관리 콘솔 로그인</a></p>"
        );
    }
    if status.state == "admin_created" {
        return format!(
            "{notice}<h1>G10 구성원 매핑</h1>\
             <p>초기 관리자와 구성원별 Project 계정 ID를 연결합니다. \
             실패한 항목은 다시 제출할 수 있으며 완료된 항목은 유지됩니다.</p>\
             <form method=\"post\" action=\"/company/setup/mappings\">\
             <label for=\"project_user_ids\">구성원 Project 계정 ID (줄바꿈 또는 쉼표)</label>\
             <textarea id=\"project_user_ids\" name=\"project_user_ids\" \
             rows=\"6\" cols=\"48\" required></textarea>\
             {csrf_field}\
             <p><button type=\"submit\">매핑 저장</button></p></form>"
        );
    }
    format!(
        "{notice}<h1>G10 초기 관리자 설정</h1>\
         <p>초기 관리자와 구성원별 비서 소유자를 연결해야 합니다.</p>\
         <form method=\"post\" action=\"/company/setup/start\">\
         <label for=\"project_user_id\">관리자 Project 계정 ID</label>\
         <input id=\"project_user_id\" name=\"project_user_id\" \
         autocomplete=\"off\" required>\
         <p><button type=\"submit\">Project DM으로 일회 코드 받기</button></p>\
         </form>"
    )
}

fn confirm_admin_body(project_user_id: &str, message: &str) -> String {
    format!(
        "{}<h1>G10 일회 코드 확인</h1>\
         <p>Project DM으로 받은 10분짜리 코드를 입력하세요.</p>\
         <form method=\"post\" action=\"/company/setup/confirm\">\
         <input type=\"hidden\" name=\"project_user_id\" \
         value=\"{}\">\
         <label for=\"code\">일회 코드</label>\
         <input id=\"code\" name=\"code\" autocomplete=\"one-time-code\" \
         inputmode=\"text\" required>\
         <p><button type=\"submit\">관리자 계정 확정</button></p></form>",
        notice(message),
        escape(project_user_id)
    )
}

fn login_body(message: &str, project_user_id: &str) -> String {
    let notice = notice(message);
    if !project_user_id.is_empty() {
        return format!(
            "{notice}<h1>Company 관리 콘솔 로그인</h1>\
             <p>Project DM으로 받은 10분짜리 코드를 입력하세요.</p>\
             <form method=\"post\" action=\"/company/login/confirm\">\
             <input type=\"hidden\" name=\"project_user_id\" \
             value=\"{}\">\
             <label for=\"code\">일회 코드</label>\
             <input id=\"code\" name=\"code\" autocomplete=\"one-time-code\" required>\
             <p><button type=\"submit\">로그인</button></p></form>",
            escape(project_user_id)
        );
    }
    format!(
        "{notice}<h1>Company 관리 콘솔 로그인</h1>\
         <form method=\"post\" action=\"/company/login/start\">\
         <label for=\"project_user_id\">Project 계정 ID</label>\
         <input id=\"project_user_id\" name=\"project_user_id\" \
         autocomplete=\"username\" required>\
         <p><button type=\"submit\">Project DM으로 일회 코드 받기</button></p>\
         </form>"
    )
}

fn table_rows<const N: usize>(rows: &[[String; N]]) -> String {
    let mut out = String::new();
    for row in rows {
        out.push_str("<tr>");
        for cell in row {
            out.push_str("<td>");
            out.push_str(&escape(cell));
            out.push_str("</td>");
        }
        out.push_str("</tr>");
    }
    out
}

fn console_body(
    session: &Session,
    data: &Dashboard,
    status: &SetupStatus,
    csrf: &str,
    message: &str,
) -> Vec<u8> {
    let admin = session.role == "admin";
    let nav = [
        ("members", "구성원"),
        ("integrations", "연동"),
        ("policies", "정책"),
        ("status", "상태"),
    ]
    .iter()
    .map(|(name, label)| format!("<a href=\"{CONSOLE_PATH}?tab={name}\">{label}</a>"))
    .collect::<Vec<_>>()
    .join(" ");
    let mut rows = String::new();
    if !admin {
        rows.push_str("<p>구성원 화면은 본인 비서·연결 상태만 표시합니다.</p>");
    }
    rows.push_str(
        "<table><thead><tr><th>Project 계정</th><th>역할</th><th>상태</th></tr></thead><tbody>",
    );
    rows.push_str(&table_rows(&data.members));
    rows.push_str("</tbody></table>");
    rows.push_str(
        "<h2>연동</h2><table><thead><tr><th>공급자</th><th>선택</th><th>사유</th></tr></thead><tbody>",
    );
    rows.push_str(&table_rows(&data.integrations));
    rows.push_str("</tbody></table>");
    rows.push_str(
        "<h2>정책</h2><table><thead><tr><th>작업</th><th>위험</th><th>결정</th><th>버전</th></tr></thead><tbody>",
    );
    rows.push_str(&table_rows(&data.policies));
    rows.push_str("</tbody></table>");
    rows.push_str(&format!(
        "<h2>상태</h2><p>서비스: 정상 · G10: {} · 구성원 {}명 · 관리자 {}명</p>",
        if status.complete { "완료" } else { "대기" },
        status.active_members,
        status.active_admins
    ));
    rows.push_str(
        "<table><thead><tr><th>감사 사건</th><th>작업</th><th>결정</th><th>시각</th></tr></thead><tbody>",
    );
    rows.push_str(&table_rows(&data.audit));
    rows.push_str("</tbody></table>");
    rows.push_str(&format!(
        "<form method=\"post\" action=\"/company/logout\">\
         <input type=\"hidden\" name=\"csrf_token\" value=\"{}\">\
         <p><button type=\"submit\">로그아웃</button></p></form>",
        escape(csrf)
    ));
    let body = format!(
        "{}<h1>Company 관리 콘솔</h1><nav>{nav}</nav><h2>구성원</h2>{rows}",
        notice(message)
    );
    page("Company 관리 콘솔", &body, Some(csrf))
}

fn bad_approval_form() -> Reply {
    html(
        400,
        page("승인 요청", "<p>요청 형식이 올바르지 않습니다.</p>", None),
    )
}

fn approvals_body(rows: &[Row], csrf: &str, message: &str) -> Vec<u8> {
    let mut table = String::from(
        "<table><thead><tr><th>요청</th><th>요청자</th><th>작업</th><th>만료</th>\
         <th>결정</th></tr></thead><tbody>",
    );
    for row in rows {
        let id = field(row, 0);
        if !check_uuid(&id) {
            continue;
        }
        let short: String = id.chars().take(8).collect();
        let actions = if field(row, 4) == "t" {
            "본인 요청(다른 관리자가 결정)".to_owned()
        } else {
            [("approve", "승인"), ("deny", "거부")]
                .iter()
                .map(|(decision, label)| {
                    format!(
                        "<form method=\"post\" action=\"{APPROVALS_DECIDE_PATH}\">\
                         <input type=\"hidden\" name=\"csrf_token\" value=\"{}\">\
                         <input type=\"hidden\" name=\"approval_id\" value=\"{}\">\
                         <input type=\"hidden\" name=\"decision\" value=\"{decision}\">\
                         <button type=\"submit\">{label}</button></form>",
                        escape(csrf),
                        escape(&id),
                    )
                })
                .collect::<Vec<_>>()
                .join(" ")
        };
        table.push_str(&format!(
            "<tr><td>#{}</td><td>{}</td><td>{}</td><td>{}</td><td>{actions}</td></tr>",
            escape(&short),
            escape(&field(row, 1)),
            escape(&field(row, 2)),
            escape(&field(row, 3)),
        ));
    }
    table.push_str("</tbody></table>");
    let body = format!(
        "{}<h1>승인 요청</h1><p>비서가 요청한 작업입니다. 요청자 본인이 아닌 관리자만 결정할 수 \
         있고, 승인은 10분 안에 같은 작업에 한 번만 쓰입니다.</p>{table}\
         <p><a href=\"{CONSOLE_PATH}\">관리 콘솔</a></p>",
        notice(message)
    );
    page("승인 요청", &body, Some(csrf))
}

fn security_headers(content_type: &str) -> Vec<(String, String)> {
    vec![
        ("Content-Type".into(), content_type.into()),
        ("Cache-Control".into(), "no-store".into()),
        ("X-Content-Type-Options".into(), "nosniff".into()),
        ("X-Frame-Options".into(), "DENY".into()),
        ("Referrer-Policy".into(), "no-referrer".into()),
        (
            "Content-Security-Policy".into(),
            "default-src 'none'; style-src 'unsafe-inline'; form-action 'self'; frame-ancestors 'none'"
                .into(),
        ),
    ]
}

fn html(status: u16, body: Vec<u8>) -> Reply {
    Reply::new(status, security_headers("text/html; charset=utf-8"), body)
}

fn html_cookie(status: u16, body: Vec<u8>) -> Reply {
    html(status, body)
}

fn typed(status: u16, content_type: &str, body: Vec<u8>) -> Reply {
    Reply::new(status, security_headers(content_type), body)
}

fn redirect(location: &str, set_cookie: Option<String>) -> Reply {
    let mut headers = vec![
        ("Location".to_owned(), location.to_owned()),
        ("Cache-Control".to_owned(), "no-store".to_owned()),
    ];
    if let Some(cookie) = set_cookie {
        headers.push(("Set-Cookie".to_owned(), cookie));
    }
    Reply::new(303, headers, Vec::new())
}

fn not_found() -> Reply {
    typed(404, "text/plain; charset=utf-8", b"not found\n".to_vec())
}

/// Route of a request path. `/company/api/v1/*` is the ADR 0001 governance API, which this
/// TCP listener never serves.
enum Route {
    Health,
    Setup,
    SetupStatus,
    Login,
    Console,
    Approvals,
    ApiV1,
    Unknown,
}

fn route_get(path: &str) -> Route {
    match path {
        HEALTH_PATH => Route::Health,
        SETUP_PATH => Route::Setup,
        LOGIN_PATH => Route::Login,
        "/company/setup/status" => Route::SetupStatus,
        CONSOLE_PATH => Route::Console,
        APPROVALS_PATH => Route::Approvals,
        p if p.starts_with(API_V1_PREFIX) => Route::ApiV1,
        _ => Route::Unknown,
    }
}

struct Ctx<'a> {
    rid: String,
    incoming: &'a Incoming,
    /// The request target (path and query), for the OAuth routes (R5).
    url: String,
}

impl Ctx<'_> {
    /// The session cookie value (`_cookie`): the first non-empty `oaos_company_session`.
    fn cookie(&self) -> String {
        let raw = self.incoming.header("Cookie").unwrap_or("");
        for part in raw.split(';') {
            let part = crate::pystr::strip(part);
            let (name, value) = part.split_once('=').unwrap_or((part, ""));
            if name == COOKIE_NAME && !value.is_empty() {
                return value.to_owned();
            }
        }
        String::new()
    }

    fn cookie_header(&self, console: &Console, token: &str) -> String {
        let mut parts = vec![
            format!("{COOKIE_NAME}={token}"),
            "Path=/company".to_owned(),
            "HttpOnly".to_owned(),
            "SameSite=Strict".to_owned(),
            "Max-Age=28800".to_owned(),
        ];
        if !insecure_cookie_allowed(&console.env) {
            parts.push("Secure".to_owned());
        }
        parts.join("; ")
    }
}

fn clear_cookie() -> String {
    format!("{COOKIE_NAME}=; Path=/company; HttpOnly; SameSite=Strict; Max-Age=0")
}

impl Console {
    /// `_session(require_csrf, csrf_value)`. A non-ASCII cookie or CSRF value makes Python
    /// raise (no response, docs/spec D-S2); here it is simply no session.
    fn session(&self, ctx: &Ctx, require_csrf: bool, csrf_value: Option<&str>) -> Option<Session> {
        let token = ctx.cookie();
        if token.is_empty() {
            return None;
        }
        let secret = self.secret().ok()?;
        let expected = csrf_for(&secret, &token)?;
        if require_csrf {
            let submitted = csrf_value.unwrap_or("");
            if !submitted.is_ascii() || !ct_eq(&expected, submitted) {
                return None;
            }
        }
        self.validate_session(
            &ctx.rid,
            &sha256_hex(&token),
            &sha256_hex(&expected),
            require_csrf,
        )
    }

    fn same_origin(&self, ctx: &Ctx) -> bool {
        let origin = ctx.incoming.header("Origin").unwrap_or("");
        if origin.is_empty() {
            return true;
        }
        let allowed = self
            .env
            .get("OAOS_COMPANY_HTTPS_ORIGIN")
            .map_or("", |o| o.trim_end_matches('/'));
        !allowed.is_empty() && origin.trim_end_matches('/') == allowed
    }

    pub fn handle(&self, request: &mut Request) -> Reply {
        let incoming = Incoming::from_request(request);
        let ctx = Ctx {
            rid: super::util::uuid4().unwrap_or_default(),
            incoming: &incoming,
            url: request.url().to_owned(),
        };
        // ADR 0001 R5: the Slack Events API posts JSON signed by Slack, not a console form.
        if incoming.method == "POST" && incoming.path == super::slack::EVENTS_PATH {
            return super::slack::handle(&self.env, &self.db, &ctx.rid, request);
        }
        match incoming.method.as_str() {
            "GET" => self.get(&ctx),
            "POST" => self.post(&ctx, request),
            other => Reply::unsupported_method(other),
        }
    }

    fn get(&self, ctx: &Ctx) -> Reply {
        match ctx.incoming.path.as_str() {
            super::oauth::START_PATH => return self.oauth_start(ctx),
            super::oauth::CALLBACK_PATH => return self.oauth_callback(ctx),
            _ => {}
        }
        match route_get(&ctx.incoming.path) {
            Route::Health => typed(200, "text/plain; charset=utf-8", b"ok\n".to_vec()),
            Route::Setup => match self.get_setup(ctx) {
                Ok(reply) => reply,
                Err(_) => html(
                    503,
                    page(
                        "G10 Company 설정",
                        "<p>Company 데이터베이스를 사용할 수 없습니다.</p>",
                        None,
                    ),
                ),
            },
            Route::Login => html(200, page("Company 로그인", &login_body("", ""), None)),
            Route::SetupStatus => match self.setup_status(&ctx.rid) {
                Ok(status) => {
                    use super::pyjson::Value;
                    let safe = Value::Dict(vec![
                        ("state".into(), Value::Str(status.state)),
                        ("complete".into(), Value::Bool(status.complete)),
                        ("next_step".into(), Value::Str(status.next_step)),
                        (
                            "active_admins".into(),
                            Value::Int(i128::from(status.active_admins)),
                        ),
                        (
                            "active_members".into(),
                            Value::Int(i128::from(status.active_members)),
                        ),
                    ]);
                    typed(
                        200,
                        "application/json; charset=utf-8",
                        super::pyjson::dumps(&safe, false, false).into_bytes(),
                    )
                }
                Err(_) => typed(
                    503,
                    "application/json; charset=utf-8",
                    b"{\"state\":\"unavailable\"}".to_vec(),
                ),
            },
            Route::Console => {
                let Some(session) = self.session(ctx, false, None) else {
                    return redirect(LOGIN_PATH, None);
                };
                match self.get_console(ctx, &session) {
                    Ok(reply) => reply,
                    Err(_) => html(
                        503,
                        page(
                            "Company 관리 콘솔",
                            "<p>Company 상태를 읽을 수 없습니다.</p>",
                            None,
                        ),
                    ),
                }
            }
            Route::Approvals => {
                let Some(session) = self.session(ctx, false, None) else {
                    return redirect(LOGIN_PATH, None);
                };
                match self.get_approvals(ctx, &session, "") {
                    Ok(reply) => reply,
                    Err(_) => html(
                        503,
                        page("승인 요청", "<p>승인 요청을 읽을 수 없습니다.</p>", None),
                    ),
                }
            }
            Route::ApiV1 | Route::Unknown => not_found(),
        }
    }

    /// Pending, unexpired approvals of the organization (administrators only), each with an
    /// approve/deny form. The requester's own requests are listed without a form, and
    /// `decide_approval` refuses them anyway (`self_denied`).
    fn get_approvals(&self, ctx: &Ctx, session: &Session, message: &str) -> Outcome<Reply> {
        if session.role != "admin" {
            return Ok(html(
                403,
                page(
                    "승인 요청",
                    "<p>관리자만 승인 요청을 결정할 수 있습니다.</p>",
                    None,
                ),
            ));
        }
        let csrf = csrf_for(&self.secret()?, &ctx.cookie()).ok_or(Failure::Console)?;
        let rows = output(self.psql(
            &ctx.rid,
            &[
                SESSION_CONTEXT,
                "SELECT a.id, m.project_user_id, a.action, \
                 to_char(a.expires_at AT TIME ZONE 'UTC', 'YYYY-MM-DD HH24:MI:SS \"UTC\"'), \
                 (a.requester_id = :'actor'::uuid) \
                 FROM company.approvals a JOIN company.members m \
                 ON m.org_id = a.org_id AND m.id = a.requester_id \
                 WHERE a.state = 'pending' AND a.expires_at > now() \
                 ORDER BY a.expires_at, a.id LIMIT 100",
            ],
            &[("org", &session.org_id), ("actor", &session.member_id)],
        )?);
        Ok(html(200, approvals_body(&rows, &csrf, message)))
    }

    /// POST: administrator session + CSRF, then C07 `decide_approval` as that administrator.
    fn approvals_decide(&self, ctx: &Ctx, form: &[(String, String)]) -> Outcome<Reply> {
        let Some(session) = self.session(ctx, true, form_get(form, "csrf_token")) else {
            return Ok(html(
                403,
                page(
                    "승인 요청",
                    "<p>세션 또는 CSRF 확인에 실패했습니다.</p>",
                    None,
                ),
            ));
        };
        if session.role != "admin" {
            return self.get_approvals(ctx, &session, "");
        }
        let approval_id = form_get(form, "approval_id").unwrap_or("");
        let approve = match form_get(form, "decision") {
            Some("approve") => true,
            Some("deny") => false,
            _ => return Ok(bad_approval_form()),
        };
        if !check_uuid(approval_id) {
            return Ok(bad_approval_form());
        }
        let rows = output(self.psql(
            &ctx.rid,
            &[
                SESSION_CONTEXT,
                "SELECT decision, approval_id FROM company.decide_approval(\
                 :'approval'::uuid, :'approve'::boolean)",
            ],
            &[
                ("org", &session.org_id),
                ("actor", &session.member_id),
                ("approval", approval_id),
                ("approve", if approve { "true" } else { "false" }),
            ],
        )?);
        let decision = rows.first().map(|row| field(row, 0)).unwrap_or_default();
        let message = match decision.as_str() {
            "approved" => "승인했습니다. 요청자가 같은 작업을 다시 요청하면 한 번 실행됩니다.",
            "denied" => "거부했습니다.",
            "self_denied" => "본인 요청은 다른 관리자만 결정할 수 있습니다.",
            "expired" => "만료된 요청입니다.",
            "not_pending" => "이미 결정된 요청입니다.",
            "not_found" => "요청을 찾을 수 없습니다.",
            _ => "결정할 수 없습니다.",
        };
        self.get_approvals(ctx, &session, message)
    }

    fn get_setup(&self, ctx: &Ctx) -> Outcome<Reply> {
        let status = self.setup_status(&ctx.rid)?;
        let mut csrf = None;
        if status.state == "admin_created"
            && let Some(session) = self.session(ctx, false, None)
            && session.role == "admin"
        {
            csrf = Some(csrf_for(&self.secret()?, &ctx.cookie()).ok_or(Failure::Console)?);
        }
        Ok(html(
            200,
            page(
                "G10 Company 설정",
                &setup_body(&status, "", csrf.as_deref()),
                None,
            ),
        ))
    }

    fn get_console(&self, ctx: &Ctx, session: &Session) -> Outcome<Reply> {
        let secret = self.secret()?;
        let csrf = csrf_for(&secret, &ctx.cookie()).ok_or(Failure::Console)?;
        let data = self.dashboard(&ctx.rid, session)?;
        let status = self.setup_status(&ctx.rid)?;
        Ok(html(200, console_body(session, &data, &status, &csrf, "")))
    }

    fn post(&self, ctx: &Ctx, request: &mut Request) -> Reply {
        if !self.same_origin(ctx) {
            return html(
                403,
                page("Company", "<p>요청 출처를 확인할 수 없습니다.</p>", None),
            );
        }
        let Some(form) = self.form(ctx, request) else {
            return html(
                400,
                page("Company", "<p>요청 형식이 올바르지 않습니다.</p>", None),
            );
        };
        let result = match ctx.incoming.path.as_str() {
            "/company/setup/start" => self.setup_start(ctx, &form),
            "/company/setup/confirm" => self.setup_confirm(ctx, &form),
            "/company/setup/mappings" => self.setup_mappings(ctx, &form),
            "/company/login/start" => self.login_start(ctx, &form),
            "/company/login/confirm" => self.login_confirm(ctx, &form),
            "/company/logout" => self.logout(ctx, &form),
            APPROVALS_DECIDE_PATH => self.approvals_decide(ctx, &form),
            _ => Ok(not_found()),
        };
        match result {
            Ok(reply) => reply,
            Err(Failure::Console) => html(
                503,
                page(
                    "Company",
                    "<p>요청을 처리할 수 없습니다. 같은 단계에서 다시 시도하세요.</p>",
                    None,
                ),
            ),
            Err(Failure::Project) => html(
                503,
                page(
                    "Company",
                    "<p>Project API를 확인할 수 없습니다. G10은 대기 상태로 유지됩니다.</p>",
                    None,
                ),
            ),
        }
    }

    /// `_form()`: a urlencoded body of 1..=64 KiB, last value per key, blanks kept.
    fn form(&self, ctx: &Ctx, request: &mut Request) -> Option<Vec<(String, String)>> {
        let length = ctx.incoming.content_length("0")?;
        if length <= 0 || length > MAX_FORM_BYTES {
            return None;
        }
        let content_type = ctx.incoming.header("Content-Type").unwrap_or("");
        if content_type.split(';').next() != Some("application/x-www-form-urlencoded") {
            return None;
        }
        let body = read_body(request, usize::try_from(length).ok()?);
        Some(parse_form(&body, true, true))
    }

    fn project(&self) -> Outcome<ProjectApi> {
        Ok(ProjectApi::from_env(&self.env)?)
    }

    fn setup_start(&self, ctx: &Ctx, form: &[(String, String)]) -> Outcome<Reply> {
        let project_user_id = form_get(form, "project_user_id").unwrap_or("");
        if !check_project_id(project_user_id) {
            let status = self.setup_status(&ctx.rid)?;
            return Ok(html(
                400,
                page(
                    "G10",
                    &setup_body(&status, "Project 계정 ID를 확인하세요.", None),
                    None,
                ),
            ));
        }
        let project = self.project()?;
        project.require_admin(project_user_id)?;
        let code = new_login_code()?;
        let slug = self
            .env
            .get("OAOS_COMPANY_ORG_SLUG")
            .map_or("company", String::as_str);
        let hash = code_hash(&self.secret()?, project_user_id, &code);
        let (decision, _org) = self.start_setup(&ctx.rid, slug, project_user_id, &hash)?;
        Ok(match decision.as_str() {
            "issued" => {
                project.send_direct_message(
                    project_user_id,
                    &format!("OAOS Company G10 초기 관리자 인증 코드: {code} (10분)"),
                )?;
                html(
                    200,
                    page(
                        "G10 일회 코드",
                        &confirm_admin_body(project_user_id, ""),
                        None,
                    ),
                )
            }
            "locked" => {
                let status = self.setup_status(&ctx.rid)?;
                html(
                    429,
                    page(
                        "G10",
                        &setup_body(&status, "잠시 후 다시 시도하세요.", None),
                        None,
                    ),
                )
            }
            _ => {
                let status = self.setup_status(&ctx.rid)?;
                html(
                    409,
                    page(
                        "G10",
                        &setup_body(&status, "이미 완료되었거나 시작할 수 없습니다.", None),
                        None,
                    ),
                )
            }
        })
    }

    fn setup_confirm(&self, ctx: &Ctx, form: &[(String, String)]) -> Outcome<Reply> {
        let project_user_id = form_get(form, "project_user_id").unwrap_or("");
        let code = normalize_code(form_get(form, "code").unwrap_or(""));
        let Some(code) = code.filter(|_| check_project_id(project_user_id)) else {
            return Ok(html(
                400,
                page(
                    "G10",
                    &confirm_admin_body(project_user_id, "코드를 확인하세요."),
                    None,
                ),
            ));
        };
        let status = self.setup_status(&ctx.rid)?;
        let Some(org_id) = status.org_id.clone() else {
            return Ok(html(
                409,
                page(
                    "G10",
                    &setup_body(&status, "먼저 관리자 코드를 요청하세요.", None),
                    None,
                ),
            ));
        };
        let hash = code_hash(&self.secret()?, project_user_id, &code);
        let (decision, member_id) =
            self.confirm_admin(&ctx.rid, &org_id, project_user_id, &hash)?;
        let Some(member_id) = member_id.filter(|_| decision == "admin_created") else {
            return Ok(html(
                400,
                page(
                    "G10",
                    &confirm_admin_body(
                        project_user_id,
                        "코드가 만료되었거나 일치하지 않습니다. 다시 요청하세요.",
                    ),
                    None,
                ),
            ));
        };
        let secret = self.secret()?;
        let token = token_urlsafe().ok_or(Failure::Console)?;
        let csrf = csrf_for(&secret, &token).ok_or(Failure::Console)?;
        if self.open_session(
            &ctx.rid,
            &org_id,
            &member_id,
            &sha256_hex(&token),
            &sha256_hex(&csrf),
        )? != "created"
        {
            return Ok(html(
                503,
                page("G10", "<p>세션을 만들 수 없습니다.</p>", None),
            ));
        }
        Ok(redirect(SETUP_PATH, Some(ctx.cookie_header(self, &token))))
    }

    fn setup_mappings(&self, ctx: &Ctx, form: &[(String, String)]) -> Outcome<Reply> {
        let session = self.session(ctx, true, form_get(form, "csrf_token"));
        let Some(session) = session.filter(|s| s.role == "admin") else {
            return Ok(html(
                403,
                page("G10", "<p>관리자 세션이 필요합니다.</p>", None),
            ));
        };
        let project = self.project()?;
        let raw = form_get(form, "project_user_ids")
            .unwrap_or("")
            .replace(',', "\n");
        let requested: Vec<&str> = crate::pystr::splitlines(&raw)
            .into_iter()
            .map(crate::pystr::strip)
            .filter(|item| !item.is_empty())
            .collect();
        let (mut saved, mut failed) = (Vec::new(), Vec::new());
        for project_user_id in requested {
            if !check_project_id(project_user_id)
                || project.require_member(project_user_id).is_err()
            {
                failed.push(project_user_id);
                continue;
            }
            let decision = self.add_member(
                &ctx.rid,
                &session.org_id,
                &session.member_id,
                project_user_id,
            )?;
            if decision == "created" || decision == "exists" {
                saved.push(project_user_id);
            } else {
                failed.push(project_user_id);
            }
        }
        let status = self.setup_status(&ctx.rid)?;
        let mut completed = "incomplete".to_owned();
        if status.active_members >= 2 {
            completed = self.complete_setup(&ctx.rid, &session.org_id, &session.member_id)?;
        }
        let mut message = format!(
            "저장됨: {}",
            if saved.is_empty() {
                "없음".to_owned()
            } else {
                saved.join(", ")
            }
        );
        if !failed.is_empty() {
            message.push_str(" · 실패(같은 단계에서 재시도): ");
            message.push_str(&failed.join(", "));
        }
        if completed == "complete" {
            message.push_str(" · G10 완료");
        }
        let data = self.dashboard(&ctx.rid, &session)?;
        let secret = self.secret()?;
        let csrf = csrf_for(&secret, &ctx.cookie()).ok_or(Failure::Console)?;
        let status = self.setup_status(&ctx.rid)?;
        Ok(html_cookie(
            200,
            console_body(&session, &data, &status, &csrf, &message),
        ))
    }

    fn login_start(&self, ctx: &Ctx, form: &[(String, String)]) -> Outcome<Reply> {
        let project_user_id = form_get(form, "project_user_id").unwrap_or("");
        if !check_project_id(project_user_id) {
            return Ok(html(
                400,
                page(
                    "Company 로그인",
                    &login_body("계정 ID를 확인하세요.", ""),
                    None,
                ),
            ));
        }
        let project = self.project()?;
        let code = new_login_code()?;
        let hash = code_hash(&self.secret()?, project_user_id, &code);
        let decision = self.begin_login(&ctx.rid, project_user_id, &hash)?;
        Ok(match decision.as_str() {
            "issued" => {
                project.send_direct_message(
                    project_user_id,
                    &format!("OAOS Company 관리 콘솔 일회 코드: {code} (10분)"),
                )?;
                html(
                    200,
                    page("Company 로그인", &login_body("", project_user_id), None),
                )
            }
            "locked" => html(
                429,
                page(
                    "Company 로그인",
                    &login_body("잠시 후 다시 시도하세요.", ""),
                    None,
                ),
            ),
            _ => html(
                401,
                page(
                    "Company 로그인",
                    &login_body("등록된 활성 계정에만 코드를 보냅니다.", ""),
                    None,
                ),
            ),
        })
    }

    fn login_confirm(&self, ctx: &Ctx, form: &[(String, String)]) -> Outcome<Reply> {
        let project_user_id = form_get(form, "project_user_id").unwrap_or("");
        let code = normalize_code(form_get(form, "code").unwrap_or(""));
        let Some(code) = code.filter(|_| check_project_id(project_user_id)) else {
            return Ok(html(
                400,
                page(
                    "Company 로그인",
                    &login_body("코드를 확인하세요.", project_user_id),
                    None,
                ),
            ));
        };
        let secret = self.secret()?;
        let token = token_urlsafe().ok_or(Failure::Console)?;
        let csrf = csrf_for(&secret, &token).ok_or(Failure::Console)?;
        let decision = self.consume_login(
            &ctx.rid,
            project_user_id,
            &code_hash(&secret, project_user_id, &code),
            &sha256_hex(&token),
            &sha256_hex(&csrf),
        )?;
        if decision != "authenticated" {
            return Ok(html(
                401,
                page(
                    "Company 로그인",
                    &login_body("코드가 만료되었거나 일치하지 않습니다.", project_user_id),
                    None,
                ),
            ));
        }
        Ok(redirect(
            CONSOLE_PATH,
            Some(ctx.cookie_header(self, &token)),
        ))
    }

    fn logout(&self, ctx: &Ctx, form: &[(String, String)]) -> Outcome<Reply> {
        if self
            .session(ctx, true, form_get(form, "csrf_token"))
            .is_none()
        {
            return Ok(redirect(LOGIN_PATH, None));
        }
        self.revoke_session(&ctx.rid, &sha256_hex(&ctx.cookie()))?;
        Ok(redirect(LOGIN_PATH, Some(clear_cookie())))
    }
}

// --- ADR 0001 R5: member OAuth delegation (docs/spec/company-service.md §14.1) -------------

fn query_value(url: &str, name: &str) -> String {
    let query = url.split_once('?').map_or("", |(_, q)| q);
    form_urlencoded::parse(query.as_bytes())
        .filter(|(k, _)| k == name)
        .map(|(_, v)| v.into_owned())
        .last()
        .unwrap_or_default()
}

fn oauth_page(status: u16, message: &str) -> Reply {
    html(
        status,
        page(
            "연동 연결",
            &format!(
                "<h1>연동 연결</h1>{}<p><a href=\"{CONSOLE_PATH}\">콘솔로 돌아가기</a></p>",
                notice(message)
            ),
            None,
        ),
    )
}

impl Console {
    fn callback_uri(&self) -> String {
        let origin = self
            .env
            .get("OAOS_COMPANY_HTTPS_ORIGIN")
            .map_or("", |o| o.trim_end_matches('/'));
        format!("{origin}{}", super::oauth::CALLBACK_PATH)
    }

    /// `GET /company/oauth/start?provider=`: a signed, session-bound state and the provider's
    /// consent URL (303).
    fn oauth_start(&self, ctx: &Ctx) -> Reply {
        use super::oauth;
        let Some(session) = self.session(ctx, false, None) else {
            return redirect(LOGIN_PATH, None);
        };
        let provider = query_value(&ctx.url, "provider");
        if !matches!(provider.as_str(), "google_workspace" | "microsoft_365") {
            return oauth_page(400, "연결할 서비스가 올바르지 않습니다.");
        }
        let Ok(secret) = self.secret() else {
            return oauth_page(503, "콘솔 설정을 확인할 수 없습니다.");
        };
        let Some((_workspace, tenant, redirect_uri, scopes)) = oauth::app(
            &self.db,
            &ctx.rid,
            &session.org_id,
            &session.member_id,
            &provider,
        ) else {
            return oauth_page(409, "조직이 이 서비스를 선택하지 않았거나 앱이 없습니다.");
        };
        if redirect_uri != self.callback_uri() {
            return oauth_page(409, "조직 앱의 redirect URI가 이 콘솔 주소와 다릅니다.");
        }
        let Some(conf) = oauth::provider_conf(&self.env, &provider, &tenant) else {
            return oauth_page(503, "조직 앱의 OAuth 설정이 없습니다.");
        };
        let Some(nonce) = oauth::new_nonce() else {
            return oauth_page(503, "요청을 처리할 수 없습니다.");
        };
        let session_hash = sha256_hex(&ctx.cookie());
        let started = self
            .psql(
                &ctx.rid,
                &["SELECT decision FROM company.runtime_oauth_begin(:'session', :'provider', :'state')"],
                &[
                    ("session", &session_hash),
                    ("provider", &provider),
                    ("state", &sha256_hex(&nonce)),
                ],
            )
            .ok()
            .and_then(|r| output(r).first().map(|row| field(row, 0)));
        match started.as_deref() {
            Some("started") => {}
            Some("too_many") => {
                return oauth_page(
                    429,
                    "진행 중인 연결 요청이 많습니다. 잠시 뒤 다시 시도하세요.",
                );
            }
            Some("not_selected") => {
                return oauth_page(409, "조직이 이 서비스를 선택하지 않았습니다.");
            }
            _ => return oauth_page(503, "요청을 처리할 수 없습니다."),
        }
        let state = oauth::make_state(
            &secret,
            &nonce,
            oauth::now() + oauth::STATE_TTL,
            conf.code,
            &session_hash,
        );
        let (_verifier, challenge) = oauth::pkce(&secret, &nonce);
        let scope = oauth::consent_scopes(&provider, &scopes).join(" ");
        let mut params: Vec<(&str, &str)> = vec![
            ("response_type", "code"),
            ("client_id", conf.client_id.as_str()),
            ("redirect_uri", redirect_uri.as_str()),
            ("scope", scope.as_str()),
            ("state", state.as_str()),
            ("code_challenge", challenge.as_str()),
            ("code_challenge_method", "S256"),
        ];
        if provider == "google_workspace" {
            params.extend([("access_type", "offline"), ("prompt", "consent")]);
        } else {
            params.push(("response_mode", "query"));
        }
        let query = form_urlencoded::Serializer::new(String::new())
            .extend_pairs(params)
            .finish();
        let separator = if conf.authorize_url.contains('?') {
            '&'
        } else {
            '?'
        };
        redirect(&format!("{}{separator}{query}", conf.authorize_url), None)
    }

    /// `GET /company/oauth/callback`: state → code exchange → user info round trip → the
    /// member's own Vault row + delegation → `integration/external_roundtrip`.
    fn oauth_callback(&self, ctx: &Ctx) -> Reply {
        use super::oauth;
        let Some(session) = self.session(ctx, false, None) else {
            // The session cookie is SameSite=Strict: a browser does not send it on the
            // provider's cross-site redirect. One same-site navigation from this page does.
            if query_value(&ctx.url, "resume") == "1" {
                return redirect(LOGIN_PATH, None);
            }
            let target = format!(
                "{}{}resume=1",
                ctx.url,
                if ctx.url.contains('?') { '&' } else { '?' }
            );
            let target = escape(&target);
            let mut reply = html(
                200,
                page(
                    "연동 연결",
                    &format!(
                        "<p>연결을 마무리하는 중입니다.</p><p><a href=\"{target}\">계속</a></p>"
                    ),
                    None,
                ),
            );
            reply
                .headers
                .push(("Refresh".to_owned(), format!("0;url={target}")));
            return reply;
        };
        let (org, member) = (session.org_id.clone(), session.member_id.clone());
        let Ok(secret) = self.secret() else {
            return oauth_page(503, "콘솔 설정을 확인할 수 없습니다.");
        };
        let session_hash = sha256_hex(&ctx.cookie());
        let state = query_value(&ctx.url, "state");
        let (nonce, provider) =
            match oauth::check_state(&secret, &state, &session_hash, oauth::now()) {
                Ok(found) => found,
                Err(_) => {
                    return oauth_page(
                        400,
                        "연결 요청이 올바르지 않거나 만료되었습니다. 다시 시작하세요.",
                    );
                }
            };
        let consumed = self
            .psql(
                &ctx.rid,
                &["SELECT decision, org_id, member_id FROM company.runtime_oauth_consume(:'session', :'provider', :'state')"],
                &[
                    ("session", &session_hash),
                    ("provider", provider),
                    ("state", &sha256_hex(&nonce)),
                ],
            )
            .ok()
            .and_then(|r| output(r).first().cloned());
        let Some(row) = consumed else {
            return oauth_page(503, "요청을 처리할 수 없습니다.");
        };
        if field(&row, 0) != "consumed" || field(&row, 1) != org || field(&row, 2) != member {
            return oauth_page(
                400,
                "연결 요청이 이미 쓰였거나 만료되었습니다. 다시 시작하세요.",
            );
        }
        let fail = |status: u16, reason: &str, message: &str| {
            oauth::audit(
                &self.db,
                &ctx.rid,
                &org,
                &member,
                "oauth_failed",
                provider,
                "deny",
                reason,
                &serde_json::json!({"provider": provider}),
            );
            oauth_page(status, message)
        };
        if !query_value(&ctx.url, "error").is_empty() {
            return fail(400, "consent_denied", "공급자 동의가 완료되지 않았습니다.");
        }
        let code = query_value(&ctx.url, "code");
        if code.is_empty() || code.len() > 4096 || code.chars().any(char::is_control) {
            return fail(400, "code_missing", "공급자 응답이 올바르지 않습니다.");
        }
        let Some((workspace, tenant, redirect_uri, scopes)) =
            oauth::app(&self.db, &ctx.rid, &org, &member, provider)
        else {
            return fail(
                409,
                "not_selected",
                "조직이 이 서비스를 선택하지 않았습니다.",
            );
        };
        let Some(conf) = oauth::provider_conf(&self.env, provider, &tenant) else {
            return fail(503, "not_configured", "조직 앱의 OAuth 설정이 없습니다.");
        };
        let (verifier, _challenge) = oauth::pkce(&secret, &nonce);
        let Some(tokens) = oauth::exchange(&conf, &code, &redirect_uri, &verifier) else {
            return fail(502, "token_exchange", "공급자에서 토큰을 받지 못했습니다.");
        };
        let Some((subject, hd)) = oauth::userinfo(&conf, &tokens.access_token) else {
            return fail(502, "userinfo", "공급자 계정을 확인하지 못했습니다.");
        };
        if provider == "google_workspace" && hd.as_deref() != Some(workspace.as_str()) {
            return fail(403, "workspace_mismatch", "조직 Workspace 계정이 아닙니다.");
        }
        let Some(sealed) = oauth::seal(&self.env, &tokens, &org, &member, provider) else {
            return fail(503, "vault_key", "Vault 키를 확인할 수 없습니다.");
        };
        match oauth::store(
            &self.db, &ctx.rid, &org, &member, provider, &sealed, &subject, &workspace, &scopes,
        ) {
            Ok(decision) if decision == "created" => {}
            Ok(decision) => {
                return fail(
                    409,
                    &decision,
                    "이 계정은 다른 구성원에게 이미 연결되어 있거나 연결할 수 없습니다.",
                );
            }
            Err(reason) => return fail(503, reason, "자격을 저장하지 못했습니다."),
        }
        oauth::audit(
            &self.db,
            &ctx.rid,
            &org,
            &member,
            "external_roundtrip",
            provider,
            "allow",
            "oauth_callback",
            &serde_json::json!({
                "provider": provider,
                "subject": oauth::subject_hash(&subject),
                "scopes": scopes.len(),
                "refresh": tokens.refresh_token.is_some(),
                "round_trip": "userinfo",
            }),
        );
        redirect(CONSOLE_PATH, None)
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
    fn codes_and_normalization() {
        let code = new_login_code().expect("random");
        assert_eq!(code.len(), 12);
        assert!(code.bytes().all(|b| CODE_ALPHABET.contains(&b)));
        assert_eq!(
            normalize_code("abcd-efgh jkmn").as_deref(),
            Some("ABCDEFGHJKMN")
        );
        assert_eq!(normalize_code("ABCDEFGHJKM"), None);
        assert_eq!(normalize_code("ABCDEFGHJKMI"), None);
        // Python str.upper(): U+017F LATIN SMALL LETTER LONG S becomes "S".
        assert_eq!(
            normalize_code("ſBCDEFGHJKMN").as_deref(),
            Some("SBCDEFGHJKMN")
        );
        assert_eq!(
            normalize_code("ABCDEF\u{3000}GHJKMN").as_deref(),
            Some("ABCDEFGHJKMN")
        );
    }

    #[test]
    fn hashes_match_python() {
        // python3 -c 'import hmac,hashlib; print(hmac.new(b"k"*32, b"login-code:admin:ABCDEFGHJKMN", hashlib.sha256).hexdigest())'
        assert_eq!(
            code_hash(&[b'k'; 32], "admin", "ABCDEFGHJKMN"),
            hmac_hex(&[b'k'; 32], b"login-code:admin:ABCDEFGHJKMN")
        );
        assert_eq!(csrf_for(&[b'k'; 32], "tok\u{e9}"), None);
        assert!(csrf_for(&[b'k'; 32], "tok").is_some_and(|c| check_hash(&c)));
    }

    #[test]
    fn validators() {
        assert!(check_project_id("project-admin"));
        assert!(!check_project_id("-x"));
        assert!(!check_project_id(&"a".repeat(129)));
        assert!(check_uuid("00000000-0000-0000-0000-000000000001"));
        assert!(!check_uuid("00000000-0000-0000-0000-00000000000A"));
    }

    #[test]
    fn insecure_cookie_needs_both_switches_and_test_origin() {
        let base = [
            ("OAOS_COMPANY_CONSOLE_TEST", "1"),
            ("OAOS_COMPANY_COOKIE_SECURE", "0"),
            ("OAOS_COMPANY_HTTPS_ORIGIN", "https://e.example.test"),
        ];
        assert!(insecure_cookie_allowed(&env(&base)));
        assert!(!insecure_cookie_allowed(&env(&base[1..])));
        let mut prod = base.to_vec();
        prod[2] = ("OAOS_COMPANY_HTTPS_ORIGIN", "https://company.example.com");
        assert!(!insecure_cookie_allowed(&env(&prod)));
    }

    #[test]
    fn secret_is_strict_base64_of_32_bytes() {
        let good = "a2tra2tra2tra2tra2tra2tra2tra2tra2tra2tra2s=";
        assert!(console_secret(&env(&[("OAOS_COMPANY_CONSOLE_SECRET", good)])).is_some());
        assert!(console_secret(&env(&[("OAOS_COMPANY_CONSOLE_SECRET", "a2tr")])).is_none());
        assert!(console_secret(&env(&[("OAOS_COMPANY_CONSOLE_SECRET", &good[..43])])).is_none());
        assert!(console_secret(&env(&[])).is_none());
    }

    #[test]
    fn routes() {
        assert!(matches!(route_get("/company/api/v1/actions"), Route::ApiV1));
        assert!(matches!(route_get("/company/health"), Route::Health));
        assert!(matches!(route_get("/company/setup/"), Route::Unknown));
    }
}
