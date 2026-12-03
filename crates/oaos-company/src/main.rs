// SPDX-License-Identifier: BUSL-1.1
// Company edition: see LICENSE-COMPANY at the repository root.
//! `oaos-company`: Company edition tool (ADR 0003 R3, docs/spec/company-vault.md).
//!
//! * `oaos-company vault <command> ...` — the command line of `editions/company/app/vault.py`.
//! * `oaos-company migrate project-to-company ...` — `bootstrap/migrate/project-to-company.sh`.
//! * `oaos-company serve [--stage c09]` — the console service, `editions/company/app/console_app.py`
//!   (C09: `console.py`), docs/spec/company-service.md; `serve` also answers the ADR 0001
//!   governance API on its unix socket.
//! * `oaos-company governance issue|revoke|list ENV_FILE ...` — governance API service tokens.
//! * `oaos-company profile provision|revoke|sync|check|list ENV_FILE ...` — one Hermes profile
//!   per member with the pinned plugin, a member-bound token, a route and short-lived access
//!   tokens from the member's own Vault rows (ADR 0001 R3).
//! * `oaos-company llm-gateway` — the OpenAI-compatible LLM gateway member profiles use as their
//!   provider (ADR 0001 R4).
//! * `oaos-company install|verify|migrate schema|evidence ...` — the Company installer
//!   (`editions/company/install.sh`), read-back (`bootstrap/verify/company-verify.sh`), schema
//!   migrations and evidence JSON, docs/spec/company-stages.md (ADR 0003 R3-d).
//!
//! Company servers are Ubuntu; other platforms build a stub that exits 3.

#[cfg(unix)]
mod adapters;
#[cfg(unix)]
mod llm_router;
#[cfg(unix)]
mod migrate;
#[cfg(unix)]
mod phase;
#[cfg(unix)]
mod pystr;
#[cfg(unix)]
mod service;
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
  oaos-company serve
  oaos-company serve --stage c09
  oaos-company governance issue ENV_FILE --profile NAME [--member PROJECT_USER_ID] --out FILE [--org SLUG]
  oaos-company governance revoke ENV_FILE --profile NAME [--org SLUG]
  oaos-company governance list ENV_FILE [--org SLUG]
  oaos-company profile provision ENV_FILE --member PROJECT_USER_ID [--profile NAME] [--platform NAME] [--org SLUG]
  oaos-company profile revoke ENV_FILE --profile NAME [--org SLUG]
  oaos-company profile sync ENV_FILE [--org SLUG]
  oaos-company profile check ENV_FILE [--org SLUG]
  oaos-company profile list ENV_FILE [--org SLUG]
  oaos-company llm-gateway
  oaos-company install --stage cNN [--dry-run] [--status] [--help]
  oaos-company install --status
  oaos-company verify --phase cNN --read-back
  oaos-company migrate schema [--check] [--through VERSION]
  oaos-company evidence PHASE CODE STARTED FINISHED FILE
  oaos-company version [--json]
  oaos-company help

vault: same commands, files and exit codes as editions/company/app/vault.py
  (0 done · 3 key, file or database check failed, or rotation pending · 1 usage).
  Keys and credentials are never printed.
migrate project-to-company: same options and output as bootstrap/migrate/project-to-company.sh
  (0 migrated or planned · 3 source missing or tool unavailable · 1 error).
serve: the console service of editions/company/app/console_app.py on 127.0.0.1:8765
  (--stage c09: console.py on $OAOS_COMPANY_CONSOLE_PORT). Same routes, pages, cookies and
  SQL; runs until stopped (3 console secret missing or unsupported libpq setting · 1 cannot
  listen or usage). serve also answers the ADR 0001 governance API on the 0600 unix socket
  ~/.config/oaos-company/governance.sock (never on the TCP port), and receives the member
  OAuth delegation (/company/oauth/start|callback) and Slack events (/company/slack/events).
install / verify: the Company phases C01-C20 and their read-backs, same options, messages,
  state file, evidence JSON and exit codes as editions/company/install.sh (0 applied · 3
  blocked · 1 error) and bootstrap/verify/company-verify.sh (0 pass · 1 fail · 2 MANUAL ·
  3 BLOCKED). Run from the repository (or set OAOS_REPO_ROOT); the SQL stays in the tree.
migrate schema: editions/company/lib/migrate.sh (0 applied · 3 pending or unavailable · 1 error).
evidence: editions/company/lib/evidence.py (prints the evidence path; 2 usage).
governance: per-profile service tokens of the governance API (SHA-256 in the database; issue
  writes the token to a new 0600 file and never prints it). 0 done · 3 database, organization
  or member unavailable · 1 usage or refused.
llm-gateway: the OpenAI-compatible LLM gateway on 127.0.0.1:$OAOS_COMPANY_LLM_GATEWAY_PORT (8766)
  for member profiles: profile token + envelope headers, the Company route decided again,
  usage-billed models only with the C16/C07 approval, one fallback retry, usage and audit.
  Runs until stopped (3 unsupported libpq setting · 1 cannot listen or usage).
profile: one Hermes profile per member (Hermes CLI, pinned oaos-governance plugin, member-bound
  token file, gateway.profile_routes) and the sync of the member's own short-lived access
  tokens into the profile .env. Tokens are never printed. 0 done · 3 database or Hermes
  unavailable · 1 usage, refused or a failed profile (check: a failed read-back row).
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
        [Some("migrate"), Some("schema"), ..] => phase::schema_main(&args[2..]),
        [Some("install"), ..] => phase::install_main(&args[1..]),
        [Some("verify"), ..] => phase::verify_main(&args[1..]),
        [Some("evidence"), ..] => phase::evidence_main(&args[1..]),
        [Some("serve"), ..] => service::main(&args[1..]),
        [Some("governance"), ..] => service::governance_cli::main(&args[1..]),
        [Some("profile"), ..] => service::profiles::main(&args[1..]),
        [Some("llm-gateway"), ..] => service::llm_gateway::main(&args[1..]),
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
