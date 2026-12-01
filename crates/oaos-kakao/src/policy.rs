//! The allowlist policy file (`~/.hermes/state/kakaotalk-policy.json`), strict reading for the
//! MCP server. Fail closed: anything unreadable or invalid means no chat is allowed.

use serde_json::{Map, Value};
use std::path::Path;

const TOP_FIELDS: [&str; 5] = [
    "version",
    "reply_enabled",
    "chats",
    "auto_allow_new_rooms",
    "owner_names",
];
const CHAT_FIELDS: [&str; 10] = [
    "device",
    "room",
    "chat_id",
    "senders",
    "allow_all_senders",
    "reply",
    "mention",
    "auto_named",
    "registered_at",
    "minutes_post",
];

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Chat {
    pub device: String,
    pub room: String,
    pub chat_id: Option<String>,
    pub senders: Vec<String>,
    /// `allow_all_senders`: every speaker is recorded (group-chat archiving).
    pub everyone: bool,
    pub reply: Option<String>,
    pub minutes_post: bool,
}

impl Chat {
    /// The Kakao room id is authoritative: group notifications can carry the sender's name as
    /// the room name, which would merge a group into a 1:1 room of the same name.
    fn same_room(&self, message: &Map<String, Value>) -> bool {
        match &self.chat_id {
            Some(id) => message.get("chat_id").and_then(Value::as_str) == Some(id),
            None => message.get("room").and_then(Value::as_str) == Some(&self.room),
        }
    }

    /// Matches a room argument given as the label or the room id.
    pub fn named(&self, room: &str) -> bool {
        self.room == room || self.chat_id.as_deref() == Some(room)
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Policy {
    pub chats: Vec<Chat>,
    pub reply_enabled: bool,
    pub owners: Vec<String>,
}

fn exact(value: &Value) -> Option<&str> {
    value
        .as_str()
        .filter(|s| !s.trim().is_empty() && !s.contains('*') && !s.contains('?'))
}

impl Policy {
    pub fn from_value(value: &Value) -> Result<Policy, String> {
        let top = value
            .as_object()
            .filter(|o| o.get("version") == Some(&Value::from(1)))
            .ok_or("policy version must be 1")?;
        if top.keys().any(|k| !TOP_FIELDS.contains(&k.as_str())) {
            return Err("unknown policy fields".into());
        }
        let owners = match top.get("owner_names") {
            None => Vec::new(),
            Some(Value::Array(names)) => names
                .iter()
                .map(|n| {
                    n.as_str()
                        .filter(|s| !s.trim().is_empty())
                        .map(str::to_string)
                })
                .collect::<Option<Vec<_>>>()
                .ok_or("owner_names must be a list of names")?,
            Some(_) => return Err("owner_names must be a list of names".into()),
        };
        if !matches!(top.get("auto_allow_new_rooms"), None | Some(Value::Bool(_))) {
            return Err("auto_allow_new_rooms must be boolean".into());
        }
        let reply_enabled = match top.get("reply_enabled") {
            None => false,
            Some(Value::Bool(b)) => *b,
            Some(_) => return Err("reply_enabled must be boolean and chats must be a list".into()),
        };
        let chats = top
            .get("chats")
            .and_then(Value::as_array)
            .ok_or("reply_enabled must be boolean and chats must be a list")?;
        let mut clean = Vec::with_capacity(chats.len());
        for chat in chats {
            clean.push(Self::chat(chat)?);
        }
        Ok(Policy {
            chats: clean,
            reply_enabled,
            owners,
        })
    }

    fn chat(value: &Value) -> Result<Chat, String> {
        const SHAPE: &str = "chat must define device and room (optional senders, allow_all_senders, reply, mention)";
        const EXACT: &str = "exact nonempty identifiers required; wildcards forbidden";
        let chat = value
            .as_object()
            .filter(|o| o.contains_key("device") && o.contains_key("room"))
            .filter(|o| o.keys().all(|k| CHAT_FIELDS.contains(&k.as_str())))
            .ok_or(SHAPE)?;
        let everyone = match chat.get("allow_all_senders") {
            None => false,
            Some(Value::Bool(b)) => *b,
            Some(_) => return Err("allow_all_senders must be boolean".into()),
        };
        let senders =
            match chat.get("senders") {
                None => &Vec::new(),
                Some(Value::Array(list)) => list,
                Some(_) => return Err(
                    "senders must be a nonempty exact-name list unless allow_all_senders is true"
                        .into(),
                ),
            };
        if senders.is_empty() && !everyone {
            return Err(
                "senders must be a nonempty exact-name list unless allow_all_senders is true"
                    .into(),
            );
        }
        let reply = match chat.get("reply") {
            None => None,
            Some(Value::String(mode)) if ["all", "mention", "none"].contains(&mode.as_str()) => {
                Some(mode.clone())
            }
            Some(_) => return Err("reply must be all, mention or none".into()),
        };
        let chat_id = match chat.get("chat_id") {
            None | Some(Value::Null) => None,
            Some(Value::String(id)) if !id.is_empty() && id.chars().all(|c| c.is_ascii_digit()) => {
                Some(id.clone())
            }
            Some(_) => return Err("chat_id must be the numeric Kakao room id string".into()),
        };
        let device = chat.get("device").and_then(exact).ok_or(EXACT)?;
        let room = chat.get("room").and_then(exact).ok_or(EXACT)?;
        let senders = senders
            .iter()
            .map(|s| exact(s).map(str::to_string))
            .collect::<Option<Vec<_>>>()
            .ok_or(EXACT)?;
        Ok(Chat {
            device: device.to_string(),
            room: room.to_string(),
            chat_id,
            senders,
            everyone,
            reply,
            minutes_post: chat.get("minutes_post") == Some(&Value::Bool(true)),
        })
    }

    /// Reads the policy file. `Err` carries the reason shown by the `status` tool.
    pub fn load(path: &Path) -> Result<Policy, String> {
        if !path.is_file() {
            return Err("policy_file_missing".into());
        }
        let invalid = |reason: String| {
            format!(
                "policy_invalid: {}",
                reason.chars().take(200).collect::<String>()
            )
        };
        let text = std::fs::read_to_string(path).map_err(|e| invalid(e.to_string()))?;
        let value: Value =
            serde_json::from_str(&text).map_err(|e| invalid(format!("invalid JSON: {e}")))?;
        Policy::from_value(&value).map_err(invalid)
    }

    /// Room-level admission: an `allow_all_senders` room admits every speaker; otherwise only the
    /// listed exact sender names. The agent account's own messages in an allowlisted room always
    /// belong to that room's record.
    pub fn allows(&self, message: &Map<String, Value>) -> bool {
        let is_self = matches!(message.get("is_self"), Some(Value::Bool(true)))
            || message.get("is_self") == Some(&Value::from(1));
        let sender = message.get("sender").and_then(Value::as_str);
        let device = message.get("device").and_then(Value::as_str);
        self.chats.iter().any(|chat| {
            device == Some(&chat.device)
                && chat.same_room(message)
                && (chat.everyone
                    || is_self
                    || sender.is_some_and(|s| chat.senders.iter().any(|x| x == s)))
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn message(value: Value) -> Map<String, Value> {
        value.as_object().cloned().unwrap_or_default()
    }

    #[test]
    fn requires_exact_chat_sender_and_device() {
        let p = Policy::from_value(&json!({"version": 1, "reply_enabled": false, "chats": [
            {"device": "phone", "room": "승인방", "senders": ["alice"]}]}))
        .expect("valid policy");
        assert!(p.allows(&message(
            json!({"device": "phone", "room": "승인방", "sender": "alice"})
        )));
        for (field, value) in [
            ("device", "other"),
            ("room", "승인방2"),
            ("sender", "Alice"),
        ] {
            let mut m = message(json!({"device": "phone", "room": "승인방", "sender": "alice"}));
            m.insert(field.to_string(), json!(value));
            assert!(!p.allows(&m), "{field}");
        }
        assert!(p.allows(&message(
            json!({"device": "phone", "room": "승인방", "sender": "x", "is_self": 1})
        )));
        assert!(p.allows(&message(
            json!({"device": "phone", "room": "승인방", "sender": "x", "is_self": true})
        )));
        assert!(!p.allows(&message(
            json!({"device": "phone", "room": "승인방", "sender": "x", "is_self": 0})
        )));
    }

    #[test]
    fn invalid_policies_are_refused() {
        for bad in [
            json!({}),
            json!([]),
            json!({"version": 2, "chats": []}),
            json!({"version": 1}),
            json!({"version": 1, "chats": [], "reply_enabled": "true"}),
            json!({"version": 1, "chats": [], "extra": 1}),
            json!({"version": 1, "chats": [], "owner_names": [""]}),
            json!({"version": 1, "chats": [], "auto_allow_new_rooms": 1}),
            json!({"version": 1, "chats": [{"device": "*", "room": "a", "senders": ["b"]}]}),
            json!({"version": 1, "chats": [{"device": "d", "room": "a", "senders": ["b?"]}]}),
            json!({"version": 1, "chats": [{"device": "d", "room": "a"}]}),
            json!({"version": 1, "chats": [{"device": "d", "room": "a", "senders": []}]}),
            json!({"version": 1, "chats": [{"device": "d", "senders": ["b"]}]}),
            json!({"version": 1, "chats": [{"device": "d", "room": "a", "senders": ["b"], "x": 1}]}),
            json!({"version": 1, "chats": [{"device": "d", "room": "a", "senders": ["b"], "reply": "always"}]}),
            json!({"version": 1, "chats": [{"device": "d", "room": "a", "senders": ["b"], "chat_id": "12a"}]}),
            json!({"version": 1, "chats": [{"device": "d", "room": "a", "senders": ["b"], "chat_id": 12}]}),
            json!({"version": 1, "chats": [{"device": "d", "room": "a", "allow_all_senders": "yes"}]}),
        ] {
            assert!(Policy::from_value(&bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn accepts_auto_registration_fields() {
        let p = Policy::from_value(&json!({"version": 1, "reply_enabled": true, "auto_allow_new_rooms": true,
            "owner_names": ["이서연"], "chats": [
            {"device": "d", "room": "이서연·하준", "chat_id": "484698782885662", "allow_all_senders": true,
             "auto_named": true, "registered_at": "2026-11-17T21:00:00+0900", "reply": "mention",
             "mention": ["코코"], "minutes_post": true}]}))
        .expect("valid policy");
        assert_eq!(p.owners, ["이서연"]);
        assert!(p.chats[0].everyone && p.chats[0].minutes_post);
        assert_eq!(p.chats[0].reply.as_deref(), Some("mention"));
    }

    #[test]
    fn chat_id_keeps_group_and_one_to_one_apart() {
        let p = Policy::from_value(&json!({"version": 1, "chats": [
            {"device": "d", "room": "서연", "chat_id": "111", "senders": ["서연"]},
            {"device": "d", "room": "단톡", "chat_id": "222", "allow_all_senders": true}]}))
        .expect("valid policy");
        // a group notification that carries the sender's name as its room name
        assert!(p.allows(&message(
            json!({"device": "d", "room": "서연", "sender": "도윤", "chat_id": "222"})
        )));
        assert!(!p.allows(&message(
            json!({"device": "d", "room": "서연", "sender": "도윤", "chat_id": "111"})
        )));
        assert!(!p.allows(&message(
            json!({"device": "d", "room": "서연", "sender": "서연"})
        )));
    }
}
