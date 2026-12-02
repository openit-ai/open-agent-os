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
