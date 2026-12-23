//! Code shared by `oaos` (Apache-2.0) and `oaos-company` (BUSL-1.1): the install state file
//! (docs/spec/oaos-cli.md §1) and the secret-value patterns (C-11, C-12). This crate is
//! Apache-2.0 and depends on nothing else in the workspace, so the Apache tools never pull in
//! Company code (ADR 0003 §4); the Company crate may depend on it.

pub mod secrets;
pub mod state;
