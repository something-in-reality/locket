//! The programs that `locket` runs.

use std::{
    io,
    pin::pin,
    process::{Output, Stdio},
};

use anyhow::{Context, Result, bail};
use tokio::{
    io::{AsyncRead, AsyncReadExt},
    process::Command,
};

/// Runs a program, and returns its output without the white space at both ends.
///
/// Its error is the last message of Nix or Git without the trace before it, or all that another
/// program has printed. If a program prints nothing, it is the name and the status.
pub(crate) async fn output(command: &mut Command, input: impl AsyncRead) -> Result<String> {
    let program = command.as_std().get_program().display().to_string();
    let output = run(command, input, u64::MAX).await.with_context(|| format!("`{program}`"))?;
    if !output.status.success() {
        match message(&String::from_utf8_lossy(&output.stderr)) {
            "" => bail!("`{program}`: {}", output.status),
            message => bail!("{message}"),
        }
    }
    Ok(String::from_utf8_lossy(&output.stdout).trim().to_owned())
}

/// Runs a program with an input, and returns the first `limit` bytes of each of its outputs. Dropping
/// the future ends the program, and so does an error of the input, which is returned.
pub(crate) async fn run(
    command: &mut Command,
    input: impl AsyncRead,
    limit: u64,
) -> io::Result<Output> {
    command.stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::piped());
    let mut child = command.kill_on_drop(true).spawn()?;
    let (stdin, stdout, stderr) = (child.stdin.take(), child.stdout.take(), child.stderr.take());
    let write = async {
        let Some(mut stdin) = stdin else { return Ok(()) };
        match tokio::io::copy(&mut pin!(input), &mut stdin).await {
            // A program that fails does not read its input to the end.
            Err(error) if error.kind() == io::ErrorKind::BrokenPipe => Ok(()),
            copied => copied.map(drop),
        }
    };
    let (status, stdout, stderr, ()) =
        tokio::try_join!(child.wait(), first(stdout, limit), first(stderr, limit), write)?;
    Ok(Output { status, stdout, stderr })
}

/// Reads `stream` to its end, and returns the first `limit` bytes.
async fn first(stream: Option<impl AsyncRead + Unpin>, limit: u64) -> io::Result<Vec<u8>> {
    let mut contents = Vec::new();
    if let Some(mut stream) = stream {
        (&mut stream).take(limit).read_to_end(&mut contents).await?;
        tokio::io::copy(&mut stream, &mut tokio::io::sink()).await?;
    }
    Ok(contents)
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
        let mut long = Command::new("sh");
        long.args(["-c", "head -c 3000000 /dev/zero; exit 3"]);
        let long = run(&mut long, tokio::io::empty(), 1000).await.unwrap();
        assert_eq!((long.status.code(), long.stdout.len()), (Some(3), 1000));
        // The input fails after its start.
        let input = tokio_util::io::StreamReader::new(futures::stream::iter([
            Ok(&b"input"[..]),
            Err(io::Error::other("lost")),
        ]));
        let cat = run(&mut Command::new("cat"), input, u64::MAX).await;
        assert_eq!(cat.unwrap_err().to_string(), "lost");
        let missing = output(&mut Command::new("no-such-program"), tokio::io::empty()).await;
        assert_eq!(missing.unwrap_err().to_string(), "`no-such-program`");
    }
}
