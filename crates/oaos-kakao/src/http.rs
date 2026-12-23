//! A minimal HTTP/1.1 server for the loopback relay.
//!
//! Only what the relay's clients use: GET and POST with `Content-Length`, keep-alive, JSON answers.
//! The socket is owned here so every answer leaves in a single segment with `TCP_NODELAY`: a
//! keep-alive client otherwise waits ~40 ms per small answer (Nagle against delayed ACK).

use std::io::{BufRead, BufReader, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

/// How long an idle keep-alive connection is kept.
const IDLE: Duration = Duration::from_secs(75);
/// Time allowed to send the rest of a request once it has started.
const REQUEST: Duration = Duration::from_secs(10);
const MAX_HEAD: usize = 32 * 1024;
/// Most bytes of a refused oversized body that are read and thrown away.
const DISCARD_MAX: u64 = 32 * 1024 * 1024;

pub struct Request {
    pub method: String,
    /// Path with query string, as sent.
    pub target: String,
    headers: Vec<(String, String)>,
    pub body: Vec<u8>,
}

impl Request {
    pub fn header(&self, name: &str) -> Option<&str> {
        self.headers
            .iter()
            .find(|(n, _)| n.eq_ignore_ascii_case(name))
            .map(|(_, v)| v.as_str())
    }
}

pub struct Limits {
    /// Connections served at once; more are answered `503` and closed.
    pub connections: usize,
    /// Largest accepted request body in bytes.
    pub body: u64,
    /// Whether a connection may carry more than one request. Off, every answer says
    /// `Connection: close`, which is what the original Python server did.
    pub keep_alive: bool,
}

/// What `handler` returns: status code and JSON text.
pub type Answer = (u16, String);

enum Head {
    Request(Request, u64, bool),
    /// The peer closed or timed out before sending a request.
    Closed,
    /// Not a request this server understands; answer 400 and close.
    Malformed,
}

/// Serves connections until the listener fails. `handler` runs on the connection's thread and may
/// block (long-poll).
pub fn serve(
    listener: &TcpListener,
    limits: &Limits,
    handler: Arc<dyn Fn(&Request) -> Answer + Send + Sync>,
) {
    let active = Arc::new(AtomicUsize::new(0));
    for stream in listener.incoming() {
        let Ok(mut stream) = stream else {
            continue;
        };
        if active.fetch_add(1, Ordering::SeqCst) >= limits.connections {
            active.fetch_sub(1, Ordering::SeqCst);
            let _ = write_answer(&mut stream, 503, "{\"error\":\"busy\"}", false);
            continue;
        }
        let (handler, counter, max_body, reuse) = (
            Arc::clone(&handler),
            Arc::clone(&active),
            limits.body,
            limits.keep_alive,
        );
        let spawned = std::thread::Builder::new()
            .stack_size(256 * 1024)
            .spawn(move || {
                connection(stream, max_body, reuse, handler.as_ref());
                counter.fetch_sub(1, Ordering::SeqCst);
            });
        if spawned.is_err() {
            active.fetch_sub(1, Ordering::SeqCst);
        }
    }
}

fn connection(
    stream: TcpStream,
    max_body: u64,
    reuse: bool,
    handler: &(dyn Fn(&Request) -> Answer + Send + Sync),
) {
    let _ = stream.set_nodelay(true);
    let Ok(mut writer) = stream.try_clone() else {
        return;
    };
    let mut reader = BufReader::new(stream);
    loop {
        let _ = reader.get_ref().set_read_timeout(Some(IDLE));
        let (mut request, length, keep_alive) = match read_head(&mut reader) {
            Head::Request(request, length, keep_alive) => (request, length, keep_alive && reuse),
            Head::Closed => return,
            Head::Malformed => {
                let _ = write_answer(&mut writer, 400, "{\"error\":\"invalid request\"}", false);
                return;
            }
        };
        if length > max_body {
            // Take the oversized body off the wire before refusing it. Closing with unread data
            // resets the connection, and the sender then sees a transport error (which the phone
            // app retries forever) instead of the 400 (which it drops).
            if request.header("Expect").is_none() {
                let _ = std::io::copy(
                    &mut reader.by_ref().take(length.min(DISCARD_MAX)),
                    &mut std::io::sink(),
                );
            }
            let _ = write_answer(&mut writer, 400, "{\"error\":\"invalid request\"}", false);
            return;
        }
        if length > 0 {
            if request
                .header("Expect")
                .is_some_and(|v| v.eq_ignore_ascii_case("100-continue"))
                && writer.write_all(b"HTTP/1.1 100 Continue\r\n\r\n").is_err()
            {
                return;
            }
            let Ok(size) = usize::try_from(length) else {
                return;
            };
            request.body = vec![0; size];
            if reader.read_exact(&mut request.body).is_err() {
                return;
            }
        }
        let (code, body) = handler(&request);
        if write_answer(&mut writer, code, &body, keep_alive).is_err() || !keep_alive {
            return;
        }
    }
}

fn read_head(reader: &mut BufReader<TcpStream>) -> Head {
    let mut line = String::new();
    let mut total = 0;
    // Tolerate a stray blank line between requests.
    loop {
        line.clear();
        match reader.by_ref().take(MAX_HEAD as u64).read_line(&mut line) {
            Ok(0) | Err(_) => return Head::Closed,
            Ok(n) => total += n,
        }
        if !line.trim_end().is_empty() {
            break;
        }
        if total >= MAX_HEAD {
            return Head::Malformed;
        }
    }
    let _ = reader.get_ref().set_read_timeout(Some(REQUEST));
    let mut parts = line.split_whitespace();
    let (Some(method), Some(target), Some(version)) = (parts.next(), parts.next(), parts.next())
    else {
        return Head::Malformed;
    };
    if !version.starts_with("HTTP/1.") || !target.starts_with('/') {
        return Head::Malformed;
    }
    let mut keep_alive = version != "HTTP/1.0";
    let (method, target) = (method.to_string(), target.to_string());
    let mut headers = Vec::new();
    loop {
        line.clear();
        match reader
            .by_ref()
            .take((MAX_HEAD - total.min(MAX_HEAD)) as u64 + 2)
            .read_line(&mut line)
        {
            Ok(0) | Err(_) => return Head::Malformed,
            Ok(n) => total += n,
        }
        if total > MAX_HEAD {
            return Head::Malformed;
        }
        let trimmed = line.trim_end_matches(['\r', '\n']);
        if trimmed.is_empty() {
            break;
        }
        let Some((name, value)) = trimmed.split_once(':') else {
            return Head::Malformed;
        };
        headers.push((name.trim().to_string(), value.trim().to_string()));
    }
    let request = Request {
        method,
        target,
        headers,
        body: Vec::new(),
    };
    if let Some(connection) = request.header("Connection") {
        if connection.eq_ignore_ascii_case("close") {
            keep_alive = false;
        } else if connection.eq_ignore_ascii_case("keep-alive") {
            keep_alive = true;
        }
    }
    if request.header("Transfer-Encoding").is_some() {
        return Head::Malformed;
    }
    let length = match request.header("Content-Length") {
        None => 0,
        Some(value) => match value.parse::<u64>() {
            Ok(n) => n,
            Err(_) => return Head::Malformed,
        },
    };
    Head::Request(request, length, keep_alive)
}

fn reason(code: u16) -> &'static str {
    match code {
        200 => "OK",
        400 => "Bad Request",
        401 => "Unauthorized",
        403 => "Forbidden",
        404 => "Not Found",
        409 => "Conflict",
        501 => "Not Implemented",
        503 => "Service Unavailable",
        _ => "Status",
    }
}

/// Head and body in one write: one segment for small answers.
fn write_answer(
    stream: &mut TcpStream,
    code: u16,
    body: &str,
    keep_alive: bool,
) -> std::io::Result<()> {
    let mut out = format!(
        "HTTP/1.1 {code} {}\r\nContent-Type: application/json; charset=utf-8\r\nContent-Length: {}\r\nCache-Control: no-store\r\nConnection: {}\r\n\r\n",
        reason(code),
        body.len(),
        if keep_alive { "keep-alive" } else { "close" }
    )
    .into_bytes();
    out.extend_from_slice(body.as_bytes());
    stream.write_all(&out)?;
    stream.flush()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn start(connections: usize) -> std::net::SocketAddr {
        let listener = TcpListener::bind("127.0.0.1:0").expect("bind");
        let address = listener.local_addr().expect("address");
        std::thread::spawn(move || {
            let handler: Arc<dyn Fn(&Request) -> Answer + Send + Sync> =
                Arc::new(|request: &Request| {
                    if request.target == "/slow" {
                        std::thread::sleep(Duration::from_millis(400));
                    }
                    (
                        200,
                        format!(
                            "{{\"method\":\"{}\",\"target\":\"{}\",\"body\":{},\"auth\":\"{}\"}}",
                            request.method,
                            request.target,
                            request.body.len(),
                            request.header("authorization").unwrap_or("")
                        ),
                    )
                });
            serve(
                &listener,
                &Limits {
                    connections,
                    body: 100,
                    keep_alive: true,
                },
                handler,
            );
        });
        address
    }

    fn exchange(stream: &mut TcpStream, request: &str) -> String {
        stream.write_all(request.as_bytes()).expect("write");
        let mut reader = BufReader::new(stream.try_clone().expect("clone"));
        let mut head = String::new();
        let mut length = 0;
        loop {
            let mut line = String::new();
            if reader.read_line(&mut line).expect("read") == 0 || line == "\r\n" {
                break;
            }
            if let Some(value) = line.to_ascii_lowercase().strip_prefix("content-length:") {
                length = value.trim().parse().expect("length");
            }
            head.push_str(&line);
        }
        let mut body = vec![0; length];
        reader.read_exact(&mut body).expect("body");
        format!("{head}\n{}", String::from_utf8_lossy(&body))
    }

    #[test]
    fn keep_alive_serves_several_requests_on_one_connection() {
        let mut stream = TcpStream::connect(start(4)).expect("connect");
        let first = exchange(
            &mut stream,
            "GET /a?x=1 HTTP/1.1\r\nHost: x\r\nAuthorization: Bearer k\r\n\r\n",
        );
        assert!(first.starts_with("HTTP/1.1 200 OK\r\n"), "{first}");
        assert!(
            first.contains("Connection: keep-alive\r\n")
                && first.contains("Cache-Control: no-store\r\n")
        );
        assert!(first.ends_with(
            "{\"method\":\"GET\",\"target\":\"/a?x=1\",\"body\":0,\"auth\":\"Bearer k\"}"
        ));
        let second = exchange(
            &mut stream,
            "POST /b HTTP/1.1\r\ncontent-length: 5\r\n\r\nhello",
        );
        assert!(
            second.ends_with("{\"method\":\"POST\",\"target\":\"/b\",\"body\":5,\"auth\":\"\"}"),
            "{second}"
        );
    }

    #[test]
    fn close_is_honoured_and_http_1_0_closes() {
        for request in [
            "GET / HTTP/1.1\r\nConnection: close\r\n\r\n",
            "GET / HTTP/1.0\r\n\r\n",
        ] {
            let mut stream = TcpStream::connect(start(4)).expect("connect");
            let answer = exchange(&mut stream, request);
            assert!(answer.contains("Connection: close\r\n"), "{answer}");
            let mut rest = Vec::new();
            assert_eq!(stream.read_to_end(&mut rest).expect("eof"), 0);
        }
    }

    #[test]
    fn oversized_chunked_and_garbage_requests_are_refused() {
        for request in [
            &format!(
                "POST / HTTP/1.1\r\nContent-Length: 101\r\n\r\n{}",
                "x".repeat(101)
            ),
            "POST / HTTP/1.1\r\nTransfer-Encoding: chunked\r\n\r\n",
            "POST / HTTP/1.1\r\nContent-Length: abc\r\n\r\n",
            "NONSENSE\r\n\r\n",
            "GET http://example.test/ HTTP/1.1\r\n\r\n",
            "GET / SPDY/3\r\n\r\n",
        ] {
            let mut stream = TcpStream::connect(start(4)).expect("connect");
            let answer = exchange(&mut stream, request);
            assert!(
                answer.starts_with("HTTP/1.1 400 Bad Request\r\n"),
                "{request:?} -> {answer}"
            );
            assert!(answer.contains("Connection: close\r\n"));
        }
    }

    #[test]
    fn oversized_body_is_drained_so_the_sender_sees_the_answer() {
        for _ in 0..20 {
            let mut stream = TcpStream::connect(start(4)).expect("connect");
            let body = vec![b'x'; 300_000];
            let head = format!("POST / HTTP/1.1\r\nContent-Length: {}\r\n\r\n", body.len());
            stream.write_all(head.as_bytes()).expect("head");
            stream.write_all(&body).expect("the whole body is accepted");
            let mut answer = String::new();
            stream
                .read_to_string(&mut answer)
                .expect("answer, not a reset");
            assert!(
                answer.starts_with("HTTP/1.1 400 Bad Request\r\n"),
                "{answer}"
            );
        }
    }

    #[test]
    fn expect_continue_is_answered_before_the_body() {
        let mut stream = TcpStream::connect(start(4)).expect("connect");
        stream
            .write_all(b"POST / HTTP/1.1\r\nContent-Length: 3\r\nExpect: 100-continue\r\n\r\n")
            .expect("write");
        let mut interim = [0u8; 25];
        stream.read_exact(&mut interim).expect("interim");
        assert_eq!(&interim, b"HTTP/1.1 100 Continue\r\n\r\n");
        let answer = exchange(&mut stream, "abc");
        assert!(answer.contains("\"body\":3"), "{answer}");
    }

    #[test]
    fn connections_beyond_the_limit_get_503() {
        let address = start(1);
        let mut busy = TcpStream::connect(address).expect("connect");
        busy.write_all(b"GET /slow HTTP/1.1\r\n\r\n")
            .expect("write");
        std::thread::sleep(Duration::from_millis(100));
        let mut refused = TcpStream::connect(address).expect("connect");
        let mut answer = String::new();
        refused.read_to_string(&mut answer).expect("read");
        assert!(
            answer.starts_with("HTTP/1.1 503 Service Unavailable\r\n"),
            "{answer}"
        );
        assert!(exchange(&mut busy, "").starts_with("HTTP/1.1 200 OK"));
    }
}
