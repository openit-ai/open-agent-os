use std::process::Command;

fn oaos() -> Command {
    Command::new(env!("CARGO_BIN_EXE_oaos"))
}

#[test]
fn version_json_exits_zero() {
    let out = oaos()
        .args(["version", "--json"])
        .output()
        .expect("run oaos");
    assert_eq!(out.status.code(), Some(0));
    let stdout = String::from_utf8(out.stdout).expect("utf-8 stdout");
    assert!(stdout.contains(&format!("\"version\":\"{}\"", env!("CARGO_PKG_VERSION"))));
}

#[test]
fn unknown_command_fails_with_one() {
    let out = oaos().arg("bogus").output().expect("run oaos");
    assert_eq!(out.status.code(), Some(1));
    assert!(out.stdout.is_empty());
    assert!(String::from_utf8_lossy(&out.stderr).contains("unknown command"));
}
