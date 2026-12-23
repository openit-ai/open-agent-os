// SPDX-License-Identifier: BUSL-1.1
// Company edition: see LICENSE-COMPANY at the repository root.
//! `editions/company/stages/c01.sh` … `c20.sh` and `adapters.sh`: each `company_<phase>_apply`
//! (Ok = applied, `Code(3)` = blocked, other = failed, `Die` = ERROR and exit 1). Messages,
//! files, units and external calls are those of the Shell (docs/spec/company-stages.md §4).

use std::sync::LazyLock;

use regex::Regex;

use super::common::{self, Migrated, maint_query, sql, sql_value, stage_ready};
use super::ctx::{self, BLOCKED, Ctx, FAILED, Res, Stop};
use super::schema;

fn re(pattern: &str) -> Regex {
    Regex::new(pattern).unwrap_or_else(|_| unreachable!())
}

fn blocked(ctx: &Ctx, message: &str) -> Stop {
    ctx.warn(message);
    BLOCKED
}
fn failed(ctx: &Ctx, message: &str) -> Stop {
    ctx.warn(message);
    FAILED
}
fn ok_or(cond: bool, stop: Stop) -> Res {
    if cond { Ok(()) } else { Err(stop) }
}

pub fn config_dir(ctx: &Ctx) -> String {
    format!("{}/.config/oaos-company", ctx.home())
}
pub fn unit_dir(ctx: &Ctx) -> String {
    format!("{}/.config/systemd/user", ctx.home())
}
pub fn app_dir(ctx: &Ctx) -> String {
    format!("{}/.local/lib/oaos-company", ctx.home())
}

/// `systemctl --user VERB ARGS...`
fn user_systemctl(ctx: &Ctx, args: &[&str]) -> ctx::Done {
    ctx.cmd("systemctl")
        .arg("--user")
        .args(args.iter().copied())
        .run()
}

/// `read -r org admin < <(company_admin_context)`
fn admin(ctx: &Ctx) -> Option<(String, String)> {
    common::admin_context(ctx)
}

// --- C01 -----------------------------------------------------------------------------------

/// `company_c01_project_ready`
pub fn c01_project_ready(ctx: &Ctx, note: &mut String) -> Res {
    let file = format!("{}/.oaos-install/state.json", ctx.home());
    if !ctx::is_file(&file) {
        *note = "Project installation state is missing".into();
        ctx.warn("Project installation state is missing.");
        return Err(BLOCKED);
    }
    let ready = ctx::read_text(&file)
        .and_then(|text| serde_json::from_str::<serde_json::Value>(&text).ok())
        .is_some_and(|state| {
            let editions = state.get("editions").filter(|e| !e.is_null());
            let stages = match editions {
                Some(serde_json::Value::Object(map)) if map.contains_key("project") => {
                    map.get("project").and_then(|p| p.get("stages")).cloned()
                }
                Some(serde_json::Value::Object(_)) | None => {
                    if state.get("edition").and_then(|e| e.as_str()) == Some("project") {
                        state.get("stages").cloned()
                    } else {
                        None
                    }
                }
                Some(_) => return false,
            };
            let status = |name: &str| {
                stages
                    .as_ref()
                    .and_then(|s| s.get(name))
                    .and_then(|s| s.get("status"))
                    .and_then(|s| s.as_str())
                    .map(str::to_owned)
            };
            status("stack").as_deref() == Some("done")
                && matches!(status("verify").as_deref(), Some("verified" | "done"))
        });
    if !ready {
        *note = "Project stack or verification is pending".into();
        ctx.warn("Project stack and verification must be done first.");
        return Err(BLOCKED);
    }
    Ok(())
}

pub fn c01(ctx: &Ctx, note: &mut String) -> Res {
    c01_project_ready(ctx, note)?;
    if common::migrate_check(ctx, 1) == 3 {
        let rollback = ctx.get("OAOS_COMPANY_ROLLBACK_DIR");
        if !common::valid_path(&rollback)
            || !ctx::is_dir(&rollback)
            || !ctx::writable(&rollback)
            || ctx::mode(&rollback) != Some(0o700)
        {
            *note = "Pre-migration backup directory is missing".into();
            ctx.warn(
                "Set OAOS_COMPANY_ROLLBACK_DIR to an existing 0700 directory for the C01 rollback dump.",
            );
            return Err(BLOCKED);
        }
        let Some(snapshot) = ctx::mktemp_dir(&format!("{rollback}/c01-{}.XXXXXX", ctx.utc_stamp()))
        else {
            return Err(ctx.die("Cannot create the C01 rollback snapshot."));
        };
        ctx::chmod(&snapshot, 0o700);
        let database = ctx.get("PGDATABASE");
        let identifier = re(r"^[A-Za-z_][A-Za-z0-9_]*$").is_match(&database);
        if !identifier
            || !common::maint_socket_ok(ctx)
            || !common::maint_dump(ctx, &format!("{snapshot}/company.dump"))
        {
            *note = "Pre-migration E database backup failed".into();
            ctx.warn("c01 blocked: the pre-migration E database backup failed or is empty.");
            return Err(BLOCKED);
        }
    }
    match schema::child(ctx, false, 1) {
        0 => {
            ctx.info("c01 applied; run company-verify --phase c01 --read-back on E.");
            Ok(())
        }
        3 => {
            *note = "Database prerequisite unavailable".into();
            ctx.warn("c01 blocked.");
            Err(BLOCKED)
        }
        code => {
            *note = "Migration failed; inspect database safely".into();
            ctx.warn("c01 failed.");
            Err(Stop::Code(code))
        }
    }
}

// --- C02 -----------------------------------------------------------------------------------

/// `company_c02_write_vhost VHOST SOURCE`
fn write_vhost(ctx: &Ctx, vhost: &str, source: &str) -> bool {
    if ctx::writable(vhost) {
        ctx::copy(source, vhost, false)
    } else {
        ctx.cmd("cp").args(["--", source, vhost]).root().run().ok()
    }
}

fn reload_nginx_quiet(ctx: &Ctx) {
    let _ = ctx
        .cmd("systemctl")
        .args(["reload", "nginx"])
        .root()
        .quiet()
        .run();
}

pub fn c02(ctx: &Ctx) -> Res {
    if common::c02_preflight(ctx).is_err() {
        return Err(BLOCKED);
    }
    let config = config_dir(ctx);
    let units = unit_dir(ctx);
    let app = app_dir(ctx);
    let stamp = ctx.utc_stamp();
    let Some(snapshot) = ctx::mktemp_dir(&format!(
        "{}/c02-{stamp}.XXXXXX",
        ctx.get("OAOS_COMPANY_ROLLBACK_DIR")
    )) else {
        return Err(FAILED);
    };
    let dump = format!("{snapshot}/company.dump");
    if !ctx::exists(&dump) {
        if !common::maint_socket_ok(ctx) {
            return Err(blocked(
                ctx,
                "Local PostgreSQL backup socket or port is invalid.",
            ));
        }
        if !common::maint_dump(ctx, &dump) {
            return Err(blocked(
                ctx,
                "Pre-install E database backup failed or is empty.",
            ));
        }
    }
    ctx::chmod(&dump, 0o600);
    let vhost = ctx.get("OAOS_COMPANY_NGINX_VHOST");
    ok_or(
        ctx::copy(&vhost, &format!("{snapshot}/nginx.conf"), false),
        FAILED,
    )?;
    let env = format!("{config}/.env");
    if ctx::is_file(&env) {
        ok_or(
            ctx::copy(&env, &format!("{snapshot}/company.env"), true),
            FAILED,
        )?;
    }
    let state = ctx.state_file();
    if ctx::is_file(&state) {
        ok_or(
            ctx::copy(&state, &format!("{snapshot}/company-state.json"), true),
            FAILED,
        )?;
    }
    for existing in [
        format!("{units}/oaos-company.service"),
        format!("{units}/oaos-company-backup.service"),
        format!("{units}/oaos-company-backup.timer"),
        format!("{app}/health.py"),
        format!("{app}/backup.sh"),
        format!("{config}/instance-id"),
        format!("{config}/initial-boot-id"),
        format!("{config}/deployment.conf"),
    ] {
        if ctx::exists(&existing) {
            let name = existing.rsplit('/').next().unwrap_or("");
            ok_or(
                ctx::copy(&existing, &format!("{snapshot}/{name}"), true),
                FAILED,
            )?;
        }
    }
    ok_or(
        ctx::install_dir(&config, 0o700) && ctx::install_dir(&app, 0o700),
        FAILED,
    )?;
    ok_or(ctx::install_dir(&units, 0o700), FAILED)?;
    let database = ctx.get("PGDATABASE");
    if ctx::exists(&env) {
        let text = ctx::read_text(&env).unwrap_or_default();
        if !text
            .split('\n')
            .any(|l| l == format!("PGDATABASE={database}"))
        {
            return Err(blocked(
                ctx,
                "Existing Company environment targets a different database.",
            ));
        }
    } else {
        let mut text = format!(
            "PGDATABASE={database}\nPGHOST={}\nOAOS_COMPANY_BACKUP_DIR={}\nOAOS_COMPANY_KEY_BACKUP_DIR={}\n",
            ctx.get_or("PGHOST", "127.0.0.1"),
            ctx.get("OAOS_COMPANY_BACKUP_DIR"),
            ctx.get("OAOS_COMPANY_KEY_BACKUP_DIR")
        );
        for (name, key) in [
            ("PGUSER", "PGUSER"),
            ("OAOS_COMPANY_PG_SOCKET_DIR", "OAOS_COMPANY_PG_SOCKET_DIR"),
            ("PGPORT", "PGPORT"),
        ] {
            let value = ctx.get(key);
            if !value.is_empty() {
                text.push_str(&format!("{name}={value}\n"));
            }
        }
        ok_or(ctx::write_private(&env, &text), FAILED)?;
    }
    let e_id = ctx.get("OAOS_COMPANY_E_ID");
    let instance = format!("{config}/instance-id");
    if ctx::exists(&instance) {
        let current = ctx::read_text(&instance).unwrap_or_default();
        if current.trim_end_matches('\n') != e_id {
            return Err(blocked(
                ctx,
                "Company environment belongs to another E instance.",
            ));
        }
    } else {
        ok_or(ctx::write_private(&instance, &format!("{e_id}\n")), FAILED)?;
    }
    let settings = format!("{config}/deployment.conf");
    let desired = format!(
        "OAOS_COMPANY_USER={}\nOAOS_COMPANY_E_ID={e_id}\nPGDATABASE={database}\nPGHOST={}\nPGUSER={}\nOAOS_COMPANY_HTTPS_ORIGIN={}\nOAOS_COMPANY_NGINX_VHOST={vhost}\nOAOS_COMPANY_BACKUP_DIR={}\nOAOS_COMPANY_KEY_BACKUP_DIR={}\nOAOS_COMPANY_ROLLBACK_DIR={}\n",
        ctx.get("OAOS_COMPANY_USER"),
        ctx.get_or("PGHOST", "127.0.0.1"),
        ctx.get("PGUSER"),
        ctx.get("OAOS_COMPANY_HTTPS_ORIGIN"),
        ctx.get("OAOS_COMPANY_BACKUP_DIR"),
        ctx.get("OAOS_COMPANY_KEY_BACKUP_DIR"),
        ctx.get("OAOS_COMPANY_ROLLBACK_DIR"),
    );
    if ctx::exists(&settings) {
        if ctx::read_text(&settings).as_deref() != Some(desired.as_str()) {
            return Err(blocked(
                ctx,
                "Existing E deployment settings differ; manual review required.",
            ));
        }
    } else {
        ok_or(
            ctx::write_private(&settings, &desired) && ctx::chmod(&settings, 0o600),
            FAILED,
        )?;
    }
    ctx::chmod(&settings, 0o600);
    ctx::chmod(&instance, 0o600);
    ctx::chmod(&config, 0o700);
    ctx::chmod(&env, 0o600);
    if !(ctx::mode(&config) == Some(0o700)
        && ctx::mode(&env) == Some(0o600)
        && ctx::owned_by_me(&env))
    {
        return Err(failed(
            ctx,
            "Company environment permissions failed read-back.",
        ));
    }
    ok_or(
        ctx::install_file(
            &ctx.path("editions/company/app/health.py"),
            &format!("{app}/health.py"),
            0o700,
        ),
        FAILED,
    )?;
    ok_or(
        ctx::install_file(
            &ctx.path("editions/company/app/backup.sh"),
            &format!("{app}/backup.sh"),
            0o700,
        ),
        FAILED,
    )?;
    let service = format!("{units}/oaos-company.service");
    ctx::write_text(
        &service,
        &format!(
            "[Unit]\nDescription=OAOS Company C02 health service (application added by later phases)\nAfter=network.target\n\n[Service]\nType=simple\nEnvironmentFile={config}/.env\nExecStart=/usr/bin/python3 {app}/health.py\nRestart=on-failure\nUMask=0077\nNoNewPrivileges=yes\n\n[Install]\nWantedBy=default.target\n"
        ),
    );
    if !common::db_jobs_ensure(ctx) {
        return Err(blocked(
            ctx,
            "C02 BLOCKED: database job roles or their password file could not be prepared.",
        ));
    }
    let writable = format!(
        "{} {}",
        ctx.get("OAOS_COMPANY_BACKUP_DIR"),
        ctx.get("OAOS_COMPANY_KEY_BACKUP_DIR")
    );
    let backup_service = format!("{units}/oaos-company-backup.service");
    ctx::write_text(
        &backup_service,
        &format!(
            "[Unit]\nDescription=OAOS Company daily E backup\n\n[Service]\nType=oneshot\nEnvironmentFile={config}/.env\nExecStart={app}/backup.sh\nUMask=0077\n{}\n",
            common::job_unit_hardening(Some(&writable)).join("\n")
        ),
    );
    let backup_timer = format!("{units}/oaos-company-backup.timer");
    ctx::write_text(
        &backup_timer,
        "[Unit]\nDescription=OAOS Company daily E backup timer\n\n[Timer]\nOnCalendar=*-*-* 03:00:00\nPersistent=true\nUnit=oaos-company-backup.service\n\n[Install]\nWantedBy=timers.target\n",
    );
    for unit in [&service, &backup_service, &backup_timer] {
        ctx::chmod(unit, 0o600);
    }
    ok_or(user_systemctl(ctx, &["daemon-reload"]).ok(), FAILED)?;
    ok_or(
        ctx.cmd("systemctl")
            .args([
                "--user",
                "enable",
                "--now",
                "oaos-company.service",
                "oaos-company-backup.timer",
            ])
            .out_null()
            .run()
            .ok(),
        FAILED,
    )?;
    for unit in ["oaos-company.service", "oaos-company-backup.timer"] {
        let enabled = ctx
            .cmd("systemctl")
            .args(["--user", "is-enabled", unit])
            .capture()
            .run()
            .text();
        let ready = enabled == "enabled"
            && ctx
                .cmd("systemctl")
                .args(["--user", "is-active", unit])
                .capture()
                .run()
                .text()
                == "active";
        if !ready {
            return Err(failed(
                ctx,
                &format!("{unit} did not become enabled and active."),
            ));
        }
    }
    let user = ctx.user();
    let linger = |hidden: bool| {
        let run = ctx
            .cmd("loginctl")
            .args(["show-user", &user, "-p", "Linger", "--value"])
            .capture();
        if hidden { run.err_null() } else { run }.run().text()
    };
    if linger(true) != "yes"
        && !ctx
            .cmd("loginctl")
            .args(["enable-linger", &user])
            .root()
            .out_null()
            .run()
            .ok()
    {
        return Err(BLOCKED);
    }
    if linger(false) != "yes" {
        return Err(blocked(ctx, "Linger enable read-back failed."));
    }
    let origin = ctx.get("OAOS_COMPANY_HTTPS_ORIGIN");
    let Some(patched) = ctx::mktemp_file(ctx) else {
        return Err(FAILED);
    };
    let Ok(out) = std::fs::File::create(&patched) else {
        return Err(FAILED);
    };
    if !ctx
        .cmd("python3")
        .arg(ctx.path("editions/company/app/nginx-paths.py"))
        .args([vhost.as_str(), origin.as_str()])
        .out_file(out)
        .run()
        .ok()
    {
        let _ = std::fs::remove_file(&patched);
        return Err(BLOCKED);
    }
    let original = format!("{snapshot}/nginx.conf");
    if !ctx::same_content(&patched, &vhost) {
        if !write_vhost(ctx, &vhost, &patched) {
            let _ = std::fs::remove_file(&patched);
            return Err(FAILED);
        }
        if !ctx.cmd("nginx").arg("-t").root().quiet().run().ok() {
            let _ = write_vhost(ctx, &vhost, &original);
            let _ = std::fs::remove_file(&patched);
            return Err(failed(ctx, "nginx syntax failed; original vhost restored."));
        }
        if !ctx
            .cmd("systemctl")
            .args(["reload", "nginx"])
            .root()
            .out_null()
            .run()
            .ok()
        {
            let _ = write_vhost(ctx, &vhost, &original);
            reload_nginx_quiet(ctx);
            let _ = std::fs::remove_file(&patched);
            return Err(failed(ctx, "nginx reload failed; original vhost restored."));
        }
    }
    let _ = std::fs::remove_file(&patched);
    let host = origin.trim_start_matches("https://").to_owned();
    if !https_health(ctx, &host, &origin) {
        let _ = write_vhost(ctx, &vhost, &original);
        reload_nginx_quiet(ctx);
        return Err(failed(
            ctx,
            "Company HTTPS health failed; original vhost restored.",
        ));
    }
    if !common::cert_ok(ctx, &host) {
        return Err(blocked(
            ctx,
            "TLS certificate is missing or expires within 30 days.",
        ));
    }
    if !common::certbot_timer_ok(ctx) {
        return Err(BLOCKED);
    }
    let boot = format!("{config}/initial-boot-id");
    if !ctx::exists(&boot) {
        ctx::copy("/proc/sys/kernel/random/boot_id", &boot, false);
        ctx::chmod(&boot, 0o600);
    }
    ctx.info(
        "C02 resources applied. Run E read-back after a safe reboot; snapshot retained in rollback directory.",
    );
    Ok(())
}

/// The Company health payload through this instance's nginx (`--resolve host:443:127.0.0.1`).
pub fn https_health(ctx: &Ctx, host: &str, origin: &str) -> bool {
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
    (body.ok() || !body.text().is_empty()) && strip_crlf(&body.text()) == "ok"
}

/// `${body//[$'\r\n']/}`
pub fn strip_crlf(text: &str) -> String {
    text.replace(['\r', '\n'], "")
}

// --- C03-C08 -------------------------------------------------------------------------------

fn migrated_info(ctx: &Ctx, migrated: &Migrated, message: &str) {
    if migrated.applied {
        ctx.info(message);
    }
}

pub fn c03(ctx: &Ctx) -> Res {
    let m = common::stage_apply(ctx, "c03", 2, &["c01", "c02"])?;
    migrated_info(ctx, &m, "C03 migration applied; run E mapping read-back.");
    Ok(())
}
pub fn c04(ctx: &Ctx) -> Res {
    let m = common::stage_apply(ctx, "c04", 3, &["c01", "c02", "c03"])?;
    migrated_info(ctx, &m, "C04 migration applied; run E assistant read-back.");
    Ok(())
}
pub fn c05(ctx: &Ctx) -> Res {
    stage_ready(ctx, "c05", &["c01", "c02", "c03", "c04"])?;
    if common::company_bin(ctx, "vault ensure-key").is_none()
        && !ctx
            .cmd("python3")
            .args([
                "-c",
                "from cryptography.hazmat.primitives.ciphers.aead import AESGCM",
            ])
            .err_null()
            .run()
            .ok()
    {
        return Err(blocked(
            ctx,
            "C05 BLOCKED: Python cryptography AES-GCM is unavailable.",
        ));
    }
    let env = common::env_file(ctx);
    if !ctx::is_file(&env) {
        return Err(blocked(
            ctx,
            "C05 BLOCKED: Company EnvironmentFile is missing.",
        ));
    }
    let m = common::stage_migrate(ctx, "c05", 4)?;
    if !m.applied {
        ok_or(common::vault(ctx, &["check-key", &env]).run().ok(), BLOCKED)?;
        ctx.info("C05 vault key confirmed.");
        return Ok(());
    }
    ok_or(
        common::vault(ctx, &["ensure-key", &env]).run().ok(),
        BLOCKED,
    )?;
    let Some(snapshot) = ctx::mktemp_dir(&format!(
        "{}/c05-{}.XXXXXX",
        ctx.get("OAOS_COMPANY_KEY_BACKUP_DIR"),
        ctx.utc_stamp()
    )) else {
        return Err(FAILED);
    };
    ctx::chmod(&snapshot, 0o700);
    let copy = format!("{snapshot}/company.env");
    let Some(text) = std::fs::read(&env).ok() else {
        return Err(FAILED);
    };
    ok_or(
        ctx::write_private(&copy, &String::from_utf8_lossy(&text))
            || std::fs::write(&copy, &text).is_ok(),
        FAILED,
    )?;
    let _ = std::fs::write(&copy, &text);
    ctx::chmod(&copy, 0o600);
    ctx.info("C05 migration applied; run E personal credential read-back.");
    Ok(())
}
pub fn c06(ctx: &Ctx) -> Res {
    let m = common::stage_apply(ctx, "c06", 6, &["c01", "c02", "c03", "c04", "c05"])?;
    migrated_info(
        ctx,
        &m,
        "C06 identity isolation migration applied; run E identity read-back.",
    );
    Ok(())
}
pub fn c07(ctx: &Ctx) -> Res {
    let m = common::stage_apply(ctx, "c07", 8, &["c01", "c02", "c03", "c04", "c05", "c06"])?;
    migrated_info(
        ctx,
        &m,
        "C07 policy, JIT approval and audit migration applied; run E policy read-back.",
    );
    Ok(())
}
pub fn c08(ctx: &Ctx) -> Res {
    let m = common::stage_apply(ctx, "c08", 9, &["c01", "c02", "c03", "c04", "c05", "c06"])?;
    migrated_info(
        ctx,
        &m,
        "C08 ACL search migration applied; run E search read-back.",
    );
    Ok(())
}

// --- C09, C10 ------------------------------------------------------------------------------

fn console_unit(
    description: &str,
    config: &str,
    exec_start: &str,
    extra_env: Option<&str>,
    private_tmp: bool,
) -> String {
    let mut text = format!(
        "[Unit]\nDescription={description}\nAfter=network.target\n\n[Service]\nType=simple\nEnvironmentFile={config}/.env\n"
    );
    if let Some(line) = extra_env {
        text.push_str(line);
        text.push('\n');
    }
    text.push_str(&format!(
        "ExecStart={exec_start}\nRestart=on-failure\nUMask=0077\nNoNewPrivileges=yes\n"
    ));
    if private_tmp {
        text.push_str("PrivateTmp=yes\n");
    }
    text.push_str("\n[Install]\nWantedBy=default.target\n");
    text
}

pub fn c09(ctx: &Ctx) -> Res {
    stage_ready(ctx, "c09", &["c01", "c02", "c03", "c07"])?;
    let port = ctx.get_or("OAOS_COMPANY_CONSOLE_PORT", "8765");
    let port_ok = re(r"^[0-9]{4,5}$").is_match(&port)
        && port
            .parse::<u32>()
            .is_ok_and(|p| (1024..=65535).contains(&p));
    if !port_ok {
        return Err(blocked(
            ctx,
            "C09 BLOCKED: OAOS_COMPANY_CONSOLE_PORT must be an unprivileged TCP port.",
        ));
    }
    common::stage_migrate(ctx, "c09", 10)?;
    let config = config_dir(ctx);
    let units = unit_dir(ctx);
    let app = app_dir(ctx);
    ok_or(ctx::install_dir(&app, 0o700), FAILED)?;
    ok_or(ctx::install_dir(&units, 0o700), FAILED)?;
    ok_or(
        ctx::install_file(
            &ctx.path("editions/company/app/console.py"),
            &format!("{app}/console.py"),
            0o700,
        ),
        FAILED,
    )?;
    let exec_start = common::service_exec_start(
        ctx,
        &format!("{config}/.env"),
        &app,
        "console.py",
        "--stage c09",
    )?;
    let unit = format!("{units}/oaos-company.service");
    ctx::write_text(
        &unit,
        &console_unit(
            "OAOS Company C09 management console",
            &config,
            &exec_start,
            Some(&format!("Environment=OAOS_COMPANY_CONSOLE_PORT={port}")),
            true,
        ),
    );
    ok_or(ctx::chmod(&unit, 0o600), FAILED)?;
    ok_or(user_systemctl(ctx, &["daemon-reload"]).ok(), FAILED)?;
    ok_or(
        ctx.cmd("systemctl")
            .args(["--user", "enable", "oaos-company.service"])
            .out_null()
            .run()
            .ok(),
        FAILED,
    )?;
    ok_or(
        ctx.cmd("systemctl")
            .args(["--user", "restart", "oaos-company.service"])
            .out_null()
            .run()
            .ok(),
        FAILED,
    )?;
    if common::unit_state(ctx, true, "is-enabled", "oaos-company.service") != "enabled" {
        return Err(failed(ctx, "C09 service did not become enabled."));
    }
    if common::unit_state(ctx, true, "is-active", "oaos-company.service") != "active" {
        return Err(failed(ctx, "C09 console service did not become active."));
    }
    ctx.info(&format!(
        "C09 management console applied on 127.0.0.1:{port}; run the E read-back."
    ));
    Ok(())
}

/// `company_c10_env_get FILE NAME`: the single non-empty `NAME=value` line.
pub fn env_get(file: &str, name: &str) -> Option<String> {
    let text = ctx::read_text(file)?;
    let mut lines: Vec<&str> = text.split('\n').collect();
    lines.pop();
    let prefix = format!("{name}=");
    let mut found = 0;
    let mut value = String::new();
    for line in lines {
        if line.starts_with(&prefix) {
            value = line.split_once('=').map_or("", |(_, v)| v).to_owned();
            found += 1;
        }
    }
    (found == 1 && !value.is_empty()).then_some(value)
}

/// `printf '%s' VALUE | python3 env-key.py FILE NAME`
pub fn put_env(ctx: &Ctx, file: &str, name: &str, value: &str) -> bool {
    if value.is_empty() || value.contains('\n') || value.contains('\r') {
        return false;
    }
    write_key(ctx, file, name, value)
}
fn write_key(ctx: &Ctx, file: &str, name: &str, value: &str) -> bool {
    ctx.cmd("python3")
        .arg(ctx.path("editions/company/app/env-key.py"))
        .args([file, name])
        .stdin(value.as_bytes().to_vec())
        .run()
        .ok()
}

static API_HTTPS: LazyLock<Regex> =
    LazyLock::new(|| re(r"^https://[A-Za-z0-9.-]+(/[A-Za-z0-9._~/-]*)?$"));
static API_LOCAL: LazyLock<Regex> =
    LazyLock::new(|| re(r"^http://(127\.0\.0\.1|localhost)(:[0-9]{1,5})?(/[A-Za-z0-9._~/-]*)?$"));

fn validate_api(url: &str, token: &str, bot: &str, roles: &str) -> bool {
    (API_HTTPS.is_match(url) || API_LOCAL.is_match(url))
        && token.chars().count() >= 8
        && !token.contains('\n')
        && !token.contains('\r')
        && re(r"^[A-Za-z0-9][A-Za-z0-9._-]{0,127}$").is_match(bot)
        && re(r"^[A-Za-z0-9_]+( [A-Za-z0-9_]+)*$").is_match(roles)
}

pub fn c10(ctx: &Ctx) -> Res {
    stage_ready(ctx, "c10", &["c02", "c03", "c09"])?;
    let origin = ctx.get("OAOS_COMPANY_HTTPS_ORIGIN");
    if !common::https_origin(&origin) {
        return Err(blocked(
            ctx,
            "C10 BLOCKED: an existing HTTPS origin is required for the G10 link.",
        ));
    }
    let slug = ctx.get_or("OAOS_COMPANY_ORG_SLUG", "company");
    if !re(r"^[a-z0-9][a-z0-9-]{1,62}$").is_match(&slug) {
        return Err(blocked(
            ctx,
            "C10 BLOCKED: OAOS_COMPANY_ORG_SLUG must be a lowercase DNS-style slug.",
        ));
    }
    let config = config_dir(ctx);
    let app = app_dir(ctx);
    let units = unit_dir(ctx);
    let env = format!("{config}/.env");
    if !(ctx::is_file(&env) && ctx::mode(&env) == Some(0o600)) {
        return Err(blocked(
            ctx,
            "C10 BLOCKED: C02 Company EnvironmentFile is missing or not 0600.",
        ));
    }
    let from = |key: &str| {
        let value = ctx.get(key);
        if value.is_empty() {
            env_get(&env, key).unwrap_or_default()
        } else {
            value
        }
    };
    let api_url = from("OAOS_COMPANY_PROJECT_API_URL");
    let api_token = from("OAOS_COMPANY_PROJECT_API_TOKEN");
    let bot = from("OAOS_COMPANY_PROJECT_BOT_USER_ID");
    let mut roles = from("OAOS_COMPANY_PROJECT_ADMIN_ROLES");
    if roles.is_empty() {
        roles = "system_admin".into();
    }
    if !validate_api(&api_url, &api_token, &bot, &roles) {
        return Err(blocked(
            ctx,
            "C10 BLOCKED: Project API URL, token, bot user ID and admin roles are required for G10.",
        ));
    }
    let m = common::stage_migrate(ctx, "c10", 11)?;
    if m.applied {
        ok_or(
            ctx::copy(&env, &format!("{}/company.env", m.snapshot), true),
            FAILED,
        )?;
        let unit = format!("{units}/oaos-company.service");
        if ctx::is_file(&unit) {
            ok_or(
                ctx::copy(&unit, &format!("{}/oaos-company.service", m.snapshot), true),
                FAILED,
            )?;
        }
    }
    if env_get(&env, "OAOS_COMPANY_CONSOLE_SECRET").is_none() {
        let mut secret = [0u8; 32];
        if getrandom::fill(&mut secret).is_err() {
            return Err(FAILED);
        }
        use base64::Engine as _;
        let value = base64::engine::general_purpose::STANDARD.encode(secret);
        ok_or(
            put_env(ctx, &env, "OAOS_COMPANY_CONSOLE_SECRET", &value),
            FAILED,
        )?;
    }
    for (name, value) in [
        ("OAOS_COMPANY_PROJECT_API_URL", api_url.as_str()),
        ("OAOS_COMPANY_PROJECT_API_TOKEN", api_token.as_str()),
        ("OAOS_COMPANY_PROJECT_BOT_USER_ID", bot.as_str()),
        ("OAOS_COMPANY_PROJECT_ADMIN_ROLES", roles.as_str()),
        ("OAOS_COMPANY_ORG_SLUG", slug.as_str()),
        ("OAOS_COMPANY_HTTPS_ORIGIN", origin.as_str()),
    ] {
        ok_or(put_env(ctx, &env, name, value), FAILED)?;
    }
    ctx::chmod(&env, 0o600);
    if !(ctx::mode(&env) == Some(0o600) && ctx::owned_by_me(&env)) {
        return Err(failed(
            ctx,
            "C10 EnvironmentFile permissions failed read-back.",
        ));
    }
    ok_or(
        ctx::install_dir(&app, 0o700) && ctx::install_dir(&units, 0o700),
        FAILED,
    )?;
    for file in ["console_app.py", "project_api.py"] {
        ok_or(
            ctx::install_file(
                &ctx.path(&format!("editions/company/app/{file}")),
                &format!("{app}/{file}"),
                0o700,
            ),
            FAILED,
        )?;
    }
    let exec_start = common::service_exec_start(ctx, &env, &app, "console_app.py", "")?;
    let unit = format!("{units}/oaos-company.service");
    ctx::write_text(
        &unit,
        &console_unit(
            "OAOS Company console, G10 setup and API",
            &config,
            &exec_start,
            None,
            false,
        ),
    );
    ctx::chmod(&unit, 0o600);
    ok_or(user_systemctl(ctx, &["daemon-reload"]).ok(), FAILED)?;
    ok_or(
        ctx.cmd("systemctl")
            .args(["--user", "restart", "oaos-company.service"])
            .out_null()
            .run()
            .ok(),
        FAILED,
    )?;
    if !common::user_unit_ready(ctx, "oaos-company.service") {
        return Err(failed(
            ctx,
            "C10 Company console service did not become enabled and active.",
        ));
    }
    if strip_crlf(&loopback_health(ctx)) != "ok" {
        return Err(failed(ctx, "C10 Company console loopback health failed."));
    }
    let setup = format!("{origin}/company/setup");
    let conf = format!("{config}/console.conf");
    ok_or(
        ctx::write_private(&conf, &format!("OAOS_COMPANY_SETUP_URL={setup}\n")),
        FAILED,
    )?;
    ctx::chmod(&conf, 0o600);
    ctx.info(
        "C10 console and G10 setup URL applied; complete G10 in the HTTPS console and run read-back.",
    );
    Ok(())
}

/// `curl --silent --show-error --noproxy '*' --max-time 8 http://127.0.0.1:PORT/company/health`
pub fn loopback_health_port(ctx: &Ctx, port: &str) -> String {
    ctx.cmd("curl")
        .args([
            "--silent",
            "--show-error",
            "--noproxy",
            "*",
            "--max-time",
            "8",
        ])
        .arg(format!("http://127.0.0.1:{port}/company/health"))
        .capture()
        .err_null()
        .run()
        .text()
}
pub fn loopback_health(ctx: &Ctx) -> String {
    loopback_health_port(ctx, "8765")
}

// --- C11-C15 (adapters.sh) -----------------------------------------------------------------

pub fn adapter_prefix(provider: &str) -> Option<&'static str> {
    Some(match provider {
        "slack" => "SLACK",
        "notion" => "NOTION",
        "google_workspace" => "GWS",
        "microsoft_365" => "M365",
        _ => return None,
    })
}
pub fn adapter_provider(stage: &str) -> Option<&'static str> {
    Some(match stage {
        "c11" => "slack",
        "c12" => "notion",
        "c13" => "google_workspace",
        "c14" => "microsoft_365",
        _ => return None,
    })
}
fn adapter_scopes(provider: &str) -> &'static [&'static str] {
    match provider {
        "google_workspace" => &[
            "https://www.googleapis.com/auth/gmail.readonly",
            "https://www.googleapis.com/auth/drive.readonly",
            "https://www.googleapis.com/auth/calendar.readonly",
        ],
        "microsoft_365" => &["Mail.Read", "Files.Read", "Calendars.Read"],
        _ => &[],
    }
}
/// `company_adapters_map_files`: (EnvironmentFile name, install variable).
pub fn adapter_map(provider: &str) -> &'static [(&'static str, &'static str)] {
    match provider {
        "slack" => &[
            ("SLACK_BOT_TOKEN", "OAOS_COMPANY_SLACK_BOT_TOKEN"),
            ("SLACK_SIGNING_SECRET", "OAOS_COMPANY_SLACK_SIGNING_SECRET"),
        ],
        "notion" => &[("NOTION_TOKEN", "OAOS_COMPANY_NOTION_TOKEN")],
        "google_workspace" => &[
            ("GOOGLE_WORKSPACE_CLIENT_ID", "OAOS_COMPANY_GWS_CLIENT_ID"),
            (
                "GOOGLE_WORKSPACE_CLIENT_SECRET",
                "OAOS_COMPANY_GWS_CLIENT_SECRET",
            ),
        ],
        "microsoft_365" => &[
            ("MICROSOFT_365_CLIENT_ID", "OAOS_COMPANY_M365_CLIENT_ID"),
            (
                "MICROSOFT_365_CLIENT_SECRET",
                "OAOS_COMPANY_M365_CLIENT_SECRET",
            ),
        ],
        _ => &[],
    }
}
/// `grep -Eq "^NAME=.+" FILE`
pub fn env_has_key(file: &str, name: &str) -> bool {
    ctx::read_text(file).is_some_and(|text| {
        let prefix = format!("{name}=");
        text.split('\n')
            .any(|line| line.len() > prefix.len() && line.starts_with(&prefix))
    })
}
/// `company_adapters_keys_absent PROVIDER FILE`
pub fn adapter_keys_absent(provider: &str, file: &str) -> bool {
    let text = ctx::read_text(file).unwrap_or_default();
    adapter_map(provider).iter().all(|(name, _)| {
        let prefix = format!("{name}=");
        !text.split('\n').any(|line| line.starts_with(&prefix))
    })
}
/// `company_adapters_remove_keys PROVIDER` (the inline Python: atomic 0600 rewrite).
pub fn adapter_remove_keys(ctx: &Ctx, provider: &str) -> bool {
    use std::io::Write as _;
    use std::os::unix::fs::OpenOptionsExt as _;
    let env = common::env_file(ctx);
    let names: Vec<&str> = adapter_map(provider).iter().map(|(n, _)| *n).collect();
    if !ctx::is_file(&env) {
        return true;
    }
    let Ok(bytes) = std::fs::read(&env) else {
        return false;
    };
    let Ok(text) = String::from_utf8(bytes) else {
        return false;
    };
    let text = text.replace("\r\n", "\n").replace('\r', "\n");
    let lines = crate::pystr::splitlines(&text);
    let kept: Vec<&str> = lines
        .iter()
        .copied()
        .filter(|line| !names.iter().any(|n| line.starts_with(&format!("{n}="))))
        .collect();
    if kept == lines {
        return true;
    }
    let dir = env.rsplit_once('/').map_or(".", |(d, _)| d).to_owned();
    let Some(tmp) = ctx::mktemp_file_at(&format!("{dir}/.env-XXXXXXXX")) else {
        return false;
    };
    let body = if kept.is_empty() {
        String::new()
    } else {
        format!("{}\n", kept.join("\n"))
    };
    let written = std::fs::OpenOptions::new()
        .write(true)
        .truncate(true)
        .mode(0o600)
        .open(&tmp)
        .and_then(|mut f| f.write_all(body.as_bytes()));
    if written.is_err() || std::fs::rename(&tmp, &env).is_err() {
        let _ = std::fs::remove_file(&tmp);
        return false;
    }
    true
}
pub fn adapter_required(provider: &str) -> &'static [&'static str] {
    match provider {
        "slack" => &["c01", "c02", "c03", "c04", "c05", "c06", "c07"],
        "notion" => &["c01", "c02", "c03", "c04", "c05", "c06", "c07", "c08"],
        "google_workspace" | "microsoft_365" => &["c01", "c02", "c03", "c04", "c05", "c06"],
        _ => &["c01", "c02", "c03", "c04", "c05"],
    }
}
/// `company_adapters_current_state ORG PROVIDER`
pub fn adapter_current_state(ctx: &Ctx, org: &str, provider: &str) -> String {
    maint_query(
        ctx,
        &format!(
            "SELECT state FROM company.integration_settings
          WHERE org_id = '{org}'::uuid AND provider = '{provider}'"
        ),
    )
    .map(|v| v.split('\n').next().unwrap_or("").to_owned())
    .unwrap_or_default()
}
/// `company_adapters_roundtrip_count ORG ADMIN PROVIDER`
pub fn adapter_roundtrip_count(
    ctx: &Ctx,
    org: &str,
    admin: &str,
    provider: &str,
) -> Option<String> {
    sql(
        ctx,
        org,
        admin,
        &format!(
            "SELECT count(*) FROM company.audit_events
      WHERE org_id = '{org}'::uuid AND event_type = 'integration'
        AND action = 'external_roundtrip' AND resource_ref = '{provider}' AND decision = 'allow'"
        ),
    )
}
fn adapter_preflight(ctx: &Ctx, provider: &str) -> Res {
    stage_ready(ctx, "adapters", adapter_required(provider))?;
    if adapter_prefix(provider).is_none() {
        return Err(blocked(ctx, "Integration BLOCKED: unknown provider."));
    }
    Ok(())
}
fn adapter_migrate(ctx: &Ctx) -> Res<Migrated> {
    common::stage_migrate(ctx, "adapters", 7)
}
fn adapter_store_keys(ctx: &Ctx, provider: &str) -> Res {
    let env = common::env_file(ctx);
    for (name, source) in adapter_map(provider) {
        let value = ctx.get(source);
        if !value.is_empty() && !write_key(ctx, &env, name, &value) {
            return Err(FAILED);
        }
        if !env_has_key(&env, name) {
            return Err(BLOCKED);
        }
    }
    ok_or(ctx::chmod(&env, 0o600), FAILED)
}

pub fn adapters(ctx: &Ctx, provider: &str) -> Res {
    let Some(prefix) = adapter_prefix(provider) else {
        return Err(blocked(ctx, "Integration BLOCKED: unknown provider."));
    };
    let state_var = format!("OAOS_COMPANY_{prefix}_STATE");
    let workspace_var = format!("OAOS_COMPANY_{prefix}_WORKSPACE_ID");
    adapter_preflight(ctx, provider)?;
    let Some((org, admin)) = admin(ctx) else {
        return Err(blocked(
            ctx,
            "Integration BLOCKED: a single organization with an active G10 administrator is required.",
        ));
    };
    adapter_migrate(ctx)?;
    let current = adapter_current_state(ctx, &org, provider);
    let mut state = ctx.get(&state_var);
    if state.is_empty() {
        state = current;
    }
    if state.is_empty() {
        state = "skip".into();
    }
    if state != "skip" && state != "selected" {
        return Err(blocked(
            ctx,
            &format!("Integration BLOCKED: {state_var} must be skip or selected."),
        ));
    }
    if state == "skip" {
        let decision = sql(
            ctx,
            &org,
            &admin,
            &format!("SELECT company.set_integration_state('{provider}', 'skip', 'not_selected')"),
        )
        .ok_or(FAILED)?;
        if decision != "configured" {
            return Err(blocked(
                ctx,
                "Integration BLOCKED: SKIP state was rejected.",
            ));
        }
        ctx.info(&format!(
            "Integration {provider} SKIP(reason=not_selected); no credential or service call."
        ));
        return Ok(());
    }
    let workspace = ctx.get(&workspace_var);
    if !re(r"^[A-Za-z0-9._:@-]{1,120}$").is_match(&workspace) {
        return Err(blocked(
            ctx,
            &format!("Integration BLOCKED: set {workspace_var} for the selected provider."),
        ));
    }
    let mut sql_tenant = "NULL".to_owned();
    let mut sql_redirect = "NULL".to_owned();
    let scopes_sql = if provider == "google_workspace" || provider == "microsoft_365" {
        let redirect = match provider {
            "google_workspace" => ctx.get("OAOS_COMPANY_GWS_REDIRECT_URI"),
            _ => ctx.get("OAOS_COMPANY_M365_REDIRECT_URI"),
        };
        if !re(r"^https://[A-Za-z0-9./_-]+$").is_match(&redirect) {
            return Err(blocked(
                ctx,
                "Integration BLOCKED: a valid HTTPS OAuth redirect URI is required.",
            ));
        }
        sql_redirect = format!("'{redirect}'");
        let scopes = adapter_scopes(provider);
        if scopes.is_empty() {
            return Err(blocked(
                ctx,
                "Integration BLOCKED: read-only scopes are required.",
            ));
        }
        if provider == "microsoft_365" {
            let tenant = ctx.get("OAOS_COMPANY_M365_TENANT_ID");
            if !re(r"^[A-Za-z0-9._:-]{1,120}$").is_match(&tenant) {
                return Err(blocked(
                    ctx,
                    "Integration BLOCKED: OAOS_COMPANY_M365_TENANT_ID is required.",
                ));
            }
            sql_tenant = format!("'{tenant}'");
        }
        let quoted: Vec<String> = scopes.iter().map(|s| format!("'{s}'")).collect();
        format!("ARRAY[{}]", quoted.join(","))
    } else {
        "NULL".to_owned()
    };
    let decision = sql(
        ctx,
        &org,
        &admin,
        &format!(
            "SELECT company.set_integration_state('{provider}', 'selected', 'operator_selected')"
        ),
    )
    .ok_or(FAILED)?;
    if decision == "conflict" {
        return Err(blocked(
            ctx,
            "Integration BLOCKED: the productivity suite is already chosen; Google Workspace and Microsoft 365 are mutually exclusive.",
        ));
    }
    if decision != "configured" {
        return Err(blocked(ctx, "Integration BLOCKED: selection was rejected."));
    }
    let decision = sql(
        ctx,
        &org,
        &admin,
        &format!(
            "SELECT r.decision FROM company.configure_integration_app('{provider}', '{workspace}', {sql_tenant}, {sql_redirect}, {scopes_sql}) r"
        ),
    )
    .ok_or(FAILED)?;
    if decision != "configured" {
        return Err(blocked(
            ctx,
            &format!(
                "Integration BLOCKED: organization app configuration was rejected ({decision})."
            ),
        ));
    }
    if adapter_store_keys(ctx, provider).is_err() {
        return Err(blocked(
            ctx,
            "Integration BLOCKED: organization app credentials are missing from the Company EnvironmentFile.",
        ));
    }
    ctx.info(&format!(
        "Integration {provider} selected; organization app configured and credentials stored in the Company EnvironmentFile."
    ));
    Ok(())
}

pub const PROVIDERS: [&str; 4] = ["slack", "notion", "google_workspace", "microsoft_365"];

pub fn c15(ctx: &Ctx) -> Res {
    if ctx.stage_status("c10") != "verified" {
        return Err(blocked(
            ctx,
            "C15 BLOCKED: C10 must be verified before the G11/G12 gates close.",
        ));
    }
    for stage in ["c11", "c12", "c13", "c14"] {
        if !matches!(ctx.stage_status(stage).as_str(), "verified" | "SKIP") {
            return Err(blocked(
                ctx,
                &format!("C15 BLOCKED: {stage} must be verified or SKIP before the gate closes."),
            ));
        }
    }
    adapter_preflight(ctx, "slack")?;
    let Some((org, admin)) = admin(ctx) else {
        return Err(blocked(
            ctx,
            "C15 BLOCKED: a single organization with an active G10 administrator is required.",
        ));
    };
    adapter_migrate(ctx)?;
    let mut selected = 0;
    let mut suite = String::new();
    let mut summary = String::new();
    for provider in PROVIDERS {
        let state = sql(
            ctx,
            &org,
            &admin,
            &format!("SELECT company.integration_selection('{provider}')"),
        )
        .ok_or(FAILED)?;
        if state == "selected" {
            selected += 1;
            if provider == "google_workspace" || provider == "microsoft_365" {
                if !suite.is_empty() {
                    return Err(blocked(
                        ctx,
                        "C15 BLOCKED: Google Workspace and Microsoft 365 cannot both be selected.",
                    ));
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
                return Err(blocked(
                    ctx,
                    &format!(
                        "C15 BLOCKED: selected provider {provider} has no active organization app."
                    ),
                ));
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
            if !(check.is_empty() || check == "0") {
                return Err(blocked(
                    ctx,
                    &format!(
                        "C15 BLOCKED: SKIP provider {provider} still has an active credential."
                    ),
                ));
            }
            if !adapter_remove_keys(ctx, provider) {
                return Err(blocked(
                    ctx,
                    &format!(
                        "C15 BLOCKED: cannot remove {provider} keys from the Company EnvironmentFile."
                    ),
                ));
            }
            summary.push_str(&format!("{provider}=SKIP "));
        }
    }
    let suite_text = if suite.is_empty() {
        String::new()
    } else {
        format!("suite={suite} ")
    };
    ctx.info(&format!(
        "C15 G11/G12 gates closed: selected={selected} {suite_text}{summary}(existing services only; no new subscription)."
    ));
    Ok(())
}

// --- C16 -----------------------------------------------------------------------------------

static IDENT: LazyLock<Regex> = LazyLock::new(|| re(r"^[A-Za-z0-9][A-Za-z0-9._-]*$"));

/// `company_c16_admin_member ORG PROJECT_USER_ID`
fn c16_admin_member(ctx: &Ctx, org: &str, project_user: &str) -> Option<String> {
    if !(re(r"^[0-9a-f-]{36}$").is_match(org)
        && re(r"^[A-Za-z0-9][A-Za-z0-9._-]{0,127}$").is_match(project_user))
    {
        return None;
    }
    let value = maint_query(
        ctx,
        &format!(
            "SELECT m.id FROM company.members m
         WHERE m.org_id = '{org}'::uuid AND m.project_user_id = '{project_user}'
           AND m.role = 'admin' AND m.state = 'active'"
        ),
    )?;
    let value = value.split('\n').next().unwrap_or("").to_owned();
    re(r"^[0-9a-f-]{36}$").is_match(&value).then_some(value)
}

const C16_USAGE_SQL: &str = "BEGIN;
SELECT set_config('company.org_id', :'org', true) AS org_ctx \\gset
SELECT set_config('company.member_id', :'requester', true) AS member_ctx \\gset
-- The C07 bundle of the organization (idempotent) carries the llm.billing.usage rule.
SELECT r.decision AS bundle FROM company.install_default_policies() r \\gset
SELECT company.g13_billing_digest(:'provider', :'model', :'cap'::numeric) AS digest \\gset
SELECT COALESCE(r.approval_id::text, '') AS approval FROM company.request_approval(
  'llm.billing.usage', :'digest', 'g13') r \\gset
SELECT set_config('company.member_id', :'approver', true) AS member_ctx \\gset
SELECT r.decision AS decided FROM company.decide_approval(NULLIF(:'approval', '')::uuid, true) r \\gset
SELECT set_config('company.member_id', :'requester', true) AS member_ctx \\gset
SELECT r.decision AS gate FROM company.authorize_action('llm.billing.usage', :'digest', 'g13',
  NULLIF(:'approval', '')::uuid) r \\gset
SELECT '__C16__' || r.decision || '|' || COALESCE(r.model_id::text, '') || '|' || :'approval'
  FROM company.configure_llm_model(:'provider', :'model', 'premium', 'usage', :'cap'::numeric, true) r;
COMMIT;
";

fn c16_usage_model(ctx: &Ctx, vars: [(&str, &str); 6]) -> Option<String> {
    let mut run = ctx
        .cmd("psql")
        .args(["-X", "-q", "-A", "-t", "-v", "ON_ERROR_STOP=1"]);
    for (name, value) in vars {
        run = run.arg("-v").arg(format!("{name}={value}"));
    }
    let done = run.stdin(C16_USAGE_SQL).capture().err_null().run();
    if !done.ok() {
        return None;
    }
    let output = done.text();
    let at = output.rfind("__C16__")?;
    let last = &output[at + "__C16__".len()..];
    Some(last.split('\n').next().unwrap_or("").to_owned())
}

pub fn c16_current_state(ctx: &Ctx, org: &str) -> Option<String> {
    maint_query(
        ctx,
        &format!("SELECT g13_state FROM company.llm_settings WHERE org_id = '{org}'::uuid"),
    )
    .map(|v| v.split('\n').next().unwrap_or("").to_owned())
}
fn c16_current_default(ctx: &Ctx, org: &str) -> Option<String> {
    maint_query(
        ctx,
        &format!(
            "SELECT m.provider || '|' || m.model_name
          FROM company.llm_models m
          JOIN company.llm_routes r
            ON r.org_id = m.org_id AND r.primary_model_id = m.id
         WHERE r.org_id = '{org}'::uuid AND r.task = 'default'
           AND m.tier = 'standard' AND m.state = 'active'
         LIMIT 1"
        ),
    )
    .map(|v| v.split('\n').next().unwrap_or("").to_owned())
}
/// `company_c16_key_name PROVIDER`: `<PROVIDER>_API_KEY` (lower→upper, `-`→`_`).
pub fn c16_key_name(provider: &str) -> String {
    let upper: String = provider
        .chars()
        .map(|c| {
            if c == '-' {
                '_'
            } else {
                c.to_ascii_uppercase()
            }
        })
        .collect();
    format!("{upper}_API_KEY")
}

/// `IFS=',' read -r -a LIST <<< "$TEXT"`
fn split_commas(text: &str) -> Vec<String> {
    let text = text.strip_suffix(',').unwrap_or(text);
    if text.is_empty() {
        return Vec::new();
    }
    text.split(',').map(str::to_owned).collect()
}

fn c16_configure(
    ctx: &Ctx,
    org: &str,
    admin: &str,
    provider: &str,
    model: &str,
    state: &str,
) -> Res {
    let decision = sql(
        ctx,
        org,
        admin,
        &format!(
            "SELECT decision || '|' || model_id FROM company.configure_llm_model('{provider}', '{model}', 'standard', 'flat', 0, false)"
        ),
    )
    .ok_or(FAILED)?;
    if !decision.starts_with("configured|") {
        return Err(blocked(
            ctx,
            "C16 BLOCKED: default model configuration was rejected.",
        ));
    }
    let model_id = decision.split_once('|').map_or("", |(_, v)| v).to_owned();
    let decision = sql(
        ctx,
        org,
        admin,
        &format!("SELECT decision FROM company.set_llm_route('default', '{model_id}', NULL)"),
    )
    .ok_or(FAILED)?;
    if decision != "configured" {
        return Err(blocked(
            ctx,
            "C16 BLOCKED: default route configuration was rejected.",
        ));
    }
    let apply_state = !ctx.get("OAOS_COMPANY_G13_STATE").is_empty();
    if state == "selected" && !apply_state {
        ctx.info("C16 preserved the existing G13 selected configuration.");
        return Ok(());
    }
    if state != "selected" {
        let decision = sql(
            ctx,
            org,
            admin,
            "SELECT company.set_llm_g13_state('skip', 'not_selected')",
        )
        .ok_or(FAILED)?;
        if decision != "configured" {
            return Err(blocked(ctx, "C16 BLOCKED: G13 SKIP state was rejected."));
        }
        ctx.info("C16 G13 SKIP(reason=not_selected); default model only.");
        return Ok(());
    }
    let premium_provider = ctx.get("OAOS_COMPANY_G13_PROVIDER");
    let premium_model = ctx.get("OAOS_COMPANY_G13_MODEL");
    let billing = ctx.get_or("OAOS_COMPANY_G13_BILLING_MODE", "flat");
    let mut cap = ctx.get_or("OAOS_COMPANY_G13_MONTHLY_CAP_USD", "0");
    if !(IDENT.is_match(&premium_provider) && IDENT.is_match(&premium_model)) {
        return Err(blocked(
            ctx,
            "C16 BLOCKED: Set OAOS_COMPANY_G13_PROVIDER and OAOS_COMPANY_G13_MODEL.",
        ));
    }
    if billing != "flat" && billing != "usage" {
        return Err(blocked(
            ctx,
            "C16 BLOCKED: G13 billing mode must be flat or usage.",
        ));
    }
    if billing == "usage" && !re(r"^[0-9]+([.][0-9]{1,2})?$").is_match(&cap) {
        return Err(blocked(
            ctx,
            "C16 BLOCKED: usage billing requires a positive monthly cap.",
        ));
    }
    let mut approved = "false";
    let mut requester = String::new();
    let mut approver = String::new();
    if billing == "usage" {
        if !(re(r"^[1-9][0-9]*([.][0-9]{1,2})?$").is_match(&cap)
            || re(r"^0[.][0-9]*[1-9][0-9]*$").is_match(&cap))
        {
            return Err(blocked(
                ctx,
                "C16 BLOCKED: usage billing requires a positive monthly cap.",
            ));
        }
        requester = c16_admin_member(ctx, org, &ctx.get("OAOS_COMPANY_G13_REQUESTED_BY")).ok_or_else(|| {
            blocked(ctx, "C16 BLOCKED: set OAOS_COMPANY_G13_REQUESTED_BY to the Project ID of the requesting active administrator.")
        })?;
        approver = c16_admin_member(ctx, org, &ctx.get("OAOS_COMPANY_G13_APPROVED_BY")).ok_or_else(|| {
            blocked(ctx, "C16 BLOCKED: set OAOS_COMPANY_G13_APPROVED_BY to the Project ID of the approving active administrator.")
        })?;
        if requester == approver {
            return Err(blocked(
                ctx,
                "C16 BLOCKED: the approving administrator must differ from the requester.",
            ));
        }
        approved = "true";
    } else {
        cap = "0".into();
    }
    let key_name = c16_key_name(&premium_provider);
    if !re(r"^[A-Z0-9_]+$").is_match(&key_name) {
        return Err(blocked(ctx, "C16 BLOCKED: provider key name is invalid."));
    }
    let env = common::env_file(ctx);
    let api_key = ctx.get("OAOS_COMPANY_G13_API_KEY");
    if api_key.is_empty() && !env_has_key(&env, &key_name) {
        return Err(blocked(
            ctx,
            "C16 BLOCKED: G13 selected requires the provider API key in the Company EnvironmentFile.",
        ));
    }
    let decision = sql(
        ctx,
        org,
        admin,
        "SELECT company.set_llm_g13_state('selected', 'operator_approved')",
    )
    .ok_or(FAILED)?;
    if decision != "configured" {
        return Err(blocked(
            ctx,
            "C16 BLOCKED: G13 selected state was rejected.",
        ));
    }
    let premium_id = if billing == "usage" {
        let Some(premium) = c16_usage_model(
            ctx,
            [
                ("org", org),
                ("requester", &requester),
                ("approver", &approver),
                ("provider", &premium_provider),
                ("model", &premium_model),
                ("cap", &cap),
            ],
        ) else {
            return Err(blocked(
                ctx,
                "C16 BLOCKED: the usage billing approval was not decided and consumed; nothing was stored.",
            ));
        };
        if !re(r"^configured\|[0-9a-f-]{36}\|[0-9a-f-]{36}$").is_match(&premium) {
            return Err(blocked(
                ctx,
                "C16 BLOCKED: premium model configuration was rejected.",
            ));
        }
        let rest = premium.split_once('|').map_or("", |(_, v)| v);
        let approval = rest.split_once('|').map_or(rest, |(_, v)| v);
        ctx.info(&format!(
            "C16 usage billing approval {approval} consumed and stored with the model."
        ));
        rest.split('|').next().unwrap_or("").to_owned()
    } else {
        let premium = sql(
            ctx,
            org,
            admin,
            &format!(
                "SELECT decision || '|' || model_id FROM company.configure_llm_model('{premium_provider}', '{premium_model}', 'premium', '{billing}', {cap}, {approved})"
            ),
        )
        .ok_or(FAILED)?;
        if !premium.starts_with("configured|") {
            return Err(blocked(
                ctx,
                "C16 BLOCKED: premium model configuration was rejected.",
            ));
        }
        premium.split_once('|').map_or("", |(_, v)| v).to_owned()
    };
    let tasks = ctx.get_or("OAOS_COMPANY_G13_TASKS", "premium");
    for task in split_commas(&tasks) {
        if !IDENT.is_match(&task) {
            return Err(blocked(ctx, "C16 BLOCKED: G13 task name is invalid."));
        }
        let decision = sql(
            ctx,
            org,
            admin,
            &format!(
                "SELECT decision FROM company.set_llm_route('{task}', '{premium_id}', '{model_id}')"
            ),
        )
        .ok_or(FAILED)?;
        if decision != "configured" {
            return Err(blocked(
                ctx,
                &format!("C16 BLOCKED: route {task} was rejected."),
            ));
        }
    }
    if !api_key.is_empty() && !write_key(ctx, &env, &key_name, &api_key) {
        return Err(blocked(
            ctx,
            "C16 BLOCKED: cannot store the G13 provider key safely.",
        ));
    }
    ok_or(ctx::chmod(&env, 0o600), FAILED)?;
    ctx.info(
        "C16 G13 selected: premium routes configured with standard fallback; key stored in Company EnvironmentFile.",
    );
    Ok(())
}

pub fn c16(ctx: &Ctx) -> Res {
    stage_ready(ctx, "c16", &["c01", "c02", "c03", "c04", "c05", "c07"])?;
    let Some((org, admin)) = admin(ctx) else {
        return Err(blocked(
            ctx,
            "C16 BLOCKED: a single organization with an active G10 administrator is required.",
        ));
    };
    common::stage_migrate(ctx, "c16", 8)?;
    let current = c16_current_state(ctx, &org).unwrap_or_default();
    let mut state = ctx.get("OAOS_COMPANY_G13_STATE");
    if state.is_empty() {
        state = current;
    }
    if state.is_empty() {
        state = "skip".into();
    }
    if state != "skip" && state != "selected" {
        return Err(blocked(
            ctx,
            "C16 BLOCKED: OAOS_COMPANY_G13_STATE must be skip or selected.",
        ));
    }
    let mut provider = ctx.get("OAOS_COMPANY_DEFAULT_PROVIDER");
    let mut model = ctx.get("OAOS_COMPANY_DEFAULT_MODEL");
    if provider.is_empty() || model.is_empty() {
        let current = c16_current_default(ctx, &org).unwrap_or_default();
        provider = current.split('|').next().unwrap_or("").to_owned();
        model = current
            .split_once('|')
            .map_or(current.as_str(), |(_, v)| v)
            .to_owned();
    }
    if !(IDENT.is_match(&provider) && IDENT.is_match(&model)) {
        return Err(blocked(
            ctx,
            "C16 BLOCKED: set OAOS_COMPANY_DEFAULT_PROVIDER and OAOS_COMPANY_DEFAULT_MODEL from G1.",
        ));
    }
    c16_configure(ctx, &org, &admin, &provider, &model, &state)?;
    ctx.info("C16 routing contract applied; run the E read-back.");
    Ok(())
}

// --- C17 -----------------------------------------------------------------------------------

pub const RTO_LIMIT: i64 = 14_400;

fn c17_block(ctx: &Ctx, message: &str) -> Stop {
    ctx.warn(&format!("C17 BLOCKED: {message}"));
    BLOCKED
}

fn c17_providers(ctx: &Ctx, org: &str, admin: &str) -> Option<String> {
    sql_value(
        ctx,
        org,
        admin,
        &format!(
            "SELECT string_agg(provider, ',' ORDER BY provider)
       FROM company.integration_settings
      WHERE org_id = '{org}'::uuid AND state = 'selected'"
        ),
    )
}

/// The inline Python of `company_c17_roundtrip_json` (`json.dumps(..., sort_keys=True)`).
pub fn roundtrip_json(selected: &str, confirmed: &str) -> String {
    let confirmed: Vec<&str> = confirmed.split(',').filter(|p| !p.is_empty()).collect();
    let mut map = std::collections::BTreeMap::new();
    for provider in selected.split(',').filter(|p| !p.is_empty()) {
        let state = if confirmed.contains(&provider) {
            "confirmed"
        } else {
            "pending"
        };
        map.insert(provider.to_owned(), state);
    }
    let items: Vec<String> = map
        .iter()
        .map(|(k, v)| format!("{}: \"{v}\"", py_json_str(k)))
        .collect();
    format!("{{{}}}", items.join(", "))
}
/// `json.dumps(str)` with the default `ensure_ascii=True`.
fn py_json_str(value: &str) -> String {
    let mut out = String::from("\"");
    for c in value.chars() {
        match c {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            '\u{08}' => out.push_str("\\b"),
            '\u{0c}' => out.push_str("\\f"),
            c if (c as u32) < 0x20 || (c as u32) > 0x7e => {
                let mut buf = [0u16; 2];
                for unit in c.encode_utf16(&mut buf) {
                    out.push_str(&format!("\\u{unit:04x}"));
                }
            }
            c => out.push(c),
        }
    }
    out.push('"');
    out
}

fn c17_check_roundtrip(ctx: &Ctx, selected: &str) -> Res {
    let confirmed = ctx.get("OAOS_COMPANY_C17_ROUNDTRIP");
    for entry in split_commas(&confirmed) {
        if entry.is_empty() {
            continue;
        }
        if !PROVIDERS.contains(&entry.as_str()) {
            return Err(c17_block(
                ctx,
                &format!("unknown round-trip provider: {entry}"),
            ));
        }
    }
    for provider in split_commas(selected) {
        if provider.is_empty() {
            continue;
        }
        if !format!(",{confirmed},").contains(&format!(",{provider},")) {
            return Err(c17_block(
                ctx,
                &format!("external round-trip evidence is missing for {provider}"),
            ));
        }
    }
    Ok(())
}

pub fn c17_latest_backup(ctx: &Ctx, org: &str, admin: &str) -> Option<String> {
    sql_value(
        ctx,
        org,
        admin,
        &format!(
            "SELECT id::text || '|' || location || '|' || checksum || '|' || size_bytes
       FROM company.backup_runs
      WHERE org_id = '{org}'::uuid AND state = 'verified'
      ORDER BY created_at DESC, id DESC LIMIT 1"
        ),
    )
}
pub fn c17_latest_recovery(ctx: &Ctx, org: &str, admin: &str, backup: &str) -> Option<String> {
    sql_value(
        ctx,
        org,
        admin,
        &format!(
            "SELECT id::text
       FROM company.recovery_drills
      WHERE org_id = '{org}'::uuid AND backup_id = '{backup}'::uuid AND state = 'passed'
        AND evidence->>'key_restored' = 'true'
        AND jsonb_typeof(evidence->'rto_seconds') = 'number'
        AND (evidence->>'rto_seconds')::numeric <= (evidence->>'rto_limit_seconds')::numeric
        AND (evidence->>'rto_limit_seconds')::numeric = {RTO_LIMIT}
        AND evidence->'isolation' @> '[\"c04_assistants\", \"c07_audit\", \"c08_acl_search\"]'::jsonb
      ORDER BY completed_at DESC, id DESC LIMIT 1"
        ),
    )
}
pub fn c17_recovery_rto(ctx: &Ctx, org: &str, admin: &str, recovery: &str) -> Option<String> {
    sql_value(
        ctx,
        org,
        admin,
        &format!(
            "SELECT evidence->>'rto_seconds' FROM company.recovery_drills
      WHERE org_id = '{org}'::uuid AND id = '{recovery}'::uuid"
        ),
    )
}
/// `company_c17_file_ok LOCATION CHECKSUM SIZE`
pub fn c17_file_ok(location: &str, checksum: &str, size: &str) -> bool {
    ctx::is_file(location)
        && ctx::readable(location)
        && ctx::sha256_file(location).as_deref() == Some(checksum)
        && std::fs::symlink_metadata(location).is_ok_and(|m| m.len().to_string() == size)
}
fn c17_write_backup(ctx: &Ctx, target: &str) -> Res {
    if !common::maint_socket_ok(ctx) {
        return Err(BLOCKED);
    }
    let tmp = format!("{target}.tmp.{}", std::process::id());
    if !common::maint_dump(ctx, &tmp) {
        let _ = std::fs::remove_file(&tmp);
        return Err(FAILED);
    }
    if std::fs::rename(&tmp, target).is_err() {
        let _ = std::fs::remove_file(&tmp);
        return Err(FAILED);
    }
    Ok(())
}
/// `company_c17_key_backup`: the newest `company-env-*` or `company.env` (depth ≤ 2).
pub fn c17_key_backup(ctx: &Ctx) -> Option<String> {
    let root = ctx.get("OAOS_COMPANY_KEY_BACKUP_DIR");
    let mut found: Vec<(std::time::SystemTime, String)> = Vec::new();
    let visit = |dir: &str,
                 depth: u32,
                 found: &mut Vec<(std::time::SystemTime, String)>,
                 recurse: &mut Vec<String>| {
        let Ok(entries) = std::fs::read_dir(dir) else {
            return;
        };
        for entry in entries.flatten() {
            let name = entry.file_name().to_string_lossy().into_owned();
            let path = format!("{}/{name}", dir.trim_end_matches('/'));
            let Ok(meta) = std::fs::symlink_metadata(&path) else {
                continue;
            };
            if meta.is_file() && (name.starts_with("company-env-") || name == "company.env") {
                found.push((
                    meta.modified().unwrap_or(std::time::UNIX_EPOCH),
                    path.clone(),
                ));
            }
            if meta.is_dir() && depth < 2 {
                recurse.push(path);
            }
        }
    };
    let mut next = Vec::new();
    visit(&root, 1, &mut found, &mut next);
    for dir in next {
        let mut ignored = Vec::new();
        visit(&dir, 2, &mut found, &mut ignored);
    }
    found.sort_by(|a, b| b.0.cmp(&a.0).then_with(|| b.1.cmp(&a.1)));
    found.into_iter().next().map(|(_, path)| path)
}

struct Drill {
    evidence: String,
    failed_step: String,
}

fn c17_restore_drill(ctx: &Ctx, backup: &str, scratch: &str) -> (bool, Drill) {
    let socket = common::maint_socket(ctx);
    let port = common::port(ctx);
    let mut failed_step = String::new();
    let mut opened = 0u64;
    let mut key_backup = String::new();
    let mut rc = 0;
    let started = ctx.epoch();
    let restore_ok = common::maint(ctx, "createdb")
        .arg(format!("--host={socket}"))
        .arg(format!("--port={port}"))
        .arg(scratch)
        .quiet()
        .run()
        .ok();
    if !restore_ok {
        return (
            false,
            Drill {
                evidence: String::new(),
                failed_step: "restore".into(),
            },
        );
    }
    let Ok(dump) = std::fs::File::open(backup) else {
        return (
            false,
            Drill {
                evidence: String::new(),
                failed_step: "restore".into(),
            },
        );
    };
    if !common::maint(ctx, "pg_restore")
        .arg(format!("--host={socket}"))
        .arg(format!("--port={port}"))
        .arg(format!("--dbname={scratch}"))
        .stdin_file(dump)
        .quiet()
        .run()
        .ok()
    {
        rc = 1;
        failed_step = "restore".into();
    }
    if rc == 0 {
        let history_sql = "SELECT string_agg(version::text || ':' || checksum, ',' ORDER BY version) FROM company.schema_migrations";
        let live = ctx
            .cmd("psql")
            .args([
                "-X",
                "-q",
                "-A",
                "-t",
                "-v",
                "ON_ERROR_STOP=1",
                "-c",
                history_sql,
            ])
            .capture()
            .err_null()
            .run();
        let restored = ctx
            .cmd("psql")
            .args(["-X", "-q", "-A", "-t", "-v", "ON_ERROR_STOP=1"])
            .arg(format!("--dbname={scratch}"))
            .args(["-c", history_sql])
            .capture()
            .err_null()
            .run();
        let live_text = live.text();
        if !(live.ok()
            && restored.ok()
            && !live_text.is_empty()
            && restored.text() == live_text
            && format!(",{live_text},").contains(",12:"))
        {
            rc = 1;
            failed_step = "history".into();
        }
    }
    if rc == 0 {
        let key_dir = ctx::mktemp_dir(&format!(
            "{}/tmp.XXXXXXXXXX",
            ctx.get_or("TMPDIR", "/tmp").trim_end_matches('/')
        ));
        let mut ok = false;
        if let Some(dir) = key_dir.as_deref() {
            if let Some(found) = c17_key_backup(ctx) {
                key_backup = found;
                let copy = format!("{dir}/company.env");
                if std::fs::read(&key_backup).ok().is_some_and(|data| {
                    ctx::write_private(&copy, "") && std::fs::write(&copy, data).is_ok()
                }) && ctx::chmod(dir, 0o700)
                    && ctx::chmod(&copy, 0o600)
                {
                    let check = common::vault(
                        ctx,
                        &["check-backup", &common::env_file(ctx), &copy, scratch],
                    )
                    .capture()
                    .err_null()
                    .run();
                    if check.ok() {
                        let text = check.text();
                        if let Some(caps) = re(r"credentials opened: ([0-9]+)$").captures(&text) {
                            opened = caps[1].parse().unwrap_or(0);
                            ok = true;
                        }
                    }
                }
            }
            let _ = std::fs::remove_dir_all(dir);
        }
        if !ok {
            rc = 1;
            failed_step = "key_backup".into();
        }
    }
    if rc == 0 {
        for check in ["c04", "c07", "c08"] {
            let ok = ctx
                .cmd("psql")
                .args(["-X", "-q", "-v", "ON_ERROR_STOP=1"])
                .arg(format!("--dbname={scratch}"))
                .arg("-f")
                .arg(ctx.path(&format!("editions/company/readback/{check}-readback.sql")))
                .quiet()
                .run()
                .ok();
            if !ok {
                rc = 1;
                failed_step = "isolation".into();
                break;
            }
        }
    }
    let elapsed = ctx.epoch() - started;
    if rc == 0 && elapsed > RTO_LIMIT {
        rc = 1;
        failed_step = "rto".into();
    }
    let _ = common::maint(ctx, "dropdb")
        .arg(format!("--host={socket}"))
        .arg(format!("--port={port}"))
        .args(["--if-exists", scratch])
        .quiet()
        .run();
    let key_restored = rc == 0 || failed_step == "isolation" || failed_step == "rto";
    let isolation = if rc == 0 || failed_step == "rto" {
        "[\"c04_assistants\",\"c07_audit\",\"c08_acl_search\"]"
    } else {
        "[]"
    };
    let key_source = key_backup.rsplit('/').next().unwrap_or("");
    let evidence = format!(
        "{{\"schema_version\":12,\"target\":\"{scratch}\",\"rto_seconds\":{elapsed},\"rto_limit_seconds\":{RTO_LIMIT},\"key_restored\":{key_restored},\"key_source\":\"{key_source}\",\"vault_rows_opened\":{opened},\"isolation\":{isolation},\"failed_step\":\"{failed_step}\"}}"
    );
    (
        rc == 0,
        Drill {
            evidence,
            failed_step,
        },
    )
}

fn c17_install_maintenance(ctx: &Ctx) -> bool {
    let units = unit_dir(ctx);
    let app = app_dir(ctx);
    let config = config_dir(ctx);
    if !(ctx::install_dir(&app, 0o700) && ctx::install_dir(&units, 0o700)) {
        return false;
    }
    if !ctx::install_file(
        &ctx.path("editions/company/app/maintenance.sh"),
        &format!("{app}/maintenance.sh"),
        0o700,
    ) {
        return false;
    }
    let service = format!("{units}/oaos-company-maintenance.service");
    let timer = format!("{units}/oaos-company-maintenance.timer");
    ctx::write_text(
        &service,
        &format!(
            "[Unit]\nDescription=OAOS Company retention (180-day audit, 30-day departed personal content)\n\n[Service]\nType=oneshot\nEnvironmentFile={config}/.env\nExecStart={app}/maintenance.sh\nUMask=0077\n{}\n",
            common::job_unit_hardening(None).join("\n")
        ),
    );
    ctx::write_text(
        &timer,
        "[Unit]\nDescription=OAOS Company daily retention timer\n\n[Timer]\nOnCalendar=*-*-* 04:30:00\nPersistent=true\nUnit=oaos-company-maintenance.service\n\n[Install]\nWantedBy=timers.target\n",
    );
    ctx::chmod(&service, 0o600);
    ctx::chmod(&timer, 0o600);
    if !user_systemctl(ctx, &["daemon-reload"]).ok() {
        return false;
    }
    if !ctx
        .cmd("systemctl")
        .args([
            "--user",
            "enable",
            "--now",
            "oaos-company-maintenance.timer",
        ])
        .out_null()
        .run()
        .ok()
    {
        return false;
    }
    if !common::user_unit_ready(ctx, "oaos-company-maintenance.timer") {
        return false;
    }
    ctx.cmd("systemctl")
        .args(["--user", "start", "oaos-company-maintenance.service"])
        .quiet()
        .run()
        .ok()
}

/// `tr -d '\r\n' < FILE`
pub fn read_id(path: &str) -> Option<String> {
    ctx::read_text(path).map(|t| t.replace(['\r', '\n'], ""))
}

pub fn c17(ctx: &Ctx) -> Res {
    let verified = |s: &str| ctx.stage_status(s) == "verified";
    let c16 = ctx.stage_status("c16");
    if !(verified("c01")
        && verified("c02")
        && verified("c10")
        && verified("c15")
        && (c16 == "verified" || c16 == "SKIP"))
    {
        return Err(c17_block(
            ctx,
            "C01, C02, C10 and C15 must be verified and C16 verified or SKIP on E.",
        ));
    }
    stage_ready(ctx, "c17", &[])?;
    if !(ctx.have("pg_restore") && ctx.have("createdb") && ctx.have("dropdb")) {
        return Err(c17_block(
            ctx,
            "PostgreSQL backup/restore tools and Python are required.",
        ));
    }
    let Some((org, admin)) = admin(ctx) else {
        return Err(c17_block(
            ctx,
            "a single organization with an active G10 administrator is required.",
        ));
    };
    common::stage_migrate(ctx, "c17", 12)?;
    if !c17_install_maintenance(ctx) {
        return Err(failed(
            ctx,
            "C17 retention timer could not be installed or its first run failed.",
        ));
    }
    let selected = c17_providers(ctx, &org, &admin).ok_or(FAILED)?;
    let confirmed = ctx.get("OAOS_COMPANY_C17_ROUNDTRIP");
    c17_check_roundtrip(ctx, &selected)?;
    let roundtrip = roundtrip_json(&selected, &confirmed);
    let service_ok = common::user_unit_ready(ctx, "oaos-company.service")
        && common::user_unit_ready(ctx, "oaos-company-backup.timer");
    if !service_ok {
        return Err(c17_block(
            ctx,
            "Company service and backup timer must be enabled and active.",
        ));
    }
    let service_state = "active";
    let boot_id = read_id("/proc/sys/kernel/random/boot_id").unwrap_or_default();
    let initial = format!("{}/initial-boot-id", config_dir(ctx));
    let previous_boot_id = if ctx::readable(&initial) {
        read_id(&initial).unwrap_or_default()
    } else {
        String::new()
    };
    let reboot_verified =
        !boot_id.is_empty() && !previous_boot_id.is_empty() && boot_id != previous_boot_id;
    let stamp = ctx.utc_stamp();
    let latest = c17_latest_backup(ctx, &org, &admin).unwrap_or_default();
    let mut backup_id = String::new();
    let mut location = String::new();
    let mut checksum = String::new();
    if !latest.is_empty() {
        let mut parts = latest.splitn(4, '|');
        backup_id = parts.next().unwrap_or("").to_owned();
        location = parts.next().unwrap_or("").to_owned();
        checksum = parts.next().unwrap_or("").to_owned();
        let size = parts.next().unwrap_or("").to_owned();
        if !c17_file_ok(&location, &checksum, &size) {
            backup_id.clear();
        }
    }
    let restore_list = |location: &str| {
        ctx.cmd("pg_restore")
            .args(["--list", location])
            .quiet()
            .run()
            .ok()
    };
    if backup_id.is_empty() {
        let target = format!(
            "{}/company-c17-{stamp}.dump",
            ctx.get("OAOS_COMPANY_BACKUP_DIR")
        );
        if c17_write_backup(ctx, &target).is_err() {
            return Err(c17_block(ctx, "E database backup failed or is empty."));
        }
        location = target;
        checksum = ctx::sha256_file(&location).unwrap_or_default();
        let size = std::fs::metadata(&location).map_or(0, |m| m.len());
        if !restore_list(&location) {
            return Err(failed(ctx, "C17 backup archive read-back failed."));
        }
        let record = sql_value(
            ctx,
            &org,
            &admin,
            &format!(
                "SELECT decision || '|' || backup_id FROM company.c17_record_backup('pre_handover', '{location}', '{checksum}', {size})"
            ),
        )
        .ok_or(FAILED)?;
        if !record.starts_with("recorded|") {
            return Err(failed(ctx, "C17 BLOCKED: backup evidence was rejected."));
        }
        backup_id = record.split_once('|').map_or("", |(_, v)| v).to_owned();
    } else {
        if !restore_list(&location) {
            return Err(failed(ctx, "C17 backup archive read-back failed."));
        }
        ctx.info("C17 reused the existing verified handover backup.");
    }
    let mut recovery_id = c17_latest_recovery(ctx, &org, &admin, &backup_id).unwrap_or_default();
    if recovery_id.is_empty() {
        if c17_key_backup(ctx).is_none() {
            return Err(c17_block(
                ctx,
                "no vault key backup was found in the key backup directory.",
            ));
        }
        let scratch = format!(
            "oaos_company_c17_restore_{}_{}",
            ctx.date(&["-u", "+%Y%m%d%H%M%S"]),
            std::process::id()
        );
        let (passed, drill) = c17_restore_drill(ctx, &location, &scratch);
        let record = sql_value(
            ctx,
            &org,
            &admin,
            &format!(
                "SELECT decision || '|' || recovery_id FROM company.c17_record_recovery('{backup_id}'::uuid, '{scratch}', {passed}, '{}'::jsonb)",
                drill.evidence
            ),
        )
        .ok_or(FAILED)?;
        if !record.starts_with("recorded|") {
            return Err(failed(ctx, "C17 BLOCKED: recovery evidence was rejected."));
        }
        if !passed {
            ctx.warn(match drill.failed_step.as_str() {
                "rto" => "C17 recovery drill exceeded the 4-hour RTO; the backup was not verified.",
                "key_backup" => {
                    "C17 recovery drill could not restore every vault key from the key backup."
                }
                "isolation" => {
                    "C17 recovery drill: isolation, audit or ACL read-back failed on the restored database."
                }
                _ => "C17 recovery drill failed; the backup was not verified.",
            });
            return Err(FAILED);
        }
        recovery_id = record.split_once('|').map_or("", |(_, v)| v).to_owned();
    } else {
        ctx.info("C17 reused the existing passing recovery drill.");
    }
    let rto = c17_recovery_rto(ctx, &org, &admin, &recovery_id).unwrap_or_default();
    if !re(r"^[0-9]+$").is_match(&rto) {
        return Err(failed(ctx, "C17 recovery drill time is missing."));
    }
    ctx.info(&format!(
        "C17 recovery drill restored DB and vault keys in {rto}s (RTO limit {RTO_LIMIT}s)."
    ));
    let evidence = format!(
        "{{\"service\":\"{service_state}\",\"boot_id\":\"{boot_id}\",\"previous_boot_id\":\"{previous_boot_id}\",\"backup\":\"{location}\",\"checksum\":\"{checksum}\",\"recovery_id\":\"{recovery_id}\",\"rto_seconds\":{rto},\"rto_limit_seconds\":{RTO_LIMIT}}}"
    );
    let record = sql_value(
        ctx,
        &org,
        &admin,
        &format!(
            "SELECT decision FROM company.c17_record_handover('{service_state}', '{boot_id}', '{previous_boot_id}', {reboot_verified}, '{roundtrip}'::jsonb, '{evidence}'::jsonb)"
        ),
    )
    .ok_or(FAILED)?;
    match record.split('\n').next().unwrap_or("") {
        "verified" => ctx.info(&format!(
            "C17 handover verified: backup, recovery, systemd and {}.",
            if selected.is_empty() {
                "no selected integrations"
            } else {
                &selected
            }
        )),
        "pending" => {
            if reboot_verified {
                ctx.info("C17 backup/recovery applied; handover evidence is still pending.");
            } else {
                ctx.info("C17 backup/recovery applied; reboot survival is still manual.");
            }
        }
        _ => return Err(failed(ctx, "C17 BLOCKED: handover evidence was rejected.")),
    }
    ctx.info("C17 final validation applied; run the E read-back.");
    Ok(())
}

// --- C18 -----------------------------------------------------------------------------------

pub fn c18_socket(ctx: &Ctx) -> String {
    format!("{}/.config/oaos-company/governance.sock", ctx.home())
}
/// `company_c18_service_bin_ok`
pub fn c18_service_bin_ok(ctx: &Ctx) -> bool {
    let unit = format!("{}/oaos-company.service", unit_dir(ctx));
    let bin = format!("{}/oaos-company", app_dir(ctx));
    let text = ctx::read_text(&unit).unwrap_or_default();
    text.split('\n')
        .any(|l| l == format!("ExecStart={bin} serve"))
        && ctx::executable(&bin)
        && ctx::is_file(&bin)
        && ctx
            .cmd(&bin)
            .arg("help")
            .capture()
            .err_null()
            .run()
            .text()
            .contains("oaos-company governance issue")
}
/// `company_c18_socket_ok`
pub fn c18_socket_ok(ctx: &Ctx) -> bool {
    let socket = c18_socket(ctx);
    ctx::is_socket(&socket)
        && !ctx::is_link(&socket)
        && ctx::mode(&socket) == Some(0o600)
        && ctx::owned_by_me(&socket)
}

pub fn c18(ctx: &Ctx) -> Res {
    let env = common::env_file(ctx);
    stage_ready(ctx, "c18", &["c07", "c10"])?;
    if admin(ctx).is_none() {
        return Err(blocked(
            ctx,
            "C18 BLOCKED: a single organization with an active G10 administrator is required.",
        ));
    }
    if !c18_service_bin_ok(ctx) {
        return Err(blocked(
            ctx,
            "C18 BLOCKED: the C10 console unit must run a verified oaos-company serve (the governance API); rerun C10 with the binary.",
        ));
    }
    common::stage_migrate(ctx, "c18", 11)?;
    if !c18_socket_ok(ctx) {
        if !ctx
            .cmd("systemctl")
            .args(["--user", "restart", "oaos-company.service"])
            .quiet()
            .run()
            .ok()
        {
            return Err(failed(ctx, "C18 console service restart failed."));
        }
        let mut waited = 0;
        while !c18_socket_ok(ctx) && waited < 50 {
            std::thread::sleep(std::time::Duration::from_millis(100));
            waited += 1;
        }
    }
    if common::unit_state(ctx, true, "is-active", "oaos-company.service") != "active" {
        return Err(failed(ctx, "C18 console service is not active."));
    }
    if !c18_socket_ok(ctx) {
        return Err(failed(
            ctx,
            "C18 governance socket is missing or not a 0600 socket of this account.",
        ));
    }
    ctx.info("C18 governance API is on the 0600 unix socket. Issue one token per Hermes profile (written to a 0600 file, never printed):");
    ctx.info(&format!(
        "  oaos-company governance issue {env} --profile NAME [--member PROJECT_USER_ID] --out HERMES_HOME/oaos-governance.token"
    ));
    ctx.info("  bash editions/company/plugins/oaos-governance/install.sh --enable HERMES_HOME");
    ctx.info("Then run an assistant read, a write that waits for a different administrator in the console approvals screen and its single approved run, and run the E read-back.");
    Ok(())
}

// --- C19 -----------------------------------------------------------------------------------

/// `company_c19_bin`
pub fn c19_bin(ctx: &Ctx) -> String {
    format!("{}/oaos-company", app_dir(ctx))
}
/// `company_c19_plugin_dir`
pub fn c19_plugin_dir(ctx: &Ctx) -> String {
    format!("{}/plugins/oaos-governance", app_dir(ctx))
}
/// `company_c19_hermes_home`
pub fn c19_hermes_home(ctx: &Ctx) -> String {
    ctx.var("OAOS_COMPANY_HERMES_HOME")
        .filter(|v| !v.is_empty())
        .unwrap_or_else(|| format!("{}/.hermes", ctx.home()))
}
/// `company_c19_bin_ok`
pub fn c19_bin_ok(ctx: &Ctx) -> bool {
    let bin = c19_bin(ctx);
    ctx::executable(&bin)
        && ctx::is_file(&bin)
        && ctx
            .cmd(&bin)
            .arg("help")
            .capture()
            .err_null()
            .run()
            .text()
            .contains("oaos-company profile provision")
}
/// `company_c19_hermes_bin`: the absolute path of the Hermes CLI.
pub fn c19_hermes_bin(ctx: &Ctx) -> Option<String> {
    let name = ctx
        .var("OAOS_COMPANY_HERMES_BIN")
        .filter(|v| !v.is_empty())
        .unwrap_or_else(|| "hermes".to_owned());
    ctx.which(&name)
        .filter(|p| p.starts_with('/') && ctx::executable(p))
}
/// `company_c19_hermes_ok`
pub fn c19_hermes_ok(ctx: &Ctx) -> bool {
    c19_hermes_bin(ctx).is_some() && ctx::is_dir(&c19_hermes_home(ctx))
}

/// `sha256sum --quiet -c SHA256SUMS` in `dir`.
fn c19_sums_ok(dir: &str) -> bool {
    let Some(sums) = ctx::read_text(&format!("{dir}/SHA256SUMS")) else {
        return false;
    };
    let mut any = false;
    for line in sums.lines().filter(|l| !l.trim().is_empty()) {
        let Some((hash, file)) = line.split_once("  ") else {
            return false;
        };
        if ctx::sha256_file(&format!("{dir}/{file}")).as_deref() != Some(hash) {
            return false;
        }
        any = true;
    }
    any
}

/// `company_c19_copy_plugin`
fn c19_copy_plugin(ctx: &Ctx) -> bool {
    let source = ctx.path("editions/company/plugins/oaos-governance");
    let target = c19_plugin_dir(ctx);
    if !c19_sums_ok(&source)
        || !ctx::install_dir(&format!("{}/plugins", app_dir(ctx)), 0o700)
        || !ctx::install_dir(&target, 0o700)
    {
        return false;
    }
    for file in ["install.sh", "plugin.yaml", "__init__.py", "SHA256SUMS"] {
        if !ctx::install_file(
            &format!("{source}/{file}"),
            &format!("{target}/{file}"),
            0o600,
        ) {
            return false;
        }
    }
    ctx::chmod(&format!("{target}/install.sh"), 0o700) && c19_sums_ok(&target)
}

/// `company_c19_install_sync`
fn c19_install_sync(ctx: &Ctx, hermes_bin: &str) -> bool {
    let units = unit_dir(ctx);
    let env = common::env_file(ctx);
    if !ctx::install_dir(&units, 0o700) {
        return false;
    }
    let service = format!("{units}/oaos-company-profile-sync.service");
    let timer = format!("{units}/oaos-company-profile-sync.timer");
    let home = c19_hermes_home(ctx);
    ctx::write_text(
        &service,
        &format!(
            "[Unit]\nDescription=OAOS Company member profile sync (short-lived access tokens, revocation)\n\n[Service]\nType=oneshot\nEnvironmentFile={env}\nEnvironment=OAOS_COMPANY_PLUGIN_DIR={}\nEnvironment=OAOS_COMPANY_HERMES_BIN={hermes_bin}\nEnvironment=OAOS_COMPANY_HERMES_HOME={home}\nExecStart={} profile sync {env}\nUMask=0077\n{}\n",
            c19_plugin_dir(ctx),
            c19_bin(ctx),
            common::job_unit_hardening(Some(&home)).join("\n")
        ),
    );
    ctx::write_text(
        &timer,
        "[Unit]\nDescription=OAOS Company member profile sync timer\n\n[Timer]\nOnBootSec=1min\nOnUnitActiveSec=5min\nUnit=oaos-company-profile-sync.service\n\n[Install]\nWantedBy=timers.target\n",
    );
    ctx::chmod(&service, 0o600);
    ctx::chmod(&timer, 0o600);
    if !user_systemctl(ctx, &["daemon-reload"]).ok() {
        return false;
    }
    if !ctx
        .cmd("systemctl")
        .args([
            "--user",
            "enable",
            "--now",
            "oaos-company-profile-sync.timer",
        ])
        .out_null()
        .run()
        .ok()
    {
        return false;
    }
    common::user_unit_ready(ctx, "oaos-company-profile-sync.timer")
}

pub fn c19(ctx: &Ctx) -> Res {
    let env = common::env_file(ctx);
    stage_ready(ctx, "c19", &["c05", "c10", "c18"])?;
    let Some((org, _admin)) = admin(ctx) else {
        return Err(blocked(
            ctx,
            "C19 BLOCKED: a single organization with an active G10 administrator is required.",
        ));
    };
    if !c19_bin_ok(ctx) {
        return Err(blocked(
            ctx,
            "C19 BLOCKED: the console binary must provide oaos-company profile; rerun C10 with the current binary.",
        ));
    }
    let Some(hermes_bin) = c19_hermes_bin(ctx).filter(|_| c19_hermes_ok(ctx)) else {
        return Err(blocked(
            ctx,
            "C19 BLOCKED: the Hermes CLI and its home (OAOS_COMPANY_HERMES_BIN, OAOS_COMPANY_HERMES_HOME) are required on this account.",
        ));
    };
    common::stage_migrate(ctx, "c19", 11)?;
    if !c19_copy_plugin(ctx) {
        return Err(failed(
            ctx,
            "C19 pinned oaos-governance plugin copy failed.",
        ));
    }
    let Some(members) = maint_query(
        ctx,
        &format!(
            "SELECT m.project_user_id FROM company.members m
     WHERE m.org_id = '{org}'::uuid AND m.state = 'active' ORDER BY m.created_at, m.id"
        ),
    ) else {
        return Err(failed(ctx, "C19 member list failed."));
    };
    let mut count = 0;
    for member in members.split('\n').filter(|m| !m.is_empty()) {
        if !ctx
            .cmd(&c19_bin(ctx))
            .args(["profile", "provision", &env, "--member", member])
            .env("OAOS_COMPANY_PLUGIN_DIR", c19_plugin_dir(ctx))
            .env("OAOS_COMPANY_HERMES_BIN", hermes_bin.clone())
            .env("OAOS_COMPANY_HERMES_HOME", c19_hermes_home(ctx))
            .out_null()
            .run()
            .ok()
        {
            return Err(failed(ctx, "C19 member profile provisioning failed."));
        }
        count += 1;
    }
    if !c19_install_sync(ctx, &hermes_bin) {
        return Err(failed(
            ctx,
            "C19 profile sync timer could not be installed.",
        ));
    }
    ctx.info(&format!(
        "C19 provisioned {count} member profile(s): pinned oaos-governance, member-bound token file, gateway.profile_routes; profile sync timer enabled."
    ));
    ctx.info("Run the Hermes multiplexing gateway for these profiles on this account (not as hermes-gateway.service), let two members each use their assistant, then run the E read-back.");
    Ok(())
}

// --- C20 -----------------------------------------------------------------------------------

/// `company_c20_port`
pub fn c20_port(ctx: &Ctx) -> String {
    ctx.var("OAOS_COMPANY_LLM_GATEWAY_PORT")
        .filter(|v| !v.is_empty())
        .unwrap_or_else(|| "8766".to_owned())
}
/// `company_c20_url`
pub fn c20_url(ctx: &Ctx) -> String {
    format!("http://127.0.0.1:{}/v1", c20_port(ctx))
}
/// `company_c20_bin_ok`
pub fn c20_bin_ok(ctx: &Ctx) -> bool {
    let bin = c19_bin(ctx);
    ctx::executable(&bin)
        && ctx::is_file(&bin)
        && ctx
            .cmd(&bin)
            .arg("help")
            .capture()
            .err_null()
            .run()
            .text()
            .split('\n')
            .any(|l| l == "  oaos-company llm-gateway")
}
/// `company_c20_health`
pub fn c20_health(ctx: &Ctx) -> bool {
    let body = ctx
        .cmd("curl")
        .args(["--silent", "--noproxy", "*", "--max-time", "5"])
        .arg(format!("http://127.0.0.1:{}/health", c20_port(ctx)))
        .capture()
        .err_null()
        .run();
    body.ok() && strip_crlf(&body.text()) == "{\"status\":\"ok\"}"
}
/// `company_c20_upstreams_ok`
fn c20_upstreams_ok(ctx: &Ctx, org: &str) -> bool {
    let Some(providers) = maint_query(
        ctx,
        &format!(
            "SELECT DISTINCT provider FROM company.llm_models
     WHERE org_id = '{org}'::uuid AND state = 'active' ORDER BY 1"
        ),
    ) else {
        return false;
    };
    let env = ctx::read_text(&common::env_file(ctx)).unwrap_or_default();
    let mut any = false;
    for provider in providers.split('\n').filter(|p| !p.is_empty()) {
        let name: String = provider
            .chars()
            .map(|c| {
                let c = c.to_ascii_uppercase();
                if c.is_ascii_uppercase() || c.is_ascii_digit() {
                    c
                } else {
                    '_'
                }
            })
            .collect();
        let prefix = format!("OAOS_COMPANY_LLM_{name}_BASE_URL=");
        if !env
            .split('\n')
            .any(|l| l.starts_with(&prefix) && l.len() > prefix.len())
        {
            return false;
        }
        any = true;
    }
    any
}
/// `company_c20_install_unit`
fn c20_install_unit(ctx: &Ctx) -> bool {
    let units = unit_dir(ctx);
    let env = common::env_file(ctx);
    if !ctx::install_dir(&units, 0o700) {
        return false;
    }
    let service = format!("{units}/oaos-company-llm.service");
    ctx::write_text(
        &service,
        &format!(
            "[Unit]\nDescription=OAOS Company LLM gateway (loopback, member profiles)\nAfter=network-online.target\n\n[Service]\nType=simple\nEnvironmentFile={env}\nExecStart={} llm-gateway\nRestart=on-failure\nRestartSec=2\nUMask=0077\n{}\n\n[Install]\nWantedBy=default.target\n",
            c19_bin(ctx),
            common::job_unit_hardening(None).join("\n")
        ),
    );
    ctx::chmod(&service, 0o600);
    user_systemctl(ctx, &["daemon-reload"]).ok()
        && ctx
            .cmd("systemctl")
            .args(["--user", "enable", "oaos-company-llm.service"])
            .out_null()
            .run()
            .ok()
        && ctx
            .cmd("systemctl")
            .args(["--user", "restart", "oaos-company-llm.service"])
            .out_null()
            .run()
            .ok()
}

pub fn c20(ctx: &Ctx) -> Res {
    let env = common::env_file(ctx);
    let c16 = ctx.stage_status("c16");
    if !(ctx.stage_status("c19") == "verified" && (c16 == "verified" || c16 == "SKIP")) {
        return Err(blocked(
            ctx,
            "C20 BLOCKED: C19 must be verified and C16 verified or SKIP on E.",
        ));
    }
    stage_ready(ctx, "c20", &[])?;
    let Some((org, _admin)) = admin(ctx) else {
        return Err(blocked(
            ctx,
            "C20 BLOCKED: a single organization with an active G10 administrator is required.",
        ));
    };
    if !c20_bin_ok(ctx) {
        return Err(blocked(
            ctx,
            "C20 BLOCKED: the console binary must provide oaos-company llm-gateway; rerun C10 with the current binary.",
        ));
    }
    let Some(hermes_bin) = c19_hermes_bin(ctx).filter(|_| c19_hermes_ok(ctx)) else {
        return Err(blocked(
            ctx,
            "C20 BLOCKED: the Hermes CLI and its home (OAOS_COMPANY_HERMES_BIN, OAOS_COMPANY_HERMES_HOME) are required on this account.",
        ));
    };
    let port = c20_port(ctx);
    if !port
        .parse::<u32>()
        .is_ok_and(|p| (1024..=65535).contains(&p))
        || !port.bytes().all(|b| b.is_ascii_digit())
    {
        return Err(blocked(
            ctx,
            "C20 BLOCKED: OAOS_COMPANY_LLM_GATEWAY_PORT must be a TCP port from 1024 to 65535.",
        ));
    }
    common::stage_migrate(ctx, "c20", 11)?;
    if !c20_upstreams_ok(ctx, &org) {
        return Err(blocked(
            ctx,
            "C20 BLOCKED: every routed provider needs OAOS_COMPANY_LLM_<PROVIDER>_BASE_URL in the Company EnvironmentFile.",
        ));
    }
    if !(put_env(ctx, &env, "OAOS_COMPANY_LLM_GATEWAY_PORT", &port)
        && put_env(ctx, &env, "OAOS_COMPANY_LLM_GATEWAY_URL", &c20_url(ctx)))
    {
        return Err(failed(ctx, "C20 gateway settings could not be written."));
    }
    if !c20_install_unit(ctx) {
        return Err(failed(ctx, "C20 LLM gateway unit could not be started."));
    }
    let mut waited = 0;
    while !c20_health(ctx) && waited < 50 {
        std::thread::sleep(std::time::Duration::from_millis(100));
        waited += 1;
    }
    if !(common::unit_state(ctx, true, "is-active", "oaos-company-llm.service") == "active"
        && c20_health(ctx))
    {
        return Err(failed(ctx, "C20 LLM gateway is not answering on loopback."));
    }
    if !c19_copy_plugin(ctx) {
        return Err(failed(
            ctx,
            "C20 pinned oaos-governance plugin copy failed.",
        ));
    }
    let Some(members) = maint_query(
        ctx,
        &format!(
            "SELECT m.project_user_id FROM company.members m
     WHERE m.org_id = '{org}'::uuid AND m.state = 'active' ORDER BY m.created_at, m.id"
        ),
    ) else {
        return Err(failed(ctx, "C20 member list failed."));
    };
    let mut count = 0;
    for member in members.split('\n').filter(|m| !m.is_empty()) {
        if !ctx
            .cmd(&c19_bin(ctx))
            .args(["profile", "provision", &env, "--member", member])
            .env("OAOS_COMPANY_PLUGIN_DIR", c19_plugin_dir(ctx))
            .env("OAOS_COMPANY_HERMES_BIN", hermes_bin.clone())
            .env("OAOS_COMPANY_HERMES_HOME", c19_hermes_home(ctx))
            .out_null()
            .run()
            .ok()
        {
            return Err(failed(ctx, "C20 member profile provider update failed."));
        }
        count += 1;
    }
    ctx.info(&format!(
        "C20 LLM gateway on 127.0.0.1:{port}; {count} member profile(s) use it as their model provider (no provider key in any profile)."
    ));
    ctx.info("Run one assistant turn per routed task, then run the E read-back.");
    Ok(())
}
