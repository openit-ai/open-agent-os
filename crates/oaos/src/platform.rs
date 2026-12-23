//! Read-only platform boundary (docs/spec/oaos-cli.md C-40..C-51): lane detection, the path
//! table, Hermes home, secret-file protection check, SHA-256 and loopback classification.
//! Commands that run external tools (listener lists, Windows ACLs, services) stay in Shell
//! (`bootstrap/lib/platform.sh`) and call these for the decisions.

use std::fs;
use std::io::Read as _;
use std::path::{Path, PathBuf};

use sha2::{Digest as _, Sha256};

/// Lane name as used by `OAOS_PLATFORM`, or why the host is unsupported.
pub fn detect() -> Result<&'static str, String> {
    let arch = std::env::consts::ARCH;
    if arch != "x86_64" && arch != "aarch64" {
        return Err(format!("unsupported CPU architecture: {arch}"));
    }
    match std::env::consts::OS {
        "linux" => Ok("linux"),
        "macos" if arch == "aarch64" => Ok("macos"),
        "macos" => Err("Personal macOS requires Apple Silicon".into()),
        // The binary cannot tell Git Bash from PowerShell; the Shell lane decides that.
        "windows" => Ok("windows-gitbash"),
        other => Err(format!("unsupported OS: {other}")),
    }
}

/// `arm64` / `x86_64` as printed by `platform_arch`.
pub fn arch() -> &'static str {
    if std::env::consts::ARCH == "aarch64" {
        "arm64"
    } else {
        "x86_64"
    }
}

/// Hermes home: `$HERMES_HOME`, else `~/.hermes` (Linux, macOS) or `%LOCALAPPDATA%\hermes`.
pub fn hermes_home(get: &dyn Fn(&str) -> Option<String>) -> Result<PathBuf, String> {
    if let Some(home) = get("HERMES_HOME").filter(|v| !v.is_empty()) {
        return Ok(PathBuf::from(home));
    }
    if cfg!(windows) {
        let local = get("LOCALAPPDATA")
            .filter(|v| !v.is_empty())
            .ok_or("LOCALAPPDATA is not set")?;
        return Ok(PathBuf::from(local).join("hermes"));
    }
    Ok(home(get)?.join(".hermes"))
}

fn home(get: &dyn Fn(&str) -> Option<String>) -> Result<PathBuf, String> {
    get("HOME")
        .or_else(|| get("USERPROFILE"))
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
        .ok_or_else(|| "HOME is not set".into())
}

/// The path table of `platform_path NAME` (C-43). `himalaya` has no managed path on Windows.
pub fn path(name: &str, get: &dyn Fn(&str) -> Option<String>) -> Result<PathBuf, String> {
    let home = home(get)?;
    Ok(match name {
        "state" => home.join(".oaos-install").join("state.json"),
        "logs" => home.join(".oaos").join("logs"),
        "backups" => home.join(".oaos").join("backups"),
        "cache" => home.join(".oaos").join("cache"),
        "wiki" => home.join("data").join("wiki"),
        "relay" => home.join("data").join("wiki.git"),
        "himalaya" if cfg!(windows) => {
            return Err("himalaya is configured by hand on Windows".into());
        }
        "himalaya" => home.join(".config").join("himalaya").join("config.toml"),
        "scripts" => hermes_home(get)?.join("scripts"),
        "bin" => home.join(".oaos").join("bin"),
        other => return Err(format!("unknown platform path: {other}")),
    })
}

/// SHA-256 of a file as lowercase hex (C-48), the same on every OS.
pub fn sha256(path: &Path) -> Result<String, String> {
    let mut file = fs::File::open(path).map_err(|e| format!("{}: {e}", path.display()))?;
    let mut hasher = Sha256::new();
    let mut buffer = [0_u8; 64 * 1024];
    loop {
        let n = file
            .read(&mut buffer)
            .map_err(|e| format!("{}: {e}", path.display()))?;
        if n == 0 {
            break;
        }
        hasher.update(&buffer[..n]);
    }
    Ok(hasher
        .finalize()
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect())
}

/// Outcome of a secret-file check.
#[derive(Debug, PartialEq, Eq)]
pub enum FileCheck {
    Ok,
    /// Unprotected or not the caller's; the reason never contains file contents.
    Unsafe(String),
    /// This host's protection model is not checked here (Windows ACLs stay in Shell).
    Unsupported,
}

/// Secret-file protection (C-46), one rule for Linux and macOS: a regular file that is not a
/// symbolic link (the Shell checks read the link's own 777 mode, so they refused links too)
/// owned by the caller with mode 600, in a directory the caller can enter that neither group
/// nor others can write (otherwise the file could be replaced). Fixes the macOS gap where the
/// directory's write bits were not checked.
#[cfg(unix)]
pub fn file_check(path: &Path) -> FileCheck {
    use std::os::unix::fs::MetadataExt as _;
    let uid = rustix::process::geteuid().as_raw();
    let meta = match fs::symlink_metadata(path) {
        Ok(m) => m,
        Err(_) => return FileCheck::Unsafe("absent".into()),
    };
    if !meta.file_type().is_file() {
        return FileCheck::Unsafe("not a regular file".into());
    }
    if meta.uid() != uid {
        return FileCheck::Unsafe("owned by another account".into());
    }
    if meta.mode() & 0o7777 != 0o600 {
        return FileCheck::Unsafe(format!("mode {:o}, expected 600", meta.mode() & 0o7777));
    }
    let parent = match path.parent() {
        Some(p) if p.as_os_str().is_empty() => Path::new("."),
        Some(p) => p,
        None => return FileCheck::Unsafe("no parent directory".into()),
    };
    let Ok(dir) = fs::metadata(parent) else {
        return FileCheck::Unsafe("parent directory unreadable".into());
    };
    if !dir.is_dir() {
        return FileCheck::Unsafe("parent is not a directory".into());
    }
    let dmode = dir.mode();
    let searchable = if dir.uid() == uid {
        dmode & 0o100 != 0
    } else {
        dmode & 0o011 != 0
    };
    if !searchable {
        return FileCheck::Unsafe("parent directory is not searchable".into());
    }
    if dmode & 0o022 != 0 {
        return FileCheck::Unsafe("parent directory is writable by group or others".into());
    }
    FileCheck::Ok
}

#[cfg(not(unix))]
pub fn file_check(_path: &Path) -> FileCheck {
    FileCheck::Unsupported
}

/// Loopback addresses as printed by `ss`/`lsof`/`netstat` (C-51): `127.*`, `[::1]:port`,
/// `::1:port`, `localhost:port`, and IPv4-mapped `[::ffff:127.x.y.z]:port`.
pub fn is_loopback(address: &str) -> bool {
    let a = address.trim();
    a.starts_with("127.")
        || a.starts_with("[::1]:")
        || a.starts_with("::1:")
        || a.starts_with("localhost:")
        || a.to_ascii_lowercase().starts_with("[::ffff:127.")
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashMap;

    fn env(pairs: &[(&str, &str)]) -> impl Fn(&str) -> Option<String> {
        let map: HashMap<String, String> = pairs
            .iter()
            .map(|(k, v)| ((*k).to_owned(), (*v).to_owned()))
            .collect();
        move |k: &str| map.get(k).cloned()
    }

    #[test]
    fn path_table_and_hermes_home() {
        let get = env(&[("HOME", "/h")]);
        assert_eq!(
            path("state", &get),
            Ok(PathBuf::from("/h/.oaos-install/state.json"))
        );
        assert_eq!(path("relay", &get), Ok(PathBuf::from("/h/data/wiki.git")));
        assert!(path("nope", &get).is_err());
        if !cfg!(windows) {
            assert_eq!(hermes_home(&get), Ok(PathBuf::from("/h/.hermes")));
            assert_eq!(
                path("scripts", &get),
                Ok(PathBuf::from("/h/.hermes/scripts"))
            );
        }
        let custom = env(&[("HOME", "/h"), ("HERMES_HOME", "/x")]);
        assert_eq!(path("scripts", &custom), Ok(PathBuf::from("/x/scripts")));
    }

    #[test]
    fn loopback_classification() {
        for a in [
            "127.0.0.1:9119",
            "[::1]:9119",
            "::1:9119",
            "localhost:9119",
            "[::ffff:127.0.0.1]:9119",
        ] {
            assert!(is_loopback(a), "{a}");
        }
        for a in [
            "0.0.0.0:9119",
            "*:9119",
            "[::]:9119",
            "192.168.0.2:9119",
            "128.0.0.1:1",
        ] {
            assert!(!is_loopback(a), "{a}");
        }
    }

    #[test]
    fn sha256_known_value() {
        let file = std::env::temp_dir().join(format!("oaos-sha-{}", std::process::id()));
        fs::write(&file, b"abc").unwrap_or_else(|_| unreachable!());
        assert_eq!(
            sha256(&file),
            Ok("ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad".into())
        );
        let _ = fs::remove_file(&file);
    }

    #[cfg(unix)]
    #[test]
    fn file_check_rules() {
        use std::os::unix::fs::PermissionsExt as _;
        let dir = std::env::temp_dir().join(format!("oaos-fc-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap_or_else(|_| unreachable!());
        let set = |p: &Path, m: u32| {
            fs::set_permissions(p, fs::Permissions::from_mode(m)).unwrap_or_else(|_| unreachable!())
        };
        set(&dir, 0o700);
        let file = dir.join("secret");
        fs::write(&file, b"x").unwrap_or_else(|_| unreachable!());
        set(&file, 0o644);
        assert!(matches!(file_check(&file), FileCheck::Unsafe(_)));
        set(&file, 0o600);
        assert_eq!(file_check(&file), FileCheck::Ok);
        set(&dir, 0o777);
        assert!(matches!(file_check(&file), FileCheck::Unsafe(r) if r.contains("writable")));
        set(&dir, 0o700);
        let open = dir.join("open");
        fs::write(&open, b"x").unwrap_or_else(|_| unreachable!());
        set(&open, 0o644);
        let link = dir.join("link");
        std::os::unix::fs::symlink(&open, &link).unwrap_or_else(|_| unreachable!());
        assert!(
            matches!(file_check(&link), FileCheck::Unsafe(_)),
            "a link is judged by its target"
        );
        assert!(matches!(
            file_check(&dir.join("missing")),
            FileCheck::Unsafe(_)
        ));
        let _ = fs::remove_dir_all(&dir);
    }
}
