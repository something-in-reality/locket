use std::io::Write as _;
use std::path::{Path, PathBuf};

use anyhow::{Context as _, Result};
use manifest::Files;
use schema::Name;

use crate::line::Line;
use crate::{Exit, Machine, key};

const LOCKET: &str = "github:something-in-reality/locket";

/// The name of the locket of the template, and that of the app.
const EXAMPLES: [&str; 2] = ["example", "app"];

/// The file of an app's directory that names it.
const FLAKE: &str = "flake.nix";

fn directory(machine: &Machine, within: Option<&Path>) -> Result<PathBuf> {
    let path = machine.working.join(within.unwrap_or(Path::new("")));
    std::fs::canonicalize(&path).with_context(|| format!("failed to find `{}`", path.display()))
}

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
    name_in(&directory.join(Files::LOCKET), &name)?;
    key::ensure(machine)?;
    let line = Line::status("Created", format!("locket {name}"));
    writeln!(machine.terminal.err(), "{line}")?;
    Ok(Exit::Converged)
}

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
    name_in(&directory.join(FLAKE), name)?;
    let line = Line::status("Created", format!("app {name} in {name}/"));
    let added = format!(
        "a locket adds the app as the input `{name}`, whose input `locket` follows its own, and as `apps.{name}`"
    );
    writeln!(machine.terminal.err(), "{line}\n{}", Line::note(added))?;
    Ok(Exit::Converged)
}

/// Gives what the template's `file` makes the name `name`.
fn name_in(file: &Path, name: &Name) -> Result<()> {
    let text = std::fs::read_to_string(file)
        .with_context(|| format!("failed to read `{}`", file.display()))?;
    std::fs::write(file, named(&text, name.as_str()))
        .with_context(|| format!("failed to write `{}`", file.display()))
}

fn named(template: &str, name: &str) -> String {
    let line = |name: &str| format!("name = \"{name}\";");
    let named = |text: String, example: &str| text.replacen(&line(example), &line(name), 1);
    EXAMPLES.into_iter().fold(template.to_owned(), named)
}

#[cfg(test)]
mod tests {
    use super::named;

    #[test]
    fn a_new_locket_and_a_new_app_are_the_template_with_their_names() {
        for template in [
            include_str!("../../../nix/templates/locket/locket.nix"),
            include_str!("../../../nix/templates/app/flake.nix"),
        ] {
            let line = "name = \"home\";";
            assert!(!template.contains(line) && named(template, "home").contains(line));
        }
    }
}
