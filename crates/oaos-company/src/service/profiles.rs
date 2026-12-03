// SPDX-License-Identifier: BUSL-1.1
// Company edition: see LICENSE-COMPANY at the repository root.
//! `oaos-company profile provision|revoke|sync|check|list` — one Hermes profile per member
//! (ADR 0001 §3.5, §6 R3; docs/spec/company-service.md §12).
//!
//! * `provision` registers the member's profile (`company.runtime_profile_register`, migration
//!   027), creates it with the Hermes CLI (`hermes profile create NAME --no-alias
//!   --no-credentials`), installs the pinned `oaos-governance` plugin (`install.sh` hash check,
//!   then `hermes -p NAME plugins enable`), issues a member-bound governance token into
//!   `<profile>/oaos-governance.token` (0600) and routes the member's Project user ID to the
//!   profile in the default profile's `gateway.profile_routes` (with
//!   `gateway.multiplex_profiles: true`, which routing needs). Then it syncs the profile.
//! * `sync` writes, for every live profile, only the member's own short-lived access tokens
//!   into a managed block of the profile `.env`. The Vault envelopes are read as the runtime
//!   role under that member's session context (C05 row level security) and opened with the
//!   AES-GCM binding (organization, owner, provider, purpose): an envelope of another member
//!   cannot be read, and could not be opened if it were. Refresh tokens and any token living
//!   longer than `OAOS_COMPANY_PROFILE_MAX_TOKEN_TTL` (default 7200 s) never leave the Vault;
//!   expired tokens are removed. For a revoked profile or a member who left, the block, the
//!   token file and the route are removed.
//! * With `OAOS_COMPANY_LLM_GATEWAY_URL` (C20, ADR 0001 R4) `provision` also points the
//!   profile's model provider at the Company LLM gateway (`model.provider: custom`,
//!   `model.base_url`, `model.key_env: OAOS_LLM_GATEWAY_KEY`) and the sync writes the profile's
//!   governance token as that key: the profile has no provider key of its own.
//! * `revoke` revokes the profile and its token in PostgreSQL, then clears the files and route.
//! * `check` is the file-level read-back (exit 0 pass, 1 fail, 3 blocked).
//!
//! Nothing here prints a token, a credential or a value of the EnvironmentFile.

use std::collections::{BTreeMap, HashMap};
use std::ffi::OsString;
use std::io::{Read as _, Write as _};
use std::os::unix::ffi::OsStrExt as _;
use std::os::unix::fs::{MetadataExt as _, OpenOptionsExt as _};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use serde_json::{Value, json};

use super::db::{Db, Row};
use super::governance::{actor_ok, profile_ok};
use super::governance_cli::{environment, slug_ok, write_token};
use super::util::{sha256_hex, token_urlsafe, uuid4};

pub const USAGE: &str = "Usage:
  oaos-company profile provision ENV_FILE --member PROJECT_USER_ID [--profile NAME] [--platform NAME] [--org SLUG]
  oaos-company profile revoke ENV_FILE --profile NAME [--org SLUG]
  oaos-company profile sync ENV_FILE [--org SLUG]
  oaos-company profile check ENV_FILE [--org SLUG]
  oaos-company profile list ENV_FILE [--org SLUG]
";

pub const PLUGIN: &str = "oaos-governance";
pub const TOKEN_FILE: &str = "oaos-governance.token";
pub const BEGIN_MARK: &str =
    "# >>> oaos-company managed (oaos-company profile sync; do not edit) >>>";
pub const END_MARK: &str = "# <<< oaos-company managed <<<";
pub const ROUTE_PREFIX: &str = "oaos-company-";
const PURPOSE: &str = "oauth_delegation";
const DEFAULT_MAX_TTL: i64 = 7200;
/// A token that expires within this many seconds is not written (it would be stale on use).
const MIN_REMAINING: i64 = 60;
const HERMES_TIMEOUT: Duration = Duration::from_secs(180);

// --- options and settings ---------------------------------------------------------------------

#[derive(Default)]
struct Options {
    member: Option<String>,
    profile: Option<String>,
    platform: Option<String>,
    org: Option<String>,
}

fn parse(args: &[OsString]) -> Option<Options> {
    let mut options = Options::default();
    let mut iter = args.iter();
    while let Some(flag) = iter.next() {
        let value = iter.next()?.to_str()?.to_owned();
        let slot = match flag.to_str()? {
            "--member" => &mut options.member,
            "--profile" => &mut options.profile,
            "--platform" => &mut options.platform,
            "--org" => &mut options.org,
            _ => return None,
        };
        if slot.replace(value).is_some() {
            return None;
        }
    }
    Some(options)
}

struct Settings {
    env_file: OsString,
    org: String,
    hermes_bin: String,
    hermes_home: PathBuf,
    plugin_dir: PathBuf,
    max_ttl: i64,
    /// R4: the LLM gateway every member profile uses as its provider (None until C20).
    llm_gateway: Option<String>,
    env: HashMap<String, String>,
}

fn non_empty<'a>(env: &'a HashMap<String, String>, name: &str) -> Option<&'a str> {
    env.get(name).map(String::as_str).filter(|v| !v.is_empty())
}

impl Settings {
    fn load(env_file: &OsString, org: Option<String>) -> Result<Settings, (i32, String)> {
        let env = environment(env_file)
            .map_err(|m| (3, format!("BLOCKED: Company EnvironmentFile: {m}")))?;
        let org = org
            .or_else(|| non_empty(&env, "OAOS_COMPANY_ORG_SLUG").map(str::to_owned))
            .unwrap_or_else(|| "company".to_owned());
        if !slug_ok(&org) {
            return Err((1, "Organization slug is invalid.".into()));
        }
        let unsupported = super::db::unsupported(&env);
        if !unsupported.is_empty() {
            return Err((
                3,
                format!(
                    "BLOCKED: unsupported libpq settings: {}",
                    unsupported.join(", ")
                ),
            ));
        }
        let home = non_empty(&env, "HOME").map(PathBuf::from);
        let hermes_home = match non_empty(&env, "OAOS_COMPANY_HERMES_HOME") {
            Some(path) => PathBuf::from(path),
            None => home
                .as_ref()
                .map(|h| h.join(".hermes"))
                .ok_or((3, "BLOCKED: HOME is required.".to_owned()))?,
        };
        let plugin_dir = match non_empty(&env, "OAOS_COMPANY_PLUGIN_DIR") {
            Some(path) => PathBuf::from(path),
            None => home
                .as_ref()
                .map(|h| h.join(".local/lib/oaos-company/plugins").join(PLUGIN))
                .ok_or((3, "BLOCKED: HOME is required.".to_owned()))?,
        };
        if !hermes_home.is_absolute() || !plugin_dir.is_absolute() {
            return Err((
                1,
                "Hermes home and plugin directory must be absolute.".into(),
            ));
        }
        let max_ttl = match non_empty(&env, "OAOS_COMPANY_PROFILE_MAX_TOKEN_TTL") {
            Some(text) => match text.parse::<i64>() {
                Ok(v) if (MIN_REMAINING + 1..=86_400).contains(&v) => v,
                _ => return Err((1, "OAOS_COMPANY_PROFILE_MAX_TOKEN_TTL is invalid.".into())),
            },
            None => DEFAULT_MAX_TTL,
        };
        let llm_gateway = match non_empty(&env, "OAOS_COMPANY_LLM_GATEWAY_URL") {
            None => None,
            Some(url) if gateway_url_ok(url) => Some(url.trim_end_matches('/').to_owned()),
            Some(_) => {
                return Err((
                    1,
                    "OAOS_COMPANY_LLM_GATEWAY_URL must be http://127.0.0.1:PORT/v1 (loopback)."
                        .into(),
                ));
            }
        };
        Ok(Settings {
            env_file: env_file.clone(),
            org,
            hermes_bin: non_empty(&env, "OAOS_COMPANY_HERMES_BIN")
                .unwrap_or("hermes")
                .to_owned(),
            hermes_home,
            plugin_dir,
            max_ttl,
            llm_gateway,
            env,
        })
    }

    fn profile_dir(&self, profile: &str) -> PathBuf {
        self.hermes_home.join("profiles").join(profile)
    }
}

/// `oaos-<project user id>`: lowercase, `[a-z0-9_-]` only, at most 64 characters.
pub fn default_profile_name(project_user_id: &str) -> Option<String> {
    let body: String = project_user_id
        .chars()
        .map(|c| match c.to_ascii_lowercase() {
            c @ ('a'..='z' | '0'..='9' | '_' | '-') => c,
            _ => '-',
        })
        .collect();
    let name: String = format!("oaos-{body}").chars().take(64).collect();
    profile_ok(&name).then_some(name)
}

/// The gateway is loopback only: `http://127.0.0.1:<port>/v1` or `http://localhost:<port>/v1`.
pub fn gateway_url_ok(url: &str) -> bool {
    let url = url.trim_end_matches('/');
    let Some(rest) = url
        .strip_prefix("http://127.0.0.1:")
        .or_else(|| url.strip_prefix("http://localhost:"))
    else {
        return false;
    };
    rest.strip_suffix("/v1")
        .and_then(|port| port.parse::<u16>().ok())
        .is_some_and(|port| port >= 1024)
}

/// The profile's provider key name for the gateway (`model.key_env`).
pub const GATEWAY_KEY: &str = "OAOS_LLM_GATEWAY_KEY";
/// Placeholder model: the plugin's `llm_request` replaces it with the routed model; the
/// gateway refuses it when the plugin did not run.
pub const ROUTED_MODEL: &str = "oaos-routed";

fn platform_ok(value: &str) -> bool {
    let bytes = value.as_bytes();
    (1..=32).contains(&bytes.len())
        && bytes[0].is_ascii_lowercase()
        && bytes
            .iter()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || *b == b'_')
}

// --- database ---------------------------------------------------------------------------------

fn cell(row: &Row, index: usize) -> String {
    row.get(index).cloned().flatten().unwrap_or_default()
}

fn last_rows(results: Vec<Vec<Row>>) -> Vec<Row> {
    results.into_iter().last().unwrap_or_default()
}

#[derive(Debug, Clone)]
pub struct ProfileRow {
    pub org: String,
    pub profile: String,
    pub platform: String,
    pub active: bool,
    pub member: String,
    pub project_user: String,
    pub member_active: bool,
    pub assistant_active: bool,
    pub token_hash: Option<String>,
    pub token_bound: bool,
    pub token_used: bool,
    pub synced: bool,
}

impl ProfileRow {
    /// A profile the sync keeps live: registered, member and assistant active, bound token.
    fn live(&self) -> bool {
        self.active && self.member_active
    }
}

fn list_rows(db: &Db, request_id: &str, org: &str) -> Result<Vec<ProfileRow>, ()> {
    let results = db
        .run(
            Some(request_id),
            &[
                "SELECT org_id, profile, platform, profile_state, member_id, project_user_id, \
               member_state, assistant_active, token_hash, token_bound, token_used, \
               synced_at IS NOT NULL FROM company.runtime_profile_list(:'org')",
            ],
            &[("org", org)],
        )
        .map_err(|_| ())?;
    let mut rows = Vec::new();
    for row in last_rows(results) {
        let item = ProfileRow {
            org: cell(&row, 0),
            profile: cell(&row, 1),
            platform: cell(&row, 2),
            active: cell(&row, 3) == "active",
            member: cell(&row, 4),
            project_user: cell(&row, 5),
            member_active: cell(&row, 6) == "active",
            assistant_active: cell(&row, 7) == "t",
            token_hash: Some(cell(&row, 8)).filter(|h| h.len() == 64),
            token_bound: cell(&row, 9) == "t",
            token_used: cell(&row, 10) == "t",
            synced: cell(&row, 11) == "t",
        };
        if !profile_ok(&item.profile) || !platform_ok(&item.platform) {
            return Err(());
        }
        rows.push(item);
    }
    Ok(rows)
}

/// One credential the sync may export: provider and its short-lived access token.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Credential {
    pub provider: String,
    pub access_token: String,
    pub expires_at: i64,
}

fn now_seconds() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| i64::try_from(d.as_secs()).unwrap_or(i64::MAX))
        .unwrap_or(0)
}

fn hex_decode(text: &str) -> Option<Vec<u8>> {
    if !text.len().is_multiple_of(2) {
        return None;
    }
    (0..text.len())
        .step_by(2)
        .map(|i| u8::from_str_radix(text.get(i..i + 2)?, 16).ok())
        .collect()
}

/// A value that can stand in a dotenv line unquoted: printable ASCII, no space, `#`, quote or
/// backslash, at most 8 KiB.
fn env_value_ok(value: &str) -> bool {
    !value.is_empty()
        && value.len() <= 8192
        && value.bytes().all(|b| {
            b.is_ascii_graphic() && !matches!(b, b'#' | b'"' | b'\'' | b'\\' | b'`' | b'$')
        })
}

/// The exportable part of an opened envelope: `{"access_token": str, "expires_at": int}`.
/// Anything else (a refresh token alone, an organization secret, a token without an expiry,
/// or one living longer than `max_ttl`) stays in the Vault.
pub fn exportable(plaintext: &[u8], now: i64, max_ttl: i64) -> Option<(String, i64)> {
    let value: Value = serde_json::from_slice(plaintext).ok()?;
    let token = value.get("access_token")?.as_str()?;
    let expires_at = value.get("expires_at")?.as_i64()?;
    if !env_value_ok(token) || expires_at - now < MIN_REMAINING || expires_at - now > max_ttl {
        return None;
    }
    Some((token.to_owned(), expires_at))
}

/// Envelopes as rows: (provider, key version, ciphertext hex, nonce hex).
/// (provider, key version, ciphertext hex, nonce hex, secret id)
type Envelope = (String, i64, String, String, String);

fn member_envelopes(
    db: &Db,
    request_id: &str,
    org: &str,
    member: &str,
) -> Result<Vec<Envelope>, ()> {
    let results = db
        .run(
            Some(request_id),
            &[
                "SELECT set_config('company.org_id', :'org', false), \
                 set_config('company.member_id', :'member', false)",
                "SELECT s.provider, s.key_version, encode(s.ciphertext, 'hex'), \
                 encode(s.nonce, 'hex'), s.id FROM company.secrets s \
                 WHERE s.state = 'active' AND s.owner_id = :'member'::uuid \
                 AND s.purpose = 'oauth_delegation' AND EXISTS (SELECT 1 \
                 FROM company.integration_delegations d WHERE d.org_id = s.org_id \
                 AND d.secret_id = s.id AND d.member_id = s.owner_id AND d.state = 'active' \
                 AND (SELECT x.decision FROM company.delegation_use_decision(d.id) x) = 'allow') \
                 ORDER BY s.provider",
            ],
            &[("org", org), ("member", member)],
        )
        .map_err(|_| ())?;
    let mut out = Vec::new();
    for row in last_rows(results) {
        let version = cell(&row, 1).parse::<i64>().map_err(|_| ())?;
        out.push((
            cell(&row, 0),
            version,
            cell(&row, 2),
            cell(&row, 3),
            cell(&row, 4),
        ));
    }
    Ok(out)
}

/// The member's exportable credentials, opened with the member's own binding. With `renew`
/// (the sync, never the read-back), an expired or expiring access token whose envelope holds a
/// refresh token is renewed at the provider (R5 OAuth client settings) and the member's Vault
/// row rotated, so the profile again gets a fresh short-lived token; the refresh token itself
/// stays in the Vault.
fn member_credentials(
    settings: &Settings,
    db: &Db,
    request_id: &str,
    row: &ProfileRow,
    now: i64,
    renew: bool,
) -> Result<Vec<Credential>, ()> {
    let envelopes = member_envelopes(db, request_id, &row.org, &row.member)?;
    if envelopes.is_empty() {
        return Ok(Vec::new());
    }
    let keys = crate::vault::load_keys(settings.env_file.as_bytes()).map_err(|_| ())?;
    let mut out: Vec<Credential> = Vec::new();
    for (provider, version, ciphertext, nonce, secret_id) in envelopes {
        let (Some(key), Some(ciphertext), Some(nonce)) = (
            keys.get(&version),
            hex_decode(&ciphertext),
            hex_decode(&nonce),
        ) else {
            continue;
        };
        let Ok(plaintext) = crate::vault::open_envelope(
            &ciphertext,
            &nonce,
            key,
            [&row.org, &row.member, &provider, PURPOSE],
            version,
        ) else {
            continue;
        };
        let plaintext = match exportable(&plaintext, now, settings.max_ttl) {
            None if renew => renewed(
                settings, db, request_id, row, &provider, &secret_id, &plaintext, now,
            )
            .unwrap_or(plaintext),
            _ => plaintext,
        };
        if let Some((access_token, expires_at)) = exportable(&plaintext, now, settings.max_ttl)
            && env_name_part(&provider).is_some()
        {
            out.push(Credential {
                provider,
                access_token,
                expires_at,
            });
        }
    }
    Ok(out)
}

/// Renew an expiring access token with the envelope's refresh token and rotate the Vault row
/// (`rotate_personal_secret` in the member's session). Returns the new plaintext.
#[allow(clippy::too_many_arguments)]
fn renewed(
    settings: &Settings,
    db: &Db,
    request_id: &str,
    row: &ProfileRow,
    provider: &str,
    secret_id: &str,
    plaintext: &[u8],
    now: i64,
) -> Option<Vec<u8>> {
    use super::oauth;
    let value: Value = serde_json::from_slice(plaintext).ok()?;
    let refresh_token = value.get("refresh_token")?.as_str()?;
    let expires_at = value.get("expires_at").and_then(Value::as_i64).unwrap_or(0);
    if refresh_token.is_empty() || expires_at - now >= MIN_REMAINING {
        return None;
    }
    let (_workspace, tenant, _redirect, _scopes) =
        oauth::app(db, request_id, &row.org, &row.member, provider)?;
    let conf = oauth::provider_conf(&settings.env, provider, &tenant)?;
    let tokens = oauth::refresh(&conf, refresh_token)?;
    let sealed = oauth::seal(&settings.env, &tokens, &row.org, &row.member, provider)?;
    let version = sealed.2.to_string();
    let results = db
        .run(
            Some(request_id),
            &[
                oauth::SESSION_CONTEXT,
                "SELECT decision FROM company.rotate_personal_secret(:'secret'::uuid, \
                 decode(:'ct', 'hex'), decode(:'nonce', 'hex'), :'version'::integer)",
            ],
            &[
                ("org", &row.org),
                ("member", &row.member),
                ("secret", secret_id),
                ("ct", &sealed.0),
                ("nonce", &sealed.1),
                ("version", &version),
            ],
        )
        .ok()?;
    (last_rows(results).first().map(|r| cell(r, 0)).as_deref() == Some("rotated"))
        .then(|| tokens.plaintext())
}

// --- profile .env managed block -----------------------------------------------------------

/// `google_workspace` → `GOOGLE_WORKSPACE`.
pub fn env_name_part(provider: &str) -> Option<String> {
    let part: String = provider
        .chars()
        .map(|c| match c {
            'a'..='z' => c.to_ascii_uppercase(),
            'A'..='Z' | '0'..='9' => c,
            _ => '_',
        })
        .collect();
    (!part.is_empty() && part.len() <= 48 && part.starts_with(|c: char| c.is_ascii_uppercase()))
        .then_some(part)
}

/// The managed block: the profile name for the plugin, the R4 LLM gateway key (the profile's
/// governance token) and one access token + expiry per provider.
pub fn managed_lines(
    profile: &str,
    gateway_key: Option<&str>,
    credentials: &[Credential],
) -> Vec<String> {
    let mut lines = vec![format!("OAOS_GOVERNANCE_PROFILE={profile}")];
    if let Some(token) = gateway_key {
        lines.push(format!("{GATEWAY_KEY}={token}"));
    }
    for credential in credentials {
        if let Some(part) = env_name_part(&credential.provider) {
            lines.push(format!(
                "OAOS_CRED_{part}_ACCESS_TOKEN={}",
                credential.access_token
            ));
            lines.push(format!(
                "OAOS_CRED_{part}_EXPIRES_AT={}",
                credential.expires_at
            ));
        }
    }
    lines
}

/// Keys only the managed block may set; a copy outside it is removed too.
fn managed_key(line: &str) -> bool {
    let name = line.trim_start().split('=').next().unwrap_or("");
    let name = name.strip_prefix("export ").unwrap_or(name).trim();
    name == "OAOS_GOVERNANCE_PROFILE"
        || name == "OAOS_GOVERNANCE_TOKEN"
        || name == GATEWAY_KEY
        || name.starts_with("OAOS_CRED_")
}

/// Replace the managed block of `text` with `block` (empty: remove it). Returns the new text
/// and the number of lines removed from the old block and outside it.
pub fn replace_block(text: &str, block: &[String]) -> (String, usize) {
    let mut kept: Vec<&str> = Vec::new();
    let mut removed = 0;
    let mut inside = false;
    for line in text.lines() {
        if line == BEGIN_MARK {
            inside = true;
            continue;
        }
        if line == END_MARK && inside {
            inside = false;
            continue;
        }
        if inside {
            removed += 1;
            continue;
        }
        if managed_key(line) {
            removed += 1;
            continue;
        }
        kept.push(line);
    }
    while kept.last().is_some_and(|l| l.trim().is_empty()) {
        kept.pop();
    }
    let mut out = kept.join("\n");
    if !out.is_empty() {
        out.push('\n');
    }
    if !block.is_empty() {
        out.push_str(BEGIN_MARK);
        out.push('\n');
        for line in block {
            out.push_str(line);
            out.push('\n');
        }
        out.push_str(END_MARK);
        out.push('\n');
    }
    (out, removed)
}

fn uid() -> u32 {
    rustix::process::getuid().as_raw()
}

/// A directory of this account that is not group/world writable.
fn own_dir(dir: &Path) -> bool {
    std::fs::symlink_metadata(dir)
        .is_ok_and(|m| m.is_dir() && m.uid() == uid() && m.mode() & 0o022 == 0)
}

fn read_env(path: &Path) -> Result<String, &'static str> {
    match std::fs::symlink_metadata(path) {
        Ok(meta) => {
            if !meta.file_type().is_file() || meta.uid() != uid() {
                return Err("profile .env is not a regular file of this account");
            }
            let mut text = String::new();
            std::fs::File::open(path)
                .and_then(|mut f| f.read_to_string(&mut text))
                .map_err(|_| "cannot read the profile .env")?;
            Ok(text)
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(String::new()),
        Err(_) => Err("cannot read the profile .env"),
    }
}

/// Atomic 0600 write next to `path` (temp file, fsync, rename).
fn write_private(path: &Path, text: &str) -> Result<(), &'static str> {
    let dir = path.parent().ok_or("no directory")?;
    let suffix = uuid4().ok_or("random source failed")?;
    let temp = dir.join(format!(".env.{suffix}.tmp"));
    let mut file = std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .custom_flags(rustix::fs::OFlags::NOFOLLOW.bits() as i32)
        .open(&temp)
        .map_err(|_| "cannot create the profile .env")?;
    let written = file
        .write_all(text.as_bytes())
        .and_then(|()| file.sync_all());
    drop(file);
    if written.is_err() || std::fs::rename(&temp, path).is_err() {
        let _ = std::fs::remove_file(&temp);
        return Err("cannot write the profile .env");
    }
    Ok(())
}

/// Write (or clear) the managed block of `<profile_dir>/.env`. Returns lines removed.
fn update_env(profile_dir: &Path, block: &[String]) -> Result<usize, &'static str> {
    if !own_dir(profile_dir) {
        return Err(
            "profile directory must belong to this account and not be group/world writable",
        );
    }
    let path = profile_dir.join(".env");
    let old = read_env(&path)?;
    let (new, removed) = replace_block(&old, block);
    if new != old || std::fs::metadata(&path).is_ok_and(|m| m.mode() & 0o077 != 0) {
        write_private(&path, &new)?;
    }
    Ok(removed)
}

// --- Hermes CLI ---------------------------------------------------------------------------

/// Run the Hermes CLI with `HERMES_HOME` = the Hermes root; stdout on success. Output is not
/// printed (the caller reports by class).
fn hermes(settings: &Settings, args: &[&str]) -> Result<String, ()> {
    let mut command = Command::new(&settings.hermes_bin);
    command
        .args(args)
        .env("HERMES_HOME", &settings.hermes_home)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null());
    if let Some(home) = non_empty(&settings.env, "HOME") {
        command.env("HOME", home);
    }
    let mut child = command.spawn().map_err(|_| ())?;
    let mut stdout = child.stdout.take().ok_or(())?;
    let reader = std::thread::spawn(move || {
        let mut out = Vec::new();
        let _ = stdout.read_to_end(&mut out);
        out
    });
    let started = Instant::now();
    let status = loop {
        match child.try_wait() {
            Ok(Some(status)) => break status,
            Ok(None) if started.elapsed() < HERMES_TIMEOUT => {
                std::thread::sleep(Duration::from_millis(50));
            }
            _ => {
                let _ = child.kill();
                let _ = child.wait();
                return Err(());
            }
        }
    };
    let out = reader.join().map_err(|_| ())?;
    if !status.success() {
        return Err(());
    }
    Ok(String::from_utf8_lossy(&out).into_owned())
}

/// The last JSON line of a `hermes config get KEY --json` answer.
fn config_get(settings: &Settings, key: &str) -> Result<Value, ()> {
    let out = hermes(settings, &["config", "get", key, "--json"])?;
    let line = out
        .lines()
        .rev()
        .find(|l| !l.trim().is_empty())
        .unwrap_or("null");
    serde_json::from_str(line.trim()).map_err(|_| ())
}

/// `gateway.profile_routes` with this profile's route set (or removed when `route` is None):
/// every route OAOS wrote for the profile name, and any route for the same member on the same
/// platform, is replaced.
pub fn merge_routes(
    current: &Value,
    profile: &str,
    platform: &str,
    user_id: &str,
    add: bool,
) -> Option<Value> {
    let list = match current {
        Value::Null => Vec::new(),
        Value::Array(items) => items.clone(),
        _ => return None,
    };
    let name = format!("{ROUTE_PREFIX}{profile}");
    let mut out: Vec<Value> = list
        .into_iter()
        .filter(|route| {
            let field = |k: &str| route.get(k).and_then(Value::as_str).unwrap_or("");
            let ours = field("name") == name
                || (field("name").starts_with(ROUTE_PREFIX) && field("profile") == profile);
            let same_member = field("platform") == platform
                && field("user_id") == user_id
                && route.get("chat_id").is_none()
                && route.get("guild_id").is_none()
                && route.get("thread_id").is_none();
            !(ours || same_member)
        })
        .collect();
    if add {
        out.push(json!({
            "name": name,
            "platform": platform,
            "user_id": user_id,
            "profile": profile,
        }));
    }
    Some(Value::Array(out))
}

fn route_present(current: &Value, profile: &str, platform: &str, user_id: &str) -> bool {
    current.as_array().is_some_and(|items| {
        items.iter().any(|r| {
            let field = |k: &str| r.get(k).and_then(Value::as_str).unwrap_or("");
            field("name") == format!("{ROUTE_PREFIX}{profile}")
                && field("platform") == platform
                && field("user_id") == user_id
                && field("profile") == profile
                && r.get("enabled").is_none_or(|e| e.as_bool() != Some(false))
        })
    })
}

fn route_absent(current: &Value, profile: &str) -> bool {
    current.as_array().is_none_or(|items| {
        !items
            .iter()
            .any(|r| r.get("profile").and_then(Value::as_str) == Some(profile))
    })
}

/// Set or remove the route; `Ok(true)` when the configuration changed.
fn set_route(settings: &Settings, row: &ProfileRow, add: bool) -> Result<bool, &'static str> {
    let current = config_get(settings, "gateway.profile_routes")
        .map_err(|()| "cannot read profile routes")?;
    let merged = merge_routes(
        &current,
        &row.profile,
        &row.platform,
        &row.project_user,
        add,
    )
    .ok_or("gateway.profile_routes is not a list")?;
    if merged == current || (merged == json!([]) && current.is_null()) {
        return Ok(false);
    }
    let text = serde_json::to_string(&merged).map_err(|_| "cannot encode routes")?;
    hermes(
        settings,
        &["config", "set", "gateway.profile_routes", &text],
    )
    .map_err(|()| "cannot write profile routes")?;
    let after = config_get(settings, "gateway.profile_routes")
        .map_err(|()| "cannot read profile routes")?;
    let ok = if add {
        route_present(&after, &row.profile, &row.platform, &row.project_user)
    } else {
        route_absent(&after, &row.profile)
    };
    if !ok {
        return Err("profile route read-back failed");
    }
    if add && config_get(settings, "gateway.multiplex_profiles").ok() != Some(Value::Bool(true)) {
        hermes(
            settings,
            &["config", "set", "gateway.multiplex_profiles", "true"],
        )
        .map_err(|()| "cannot enable gateway.multiplex_profiles")?;
    }
    Ok(true)
}

/// Point the profile's model provider at the Company LLM gateway (documented Hermes custom
/// endpoint keys) and read it back.
fn set_provider(settings: &Settings, profile: &str, url: &str) -> Result<(), &'static str> {
    for (key, value) in [
        ("model.provider", "custom"),
        ("model.base_url", url),
        ("model.key_env", GATEWAY_KEY),
        ("model.default", ROUTED_MODEL),
    ] {
        hermes(settings, &["-p", profile, "config", "set", key, value])
            .map_err(|()| "hermes config set failed")?;
    }
    if !provider_ok(settings, profile, url) {
        return Err("provider read-back failed");
    }
    Ok(())
}

fn provider_ok(settings: &Settings, profile: &str, url: &str) -> bool {
    let get = |key: &str| {
        hermes(settings, &["-p", profile, "config", "get", key, "--json"])
            .ok()
            .and_then(|out| {
                let line = out
                    .lines()
                    .rev()
                    .find(|l| !l.trim().is_empty())?
                    .trim()
                    .to_owned();
                serde_json::from_str::<Value>(&line).ok()
            })
    };
    get("model.provider") == Some(json!("custom"))
        && get("model.base_url") == Some(json!(url))
        && get("model.key_env") == Some(json!(GATEWAY_KEY))
}

// --- plugin and token -----------------------------------------------------------------------

fn plugin_script(settings: &Settings) -> PathBuf {
    settings.plugin_dir.join("install.sh")
}

fn plugin_run(settings: &Settings, args: &[&std::ffi::OsStr]) -> bool {
    Command::new("bash")
        .arg(plugin_script(settings))
        .args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .is_ok_and(|s| s.success())
}

fn plugin_install(settings: &Settings, profile: &str) -> Result<(), &'static str> {
    let dir = settings.profile_dir(profile);
    if !plugin_run(settings, &[dir.as_os_str()]) {
        return Err("pinned plugin install failed");
    }
    hermes(settings, &["-p", profile, "plugins", "enable", PLUGIN])
        .map_err(|()| "hermes plugins enable failed")?;
    if !plugin_run(settings, &["--check".as_ref(), dir.as_os_str()]) {
        return Err("pinned plugin read-back failed");
    }
    Ok(())
}

fn plugin_ok(settings: &Settings, profile: &str) -> bool {
    let dir = settings.profile_dir(profile);
    plugin_run(settings, &["--check".as_ref(), dir.as_os_str()])
}

/// The token file holds the live, member-bound token of this profile (SHA-256 match), 0600.
fn token_file_ok(settings: &Settings, row: &ProfileRow) -> bool {
    let path = settings.profile_dir(&row.profile).join(TOKEN_FILE);
    let Ok(meta) = std::fs::symlink_metadata(&path) else {
        return false;
    };
    if !meta.file_type().is_file() || meta.uid() != uid() || meta.mode() & 0o077 != 0 {
        return false;
    }
    let Ok(text) = std::fs::read_to_string(&path) else {
        return false;
    };
    let token = text.trim();
    row.token_bound
        && row.token_hash.as_deref().is_some_and(|hash| {
            super::governance::token_ok(token) && super::util::ct_eq(&sha256_hex(token), hash)
        })
}

fn read_token(settings: &Settings, profile: &str) -> Option<String> {
    let text = std::fs::read_to_string(settings.profile_dir(profile).join(TOKEN_FILE)).ok()?;
    let token = text.trim().to_owned();
    super::governance::token_ok(&token).then_some(token)
}

fn issue_token(
    settings: &Settings,
    db: &Db,
    request_id: &str,
    row: &ProfileRow,
) -> Result<(), &'static str> {
    let token = token_urlsafe().ok_or("random source failed")?;
    let results = db
        .run(
            Some(request_id),
            &[
                "SELECT decision FROM company.governance_issue_token(:'org', :'profile', \
               :'member', :'hash')",
            ],
            &[
                ("org", &settings.org),
                ("profile", &row.profile),
                ("member", &row.project_user),
                ("hash", &sha256_hex(&token)),
            ],
        )
        .map_err(|_| "database call failed")?;
    if last_rows(results).first().map(|r| cell(r, 0)).as_deref() != Some("issued") {
        return Err("token issue was refused");
    }
    let out = settings.profile_dir(&row.profile).join(TOKEN_FILE);
    if let Err(message) = write_token(&out, &token) {
        let _ = db.run(
            Some(request_id),
            &["SELECT decision FROM company.governance_revoke_token(:'org', :'profile')"],
            &[("org", &settings.org), ("profile", &row.profile)],
        );
        return Err(message);
    }
    Ok(())
}

fn remove_token_file(settings: &Settings, profile: &str) -> bool {
    let path = settings.profile_dir(profile).join(TOKEN_FILE);
    match std::fs::symlink_metadata(&path) {
        Ok(meta) if meta.uid() == uid() && !meta.is_dir() => std::fs::remove_file(&path).is_ok(),
        Ok(_) => false,
        Err(_) => true,
    }
}

// --- commands -----------------------------------------------------------------------------

pub fn main(args: &[OsString]) -> i32 {
    let (Some(command), Some(env_file)) = (args.first().and_then(|a| a.to_str()), args.get(1))
    else {
        if matches!(args.first().and_then(|a| a.to_str()), Some("--help" | "-h")) {
            print!("{USAGE}");
            return 0;
        }
        eprint!("{USAGE}");
        return 1;
    };
    let Some(options) = parse(&args[2..]) else {
        eprint!("{USAGE}");
        return 1;
    };
    let allowed = match command {
        "provision" => options.member.is_some(),
        "revoke" => {
            options.profile.is_some() && options.member.is_none() && options.platform.is_none()
        }
        "sync" | "check" | "list" => {
            options.member.is_none() && options.profile.is_none() && options.platform.is_none()
        }
        _ => false,
    };
    if !allowed {
        eprint!("{USAGE}");
        return 1;
    }
    let settings = match Settings::load(env_file, options.org.clone()) {
        Ok(settings) => settings,
        Err((code, message)) => {
            eprintln!("{message}");
            return code;
        }
    };
    let db = Db::from_env(&settings.env);
    let Some(request_id) = uuid4() else {
        eprintln!("Random source failed.");
        return 3;
    };
    match command {
        "provision" => provision(&settings, &db, &request_id, &options),
        "revoke" => revoke(
            &settings,
            &db,
            &request_id,
            options.profile.as_deref().unwrap_or(""),
        ),
        "sync" => sync(&settings, &db, &request_id),
        "check" => check(&settings, &db, &request_id),
        _ => list(&settings, &db, &request_id),
    }
}

fn blocked_db() -> i32 {
    eprintln!("BLOCKED: Company database call failed.");
    3
}

fn provision(settings: &Settings, db: &Db, request_id: &str, options: &Options) -> i32 {
    let member = options.member.as_deref().unwrap_or("");
    let platform = options.platform.as_deref().unwrap_or("mattermost");
    let profile = match options.profile.clone() {
        Some(name) => Some(name),
        None => default_profile_name(member),
    };
    let Some(profile) = profile.filter(|p| profile_ok(p) && p != "default") else {
        eprintln!("Profile name is invalid.");
        return 1;
    };
    if !actor_ok(member) || !platform_ok(platform) {
        eprintln!("Member ID or platform is invalid.");
        return 1;
    }
    let decision = match db.run(
        Some(request_id),
        &[
            "SELECT decision FROM company.runtime_profile_register(:'org', :'member', \
           :'profile', :'platform')",
        ],
        &[
            ("org", &settings.org),
            ("member", member),
            ("profile", &profile),
            ("platform", platform),
        ],
    ) {
        Ok(results) => last_rows(results)
            .first()
            .map(|r| cell(r, 0))
            .unwrap_or_default(),
        Err(_) => return blocked_db(),
    };
    match decision.as_str() {
        "registered" | "existing" => {}
        "unknown_org" => {
            eprintln!(
                "BLOCKED: organization {} is not active in the Company database.",
                settings.org
            );
            return 3;
        }
        "unregistered" => {
            eprintln!(
                "BLOCKED: the member is not an active member of {}.",
                settings.org
            );
            return 3;
        }
        "conflict" => {
            eprintln!(
                "Profile {profile} or this member already has another live profile; revoke it first."
            );
            return 1;
        }
        _ => {
            eprintln!("Profile registration was refused.");
            return 1;
        }
    }
    let dir = settings.profile_dir(&profile);
    if std::fs::symlink_metadata(&dir).is_err()
        && hermes(
            settings,
            &[
                "profile",
                "create",
                &profile,
                "--no-alias",
                "--no-credentials",
            ],
        )
        .is_err()
    {
        eprintln!("hermes profile create {profile} failed.");
        return 1;
    }
    // Hermes creates the directory with the account umask (Ubuntu: 0002); the profile holds
    // the token file and the member's credentials, so it is private to this account.
    if std::fs::symlink_metadata(&dir).is_ok_and(|m| m.is_dir() && m.uid() == uid()) {
        use std::os::unix::fs::PermissionsExt as _;
        let _ = std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o700));
    }
    if !own_dir(&dir) {
        eprintln!(
            "Profile directory of {profile} must belong to this account and not be group/world writable."
        );
        return 1;
    }
    let Ok(rows) = list_rows(db, request_id, &settings.org) else {
        return blocked_db();
    };
    let Some(row) = rows.into_iter().find(|r| r.profile == profile && r.active) else {
        return blocked_db();
    };
    if !token_file_ok(settings, &row)
        && let Err(message) = issue_token(settings, db, request_id, &row)
    {
        eprintln!("Governance token for {profile}: {message}.");
        return 1;
    }
    if let Err(message) = plugin_install(settings, &profile) {
        eprintln!("{PLUGIN} for {profile}: {message}.");
        return 1;
    }
    if let Some(url) = &settings.llm_gateway
        && let Err(message) = set_provider(settings, &profile, url)
    {
        eprintln!("LLM gateway provider for {profile}: {message}.");
        return 1;
    }
    match set_route(settings, &row, true) {
        Ok(_) => {}
        Err(message) => {
            eprintln!("Route for {profile}: {message}.");
            return 1;
        }
    }
    println!(
        "Profile {profile} {} for one member on {platform}: pinned {PLUGIN}, member-bound token (0600 file), route.",
        if decision == "registered" {
            "provisioned"
        } else {
            "confirmed"
        }
    );
    sync(settings, db, request_id)
}

fn revoke(settings: &Settings, db: &Db, request_id: &str, profile: &str) -> i32 {
    if !profile_ok(profile) {
        eprintln!("Profile name is invalid.");
        return 1;
    }
    let Ok(before) = list_rows(db, request_id, &settings.org) else {
        return blocked_db();
    };
    let decision = match db.run(
        Some(request_id),
        &["SELECT decision FROM company.runtime_profile_revoke(:'org', :'profile')"],
        &[("org", &settings.org), ("profile", profile)],
    ) {
        Ok(results) => last_rows(results)
            .first()
            .map(|r| cell(r, 0))
            .unwrap_or_default(),
        Err(_) => return blocked_db(),
    };
    match decision.as_str() {
        "revoked" | "not_found" => {}
        "unknown_org" => {
            eprintln!(
                "BLOCKED: organization {} is not in the Company database.",
                settings.org
            );
            return 3;
        }
        _ => {
            eprintln!("Profile revocation was refused.");
            return 1;
        }
    }
    let mut code = 0;
    if let Some(row) = before.iter().find(|r| r.profile == profile)
        && let Err(message) = clear_profile(settings, row)
    {
        eprintln!("Profile {profile}: {message}.");
        code = 1;
    }
    if code == 0 {
        println!(
            "Profile {profile} revoked: governance token revoked, credentials, token file and route removed."
        );
    }
    code
}

/// Remove the managed block, the token file and the route of a profile that is not live.
fn clear_profile(settings: &Settings, row: &ProfileRow) -> Result<usize, &'static str> {
    let dir = settings.profile_dir(&row.profile);
    let mut removed = 0;
    if std::fs::symlink_metadata(&dir).is_ok() {
        removed = update_env(&dir, &[])?;
        if !remove_token_file(settings, &row.profile) {
            return Err("cannot remove the token file");
        }
    }
    set_route(settings, row, false)?;
    Ok(removed)
}

fn sync(settings: &Settings, db: &Db, request_id: &str) -> i32 {
    let Ok(rows) = list_rows(db, request_id, &settings.org) else {
        return blocked_db();
    };
    let now = now_seconds();
    let (mut live, mut cleared, mut failed) = (0, 0, 0);
    for row in &rows {
        if !row.live() {
            match clear_profile(settings, row) {
                Ok(_) => cleared += 1,
                Err(message) => {
                    eprintln!("Profile {}: {message}.", row.profile);
                    failed += 1;
                }
            }
            continue;
        }
        let dir = settings.profile_dir(&row.profile);
        let credentials = if row.assistant_active {
            match member_credentials(settings, db, request_id, row, now, true) {
                Ok(c) => c,
                Err(()) => return blocked_db(),
            }
        } else {
            Vec::new()
        };
        let gateway_token =
            read_token(settings, &row.profile).filter(|_| token_file_ok(settings, row));
        let gateway_key = settings.llm_gateway.as_ref().and(gateway_token.as_deref());
        let block = managed_lines(&row.profile, gateway_key, &credentials);
        match update_env(&dir, &block) {
            Ok(removed) => {
                let written = i32::try_from(credentials.len()).unwrap_or(64);
                let removed = i32::try_from(removed).unwrap_or(1024).min(1024);
                let _ = db.run(
                    Some(request_id),
                    &["SELECT company.runtime_profile_synced(:'org', :'profile', \
                       :'written'::integer, :'removed'::integer)"],
                    &[
                        ("org", &settings.org),
                        ("profile", &row.profile),
                        ("written", &written.to_string()),
                        ("removed", &removed.to_string()),
                    ],
                );
                live += 1;
            }
            Err(message) => {
                eprintln!("Profile {}: {message}.", row.profile);
                failed += 1;
            }
        }
    }
    println!(
        "Profile sync: {live} live profile(s) written, {cleared} revoked profile(s) cleared, {failed} failed."
    );
    i32::from(failed > 0)
}

/// File-level read-back. Every live profile: directory and 0600 `.env` of this account, the
/// managed block holds only this member's tokens (no other member's token value anywhere in the
/// file), none expired, a live member-bound token in a 0600 file, the pinned plugin and the
/// route. Every revoked profile: no managed block, no token file, no route.
fn check(settings: &Settings, db: &Db, request_id: &str) -> i32 {
    let Ok(rows) = list_rows(db, request_id, &settings.org) else {
        return blocked_db();
    };
    let now = now_seconds();
    let Ok(routes) = config_get(settings, "gateway.profile_routes") else {
        eprintln!("BLOCKED: cannot read gateway.profile_routes with the Hermes CLI.");
        return 3;
    };
    // Every live member's exportable tokens, to look for them in other members' files.
    let mut tokens: BTreeMap<String, Vec<String>> = BTreeMap::new();
    for row in rows.iter().filter(|r| r.live() && r.assistant_active) {
        let Ok(creds) = member_credentials(settings, db, request_id, row, now, false) else {
            return blocked_db();
        };
        tokens.insert(
            row.member.clone(),
            creds.into_iter().map(|c| c.access_token).collect(),
        );
    }
    let mut failures = 0;
    for row in &rows {
        let dir = settings.profile_dir(&row.profile);
        let env = read_env(&dir.join(".env")).unwrap_or_else(|_| "\u{0}".to_owned());
        let other_token = tokens
            .iter()
            .filter(|(member, _)| **member != row.member)
            .flat_map(|(_, values)| values)
            .any(|value| env.contains(value.as_str()));
        let reason = if row.live() {
            let env_meta_ok = std::fs::symlink_metadata(dir.join(".env"))
                .is_ok_and(|m| m.is_file() && m.uid() == uid() && m.mode() & 0o077 == 0);
            let expired = env.lines().any(|line| {
                line.strip_prefix("OAOS_CRED_")
                    .and_then(|rest| rest.split_once("_EXPIRES_AT="))
                    .is_some_and(|(_, at)| at.parse::<i64>().map_or(true, |at| at <= now))
            });
            if !own_dir(&dir) || !env_meta_ok {
                Some("profile directory or .env")
            } else if !env.lines().any(|l| l == BEGIN_MARK) {
                Some("managed block missing (run sync)")
            } else if other_token {
                Some("another member's credential")
            } else if expired {
                Some("expired credential")
            } else if !token_file_ok(settings, row) {
                Some("governance token")
            } else if !plugin_ok(settings, &row.profile) {
                Some("pinned plugin")
            } else if !route_present(&routes, &row.profile, &row.platform, &row.project_user) {
                Some("route")
            } else if let Some(url) = &settings.llm_gateway
                && (!gateway_key_ok(&env, row) || !provider_ok(settings, &row.profile, url))
            {
                Some("LLM gateway provider")
            } else {
                None
            }
        } else if env.lines().any(|l| l == BEGIN_MARK || managed_key(l)) || other_token {
            Some("credentials left after revocation")
        } else if dir.join(TOKEN_FILE).exists() {
            Some("token file left after revocation")
        } else if !route_absent(&routes, &row.profile) {
            Some("route left after revocation")
        } else {
            None
        };
        let state = if row.live() { "live" } else { "revoked" };
        match reason {
            None => println!("{:<30} {state:<8} PASS", row.profile),
            Some(why) => {
                println!("{:<30} {state:<8} FAIL ({why})", row.profile);
                failures += 1;
            }
        }
    }
    let live = rows.iter().filter(|r| r.live()).count();
    let used = rows
        .iter()
        .filter(|r| r.live() && r.token_used && r.token_bound)
        .count();
    println!("Profiles: live={live} used={used} failed={failures}");
    i32::from(failures > 0)
}

/// The managed `OAOS_LLM_GATEWAY_KEY` is the profile's live member-bound token.
fn gateway_key_ok(env: &str, row: &ProfileRow) -> bool {
    let prefix = format!("{GATEWAY_KEY}=");
    let values: Vec<&str> = env
        .lines()
        .filter_map(|l| l.strip_prefix(&prefix))
        .collect();
    values.len() == 1
        && row.token_bound
        && row
            .token_hash
            .as_deref()
            .is_some_and(|hash| super::util::ct_eq(&sha256_hex(values[0]), hash))
}

fn list(settings: &Settings, db: &Db, request_id: &str) -> i32 {
    let Ok(rows) = list_rows(db, request_id, &settings.org) else {
        return blocked_db();
    };
    println!("profile\tplatform\tmember\tstate\tmember_state\ttoken\tsynced");
    for row in rows {
        println!(
            "{}\t{}\t{}\t{}\t{}\t{}\t{}",
            row.profile,
            row.platform,
            row.project_user,
            if row.active { "active" } else { "revoked" },
            if row.member_active {
                "active"
            } else {
                "inactive"
            },
            match (&row.token_hash, row.token_bound, row.token_used) {
                (Some(_), true, true) => "bound,used",
                (Some(_), true, false) => "bound",
                (Some(_), false, _) => "unbound",
                (None, _, _) => "-",
            },
            if row.synced { "yes" } else { "no" },
        );
    }
    0
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn default_names_follow_the_hermes_rule() {
        assert_eq!(
            default_profile_name("abcdefghijklmnopqrstuvwxyz").as_deref(),
            Some("oaos-abcdefghijklmnopqrstuvwxyz")
        );
        assert_eq!(
            default_profile_name("User.Name").as_deref(),
            Some("oaos-user-name")
        );
        let long = "a".repeat(128);
        assert_eq!(default_profile_name(&long).map(|n| n.len()), Some(64));
    }

    #[test]
    fn exportable_tokens_are_short_lived_access_tokens_only() {
        let now = 1_000_000;
        let ok = json!({"access_token": "ya29.abc-DEF_1", "expires_at": now + 3599, "refresh_token": "r"});
        assert_eq!(
            exportable(ok.to_string().as_bytes(), now, 7200),
            Some(("ya29.abc-DEF_1".to_owned(), now + 3599))
        );
        for bad in [
            json!({"refresh_token": "r", "expires_at": now + 100}),
            json!({"access_token": "t", "expires_at": now + 30}),
            json!({"access_token": "t", "expires_at": now - 1}),
            json!({"access_token": "t", "expires_at": now + 7201}),
            json!({"access_token": "t"}),
            json!({"access_token": "a b", "expires_at": now + 100}),
            json!({"access_token": "a#b", "expires_at": now + 100}),
            json!({"access_token": "a\nB=1", "expires_at": now + 100}),
        ] {
            assert_eq!(
                exportable(bad.to_string().as_bytes(), now, 7200),
                None,
                "{bad}"
            );
        }
        assert_eq!(exportable(b"raw secret", now, 7200), None);
    }

    #[test]
    fn managed_block_replaces_only_its_own_lines() {
        let old = "A=1\nOAOS_CRED_X_ACCESS_TOKEN=stale\n# keep\n".to_owned()
            + BEGIN_MARK
            + "\nOAOS_CRED_OLD_ACCESS_TOKEN=old\n"
            + END_MARK
            + "\nB=2\n";
        let creds = vec![Credential {
            provider: "google_workspace".into(),
            access_token: "tok".into(),
            expires_at: 5,
        }];
        let (new, removed) = replace_block(&old, &managed_lines("oaos-a", None, &creds));
        assert_eq!(removed, 2);
        assert_eq!(
            new,
            format!(
                "A=1\n# keep\nB=2\n{BEGIN_MARK}\nOAOS_GOVERNANCE_PROFILE=oaos-a\n\
                 OAOS_CRED_GOOGLE_WORKSPACE_ACCESS_TOKEN=tok\n\
                 OAOS_CRED_GOOGLE_WORKSPACE_EXPIRES_AT=5\n{END_MARK}\n"
            )
        );
        let (cleared, removed) = replace_block(&new, &[]);
        assert_eq!((cleared.as_str(), removed), ("A=1\n# keep\nB=2\n", 3));
        let (gw, removed) = replace_block(
            "OAOS_LLM_GATEWAY_KEY=old\n",
            &managed_lines("p", Some("T"), &[]),
        );
        assert!(gw.contains("OAOS_GOVERNANCE_PROFILE=p\nOAOS_LLM_GATEWAY_KEY=T\n") && removed == 1);
        assert!(
            gateway_url_ok("http://127.0.0.1:8766/v1")
                && gateway_url_ok("http://localhost:9000/v1/")
        );
        for bad in [
            "https://127.0.0.1:8766/v1",
            "http://10.0.0.1:8766/v1",
            "http://127.0.0.1:80/v1",
            "http://127.0.0.1:8766",
        ] {
            assert!(!gateway_url_ok(bad), "{bad}");
        }
    }

    #[test]
    fn routes_are_replaced_per_member_and_kept_otherwise() {
        let current = json!([
            {"name": "acme", "platform": "discord", "guild_id": "1", "profile": "acme"},
            {"name": "manual", "platform": "mattermost", "user_id": "u1", "profile": "old"},
            {"name": "oaos-company-oaos-u1", "platform": "mattermost", "user_id": "u0", "profile": "oaos-u1"},
            {"name": "chat", "platform": "mattermost", "user_id": "u1", "chat_id": "c", "profile": "x"}
        ]);
        let Some(merged) = merge_routes(&current, "oaos-u1", "mattermost", "u1", true) else {
            panic!("routes merge");
        };
        assert_eq!(
            merged,
            json!([
                {"name": "acme", "platform": "discord", "guild_id": "1", "profile": "acme"},
                {"name": "chat", "platform": "mattermost", "user_id": "u1", "chat_id": "c", "profile": "x"},
                {"name": "oaos-company-oaos-u1", "platform": "mattermost", "user_id": "u1", "profile": "oaos-u1"}
            ])
        );
        assert!(route_present(&merged, "oaos-u1", "mattermost", "u1"));
        let Some(removed) = merge_routes(&merged, "oaos-u1", "mattermost", "u1", false) else {
            panic!("routes remove");
        };
        assert!(route_absent(&removed, "oaos-u1"));
        assert_eq!(merge_routes(&json!({"a": 1}), "p", "m", "u", true), None);
        assert_eq!(
            merge_routes(&Value::Null, "p", "m", "u", false),
            Some(json!([]))
        );
    }

    #[test]
    fn env_names_and_values() {
        assert_eq!(
            env_name_part("google_workspace").as_deref(),
            Some("GOOGLE_WORKSPACE")
        );
        assert_eq!(
            env_name_part("microsoft_365").as_deref(),
            Some("MICROSOFT_365")
        );
        assert_eq!(env_name_part("9x"), None);
        assert!(env_value_ok("ya29.a0-AbC_d~e+f/g="));
        for bad in ["", "a b", "a$b", "a\"b", "a'b", "a\\b", "a`b", "é"] {
            assert!(!env_value_ok(bad), "{bad}");
        }
    }

    #[test]
    fn options_reject_repeats_and_unknown_flags() {
        let args = |v: &[&str]| v.iter().map(OsString::from).collect::<Vec<_>>();
        assert!(parse(&args(&["--member", "u", "--profile", "p"])).is_some());
        assert!(parse(&args(&["--member", "u", "--member", "v"])).is_none());
        assert!(parse(&args(&["--bogus", "u"])).is_none());
        assert!(parse(&args(&["--member"])).is_none());
    }
}
