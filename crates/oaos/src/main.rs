use std::io::Write as _;
use std::process::ExitCode;

use oaos::{Command, EXIT_FAIL, EXIT_PASS, help_text, parse, version_text};

fn main() -> ExitCode {
    let code = match parse(std::env::args().skip(1)) {
        Ok(Command::Help) => emit(&help_text()),
        Ok(Command::Version { json }) => emit(&version_text(json)),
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
