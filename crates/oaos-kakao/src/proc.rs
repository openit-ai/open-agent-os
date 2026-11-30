//! Running helper programs (hermes, adb) with a time limit.

use std::io::Read;
use std::process::{Command, Stdio};
use std::sync::mpsc;
use std::time::Duration;

pub struct Output {
    /// Exit code; `None` when the program was killed by a signal.
    pub code: Option<i32>,
    pub stdout: String,
    pub stderr: String,
}

#[derive(Debug)]
pub enum Failure {
    Spawn(std::io::Error),
    TimedOut,
}

/// Runs `command` to completion and captures both streams. Kills it after `limit`.
pub fn run(command: &mut Command, limit: Duration) -> Result<Output, Failure> {
    let mut child = command
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(Failure::Spawn)?;
    let (sender, receiver) = mpsc::channel();
    let mut readers = Vec::new();
    let mut streams: Vec<Box<dyn Read + Send>> = Vec::new();
    if let Some(out) = child.stdout.take() {
        streams.push(Box::new(out));
    }
    if let Some(err) = child.stderr.take() {
        streams.push(Box::new(err));
    }
    for (index, mut stream) in streams.into_iter().enumerate() {
        let sender = sender.clone();
        readers.push(std::thread::spawn(move || {
            let mut bytes = Vec::new();
            // A read error ends the capture; what was read so far is still reported.
            let _ = stream.read_to_end(&mut bytes);
            let _ = sender.send((index, bytes));
        }));
    }
    drop(sender);
    let deadline = std::time::Instant::now() + limit;
    let mut captured = [Vec::new(), Vec::new()];
    let mut timed_out = false;
    for _ in 0..readers.len() {
        match receiver.recv_timeout(deadline.saturating_duration_since(std::time::Instant::now())) {
            Ok((index, bytes)) => captured[index] = bytes,
            Err(_) => {
                timed_out = true;
                break;
            }
        }
    }
    if timed_out {
        let _ = child.kill();
        let _ = child.wait();
        return Err(Failure::TimedOut);
    }
    let status = child.wait().map_err(Failure::Spawn)?;
    for reader in readers {
        let _ = reader.join();
    }
    let [stdout, stderr] = captured;
    Ok(Output {
        code: status.code(),
        stdout: String::from_utf8_lossy(&stdout).into_owned(),
        stderr: String::from_utf8_lossy(&stderr).into_owned(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn captures_both_streams_and_the_exit_code() {
        let out = run(
            Command::new("sh").args(["-c", "echo 출력; echo 오류 >&2; exit 3"]),
            Duration::from_secs(5),
        )
        .expect("runs");
        assert_eq!(
            (out.code, out.stdout.as_str(), out.stderr.as_str()),
            (Some(3), "출력\n", "오류\n")
        );
    }

    #[test]
    fn kills_a_program_that_runs_too_long() {
        let started = std::time::Instant::now();
        let result = run(
            Command::new("sh").args(["-c", "sleep 30"]),
            Duration::from_millis(200),
        );
        assert!(matches!(result, Err(Failure::TimedOut)));
        assert!(started.elapsed() < Duration::from_secs(5));
    }

    #[test]
    fn a_missing_program_is_reported() {
        assert!(matches!(
            run(
                &mut Command::new("/nonexistent/program"),
                Duration::from_secs(1)
            ),
            Err(Failure::Spawn(_))
        ));
    }
}
