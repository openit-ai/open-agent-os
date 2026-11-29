//! HTTP surface (docs/spec/project-portal.md §2) and the HTML pages.

use std::collections::HashMap;
use std::io::Read as _;

use serde_json::{Value, json};
use tiny_http::{Header, Method, Request, Response};

use crate::portal::{Portal, PortalError};
use crate::store::SCHEMA_VERSION;
use crate::util::{ct_eq, escape, token_urlsafe};

pub const MAX_BODY: usize = 16384;
const MAX_FIELDS: usize = 20;

const STYLE: &str = "body{font-family:system-ui,-apple-system,'Noto Sans KR',sans-serif;max-width:40rem;margin:2rem auto;padding:0 1rem;\
line-height:1.6;color:#1f2933}label{display:block;margin-top:1rem;font-weight:600}input,textarea{width:100%;\
padding:.5rem;font:inherit;box-sizing:border-box}button{margin-top:1.2rem;padding:.6rem 1.4rem;font:inherit}\
.hp{position:absolute;left:-9999px}.note{color:#52606d;font-size:.95rem}.consent label{font-weight:400}\
.consent input{width:auto}";

fn message(kind: &str) -> (&'static str, &'static str) {
    match kind {
        "closed" => (
            "지금은 이용 신청을 받지 않습니다.",
            "Applications are closed at the moment.",
        ),
        "consent" => (
            "개인정보 수집·이용에 동의해야 신청할 수 있습니다.",
            "Please accept the personal data notice.",
        ),
        "invalid" => (
            "입력값을 확인해 주세요(이름·메일·사용 목적은 필수).",
            "Please check the form (name, mail and purpose are required).",
        ),
        "rate" => (
            "신청이 너무 많습니다. 한 시간 뒤 다시 시도해 주세요.",
            "Too many attempts; try again in an hour.",
        ),
        "exists" => (
            "이 메일로 접수된 신청이 이미 처리 중이거나 승인되었습니다.",
            "A request for this mail is already in progress or approved.",
        ),
        "mail" => (
            "확인 메일을 보내지 못했습니다. 잠시 뒤 다시 시도해 주세요.",
            "The verification mail could not be sent; try again later.",
        ),
        "csrf" => (
            "페이지가 만료되었습니다. 신청 화면을 새로 열어 주세요.",
            "The page expired; open the form again.",
        ),
        "expired" => (
            "확인 코드가 만료되었거나 시도 횟수를 넘었습니다. 다시 신청해 주세요.",
            "The code expired or too many attempts; please apply again.",
        ),
        "wrong" => ("확인 코드가 맞지 않습니다.", "The code does not match."),
        "pending" => (
            "신청이 접수되었습니다. 관리자가 승인하면 메일로 알려 드립니다.",
            "Your request was received. You will get a mail once an administrator decides.",
        ),
        "ignored" => ("신청이 접수되었습니다.", "Received."),
        _ => (
            "신청을 찾을 수 없습니다. 처음부터 다시 신청해 주세요.",
            "Request not found; please apply again.",
        ),
    }
}

fn page(title: &str, body: &str) -> Vec<u8> {
    format!(
        "<!doctype html><html lang=\"ko\"><head><meta charset=\"utf-8\">\
         <meta name=\"viewport\" content=\"width=device-width,initial-scale=1\">\
         <title>{}</title><style>{STYLE}</style></head><body>{body}<p class=\"note\"><a href=\"/\">← 포털 / Portal</a></p>\
         </body></html>",
        escape(title)
    )
    .into_bytes()
}

fn message_page(kind: &str) -> Vec<u8> {
    let (korean, english) = message(kind);
    page(
        "OAOS Project",
        &format!(
            "<h1>OAOS Project</h1><p>{}</p><p class=\"note\">{}</p>",
            escape(korean),
            escape(english)
        ),
    )
}

fn alert(error: Option<&str>) -> String {
    error.map_or_else(String::new, |kind| {
        let (korean, english) = message(kind);
        format!(
            "<p><strong>{}</strong><br><span class=\"note\">{}</span></p>",
            escape(korean),
            escape(english)
        )
    })
}

fn apply_form(csrf: &str, error: Option<&str>) -> Vec<u8> {
    page(
        "이용 신청 — OAOS Project",
        &format!(
            r#"<h1>이용 신청 <small class="note">Access request</small></h1>{}
<form method="post" action="/api/portal/apply">
<input type="hidden" name="csrf" value="{}">
<label>이름 / Name<input name="name" maxlength="80" required></label>
<label>메일 / Mail<input name="email" type="email" maxlength="254" required></label>
<label>소속 / Organisation<input name="org" maxlength="120"></label>
<label>사용 목적 / Purpose<textarea name="purpose" rows="4" maxlength="1000" required></textarea></label>
<label class="hp">Website<input name="website" tabindex="-1" autocomplete="off"></label>
<div class="consent"><label><input type="checkbox" name="consent" value="yes" required>
개인정보 수집·이용 동의: 이름·메일·소속·사용 목적을 이용 신청 처리(확인 메일, 관리자 승인, 초대)에만 씁니다.
거절·만료된 신청의 개인정보는 보존 기간이 지나면 지웁니다.
<span class="note">I agree that my name, mail, organisation and purpose are used only to process this request; data of rejected or expired requests is deleted after the retention period.</span></label></div>
<button type="submit">확인 코드 받기 / Send code</button>
</form>"#,
            alert(error),
            escape(csrf)
        ),
    )
}

fn code_form(csrf: &str, request_id: &str, error: Option<&str>) -> Vec<u8> {
    page(
        "확인 코드 — OAOS Project",
        &format!(
            r#"<h1>확인 코드 <small class="note">Verification code</small></h1>{}
<p>입력한 메일로 6자리 코드를 보냈습니다(10분 유효).<br><span class="note">We sent a 6-digit code to your mail (valid for 10 minutes).</span></p>
<form method="post" action="/api/portal/verify">
<input type="hidden" name="csrf" value="{}"><input type="hidden" name="request" value="{}">
<label>코드 / Code<input name="code" inputmode="numeric" pattern="[0-9]{{6}}" maxlength="6" required></label>
<button type="submit">신청하기 / Submit</button>
</form>"#,
            alert(error),
            escape(csrf),
            escape(request_id)
        ),
    )
}

fn header(name: &str, value: &str) -> Header {
    Header::from_bytes(name.as_bytes(), value.as_bytes())
        .expect("static header names and ASCII values are valid")
}

struct Reply {
    status: u16,
    body: Vec<u8>,
    content_type: &'static str,
    cookie: Option<String>,
}

impl Reply {
    fn html(status: u16, body: Vec<u8>) -> Self {
        Self {
            status,
            body,
            content_type: "text/html; charset=utf-8",
            cookie: None,
        }
    }

    fn json(status: u16, value: &Value) -> Self {
        Self {
            status,
            body: value.to_string().into_bytes(),
            content_type: "application/json",
            cookie: None,
        }
    }
}

fn header_value(request: &Request, name: &str) -> Option<String> {
    request
        .headers()
        .iter()
        .find(|h| h.field.as_str().as_str().eq_ignore_ascii_case(name))
        .map(|h| h.value.as_str().to_owned())
}

enum BodyError {
    TooLarge,
    Invalid,
}

fn read_body(request: &mut Request) -> Result<Vec<u8>, BodyError> {
    let declared = header_value(request, "Content-Length")
        .map(|v| v.trim().parse::<usize>().map_err(|_| BodyError::Invalid))
        .transpose()?
        .unwrap_or(0);
    if declared > MAX_BODY {
        return Err(BodyError::TooLarge);
    }
    let mut body = Vec::with_capacity(declared);
    request
        .as_reader()
        .take(declared as u64)
        .read_to_end(&mut body)
        .map_err(|_| BodyError::Invalid)?;
    Ok(body)
}

/// `parse_qs(..., keep_blank_values=True, max_num_fields=20)`, first value per key.
fn parse_form(body: &[u8]) -> Result<HashMap<String, String>, BodyError> {
    let pairs: Vec<(String, String)> = form_urlencoded::parse(body).into_owned().collect();
    if pairs.len() > MAX_FIELDS {
        return Err(BodyError::Invalid);
    }
    let mut form = HashMap::new();
    for (key, value) in pairs {
        form.entry(key).or_insert(value);
    }
    Ok(form)
}

fn csrf_cookie(request: &Request) -> String {
    header_value(request, "Cookie")
        .unwrap_or_default()
        .split(';')
        .filter_map(|part| part.trim().split_once('='))
        .find(|(key, _)| *key == "oaos_portal_csrf")
        .map(|(_, value)| value.to_owned())
        .unwrap_or_default()
}

fn handle(portal: &Portal, request: &mut Request) -> Reply {
    let path = request.url().split('?').next().unwrap_or("").to_owned();
    match request.method() {
        Method::Get => get(portal, &path),
        Method::Post => match post(portal, request, &path) {
            Ok(reply) => reply,
            Err(PortalError::Config(message)) => {
                eprintln!("oaos-portal configuration error: {message}");
                Reply::html(503, message_page("mail"))
            }
            Err(PortalError::Db(error)) => {
                eprintln!("oaos-portal database error: {error}");
                Reply::html(500, message_page("mail"))
            }
        },
        _ => Reply::html(501, message_page("unknown")),
    }
}

fn get(portal: &Portal, path: &str) -> Reply {
    match path {
        "/api/portal/health" => {
            let apply = if portal.out.config.apply_open() {
                "on"
            } else {
                "off"
            };
            Reply::json(
                200,
                &json!({"status": "ok", "schema": SCHEMA_VERSION, "apply": apply}),
            )
        }
        "/apply" | "/apply/" => {
            if !portal.out.config.apply_open() {
                return Reply::html(200, message_page("closed"));
            }
            let token = token_urlsafe(24);
            let mut reply = Reply::html(200, apply_form(&token, None));
            reply.cookie = Some(token);
            reply
        }
        _ => Reply::html(404, message_page("unknown")),
    }
}

fn post(portal: &Portal, request: &mut Request, path: &str) -> Result<Reply, PortalError> {
    let body = match read_body(request) {
        Ok(body) => body,
        Err(BodyError::TooLarge) => return Ok(Reply::html(413, message_page("invalid"))),
        Err(BodyError::Invalid) => return Ok(Reply::html(400, message_page("invalid"))),
    };
    if path == "/api/portal/decide" {
        let Ok(text) = String::from_utf8(body) else {
            return Ok(Reply::html(400, message_page("invalid")));
        };
        let payload: Value = if text.is_empty() {
            json!({})
        } else {
            match serde_json::from_str(&text) {
                Ok(value) => value,
                Err(_) => return Ok(Reply::html(400, message_page("invalid"))),
            }
        };
        let payload = if payload.is_object() {
            payload
        } else {
            json!({})
        };
        let (status, data) = portal.decide(&payload)?;
        return Ok(Reply::json(status, &data));
    }
    let Ok(form) = parse_form(&body) else {
        return Ok(Reply::html(400, message_page("invalid")));
    };
    if path != "/api/portal/apply" && path != "/api/portal/verify" {
        return Ok(Reply::html(404, message_page("unknown")));
    }
    let cookie = csrf_cookie(request);
    let field = form.get("csrf").map_or("", String::as_str);
    if cookie.len() < 20 || !ct_eq(&cookie, field) {
        return Ok(Reply::html(403, message_page("csrf")));
    }
    let csrf = field.to_owned();
    if path == "/api/portal/apply" {
        let ip = header_value(request, "X-Real-IP")
            .filter(|v| !v.is_empty())
            .unwrap_or_else(|| {
                request
                    .remote_addr()
                    .map(|a| a.ip().to_string())
                    .unwrap_or_default()
            });
        let (result, request_id) = portal.apply(&form, &ip)?;
        return Ok(match (result, request_id) {
            ("code", Some(id)) => Reply::html(200, code_form(&csrf, &id, None)),
            ("rate", _) => Reply::html(429, message_page("rate")),
            ("closed" | "ignored" | "exists" | "mail", _) => Reply::html(200, message_page(result)),
            (other, _) => Reply::html(400, apply_form(&csrf, Some(other))),
        });
    }
    let request_id = form.get("request").cloned().unwrap_or_default();
    let code = form
        .get("code")
        .map_or("", String::as_str)
        .trim()
        .to_owned();
    Ok(match portal.verify(&request_id, &code)? {
        "wrong" => Reply::html(400, code_form(&csrf, &request_id, Some("wrong"))),
        other => Reply::html(200, message_page(other)),
    })
}

/// Serves one request; the log line carries the method and path only (P-16).
pub fn serve(portal: &Portal, mut request: Request) {
    let path = request.url().split('?').next().unwrap_or("").to_owned();
    eprintln!("oaos-portal {} {path}", request.method());
    let reply = handle(portal, &mut request);
    let mut response = Response::from_data(reply.body)
        .with_status_code(reply.status)
        .with_header(header("Content-Type", reply.content_type))
        .with_header(header("Cache-Control", "no-store"))
        .with_header(header("X-Content-Type-Options", "nosniff"))
        .with_header(header("X-Frame-Options", "DENY"))
        .with_header(header("Referrer-Policy", "no-referrer"))
        .with_header(header(
            "Content-Security-Policy",
            "default-src 'none'; style-src 'unsafe-inline'; form-action 'self'; base-uri 'none'",
        ))
        .with_header(header("Server", "oaos-portal"));
    if let Some(cookie) = reply.cookie {
        response = response.with_header(header(
            "Set-Cookie",
            &format!(
                "oaos_portal_csrf={cookie}; Path=/; Secure; HttpOnly; SameSite=Strict; Max-Age=3600"
            ),
        ));
    }
    if let Err(error) = request.respond(response) {
        eprintln!("oaos-portal response error: {}", error.kind());
    }
}
