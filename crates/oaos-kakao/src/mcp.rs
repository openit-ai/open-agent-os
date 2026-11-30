//! MCP server over stdio (newline-delimited JSON-RPC 2.0). Tools only.
//!
//! The tool list (names, descriptions, input schemas) is the one the Python server published, so
//! agents see the same contract.

use crate::client::RelayClient;
use crate::service::KakaoService;
use crate::share::Shares;
use crate::util;
use serde_json::{Map, Value, json};
use std::io::{BufRead, Write};
use std::time::Duration;

const TOOLS: &str = include_str!("mcp_tools.json");
/// Protocol revisions this server speaks; the newest is offered when the client asks for another.
const PROTOCOLS: [&str; 4] = ["2025-11-25", "2025-06-18", "2025-03-26", "2024-11-05"];
const TIME_FORMAT: &str = "time must be YYYY-MM-DD[ HH:MM[:SS]] (KST) or epoch ms";

pub struct Server {
    service: KakaoService,
    shares: Shares,
    definitions: Value,
}

impl Server {
    pub fn from_env() -> Result<Server, String> {
        let state = util::state_dir();
        let url = util::env_nonempty("KAKAO_RELAY_URL")
            .unwrap_or_else(|| format!("http://127.0.0.1:{}", util::DEFAULT_PORT));
        let key = util::load_relay_key().unwrap_or_default();
        let client = RelayClient::new(&url, &key, Duration::from_secs(4))?;
        let service = KakaoService::new(
            client,
            util::env_path("KAKAOTALK_POLICY", state.join("kakaotalk-policy.json")),
            util::env_path("KAKAOTALK_STATE", state.join("kakaotalk-mcp")),
        );
        let definitions =
            serde_json::from_str(TOOLS).map_err(|e| format!("tool definitions: {e}"))?;
        Ok(Server {
            service,
            shares: Shares::from_env(),
            definitions,
        })
    }

    /// Serves until stdin closes.
    pub fn run(&mut self) -> std::io::Result<()> {
        let stdin = std::io::stdin();
        let mut stdout = std::io::stdout();
        for line in stdin.lock().lines() {
            let line = line?;
            if line.trim().is_empty() {
                continue;
            }
            if let Some(response) = self.handle_line(&line) {
                stdout.write_all(response.to_string().as_bytes())?;
                stdout.write_all(b"\n")?;
                stdout.flush()?;
            }
        }
        Ok(())
    }

    fn handle_line(&mut self, line: &str) -> Option<Value> {
        let message: Value = match serde_json::from_str(line) {
            Ok(value) => value,
            Err(_) => {
                return Some(
                    json!({"jsonrpc": "2.0", "id": null, "error": {"code": -32700, "message": "Parse error"}}),
                );
            }
        };
        let id = message.get("id").cloned();
        let method = message.get("method").and_then(Value::as_str)?;
        let params = message.get("params").cloned().unwrap_or_else(|| json!({}));
        // Notifications carry no id and get no answer.
        let id = id?;
        let result = match method {
            "initialize" => Ok(self.initialize(&params)),
            "ping" => Ok(json!({})),
            "tools/list" => Ok(json!({"tools": self.definitions["tools"]})),
            "tools/call" => Ok(self.call(&params)),
            "resources/list" => Ok(json!({"resources": []})),
            "resources/templates/list" => Ok(json!({"resourceTemplates": []})),
            "prompts/list" => Ok(json!({"prompts": []})),
            other => Err(json!({"code": -32601, "message": "Method not found", "data": other})),
        };
        Some(match result {
            Ok(result) => json!({"jsonrpc": "2.0", "id": id, "result": result}),
            Err(error) => json!({"jsonrpc": "2.0", "id": id, "error": error}),
        })
    }

    fn initialize(&self, params: &Value) -> Value {
        let requested = params
            .get("protocolVersion")
            .and_then(Value::as_str)
            .unwrap_or("");
        let version = if PROTOCOLS.contains(&requested) {
            requested
        } else {
            PROTOCOLS[0]
        };
        json!({
            "protocolVersion": version,
            "capabilities": {"tools": {"listChanged": false}},
            "serverInfo": {"name": "kakaotalk", "version": env!("CARGO_PKG_VERSION")},
            "instructions": self.definitions["instructions"],
        })
    }

    fn call(&mut self, params: &Value) -> Value {
        let name = params.get("name").and_then(Value::as_str).unwrap_or("");
        let empty = Map::new();
        let arguments = params
            .get("arguments")
            .and_then(Value::as_object)
            .unwrap_or(&empty);
        let known = self.definitions["tools"]
            .as_array()
            .is_some_and(|tools| tools.iter().any(|t| t["name"] == name));
        if !known {
            return tool_text(&format!("Unknown tool: {name}"), true);
        }
        match self.dispatch(
            name,
            &Args {
                name,
                values: arguments,
            },
        ) {
            Ok(result) => tool_text(
                &serde_json::to_string_pretty(&result).unwrap_or_default(),
                false,
            ),
            Err(problem) => tool_text(&format!("Error executing tool {name}: {problem}"), true),
        }
    }

    fn dispatch(&mut self, name: &str, a: &Args<'_>) -> Result<Value, String> {
        Ok(match name {
            "status" => self.service.status(),
            "list_rooms" => self.service.list_rooms(),
            "list_messages" => {
                let (since, limit) = (a.int("since", Some(0))?, a.int("limit", Some(50))?);
                self.service.list_messages(since, limit)
            }
            "reply_message" => {
                let (message_id, room, sender) = (
                    a.int("message_id", None)?,
                    a.text("room", None)?,
                    a.text("sender", None)?,
                );
                let (text, operation_id, confirmed) = (
                    a.text("text", None)?,
                    a.text("operation_id", None)?,
                    a.flag("confirmed", false)?,
                );
                self.service.reply_message(
                    message_id,
                    &room,
                    &sender,
                    &text,
                    &operation_id,
                    confirmed,
                )
            }
            "reply_result" => self.service.reply_result(&a.text("operation_id", None)?),
            "post_to_room" => {
                let (room, text) = (a.text("room", None)?, a.text("text", None)?);
                let (operation_id, confirmed) =
                    (a.text("operation_id", None)?, a.flag("confirmed", false)?);
                self.service
                    .post_to_room(&room, &text, &operation_id, confirmed)
            }
            "share_file" => {
                let (path, days) = (a.text("path", None)?, a.int("days", Some(7))?);
                self.shares
                    .share_file(&path, days)
                    .unwrap_or_else(|e| e.failure())
            }
            "get_transcript" => {
                let (room, start, end) = (
                    a.text("room", None)?,
                    a.text("start", Some(""))?,
                    a.text("end", Some(""))?,
                );
                let (device, limit) = (a.text("device", Some(""))?, a.int("limit", Some(2000))?);
                self.transcript(&room, &start, &end, &device, limit)
            }
            "search_messages" => {
                let (query, room) = (a.text("query", None)?, a.text("room", Some(""))?);
                let (start, end, limit) = (
                    a.text("start", Some(""))?,
                    a.text("end", Some(""))?,
                    a.int("limit", Some(50))?,
                );
                self.search(&query, &room, &start, &end, limit)
            }
            _ => return Err("not implemented".into()),
        })
    }

    fn transcript(
        &mut self,
        room: &str,
        start: &str,
        end: &str,
        device: &str,
        limit: i64,
    ) -> Value {
        let now = util::now_ms();
        let range = to_ms(end, now)
            .and_then(|end_ms| Ok((to_ms(start, end_ms - 24 * 3600 * 1000)?, end_ms)));
        let Ok((start_ms, end_ms)) = range else {
            return json!({"ok": false, "error": {"code": "invalid_argument", "detail": TIME_FORMAT}});
        };
        let device = Some(device).filter(|d| !d.is_empty());
        let mut result = self
            .service
            .get_transcript(room, start_ms, end_ms, device, limit);
        if result["ok"] == true {
            let agent = result["agent_name"].as_str().unwrap_or("").to_string();
            let mut lines: Vec<String> = Vec::new();
            let mut day = None;
            for m in result["messages"].as_array().into_iter().flatten() {
                let (year, month, date, hour, minute, _) =
                    util::kst(m["time"].as_i64().unwrap_or(0));
                if day != Some((year, month, date)) {
                    day = Some((year, month, date));
                    lines.push(format!("--- {year:04}-{month:02}-{date:02} ---"));
                }
                let who = if m["is_self"] == true {
                    agent.as_str()
                } else {
                    m["sender"].as_str().unwrap_or("")
                };
                let body = m["body"]
                    .as_str()
                    .filter(|b| !b.is_empty())
                    .unwrap_or("(첨부)");
                lines.push(format!("[{hour:02}:{minute:02}] {who}: {body}"));
                lines.extend(attachment_lines(m));
            }
            result["text"] = json!(lines.join("\n"));
        }
        result
    }

    fn search(&self, query: &str, room: &str, start: &str, end: &str, limit: i64) -> Value {
        let bound = |text: &str| {
            if text.is_empty() {
                Ok(None)
            } else {
                to_ms(text, 0).map(Some)
            }
        };
        let (Ok(start_ms), Ok(end_ms)) = (bound(start), bound(end)) else {
            return json!({"ok": false, "error": {"code": "invalid_argument", "detail": TIME_FORMAT}});
        };
        let room = Some(room).filter(|r| !r.is_empty());
        let mut result = self
            .service
            .search_messages(query, room, start_ms, end_ms, limit);
        if result["ok"] == true {
            let mut blocks: Vec<String> = Vec::new();
            for m in result["messages"].as_array().into_iter().flatten() {
                let (year, month, date, hour, minute, _) =
                    util::kst(m["time"].as_i64().unwrap_or(0));
                let mut lines = vec![format!(
                    "[{} {year:04}-{month:02}-{date:02} {hour:02}:{minute:02}] {}: {}",
                    m["room"].as_str().unwrap_or(""),
                    m["speaker"].as_str().unwrap_or(""),
                    m["body"].as_str().unwrap_or("")
                )];
                lines.extend(attachment_lines(m));
                blocks.push(lines.join("\n"));
            }
            result["text"] = json!(blocks.join("\n"));
        }
        result
    }
}

fn tool_text(text: &str, is_error: bool) -> Value {
    json!({"content": [{"type": "text", "text": text}], "isError": is_error})
}

/// Photo descriptions under a transcript line.
fn attachment_lines(message: &Value) -> Vec<String> {
    let mut out = Vec::new();
    for a in message["attachments"].as_array().into_iter().flatten() {
        let label = match a["kind"].as_str() {
            Some("image_text") => "사진",
            Some("voice_text") => "음성",
            _ => continue,
        };
        if let Some(text) = a["text"].as_str().filter(|t| !t.is_empty()) {
            out.push(format!(
                "    └ [{label}] {}",
                text.split_whitespace().collect::<Vec<_>>().join(" ")
            ));
        }
    }
    out
}

/// `2026-11-17`, `2026-11-17 14:30[:05]` (KST) or epoch milliseconds; empty gives `default_ms`.
fn to_ms(value: &str, default_ms: i64) -> Result<i64, ()> {
    let text = value.trim();
    if text.is_empty() {
        return Ok(default_ms);
    }
    if text.bytes().all(|b| b.is_ascii_digit()) {
        return text.parse().map_err(|_| ());
    }
    let (date, time) = text
        .split_once(' ')
        .map_or((text, None), |(d, t)| (d, Some(t.trim())));
    let number = |part: &str| -> Result<u32, ()> {
        if part.is_empty() || part.len() > 4 || !part.bytes().all(|b| b.is_ascii_digit()) {
            return Err(());
        }
        part.parse().map_err(|_| ())
    };
    let fields: Vec<u32> = date.split('-').map(number).collect::<Result<_, _>>()?;
    let [year, month, day] = fields[..] else {
        return Err(());
    };
    let clock: Vec<u32> = match time {
        None => vec![0, 0, 0],
        Some(t) => {
            let mut parts: Vec<u32> = t.split(':').map(number).collect::<Result<_, _>>()?;
            if !(2..=3).contains(&parts.len()) {
                return Err(());
            }
            parts.resize(3, 0);
            parts
        }
    };
    if clock[0] > 23 || clock[1] > 59 || clock[2] > 59 {
        return Err(());
    }
    let ms = util::kst_to_ms(i64::from(year), month, day, clock[0], clock[1], clock[2]);
    // A date that does not exist (02-30) fails the round trip.
    if util::kst(ms) != (i64::from(year), month, day, clock[0], clock[1], clock[2]) {
        return Err(());
    }
    Ok(ms)
}

/// Tool arguments with the lenient coercions the Python server's schema validation applied.
struct Args<'a> {
    name: &'a str,
    values: &'a Map<String, Value>,
}

impl Args<'_> {
    fn problem(&self, field: &str, expected: &str) -> String {
        format!(
            "1 validation error for {}Arguments\n{field}\n  {expected}",
            self.name
        )
    }

    fn int(&self, field: &str, default: Option<i64>) -> Result<i64, String> {
        match self.values.get(field) {
            None => default.ok_or_else(|| self.problem(field, "Field required")),
            Some(Value::Number(n)) => n
                .as_i64()
                .or_else(|| {
                    n.as_f64()
                        .filter(|f| f.fract() == 0.0 && f.abs() < 9.0e18)
                        .map(|f| {
                            #[allow(clippy::cast_possible_truncation)]
                            let whole = f as i64;
                            whole
                        })
                })
                .ok_or_else(|| self.problem(field, "Input should be a valid integer")),
            Some(Value::String(s)) => s.trim().parse().map_err(|_| {
                self.problem(
                    field,
                    "Input should be a valid integer, unable to parse string as an integer",
                )
            }),
            Some(_) => Err(self.problem(field, "Input should be a valid integer")),
        }
    }

    fn text(&self, field: &str, default: Option<&str>) -> Result<String, String> {
        match self.values.get(field) {
            None => default
                .map(str::to_string)
                .ok_or_else(|| self.problem(field, "Field required")),
            Some(Value::String(s)) => Ok(s.clone()),
            Some(_) => Err(self.problem(field, "Input should be a valid string")),
        }
    }

    fn flag(&self, field: &str, default: bool) -> Result<bool, String> {
        match self.values.get(field) {
            None => Ok(default),
            Some(Value::Bool(b)) => Ok(*b),
            Some(Value::String(s))
                if ["true", "1", "yes", "on"].contains(&s.to_lowercase().as_str()) =>
            {
                Ok(true)
            }
            Some(Value::String(s))
                if ["false", "0", "no", "off"].contains(&s.to_lowercase().as_str()) =>
            {
                Ok(false)
            }
            Some(Value::Number(n)) if n.as_i64() == Some(1) => Ok(true),
            Some(Value::Number(n)) if n.as_i64() == Some(0) => Ok(false),
            Some(_) => Err(self.problem(field, "Input should be a valid boolean")),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn time_arguments() {
        assert_eq!(to_ms("", 7), Ok(7));
        assert_eq!(to_ms("1794893405000", 0), Ok(1_794_893_405_000));
        assert_eq!(to_ms("2026-11-17 14:30:05", 0), Ok(1_794_893_405_000));
        assert_eq!(to_ms(" 2026-11-17 14:30 ", 0), Ok(1_794_893_400_000));
        assert_eq!(to_ms("2026-11-17", 0), Ok(1_794_841_200_000));
        assert_eq!(to_ms("2026-1-5", 0), to_ms("2026-01-05", 0));
        for bad in [
            "2026-02-30",
            "2026-13-01",
            "2026-11-17 24:00",
            "2026-11-17 10",
            "yesterday",
            "2026/11/17",
            "2026-11-17T10:00",
            "-5",
        ] {
            assert_eq!(to_ms(bad, 0), Err(()), "{bad}");
        }
    }

    #[test]
    fn attachment_lines_collapse_whitespace() {
        let m = json!({"attachments": [{"kind": "image", "path": "/a.jpg", "text": null},
                                        {"kind": "image_text", "path": "/a.jpg", "text": "강아지\n 두  마리"},
                                        {"kind": "image_text", "path": "/b.jpg", "text": ""}]});
        assert_eq!(attachment_lines(&m), ["    └ [사진] 강아지 두 마리"]);
    }

    #[test]
    fn argument_coercion() {
        let values =
            json!({"a": 5, "b": "7", "c": 2.0, "d": "x", "e": true, "f": "true", "g": 1.5})
                .as_object()
                .cloned()
                .unwrap_or_default();
        let args = Args {
            name: "t",
            values: &values,
        };
        assert_eq!(args.int("a", None), Ok(5));
        assert_eq!(args.int("b", None), Ok(7));
        assert_eq!(args.int("c", None), Ok(2));
        assert_eq!(args.int("missing", Some(9)), Ok(9));
        assert!(args.int("missing", None).is_err());
        assert!(args.int("d", None).is_err());
        assert!(args.int("e", None).is_err());
        assert!(args.int("g", None).is_err());
        assert_eq!(args.flag("e", false), Ok(true));
        assert_eq!(args.flag("f", false), Ok(true));
        assert_eq!(args.flag("missing", false), Ok(false));
        assert!(args.flag("d", false).is_err());
        assert_eq!(args.text("d", None).as_deref(), Ok("x"));
        assert!(args.text("a", None).is_err());
    }
}
