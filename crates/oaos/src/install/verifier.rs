//! `oaos verify personal` and `oaos verify project` (docs/spec/oaos-cli.md §20): the checks of
//! `bootstrap/verify/personal-verify.sh` (21 rows; Linux, macOS, Windows Git Bash) and
//! `bootstrap/verify/project-verify.sh` (Linux) in Rust. Same options, row names, statuses,
//! evidence text and order, the same table/JSON (`crate::verify`) and exit codes (0 PASS/SKIP,
//! 2 MANUAL, 1 FAIL, 3 BLOCKED), and the same external commands with the same arguments.
//! The Shell verifiers delegate here when a verified binary supports the command; the
//! installers' verify stage calls these functions directly.
//!
//! Secrets are never printed: doctor and backup output is read only for its verdict lines,
//! tokens reach curl through a config on standard input, mail passwords go to `probe`.

use std::sync::LazyLock;

use regex::Regex;

use super::ctx::{Ctx, Lane, STAGES};
use super::{lane, stages};
use crate::{secrets, verify};

pub(super) fn re(pattern: &str) -> Regex {
    Regex::new(pattern).expect("built-in pattern is valid")
}

pub const PERSONAL_USAGE: &str = "Usage: bash bootstrap/verify/personal-verify.sh [--json] [--offline] [--confirm item[,item...]] [--help]

--offline  skip checks that need the network (model request, Telegram getMe, mail logins) as SKIP.
--confirm  record human evidence for MANUAL checks you have just observed:
           reboot (gateway answered after a safe reboot or logout/login),
           chat (allowed account got a reply), allowlist (other account got none),
           mail (Himalaya, configured by you, read the optional G5 mailbox).
Exit: 0 = every check PASS (SKIP allowed); 2 = no FAIL but MANUAL checks pending;
      1 = one or more FAIL; 3 = the verifier could not run on this platform.
";

const PERSONAL_ITEMS: [&str; 4] = ["reboot", "chat", "allowlist", "mail"];

// --- Options and rows ------------------------------------------------------------------------

/// `--json`, `--offline` and the items confirmed with `--confirm`.
pub(super) struct Opts {
    pub json: bool,
    pub offline: bool,
    confirmed: Vec<String>,
}

impl Opts {
    pub fn confirmed(&self, item: &str) -> bool {
        self.confirmed.iter().any(|c| c == item)
    }
}

/// The option loop of both verifiers: Err(exit code) after printing usage or the error.
pub(super) fn parse_opts(args: &[String], items: &[&str], usage: &str) -> Result<Opts, i32> {
    let mut opts = Opts {
        json: false,
        offline: false,
        confirmed: Vec::new(),
    };
    let mut iter = args.iter();
    while let Some(arg) = iter.next() {
        match arg.as_str() {
            "--json" => opts.json = true,
            "--offline" => opts.offline = true,
            "--confirm" => {
                let Some(value) = iter.next() else {
                    eprint!("{usage}");
                    return Err(1);
                };
                if !value.split(',').all(|item| items.contains(&item)) {
                    eprintln!("Unknown --confirm item: {value}");
                    return Err(1);
                }
                opts.confirmed.extend(value.split(',').map(str::to_owned));
            }
            "--help" | "-h" => {
                print!("{usage}");
                return Err(0);
            }
            other => {
                eprintln!("Unknown option: {other}");
                return Err(1);
            }
        }
    }
    Ok(opts)
}

/// The recorded rows (`record` / `manual_or_confirmed` of `bootstrap/lib/verify-report.sh`).
#[derive(Default)]
pub(super) struct Rows {
    text: String,
}

impl Rows {
    pub fn record(&mut self, check: &str, status: &str, evidence: &str) {
        // Rows are tab-separated, one per line: evidence never carries a tab or a newline.
        let evidence = evidence.replace(['\t', '\n'], " ");
        self.text
            .push_str(&format!("{check}\t{status}\t{evidence}\n"));
    }

    pub fn pass(&mut self, check: &str, evidence: &str) {
        self.record(check, "PASS", evidence);
    }
    pub fn fail(&mut self, check: &str, evidence: &str) {
        self.record(check, "FAIL", evidence);
    }
    pub fn skip(&mut self, check: &str, evidence: &str) {
        self.record(check, "SKIP", evidence);
    }
    pub fn manual(&mut self, check: &str, evidence: &str) {
        self.record(check, "MANUAL", evidence);
    }

    /// `manual_or_confirmed LABEL ITEM CONFIRMED_EVIDENCE MANUAL_EVIDENCE`
    pub fn manual_or_confirmed(
        &mut self,
        opts: &Opts,
        label: &str,
        item: &str,
        confirmed: &str,
        manual: &str,
    ) {
        if opts.confirmed(item) {
            self.pass(label, &format!("Owner confirmed: {confirmed}"));
        } else {
            self.manual(label, manual);
        }
    }

    /// `verify_report JSON`: the table or JSON on stdout; exit 0, 2 or 1 (C-83..C-85).
    pub fn report(&self, json: bool) -> i32 {
        use std::io::Write as _;
        let rows = match verify::parse(&self.text) {
            Ok(rows) => rows,
            Err(why) => {
                eprintln!("oaos: verify report: {why}");
                return 3;
            }
        };
        let out = if json {
            verify::json(&rows)
        } else {
            verify::table(&rows)
        };
        let mut stdout = std::io::stdout().lock();
        if stdout
            .write_all(out.as_bytes())
            .and_then(|()| stdout.flush())
            .is_err()
        {
            return 1;
        }
        verify::exit_code(&rows)
    }
}

// --- Entry points ----------------------------------------------------------------------------

/// `oaos verify personal ARGS...` (a fresh run context).
pub fn verify_personal(args: &[String]) -> i32 {
    let ctx = Ctx::for_edition(
        super::repo_root("personal").unwrap_or_default(),
        "personal",
        &STAGES,
    );
    ctx.dry_run.set(ctx.var_is("OAOS_DRY_RUN", "1"));
    personal(&ctx, args)
}

/// What the Shell verifier does before its first check: options, `os_detect`, Hermes on PATH.
/// Err is the exit code.
pub(super) fn start(ctx: &Ctx, args: &[String], items: &[&str], usage: &str) -> Result<Opts, i32> {
    let opts = parse_opts(args, items, usage)?;
    match lane::detect(ctx) {
        Ok(lane) => ctx.set_lane(lane),
        Err(why) => {
            eprintln!("{why}");
            return Err(3);
        }
    }
    Ok(opts)
}

/// `platform_hermes_home` once the lane is known (`hermes_home=$(...)` ends the run on error).
pub(super) fn hermes_home(ctx: &Ctx) -> Result<String, i32> {
    lane::hermes_home(ctx)
}

/// The Personal verifier on an existing run context (the installer's verify stage).
pub fn personal(ctx: &Ctx, args: &[String]) -> i32 {
    let opts = match start(ctx, args, &PERSONAL_ITEMS, PERSONAL_USAGE) {
        Ok(opts) => opts,
        Err(code) => return code,
    };
    ctx.normalize_home();
    match personal_checks(ctx, &opts) {
        Ok(rows) => rows.report(opts.json),
        Err(code) => code,
    }
}

// --- Checks shared by Personal and Project -------------------------------------------------

static ANSI: LazyLock<Regex> = LazyLock::new(|| re("\x1b\\[[0-9;]*[A-Za-z]"));
static DOCTOR_SUMMARY: LazyLock<Regex> =
    LazyLock::new(|| re(r"All checks passed|issue\(s\) to address"));

/// `hermes doctor` judged by its summary block; the output itself is never printed.
pub(super) fn hermes_health(ctx: &Ctx, rows: &mut Rows, have_hermes: bool) {
    const CHECK: &str = "Hermes health";
    if !have_hermes {
        rows.fail(CHECK, "Hermes is unavailable");
        return;
    }
    let done = ctx.cmd("hermes").arg("doctor").capture_all().run();
    let clean = ANSI.replace_all(&done.out, "");
    if done.ok() {
        rows.pass(CHECK, "doctor reported no issues");
    } else if !DOCTOR_SUMMARY.is_match(&clean) {
        rows.fail(CHECK, "doctor exited with an error and no summary block");
    } else if clean.contains('✗') {
        rows.fail(CHECK, "doctor summary contains a failed check (✗)");
    } else {
        rows.pass(
            CHECK,
            "doctor reported advisory findings only (summary present; no ✗ checks)",
        );
    }
}

/// A real model request (`platform_chat_probe`), skipped offline.
pub(super) fn model_responds(ctx: &Ctx, rows: &mut Rows, opts: &Opts, have_hermes: bool) {
    const CHECK: &str = "Model responds";
    if opts.offline {
        rows.skip(CHECK, "Offline mode: model request not sent");
    } else if have_hermes && lane::chat_probe(ctx) {
        rows.pass(CHECK, "Model reply contained OK");
    } else {
        rows.fail(CHECK, "Model request failed or reply did not contain OK");
    }
}

/// `hermes config get --raw KEY 2>/dev/null || true`
fn config_value(ctx: &Ctx, key: &str) -> String {
    stages::config_value(ctx, key)
}

/// Telegram getMe with the configured token (never in argv or output) and the allowlist.
pub(super) fn telegram(
    ctx: &Ctx,
    rows: &mut Rows,
    opts: &Opts,
    have_hermes: bool,
    allowlist_check: &str,
) {
    const TOKEN: &str = "Telegram token";
    if opts.offline {
        rows.skip(TOKEN, "Offline mode: getMe not sent");
    } else if !have_hermes {
        rows.fail(TOKEN, "Hermes is unavailable");
    } else {
        let token = config_value(ctx, "TELEGRAM_BOT_TOKEN");
        if token.is_empty() || token == "null" {
            rows.fail(TOKEN, "TELEGRAM_BOT_TOKEN is not set");
        } else {
            match stages::telegram_get_me(ctx, &token) {
                Ok(()) => rows.pass(TOKEN, "getMe accepted the bot token"),
                Err(result) => rows.fail(TOKEN, &format!("getMe failed ({result})")),
            }
        }
        drop(token);
    }
    let users = if have_hermes {
        config_value(ctx, "TELEGRAM_ALLOWED_USERS")
    } else {
        String::new()
    };
    if !users.is_empty() && users != "null" && stages::valid_user_ids(&users) {
        rows.pass(
            allowlist_check,
            "TELEGRAM_ALLOWED_USERS holds numeric IDs only",
        );
    } else {
        rows.fail(
            allowlist_check,
            "TELEGRAM_ALLOWED_USERS is missing or not a numeric ID list",
        );
    }
}

static HARNESS_FALLBACK: LazyLock<Regex> =
    LazyLock::new(|| re(r"(sk-|ghp_)[A-Za-z0-9_-]+|[0-9]{8,10}:[A-Za-z0-9_-]{35,}"));

/// `cat FILES` (readable ones; `cat` reports the others on stderr and goes on).
fn cat(ctx: &Ctx, files: &[String]) -> String {
    let mut text = Vec::new();
    for file in files {
        match ctx.read(file) {
            Some(bytes) => text.extend(bytes),
            None => eprintln!("cat: {file}: Permission denied"),
        }
    }
    String::from_utf8_lossy(&text).into_owned()
}

/// The SOUL, USER and MEMORY files of the Hermes home.
pub(super) fn harness_files(hermes_home: &str) -> Vec<String> {
    vec![
        format!("{hermes_home}/SOUL.md"),
        format!("{hermes_home}/memories/USER.md"),
        format!("{hermes_home}/memories/MEMORY.md"),
    ]
}

/// The harness row up to the secret scan: Some(row) when it already failed, else None.
/// `oaos scan-secrets` on the files; when it cannot read one, the Shell's narrow
/// `grep -Ec` over `cat` of the files.
pub(super) fn harness_failed(ctx: &Ctx, files: &[String]) -> Option<&'static str> {
    if files.iter().any(|f| !ctx.is_file(f)) {
        return Some("SOUL, USER, or MEMORY file absent");
    }
    if files.iter().any(|f| !ctx.readable(f)) {
        return Some("SOUL, USER, or MEMORY file is unreadable; secret scan not run");
    }
    let paths: Vec<String> = files.iter().map(|f| fs_string(ctx, f)).collect();
    let report = secrets::scan(&paths, &secrets::ScanOpts::default());
    let hits = if report.unreadable.is_empty() {
        report.matches
    } else {
        cat(ctx, files)
            .lines()
            .filter(|l| HARNESS_FALLBACK.is_match(l))
            .count()
    };
    (hits != 0).then_some("Secret-like value found in a harness file (content hidden)")
}

/// `{{` template placeholders left in the harness files.
pub(super) fn placeholders(ctx: &Ctx, files: &[String]) -> usize {
    cat(ctx, files).matches("{{").count()
}

/// A Shell path as a string this process can open (for in-process scans).
pub(super) fn fs_string(ctx: &Ctx, path: &str) -> String {
    ctx.fsp(path).to_string_lossy().into_owned()
}

/// Logs and state hold no secret-like value (backups and cache excluded); never prints matches.
pub(super) fn secret_hygiene(ctx: &Ctx, rows: &mut Rows, home: &str) {
    const CHECK: &str = "Secret hygiene";
    let oaos = format!("{home}/.oaos");
    let install = format!("{home}/.oaos-install");
    if !ctx.exists(&oaos) && !ctx.exists(&install) {
        rows.skip(CHECK, "Scan targets absent; nothing to scan");
        return;
    }
    let opts = secrets::ScanOpts {
        ignore_comments: false,
        exclude: vec!["backups".into(), "cache".into()],
    };
    let report = secrets::scan(&[fs_string(ctx, &oaos), fs_string(ctx, &install)], &opts);
    // A path that cannot be read counts as a match (the Shell fallback counts it as one).
    let hits = report.matches + report.unreadable.len();
    if hits == 0 {
        rows.pass(
            CHECK,
            "0 secret-like matches in logs and state (backups excluded)",
        );
    } else {
        rows.fail(
            CHECK,
            &format!("{hits} secret-like match(es) in logs or state; content hidden"),
        );
    }
}

/// The Hermes `.env` path (`oaos_hermes_env_file`).
pub(super) fn env_file(hermes_home: &str) -> String {
    format!("{hermes_home}/.env")
}

/// `platform_secret_check` on the Hermes `.env`: None when absent, else the verdict.
pub(super) fn env_protected(ctx: &Ctx, env_file: &str) -> Option<bool> {
    if !ctx.is_file(env_file) {
        return None;
    }
    Some(lane::secret_check(ctx, env_file) == 0)
}

static CONFIG_FALLBACK: LazyLock<Regex> = LazyLock::new(|| {
    re(
        r#"(?i)(sk-|ghp_|nous_|AIza|xoxb-|AKIA|vck_)[A-Za-z0-9_-]{8,}|[0-9]{8,10}:[A-Za-z0-9_-]{35,}|(api[_-]?key|token|secret|password)["']?[[:space:]]*:[[:space:]]*["']?[^[:space:]"'$][^[:space:]"']{7,}"#,
    )
});

/// `config.yaml` may reference `${VARS}` but must not hold raw secrets (comments skipped).
pub(super) fn config_secret_free(ctx: &Ctx, rows: &mut Rows, hermes_home: &str) {
    const CHECK: &str = "Config secret-free";
    let config = format!("{hermes_home}/config.yaml");
    if !ctx.is_file(&config) {
        rows.fail(CHECK, "config.yaml is absent");
        return;
    }
    if !ctx.readable(&config) {
        rows.fail(CHECK, "config.yaml is unreadable; secret scan not run");
        return;
    }
    let opts = secrets::ScanOpts {
        ignore_comments: true,
        exclude: Vec::new(),
    };
    let report = secrets::scan(&[fs_string(ctx, &config)], &opts);
    let found = if report.unreadable.is_empty() {
        report.matches != 0
    } else {
        let text = ctx
            .read(&config)
            .map(|b| String::from_utf8_lossy(&b).into_owned())
            .unwrap_or_default();
        text.lines()
            .filter(|l| !l.trim_start_matches([' ', '\t']).starts_with('#'))
            .any(|l| CONFIG_FALLBACK.is_match(l))
    };
    if found {
        rows.fail(
            CHECK,
            "Secret-like value found in config.yaml (content hidden); move it to the .env",
        );
    } else {
        rows.pass(CHECK, "No secret-like values in config.yaml");
    }
}

/// Unattended runs (cron, webhooks) must deny flagged actions (architecture §6).
pub(super) fn unattended_approvals(ctx: &Ctx, rows: &mut Rows, have_hermes: bool) {
    const CHECK: &str = "Unattended approvals";
    if !have_hermes {
        rows.fail(CHECK, "Hermes is unavailable");
        return;
    }
    let cron = config_value(ctx, "approvals.cron_mode");
    let single = config_value(ctx, "approvals.single_query_mode");
    let unattended = config_value(ctx, "approvals.unattended_mode");
    if cron == "deny" && single == "deny" && unattended == "deny" {
        rows.pass(
            CHECK,
            "approvals.cron_mode, single_query_mode and unattended_mode are deny",
        );
    } else {
        let or_unset = |v: &str| {
            if v.is_empty() {
                "unset".to_owned()
            } else {
                v.to_owned()
            }
        };
        rows.fail(
            CHECK,
            &format!(
                "approvals cron_mode={} single_query_mode={} unattended_mode={}; expected deny",
                or_unset(&cron),
                or_unset(&single),
                or_unset(&unattended)
            ),
        );
    }
}

/// `platform_listeners PORT`: the local address of every TCP listener on the port, or
/// Err when the listener tool is missing or failed.
pub(super) fn listeners(ctx: &Ctx, port: &str) -> Result<Vec<String>, i32> {
    let field = |line: &str, n: usize| {
        line.split_whitespace()
            .nth(n)
            .map(str::to_owned)
            .unwrap_or_default()
    };
    match ctx.lane() {
        Some(Lane::Linux) => {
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
                .map(|l| field(l, 3))
                .filter(|a| !a.is_empty())
                .collect())
        }
        Some(Lane::Macos) => {
            if !ctx.have("lsof") {
                return Err(3);
            }
            // lsof exits 1 when nothing listens; that is an empty answer, not a tool failure.
            let done = ctx
                .cmd("lsof")
                .args(["-nP", &format!("-iTCP:{port}"), "-sTCP:LISTEN"])
                .capture()
                .err_null()
                .run();
            Ok(done
                .out
                .lines()
                .skip(1)
                .map(|l| field(l, 8))
                .filter(|a| !a.is_empty())
                .collect())
        }
        Some(Lane::Windows) => {
            if !ctx.have("netstat") {
                return Err(3);
            }
            let done = ctx
                .cmd("netstat")
                .args(["-ano", "-p", "TCP"])
                .capture()
                .err_null()
                .run();
            if !done.ok() {
                return Err(done.code);
            }
            let suffix = format!(":{port}");
            Ok(done
                .out
                .replace('\r', "")
                .lines()
                .filter(|l| field(l, 3) == "LISTENING" && field(l, 1).ends_with(&suffix))
                .map(|l| field(l, 1))
                .collect())
        }
        None => Err(3),
    }
}

/// `platform_listeners_loopback_only ADDR...`
pub(super) fn loopback_only(addresses: &[String]) -> bool {
    addresses.iter().all(|a| crate::platform::is_loopback(a))
}

/// `hermes cron list 2>/dev/null || true` (empty without Hermes).
pub(super) fn cron_jobs(ctx: &Ctx, have_hermes: bool) -> String {
    if !have_hermes {
        return String::new();
    }
    ctx.cmd("hermes")
        .args(["cron", "list"])
        .capture()
        .err_null()
        .run()
        .text()
}

/// Does `[[ $(cmd) ]]` text contain this whole line (`grep -Fqx`)?
pub(super) fn has_line(text: &str, line: &str) -> bool {
    text.lines().any(|l| l == line)
}

// --- Personal ----------------------------------------------------------------------------------

fn personal_checks(ctx: &Ctx, opts: &Opts) -> Result<Rows, i32> {
    let mut rows = Rows::default();
    let home = ctx.home();
    let hermes_home = hermes_home(ctx)?;
    lane::hermes_path(ctx, true);
    let have_hermes = ctx.have("hermes");

    // 1: Never print doctor output; it may contain configuration details.
    hermes_health(ctx, &mut rows, have_hermes);
    // 2: A real model request is not an offline check.
    model_responds(ctx, &mut rows, opts, have_hermes);

    // 3: An absent service registration is definitive; avoid touching host services.
    const GATEWAY: &str = "Gateway service";
    if !gateway_service_present(ctx) {
        rows.fail(GATEWAY, "Gateway registration absent");
    } else if have_hermes && lane::gateway_status(ctx) == 0 {
        rows.pass(GATEWAY, "hermes gateway status reports running");
    } else {
        rows.fail(GATEWAY, "Gateway status is not running");
    }

    // 4–5: Registration read-back is automatic; surviving a reboot or login needs a person.
    const AUTOSTART: &str = "Autostart registered";
    if lane::gateway_autostart(ctx, "check") == 0 {
        rows.pass(
            AUTOSTART,
            match ctx.lane() {
                Some(Lane::Linux) => "User service enabled and lingering is yes",
                Some(Lane::Macos) => "launchd registration read back and gateway running",
                _ => "ONLOGON task or Startup fallback read back and gateway running",
            },
        );
    } else {
        rows.fail(
            AUTOSTART,
            "Gateway autostart registration or running state absent",
        );
    }
    rows.manual_or_confirmed(
        opts,
        "Reboot survival",
        "reboot",
        "gateway answered after a safe reboot or logout/login",
        "Safe reboot (or logout/login) then hermes gateway status; rerun with --confirm reboot",
    );

    // 6–7: These need messages from real accounts.
    rows.manual_or_confirmed(
        opts,
        "Chat round-trip",
        "chat",
        "allowed account received a reply",
        "Send a message from the allowed account and confirm a reply; rerun with --confirm chat",
    );
    rows.manual_or_confirmed(
        opts,
        "Allowlist enforced",
        "allowlist",
        "a non-allowed account received no reply",
        "Send from a disallowed account and confirm no reply; rerun with --confirm allowlist",
    );

    // 8–9: The token is checked with getMe; it never reaches argv or output. Telegram is
    // default-deny only with a numeric allowlist; the IDs are not printed.
    telegram(ctx, &mut rows, opts, have_hermes, "Allowlist configured");

    // 10: A seed commit proves a usable repository, without exposing its contents.
    let wiki = lane::path(ctx, "wiki")?;
    let wiki_native = ctx.native(&wiki).map_err(|_| 3)?;
    const WIKI: &str = "Wiki repository";
    if ctx.is_dir(&format!("{wiki}/.git"))
        && stages::git(ctx, &wiki_native)
            .args(["log", "-1", "--format=%h"])
            .quiet()
            .run()
            .ok()
    {
        if ctx.is_exec(&format!("{wiki}/.git/hooks/pre-commit")) {
            rows.pass(WIKI, "Wiki has a commit and a pre-commit hook");
        } else {
            rows.pass(
                WIKI,
                "Wiki has a commit (no pre-commit secret hook installed)",
            );
        }
    } else {
        rows.fail(WIKI, "Wiki git repository or seed commit absent");
    }

    // 11: Backup is a Hermes cron job; the watchdog is an OS timer outside the gateway.
    let jobs = cron_jobs(ctx, have_hermes);
    let watchdog = lane::watchdog_check(ctx);
    let legacy = if jobs.contains("oaos-gateway-watchdog") {
        "; legacy Hermes watchdog job should be removed"
    } else {
        ""
    };
    const JOBS: &str = "Scheduled jobs";
    if !jobs.contains("oaos-daily-backup") {
        rows.fail(
            JOBS,
            "oaos-daily-backup is absent from the enabled Hermes cron list",
        );
    } else if watchdog == 0 {
        rows.pass(
            JOBS,
            &format!("Backup cron job and OS watchdog timer present{legacy}"),
        );
    } else if watchdog == 4 {
        rows.pass(JOBS, &format!("Backup cron job present; this lane has no OAOS watchdog (Hermes logon task only){legacy}"));
    } else {
        rows.fail(
            JOBS,
            "Backup job present but the OS watchdog timer is absent or inactive",
        );
    }

    // 12: Harness files exist, hold no token-like values, and have no template placeholders left.
    let files = harness_files(&hermes_home);
    const HARNESS: &str = "Harness files";
    match harness_failed(ctx, &files) {
        Some(why) => rows.fail(HARNESS, why),
        None => match placeholders(ctx, &files) {
            0 => rows.pass(HARNESS, "SOUL, USER, MEMORY filled in; no token-like values"),
            n => rows.manual(HARNESS, &format!("{n} template placeholder(s) left for the seeding conversation (harness/seeding.md)")),
        },
    }

    // 13: Never print matches.
    secret_hygiene(ctx, &mut rows, &home);

    // 14: Secrets live only in the Hermes .env, owner-only (mode 600 + owner, or NTFS ACL).
    const ENV: &str = "Hermes .env protected";
    match env_protected(ctx, &env_file(&hermes_home)) {
        None => rows.fail(ENV, "Hermes .env is absent"),
        Some(true) if ctx.windows() => rows.pass(ENV, "NTFS owner and protected ACL read back"),
        Some(true) => rows.pass(ENV, "Owner-only mode 600 and ownership read back"),
        Some(false) => rows.fail(
            ENV,
            "Hermes .env is readable by others or owned by another account",
        ),
    }

    // 15: config.yaml may reference ${VARS} but must not hold raw secrets.
    config_secret_free(ctx, &mut rows, &hermes_home);
    // 16: Unattended runs (cron, webhooks) must deny flagged actions (architecture §6).
    unattended_approvals(ctx, &mut rows, have_hermes);

    // 17: The Dashboard, when running, listens on loopback only (use an SSH tunnel to reach it).
    let port = ctx
        .var("OAOS_DASHBOARD_PORT")
        .filter(|p| p.bytes().all(|b| b.is_ascii_digit()))
        .unwrap_or_else(|| "9119".into());
    const DASHBOARD: &str = "Dashboard loopback";
    match listeners(ctx, &port) {
        Err(_) => rows.manual(
            DASHBOARD,
            &format!("Listener tool unavailable; confirm port {port} is bound to 127.0.0.1 only"),
        ),
        Ok(addrs) if addrs.is_empty() => rows.pass(
            DASHBOARD,
            &format!("No listener on port {port} (Dashboard not running)"),
        ),
        Ok(addrs) if loopback_only(&addrs) => {
            rows.pass(DASHBOARD, &format!("Port {port} listens on loopback only"));
        }
        Ok(_) => rows.fail(
            DASHBOARD,
            &format!("Port {port} listens on a non-loopback address"),
        ),
    }

    // 18: Produce a fresh owner-only backup artifact when Hermes is present.
    personal_backup(ctx, &mut rows, have_hermes, &hermes_home)?;

    // 19: Disk margin and swap requirement are measurable without modification.
    let (capacity, available) = disk_kib(ctx, &home);
    let ram = memory_kib(ctx);
    let swap = swap_state(ctx);
    const HOST: &str = "Host capacity";
    match (
        number(&capacity),
        number(&available),
        number(&ram),
        number(&swap),
    ) {
        (Some(capacity), Some(available), Some(ram), Some(swap))
            if available * 100 > capacity * 10 && (ram >= 16_777_216 || swap > 0) =>
        {
            rows.pass(HOST, "Disk free >10%; swap requirement met");
        }
        _ => rows.fail(
            HOST,
            "Disk free <=10% or swap absent on host with <16 GB RAM",
        ),
    }

    // 20: Optional G5 mailbox.
    personal_mail(ctx, &mut rows, opts);

    // 21: The wiki relay (bare repository).
    wiki_relay(ctx, &mut rows, &wiki, &wiki_native)?;
    Ok(rows)
}

/// `platform_gateway_service_present`
fn gateway_service_present(ctx: &Ctx) -> bool {
    match ctx.lane() {
        Some(Lane::Linux) => ctx.is_file(&format!(
            "{}/.config/systemd/user/hermes-gateway.service",
            ctx.home()
        )),
        _ => lane::gateway_autostart(ctx, "registered") == 0,
    }
}

/// A decimal number as `[[ $v =~ ^[0-9]+$ ]]` accepts it (arbitrarily long, as u128).
pub(super) fn number(text: &str) -> Option<u128> {
    if text.is_empty() || !text.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    text.parse().ok()
}

/// `platform_disk_kib DIR`: (capacity, available) from `df -Pk DIR` line 2.
fn disk_kib(ctx: &Ctx, dir: &str) -> (String, String) {
    let out = ctx.cmd("df").args(["-Pk", dir]).capture().run().out;
    let line = out.lines().nth(1).unwrap_or("");
    let mut fields = line.split_whitespace();
    let capacity = fields.nth(1).unwrap_or("").to_owned();
    let available = fields.nth(1).unwrap_or("").to_owned();
    (capacity, available)
}

/// `/proc/meminfo` MemTotal (Linux; `awk '/^MemTotal:/ {print $2}'`).
pub(super) fn linux_mem_total() -> String {
    std::fs::read_to_string("/proc/meminfo")
        .unwrap_or_default()
        .lines()
        .filter(|l| l.starts_with("MemTotal:"))
        .map(|l| l.split_whitespace().nth(1).unwrap_or("").to_owned())
        .collect::<Vec<_>>()
        .join("\n")
}

/// `/proc/swaps` lines minus the header (Linux; `awk 'END {print NR-1}'`).
pub(super) fn linux_swap_count() -> String {
    match std::fs::read_to_string("/proc/swaps") {
        Ok(text) => {
            let records = i64::try_from(text.lines().count()).unwrap_or(0);
            (records - 1).to_string()
        }
        Err(_) => String::new(),
    }
}

/// `platform_memory_kib`
fn memory_kib(ctx: &Ctx) -> String {
    match ctx.lane() {
        Some(Lane::Linux) => linux_mem_total(),
        Some(Lane::Macos) => {
            let done = ctx.cmd("sysctl").args(["-n", "hw.memsize"]).capture().run();
            match number(&done.text()) {
                Some(bytes) if done.ok() => (bytes / 1024).to_string(),
                _ => String::new(),
            }
        }
        _ => {
            let done = lane::ps(
                ctx,
                "[long]((Get-CimInstance Win32_ComputerSystem).TotalPhysicalMemory / 1KB)",
            );
            let value = done.text().replace('\r', "");
            if done.ok() && number(&value).is_some() {
                value
            } else {
                String::new()
            }
        }
    }
}

static SWAP_TOTAL: LazyLock<Regex> =
    LazyLock::new(|| re(r"total[[:space:]]*=[[:space:]]*([0-9]+([.][0-9]+)?)M"));

/// `platform_swap_state`: 1 when OS-managed swap exists (Linux: the number of swap areas).
fn swap_state(ctx: &Ctx) -> String {
    match ctx.lane() {
        Some(Lane::Linux) => linux_swap_count(),
        Some(Lane::Macos) => {
            let done = ctx.cmd("sysctl").arg("vm.swapusage").capture().run();
            if !done.ok() {
                return String::new();
            }
            match SWAP_TOTAL
                .captures(&done.out)
                .and_then(|c| c.get(1))
                .and_then(|m| m.as_str().parse::<f64>().ok())
            {
                Some(amount) => if amount > 0.0 { "1" } else { "0" }.into(),
                None => String::new(),
            }
        }
        _ => {
            let done = lane::ps(
                ctx,
                "[long]((Get-CimInstance Win32_PageFileUsage | Measure-Object -Property AllocatedBaseSize -Sum).Sum)",
            );
            let value = done.text().replace('\r', "");
            match number(&value) {
                Some(n) if done.ok() => if n > 0 { "1" } else { "0" }.into(),
                _ => String::new(),
            }
        }
    }
}

/// Files directly in DIR whose names start with `prefix` and end with `suffix` (`find
/// -maxdepth 1 -type f -name 'PREFIX*SUFFIX'`).
fn matching_files(ctx: &Ctx, dir: &str, patterns: &[(&str, &str)]) -> Vec<String> {
    let Ok(entries) = std::fs::read_dir(ctx.fsp(dir)) else {
        return Vec::new();
    };
    let mut found = Vec::new();
    for entry in entries.flatten() {
        let name = entry.file_name().to_string_lossy().into_owned();
        let regular = entry.file_type().is_ok_and(|t| t.is_file());
        if regular
            && patterns.iter().any(|(p, s)| {
                name.len() >= p.len() + s.len() && name.starts_with(p) && name.ends_with(s)
            })
        {
            found.push(format!("{dir}/{name}"));
        }
    }
    found
}

/// `platform_backup_prune DIR`: keep the two newest `hermes-verify-*.zip`.
fn backup_prune(ctx: &Ctx, dir: &str) -> bool {
    if ctx.dry_run.get() {
        ctx.info("Would prune old verify backups.");
        return true;
    }
    let Ok(entries) = std::fs::read_dir(ctx.fsp(dir)) else {
        return false;
    };
    let mut files: Vec<(std::time::SystemTime, std::path::PathBuf)> = Vec::new();
    for entry in entries.flatten() {
        let name = entry.file_name().to_string_lossy().into_owned();
        if !(name.starts_with("hermes-verify-") && name.ends_with(".zip")) {
            continue;
        }
        let path = entry.path();
        match std::fs::metadata(&path) {
            Ok(meta) if meta.is_file() => match meta.modified() {
                Ok(time) => files.push((time, path)),
                Err(_) => return false,
            },
            _ => {}
        }
    }
    files.sort_by_key(|f| std::cmp::Reverse(f.0));
    files
        .iter()
        .skip(2)
        .all(|(_, path)| std::fs::remove_file(path).is_ok())
}

/// The first "N file(s)" count on a "could not be added" line of the backup output, when
/// it is above zero (the Shell's awk program).
fn skipped_count(output: &str) -> Option<String> {
    let clean = ANSI.replace_all(output, "");
    for line in clean.lines() {
        if !line.to_lowercase().contains("could not be added") {
            continue;
        }
        let fields: Vec<&str> = line.split([' ', '\t']).filter(|f| !f.is_empty()).collect();
        for pair in fields.windows(2) {
            let next = pair[1].to_lowercase();
            if !pair[0].is_empty()
                && pair[0].bytes().all(|b| b.is_ascii_digit())
                && (next == "file" || next == "file(s)" || next == "files")
            {
                return (!pair[0].trim_start_matches('0').is_empty()).then(|| pair[0].to_owned());
            }
        }
    }
    None
}

/// `(umask 077; hermes backup --output NATIVE) > OUT 2>&1`
fn hermes_backup(ctx: &Ctx, native: &str) -> super::ctx::Done {
    #[cfg(unix)]
    let old = rustix::process::umask(rustix::fs::Mode::from_raw_mode(0o077));
    let done = ctx
        .cmd("hermes")
        .args(["backup", "--output", native])
        .capture_all()
        .run();
    #[cfg(unix)]
    rustix::process::umask(old);
    done
}

fn personal_backup(
    ctx: &Ctx,
    rows: &mut Rows,
    have_hermes: bool,
    hermes_home: &str,
) -> Result<(), i32> {
    const CHECK: &str = "Backup works";
    let dir = lane::path(ctx, "backups")?;
    if !(have_hermes && ctx.is_dir(hermes_home)) {
        rows.fail(
            CHECK,
            "Hermes or its data directory is absent; backup not run",
        );
        return Ok(());
    }
    ctx.mkdir_p(&dir)?;
    if !ctx.windows() {
        ctx.chmod(&dir, 0o700)?;
    }
    let stamp = ctx.cmd("date").arg("+%Y%m%d%H%M%S").capture().run().text();
    let backup = format!("{dir}/hermes-verify-{stamp}-{}.zip", std::process::id());
    let native = ctx.native(&backup).map_err(|_| 3)?;
    let done = hermes_backup(ctx, &native);
    if ctx.is_file(&backup) && !ctx.windows() {
        ctx.chmod(&backup, 0o600)?;
    }
    let mut pruned = true;
    if ctx.nonempty(&backup) && !backup_prune(ctx, &dir) {
        pruned = false;
    }
    let mut private = true;
    if !ctx.windows() {
        if ctx.mode(&dir).as_deref() != Some("700") {
            private = false;
        }
        for archive in matching_files(
            ctx,
            &dir,
            &[("hermes-verify-", ".zip"), ("oaos-", ".tar.gz")],
        ) {
            if ctx.mode(&archive).as_deref() != Some("600") {
                private = false;
            }
        }
    }
    if !ctx.nonempty(&backup) {
        rows.fail(CHECK, "Hermes backup did not create an archive");
    } else if !pruned {
        rows.fail(
            CHECK,
            "Backup created but pruning was blocked (Python 3 unavailable)",
        );
    } else if !private {
        rows.fail(
            CHECK,
            "Backup directory is not 700 or an archive is not 600",
        );
    } else if done.ok() {
        rows.pass(
            CHECK,
            "Hermes backup created a nonempty archive (owner-only)",
        );
    } else {
        match skipped_count(&done.out) {
            Some(count) => rows.pass(CHECK, &format!("Hermes backup archive nonempty; {count} unreadable file(s) skipped (permissions)")),
            None => rows.fail(CHECK, &format!("Backup exited {} without a counted skipped-file report; archive may be partial", done.code)),
        }
    }
    Ok(())
}

const HIMALAYA_MANAGED: &str = "# OAOS Personal managed Himalaya account";

/// 20: Not selected = SKIP; selected = both logins must pass, and Himalaya must read the
/// mailbox (MANUAL while Himalaya is the owner's to install or configure).
fn personal_mail(ctx: &Ctx, rows: &mut Rows, opts: &Opts) {
    const CHECK: &str = "Personal mail";
    let Some(address) = stages::env_get(ctx, "OAOS_PERSONAL_MAIL_ADDRESS") else {
        rows.skip(
            CHECK,
            "Optional G5 not selected (OAOS_PERSONAL_MAIL_ADDRESS not stored)",
        );
        return;
    };
    if stages::env_get(ctx, "OAOS_PERSONAL_MAIL_APP_PASSWORD").is_none() {
        rows.fail(
            CHECK,
            "G5 selected but OAOS_PERSONAL_MAIL_APP_PASSWORD is not in the Hermes .env",
        );
        return;
    }
    if opts.offline {
        rows.skip(CHECK, "Offline mode: IMAP/SMTP logins not attempted");
        return;
    }
    let host = |key: &str, kind: &str| {
        stages::env_get(ctx, key)
            .or_else(|| stages::default_host(kind, &address))
            .unwrap_or_default()
    };
    let imap = host("OAOS_PERSONAL_MAIL_IMAP_HOST", "imap");
    let smtp = host("OAOS_PERSONAL_MAIL_SMTP_HOST", "smtp");
    let config = lane::path(ctx, "himalaya");
    const KEY: &str = "OAOS_PERSONAL_MAIL_APP_PASSWORD";
    if imap.is_empty() || smtp.is_empty() {
        rows.fail(
            CHECK,
            "G5 IMAP/SMTP hosts are not stored for this non-Gmail address",
        );
    } else if let Err(result) = stages::mail_login(ctx, "imap", &address, &imap, KEY) {
        rows.fail(CHECK, &format!("IMAP login failed ({result})"));
    } else if let Err(result) = stages::mail_login(ctx, "smtp", &address, &smtp, KEY) {
        rows.fail(CHECK, &format!("SMTP login failed ({result})"));
    } else if opts.confirmed("mail") {
        rows.pass(
            CHECK,
            "IMAP and SMTP logins succeeded; owner confirmed Himalaya reads the mailbox",
        );
    } else if config == Err(4) {
        rows.manual(
            CHECK,
            "Logins succeeded; configure Himalaya on Windows yourself, then rerun with --confirm mail",
        );
    } else if !ctx.have("himalaya") {
        rows.manual(CHECK, "Logins succeeded; install Himalaya 1.x (https://pimalaya.org/himalaya/) and rerun --stage mail --recheck");
    } else {
        let config = config.unwrap_or_default();
        let managed = ctx
            .read(&config)
            .is_some_and(|b| String::from_utf8_lossy(&b).contains(HIMALAYA_MANAGED));
        if !managed {
            rows.manual(CHECK, "Logins succeeded; Himalaya config is not OAOS-managed; check your account, then rerun with --confirm mail");
        } else if stages::himalaya_account_check(ctx, &config) {
            rows.pass(
                CHECK,
                "IMAP and SMTP logins succeeded; Himalaya account oaos-personal reads the mailbox",
            );
        } else {
            rows.fail(
                CHECK,
                "Logins succeeded but Himalaya account oaos-personal could not read the mailbox",
            );
        }
    }
}

/// 21: The wiki relay exists, is owner-only, is a remote of the wiki and holds the wiki's
/// current commit. Seeding and the daily backup push to it.
fn wiki_relay(ctx: &Ctx, rows: &mut Rows, wiki: &str, wiki_native: &str) -> Result<(), i32> {
    const CHECK: &str = "Wiki relay";
    let relay = lane::path(ctx, "relay")?;
    let relay_native = ctx.native(&relay).map_err(|_| 3)?;
    let has_git = ctx.is_dir(&format!("{wiki}/.git"));
    let remote = if has_git {
        stages::relay_remote(ctx, wiki_native, &relay, &relay_native)
    } else {
        None
    };
    let git = |dir: &str| stages::git(ctx, dir);
    let branch = git(wiki_native)
        .args(["symbolic-ref", "--short", "-q", "HEAD"])
        .capture()
        .err_null()
        .run()
        .text();
    if !has_git {
        rows.fail(CHECK, "Wiki repository absent; relay not checked");
        return Ok(());
    }
    if !stages::is_bare(ctx, &relay_native) {
        rows.fail(
            CHECK,
            "Bare relay ~/data/wiki.git absent; rerun the wiki stage with --recheck",
        );
        return Ok(());
    }
    if !ctx.windows() && ctx.mode(&relay).as_deref() != Some("700") {
        rows.fail(CHECK, "Wiki relay directory is not owner-only (700)");
        return Ok(());
    }
    let Some(remote) = remote else {
        rows.fail(
            CHECK,
            "No wiki remote points at the relay; rerun the wiki stage with --recheck",
        );
        return Ok(());
    };
    if branch.is_empty() {
        rows.fail(
            CHECK,
            "Wiki HEAD is detached; relay state cannot be compared",
        );
        return Ok(());
    }
    let wiki_head = git(wiki_native)
        .args(["rev-parse", "-q", "--verify", "HEAD"])
        .capture()
        .err_null()
        .run()
        .text();
    let relay_head = git(&relay_native)
        .args([
            "rev-parse",
            "-q",
            "--verify",
            &format!("refs/heads/{branch}"),
        ])
        .capture()
        .err_null()
        .run()
        .text();
    if !wiki_head.is_empty() && wiki_head == relay_head {
        rows.pass(
            CHECK,
            &format!("Relay ~/data/wiki.git (remote {remote}) holds the wiki's latest commit"),
        );
    } else if relay_head.is_empty() {
        rows.fail(
            CHECK,
            &format!(
                "Relay has no {branch} branch; push with: git -C ~/data/wiki push {remote} {branch}"
            ),
        );
    } else if git(wiki_native)
        .args(["merge-base", "--is-ancestor", &relay_head, &wiki_head])
        .err_null()
        .run()
        .ok()
    {
        let done = git(wiki_native)
            .args(["rev-list", "--count", &format!("{relay_head}..{wiki_head}")])
            .capture()
            .run();
        if !done.ok() {
            // `behind=$(git ...)` under errexit ends the verifier with git's code.
            return Err(done.code);
        }
        rows.fail(CHECK, &format!("Relay is {} commit(s) behind; push with: git -C ~/data/wiki push {remote} {branch} (the daily backup also pushes)", done.text()));
    } else {
        rows.fail(
            CHECK,
            "Relay and wiki have diverged; reconcile them by hand",
        );
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    const SHELL: &str = include_str!("../../../../bootstrap/verify/personal-verify.sh");

    /// Text from the line after `after` up to the closing `TAG` line.
    pub(crate) fn heredoc(shell: &str, after: &str, tag: &str) -> String {
        let start = shell.find(after).expect("anchor present") + after.len();
        let rest = &shell[start..];
        let body = &rest[rest.find('\n').expect("newline") + 1..];
        let end = body.find(&format!("\n{tag}\n")).expect("closing tag");
        format!("{}\n", &body[..end])
    }

    #[test]
    fn usage_matches_the_shell_verifier() {
        assert_eq!(
            heredoc(SHELL, "usage() {\n  cat <<'EOF'", "EOF"),
            PERSONAL_USAGE
        );
    }

    #[test]
    fn row_names_and_evidence_come_from_the_shell_verifier() {
        // Every check name and fixed evidence phrase of the Shell file appears here verbatim.
        for phrase in [
            "'Hermes health'",
            "'doctor reported advisory findings only (summary present; no ✗ checks)'",
            "'Gateway registration absent'",
            "'ONLOGON task or Startup fallback read back and gateway running'",
            "'Safe reboot (or logout/login) then hermes gateway status; rerun with --confirm reboot'",
            "'TELEGRAM_ALLOWED_USERS is missing or not a numeric ID list'",
            "'Wiki has a commit (no pre-commit secret hook installed)'",
            "Backup cron job present; this lane has no OAOS watchdog (Hermes logon task only)$legacy",
            "template placeholder(s) left for the seeding conversation (harness/seeding.md)",
            "'0 secret-like matches in logs and state (backups excluded)'",
            "'Secret-like value found in config.yaml (content hidden); move it to the .env'",
            "'Disk free <=10% or swap absent on host with <16 GB RAM'",
            "'Logins succeeded; install Himalaya 1.x (https://pimalaya.org/himalaya/) and rerun --stage mail --recheck'",
            "'Bare relay ~/data/wiki.git absent; rerun the wiki stage with --recheck'",
            "(the daily backup also pushes)",
            HIMALAYA_MANAGED,
        ] {
            assert!(SHELL.contains(phrase), "{phrase}");
        }
    }

    #[test]
    fn options() {
        let args = |a: &[&str]| a.iter().map(|s| (*s).to_owned()).collect::<Vec<_>>();
        let opts = parse_opts(
            &args(&["--json", "--confirm", "reboot,chat", "--confirm", "mail"]),
            &PERSONAL_ITEMS,
            "",
        )
        .unwrap_or_else(|_| unreachable!());
        assert!(opts.json && !opts.offline);
        assert!(opts.confirmed("chat") && opts.confirmed("mail") && !opts.confirmed("allowlist"));
        for bad in [
            &["--confirm"][..],
            &["--confirm", "reboot,"],
            &["--confirm", ""],
            &["--confirm", "mm-chat"],
            &["--bogus"],
        ] {
            assert_eq!(parse_opts(&args(bad), &PERSONAL_ITEMS, "").err(), Some(1));
        }
        assert_eq!(
            parse_opts(&args(&["-h"]), &PERSONAL_ITEMS, "").err(),
            Some(0)
        );
    }

    #[test]
    fn rows_flatten_and_mask() {
        let mut rows = Rows::default();
        rows.record("A", "FAIL", "x\ty\nz token=abcdefghij");
        assert_eq!(
            verify::parse(&rows.text).unwrap_or_default()[0].evidence,
            "x y z token=[REDACTED]"
        );
    }

    #[test]
    fn backup_skip_report() {
        assert_eq!(
            skipped_count("Archive kept, but 1 FILE(S) COULD NOT BE ADDED:\nx\n").as_deref(),
            Some("1")
        );
        assert_eq!(
            skipped_count("\x1b[33m3 files could not be added\x1b[0m\n").as_deref(),
            Some("3")
        );
        assert_eq!(
            skipped_count("0 file(s) could not be added; 2 files later\n"),
            None
        );
        assert_eq!(skipped_count("PRIVATE: unexpected error\n"), None);
    }

    #[test]
    fn numbers_like_bash() {
        assert_eq!(number("16777216"), Some(16_777_216));
        assert_eq!(number(""), None);
        assert_eq!(number("12 3"), None);
        assert_eq!(number("-1"), None);
    }
}
