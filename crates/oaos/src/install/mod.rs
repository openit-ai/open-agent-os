//! `oaos install personal` and `oaos install project` — the Personal installer
//! (`editions/personal/install.sh`, docs/spec/oaos-cli.md §18) and the Project installer
//! (`editions/project/install.sh`, §19) in Rust. Same options, stages, state file, logs, exit
//! codes (0 PASS, 1 FAIL, 2 MANUAL, 3 BLOCKED; final = most severe in the order 1 > 3 > 2 > 0)
//! and external commands as the Shell implementations, which delegate here when a verified
//! binary supports the command.

mod ctx;
mod lane;
mod migrate;
mod project;
mod project_stack;
mod project_text;
mod release_bin;
mod stages;
mod text;
mod verifier;
mod verifier_project;

use std::sync::LazyLock;

use regex::Regex;

use ctx::{Ctx, Lane, PROJECT_STAGES, STAGES};

pub use migrate::personal_to_project;
pub use verifier::verify_personal;
pub use verifier_project::verify_project;

static STAGE_LIST: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^[a-z]+(,[a-z]+)*$").expect("built-in pattern is valid"));
static TIMEZONE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"^[A-Za-z_]+(/[A-Za-z0-9_+-]+)+$").expect("built-in pattern is valid")
});

/// What differs between the edition installers; everything else is the shared loop below.
struct Edition {
    name: &'static str,
    stages: &'static [&'static str],
    usage: &'static str,
    started: &'static str,
    run_stage: fn(&Ctx, &stages::Opts, &str) -> i32,
    /// The state detail of a stage that returned 4 (Personal's optional mail); None: failed.
    skip_detail: Option<&'static str>,
}

const PERSONAL: Edition = Edition {
    name: "personal",
    stages: &STAGES,
    usage: text::USAGE,
    started: "Personal installation started.",
    run_stage: stages::run,
    skip_detail: Some(
        "not_selected: optional G5 mail; store OAOS_PERSONAL_MAIL_ADDRESS to select it",
    ),
};

const PROJECT: Edition = Edition {
    name: "project",
    stages: &PROJECT_STAGES,
    usage: project_text::USAGE,
    started: "Project installation started.",
    run_stage: project::run,
    skip_detail: None,
};

/// The repository the installer runs from: `$OAOS_REPO_ROOT` (set by `install.sh` when it
/// delegates), else the current directory or one of its parents.
fn repo_root(edition: &str) -> Option<String> {
    let entry = format!("editions/{edition}/install.sh");
    let is_repo = |dir: &std::path::Path| dir.join(&entry).is_file();
    if let Some(root) = std::env::var("OAOS_REPO_ROOT")
        .ok()
        .filter(|v| !v.is_empty())
    {
        return is_repo(std::path::Path::new(&root)).then_some(root);
    }
    let cwd = std::env::current_dir().ok()?;
    cwd.ancestors()
        .find(|d| is_repo(d))
        .map(|d| d.to_string_lossy().into_owned())
}

/// Severity order for the final exit code: 1 (error/FAIL) > 3 (blocked) > 2 (MANUAL) > 0.
fn severity(code: i32) -> u8 {
    match code {
        1 => 3,
        3 => 2,
        2 => 1,
        _ => 0,
    }
}

fn show_table(ctx: &Ctx) {
    let mut out = format!("{:<12} {:<10}\n", "STAGE", "STATUS");
    for stage in ctx.stages {
        out.push_str(&format!("{stage:<12} {:<10}\n", ctx.stage_status(stage)));
    }
    print!("{out}");
}

/// Runs the Personal installer with the arguments after `oaos install personal`.
pub fn run(args: &[String]) -> i32 {
    run_edition(&PERSONAL, args)
}

/// Runs the Project installer with the arguments after `oaos install project`.
pub fn run_project(args: &[String]) -> i32 {
    run_edition(&PROJECT, args)
}

fn run_edition(edition: &Edition, args: &[String]) -> i32 {
    let ctx = Ctx::for_edition(
        repo_root(edition.name).unwrap_or_default(),
        edition.name,
        edition.stages,
    );
    let usage_error = || {
        eprint!("{}", edition.usage);
        1
    };
    let mut selected: Vec<String> = Vec::new();
    let (mut yes, mut skip_verify, mut show_status, mut recheck) = (false, false, false, false);
    let mut timezone = String::new();
    let mut iter = args.iter();
    while let Some(arg) = iter.next() {
        match arg.as_str() {
            "--dry-run" => ctx.dry_run.set(true),
            "--status" => show_status = true,
            "--yes" => yes = true,
            "--skip-verify" => skip_verify = true,
            "--recheck" => recheck = true,
            "--reverify" => selected.push("verify".into()),
            "--stage" => {
                let Some(value) = iter.next() else {
                    return usage_error();
                };
                if !STAGE_LIST.is_match(value) {
                    ctx.die("Invalid --stage value; use comma-separated stage names.");
                }
                for stage in value.split(',') {
                    if !edition.stages.contains(&stage) {
                        ctx.die(&format!("Unknown stage: {stage}"));
                    }
                    selected.push(stage.to_owned());
                }
            }
            "--timezone" => {
                let Some(value) = iter.next() else {
                    return usage_error();
                };
                timezone.clone_from(value);
                if !TIMEZONE.is_match(&timezone) {
                    ctx.die("Invalid timezone name.");
                }
            }
            "--help" | "-h" => {
                print!("{}", edition.usage);
                return 0;
            }
            _ => return usage_error(),
        }
    }
    if ctx.home().is_empty() {
        eprintln!("HOME is not set.");
        return 1;
    }
    if ctx.repo.is_empty() {
        eprintln!(
            "BLOCKED: run oaos install {0} from the open-agent-os repository (or set OAOS_REPO_ROOT); it needs editions/{0}, harness/templates and bootstrap/.",
            edition.name
        );
        return 3;
    }
    let dry_run = ctx.dry_run.get();
    ctx.set_var("OAOS_STATE_EDITION", edition.name);
    ctx.set_var("OAOS_STAGES", &edition.stages.join(" "));
    if std::env::var_os("OAOS_DRY_RUN").is_some() {
        // The Shell assigns OAOS_DRY_RUN itself; an exported value reaches children as that.
        ctx.set_var("OAOS_DRY_RUN", if dry_run { "1" } else { "0" });
    }
    if dry_run {
        ctx.set_var("OAOS_NO_LOG_FILE", "1");
    }
    lane::hermes_path(&ctx, false);
    match lane::detect(&ctx) {
        Ok(lane) => ctx.set_lane(lane),
        Err(why) => {
            eprintln!("{why}");
            return 3;
        }
    }
    if edition.name == "project" {
        // Project is an Ubuntu LTS server edition: no macOS or Windows lane.
        if !ctx.is(Lane::Linux) {
            eprintln!("BLOCKED: the Project edition runs on an Ubuntu LTS server only.");
            return 3;
        }
    } else {
        ctx.normalize_home();
        if !ctx.is(Lane::Linux) && !dry_run && lane::python(&ctx).is_err() {
            return 3;
        }
    }
    if show_status {
        if !ctx.state_valid() {
            eprintln!("Install state file is invalid JSON: {}", ctx.state_file());
            return 1;
        }
        show_table(&ctx);
        return 0;
    }
    if repo_owner_check(&ctx) != 0 {
        return 3;
    }
    if !dry_run && !ctx.state_valid() {
        let file = ctx.state_file();
        let epoch = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |d| d.as_secs());
        let corrupt = format!("{file}.corrupt-{epoch}");
        if ctx.exists(&corrupt) {
            ctx.die("Corrupt state backup already exists; retry later.");
        }
        if ctx.rename(&file, &corrupt).is_err() {
            ctx.die("Failed to preserve corrupt state file.");
        }
        ctx.warn(&format!(
            "Invalid state file preserved at {corrupt}; starting fresh."
        ));
    }
    ctx.info(edition.started);
    lane::check_os(&ctx);

    let opts = stages::Opts { yes, timezone };
    let mut result = 0;
    let mut note = |code: i32| {
        if severity(code) > severity(result) {
            result = code;
        }
    };
    for stage in edition.stages {
        if !selected.is_empty() && !selected.iter().any(|s| s == stage) {
            continue;
        }
        if *stage == "verify" && skip_verify {
            ctx.info("Skipping verify by request.");
            continue;
        }
        if *stage != "verify" && !recheck && ctx.stage_done(stage) {
            ctx.info(&format!("Skipping {stage} (done)."));
            continue;
        }
        if dry_run {
            ctx.info(&format!(
                "Would run {stage} (current: {}).",
                ctx.stage_status(stage)
            ));
            continue;
        }
        ctx.info(&format!("Running {stage}."));
        let code = (edition.run_stage)(&ctx, &opts, stage);
        if *stage == "verify" {
            let outcome = verify_outcome(code);
            ctx.stage_mark("verify", outcome.status, outcome.detail);
            if outcome.code == 0 {
                ctx.info(outcome.message);
            } else {
                ctx.warn(outcome.message);
            }
            let code = outcome.code;
            note(code);
            continue;
        }
        match (code, edition.skip_detail) {
            (0, _) => {
                ctx.stage_mark(stage, "done", "Completed");
                ctx.info(&format!("{stage} done."));
            }
            (4, Some(detail)) => {
                ctx.stage_mark(stage, "SKIP", detail);
                ctx.info(&format!("{stage} SKIP (not selected)."));
            }
            (3, _) => {
                ctx.stage_mark(
                    stage,
                    "blocked",
                    "Needs a gate, prerequisite, or permission",
                );
                ctx.warn(&format!("{stage} blocked."));
                note(3);
            }
            _ => {
                ctx.stage_mark(stage, "failed", "Command failed; review the install log");
                ctx.warn(&format!("{stage} failed."));
                note(1);
            }
        }
    }
    show_table(&ctx);
    result
}

/// How the verify stage records a verifier exit code (C-87).
#[derive(Debug, PartialEq, Eq)]
struct VerifyOutcome {
    code: i32,
    status: &'static str,
    detail: &'static str,
    message: &'static str,
}

/// C-87: 0 → verified, 2 → applied (MANUAL pending), 3 → blocked, anything else → failed (1).
fn verify_outcome(code: i32) -> VerifyOutcome {
    let (code, status, detail, message) = match code {
        0 => (
            0,
            "verified",
            "All automated checks PASS",
            "verify: all checks PASS.",
        ),
        2 => (
            2,
            "applied",
            "No FAIL; MANUAL checks pending human evidence",
            "verify: no FAIL, but MANUAL checks are pending (exit 2).",
        ),
        3 => (3, "blocked", "Verifier could not run", "verify blocked."),
        _ => (
            1,
            "failed",
            "One or more checks FAIL",
            "verify: one or more checks FAIL.",
        ),
    };
    VerifyOutcome {
        code,
        status,
        detail,
        message,
    }
}

const OFFICIAL_REPO: &str = "openit-ai/open-agent-os";

/// `oaos_repo_owner_check`: 0 official origin (or `OAOS_ALLOW_FORK=1`), 3 otherwise.
fn repo_owner_check(ctx: &Ctx) -> i32 {
    let origin = match ctx.var("OAOS_TEST_ORIGIN") {
        Some(origin) if ctx.var_is("OAOS_TEST_MODE", "1") => origin,
        _ if ctx.have("git") => ctx
            .cmd("git")
            .args(["-C", ctx.repo.as_str(), "remote", "get-url", "origin"])
            .capture()
            .err_null()
            .run()
            .text(),
        _ => String::new(),
    };
    if official(&origin) {
        return 0;
    }
    if ctx.var_is("OAOS_ALLOW_FORK", "1") {
        ctx.warn(&format!("Repository origin is not github.com/{OFFICIAL_REPO}; continuing because OAOS_ALLOW_FORK=1."));
        return 0;
    }
    ctx.warn(&format!("Repository origin could not be confirmed as github.com/{OFFICIAL_REPO}. Clone the official repository, or set OAOS_ALLOW_FORK=1 to run a fork you have reviewed."));
    3
}

fn official(origin: &str) -> bool {
    let path = origin.strip_suffix('/').unwrap_or(origin);
    let path = path.strip_suffix(".git").unwrap_or(path);
    [
        "https://github.com/",
        "git@github.com:",
        "ssh://git@github.com/",
    ]
    .iter()
    .find_map(|prefix| path.strip_prefix(prefix))
    .is_some_and(|p| p == OFFICIAL_REPO)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn origin_forms() {
        assert!(official("https://github.com/openit-ai/open-agent-os.git"));
        assert!(official("git@github.com:openit-ai/open-agent-os.git"));
        assert!(official("ssh://git@github.com/openit-ai/open-agent-os/"));
        assert!(!official("https://github.com/someone/open-agent-os.git"));
        assert!(!official("https://example.com/openit-ai/open-agent-os"));
        assert!(!official(""));
    }

    #[test]
    fn verify_stage_mapping() {
        let pick = |c: i32| {
            let o = verify_outcome(c);
            (o.code, o.status)
        };
        assert_eq!(pick(0), (0, "verified"));
        assert_eq!(pick(2), (2, "applied"));
        assert_eq!(pick(3), (3, "blocked"));
        for other in [1, 4, 124, 127, -1] {
            assert_eq!(pick(other), (1, "failed"));
        }
        assert_eq!(
            verify_outcome(2).message,
            "verify: no FAIL, but MANUAL checks are pending (exit 2)."
        );
    }

    #[test]
    fn severity_order() {
        let worst = |codes: &[i32]| {
            codes
                .iter()
                .fold(0, |r, &c| if severity(c) > severity(r) { c } else { r })
        };
        assert_eq!(worst(&[0, 2, 3]), 3);
        assert_eq!(worst(&[2, 1, 3]), 1);
        assert_eq!(worst(&[0, 2]), 2);
        assert_eq!(worst(&[0, 0]), 0);
    }
}
