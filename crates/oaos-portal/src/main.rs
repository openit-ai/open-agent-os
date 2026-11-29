//! OAOS Project portal service (ADR 0002, ADR 0003 R1).
//!
//! Same behaviour, configuration and database as `editions/project/portal/server.py`
//! (docs/spec/project-portal.md). nginx forwards `/apply` and `/api/portal/*` to
//! `127.0.0.1:$OAOS_PORTAL_PORT`.
//!
//! Usage: `oaos-portal` (serve) · `oaos-portal --sync-once` · `oaos-portal --init`

mod check;
mod config;
mod outbound;
mod portal;
mod store;
mod util;
mod web;

use std::collections::HashMap;
use std::process::ExitCode;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use percent_encoding::{AsciiSet, NON_ALPHANUMERIC};

/// Python `urllib.parse.quote(value, safe="")`.
pub const PATH_SEGMENT: &AsciiSet = &NON_ALPHANUMERIC
    .remove(b'-')
    .remove(b'.')
    .remove(b'_')
    .remove(b'~');

const WORKERS: usize = 8;

fn run() -> Result<(), Box<dyn std::error::Error>> {
    let environ: HashMap<String, String> = std::env::vars().collect();
    let config = config::Config::from_environ(&environ).map_err(|e| e.0)?;
    let store = store::Store::open(&config.db_path)?;
    let port = config.port;
    let sync_every = Duration::from_secs(config.sync_seconds);
    let portal = Arc::new(portal::Portal {
        store,
        out: outbound::Outbound::new(config),
    });
    match std::env::args().nth(1).as_deref() {
        Some("--sync-once") => {
            println!("{}", portal.sync()?);
            return Ok(());
        }
        Some("--init") => return Ok(()),
        Some("--check") => {
            let rest: Vec<String> = std::env::args().skip(2).collect();
            let code = check::run(
                &portal,
                rest.iter().any(|a| a == "--json"),
                rest.iter().any(|a| a == "--smtp"),
            );
            std::process::exit(i32::from(code));
        }
        Some(other) => return Err(format!("unknown argument: {other}").into()),
        None => {}
    }
    let server = Arc::new(tiny_http::Server::http(("127.0.0.1", port)).map_err(|e| e.to_string())?);
    let stop = Arc::new(AtomicBool::new(false));
    {
        let (portal, stop) = (Arc::clone(&portal), Arc::clone(&stop));
        std::thread::spawn(move || {
            let tick = Duration::from_millis(500);
            let mut waited = Duration::ZERO;
            while !stop.load(Ordering::Relaxed) {
                std::thread::sleep(tick);
                waited += tick;
                if waited < sync_every {
                    continue;
                }
                waited = Duration::ZERO;
                if let Err(error) = portal.sync() {
                    let class = match error {
                        portal::PortalError::Config(_) => "Config",
                        portal::PortalError::Db(_) => "Database",
                    };
                    eprintln!("oaos-portal sync error: {class}");
                }
            }
        });
    }
    eprintln!("oaos-portal listening on 127.0.0.1:{port}");
    let workers: Vec<_> = (0..WORKERS)
        .map(|_| {
            let (server, portal) = (Arc::clone(&server), Arc::clone(&portal));
            std::thread::spawn(move || {
                for request in server.incoming_requests() {
                    web::serve(&portal, request);
                }
            })
        })
        .collect();
    for worker in workers {
        let _ = worker.join();
    }
    stop.store(true, Ordering::Relaxed);
    Ok(())
}

fn main() -> ExitCode {
    match run() {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("oaos-portal: {error}");
            ExitCode::FAILURE
        }
    }
}
