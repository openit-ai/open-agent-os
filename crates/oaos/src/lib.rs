//! Open Agent OS command-line tool.
//!
//! R0 skeleton (docs/adr/0003-rust-language-transition.md): only `version` and
//! `help` exist. Shared bootstrap helpers move here in R2.
//!
//! Exit codes follow the OAOS verify convention: 0 PASS, 2 MANUAL, 1 FAIL
//! (usage errors are FAIL).

use std::fmt::Write as _;

pub const NAME: &str = env!("CARGO_PKG_NAME");
pub const VERSION: &str = env!("CARGO_PKG_VERSION");

/// Exit code for a passing run.
pub const EXIT_PASS: i32 = 0;
/// Exit code for a failing run or a usage error.
pub const EXIT_FAIL: i32 = 1;

#[derive(Debug, PartialEq, Eq)]
pub enum Command {
    Help,
    Version { json: bool },
}

#[derive(Debug, PartialEq, Eq)]
pub struct UsageError(pub String);

/// Parse arguments (without the program name).
pub fn parse<I, S>(args: I) -> Result<Command, UsageError>
where
    I: IntoIterator<Item = S>,
    S: AsRef<str>,
{
    let args: Vec<String> = args.into_iter().map(|a| a.as_ref().to_owned()).collect();
    let mut iter = args.iter().map(String::as_str);
    match iter.next() {
        None | Some("help" | "-h" | "--help") => {
            reject_extra(iter)?;
            Ok(Command::Help)
        }
        Some("-V" | "--version") => {
            reject_extra(iter)?;
            Ok(Command::Version { json: false })
        }
        Some("version") => {
            let mut json = false;
            for arg in iter {
                match arg {
                    "--json" => json = true,
                    other => {
                        return Err(UsageError(format!("unknown option for version: {other}")));
                    }
                }
            }
            Ok(Command::Version { json })
        }
        Some(other) => Err(UsageError(format!("unknown command: {other}"))),
    }
}

fn reject_extra<'a>(mut rest: impl Iterator<Item = &'a str>) -> Result<(), UsageError> {
    match rest.next() {
        None => Ok(()),
        Some(extra) => Err(UsageError(format!("unexpected argument: {extra}"))),
    }
}

pub fn help_text() -> String {
    format!(
        "{NAME} {VERSION} — Open Agent OS command-line tool\n\
         \n\
         Usage:\n  \
         {NAME} version [--json]   Print the tool version (read-only)\n  \
         {NAME} help               Print this help (read-only)\n\
         \n\
         No command changes files or services yet. State-changing commands added\n\
         later must support --dry-run and --json.\n\
         \n\
         Exit codes: 0 PASS, 2 MANUAL, 1 FAIL.\n"
    )
}

pub fn version_text(json: bool) -> String {
    let os = std::env::consts::OS;
    let arch = std::env::consts::ARCH;
    if json {
        format!(
            "{{\"name\":{},\"version\":{},\"os\":{},\"arch\":{}}}\n",
            json_string(NAME),
            json_string(VERSION),
            json_string(os),
            json_string(arch)
        )
    } else {
        format!("{NAME} {VERSION} ({os}-{arch})\n")
    }
}

/// Encode `value` as a JSON string literal.
pub fn json_string(value: &str) -> String {
    let mut out = String::with_capacity(value.len() + 2);
    out.push('"');
    for ch in value.chars() {
        match ch {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c if u32::from(c) < 0x20 => {
                let _ = write!(out, "\\u{:04x}", u32::from(c));
            }
            c => out.push(c),
        }
    }
    out.push('"');
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn no_args_is_help() {
        assert_eq!(parse(Vec::<&str>::new()), Ok(Command::Help));
        assert_eq!(parse(["--help"]), Ok(Command::Help));
    }

    #[test]
    fn version_forms() {
        assert_eq!(parse(["--version"]), Ok(Command::Version { json: false }));
        assert_eq!(parse(["version"]), Ok(Command::Version { json: false }));
        assert_eq!(
            parse(["version", "--json"]),
            Ok(Command::Version { json: true })
        );
    }

    #[test]
    fn rejects_unknown_input() {
        assert!(parse(["install"]).is_err());
        assert!(parse(["version", "--yaml"]).is_err());
        assert!(parse(["--help", "extra"]).is_err());
    }

    #[test]
    fn json_escapes_control_and_quotes() {
        assert_eq!(json_string("a\"b\\c\n\u{1}"), "\"a\\\"b\\\\c\\n\\u0001\"");
    }

    #[test]
    fn version_json_has_fields() {
        let out = version_text(true);
        assert!(out.starts_with("{\"name\":\"oaos\",\"version\":\""));
        assert!(out.contains("\"os\":") && out.contains("\"arch\":"));
    }
}
