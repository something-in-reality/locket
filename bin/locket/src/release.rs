//! [`Release`], the set of components installed with the command.
//!
//! For each component, the release's components directory contains `<name>/component.wasm` next
//! to the `world.wit` and `component.toml` from its source, which declare the component
//! ([`Release::definitions`]). The kernel reads the WebAssembly from there.

use std::collections::BTreeMap;
use std::path::PathBuf;

use anyhow::{Context as _, Result};
use manifest::Definition;
use schema::Name;
use schema::declaration::{self, WASM};

/// The components the command is installed with.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Release {
    /// The directory that contains a `<name>/` directory for each component.
    pub components: PathBuf,
}

impl Release {
    /// Returns the name and directory of each component in the release, which is each directory
    /// in `components` that contains a `component.wasm`.
    fn each(&self) -> Result<Vec<(Name, PathBuf)>> {
        let listed = std::fs::read_dir(&self.components)
            .with_context(|| format!("failed to read `{}`", self.components.display()))?;
        let mut each = Vec::new();
        for entry in listed {
            let directory = entry
                .with_context(|| format!("failed to read `{}`", self.components.display()))?
                .path();
            if !directory.join(WASM).is_file() {
                continue;
            }
            let file = directory.file_name().unwrap_or_default().to_string_lossy();
            let name = file
                .parse()
                .with_context(|| format!("invalid component name `{}`", directory.display()))?;
            each.push((name, directory));
        }
        each.sort();
        Ok(each)
    }

    /// Returns the format of the declarations that the release makes ([`declaration::format`]).
    pub(crate) fn format(&self) -> u32 {
        declaration::format(&self.components)
    }

    /// Returns the definition of each component in the release ([`Definition::read`]).
    ///
    /// # Errors
    ///
    /// Returns an error if the directory cannot be read or a component's definition does not
    /// read.
    pub fn definitions(&self) -> Result<BTreeMap<Name, Definition>> {
        let mut definitions = BTreeMap::new();
        for (name, directory) in self.each()? {
            let definition = Definition::read(&directory)
                .with_context(|| format!("invalid component `{}`", directory.display()))?;
            definitions.insert(name, definition);
        }
        Ok(definitions)
    }
}
