//! Hermes `.env` files, read the way Hermes reads them.
//!
//! Hermes loads `~/.hermes/.env` with python-dotenv 1.2 rules (`override=True`). Every OAOS
//! component that reads the same file must agree with it, or a duplicated or commented line
//! makes two programs use two different secrets (docs/spec/oaos-cli.md C-26/C-27). The
//! rules implemented here, all checked against python-dotenv by
//! `bootstrap/tests/env-parser-diff.sh`:
//!
//! - optional `export `, any key without `=`, `#` or whitespace (or a `'quoted'` key),
//!   whitespace around `=`;
//! - `'single'` values decode `\\` and `\'`; `"double"` values decode
//!   `\\ \' \" \a \b \f \n \r \t \v` and may span lines; unquoted values end at the line
//!   end, lose a `whitespace#comment` tail and trailing whitespace;
//! - a line that does not parse (`A="x" junk`, `=x`) is skipped as a whole;
//! - `${NAME}` and `${NAME:-default}` expand in every value, against earlier keys of the
//!   file first and the process environment second; a later definition of a key wins;
//! - a key without `=` has no value and is left out.

use std::collections::HashMap;
use std::fs::{self, OpenOptions};
use std::io::{self, Write as _};
use std::path::Path;
use std::sync::LazyLock;

use regex::Regex;

// Python's `\s` (str.isspace) also covers U+001C..U+001F; Rust's does not.
const WS: &str = r"[\s\x1c-\x1f]";
const HWS: &str = r"[[\s\x1c-\x1f]&&[^\r\n]]";

fn anchored(pattern: &str) -> Regex {
    let pattern = pattern.replace("{WS}", WS).replace("{HWS}", HWS);
    Regex::new(&format!(r"\A(?:{pattern})")).expect("built-in pattern is valid")
}

static MULTILINE_WS: LazyLock<Regex> = LazyLock::new(|| anchored("{WS}*"));
static HORIZONTAL_WS: LazyLock<Regex> = LazyLock::new(|| anchored("{HWS}*"));
static EXPORT: LazyLock<Regex> = LazyLock::new(|| anchored("(?:export{HWS}+)?"));
static SINGLE_QUOTED_KEY: LazyLock<Regex> = LazyLock::new(|| anchored("'([^']+)'"));
static UNQUOTED_KEY: LazyLock<Regex> = LazyLock::new(|| anchored(r"([^=\#\s\x1c-\x1f]+)"));
static EQUAL_SIGN: LazyLock<Regex> = LazyLock::new(|| anchored("(={HWS}*)"));
static SINGLE_QUOTED_VALUE: LazyLock<Regex> = LazyLock::new(|| anchored(r"'((?:\\'|[^'])*)'"));
static DOUBLE_QUOTED_VALUE: LazyLock<Regex> = LazyLock::new(|| anchored(r#""((?:\\"|[^"])*)""#));
static UNQUOTED_VALUE: LazyLock<Regex> = LazyLock::new(|| anchored(r"([^\r\n]*)"));
static COMMENT: LazyLock<Regex> = LazyLock::new(|| anchored(r"(?:{HWS}*#[^\r\n]*)?"));
static END_OF_LINE: LazyLock<Regex> = LazyLock::new(|| anchored(r"{HWS}*(?:\r\n|\n|\r|\z)"));
static REST_OF_LINE: LazyLock<Regex> = LazyLock::new(|| anchored(r"[^\r\n]*(?:\r|\n|\r\n)?"));
static INLINE_COMMENT: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(&format!(r"{WS}+#.*")).expect("built-in pattern is valid"));
static VARIABLE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"\$\{(?P<name>[^}:]*)(?::-(?P<default>[^}]*))?\}")
        .expect("built-in pattern is valid")
});

fn is_py_space(c: char) -> bool {
    c.is_whitespace() || ('\u{1c}'..='\u{1f}').contains(&c)
}

/// One statement of the file: its key (if it parsed and has one), value, and source text.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Binding {
    pub key: Option<String>,
    pub value: Option<String>,
    pub original: String,
}

struct Reader<'a> {
    text: &'a str,
    pos: usize,
}

#[derive(Debug)]
struct NoMatch;

impl<'a> Reader<'a> {
    fn rest(&self) -> &'a str {
        &self.text[self.pos..]
    }

    fn peek(&self) -> Option<char> {
        self.rest().chars().next()
    }

    /// Consumes an anchored match; returns its first group (or the whole match).
    fn read(&mut self, regex: &Regex) -> Result<&'a str, NoMatch> {
        let rest = self.rest();
        let caps = regex.captures(rest).ok_or(NoMatch)?;
        let whole = caps.get(0).ok_or(NoMatch)?;
        self.pos += whole.end();
        Ok(caps.get(1).map_or(whole.as_str(), |g| g.as_str()))
    }
}

fn decode(value: &str, double: bool) -> String {
    let mut out = String::with_capacity(value.len());
    let mut chars = value.chars().peekable();
    while let Some(c) = chars.next() {
        if c != '\\' {
            out.push(c);
            continue;
        }
        let mapped = match chars.peek().copied() {
            Some('\\') => Some('\\'),
            Some('\'') => Some('\''),
            Some('"') if double => Some('"'),
            Some('a') if double => Some('\u{07}'),
            Some('b') if double => Some('\u{08}'),
            Some('f') if double => Some('\u{0c}'),
            Some('n') if double => Some('\n'),
            Some('r') if double => Some('\r'),
            Some('t') if double => Some('\t'),
            Some('v') if double => Some('\u{0b}'),
            _ => None,
        };
        match mapped {
            Some(m) => {
                chars.next();
                out.push(m);
            }
            None => out.push('\\'),
        }
    }
    out
}

fn parse_value(reader: &mut Reader<'_>) -> Result<String, NoMatch> {
    match reader.peek() {
        Some('\'') => reader.read(&SINGLE_QUOTED_VALUE).map(|v| decode(v, false)),
        Some('"') => reader.read(&DOUBLE_QUOTED_VALUE).map(|v| decode(v, true)),
        None | Some('\n' | '\r') => Ok(String::new()),
        Some(_) => {
            let part = reader.read(&UNQUOTED_VALUE)?;
            let cut = INLINE_COMMENT
                .find(part)
                .map_or(part, |m| &part[..m.start()]);
            Ok(cut.trim_end_matches(is_py_space).to_owned())
        }
    }
}

fn parse_statement(reader: &mut Reader<'_>) -> Result<(Option<String>, Option<String>), NoMatch> {
    reader.read(&EXPORT)?;
    let key = match reader.peek() {
        Some('#') => None,
        Some('\'') => Some(reader.read(&SINGLE_QUOTED_KEY)?.to_owned()),
        _ => Some(reader.read(&UNQUOTED_KEY)?.to_owned()),
    };
    reader.read(&HORIZONTAL_WS)?;
    let value = if reader.peek() == Some('=') {
        reader.read(&EQUAL_SIGN)?;
        Some(parse_value(reader)?)
    } else {
        None
    };
    reader.read(&COMMENT)?;
    reader.read(&END_OF_LINE)?;
    Ok((key, value))
}

/// Python text mode (universal newlines): `\r\n` and `\r` become `\n` before parsing.
pub fn normalize_newlines(text: &str) -> String {
    text.replace("\r\n", "\n").replace('\r', "\n")
}

/// Splits a file into statements, exactly as python-dotenv does (after
/// [`normalize_newlines`] when the text comes from a file).
pub fn parse(text: &str) -> Vec<Binding> {
    let mut reader = Reader { text, pos: 0 };
    let mut out = Vec::new();
    while reader.pos < text.len() {
        let mark = reader.pos;
        let _ = reader.read(&MULTILINE_WS);
        if reader.pos >= text.len() {
            out.push(Binding {
                key: None,
                value: None,
                original: text[mark..].to_owned(),
            });
            break;
        }
        let (key, value) = match parse_statement(&mut reader) {
            Ok(parsed) => parsed,
            Err(NoMatch) => {
                let _ = reader.read(&REST_OF_LINE);
                (None, None)
            }
        };
        out.push(Binding {
            key,
            value,
            original: text[mark..reader.pos].to_owned(),
        });
    }
    out
}

/// Expands `${NAME}` / `${NAME:-default}` and returns the effective values (later keys win,
/// keys without a value are dropped). `environment` is the process environment.
pub fn resolve(
    bindings: &[Binding],
    environment: &HashMap<String, String>,
) -> HashMap<String, String> {
    let mut values: HashMap<String, Option<String>> = HashMap::new();
    for binding in bindings {
        let Some(key) = &binding.key else { continue };
        let resolved = binding.value.as_ref().map(|value| {
            let mut out = String::with_capacity(value.len());
            let mut last = 0;
            for caps in VARIABLE.captures_iter(value) {
                let whole = caps.get(0).expect("group 0 always exists");
                out.push_str(&value[last..whole.start()]);
                let name = caps.name("name").map_or("", |m| m.as_str());
                let default = caps.name("default").map_or("", |m| m.as_str());
                // python-dotenv: a key defined earlier without a value expands to "".
                let found = match values.get(name) {
                    Some(file_value) => Some(file_value.clone().unwrap_or_default()),
                    None => environment.get(name).cloned(),
                };
                out.push_str(&found.unwrap_or_else(|| default.to_owned()));
                last = whole.end();
            }
            out.push_str(&value[last..]);
            out
        });
        values.insert(key.clone(), resolved);
    }
    values
        .into_iter()
        .filter_map(|(k, v)| v.map(|v| (k, v)))
        .collect()
}

/// Reads a `.env` file; a missing or unreadable file is empty.
pub fn read_env_with(
    path: &Path,
    environment: &HashMap<String, String>,
) -> HashMap<String, String> {
    fs::read(path)
        .map(|raw| {
            resolve(
                &parse(&normalize_newlines(&String::from_utf8_lossy(&raw))),
                environment,
            )
        })
        .unwrap_or_default()
}

/// [`read_env_with`] against this process's environment.
pub fn read_env(path: &Path) -> HashMap<String, String> {
    read_env_with(path, &std::env::vars().collect())
}

/// True when `KEY=value` written unquoted reads back as exactly `value`.
pub fn is_plain_value(value: &str) -> bool {
    !value.is_empty()
        && !value
            .chars()
            .any(|c| is_py_space(c) || matches!(c, '\'' | '"' | '#' | '\\'))
        && !value.contains("${")
}

/// Keys this module writes: `[A-Z][A-Z0-9_]*`.
pub fn is_env_key(key: &str) -> bool {
    let mut chars = key.chars();
    matches!(chars.next(), Some('A'..='Z'))
        && chars.all(|c| c.is_ascii_uppercase() || c.is_ascii_digit() || c == '_')
}

/// Atomically sets KEY to a plain value (mode 0600 on Unix). Every other statement keeps its
/// original text; the first definition of KEY is replaced and later ones are dropped, so the
/// file has exactly one definition afterwards.
pub fn env_put(path: &Path, key: &str, value: &str) -> io::Result<()> {
    if !is_env_key(key) || !is_plain_value(value) {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "invalid env entry",
        ));
    }
    let text = match fs::read(path) {
        Ok(raw) => normalize_newlines(
            &String::from_utf8(raw)
                .map_err(|_| io::Error::new(io::ErrorKind::InvalidData, ".env is not UTF-8"))?,
        ),
        Err(err) if err.kind() == io::ErrorKind::NotFound => String::new(),
        Err(err) => return Err(err),
    };
    let mut out = String::with_capacity(text.len() + key.len() + value.len() + 2);
    let mut written = false;
    for binding in parse(&text) {
        if binding.key.as_deref() == Some(key) {
            if !written {
                // Keep the indentation/blank lines that preceded the statement.
                let lead: String = binding
                    .original
                    .chars()
                    .take_while(|c| is_py_space(*c))
                    .collect();
                out.push_str(&lead);
                out.push_str(&format!("{key}={value}\n"));
                written = true;
            }
            continue;
        }
        out.push_str(&binding.original);
    }
    if !written {
        if !out.is_empty() && !out.ends_with('\n') {
            out.push('\n');
        }
        out.push_str(&format!("{key}={value}\n"));
    }
    let name = path.file_name().and_then(|n| n.to_str()).unwrap_or(".env");
    let tmp = path.with_file_name(format!("{name}.oaos.{}", std::process::id()));
    {
        let mut options = OpenOptions::new();
        options.write(true).create(true).truncate(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt as _;
            options.mode(0o600);
        }
        let mut file = options.open(&tmp)?;
        file.write_all(out.as_bytes())?;
        file.sync_all()?;
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        fs::set_permissions(&tmp, fs::Permissions::from_mode(0o600))?;
    }
    fs::rename(&tmp, path)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn values(text: &str) -> HashMap<String, String> {
        resolve(
            &parse(text),
            &HashMap::from([
                ("HOME_X".to_owned(), "from-env".to_owned()),
                ("INDENT".to_owned(), "env".to_owned()),
            ]),
        )
    }

    #[test]
    fn hermes_cases() {
        // Expected values measured with Hermes' loader (python-dotenv 1.2.2, override=True).
        let text = "# comment line\n  INDENT=1\nlower_key=ok\nexportKEY=2\n'QK'=quoted-key\nS2='${INDENT}'\n\
                    D2=\"${INDENT}\\tTAB\"\nDEF=${MISSING:-fallback}\nENVREF=${HOME_X}\nQ2=\"a\" junk\n\
                    MULTI=\"line1\nline2\"\nNOEQ\nEMPTY=\nHASHNOSPACE=a#b\nTRAIL=val   \n=bad\nOK_AFTER=yes\n\
                    DUP=first\nDUP=second\nSP = spaced \nexport EX=1\nQ=\"a\\\"b\"\nS='raw\\n'\nHASH=val # comment\n";
        let v = values(text);
        let expect = [
            ("INDENT", "1"),
            ("lower_key", "ok"),
            ("exportKEY", "2"),
            ("QK", "quoted-key"),
            ("S2", "1"),
            ("D2", "1\tTAB"),
            ("DEF", "fallback"),
            ("ENVREF", "from-env"),
            ("MULTI", "line1\nline2"),
            ("EMPTY", ""),
            ("HASHNOSPACE", "a#b"),
            ("TRAIL", "val"),
            ("OK_AFTER", "yes"),
            ("DUP", "second"),
            ("SP", "spaced"),
            ("EX", "1"),
            ("Q", "a\"b"),
            ("S", "raw\\n"),
            ("HASH", "val"),
        ];
        for (key, value) in expect {
            assert_eq!(v.get(key).map(String::as_str), Some(value), "{key}");
        }
        assert!(!v.contains_key("Q2") && !v.contains_key("NOEQ") && !v.contains_key(""));
        assert_eq!(v.len(), expect.len());
    }

    #[test]
    fn plain_values() {
        assert!(is_plain_value("abc,def/ghi:1"));
        for bad in ["", "a b", "a#b", "'a", "a\"", "${X}", "a\\b", "a\nb"] {
            assert!(!is_plain_value(bad), "{bad:?}");
        }
    }

    #[test]
    fn put_keeps_other_statements_verbatim() {
        let dir = std::env::temp_dir().join(format!("oaos-env-{}", std::process::id()));
        fs::create_dir_all(&dir).expect("temp dir");
        let path = dir.join(".env");
        let original = "# keep me\nA = 1\n  B=2\nexport B=3\nC=\"x\ny\"\nbroken=\"z\" junk\n";
        fs::write(&path, original).expect("write");
        env_put(&path, "B", "9").expect("put");
        let text = fs::read_to_string(&path).expect("read");
        assert_eq!(
            text,
            "# keep me\nA = 1\n  B=9\nC=\"x\ny\"\nbroken=\"z\" junk\n"
        );
        assert_eq!(
            read_env_with(&path, &HashMap::new())
                .get("B")
                .map(String::as_str),
            Some("9")
        );
        env_put(&path, "NEW", "v").expect("append");
        assert!(
            fs::read_to_string(&path)
                .expect("read")
                .ends_with("junk\nNEW=v\n")
        );
        assert!(env_put(&path, "D", "has space").is_err());
        assert!(env_put(&path, "lower", "x").is_err());
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt as _;
            assert_eq!(
                fs::metadata(&path).expect("meta").permissions().mode() & 0o777,
                0o600
            );
        }
        fs::remove_dir_all(&dir).expect("cleanup");
    }
}
