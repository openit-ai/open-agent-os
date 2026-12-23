//! What the MCP tools do: read the relay through the allowlist, queue explicit replies durably.
//! No app database, LOCO, model or Kakao API access.

use crate::client::{RelayClient, RelayError, query};
use crate::policy::{Chat, Policy};
use crate::util::{self, agent_name};
use serde_json::{Map, Value, json};
use std::collections::{HashMap, VecDeque};
use std::path::{Path, PathBuf};

type Row = Map<String, Value>;
type Outcome = Result<Value, RelayError>;

const REQUIRED: [&str; 8] = [
    "id",
    "device",
    "key",
    "sender",
    "room",
    "body",
    "time",
    "received_at",
];
const TEXT_FIELDS: [&str; 5] = ["device", "key", "sender", "room", "body"];
const OBSERVED_MAX: usize = 2000;
const MAX_ID: i64 = i64::MAX;

fn invalid(field: &str, low: i64, high: i64) -> RelayError {
    RelayError::new("invalid_argument")
        .with("field", json!(field))
        .with("minimum", json!(low))
        .with("maximum", json!(high))
}

fn bounded(value: i64, field: &str, low: i64, high: i64) -> Result<(), RelayError> {
    if (low..=high).contains(&value) {
        Ok(())
    } else {
        Err(invalid(field, low, high))
    }
}

fn text_of<'a>(row: &'a Row, name: &str) -> Option<&'a str> {
    row.get(name).and_then(Value::as_str)
}

fn truthy(value: Option<&Value>) -> bool {
    match value {
        Some(Value::Bool(b)) => *b,
        Some(Value::Number(n)) => n.as_f64() != Some(0.0),
        Some(Value::String(s)) => !s.is_empty(),
        _ => false,
    }
}

/// Messages the caller has seen in this session, by id (needed to reply to one).
#[derive(Default)]
struct Observed {
    rows: HashMap<i64, Row>,
    order: VecDeque<i64>,
}

impl Observed {
    fn insert(&mut self, id: i64, row: Row) {
        if self.rows.insert(id, row).is_none() {
            self.order.push_back(id);
        }
    }

    fn trim(&mut self) {
        while self.rows.len() > OBSERVED_MAX {
            match self.order.pop_front() {
                Some(id) => self.rows.remove(&id),
                None => break,
            };
        }
    }
}

pub struct KakaoService {
    client: RelayClient,
    policy_path: PathBuf,
    state_dir: PathBuf,
    observed: Observed,
}

impl KakaoService {
    pub fn new(client: RelayClient, policy_path: PathBuf, state_dir: PathBuf) -> Self {
        KakaoService {
            client,
            policy_path,
            state_dir,
            observed: Observed::default(),
        }
    }

    /// The policy as of now (re-read on every call) and why it is empty, if it is.
    fn policy(&self) -> (Policy, Option<String>) {
        match Policy::load(&self.policy_path) {
            Ok(policy) => (policy, None),
            Err(reason) => (Policy::default(), Some(reason)),
        }
    }

    /// Only the fields callers may rely on; relay internals are not passed through.
    fn clean(row: &Row) -> Row {
        let mut clean = Row::new();
        for name in REQUIRED {
            clean.insert(
                name.to_string(),
                row.get(name).cloned().unwrap_or(Value::Null),
            );
        }
        if let Some(path) = text_of(row, "media_path").filter(|p| !p.is_empty()) {
            clean.insert("media_path".into(), json!(path));
        }
        clean.insert("truncated".into(), json!(truthy(row.get("truncated"))));
        // Speaker identity: sender_key separates people sharing a display name; is_self marks this
        // agent account's own messages; is_group marks group chats.
        for name in ["chat_id", "sender_key"] {
            if let Some(value) = text_of(row, name).filter(|v| !v.is_empty()) {
                clean.insert(name.into(), json!(value));
            }
        }
        clean.insert("is_self".into(), json!(truthy(row.get("is_self"))));
        // Photo descriptions from the enricher; the path is what share_file takes.
        if let Some(notes) = row
            .get("annotations")
            .and_then(Value::as_array)
            .filter(|n| !n.is_empty())
        {
            let attachments: Vec<Value> = notes
                .iter()
                .filter_map(Value::as_object)
                .map(|a| json!({"kind": a.get("kind"), "path": a.get("path"), "text": a.get("text")}))
                .collect();
            clean.insert("attachments".into(), Value::Array(attachments));
        }
        clean.insert("is_group".into(), json!(truthy(row.get("is_group"))));
        clean
    }

    fn well_formed(row: &Row) -> bool {
        REQUIRED.iter().all(|k| row.contains_key(*k))
            && TEXT_FIELDS
                .iter()
                .all(|k| row.get(*k).is_some_and(Value::is_string))
    }

    pub fn status(&self) -> Value {
        let (policy, reason) = self.policy();
        match self.client.get("/api/kakao/status") {
            Err(error) => error.failure(),
            Ok(relay) => {
                // Only known operational fields, never raw relay diagnostics.
                let mut safe = Row::new();
                for name in [
                    "ok",
                    "status",
                    "version",
                    "device_count",
                    "message_count",
                    "pending_commands",
                ] {
                    if let Some(value) = relay.get(name) {
                        let plain = value.is_boolean() || value.is_i64() || value.is_u64();
                        if plain || (["status", "version"].contains(&name) && value.is_string()) {
                            safe.insert(name.to_string(), value.clone());
                        }
                    }
                }
                let mut policy_info = json!({"configured_chats": policy.chats.len(), "reply_enabled": policy.reply_enabled});
                if let Some(reason) = reason {
                    policy_info["error"] = json!(reason);
                }
                json!({"ok": relay.get("ok") != Some(&Value::Bool(false)), "relay": safe, "policy": policy_info,
                       "coverage": "official_app_notifications_only", "history_complete": false})
            }
        }
    }

    pub fn list_rooms(&self) -> Value {
        let (policy, _) = self.policy();
        let rooms: Vec<Value> = policy
            .chats
            .iter()
            .map(|c| {
                let speakers = if c.everyone { json!("all") } else { json!(c.senders) };
                let auto_reply = if policy.reply_enabled { c.reply.as_deref().unwrap_or("all") } else { "off" };
                json!({"device": c.device, "room": c.room, "chat_id": c.chat_id, "speakers": speakers, "auto_reply": auto_reply})
            })
            .collect();
        json!({"ok": true, "rooms": rooms, "coverage": "official_app_notifications_only"})
    }

    pub fn list_messages(&mut self, since: i64, limit: i64) -> Value {
        self.try_list_messages(since, limit)
            .unwrap_or_else(|e| e.failure())
    }

    fn try_list_messages(&mut self, since: i64, limit: i64) -> Outcome {
        bounded(since, "since", 0, MAX_ID)?;
        bounded(limit, "limit", 1, 200)?;
        let (policy, _) = self.policy();
        if policy.chats.is_empty() {
            return Ok(
                json!({"ok": true, "messages": [], "next_since": since, "has_more": false,
                             "policy_blocked": true, "history_complete": false}),
            );
        }
        let raw = self.client.get(&format!(
            "/api/kakao/messages?{}",
            query(&[("since", since.to_string()), ("limit", limit.to_string())])
        ))?;
        let ordered = || {
            RelayError::new("relay_schema_error")
                .with("expected", json!("rows ordered by increasing integer id"))
        };
        let rows = raw
            .get("messages")
            .and_then(Value::as_array)
            .filter(|rows| rows.len() as i64 <= limit)
            .ok_or_else(|| {
                RelayError::new("relay_schema_error")
                    .with("expected", json!("messages array within requested limit"))
            })?;
        let (mut allowed, mut last, mut skipped) = (Vec::new(), since, 0);
        for row in rows {
            let row = row.as_object().ok_or_else(ordered)?;
            let id = row
                .get("id")
                .filter(|v| v.is_i64())
                .and_then(Value::as_i64)
                .filter(|id| *id > last)
                .ok_or_else(ordered)?;
            last = id;
            if !Self::well_formed(row) {
                skipped += 1; // dropped (never allowlisted) but the cursor still advances
                continue;
            }
            if policy.allows(row) {
                allowed.push((id, Self::clean(row)));
            }
        }
        for (id, row) in &allowed {
            self.observed.insert(*id, row.clone());
        }
        self.observed.trim();
        let messages: Vec<Value> = allowed
            .into_iter()
            .map(|(_, row)| Value::Object(row))
            .collect();
        Ok(
            json!({"ok": true, "messages": messages, "next_since": last, "malformed_skipped": skipped,
                  "has_more": rows.len() as i64 == limit, "history_complete": false,
                  "coverage": "allowlisted_official_app_notifications",
                  "cursor_note": "has_more is conservative; advance next_since even when filtered messages are empty"}),
        )
    }

    /// Messages of one allowlisted room in `[start_ms, end_ms)`, oldest first, with speakers.
    pub fn get_transcript(
        &mut self,
        room: &str,
        start_ms: i64,
        end_ms: i64,
        device: Option<&str>,
        limit: i64,
    ) -> Value {
        self.try_transcript(room, start_ms, end_ms, device, limit)
            .unwrap_or_else(|e| e.failure())
    }

    fn try_transcript(
        &mut self,
        room: &str,
        start_ms: i64,
        end_ms: i64,
        device: Option<&str>,
        limit: i64,
    ) -> Outcome {
        bounded(start_ms, "start_ms", 0, 1 << 53)?;
        bounded(end_ms, "end_ms", 0, 1 << 53)?;
        bounded(limit, "limit", 1, 5000)?;
        if room.is_empty() || end_ms <= start_ms {
            return Err(
                RelayError::new("invalid_argument").with("field", json!("room/start_ms/end_ms"))
            );
        }
        let (policy, _) = self.policy();
        let targets: Vec<&Chat> = policy
            .chats
            .iter()
            .filter(|c| c.named(room) && device.is_none_or(|d| c.device == d))
            .collect();
        let Some(first) = targets.first() else {
            return Err(
                RelayError::new("room_not_allowlisted").with("next_action", json!("list_rooms"))
            );
        };
        let ordered = || {
            RelayError::new("relay_schema_error")
                .with("expected", json!("rows ordered by increasing integer id"))
        };
        let cap = usize::try_from(limit).unwrap_or(0);
        let (mut rows, mut skipped, mut truncated): (Vec<Row>, i64, bool) = (Vec::new(), 0, false);
        for chat in &targets {
            let mut since = 0;
            loop {
                let scope = match &chat.chat_id {
                    Some(id) => ("chat_id", id.clone()),
                    None => ("room", chat.room.clone()),
                };
                let page = self.client.get(&format!(
                    "/api/kakao/messages?{}",
                    query(&[
                        ("since", since.to_string()),
                        ("limit", "200".to_string()),
                        ("device", chat.device.clone()),
                        ("from", start_ms.to_string()),
                        ("to", end_ms.to_string()),
                        scope,
                    ])
                ))?;
                let page = page
                    .get("messages")
                    .and_then(Value::as_array)
                    .ok_or_else(|| {
                        RelayError::new("relay_schema_error")
                            .with("expected", json!("messages array"))
                    })?;
                for row in page {
                    let row = row.as_object().ok_or_else(ordered)?;
                    since = row
                        .get("id")
                        .filter(|v| v.is_i64())
                        .and_then(Value::as_i64)
                        .filter(|id| *id > since)
                        .ok_or_else(ordered)?;
                    if !Self::well_formed(row) {
                        skipped += 1;
                        continue;
                    }
                    if policy.allows(row) {
                        rows.push(Self::clean(row));
                    }
                }
                if page.len() < 200 || rows.len() >= cap {
                    break;
                }
            }
            if rows.len() >= cap {
                truncated = true;
                break;
            }
        }
        let key = |r: &Row| {
            (
                r.get("time").and_then(Value::as_i64).unwrap_or(0),
                r.get("id").and_then(Value::as_i64).unwrap_or(0),
            )
        };
        rows.sort_by_key(key);
        rows.truncate(cap);
        for row in &rows {
            if let Some(id) = row.get("id").and_then(Value::as_i64) {
                self.observed.insert(id, row.clone());
            }
        }
        let agent = agent_name();
        let mut speakers: Vec<String> = rows
            .iter()
            .map(|r| {
                if truthy(r.get("is_self")) {
                    agent.clone()
                } else {
                    text_of(r, "sender").unwrap_or("").to_string()
                }
            })
            .collect();
        speakers.sort_unstable();
        speakers.dedup();
        for row in &mut rows {
            // Show the policy label, not the sender-derived name of old rows.
            row.insert("room".into(), json!(first.room));
        }
        Ok(
            json!({"ok": true, "room": first.room, "chat_id": first.chat_id, "agent_name": agent,
                  "start_ms": start_ms, "end_ms": end_ms, "message_count": rows.len(), "speakers": speakers,
                  "messages": rows, "truncated": truncated, "malformed_skipped": skipped, "history_complete": false,
                  "coverage_note": "Only messages the phone showed as notifications. Rooms with notifications off, or open on the phone, are missing."}),
        )
    }

    /// Text and speaker search in allowlisted rooms, newest first.
    pub fn search_messages(
        &self,
        text: &str,
        room: Option<&str>,
        start_ms: Option<i64>,
        end_ms: Option<i64>,
        limit: i64,
    ) -> Value {
        self.try_search(text, room, start_ms, end_ms, limit)
            .unwrap_or_else(|e| e.failure())
    }

    fn try_search(
        &self,
        text: &str,
        room: Option<&str>,
        start_ms: Option<i64>,
        end_ms: Option<i64>,
        limit: i64,
    ) -> Outcome {
        let text = text.trim();
        if !(1..=100).contains(&text.chars().count()) {
            return Err(RelayError::new("invalid_argument")
                .with("field", json!("query"))
                .with("detail", json!("1..100 characters")));
        }
        bounded(limit, "limit", 1, 200)?;
        let (policy, _) = self.policy();
        let chats: Vec<&Chat> = policy
            .chats
            .iter()
            .filter(|c| c.chat_id.is_some() && room.is_none_or(|r| c.named(r)))
            .collect();
        if room.is_some() && chats.is_empty() {
            return Err(
                RelayError::new("room_not_allowlisted").with("next_action", json!("list_rooms"))
            );
        }
        let mut hits: Vec<Row> = Vec::new();
        for chat in chats {
            let mut params = vec![
                ("q", text.to_string()),
                ("limit", limit.to_string()),
                ("chat_id", chat.chat_id.clone().unwrap_or_default()),
                ("device", chat.device.clone()),
            ];
            if let Some(from) = start_ms {
                params.push(("from", from.to_string()));
            }
            if let Some(to) = end_ms {
                params.push(("to", to.to_string()));
            }
            let found = self
                .client
                .get(&format!("/api/kakao/search?{}", query(&params)))?;
            let rows = found
                .get("messages")
                .and_then(Value::as_array)
                .ok_or_else(|| {
                    RelayError::new("relay_schema_error").with("expected", json!("messages array"))
                })?;
            for row in rows.iter().filter_map(Value::as_object) {
                let mut row = row.clone();
                for (alias, column) in [
                    ("key", "notif_key"),
                    ("body", "text"),
                    ("time", "posted_at"),
                ] {
                    let value = row.get(column).cloned().unwrap_or(Value::Null);
                    row.insert(alias.to_string(), value);
                }
                if !TEXT_FIELDS
                    .iter()
                    .all(|k| row.get(*k).is_some_and(Value::is_string))
                    || !policy.allows(&row)
                {
                    continue;
                }
                let mut clean = Self::clean(&row);
                clean.insert("room".into(), json!(chat.room));
                hits.push(clean);
            }
        }
        let key = |r: &Row| {
            (
                r.get("time").and_then(Value::as_i64).unwrap_or(0),
                r.get("id").and_then(Value::as_i64).unwrap_or(0),
            )
        };
        hits.sort_by_key(|r| std::cmp::Reverse(key(r)));
        hits.truncate(usize::try_from(limit).unwrap_or(0));
        let agent = agent_name();
        for hit in &mut hits {
            let speaker = if truthy(hit.get("is_self")) {
                agent.clone()
            } else {
                text_of(hit, "sender").unwrap_or("").to_string()
            };
            hit.insert("speaker".into(), json!(speaker));
        }
        Ok(
            json!({"ok": true, "query": text, "count": hits.len(), "messages": hits,
                  "match": "substring (3+ chars full-text, shorter plain contains)"}),
        )
    }

    fn operation_path(&self, operation_id: &str) -> Result<PathBuf, RelayError> {
        let valid = (1..=100).contains(&operation_id.len())
            && operation_id
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-');
        if valid {
            Ok(self.state_dir.join(format!("{operation_id}.json")))
        } else {
            Err(RelayError::new("invalid_operation_id"))
        }
    }

    /// Queues explicit approved text to an observed, exactly allowlisted notification target.
    ///
    /// The intent is written to disk BEFORE the network call, so a lost response or a dead process
    /// can never dispatch the same reply twice.
    pub fn reply_message(
        &mut self,
        message_id: i64,
        room: &str,
        sender: &str,
        text: &str,
        operation_id: &str,
        confirmed: bool,
    ) -> Value {
        match self.try_reply(message_id, room, sender, text, operation_id, confirmed) {
            Ok(value) => value,
            Err(ReplyFail::Relay(error)) => error.failure(),
            Err(ReplyFail::Journal) => RelayError::new("operation_journal_error")
                .with("next_action", json!("do not resend"))
                .failure(),
        }
    }

    fn try_reply(
        &mut self,
        message_id: i64,
        room: &str,
        sender: &str,
        text: &str,
        operation_id: &str,
        confirmed: bool,
    ) -> Result<Value, ReplyFail> {
        use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt};
        let (policy, _) = self.policy();
        if !policy.reply_enabled {
            return Err(RelayError::new("reply_disabled").into());
        }
        if !confirmed {
            return Err(RelayError::new("explicit_user_approval_required").into());
        }
        bounded(message_id, "message_id", 1, MAX_ID)?;
        if text.trim().is_empty() || text.len() > 8000 {
            return Err(RelayError::new("invalid_text")
                .with("maximum_utf8_bytes", json!(8000))
                .into());
        }
        let path = self.operation_path(operation_id)?;
        // Same text as Python's json.dumps([message_id, room, sender, text], ensure_ascii=False):
        // journals written by either implementation carry the same digest.
        let digest = util::sha256_hex(
            format!(
                "[{message_id}, {}, {}, {}]",
                json!(room),
                json!(sender),
                json!(text)
            )
            .as_bytes(),
        );
        std::fs::DirBuilder::new()
            .recursive(true)
            .mode(0o700)
            .create(&self.state_dir)
            .map_err(|_| ReplyFail::Journal)?;
        let lock = std::fs::OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .mode(0o600)
            .custom_flags(libc::O_NOFOLLOW)
            .open(self.state_dir.join(".lock"))
            .map_err(|_| ReplyFail::Journal)?;
        lock.lock().map_err(|_| ReplyFail::Journal)?;
        let mut record = if path.exists() {
            let record = read_record(&path)?;
            if text_of(&record, "digest") != Some(&digest) {
                return Err(RelayError::new("operation_id_conflict").into());
            }
            if !policy.allows(&record) {
                return Err(RelayError::new("target_not_allowlisted").into());
            }
            if let Some(command_id) = record.get("command_id").filter(|v| truthy(Some(v))) {
                return Ok(
                    json!({"ok": true, "operation_id": operation_id, "command_id": command_id,
                                 "outcome": record.get("outcome").ok_or(ReplyFail::Journal)?, "sent": false,
                                 "duplicate_suppressed": true,
                                 "next_action": "reply_result only; never resend with a new operation_id"}),
                );
            }
            // No command id: the first POST's outcome is unknown. The relay keys commands on
            // (device, request_id = operation_id), so posting again returns the original command.
            record
        } else {
            let row = self.observed.rows.get(&message_id).ok_or_else(|| {
                RelayError::new("message_not_observed").with(
                    "next_action",
                    json!("list_messages in this MCP session first"),
                )
            })?;
            let matches = text_of(row, "room") == Some(room)
                && text_of(row, "sender") == Some(sender)
                && text_of(row, "key").is_some_and(|k| !k.is_empty());
            if !matches || !policy.allows(row) {
                return Err(RelayError::new("target_not_allowlisted_or_mismatch").into());
            }
            let mut record = Row::new();
            for name in ["device", "key", "room", "sender"] {
                record.insert(
                    name.to_string(),
                    row.get(name).cloned().unwrap_or(Value::Null),
                );
            }
            // The room id decides admission when the policy names one; keep it with the target.
            if let Some(chat_id) = row.get("chat_id") {
                record.insert("chat_id".into(), chat_id.clone());
            }
            record.insert("digest".into(), json!(digest));
            record.insert("message_id".into(), json!(message_id));
            record.insert("outcome".into(), json!("unknown"));
            write_record(&path, &record)?;
            record
        };
        let payload = json!({"device": record.get("device"), "key": record.get("key"), "text": text,
                             "approved": true, "request_id": operation_id, "ttl": 120});
        let posted = self
            .client
            .post("/api/kakao/reply", &payload)
            .and_then(|response| {
                response
                    .get("id")
                    .and_then(Value::as_str)
                    .filter(|id| !id.is_empty())
                    .map(str::to_string)
                    .ok_or_else(|| {
                        RelayError::new("relay_schema_error")
                            .with("expected", json!("command id string"))
                    })
            });
        match posted {
            Ok(command_id) => {
                record.insert("command_id".into(), json!(command_id));
                record.insert("outcome".into(), json!("queued"));
                write_record(&path, &record)?;
                Ok(
                    json!({"ok": true, "operation_id": operation_id, "command_id": command_id, "outcome": "queued",
                          "sent": false, "next_action": "reply_result; queued is not delivery"}),
                )
            }
            Err(error) => {
                let mut failed = error.failure();
                failed["operation_id"] = json!(operation_id);
                failed["outcome"] = json!("unknown");
                failed["sent"] = json!(false);
                failed["next_action"] = json!(
                    "retry reply_message with the SAME operation_id (relay deduplicates it); never use a new operation_id for this text"
                );
                Ok(failed)
            }
        }
    }

    pub fn reply_result(&self, operation_id: &str) -> Value {
        match self.try_result(operation_id) {
            Ok(value) => value,
            Err(ReplyFail::Relay(error)) => error.failure(),
            Err(ReplyFail::Journal) => RelayError::new("operation_journal_error").failure(),
        }
    }

    fn try_result(&self, operation_id: &str) -> Result<Value, ReplyFail> {
        let path = self.operation_path(operation_id)?;
        if !path.exists() {
            return Err(RelayError::new("operation_not_found").into());
        }
        let record = read_record(&path)?;
        if !self.policy().0.allows(&record) {
            return Err(RelayError::new("target_not_allowlisted").into());
        }
        let Some(command_id) = text_of(&record, "command_id") else {
            return Ok(
                json!({"ok": true, "operation_id": operation_id, "outcome": "unknown", "sent": false,
                             "next_action": "reply_message again with the SAME operation_id and text; it is deduplicated"}),
            );
        };
        let response = self.client.get(&format!(
            "/api/kakao/command?{}",
            query(&[("id", command_id.to_string())])
        ))?;
        let command = response
            .get("command")
            .and_then(Value::as_object)
            .filter(|c| {
                text_of(c, "id") == Some(command_id)
                    && c.get("device") == record.get("device")
                    && c.get("key") == record.get("key")
            })
            .ok_or_else(|| {
                RelayError::new("relay_schema_error")
                    .with("expected", json!("command matching id/device/key"))
            })?;
        let status = text_of(command, "status")
            .filter(|s| {
                [
                    "pending",
                    "queued",
                    "delivered",
                    "sent",
                    "failed",
                    "expired",
                    "unknown",
                ]
                .contains(s)
            })
            .ok_or_else(|| {
                RelayError::new("relay_schema_error")
                    .with("expected", json!("known command status"))
            })?;
        Ok(
            json!({"ok": true, "operation_id": operation_id, "command_id": command_id, "delivery_status": status,
                  "sent": status == "sent", "recipient_read": null,
                  "ack_note": "Android action acknowledgement only, not Kakao server ACK or recipient read"}),
        )
    }

    /// Whether one of the policy's `owner_names` has spoken in that room (else nothing is posted there).
    fn owner_present(&self, policy: &Policy, chat: &Chat) -> Result<bool, RelayError> {
        if policy.owners.is_empty() {
            return Ok(true);
        }
        let Some(chat_id) = &chat.chat_id else {
            return Ok(chat.senders.iter().any(|s| policy.owners.contains(s)));
        };
        let info = self.client.get(&format!(
            "/api/kakao/chat?{}",
            query(&[
                ("chat_id", chat_id.clone()),
                ("device", chat.device.clone())
            ])
        ))?;
        Ok(info
            .get("speakers")
            .and_then(Value::as_array)
            .is_some_and(|speakers| {
                speakers
                    .iter()
                    .filter_map(Value::as_str)
                    .any(|s| policy.owners.iter().any(|o| o == s))
            }))
    }

    /// Posts text into an allowlisted room as an inline reply to that room's latest notification.
    pub fn post_to_room(
        &mut self,
        room: &str,
        text: &str,
        operation_id: &str,
        confirmed: bool,
    ) -> Value {
        match self.post_target(room) {
            Err(error) => error.failure(),
            Ok(row) => {
                let id = row.get("id").and_then(Value::as_i64).unwrap_or(0);
                let (target_room, target_sender) = (
                    text_of(&row, "room").unwrap_or("").to_string(),
                    text_of(&row, "sender").unwrap_or("").to_string(),
                );
                self.observed.insert(id, row);
                self.reply_message(
                    id,
                    &target_room,
                    &target_sender,
                    text,
                    operation_id,
                    confirmed,
                )
            }
        }
    }

    fn post_target(&self, room: &str) -> Result<Row, RelayError> {
        let (policy, _) = self.policy();
        let chat = policy.chats.iter().find(|c| c.named(room)).ok_or_else(|| {
            RelayError::new("room_not_allowlisted").with("next_action", json!("list_rooms"))
        })?;
        let chat_id = chat
            .chat_id
            .as_ref()
            .ok_or_else(|| RelayError::new("room_has_no_chat_id"))?;
        if !self.owner_present(&policy, chat)? {
            return Err(RelayError::new("owner_absent").with(
                "detail",
                json!("record-only room: the owner has not spoken here"),
            ));
        }
        let info = self.client.get(&format!(
            "/api/kakao/chat?{}",
            query(&[
                ("chat_id", chat_id.clone()),
                ("device", chat.device.clone())
            ])
        ))?;
        let latest = info
            .get("latest")
            .and_then(Value::as_object)
            .filter(|l| text_of(l, "notif_key").is_some_and(|k| !k.is_empty()))
            .ok_or_else(|| {
                RelayError::new("no_recent_notification").with(
                    "detail",
                    json!("inline reply needs a recent notification from this room"),
                )
            })?;
        let mut row = Row::new();
        for (name, column) in [
            ("id", "id"),
            ("device", "device"),
            ("key", "notif_key"),
            ("room", "room"),
            ("sender", "sender"),
        ] {
            row.insert(
                name.to_string(),
                latest.get(column).cloned().unwrap_or(Value::Null),
            );
        }
        row.insert("chat_id".into(), json!(chat_id));
        Ok(row)
    }
}

enum ReplyFail {
    Relay(RelayError),
    /// The operation journal could not be read or written: never resend.
    Journal,
}

impl From<RelayError> for ReplyFail {
    fn from(error: RelayError) -> Self {
        ReplyFail::Relay(error)
    }
}

fn read_record(path: &Path) -> Result<Row, ReplyFail> {
    let text = std::fs::read_to_string(path).map_err(|_| ReplyFail::Journal)?;
    match serde_json::from_str(&text) {
        Ok(Value::Object(mut record)) if record.contains_key("digest") => {
            // Journals written before the room id was recorded: derive it from the notification key,
            // otherwise a room the policy names by id is never recognised again.
            if !record.contains_key("chat_id")
                && let Some(chat_id) = text_of(&record, "key").and_then(util::chat_id_of)
            {
                record.insert("chat_id".into(), json!(chat_id));
            }
            Ok(record)
        }
        _ => Err(ReplyFail::Journal),
    }
}

fn write_record(path: &Path, record: &Row) -> Result<(), ReplyFail> {
    util::write_private(
        path,
        Value::Object(record.clone()).to_string().as_bytes(),
        true,
    )
    .map_err(|_| ReplyFail::Journal)
}
