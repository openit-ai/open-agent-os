// SPDX-License-Identifier: BUSL-1.1
// Company edition: see LICENSE-COMPANY at the repository root.
//! `editions/company/lib/company.sh`, `editions/company/lib/stage.sh` and the C02 helpers the
//! later phases share (`company_c02_load_settings`, `company_c02_preflight`, the runtime and
//! job role queries of `c02-verify.sh`). Same psql/runuser/systemctl calls and messages
//! (docs/spec/company-stages.md §3).

use std::cell::RefCell;

use super::ctx::{self, BLOCKED, Ctx, FAILED, Res, Run, Stop};
use super::schema;

// --- Paths and binaries --------------------------------------------------------------------

/// `company_valid_path`: absolute, normalized, `[A-Za-z0-9_./-]` only.
pub fn valid_path(path: &str) -> bool {
    path.starts_with('/')
        && path[1..]
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"_./-".contains(&b))
        && path != "/"
        && !path.contains("//")
        && !path.contains("/../")
        && !path.contains("/./")
}

thread_local! {
    static HELP: RefCell<Option<(String, String)>> = const { RefCell::new(None) };
}

/// `oaos_company_bin_for WORDS` as the Shell runs it from `company_vault_bin` /
/// `company_service_bin`: `OAOS_COMPANY_SHELL=1` never; `OAOS_COMPANY_BIN` when it is
/// executable and its help lists the command; otherwise this binary (the one the Shell entry
/// point resolved and delegated to).
pub fn company_bin(ctx: &Ctx, words: &str) -> Option<String> {
    if ctx.get("OAOS_COMPANY_SHELL") == "1" {
        return None;
    }
    let (bin, help) = if let Some(resolved) = ctx.var("OAOS_COMPANY_BIN_RESOLVED") {
        (resolved, ctx.get("OAOS_COMPANY_BIN_HELP"))
    } else if let Some(named) = ctx.var("OAOS_COMPANY_BIN").filter(|b| !b.is_empty()) {
        if !ctx::executable(&named) {
            return None;
        }
        let cached = HELP.with(|h| h.borrow().clone());
        match cached {
            Some((path, help)) if path == named => (named, help),
            _ => {
                let help = ctx
                    .cmd(&named)
                    .arg("help")
                    .capture()
                    .err_null()
                    .run()
                    .text();
                HELP.with(|h| *h.borrow_mut() = Some((named.clone(), help.clone())));
                (named, help)
            }
        }
    } else {
        let current = std::env::current_exe().ok()?;
        (
            current.to_string_lossy().into_owned(),
            crate::HELP.to_owned(),
        )
    };
    if bin.is_empty() || !help.contains(&format!("oaos-company {words}")) {
        return None;
    }
    Some(bin)
}

/// `company_vault ARGS...`: `oaos-company vault` when available, else `vault.py`.
pub fn vault<'a>(ctx: &'a Ctx, args: &[&str]) -> Run<'a> {
    let word = args.first().copied().unwrap_or("");
    match company_bin(ctx, &format!("vault {word}")) {
        Some(bin) => ctx.cmd(&bin).arg("vault").args(args.iter().copied()),
        None => ctx
            .cmd("python3")
            .arg(ctx.path("editions/company/app/vault.py"))
            .args(args.iter().copied()),
    }
}

/// `company_service_bin ENV_FILE WORDS`: unsupported libpq settings in the EnvironmentFile
/// keep the Python console.
pub fn service_bin(ctx: &Ctx, env_file: &str, words: &str) -> Option<String> {
    if ctx.get("OAOS_COMPANY_SHELL") == "1" {
        return None;
    }
    if ctx::is_file(env_file) {
        let text = ctx::read_text(env_file).unwrap_or_default();
        for line in text.split('\n') {
            let Some((name, value)) = line.split_once('=') else {
                continue;
            };
            if value.is_empty() {
                continue;
            }
            let unsupported = matches!(
                name,
                "PGSERVICE"
                    | "PGSERVICEFILE"
                    | "PGREQUIRESSL"
                    | "PGKRBSRVNAME"
                    | "PGTARGETSESSIONATTRS"
                    | "PGLOADBALANCEHOSTS"
                    | "PGCHANNELBINDING"
                    | "PGREQUIREAUTH"
                    | "PGREQUIREPEER"
            ) || ["PGSSL", "PGGSS"].iter().any(|prefix| {
                name.strip_prefix(prefix).is_some_and(|rest| {
                    !rest.is_empty() && rest.bytes().all(|b| b.is_ascii_uppercase())
                })
            });
            if unsupported
                && !matches!(
                    line,
                    "PGSSLMODE=disable" | "PGSSLMODE=allow" | "PGSSLMODE=prefer"
                )
            {
                return None;
            }
            if matches!(name, "PGHOST" | "PGHOSTADDR" | "PGPORT") && value.contains(',') {
                return None;
            }
        }
    }
    company_bin(
        ctx,
        &format!(
            "serve{}",
            if words.is_empty() {
                String::new()
            } else {
                format!(" {words}")
            }
        ),
    )
}

/// `company_service_exec_start ENV APP_DIR PYTHON_APP WORDS`.
pub fn service_exec_start(
    ctx: &Ctx,
    env_file: &str,
    app_dir: &str,
    python_app: &str,
    words: &str,
) -> Res<String> {
    match service_bin(ctx, env_file, words) {
        Some(bin) => {
            let target = format!("{app_dir}/oaos-company");
            if !ctx::same_content(&bin, &target) {
                let tmp = format!("{app_dir}/oaos-company.tmp");
                if !(ctx::install_file(&bin, &tmp, 0o700) && std::fs::rename(&tmp, &target).is_ok())
                {
                    return Err(FAILED);
                }
            }
            Ok(if words.is_empty() {
                format!("{target} serve")
            } else {
                format!("{target} serve {words}")
            })
        }
        None => Ok(format!("/usr/bin/python3 {app_dir}/{python_app}")),
    }
}

// --- Maintenance account and job roles -----------------------------------------------------

/// `company_maint CMD...`: the local postgres account with the runtime libpq variables removed.
pub fn maint<'a>(ctx: &'a Ctx, program: &str) -> Run<'a> {
    ctx.cmd("runuser")
        .args(["-u", "postgres", "--", "env"])
        .args([
            "-u",
            "PGOPTIONS",
            "-u",
            "PGHOSTADDR",
            "-u",
            "PGHOST",
            "-u",
            "PGUSER",
            "-u",
            "PGSERVICE",
            "-u",
            "PGPASSFILE",
            "-u",
            "PGPASSWORD",
        ])
        .arg(program)
        .root()
}
pub fn maint_socket(ctx: &Ctx) -> String {
    ctx.get_or("OAOS_COMPANY_PG_SOCKET_DIR", "/var/run/postgresql")
}
pub fn port(ctx: &Ctx) -> String {
    ctx.get_or("PGPORT", "5432")
}
fn port_ok(port: &str) -> bool {
    !port.is_empty() && port.len() <= 5 && port.bytes().all(|b| b.is_ascii_digit())
}
pub fn maint_socket_ok(ctx: &Ctx) -> bool {
    let socket = maint_socket(ctx);
    valid_path(&socket) && ctx::is_dir(&socket) && port_ok(&port(ctx))
}
fn maint_conn<'a>(ctx: &'a Ctx, program: &str) -> Run<'a> {
    maint(ctx, program)
        .arg(format!("--host={}", maint_socket(ctx)))
        .arg(format!("--port={}", port(ctx)))
}
/// `company_maint_query SQL` (unaligned, tuples only, errors hidden).
pub fn maint_query(ctx: &Ctx, sql: &str) -> Option<String> {
    let done = maint_conn(ctx, "psql")
        .arg(format!("--dbname={}", ctx.get("PGDATABASE")))
        .args(["-X", "-q", "-A", "-t", "-c", sql])
        .capture()
        .err_null()
        .run();
    done.ok().then(|| done.text())
}
/// `company_maint_dump TARGET`: custom-format dump created 0600.
pub fn maint_dump(ctx: &Ctx, target: &str) -> bool {
    use std::os::unix::fs::OpenOptionsExt as _;
    let Ok(file) = std::fs::OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(true)
        .mode(0o600)
        .open(target)
    else {
        return false;
    };
    let ok = maint_conn(ctx, "pg_dump")
        .arg(format!("--dbname={}", ctx.get("PGDATABASE")))
        .arg("--format=custom")
        .out_file(file)
        .err_null()
        .run()
        .ok();
    ok && ctx::non_empty(target) && ctx::chmod(target, 0o600)
}

pub fn db_jobs_passfile(ctx: &Ctx) -> String {
    format!("{}/.config/oaos-company/db-jobs.pgpass", ctx.home())
}
/// `company_db_job ROLE CMD...`: only that role's loopback connection settings.
pub fn db_job<'a>(ctx: &'a Ctx, role: &str, program: &str) -> Run<'a> {
    ctx.cmd(program)
        .env_remove("PGOPTIONS")
        .env_remove("PGSERVICE")
        .env_remove("PGSERVICEFILE")
        .env_remove("PGPASSWORD")
        .env_remove("PGSSLMODE")
        .env("PGHOST", "127.0.0.1")
        .env("PGHOSTADDR", "127.0.0.1")
        .env("PGPORT", port(ctx))
        .env("PGUSER", role)
        .env("PGPASSFILE", db_jobs_passfile(ctx))
        .env("PGCONNECT_TIMEOUT", ctx.get_or("PGCONNECT_TIMEOUT", "5"))
}
pub fn db_job_login(ctx: &Ctx, role: &str) -> bool {
    db_job(ctx, role, "psql")
        .args(["-X", "-q", "-A", "-t"])
        .arg(format!("--dbname={}", ctx.get("PGDATABASE")))
        .args(["-c", "SELECT 1"])
        .capture()
        .err_null()
        .run()
        .text()
        == "1"
}
/// `company_db_jobs_ensure`
pub fn db_jobs_ensure(ctx: &Ctx) -> bool {
    let file = db_jobs_passfile(ctx);
    if !maint_socket_ok(ctx) {
        return false;
    }
    let created = maint_conn(ctx, "psql")
        .arg(format!("--dbname={}", ctx.get("PGDATABASE")))
        .args([
            "-X",
            "-q",
            "-v",
            "ON_ERROR_STOP=1",
            "--single-transaction",
            "-f",
        ])
        .arg(ctx.path("editions/company/migrations/db-jobs.sql"))
        .quiet()
        .run()
        .ok();
    if !created {
        return false;
    }
    if ctx::is_file(&file)
        && db_job_login(ctx, "oaos_company_backup")
        && db_job_login(ctx, "oaos_company_maint")
    {
        return true;
    }
    // python3 db-jobs.py ensure FILE PORT | company_maint psql ... >/dev/null 2>&1 (pipefail)
    let verifiers = ctx
        .cmd("python3")
        .arg(ctx.path("editions/company/app/db-jobs.py"))
        .args(["ensure", &file, &port(ctx)])
        .capture()
        .run();
    let applied = maint_conn(ctx, "psql")
        .arg(format!("--dbname={}", ctx.get("PGDATABASE")))
        .args(["-X", "-q", "-v", "ON_ERROR_STOP=1", "--single-transaction"])
        .stdin(verifiers.raw().to_vec())
        .quiet()
        .run()
        .ok();
    if !(verifiers.ok() && applied) {
        return false;
    }
    db_job_login(ctx, "oaos_company_backup") && db_job_login(ctx, "oaos_company_maint")
}

/// `company_job_unit_hardening [WRITABLE]`
pub fn job_unit_hardening(writable: Option<&str>) -> Vec<String> {
    let mut lines: Vec<String> = [
        "NoNewPrivileges=yes",
        "PrivateTmp=yes",
        "ProtectSystem=strict",
        "ProtectHome=read-only",
        "RestrictSUIDSGID=yes",
        "LockPersonality=yes",
    ]
    .iter()
    .map(|s| (*s).to_owned())
    .collect();
    if let Some(paths) = writable.filter(|p| !p.is_empty()) {
        lines.push(format!("ReadWritePaths={paths}"));
    }
    lines
}
/// `company_job_unit_hardened UNIT SCRIPT`
pub fn job_unit_hardened(unit: &str, script: &str) -> bool {
    if !(ctx::is_file(unit) && ctx::is_file(script)) {
        return false;
    }
    let unit_text = ctx::read_text(unit).unwrap_or_default();
    let unit_lines: Vec<&str> = unit_text.split('\n').collect();
    for line in job_unit_hardening(None) {
        if !unit_lines.contains(&line.as_str()) {
            return false;
        }
    }
    let script_text = ctx::read_text(script).unwrap_or_default();
    !script_text
        .split('\n')
        .filter(|line| !line.trim_start_matches([' ', '\t']).starts_with('#'))
        .any(escalates)
}
/// `(^|[^A-Za-z0-9_-])(sudo|runuser|su)([^A-Za-z0-9_-]|$)`
fn escalates(line: &str) -> bool {
    let word = |b: u8| b.is_ascii_alphanumeric() || b == b'_' || b == b'-';
    let bytes = line.as_bytes();
    for name in ["sudo", "runuser", "su"] {
        let mut start = 0;
        while let Some(found) = line[start..].find(name) {
            let at = start + found;
            let end = at + name.len();
            let before = at == 0 || !word(bytes[at - 1]);
            let after = end == bytes.len() || !word(bytes[end]);
            if before && after {
                return true;
            }
            start = at + 1;
        }
    }
    false
}

// --- Runtime-role SQL ----------------------------------------------------------------------

fn session(ctx: &Ctx, org: &str, admin: &str, last: &str) -> Option<String> {
    let done = ctx
        .cmd("psql")
        .args(["-X", "-q", "-A", "-t", "-v", "ON_ERROR_STOP=1", "-c"])
        .arg(format!(
            "SELECT set_config('company.org_id', '{org}', false);"
        ))
        .arg("-c")
        .arg(format!(
            "SELECT set_config('company.member_id', '{admin}', false);"
        ))
        .arg("-c")
        .arg(last)
        .capture()
        .err_null()
        .run();
    done.ok().then(|| done.text())
}
/// `company_sql ORG ADMIN STATEMENT`: the last non-empty output line.
pub fn sql(ctx: &Ctx, org: &str, admin: &str, statement: &str) -> Option<String> {
    let output = session(ctx, org, admin, statement)?;
    Some(
        output
            .split('\n')
            .rfind(|l| !l.is_empty())
            .unwrap_or("")
            .to_owned(),
    )
}
/// `company_sql_value ORG ADMIN STATEMENT`
pub fn sql_value(ctx: &Ctx, org: &str, admin: &str, statement: &str) -> Option<String> {
    let output = session(
        ctx,
        org,
        admin,
        &format!("SELECT '__OAOS__' || COALESCE(({statement})::text, '')"),
    )?;
    let last = output.rsplit('\n').next().unwrap_or("");
    last.strip_prefix("__OAOS__").map(str::to_owned)
}
/// `company_admin_context`: the single G10 organization and its longest-standing active
/// administrator.
pub fn admin_context(ctx: &Ctx) -> Option<(String, String)> {
    let rows = maint_query(
        ctx,
        "SELECT m.org_id::text || '|' || m.id::text
          FROM company.members m
          JOIN company.organizations o ON o.id = m.org_id
         WHERE m.role = 'admin' AND m.state = 'active' AND o.state = 'active'
         ORDER BY o.created_at, m.created_at, m.id LIMIT 2",
    )?;
    let mut first_org = String::new();
    let mut admin = String::new();
    for row in rows.split('\n').filter(|r| !r.is_empty()) {
        let (org, member) = row.split_once('|').unwrap_or((row, row));
        if admin.is_empty() {
            admin = member.to_owned();
        }
        if first_org.is_empty() {
            first_org = org.to_owned();
        }
        if org != first_org {
            return None;
        }
    }
    let uuid = |s: &str| {
        s.len() == 36
            && s.bytes()
                .all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase() || b == b'-')
    };
    (uuid(&first_org) && uuid(&admin)).then_some((first_org, admin))
}

pub fn env_file(ctx: &Ctx) -> String {
    format!("{}/.config/oaos-company/.env", ctx.home())
}
pub fn env_file_ok(ctx: &Ctx) -> bool {
    ctx::mode(&env_file(ctx)) == Some(0o600)
}
pub fn env_mode_ok(ctx: &Ctx) -> bool {
    ctx::mode(&format!("{}/.config/oaos-company", ctx.home())) == Some(0o700) && env_file_ok(ctx)
}

/// `systemctl [--user] is-enabled|is-active UNIT 2>/dev/null || true`
pub fn unit_state(ctx: &Ctx, user: bool, verb: &str, unit: &str) -> String {
    let mut run = ctx.cmd("systemctl");
    if user {
        run = run.arg("--user");
    }
    run.args([verb, unit]).capture().err_null().run().text()
}
pub fn user_unit_ready(ctx: &Ctx, unit: &str) -> bool {
    unit_state(ctx, true, "is-enabled", unit) == "enabled"
        && unit_state(ctx, true, "is-active", unit) == "active"
}
pub fn certbot_timer_ok(ctx: &Ctx) -> bool {
    ["certbot.timer", "snap.certbot.renew.timer"]
        .iter()
        .any(|unit| {
            unit_state(ctx, false, "is-enabled", unit) == "enabled"
                && unit_state(ctx, false, "is-active", unit) == "active"
        })
}

/// `company_phase_list c01 c02 c03` → "C01, C02 and C03".
pub fn phase_list(names: &[&str]) -> String {
    let names: Vec<String> = names.iter().map(|n| n.to_uppercase()).collect();
    let mut out = String::new();
    for (i, name) in names.iter().enumerate() {
        if i == 0 {
            out.push_str(name);
        } else if i == names.len() - 1 {
            out.push_str(&format!(" and {name}"));
        } else {
            out.push_str(&format!(", {name}"));
        }
    }
    out
}

// --- Read-back markers ---------------------------------------------------------------------

/// `company_readback FILE [psql option...]`: the `oaos-check: <name>` markers the file emitted.
pub struct Readback {
    pub names: String,
}

impl Readback {
    pub fn run(ctx: &Ctx, file: &str, options: &[String]) -> Self {
        let done = ctx
            .cmd("psql")
            .args(["-X", "-q", "-v", "ON_ERROR_STOP=1"])
            .args(options.iter().cloned())
            .arg("-f")
            .arg(file)
            .capture_all()
            .run();
        let output = String::from_utf8_lossy(done.raw()).into_owned();
        let output = output.trim_end_matches('\n');
        let mut names = Vec::new();
        for line in output.split('\n') {
            if let Some(at) = line.rfind("oaos-check: ") {
                let rest = &line[at + "oaos-check: ".len()..];
                let end = rest
                    .find(|c: char| !(c.is_ascii_lowercase() || c.is_ascii_digit() || c == '_'))
                    .unwrap_or(rest.len());
                names.push(rest[..end].to_owned());
            }
        }
        Self {
            names: names.join("\n"),
        }
    }
    pub fn passed(&self, name: &str) -> bool {
        format!("\n{}\n", self.names).contains(&format!("\n{name}\n"))
    }
}

/// The `pass`/`fail` counters of a verify function.
#[derive(Default)]
pub struct Tally {
    pub pass: u32,
    pub fail: u32,
}

impl Tally {
    /// `company_readback_line N LABEL MARKER EVIDENCE`
    pub fn line(
        &mut self,
        ctx: &Ctx,
        rb: &Readback,
        n: &str,
        label: &str,
        marker: &str,
        evidence: &str,
    ) {
        let status = if rb.passed(marker) {
            self.pass += 1;
            "PASS"
        } else {
            self.fail += 1;
            "FAIL"
        };
        ctx.out(&format!("{n:<3} {label:<24} {status:<7} {evidence}\n"));
    }
    /// `company_readback_check WIDTH LABEL MARKER...`
    pub fn check(&mut self, ctx: &Ctx, rb: &Readback, width: usize, label: &str, markers: &[&str]) {
        let ok = markers.iter().all(|m| rb.passed(m));
        self.row(ctx, width, label, ok);
    }
    /// One `LABEL PASS|FAIL` row of WIDTH, counted.
    pub fn row(&mut self, ctx: &Ctx, width: usize, label: &str, ok: bool) {
        if ok {
            self.pass += 1;
            ctx.out(&format!("{label:<width$} PASS\n"));
        } else {
            self.fail += 1;
            ctx.out(&format!("{label:<width$} FAIL\n"));
        }
    }
}

// --- C02 deployment settings and E host preflight -------------------------------------------

const SETTINGS: [&str; 10] = [
    "OAOS_COMPANY_USER",
    "OAOS_COMPANY_E_ID",
    "PGDATABASE",
    "PGHOST",
    "PGUSER",
    "OAOS_COMPANY_HTTPS_ORIGIN",
    "OAOS_COMPANY_NGINX_VHOST",
    "OAOS_COMPANY_BACKUP_DIR",
    "OAOS_COMPANY_KEY_BACKUP_DIR",
    "OAOS_COMPANY_ROLLBACK_DIR",
];

/// `company_c02_load_settings`: exports `deployment.conf` and the owner role.
pub fn load_settings(ctx: &Ctx) -> bool {
    let file = format!("{}/.config/oaos-company/deployment.conf", ctx.home());
    if !(ctx::is_file(&file) && ctx::mode(&file) == Some(0o600) && ctx::owned_by_me(&file)) {
        return false;
    }
    let text = ctx::read_text(&file).unwrap_or_default();
    let mut seen: Vec<String> = Vec::new();
    let mut lines: Vec<&str> = text.split('\n').collect();
    // `while read` skips a last line without a newline.
    lines.pop();
    for line in lines {
        let (key, value) = line.split_once('=').unwrap_or((line, ""));
        if !SETTINGS.contains(&key) {
            return false;
        }
        if seen.iter().any(|k| k == key) {
            return false;
        }
        seen.push(key.to_owned());
        ctx.export(key, value);
    }
    let set = |k: &str| !ctx.get(k).is_empty();
    if !(seen.len() == 10
        && set("OAOS_COMPANY_USER")
        && set("OAOS_COMPANY_E_ID")
        && set("PGDATABASE")
        && set("OAOS_COMPANY_NGINX_VHOST"))
    {
        return false;
    }
    let owner = ctx.get_or("OAOS_COMPANY_DB_OWNER", "oaos_company_owner");
    ctx.export("OAOS_COMPANY_DB_OWNER", &owner);
    let mut bytes = owner.bytes();
    bytes
        .next()
        .is_some_and(|b| b.is_ascii_lowercase() || b == b'_')
        && owner.len() <= 63
        && owner
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_')
}

fn c02_block(ctx: &Ctx, message: &str) -> Stop {
    ctx.warn(&format!("C02 BLOCKED: {message}"));
    BLOCKED
}

fn os_release_value(text: &str, key: &str) -> String {
    let prefix = format!("{key}=");
    text.split('\n')
        .filter_map(|line| line.strip_prefix(&prefix))
        .collect::<Vec<_>>()
        .join("\n")
        .replace('"', "")
}

fn identifier(value: &str) -> bool {
    let mut bytes = value.bytes();
    bytes
        .next()
        .is_some_and(|b| b.is_ascii_alphabetic() || b == b'_')
        && value
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'_')
}

/// `^https://[A-Za-z0-9.-]+$`
pub fn https_origin(value: &str) -> bool {
    value.strip_prefix("https://").is_some_and(|host| {
        !host.is_empty()
            && host
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b == b'.' || b == b'-')
    })
}

/// `ss -ltn` lines with a public 5432/6379/8765 listener (the awk filter of C02).
pub fn public_listener(sockets: &str) -> bool {
    sockets.split('\n').any(|line| {
        let fields: Vec<&str> = line.split_whitespace().collect();
        if fields.len() < 4 || fields[0] != "LISTEN" {
            return false;
        }
        let local = fields[3];
        let port_hit = [":5432", ":6379", ":8765"]
            .iter()
            .any(|p| local.ends_with(p));
        let loopback = ["127.0.0.1:", "[::1]:", "::1:"]
            .iter()
            .any(|p| local.starts_with(p));
        port_hit && !loopback
    })
}

/// `company_c02_preflight` (every gate `C02 BLOCKED: …`, 3).
pub fn c02_preflight(ctx: &Ctx) -> Res {
    if ctx.cmd("uname").arg("-s").capture().run().text() != "Linux" {
        return Err(c02_block(ctx, "Linux is required."));
    }
    if !ctx::readable("/etc/os-release") {
        return Err(c02_block(ctx, "Ubuntu release information is missing."));
    }
    let release = ctx::read_text("/etc/os-release").unwrap_or_default();
    let id = os_release_value(&release, "ID");
    let version = os_release_value(&release, "VERSION_ID");
    if !(id == "ubuntu" && ["20.04", "22.04", "24.04", "26.04"].contains(&version.as_str())) {
        return Err(c02_block(ctx, "Supported Ubuntu LTS is required."));
    }
    if rustix::process::geteuid().as_raw() == 0 {
        return Err(c02_block(
            ctx,
            "Run as a dedicated non-root Company account.",
        ));
    }
    let user = ctx.user();
    if ctx.get("OAOS_COMPANY_USER") != user {
        return Err(c02_block(
            ctx,
            "OAOS_COMPANY_USER must name the current dedicated account.",
        ));
    }
    let passwd = ctx
        .cmd("getent")
        .args(["passwd", &user])
        .capture()
        .run()
        .text();
    let account_home = passwd.split(':').nth(5).unwrap_or("").to_owned();
    if account_home.is_empty() || ctx.home() != account_home {
        return Err(c02_block(
            ctx,
            "HOME must be the Company account home used by systemd.",
        ));
    }
    let e_id = ctx.get("OAOS_COMPANY_E_ID");
    let e_ok = e_id.strip_prefix("E-").is_some_and(|rest| {
        !rest.is_empty()
            && rest
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
    });
    if !e_ok {
        return Err(c02_block(
            ctx,
            "Set an E instance identifier in OAOS_COMPANY_E_ID.",
        ));
    }
    if ctx.stage_status("c01") != "verified" {
        return Err(c02_block(ctx, "C01 must be verified on E."));
    }
    if !identifier(&ctx.get("PGDATABASE")) {
        return Err(c02_block(
            ctx,
            "Set E PGDATABASE to a simple database identifier.",
        ));
    }
    let host = ctx.get_or("PGHOST", "127.0.0.1");
    if !(host == "127.0.0.1" || ctx.get("PGHOST") == "localhost") {
        return Err(c02_block(ctx, "PostgreSQL must use loopback."));
    }
    let pguser = ctx.get("PGUSER");
    if !(pguser.is_empty() || identifier(&pguser)) {
        return Err(c02_block(ctx, "PGUSER must be a simple role identifier."));
    }
    if !https_origin(&ctx.get("OAOS_COMPANY_HTTPS_ORIGIN")) {
        return Err(c02_block(ctx, "Set an existing HTTPS origin."));
    }
    let backup = ctx.get("OAOS_COMPANY_BACKUP_DIR");
    let keys = ctx.get("OAOS_COMPANY_KEY_BACKUP_DIR");
    let rollback = ctx.get("OAOS_COMPANY_ROLLBACK_DIR");
    let vhost = ctx.get("OAOS_COMPANY_NGINX_VHOST");
    for path in [&backup, &keys, &rollback, &vhost] {
        if !valid_path(path) {
            return Err(c02_block(
                ctx,
                "Set absolute backup, key backup, rollback and nginx vhost paths.",
            ));
        }
    }
    let dir_ok = |p: &str| ctx::is_dir(p) && ctx::writable(p);
    if !(dir_ok(&backup) && dir_ok(&keys) && dir_ok(&rollback) && ctx::is_file(&vhost)) {
        return Err(c02_block(
            ctx,
            "Backup/rollback paths must exist and be writable; TLS vhost must exist.",
        ));
    }
    if backup == keys || backup == rollback || keys == rollback {
        return Err(c02_block(
            ctx,
            "Backup, key backup and rollback need separate directories.",
        ));
    }
    if [&backup, &keys, &rollback]
        .iter()
        .any(|p| ctx::mode(p) != Some(0o700))
    {
        return Err(c02_block(
            ctx,
            "Backup and rollback directories require mode 0700.",
        ));
    }
    let tools = [
        "systemctl",
        "loginctl",
        "nginx",
        "openssl",
        "pg_dump",
        "pg_restore",
        "runuser",
        "python3",
        "ss",
        "curl",
    ];
    if !tools.iter().all(|t| ctx.have(t)) {
        return Err(c02_block(
            ctx,
            "Required Project host commands are missing.",
        ));
    }
    if !ctx
        .cmd("systemctl")
        .args(["--user", "show-environment"])
        .quiet()
        .run()
        .ok()
    {
        return Err(c02_block(ctx, "systemd user manager is unavailable."));
    }
    if !ctx.cmd("true").root().quiet().run().ok() {
        return Err(c02_block(
            ctx,
            "Non-interactive root access for nginx and linger is required.",
        ));
    }
    let sockets = ctx.cmd("ss").arg("-ltn").capture().err_null().run();
    if !sockets.ok() {
        return Err(c02_block(ctx, "Cannot inspect listening sockets."));
    }
    if public_listener(&sockets.text()) {
        return Err(c02_block(
            ctx,
            "DB, Redis or Company port is publicly bound.",
        ));
    }
    let gateway = ctx
        .cmd("systemctl")
        .args([
            "--user",
            "list-unit-files",
            "hermes-gateway.service",
            "--no-legend",
        ])
        .capture()
        .err_null()
        .run();
    if gateway.text().contains("hermes-gateway.service") {
        return Err(c02_block(
            ctx,
            "Company account must be separate from the gateway account.",
        ));
    }
    if !certbot_timer_ok(ctx) {
        return Err(c02_block(
            ctx,
            "Certificate renewal timer is not enabled and active.",
        ));
    }
    let origin = ctx.get("OAOS_COMPANY_HTTPS_ORIGIN");
    let host = origin.trim_start_matches("https://");
    if !cert_ok(ctx, host) {
        return Err(c02_block(
            ctx,
            "TLS certificate is missing or expires within 30 days.",
        ));
    }
    if !ctx::readable("/proc/sys/kernel/random/boot_id") {
        return Err(c02_block(ctx, "Boot ID is unavailable."));
    }
    Ok(())
}

/// `run_root openssl x509 -checkend 2592000 -noout -in CERT >/dev/null 2>&1`
pub fn cert_ok(ctx: &Ctx, host: &str) -> bool {
    ctx.cmd("openssl")
        .args(["x509", "-checkend", "2592000", "-noout", "-in"])
        .arg(format!("/etc/letsencrypt/live/{host}/fullchain.pem"))
        .root()
        .quiet()
        .run()
        .ok()
}

// --- Phase skeleton (stage.sh) --------------------------------------------------------------

/// `company_stage_label`: "C03", or "Integration" for the adapters.
pub fn label(phase: &str) -> String {
    if phase == "adapters" {
        "Integration".into()
    } else {
        phase.to_uppercase()
    }
}
/// `company_stage_block PHASE MESSAGE`
pub fn block(ctx: &Ctx, phase: &str, message: &str) -> Stop {
    ctx.warn(&format!("{} BLOCKED: {message}", label(phase)));
    BLOCKED
}

/// `company_stage_ready PHASE DEP...`
pub fn stage_ready(ctx: &Ctx, phase: &str, deps: &[&str]) -> Res {
    for dep in deps {
        if ctx.stage_status(dep) != "verified" {
            return Err(block(
                ctx,
                phase,
                &format!("{} must be verified on E.", phase_list(deps)),
            ));
        }
    }
    if !load_settings(ctx) {
        return Err(block(ctx, phase, "C02 E deployment settings are invalid."));
    }
    if c02_preflight(ctx).is_err() {
        return Err(BLOCKED);
    }
    ctx.export("PGHOSTADDR", "127.0.0.1");
    ctx.export("PGCONNECT_TIMEOUT", &ctx.get_or("PGCONNECT_TIMEOUT", "5"));
    if !(ctx.have("psql") && ctx.have("pg_dump") && ctx.have("sha256sum") && ctx.have("python3")) {
        return Err(block(
            ctx,
            phase,
            "PostgreSQL tools and Python are required.",
        ));
    }
    let ready = ctx
        .cmd("psql")
        .args([
            "-X",
            "-q",
            "-A",
            "-t",
            "-v",
            "ON_ERROR_STOP=1",
            "-c",
            "SELECT 1",
        ])
        .capture()
        .err_null()
        .run();
    if !ready.ok() {
        return Err(block(ctx, phase, "E database connection failed."));
    }
    if ready.text() != "1" {
        return Err(block(ctx, phase, "E database did not answer."));
    }
    let role = role_safe(ctx);
    let Some(role) = role else {
        return Err(block(ctx, phase, "database role check failed."));
    };
    if role != "t" {
        return Err(block(ctx, phase, "database role bypasses RLS."));
    }
    if !db_jobs_ensure(ctx) {
        return Err(block(
            ctx,
            phase,
            "database job roles or their password file could not be prepared.",
        ));
    }
    Ok(())
}

/// `SELECT NOT (rolsuper OR rolbypassrls) FROM pg_roles WHERE rolname = current_user`
pub fn role_safe(ctx: &Ctx) -> Option<String> {
    let done = ctx
        .cmd("psql")
        .args([
            "-X",
            "-q",
            "-A",
            "-t",
            "-v",
            "ON_ERROR_STOP=1",
            "-c",
            "SELECT NOT (rolsuper OR rolbypassrls) FROM pg_roles WHERE rolname = current_user",
        ])
        .capture()
        .err_null()
        .run();
    done.ok().then(|| done.text())
}

/// Result of `company_stage_migrate`.
pub struct Migrated {
    pub applied: bool,
    pub snapshot: String,
}

/// `bash migrate.sh --check --through N >/dev/null 2>&1`
pub fn migrate_check(ctx: &Ctx, through: u32) -> i32 {
    ctx.quietly(|| schema::child(ctx, true, through))
}

/// `company_stage_migrate PHASE THROUGH`
pub fn stage_migrate(ctx: &Ctx, phase: &str, through: u32) -> Res<Migrated> {
    let label = label(phase);
    match migrate_check(ctx, through) {
        0 => {
            ctx.info(&format!(
                "{label} migration checksum confirmed; no database change needed."
            ));
            return Ok(Migrated {
                applied: false,
                snapshot: String::new(),
            });
        }
        3 => {}
        _ => {
            ctx.warn(&format!(
                "{label} migration history or checksum is invalid."
            ));
            return Err(FAILED);
        }
    }
    if !maint_socket_ok(ctx) {
        return Err(block(
            ctx,
            phase,
            "local PostgreSQL backup socket or port is invalid.",
        ));
    }
    let Some(snapshot) = ctx::mktemp_dir(&format!(
        "{}/{phase}-{}.XXXXXX",
        ctx.get("OAOS_COMPANY_ROLLBACK_DIR"),
        ctx.utc_stamp()
    )) else {
        return Err(FAILED);
    };
    ctx::chmod(&snapshot, 0o700);
    if !maint_dump(ctx, &format!("{snapshot}/company.dump")) {
        return Err(block(ctx, phase, "E database backup failed or is empty."));
    }
    if schema::child(ctx, false, through) != 0 {
        return Err(FAILED);
    }
    Ok(Migrated {
        applied: true,
        snapshot,
    })
}

/// `company_stage_apply PHASE THROUGH DEP...`
pub fn stage_apply(ctx: &Ctx, phase: &str, through: u32, deps: &[&str]) -> Res<Migrated> {
    stage_ready(ctx, phase, deps)?;
    stage_migrate(ctx, phase, through)
}

/// `company_db_runtime_boundary` (migrations 013, 022+).
pub fn runtime_boundary(ctx: &Ctx) -> bool {
    let done = ctx
        .cmd("psql")
        .args([
            "-X",
            "-q",
            "-A",
            "-t",
            "-v",
            "ON_ERROR_STOP=1",
            "-c",
            RUNTIME_BOUNDARY,
        ])
        .capture()
        .err_null()
        .run();
    done.ok() && done.text() == "t"
}

const RUNTIME_BOUNDARY: &str = "
    SELECT NOT EXISTS (
             SELECT 1 FROM pg_class c JOIN pg_namespace n ON n.oid = c.relnamespace
              WHERE n.nspname = 'company' AND pg_has_role(current_user, c.relowner, 'MEMBER'))
       AND NOT EXISTS (
             SELECT 1 FROM pg_proc p JOIN pg_namespace n ON n.oid = p.pronamespace
              WHERE n.nspname = 'company' AND pg_has_role(current_user, p.proowner, 'MEMBER'))
       AND NOT pg_has_role(current_user,
             (SELECT nspowner FROM pg_namespace WHERE nspname = 'company'), 'MEMBER')
       AND NOT has_schema_privilege('company', 'CREATE')
       AND has_table_privilege('company.audit_events', 'SELECT')
       AND has_table_privilege('company.audit_events', 'INSERT')
       AND NOT has_table_privilege('company.audit_events', 'UPDATE')
       AND NOT has_table_privilege('company.audit_events', 'DELETE')
       AND NOT has_table_privilege('company.audit_events', 'TRUNCATE')
       AND NOT has_table_privilege('company.schema_migrations', 'INSERT')
       AND NOT EXISTS (
             SELECT 1 FROM pg_class c JOIN pg_namespace n ON n.oid = c.relnamespace
              WHERE n.nspname = 'company' AND c.relkind IN ('r', 'p')
                AND has_table_privilege(c.oid, 'TRUNCATE'))
       AND NOT EXISTS (
             SELECT 1 FROM pg_proc p JOIN pg_namespace n ON n.oid = p.pronamespace
               JOIN pg_roles r ON r.oid = p.proowner
              WHERE n.nspname = 'company' AND p.prosecdef
                AND (p.proname NOT LIKE 'console\\_%' OR EXISTS (
                       SELECT 1 FROM company.schema_migrations WHERE version = 22))
                AND (r.rolsuper OR r.rolcanlogin
                     OR has_schema_privilege(p.proowner, n.oid, 'CREATE')
                     OR has_database_privilege(p.proowner, current_database(), 'CREATE')
                     OR pg_has_role(p.proowner, n.nspowner, 'MEMBER')))";

/// `company_db_job_roles_ok` (O7, db-jobs.sql + 023).
pub fn job_roles_ok(ctx: &Ctx) -> bool {
    let done = ctx
        .cmd("psql")
        .args([
            "-X",
            "-q",
            "-A",
            "-t",
            "-v",
            "ON_ERROR_STOP=1",
            "-c",
            JOB_ROLES,
        ])
        .capture()
        .err_null()
        .run();
    done.ok() && done.text() == "t"
}

const JOB_ROLES: &str = "
    SELECT COALESCE((SELECT rolcanlogin AND rolbypassrls AND NOT rolsuper AND NOT rolcreatedb
                        AND NOT rolcreaterole AND NOT rolreplication
                       FROM pg_roles WHERE rolname = 'oaos_company_backup'), false)
       AND COALESCE((SELECT NOT rolcanlogin AND rolbypassrls AND NOT rolsuper AND NOT rolcreatedb
                        AND NOT rolcreaterole
                       FROM pg_roles WHERE rolname = 'oaos_company_maintenance'), false)
       AND COALESCE((SELECT rolcanlogin AND NOT rolbypassrls AND NOT rolsuper AND NOT rolcreatedb
                        AND NOT rolcreaterole
                       FROM pg_roles WHERE rolname = 'oaos_company_maint'), false)
       AND has_table_privilege('oaos_company_backup', 'company.audit_events', 'SELECT')
       AND NOT EXISTS (
             SELECT 1 FROM pg_class c JOIN pg_namespace n ON n.oid = c.relnamespace
              WHERE n.nspname = 'company' AND c.relkind IN ('r', 'p')
                AND (has_table_privilege('oaos_company_backup', c.oid, 'INSERT, UPDATE, DELETE, TRUNCATE')
                     OR has_table_privilege('oaos_company_maint', c.oid,
                          'SELECT, INSERT, UPDATE, DELETE, TRUNCATE')))
       AND NOT EXISTS (
             SELECT 1 FROM pg_auth_members m
              WHERE m.member IN (SELECT oid FROM pg_roles WHERE rolname IN
                      ('oaos_company_backup', 'oaos_company_maintenance', 'oaos_company_maint'))
                AND m.roleid::regrole::text <> 'pg_read_all_data')
       AND NOT has_schema_privilege('oaos_company_maintenance', 'company', 'CREATE')
       AND NOT has_database_privilege('oaos_company_maintenance', current_database(), 'CREATE')
       AND NOT has_schema_privilege('oaos_company_backup', 'company', 'CREATE')
       AND NOT has_schema_privilege('oaos_company_maint', 'company', 'CREATE')
       AND has_function_privilege('oaos_company_maint',
             'company.maintenance_purge(integer, integer)', 'EXECUTE')
       AND NOT has_function_privilege('oaos_company_runtime',
             'company.maintenance_purge(integer, integer)', 'EXECUTE')
       AND (SELECT proowner::regrole::text = 'oaos_company_maintenance' AND prosecdef
              FROM pg_proc WHERE oid = 'company.maintenance_purge(integer, integer)'::regprocedure)";

/// `company_job_passfile_ok`
pub fn job_passfile_ok(ctx: &Ctx) -> bool {
    let file = db_jobs_passfile(ctx);
    ctx::is_file(&file)
        && !ctx::is_link(&file)
        && ctx::mode(&file) == Some(0o600)
        && ctx::owned_by_me(&file)
}
/// `company_c02_backup_hardened`
pub fn backup_hardened(ctx: &Ctx) -> bool {
    let home = ctx.home();
    job_unit_hardened(
        &format!("{home}/.config/systemd/user/oaos-company-backup.service"),
        &format!("{home}/.local/lib/oaos-company/backup.sh"),
    ) && job_passfile_ok(ctx)
}
