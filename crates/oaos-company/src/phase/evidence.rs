// SPDX-License-Identifier: BUSL-1.1
// Company edition: see LICENSE-COMPANY at the repository root.
//! `editions/company/lib/evidence.py`: the phase evidence JSON of one read-back run
//! (company-design 9, O8; docs/spec/company-stages.md §6). Same rows, redaction, SHA-256 and
//! serialization (`json.dump(ensure_ascii=False, indent=1, sort_keys=True)` + newline), so the
//! file is byte-identical to the Python output for the same input.

use std::collections::BTreeMap;
use std::io::Write as _;
use std::os::unix::fs::{OpenOptionsExt as _, PermissionsExt as _};
use std::sync::LazyLock;

use regex::Regex;
use sha2::Digest as _;

use crate::pystr;
use crate::service::pyjson;

fn re(pattern: &str) -> Regex {
    Regex::new(pattern).unwrap_or_else(|_| unreachable!())
}

/// Python `\s` / `\S` in a `str` pattern (Unicode whitespace plus U+001C..U+001F).
const WS: &str = r"[\s\x1c-\x1f]";
const NWS: &str = r"[^\s\x1c-\x1f]";

static ROW: LazyLock<Regex> = LazyLock::new(|| {
    re(&format!(
        r"^(?:[0-9]+{WS}+)?(?P<name>{NWS}.*?){WS}+(?P<status>PASS|FAIL|MANUAL|SKIP)(?:{WS}+(?P<detail>.*))?$"
    ))
});
static SUMMARY: LazyLock<Regex> =
    LazyLock::new(|| re(r"^Summary: PASS=([0-9]+) FAIL=([0-9]+) MANUAL=([0-9]+) SKIP=([0-9]+)$"));
static SECRET_NAME: LazyLock<Regex> = LazyLock::new(|| {
    re(r"(?i)(KEY|SECRET|TOKEN|PASSWORD|PASSWD|CREDENTIAL|SIGNING|COOKIE|PGPASS)")
});
static PATTERNS: LazyLock<Vec<(Regex, &'static str)>> = LazyLock::new(|| {
    vec![
        (
            re(&format!(
                r"(?i)\b([A-Za-z0-9_]*(?:key|secret|token|password|passwd|credential)[A-Za-z0-9_]*)({WS}*[=:]{WS}*){NWS}+"
            )),
            "${1}${2}[REDACTED]",
        ),
        (
            re(&format!(r"(?i)\bbearer{WS}+{NWS}+")),
            "Bearer [REDACTED]",
        ),
        (re(r"\b[0-9a-fA-F]{40,}\b"), "[REDACTED]"),
        (re(r"[A-Za-z0-9+/_-]{32,}={0,2}"), "[REDACTED]"),
        (re(&format!(r"SCRAM-SHA-256\${NWS}+")), "[REDACTED]"),
    ]
});
static ENVIRONMENT: LazyLock<Regex> = LazyLock::new(|| re(r"^E-[A-Za-z0-9_-]{1,64}$"));
static PHASE: LazyLock<Regex> = LazyLock::new(|| re(r"^c(0[1-9]|1[0-9]|20)$"));

/// Python `re.match(pattern + "$")`: `$` also matches before one final newline.
fn py_full_match(regex: &Regex, value: &str) -> bool {
    regex.is_match(value) || value.strip_suffix('\n').is_some_and(|v| regex.is_match(v))
}

/// `open(path, encoding="utf-8", errors="replace").read()` (universal newlines).
fn read(path: &str) -> String {
    let Ok(bytes) = std::fs::read(path) else {
        return String::new();
    };
    String::from_utf8_lossy(&bytes)
        .replace("\r\n", "\n")
        .replace('\r', "\n")
}

/// `secret_values(home)`: longest first, equal lengths in code-point order.
pub fn secret_values(home: &str, environ: &[(String, String)]) -> Vec<String> {
    let mut values: Vec<String> = Vec::new();
    let config = format!("{home}/.config/oaos-company");
    for line in pystr::splitlines(&read(&format!("{config}/.env"))) {
        if let Some((name, value)) = line.split_once('=') {
            let value = pystr::strip(value);
            if SECRET_NAME.is_match(name) && value.chars().count() >= 6 {
                values.push(value.to_owned());
            }
        }
    }
    for line in pystr::splitlines(&read(&format!("{config}/db-jobs.pgpass"))) {
        let parts: Vec<&str> = line.split(':').collect();
        if parts.len() == 5 && parts[4].chars().count() >= 6 {
            values.push(parts[4].to_owned());
        }
    }
    for (name, value) in environ {
        if SECRET_NAME.is_match(name) && value.chars().count() >= 6 {
            values.push(value.clone());
        }
    }
    values.sort_by(|a, b| {
        b.chars()
            .count()
            .cmp(&a.chars().count())
            .then_with(|| a.cmp(b))
    });
    values.dedup();
    values
}

pub fn redact(text: &str, values: &[String]) -> String {
    let mut text = text.to_owned();
    for value in values {
        if !value.is_empty() {
            text = text.replace(value.as_str(), "[REDACTED]");
        }
    }
    for (pattern, replacement) in PATTERNS.iter() {
        text = pattern.replace_all(&text, *replacement).into_owned();
    }
    text
}

fn environment_id(home: &str, environ: &[(String, String)]) -> String {
    let conf = read(&format!("{home}/.config/oaos-company/deployment.conf"));
    for line in pystr::splitlines(&conf) {
        if let Some(rest) = line.strip_prefix("OAOS_COMPANY_E_ID=") {
            let value = pystr::strip(rest);
            if py_full_match(&ENVIRONMENT, value) {
                return value.to_owned();
            }
        }
    }
    let value = environ
        .iter()
        .find(|(k, _)| k == "OAOS_COMPANY_E_ID")
        .map(|(_, v)| v.clone())
        .unwrap_or_default();
    if py_full_match(&ENVIRONMENT, &value) {
        value
    } else {
        "unknown".into()
    }
}

/// `str(state.get("stages", {}).get(phase, {}).get("status", "pending"))`, else "unknown".
fn final_state(home: &str, phase: &str) -> String {
    let Ok(bytes) = std::fs::read(format!("{home}/.oaos-install/company-state.json")) else {
        return "unknown".into();
    };
    let Ok(text) = String::from_utf8(bytes) else {
        return "unknown".into();
    };
    let Some(state) = pyjson::loads(&text) else {
        return "unknown".into();
    };
    let dict = |v: &pyjson::Value| matches!(v, pyjson::Value::Dict(_));
    if !dict(&state) {
        return "unknown".into();
    }
    let empty = pyjson::Value::Dict(Vec::new());
    let stages = state.get("stages").unwrap_or(&empty);
    if !dict(stages) {
        return "unknown".into();
    }
    let entry = stages.get(phase).unwrap_or(&empty);
    if !dict(entry) {
        return "unknown".into();
    }
    match entry.get("status") {
        None => "pending".into(),
        Some(value) => pyjson::py_str(value),
    }
}

fn rollback_reference(phase: &str, environ: &[(String, String)]) -> Option<String> {
    let directory = environ
        .iter()
        .find(|(k, _)| k == "OAOS_COMPANY_ROLLBACK_DIR")
        .map(|(_, v)| v.clone())
        .unwrap_or_default();
    if directory.is_empty() || !std::path::Path::new(&directory).is_dir() {
        return None;
    }
    let pattern = re(&format!(
        r"^{}-[0-9]{{8}}T[0-9]{{6}}Z\.[A-Za-z0-9]+$",
        regex::escape(phase)
    ));
    let mut names: Vec<String> = std::fs::read_dir(&directory)
        .ok()?
        .filter_map(|e| e.ok()?.file_name().into_string().ok())
        .filter(|name| py_full_match(&pattern, name))
        .collect();
    names.sort();
    names.pop()
}

/// A JSON value for the evidence document (sorted keys on output).
enum J {
    Null,
    Bool(bool),
    Int(i64),
    Str(String),
    List(Vec<J>),
    Obj(BTreeMap<String, J>),
}

fn obj<const N: usize>(items: [(&str, J); N]) -> J {
    J::Obj(items.into_iter().map(|(k, v)| (k.to_owned(), v)).collect())
}
fn s(value: &str) -> J {
    J::Str(value.to_owned())
}

/// `json.dumps(str, ensure_ascii=False)`
fn quote(value: &str, out: &mut String) {
    out.push('"');
    for c in value.chars() {
        match c {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            '\u{08}' => out.push_str("\\b"),
            '\u{0c}' => out.push_str("\\f"),
            c if (c as u32) < 0x20 => out.push_str(&format!("\\u{:04x}", c as u32)),
            c => out.push(c),
        }
    }
    out.push('"');
}

/// `json.dump(indent=1, sort_keys=True, ensure_ascii=False)`
fn dump(value: &J, depth: usize, out: &mut String) {
    match value {
        J::Null => out.push_str("null"),
        J::Bool(b) => out.push_str(if *b { "true" } else { "false" }),
        J::Int(n) => out.push_str(&n.to_string()),
        J::Str(text) => quote(text, out),
        J::List(items) if items.is_empty() => out.push_str("[]"),
        J::Obj(map) if map.is_empty() => out.push_str("{}"),
        J::List(items) => {
            out.push('[');
            for (i, item) in items.iter().enumerate() {
                if i > 0 {
                    out.push(',');
                }
                out.push('\n');
                out.push_str(&" ".repeat(depth + 1));
                dump(item, depth + 1, out);
            }
            out.push('\n');
            out.push_str(&" ".repeat(depth));
            out.push(']');
        }
        J::Obj(map) => {
            out.push('{');
            for (i, (key, item)) in map.iter().enumerate() {
                if i > 0 {
                    out.push(',');
                }
                out.push('\n');
                out.push_str(&" ".repeat(depth + 1));
                quote(key, out);
                out.push_str(": ");
                dump(item, depth + 1, out);
            }
            out.push('\n');
            out.push_str(&" ".repeat(depth));
            out.push('}');
        }
    }
}

/// `build(phase, code, started, finished, output, home)` serialized with its final newline.
pub fn build(
    phase: &str,
    code: i64,
    started: &str,
    finished: &str,
    output: &str,
    home: &str,
    environ: &[(String, String)],
) -> String {
    let values = secret_values(home, environ);
    let redacted = redact(output, &values);
    let mut checks = Vec::new();
    let mut manual = Vec::new();
    let mut summary = J::Null;
    for line in pystr::splitlines(&redacted) {
        let line = line.trim_end_matches(pystr::is_space);
        if let Some(caps) = SUMMARY.captures(line) {
            let n = |i: usize| J::Int(caps[i].parse().unwrap_or(0));
            summary = obj([
                ("pass", n(1)),
                ("fail", n(2)),
                ("manual", n(3)),
                ("skip", n(4)),
            ]);
            continue;
        }
        let Some(caps) = ROW.captures(line) else {
            continue;
        };
        if line.starts_with("CHECK ") || line.starts_with("Summary") {
            continue;
        }
        let name = re(&format!("{WS}+"))
            .replace_all(&caps["name"], " ")
            .into_owned();
        let name = pystr::strip(&name).to_owned();
        let status = caps["status"].to_owned();
        if status == "MANUAL" {
            manual.push(obj([
                ("name", s(&name)),
                ("status", s("pending")),
                ("owner_role", s("E operator")),
            ]));
        }
        checks.push(obj([("name", s(&name)), ("status", J::Str(status))]));
    }
    let reference = rollback_reference(phase, environ);
    let result = if reference.is_some() {
        "snapshot_available"
    } else {
        "not_required"
    };
    let digest = sha2::Sha256::digest(redacted.as_bytes());
    let sha: String = digest.iter().map(|b| format!("{b:02x}")).collect();
    let document = obj([
        ("schema", s("oaos-company-evidence/1")),
        ("phase", s(phase)),
        ("environment", J::Str(environment_id(home, environ))),
        ("started_at", s(started)),
        ("finished_at", s(finished)),
        (
            "verify",
            obj([
                (
                    "command",
                    J::Str(format!(
                        "bash bootstrap/verify/company-verify.sh --phase {phase} --read-back"
                    )),
                ),
                ("exit_code", J::Int(code)),
            ]),
        ),
        ("checks", J::List(checks)),
        ("summary", summary),
        ("manual", J::List(manual)),
        (
            "rollback",
            obj([
                ("performed", J::Bool(false)),
                ("reference", reference.map_or(J::Null, J::Str)),
                ("result", s(result)),
            ]),
        ),
        ("final_state", J::Str(final_state(home, phase))),
        (
            "stdout",
            obj([("redacted", J::Str(redacted)), ("sha256", J::Str(sha))]),
        ),
    ]);
    let mut out = String::new();
    dump(&document, 0, &mut out);
    out.push('\n');
    out
}

/// `write(document, home, phase)`: a new 0600 file in the 0700 evidence directory.
pub fn write(text: &str, home: &str, phase: &str) -> Option<String> {
    let directory = format!("{home}/.oaos-install/evidence");
    std::fs::create_dir_all(&directory).ok()?;
    std::fs::set_permissions(&directory, std::fs::Permissions::from_mode(0o700)).ok()?;
    let stamp = oaos_shared::state::now_utc().replace(['-', ':'], "");
    let base = format!("{directory}/company-{phase}-{stamp}");
    let mut path = format!("{base}.json");
    let mut suffix = 1;
    let mut file = loop {
        match std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .custom_flags(rustix::fs::OFlags::NOFOLLOW.bits() as i32)
            .open(&path)
        {
            Ok(file) => break file,
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {
                suffix += 1;
                path = format!("{base}-{suffix}.json");
            }
            Err(_) => return None,
        }
    };
    file.write_all(text.as_bytes()).ok()?;
    drop(file);
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600)).ok()?;
    Some(path)
}

fn environ() -> Vec<(String, String)> {
    std::env::vars_os()
        .map(|(k, v)| {
            (
                k.to_string_lossy().into_owned(),
                v.to_string_lossy().into_owned(),
            )
        })
        .collect()
}

/// The verifier's evidence step (process environment, like `python3 evidence.py`).
pub fn write_from_env(
    phase: &str,
    code: i32,
    started: &str,
    finished: &str,
    output: &str,
) -> Option<String> {
    let home = std::env::var("HOME").ok().filter(|h| !h.is_empty())?;
    let environ = environ();
    let text = build(
        phase,
        i64::from(code),
        started,
        finished,
        output,
        &home,
        &environ,
    );
    write(&text, &home, phase)
}

/// `oaos-company evidence PHASE CODE STARTED FINISHED FILE` (evidence.py's command line).
pub fn main(args: &[String]) -> i32 {
    if args.len() != 5 || !PHASE.is_match(&args[0]) || !pystr::is_ascii_digits(&args[1]) {
        return 2;
    }
    let Ok(code) = args[1].parse::<i64>() else {
        return 2;
    };
    let Some(home) = std::env::var("HOME").ok().filter(|h| !h.is_empty()) else {
        return 2;
    };
    let output = read(&args[4]);
    let text = build(
        &args[0],
        code,
        &args[2],
        &args[3],
        &output,
        &home,
        &environ(),
    );
    match write(&text, &home, &args[0]) {
        Some(path) => {
            println!("{path}");
            0
        }
        None => 1,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn serializes_like_python_json_dump_indent_1() {
        let doc = obj([
            (
                "b",
                J::List(vec![obj([("x", J::Int(1))]), s("é\u{2028}\u{1}\"")]),
            ),
            ("a", J::List(Vec::new())),
            ("c", J::Null),
        ]);
        let mut out = String::new();
        dump(&doc, 0, &mut out);
        assert_eq!(
            out,
            "{\n \"a\": [],\n \"b\": [\n  {\n   \"x\": 1\n  },\n  \"é\u{2028}\\u0001\\\"\"\n ],\n \"c\": null\n}"
        );
    }

    #[test]
    fn rows_and_redaction() {
        let output = "#   CHECK                    RESULT  EVIDENCE\n1   Migration checksum       PASS    Version 1 matches\nSafe reboot   MANUAL\nAPI_TOKEN=abcdefgh Bearer xyz\nSummary: PASS=1 FAIL=0 MANUAL=1 SKIP=0\n";
        let text = build("c02", 2, "s", "f", output, "/nonexistent", &[]);
        assert!(text.contains("\"name\": \"Migration checksum\""));
        assert!(text.contains("\"owner_role\": \"E operator\""));
        assert!(text.contains("API_TOKEN=[REDACTED] Bearer [REDACTED]"));
        assert!(text.contains("\"manual\": 1"));
    }

    #[test]
    fn equal_length_secrets_sort_by_code_point() {
        let env = vec![
            ("B_TOKEN".to_owned(), "zzzzzz".to_owned()),
            ("A_TOKEN".to_owned(), "aaaaaa".to_owned()),
            ("C_KEY".to_owned(), "longer-value".to_owned()),
        ];
        assert_eq!(
            secret_values("/nonexistent", &env),
            vec!["longer-value", "aaaaaa", "zzzzzz"]
        );
    }
}
