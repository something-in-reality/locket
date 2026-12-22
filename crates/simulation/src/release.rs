//! The release that a simulation's kernels load their components from ([`release`]).

use std::path::Path;

use schema::Name;
use schema::declaration::{Declaration, WASM};
use toml::{Table, Value};

use crate::acme::{self, Directory};
use crate::error::{Error, Result};
use crate::nix::symlink;

/// The setting that holds the URL of the ACME directory from which a component orders.
const DIRECTORY: &str = "directory";

/// The setting that holds the roots, as PEM, that a component trusts for the internet.
const ROOTS: &str = "roots";

/// Returns the name of each component of the release in the directory `release`, in order.
///
/// # Errors
///
/// Returns [`Error::Files`] if the directory cannot be read.
pub fn components(release: &Path) -> Result<Vec<Name>> {
    let mut names = Vec::new();
    for entry in fs_err::read_dir(release)? {
        let entry = entry?;
        let name = entry.file_name().to_str().map(str::parse);
        if let Some(Ok(name)) = name
            && entry.path().join(WASM).exists()
        {
            names.push(name);
        }
    }
    names.sort();
    Ok(names)
}

/// Writes to the directory `to` the release that a simulation's kernels load their components
/// from: each component of the release in `from`. The component with the settings `directory` and
/// `roots` orders certificates from the stand-in `acme` and trusts its CA for the internet.
///
/// # Errors
///
/// Returns [`Error::Files`] if a file is not read or written, and [`Error::Release`] if a
/// `component.toml` is not TOML.
pub fn release(from: &Path, to: &Path, acme: &Directory) -> Result<()> {
    for name in components(from)? {
        let (from, to) = (from.join(name.as_str()), to.join(name.as_str()));
        fs_err::create_dir_all(&to)?;
        for file in [WASM, "world.wit"] {
            symlink(&fs_err::canonicalize(from.join(file))?, &to.join(file))?;
        }
        let text = fs_err::read_to_string(from.join(manifest::Component::FILE))?;
        let text = connected(&text, acme).map_err(|source| Error::Release {
            component: name,
            source: Box::new(source),
        })?;
        fs_err::write(to.join(manifest::Component::FILE), text)?;
    }
    Ok(())
}

/// Returns the `component.toml` `text`. If it declares the settings `directory` and `roots`, they
/// are the directory and the CA of `acme`.
///
/// # Errors
///
/// Returns TOML's error if `text` is not TOML.
fn connected(text: &str, acme: &Directory) -> Result<String, toml::de::Error> {
    let mut table: Table = text.parse()?;
    let settings = table.get_mut("settings").and_then(Value::as_table_mut);
    if let Some(settings) = settings
        && settings.contains_key(DIRECTORY)
        && settings.contains_key(ROOTS)
    {
        settings.insert(DIRECTORY.to_owned(), acme::url("directory").into());
        settings.insert(ROOTS.to_owned(), acme.ca_pem().into());
    }
    Ok(table.to_string())
}

/// Connects the component of `declaration` with the settings `directory` and `roots` to the
/// stand-in `acme`, as [`release`] connects the release's.
pub fn connect(declaration: &mut Declaration, acme: &Directory) {
    for component in declaration.components.values_mut() {
        let settings = &mut component.instance.settings;
        if settings.contains_key(DIRECTORY) && settings.contains_key(ROOTS) {
            settings.insert(DIRECTORY.to_owned(), acme::url("directory"));
            settings.insert(ROOTS.to_owned(), acme.ca_pem());
        }
    }
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use schema::test::root;

    use super::*;
    use crate::acme::First;

    #[test]
    fn only_the_component_that_orders_certificates_is_connected_to_the_stand_in() {
        let epoch = Duration::from_secs(1_767_225_600);
        let acme = Directory::new(First::Lasting, &root(1), epoch);
        let orders = "[settings]\ndirectory = \"https://a\"\nport = \"1\"\nroots = \"\"\n";
        let connected = |text| connected(text, &acme).expect("TOML").parse::<Table>();
        let edited = connected(orders).expect("TOML");
        let expected = Table::from_iter([
            (DIRECTORY.to_owned(), acme::url("directory").into()),
            ("port".to_owned(), "1".into()),
            (ROOTS.to_owned(), acme.ca_pem().into()),
        ]);
        assert_eq!(edited["settings"].as_table(), Some(&expected));
        let other = "[settings]\ndirectory = \"/srv\"\n";
        assert_eq!(connected(other), other.parse::<Table>());
    }
}
