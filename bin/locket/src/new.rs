use std::io::Write as _;
use std::path::{Path, PathBuf};

use anyhow::{Context as _, Result};
use manifest::Files;
use schema::Name;

use crate::line::Line;
use crate::{Exit, Machine, Project, files, key};

const LOCKET: &str = "github:something-in-reality/locket";

/// What the template's `locket.nix` says of the locket's name.
const NAME: &str = "name = \"example\";";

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
    files::outside(&directory, &machine.key.clone()?, "the locket's key")?;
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

pub(crate) async fn project(
    machine: &Machine,
    within: Option<&Path>,
    project: &Project,
) -> Result<Exit> {
    // The name of the template is what a person calls it.
    let (template, name, added) = match project {
        Project::App { name } => (
            "app",
            name,
            format!(
                "a locket adds the app as the input `{name}`, whose input `locket` follows its own, and as `apps.{name}`"
            ),
        ),
        Project::Provider { name } => (
            "provider",
            name,
            format!(
                "a locket adds the provider as the input `{name}`, and the folder of its accounts as `accounts.{name}`"
            ),
        ),
    };
    let directory = directory(machine, within)?.join(name.as_str());
    std::fs::create_dir(&directory)
        .with_context(|| format!("failed to create `{}`", directory.display()))?;
    let nix = machine.nix();
    let made = nix.init(&directory, &format!("{LOCKET}#{template}")).await;
    if made.is_err() {
        // Where nix wrote nothing, the next `locket new` begins from nothing too.
        let _ = std::fs::remove_dir(&directory);
    }
    made.with_context(|| format!("failed to create the {template} `{name}`"))?;
    let line = Line::status("Created", format!("{template} {name} in {name}/"));
    writeln!(machine.terminal.err(), "{line}\n{}", Line::note(added))?;
    Ok(Exit::Converged)
}

/// Returns the template's `locket.nix` with the name `name`.
fn named(template: &str, name: &Name) -> String {
    template.replacen(NAME, &format!("name = \"{name}\";"), 1)
}

#[cfg(test)]
mod tests {
    use schema::Name;

    use super::named;

    #[test]
    fn a_new_locket_is_the_template_with_its_name() {
        let template = include_str!("../../../nix/templates/locket/locket.nix");
        let line = "name = \"home\";";
        assert!(!template.contains(line));
        assert!(named(template, &Name::from_static("home")).contains(line));
    }
}
