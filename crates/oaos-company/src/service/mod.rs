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
//! `serve` also answers the ADR 0001 governance API (`/company/api/v1/*`, R3-c) on the 0600
//! unix socket `~/.config/oaos-company/governance.sock` — never on the TCP port
//! (docs/spec/company-service.md §11). Without the 0700 Company config directory (not an E
//! host) the socket is not created; any other socket failure is one stderr line and the
//! console keeps running (the plugin then fails closed).
//!
//! Exit codes: 3 BLOCKED (console secret missing, unsupported libpq setting) · 1 cannot listen
//! or usage · the process otherwise runs until stopped. Nothing is logged per request; failures
//! are logged by class only (never a value, token, code or server message).

pub mod c09;
pub mod console;
pub mod db;
pub mod governance;
pub mod governance_cli;
pub mod http;
pub mod llm_gateway;
pub mod oauth;
pub mod profiles;
pub mod project_api;
pub mod pyjson;
pub mod slack;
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

type Handler = dyn Fn(&mut tiny_http::Request) -> (http::Reply, &'static str) + Send + Sync;

fn spawn_workers(
    server: &Arc<tiny_http::Server>,
    handler: &Arc<Handler>,
) -> Vec<std::thread::JoinHandle<()>> {
    (0..WORKERS)
        .map(|_| {
            let (server, handler) = (Arc::clone(server), Arc::clone(handler));
            std::thread::spawn(move || {
                for mut request in server.incoming_requests() {
                    let (reply, name) = handler(&mut request);
                    http::send(request, reply, name);
                }
            })
        })
        .collect()
}

fn serve<F>(port: u16, handler: F) -> i32
where
    F: Fn(&mut tiny_http::Request) -> (http::Reply, &'static str) + Send + Sync + 'static,
{
    serve_with(port, handler, None)
}

fn serve_with<F>(port: u16, handler: F, extra: Option<(tiny_http::Server, Arc<Handler>)>) -> i32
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
    let handler: Arc<Handler> = Arc::new(handler);
    let mut workers = spawn_workers(&server, &handler);
    if let Some((socket_server, socket_handler)) = extra {
        workers.extend(spawn_workers(&Arc::new(socket_server), &socket_handler));
    }
    for worker in workers {
        let _ = worker.join();
    }
    0
}

/// The governance API listener on the unix socket, or `None` (see the module notes).
fn governance_listener(env: &HashMap<String, String>) -> Option<(tiny_http::Server, Arc<Handler>)> {
    let path = governance::socket_path(env)?;
    let listener = match governance::bind_socket(&path) {
        Ok(listener) => listener,
        Err(governance::SocketError::NoDirectory) => return None,
        Err(governance::SocketError::Unsafe(why)) => {
            eprintln!("Company governance socket unavailable: {why}.");
            return None;
        }
    };
    let server = match tiny_http::Server::from_listener(listener, None) {
        Ok(server) => server,
        Err(_) => {
            eprintln!("Company governance socket unavailable: cannot serve the socket.");
            return None;
        }
    };
    let api = governance::Governance {
        db: db::Db::from_env(env),
    };
    let handler: Arc<Handler> = Arc::new(move |request: &mut tiny_http::Request| {
        (api.handle(request), governance::SERVER_NAME)
    });
    Some((server, handler))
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
    let governance = governance_listener(&env);
    let db = db::Db::from_env(&env);
    let app = console::Console { env, db };
    serve_with(
        8765,
        move |request| (app.handle(request), console::SERVER_NAME),
        governance,
    )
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
