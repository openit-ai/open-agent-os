//! Outbound checks that use a secret (docs/spec/oaos-cli.md C-70..C-73): Telegram `getMe` and
//! IMAP/SMTP logins. The secret arrives on standard input only — never in argv, the
//! environment or output — and results are short fixed phrases.
//!
//! Plain (unencrypted) connections exist for the smoke tests' local servers and are refused
//! unless `OAOS_TEST_MODE=1`.

use std::io::{BufRead as _, BufReader, Read, Write};
use std::net::{TcpStream, ToSocketAddrs as _};
use std::sync::Arc;
use std::time::Duration;

/// Result of a probe. `Display` gives the phrase the Shell callers print.
#[derive(Debug, PartialEq, Eq)]
pub enum Outcome {
    Ok(&'static str),
    Rejected(String),
    Network,
}

impl Outcome {
    pub fn exit_code(&self) -> i32 {
        match self {
            Outcome::Ok(_) => 0,
            Outcome::Rejected(_) => 1,
            Outcome::Network => 3,
        }
    }
    pub fn phrase(&self) -> String {
        match self {
            Outcome::Ok(p) => (*p).to_owned(),
            Outcome::Rejected(r) => r.clone(),
            Outcome::Network => "network error".into(),
        }
    }
}

trait Stream: Read + Write {}
impl<T: Read + Write> Stream for T {}

fn connect(host: &str, port: u16, timeout: Duration) -> std::io::Result<TcpStream> {
    let mut last = std::io::Error::other("no address");
    for addr in (host, port).to_socket_addrs()? {
        match TcpStream::connect_timeout(&addr, timeout) {
            Ok(s) => {
                s.set_read_timeout(Some(timeout))?;
                s.set_write_timeout(Some(timeout))?;
                return Ok(s);
            }
            Err(e) => last = e,
        }
    }
    Err(last)
}

fn tls_config() -> Result<Arc<rustls::ClientConfig>, String> {
    let mut roots = rustls::RootCertStore::empty();
    let found = rustls_native_certs::load_native_certs();
    for cert in found.certs {
        let _ = roots.add(cert);
    }
    if roots.is_empty() {
        return Err("no system CA certificates".into());
    }
    let provider = Arc::new(rustls::crypto::ring::default_provider());
    rustls::ClientConfig::builder_with_provider(provider)
        .with_safe_default_protocol_versions()
        .map(|b| Arc::new(b.with_root_certificates(roots).with_no_client_auth()))
        .map_err(|e| e.to_string())
}

fn tls(host: &str, tcp: TcpStream) -> Result<Box<dyn Stream>, String> {
    let name =
        rustls::pki_types::ServerName::try_from(host.to_owned()).map_err(|e| e.to_string())?;
    let conn = rustls::ClientConnection::new(tls_config()?, name).map_err(|e| e.to_string())?;
    Ok(Box::new(rustls::StreamOwned::new(conn, tcp)))
}

/// Telegram `getMe` (C-70). `base` is `https://api.telegram.org`, or a plain
/// `http://127.0.0.1:PORT` in test mode. Never puts the token in argv or output.
pub fn telegram(token: &str, base: &str, test_mode: bool, timeout: Duration) -> Outcome {
    let (plain, rest) = if let Some(r) = base.strip_prefix("https://") {
        (false, r)
    } else if let Some(r) = base.strip_prefix("http://") {
        if !test_mode {
            return Outcome::Rejected("plain HTTP is only for test mode".into());
        }
        (true, r)
    } else {
        return Outcome::Rejected("API base must be https".into());
    };
    let authority = rest.trim_end_matches('/');
    let (host, port) = match authority.rsplit_once(':') {
        Some((h, p)) => match p.parse() {
            Ok(p) => (h.to_owned(), p),
            Err(_) => return Outcome::Rejected("bad API port".into()),
        },
        None => (authority.to_owned(), if plain { 80 } else { 443 }),
    };
    let Ok(tcp) = connect(&host, port, timeout) else {
        return Outcome::Network;
    };
    let mut stream: Box<dyn Stream> = if plain {
        Box::new(tcp)
    } else {
        match tls(&host, tcp) {
            Ok(s) => s,
            Err(_) => return Outcome::Network,
        }
    };
    let request = format!(
        "GET /bot{token}/getMe HTTP/1.1\r\nHost: {host}\r\nUser-Agent: oaos\r\nConnection: close\r\n\r\n"
    );
    if stream.write_all(request.as_bytes()).is_err() {
        return Outcome::Network;
    }
    let mut response = Vec::new();
    if stream.take(64 * 1024).read_to_end(&mut response).is_err() && response.is_empty() {
        return Outcome::Network;
    }
    let text = String::from_utf8_lossy(&response);
    let body = text.split_once("\r\n\r\n").map_or("", |(_, b)| b);
    let compact: String = body.chars().filter(|c| !c.is_whitespace()).collect();
    if compact.contains("\"ok\":true") {
        return Outcome::Ok("valid");
    }
    if let Some(i) = compact.find("\"error_code\":") {
        let code: String = compact[i + 13..]
            .chars()
            .take_while(char::is_ascii_digit)
            .collect();
        if !code.is_empty() {
            return Outcome::Rejected(format!("HTTP {code}"));
        }
    }
    if text.is_empty() {
        Outcome::Network
    } else {
        Outcome::Rejected("rejected".into())
    }
}

/// IMAP quoted string (RFC 3501): backslash and double quote are escaped.
fn imap_quote(value: &str) -> Option<String> {
    if value.contains(['\r', '\n']) {
        return None;
    }
    Some(format!(
        "\"{}\"",
        value.replace('\\', "\\\\").replace('"', "\\\"")
    ))
}

/// IMAP login (993, TLS; plain only in test mode) (C-73).
pub fn imap(
    login: &str,
    password: &str,
    host: &str,
    port: u16,
    plain: bool,
    timeout: Duration,
) -> Outcome {
    let (Some(user), Some(pass)) = (imap_quote(login), imap_quote(password)) else {
        return Outcome::Rejected("login rejected".into());
    };
    let Ok(tcp) = connect(host, port, timeout) else {
        return Outcome::Network;
    };
    let stream: Box<dyn Stream> = if plain {
        Box::new(tcp)
    } else {
        match tls(host, tcp) {
            Ok(s) => s,
            Err(_) => return Outcome::Network,
        }
    };
    let mut reader = BufReader::new(stream);
    let mut line = String::new();
    if reader.read_line(&mut line).is_err() || !line.starts_with("* OK") {
        return Outcome::Network;
    }
    let command = format!("a1 LOGIN {user} {pass}\r\n");
    if reader.get_mut().write_all(command.as_bytes()).is_err() {
        return Outcome::Network;
    }
    loop {
        line.clear();
        match reader.read_line(&mut line) {
            Ok(0) | Err(_) => return Outcome::Network,
            Ok(_) if line.starts_with("a1 OK") => break,
            Ok(_) if line.starts_with("a1 ") => return Outcome::Rejected("login rejected".into()),
            Ok(_) => {}
        }
    }
    let _ = reader.get_mut().write_all(b"a2 LOGOUT\r\n");
    Outcome::Ok("login succeeded")
}

/// SMTP login (587, STARTTLS; plain only in test mode) via lettre, which authenticates in
/// `test_connection` (C-73).
pub fn smtp(
    login: &str,
    password: &str,
    host: &str,
    port: u16,
    plain: bool,
    timeout: Duration,
) -> Outcome {
    use lettre::transport::smtp::authentication::Credentials;
    use lettre::transport::smtp::client::{Tls, TlsParameters};
    let tls = if plain {
        Tls::None
    } else {
        match TlsParameters::new(host.to_owned()) {
            Ok(p) => Tls::Required(p),
            Err(_) => return Outcome::Network,
        }
    };
    let transport = lettre::SmtpTransport::builder_dangerous(host)
        .port(port)
        .tls(tls)
        .timeout(Some(timeout))
        .credentials(Credentials::new(login.to_owned(), password.to_owned()))
        .build();
    match transport.test_connection() {
        Ok(true) => Outcome::Ok("login succeeded"),
        Ok(false) => Outcome::Network,
        Err(e) if e.is_permanent() => Outcome::Rejected("login rejected".into()),
        Err(_) => Outcome::Network,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::net::TcpListener;
    use std::thread;

    fn serve(reply: impl Fn(&mut TcpStream) + Send + 'static) -> u16 {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap_or_else(|_| unreachable!());
        let port = listener.local_addr().map(|a| a.port()).unwrap_or(0);
        thread::spawn(move || {
            if let Ok((mut s, _)) = listener.accept() {
                reply(&mut s);
            }
        });
        port
    }

    fn http(body: &'static str) -> u16 {
        serve(move |s| {
            let mut buf = [0_u8; 1024];
            let _ = s.read(&mut buf);
            let _ = write!(
                s,
                "HTTP/1.1 200 OK\r\nContent-Length: {}\r\n\r\n{body}",
                body.len()
            );
        })
    }

    const T: Duration = Duration::from_secs(5);

    #[test]
    fn telegram_outcomes() {
        let ok = http(r#"{"ok": true, "result": {"is_bot": true}}"#);
        assert_eq!(
            telegram("1:x", &format!("http://127.0.0.1:{ok}"), true, T),
            Outcome::Ok("valid")
        );
        let bad = http(r#"{"ok":false,"error_code":401}"#);
        assert_eq!(
            telegram("1:x", &format!("http://127.0.0.1:{bad}"), true, T).phrase(),
            "HTTP 401"
        );
        assert!(
            matches!(
                telegram("1:x", "http://127.0.0.1:1", false, T),
                Outcome::Rejected(_)
            ),
            "plain outside test mode"
        );
        assert_eq!(telegram("1:x", "ftp://x", true, T).exit_code(), 1);
    }

    fn imap_server(accept: bool) -> u16 {
        serve(move |s| {
            let _ = s.write_all(b"* OK ready\r\n");
            let mut r = BufReader::new(s.try_clone().unwrap_or_else(|_| unreachable!()));
            let mut line = String::new();
            let _ = r.read_line(&mut line);
            let ok = accept && line == "a1 LOGIN \"me@x.org\" \"p\\\"w\"\r\n";
            let _ = s.write_all(if ok {
                b"a1 OK done\r\n"
            } else {
                b"a1 NO bad\r\n"
            });
        })
    }

    #[test]
    fn imap_outcomes() {
        assert_eq!(
            imap("me@x.org", "p\"w", "127.0.0.1", imap_server(true), true, T),
            Outcome::Ok("login succeeded")
        );
        assert_eq!(
            imap("me@x.org", "p\"w", "127.0.0.1", imap_server(false), true, T).phrase(),
            "login rejected"
        );
        assert_eq!(
            imap("me@x.org", "a\nb", "127.0.0.1", 1, true, T).exit_code(),
            1
        );
        assert_eq!(
            imap("me@x.org", "p", "127.0.0.1", 1, true, T),
            Outcome::Network
        );
    }
}
