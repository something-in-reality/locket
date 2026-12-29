//! The programs that `locket` runs.

use std::{
    io,
    pin::pin,
    process::{Output, Stdio},
};

use anyhow::{Context, Result, bail};
use tokio::{io::AsyncRead, process::Command};

/// Runs a program, and returns its output without the white space at both ends.
///
/// Its error is the last message of Nix or Git without the trace before it, or all that another
/// program has printed. If a program prints nothing, it is the name and the status.
pub(crate) async fn output(command: &mut Command, input: impl AsyncRead) -> Result<String> {
    let program = command.as_std().get_program().display().to_string();
    let output = run(command, input).await.with_context(|| format!("`{program}`"))?;
    if !output.status.success() {
        match message(&String::from_utf8_lossy(&output.stderr)) {
            "" => bail!("`{program}`: {}", output.status),
            message => bail!("{message}"),
        }
    }
    Ok(String::from_utf8_lossy(&output.stdout).trim().to_owned())
}

/// Runs a program with an input. Dropping the future ends it.
pub(crate) async fn run(command: &mut Command, input: impl AsyncRead) -> io::Result<Output> {
    command.stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::piped());
    let mut child = command.kill_on_drop(true).spawn()?;
    let stdin = child.stdin.take();
    let write = async {
        if let Some(mut stdin) = stdin {
            // A program that fails does not read its input to the end.
            let _ = tokio::io::copy(&mut pin!(input), &mut stdin).await;
        }
    };
    tokio::join!(child.wait_with_output(), write).0
}

fn message(stderr: &str) -> &str {
    let start = ["error:", "fatal:"].iter().filter_map(|it| Some(stderr.rfind(it)? + it.len()));
    stderr[start.max().unwrap_or(0)..].trim()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_error_has_no_trace() {
        let trace = "error:\n       … while calling the 'throw' builtin\n         at /nix/store/x:1:2:\n\n       \
                     error: app `blog`: there is no host `web`: add `hosts.web`\n";
        assert_eq!(message(trace), "app `blog`: there is no host `web`: add `hosts.web`");
        let trace = "error:\n       … while evaluating the option `x':\n\n       error:\n       \
                     Failed assertions:\n       - set `y`\n";
        assert_eq!(message(trace), "Failed assertions:\n       - set `y`");
        assert_eq!(message("fatal: not a git repository\n"), "not a git repository");
        assert_eq!(message("something else\n"), "something else");
    }

    #[tokio::test]
    async fn a_program_returns_its_output_or_its_error() {
        let cat = output(Command::new("cat").arg("-"), &b"input\n"[..]).await;
        assert_eq!(cat.unwrap(), "input");
        // It ends before it has read its input.
        let input = tokio::io::repeat(0);
        let sh = output(Command::new("sh").args(["-c", "echo no >&2; exit 1"]), input).await;
        assert_eq!(sh.unwrap_err().to_string(), "no");
        let silent = output(Command::new("sh").args(["-c", "exit 4"]), tokio::io::empty()).await;
        assert_eq!(silent.unwrap_err().to_string(), "`sh`: exit status: 4");
        let missing = output(&mut Command::new("no-such-program"), tokio::io::empty()).await;
        assert_eq!(missing.unwrap_err().to_string(), "`no-such-program`");
    }
}
