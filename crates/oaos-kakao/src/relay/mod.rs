//! Loopback-only relay between the phone helper app and the host (docs/spec/kakao-relay.md).
//!
//! No automatic replies. Bearer auth on every endpoint. Notification contents, reply text and the
//! key are never logged.

pub mod store;

use crate::http;
use crate::util::{self, now_ms, sha256_hex};
use base64::Engine;
use rusqlite::Connection;
use serde_json::{Map, Value, json};
use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::{Arc, Condvar, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant};
use store::{Filter, Sql};

const MAX_BODY: u64 = 2_000_000;
const MAX_IMAGE: usize = 900_000;
/// Connections served at once; more are refused with 503 (spec D-3).
const MAX_ACTIVE: usize = 64;
const PREFIX: &str = "/api/kakao";

pub struct Config {
    pub key: String,
    pub db: PathBuf,
    pub media_dir: PathBuf,
    pub port: u16,
}

impl Config {
    pub fn from_env() -> Option<Config> {
        let state = util::state_dir();
        Some(Config {
            key: util::load_relay_key()?,
            db: util::env_path("KAKAO_RELAY_DB", state.join("kakao-relay.db")),
            media_dir: util::env_path("KAKAO_RELAY_MEDIA_DIR", state.join("kakao-media")),
            port: util::env_nonempty("KAKAO_RELAY_PORT")
                .and_then(|p| p.parse().ok())
                .unwrap_or(util::DEFAULT_PORT),
        })
    }
}

struct App {
    key: String,
    media_dir: PathBuf,
    db: Mutex<Connection>,
    /// Long-poll wake-up: held while claiming so a reply queued in between is not missed.
    wake: Mutex<()>,
    wake_signal: Condvar,
}

impl App {
    fn db(&self) -> MutexGuard<'_, Connection> {
        self.db.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn notify_waiters(&self) {
        let _guard = self.wake.lock().unwrap_or_else(PoisonError::into_inner);
        self.wake_signal.notify_all();
    }
}

/// An HTTP answer: status and JSON body.
type Reply = (u16, Value);

enum Fail {
    /// 400 `invalid request`.
    Invalid,
    Storage,
    Answer(Reply),
}

impl From<rusqlite::Error> for Fail {
    fn from(_: rusqlite::Error) -> Self {
        Fail::Storage
    }
}

type Handled = Result<Reply, Fail>;

fn error(code: u16, message: &str) -> Reply {
    (code, json!({"error": message}))
}

pub fn serve(config: Config) -> Result<(), String> {
    let connection = store::open(&config.db).map_err(|e| format!("database: {e}"))?;
    let listener = std::net::TcpListener::bind(("127.0.0.1", config.port))
        .map_err(|e| format!("bind 127.0.0.1:{}: {e}", config.port))?;
    let app = App {
        key: config.key,
        media_dir: config.media_dir,
        db: Mutex::new(connection),
        wake: Mutex::new(()),
        wake_signal: Condvar::new(),
    };
    eprintln!("oaos-kakao relay listening on 127.0.0.1:{}", config.port);
    let limits = http::Limits {
        connections: MAX_ACTIVE,
        body: MAX_BODY,
        // The phone app has only ever talked to a server that closes after each answer.
        keep_alive: false,
    };
    http::serve(
        &listener,
        &limits,
        Arc::new(move |request: &http::Request| handle(&app, request)),
    );
    Ok(())
}

fn constant_time_eq(a: &[u8], b: &[u8]) -> bool {
    a.len() == b.len() && a.iter().zip(b).fold(0u8, |acc, (x, y)| acc | (x ^ y)) == 0
}

fn authorized(app: &App, request: &http::Request) -> bool {
    let expected = format!("Bearer {}", app.key);
    request
        .header("Authorization")
        .is_some_and(|value| constant_time_eq(value.as_bytes(), expected.as_bytes()))
}

fn handle(app: &App, request: &http::Request) -> http::Answer {
    let (code, body) = route(app, request);
    (code, body.to_string())
}

fn route(app: &App, request: &http::Request) -> Reply {
    if !authorized(app, request) {
        return error(401, "unauthorized");
    }
    let (path, query) = request
        .target
        .split_once('?')
        .unwrap_or((&request.target, ""));
    let path = path.strip_prefix(PREFIX).unwrap_or(path);
    let outcome = match request.method.as_str() {
        "GET" => get(app, path, &parse_query(query)),
        "POST" => read_body(request).and_then(|body| post(app, path, body)),
        _ => Err(Fail::Answer(error(501, "unsupported method"))),
    };
    match outcome {
        Ok(reply) | Err(Fail::Answer(reply)) => reply,
        Err(Fail::Invalid) => error(400, "invalid request"),
        Err(Fail::Storage) => error(503, "storage unavailable"),
    }
}

/// First non-blank value per name (what `urllib.parse.parse_qs` keeps by default).
fn parse_query(query: &str) -> HashMap<String, String> {
    let mut out = HashMap::new();
    for (name, value) in form_urlencoded::parse(query.as_bytes()) {
        if !value.is_empty() {
            out.entry(name.into_owned())
                .or_insert_with(|| value.into_owned());
        }
    }
    out
}

fn read_body(request: &http::Request) -> Result<Map<String, Value>, Fail> {
    if request.body.is_empty() {
        return Err(Fail::Invalid);
    }
    match serde_json::from_slice(&request.body) {
        Ok(Value::Object(map)) => Ok(map),
        _ => Err(Fail::Invalid),
    }
}

/// A nonblank string of at most `maximum` characters.
fn required<'a>(d: &'a Map<String, Value>, name: &str, maximum: usize) -> Result<&'a str, Fail> {
    match d.get(name) {
        Some(Value::String(s)) if !s.trim().is_empty() && s.chars().count() <= maximum => Ok(s),
        _ => Err(Fail::Invalid),
    }
}

/// A finite JSON number within `minimum..=maximum`, truncated to an integer. Booleans are refused.
fn number(value: Option<&Value>, minimum: i64, maximum: i64) -> Result<i64, Fail> {
    let Some(Value::Number(n)) = value else {
        return Err(Fail::Invalid);
    };
    let exact = n.as_i64().or_else(|| {
        let f = n.as_f64()?;
        // Truncation is the documented behaviour; the range check below bounds the value.
        #[allow(clippy::cast_possible_truncation)]
        (f.is_finite() && f.abs() < 9.3e18).then_some(f.trunc() as i64)
    });
    match exact {
        Some(v) if (minimum..=maximum).contains(&v) => Ok(v),
        _ => Err(Fail::Invalid),
    }
}

fn int_param(q: &HashMap<String, String>, name: &str) -> Result<Option<i64>, Fail> {
    match q.get(name) {
        None => Ok(None),
        Some(v) => v.trim().parse().map(Some).map_err(|_| Fail::Invalid),
    }
}

fn filter(q: &HashMap<String, String>, with_room: bool) -> Result<Filter, Fail> {
    Ok(Filter {
        room: q.get("room").filter(|_| with_room).cloned(),
        device: q.get("device").cloned(),
        chat_id: q.get("chat_id").cloned(),
        from: int_param(q, "from")?,
        to: int_param(q, "to")?,
    })
}

fn limit_param(q: &HashMap<String, String>) -> Result<i64, Fail> {
    Ok(int_param(q, "limit")?.unwrap_or(50).clamp(1, 200))
}

fn get(app: &App, path: &str, q: &HashMap<String, String>) -> Handled {
    match path {
        "/status" => {
            let (messages, pending) = store::counts(&app.db())?;
            Ok((
                200,
                json!({"ok": true, "status": "up", "message_count": messages, "pending_commands": pending}),
            ))
        }
        "/command" => {
            let id = q.get("id").map(String::as_str).unwrap_or("");
            // Extension R-72: `wait` holds the answer until the command has a result.
            let found = await_change(app, wait_param(q, 0.0)?, || {
                let command = store::command(&app.db(), id)?;
                let settled = command.as_ref().is_none_or(|c| !c["result"].is_null());
                Ok((command, settled))
            })?;
            Ok(match found {
                Some(command) => (200, json!({"command": command})),
                None => error(404, "not found"),
            })
        }
        "/chat" => {
            let chat_id = q
                .get("chat_id")
                .filter(|v| !v.trim().is_empty() && v.chars().count() <= 64)
                .ok_or(Fail::Invalid)?;
            let (speakers, latest) =
                store::chat(&app.db(), chat_id, q.get("device").map(String::as_str))?;
            Ok((
                200,
                json!({"chat_id": chat_id, "speakers": speakers, "latest": latest}),
            ))
        }
        "/search" => {
            let text = q.get("q").map(|v| v.trim()).unwrap_or("");
            if !(1..=100).contains(&text.chars().count()) {
                return Err(Fail::Invalid);
            }
            let rows = store::search(&app.db(), text, limit_param(q)?, &filter(q, false)?)?;
            Ok((200, json!({"messages": rows})))
        }
        "/messages" => {
            let since = int_param(q, "since")?.unwrap_or(0).max(0);
            let (limit, filter) = (limit_param(q)?, filter(q, true)?);
            // Extension R-34: `wait` holds the answer until a matching message exists.
            let rows = await_change(app, wait_param(q, 0.0)?, || {
                let rows = store::messages(&app.db(), since, limit, &filter)?;
                let ready = !rows.is_empty();
                Ok((rows, ready))
            })?;
            Ok((200, json!({"messages": rows})))
        }
        "/commands" => commands(app, q),
        _ => Ok(error(404, "not found")),
    }
}

/// Seconds to hold a long-poll: a finite number, clamped to 0..=20.
fn wait_param(q: &HashMap<String, String>, default: f64) -> Result<Duration, Fail> {
    let wait: f64 = match q.get("wait") {
        None => default,
        Some(v) => v.trim().parse().map_err(|_| Fail::Invalid)?,
    };
    if !wait.is_finite() {
        return Err(Fail::Invalid);
    }
    Ok(Duration::from_secs_f64(wait.clamp(0.0, 20.0)))
}

/// Runs `probe` until it reports readiness or `wait` has passed, sleeping on the wake signal in
/// between. The wake lock is held while probing, so a change made in between is not missed.
fn await_change<T>(
    app: &App,
    wait: Duration,
    mut probe: impl FnMut() -> Sql<(T, bool)>,
) -> Result<T, Fail> {
    let deadline = Instant::now() + wait;
    let mut guard = app.wake.lock().unwrap_or_else(PoisonError::into_inner);
    loop {
        let (value, ready) = probe()?;
        let remaining = deadline.saturating_duration_since(Instant::now());
        if ready || remaining.is_zero() {
            return Ok(value);
        }
        // Wake at least once a second: a lease, retry interval or TTL may have run out meanwhile.
        guard = app
            .wake_signal
            .wait_timeout(guard, remaining.min(Duration::from_secs(1)))
            .unwrap_or_else(PoisonError::into_inner)
            .0;
    }
}

fn commands(app: &App, q: &HashMap<String, String>) -> Handled {
    let device = q
        .get("device")
        .filter(|v| !v.trim().is_empty() && v.chars().count() <= 256)
        .ok_or(Fail::Invalid)?;
    let claimed = await_change(app, wait_param(q, 20.0)?, || {
        let claimed = store::claim(&app.db(), device)?;
        let ready = !claimed.is_empty();
        Ok((claimed, ready))
    })?;
    Ok((200, json!({"commands": claimed, "server_time": now_ms()})))
}

fn post(app: &App, path: &str, body: Map<String, Value>) -> Handled {
    match path {
        "/notify" => notify(app, body),
        "/reply" => reply(app, body),
        "/ack" => ack(app, &body),
        "/annotate" => annotate(app, &body),
        "/cache-status" => {
            let device = required(&body, "device", 256)?;
            let restored = body
                .get("restored")
                .filter(|v| v.is_i64() || v.is_u64())
                .and_then(Value::as_i64)
                .filter(|n| *n >= 0)
                .ok_or(Fail::Invalid)?;
            store::set_cache_status(&app.db(), device, restored)?;
            Ok((200, json!({"ok": true})))
        }
        _ => Ok(error(404, "not found")),
    }
}

fn notify(app: &App, mut d: Map<String, Value>) -> Handled {
    for (canonical, legacy) in [
        ("package", "pkg"),
        ("key", "notif_key"),
        ("body", "text"),
        ("time", "posted_at"),
    ] {
        if !d.contains_key(canonical)
            && let Some(value) = d.get(legacy).cloned()
        {
            d.insert(canonical.to_string(), value);
        }
    }
    let device = required(&d, "device", 256)?;
    let package = required(&d, "package", 256)?;
    let key = required(&d, "key", 4096)?;
    let body = d.get("body").and_then(Value::as_str).unwrap_or("");
    let image = d.get("image_b64");
    let has_image = image.is_some_and(truthy);
    if body.trim().is_empty() && !has_image {
        return Ok(error(400, "body or image required"));
    }
    if body.chars().count() > 65536 {
        return Err(Fail::Invalid);
    }
    let posted = number(d.get("time"), 0, 1 << 53)?;
    let event = match d.get("event_id").filter(|v| truthy(v)) {
        Some(Value::String(s)) if s.chars().count() <= 256 => s.clone(),
        Some(_) => return Err(Fail::Invalid),
        None => {
            // Fingerprint of the notification, as the reference computes it (raw sender/room values).
            let raw = |name: &str| d.get(name).cloned().unwrap_or_else(|| json!(""));
            sha256_hex(
                json!([
                    device,
                    package,
                    key,
                    posted,
                    body,
                    raw("sender"),
                    raw("room")
                ])
                .to_string()
                .as_bytes(),
            )
        }
    };
    let sender_key = match d.get("sender_key") {
        Some(Value::String(s)) if s.chars().count() > 512 => return Err(Fail::Invalid),
        Some(Value::String(s)) => Some(s.as_str()),
        _ => None,
    };
    let is = |name: &str| d.get(name) == Some(&Value::Bool(true));
    let message = store::NewMessage {
        device,
        package,
        key,
        body,
        posted,
        event: &event,
        sender: d.get("sender").and_then(Value::as_str).unwrap_or(""),
        room: d.get("room").and_then(Value::as_str).unwrap_or(""),
        sender_key,
        truncated: is("truncated"),
        is_self: is("self"),
        is_group: is("group"),
    };
    // One lock from the row to its image path, and the wake-up after both: a reader that saw the
    // row first would answer a photo message without the photo.
    let db = app.db();
    let stored = store::insert_message(&db, &message)?;
    let mut media = Ok(false);
    if !stored.duplicate
        && let Some(Value::String(encoded)) = image
        && let Some(path) = save_media(app, &event, encoded)
    {
        media = store::set_media_path(&db, stored.id, &path).map(|()| true);
    }
    drop(db);
    if !stored.duplicate {
        app.notify_waiters();
    }
    let media = media?;
    Ok((
        200,
        json!({"id": stored.id, "event_id": event, "duplicate": stored.duplicate, "media": media}),
    ))
}

/// Python truthiness for the JSON values that can stand in for "present".
fn truthy(value: &Value) -> bool {
    match value {
        Value::Null => false,
        Value::Bool(b) => *b,
        Value::Number(n) => n.as_f64() != Some(0.0),
        Value::String(s) => !s.is_empty(),
        Value::Array(a) => !a.is_empty(),
        Value::Object(o) => !o.is_empty(),
    }
}

/// Stores a base64 image from the phone in the media directory; `None` when it is not stored.
fn save_media(app: &App, event: &str, encoded: &str) -> Option<String> {
    use std::io::Write;
    use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
    let raw = base64::engine::general_purpose::STANDARD
        .decode(encoded)
        .ok()?;
    if raw.is_empty() || raw.len() > MAX_IMAGE {
        return None;
    }
    // Only real images (spec D-2): JPEG or PNG magic.
    if !(raw.starts_with(b"\xff\xd8\xff") || raw.starts_with(b"\x89PNG")) {
        return None;
    }
    std::fs::create_dir_all(&app.media_dir).ok()?;
    std::fs::set_permissions(&app.media_dir, std::fs::Permissions::from_mode(0o700)).ok()?;
    // The event id comes from the phone: hash it so "../" or absolute values cannot leave the directory.
    let path = app
        .media_dir
        .join(format!("{}.jpg", &sha256_hex(event.as_bytes())[..32]));
    let mut file = std::fs::OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(true)
        .mode(0o600)
        .custom_flags(libc::O_NOFOLLOW)
        .open(&path)
        .ok()?;
    file.write_all(&raw).ok()?;
    path.to_str().map(str::to_string)
}

fn reply(app: &App, mut d: Map<String, Value>) -> Handled {
    if d.get("approved") != Some(&Value::Bool(true)) {
        return Ok(error(403, "explicit target/content approval required"));
    }
    if !d.contains_key("key") {
        let legacy = d.get("notif_key").cloned().unwrap_or(Value::Null);
        d.insert("key".to_string(), legacy);
    }
    let device = required(&d, "device", 256)?;
    let key = required(&d, "key", 4096)?;
    let text = required(&d, "text", 16384)?;
    let request_id = required(&d, "request_id", 256)?;
    let ttl = match d.get("ttl") {
        None => 120,
        some => number(some, 1, 300)?,
    };
    let id = util::random_hex32().map_err(|_| Fail::Storage)?;
    let queued = store::queue_reply(&app.db(), device, key, text, request_id, ttl, &id)?;
    Ok(match queued {
        store::Queued::Conflict => error(409, "request_id conflicts with previous content"),
        store::Queued::Duplicate {
            id,
            expires_at,
            result,
        } => (
            200,
            json!({"id": id, "expires_at": expires_at, "duplicate": true, "result": result}),
        ),
        store::Queued::New { id, expires_at } => {
            app.notify_waiters();
            (
                200,
                json!({"id": id, "expires_at": expires_at, "duplicate": false}),
            )
        }
    })
}

fn ack(app: &App, d: &Map<String, Value>) -> Handled {
    let device = required(d, "device", 256)?;
    let command_id = required(d, "command_id", 256)?;
    let result = required(d, "result", 64)?;
    if !store::TERMINAL.contains(&result) && !store::NON_TERMINAL.contains(&result) {
        return Err(Fail::Invalid);
    }
    let acked = store::ack(&app.db(), device, command_id, result)?;
    Ok(match acked {
        store::Acked::NotFound => error(404, "command not found for device"),
        store::Acked::AlreadyTerminal(old) => {
            (200, json!({"ok": true, "terminal": true, "result": old}))
        }
        store::Acked::Recorded { terminal } => {
            app.notify_waiters();
            (
                200,
                json!({"ok": true, "terminal": terminal, "result": result}),
            )
        }
    })
}

fn annotate(app: &App, d: &Map<String, Value>) -> Handled {
    let message_id = d
        .get("message_id")
        .filter(|v| v.is_i64())
        .and_then(Value::as_i64)
        .ok_or(Fail::Invalid)?;
    let kind = d
        .get("kind")
        .and_then(Value::as_str)
        .filter(|k| store::ANNOTATION_KINDS.contains(k))
        .ok_or(Fail::Invalid)?;
    let path = match d.get("path") {
        Some(Value::String(s)) if s.chars().count() <= 4096 => s.as_str(),
        Some(other) if truthy(other) => return Err(Fail::Invalid),
        _ => "",
    };
    let text = match d.get("text") {
        None | Some(Value::Null) => None,
        Some(Value::String(s)) if s.chars().count() <= 20000 => Some(s.as_str()),
        Some(_) => return Err(Fail::Invalid),
    };
    Ok(
        match store::annotate(&app.db(), message_id, kind, path, text)? {
            store::Annotated::Ok => (200, json!({"ok": true})),
            store::Annotated::MessageNotFound => error(404, "message not found"),
        },
    )
}
