//! `oaos verify project`: the checks of `bootstrap/verify/project-verify.sh` (Linux only), in
//! the same order with the same names, statuses and evidence (docs/spec/oaos-cli.md §20).
//! Root-only reads go through `run_root` (non-interactive sudo) as in the Shell verifier.

use std::sync::LazyLock;

use regex::Regex;
use serde_json::Value;

use super::ctx::{Ctx, Lane, PROJECT_STAGES};
use super::project::{self, Out};
use super::verifier::{
    Opts, Rows, config_secret_free, cron_jobs, env_file, env_protected, harness_failed,
    harness_files, has_line, hermes_health, hermes_home, linux_mem_total, linux_swap_count,
    listeners, loopback_only, model_responds, number, re, secret_hygiene, start, telegram,
    unattended_approvals,
};
use super::{lane, stages};

pub const PROJECT_USAGE: &str = "Usage: bash bootstrap/verify/project-verify.sh [--json] [--offline] [--confirm item[,item...]] [--help]

Run on the Project server as the non-root administrator who ran the installer
(non-interactive sudo is used for root-only reads: certificates, nginx -t, UFW,
service file modes, PostgreSQL settings, and the backup job's database dump).
--offline  skip checks that leave this host (model request, Telegram getMe, public DNS,
           HTTPS, IMAP/SMTP) as SKIP.
--confirm  record human evidence for MANUAL checks you have just observed:
           reboot        gateway answered after a safe reboot
           chat          allowed Telegram account got a reply
           allowlist     another Telegram account got none
           mm-chat       allowed Mattermost member got a reply from the bot
           mm-deny       a Mattermost member outside MATTERMOST_ALLOWED_USERS got none
           outline-page  the agent created an Outline page under its own account
           mail-flow     one message sent and one received through the bot mailbox
           portal-flow   a portal application was approved from the Mattermost DM and the
                         applicant got the code and result mails
Exit: 0 = every check PASS (SKIP allowed); 2 = no FAIL but MANUAL checks pending;
      1 = one or more FAIL; 3 = the verifier could not run.
";

const PROJECT_ITEMS: [&str; 8] = [
    "reboot",
    "chat",
    "allowlist",
    "mm-chat",
    "mm-deny",
    "outline-page",
    "mail-flow",
    "portal-flow",
];

/// `oaos verify project ARGS...` (a fresh run context).
pub fn verify_project(args: &[String]) -> i32 {
    let ctx = Ctx::for_edition(
        super::repo_root("project").unwrap_or_default(),
        "project",
        &PROJECT_STAGES,
    );
    ctx.dry_run.set(ctx.var_is("OAOS_DRY_RUN", "1"));
    project(&ctx, args)
}

/// The Project verifier on an existing run context (the installer's verify stage).
pub fn project(ctx: &Ctx, args: &[String]) -> i32 {
    let opts = match start(ctx, args, &PROJECT_ITEMS, PROJECT_USAGE) {
        Ok(opts) => opts,
        Err(code) => return code,
    };
    if !ctx.is(Lane::Linux) {
        eprintln!("BLOCKED: the Project verifier runs on the Ubuntu server.");
        return 3;
    }
    if ctx.repo.is_empty() {
        eprintln!(
            "BLOCKED: run oaos verify project from the open-agent-os repository (or set OAOS_REPO_ROOT); it compares editions/project/backup.sh and runs restore.sh."
        );
        return 3;
    }
    match checks(ctx, &opts) {
        Ok(rows) => rows.report(opts.json),
        Err(code) => code,
    }
}

/// `run_root stat -c '%a %U' FILE 2>/dev/null || true`
fn mode_owner(ctx: &Ctx, file: &str) -> String {
    project::root_read(ctx, &["stat", "-c", "%a %U", file])
}

/// `stat -c FORMAT FILE 2>/dev/null || true` as this account.
fn stat(ctx: &Ctx, format: &str, file: &str) -> String {
    ctx.cmd("stat")
        .args(["-c", format, file])
        .capture()
        .err_null()
        .run()
        .text()
}

fn user(ctx: &Ctx) -> String {
    ctx.cmd("id").arg("-un").capture().run().text()
}

/// The `Portal program` row: the managed unit runs one of the two programs the portal stage
/// installs (the verified oaos-portal binary or the Python fallback), owner-only, with the
/// managed settings.
fn portal_program(ctx: &Ctx, rows: &mut Rows, home: &str, portal_home: &str, port: &str) {
    const ROW: &str = "Portal program";
    let unit_file = format!("{home}/.config/systemd/user/oaos-portal.service");
    let user = user(ctx);
    let unit = ctx
        .read(&unit_file)
        .map(|raw| String::from_utf8_lossy(&raw).into_owned())
        .unwrap_or_default();
    let exec = unit
        .lines()
        .filter_map(|line| line.strip_prefix("ExecStart="))
        .collect::<Vec<_>>()
        .join("\n");
    let (program, kind) = match exec.as_str() {
        project::PORTAL_EXEC_BINARY => (
            format!("{portal_home}/bin/oaos-portal"),
            "the oaos-portal binary",
        ),
        project::PORTAL_EXEC_PYTHON => (
            format!("{portal_home}/bin/oaos-portal.py"),
            "the Python fallback",
        ),
        _ => (String::new(), ""),
    };
    let has = |line: &str| unit.lines().any(|l| l == line);
    if !ctx.is_file(&unit_file) {
        rows.fail(ROW, "oaos-portal user unit absent; run the portal stage");
    } else if !unit
        .lines()
        .next()
        .unwrap_or("")
        .starts_with("# OAOS Project managed unit")
        || program.is_empty()
    {
        rows.fail(
            ROW,
            &format!(
                "oaos-portal.service is not the managed unit (one ExecStart: {} or {}); rerun portal",
                project::PORTAL_EXEC_BINARY,
                project::PORTAL_EXEC_PYTHON
            ),
        );
    } else if !has("Environment=OAOS_PORTAL_HOME=%h/oaos/portal")
        || !has(&format!("Environment=OAOS_PORTAL_PORT={port}"))
        || !has("UMask=0077")
        || !has("NoNewPrivileges=yes")
        || !has("Restart=on-failure")
    {
        rows.fail(
            ROW,
            "oaos-portal.service lacks the managed data directory, port, UMask, NoNewPrivileges or restart policy; rerun portal",
        );
    } else if stat(ctx, "%a %U", &unit_file) != format!("644 {user}") {
        rows.fail(
            ROW,
            &format!("oaos-portal.service must be 644 and owned by {user}; rerun portal"),
        );
    } else if stat(ctx, "%a %U", &format!("{portal_home}/bin")) != format!("700 {user}")
        || ctx.is_link(&program)
        || !ctx.is_file(&program)
        || stat(ctx, "%a %U", &program) != format!("700 {user}")
    {
        rows.fail(
            ROW,
            &format!("{program} must be a regular file, 700, in a 700 directory, owned by {user}; rerun portal"),
        );
    } else {
        rows.pass(ROW, &format!("ExecStart runs {kind} {program} (700)"));
    }
}

/// `$(cmd 2>/dev/null | tail -n 1)`: the last line of the output.
fn last_line(out: &str) -> String {
    let body = out.strip_suffix('\n').unwrap_or(out);
    body.rsplit('\n')
        .next()
        .unwrap_or("")
        .trim_end_matches('\n')
        .to_owned()
}

/// `project_gateway_platform_state PLATFORM`: the recorded state in `gateway_state.json`
/// ("absent" when the platform has none), or None when the file is absent or unreadable.
fn gateway_platform_state(ctx: &Ctx, hermes_home: &str, platform: &str) -> Option<String> {
    let raw = ctx.read(&format!("{hermes_home}/gateway_state.json"))?;
    let state: Value = serde_json::from_slice(&raw).ok()?;
    let state = state.as_object()?;
    let empty = serde_json::Map::new();
    let platforms = match state.get("platforms") {
        p if !project::truthy(p) => &empty,
        Some(Value::Object(o)) => o,
        _ => return None,
    };
    let entry = match platforms.get(platform) {
        e if !project::truthy(e) => &empty,
        Some(Value::Object(o)) => o,
        _ => return None,
    };
    Some(match entry.get("state") {
        s if !project::truthy(s) => "absent".into(),
        Some(s) => project::py_str(s),
        None => "absent".into(),
    })
}

static IPV4: LazyLock<Regex> = LazyLock::new(|| re(r"^[0-9]+\.[0-9]+\.[0-9]+\.[0-9]+$"));
static TEAM_ID: LazyLock<Regex> = LazyLock::new(|| re(r"^[a-z0-9]{26}$"));
static PORTAL_OK: LazyLock<Regex> = LazyLock::new(|| re(r#""status": *"ok""#));

fn checks(ctx: &Ctx, opts: &Opts) -> Result<Rows, i32> {
    let mut rows = Rows::default();
    let home = ctx.home();
    let hermes_home = hermes_home(ctx)?;
    lane::hermes_path(ctx, true);
    let have_hermes = ctx.have("hermes");
    let stack_get = |key: &str| project::stack_get(ctx, key);
    let env_get = |key: &str| stages::env_get(ctx, key).unwrap_or_default();
    let present = |key: &str| project::secret_present(ctx, key);

    // --- Hermes core (same decisions as Personal) ----------------------------------------
    hermes_health(ctx, &mut rows, have_hermes);
    model_responds(ctx, &mut rows, opts, have_hermes);

    // A just-installed gateway can still be starting; retry before failing.
    const GATEWAY: &str = "Gateway service";
    if !ctx.is_file(&format!(
        "{home}/.config/systemd/user/hermes-gateway.service"
    )) {
        rows.fail(GATEWAY, "Gateway user service file absent");
    } else {
        let mut running = false;
        for _ in 0..3 {
            if have_hermes && project::gateway_running(ctx) {
                running = true;
                break;
            }
            let pause = ctx
                .var("OAOS_VERIFY_RETRY_SLEEP")
                .unwrap_or_else(|| "5".into());
            let slept = ctx.cmd("sleep").arg(pause).run();
            if !slept.ok() {
                // `sleep` under errexit ends the verifier with its code.
                return Err(slept.code);
            }
        }
        if running {
            rows.pass(GATEWAY, "hermes gateway status reports running");
        } else {
            rows.fail(GATEWAY, "Gateway status is not running");
        }
    }

    const AUTOSTART: &str = "Autostart registered";
    if lane::gateway_autostart(ctx, "check") == 0 {
        rows.pass(AUTOSTART, "User service enabled and lingering is yes");
    } else {
        rows.fail(AUTOSTART, "Gateway enablement or user lingering is absent");
    }
    rows.manual_or_confirmed(
        opts,
        "Reboot survival",
        "reboot",
        "gateway answered after a safe reboot",
        "Safe reboot, then hermes gateway status; rerun with --confirm reboot",
    );

    // Gateway runtime state shows each platform adapter's connection.
    for platform in ["telegram", "mattermost"] {
        let state = gateway_platform_state(ctx, &hermes_home, platform).unwrap_or_default();
        let check = format!("Gateway {platform}");
        if state == "connected" {
            rows.pass(&check, &format!("Gateway reports {platform} connected"));
        } else {
            let state = if state.is_empty() { "unknown" } else { &state };
            rows.fail(
                &check,
                &format!(
                    "Gateway {platform} state is {state}; check its token and restart the gateway"
                ),
            );
        }
    }

    rows.manual_or_confirmed(
        opts,
        "Telegram chat",
        "chat",
        "allowed Telegram account received a reply",
        "Send a Telegram message from the allowed account and confirm a reply; rerun with --confirm chat",
    );
    rows.manual_or_confirmed(
        opts,
        "Telegram allowlist",
        "allowlist",
        "a non-allowed Telegram account received no reply",
        "Send from a non-allowed Telegram account and confirm no reply; rerun with --confirm allowlist",
    );
    telegram(ctx, &mut rows, opts, have_hermes, "Telegram allowlist set");

    const WIKI: &str = "Wiki repository";
    let wiki = format!("{home}/data/wiki");
    if ctx.is_dir(&format!("{wiki}/.git"))
        && stages::git(ctx, &wiki)
            .args(["log", "-1", "--format=%h"])
            .quiet()
            .run()
            .ok()
    {
        rows.pass(WIKI, "Wiki git history contains a commit");
    } else {
        rows.fail(WIKI, "Wiki git repository or seed commit absent");
    }

    const HARNESS: &str = "Harness files";
    match harness_failed(ctx, &harness_files(&hermes_home)) {
        Some(why) => rows.fail(HARNESS, why),
        None => rows.pass(
            HARNESS,
            "SOUL, USER, MEMORY exist; no token-like values found",
        ),
    }

    // Never print matches.
    secret_hygiene(ctx, &mut rows, &home);

    const ENV: &str = "Hermes .env protected";
    match env_protected(ctx, &env_file(&hermes_home)) {
        None => rows.fail(ENV, "Hermes .env is absent"),
        Some(true) => rows.pass(ENV, "Owner-only mode 600 and ownership read back"),
        Some(false) => rows.fail(
            ENV,
            "Hermes .env is readable by others or owned by another account",
        ),
    }
    config_secret_free(ctx, &mut rows, &hermes_home);
    unattended_approvals(ctx, &mut rows, have_hermes);

    // --- Backup: run the real daily job, then a restore dry run on its archive ------------
    let jobs = cron_jobs(ctx, have_hermes);
    let backup_script = format!("{hermes_home}/scripts/oaos-daily-backup.sh");
    const JOBS: &str = "Scheduled jobs";
    if !jobs.contains("oaos-daily-backup") {
        rows.fail(
            JOBS,
            "oaos-daily-backup is absent from the enabled Hermes cron list",
        );
    } else if !ctx.same(
        &format!("{}/editions/project/backup.sh", ctx.repo),
        &backup_script,
    ) {
        rows.fail(JOBS, "oaos-daily-backup.sh is not the current OAOS Project backup script; rerun the cron stage");
    } else {
        rows.pass(
            JOBS,
            "Daily backup job registered with the current Project backup script",
        );
    }

    const BACKUP: &str = "Backup works";
    let mut archive = String::new();
    if !ctx.is_exec(&backup_script) {
        rows.fail(BACKUP, "Backup script is absent; rerun the cron stage");
    } else {
        let done = ctx
            .cmd("bash")
            .arg(&backup_script)
            .capture()
            .err_null()
            .run();
        archive = last_line(&done.out);
        let backup_dir = format!("{home}/.oaos/backups");
        if !done.ok() || !ctx.nonempty(&archive) {
            rows.fail(
                BACKUP,
                &format!(
                    "Backup job failed (exit {}); databases or service data may be unreadable",
                    done.code
                ),
            );
            archive.clear();
        } else if ctx.mode(&backup_dir).as_deref() != Some("700")
            || ctx.mode(&archive).as_deref() != Some("600")
        {
            rows.fail(
                BACKUP,
                "Backup directory is not 700 or the archive is not 600",
            );
        } else {
            let manifest = ctx
                .cmd("tar")
                .args(["-xOf", archive.as_str(), "./manifest.txt"])
                .capture()
                .err_null()
                .run()
                .out;
            let mut parts = "home";
            let mut complete = true;
            if ctx.is_file(&format!("{home}/oaos/stack/.env")) {
                for item in ["database mattermost", "database outline", "system etc/oaos"] {
                    complete &= manifest.contains(item);
                }
                parts = "home, PostgreSQL mattermost+outline, service data, /etc/oaos";
            }
            if complete {
                rows.pass(
                    BACKUP,
                    &format!("Daily job archive (700/600) includes {parts}; newest 7 kept"),
                );
            } else {
                rows.fail(
                    BACKUP,
                    "Backup archive lacks a database dump or service data",
                );
            }
        }
    }
    const RESTORE: &str = "Restore dry run";
    if archive.is_empty() {
        rows.fail(RESTORE, "No fresh backup archive to test");
    } else if ctx
        .cmd("bash")
        .args([
            format!("{}/editions/project/restore.sh", ctx.repo),
            "--dry-run".into(),
            archive.clone(),
        ])
        .quiet()
        .run()
        .ok()
    {
        rows.pass(
            RESTORE,
            "restore.sh --dry-run read every part of the new archive",
        );
    } else {
        rows.fail(RESTORE, "restore.sh --dry-run rejected the new archive");
    }

    // --- G0: capacity, firewall -------------------------------------------------------------
    let df = ctx.cmd("df").args(["-Pk", "/"]).capture().run().out;
    let mut df_fields = df.lines().nth(1).unwrap_or("").split_whitespace();
    let capacity = number(df_fields.nth(1).unwrap_or("")).unwrap_or(0);
    let available = number(df_fields.nth(1).unwrap_or("")).unwrap_or(0);
    let ram = number(&linux_mem_total()).unwrap_or(0);
    let swap = number(&linux_swap_count()).unwrap_or(0);
    let (level, summary, below) = match project::capacity(&project::host_facts(ctx)) {
        Some((level, summary, below, _)) => (level, summary, below),
        None => ("", String::new(), String::new()),
    };
    const HOST: &str = "Host capacity";
    if !(available * 100 > capacity * 10) || !(ram >= 16_777_216 || swap > 0) {
        rows.fail(
            HOST,
            "Disk free <=10% or swap absent on a host with <16 GB RAM",
        );
    } else if level == "short" {
        rows.fail(
            HOST,
            &format!("{summary} is below the Project minimum (2 vCPU / 8 GB / 60 GB)"),
        );
    } else if level == "warn" {
        rows.pass(
            HOST,
            &format!("Disk and swap OK; WARN below recommendation: {below}"),
        );
    } else {
        let summary = if summary.is_empty() {
            "capacity read"
        } else {
            &summary
        };
        rows.pass(
            HOST,
            &format!("{summary} meets 4 vCPU / 16 GB / 200 GB; disk and swap OK"),
        );
    }

    let ufw = project::root_read(ctx, &["ufw", "status"]);
    const FIREWALL: &str = "Firewall";
    if !ufw.contains("Status: active") {
        rows.fail(FIREWALL, "UFW is not active (or not readable with sudo)");
    } else {
        let mut missing = Vec::new();
        for port in ["22", "80", "443"] {
            let pattern = if port == "22" {
                re(r"(?m)^(22(/tcp)?|OpenSSH)[[:space:]]+ALLOW")
            } else {
                re(&format!(r"(?m)^{port}(/tcp)?[[:space:]]+ALLOW"))
            };
            if !pattern.is_match(&ufw) {
                missing.push(port);
            }
        }
        if missing.is_empty() {
            rows.pass(FIREWALL, "UFW active; 22, 80 and 443 allowed");
        } else {
            rows.fail(
                FIREWALL,
                &format!("UFW active but no ALLOW rule for {}", missing.join(" ")),
            );
        }
    }

    // --- G6: DNS, TLS, nginx ---------------------------------------------------------------
    let public_ip = if opts.offline {
        String::new()
    } else {
        ctx.cmd("curl")
            .args(["-fsS", "--max-time", "10", "https://api.ipify.org"])
            .capture()
            .err_null()
            .run()
            .text()
    };
    for item in ["CHAT_DOMAIN", "NOTE_DOMAIN", "PORTAL_DOMAIN"] {
        let domain = stack_get(item);
        let dns = format!("DNS {item}");
        if opts.offline {
            rows.skip(&dns, "Offline mode: public IPv4 not looked up");
        } else {
            let answer = if domain.is_empty() {
                String::new()
            } else {
                ctx.cmd("getent")
                    .args(["ahostsv4", domain.as_str()])
                    .capture()
                    .err_null()
                    .run()
                    .out
                    .lines()
                    .map(|l| l.split_whitespace().next().unwrap_or(""))
                    .collect::<Vec<_>>()
                    .join("\n")
            };
            if !domain.is_empty() && IPV4.is_match(&public_ip) && has_line(&answer, &public_ip) {
                rows.pass(&dns, "A record resolves to this server public IPv4");
            } else {
                rows.fail(&dns, "Domain A record or public IPv4 does not match");
            }
        }
        let tls = format!("TLS {item}");
        let cert = format!("/etc/letsencrypt/live/{domain}/fullchain.pem");
        if !domain.is_empty()
            && project::root(
                ctx,
                &[
                    "openssl",
                    "x509",
                    "-checkend",
                    "604800",
                    "-noout",
                    "-in",
                    &cert,
                ],
                None,
                Out::Null,
                true,
            )
            .ok()
        {
            rows.pass(&tls, "Certificate valid for more than seven days");
        } else {
            rows.fail(&tls, "Certificate absent or expires within seven days");
        }
        let https = format!("HTTPS {item}");
        if opts.offline {
            rows.skip(&https, "Offline mode: HTTPS request not sent");
        } else if !domain.is_empty()
            && ctx
                .cmd("curl")
                .args(["-fsSIL", "--max-time", "10", &format!("https://{domain}/")])
                .quiet()
                .run()
                .ok()
        {
            rows.pass(&https, "HTTPS responds");
        } else {
            rows.fail(&https, "HTTPS request failed");
        }
    }
    let timer = |unit: &str| {
        ctx.cmd("systemctl")
            .args(["is-enabled", "--quiet", unit])
            .err_null()
            .run()
            .ok()
    };
    if timer("certbot.timer") || timer("snap.certbot.renew.timer") {
        rows.pass("TLS auto-renew", "Certbot renewal timer enabled");
    } else {
        rows.fail(
            "TLS auto-renew",
            "Certbot renewal timer unavailable or disabled",
        );
    }
    if ctx.have("nginx") && project::root(ctx, &["nginx", "-t"], None, Out::Null, true).ok() {
        rows.pass("nginx config", "nginx -t passed");
    } else {
        rows.fail("nginx config", "nginx -t failed or nginx absent");
    }

    // --- Native services and loopback bindings (architecture §6) --------------------------
    let mut healthy = true;
    for service in ["postgresql", "redis-server", "mattermost", "oaos-outline"] {
        healthy &= ctx
            .cmd("systemctl")
            .args(["is-active", "--quiet", service])
            .err_null()
            .run()
            .ok();
    }
    if healthy
        && ctx
            .cmd("pg_isready")
            .args(["-h", "127.0.0.1", "-p", "5432"])
            .quiet()
            .run()
            .ok()
        && ctx
            .cmd("redis-cli")
            .args(["-h", "127.0.0.1", "ping"])
            .capture()
            .err_null()
            .run()
            .text()
            == "PONG"
    {
        rows.pass(
            "Native services",
            "PostgreSQL, Redis, Mattermost and Outline systemd services are active",
        );
    } else {
        rows.fail(
            "Native services",
            "One or more native services or local dependencies are unavailable",
        );
    }
    let portal_port = project::portal_port(ctx);
    for port in ["5432", "6379", "8065", "3000", portal_port.as_str()] {
        let check = format!("Loopback :{port}");
        match listeners(ctx, port) {
            Err(_) => rows.fail(&check, "Listener tool (ss) unavailable"),
            Ok(addrs) if addrs.is_empty() => {
                rows.fail(&check, &format!("No listener on port {port}"));
            }
            Ok(addrs) if loopback_only(&addrs) => {
                rows.pass(&check, &format!("Port {port} listens on loopback only"));
            }
            Ok(_) => rows.fail(
                &check,
                &format!("Port {port} listens on a non-loopback address"),
            ),
        }
    }
    let pg_listen = project::root_read(
        ctx,
        &[
            "runuser",
            "-u",
            "postgres",
            "--",
            "psql",
            "-X",
            "-Atqc",
            "SHOW listen_addresses",
        ],
    );
    if pg_listen == "localhost" || pg_listen == "127.0.0.1" {
        rows.pass(
            "PostgreSQL bind",
            &format!("listen_addresses = {pg_listen}"),
        );
    } else {
        let shown = if pg_listen.is_empty() {
            "unreadable"
        } else {
            &pg_listen
        };
        rows.fail(
            "PostgreSQL bind",
            &format!("listen_addresses is {shown}; expected localhost"),
        );
    }
    let ping = ctx
        .cmd("curl")
        .args([
            "-fsS",
            "--max-time",
            "5",
            "http://127.0.0.1:8065/api/v4/system/ping",
        ])
        .capture()
        .err_null()
        .run()
        .text();
    if ping.contains("\"status\":\"OK\"") {
        rows.pass("Mattermost ping", "Mattermost system ping OK");
    } else {
        rows.fail("Mattermost ping", "Mattermost system ping failed");
    }
    if ctx
        .cmd("curl")
        .args(["-fsS", "--max-time", "5", "http://127.0.0.1:3000/_health"])
        .quiet()
        .run()
        .ok()
    {
        rows.pass("Outline health", "Outline health endpoint OK");
    } else {
        rows.fail("Outline health", "Outline health endpoint failed");
    }

    // Approved per-service secret files: stack .env (installer user), outline.env (root),
    // config.json (mattermost).
    let stack = project::stack_dir(ctx);
    let mut details = Vec::new();
    let stack_env = stat(ctx, "%a %U", &format!("{stack}/.env"));
    if stack_env != format!("600 {}", user(ctx)) {
        details.push("stack/.env");
    }
    if mode_owner(ctx, "/etc/oaos/outline.env") != "600 root" {
        details.push("/etc/oaos/outline.env");
    }
    if mode_owner(ctx, "/opt/mattermost/config/config.json") != "600 mattermost" {
        details.push("config.json");
    }
    if details.is_empty() {
        rows.pass("Service secret files", "stack/.env, /etc/oaos/outline.env, Mattermost config.json are 600 with expected owners");
    } else {
        rows.fail(
            "Service secret files",
            &format!("Mode or owner wrong for: {}", details.join(" ")),
        );
    }
    let leftover: Vec<&str> = [
        "MATTERMOST_TOKEN",
        "OUTLINE_API_TOKEN",
        "OAOS_MAIL_PASSWORD",
    ]
    .into_iter()
    .filter(|key| !stack_get(key).is_empty())
    .collect();
    if leftover.is_empty() {
        rows.pass(
            "Stack gate secrets",
            "No gate token or mail password copied into stack/.env",
        );
    } else {
        rows.fail(
            "Stack gate secrets",
            &format!(
                "{} still in stack/.env; rerun mail/team to move them into the Hermes .env",
                leftover.join(" ")
            ),
        );
    }

    // --- G7 / G8 / G9 ------------------------------------------------------------------------
    let mm_token = env_get("MATTERMOST_TOKEN");
    if mm_token.is_empty() {
        rows.fail(
            "Mattermost bot",
            "MATTERMOST_TOKEN is not in the Hermes .env (G7)",
        );
    } else {
        match project::mattermost_bot_check(ctx, &mm_token) {
            Ok(result) => rows.pass("Mattermost bot", &format!("Token authenticated: {result}")),
            Err(result) => rows.fail("Mattermost bot", &format!("Token rejected: {result}")),
        }
    }
    let mm_users = env_get("MATTERMOST_ALLOWED_USERS");
    const ALLOW: &str = "Mattermost allowlist";
    if mm_users.is_empty() || !project::valid_mattermost_ids(&mm_users) {
        rows.fail(
            ALLOW,
            "MATTERMOST_ALLOWED_USERS is missing or not a list of Mattermost user IDs",
        );
    } else {
        let result = if mm_token.is_empty() {
            Err(String::new())
        } else {
            project::mattermost_ids_exist(ctx, &mm_token, &mm_users)
        };
        match result {
            Ok(result) => rows.pass(ALLOW, &format!("MATTERMOST_ALLOWED_USERS set; {result}")),
            Err(result) => {
                let result = if result.is_empty() {
                    "no bot token"
                } else {
                    &result
                };
                rows.fail(
                    ALLOW,
                    &format!("MATTERMOST_ALLOWED_USERS could not be confirmed ({result})"),
                );
            }
        }
    }
    drop(mm_token);
    rows.manual_or_confirmed(
        opts,
        "Mattermost chat",
        "mm-chat",
        "allowed Mattermost member received a reply",
        "An allowed member messages the bot and gets a reply; rerun with --confirm mm-chat",
    );
    rows.manual_or_confirmed(
        opts,
        "Mattermost deny",
        "mm-deny",
        "a member outside the allowlist received no reply",
        "A member outside MATTERMOST_ALLOWED_USERS messages the bot and gets no reply; rerun with --confirm mm-deny",
    );

    let mailbox = env_get("OAOS_MAIL_ADDRESS");
    let outline_token = env_get("OUTLINE_API_TOKEN");
    const AGENT: &str = "Outline agent token";
    if outline_token.is_empty() {
        rows.fail(AGENT, "OUTLINE_API_TOKEN is not in the Hermes .env (G8)");
    } else if mailbox.is_empty() {
        rows.fail(
            AGENT,
            "OAOS_MAIL_ADDRESS (G9) is absent; the agent account cannot be matched",
        );
    } else {
        match project::outline_agent_check(ctx, &outline_token, &mailbox) {
            Ok(result) => rows.pass(AGENT, &format!("Token authenticated: {result}")),
            Err(result) => rows.fail(AGENT, &format!("Token rejected: {result}")),
        }
    }
    drop(outline_token);
    let note = stack_get("NOTE_DOMAIN");
    if !note.is_empty() && env_get("OUTLINE_URL") == format!("https://{note}") {
        rows.pass("Outline URL", "OUTLINE_URL points at the note domain");
    } else {
        rows.fail(
            "Outline URL",
            "OUTLINE_URL is absent or does not match the note domain; rerun team",
        );
    }
    // The outline-wiki skill helper, as installed, answers read-only calls with the agent token.
    let helper = format!("{hermes_home}/skills/outline-wiki/scripts/outline.py");
    const SKILL: &str = "Outline skill";
    if !ctx.is_file(&helper) {
        rows.fail(
            SKILL,
            "outline-wiki skill is not installed; rerun the team stage after G8",
        );
    } else if !present("OUTLINE_API_TOKEN") {
        rows.fail(SKILL, "OUTLINE_API_TOKEN is not in the Hermes .env (G8)");
    } else {
        let helper_ok = stages::secret_value(ctx, "OUTLINE_API_TOKEN").is_some_and(|token| {
            let api = ctx
                .var("OAOS_OUTLINE_API")
                .unwrap_or_else(|| "http://127.0.0.1:3000".into());
            let call = |args: &[&str]| {
                ctx.cmd("python3")
                    .env("OUTLINE_URL", env_get("OUTLINE_URL"))
                    .env("OUTLINE_API_TOKEN", token.as_str())
                    .env("OUTLINE_API_BASE", api.as_str())
                    .arg(helper.as_str())
                    .args(args.iter().copied())
                    .quiet()
                    .run()
                    .ok()
            };
            call(&["whoami"]) && call(&["search", "--query", "OAOS", "--limit", "1"])
        });
        if helper_ok {
            rows.pass(SKILL, "outline-wiki helper: auth.info and a read-only search succeeded as the agent account");
        } else {
            rows.fail(SKILL, "outline-wiki helper could not call auth.info or search; check OUTLINE_URL, the token and Outline health");
        }
    }
    rows.manual_or_confirmed(
        opts,
        "Outline page",
        "outline-page",
        "the agent created a page under its own account",
        "Ask the agent to create an Outline page and confirm it is authored by the agent account; rerun with --confirm outline-page",
    );

    let imap = env_get("OAOS_MAIL_IMAP_HOST");
    let smtp = env_get("OAOS_MAIL_SMTP_HOST");
    for (kind, host) in [("IMAP", &imap), ("SMTP", &smtp)] {
        let check = format!("Bot mailbox {kind}");
        if mailbox.is_empty() || host.is_empty() || !present("OAOS_MAIL_PASSWORD") {
            rows.fail(&check, "G9 mailbox values are absent from the Hermes .env");
        } else if opts.offline {
            rows.skip(&check, &format!("Offline mode: {kind} login not attempted"));
        } else {
            match stages::mail_login(
                ctx,
                &kind.to_lowercase(),
                &mailbox,
                host,
                "OAOS_MAIL_PASSWORD",
            ) {
                Ok(()) => rows.pass(&check, &format!("{kind} login succeeded")),
                Err(result) => rows.fail(&check, &format!("{kind} login failed ({result})")),
            }
        }
    }
    rows.manual_or_confirmed(
        opts,
        "Mail flow",
        "mail-flow",
        "one message sent and one received by the bot mailbox",
        "Ask the agent to send a test mail and read a reply; rerun with --confirm mail-flow",
    );

    // --- Portal (ADR 0002) --------------------------------------------------------------------
    let portal_home = format!("{home}/oaos/portal");
    const SERVICE: &str = "Portal service";
    if !ctx.is_file(&format!("{home}/.config/systemd/user/oaos-portal.service")) {
        rows.fail(
            SERVICE,
            "oaos-portal user unit absent; run the portal stage",
        );
    } else {
        match project::portal_health(ctx) {
            Some(result) => rows.pass(
                SERVICE,
                &format!("oaos-portal answers on 127.0.0.1:{portal_port} ({result})"),
            ),
            None => rows.fail(
                SERVICE,
                &format!("oaos-portal does not answer on 127.0.0.1:{portal_port}"),
            ),
        }
    }
    portal_program(ctx, &mut rows, &home, &portal_home, &portal_port);
    let data_ok = stat(ctx, "%a", &portal_home) == "700"
        && stat(ctx, "%a %U", &format!("{portal_home}/portal.db")) == format!("600 {}", user(ctx));
    if data_ok {
        rows.pass(
            "Portal data",
            &format!("{portal_home} is 700 and portal.db is 600"),
        );
    } else {
        rows.fail(
            "Portal data",
            &format!("{portal_home} must be 700 and portal.db 600 (owner only)"),
        );
    }
    let admins = env_get("OAOS_PORTAL_ADMINS");
    const APPROVAL: &str = "Portal approval";
    if !present("OAOS_PORTAL_CALLBACK_SECRET") {
        rows.fail(
            APPROVAL,
            "OAOS_PORTAL_CALLBACK_SECRET is absent from the Hermes .env; rerun portal",
        );
    } else if admins.is_empty() || !project::valid_mattermost_ids(&admins) {
        rows.fail(
            APPROVAL,
            "OAOS_PORTAL_ADMINS has no Mattermost administrator ID; rerun portal",
        );
    } else if !TEAM_ID.is_match(&env_get("OAOS_PORTAL_TEAM_ID")) {
        rows.fail(APPROVAL, "OAOS_PORTAL_TEAM_ID is absent; rerun portal");
    } else {
        rows.pass(
            APPROVAL,
            "Callback secret, administrator IDs and team ID are set",
        );
    }
    let portal_domain = stack_get("PORTAL_DOMAIN");
    const ROUTE: &str = "Portal route";
    if opts.offline {
        rows.skip(ROUTE, "Offline mode: HTTPS request not sent");
    } else {
        let routed = !portal_domain.is_empty() && {
            let done = ctx
                .cmd("curl")
                .args([
                    "-fsS",
                    "--max-time",
                    "10",
                    &format!("https://{portal_domain}/api/portal/health"),
                ])
                .capture()
                .err_null()
                .run();
            done.ok() && PORTAL_OK.is_match(&done.text())
        };
        if routed {
            rows.pass(
                ROUTE,
                &format!("https://{portal_domain}/api/portal/ reaches the portal service"),
            );
        } else {
            rows.fail(
                ROUTE,
                "The portal HTTPS route to /api/portal/ failed; rerun ingress --recheck",
            );
        }
    }
    rows.manual_or_confirmed(
        opts,
        "Portal approval flow",
        "portal-flow",
        "an application was approved from Mattermost and the result mail arrived",
        "Apply on the portal, approve from the Mattermost DM, and check the code and result mails; rerun with --confirm portal-flow",
    );
    Ok(rows)
}

#[cfg(test)]
mod tests {
    use super::*;

    const SHELL: &str = include_str!("../../../../bootstrap/verify/project-verify.sh");

    #[test]
    fn usage_matches_the_shell_verifier() {
        let anchor = "usage() {\n  cat <<'EOF'\n";
        let start = SHELL.find(anchor).expect("anchor") + anchor.len();
        let body = &SHELL[start..];
        let end = body.find("\nEOF\n").expect("closing tag");
        assert_eq!(format!("{}\n", &body[..end]), PROJECT_USAGE);
        assert!(SHELL.contains(&format!("confirm_items='{}'", PROJECT_ITEMS.join("|"))));
    }

    #[test]
    fn row_names_and_evidence_come_from_the_shell_verifier() {
        for phrase in [
            "'Gateway user service file absent'",
            "check its token and restart the gateway",
            "'oaos-daily-backup.sh is not the current OAOS Project backup script; rerun the cron stage'",
            "databases or service data may be unreadable",
            "parts='home, PostgreSQL mattermost+outline, service data, /etc/oaos'",
            "includes $parts; newest 7 kept",
            "'Disk free <=10% or swap absent on a host with <16 GB RAM'",
            "meets 4 vCPU / 16 GB / 200 GB; disk and swap OK",
            "'UFW is not active (or not readable with sudo)'",
            "'A record resolves to this server public IPv4'",
            "'PostgreSQL, Redis, Mattermost and Outline systemd services are active'",
            "'stack/.env, /etc/oaos/outline.env, Mattermost config.json are 600 with expected owners'",
            "still in stack/.env; rerun mail/team to move them into the Hermes .env",
            "'MATTERMOST_ALLOWED_USERS is missing or not a list of Mattermost user IDs'",
            "'OAOS_MAIL_ADDRESS (G9) is absent; the agent account cannot be matched'",
            "'outline-wiki helper: auth.info and a read-only search succeeded as the agent account'",
            "'G9 mailbox values are absent from the Hermes .env'",
            "'OAOS_PORTAL_CALLBACK_SECRET is absent from the Hermes .env; rerun portal'",
            "'The portal HTTPS route to /api/portal/ failed; rerun ingress --recheck'",
            "'Apply on the portal, approve from the Mattermost DM, and check the code and result mails; rerun with --confirm portal-flow'",
        ] {
            assert!(SHELL.contains(phrase), "{phrase}");
        }
    }

    #[test]
    fn last_line_like_tail() {
        assert_eq!(last_line("a\nb\n"), "b");
        assert_eq!(last_line("a\nb"), "b");
        assert_eq!(last_line(""), "");
        assert_eq!(last_line("a\n\n"), "");
    }
}
