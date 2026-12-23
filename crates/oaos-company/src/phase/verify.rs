// SPDX-License-Identifier: BUSL-1.1
// Company edition: see LICENSE-COMPANY at the repository root.
//! `bootstrap/verify/company-verify.sh` and `editions/company/verify/*.sh`: the same rows,
//! summaries, exit codes (0 pass · 1 fail · 2 MANUAL · 3 BLOCKED), checkpoints and evidence
//! JSON (docs/spec/company-stages.md §5, §6).

use std::sync::LazyLock;

use regex::Regex;

use super::common::{self, Readback, Tally, maint_query, sql, sql_value};
use super::ctx::{self, BLOCKED, Ctx, FAILED, Res, Stop};
use super::stages::{self, RTO_LIMIT};
use super::{evidence, install};

pub const USAGE: &str = "Usage: bash bootstrap/verify/company-verify.sh --phase cNN --read-back
C01 through C20 read-back implemented. Exit: 0 = passed; 1 = failed; 2 = MANUAL (waiting for a person:
safe reboot, real administrator login, external round-trip, handover evidence); 3 = BLOCKED (prerequisite gate).
";

fn re(pattern: &str) -> Regex {
    Regex::new(pattern).unwrap_or_else(|_| unreachable!())
}
static PHASE: LazyLock<Regex> = LazyLock::new(|| re(r"^c(0[1-9]|1[0-9]|20)$"));

/// `oaos-company verify --phase cNN --read-back`
pub fn main(ctx: &Ctx, args: &[String]) -> i32 {
    let mut phase = String::new();
    let mut read_back = false;
    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "--phase" => {
                let Some(value) = args.get(i + 1) else {
                    ctx.err(USAGE);
                    return 1;
                };
                if !(phase.is_empty() && PHASE.is_match(value)) {
                    ctx.err(USAGE);
                    return 1;
                }
                phase.clone_from(value);
                i += 2;
            }
            "--read-back" => {
                read_back = true;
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
    if phase.is_empty() || !read_back {
        ctx.err(USAGE);
        return 1;
    }
    if ctx.home().is_empty() {
        ctx.err("HOME is required.\n");
        return 1;
    }
    install::export_company(ctx);
    if !ctx.state_valid() {
        let _ = ctx.die("Company state file is invalid JSON.");
        return 1;
    }
    let started = ctx.utc_iso();
    ctx.begin_capture();
    let code = ctx.subshell(|| ctx::code_of(&run_phase(ctx, &phase)));
    let output = ctx.end_capture();
    ctx.out_bytes(&output);
    let finished = ctx.utc_iso();
    let text = String::from_utf8_lossy(&output).into_owned();
    match evidence::write_from_env(&phase, code, &started, &finished, &text) {
        Some(path) => ctx.info(&format!("Evidence: {path}")),
        None => ctx.warn("Read-back evidence JSON could not be written."),
    }
    code
}

/// `company_verify_phase`
fn run_phase(ctx: &Ctx, phase: &str) -> Res {
    match phase {
        "c01" => c01(ctx),
        "c02" => c02(ctx),
        "c03" => c03(ctx),
        "c04" => c04(ctx),
        "c05" => c05(ctx),
        "c06" => c06(ctx),
        "c07" => c07(ctx),
        "c08" => c08(ctx),
        "c09" => c09(ctx),
        "c10" => c10(ctx),
        "c11" | "c12" | "c13" | "c14" => {
            adapters(ctx, stages::adapter_provider(phase).unwrap_or(""), phase)
        }
        "c15" => c15(ctx),
        "c16" => c16(ctx),
        "c17" => c17(ctx),
        "c18" => c18(ctx),
        "c19" => c19(ctx),
        "c20" => c20(ctx),
        _ => Err(FAILED),
    }
}

fn blocked(ctx: &Ctx, message: &str) -> Stop {
    ctx.warn(message);
    BLOCKED
}
fn summary(ctx: &Ctx, pass: u32, fail: u32, manual: u32, skip: u32) {
    ctx.out(&format!(
        "Summary: PASS={pass} FAIL={fail} MANUAL={manual} SKIP={skip}\n"
    ));
}
/// One FAIL row of WIDTH and `Summary: PASS=pass FAIL=1`, then 1.
fn fail_row(ctx: &Ctx, width: usize, label: &str, pass: u32) -> Stop {
    ctx.out(&format!("{label:<width$} FAIL\n"));
    summary(ctx, pass, 1, 0, 0);
    FAILED
}
fn rows(ctx: &Ctx, width: usize, labels: &[&str]) {
    for label in labels {
        ctx.out(&format!("{label:<width$} PASS\n"));
    }
}
fn applied(ctx: &Ctx, stage: &str, skip_ok: bool) -> bool {
    let status = ctx.stage_status(stage);
    status == "applied" || status == "verified" || (skip_ok && status == "SKIP")
}
fn all_verified(ctx: &Ctx, stages: &[&str]) -> bool {
    stages.iter().all(|s| ctx.stage_status(s) == "verified")
}
fn psql_ok(ctx: &Ctx, args: &[&str]) -> bool {
    ctx.cmd("psql")
        .args(args.iter().copied())
        .quiet()
        .run()
        .ok()
}
fn readback_ok(ctx: &Ctx, file: &str, vars: &[String]) -> bool {
    ctx.cmd("psql")
        .args(["-X", "-q", "-v", "ON_ERROR_STOP=1"])
        .args(vars.iter().cloned())
        .arg("-f")
        .arg(ctx.path(&format!("editions/company/readback/{file}")))
        .quiet()
        .run()
        .ok()
}

/// Messages of the shared DB read-back prefix.
struct Prefix<'a> {
    loopback: &'a str,
    psql: &'a str,
    role_check: &'a str,
    bypass: &'a str,
    pending: &'a str,
    invalid: &'a str,
}

impl Prefix<'_> {
    fn phase(name: &str) -> Prefix<'static> {
        let leak = |s: String| -> &'static str { Box::leak(s.into_boxed_str()) };
        Prefix {
            loopback: leak(format!("{name} read-back requires loopback PostgreSQL.")),
            psql: leak(format!("psql is required for {name} read-back.")),
            role_check: leak(format!("{name} database role check failed.")),
            bypass: leak(format!("{name} read-back needs a non-BYPASSRLS role.")),
            pending: leak(format!("{name} migration is pending.")),
            invalid: leak(format!(
                "{name} migration checksum or version read-back failed."
            )),
        }
    }
}

fn settings(ctx: &Ctx) -> Res {
    if !common::load_settings(ctx) {
        return Err(blocked(ctx, "C02 E deployment settings are invalid."));
    }
    Ok(())
}

/// Loopback, exports, psql, connection, RLS-safe role and `migrate.sh --check --through N`.
/// `extra` runs after the loopback check (C10's HTTPS origin, C18's curl).
fn db_prefix(ctx: &Ctx, p: &Prefix, through: u32, extra: impl FnOnce() -> Res) -> Res {
    let host = ctx.get("PGHOST");
    if !(host == "127.0.0.1" || host == "localhost") {
        return Err(blocked(ctx, p.loopback));
    }
    extra()?;
    ctx.export("PGHOSTADDR", "127.0.0.1");
    ctx.export("PGCONNECT_TIMEOUT", &ctx.get_or("PGCONNECT_TIMEOUT", "5"));
    if !ctx.have("psql") {
        return Err(blocked(ctx, p.psql));
    }
    if !psql_ok(
        ctx,
        &[
            "-X",
            "-q",
            "-A",
            "-t",
            "-v",
            "ON_ERROR_STOP=1",
            "-c",
            "SELECT 1",
        ],
    ) {
        return Err(blocked(ctx, "E database connection failed."));
    }
    let Some(role) = common::role_safe(ctx) else {
        return Err(blocked(ctx, p.role_check));
    };
    if role != "t" {
        return Err(blocked(ctx, p.bypass));
    }
    match common::migrate_check(ctx, through) {
        0 => Ok(()),
        3 => Err(blocked(ctx, p.pending)),
        _ => {
            ctx.warn(p.invalid);
            Err(FAILED)
        }
    }
}

// --- C01 -----------------------------------------------------------------------------------

fn query(ctx: &Ctx, sql: &str) -> Option<String> {
    let done = ctx
        .cmd("psql")
        .args(["-X", "-q", "-A", "-t", "-v", "ON_ERROR_STOP=1", "-c", sql])
        .capture()
        .err_null()
        .run();
    done.ok().then(|| done.text())
}

fn c01_header(ctx: &Ctx) {
    ctx.out(&format!(
        "{:<3} {:<24} {:<7} {}\n",
        "#", "CHECK", "RESULT", "EVIDENCE"
    ));
}
fn c01_row(ctx: &Ctx, n: &str, label: &str, status: &str, evidence: &str) {
    ctx.out(&format!("{n:<3} {label:<24} {status:<7} {evidence}\n"));
}

const C01_CATALOG: &str = "SELECT (SELECT count(*) FROM pg_class c JOIN pg_namespace n ON n.oid=c.relnamespace WHERE n.nspname='company' AND c.relkind='r' AND c.relname IN ('schema_migrations','organizations','members','external_accounts','assistants','secrets','policies','approvals','audit_events','documents','chunks')) || ':' || (SELECT count(*) FROM pg_trigger t JOIN pg_class c ON c.oid=t.tgrelid JOIN pg_namespace n ON n.oid=c.relnamespace WHERE n.nspname='company' AND t.tgname IN ('assistants_owner_immutable','secrets_owner_immutable','documents_owner_immutable') AND NOT t.tgisinternal) || ':' || (SELECT count(*) FROM pg_class c JOIN pg_namespace n ON n.oid=c.relnamespace WHERE n.nspname='company' AND c.relname IN ('members_live_project_user','external_accounts_live_subject','assistants_live_owner','secrets_active_organization','secrets_active_personal'))";

fn c01(ctx: &Ctx) -> Res {
    if !applied(ctx, "c01", false) {
        return Err(blocked(ctx, "c01 has not been applied."));
    }
    if ctx.get("PGDATABASE").is_empty() || !ctx.have("psql") {
        return Err(blocked(ctx, "PGDATABASE and psql are required."));
    }
    ctx.export("PGCONNECT_TIMEOUT", &ctx.get_or("PGCONNECT_TIMEOUT", "5"));
    if query(ctx, "SELECT 1").is_none() {
        return Err(blocked(ctx, "Company database connection failed."));
    }
    let role = query(
        ctx,
        "SELECT NOT (rolsuper OR rolbypassrls) FROM pg_roles WHERE rolname = current_user",
    )
    .unwrap_or_default();
    if role != "t" {
        return Err(blocked(
            ctx,
            "Read-back needs a non-BYPASSRLS database role.",
        ));
    }
    let result = common::migrate_check(ctx, 1);
    if result != 0 {
        if result == 3 {
            return Err(blocked(ctx, "Migration version is pending."));
        }
        c01_header(ctx);
        c01_row(
            ctx,
            "1",
            "Migration checksum",
            "FAIL",
            "Recorded checksum differs or read-back failed",
        );
        summary(ctx, 0, 1, 0, 0);
        return Err(FAILED);
    }
    let Some(version) = query(ctx, "SELECT MAX(version) FROM company.schema_migrations") else {
        return Err(ctx.die("Cannot read schema version."));
    };
    if !version.parse::<u64>().is_ok_and(|v| v >= 1) || !version.bytes().all(|b| b.is_ascii_digit())
    {
        return Err(ctx.die("C01 schema version is absent."));
    }
    let Some(catalog) = query(ctx, C01_CATALOG) else {
        return Err(ctx.die("Cannot inspect schema catalog."));
    };
    if catalog != "11:3:5" {
        c01_header(ctx);
        c01_row(
            ctx,
            "1",
            "Schema catalog",
            "FAIL",
            "Expected 11 tables, 3 owner triggers, 5 partial indexes",
        );
        summary(ctx, 0, 1, 0, 0);
        return Err(FAILED);
    }
    let mut rb = Readback::run(
        ctx,
        &ctx.path("editions/company/readback/c01-readback.sql"),
        &[],
    );
    let boundary = query(
        ctx,
        "SELECT to_regprocedure('company.session_is_org_admin(uuid)') IS NOT NULL",
    )
    .unwrap_or_default();
    let mut lifecycle = "Admin and mapping binding protected; departure revoked mapping".to_owned();
    if boundary == "t" {
        lifecycle.push_str("; member self/cross-member/cross-org writes rejected (019)");
        if !rb.passed("member_write_boundary") {
            rb.names = rb.names.replace("member_lifecycle", "");
        }
    }
    c01_header(ctx);
    c01_row(
        ctx,
        "1",
        "Migration checksum",
        "PASS",
        &format!("Version {version} matches SQL SHA-256"),
    );
    c01_row(
        ctx,
        "2",
        "Schema catalog",
        "PASS",
        "11 tables, 3 owner triggers, 5 partial indexes",
    );
    let mut t = Tally { pass: 2, fail: 0 };
    t.line(
        ctx,
        &rb,
        "3",
        "Organization isolation",
        "organization_isolation",
        "Cross-organization rows hidden",
    );
    t.line(
        ctx,
        &rb,
        "4",
        "Owner isolation",
        "owner_isolation",
        "Foreign assistant, secret, document and chunk hidden",
    );
    t.line(
        ctx,
        &rb,
        "5",
        "Constraint rejection",
        "constraint_rejection",
        "FK, UNIQUE, CHECK and three owner triggers rejected writes",
    );
    t.line(
        ctx,
        &rb,
        "6",
        "Member lifecycle",
        "member_lifecycle",
        &lifecycle,
    );
    t.line(
        ctx,
        &rb,
        "7",
        "Fixture cleanup",
        "rolled_back",
        "Transaction rolled back",
    );
    summary(ctx, t.pass, t.fail, 0, 0);
    if t.fail != 0 {
        return Err(FAILED);
    }
    ctx.stage_mark(
        "c01",
        "verified",
        "C01 DB read-back passed; fixture transaction rolled back",
    )
}

// --- C02 -----------------------------------------------------------------------------------

static LOOPBACK_8765: LazyLock<Regex> =
    LazyLock::new(|| re(r"(^|[[:space:]])127\.0\.0\.1:8765[[:space:]]"));
static PUBLIC_8765: LazyLock<Regex> =
    LazyLock::new(|| re(r"(^|[[:space:]])(0\.0\.0\.0|\*|\[::\]|::):8765[[:space:]]"));

fn c02_backup_job(ctx: &Ctx) -> bool {
    let dir = ctx.get_or("OAOS_COMPANY_BACKUP_DIR", "/nonexistent");
    let key_dir = ctx.get_or("OAOS_COMPANY_KEY_BACKUP_DIR", "/nonexistent");
    let started = ctx.utc_stamp();
    if !ctx
        .cmd("systemctl")
        .args(["--user", "start", "oaos-company-backup.service"])
        .quiet()
        .run()
        .ok()
    {
        return false;
    }
    let result = ctx
        .cmd("systemctl")
        .args([
            "--user",
            "show",
            "oaos-company-backup.service",
            "-p",
            "Result",
            "--value",
        ])
        .capture()
        .err_null()
        .run()
        .text();
    if result != "success" {
        return false;
    }
    let last = format!("{dir}/last-success");
    if !ctx::non_empty(&last) {
        return false;
    }
    let stamp = ctx::read_text(&last).unwrap_or_default();
    let stamp = stamp.trim_end_matches('\n');
    if !re(r"^[0-9]{8}T[0-9]{6}Z$").is_match(stamp) || stamp < started.as_str() {
        return false;
    }
    let latest = format!("{dir}/company-{stamp}.dump");
    if !(ctx::non_empty(&latest)
        && ctx
            .cmd("pg_restore")
            .args(["--list", &latest])
            .quiet()
            .run()
            .ok())
    {
        return false;
    }
    if !(ctx::mode(&dir) == Some(0o700) && ctx::mode(&key_dir) == Some(0o700)) {
        return false;
    }
    for d in [&dir, &key_dir] {
        let Ok(entries) = std::fs::read_dir(d) else {
            continue;
        };
        for entry in entries.flatten() {
            if let Ok(meta) = std::fs::symlink_metadata(entry.path()) {
                use std::os::unix::fs::MetadataExt as _;
                if meta.is_file() && meta.mode() & 0o7777 != 0o600 {
                    return false;
                }
            }
        }
    }
    true
}

fn ss(ctx: &Ctx) -> Option<String> {
    let done = ctx.cmd("ss").arg("-ltn").capture().err_null().run();
    done.ok().then(|| done.text())
}

fn c02_https(ctx: &Ctx) -> bool {
    let origin = ctx.get("OAOS_COMPANY_HTTPS_ORIGIN");
    if !common::https_origin(&origin) {
        return false;
    }
    let host = origin.trim_start_matches("https://").to_owned();
    let body = ctx
        .cmd("curl")
        .args([
            "--silent",
            "--show-error",
            "--noproxy",
            "*",
            "--max-time",
            "8",
            "--resolve",
        ])
        .arg(format!("{host}:443:127.0.0.1"))
        .arg(format!("{origin}/company/health"))
        .capture()
        .err_null()
        .run();
    body.ok() && stages::strip_crlf(&body.text()) == "ok"
}

fn c02_rebooted(ctx: &Ctx) -> bool {
    let initial = format!("{}/.config/oaos-company/initial-boot-id", ctx.home());
    if !ctx::readable(&initial) {
        return false;
    }
    let before = ctx::read_text(&initial).unwrap_or_default();
    let now = ctx::read_text("/proc/sys/kernel/random/boot_id").unwrap_or_default();
    let before = before.trim_end_matches('\n');
    let now = now.trim_end_matches('\n');
    !before.is_empty() && !now.is_empty() && before != now
}

fn c02_idempotent(ctx: &Ctx) -> bool {
    let home = ctx.home();
    let files = [
        ctx.get("OAOS_COMPANY_NGINX_VHOST"),
        format!("{home}/.config/oaos-company/.env"),
        format!("{home}/.config/oaos-company/deployment.conf"),
        format!("{home}/.config/systemd/user/oaos-company.service"),
        format!("{home}/.config/systemd/user/oaos-company-backup.service"),
        format!("{home}/.config/systemd/user/oaos-company-backup.timer"),
    ];
    let hashes = |files: &[String]| -> Option<Vec<String>> {
        files.iter().map(|f| ctx::sha256_file(f)).collect()
    };
    let Some(before) = hashes(&files) else {
        return false;
    };
    let code = ctx
        .subshell(|| ctx.quietly(|| install::run(ctx, &["--stage".to_owned(), "c02".to_owned()])));
    if code != 0 {
        return false;
    }
    hashes(&files).is_some_and(|after| after == before)
}

fn c02(ctx: &Ctx) -> Res {
    if !applied(ctx, "c02", false) {
        return Err(blocked(ctx, "C02 has not been applied."));
    }
    if !common::load_settings(ctx) {
        return Err(blocked(
            ctx,
            "C02 deployment settings are missing or invalid.",
        ));
    }
    let tools = [
        "systemctl",
        "loginctl",
        "ss",
        "curl",
        "sha256sum",
        "pg_restore",
    ];
    if !tools.iter().all(|t| ctx.have(t)) {
        return Err(blocked(ctx, "C02 read-back commands unavailable."));
    }
    ctx.out(&format!("{:<27} {}\n", "CHECK", "RESULT"));
    let mut t = Tally::default();
    let user = ctx.user();
    t.row(
        ctx,
        27,
        "Service enabled/active",
        common::user_unit_ready(ctx, "oaos-company.service"),
    );
    t.row(
        ctx,
        27,
        "Backup timer enabled/active",
        common::user_unit_ready(ctx, "oaos-company-backup.timer"),
    );
    t.row(
        ctx,
        27,
        "Backup unit hardening",
        common::backup_hardened(ctx),
    );
    t.row(ctx, 27, "Backup service run", c02_backup_job(ctx));
    let linger = ctx
        .cmd("loginctl")
        .args(["show-user", &user, "-p", "Linger", "--value"])
        .capture()
        .err_null()
        .run()
        .text()
        == "yes";
    t.row(ctx, 27, "Linger enabled", linger);
    let loopback = ss(ctx).is_some_and(|text| {
        text.split('\n').any(|l| LOOPBACK_8765.is_match(l))
            && !text.split('\n').any(|l| PUBLIC_8765.is_match(l))
    });
    t.row(ctx, 27, "Loopback port 8765", loopback);
    let private = ss(ctx).is_some_and(|text| !common::public_listener(&text));
    t.row(ctx, 27, "DB/Redis/Company private", private);
    t.row(ctx, 27, "HTTPS Company health", c02_https(ctx));
    t.row(ctx, 27, "Environment permissions", common::env_mode_ok(ctx));
    let origin = ctx.get("OAOS_COMPANY_HTTPS_ORIGIN");
    let host = origin
        .strip_prefix("https://")
        .unwrap_or(&origin)
        .to_owned();
    let cert = ctx
        .cmd("openssl")
        .args(["x509", "-checkend", "2592000", "-noout", "-in"])
        .arg(format!("/etc/letsencrypt/live/{host}/fullchain.pem"))
        .root()
        .run()
        .ok();
    t.row(ctx, 27, "TLS expiry (30 days)", cert);
    t.row(ctx, 27, "TLS renewal timer", common::certbot_timer_ok(ctx));
    t.row(ctx, 27, "Installer rerun stable", c02_idempotent(ctx));
    if t.fail > 0 {
        summary(ctx, t.pass, t.fail, 1, 0);
        return Err(FAILED);
    }
    if !c02_rebooted(ctx) {
        ctx.out(&format!("{:<27} MANUAL\n", "Safe reboot and recovery"));
        summary(ctx, t.pass, 0, 1, 0);
        return Err(Stop::Code(2));
    }
    t.row(
        ctx,
        27,
        "Post-reboot service",
        common::user_unit_ready(ctx, "oaos-company.service"),
    );
    t.row(ctx, 27, "Post-reboot HTTPS", c02_https(ctx));
    if t.fail > 0 {
        summary(ctx, t.pass, t.fail, 0, 0);
        return Err(FAILED);
    }
    summary(ctx, t.pass, 0, 0, 0);
    ctx.stage_mark(
        "c02",
        "verified",
        "E C02 read-back passed after reboot; installer rerun stable",
    )
}

// --- C03-C08 -------------------------------------------------------------------------------

/// The common shape of the C03-C08 read-backs.
struct Simple<'a> {
    phase: &'a str,
    deps: &'a [&'a str],
    deps_message: &'a str,
    through: u32,
    boundary: bool,
    readback: &'a str,
    readback_label: &'a str,
    rows: &'a [&'a str],
    detail: &'a str,
}

fn simple(ctx: &Ctx, s: &Simple) -> Res {
    let name = s.phase.to_uppercase();
    if !all_verified(ctx, s.deps) {
        return Err(blocked(ctx, s.deps_message));
    }
    if !applied(ctx, s.phase, false) {
        return Err(blocked(ctx, &format!("{name} has not been applied.")));
    }
    settings(ctx)?;
    db_prefix(ctx, &Prefix::phase(&name), s.through, || Ok(()))?;
    if s.boundary && !common::runtime_boundary(ctx) {
        return Err(fail_row(ctx, 28, "Runtime role boundary", 0));
    }
    if !readback_ok(ctx, s.readback, &[]) {
        return Err(fail_row(ctx, 28, s.readback_label, 0));
    }
    rows(ctx, 28, s.rows);
    let count = u32::try_from(s.rows.len()).unwrap_or(0);
    summary(ctx, count, 0, 0, 0);
    ctx.stage_mark(s.phase, "verified", s.detail)
}

fn c03(ctx: &Ctx) -> Res {
    simple(
        ctx,
        &Simple {
            phase: "c03",
            deps: &["c01", "c02"],
            deps_message: "C03 read-back needs C01 and C02 verified on E.",
            through: 2,
            boundary: true,
            readback: "c03-readback.sql",
            readback_label: "Mapping response queries",
            rows: &[
                "Migration SHA-256/version 2",
                "Runtime role boundary",
                "Admin and member lookup",
                "External lookup and duplicate",
                "Unknown, suspended, departed",
                "Tenant isolation and rollback",
            ],
            detail: "C03 E SQL mapping responses passed; fixture rolled back",
        },
    )
}
fn c04(ctx: &Ctx) -> Res {
    simple(
        ctx,
        &Simple {
            phase: "c04",
            deps: &["c01", "c02", "c03"],
            deps_message: "C04 read-back needs C01, C02 and C03 verified on E.",
            through: 3,
            boundary: false,
            readback: "c04-readback.sql",
            readback_label: "Assistant response queries",
            rows: &[
                "Migration SHA-256/version 3",
                "Two assistant namespaces",
                "Knowledge/output isolation",
                "Revocation and inactive owner",
                "Tenant isolation and rollback",
            ],
            detail: "C04 E assistant SQL responses passed; fixture rolled back",
        },
    )
}
fn c05(ctx: &Ctx) -> Res {
    if !all_verified(ctx, &["c01", "c02", "c03", "c04"]) {
        return Err(blocked(
            ctx,
            "C05 read-back needs C01, C02, C03 and C04 verified on E.",
        ));
    }
    if !applied(ctx, "c05", false) {
        return Err(blocked(ctx, "C05 has not been applied."));
    }
    settings(ctx)?;
    let env = common::env_file(ctx);
    if !common::vault(ctx, &["check-key", &env]).run().ok() {
        return Err(BLOCKED);
    }
    db_prefix(ctx, &Prefix::phase("C05"), 4, || Ok(()))?;
    if !readback_ok(ctx, "c05-readback.sql", &[]) {
        return Err(fail_row(ctx, 28, "Credential response queries", 0));
    }
    if !common::vault(ctx, &["check-usage", &env])
        .quiet()
        .run()
        .ok()
    {
        return Err(fail_row(ctx, 28, "Key versions in use", 0));
    }
    rows(
        ctx,
        28,
        &[
            "Migration SHA-256/version 4",
            "Restricted AES-GCM key",
            "Owner envelope and use",
            "Other owner denied",
            "Rotation and old generation",
            "Key versions in use",
            "Revocation and audit history",
            "Tenant isolation and rollback",
        ],
    );
    summary(ctx, 8, 0, 0, 0);
    ctx.stage_mark(
        "c05",
        "verified",
        "C05 E personal credential SQL responses passed; fixture rolled back",
    )
}
fn c06(ctx: &Ctx) -> Res {
    simple(
        ctx,
        &Simple {
            phase: "c06",
            deps: &["c01", "c02", "c03", "c04", "c05"],
            deps_message: "C06 read-back needs C01, C02, C03, C04 and C05 verified on E.",
            through: 6,
            boundary: false,
            readback: "c06-readback.sql",
            readback_label: "Identity binding queries",
            rows: &[
                "Migration SHA-256/version 6",
                "Owner identity binding",
                "Provider mismatch denied",
                "Cross-owner binding denied",
                "Credential revocation blocks",
                "Assistant revocation and audit",
                "Tenant isolation and rollback",
            ],
            detail: "C06 E identity isolation SQL responses passed; fixture rolled back",
        },
    )
}
fn c07(ctx: &Ctx) -> Res {
    simple(
        ctx,
        &Simple {
            phase: "c07",
            deps: &["c01", "c02", "c03", "c04", "c05", "c06"],
            deps_message: "C07 read-back needs C01, C02, C03, C04, C05 and C06 verified on E.",
            through: 8,
            boundary: true,
            readback: "c07-readback.sql",
            readback_label: "Policy and approval queries",
            rows: &[
                "Migration SHA-256/8 + 013-015",
                "Runtime role boundary",
                "Default deny and explicit allow",
                "Non-admin and self-approval denied",
                "Binding, expiry and single-use reuse",
                "Policy version invalidation",
                "Forged/long request rejected",
                "Policy change approval/audit",
                "Admin/member audit boundary",
                "Sensitive metadata and tenant isolation",
            ],
            detail: "C07 E policy, JIT approval and audit SQL responses passed; fixture rolled back",
        },
    )
}
fn c08(ctx: &Ctx) -> Res {
    simple(
        ctx,
        &Simple {
            phase: "c08",
            deps: &["c01", "c02", "c03", "c04", "c05", "c06"],
            deps_message: "C08 read-back needs C01, C02, C03, C04, C05 and C06 verified on E.",
            through: 9,
            boundary: false,
            readback: "c08-readback.sql",
            readback_label: "ACL search queries",
            rows: &[
                "Migration SHA-256/version 9",
                "Personal owner isolation",
                "Shared ACL grant",
                "Ungranted member denial",
                "ACL change propagation",
                "ACL invalidation and expiry",
                "Deletion blocks and removes chunks",
                "Admin-only indexing and tenant isolation",
                "Audit without content",
                "Assistant revocation blocks personal index",
                "Revoked owner denied and fixture rollback",
            ],
            detail: "C08 E ACL search SQL responses passed; fixture rolled back",
        },
    )
}

// --- C09, C10 ------------------------------------------------------------------------------

fn c09(ctx: &Ctx) -> Res {
    if !all_verified(ctx, &["c01", "c02", "c03", "c07"]) {
        return Err(blocked(
            ctx,
            "C09 read-back needs C01, C02, C03 and C07 verified on E.",
        ));
    }
    if !applied(ctx, "c09", false) {
        return Err(blocked(ctx, "C09 has not been applied."));
    }
    settings(ctx)?;
    db_prefix(ctx, &Prefix::phase("C09"), 10, || Ok(()))?;
    if common::unit_state(ctx, true, "is-active", "oaos-company.service") != "active" {
        return Err(fail_row(ctx, 32, "Console service active", 0));
    }
    if !ctx.have("curl") {
        return Err(blocked(
            ctx,
            "curl is required for the C09 health read-back.",
        ));
    }
    let port = ctx.get_or("OAOS_COMPANY_CONSOLE_PORT", "8765");
    if !re(r"^[0-9]{4,5}$").is_match(&port) {
        return Err(blocked(ctx, "C09 console port is invalid."));
    }
    if stages::strip_crlf(&stages::loopback_health_port(ctx, &port)) != "ok" {
        return Err(fail_row(ctx, 32, "Console health endpoint", 0));
    }
    let mut t = Tally { pass: 3, fail: 0 };
    let rb = Readback::run(
        ctx,
        &ctx.path("editions/company/readback/c09-readback.sql"),
        &[],
    );
    rows(
        ctx,
        32,
        &[
            "Migration SHA-256/version 10",
            "Console service active",
            "Console health endpoint",
        ],
    );
    t.check(ctx, &rb, 32, "Admin four-tab snapshots", &["admin_tabs"]);
    t.check(ctx, &rb, 32, "Member scope limited", &["member_scope"]);
    t.check(ctx, &rb, 32, "Secret metadata masking", &["secret_masking"]);
    t.check(
        ctx,
        &rb,
        32,
        "Session token expiry and revocation",
        &["session_lifecycle"],
    );
    t.check(
        ctx,
        &rb,
        32,
        "Tenant isolation and fixture rollback",
        &["tenant_isolation", "rolled_back"],
    );
    summary(ctx, t.pass, t.fail, 0, 0);
    if t.fail != 0 {
        return Err(FAILED);
    }
    ctx.stage_mark(
        "c09",
        "verified",
        "C09 E console tab, role, masking and service responses passed; fixture rolled back",
    )
}

fn lines_of(path: &str) -> Vec<String> {
    ctx::read_text(path)
        .unwrap_or_default()
        .split('\n')
        .map(str::to_owned)
        .collect()
}

fn c10(ctx: &Ctx) -> Res {
    if !all_verified(ctx, &["c02", "c03", "c09"]) {
        return Err(blocked(
            ctx,
            "C10 read-back needs C02, C03 and C09 verified on E.",
        ));
    }
    if !applied(ctx, "c10", false) {
        return Err(blocked(ctx, "C10 has not been applied."));
    }
    settings(ctx)?;
    db_prefix(ctx, &Prefix::phase("C10"), 11, || {
        if common::https_origin(&ctx.get("OAOS_COMPANY_HTTPS_ORIGIN")) {
            Ok(())
        } else {
            Err(blocked(
                ctx,
                "C10 read-back requires the real HTTPS origin.",
            ))
        }
    })?;
    let home = ctx.home();
    let origin = ctx.get("OAOS_COMPANY_HTTPS_ORIGIN");
    let env = format!("{home}/.config/oaos-company/.env");
    let setup_file = format!("{home}/.config/oaos-company/console.conf");
    let unit = format!("{home}/.config/systemd/user/oaos-company.service");
    if !(ctx::is_file(&env) && ctx::mode(&env) == Some(0o600)) {
        return Err(fail_row(ctx, 30, "Console EnvironmentFile", 0));
    }
    let env_lines = lines_of(&env);
    let secret = re(r"^OAOS_COMPANY_CONSOLE_SECRET=[A-Za-z0-9+/=]{40,}$");
    let origin_line = format!("OAOS_COMPANY_HTTPS_ORIGIN={origin}");
    if !(env_lines.iter().any(|l| secret.is_match(l)) && env_lines.contains(&origin_line)) {
        return Err(fail_row(ctx, 30, "Console secret and HTTPS origin", 0));
    }
    if env_lines.iter().any(|l| {
        l.starts_with("OAOS_COMPANY_COOKIE_SECURE=") || l.starts_with("OAOS_COMPANY_CONSOLE_TEST=")
    }) {
        return Err(fail_row(ctx, 30, "No test-only console switches", 0));
    }
    if !(ctx::is_file(&setup_file) && ctx::mode(&setup_file) == Some(0o600)) {
        return Err(fail_row(ctx, 30, "G10 setup link file", 0));
    }
    let setup_url = lines_of(&setup_file)
        .iter()
        .filter_map(|l| l.strip_prefix("OAOS_COMPANY_SETUP_URL=").map(str::to_owned))
        .collect::<Vec<_>>()
        .join("\n");
    let setup_url = setup_url.trim_end_matches('\n').to_owned();
    if !(setup_url == format!("{origin}/company/setup")
        && !setup_url.contains('?')
        && !setup_url.contains("token")
        && !setup_url.contains("code="))
    {
        return Err(fail_row(ctx, 30, "HTTPS G10 setup link", 0));
    }
    let app = format!("{home}/.local/lib/oaos-company");
    if !(ctx::is_file(&format!("{app}/console_app.py"))
        && ctx::is_file(&format!("{app}/project_api.py")))
    {
        return Err(fail_row(ctx, 30, "Console application files", 0));
    }
    let service_bin = format!("{app}/oaos-company");
    let unit_lines = lines_of(&unit);
    let unit_text = ctx::read_text(&unit);
    let exec_ok = if unit_lines.contains(&format!("ExecStart={service_bin} serve")) {
        ctx::executable(&service_bin)
            && ctx
                .cmd(&service_bin)
                .arg("help")
                .capture()
                .err_null()
                .run()
                .text()
                .contains("oaos-company serve")
    } else {
        unit_text.as_deref().is_some_and(|t| {
            t.contains("ExecStart=/usr/bin/python3 ") && t.contains("console_app.py")
        })
    };
    if !exec_ok {
        return Err(fail_row(ctx, 30, "Console unit ExecStart", 0));
    }
    if !common::user_unit_ready(ctx, "oaos-company.service") {
        return Err(fail_row(ctx, 30, "Console service active", 0));
    }
    if stages::strip_crlf(&stages::loopback_health(ctx)) != "ok" {
        return Err(fail_row(ctx, 30, "Console loopback health", 0));
    }
    let host = origin.trim_start_matches("https://").to_owned();
    let Some(body) = ctx::mktemp_file(ctx) else {
        return Err(Stop::Code(1));
    };
    let code = ctx
        .cmd("curl")
        .args([
            "--silent",
            "--show-error",
            "--noproxy",
            "*",
            "--max-time",
            "8",
            "--resolve",
        ])
        .arg(format!("{host}:443:127.0.0.1"))
        .args(["--output", &body, "--write-out", "%{http_code}"])
        .arg(&setup_url)
        .capture()
        .err_null()
        .run()
        .text();
    let page = ctx::read_text(&body).unwrap_or_default();
    let _ = std::fs::remove_file(&body);
    if code != "200" || !(page.contains("G10") || page.contains("Company")) {
        return Err(fail_row(ctx, 30, "HTTPS G10 setup link", 0));
    }
    let evidence = common::maint(ctx, "psql")
        .arg(format!("--host={}", common::maint_socket(ctx)))
        .arg(format!("--port={}", common::port(ctx)))
        .arg(format!("--dbname={}", ctx.get("PGDATABASE")))
        .args(["-X", "-q", "-A", "-t", "-F", "|", "-c", C10_EVIDENCE])
        .capture()
        .err_null()
        .run();
    let evidence = if evidence.ok() {
        evidence.text()
    } else {
        String::new()
    };
    let first = evidence.split('\n').next().unwrap_or("");
    let mut fields = first.splitn(3, '|');
    let complete = fields.next().unwrap_or("").to_owned();
    let login = fields.next().unwrap_or("").to_owned();
    let mapped = fields.next().unwrap_or("").to_owned();
    if !common::runtime_boundary(ctx) {
        return Err(fail_row(ctx, 30, "Definer and runtime roles", 0));
    }
    rows(
        ctx,
        30,
        &[
            "Migration SHA-256/version 11",
            "HTTPS G10 setup link",
            "Console service and loopback health",
        ],
    );
    let contract_file = format!("{home}/.config/oaos-company/g10-contract-passed");
    if complete != "t" {
        let runtime = query(ctx, "SELECT current_user").unwrap_or_default();
        let ok = re(r"^[a-z_][a-z0-9_]{0,62}$").is_match(&runtime)
            && common::maint_socket_ok(ctx)
            && common::maint(ctx, "psql")
                .arg(format!("--host={}", common::maint_socket(ctx)))
                .arg(format!("--port={}", common::port(ctx)))
                .arg(format!("--dbname={}", ctx.get("PGDATABASE")))
                .args(["-X", "-q", "-v", "ON_ERROR_STOP=1", "-v"])
                .arg(format!("runtime={runtime}"))
                .arg("-v")
                .arg(format!("owner={}", ctx.get("OAOS_COMPANY_DB_OWNER")))
                .arg("-f")
                .arg(ctx.path("editions/company/readback/c10-readback.sql"))
                .quiet()
                .run()
                .ok();
        if !ok {
            return Err(fail_row(ctx, 30, "G10 setup/login SQL contract", 3));
        }
        rows(ctx, 30, &["G10 setup/login SQL contract"]);
        if !ctx::write_private(&contract_file, &format!("{}\n", ctx.utc_iso())) {
            return Err(FAILED);
        }
        ctx.out(&format!("{:<30} MANUAL\n", "Real admin login and G10 done"));
        summary(ctx, 4, 0, 1, 0);
        ctx.stage_mark(
            "c10",
            "applied",
            "C10 G10 SQL contract passed; real administrator login over HTTPS pending",
        )?;
        ctx.info(
            "Open the HTTPS G10 link, confirm the administrator and two mappings, then rerun the read-back.",
        );
        return Err(Stop::Code(2));
    }
    if !ctx::non_empty(&contract_file) {
        return Err(fail_row(ctx, 30, "G10 SQL contract before setup", 3));
    }
    rows(ctx, 30, &["G10 SQL contract before setup"]);
    let mapped_ok = mapped.bytes().all(|b| b.is_ascii_digit())
        && !mapped.is_empty()
        && mapped.parse::<u64>().is_ok_and(|m| m >= 2);
    if login != "t" || !mapped_ok {
        return Err(fail_row(ctx, 30, "Real admin login and mappings", 4));
    }
    rows(
        ctx,
        30,
        &["Real admin login and G10 done", "Two member mappings"],
    );
    summary(ctx, 6, 0, 0, 0);
    ctx.stage_mark(
        "c10",
        "verified",
        "C10 E G10 completed with a real administrator login over the HTTPS link; SQL contract passed",
    )
}

const C10_EVIDENCE: &str = "
      SELECT EXISTS (SELECT 1 FROM company.console_setup WHERE state = 'complete'),
             EXISTS (SELECT 1 FROM company.audit_events e
                       JOIN company.members m ON m.org_id = e.org_id AND m.id = e.actor_id
                      WHERE m.role = 'admin' AND m.state = 'active'
                        AND ((e.event_type = 'console_login' AND e.action = 'authenticated')
                          OR (e.event_type = 'console_setup' AND e.action = 'admin_created'))),
             (SELECT count(*) FROM company.members WHERE role = 'member' AND state = 'active')";

// --- C11-C15 -------------------------------------------------------------------------------

fn integration_prefix() -> Prefix<'static> {
    Prefix {
        loopback: "Integration read-back requires loopback PostgreSQL.",
        psql: "psql is required for the integration read-back.",
        role_check: "Integration database role check failed.",
        bypass: "Integration read-back needs a non-BYPASSRLS role.",
        pending: "Integration migration is pending.",
        invalid: "Integration migration checksum or version read-back failed.",
    }
}

fn adapters(ctx: &Ctx, provider: &str, stage: &str) -> Res {
    let env = common::env_file(ctx);
    let required = stages::adapter_required(provider);
    if !all_verified(ctx, required) {
        return Err(blocked(
            ctx,
            &format!(
                "Integration read-back needs {} verified on E.",
                common::phase_list(required)
            ),
        ));
    }
    if !applied(ctx, stage, true) {
        return Err(blocked(
            ctx,
            &format!("Integration read-back: {stage} has not been applied."),
        ));
    }
    settings(ctx)?;
    db_prefix(ctx, &integration_prefix(), 7, || Ok(()))?;
    let Some((org, admin)) = common::admin_context(ctx) else {
        return Err(blocked(
            ctx,
            "Integration read-back needs a single organization with an active administrator.",
        ));
    };
    let mut state = stages::adapter_current_state(ctx, &org, provider);
    if state.is_empty() {
        state = "skip".into();
    }
    for (name, _) in stages::adapter_map(provider) {
        if state == "selected" && !stages::env_has_key(&env, name) {
            return Err(fail_row(ctx, 28, "Organization app secret", 0));
        }
    }
    if !common::env_file_ok(ctx) {
        return Err(fail_row(ctx, 28, "EnvironmentFile permissions", 0));
    }
    let mut t = Tally { pass: 1, fail: 0 };
    let rb = Readback::run(
        ctx,
        &ctx.path("editions/company/readback/adapters-readback.sql"),
        &["-v".to_owned(), format!("provider={provider}")],
    );
    rows(ctx, 28, &["Migration SHA-256/version 7"]);
    t.check(
        ctx,
        &rb,
        28,
        "DB contract: selection/admin",
        &["selection_admin"],
    );
    t.check(ctx, &rb, 28, "DB contract: app and scopes", &["app_scopes"]);
    t.check(
        ctx,
        &rb,
        28,
        "DB contract: owner isolation",
        &["owner_isolation"],
    );
    t.check(
        ctx,
        &rb,
        28,
        "DB contract: revocation/audit",
        &["revocation_audit", "rolled_back"],
    );
    if t.fail > 0 {
        summary(ctx, t.pass, t.fail, 0, 0);
        return Err(FAILED);
    }
    if state != "selected" {
        if !stages::adapter_keys_absent(provider, &env) {
            return Err(fail_row(ctx, 28, "SKIP has no app credential", 5));
        }
        rows(ctx, 28, &["SKIP has no app credential"]);
        ctx.out(&format!("{:<28} SKIP\n", "External round-trip"));
        summary(ctx, 6, 0, 0, 1);
        return ctx.stage_mark(
            stage,
            "SKIP",
            &format!("not_selected: {provider} has no credential, webhook or service call"),
        );
    }
    rows(ctx, 28, &["Organization app secret"]);
    let roundtrip =
        stages::adapter_roundtrip_count(ctx, &org, &admin, provider).unwrap_or_else(|| "0".into());
    if !re(r"^[1-9][0-9]*$").is_match(&roundtrip) {
        ctx.out(&format!("{:<28} MANUAL\n", "External round-trip"));
        summary(ctx, 6, 0, 1, 0);
        ctx.info(&format!(
            "Integration {provider} stays applied until a real round-trip with the organization's service is recorded."
        ));
        return Err(Stop::Code(2));
    }
    rows(ctx, 28, &["External round-trip"]);
    summary(ctx, 7, 0, 0, 0);
    ctx.stage_mark(
        stage,
        "verified",
        &format!("Integration {provider} E read-back passed with a recorded external round-trip"),
    )
}

fn c15(ctx: &Ctx) -> Res {
    let env = common::env_file(ctx);
    if ctx.stage_status("c10") != "verified" {
        return Err(blocked(ctx, "C15 read-back needs C10 verified on E."));
    }
    for stage in ["c11", "c12", "c13", "c14"] {
        if !matches!(ctx.stage_status(stage).as_str(), "verified" | "SKIP") {
            return Err(blocked(
                ctx,
                &format!("C15 read-back needs {stage} verified or SKIP."),
            ));
        }
    }
    if !applied(ctx, "c15", false) {
        return Err(blocked(ctx, "C15 has not been applied."));
    }
    settings(ctx)?;
    db_prefix(
        ctx,
        &Prefix {
            loopback: "C15 read-back requires loopback PostgreSQL.",
            psql: "psql is required for the C15 read-back.",
            role_check: "C15 database role check failed.",
            bypass: "C15 read-back needs a non-BYPASSRLS role.",
            pending: "Integration migration is pending.",
            invalid: "Integration migration checksum or version read-back failed.",
        },
        7,
        || Ok(()),
    )?;
    let Some((org, admin)) = common::admin_context(ctx) else {
        return Err(blocked(
            ctx,
            "C15 read-back needs a single organization with an active administrator.",
        ));
    };
    let mut suite = String::new();
    for provider in stages::PROVIDERS {
        let state = sql(
            ctx,
            &org,
            &admin,
            &format!("SELECT company.integration_selection('{provider}')"),
        )
        .ok_or(FAILED)?;
        if state == "selected" {
            if provider == "google_workspace" || provider == "microsoft_365" {
                if !suite.is_empty() && suite != provider {
                    return Err(fail_row(ctx, 28, "Single productivity suite", 0));
                }
                suite = provider.to_owned();
            }
            let check = sql(
                ctx,
                &org,
                &admin,
                &format!(
                    "SELECT count(*) FROM company.integration_apps WHERE provider = '{provider}' AND state = 'active'"
                ),
            )
            .ok_or(FAILED)?;
            if !re(r"^[1-9][0-9]*$").is_match(&check) {
                return Err(fail_row(ctx, 28, "Selected app present", 0));
            }
        } else {
            let check = sql(
                ctx,
                &org,
                &admin,
                &format!(
                    "SELECT count(*) FROM company.integration_apps WHERE provider = '{provider}' AND state = 'active'
           UNION ALL SELECT count(*) FROM company.integration_delegations WHERE provider = '{provider}' AND state = 'active'"
                ),
            )
            .ok_or(FAILED)?;
            if !(check.is_empty() || check == "0") || !stages::adapter_keys_absent(provider, &env) {
                return Err(fail_row(ctx, 28, "SKIP credential absence", 0));
            }
        }
    }
    rows(
        ctx,
        28,
        &[
            "Migration SHA-256/version 7",
            "G11/G12 selection state",
            "Single productivity suite",
            "Selected provider app",
            "SKIP: no DB or .env credential",
        ],
    );
    summary(ctx, 5, 0, 0, 0);
    ctx.stage_mark(
        "c15",
        "verified",
        "C15 G11/G12 gate read-back passed; existing services only",
    )
}

// --- C16 -----------------------------------------------------------------------------------

fn c16(ctx: &Ctx) -> Res {
    if !all_verified(ctx, &["c01", "c02", "c03", "c04", "c05", "c07"]) {
        return Err(blocked(
            ctx,
            "C16 read-back needs C01, C02, C03, C04, C05 and C07 verified on E.",
        ));
    }
    if !applied(ctx, "c16", true) {
        return Err(blocked(ctx, "C16 has not been applied."));
    }
    settings(ctx)?;
    db_prefix(ctx, &Prefix::phase("C16"), 8, || Ok(()))?;
    let Some((org, admin)) = common::admin_context(ctx) else {
        return Err(blocked(
            ctx,
            "C16 read-back needs a single organization with an active administrator.",
        ));
    };
    let state = stages::c16_current_state(ctx, &org).unwrap_or_default();
    let env = common::env_file(ctx);
    if state == "selected" {
        let provider = maint_query(
            ctx,
            &format!(
                "SELECT provider FROM company.llm_models
           WHERE org_id = '{org}'::uuid AND tier = 'premium' AND state = 'active'
           ORDER BY created_at LIMIT 1"
            ),
        )
        .unwrap_or_default();
        let key = stages::c16_key_name(provider.split('\n').next().unwrap_or(""));
        if !re(r"^[A-Z0-9_]+$").is_match(&key) || !stages::env_has_key(&env, &key) {
            return Err(fail_row(ctx, 28, "G13 provider key presence", 0));
        }
    }
    if ctx::mode(&env) != Some(0o600) {
        return Err(fail_row(ctx, 28, "EnvironmentFile permissions", 0));
    }
    if !readback_ok(
        ctx,
        "c16-readback.sql",
        &[
            "-v".to_owned(),
            format!("org={org}"),
            "-v".to_owned(),
            format!("admin={admin}"),
        ],
    ) {
        return Err(fail_row(ctx, 28, "LLM routing response queries", 0));
    }
    rows(
        ctx,
        28,
        &[
            "Migration SHA-256/5,8 + 016",
            "Default route and G13 state",
            "C07 billing approval boundary",
            "Monthly cap enforcement",
            "Standard fallback on cap/SKIP",
            "Owner and tenant isolation",
            "Audit trail and fixture rollback",
        ],
    );
    if state != "selected" {
        let premium = sql(
            ctx,
            &org,
            &admin,
            &format!(
                "SELECT count(*) FROM company.llm_models WHERE org_id = '{org}'::uuid AND tier = 'premium' AND state = 'active'"
            ),
        )
        .unwrap_or_default();
        if premium != "0" {
            return Err(fail_row(ctx, 28, "SKIP has no premium model", 7));
        }
        ctx.out(&format!("{:<28} SKIP\n", "G13 premium routing"));
        summary(ctx, 7, 0, 0, 1);
        return ctx.stage_mark(
            "c16",
            "SKIP",
            "G13 not_selected: default model only; no premium model or route",
        );
    }
    rows(ctx, 28, &["Task premium routing"]);
    summary(ctx, 8, 0, 0, 0);
    ctx.stage_mark(
        "c16",
        "verified",
        "C16 E LLM routing SQL responses passed (G13 selected); fixture rolled back",
    )
}

// --- C17 -----------------------------------------------------------------------------------

/// Seconds since a `%Y%m%dT%H%M%SZ` stamp (the inline Python of the C17 read-back).
fn age_seconds(stamp: &str) -> Option<i64> {
    let stamp = crate::pystr::strip(stamp);
    if !re(r"^[0-9]{8}T[0-9]{6}Z$").is_match(stamp) {
        return None;
    }
    let n = |range: std::ops::Range<usize>| stamp[range].parse::<i64>().ok();
    let (y, m, d) = (n(0..4)?, n(4..6)?, n(6..8)?);
    let (hh, mm, ss) = (n(9..11)?, n(11..13)?, n(13..15)?);
    if !(1..=12).contains(&m) || !(1..=31).contains(&d) || hh > 23 || mm > 59 || ss > 61 {
        return None;
    }
    let then = days_from_civil(y, m, d) * 86_400 + hh * 3600 + mm * 60 + ss;
    let now_ms = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| i64::try_from(d.as_millis()).unwrap_or(0));
    let age = (now_ms - then * 1000) / 1000;
    (age >= 0).then_some(age)
}
fn days_from_civil(y: i64, m: i64, d: i64) -> i64 {
    let y = if m <= 2 { y - 1 } else { y };
    let era = y.div_euclid(400);
    let yoe = y - era * 400;
    let mp = (m + 9) % 12;
    let doy = (153 * mp + 2) / 5 + d - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146_097 + doe - 719_468
}

fn c17(ctx: &Ctx) -> Res {
    let c16 = ctx.stage_status("c16");
    if !(all_verified(ctx, &["c02", "c10", "c15"]) && (c16 == "verified" || c16 == "SKIP")) {
        return Err(blocked(
            ctx,
            "C17 read-back needs C02, C10, C15 and C16 verified on E.",
        ));
    }
    if !applied(ctx, "c17", false) {
        return Err(blocked(ctx, "C17 has not been applied."));
    }
    settings(ctx)?;
    db_prefix(ctx, &Prefix::phase("C17"), 12, || Ok(()))?;
    let Some((org, admin)) = common::admin_context(ctx) else {
        return Err(blocked(
            ctx,
            "C17 read-back needs a single organization with an active administrator.",
        ));
    };
    let manual = |label: &str| {
        ctx.out(&format!("{label:<30} MANUAL\n"));
        summary(ctx, 0, 0, 1, 0);
        Stop::Code(2)
    };
    let handover = sql_value(
        ctx,
        &org,
        &admin,
        &format!(
            "SELECT state || '|' || service_state || '|' || reboot_verified || '|'
            || COALESCE(boot_id, '') || '|' || COALESCE(previous_boot_id, '')
       FROM company.handover_state WHERE org_id = '{org}'::uuid"
        ),
    )
    .unwrap_or_default();
    if handover.is_empty() {
        return Err(manual("Persisted handover evidence"));
    }
    let parts: Vec<&str> = handover.splitn(5, '|').collect();
    let get = |i: usize| parts.get(i).copied().unwrap_or("");
    let (state, service, reboot, boot, previous) = (get(0), get(1), get(2), get(3), get(4));
    if state != "verified"
        || service != "active"
        || reboot != "true"
        || boot.is_empty()
        || previous.is_empty()
        || boot == previous
    {
        return Err(manual("Persisted handover evidence"));
    }
    let current_boot = stages::read_id("/proc/sys/kernel/random/boot_id").unwrap_or_default();
    if current_boot.is_empty() {
        return Err(fail_row(ctx, 30, "Boot ID read-back", 0));
    }
    let latest = stages::c17_latest_backup(ctx, &org, &admin).unwrap_or_default();
    if latest.is_empty() {
        return Err(fail_row(ctx, 30, "Verified backup record", 0));
    }
    let mut fields = latest.splitn(4, '|');
    let backup_id = fields.next().unwrap_or("").to_owned();
    let location = fields.next().unwrap_or("").to_owned();
    let checksum = fields.next().unwrap_or("").to_owned();
    let size = fields.next().unwrap_or("").to_owned();
    if !stages::c17_file_ok(&location, &checksum, &size) {
        return Err(fail_row(ctx, 30, "Backup file and checksum", 0));
    }
    if !ctx.have("pg_restore") {
        return Err(blocked(ctx, "pg_restore is required for C17 read-back."));
    }
    if !ctx
        .cmd("pg_restore")
        .args(["--list", &location])
        .quiet()
        .run()
        .ok()
    {
        return Err(fail_row(ctx, 30, "Backup archive readability", 0));
    }
    let recovery = stages::c17_latest_recovery(ctx, &org, &admin, &backup_id).unwrap_or_default();
    let rto = if recovery.is_empty() {
        String::new()
    } else {
        stages::c17_recovery_rto(ctx, &org, &admin, &recovery).unwrap_or_default()
    };
    let handover_rto = sql_value(
        ctx,
        &org,
        &admin,
        &format!(
            "SELECT evidence->>'rto_seconds' FROM company.handover_state WHERE org_id = '{org}'::uuid"
        ),
    )
    .unwrap_or_default();
    let rto_ok = re(r"^[0-9]+$").is_match(&rto)
        && handover_rto == rto
        && rto.parse::<i64>().is_ok_and(|r| r <= RTO_LIMIT);
    if recovery.is_empty() || !rto_ok {
        return Err(fail_row(ctx, 30, "Recovery drill (keys, RTO 4h)", 0));
    }
    let selected_count = sql_value(
        ctx,
        &org,
        &admin,
        &format!(
            "SELECT count(*) FROM company.integration_settings
      WHERE org_id = '{org}'::uuid AND state = 'selected'"
        ),
    )
    .unwrap_or_else(|| "0".into());
    let missing = sql_value(
        ctx,
        &org,
        &admin,
        &format!(
            "SELECT count(*) FROM company.integration_settings s
      WHERE s.org_id = '{org}'::uuid AND s.state = 'selected'
        AND COALESCE((SELECT h.external_roundtrip->>s.provider
                        FROM company.handover_state h WHERE h.org_id = s.org_id), '') <> 'confirmed'"
        ),
    )
    .unwrap_or_else(|| "0".into());
    if missing != "0" {
        return Err(manual("External round-trip evidence"));
    }
    if !(common::user_unit_ready(ctx, "oaos-company.service")
        && common::user_unit_ready(ctx, "oaos-company-backup.timer"))
    {
        return Err(fail_row(ctx, 30, "Service and backup timer", 0));
    }
    let last_success = ctx::read_text(&format!(
        "{}/last-success",
        ctx.get_or("OAOS_COMPANY_BACKUP_DIR", "/nonexistent")
    ))
    .unwrap_or_default();
    if !age_seconds(&last_success).is_some_and(|age| age <= 86_400) {
        return Err(fail_row(ctx, 30, "Daily backup within 24h", 0));
    }
    let retention = sql_value(
        ctx,
        &org,
        &admin,
        &format!(
            "SELECT count(*) FROM company.audit_events
      WHERE org_id = '{org}'::uuid AND event_type = 'maintenance'
        AND action = 'retention_purged' AND at > now() - interval '48 hours'"
        ),
    )
    .unwrap_or_else(|| "0".into());
    if !(common::user_unit_ready(ctx, "oaos-company-maintenance.timer")
        && re(r"^[1-9][0-9]*$").is_match(&retention))
    {
        return Err(fail_row(ctx, 30, "Retention timer and last purge", 0));
    }
    if !common::runtime_boundary(ctx) || !common::job_roles_ok(ctx) {
        return Err(fail_row(ctx, 30, "Job and definer roles", 0));
    }
    let home = ctx.home();
    if !common::backup_hardened(ctx)
        || !common::job_unit_hardened(
            &format!("{home}/.config/systemd/user/oaos-company-maintenance.service"),
            &format!("{home}/.local/lib/oaos-company/maintenance.sh"),
        )
    {
        return Err(fail_row(ctx, 30, "Job unit hardening", 0));
    }
    let readback = ctx
        .cmd("psql")
        .args(["-X", "-q", "-v", "ON_ERROR_STOP=1", "-v"])
        .arg(format!("org={org}"))
        .arg("-v")
        .arg(format!("admin={admin}"))
        .arg("-f")
        .arg(ctx.path("editions/company/readback/c17-readback.sql"))
        .capture_all()
        .run();
    if !readback.ok() {
        if ctx.get("OAOS_C17_VERIFY_DEBUG") == "1" {
            ctx.err(&String::from_utf8_lossy(readback.raw()));
        }
        return Err(fail_row(ctx, 30, "Handover and revocation queries", 0));
    }
    let mut pass = 0;
    for label in [
        "Migration SHA-256/version 12",
        "Persisted handover evidence",
        "Backup file and archive",
        "Recovery drill (keys, RTO 4h)",
    ] {
        rows(ctx, 30, &[label]);
        pass += 1;
    }
    ctx.info(&format!("Measured recovery time: {rto}s of {RTO_LIMIT}s."));
    for label in [
        "Reboot survival",
        "Service and backup timer",
        "Daily backup within 24h",
        "Retention timer and purge",
        "Job and definer roles",
        "Job unit hardening",
    ] {
        rows(ctx, 30, &[label]);
        pass += 1;
    }
    let mut skip = 0;
    if selected_count == "0" {
        ctx.out(&format!("{:<30} SKIP\n", "External round-trip"));
        skip += 1;
    } else {
        rows(ctx, 30, &["External round-trip"]);
        pass += 1;
    }
    rows(ctx, 30, &["Revocation and evidence queries"]);
    pass += 1;
    summary(ctx, pass, 0, 0, skip);
    ctx.stage_mark(
        "c17",
        "verified",
        &format!(
            "C17 E handover read-back passed (backup, recovery, reboot, {selected_count} selected integrations)"
        ),
    )
}

// --- C18 -----------------------------------------------------------------------------------

fn c18_health(ctx: &Ctx) -> bool {
    if !stages::c18_socket_ok(ctx) {
        return false;
    }
    let body = ctx
        .cmd("curl")
        .args([
            "--silent",
            "--show-error",
            "--noproxy",
            "*",
            "--max-time",
            "8",
            "--unix-socket",
        ])
        .arg(stages::c18_socket(ctx))
        .arg("http://localhost/company/api/v1/health")
        .capture()
        .err_null()
        .run();
    body.ok() && stages::strip_crlf(&body.text()) == "{\"status\":\"ok\"}"
}
fn c18_no_tcp(ctx: &Ctx) -> bool {
    ctx.cmd("curl")
        .args([
            "--silent",
            "--noproxy",
            "*",
            "--max-time",
            "8",
            "--output",
            "/dev/null",
            "--write-out",
            "%{http_code}",
            "http://127.0.0.1:8765/company/api/v1/health",
        ])
        .capture()
        .err_null()
        .run()
        .text()
        == "404"
}

fn c18(ctx: &Ctx) -> Res {
    if !all_verified(ctx, &["c07", "c10"]) {
        return Err(blocked(
            ctx,
            "C18 read-back needs C07 and C10 verified on E.",
        ));
    }
    if !applied(ctx, "c18", false) {
        return Err(blocked(ctx, "C18 has not been applied."));
    }
    settings(ctx)?;
    let p = Prefix::phase("C18");
    db_prefix(
        ctx,
        &Prefix {
            psql: "psql and curl are required for C18 read-back.",
            ..p
        },
        11,
        || {
            // `have_cmd psql && have_cmd curl` (checked with psql in the Shell).
            if ctx.have("curl") {
                Ok(())
            } else {
                Err(blocked(
                    ctx,
                    "psql and curl are required for C18 read-back.",
                ))
            }
        },
    )?;
    let Some((org, _admin)) = common::admin_context(ctx) else {
        return Err(blocked(
            ctx,
            "C18 read-back needs a single organization with an active administrator.",
        ));
    };
    let mut t = Tally::default();
    let recorded = query(
        ctx,
        "SELECT count(*) FROM company.schema_migrations WHERE version IN (25, 26)",
    )
    .is_some_and(|v| v == "2");
    t.row(ctx, 30, "Migration SHA-256/11 + 025-026", recorded);
    t.row(
        ctx,
        30,
        "Runtime role boundary",
        common::runtime_boundary(ctx),
    );
    t.row(
        ctx,
        30,
        "Governance SQL contract",
        readback_ok(ctx, "c18-readback.sql", &[]),
    );
    let service = stages::c18_service_bin_ok(ctx)
        && common::unit_state(ctx, true, "is-active", "oaos-company.service") == "active";
    t.row(ctx, 30, "Console unit on oaos-company", service);
    t.row(ctx, 30, "Unix socket 0600 and health", c18_health(ctx));
    t.row(ctx, 30, "No TCP governance route", c18_no_tcp(ctx));
    if t.fail > 0 {
        summary(ctx, t.pass, t.fail, 0, 0);
        return Err(FAILED);
    }
    let evidence = maint_query(
        ctx,
        &format!(
            "SELECT
      (SELECT count(*) FROM company.governance_tokens WHERE org_id = '{org}'::uuid AND state = 'active')
      || '|' || (SELECT count(*) FROM company.governance_tokens
                  WHERE org_id = '{org}'::uuid AND state = 'active' AND last_used_at IS NOT NULL)
      || '|' || (SELECT count(*) FROM company.approvals
                  WHERE org_id = '{org}'::uuid AND action LIKE 'tool.%' AND state = 'consumed'
                    AND approver_id IS NOT NULL AND approver_id <> requester_id)"
        ),
    )
    .unwrap_or_default();
    let first = evidence.split('\n').next().unwrap_or("");
    let mut parts = first.splitn(3, '|');
    let positive = |v: &str| re(r"^[1-9][0-9]*$").is_match(v);
    let tokens = parts.next().unwrap_or("").to_owned();
    let used = parts.next().unwrap_or("").to_owned();
    let consumed = parts.next().unwrap_or("").to_owned();
    if !positive(&tokens) {
        ctx.out(&format!("{:<30} MANUAL\n", "Profile token issued"));
        summary(ctx, t.pass, 0, 1, 0);
        ctx.info("Issue a token per Hermes profile and install the oaos-governance plugin, then rerun the read-back.");
        return Err(Stop::Code(2));
    }
    rows(ctx, 30, &["Profile token issued"]);
    t.pass += 1;
    if !positive(&used) || !positive(&consumed) {
        ctx.out(&format!("{:<30} MANUAL\n", "Real assistant approval run"));
        summary(ctx, t.pass, 0, 1, 0);
        ctx.info("Run an assistant write that waits, approve it as a different administrator in the console, run it once, then rerun the read-back.");
        return Err(Stop::Code(2));
    }
    rows(ctx, 30, &["Real assistant approval run"]);
    t.pass += 1;
    summary(ctx, t.pass, 0, 0, 0);
    ctx.stage_mark(
        "c18",
        "verified",
        "C18 E governance read-back passed: socket API, SQL contract, profile token and an approved assistant run",
    )
}

// --- C19 -----------------------------------------------------------------------------------

/// `company_c19_timer_ok`
fn c19_timer_ok(ctx: &Ctx) -> bool {
    let unit = format!(
        "{}/oaos-company-profile-sync.service",
        stages::unit_dir(ctx)
    );
    let text = ctx::read_text(&unit).unwrap_or_default();
    let exec = format!(
        "ExecStart={} profile sync {}",
        stages::c19_bin(ctx),
        common::env_file(ctx)
    );
    text.split('\n').any(|l| l == exec)
        && text.split('\n').any(|l| l == "ProtectSystem=strict")
        && common::unit_state(ctx, true, "is-enabled", "oaos-company-profile-sync.timer")
            == "enabled"
        && common::unit_state(ctx, true, "is-active", "oaos-company-profile-sync.timer") == "active"
}

/// `company_c19_files_ok`: `oaos-company profile check`.
fn c19_files_ok(ctx: &Ctx) -> bool {
    if !stages::c19_bin_ok(ctx) || !stages::c19_hermes_ok(ctx) {
        return false;
    }
    let Some(hermes) = stages::c19_hermes_bin(ctx) else {
        return false;
    };
    ctx.cmd(&stages::c19_bin(ctx))
        .args(["profile", "check", &common::env_file(ctx)])
        .env("OAOS_COMPANY_PLUGIN_DIR", stages::c19_plugin_dir(ctx))
        .env("OAOS_COMPANY_HERMES_BIN", hermes)
        .env("OAOS_COMPANY_HERMES_HOME", stages::c19_hermes_home(ctx))
        .quiet()
        .run()
        .ok()
}

fn c19(ctx: &Ctx) -> Res {
    if !all_verified(ctx, &["c05", "c10", "c18"]) {
        return Err(blocked(
            ctx,
            "C19 read-back needs C05, C10 and C18 verified on E.",
        ));
    }
    if !applied(ctx, "c19", false) {
        return Err(blocked(ctx, "C19 has not been applied."));
    }
    settings(ctx)?;
    db_prefix(ctx, &Prefix::phase("C19"), 11, || Ok(()))?;
    let Some((org, _admin)) = common::admin_context(ctx) else {
        return Err(blocked(
            ctx,
            "C19 read-back needs a single organization with an active administrator.",
        ));
    };
    let mut t = Tally::default();
    let recorded = query(
        ctx,
        "SELECT count(*) FROM company.schema_migrations WHERE version = 27",
    )
    .is_some_and(|v| v == "1");
    t.row(ctx, 30, "Migration SHA-256/11 + 027", recorded);
    t.row(
        ctx,
        30,
        "Runtime role boundary",
        common::runtime_boundary(ctx),
    );
    t.row(
        ctx,
        30,
        "Profile SQL contract",
        readback_ok(ctx, "c19-readback.sql", &[]),
    );
    t.row(ctx, 30, "Profile sync timer", c19_timer_ok(ctx));
    t.row(ctx, 30, "Profile files and routes", c19_files_ok(ctx));
    if t.fail > 0 {
        summary(ctx, t.pass, t.fail, 0, 0);
        return Err(FAILED);
    }
    let evidence = maint_query(
        ctx,
        &format!(
            "SELECT
      (SELECT count(*) FROM company.member_profiles p
        JOIN company.members m ON m.org_id = p.org_id AND m.id = p.member_id
       WHERE p.org_id = '{org}'::uuid AND p.state = 'active' AND m.state = 'active')
      || '|' || (SELECT count(DISTINCT p.member_id) FROM company.member_profiles p
        JOIN company.governance_tokens t ON t.org_id = p.org_id AND t.profile = p.profile
         AND t.member_id = p.member_id AND t.state = 'active' AND t.last_used_at IS NOT NULL
       WHERE p.org_id = '{org}'::uuid AND p.state = 'active')"
        ),
    )
    .unwrap_or_default();
    let first = evidence.split('\n').next().unwrap_or("");
    let mut parts = first.splitn(2, '|');
    let count = |v: Option<&str>| v.and_then(|v| v.parse::<u64>().ok());
    let (live, used) = (count(parts.next()), count(parts.next()));
    if !matches!((live, used), (Some(l), Some(u)) if l >= 2 && u >= 2) {
        ctx.out(&format!("{:<30} MANUAL\n", "Two member assistants used"));
        summary(ctx, t.pass, 0, 1, 0);
        ctx.info("Let two members each run their own assistant through the multiplexing gateway, then rerun the read-back.");
        return Err(Stop::Code(2));
    }
    rows(ctx, 30, &["Two member assistants used"]);
    t.pass += 1;
    summary(ctx, t.pass, 0, 0, 0);
    ctx.stage_mark(
        "c19",
        "verified",
        "C19 E member profile read-back passed: SQL contract, profile files, routes, sync timer and two members using their own assistants",
    )
}

// --- C20 -----------------------------------------------------------------------------------

/// `company_c20_unit_ok`
fn c20_unit_ok(ctx: &Ctx) -> bool {
    let unit = format!("{}/oaos-company-llm.service", stages::unit_dir(ctx));
    let text = ctx::read_text(&unit).unwrap_or_default();
    let exec = format!("ExecStart={} llm-gateway", stages::c19_bin(ctx));
    stages::c20_bin_ok(ctx)
        && text.split('\n').any(|l| l == exec)
        && text.split('\n').any(|l| l == "ProtectSystem=strict")
        && common::unit_state(ctx, true, "is-active", "oaos-company-llm.service") == "active"
}
/// `company_c20_refuses_anonymous`
fn c20_refuses_anonymous(ctx: &Ctx) -> bool {
    ctx.cmd("curl")
        .args([
            "--silent",
            "--noproxy",
            "*",
            "--max-time",
            "8",
            "--output",
            "/dev/null",
            "--write-out",
            "%{http_code}",
            "-H",
            "Content-Type: application/json",
            "--data",
            "{\"model\":\"x\",\"messages\":[]}",
        ])
        .arg(format!(
            "http://127.0.0.1:{}/v1/chat/completions",
            stages::c20_port(ctx)
        ))
        .capture()
        .err_null()
        .run()
        .text()
        == "401"
}
/// `company_c20_profiles_ok`
fn c20_profiles_ok(ctx: &Ctx) -> bool {
    let line = format!("OAOS_COMPANY_LLM_GATEWAY_URL={}", stages::c20_url(ctx));
    ctx::read_text(&common::env_file(ctx))
        .unwrap_or_default()
        .split('\n')
        .any(|l| l == line)
        && c19_files_ok(ctx)
}
/// `company_c20_billing_boundary`
fn c20_billing_boundary(ctx: &Ctx, org: &str) -> bool {
    maint_query(
        ctx,
        &format!(
            "SELECT count(*) FROM company.llm_models m
       LEFT JOIN company.approvals a ON a.id = m.billing_approval_id
      WHERE m.org_id = '{org}'::uuid AND m.state = 'active' AND m.billing_mode = 'usage'
        AND (a.id IS NULL OR a.action <> 'llm.billing.usage' OR a.state <> 'consumed'
             OR a.approver_id IS NULL OR a.approver_id = a.requester_id
             OR m.billing_approved_by IS DISTINCT FROM a.approver_id OR m.monthly_cap_usd <= 0)"
        ),
    )
    .is_some_and(|v| v == "0")
}

fn c20(ctx: &Ctx) -> Res {
    let c16 = ctx.stage_status("c16");
    if !(ctx.stage_status("c19") == "verified" && (c16 == "verified" || c16 == "SKIP")) {
        return Err(blocked(
            ctx,
            "C20 read-back needs C19 verified and C16 verified or SKIP on E.",
        ));
    }
    if !applied(ctx, "c20", false) {
        return Err(blocked(ctx, "C20 has not been applied."));
    }
    settings(ctx)?;
    let p = Prefix::phase("C20");
    db_prefix(
        ctx,
        &Prefix {
            psql: "psql and curl are required for C20 read-back.",
            ..p
        },
        11,
        || {
            if ctx.have("curl") {
                Ok(())
            } else {
                Err(blocked(
                    ctx,
                    "psql and curl are required for C20 read-back.",
                ))
            }
        },
    )?;
    let Some((org, _admin)) = common::admin_context(ctx) else {
        return Err(blocked(
            ctx,
            "C20 read-back needs a single organization with an active administrator.",
        ));
    };
    let mut t = Tally::default();
    t.row(
        ctx,
        30,
        "Runtime role boundary",
        common::runtime_boundary(ctx),
    );
    t.row(ctx, 30, "LLM gateway unit", c20_unit_ok(ctx));
    t.row(
        ctx,
        30,
        "Gateway health on loopback",
        stages::c20_health(ctx),
    );
    t.row(
        ctx,
        30,
        "No call without a token",
        c20_refuses_anonymous(ctx),
    );
    t.row(ctx, 30, "Profiles use the gateway", c20_profiles_ok(ctx));
    t.row(
        ctx,
        30,
        "Usage billing approved",
        c20_billing_boundary(ctx, &org),
    );
    if t.fail > 0 {
        summary(ctx, t.pass, t.fail, 0, 0);
        return Err(FAILED);
    }
    let calls = maint_query(
        ctx,
        &format!(
            "SELECT count(*) FROM company.audit_events
     WHERE org_id = '{org}'::uuid AND event_type = 'routing' AND action = 'llm_gateway'
       AND decision = 'allow' AND actor_id IS NOT NULL"
        ),
    )
    .unwrap_or_default();
    let first = calls.split('\n').next().unwrap_or("");
    if !first.parse::<u64>().is_ok_and(|n| n >= 1) {
        ctx.out(&format!("{:<30} MANUAL\n", "Routed assistant LLM call"));
        summary(ctx, t.pass, 0, 1, 0);
        ctx.info("Run an assistant turn through a member profile (the gateway records it), then rerun the read-back.");
        return Err(Stop::Code(2));
    }
    rows(ctx, 30, &["Routed assistant LLM call"]);
    t.pass += 1;
    summary(ctx, t.pass, 0, 0, 0);
    ctx.stage_mark(
        "c20",
        "verified",
        "C20 E LLM gateway read-back passed: loopback unit, token refusal, profiles on the gateway, billing boundary and a routed assistant call",
    )
}
