//! `oaos migrate personal-to-project` (`bootstrap/migrate/personal-to-project.sh`,
//! docs/spec/oaos-cli.md §19): the same options, messages, exit codes (0 migrated or planned,
//! 3 source missing or tool unavailable, 1 error) and external commands (`ssh -o BatchMode=yes`,
//! `rsync -a`, `git`, `hermes gateway`) as the Shell script, which delegates here when a verified
//! binary supports the command. The Hermes .env and credentials are never copied; the source is
//! never changed. `project-to-company` stays in Shell: it is Company (BUSL-1.1) code and moves to
//! the BUSL crate in R3.

use std::sync::LazyLock;

use regex::Regex;

use super::ctx::{Ctx, PROJECT_STAGES, dirname};
use super::lane;
use super::stages::re;

const P2P_USAGE: &str = r#"Usage: bash bootstrap/migrate/personal-to-project.sh (--source user@host | --source-root DIR)
         [--source-hermes-home PATH] [--wiki-remote URL] [--include-config] [--dry-run] [--help]

Run on the Project server as the account that runs Hermes. Copies the Personal knowledge
and harness into this account:
  ~/data/wiki                 -> ~/data/wiki                 (replaced; old copy kept as .backup-<ts>)
  <hermes>/SOUL.md, AGENTS.md -> $HERMES_HOME/               (replaced; AGENTS.md only if present)
  <hermes>/memories/          -> $HERMES_HOME/memories/      (replaced)
  <hermes>/skills/            -> $HERMES_HOME/skills/        (merged; existing files win)
  <hermes>/scripts/           -> $HERMES_HOME/scripts/       (merged; oaos-* edition scripts excluded)
  <hermes>/config.yaml        -> $HERMES_HOME/config.yaml    (only with --include-config)
--source-root DIR    read from a local directory laid out like the Personal HOME
                     (for example an extracted backup) instead of SSH.
--source-hermes-home Personal HERMES_HOME (default: the source's $HERMES_HOME or ~/.hermes).
--wiki-remote URL    set the migrated wiki's origin; otherwise every remote copied from the
                     Personal wiki is removed so pushes cannot go back there. That includes
                     the Personal relay (origin or oaos-relay -> ~/data/wiki.git on the
                     Personal host), which is never copied: the wiki carries its full history.
The Hermes gateway is stopped during the swap and started again if it was running.
Hermes .env is never copied; re-enter credentials on the Project server.
Exit: 0 migrated (or planned); 3 source missing or tool unavailable; 1 error.
"#;

static HOST: LazyLock<Regex> =
    LazyLock::new(|| re(r"^[A-Za-z_][A-Za-z0-9_.-]*@[A-Za-z0-9][A-Za-z0-9.-]*$"));
static SAFE_PATH: LazyLock<Regex> = LazyLock::new(|| re(r"^/[A-Za-z0-9._/@+-]+$"));

/// The repository the command runs from (`OAOS_REPO_ROOT`, else the current directory or one
/// of its parents that holds `bootstrap/migrate/NAME.sh`).
fn repo_root(name: &str) -> String {
    let entry = format!("bootstrap/migrate/{name}.sh");
    if let Some(root) = std::env::var("OAOS_REPO_ROOT")
        .ok()
        .filter(|v| !v.is_empty())
    {
        return root;
    }
    std::env::current_dir()
        .ok()
        .and_then(|cwd| {
            cwd.ancestors()
                .find(|d| d.join(&entry).is_file())
                .map(|d| d.to_string_lossy().into_owned())
        })
        .unwrap_or_default()
}

fn context(name: &str) -> Ctx {
    Ctx::for_edition(repo_root(name), "project", &PROJECT_STAGES)
}

/// `date -u +%Y%m%dT%H%M%SZ`
fn timestamp() -> String {
    crate::state::now_utc().replace(['-', ':'], "")
}

/// `cd DIR && pwd` (the logical path: `.` and `..` folded, links kept).
fn logical_dir(dir: &str) -> String {
    let base = if dir.starts_with('/') {
        String::new()
    } else {
        std::env::var("PWD")
            .ok()
            .filter(|p| p.starts_with('/'))
            .or_else(|| {
                std::env::current_dir()
                    .ok()
                    .map(|d| d.to_string_lossy().into_owned())
            })
            .unwrap_or_default()
    };
    let mut parts: Vec<&str> = Vec::new();
    for part in base.split('/').chain(dir.split('/')) {
        match part {
            "" | "." => {}
            ".." => {
                parts.pop();
            }
            other => parts.push(other),
        }
    }
    format!("/{}", parts.join("/"))
}

/// `find DIR -path DIR/.git -prune -o -type f -print | wc -l`
fn count_files(root: &std::path::Path, top: &std::path::Path) -> usize {
    let Ok(entries) = std::fs::read_dir(root) else {
        return 0;
    };
    let mut count = 0;
    for entry in entries.flatten() {
        let path = entry.path();
        if path == top.join(".git") {
            continue;
        }
        match std::fs::symlink_metadata(&path) {
            Ok(m) if m.is_dir() => count += count_files(&path, top),
            Ok(m) if m.is_file() => count += 1,
            _ => {}
        }
    }
    count
}

fn print_wiki_summary(ctx: &Ctx, wiki: &str, quiet_git: bool) {
    let log = ctx.cmd("git").args([
        "-C",
        wiki,
        "log",
        "-1",
        "--format=Wiki latest commit: %h %s",
    ]);
    let _ = if quiet_git { log.err_null() } else { log }.run();
    println!(
        "Wiki files: {}",
        count_files(std::path::Path::new(wiki), std::path::Path::new(wiki))
    );
}

// --- personal-to-project -------------------------------------------------------------------

#[derive(Clone, Copy, PartialEq, Eq)]
enum Kind {
    DirReplace,
    DirMerge,
    File,
}

impl Kind {
    fn name(self) -> &'static str {
        match self {
            Kind::DirReplace => "dir-replace",
            Kind::DirMerge => "dir-merge",
            Kind::File => "file",
        }
    }
}

struct Item {
    kind: Kind,
    required: bool,
    from: String,
    to: String,
}

struct P2p<'a> {
    ctx: &'a Ctx,
    host: String,
    local: bool,
    staged: Vec<String>,
    gateway_was_running: bool,
}

impl P2p<'_> {
    fn label(&self, path: &str) -> String {
        if self.local {
            path.to_owned()
        } else {
            format!("{}:{path}", self.host)
        }
    }

    /// `ssh -o BatchMode=yes -- HOST CMD`
    fn remote(&self, command: &str) -> super::ctx::Done {
        self.ctx
            .cmd("ssh")
            .args(["-o", "BatchMode=yes", "--", self.host.as_str(), command])
            .capture()
            .run()
    }

    fn test(&self, file: bool, path: &str) -> bool {
        if self.local {
            let meta = std::fs::metadata(path);
            return meta.is_ok_and(|m| if file { m.is_file() } else { m.is_dir() });
        }
        let flag = if file { 'f' } else { 'd' };
        self.ctx
            .cmd("ssh")
            .args([
                "-o",
                "BatchMode=yes",
                "--",
                self.host.as_str(),
                &format!("test -{flag} '{path}'"),
            ])
            .run()
            .ok()
    }

    fn rsync(&self, from: &str, to: &str, extra: &[&str]) -> bool {
        let run = self.ctx.cmd("rsync").arg("-a");
        let run = if self.local {
            run.args(extra.iter().copied()).args(["--", from, to])
        } else {
            run.args(["-e", "ssh -o BatchMode=yes"])
                .args(extra.iter().copied())
                .args(["--", &format!("{}:{from}", self.host), to])
        };
        run.run().ok()
    }

    fn restart_gateway(&mut self) {
        if self.gateway_was_running {
            if self
                .ctx
                .cmd("hermes")
                .args(["gateway", "start"])
                .quiet()
                .run()
                .ok()
            {
                println!("Gateway started again.");
            } else {
                eprintln!("Gateway did not start; run hermes gateway start.");
            }
            self.gateway_was_running = false;
        }
    }

    /// The EXIT trap: restart a stopped gateway, remove staging paths.
    fn on_exit(&mut self) {
        self.restart_gateway();
        for staging in self.staged.drain(..) {
            let _ = std::fs::remove_dir_all(&staging);
            let _ = std::fs::remove_file(&staging);
        }
    }

    fn gateway_running(&self) -> bool {
        let done = self
            .ctx
            .cmd("hermes")
            .args(["gateway", "status"])
            .capture()
            .err_null()
            .run();
        done.ok() && lane::status_text_running(&done.text())
    }
}

/// `oaos migrate personal-to-project [OPTIONS]`
pub fn personal_to_project(args: &[String]) -> i32 {
    let ctx = context("personal-to-project");
    let usage_error = || {
        eprint!("{P2P_USAGE}");
        1
    };
    let (mut host, mut root, mut hermes_home, mut wiki_remote) =
        (String::new(), String::new(), String::new(), String::new());
    let (mut dry_run, mut include_config) = (false, false);
    let mut iter = args.iter();
    while let Some(arg) = iter.next() {
        let slot = match arg.as_str() {
            "--source" => &mut host,
            "--source-root" => &mut root,
            "--source-hermes-home" => &mut hermes_home,
            "--wiki-remote" => &mut wiki_remote,
            "--dry-run" => {
                dry_run = true;
                continue;
            }
            "--include-config" => {
                include_config = true;
                continue;
            }
            "--help" | "-h" => {
                print!("{P2P_USAGE}");
                return 0;
            }
            _ => return usage_error(),
        };
        let Some(value) = iter.next() else {
            return usage_error();
        };
        slot.clone_from(value);
    }
    let Some(home) = ctx.var("HOME") else {
        eprintln!("HOME is required.");
        return 1;
    };
    if host.is_empty() == root.is_empty() {
        return usage_error();
    }
    if !host.is_empty() && !HOST.is_match(&host) {
        return usage_error();
    }
    let mut m = P2p {
        ctx: &ctx,
        host,
        local: !root.is_empty(),
        staged: Vec::new(),
        gateway_was_running: false,
    };
    let relative_to = |src_home: &str, path: &str| {
        if path.starts_with('/') {
            path.to_owned()
        } else {
            format!("{src_home}/{}", path.strip_prefix("~/").unwrap_or(path))
        }
    };
    let (src_home, src_hermes) = if m.local {
        if !std::path::Path::new(&root).is_dir() {
            eprintln!("Source root is not a directory: {root}");
            return 3;
        }
        let src_home = logical_dir(&root);
        let hermes = if hermes_home.is_empty() {
            format!("{src_home}/.hermes")
        } else {
            hermes_home.clone()
        };
        let hermes = relative_to(&src_home, &hermes);
        (src_home, hermes)
    } else {
        if !ctx.have("ssh") {
            eprintln!("ssh is required.");
            return 3;
        }
        let done = m.remote("printf %s \"$HOME\"");
        if !done.ok() {
            eprintln!("Cannot reach {} over SSH (BatchMode).", m.host);
            return 3;
        }
        let src_home = done.text();
        let hermes = if hermes_home.is_empty() {
            let done = m.remote("printf %s \"${HERMES_HOME:-$HOME/.hermes}\"");
            if !done.ok() {
                return 3;
            }
            done.text()
        } else {
            relative_to(&src_home, &hermes_home)
        };
        (src_home, hermes)
    };
    if !(SAFE_PATH.is_match(&src_home) && SAFE_PATH.is_match(&src_hermes)) {
        eprintln!("Source paths must be absolute and contain only [A-Za-z0-9._/@+-].");
        return 1;
    }
    let dst_hermes = ctx
        .var("HERMES_HOME")
        .unwrap_or_else(|| format!("{home}/.hermes"));
    let code = p2p_run(
        &mut m,
        &home,
        &src_home,
        &src_hermes,
        &dst_hermes,
        &wiki_remote,
        dry_run,
        include_config,
    );
    m.on_exit();
    code
}

#[allow(clippy::too_many_arguments)]
fn p2p_run(
    m: &mut P2p<'_>,
    home: &str,
    src_home: &str,
    src_hermes: &str,
    dst_hermes: &str,
    wiki_remote: &str,
    dry_run: bool,
    include_config: bool,
) -> i32 {
    let item = |kind, required, from: String, to: String| Item {
        kind,
        required,
        from,
        to,
    };
    let mut items = vec![
        item(
            Kind::DirReplace,
            true,
            format!("{src_home}/data/wiki"),
            format!("{home}/data/wiki"),
        ),
        item(
            Kind::File,
            true,
            format!("{src_hermes}/SOUL.md"),
            format!("{dst_hermes}/SOUL.md"),
        ),
        item(
            Kind::DirReplace,
            true,
            format!("{src_hermes}/memories"),
            format!("{dst_hermes}/memories"),
        ),
        item(
            Kind::File,
            false,
            format!("{src_hermes}/AGENTS.md"),
            format!("{dst_hermes}/AGENTS.md"),
        ),
        item(
            Kind::DirMerge,
            false,
            format!("{src_hermes}/skills"),
            format!("{dst_hermes}/skills"),
        ),
        item(
            Kind::DirMerge,
            false,
            format!("{src_hermes}/scripts"),
            format!("{dst_hermes}/scripts"),
        ),
    ];
    if include_config {
        items.push(item(
            Kind::File,
            true,
            format!("{src_hermes}/config.yaml"),
            format!("{dst_hermes}/config.yaml"),
        ));
    }
    println!("Source: {} (Hermes home {src_hermes})", m.label(src_home));
    println!("Target: {home} (Hermes home {dst_hermes})");
    println!("Hermes .env is excluded. Re-enter all Project credentials after migration.");
    let mut present = Vec::new();
    for it in &items {
        if dry_run {
            println!(
                "PLAN {:<11} {} -> {}",
                it.kind.name(),
                m.label(&it.from),
                it.to
            );
            continue;
        }
        if m.test(it.kind == Kind::File, &it.from) {
            present.push(it);
            continue;
        }
        if it.required {
            eprintln!("Source missing or inaccessible: {}", m.label(&it.from));
            return 3;
        }
        println!("Optional source absent, skipped: {}", m.label(&it.from));
    }
    if dry_run {
        println!(
            "PLAN gateway stop during swap; wiki remotes (Personal relay included) removed{}",
            if wiki_remote.is_empty() {
                ""
            } else {
                ", origin set to the given URL"
            }
        );
        println!("PLAN Personal relay ~/data/wiki.git stays on the Personal host (not copied)");
        return 0;
    }
    let ctx = m.ctx;
    if !ctx.have("rsync") {
        eprintln!("rsync is required.");
        return 3;
    }
    let ts = timestamp();
    let pid = std::process::id();

    // 1. Transfer everything into staging paths; no target changes until all succeed.
    let mut swaps: Vec<(&Item, String)> = Vec::new();
    for it in present {
        if let Err(code) = ctx.mkdir_p(&dirname(&it.to)) {
            return code;
        }
        let staging = format!("{}.incoming-{ts}-{pid}", it.to);
        if ctx.exists(&staging) {
            eprintln!("Staging path exists: {staging}");
            return 1;
        }
        m.staged.push(staging.clone());
        let ok = if it.kind == Kind::File {
            m.rsync(&it.from, &staging, &[])
        } else {
            if let Err(code) = ctx.mkdir_p(&staging) {
                return code;
            }
            let exclude: &[&str] = if it.to == format!("{dst_hermes}/scripts") {
                &["--exclude", "oaos-*"]
            } else {
                &[]
            };
            // Trailing slashes copy the directory's contents (data/wiki never nests).
            m.rsync(&format!("{}/", it.from), &format!("{staging}/"), exclude)
        };
        if !ok {
            eprintln!("Transfer failed for {}; targets unchanged.", it.from);
            return 1;
        }
        swaps.push((it, staging));
    }

    // 2. Stop the gateway so it does not read half-swapped files.
    if ctx.have("hermes") && m.gateway_running() {
        if !ctx
            .cmd("hermes")
            .args(["gateway", "stop"])
            .quiet()
            .run()
            .ok()
        {
            eprintln!("Could not stop the Hermes gateway; nothing was swapped.");
            return 1;
        }
        m.gateway_was_running = true;
        println!("Gateway stopped for the swap.");
    }

    // 3. Swap: replaced targets keep a .backup-<ts>; merged directories keep a full copy.
    for (it, staging) in &swaps {
        let to = &it.to;
        let backup = format!("{to}.backup-{ts}");
        if it.kind == Kind::DirMerge {
            if ctx.exists(to) {
                if ctx.exists(&backup) {
                    eprintln!("Backup path exists: {backup}");
                    return 1;
                }
                let copied = ctx.cmd("cp").args(["-a", "--", to, &backup]).run();
                if !copied.ok() {
                    return copied.code;
                }
                println!("Preserved existing {to} as {backup}");
            }
            if let Err(code) = ctx.mkdir_p(to) {
                return code;
            }
            let merged = ctx
                .cmd("rsync")
                .args([
                    "-a",
                    "--ignore-existing",
                    "--",
                    &format!("{staging}/"),
                    &format!("{to}/"),
                ])
                .run();
            if !merged.ok() {
                return merged.code;
            }
            let _ = std::fs::remove_dir_all(staging);
        } else {
            if ctx.exists(to) || ctx.is_link(to) {
                if ctx.exists(&backup) {
                    eprintln!("Backup path exists: {backup}");
                    return 1;
                }
                if let Err(code) = ctx.rename(to, &backup) {
                    return code;
                }
                println!("Preserved existing {to} as {backup}");
            }
            if let Err(code) = ctx.rename(staging, to) {
                return code;
            }
        }
        println!("MIGRATED {to}");
    }
    m.staged.clear();

    // 4. The Personal wiki's remotes point at its relay (~/data/wiki.git on the Personal host)
    //    or at the owner's own remotes; never push Project data there.
    let wiki = format!("{home}/data/wiki");
    if ctx.is_dir(&format!("{wiki}/.git")) {
        let remotes = ctx
            .cmd("git")
            .args(["-C", wiki.as_str(), "remote"])
            .capture()
            .run()
            .out;
        for name in remotes.lines().filter(|n| !n.is_empty()) {
            let url = ctx
                .cmd("git")
                .args(["-C", wiki.as_str(), "remote", "get-url", name])
                .capture()
                .err_null()
                .run()
                .text();
            let removed = ctx
                .cmd("git")
                .args(["-C", wiki.as_str(), "remote", "remove", name])
                .run();
            if !removed.ok() {
                return removed.code;
            }
            if url.ends_with("/data/wiki.git") || url.ends_with("\\data\\wiki.git") {
                println!(
                    "Removed wiki remote {name} (the Personal relay ~/data/wiki.git; it stays on the Personal host)."
                );
            } else {
                println!("Removed wiki remote {name} (copied from the Personal wiki).");
            }
        }
        if !wiki_remote.is_empty() {
            let added = ctx
                .cmd("git")
                .args(["-C", wiki.as_str(), "remote", "add", "origin", wiki_remote])
                .run();
            if !added.ok() {
                return added.code;
            }
            println!("Wiki origin set to the given URL.");
        }
        print_wiki_summary(ctx, &wiki, false);
    }
    m.restart_gateway();
    0
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn usage_text_matches_the_shell_script() {
        let p2p = include_str!("../../../../bootstrap/migrate/personal-to-project.sh");
        assert!(p2p.contains(&format!("cat <<'HELP'\n{P2P_USAGE}HELP\n")));
    }

    #[test]
    fn hosts_and_paths() {
        assert!(HOST.is_match("me@personal.example"));
        for bad in ["user@", "@host:22", "user@host extra"] {
            assert!(!HOST.is_match(bad), "{bad}");
        }
        assert!(SAFE_PATH.is_match("/home/me/.hermes") && !SAFE_PATH.is_match("/home/me x"));
        assert_eq!(logical_dir("/a/./b/../c/"), "/a/c");
        assert_eq!(timestamp().len(), 16);
    }
}
