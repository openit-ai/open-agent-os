//! The ten Personal stages (`do_*` in `editions/personal/install.sh`). Each returns the
//! stage's exit code: 0 done, 3 blocked, 4 not selected (mail only), anything else failed.
//! `Err(code)` from `?` is the errexit of the Shell stage subshell: an unguarded command
//! that fails ends the stage with that command's code.

use std::io::IsTerminal as _;
use std::sync::LazyLock;
use std::time::{Duration, SystemTime};

use regex::Regex;

use super::ctx::{Ctx, Lane, basename, dirname};
use super::lane;
use super::text;
use crate::platform;
use crate::probe;

pub(super) type Step = Result<(), i32>;

pub(super) fn re(pattern: &str) -> Regex {
    Regex::new(pattern).expect("built-in pattern is valid")
}

/// Options that change what the stages do.
pub struct Opts {
    pub yes: bool,
    pub timezone: String,
}

pub(super) fn code(step: Step) -> i32 {
    match step {
        Ok(()) => 0,
        Err(c) => c,
    }
}

/// `run_stage NAME`
pub fn run(ctx: &Ctx, opts: &Opts, stage: &str) -> i32 {
    match stage {
        "prep" => code(prep(ctx, opts)),
        "hermes" => code(hermes(ctx, opts)),
        "llm" => code(llm(ctx)),
        "telegram" => code(telegram(ctx)),
        "gateway" => code(gateway(ctx)),
        "wiki" => code(wiki(ctx)),
        "harness" => code(harness(ctx)),
        "cron" => code(cron(ctx)),
        "mail" => mail(ctx),
        // The Rust verifier directly (`oaos verify personal`, §20); same rows and exit codes.
        "verify" => super::verifier::personal(ctx, &[]),
        _ => 1,
    }
}

pub(super) fn need_hermes(ctx: &Ctx) -> Step {
    if ctx.have("hermes") {
        Ok(())
    } else {
        ctx.warn("Hermes is unavailable; complete the hermes stage first.");
        Err(3)
    }
}

/// `hermes config get --raw KEY 2>/dev/null || true`
pub(super) fn config_value(ctx: &Ctx, key: &str) -> String {
    ctx.cmd("hermes")
        .args(["config", "get", "--raw", key])
        .capture()
        .err_null()
        .run()
        .text()
}

pub(super) fn secret_hint(key: &str) -> String {
    format!("bash bootstrap/bin/oaos-secret-set {key}")
}

/// Owner-only directory (700; NTFS keeps profile ACLs).
pub(super) fn private_dir(ctx: &Ctx, dir: &str) -> Step {
    ctx.mkdir_p(dir)?;
    if !ctx.windows() {
        ctx.chmod(dir, 0o700)?;
    }
    Ok(())
}

fn path(ctx: &Ctx, name: &str) -> Result<String, i32> {
    lane::path(ctx, name)
}

// --- prep ------------------------------------------------------------------------------

fn prep(ctx: &Ctx, opts: &Opts) -> Step {
    if lane::require_tools(ctx) != 0 {
        return Err(3);
    }
    private_dir(ctx, &path(ctx, "logs")?)?;
    private_dir(ctx, &path(ctx, "backups")?)?;
    ctx.mkdir_p(&dirname(&path(ctx, "state")?))?;
    let mut blocked = false;
    let missing = lane::package_prereqs(ctx);
    if !missing.is_empty() && lane::package_install(ctx, &missing) != 0 {
        blocked = true;
    }
    if lane::swap_prepare(ctx) != 0 {
        blocked = true;
    }
    if !opts.timezone.is_empty()
        && lane::timezone_get(ctx) != opts.timezone
        && lane::timezone_set(ctx, &opts.timezone) != 0
    {
        blocked = true;
    }
    if lane::sleep_policy(ctx) != 0 {
        blocked = true;
    }
    if blocked { Err(3) } else { Ok(()) }
}

// --- hermes ----------------------------------------------------------------------------

/// A cached installer is reused only while fresh (the reviewed copy is the one that runs).
pub(super) fn installer_stale(ctx: &Ctx, file: &str) -> bool {
    if !ctx.nonempty(file) {
        return true;
    }
    std::fs::metadata(ctx.fsp(file))
        .and_then(|m| m.modified())
        .ok()
        .and_then(|t| SystemTime::now().duration_since(t).ok())
        .is_some_and(|age| age > Duration::from_secs(1440 * 60))
}

pub(super) fn hermes_works(ctx: &Ctx) -> bool {
    ctx.have("hermes") && ctx.cmd("hermes").arg("--version").quiet().run().ok()
}

fn hermes(ctx: &Ctx, opts: &Opts) -> Step {
    if hermes_works(ctx) {
        return Ok(());
    }
    if !ctx.have("curl") {
        ctx.warn("curl is required to download Hermes.");
        return Err(3);
    }
    let pinned = ctx.var("OAOS_HERMES_INSTALLER_SHA256");
    if ctx.windows() && pinned.is_none() {
        ctx.warn("Windows: the official install.ps1 runs only with a pinned checksum. Download https://hermes-agent.nousresearch.com/install.ps1, review it, then rerun with OAOS_HERMES_INSTALLER_SHA256=<sha256>.");
        return Err(3);
    }
    let cache = path(ctx, "cache")?;
    ctx.mkdir_p(&cache)?;
    let (installer, url) = if ctx.windows() {
        (
            format!("{cache}/hermes-install.ps1"),
            "https://hermes-agent.nousresearch.com/install.ps1",
        )
    } else {
        (
            format!("{cache}/hermes-install.sh"),
            "https://hermes-agent.nousresearch.com/install.sh",
        )
    };
    let installer_native = ctx.native(&installer).map_err(|_| 3)?;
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
                url,
                "-o",
                installer_native.as_str(),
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
    if ctx.windows() {
        let native = ctx.convert("-w", &installer).map_err(|_| 3)?;
        let parsed = ctx
            .cmd("powershell.exe")
            .env("OAOS_INSTALLER_NATIVE_PATH", native)
            .args([
                "-NoProfile",
                "-NonInteractive",
                "-Command",
                "$tokens=$null; $errors=$null; [void][System.Management.Automation.Language.Parser]::ParseFile($env:OAOS_INSTALLER_NATIVE_PATH,[ref]$tokens,[ref]$errors); if ($errors.Count -gt 0) { exit 1 }",
            ])
            .out_null()
            .run();
        if !parsed.ok() {
            ctx.rm(&installer);
            ctx.warn("Downloaded PowerShell installer failed syntax validation.");
            return Err(1);
        }
    } else if !ctx.cmd("bash").args(["-n", installer.as_str()]).run().ok() {
        ctx.rm(&installer);
        ctx.warn("Downloaded installer failed syntax validation.");
        return Err(1);
    }
    let actual = platform::sha256(&ctx.fsp(&installer)).map_err(|_| 1)?;
    println!("{actual}  {installer}");
    if pinned.as_ref().is_some_and(|p| *p != actual) {
        ctx.rm(&installer);
        ctx.warn("Hermes installer checksum mismatch.");
        return Err(1);
    }
    if !opts.yes {
        if std::io::stdin().is_terminal() {
            eprint!("Run the saved Hermes installer? [y/N] ");
            let mut answer = String::new();
            let _ = std::io::stdin().read_line(&mut answer);
            let answer = answer.trim_end_matches(['\n', '\r']);
            if answer != "y" && answer != "Y" {
                ctx.warn("Hermes installer awaits approval (--yes).");
                return Err(3);
            }
        } else {
            ctx.warn("Hermes installer awaits approval (--yes).");
            return Err(3);
        }
    }
    let installed = lane::install_hermes(ctx, &installer);
    if installed != 0 {
        return Err(installed);
    }
    lane::hermes_path(ctx, true);
    if !hermes_works(ctx) {
        ctx.warn("Hermes is not on PATH after installation; open a new shell.");
        return Err(3);
    }
    Ok(())
}

// --- llm (G1) --------------------------------------------------------------------------

fn llm(ctx: &Ctx) -> Step {
    need_hermes(ctx)?;
    let model = config_value(ctx, "model");
    if !model.is_empty() && model != "null" && lane::chat_probe(ctx) {
        ctx.info("G1: model probe answered.");
        return Ok(());
    }
    ctx.warn(&format!("G1: no working model yet. Choose a provider (https://opencode.ai/go or https://hermes-agent.nousresearch.com/docs/integrations/providers), then either run 'hermes setup --portal' (Nous Portal OAuth) or store the provider key with '{}' (for example OPENCODE_GO_API_KEY, OPENROUTER_API_KEY, AI_GATEWAY_API_KEY) and pick the model with 'hermes model'. Rerun this stage; it passes when a test request answers.", secret_hint("<PROVIDER>_API_KEY")));
    Err(3)
}

// --- telegram (G2, G3) -----------------------------------------------------------------

static TG_OK: LazyLock<Regex> = LazyLock::new(|| re(r#""ok":\s*true"#));
static TG_CODE: LazyLock<Regex> = LazyLock::new(|| re(r#""error_code":\s*([0-9]+)"#));
static USER_IDS: LazyLock<Regex> = LazyLock::new(|| re(r"^[0-9]+(,[0-9]+)*$"));

/// `oaos_telegram_get_me TOKEN`: curl reads the URL from a config on stdin (no token in argv).
pub(super) fn telegram_get_me(ctx: &Ctx, token: &str) -> Result<(), String> {
    if !ctx.have("curl") {
        return Err("curl unavailable".into());
    }
    let done = ctx
        .cmd("curl")
        .args(["-sS", "--proto", "=https", "--max-time", "15", "-K", "-"])
        .stdin_data(format!(
            "url = \"https://api.telegram.org/bot{token}/getMe\"\n"
        ))
        .capture()
        .err_null()
        .run();
    if !done.ok() {
        return Err("network error".into());
    }
    let response = done.text();
    if TG_OK.is_match(&response) {
        return Ok(());
    }
    Err(TG_CODE
        .captures(&response)
        .and_then(|c| c.get(1))
        .map_or_else(|| "rejected".into(), |m| format!("HTTP {}", m.as_str())))
}

pub(super) fn valid_user_ids(users: &str) -> bool {
    let compact: String = users.chars().filter(|c| !c.is_ascii_whitespace()).collect();
    USER_IDS.is_match(&compact)
}

fn telegram(ctx: &Ctx) -> Step {
    need_hermes(ctx)?;
    let token = config_value(ctx, "TELEGRAM_BOT_TOKEN");
    let users = config_value(ctx, "TELEGRAM_ALLOWED_USERS");
    if token.is_empty() || token == "null" {
        ctx.warn(&format!(
            "G2: create a bot at https://t.me/BotFather (/newbot) and store its token with '{}'.",
            secret_hint("TELEGRAM_BOT_TOKEN")
        ));
        return Err(3);
    }
    if let Err(result) = telegram_get_me(ctx, &token) {
        ctx.warn(&format!("G2: Telegram getMe failed ({result}). Check the bot token or network, store it again with '{}', and retry; https://t.me/BotFather", secret_hint("TELEGRAM_BOT_TOKEN")));
        return Err(3);
    }
    drop(token);
    if users.is_empty() || users == "null" || !valid_user_ids(&users) {
        ctx.warn(&format!("G3: get your numeric ID at https://t.me/userinfobot and store it (comma-separated numbers only) with '{}'.", secret_hint("TELEGRAM_ALLOWED_USERS")));
        return Err(3);
    }
    // A gateway started before Telegram was configured must reload the new credentials.
    if lane::gateway_status(ctx) == 0 {
        if !ctx
            .cmd("hermes")
            .args(["gateway", "restart"])
            .quiet()
            .run()
            .ok()
        {
            ctx.warn("Gateway restart after Telegram setup failed; run hermes gateway restart.");
            return Err(3);
        }
        ctx.info("Gateway restarted to load the Telegram settings.");
    }
    Ok(())
}

// --- gateway ---------------------------------------------------------------------------

/// Architecture §6: unattended surfaces (cron, `-q` runs, webhooks) deny flagged actions.
pub(super) fn ensure_unattended_deny(ctx: &Ctx) -> Step {
    let mut blocked = false;
    for key in [
        "approvals.cron_mode",
        "approvals.single_query_mode",
        "approvals.unattended_mode",
    ] {
        let value = config_value(ctx, key);
        match value.as_str() {
            "deny" => {}
            "" | "null" => {
                if ctx
                    .cmd("hermes")
                    .args(["config", "set", key, "deny"])
                    .out_null()
                    .run()
                    .ok()
                {
                    ctx.info(&format!("Changed Hermes setting: {key}=deny."));
                } else {
                    ctx.warn(&format!("Could not set {key}=deny."));
                    blocked = true;
                }
            }
            other => {
                ctx.warn(&format!("{key} is '{other}'; unattended runs could approve flagged actions. Run 'hermes config set {key} deny' or keep it knowingly (verify reports FAIL)."));
                blocked = true;
            }
        }
    }
    if blocked { Err(3) } else { Ok(()) }
}

fn gateway(ctx: &Ctx) -> Step {
    need_hermes(ctx)?;
    if ctx.stage_status("telegram") != "done" {
        ctx.warn("Gateway waits for the telegram stage (G2/G3); starting it first would run without the bot.");
        return Err(3);
    }
    ensure_unattended_deny(ctx)?;
    if lane::gateway_status(ctx) != 0 || lane::gateway_autostart(ctx, "registered") != 0 {
        if lane::stop_unmanaged_gateway(ctx) != 0 {
            return Err(3);
        }
        let installed = lane::gateway_install(ctx);
        if installed != 0 {
            return Err(installed);
        }
    }
    if lane::gateway_autostart(ctx, "ensure") != 0 || lane::gateway_status(ctx) != 0 {
        return Err(3);
    }
    Ok(())
}

// --- wiki ------------------------------------------------------------------------------

/// `install_oaos_hook WIKI NAME`: an OAOS hook (`# OAOS:` marker) is upgraded; anyone
/// else's hook is preserved.
fn install_hook(ctx: &Ctx, wiki: &str, name: &str, body: &str) -> Step {
    let hooks = format!("{wiki}/.git/hooks");
    let hook = format!("{hooks}/{name}");
    ctx.mkdir_p(&hooks)?;
    let tmp = ctx.mktemp(&format!("{hook}.tmp"))?;
    ctx.write(&tmp, body)?;
    if ctx.exists(&hook) {
        if ctx.same(&tmp, &hook) {
            ctx.rm(&tmp);
            return Ok(());
        }
        let ours = ctx.read(&hook).is_some_and(|b| {
            String::from_utf8_lossy(&b)
                .lines()
                .any(|l| l.starts_with("# OAOS:"))
        });
        if !ours {
            ctx.rm(&tmp);
            ctx.warn(&format!("Wiki already has a different {name} hook; preserving it (OAOS {name} hook not installed)."));
            return Ok(());
        }
    }
    ctx.chmod(&tmp, 0o700)?;
    ctx.rename(&tmp, &hook)
}

fn install_wiki_hooks(ctx: &Ctx, wiki: &str) -> Step {
    install_hook(ctx, wiki, "pre-commit", text::PRE_COMMIT)?;
    install_hook(ctx, wiki, "post-commit", text::POST_COMMIT)
}

pub(super) fn git<'a>(ctx: &'a Ctx, dir: &str) -> super::ctx::Run<'a> {
    ctx.cmd("git").args(["-C", dir])
}

/// The remote whose URL is the relay (native or Git Bash spelling).
pub(super) fn relay_remote(
    ctx: &Ctx,
    wiki_native: &str,
    relay: &str,
    relay_native: &str,
) -> Option<String> {
    let names = git(ctx, wiki_native)
        .arg("remote")
        .capture()
        .err_null()
        .run()
        .out;
    names.lines().filter(|n| !n.is_empty()).find_map(|name| {
        let url = git(ctx, wiki_native)
            .args(["remote", "get-url", name])
            .capture()
            .err_null()
            .run()
            .text();
        (!url.is_empty() && (url == relay_native || url == relay)).then(|| name.to_owned())
    })
}

pub(super) fn is_bare(ctx: &Ctx, dir_native: &str) -> bool {
    git(ctx, dir_native)
        .args(["rev-parse", "--is-bare-repository"])
        .capture()
        .err_null()
        .run()
        .text()
        == "true"
}

fn ensure_wiki_relay(ctx: &Ctx, wiki: &str) -> Step {
    let wiki_native = ctx.native(wiki).map_err(|_| 3)?;
    let relay = path(ctx, "relay")?;
    let relay_native = ctx.native(&relay).map_err(|_| 3)?;
    if ctx.exists(&relay) {
        if !is_bare(ctx, &relay_native) {
            ctx.warn(&format!(
                "Wiki relay path {relay} exists but is not a bare git repository; preserving it."
            ));
            return Err(3);
        }
    } else {
        ctx.cmd("git")
            .args(["init", "-q", "--bare", "-b", "main", relay_native.as_str()])
            .run()
            .check()?;
        ctx.info(&format!(
            "Created the wiki relay (bare repository) at {relay}."
        ));
    }
    if !ctx.windows() {
        ctx.chmod(&relay, 0o700)?;
    }
    let remote = match relay_remote(ctx, &wiki_native, &relay, &relay_native) {
        Some(remote) => remote,
        None => {
            let has_origin = git(ctx, &wiki_native)
                .args(["remote", "get-url", "origin"])
                .quiet()
                .run()
                .ok();
            let remote = if has_origin {
                ctx.warn("Wiki origin already points elsewhere; the relay was added as remote 'oaos-relay'.");
                "oaos-relay".to_owned()
            } else {
                "origin".to_owned()
            };
            git(ctx, &wiki_native)
                .args(["remote", "add", remote.as_str(), relay_native.as_str()])
                .run()
                .check()?;
            remote
        }
    };
    let head = git(ctx, &wiki_native)
        .args(["symbolic-ref", "--short", "-q", "HEAD"])
        .capture()
        .run();
    if !head.ok() {
        ctx.warn("Wiki HEAD is detached; check out a branch, then rerun --stage wiki.");
        return Err(3);
    }
    let branch = head.text();
    if !git(ctx, &wiki_native)
        .args(["push", "-q", "-u", remote.as_str(), branch.as_str()])
        .err_null()
        .run()
        .ok()
    {
        ctx.warn(&format!("Pushing the wiki to its relay ({remote}) was rejected; reconcile {relay} with the wiki, then rerun --stage wiki."));
        return Err(3);
    }
    git(ctx, &relay_native)
        .args(["symbolic-ref", "HEAD", &format!("refs/heads/{branch}")])
        .run()
        .check()?;
    git(ctx, &wiki_native)
        .args(["config", "oaos.relayRemote", remote.as_str()])
        .run()
        .check()?;
    Ok(())
}

fn wiki(ctx: &Ctx) -> Step {
    let wiki = path(ctx, "wiki")?;
    if wiki.is_empty() {
        return Err(3);
    }
    let wiki_native = ctx.native(&wiki).map_err(|_| 3)?;
    if ctx.exists(&wiki) {
        if !ctx.is_dir(&format!("{wiki}/.git")) {
            ctx.warn("Wiki path already exists but is not a git repository; preserving it.");
            return Err(3);
        }
        if !git(ctx, &wiki_native)
            .args(["log", "-1", "--format=%h"])
            .quiet()
            .run()
            .ok()
        {
            ctx.warn("Existing wiki has no commit; preserving it.");
            return Err(3);
        }
        install_wiki_hooks(ctx, &wiki)?;
        return ensure_wiki_relay(ctx, &wiki);
    }
    ctx.mkdir_p(&dirname(&wiki))?;
    let relay = path(ctx, "relay")?;
    let relay_native = ctx.native(&relay).map_err(|_| 3)?;
    // A missing wiki whose relay still holds history is restored from the relay, not reseeded.
    if is_bare(ctx, &relay_native)
        && git(ctx, &relay_native)
            .args(["rev-parse", "-q", "--verify", "HEAD"])
            .quiet()
            .run()
            .ok()
    {
        ctx.cmd("git")
            .args(["clone", "-q", relay_native.as_str(), wiki_native.as_str()])
            .run()
            .check()?;
        ctx.info(&format!("Restored the wiki from its relay {relay}."));
        install_wiki_hooks(ctx, &wiki)?;
        return ensure_wiki_relay(ctx, &wiki);
    }
    ctx.cmd("git")
        .args(["init", "-q", "-b", "main", wiki_native.as_str()])
        .run()
        .check()?;
    install_wiki_hooks(ctx, &wiki)?;
    ctx.write(&format!("{wiki}/index.md"), text::WIKI_INDEX)?;
    ctx.write(&format!("{wiki}/README.md"), text::WIKI_README)?;
    ctx.write(&format!("{wiki}/.gitignore"), text::WIKI_GITIGNORE)?;
    git(ctx, &wiki_native)
        .args(["add", "index.md", "README.md", ".gitignore"])
        .run()
        .check()?;
    git(ctx, &wiki_native)
        .args([
            "-c",
            "user.name=OAOS Bootstrap",
            "-c",
            "user.email=bootstrap@localhost",
            "commit",
            "-qm",
            "wiki: seed personal index",
        ])
        .run()
        .check()?;
    ensure_wiki_relay(ctx, &wiki)
}

// --- harness ---------------------------------------------------------------------------

/// Host facts for MEMORY.md; the rest stays `{{...}}` for the seeding conversation.
fn memory_facts(ctx: &Ctx, home: &str) -> Result<String, i32> {
    let machine = ctx.cmd("uname").arg("-m").capture().run().text();
    let (os, service) = match ctx.lane() {
        Some(Lane::Linux) => (
            format!("Linux {machine}"),
            "a systemd user service (hermes-gateway) with lingering; watchdog: oaos-gateway-watchdog.timer",
        ),
        Some(Lane::Macos) => (
            format!("macOS {machine}"),
            "a launchd agent; watchdog: ai.openit.oaos.gateway-watchdog launchd agent",
        ),
        _ => (
            format!("Windows (Git Bash) {machine}"),
            "the Hermes ONLOGON scheduled task",
        ),
    };
    Ok(format!(
        "- Host runs {os}; HERMES_HOME is {home}; the wiki is a git repo at {}; backups go to {}.\n- The Telegram gateway runs as {service}.",
        path(ctx, "wiki")?,
        path(ctx, "backups")?
    ))
}

/// The awk filter of `do_harness`: the host line becomes the facts, the services line goes.
fn fill_memory(template: &str, facts: &str) -> String {
    let mut records: Vec<&str> = template.split('\n').collect();
    if records.last() == Some(&"") {
        records.pop();
    }
    let mut out = String::new();
    for record in records {
        if record.starts_with("- {{host / OS") {
            out.push_str(facts);
            out.push('\n');
        } else if record.starts_with("- {{services and ports") {
        } else {
            out.push_str(record);
            out.push('\n');
        }
    }
    out
}

fn harness(ctx: &Ctx) -> Step {
    let home = lane::hermes_home(ctx)?;
    if home.is_empty() || !home.starts_with('/') {
        ctx.warn("Hermes home could not be resolved; harness not written.");
        return Err(3);
    }
    // Profile and notes hold personal facts: owner-only like the files Hermes rewrites (600).
    private_dir(ctx, &format!("{home}/memories"))?;
    let facts = memory_facts(ctx, &home)?;
    // The official installer seeds SOUL.md with its stock identity; only that copy is replaced.
    let stock_soul = ctx
        .cmd("hermes")
        .arg("--version")
        .capture()
        .err_null()
        .run()
        .out
        .lines()
        .find_map(|l| l.strip_prefix("Install directory: ").map(str::to_owned))
        .filter(|d| !d.is_empty())
        .map(|d| format!("{d}/SOUL.md"));
    for name in ["SOUL", "USER", "MEMORY"] {
        let target = if name == "SOUL" {
            format!("{home}/SOUL.md")
        } else {
            format!("{home}/memories/{name}.md")
        };
        if ctx.exists(&target) {
            let stock = name == "SOUL"
                && stock_soul
                    .as_deref()
                    .is_some_and(|s| ctx.is_file(s) && ctx.same(&target, s));
            if !stock {
                continue;
            }
            ctx.info("SOUL.md is the Hermes stock seed; writing the OAOS template for the seeding conversation.");
        }
        let template_path = format!("{}/harness/templates/{name}.md", ctx.repo);
        let Some(template) = ctx.read(&template_path) else {
            eprintln!("cat: {template_path}: No such file or directory");
            return Err(1);
        };
        let template = String::from_utf8_lossy(&template);
        let mut body =
            String::from("<!-- Draft — refine through conversation. Do not store secrets. -->\n");
        if name == "MEMORY" {
            body.push_str(&fill_memory(&template, &facts));
        } else {
            body.push_str(&template);
        }
        ctx.write(&target, &body)?;
        if !ctx.windows() {
            ctx.chmod(&target, 0o600)?;
        }
    }
    ctx.info("Credential typing stays vault-only (upstream default). Owner opt-in: bash editions/personal/computer-use-policy.sh enable — see docs/computer-use-credential-typing.md.");
    Ok(())
}

// --- cron ------------------------------------------------------------------------------

/// `install_personal_cron_script CANDIDATE SCRIPT NAME [LEGACY]`
fn install_cron_script(
    ctx: &Ctx,
    candidate: &str,
    script: &str,
    name: &str,
    legacy: Option<&str>,
) -> i32 {
    let place = || -> i32 {
        if ctx.chmod(candidate, 0o700).is_err() || ctx.rename(candidate, script).is_err() {
            ctx.rm(candidate);
            return 1;
        }
        0
    };
    if ctx.exists(script) || ctx.is_link(script) {
        if ctx.same(candidate, script) {
            ctx.rm(candidate);
            return 0;
        }
        if legacy.is_some_and(|l| !ctx.is_link(script) && ctx.same(l, script)) {
            ctx.info(&format!(
                "Upgrading the {name} script (adds the wiki relay push)."
            ));
            return place();
        }
        ctx.rm(candidate);
        ctx.warn(&format!(
            "Existing script for {name} needs review; preserving it."
        ));
        return 3;
    }
    place()
}

/// The daily backup as earlier releases wrote it (archive only).
fn backup_script_base(ctx: &Ctx) -> Result<String, i32> {
    let hermes_home = lane::hermes_home(ctx).unwrap_or_default();
    let wiki = path(ctx, "wiki").unwrap_or_default();
    let python = lane::python(ctx).unwrap_or_default();
    let vars = ctx.bash_printf(
        "hermes_parent=%q\\nhermes_leaf=%q\\nwiki_parent=%q\\nwiki_leaf=%q\\npython=%q\\n",
        &[
            &dirname(&hermes_home),
            &basename(&hermes_home),
            &dirname(&wiki),
            &basename(&wiki),
            &python,
        ],
    )?;
    Ok(format!(
        "#!/usr/bin/env bash\nset -Eeuo pipefail\numask 077\n{vars}{}",
        text::BACKUP_BODY
    ))
}

fn backup_script(ctx: &Ctx) -> Result<String, i32> {
    let wiki = path(ctx, "wiki").unwrap_or_default();
    let relay = path(ctx, "relay").unwrap_or_default();
    let vars = ctx.bash_printf(
        "wiki_git=%q\\nrelay_git=%q\\n",
        &[
            &ctx.native(&wiki).unwrap_or_default(),
            &ctx.native(&relay).unwrap_or_default(),
        ],
    )?;
    Ok(format!(
        "{}# OAOS wiki relay push: keep the bare relay up to date with the wiki.\n{vars}{}",
        backup_script_base(ctx)?,
        text::BACKUP_RELAY
    ))
}

/// The watchdog carries the shared status parser; Bash prints its definition (`declare -f`)
/// so the script is the same one the Shell installer writes.
fn watchdog_script(ctx: &Ctx) -> Result<String, i32> {
    let hermes = ctx.which("hermes").unwrap_or_default();
    let vars = ctx.bash_printf("hermes=%q\\n", &[&hermes])?;
    let parser = ctx
        .cmd("bash")
        .args([
            "-c",
            ". \"$0\" && declare -f platform_gateway_status_text_running",
            &format!("{}/bootstrap/lib/platform.sh", ctx.repo),
        ])
        .stdin_null()
        .capture()
        .run()
        .check()?
        .out;
    Ok(format!(
        "#!/usr/bin/env bash\n# OAOS gateway watchdog, run by an OS timer (not Hermes cron, which lives in the gateway).\nset -Eeuo pipefail\n{vars}{parser}{}",
        text::WATCHDOG_BODY
    ))
}

fn cron_jobs(ctx: &Ctx) -> Result<String, i32> {
    let done = ctx
        .cmd("hermes")
        .args(["cron", "list", "--all"])
        .capture()
        .err_null()
        .run();
    if done.ok() { Ok(done.text()) } else { Err(3) }
}

fn cron(ctx: &Ctx) -> Step {
    need_hermes(ctx)?;
    let scripts = path(ctx, "scripts")?;
    let bin = path(ctx, "bin")?;
    ctx.mkdir_p(&scripts)?;
    private_dir(ctx, &bin)?;
    private_dir(ctx, &path(ctx, "backups")?)?;
    let jobs = cron_jobs(ctx)?;
    // Daily backup: a no-agent Hermes cron script that also pushes the wiki relay.
    let script = format!("{scripts}/oaos-daily-backup.sh");
    let script_tmp = ctx.mktemp(&format!("{script}.tmp"))?;
    let legacy_tmp = ctx.mktemp(&format!("{script}.legacy"))?;
    let written = backup_script(ctx)
        .and_then(|t| ctx.write(&script_tmp, &t))
        .and_then(|()| backup_script_base(ctx))
        .and_then(|t| ctx.write(&legacy_tmp, &t));
    if written.is_err() {
        ctx.rm(&script_tmp);
        ctx.rm(&legacy_tmp);
        return Err(1);
    }
    let installed = install_cron_script(
        ctx,
        &script_tmp,
        &script,
        "oaos-daily-backup",
        Some(&legacy_tmp),
    );
    ctx.rm(&legacy_tmp);
    if !jobs.contains("oaos-daily-backup") {
        if installed != 0 {
            return Err(installed);
        }
        ctx.cmd("hermes")
            .args([
                "cron",
                "create",
                "--name",
                "oaos-daily-backup",
                "--script",
                &basename(&script),
                "--no-agent",
                "--deliver",
                "local",
                "0 3 * * *",
            ])
            .out_null()
            .run()
            .check()?;
    } else if installed != 0 {
        ctx.warn("The existing oaos-daily-backup script was changed by the owner; it may not push the wiki relay (verify checks the relay).");
    }
    // Gateway watchdog: an OS timer, because Hermes cron cannot fire while the gateway is down.
    let script = format!("{bin}/oaos-gateway-watchdog.sh");
    let script_tmp = ctx.mktemp(&format!("{script}.tmp"))?;
    if watchdog_script(ctx)
        .and_then(|t| ctx.write(&script_tmp, &t))
        .is_err()
    {
        ctx.rm(&script_tmp);
        return Err(1);
    }
    let installed = install_cron_script(ctx, &script_tmp, &script, "oaos-gateway-watchdog", None);
    if installed != 0 {
        return Err(installed);
    }
    let registered = lane::watchdog_install(ctx, &script);
    if registered != 0 {
        return Err(registered);
    }
    if jobs.contains("oaos-gateway-watchdog") {
        ctx.warn("A legacy Hermes cron job oaos-gateway-watchdog exists; remove it (hermes cron list, then hermes cron remove <id>). The OS timer replaces it.");
    }
    if !cron_jobs(ctx)?.contains("oaos-daily-backup") {
        return Err(3);
    }
    match lane::watchdog_check(ctx) {
        0 | 4 => Ok(()),
        _ => Err(3),
    }
}

// --- Hermes .env values (bootstrap/lib/secret.sh) ----------------------------------------

static ENV_LINE: LazyLock<Regex> = LazyLock::new(|| {
    re(r"^[ \t\n\x0b\x0c\r]*(export[ \t\n\x0b\x0c\r]+)?([A-Za-z_][A-Za-z0-9_]*)[ \t\n\x0b\x0c\r]*=")
});

pub(super) fn env_file(ctx: &Ctx) -> Option<String> {
    lane::hermes_home(ctx)
        .ok()
        .filter(|h| !h.is_empty())
        .map(|h| format!("{h}/.env"))
}

/// `oaos_env_get KEY` (Hermes' rules, `oaos env get`).
pub(super) fn env_get(ctx: &Ctx, key: &str) -> Option<String> {
    if !oaos_env::is_env_key(key) {
        return None;
    }
    let file = env_file(ctx)?;
    if !ctx.is_file(&file) {
        return None;
    }
    oaos_env::read_env(&ctx.fsp(&file))
        .remove(key)
        .filter(|v| !v.is_empty())
}

/// `oaos_secret_set KEY` with the value given (the stdin path; messages suppressed as the
/// callers do with `2>/dev/null`). 0 stored, 1 invalid, 3 protection blocked.
pub(super) fn secret_set(ctx: &Ctx, key: &str, value: &str) -> i32 {
    if !oaos_env::is_env_key(key)
        || value.is_empty()
        || value.contains(['\n', '\r'])
        || value.contains("${")
    {
        return 1;
    }
    let needs_quotes = value
        .chars()
        .any(|c| matches!(c, ' ' | '\t' | '\x0b' | '\x0c' | '#' | '"' | '\''));
    let quoted = if needs_quotes {
        format!("\"{}\"", value.replace('\\', "\\\\").replace('"', "\\\""))
    } else {
        value.to_owned()
    };
    let Some(file) = env_file(ctx) else {
        return 3;
    };
    let dir = ctx.fsp(&dirname(&file));
    let mut builder = std::fs::DirBuilder::new();
    builder.recursive(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::DirBuilderExt as _;
        builder.mode(0o700);
    }
    if builder.create(&dir).is_err() {
        return 1;
    }
    let mut content = String::new();
    let mut found = false;
    if let Some(raw) = ctx.read(&file) {
        let text = String::from_utf8_lossy(&raw);
        let mut lines: Vec<&str> = text.split('\n').collect();
        if lines.last() == Some(&"") {
            lines.pop();
        }
        for line in lines {
            let defines = ENV_LINE
                .captures(line)
                .is_some_and(|c| c.get(2).is_some_and(|k| k.as_str() == key));
            if defines {
                if found {
                    continue;
                }
                content.push_str(&format!("{key}={quoted}\n"));
                found = true;
            } else {
                content.push_str(line);
                content.push('\n');
            }
        }
    }
    if !found {
        content.push_str(&format!("{key}={quoted}\n"));
    }
    if lane::atomic_write(ctx, &file, &content) != 0 {
        return 3;
    }
    if ctx.dry_run.get() {
        return 0;
    }
    if lane::secret_check(ctx, &file) != 0 {
        return 3;
    }
    0
}

/// `oaos_gate_value KEY`: the .env first, else the process variable (then stored).
pub(super) fn gate_value(ctx: &Ctx, key: &str) -> Option<String> {
    if let Some(value) = env_get(ctx, key) {
        return Some(value);
    }
    let value = ctx.var(key)?;
    if !ctx.dry_run.get() && secret_set(ctx, key, &value) != 0 {
        return None;
    }
    Some(value)
}

/// `oaos_secret_value KEY`: the .env only; a process variable is refused with a warning.
pub(super) fn secret_value(ctx: &Ctx, key: &str) -> Option<String> {
    if ctx.var(key).is_some() {
        ctx.warn(&format!("{key} in the process environment is ignored; store it with: bash bootstrap/bin/oaos-secret-set {key}"));
    }
    env_get(ctx, key)
}

/// `oaos_env_put KEY VALUE` (non-secret values).
pub(super) fn env_put(ctx: &Ctx, key: &str, value: &str) -> i32 {
    if ctx.dry_run.get() || env_get(ctx, key).as_deref() == Some(value) {
        return 0;
    }
    secret_set(ctx, key, value)
}

// --- mail (G5, optional) -----------------------------------------------------------------

pub(super) static MAIL_ADDRESS: LazyLock<Regex> =
    LazyLock::new(|| re(r"^[A-Za-z0-9._+-]+@[A-Za-z0-9.-]+\.[A-Za-z]{2,}$"));
pub(super) static MAIL_HOST: LazyLock<Regex> =
    LazyLock::new(|| re(r"^[A-Za-z0-9]([A-Za-z0-9.-]*[A-Za-z0-9])?$"));
pub(super) static APP_PASSWORD: LazyLock<Regex> = LazyLock::new(|| re(r"^[A-Za-z0-9_-]+$"));
static COMMAND_PATH: LazyLock<Regex> = LazyLock::new(|| re(r"^[A-Za-z0-9._/@+-]+$"));
static HIMALAYA_1X: LazyLock<Regex> = LazyLock::new(|| re(r"\sv?1\."));

pub(super) fn default_host(kind: &str, address: &str) -> Option<String> {
    let domain = address.rsplit('@').next().unwrap_or("").to_lowercase();
    matches!(domain.as_str(), "gmail.com" | "googlemail.com").then(|| format!("{kind}.gmail.com"))
}

/// `oaos_mail_login imap|smtp ADDRESS HOST KEY`: Ok/Err carry the short reason.
pub(super) fn mail_login(
    ctx: &Ctx,
    kind: &str,
    address: &str,
    host: &str,
    key: &str,
) -> Result<(), String> {
    let password = env_get(ctx, key).ok_or_else(|| format!("{key} absent"))?;
    let (mut port, mut plain) = (None, false);
    if ctx.var_is("OAOS_TEST_MODE", "1") {
        port = ctx.var(if kind == "imap" {
            "OAOS_TEST_MAIL_IMAP_PORT"
        } else {
            "OAOS_TEST_MAIL_SMTP_PORT"
        });
        plain = port.is_some();
    }
    let port = port.unwrap_or_else(|| if kind == "imap" { "993" } else { "587" }.into());
    let failed = || "connection failed".to_owned();
    let port: u16 = port.parse().map_err(|_| failed())?;
    let timeout: u64 = ctx
        .var("OAOS_MAIL_TIMEOUT")
        .unwrap_or_else(|| "15".into())
        .parse()
        .map_err(|_| failed())?;
    let timeout = Duration::from_secs(timeout);
    let outcome = if kind == "imap" {
        probe::imap(address, &password, host, port, plain, timeout)
    } else {
        probe::smtp(address, &password, host, port, plain, timeout)
    };
    drop(password);
    let phrase = match outcome {
        probe::Outcome::Network => failed(),
        ref other => other.phrase(),
    };
    if outcome.exit_code() == 0 {
        Ok(())
    } else {
        Err(phrase)
    }
}

fn mail_password_command(ctx: &Ctx) -> Result<String, i32> {
    let env = env_file(ctx).unwrap_or_default();
    let vars = ctx.bash_printf(
        "env_file=%q\\nkey=OAOS_PERSONAL_MAIL_APP_PASSWORD\\n",
        &[&env],
    )?;
    Ok(format!(
        "#!/usr/bin/env bash\n# OAOS Personal G5 password command for Himalaya (auth.cmd); managed by editions/personal/install.sh.\n# Prints the app password from the Hermes .env. Owner-only; never run it where output is logged.\nset -euo pipefail\n{vars}sed -n \"s/^${{key}}=//p\" \"$env_file\" | tail -n 1\n"
    ))
}

fn himalaya_config(address: &str, imap: &str, smtp: &str, command: &str) -> String {
    format!(
        "{} (the app password comes from the password command, never this file).\n\
         [accounts.oaos-personal]\ndefault = true\nemail = \"{address}\"\n\
         backend.type = \"imap\"\nbackend.host = \"{imap}\"\nbackend.port = 993\nbackend.encryption.type = \"tls\"\n\
         backend.login = \"{address}\"\nbackend.auth.type = \"password\"\nbackend.auth.cmd = \"{command}\"\n\
         message.send.backend.type = \"smtp\"\nmessage.send.backend.host = \"{smtp}\"\nmessage.send.backend.port = 587\n\
         message.send.backend.encryption.type = \"start-tls\"\nmessage.send.backend.login = \"{address}\"\n\
         message.send.backend.auth.type = \"password\"\nmessage.send.backend.auth.cmd = \"{command}\"\n",
        text::HIMALAYA_MARKER
    )
}

/// `install_managed_file`: 0 written or unchanged, 4 preserved (not ours), 1 error.
fn install_managed_file(ctx: &Ctx, candidate: &str, target: &str, marker: &str, mode: u32) -> i32 {
    if ctx.exists(target) || ctx.is_link(target) {
        if ctx.same(candidate, target) {
            ctx.rm(candidate);
            return 0;
        }
        let head: String = ctx
            .read(target)
            .map(|b| {
                String::from_utf8_lossy(&b)
                    .split_inclusive('\n')
                    .take(2)
                    .collect()
            })
            .unwrap_or_default();
        if !head.contains(marker) {
            ctx.rm(candidate);
            return 4;
        }
    }
    if !ctx.windows() && ctx.chmod(candidate, mode).is_err() {
        ctx.rm(candidate);
        return 1;
    }
    if ctx.rename(candidate, target).is_err() {
        ctx.rm(candidate);
        return 1;
    }
    0
}

/// Writes a generated file through a temporary next to TARGET.
fn stage_file(ctx: &Ctx, target: &str, body: Result<String, i32>) -> Result<String, i32> {
    let tmp = ctx.mktemp(&format!("{target}.tmp"))?;
    match body.and_then(|b| ctx.write(&tmp, &b)) {
        Ok(()) => Ok(tmp),
        Err(_) => {
            ctx.rm(&tmp);
            Err(1)
        }
    }
}

fn mail(ctx: &Ctx) -> i32 {
    match mail_steps(ctx) {
        Ok(code) => code,
        Err(code) => code,
    }
}

fn mail_steps(ctx: &Ctx) -> Result<i32, i32> {
    let hint = secret_hint;
    let Some(address) = gate_value(ctx, "OAOS_PERSONAL_MAIL_ADDRESS") else {
        ctx.info(&format!("G5 mail is optional and not selected. To add it, store the mailbox address with '{}' and rerun --stage mail.", hint("OAOS_PERSONAL_MAIL_ADDRESS")));
        return Ok(4);
    };
    if !MAIL_ADDRESS.is_match(&address) {
        ctx.warn(&format!("G5: use a plain address (letters, digits, dot, underscore, plus, hyphen); store it again with '{}'.", hint("OAOS_PERSONAL_MAIL_ADDRESS")));
        return Ok(3);
    }
    let imap = gate_value(ctx, "OAOS_PERSONAL_MAIL_IMAP_HOST")
        .or_else(|| default_host("imap", &address))
        .unwrap_or_default();
    let smtp = gate_value(ctx, "OAOS_PERSONAL_MAIL_SMTP_HOST")
        .or_else(|| default_host("smtp", &address))
        .unwrap_or_default();
    if imap.is_empty() || smtp.is_empty() {
        ctx.warn(&format!("G5: for a non-Gmail mailbox store the provider's hosts with '{}' and '{}' (Gmail defaults to imap.gmail.com / smtp.gmail.com).", hint("OAOS_PERSONAL_MAIL_IMAP_HOST"), hint("OAOS_PERSONAL_MAIL_SMTP_HOST")));
        return Ok(3);
    }
    if !(MAIL_HOST.is_match(&imap) && MAIL_HOST.is_match(&smtp)) {
        ctx.warn("G5: invalid IMAP or SMTP host name.");
        return Ok(3);
    }
    if env_put(ctx, "OAOS_PERSONAL_MAIL_IMAP_HOST", &imap) != 0
        || env_put(ctx, "OAOS_PERSONAL_MAIL_SMTP_HOST", &smtp) != 0
    {
        return Ok(1);
    }
    let key = "OAOS_PERSONAL_MAIL_APP_PASSWORD";
    let Some(password) = secret_value(ctx, key) else {
        ctx.warn(&format!("G5: turn on 2-Step Verification for the mailbox, create an app password at https://myaccount.google.com/apppasswords (it lets the agent read and send this mailbox without your Google password), and store it without spaces with '{}'.", hint(key)));
        return Ok(3);
    };
    let well_formed = APP_PASSWORD.is_match(&password);
    drop(password);
    if !well_formed {
        ctx.warn(&format!(
            "G5: the app password must be one word without spaces; store it again with '{}'.",
            hint(key)
        ));
        return Ok(3);
    }
    if let Err(result) = mail_login(ctx, "imap", &address, &imap, key) {
        ctx.warn(&format!("G5: IMAP login to {imap} failed ({result}). Check the address, IMAP access and the app password (https://myaccount.google.com/apppasswords), store it again with '{}', and rerun --stage mail.", hint(key)));
        return Ok(3);
    }
    if let Err(result) = mail_login(ctx, "smtp", &address, &smtp, key) {
        ctx.warn(&format!("G5: SMTP login to {smtp}:587 failed ({result}). Check the SMTP host and the app password, then rerun --stage mail."));
        return Ok(3);
    }
    ctx.info("G5: IMAP and SMTP logins succeeded.");
    let rerun = "rerun 'bash editions/personal/install.sh --stage mail --recheck'";
    let config = match path(ctx, "himalaya") {
        Ok(config) => config,
        Err(4) => {
            ctx.warn("G5 MANUAL: on Windows configure Himalaya yourself (https://pimalaya.org/himalaya/) with a password command that reads OAOS_PERSONAL_MAIL_APP_PASSWORD from the Hermes .env, never a plain-text password; then confirm with 'bash bootstrap/verify/personal-verify.sh --confirm mail'.");
            return Ok(0);
        }
        Err(_) => return Ok(1),
    };
    if !ctx.have("himalaya") {
        ctx.warn(&format!("G5 MANUAL: install Himalaya 1.x from https://pimalaya.org/himalaya/ (verify the release before installing), then {rerun}."));
        return Ok(0);
    }
    let version = ctx
        .cmd("himalaya")
        .arg("--version")
        .capture()
        .err_null()
        .run()
        .text();
    if !HIMALAYA_1X.is_match(&version) {
        ctx.warn(&format!("G5 MANUAL: OAOS configures Himalaya 1.x only; install a verified 1.x release from https://pimalaya.org/himalaya/ and {rerun}, or configure this version yourself."));
        return Ok(0);
    }
    let command = format!("{}/oaos-mail-password", path(ctx, "bin")?);
    if !COMMAND_PATH.is_match(&command) {
        ctx.warn(&format!("G5 MANUAL: the password command path {command} needs quoting; configure Himalaya yourself with that command."));
        return Ok(0);
    }
    private_dir(ctx, &path(ctx, "bin")?)?;
    let tmp = match stage_file(ctx, &command, mail_password_command(ctx)) {
        Ok(tmp) => tmp,
        Err(_) => return Ok(1),
    };
    match install_managed_file(ctx, &tmp, &command, text::PASSWORD_MARKER, 0o700) {
        0 => {}
        4 => ctx.warn(&format!(
            "G5: {command} was changed by the owner; preserving it."
        )),
        _ => return Ok(1),
    }
    private_dir(ctx, &dirname(&config))?;
    let tmp = match stage_file(
        ctx,
        &config,
        Ok(himalaya_config(&address, &imap, &smtp, &command)),
    ) {
        Ok(tmp) => tmp,
        Err(_) => return Ok(1),
    };
    match install_managed_file(ctx, &tmp, &config, text::HIMALAYA_MARKER, 0o600) {
        0 => {}
        4 => {
            ctx.warn(&format!("G5 MANUAL: {config} is your own Himalaya config and was preserved. Add an account for {address} whose auth.cmd is {command}, then confirm with 'bash bootstrap/verify/personal-verify.sh --confirm mail'."));
            return Ok(0);
        }
        _ => return Ok(1),
    }
    if !himalaya_account_check(ctx, &config) {
        ctx.warn("G5: Himalaya could not read the mailbox with the generated account oaos-personal; review the config, then rerun --stage mail.");
        return Ok(3);
    }
    ctx.info("G5: Himalaya account oaos-personal reads the mailbox.");
    Ok(0)
}

/// `oaos_himalaya_account_check CONFIG oaos-personal`: envelope list within 30 s, output
/// discarded (it would show mail subjects).
pub(super) fn himalaya_account_check(ctx: &Ctx, config: &str) -> bool {
    let Some(bin) = ctx.which("himalaya") else {
        return false;
    };
    let Ok(native) = ctx.native(config) else {
        return false;
    };
    ctx.cmd(&bin)
        .args([
            "--config",
            native.as_str(),
            "envelope",
            "list",
            "--account",
            "oaos-personal",
        ])
        .quiet()
        .timeout(Duration::from_secs(30))
        .run()
        .ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn memory_template_filter() {
        let template = "# MEMORY\n- {{host / OS / x}}.\n- {{services and ports — y}}.\n- keep\n";
        assert_eq!(
            fill_memory(template, "- a\n- b"),
            "# MEMORY\n- a\n- b\n- keep\n"
        );
        assert_eq!(fill_memory("no newline", "f"), "no newline\n");
    }

    #[test]
    fn gate_formats() {
        assert!(valid_user_ids("12345, 67890"));
        assert!(!valid_user_ids("@someone"));
        assert!(!valid_user_ids(""));
        assert_eq!(
            default_host("imap", "Me@GMail.com").as_deref(),
            Some("imap.gmail.com")
        );
        assert_eq!(default_host("smtp", "me@example.com"), None);
        assert!(MAIL_ADDRESS.is_match("me@example.com"));
        assert!(!MAIL_ADDRESS.is_match("me example@x.com"));
        assert!(MAIL_HOST.is_match("127.0.0.1") && !MAIL_HOST.is_match("-x"));
        assert!(
            HIMALAYA_1X.is_match("himalaya v1.1.0 +imap") && !HIMALAYA_1X.is_match("himalaya v0.9")
        );
    }

    #[test]
    fn env_line_detection() {
        let defines = |l: &str| {
            ENV_LINE
                .captures(l)
                .and_then(|c| c.get(2))
                .map(|m| m.as_str().to_owned())
        };
        assert_eq!(defines("export KEY=1").as_deref(), Some("KEY"));
        assert_eq!(defines("  KEY = 2").as_deref(), Some("KEY"));
        assert_eq!(defines("# KEY=3"), None);
    }

    #[test]
    fn himalaya_config_has_no_password_and_both_commands() {
        let text = himalaya_config(
            "me@example.com",
            "i.example",
            "s.example",
            "/h/.oaos/bin/oaos-mail-password",
        );
        assert!(text.starts_with(text::HIMALAYA_MARKER));
        assert!(text.contains("\nbackend.auth.cmd = \"/h/.oaos/bin/oaos-mail-password\"\n"));
        assert!(
            text.contains(
                "\nmessage.send.backend.auth.cmd = \"/h/.oaos/bin/oaos-mail-password\"\n"
            )
        );
    }
}
