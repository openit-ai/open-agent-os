//! `oaos-kakao <relay|bridge|mcp|tunnel>` — one binary, one subcommand per service.

use oaos_kakao::{bridge, mcp, relay, share, util};
use std::process::ExitCode;

const USAGE: &str = "\
oaos-kakao — KakaoTalk agent account tools (official-app notifications only)

Usage: oaos-kakao <command>

Commands:
  relay     Loopback relay between the phone helper app and this host (127.0.0.1:18773).
            Writes the SQLite database KAKAO_RELAY_DB (default ~/.hermes/state/kakao-relay.db)
            and notification images under KAKAO_RELAY_MEDIA_DIR.
  bridge    Hands allowed KakaoTalk messages to the room's Hermes session and sends the answer
            back as an inline reply. Reads the policy KAKAOTALK_POLICY (and registers new rooms in
            it when auto_allow_new_rooms is on), keeps its state in KAKAOTALK_BRIDGE_STATE
            (default ~/.hermes/state/kakaotalk-bridge.json), runs KAKAO_HERMES_BIN
            (default ~/.local/bin/hermes) and pulls photos with adb into KAKAO_RELAY_MEDIA_DIR.
  tunnel    Keeps `adb reverse tcp:PORT tcp:PORT` alive for the phone (checks every 10 seconds).
            KAKAO_DEVICE_SERIAL selects the phone when several devices are connected.
  mcp       MCP server on stdio (tools: status, list_rooms, list_messages, get_transcript,
            search_messages, reply_message, reply_result, post_to_room, share_file).
            Reads the policy KAKAOTALK_POLICY (default ~/.hermes/state/kakaotalk-policy.json) and
            writes reply journals under KAKAOTALK_STATE (default ~/.hermes/state/kakaotalk-mcp).
  share <path> [days]
            Publish a file under a shareable folder as an expiring link (JSON on stdout).
            Copies it under KAKAO_SHARE_ROOT; the link starts with KAKAO_SHARE_URL.
  shares-purge
            Delete expired shares (JSON on stdout).
  agent-name
            Print the name of the Hermes agent ($HERMES_HOME/SOUL.md or KAKAO_AGENT_NAME).
  version   Print the version.

The relay key is read from KAKAO_RELAY_KEY, else from ~/.hermes/.env.
";

/// EX_CONFIG: the service manager should not restart-loop on a missing key.
const EXIT_CONFIG: u8 = 78;

fn main() -> ExitCode {
    let command = std::env::args().nth(1).unwrap_or_default();
    match command.as_str() {
        "relay" => {
            let Some(config) = relay::Config::from_env() else {
                eprintln!("KAKAO_RELAY_KEY missing (environment or ~/.hermes/.env)");
                return ExitCode::from(EXIT_CONFIG);
            };
            match relay::serve(config) {
                Ok(()) => ExitCode::SUCCESS,
                Err(e) => {
                    eprintln!("relay: {e}");
                    ExitCode::FAILURE
                }
            }
        }
        "bridge" => {
            let Some(config) = bridge::Config::from_env() else {
                eprintln!("KAKAO_RELAY_KEY missing (environment or ~/.hermes/.env)");
                return ExitCode::from(EXIT_CONFIG);
            };
            match bridge::Bridge::new(config) {
                Ok(mut bridge) => bridge.run(),
                Err(e) => {
                    eprintln!("bridge: {e}");
                    ExitCode::from(EXIT_CONFIG)
                }
            }
        }
        "tunnel" => {
            let adb = util::env_nonempty("KAKAO_ADB_BIN").unwrap_or_else(|| "adb".to_string());
            let serial = util::env_nonempty("KAKAO_DEVICE_SERIAL");
            let port = util::env_nonempty("KAKAO_RELAY_PORT")
                .and_then(|p| p.parse().ok())
                .unwrap_or(util::DEFAULT_PORT);
            bridge::keep_tunnel(
                &adb,
                serial.as_deref(),
                port,
                std::time::Duration::from_secs(10),
            )
        }
        "mcp" => match mcp::Server::from_env() {
            Ok(mut server) => match server.run() {
                Ok(()) => ExitCode::SUCCESS,
                Err(e) => {
                    eprintln!("mcp: {e}");
                    ExitCode::FAILURE
                }
            },
            Err(e) => {
                eprintln!("mcp: {e}");
                ExitCode::from(EXIT_CONFIG)
            }
        },
        "share" => {
            let args: Vec<String> = std::env::args().skip(2).collect();
            let Some(path) = args.first() else {
                eprint!("{USAGE}");
                return ExitCode::from(2);
            };
            let days = args.get(1).and_then(|d| d.parse().ok()).unwrap_or(7);
            match share::Shares::from_env().share_file(path, days) {
                Ok(result) => {
                    println!("{result}");
                    ExitCode::SUCCESS
                }
                Err(error) => {
                    println!("{}", error.failure());
                    ExitCode::FAILURE
                }
            }
        }
        "shares-purge" => match share::Shares::from_env().purge_expired(util::now_s()) {
            Ok(removed) => {
                println!("{{\"ok\":true,\"removed\":{removed}}}");
                ExitCode::SUCCESS
            }
            Err(e) => {
                eprintln!("shares-purge: {e}");
                ExitCode::FAILURE
            }
        },
        "agent-name" => {
            println!("{}", util::agent_name());
            ExitCode::SUCCESS
        }
        "version" | "--version" | "-V" => {
            println!("oaos-kakao {}", env!("CARGO_PKG_VERSION"));
            ExitCode::SUCCESS
        }
        "help" | "--help" | "-h" => {
            print!("{USAGE}");
            ExitCode::SUCCESS
        }
        _ => {
            eprint!("{USAGE}");
            ExitCode::from(2)
        }
    }
}
