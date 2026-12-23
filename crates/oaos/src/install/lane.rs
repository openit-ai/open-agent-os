//! The Personal platform boundary used by the installer (`bootstrap/lib/platform.sh`): the
//! same external commands with the same arguments, per lane. Return values follow the Shell
//! functions: 0 success, 1 failure, 3 BLOCKED, 4 "not provided on this lane".

use std::sync::LazyLock;
use std::time::Duration;

use regex::Regex;

use super::ctx::{Ctx, Lane, dirname};
use crate::platform;

fn re(pattern: &str) -> Regex {
    Regex::new(pattern).expect("built-in pattern is valid")
}

/// `os_detect`: the lane, or the BLOCKED reason (exit 3).
pub fn detect(ctx: &Ctx) -> Result<Lane, String> {
    let arch = std::env::consts::ARCH;
    if arch != "x86_64" && arch != "aarch64" {
        return Err(format!("Unsupported CPU architecture: {arch}"));
    }
    let mut lane = match std::env::consts::OS {
        "linux" => Lane::Linux,
        "macos" if arch == "aarch64" => Lane::Macos,
        "macos" => return Err("BLOCKED: Personal macOS requires Apple Silicon.".into()),
        "windows" => Lane::Windows,
        other => return Err(format!("BLOCKED: unsupported OS: {other}.")),
    };
    if let Some(test) = ctx.var("OAOS_TEST_PLATFORM") {
        if !ctx.var_is("OAOS_TEST_MODE", "1") {
            return Err("BLOCKED: OAOS_TEST_PLATFORM requires OAOS_TEST_MODE=1.".into());
        }
        lane = match test.as_str() {
            "linux" => Lane::Linux,
            "macos" => Lane::Macos,
            "windows-gitbash" => Lane::Windows,
            _ => return Err("BLOCKED: invalid OAOS_TEST_PLATFORM.".into()),
        };
    }
    Ok(lane)
}

/// `platform_python`: the Python 3 command path, or BLOCKED (message on stderr).
pub fn python(ctx: &Ctx) -> Result<String, i32> {
    let works = |p: &str| {
        ctx.cmd(p)
            .args(["-c", "import sys; assert sys.version_info[0] == 3"])
            .quiet()
            .run()
            .ok()
    };
    if ctx.windows() {
        for candidate in ["python3", "python"] {
            if let Some(path) = ctx.which(candidate)
                && works(candidate)
            {
                return Ok(path);
            }
        }
        if let Some(local) = ctx.var("LOCALAPPDATA") {
            let candidate = ctx.convert(
                "-u",
                &format!("{local}/hermes/hermes-agent/venv/Scripts/python.exe"),
            )?;
            if ctx.which(&candidate).is_some() && works(&candidate) {
                return Ok(candidate);
            }
        }
    } else if let Some(path) = ctx.which("python3") {
        return Ok(path);
    }
    eprintln!(
        "BLOCKED: Python 3 is required for state JSON, Telegram checks, model timeout, backup pruning, and secret scanning."
    );
    Err(3)
}

/// `platform_hermes_home`
pub fn hermes_home(ctx: &Ctx) -> Result<String, i32> {
    if ctx.windows() {
        let path = match ctx.var("HERMES_HOME") {
            Some(p) => p,
            None => match ctx.var("LOCALAPPDATA") {
                Some(local) => format!("{local}/hermes"),
                None => {
                    ctx.blocked("LOCALAPPDATA");
                    return Err(3);
                }
            },
        };
        let b = path.as_bytes();
        let native = (b.len() >= 2 && b[0].is_ascii_alphabetic() && b[1] == b':')
            || path.starts_with("\\\\");
        if native {
            ctx.convert("-u", &path)
        } else {
            Ok(path)
        }
    } else {
        Ok(ctx
            .var("HERMES_HOME")
            .unwrap_or_else(|| format!("{}/.hermes", ctx.home())))
    }
}

/// `platform_path NAME`: Err(4) for the Windows Himalaya config (left manual).
pub fn path(ctx: &Ctx, name: &str) -> Result<String, i32> {
    let home = ctx.home();
    Ok(match name {
        "state" => format!("{home}/.oaos-install/state.json"),
        "logs" => format!("{home}/.oaos/logs"),
        "backups" => format!("{home}/.oaos/backups"),
        "cache" => format!("{home}/.oaos/cache"),
        "wiki" => format!("{home}/data/wiki"),
        "relay" => format!("{home}/data/wiki.git"),
        "himalaya" if ctx.windows() => return Err(4),
        "himalaya" => format!("{home}/.config/himalaya/config.toml"),
        "scripts" => format!("{}/scripts", hermes_home(ctx)?),
        "bin" => format!("{home}/.oaos/bin"),
        _ => return Err(1),
    })
}

/// `oaos_hermes_path`: put the official installers' command directory on PATH.
pub fn hermes_path(ctx: &Ctx, with_home: bool) {
    if ctx.have("hermes") {
        return;
    }
    let mut dirs = vec![format!("{}/.local/bin", ctx.home())];
    if with_home
        && let Ok(home) = hermes_home(ctx)
        && !home.is_empty()
    {
        dirs.push(format!("{home}/bin"));
    }
    for dir in dirs {
        if ctx.which(&format!("{dir}/hermes")).is_some()
            || ctx.which(&format!("{dir}/hermes.exe")).is_some()
        {
            ctx.path_prepend(&dir);
            return;
        }
    }
}

/// `run_root CMD...`. With STDIN (only `tee` uses it) the command's output is discarded,
/// as `printf ... | run_root tee FILE >/dev/null` does.
pub fn run_root(ctx: &Ctx, args: &[&str], stdin: Option<&str>) -> i32 {
    if ctx.dry_run.get() {
        ctx.info(&format!("Would run as root: {}", args.join(" ")));
        return 0;
    }
    fn with_input<'a>(run: super::ctx::Run<'a>, stdin: Option<&str>) -> super::ctx::Run<'a> {
        match stdin {
            Some(data) => run.stdin_data(data.as_bytes().to_vec()).out_null(),
            None => run,
        }
    }
    let with_input = |run| with_input(run, stdin);
    if is_root() {
        return with_input(ctx.cmd(args[0]).args(args[1..].iter().copied()))
            .run()
            .code;
    }
    if ctx.have("sudo") && ctx.cmd("sudo").args(["-n", "true"]).quiet().run().ok() {
        return with_input(ctx.cmd("sudo").arg("-n").args(args.iter().copied()))
            .run()
            .code;
    }
    ctx.warn(&format!(
        "Root access unavailable; item blocked: {}",
        args.join(" ")
    ));
    3
}

#[cfg(unix)]
fn is_root() -> bool {
    rustix::process::geteuid().is_root()
}
#[cfg(not(unix))]
fn is_root() -> bool {
    false
}

/// `platform_check_os` (Linux warns when the host is not an Ubuntu LTS).
pub fn check_os(ctx: &Ctx) {
    if !ctx.is(Lane::Linux) {
        return;
    }
    let (mut id, mut version) = (String::new(), String::new());
    if let Ok(text) = std::fs::read_to_string("/etc/os-release") {
        for line in text.lines() {
            let Some((key, value)) = line.split_once('=') else {
                continue;
            };
            let value = value.trim().trim_matches('"').trim_matches('\'').to_owned();
            match key.trim() {
                "ID" => id = value,
                "VERSION_ID" => version = value,
                _ => {}
            }
        }
    }
    let lts = ["20.04", "22.04", "24.04", "26.04"].contains(&version.as_str());
    if id != "ubuntu" || !lts {
        let or = |v: &str| {
            if v.is_empty() {
                "unknown".to_owned()
            } else {
                v.to_owned()
            }
        };
        ctx.warn(&format!(
            "Ubuntu LTS is recommended; detected {} {}. Continuing.",
            or(&id),
            or(&version)
        ));
    }
}

/// `platform_require_tools`
pub fn require_tools(ctx: &Ctx) -> i32 {
    match ctx.lane() {
        Some(Lane::Linux) => {
            for tool in [
                "bash", "git", "curl", "python3", "tar", "mktemp", "awk", "grep", "sed",
            ] {
                if !ctx.have(tool) {
                    eprintln!("BLOCKED: required tool unavailable: {tool}");
                    return 3;
                }
            }
            0
        }
        Some(Lane::Macos) => {
            let mut missing = false;
            for tool in ["bash", "git", "curl"] {
                if !ctx.have(tool) || !ctx.cmd(tool).arg("--version").quiet().run().ok() {
                    eprintln!(
                        "BLOCKED: install {tool} manually (Xcode Command Line Tools or your package manager); no automatic brew installation."
                    );
                    missing = true;
                }
            }
            for tool in ["tar", "mktemp", "awk", "grep", "sed", "shasum", "sysctl"] {
                if !ctx.have(tool) {
                    eprintln!("BLOCKED: required macOS tool unavailable: {tool}");
                    missing = true;
                }
            }
            missing |= python(ctx).is_err();
            if missing { 3 } else { 0 }
        }
        Some(Lane::Windows) => {
            let mut missing = false;
            for tool in ["bash", "git", "curl"] {
                if !ctx.have(tool) || !ctx.cmd(tool).arg("--version").quiet().run().ok() {
                    eprintln!(
                        "BLOCKED: install Git for Windows with real Bash, git and curl; missing {tool}."
                    );
                    missing = true;
                }
            }
            let real_bash = ctx
                .cmd("bash")
                .args([
                    "-c",
                    "[[ -n ${BASH_VERSION:-} && -n ${BASH_VERSINFO[0]:-} ]]",
                ])
                .quiet()
                .run()
                .ok();
            if !real_bash {
                eprintln!(
                    "BLOCKED: selected bash executable is ash/BusyBox; install real Git for Windows Bash."
                );
                missing = true;
            }
            for tool in [
                "tar",
                "mktemp",
                "awk",
                "grep",
                "sed",
                "cygpath",
                "powershell.exe",
            ] {
                if !ctx.have(tool) {
                    eprintln!("BLOCKED: required Windows Git Bash tool unavailable: {tool}");
                    missing = true;
                }
            }
            missing |= python(ctx).is_err();
            if missing { 3 } else { 0 }
        }
        None => 3,
    }
}

/// `platform_package_prereqs` (Ubuntu packages that are not installed).
pub fn package_prereqs(ctx: &Ctx) -> Vec<String> {
    if !ctx.is(Lane::Linux) {
        return Vec::new();
    }
    let dpkg = ctx.have("dpkg-query");
    ["git", "curl", "xz-utils", "ca-certificates"]
        .into_iter()
        .filter(|pkg| {
            !dpkg
                || !ctx
                    .cmd("dpkg-query")
                    .args(["-W", "-f=${Status}", pkg])
                    .capture()
                    .err_null()
                    .run()
                    .out
                    .contains("install ok installed")
        })
        .map(str::to_owned)
        .collect()
}

/// `platform_package_install PKG...`
pub fn package_install(ctx: &Ctx, packages: &[String]) -> i32 {
    if !ctx.is(Lane::Linux) {
        ctx.blocked("manual prerequisite installation");
        return 3;
    }
    if packages.is_empty() {
        return 0;
    }
    if !ctx.have("apt-get") {
        ctx.warn("Package manager unavailable; required packages need manual installation.");
        return 3;
    }
    let code = run_root(ctx, &["apt-get", "update"], None);
    if code != 0 {
        return code;
    }
    let mut args = vec!["apt-get", "install", "-y"];
    args.extend(packages.iter().map(String::as_str));
    run_root(ctx, &args, None)
}

/// `platform_swap_prepare`
pub fn swap_prepare(ctx: &Ctx) -> i32 {
    match ctx.lane() {
        Some(Lane::Macos) => {
            ctx.info("macOS manages swap; inspect virtual memory in System Settings if capacity is insufficient.");
            return 0;
        }
        Some(Lane::Windows) => {
            ctx.info("Windows manages the pagefile; inspect system virtual memory settings if capacity is insufficient.");
            return 0;
        }
        _ => {}
    }
    let meminfo = std::fs::read_to_string("/proc/meminfo").unwrap_or_default();
    let Some(ram_kb) = meminfo
        .lines()
        .find(|l| l.starts_with("MemTotal:"))
        .and_then(|l| l.split_whitespace().nth(1))
        .and_then(|v| v.parse::<u64>().ok())
    else {
        return 3;
    };
    let Ok(swaps) = std::fs::read_to_string("/proc/swaps") else {
        return 3;
    };
    let swap_count = swaps.lines().count().saturating_sub(1);
    if ram_kb >= 16_777_216 || swap_count != 0 {
        return 0;
    }
    if std::path::Path::new("/swapfile").exists() {
        ctx.warn("An inactive /swapfile exists; preserving it for manual review.");
        return 3;
    }
    let df = ctx.cmd("df").args(["-Pk", "/"]).capture().run().out;
    let fields: Vec<&str> = df
        .lines()
        .nth(1)
        .map(|l| l.split_whitespace().collect())
        .unwrap_or_default();
    let capacity = fields.get(1).and_then(|v| v.parse::<u64>().ok());
    let available = fields.get(3).and_then(|v| v.parse::<u64>().ok());
    let enough = match (capacity, available) {
        (Some(c), Some(a)) => a >= 10_485_760 && (a - 8_388_608) * 10 >= c,
        _ => false,
    };
    if !enough {
        ctx.warn("Not enough free space on / for an 8 GiB swapfile (needs 10 GiB free and >10% left afterwards); add swap manually.");
        return 3;
    }
    for step in [
        &["fallocate", "-l", "8G", "/swapfile"][..],
        &["chmod", "600", "/swapfile"],
        &["mkswap", "/swapfile"],
        &["swapon", "/swapfile"],
    ] {
        if run_root(ctx, step, None) != 0 {
            return 3;
        }
    }
    run_root(
        ctx,
        &[
            "bash",
            "-c",
            "grep -qE \"^/swapfile[[:space:]]\" /etc/fstab || printf \"%s\\n\" \"/swapfile none swap sw 0 0\" >> /etc/fstab",
        ],
        None,
    )
}

/// `platform_timezone_get`
pub fn timezone_get(ctx: &Ctx) -> String {
    match ctx.lane() {
        Some(Lane::Linux) => ctx
            .cmd("timedatectl")
            .args(["show", "-p", "Timezone", "--value"])
            .capture()
            .err_null()
            .run()
            .text(),
        Some(Lane::Macos) => {
            let zone = ctx
                .cmd("readlink")
                .arg("/etc/localtime")
                .capture()
                .err_null()
                .run()
                .text();
            if let Some((_, tail)) = zone.rsplit_once("/zoneinfo/") {
                return tail.to_owned();
            }
            let done = ctx
                .cmd("systemsetup")
                .arg("-gettimezone")
                .capture()
                .err_null()
                .run();
            if done.ok() {
                done.text()
                    .strip_prefix("Time Zone: ")
                    .map_or_else(|| done.text(), str::to_owned)
            } else {
                String::new()
            }
        }
        Some(Lane::Windows) => ps(ctx, "(Get-TimeZone).Id").text().replace('\r', ""),
        None => String::new(),
    }
}

/// `platform_timezone_set ZONE`
pub fn timezone_set(ctx: &Ctx, zone: &str) -> i32 {
    match ctx.lane() {
        Some(Lane::Linux) => run_root(ctx, &["timedatectl", "set-timezone", zone], None),
        Some(Lane::Macos) => {
            eprintln!(
                "BLOCKED: set macOS timezone manually in System Settings > General > Date & Time (requested {zone}); administrator access and systemsetup behavior require device validation."
            );
            3
        }
        _ => {
            eprintln!(
                "BLOCKED: map IANA timezone {zone} to a verified Windows ID and set it manually in Windows Settings > Time & language > Date & time."
            );
            3
        }
    }
}

const LOGIND_CONF: &str = "/etc/systemd/logind.conf.d/oaos-personal.conf";

/// `platform_sleep_policy`
pub fn sleep_policy(ctx: &Ctx) -> i32 {
    match ctx.lane() {
        Some(Lane::Macos) => {
            ctx.info("Confirm macOS sleep and login behavior manually for gateway availability.");
            return 0;
        }
        Some(Lane::Windows) => {
            ctx.info("Confirm Windows power and login policy manually for gateway availability.");
            return 0;
        }
        _ => {}
    }
    let mut blocked = false;
    if !std::path::Path::new(LOGIND_CONF).is_file() {
        if run_root(
            ctx,
            &["install", "-d", "-m", "755", "/etc/systemd/logind.conf.d"],
            None,
        ) == 0
        {
            let body = "[Login]\nHandleLidSwitch=ignore\nHandleLidSwitchExternalPower=ignore\nIdleAction=ignore\n";
            if run_root(ctx, &["tee", LOGIND_CONF], Some(body)) != 0 {
                blocked = true;
            }
            if !ctx.dry_run.get() {
                ctx.warn("Changed host setting: /etc/systemd/logind.conf.d/oaos-personal.conf ignores lid switch and idle actions; it takes effect after a safe logind restart or reboot.");
            }
        } else {
            blocked = true;
        }
    }
    let to_mask: Vec<&str> = [
        "sleep.target",
        "suspend.target",
        "hibernate.target",
        "hybrid-sleep.target",
    ]
    .into_iter()
    .filter(|t| {
        ctx.cmd("systemctl")
            .args(["is-enabled", t])
            .capture()
            .err_null()
            .run()
            .text()
            != "masked"
    })
    .collect();
    if !to_mask.is_empty() {
        let mut args = vec!["systemctl", "mask"];
        args.extend(&to_mask);
        if run_root(ctx, &args, None) == 0 {
            if !ctx.dry_run.get() {
                let list = to_mask.join(" ");
                ctx.warn(&format!("Changed host setting: masked {list} so the gateway stays reachable. Undo with: sudo systemctl unmask {list}"));
            }
        } else {
            blocked = true;
        }
    }
    i32::from(blocked)
}

/// `platform_windows_ps SCRIPT` with captured output.
pub fn ps(ctx: &Ctx, script: &str) -> super::ctx::Done {
    ctx.cmd("powershell.exe")
        .args(["-NoProfile", "-NonInteractive", "-Command", script])
        .capture()
        .run()
}

/// `platform_secret_protect FILE`
pub fn secret_protect(ctx: &Ctx, file: &str) -> i32 {
    if ctx.windows() {
        if ctx.dry_run.get() {
            ctx.info(&format!("Would protect {file} with NTFS ACL."));
            return 0;
        }
        let Ok(native) = ctx.convert("-w", file) else {
            return 3;
        };
        let sid_out = ps(
            ctx,
            "[Security.Principal.WindowsIdentity]::GetCurrent().User.Value",
        );
        if !sid_out.ok() {
            return 3;
        }
        let sid = sid_out.text().replace('\r', "");
        if !sid.starts_with("S-1-") {
            return 3;
        }
        let granted = ctx
            .cmd("icacls.exe")
            .env("MSYS2_ARG_CONV_EXCL", "*")
            .args([
                native.as_str(),
                "/inheritance:r",
                "/grant:r",
                &format!("*{sid}:(F)"),
                "*S-1-5-18:(F)",
                "*S-1-5-32-544:(F)",
            ])
            .out_null()
            .run();
        if !granted.ok() {
            return 3;
        }
        return secret_check(ctx, file);
    }
    if ctx.dry_run.get() {
        ctx.info(&format!("Would protect {file}."));
        return 0;
    }
    if ctx.chmod(file, 0o600).is_err() {
        return 1;
    }
    if ctx.is(Lane::Macos) {
        return secret_check(ctx, file);
    }
    0
}

const WINDOWS_ACL_CHECK: &str = r#"
$path = $env:OAOS_SECRET_NATIVE_PATH
$drive = New-Object System.IO.DriveInfo -ArgumentList ([System.IO.Path]::GetPathRoot($path))
if ($drive.DriveFormat -ne "NTFS") { exit 3 }
$identity = [Security.Principal.WindowsIdentity]::GetCurrent().User.Value
$acl = Get-Acl -LiteralPath $path
$owner = $acl.Owner
$ownerSid = $owner
try { $ownerSid = (New-Object System.Security.Principal.NTAccount -ArgumentList $owner).Translate([Security.Principal.SecurityIdentifier]).Value } catch {}
if ($ownerSid -ne $identity -or -not $acl.AreAccessRulesProtected) { exit 3 }
$allowed = @($identity, "S-1-5-18", "S-1-5-32-544")
foreach ($rule in $acl.Access) {
  $sid = $rule.IdentityReference.Value
  try { $sid = $rule.IdentityReference.Translate([Security.Principal.SecurityIdentifier]).Value } catch {}
  if ($sid -notin $allowed) { exit 3 }
}
exit 0"#;

/// `platform_secret_check FILE` (Linux/macOS: `oaos platform file-check`, C-46).
pub fn secret_check(ctx: &Ctx, file: &str) -> i32 {
    if ctx.windows() {
        if !ctx.is_file(file) {
            return 1;
        }
        let Ok(native) = ctx.convert("-w", file) else {
            return 3;
        };
        return ctx
            .cmd("powershell.exe")
            .env("OAOS_SECRET_NATIVE_PATH", native)
            .args([
                "-NoProfile",
                "-NonInteractive",
                "-Command",
                WINDOWS_ACL_CHECK,
            ])
            .quiet()
            .run()
            .code;
    }
    match platform::file_check(&ctx.fsp(file)) {
        platform::FileCheck::Ok => 0,
        _ => 1,
    }
}

/// `platform_portable_atomic_write FILE` with CONTENT.
pub fn atomic_write(ctx: &Ctx, file: &str, content: &str) -> i32 {
    if ctx.dry_run.get() {
        ctx.info(&format!("Would atomically write {file}."));
        return 0;
    }
    let Ok(tmp) = ctx.mktemp(&format!("{file}.tmp")) else {
        return 1;
    };
    let ok = ctx.write(&tmp, content).is_ok()
        && secret_protect(ctx, &tmp) == 0
        && ctx.rename(&tmp, file).is_ok()
        && secret_check(ctx, file) == 0;
    if ok {
        0
    } else {
        ctx.rm(&tmp);
        3
    }
}

/// `platform_install_hermes INSTALLER`: the exit code of the official installer.
pub fn install_hermes(ctx: &Ctx, installer: &str) -> i32 {
    if ctx.dry_run.get() {
        ctx.info(if ctx.windows() {
            "Would run saved official PowerShell Hermes installer."
        } else {
            "Would run saved official Hermes installer."
        });
        return 0;
    }
    match ctx.lane() {
        Some(Lane::Linux) => ctx.cmd("bash").arg(installer).run().code,
        Some(Lane::Macos) => match hermes_home(ctx) {
            Ok(home) => {
                ctx.cmd("bash")
                    .env("HERMES_HOME", home)
                    .arg(installer)
                    .run()
                    .code
            }
            Err(code) => code,
        },
        _ => {
            let Ok(native) = ctx.convert("-w", installer) else {
                return 3;
            };
            let Ok(home) = hermes_home(ctx) else {
                return 3;
            };
            let Ok(native_home) = ctx.convert("-w", &home) else {
                return 3;
            };
            // -NonInteractive: the installer's final `hermes setup` needs a Windows console.
            ctx.cmd("powershell.exe")
                .env("HERMES_HOME", native_home.clone())
                .args([
                    "-NoProfile",
                    "-ExecutionPolicy",
                    "Bypass",
                    "-File",
                    native.as_str(),
                    "-HermesHome",
                    native_home.as_str(),
                    "-NonInteractive",
                ])
                .run()
                .code
        }
    }
}

// --- Gateway ---------------------------------------------------------------------------

static STATUS_STOPPED: LazyLock<Regex> = LazyLock::new(|| {
    re(
        r"(?mi)^✗ .*(gateway service is stopped|not loaded|not installed|no gateway process|no fallback process|not running)",
    )
});
static STATUS_UNMANAGED: LazyLock<Regex> =
    LazyLock::new(|| re(r"(?mi)running manually|^⚠ .*but the service is not active"));
static STATUS_RUNNING: LazyLock<Regex> = LazyLock::new(|| {
    re(
        r"(?mi)^✓ .*(gateway (service )?is running|supervised by launchd \(PID [0-9]+\)|fallback process is running \(PID [0-9]+\)|gateway process running \(PID:? [0-9]+)",
    )
});
static STATUS_VERDICT: LazyLock<Regex> = LazyLock::new(|| re(r"(?m)^(✓|✗|⚠) "));
static STATUS_WORD: LazyLock<Regex> = LazyLock::new(|| re(r"(?mi)(^|[\s:])(running|active)(\s|$)"));
static STATUS_NEGATIVE: LazyLock<Regex> =
    LazyLock::new(|| re(r"(?i)not running|inactive|stopped|not supervising"));
static STATUS_CLIENT: LazyLock<Regex> = LazyLock::new(|| {
    re(
        r"(?mi)running manually|but the service is not active|detached gateway process is running|^✓ gateway process running \(PID",
    )
});

/// `platform_gateway_status_text_running STATUS` (Hermes 0.23 verdict lines first).
pub fn status_text_running(status: &str) -> bool {
    if STATUS_STOPPED.is_match(status) || STATUS_UNMANAGED.is_match(status) {
        return false;
    }
    if STATUS_RUNNING.is_match(status) {
        return true;
    }
    if STATUS_VERDICT.is_match(status) {
        return false;
    }
    STATUS_WORD.is_match(status) && !STATUS_NEGATIVE.is_match(status)
}

/// The `stop_unmanaged_gateway` marker of a client-started gateway.
pub fn status_client_started(status: &str) -> bool {
    STATUS_CLIENT.is_match(status)
}

/// `hermes gateway status` output (stderr dropped); None when it failed.
fn gateway_status_text(ctx: &Ctx, strip_cr: bool) -> Option<String> {
    let done = ctx
        .cmd("hermes")
        .args(["gateway", "status"])
        .capture()
        .err_null()
        .run();
    if !done.ok() {
        return None;
    }
    let text = done.text();
    Some(if strip_cr {
        text.replace('\r', "")
    } else {
        text
    })
}

fn linux_unit(ctx: &Ctx) -> String {
    format!("{}/.config/systemd/user/hermes-gateway.service", ctx.home())
}

/// `platform_gateway_status`: 0 running as the service, 1 not, 3 wrong lane.
pub fn gateway_status(ctx: &Ctx) -> i32 {
    if ctx.is(Lane::Linux) && !ctx.is_file(&linux_unit(ctx)) {
        return 1;
    }
    match gateway_status_text(ctx, ctx.windows()) {
        Some(status) if status_text_running(&status) => 0,
        _ => 1,
    }
}

/// `platform_gateway_install`
pub fn gateway_install(ctx: &Ctx) -> i32 {
    if ctx.dry_run.get() {
        ctx.info("Would install Hermes gateway.");
        return 0;
    }
    let args = ["gateway", "install", "--start-on-login", "--start-now"];
    if ctx.windows() {
        let identity = ps(
            ctx,
            "[Security.Principal.WindowsIdentity]::GetCurrent().Name",
        );
        let identity = identity.text().replace('\r', "");
        let run = ctx
            .cmd("hermes")
            .env("HERMES_GATEWAY_INSTALL_START_ON_LOGIN", "1")
            .args(args)
            .out_null();
        // Over OpenSSH USERDOMAIN is WORKGROUP; Hermes uses a USERNAME holding a backslash as is.
        let run = if identity.contains('\\') {
            run.env("USERNAME", identity)
        } else {
            run
        };
        return run.run().code;
    }
    ctx.cmd("hermes").args(args).out_null().run().code
}

/// `platform_gateway_autostart registered|ensure|check`
pub fn gateway_autostart(ctx: &Ctx, action: &str) -> i32 {
    match ctx.lane() {
        Some(Lane::Linux) => {
            let enabled = || {
                ctx.cmd("systemctl")
                    .args(["--user", "is-enabled", "hermes-gateway"])
                    .quiet()
                    .run()
                    .ok()
            };
            let linger = |user: &str| {
                ctx.cmd("loginctl")
                    .args(["show-user", user, "-p", "Linger", "--value"])
                    .capture()
                    .err_null()
                    .run()
                    .text()
                    == "yes"
            };
            let user = || ctx.cmd("id").arg("-un").capture().run().text();
            match action {
                "registered" => i32::from(!enabled()),
                "ensure" => {
                    if !enabled() {
                        ctx.warn("Gateway user service is not enabled.");
                        return 3;
                    }
                    let name = user();
                    if !linger(&name)
                        && run_root(ctx, &["loginctl", "enable-linger", &name], None) != 0
                    {
                        return 3;
                    }
                    0
                }
                "check" => {
                    let link = format!(
                        "{}/.config/systemd/user/default.target.wants/hermes-gateway.service",
                        ctx.home()
                    );
                    i32::from(!(ctx.is_link(&link) && linger(&user())))
                }
                _ => 1,
            }
        }
        Some(Lane::Macos) => {
            if !["registered", "check", "ensure"].contains(&action) {
                return 1;
            }
            let listed = ctx
                .cmd("launchctl")
                .arg("list")
                .capture()
                .err_null()
                .run()
                .out;
            let found = re(r"(?i)hermes.*gateway|gateway.*hermes").is_match(&listed);
            if !found {
                eprintln!("BLOCKED: Hermes gateway launchd registration was not found.");
                return 3;
            }
            if action == "check" {
                return gateway_status(ctx);
            }
            0
        }
        Some(Lane::Windows) => {
            if !["registered", "check", "ensure"].contains(&action) {
                return 1;
            }
            let Some(status) = gateway_status_text(ctx, true) else {
                return 3;
            };
            let task = status
                .lines()
                .find_map(|line| {
                    // sed's greedy `.*` keeps the last occurrence on the line.
                    line.rfind("Hermes_Gateway").map(|i| {
                        line[i..]
                            .split(char::is_whitespace)
                            .next()
                            .unwrap_or("Hermes_Gateway")
                            .to_owned()
                    })
                })
                .unwrap_or_else(|| "Hermes_Gateway".into());
            let task = task.strip_suffix(':').unwrap_or(&task).to_owned();
            let logon = ctx.have("schtasks.exe")
                && re(r"(?i)<([[:alnum:]_]+:)?LogonTrigger([\s>])").is_match(
                    &ctx.cmd("schtasks.exe")
                        .env("MSYS2_ARG_CONV_EXCL", "*")
                        .args(["/Query", "/TN", task.as_str(), "/XML"])
                        .capture()
                        .err_null()
                        .run()
                        .out,
                );
            if !logon {
                let Some(appdata) = ctx.var("APPDATA") else {
                    ctx.blocked("gateway ONLOGON task or Startup fallback");
                    return 3;
                };
                let Ok(startup) = ctx.convert(
                    "-u",
                    &format!("{appdata}/Microsoft/Windows/Start Menu/Programs/Startup"),
                ) else {
                    return 3;
                };
                let any = std::fs::read_dir(ctx.fsp(&startup)).is_ok_and(|entries| {
                    entries
                        .flatten()
                        .any(|e| e.file_name().to_string_lossy().contains("Hermes"))
                });
                if !any {
                    ctx.blocked("gateway ONLOGON task or Startup fallback");
                    return 3;
                }
            }
            if action == "check" {
                return gateway_status(ctx);
            }
            0
        }
        None => 3,
    }
}

/// `stop_unmanaged_gateway` (Hermes 0.23 clients start a gateway that holds Telegram).
pub fn stop_unmanaged_gateway(ctx: &Ctx) -> i32 {
    let status = || gateway_status_any(ctx);
    if !status_client_started(&status()) {
        return 0;
    }
    ctx.info("Stopping a client-started (unmanaged) gateway so the service owns Telegram.");
    ctx.cmd("hermes").args(["gateway", "stop"]).quiet().run();
    for _ in 0..10 {
        if !status_client_started(&status()) {
            return 0;
        }
        std::thread::sleep(Duration::from_secs(2));
    }
    ctx.warn("A client-started gateway is still running; run hermes gateway stop, then rerun --stage gateway.");
    3
}

/// `$(hermes gateway status 2>/dev/null | tr -d '\r' || true)`
fn gateway_status_any(ctx: &Ctx) -> String {
    ctx.cmd("hermes")
        .args(["gateway", "status"])
        .capture()
        .err_null()
        .run()
        .text()
        .replace('\r', "")
}

/// `platform_chat_probe`: `hermes chat -Q -q` answers a bare OK line within 60 s.
pub fn chat_probe(ctx: &Ctx) -> bool {
    let done = ctx
        .cmd("hermes")
        .args(["chat", "-Q", "-q", "Reply with exactly: OK"])
        .stdin_null()
        .capture()
        .err_null()
        .timeout(Duration::from_secs(60))
        .run();
    done.ok()
        && done.out.lines().any(|line| {
            line.trim()
                .trim_matches(|c| c == '.' || c == '!')
                .to_uppercase()
                == "OK"
        })
}

// --- Watchdog --------------------------------------------------------------------------

pub const WATCHDOG_LABEL: &str = "ai.openit.oaos.gateway-watchdog";

fn systemd_escape_path(value: &str) -> String {
    format!("\"{}\"", value.replace('%', "%%").replace('"', "\\\""))
}

fn xml_escape(value: &str) -> String {
    value
        .replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
}

fn plist_path(ctx: &Ctx) -> String {
    format!("{}/Library/LaunchAgents/{WATCHDOG_LABEL}.plist", ctx.home())
}

/// `platform_watchdog_install SCRIPT`: 0 registered, 1 write error, 3 blocked.
pub fn watchdog_install(ctx: &Ctx, script: &str) -> i32 {
    match ctx.lane() {
        Some(Lane::Linux) => {
            if ctx.dry_run.get() {
                ctx.info("Would register the oaos-gateway-watchdog systemd user timer.");
                return 0;
            }
            if !ctx.have("systemctl") {
                ctx.warn("systemctl is unavailable; gateway watchdog timer not registered.");
                return 3;
            }
            let unit_dir = format!("{}/.config/systemd/user", ctx.home());
            if ctx.mkdir_p(&unit_dir).is_err() {
                return 1;
            }
            let service = format!(
                "[Unit]\nDescription=OAOS Hermes gateway watchdog\n\n[Service]\nType=oneshot\nExecStart=/usr/bin/env bash {}\n",
                systemd_escape_path(script)
            );
            let timer = "[Unit]\nDescription=Run the OAOS Hermes gateway watchdog every 5 minutes\n\n[Timer]\nOnBootSec=2min\nOnUnitActiveSec=5min\nUnit=oaos-gateway-watchdog.service\n\n[Install]\nWantedBy=timers.target\n";
            if ctx
                .write(
                    &format!("{unit_dir}/oaos-gateway-watchdog.service"),
                    &service,
                )
                .is_err()
                || ctx
                    .write(&format!("{unit_dir}/oaos-gateway-watchdog.timer"), timer)
                    .is_err()
            {
                return 1;
            }
            if !ctx
                .cmd("systemctl")
                .args(["--user", "daemon-reload"])
                .quiet()
                .run()
                .ok()
            {
                ctx.warn("systemctl --user is unavailable in this session.");
                return 3;
            }
            if !ctx
                .cmd("systemctl")
                .args(["--user", "enable", "--now", "oaos-gateway-watchdog.timer"])
                .quiet()
                .run()
                .ok()
            {
                ctx.warn("Could not enable the watchdog timer.");
                return 3;
            }
            0
        }
        Some(Lane::Macos) => {
            let plist = plist_path(ctx);
            if ctx.dry_run.get() {
                ctx.info("Would register the OAOS gateway watchdog launchd agent.");
                return 0;
            }
            if ctx.mkdir_p(&dirname(&plist)).is_err() {
                return 1;
            }
            let body = format!(
                "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n<!DOCTYPE plist PUBLIC \"-//Apple//DTD PLIST 1.0//EN\" \"http://www.apple.com/DTDs/PropertyList-1.0.dtd\">\n<plist version=\"1.0\">\n<dict>\n  <key>Label</key><string>{WATCHDOG_LABEL}</string>\n  <key>ProgramArguments</key><array><string>/bin/bash</string><string>{}</string></array>\n  <key>StartInterval</key><integer>300</integer>\n  <key>RunAtLoad</key><true/>\n</dict>\n</plist>\n",
                xml_escape(script)
            );
            if ctx.write(&plist, &body).is_err() {
                return 1;
            }
            let uid = ctx.cmd("id").arg("-u").capture().run().text();
            ctx.cmd("launchctl")
                .args(["bootout", &format!("gui/{uid}/{WATCHDOG_LABEL}")])
                .quiet()
                .run();
            if !ctx
                .cmd("launchctl")
                .args(["bootstrap", &format!("gui/{uid}"), plist.as_str()])
                .quiet()
                .run()
                .ok()
            {
                ctx.warn("launchctl could not load the watchdog agent.");
                return 3;
            }
            0
        }
        _ => {
            ctx.info("Windows: no OAOS gateway watchdog; the Hermes ONLOGON task restarts the gateway at logon.");
            0
        }
    }
}

/// `platform_watchdog_check`: 0 registered and active, 1 absent, 4 not on this lane.
pub fn watchdog_check(ctx: &Ctx) -> i32 {
    match ctx.lane() {
        Some(Lane::Linux) => {
            if !ctx.is_file(&format!(
                "{}/.config/systemd/user/oaos-gateway-watchdog.timer",
                ctx.home()
            )) {
                return 1;
            }
            let ok = |verb: &str| {
                ctx.cmd("systemctl")
                    .args(["--user", verb, "oaos-gateway-watchdog.timer"])
                    .quiet()
                    .run()
                    .ok()
            };
            i32::from(!(ok("is-enabled") && ok("is-active")))
        }
        Some(Lane::Macos) => {
            if !ctx.is_file(&plist_path(ctx)) {
                return 1;
            }
            let listed = ctx
                .cmd("launchctl")
                .arg("list")
                .capture()
                .err_null()
                .run()
                .out;
            i32::from(!listed.contains(WATCHDOG_LABEL))
        }
        _ => 4,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn gateway_status_text_matches_the_shell_parser() {
        assert!(status_text_running(
            "✓ Gateway is supervised by launchd (PID 55473)"
        ));
        assert!(!status_text_running(
            "Launchd plist: /x\n✗ Gateway service is not loaded\n  Note: a detached gateway process is running (PID 9)"
        ));
        assert!(!status_text_running(
            "✓ Gateway service is registered with launchd\n{ \"PID\" = 0; }"
        ));
        assert!(!status_text_running(
            "✓ Scheduled Task registered: Hermes_Gateway\n  Status: Running\n✗ No gateway process detected"
        ));
        assert!(status_text_running(
            "✓ Scheduled Task registered: Hermes_Gateway\n  Status: Ready\n✓ Gateway process running (PID: 4242)"
        ));
        assert!(status_text_running(
            "     Active: active (running)\nDec 01 systemd[1]: Stopped hermes-gateway.service\n✓ User gateway service is running"
        ));
        assert!(!status_text_running(
            "✓ User gateway service is running\n⚠ Gateway process is running for this profile, but the service is not active"
        ));
        assert!(!status_text_running(
            "✓ Gateway is running (PID: 9)\n  (Running manually, not as a system service)"
        ));
        assert!(status_text_running("running"));
        assert!(status_text_running("Status: running"));
        assert!(!status_text_running("not running"));
        assert!(status_client_started("✓ Gateway process running (PID: 1)"));
        assert!(!status_client_started("✓ User gateway service is running"));
    }

    #[test]
    fn escapes() {
        assert_eq!(systemd_escape_path("/a b/%x\"y"), "\"/a b/%%x\\\"y\"");
        assert_eq!(xml_escape("a&b<c>"), "a&amp;b&lt;c&gt;");
    }
}
