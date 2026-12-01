//! `belmont update [<INPUT>...]`: the cluster's flake locked again, every input or the inputs
//! named, and each input whose revision moved, printed. No host changes; `plan` and `apply`
//! read the new `flake.lock`.

use anstream::println;
use anyhow::{Context as _, Result};
use build::{InputName, Moved, Update};

use crate::layout::{Detail, Layout, Line, Mark};
use crate::locked;
use crate::settings::Settings;

/// Locks again the inputs `inputs` names, every input when it is empty, and prints a line for
/// each input that moved: its name, and its revision before and after.
///
/// # Errors
///
/// `inputs` naming `belmont`, the declaration failing to open, and nix failing to lock.
pub(crate) async fn run(settings: &Settings, inputs: Vec<InputName>) -> Result<()> {
    let update = Update::try_from(inputs)?;
    let root = settings.root()?;
    let (infrastructure, declaration) = settings.declaration(&root)?;
    let belmont = locked::belmont(declaration.belmont())?;
    let moved = build::update(&declaration, &infrastructure, &belmont, &update)
        .await
        .context("failed to lock the cluster's flake")?;
    let lines: Vec<Line> = moved
        .iter()
        .map(
            |Moved {
                 input,
                 before,
                 after,
             }| {
                let revisions = (
                    String::new(),
                    short(before.as_deref()).to_owned(),
                    short(after.as_deref()).to_owned(),
                );
                Line::new(Mark::Change, input.as_str().into())
                    .with(Detail::Changes(vec![revisions]))
            },
        )
        .collect();
    let table = Layout::stdout().table(lines.iter().map(|line| &line.name));
    for line in &lines {
        println!("{}", table.line(line));
    }
    if moved.is_empty() {
        println!("every input is locked as it was");
    }
    Ok(())
}

/// Returns the first seven characters of `revision`, a commit or a NAR hash without its
/// algorithm, or `-` for none.
fn short(revision: Option<&str>) -> &str {
    let Some(revision) = revision else {
        return "-";
    };
    let revision = revision.strip_prefix("sha256-").unwrap_or(revision);
    revision.get(..7).unwrap_or(revision)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_revision_is_shown_by_its_first_seven_characters() {
        assert_eq!(
            short(Some("e713fda5c1d1f4a4d3c0d8b26d1f9d0b5a1c2e3f")),
            "e713fda"
        );
        assert_eq!(short(Some("sha256-xGE8dfzjbWHHBekBW4Vol8k=")), "xGE8dfz");
        assert_eq!(short(None), "-");
    }
}
