//! SQLite storage of the relay. The schema is shared with the original Python implementation:
//! either one opens a database the other created (docs/spec/kakao-relay.md R-120..R-122).

use crate::util::{chat_id_of, now_ms, now_s};
use rusqlite::types::ValueRef;
use rusqlite::{Connection, OptionalExtension, Row, params, params_from_iter};
use serde_json::{Map, Value, json};
use std::path::Path;

pub const LEASE_MS: i64 = 15_000;
/// Redelivery interval after a non-terminal ack. Five seconds retried one command up to 24 times
/// within its TTL, which delayed the conversation and loaded the phone.
pub const RETRY_MS: i64 = 15_000;
pub const SELF_SENDER: &str = "나";
/// Window in which a self message re-read from the notification equals the reply recorded on ack.
pub const SELF_MATCH_MS: i64 = 180_000;
pub const TERMINAL: [&str; 6] = [
    "intent_sent",
    "intent_unknown",
    "failed",
    "expired",
    "canceled",
    "unsupported",
];
pub const NON_TERMINAL: [&str; 1] = ["cache_unavailable"];
pub const ANNOTATION_KINDS: [&str; 4] = ["image", "image_text", "voice", "voice_text"];

pub type Sql<T> = rusqlite::Result<T>;

pub fn open(path: &Path) -> Sql<Connection> {
    if let Some(parent) = path.parent()
        && !parent.as_os_str().is_empty()
    {
        // A missing directory surfaces as an open error below.
        let _ = std::fs::create_dir_all(parent);
    }
    let c = Connection::open(path)?;
    c.busy_timeout(std::time::Duration::from_secs(10))?;
    c.query_row("PRAGMA journal_mode=WAL", [], |_| Ok(()))?;
    c.execute_batch("BEGIN IMMEDIATE")?;
    match init_schema(&c) {
        Ok(()) => c.execute_batch("COMMIT")?,
        Err(e) => {
            let _ = c.execute_batch("ROLLBACK");
            return Err(e);
        }
    }
    Ok(c)
}

fn init_schema(c: &Connection) -> Sql<()> {
    c.execute_batch(
        "CREATE TABLE IF NOT EXISTS messages(
            id INTEGER PRIMARY KEY AUTOINCREMENT, pkg TEXT, sender TEXT,
            room TEXT, text TEXT, posted_at INTEGER, notif_key TEXT, received_at INTEGER);
         CREATE TABLE IF NOT EXISTS commands(
            id INTEGER PRIMARY KEY AUTOINCREMENT, notif_key TEXT, text TEXT,
            created_at INTEGER, acked INTEGER DEFAULT 0);",
    )?;
    const ADDITIONS: [(&str, &[(&str, &str)]); 2] = [
        (
            "messages",
            &[
                ("device", "TEXT"),
                ("event_id", "TEXT"),
                ("media_path", "TEXT"),
                ("truncated", "INTEGER DEFAULT 0"),
                ("sender_key", "TEXT"),
                ("is_self", "INTEGER DEFAULT 0"),
                ("is_group", "INTEGER DEFAULT 0"),
                ("chat_id", "TEXT"),
            ],
        ),
        (
            "commands",
            &[
                ("device", "TEXT"),
                ("command_id", "TEXT"),
                ("request_id", "TEXT"),
                ("expires_at", "INTEGER"),
                ("lease_until", "INTEGER DEFAULT 0"),
                ("attempts", "INTEGER DEFAULT 0"),
                ("result", "TEXT"),
                ("acked_at", "INTEGER"),
            ],
        ),
    ];
    for (table, fields) in ADDITIONS {
        let existing: Vec<String> = c
            .prepare(&format!("PRAGMA table_info({table})"))?
            .query_map([], |r| r.get::<_, String>(1))?
            .collect::<Sql<_>>()?;
        for (name, kind) in fields {
            if !existing.iter().any(|e| e == name) {
                c.execute_batch(&format!("ALTER TABLE {table} ADD COLUMN {name} {kind}"))?;
            }
        }
    }
    c.execute_batch(
        "CREATE UNIQUE INDEX IF NOT EXISTS message_event ON messages(device,event_id);
         CREATE UNIQUE INDEX IF NOT EXISTS command_uid ON commands(command_id);
         CREATE UNIQUE INDEX IF NOT EXISTS command_request ON commands(device,request_id);
         CREATE INDEX IF NOT EXISTS command_pending ON commands(device,acked,lease_until);
         CREATE INDEX IF NOT EXISTS message_room_time ON messages(device,room,posted_at);
         CREATE INDEX IF NOT EXISTS message_chat_time ON messages(device,chat_id,posted_at);
         CREATE TABLE IF NOT EXISTS meta(key TEXT PRIMARY KEY, value TEXT);
         CREATE VIRTUAL TABLE IF NOT EXISTS messages_fts USING fts5(
            text, sender, content='messages', content_rowid='id', tokenize='trigram');
         CREATE TRIGGER IF NOT EXISTS messages_fts_ai AFTER INSERT ON messages BEGIN
            INSERT INTO messages_fts(rowid,text,sender) VALUES (new.id,new.text,new.sender); END;
         CREATE TRIGGER IF NOT EXISTS messages_fts_ad AFTER DELETE ON messages BEGIN
            INSERT INTO messages_fts(messages_fts,rowid,text,sender)
            VALUES ('delete',old.id,old.text,old.sender); END;
         CREATE TRIGGER IF NOT EXISTS messages_fts_au AFTER UPDATE OF text,sender ON messages BEGIN
            INSERT INTO messages_fts(messages_fts,rowid,text,sender)
            VALUES ('delete',old.id,old.text,old.sender);
            INSERT INTO messages_fts(rowid,text,sender) VALUES (new.id,new.text,new.sender); END;",
    )?;
    if !meta_exists(c, "fts_v1")? {
        c.execute_batch(
            "INSERT INTO messages_fts(messages_fts) VALUES ('rebuild');
             INSERT OR REPLACE INTO meta(key,value) VALUES ('fts_v1','1');",
        )?;
    }
    c.execute_batch(
        "CREATE TABLE IF NOT EXISTS annotations(
            id INTEGER PRIMARY KEY AUTOINCREMENT, message_id INTEGER NOT NULL, kind TEXT NOT NULL,
            path TEXT NOT NULL DEFAULT '', text TEXT, created_at INTEGER,
            UNIQUE(message_id, kind, path));",
    )?;
    backfill_chat_ids(c)?;
    backfill_replies(c)?;
    Ok(())
}

fn meta_exists(c: &Connection, key: &str) -> Sql<bool> {
    Ok(
        c.query_row("SELECT 1 FROM meta WHERE key=?", [key], |_| Ok(()))
            .optional()?
            .is_some(),
    )
}

fn backfill_chat_ids(c: &Connection) -> Sql<()> {
    let rows: Vec<(i64, Option<String>)> = c
        .prepare("SELECT id, notif_key FROM messages WHERE chat_id IS NULL")?
        .query_map([], |r| Ok((r.get(0)?, r.get(1)?)))?
        .collect::<Sql<_>>()?;
    for (id, key) in rows {
        if let Some(chat) = key.as_deref().and_then(chat_id_of) {
            c.execute(
                "UPDATE messages SET chat_id=? WHERE id=?",
                params![chat, id],
            )?;
        }
    }
    Ok(())
}

/// One reply command as needed to record it in the conversation.
struct SentReply {
    device: Option<String>,
    notif_key: Option<String>,
    text: Option<String>,
    command_id: String,
}

/// Records an accepted reply (`intent_sent`) as the agent's own message.
///
/// KakaoTalk posts no notification for messages sent by its own account, so without this the
/// transcript only has the other side. The room comes from the latest incoming message with the
/// same notification key; `event_id = cmd:<command_id>` keeps it to one row.
fn record_reply(c: &Connection, cmd: &SentReply, at_ms: i64) -> Sql<()> {
    let source: Option<(Option<String>, Option<String>)> = c
        .query_row(
            "SELECT room, pkg FROM messages WHERE device=? AND notif_key=? AND is_self=0 \
             ORDER BY id DESC LIMIT 1",
            params![cmd.device, cmd.notif_key],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .optional()?;
    let Some((room, pkg)) = source else {
        return Ok(());
    };
    c.execute(
        "INSERT OR IGNORE INTO messages(pkg,sender,room,text,posted_at,notif_key,received_at,device,\
         event_id,truncated,is_self,is_group,chat_id) VALUES(?,?,?,?,?,?,?,?,?,0,1,0,?)",
        params![
            pkg,
            SELF_SENDER,
            room,
            cmd.text,
            at_ms,
            cmd.notif_key,
            now_s(),
            cmd.device,
            format!("cmd:{}", cmd.command_id),
            cmd.notif_key.as_deref().and_then(chat_id_of),
        ],
    )?;
    Ok(())
}

fn backfill_replies(c: &Connection) -> Sql<()> {
    if meta_exists(c, "backfill_replies_v1")? {
        return Ok(());
    }
    let sent: Vec<(SentReply, i64)> = c
        .prepare(
            "SELECT device, notif_key, text, command_id, COALESCE(acked_at, created_at, 0) \
             FROM commands WHERE result='intent_sent' AND command_id IS NOT NULL",
        )?
        .query_map([], |r| {
            Ok((
                SentReply {
                    device: r.get(0)?,
                    notif_key: r.get(1)?,
                    text: r.get(2)?,
                    command_id: r.get(3)?,
                },
                r.get(4)?,
            ))
        })?
        .collect::<Sql<_>>()?;
    for (cmd, at) in &sent {
        record_reply(c, cmd, *at)?;
    }
    c.execute(
        "INSERT OR REPLACE INTO meta(key,value) VALUES('backfill_replies_v1', ?)",
        [now_s().to_string()],
    )?;
    Ok(())
}

/// A whole row as a JSON object keyed by column name (every column, as the original implementation returned it).
fn row_json(row: &Row<'_>) -> Sql<Map<String, Value>> {
    let stmt = row.as_ref();
    let mut out = Map::new();
    for i in 0..stmt.column_count() {
        let value = match row.get_ref(i)? {
            ValueRef::Null => Value::Null,
            ValueRef::Integer(n) => json!(n),
            ValueRef::Real(f) => json!(f),
            ValueRef::Text(t) => Value::String(String::from_utf8_lossy(t).into_owned()),
            ValueRef::Blob(b) => Value::String(crate::util::hex(b)),
        };
        out.insert(stmt.column_name(i)?.to_string(), value);
    }
    Ok(out)
}

fn id_of(row: &Map<String, Value>) -> i64 {
    row.get("id").and_then(Value::as_i64).unwrap_or(0)
}

/// Runs `body` inside `BEGIN IMMEDIATE`; commits on success, rolls back on error.
fn immediate<T>(c: &Connection, body: impl FnOnce() -> Sql<T>) -> Sql<T> {
    c.execute_batch("BEGIN IMMEDIATE")?;
    match body() {
        Ok(value) => {
            c.execute_batch("COMMIT")?;
            Ok(value)
        }
        Err(e) => {
            let _ = c.execute_batch("ROLLBACK");
            Err(e)
        }
    }
}

pub struct NewMessage<'a> {
    pub device: &'a str,
    pub package: &'a str,
    pub key: &'a str,
    pub body: &'a str,
    pub posted: i64,
    pub event: &'a str,
    pub sender: &'a str,
    pub room: &'a str,
    pub sender_key: Option<&'a str>,
    pub truncated: bool,
    pub is_self: bool,
    pub is_group: bool,
}

pub struct Stored {
    pub id: i64,
    pub duplicate: bool,
}

pub fn insert_message(c: &Connection, m: &NewMessage<'_>) -> Sql<Stored> {
    let chat = chat_id_of(m.key);
    immediate(c, || {
        let same: Option<i64> = if m.is_self {
            // The reply already recorded on ack, re-read by the phone from the updated notification.
            c.query_row(
                "SELECT id FROM messages WHERE device=? AND is_self=1 AND text=? \
                 AND (chat_id=? OR (chat_id IS NULL AND room=?)) AND abs(posted_at-?)<=?",
                params![m.device, m.body, chat, m.room, m.posted, SELF_MATCH_MS],
                |r| r.get(0),
            )
            .optional()?
        } else if let Some(chat) = &chat {
            // Same room, speaker, time and text is the same message: a group notification carries
            // the last speaker's name as the room name, so name-based event ids repeat it.
            c.query_row(
                "SELECT id FROM messages WHERE device=? AND chat_id=? AND sender=? AND posted_at=? \
                 AND text=? AND is_self=0",
                params![m.device, chat, m.sender, m.posted, m.body],
                |r| r.get(0),
            )
            .optional()?
        } else {
            None
        };
        if let Some(id) = same {
            return Ok(Stored {
                id,
                duplicate: true,
            });
        }
        let inserted = c.execute(
            "INSERT OR IGNORE INTO messages(pkg,sender,room,text,posted_at,notif_key,received_at,device,\
             event_id,truncated,sender_key,is_self,is_group,chat_id) VALUES(?,?,?,?,?,?,?,?,?,?,?,?,?,?)",
            params![
                m.package,
                m.sender,
                m.room,
                m.body,
                m.posted,
                m.key,
                now_s(),
                m.device,
                m.event,
                i64::from(m.truncated),
                m.sender_key,
                i64::from(m.is_self),
                i64::from(m.is_group),
                chat,
            ],
        )?;
        let id = c.query_row(
            "SELECT id FROM messages WHERE device=? AND event_id=?",
            params![m.device, m.event],
            |r| r.get(0),
        )?;
        Ok(Stored {
            id,
            duplicate: inserted == 0,
        })
    })
}

pub fn set_media_path(c: &Connection, id: i64, path: &str) -> Sql<()> {
    c.execute(
        "UPDATE messages SET media_path=? WHERE id=?",
        params![path, id],
    )?;
    Ok(())
}

/// Annotations per message id, in insertion order.
fn annotations_for(c: &Connection, ids: &[i64]) -> Sql<std::collections::HashMap<i64, Vec<Value>>> {
    let mut out: std::collections::HashMap<i64, Vec<Value>> = std::collections::HashMap::new();
    for chunk in ids.chunks(500) {
        let marks = vec!["?"; chunk.len()].join(",");
        let mut stmt = c.prepare(&format!(
            "SELECT message_id, kind, path, text FROM annotations WHERE message_id IN ({marks}) ORDER BY id"
        ))?;
        let rows = stmt.query_map(params_from_iter(chunk.iter()), |r| {
            Ok((
                r.get::<_, i64>(0)?,
                json!({"kind": r.get::<_, String>(1)?, "path": r.get::<_, String>(2)?,
                       "text": r.get::<_, Option<String>>(3)?}),
            ))
        })?;
        for row in rows {
            let (id, note) = row?;
            out.entry(id).or_default().push(note);
        }
    }
    Ok(out)
}

fn with_annotations(
    c: &Connection,
    rows: Vec<Map<String, Value>>,
    aliases: bool,
) -> Sql<Vec<Value>> {
    let ids: Vec<i64> = rows.iter().map(id_of).collect();
    let mut notes = annotations_for(c, &ids)?;
    Ok(rows
        .into_iter()
        .map(|mut row| {
            if aliases {
                for (alias, column) in [
                    ("package", "pkg"),
                    ("key", "notif_key"),
                    ("body", "text"),
                    ("time", "posted_at"),
                ] {
                    let value = row.get(column).cloned().unwrap_or(Value::Null);
                    row.insert(alias.to_string(), value);
                }
            }
            let own = notes.remove(&id_of(&row)).unwrap_or_default();
            row.insert("annotations".to_string(), Value::Array(own));
            Value::Object(row)
        })
        .collect())
}

/// Optional exact-match and time filters shared by `/messages` and `/search`.
#[derive(Default)]
pub struct Filter {
    pub room: Option<String>,
    pub device: Option<String>,
    pub chat_id: Option<String>,
    pub from: Option<i64>,
    pub to: Option<i64>,
}

impl Filter {
    /// SQL conditions (each with a leading ` AND `) and their arguments, with column `prefix`.
    fn clauses(&self, prefix: &str) -> (String, Vec<rusqlite::types::Value>) {
        use rusqlite::types::Value as V;
        let mut sql = String::new();
        let mut args = Vec::new();
        for (column, value) in [
            ("room", &self.room),
            ("device", &self.device),
            ("chat_id", &self.chat_id),
        ] {
            if let Some(v) = value {
                sql.push_str(&format!(" AND {prefix}{column}=?"));
                args.push(V::Text(v.clone()));
            }
        }
        if let Some(v) = self.from {
            sql.push_str(&format!(" AND {prefix}posted_at>=?"));
            args.push(V::Integer(v));
        }
        if let Some(v) = self.to {
            sql.push_str(&format!(" AND {prefix}posted_at<?"));
            args.push(V::Integer(v));
        }
        (sql, args)
    }
}

fn collect(
    c: &Connection,
    sql: &str,
    args: Vec<rusqlite::types::Value>,
) -> Sql<Vec<Map<String, Value>>> {
    let mut stmt = c.prepare(sql)?;
    let mut rows = stmt.query(params_from_iter(args))?;
    let mut out = Vec::new();
    while let Some(row) = rows.next()? {
        out.push(row_json(row)?);
    }
    Ok(out)
}

pub fn messages(c: &Connection, since: i64, limit: i64, filter: &Filter) -> Sql<Vec<Value>> {
    use rusqlite::types::Value as V;
    let (extra, mut args) = filter.clauses("");
    args.insert(0, V::Integer(since));
    args.push(V::Integer(limit));
    let rows = collect(
        c,
        &format!("SELECT * FROM messages WHERE id>?{extra} ORDER BY id LIMIT ?"),
        args,
    )?;
    with_annotations(c, rows, true)
}

fn like_pattern(text: &str) -> String {
    format!(
        "%{}%",
        text.replace('\\', "\\\\")
            .replace('%', "\\%")
            .replace('_', "\\_")
    )
}

pub fn search(c: &Connection, text: &str, limit: i64, filter: &Filter) -> Sql<Vec<Value>> {
    use rusqlite::types::Value as V;
    let (extra, filter_args) = filter.clauses("m.");
    let like = like_pattern(text);
    let mut rows = if text.chars().count() >= 3 {
        // Korean has no clear word boundary: trigram phrase match. The term is taken literally.
        let phrase = format!("\"{}\"", text.replace('"', "\"\""));
        let mut args = vec![V::Text(phrase)];
        args.extend(filter_args.iter().cloned());
        args.push(V::Integer(limit));
        collect(
            c,
            &format!(
                "SELECT m.* FROM messages_fts f JOIN messages m ON m.id=f.rowid \
                 WHERE messages_fts MATCH ?{extra} ORDER BY m.posted_at DESC LIMIT ?"
            ),
            args,
        )?
    } else {
        let mut args = vec![V::Text(like.clone()), V::Text(like.clone())];
        args.extend(filter_args.iter().cloned());
        args.push(V::Integer(limit));
        collect(
            c,
            &format!(
                "SELECT m.* FROM messages m WHERE (m.text LIKE ? ESCAPE '\\' \
                 OR m.sender LIKE ? ESCAPE '\\'){extra} ORDER BY m.posted_at DESC LIMIT ?"
            ),
            args,
        )?
    };
    // Photo descriptions and transcriptions (annotations) match too, under the same filters.
    let mut args = vec![V::Text(like)];
    args.extend(filter_args);
    args.push(V::Integer(limit));
    let more = collect(
        c,
        &format!(
            "SELECT DISTINCT m.* FROM annotations a JOIN messages m ON m.id=a.message_id \
             WHERE a.text LIKE ? ESCAPE '\\'{extra} ORDER BY m.posted_at DESC LIMIT ?"
        ),
        args,
    )?;
    let seen: std::collections::HashSet<i64> = rows.iter().map(id_of).collect();
    rows.extend(more.into_iter().filter(|r| !seen.contains(&id_of(r))));
    let posted = |r: &Map<String, Value>| {
        r.get("posted_at")
            .and_then(Value::as_i64)
            .unwrap_or(i64::MIN)
    };
    rows.sort_by_key(|r| std::cmp::Reverse((posted(r), id_of(r))));
    rows.truncate(usize::try_from(limit).unwrap_or(0));
    with_annotations(c, rows, false)
}

/// Speakers of one room in order of first appearance and its latest incoming message.
pub fn chat(
    c: &Connection,
    chat_id: &str,
    device: Option<&str>,
) -> Sql<(Vec<String>, Option<Value>)> {
    use rusqlite::types::Value as V;
    let mut condition = String::from("chat_id=?");
    let mut args = vec![V::Text(chat_id.to_string())];
    if let Some(device) = device {
        condition.push_str(" AND device=?");
        args.push(V::Text(device.to_string()));
    }
    let speakers = c
        .prepare(&format!(
            "SELECT sender FROM messages WHERE {condition} AND is_self=0 AND sender<>'' \
             GROUP BY sender ORDER BY MIN(id)"
        ))?
        .query_map(params_from_iter(args.iter()), |r| r.get::<_, String>(0))?
        .collect::<Sql<Vec<_>>>()?;
    let latest = collect(
        c,
        &format!("SELECT * FROM messages WHERE {condition} AND is_self=0 ORDER BY id DESC LIMIT 1"),
        args,
    )?
    .pop()
    .map(Value::Object);
    Ok((speakers, latest))
}

type Text = Option<String>;
/// An earlier command with the same request id: notification key, text, command id, expiry, result.
type OldCommand = (Text, Text, Text, Option<i64>, Text);
/// The command an ack refers to: row id, acked flag, result, notification key, text.
type AckTarget = (i64, i64, Text, Text, Text);

pub enum Queued {
    New {
        id: String,
        expires_at: i64,
    },
    Duplicate {
        id: Option<String>,
        expires_at: Option<i64>,
        result: Option<String>,
    },
    Conflict,
}

pub fn queue_reply(
    c: &Connection,
    device: &str,
    key: &str,
    text: &str,
    request_id: &str,
    ttl_s: i64,
    id: &str,
) -> Sql<Queued> {
    immediate(c, || {
        let old: Option<OldCommand> = c
            .query_row(
                "SELECT notif_key, text, command_id, expires_at, result FROM commands \
                 WHERE device=? AND request_id=?",
                params![device, request_id],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?)),
            )
            .optional()?;
        if let Some((old_key, old_text, old_id, expires_at, result)) = old {
            if old_key.as_deref() != Some(key) || old_text.as_deref() != Some(text) {
                return Ok(Queued::Conflict);
            }
            return Ok(Queued::Duplicate {
                id: old_id,
                expires_at,
                result,
            });
        }
        let now = now_ms();
        let expires_at = now + ttl_s * 1000;
        c.execute(
            "INSERT INTO commands(notif_key,text,created_at,device,command_id,request_id,expires_at) \
             VALUES(?,?,?,?,?,?,?)",
            params![key, text, now, device, id, request_id, expires_at],
        )?;
        Ok(Queued::New {
            id: id.to_string(),
            expires_at,
        })
    })
}

/// Hands out pending commands under a lease. Atomic leases prevent concurrent drains; a lost
/// response is retried after the lease.
pub fn claim(c: &Connection, device: &str) -> Sql<Vec<Value>> {
    immediate(c, || {
        let now = now_ms();
        c.execute(
            "UPDATE commands SET acked=1,result='expired',acked_at=? \
             WHERE acked=0 AND device=? AND expires_at<=?",
            params![now, device, now],
        )?;
        let rows: Vec<(i64, Value)> = c
            .prepare(
                "SELECT id, command_id, device, notif_key, text, expires_at, attempts FROM commands \
                 WHERE device=? AND acked=0 AND expires_at>? AND lease_until<=? AND command_id IS NOT NULL \
                 ORDER BY id LIMIT 20",
            )?
            .query_map(params![device, now, now], |r| {
                Ok((
                    r.get::<_, i64>(0)?,
                    json!({"id": r.get::<_, String>(1)?, "device": r.get::<_, Option<String>>(2)?,
                           "key": r.get::<_, Option<String>>(3)?, "text": r.get::<_, Option<String>>(4)?,
                           "expires_at": r.get::<_, Option<i64>>(5)?,
                           "attempt": r.get::<_, Option<i64>>(6)?.unwrap_or(0) + 1}),
                ))
            })?
            .collect::<Sql<_>>()?;
        let mut out = Vec::with_capacity(rows.len());
        for (id, command) in rows {
            c.execute(
                "UPDATE commands SET lease_until=?,attempts=attempts+1 WHERE id=?",
                params![now + LEASE_MS, id],
            )?;
            out.push(command);
        }
        Ok(out)
    })
}

pub enum Acked {
    NotFound,
    AlreadyTerminal(Option<String>),
    Recorded { terminal: bool },
}

pub fn ack(c: &Connection, device: &str, command_id: &str, result: &str) -> Sql<Acked> {
    immediate(c, || {
        let row: Option<AckTarget> = c
            .query_row(
                "SELECT id, acked, result, notif_key, text FROM commands WHERE command_id=? AND device=?",
                params![command_id, device],
                |r| Ok((r.get(0)?, r.get::<_, Option<i64>>(1)?.unwrap_or(0), r.get(2)?, r.get(3)?, r.get(4)?)),
            )
            .optional()?;
        let Some((id, acked, old_result, notif_key, text)) = row else {
            return Ok(Acked::NotFound);
        };
        if acked != 0 {
            return Ok(Acked::AlreadyTerminal(old_result));
        }
        let now = now_ms();
        let terminal = TERMINAL.contains(&result);
        c.execute(
            "UPDATE commands SET acked=?,result=?,acked_at=?,lease_until=? WHERE id=?",
            params![
                i64::from(terminal),
                result,
                now,
                if terminal { 0 } else { now + RETRY_MS },
                id
            ],
        )?;
        if result == "intent_sent" {
            let sent = SentReply {
                device: Some(device.to_string()),
                notif_key,
                text,
                command_id: command_id.to_string(),
            };
            record_reply(c, &sent, now)?;
        }
        Ok(Acked::Recorded { terminal })
    })
}

/// State of one command. An unacknowledged command past its TTL is closed as `expired` here too
/// (spec D-1): without it a caller sees `pending` forever while the phone is disconnected.
pub fn command(c: &Connection, command_id: &str) -> Sql<Option<Value>> {
    immediate(c, || {
        let now = now_ms();
        c.execute(
            "UPDATE commands SET acked=1,result='expired',acked_at=? \
             WHERE command_id=? AND acked=0 AND expires_at<=?",
            params![now, command_id, now],
        )?;
        c.query_row(
            "SELECT command_id, device, notif_key, text, result, acked, attempts FROM commands WHERE command_id=?",
            [command_id],
            |r| {
                let result: Option<String> = r.get(4)?;
                let acked = r.get::<_, Option<i64>>(5)?.unwrap_or(0) != 0;
                // Terminal results map 1:1; `intent_unknown` stays `unknown` (reporting it as
                // delivered was read as success by callers).
                let status = match result.as_deref() {
                    Some("intent_sent") => "sent",
                    Some("failed" | "canceled" | "unsupported" | "expired") => "failed",
                    _ if acked => "unknown",
                    _ => "pending",
                };
                Ok(json!({"id": r.get::<_, Option<String>>(0)?, "device": r.get::<_, Option<String>>(1)?,
                          "key": r.get::<_, Option<String>>(2)?, "text": r.get::<_, Option<String>>(3)?,
                          "status": status, "result": result, "acked": acked,
                          "attempts": r.get::<_, Option<i64>>(6)?}))
            },
        )
        .optional()
    })
}

pub enum Annotated {
    Ok,
    MessageNotFound,
}

pub fn annotate(
    c: &Connection,
    message_id: i64,
    kind: &str,
    path: &str,
    text: Option<&str>,
) -> Sql<Annotated> {
    let exists = c
        .query_row(
            "SELECT 1 FROM messages WHERE id=?",
            [message_id],
            |_| Ok(()),
        )
        .optional()?
        .is_some();
    if !exists {
        return Ok(Annotated::MessageNotFound);
    }
    c.execute(
        "INSERT INTO annotations(message_id,kind,path,text,created_at) VALUES(?,?,?,?,?) \
         ON CONFLICT(message_id,kind,path) DO UPDATE SET text=excluded.text",
        params![message_id, kind, path, text, now_s()],
    )?;
    Ok(Annotated::Ok)
}

pub fn set_cache_status(c: &Connection, device: &str, restored: i64) -> Sql<()> {
    c.execute(
        "INSERT OR REPLACE INTO meta(key,value) VALUES(?,?)",
        params![
            format!("cache_status:{device}"),
            json!({"restored": restored, "at": now_s()}).to_string()
        ],
    )?;
    Ok(())
}

pub fn counts(c: &Connection) -> Sql<(i64, i64)> {
    Ok((
        c.query_row("SELECT COUNT(*) FROM messages", [], |r| r.get(0))?,
        c.query_row("SELECT COUNT(*) FROM commands WHERE acked=0", [], |r| {
            r.get(0)
        })?,
    ))
}
