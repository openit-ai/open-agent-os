//! KakaoTalk ↔ Hermes bridge (docs/spec/kakao-bridge.md).
//!
//! Messages that arrived as KakaoTalk notifications are handed to a Hermes session and the answer
//! goes back to the same room as an inline reply.
//! - The relay is loopback only.
//! - Rooms and senders that the policy does not allow are never processed (fail closed).
//! - Old notifications, the agent's own messages and empty bodies are skipped.
//! - Message and reply text never reach the log; only ids, timings and outcomes do.

use crate::client::{RelayClient, RelayError, query};
use crate::proc;
use crate::util::{self, agent_name, chat_id_of, josa, now_f64, photo_count, room_label};
use serde_json::{Map, Value, json};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{Duration, Instant};

type Msg = Map<String, Value>;

/// Seconds. Older notifications are not answered.
const MAX_AGE: f64 = 300.0;
/// Longest combined KakaoTalk text handed to Hermes (characters).
const MAX_INPUT: usize = 4000;
/// Longest reply (characters); longer answers are cut so KakaoTalk does not truncate them.
const MAX_REPLY: usize = 900;
/// Pause between polls when the relay answers at once (seconds).
const POLL: f64 = 0.4;
/// Short pause that folds a burst of messages into one turn (seconds).
const BURST: f64 = 0.7;
const HERMES_LIMIT: Duration = Duration::from_secs(180);
const KAKAO_CONTENTS: &str = "/sdcard/Android/data/com.kakao.talk/contents";
/// Smaller cache files are thumbnails and icons.
const MIN_MEDIA_BYTES: u64 = 20_000;
const MAX_FILES: usize = 3;
/// A photo stays attached to follow-up questions in the same room this long (seconds).
const RECENT_MEDIA_S: f64 = 180.0;
/// The same notification key and text within this window is one message (seconds).
const SIG_WINDOW_S: f64 = 120.0;
const HISTORY_MAX: usize = 9999;

pub struct Config {
    pub relay_url: String,
    pub key: String,
    pub policy: PathBuf,
    pub state: PathBuf,
    pub hermes: PathBuf,
    pub adb: String,
    /// adb serial of the phone; without it adb's only connected device is used.
    pub serial: Option<String>,
    pub media_dir: PathBuf,
    /// `KAKAO_OWNER_TITLE`: how the owner is addressed in private, never to be used in group rooms.
    pub owner_title: Option<String>,
}

impl Config {
    pub fn from_env() -> Option<Config> {
        let state = util::state_dir();
        Some(Config {
            relay_url: util::env_nonempty("KAKAO_RELAY_URL")
                .unwrap_or_else(|| format!("http://127.0.0.1:{}", util::DEFAULT_PORT)),
            key: util::load_relay_key()?,
            policy: util::env_path("KAKAOTALK_POLICY", state.join("kakaotalk-policy.json")),
            state: util::env_path(
                "KAKAOTALK_BRIDGE_STATE",
                state.join("kakaotalk-bridge.json"),
            ),
            hermes: util::env_path(
                "KAKAO_HERMES_BIN",
                util::home().join(".local").join("bin").join("hermes"),
            ),
            adb: util::env_nonempty("KAKAO_ADB_BIN").unwrap_or_else(|| "adb".to_string()),
            serial: util::env_nonempty("KAKAO_DEVICE_SERIAL"),
            media_dir: util::env_path("KAKAO_RELAY_MEDIA_DIR", state.join("kakao-media")),
            owner_title: util::env_nonempty("KAKAO_OWNER_TITLE"),
        })
    }
}

fn log(text: &str) {
    let (_, _, _, hour, minute, second) = util::kst(util::now_ms());
    println!("{hour:02}:{minute:02}:{second:02} {text}");
}

fn text<'a>(msg: &'a Msg, name: &str) -> Option<&'a str> {
    msg.get(name).and_then(Value::as_str)
}

/// Python truthiness of a JSON value (flags arrive as 0/1 from the relay, booleans from tests).
fn truthy(value: Option<&Value>) -> bool {
    match value {
        None | Some(Value::Null) => false,
        Some(Value::Bool(b)) => *b,
        Some(Value::Number(n)) => n.as_f64() != Some(0.0),
        Some(Value::String(s)) => !s.is_empty(),
        Some(Value::Array(a)) => !a.is_empty(),
        Some(Value::Object(o)) => !o.is_empty(),
    }
}

fn id_of(msg: &Msg) -> i64 {
    msg.get("id").and_then(Value::as_i64).unwrap_or(0)
}

fn ids(items: &[&Msg]) -> String {
    format!(
        "[{}]",
        items
            .iter()
            .map(|m| id_of(m).to_string())
            .collect::<Vec<_>>()
            .join(", ")
    )
}

fn body_of(msg: &Msg) -> &str {
    text(msg, "body").unwrap_or("").trim()
}

fn key_of(msg: &Msg) -> Option<&str> {
    text(msg, "key")
        .or_else(|| text(msg, "notif_key"))
        .filter(|k| !k.is_empty())
}

fn chat_of_msg(msg: &Msg) -> Option<String> {
    text(msg, "chat_id")
        .filter(|c| !c.is_empty())
        .map(str::to_string)
        .or_else(|| key_of(msg).and_then(chat_id_of))
}

/// Conversation key = Kakao room id. The room name is not used: a group notification can carry
/// the sender's name, which would mix a group into a 1:1 room of that name.
pub fn room_key(msg: &Msg) -> String {
    let device = text(msg, "device").unwrap_or("None");
    match chat_of_msg(msg) {
        Some(chat) => format!("{device}|chat:{chat}"),
        None => format!(
            "{device}|{}",
            key_of(msg).or_else(|| text(msg, "room")).unwrap_or("")
        ),
    }
}

/// Whether two messages belong to the same room: by room id when both have one, else by room name.
fn same_conversation(a: &Msg, b: &Msg) -> bool {
    if a.get("device") != b.get("device") {
        return false;
    }
    match (chat_of_msg(a), chat_of_msg(b)) {
        (Some(x), Some(y)) => x == y,
        (None, None) => a.get("room") == b.get("room"),
        _ => false,
    }
}

// ---- policy (read loosely here; the bridge also registers new rooms in it) ---------------------

pub fn load_policy(path: &Path) -> Option<Value> {
    let policy: Value = serde_json::from_str(&std::fs::read_to_string(path).ok()?).ok()?;
    let valid = policy.get("version").and_then(Value::as_i64) == Some(1)
        && policy.get("chats").is_some_and(Value::is_array);
    valid.then_some(policy)
}

/// Auto-replies happen only while the policy's `reply_enabled` is true (the MCP kill switch too).
fn reply_enabled(policy: Option<&Value>) -> bool {
    policy.is_some_and(|p| p.get("reply_enabled") == Some(&Value::Bool(true)))
}

/// The policy's room entry a message belongs to.
fn chat_of<'a>(policy: Option<&'a Value>, msg: &Msg) -> Option<&'a Msg> {
    policy?
        .get("chats")?
        .as_array()?
        .iter()
        .filter_map(Value::as_object)
        .find(|chat| {
            if chat.get("device") != msg.get("device") {
                return false;
            }
            // A chat_id (Kakao room id) decides alone when present.
            match chat.get("chat_id").filter(|id| truthy(Some(id))) {
                Some(id) => msg.get("chat_id") == Some(id),
                None => chat.get("room").is_some() && chat.get("room") == msg.get("room"),
            }
        })
}

fn names_in(chat: &Msg, field: &str) -> Vec<String> {
    chat.get(field)
        .and_then(Value::as_array)
        .map(|list| {
            list.iter()
                .filter_map(Value::as_str)
                .map(str::to_string)
                .collect()
        })
        .unwrap_or_default()
}

/// Whether a message is recorded: every speaker of an `allow_all_senders` room, the listed senders
/// otherwise, and always the agent account's own messages in an allowed room.
fn allowed(policy: Option<&Value>, msg: &Msg) -> bool {
    chat_of(policy, msg).is_some_and(|chat| {
        chat.get("allow_all_senders") == Some(&Value::Bool(true))
            || truthy(msg.get("is_self"))
            || text(msg, "sender").is_some_and(|s| names_in(chat, "senders").iter().any(|x| x == s))
    })
}

fn is_group(msg: &Msg, chat: Option<&Msg>) -> bool {
    if truthy(msg.get("is_group"))
        || chat.is_some_and(|c| c.get("allow_all_senders") == Some(&Value::Bool(true)))
    {
        return true;
    }
    text(msg, "room").is_some_and(|room| !room.is_empty() && Some(room) != text(msg, "sender"))
}

/// Whether one of the policy's `owner_names` takes part in this room; unrestricted when unset.
///
/// A notification has no participant list, so "has spoken here" decides (room record, auto room
/// name, current speaker). Until the owner speaks the room is only recorded.
fn owner_present(policy: Option<&Value>, state: &Msg, msg: &Msg) -> bool {
    let owners: Vec<&str> = policy
        .and_then(|p| p.get("owner_names"))
        .and_then(Value::as_array)
        .map(|list| list.iter().filter_map(Value::as_str).collect())
        .unwrap_or_default();
    if owners.is_empty() {
        return true;
    }
    let mut names: Vec<String> = text(msg, "sender")
        .map(str::to_string)
        .into_iter()
        .collect();
    if let Some(chat) = chat_of(policy, msg) {
        if truthy(chat.get("auto_named")) {
            names.extend(
                text(chat, "room")
                    .unwrap_or("")
                    .split('·')
                    .map(str::to_string),
            );
        }
        names.extend(names_in(chat, "senders"));
    }
    let history = state
        .get("history")
        .and_then(|h| h.get(room_key(msg)))
        .and_then(Value::as_array);
    for entry in history.into_iter().flatten().filter_map(Value::as_object) {
        if !truthy(entry.get("self")) {
            names.extend(text(entry, "sender").map(str::to_string));
        }
    }
    owners.iter().any(|owner| names.iter().any(|n| n == owner))
}

/// Whether to ask Hermes: the room's `reply` mode `all` (default), `mention` (only when the agent
/// is named) or `none` (record only). Even with `all`, Hermes answers `PASS` in a group when no
/// reply is needed.
fn wants_reply(policy: Option<&Value>, msg: &Msg, body: &str) -> bool {
    let chat = chat_of(policy, msg);
    match chat
        .and_then(|c| text(c, "reply"))
        .filter(|m| !m.is_empty())
        .unwrap_or("all")
    {
        "all" => true,
        "mention" => {
            let words = chat
                .map(|c| names_in(c, "mention"))
                .filter(|w| !w.is_empty())
                .unwrap_or_else(|| vec![agent_name()]);
            words
                .iter()
                .any(|w| !w.is_empty() && body.contains(w.as_str()))
        }
        _ => false,
    }
}

fn write_json(path: &Path, value: &Value, pretty: bool) -> std::io::Result<()> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    let rendered = if pretty {
        serde_json::to_string_pretty(value)
    } else {
        serde_json::to_string(value)
    };
    util::write_private(path, rendered.unwrap_or_default().as_bytes(), false)
}

/// With `auto_allow_new_rooms`, registers a room the agent was invited to or addressed in.
///
/// The participant list is unknown, so the room name starts with whoever spoke and grows as new
/// speakers appear (auto-named rooms only). Rooms are told apart by `chat_id`.
fn auto_register(policy: &mut Option<Value>, path: &Path, msg: &Msg) -> std::io::Result<()> {
    let Some(current) = policy.as_ref() else {
        return Ok(());
    };
    if current.get("auto_allow_new_rooms") != Some(&Value::Bool(true)) {
        return Ok(());
    }
    let Some(chat_id) = text(msg, "chat_id").filter(|c| !c.is_empty()) else {
        return Ok(());
    };
    let package = msg.get("package").or_else(|| msg.get("pkg"));
    if !matches!(package, None | Some(Value::Null))
        && package.and_then(Value::as_str) != Some(util::KAKAO_PACKAGE)
    {
        return Ok(());
    }
    let mut sender = text(msg, "sender").unwrap_or("").trim();
    if truthy(msg.get("is_self")) || sender == "나" || sender == agent_name() {
        sender = "";
    }
    let known = chat_of(policy.as_ref(), msg).cloned();
    let Some(chats) = policy
        .as_mut()
        .and_then(|p| p.get_mut("chats"))
        .and_then(Value::as_array_mut)
    else {
        return Ok(());
    };
    match known {
        None => {
            if sender.is_empty() {
                return Ok(());
            }
            let (y, mo, d, h, mi, s) = util::kst(util::now_ms());
            let label = room_label([sender]);
            chats.push(json!({"device": msg.get("device"), "room": label, "chat_id": chat_id,
                              "allow_all_senders": true, "auto_named": true,
                              "registered_at": format!("{y:04}-{mo:02}-{d:02}T{h:02}:{mi:02}:{s:02}+0900")}));
            log(&format!("room registered {chat_id} {label}"));
        }
        Some(chat) => {
            let old = text(&chat, "room").unwrap_or("").to_string();
            if !truthy(chat.get("auto_named"))
                || sender.is_empty()
                || old.split('·').any(|n| n == sender)
            {
                return Ok(());
            }
            let label = room_label(old.split('·').chain([sender]));
            let entry = chats.iter_mut().filter_map(Value::as_object_mut).find(|c| {
                c.get("chat_id") == chat.get("chat_id") && c.get("device") == chat.get("device")
            });
            if let Some(entry) = entry {
                entry.insert("room".into(), json!(label));
            }
            log(&format!("room renamed {chat_id} {old} -> {label}"));
        }
    }
    match policy.as_ref() {
        Some(updated) => write_json(path, updated, true),
        None => Ok(()),
    }
}

// ---- state --------------------------------------------------------------------------------------

pub fn load_state(path: &Path) -> Msg {
    let mut state = std::fs::read_to_string(path)
        .ok()
        .and_then(|t| serde_json::from_str::<Value>(&t).ok())
        .and_then(|v| v.as_object().cloned())
        .unwrap_or_default();
    for (name, default) in [
        ("cursor", json!(0)),
        ("session_id", Value::Null),
        ("sessions", json!({})),
        ("seen", json!([])),
    ] {
        state.entry(name).or_insert(default);
    }
    // history: per-room record keyed by conversation, oldest first.
    let history = match state.remove("history") {
        Some(Value::Object(rooms)) => Value::Object(rooms),
        // The old room-less list is kept under its own key.
        Some(Value::Array(list)) if !list.is_empty() => {
            let skip = list.len().saturating_sub(HISTORY_MAX);
            json!({"*": list.into_iter().skip(skip).collect::<Vec<_>>()})
        }
        _ => json!({}),
    };
    state.insert("history".into(), history);
    for (name, default) in [("media_cursor", json!(0.0)), ("recent_media", json!([]))] {
        state.entry(name).or_insert(default);
    }
    state
}

/// Records the text of an allowed room's message (per room, oldest dropped past the cap).
fn record_history(state: &mut Msg, policy: Option<&Value>, msg: &Msg) -> bool {
    let body = body_of(msg);
    if !allowed(policy, msg) || body.is_empty() {
        return false;
    }
    let key = room_key(msg);
    if !state.get("history").is_some_and(Value::is_object) {
        state.insert("history".into(), json!({}));
    }
    let Some(rooms) = state.get_mut("history").and_then(Value::as_object_mut) else {
        return false;
    };
    let entry = rooms.entry(key).or_insert_with(|| json!([]));
    if !entry.is_array() {
        *entry = json!([]);
    }
    let Some(list) = entry.as_array_mut() else {
        return false;
    };
    if list
        .last()
        .is_some_and(|last| last.get("id") == msg.get("id"))
    {
        return false;
    }
    list.push(json!({"id": msg.get("id"), "sender": msg.get("sender"), "self": truthy(msg.get("is_self")),
                     "room": msg.get("room"), "body": body.chars().take(500).collect::<String>(), "time": msg.get("time")}));
    if list.len() > HISTORY_MAX {
        let excess = list.len() - HISTORY_MAX;
        list.drain(..excess);
    }
    true
}

/// The same room's record in time order, latest 50, without the message being answered.
fn room_context(state: &Msg, target: &Msg) -> Vec<Msg> {
    let current = target.get("id");
    let list = state
        .get("history")
        .and_then(|h| h.get(room_key(target)))
        .and_then(Value::as_array);
    let mut pool: Vec<Msg> = Vec::new();
    for entry in list.into_iter().flatten().filter_map(Value::as_object) {
        if entry.get("id") == current || !truthy(entry.get("body")) {
            continue;
        }
        match pool
            .iter_mut()
            .find(|known| known.get("id") == entry.get("id"))
        {
            Some(known) => *known = entry.clone(),
            None => pool.push(entry.clone()),
        }
    }
    let order = |h: &Msg| {
        (
            h.get("time").and_then(Value::as_i64).unwrap_or(0),
            h.get("id").and_then(Value::as_i64).unwrap_or(0),
        )
    };
    pool.sort_by_key(order);
    let skip = pool.len().saturating_sub(50);
    pool.split_off(skip)
}

// ---- Hermes -------------------------------------------------------------------------------------

/// What Hermes is asked about: the (possibly merged) message and how the room presents itself.
pub struct Ask<'a> {
    pub id: Option<&'a Value>,
    pub sender: &'a str,
    pub body: &'a str,
    /// Set for group rooms: the room label shown to Hermes.
    pub group: Option<&'a str>,
    /// The title the owner is addressed by in private (`KAKAO_OWNER_TITLE`); in a group room the
    /// agent is told not to use it.
    pub owner_title: Option<&'a str>,
}

pub fn build_prompt(ask: &Ask<'_>, history: &[Msg], me: &str) -> String {
    let lines: Vec<String> = history
        .iter()
        .filter(|h| h.get("id") != ask.id || ask.id.is_none())
        .map(|h| {
            let who = if truthy(h.get("self")) {
                me
            } else {
                text(h, "sender").unwrap_or("None")
            };
            format!("[{who}] {}", text(h, "body").unwrap_or(""))
        })
        .collect();
    let context = lines[lines.len().saturating_sub(20)..].join("\n");
    let mut prompt = format!(
        "카카오톡으로 온 메시지입니다. 평소 대화하던 것과 같은 {}서 답하세요. \
         답장은 카카오톡 말풍선으로 그대로 전송되므로 인사·서식·이모지 없이 3문장 이내로 짧게 쓰세요. \
         확인하지 않은 사실은 단정하지 마세요. \
         최근 대화를 함께 보며 전체 문맥으로 판단하고, 답이 필요한 내용만 답하세요.\n\n",
        josa(me, "으로", "로")
    );
    if !context.is_empty() {
        prompt.push_str(&format!("[최근 대화]\n{context}\n\n"));
    }
    if let Some(room) = ask.group {
        prompt.push_str(&format!(
            "[단톡방] {room} — 여러 사람이 있는 방이다. 화자를 구분해 전체 흐름을 이해하세요. \
             {} 부르거나 멘션하면 반드시 답하고, 그 밖에는 {} 답해야 할 내용일 때만 답하세요. \
             {}답할 필요가 없으면 다른 말 없이 PASS 만 출력하세요.\n",
            josa(me, "을", "를"),
            josa(me, "이", "가"),
            ask.owner_title
                .map(|title| format!("단톡방에서는 '{title}'라고 부르지 마세요. "))
                .unwrap_or_default()
        ));
    }
    prompt.push_str(&format!("[보낸사람] {}\n[메시지] {}", ask.sender, ask.body));
    prompt
}

/// The reply and session id in Hermes' output.
///
/// Only the single structured terminal `result` event is a reply. Human diagnostics can appear on
/// either stream; they and intermediate or tool events are never forwarded to KakaoTalk.
pub fn parse_hermes(
    code: Option<i32>,
    stdout: &str,
    stderr: &str,
    session: Option<&str>,
) -> Result<(String, Option<String>), String> {
    if code != Some(0) {
        return Err(format!(
            "hermes exit {}",
            code.map_or_else(|| "signal".to_string(), |c| c.to_string())
        ));
    }
    let results: Vec<Msg> = stdout
        .lines()
        .filter_map(|line| serde_json::from_str::<Value>(line).ok())
        .filter_map(|event| event.as_object().cloned())
        .filter(|event| text(event, "type") == Some("result"))
        .collect();
    let [result] = &results[..] else {
        return Err("hermes missing or failed result".to_string());
    };
    let reply = match (
        result.get("exit_code").and_then(Value::as_i64),
        text(result, "text"),
    ) {
        (Some(0), Some(reply)) => reply.trim().to_string(),
        _ => return Err("hermes missing or failed result".to_string()),
    };
    let from_stderr = || {
        stderr.lines().find_map(|line| {
            let id = line.strip_prefix("session_id:")?.trim();
            (!id.is_empty() && !id.contains(char::is_whitespace)).then(|| id.to_string())
        })
    };
    let session_id = text(result, "session_id")
        .filter(|id| !id.is_empty())
        .map(str::to_string)
        .or_else(from_stderr)
        .or_else(|| session.map(str::to_string));
    Ok((reply, session_id))
}

/// `PASS` (any case, optional dots or spaces) means "no reply needed"; long replies are cut.
fn finish_reply(reply: &str) -> Option<String> {
    let reply = reply.trim();
    if reply.is_empty() || reply.to_uppercase().trim_matches([' ', '.']) == "PASS" {
        return None;
    }
    if reply.chars().count() > MAX_REPLY {
        let cut: String = reply.chars().take(MAX_REPLY).collect();
        return Some(format!("{}…", cut.trim_end()));
    }
    Some(reply.to_string())
}

// ---- the bridge ---------------------------------------------------------------------------------

/// One message waiting for an answer in this turn.
struct Pending {
    msg: Msg,
    body: String,
    images: Vec<String>,
}

pub struct Bridge {
    config: Config,
    client: RelayClient,
    state: Msg,
}

impl Bridge {
    pub fn new(config: Config) -> Result<Bridge, String> {
        let client = RelayClient::new(&config.relay_url, &config.key, Duration::from_secs(25))?;
        let state = load_state(&config.state);
        Ok(Bridge {
            config,
            client,
            state,
        })
    }

    fn cursor(&self) -> i64 {
        self.state
            .get("cursor")
            .and_then(Value::as_i64)
            .unwrap_or(0)
    }

    fn fetch(&self, since: i64, limit: u32, wait: u32) -> Result<Vec<Msg>, RelayError> {
        let mut pairs = vec![("since", since.to_string()), ("limit", limit.to_string())];
        if wait > 0 {
            pairs.push(("wait", wait.to_string()));
        }
        let data = self
            .client
            .get(&format!("/api/kakao/messages?{}", query(&pairs)))?;
        Ok(data
            .get("messages")
            .and_then(Value::as_array)
            .map(|rows| rows.iter().filter_map(|r| r.as_object().cloned()).collect())
            .unwrap_or_default())
    }

    pub fn run(&mut self) -> ! {
        log(&format!("bridge start, cursor={}", self.cursor()));
        loop {
            let started = Instant::now();
            let idle = match self.turn() {
                Ok(handled) => !handled,
                Err(error) => {
                    // The relay being down is expected during restarts; anything else is worth a line.
                    if error.code() != "relay_unavailable" {
                        log(&format!("loop error {}", error.code()));
                    }
                    true
                }
            };
            // A relay without long-poll (or an error) answers at once: do not spin.
            let elapsed = started.elapsed().as_secs_f64();
            if idle && elapsed < POLL {
                std::thread::sleep(Duration::from_secs_f64(POLL - elapsed));
            }
        }
    }

    /// One poll: read new messages, answer what needs an answer. Returns whether there were any.
    pub fn turn(&mut self) -> Result<bool, RelayError> {
        let mut policy = load_policy(&self.config.policy);
        let mut msgs = self.fetch(self.cursor(), 20, 20)?;
        if msgs.is_empty() {
            return Ok(false);
        }
        // Absorb a burst: wait briefly and take what else arrived.
        std::thread::sleep(Duration::from_secs_f64(BURST));
        match self.fetch(self.cursor(), 20, 0) {
            Ok(more) => {
                for msg in more {
                    if !msgs.iter().any(|m| m.get("id") == msg.get("id")) {
                        msgs.push(msg);
                    }
                }
            }
            Err(error) => log(&format!("drain error {}", error.code())),
        }
        // Messages that arrived together are answered together, per room, in one reply.
        let mut pending: Vec<Pending> = Vec::new();
        for msg in msgs {
            if let Some(item) = self.admit(&mut policy, msg) {
                pending.push(item);
            }
        }
        let mut groups: Vec<(String, Vec<Pending>)> = Vec::new();
        for item in pending {
            let conversation = room_key(&item.msg);
            match groups.iter_mut().find(|(key, _)| *key == conversation) {
                Some((_, items)) => items.push(item),
                None => groups.push((conversation, vec![item])),
            }
        }
        for (conversation, items) in groups {
            self.answer(policy.as_ref(), &conversation, &items);
        }
        if let Err(error) = write_json(
            &self.config.state,
            &Value::Object(self.state.clone()),
            false,
        ) {
            log(&format!("state write failed {}", error.kind()));
        }
        Ok(true)
    }

    /// Records one incoming message and decides whether it is to be answered.
    fn admit(&mut self, policy: &mut Option<Value>, mut msg: Msg) -> Option<Pending> {
        let id = id_of(&msg);
        self.state.insert("cursor".into(), json!(id));
        if let Err(error) = auto_register(policy, &self.config.policy, &msg) {
            log(&format!("auto register failed {}", error.kind()));
        }
        let policy = policy.as_ref();
        record_history(&mut self.state, policy, &msg);
        let body = body_of(&msg).to_string();
        let posted = msg.get("time").and_then(Value::as_f64).unwrap_or(0.0);
        let age = now_f64() - posted / 1000.0;
        if age > MAX_AGE {
            // Truncation to whole seconds is all the log needs.
            #[allow(clippy::cast_possible_truncation)]
            log(&format!("skip old {id} {}", age as i64));
            return None;
        }
        if !allowed(policy, &msg) {
            log(&format!("skip not-allowed {id}"));
            return None;
        }
        let me = agent_name();
        // The agent's own messages are recorded above and never answered (loop guard).
        if truthy(msg.get("is_self"))
            || body.starts_with(&format!("[{me}]"))
            || body.starts_with(&format!("({me})"))
        {
            return None;
        }
        if !reply_enabled(policy) {
            log(&format!("skip reply-disabled {id}"));
            return None;
        }
        if !owner_present(policy, &self.state, &msg) {
            log(&format!("record only (owner absent) {id}"));
            return None;
        }
        let chat = chat_of(policy, &msg);
        let group = is_group(&msg, chat);
        // The policy's room label, not the sender-derived name a group notification carries.
        let label = chat
            .and_then(|c| text(c, "room"))
            .or_else(|| text(&msg, "room"))
            .unwrap_or("")
            .to_string();
        if !wants_reply(policy, &msg, &body) {
            return None;
        }
        if group {
            msg.insert("_group".into(), json!(label));
        }
        let seen = self.state.get("seen").and_then(Value::as_array);
        if seen.is_some_and(|seen| seen.iter().any(|s| s.as_i64() == Some(id))) {
            return None;
        }
        let images = self.message_media(&msg, &body);
        if body.is_empty() && images.is_empty() {
            return None;
        }
        // KakaoTalk re-posts a notification while updating it: drop repeats by content.
        let signature = format!("{}|{body}", text(&msg, "key").unwrap_or(""));
        let now = now_f64();
        let mut recent: Msg = self
            .state
            .get("sig")
            .and_then(Value::as_object)
            .map(|sigs| {
                sigs.iter()
                    .filter(|(_, at)| now - at.as_f64().unwrap_or(0.0) < SIG_WINDOW_S)
                    .map(|(k, v)| (k.clone(), v.clone()))
                    .collect()
            })
            .unwrap_or_default();
        let repeated = recent.contains_key(&signature);
        if !repeated {
            recent.insert(signature, json!(now));
        }
        self.state.insert("sig".into(), Value::Object(recent));
        (!repeated).then_some(Pending { msg, body, images })
    }

    /// Asks Hermes once for the room's batch and delivers the reply to the newest notification.
    fn answer(&mut self, policy: Option<&Value>, conversation: &str, items: &[Pending]) {
        let Some(last) = items.last() else {
            return;
        };
        let mut target = last.msg.clone();
        let (body, images): (String, Vec<String>) = if items.len() == 1 {
            (last.body.clone(), last.images.clone())
        } else {
            let lines: Vec<String> = items
                .iter()
                .map(|item| {
                    format!(
                        "[{}] {}",
                        text(&item.msg, "sender").unwrap_or("None"),
                        if item.body.is_empty() {
                            "(사진)"
                        } else {
                            &item.body
                        }
                    )
                })
                .collect();
            let joined = lines.join("\n");
            let skip = joined.chars().count().saturating_sub(MAX_INPUT);
            (
                joined.chars().skip(skip).collect(),
                items
                    .iter()
                    .flat_map(|item| item.images.iter().cloned())
                    .take(MAX_FILES)
                    .collect(),
            )
        };
        let batch: Vec<&Msg> = items.iter().map(|item| &item.msg).collect();
        log(&format!(
            "ask hermes for {} images={}",
            ids(&batch),
            images.len()
        ));
        let asked = Instant::now();
        // One Hermes session per room, so people and context do not mix.
        let session = self
            .state
            .get("sessions")
            .and_then(|s| s.get(conversation))
            .and_then(Value::as_str)
            .map(str::to_string);
        let (reply, mut session) = match self.ask(&target, &body, session.as_deref(), &images) {
            Ok(answer) => answer,
            Err(problem) => {
                log(&format!("hermes error {problem}"));
                return;
            }
        };
        self.remember_session(conversation, session.as_deref());
        let Some(mut reply) = finish_reply(&reply) else {
            log(if reply.trim().is_empty() {
                "empty reply, skipped"
            } else {
                "no reply needed"
            });
            return;
        };
        // Messages that arrived in the same room while Hermes was answering are folded in and
        // asked once more, so the reply is not one turn behind (at most 3, one re-ask).
        let follow = self.newer_in_room(&target, self.cursor());
        if let Some(newest) = follow.last() {
            let mut merged = target.clone();
            merged.insert(
                "id".into(),
                newest.get("id").cloned().unwrap_or(Value::Null),
            );
            merged.insert(
                "key".into(),
                newest.get("key").cloned().unwrap_or(Value::Null),
            );
            let mut merged_body = text(&target, "body").unwrap_or("").to_string();
            for m in &follow {
                merged_body.push_str(&format!(
                    "\n[{}] {}",
                    text(m, "sender").unwrap_or("None"),
                    body_of(m)
                ));
            }
            match self.ask(&merged, &merged_body, session.as_deref(), &images) {
                Ok((again, again_session)) => {
                    for m in &follow {
                        record_history(&mut self.state, policy, m);
                    }
                    self.state.insert("cursor".into(), json!(id_of(newest)));
                    session = again_session;
                    self.remember_session(conversation, session.as_deref());
                    log(&format!(
                        "merged newer {}",
                        ids(&follow.iter().collect::<Vec<_>>())
                    ));
                    target = merged;
                    // The merged answer goes through the same checks as the first one.
                    match finish_reply(&again) {
                        Some(text) => reply = text,
                        None => {
                            log("no reply needed");
                            self.mark_seen(&batch);
                            return;
                        }
                    }
                }
                Err(problem) => log(&format!("merge re-ask failed {problem}")),
            }
        }
        match self.deliver(&target, &reply) {
            Ok((result, command_id, key)) => {
                let posted = target.get("time").and_then(Value::as_f64).unwrap_or(0.0) / 1000.0;
                log(&format!(
                    "reply queued {} {command_id} result={} hermes={:.1}s total={:.1}s",
                    ids(&batch),
                    result.as_deref().unwrap_or("None"),
                    asked.elapsed().as_secs_f64(),
                    now_f64() - posted
                ));
                if result.as_deref() != Some("intent_sent") {
                    log(&format!(
                        "delivery not confirmed {command_id} {} key={key}",
                        result.as_deref().unwrap_or("None")
                    ));
                }
            }
            Err(error) => {
                log(&format!("reply failed {}", error.code()));
                return;
            }
        }
        self.mark_seen(&batch);
    }

    fn remember_session(&mut self, conversation: &str, session: Option<&str>) {
        self.state.insert("session_id".into(), json!(session));
        if !self.state.get("sessions").is_some_and(Value::is_object) {
            self.state.insert("sessions".into(), json!({}));
        }
        if let Some(sessions) = self
            .state
            .get_mut("sessions")
            .and_then(Value::as_object_mut)
        {
            sessions.insert(conversation.to_string(), json!(session));
        }
    }

    fn mark_seen(&mut self, batch: &[&Msg]) {
        let mut seen: Vec<Value> = self
            .state
            .get("seen")
            .and_then(Value::as_array)
            .cloned()
            .unwrap_or_default();
        seen.extend(batch.iter().map(|m| json!(id_of(m))));
        let skip = seen.len().saturating_sub(200);
        self.state
            .insert("seen".into(), Value::Array(seen.split_off(skip)));
    }

    /// Hands the message to the room's Hermes session and returns the reply text and session id.
    fn ask(
        &self,
        target: &Msg,
        body: &str,
        session: Option<&str>,
        images: &[String],
    ) -> Result<(String, Option<String>), String> {
        let me = agent_name();
        let ask = Ask {
            id: target.get("id"),
            sender: text(target, "sender").unwrap_or("None"),
            body,
            group: text(target, "_group"),
            owner_title: self.config.owner_title.as_deref(),
        };
        let prompt = build_prompt(&ask, &room_context(&self.state, target), &me);
        let mut command = Command::new(&self.config.hermes);
        command.args([
            "chat",
            "-q",
            &prompt,
            "-Q",
            "--pass-session-id",
            "--format",
            "stream-json",
        ]);
        if let Some(session) = session {
            command.args(["--resume", session]);
        }
        for image in images.iter().take(MAX_FILES) {
            command.args(["--image", image]);
        }
        match proc::run(&mut command, HERMES_LIMIT) {
            Ok(output) => parse_hermes(output.code, &output.stdout, &output.stderr, session),
            Err(proc::Failure::TimedOut) => Err("hermes timeout".to_string()),
            Err(proc::Failure::Spawn(error)) => Err(format!("hermes spawn {}", error.kind())),
        }
    }

    /// The room's current notification key.
    ///
    /// KakaoTalk replaces a room's notification when a new message arrives and the key changes.
    /// A reply to the old key fails with `cache_unavailable`, so the newest key is read back.
    fn newest_key(&self, msg: &Msg) -> Option<String> {
        // The relay answers in id order: start right before this message, not at the oldest row.
        let rows = self.fetch((id_of(msg) - 1).max(0), 200, 0).ok()?;
        rows.iter()
            .filter(|m| same_conversation(m, msg) && !truthy(m.get("is_self")))
            .filter_map(key_of)
            .next_back()
            .map(str::to_string)
    }

    /// Messages that arrived in the same room after `since` (at most 3).
    fn newer_in_room(&self, msg: &Msg, since: i64) -> Vec<Msg> {
        self.fetch(since, 20, 0)
            .unwrap_or_default()
            .into_iter()
            .filter(|m| {
                same_conversation(m, msg) && !truthy(m.get("is_self")) && !body_of(m).is_empty()
            })
            .take(3)
            .collect()
    }

    fn send(&self, msg: &Msg, reply: &str, key: &str, suffix: &str) -> Result<String, RelayError> {
        let payload = json!({
            "approved": true,
            "device": msg.get("device"),
            "key": key,
            "text": reply,
            // Fixed per message: after a restart the relay refuses the same message again.
            "request_id": format!("bridge-{}{suffix}", id_of(msg)),
            // Measured: a normal ack takes 0.5s but slow ones 35..57s.
            "ttl": 60,
        });
        let response = self.client.post("/api/kakao/reply", &payload)?;
        Ok(text(&response, "id").unwrap_or("").to_string())
    }

    /// The command's result, waiting up to 20 seconds for the phone.
    fn wait_result(&self, command_id: &str) -> Option<String> {
        let deadline = Instant::now() + Duration::from_secs(20);
        while Instant::now() < deadline {
            let asked = Instant::now();
            let path = format!(
                "/api/kakao/command?{}",
                query(&[("id", command_id.to_string()), ("wait", "20".to_string())])
            );
            if let Ok(found) = self.client.get(&path)
                && let Some(result) = found
                    .get("command")
                    .and_then(|c| c.get("result"))
                    .and_then(Value::as_str)
                    .filter(|r| !r.is_empty())
            {
                return Some(result.to_string());
            }
            if asked.elapsed().as_secs_f64() < POLL {
                std::thread::sleep(Duration::from_secs_f64(POLL));
            }
        }
        None
    }

    /// Sends to the newest notification key and checks the outcome; when the notification was
    /// replaced meanwhile, retries once with the new key. Returns (result, command id, key).
    fn deliver(
        &self,
        msg: &Msg,
        reply: &str,
    ) -> Result<(Option<String>, String, String), RelayError> {
        let mut key = self
            .newest_key(msg)
            .or_else(|| key_of(msg).map(str::to_string))
            .unwrap_or_default();
        let mut command_id = self.send(msg, reply, &key, "")?;
        let mut result = self.wait_result(&command_id);
        if matches!(
            result.as_deref(),
            Some("cache_unavailable" | "failed" | "intent_unknown" | "expired")
        ) && let Some(fresh) = self.newest_key(msg).filter(|fresh| *fresh != key)
        {
            key = fresh;
            command_id = self.send(msg, reply, &key, "-r")?;
            result = self.wait_result(&command_id);
        }
        Ok((result, command_id, key))
    }

    // ---- media ----------------------------------------------------------------------------------

    fn adb(&self) -> Command {
        let mut command = Command::new(&self.config.adb);
        if let Some(serial) = &self.config.serial {
            command.args(["-s", serial]);
        }
        command
    }

    /// Pulls KakaoTalk media newer than `cursor` from the room's cache folder on the phone.
    /// Returns the local paths and the new cursor.
    ///
    /// Without a room id nothing is read: the cache holds every room's photos and another
    /// conversation's picture could end up attached to this room's question.
    fn sync_media(&self, cursor: f64, chat_id: Option<&str>) -> (Vec<String>, f64) {
        use std::os::unix::fs::PermissionsExt;
        let Some(chat_id) =
            chat_id.filter(|id| !id.is_empty() && id.bytes().all(|b| b.is_ascii_digit()))
        else {
            return (Vec::new(), cursor);
        };
        let find =
            format!("find {KAKAO_CONTENTS}/*/{chat_id} -type f -printf '%T@ %s %p\\n' 2>/dev/null");
        let Ok(listing) = proc::run(self.adb().args(["shell", &find]), Duration::from_secs(30))
        else {
            return (Vec::new(), cursor);
        };
        let mut picks: Vec<(f64, String)> = Vec::new();
        for line in listing.stdout.lines() {
            let mut parts = line.splitn(3, char::is_whitespace);
            let (Some(mtime), Some(size), Some(path)) = (parts.next(), parts.next(), parts.next())
            else {
                continue;
            };
            let (Ok(mtime), Ok(size)) = (mtime.parse::<f64>(), size.parse::<u64>()) else {
                continue;
            };
            if mtime > cursor && size >= MIN_MEDIA_BYTES && mtime.is_finite() {
                picks.push((mtime, path.trim_start().to_string()));
            }
        }
        picks.sort_by(|a, b| a.0.total_cmp(&b.0).then_with(|| a.1.cmp(&b.1)));
        if std::fs::create_dir_all(&self.config.media_dir).is_err() {
            return (Vec::new(), cursor);
        }
        let _ = std::fs::set_permissions(
            &self.config.media_dir,
            std::fs::Permissions::from_mode(0o700),
        );
        let (mut saved, mut newest) = (Vec::new(), cursor);
        let skip = picks.len().saturating_sub(MAX_FILES);
        for (mtime, remote) in picks.into_iter().skip(skip) {
            let name: String = remote
                .rsplit('/')
                .next()
                .unwrap_or("")
                .chars()
                .take(12)
                .collect();
            // Whole seconds name the file, as the reference does.
            #[allow(clippy::cast_possible_truncation)]
            let local = self
                .config
                .media_dir
                .join(format!("kakao-{}-{name}.jpg", mtime as i64));
            let pulled = proc::run(
                self.adb().arg("pull").arg(&remote).arg(&local),
                Duration::from_secs(60),
            );
            if !pulled.is_ok_and(|out| out.code == Some(0)) || !local.is_file() {
                continue;
            }
            let mut head = [0u8; 4];
            let read = std::fs::File::open(&local)
                .and_then(|mut f| std::io::Read::read(&mut f, &mut head))
                .unwrap_or(0);
            if !(head[..read].starts_with(b"\xff\xd8\xff") || head[..read].starts_with(b"\x89PNG"))
            {
                let _ = std::fs::remove_file(&local); // a cache file that is not an image
                continue;
            }
            let _ = std::fs::set_permissions(&local, std::fs::Permissions::from_mode(0o600));
            saved.push(local.display().to_string());
            newest = newest.max(mtime);
        }
        (saved, newest)
    }

    /// Images to attach to this message (at most 3). Called for messages of allowed rooms only.
    ///
    /// - An image the notification carried (stored by the relay as `media_path`) is used as is.
    /// - The phone's cache is read only for a "사진을 보냈습니다" notification.
    /// - A received photo is reused for follow-up questions of the same room for 180 seconds.
    fn message_media(&mut self, msg: &Msg, body: &str) -> Vec<String> {
        let conversation = room_key(msg);
        let mut images: Vec<String> = Vec::new();
        if let Some(path) =
            text(msg, "media_path").filter(|p| !p.is_empty() && Path::new(p).is_file())
        {
            images.push(path.to_string());
        } else if photo_count(body).is_some() {
            // Only files received from two minutes before this notification on.
            let floor = msg.get("time").and_then(Value::as_f64).unwrap_or(0.0) / 1000.0 - 120.0;
            let cursor = self
                .state
                .get("media_cursor")
                .and_then(Value::as_f64)
                .unwrap_or(0.0)
                .max(floor);
            let (pulled, newest) = self.sync_media(cursor, text(msg, "chat_id"));
            images = pulled;
            self.state.insert("media_cursor".into(), json!(newest));
        }
        let now = now_f64();
        let mut kept: Vec<Value> = self
            .state
            .get("recent_media")
            .and_then(Value::as_array)
            .map(|list| {
                list.iter()
                    .filter(|m| {
                        m.as_array().is_some_and(|m| {
                            m.len() == 3 && now - m[1].as_f64().unwrap_or(0.0) < RECENT_MEDIA_S
                        })
                    })
                    .cloned()
                    .collect()
            })
            .unwrap_or_default();
        kept.extend(images.iter().map(|path| json!([path, now, conversation])));
        let recent: Vec<String> = kept
            .iter()
            .filter(|m| m[2] == json!(conversation))
            .filter_map(|m| m[0].as_str().map(str::to_string))
            .collect();
        self.state.insert("recent_media".into(), Value::Array(kept));
        let chosen = if images.is_empty() { recent } else { images };
        chosen[chosen.len().saturating_sub(MAX_FILES)..].to_vec()
    }
}

// ---- adb reverse tunnel -------------------------------------------------------------------------

/// Keeps `adb reverse tcp:PORT tcp:PORT` alive: after a USB reconnect or reboot the tunnel is
/// gone and the phone can no longer reach the loopback relay. Acts only when something changed.
pub fn keep_tunnel(adb: &str, serial: Option<&str>, port: u16, interval: Duration) -> ! {
    let run = |args: &[&str]| {
        let mut command = Command::new(adb);
        if let Some(serial) = serial {
            command.args(["-s", serial]);
        }
        proc::run(command.args(args), Duration::from_secs(15)).ok()
    };
    let forward = format!("tcp:{port}");
    loop {
        let online = run(&["get-state"]).is_some_and(|out| out.stdout.trim() == "device");
        if online
            && !run(&["reverse", "--list"]).is_some_and(|out| out.stdout.contains(&forward))
            && run(&["reverse", &forward, &forward]).is_some_and(|out| out.code == Some(0))
        {
            let (y, mo, d, h, mi, s) = util::kst(util::now_ms());
            println!(
                "{y:04}-{mo:02}-{d:02} {h:02}:{mi:02}:{s:02} re-established reverse {forward} for {}",
                serial.unwrap_or("the connected device")
            );
        }
        std::thread::sleep(interval);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn msg(value: Value) -> Msg {
        value.as_object().cloned().unwrap_or_default()
    }

    #[test]
    fn only_the_final_result_is_a_reply_and_the_session_is_kept() {
        let events = [
            json!({"type": "system", "subtype": "init"}),
            json!({"type": "text", "text": "intermediate"}),
            json!({"type": "result", "text": " 순수 답변 ", "session_id": "new-id", "exit_code": 0}),
        ];
        let stdout = format!(
            "⚠️ switching to fallback\n{}\n",
            events
                .iter()
                .map(Value::to_string)
                .collect::<Vec<_>>()
                .join("\n")
        );
        assert_eq!(
            parse_hermes(
                Some(0),
                &stdout,
                "restored model\nsession_id: new-id\n",
                None
            ),
            Ok(("순수 답변".to_string(), Some("new-id".to_string())))
        );
    }

    #[test]
    fn errors_never_become_replies() {
        assert!(parse_hermes(Some(1), "", "provider failed\nsession_id: new-id", None).is_err());
        assert!(
            parse_hermes(
                None,
                &json!({"type": "result", "text": "x", "exit_code": 0}).to_string(),
                "",
                None
            )
            .is_err()
        );
        for out in [
            "status only".to_string(),
            json!({"type": "result", "text": "partial", "exit_code": 1}).to_string(),
            json!({"type": "result", "text": 5, "exit_code": 0}).to_string(),
            json!({"type": "result", "text": "no exit code"}).to_string(),
            format!(
                "{0}\n{0}",
                json!({"type": "result", "text": "twice", "exit_code": 0})
            ),
        ] {
            assert!(parse_hermes(Some(0), &out, "", None).is_err(), "{out}");
        }
    }

    #[test]
    fn session_id_falls_back_to_stderr_then_to_the_current_one() {
        let out = json!({"type": "result", "text": "answer", "exit_code": 0}).to_string();
        assert_eq!(
            parse_hermes(Some(0), &out, "session_id: restored-id\n", Some("old")),
            Ok(("answer".to_string(), Some("restored-id".to_string())))
        );
        assert_eq!(
            parse_hermes(Some(0), &out, "note session_id: inline\n", Some("old")).map(|r| r.1),
            Ok(Some("old".to_string()))
        );
        assert_eq!(parse_hermes(Some(0), &out, "", None).map(|r| r.1), Ok(None));
    }

    #[test]
    fn pass_and_long_replies() {
        for pass in ["PASS", "pass", " Pass. ", "PASS..", ""] {
            assert_eq!(finish_reply(pass), None, "{pass:?}");
        }
        assert_eq!(
            finish_reply("PASS 하겠습니다").as_deref(),
            Some("PASS 하겠습니다")
        );
        let long = "가".repeat(899) + " 나다";
        let cut = finish_reply(&long).expect("reply");
        assert_eq!(cut, "가".repeat(899) + "…");
        assert_eq!(
            finish_reply(&"가".repeat(900)).map(|r| r.chars().count()),
            Some(900)
        );
    }

    #[test]
    fn prompt_matches_the_reference_wording() {
        let history = vec![
            msg(json!({"id": 1, "sender": "하준", "self": false, "body": "안녕"})),
            msg(json!({"id": 2, "sender": "나", "self": true, "body": "네"})),
            msg(json!({"id": 3, "sender": "하준", "self": false, "body": "지금 글"})),
        ];
        let id = json!(3);
        let one = build_prompt(
            &Ask {
                id: Some(&id),
                sender: "하준",
                body: "지금 글",
                group: None,
                owner_title: Some("대표님"),
            },
            &history,
            "코코",
        );
        assert_eq!(
            one,
            "카카오톡으로 온 메시지입니다. 평소 대화하던 것과 같은 코코로서 답하세요. 답장은 카카오톡 말풍선으로 그대로 전송되므로 \
             인사·서식·이모지 없이 3문장 이내로 짧게 쓰세요. 확인하지 않은 사실은 단정하지 마세요. 최근 대화를 함께 보며 전체 문맥으로 판단하고, \
             답이 필요한 내용만 답하세요.\n\n[최근 대화]\n[하준] 안녕\n[코코] 네\n\n[보낸사람] 하준\n[메시지] 지금 글"
        );
        let group = build_prompt(
            &Ask {
                id: Some(&id),
                sender: "하준",
                body: "지금 글",
                group: Some("이서연·하준"),
                owner_title: None,
            },
            &[],
            "민준",
        );
        let titled = build_prompt(
            &Ask {
                id: Some(&id),
                sender: "하준",
                body: "지금 글",
                group: Some("방"),
                owner_title: Some("대표님"),
            },
            &[],
            "민준",
        );
        assert!(
            titled
                .contains("답하세요. 단톡방에서는 '대표님'라고 부르지 마세요. 답할 필요가 없으면")
        );
        assert!(group.contains("같은 민준으로서 답하세요."));
        assert!(group.contains(
            "\n\n[단톡방] 이서연·하준 — 여러 사람이 있는 방이다. 화자를 구분해 전체 흐름을 이해하세요. 민준을 부르거나 멘션하면 반드시 답하고, \
             그 밖에는 민준이 답해야 할 내용일 때만 답하세요. 답할 필요가 없으면 다른 말 없이 PASS 만 출력하세요.\n[보낸사람] 하준\n"
        ));
        assert!(!group.contains("[최근 대화]"));
    }

    #[test]
    fn rooms_are_told_apart_by_chat_id() {
        let group = msg(
            json!({"device": "d", "room": "서연", "sender": "도윤", "chat_id": "222", "key": "0|com.kakao.talk|2|222|1"}),
        );
        let direct =
            msg(json!({"device": "d", "room": "서연", "sender": "서연", "chat_id": "111"}));
        assert_eq!(room_key(&group), "d|chat:222");
        assert_eq!(
            room_key(&msg(
                json!({"device": "d", "key": "0|com.kakao.talk|2|9_333|1"})
            )),
            "d|chat:333"
        );
        assert_eq!(
            room_key(&msg(json!({"device": "d", "key": "plain", "room": "방"}))),
            "d|plain"
        );
        assert_eq!(room_key(&msg(json!({"device": "d", "room": "방"}))), "d|방");
        assert!(!same_conversation(&group, &direct));
        let renamed =
            msg(json!({"device": "d", "room": "도윤", "sender": "서연", "chat_id": "222"}));
        assert!(same_conversation(&group, &renamed));
        assert!(!same_conversation(
            &group,
            &msg(json!({"device": "other", "chat_id": "222"}))
        ));
        let plain = msg(json!({"device": "d", "room": "방", "key": "a"}));
        assert!(same_conversation(
            &plain,
            &msg(json!({"device": "d", "room": "방", "key": "b"}))
        ));
    }

    #[test]
    fn admission_follows_the_policy() {
        let policy = json!({"version": 1, "reply_enabled": true, "owner_names": ["이서연"], "chats": [
            {"device": "d", "room": "이서연", "chat_id": "1", "senders": ["이서연"]},
            {"device": "d", "room": "도윤·하준", "chat_id": "2", "allow_all_senders": true, "auto_named": true, "reply": "mention"},
            {"device": "d", "room": "이름방", "senders": ["철수"], "reply": "none"}]});
        let p = Some(&policy);
        let owner =
            msg(json!({"device": "d", "chat_id": "1", "sender": "이서연", "room": "이서연"}));
        let stranger =
            msg(json!({"device": "d", "chat_id": "1", "sender": "누구", "room": "누구"}));
        let own = msg(json!({"device": "d", "chat_id": "1", "sender": "나", "is_self": 1}));
        let group = msg(json!({"device": "d", "chat_id": "2", "sender": "하준", "room": "하준"}));
        let named = msg(json!({"device": "d", "sender": "철수", "room": "이름방"}));
        assert!(allowed(p, &owner) && allowed(p, &own) && allowed(p, &group) && allowed(p, &named));
        assert!(!allowed(p, &stranger));
        assert!(!allowed(
            p,
            &msg(json!({"device": "x", "chat_id": "1", "sender": "이서연"}))
        ));
        assert!(!allowed(None, &owner));
        assert!(wants_reply(p, &owner, "아무 말"));
        assert!(!wants_reply(p, &named, "아무 말"));
        // SAFETY of the test: KAKAO_AGENT_NAME is not set in the test environment, so the default name applies.
        assert!(!wants_reply(p, &group, "누가 답해요"));
        assert!(wants_reply(p, &group, &format!("{} 답해 줘", agent_name())));
        let state = Msg::new();
        assert!(owner_present(p, &state, &owner));
        assert!(!owner_present(p, &state, &group));
        let spoken = msg(
            json!({"history": {"d|chat:2": [{"id": 1, "sender": "이서연", "self": false, "body": "x"}]}}),
        );
        assert!(owner_present(p, &spoken, &group));
        assert!(is_group(&group, chat_of(p, &group)));
        assert!(!is_group(&owner, chat_of(p, &owner)));
        assert!(is_group(
            &msg(json!({"room": "단톡", "sender": "철수"})),
            None
        ));
        assert!(reply_enabled(p) && !reply_enabled(None));
    }

    #[test]
    fn history_is_capped_ordered_and_skips_the_current_message() {
        let policy = json!({"version": 1, "chats": [{"device": "d", "room": "방", "chat_id": "1", "allow_all_senders": true}]});
        let mut state = load_state(Path::new("/nonexistent/state.json"));
        assert_eq!(state.get("cursor"), Some(&json!(0)));
        let make = |id: i64, time: i64, body: &str| {
            msg(
                json!({"id": id, "device": "d", "chat_id": "1", "sender": "하준", "body": body, "time": time}),
            )
        };
        assert!(record_history(
            &mut state,
            Some(&policy),
            &make(1, 30, "셋째")
        ));
        assert!(record_history(
            &mut state,
            Some(&policy),
            &make(2, 10, "첫째")
        ));
        assert!(!record_history(
            &mut state,
            Some(&policy),
            &make(2, 10, "첫째")
        ));
        assert!(!record_history(
            &mut state,
            Some(&policy),
            &make(3, 20, "  ")
        ));
        assert!(!record_history(
            &mut state,
            Some(&policy),
            &msg(json!({"id": 4, "device": "d", "chat_id": "9", "sender": "x", "body": "다른 방"}))
        ));
        assert!(record_history(
            &mut state,
            Some(&policy),
            &make(5, 20, &"가".repeat(600))
        ));
        let context = room_context(&state, &make(5, 20, ""));
        assert_eq!(
            context
                .iter()
                .map(|h| h["id"].as_i64().unwrap_or(0))
                .collect::<Vec<_>>(),
            [2, 1]
        );
        let stored = &state["history"]["d|chat:1"][2]["body"];
        assert_eq!(stored.as_str().map(|b| b.chars().count()), Some(500));
    }

    #[test]
    fn old_list_history_is_preserved_under_its_own_key() {
        let path =
            std::env::temp_dir().join(format!("kakao-bridge-state-{}.json", std::process::id()));
        std::fs::write(
            &path,
            r#"{"cursor": 7, "history": [{"id": 1, "body": "x"}], "custom": true}"#,
        )
        .expect("write");
        let state = load_state(&path);
        assert_eq!(state["cursor"], 7);
        assert_eq!(state["history"]["*"][0]["id"], 1);
        assert_eq!(state["custom"], true);
        let _ = std::fs::remove_file(&path);
    }
}
