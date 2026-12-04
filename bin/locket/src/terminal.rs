//! What a command reads at the terminal: whether standard input is one, and a line read from it after
//! a prompt on standard error.

use std::io::{self, IsTerminal as _};

/// Returns whether standard input is a terminal to ask at.
pub(crate) fn is_terminal() -> bool {
    io::stdin().is_terminal()
}

/// Writes `prompt` to standard error and returns the line standard input gives, trimmed.
pub(crate) fn line(prompt: &str) -> io::Result<String> {
    eprint!("{prompt} ");
    let mut answer = String::new();
    io::stdin().read_line(&mut answer)?;
    Ok(answer.trim().to_owned())
}
