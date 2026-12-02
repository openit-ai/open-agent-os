// SPDX-License-Identifier: BUSL-1.1
// Company edition: see LICENSE-COMPANY at the repository root.
//! `oaos-company serve`: the long-running Company console service (ADR 0003 R3-b,
//! docs/spec/company-service.md).
//!
//! * `oaos-company serve` — `editions/company/app/console_app.py` (C10 and later: G10 setup,
//!   one-time login, console). Listens on 127.0.0.1:8765.
//! * `oaos-company serve --stage c09` — `editions/company/app/console.py` (the C09 console
//!   until C10 replaces the unit). Listens on 127.0.0.1:`$OAOS_COMPANY_CONSOLE_PORT` (8765).
//!
//! Exit codes: 3 BLOCKED (console secret missing, unsupported libpq setting) · 1 cannot listen
//! or usage · the process otherwise runs until stopped. Nothing is logged per request; failures
//! are logged by class only (never a value, token, code or server message).

pub mod c09;
pub mod console;
pub mod db;
pub mod http;
pub mod project_api;
pub mod pyjson;
pub mod util;

use std::collections::HashMap;
use std::ffi::OsString;
use std::sync::Arc;

const WORKERS: usize = 8;

pub const USAGE: &str = "Usage: oaos-company serve [--stage c09]\n";

fn environ() -> HashMap<String, String> {
    std::env::vars_os()
        .filter_map(|(k, v)| Some((k.into_string().ok()?, v.into_string().ok()?)))
        .collect()
}

fn blocked_settings(env: &HashMap<String, String>) -> Option<i32> {
    let names = db::unsupported(env);
    if names.is_empty() {
        return None;
    }
    eprintln!(
        "BLOCKED: oaos-company serve does not implement these libpq settings: {}. \
         Keep the Python console for this environment.",
        names.join(", ")
    );
    Some(3)
}

fn serve<F>(port: u16, handler: F) -> i32
where
    F: Fn(&mut tiny_http::Request) -> (http::Reply, &'static str) + Send + Sync + 'static,
{
    let server = match tiny_http::Server::http(("127.0.0.1", port)) {
        Ok(server) => Arc::new(server),
        Err(_) => {
            eprintln!("Company console could not listen on 127.0.0.1:{port}.");
            return 1;
        }
    };
    let handler = Arc::new(handler);
    let workers: Vec<_> = (0..WORKERS)
        .map(|_| {
            let (server, handler) = (Arc::clone(&server), Arc::clone(&handler));
            std::thread::spawn(move || {
                for mut request in server.incoming_requests() {
                    let (reply, name) = handler(&mut request);
                    http::send(request, reply, name);
                }
            })
        })
        .collect();
    for worker in workers {
        let _ = worker.join();
    }
    0
}

fn serve_c10() -> i32 {
    let env = environ();
    if console::console_secret(&env).is_none() {
        eprintln!("Company console secret is missing.");
        return 3;
    }
    if env.get("OAOS_COMPANY_COOKIE_SECURE").map(String::as_str) == Some("0")
        && !console::insecure_cookie_allowed(&env)
    {
        eprintln!("OAOS_COMPANY_COOKIE_SECURE=0 ignored outside an explicit local test run.");
    }
    if let Some(code) = blocked_settings(&env) {
        return code;
    }
    let db = db::Db::from_env(&env);
    let app = console::Console { env, db };
    serve(8765, move |request| {
        (app.handle(request), console::SERVER_NAME)
    })
}

fn serve_c09() -> i32 {
    let env = environ();
    let Some(port) = c09::port(&env) else {
        eprintln!("OAOS_COMPANY_CONSOLE_PORT is not a TCP port.");
        return 1;
    };
    if let Some(code) = blocked_settings(&env) {
        return code;
    }
    let app = c09::C09 {
        db: db::Db::from_env(&env),
    };
    serve(port, move |request| (app.handle(request), c09::SERVER_NAME))
}

pub fn main(args: &[OsString]) -> i32 {
    let words: Vec<Option<&str>> = args.iter().map(|a| a.to_str()).collect();
    match words.as_slice() {
        [] => serve_c10(),
        [Some("--stage"), Some("c09")] => serve_c09(),
        [Some("--stage"), Some("c10")] => serve_c10(),
        [Some("--help" | "-h")] => {
            print!("{USAGE}");
            0
        }
        _ => {
            eprint!("{USAGE}");
            1
        }
    }
}
