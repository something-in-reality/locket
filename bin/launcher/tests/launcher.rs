//! The launcher as launchd runs it: a command as its child, SIGTERM forwarded, its exit passed on.

use std::io::{BufRead as _, BufReader};
use std::process::{Command, Stdio};

/// Returns the launcher running `arguments`.
fn launcher(arguments: &[&str]) -> Command {
    let mut command = Command::new(env!("CARGO_BIN_EXE_Locket"));
    command.args(arguments).stdin(Stdio::null());
    command
}

// The launcher exits as its child exits; without a command, or with one that does not start, it
// exits with sysexits' usage and OS errors.
#[test]
fn launcher_exits_as_its_child() {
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
// 128 + 15. The child's first line shows the launcher's handler is installed.
#[test]
fn sigterm_reaches_the_child() {
    let mut running = launcher(&["sh", "-c", "echo started; exec sleep 30"])
        .stdout(Stdio::piped())
        .spawn()
        .expect("the launcher runs");
    let stdout = running.stdout.take().expect("the child's output");
    let mut started = String::new();
    BufReader::new(stdout)
        .read_line(&mut started)
        .expect("the child's first line");
    assert_eq!(started, "started\n");
    let terminated = Command::new("kill")
        .args(["-TERM", &running.id().to_string()])
        .status()
        .expect("kill runs");
    assert!(terminated.success());
    let status = running.wait().expect("the launcher exits");
    assert_eq!(status.code(), Some(143));
}
