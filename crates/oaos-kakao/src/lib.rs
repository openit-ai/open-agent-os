//! KakaoTalk agent account: notification relay, Hermes bridge, MCP server and adb tunnel keeper.
//!
//! Official-app notifications only: no app database, no LOCO protocol, no Kakao API.

pub mod bridge;
pub mod client;
pub mod http;
pub mod mcp;
pub mod policy;
pub mod proc;
pub mod relay;
pub mod service;
pub mod share;
pub mod util;
