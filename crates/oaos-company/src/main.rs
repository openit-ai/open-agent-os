// SPDX-License-Identifier: BUSL-1.1
// Company edition: see LICENSE-COMPANY at the repository root.
//! `oaos-company`: Company edition tool (ADR 0003 R3, docs/spec/company-vault.md).
//!
//! * `oaos-company vault <command> ...` — the command line of `editions/company/app/vault.py`.
//! * `oaos-company migrate project-to-company ...` — `bootstrap/migrate/project-to-company.sh`.
//!
//! Company servers are Ubuntu; other platforms build a stub that exits 3.

#[cfg(unix)]
mod migrate;
#[cfg(unix)]
mod pystr;
#[cfg(unix)]
mod vault;

use std::ffi::OsString;
use std::process::ExitCode;

/// `help` lists every command as `oaos-company WORDS`; the Shell callers
/// (`oaos_company_bin_for`, bootstrap/lib/oaos-bin.sh) use the binary only for listed commands.
#[cfg(unix)]
const HELP: &str = "oaos-company — Open Agent OS Company edition tool (BUSL-1.1)

Usage:
  oaos-company vault ensure-key ENV_FILE
  oaos-company vault check-key ENV_FILE
  oaos-company vault check-usage ENV_FILE
  oaos-company vault rotate ENV_FILE KEY_BACKUP_DIR
  oaos-company vault check-backup LIVE_ENV RESTORED_ENV [DATABASE]
  oaos-company migrate project-to-company --source user@host [--dry-run] [--include-config] [--help]
  oaos-company version [--json]
  oaos-company help

vault: same commands, files and exit codes as editions/company/app/vault.py
  (0 done · 3 key, file or database check failed, or rotation pending · 1 usage).
  Keys and credentials are never printed.
migrate project-to-company: same options and output as bootstrap/migrate/project-to-company.sh
  (0 migrated or planned · 3 source missing or tool unavailable · 1 error).
";

fn version(json: bool) -> String {
    let version = env!("CARGO_PKG_VERSION");
    if json {
        format!(
            "{{\"name\":\"oaos-company\",\"version\":\"{version}\",\"license\":\"BUSL-1.1\"}}\n"
        )
    } else {
        format!("oaos-company {version}\n")
    }
}

fn exit(code: i32) -> ExitCode {
    ExitCode::from(u8::try_from(code).unwrap_or(1))
}

#[cfg(unix)]
fn run(args: &[OsString]) -> i32 {
    let words: Vec<Option<&str>> = args.iter().map(|a| a.to_str()).collect();
    match words.as_slice() {
        [Some("vault"), ..] => vault::main(&args[1..]),
        [Some("migrate"), Some("project-to-company"), ..] => migrate::main(&args[2..]),
        [Some("version")] => {
            print!("{}", version(false));
            0
        }
        [Some("version"), Some("--json")] => {
            print!("{}", version(true));
            0
        }
        [Some("help" | "--help" | "-h")] => {
            print!("{HELP}");
            0
        }
        _ => {
            eprint!("{HELP}");
            1
        }
    }
}

#[cfg(not(unix))]
fn run(args: &[OsString]) -> i32 {
    match args.first().and_then(|a| a.to_str()) {
        Some("version") => {
            print!("{}", version(args.get(1).is_some_and(|a| a == "--json")));
            0
        }
        _ => {
            eprintln!("BLOCKED: oaos-company supports Linux (Ubuntu) Company servers only.");
            3
        }
    }
}

fn main() -> ExitCode {
    let args: Vec<OsString> = std::env::args_os().skip(1).collect();
    exit(run(&args))
}
