//! Hermes `.env` reading and atomic single-key replacement.

use std::collections::HashMap;
use std::fs::{self, OpenOptions};
use std::io::{self, Write as _};
use std::os::unix::fs::{OpenOptionsExt as _, PermissionsExt as _};
use std::path::Path;

/// `KEY` is `[A-Z][A-Z0-9_]*`.
pub fn is_env_key(key: &str) -> bool {
    let mut chars = key.chars();
    matches!(chars.next(), Some('A'..='Z'))
        && chars.all(|c| c.is_ascii_uppercase() || c.is_ascii_digit() || c == '_')
}

/// Splits `[ws][export ws+]KEY=rest` into `(KEY, rest)`.
fn split_assignment(line: &str) -> Option<(&str, &str)> {
    let mut rest = line.trim_start();
    if let Some(after) = rest.strip_prefix("export")
        && after.starts_with(char::is_whitespace)
    {
        let candidate = after.trim_start();
        if candidate.starts_with(|c: char| c.is_ascii_uppercase()) {
            rest = candidate;
        }
    }
    let (key, value) = rest.split_once('=')?;
    is_env_key(key).then_some((key, value))
}

/// Same unquoting rules as the Python portal: surrounding double quotes unescape `\x`,
/// single quotes are literal, anything else is trimmed.
pub fn parse_env_value(raw: &str) -> String {
    let raw = raw.trim();
    let bytes = raw.as_bytes();
    if raw.len() >= 2 && bytes[0] == b'"' && bytes[raw.len() - 1] == b'"' {
        let inner = &raw[1..raw.len() - 1];
        let mut out = String::with_capacity(inner.len());
        let mut chars = inner.chars();
        while let Some(c) = chars.next() {
            if c == '\\' {
                match chars.next() {
                    Some(next) => out.push(next),
                    None => out.push('\\'),
                }
            } else {
                out.push(c);
            }
        }
        return out;
    }
    if raw.len() >= 2 && bytes[0] == b'\'' && bytes[raw.len() - 1] == b'\'' {
        return raw[1..raw.len() - 1].to_owned();
    }
    raw.to_owned()
}

fn normalized_lines(text: &str) -> Vec<String> {
    text.replace("\r\n", "\n")
        .replace('\r', "\n")
        .split('\n')
        .map(str::to_owned)
        .collect()
}

/// Reads KEY=value pairs; the first definition of a key wins. A missing file is empty.
pub fn read_env(path: &Path) -> HashMap<String, String> {
    let mut values = HashMap::new();
    let Ok(text) = fs::read_to_string(path) else {
        return values;
    };
    for line in normalized_lines(&text) {
        if let Some((key, value)) = split_assignment(&line) {
            values
                .entry(key.to_owned())
                .or_insert_with(|| parse_env_value(value));
        }
    }
    values
}

/// Atomically replaces KEY (first definition kept, duplicates dropped), mode 0600.
pub fn env_put(path: &Path, key: &str, value: &str) -> io::Result<()> {
    if !is_env_key(key) || value.contains('\n') || value.contains('\r') {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "invalid env entry",
        ));
    }
    let mut lines = Vec::new();
    let mut found = false;
    match fs::read_to_string(path) {
        Ok(text) => {
            let mut source = normalized_lines(&text);
            if source.last().is_some_and(String::is_empty) {
                source.pop();
            }
            for line in source {
                if split_assignment(&line).is_some_and(|(k, _)| k == key) {
                    if !found {
                        lines.push(format!("{key}={value}"));
                        found = true;
                    }
                    continue;
                }
                lines.push(line);
            }
        }
        Err(err) if err.kind() == io::ErrorKind::NotFound => {}
        Err(err) => return Err(err),
    }
    if !found {
        lines.push(format!("{key}={value}"));
    }
    let tmp = path.with_file_name(format!(
        "{}.oaos-portal.{}",
        path.file_name().and_then(|n| n.to_str()).unwrap_or(".env"),
        std::process::id()
    ));
    {
        let mut file = OpenOptions::new()
            .write(true)
            .create(true)
            .truncate(true)
            .mode(0o600)
            .open(&tmp)?;
        file.write_all((lines.join("\n") + "\n").as_bytes())?;
        file.sync_all()?;
    }
    fs::set_permissions(&tmp, fs::Permissions::from_mode(0o600))?;
    fs::rename(&tmp, path)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn values_and_quotes() {
        assert_eq!(parse_env_value("  plain "), "plain");
        assert_eq!(parse_env_value("\"a\\\"b\\\\c\""), "a\"b\\c");
        assert_eq!(parse_env_value("'raw\\n'"), "raw\\n");
    }

    #[test]
    fn assignment_forms() {
        assert_eq!(split_assignment("KEY=1"), Some(("KEY", "1")));
        assert_eq!(split_assignment("  export KEY=1"), Some(("KEY", "1")));
        assert_eq!(split_assignment("EXPORT=1"), Some(("EXPORT", "1")));
        assert_eq!(split_assignment("exportKEY=1"), None);
        assert_eq!(split_assignment("lower=1"), None);
        assert_eq!(split_assignment("# KEY=1"), None);
    }

    #[test]
    fn put_replaces_first_and_drops_duplicates() {
        let dir = std::env::temp_dir().join(format!("oaos-portal-env-{}", std::process::id()));
        fs::create_dir_all(&dir).expect("temp dir");
        let path = dir.join(".env");
        fs::write(&path, "A=1\nB=2\nexport B=3\nC=4\n").expect("write");
        env_put(&path, "B", "9").expect("put");
        assert_eq!(fs::read_to_string(&path).expect("read"), "A=1\nB=9\nC=4\n");
        env_put(&path, "D", "x").expect("put new");
        assert_eq!(read_env(&path).get("D").map(String::as_str), Some("x"));
        let mode = fs::metadata(&path).expect("meta").permissions().mode() & 0o777;
        assert_eq!(mode, 0o600);
        assert!(env_put(&path, "bad", "x").is_err());
        assert!(env_put(&path, "E", "a\nb").is_err());
        fs::remove_dir_all(&dir).expect("cleanup");
    }
}
