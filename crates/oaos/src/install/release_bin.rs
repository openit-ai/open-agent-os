//! `oaos_bin_path oaos-portal` (`bootstrap/lib/oaos-bin.sh`, docs/spec/oaos-cli.md §11): the
//! verified Project portal binary the portal stage installs (§19, docs/spec/project-portal.md).
//!
//! Trust is the Shell's: `bootstrap/oaos-bin.lock` (committed with the repository) pins the
//! release tag and the SHA-256 of every asset, and a cached or downloaded file is used only when
//! it matches the lock. `OAOS_PORTAL_BIN` names a binary to use as is (as `OAOS_BIN` does for
//! `oaos`). Same overrides and order: `OAOS_BIN_LOCK`, `OAOS_BIN_CACHE`, `OAOS_BIN_OFFLINE=1`,
//! `OAOS_BIN_BASE_URL` (plain HTTP to 127.0.0.1/localhost only in test mode), and test mode
//! never downloads unless `OAOS_BIN_BASE_URL` is set.

use super::ctx::{Ctx, Lane};
use crate::platform;

/// The portal release asset for this host: `oaos-portal-<arch>-unknown-linux-musl` (Linux only).
fn portal_asset(ctx: &Ctx) -> Option<String> {
    let arch = match std::env::consts::ARCH {
        "x86_64" => "x86_64",
        "aarch64" => "aarch64",
        _ => return None,
    };
    (ctx.lane() == Some(Lane::Linux)).then(|| format!("oaos-portal-{arch}-unknown-linux-musl"))
}

/// `oaos_bin_lock_version`: the tag on the first `# version <tag>` line.
fn lock_version(lock: &str) -> String {
    lock.lines()
        .filter_map(|line| line.strip_prefix("# version "))
        .find(|tag| {
            tag.chars()
                .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-'))
        })
        .unwrap_or("")
        .to_owned()
}

/// `oaos_bin_lock_sha`: the 64-hex SHA-256 pinned for ASSET (first matching line).
fn lock_sha(lock: &str, asset: &str) -> String {
    lock.lines()
        .find_map(|line| {
            let mut fields = line.split_whitespace();
            let sha = fields.next()?;
            (fields.next()? == asset
                && sha.len() == 64
                && sha
                    .bytes()
                    .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b)))
            .then(|| sha.to_owned())
        })
        .unwrap_or_default()
}

fn matches(ctx: &Ctx, file: &str, sha: &str) -> bool {
    platform::sha256(&ctx.fsp(file)).is_ok_and(|actual| actual == sha)
}

/// The lock file the resolution uses (`OAOS_BIN_LOCK`, else the repository's).
pub fn lock_path(ctx: &Ctx) -> String {
    ctx.var("OAOS_BIN_LOCK")
        .unwrap_or_else(|| format!("{}/bootstrap/oaos-bin.lock", ctx.repo))
}

/// The release tag pinned in the lock (empty when unreadable).
pub fn pinned_version(ctx: &Ctx) -> String {
    ctx.read(&lock_path(ctx))
        .map(|raw| lock_version(&String::from_utf8_lossy(&raw)))
        .unwrap_or_default()
}

/// `oaos_bin_path oaos-portal 2>/dev/null`: Ok(path) verified · Err(3) BLOCKED (override not
/// executable, checksum mismatch, insecure source) · Err(4) none for this platform or release.
pub fn portal_bin(ctx: &Ctx) -> Result<String, i32> {
    if let Some(bin) = ctx.var("OAOS_PORTAL_BIN") {
        return if ctx.is_exec(&bin) { Ok(bin) } else { Err(3) };
    }
    let lock_file = lock_path(ctx);
    if !ctx.is_file(&lock_file) {
        return Err(4);
    }
    let Some(asset) = portal_asset(ctx) else {
        return Err(4);
    };
    let lock = String::from_utf8_lossy(&ctx.read(&lock_file).ok_or(4)?).into_owned();
    let version = lock_version(&lock);
    let sha = lock_sha(&lock, &asset);
    if version.is_empty() || sha.is_empty() {
        return Err(4);
    }
    let cache_root = ctx
        .var("OAOS_BIN_CACHE")
        .unwrap_or_else(|| format!("{}/.oaos/cache/bin", ctx.home()));
    let cache_dir = format!("{cache_root}/{version}");
    let cached = format!("{cache_dir}/{asset}");
    if ctx.is_file(&cached) {
        if matches(ctx, &cached, &sha) {
            return Ok(cached);
        }
        ctx.rm(&cached); // damaged or replaced cache entry: fetch again and verify
    }
    if ctx.var_is("OAOS_BIN_OFFLINE", "1") {
        return Err(4);
    }
    let test_mode = ctx.var_is("OAOS_TEST_MODE", "1");
    let base_url = ctx.var("OAOS_BIN_BASE_URL");
    if test_mode && base_url.is_none() {
        return Err(4);
    }
    let base = base_url.unwrap_or_else(|| {
        format!("https://github.com/openit-ai/open-agent-os/releases/download/{version}")
    });
    let local = base.starts_with("http://127.0.0.1:") || base.starts_with("http://localhost:");
    if !(base.starts_with("https://") || (local && test_mode)) {
        return Err(3);
    }
    let url = format!("{}/{asset}", base.trim_end_matches('/'));
    if ctx.mkdir_p(&cache_dir).is_ok() {
        let _ = ctx.chmod(&cache_root, 0o700);
        let _ = ctx.chmod(&cache_dir, 0o700);
    }
    let tmp = format!("{cache_dir}/.{asset}.{}", std::process::id());
    let fetched = ctx
        .cmd("curl")
        .args([
            "-fsSL",
            "--retry",
            "2",
            "--max-time",
            "120",
            "-o",
            tmp.as_str(),
            url.as_str(),
        ])
        .err_null()
        .run();
    if !fetched.ok() {
        ctx.rm(&tmp);
        return Err(4);
    }
    if !matches(ctx, &tmp, &sha) {
        ctx.rm(&tmp);
        return Err(3);
    }
    if ctx.chmod(&tmp, 0o700).is_err() || ctx.rename(&tmp, &cached).is_err() {
        ctx.rm(&tmp);
        return Err(3);
    }
    Ok(cached)
}

#[cfg(test)]
mod tests {
    use super::*;

    const LOCK: &str = "# version v2.4.0\n\
        e15f5bc602010b8f771cd742f26e0ad9b4dc2ea73717f7b62e3b54e11cd64702  oaos-portal-aarch64-unknown-linux-musl\n\
        BA43A739d308b06d1047b628c99feefa513673f05d64b252ed81d2b5002798d2  oaos-portal-x86_64-unknown-linux-musl\n\
        ba43a739d308b06d1047b628c99feefa513673f05d64b252ed81d2b5002798d2  oaos-portal-x86_64-unknown-linux-musl\n\
        ce1b6868e2c4574ca3831de085d024a92a37efce00d555b7bf322f5b5c8fd6b7  oaos-x86_64-unknown-linux-musl\n";

    #[test]
    fn lock_parsing_matches_the_shell() {
        assert_eq!(lock_version(LOCK), "v2.4.0");
        assert_eq!(lock_version("# version v1 x\n"), "");
        assert_eq!(lock_version("# version v1 x\n# version v2\n"), "v2");
        assert_eq!(lock_version("no version\n"), "");
        // Upper-case hex is not a pinned SHA-256 (awk /^[0-9a-f]+$/); the next line is.
        assert_eq!(
            lock_sha(LOCK, "oaos-portal-x86_64-unknown-linux-musl"),
            "ba43a739d308b06d1047b628c99feefa513673f05d64b252ed81d2b5002798d2"
        );
        assert_eq!(
            lock_sha(LOCK, "oaos-portal-aarch64-unknown-linux-musl"),
            "e15f5bc602010b8f771cd742f26e0ad9b4dc2ea73717f7b62e3b54e11cd64702"
        );
        assert_eq!(lock_sha(LOCK, "oaos-portal"), "");
        assert_eq!(
            lock_sha(
                "abc  oaos-portal-x86_64-unknown-linux-musl\n",
                "oaos-portal-x86_64-unknown-linux-musl"
            ),
            ""
        );
    }
}
