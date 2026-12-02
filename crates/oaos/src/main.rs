use std::io::Write as _;
use std::process::ExitCode;

use oaos::{
    Command, EXIT_BLOCKED, EXIT_FAIL, EXIT_PASS, env_file, help_text, json_object, parse,
    version_text,
};

fn main() -> ExitCode {
    let code = match parse(std::env::args().skip(1)) {
        Ok(Command::Help) => emit(&help_text()),
        Ok(Command::Version { json }) => emit(&version_text(json)),
        Ok(Command::EnvGet { key, file }) => {
            match oaos_env::read_env(&env_file(file.as_deref())).get(&key) {
                Some(value) => emit(&format!("{value}\n")),
                None => EXIT_FAIL,
            }
        }
        Ok(Command::StateGet { name, opts }) => match oaos::state::read(&opts.file()) {
            Ok(state) => emit(&format!(
                "{}\n",
                oaos::state::status(&state, &name, &opts.edition())
            )),
            Err(message) => fail(&message),
        },
        Ok(Command::StateValidate { opts }) => match oaos::state::read(&opts.file()) {
            Ok(_) => EXIT_PASS,
            Err(message) => fail(&message),
        },
        Ok(Command::StateMark {
            name,
            status,
            detail,
            opts,
        }) => {
            let file = opts.file();
            let result = oaos::state::read(&file).and_then(|old| {
                let now = oaos::state::now_utc();
                oaos::state::mark(
                    &old,
                    &opts.edition(),
                    &opts.stages(),
                    &name,
                    &status,
                    &detail,
                    &now,
                )
            });
            match result.and_then(|new| oaos::state::write(&file, &new)) {
                Ok(()) => EXIT_PASS,
                Err(message) => fail(&message),
            }
        }
        Ok(Command::Redact) => {
            let mut text = String::new();
            match std::io::Read::read_to_string(&mut std::io::stdin(), &mut text) {
                Ok(_) => emit(&oaos::secrets::redact(&text)),
                Err(_) => fail("stdin is not readable UTF-8 text"),
            }
        }
        Ok(Command::ScanSecrets { paths, opts, list }) => {
            let report = oaos::secrets::scan(&paths, &opts);
            let mut out = format!("{}\n", report.matches);
            if list {
                for location in &report.locations {
                    out.push_str(location);
                    out.push('\n');
                }
            }
            for path in &report.unreadable {
                eprintln!("oaos: cannot read {path}");
            }
            match emit(&out) {
                EXIT_PASS if !report.unreadable.is_empty() => EXIT_BLOCKED,
                EXIT_PASS if report.matches > 0 => EXIT_FAIL,
                code => code,
            }
        }
        Ok(Command::Platform(cmd)) => platform(cmd),
        Ok(Command::InstallPersonal(args)) => oaos::install::run(&args),
        Ok(Command::InstallProject(args)) => oaos::install::run_project(&args),
        Ok(Command::MigratePersonalToProject(args)) => oaos::install::personal_to_project(&args),
        Ok(Command::VerifyPersonal(args)) => oaos::install::verify_personal(&args),
        Ok(Command::VerifyProject(args)) => oaos::install::verify_project(&args),
        Ok(Command::ProbeTelegram { api_base, timeout }) => {
            let test_mode = std::env::var("OAOS_TEST_MODE").is_ok_and(|v| v == "1");
            match read_secret() {
                Some(token) => {
                    let out = oaos::probe::telegram(
                        &token,
                        &api_base,
                        test_mode,
                        std::time::Duration::from_secs(timeout),
                    );
                    let _ = emit(&out.phrase());
                    out.exit_code()
                }
                None => fail("the token must arrive on stdin (one line)"),
            }
        }
        Ok(Command::ProbeMail {
            kind,
            login,
            host,
            port,
            plain,
            timeout,
        }) => {
            let test_mode = std::env::var("OAOS_TEST_MODE").is_ok_and(|v| v == "1");
            if plain && !test_mode {
                fail("--plain is only for OAOS_TEST_MODE=1 smoke-test servers")
            } else {
                match read_secret() {
                    Some(password) => {
                        let t = std::time::Duration::from_secs(timeout);
                        let out = if kind == "imap" {
                            oaos::probe::imap(
                                &login,
                                &password,
                                &host,
                                port.unwrap_or(993),
                                plain,
                                t,
                            )
                        } else {
                            oaos::probe::smtp(
                                &login,
                                &password,
                                &host,
                                port.unwrap_or(587),
                                plain,
                                t,
                            )
                        };
                        let phrase = match out {
                            oaos::probe::Outcome::Network => "connection failed".to_owned(),
                            ref other => other.phrase(),
                        };
                        let _ = emit(&phrase);
                        out.exit_code()
                    }
                    None => fail("the password must arrive on stdin (one line)"),
                }
            }
        }
        Ok(Command::VerifyReport { json }) => {
            let mut text = String::new();
            match std::io::Read::read_to_string(&mut std::io::stdin(), &mut text)
                .map_err(|e| e.to_string())
                .and_then(|_| oaos::verify::parse(&text))
            {
                Ok(rows) => {
                    let out = if json {
                        oaos::verify::json(&rows)
                    } else {
                        oaos::verify::table(&rows)
                    };
                    match emit(&out) {
                        EXIT_PASS => oaos::verify::exit_code(&rows),
                        code => code,
                    }
                }
                Err(why) => {
                    eprintln!("oaos: verify report: {why}");
                    EXIT_BLOCKED
                }
            }
        }
        Ok(Command::EnvDump { file }) => emit(&json_object(&oaos_env::read_env(&env_file(
            file.as_deref(),
        )))),
        Err(err) => {
            eprintln!("oaos: {}\nRun `oaos help` for usage.", err.0);
            EXIT_FAIL
        }
    };
    ExitCode::from(u8::try_from(code).unwrap_or(1))
}

fn platform(cmd: oaos::PlatformCmd) -> i32 {
    use oaos::PlatformCmd as P;
    use oaos::platform as p;
    let get = |k: &str| std::env::var(k).ok();
    match cmd {
        P::Detect => match p::detect() {
            Ok(lane) => emit(&format!("{lane}\n")),
            Err(why) => {
                eprintln!("BLOCKED: {why}");
                EXIT_BLOCKED
            }
        },
        P::Arch => emit(&format!("{}\n", p::arch())),
        P::HermesHome => match p::hermes_home(&get) {
            Ok(path) => emit(&format!("{}\n", path.display())),
            Err(why) => fail(&why),
        },
        P::Path(name) => match p::path(&name, &get) {
            Ok(path) => emit(&format!("{}\n", path.display())),
            Err(why) => fail(&why),
        },
        P::Sha256(file) => match p::sha256(std::path::Path::new(&file)) {
            Ok(hex) => emit(&format!("{hex}\n")),
            Err(why) => fail(&why),
        },
        P::FileCheck(file) => match p::file_check(std::path::Path::new(&file)) {
            p::FileCheck::Ok => EXIT_PASS,
            p::FileCheck::Unsafe(why) => fail(&format!("{file}: {why}")),
            p::FileCheck::Unsupported => {
                eprintln!("BLOCKED: file-check uses Windows ACLs; run the Shell check");
                EXIT_BLOCKED
            }
        },
        P::LoopbackOnly(addrs) => {
            if addrs.iter().all(|a| p::is_loopback(a)) {
                EXIT_PASS
            } else {
                EXIT_FAIL
            }
        }
    }
}

/// One secret line from stdin (a trailing newline is removed); empty or multi-line is refused.
fn read_secret() -> Option<String> {
    let mut text = String::new();
    std::io::Read::read_to_string(&mut std::io::stdin(), &mut text).ok()?;
    let value = text.strip_suffix('\n').unwrap_or(&text);
    let value = value.strip_suffix('\r').unwrap_or(value);
    (!value.is_empty() && !value.contains(['\n', '\r'])).then(|| value.to_owned())
}

fn emit(text: &str) -> i32 {
    let mut stdout = std::io::stdout().lock();
    match stdout
        .write_all(text.as_bytes())
        .and_then(|()| stdout.flush())
    {
        Ok(()) => EXIT_PASS,
        Err(_) => EXIT_FAIL,
    }
}

fn fail(message: &str) -> i32 {
    eprintln!("oaos: {message}");
    EXIT_FAIL
}
