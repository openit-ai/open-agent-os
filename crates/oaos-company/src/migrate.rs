// SPDX-License-Identifier: BUSL-1.1
// Company edition: see LICENSE-COMPANY at the repository root.
//! `oaos-company migrate project-to-company`: the Rust port of
//! `bootstrap/migrate/project-to-company.sh` (docs/spec/company-vault.md §M). Same options,
//! output, exit codes (0 migrated or planned · 3 source missing or tool unavailable · 1 error)
//! and external commands (`ssh -o BatchMode=yes`, `rsync -a`, `git`).
//!
//! Deliberate difference (D-P3 fixed here, the Shell fallback keeps the old order): every
//! source is checked before anything is transferred, every item is transferred to its staging
//! path before any target is replaced, and a failed transfer removes the staging paths. The
//! Shell checked and replaced item by item, so a missing later source left earlier targets
//! already replaced and exited 3.

use std::ffi::OsString;
use std::fs::{self, OpenOptions};
use std::io::{self, Write};
use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

pub const USAGE: &str = "Usage: bash bootstrap/migrate/project-to-company.sh --source user@host [--dry-run] [--include-config] [--help]
Run on the Company server to copy the Project wiki, memory and settings.
Approved Project portal applicants are written to ~/.config/oaos-company/member-candidates.json
(0600) as member candidates (state invited); the G10 mapping stays with the administrator.
Hermes .env and credentials are never copied; re-register them at the Company gate.
Existing targets are preserved as .backup-<timestamp> before replacement, and the Project source is left unchanged.
Reverse (Company->Project) conversion is out of scope.
";

const PATHS: [&str; 4] = [
    "data/wiki",
    ".hermes/SOUL.md",
    ".hermes/memories/USER.md",
    ".hermes/memories/MEMORY.md",
];

#[derive(Debug, PartialEq, Eq)]
pub struct Options {
    pub source: String,
    pub dry_run: bool,
    pub include_config: bool,
}

#[derive(Debug, PartialEq, Eq)]
pub enum Parsed {
    Run(Options),
    Help,
    Usage,
}

/// Same order of checks as the Shell `while (($#))` loop.
pub fn parse(args: &[OsString]) -> Parsed {
    let mut source = String::new();
    let mut dry_run = false;
    let mut include_config = false;
    let mut index = 0;
    while index < args.len() {
        match args[index].to_str() {
            Some("--source") => {
                let Some(value) = args.get(index + 1) else {
                    return Parsed::Usage;
                };
                source = value.to_string_lossy().into_owned();
                index += 2;
            }
            Some("--dry-run") => {
                dry_run = true;
                index += 1;
            }
            Some("--include-config") => {
                include_config = true;
                index += 1;
            }
            Some("--help" | "-h") => return Parsed::Help,
            _ => return Parsed::Usage,
        }
    }
    if !valid_source(&source) {
        return Parsed::Usage;
    }
    Parsed::Run(Options {
        source,
        dry_run,
        include_config,
    })
}

/// `^[A-Za-z_][A-Za-z0-9_.-]*@[A-Za-z0-9][A-Za-z0-9.-]*$`
pub fn valid_source(source: &str) -> bool {
    let Some((user, host)) = source.split_once('@') else {
        return false;
    };
    let mut user_bytes = user.bytes();
    let mut host_bytes = host.bytes();
    matches!(user_bytes.next(), Some(b) if b.is_ascii_alphabetic() || b == b'_')
        && user_bytes.all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'.' | b'-'))
        && matches!(host_bytes.next(), Some(b) if b.is_ascii_alphanumeric())
        && host_bytes.all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'-'))
}

fn ssh(source: &str, remote: &str) -> Command {
    let mut command = Command::new("ssh");
    command.args(["-o", "BatchMode=yes", "--", source, remote]);
    command
}

fn ssh_ok(source: &str, remote: &str) -> bool {
    ssh(source, remote).status().is_ok_and(|s| s.success())
}

fn on_path(name: &str) -> bool {
    use std::os::unix::fs::PermissionsExt as _;
    std::env::var_os("PATH").is_some_and(|path| {
        std::env::split_paths(&path).any(|dir| {
            let dir = if dir.as_os_str().is_empty() {
                PathBuf::from(".")
            } else {
                dir
            };
            fs::metadata(dir.join(name))
                .is_ok_and(|m| m.is_file() && m.permissions().mode() & 0o111 != 0)
        })
    })
}

fn utc_stamp() -> String {
    let seconds = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_secs());
    let days = i64::try_from(seconds / 86_400).unwrap_or(0);
    let rest = seconds % 86_400;
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = doy - (153 * mp + 2) / 5 + 1;
    let month = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = yoe + era * 400 + i64::from(month <= 2);
    format!(
        "{year:04}{month:02}{day:02}T{:02}{:02}{:02}Z",
        rest / 3600,
        rest % 3600 / 60,
        rest % 60
    )
}

/// Repository root for `editions/project/portal/export-candidates.py`: `OAOS_REPO_ROOT`
/// (the Shell delegate exports it), else the current directory or one of its parents.
fn repo_root() -> Option<PathBuf> {
    let script = Path::new("editions/project/portal/export-candidates.py");
    if let Some(root) = std::env::var_os("OAOS_REPO_ROOT").filter(|r| !r.is_empty()) {
        return Some(PathBuf::from(root));
    }
    let cwd = std::env::current_dir().ok()?;
    cwd.ancestors()
        .find(|dir| dir.join(script).is_file())
        .map(Path::to_path_buf)
}

fn remove_path(path: &Path) {
    match fs::symlink_metadata(path) {
        Ok(m) if m.is_dir() => {
            let _ = fs::remove_dir_all(path);
        }
        Ok(_) => {
            let _ = fs::remove_file(path);
        }
        Err(_) => {}
    }
}

fn exists(path: &Path) -> bool {
    // [[ -e ]] follows symbolic links.
    path.exists()
}

fn rename(from: &Path, to: &Path) -> Result<(), i32> {
    fs::rename(from, to).map_err(|error| {
        eprintln!(
            "mv: cannot move '{}' to '{}': {}",
            from.display(),
            to.display(),
            strerror(&error)
        );
        1
    })
}

fn strerror(error: &io::Error) -> String {
    let text = error.to_string();
    match text.find(" (os error ") {
        Some(cut) => text[..cut].to_owned(),
        None => text,
    }
}

/// Count of regular files under the wiki, `.git` at the top pruned (`find -type f | wc -l`).
fn count_files(root: &Path) -> u64 {
    let git = root.join(".git");
    let mut count = 0;
    let mut stack = vec![root.to_path_buf()];
    while let Some(dir) = stack.pop() {
        let Ok(metadata) = fs::symlink_metadata(&dir) else {
            continue;
        };
        if metadata.is_file() {
            count += 1;
            continue;
        }
        if !metadata.is_dir() {
            continue;
        }
        match fs::read_dir(&dir) {
            Ok(entries) => {
                for entry in entries.flatten() {
                    let path = entry.path();
                    if path == git {
                        continue;
                    }
                    stack.push(path);
                }
            }
            Err(error) => eprintln!("find: '{}': {}", dir.display(), strerror(&error)),
        }
    }
    count
}

fn candidates_count(path: &Path) -> Option<String> {
    let raw = fs::read(path).ok()?;
    let document: serde_json::Value = serde_json::from_slice(&raw).ok()?;
    let candidates = document.as_object()?.get("candidates")?;
    // Python len(): list items, object keys or string code points; anything else has none.
    Some(match candidates {
        serde_json::Value::Array(items) => items.len().to_string(),
        serde_json::Value::Object(map) => map.len().to_string(),
        serde_json::Value::String(text) => text.chars().count().to_string(),
        _ => String::new(),
    })
}

/// ADR 0002: approved portal applicants become Company member candidates. The export script
/// runs on the Project host from standard input and reads its portal.db read-only.
fn export_candidates(source: &str, home: &str) -> Result<(), i32> {
    if !ssh_ok(source, "test -e \"$HOME/oaos/portal/portal.db\"") {
        return Ok(());
    }
    let dir = PathBuf::from(format!("{home}/.config/oaos-company"));
    let created = fs::DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(&dir);
    if created.is_ok()
        && let Err(error) = fs::set_permissions(&dir, fs::Permissions::from_mode(0o700))
    {
        eprintln!(
            "chmod: changing permissions of '{}': {}",
            dir.display(),
            strerror(&error)
        );
        return Err(1);
    }
    let (file, temporary) = make_temp(&dir)?;
    let script = repo_root().map(|root| root.join("editions/project/portal/export-candidates.py"));
    let exported = match script.as_deref().map(fs::File::open) {
        Some(Ok(input)) => ssh(source, "python3 -I - \"$HOME/oaos/portal/portal.db\"")
            .stdin(Stdio::from(input))
            .stdout(Stdio::from(file))
            .status()
            .is_ok_and(|s| s.success()),
        Some(Err(error)) => {
            eprintln!(
                "{}: {}",
                script
                    .as_deref()
                    .map_or_else(String::new, |p| p.display().to_string()),
                strerror(&error)
            );
            false
        }
        None => {
            eprintln!(
                "editions/project/portal/export-candidates.py: repository root not found (set OAOS_REPO_ROOT)"
            );
            false
        }
    };
    if exported && candidates_count(&temporary).is_some() {
        let target = dir.join("member-candidates.json");
        if let Err(error) = fs::set_permissions(&temporary, fs::Permissions::from_mode(0o600)) {
            eprintln!(
                "chmod: changing permissions of '{}': {}",
                temporary.display(),
                strerror(&error)
            );
            return Err(1);
        }
        rename(&temporary, &target)?;
        println!(
            "Member candidates from the Project portal: {} (confirm them at the Company G10 mapping)",
            candidates_count(&target).unwrap_or_default()
        );
    } else {
        let _ = fs::remove_file(&temporary);
        eprintln!(
            "WARN: portal applicants could not be exported; the copied files are unaffected."
        );
    }
    Ok(())
}

/// `mktemp "$dir/.member-candidates.XXXXXX"`: a new 0600 file.
fn make_temp(dir: &Path) -> Result<(fs::File, PathBuf), i32> {
    const CHARS: &[u8] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789";
    for _ in 0..100 {
        let mut random = [0u8; 6];
        if getrandom::fill(&mut random).is_err() {
            break;
        }
        let suffix: String = random
            .iter()
            .map(|b| char::from(CHARS[usize::from(*b) % CHARS.len()]))
            .collect();
        let path = dir.join(format!(".member-candidates.{suffix}"));
        match OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(&path)
        {
            Ok(file) => return Ok((file, path)),
            Err(error) if error.kind() == io::ErrorKind::AlreadyExists => continue,
            Err(error) => {
                eprintln!(
                    "mktemp: failed to create file via template '{}/.member-candidates.XXXXXX': {}",
                    dir.display(),
                    strerror(&error)
                );
                return Err(1);
            }
        }
    }
    eprintln!(
        "mktemp: failed to create file via template '{}/.member-candidates.XXXXXX'",
        dir.display()
    );
    Err(1)
}

struct Item {
    relative: &'static str,
    target: PathBuf,
    staging: PathBuf,
}

fn migrate(options: &Options, home: &str) -> Result<(), i32> {
    let mut paths: Vec<&'static str> = PATHS.to_vec();
    if options.include_config {
        paths.push(".hermes/config.yaml");
    }
    let mode = |plan: &'static str, run: &'static str| if options.dry_run { plan } else { run };
    let source = options.source.as_str();
    println!("Source: {source}");
    println!(
        "Hermes .env and credentials are excluded. Re-enter all Company credentials after migration."
    );
    println!(
        "Wiki note: the Company gate indexes only public wiki documents with a verified source ACL and copies a personal wiki after owner confirmation."
    );
    for relative in &paths {
        println!(
            "{}: {source}:~/{relative} -> {home}/{relative}",
            mode("PLAN", "COPY")
        );
    }
    println!(
        "{}: {source}:~/oaos/portal/portal.db approved applicants -> {home}/.config/oaos-company/member-candidates.json (when the portal exists)",
        mode("PLAN", "EXPORT")
    );
    println!("Reverse (Company->Project) conversion is out of scope.");
    if options.dry_run {
        return Ok(());
    }
    if !on_path("rsync") {
        eprintln!("rsync is required.");
        return Err(3);
    }
    if !on_path("ssh") {
        eprintln!("ssh is required.");
        return Err(3);
    }
    let timestamp = utc_stamp();
    let pid = std::process::id();

    // 1. Every source exists before anything is transferred (D-P3).
    for relative in &paths {
        if !ssh_ok(source, &format!("test -e \"$HOME/{relative}\"")) {
            eprintln!("Source missing or inaccessible: {relative}");
            return Err(3);
        }
    }

    // 2. Transfer every item to its staging path; a failure removes what was staged.
    let mut items: Vec<Item> = Vec::new();
    let abort = |items: &[Item], current: Option<&Path>| {
        for item in items {
            remove_path(&item.staging);
        }
        if let Some(path) = current {
            remove_path(path);
        }
    };
    for relative in &paths {
        let target = PathBuf::from(format!("{home}/{relative}"));
        if let Some(parent) = target.parent()
            && let Err(error) = fs::create_dir_all(parent)
        {
            eprintln!(
                "mkdir: cannot create directory '{}': {}",
                parent.display(),
                strerror(&error)
            );
            abort(&items, None);
            return Err(1);
        }
        let staging = PathBuf::from(format!("{}.incoming-{timestamp}-{pid}", target.display()));
        if exists(&staging) {
            eprintln!("Staging path exists: {}", staging.display());
            abort(&items, None);
            return Err(1);
        }
        // A directory is copied by its contents (trailing slash); without it rsync would
        // nest the source inside the staging path (~/data/wiki/wiki).
        let mut source_path = format!("{source}:~/{relative}");
        if ssh_ok(source, &format!("test -d \"$HOME/{relative}\"")) {
            source_path.push('/');
        }
        let transferred = Command::new("rsync")
            .args(["-a", "-e", "ssh -o BatchMode=yes", "--"])
            .arg(&source_path)
            .arg(&staging)
            .status()
            .is_ok_and(|s| s.success());
        if !transferred {
            eprintln!("Transfer failed for {relative}; existing target was preserved.");
            abort(&items, Some(&staging));
            return Err(1);
        }
        items.push(Item {
            relative,
            target,
            staging,
        });
    }

    // 3. No backup path is taken before any target is replaced.
    for item in &items {
        let backup = PathBuf::from(format!("{}.backup-{timestamp}", item.target.display()));
        if exists(&item.target) && exists(&backup) {
            eprintln!("Backup path exists: {}", backup.display());
            abort(&items, None);
            return Err(1);
        }
    }

    // 4. Replace: the old target is kept as .backup-<timestamp>.
    for item in &items {
        if exists(&item.target) {
            let backup = PathBuf::from(format!("{}.backup-{timestamp}", item.target.display()));
            rename(&item.target, &backup)?;
            println!(
                "Preserved existing {} at {}",
                item.relative,
                backup.display()
            );
        }
        rename(&item.staging, &item.target)?;
    }

    export_candidates(source, home)?;
    let wiki = PathBuf::from(format!("{home}/data/wiki"));
    if wiki.join(".git").is_dir() {
        let _ = io::stdout().flush();
        let _ = Command::new("git")
            .arg("-C")
            .arg(&wiki)
            .args(["log", "-1", "--format=Wiki latest commit: %h %s"])
            .stderr(Stdio::null())
            .status();
        print!("Wiki files: ");
        println!("{}", count_files(&wiki));
    }
    println!(
        "Recovery point: migration {timestamp}. Replaced targets keep a .backup-{timestamp} copy."
    );
    println!(
        "Next: re-index the ACL-checked public wiki, confirm personal wiki ownership, and re-enter credentials at the Company gate."
    );
    Ok(())
}

/// Entry point; `args` are the words after `migrate project-to-company`.
pub fn main(args: &[OsString]) -> i32 {
    let options = match parse(args) {
        Parsed::Help => {
            print!("{USAGE}");
            return 0;
        }
        Parsed::Usage => {
            eprint!("{USAGE}");
            return 1;
        }
        Parsed::Run(options) => options,
    };
    let home = std::env::var("HOME").unwrap_or_default();
    if home.is_empty() {
        eprintln!("HOME is required.");
        return 1;
    }
    match migrate(&options, &home) {
        Ok(()) => 0,
        Err(code) => code,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn args(words: &[&str]) -> Vec<OsString> {
        words.iter().map(OsString::from).collect()
    }

    #[test]
    fn usage_matches_the_shell_heredoc() {
        let shell = include_str!("../../../bootstrap/migrate/project-to-company.sh");
        let start = shell
            .find("cat <<'HELP'\n")
            .map(|i| i + "cat <<'HELP'\n".len());
        let body = start.and_then(|s| shell[s..].find("HELP\n").map(|e| &shell[s..s + e]));
        assert_eq!(body, Some(USAGE));
    }

    #[test]
    fn parse_follows_the_shell_loop() {
        assert_eq!(parse(&args(&["--help"])), Parsed::Help);
        assert_eq!(parse(&args(&["--bogus", "--help"])), Parsed::Usage);
        assert_eq!(parse(&args(&["--source"])), Parsed::Usage);
        assert_eq!(parse(&args(&[])), Parsed::Usage);
        assert_eq!(
            parse(&args(&["--source", "u@h", "--reverse"])),
            Parsed::Usage
        );
        assert_eq!(
            parse(&args(&["--source", "u@h", "--dry-run", "--include-config"])),
            Parsed::Run(Options {
                source: "u@h".to_owned(),
                dry_run: true,
                include_config: true
            })
        );
    }

    #[test]
    fn source_pattern() {
        for good in ["user@host", "_u.s-er@h.example-1", "a@1"] {
            assert!(valid_source(good), "{good}");
        }
        for bad in [
            "user@",
            "@host:22",
            "user@host extra",
            "1u@h",
            "u@-h",
            "u@h@i",
            "u@h:22",
            "u@h\n",
        ] {
            assert!(!valid_source(bad), "{bad}");
        }
    }
}
