// SPDX-License-Identifier: BUSL-1.1
// Company edition: see LICENSE-COMPANY at the repository root.
//! `editions/company/lib/migrate.sh` (docs/spec/company-stages.md §3.4): checksummed base
//! migrations and amendments through psql, the advisory lock connection, the owner path and
//! the definer hand-over. Same psql calls, messages and exit codes (0 · 3 pending or
//! unavailable · 1 via `die`).

use std::io::{BufRead as _, Write as _};
use std::process::{Child, Stdio};
use std::sync::mpsc;
use std::time::Duration;

use super::ctx::{Ctx, Res, Stop, sha256_file};

pub const USAGE: &str = "Usage: bash editions/company/lib/migrate.sh [--check] [--through VERSION]\nUses libpq PG* environment or PGSERVICE; set PGDATABASE explicitly.\n";

/// `oaos-company migrate schema [--check] [--through N]` as a separate process.
pub fn main(ctx: &Ctx, args: &[String]) -> i32 {
    let mut check = false;
    let mut through = 0u32;
    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "--check" => {
                check = true;
                i += 1;
            }
            "--through" => {
                let value = args.get(i + 1).map(String::as_str).unwrap_or("");
                match positive(value) {
                    Some(n) => through = n,
                    None => {
                        ctx.err(USAGE);
                        return 1;
                    }
                }
                i += 2;
            }
            "--help" | "-h" => {
                ctx.out(USAGE);
                return 0;
            }
            _ => {
                ctx.err(USAGE);
                return 1;
            }
        }
    }
    match run(ctx, check, through) {
        Ok(()) => 0,
        Err(Stop::Code(code)) => code,
        Err(Stop::Die) => 1,
    }
}

/// `^[1-9][0-9]*$`
fn positive(value: &str) -> Option<u32> {
    let ok = value
        .bytes()
        .next()
        .is_some_and(|b| (b'1'..=b'9').contains(&b))
        && value.bytes().all(|b| b.is_ascii_digit());
    if ok { value.parse().ok() } else { None }
}

/// `bash migrate.sh [--check] [--through N]` run from a stage or verifier: a child process
/// in the Shell, so `die` is exit code 1 there.
pub fn child(ctx: &Ctx, check: bool, through: u32) -> i32 {
    ctx.subshell(|| match run(ctx, check, through) {
        Ok(()) => 0,
        Err(Stop::Code(code)) => code,
        Err(Stop::Die) => 1,
    })
}

struct Lock {
    child: Child,
    stdin: Option<std::process::ChildStdin>,
}

impl Drop for Lock {
    fn drop(&mut self) {
        // `exec 9>&-`, then kill the connection (a waiting one is dropped; the server releases
        // whatever it held), like release_lock.
        drop(self.stdin.take());
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

fn simple_role(value: &str) -> bool {
    let mut bytes = value.bytes();
    bytes
        .next()
        .is_some_and(|b| b.is_ascii_lowercase() || b == b'_')
        && value.len() <= 63
        && value
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_')
}

fn port_ok(port: &str) -> bool {
    !port.is_empty() && port.len() <= 5 && port.bytes().all(|b| b.is_ascii_digit())
}

struct Migrate<'a> {
    ctx: &'a Ctx,
    owner: String,
    socket: String,
    roles_ready: bool,
}

impl Migrate<'_> {
    fn db_query(&self, sql: &str) -> Option<String> {
        let done = self
            .ctx
            .cmd("psql")
            .args(["-X", "-q", "-A", "-t", "-v", "ON_ERROR_STOP=1", "-c", sql])
            .capture()
            .err_null()
            .run();
        done.ok().then(|| done.text())
    }

    fn privileged(&self, extra: &[String]) -> bool {
        let ctx = self.ctx;
        ctx.cmd("runuser")
            .args(["-u", "postgres", "--", "env"])
            .args([
                "-u",
                "PGOPTIONS",
                "-u",
                "PGHOSTADDR",
                "-u",
                "PGHOST",
                "-u",
                "PGUSER",
                "-u",
                "PGSERVICE",
                "-u",
                "PGPASSFILE",
                "-u",
                "PGPASSWORD",
            ])
            .arg("psql")
            .arg(format!("--host={}", self.socket))
            .arg(format!("--port={}", ctx.get_or("PGPORT", "5432")))
            .arg(format!("--dbname={}", ctx.get("PGDATABASE")))
            .args(["-X", "-q", "-v", "ON_ERROR_STOP=1"])
            .args(extra.iter().cloned())
            .root()
            .quiet()
            .run()
            .ok()
    }

    fn prepare_roles(&mut self) -> Res {
        if self.roles_ready {
            return Ok(());
        }
        let ctx = self.ctx;
        let socket_ok = self.socket.starts_with('/')
            && self.socket[1..]
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b"_./-".contains(&b))
            && super::ctx::is_dir(&self.socket)
            && port_ok(&ctx.get_or("PGPORT", "5432"));
        if !socket_ok {
            return Err(ctx.die("Local PostgreSQL maintenance socket or port is invalid."));
        }
        let Some(runtime) = self.db_query("SELECT current_user") else {
            return Err(ctx.die("Cannot identify the runtime role."));
        };
        if !simple_role(&runtime) || runtime == self.owner {
            return Err(
                ctx.die("Runtime role must be a simple identifier distinct from the owner role.")
            );
        }
        let args = vec![
            "--single-transaction".to_owned(),
            "-v".to_owned(),
            format!("owner={}", self.owner),
            "-v".to_owned(),
            format!("runtime={runtime}"),
            "-f".to_owned(),
            ctx.path("editions/company/migrations/db-roles.sql"),
        ];
        if !self.privileged(&args) {
            return Err(ctx.die("Company owner/runtime role separation failed."));
        }
        self.roles_ready = true;
        Ok(())
    }

    fn apply_file(&mut self, file: &str, version: u32, checksum: &str) -> Res<bool> {
        let insert = format!(
            "INSERT INTO company.schema_migrations(version, checksum) VALUES ({version}, '{checksum}')"
        );
        if self.owner.is_empty() {
            let ok = self
                .ctx
                .cmd("psql")
                .args([
                    "-X",
                    "-q",
                    "-v",
                    "ON_ERROR_STOP=1",
                    "--single-transaction",
                    "-f",
                ])
                .arg(file)
                .arg("-c")
                .arg(insert)
                .quiet()
                .run()
                .ok();
            return Ok(ok);
        }
        self.prepare_roles()?;
        let args = vec![
            "--single-transaction".to_owned(),
            "-c".to_owned(),
            format!("SET ROLE \"{}\"", self.owner),
            "-f".to_owned(),
            file.to_owned(),
            "-c".to_owned(),
            insert,
            "-c".to_owned(),
            "GRANT USAGE ON SCHEMA company TO oaos_company_runtime".to_owned(),
            "-c".to_owned(),
            "GRANT SELECT ON company.schema_migrations TO oaos_company_runtime".to_owned(),
        ];
        Ok(self.privileged(&args))
    }

    fn checksum(&self, file: &str) -> Res<String> {
        match sha256_file(file) {
            Some(sum) => Ok(sum),
            None => Err(self.ctx.die("Cannot checksum a migration.")),
        }
    }
}

/// Spawns the lock connection and waits for `locked` (`acquire_lock`).
fn acquire_lock(ctx: &Ctx) -> Res<Lock> {
    let timeout = ctx.get_or("OAOS_COMPANY_MIGRATE_LOCK_TIMEOUT", "300");
    let valid =
        !timeout.is_empty() && timeout.len() <= 5 && timeout.bytes().all(|b| b.is_ascii_digit());
    let Some(timeout) = valid.then(|| timeout.parse::<u64>().ok()).flatten() else {
        return Err(ctx.die("OAOS_COMPANY_MIGRATE_LOCK_TIMEOUT must be seconds."));
    };
    let Some(program) = ctx.which("psql") else {
        return Err(ctx.die("Company migration lock connection failed."));
    };
    let mut command = std::process::Command::new(program);
    command
        .args(["-X", "-q", "-A", "-t", "-v", "ON_ERROR_STOP=1"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null());
    ctx.apply_env(&mut command);
    let Ok(mut child) = command.spawn() else {
        return Err(ctx.die("Company migration lock connection failed."));
    };
    let mut stdin = child.stdin.take();
    let stdout = child.stdout.take();
    if let Some(input) = stdin.as_mut() {
        let _ = input.write_all(
            b"SELECT pg_advisory_lock(hashtext('oaos-company-migrate'));\n\\echo locked\n",
        );
        let _ = input.flush();
    }
    let (sender, receiver) = mpsc::channel();
    if let Some(stdout) = stdout {
        std::thread::spawn(move || {
            for line in std::io::BufReader::new(stdout).lines() {
                let Ok(line) = line else { break };
                if line == "locked" {
                    let _ = sender.send(());
                }
            }
        });
    }
    let mut lock = Lock { child, stdin };
    let mut waited = 0u64;
    loop {
        if receiver.try_recv().is_ok() {
            return Ok(lock);
        }
        if !matches!(lock.child.try_wait(), Ok(None)) {
            return Err(ctx.die("Company migration lock connection failed."));
        }
        if waited >= timeout * 10 {
            return Err(ctx.die("Another Company migration run holds the migration lock."));
        }
        if receiver.recv_timeout(Duration::from_millis(100)).is_ok() {
            return Ok(lock);
        }
        waited += 1;
    }
}

struct File {
    path: String,
    version: u32,
    with: u32,
}

fn migration_files(ctx: &Ctx) -> Option<Vec<File>> {
    let dir = ctx.path("editions/company/migrations");
    let mut names: Vec<String> = std::fs::read_dir(&dir)
        .ok()?
        .filter_map(|entry| entry.ok()?.file_name().into_string().ok())
        .filter(|name| {
            let b = name.as_bytes();
            b.len() >= 8
                && b[..3].iter().all(u8::is_ascii_digit)
                && b[3] == b'_'
                && name.ends_with(".sql")
        })
        .collect();
    names.sort();
    Some(
        names
            .into_iter()
            .map(|name| {
                let path = format!("{dir}/{name}");
                let version = name[..3].parse().unwrap_or(0);
                let with = applied_with(&path);
                File {
                    path,
                    version,
                    with,
                }
            })
            .collect(),
    )
}

/// `sed -n '1,5s/^-- oaos-applied-with: \([0-9][0-9]*\)$/\1/p'` (0 = base migration).
fn applied_with(path: &str) -> u32 {
    let text = std::fs::read(path).unwrap_or_default();
    let text = String::from_utf8_lossy(&text);
    text.split('\n')
        .take(5)
        .find_map(|line| {
            let value = line.strip_prefix("-- oaos-applied-with: ")?;
            (!value.is_empty() && value.bytes().all(|b| b.is_ascii_digit()))
                .then(|| value.parse().ok())
                .flatten()
        })
        .unwrap_or(0)
}

/// The body of migrate.sh after option parsing.
pub fn run(ctx: &Ctx, check: bool, through: u32) -> Res {
    if ctx.get("PGDATABASE").is_empty() {
        ctx.warn("PGDATABASE is required for the Company database.");
        return Err(Stop::Code(3));
    }
    if !ctx.have("psql") || !ctx.have("sha256sum") {
        ctx.warn("psql and sha256sum are required.");
        return Err(Stop::Code(3));
    }
    ctx.export("PGCONNECT_TIMEOUT", &ctx.get_or("PGCONNECT_TIMEOUT", "5"));
    let mut m = Migrate {
        ctx,
        owner: ctx.get("OAOS_COMPANY_DB_OWNER"),
        socket: ctx.get_or("OAOS_COMPANY_PG_SOCKET_DIR", "/var/run/postgresql"),
        roles_ready: false,
    };
    if m.db_query("SELECT 1").is_none() {
        ctx.warn("Company database connection failed.");
        return Err(Stop::Code(3));
    }
    let Some(files) = migration_files(ctx).filter(|f| !f.is_empty()) else {
        return Err(ctx.die("Company migration files are missing."));
    };
    if !m.owner.is_empty() && !simple_role(&m.owner) {
        return Err(ctx.die("OAOS_COMPANY_DB_OWNER must be a simple role identifier."));
    }
    let mut base: Vec<&File> = Vec::new();
    let mut amendments: Vec<&File> = Vec::new();
    let mut first_amendment = 0;
    let mut last_seen = 0;
    for file in &files {
        if file.version <= last_seen {
            return Err(ctx.die("Migration file versions must increase."));
        }
        last_seen = file.version;
        if file.with > 0 {
            if file.with >= file.version {
                return Err(ctx.die("An amendment must follow the base migration it hardens."));
            }
            if first_amendment == 0 {
                first_amendment = file.version;
            }
            amendments.push(file);
        } else {
            if first_amendment != 0 {
                return Err(ctx.die("Base migrations must precede amendments."));
            }
            base.push(file);
        }
    }
    if first_amendment == 0 {
        first_amendment = last_seen + 1;
    }
    let _lock = if check {
        None
    } else {
        Some(acquire_lock(ctx)?)
    };

    let mut last_file_version = 0;
    let mut expected = 0usize;
    for file in &base {
        if through > 0 && file.version > through {
            continue;
        }
        last_file_version = file.version;
        expected += 1;
        let checksum = m.checksum(&file.path)?;
        let Some(table) = m.db_query("SELECT to_regclass('company.schema_migrations') IS NOT NULL")
        else {
            return Err(ctx.die("Cannot inspect migration state."));
        };
        if table == "t" {
            let Some(current) = m.db_query(&format!(
                "SELECT checksum FROM company.schema_migrations WHERE version = {}",
                file.version
            )) else {
                return Err(ctx.die("Cannot read migration checksum."));
            };
            if !current.is_empty() {
                if current != checksum {
                    return Err(ctx.die(&format!(
                        "Migration checksum mismatch at version {}.",
                        file.version
                    )));
                }
                ctx.info(&format!(
                    "Migration {} checksum matches; skipped.",
                    file.version
                ));
                continue;
            }
            let Some(max) = m.db_query(&format!(
                "SELECT COALESCE(MAX(version), 0) FROM company.schema_migrations WHERE version < {first_amendment}"
            )) else {
                return Err(ctx.die("Cannot read migration version."));
            };
            if i64::from(file.version) <= max.trim().parse::<i64>().unwrap_or(0) {
                return Err(ctx.die(&format!(
                    "Migration version {} is not monotonic.",
                    file.version
                )));
            }
        } else if table != "f" {
            return Err(ctx.die("Cannot identify migration state."));
        } else if file.version != 1 {
            return Err(ctx.die("The first migration must have version 1."));
        }
        if check {
            ctx.info(&format!("Migration {} is pending.", file.version));
            return Err(Stop::Code(3));
        }
        if !m.apply_file(&file.path, file.version, &checksum)? {
            return Err(ctx.die(&format!(
                "Migration {} failed; transaction rolled back.",
                file.version
            )));
        }
        ctx.info(&format!("Migration {} applied.", file.version));
    }
    if through > 0 && last_file_version != through {
        return Err(ctx.die("Requested migration version is not available."));
    }
    let Some(history) = m.db_query(&format!(
        "SELECT COALESCE(MAX(version), 0) || ':' || COUNT(*) FROM company.schema_migrations WHERE version <= {last_file_version}"
    )) else {
        return Err(ctx.die("Cannot inspect migration history."));
    };
    if history != format!("{last_file_version}:{expected}") {
        return Err(
            ctx.die("Database migration history has an unknown version, gap or missing version.")
        );
    }

    for file in &amendments {
        if (through > 0 && file.with > through) || file.with > last_file_version {
            continue;
        }
        let checksum = m.checksum(&file.path)?;
        let Some(current) = m.db_query(&format!(
            "SELECT checksum FROM company.schema_migrations WHERE version = {}",
            file.version
        )) else {
            return Err(ctx.die("Cannot read migration checksum."));
        };
        if !current.is_empty() {
            if current != checksum {
                return Err(ctx.die(&format!(
                    "Migration checksum mismatch at version {}.",
                    file.version
                )));
            }
            ctx.info(&format!(
                "Migration {} checksum matches; skipped.",
                file.version
            ));
            continue;
        }
        if m.owner.is_empty() {
            ctx.info(&format!(
                "Migration {} (amends version {}) is pending for the phase installer.",
                file.version, file.with
            ));
            continue;
        }
        if check {
            ctx.info(&format!("Migration {} is pending.", file.version));
            return Err(Stop::Code(3));
        }
        if !m.apply_file(&file.path, file.version, &checksum)? {
            return Err(ctx.die(&format!(
                "Migration {} failed; transaction rolled back.",
                file.version
            )));
        }
        ctx.info(&format!("Migration {} applied.", file.version));
    }

    if !m.owner.is_empty() {
        let Some(pending) = m.db_query(
            "SELECT EXISTS (
      SELECT 1 FROM pg_proc p JOIN pg_namespace n ON n.oid = p.pronamespace
       WHERE n.nspname = 'company' AND p.prosecdef
         AND has_schema_privilege(p.proowner, n.oid, 'CREATE')
         AND (p.proname NOT LIKE 'console\\_%'
              OR (to_regclass('company.schema_migrations') IS NOT NULL
                  AND EXISTS (SELECT 1 FROM company.schema_migrations WHERE version = 22))))",
        ) else {
            return Err(ctx.die("Cannot inspect definer function ownership."));
        };
        if pending == "t" {
            if check {
                ctx.info("Definer function ownership is pending.");
                return Err(Stop::Code(3));
            }
            m.prepare_roles()?;
            let args = vec![
                "-f".to_owned(),
                ctx.path("editions/company/migrations/db-definers.sql"),
            ];
            if !m.privileged(&args) {
                return Err(ctx.die("Definer function ownership transfer failed."));
            }
            ctx.info("Definer functions handed to their roles without DDL rights.");
        }
    }
    Ok(())
}
