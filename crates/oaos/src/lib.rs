//! Open Agent OS command-line tool.
//!
//! Shared bootstrap helpers move here in R2 (docs/spec/oaos-cli.md). So far: `version`,
//! `help` and the read-only `env get` / `env dump` (Hermes `.env` with Hermes' own rules).
//!
//! Exit codes follow the OAOS verify convention: 0 PASS, 2 MANUAL, 1 FAIL
//! (usage errors are FAIL).

use std::fmt::Write as _;

pub mod install;
pub mod platform;
pub mod probe;
pub use oaos_shared::secrets;
pub use oaos_shared::state;
pub mod verify;

pub const NAME: &str = env!("CARGO_PKG_NAME");
pub const VERSION: &str = env!("CARGO_PKG_VERSION");

/// Exit code for a passing run.
pub const EXIT_PASS: i32 = 0;
/// Exit code for a failing run or a usage error.
pub const EXIT_FAIL: i32 = 1;

#[derive(Debug, PartialEq, Eq)]
pub enum Command {
    Help,
    Version {
        json: bool,
    },
    /// Print one value of the Hermes `.env` (no newline handling: value then `\n`).
    EnvGet {
        key: String,
        file: Option<String>,
    },
    /// Print a stage status from the install state file.
    StateGet {
        name: String,
        opts: StateOpts,
    },
    /// Record a stage status (validated, atomic write).
    StateMark {
        name: String,
        status: String,
        detail: String,
        opts: StateOpts,
    },
    /// Exit 0 when the state file is absent or valid JSON, 1 otherwise.
    StateValidate {
        opts: StateOpts,
    },
    /// Print every effective `.env` value as a JSON object (sorted keys).
    EnvDump {
        file: Option<String>,
    },
    /// Copy standard input to standard output with secret-like values masked.
    Redact,
    /// Read-only platform decisions (`oaos platform ...`).
    Platform(PlatformCmd),
    /// Telegram getMe with the token on stdin.
    ProbeTelegram {
        api_base: String,
        timeout: u64,
    },
    /// IMAP/SMTP login with the password on stdin.
    ProbeMail {
        kind: String,
        login: String,
        host: String,
        port: Option<u16>,
        plain: bool,
        timeout: u64,
    },
    /// Verify report: rows on stdin → table or JSON, exit 0/1/2 (3 on malformed rows).
    VerifyReport {
        json: bool,
    },
    /// The Personal installer with its own options (`editions/personal/install.sh`).
    InstallPersonal(Vec<String>),
    /// The Project installer with its own options (`editions/project/install.sh`).
    InstallProject(Vec<String>),
    /// `bootstrap/migrate/personal-to-project.sh` with its own options.
    MigratePersonalToProject(Vec<String>),
    /// The Personal verifier with its own options (`bootstrap/verify/personal-verify.sh`).
    VerifyPersonal(Vec<String>),
    /// The Project verifier with its own options (`bootstrap/verify/project-verify.sh`).
    VerifyProject(Vec<String>),
    /// Count secret-like values in files, directories or `-` (stdin); never print them.
    ScanSecrets {
        paths: Vec<String>,
        opts: secrets::ScanOpts,
        list: bool,
    },
}

#[derive(Debug, PartialEq, Eq)]
pub enum PlatformCmd {
    Detect,
    Arch,
    HermesHome,
    Path(String),
    Sha256(String),
    FileCheck(String),
    LoopbackOnly(Vec<String>),
}

/// Exit code when the check could not run (unreadable input): BLOCKED.
pub const EXIT_BLOCKED: i32 = 3;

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
        Some("env") => parse_env(iter),
        Some("state") => parse_state(iter),
        Some("redact") => {
            reject_extra(iter)?;
            Ok(Command::Redact)
        }
        Some("scan-secrets") => parse_scan(iter),
        Some("platform") => parse_platform(iter),
        Some("probe") => parse_probe(iter),
        Some("install") => match iter.next() {
            // The installer parses its own options (same messages as install.sh).
            Some("personal") => Ok(Command::InstallPersonal(iter.map(str::to_owned).collect())),
            Some("project") => Ok(Command::InstallProject(iter.map(str::to_owned).collect())),
            _ => Err(UsageError(
                "usage: oaos install personal|project [OPTIONS] (oaos install EDITION --help)"
                    .into(),
            )),
        },
        Some("migrate") => match iter.next() {
            // The migrations parse their own options (same messages as the Shell scripts).
            Some("personal-to-project") => Ok(Command::MigratePersonalToProject(
                iter.map(str::to_owned).collect(),
            )),
            _ => Err(UsageError(
                "usage: oaos migrate personal-to-project [OPTIONS]".into(),
            )),
        },
        Some("verify") => match iter.next() {
            // The verifiers parse their own options (same messages as the Shell verifiers).
            Some("personal") => Ok(Command::VerifyPersonal(iter.map(str::to_owned).collect())),
            Some("project") => Ok(Command::VerifyProject(iter.map(str::to_owned).collect())),
            Some("report") => match (iter.next(), iter.next()) {
                (None, None) => Ok(Command::VerifyReport { json: false }),
                (Some("--json"), None) => Ok(Command::VerifyReport { json: true }),
                _ => Err(UsageError(
                    "usage: oaos verify report [--json] < rows".into(),
                )),
            },
            _ => Err(UsageError(
                "usage: oaos verify personal|project [OPTIONS] | oaos verify report [--json] < rows"
                    .into(),
            )),
        },
        Some(other) => Err(UsageError(format!("unknown command: {other}"))),
    }
}

fn parse_env<'a>(mut iter: impl Iterator<Item = &'a str>) -> Result<Command, UsageError> {
    let sub = iter.next();
    let mut file = None;
    let mut positional = Vec::new();
    let mut json = false;
    while let Some(arg) = iter.next() {
        match arg {
            "--file" => {
                file = Some(
                    iter.next()
                        .ok_or_else(|| UsageError("--file needs a path".into()))?
                        .to_owned(),
                );
            }
            "--json" => json = true,
            other if other.starts_with("--") => {
                return Err(UsageError(format!("unknown option for env: {other}")));
            }
            other => positional.push(other.to_owned()),
        }
    }
    match (sub, positional.as_slice(), json) {
        (Some("get"), [key], false) => Ok(Command::EnvGet {
            key: key.clone(),
            file,
        }),
        (Some("dump"), [], true) => Ok(Command::EnvDump { file }),
        (Some("dump"), [], false) => Err(UsageError("env dump needs --json".into())),
        _ => Err(UsageError(
            "usage: oaos env get KEY [--file PATH] | oaos env dump --json [--file PATH]".into(),
        )),
    }
}

fn parse_probe<'a>(mut iter: impl Iterator<Item = &'a str>) -> Result<Command, UsageError> {
    let usage = || {
        UsageError(
            "usage: oaos probe telegram [--api-base URL] [--timeout S] < token | \
             oaos probe mail imap|smtp --login ADDRESS --host HOST [--port N] [--plain] [--timeout S] < password"
                .into(),
        )
    };
    let sub = iter.next().ok_or_else(usage)?;
    let kind = if sub == "mail" {
        iter.next().ok_or_else(usage)?.to_owned()
    } else {
        String::new()
    };
    let (mut api_base, mut timeout, mut login, mut host, mut port, mut plain) = (
        "https://api.telegram.org".to_owned(),
        15_u64,
        None,
        None,
        None,
        false,
    );
    while let Some(arg) = iter.next() {
        let mut value = || iter.next().map(str::to_owned).ok_or_else(usage);
        match arg {
            "--api-base" => api_base = value()?,
            "--timeout" => timeout = value()?.parse().map_err(|_| usage())?,
            "--login" => login = Some(value()?),
            "--host" => host = Some(value()?),
            "--port" => port = Some(value()?.parse().map_err(|_| usage())?),
            "--plain" => plain = true,
            _ => return Err(usage()),
        }
    }
    match sub {
        "telegram" if login.is_none() && host.is_none() && port.is_none() && !plain => {
            Ok(Command::ProbeTelegram { api_base, timeout })
        }
        "mail" if (kind == "imap" || kind == "smtp") => Ok(Command::ProbeMail {
            kind,
            login: login.ok_or_else(usage)?,
            host: host.ok_or_else(usage)?,
            port,
            plain,
            timeout,
        }),
        _ => Err(usage()),
    }
}

fn parse_platform<'a>(mut iter: impl Iterator<Item = &'a str>) -> Result<Command, UsageError> {
    let sub = iter.next();
    let rest: Vec<String> = iter.map(str::to_owned).collect();
    let cmd = match (sub, rest.as_slice()) {
        (Some("detect"), []) => PlatformCmd::Detect,
        (Some("arch"), []) => PlatformCmd::Arch,
        (Some("hermes-home"), []) => PlatformCmd::HermesHome,
        (Some("path"), [name]) => PlatformCmd::Path(name.clone()),
        (Some("sha256"), [file]) => PlatformCmd::Sha256(file.clone()),
        (Some("file-check"), [file]) => PlatformCmd::FileCheck(file.clone()),
        (Some("loopback-only"), addrs) => PlatformCmd::LoopbackOnly(addrs.to_vec()),
        _ => {
            return Err(UsageError(
                "usage: oaos platform detect | arch | hermes-home | path NAME | sha256 FILE | \
                 file-check FILE | loopback-only ADDR..."
                    .into(),
            ));
        }
    };
    Ok(Command::Platform(cmd))
}

fn parse_scan<'a>(mut iter: impl Iterator<Item = &'a str>) -> Result<Command, UsageError> {
    let mut opts = secrets::ScanOpts::default();
    let mut paths = Vec::new();
    let mut list = false;
    while let Some(arg) = iter.next() {
        match arg {
            "--ignore-comments" => opts.ignore_comments = true,
            "--list" => list = true,
            "--exclude" => opts.exclude.push(
                iter.next()
                    .ok_or_else(|| UsageError("--exclude needs a directory name".into()))?
                    .to_owned(),
            ),
            other if other.starts_with("--") => {
                return Err(UsageError(format!(
                    "unknown option for scan-secrets: {other}"
                )));
            }
            other => paths.push(other.to_owned()),
        }
    }
    if paths.is_empty() {
        return Err(UsageError(
            "usage: oaos scan-secrets [--ignore-comments] [--exclude DIR]... [--list] PATH|-..."
                .into(),
        ));
    }
    Ok(Command::ScanSecrets { paths, opts, list })
}

/// Options shared by the `state` commands; `None` means "use the environment default".
#[derive(Debug, PartialEq, Eq, Default, Clone)]
pub struct StateOpts {
    pub file: Option<String>,
    pub edition: Option<String>,
    pub stages: Option<String>,
}

impl StateOpts {
    /// `--file`, else `$OAOS_STATE_FILE`, else `~/.oaos-install/state.json`.
    pub fn file(&self) -> std::path::PathBuf {
        if let Some(file) = &self.file {
            return file.into();
        }
        match std::env::var("OAOS_STATE_FILE") {
            Ok(file) if !file.is_empty() => file.into(),
            _ => std::path::Path::new(&std::env::var("HOME").unwrap_or_default())
                .join(".oaos-install/state.json"),
        }
    }

    /// `--edition`, else `$OAOS_STATE_EDITION`, else `personal`.
    pub fn edition(&self) -> String {
        self.edition
            .clone()
            .or_else(|| {
                std::env::var("OAOS_STATE_EDITION")
                    .ok()
                    .filter(|v| !v.is_empty())
            })
            .unwrap_or_else(|| "personal".into())
    }

    /// `--stages`, else `$OAOS_STAGES`, else the Personal list.
    pub fn stages(&self) -> String {
        self.stages
            .clone()
            .or_else(|| std::env::var("OAOS_STAGES").ok().filter(|v| !v.is_empty()))
            .unwrap_or_else(|| state::DEFAULT_STAGES.into())
    }
}

fn parse_state<'a>(mut iter: impl Iterator<Item = &'a str>) -> Result<Command, UsageError> {
    let usage = || {
        UsageError("usage: oaos state get NAME | mark NAME STATUS [--detail TEXT] | validate  [--file F] [--edition E] [--stages \"A B\"]".into())
    };
    let sub = iter.next().ok_or_else(usage)?;
    let mut opts = StateOpts::default();
    let mut detail = String::new();
    let mut positional = Vec::new();
    while let Some(arg) = iter.next() {
        let mut value = || {
            iter.next()
                .map(str::to_owned)
                .ok_or_else(|| UsageError(format!("{arg} needs a value")))
        };
        match arg {
            "--file" => opts.file = Some(value()?),
            "--edition" => opts.edition = Some(value()?),
            "--stages" => opts.stages = Some(value()?),
            "--detail" => detail = value()?,
            other if other.starts_with("--") => {
                return Err(UsageError(format!("unknown option for state: {other}")));
            }
            other => positional.push(other.to_owned()),
        }
    }
    match (sub, positional.as_slice()) {
        ("get", [name]) => Ok(Command::StateGet {
            name: name.clone(),
            opts,
        }),
        ("mark", [name, status]) => Ok(Command::StateMark {
            name: name.clone(),
            status: status.clone(),
            detail,
            opts,
        }),
        ("validate", []) => Ok(Command::StateValidate { opts }),
        _ => Err(usage()),
    }
}

/// `--file`, else `$HERMES_HOME/.env`, else `~/.hermes/.env`.
pub fn env_file(file: Option<&str>) -> std::path::PathBuf {
    if let Some(file) = file {
        return file.into();
    }
    match std::env::var("HERMES_HOME") {
        Ok(home) if !home.is_empty() => std::path::Path::new(&home).join(".env"),
        _ => std::path::Path::new(&std::env::var("HOME").unwrap_or_default()).join(".hermes/.env"),
    }
}

/// JSON object of `values` with sorted keys.
pub fn json_object(values: &std::collections::HashMap<String, String>) -> String {
    let mut keys: Vec<&String> = values.keys().collect();
    keys.sort();
    let body: Vec<String> = keys
        .iter()
        .map(|k| format!("{}:{}", json_string(k), json_string(&values[*k])))
        .collect();
    format!("{{{}}}\n", body.join(","))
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
         {NAME} env get KEY        Print one Hermes .env value, read with Hermes' rules (read-only;\n  \
                                   prints a secret — capture it, never log it). --file PATH overrides\n  \
                                   $HERMES_HOME/.env. Missing key: exit 1, nothing printed\n  \
         {NAME} env dump --json    Every effective .env value as JSON (read-only; for tests)\n  \
         {NAME} state get NAME     Stage status from the install state (read-only)\n  \
         {NAME} state mark NAME STATUS [--detail TEXT]\n  \
                                   Record a stage status (validated; atomic write; CHANGES the state file)\n  \
         {NAME} state validate     0 when the state file is absent or valid JSON, 1 otherwise\n  \
                                   state options: --file F (default $OAOS_STATE_FILE), --edition E,\n  \
                                   --stages \"A B\" (defaults $OAOS_STATE_EDITION, $OAOS_STAGES)\n  \
         {NAME} redact             Copy stdin to stdout with secret-like values masked (read-only)\n  \
         {NAME} scan-secrets PATH|-...\n  \
                                   Print the number of secret-like values (never the values);\n  \
                                   exit 0 none, 1 found, 3 unreadable input. --ignore-comments skips\n  \
                                   lines starting with #, --exclude DIR skips a directory name,\n  \
                                   --list also prints path:line of each match\n  \
         {NAME} platform detect    Print the lane (linux, macos, windows-gitbash); exit 3 unsupported\n  \
         {NAME} platform arch | hermes-home | path NAME\n  \
                                   Print the CPU (x86_64, arm64), the Hermes home or a platform path\n  \
                                   (state logs backups cache wiki relay himalaya scripts bin)\n  \
         {NAME} platform sha256 FILE\n  \
                                   Print the file's SHA-256 (lowercase hex)\n  \
         {NAME} platform file-check FILE\n  \
                                   0 when FILE is owner-only (600, own account, parent not group/other\n  \
                                   writable); 1 otherwise (reason on stderr); 3 on Windows (ACLs: Shell)\n  \
         {NAME} platform loopback-only ADDR...\n  \
                                   0 when every listener address is loopback, 1 otherwise\n  \
         {NAME} probe telegram [--api-base URL] [--timeout S] < TOKEN\n  \
                                   Telegram getMe with the token on stdin; prints valid, HTTP <code>,\n  \
                                   rejected or network error; exit 0 valid, 1 rejected, 3 network\n  \
         {NAME} probe mail imap|smtp --login ADDRESS --host HOST [--port N] [--timeout S] < PASSWORD\n  \
                                   IMAP 993 TLS / SMTP 587 STARTTLS login, password on stdin; prints\n  \
                                   login succeeded, login rejected or connection failed (exit 0/1/3).\n  \
                                   --plain only with OAOS_TEST_MODE=1 (smoke-test servers)\n  \
         {NAME} verify report [--json]\n  \
                                   Read check<TAB>status<TAB>evidence rows on stdin; print the table\n  \
                                   (or JSON); exit 0 all PASS/SKIP, 2 MANUAL pending, 1 any FAIL,\n  \
                                   3 malformed rows. Evidence is masked (oaos redact)\n  \
         {NAME} verify personal [--json] [--offline] [--confirm item[,item...]] [--help]\n  \
                                   The Personal verifier (bootstrap/verify/personal-verify.sh, which\n  \
                                   delegates here): 21 checks; exit 0 PASS/SKIP, 2 MANUAL, 1 FAIL,\n  \
                                   3 could not run. Read-only except a fresh owner-only Hermes backup\n  \
         {NAME} verify project [--json] [--offline] [--confirm item[,item...]] [--help]\n  \
                                   The Project verifier (bootstrap/verify/project-verify.sh, which\n  \
                                   delegates here; Ubuntu LTS, run from the repository); same exit\n  \
                                   codes. Runs the daily backup job and a restore dry run\n  \
         {NAME} install personal [--dry-run] [--stage A,B] [--status] [--yes] [--recheck]\n  \
                                   [--reverify] [--timezone Area/City] [--skip-verify] [--help]\n  \
                                   The Personal installer (editions/personal/install.sh, which\n  \
                                   delegates here); CHANGES the system unless --dry-run\n  \
         {NAME} install project [--dry-run] [--stage A,B] [--status] [--yes] [--recheck]\n  \
                                   [--reverify] [--timezone Area/City] [--skip-verify] [--help]\n  \
                                   The Project installer (editions/project/install.sh, which\n  \
                                   delegates here; Ubuntu LTS); CHANGES the system unless --dry-run\n  \
         {NAME} migrate personal-to-project (--source user@host | --source-root DIR) [...]\n  \
                                   Copy the Personal wiki and harness into this Project account\n  \
                                   (bootstrap/migrate/personal-to-project.sh options; --dry-run plans)\n  \
         {NAME} help               Print this help (read-only)\n\
         \n\
         State-changing commands support --dry-run (plan only, no writes).\n\
         \n\
         Exit codes: 0 PASS, 1 FAIL, 2 MANUAL, 3 BLOCKED.\n"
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
        assert!(parse(["install", "company"]).is_err());
        assert!(parse(["migrate", "project-to-company"]).is_err());
        assert!(parse(["version", "--yaml"]).is_err());
        assert!(parse(["--help", "extra"]).is_err());
    }

    #[test]
    fn verify_forms() {
        assert_eq!(
            parse(["verify", "personal", "--json", "--offline"]),
            Ok(Command::VerifyPersonal(vec![
                "--json".into(),
                "--offline".into()
            ]))
        );
        assert_eq!(
            parse(["verify", "project"]),
            Ok(Command::VerifyProject(Vec::new()))
        );
        assert_eq!(
            parse(["verify", "report", "--json"]),
            Ok(Command::VerifyReport { json: true })
        );
        assert!(parse(["verify", "report", "--yaml"]).is_err());
        assert!(parse(["verify", "company"]).is_err());
        let help = help_text();
        for words in [
            "oaos verify personal",
            "oaos verify project",
            "oaos verify report",
        ] {
            assert!(help.contains(words), "{words}");
        }
    }

    #[test]
    fn project_and_migrate_forms() {
        assert_eq!(
            parse(["install", "project", "--stage", "wiki"]),
            Ok(Command::InstallProject(vec![
                "--stage".into(),
                "wiki".into()
            ]))
        );
        assert_eq!(
            parse(["migrate", "personal-to-project", "--dry-run"]),
            Ok(Command::MigratePersonalToProject(vec!["--dry-run".into()]))
        );
        let help = help_text();
        for words in ["oaos install project", "oaos migrate personal-to-project"] {
            assert!(help.contains(words), "{words}");
        }
    }

    #[test]
    fn state_forms() {
        assert_eq!(
            parse(["state", "get", "prep"]),
            Ok(Command::StateGet {
                name: "prep".into(),
                opts: StateOpts::default()
            })
        );
        let mark = parse([
            "state",
            "mark",
            "mail",
            "SKIP",
            "--detail",
            "not selected",
            "--edition",
            "personal",
            "--file",
            "/s.json",
        ]);
        assert_eq!(
            mark,
            Ok(Command::StateMark {
                name: "mail".into(),
                status: "SKIP".into(),
                detail: "not selected".into(),
                opts: StateOpts {
                    file: Some("/s.json".into()),
                    edition: Some("personal".into()),
                    stages: None
                }
            })
        );
        assert!(parse(["state", "mark", "mail"]).is_err());
        assert!(parse(["state", "get"]).is_err());
        assert!(parse(["state", "validate", "x"]).is_err());
        assert!(parse(["state", "get", "a", "--edition"]).is_err());
    }

    #[test]
    fn env_forms() {
        assert_eq!(
            parse(["env", "get", "A"]),
            Ok(Command::EnvGet {
                key: "A".into(),
                file: None
            })
        );
        assert_eq!(
            parse(["env", "get", "A", "--file", "/x"]),
            Ok(Command::EnvGet {
                key: "A".into(),
                file: Some("/x".into())
            })
        );
        assert_eq!(
            parse(["env", "dump", "--json"]),
            Ok(Command::EnvDump { file: None })
        );
        assert!(parse(["env", "dump"]).is_err());
        assert!(parse(["env", "get"]).is_err());
        assert!(parse(["env", "get", "A", "B"]).is_err());
        assert!(parse(["env", "set", "A"]).is_err());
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
