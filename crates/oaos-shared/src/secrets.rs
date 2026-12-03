//! Secret-like value patterns (docs/spec/oaos-cli.md C-11, C-12): one list for log masking
//! (`oaos redact`) and for detection (`oaos scan-secrets`), replacing the copies that lived in
//! `common.sh`, both verifiers, the config and harness checks and the wiki pre-commit hook.
//!
//! Masking is deliberately eager (any value length after `key=`), detection asks for eight or
//! more characters so prose such as `token: none` does not fail a verify run. Neither ever
//! returns the matched text.

use std::fs;
use std::io::Read as _;
use std::path::{Path, PathBuf};
use std::sync::LazyLock;

use regex::Regex;

/// Prefixes of provider tokens. `\b` keeps words such as `task-list` (contains `sk-`) intact.
const PREFIXES: &str = r"\b(?:sk-|ghp_|nous_|AIza|xoxb-|AKIA|vck_)";
/// Telegram bot token: numeric bot id, colon, 35+ character secret.
const TELEGRAM: &str = r"\b[0-9]{8,10}:[A-Za-z0-9_-]{35,}";
/// `api_key`, `token`, `secret`, `password` (any case, also inside `OPENAI_API_KEY`), an
/// optional closing quote, then `:` or `=`.
const KEY: &str = r#"(?i)(?:api[_-]?key|token|secret|password)["']?[ \t]*[:=][ \t]*"#;

struct Patterns {
    fixed: Regex,
    bearer: Regex,
    key_dq: Regex,
    key_sq: Regex,
    key_bare: Regex,
    /// Any of the three key/value forms, for counting (one match per key).
    key_any: Regex,
    /// `${NAME:-default}` / `${NAME-default}`: the default is a literal value.
    ref_default: Regex,
}

fn build(min: usize) -> Patterns {
    let tail = min.saturating_sub(1);
    let compile = |source: String| Regex::new(&source).unwrap_or_else(|_| unreachable!());
    Patterns {
        fixed: compile(format!("{PREFIXES}[A-Za-z0-9_-]{{{min},}}|{TELEGRAM}")),
        bearer: compile(format!(r"(?i)\b(Bearer[ \t]+)[A-Za-z0-9._~+/=-]{{{min},}}")),
        key_dq: compile(format!(r#"({KEY}")([^"$\[][^"]{{{tail},}})(")"#)),
        key_sq: compile(format!(r"({KEY}')([^'$\[][^']{{{tail},}})(')")),
        // Unquoted: stop at whitespace or quote; `${VAR}` references and `[REDACTED]` stay.
        key_bare: compile(format!(r#"({KEY})([^\s"'$\[][^\s"']{{{tail},}})"#)),
        ref_default: compile(format!(
            r"(\$\{{[A-Za-z_][A-Za-z0-9_]*:?-)([^}}]{{{min},}})(\}})"
        )),
        key_any: compile(format!(
            r#"{KEY}(?:"[^"$\[][^"]{{{tail},}}"|'[^'$\[][^']{{{tail},}}'|[^\s"'$\[][^\s"']{{{tail},}})"#
        )),
    }
}

static MASK: LazyLock<Patterns> = LazyLock::new(|| build(1));
static DETECT: LazyLock<Patterns> = LazyLock::new(|| build(8));

const REDACTED: &str = "[REDACTED]";

/// Replace every secret-like value in `text` with `[REDACTED]` (key names and quotes stay).
pub fn redact(text: &str) -> String {
    let p = &*MASK;
    let out = p.fixed.replace_all(text, REDACTED);
    let out = p.bearer.replace_all(&out, "${1}[REDACTED]");
    let out = p.key_dq.replace_all(&out, "${1}[REDACTED]${3}");
    let out = p.key_sq.replace_all(&out, "${1}[REDACTED]${3}");
    let out = p.key_bare.replace_all(&out, "${1}[REDACTED]");
    // `${NAME}` references stay (they name a variable, not a value); a default is a value.
    let out = p.ref_default.replace_all(&out, "${1}[REDACTED]${3}");
    out.into_owned()
}

/// Number of secret-like values in one line (detection thresholds).
pub fn count_line(line: &str) -> usize {
    let p = &*DETECT;
    p.fixed.find_iter(line).count()
        + p.bearer.find_iter(line).count()
        + p.key_any.find_iter(line).count()
        + p.ref_default.find_iter(line).count()
}

/// Options for [`scan`].
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct ScanOpts {
    /// Skip lines whose first non-blank character is `#` (YAML/shell comments, e.g. the
    /// `# api_key: "your-key-here"` examples in Hermes' config.yaml).
    pub ignore_comments: bool,
    /// Directory names skipped anywhere below a scanned directory (e.g. `backups`, `cache`).
    pub exclude: Vec<String>,
}

/// Result of [`scan`]: total matches and the `path:line` of each matching line.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct ScanReport {
    pub matches: usize,
    pub locations: Vec<String>,
    /// Paths that could not be read (a scan that cannot read is not a clean scan).
    pub unreadable: Vec<String>,
}

/// Scan text (one source) and add its findings to `report`.
pub fn scan_text(label: &str, text: &str, opts: &ScanOpts, report: &mut ScanReport) {
    for (number, line) in text.lines().enumerate() {
        if opts.ignore_comments && line.trim_start().starts_with('#') {
            continue;
        }
        let n = count_line(line);
        if n > 0 {
            report.matches += n;
            report.locations.push(format!("{label}:{}", number + 1));
        }
    }
}

/// Scan files and directories (recursively). `-` reads standard input. Missing paths are
/// skipped (nothing to scan); unreadable ones are reported.
pub fn scan(paths: &[String], opts: &ScanOpts) -> ScanReport {
    let mut report = ScanReport::default();
    for path in paths {
        if path == "-" {
            let mut text = Vec::new();
            match std::io::stdin().read_to_end(&mut text) {
                Ok(_) => scan_text("-", &String::from_utf8_lossy(&text), opts, &mut report),
                Err(_) => report.unreadable.push("-".into()),
            }
            continue;
        }
        let root = PathBuf::from(path);
        if !root.exists() {
            continue;
        }
        walk(&root, opts, &mut report);
    }
    report
}

fn walk(path: &Path, opts: &ScanOpts, report: &mut ScanReport) {
    let Ok(meta) = fs::symlink_metadata(path) else {
        report.unreadable.push(path.display().to_string());
        return;
    };
    if meta.file_type().is_symlink() {
        return; // never follow links out of the scanned tree
    }
    if meta.is_dir() {
        let Ok(entries) = fs::read_dir(path) else {
            report.unreadable.push(path.display().to_string());
            return;
        };
        let mut children: Vec<PathBuf> = entries.filter_map(|e| e.ok().map(|e| e.path())).collect();
        children.sort();
        for child in children {
            let skip = child.is_dir()
                && child
                    .file_name()
                    .and_then(|n| n.to_str())
                    .is_some_and(|n| opts.exclude.iter().any(|e| e == n));
            if !skip {
                walk(&child, opts, report);
            }
        }
    } else if meta.is_file() {
        match fs::read(path) {
            Ok(bytes) => scan_text(
                &path.display().to_string(),
                &String::from_utf8_lossy(&bytes),
                opts,
                report,
            ),
            Err(_) => report.unreadable.push(path.display().to_string()),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const TG: &str = "123456789:AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA";

    #[test]
    fn redacts_provider_tokens_and_keeps_words() {
        assert_eq!(redact("key sk-ABCDEFGH12345 end"), "key [REDACTED] end");
        assert_eq!(redact("task-listing done"), "task-listing done");
        assert_eq!(redact(&format!("bot {TG} ok")), "bot [REDACTED] ok");
        assert_eq!(
            redact("Authorization: Bearer abc.def"),
            "Authorization: Bearer [REDACTED]"
        );
    }

    #[test]
    fn redacts_key_values_quoted_and_bare() {
        assert_eq!(redact("OPENAI_API_KEY=xyz"), "OPENAI_API_KEY=[REDACTED]");
        assert_eq!(
            redact(r#"password: "two words""#),
            r#"password: "[REDACTED]""#
        );
        assert_eq!(redact("secret='a b'"), "secret='[REDACTED]'");
        assert_eq!(
            redact("api_key: ${OPENAI_API_KEY}"),
            "api_key: ${OPENAI_API_KEY}"
        );
        assert_eq!(redact("token=[REDACTED]"), "token=[REDACTED]");
        assert_eq!(redact("max_tokens: 4096"), "max_tokens: 4096");
        assert_eq!(
            redact("api_key: ${KEY:-abc}"),
            "api_key: ${KEY:-[REDACTED]}"
        );
        assert_eq!(count_line("x: ${KEY:-abcdefgh}"), 1);
    }

    #[test]
    fn detection_needs_eight_characters() {
        assert_eq!(count_line("token: none"), 0);
        assert_eq!(count_line("token: abcdefgh"), 1);
        assert_eq!(count_line(r#"password: "abcdefgh""#), 1);
        assert_eq!(count_line("sk-short"), 0);
        assert_eq!(redact("sk-short"), "[REDACTED]");
        assert_eq!(count_line(TG), 1);
        assert_eq!(count_line("api_key: ${OPENAI_API_KEY}"), 0);
        assert_eq!(count_line("Bearer abcdefgh"), 1);
    }

    #[test]
    fn scan_skips_comments_and_excluded_dirs() {
        let dir = std::env::temp_dir().join(format!("oaos-scan-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(dir.join("backups")).unwrap_or_else(|_| unreachable!());
        fs::write(
            dir.join("a.yaml"),
            "# api_key: \"your-api-key-here\"\nmodel: x\n",
        )
        .unwrap_or_else(|_| unreachable!());
        fs::write(dir.join("backups/b.txt"), format!("{TG}\n")).unwrap_or_else(|_| unreachable!());
        let root = vec![dir.display().to_string()];
        let opts = ScanOpts {
            ignore_comments: true,
            exclude: vec!["backups".into()],
        };
        assert_eq!(scan(&root, &opts).matches, 0);
        let all = scan(&root, &ScanOpts::default());
        assert_eq!(all.matches, 2);
        assert!(all.locations.iter().all(|l| !l.contains("AAAA")));
        let _ = fs::remove_dir_all(&dir);
    }
}
