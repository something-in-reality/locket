//! The launcher as launchd runs it: a command as its child, SIGTERM forwarded, its exit passed on.

use std::process::{Command, Stdio};
use std::thread;
use std::time::Duration;

/// Returns the launcher running `arguments`.
fn launcher(arguments: &[&str]) -> Command {
    let mut command = Command::new(env!("CARGO_BIN_EXE_Locket"));
    command.args(arguments).stdin(Stdio::null());
    command
}

// The launcher exits as its child exits; without a command, or with one that does not start, it
// exits with sysexits' usage and OS errors.
#[test]
fn the_launcher_exits_as_its_child() {
    let code = |arguments: &[&str]| {
        launcher(arguments)
            .status()
            .expect("the launcher runs")
            .code()
    };
    assert_eq!(code(&["sh", "-c", "exit 3"]), Some(3));
    assert_eq!(code(&[]), Some(64));
    assert_eq!(code(&["/nonexistent/command"]), Some(71));
}

// A SIGTERM to the launcher reaches its running child, whose end it reports as a shell does,
// 128 + 15.
#[test]
fn a_sigterm_reaches_the_child() {
    let mut running = launcher(&["sleep", "30"])
        .spawn()
        .expect("the launcher runs");
    thread::sleep(Duration::from_millis(200));
    let terminated = Command::new("kill")
        .args(["-TERM", &running.id().to_string()])
        .status()
        .expect("kill runs");
    assert!(terminated.success());
    let status = running.wait().expect("the launcher exits");
    assert_eq!(status.code(), Some(143));
}
