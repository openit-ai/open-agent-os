//! The fourteen Project stages (`do_*` in `editions/project/install.sh`, docs/spec/oaos-cli.md
//! §19). Linux (Ubuntu LTS) only. Each returns the stage's exit code: 0 done, 3 blocked,
//! anything else failed. `Err(code)` from `?` is the errexit of the Shell stage subshell: an
//! unguarded command that fails ends the stage with that command's code.
//!
//! Gate values and tokens live in the Hermes .env (owner-only); service-internal secrets and
//! the domains in `~/oaos/stack/.env` (600). Tokens reach curl through a config on stdin
//! (`curl -K -`), passwords reach psql on stdin; no secret is put on a command line.

use std::io::IsTerminal as _;
use std::sync::LazyLock;
use std::time::Duration;

use regex::Regex;
use serde_json::Value;
use sha2::{Digest as _, Sha256};

use super::ctx::{Ctx, Done, dirname};
use super::lane;
use super::project_stack as stack;
use super::project_text as text;
use super::release_bin;
use super::stages::{
    APP_PASSWORD, MAIL_ADDRESS, MAIL_HOST, Opts, Step, code, config_value, default_host,
    ensure_unattended_deny, env_get, env_put, gate_value, hermes_works, installer_stale,
    mail_login, need_hermes, private_dir, re, secret_hint, secret_set, secret_value,
    telegram_get_me, valid_user_ids,
};
use crate::platform;

/// `run_stage NAME`
pub fn run(ctx: &Ctx, opts: &Opts, stage: &str) -> i32 {
    match stage {
        "prep" => code(prep(ctx, opts)),
        "hermes" => code(hermes(ctx, opts)),
        "llm" => code(llm(ctx)),
        "telegram" => code(telegram(ctx)),
        "wiki" => code(wiki(ctx)),
        "harness" => code(harness(ctx)),
        "cron" => code(cron(ctx)),
        "stack" => code(stack::stack(ctx)),
        "ingress" => code(ingress(ctx)),
        "mail" => code(mail(ctx)),
        "team" => code(team(ctx)),
        "portal" => code(portal(ctx)),
        "gateway" => code(gateway(ctx)),
        // The Rust verifier directly (`oaos verify project`, §20); same rows and exit codes.
        "verify" => super::verifier_project::project(ctx, &[]),
        _ => 1,
    }
}

// --- Root commands, test relocation, stack environment ------------------------------------

/// Standard output of a root command.
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Out {
    Inherit,
    /// `>/dev/null`
    Null,
    /// `$(...)`
    Capture,
}

/// `run_root CMD...` with the redirections of the call site. A refused sudo is reported as
/// the Shell does: the warning reaches stderr unless the call site discards it (`2>/dev/null`),
/// and the install log either way.
pub fn root(ctx: &Ctx, args: &[&str], stdin: Option<&[u8]>, out: Out, err_null: bool) -> Done {
    if ctx.dry_run.get() {
        if out == Out::Inherit {
            ctx.info(&format!("Would run as root: {}", args.join(" ")));
        }
        return Done {
            code: 0,
            out: String::new(),
        };
    }
    let build = |run: super::ctx::Run<'_>| -> Done {
        let run = match stdin {
            Some(data) => run.stdin_data(data.to_vec()),
            None => run,
        };
        let run = match out {
            Out::Inherit => run,
            Out::Null => run.out_null(),
            Out::Capture => run.capture(),
        };
        let run = if err_null { run.err_null() } else { run };
        run.run()
    };
    if is_root() {
        return build(ctx.cmd(args[0]).args(args[1..].iter().copied()));
    }
    if ctx.have("sudo") && ctx.cmd("sudo").args(["-n", "true"]).quiet().run().ok() {
        return build(ctx.cmd("sudo").arg("-n").args(args.iter().copied()));
    }
    let message = format!("Root access unavailable; item blocked: {}", args.join(" "));
    if err_null {
        ctx.warn_hidden(&message);
    } else {
        ctx.warn(&message);
    }
    Done {
        code: 3,
        out: String::new(),
    }
}

#[cfg(unix)]
fn is_root() -> bool {
    rustix::process::geteuid().is_root()
}
#[cfg(not(unix))]
fn is_root() -> bool {
    false
}

/// `run_root CMD... [>/dev/null]`: the exit code.
pub fn root_code(ctx: &Ctx, args: &[&str], quiet_out: bool) -> i32 {
    let out = if quiet_out { Out::Null } else { Out::Inherit };
    root(ctx, args, None, out, false).code
}

/// `printf ... | run_root tee FILE >/dev/null`
pub fn root_tee(ctx: &Ctx, file: &str, content: &str) -> i32 {
    root(
        ctx,
        &["tee", file],
        Some(content.as_bytes()),
        Out::Null,
        false,
    )
    .code
}

/// `$(run_root CMD... 2>/dev/null || true)`
pub fn root_read(ctx: &Ctx, args: &[&str]) -> String {
    root(ctx, args, None, Out::Capture, true).text()
}

/// Smoke tests may relocate system paths, only together with `OAOS_TEST_MODE=1`.
fn test_root(ctx: &Ctx) -> String {
    if ctx.var_is("OAOS_TEST_MODE", "1") {
        ctx.var("OAOS_TEST_SYSTEM_ROOT").unwrap_or_default()
    } else {
        String::new()
    }
}

fn mmctl_path(ctx: &Ctx) -> String {
    match ctx.var("OAOS_TEST_MMCTL") {
        Some(test) if ctx.var_is("OAOS_TEST_MODE", "1") => test,
        _ => "/opt/mattermost/bin/mmctl".into(),
    }
}

static DIGITS: LazyLock<Regex> = LazyLock::new(|| re(r"^[0-9]+$"));

/// `project_portal_port`: 8790 (loopback); smoke tests move it only with `OAOS_TEST_MODE=1`.
pub fn portal_port(ctx: &Ctx) -> String {
    match ctx.var("OAOS_TEST_PORTAL_PORT") {
        Some(port) if ctx.var_is("OAOS_TEST_MODE", "1") && DIGITS.is_match(&port) => port,
        _ => "8790".into(),
    }
}

fn portal_dir(ctx: &Ctx) -> String {
    format!("{}/oaos/portal", ctx.home())
}

pub fn stack_dir(ctx: &Ctx) -> String {
    format!("{}/oaos/stack", ctx.home())
}

/// `stack_get KEY`: the first `KEY=` line of `~/oaos/stack/.env` (never sourced).
pub fn stack_get(ctx: &Ctx, key: &str) -> String {
    let Some(raw) = ctx.read(&format!("{}/.env", stack_dir(ctx))) else {
        return String::new();
    };
    let text = String::from_utf8_lossy(&raw);
    let prefix = format!("{key}=");
    text.split('\n')
        .find_map(|line| line.strip_prefix(&prefix).map(str::to_owned))
        .unwrap_or_default()
}

/// Python's `str.splitlines()` (the separators `stack_put` and `stack_remove` split on).
fn py_splitlines(text: &str) -> Vec<String> {
    let mut lines = Vec::new();
    let mut current = String::new();
    let mut chars = text.chars().peekable();
    while let Some(c) = chars.next() {
        match c {
            '\r' => {
                if chars.peek() == Some(&'\n') {
                    chars.next();
                }
                lines.push(std::mem::take(&mut current));
            }
            '\n' | '\x0b' | '\x0c' | '\x1c' | '\x1d' | '\x1e' | '\u{85}' | '\u{2028}'
            | '\u{2029}' => lines.push(std::mem::take(&mut current)),
            other => current.push(other),
        }
    }
    if !current.is_empty() {
        lines.push(current);
    }
    lines
}

/// Rewrites the stack .env without KEY (and with `KEY=VALUE` appended when given), through
/// an owner-only temporary file in the same directory (the Shell's Python helper).
fn stack_rewrite(ctx: &Ctx, key: &str, value: Option<&str>) -> Step {
    let file = format!("{}/.env", stack_dir(ctx));
    let current = ctx
        .read(&file)
        .map(|b| String::from_utf8_lossy(&b).into_owned());
    if current.is_none() && value.is_none() {
        return Err(1);
    }
    let prefix = format!("{key}=");
    let mut lines: Vec<String> = py_splitlines(current.as_deref().unwrap_or(""))
        .into_iter()
        .filter(|l| !l.starts_with(&prefix))
        .collect();
    if let Some(value) = value {
        lines.push(format!("{key}={value}"));
    }
    let tmp = ctx.mktemp(&format!("{}/.env.tmp-", stack_dir(ctx)))?;
    if ctx.write(&tmp, &(lines.join("\n") + "\n")).is_err() || ctx.rename(&tmp, &file).is_err() {
        ctx.rm(&tmp);
        return Err(1);
    }
    Ok(())
}

static STACK_KEY: LazyLock<Regex> = LazyLock::new(|| re(r"^[A-Z_]+$"));
static STACK_VALUE: LazyLock<Regex> = LazyLock::new(|| re(r"^[A-Za-z0-9@._/+:=-]+$"));

/// `stack_put KEY VALUE` (simple one-line literals only).
pub fn stack_put(ctx: &Ctx, key: &str, value: &str) -> Step {
    if !(STACK_KEY.is_match(key) && STACK_VALUE.is_match(value)) {
        return Err(1);
    }
    stack_rewrite(ctx, key, Some(value))
}

/// `stack_remove KEY`
fn stack_remove(ctx: &Ctx, key: &str) -> Step {
    if !STACK_KEY.is_match(key) {
        return Err(1);
    }
    let file = format!("{}/.env", stack_dir(ctx));
    let Some(raw) = ctx.read(&file) else {
        return Ok(());
    };
    let prefix = format!("{key}=");
    if !String::from_utf8_lossy(&raw)
        .split('\n')
        .any(|l| l.starts_with(&prefix))
    {
        return Ok(());
    }
    stack_rewrite(ctx, key, None)
}

/// `printf '%s' VALUE | oaos_secret_set KEY 2>/dev/null` (stdin drops one trailing LF, CR).
fn secret_set_stdin(ctx: &Ctx, key: &str, value: &str) -> i32 {
    let value = value.strip_suffix('\n').unwrap_or(value);
    let value = value.strip_suffix('\r').unwrap_or(value);
    secret_set(ctx, key, value)
}

/// `oaos_secret_present KEY`
pub(super) fn secret_present(ctx: &Ctx, key: &str) -> bool {
    env_get(ctx, key).is_some()
}

/// Earlier releases kept gate secrets in `~/oaos/stack/.env`: move each into the Hermes .env
/// (stdin, never argv) unless it is already there, then drop the stack copy.
fn migrate_stack_secret(ctx: &Ctx, key: &str) -> Step {
    let value = stack_get(ctx, key);
    if value.is_empty() {
        return Ok(());
    }
    if !secret_present(ctx, key) {
        if secret_set_stdin(ctx, key, &value) != 0 {
            ctx.warn(&format!("Could not move {key} into the Hermes .env."));
            return Err(3);
        }
        ctx.info(&format!(
            "Moved {key} from the stack .env into the Hermes .env."
        ));
    }
    drop(value);
    stack_remove(ctx, key).map_err(|_| 1)
}

static DOMAIN: LazyLock<Regex> =
    LazyLock::new(|| re(r"^[a-zA-Z0-9]([a-zA-Z0-9.-]*[a-zA-Z0-9])?\.[a-zA-Z]{2,}$"));

/// `project_domain KEY`: the G6 domain, or `chat.`/`note.`/`portal.` of `OAOS_BASE_DOMAIN`.
pub fn project_domain(ctx: &Ctx, key: &str) -> Option<String> {
    let mut value = gate_value(ctx, key).unwrap_or_default();
    if value.is_empty()
        && let Some(base) = gate_value(ctx, "OAOS_BASE_DOMAIN")
    {
        value = match key {
            "OAOS_CHAT_DOMAIN" => format!("chat.{base}"),
            "OAOS_NOTE_DOMAIN" => format!("note.{base}"),
            "OAOS_PORTAL_DOMAIN" => format!("portal.{base}"),
            _ => value,
        };
    }
    DOMAIN.is_match(&value).then_some(value)
}

/// `oaos_python ARGS...`: the Python 3 command (BLOCKED message and 3 when absent).
fn python(ctx: &Ctx) -> Result<String, i32> {
    lane::python(ctx)
}

/// `dpkg-query` reports the package installed.
pub fn native_installed(ctx: &Ctx, package: &str) -> bool {
    ctx.cmd("dpkg-query")
        .args(["-W", "-f=${Status}", package])
        .capture()
        .err_null()
        .run()
        .out
        .contains("install ok installed")
}

/// `project_gateway_running`: `hermes gateway status` reports a running gateway.
pub(super) fn gateway_running(ctx: &Ctx) -> bool {
    let status = ctx
        .cmd("hermes")
        .args(["gateway", "status"])
        .capture()
        .err_null()
        .run()
        .text();
    lane::status_text_running(&status)
}

/// A gateway that is already installed and running must reload new credentials.
fn restart_gateway_if_running(ctx: &Ctx, what: &str) -> Step {
    let unit = format!("{}/.config/systemd/user/hermes-gateway.service", ctx.home());
    if !ctx.is_file(&unit) || !gateway_running(ctx) {
        return Ok(());
    }
    if !ctx
        .cmd("hermes")
        .args(["gateway", "restart"])
        .quiet()
        .run()
        .ok()
    {
        ctx.warn(&format!(
            "Gateway restart after {what} setup failed; run hermes gateway restart."
        ));
        return Err(3);
    }
    ctx.info(&format!("Gateway restarted to load the {what} settings."));
    Ok(())
}

fn blocked_if(blocked: bool) -> Step {
    if blocked { Err(3) } else { Ok(()) }
}

// --- prep (G0: host capacity, ports, SSH and firewall) --------------------------------------

const PORTS: [(&str, &str); 7] = [
    ("80", "nginx"),
    ("443", "nginx"),
    ("3000", "oaos-outline"),
    ("5432", "postgresql"),
    ("6379", "redis-server"),
    ("8065", "mattermost"),
    ("8790", "oaos-portal"),
];

/// `project_host_facts`: "cpus mem_kib disk_kib" (disk = size of /).
pub(super) fn host_facts(ctx: &Ctx) -> String {
    if ctx.var_is("OAOS_TEST_MODE", "1")
        && let Some(facts) = ctx.var("OAOS_TEST_HOST_FACTS")
    {
        return facts;
    }
    let cpus = ctx.cmd("nproc").capture().run().text();
    let mem = std::fs::read_to_string("/proc/meminfo")
        .unwrap_or_default()
        .lines()
        .filter(|l| l.starts_with("MemTotal:"))
        .filter_map(|l| l.split_whitespace().nth(1).map(str::to_owned))
        .collect::<Vec<_>>()
        .join("\n");
    let df = ctx.cmd("df").args(["-Pk", "/"]).capture().run().out;
    let disk = df
        .lines()
        .nth(1)
        .map(|l| l.split_whitespace().nth(1).unwrap_or("").to_owned())
        .unwrap_or_default();
    format!("{cpus} {mem} {disk}")
}

/// `project_capacity`: (level, summary, below-recommendation, below-minimum).
pub(super) fn capacity(facts: &str) -> Option<(&'static str, String, String, String)> {
    let fields: Vec<&str> = facts.split_whitespace().collect();
    let [cpus, mem, disk] = fields.as_slice() else {
        return None;
    };
    if ![cpus, mem, disk].iter().all(|v| DIGITS.is_match(v)) {
        return None;
    }
    let (cpus, mem, disk): (u64, u64, u64) =
        (cpus.parse().ok()?, mem.parse().ok()?, disk.parse().ok()?);
    let mut below = Vec::new();
    let mut short = Vec::new();
    if cpus < 4 {
        below.push(format!("{cpus} vCPU < 4"));
    }
    if mem < 15_728_640 {
        below.push(format!("{} GiB RAM < 16 GB", mem / 1_048_576));
    }
    if disk < 180_000_000 {
        below.push(format!("{} GB disk < 200 GB", disk / 1_000_000));
    }
    if cpus < 2 {
        short.push("vCPU");
    }
    if mem < 7_340_032 {
        short.push("RAM");
    }
    if disk < 60_000_000 {
        short.push("disk");
    }
    let level = if !short.is_empty() {
        "short"
    } else if !below.is_empty() {
        "warn"
    } else {
        "ok"
    };
    Some((
        level,
        format!(
            "{cpus} vCPU / {} GiB / {} GB",
            mem / 1_048_576,
            disk / 1_000_000
        ),
        below.join(";"),
        short.join(" "),
    ))
}

fn host_capacity(ctx: &Ctx) -> i32 {
    let Some((level, summary, below, short)) = capacity(&host_facts(ctx)) else {
        ctx.warn("G0: host capacity could not be read.");
        return 3;
    };
    match level {
        "ok" => ctx.info(&format!(
            "G0: host capacity {summary} meets the 4 vCPU / 16 GB / 200 GB recommendation."
        )),
        "warn" => ctx.warn(&format!("G0 WARN: {summary} is below the recommended 4 vCPU / 16 GB / 200 GB ({below}). The Outline build and five services may be slow.")),
        _ => {
            if !ctx.var_is("OAOS_ALLOW_SMALL_HOST", "1") {
                ctx.warn(&format!("G0 BLOCKED: {summary} is below the Project minimum of 2 vCPU / 8 GB / 60 GB ({short}). Use a larger VPS, or set OAOS_ALLOW_SMALL_HOST=1 to continue knowingly."));
                return 3;
            }
            ctx.warn(&format!("G0: {summary} is below the Project minimum ({short}); continuing because OAOS_ALLOW_SMALL_HOST=1."));
        }
    }
    0
}

/// `platform_listeners PORT`: Ok(true) when something listens; Err when ss cannot tell.
fn has_listener(ctx: &Ctx, port: &str) -> Result<bool, i32> {
    if !ctx.have("ss") {
        return Err(3);
    }
    let done = ctx
        .cmd("ss")
        .args(["-Hltn", &format!("sport = :{port}")])
        .capture()
        .err_null()
        .run();
    if !done.ok() {
        return Err(done.code);
    }
    Ok(done
        .out
        .lines()
        .any(|l| l.split_whitespace().nth(3).is_some()))
}

fn port_owner_installed(ctx: &Ctx, owner: &str) -> bool {
    match owner {
        "oaos-outline" => std::path::Path::new("/etc/systemd/system/oaos-outline.service").exists(),
        "oaos-portal" => ctx.exists(&format!(
            "{}/.config/systemd/user/oaos-portal.service",
            ctx.home()
        )),
        _ => native_installed(ctx, owner),
    }
}

fn port_precheck(ctx: &Ctx) -> i32 {
    let mut conflicts = Vec::new();
    for (port, owner) in PORTS {
        match has_listener(ctx, port) {
            Err(_) => {
                ctx.warn("G0: listener check unavailable (ss missing); install iproute2.");
                return 3;
            }
            Ok(false) => continue,
            Ok(true) => {}
        }
        if !port_owner_installed(ctx, owner) {
            conflicts.push(format!("{port} (expected {owner})"));
        }
    }
    if !conflicts.is_empty() {
        ctx.warn(&format!("G0 BLOCKED: port(s) already in use by another program: {}. Stop or move that service, then rerun prep.", conflicts.join(" ")));
        return 3;
    }
    0
}

/// `ssh_ports`: 22, the ports sshd listens on, and the port of this SSH session (sort -un).
fn ssh_ports(ctx: &Ctx) -> Vec<String> {
    let mut ports = vec!["22".to_owned()];
    for line in root_read(ctx, &["sshd", "-T"]).lines() {
        let fields: Vec<&str> = line.split_whitespace().collect();
        if fields.first() == Some(&"port") {
            let port = fields.get(1).copied().unwrap_or("");
            if DIGITS.is_match(port) {
                ports.push(port.to_owned());
            }
        }
    }
    if let Some(connection) = ctx.var("SSH_CONNECTION") {
        let port = connection
            .lines()
            .map(|l| l.split_whitespace().nth(3).unwrap_or(""))
            .collect::<Vec<_>>()
            .join("\n");
        if DIGITS.is_match(&port) {
            ports.push(port);
        }
    }
    let number = |p: &str| p.parse::<u128>().unwrap_or(u128::MAX);
    ports.sort_by_key(|p| number(p));
    ports.dedup_by_key(|p| number(p));
    ports
}

fn ssh_key_report(ctx: &Ctx) {
    let keys = format!(
        "{}/.ssh/authorized_keys",
        ctx.var("HOME").unwrap_or_default()
    );
    let has_key = ctx.nonempty(&keys)
        && ctx.read(&keys).is_some_and(|b| {
            String::from_utf8_lossy(&b)
                .split('\n')
                .any(|l| l.starts_with("ssh-") || l.starts_with("ecdsa-") || l.starts_with("sk-"))
        });
    if has_key {
        ctx.info("G0: SSH key login is configured for this account (authorized_keys present).");
    } else {
        ctx.warn(&format!("G0 WARN: no SSH public key in {keys}. Add one (ssh-copy-id) before relying on key login."));
    }
    let settings = root_read(ctx, &["sshd", "-T"]);
    if settings
        .split('\n')
        .any(|l| l == "passwordauthentication yes")
    {
        ctx.warn("G0 WARN: SSH password login is enabled. After key login works, set PasswordAuthentication no.");
    }
}

/// Rules first (SSH, 80, 443), then enable: an inactive UFW never cuts the SSH session.
fn firewall_setup(ctx: &Ctx) -> i32 {
    if !ctx.have("ufw") {
        ctx.warn("G0: ufw is not installed.");
        return 3;
    }
    let mut ports = ssh_ports(ctx);
    ports.extend(["80".to_owned(), "443".to_owned()]);
    for port in ports {
        if root_code(ctx, &["ufw", "allow", &format!("{port}/tcp")], true) != 0 {
            return 3;
        }
    }
    let status = root_read(ctx, &["ufw", "status"]);
    if status.contains("Status: active") {
        return 0;
    }
    if ctx.var("OAOS_UFW_ENABLE").as_deref() == Some("0") {
        ctx.warn("G0: UFW stays inactive because OAOS_UFW_ENABLE=0; verify reports it.");
        return 0;
    }
    if root_code(ctx, &["ufw", "--force", "enable"], true) != 0 {
        return 3;
    }
    ctx.info(&format!("Changed host setting: enabled UFW allowing SSH ({}), 80 and 443. Undo with: sudo ufw disable", ssh_ports(ctx).join(",")));
    0
}

/// `run_root apt-get update >/dev/null && run_root env DEBIAN_FRONTEND=noninteractive
/// apt-get install -y PKG... >/dev/null`
pub fn apt_install(ctx: &Ctx, packages: &[&str]) -> bool {
    if root_code(ctx, &["apt-get", "update"], true) != 0 {
        return false;
    }
    let mut args = vec![
        "env",
        "DEBIAN_FRONTEND=noninteractive",
        "apt-get",
        "install",
        "-y",
    ];
    args.extend(packages);
    root_code(ctx, &args, true) == 0
}

const LOGIND_CONF: &str = "/etc/systemd/logind.conf.d/oaos-project.conf";

fn prep(ctx: &Ctx, opts: &Opts) -> Step {
    let home = ctx.home();
    private_dir(ctx, &format!("{home}/.oaos"))?;
    private_dir(ctx, &format!("{home}/.oaos/logs"))?;
    private_dir(ctx, &format!("{home}/.oaos/backups"))?;
    ctx.mkdir_p(&format!("{home}/.oaos-install"))?;
    let mut blocked = host_capacity(ctx) != 0;
    blocked |= port_precheck(ctx) != 0;
    let missing: Vec<&str> = [
        "git",
        "curl",
        "xz-utils",
        "ca-certificates",
        "nginx",
        "certbot",
        "python3-certbot-nginx",
        "ufw",
        "rsync",
        "iproute2",
        "openssl",
    ]
    .into_iter()
    .filter(|pkg| !ctx.have("dpkg-query") || !native_installed(ctx, pkg))
    .collect();
    if !missing.is_empty() {
        if ctx.have("apt-get") {
            blocked |= !apt_install(ctx, &missing);
        } else {
            ctx.warn("Package manager unavailable; required packages need manual installation.");
            blocked = true;
        }
    }
    ssh_key_report(ctx);
    blocked |= firewall_setup(ctx) != 0;
    blocked |= lane::swap_prepare(ctx) != 0;
    if !opts.timezone.is_empty()
        && lane::timezone_get(ctx) != opts.timezone
        && lane::timezone_set(ctx, &opts.timezone) != 0
    {
        blocked = true;
    }
    if !std::path::Path::new(LOGIND_CONF).is_file() {
        if root_code(
            ctx,
            &["install", "-d", "-m", "755", "/etc/systemd/logind.conf.d"],
            false,
        ) == 0
        {
            blocked |= root_tee(ctx, LOGIND_CONF, text::LOGIND) != 0;
            ctx.warn("The logind drop-in takes effect after a safe logind restart or reboot.");
        } else {
            blocked = true;
        }
    }
    blocked |= root_code(
        ctx,
        &[
            "systemctl",
            "mask",
            "sleep.target",
            "suspend.target",
            "hibernate.target",
            "hybrid-sleep.target",
        ],
        true,
    ) != 0;
    blocked_if(blocked)
}

// --- hermes, llm (G1), telegram (G2, G3), gateway -----------------------------------------

fn hermes(ctx: &Ctx, opts: &Opts) -> Step {
    if hermes_works(ctx) {
        return Ok(());
    }
    if !ctx.have("curl") {
        ctx.warn("curl is required to download Hermes.");
        return Err(3);
    }
    let cache = format!("{}/.oaos/cache", ctx.home());
    ctx.mkdir_p(&cache)?;
    let installer = format!("{cache}/hermes-install.sh");
    if installer_stale(ctx, &installer) {
        ctx.rm(&installer);
        let fetched = ctx
            .cmd("curl")
            .args([
                "-fsSL",
                "--proto",
                "=https",
                "--proto-redir",
                "=https",
                "--connect-timeout",
                "10",
                "--retry",
                "2",
                "https://hermes-agent.nousresearch.com/install.sh",
                "-o",
                installer.as_str(),
            ])
            .run();
        if !fetched.ok() {
            ctx.rm(&installer);
            ctx.warn("Hermes installer download failed.");
            return Err(1);
        }
    }
    if !ctx.nonempty(&installer) {
        ctx.rm(&installer);
        ctx.warn("Hermes installer is empty.");
        return Err(1);
    }
    if !ctx.cmd("bash").args(["-n", installer.as_str()]).run().ok() {
        ctx.rm(&installer);
        ctx.warn("Downloaded installer failed syntax validation.");
        return Err(1);
    }
    let actual = platform::sha256(&ctx.fsp(&installer)).map_err(|_| 1)?;
    println!("{actual}  {installer}");
    if ctx
        .var("OAOS_HERMES_INSTALLER_SHA256")
        .is_some_and(|p| p != actual)
    {
        ctx.rm(&installer);
        ctx.warn("Hermes installer checksum mismatch.");
        return Err(1);
    }
    if !opts.yes {
        let approved = std::io::stdin().is_terminal() && {
            eprint!("Run the saved Hermes installer? [y/N] ");
            let mut answer = String::new();
            let _ = std::io::stdin().read_line(&mut answer);
            let answer = answer.trim_end_matches(['\n', '\r']);
            answer == "y" || answer == "Y"
        };
        if !approved {
            ctx.warn("Hermes installer awaits approval (--yes).");
            return Err(3);
        }
    }
    if !ctx.cmd("bash").arg(installer.as_str()).run().ok() {
        return Err(1);
    }
    lane::hermes_path(ctx, true);
    if !hermes_works(ctx) {
        ctx.warn("Hermes is not on PATH after installation; open a new shell.");
        return Err(3);
    }
    Ok(())
}

/// G1 passes only when a bounded model request answers (as in Personal).
fn llm(ctx: &Ctx) -> Step {
    need_hermes(ctx)?;
    let model = config_value(ctx, "model");
    if !model.is_empty() && model != "null" && lane::chat_probe(ctx) {
        ctx.info("G1: model probe answered.");
        return Ok(());
    }
    ctx.warn(&format!("G1: no working model yet. Choose a provider (https://opencode.ai/go or https://hermes-agent.nousresearch.com/docs/integrations/providers), then either run 'hermes setup --portal' or store the provider key with '{}' and pick the model with 'hermes model'. Rerun this stage; it passes when a test request answers.", secret_hint("<PROVIDER>_API_KEY")));
    Err(3)
}

fn telegram(ctx: &Ctx) -> Step {
    need_hermes(ctx)?;
    let token = config_value(ctx, "TELEGRAM_BOT_TOKEN");
    if token.is_empty() || token == "null" {
        ctx.warn(&format!(
            "G2: create a bot at https://t.me/BotFather (/newbot) and store its token with '{}'.",
            secret_hint("TELEGRAM_BOT_TOKEN")
        ));
        return Err(3);
    }
    if let Err(result) = telegram_get_me(ctx, &token) {
        ctx.warn(&format!("G2: Telegram getMe failed ({result}). Store the token again with '{}' and retry; https://t.me/BotFather", secret_hint("TELEGRAM_BOT_TOKEN")));
        return Err(3);
    }
    drop(token);
    let users = config_value(ctx, "TELEGRAM_ALLOWED_USERS");
    if users.is_empty() || users == "null" || !valid_user_ids(&users) {
        ctx.warn(&format!("G3: get your numeric ID at https://t.me/userinfobot and store it (comma-separated numbers only) with '{}'.", secret_hint("TELEGRAM_ALLOWED_USERS")));
        return Err(3);
    }
    restart_gateway_if_running(ctx, "Telegram")
}

fn gateway(ctx: &Ctx) -> Step {
    need_hermes(ctx)?;
    if ctx.stage_status("telegram") != "done" {
        ctx.warn("Gateway waits for the telegram stage (G2/G3); starting it first would run without the bot.");
        return Err(3);
    }
    ensure_unattended_deny(ctx)?;
    if !gateway_running(ctx)
        && !ctx
            .cmd("hermes")
            .args(["gateway", "install", "--start-on-login", "--start-now"])
            .out_null()
            .run()
            .ok()
    {
        return Err(1);
    }
    if lane::gateway_autostart(ctx, "ensure") != 0 {
        return Err(3);
    }
    if !gateway_running(ctx) {
        ctx.warn("Gateway is not running after install; inspect hermes gateway status.");
        return Err(3);
    }
    Ok(())
}

// --- wiki, harness, cron -------------------------------------------------------------------

fn wiki(ctx: &Ctx) -> Step {
    let wiki = format!("{}/data/wiki", ctx.home());
    if ctx.exists(&wiki) {
        if !ctx.is_dir(&format!("{wiki}/.git")) {
            ctx.warn("Wiki path already exists but is not a git repository; preserving it.");
            return Err(3);
        }
        if !ctx
            .cmd("git")
            .args(["-C", wiki.as_str(), "log", "-1", "--format=%h"])
            .quiet()
            .run()
            .ok()
        {
            ctx.warn("Existing wiki has no commit; preserving it.");
            return Err(3);
        }
        return Ok(());
    }
    ctx.mkdir_p(&dirname(&wiki))?;
    ctx.cmd("git")
        .args(["init", "-q", "-b", "main", wiki.as_str()])
        .run()
        .check()?;
    ctx.write(&format!("{wiki}/index.md"), text::WIKI_INDEX)?;
    ctx.write(&format!("{wiki}/README.md"), text::WIKI_README)?;
    ctx.write(&format!("{wiki}/.gitignore"), text::WIKI_GITIGNORE)?;
    ctx.cmd("git")
        .args([
            "-C",
            wiki.as_str(),
            "add",
            "index.md",
            "README.md",
            ".gitignore",
        ])
        .run()
        .check()?;
    ctx.cmd("git")
        .args([
            "-C",
            wiki.as_str(),
            "-c",
            "user.name=OAOS Bootstrap",
            "-c",
            "user.email=bootstrap@localhost",
            "commit",
            "-qm",
            "wiki: seed project index",
        ])
        .run()
        .check()?;
    Ok(())
}

fn harness(ctx: &Ctx) -> Step {
    let home = lane::hermes_home(ctx).unwrap_or_default();
    if home.is_empty() || !home.starts_with('/') {
        ctx.warn("Hermes home could not be resolved; harness not written.");
        return Err(3);
    }
    ctx.mkdir_p(&format!("{home}/memories"))?;
    for name in ["SOUL", "USER", "MEMORY"] {
        let target = if name == "SOUL" {
            format!("{home}/SOUL.md")
        } else {
            format!("{home}/memories/{name}.md")
        };
        if ctx.exists(&target) {
            continue;
        }
        let mut body =
            String::from("<!-- Draft — refine through conversation. Do not store secrets. -->\n");
        let template = format!("{}/harness/templates/{name}.md", ctx.repo);
        let Some(raw) = ctx.read(&template) else {
            ctx.write(&target, &body)?;
            eprintln!("cat: {template}: No such file or directory");
            return Err(1);
        };
        body.push_str(&String::from_utf8_lossy(&raw));
        ctx.write(&target, &body)?;
    }
    Ok(())
}

/// Installs `editions/project/backup.sh` as the cron script. An identical, legacy or
/// OAOS-managed copy is replaced; anything else is an operator change and is preserved.
fn install_backup_script(ctx: &Ctx, script: &str) -> Step {
    let source = format!("{}/editions/project/backup.sh", ctx.repo);
    if ctx.exists(script) || ctx.is_link(script) {
        if ctx.same(&source, script) {
            return Ok(());
        }
        let current = ctx.read(script);
        let legacy = current.as_deref() == Some(text::LEGACY_BACKUP.as_bytes());
        let line2 = current
            .as_deref()
            .map(|b| {
                String::from_utf8_lossy(b)
                    .split('\n')
                    .nth(1)
                    .unwrap_or("")
                    .to_owned()
            })
            .unwrap_or_default();
        if !legacy && line2 != text::BACKUP_MARKER {
            ctx.warn(&format!("Existing script {script} was changed by an operator; preserving it. Review it, then remove it and rerun cron."));
            return Err(3);
        }
        ctx.info("Upgrading the OAOS backup script (databases, service data, stack secrets).");
    }
    let staged = ctx.mktemp(&format!("{script}.tmp"))?;
    let copied = ctx
        .read(&source)
        .is_some_and(|b| std::fs::write(ctx.fsp(&staged), b).is_ok())
        && ctx.chmod(&staged, 0o700).is_ok()
        && ctx.rename(&staged, script).is_ok();
    if !copied {
        ctx.rm(&staged);
        return Err(1);
    }
    Ok(())
}

fn cron(ctx: &Ctx) -> Step {
    const NAME: &str = "oaos-daily-backup";
    need_hermes(ctx)?;
    let scripts = format!("{}/scripts", lane::hermes_home(ctx).unwrap_or_default());
    ctx.mkdir_p(&scripts)?;
    private_dir(ctx, &format!("{}/.oaos/backups", ctx.home()))?;
    install_backup_script(ctx, &format!("{scripts}/{NAME}.sh"))?;
    let list = || {
        let done = ctx
            .cmd("hermes")
            .args(["cron", "list", "--all"])
            .capture()
            .err_null()
            .run();
        if done.ok() { Ok(done.out) } else { Err(3) }
    };
    if !list()?.contains(NAME) {
        // The cron CLI resolves --script relative to the Hermes scripts directory.
        let created = ctx
            .cmd("hermes")
            .args([
                "cron",
                "create",
                "--name",
                NAME,
                "--script",
                &format!("{NAME}.sh"),
                "--no-agent",
                "--deliver",
                "local",
                "0 3 * * *",
            ])
            .out_null()
            .run();
        if !created.ok() {
            return Err(1);
        }
    }
    if !list()?.contains(NAME) {
        return Err(3);
    }
    Ok(())
}

// --- ingress (G6: DNS, nginx and TLS) -----------------------------------------------------

static IPV4: LazyLock<Regex> = LazyLock::new(|| re(r"^[0-9]+\.[0-9]+\.[0-9]+\.[0-9]+$"));
static ACME_EMAIL: LazyLock<Regex> = LazyLock::new(|| re(r"^[^\s@]+@[^\s@]+\.[^\s@]+$"));
static INTERVAL: LazyLock<Regex> = LazyLock::new(|| re(r"^[1-9][0-9]*$"));

const DOMAIN_KEYS: [&str; 3] = ["CHAT_DOMAIN", "NOTE_DOMAIN", "PORTAL_DOMAIN"];

fn dns_ok(ctx: &Ctx, domain: &str, ip: &str) -> bool {
    ctx.cmd("getent")
        .args(["ahostsv4", domain])
        .capture()
        .err_null()
        .run()
        .out
        .lines()
        .map(|l| l.split_whitespace().next().unwrap_or(""))
        .any(|a| a == ip)
}

/// Polls until every domain resolves to IP or `OAOS_DNS_TIMEOUT` seconds (default 600) pass.
fn dns_wait(ctx: &Ctx, ip: &str) -> Step {
    let timeout = ctx
        .var("OAOS_DNS_TIMEOUT")
        .filter(|t| DIGITS.is_match(t))
        .unwrap_or_else(|| "600".into());
    let interval = ctx
        .var("OAOS_DNS_INTERVAL")
        .filter(|t| INTERVAL.is_match(t))
        .unwrap_or_else(|| "15".into());
    let start = std::time::Instant::now();
    let limit: u64 = timeout.parse().unwrap_or(u64::MAX);
    loop {
        let pending: Vec<String> = DOMAIN_KEYS
            .iter()
            .filter(|k| !dns_ok(ctx, &stack_get(ctx, k), ip))
            .map(|k| stack_get(ctx, k))
            .collect();
        if pending.is_empty() {
            return Ok(());
        }
        if start.elapsed().as_secs() >= limit {
            ctx.warn(&format!("G6: after {timeout}s these A records still do not resolve to this server ({ip}): {}. Add or fix them at the DNS provider, then rerun ingress.", pending.join(" ")));
            return Err(3);
        }
        ctx.info(&format!(
            "G6: waiting for DNS ({} -> {ip})...",
            pending.join(" ")
        ));
        std::thread::sleep(Duration::from_secs(interval.parse().unwrap_or(15)));
    }
}

fn render_vhost(ctx: &Ctx, template: &str, portal_root: &str) -> Result<String, i32> {
    let Some(raw) = ctx.read(template) else {
        eprintln!("sed: can't read {template}: No such file or directory");
        return Err(2);
    };
    let text = String::from_utf8_lossy(&raw)
        .replace("__CHAT_DOMAIN__", &stack_get(ctx, "CHAT_DOMAIN"))
        .replace("__NOTE_DOMAIN__", &stack_get(ctx, "NOTE_DOMAIN"))
        .replace("__PORTAL_DOMAIN__", &stack_get(ctx, "PORTAL_DOMAIN"))
        .replace("__PORTAL_ROOT__", portal_root)
        .replace("__PORTAL_PORT__", &portal_port(ctx));
    Ok(text.trim_end_matches('\n').to_owned())
}

const PAGE_MARKER: &str = "<!-- OAOS Project managed portal -->";

/// The managed portal page (ADR 0002 §2.6): rendered from `~/oaos/portal/site.md` plus the
/// built-in guide. A page without the managed marker is an operator's own page and is kept.
fn portal_page_install(ctx: &Ctx, sys: &str, web_root: &str) -> Step {
    let py = python(ctx)?;
    let page = ctx
        .cmd(&py)
        .args([
            format!("{}/editions/project/portal/render-site.py", ctx.repo),
            format!("{}/site.md", portal_dir(ctx)),
            stack_get(ctx, "CHAT_DOMAIN"),
            stack_get(ctx, "NOTE_DOMAIN"),
        ])
        .capture()
        .run();
    if !page.ok() {
        return Err(3);
    }
    let page = page.text();
    let file = format!("{sys}{web_root}/index.html");
    let current = root_read(ctx, &["cat", &file]);
    if current.is_empty() || (current.starts_with(PAGE_MARKER) && current != page) {
        if root_tee(ctx, &file, &format!("{page}\n")) != 0 {
            return Err(3);
        }
        if !current.is_empty() {
            ctx.info("Portal page updated (managed page; operator text comes from ~/oaos/portal/site.md).");
        }
    } else if !current.starts_with(PAGE_MARKER) {
        ctx.warn(&format!(
            "Portal page {web_root}/index.html is not managed by OAOS; preserving it."
        ));
    }
    Ok(())
}

/// `~/oaos/portal` (0700) holds the operator text site.md (kept across reruns), the managed
/// service program in `bin/` (the oaos-portal binary or the Python fallback `oaos-portal.py`)
/// and portal.db (0600, created by the service).
fn portal_site_ensure(ctx: &Ctx) -> Step {
    let dir = portal_dir(ctx);
    private_dir(ctx, &dir).map_err(|_| 1)?;
    if ctx.exists(&format!("{dir}/site.md")) {
        return Ok(());
    }
    let py = python(ctx).map_err(|_| 1)?;
    let site = ctx
        .cmd(&py)
        .args([
            format!("{}/editions/project/portal/render-site.py", ctx.repo),
            "--default-site".into(),
        ])
        .capture()
        .run();
    let tmp = format!("{dir}/site.md.tmp");
    if !(ctx.write(&tmp, &site.out).is_ok()
        && site.ok()
        && ctx.chmod(&tmp, 0o600).is_ok()
        && ctx.rename(&tmp, &format!("{dir}/site.md")).is_ok())
    {
        return Err(1);
    }
    ctx.info(&format!("Created {dir}/site.md: edit the introduction and contact there, then rerun the portal stage."));
    Ok(())
}

fn sha256_hex(text: &str) -> String {
    Sha256::digest(text.as_bytes())
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect()
}

fn ingress(ctx: &Ctx) -> Step {
    let sys = test_root(ctx);
    let web_root = "/var/www/oaos-portal";
    if !ctx.have("nginx") || !ctx.have("certbot") {
        ctx.warn("nginx and certbot nginx plugin required; run prep.");
        return Err(3);
    }
    let email = gate_value(ctx, "OAOS_ACME_EMAIL")
        .or_else(|| gate_value(ctx, "OAOS_MAIL_ADDRESS"))
        .unwrap_or_default();
    if !ACME_EMAIL.is_match(&email) {
        ctx.warn(&format!("G6: no certificate e-mail. Store the G9 bot address with '{}' (used by default) or a separate one with '{}'.", secret_hint("OAOS_MAIL_ADDRESS"), secret_hint("OAOS_ACME_EMAIL")));
        return Err(3);
    }
    for key in DOMAIN_KEYS {
        if stack_get(ctx, key).is_empty() {
            ctx.warn(&format!("G6: {key} is missing from the stack environment; run stack with the domain values first."));
            return Err(3);
        }
    }
    let ip = ctx
        .cmd("curl")
        .args(["-fsS", "--max-time", "10", "https://api.ipify.org"])
        .capture()
        .err_null()
        .run()
        .text();
    if !IPV4.is_match(&ip) {
        ctx.warn("Public IPv4 lookup failed; check network and retry.");
        return Err(3);
    }
    dns_wait(ctx, &ip)?;
    let dirs = [
        format!("{sys}{web_root}"),
        format!("{sys}/etc/nginx/sites-available"),
        format!("{sys}/etc/nginx/sites-enabled"),
    ];
    if root_code(
        ctx,
        &["install", "-d", "-m", "755", &dirs[0], &dirs[1], &dirs[2]],
        false,
    ) != 0
    {
        return Err(3);
    }
    portal_site_ensure(ctx).map_err(|_| 3)?;
    portal_page_install(ctx, &sys, web_root).map_err(|_| 3)?;
    // Managed vhosts carry the hash of their rendered template. A new template or domain
    // re-renders the file; certbot then reinstalls the certificate into it.
    let mut reinstall: Vec<String> = Vec::new();
    for (name, key) in [
        ("chat", "CHAT_DOMAIN"),
        ("note", "NOTE_DOMAIN"),
        ("portal", "PORTAL_DOMAIN"),
    ] {
        let domain = stack_get(ctx, key);
        let template = format!("{}/editions/project/ingress/{name}.conf", ctx.repo);
        let target = format!("{sys}/etc/nginx/sites-available/oaos-{name}.conf");
        let rendered = render_vhost(ctx, &template, web_root)?;
        let hash = sha256_hex(&format!("{rendered}\n"));
        let current = root_read(ctx, &["cat", &target]);
        if !current.is_empty() && !current.starts_with("# OAOS Project managed vhost") {
            ctx.warn(&format!(
                "Existing nginx vhost {target} is not managed by OAOS; preserving it."
            ));
            return Err(3);
        }
        if current.is_empty() || !current.contains(&format!("# OAOS template sha256: {hash}")) {
            let mut lines = rendered.split('\n');
            let mut content = format!(
                "{}\n# OAOS template sha256: {hash}\n",
                lines.next().unwrap_or("")
            );
            for line in lines {
                content.push_str(line);
                content.push('\n');
            }
            if root_tee(ctx, &target, &content) != 0 {
                return Err(3);
            }
            if !current.is_empty() {
                ctx.info(&format!(
                    "Re-rendered {target} (template or domain changed)."
                ));
                reinstall.push(domain.clone());
            }
        }
        let link = format!("{sys}/etc/nginx/sites-enabled/oaos-{name}.conf");
        if root_code(ctx, &["ln", "-sfn", &target, &link], false) != 0 {
            return Err(3);
        }
    }
    if root_code(ctx, &["nginx", "-t"], true) != 0
        || root_code(ctx, &["systemctl", "reload", "nginx"], false) != 0
    {
        return Err(3);
    }
    for key in DOMAIN_KEYS {
        let domain = stack_get(ctx, key);
        let pem = format!("{sys}/etc/letsencrypt/live/{domain}/fullchain.pem");
        let fresh = root(
            ctx,
            &[
                "openssl",
                "x509",
                "-checkend",
                "2592000",
                "-noout",
                "-in",
                &pem,
            ],
            None,
            Out::Null,
            true,
        )
        .ok();
        if (!fresh || reinstall.contains(&domain))
            && root_code(
                ctx,
                &[
                    "certbot",
                    "--nginx",
                    "--non-interactive",
                    "--agree-tos",
                    "--reinstall",
                    "--email",
                    &email,
                    "-d",
                    &domain,
                    "--redirect",
                ],
                true,
            ) != 0
        {
            ctx.warn(&format!(
                "TLS issuance failed for {domain}; check DNS, port 80, and certbot logs."
            ));
            return Err(3);
        }
    }
    if root_code(ctx, &["nginx", "-t"], true) != 0 {
        return Err(3);
    }
    let enabled = |timer: &str| {
        ctx.cmd("systemctl")
            .args(["is-enabled", "--quiet", timer])
            .err_null()
            .run()
            .ok()
    };
    if !enabled("certbot.timer") && !enabled("snap.certbot.renew.timer") {
        ctx.warn("Certbot auto-renew timer is not enabled.");
        return Err(3);
    }
    Ok(())
}

// --- mail (G9: bot mailbox) ----------------------------------------------------------------

static HIMALAYA_1X: LazyLock<Regex> = LazyLock::new(|| re(r"\s1\."));

fn hermes_env_file(ctx: &Ctx) -> String {
    format!("{}/.env", lane::hermes_home(ctx).unwrap_or_default())
}

fn mail(ctx: &Ctx) -> Step {
    for key in [
        "OAOS_MAIL_ADDRESS",
        "OAOS_MAIL_PASSWORD",
        "OAOS_MAIL_IMAP_HOST",
        "OAOS_MAIL_SMTP_HOST",
    ] {
        migrate_stack_secret(ctx, key)?;
    }
    let Some(address) = gate_value(ctx, "OAOS_MAIL_ADDRESS") else {
        ctx.warn(&format!("G9: create a dedicated bot mailbox (not a person's), then store its address with '{}'.", secret_hint("OAOS_MAIL_ADDRESS")));
        return Err(3);
    };
    if !MAIL_ADDRESS.is_match(&address) {
        ctx.warn(
            "G9: use a standard address with letters, digits, dot, underscore, plus, or hyphen.",
        );
        return Err(3);
    }
    let imap = gate_value(ctx, "OAOS_MAIL_IMAP_HOST")
        .or_else(|| default_host("imap", &address))
        .unwrap_or_default();
    let smtp = gate_value(ctx, "OAOS_MAIL_SMTP_HOST")
        .or_else(|| default_host("smtp", &address))
        .unwrap_or_default();
    if imap.is_empty() || smtp.is_empty() {
        ctx.warn(&format!("G9: store the provider's IMAP and SMTP hosts with '{}' and '{}' (Gmail addresses default to imap.gmail.com / smtp.gmail.com).", secret_hint("OAOS_MAIL_IMAP_HOST"), secret_hint("OAOS_MAIL_SMTP_HOST")));
        return Err(3);
    }
    if !(MAIL_HOST.is_match(&imap) && MAIL_HOST.is_match(&smtp)) {
        ctx.warn("G9: invalid IMAP or SMTP host name.");
        return Err(3);
    }
    if env_put(ctx, "OAOS_MAIL_IMAP_HOST", &imap) != 0
        || env_put(ctx, "OAOS_MAIL_SMTP_HOST", &smtp) != 0
    {
        return Err(1);
    }
    let key = "OAOS_MAIL_PASSWORD";
    let Some(password) = secret_value(ctx, key) else {
        ctx.warn(&format!("G9: turn on 2-step verification for the bot mailbox, create an app password (Gmail: https://myaccount.google.com/apppasswords), and store it without spaces with '{}'.", secret_hint(key)));
        return Err(3);
    };
    let well_formed = APP_PASSWORD.is_match(&password);
    drop(password);
    if !well_formed {
        ctx.warn(&format!(
            "G9: the app password must be one word without spaces; store it again with '{}'.",
            secret_hint(key)
        ));
        return Err(3);
    }
    if let Err(result) = mail_login(ctx, "imap", &address, &imap, key) {
        ctx.warn(&format!("G9: IMAP login to {imap} failed ({result}). Check the address, IMAP access and the app password, store it again with '{}', and rerun mail.", secret_hint(key)));
        return Err(3);
    }
    if let Err(result) = mail_login(ctx, "smtp", &address, &smtp, key) {
        ctx.warn(&format!("G9: SMTP login to {smtp}:587 failed ({result}). Check the SMTP host and app password, then rerun mail."));
        return Err(3);
    }
    ctx.info("G9: IMAP and SMTP logins succeeded.");
    if !ctx.have("himalaya") {
        ctx.warn("Install Himalaya from https://pimalaya.org/himalaya/ after verifying its release integrity, then rerun mail.");
        return Err(3);
    }
    let version = ctx
        .cmd("himalaya")
        .arg("--version")
        .capture()
        .err_null()
        .run()
        .text();
    if !HIMALAYA_1X.is_match(&version) {
        ctx.warn(
            "Himalaya configuration requires a verified 1.x CLI; configure this version manually.",
        );
        return Err(3);
    }
    let dir = format!("{}/.config/himalaya", ctx.home());
    private_dir(ctx, &dir)?;
    let config = format!("{dir}/config.toml");
    let current = ctx
        .read(&config)
        .map(|b| {
            String::from_utf8_lossy(&b)
                .trim_end_matches('\n')
                .to_owned()
        })
        .unwrap_or_default();
    if current.is_empty()
        || current.starts_with("# OAOS Project managed Himalaya account")
        || current.contains("oaos/stack/.env")
    {
        let tmp = format!("{dir}/config.toml.tmp");
        let body = text::himalaya_config(&address, &imap, &smtp, &hermes_env_file(ctx));
        if ctx.write(&tmp, &body).is_err()
            || ctx.chmod(&tmp, 0o600).is_err()
            || ctx.rename(&tmp, &config).is_err()
        {
            return Err(1);
        }
    } else {
        ctx.warn("Existing Himalaya config preserved; verify the oaos-bot account manually.");
    }
    if !ctx
        .cmd("timeout")
        .args(["20s", "himalaya", "envelope", "list", "-a", "oaos-bot"])
        .quiet()
        .run()
        .ok()
    {
        ctx.warn("G9: Himalaya IMAP login failed; review the Himalaya config.");
        return Err(3);
    }
    if ctx.is_file(&format!("{}/.env", stack_dir(ctx))) {
        let Ok(changed) = stack::outline_config(ctx) else {
            ctx.warn("Outline mail configuration failed.");
            return Err(3);
        };
        if changed == "changed"
            && root_code(ctx, &["systemctl", "restart", "oaos-outline"], false) != 0
        {
            ctx.warn("Outline mail configuration reload failed.");
            return Err(3);
        }
    }
    Ok(())
}

// --- team (G7 Mattermost bot, G8 Outline agent account) -----------------------------------

static TOKEN_SAFE: LazyLock<Regex> = LazyLock::new(|| re(r"^[A-Za-z0-9_.-]{8,256}$"));
static API_URL: LazyLock<Regex> = LazyLock::new(|| re(r"^https?://[A-Za-z0-9.:/_-]+$"));
static MM_IDS: LazyLock<Regex> = LazyLock::new(|| re(r"^[a-z0-9]{26}(,[a-z0-9]{26})*$"));
static MM_ID: LazyLock<Regex> = LazyLock::new(|| re(r"^[a-z0-9]{26}$"));

/// `project_api METHOD URL TOKEN [JSON]`: (body, HTTP status) when curl completed; the token
/// travels in a curl config on stdin.
fn api(ctx: &Ctx, method: &str, url: &str, token: &str, data: &str) -> Option<(String, String)> {
    if !TOKEN_SAFE.is_match(token) || !API_URL.is_match(url) {
        return None;
    }
    let mut config = format!(
        "url = \"{url}\"\nrequest = \"{method}\"\nheader = \"Authorization: Bearer {token}\"\n"
    );
    if !data.is_empty() {
        config.push_str("header = \"Content-Type: application/json\"\n");
        config.push_str(&format!("data = \"{}\"\n", data.replace('"', "\\\"")));
    }
    let timeout = ctx.var("OAOS_API_TIMEOUT").unwrap_or_else(|| "10".into());
    let done = ctx
        .cmd("curl")
        .args([
            "-sS",
            "--max-time",
            timeout.as_str(),
            "-w",
            // Literal backslash-n, as the Shell passes it; curl expands it.
            "\\n%{http_code}",
            "-K",
            "-",
        ])
        .stdin_data(config)
        .capture()
        .err_null()
        .run();
    if !done.ok() {
        return None;
    }
    let response = done.text();
    Some(match response.rsplit_once('\n') {
        Some((body, status)) => (body.to_owned(), status.to_owned()),
        None => (response.clone(), response),
    })
}

fn mattermost_api(ctx: &Ctx) -> String {
    ctx.var("OAOS_MATTERMOST_API")
        .unwrap_or_else(|| "http://127.0.0.1:8065".into())
}

/// Python truthiness of a JSON value (absent counts as false).
pub(super) fn truthy(value: Option<&Value>) -> bool {
    match value {
        None | Some(Value::Null) => false,
        Some(Value::Bool(b)) => *b,
        Some(Value::Number(n)) => n.as_f64().is_some_and(|f| f != 0.0),
        Some(Value::String(s)) => !s.is_empty(),
        Some(Value::Array(a)) => !a.is_empty(),
        Some(Value::Object(o)) => !o.is_empty(),
    }
}

/// Python `str()` of a JSON value.
pub(super) fn py_str(value: &Value) -> String {
    match value {
        Value::String(s) => s.clone(),
        Value::Bool(true) => "True".into(),
        Value::Bool(false) => "False".into(),
        Value::Null => "None".into(),
        other => other.to_string(),
    }
}

/// Python's `re.match(r"^[a-z0-9]{26}$", s)` (`$` also matches before a final newline).
fn mm_id(text: &str) -> bool {
    MM_ID.is_match(text.strip_suffix('\n').unwrap_or(text))
}

/// The token must belong to a bot account without the system_admin role.
pub(super) fn mattermost_bot_check(ctx: &Ctx, token: &str) -> Result<String, String> {
    let url = format!("{}/api/v4/users/me", mattermost_api(ctx));
    let (body, status) = api(ctx, "GET", &url, token, "")
        .ok_or_else(|| "network error or invalid token characters".to_owned())?;
    if status != "200" {
        return Err(format!("HTTP {status}"));
    }
    let user: Value = serde_json::from_str(&body).map_err(|_| "unreadable response".to_owned())?;
    let Some(user) = user.as_object() else {
        return Err(String::new());
    };
    let roles = user.get("roles").map_or_else(String::new, py_str);
    if user.get("is_bot") != Some(&Value::Bool(true)) {
        return Err("token belongs to a human account, not a bot".into());
    }
    if roles.split_whitespace().any(|r| r == "system_admin") {
        return Err("bot account has the system_admin role".into());
    }
    Ok("bot account without system_admin".into())
}

/// Mattermost user IDs are 26 lowercase alphanumerics, comma-separated.
pub(super) fn valid_mattermost_ids(ids: &str) -> bool {
    let compact: String = ids.chars().filter(|c| !c.is_whitespace()).collect();
    MM_IDS.is_match(&compact)
}

/// Every allowlisted ID must exist.
pub(super) fn mattermost_ids_exist(ctx: &Ctx, token: &str, ids: &str) -> Result<String, String> {
    let ids: String = ids.chars().filter(|c| !c.is_whitespace()).collect();
    let json = format!("[\"{}\"]", ids.replace(',', "\",\""));
    let url = format!("{}/api/v4/users/ids", mattermost_api(ctx));
    let (body, status) =
        api(ctx, "POST", &url, token, &json).ok_or_else(|| "network error".to_owned())?;
    if status != "200" {
        return Err(format!("HTTP {status}"));
    }
    let users: Value = serde_json::from_str(&body).map_err(|_| "unreadable response".to_owned())?;
    let found: Vec<&Value> = match &users {
        Value::Array(items) => items
            .iter()
            .filter_map(|u| u.as_object().and_then(|o| o.get("id")))
            .collect(),
        Value::Object(_) | Value::String(_) => Vec::new(),
        _ => return Err(String::new()),
    };
    let mut expected: Vec<&str> = ids.split(',').collect();
    expected.sort_unstable();
    expected.dedup();
    let missing = expected
        .iter()
        .filter(|id| !found.iter().any(|f| f.as_str() == Some(**id)))
        .count();
    if missing > 0 {
        return Err(format!("{missing} allowlisted ID(s) not found"));
    }
    Ok("all allowlisted IDs exist".into())
}

/// The Outline token must belong to the AI-agent account whose email is the G9 bot mailbox,
/// and that account must not be a workspace admin.
pub(super) fn outline_agent_check(ctx: &Ctx, token: &str, mailbox: &str) -> Result<String, String> {
    let url = format!(
        "{}/api/auth.info",
        ctx.var("OAOS_OUTLINE_API")
            .unwrap_or_else(|| "http://127.0.0.1:3000".into())
    );
    let (body, status) = api(ctx, "POST", &url, token, "{}")
        .ok_or_else(|| "network error or invalid token characters".to_owned())?;
    if status != "200" {
        return Err(format!("HTTP {status}"));
    }
    let unreadable = || "unreadable response".to_owned();
    let top: Value = serde_json::from_str(&body).map_err(|_| unreadable())?;
    let top = top.as_object().ok_or_else(unreadable)?;
    let empty = serde_json::Map::new();
    let data = match top.get("data") {
        d if !truthy(d) => &empty,
        Some(Value::Object(o)) => o,
        _ => return Err(String::new()),
    };
    let user = match data.get("user") {
        u if !truthy(u) => &empty,
        Some(Value::Object(o)) => o,
        _ => return Err(String::new()),
    };
    let email = match user.get("email") {
        e if !truthy(e) => String::new(),
        Some(e) => py_str(e),
        None => String::new(),
    }
    .trim()
    .to_lowercase();
    if email.is_empty() {
        return Err("auth.info did not return the account email".into());
    }
    if email != mailbox.trim().to_lowercase() {
        return Err("token belongs to an account other than the G9 bot mailbox".into());
    }
    if user.get("role").and_then(Value::as_str) == Some("admin")
        || user.get("isAdmin") == Some(&Value::Bool(true))
    {
        return Err("agent account is a workspace admin; make it a member or editor".into());
    }
    let role = match user.get("role") {
        r if !truthy(r) => "member".to_owned(),
        Some(r) => py_str(r),
        None => "member".to_owned(),
    };
    Ok(format!("agent account (G9 mailbox, role {role})"))
}

/// `mmctl --local user list --role system_admin --json` as the mattermost user (empty when
/// local mode is unavailable).
fn mmctl_admins(ctx: &Ctx, mmctl: &str) -> String {
    let done = root(
        ctx,
        &[
            "runuser",
            "-u",
            "mattermost",
            "--",
            mmctl,
            "--local",
            "user",
            "list",
            "--role",
            "system_admin",
            "--json",
        ],
        None,
        Out::Capture,
        true,
    );
    if done.ok() {
        done.text()
    } else {
        String::new()
    }
}

/// The outline-wiki skill (search/read/create/update as the G8 agent account) is copied into
/// the Hermes skills directory once G8 passes. A copy with the `.oaos-managed` marker is
/// replaced on change; an owner's own copy is preserved.
fn install_outline_skill(ctx: &Ctx) -> Step {
    let source = format!("{}/skills/outline-wiki", ctx.repo);
    let skills = format!("{}/skills", lane::hermes_home(ctx).unwrap_or_default());
    let target = format!("{skills}/outline-wiki");
    if !ctx.is_file(&format!("{source}/SKILL.md"))
        || !ctx.is_file(&format!("{source}/scripts/outline.py"))
    {
        ctx.warn("skills/outline-wiki is missing from this checkout.");
        return Err(1);
    }
    if ctx.exists(&target) {
        let same = ctx
            .cmd("diff")
            .args([
                "-rq",
                "-x",
                ".oaos-managed",
                "-x",
                "__pycache__",
                source.as_str(),
                target.as_str(),
            ])
            .quiet()
            .run()
            .ok();
        if same {
            return Ok(());
        }
        if !ctx.is_file(&format!("{target}/.oaos-managed")) {
            ctx.warn(&format!("An outline-wiki skill not installed by OAOS exists at {target}; preserving it (verify runs its helper)."));
            return Ok(());
        }
    }
    ctx.mkdir_p(&skills)?;
    let staged = ctx
        .cmd("mktemp")
        .args(["-d", &format!("{skills}/.outline-wiki.tmp.XXXXXX")])
        .capture()
        .run()
        .check()?
        .text();
    let remove = |dir: &str| {
        let _ = std::fs::remove_dir_all(ctx.fsp(dir));
    };
    if !ctx
        .cmd("cp")
        .args(["-R", &format!("{source}/."), &format!("{staged}/")])
        .run()
        .ok()
    {
        remove(&staged);
        return Err(1);
    }
    ctx.write(&format!("{staged}/.oaos-managed"), text::SKILL_MARKER)?;
    ctx.cmd("chmod")
        .args(["-R", "go-w", staged.as_str()])
        .run()
        .check()?;
    if ctx.exists(&target) {
        let old = format!("{skills}/.outline-wiki.old.{}", std::process::id());
        if ctx.rename(&target, &old).is_err() {
            remove(&staged);
            return Err(1);
        }
        if ctx.rename(&staged, &target).is_err() {
            let _ = ctx.rename(&old, &target);
            return Err(1);
        }
        remove(&old);
    } else if ctx.rename(&staged, &target).is_err() {
        remove(&staged);
        return Err(1);
    }
    ctx.info(&format!("Installed the outline-wiki skill at {target} (Outline search, read, create, update as the agent account)."));
    Ok(())
}

/// `MATTERMOST_ALLOWED_USERS` from the .env, else the process variable (or the older
/// `OAOS_MATTERMOST_ALLOWED_USERS`), then stored as `oaos_gate_value` does.
fn allowed_users(ctx: &Ctx) -> Option<String> {
    const KEY: &str = "MATTERMOST_ALLOWED_USERS";
    if let Some(value) = env_get(ctx, KEY) {
        return Some(value);
    }
    let value = ctx
        .var(KEY)
        .or_else(|| ctx.var("OAOS_MATTERMOST_ALLOWED_USERS"))?;
    if secret_set(ctx, KEY, &value) != 0 {
        return None;
    }
    Some(value)
}

fn team(ctx: &Ctx) -> Step {
    need_hermes(ctx)?;
    let mmctl = mmctl_path(ctx);
    let chat = stack_get(ctx, "CHAT_DOMAIN");
    let note = stack_get(ctx, "NOTE_DOMAIN");
    if chat.is_empty() || note.is_empty() {
        ctx.warn("Stack domains absent; run stack first.");
        return Err(3);
    }
    if ctx.which(&mmctl).is_none() {
        ctx.warn("Mattermost mmctl is absent from /opt/mattermost/bin.");
        return Err(3);
    }
    let output = mmctl_admins(ctx, &mmctl);
    if output.is_empty() {
        ctx.warn("mmctl local mode unavailable; confirm the administrator in the Mattermost System Console.");
    } else {
        let admin = match serde_json::from_str::<Value>(&output) {
            Ok(Value::Array(a)) => !a.is_empty(),
            Ok(Value::Object(o)) => !o.is_empty(),
            Ok(Value::String(s)) => !s.is_empty(),
            _ => false,
        };
        if !admin {
            ctx.warn(&format!("G7: a person creates the first Mattermost administrator at https://{chat}, then rerun team."));
            return Err(3);
        }
        let set = root(
            ctx,
            &[
                "runuser",
                "-u",
                "mattermost",
                "--",
                &mmctl,
                "--local",
                "config",
                "set",
                "ServiceSettings.SiteURL",
                &format!("https://{chat}"),
            ],
            None,
            Out::Null,
            true,
        );
        if !set.ok() {
            ctx.warn("mmctl SiteURL update unavailable; review Mattermost console.");
        }
    }
    migrate_stack_secret(ctx, "MATTERMOST_TOKEN")?;
    let Some(token) = secret_value(ctx, "MATTERMOST_TOKEN") else {
        ctx.warn(&format!("G7: in https://{chat} System Console → Integrations → Bot Accounts, create a bot for Hermes (not a person's account, no System Admin role) and copy its token; store it with '{}', then rerun team.", secret_hint("MATTERMOST_TOKEN")));
        return Err(3);
    };
    if let Err(result) = mattermost_bot_check(ctx, &token) {
        ctx.warn(&format!("G7: the Mattermost token was rejected ({result}). Use a bot account token without System Admin; store it again with '{}'.", secret_hint("MATTERMOST_TOKEN")));
        return Err(3);
    }
    if env_put(ctx, "MATTERMOST_URL", &format!("https://{chat}")) != 0 {
        return Err(1);
    }
    let users = allowed_users(ctx).unwrap_or_default();
    if users.is_empty() || !valid_mattermost_ids(&users) {
        ctx.warn(&format!("G7: store the Mattermost user IDs allowed to talk to the bot (26-character IDs from System Console → Users, comma-separated) with '{}'.", secret_hint("MATTERMOST_ALLOWED_USERS")));
        return Err(3);
    }
    if let Err(result) = mattermost_ids_exist(ctx, &token, &users) {
        ctx.warn(&format!(
            "G7: MATTERMOST_ALLOWED_USERS check failed ({result}); store the correct IDs again."
        ));
        return Err(3);
    }
    drop(token);
    ctx.write(
        &format!("{}/oaos/team-onboarding.md", ctx.home()),
        &text::onboarding(&chat, &note),
    )?;
    let Some(mailbox) = gate_value(ctx, "OAOS_MAIL_ADDRESS") else {
        ctx.warn("G8 needs the G9 bot mailbox first (the Outline agent account uses that address); complete mail, then rerun team.");
        return Err(3);
    };
    migrate_stack_secret(ctx, "OUTLINE_API_TOKEN")?;
    if ctx.var("OAOS_OUTLINE_API_TOKEN").is_some() {
        ctx.warn(&format!(
            "OAOS_OUTLINE_API_TOKEN in the environment is ignored; store the token with '{}'.",
            secret_hint("OUTLINE_API_TOKEN")
        ));
    }
    let Some(outline_token) = secret_value(ctx, "OUTLINE_API_TOKEN") else {
        ctx.warn(&format!("G8: a person signs up first at https://{note} (the first account is the workspace admin), enables e-mail sign-in, and invites the AI-agent account {mailbox} as a member or editor. Sign in as that agent account, create a token in Settings → API Keys, and store it with '{}'; then rerun team.", secret_hint("OUTLINE_API_TOKEN")));
        return Err(3);
    };
    if let Err(result) = outline_agent_check(ctx, &outline_token, &mailbox) {
        ctx.warn(&format!("G8: the Outline token was rejected ({result}). Issue it from the AI-agent account ({mailbox}, member or editor, not admin) and store it again with '{}'.", secret_hint("OUTLINE_API_TOKEN")));
        return Err(3);
    }
    drop(outline_token);
    if env_put(ctx, "OUTLINE_URL", &format!("https://{note}")) != 0 {
        return Err(1);
    }
    install_outline_skill(ctx).map_err(|_| 1)?;
    restart_gateway_if_running(ctx, "Mattermost and Outline")
}

// --- portal (ADR 0002: introduction, guide, access requests, Mattermost approval) ----------

/// The single Mattermost team the G7 bot belongs to (the portal invites applicants to it).
fn mattermost_bot_team(ctx: &Ctx, token: &str) -> Result<String, String> {
    let url = format!("{}/api/v4/users/me/teams", mattermost_api(ctx));
    let (body, status) = api(ctx, "GET", &url, token, "")
        .ok_or_else(|| "network error or invalid token characters".to_owned())?;
    if status != "200" {
        return Err(format!("HTTP {status}"));
    }
    let unreadable = || "unreadable response".to_owned();
    let parsed = serde_json::from_str::<Value>(&body);
    let teams: Vec<&serde_json::Map<String, Value>> = match &parsed {
        Ok(Value::Array(items)) => items
            .iter()
            .filter_map(Value::as_object)
            .filter(|t| !truthy(t.get("delete_at")))
            .collect(),
        Ok(Value::Object(_) | Value::String(_)) => Vec::new(),
        _ => return Err(unreadable()),
    };
    if teams.len() != 1 {
        return Err(format!("the bot belongs to {} teams", teams.len()));
    }
    let team = teams[0].get("id").map_or_else(String::new, py_str);
    if !mm_id(&team) {
        return Err("unreadable team ID".into());
    }
    Ok(team.trim_end_matches('\n').to_owned())
}

/// The system administrators (not bots, not deleted) from the `mmctl` JSON, comma-joined.
fn portal_admin_ids(output: &str) -> String {
    let Ok(Value::Array(users)) = serde_json::from_str::<Value>(output) else {
        return String::new();
    };
    let mut ids = Vec::new();
    for user in users.iter().filter_map(Value::as_object) {
        let id = user.get("id");
        let id_text = id.map_or_else(String::new, py_str);
        if mm_id(&id_text) && !truthy(user.get("is_bot")) && !truthy(user.get("delete_at")) {
            match id.and_then(Value::as_str) {
                Some(id) => ids.push(id.to_owned()),
                None => return String::new(),
            }
        }
    }
    ids.join(",").trim_end_matches('\n').to_owned()
}

/// Mattermost settings the portal relies on; off means a manual fallback, not a block.
fn portal_mattermost_settings(ctx: &Ctx, mmctl: &str) {
    for setting in [
        "ServiceSettings.EnableEmailInvitations",
        "PrivacySettings.ShowEmailAddress",
    ] {
        let value = root_read(
            ctx,
            &[
                "runuser",
                "-u",
                "mattermost",
                "--",
                mmctl,
                "--local",
                "config",
                "get",
                setting,
            ],
        );
        if value.contains("true") {
            continue;
        }
        if setting == "ServiceSettings.EnableEmailInvitations" {
            ctx.warn("Portal: Mattermost e-mail invitations are off; approved applicants get the team invite link in the result mail instead.");
        } else {
            ctx.warn("Portal: Mattermost hides e-mail addresses, so approved applicants cannot be matched to their account; add their IDs to MATTERMOST_ALLOWED_USERS by hand or turn on Show Email Address.");
        }
    }
}

/// The two `ExecStart` forms (`portal_exec_binary`, `portal_exec_python`); the verifiers accept
/// exactly these.
pub(super) const PORTAL_EXEC_BINARY: &str = "%h/oaos/portal/bin/oaos-portal";
pub(super) const PORTAL_EXEC_PYTHON: &str = "/usr/bin/python3 -I %h/oaos/portal/bin/oaos-portal.py";

/// `portal_unit_render EXEC`
fn portal_unit_render(ctx: &Ctx, exec: &str) -> Result<String, i32> {
    let file = format!("{}/editions/project/systemd/oaos-portal.service", ctx.repo);
    let Some(raw) = ctx.read(&file) else {
        eprintln!("sed: can't read {file}: No such file or directory");
        return Err(2);
    };
    Ok(String::from_utf8_lossy(&raw)
        .replace("__PORTAL_EXEC__", exec)
        .replace(
            "__HERMES_HOME__",
            &lane::hermes_home(ctx).unwrap_or_default(),
        )
        .replace("__PORTAL_PORT__", &portal_port(ctx))
        .replace("__PORTAL_DOMAIN__", &stack_get(ctx, "PORTAL_DOMAIN"))
        .replace("__CHAT_DOMAIN__", &stack_get(ctx, "CHAT_DOMAIN"))
        .replace("__NOTE_DOMAIN__", &stack_get(ctx, "NOTE_DOMAIN"))
        .trim_end_matches('\n')
        .to_owned())
}

/// `project_portal_health`: "apply=on|off" when the loopback service answers.
pub(super) fn portal_health(ctx: &Ctx) -> Option<String> {
    let done = ctx
        .cmd("curl")
        .args([
            "-fsS",
            "--max-time",
            "5",
            &format!("http://127.0.0.1:{}/api/portal/health", portal_port(ctx)),
        ])
        .capture()
        .err_null()
        .run();
    if !done.ok() {
        return None;
    }
    let data: Value = serde_json::from_str(&done.text()).ok()?;
    let data = data.as_object()?;
    if data.get("status").and_then(Value::as_str) != Some("ok") {
        return None;
    }
    Some(format!(
        "apply={}",
        data.get("apply").map_or_else(|| "?".to_owned(), py_str)
    ))
}

fn portal(ctx: &Ctx) -> Step {
    let sys = test_root(ctx);
    need_hermes(ctx)?;
    let mmctl = mmctl_path(ctx);
    if stack_get(ctx, "PORTAL_DOMAIN").is_empty()
        || stack_get(ctx, "CHAT_DOMAIN").is_empty()
        || stack_get(ctx, "NOTE_DOMAIN").is_empty()
    {
        ctx.warn("Stack domains absent; run stack and ingress first.");
        return Err(3);
    }
    if ctx.stage_status("team") != "done" {
        ctx.warn("The portal uses the G7 bot, the G8 agent account and the G9 mailbox; complete the team stage first.");
        return Err(3);
    }
    let vhost = root_read(
        ctx,
        &[
            "cat",
            &format!("{sys}/etc/nginx/sites-available/oaos-portal.conf"),
        ],
    );
    if !vhost.contains("/api/portal/") {
        ctx.warn("The portal vhost has no /api/portal/ route yet; rerun: bash editions/project/install.sh --stage ingress --recheck");
        return Err(3);
    }

    // Callback secret for the signed Mattermost button context (Hermes .env, 600).
    if !secret_present(ctx, "OAOS_PORTAL_CALLBACK_SECRET") {
        let py = python(ctx).map_err(|_| 1)?;
        let secret = ctx
            .cmd(&py)
            .args(["-c", "import secrets; print(secrets.token_hex(32))"])
            .capture()
            .run();
        if !secret.ok() {
            return Err(1);
        }
        if secret_set_stdin(ctx, "OAOS_PORTAL_CALLBACK_SECRET", &secret.text()) != 0 {
            return Err(1);
        }
        drop(secret);
        ctx.info("Created OAOS_PORTAL_CALLBACK_SECRET in the Hermes .env.");
    }

    // Approval requests go to the Mattermost system administrators confirmed at G7.
    let output = mmctl_admins(ctx, &mmctl);
    if output.is_empty() {
        ctx.warn("mmctl local mode unavailable; using OAOS_PORTAL_ADMINS from the Hermes .env and skipping the Mattermost settings check.");
    } else {
        let admins = portal_admin_ids(&output);
        if !admins.is_empty() && env_put(ctx, "OAOS_PORTAL_ADMINS", &admins) != 0 {
            return Err(1);
        }
        portal_mattermost_settings(ctx, &mmctl);
    }
    let admins = gate_value(ctx, "OAOS_PORTAL_ADMINS").unwrap_or_default();
    if admins.is_empty() || !valid_mattermost_ids(&admins) {
        ctx.warn(&format!("Portal: no Mattermost administrator to receive approval requests; store their user IDs with '{}' and rerun portal.", secret_hint("OAOS_PORTAL_ADMINS")));
        return Err(3);
    }

    // The team applicants are invited to: the one team the G7 bot belongs to.
    let Some(token) = secret_value(ctx, "MATTERMOST_TOKEN") else {
        ctx.warn("G7 bot token absent from the Hermes .env; rerun team.");
        return Err(3);
    };
    let team = match gate_value(ctx, "OAOS_PORTAL_TEAM_ID") {
        Some(team) => team,
        None => match mattermost_bot_team(ctx, &token) {
            Ok(team) => {
                if env_put(ctx, "OAOS_PORTAL_TEAM_ID", &team) != 0 {
                    return Err(1);
                }
                team
            }
            Err(why) => {
                ctx.warn(&format!("Portal: cannot choose the Mattermost team ({why}). Add the bot to exactly one team, or store the team ID with '{}', then rerun portal.", secret_hint("OAOS_PORTAL_TEAM_ID")));
                return Err(3);
            }
        },
    };
    drop(token);
    if !MM_ID.is_match(&team) {
        ctx.warn("OAOS_PORTAL_TEAM_ID is not a Mattermost team ID.");
        return Err(3);
    }

    // Operator text, managed service program, user unit.
    portal_site_ensure(ctx).map_err(|_| 1)?;
    let dir = portal_dir(ctx);
    private_dir(ctx, &format!("{dir}/bin")).map_err(|_| 1)?;
    // The verified oaos-portal binary (the SHA-256 pinned in bootstrap/oaos-bin.lock, or
    // OAOS_PORTAL_BIN), else the Python server.py as before.
    let (program, origin, stale, exec) = match release_bin::portal_bin(ctx) {
        Ok(bin) => {
            if ctx.var("OAOS_PORTAL_BIN").is_some() {
                ctx.info("Portal program: the oaos-portal binary named by OAOS_PORTAL_BIN.");
            } else {
                ctx.info(&format!(
                    "Portal program: the oaos-portal release binary {} (SHA-256 pinned in bootstrap/oaos-bin.lock).",
                    release_bin::pinned_version(ctx)
                ));
            }
            (
                format!("{dir}/bin/oaos-portal"),
                bin,
                format!("{dir}/bin/oaos-portal.py"),
                PORTAL_EXEC_BINARY,
            )
        }
        Err(code) => {
            if code == 3 {
                ctx.warn("Portal: the oaos-portal binary failed verification (OAOS_PORTAL_BIN, checksum or source); using the Python server.py.");
            } else {
                ctx.warn("Portal: no verified oaos-portal binary for this platform or release (offline, or not in bootstrap/oaos-bin.lock); using the Python server.py.");
            }
            (
                format!("{dir}/bin/oaos-portal.py"),
                format!("{}/editions/project/portal/server.py", ctx.repo),
                format!("{dir}/bin/oaos-portal"),
                PORTAL_EXEC_PYTHON,
            )
        }
    };
    let mut changed = false;
    if !ctx.same(&origin, &program) {
        let tmp = format!("{program}.tmp");
        if !ctx
            .cmd("install")
            .args(["-m", "700", origin.as_str(), tmp.as_str()])
            .run()
            .ok()
            || ctx.rename(&tmp, &program).is_err()
        {
            return Err(1);
        }
        changed = true;
    }
    ctx.chmod(&program, 0o700).map_err(|_| 1)?;
    let init = if exec == PORTAL_EXEC_BINARY {
        ctx.cmd(&program).arg("--init")
    } else {
        let py = python(ctx).map_err(|_| 1)?;
        ctx.cmd(&py).args(["-I", program.as_str(), "--init"])
    };
    let init = init
        .env("HOME", ctx.home())
        .env("HERMES_HOME", lane::hermes_home(ctx).unwrap_or_default())
        .env("OAOS_PORTAL_HOME", dir.clone())
        .run();
    if !init.ok() {
        ctx.warn("Portal database initialisation failed.");
        return Err(1);
    }
    let unit_dir = format!("{}/.config/systemd/user", ctx.home());
    let unit = format!("{unit_dir}/oaos-portal.service");
    ctx.mkdir_p(&unit_dir).map_err(|_| 1)?;
    let rendered = portal_unit_render(ctx, exec)?;
    let current = ctx
        .read(&unit)
        .map(|b| {
            String::from_utf8_lossy(&b)
                .trim_end_matches('\n')
                .to_owned()
        })
        .unwrap_or_default();
    if current != rendered {
        let first = current.split('\n').next().unwrap_or("");
        if ctx.exists(&unit) && !first.starts_with("# OAOS Project managed unit") {
            ctx.warn(&format!("{unit} is not managed by OAOS; preserving it."));
            return Err(3);
        }
        let tmp = format!("{unit}.tmp");
        if ctx.write(&tmp, &format!("{rendered}\n")).is_err()
            || ctx.chmod(&tmp, 0o644).is_err()
            || ctx.rename(&tmp, &unit).is_err()
        {
            return Err(1);
        }
        changed = true;
    }
    // The unit no longer runs the other program: remove the stale managed copy (portal.db and
    // site.md stay).
    if ctx.exists(&stale) || ctx.is_link(&stale) {
        if !ctx.cmd("rm").args(["-f", "--", stale.as_str()]).run().ok() {
            return Err(1);
        }
        ctx.info(&format!("Removed the previous portal program {stale}."));
    }
    let user = |args: &[&str]| {
        ctx.cmd("systemctl")
            .arg("--user")
            .args(args.iter().copied())
    };
    if !user(&["daemon-reload"]).run().ok() {
        ctx.warn("systemd user manager unavailable (linger is enabled by the gateway stage).");
        return Err(3);
    }
    if !user(&["enable", "oaos-portal.service"]).quiet().run().ok() {
        ctx.warn("Could not enable oaos-portal.service.");
        return Err(3);
    }
    let action = if changed { "restart" } else { "start" };
    if !user(&[action, "oaos-portal.service"]).run().ok() {
        return Err(3);
    }
    let mut result = None;
    for _ in 0..10 {
        result = portal_health(ctx);
        if result.is_some() {
            break;
        }
        std::thread::sleep(Duration::from_secs(1));
    }
    let Some(result) = result else {
        ctx.warn(&format!("oaos-portal.service does not answer on 127.0.0.1:{}; see journalctl --user -u oaos-portal.", portal_port(ctx)));
        return Err(3);
    };
    ctx.info(&format!("Portal service running ({result}). Turn applications off with OAOS_PORTAL_APPLY=off in the Hermes .env."));
    ctx.info("Outline: the agent account invites approved applicants only when the workspace allows members to invite; otherwise the administrator gets a to-do in the approval message.");
    let web = format!("{sys}/var/www/oaos-portal");
    if root(ctx, &["test", "-d", &web], None, Out::Inherit, false).ok() {
        portal_page_install(ctx, &sys, "/var/www/oaos-portal").map_err(|_| 3)?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn capacity_levels() {
        let (level, summary, below, short) =
            capacity("4 16000000 200000000").expect("numeric facts");
        assert_eq!(
            (level, summary.as_str()),
            ("ok", "4 vCPU / 15 GiB / 200 GB")
        );
        assert!(below.is_empty() && short.is_empty());
        let (level, _, below, _) = capacity("2 8000000 100000000").expect("numeric facts");
        assert_eq!(level, "warn");
        assert_eq!(below, "2 vCPU < 4;7 GiB RAM < 16 GB;100 GB disk < 200 GB");
        let (level, _, _, short) = capacity("1 4000000 30000000").expect("numeric facts");
        assert_eq!((level, short.as_str()), ("short", "vCPU RAM disk"));
        assert!(capacity("4 16000000").is_none() && capacity("4 x 1").is_none());
        assert!(capacity("1 2 3 4").is_none());
    }

    #[test]
    fn splitlines_like_python() {
        assert_eq!(py_splitlines("a\nb\r\nc\rd\n"), ["a", "b", "c", "d"]);
        assert_eq!(py_splitlines(""), Vec::<String>::new());
        assert_eq!(py_splitlines("a\n\nb"), ["a", "", "b"]);
    }

    #[test]
    fn mattermost_ids_and_admins() {
        let a = "a".repeat(26);
        let b = "b".repeat(26);
        assert!(valid_mattermost_ids(&format!("{a}, {b}")));
        assert!(!valid_mattermost_ids("abc"));
        let json =
            format!(r#"[{{"id":"{a}","is_bot":false}},{{"id":"{b}","is_bot":true}},{{"id":"x"}}]"#);
        assert_eq!(portal_admin_ids(&json), a);
        assert_eq!(portal_admin_ids("not json"), "");
        assert!(mm_id(&format!("{a}\n")) && !mm_id(&format!("{a}\n\n")));
    }

    #[test]
    fn python_values() {
        assert!(!truthy(None) && !truthy(Some(&Value::from(0))) && truthy(Some(&Value::from("x"))));
        assert_eq!(py_str(&Value::Bool(true)), "True");
        assert_eq!(py_str(&Value::Null), "None");
        assert_eq!(py_str(&Value::from("on")), "on");
    }
}
