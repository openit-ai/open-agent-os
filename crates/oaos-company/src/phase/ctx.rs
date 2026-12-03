// SPDX-License-Identifier: BUSL-1.1
// Company edition: see LICENSE-COMPANY at the repository root.
//! The Shell runtime the Company installer and verifier ran in (`bootstrap/lib/common.sh`
//! `log_line`/`info`/`warn`/`die`/`run_root`/`stage_status`/`stage_mark`): exported variables,
//! `>/dev/null 2>&1` redirections, the captured stdout of a read-back, external commands and
//! the state file (docs/spec/company-stages.md §2, §7).
//!
//! The process environment is never changed (`unsafe_code` is forbidden): `export` goes to an
//! overlay that every child process receives, like the Shell's exported variables.

use std::cell::{Cell, RefCell};
use std::collections::BTreeMap;
use std::fs;
use std::io::{Read as _, Write as _};
use std::os::unix::fs::{MetadataExt as _, OpenOptionsExt as _, PermissionsExt as _};
use std::path::Path;
use std::process::{Command, Stdio};
use std::time::{SystemTime, UNIX_EPOCH};

use oaos_shared::{secrets, state};

/// How a step ended when it did not succeed: a return code (`return 3`, `return 1`) or `die`
/// (an ERROR line, then the Shell process exits 1 without recording the stage).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Stop {
    Code(i32),
    Die,
}

pub type Res<T = ()> = Result<T, Stop>;

pub const BLOCKED: Stop = Stop::Code(3);
pub const FAILED: Stop = Stop::Code(1);

/// The exit code a step leaves (`die` exits 1).
pub fn code_of<T>(result: &Res<T>) -> i32 {
    match result {
        Ok(_) => 0,
        Err(Stop::Code(code)) => *code,
        Err(Stop::Die) => 1,
    }
}

/// Company edition and its stage list (`OAOS_STATE_EDITION`, `OAOS_STAGES`).
pub const EDITION: &str = "company";
pub const STAGES: [&str; 20] = [
    "c01", "c02", "c03", "c04", "c05", "c06", "c07", "c08", "c09", "c10", "c11", "c12", "c13",
    "c14", "c15", "c16", "c17", "c18", "c19", "c20",
];

pub struct Ctx {
    /// `repo_root` of the Shell scripts (`OAOS_REPO_ROOT`, set by the delegating entry point).
    pub repo: String,
    overlay: RefCell<BTreeMap<String, Option<String>>>,
    quiet_out: Cell<u32>,
    quiet_err: Cell<u32>,
    capture: RefCell<Option<Vec<u8>>>,
    tz_offset: Cell<Option<i64>>,
    user: RefCell<Option<String>>,
    pub dry_run: Cell<bool>,
}

/// Where a child's stdout or stderr goes.
pub enum Io {
    /// The terminal (or the read-back capture); honours the current redirections.
    Show,
    Null,
    Capture,
    File(fs::File),
}

pub struct Run<'a> {
    ctx: &'a Ctx,
    argv: Vec<String>,
    env: Vec<(String, Option<String>)>,
    stdin: Option<Vec<u8>>,
    stdin_file: Option<fs::File>,
    out: Io,
    err: Io,
    root: bool,
}

pub struct Done {
    pub code: i32,
    raw: Vec<u8>,
}

impl Done {
    pub fn ok(&self) -> bool {
        self.code == 0
    }
    /// `$(...)`: stdout without trailing newlines.
    pub fn text(&self) -> String {
        let text = String::from_utf8_lossy(&self.raw);
        text.trim_end_matches('\n').to_owned()
    }
    pub fn raw(&self) -> &[u8] {
        &self.raw
    }
}

impl<'a> Run<'a> {
    pub fn arg(mut self, arg: impl Into<String>) -> Self {
        self.argv.push(arg.into());
        self
    }
    pub fn args<I, S>(mut self, args: I) -> Self
    where
        I: IntoIterator<Item = S>,
        S: Into<String>,
    {
        self.argv.extend(args.into_iter().map(Into::into));
        self
    }
    pub fn env(mut self, key: &str, value: impl Into<String>) -> Self {
        self.env.push((key.to_owned(), Some(value.into())));
        self
    }
    pub fn env_remove(mut self, key: &str) -> Self {
        self.env.push((key.to_owned(), None));
        self
    }
    pub fn stdin(mut self, data: impl Into<Vec<u8>>) -> Self {
        self.stdin = Some(data.into());
        self
    }
    pub fn stdin_file(mut self, file: fs::File) -> Self {
        self.stdin_file = Some(file);
        self
    }
    /// `> /dev/null`
    pub fn out_null(mut self) -> Self {
        self.out = Io::Null;
        self
    }
    /// `2> /dev/null`
    pub fn err_null(mut self) -> Self {
        self.err = Io::Null;
        self
    }
    /// `> /dev/null 2>&1`
    pub fn quiet(self) -> Self {
        self.out_null().err_null()
    }
    /// `$(...)` (stderr unchanged)
    pub fn capture(mut self) -> Self {
        self.out = Io::Capture;
        self
    }
    /// `$(... 2>&1)`
    pub fn capture_all(mut self) -> Self {
        self.out = Io::Capture;
        self.err = Io::Capture;
        self
    }
    pub fn out_file(mut self, file: fs::File) -> Self {
        self.out = Io::File(file);
        self
    }
    /// `run_root CMD...` (common.sh): root, `sudo -n`, or a WARN and 3.
    pub fn root(mut self) -> Self {
        self.root = true;
        self
    }

    pub fn run(self) -> Done {
        let ctx = self.ctx;
        let mut argv = self.argv;
        let err_hidden = matches!(self.err, Io::Null) || ctx.quiet_err.get() > 0;
        if self.root {
            if ctx.dry_run.get() {
                ctx.info(&format!("Would run as root: {}", argv.join(" ")));
                return Done {
                    code: 0,
                    raw: Vec::new(),
                };
            }
            if rustix::process::geteuid().as_raw() != 0 {
                if ctx.have("sudo") && ctx.cmd("sudo").args(["-n", "true"]).quiet().run().ok() {
                    argv.splice(0..0, ["sudo".to_owned(), "-n".to_owned()]);
                } else {
                    let line = format!("Root access unavailable; item blocked: {}", argv.join(" "));
                    if err_hidden {
                        ctx.log_line("WARN", &line, Sink::FileOnly);
                    } else {
                        ctx.warn(&line);
                    }
                    return Done {
                        code: 3,
                        raw: Vec::new(),
                    };
                }
            }
        }
        let Some(program) = argv.first().and_then(|p| ctx.which(p)) else {
            return Done {
                code: 127,
                raw: Vec::new(),
            };
        };
        let mut command = Command::new(program);
        command.args(&argv[1..]);
        ctx.apply_env(&mut command);
        for (key, value) in &self.env {
            match value {
                Some(value) => command.env(key, value),
                None => command.env_remove(key),
            };
        }
        let input = self.stdin;
        if let Some(file) = self.stdin_file {
            command.stdin(Stdio::from(file));
        } else if input.is_some() {
            command.stdin(Stdio::piped());
        }
        let out_shown_capture = matches!(self.out, Io::Show) && ctx.capture.borrow().is_some();
        let out_null = matches!(self.out, Io::Null)
            || (matches!(self.out, Io::Show) && ctx.quiet_out.get() > 0);
        let both = matches!(self.out, Io::Capture) && matches!(self.err, Io::Capture);
        match self.out {
            _ if out_null => {
                command.stdout(Stdio::null());
            }
            Io::Capture => {
                command.stdout(Stdio::piped());
            }
            Io::File(file) => {
                command.stdout(Stdio::from(file));
            }
            Io::Show | Io::Null => {
                if out_shown_capture {
                    command.stdout(Stdio::piped());
                } else {
                    let _ = std::io::stdout().flush();
                }
            }
        }
        match self.err {
            _ if err_hidden => {
                command.stderr(Stdio::null());
            }
            Io::Capture => {
                command.stderr(Stdio::piped());
            }
            Io::File(file) => {
                command.stderr(Stdio::from(file));
            }
            Io::Show | Io::Null => {}
        }
        let (code, raw) = if both {
            // `2>&1` into one capture: both ends go to the same pipe, in write order.
            match os_pipe() {
                Some((reader, writer)) => {
                    let writer2 = writer.try_clone();
                    match writer2 {
                        Ok(writer2) => {
                            command.stdout(Stdio::from(writer));
                            command.stderr(Stdio::from(writer2));
                            spawn_collect(command, input, Some(reader))
                        }
                        Err(_) => (127, Vec::new()),
                    }
                }
                None => (127, Vec::new()),
            }
        } else {
            spawn_collect(command, input, None)
        };
        if out_shown_capture && !out_null {
            ctx.out_bytes(&raw);
            return Done {
                code,
                raw: Vec::new(),
            };
        }
        Done { code, raw }
    }
}

fn os_pipe() -> Option<(fs::File, fs::File)> {
    let (reader, writer) = rustix::pipe::pipe().ok()?;
    Some((fs::File::from(reader), fs::File::from(writer)))
}

/// Runs the command; returns the exit code (128+signal like bash) and stdout (or the shared
/// `2>&1` pipe when `merged` is given).
fn spawn_collect(
    mut command: Command,
    input: Option<Vec<u8>>,
    merged: Option<fs::File>,
) -> (i32, Vec<u8>) {
    let mut child = match command.spawn() {
        Ok(child) => child,
        Err(_) => return (127, Vec::new()),
    };
    // The command builder still holds the write ends of a merged pipe; drop them so the
    // reader sees end-of-file when the child exits.
    drop(command);
    let writer = input.and_then(|data| {
        let mut stdin = child.stdin.take()?;
        Some(std::thread::spawn(move || {
            let _ = stdin.write_all(&data);
        }))
    });
    let mut raw = Vec::new();
    if let Some(mut reader) = merged {
        let _ = reader.read_to_end(&mut raw);
    } else if let Some(mut stdout) = child.stdout.take() {
        let stderr = child.stderr.take().map(|mut stderr| {
            std::thread::spawn(move || {
                let mut sink = Vec::new();
                let _ = stderr.read_to_end(&mut sink);
            })
        });
        let _ = stdout.read_to_end(&mut raw);
        if let Some(handle) = stderr {
            let _ = handle.join();
        }
    } else if let Some(mut stderr) = child.stderr.take() {
        let mut sink = Vec::new();
        let _ = stderr.read_to_end(&mut sink);
    }
    if let Some(handle) = writer {
        let _ = handle.join();
    }
    let code = match child.wait() {
        Ok(status) => exit_code(status),
        Err(_) => 127,
    };
    (code, raw)
}

pub fn exit_code(status: std::process::ExitStatus) -> i32 {
    use std::os::unix::process::ExitStatusExt as _;
    status
        .code()
        .unwrap_or_else(|| 128 + status.signal().unwrap_or(0))
}

#[derive(Clone, Copy)]
enum Sink {
    Out,
    Err,
    FileOnly,
}

impl Ctx {
    pub fn new(repo: String) -> Self {
        Self {
            repo,
            overlay: RefCell::new(BTreeMap::new()),
            quiet_out: Cell::new(0),
            quiet_err: Cell::new(0),
            capture: RefCell::new(None),
            tz_offset: Cell::new(None),
            user: RefCell::new(None),
            dry_run: Cell::new(false),
        }
    }

    // --- Variables -----------------------------------------------------------------------

    /// `${NAME-}` with the exported overlay first (None = unset).
    pub fn var(&self, key: &str) -> Option<String> {
        if let Some(value) = self.overlay.borrow().get(key) {
            return value.clone();
        }
        std::env::var(key).ok()
    }
    /// `${NAME:-}`
    pub fn get(&self, key: &str) -> String {
        self.var(key).unwrap_or_default()
    }
    /// `${NAME:-default}`
    pub fn get_or(&self, key: &str, default: &str) -> String {
        match self.var(key) {
            Some(value) if !value.is_empty() => value,
            _ => default.to_owned(),
        }
    }
    /// `export NAME=value`
    pub fn export(&self, key: &str, value: &str) {
        self.overlay
            .borrow_mut()
            .insert(key.to_owned(), Some(value.to_owned()));
    }
    /// Applies the exported overlay to a command started outside `cmd()`.
    pub fn apply_env(&self, command: &mut Command) {
        for (key, value) in self.overlay.borrow().iter() {
            match value {
                Some(value) => command.env(key, value),
                None => command.env_remove(key),
            };
        }
    }
    /// Runs `f` like a child process (`bash script.sh`): its exports do not reach the caller.
    pub fn subshell<T>(&self, f: impl FnOnce() -> T) -> T {
        let saved = self.overlay.borrow().clone();
        let result = f();
        *self.overlay.borrow_mut() = saved;
        result
    }
    pub fn home(&self) -> String {
        self.get("HOME")
    }
    pub fn path(&self, rel: &str) -> String {
        format!("{}/{rel}", self.repo)
    }

    // --- Output and logs -----------------------------------------------------------------

    /// `cmd > /dev/null 2>&1` around a block of Shell code.
    pub fn quietly<T>(&self, f: impl FnOnce() -> T) -> T {
        self.redirect(true, true, f)
    }
    pub fn redirect<T>(&self, out: bool, err: bool, f: impl FnOnce() -> T) -> T {
        if out {
            self.quiet_out.set(self.quiet_out.get() + 1);
        }
        if err {
            self.quiet_err.set(self.quiet_err.get() + 1);
        }
        let result = f();
        if out {
            self.quiet_out.set(self.quiet_out.get() - 1);
        }
        if err {
            self.quiet_err.set(self.quiet_err.get() - 1);
        }
        result
    }
    /// Starts capturing stdout (the read-back subshell's `> "$evidence_out"`).
    pub fn begin_capture(&self) {
        *self.capture.borrow_mut() = Some(Vec::new());
    }
    pub fn end_capture(&self) -> Vec<u8> {
        self.capture.borrow_mut().take().unwrap_or_default()
    }

    pub fn out_bytes(&self, bytes: &[u8]) {
        if self.quiet_out.get() > 0 {
            return;
        }
        if let Some(buffer) = self.capture.borrow_mut().as_mut() {
            buffer.extend_from_slice(bytes);
            return;
        }
        let mut out = std::io::stdout().lock();
        let _ = out.write_all(bytes);
        let _ = out.flush();
    }
    /// `printf '%s' TEXT` to stdout.
    pub fn out(&self, text: &str) {
        self.out_bytes(text.as_bytes());
    }
    fn err_bytes(&self, bytes: &[u8]) {
        if self.quiet_err.get() > 0 {
            return;
        }
        let _ = std::io::stdout().flush();
        let _ = std::io::stderr().write_all(bytes);
    }
    /// `printf ... >&2`
    pub fn err(&self, text: &str) {
        self.err_bytes(text.as_bytes());
    }

    pub fn info(&self, message: &str) {
        self.log_line("INFO", message, Sink::Out);
    }
    pub fn warn(&self, message: &str) {
        self.log_line("WARN", message, Sink::Err);
    }
    /// `die`: an ERROR line; the caller returns `Stop::Die`.
    pub fn die(&self, message: &str) -> Stop {
        self.log_line("ERROR", message, Sink::Err);
        Stop::Die
    }

    fn log_line(&self, level: &str, message: &str, sink: Sink) {
        let (stamp, day) = self.local_now();
        let line = secrets::redact(&format!("{stamp} [{level}] {message}\n"));
        let to_file = !(self.get("OAOS_NO_LOG_FILE") == "1" || self.dry_run.get());
        if to_file {
            let name = self.get_or("OAOS_LOG_NAME", "install");
            let file = format!("{}/.oaos/logs/{name}-{day}.log", self.home());
            append_log(&file, &line);
        }
        match sink {
            Sink::Out => self.out(&line),
            Sink::Err => self.err(&line),
            Sink::FileOnly => {}
        }
    }

    /// `date '+%Y-%m-%dT%H:%M:%S%z'` and `date +%Y%m%d` in local time (offset from `date +%z`).
    fn local_now(&self) -> (String, String) {
        let offset = if let Some(offset) = self.tz_offset.get() {
            offset
        } else {
            let text = self
                .cmd("date")
                .arg("+%z")
                .capture()
                .err_null()
                .run()
                .text();
            let offset = parse_offset(&text).unwrap_or(0);
            self.tz_offset.set(Some(offset));
            offset
        };
        let seconds = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_or(0, |d| i64::try_from(d.as_secs()).unwrap_or(0))
            + offset;
        let (y, m, d) = civil(seconds.div_euclid(86_400));
        let rest = seconds.rem_euclid(86_400);
        let sign = if offset < 0 { '-' } else { '+' };
        let abs = offset.abs();
        (
            format!(
                "{y:04}-{m:02}-{d:02}T{:02}:{:02}:{:02}{sign}{:02}{:02}",
                rest / 3600,
                rest % 3600 / 60,
                rest % 60,
                abs / 3600,
                abs % 3600 / 60
            ),
            format!("{y:04}{m:02}{d:02}"),
        )
    }

    // --- Commands ------------------------------------------------------------------------

    pub fn cmd(&self, program: &str) -> Run<'_> {
        Run {
            ctx: self,
            argv: vec![program.to_owned()],
            env: Vec::new(),
            stdin: None,
            stdin_file: None,
            out: Io::Show,
            err: Io::Show,
            root: false,
        }
    }

    /// `command -v NAME` for an external program (PATH of the overlay).
    pub fn which(&self, name: &str) -> Option<String> {
        if name.contains('/') {
            return is_executable(Path::new(name)).then(|| name.to_owned());
        }
        let path = self.get("PATH");
        path.split(':').find_map(|dir| {
            let dir = if dir.is_empty() { "." } else { dir };
            let candidate = format!("{dir}/{name}");
            is_executable(Path::new(&candidate)).then_some(candidate)
        })
    }
    /// `have_cmd`
    pub fn have(&self, name: &str) -> bool {
        self.which(name).is_some()
    }

    /// `id -un`
    pub fn user(&self) -> String {
        if let Some(user) = self.user.borrow().as_ref() {
            return user.clone();
        }
        let user = self.cmd("id").arg("-un").capture().err_null().run().text();
        *self.user.borrow_mut() = Some(user.clone());
        user
    }

    // --- Clock (`date`, an external command in the Shell and mocked by the C17 smoke) -------

    pub fn date(&self, args: &[&str]) -> String {
        self.cmd("date")
            .args(args.iter().copied())
            .capture()
            .run()
            .text()
    }
    /// `date -u +%Y%m%dT%H%M%SZ`
    pub fn utc_stamp(&self) -> String {
        self.date(&["-u", "+%Y%m%dT%H%M%SZ"])
    }
    /// `date -u +%Y-%m-%dT%H:%M:%SZ`
    pub fn utc_iso(&self) -> String {
        self.date(&["-u", "+%Y-%m-%dT%H:%M:%SZ"])
    }
    /// `date +%s`
    pub fn epoch(&self) -> i64 {
        self.date(&["+%s"]).trim().parse().unwrap_or(0)
    }

    // --- State (`stage_status`, `stage_mark`, `state_valid`) ------------------------------

    pub fn state_file(&self) -> String {
        format!("{}/.oaos-install/company-state.json", self.home())
    }
    pub fn state_valid(&self) -> bool {
        let path = self.state_file();
        if fs::symlink_metadata(&path).is_err() {
            return true;
        }
        fs::read_to_string(&path)
            .ok()
            .is_some_and(|text| serde_json::from_str::<serde_json::Value>(&text).is_ok())
    }
    pub fn read_state(&self) -> Option<serde_json::Value> {
        let text = fs::read_to_string(self.state_file()).ok()?;
        serde_json::from_str(&text).ok()
    }
    pub fn stage_status(&self, name: &str) -> String {
        if !Path::new(&self.state_file()).is_file() {
            return "pending".into();
        }
        match self.read_state() {
            Some(value) => state::status(&value, name, EDITION),
            None => String::new(),
        }
    }
    pub fn stage_mark(&self, name: &str, status: &str, detail: &str) -> Res {
        let stages = STAGES.join(" ");
        if state::check_config(EDITION, &stages).is_err() {
            return Err(self.die("Invalid edition stage configuration."));
        }
        if !STAGES.contains(&name) {
            return Err(self.die("Invalid stage name."));
        }
        if self.dry_run.get() {
            return Err(self.die("Internal error: state write during dry run."));
        }
        let file = self.state_file();
        if let Some(dir) = Path::new(&file).parent() {
            let _ = fs::create_dir_all(dir);
        }
        let old = if Path::new(&file).is_file() {
            match self.read_state() {
                Some(value) => value,
                None => return Err(self.die("Failed to write state file.")),
            }
        } else {
            serde_json::json!({})
        };
        let new = state::mark(
            &old,
            EDITION,
            &stages,
            name,
            status,
            detail,
            &self.utc_iso(),
        )
        .map_err(|message| self.die(&message))?;
        state::write(Path::new(&file), &new).map_err(|_| self.die("Failed to write state file."))
    }
}

fn append_log(file: &str, line: &str) {
    let path = Path::new(file);
    if let Some(dir) = path.parent() {
        let _ = fs::create_dir_all(dir);
    }
    let handle = fs::OpenOptions::new()
        .create(true)
        .append(true)
        .mode(0o600)
        .open(path);
    let _ = fs::set_permissions(path, fs::Permissions::from_mode(0o600));
    if let Ok(mut handle) = handle {
        let _ = handle.write_all(line.as_bytes());
    }
}

fn is_executable(path: &Path) -> bool {
    fs::metadata(path).is_ok_and(|m| m.is_file() && m.permissions().mode() & 0o111 != 0)
}

fn parse_offset(text: &str) -> Option<i64> {
    let text = text.trim();
    if text.len() != 5 {
        return None;
    }
    let sign = match text.as_bytes()[0] {
        b'+' => 1,
        b'-' => -1,
        _ => return None,
    };
    let hours: i64 = text[1..3].parse().ok()?;
    let minutes: i64 = text[3..5].parse().ok()?;
    Some(sign * (hours * 3600 + minutes * 60))
}

/// Civil date from days since 1970-01-01 (Howard Hinnant).
pub fn civil(days: i64) -> (i64, i64, i64) {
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

// --- Files (`stat`, `mktemp`, `install`, `cp`) --------------------------------------------

/// `stat -c %a PATH` (no symlink follow) as a number, e.g. 0o600.
pub fn mode(path: &str) -> Option<u32> {
    fs::symlink_metadata(path).ok().map(|m| m.mode() & 0o7777)
}
/// `[[ $(stat -c %U PATH) == "$(id -un)" ]]`
pub fn owned_by_me(path: &str) -> bool {
    fs::symlink_metadata(path).is_ok_and(|m| m.uid() == rustix::process::geteuid().as_raw())
}
/// `[[ -f PATH ]]`
pub fn is_file(path: &str) -> bool {
    Path::new(path).is_file()
}
/// `[[ -d PATH ]]`
pub fn is_dir(path: &str) -> bool {
    Path::new(path).is_dir()
}
/// `[[ -e PATH ]]`
pub fn exists(path: &str) -> bool {
    Path::new(path).exists()
}
/// `[[ -s PATH ]]`
pub fn non_empty(path: &str) -> bool {
    fs::metadata(path).is_ok_and(|m| m.len() > 0)
}
/// `[[ -w PATH ]]`
pub fn writable(path: &str) -> bool {
    rustix::fs::access(path, rustix::fs::Access::WRITE_OK).is_ok()
}
/// `[[ -r PATH ]]`
pub fn readable(path: &str) -> bool {
    rustix::fs::access(path, rustix::fs::Access::READ_OK).is_ok()
}
/// `[[ -x PATH ]]`
pub fn executable(path: &str) -> bool {
    rustix::fs::access(path, rustix::fs::Access::EXEC_OK).is_ok()
}
/// `[[ -S PATH ]]` (follows a link, like test)
pub fn is_socket(path: &str) -> bool {
    use std::os::unix::fs::FileTypeExt as _;
    fs::metadata(path).is_ok_and(|m| m.file_type().is_socket())
}
/// `[[ -L PATH ]]`
pub fn is_link(path: &str) -> bool {
    fs::symlink_metadata(path).is_ok_and(|m| m.file_type().is_symlink())
}
pub fn chmod(path: &str, mode: u32) -> bool {
    fs::set_permissions(path, fs::Permissions::from_mode(mode)).is_ok()
}
pub fn read_text(path: &str) -> Option<String> {
    fs::read(path)
        .ok()
        .map(|b| String::from_utf8_lossy(&b).into_owned())
}
/// `cmp -s A B`
pub fn same_content(a: &str, b: &str) -> bool {
    match (fs::read(a), fs::read(b)) {
        (Ok(a), Ok(b)) => a == b,
        _ => false,
    }
}

fn random_suffix(count: usize) -> Option<String> {
    const ALPHABET: &[u8] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789";
    let mut bytes = vec![0u8; count];
    getrandom::fill(&mut bytes).ok()?;
    Some(
        bytes
            .iter()
            .map(|b| char::from(ALPHABET[usize::from(*b) % ALPHABET.len()]))
            .collect(),
    )
}

/// `mktemp -d PREFIX.XXXXXX` (0700). `template` ends with the X run.
pub fn mktemp_dir(template: &str) -> Option<String> {
    let base = template.trim_end_matches('X');
    let count = template.len() - base.len();
    for _ in 0..100 {
        let path = format!("{base}{}", random_suffix(count)?);
        match fs::create_dir(&path) {
            Ok(()) => {
                chmod(&path, 0o700);
                return Some(path);
            }
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {}
            Err(_) => return None,
        }
    }
    None
}
/// `mktemp` (0600 file in `$TMPDIR` or /tmp).
pub fn mktemp_file(ctx: &Ctx) -> Option<String> {
    let dir = ctx.get_or("TMPDIR", "/tmp");
    mktemp_file_at(&format!("{}/tmp.XXXXXXXXXX", dir.trim_end_matches('/')))
}
pub fn mktemp_file_at(template: &str) -> Option<String> {
    let base = template.trim_end_matches('X');
    let count = template.len() - base.len();
    for _ in 0..100 {
        let path = format!("{base}{}", random_suffix(count)?);
        match fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(&path)
        {
            Ok(_) => return Some(path),
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {}
            Err(_) => return None,
        }
    }
    None
}
/// `install -m MODE SRC DST`
pub fn install_file(src: &str, dst: &str, mode: u32) -> bool {
    let Ok(data) = fs::read(src) else {
        return false;
    };
    let _ = fs::remove_file(dst);
    let written = fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(dst)
        .and_then(|mut file| file.write_all(&data));
    written.is_ok() && chmod(dst, mode)
}
/// `install -d -m MODE DIR...`
pub fn install_dir(dir: &str, mode: u32) -> bool {
    fs::create_dir_all(dir).is_ok() && chmod(dir, mode)
}
/// `cp -- SRC DST` (`preserve`: `cp -p`, mode and times).
pub fn copy(src: &str, dst: &str, preserve: bool) -> bool {
    let Ok(meta) = fs::metadata(src) else {
        return false;
    };
    let Ok(data) = fs::read(src) else {
        return false;
    };
    let existed = Path::new(dst).exists();
    let file = fs::OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(true)
        .mode(meta.mode() & 0o777)
        .open(dst);
    let Ok(mut file) = file else {
        return false;
    };
    if file.write_all(&data).is_err() {
        return false;
    }
    if preserve {
        let times = fs::FileTimes::new()
            .set_accessed(meta.accessed().unwrap_or(SystemTime::now()))
            .set_modified(meta.modified().unwrap_or(SystemTime::now()));
        let _ = file.set_times(times);
        return chmod(dst, meta.mode() & 0o7777);
    }
    if !existed {
        // A new file gets the source mode minus the umask (cp default).
        return true;
    }
    true
}
/// `(umask 077; printf ... > FILE)`: a new or truncated 0600 file.
pub fn write_private(path: &str, text: &str) -> bool {
    fs::OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(true)
        .mode(0o600)
        .open(path)
        .and_then(|mut file| file.write_all(text.as_bytes()))
        .is_ok()
}
/// `cat > FILE <<EOF` (default umask).
pub fn write_text(path: &str, text: &str) -> bool {
    fs::write(path, text).is_ok()
}
/// `sha256sum FILE` digest.
pub fn sha256_file(path: &str) -> Option<String> {
    use sha2::Digest as _;
    let data = fs::read(path).ok()?;
    let digest = sha2::Sha256::digest(&data);
    Some(digest.iter().map(|b| format!("{b:02x}")).collect())
}
