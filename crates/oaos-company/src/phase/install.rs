// SPDX-License-Identifier: BUSL-1.1
// Company edition: see LICENSE-COMPANY at the repository root.
//! `editions/company/install.sh`: options, `--status` table, `--dry-run` plans, the phase
//! table and the checkpoint written for each result (docs/spec/company-stages.md §1, §2, §4).

use std::sync::LazyLock;

use regex::Regex;

use super::ctx::{Ctx, STAGES, Stop};
use super::{stages, text};

pub const USAGE: &str =
    "Usage: bash editions/company/install.sh --stage cNN [--dry-run] [--status] [--help]
Stages: c01 through c20. All stages are implemented.
--status reads Company checkpoints without changing the system.
--dry-run prints the selected stage plan without changing state or the system.
Exit: 0 = selected stage applied; 3 = prerequisite/gate blocked; 1 = error.
Database: set PGDATABASE and libpq PG* variables or PGSERVICE in the environment.
";

static STAGE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^c(0[1-9]|1[0-9]|20)$").unwrap_or_else(|_| unreachable!()));

/// The exports install.sh and company-verify.sh make before any stage runs.
pub fn export_company(ctx: &Ctx) {
    let log = ctx.get_or("OAOS_LOG_NAME", "company");
    ctx.export("OAOS_LOG_NAME", &log);
    ctx.export("OAOS_STATE_EDITION", "company");
    ctx.export("OAOS_STAGES", &STAGES.join(" "));
    ctx.export("OAOS_STATE_FILE", &ctx.state_file());
}

/// `oaos-company install ARGS...` (also run in-process by the C02 read-back).
pub fn run(ctx: &Ctx, args: &[String]) -> i32 {
    let mut selected = String::new();
    let mut status = false;
    let mut dry_run = false;
    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "--stage" => {
                let Some(value) = args.get(i + 1) else {
                    ctx.err(USAGE);
                    return 1;
                };
                if !(selected.is_empty() && STAGE.is_match(value)) {
                    ctx.err(USAGE);
                    return 1;
                }
                selected.clone_from(value);
                i += 2;
            }
            "--status" => {
                status = true;
                i += 1;
            }
            "--dry-run" => {
                dry_run = true;
                i += 1;
            }
            "--help" | "-h" => {
                ctx.out(USAGE);
                return 0;
            }
            _ => {
                ctx.err(USAGE);
                return 1;
            }
        }
    }
    if ctx.home().is_empty() {
        ctx.err("HOME is required.\n");
        return 1;
    }
    export_company(ctx);
    if dry_run {
        ctx.export("OAOS_NO_LOG_FILE", "1");
    }
    ctx.dry_run.set(dry_run);
    let code = body(ctx, &selected, status, dry_run);
    ctx.dry_run.set(false);
    code
}

fn body(ctx: &Ctx, selected: &str, status: bool, dry_run: bool) -> i32 {
    if !ctx.state_valid() {
        let _ =
            ctx.die("Company state file is invalid JSON; preserve and repair it before retrying.");
        return 1;
    }
    if status {
        show_table(ctx);
        return 0;
    }
    if selected.is_empty() {
        ctx.err(USAGE);
        return 1;
    }
    if dry_run {
        ctx.out(&format!("{}\n", text::plan(selected)));
        return 0;
    }
    let mut note = String::new();
    let result = match selected {
        "c01" => stages::c01(ctx, &mut note),
        "c02" => stages::c02(ctx),
        "c03" => stages::c03(ctx),
        "c04" => stages::c04(ctx),
        "c05" => stages::c05(ctx),
        "c06" => stages::c06(ctx),
        "c07" => stages::c07(ctx),
        "c08" => stages::c08(ctx),
        "c09" => stages::c09(ctx),
        "c10" => stages::c10(ctx),
        "c11" | "c12" | "c13" | "c14" => {
            stages::adapters(ctx, stages::adapter_provider(selected).unwrap_or(""))
        }
        "c15" => stages::c15(ctx),
        "c16" => stages::c16(ctx),
        "c17" => stages::c17(ctx),
        "c18" => stages::c18(ctx),
        "c19" => stages::c19(ctx),
        "c20" => stages::c20(ctx),
        _ => Err(Stop::Code(1)),
    };
    let notes = text::notes(selected);
    let pick = |default: &str| {
        if note.is_empty() {
            default.to_owned()
        } else {
            note.clone()
        }
    };
    let (mark, code) = match result {
        Ok(()) => {
            if ctx.stage_status(selected) != "verified" {
                (ctx.stage_mark(selected, "applied", &notes[0]), 0)
            } else {
                (Ok(()), 0)
            }
        }
        Err(Stop::Code(3)) => (ctx.stage_mark(selected, "blocked", &pick(&notes[1])), 3),
        Err(Stop::Code(_)) => (ctx.stage_mark(selected, "failed", &pick(&notes[2])), 1),
        // `die` inside a stage exits install.sh at once: no checkpoint, no table (audit A3).
        Err(Stop::Die) => return 1,
    };
    if mark.is_err() {
        return 1;
    }
    show_table(ctx);
    code
}

/// `show_table`: PHASE, STATUS and the flat view's `updated_at` for verified phases.
pub fn show_table(ctx: &Ctx) {
    let state = ctx.read_state();
    let mut out = format!("{:<6} {:<10} {}\n", "PHASE", "STATUS", "VERIFIED_AT");
    for stage in STAGES {
        let status = ctx.stage_status(stage);
        let mut time = "-".to_owned();
        if status == "verified" {
            let value = state
                .as_ref()
                .and_then(|s| s.get("stages"))
                .and_then(|s| s.get(stage))
                .and_then(|s| s.get("updated_at"));
            time = match value {
                None | Some(serde_json::Value::Null | serde_json::Value::Bool(false)) => "-".into(),
                Some(serde_json::Value::String(text)) => text.clone(),
                Some(other) => other.to_string(),
            };
        }
        out.push_str(&format!("{stage:<6} {status:<10} {time}\n"));
    }
    ctx.out(&out);
}
