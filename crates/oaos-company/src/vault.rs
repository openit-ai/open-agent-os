// SPDX-License-Identifier: BUSL-1.1
// Company edition: see LICENSE-COMPANY at the repository root.
//! `oaos-company vault`: the Rust port of `editions/company/app/vault.py`
//! (docs/spec/company-vault.md). Same commands, arguments, output, exit codes and files:
//!
//! * AES-256-GCM envelopes with a 12-byte random nonce and the 16-byte tag appended (the
//!   layout of Python cryptography's `AESGCM`). The additional data binds organization,
//!   owner, provider, purpose and, since O5, `key_version=<n>`; version-1 envelopes written
//!   before O5 carry the legacy additional data and still open with the V1 key.
//! * The key store is the Company EnvironmentFile (0600, owned by this account, in a 0700
//!   directory) with `OAOS_COMPANY_VAULT_KEY_V<n>=<base64 32 bytes>` and
//!   `OAOS_COMPANY_VAULT_KEY_CURRENT=<n>`. Files are rewritten exactly like Python
//!   (`splitlines`, joined with `\n`, trailing `\n`, temporary file + fsync + rename).
//! * Database access is the same `psql` call through the maintenance login (O7).
//!
//! Nothing here prints a key or a credential.

use std::collections::BTreeMap;
use std::ffi::{OsStr, OsString};
use std::fs::{self, File, OpenOptions};
use std::io::{self, Read, Write};
use std::os::unix::ffi::{OsStrExt, OsStringExt};
use std::os::unix::fs::{MetadataExt, OpenOptionsExt, PermissionsExt};
use std::path::Path;
use std::process::{Command, Stdio};

use aes_gcm::aead::{Aead, KeyInit, Payload};
use aes_gcm::{Aes256Gcm, Nonce};
use base64::Engine as _;
use base64::alphabet;
use base64::engine::DecodePaddingMode;
use base64::engine::general_purpose::{GeneralPurpose, GeneralPurposeConfig, STANDARD};
use subtle::ConstantTimeEq;

use crate::pystr;

pub const KEY_PREFIX: &str = "OAOS_COMPANY_VAULT_KEY_V";
pub const KEY_NAME: &str = "OAOS_COMPANY_VAULT_KEY_V1";
pub const CURRENT_NAME: &str = "OAOS_COMPANY_VAULT_KEY_CURRENT";

/// Error text as Python's `str(exc)` would give it (only `rotate` and `check-usage` print it).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VaultError(pub String);

impl std::fmt::Display for VaultError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

type Result<T> = std::result::Result<T, VaultError>;

fn denied(message: &str) -> VaultError {
    VaultError(message.to_owned())
}

/// Linux (glibc) `strerror` text, which Python prints; musl words some of these differently.
fn strerror(error: &io::Error) -> String {
    let known = match error.raw_os_error() {
        Some(1) => "Operation not permitted",
        Some(2) => "No such file or directory",
        Some(5) => "Input/output error",
        Some(13) => "Permission denied",
        Some(17) => "File exists",
        Some(20) => "Not a directory",
        Some(21) => "Is a directory",
        Some(28) => "No space left on device",
        Some(30) => "Read-only file system",
        Some(36) => "File name too long",
        Some(40) => "Too many levels of symbolic links",
        _ => "",
    };
    if !known.is_empty() {
        return known.to_owned();
    }
    let text = error.to_string();
    match text.find(" (os error ") {
        Some(cut) => text[..cut].to_owned(),
        None => text,
    }
}

/// `OSError` text: `[Errno N] message: 'path'` (or without the path).
fn os_error(error: &io::Error, path: Option<&[u8]>) -> VaultError {
    let errno = error.raw_os_error().unwrap_or(0);
    match path {
        Some(path) => VaultError(format!(
            "[Errno {errno}] {}: {}",
            strerror(error),
            pystr::repr(&String::from_utf8_lossy(path))
        )),
        None => VaultError(format!("[Errno {errno}] {}", strerror(error))),
    }
}

/// Python's `UnicodeDecodeError` text for strict UTF-8 decoding.
fn utf8_error(bytes: &[u8], error: std::str::Utf8Error) -> String {
    let position = error.valid_up_to();
    let byte = bytes.get(position).copied().unwrap_or(0);
    match error.error_len() {
        None if bytes.len() - position > 1 => format!(
            "'utf-8' codec can't decode bytes in position {position}-{}: unexpected end of data",
            bytes.len() - 1
        ),
        None => format!(
            "'utf-8' codec can't decode byte 0x{byte:02x} in position {position}: unexpected end of data"
        ),
        Some(_) => {
            let reason = if (0x80..=0xc1).contains(&byte) || byte >= 0xf5 {
                "invalid start byte"
            } else {
                "invalid continuation byte"
            };
            format!("'utf-8' codec can't decode byte 0x{byte:02x} in position {position}: {reason}")
        }
    }
}

fn os_path(bytes: &[u8]) -> &Path {
    Path::new(OsStr::from_bytes(bytes))
}

/// A 32-byte vault key. Debug output never shows the bytes.
#[derive(Clone)]
pub struct Key([u8; 32]);

impl std::fmt::Debug for Key {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Key(<redacted>)")
    }
}

impl Drop for Key {
    fn drop(&mut self) {
        // Best effort; the process is short-lived and never prints a key.
        self.0.fill(0);
    }
}

impl Key {
    pub fn bytes(&self) -> &[u8; 32] {
        &self.0
    }
}

pub type Keys = BTreeMap<i64, Key>;

/// `base64.b64decode(raw, validate=True)`: only the standard alphabet, canonical padding;
/// the unused low bits of the last character may be set (Python ignores them).
pub(crate) fn strict_engine() -> GeneralPurpose {
    GeneralPurpose::new(
        &alphabet::STANDARD,
        GeneralPurposeConfig::new()
            .with_decode_allow_trailing_bits(true)
            .with_decode_padding_mode(DecodePaddingMode::RequireCanonical),
    )
}

/// `base64.b64decode(text)` for database output: characters outside the alphabet are
/// discarded first (psql output is canonical base64 without line breaks).
fn lenient_decode(text: &str) -> Result<Vec<u8>> {
    let kept: Vec<u8> = text
        .bytes()
        .filter(|b| b.is_ascii_alphanumeric() || matches!(b, b'+' | b'/' | b'='))
        .collect();
    strict_engine()
        .decode(&kept)
        .map_err(|_| denied("Incorrect padding"))
}

fn random_bytes<const N: usize>() -> Result<[u8; N]> {
    let mut bytes = [0u8; N];
    getrandom::fill(&mut bytes).map_err(|_| denied("random source is unavailable"))?;
    Ok(bytes)
}

pub fn new_key_b64() -> Result<String> {
    let key = Key(random_bytes::<32>()?);
    Ok(STANDARD.encode(key.bytes()))
}

fn parse_key(raw: &str) -> Result<Key> {
    let decoded = strict_engine()
        .decode(raw.as_bytes())
        .map_err(|_| denied("vault key is invalid"))?;
    let bytes: [u8; 32] = decoded
        .as_slice()
        .try_into()
        .map_err(|_| denied("vault key is invalid"))?;
    Ok(Key(bytes))
}

fn check_version(value: i64) -> Result<i64> {
    if value < 1 {
        return Err(denied("vault key version is invalid"));
    }
    Ok(value)
}

/// Additional data: the binding joined with NUL, plus `key_version=<n>` since O5.
pub fn aad(
    org_id: &str,
    owner_id: &str,
    provider: &str,
    purpose: &str,
    key_version: Option<i64>,
) -> Result<Vec<u8>> {
    let mut parts: Vec<String> = [org_id, owner_id, provider, purpose]
        .iter()
        .map(|part| (*part).to_owned())
        .collect();
    if parts
        .iter()
        .any(|part| part.is_empty() || part.contains('\0'))
    {
        return Err(denied("vault binding is invalid"));
    }
    if let Some(version) = key_version {
        parts.push(format!("key_version={}", check_version(version)?));
    }
    Ok(parts.join("\0").into_bytes())
}

/// Encrypt with a fresh nonce; returns (ciphertext with tag, nonce).
pub fn seal(
    plaintext: &[u8],
    key: &Key,
    binding: [&str; 4],
    key_version: i64,
) -> Result<(Vec<u8>, [u8; 12])> {
    if plaintext.is_empty() {
        return Err(denied("credential is invalid"));
    }
    let nonce = random_bytes::<12>()?;
    let aad = aad(
        binding[0],
        binding[1],
        binding[2],
        binding[3],
        Some(key_version),
    )?;
    let cipher =
        Aes256Gcm::new_from_slice(key.bytes()).map_err(|_| denied("vault key is invalid"))?;
    let ciphertext = cipher
        .encrypt(
            &Nonce::from(nonce),
            Payload {
                msg: plaintext,
                aad: &aad,
            },
        )
        .map_err(|_| denied("credential is invalid"))?;
    Ok((ciphertext, nonce))
}

/// Decrypt an envelope of `key_version`; legacy V1 envelopes (no version in the AAD) open too.
pub fn open_envelope(
    ciphertext: &[u8],
    nonce: &[u8],
    key: &Key,
    binding: [&str; 4],
    key_version: i64,
) -> Result<Vec<u8>> {
    let nonce: [u8; 12] = nonce
        .try_into()
        .map_err(|_| denied("credential is unavailable"))?;
    let mut candidates = vec![aad(
        binding[0],
        binding[1],
        binding[2],
        binding[3],
        Some(key_version),
    )?];
    if key_version == 1 {
        candidates.push(aad(binding[0], binding[1], binding[2], binding[3], None)?);
    }
    let cipher =
        Aes256Gcm::new_from_slice(key.bytes()).map_err(|_| denied("credential is unavailable"))?;
    for aad in &candidates {
        if let Ok(plaintext) = cipher.decrypt(
            &Nonce::from(nonce),
            Payload {
                msg: ciphertext,
                aad,
            },
        ) {
            return Ok(plaintext);
        }
    }
    Err(denied("credential is unavailable"))
}

// --- Key store files ------------------------------------------------------------------------

fn directory_of(env_path: &[u8]) -> Vec<u8> {
    let directory = pystr::dirname(env_path);
    if directory.is_empty() {
        b".".to_vec()
    } else {
        directory.to_vec()
    }
}

fn check_directory(env_path: &[u8]) -> Result<()> {
    let directory = directory_of(env_path);
    let metadata = fs::metadata(os_path(&directory)).map_err(|e| os_error(&e, Some(&directory)))?;
    if metadata.mode() & 0o7777 != 0o700 {
        return Err(denied("vault directory permissions are invalid"));
    }
    Ok(())
}

fn current_uid() -> u32 {
    rustix::process::getuid().as_raw()
}

/// Lines of a 0600 regular file owned by this account in a 0700 directory (no symlink).
pub fn secure_lines(env_path: &[u8]) -> Result<Vec<String>> {
    check_directory(env_path)?;
    let mut file = OpenOptions::new()
        .read(true)
        .custom_flags(rustix::fs::OFlags::NOFOLLOW.bits() as i32)
        .open(os_path(env_path))
        .map_err(|e| os_error(&e, Some(env_path)))?;
    let metadata = file.metadata().map_err(|e| os_error(&e, None))?;
    if !metadata.file_type().is_file() || metadata.mode() & 0o7777 != 0o600 {
        return Err(denied("vault file permissions are invalid"));
    }
    if metadata.uid() != current_uid() {
        return Err(denied("vault file ownership is invalid"));
    }
    let mut raw = Vec::new();
    file.read_to_end(&mut raw).map_err(|e| os_error(&e, None))?;
    let text =
        String::from_utf8(raw).map_err(|e| VaultError(utf8_error(e.as_bytes(), e.utf8_error())))?;
    Ok(pystr::splitlines(&text)
        .into_iter()
        .map(str::to_owned)
        .collect())
}

const NAME_CHARS: &[u8] = b"abcdefghijklmnopqrstuvwxyz0123456789_";

fn random_name(prefix: &[u8]) -> Result<Vec<u8>> {
    let bytes = random_bytes::<8>()?;
    let mut name = prefix.to_vec();
    name.extend(
        bytes
            .iter()
            .map(|b| NAME_CHARS[usize::from(*b) % NAME_CHARS.len()]),
    );
    Ok(name)
}

/// `tempfile.mkstemp(dir=directory, prefix=prefix)`: a new 0600 file.
fn mkstemp(directory: &[u8], prefix: &[u8]) -> Result<(File, Vec<u8>)> {
    loop {
        let path = pystr::join(directory, &random_name(prefix)?);
        match OpenOptions::new()
            .read(true)
            .write(true)
            .create_new(true)
            .mode(0o600)
            .custom_flags(rustix::fs::OFlags::NOFOLLOW.bits() as i32)
            .open(os_path(&path))
        {
            Ok(file) => return Ok((file, path)),
            Err(error) if error.kind() == io::ErrorKind::AlreadyExists => continue,
            Err(error) => return Err(os_error(&error, Some(&path))),
        }
    }
}

/// Atomically replace a 0600 file (same directory, fsync before rename).
pub fn write_lines(env_path: &[u8], lines: &[String]) -> Result<()> {
    check_directory(env_path)?;
    let (mut file, temporary) = mkstemp(pystr::dirname(env_path), b".env-")?;
    let result = (|| {
        file.set_permissions(fs::Permissions::from_mode(0o600))
            .map_err(|e| os_error(&e, None))?;
        let mut text = lines.join("\n");
        text.push('\n');
        file.write_all(text.as_bytes())
            .map_err(|e| os_error(&e, None))?;
        file.flush().map_err(|e| os_error(&e, None))?;
        file.sync_all().map_err(|e| os_error(&e, None))?;
        fs::rename(os_path(&temporary), os_path(env_path)).map_err(|e| {
            VaultError(format!(
                "[Errno {}] {}: {} -> {}",
                e.raw_os_error().unwrap_or(0),
                strerror(&e),
                pystr::repr(&String::from_utf8_lossy(&temporary)),
                pystr::repr(&String::from_utf8_lossy(env_path))
            ))
        })
    })();
    if result.is_err() && os_path(&temporary).exists() {
        let _ = fs::remove_file(os_path(&temporary));
    }
    result
}

/// (current version if set, keys); validates names, duplicates and every key.
pub fn parse_store(lines: &[String]) -> Result<(Option<i64>, Keys)> {
    let mut keys = Keys::new();
    let mut current = None;
    for line in lines {
        let Some((name, value)) = line.split_once('=') else {
            continue;
        };
        if name == CURRENT_NAME {
            let value = pystr::strip(value);
            if current.is_some() || !pystr::is_ascii_digits(value) {
                return Err(denied("vault current key version is invalid"));
            }
            current = Some(
                pystr::int(value).map_err(|_| denied("vault current key version is invalid"))?,
            );
            continue;
        }
        let Some(suffix) = name.strip_prefix(KEY_PREFIX) else {
            continue;
        };
        let version = match pystr::int(suffix) {
            Ok(version)
                if pystr::is_ascii_digits(suffix)
                    && version >= 1
                    && version.to_string() == suffix =>
            {
                version
            }
            _ => return Err(denied("vault key name is invalid")),
        };
        if keys.contains_key(&version) {
            return Err(denied("vault key is duplicated"));
        }
        keys.insert(version, parse_key(pystr::strip(value))?);
    }
    Ok((current, keys))
}

pub fn load_keys(env_path: &[u8]) -> Result<Keys> {
    Ok(parse_store(&secure_lines(env_path)?)?.1)
}

/// (current version, keys); the current key must be present.
pub fn load_store(env_path: &[u8]) -> Result<(i64, Keys)> {
    let (current, keys) = parse_store(&secure_lines(env_path)?)?;
    let current = current.unwrap_or(1);
    if !keys.contains_key(&current) {
        return Err(denied("vault current key is missing"));
    }
    Ok((current, keys))
}

/// Create the first key in an existing 0600 EnvironmentFile; a file that already holds any
/// vault key is only validated, so a re-run never brings a retired version back.
pub fn ensure_key(env_path: &[u8]) -> Result<()> {
    let lines = secure_lines(env_path)?;
    let (current, keys) = parse_store(&lines)?;
    if !keys.is_empty() {
        load_store(env_path)?;
        return Ok(());
    }
    if current.is_some() {
        return Err(denied("vault current key is missing"));
    }
    let mut lines = lines;
    lines.push(format!("{KEY_NAME}={}", new_key_b64()?));
    write_lines(env_path, &lines)
}

pub fn check_key(env_path: &[u8]) -> Result<()> {
    load_store(env_path).map(|_| ())
}

/// C17 recovery drill: the restored key backup holds every live key (constant-time
/// comparison), the restored current key passes an AES-GCM canary and, with `database`,
/// every active credential of the restored copy opens. Returns (live versions, opened).
pub fn check_backup(
    live_env: &[u8],
    restored_env: &[u8],
    database: Option<&str>,
) -> Result<(Vec<i64>, u64)> {
    let live = load_keys(live_env)?;
    let (current, restored) = load_store(restored_env)?;
    if live.is_empty() {
        return Err(denied("vault key is missing"));
    }
    for (version, key) in &live {
        let same = restored
            .get(version)
            .is_some_and(|other| bool::from(other.bytes().ct_eq(key.bytes())));
        if !same {
            return Err(denied("key backup does not hold every vault key"));
        }
    }
    let canary = random_bytes::<32>()?;
    let current_key = restored
        .get(&current)
        .ok_or_else(|| denied("vault current key is missing"))?;
    let drill = ["drill", "drill", "drill", "drill"];
    let (sealed, nonce) = seal(&canary, current_key, drill, current)?;
    if open_envelope(&sealed, &nonce, current_key, drill, current)? != canary {
        return Err(denied("restored vault key failed the canary"));
    }
    let mut opened = 0;
    if let Some(database) = database.filter(|d| !d.is_empty()) {
        let lines = secure_lines(live_env)?;
        let mut after: Option<String> = None;
        loop {
            let rows = inventory(
                &lines,
                2_147_483_647,
                1000,
                after.as_deref(),
                Some(database),
            )?;
            for row in &rows {
                let version = pystr::int(&row[7]).map_err(VaultError)?;
                let Some(key) = restored.get(&version) else {
                    return Err(denied("restored keys miss a version in use"));
                };
                open_envelope(
                    &lenient_decode(&row[5])?,
                    &lenient_decode(&row[6])?,
                    key,
                    [&row[1], &row[2], &row[3], &row[4]],
                    version,
                )?;
                opened += 1;
            }
            if rows.len() < 1000 {
                break;
            }
            after = rows.last().map(|row| row[0].clone());
        }
    }
    Ok((live.keys().copied().collect(), opened))
}

// --- Maintenance login (O7) ---------------------------------------------------------------

fn env_value(lines: &[String], name: &str) -> Option<String> {
    let prefix = format!("{name}=");
    for line in lines {
        if let Some(rest) = line.strip_prefix(&prefix) {
            return Some(pystr::strip(rest).to_owned());
        }
    }
    std::env::var_os(name).map(|v| v.to_string_lossy().into_owned())
}

/// `^[A-Za-z_][A-Za-z0-9_]*$` with Python's `$` (also before one final newline).
fn valid_database(name: &str) -> bool {
    let name = name.strip_suffix('\n').unwrap_or(name);
    let mut bytes = name.bytes();
    matches!(bytes.next(), Some(b) if b.is_ascii_alphabetic() || b == b'_')
        && bytes.all(|b| b.is_ascii_alphanumeric() || b == b'_')
}

/// `os.path.expanduser("~")`: $HOME, else the passwd entry, else "~" unchanged.
fn home_directory() -> OsString {
    let home = match std::env::var_os("HOME") {
        Some(home) => home.into_vec(),
        None => match passwd_home(current_uid()) {
            Some(home) => home,
            None => return OsString::from("~"),
        },
    };
    let mut end = home.len();
    while end > 0 && home[end - 1] == b'/' {
        end -= 1;
    }
    if end == 0 {
        OsString::from("/")
    } else {
        OsString::from_vec(home[..end].to_vec())
    }
}

fn passwd_home(uid: u32) -> Option<Vec<u8>> {
    let passwd = fs::read("/etc/passwd").ok()?;
    passwd.split(|&b| b == b'\n').find_map(|line| {
        let fields: Vec<&[u8]> = line.split(|&b| b == b':').collect();
        (fields.len() >= 7 && fields[2] == uid.to_string().as_bytes()).then(|| fields[5].to_vec())
    })
}

/// Run SQL (standard input) as `oaos_company_maint`; returns the non-empty output lines.
fn maint_psql(env_lines: &[String], sql: &str, database: Option<&str>) -> Result<Vec<String>> {
    let database = match database.filter(|d| !d.is_empty()) {
        Some(database) => Some(database.to_owned()),
        None => env_value(env_lines, "PGDATABASE"),
    };
    let port = env_value(env_lines, "PGPORT").unwrap_or_else(|| "5432".to_owned());
    let Some(database) = database.filter(|d| !d.is_empty() && valid_database(d)) else {
        return Err(denied("vault database settings are invalid"));
    };
    if !pystr::is_ascii_digits(&port) {
        return Err(denied("vault database settings are invalid"));
    }
    let passfile = Path::new(&home_directory())
        .join(".config")
        .join("oaos-company")
        .join("db-jobs.pgpass");
    let mut command = Command::new("psql");
    command.args([
        "-X",
        "-q",
        "-A",
        "-t",
        "-F",
        "\x1f",
        "-v",
        "ON_ERROR_STOP=1",
        "--single-transaction",
    ]);
    for (name, _) in std::env::vars_os() {
        if name.as_bytes().starts_with(b"PG") {
            command.env_remove(&name);
        }
    }
    command
        .env("PGHOST", "127.0.0.1")
        .env("PGHOSTADDR", "127.0.0.1")
        .env("PGPORT", &port)
        .env("PGUSER", "oaos_company_maint")
        .env("PGDATABASE", &database)
        .env("PGPASSFILE", passfile)
        .env("PGCONNECT_TIMEOUT", "10")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    let mut child = command.spawn().map_err(|e| os_error(&e, Some(b"psql")))?;
    let mut stdin = child.stdin.take();
    let input = sql.as_bytes().to_vec();
    let writer = std::thread::spawn(move || {
        if let Some(stdin) = stdin.as_mut() {
            // psql may exit early (bad settings); a closed pipe is not an error here,
            // like Python's communicate().
            let _ = stdin.write_all(&input);
        }
    });
    let output = child.wait_with_output().map_err(|e| os_error(&e, None))?;
    let _ = writer.join();
    if !output.status.success() {
        return Err(denied("vault maintenance query failed"));
    }
    let text = String::from_utf8(output.stdout)
        .map_err(|e| VaultError(utf8_error(e.as_bytes(), e.utf8_error())))?;
    Ok(pystr::splitlines(&text)
        .into_iter()
        .filter(|line| !line.is_empty())
        .map(str::to_owned)
        .collect())
}

/// {key_version: active rows} through `vault_key_usage()`.
pub fn key_usage(env_lines: &[String], database: Option<&str>) -> Result<BTreeMap<i64, i64>> {
    let mut usage = BTreeMap::new();
    for line in maint_psql(
        env_lines,
        "SELECT key_version, active_rows FROM company.vault_key_usage();\n",
        database,
    )? {
        let fields: Vec<&str> = line.split('\x1f').collect();
        if fields.len() != 2 {
            return Err(VaultError(if fields.len() < 2 {
                format!(
                    "not enough values to unpack (expected 2, got {})",
                    fields.len()
                )
            } else {
                format!(
                    "too many values to unpack (expected 2, got {})",
                    fields.len()
                )
            }));
        }
        let version = pystr::int(fields[0]).map_err(VaultError)?;
        let count = pystr::int(fields[1]).map_err(VaultError)?;
        usage.insert(version, count);
    }
    Ok(usage)
}

/// Every key version still used by an active credential is in the file.
pub fn check_usage(env_path: &[u8]) -> Result<(i64, BTreeMap<i64, i64>)> {
    let (current, keys) = load_store(env_path)?;
    let usage = key_usage(&secure_lines(env_path)?, None)?;
    if usage
        .iter()
        .any(|(version, count)| *count != 0 && !keys.contains_key(version))
    {
        return Err(denied("a key version in use is missing"));
    }
    Ok((current, usage))
}

/// UTC `%Y%m%dT%H%M%SZ`.
fn utc_stamp() -> String {
    let seconds = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_secs());
    let days = i64::try_from(seconds / 86_400).unwrap_or(0);
    let rest = seconds % 86_400;
    // Howard Hinnant's civil_from_days.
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

/// 0700 snapshot directory with a 0600 copy of the EnvironmentFile.
fn backup_env(env_path: &[u8], key_backup_dir: &[u8], label: &str) -> Result<Vec<u8>> {
    let metadata =
        fs::metadata(os_path(key_backup_dir)).map_err(|e| os_error(&e, Some(key_backup_dir)))?;
    if metadata.mode() & 0o7777 != 0o700 {
        return Err(denied("key backup directory permissions are invalid"));
    }
    let prefix = format!("vault-{label}-{}.", utc_stamp());
    let snapshot = loop {
        let path = pystr::join(key_backup_dir, &random_name(prefix.as_bytes())?);
        let mut builder = fs::DirBuilder::new();
        std::os::unix::fs::DirBuilderExt::mode(&mut builder, 0o700);
        match builder.create(os_path(&path)) {
            Ok(()) => break path,
            Err(error) if error.kind() == io::ErrorKind::AlreadyExists => continue,
            Err(error) => return Err(os_error(&error, Some(&path))),
        }
    };
    fs::set_permissions(os_path(&snapshot), fs::Permissions::from_mode(0o700))
        .map_err(|e| os_error(&e, Some(&snapshot)))?;
    let lines = secure_lines(env_path)?;
    write_lines(&pystr::join(&snapshot, b"company.env"), &lines)?;
    Ok(snapshot)
}

fn is_uuid(text: &str) -> bool {
    let bytes = text.as_bytes();
    bytes.len() == 36
        && bytes.iter().enumerate().all(|(i, b)| match i {
            8 | 13 | 18 | 23 => *b == b'-',
            _ => b.is_ascii_digit() || (b'a'..=b'f').contains(b),
        })
}

/// Active credentials below a key version, ordered by id, after `after`.
fn inventory(
    env_lines: &[String],
    below: i64,
    limit: i64,
    after: Option<&str>,
    database: Option<&str>,
) -> Result<Vec<Vec<String>>> {
    if after.is_some_and(|a| !is_uuid(a)) {
        return Err(denied("vault inventory cursor is invalid"));
    }
    let cursor = after.map_or_else(|| "NULL".to_owned(), |a| format!("'{a}'::uuid"));
    let query = format!(
        "SELECT id, org_id, owner_id, provider, purpose, \
         translate(encode(ciphertext, 'base64'), E'\\n', ''), \
         translate(encode(nonce, 'base64'), E'\\n', ''), key_version \
         FROM company.vault_key_inventory({below}, {limit}, {cursor});\n"
    );
    let mut rows = Vec::new();
    for line in maint_psql(env_lines, &query, database)? {
        let fields: Vec<String> = line.split('\x1f').map(str::to_owned).collect();
        if fields.len() != 8 || !is_uuid(&fields[0]) {
            return Err(denied("vault inventory is malformed"));
        }
        rows.push(fields);
    }
    Ok(rows)
}

/// Re-encrypt one batch below `target`; returns (rows seen, rows the database moved).
fn rekey_rows(env_path: &[u8], keys: &Keys, target: i64, batch: i64) -> Result<(usize, usize)> {
    let lines = secure_lines(env_path)?;
    let rows = inventory(&lines, target, batch, None, None)?;
    if rows.is_empty() {
        return Ok((0, 0));
    }
    let target_key = keys
        .get(&target)
        .ok_or_else(|| denied("credential key version is unavailable"))?;
    let mut statements = Vec::new();
    for row in &rows {
        let version = pystr::int(&row[7]).map_err(VaultError)?;
        let Some(key) = keys.get(&version).filter(|_| is_uuid(&row[0])) else {
            return Err(denied("credential key version is unavailable"));
        };
        let binding = [row[1].as_str(), &row[2], &row[3], &row[4]];
        let old_ciphertext = lenient_decode(&row[5])?;
        let plaintext = open_envelope(
            &old_ciphertext,
            &lenient_decode(&row[6])?,
            key,
            binding,
            version,
        )?;
        let (new_ciphertext, new_nonce) = seal(&plaintext, target_key, binding, target)?;
        statements.push(format!(
            "SELECT company.vault_rekey_secret('{}'::uuid, {version}, decode('{}', 'base64'), \
             decode('{}', 'base64'), decode('{}', 'base64'), {target});",
            row[0],
            STANDARD.encode(&old_ciphertext),
            STANDARD.encode(&new_ciphertext),
            STANDARD.encode(new_nonce)
        ));
    }
    // One transaction per batch: every row moves, or none of the batch does.
    let results = maint_psql(&lines, &(statements.join("\n") + "\n"), None)?;
    Ok((
        rows.len(),
        results.iter().filter(|r| r.as_str() == "rekeyed").count(),
    ))
}

/// Move every active credential to a new key version, then retire the old ones (O5).
/// Returns (state "retired" | "pending", current version, rows moved).
pub fn rotate(
    env_path: &[u8],
    key_backup_dir: &[u8],
    batch: i64,
    max_batches: u64,
) -> Result<(&'static str, i64, usize)> {
    if !(1..=1000).contains(&batch) {
        return Err(denied("batch size is invalid"));
    }
    let lines = secure_lines(env_path)?;
    let (mut current, mut keys) = load_store(env_path)?;
    let newest = keys.keys().next_back().copied().unwrap_or(current);
    if newest == current && keys.len() == 1 {
        let target = current + 1;
        let prefix = format!("{CURRENT_NAME}=");
        let mut lines: Vec<String> = lines
            .into_iter()
            .filter(|line| !line.starts_with(&prefix))
            .collect();
        lines.push(format!("{KEY_PREFIX}{target}={}", new_key_b64()?));
        lines.push(format!("{CURRENT_NAME}={target}"));
        write_lines(env_path, &lines)?;
        backup_env(env_path, key_backup_dir, "rotate")?;
        (current, keys) = load_store(env_path)?;
    } else if current != newest {
        return Err(denied("vault current key is not the newest key"));
    }
    let target = current;
    let mut moved = 0;
    for _ in 0..max_batches {
        let (seen, rekeyed) = rekey_rows(env_path, &keys, target, batch)?;
        moved += rekeyed;
        if seen == 0 {
            break;
        }
        if rekeyed == 0 {
            return Err(denied("vault re-encryption made no progress"));
        }
    }
    let usage = key_usage(&secure_lines(env_path)?, None)?;
    if usage
        .iter()
        .any(|(version, count)| *count != 0 && *version < target)
    {
        return Ok(("pending", target, moved));
    }
    let keep = format!("{KEY_PREFIX}{target}");
    let lines: Vec<String> = secure_lines(env_path)?
        .into_iter()
        .filter(|line| {
            !(line.starts_with(KEY_PREFIX) && line.split('=').next().unwrap_or("") != keep)
        })
        .collect();
    write_lines(env_path, &lines)?;
    load_store(env_path)?;
    backup_env(env_path, key_backup_dir, "retired")?;
    Ok(("retired", target, moved))
}

/// The `vault.py` command line: `args` are the words after `vault`. Returns the exit code.
pub fn main(args: &[OsString]) -> i32 {
    let command = args.first().and_then(|c| c.to_str()).unwrap_or("");
    let params: Vec<&[u8]> = args.iter().skip(1).map(|a| a.as_bytes()).collect();
    let result: Result<i32> = match (command, params.len()) {
        ("check-backup", 2 | 3) => {
            let database = params.get(2).map(|d| String::from_utf8_lossy(d).into_owned());
            check_backup(params[0], params[1], database.as_deref()).map(|(versions, opened)| {
                let versions: Vec<String> = versions.iter().map(i64::to_string).collect();
                println!(
                    "key versions restored: {}; credentials opened: {opened}",
                    versions.join(",")
                );
                0
            })
        }
        ("rotate", 2) => rotate(params[0], params[1], 100, 100_000).map(|(state, current, moved)| {
            println!(
                "vault rotation {state}: current key version {current}, {moved} credentials re-encrypted"
            );
            if state == "retired" { 0 } else { 3 }
        }),
        ("check-usage", 1) => check_usage(params[0]).map(|(current, usage)| {
            let listed: Vec<String> = usage.iter().map(|(v, c)| format!("{v}:{c}")).collect();
            println!(
                "current key version {current}; active credentials per version: {}",
                if listed.is_empty() { "none".to_owned() } else { listed.join(",") }
            );
            0
        }),
        ("ensure-key", 1) => ensure_key(params[0]).map(|()| 0),
        ("check-key", 1) => check_key(params[0]).map(|()| 0),
        _ => return 1,
    };
    match result {
        Ok(code) => code,
        Err(error) => {
            let message = match command {
                "check-backup" => "Vault key backup restore check failed.".to_owned(),
                "rotate" => format!("Vault key rotation stopped: {error}."),
                "check-usage" => format!("Vault key usage check failed: {error}."),
                _ => "C05 vault key setup failed.".to_owned(),
            };
            eprintln!("{message}");
            3
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn key(byte: u8) -> Key {
        Key([byte; 32])
    }

    #[test]
    fn known_vector_matches_python_cryptography() {
        // Python: AESGCM(bytes(range(32))).encrypt(bytes(range(12)), b'credential',
        //   b'org\0owner\0slack\0delegation\0key_version=2').hex()
        let mut raw = [0u8; 32];
        for (i, b) in raw.iter_mut().enumerate() {
            *b = u8::try_from(i).unwrap_or(0);
        }
        let key = Key(raw);
        let nonce: [u8; 12] = [0, 1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11];
        let aad = aad("org", "owner", "slack", "delegation", Some(2)).unwrap_or_default();
        assert_eq!(aad, b"org\0owner\0slack\0delegation\0key_version=2");
        let cipher = Aes256Gcm::new_from_slice(key.bytes()).ok();
        let sealed = cipher.and_then(|c| {
            c.encrypt(
                &Nonce::from(nonce),
                Payload {
                    msg: b"credential",
                    aad: &aad,
                },
            )
            .ok()
        });
        let hex: String = sealed
            .unwrap_or_default()
            .iter()
            .map(|b| format!("{b:02x}"))
            .collect();
        assert_eq!(hex, KNOWN_VECTOR_HEX);
        let opened = open_envelope(
            &decode_hex(KNOWN_VECTOR_HEX),
            &nonce,
            &key,
            ["org", "owner", "slack", "delegation"],
            2,
        );
        assert_eq!(opened.as_deref().ok(), Some(&b"credential"[..]));
    }

    // Generated with Python cryptography 46 (see the test above); a fixed test key, not a real one.
    const KNOWN_VECTOR_HEX: &str = "2470b37fa08bb672ec2dfdb4d2b13e72c7321f6bf687fd0cf9df";

    fn decode_hex(text: &str) -> Vec<u8> {
        (0..text.len() / 2)
            .filter_map(|i| u8::from_str_radix(&text[2 * i..2 * i + 2], 16).ok())
            .collect()
    }

    #[test]
    fn envelopes_bind_owner_version_and_nonce() {
        let k = key(7);
        let binding = ["org", "owner-a", "provider", "purpose"];
        let (sealed, nonce) = seal(b"value", &k, binding, 2).unwrap_or_default();
        assert_eq!(sealed.len(), 5 + 16);
        assert!(open_envelope(&sealed, &nonce, &k, binding, 2).is_ok());
        assert!(
            open_envelope(
                &sealed,
                &nonce,
                &k,
                ["org", "owner-b", "provider", "purpose"],
                2
            )
            .is_err()
        );
        assert!(open_envelope(&sealed, &nonce, &k, binding, 3).is_err());
        assert!(open_envelope(&sealed, &nonce[..11], &k, binding, 2).is_err());
        assert!(open_envelope(&sealed, &nonce, &key(8), binding, 2).is_err());
        assert_eq!(
            seal(b"", &k, binding, 1).err(),
            Some(denied("credential is invalid"))
        );
        assert_eq!(
            seal(b"x", &k, ["", "a", "b", "c"], 1).err(),
            Some(denied("vault binding is invalid"))
        );
        assert_eq!(
            seal(b"x", &k, ["a\0", "a", "b", "c"], 1).err(),
            Some(denied("vault binding is invalid"))
        );
        assert_eq!(
            seal(b"x", &k, binding, 0).err(),
            Some(denied("vault key version is invalid"))
        );
    }

    #[test]
    fn legacy_v1_envelope_opens_only_as_v1() {
        let k = key(1);
        let binding = ["o", "w", "p", "u"];
        let legacy_aad = aad("o", "w", "p", "u", None).unwrap_or_default();
        let nonce = [9u8; 12];
        let sealed = Aes256Gcm::new_from_slice(k.bytes())
            .ok()
            .and_then(|c| {
                c.encrypt(
                    &Nonce::from(nonce),
                    Payload {
                        msg: b"old",
                        aad: &legacy_aad,
                    },
                )
                .ok()
            })
            .unwrap_or_default();
        assert_eq!(
            open_envelope(&sealed, &nonce, &k, binding, 1).ok(),
            Some(b"old".to_vec())
        );
        assert!(open_envelope(&sealed, &nonce, &k, binding, 2).is_err());
    }

    #[test]
    fn store_parsing_matches_vault_py() {
        let good = STANDARD.encode([3u8; 32]);
        let lines = |text: &str| -> Vec<String> { text.lines().map(str::to_owned).collect() };
        let parsed = parse_store(&lines(&format!(
            "PGDATABASE=x\nOAOS_COMPANY_VAULT_KEY_V2= {good} \nOAOS_COMPANY_VAULT_KEY_CURRENT= 2\nnoequals"
        )));
        let (current, keys) = parsed.unwrap_or_default();
        assert_eq!(current, Some(2));
        assert_eq!(keys.keys().copied().collect::<Vec<_>>(), vec![2]);
        for (text, message) in [
            (
                format!("{KEY_PREFIX}01={good}"),
                "vault key name is invalid",
            ),
            (format!("{KEY_PREFIX}0={good}"), "vault key name is invalid"),
            (format!("{KEY_PREFIX}x={good}"), "vault key name is invalid"),
            (
                format!("{KEY_PREFIX}1={good}\n{KEY_PREFIX}1={good}"),
                "vault key is duplicated",
            ),
            (
                format!("{KEY_PREFIX}1={}", &good[..43]),
                "vault key is invalid",
            ),
            (
                format!("{KEY_PREFIX}1={}", STANDARD.encode([1u8; 31])),
                "vault key is invalid",
            ),
            (
                format!("{CURRENT_NAME}=1\n{CURRENT_NAME}=1"),
                "vault current key version is invalid",
            ),
            (
                format!("{CURRENT_NAME}=-1"),
                "vault current key version is invalid",
            ),
            (
                format!("{CURRENT_NAME}="),
                "vault current key version is invalid",
            ),
        ] {
            assert_eq!(
                parse_store(&lines(&text)).err(),
                Some(denied(message)),
                "{text}"
            );
        }
    }

    #[test]
    fn helpers() {
        assert!(is_uuid("0123abcd-0000-4000-8000-00000000000f"));
        assert!(!is_uuid("0123ABCD-0000-4000-8000-00000000000f"));
        assert!(valid_database("oaos_company"));
        assert!(valid_database("db\n"));
        assert!(!valid_database("1db"));
        assert!(!valid_database("a-b"));
        assert_eq!(utc_stamp().len(), 16);
        assert_eq!(format!("{:?}", key(1)), "Key(<redacted>)");
        assert_eq!(lenient_decode("QQ==").ok(), Some(b"A".to_vec()));
    }
}
