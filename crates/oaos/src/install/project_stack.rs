//! The Project `stack` stage (`editions/project/native-stack.sh`): PostgreSQL, Redis,
//! Mattermost and Outline as native systemd services on loopback (architecture §5.2, §6).
//! Same packages, commands, files and messages as the Shell implementation. Database
//! passwords reach psql on stdin, never on a command line.
//!
//! Every `native_*` function runs from `do_stack` as `native_x || return 3`, so Bash's errexit
//! is off inside them: a failing assignment such as `arch=$(dpkg --print-architecture)` leaves
//! the value empty and the next check reports it. The functions here do the same.

use std::sync::LazyLock;
use std::time::{Duration, Instant};

use regex::Regex;

use super::ctx::Ctx;
use super::lane;
use super::project::{
    Out, apt_install, native_installed, project_domain, root, root_code, root_read, root_tee,
    stack_dir, stack_get, stack_put,
};
use super::project_text as text;
use super::stages::{Step, re};

/// Outline v1.10.1 release commit (peeled tag), pinned in full.
pub const OUTLINE_COMMIT: &str = "4a5a616a21be800257dc11cef4263d0dd0412156";

/// `/etc/os-release` as `. /etc/os-release` reads it (ID, VERSION_ID, VERSION_CODENAME).
struct OsRelease {
    id: String,
    version: String,
    codename: String,
}

fn os_release() -> Result<OsRelease, i32> {
    let Ok(text) = std::fs::read_to_string("/etc/os-release") else {
        eprintln!("bash: /etc/os-release: No such file or directory");
        return Err(1);
    };
    let mut release = OsRelease {
        id: String::new(),
        version: String::new(),
        codename: String::new(),
    };
    for line in text.lines() {
        let Some((key, value)) = line.split_once('=') else {
            continue;
        };
        let value = value.trim().trim_matches('"').trim_matches('\'').to_owned();
        match key.trim() {
            "ID" => release.id = value,
            "VERSION_ID" => release.version = value,
            "VERSION_CODENAME" => release.codename = value,
            _ => {}
        }
    }
    Ok(release)
}

fn supported(release: &OsRelease) -> bool {
    release.id == "ubuntu" && (release.version == "22.04" || release.version == "24.04")
}

/// `native_package PKG...`: installs the ones dpkg does not report installed.
fn package(ctx: &Ctx, packages: &[&str]) -> Step {
    let missing: Vec<&str> = packages
        .iter()
        .copied()
        .filter(|p| !native_installed(ctx, p))
        .collect();
    if missing.is_empty() || apt_install(ctx, &missing) {
        return Ok(());
    }
    ctx.warn("Native package installation failed; inspect apt logs.");
    Err(3)
}

fn systemctl_quiet(ctx: &Ctx, verb: &str, service: &str) -> bool {
    ctx.cmd("systemctl")
        .args([verb, "--quiet", service])
        .err_null()
        .run()
        .ok()
}

/// `native_enable SERVICE`: enabled and active.
fn enable(ctx: &Ctx, service: &str) -> Step {
    if !systemctl_quiet(ctx, "is-enabled", service)
        && root_code(ctx, &["systemctl", "enable", service], true) != 0
    {
        return Err(3);
    }
    if !systemctl_quiet(ctx, "is-active", service)
        && root_code(ctx, &["systemctl", "start", service], false) != 0
    {
        return Err(3);
    }
    Ok(())
}

fn check(code: i32) -> Step {
    if code == 0 { Ok(()) } else { Err(3) }
}

/// `native_seed_env DIR CHAT NOTE PORTAL`: domains and generated service secrets.
fn seed_env(ctx: &Ctx, dir: &str, domains: [(&str, &str); 3]) -> Step {
    if ctx.mkdir_p(dir).is_err() || ctx.chmod(dir, 0o700).is_err() {
        return Err(3);
    }
    for (key, value) in domains {
        let current = stack_get(ctx, key);
        if !current.is_empty() && current != value {
            if !ctx.var_is("OAOS_ACCEPT_DOMAIN_CHANGE", "1") {
                ctx.warn(&format!("Existing {key} differs from the G6 value; preserving it. Rerun with OAOS_ACCEPT_DOMAIN_CHANGE=1 to move Mattermost, Outline and nginx to the new domain."));
                return Err(3);
            }
            ctx.warn(&format!(
                "Changing {key} to the new G6 domain (OAOS_ACCEPT_DOMAIN_CHANGE=1)."
            ));
        }
        if stack_get(ctx, key) != value {
            stack_put(ctx, key, value).map_err(|_| 3)?;
        }
    }
    for key in [
        "MM_DB_PASSWORD",
        "OUTLINE_DB_PASSWORD",
        "OUTLINE_SECRET_KEY",
        "OUTLINE_UTILS_SECRET",
    ] {
        if stack_get(ctx, key).is_empty() {
            let value = ctx
                .cmd("openssl")
                .args(["rand", "-hex", "32"])
                .capture()
                .run();
            if !value.ok() {
                return Err(3);
            }
            stack_put(ctx, key, &value.text()).map_err(|_| 3)?;
        }
    }
    ctx.chmod(&format!("{dir}/.env"), 0o600).map_err(|_| 3)
}

/// Architecture §6: PostgreSQL listens on loopback only, pinned by an OAOS conf.d drop-in.
fn postgres_loopback(ctx: &Ctx, major: &str) -> Step {
    let dir = format!("/etc/postgresql/{major}/main/conf.d");
    let file = format!("{dir}/oaos-listen.conf");
    let expected = "listen_addresses = 'localhost'";
    if root_read(ctx, &["cat", &file]) != expected {
        check(root_code(
            ctx,
            &[
                "install", "-d", "-o", "postgres", "-g", "postgres", "-m", "755", &dir,
            ],
            false,
        ))?;
        check(root_tee(ctx, &file, &format!("{expected}\n")))?;
        check(root_code(
            ctx,
            &["systemctl", "restart", "postgresql"],
            false,
        ))?;
    }
    let actual = root_read(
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
    if actual != "localhost" {
        ctx.warn("PostgreSQL listen_addresses is not localhost; another setting overrides the OAOS drop-in.");
        return Err(3);
    }
    Ok(())
}

static PG_PASSWORD: LazyLock<Regex> = LazyLock::new(|| re(r"^[a-f0-9]{64}$"));
static DIGITS: LazyLock<Regex> = LazyLock::new(|| re(r"^[0-9]+$"));

/// `psql --version | awk '{split($3, parts, "."); print parts[1]}'`
fn pg_major(ctx: &Ctx) -> String {
    ctx.cmd("psql")
        .arg("--version")
        .capture()
        .run()
        .out
        .lines()
        .map(|l| {
            l.split_whitespace()
                .nth(2)
                .and_then(|v| v.split('.').next())
                .unwrap_or("")
                .to_owned()
        })
        .collect::<Vec<_>>()
        .join("\n")
}

fn postgres(ctx: &Ctx) -> Step {
    package(ctx, &["postgresql", "postgresql-client"]).map_err(|_| 3)?;
    let major = pg_major(ctx);
    if !DIGITS.is_match(&major) || major.parse::<u64>().unwrap_or(0) < 14 {
        ctx.warn("PostgreSQL 14 or later is required.");
        return Err(3);
    }
    enable(ctx, "postgresql")?;
    postgres_loopback(ctx, &major)?;
    if !ctx
        .cmd("pg_isready")
        .args(["-h", "127.0.0.1", "-p", "5432"])
        .quiet()
        .run()
        .ok()
    {
        ctx.warn("PostgreSQL does not accept local connections.");
        return Err(3);
    }
    let mm = stack_get(ctx, "MM_DB_PASSWORD");
    let outline = stack_get(ctx, "OUTLINE_DB_PASSWORD");
    if !(PG_PASSWORD.is_match(&mm) && PG_PASSWORD.is_match(&outline)) {
        ctx.warn("Database secrets have an unexpected format; preserving them for review.");
        return Err(3);
    }
    let sql = text::postgres_sql(&mm, &outline);
    drop((mm, outline));
    let done = root(
        ctx,
        &[
            "runuser",
            "-u",
            "postgres",
            "--",
            "psql",
            "-X",
            "-q",
            "-v",
            "ON_ERROR_STOP=1",
            "postgres",
        ],
        Some(sql.as_bytes()),
        Out::Null,
        true,
    );
    drop(sql);
    if !done.ok() {
        ctx.warn("PostgreSQL role or database setup failed; inspect PostgreSQL logs without exposing credentials.");
        return Err(3);
    }
    Ok(())
}

fn redis(ctx: &Ctx) -> Step {
    package(ctx, &["redis-server", "redis-tools"]).map_err(|_| 3)?;
    let changed = root(
        ctx,
        &["python3", "-"],
        Some(text::REDIS_PY.as_bytes()),
        Out::Capture,
        false,
    );
    if !changed.ok() {
        return Err(3);
    }
    enable(ctx, "redis-server")?;
    if changed.text() == "changed" {
        check(root_code(
            ctx,
            &["systemctl", "restart", "redis-server"],
            false,
        ))?;
    }
    let ping = ctx
        .cmd("redis-cli")
        .args(["-h", "127.0.0.1", "ping"])
        .capture()
        .err_null()
        .run()
        .text();
    if ping != "PONG" {
        ctx.warn("Redis loopback ping failed.");
        return Err(3);
    }
    Ok(())
}

/// `native_repo_key URL TARGET`: a dearmored signing key, installed once.
fn repo_key(ctx: &Ctx, url: &str, target: &str) -> Step {
    if std::fs::metadata(target).is_ok_and(|m| m.len() > 0) {
        return Ok(());
    }
    let tmp = ctx.cmd("mktemp").arg("-d").capture().run();
    if !tmp.ok() {
        return Err(3);
    }
    let tmp = tmp.text();
    let asc = format!("{tmp}/key.asc");
    let gpg = format!("{tmp}/key.gpg");
    let ok = ctx
        .cmd("curl")
        .args(["-fsSL", "--proto", "=https", url, "-o", asc.as_str()])
        .run()
        .ok()
        && ctx
            .cmd("gpg")
            .args([
                "--batch",
                "--yes",
                "--dearmor",
                "-o",
                gpg.as_str(),
                asc.as_str(),
            ])
            .run()
            .ok()
        && root_code(ctx, &["install", "-m", "644", &gpg, target], false) == 0;
    let _ = std::fs::remove_dir_all(&tmp);
    if !ok {
        ctx.warn("Signed repository key installation failed.");
        return Err(3);
    }
    Ok(())
}

/// An APT source line: an existing one must match exactly; a new one is written.
fn apt_source(ctx: &Ctx, source: &str, expected: &str, differs: &str) -> Step {
    if std::path::Path::new(source).exists() {
        let current = std::fs::read_to_string(source).unwrap_or_default();
        if current.trim_end_matches('\n') != expected {
            ctx.warn(differs);
            return Err(3);
        }
        return Ok(());
    }
    check(root_tee(ctx, source, &format!("{expected}\n")))
}

/// `dpkg --print-architecture` (empty when it fails).
fn dpkg_arch(ctx: &Ctx) -> String {
    ctx.cmd("dpkg")
        .arg("--print-architecture")
        .capture()
        .run()
        .text()
}

#[cfg(unix)]
fn executable(path: &str) -> bool {
    use std::os::unix::fs::PermissionsExt as _;
    std::fs::metadata(path).is_ok_and(|m| m.permissions().mode() & 0o111 != 0)
}

/// Project is Ubuntu-only; the Windows build of `oaos` still compiles this module.
#[cfg(not(unix))]
fn executable(path: &str) -> bool {
    std::fs::metadata(path).is_ok_and(|m| m.is_file())
}

const MM_DROPIN: &str = "[Unit]\nAfter=postgresql.service\nRequires=postgresql.service\n";
static CODENAME: LazyLock<Regex> = LazyLock::new(|| re(r"^[a-z]+$"));

fn mattermost(ctx: &Ctx) -> Step {
    let dropin = "/etc/systemd/system/mattermost.service.d/oaos.conf";
    let release = os_release().map_err(|_| 3)?;
    if !supported(&release) {
        ctx.warn("Mattermost signed APT packages require a supported Ubuntu LTS release.");
        return Err(3);
    }
    let arch = dpkg_arch(ctx);
    if !CODENAME.is_match(&release.codename) || !(arch == "amd64" || arch == "arm64") {
        return Err(3);
    }
    package(ctx, &["gnupg"]).map_err(|_| 3)?;
    repo_key(
        ctx,
        "https://deb.packages.mattermost.com/pubkey.gpg",
        "/usr/share/keyrings/mattermost-archive-keyring.gpg",
    )?;
    apt_source(
        ctx,
        "/etc/apt/sources.list.d/mattermost.list",
        &format!(
            "deb [arch={arch} signed-by=/usr/share/keyrings/mattermost-archive-keyring.gpg] https://deb.packages.mattermost.com {} main",
            release.codename
        ),
        "Existing Mattermost APT source differs; review it manually.",
    )?;
    package(ctx, &["mattermost"]).map_err(|_| 3)?;
    if !(executable("/opt/mattermost/bin/mmctl") && executable("/opt/mattermost/bin/mattermost")) {
        ctx.warn("Mattermost package lacks the expected server or mmctl binary.");
        return Err(3);
    }
    check(root_code(
        ctx,
        &[
            "install",
            "-d",
            "-o",
            "mattermost",
            "-g",
            "mattermost",
            "-m",
            "750",
            "/opt/mattermost/data",
        ],
        false,
    ))?;
    let env = format!("{}/.env", stack_dir(ctx));
    let changed = root(
        ctx,
        &["python3", "-", &env, "/opt/mattermost/config/config.json"],
        Some(text::MATTERMOST_PY.as_bytes()),
        Out::Capture,
        false,
    );
    if !changed.ok() {
        ctx.warn("Mattermost configuration failed.");
        return Err(3);
    }
    let config = "/opt/mattermost/config/config.json";
    if root_code(ctx, &["chown", "mattermost:mattermost", config], false) != 0
        || root_code(ctx, &["chmod", "600", config], false) != 0
    {
        return Err(3);
    }
    if std::path::Path::new(dropin).exists() {
        let same = root(
            ctx,
            &["cmp", "-s", "-", dropin],
            Some(MM_DROPIN.as_bytes()),
            Out::Inherit,
            false,
        )
        .ok();
        if !same {
            ctx.warn("Existing Mattermost service drop-in differs; preserving it for review.");
            return Err(3);
        }
    } else {
        check(root_code(
            ctx,
            &[
                "install",
                "-d",
                "-m",
                "755",
                "/etc/systemd/system/mattermost.service.d",
            ],
            false,
        ))?;
        check(root_tee(ctx, dropin, MM_DROPIN))?;
        check(root_code(ctx, &["systemctl", "daemon-reload"], false))?;
    }
    let was_active = systemctl_quiet(ctx, "is-active", "mattermost");
    enable(ctx, "mattermost")?;
    if changed.text() == "changed" && was_active {
        check(root_code(
            ctx,
            &["systemctl", "restart", "mattermost"],
            false,
        ))?;
    }
    let runs = root(
        ctx,
        &[
            "runuser",
            "-u",
            "mattermost",
            "--",
            "/opt/mattermost/bin/mmctl",
            "--help",
        ],
        None,
        Out::Null,
        true,
    )
    .ok();
    if !runs {
        ctx.warn("Mattermost mmctl binary cannot run as the service user.");
        return Err(3);
    }
    Ok(())
}

fn node_version_ok(ctx: &Ctx, quiet: bool) -> bool {
    let run = ctx.cmd("/usr/bin/node").arg("--version").capture();
    let run = if quiet { run.err_null() } else { run };
    run.run().text().starts_with("v22.")
}

fn corepack_yarn(ctx: &Ctx) -> Step {
    check(root_code(
        ctx,
        &[
            "/usr/bin/corepack",
            "enable",
            "--install-directory",
            "/usr/bin",
        ],
        true,
    ))?;
    if !executable("/usr/bin/yarn") {
        ctx.warn("Corepack did not create /usr/bin/yarn.");
        return Err(3);
    }
    Ok(())
}

fn node(ctx: &Ctx) -> Step {
    // The oaos-outline unit runs /usr/bin/node and /usr/bin/yarn (NodeSource + Corepack shims).
    if executable("/usr/bin/node") && node_version_ok(ctx, true) && executable("/usr/bin/corepack")
    {
        return corepack_yarn(ctx);
    }
    if let Some(found) = ctx.which("node")
        && found != "/usr/bin/node"
    {
        ctx.warn(&format!("Node.js on PATH is {found}; the Outline unit needs NodeSource Node.js 22 at /usr/bin/node. Installing it from NodeSource."));
    }
    package(ctx, &["gnupg"]).map_err(|_| 3)?;
    let arch = dpkg_arch(ctx);
    if arch != "amd64" && arch != "arm64" {
        ctx.warn("Node.js 22 package architecture unsupported.");
        return Err(3);
    }
    repo_key(
        ctx,
        "https://deb.nodesource.com/gpgkey/nodesource-repo.gpg.key",
        "/usr/share/keyrings/nodesource.gpg",
    )?;
    apt_source(
        ctx,
        "/etc/apt/sources.list.d/oaos-nodesource.list",
        &format!(
            "deb [arch={arch} signed-by=/usr/share/keyrings/nodesource.gpg] https://deb.nodesource.com/node_22.x nodistro main"
        ),
        "Existing NodeSource APT source differs; review it manually.",
    )?;
    if !apt_install(ctx, &["nodejs"]) {
        return Err(3);
    }
    if !executable("/usr/bin/node")
        || !node_version_ok(ctx, false)
        || !executable("/usr/bin/corepack")
    {
        ctx.warn("Node.js 22 or Corepack unavailable at /usr/bin after install.");
        return Err(3);
    }
    corepack_yarn(ctx)
}

/// `native_outline_config`: renders `/etc/oaos/outline.env` (root, 600) from the stack .env
/// and the Hermes .env; Ok carries "changed" or "unchanged".
pub fn outline_config(ctx: &Ctx) -> Result<String, i32> {
    let hermes_env = format!("{}/.env", lane::hermes_home(ctx).map_err(|_| 3)?);
    check(root_code(
        ctx,
        &["install", "-d", "-m", "700", "/etc/oaos"],
        false,
    ))?;
    let script = format!("{}/editions/project/render-outline-env.py", ctx.repo);
    let env = format!("{}/.env", stack_dir(ctx));
    let changed = root(
        ctx,
        &[
            "python3",
            &script,
            &env,
            &hermes_env,
            "/etc/oaos/outline.env",
        ],
        None,
        Out::Capture,
        false,
    );
    if !changed.ok() {
        return Err(3);
    }
    if root_code(ctx, &["chown", "root:root", "/etc/oaos/outline.env"], false) != 0
        || root_code(ctx, &["chmod", "600", "/etc/oaos/outline.env"], false) != 0
    {
        return Err(3);
    }
    Ok(changed.text())
}

static LOOPBACK_BIND: LazyLock<Regex> = LazyLock::new(|| re(r"listen\([^)\n]{0,100}127\.0\.0\.1"));

/// `grep -Eq 'listen\([^)]{0,100}127\.0\.0\.1' main.js` (line by line, as grep reads it).
fn loopback_bind(path: &str) -> bool {
    std::fs::read(path).is_ok_and(|b| {
        String::from_utf8_lossy(&b)
            .split('\n')
            .any(|l| LOOPBACK_BIND.is_match(l))
    })
}

fn outline(ctx: &Ctx) -> Step {
    let path = "/opt/outline";
    let unit = "/etc/systemd/system/oaos-outline.service";
    node(ctx)?;
    package(ctx, &["cmake", "build-essential", "git"]).map_err(|_| 3)?;
    if !ctx.cmd("id").arg("outline").quiet().run().ok() {
        check(root_code(
            ctx,
            &[
                "useradd",
                "--system",
                "--user-group",
                "--home-dir",
                path,
                "--shell",
                "/usr/sbin/nologin",
                "outline",
            ],
            false,
        ))?;
    }
    let git_dir = std::path::Path::new("/opt/outline/.git").is_dir();
    if std::path::Path::new(path).exists() && !git_dir {
        ctx.warn("Existing Outline path is not the pinned source checkout; preserving it.");
        return Err(3);
    }
    if !git_dir {
        check(root_code(
            ctx,
            &[
                "git",
                "clone",
                "--quiet",
                "--depth",
                "1",
                "--branch",
                "v1.10.1",
                "https://github.com/outline/outline.git",
                path,
            ],
            false,
        ))?;
    }
    check(root_code(
        ctx,
        &["chown", "-R", "outline:outline", path],
        false,
    ))?;
    let head = root_read(
        ctx,
        &[
            "runuser",
            "-u",
            "outline",
            "--",
            "git",
            "-C",
            path,
            "rev-parse",
            "HEAD",
        ],
    );
    if head != OUTLINE_COMMIT {
        ctx.warn("Outline checkout does not match the pinned v1.10.1 release commit.");
        return Err(3);
    }
    // A system service user cannot traverse a 0750 home directory, so stage the patch
    // script in a world-readable location before running it as outline.
    let copy = root(
        ctx,
        &["mktemp", "/var/tmp/oaos-outline-bind.XXXXXX.py"],
        None,
        Out::Capture,
        false,
    );
    if !copy.ok() {
        return Err(3);
    }
    let copy = copy.text();
    let patch = format!("{}/editions/project/patch-outline-bind.py", ctx.repo);
    let remove = |ctx: &Ctx| root_code(ctx, &["rm", "-f", "--", &copy], false);
    if root_code(ctx, &["cp", "--", &patch, &copy], false) != 0
        || root_code(ctx, &["chmod", "0644", &copy], false) != 0
    {
        remove(ctx);
        ctx.warn("Could not stage the Outline bind patch script.");
        return Err(3);
    }
    if root_code(
        ctx,
        &["runuser", "-u", "outline", "--", "python3", &copy, path],
        true,
    ) != 0
    {
        remove(ctx);
        ctx.warn("Outline bind patch failed.");
        return Err(3);
    }
    remove(ctx);
    let index = "/opt/outline/build/server/index.js";
    let main = "/opt/outline/build/server/main.js";
    let built =
        |_: &Ctx| std::path::Path::new(index).is_file() && std::path::Path::new(main).is_file();
    if (!built(ctx) || !loopback_bind(main))
        && root_code(
            ctx,
            &[
                "runuser",
                "-u",
                "outline",
                "--",
                "env",
                "NODE_OPTIONS=--max-old-space-size=8192",
                "sh",
                "-c",
                "cd /opt/outline && corepack yarn install --immutable && corepack yarn build && corepack yarn workspaces focus --production",
            ],
            true,
        ) != 0
    {
        ctx.warn("Outline source build failed; inspect the build log without exposing environment secrets.");
        return Err(3);
    }
    if !built(ctx) {
        ctx.warn("Outline build entry point or server module is absent.");
        return Err(3);
    }
    if !loopback_bind(main) {
        ctx.warn("Outline build artifact does not show the approved loopback bind.");
        return Err(3);
    }
    check(root_code(
        ctx,
        &[
            "install",
            "-d",
            "-o",
            "outline",
            "-g",
            "outline",
            "-m",
            "750",
            "/var/lib/outline/data",
        ],
        false,
    ))?;
    let changed = outline_config(ctx).map_err(|_| 3)?;
    let source = format!("{}/editions/project/systemd/oaos-outline.service", ctx.repo);
    let exists = std::path::Path::new(unit).exists();
    if exists && !ctx.same(&source, unit) {
        ctx.warn("Existing Outline service unit differs; preserving it for review.");
        return Err(3);
    }
    if !exists {
        check(root_code(
            ctx,
            &["install", "-m", "644", &source, unit],
            false,
        ))?;
        check(root_code(ctx, &["systemctl", "daemon-reload"], false))?;
    }
    let was_active = systemctl_quiet(ctx, "is-active", "oaos-outline");
    enable(ctx, "oaos-outline")?;
    if changed == "changed" && was_active {
        check(root_code(
            ctx,
            &["systemctl", "restart", "oaos-outline"],
            false,
        ))?;
    }
    Ok(())
}

/// `ss -H -ltn '( sport = :PORT )' | awk '{print $4}'`
fn listener(ctx: &Ctx, port: &str) -> String {
    ctx.cmd("ss")
        .args(["-H", "-ltn", &format!("( sport = :{port} )")])
        .capture()
        .err_null()
        .run()
        .out
        .lines()
        .map(|l| l.split_whitespace().nth(3).unwrap_or(""))
        .collect::<Vec<_>>()
        .join("\n")
        .trim_end_matches('\n')
        .to_owned()
}

fn health(ctx: &Ctx) -> Step {
    const SERVICES: [&str; 4] = ["postgresql", "redis-server", "mattermost", "oaos-outline"];
    let start = Instant::now();
    let deadline = Duration::from_secs(360);
    while start.elapsed() < deadline {
        let mut healthy = true;
        for service in SERVICES {
            if !systemctl_quiet(ctx, "is-active", service) {
                healthy = false;
            }
        }
        let redis = listener(ctx, "6379");
        let mm = listener(ctx, "8065");
        let outline = listener(ctx, "3000");
        let curl = |url: &str| {
            ctx.cmd("curl")
                .args(["-fsS", "--max-time", "3", url])
                .capture()
                .err_null()
                .run()
        };
        let ok = healthy
            && redis == "127.0.0.1:6379"
            && mm == "127.0.0.1:8065"
            && outline == "127.0.0.1:3000"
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
            && curl("http://127.0.0.1:8065/api/v4/system/ping")
                .text()
                .contains("\"status\":\"OK\"")
            && {
                let done = curl("http://127.0.0.1:3000/_health");
                done.ok() && done.text() == "OK"
            };
        if ok {
            return Ok(());
        }
        if start.elapsed() >= deadline {
            break;
        }
        std::thread::sleep(Duration::from_secs(2));
    }
    for service in SERVICES {
        let state = ctx
            .cmd("systemctl")
            .args(["is-active", service])
            .capture()
            .err_null()
            .run()
            .text();
        ctx.warn(&format!("{service}: {state}."));
    }
    ctx.warn("Native stack health timeout; inspect service journals without printing secrets.");
    Err(3)
}

pub fn stack(ctx: &Ctx) -> Step {
    if !["apt-get", "systemctl", "python3", "openssl", "ss"]
        .iter()
        .all(|tool| ctx.have(tool))
    {
        ctx.warn("Ubuntu apt, systemd, Python, OpenSSL and iproute2 are required.");
        return Err(3);
    }
    let release = os_release()?;
    if !supported(&release) {
        ctx.warn("Native Project stack requires Ubuntu 22.04 or 24.04 LTS with PostgreSQL 14+.");
        return Err(3);
    }
    let mut domains = Vec::new();
    for key in ["OAOS_CHAT_DOMAIN", "OAOS_NOTE_DOMAIN", "OAOS_PORTAL_DOMAIN"] {
        let Some(domain) = project_domain(ctx, key) else {
            ctx.warn("G6: store the base domain with 'bash bootstrap/bin/oaos-secret-set OAOS_BASE_DOMAIN' (A records chat, note and portal point to this server), or OAOS_CHAT_DOMAIN, OAOS_NOTE_DOMAIN and OAOS_PORTAL_DOMAIN separately.");
            return Err(3);
        };
        domains.push(domain);
    }
    let dir = stack_dir(ctx);
    seed_env(
        ctx,
        &dir,
        [
            ("CHAT_DOMAIN", domains[0].as_str()),
            ("NOTE_DOMAIN", domains[1].as_str()),
            ("PORTAL_DOMAIN", domains[2].as_str()),
        ],
    )?;
    postgres(ctx).map_err(|_| 3)?;
    redis(ctx).map_err(|_| 3)?;
    mattermost(ctx).map_err(|_| 3)?;
    outline(ctx).map_err(|_| 3)?;
    health(ctx).map_err(|_| 3)?;
    let mm_version = ctx
        .cmd("dpkg-query")
        .args(["-W", "-f=${Version}", "mattermost"])
        .capture()
        .err_null()
        .run();
    let mm_version = if mm_version.ok() && !mm_version.text().is_empty() {
        mm_version.text()
    } else {
        "unknown".to_owned()
    };
    let out = |prog: &str| ctx.cmd(prog).arg("--version").capture().run().text();
    let versions = format!(
        "PostgreSQL: {}\nRedis: {}\nMattermost: {mm_version}\nNode.js: {}\nOutline: v1.10.1 ({OUTLINE_COMMIT})\n",
        out("psql"),
        out("redis-server"),
        out("/usr/bin/node")
    );
    let file = format!("{dir}/versions.txt");
    if ctx.write(&file, &versions).is_err() || ctx.chmod(&file, 0o600).is_err() {
        return Err(3);
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pinned_commit_matches_the_shell() {
        let native = include_str!("../../../../editions/project/native-stack.sh");
        assert!(native.contains(&format!("OAOS_OUTLINE_COMMIT={OUTLINE_COMMIT}\n")));
        assert!(native.contains(
            "printf '[Unit]\\nAfter=postgresql.service\\nRequires=postgresql.service\\n'"
        ));
        assert_eq!(MM_DROPIN.lines().count(), 3);
    }

    #[test]
    fn loopback_pattern_is_line_based() {
        assert!(LOOPBACK_BIND.is_match("server.listen(normalizedPort, \"127.0.0.1\");"));
        assert!(!LOOPBACK_BIND.is_match("server.listen(port)\n127.0.0.1"));
    }
}
