//! Install state file (docs/spec/oaos-cli.md C-01..C-07): the same merge rules as the `jq` and
//! Python versions in `bootstrap/lib/common.sh`, checked against both by
//! `bootstrap/tests/state-diff.sh`.
//!
//! Layout: `{edition, updated_at, editions: {<e>: {updated_at, stages}}, stages}`; the top-level
//! `stages` is a copy of the edition written last. Reads use the top-level copy only when its
//! `edition` is the reader's; writes first fold that copy back into `editions`.

use std::fs::{self, OpenOptions};
use std::io::Write as _;
use std::path::Path;

use serde_json::{Map, Value, json};

pub const DEFAULT_STAGES: &str = "prep hermes llm telegram gateway wiki harness cron mail verify";
const STATUSES: [&str; 7] = [
    "pending", "done", "applied", "verified", "SKIP", "blocked", "failed",
];
const PERSONAL_REQUIRED: [&str; 9] = [
    "prep", "hermes", "llm", "telegram", "gateway", "wiki", "harness", "cron", "verify",
];

fn is_company_stage(name: &str) -> bool {
    name.len() == 3
        && name.starts_with('c')
        && name[1..].parse::<u8>().is_ok_and(|n| (1..=20).contains(&n))
        && name[1..].bytes().all(|b| b.is_ascii_digit())
}

fn is_stage_token(name: &str) -> bool {
    (!name.is_empty() && name.bytes().all(|b| b.is_ascii_lowercase())) || is_company_stage(name)
}

/// `[a-z]+` edition and a space-separated list of stage names (`[a-z]+` or `c01`..`c20`).
pub fn check_config(edition: &str, stages: &str) -> Result<(), String> {
    let edition_ok = !edition.is_empty() && edition.bytes().all(|b| b.is_ascii_lowercase());
    let stages_ok = !stages.is_empty() && stages.split(' ').all(is_stage_token);
    if edition_ok && stages_ok {
        Ok(())
    } else {
        Err("Invalid edition stage configuration.".into())
    }
}

/// The stage status for `edition` (default `pending`).
pub fn status(state: &Value, name: &str, edition: &str) -> String {
    let top_edition = state
        .get("edition")
        .and_then(Value::as_str)
        .unwrap_or("personal");
    let top_stages = state.get("stages").filter(|s| !s.is_null());
    let stages = if top_edition == edition && top_stages.is_some() {
        top_stages.cloned()
    } else {
        state
            .pointer(&format!(
                "/editions/{}/stages",
                edition.replace('~', "~0").replace('/', "~1")
            ))
            .cloned()
    };
    stages
        .as_ref()
        .and_then(|s| s.get(name))
        .and_then(|s| s.get("status"))
        .and_then(Value::as_str)
        .unwrap_or("pending")
        .to_owned()
}

/// `stage_done`: `c01`..`c20` need `verified`, every other stage `done`.
pub fn is_done(name: &str, status: &str) -> bool {
    if is_company_stage(name) {
        status == "verified"
    } else {
        status == "done"
    }
}

fn entry(status: &str, now: &str, detail: &str) -> Value {
    json!({"status": status, "updated_at": now, "detail": detail})
}

/// Returns the new state after marking `name` (validation as in `stage_mark`).
pub fn mark(
    old: &Value,
    edition: &str,
    stages: &str,
    name: &str,
    status: &str,
    detail: &str,
    now: &str,
) -> Result<Value, String> {
    check_config(edition, stages)?;
    if !stages.split(' ').any(|s| s == name) {
        return Err("Invalid stage name.".into());
    }
    if !STATUSES.contains(&status) {
        return Err("Invalid state status.".into());
    }
    if edition == "personal" && status == "SKIP" {
        if PERSONAL_REQUIRED.contains(&name) {
            return Err("Required Personal stages cannot be marked SKIP.".into());
        }
        if detail.is_empty() {
            return Err("SKIP requires a reason.".into());
        }
    }
    let mut state = old.as_object().cloned().unwrap_or_default();
    let mut editions = state
        .get("editions")
        .and_then(Value::as_object)
        .cloned()
        .unwrap_or_default();
    if let Some(top) = state.get("stages").filter(|s| !s.is_null()) {
        let legacy = state
            .get("edition")
            .and_then(Value::as_str)
            .unwrap_or("personal")
            .to_owned();
        let updated = state
            .get("updated_at")
            .filter(|v| !v.is_null())
            .cloned()
            .unwrap_or_else(|| json!(now));
        editions.insert(
            legacy,
            json!({"updated_at": updated, "stages": top.clone()}),
        );
    }
    let mut mine: Map<String, Value> = editions
        .get(edition)
        .and_then(|e| e.get("stages"))
        .and_then(Value::as_object)
        .cloned()
        .unwrap_or_default();
    for stage in stages.split(' ') {
        if mine
            .get(stage)
            .is_none_or(|v| v.is_null() || v == &Value::Bool(false))
        {
            mine.insert(stage.to_owned(), entry("pending", now, ""));
        }
    }
    mine.insert(name.to_owned(), entry(status, now, detail));
    let mine = Value::Object(mine);
    editions.insert(
        edition.to_owned(),
        json!({"updated_at": now, "stages": mine.clone()}),
    );
    state.insert("edition".into(), json!(edition));
    state.insert("updated_at".into(), json!(now));
    state.insert("editions".into(), Value::Object(editions));
    state.insert("stages".into(), mine);
    Ok(Value::Object(state))
}

/// Reads the state; a missing file is `{}`.
pub fn read(path: &Path) -> Result<Value, String> {
    match fs::read_to_string(path) {
        Ok(text) => serde_json::from_str(&text)
            .map_err(|_| format!("{} is not valid JSON.", path.display())),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(json!({})),
        Err(e) => Err(format!("Cannot read {}: {}", path.display(), e.kind())),
    }
}

/// Atomic write: temporary file in the same directory (0600 on Unix), fsync, rename. On any
/// error the original file is left untouched (C-05).
pub fn write(path: &Path, state: &Value) -> Result<(), String> {
    let dir = path
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or(Path::new("."));
    fs::create_dir_all(dir)
        .map_err(|e| format!("Cannot create {}: {}", dir.display(), e.kind()))?;
    let name = path
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("state.json");
    let tmp = dir.join(format!(".{name}.tmp.{}", std::process::id()));
    let text = serde_json::to_string_pretty(state).map_err(|e| e.to_string())? + "\n";
    let result = (|| -> std::io::Result<()> {
        let mut options = OpenOptions::new();
        options.write(true).create_new(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt as _;
            options.mode(0o600);
        }
        let mut file = options.open(&tmp)?;
        file.write_all(text.as_bytes())?;
        file.sync_all()?;
        drop(file);
        fs::rename(&tmp, path)
    })();
    if let Err(e) = result {
        let _ = fs::remove_file(&tmp);
        return Err(format!("Failed to write state file ({}).", e.kind()));
    }
    Ok(())
}

/// `YYYY-MM-DDTHH:MM:SSZ` for the current UTC time (no external crate).
pub fn now_utc() -> String {
    let secs = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_secs());
    let days = i64::try_from(secs / 86_400).unwrap_or(0);
    let rem = secs % 86_400;
    // Civil-from-days (Howard Hinnant).
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = doy - (153 * mp + 2) / 5 + 1;
    let month = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = yoe + era * 400 + i64::from(month <= 2);
    format!(
        "{year:04}-{month:02}-{day:02}T{:02}:{:02}:{:02}Z",
        rem / 3600,
        rem % 3600 / 60,
        rem % 60
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    const NOW: &str = "2026-12-01T00:00:00Z";

    #[test]
    fn reads_follow_the_edition_rules() {
        let s = json!({"edition": "project", "stages": {"a": {"status": "done"}},
                       "editions": {"personal": {"stages": {"a": {"status": "failed"}}}}});
        assert_eq!(status(&s, "a", "project"), "done");
        assert_eq!(status(&s, "a", "personal"), "failed");
        assert_eq!(status(&s, "a", "company"), "pending");
        assert_eq!(status(&json!({}), "a", "personal"), "pending");
        assert!(is_done("c03", "verified") && !is_done("c03", "done") && is_done("prep", "done"));
    }

    #[test]
    fn mark_folds_the_previous_edition_and_fills_stages() {
        let old = json!({"edition": "personal", "updated_at": "T0", "stages": {"prep": {"status": "done"}}, "extra": 1});
        let new = mark(&old, "project", "team portal", "team", "done", "", NOW).expect("mark");
        assert_eq!(new["extra"], 1);
        assert_eq!(new["edition"], "project");
        assert_eq!(
            new["editions"]["personal"]["stages"]["prep"]["status"],
            "done"
        );
        assert_eq!(new["editions"]["personal"]["updated_at"], "T0");
        assert_eq!(new["stages"]["team"]["status"], "done");
        assert_eq!(new["stages"]["portal"]["status"], "pending");
        assert_eq!(new["stages"], new["editions"]["project"]["stages"]);
        assert_eq!(status(&new, "prep", "personal"), "done");
    }

    #[test]
    fn mark_validation() {
        let old = json!({});
        assert!(mark(&old, "personal", DEFAULT_STAGES, "nope", "done", "", NOW).is_err());
        assert!(mark(&old, "personal", DEFAULT_STAGES, "prep", "bogus", "", NOW).is_err());
        assert!(mark(&old, "personal", DEFAULT_STAGES, "prep", "SKIP", "why", NOW).is_err());
        assert!(mark(&old, "personal", DEFAULT_STAGES, "mail", "SKIP", "", NOW).is_err());
        assert!(
            mark(
                &old,
                "personal",
                DEFAULT_STAGES,
                "mail",
                "SKIP",
                "not selected",
                NOW
            )
            .is_ok()
        );
        assert!(mark(&old, "Personal", DEFAULT_STAGES, "prep", "done", "", NOW).is_err());
        assert!(mark(&old, "company", "c01 c21", "c01", "done", "", NOW).is_err());
        assert!(mark(&old, "company", "c01 c00", "c01", "done", "", NOW).is_err());
        assert!(mark(&old, "company", "c01 c17", "c17", "verified", "", NOW).is_ok());
        // C18 runtime governance (ADR 0001 R1/R2, docs/spec/company-stages.md).
        assert!(mark(&old, "company", "c01 c18", "c18", "verified", "", NOW).is_ok());
        assert!(is_done("c18", "verified") && !is_done("c18", "done"));
        // C19 member profiles (ADR 0001 R3).
        assert!(mark(&old, "company", "c01 c19", "c19", "verified", "", NOW).is_ok());
        assert!(is_done("c19", "verified") && !is_done("c19", "done"));
        // C20 LLM gateway (ADR 0001 R4).
        assert!(mark(&old, "company", "c01 c20", "c20", "verified", "", NOW).is_ok());
        assert!(is_done("c20", "verified") && !is_done("c20", "done"));
        assert!(check_config("company", "c01 c21").is_err());
    }

    #[test]
    fn clock_format() {
        let now = now_utc();
        assert_eq!(now.len(), 20);
        assert!(now.ends_with('Z') && now.as_bytes()[10] == b'T');
    }
}
