//! Questions asked at the terminal: a prompt on standard error, and a line read from standard
//! input.

use std::io::{self, IsTerminal as _};

/// The answer to a question [`ask`] asks.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Answer {
    /// Yes, at the terminal or by `--yes`.
    Yes,
    /// Anything but yes, at the terminal.
    No,
    /// No terminal to answer.
    Unasked,
}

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

/// Asks `question` at the terminal with `[y/N]`: yes when the answer starts with `y` or `Y`, and
/// [`Answer::Unasked`] when standard input is no terminal. With `yes`, writes the question marked
/// as answered by `--yes` and returns [`Answer::Yes`], at a terminal or not.
pub(crate) fn ask(question: &str, yes: bool) -> io::Result<Answer> {
    if yes {
        eprintln!("{question}? [y/N] y (--yes)");
        return Ok(Answer::Yes);
    }
    if !is_terminal() {
        return Ok(Answer::Unasked);
    }
    let answer = line(&format!("{question}? [y/N]"))?;
    Ok(if answer.starts_with(['y', 'Y']) {
        Answer::Yes
    } else {
        Answer::No
    })
}
