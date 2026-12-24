//! nix's command line, and its standard error under `--log-format internal-json`: a line for each
//! event, `@nix ` and a JSON object, and between them the lines of other programs.

use locket::schema::nix::tail;
use locket::types::Contents;
use locket::{Command, Process};
use serde::Deserialize;
use wit_bindgen::StreamReader;

use crate::Result;
use crate::files::masked;

const PREFIX: &str = "@nix ";

/// The directory with a file of the output of each unit or job of a switch. The host's module
/// creates it.
pub const LOGS: &str = "/var/log/locket";

/// An event in nix's log. A message of level 0 is an error.
#[derive(Debug, Deserialize)]
#[serde(tag = "action", rename_all = "lowercase")]
enum Event {
    Msg {
        level: u8,
        msg: String,
    },
    #[serde(other)]
    Other,
}

/// Returns what the line `line` of nix's standard error says of the cause of a failure: an error of
/// nix's, without its styling, or a line of another program.
fn cause(line: &str) -> Option<String> {
    let event = line
        .strip_prefix(PREFIX)
        .and_then(|json| serde_json::from_str(json).ok());
    match event {
        Some(Event::Msg { level: 0, msg }) => Some(anstream::adapter::strip_str(&msg).to_string()),
        Some(Event::Msg { .. } | Event::Other) => None,
        None => (!line.is_empty()).then(|| line.to_owned()),
    }
}

pub const NIX: &str = "nix";

pub(crate) const NIX_OPTIONS: [&str; 4] = [
    "--extra-experimental-features",
    "nix-command",
    "--log-format",
    "internal-json",
];

/// Returns the command that runs nix with `arguments`.
pub fn nix(arguments: impl IntoIterator<Item = impl Into<String>>) -> Command {
    let arguments = arguments.into_iter().map(Into::into);
    Command::new(
        NIX,
        NIX_OPTIONS.map(String::from).into_iter().chain(arguments),
    )
}

/// Starts `command`, a program that writes nix's log, with its standard input closed if `stdin` is
/// `None`, and returns it and its standard output.
pub async fn start(
    command: Command,
    stdin: Option<Contents>,
) -> Result<(Process, StreamReader<u8>)> {
    let (process, stdout) = Process::start(command, stdin).await?;
    Ok((process.told_by(cause), stdout))
}

/// Runs `command`, a program that writes nix's log, until it exits, and returns its standard output.
pub async fn output(command: Command) -> Result<Vec<u8>> {
    let (process, stdout) = start(command, None).await?;
    Ok(process.read(stdout).await?)
}

/// Returns the last lines of the file `name` in [`LOGS`], with the host's secrets masked, and none if there
/// is no such file.
pub async fn last(name: &str) -> Result<String> {
    let written = locket::filesystem::read(LOGS, name).await?;
    let written = String::from_utf8_lossy(written.as_deref().unwrap_or_default());
    Ok(masked(&tail(written.lines())).await)
}

#[cfg(test)]
mod tests {
    use super::cause;

    #[test]
    fn a_failures_cause_is_nixs_errors_and_what_other_programs_write() {
        let error =
            r#"@nix {"action":"msg","level":0,"msg":"\u001b[31;1merror:\u001b[0m no path"}"#;
        assert_eq!(cause(error).as_deref(), Some("error: no path"));
        let another = "cc: error: no input files";
        assert_eq!(cause(another).as_deref(), Some(another));
        for line in [
            r#"@nix {"action":"msg","level":1,"msg":"warning: a dirty tree"}"#,
            r#"@nix {"action":"start","id":1,"level":3,"text":"building","type":105}"#,
        ] {
            assert_eq!(cause(line), None, "{line}");
        }
    }
}
