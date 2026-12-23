// SPDX-License-Identifier: BUSL-1.1
// Company edition: see LICENSE-COMPANY at the repository root.
//! Company installer and verifier (ADR 0003 R3-d, docs/spec/company-stages.md):
//!
//! * `oaos-company install --stage cNN [--dry-run] [--status] [--help]` — `editions/company/install.sh`
//! * `oaos-company verify --phase cNN --read-back` — `bootstrap/verify/company-verify.sh`
//! * `oaos-company migrate schema [--check] [--through N]` — `editions/company/lib/migrate.sh`
//! * `oaos-company evidence PHASE CODE STARTED FINISHED FILE` — `editions/company/lib/evidence.py`
//!
//! The Shell entry points delegate here when a verified binary lists the command; they pass
//! their `repo_root` as `OAOS_REPO_ROOT` (the SQL, read-back and app files stay in the tree).

mod common;
mod ctx;
pub mod evidence;
mod install;
mod schema;
mod stages;
mod text;
mod verify;

use std::ffi::OsString;

use ctx::Ctx;

fn strings(args: &[OsString]) -> Option<Vec<String>> {
    args.iter().map(|a| a.to_str().map(str::to_owned)).collect()
}

/// `OAOS_REPO_ROOT`, else the repository around the current directory.
fn repo_root() -> Option<String> {
    let is_repo = |dir: &std::path::Path| dir.join("editions/company/install.sh").is_file();
    if let Some(root) = std::env::var("OAOS_REPO_ROOT")
        .ok()
        .filter(|r| !r.is_empty())
    {
        return is_repo(std::path::Path::new(&root)).then_some(root);
    }
    let cwd = std::env::current_dir().ok()?;
    cwd.ancestors()
        .find(|dir| is_repo(dir))
        .map(|dir| dir.to_string_lossy().into_owned())
}

fn context() -> Result<Ctx, i32> {
    match repo_root() {
        Some(root) => Ok(Ctx::new(root)),
        None => {
            eprintln!(
                "BLOCKED: run oaos-company from the open-agent-os repository (or set OAOS_REPO_ROOT); it needs editions/company and bootstrap/."
            );
            Err(3)
        }
    }
}

pub fn install_main(args: &[OsString]) -> i32 {
    let Some(args) = strings(args) else {
        eprint!("{}", install::USAGE);
        return 1;
    };
    // `--help` needs no repository (install.sh prints it without HOME too).
    if args
        .iter()
        .take_while(|a| *a != "--stage")
        .any(|a| a == "--help" || a == "-h")
        && repo_root().is_none()
    {
        print!("{}", install::USAGE);
        return 0;
    }
    match context() {
        Ok(ctx) => install::run(&ctx, &args),
        Err(code) => code,
    }
}

pub fn verify_main(args: &[OsString]) -> i32 {
    let Some(args) = strings(args) else {
        eprint!("{}", verify::USAGE);
        return 1;
    };
    match context() {
        Ok(ctx) => verify::main(&ctx, &args),
        Err(code) => code,
    }
}

pub fn schema_main(args: &[OsString]) -> i32 {
    let Some(args) = strings(args) else {
        eprint!("{}", schema::USAGE);
        return 1;
    };
    match context() {
        Ok(ctx) => {
            // migrate.sh exports only its log name.
            ctx.export("OAOS_LOG_NAME", &ctx.get_or("OAOS_LOG_NAME", "company"));
            schema::main(&ctx, &args)
        }
        Err(code) => code,
    }
}

pub fn evidence_main(args: &[OsString]) -> i32 {
    match strings(args) {
        Some(args) => evidence::main(&args),
        None => 2,
    }
}
