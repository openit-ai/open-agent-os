// SPDX-License-Identifier: BUSL-1.1
// Company edition: see LICENSE-COMPANY at the repository root.
//! Database access of the console services (docs/spec/company-service.md §3).
//!
//! The Python services pipe a script to `psql -X -q -A -t -v ON_ERROR_STOP=1` for every call:
//! one connection per call, `\set` variables expanded as `:'name'` literals, statements sent
//! one by one through the simple-query protocol, and a 10-second limit. This module does the
//! same with a native client: the same libpq environment (`PGHOST`, `PGHOSTADDR`, `PGPORT`,
//! `PGDATABASE`, `PGUSER`, `PGPASSWORD`, `PGPASSFILE`/`~/.pgpass`, `PGOPTIONS`,
//! `PGCONNECT_TIMEOUT`, `PGAPPNAME`, `PGSSLMODE` disable/allow/prefer), the same SQL text
//! after `PQescapeLiteral` expansion, one connection per call, and a cancel request when the
//! 10-second limit passes. Errors never carry server text (it may echo values).

use std::collections::HashMap;
use std::fs;
use std::net::IpAddr;
use std::os::unix::fs::MetadataExt as _;
use std::sync::mpsc;
use std::time::Duration;

use postgres::config::SslMode;
use postgres::{Client, Config, NoTls, SimpleQueryMessage};

/// One call's total limit (Python `subprocess.run(..., timeout=10)`).
pub const CALL_TIMEOUT: Duration = Duration::from_secs(10);
/// libpq's compiled-in socket directory on Debian/Ubuntu.
const DEFAULT_SOCKET_DIR: &str = "/var/run/postgresql";

/// libpq settings this service does not implement. A unit whose environment sets one of them
/// keeps the Python service (`company_service_bin`, editions/company/lib/company.sh) and
/// `oaos-company serve` refuses to start (exit 3) instead of connecting differently.
pub const UNSUPPORTED: &[&str] = &[
    "PGSERVICE",
    "PGSERVICEFILE",
    "PGREQUIRESSL",
    "PGSSLCERT",
    "PGSSLKEY",
    "PGSSLROOTCERT",
    "PGSSLCRL",
    "PGSSLCRLDIR",
    "PGSSLSNI",
    "PGSSLNEGOTIATION",
    "PGSSLCERTMODE",
    "PGSSLMINPROTOCOLVERSION",
    "PGSSLMAXPROTOCOLVERSION",
    "PGGSSENCMODE",
    "PGGSSLIB",
    "PGKRBSRVNAME",
    "PGGSSDELEGATION",
    "PGTARGETSESSIONATTRS",
    "PGLOADBALANCEHOSTS",
    "PGCHANNELBINDING",
    "PGREQUIREAUTH",
    "PGREQUIREPEER",
];

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DbError;

/// A row as psql prints it: one text value per column, NULL as `None`.
pub type Row = Vec<Option<String>>;

#[derive(Clone)]
pub struct Db {
    /// `Err` when a variable has a value psql would also fail to use (bad port, …): every
    /// call then fails like the Python call, while health keeps answering.
    config: Result<Config, DbError>,
}

fn non_empty<'a>(env: &'a HashMap<String, String>, name: &str) -> Option<&'a str> {
    env.get(name).map(String::as_str).filter(|v| !v.is_empty())
}

/// Names from [`UNSUPPORTED`] (and a `PGSSLMODE` other than disable/allow/prefer) that are set.
pub fn unsupported(env: &HashMap<String, String>) -> Vec<String> {
    let mut names: Vec<String> = UNSUPPORTED
        .iter()
        .filter(|name| non_empty(env, name).is_some())
        .map(|name| (*name).to_owned())
        .collect();
    if let Some(mode) = non_empty(env, "PGSSLMODE")
        && !matches!(mode, "disable" | "allow" | "prefer")
    {
        names.push("PGSSLMODE".to_owned());
    }
    if non_empty(env, "PGHOST").is_some_and(|h| h.contains(','))
        || non_empty(env, "PGHOSTADDR").is_some_and(|h| h.contains(','))
        || non_empty(env, "PGPORT").is_some_and(|p| p.contains(','))
    {
        names.push("PGHOST/PGHOSTADDR/PGPORT list".to_owned());
    }
    names
}

fn os_user(env: &HashMap<String, String>) -> Option<String> {
    let uid = rustix::process::getuid().as_raw().to_string();
    if let Ok(passwd) = fs::read_to_string("/etc/passwd") {
        for line in passwd.lines() {
            let fields: Vec<&str> = line.split(':').collect();
            if fields.len() >= 7 && fields[2] == uid {
                return Some(fields[0].to_owned());
            }
        }
    }
    non_empty(env, "USER")
        .or_else(|| non_empty(env, "LOGNAME"))
        .map(str::to_owned)
}

fn home(env: &HashMap<String, String>) -> Option<String> {
    if let Some(home) = non_empty(env, "HOME") {
        return Some(home.to_owned());
    }
    let uid = rustix::process::getuid().as_raw().to_string();
    let passwd = fs::read_to_string("/etc/passwd").ok()?;
    passwd.lines().find_map(|line| {
        let fields: Vec<&str> = line.split(':').collect();
        (fields.len() >= 7 && fields[2] == uid).then(|| fields[5].to_owned())
    })
}

/// One `.pgpass` field: `*` matches anything; `\` escapes the next character.
fn pgpass_fields(line: &str) -> Vec<String> {
    let mut fields = vec![String::new()];
    let mut chars = line.chars();
    while let Some(c) = chars.next() {
        match c {
            '\\' => {
                if let Some(next) = chars.next()
                    && let Some(last) = fields.last_mut()
                {
                    last.push(next);
                }
            }
            ':' if fields.len() < 5 => fields.push(String::new()),
            c => {
                if let Some(last) = fields.last_mut() {
                    last.push(c);
                }
            }
        }
    }
    fields
}

/// libpq `passwordFromFile`: the first line whose host, port, database and user match.
/// A file with group or world access is ignored, as libpq does (with a warning there).
pub fn pgpass_password(
    path: &str,
    host: &str,
    port: &str,
    database: &str,
    user: &str,
) -> Option<String> {
    let meta = fs::metadata(path).ok()?;
    if !meta.is_file() || meta.mode() & 0o077 != 0 {
        return None;
    }
    let text = fs::read_to_string(path).ok()?;
    let host = if host.is_empty() || (host.starts_with('/') && host == DEFAULT_SOCKET_DIR) {
        "localhost"
    } else {
        host
    };
    for raw in text.lines() {
        let line = raw.trim_end_matches('\r');
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let fields = pgpass_fields(line);
        if fields.len() != 5 {
            continue;
        }
        let matches = |pattern: &str, value: &str| pattern == "*" || pattern == value;
        if matches(&fields[0], host)
            && matches(&fields[1], port)
            && matches(&fields[2], database)
            && matches(&fields[3], user)
        {
            return Some(fields[4].clone());
        }
    }
    None
}

impl Db {
    pub fn from_env(env: &HashMap<String, String>) -> Db {
        Db {
            config: Self::config(env),
        }
    }

    fn config(env: &HashMap<String, String>) -> Result<Config, DbError> {
        let mut config = Config::new();
        let user = match non_empty(env, "PGUSER") {
            Some(user) => user.to_owned(),
            None => os_user(env).ok_or(DbError)?,
        };
        let database = non_empty(env, "PGDATABASE").unwrap_or(&user).to_owned();
        let port_text = non_empty(env, "PGPORT").unwrap_or("5432").to_owned();
        let port: u16 = port_text.trim().parse().map_err(|_| DbError)?;
        let hostaddr = match non_empty(env, "PGHOSTADDR") {
            Some(addr) => Some(addr.parse::<IpAddr>().map_err(|_| DbError)?),
            None => None,
        };
        let host = match (non_empty(env, "PGHOST"), hostaddr) {
            (Some(host), _) => host.to_owned(),
            (None, Some(addr)) => addr.to_string(),
            (None, None) => DEFAULT_SOCKET_DIR.to_owned(),
        };
        if host.starts_with('/') {
            config.host_path(&host);
        } else {
            config.host(&host);
        }
        if let Some(addr) = hostaddr {
            config.hostaddr(addr);
        }
        config.port(port).user(&user).dbname(&database);
        // psql's fallback_application_name; PGAPPNAME overrides it.
        config.application_name(non_empty(env, "PGAPPNAME").unwrap_or("psql"));
        if let Some(options) = non_empty(env, "PGOPTIONS") {
            config.options(options);
        }
        let password = match env.get("PGPASSWORD") {
            Some(password) => Some(password.clone()),
            None => {
                let file = match non_empty(env, "PGPASSFILE") {
                    Some(file) => Some(file.to_owned()),
                    None => home(env).map(|h| format!("{}/.pgpass", h.trim_end_matches('/'))),
                };
                let pw_host = non_empty(env, "PGHOST")
                    .or_else(|| non_empty(env, "PGHOSTADDR"))
                    .unwrap_or("");
                file.and_then(|f| pgpass_password(&f, pw_host, &port_text, &database, &user))
            }
        };
        if let Some(password) = password {
            config.password(password);
        }
        // libpq: 0/negative or unset waits forever, 1 means 2 seconds. The whole call is
        // limited to 10 seconds anyway.
        let connect = non_empty(env, "PGCONNECT_TIMEOUT")
            .and_then(|v| crate::pystr::int(v).ok())
            .filter(|v| *v > 0)
            .map_or(CALL_TIMEOUT, |v| {
                Duration::from_secs(u64::try_from(v.max(2)).unwrap_or(10)).min(CALL_TIMEOUT)
            });
        config.connect_timeout(connect);
        config.ssl_mode(SslMode::Disable);
        Ok(config)
    }

    /// Run the statements on one connection, in order, like one psql script. `vars` are the
    /// `\set` variables (`:'name'`); `request_id` adds psql's
    /// `SELECT set_config('company.request_id', :'oaos_request_id', false)` before them.
    /// Returns the rows of each statement.
    pub fn run(
        &self,
        request_id: Option<&str>,
        statements: &[&str],
        vars: &[(&str, &str)],
    ) -> Result<Vec<Vec<Row>>, DbError> {
        let config = self.config.as_ref().map_err(|e| *e)?;
        let mut vars: Vec<(&str, &str)> = vars.to_vec();
        for (name, value) in &vars {
            check_variable(name, value)?;
        }
        let mut script: Vec<String> = Vec::with_capacity(statements.len() + 1);
        if let Some(id) = request_id {
            check_variable("oaos_request_id", id)?;
            vars.push(("oaos_request_id", id));
            script.push(interpolate(
                "SELECT set_config('company.request_id', :'oaos_request_id', false);",
                &vars,
            ));
        }
        let skip = script.len();
        for statement in statements {
            script.push(interpolate(statement, &vars));
        }
        let mut client: Client = config.connect(NoTls).map_err(|_| DbError)?;
        let (done, wait) = mpsc::channel::<()>();
        let cancel = client.cancel_token();
        let watchdog = std::thread::spawn(move || {
            if let Err(mpsc::RecvTimeoutError::Timeout) = wait.recv_timeout(CALL_TIMEOUT) {
                let _ = cancel.cancel_query(NoTls);
            }
        });
        let mut results = Vec::with_capacity(statements.len());
        let mut failed = false;
        for (index, sql) in script.iter().enumerate() {
            match client.simple_query(sql) {
                Ok(messages) => {
                    if index >= skip {
                        results.push(rows(&messages));
                    }
                }
                Err(_) => {
                    failed = true;
                    break;
                }
            }
        }
        let _ = done.send(());
        let _ = watchdog.join();
        drop(client);
        if failed {
            return Err(DbError);
        }
        Ok(results)
    }
}

fn rows(messages: &[SimpleQueryMessage]) -> Vec<Row> {
    let mut out = Vec::new();
    for message in messages {
        if let SimpleQueryMessage::Row(row) = message {
            out.push(
                (0..row.len())
                    .map(|i| row.get(i).map(str::to_owned))
                    .collect(),
            );
        }
    }
    out
}

/// psql `\set NAME 'value'` as the Python `_psql_set` writes it: the variable name is a simple
/// identifier and the value has no CR, LF or NUL (else the call fails before psql runs).
fn check_variable(name: &str, value: &str) -> Result<(), DbError> {
    let name_ok = !name.is_empty()
        && name.len() <= 63
        && name
            .bytes()
            .next()
            .is_some_and(|b| b.is_ascii_lowercase() || b == b'_')
        && name
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_');
    if !name_ok || value.contains(['\r', '\n', '\0']) {
        return Err(DbError);
    }
    Ok(())
}

/// `PQescapeLiteral`: single quotes doubled; with a backslash, ` E'…'` and backslashes doubled.
pub fn escape_literal(value: &str) -> String {
    let backslash = value.contains('\\');
    let mut out = String::with_capacity(value.len() + 4);
    if backslash {
        out.push_str(" E");
    }
    out.push('\'');
    for c in value.chars() {
        match c {
            '\'' => out.push_str("''"),
            '\\' => out.push_str("\\\\"),
            c => out.push(c),
        }
    }
    out.push('\'');
    out
}

/// Expand psql `:'name'` variables outside quoted text (what psql sends to the server).
pub fn interpolate(sql: &str, vars: &[(&str, &str)]) -> String {
    let bytes = sql.as_bytes();
    let mut out = String::with_capacity(sql.len());
    let mut i = 0;
    let mut quote: Option<u8> = None;
    let mut last = 0;
    while i < bytes.len() {
        let b = bytes[i];
        match quote {
            Some(q) => {
                if b == q {
                    quote = None;
                }
                i += 1;
            }
            None => {
                if b == b'\'' || b == b'"' {
                    quote = Some(b);
                    i += 1;
                } else if b == b':' && bytes.get(i + 1) == Some(&b'\'') {
                    let start = i + 2;
                    let end = sql[start..].find('\'').map(|e| start + e);
                    let name = end.map(|e| &sql[start..e]);
                    if let (Some(end), Some(name)) = (end, name)
                        && let Some((_, value)) = vars.iter().find(|(n, _)| *n == name)
                    {
                        out.push_str(&sql[last..i]);
                        out.push_str(&escape_literal(value));
                        i = end + 1;
                        last = i;
                    } else {
                        i += 1;
                    }
                } else if b == b':' && bytes.get(i + 1) == Some(&b':') {
                    i += 2;
                } else {
                    i += 1;
                }
            }
        }
    }
    out.push_str(&sql[last..]);
    out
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
    fn interpolation_matches_psql() {
        let sql = "SELECT a FROM f(:'org'::uuid, :'name', 'x:''y', :'missing')";
        assert_eq!(
            interpolate(sql, &[("org", "o-1"), ("name", "it's \\ok")]),
            "SELECT a FROM f('o-1'::uuid,  E'it''s \\\\ok', 'x:''y', :'missing')"
        );
    }

    #[test]
    fn variables_are_checked() {
        assert!(check_variable("the_org", "x").is_ok());
        assert!(check_variable("Bad", "x").is_err());
        assert!(check_variable("ok", "a\nb").is_err());
        assert!(check_variable("ok", "a\0b").is_err());
    }

    #[test]
    fn unsupported_settings_are_listed() {
        assert!(unsupported(&env(&[("PGHOST", "127.0.0.1"), ("PGSSLMODE", "prefer")])).is_empty());
        assert_eq!(
            unsupported(&env(&[("PGSERVICE", "company"), ("PGSSLMODE", "require")])),
            vec!["PGSERVICE".to_owned(), "PGSSLMODE".to_owned()]
        );
        assert_eq!(unsupported(&env(&[("PGHOST", "a,b")])).len(), 1);
    }

    #[test]
    fn invalid_port_fails_each_call() {
        let db = Db::from_env(&env(&[("PGUSER", "u"), ("PGPORT", "x")]));
        assert_eq!(db.run(None, &["SELECT 1"], &[]).err(), Some(DbError));
    }

    #[test]
    fn pgpass_lookup() {
        let dir = std::env::temp_dir().join(format!("oaos-pgpass-{}", std::process::id()));
        let _ = fs::create_dir_all(&dir);
        let file = dir.join("pgpass");
        fs::write(
            &file,
            "# comment\nother:5432:*:*:nope\nlocalhost:5432:db:u\\:x:p\\:w\n*:*:*:*:any\n",
        )
        .expect("write");
        let path = file.to_str().expect("utf-8");
        std::process::Command::new("chmod")
            .args(["600", path])
            .status()
            .expect("chmod");
        assert_eq!(
            pgpass_password(path, "localhost", "5432", "db", "u:x").as_deref(),
            Some("p:w")
        );
        assert_eq!(
            pgpass_password(path, DEFAULT_SOCKET_DIR, "5432", "db", "u:x").as_deref(),
            Some("p:w")
        );
        assert_eq!(
            pgpass_password(path, "127.0.0.1", "1", "x", "y").as_deref(),
            Some("any")
        );
        std::process::Command::new("chmod")
            .args(["644", path])
            .status()
            .expect("chmod");
        assert_eq!(
            pgpass_password(path, "localhost", "5432", "db", "u:x"),
            None
        );
        let _ = fs::remove_dir_all(&dir);
    }
}
