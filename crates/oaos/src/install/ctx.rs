//! Run context of `oaos install personal`: environment overrides (the Shell's exported
//! variables), external commands, logs (`log_line`), state checkpoints and file helpers.
//!
//! Paths are kept as the Shell spells them (POSIX form; on Windows the Git Bash form that
//! `cygpath -u` prints). [`Ctx::fsp`] turns one into a path this process can open, and
//! [`Ctx::native`] into the form a native tool (Git, curl, PowerShell) expects — the same
//! conversions `oaos_native_path` / `platform_windows_convert_path` make in Shell.

use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::ffi::OsString;
use std::fs;
use std::io::{Read as _, Write as _};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use crate::secrets;
use crate::state;

/// The Personal lane, as `OAOS_PLATFORM` names it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Lane {
    Linux,
    Macos,
    Windows,
}

impl Lane {
    pub fn name(self) -> &'static str {
        match self {
            Lane::Linux => "linux",
            Lane::Macos => "macos",
            Lane::Windows => "windows-gitbash",
        }
    }
}

pub const STAGES: [&str; 10] = [
    "prep", "hermes", "llm", "telegram", "gateway", "wiki", "harness", "cron", "mail", "verify",
];

/// The Project stages (`editions/project/install.sh`), in run order.
pub const PROJECT_STAGES: [&str; 14] = [
    "prep", "hermes", "llm", "telegram", "wiki", "harness", "cron", "stack", "ingress", "mail",
    "team", "portal", "gateway", "verify",
];

/// Standard input of a child.
pub enum Input {
    Inherit,
    Null,
    Data(Vec<u8>),
}

/// Standard output or error of a child.
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Output {
    Inherit,
    Null,
    Capture,
}

/// Result of a finished child: exit code (127 not found, 126 not runnable, 128+N signal,
/// 124 timed out) and the captured standard output.
pub struct Done {
    pub code: i32,
    pub out: String,
}

impl Done {
    pub fn ok(&self) -> bool {
        self.code == 0
    }
    /// The output as `$(...)` returns it: trailing newlines removed.
    pub fn text(&self) -> String {
        self.out.trim_end_matches('\n').to_owned()
    }
    /// `cmd` run unguarded under errexit: a failure ends the stage with its code.
    pub fn check(self) -> Result<Done, i32> {
        if self.code == 0 {
            Ok(self)
        } else {
            Err(self.code)
        }
    }
}

pub struct Run<'a> {
    ctx: &'a Ctx,
    prog: String,
    args: Vec<String>,
    envs: Vec<(String, String)>,
    stdin: Input,
    stdout: Output,
    stderr: Output,
    /// `> FILE 2>&1`: standard error goes to the same captured pipe as standard output.
    merge: bool,
    timeout: Option<Duration>,
}

impl Run<'_> {
    pub fn arg(mut self, arg: impl Into<String>) -> Self {
        self.args.push(arg.into());
        self
    }
    pub fn args<I, S>(mut self, args: I) -> Self
    where
        I: IntoIterator<Item = S>,
        S: Into<String>,
    {
        self.args.extend(args.into_iter().map(Into::into));
        self
    }
    pub fn env(mut self, key: &str, value: impl Into<String>) -> Self {
        self.envs.push((key.to_owned(), value.into()));
        self
    }
    pub fn stdin_null(mut self) -> Self {
        self.stdin = Input::Null;
        self
    }
    pub fn stdin_data(mut self, data: impl Into<Vec<u8>>) -> Self {
        self.stdin = Input::Data(data.into());
        self
    }
    /// `>/dev/null`
    pub fn out_null(mut self) -> Self {
        self.stdout = Output::Null;
        self
    }
    /// `$(...)`
    pub fn capture(mut self) -> Self {
        self.stdout = Output::Capture;
        self
    }
    /// `2>/dev/null`
    pub fn err_null(mut self) -> Self {
        self.stderr = Output::Null;
        self
    }
    /// `>/dev/null 2>&1`
    pub fn quiet(self) -> Self {
        self.out_null().err_null()
    }
    /// `$(CMD 2>&1)`: standard output and standard error captured together, in order.
    pub fn capture_all(mut self) -> Self {
        self.stdout = Output::Capture;
        self.merge = true;
        self
    }
    pub fn timeout(mut self, limit: Duration) -> Self {
        self.timeout = Some(limit);
        self
    }

    pub fn run(self) -> Done {
        let Some(program) = self.ctx.which(&self.prog) else {
            if self.stderr == Output::Inherit {
                eprintln!("oaos: {}: command not found", self.prog);
            }
            return Done {
                code: 127,
                out: String::new(),
            };
        };
        let mut command = Command::new(self.ctx.fsp(&program));
        command.args(&self.args);
        command.env("PATH", self.ctx.path_os());
        for (key, value) in self.ctx.overrides.borrow().iter() {
            command.env(key, value);
        }
        for (key, value) in &self.envs {
            command.env(key, value);
        }
        command.stdin(match self.stdin {
            Input::Inherit => Stdio::inherit(),
            Input::Null => Stdio::null(),
            Input::Data(_) => Stdio::piped(),
        });
        let stdio = |o: Output| match o {
            Output::Inherit => Stdio::inherit(),
            Output::Null => Stdio::null(),
            Output::Capture => Stdio::piped(),
        };
        let mut merged = None;
        if self.merge {
            let Ok((reader, writer)) = std::io::pipe() else {
                return Done {
                    code: 126,
                    out: String::new(),
                };
            };
            let Ok(second) = writer.try_clone() else {
                return Done {
                    code: 126,
                    out: String::new(),
                };
            };
            command.stdout(writer);
            command.stderr(second);
            merged = Some(reader);
        } else {
            command.stdout(stdio(self.stdout));
            command.stderr(stdio(self.stderr));
        }
        let spawned = command.spawn();
        // The command keeps the parent's ends of a merged pipe; drop it so the reader ends.
        drop(command);
        let mut child = match spawned {
            Ok(child) => child,
            Err(e) => {
                if self.stderr == Output::Inherit {
                    eprintln!("oaos: {}: {e}", self.prog);
                }
                return Done {
                    code: 126,
                    out: String::new(),
                };
            }
        };
        let writer = match (self.stdin, child.stdin.take()) {
            (Input::Data(data), Some(mut pipe)) => Some(std::thread::spawn(move || {
                let _ = pipe.write_all(&data);
            })),
            _ => None,
        };
        let reader = match merged {
            Some(mut pipe) => Some(std::thread::spawn(move || {
                let mut buffer = Vec::new();
                let _ = pipe.read_to_end(&mut buffer);
                buffer
            })),
            None => child.stdout.take().map(|mut pipe| {
                std::thread::spawn(move || {
                    let mut buffer = Vec::new();
                    let _ = pipe.read_to_end(&mut buffer);
                    buffer
                })
            }),
        };
        let deadline = self.timeout.map(|t| Instant::now() + t);
        let status = loop {
            match child.try_wait() {
                Ok(Some(status)) => break Some(status),
                Ok(None) => {}
                Err(_) => break None,
            }
            if deadline.is_some_and(|d| Instant::now() >= d) {
                let _ = child.kill();
                let _ = child.wait();
                break None;
            }
            std::thread::sleep(Duration::from_millis(20));
        };
        if let Some(handle) = writer {
            let _ = handle.join();
        }
        let out = reader
            .and_then(|h| h.join().ok())
            .map(|b| String::from_utf8_lossy(&b).into_owned())
            .unwrap_or_default();
        let code = match status {
            None => 124,
            Some(status) => exit_code(status),
        };
        Done { code, out }
    }
}

#[cfg(unix)]
fn exit_code(status: std::process::ExitStatus) -> i32 {
    use std::os::unix::process::ExitStatusExt as _;
    status
        .code()
        .unwrap_or_else(|| 128 + status.signal().unwrap_or(0))
}

#[cfg(not(unix))]
fn exit_code(status: std::process::ExitStatus) -> i32 {
    status.code().unwrap_or(1)
}

/// The run context: what the Shell installer keeps in shell and exported variables.
pub struct Ctx {
    pub repo: String,
    /// `OAOS_STATE_EDITION` and `OAOS_STAGES` of this run.
    pub edition: &'static str,
    pub stages: &'static [&'static str],
    lane: Cell<Option<Lane>>,
    pub dry_run: Cell<bool>,
    /// Exported variables this run sets for itself and every child (PATH is separate).
    overrides: RefCell<Vec<(String, String)>>,
    path: RefCell<Vec<PathBuf>>,
    native_cache: RefCell<HashMap<String, String>>,
    home_posix: RefCell<Option<String>>,
    tz_offset: Cell<Option<i64>>,
    log_protected: Cell<bool>,
    seq: Cell<u64>,
}

impl Ctx {
    pub fn for_edition(
        repo: String,
        edition: &'static str,
        stages: &'static [&'static str],
    ) -> Ctx {
        let path = std::env::var_os("PATH")
            .map(|p| std::env::split_paths(&p).collect())
            .unwrap_or_default();
        Ctx {
            repo,
            edition,
            stages,
            lane: Cell::new(None),
            dry_run: Cell::new(false),
            overrides: RefCell::new(Vec::new()),
            path: RefCell::new(path),
            native_cache: RefCell::new(HashMap::new()),
            home_posix: RefCell::new(None),
            tz_offset: Cell::new(None),
            log_protected: Cell::new(false),
            seq: Cell::new(0),
        }
    }

    pub fn lane(&self) -> Option<Lane> {
        self.lane.get()
    }
    pub fn set_lane(&self, lane: Lane) {
        self.lane.set(Some(lane));
        self.set_var("OAOS_PLATFORM", lane.name());
    }
    pub fn is(&self, lane: Lane) -> bool {
        self.lane.get() == Some(lane)
    }
    pub fn windows(&self) -> bool {
        self.is(Lane::Windows)
    }

    /// A variable as this run sees it: its own exports first, then the process environment.
    /// Empty counts as unset (`${VAR:-}`).
    pub fn var(&self, key: &str) -> Option<String> {
        if let Some((_, v)) = self.overrides.borrow().iter().rev().find(|(k, _)| k == key) {
            return (!v.is_empty()).then(|| v.clone());
        }
        std::env::var(key).ok().filter(|v| !v.is_empty())
    }
    pub fn var_is(&self, key: &str, value: &str) -> bool {
        self.var(key).as_deref() == Some(value)
    }
    /// `export KEY=VALUE` for this run and its children.
    pub fn set_var(&self, key: &str, value: &str) {
        let mut overrides = self.overrides.borrow_mut();
        overrides.retain(|(k, _)| k != key);
        overrides.push((key.to_owned(), value.to_owned()));
    }

    pub fn home(&self) -> String {
        if let Some(home) = self.home_posix.borrow().as_ref() {
            return home.clone();
        }
        self.var("HOME").unwrap_or_default()
    }

    /// A native Windows process sees HOME in Windows spelling (MSYS converts it); the
    /// installer keeps the Git Bash spelling, as the Shell does, so generated scripts and
    /// messages match. Children still receive the HOME they were given.
    pub fn normalize_home(&self) {
        let home = self.home();
        if cfg!(windows)
            && self.windows()
            && (home.contains('\\') || home.contains(':'))
            && let Ok(posix) = self.convert("-u", &home)
        {
            *self.home_posix.borrow_mut() = Some(posix);
        }
    }

    // --- PATH and commands -------------------------------------------------------------

    fn path_os(&self) -> OsString {
        std::env::join_paths(self.path.borrow().iter()).unwrap_or_default()
    }
    pub fn path_prepend(&self, dir: &str) {
        self.path.borrow_mut().insert(0, self.fsp(dir));
    }

    /// `command -v NAME` (executables only).
    pub fn which(&self, name: &str) -> Option<String> {
        if name.contains('/') || (cfg!(windows) && name.contains('\\')) {
            return is_executable(&self.fsp(name)).then(|| name.to_owned());
        }
        for dir in self.path.borrow().iter() {
            let dir = if dir.as_os_str().is_empty() {
                Path::new(".")
            } else {
                dir.as_path()
            };
            let candidate = dir.join(name);
            if is_executable(&candidate) {
                return Some(candidate.to_string_lossy().into_owned());
            }
            if cfg!(windows) && Path::new(name).extension().is_none() {
                for ext in ["exe", "cmd", "bat"] {
                    let with = candidate.with_extension(ext);
                    if with.is_file() {
                        return Some(with.to_string_lossy().into_owned());
                    }
                }
            }
        }
        None
    }
    pub fn have(&self, name: &str) -> bool {
        self.which(name).is_some()
    }

    pub fn cmd(&self, prog: &str) -> Run<'_> {
        Run {
            ctx: self,
            prog: prog.to_owned(),
            args: Vec::new(),
            envs: Vec::new(),
            stdin: Input::Inherit,
            stdout: Output::Inherit,
            stderr: Output::Inherit,
            merge: false,
            timeout: None,
        }
    }

    // --- Paths -------------------------------------------------------------------------

    /// A Shell path as a path this process can open. On Windows the Git Bash spelling
    /// (`/c/Users/...`) is converted with `cygpath -w`; elsewhere it is used as is.
    pub fn fsp(&self, path: &str) -> PathBuf {
        if cfg!(windows)
            && self.windows()
            && path.starts_with('/')
            && let Ok(native) = self.convert("-w", path)
        {
            return PathBuf::from(native);
        }
        PathBuf::from(path)
    }

    /// `oaos_native_path`: the native spelling on Windows (`cygpath -w`), else unchanged.
    pub fn native(&self, path: &str) -> Result<String, i32> {
        if self.windows() {
            self.convert("-w", path)
        } else {
            Ok(path.to_owned())
        }
    }

    /// `platform_windows_convert_path to-posix|to-native`.
    pub fn convert(&self, flag: &str, path: &str) -> Result<String, i32> {
        let key = format!("{flag}\u{0}{path}");
        if let Some(hit) = self.native_cache.borrow().get(&key) {
            return Ok(hit.clone());
        }
        if !self.have("cygpath") {
            self.blocked("cygpath");
            return Err(3);
        }
        let done = self.cmd("cygpath").arg(flag).arg(path).capture().run();
        if !done.ok() {
            return Err(done.code);
        }
        let value = done.text();
        self.native_cache.borrow_mut().insert(key, value.clone());
        Ok(value)
    }

    /// `platform_blocked WHAT`
    pub fn blocked(&self, what: &str) {
        eprintln!(
            "BLOCKED: {what} is unavailable for {}.",
            self.lane().map_or("unknown", Lane::name)
        );
    }

    // --- Logs (`log_line`) ---------------------------------------------------------------

    pub fn info(&self, message: &str) {
        self.log("INFO", message, false);
    }
    pub fn warn(&self, message: &str) {
        self.log("WARN", message, true);
    }
    /// `warn ... 2>/dev/null`: the log file still gets the line, the terminal does not.
    pub fn warn_hidden(&self, message: &str) {
        self.log_line("WARN", message, None);
    }
    /// `die`: an ERROR line, then exit 1.
    pub fn die(&self, message: &str) -> ! {
        self.log("ERROR", message, true);
        std::process::exit(1)
    }

    fn log(&self, level: &str, message: &str, to_stderr: bool) {
        self.log_line(level, message, Some(to_stderr));
    }

    /// One log line to the file and, unless `to_stderr` is None, to stderr or stdout.
    fn log_line(&self, level: &str, message: &str, to_stderr: Option<bool>) {
        let (stamp, day) = self.local_now();
        let line = secrets::redact(&format!("{stamp} [{level}] {message}\n"));
        let to_file = !(self.var_is("OAOS_NO_LOG_FILE", "1") || self.dry_run.get());
        if to_file && !self.home().is_empty() {
            let name = self
                .var("OAOS_LOG_NAME")
                .unwrap_or_else(|| "install".into());
            let file = format!("{}/.oaos/logs/{name}-{day}.log", self.home());
            self.append_log(&file, &line);
        }
        match to_stderr {
            None => {}
            Some(true) => {
                let _ = std::io::stderr().write_all(line.as_bytes());
            }
            Some(false) => {
                let mut out = std::io::stdout().lock();
                let _ = out.write_all(line.as_bytes());
                let _ = out.flush();
            }
        }
    }

    fn append_log(&self, file: &str, line: &str) {
        let path = self.fsp(file);
        if let Some(dir) = path.parent() {
            let _ = fs::create_dir_all(dir);
        }
        let mut options = fs::OpenOptions::new();
        options.create(true).append(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt as _;
            options.mode(0o600);
        }
        let handle = options.open(&path);
        if self.windows() {
            // The Shell re-protects the log before every line; once per run is enough.
            if !self.log_protected.get() {
                if super::lane::secret_protect(self, file) != 0 {
                    eprintln!("BLOCKED: Cannot restrict install log ACL.");
                    std::process::exit(3);
                }
                self.log_protected.set(true);
            }
        } else {
            let _ = chmod(&path, 0o600);
        }
        if let Ok(mut handle) = handle {
            let _ = handle.write_all(line.as_bytes());
        }
    }

    /// `date '+%Y-%m-%dT%H:%M:%S%z'` and `date +%Y%m%d` in local time. The offset is read
    /// once from `date +%z` (no time-zone database in this binary).
    fn local_now(&self) -> (String, String) {
        let offset = match self.tz_offset.get() {
            Some(o) => o,
            None => {
                let text = self
                    .cmd("date")
                    .arg("+%z")
                    .stdin_null()
                    .capture()
                    .err_null()
                    .run()
                    .text();
                let o = parse_offset(&text).unwrap_or(0);
                self.tz_offset.set(Some(o));
                o
            }
        };
        let secs = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_or(0, |d| i64::try_from(d.as_secs()).unwrap_or(0))
            + offset;
        let (y, m, d) = civil(secs.div_euclid(86_400));
        let rem = secs.rem_euclid(86_400);
        let sign = if offset < 0 { '-' } else { '+' };
        let abs = offset.abs();
        (
            format!(
                "{y:04}-{m:02}-{d:02}T{:02}:{:02}:{:02}{sign}{:02}{:02}",
                rem / 3600,
                rem % 3600 / 60,
                rem % 60,
                abs / 3600,
                abs % 3600 / 60
            ),
            format!("{y:04}{m:02}{d:02}"),
        )
    }

    // --- State (`stage_status`, `stage_mark`) --------------------------------------------

    pub fn state_file(&self) -> String {
        self.var("OAOS_STATE_FILE")
            .unwrap_or_else(|| format!("{}/.oaos-install/state.json", self.home()))
    }

    /// `state_valid`: absent or JSON.
    pub fn state_valid(&self) -> bool {
        let path = self.fsp(&self.state_file());
        !path.exists() || state::read(&path).is_ok()
    }

    /// `stage_status NAME` (an unreadable file prints nothing, as `oaos state get` does).
    pub fn stage_status(&self, name: &str) -> String {
        let path = self.fsp(&self.state_file());
        if !path.is_file() {
            return "pending".into();
        }
        match state::read(&path) {
            Ok(value) => state::status(&value, name, self.edition),
            Err(message) => {
                eprintln!("oaos: {message}");
                String::new()
            }
        }
    }
    pub fn stage_done(&self, name: &str) -> bool {
        state::is_done(name, &self.stage_status(name))
    }

    /// `stage_mark NAME STATUS DETAIL`: validation errors end the run (exit 1); on Windows a
    /// state file whose ACL cannot be set or read back ends it with 3.
    pub fn stage_mark(&self, name: &str, status: &str, detail: &str) {
        if self.dry_run.get() {
            self.die("Internal error: state write during dry run.");
        }
        let file = self.state_file();
        let path = self.fsp(&file);
        if let Some(dir) = path.parent().filter(|d| !d.as_os_str().is_empty()) {
            let _ = fs::create_dir_all(dir);
        }
        let stages = self.stages.join(" ");
        let old = match state::read(&path) {
            Ok(old) => old,
            Err(_) => self.die("Failed to write state file."),
        };
        let new = match state::mark(
            &old,
            self.edition,
            &stages,
            name,
            status,
            detail,
            &state::now_utc(),
        ) {
            Ok(new) => new,
            Err(message) => self.die(&message),
        };
        if state::write(&path, &new).is_err() {
            self.die("Failed to write state file.");
        }
        if self.windows()
            && (super::lane::secret_protect(self, &file) != 0
                || super::lane::secret_check(self, &file) != 0)
        {
            std::process::exit(3);
        }
    }

    // --- Files ---------------------------------------------------------------------------

    /// `mktemp "PREFIX.XXXXXX"`: a new owner-only file; returns its Shell path.
    pub fn mktemp(&self, prefix: &str) -> Result<String, i32> {
        const ALPHABET: &[u8] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789";
        for _ in 0..100 {
            let n = self.seq.get().wrapping_add(1);
            self.seq.set(n);
            let mut seed = SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .map_or(0, |d| d.as_nanos() as u64)
                ^ (u64::from(std::process::id()) << 20)
                ^ n.wrapping_mul(0x9E37_79B9_7F4A_7C15);
            let mut suffix = String::new();
            for _ in 0..6 {
                seed = seed
                    .wrapping_mul(6_364_136_223_846_793_005)
                    .wrapping_add(1_442_695_040_888_963_407);
                let index = usize::try_from(seed >> 58).unwrap_or(0) % ALPHABET.len();
                suffix.push(char::from(ALPHABET[index]));
            }
            let name = format!("{prefix}.{suffix}");
            let mut options = fs::OpenOptions::new();
            options.write(true).create_new(true);
            #[cfg(unix)]
            {
                use std::os::unix::fs::OpenOptionsExt as _;
                options.mode(0o600);
            }
            match options.open(self.fsp(&name)) {
                Ok(_) => return Ok(name),
                Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {}
                Err(e) => {
                    eprintln!("mktemp: failed to create file via template '{prefix}.XXXXXX': {e}");
                    return Err(1);
                }
            }
        }
        Err(1)
    }

    pub fn write(&self, path: &str, text: &str) -> Result<(), i32> {
        fs::write(self.fsp(path), text).map_err(|e| {
            eprintln!("oaos: {path}: {e}");
            1
        })
    }
    pub fn read(&self, path: &str) -> Option<Vec<u8>> {
        fs::read(self.fsp(path)).ok()
    }
    /// `mkdir -p`
    pub fn mkdir_p(&self, path: &str) -> Result<(), i32> {
        fs::create_dir_all(self.fsp(path)).map_err(|e| {
            eprintln!("mkdir: cannot create directory '{path}': {e}");
            1
        })
    }
    pub fn chmod(&self, path: &str, mode: u32) -> Result<(), i32> {
        chmod(&self.fsp(path), mode).map_err(|e| {
            eprintln!("chmod: cannot change permissions of '{path}': {e}");
            1
        })
    }
    /// `mv -f`
    pub fn rename(&self, from: &str, to: &str) -> Result<(), i32> {
        fs::rename(self.fsp(from), self.fsp(to)).map_err(|e| {
            eprintln!("mv: cannot move '{from}' to '{to}': {e}");
            1
        })
    }
    /// `rm -f`
    pub fn rm(&self, path: &str) {
        let _ = fs::remove_file(self.fsp(path));
    }
    /// `[[ -e P ]]` (a dangling link is absent, as in Bash).
    pub fn exists(&self, path: &str) -> bool {
        self.fsp(path).exists()
    }
    /// `[[ -L P ]]`
    pub fn is_link(&self, path: &str) -> bool {
        fs::symlink_metadata(self.fsp(path)).is_ok_and(|m| m.file_type().is_symlink())
    }
    pub fn is_dir(&self, path: &str) -> bool {
        self.fsp(path).is_dir()
    }
    pub fn is_file(&self, path: &str) -> bool {
        self.fsp(path).is_file()
    }
    /// `[[ -x P ]]`
    pub fn is_exec(&self, path: &str) -> bool {
        is_executable(&self.fsp(path))
    }
    /// `[[ -r P ]]` for a regular file: it can be opened for reading.
    pub fn readable(&self, path: &str) -> bool {
        fs::File::open(self.fsp(path)).is_ok()
    }
    /// `platform_file_mode P` (`stat -c %a`): the permission bits in octal, no leading zero.
    pub fn mode(&self, path: &str) -> Option<String> {
        mode_of(&self.fsp(path))
    }
    /// `[[ -s P ]]`
    pub fn nonempty(&self, path: &str) -> bool {
        fs::metadata(self.fsp(path)).is_ok_and(|m| m.len() > 0)
    }
    /// `cmp -s A B`
    pub fn same(&self, a: &str, b: &str) -> bool {
        match (self.read(a), self.read(b)) {
            (Some(x), Some(y)) => x == y,
            _ => false,
        }
    }

    // --- Quoting through Bash itself -----------------------------------------------------

    /// `printf FORMAT ARGS...` run by Bash, so `%q` quotes exactly as the Shell installer
    /// does on this host (scripts written by either implementation compare equal).
    pub fn bash_printf(&self, format: &str, args: &[&str]) -> Result<String, i32> {
        let done = self
            .cmd("bash")
            .arg("-c")
            .arg("printf \"$0\" \"$@\"")
            .arg(format)
            .args(args.iter().copied())
            .stdin_null()
            .capture()
            .run();
        if done.ok() { Ok(done.out) } else { Err(1) }
    }
}

fn parse_offset(text: &str) -> Option<i64> {
    let t = text.trim();
    let (sign, digits) = match t.as_bytes().first()? {
        b'+' => (1, &t[1..]),
        b'-' => (-1, &t[1..]),
        _ => return None,
    };
    if digits.len() != 4 || !digits.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    let hours: i64 = digits[..2].parse().ok()?;
    let minutes: i64 = digits[2..].parse().ok()?;
    Some(sign * (hours * 3600 + minutes * 60))
}

/// Civil date from days since 1970-01-01 (Howard Hinnant).
fn civil(days: i64) -> (i64, i64, i64) {
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = doy - (153 * mp + 2) / 5 + 1;
    let month = if mp < 10 { mp + 3 } else { mp - 9 };
    (yoe + era * 400 + i64::from(month <= 2), month, day)
}

#[cfg(unix)]
pub fn chmod(path: &Path, mode: u32) -> std::io::Result<()> {
    use std::os::unix::fs::PermissionsExt as _;
    fs::set_permissions(path, fs::Permissions::from_mode(mode))
}

#[cfg(not(unix))]
pub fn chmod(_path: &Path, _mode: u32) -> std::io::Result<()> {
    Ok(())
}

#[cfg(unix)]
fn mode_of(path: &Path) -> Option<String> {
    use std::os::unix::fs::PermissionsExt as _;
    fs::metadata(path)
        .ok()
        .map(|m| format!("{:o}", m.permissions().mode() & 0o7777))
}

#[cfg(not(unix))]
fn mode_of(_path: &Path) -> Option<String> {
    None
}

#[cfg(unix)]
fn is_executable(path: &Path) -> bool {
    use std::os::unix::fs::PermissionsExt as _;
    fs::metadata(path).is_ok_and(|m| m.is_file() && m.permissions().mode() & 0o111 != 0)
}

#[cfg(not(unix))]
fn is_executable(path: &Path) -> bool {
    path.is_file()
}

/// `dirname` for the absolute paths the installer builds.
pub fn dirname(path: &str) -> String {
    let trimmed = path.trim_end_matches('/');
    match trimmed.rfind('/') {
        Some(0) => "/".into(),
        Some(i) => trimmed[..i].trim_end_matches('/').to_owned(),
        None if path.starts_with('/') => "/".into(),
        None => ".".into(),
    }
}

/// `basename`
pub fn basename(path: &str) -> String {
    let trimmed = path.trim_end_matches('/');
    if trimmed.is_empty() {
        return if path.is_empty() {
            String::new()
        } else {
            "/".into()
        };
    }
    trimmed.rsplit('/').next().unwrap_or(trimmed).to_owned()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dirname_and_basename_like_coreutils() {
        assert_eq!(dirname("/h/.hermes"), "/h");
        assert_eq!(dirname("/h/.hermes/"), "/h");
        assert_eq!(dirname("/x"), "/");
        assert_eq!(dirname("x"), ".");
        assert_eq!(basename("/h/.hermes"), ".hermes");
        assert_eq!(basename("/h/custom hermes/"), "custom hermes");
    }

    #[test]
    fn offsets_and_dates() {
        assert_eq!(parse_offset("+0900"), Some(32_400));
        assert_eq!(parse_offset("-0130\n"), Some(-5_400));
        assert_eq!(parse_offset("KST"), None);
        assert_eq!(civil(0), (1970, 1, 1));
        assert_eq!(civil(20_789), (2026, 12, 2));
    }
}
