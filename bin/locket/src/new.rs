//! `locket new [NAME]` instantiates locket's flake template `locket` in the current directory: a
//! locket named NAME, or after the directory, with its flake, its `locket.nix` and the module
//! `base` whose part `state-version` records the release each class's first host is installed
//! with. It creates the key if none exists ([`key::ensure`]). `locket new app NAME` instantiates
//! the template `app` in a new directory NAME: a component in its own repository, built by
//! locket's `lib.app`, which resolves its world against the WIT of its locket input.

use std::io::Write as _;
use std::path::{Path, PathBuf};

use anyhow::{Context as _, Result};
use manifest::Files;
use schema::Name;

use crate::line::Line;
use crate::{Exit, Machine, key};

/// The flake whose templates `locket new` instantiates.
const LOCKET: &str = "github:something-in-reality/locket";

/// The line of the template `locket` that names its locket.
const EXAMPLE: &str = "name = \"example\";";

/// Returns the directory that the command runs in: `within`, or the machine's working directory.
fn directory(machine: &Machine, within: Option<&Path>) -> Result<PathBuf> {
    let path = machine.working.join(within.unwrap_or(Path::new("")));
    std::fs::canonicalize(&path).with_context(|| format!("failed to find `{}`", path.display()))
}

/// Instantiates the template `locket` in the directory named by `within`, names the locket
/// `name` or after the directory, creates the key of `machine` if none exists, and writes the
/// result to the terminal.
///
/// # Errors
///
/// Returns an error if the directory's name is not a locket's name and none is given, if nix
/// fails to instantiate the template, which it refuses over a file that differs, and if the
/// locket's file cannot be read or written.
pub(crate) async fn locket(
    machine: &Machine,
    within: Option<&Path>,
    name: Option<Name>,
) -> Result<Exit> {
    let directory = directory(machine, within)?;
    let name = match name {
        Some(name) => name,
        None => {
            let file = directory.file_name().unwrap_or_default().to_string_lossy();
            (file.parse()).with_context(|| format!("invalid locket name `{file}`"))?
        }
    };
    let nix = machine.nix();
    let made = nix.init(&directory, &format!("{LOCKET}#locket")).await;
    made.with_context(|| format!("failed to create the locket `{name}`"))?;
    let file = directory.join(Files::LOCKET);
    let text = std::fs::read_to_string(&file)
        .with_context(|| format!("failed to read `{}`", file.display()))?;
    std::fs::write(&file, named(&text, &name))
        .with_context(|| format!("failed to write `{}`", file.display()))?;
    key::ensure(machine)?;
    let line = Line::status("Created", format!("locket {name}"));
    writeln!(machine.terminal.err(), "{line}")?;
    Ok(Exit::Converged)
}

/// Instantiates the template `app` in a new directory `name` of the directory named by
/// `within`, and writes the result to the terminal.
///
/// # Errors
///
/// Returns an error if the directory exists or cannot be created, and if nix fails to
/// instantiate the template.
pub(crate) async fn app(machine: &Machine, within: Option<&Path>, name: &Name) -> Result<Exit> {
    let directory = directory(machine, within)?.join(name.as_str());
    std::fs::create_dir(&directory)
        .with_context(|| format!("failed to create `{}`", directory.display()))?;
    let nix = machine.nix();
    let made = nix.init(&directory, &format!("{LOCKET}#app")).await;
    if made.is_err() {
        // Where nix wrote nothing, the next `locket new app` begins from nothing too.
        let _ = std::fs::remove_dir(&directory);
    }
    made.with_context(|| format!("failed to create the app `{name}`"))?;
    let line = Line::status("Created", format!("app {name} in {name}/"));
    let added = format!("a locket adds the app as the input `{name}` and `apps.{name}`");
    writeln!(machine.terminal.err(), "{line}\n{}", Line::note(added))?;
    Ok(Exit::Converged)
}

/// Returns the text of the template's `locket.nix`, `text`, naming its locket `name`.
fn named(text: &str, name: &Name) -> String {
    text.replacen(EXAMPLE, &format!("name = \"{name}\";"), 1)
}

#[cfg(test)]
mod tests {
    use schema::Name;

    use super::{EXAMPLE, named};

    #[test]
    fn a_new_locket_is_the_template_with_its_name() {
        let template = include_str!("../../../nix/templates/locket/locket.nix");
        assert!(template.contains(EXAMPLE));
        let text = named(template, &Name::from_static("home"));
        assert!(text.contains("name = \"home\";") && !text.contains(EXAMPLE));
    }
}
