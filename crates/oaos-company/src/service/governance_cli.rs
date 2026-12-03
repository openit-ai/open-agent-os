// SPDX-License-Identifier: BUSL-1.1
// Company edition: see LICENSE-COMPANY at the repository root.
//! `oaos-company governance issue|revoke|list` — per-profile service tokens of the ADR 0001
//! governance API (docs/spec/company-service.md §11.3).
//!
//! The Company EnvironmentFile (0600 in a 0700 directory, the same check as `vault`) supplies
//! the libpq settings on top of the process environment. A token is 32 random bytes
//! (URL-safe base64); PostgreSQL keeps its SHA-256 only. `issue` writes the token to a new
//! 0600 file (temp file + rename in the same directory, never a symlink) and prints only the
//! profile and binding, never the token.

use std::collections::HashMap;
use std::ffi::OsString;
use std::io::Write as _;
use std::os::unix::fs::{MetadataExt as _, OpenOptionsExt as _};
use std::path::{Path, PathBuf};

use super::db::{Db, Row};
use super::governance::{actor_ok, profile_ok};
use super::util::{sha256_hex, token_urlsafe, uuid4};

pub const USAGE: &str = "Usage:
  oaos-company governance issue ENV_FILE --profile NAME [--member PROJECT_USER_ID] --out FILE [--org SLUG]
  oaos-company governance revoke ENV_FILE --profile NAME [--org SLUG]
  oaos-company governance list ENV_FILE [--org SLUG]
";

struct Options {
    profile: Option<String>,
    member: Option<String>,
    out: Option<PathBuf>,
    org: Option<String>,
}

fn parse(args: &[OsString]) -> Option<Options> {
    let mut options = Options {
        profile: None,
        member: None,
        out: None,
        org: None,
    };
    let mut iter = args.iter();
    while let Some(flag) = iter.next() {
        let value = iter.next()?;
        match flag.to_str()? {
            "--profile" => options.profile = Some(value.to_str()?.to_owned()),
            "--member" => options.member = Some(value.to_str()?.to_owned()),
            "--out" => options.out = Some(PathBuf::from(value)),
            "--org" => options.org = Some(value.to_str()?.to_owned()),
            _ => return None,
        }
    }
    Some(options)
}

pub(crate) fn slug_ok(value: &str) -> bool {
    let bytes = value.as_bytes();
    (2..=63).contains(&bytes.len())
        && (bytes[0].is_ascii_lowercase() || bytes[0].is_ascii_digit())
        && bytes
            .iter()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || *b == b'-')
}

/// Process environment overlaid with the EnvironmentFile's `NAME=value` lines.
pub(crate) fn environment(env_file: &OsString) -> Result<HashMap<String, String>, String> {
    use std::os::unix::ffi::OsStrExt as _;
    let lines = crate::vault::secure_lines(env_file.as_bytes()).map_err(|e| e.to_string())?;
    let mut env: HashMap<String, String> = std::env::vars_os()
        .filter_map(|(k, v)| Some((k.into_string().ok()?, v.into_string().ok()?)))
        .collect();
    for line in lines {
        let line = line.trim_end_matches('\r');
        if line.starts_with('#') {
            continue;
        }
        if let Some((name, value)) = line.split_once('=')
            && !name.is_empty()
            && name.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_')
        {
            env.insert(name.to_owned(), value.to_owned());
        }
    }
    Ok(env)
}

fn first(results: Vec<Vec<Row>>) -> Row {
    results
        .into_iter()
        .last()
        .and_then(|rows| rows.into_iter().next())
        .unwrap_or_default()
}

fn cell(row: &Row, index: usize) -> String {
    row.get(index).cloned().flatten().unwrap_or_default()
}

/// Write `token\n` to a new 0600 file next to `out`, then rename it over `out`. `out` may be
/// replaced only when it is a regular file of this account (re-issue rotates the token file).
pub(crate) fn write_token(out: &Path, token: &str) -> Result<(), &'static str> {
    let uid = rustix::process::getuid().as_raw();
    let dir = match out.parent() {
        Some(p) if !p.as_os_str().is_empty() => p.to_path_buf(),
        _ => PathBuf::from("."),
    };
    let dir_meta = std::fs::metadata(&dir).map_err(|_| "token directory is missing")?;
    if !dir_meta.is_dir() || dir_meta.uid() != uid || dir_meta.mode() & 0o022 != 0 {
        return Err("token directory must belong to this account and not be group/world writable");
    }
    if let Ok(existing) = std::fs::symlink_metadata(out)
        && (!existing.file_type().is_file() || existing.uid() != uid)
    {
        return Err("token path is not a regular file of this account");
    }
    let name = out.file_name().ok_or("token path has no file name")?;
    let suffix = uuid4().ok_or("random source failed")?;
    let mut temp_name = OsString::from(".");
    temp_name.push(name);
    temp_name.push(format!(".{suffix}.tmp"));
    let temp = dir.join(temp_name);
    let mut file = std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .custom_flags(rustix::fs::OFlags::NOFOLLOW.bits() as i32)
        .open(&temp)
        .map_err(|_| "cannot create the token file")?;
    let written = file
        .write_all(format!("{token}\n").as_bytes())
        .and_then(|()| file.sync_all());
    drop(file);
    if written.is_err() || std::fs::rename(&temp, out).is_err() {
        let _ = std::fs::remove_file(&temp);
        return Err("cannot write the token file");
    }
    Ok(())
}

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
    let env = match environment(env_file) {
        Ok(env) => env,
        Err(message) => {
            eprintln!("BLOCKED: Company EnvironmentFile: {message}");
            return 3;
        }
    };
    let org = options
        .org
        .clone()
        .or_else(|| env.get("OAOS_COMPANY_ORG_SLUG").cloned())
        .unwrap_or_else(|| "company".to_owned());
    if !slug_ok(&org) {
        eprintln!("Organization slug is invalid.");
        return 1;
    }
    let unsupported = super::db::unsupported(&env);
    if !unsupported.is_empty() {
        eprintln!(
            "BLOCKED: unsupported libpq settings: {}",
            unsupported.join(", ")
        );
        return 3;
    }
    let db = Db::from_env(&env);
    let Some(request_id) = uuid4() else {
        eprintln!("Random source failed.");
        return 3;
    };
    match command {
        "issue" => issue(&db, &request_id, &org, &options),
        "revoke" => revoke(&db, &request_id, &org, &options),
        "list"
            if options.profile.is_none() && options.member.is_none() && options.out.is_none() =>
        {
            list(&db, &request_id, &org)
        }
        _ => {
            eprint!("{USAGE}");
            1
        }
    }
}

fn issue(db: &Db, request_id: &str, org: &str, options: &Options) -> i32 {
    let (Some(profile), Some(out)) = (options.profile.as_deref(), options.out.as_deref()) else {
        eprint!("{USAGE}");
        return 1;
    };
    let member = options.member.as_deref().unwrap_or("");
    if !profile_ok(profile) || (!member.is_empty() && !actor_ok(member)) {
        eprintln!("Profile or member ID is invalid.");
        return 1;
    }
    let Some(token) = token_urlsafe() else {
        eprintln!("Random source failed.");
        return 3;
    };
    let hash = sha256_hex(&token);
    let row = match db.run(
        Some(request_id),
        &["SELECT decision, token_id, member_id FROM \
           company.governance_issue_token(:'org', :'profile', :'member', :'hash')"],
        &[
            ("org", org),
            ("profile", profile),
            ("member", member),
            ("hash", &hash),
        ],
    ) {
        Ok(results) => first(results),
        Err(_) => {
            eprintln!("BLOCKED: Company database call failed.");
            return 3;
        }
    };
    match cell(&row, 0).as_str() {
        "issued" => {}
        "unknown_org" => {
            eprintln!("BLOCKED: organization {org} is not active in the Company database.");
            return 3;
        }
        "unregistered" => {
            eprintln!("BLOCKED: the member is not an active member of {org}.");
            return 3;
        }
        _ => {
            eprintln!("Token request was refused.");
            return 1;
        }
    }
    if let Err(message) = write_token(out, &token) {
        // The database already holds the new hash: revoke it so no unwritten token stays live.
        let _ = db.run(
            Some(request_id),
            &["SELECT decision FROM company.governance_revoke_token(:'org', :'profile')"],
            &[("org", org), ("profile", profile)],
        );
        eprintln!("Token file: {message}; the new token was revoked.");
        return 1;
    }
    println!(
        "Governance token issued for profile {profile} ({}); written to {} (0600).",
        if member.is_empty() {
            "shared profile"
        } else {
            "bound to one member"
        },
        out.display()
    );
    0
}

fn revoke(db: &Db, request_id: &str, org: &str, options: &Options) -> i32 {
    let Some(profile) = options.profile.as_deref() else {
        eprint!("{USAGE}");
        return 1;
    };
    if !profile_ok(profile) || options.member.is_some() || options.out.is_some() {
        eprint!("{USAGE}");
        return 1;
    }
    let row = match db.run(
        Some(request_id),
        &["SELECT decision, revoked FROM company.governance_revoke_token(:'org', :'profile')"],
        &[("org", org), ("profile", profile)],
    ) {
        Ok(results) => first(results),
        Err(_) => {
            eprintln!("BLOCKED: Company database call failed.");
            return 3;
        }
    };
    match cell(&row, 0).as_str() {
        "revoked" => {
            println!("Governance token of profile {profile} revoked.");
            0
        }
        "not_found" => {
            println!("No live governance token for profile {profile}.");
            0
        }
        "unknown_org" => {
            eprintln!("BLOCKED: organization {org} is not in the Company database.");
            3
        }
        _ => {
            eprintln!("Revocation was refused.");
            1
        }
    }
}

fn list(db: &Db, request_id: &str, org: &str) -> i32 {
    let results = match db.run(
        Some(request_id),
        &["SELECT profile, COALESCE(project_user_id, '-'), state, \
           to_char(issued_at AT TIME ZONE 'UTC', 'YYYY-MM-DD\"T\"HH24:MI:SS\"Z\"'), \
           COALESCE(to_char(last_used_at AT TIME ZONE 'UTC', 'YYYY-MM-DD\"T\"HH24:MI:SS\"Z\"'), '-') \
           FROM company.governance_list_tokens(:'org')"],
        &[("org", org)],
    ) {
        Ok(results) => results,
        Err(_) => {
            eprintln!("BLOCKED: Company database call failed.");
            return 3;
        }
    };
    println!("profile\tmember\tstate\tissued_at\tlast_used_at");
    for row in results.into_iter().flatten() {
        println!(
            "{}\t{}\t{}\t{}\t{}",
            cell(&row, 0),
            cell(&row, 1),
            cell(&row, 2),
            cell(&row, 3),
            cell(&row, 4)
        );
    }
    0
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn options_and_slug() {
        let args: Vec<OsString> = ["--profile", "alice", "--out", "/tmp/x", "--member", "u1"]
            .iter()
            .map(OsString::from)
            .collect();
        let options = parse(&args).expect("parsed");
        assert_eq!(options.profile.as_deref(), Some("alice"));
        assert_eq!(options.member.as_deref(), Some("u1"));
        assert!(parse(&[OsString::from("--profile")]).is_none());
        assert!(parse(&[OsString::from("--bogus"), OsString::from("x")]).is_none());
        assert!(slug_ok("company") && slug_ok("c10-x"));
        assert!(!slug_ok("-x") && !slug_ok("C") && !slug_ok("a"));
    }

    #[test]
    fn token_file_is_0600_and_never_a_symlink() {
        use std::os::unix::fs::PermissionsExt as _;
        let base = std::env::temp_dir().join(format!(
            "oaos-gov-cli-{}-{}",
            std::process::id(),
            uuid4().expect("uuid")
        ));
        std::fs::create_dir(&base).expect("dir");
        std::fs::set_permissions(&base, std::fs::Permissions::from_mode(0o700)).expect("chmod");
        let out = base.join("alice.token");
        write_token(&out, "tok-1").expect("write");
        assert_eq!(std::fs::read_to_string(&out).expect("read"), "tok-1\n");
        assert_eq!(std::fs::metadata(&out).expect("meta").mode() & 0o777, 0o600);
        write_token(&out, "tok-2").expect("rotate");
        assert_eq!(std::fs::read_to_string(&out).expect("read"), "tok-2\n");
        let link = base.join("link.token");
        std::os::unix::fs::symlink(&out, &link).expect("symlink");
        assert!(write_token(&link, "tok-3").is_err());
        assert_eq!(std::fs::read_to_string(&out).expect("read"), "tok-2\n");
        let leftovers = std::fs::read_dir(&base)
            .expect("ls")
            .filter(|e| {
                e.as_ref()
                    .map(|e| e.file_name().to_string_lossy().ends_with(".tmp"))
                    .unwrap_or(false)
            })
            .count();
        assert_eq!(leftovers, 0);
        let _ = std::fs::remove_dir_all(&base);
    }
}
