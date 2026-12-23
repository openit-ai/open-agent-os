// SPDX-License-Identifier: BUSL-1.1
// Company edition: see LICENSE-COMPANY at the repository root.
//! HTTP plumbing shared by the console services: request facts the Python handlers read and
//! a reply type sent through tiny_http.

use std::io::Read as _;

use tiny_http::{Header, Method, Request, Response};

pub struct Reply {
    pub status: u16,
    pub headers: Vec<(String, String)>,
    pub body: Vec<u8>,
}

impl Reply {
    pub fn new(status: u16, headers: Vec<(String, String)>, body: Vec<u8>) -> Reply {
        Reply {
            status,
            headers,
            body,
        }
    }

    /// `BaseHTTPRequestHandler.send_error` for a method without a `do_<METHOD>` handler.
    pub fn unsupported_method(method: &str) -> Reply {
        let message = format!("Unsupported method ({})", crate::pystr::repr(method));
        let body = format!(
            "<!DOCTYPE HTML>\n<html lang=\"en\">\n    <head>\n        <meta charset=\"utf-8\">\n        \
             <title>Error response</title>\n    </head>\n    <body>\n        <h1>Error response</h1>\n        \
             <p>Error code: 501</p>\n        <p>Message: {}.</p>\n        \
             <p>Error code explanation: 501 - Server does not support this operation.</p>\n    </body>\n</html>\n",
            // html.escape(message, quote=False)
            message
                .replace('&', "&amp;")
                .replace('<', "&lt;")
                .replace('>', "&gt;")
        );
        Reply::new(
            501,
            vec![
                ("Connection".into(), "close".into()),
                ("Content-Type".into(), "text/html;charset=utf-8".into()),
            ],
            if method == "HEAD" {
                Vec::new()
            } else {
                body.into_bytes()
            },
        )
    }
}

/// The request facts a handler uses.
pub struct Incoming {
    pub method: String,
    pub path: String,
    headers: Vec<(String, String)>,
}

impl Incoming {
    pub fn from_request(request: &Request) -> Incoming {
        let method = match request.method() {
            Method::NonStandard(m) => m.as_str().to_owned(),
            m => m.as_str().to_owned(),
        };
        Incoming {
            method,
            path: super::util::request_path(request.url()),
            headers: request
                .headers()
                .iter()
                .map(|h| {
                    (
                        h.field.as_str().as_str().to_owned(),
                        h.value.as_str().to_owned(),
                    )
                })
                .collect(),
        }
    }

    /// `self.headers.get(name)`: the first header with that name, case-insensitive.
    pub fn header(&self, name: &str) -> Option<&str> {
        self.headers
            .iter()
            .find(|(n, _)| n.eq_ignore_ascii_case(name))
            .map(|(_, v)| v.as_str())
    }

    /// `int(self.headers.get("Content-Length", default))` (Python `int()` text rules).
    pub fn content_length(&self, default: &str) -> Option<i64> {
        crate::pystr::int(self.header("Content-Length").unwrap_or(default)).ok()
    }
}

/// Read exactly `length` bytes of the body (or what the client sent before closing).
pub fn read_body(request: &mut Request, length: usize) -> Vec<u8> {
    let mut body = Vec::with_capacity(length);
    let _ = request
        .as_reader()
        .take(u64::try_from(length).unwrap_or(0))
        .read_to_end(&mut body);
    body
}

/// `urllib.parse.parse_qs(text, keep_blank_values=…)` reduced to one value per key: the last
/// (`values[-1]`) or the first (`values[0]`).
pub fn parse_form(body: &[u8], keep_blank: bool, last: bool) -> Vec<(String, String)> {
    let text = String::from_utf8_lossy(body);
    let mut out: Vec<(String, String)> = Vec::new();
    for (key, value) in form_urlencoded::parse(text.as_bytes()) {
        if !keep_blank && value.is_empty() {
            continue;
        }
        match out.iter_mut().find(|(k, _)| *k == key) {
            Some(slot) => {
                if last {
                    slot.1 = value.into_owned();
                }
            }
            None => out.push((key.into_owned(), value.into_owned())),
        }
    }
    out
}

pub fn form_get<'a>(form: &'a [(String, String)], key: &str) -> Option<&'a str> {
    form.iter().find(|(k, _)| k == key).map(|(_, v)| v.as_str())
}

pub fn send(request: Request, reply: Reply, server_name: &str) {
    let mut response = Response::from_data(reply.body).with_status_code(reply.status);
    for (name, value) in &reply.headers {
        if let Ok(header) = Header::from_bytes(name.as_bytes(), value.as_bytes()) {
            response.add_header(header);
        }
    }
    if let Ok(header) = Header::from_bytes(&b"Server"[..], server_name.as_bytes()) {
        response.add_header(header);
    }
    let _ = request.respond(response);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn form_parsing_matches_parse_qs() {
        let body = b"a=1&b=&a=2&c&d=%E2%82%AC+x&&";
        let last = parse_form(body, true, true);
        assert_eq!(form_get(&last, "a"), Some("2"));
        assert_eq!(form_get(&last, "b"), Some(""));
        assert_eq!(form_get(&last, "c"), Some(""));
        assert_eq!(form_get(&last, "d"), Some("€ x"));
        let first = parse_form(body, false, false);
        assert_eq!(form_get(&first, "a"), Some("1"));
        assert_eq!(form_get(&first, "b"), None);
    }

    #[test]
    fn unsupported_method_page() {
        let reply = Reply::unsupported_method("PUT");
        assert_eq!(reply.status, 501);
        let body = String::from_utf8(reply.body).expect("utf-8");
        assert!(body.contains("Message: Unsupported method ('PUT')."));
        assert!(Reply::unsupported_method("HEAD").body.is_empty());
    }
}
