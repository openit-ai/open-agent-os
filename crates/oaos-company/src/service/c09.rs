// SPDX-License-Identifier: BUSL-1.1
// Company edition: see LICENSE-COMPANY at the repository root.
//! C09 management console: four read-only tabs behind an authenticated session
//! (`editions/company/app/console.py`, docs/spec/company-service.md §2.2).
//!
//! C10 replaces this console with the G10 console ([`super::console`]); C09 keeps it so the
//! phase can be installed and read back on its own.

use std::collections::HashMap;
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use tiny_http::Request;

use super::db::{Db, Row};
use super::http::{Incoming, Reply, form_get, parse_form, read_body};
use super::pyjson::{self, Value};
use super::util::{ct_eq, escape, sha256_hex};

const SESSION_COOKIE: &str = "oaos_company_session";
const CSRF_COOKIE: &str = "oaos_company_csrf";
const TABS: [&str; 4] = ["members", "integrations", "policies", "status"];
const MAX_FORM_BYTES: i64 = 4096;
pub const SERVER_NAME: &str = "OAOSCompanyConsole/1.0";

fn tab_label(tab: &str) -> Option<&'static str> {
    match tab {
        "members" => Some("구성원"),
        "integrations" => Some("연동"),
        "policies" => Some("정책"),
        "status" => Some("상태"),
        _ => None,
    }
}

pub struct C09 {
    pub db: Db,
}

struct Session {
    session_id: String,
    org_id: String,
    member_id: String,
    role: String,
    csrf_hash: String,
}

/// `_is_uuid`: 8-4-4-4-12 hexadecimal digits in either case.
fn is_uuid(value: &str) -> bool {
    let groups: Vec<&str> = value.split('-').collect();
    value.len() == 36
        && groups.iter().map(|g| g.len()).eq([8, 4, 4, 4, 12])
        && groups
            .iter()
            .all(|g| g.bytes().all(|b| b.is_ascii_hexdigit()))
}

fn is_hash(value: &str) -> bool {
    value.len() == 64
        && value
            .bytes()
            .all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
}

/// `_escape(value)`: `None` is empty, anything else is `str(value)`, HTML-escaped.
fn escape_value(value: Option<&Value>) -> String {
    match value {
        None | Some(Value::Null) => String::new(),
        Some(v) => escape(&pyjson::py_str(v)),
    }
}

/// psql output lines as `_last_line` sees them: columns joined by `|`, empty lines dropped.
fn lines(results: &[Vec<Row>]) -> Vec<String> {
    results
        .iter()
        .flatten()
        .map(|row| {
            row.iter()
                .map(|v| v.as_deref().unwrap_or(""))
                .collect::<Vec<_>>()
                .join("|")
        })
        .filter(|line| !line.is_empty())
        .collect()
}

fn last_line(results: &[Vec<Row>]) -> String {
    lines(results).pop().unwrap_or_default()
}

/// `SimpleCookie().load(header)` reduced to `name=value` pairs. A value in double quotes is
/// unquoted; a key without a value that is not a cookie attribute makes the header invalid
/// (Python then loads nothing). docs/spec D-S11.
fn cookies(header: &str) -> (String, String) {
    const ATTRIBUTES: [&str; 10] = [
        "expires",
        "path",
        "comment",
        "domain",
        "max-age",
        "secure",
        "httponly",
        "version",
        "samesite",
        "partitioned",
    ];
    let mut session = String::new();
    let mut csrf = String::new();
    for part in header.split(';') {
        let part = part.trim();
        if part.is_empty() {
            continue;
        }
        let Some((name, value)) = part.split_once('=') else {
            if ATTRIBUTES.contains(&part.to_ascii_lowercase().as_str()) {
                continue;
            }
            return (String::new(), String::new());
        };
        let (name, value) = (name.trim(), value.trim());
        let value = value
            .strip_prefix('"')
            .and_then(|v| v.strip_suffix('"'))
            .map_or_else(
                || value.to_owned(),
                |v| v.replace("\\\"", "\"").replace("\\\\", "\\"),
            );
        match name {
            SESSION_COOKIE => session = value,
            CSRF_COOKIE => csrf = value,
            _ => {}
        }
    }
    (session, csrf)
}

/// `service_state()`: `systemctl --user is-active oaos-company.service` within 5 seconds.
fn service_state() -> String {
    let Ok(mut child) = Command::new("systemctl")
        .args(["--user", "is-active", "oaos-company.service"])
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
    else {
        return "unknown".to_owned();
    };
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        match child.try_wait() {
            Ok(Some(_)) => break,
            Ok(None) if Instant::now() < deadline => std::thread::sleep(Duration::from_millis(10)),
            _ => {
                let _ = child.kill();
                let _ = child.wait();
                return "unknown".to_owned();
            }
        }
    }
    let mut out = String::new();
    if let Some(mut stdout) = child.stdout.take() {
        use std::io::Read as _;
        let _ = stdout.read_to_string(&mut out);
    }
    let state = crate::pystr::strip(&out);
    if matches!(state, "active" | "inactive" | "failed") {
        state.to_owned()
    } else {
        "unknown".to_owned()
    }
}

fn render_value(value: Option<&Value>) -> String {
    match value {
        Some(v @ (Value::Dict(_) | Value::List(_))) => {
            format!("<code>{}</code>", escape(&pyjson::dumps(v, false, true)))
        }
        Some(Value::Bool(true)) => "yes".to_owned(),
        Some(Value::Bool(false)) => "no".to_owned(),
        other => escape_value(other),
    }
}

const EMPTY: &str = "<p class=\"empty\">표시할 항목이 없습니다.</p>";

fn render_rows(rows: &[Value]) -> String {
    if rows.is_empty() {
        return EMPTY.to_owned();
    }
    let mut columns: Vec<&str> = Vec::new();
    for row in rows {
        if let Value::Dict(items) = row {
            for (key, _) in items {
                if !columns.contains(&key.as_str()) {
                    columns.push(key);
                }
            }
        }
    }
    if columns.is_empty() {
        return EMPTY.to_owned();
    }
    let head: String = columns
        .iter()
        .map(|c| format!("<th>{}</th>", escape(c)))
        .collect();
    let mut body = String::new();
    for row in rows {
        // A non-object row makes Python raise AttributeError (no response); here its cells
        // are empty.
        let cells: String = columns
            .iter()
            .map(|c| format!("<td>{}</td>", render_value(row.get(c))))
            .collect();
        body.push_str(&format!("<tr>{cells}</tr>"));
    }
    format!("<table><thead><tr>{head}</tr></thead><tbody>{body}</tbody></table>")
}

fn render_data(data: &Value) -> String {
    let Value::Dict(items) = data else {
        return EMPTY.to_owned();
    };
    if items.is_empty() {
        return EMPTY.to_owned();
    }
    let mut blocks = String::new();
    for (key, value) in items {
        blocks.push_str(&format!("<h2>{}</h2>", escape(key)));
        match value {
            Value::List(rows) => blocks.push_str(&render_rows(rows)),
            Value::Dict(_) => blocks.push_str(&render_rows(std::slice::from_ref(value))),
            other => blocks.push_str(&format!("<p>{}</p>", render_value(Some(other)))),
        }
    }
    blocks
}

fn render_page(session: &Session, tab: &str, snapshot: &Value, csrf: &str) -> String {
    let scope = snapshot
        .get("scope")
        .cloned()
        .unwrap_or(Value::Str("self".into()));
    let mut data = snapshot
        .get("data")
        .cloned()
        .unwrap_or(Value::Dict(Vec::new()));
    if tab == "status"
        && let Value::Dict(items) = &mut data
    {
        Value::insert(items, "service_state".into(), Value::Str(service_state()));
    }
    let nav: String = TABS
        .iter()
        .map(|name| {
            format!(
                "<a class=\"{}\" href=\"/company/console/{name}\">{}</a>",
                if *name == tab { "active" } else { "" },
                escape(tab_label(name).unwrap_or(name))
            )
        })
        .collect();
    format!(
        r#"<!doctype html>
<html lang="ko"><head><meta charset="utf-8">
<meta name="viewport" content="width=device-width, initial-scale=1">
<title>OAOS Company 관리 콘솔</title>
<style>
body{{font-family:system-ui,-apple-system,"Noto Sans KR",sans-serif;margin:0;background:#f5f6f8;color:#1b1f24}}
header{{background:#14213d;color:#fff;padding:16px 24px;display:flex;justify-content:space-between;align-items:center;gap:16px;flex-wrap:wrap}}
header h1{{font-size:18px;margin:0}}
.badge{{background:#2b3a67;padding:4px 10px;border-radius:999px;font-size:13px}}
nav{{display:flex;gap:8px;padding:16px 24px;background:#fff;border-bottom:1px solid #dde1e7;flex-wrap:wrap}}
nav a{{text-decoration:none;color:#334155;padding:8px 14px;border-radius:8px;font-weight:600}}
nav a.active{{background:#14213d;color:#fff}}
main{{padding:20px 24px;max-width:1200px}}
table{{border-collapse:collapse;width:100%;background:#fff;margin-bottom:20px;border-radius:8px;overflow:hidden}}
th,td{{text-align:left;padding:8px 10px;border-bottom:1px solid #e5e8ec;font-size:14px;vertical-align:top}}
th{{background:#eef1f5;font-weight:700}}
code{{word-break:break-all;font-size:12px}}
.empty{{color:#64748b}}
.meta{{display:flex;gap:10px;align-items:center;margin-bottom:14px;flex-wrap:wrap}}
form{{margin:0}}
button{{background:#14213d;color:#fff;border:0;border-radius:8px;padding:8px 14px;font-weight:600;cursor:pointer}}
</style></head>
<body>
<header><h1>OAOS Company 관리 콘솔</h1>
<div class="meta"><span class="badge">역할: {role}</span>
<span class="badge">범위: {scope}</span>
<form method="post" action="/company/console/logout">
<input type="hidden" name="csrf" value="{csrf}">
<button type="submit">로그아웃</button></form></div></header>
<nav>{nav}</nav>
<main><h1>{title}</h1>
{data}
</main></body></html>
"#,
        role = escape(&session.role),
        scope = escape_value(Some(&scope)),
        csrf = escape(csrf),
        title = escape(tab_label(tab).unwrap_or(tab)),
        data = render_data(&data),
    )
}

const LOGIN_PAGE: &str = r#"<!doctype html>
<html lang="ko"><head><meta charset="utf-8">
<meta name="viewport" content="width=device-width, initial-scale=1">
<title>OAOS Company 로그인</title>
<style>
body{font-family:system-ui,-apple-system,"Noto Sans KR",sans-serif;background:#f5f6f8;color:#1b1f24;display:grid;place-items:center;min-height:100vh;margin:0}
main{background:#fff;padding:32px;border-radius:12px;max-width:560px;box-shadow:0 8px 30px rgba(15,23,42,.08)}
h1{margin-top:0;font-size:22px}
code{background:#eef1f5;padding:2px 6px;border-radius:6px}
</style></head>
<body><main>
<h1>OAOS Company 관리 콘솔</h1>
<p>등록된 Project 계정의 일회 코드 로그인이 필요합니다.</p>
<p>초기 관리자 생성과 로그인 연결은 G10/C10 단계에서 완료됩니다.
C09는 관리자·구성원 화면, 탭별 권한, 비밀 마스킹과 서비스 상태를 제공합니다.</p>
<p><code>/company/console/members</code>, <code>/company/console/integrations</code>,
<code>/company/console/policies</code>, <code>/company/console/status</code></p>
</main></body></html>
"#;

fn render_error(status: u16, message: &str) -> Reply {
    let body = format!(
        "<!doctype html><html lang=\"ko\"><head><meta charset=\"utf-8\">\
         <title>OAOS Company</title></head><body><main><h1>{}</h1></main></body></html>",
        escape(message)
    );
    send(
        status,
        body.into_bytes(),
        "text/html; charset=utf-8",
        Vec::new(),
    )
}

fn send(status: u16, body: Vec<u8>, content_type: &str, extra: Vec<(String, String)>) -> Reply {
    let mut headers = vec![
        ("Content-Type".to_owned(), content_type.to_owned()),
        ("Cache-Control".to_owned(), "no-store".to_owned()),
        ("X-Content-Type-Options".to_owned(), "nosniff".to_owned()),
        ("Referrer-Policy".to_owned(), "no-referrer".to_owned()),
        (
            "Content-Security-Policy".to_owned(),
            "default-src 'none'; style-src 'unsafe-inline'; form-action 'self'".to_owned(),
        ),
    ];
    headers.extend(extra);
    Reply::new(status, headers, body)
}

fn redirect(location: &str, extra: Vec<(String, String)>) -> Reply {
    let mut headers = vec![("Location".to_owned(), location.to_owned())];
    headers.extend(extra);
    send(303, Vec::new(), "text/html; charset=utf-8", headers)
}

fn json(status: u16, text: String) -> Reply {
    send(status, text.into_bytes(), "application/json", Vec::new())
}

impl C09 {
    fn authenticate(&self, token: &str) -> Option<Session> {
        if token.is_empty() || token.chars().count() > 256 {
            return None;
        }
        let results = self
            .db
            .run(
                None,
                &[
                    "SELECT 'AUTH|' || session_id::text || '|' || org_id::text || '|' \
                   || member_id::text || '|' || role || '|' || csrf_hash || '|' \
                   || extract(epoch from expires_at)::bigint \
                   FROM company.console_authenticate(:'hash');",
                ],
                &[("hash", &sha256_hex(token))],
            )
            .ok()?;
        let line = last_line(&results);
        let parts: Vec<&str> = line.split('|').collect();
        if parts.len() != 7 || parts[0] != "AUTH" {
            return None;
        }
        let [_, session_id, org_id, member_id, role, csrf_hash, _expires] = parts[..] else {
            return None;
        };
        if !matches!(role, "admin" | "member")
            || ![session_id, org_id, member_id].iter().all(|v| is_uuid(v))
            || !is_hash(csrf_hash)
        {
            return None;
        }
        Some(Session {
            session_id: session_id.to_owned(),
            org_id: org_id.to_owned(),
            member_id: member_id.to_owned(),
            role: role.to_owned(),
            csrf_hash: csrf_hash.to_owned(),
        })
    }

    fn error_snapshot(tab: Option<&str>) -> Value {
        let mut items = vec![("decision".to_owned(), Value::Str("error".into()))];
        if let Some(tab) = tab {
            items.push(("tab".to_owned(), Value::Str(tab.into())));
        }
        items.push(("data".to_owned(), Value::Dict(Vec::new())));
        Value::Dict(items)
    }

    fn snapshot(&self, session: &Session, tab: &str) -> Value {
        let Ok(results) = self.db.run(
            None,
            &[
                "SELECT set_config('company.org_id', :'org', false);",
                "SELECT set_config('company.member_id', :'member', false);",
                "SELECT company.console_snapshot(:'tab')::text;",
            ],
            &[
                ("org", &session.org_id),
                ("member", &session.member_id),
                ("tab", tab),
            ],
        ) else {
            return Self::error_snapshot(Some(tab));
        };
        match pyjson::loads(&last_line(&results)) {
            Some(value @ Value::Dict(_)) => value,
            Some(_) => Self::error_snapshot(None),
            None => Self::error_snapshot(Some(tab)),
        }
    }

    fn revoke_session(&self, session: &Session) {
        let _ = self.db.run(
            None,
            &[
                "SELECT set_config('company.org_id', :'org', false);",
                "SELECT set_config('company.member_id', :'member', false);",
                "SELECT company.console_revoke_session(:'session');",
            ],
            &[
                ("org", &session.org_id),
                ("member", &session.member_id),
                ("session", &session.session_id),
            ],
        );
    }

    pub fn handle(&self, request: &mut Request) -> Reply {
        let incoming = Incoming::from_request(request);
        match incoming.method.as_str() {
            "GET" => self.get(&incoming),
            "POST" => self.post(&incoming, request),
            "PUT" | "DELETE" | "PATCH" => send(
                405,
                b"Method not allowed\n".to_vec(),
                "text/plain; charset=utf-8",
                Vec::new(),
            ),
            other => Reply::unsupported_method(other),
        }
    }

    fn get(&self, incoming: &Incoming) -> Reply {
        let path = incoming.path.as_str();
        let (token, csrf_cookie) = cookies(incoming.header("Cookie").unwrap_or(""));
        match path {
            "/company/health" => {
                return send(
                    200,
                    b"ok\n".to_vec(),
                    "text/plain; charset=utf-8",
                    Vec::new(),
                );
            }
            "/company" | "/company/" => return redirect("/company/console", Vec::new()),
            "/company/console" => return redirect("/company/console/members", Vec::new()),
            "/company/console/login" => {
                return send(
                    200,
                    LOGIN_PAGE.as_bytes().to_vec(),
                    "text/html; charset=utf-8",
                    Vec::new(),
                );
            }
            _ => {}
        }
        let tab = path.rsplit('/').next().unwrap_or("");
        if path.starts_with("/company/console/api/") {
            if !TABS.contains(&tab) {
                return json(404, "{\"decision\": \"invalid\"}".to_owned());
            }
            let Some(session) = self.authenticate(&token) else {
                return json(401, "{\"decision\": \"unauthenticated\"}".to_owned());
            };
            let value = self.snapshot(&session, tab);
            return json(200, pyjson::dumps(&value, false, false));
        }
        if path.starts_with("/company/console/") {
            if !TABS.contains(&tab) {
                return render_error(404, "Not found");
            }
            let Some(session) = self.authenticate(&token) else {
                return redirect("/company/console/login", Vec::new());
            };
            let value = self.snapshot(&session, tab);
            if value.get("decision").and_then(Value::as_str) != Some("allow") {
                return render_error(403, "접근할 수 없습니다.");
            }
            let page = render_page(&session, tab, &value, &csrf_cookie);
            return send(
                200,
                page.into_bytes(),
                "text/html; charset=utf-8",
                Vec::new(),
            );
        }
        render_error(404, "Not found")
    }

    fn post(&self, incoming: &Incoming, request: &mut Request) -> Reply {
        match incoming.path.as_str() {
            "/company/console/logout" => self.logout(incoming, request),
            "/company/console/login" => {
                render_error(501, "로그인 연결은 G10/C10 단계에서 활성화됩니다.")
            }
            _ => render_error(404, "Not found"),
        }
    }

    fn logout(&self, incoming: &Incoming, request: &mut Request) -> Reply {
        let (token, csrf_cookie) = cookies(incoming.header("Cookie").unwrap_or(""));
        let Some(session) = self.authenticate(&token) else {
            return redirect("/company/console/login", Vec::new());
        };
        let length = incoming
            .header("Content-Length")
            .map_or(Some(0), |v| crate::pystr::int(v).ok())
            .unwrap_or(0);
        if !(0..=MAX_FORM_BYTES).contains(&length) {
            return render_error(413, "요청이 너무 큽니다.");
        }
        let body = read_body(request, usize::try_from(length).unwrap_or(0));
        let form = parse_form(&body, false, false);
        let submitted = form_get(&form, "csrf").unwrap_or("");
        let expected = if submitted.is_empty() {
            String::new()
        } else {
            sha256_hex(submitted)
        };
        let cookie_csrf = if csrf_cookie.is_empty() {
            String::new()
        } else {
            sha256_hex(&csrf_cookie)
        };
        if !(ct_eq(&expected, &session.csrf_hash) && ct_eq(&cookie_csrf, &session.csrf_hash)) {
            return render_error(403, "CSRF 검증에 실패했습니다.");
        }
        self.revoke_session(&session);
        // console.py sends these two values under the header names `oaos_company_session`
        // and `oaos_company_csrf`, so browsers never clear the cookies (docs/spec D-S1).
        // They are real Set-Cookie headers here.
        redirect(
            "/company/console/login",
            vec![
                (
                    "Set-Cookie".to_owned(),
                    format!(
                        "{SESSION_COOKIE}=deleted; Path=/company; Secure; HttpOnly; SameSite=Strict; Max-Age=0"
                    ),
                ),
                (
                    "Set-Cookie".to_owned(),
                    format!(
                        "{CSRF_COOKIE}=deleted; Path=/company; Secure; HttpOnly; SameSite=Strict; Max-Age=0"
                    ),
                ),
            ],
        )
    }
}

/// `int(os.environ.get("OAOS_COMPANY_CONSOLE_PORT", "8765"))`, a TCP port.
pub fn port(env: &HashMap<String, String>) -> Option<u16> {
    let raw = env
        .get("OAOS_COMPANY_CONSOLE_PORT")
        .map_or("8765", String::as_str);
    crate::pystr::int(raw)
        .ok()
        .and_then(|p| u16::try_from(p).ok())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cookie_parsing() {
        assert_eq!(
            cookies("oaos_company_session=admin-token; oaos_company_csrf=csrf-token"),
            ("admin-token".to_owned(), "csrf-token".to_owned())
        );
        assert_eq!(
            cookies("oaos_company_session=\"a b\""),
            ("a b".to_owned(), String::new())
        );
        assert_eq!(
            cookies("bogus; oaos_company_session=x"),
            (String::new(), String::new())
        );
        assert_eq!(cookies("Secure; oaos_company_session=x").0, "x");
    }

    #[test]
    fn rendering_matches_python_shapes() {
        let data = pyjson::loads(
            r#"{"members": [{"project_user_id": "a", "ok": true}, {"extra": {"b": 1, "a": null}}], "count": 2, "none": []}"#,
        )
        .expect("json");
        let html = render_data(&data);
        assert!(html.starts_with(
            "<h2>members</h2><table><thead><tr><th>project_user_id</th><th>ok</th><th>extra</th>"
        ));
        assert!(html.contains("<td>yes</td>"));
        assert!(html.contains("<code>{&quot;a&quot;: null, &quot;b&quot;: 1}</code>"));
        assert!(html.contains("<h2>count</h2><p>2</p>"));
        assert!(html.ends_with("<h2>none</h2><p class=\"empty\">표시할 항목이 없습니다.</p>"));
    }

    #[test]
    fn validators() {
        assert!(is_uuid("00000000-0000-0000-0000-00000000000A"));
        assert!(!is_uuid("00000000-0000-0000-0000-00000000000"));
        assert!(is_hash(&"a".repeat(64)));
    }

    #[test]
    fn port_setting() {
        let env = |v: &str| HashMap::from([("OAOS_COMPANY_CONSOLE_PORT".to_owned(), v.to_owned())]);
        assert_eq!(port(&HashMap::new()), Some(8765));
        assert_eq!(port(&env(" 18765 ")), Some(18765));
        assert_eq!(port(&env("x")), None);
        assert_eq!(port(&env("70000")), None);
    }
}
